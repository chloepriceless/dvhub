//! Die Brücke selbst (Node `createEosEvccBridge(deps)`), Zeile für Zeile übertragen.
//!
//! Node ist einfädig: Zustand ändert sich nur zwischen `await`s. Hier liegt er hinter einem `std::sync::Mutex`, der nie
//! über ein `await` gehalten wird; die Befehlsfolgen laufen wie in Node unter einem Schloss (`locked`).

use super::adapter::{AdapterCaps, ChargeOpts, ChargerAdapter, LimitOpts, ModeHook, Proceed, StopOpts};
use super::{
    BridgeConfig, EV_PHASE_CONFIRM_MS, EV_PHASE_SETTLE_MS, LIMIT_RETRY_MS, LOOSEN_MIN_MS, NORM_MIN_A, PLAN_GRACE_MS,
    VICTRON_WALLBOX_BLOCKED_TEXT, VICTRON_WALLBOX_UNTOUCHED_TEXT, apply_grid_cap, build_ev_plan, direct_wallbox_configured,
    evaluate_max_stop, grid_cap_amps, js_max, js_min, min_charge_w, normalize_override, one_phase_charging_available, override_limits,
    power_to_current_a, resolve_evcc_bridge_config, slot_at, step_aborted, victron_wallbox_blocked, wallbox_identity, whole_for,
};
use dvhub_config::js::{num, number_to_string, to_js_string, to_number, truthy};
use dvhub_core::ports::ExtraCarRange;
use dvhub_types::js::math_round;
use dvhub_types::jsdate::{date_parse, iso};
use dvhub_types::jsvalue::is_true;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

type R = Result<Value, String>;
type Obj = Map<String, Value>;
type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Moduswechsel von Hand (Node `command(opts)` aus `main-wallbox.js`): bekommt `{proceed}` (direkte Box) oder `{}`
/// (evcc). Gleich `dvhub_core::ports::EvccModeCommand`.
pub type ModeCommand = dvhub_core::ports::EvccModeCommand;
use dvhub_core::ports::EvccStepOpts;

/// Abhängigkeiten wie Node `deps` (Vorgaben = Node-Vorgaben).
#[derive(Clone)]
pub struct BridgeDeps {
    pub get_cfg: Arc<dyn Fn() -> dvhub_core::SharedConfig + Send + Sync>,
    /// `eosAdapter.getOptimizationSolution(limit)`; `Err`/`None` = keine Lösung.
    pub get_solution: Arc<dyn Fn(usize) -> BoxFut<Result<Option<Value>, String>> + Send + Sync>,
    /// Roh-Adapter für `(cfg, bc)` (Node `getCharger`).
    pub get_charger: Arc<dyn Fn(&Value, &BridgeConfig) -> Option<Arc<dyn ChargerAdapter>> + Send + Sync>,
    /// §14a/Netzanschluss-Grenze für die Wallbox (W), `None` = keine.
    pub get_grid_cap_w: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
    /// Deckel je Gerät (`wallbox:evcc:<n>`), `None` = keiner.
    pub get_device_cap_w: Arc<dyn Fn(&str) -> Option<f64> + Send + Sync>,
    /// evcc-Ladepunkte (Node `getEvccLoadpoints`); `Err` = Ausnahme.
    pub get_evcc_loadpoints: Arc<dyn Fn() -> Result<Vec<Value>, String> + Send + Sync>,
    /// Zeitpunkt der letzten erfolgreichen evcc-Abfrage (ms), `None` = unbekannt.
    pub get_evcc_polled_at: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
    pub is_pro_active: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Not-Halt (`state.ctrl.discretionaryWritesPaused`).
    pub is_paused: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Leistungsgrenzen nach dem Start bekannt (`getLimitsKnown() !== false`).
    pub get_limits_known: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Max-Ladestand `{maxSocPct, socPct}` oder `None`.
    pub get_ev_max_stop: Arc<dyn Fn() -> Option<Value> + Send + Sync>,
    /// `pushLog(event, data, level?)`.
    pub push_log: Arc<dyn Fn(&str, Value, Option<&str>) + Send + Sync>,
    /// Wanduhr (ms).
    pub now: Arc<dyn Fn() -> f64 + Send + Sync>,
    pub load_override: Arc<dyn Fn() -> Option<Value> + Send + Sync>,
    pub save_override: Arc<dyn Fn(Option<&Value>) -> Result<(), String> + Send + Sync>,
    pub load_owned: Arc<dyn Fn() -> Option<Value> + Send + Sync>,
    pub save_owned: Arc<dyn Fn(Option<&Value>) -> Result<(), String> + Send + Sync>,
    /// Victron-Box mit diesem Hersteller gesperrt (Node `victronWallboxBlocked(cfg)` mit der Profilliste).
    pub victron_blocked: Arc<dyn Fn(&Value) -> bool + Send + Sync>,
    /// evcc-Ladepunkt, für den eine andere Brücke zuständig ist (weitere Autos, nur 1.1): diese Brücke fasst ihn nie an.
    pub foreign_loadpoint: Arc<dyn Fn(f64) -> bool + Send + Sync>,
    /// Platz, den die anderen Autos im gemeinsamen Budget gerade nachweislich lassen (W); ohne Haltezeit. `None` = kein Budget.
    pub get_room_w: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
    /// Direkt angeschlossene Box: `(gemessene Leistung in W, angesteckt)`, je `None` = unbekannt.
    pub get_direct_state: Arc<dyn Fn() -> (Option<f64>, Option<bool>) + Send + Sync>,
    /// evcc `maxcurrent`, das die Brücke gleich an den Ladepunkt sendet (`(Ladepunkt, A)`).
    pub note_max_current: Arc<dyn Fn(f64, f64) + Send + Sync>,
}

/// Leistungssicht eines Autos für das gemeinsame Budget mehrerer Autos.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CarPower {
    /// An der Box nachgewiesene Obergrenze; `None` = nicht nachgewiesen.
    pub bound_w: Option<f64>,
    /// Was das Auto höchstens ziehen kann: Nachweis (ohne ihn die volle Ladeleistung), mindestens die Messung.
    pub possible_w: f64,
    pub measured_w: f64,
}

impl BridgeDeps {
    /// Pflichtteile wie Node; alles andere mit Node-Vorgaben.
    pub fn new(
        get_cfg: Arc<dyn Fn() -> dvhub_core::SharedConfig + Send + Sync>,
        get_solution: Arc<dyn Fn(usize) -> BoxFut<Result<Option<Value>, String>> + Send + Sync>,
        get_charger: Arc<dyn Fn(&Value, &BridgeConfig) -> Option<Arc<dyn ChargerAdapter>> + Send + Sync>,
    ) -> Self {
        Self {
            get_cfg,
            get_solution,
            get_charger,
            get_grid_cap_w: Arc::new(|| None),
            get_device_cap_w: Arc::new(|_| None),
            get_evcc_loadpoints: Arc::new(|| Ok(Vec::new())),
            get_evcc_polled_at: Arc::new(|| None),
            is_pro_active: Arc::new(|| true),
            is_paused: Arc::new(|| false),
            get_limits_known: Arc::new(|| true),
            get_ev_max_stop: Arc::new(|| None),
            push_log: Arc::new(|_, _, _| {}),
            now: Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64)),
            load_override: Arc::new(|| None),
            save_override: Arc::new(|_| Ok(())),
            load_owned: Arc::new(|| None),
            save_owned: Arc::new(|_| Ok(())),
            victron_blocked: Arc::new(|cfg| victron_wallbox_blocked(cfg, None)),
            foreign_loadpoint: Arc::new(|_| false),
            get_room_w: Arc::new(|| None),
            get_direct_state: Arc::new(|| (None, None)),
            note_max_current: Arc::new(|_, _| {}),
        }
    }
}

/// Nach jedem Takt der Brücke auszuführen (siehe [`EosEvccBridge::start_then`]).
pub type AfterTick = Arc<dyn Fn() -> BoxFut<()> + Send + Sync>;

#[derive(Clone, Debug)]
struct Proof {
    identity: Value,
    amps: Option<f64>,
    req_a: Option<f64>,
    up_to: Option<f64>,
    stopping: bool,
}

#[derive(Clone, Debug)]
struct Retry {
    fails: usize,
    next_at: f64,
    amps: f64,
}

#[derive(Clone, Debug)]
struct PendingPhase {
    found: f64,
    polled_at: Option<f64>,
    at: f64,
}

#[derive(Default)]
struct St {
    held_cap: Option<(f64, Option<f64>)>,
    last_sent: Option<Obj>,
    override_: Option<Obj>,
    owned: Obj,
    box_max: HashMap<String, Proof>,
    limit_retry: HashMap<String, Retry>,
    idle_at: HashMap<String, f64>,
    pending_phase: HashMap<String, PendingPhase>,
    /// `chargeKeyFor`: Präfix + Art (`wholeFor`)
    charge_key_for: Option<(String, String)>,
    cap_only: bool,
    restoring: bool,
    hand: bool,
    neutralizing: bool,
    /// Letzter Not-Halt: eigene Vorgaben, die nicht zurückgenommen sind (Text, Wiederholen sinnvoll).
    halt_open: Vec<(String, bool)>,
    loading: bool,
    max_hold: Option<Value>,
    last_error: Value,
    last_plan: Vec<Value>,
    last_generated_at: Value,
    last_plan_fetched_at: f64,
    using_stale_plan: bool,
    last_tick_at: f64,
}

pub(super) struct Inner {
    d: BridgeDeps,
    st: Mutex<St>,
    lock: tokio::sync::Mutex<()>,
    urgent: AtomicUsize,
    wake: tokio::sync::Notify,
    urgent_done: tokio::sync::Notify,
    limit_run: Mutex<Option<tokio::sync::watch::Receiver<Option<R>>>>,
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
    me: Weak<Inner>,
}

/// Die Brücke (Node-Rückgabe von `createEosEvccBridge`).
#[derive(Clone)]
pub struct EosEvccBridge(Arc<Inner>);

// ── kleine Helfer für JS-Objekte ──────────────────────────────────────────────

fn g<'a>(o: &'a Obj, k: &str) -> Option<&'a Value> {
    o.get(k)
}
fn nn(v: Option<&Value>) -> Option<&Value> {
    v.filter(|x| !x.is_null())
}
fn ok(r: &Value) -> bool {
    truthy(r.get("ok"))
}
fn has(r: &Value, k: &str) -> bool {
    truthy(r.get(k))
}
fn opt_num(v: Option<&Value>) -> Option<f64> {
    nn(v).map(|x| to_number(Some(x)))
}
fn or_null(v: Option<&Value>) -> Value {
    nn(v).cloned().unwrap_or(Value::Null)
}
fn ns(x: f64) -> String {
    number_to_string(x)
}
fn set(o: &mut Obj, k: &str, v: Value) {
    o.insert(k.to_string(), v);
}
fn spread(base: &Obj, extra: Obj) -> Obj {
    let mut m = base.clone();
    for (k, v) in extra {
        m.insert(k, v);
    }
    m
}
macro_rules! obj {
    ($($k:expr => $v:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut m = Map::new();
        $( m.insert(String::from($k), Value::from($v)); )*
        m
    }};
}

mod caps;
mod control;
mod limits;
mod manual;
mod manual_override;
mod phases;
mod release;
mod state;
mod tick;
mod wrapped;

fn str_of(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}
fn err_text(r: &Value, dflt: &str) -> Value {
    match r.get("error") {
        Some(e) if truthy(Some(e)) => e.clone(),
        _ => Value::String(dflt.into()),
    }
}
fn paused_v() -> Value {
    json!({"ok": false, "skipped": "paused"})
}
fn held_v() -> Value {
    json!({"ok": false, "skipped": "power_limit", "held": true})
}
fn limits_unknown_v() -> Value {
    json!({"ok": false, "skipped": "limits_unknown", "error": "limits_unknown",
        "message": "DVhub ist gerade gestartet und fragt die Leistungsgrenzen noch ab – bitte gleich noch einmal versuchen."})
}
fn preempted_v() -> Value {
    json!({"ok": false, "skipped": "preempted"})
}
fn limit_stopped(r: Value) -> Value {
    if ok(&r) { json!({"ok": false, "skipped": "power_limit", "error": "power_limit_active", "stopped": true}) } else { r }
}
const DEFERRED_TEXT: &str = "Automatisch gilt nach der Leistungsgrenze.";
const RELEASE_NOOP_TYPES: [&str; 2] = ["evcc", "openwb"];

/// Eingestellte Phasen einer evcc-Meldung (0/1/3) oder `None`.
fn configured_phases_of(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(x) => Some(to_number(Some(x))).filter(|n| [0.0, 1.0, 3.0].contains(n)),
    }
}

fn target_key(charger: &str, loadpoint: &str) -> String {
    if charger == "evcc" { format!("evcc:{loadpoint}") } else { charger.to_string() }
}
fn tk_bc(bc: &BridgeConfig) -> String {
    target_key(&bc.charger, &ns(bc.loadpoint))
}
fn tk_obj(o: &Obj) -> String {
    let ch = to_js_string(g(o, "charger"));
    target_key(&ch, &to_js_string(g(o, "loadpoint")))
}

fn cap_fields(prev: Option<&Obj>, ident: &Value) -> Obj {
    let Some(p) = prev.filter(|p| g(p, "identity") == Some(ident)) else { return Map::new() };
    let mut m = obj! {
        "limitA" => or_null(g(p, "limitA")),
        "limitTried" => is_true(g(p, "limitTried")),
        "limitOff" => is_true(g(p, "limitOff")),
        "capOffTried" => is_true(g(p, "capOffTried")),
        "origMaxCurrentA" => or_null(g(p, "origMaxCurrentA")),
        "dvhubModes" => g(p, "dvhubModes").filter(|x| x.is_array()).cloned().unwrap_or(json!([])),
    };
    for k in ["limitOnly", "deferred", "capSelected"] {
        if is_true(g(p, k)) {
            set(&mut m, k, json!(true));
        }
    }
    m
}

fn phase_fields(prev: Option<&Obj>, ident: &Value) -> Obj {
    match prev.filter(|p| g(p, "identity") == Some(ident)) {
        Some(p) => obj! {
            "phases" => or_null(g(p, "phases")),
            "phasesTried" => or_null(g(p, "phasesTried")),
            "phasesAt" => or_null(g(p, "phasesAt")),
            "phasesForeign" => or_null(g(p, "phasesForeign")),
            "phasesPrev" => or_null(g(p, "phasesPrev")),
            "phasesRestoring" => is_true(g(p, "phasesRestoring")),
            "phasesRestored" => or_null(g(p, "phasesRestored")),
        },
        None => obj! {"phases" => Value::Null},
    }
}

fn phases_cleared() -> Obj {
    obj! {"phases" => Value::Null, "phasesTried" => Value::Null, "phasesPrev" => Value::Null, "phasesRestoring" => false}
}

fn modes_of(e: Option<&Obj>) -> Vec<Value> {
    e.and_then(|e| g(e, "dvhubModes")).and_then(Value::as_array).cloned().unwrap_or_default()
}

// ── Adapter mit Eigentums-Hülle (Node `getCharger` → `wrapped`) ──────────────

struct Wrapped {
    b: Arc<Inner>,
    raw: Arc<dyn ChargerAdapter>,
    caps: AdapterCaps,
    kind: String,
    bc: BridgeConfig,
    /// `tgt` = `{charger, loadpoint, identity, maxCurrentA}`
    tgt: Obj,
    charger: String,
    loadpoint: f64,
    ident: Value,
    key: String,
    hooked: bool,
}

#[derive(Default)]
struct Acc {
    released: Vec<String>,
    skipped: Vec<String>,
    errors: Vec<String>,
    restored_phases: Vec<String>,
}

impl EosEvccBridge {
    /// Node `createEosEvccBridge(deps)`: lädt Override und Eigentum aus den Dateien.
    pub fn new(deps: BridgeDeps) -> Self {
        let inner = Arc::new_cyclic(|me| Inner {
            d: deps,
            st: Mutex::new(St { loading: true, ..St::default() }),
            lock: tokio::sync::Mutex::new(()),
            urgent: AtomicUsize::new(0),
            wake: tokio::sync::Notify::new(),
            urgent_done: tokio::sync::Notify::new(),
            limit_run: Mutex::new(None),
            timer: Mutex::new(None),
            me: me.clone(),
        });
        {
            let saved = (inner.d.load_override)();
            let list = (inner.d.load_owned)();
            let mut s = inner.s();
            if let Some(ov) = saved.as_ref().and_then(Value::as_object)
                && (str_of(g(ov, "kind")) == Some("stop") || to_number(g(ov, "powerW")) > 0.0)
            {
                s.override_ = Some(ov.clone());
            }
            for e in list.as_ref().and_then(Value::as_array).into_iter().flatten() {
                let Some(e) = e.as_object() else { continue };
                if !g(e, "charger").is_some_and(Value::is_string) || !matches!(str_of(g(e, "cmd")), Some("charge" | "stop" | "limit")) {
                    continue;
                }
                let mut rec = e.clone();
                if str_of(g(&rec, "charger")) == Some("evcc") && !g(&rec, "dvhubModes").is_some_and(Value::is_array) {
                    let mut seed: Vec<Value> = Vec::new();
                    for m in [g(&rec, "restore").and_then(|r| r.get("expect")), g(&rec, "attemptedMode")].into_iter().flatten() {
                        if m.as_str().is_some_and(|x| !x.is_empty()) && !seed.contains(m) {
                            seed.push(m.clone());
                        }
                    }
                    set(&mut rec, "dvhubModes", if seed.is_empty() { json!(["off"]) } else { Value::Array(seed) });
                }
                s.owned.insert(tk_obj(&rec), Value::Object(rec));
            }
            if s.override_.is_none() {
                let cap = s
                    .owned
                    .values()
                    .filter_map(Value::as_object)
                    .find(|e| truthy(g(e, "gridCap")) && str_of(g(e, "charger")) != Some("evcc"))
                    .cloned();
                if let Some(c) = cap {
                    s.last_sent = Some(
                        obj! {"key" => Value::Null, "charger" => or_null(g(&c, "charger")), "loadpoint" => g(&c, "loadpoint").cloned().unwrap_or(Value::Null),
                        "identity" => or_null(g(&c, "identity")), "action" => or_null(g(&c, "cmd")), "currentA" => Value::Null, "gridCap" => true, "at" => Value::Null},
                    );
                }
            }
            s.loading = false;
        }
        Self(inner)
    }
    /// Takt alle `interval_ms` starten (Node `start(intervalMs = 30_000)`, `safeInterval`).
    pub fn start(&self, interval_ms: u64) {
        self.start_then(interval_ms, None);
    }
    /// Wie [`Self::start`]; `after` läuft nach jedem Takt (weitere Autos ziehen direkt nach dem ersten nach).
    pub fn start_then(&self, interval_ms: u64, after: Option<AfterTick>) {
        let mut t = self.0.timer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if t.is_some() {
            return;
        }
        let me = Arc::downgrade(&self.0);
        *t = Some(tokio::spawn(async move {
            let mut iv = tokio::time::interval(std::time::Duration::from_millis(interval_ms.max(1)));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            iv.tick().await;
            loop {
                iv.tick().await;
                let Some(b) = me.upgrade() else { return };
                b.tick(false).await;
                drop(b);
                if let Some(a) = after.as_ref() {
                    a().await;
                }
            }
        }));
    }
    pub fn stop(&self) {
        if let Some(h) = self.0.timer.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            h.abort();
        }
    }
    /// Ein Takt (Node `tick({force})`).
    pub async fn tick(&self, force: bool) -> Value {
        self.0.tick(force).await
    }
    /// Befehl sofort erneut senden (Node `apply()`).
    pub async fn apply(&self) -> Value {
        self.0.tick(true).await
    }
    /// Not-Halt: einmal „aus“ bzw. eigene Begrenzung zurücknehmen (Node `emergencyStop()`). Wo Node mit einer
    /// Ausnahme abbräche (Adapter ohne Methode), kommt `{ok:false, error}`.
    pub async fn emergency_stop(&self) -> Value {
        self.0.emergency_stop().await.unwrap_or_else(|e| json!({"ok": false, "error": e}))
    }
    /// Wie [`Self::emergency_stop`], aber `ok:true` nur, wenn nichts von DVhub an der Wallbox zurückbleibt. Node meldet auch „Zustand
    /// unbekannt, nichts gesendet“ als Erfolg. `retry:false` = Wiederholen ändert nichts.
    pub async fn emergency_stop_checked(&self) -> Value {
        let mut r = self.emergency_stop().await;
        let open = self.0.s().halt_open.clone();
        let failed = r.get("ok") == Some(&Value::Bool(false));
        let untouched = r.get("error").and_then(Value::as_str) == Some(VICTRON_WALLBOX_UNTOUCHED_TEXT);
        if open.is_empty() && !untouched {
            return r;
        }
        let mut texts: Vec<String> = r.get("error").and_then(Value::as_str).map(str::to_string).into_iter().collect();
        for (t, _) in &open {
            if !texts.iter().any(|x| x.contains(t.as_str())) {
                texts.push(t.clone());
            }
        }
        r["ok"] = json!(false);
        r["error"] = json!(texts.join("; "));
        // Ein Fehlschlag ohne eigenen Eintrag (Treiber meldet Fehler) darf wiederholt werden.
        let plain_error = failed && !untouched && !open.iter().any(|(_, again)| !again);
        if !plain_error && !open.iter().any(|(_, again)| *again) {
            r["retry"] = json!(false);
        }
        r
    }
    /// „Sofort laden“/„Laden stoppen“ (Node `setOverride({kind, powerW, untilMs})`, Route `/api/ev/override`).
    pub async fn set_override(&self, kind: &str, power_w: &Value, until_ms: Option<f64>) -> Value {
        // JSON kennt kein NaN: eine ungültige Endzeit würde zu `null` und damit zu „ohne Ende“ (Node lehnt sie ab).
        if until_ms.is_some_and(|u| !u.is_finite()) {
            return json!({"ok": false, "error": "until must lie in the future"});
        }
        let mut req = Map::new();
        if !kind.is_empty() {
            req.insert("kind".into(), json!(kind));
        }
        req.insert("powerW".into(), power_w.clone());
        req.insert("untilMs".into(), until_ms.map_or(Value::Null, num));
        self.0.set_override(&Value::Object(req)).await
    }
    /// Wie [`Self::set_override`], mit dem Anfrage-Objekt wie Node (`{kind, powerW, untilMs}`).
    pub async fn set_override_value(&self, req: &Value) -> Value {
        self.0.set_override(req).await
    }
    pub async fn clear_override(&self) -> Value {
        self.0.clear_override().await
    }
    pub fn get_override(&self) -> Value {
        self.0.s().override_.clone().map_or(Value::Null, Value::Object)
    }
    /// §14a: an der Box nachgewiesene Obergrenze (W); `None` = nicht nachgewiesen.
    pub fn grid_cap_bound_w(&self) -> Option<f64> {
        self.0.grid_cap_bound_w()
    }
    /// Leistungssicht für das gemeinsame Budget mehrerer Autos.
    pub fn car_power(&self) -> CarPower {
        self.0.car_power()
    }
    /// Höchst- und Mindestleistung am evcc-Ladepunkt.
    pub fn power_range(&self) -> ExtraCarRange {
        self.0.power_range()
    }
    /// Gewünschte Ladeleistung innerhalb von `budget_w` (gemeinsames Budget mehrerer Autos).
    pub fn demand_w(&self, budget_w: f64) -> f64 {
        self.0.demand_w(budget_w)
    }
    /// Weiteres Auto entfällt: umgeschaltete Phasen zurückgeben (Eigentum geprüft, siehe `restore_phases`).
    pub async fn return_phases(&self) {
        self.0.return_phases().await;
    }
    /// Phasenzahl, auf die der Ladepunkt ohne DVhub eingestellt ist (0 = automatisch); `None` = nichts umgeschaltet.
    /// Liest bewusst keine Config (die Config-Sicht des Autos fragt selbst hier nach).
    pub fn customer_phase_setting(&self, lp: f64) -> Option<f64> {
        let b = &self.0;
        let e = b.owned(&format!("evcc:{}", ns(lp)))?;
        if truthy(g(&e, "phasesForeign")) {
            return None;
        }
        if let Some(p) = opt_num(g(&e, "phasesPrev")) {
            return Some(p);
        }
        // Gerade zurückgegeben, evcc noch nicht neu abgefragt.
        let r = g(&e, "phasesRestored").filter(|r| truthy(Some(r)))?;
        let at = str_of(r.get("at")).and_then(date_parse)? as f64;
        b.polled_at().is_none_or(|p| p <= at).then(|| to_number(r.get("to")))
    }
    /// Höchststrom des Ladepunkts vor DVhub; `None` = DVhub hat dort nichts verstellt, `Some(None)` = Wert davor unbekannt.
    pub fn evcc_max_before(&self, lp: f64) -> Option<Option<f64>> {
        let e = self.0.owned(&format!("evcc:{}", ns(lp)))?;
        Some(opt_num(g(&e, "origMaxCurrentA")))
    }
    /// evcc-Ladepunkt an eine andere Brücke abgeben: Eintrag herausnehmen (`None` = keiner).
    pub fn take_loadpoint(&self, lp: f64) -> Option<Value> {
        let key = format!("evcc:{}", ns(lp));
        let e = self.0.owned(&key)?;
        self.0.set_owned(&key, None);
        Some(Value::Object(e))
    }
    /// Eintrag einer anderen Brücke übernehmen, wenn es noch keinen eigenen gibt.
    pub fn adopt_loadpoint(&self, lp: f64, e: Value) {
        let key = format!("evcc:{}", ns(lp));
        if let Value::Object(o) = e
            && self.0.owned(&key).is_none()
        {
            self.0.set_owned(&key, Some(o));
        }
    }
    /// Ladepunkt eines entfallenen Autos: evcc-Höchststrom auf den Wert vor DVhub stellen. `false` = später noch einmal.
    pub async fn return_max_current(&self, amps: f64) -> bool {
        let b = &self.0;
        let _g = b.lock.lock().await;
        let cfg = b.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        if b.paused() || !b.limits_known() || b.loadpoint_cap_w(bc.loadpoint, &bc).is_some() {
            return false;
        }
        match b.get_charger(&cfg, &bc) {
            Some(c) => c.limit(amps, false).await.is_ok_and(|r| ok(&r)),
            None => false,
        }
    }
    /// §14a: kann DVhub die eingestellte Box gerade steuern?
    pub fn charger_steerable(&self) -> bool {
        let cfg = self.0.cfg();
        self.0.get_charger(&cfg, &resolve_evcc_bridge_config(&cfg)).is_some_and(|c| c.is_configured())
    }
    /// Moduswechsel von Hand (Node `manualMode({mode, loadpoint, command})`).
    pub async fn manual_mode(&self, mode: &str, loadpoint: Option<f64>, command: ModeCommand) -> Result<Value, String> {
        let b = &self.0;
        b.locked_urgent(async {
            if b.paused() {
                return Ok(json!({"ok": false, "error": "emergency_stop_active"}));
            }
            let cfg = b.cfg();
            let bc = resolve_evcc_bridge_config(&cfg);
            if mode != "off" && !b.limits_known() {
                return Ok(limits_unknown_v());
            }
            if bc.charger == "evcc" {
                let lp = loadpoint.filter(|l| *l != 0.0 && !l.is_nan()).unwrap_or(bc.loadpoint);
                b.manual_evcc(&cfg, &bc, lp, mode, command).await
            } else {
                b.manual_direct(&cfg, &bc, mode, command).await
            }
        })
        .await
    }
    /// Grenzen haben sich geändert: strenger gilt sofort (Node `limitsChanged()`).
    pub async fn limits_changed(&self) -> Result<Value, String> {
        self.0.limits_changed().await
    }
    /// Steht eine evcc-Rückkehr aus?
    /// Weiteres Auto entfällt: vom Plan gestartetes Laden als Rückgabe vormerken (Modus „Laden stoppen“). Der nächste Takt
    /// führt sie aus, wiederholt Fehlschläge und lässt einen von Hand umgestellten Ladepunkt in Ruhe.
    pub fn return_own_charge(&self) {
        let bc = resolve_evcc_bridge_config(&self.0.cfg());
        for e in self.0.owned_values() {
            let ours = str_of(g(&e, "charger")) == Some("evcc") && str_of(g(&e, "cmd")) == Some("charge");
            if ours && !truthy(g(&e, "restore")) {
                let restore = json!({"mode": bc.stop_mode, "reason": "car_removed", "at": self.0.iso_now()});
                self.0.set_owned(&tk_obj(&e), Some(spread(&e, obj! {"restore" => restore})));
            }
        }
    }
    pub fn has_pending_restore(&self) -> bool {
        !self.0.pending_restores().is_empty()
    }
    /// Status für `/api/ev` und die evcc-Schublade (Node `getStatus()`).
    pub fn get_status(&self) -> Value {
        self.0.get_status()
    }
    /// = [`Self::get_status`].
    pub fn status(&self) -> Value {
        self.0.get_status()
    }
}

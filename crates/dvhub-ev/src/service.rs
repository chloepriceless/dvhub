//! Laufzeit der E-Auto-Planung (Node `server.js`: `evSocMemory`, `createMaxStopSoc`, `createEvWatch` mit 60-s-Takt,
//! `ctx.eosEvccBridge`) und die Sicht auf den Rest über `Ctx` ([`CtxSources`]).
//!
//! Geteilter Zustand je Datenordner ([`register`]/[`lookup`], Muster wie `dvhub-grid`): Dienst und Routen sehen dieselbe Wache,
//! denselben Merker und dieselbe Brücke.

use crate::cars::{CarDef, FIRST_CAR_ID, LoadpointMax, car_cfg, extra_cars};
use crate::eos_evcc_bridge::{BridgeConfig, BridgeDeps, CarPower, EosEvccBridge, victron_wallbox_blocked};
use crate::ev_departure::resolve_ev_departure;
use crate::ev_registration::compute_ev_registration;
use crate::ev_soc::{EvSocMemory, MaxStopSoc, resolve_ev_plugged};
use crate::ev_targets::resolve_ev_targets;
use crate::ev_watch::{EvWatch, EvWatchHost};
use crate::jsx::{get, is_true, number_undef_marke, truthy_undef_marke};
use crate::sources::EvSources;
use async_trait::async_trait;
use dvhub_core::ports::{EvPlanInput, EvPlanItem, EvccBridgePort};
use dvhub_core::service::{Phase, Service};
use dvhub_core::state::Slice;
use dvhub_core::{Ctx, Severity};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Takt der Wache (Node `safeInterval('ev-departure.watch', …, 60_000)`).
pub const WATCH_PERIOD: Duration = Duration::from_secs(60);

/// Was die Routen von der EOS-Brücke brauchen (Node `ctx.eosEvccBridge.getStatus/setOverride/clearOverride`).
#[async_trait]
pub trait BridgeView: Send + Sync {
    /// `getStatus()` in Node-Form.
    fn status(&self) -> Value;
    /// `setOverride({kind, powerW, untilMs})` → `{ok, override?, error?}`.
    async fn set_override(&self, kind: &str, power_w: &Value, until_ms: Option<f64>) -> Value;
    /// `clearOverride()`.
    async fn clear_override(&self) -> Value;
}

#[async_trait]
impl BridgeView for EosEvccBridge {
    fn status(&self) -> Value {
        self.get_status()
    }
    async fn set_override(&self, kind: &str, power_w: &Value, until_ms: Option<f64>) -> Value {
        EosEvccBridge::set_override(self, kind, power_w, until_ms).await
    }
    async fn clear_override(&self) -> Value {
        EosEvccBridge::clear_override(self).await
    }
}

/// Gemeinsamer Zustand der E-Auto-Planung.
pub struct EvRuntime {
    pub memory: Mutex<EvSocMemory>,
    pub max_stop: Mutex<MaxStopSoc>,
    pub watch: tokio::sync::Mutex<EvWatch>,
    pub bridge: Mutex<Option<Arc<dyn BridgeView>>>,
    /// Die laufende Brücke (Start/Stopp im Dienst).
    pub evcc_bridge: Mutex<Option<EosEvccBridge>>,
    /// Brücken der weiteren Autos.
    pub extras: Mutex<Option<Arc<ExtraBridges>>>,
    /// Wache je weiterem Auto (Kennung → Wache), dvhub#34; leer bei einem Auto.
    pub car_watches: tokio::sync::Mutex<HashMap<String, EvWatch>>,
}

/// Das erste Auto für die Routen. Mit weiteren Autos zieht „Sofort laden“ das gemeinsame Budget gleich nach: die anderen
/// senken zuerst, dann bekommt das erste Auto, was dadurch nachweislich frei ist.
pub struct FirstCarView {
    pub bridge: EosEvccBridge,
    pub extras: Arc<ExtraBridges>,
}

#[async_trait]
impl BridgeView for FirstCarView {
    fn status(&self) -> Value {
        self.bridge.get_status()
    }
    async fn set_override(&self, kind: &str, power_w: &Value, until_ms: Option<f64>) -> Value {
        let mut out = self.bridge.set_override(kind, power_w, until_ms).await;
        if is_true(out.get("ok")) && self.extras.shares_budget() {
            let before = self.extras.room_for(FIRST_CAR_ID);
            self.extras.limits_changed_all().await;
            if let Some(r) = self.extras.raise_first(before).await {
                out["result"] = r;
            }
        }
        out
    }
    async fn clear_override(&self) -> Value {
        self.bridge.clear_override().await
    }
}

impl EvRuntime {
    pub fn new(memory_file: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            memory: Mutex::new(EvSocMemory::new(memory_file)),
            max_stop: Mutex::new(MaxStopSoc::new()),
            watch: tokio::sync::Mutex::new(EvWatch::new(2)),
            bridge: Mutex::new(None),
            evcc_bridge: Mutex::new(None),
            extras: Mutex::new(None),
            car_watches: tokio::sync::Mutex::new(HashMap::new()),
        })
    }
    pub fn bridge(&self) -> Option<Arc<dyn BridgeView>> {
        self.bridge.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
    pub fn set_bridge(&self, b: Option<Arc<dyn BridgeView>>) {
        *self.bridge.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = b;
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Kleine Zustandsdatei lesen (Node `JSON.parse(fs.readFileSync(p))` hinter `existsSync`; kaputt → `None`).
fn read_state_file(p: &std::path::Path) -> Option<Value> {
    serde_json::from_slice(&dvhub_core::durable::read(p).ok()?).ok()
}

/// Node `atomicWriteControlState(p, v)` bzw. `unlinkSync(p)` bei `null`. Im Not-Halt nur kurz warten, der Rest im Hintergrund: die
/// Rücknahme an der Wallbox geht vor.
fn write_state_file(ctx: &Ctx, p: &std::path::Path, v: Option<&Value>) -> Result<(), String> {
    let limit = || ctx.gate.is_halted().then_some(dvhub_core::durable::HALT_WAIT);
    dvhub_core::durable::save(p, v.map(|v| v.to_string().into_bytes()), false, &limit).map(|_| ()).map_err(|e| e.to_string())
}

/// Node `state.ctrl.p14aWallboxCapW`, direkt beim §14a-Dienst gelesen: er stößt die Brücke gleich nach einer neuen
/// Grenze an, der Kern-Schnappschuss (`ctrl_view`) zieht erst mit dem nächsten Takt nach.
fn p14a_wallbox_cap_w(c: &Ctx) -> Option<f64> {
    c.ports.grid_hooks.get().p14a_wallbox_cap_w().filter(|w| w.is_finite())
}

/// Die Brücke wie Node `server.js:2149` bauen. Abhängigkeiten aus `Ctx`: Lösung über `ctx.ports.eos_solution` (`dvhub-optimizer`),
/// Treiber über `ctx.ports.charger_adapters` (`dvhub-devices`), Netzanschluss-Deckel über `ctx.ports.grid` (`dvhub-grid`), §14a über
/// `ctx.ports.p14a_view` (`dvhub-grid`). Fehlt ein Dienst, gilt Node ohne ihn (kein Treiber = die Brücke sendet nichts).
pub fn build_bridge(ctx: &Ctx, rt: &Arc<EvRuntime>) -> EosEvccBridge {
    let c = ctx.clone();
    let get_cfg = Arc::new(move || c.config.effective());
    let c = ctx.clone();
    let get_solution = Arc::new(move |_limit: usize| {
        let s = c.ports.eos_solution.get();
        Box::pin(async move { Ok(s.latest_solution().await) })
            as std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<Value>, String>> + Send>>
    });
    let c = ctx.clone();
    // Node `getCharger(cfg, bc)`: `directWallboxAdapter(bc.charger) || createEvccAdapter(…)` – bei `dvhub-devices`.
    let get_charger = Arc::new(move |cfg: &Value, bc: &BridgeConfig| c.ports.charger_adapters.get().get(cfg, &bc.to_value()));
    let mut d = BridgeDeps::new(get_cfg, get_solution, get_charger);
    let c = ctx.clone();
    let r = Arc::clone(rt);
    // Node `wallboxGridCapW(state.ctrl.p14aWallboxCapW, ctx.gridConnection?.capW?.('wallbox') ?? null)`.
    d.get_grid_cap_w = Arc::new(move || {
        // Mit weiteren Autos teilen sich alle den Deckel (`ExtraBridges::shares`).
        let extras = lock(&r.extras).clone();
        match extras.filter(|x| !x.is_empty()) {
            Some(x) => x.grid_cap_for(FIRST_CAR_ID),
            None => wallbox_total_cap_w(&c),
        }
    });
    let r = Arc::clone(rt);
    d.get_room_w = Arc::new(move || {
        let extras = lock(&r.extras).clone();
        extras.filter(|x| !x.is_empty()).and_then(|x| x.room_for(FIRST_CAR_ID))
    });
    let r = Arc::clone(rt);
    d.foreign_loadpoint = Arc::new(move |lp| {
        let extras = lock(&r.extras).clone();
        extras.is_some_and(|x| x.owns_loadpoint(lp))
    });
    let c = ctx.clone();
    d.victron_blocked = Arc::new(move |cfg| victron_blocked(&c, cfg));
    let c = ctx.clone();
    let r = Arc::clone(rt);
    d.get_direct_state = Arc::new(move || {
        let st = CtxSources { ctx: c.clone(), rt: Arc::clone(&r) }.charger_fresh().unwrap_or(Value::Null);
        (st.get("powerW").and_then(Value::as_f64), st.get("connected").and_then(Value::as_bool))
    });
    let c = ctx.clone();
    d.get_device_cap_w = Arc::new(move |id| device_cap_w(&c, id));
    let c = ctx.clone();
    // Node `!IS_RUNTIME_PROCESS || ctx.p14a?.limitsKnown?.() !== false` (Dienst = Laufzeit-Prozess).
    d.get_limits_known = Arc::new(move || c.ports.p14a_view.get().limits_known());
    let c = ctx.clone();
    let r = Arc::clone(rt);
    d.get_evcc_loadpoints = Arc::new(move || {
        let src = CtxSources { ctx: c.clone(), rt: Arc::clone(&r) };
        Ok(src.evcc_loadpoints().and_then(|l| l.as_array().cloned()).unwrap_or_default())
    });
    let c = ctx.clone();
    let r = Arc::clone(rt);
    d.get_evcc_polled_at = Arc::new(move || {
        let src = CtxSources { ctx: c.clone(), rt: Arc::clone(&r) };
        src.evcc_status().and_then(|s| s.get("lastPolledAt").and_then(Value::as_f64))
    });
    let c = ctx.clone();
    d.is_pro_active = Arc::new(move || c.license.status().pro);
    let c = ctx.clone();
    // Node `state.ctrl.discretionaryWritesPaused === true`; dazu das Tor im Not-Halt (A-P10-8: Rust hält beides).
    d.is_paused =
        Arc::new(move || c.ports.ctrl_view.get().get("discretionaryWritesPaused") == Some(Value::Bool(true)) || c.gate.is_halted());
    let c = ctx.clone();
    let r = Arc::clone(rt);
    d.get_ev_max_stop = Arc::new(move || {
        let src = CtxSources { ctx: c.clone(), rt: Arc::clone(&r) };
        let reading = lock(&r.max_stop).resolve(&src, wall_ms(&c));
        let max = crate::ev_targets::ev_max_stop_soc_pct(&src.optimizer_state())?;
        Some(json!({ "maxSocPct": max, "socPct": reading.and_then(|x| x.get("pct").cloned()).unwrap_or(Value::Null) }))
    });
    let c = ctx.clone();
    d.push_log = Arc::new(move |event, data, _level| c.events.push(event, data, Severity::Info));
    let c = ctx.clone();
    d.now = Arc::new(move || wall_ms(&c));
    let ov = ctx.paths.data_dir.join("ev_override.json");
    let ow = ctx.paths.data_dir.join("ev_owned.json");
    let p = ov.clone();
    d.load_override = Arc::new(move || read_state_file(&p));
    let c = ctx.clone();
    d.save_override = Arc::new(move |v| write_state_file(&c, &ov, v));
    let p = ow.clone();
    d.load_owned = Arc::new(move || read_state_file(&p));
    let c = ctx.clone();
    d.save_owned = Arc::new(move |v| write_state_file(&c, &ow, v));
    EosEvccBridge::new(d)
}

/// Gemeinsamer Deckel aller Autos: §14a-Anteil der Wallbox und Netzanschluss-Grenze der Hauptwallbox, der kleinere gilt.
fn wallbox_total_cap_w(c: &Ctx) -> Option<f64> {
    dvhub_control::grid_connection::wallbox_grid_cap_w(p14a_wallbox_cap_w(c), device_cap_w(c, "wallbox"))
}

/// Node `victronWallboxBlocked(cfg)` mit der Profilliste des Wallbox-Dienstes; ohne sie die vorsichtige Vorgabe.
fn victron_blocked(c: &Ctx, cfg: &Value) -> bool {
    c.ports.wallbox.get().victron_wallbox_blocked(cfg).unwrap_or_else(|| victron_wallbox_blocked(cfg, None))
}

/// Deckel je Gerät: Netzanschluss (Node `ctx.gridConnection?.capW?.(id) ?? null`) und §14a für weitere evcc-Ladepunkte, der
/// kleinere gilt; nicht endlich = kein Deckel.
fn device_cap_w(ctx: &Ctx, id: &str) -> Option<f64> {
    [ctx.ports.grid.get().cap_w(id), ctx.ports.p14a_view.get().evcc_cap_w(id)]
        .into_iter()
        .flatten()
        .filter(|w| w.is_finite())
        .reduce(f64::min)
}

/// Die Brücke in `ctx.ports.evcc_bridge` (Node `ctx.eosEvccBridge`): Wallbox (`dvhub-devices`) und Not-Halt (`dvhub-kern`) sprechen sie
/// hierüber an. Der Not-Halt-Stopp geht nur über [`dvhub_core::halt_release::run_once`]: genau ein Rücknahme-Lauf je
/// Not-Halt, und nur dessen Writes lässt das Tor im Not-Halt durch (sicherheitsrelevant).
pub struct CtxEvccBridge {
    pub ctx: Ctx,
    pub bridge: EosEvccBridge,
    /// Brücken der weiteren Autos (leer bei einem Auto).
    pub extras: Arc<ExtraBridges>,
}

#[async_trait]
impl EvccBridgePort for CtxEvccBridge {
    fn available(&self) -> bool {
        true
    }
    async fn manual_mode(&self, mode: &str, loadpoint: Option<i64>, command: dvhub_core::ports::EvccModeCommand) -> Value {
        // Der Ladepunkt eines weiteren Autos gehört dessen Brücke (gemeinsames Budget, eigenes Eigentum).
        let lp = loadpoint.map(|l| l as f64);
        let b = lp.and_then(|l| self.extras.bridge_at(l)).unwrap_or_else(|| self.bridge.clone());
        b.manual_mode(mode, lp, command).await.unwrap_or_else(|e| json!({"ok": false, "error": e}))
    }
    fn has_extra_car(&self, loadpoint: i64) -> bool {
        self.extras.bridge_at(loadpoint as f64).is_some()
    }
    async fn set_stop_at(&self, loadpoint: i64) -> Value {
        match self.extras.bridge_at(loadpoint as f64) {
            Some(b) => b.set_override("stop", &Value::Null, None).await,
            None => json!({"ok": false, "error": "evcc_bridge_unavailable"}),
        }
    }
    async fn clear_override_at(&self, loadpoint: i64) -> Value {
        match self.extras.bridge_at(loadpoint as f64) {
            Some(b) => b.clear_override().await,
            None => json!({"ok": false, "error": "evcc_bridge_unavailable"}),
        }
    }
    fn get_override_at(&self, loadpoint: i64) -> Value {
        self.extras.bridge_at(loadpoint as f64).map_or(Value::Null, |b| b.get_override())
    }
    /// Nachweis für alle Autos zusammen: fehlt er bei einem, gilt die Wallbox als nicht abgesenkt.
    fn grid_cap_bound_w(&self) -> Option<f64> {
        let mut sum = self.bridge.grid_cap_bound_w()?;
        for (_, b) in self.extras.all() {
            let p = b.car_power();
            sum += p.bound_w?.max(p.measured_w);
        }
        Some(sum)
    }
    fn extra_cars(&self) -> Vec<dvhub_core::ports::ExtraCarRange> {
        self.extras.all().into_iter().map(|(_, b)| b.power_range()).collect()
    }
    fn evcc_max_before(&self, loadpoint: i64) -> Option<Option<f64>> {
        // Ladepunkte weiterer Autos führt §14a über `extra_cars`.
        self.bridge.evcc_max_before(loadpoint as f64)
    }
    fn charger_steerable(&self) -> Option<bool> {
        Some(self.bridge.charger_steerable())
    }
    async fn tick(&self) {
        self.bridge.tick(false).await;
        self.extras.tick_after_first().await;
    }
    async fn limits_changed(&self) -> Result<(), String> {
        // Alle Autos im selben Durchgang: keine Senkung wartet auf die (stufenweise, langsame) eines anderen Autos.
        let (r, ()) = tokio::join!(self.bridge.limits_changed(), self.extras.limits_changed_all());
        r.map(|_| ())
    }
    /// Node `eosEvccBridge.emergencyStop()`: stoppt nur, was DVhub selbst gestartet hat (Eigentum `ev_owned.json`),
    /// bzw. hebt die eigene Begrenzung auf. Die Brücke sendet dabei im selben Task (kein `tokio::spawn`), sonst hätten
    /// ihre Writes keinen Lauf und das Tor sperrte sie.
    async fn emergency_stop(&self) -> Value {
        dvhub_core::halt_release::run_once(&self.ctx, "wallbox", "evccEmergencyStop", self.halt_all()).await
    }
    async fn emergency_stop_retry(&self) -> Value {
        dvhub_core::halt_release::run_again(&self.ctx, "wallbox", "evccEmergencyStopRetry", self.halt_all()).await
    }
    fn status(&self) -> Value {
        let mut st = self.bridge.get_status();
        if !self.extras.is_empty() {
            st["cars"] = self.extras.statuses();
        }
        st
    }
    /// Node `POST /api/integration/evcc/eos/apply`: Befehl sofort erneut senden (`dvhub-optimizer` antwortet
    /// `ok ? 200 : 409`). Ohne Delegaten bliebe die Vorgabe `{ok:false, error:"evcc_bridge_unavailable"}` stehen –
    /// ein neuer Wallbox-Deckel würde die Box erst im nächsten 30-s-Brücken-Takt erreichen.
    async fn apply(&self) -> Value {
        let mut r = self.bridge.apply().await;
        if !self.extras.is_empty() {
            with_cars(&mut r, self.extras.apply_all().await);
        }
        r
    }
    /// Node grid-connection/index.js 1129 (`bridge.getOverride()`): laufende Override-Ladung in Node-Form oder `Null`.
    fn get_override(&self) -> Value {
        self.bridge.get_override()
    }
}

impl CtxEvccBridge {
    /// Alle Brücken nehmen zurück (im selben Task, siehe [`EvccBridgePort::emergency_stop`]).
    async fn halt_all(&self) -> Value {
        // Auch Autos, deren Brücke es noch nicht gibt (gerade gespeichert), und Reste entfallener Autos.
        self.extras.sync();
        let mut r = self.bridge.emergency_stop_checked().await;
        if !self.extras.is_empty() {
            let cars = self.extras.emergency_stop_all().await;
            let failed = |v: &Value| v.get("ok") == Some(&Value::Bool(false));
            // Wiederholen lohnt, sobald eine gescheiterte Rücknahme noch gelingen kann.
            let again = std::iter::once(&r)
                .chain(cars.as_object().into_iter().flatten().map(|(_, v)| v))
                .any(|v| failed(v) && v.get("retry") != Some(&Value::Bool(false)));
            with_cars(&mut r, cars);
            if let (true, Some(m)) = (failed(&r), r.as_object_mut()) {
                m.shift_remove("retry");
                if !again {
                    m.insert("retry".into(), json!(false));
                }
            }
        }
        r
    }
}

/// Ergebnisse der weiteren Autos an das des ersten hängen: scheitert eines, ist das Ganze gescheitert (mit Ladepunkt).
fn with_cars(r: &mut Value, cars: Value) {
    let mut errs: Vec<String> = Vec::new();
    for (id, c) in cars.as_object().into_iter().flatten() {
        if c.get("ok") == Some(&Value::Bool(false)) && truthy_undef_marke(c.get("error")) {
            let lp = loadpoint_of_id(id).map_or_else(|| id.clone(), |l| format!("{l}"));
            errs.push(format!("Ladepunkt {lp}: {}", dvhub_config::js::to_js_string(c.get("error"))));
        }
    }
    if !r.is_object() {
        *r = json!({"ok": true});
    }
    if !errs.is_empty() {
        if let Some(e) = r.get("error").filter(|e| truthy_undef_marke(Some(e))) {
            errs.insert(0, dvhub_config::js::to_js_string(Some(e)));
        }
        r["ok"] = json!(false);
        r["error"] = json!(errs.join("; "));
    }
    r["cars"] = cars;
}

fn registry() -> &'static Mutex<HashMap<PathBuf, Arc<EvRuntime>>> {
    static R: OnceLock<Mutex<HashMap<PathBuf, Arc<EvRuntime>>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Laufzeit für diesen Datenordner anmelden.
pub fn register(ctx: &Ctx, rt: Arc<EvRuntime>) {
    registry().lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(ctx.paths.data_dir.clone(), rt);
}

/// Angemeldete Laufzeit (oder `None`, wenn `services()` nicht lief).
pub fn lookup(ctx: &Ctx) -> Option<Arc<EvRuntime>> {
    registry().lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&ctx.paths.data_dir).cloned()
}

/// Laufzeit holen oder anlegen (Datei `ev-soc-last.json` im Datenordner).
pub fn runtime_for(ctx: &Ctx) -> Arc<EvRuntime> {
    let mut r = registry().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(r.entry(ctx.paths.data_dir.clone()).or_insert_with(|| EvRuntime::new(Some(ctx.paths.data_dir.join("ev-soc-last.json")))))
}

/// Lesesicht über `Ctx`: Config (wirksam), Scheibe `optimizer` (`dvhub-optimizer`), Fahrzeug- und Wallbox-Quellen über
/// `ctx.ports.vehicle_view` (`dvhub-devices`, Node `ctx.teslamateService`, `ctx.mainWallbox`, `ctx.evccIntegration`,
/// `ctx.vehicleEvcc/Mqtt/Pull`, `ctx.chargerStatus`), Merker. Solange `dvhub-devices` keine Sicht einsetzt, kommen evcc und
/// `chargerStatus.fresh()` wie bisher aus `WallboxPort::status_json` (`{evcc: getStatus(), charger: fresh()}`).
pub struct CtxSources {
    pub ctx: Ctx,
    pub rt: Arc<EvRuntime>,
}

impl CtxSources {
    /// Ladepunkte für die Config-Sicht weiterer Autos: ohne das, was DVhub dort selbst verstellt hat.
    pub fn car_loadpoints(&self) -> Vec<Value> {
        let x = lock(&self.rt.extras).clone();
        match x {
            Some(x) => x.cfg_loadpoints(),
            None => self.evcc_loadpoints().and_then(|l| l.as_array().cloned()).unwrap_or_default(),
        }
    }
    /// evcc-Ladepunkte über `ctx` (ohne Laufzeit der E-Autos).
    fn loadpoints_of(ctx: &Ctx) -> Option<Value> {
        ctx.ports.vehicle_view.get().evcc_loadpoints().or_else(|| {
            let s = ctx.ports.wallbox.get().status_json();
            let evcc = s.get("evcc").filter(|e| !e.is_null())?;
            Some(evcc.get("loadpoints").cloned().unwrap_or_else(|| json!([])))
        })
    }
    fn status_of(ctx: &Ctx) -> Option<Value> {
        ctx.ports
            .vehicle_view
            .get()
            .evcc_status()
            .or_else(|| ctx.ports.wallbox.get().status_json().get("evcc").filter(|e| !e.is_null()).cloned())
    }
    fn wallbox_status(&self) -> Value {
        self.ctx.ports.wallbox.get().status_json()
    }
    fn vv(&self) -> Arc<dyn dvhub_core::ports::VehicleView> {
        self.ctx.ports.vehicle_view.get()
    }
}

impl EvSources for CtxSources {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.ctx.config.effective()
    }
    fn optimizer_state(&self) -> Value {
        (*self.ctx.state.get(Slice::Optimizer)).clone()
    }
    fn teslamate_state(&self) -> Option<Value> {
        self.vv().teslamate_state()
    }
    fn teslamate_field_updated_at(&self) -> Option<Value> {
        self.vv().teslamate_field_updated_at()
    }
    fn teslamate_last_update_at(&self) -> Value {
        self.vv().teslamate_last_update_at()
    }
    fn main_wallbox_state(&self) -> Option<Value> {
        self.vv().main_wallbox_state()
    }
    fn main_wallbox_is_direct(&self) -> bool {
        self.vv().main_wallbox_is_direct()
    }
    fn main_wallbox_label(&self) -> Value {
        self.vv().main_wallbox_label()
    }
    fn evcc_loadpoints(&self) -> Option<Value> {
        Self::loadpoints_of(&self.ctx)
    }
    fn evcc_status(&self) -> Option<Value> {
        Self::status_of(&self.ctx)
    }
    fn vehicle_evcc_state(&self) -> Option<Value> {
        self.vv().vehicle_evcc_state()
    }
    fn vehicle_mqtt_state(&self) -> Option<Value> {
        self.vv().vehicle_mqtt_state()
    }
    fn vehicle_pull_state(&self, kind: &str) -> Option<Value> {
        self.vv().vehicle_pull_state(kind)
    }
    fn charger_fresh(&self) -> Option<Value> {
        self.vv().charger_fresh().or_else(|| {
            let s = self.wallbox_status();
            if s.is_null() {
                return None;
            }
            Some(s.get("charger").cloned().unwrap_or(Value::Null))
        })
    }
    fn ev_soc_memory(&self) -> Option<Value> {
        self.rt.memory.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get().or(Some(Value::Null))
    }
}

fn wall_ms(ctx: &Ctx) -> f64 {
    ctx.clock.now_ms() as f64
}

/// Wirt der Wache über `Ctx` (Speichern über `ConfigWriter` (`dvhub-api`), Abgleich über `EosConfigSync` (`dvhub-optimizer`), Neuplan über
/// `EosReplan`, Protokoll über `EventLog`).
pub struct CtxHost {
    pub src: CtxSources,
}

#[async_trait]
impl EvWatchHost for CtxHost {
    fn sources(&self) -> &dyn EvSources {
        &self.src
    }
    fn raw_cfg(&self) -> Option<Value> {
        Some(self.src.ctx.config.current().raw_config.clone())
    }
    fn config_handle(&self) -> Option<dvhub_core::ConfigHandle> {
        Some(self.src.ctx.config.clone())
    }
    async fn save_and_apply_config(&self, next: Value) -> Result<(), String> {
        let w = self.src.ctx.ports.config_writer.get();
        w.save_and_apply(&self.src.ctx, next).await.map(|_| ())
    }
    fn has_soc_memory(&self) -> bool {
        true
    }
    fn observe_soc(&self, reading: Option<&Value>) {
        self.src.rt.memory.lock().unwrap_or_else(std::sync::PoisonError::into_inner).observe(reading);
    }
    async fn sync(&self) -> Value {
        self.src.ctx.ports.eos_config_sync.get().sync().await
    }
    async fn sync_ev(&self) -> Value {
        // Node `eosConfigSync.syncEv()`; `Null` = der Abgleich kennt `syncEv` nicht (Port-Vertrag) → voller `sync()`.
        let s = self.src.ctx.ports.eos_config_sync.get();
        match s.sync_ev().await {
            Value::Null => s.sync().await,
            v => v,
        }
    }
    fn request_replan(&self, why: &str) {
        self.src.ctx.ports.eos_replan.get().request_replan(why);
    }
    fn push_log(&self, event: &str, data: Value) {
        self.src.ctx.events.push(event, data, Severity::Info);
    }
}

/// Einmal-Felder der Abfahrt (`clear_dep` in `ev_departure`), die bei einem weiteren Auto auch aus evcc kommen können.
const DEP_ONCE_KEYS: [&str; 4] = ["evDepartureOnce", "evDepartureOnceMinSocPct", "evDepartureOnceTripSocPct", "evDepartureOnceLeftAt"];

fn is_once_key(k: &str) -> bool {
    DEP_ONCE_KEYS.contains(&k) || k == "evArrivalOnce"
}

/// Wirt der Wache eines weiteren Autos (dvhub#34): Quelle ist der eigene evcc-Ladepunkt ([`CarSources`]); Einmal-Felder
/// liest und speichert sie nur im eigenen Eintrag von `optimizer.evCars`. Eine Planzeit aus evcc gehört evcc: die Wache
/// räumt sie nicht ab und schreibt sie nie in die Config.
pub struct CarWatchHost {
    pub src: CarSources,
}

impl CarWatchHost {
    fn ctx(&self) -> &Ctx {
        &self.src.inner.ctx
    }
}

#[async_trait]
impl EvWatchHost for CarWatchHost {
    fn sources(&self) -> &dyn EvSources {
        &self.src
    }
    /// Die Config mit dem eigenen Eintrag als `optimizer` (ohne `loadpoint`): daran misst die Wache, was sich ändert.
    fn raw_cfg(&self) -> Option<Value> {
        let def = self.src.def()?;
        let mut raw = self.ctx().config.current().raw_config.clone();
        raw["optimizer"] = Value::Object(def.settings);
        Some(raw)
    }
    fn config_handle(&self) -> Option<dvhub_core::ConfigHandle> {
        Some(self.ctx().config.clone())
    }
    /// `next.optimizer` ist der eigene Eintrag samt Änderung: zurück in `optimizer.evCars`. Geleerte Einmal-Felder entfallen
    /// ganz, damit eine Planzeit aus evcc wieder gilt.
    async fn save_and_apply_config(&self, next: Value) -> Result<(), String> {
        let Some(def) = self.src.def() else { return Ok(()) };
        let mut raw = self.ctx().config.current().raw_config.clone();
        let Some(entry) = raw
            .pointer_mut("/optimizer/evCars")
            .and_then(Value::as_array_mut)
            .and_then(|l| l.iter_mut().find(|e| e.get("loadpoint").and_then(Value::as_f64) == Some(def.loadpoint)))
            .and_then(Value::as_object_mut)
        else {
            return Ok(());
        };
        for (k, v) in next.get("optimizer").and_then(Value::as_object).into_iter().flatten() {
            if k == "loadpoint" {
                continue;
            }
            if is_once_key(k) && (v.is_null() || v.as_str().is_some_and(|t| t.trim().is_empty())) {
                entry.remove(k);
            } else {
                entry.insert(k.clone(), v.clone());
            }
        }
        let w = self.ctx().ports.config_writer.get();
        w.save_and_apply(self.ctx(), raw).await.map(|_| ())
    }
    async fn sync(&self) -> Value {
        self.ctx().ports.eos_config_sync.get().sync().await
    }
    async fn sync_ev(&self) -> Value {
        let s = self.ctx().ports.eos_config_sync.get();
        match s.sync_ev().await {
            Value::Null => s.sync().await,
            v => v,
        }
    }
    fn request_replan(&self, why: &str) {
        self.ctx().ports.eos_replan.get().request_replan(why);
    }
    fn push_log(&self, event: &str, mut data: Value) {
        if let Some(m) = data.as_object_mut() {
            m.insert("car".into(), json!(self.src.car));
        }
        self.ctx().events.push(event, data, Severity::Info);
    }
    /// Sicht des Autos ohne die Einmal-Felder, die nur aus evcc stammen (nicht im eigenen Eintrag).
    fn once_cfg(&self) -> Option<Value> {
        let def = self.src.def();
        let own = def.as_ref().map(|d| d.settings.clone()).unwrap_or_default();
        // Planzeit und Ladepunkt aus derselben Abfrage. Nur wenn evcc den Ladepunkt in einer erfolgreichen Abfrage meldet,
        // ist „keine Planzeit“ belegt. Fehlt er (evcc nicht erreichbar, z. B. nach einem Neustart) oder ist die letzte
        // Abfrage gescheitert (die Ladepunkte sind dann zwischengespeichert), ist die Planzeit unbekannt, nicht weg
        // (Codex dev/1.1, P2, Runde 2).
        // Der Status der evcc-Anbindung trägt Ladepunkte und `lastError` aus einer Lesung (Runde 3); ohne Ladepunkte darin
        // die getrennt gelesenen.
        let status = self.src.inner.evcc_status();
        let poll_ok = status.as_ref().is_none_or(|s| s.get("lastError").is_none_or(Value::is_null));
        let lps = status
            .as_ref()
            .and_then(|s| s.get("loadpoints"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| self.src.inner.car_loadpoints());
        let mut v = match &def {
            Some(d) => car_cfg(&self.src.inner.cfg(), d, &lps),
            None => self.src.inner.cfg().to_value(),
        };
        let polled = poll_ok && def.is_some_and(|d| lps.iter().any(|l| l.get("id").and_then(Value::as_f64) == Some(d.loadpoint)));
        if let Some(o) = v.get_mut("optimizer").and_then(Value::as_object_mut) {
            // Eigener Ladestand zur Planzeit aus evcc (eigener Eintrag ohne `evDepartureOnce`): gehört zu dieser Planzeit, ist
            // kein Rest – die Wache räumt ihn nicht ab (sonst wäre er im nächsten Takt gelöscht). Ebenso, solange evcc den
            // Ladepunkt nicht meldet.
            let evcc_time =
                !own.contains_key("evDepartureOnce") && (!polled || o.get("evDepartureOnce").is_some_and(|t| truthy_undef_marke(Some(t))));
            for k in DEP_ONCE_KEYS {
                if !own.contains_key(k) || evcc_time {
                    o.remove(k);
                }
            }
        }
        Some(v)
    }
}

/// Ein Takt der Wachen der weiteren Autos (nach der des ersten): Anstecken, Abstecken und Anmeldung eines weiteren Autos
/// lösen wie beim ersten sofort Abgleich und Neuplan aus; geänderte Ziele gehen an EOS. Ohne `optimizer.evCars` nichts.
pub async fn tick_car_watches(ctx: &Ctx, rt: &Arc<EvRuntime>, now_ms: f64) {
    let cars = extra_cars(&ctx.config.current().effective_config);
    let mut ws = rt.car_watches.lock().await;
    ws.retain(|id, _| cars.iter().any(|c| &c.id == id));
    for car in cars {
        let host = CarWatchHost { src: CarSources { inner: CtxSources { ctx: ctx.clone(), rt: Arc::clone(rt) }, car: car.id.clone() } };
        let w = ws.entry(car.id).or_insert_with(|| EvWatch::new(2));
        w.tick(&host, now_ms).await;
    }
}

type BoxFutUnit = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

/// Takt der Brücke (Node `eosEvccBridge.start()`, Vorgabe `intervalMs = 30_000`).
pub const BRIDGE_PERIOD_MS: u64 = 30_000;

/// Dienst `ev-departure.watch` (60-s-Takt der Wache) mit der EOS-evcc-Brücke (30 s).
pub struct EvService {
    rt: Arc<EvRuntime>,
}

impl EvService {
    pub fn new(rt: Arc<EvRuntime>) -> Arc<Self> {
        Arc::new(Self { rt })
    }
}

#[async_trait]
impl Service for EvService {
    fn name(&self) -> &'static str {
        "ev-departure.watch"
    }
    fn phase(&self) -> Phase {
        Phase::Planning
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        // Das erste Auto taktet; die weiteren Autos ziehen direkt danach nach (feste Reihenfolge, Summen-Deckel: erhöht das
        // erste Auto, gilt der Rest sofort mit dessen neuem Stand statt erst 30 s später).
        let extras = lock(&self.rt.extras).clone();
        if let Some(b) = lock(&self.rt.evcc_bridge).as_ref() {
            let after: Option<crate::eos_evcc_bridge::AfterTick> = extras.map(|x| {
                Arc::new(move || {
                    let x = Arc::clone(&x);
                    Box::pin(async move { x.tick_after_first().await }) as BoxFutUnit
                }) as crate::eos_evcc_bridge::AfterTick
            });
            b.start_then(BRIDGE_PERIOD_MS, after);
        }
        let rt = Arc::clone(&self.rt);
        let c = ctx.clone();
        dvhub_core::safe::safe_interval("ev-departure.watch", WATCH_PERIOD, ctx.events.clone(), ctx.shutdown.clone(), move || {
            let rt = Arc::clone(&rt);
            let c = c.clone();
            async move {
                let host = CtxHost { src: CtxSources { ctx: c.clone(), rt: Arc::clone(&rt) } };
                let mut w = rt.watch.lock().await;
                w.tick(&host, wall_ms(&c)).await;
                drop(w);
                tick_car_watches(&c, &rt, wall_ms(&c)).await;
                Ok(())
            }
        });
        Ok(())
    }
    async fn stop(&self) {
        if let Some(b) = lock(&self.rt.evcc_bridge).as_ref() {
            b.stop();
        }
        if let Some(x) = lock(&self.rt.extras).as_ref() {
            x.stop_all();
        }
    }
}

/// `EvPlanInput` (`dvhub-ev` → `dvhub-optimizer`): das Auto, wie DVhub es EOS gerade meldet (Anmeldung + Ziele + Einmal-Ziel).
pub struct EvPlan {
    pub ctx: Ctx,
    pub rt: Arc<EvRuntime>,
}

impl EvPlan {
    fn src(&self) -> CtxSources {
        CtxSources { ctx: self.ctx.clone(), rt: Arc::clone(&self.rt) }
    }
}

impl EvPlanInput for EvPlan {
    fn registration(&self, cfg: &Value, charge_start_supported: bool, plugged: Option<Value>, now_ms: f64) -> Value {
        compute_ev_registration(&self.src(), cfg, charge_start_supported, plugged, now_ms)
    }
    fn targets(&self, cfg: &Value, decision: Option<&Value>, value_supported: bool, now_ms: f64) -> Value {
        resolve_ev_targets(&self.src(), cfg, decision, value_supported, now_ms)
    }
    fn soc_for_eos(&self, now_ms: f64) -> Option<Value> {
        crate::ev_registration::ev_soc_for_eos(&self.src(), now_ms)
    }
    fn departure(&self, cfg: &Value, now_ms: f64) -> Value {
        resolve_ev_departure(cfg, now_ms)
    }
    fn configured_max_soc_pct(&self, optimizer: &Value) -> Option<f64> {
        crate::ev_targets::configured_max_soc_pct(optimizer)
    }
    fn value_inputs(
        &self,
        price_slots: &Value,
        import_ct_of: &dyn Fn(&Value) -> f64,
        feed_in_ct_of: &dyn Fn(&Value) -> f64,
        pv_slots: &Value,
        load_slots: &Value,
        now_ms: f64,
    ) -> Value {
        crate::ev_targets::build_ev_value_inputs(price_slots, import_ct_of, feed_in_ct_of, pv_slots, load_slots, now_ms)
    }
    /// Node gibt eine Zahl (auch `NaN`); `None` = nicht endlich.
    fn effective_max_charge_w(&self, cfg: &Value) -> Option<f64> {
        Some(crate::eos_evcc_bridge::effective_ev_max_charge_w(cfg)).filter(|w| w.is_finite())
    }
    fn charge_rates(&self, args: &Value) -> Vec<f64> {
        crate::eos_evcc_bridge::ev_charge_rates(args)
    }
    fn one_phase_charging_available(&self, cfg: &Value, loadpoints: &[Value]) -> bool {
        crate::eos_evcc_bridge::one_phase_charging_available(cfg, loadpoints)
    }
    fn bridge_config(&self, cfg: &Value) -> Value {
        crate::eos_evcc_bridge::resolve_evcc_bridge_config(cfg).to_value()
    }
    /// Node gibt eine Zahl (auch `NaN`); `None` = `NaN`.
    fn power_to_current_a(&self, power_w: f64, bridge_config: &Value) -> Option<f64> {
        Some(crate::eos_evcc_bridge::power_to_current_a(power_w, &BridgeConfig::from_value(bridge_config))).filter(|a| !a.is_nan())
    }
    fn trips(&self, cfg: &Value, now_ms: f64) -> Vec<(f64, f64)> {
        let v = crate::ev_departure::build_ev_trips(cfg, now_ms, crate::ev_targets::TRIP_LOOKAHEAD_DAYS);
        v.get("trips")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|t| Some((t.get("depMs")?.as_f64()?, t.get("retMs")?.as_f64()?)))
                    .filter(|(d, r)| d.is_finite() && r.is_finite() && r > d)
                    .collect()
            })
            .unwrap_or_default()
    }
    fn extra_car_ids(&self, cfg: &Value) -> Vec<String> {
        extra_cars(cfg).into_iter().map(|c| c.id).collect()
    }
    fn car_cfg(&self, car: &str, cfg: &Value) -> Option<Value> {
        let def = extra_cars(cfg).into_iter().find(|c| c.id == car)?;
        Some(car_cfg(cfg, &def, &self.src().car_loadpoints()))
    }
    fn car_view(&self, car: &str, cfg: &Value) -> Option<Arc<dyn EvPlanInput>> {
        // `cfg` ist die Sicht des Autos; die Kennung genügt, der Ladepunkt steht darin.
        let lp = crate::cars::first_loadpoint(cfg);
        Some(Arc::new(CarPlan { base: EvPlan { ctx: self.ctx.clone(), rt: Arc::clone(&self.rt) }, car: car.to_string(), loadpoint: lp }))
    }
    fn items(&self) -> Vec<EvPlanItem> {
        let src = self.src();
        let cfg = src.cfg();
        let opt = get(Some(&cfg), "optimizer").cloned().unwrap_or_else(|| json!({}));
        if !is_true(opt.get("eosOptimizeEv")) {
            return Vec::new();
        }
        let now = wall_ms(&self.ctx);
        let st = src.optimizer_state();
        let eos = st.get("eos").cloned().unwrap_or(Value::Null);
        let reg = compute_ev_registration(&src, &cfg, is_true(eos.get("evChargeStart")), None, now);
        let t = resolve_ev_targets(&src, &cfg, Some(&reg), is_true(eos.get("evSocValue")), now);
        let dep = resolve_ev_departure(&cfg, now);
        let ms = |v: Option<&Value>| crate::jsx::date_parse(v).map(|x| x as i64);
        let n = |v: Option<&Value>| crate::jsx::num(v);
        let once = truthy_undef_marke(get(Some(&dep), "onceActive")) || truthy_undef_marke(get(Some(&dep), "once"));
        vec![EvPlanItem {
            vehicle: "ev11".into(),
            soc_pct: n(reg.get("socPct")),
            capacity_kwh: Some({
                let c = number_undef_marke(opt.get("evCapacityWh"));
                (if c.is_finite() && c > 0.0 { c } else { 50_000.0 }) / 1000.0
            }),
            min_soc_pct: n(t.get("minSocPct")),
            departure_ms: ms(t.get("deadlineAt")),
            max_soc_pct: n(t.get("maxSocPct")),
            once_target_soc_pct: if once { n(dep.get("targetSocPct")) } else { None },
            once_target_ms: if once { ms(dep.get("departureAt")) } else { None },
            max_charge_w: Some(crate::eos_evcc_bridge::effective_ev_max_charge_w(&cfg)).filter(|x| x.is_finite()),
            phases: None,
            connected: resolve_ev_plugged(&src) == Some(true),
        }]
    }
}

/// Lesesicht eines weiteren Autos: Config-Sicht des Autos ([`car_cfg`]), nur sein evcc-Ladepunkt als Quelle (keine
/// Hauptwallbox, kein TeslaMate/MQTT/HTTP, kein Merker des ersten Autos), eigene Anmeldung und Ziele im Zustand.
pub struct CarSources {
    pub inner: CtxSources,
    pub car: String,
}

impl CarSources {
    fn def(&self) -> Option<CarDef> {
        extra_cars(&self.inner.cfg()).into_iter().find(|c| c.id == self.car)
    }
}

impl EvSources for CarSources {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        let base = self.inner.cfg();
        let Some(def) = self.def() else { return base };
        car_cfg(&base, &def, &self.inner.car_loadpoints()).into()
    }
    fn optimizer_state(&self) -> Value {
        let mut st = self.inner.optimizer_state();
        let own = st.get("eosEvCars").and_then(|c| c.get(&self.car)).cloned().unwrap_or(Value::Null);
        if let Some(m) = st.as_object_mut() {
            m.insert("eosEv".into(), own.get("decision").cloned().unwrap_or(Value::Null));
            m.insert("evTargets".into(), own.get("targets").cloned().unwrap_or(Value::Null));
        }
        st
    }
    fn evcc_loadpoints(&self) -> Option<Value> {
        self.inner.evcc_loadpoints()
    }
    fn evcc_status(&self) -> Option<Value> {
        self.inner.evcc_status()
    }
}

/// Sicht für den Max-Stopp eines weiteren Autos: nur sein evcc-Ladepunkt (Ladestand, Stecker) und seine Ziele.
struct MaxStopSources {
    ctx: Ctx,
    car: String,
    loadpoint: f64,
}

impl EvSources for MaxStopSources {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        json!({"wallbox": {"type": "evcc"}, "optimizer": {"evEvccLoadpoint": self.loadpoint, "evSocSource": "evcc"}}).into()
    }
    fn optimizer_state(&self) -> Value {
        let st = (*self.ctx.state.get(Slice::Optimizer)).clone();
        let own = st.get("eosEvCars").and_then(|c| c.get(&self.car)).cloned().unwrap_or(Value::Null);
        json!({"evTargets": own.get("targets").cloned().unwrap_or(Value::Null)})
    }
    fn evcc_loadpoints(&self) -> Option<Value> {
        CtxSources::loadpoints_of(&self.ctx)
    }
    fn evcc_status(&self) -> Option<Value> {
        CtxSources::status_of(&self.ctx)
    }
}

/// `EvPlanInput` für ein weiteres Auto (Plan MEHRERE-AUTOS.md): wie [`EvPlan`], mit der Sicht des Autos.
pub struct CarPlan {
    base: EvPlan,
    pub car: String,
    pub loadpoint: f64,
}

impl CarPlan {
    fn src(&self) -> CarSources {
        CarSources { inner: self.base.src(), car: self.car.clone() }
    }
}

impl EvPlanInput for CarPlan {
    fn registration(&self, cfg: &Value, charge_start_supported: bool, plugged: Option<Value>, now_ms: f64) -> Value {
        compute_ev_registration(&self.src(), cfg, charge_start_supported, plugged, now_ms)
    }
    fn targets(&self, cfg: &Value, decision: Option<&Value>, value_supported: bool, now_ms: f64) -> Value {
        resolve_ev_targets(&self.src(), cfg, decision, value_supported, now_ms)
    }
    fn soc_for_eos(&self, now_ms: f64) -> Option<Value> {
        crate::ev_registration::ev_soc_for_eos(&self.src(), now_ms)
    }
    fn departure(&self, cfg: &Value, now_ms: f64) -> Value {
        self.base.departure(cfg, now_ms)
    }
    fn configured_max_soc_pct(&self, optimizer: &Value) -> Option<f64> {
        self.base.configured_max_soc_pct(optimizer)
    }
    fn effective_max_charge_w(&self, cfg: &Value) -> Option<f64> {
        self.base.effective_max_charge_w(cfg)
    }
    fn charge_rates(&self, args: &Value) -> Vec<f64> {
        self.base.charge_rates(args)
    }
    fn one_phase_charging_available(&self, cfg: &Value, loadpoints: &[Value]) -> bool {
        self.base.one_phase_charging_available(cfg, loadpoints)
    }
    fn bridge_config(&self, cfg: &Value) -> Value {
        self.base.bridge_config(cfg)
    }
    fn power_to_current_a(&self, power_w: f64, bridge_config: &Value) -> Option<f64> {
        self.base.power_to_current_a(power_w, bridge_config)
    }
    fn trips(&self, cfg: &Value, now_ms: f64) -> Vec<(f64, f64)> {
        self.base.trips(cfg, now_ms)
    }
    fn items(&self) -> Vec<EvPlanItem> {
        Vec::new()
    }
}

// ── Weitere Autos: je Auto eine eigene Brücke (Plan MEHRERE-AUTOS.md) ───────────────────────────────────────────────

/// Die Brücken der weiteren Autos (`optimizer.evCars`), je Auto eine [`EosEvccBridge`] mit der Config-Sicht des Autos,
/// der Lösung auf die Spalten des Autos abgebildet und eigenen Zustandsdateien. Sie laufen nacheinander im 30-s-Takt
/// des Dienstes (kein eigener Takt). Für jeden Ladepunkt ist genau eine Brücke zuständig. Der Deckel gilt für die Summe
/// aller Autos ([`ExtraBridges::grid_cap_for`], [`ExtraBridges::room_for`]): verteilt wird nach Rang (erstes Auto zuerst), angehoben erst, wenn die anderen
/// nachweislich gesenkt haben.
struct Slot {
    id: String,
    loadpoint: f64,
    bridge: EosEvccBridge,
    /// Auto ist aus `evCars` entfallen: die Brücke gibt frei, was DVhub gesetzt hat, und verschwindet dann.
    retiring: Arc<AtomicBool>,
}

pub struct ExtraBridges {
    ctx: Ctx,
    rt: Arc<EvRuntime>,
    /// Aktive Autos in der Reihenfolge von `evCars`, danach die abtretenden.
    slots: Mutex<Vec<Slot>>,
    /// Höchststrom je Ladepunkt vor DVhub (`ev_lpmax_<id>.json`).
    max: Mutex<HashMap<String, LoadpointMax>>,
}

/// Ein Auto im gemeinsamen Budget.
struct Share {
    id: String,
    /// Anteil nach Rang (W).
    target_w: f64,
    power: CarPower,
}

/// Unter dieser Leistung gilt ein Auto als nicht ladend (Eigenverbrauch der Box).
const CHARGING_MIN_W: f64 = 100.0;

/// Kennung `ev2<Ladepunkt>` → Ladepunkt (für Reste ohne Eintrag in `evCars`).
fn loadpoint_of_id(id: &str) -> Option<f64> {
    id.strip_prefix("ev2")?.parse::<u64>().ok().filter(|l| *l >= 1).map(|l| l as f64)
}

/// Zustandsdateien je weiterem Auto (`<Anfang><Kennung>.json`).
const STATE_FILES: [&str; 3] = ["ev_owned_", "ev_override_", "ev_lpmax_"];

/// Gibt es in einem Eigentumseintrag noch etwas, das DVhub zurückgeben muss (evcc-Rückkehr, Begrenzung, Phasen)?
/// Laufendes Laden aus dem Plan merkt [`EosEvccBridge::return_own_charge`] vorher als `restore` vor.
pub fn owned_needs_release(owned: &Value) -> bool {
    let list: Vec<&Value> = match owned {
        Value::Array(a) => a.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    };
    list.iter().any(|e| {
        let has = |k: &str| e.get(k).is_some_and(|v| !v.is_null() && *v != Value::Bool(false));
        has("restore")
            || has("origMaxCurrentA")
            || has("limitA")
            || has("limitTried")
            || has("limitOff")
            || has("gridCap")
            || has("phasesPrev")
    })
}

impl ExtraBridges {
    pub fn new(ctx: Ctx, rt: Arc<EvRuntime>) -> Arc<Self> {
        Arc::new(Self { ctx, rt, slots: Mutex::new(Vec::new()), max: Mutex::default() })
    }

    fn src(&self) -> CtxSources {
        CtxSources { ctx: self.ctx.clone(), rt: Arc::clone(&self.rt) }
    }

    /// Reste im Datenordner: Zustandsdateien eines Autos, das nicht mehr konfiguriert ist (Neustart nach Entfernen).
    fn leftover_ids(&self, want: &[CarDef]) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(&self.ctx.paths.data_dir) else { return Vec::new() };
        let mut ids: Vec<String> = rd
            .filter_map(Result::ok)
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                let id = STATE_FILES.iter().find_map(|p| n.strip_prefix(p))?.strip_suffix(".json")?.to_string();
                // Zum Löschen vorgemerkt zählt als weg, auch wenn die Datei noch liegt.
                let there = || dvhub_core::durable::read(&e.path()).is_ok();
                (loadpoint_of_id(&id).is_some() && !want.iter().any(|c| c.id == id) && there()).then_some(id)
            })
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Brücken an `optimizer.evCars` angleichen: neue anlegen; entfallene (auch Reste aus einem früheren Lauf) geben
    /// zuerst frei ([`Self::tick_all`]) und verschwinden erst, wenn nichts mehr zurückzugeben ist.
    pub fn sync(self: &Arc<Self>) {
        let cfg = self.src().cfg();
        let want = extra_cars(&cfg);
        let leftovers = self.leftover_ids(&want);
        let mut slots = lock(&self.slots);
        for s in slots.iter() {
            s.retiring.store(!want.iter().any(|c| c.id == s.id), Ordering::SeqCst);
        }
        for car in &want {
            if !slots.iter().any(|s| s.id == car.id) {
                let s = self.build(&car.id, car.loadpoint);
                slots.push(s);
            }
        }
        for id in leftovers {
            if !slots.iter().any(|s| s.id == id) {
                let lp = loadpoint_of_id(&id).unwrap_or(1.0);
                let s = self.build(&id, lp);
                s.retiring.store(true, Ordering::SeqCst);
                slots.push(s);
            }
        }
        // Reihenfolge: aktive in der Reihenfolge von evCars, danach die abtretenden.
        slots.sort_by_key(|s| {
            let r = s.retiring.load(Ordering::SeqCst);
            (r, want.iter().position(|c| c.id == s.id).unwrap_or(usize::MAX))
        });
        let own: Vec<(String, f64, EosEvccBridge)> = slots.iter().map(|s| (s.id.clone(), s.loadpoint, s.bridge.clone())).collect();
        drop(slots);
        // Was die erste Brücke an diesem Ladepunkt noch gemerkt hat (bisher fremder Ladepunkt), geht an die zuständige über.
        let Some(first) = lock(&self.rt.evcc_bridge).clone() else { return };
        for (id, lp, b) in own {
            if !self.owns_loadpoint(lp) {
                continue;
            }
            if let Some(e) = first.take_loadpoint(lp) {
                let a = |k: &str| e.get(k).and_then(Value::as_f64);
                if let (Some(orig_a), Some(sent)) = (a("origMaxCurrentA"), a("limitA")) {
                    let m = LoadpointMax { orig_a, sent_a: vec![sent] };
                    self.save_max(&id, Some(&m));
                    lock(&self.max).entry(id.clone()).or_insert(m);
                }
                b.adopt_loadpoint(lp, e);
            }
        }
    }

    /// Ist für diesen evcc-Ladepunkt die Brücke eines weiteren Autos zuständig? Der Ladepunkt des ersten Autos nie.
    pub fn owns_loadpoint(&self, lp: f64) -> bool {
        let here = lock(&self.slots).iter().any(|s| s.loadpoint == lp);
        here && {
            let cfg = self.src().cfg();
            let first = crate::eos_evcc_bridge::resolve_evcc_bridge_config(&cfg);
            first.charger != "evcc" || first.loadpoint != lp
        }
    }

    /// Brücke des weiteren Autos an diesem Ladepunkt.
    pub fn bridge_at(self: &Arc<Self>, lp: f64) -> Option<EosEvccBridge> {
        self.sync();
        if !self.owns_loadpoint(lp) {
            return None;
        }
        lock(&self.slots).iter().find(|s| s.loadpoint == lp).map(|s| s.bridge.clone())
    }

    /// Wie [`Self::bridge_at`], aber nur für ein noch eingetragenes Auto: die Brücke eines gerade entfernten (Rückgabe läuft
    /// noch) nimmt keine neuen Aufträge an (dvhub#34).
    pub fn active_bridge_at(self: &Arc<Self>, lp: f64) -> Option<EosEvccBridge> {
        let b = self.bridge_at(lp)?;
        let active = lock(&self.slots).iter().any(|s| s.loadpoint == lp && !s.retiring.load(Ordering::SeqCst));
        active.then_some(b)
    }

    fn max_file(&self, id: &str) -> PathBuf {
        self.ctx.paths.data_dir.join(format!("ev_lpmax_{id}.json"))
    }

    fn save_max(&self, id: &str, m: Option<&LoadpointMax>) {
        if let Err(e) = write_state_file(&self.ctx, &self.max_file(id), m.map(LoadpointMax::to_value).as_ref()) {
            self.ctx.events.push("ev_owned_persist_error", json!({"error": e}), Severity::Warn);
        }
    }

    /// DVhub sendet gleich `amps` an den Ladepunkt: beim ersten Mal den bis dahin gemeldeten Höchststrom merken.
    fn note_max(&self, id: &str, lp: f64, amps: f64) {
        let reported =
            self.raw_loadpoints().iter().find(|l| number_undef_marke(l.get("id")) == lp).map(|l| number_undef_marke(l.get("maxCurrentA")));
        let changed = {
            let mut g = lock(&self.max);
            match g.get_mut(id) {
                Some(m) => m.note(amps).then(|| m.clone()),
                None => reported.filter(|a| a.is_finite() && *a > 0.0).map(|orig_a| {
                    let m = LoadpointMax { orig_a, sent_a: vec![amps] };
                    g.insert(id.to_string(), m.clone());
                    m
                }),
            }
        };
        if let Some(m) = changed {
            self.save_max(id, Some(&m));
        }
    }

    fn raw_loadpoints(&self) -> Vec<Value> {
        self.src().evcc_loadpoints().and_then(|l| l.as_array().cloned()).unwrap_or_default()
    }

    /// Ladepunkte mit dem Höchststrom vor DVhub. Meldet evcc einen fremden Wert, hat ihn jemand umgestellt: der gilt neu.
    fn max_loadpoints(&self) -> Vec<Value> {
        let mut lps = self.raw_loadpoints();
        for l in &mut lps {
            let (id, rep) = (format!("ev2{}", number_undef_marke(l.get("id"))), number_undef_marke(l.get("maxCurrentA")));
            let Some(m) = lock(&self.max).get(&id).cloned() else { continue };
            if rep.is_finite() && !m.explains(rep) {
                lock(&self.max).remove(&id);
                self.save_max(&id, None);
            } else {
                l["maxCurrentA"] = dvhub_config::js::num(m.orig_a);
            }
        }
        lps
    }

    /// Wie [`Self::max_loadpoints`], dazu die Phasenzahl vor DVhub (für die Config-Sicht der Autos).
    pub fn cfg_loadpoints(&self) -> Vec<Value> {
        let mut lps = self.max_loadpoints();
        let own: Vec<(f64, EosEvccBridge)> = lock(&self.slots).iter().map(|s| (s.loadpoint, s.bridge.clone())).collect();
        for l in &mut lps {
            let lp = number_undef_marke(l.get("id"));
            if let Some(p) = own.iter().find(|(o, _)| *o == lp).and_then(|(_, b)| b.customer_phase_setting(lp)) {
                l["phasesConfigured"] = dvhub_config::js::num(p);
            }
        }
        lps
    }

    /// Alle Brücken (aktive in Reihenfolge von `evCars`, dann abtretende).
    pub fn all(&self) -> Vec<(String, EosEvccBridge)> {
        lock(&self.slots).iter().map(|s| (s.id.clone(), s.bridge.clone())).collect()
    }

    /// Nur die konfigurierten Autos.
    fn active(&self) -> Vec<(String, EosEvccBridge)> {
        lock(&self.slots).iter().filter(|s| !s.retiring.load(Ordering::SeqCst)).map(|s| (s.id.clone(), s.bridge.clone())).collect()
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.slots).is_empty()
    }

    /// Kennungen, die gerade freigeben (nicht mehr konfiguriert).
    pub fn retiring_ids(&self) -> Vec<String> {
        lock(&self.slots).iter().filter(|s| s.retiring.load(Ordering::SeqCst)).map(|s| s.id.clone()).collect()
    }

    fn build(self: &Arc<Self>, id: &str, loadpoint: f64) -> Slot {
        let ctx = &self.ctx;
        // Zuletzt gültige Config-Sicht des Autos (für das Freigeben, wenn sein Eintrag entfällt).
        let last_cfg: Arc<Mutex<Option<Value>>> = Arc::default();
        let retiring = Arc::new(AtomicBool::new(false));
        let me = Arc::clone(self);
        let car_id = id.to_string();
        let (last, ret) = (last_cfg, Arc::clone(&retiring));
        let get_cfg = Arc::new(move || {
            let src = me.src();
            let base = src.cfg();
            let lps = me.cfg_loadpoints();
            let def = extra_cars(&base).into_iter().find(|c| c.id == car_id);
            match def {
                Some(def) if !ret.load(Ordering::SeqCst) => {
                    let v = car_cfg(&base, &def, &lps);
                    *lock(&last) = Some(v.clone());
                    v.into()
                }
                _ => {
                    // Auto entfallen: Steuerung aus (wie `evEvccControl=false` beim ersten Auto) auf der letzten Sicht des Autos.
                    let mut v = lock(&last).clone().unwrap_or_else(|| {
                        car_cfg(&base, &CarDef { id: car_id.clone(), loadpoint, settings: serde_json::Map::new() }, &lps)
                    });
                    v["optimizer"]["evEvccControl"] = Value::Bool(false);
                    v.into()
                }
            }
        });
        let c = ctx.clone();
        let car_id = id.to_string();
        let get_solution = Arc::new(move |_limit: usize| {
            let s = c.ports.eos_solution.get();
            let car_id = car_id.clone();
            Box::pin(async move { Ok(s.latest_solution().await.map(|sol| map_solution_to_car(sol, &car_id))) })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<Value>, String>> + Send>>
        });
        let c = ctx.clone();
        let get_charger = Arc::new(move |cfg: &Value, bc: &BridgeConfig| c.ports.charger_adapters.get().get(cfg, &bc.to_value()));
        let mut d = BridgeDeps::new(get_cfg, get_solution, get_charger);
        let me = Arc::clone(self);
        let car_id = id.to_string();
        // Gemeinsames Budget und die eigene Netzanschluss-Grenze des Ladepunkts (`wallbox:evcc:<n>`), die kleinere gilt. Wer
        // Vorrang hat, steht bei jeder Abfrage in der aktuellen Config, nicht beim Anlegen.
        d.get_grid_cap_w = Arc::new(move || {
            let own = device_cap_w(&me.ctx, &format!("wallbox:evcc:{loadpoint}"));
            [me.grid_cap_for(&car_id), own].into_iter().flatten().reduce(f64::min)
        });
        let me = Arc::clone(self);
        let car_id = id.to_string();
        d.get_room_w = Arc::new(move || me.room_for(&car_id));
        d.foreign_loadpoint = Arc::new(move |lp| lp != loadpoint);
        let me = Arc::clone(self);
        let car_id = id.to_string();
        d.note_max_current = Arc::new(move |lp, a| me.note_max(&car_id, lp, a));
        let c = ctx.clone();
        d.victron_blocked = Arc::new(move |cfg| victron_blocked(&c, cfg));
        let c = ctx.clone();
        d.get_device_cap_w = Arc::new(move |dev| device_cap_w(&c, dev));
        let c = ctx.clone();
        d.get_limits_known = Arc::new(move || c.ports.p14a_view.get().limits_known());
        let me = Arc::clone(self);
        d.get_evcc_loadpoints = Arc::new(move || Ok(me.max_loadpoints()));
        let me = Arc::clone(self);
        d.get_evcc_polled_at = Arc::new(move || me.src().evcc_status().and_then(|s| s.get("lastPolledAt").and_then(Value::as_f64)));
        let c = ctx.clone();
        d.is_pro_active = Arc::new(move || c.license.status().pro);
        let c = ctx.clone();
        d.is_paused =
            Arc::new(move || c.ports.ctrl_view.get().get("discretionaryWritesPaused") == Some(Value::Bool(true)) || c.gate.is_halted());
        // Höchst-Ladestand des Autos (dvhub#34): eigener Merker, Ladestand aus dem eigenen Ladepunkt, Ziel aus `eosEvCars.<id>`.
        // Schlanke Sicht ohne `rt.extras` und ohne Brückenzustand: der Abruf läuft auch aus `get_status` heraus.
        let c = ctx.clone();
        let car_id = id.to_string();
        let max_stop = Arc::new(Mutex::new(MaxStopSoc::new()));
        d.get_ev_max_stop = Arc::new(move || {
            let src = MaxStopSources { ctx: c.clone(), car: car_id.clone(), loadpoint };
            let reading = lock(&max_stop).resolve(&src, wall_ms(&c));
            let max = crate::ev_targets::ev_max_stop_soc_pct(&src.optimizer_state())?;
            Some(json!({ "maxSocPct": max, "socPct": reading.and_then(|x| x.get("pct").cloned()).unwrap_or(Value::Null) }))
        });
        let c = ctx.clone();
        d.push_log = Arc::new(move |event, data, _level| c.events.push(event, data, Severity::Info));
        let c = ctx.clone();
        d.now = Arc::new(move || wall_ms(&c));
        let ov = ctx.paths.data_dir.join(format!("ev_override_{id}.json"));
        let ow = ctx.paths.data_dir.join(format!("ev_owned_{id}.json"));
        let p = ov.clone();
        d.load_override = Arc::new(move || read_state_file(&p));
        let c = ctx.clone();
        d.save_override = Arc::new(move |v| write_state_file(&c, &ov, v));
        let p = ow.clone();
        d.load_owned = Arc::new(move || read_state_file(&p));
        let c = ctx.clone();
        d.save_owned = Arc::new(move |v| write_state_file(&c, &ow, v));
        if let Some(m) = read_state_file(&self.max_file(id)).as_ref().and_then(LoadpointMax::from_value) {
            lock(&self.max).entry(id.to_string()).or_insert(m);
        }
        Slot { id: id.to_string(), loadpoint, bridge: EosEvccBridge::new(d), retiring }
    }

    /// Gilt gerade ein gemeinsamer Deckel für mehrere Autos?
    pub fn shares_budget(&self) -> bool {
        !self.is_empty() && wallbox_total_cap_w(&self.ctx).is_some()
    }

    /// Alle Autos in der Rangfolge: erstes Auto, `evCars` in Listenreihenfolge (live aus der Config), dann entfallene.
    fn ranked(&self) -> Vec<(String, Option<EosEvccBridge>)> {
        let want: Vec<String> = extra_cars(&self.src().cfg()).into_iter().map(|c| c.id).collect();
        let mut extra = self.all();
        extra.sort_by_key(|(id, _)| want.iter().position(|w| w == id).unwrap_or(usize::MAX));
        let mut out = vec![(FIRST_CAR_ID.to_string(), lock(&self.rt.evcc_bridge).clone())];
        out.extend(extra.into_iter().map(|(id, b)| (id, Some(b))));
        out
    }

    /// Gesamtdeckel nach Rang verteilen. Wer nichts laden will, bekommt nur, was die anderen nicht brauchen.
    fn shares(&self, total: f64) -> Vec<Share> {
        let first_measured = || {
            let lp = crate::cars::first_loadpoint(&self.src().cfg());
            let w = self
                .raw_loadpoints()
                .iter()
                .find(|l| number_undef_marke(l.get("id")) == lp)
                .map(|l| number_undef_marke(l.get("chargePowerW")));
            let w = w.filter(|w| w.is_finite()).unwrap_or(0.0).max(0.0);
            CarPower { bound_w: Some(w), possible_w: w, measured_w: w }
        };
        let mut rest = total;
        let mut rows: Vec<(String, f64, f64, CarPower)> = Vec::new();
        for (id, b) in self.ranked() {
            let power = b.as_ref().map_or_else(first_measured, EosEvccBridge::car_power);
            let demand = b.as_ref().map_or(0.0, |b| b.demand_w(rest));
            rows.push((id, rest, demand, power));
            rest = (rest - demand.max(power.measured_w)).max(0.0);
        }
        (0..rows.len())
            .map(|i| {
                let (id, before, demand, power) = &rows[i];
                let later: f64 = if *demand > 0.0 { 0.0 } else { rows[i + 1..].iter().map(|r| r.2).sum() };
                Share { id: id.clone(), target_w: (before - later).max(0.0), power: *power }
            })
            .collect()
    }

    /// Anteil eines Autos am gemeinsamen Deckel nach Rang (W), ohne die Wartezeit aufs Absenken. `None` = kein Deckel.
    pub fn grid_cap_for(&self, car_id: &str) -> Option<f64> {
        let total = wallbox_total_cap_w(&self.ctx)?;
        self.shares(total).into_iter().find(|s| s.id == car_id).map(|s| s.target_w)
    }

    /// Erst senken, dann anheben: wie viel ein Auto jetzt ziehen darf, weil die anderen nachweislich (Befehl quittiert und
    /// Messung) Platz lassen (W). Was es schon zieht, darf es behalten; gekürzt wird nur über [`Self::grid_cap_for`].
    pub fn room_for(&self, car_id: &str) -> Option<f64> {
        let total = wallbox_total_cap_w(&self.ctx)?;
        let (me, others): (Vec<Share>, Vec<Share>) = self.shares(total).into_iter().partition(|s| s.id == car_id);
        let p = me.first().map(|s| s.power).unwrap_or_default();
        let drawing = if p.measured_w >= CHARGING_MIN_W { p.bound_w.unwrap_or(0.0).max(p.measured_w) } else { 0.0 };
        Some((total - others.iter().map(|s| s.power.possible_w).sum::<f64>()).max(drawing).max(0.0))
    }

    /// Wartete das erste Auto auf das Absenken der anderen, bekommt es die frei gewordene Leistung gleich.
    async fn raise_first(&self, before: Option<f64>) -> Option<Value> {
        let (before, now) = (before?, self.room_for(FIRST_CAR_ID)?);
        let first = lock(&self.rt.evcc_bridge).clone().filter(|_| now > before)?;
        let r = first.tick(false).await;
        (r.get("error").and_then(Value::as_str) != Some("busy")).then_some(r)
    }

    /// Die weiteren Autos direkt nach dem Takt des ersten.
    pub async fn tick_after_first(self: &Arc<Self>) {
        let before = if self.shares_budget() { self.room_for(FIRST_CAR_ID) } else { None };
        self.tick_all().await;
        let _ = self.raise_first(before).await;
    }

    /// Ein Takt aller weiteren Brücken nacheinander. Entfallene Autos geben zuerst frei (Steuerung aus, derselbe Weg wie
    /// beim ersten Auto, Schreibtor inbegriffen); ist etwas nicht gelungen, bleibt die Brücke und es folgt der nächste Takt.
    pub async fn tick_all(self: &Arc<Self>) {
        self.sync();
        let retiring = self.retiring_ids();
        for id in &retiring {
            self.release_one(id).await;
        }
        for (_, b) in self.active() {
            b.tick(false).await;
        }
    }

    /// Ein entfallenes Auto freigeben; ist nichts mehr zurückzugeben, Brücke und Zustandsdateien entfernen.
    async fn release_one(&self, id: &str) {
        let Some(b) = lock(&self.slots).iter().find(|s| s.id == id).map(|s| s.bridge.clone()) else { return };
        if !b.get_override().is_null() {
            let _ = b.clear_override().await;
        }
        b.return_own_charge();
        let _ = b.tick(true).await;
        b.return_phases().await;
        self.return_max(id, &b).await;
        let dir = &self.ctx.paths.data_dir;
        let owned = read_state_file(&dir.join(format!("ev_owned_{id}.json"))).unwrap_or(Value::Null);
        let clean =
            !owned_needs_release(&owned) && !b.has_pending_restore() && b.get_override().is_null() && !lock(&self.max).contains_key(id);
        if clean {
            b.stop();
            lock(&self.slots).retain(|s| s.id != id);
            for f in [format!("ev_owned_{id}.json"), format!("ev_override_{id}.json")] {
                dvhub_core::durable::later(&dir.join(f), None, false, dvhub_core::durable::Flush::Full, |_| ());
            }
            self.ctx.events.push("ev_car_released", json!({"car": id}), Severity::Info);
        } else {
            self.ctx.events.push("ev_car_release_retry", json!({"car": id}), Severity::Warn);
        }
    }

    /// Von DVhub verstellten Höchststrom des Ladepunkts zurückgeben; gelingt es nicht, folgt der nächste Takt.
    async fn return_max(&self, id: &str, b: &EosEvccBridge) {
        let Some(lp) = loadpoint_of_id(id) else { return };
        // Verwirft den Merker, wenn jemand den Wert in evcc selbst umgestellt hat.
        let lps = self.max_loadpoints();
        let Some(m) = lock(&self.max).get(id).cloned() else { return };
        // Gehört der Ladepunkt jetzt dem ersten Auto, stellt dieses den Strom selbst.
        let gone = !self.owns_loadpoint(lp) || (!lps.is_empty() && !lps.iter().any(|l| number_undef_marke(l.get("id")) == lp));
        if gone || b.return_max_current(m.orig_a).await {
            lock(&self.max).remove(id);
            self.save_max(id, None);
        }
    }

    /// Not-Halt: jedes weitere Auto stoppt (im selben Task wie das erste, sonst sperrt das Tor die Writes).
    pub async fn emergency_stop_all(&self) -> Value {
        let mut out = serde_json::Map::new();
        for (id, b) in self.all() {
            out.insert(id, b.emergency_stop_checked().await);
        }
        Value::Object(out)
    }

    /// Auch entfallene Autos: solange sie nicht freigegeben sind, setzt nur ihre Brücke eine Grenze durch.
    pub async fn apply_all(&self) -> Value {
        let mut out = serde_json::Map::new();
        for (id, b) in self.all() {
            out.insert(id, b.apply().await);
        }
        Value::Object(out)
    }

    /// Grenzen haben sich geändert (§14a, Netzanschluss): alle Brücken gleichzeitig, nicht nacheinander.
    pub async fn limits_changed_all(&self) {
        let mut set = tokio::task::JoinSet::new();
        for (_, b) in self.all() {
            set.spawn(async move {
                let _ = b.limits_changed().await;
            });
        }
        while set.join_next().await.is_some() {}
    }

    /// Status je weiteres Auto (`GET /api/ev` → `cars`).
    pub fn statuses(&self) -> Value {
        Value::Object(self.active().into_iter().map(|(id, b)| (id, b.get_status())).collect())
    }

    pub fn stop_all(&self) {
        for (_, b) in self.all() {
            b.stop();
        }
    }
}

/// Lösung für die Brücke eines weiteren Autos: seine Spalten (`evCars.<Kennung>`) als `evChargeFactor`/`evSocPct`.
pub fn map_solution_to_car(mut solution: Value, car: &str) -> Value {
    if let Some(rows) = solution.get_mut("rows").and_then(Value::as_array_mut) {
        for r in rows {
            let own = r.get("evCars").and_then(|c| c.get(car)).cloned().unwrap_or(Value::Null);
            if let Some(m) = r.as_object_mut() {
                m.insert("evChargeFactor".into(), own.get("chargeFactor").cloned().unwrap_or(Value::Null));
                m.insert("evSocPct".into(), own.get("socPct").cloned().unwrap_or(Value::Null));
                m.remove("evLimitW");
            }
        }
    }
    solution
}

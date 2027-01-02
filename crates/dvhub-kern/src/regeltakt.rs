//! Regeltakt: Zeitplan-Auswertung (`evaluateSchedule`), Schreib-Kette (`applyControlTarget`) und DV-Einspeise-Flag.
//!
//! Port von Node `schedule-eval.js` (`createScheduleEvaluator`) @84694cce. Der Zustand bleibt in Node-Form
//! (`state.schedule`, `state.ctrl` als JSON), damit `/api/status`, `/api/schedule` und `config.json` wortgleich bleiben.
//! Geschrieben wird nur über das Schreibtor (`ctx.gate`, Gerät `inverter`) bzw. den Akku-Aktuator-Port.
//!
//! **Eine Sperre statt Node-Verschränkung:** Node läuft einfädig und verschränkt nur an `await`. Hier hält
//! [`Kern`] den Zustand hinter einer `tokio::sync::Mutex`; ein Takt, ein Write von Hand und der Not-Halt laufen
//! nacheinander (nie ineinander). Abweichung in `docs/abweichungen/P02.md` (P02-1).
//!
//! **Uhr:** ein `now_ms` (Wanduhr) je Takt bzw. Write, Abstände (Keepalive „seit dem letzten Write“) monoton über
//! [`dvhub_core::Clock::mono`] (A11; Node liest `Date.now()` je Stufe neu, P5-7).
//!
//! Was andere Pakete liefern (Netzstrom-Sperre `dvhub-grid`, Netzanschluss `dvhub-grid`, Peak Shaving `dvhub-grid`, Mehr-GX `dvhub-grid`, §14a `dvhub-grid`,
//! Börsenautomatik `dvhub-iface`, Speichern der Regeln `dvhub-store`, …), kommt über [`ControlHooks`] mit Leer-Vorgaben, bis `dvhub` die
//! Ports verdrahtet.

use dvhub_config::js::{to_number, truthy};
use dvhub_control::not_halt::{self, NotHaltPolicy};
use dvhub_control::schedule_eval as se;
use dvhub_control::schedule_runtime as sr;
use dvhub_core::ports::{ApplyOptions, BatteryTarget, ControlEvent};
use dvhub_core::{Ctx, Severity, Slice};
use dvhub_gate::{ConstraintSet, GateOp};
use dvhub_record::write::{Action, EngValue, Kind, Loop, Outcome, Tick};
use serde_json::{Map, Value, json};
use std::sync::{Arc, RwLock};
use std::time::Instant;

/// Erzwungener Export ab hier (−1000 W): darunter gilt ein negativer Sollwert als Netzentladung.
pub const FORCED_EXPORT_THRESHOLD_W: f64 = -1000.0;
/// Untergrenze des Puffers bei der Abregelung.
pub const CURTAILMENT_BUFFER_LIMIT_W: f64 = FORCED_EXPORT_THRESHOLD_W;
/// Keepalive-Protokoll höchstens einmal je Minute je Ziel.
pub const KEEPALIVE_LOG_THROTTLE_MS: f64 = 60_000.0;
/// Auffrischungen ohne Wertwechsel als eine Zeile je Zeitraum ins Schreibprotokoll (Anzahl, letzter Zeitpunkt).
pub const KEEPALIVE_ROW_MS: f64 = 900_000.0;
/// Abstand unter der gemessenen Netto-Last beim Halten der Reserve (A-P09-43).
const RESERVE_HOLD_MARGIN_W: f64 = 50.0;
/// Vorgabe für `optimizer.eosGridHoldMarginW`: so viel der Last trägt beim Halten der Akku.
const HOLD_MARGIN_W: f64 = 50.0;
/// Dieselbe Einstellung als Puffer gegen Netzladen, wo es verboten ist (Sungrow): ohne eigenen Wert größer, weil die Last
/// zwischen zwei Takten fallen kann und der Rest sonst aus dem Netz in den Akku liefe.
const NO_GRID_CHARGE_MARGIN_W: f64 = 300.0;
/// Mindestabstand beim Halten, wenn der Akku voll und die Einspeisung gesperrt ist: Die Solarregler liefern dann nur, was
/// abgenommen wird. Nähme das Netz die ganze Last, bliebe die PV gedrosselt.
const HOLD_MARGIN_FULL_W: f64 = 100.0;
/// Ab diesem Ladestand gilt der Akku beim Halten als voll (kurz vor 100 % nimmt er schon weniger auf).
const HOLD_FULL_SOC_PCT: f64 = 95.0;
/// Flüchtiges ESS-Register (Victron 2716): nur mit Keepalive ≤ 60 s.
pub const VOLATILE_SETPOINT_ADDR: f64 = 2716.0;
/// Gerätename im Schreibtor (Node `INVERTER_GATE_DEVICE`).
pub const INVERTER_DEVICE: &str = "inverter";
/// Ziele, die `applyControlTarget` kennt.
pub const TARGETS: [&str; 5] = ["gridSetpointW", "chargeCurrentA", "minSocPct", "feedExcessDcPv", "maxDischargeW"];

/// Gemeinsame Höchstwerte (Node `server-utils.js`).
pub const MAX_GRID_SETPOINT_W: f64 = 100_000.0;
pub const MAX_MINSOC_PCT: f64 = 100.0;
pub const MAX_BATTERY_DISCHARGE_W: f64 = 30_000.0;
pub const MAX_CHARGE_CURRENT_A: f64 = 1000.0;

/// Node `controlWriteBoundsError(target, value)`: `None` = im Rahmen, sonst `{error, max?}`.
pub fn control_write_bounds_error(target: &str, v: f64) -> Option<Value> {
    if !v.is_finite() {
        return Some(json!({"error": "value_not_finite"}));
    }
    match target {
        "gridSetpointW" if v.abs() > MAX_GRID_SETPOINT_W => Some(json!({"error": "value_out_of_range", "max": MAX_GRID_SETPOINT_W})),
        "chargeCurrentA" if v.abs() > MAX_CHARGE_CURRENT_A => {
            Some(json!({"error": "charge_current_out_of_range", "max": MAX_CHARGE_CURRENT_A}))
        }
        "maxDischargeW" if v != -1.0 && !(0.0..=MAX_BATTERY_DISCHARGE_W).contains(&v) => {
            Some(json!({"error": "max_discharge_out_of_range", "max": MAX_BATTERY_DISCHARGE_W}))
        }
        "feedExcessDcPv" if v != 0.0 && v != 1.0 => Some(json!({"error": "feed_excess_flag_must_be_0_or_1"})),
        _ => None,
    }
}

/// Node `clampMinSoc(value, floorPct)`: in `[floor, 100]`, auf 5-%-Schritte, nie unter den Boden.
pub fn clamp_min_soc(value: f64, floor_pct: f64) -> (f64, bool) {
    let lo = dvhub_control::js::max(0.0, if floor_pct.is_finite() { floor_pct } else { 0.0 });
    let c = if value.is_finite() { dvhub_control::js::min(MAX_MINSOC_PCT, dvhub_control::js::max(lo, value)) } else { lo };
    let mut snapped = dvhub_types::js::math_round(c / 5.0) * 5.0;
    if snapped < lo {
        snapped = dvhub_control::js::min(MAX_MINSOC_PCT, (lo / 5.0).ceil() * 5.0);
    }
    (snapped, snapped != value)
}

/// Lokale Minute des Tages (Europe/Berlin; Node `localMinutesOfDay`). Andere Zeitzonen: siehe P02-2.
pub fn local_minutes_of_day(now_ms: i64) -> u32 {
    let local = now_ms + dvhub_types::tz::berlin_offset_ms(now_ms);
    (local.rem_euclid(86_400_000) / 60_000) as u32
}

/// Herkunft eines Netz-Sollwerts aus dem Plan (Node `planOrigin`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Origin {
    pub eos_grid_charge: bool,
    /// `{planAt, _stored}` einer wiederhergestellten Regel.
    pub stored_plan: Option<Value>,
}

/// Was andere Pakete für den Takt liefern. Leer-Vorgaben verhalten sich wie Node ohne den jeweiligen Dienst.
pub trait ControlHooks: Send + Sync {
    /// Netzstrom im Akku gesperrt (`dvhub-grid` `gridShare.isLocked`).
    fn grid_share_locked(&self) -> bool {
        false
    }
    /// Decke des positiven Sollwerts durch den Netzanschluss (`dvhub-grid` `gridConnection.batteryCeilingW`).
    fn battery_ceiling_w(&self) -> Option<f64> {
        None
    }
    /// Entlade-Boden „Akku zuerst“ (`dvhub-grid` `gridConnection.dischargeFloorW`).
    fn discharge_floor_w(&self) -> Option<f64> {
        None
    }
    /// Merker der Akku-Hilfe (`dvhub-grid` `gridConnection.persistedRestoreW`).
    fn persisted_restore_w(&self) -> Option<f64> {
        None
    }
    /// Peak-Shaving-Deckel des Netz-Sollwerts (`dvhub-grid` `clampGridSetpoint`): `None` = nicht aktiv; sonst
    /// `(neuer Wert, gedeckelt, mode, reason, Protokollfelder)`.
    fn peak_shaving_clamp(&self, _cfg: &Value, _value: f64, _source: &str) -> Option<PeakClamp> {
        None
    }
    /// §14a-Anteil des Akkus am Budget (`dvhub-grid`; Node `state.ctrl.p14aBatteryGridW`).
    fn p14a_battery_grid_w(&self) -> Option<f64> {
        None
    }
    /// §14a-Deckel der Wallbox (Node `state.ctrl.p14aWallboxCapW`).
    fn p14a_wallbox_cap_w(&self) -> Option<f64> {
        None
    }
    /// Echter SoC für Stopp-Bedingungen (`dvhub-sungrow` Sungrow fensterrelativ → echt; sonst `victron.soc`).
    fn planning_soc_pct(&self, victron: &Value) -> Option<Value> {
        victron.get("soc").cloned()
    }
    /// SoC für den Entlade-Boden (`dvhub-sungrow`: niedrigerer der beiden WR).
    fn floor_soc_pct(&self, victron: &Value) -> Option<Value> {
        victron.get("soc").cloned()
    }
    /// Akku-Kapazität/Ladeleistung für die Live-SoC-Reserve (Mehr-GX `dvhub-grid`: beide Akkus).
    fn planning_cfg(&self, cfg: &Value) -> Value {
        cfg.clone()
    }
    /// Kleine Börsenautomatik neu planen (`dvhub-iface`); liefert die neuen Regeln oder `None` (nichts geändert).
    fn regenerate_market_automation(&self, _now_ms: i64, _rules: &[Value]) -> Option<Vec<Value>> {
        None
    }
    /// Regeln und Standardwerte speichern (`dvhub-store` `StoreSchedulePersist`, Node `persistConfig`).
    fn persist_config(&self, _source: &str, _rules: &[Value], _schedule_config: &Value) {}
    /// Takt-Teile von `dvhub-grid` mit Kern-Zugang (Mehr-GX-Übergabe, Peak-Shaving-Entladetakt, eingebaute Funktion). Vorgabe: nichts.
    fn grid_takt(&self) -> Arc<dyn dvhub_core::ports::GridTakt> {
        Arc::new(dvhub_core::ports::NoGridTakt)
    }
    /// EOS-Schwelle je Takt vor dem Schreiben von `gridSetpointW` (Node `eosThreshold.tick(rule|null)`, `dvhub-grid`);
    /// Ergebnis → `state.ctrl.eosThreshold`. `Null` = keine Schwelle.
    fn eos_threshold_tick(&self, _rule: Option<&Value>) -> Value {
        Value::Null
    }
    /// Feste Einspeisegrenze als Regelschleife (Node `ctx.feedInCap.limitForLoop()`, `dvhub-watch`): Grenze in W, `None` = aus.
    fn feed_in_cap_limit_w(&self) -> Option<f64> {
        None
    }
    /// Zähler frisch laut Einspeisegrenzen-Dienst (Node `ctx.feedInCap.meterFresh()`); `None` = Dienst fehlt →
    /// eigene Prüfung (`meter.ok` und jünger als 15 s).
    fn feed_in_cap_meter_fresh(&self) -> Option<bool> {
        None
    }
    /// Gibt es einen Begrenzer für die DV-Teilvorgabe (Node `!!ctx.feedInLimit`)? Ohne ihn regelt eine
    /// LUOX-Teilvorgabe ganz ab (`dv_partial_as_off`).
    fn has_dv_source_limit(&self) -> bool {
        false
    }
    /// Node `ctx.feedInLimit.set('dv', w)`; `None` = kein Begrenzer.
    fn dv_source_limit(&self, _w: Option<f64>) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>> {
        None
    }
    /// Mehr-GX-Übergabe am harten Boden (Node `floorHandoff.onFloorHold`, schedule-eval 2410): neuer Wert oder `None`.
    fn floor_hold(&self, _cfg: &Value, _req: &Value, _kern_state: &Value) -> Option<f64> {
        None
    }
    /// Node `floorHandoff.isStopRestore(value)` (schedule-eval 1966): Einmal-Rücknahme am Not-Halt-Tor.
    fn floor_stop_restore(&self, _value: f64) -> bool {
        false
    }
}

/// Ergebnis des Peak-Shaving-Deckels (Typ liegt in `dvhub-core`, damit `dvhub-grid` ihn liefern kann).
pub use dvhub_core::ports::PeakClamp;

impl Origin {
    /// Node `origin` eines Aufrufers (`{eosGridCharge, storedPlan}`); alles andere = leer.
    pub fn from_value(v: &Value) -> Self {
        let o = Some(v).filter(|o| o.is_object());
        Self {
            eos_grid_charge: o.and_then(|o| o.get("eosGridCharge")) == Some(&Value::Bool(true)),
            stored_plan: o.and_then(|o| o.get("storedPlan")).filter(|p| !p.is_null()).cloned(),
        }
    }
}

/// Kern-Zugang für [`dvhub_core::ports::GridTakt`] während des Takts (Kern-Sperre gehalten).
struct TaktZugang<'a> {
    kern: &'a Kern,
    st: &'a mut KernState,
}

#[async_trait::async_trait]
impl dvhub_core::ports::KernTakt for TaktZugang<'_> {
    async fn apply_control_target(&mut self, target: &str, value: f64, source: &str, origin: &Value) -> Value {
        let origin = Origin::from_value(origin);
        Box::pin(self.kern.apply_control_target(self.st, target, value, source, &origin)).await
    }
    fn ctrl_get(&self, key: &str) -> Option<Value> {
        self.st.ctrl_get(key).cloned()
    }
    fn ctrl_set(&mut self, key: &str, value: Value) {
        self.st.set_ctrl(key, value);
    }
    fn last_write(&self, target: &str) -> Option<Value> {
        self.st.last_write(target).cloned()
    }
    fn forget_last_write(&mut self, target: &str) {
        self.st.last_write_remove(target);
    }
    fn device_write_gate(&mut self, cfg: &Value) -> Option<String> {
        self.kern.device_write_gate(self.st, cfg)
    }
}

/// Leer-Hooks.
pub struct NoHooks;
impl ControlHooks for NoHooks {}

/// Hooks aus den Ports in `ctx.ports` (`dvhub`): `dvhub-grid` `grid_hooks`, `soc_hooks` (in `dvhub` als `PlanungsKette` über Sungrow oder Grid; Port in `dvhub-core`), `dvhub-iface`
/// `market_automation`, `dvhub-store` `schedule_persist`. Je Aufruf frisch geholt, damit spät verdrahtete oder ersetzte Ports
/// sofort gelten. Vorgabe des Kerns; mit [`Kern::set_hooks`] weiter ersetzbar (Tests).
pub struct PortHooks(pub dvhub_core::ports::Ports);
impl ControlHooks for PortHooks {
    fn grid_share_locked(&self) -> bool {
        self.0.grid_hooks.get().grid_share_locked()
    }
    fn battery_ceiling_w(&self) -> Option<f64> {
        self.0.grid_hooks.get().battery_ceiling_w()
    }
    fn discharge_floor_w(&self) -> Option<f64> {
        self.0.grid_hooks.get().discharge_floor_w()
    }
    fn persisted_restore_w(&self) -> Option<f64> {
        self.0.grid_hooks.get().persisted_restore_w()
    }
    fn peak_shaving_clamp(&self, cfg: &Value, value: f64, source: &str) -> Option<PeakClamp> {
        self.0.grid_hooks.get().peak_shaving_clamp(cfg, value, source)
    }
    fn p14a_battery_grid_w(&self) -> Option<f64> {
        self.0.grid_hooks.get().p14a_battery_grid_w()
    }
    fn p14a_wallbox_cap_w(&self) -> Option<f64> {
        self.0.grid_hooks.get().p14a_wallbox_cap_w()
    }
    fn planning_soc_pct(&self, victron: &Value) -> Option<Value> {
        self.0.soc_hooks.get().planning_soc_pct(victron)
    }
    fn floor_soc_pct(&self, victron: &Value) -> Option<Value> {
        self.0.soc_hooks.get().floor_soc_pct(victron)
    }
    /// Node `multi-gx/planning.js#planningCfg`: zuerst der Sungrow-Zweig (`dvhub-sungrow`, zwei WR); liefert er etwas, ist der
    /// Mehr-GX-Zweig (`dvhub-grid`) ausgeschlossen.
    fn planning_cfg(&self, cfg: &Value) -> Value {
        match self.0.soc_hooks.get().planning_cfg(cfg) {
            Some(c) => c,
            None => self.0.grid_hooks.get().planning_cfg(cfg),
        }
    }
    fn regenerate_market_automation(&self, now_ms: i64, rules: &[Value]) -> Option<Vec<Value>> {
        self.0.market_automation.get().regenerate(now_ms, rules)
    }
    fn persist_config(&self, source: &str, rules: &[Value], schedule_config: &Value) {
        self.0.schedule_persist.get().persist(source, rules, schedule_config)
    }
    fn grid_takt(&self) -> Arc<dyn dvhub_core::ports::GridTakt> {
        self.0.grid_takt.get()
    }
    fn eos_threshold_tick(&self, rule: Option<&Value>) -> Value {
        self.0.grid_hooks.get().eos_threshold_tick(rule)
    }
    fn feed_in_cap_limit_w(&self) -> Option<f64> {
        self.0.feed_in_limit.get().feed_in_cap_limit_w()
    }
    fn feed_in_cap_meter_fresh(&self) -> Option<bool> {
        self.0.feed_in_limit.get().feed_in_cap_meter_fresh()
    }
    fn has_dv_source_limit(&self) -> bool {
        self.0.feed_in_limit.get().has_source_limit()
    }
    fn dv_source_limit(&self, w: Option<f64>) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>> {
        let h = self.0.feed_in_limit.get();
        h.has_source_limit().then(|| h.set_source_limit("dv", w))
    }
    fn floor_hold(&self, cfg: &Value, req: &Value, kern_state: &Value) -> Option<f64> {
        self.0.grid_hooks.get().floor_hold(cfg, req, kern_state)
    }
    fn floor_stop_restore(&self, value: f64) -> bool {
        self.0.grid_hooks.get().floor_stop_restore(value)
    }
}

/// Laufzeit-Zustand des Kerns (Node `state.schedule` + `state.ctrl`, dazu Merker ohne JSON-Gegenstück).
pub struct KernState {
    pub schedule: Value,
    pub ctrl: Value,
    /// Monotone Marke je `lastWrite`-Ziel (Node `stampMono(lastWrite[target], 'at')`).
    pub(crate) last_write_mono: std::collections::HashMap<String, Instant>,
    /// Netz-Sollwerte, deren Write ohne klare Antwort endete, seit dem letzten bestätigten (Not-Halt: Eigentumsnachweis).
    last_ems_flags: Option<String>,
    pub(crate) run_seq: u64,
    /// Schritt im laufenden Wechselrichter-Lauf (Node `admitInverterRun` → `run.step++` je Write).
    pub(crate) inv_step: u32,
    plan_return_in_flight: bool,
    /// Fehlversuche der Rücknahme eines Plan-Sollwerts `(Wert, Fehler, Zeit)`.
    pub(crate) plan_return_fails: Option<(f64, u32, Instant)>,
    /// Letzte Rücknahme eines Plan-Sollwerts (Node `planReturnOf`).
    pub(crate) plan_return_of: Option<crate::write_verify::PlanReturn>,
    /// Ausstehende Rücklese-Prüfungen (Node `verifyTimers`) in Anlege-Reihenfolge (wie Nodes Timer: fällig zuerst, bei Gleichstand wer zuerst kam).
    pub(crate) verify_due: Vec<(String, crate::write_verify::Due)>,
    /// Monotone Marke der letzten Rücklese-Prüfung je Ziel (`stampMono(v, 'lastRunAt')`).
    pub(crate) verify_last_run: std::collections::HashMap<String, Instant>,
    /// Die Rücklesung eines DV-Punkts wich ab: frühestens ab dann erneut schreiben (P02-39).
    pub(crate) dv_unconfirmed: Option<Instant>,
    /// Monotone Marken für Backoff/Ablehnung der DV-Flaggen (`backoff:<flag>`, `refused:<flag>`).
    pub(crate) dv_mono: std::collections::HashMap<String, Instant>,
    /// Monotone Startmarke des Negativpreis-Tests (A23 b).
    pub curtailment_test_mono: Option<(Instant, Instant)>,
    /// Monotone Fristen-Marken (`offUntil`, `dvLimitUntil`; Node `stampMono(state.ctrl, …, {wallNow})`).
    pub(crate) deadlines: std::collections::HashMap<String, crate::dv_luox::DeadlineMark>,
    /// Node `state.dvLuox` (Kern-Teil: `setpointPct`, `watchdogAt`); `null` bis zur ersten LUOX-Vorgabe.
    pub dv_luox: Value,
    /// Monotone Marke von `dvLuox.watchdogAt` (Zeit, Wert).
    pub(crate) luox_watchdog_mono: Option<(Instant, f64)>,
    /// Nur während eines Rahmens des Direktvermarkters `Some`: `true` = die Einspeisesperre ist noch zu schreiben.
    pub(crate) dv_write_later: Option<bool>,
    /// Zählt jede DV-Vorgabe (Abregeln, Freigeben, Teilgrenze): ein später scheiternder Begrenzer-Auftrag wirkt nur, wenn
    /// seit seinem Start keine neuere kam.
    pub(crate) dv_limit_gen: u64,
}

pub(crate) fn obj<'a>(v: &'a mut Value, key: &str) -> &'a mut Map<String, Value> {
    if !v.is_object() {
        *v = json!({});
    }
    let m = v.as_object_mut().expect("Objekt");
    let e = m.entry(key.to_owned()).or_insert_with(|| json!({}));
    if !e.is_object() {
        *e = json!({});
    }
    e.as_object_mut().expect("Objekt")
}

pub(crate) fn n(x: f64) -> Value {
    dvhub_config::js::num(x)
}

pub(crate) fn get_num(v: Option<&Value>) -> f64 {
    to_number(v)
}

/// `cfg.a?.b ?? d` für Zahlen.
pub(crate) fn cfg_num(cfg: &Value, path: &[&str], default: f64) -> f64 {
    let mut cur = Some(cfg);
    for k in path {
        cur = cur.and_then(|c| c.get(*k));
    }
    match cur {
        None | Some(Value::Null) => default,
        Some(x) => to_number(Some(x)),
    }
}

pub(crate) fn cfg_get<'a>(cfg: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = Some(cfg);
    for k in path {
        cur = cur.and_then(|c| c.get(*k));
    }
    cur.filter(|v| !v.is_null())
}

pub(crate) use dvhub_types::jsvalue::is_true;

impl Kern {
    /// Wartende Standardwerte übernehmen ([`Self::pending_defaults`]) – vor jedem Takt und vor jedem Speichern, sonst
    /// schriebe der Takt den alten Wert zurück in die Config.
    pub(crate) fn apply_pending_defaults(&self, st: &mut KernState) {
        let pending = self.pending_defaults.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(eff) = pending {
            self.apply_loaded_schedule_defaults(st, &eff);
        }
    }

    /// `applyLoadedConfig` (`server.js:649–651`): `state.schedule.config.default*` aus der geladenen effektiven Config.
    /// Fehlt ein Wert in der Config (`undefined`), fehlt auch der Schlüssel; `defaultFeedExcessDcPv ?? 1`.
    pub fn apply_loaded_schedule_defaults(&self, st: &mut KernState, effective: &Value) {
        let sch = effective.get("schedule");
        let Some(config) = st.schedule.get_mut("config").and_then(Value::as_object_mut) else { return };
        for k in ["defaultGridSetpointW", "defaultChargeCurrentA"] {
            match sch.and_then(|s| s.get(k)) {
                Some(v) => config.insert(k.into(), v.clone()),
                None => config.remove(k),
            };
        }
        let dfe = match sch.and_then(|s| s.get("defaultFeedExcessDcPv")) {
            None | Some(Value::Null) => json!(1),
            Some(v) => v.clone(),
        };
        config.insert("defaultFeedExcessDcPv".into(), dfe);
        // Was der Bediener gerade gesetzt hat und noch gespeichert wird, geht dem geladenen Stand vor.
        config.extend(self.unsaved_defaults.after_load());
        self.publish(st);
    }
}

impl KernState {
    /// Startzustand wie `server.js` (`state.schedule`, `state.ctrl`).
    pub fn new(cfg: &Value, now_ms: i64) -> Self {
        let sch = cfg.get("schedule").cloned().unwrap_or(json!({}));
        let rules = sch.get("rules").filter(|r| r.is_array()).cloned().unwrap_or(json!([]));
        let dfe = match sch.get("defaultFeedExcessDcPv") {
            None | Some(Value::Null) => json!(1),
            Some(v) => v.clone(),
        };
        let mut config = Map::new();
        // `undefined` fehlt im JSON (Node lässt den Schlüssel in der Antwort weg)
        for k in ["defaultGridSetpointW", "defaultChargeCurrentA"] {
            if let Some(v) = sch.get(k) {
                config.insert(k.into(), v.clone());
            }
        }
        config.insert("defaultFeedExcessDcPv".into(), dfe);
        Self {
            schedule: json!({
                "rules": rules,
                "config": config,
                "active": {"gridSetpointW": null, "chargeCurrentA": null, "feedExcessDcPv": null},
                "lastWrite": {"gridSetpointW": null, "chargeCurrentA": null, "feedExcessDcPv": null},
                "manualOverride": {},
                "lastEvalAt": 0,
                "smallMarketAutomation": {"lastRunDate": null, "lastOutcome": "idle", "generatedRuleCount": 0},
            }),
            ctrl: json!({
                "forcedOff": false, "offUntil": 0, "lastSignal": "init", "updatedAt": now_ms,
                "_dcExportLastWriteAt": 0, "_dcExportLogged": false, "_dcExportPriceBlockLogged": false,
                "discretionaryWritesPaused": false, "pausedAt": 0, "pausedBy": null, "pausedReason": null,
                "_stopBlockLogged": {},
            }),
            last_write_mono: Default::default(),
            last_ems_flags: None,
            run_seq: 0,
            inv_step: 0,
            plan_return_in_flight: false,
            plan_return_fails: None,
            plan_return_of: None,
            verify_due: Default::default(),
            verify_last_run: Default::default(),
            dv_unconfirmed: None,
            dv_mono: Default::default(),
            curtailment_test_mono: None,
            deadlines: Default::default(),
            dv_luox: Value::Null,
            luox_watchdog_mono: None,
            dv_limit_gen: 0,
            dv_write_later: None,
        }
    }

    pub fn paused(&self) -> bool {
        is_true(self.ctrl.get("discretionaryWritesPaused"))
    }

    pub fn rules(&self) -> Vec<Value> {
        self.schedule.get("rules").and_then(Value::as_array).cloned().unwrap_or_default()
    }

    pub fn set_rules(&mut self, rules: Vec<Value>) {
        obj_root(&mut self.schedule).insert("rules".into(), Value::Array(rules));
    }

    fn ctrl_mut(&mut self) -> &mut Map<String, Value> {
        obj_root(&mut self.ctrl)
    }

    pub(crate) fn set_ctrl(&mut self, k: &str, v: Value) {
        self.ctrl_mut().insert(k.into(), v);
    }

    pub(crate) fn ctrl_get(&self, k: &str) -> Option<&Value> {
        self.ctrl.get(k)
    }

    fn active_set(&mut self, target: &str, v: Value) {
        obj(&mut self.schedule, "active").insert(target.into(), v);
    }

    pub(crate) fn last_write(&self, target: &str) -> Option<&Value> {
        self.schedule.get("lastWrite").and_then(|l| l.get(target)).filter(|v| !v.is_null())
    }

    pub(crate) fn last_write_remove(&mut self, target: &str) {
        obj(&mut self.schedule, "lastWrite").remove(target);
        self.last_write_mono.remove(target);
    }
}

pub(crate) fn obj_root(v: &mut Value) -> &mut Map<String, Value> {
    if !v.is_object() {
        *v = json!({});
    }
    v.as_object_mut().expect("Objekt")
}

/// Kodierung eines Writes (Node `encoded`, `words`, `fc`).
struct WriteEnc {
    raw: Value,
    words: Value,
    scaled: Value,
    write_type: Value,
    word_order: String,
    fc: Value,
    /// Der Aktor hat den Sollwert nur angenommen, geschrieben ist er noch nicht (langsame Geräte).
    pending: bool,
}

impl WriteEnc {
    /// Aktuator/MQTT: Rohwert = Wert, `wordOrder: 'n/a'`, `fc: 0`.
    fn plain(value: f64, write_type: Value) -> Self {
        Self {
            raw: n(value),
            words: json!([n(value)]),
            scaled: n(value),
            write_type,
            word_order: "n/a".into(),
            fc: json!(0),
            pending: false,
        }
    }
}

/// Gemeinsamer Zustand eines `apply_core`-Laufs. Die Teilschritte kopieren die Felder, die sie brauchen, und
/// schreiben nur `value`, `no_grid_charge` und `release_for_floor` zurueck (so wie die Locals in Node).
struct Apply<'a> {
    cfg: &'a Value,
    target: &'a str,
    source: &'a str,
    origin: &'a Origin,
    now: i64,
    hooks: Arc<dyn ControlHooks>,
    eos_charge: bool,
    mqtt: bool,
    value: f64,
    no_grid_charge: bool,
    release_for_floor: bool,
    requested_before_buffer: f64,
    requested_before_import: f64,
}

/// Ergebnis der Pruefung \"unveraendert / Keepalive\" fuer den Schreibweg.
struct Unchanged {
    origin_mark: Map<String, Value>,
    ems_flags: Option<String>,
    is_keepalive: bool,
    has_emulate: bool,
}

/// Sicht auf Victron und SoC fuer den Rest eines Takts (`evaluate_locked`).
struct SocView {
    victron: Arc<Value>,
    soc_raw: Option<Value>,
    soc_value: Option<Value>,
    soc_stale: bool,
}

/// DC-Export-Modus: gewaehlte Regel und was daraus wird.
struct DcState {
    dc_rule: Option<Value>,
    dc_active: bool,
    dc_drives: bool,
    stretch: Option<Value>,
}

type PvNow<'a> = &'a (dyn Fn() -> f64 + Sync);

/// Gemeinsamer Zustand eines Takts fuer die Teilschritte je Ziel (`eval_*`).
struct Ev<'a> {
    cfg: &'a Value,
    now: i64,
    now_min: u32,
    hooks: Arc<dyn ControlHooks>,
    victron: &'a Value,
    price_now: Option<f64>,
    price_negative: bool,
    npp: Option<&'a Value>,
    dc_active: bool,
    dc_drives: bool,
    stretch: Option<Value>,
    soc_value: Option<Value>,
    soc_stale: bool,
    pv_now: PvNow<'a>,
    hold_tick: Option<Value>,
    hold_confirmed: Option<Value>,
}

/// Ein Ziel (`gridSetpointW`, `chargeCurrentA`) im Takt.
struct Tgt {
    target: &'static str,
    eff: Effective,
    value: f64,
    origin: Origin,
    rule: Value,
    is_eos: bool,
}

/// Ergebnis eines Takts für den Halte-Wächter (Node `state.ctrl.eosGridHold`).
#[derive(Debug, Clone)]
struct Effective {
    value: Option<f64>,
    source: String,
    rule: Option<Value>,
}

/// Der Kern: Zustand + Kontext + Hooks.
pub struct Kern {
    pub ctx: Ctx,
    pub st: tokio::sync::Mutex<KernState>,
    hooks: RwLock<Arc<dyn ControlHooks>>,
    pub(crate) policy: NotHaltPolicy,
    /// Schreibrecht der `dvhub-kern`-Scheiben; `None`, wenn schon vergeben (zweiter Kern im Test).
    pub(crate) writers: Vec<dvhub_core::state::SliceWriter>,
    /// Zuletzt gespeicherter Stand von `schedule-rules.json`.
    pub(crate) rule_store_last: crate::rule_store::LastSaved,
    /// Zuletzt gespeicherter Stand von `optimizer-rules.json` (Plan-Regeln, Node `createOptimizerRuleStore`).
    pub(crate) optimizer_store_last: crate::rule_store::LastSaved,
    /// Ablagen, deren letztes Speichern gescheitert ist (Node `failedRuleSaves`): nur der erste Fehler einer Störung
    /// kommt ins Protokoll, `retry_failed_rule_save` holt das Speichern nach.
    pub(crate) failed_rule_saves: std::sync::Mutex<std::collections::BTreeSet<&'static str>>,
    /// Wann der eigene Netz-Sollwert zuletzt gespeichert wurde (`persist_own_setpoint`).
    pub(crate) setpoint_saved: std::sync::Mutex<Option<std::time::Instant>>,
    /// Gespeicherte Config, deren Standardwerte noch nicht im Zustand stehen (gespeichert, während ein Takt lief).
    pub(crate) pending_defaults: std::sync::Mutex<Option<Value>>,
    /// Vom Bediener gesetzte Standardwerte, die noch gespeichert werden.
    pub(crate) unsaved_defaults: Arc<crate::commands::UnsavedDefaults>,
    /// Leser am Wechselrichter (`dvhub-read`), für Rücklese-Prüfung, Sichern und Deckel-Drift.
    reader: RwLock<Arc<dyn crate::register_io::RegisterReader>>,
    /// Zuletzt veröffentlichter `ctrl`-Stand + monotone Feldtest-Frist, für [`Kern::control_state_view`].
    ctrl_snap: CtrlSnap,
    /// LUOX-Vorgabe mit Fristen für `CtrlView::get("dvLuox")`.
    dv_snap: Arc<std::sync::Mutex<crate::dv_luox::DvSnap>>,
    /// Regeln aus der Config in die eigene Ablage übernommen, in der Config stehen sie noch.
    pub(crate) rules_migrated: std::sync::atomic::AtomicBool,
    /// Eigene Vorgaben und der Stand ihrer Rücknahme, ohne Kern-Sperre lesbar (`halt_retry`).
    pub(crate) halt_releases: std::sync::Mutex<crate::halt_retry::Releases>,
    /// Lesend: laufende Wiederholungen (gleichzeitig je Gruppe); schreibend: Aufheben wartet auf sie.
    pub(crate) halt_attempts: tokio::sync::RwLock<()>,
    /// Je Gruppe höchstens ein Versuch zur Zeit.
    pub(crate) halt_groups: [tokio::sync::Mutex<()>; crate::halt_retry::GROUPS.len()],
    /// Ein Not-Halt-Durchgang bzw. ein Aufheben zur Zeit.
    pub(crate) halt_pass: tokio::sync::Mutex<()>,
    /// Halt-Felder von `ctrl` während eines Durchgangs: gelten für alle Leser sofort, auch wenn der Takt den Zustand noch hält.
    halt_window: std::sync::Mutex<Value>,
    /// Schreiber von `control_state.json` (Druck auf Not-Halt schreibt ohne die Kern-Sperre).
    pub(crate) control_file: crate::control_state_io::ControlFile,
    /// Für Aufgaben, die den Kern überdauern müssen.
    pub(crate) me: std::sync::Weak<Kern>,
}

/// `ctrl`, monotone Feldtest-Frist, Marke der DV-Lease (`offUntil`).
type CtrlSnap = Arc<std::sync::Mutex<(Value, Option<(Instant, Instant)>, Option<crate::dv_luox::DeadlineMark>)>>;

/// Port `ControlStateView` des Kerns.
struct KernControlState {
    snap: CtrlSnap,
    clock: Arc<dyn dvhub_types::Clock>,
    ctx: Ctx,
}

impl dvhub_core::ports::ControlStateView for KernControlState {
    fn device_gate(&self, cfg: &Value) -> Option<String> {
        device_gate_reason(cfg, &self.ctx.state.get(Slice::Victron))
    }

    fn flags(&self) -> dvhub_core::ports::ControlFlags {
        let (ctrl, mono, _) = self.snap.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        // `curtailmentChargeBlocked(state, now)`: Feldtest „Akku nicht laden“ läuft
        let charge_blocked = ctrl.get("curtailmentTest").is_some_and(|t| {
            t.get("blockCharge") == Some(&Value::Bool(true))
                && t.get("active") == Some(&Value::Bool(true))
                && crate::curtailment_test::remaining_ms(t, mono, self.clock.now_ms(), self.clock.mono()) > 0.0
        });
        // `feedInBlockedNow(state)`
        let feed_in_blocked = ctrl.get("_lastDvFeedIn") == Some(&Value::Bool(false))
            || is_true(ctrl.get("_dvPartialBlock"))
            || is_true(ctrl.get("forcedOff"))
            || is_true(ctrl.get("negativePriceActive"));
        // `state.ctrl.pausedAt || 0`: 0 = nicht pausiert
        let at = dvhub_config::js::to_number(ctrl.get("pausedAt"));
        let paused_at_ms = (at.is_finite() && at != 0.0).then_some(at as i64);
        dvhub_core::ports::ControlFlags { feed_in_blocked, charge_blocked, paused_at_ms }
    }
}

/// `state.ctrl` lesen (Port `CtrlView`): der zuletzt veröffentlichte Stand, Werte in Node-Form.
struct KernCtrlView {
    snap: CtrlSnap,
    dv: Arc<std::sync::Mutex<crate::dv_luox::DvSnap>>,
    clock: Arc<dyn dvhub_core::Clock>,
}

impl dvhub_core::ports::CtrlView for KernCtrlView {
    fn get(&self, key: &str) -> Option<Value> {
        if key == "dvLuox" {
            return self.dv.lock().unwrap_or_else(std::sync::PoisonError::into_inner).luox_now(&*self.clock);
        }
        self.snap.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0.get(key).cloned()
    }
    fn dv_lease_expired(&self) -> bool {
        let s = self.snap.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        is_true(s.0.get("forcedOff")) && crate::dv_luox::passed(s.0.get("offUntil"), s.2.as_ref(), self.clock.as_ref())
    }
}

impl Kern {
    pub fn new(ctx: Ctx) -> Arc<Self> {
        let cfg = ctx.config.effective_resolved();
        let now = ctx.clock.now_ms();
        let writers = crate::emergency_stop::SLICES.iter().filter_map(|s| ctx.state.writer(*s).ok()).collect();
        let hooks: Arc<dyn ControlHooks> = Arc::new(PortHooks(ctx.ports.clone()));
        // Leser: Port `RegisterRead` aus `ctx.ports` (`dvhub-read` setzt ihn vom Modbus-/MQTT-Client).
        let ctx_ports_for_reader = ctx.ports.clone();
        Arc::new_cyclic(|me| Self {
            halt_releases: Default::default(),
            halt_attempts: Default::default(),
            halt_groups: Default::default(),
            halt_pass: Default::default(),
            halt_window: Default::default(),
            control_file: Default::default(),
            me: me.clone(),
            st: tokio::sync::Mutex::new(KernState::new(&cfg, now)),
            ctx,
            hooks: RwLock::new(hooks),
            policy: NotHaltPolicy::AS_IF_OFF,
            writers,
            rule_store_last: Default::default(),
            optimizer_store_last: Default::default(),
            failed_rule_saves: Default::default(),
            setpoint_saved: Default::default(),
            pending_defaults: Default::default(),
            unsaved_defaults: Default::default(),
            ctrl_snap: Arc::new(std::sync::Mutex::new((Value::Null, None, None))),
            dv_snap: Arc::default(),
            rules_migrated: Default::default(),
            reader: RwLock::new(Arc::new(crate::register_io::PortReader(ctx_ports_for_reader))),
        })
    }

    /// Hooks einsetzen (beim Verdrahten, `dvhub`).
    pub fn set_hooks(&self, h: Arc<dyn ControlHooks>) {
        *self.hooks.write().unwrap_or_else(std::sync::PoisonError::into_inner) = h;
    }

    /// Leser ersetzen (nur Tests; im Betrieb gilt der Port `ctx.ports.register_read`, siehe [`crate::register_io::PortReader`]).
    pub fn set_reader(&self, r: Arc<dyn crate::register_io::RegisterReader>) {
        *self.reader.write().unwrap_or_else(std::sync::PoisonError::into_inner) = r;
    }

    pub(crate) fn reader(&self) -> Arc<dyn crate::register_io::RegisterReader> {
        self.reader.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub(crate) fn hooks(&self) -> Arc<dyn ControlHooks> {
        self.hooks.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub fn log(&self, event: &str, details: Value, sev: Severity) {
        self.ctx.events.push(event, details, sev);
    }

    /// Wie [`Self::log`] mit Absender (Node `pushLog(event, details, {...actor, severity})`); ein leerer Absender
    /// (Regeltakt, Wiederanlauf) bleibt weg wie in Node (`actor || {}`).
    pub(crate) fn log_by(&self, event: &str, details: Value, sev: Severity, actor: &dvhub_core::Actor) {
        if actor == &dvhub_core::Actor::default() {
            self.log(event, details, sev);
        } else {
            self.ctx.events.push_by(event, details, sev, actor.clone());
        }
    }

    pub(crate) fn info(&self, event: &str, details: Value) {
        self.log(event, details, infer_severity(event));
    }

    pub(crate) fn control_event(&self, event_type: &str, target: &str, value: Option<f64>, reason: &str, source: &str, meta: Value) {
        self.control_event_by(event_type, target, value, reason, source, meta, &dvhub_core::Actor::default());
    }

    /// Wie [`Self::control_event`] mit Absender; ein leerer Absender bleibt `None` (Takt, Wächter).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn control_event_by(
        &self,
        event_type: &str,
        target: &str,
        value: Option<f64>,
        reason: &str,
        source: &str,
        meta: Value,
        actor: &dvhub_core::Actor,
    ) {
        self.control_event_at(self.ctx.clock.now_ms(), event_type, target, value, reason, source, meta, actor);
    }

    #[allow(clippy::too_many_arguments)]
    fn control_event_at(
        &self,
        ts_ms: i64,
        event_type: &str,
        target: &str,
        value: Option<f64>,
        reason: &str,
        source: &str,
        meta: Value,
        actor: &dvhub_core::Actor,
    ) {
        self.ctx.ports.telemetry_sink.get().push_event(ControlEvent {
            ts_ms,
            event_type: event_type.into(),
            target: Some(target.into()),
            value_num: value,
            value_text: None,
            reason: Some(reason.into()),
            source: Some(source.into()),
            actor: Some(actor.clone()).filter(|a| a != &dvhub_core::Actor::default()),
            meta,
        });
    }

    pub(crate) fn victron(&self) -> Arc<Value> {
        self.ctx.state.get(Slice::Victron)
    }

    /// Aktueller Börsenpreis (Node `epexNowNext().current.ct_kwh`), `None` = unbekannt.
    fn price_now(&self, now_ms: i64) -> Option<f64> {
        self.ctx.ports.prices.get().current_price(now_ms)
    }

    /// Pro-Sperre der Plan-Regeln (Node `isProGateClosed`: fehlt die Lizenz-Sicht, wird nie gesperrt).
    fn pro_gate_closed(&self) -> bool {
        let s = self.ctx.license.status();
        s.tier.is_some() && !s.pro
    }

    /// Lesesicht der Sperr-Flaggen für die Akku-Aktuatoren (Port `ControlStateView`). Liest
    /// den zuletzt veröffentlichten `ctrl`-Stand; die Restzeit des Feldtests zählt je Aufruf (Node ruft
    /// `curtailmentChargeBlocked(state, now)` je Takt).
    pub fn control_state_view(&self) -> Arc<dyn dvhub_core::ports::ControlStateView> {
        Arc::new(KernControlState { snap: self.ctrl_snap.clone(), clock: self.ctx.clock.clone(), ctx: self.ctx.clone() })
    }

    /// Lesesicht auf `state.ctrl` für andere Pakete (Port `CtrlView`).
    pub fn ctrl_view(&self) -> Arc<dyn dvhub_core::ports::CtrlView> {
        Arc::new(KernCtrlView { snap: self.ctrl_snap.clone(), dv: self.dv_snap.clone(), clock: self.ctx.clock.clone() })
    }

    /// Felder, die EEBUS (`dvhub-iface`) in `state.ctrl` führt, auf `ctrl` legen; fehlende bleiben.
    fn merge_eebus_ctrl(&self, ctrl: &mut Value) {
        let vals = self.ctx.ports.eebus.get().ctrl_values();
        if !vals.is_empty() {
            obj_root(ctrl).extend(vals);
        }
    }

    /// Kleine Börsenautomatik (`dvhub-iface`): neue Regeln übernehmen und wie Node (`ctx.persistConfig()`) speichern.
    pub(crate) fn regenerate_market_automation(&self, st: &mut KernState, now: i64) {
        let hooks = self.hooks();
        if let Some(r) = hooks.regenerate_market_automation(now, &st.rules()) {
            st.set_rules(r);
            self.persist_rules(st, "config_persist", false);
        }
    }

    /// Zustand in die Scheiben schreiben (`schedule`, `ctrl`, `emergencyStop`, `dcExportMode`).
    fn merge_halt_window(&self, ctrl: &mut Value) {
        let w = self.halt_window.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(w) = w.as_object() {
            obj_root(ctrl).extend(w.clone());
        }
    }

    /// Halt-Felder setzen und ohne die Kern-Sperre veröffentlichen.
    pub(crate) fn open_halt_window(&self, fields: Value) {
        *self.halt_window.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = fields;
        self.publish_halt();
    }

    /// Durchgang vorbei; die Felder verschwinden mit dem nächsten [`Self::publish`].
    pub(crate) fn close_halt_window(&self) {
        *self.halt_window.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Value::Null;
    }

    /// Nur Not-Halt-Stand neu veröffentlichen (`ctrl`-Felder des Halts, Rücknahme je Gerät).
    pub(crate) fn publish_halt(&self) {
        let ctrl = {
            let mut snap = self.ctrl_snap.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.merge_halt_window(&mut snap.0);
            snap.0.clone()
        };
        for w in &self.writers {
            match w.slice() {
                Slice::Ctrl => w.set(crate::emergency_stop::ctrl_slice(&ctrl)),
                Slice::EmergencyStop => w.set(self.emergency_slice(&ctrl)),
                _ => {}
            }
        }
    }

    pub fn publish(&self, st: &KernState) {
        self.sync_releases(st);
        let mut ctrl = st.ctrl.clone();
        self.merge_halt_window(&mut ctrl);
        self.merge_eebus_ctrl(&mut ctrl);
        // Node `state.ctrl.p14aWallboxCapW` (paragraph14a/index.js:770): Wallbox-Brücke und EEBUS lesen den §14a-Deckel hier.
        if let Some(w) = self.hooks().p14a_wallbox_cap_w() {
            obj_root(&mut ctrl).insert("p14aWallboxCapW".into(), json!(w));
        }
        *self.ctrl_snap.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            (ctrl.clone(), st.curtailment_test_mono, st.deadlines.get("offUntil").copied());
        *self.dv_snap.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = crate::dv_luox::DvSnap::of(st);
        let cfg = self.ctx.config.effective_resolved();
        for w in &self.writers {
            let v = match w.slice() {
                Slice::Schedule => schedule_slice(&st.schedule),
                Slice::Ctrl => crate::emergency_stop::ctrl_slice(&ctrl),
                Slice::EmergencyStop => self.emergency_slice(&ctrl),
                Slice::DcExportMode => crate::emergency_stop::dc_export_slice(&cfg, &self.victron()),
                _ => continue,
            };
            w.set(v);
        }
    }

    // ------------------------------------------------------------------------------------------------------------
    // effectiveTargetValue
    // ------------------------------------------------------------------------------------------------------------

    fn effective_target_value(&self, st: &mut KernState, cfg: &Value, target: &str, now: i64) -> Effective {
        let optimizer_enabled = is_true(cfg_get(cfg, &["optimizer", "enabled"]));
        let allow_discharge = truthy(cfg_get(cfg, &["optimizer", "allowGridDischarge"]));
        let pro_closed = self.pro_gate_closed();
        let mod_ = local_minutes_of_day(now);
        let keep = eos_plan_keep_ms(cfg);
        let mono = self.ctx.clock.mono();
        let matches = |r: &Value| -> bool {
            if r.get("target").and_then(Value::as_str) != Some(target) || !se::rule_window_open(r, mod_, now as f64) {
                return false;
            }
            if r.get("source").and_then(Value::as_str) == Some("forecast_optimizer") {
                if !optimizer_enabled || pro_closed {
                    return false;
                }
                if plan_rule_age_state(r, keep, now, mono) != "ok" {
                    return false;
                }
                if r.get("target").and_then(Value::as_str) == Some("gridSetpointW") {
                    let val = get_num(r.get("value"));
                    if !plan_rule_grid_charge_ok(r, cfg) || (val < 0.0 && !allow_discharge) {
                        return false;
                    }
                }
            }
            true
        };
        let is_auto =
            |r: &Value| r.get("source").and_then(Value::as_str) == Some("forecast_optimizer") || se::is_small_market_automation_rule(r);
        let rules = st.rules();
        let matching: Vec<usize> = rules.iter().enumerate().filter(|(_, r)| matches(r)).map(|(i, _)| i).collect();
        let hit = matching.iter().find(|i| !is_auto(&rules[**i])).or_else(|| matching.iter().find(|i| is_auto(&rules[**i])));
        if let Some(&i) = hit {
            let mut rules = rules;
            // Beim ersten Greifen merken, wann dieser Lauf endet; mit offensichtlich falscher Uhr nichts merken.
            let r = &rules[i];
            let slotted = r.get("slotTs").is_some_and(|x| !x.is_null());
            let marked = if slotted {
                r.get(se::RAN).is_some_and(Value::is_number)
            } else {
                r.get(se::RAN_UNTIL).is_some() && se::run_over(r, now as f64).is_some()
            };
            let first = !marked && now as f64 >= se::CLOCK_VALID_FROM_MS;
            let until = if slotted { None } else { se::window_end_ms(r, now as f64) };
            if first && let Some(m) = rules[i].as_object_mut() {
                m.insert(se::RAN.into(), json!(now));
                if let Some(until) = until {
                    m.insert(se::RAN_UNTIL.into(), json!(until as i64));
                }
            }
            let hit = rules[i].clone();
            st.set_rules(rules);
            if first && !is_auto(&hit) {
                // Gleich in die Ablage: Startet DVhub erst nach dem Fenster wieder, gälte die Regel sonst am nächsten Tag noch einmal.
                self.persist_was_active(st);
            }
            let mo = obj(&mut st.schedule, "manualOverride").remove(target);
            if let Some(mo0) = mo.filter(|v| truthy(Some(v)))
                && is_true(mo0.get("persistent"))
            {
                self.info(
                        "manual_override_ended_by_rule",
                        json!({"target": target, "overrideValue": mo0.get("value"),
                               "ruleId": id_or(&hit, "unnamed"), "ruleSource": hit.get("source").filter(|s| truthy(Some(s))).cloned().unwrap_or(json!("manual"))}),
                    );
            }
            let v = get_num(hit.get("value"));
            return Effective { value: Some(v), source: format!("rule:{}", id_str(&hit)), rule: Some(hit) };
        }
        let mo = st.schedule.get("manualOverride").and_then(|m| m.get(target)).filter(|v| truthy(Some(v))).cloned();
        if let Some(mo) = mo {
            let ttl = {
                let t = cfg_num(cfg, &["schedule", "manualOverrideTtlMs"], 0.0);
                if t.is_finite() && t != 0.0 { t } else { 300_000.0 }
            };
            let persistent = is_true(mo.get("persistent"));
            if persistent || (now as f64 - get_num(mo.get("at"))) < ttl {
                return Effective {
                    value: Some(get_num(mo.get("value"))),
                    source: if persistent { "manual_override_persistent".into() } else { "manual_override".into() },
                    rule: None,
                };
            }
            obj(&mut st.schedule, "manualOverride").remove(target);
        }
        let sc = st.schedule.get("config").cloned().unwrap_or(json!({}));
        let dflt = |k: &str| sc.get(k).filter(|v| !v.is_null()).map(|v| to_number(Some(v)));
        match target {
            "gridSetpointW" => {
                if let Some(v) = dflt("defaultGridSetpointW") {
                    return Effective { value: Some(v), source: "default".into(), rule: None };
                }
            }
            "chargeCurrentA" => {
                if let Some(v) = dflt("defaultChargeCurrentA") {
                    return Effective { value: Some(v), source: "default".into(), rule: None };
                }
            }
            "feedExcessDcPv" => {
                return Effective { value: Some(dflt("defaultFeedExcessDcPv").unwrap_or(1.0)), source: "default".into(), rule: None };
            }
            _ => {}
        }
        Effective { value: None, source: "none".into(), rule: None }
    }

    // ------------------------------------------------------------------------------------------------------------
    // applyControlTarget
    // ------------------------------------------------------------------------------------------------------------

    /// Ein Ziel schreiben (alle Tore). Ergebnis in Node-Form (`{ok, error?, skipped?, blocked?, …}`).
    pub async fn apply_control_target(&self, st: &mut KernState, target: &str, value: f64, source: &str, origin: &Origin) -> Value {
        let cfg = self.ctx.config.effective_resolved();
        let act_name = registry_emulate(cfg_get(&cfg, &["controlWrite", target]));
        let bat = self.ctx.ports.battery.get();
        let act_seq = act_name.as_deref().and_then(|a| bat.accept_seq(a));
        let ems_seq = (target == "gridSetpointW").then(|| bat.accept_seq("sungrow-ems")).flatten();
        let res = self.apply_core(st, &cfg, target, value, source, origin).await;
        let ok_false = res.get("ok") == Some(&Value::Bool(false));
        let ems_failure = is_true(res.get("emsFailure"));
        let err = res.get("error").and_then(Value::as_str).unwrap_or("rejected").to_owned();
        if target == "gridSetpointW" && ok_false && !ems_failure && sungrow_ems_conf(&cfg) {
            let r = bat.revoke("sungrow-ems", &err, ems_seq).await;
            if r.revoked {
                st.last_write_remove("gridSetpointW");
            }
        } else if target == "gridSetpointW" && (err == "grid_charge_not_allowed" || err == "eos_plan_expired") && ok_false {
            self.end_invalid_plan_setpoint(st, &cfg).await;
        }
        if let Some(a) = act_name
            && ok_false
            && !ems_failure
            && registry_emulate(cfg_get(&cfg, &["controlWrite", target])).as_deref() == Some(a.as_str())
        {
            let r = bat.revoke(&a, &err, act_seq).await;
            if r.revoked {
                st.last_write_remove(target);
            }
        }
        res
    }

    /// Node `endInvalidPlanSetpoint`: ein Plan-Sollwert, dessen Freigabe weg oder dessen Plan abgelaufen ist, wird
    /// genau dann auf 0 W zurückgenommen, wenn DVhub ihn selbst geschrieben hat (Rücklesung siehe P02-4). `true` = versucht
    /// oder nach Fehlern noch in der Pause; der Takt unternimmt dann nichts weiter.
    async fn end_invalid_plan_setpoint(&self, st: &mut KernState, cfg: &Value) -> bool {
        let Some(held) = st.schedule.get("active").and_then(|a| a.get("gridSetpointW")).filter(|v| truthy(Some(v))).cloned() else {
            return false;
        };
        if st.plan_return_in_flight || st.paused() {
            return false;
        }
        let mono = self.ctx.clock.mono();
        let reason = if is_true(held.get("eosGridCharge")) && !is_grid_charge_licensed(cfg) {
            "eos_grid_charge_revoked"
        } else if held.get("storedPlan").is_some_and(|p| {
            plan_rule_age_state(
                &json!({"_stored": p.get("_stored"), "planAt": p.get("planAt")}),
                eos_plan_keep_ms(cfg),
                self.ctx.clock.now_ms(),
                mono,
            ) != "ok"
        }) {
            "eos_plan_expired"
        } else {
            return false;
        };
        let held_v = get_num(held.get("value"));
        if let Some((v, fails, at)) = st.plan_return_fails
            && v == held_v
            && fails >= 3
            && mono.saturating_duration_since(at).as_millis() < 60_000
        {
            return true;
        }
        // Eigentum: geschrieben von DVhub mit derselben Herkunft (ohne Rücklesung – P02-4)
        let lw = st.last_write("gridSetpointW").cloned();
        let wrote = lw.as_ref().is_some_and(|lw| {
            get_num(lw.get("value")) == held_v
                && is_true(lw.get("eosGridCharge")) == is_true(held.get("eosGridCharge"))
                && lw.get("storedPlan").and_then(|p| p.get("planAt")) == held.get("storedPlan").and_then(|p| p.get("planAt"))
        });
        if lw.is_some() && !wrote {
            if let Some(m) = obj(&mut st.schedule, "active").get_mut("gridSetpointW").and_then(Value::as_object_mut) {
                m.remove("eosGridCharge");
                m.remove("storedPlan");
            }
            self.info(
                "eos_setpoint_superseded",
                json!({"reason": reason, "value": held.get("value"), "readback": self.victron().get("gridSetpointW")}),
            );
            return false;
        }
        if !wrote {
            return false; // unbekannt → nichts senden
        }
        st.plan_return_in_flight = true;
        if sungrow_ems_conf(cfg) {
            // Sungrow-EMS (Node `schedule-eval.js:1871–1876`): Rückgabe beim Aktuator; ab hier führt er sie selbst zu
            // Ende (sein Takt wiederholt einen gescheiterten Write). Beendet ist der Plan-Sollwert erst bei `revoked`
            // oder `idle`. Unter der Kern-Sperre ist `active.gridSetpointW` noch derselbe.
            let bat = self.ctx.ports.battery.get();
            let r = bat.revoke("sungrow-ems", reason, bat.accept_seq("sungrow-ems")).await;
            st.plan_return_in_flight = false;
            if !r.revoked && !r.idle {
                return true;
            }
            st.last_write_remove("gridSetpointW");
            if let Some(m) = obj(&mut st.schedule, "active").get_mut("gridSetpointW").and_then(Value::as_object_mut) {
                m.remove("eosGridCharge");
                m.remove("storedPlan");
            }
        } else {
            let res = Box::pin(self.apply_core(st, cfg, "gridSetpointW", 0.0, reason, &Origin::default())).await;
            st.plan_return_in_flight = false;
            if res.get("ok") != Some(&Value::Bool(true)) {
                if !is_true(res.get("blocked")) {
                    self.note_plan_return_failed(st, &held);
                }
                return true;
            }
            self.remember_plan_return(st, reason, &held, lw.as_ref());
        }
        self.info(
            "eos_setpoint_ended",
            json!({"reason": reason, "text": if reason == "eos_grid_charge_revoked" {
                "Netzladen ist nicht mehr freigegeben — laufendes EOS-Netzladen beendet."
            } else {
                "Der Plan hinter der wiederhergestellten Regel ist abgelaufen — ihr Netz-Sollwert ist beendet."
            }}),
        );
        true
    }

    /// Keine Vorgabe und kein Netz-Standard (`null` in einer alten oder von Hand geänderten config.json): der letzte
    /// eigene Sollwert bliebe sonst am Gerät. Einmal 0 W, mit der Wiederholbremse der Plan-Rücknahme; emulierte Ziele
    /// (Sungrow-EMS, Akku-Aktuatoren) geben die Steuerung zurück.
    async fn end_setpoint_without_default(&self, st: &mut KernState, cfg: &Value) {
        const REASON: &str = "default_missing";
        if st.plan_return_in_flight || st.paused() {
            return;
        }
        // Bestätigter Write dieses Laufs; sonst der Merkstand des Not-Halts: aus einem früheren Lauf, über einen Not-Halt hinweg oder
        // ohne Antwort gesendet. Dann erst nachsehen, ob der Wert noch am Gerät steht.
        let set = |lw: &Value| get_num(lw.get("value")) != 0.0;
        let sure = st.last_write("gridSetpointW").filter(|lw| set(lw)).cloned();
        let own = self.releases().entry("gridSetpointW").filter(|e| sure.is_none() && e.is_own_setpoint()).cloned();
        let noted = own.as_ref().and_then(|e| Some(json!({"value": n(e.last_value()?), "at": e.at, "source": "restored"})));
        let Some(lw) = sure.or(noted) else { return };
        let v = get_num(lw.get("value"));
        let brake = st
            .plan_return_fails
            .is_some_and(|(x, n, at)| x == v && n >= 3 && self.ctx.clock.mono().saturating_duration_since(at).as_millis() < 60_000);
        if !v.is_finite() || v == 0.0 || brake {
            return;
        }
        // Nicht lesbar: 0 W senden wie nach einem bestätigten Write, der auch nicht nachgelesen wird.
        if let Some(own) = &own
            && let Ok((neutral, ours)) = self.read_own_setpoint(own).await
            && (neutral || !ours)
        {
            self.releases().confirmed("gridSetpointW", None, 0);
            self.persist_own_setpoint(st);
            self.info("grid_setpoint_not_ours", json!({"value": n(v), "neutral": neutral}));
            return;
        }
        let conf = cfg_get(cfg, &["controlWrite", "gridSetpointW"]).filter(|c| is_true(c.get("enabled")));
        if let Some(name) = conf.and_then(|c| c.get("emulate")).and_then(Value::as_str).filter(|e| !e.is_empty()) {
            let bat = self.ctx.ports.battery.get();
            let r = bat.revoke(name, REASON, bat.accept_seq(name)).await;
            if !r.revoked && !r.idle {
                return;
            }
            st.last_write_remove("gridSetpointW");
            obj(&mut st.schedule, "active").remove("gridSetpointW");
            // Eintrag aus der Zeit, als der Wechselrichter noch direkt geführt wurde.
            self.releases().confirmed("gridSetpointW", None, 0);
            self.persist_own_setpoint(st);
        } else {
            let held = st.schedule.get("active").and_then(|a| a.get("gridSetpointW")).filter(|a| truthy(Some(a))).cloned();
            let held = held.unwrap_or_else(|| lw.clone());
            let res = Box::pin(self.apply_core(st, cfg, "gridSetpointW", 0.0, REASON, &Origin::default())).await;
            if res.get("ok") != Some(&Value::Bool(true)) {
                if !is_true(res.get("blocked")) {
                    self.note_plan_return_failed(st, &lw);
                }
                return;
            }
            self.remember_plan_return(st, REASON, &held, Some(&lw));
        }
        self.info("grid_setpoint_ended_without_default", json!({"value": n(v)}));
    }

    /// Node `planReturnOf.set(now0, {held, lastWrite})`.
    fn remember_plan_return(&self, st: &mut KernState, reason: &str, held: &Value, lw: Option<&Value>) {
        // Rücknahme merken: weicht ihre Rücklesung ab und steht noch der alte Wert, gilt der Plan-Sollwert wieder.
        if let Some(now0) = st.last_write("gridSetpointW").filter(|l| l.get("source").and_then(Value::as_str) == Some(reason)) {
            st.plan_return_of = Some(crate::write_verify::PlanReturn {
                at: now0.get("at").cloned().unwrap_or(Value::Null),
                source: reason.into(),
                held: held.clone(),
                last_write: lw.cloned(),
            });
        }
    }

    /// Node `applyControlTargetCore`. Die Teilschritte stehen darunter (`apply_*`); ihre Reihenfolge hier ist die
    /// Reihenfolge der Node-Funktion. Alle Teilschritte laufen unter derselben Sperre von `st` (kein await ausser
    /// dem Schreibweg und `feedExcessDcPv`).
    async fn apply_core(&self, st: &mut KernState, cfg: &Value, target: &str, value: f64, source: &str, origin: &Origin) -> Value {
        let now = self.ctx.clock.now_ms();
        let hooks = self.hooks();
        let eos_charge = target == "gridSetpointW" && (origin.eos_grid_charge || source == "eos_optimization");
        let (conf, mqtt) = match self.apply_check_target(st, cfg, target) {
            Ok(c) => c,
            Err(r) => return r,
        };
        let (paused, one_shot) = match self.apply_not_halt_gate(st, cfg, target, value, source, &*hooks) {
            Ok(p) => p,
            Err(r) => return r,
        };
        st.run_seq += 1;
        let run_seq = st.run_seq;
        // Schreibtor (D.1 #1): Lauf-Zulassung direkt nach der Not-Halt-Prüfung oben; im Not-Halt ist die Quelle die
        // Regel (Node `admitInverterRun('eval', ctlPaused ? String(source || 'control_target') : null)`).
        let ctl_run =
            self.ctx.gate.admit_legacy_run(INVERTER_DEVICE, paused.then_some(if source.is_empty() { "control_target" } else { source }));
        let mut ap = Apply {
            cfg,
            target,
            source,
            origin,
            now,
            hooks,
            eos_charge,
            mqtt,
            value,
            no_grid_charge: false,
            release_for_floor: false,
            requested_before_buffer: value,
            requested_before_import: value,
        };
        if let Err(r) = self.apply_reject_expired_plan(&ap) {
            return r;
        }
        if let Err(r) = self.apply_bounds(&mut ap) {
            return r;
        }
        if target == "feedExcessDcPv" {
            return self.apply_feed_excess_dc_pv(st, &ap).await;
        }
        ap.requested_before_buffer = ap.value;
        if let Err(r) = self.apply_export_buffer_floor(st, &mut ap) {
            return r;
        }
        let victron = self.victron();
        if let Err(r) = self.apply_grid_setpoint_gate(st, &mut ap, &victron) {
            return r;
        }
        if let Err(r) = self.apply_grid_share_cap(st, &mut ap, &victron) {
            return r;
        }
        ap.requested_before_import = ap.value;
        if let Err(r) = self.apply_peak_shaving(st, &mut ap) {
            return r;
        }
        if let Err(r) = self.apply_grid_connection_ceiling(st, &mut ap) {
            return r;
        }
        if let Err(r) = self.apply_grid_connection_discharge_floor(st, &mut ap) {
            return r;
        }
        if let Err(r) = self.apply_discharge_floor_hold(st, &mut ap, &victron) {
            return r;
        }
        let keepalive_ms = match self.check_volatile_setpoint(&ap, &conf) {
            Ok(k) => k,
            Err(r) => return r,
        };
        let unchanged = match self.apply_unchanged_check(st, &ap, &conf, keepalive_ms) {
            Ok(u) => u,
            Err(r) => return r,
        };

        // === Schreiben ===
        let (action, kind) = se::control_target_action(source, paused, one_shot, unchanged.is_keepalive);
        let own_setpoint = target == "gridSetpointW" && !unchanged.has_emulate;
        if own_setpoint {
            self.releases().sending(target, Some(ap.value));
        }
        let r = match self.apply_write_target(&ap, &conf, unchanged.has_emulate, run_seq, &ctl_run, kind, action).await {
            Ok(enc) => {
                if own_setpoint {
                    self.releases().confirmed(target, Some(ap.value), self.ctx.clock.now_ms());
                }
                self.apply_record_write_ok(st, &ap, &conf, unchanged, enc)
            }
            Err(err) => {
                if own_setpoint && err.0 == "emergency_stop_active" {
                    self.releases().not_sent(target, ap.value);
                }
                self.apply_record_write_err(&ap, err)
            }
        };
        if own_setpoint {
            self.persist_own_setpoint(st);
        }
        r
    }

    /// Ziel freigegeben, Adresse sicher (Node `applyControlTargetCore`, Kopf).
    fn apply_check_target(&self, st: &mut KernState, cfg: &Value, target: &str) -> Result<(Value, bool), Value> {
        let conf = cfg_get(cfg, &["controlWrite", target]).or_else(|| cfg_get(cfg, &["dvControl", target])).cloned();
        let Some(conf) = conf.filter(|c| truthy(c.get("enabled"))) else {
            return Err(json!({"ok": false, "error": "write target not enabled in config"}));
        };
        if let Some(e) = self.device_write_gate(st, cfg) {
            return Err(json!({"ok": false, "error": e}));
        }
        let addr = conf.get("address");
        if truthy(conf.get("sunspec")) && addr.is_none_or(Value::is_null) {
            return Err(json!({"ok": false, "error": "sunspec address not resolved yet (device scan pending)"}));
        }
        if to_number(addr) == 0.0 && !is_true(conf.get("allowAddressZero")) && addr.is_some_and(|a| !a.is_null()) {
            return Err(json!({"ok": false, "error": "unsafe address 0 blocked (set allowAddressZero=true to override)"}));
        }
        // Number(null) === 0 blockt auch `null`
        if addr == Some(&Value::Null) && !is_true(conf.get("allowAddressZero")) {
            return Err(json!({"ok": false, "error": "unsafe address 0 blocked (set allowAddressZero=true to override)"}));
        }
        let mqtt = transport_is_mqtt(cfg);
        if target != "feedExcessDcPv" && conf.get("emulate").is_none_or(Value::is_null) && !mqtt && !is_register_address(addr) {
            let shown = match addr {
                None => "undefined".to_owned(),
                Some(a) => dvhub_core::http::json_text(a),
            };
            return Err(json!({"ok": false, "error": format!("no valid register address for {target} (address={shown}), write blocked")}));
        }
        Ok((conf, mqtt))
    }

    /// Not-Halt-Tor (T-0099): Quelle im Halt zugelassen? Liefert `(paused, one_shot)`.
    fn apply_not_halt_gate(
        &self,
        st: &mut KernState,
        cfg: &Value,
        target: &str,
        value: f64,
        source: &str,
        hooks: &dyn ControlHooks,
    ) -> Result<(bool, bool), Value> {
        let paused = st.paused();
        // Not-Halt gedrückt, der Kern ist aber noch nicht an der Reihe: dieser Takt oder Befehl schreibt nichts mehr – auch
        // keine Ausnahme, die erst für den vollzogenen Not-Halt gilt.
        if !paused && self.ctx.gate.is_halted() {
            return Err(json!({"ok": false, "blocked": true, "error": "emergency_stop_active"}));
        }
        let lw_discharge = st.last_write("maxDischargeW").cloned();
        let peak_restore = source == "peak_shaving_restore" && target == "maxDischargeW" && value == 0.0;
        let gc_restore = source == "grid_connection_restore"
            && target == "maxDischargeW"
            && value >= 0.0
            && match &lw_discharge {
                Some(lw) => get_num(lw.get("value")) > 0.0 && value < get_num(lw.get("value")),
                None => self.discharge_known_above(cfg, value, hooks),
            };
        if paused
            && source == "grid_connection_restore"
            && target == "maxDischargeW"
            && lw_discharge.is_none()
            && value >= 0.0
            && self.fresh_discharge_readback(cfg) == Some(value)
        {
            return Err(json!({"ok": true, "skipped": true, "reason": "already_set"}));
        }
        // Mehr-GX-Übergabe (`dvhub-grid` `floorHandoff.isStopRestore`): nur genau den angemeldeten Rückkehrwert.
        let handoff_restore = source == "multi_gx_handoff_stop" && target == "maxDischargeW" && hooks.floor_stop_restore(value);
        let one_shot = peak_restore || gc_restore || handoff_restore;
        let used = one_shot && paused && one_shot_used(&mut st.ctrl, source);
        if paused && (used || (!not_halt::allows_control_source(source, &self.policy) && !one_shot)) {
            let key = format!("{target}|{source}");
            let logged = obj(&mut st.ctrl, "_stopBlockLogged");
            if !is_true(logged.get(&key)) {
                logged.insert(key, json!(true));
                self.log("control_write_blocked_nothalt", json!({"target": target, "value": n(value), "source": source}), Severity::Warn);
            }
            return Err(json!({"ok": false, "blocked": true, "error": "emergency_stop_active"}));
        }
        if one_shot && paused {
            obj_root(not_halt_one_shot_state(&mut st.ctrl).entry("used").or_insert_with(|| json!({}))).insert(source.into(), json!(true));
        }
        Ok((paused, one_shot))
    }

    /// Abgelaufener gespeicherter EOS-Plan wird nicht mehr geschrieben.
    fn apply_reject_expired_plan(&self, ap: &Apply<'_>) -> Result<(), Value> {
        let Apply { cfg, target, source, origin, now, .. } = *ap;
        let value = ap.value;
        if let Some(sp) = &origin.stored_plan {
            let r = json!({"_stored": sp.get("_stored"), "planAt": sp.get("planAt")});
            if plan_rule_age_state(&r, eos_plan_keep_ms(cfg), now, self.ctx.clock.mono()) != "ok" {
                self.info(
                    "control_write_rejected",
                    json!({"target": target, "value": n(value), "source": source, "reason": "eos_plan_expired"}),
                );
                return Err(json!({"ok": false, "error": "eos_plan_expired"}));
            }
        }
        Ok(())
    }

    /// Grenzen (T-0080): Wertebereich, Mindest-SoC nie unter den harten Boden.
    fn apply_bounds(&self, ap: &mut Apply<'_>) -> Result<(), Value> {
        let Apply { cfg, target, source, .. } = *ap;
        let mut value = ap.value;
        if let Some(b) = control_write_bounds_error(target, value) {
            self.info("control_write_rejected", json!({"target": target, "value": n(value), "source": source, "reason": b["error"]}));
            return Err(json!({"ok": false, "error": b["error"]}));
        }
        if target == "minSocPct" {
            let floor = cfg_num(cfg, &["optimizer", "hardFloorSocPct"], 5.0);
            let (c, clamped) = clamp_min_soc(value, floor);
            if clamped {
                self.info(
                    "control_minsoc_clamped",
                    json!({"requested": n(value), "clampedTo": n(c), "floorPct": n(floor), "source": source}),
                );
                value = c;
            }
        }
        ap.value = value;
        Ok(())
    }

    /// feedExcessDcPv: ein Schreibweg (applyDvVictronControl).
    async fn apply_feed_excess_dc_pv(&self, st: &mut KernState, ap: &Apply<'_>) -> Value {
        let Apply { cfg, target, source, now, .. } = *ap;
        let value = ap.value;
        let feed_in = value == 1.0;
        if !is_true(cfg_get(cfg, &["dvControl", "enabled"])) && !feed_in {
            self.info(
                "control_write_rejected",
                json!({"target": target, "value": n(value), "source": source, "reason": "dv_control_disabled"}),
            );
            return json!({"ok": false, "error": "dv_control_disabled"});
        }
        let dvc = dv_ctrl(&st.ctrl);
        if let Some(block) = se::feed_in_mandatory_block_reason(&dvc)
            && feed_in
            && !se::is_mandatory_control_source(source)
        {
            let e = format!("feed_in_blocked_{block}");
            self.info("control_write_rejected", json!({"target": target, "value": n(value), "source": source, "reason": e}));
            return json!({"ok": false, "error": e});
        }
        if self.dv_write_unneeded(st, feed_in, true) {
            st.active_set(target, json!({"value": n(value), "source": source, "at": now, "skipped": true, "reason": "unchanged"}));
            return json!({"ok": true, "skipped": true, "reason": "unchanged"});
        }
        let seq_key = if feed_in { "1" } else { "0" };
        let write_type = if cfg_get(cfg, &["dvControl", "feedExcessDcPv", "sequence", seq_key]).is_some_and(Value::is_array) {
            "sequence"
        } else {
            "dv_control"
        };
        Box::pin(self.apply_dv_victron_control(st, cfg, feed_in, true, Some(source))).await;
        let dv = st.ctrl.get("dvControl").and_then(|d| d.get("feedExcessDcPv")).cloned();
        if !dv.as_ref().is_some_and(|d| is_true(d.get("ok"))) {
            let e = dv.as_ref().and_then(|d| d.get("error")).and_then(Value::as_str).unwrap_or("dv_control_failed").to_owned();
            self.info("control_write_error", json!({"target": target, "value": n(value), "source": source, "error": e}));
            return json!({"ok": false, "error": e});
        }
        obj(&mut st.schedule, "lastWrite")
            .insert(target.into(), json!({"value": n(value), "source": source, "writeType": write_type, "at": now}));
        st.active_set(target, json!({"value": n(value), "source": source, "at": now}));
        self.info("control_write", json!({"target": target, "value": n(value), "source": source, "writeType": write_type}));
        self.control_event("control_write", target, Some(value), source, "runtime", json!({"writeType": write_type}));
        json!({"ok": true, "writeType": write_type})
    }

    /// Offene Sammelzeilen ablegen (beim Beenden, sonst gingen sie verloren).
    pub async fn flush_keepalive_rows(&self) {
        let Ok(mut st) = tokio::time::timeout(std::time::Duration::from_secs(1), self.st.lock()).await else { return };
        let targets: Vec<String> =
            st.schedule.get("_kaAgg").and_then(Value::as_object).into_iter().flatten().map(|(k, _)| k.clone()).collect();
        let now = self.ctx.clock.now_ms();
        for t in targets {
            self.keepalive_row(&mut st, &t, now);
        }
    }

    /// Die gesammelten Auffrischungen eines Ziels als eine Zeile ablegen (`meta`: `count`, `lastAt`). Die Zeile trägt den
    /// Zeitpunkt des letzten Befehls.
    fn keepalive_row(&self, st: &mut KernState, target: &str, now: i64) {
        let Some(a) = st.schedule.get_mut("_kaAgg").and_then(|a| a.get_mut(target)).and_then(Value::as_object_mut) else { return };
        let rows = get_num(a.get("rows"));
        a.insert("rowAt".into(), json!(now));
        if rows.is_nan() || rows <= 0.0 {
            return;
        }
        a.insert("rows".into(), json!(0));
        let value = get_num(a.get("value"));
        let Some(row) = a.remove("row") else { return };
        let text = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let mut meta = row.get("meta").cloned().unwrap_or_else(|| json!({}));
        meta["keepalive"] = json!(true);
        meta["count"] = n(rows);
        meta["lastAt"] = row.get("lastAt").cloned().unwrap_or(Value::Null);
        let at = row.get("lastAt").and_then(Value::as_i64).unwrap_or(now);
        self.control_event_at(
            at,
            "control_write",
            target,
            Some(value),
            &text("reason"),
            &text("source"),
            meta,
            &dvhub_core::Actor::default(),
        );
    }

    /// Einspeise-Puffer als Untergrenze (#12).
    fn apply_export_buffer_floor(&self, st: &mut KernState, ap: &mut Apply<'_>) -> Result<(), Value> {
        let Apply { cfg, target, source, now, .. } = *ap;
        let mut value = ap.value;
        if target == "gridSetpointW" {
            let floor = se::export_buffer_floor_w(cfg);
            let eligible = floor.is_some()
                && !se::is_mandatory_control_source(source)
                && source != "sell_price_floor"
                && !is_true(st.ctrl_get("negativePriceActive"));
            if let (true, Some(floor_w)) = (eligible, floor) {
                let price = self.price_now(now);
                if price.is_some_and(|p| p >= 0.0) && value.is_finite() && value <= 0.0 && value > floor_w {
                    let key = format!("{source}|{}", dvhub_config::js::number_to_string(floor_w));
                    if st.ctrl_get("_exportBufferKey").and_then(Value::as_str) != Some(key.as_str()) {
                        st.set_ctrl("_exportBufferKey", json!(key));
                        self.info(
                            "export_buffer_floor",
                            json!({"requested": n(value), "floorW": n(floor_w), "source": source, "priceCt": price.map(n)}),
                        );
                    }
                    value = floor_w;
                } else if !st.ctrl_get("_exportBufferKey").is_none_or(Value::is_null) && !price.is_some_and(|p| p >= 0.0) {
                    st.set_ctrl("_exportBufferKey", Value::Null);
                }
            } else if !st.ctrl_get("_exportBufferKey").is_none_or(Value::is_null) {
                st.set_ctrl("_exportBufferKey", Value::Null);
            }
        }
        ap.value = value;
        Ok(())
    }

    /// EEG/§14a-Tor: Netzladen und erzwungene Entladung.
    fn apply_grid_setpoint_gate(&self, st: &mut KernState, ap: &mut Apply<'_>, victron: &Value) -> Result<(), Value> {
        let Apply { cfg, target, source, now, eos_charge, .. } = *ap;
        let mut value = ap.value;
        let mut no_grid_charge = ap.no_grid_charge;
        if target == "gridSetpointW" {
            let num = value;
            let charge_ok = may_execute_grid_charge(cfg, eos_charge);
            let allow_discharge = truthy(cfg_get(cfg, &["optimizer", "allowGridDischarge"]));
            // Der Netz-Standard beendet Regeln und Handvorgaben. Lassen ihn die Freigaben nicht zu, gilt 0 W, sonst bliebe deren
            // Sollwert am Gerät. Emulierte Ziele geben nach einer Ablehnung die Steuerung zurück. Sungrow darf bei bekannter Last
            // bis zur Hauslast beziehen (unten).
            let not_allowed = (num > 0.0 && !charge_ok) || (num <= FORCED_EXPORT_THRESHOLD_W && !allow_discharge);
            let other_way = registry_emulate(cfg_get(cfg, &["controlWrite", "gridSetpointW"])).is_some()
                || (num > 0.0
                    && sungrow_ems_conf(cfg)
                    && se::live_net_load_hold_w(cfg, victron, &self.ctx.state.get(Slice::Meter), 0.0, now as f64).known);
            if source == "default" && not_allowed && !other_way {
                if st.ctrl_get("_gridDefaultNotAllowed") != Some(&n(num)) {
                    st.set_ctrl("_gridDefaultNotAllowed", n(num));
                    self.info(
                        "grid_default_not_allowed",
                        json!({"value": n(num), "text": "Der Netz-Standard ist mit den Freigaben nicht erlaubt. Es gilt 0 W."}),
                    );
                }
                ap.value = 0.0;
                return Ok(());
            }
            if num > 0.0 && !charge_ok && source != "eos_grid_hold" {
                let set = cfg_num(cfg, &["optimizer", "eosGridHoldMarginW"], HOLD_MARGIN_W);
                let margin = if set == HOLD_MARGIN_W { NO_GRID_CHARGE_MARGIN_W } else { dvhub_control::js::max(0.0, set) };
                let nl = se::live_net_load_hold_w(cfg, victron, &self.ctx.state.get(Slice::Meter), margin, now as f64);
                if !sungrow_ems_conf(cfg) || !nl.known {
                    self.info(
                        "control_write_rejected",
                        json!({"target": target, "value": n(num), "source": source, "reason": "grid_charge_not_allowed"}),
                    );
                    return Err(json!({"ok": false, "error": "grid_charge_not_allowed"}));
                }
                let capped = dvhub_control::js::min(num, nl.hold_w);
                no_grid_charge = true;
                if capped != num {
                    if st.ctrl_get("_gridChargeCapKey").and_then(Value::as_str) != Some(source) {
                        st.set_ctrl("_gridChargeCapKey", json!(source));
                        self.info("grid_charge_capped_to_load", json!({"requested": n(num), "cappedTo": n(capped), "loadW": nl.load_w.map(n), "pvW": nl.pv_w.map(n), "source": source}));
                    }
                } else if st.ctrl_get("_gridChargeCapKey").and_then(Value::as_str) == Some(source) {
                    st.set_ctrl("_gridChargeCapKey", Value::Null);
                }
                value = capped;
            }
            let forced = num <= FORCED_EXPORT_THRESHOLD_W && !se::is_mandatory_control_source(source) && source != "dc_export_mode";
            if forced && !allow_discharge {
                self.info(
                    "control_write_rejected",
                    json!({"target": target, "value": n(num), "source": source, "reason": "grid_discharge_not_allowed"}),
                );
                return Err(json!({"ok": false, "error": "grid_discharge_not_allowed"}));
            }
        }
        ap.value = value;
        ap.no_grid_charge = no_grid_charge;
        Ok(())
    }

    /// Netzstrom im Akku: Export auf Live-PV-Ueberschuss deckeln.
    fn apply_grid_share_cap(&self, st: &mut KernState, ap: &mut Apply<'_>, victron: &Value) -> Result<(), Value> {
        let Apply { cfg, target, source, now, .. } = *ap;
        let mut value = ap.value;
        let hooks = ap.hooks.clone();
        let cap_key = st.ctrl_get("_gridShareCapKey").and_then(Value::as_str).map(str::to_owned);
        let gs = se::grid_share_cap_stage(target, value, source, hooks.grid_share_locked(), cap_key.as_deref(), || {
            se::grid_share_live_cap_w(cfg, victron, now as f64)
        });
        if let Some((req, to)) = gs.log {
            self.info("grid_share_export_capped", json!({"requested": n(req), "cappedTo": n(to), "source": source}));
        }
        if gs.cap_key != cap_key {
            st.set_ctrl("_gridShareCapKey", gs.cap_key.map_or(Value::Null, Value::String));
        }
        value = gs.value;
        ap.value = value;
        Ok(())
    }

    /// Peak Shaving (`dvhub-grid`).
    fn apply_peak_shaving(&self, st: &mut KernState, ap: &mut Apply<'_>) -> Result<(), Value> {
        let Apply { cfg, target, source, now, .. } = *ap;
        let mut value = ap.value;
        let hooks = ap.hooks.clone();
        if target == "gridSetpointW"
            && se::is_mandatory_control_source(source)
            && let Some(ps) = st.ctrl_mut().get_mut("_peakShaving").and_then(Value::as_object_mut)
            && ps.get("clamp").is_some_and(|c| !c.is_null())
        {
            ps.insert("clamp".into(), Value::Null);
            ps.insert("_clampKey".into(), Value::Null);
        }
        if target == "gridSetpointW"
            && !se::is_mandatory_control_source(source)
            && let Some(res) = hooks.peak_shaving_clamp(cfg, value, source)
        {
            let ps = obj(&mut st.ctrl, "_peakShaving");
            match &res.mode {
                None => {
                    ps.insert("clamp".into(), Value::Null);
                    ps.insert("_clampKey".into(), Value::Null);
                }
                Some(mode) => {
                    let req = dvhub_types::js::math_round(value);
                    let vw = dvhub_types::js::math_round(res.value);
                    ps.insert(
                        "clamp".into(),
                        json!({"requestedW": n(req), "valueW": n(vw), "mode": mode, "reason": res.reason, "source": source, "at": now}),
                    );
                    let key = format!("{mode}|{source}|{}", res.reason);
                    if ps.get("_clampKey").and_then(Value::as_str) != Some(key.as_str()) {
                        ps.insert("_clampKey".into(), json!(key));
                        self.info("peak_shaving_clamp", json!({"requestedW": n(req), "valueW": n(vw), "mode": mode, "reason": res.reason, "source": source, "limitW": res.limit_w.map(n), "targetW": res.target_w.map(n)}));
                    }
                    if res.clamped {
                        value = vw;
                    }
                }
            }
        }
        ap.value = value;
        Ok(())
    }

    /// Netzanschluss: Decke des positiven Sollwerts (`dvhub-grid`).
    fn apply_grid_connection_ceiling(&self, st: &mut KernState, ap: &mut Apply<'_>) -> Result<(), Value> {
        let Apply { target, source, origin, now, eos_charge, requested_before_import, .. } = *ap;
        let mut value = ap.value;
        let hooks = ap.hooks.clone();
        if target == "gridSetpointW" && !se::is_mandatory_control_source(source) {
            let ceiling = hooks.battery_ceiling_w();
            let gc = obj(&mut st.ctrl, "_gridConnection");
            match ceiling {
                None => {
                    gc.insert("clamp".into(), Value::Null);
                    gc.insert("_clampKey".into(), Value::Null);
                }
                Some(ceil) => {
                    let requested = requested_before_import;
                    if requested.is_finite() && requested > 0.0 {
                        let mut r = json!({"requestedW": n(dvhub_types::js::math_round(requested)), "source": source, "at": now});
                        if eos_charge {
                            r["eosGridCharge"] = json!(true);
                        }
                        if let Some(sp) = &origin.stored_plan {
                            r["storedPlan"] = sp.clone();
                        }
                        gc.insert("request".into(), r);
                    }
                    let capped = dvhub_control::import_limit::cap_positive_setpoint(Some(&n(value)), Some(&n(ceil)));
                    match capped {
                        Some(cv) if cv != value => {
                            gc.insert("clamp".into(), json!({"requestedW": n(dvhub_types::js::math_round(requested)), "valueW": n(cv), "ceilingW": n(ceil), "source": source, "at": now}));
                            let key = format!("{source}|{}", dvhub_config::js::number_to_string(cv));
                            let new_key = gc.get("_clampKey").and_then(Value::as_str) != Some(key.as_str());
                            if new_key {
                                gc.insert("_clampKey".into(), json!(key));
                            }
                            if new_key {
                                let kw = dvhub_types::js::to_fixed(cv / 1000.0, 1).replace('.', ",");
                                self.info("grid_connection_clamp", json!({"requestedW": n(dvhub_types::js::math_round(requested)), "valueW": n(cv), "ceilingW": n(ceil), "source": source,
                                    "text": format!("Netzanschluss: begrenzt Akku-Ladung (Netz-Sollwert) auf {kw} kW")}));
                                self.control_event(
                                    "grid_connection_clamp",
                                    target,
                                    Some(cv),
                                    source,
                                    "runtime",
                                    json!({"requestedW": n(dvhub_types::js::math_round(requested)), "ceilingW": n(ceil)}),
                                );
                            }
                            value = cv;
                        }
                        _ => {
                            gc.insert("clamp".into(), Value::Null);
                            gc.insert("_clampKey".into(), Value::Null);
                        }
                    }
                }
            }
        }
        ap.value = value;
        Ok(())
    }

    /// Netzanschluss: Entlade-Boden "Akku zuerst" (`dvhub-grid`).
    fn apply_grid_connection_discharge_floor(&self, st: &mut KernState, ap: &mut Apply<'_>) -> Result<(), Value> {
        let Apply { target, source, now, .. } = *ap;
        let mut value = ap.value;
        let hooks = ap.hooks.clone();
        if target == "maxDischargeW"
            && !se::is_mandatory_control_source(source)
            && !source.starts_with("grid_connection")
            && let Some(floor) = hooks.discharge_floor_w()
        {
            let gc = obj(&mut st.ctrl, "_gridConnection");
            let clamped = value != -1.0 && value < floor;
            let seq = get_num(gc.get("dischargeSeq"));
            let seq = if seq.is_finite() { seq } else { 0.0 } + 1.0;
            gc.insert("dischargeSeq".into(), n(seq));
            gc.insert(
                "dischargeRequest".into(),
                json!({"requestedW": n(value), "source": source, "seq": n(seq), "clamped": clamped, "at": now}),
            );
            if clamped {
                let kw = dvhub_types::js::to_fixed(floor / 1000.0, 1).replace('.', ",");
                self.info(
                    "grid_connection_discharge_floor",
                    json!({"requestedW": n(value), "valueW": n(floor), "source": source,
                        "text": format!("Netzanschluss: Akku zuerst — Entladegrenze bleibt bei {kw} kW, bis die Spitze vorbei ist")}),
                );
                value = floor;
            }
        }
        ap.value = value;
        Ok(())
    }

    /// Entlade-Boden (T-0075).
    fn apply_discharge_floor_hold(&self, st: &mut KernState, ap: &mut Apply<'_>, victron: &Value) -> Result<(), Value> {
        let Apply { cfg, target, source, now, requested_before_buffer, .. } = *ap;
        let mut value = ap.value;
        let mut release_for_floor = ap.release_for_floor;
        let hooks = ap.hooks.clone();
        if let Some(safe) = se::discharge_floor_hold(target, value) {
            let soc_raw = hooks.floor_soc_pct(victron);
            let soc = soc_raw.as_ref().map_or(f64::NAN, |v| to_number(Some(v)));
            let floor_pct = cfg_num(cfg, &["optimizer", "hardFloorSocPct"], 5.0);
            let max_age = cfg_num(cfg, &["victron", "telemetryMaxAgeMs"], 90_000.0);
            let unknown = soc_raw.as_ref().is_none_or(Value::is_null) || !soc.is_finite();
            let stale = se::victron_field_stale(victron, "soc", max_age, now as f64);
            let frozen = is_true(victron.get("freeze").and_then(|f| f.get("active")));
            let mismatched = is_true(victron.get("sourceMismatch").and_then(|f| f.get("active")));
            if unknown || frozen || mismatched || stale || soc <= floor_pct {
                let reason = if unknown {
                    "soc_unknown"
                } else if frozen {
                    "telemetry_frozen"
                } else if mismatched {
                    "source_mismatch"
                } else if stale {
                    "soc_stale"
                } else {
                    "below_hard_floor"
                };
                // Nur bei frischem, glaubwürdigem Ladestand am Boden darf die zweite Anlage die Einspeisung übernehmen
                // (`dvhub-grid` `floorHandoff.onFloorHold`); sonst hält der Boden wie immer.
                let handoff = if reason == "below_hard_floor" {
                    let req = json!({"target": target, "requested": n(value), "original": n(requested_before_buffer), "source": source});
                    hooks.floor_hold(cfg, &req, &json!({"ctrl": st.ctrl, "schedule": st.schedule}))
                } else {
                    None
                };
                if let Some(w) = handoff {
                    value = w;
                } else {
                    let at = to_number(victron.get("fieldUpdatedAt").and_then(|f| f.get("soc")));
                    let age = (at > 0.0).then(|| n(now as f64 - at));
                    self.info(
                        "control_discharge_floor",
                        json!({"target": target, "requested": n(value), "soc": if unknown { Value::Null } else { n(soc) },
                        "ageMs": age, "floorPct": n(floor_pct), "reason": reason}),
                    );
                    value = safe;
                    if reason != "below_hard_floor" {
                        release_for_floor = true;
                    }
                }
            }
        }
        ap.value = value;
        ap.release_for_floor = release_for_floor;
        Ok(())
    }

    /// Fluechtiger Sollwert braucht Keepalive; liefert `keepalive_ms`.
    fn check_volatile_setpoint(&self, ap: &Apply<'_>, conf: &Value) -> Result<f64, Value> {
        let Apply { cfg, target, source, mqtt, .. } = *ap;
        let value = ap.value;
        let addr = conf.get("address");
        let keepalive_ms = match conf.get("keepaliveMs").filter(|v| !v.is_null()) {
            Some(v) => to_number(Some(v)),
            None if target == "gridSetpointW" => cfg_num(cfg, &["schedule", "controlKeepaliveMs"], 0.0),
            None => 0.0,
        };
        if !mqtt
            && target == "gridSetpointW"
            && to_number(addr) == VOLATILE_SETPOINT_ADDR
            && !(keepalive_ms > 0.0 && keepalive_ms <= 60_000.0)
        {
            self.info(
                "control_write_blocked",
                json!({"target": target, "value": n(value), "source": source, "address": addr,
                "reason": "volatile_setpoint_requires_keepalive", "keepaliveMs": n(keepalive_ms)}),
            );
            return Err(
                json!({"ok": false, "error": format!("reg {VOLATILE_SETPOINT_ADDR} (volatile ESS setpoint) requires schedule.controlKeepaliveMs in (0,60000]; refusing write to avoid Multi Passthru (keepaliveMs={})", dvhub_config::js::number_to_string(keepalive_ms))}),
            );
        }
        Ok(keepalive_ms)
    }

    /// Unveraendert / Keepalive: Schreiben ueberspringen oder als Keepalive markieren.
    fn apply_unchanged_check(&self, st: &mut KernState, ap: &Apply<'_>, conf: &Value, keepalive_ms: f64) -> Result<Unchanged, Value> {
        let Apply { target, source, origin, now, eos_charge, .. } = *ap;
        let value = ap.value;
        let no_grid_charge = ap.no_grid_charge;
        let mut origin_mark = Map::new();
        if eos_charge && value > 0.0 {
            origin_mark.insert("eosGridCharge".into(), json!(true));
        }
        if let Some(sp) = &origin.stored_plan {
            origin_mark.insert("storedPlan".into(), sp.clone());
        }
        let prev = st.last_write(target).cloned();
        let has_emulate = conf.get("emulate").is_some_and(|e| !e.is_null());
        let ems_flags = has_emulate.then(|| format!("{}|{}", eos_charge && value > 0.0, no_grid_charge));
        let mut is_keepalive = false;
        let origin_changed = target == "gridSetpointW"
            && prev.as_ref().is_some_and(|p| {
                (st.plan_return_in_flight && source != "eos_grid_charge_revoked" && source != "eos_plan_expired")
                    || is_true(p.get("eosGridCharge")) != origin_mark.contains_key("eosGridCharge")
                    || p.get("storedPlan").and_then(|s| s.get("planAt")) != origin_mark.get("storedPlan").and_then(|s| s.get("planAt"))
            });
        if let Some(p) = &prev
            && get_num(p.get("value")) == value
        {
            if origin_changed || (ems_flags.is_some() && st.last_ems_flags.is_some() && st.last_ems_flags != ems_flags) {
                is_keepalive = true;
            } else {
                let since = st.last_write_mono.get(target).map_or_else(
                    || now as f64 - get_num(p.get("at")),
                    |m| self.ctx.clock.mono().saturating_duration_since(*m).as_millis() as f64,
                );
                let since = dvhub_types::js::math_round(since);
                let act_no_ka =
                    registry_emulate(Some(conf)).is_some() && keepalive_ms.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater);
                if !act_no_ka && !(keepalive_ms > 0.0 && since >= keepalive_ms) {
                    let mut a = json!({"value": n(value), "source": source, "at": now, "skipped": true, "reason": "unchanged", "heldSinceMs": n(since)});
                    for (k, v) in &origin_mark {
                        a[k] = v.clone();
                    }
                    st.active_set(target, a);
                    let sk = obj(&mut st.schedule, "_lastSkipKey");
                    let vs = dvhub_config::js::number_to_string(value);
                    if sk.get(target).and_then(Value::as_str) != Some(vs.as_str()) {
                        sk.insert(target.into(), json!(vs));
                        self.info(
                            "control_write_skipped",
                            json!({"target": target, "value": n(value), "source": source, "reason": "unchanged", "heldSinceMs": n(since)}),
                        );
                    }
                    return Err(json!({"ok": true, "skipped": true, "reason": "unchanged", "heldSinceMs": n(since)}));
                }
                is_keepalive = true;
            }
        }
        if let Some(sk) = st.schedule.get_mut("_lastSkipKey").and_then(Value::as_object_mut) {
            sk.remove(target);
        }
        Ok(Unchanged { origin_mark, ems_flags, is_keepalive, has_emulate })
    }

    /// Schreibweg: Aktuator/Emulation oder Roh-Register ueber das Schreibtor (Node `submitInverter`).
    #[allow(clippy::too_many_arguments)]
    async fn apply_write_target(
        &self,
        ap: &Apply<'_>,
        conf: &Value,
        has_emulate: bool,
        run_seq: u64,
        ctl_run: &dvhub_core::LegacyRun,
        kind: se::ControlKind,
        action: se::ControlAction,
    ) -> Result<WriteEnc, (String, bool, bool, bool)> {
        let Apply { cfg, target, source, eos_charge, mqtt, .. } = *ap;
        let value = ap.value;
        let no_grid_charge = ap.no_grid_charge;
        let release_for_floor = ap.release_for_floor;
        if has_emulate {
            let name = conf.get("emulate").map(|e| dvhub_config::js::to_js_string(Some(e))).unwrap_or_default();
            let bat = self.ctx.ports.battery.get();
            if !bat.supports(&name) || (name == "sungrow-ems" && target != "gridSetpointW") {
                return Err((format!("unsupported emulate: {name}"), false, false, false));
            }
            let Some(bt) = battery_target(target) else { return Err((format!("unsupported emulate: {name}"), false, false, false)) };
            let r = bat
                .apply_setpoint(
                    &name,
                    bt,
                    value,
                    source,
                    ApplyOptions {
                        no_grid_charge: no_grid_charge || source == "eos_grid_hold",
                        release_for_floor,
                        eos_grid_charge: eos_charge,
                    },
                )
                .await;
            if !r.ok {
                let e =
                    r.error.unwrap_or_else(|| if name == "sungrow-ems" { "sungrow_ems_failed".into() } else { format!("{name}_failed") });
                // Node: `releasePending`/`deferred` melden wie ein Lesefehler selbst (kein control_write_error).
                return Err((e, !r.blocked, r.read_error, r.release_pending || r.deferred));
            }
            return Ok(WriteEnc { pending: r.pending, ..WriteEnc::plain(value, json!(name)) });
        }
        let mut legacy: Option<dvhub_core::LegacyWire> = None;
        let mut enc = if mqtt {
            WriteEnc::plain(value, json!("mqtt"))
        } else {
            let (raw, words, scaled, wt, wo) = crate::register_io::encode(target, value, conf).map_err(|e| (e, false, false, false))?;
            let fc_conf = to_number(conf.get("fc"));
            let fc = if truthy(conf.get("fc")) {
                fc_conf
            } else if words.len() > 1 {
                16.0
            } else {
                6.0
            };
            if fc == 6.0 && words.len() != 1 {
                return Err((format!("fc6 only supports one register, got {}", words.len()), false, false, false));
            }
            if fc != 6.0 && fc != 16.0 {
                return Err((format!("unsupported write fc: {}", dvhub_config::js::number_to_string(fc)), false, false, false));
            }
            legacy = Some(crate::dv_flag::legacy_wire(conf, words.clone(), fc == 16.0).map_err(|e| (e, false, false, false))?);
            WriteEnc {
                raw: json!(raw),
                words: json!(words),
                scaled: n(scaled),
                write_type: json!(wt),
                word_order: wo,
                fc: n(fc),
                pending: false,
            }
        };
        let op = GateOp {
            device: INVERTER_DEVICE.into(),
            point: target.into(),
            value: EngValue::Number(value),
            requested: None,
            source: source.into(),
            kind: gate_kind(kind),
            action: gate_action(action),
            lease: None,
            constraints: ConstraintSet::default(),
            valid_until_ms: None,
            tick: Tick { loop_: Loop::Eval, seq: run_seq },
            step: 0,
            rule_id: None,
            confirmed_by: None,
        };
        // Modbus: Roh-Register-Weg mit der Lauf-Zulassung (Node `submitInverter(ctlRun, …, {fn, args})`); MQTT:
        // Vertragsoperation an die MQTT-Senke.
        self.ctx.gate.set_release(INVERTER_DEVICE, crate::dv_flag::inverter_release_state(cfg));
        if legacy.is_none() {
            self.mqtt_target_current(cfg).map_err(|e| (e, false, false, false))?;
        }
        let w = legacy.unwrap_or_else(dvhub_core::LegacyWire::mqtt);
        let r = self.ctx.gate.submit_legacy(op, w, Some(ctl_run)).await;
        // Ohne Broker (HTTP-Abholung, z. B. Loxone) meldet die Senke `pickupPending` (Node `mqttRes.pushOnly`).
        if mqtt && r.detail.as_deref() == Some("pickupPending") {
            enc.write_type = json!("http_pickup");
        }
        match r.outcome {
            Outcome::Ok | Outcome::SkippedUnchanged => {}
            Outcome::BlockedReadonly => {
                crate::read_only_guard::note_blocked_write(&format!("{target}={value}"));
                let fc = enc.fc.as_f64().unwrap_or(6.0) as u8;
                return Err((crate::read_only_guard::legacy_violation_message(mqtt, fc, target), false, false, false));
            }
            Outcome::BlockedNothalt => return Err(("emergency_stop_active".into(), false, false, false)),
            _ => return Err((r.error.or(r.reason).or(r.detail).unwrap_or_else(|| "write failed".into()), false, false, false)),
        }
        Ok(enc)
    }

    /// Schreiben gelungen: Merker, Pruef-Plan, Logzeilen, Ereignis; Antwort mit Kodierung.
    fn apply_record_write_ok(&self, st: &mut KernState, ap: &Apply<'_>, conf: &Value, u: Unchanged, enc: WriteEnc) -> Value {
        let Apply { cfg, target, source, now, .. } = *ap;
        let value = ap.value;
        let addr = conf.get("address");
        let Unchanged { origin_mark, ems_flags, is_keepalive, has_emulate } = u;
        let WriteEnc { raw, words, scaled, write_type, word_order, fc, pending } = enc;
        if has_emulate {
            st.last_ems_flags = ems_flags;
        }
        let mut lw = without_undefined_address(
            json!({"value": n(value), "source": source, "raw": raw, "words": words, "scaled": scaled,
                        "writeType": write_type, "fc": fc, "address": addr, "at": now, "keepalive": is_keepalive}),
            addr,
        );
        let mut act = json!({"value": n(value), "source": source, "at": now, "keepalive": is_keepalive});
        for (k, v) in &origin_mark {
            lw[k] = v.clone();
            act[k] = v.clone();
        }
        if pending {
            lw["pending"] = json!(true);
        }
        obj(&mut st.schedule, "lastWrite").insert(target.into(), lw);
        st.last_write_mono.insert(target.into(), self.ctx.clock.mono());
        st.active_set(target, act);
        if !has_emulate {
            self.maybe_schedule_write_verify(st, target, conf, cfg, is_keepalive);
        }
        let fields = without_undefined_address(
            json!({"target": target, "value": n(value), "raw": raw, "words": words, "scaled": scaled,
                        "writeType": write_type, "wordOrder": word_order, "fc": fc, "address": addr, "source": source}),
            addr,
        );
        let changed =
            is_keepalive && st.schedule.get("_kaAgg").and_then(|a| a.get(target)).is_none_or(|a| get_num(a.get("value")) != value);
        if !is_keepalive {
            let mut f = fields.clone();
            f["keepalive"] = json!(false);
            self.info("control_write", f);
            // Noch nicht abgelegte Auffrischungen zuerst, dann gilt der neue Wert als Ausgangspunkt.
            self.keepalive_row(st, target, now);
            obj(&mut st.schedule, "_kaAgg")
                .insert(target.into(), json!({"count": 0, "lastLogAt": now, "value": n(value), "rows": 0, "rowAt": now}));
        } else {
            if changed {
                self.keepalive_row(st, target, now);
            }
            let agg = obj(&mut st.schedule, "_kaAgg");
            let a = obj_root(agg.entry(target).or_insert_with(|| json!({"count": 0, "lastLogAt": now, "value": n(value)})));
            if changed {
                a.insert("count".into(), json!(0));
                a.insert("lastLogAt".into(), json!(now));
                a.insert("value".into(), n(value));
                a.insert("rows".into(), json!(0));
                a.insert("rowAt".into(), json!(now));
            }
            let count = get_num(a.get("count")) + 1.0;
            a.insert("count".into(), n(count));
            if now as f64 - get_num(a.get("lastLogAt")) >= KEEPALIVE_LOG_THROTTLE_MS {
                let mut f = fields.clone();
                f["keepalive"] = json!(true);
                f["count"] = n(count);
                f["throttleMs"] = n(KEEPALIVE_LOG_THROTTLE_MS);
                a.insert("count".into(), json!(0));
                a.insert("lastLogAt".into(), json!(now));
                self.info("control_keepalive", f);
            }
        }
        let src = if source.contains("optimization") { "optimizer" } else { "runtime" };
        let meta = without_undefined_address(
            json!({"raw": raw, "words": words, "scaled": scaled, "writeType": write_type, "fc": fc, "address": addr}),
            addr,
        );
        // Erster Write und jede Änderung sofort; Auffrischungen gesammelt.
        if is_keepalive && !changed {
            let a = obj_root(obj(&mut st.schedule, "_kaAgg").entry(target).or_insert_with(|| json!({})));
            let rows = get_num(a.get("rows")).max(0.0) + 1.0;
            a.insert("rows".into(), n(rows));
            a.insert("row".into(), json!({"reason": source, "source": src, "meta": meta, "lastAt": now}));
            if now as f64 - get_num(a.get("rowAt")) >= KEEPALIVE_ROW_MS {
                self.keepalive_row(st, target, now);
            }
        } else {
            self.control_event("control_write", target, Some(value), source, src, meta);
        }
        let mut r = without_undefined_address(
            json!({"ok": true, "raw": raw, "words": words, "scaled": scaled, "writeType": write_type, "wordOrder": word_order, "fc": fc, "address": addr, "keepalive": is_keepalive}),
            addr,
        );
        if pending {
            r["pending"] = json!(true);
        }
        r
    }

    /// Schreiben fehlgeschlagen: Fehlerlog und Ereignis, Antwort mit EMS-Kennzeichen.
    fn apply_record_write_err(&self, ap: &Apply<'_>, err: (String, bool, bool, bool)) -> Value {
        let Apply { target, source, .. } = *ap;
        let value = ap.value;
        let (e, failure, read_error, quiet) = err;
        let mut ems_failure = false;
        let mut ems_read_error = false;
        ems_failure |= failure;
        ems_read_error |= read_error;
        if !ems_read_error && !quiet {
            self.info("control_write_error", json!({"target": target, "value": n(value), "source": source, "error": e}));
            self.control_event("control_write_error", target, value.is_finite().then_some(value), source, "runtime", json!({"error": e}));
        }
        let mut r = json!({"ok": false, "error": e});
        if ems_failure {
            r["emsFailure"] = json!(true);
        }
        if ems_read_error {
            r["readError"] = json!(true);
        }
        r
    }

    fn fresh_discharge_readback(&self, cfg: &Value) -> Option<f64> {
        let v = self.victron();
        let at = to_number(v.get("fieldUpdatedAt").and_then(|f| f.get("maxDischargeW")));
        let max_age = cfg_num(cfg, &["victron", "telemetryMaxAgeMs"], 90_000.0);
        let raw = v.get("maxDischargeW")?;
        if raw.is_null() || raw.as_str() == Some("") {
            return None;
        }
        let rb = to_number(Some(raw));
        let err = truthy(v.get("errors").and_then(|e| e.get("maxDischargeW")));
        (at > 0.0 && self.ctx.clock.now_ms() as f64 - at <= max_age && !err && rb.is_finite()).then_some(rb)
    }

    fn discharge_known_above(&self, cfg: &Value, value: f64, hooks: &dyn ControlHooks) -> bool {
        if let Some(rb) = self.fresh_discharge_readback(cfg) {
            return rb >= 0.0 && rb > value;
        }
        hooks.persisted_restore_w() == Some(value)
    }

    /// Node `deviceWriteGate`: unsichere Konfig (`writeSafety.ok === false`) oder Gerät nicht erkannt.
    pub(crate) fn device_write_gate(&self, st: &mut KernState, cfg: &Value) -> Option<String> {
        if let Some(ws) = cfg.get("writeSafety").filter(|w| w.get("ok") == Some(&Value::Bool(false))) {
            let reason = ws.get("reason").and_then(Value::as_str).unwrap_or("config_invalid").to_owned();
            if st.ctrl_get("_writeUnsafeAlarm").and_then(Value::as_str) != Some(reason.as_str()) {
                st.set_ctrl("_writeUnsafeAlarm", json!(reason));
                self.log(
                    "control_write_blocked_config_unsafe",
                    json!({"reason": reason, "manufacturer": ws.get("manufacturer"), "source": null}),
                    Severity::Error,
                );
            }
            return Some(format!("config_unsafe_{reason}"));
        }
        if !st.ctrl_get("_writeUnsafeAlarm").is_none_or(Value::is_null) {
            st.set_ctrl("_writeUnsafeAlarm", Value::Null);
        }
        device_gate_reason(cfg, &self.victron())
    }

    /// Netz-Sollwert des DC-Export-Modus halten: schreiben bei Abweichung über 50 W, nach 60 s oder ohne stehenden Wert
    /// (`true`), sonst nur auffrischen.
    async fn drive_dc_export(&self, st: &mut KernState, cfg: &Value, export_w: f64, origin: &Origin) -> bool {
        let now = self.ctx.clock.now_ms();
        let prev_val = st
            .schedule
            .get("active")
            .and_then(|a| a.get("gridSetpointW"))
            .and_then(|a| a.get("value"))
            .filter(|v| !v.is_null())
            .map(|v| to_number(Some(v)));
        let since = now as f64 - dvhub_control::js::or_zero(to_number(st.ctrl_get("_dcExportLastWriteAt")));
        let no_held = st.last_write("gridSetpointW").and_then(|l| l.get("value")).is_none_or(Value::is_null);
        if prev_val.is_none() || no_held || prev_val.is_some_and(|p| (export_w - p).abs() > 50.0) || since > 60_000.0 {
            Box::pin(self.apply_control_target(st, "gridSetpointW", export_w, "dc_export_mode", origin)).await;
            st.set_ctrl("_dcExportLastWriteAt", json!(now));
            return true;
        }
        let ka = match cfg_get(cfg, &["controlWrite", "gridSetpointW", "keepaliveMs"]) {
            Some(v) => to_number(Some(v)),
            None => cfg_num(cfg, &["schedule", "controlKeepaliveMs"], 0.0),
        };
        let held = st.last_write("gridSetpointW").and_then(|l| l.get("value")).filter(|v| !v.is_null()).map(|v| to_number(Some(v)));
        if let (true, Some(h)) = (ka > 0.0, held.filter(|h| h.is_finite())) {
            Box::pin(self.apply_control_target(st, "gridSetpointW", h, "dc_export_mode", origin)).await;
        }
        false
    }

    /// Gestrecktes PV-Laden (A-P09-39): einzuspeisende Leistung dieses Takts oder `None` = normal laden. Vorgaben von
    /// Hand und andere Regeln gehen vor.
    fn pv_stretch_export_w(&self, st: &mut KernState, cfg: &Value, plan: &Value, price_negative: bool) -> Option<f64> {
        let now = self.ctx.clock.now_ms();
        let hooks = self.hooks();
        let victron = self.victron();
        let limit = dvhub_control::feed_in_cap::export_limit_w(cfg);
        let limit = match self.ctx.ports.feed_in_limit.get().effective_limit_w() {
            Some(w) => limit.map(|l| l.min(w)),
            None => limit,
        };
        let result = if matches!(self.effective_target_value(st, cfg, "gridSetpointW", now).source.as_str(), "default" | "none") {
            dvhub_control::pv_stretch::live_export_w(
                cfg,
                &victron,
                plan,
                dvhub_control::pv_stretch::LiveInput {
                    now_ms: now as f64,
                    limit_w: limit,
                    price_negative: price_negative || self.price_now(now).is_some_and(|p| p < 0.0),
                    // §14a-Sperre und EEBUS-Erzeugungssperre (ctrl.eebusProductionBlock) lassen keine Einspeisung zu.
                    p14a_active: is_true(self.ctx.state.get(Slice::P14a).get("active")) || is_true(st.ctrl_get("eebusProductionBlock")),
                    soc_pct: hooks
                        .planning_soc_pct(&victron)
                        .as_ref()
                        .or_else(|| victron.get("soc"))
                        .filter(|v| !v.is_null())
                        .map(|v| to_number(Some(v))),
                },
            )
        } else {
            Err("other_setpoint")
        };
        let reason = match result {
            Ok(w) => {
                let since = now as f64 - dvhub_control::js::or_zero(to_number(st.ctrl_get("_pvStretchNormalAt")));
                if since.abs() >= dvhub_control::pv_stretch::BACK_OFF_MS {
                    if !st.ctrl_get("_pvStretchReason").is_some_and(|r| r == "active") {
                        self.info("pv_stretch_active", json!({"exportW": n(w), "limitW": limit.map(n), "plan": plan}));
                        st.set_ctrl("_pvStretchReason", json!("active"));
                    }
                    st.set_ctrl("_pvStretchDrives", json!(true));
                    return Some(w);
                }
                return None;
            }
            Err(reason) => reason,
        };
        st.set_ctrl("_pvStretchNormalAt", json!(now));
        if st.ctrl_get("_pvStretchReason").and_then(Value::as_str) != Some(reason) {
            self.info("pv_stretch_normal", json!({"reason": reason}));
            st.set_ctrl("_pvStretchReason", json!(reason));
        }
        None
    }

    // ------------------------------------------------------------------------------------------------------------
    // evaluateSchedule
    // ------------------------------------------------------------------------------------------------------------

    /// Ein Takt (Node `evaluateSchedule`).
    #[allow(clippy::too_many_lines)]
    pub async fn evaluate_schedule(&self) {
        let mut guard = self.st.lock().await;
        let st = &mut *guard;
        self.evaluate_locked(st).await;
        self.publish(st);
    }

    #[allow(clippy::too_many_lines)]
    async fn evaluate_locked(&self, st: &mut KernState) {
        self.apply_pending_defaults(st);
        // Node: EEBUS schreibt seine Felder laufend in `state.ctrl`; der Takt sieht den jüngsten Stand.
        self.merge_eebus_ctrl(&mut st.ctrl);
        let cfg = self.ctx.config.effective_resolved();
        let hooks = self.hooks();
        let now = self.ctx.clock.now_ms();
        let mono = self.ctx.clock.mono();
        let now_min = local_minutes_of_day(now);
        // Node `ctx.retryFailedRuleSave?.()` am Anfang von `evaluateSchedule`: gescheitertes Speichern der Regeln
        // mit dem jetzigen Stand nachholen (nur die Regeln, nie `config.json`).
        self.retry_failed_rule_save(st);
        self.persist_own_setpoint(st);

        // FoxESS, GoodWe (Rust-Zusatz): abgeschalteter Netz-Sollwert (Schalter aus) hat keinen „aktiven“ Wert mehr.
        let gs = cfg_get(&cfg, &["controlWrite", "gridSetpointW"]);
        if matches!(gs.and_then(|g| g.get("emulate")).and_then(Value::as_str), Some("foxess-h1" | "goodwe-et"))
            && !is_true(gs.and_then(|g| g.get("enabled")))
            && st.schedule.get("active").and_then(|a| a.get("gridSetpointW")).is_some_and(|v| !v.is_null())
        {
            st.active_set("gridSetpointW", Value::Null);
            st.last_write_remove("gridSetpointW");
        }

        // Plan-Regeln aufräumen, die der Konfig widersprechen
        self.purge_plan_rules(st, &cfg, now, mono);
        self.regenerate_market_automation(st, now);
        obj_root(&mut st.schedule).insert("lastEvalAt".into(), json!(now));

        let SocView { victron, soc_raw, soc_value, soc_stale } = self.stop_soc_rules(st, &cfg, &*hooks, now, now_min);

        let npp = cfg_get(&cfg, &["dvControl", "negativePriceProtection"]);
        let (price_now, price_negative) = self.negative_price_state(st, npp, now, mono);
        let mut dc = self.dc_export_guard_and_stretch(st, &cfg, &victron, price_negative, now_min, now, mono).await;
        let pv_now = || {
            let v = victron.get("pvTotalW").filter(|x| truthy(Some(x))).or_else(|| victron.get("pvPowerW").filter(|x| truthy(Some(x))));
            dvhub_control::js::max(0.0, v.map_or(0.0, |x| to_number(Some(x))))
        };
        self.dc_export_drive(st, &cfg, &*hooks, &victron, &soc_raw, &mut dc, price_now, &pv_now).await;

        // Mehr-GX-Übergabe (Node 3163 `await floorHandoff.maintain(applyControlTarget)`, `dvhub-grid`) vor den Sollwerten, mit
        // Kern-Zugang im selben Takt. Fehler protokolliert `dvhub-grid` selbst (`multi_gx_handoff_error`).
        let grid_takt = hooks.grid_takt();
        grid_takt.floor_handoff_maintain(&cfg, &mut TaktZugang { kern: self, st }).await;

        let mut ev = Ev {
            cfg: &cfg,
            now,
            now_min,
            hooks,
            victron: &victron,
            price_now,
            price_negative,
            npp,
            dc_active: dc.dc_active,
            dc_drives: dc.dc_drives,
            stretch: dc.stretch,
            soc_value,
            soc_stale,
            pv_now: &pv_now,
            hold_tick: None,
            hold_confirmed: None,
        };
        for target in ["gridSetpointW", "chargeCurrentA"] {
            let Some(mut tg) = self.eval_target_start(st, &ev, target).await else { continue };
            self.eval_closed_loop_export(&ev, &mut tg);
            self.eval_eos_grid_hold(st, &mut ev, &mut tg);
            if target == "gridSetpointW" {
                st.set_ctrl(
                    "p14aBatteryWantW",
                    json!({"w": n(dvhub_control::js::max(0.0, dvhub_control::js::or_zero(tg.value))), "at": now}),
                );
            }
            if self.eval_manual_override_floor(st, &ev, &tg).await {
                continue;
            }
            if self.eval_p14a_cap(st, &ev, &tg).await {
                continue;
            }
            if self.eval_negative_price_pin(st, &mut ev, &tg).await {
                continue;
            }
            if self.eval_sell_price_floor(st, &ev, &tg).await {
                continue;
            }
            self.eval_write_target(st, &mut ev, &tg).await;
        }
        st.set_ctrl("eosGridHold", ev.hold_confirmed.take().unwrap_or(Value::Null));
        // Node 3452–3460: Peak-Shaving-Entladetakt, danach die eingebaute Funktion (`dvhub-grid`, mit Kern-Zugang).
        grid_takt.after_setpoints(&cfg, &mut TaktZugang { kern: self, st }).await;
        self.eval_feed_excess_dc_pv(st, &ev).await;
        self.eval_expire_rules(st, &ev);
    }

    /// Plan-Regeln aufraeumen, die der Konfig widersprechen.
    fn purge_plan_rules(&self, st: &mut KernState, cfg: &Value, now: i64, mono: Instant) {
        let optimizer_enabled = is_true(cfg_get(cfg, &["optimizer", "enabled"]));
        let allow_charge = truthy(cfg_get(cfg, &["optimizer", "allowGridCharge"]));
        let allow_discharge = truthy(cfg_get(cfg, &["optimizer", "allowGridDischarge"]));
        {
            let rules = st.rules();
            let before = rules.len();
            let (mut charge_removed, mut expired) = (false, 0usize);
            let keep = eos_plan_keep_ms(cfg);
            let kept: Vec<Value> = rules
                .into_iter()
                .filter(|r| {
                    if r.get("source").and_then(Value::as_str) != Some("forecast_optimizer") {
                        return true;
                    }
                    if !optimizer_enabled {
                        return false;
                    }
                    let age = plan_rule_age_state(r, keep, now, mono);
                    if age == "expired" || age == "unknown" {
                        expired += 1;
                        return false;
                    }
                    if r.get("target").and_then(Value::as_str) == Some("gridSetpointW") {
                        let val = get_num(r.get("value"));
                        if !plan_rule_grid_charge_ok(r, cfg) {
                            charge_removed = true;
                            return false;
                        }
                        if val < 0.0 && !allow_discharge {
                            return false;
                        }
                    }
                    true
                })
                .collect();
            let removed = before - kept.len() - expired;
            st.set_rules(kept);
            if expired > 0 {
                self.info("optimizer_rules_expired", json!({"removed": expired, "keepHours": n(keep / 3_600_000.0)}));
                self.persist_rules(st, "config_persist", false);
            }
            if removed > 0 {
                let reason = if !optimizer_enabled {
                    "optimizer_disabled"
                } else if !allow_charge && !allow_discharge {
                    "grid_charge_and_discharge_blocked"
                } else if !allow_charge {
                    "grid_charge_blocked"
                } else if charge_removed {
                    "grid_charge_not_released"
                } else {
                    "grid_discharge_blocked"
                };
                self.info("optimizer_rules_purged", json!({"removed": removed, "reason": reason}));
                self.persist_rules(st, "config_persist", false);
            }
        }
    }

    /// SoC-Stopp (T-0075): Stopp-SoC-Regeln abschalten. Liefert die Victron-Sicht fuer den restlichen Takt.
    fn stop_soc_rules(&self, st: &mut KernState, cfg: &Value, hooks: &dyn ControlHooks, now: i64, now_min: u32) -> SocView {
        let victron = self.victron();
        let max_age = cfg_num(cfg, &["victron", "telemetryMaxAgeMs"], 90_000.0);
        let soc_stale = se::victron_field_stale(&victron, "soc", max_age, now as f64);
        let soc_raw = hooks.planning_soc_pct(&victron);
        let soc_value = match &soc_raw {
            Some(v) if to_number(Some(v)).is_finite() => Some(v.clone()),
            _ => victron.get("soc").cloned(),
        };
        let rules_v = st.schedule.get("rules").cloned();
        let ds = sr::auto_disable_stop_soc_schedule_rules(rules_v.as_ref(), now_min, now as f64, soc_value.as_ref(), soc_stale);
        if ds.changed {
            st.set_rules(ds.rules);
            for id in ds.disabled_rule_ids {
                self.info("schedule_stop_soc_reached", json!({"id": id, "target": "gridSetpointW", "soc": soc_value, "reason": if soc_stale { "soc_stale" } else { "below_stop_soc" }}));
            }
            self.persist_rules(st, "config_persist", false);
        }
        SocView { victron, soc_raw, soc_value, soc_stale }
    }

    /// Negativer Preis (Schutz oder Pruefung): liefert `(price_now, price_negative)`.
    fn negative_price_state(&self, st: &KernState, npp: Option<&Value>, now: i64, mono: Instant) -> (Option<f64>, bool) {
        let price_now = self.price_now(now);
        let test = st.ctrl_get("curtailmentTest").cloned();
        let negative_test = test.as_ref().is_some_and(|t| {
            is_true(t.get("active"))
                && t.get("mode").and_then(Value::as_str) == Some("negativePrice")
                && crate::curtailment_test::remaining_ms(t, st.curtailment_test_mono, now, mono) > 0.0
        });
        let price_negative = negative_test || (npp.is_some_and(|p| truthy(p.get("enabled"))) && price_now.is_some_and(|p| p < 0.0));
        (price_now, price_negative)
    }

    /// DC-Export-Modus („100 % Einspeisung“): Regel, SoC-Waechter und gestrecktes PV-Laden.
    async fn dc_export_guard_and_stretch(
        &self,
        st: &mut KernState,
        cfg: &Value,
        victron: &Value,
        price_negative: bool,
        now_min: u32,
        now: i64,
        mono: Instant,
    ) -> DcState {
        let rules = st.rules();
        let pro_closed = self.pro_gate_closed();
        // Regeln von Hand gehen vor der Automatik: Gilt gerade eine für den Netz-Sollwert, fährt der Plan-Slot „PV einspeisen“ nicht.
        // Gestrecktes Laden weicht ihr selbst aus und sagt es (`pv_stretch_export_w`).
        let is_plan = |r: &Value| r.get("source").and_then(Value::as_str) == Some("forecast_optimizer");
        let manual_setpoint = rules.iter().any(|r| {
            r.get("target").and_then(Value::as_str) == Some("gridSetpointW")
                && !is_plan(r)
                && !se::is_small_market_automation_rule(r)
                && se::rule_window_open(r, now_min, now as f64)
        });
        let dc_rule = rules
            .iter()
            .filter(|r| !(manual_setpoint && is_plan(r) && !r.get("pvStretch").is_some_and(Value::is_object)))
            .find(|r| dc_export_rule_active(r, now_min, now, mono, cfg, pro_closed))
            .cloned();
        let mut dc_active = dc_rule.as_ref().is_some_and(|r| get_num(r.get("value")) == 1.0);
        let mut dc_drives = false;
        let dc_target_soc = cfg_num(cfg, &["dcExportMode", "targetSocPct"], 90.0);
        let dc_deadline = cfg_num(cfg, &["dcExportMode", "chargeDeadlineHour"], 17.0);
        let dc_guard_h = cfg_num(cfg, &["dcExportMode", "chargeGuardHours"], 2.0);
        let current_soc = cfg_num(victron, &["soc"], 0.0);
        let current_hour = f64::from(now_min / 60);
        let guard_applies = !dc_rule.as_ref().is_some_and(|r| is_true(r.get("autoManaged")));
        if dc_active && guard_applies && current_soc < dc_target_soc && current_hour >= dc_deadline - dc_guard_h {
            dc_active = false;
            if !truthy(st.ctrl_get("_dcSocGuardLogged")) {
                self.info("dc_export_soc_guard", json!({"currentSoc": n(current_soc), "dcTargetSoc": n(dc_target_soc), "dcDeadlineHour": n(dc_deadline), "currentHour": n(current_hour)}));
                st.set_ctrl("_dcSocGuardLogged", json!(true));
            }
        } else {
            st.set_ctrl("_dcSocGuardLogged", json!(false));
        }
        // Gestrecktes PV-Laden: eigener Weg, nie mit den Reserven des DC-Export-Modus.
        let stretch = dc_rule.as_ref().and_then(|r| r.get("pvStretch")).filter(|p| p.is_object()).cloned();
        if let (true, Some(plan)) = (dc_active, &stretch) {
            match self.pv_stretch_export_w(st, cfg, plan, price_negative) {
                Some(w) => {
                    dc_drives = true;
                    let origin = plan_origin(dc_rule.as_ref());
                    self.drive_dc_export(st, cfg, -w, &origin).await;
                }
                None => dc_active = false,
            }
        }
        DcState { dc_rule, dc_active, dc_drives, stretch }
    }

    /// DC-Export-Modus: Sollwert aus PV-Ueberschuss, Reserven und Preis fahren.
    async fn dc_export_drive(
        &self,
        st: &mut KernState,
        cfg: &Value,
        hooks: &dyn ControlHooks,
        victron: &Value,
        soc_raw: &Option<Value>,
        dc: &mut DcState,
        price_now: Option<f64>,
        pv_now: PvNow<'_>,
    ) {
        let dc_rule = &dc.dc_rule;
        let dc_active = dc.dc_active;
        let mut dc_drives = dc.dc_drives;
        let stretch = &dc.stretch;
        if dc_active && stretch.is_none() {
            let rule = dc_rule.clone().unwrap_or(Value::Null);
            if price_now.is_some_and(|p| p < 0.0) {
                // Dieser Takt fährt keine Einspeisung: Handregel oder Netz-Standard müssen den letzten Export ablösen.
                dc.dc_active = false;
                if !truthy(st.ctrl_get("_dcExportPriceBlockLogged")) {
                    self.info("pv_export_price_blocked", json!({"currentPrice": price_now.map(n)}));
                    st.set_ctrl("_dcExportPriceBlockLogged", json!(true));
                }
            } else {
                st.set_ctrl("_dcExportPriceBlockLogged", json!(false));
                let pv = pv_now();
                let buffer = cfg_num(cfg, &["dcExportMode", "bufferW"], 100.0);
                let subtract = cfg_get(cfg, &["dcExportMode", "subtractHouseLoad"]) != Some(&Value::Bool(false));
                let live_load = if subtract {
                    dvhub_control::js::max(0.0, dvhub_control::js::or_zero(to_number(victron.get("selfConsumptionW"))))
                } else {
                    0.0
                };
                let plan_reserve = dvhub_control::js::max(0.0, dvhub_control::js::or_zero(to_number(rule.get("chargeReserveW"))));
                let mut charge_reserve = plan_reserve;
                let ls = cfg_get(cfg, &["optimizer", "liveSocChargeReserve"]);
                let target_soc = to_number(rule.get("targetSocPct"));
                let plan_cfg = hooks.planning_cfg(cfg);
                let live_soc = soc_raw.as_ref().map_or(f64::NAN, |v| to_number(Some(v)));
                let cap_wh = dvhub_control::js::or_zero(to_number(cfg_get(&plan_cfg, &["optimizer", "batteryCapacityWh"])));
                if ls.is_some_and(|l| is_true(l.get("enabled")))
                    && target_soc.is_finite()
                    && live_soc.is_finite()
                    && live_soc >= 0.0
                    && cap_wh > 0.0
                {
                    let slot_ms = dvhub_control::js::or_zero(to_number(rule.get("slotEndTs")))
                        - dvhub_control::js::or_zero(to_number(rule.get("slotTs")));
                    let slot_h = if slot_ms > 0.0 { dvhub_control::js::max(0.25 / 3.0, slot_ms / 3_600_000.0) } else { 0.25 };
                    let mut live_r = dvhub_types::js::math_round(((target_soc - live_soc) / 100.0) * cap_wh / slot_h);
                    if live_r < 0.0 {
                        live_r = 0.0;
                    }
                    let max_charge = dvhub_control::js::or_zero(to_number(cfg_get(&plan_cfg, &["optimizer", "maxChargeW"])));
                    if max_charge > 0.0 && live_r > max_charge {
                        live_r = max_charge;
                    }
                    charge_reserve = live_r;
                    let ld = to_number(ls.and_then(|l| l.get("logDeltaW")));
                    let log_delta = if ld > 0.0 { ld } else { 1000.0 };
                    let slot_key = rule
                        .get("slotTs")
                        .filter(|x| truthy(Some(x)))
                        .or_else(|| rule.get("id").filter(|x| truthy(Some(x))))
                        .map_or(String::new(), |x| dvhub_config::js::to_js_string(Some(x)));
                    if (live_r - plan_reserve).abs() >= log_delta
                        && st.ctrl_get("_liveSocReserveSlotLogged").and_then(Value::as_str) != Some(slot_key.as_str())
                    {
                        self.info("live_soc_charge_reserve", json!({"targetSocPct": n(target_soc), "liveSocPct": n(live_soc), "planChargeReserveW": n(plan_reserve), "liveReserveW": n(live_r), "slotH": n(dvhub_types::js::math_round(slot_h * 100.0) / 100.0), "capWh": n(cap_wh)}));
                        st.set_ctrl("_liveSocReserveSlotLogged", json!(slot_key));
                    }
                }
                let eff_pct = cfg_num(cfg, &["dcExportMode", "batteryEfficiencyPct"], 92.0);
                let loss = dvhub_control::js::min(1.0, dvhub_control::js::max(0.0, (100.0 - eff_pct) / 100.0));
                let surcharge = if subtract && charge_reserve == 0.0 { dvhub_types::js::math_round(live_load * loss) } else { 0.0 };
                let reserve = live_load + buffer + charge_reserve + surcharge;
                if pv > 50.0 {
                    dc_drives = true;
                    let export_w = dvhub_types::js::math_round(-dvhub_control::js::max(0.0, pv - reserve));
                    let origin = plan_origin(Some(&rule));
                    if self.drive_dc_export(st, cfg, export_w, &origin).await && !truthy(st.ctrl_get("_dcExportLogged")) {
                        self.info("dc_export_mode_active", json!({"pvW": n(pv), "exportW": n(export_w), "bufferW": n(buffer), "liveLoadW": n(live_load), "chargeReserveW": n(charge_reserve), "battEffSurchargeW": n(surcharge), "subtractLoad": subtract, "currentPrice": price_now.map(n)}));
                        st.set_ctrl("_dcExportLogged", json!(true));
                    }
                } else if truthy(st.ctrl_get("_dcExportLogged")) {
                    self.info("dc_export_mode_idle", json!({"pvW": n(pv)}));
                    st.set_ctrl("_dcExportLogged", json!(false));
                }
            }
        } else if truthy(st.ctrl_get("_dcExportLogged")) {
            self.info("dc_export_mode_off", json!({}));
            st.set_ctrl("_dcExportLogged", json!(false));
        }
        dc.dc_drives = dc_drives;
    }

    /// Ein Ziel: Wert laden, EOS-Schwelle melden, ungueltigen Plan beenden. `None` = naechstes Ziel.
    async fn eval_target_start(&self, st: &mut KernState, tk: &Ev<'_>, target: &'static str) -> Option<Tgt> {
        let Ev { cfg, now, dc_drives, .. } = *tk;
        let hooks = tk.hooks.clone();
        let eff = self.effective_target_value(st, cfg, target, now);
        // EOS-Schwelle vor dem Schreiben anmelden bzw. freigeben (Node `eosThreshold.tick(eff.value == null ?
        // null : eff.rule)`). Node schreibt `state.ctrl.eosThreshold` nur, wenn es eine Schwelle gibt oder eine
        // stehende freigegeben wird – ohne Dienst bleibt der Schlüssel weg.
        if target == "gridSetpointW" {
            let info = hooks.eos_threshold_tick(eff.value.and(eff.rule.as_ref()));
            if !info.is_null() || st.ctrl_get("eosThreshold").is_some_and(|v| !v.is_null()) {
                st.set_ctrl("eosThreshold", info);
            }
        }
        if target == "gridSetpointW" && eff.value.is_none() {
            st.set_ctrl("p14aBatteryWantW", Value::Null);
            let dc_holds = dc_drives
                && st.schedule.get("active").and_then(|a| a.get("gridSetpointW")).and_then(|a| a.get("source")).and_then(Value::as_str)
                    == Some("dc_export_mode");
            if !dc_holds {
                let tried = self.end_invalid_plan_setpoint(st, cfg).await;
                if !tried && !dc_drives && !is_true(st.ctrl_get("_pvStretchDrives")) {
                    self.end_setpoint_without_default(st, cfg).await;
                }
            }
            // Ohne Standardwert bliebe die letzte Einspeisung stehen und der Akku würde sie nachliefern.
            if !dc_drives && is_true(st.ctrl_get("_pvStretchDrives")) {
                let r = Box::pin(self.apply_control_target(st, "gridSetpointW", 0.0, "pv_stretch_release", &Origin::default())).await;
                if r.get("ok") != Some(&Value::Bool(false)) {
                    st.set_ctrl("_pvStretchDrives", json!(false));
                }
            }
        }
        let value = eff.value?;
        if target == "gridSetpointW" && !dc_drives && is_true(st.ctrl_get("_pvStretchDrives")) {
            st.set_ctrl("_pvStretchDrives", json!(false));
        }
        let origin = if target == "gridSetpointW" { plan_origin(eff.rule.as_ref()) } else { Origin::default() };
        let rule = eff.rule.clone().unwrap_or(Value::Null);
        let is_eos = rule.get("optimizer").and_then(Value::as_str) == Some("eos");
        Some(Tgt { target, eff, value, origin, rule, is_eos })
    }

    /// EOS-Einspeisung im geschlossenen Kreis (T-0121/T-0122).
    fn eval_closed_loop_export(&self, tk: &Ev<'_>, tg: &mut Tgt) {
        let Ev { cfg, soc_stale, .. } = *tk;
        let hooks = tk.hooks.clone();
        let victron = tk.victron;
        let pv_now = tk.pv_now;
        let soc_value = &tk.soc_value;
        let target = tg.target;
        let mut value = tg.value;
        let rule = &tg.rule;
        let is_eos = tg.is_eos;
        // EOS-Einspeisung im geschlossenen Kreis (T-0121/T-0122)
        if target == "gridSetpointW" && is_eos && truthy(rule.get("closedLoopExport")) && value < 0.0 {
            let planned = value.abs();
            // Platz schaffen (A-P09-40): unter dem geplanten Ladestand oder ohne frischen Wert kein Akku-Anteil.
            let below_plan = rule.get("minSocPct").filter(|v| !v.is_null()).is_some_and(|min| {
                let soc = soc_value.as_ref().filter(|v| !v.is_null()).map_or(f64::NAN, |v| to_number(Some(v)));
                soc_stale || !soc.is_finite() || soc < to_number(Some(min))
            });
            let b = if hooks.grid_share_locked() || below_plan {
                0.0
            } else {
                dvhub_control::js::max(0.0, dvhub_control::js::or_zero(to_number(rule.get("batteryShareW"))))
            };
            let pv = pv_now();
            let load = dvhub_control::js::max(0.0, dvhub_control::js::or_zero(to_number(victron.get("selfConsumptionW"))));
            let surplus = dvhub_control::js::max(0.0, pv - load);
            let plan_cfg = hooks.planning_cfg(cfg);
            let inv_cap = dvhub_control::js::max(1000.0, inverter_max_power_w(&plan_cfg));
            // PV und Akku zusammen höchstens bis zur Einspeisegrenze (A-P09-40).
            let inv_cap = dvhub_control::feed_in_cap::export_limit_w(cfg).map_or(inv_cap, |l| l.min(inv_cap));
            value = if b > 0.0 {
                -dvhub_types::js::math_round(dvhub_control::js::min(b + surplus, inv_cap))
            } else {
                -dvhub_types::js::math_round(dvhub_control::js::min(planned, surplus))
            };
        }
        tg.value = value;
    }

    /// EOS „Akku halten“.
    fn eval_eos_grid_hold(&self, st: &mut KernState, tk: &mut Ev<'_>, tg: &mut Tgt) {
        let Ev { cfg, now, .. } = *tk;
        let victron = tk.victron;
        let target = tg.target;
        let mut value = tg.value;
        let eff = &mut tg.eff;
        let rule = &tg.rule;
        let is_eos = tg.is_eos;
        // EOS „Akku halten“
        if target == "gridSetpointW" && is_eos && is_true(rule.get("closedLoopHold")) {
            let ev = truthy(rule.get("evPlanned"));
            let margin = if ev {
                dvhub_control::js::max(0.0, cfg_num(cfg, &["optimizer", "eosGridHoldEvMarginW"], 1000.0))
            } else {
                dvhub_control::js::max(0.0, cfg_num(cfg, &["optimizer", "eosGridHoldMarginW"], HOLD_MARGIN_W))
            };
            // Akku voll und Einspeisung zu: der PV Platz lassen. Unbekannter Ladestand oder Zustand zählt wie „voll“ und „zu“.
            let soc = tk.soc_value.as_ref().filter(|v| !v.is_null() && !tk.soc_stale).map_or(f64::NAN, |v| to_number(Some(v)));
            let room = (soc.is_nan() || soc >= HOLD_FULL_SOC_PCT) && st.ctrl_get("_lastDvFeedIn") != Some(&Value::Bool(true));
            let margin = if room { margin.max(HOLD_MARGIN_FULL_W) } else { margin };
            // An der Reserve (A-P09-43) höchstens der geplante Bezug (`value` der Regel); unvorhergesehener Verbrauch
            // darüber kommt aus dem Akku. Kleiner Abstand, sonst zehrt er selbst die Reserve auf.
            let at_reserve = is_true(rule.get("reserveHold"));
            let margin = if at_reserve { margin.min(RESERVE_HOLD_MARGIN_W) } else { margin };
            let mut nl = se::live_net_load_hold_w(cfg, victron, &self.ctx.state.get(Slice::Meter), margin, now as f64);
            if at_reserve {
                nl.hold_w = nl.hold_w.min(dvhub_control::js::max(0.0, dvhub_control::js::or_zero(value)));
            }
            value = nl.hold_w;
            eff.source = "eos_grid_hold".into();
            tk.hold_tick = Some(
                json!({"at": now, "known": nl.known, "valueW": n(nl.hold_w), "evPlanned": ev, "ruleId": rule.get("id").cloned().unwrap_or(Value::Null)}),
            );
            let key = format!("{}:{}", id_str(rule), nl.known);
            if st.ctrl_get("_eosHoldKey").and_then(Value::as_str) != Some(key.as_str()) {
                self.info("eos_grid_hold", json!({"known": nl.known, "loadW": nl.load_w.map(n), "pvW": nl.pv_w.map(n), "marginW": n(margin), "gridSetpointW": n(nl.hold_w), "evPlanned": ev}));
                st.set_ctrl("_eosHoldKey", json!(key));
            }
        }
        tg.value = value;
    }

    /// Dauer-Vorgabe von Hand: SoC-Boden (T-0002). `true` = naechstes Ziel.
    async fn eval_manual_override_floor(&self, st: &mut KernState, tk: &Ev<'_>, tg: &Tgt) -> bool {
        let Ev { cfg, .. } = *tk;
        let hooks = tk.hooks.clone();
        let victron = tk.victron;
        let target = tg.target;
        let value = tg.value;
        let eff = &tg.eff;
        // Dauer-Vorgabe von Hand: SoC-Boden (T-0002)
        if target == "gridSetpointW" && eff.source == "manual_override_persistent" && value < 0.0 {
            let floor = cfg_num(cfg, &["schedule", "manualOverrideMinSocPct"], 10.0);
            let s = hooks.floor_soc_pct(victron);
            let soc = s.as_ref().map_or(f64::NAN, |v| to_number(Some(v)));
            let known = s.as_ref().is_some_and(|v| !v.is_null()) && soc.is_finite();
            if !known || soc <= floor {
                Box::pin(self.apply_control_target(st, "gridSetpointW", 0.0, "manual_override_soc_floor", &Origin::default())).await;
                if !truthy(st.ctrl_get("_persistOverrideSocFloorLogged")) {
                    self.info(
                        "manual_override_soc_floor",
                        json!({"soc": if known { n(soc) } else { Value::Null }, "floorPct": n(floor), "suppressed": n(value)}),
                    );
                    st.set_ctrl("_persistOverrideSocFloorLogged", json!(true));
                }
                return true;
            }
            st.set_ctrl("_persistOverrideSocFloorLogged", json!(false));
        }
        false
    }

    /// §14a: Akku laedt hoechstens mit seinem Anteil am Budget. `true` = naechstes Ziel.
    async fn eval_p14a_cap(&self, st: &mut KernState, tk: &Ev<'_>, tg: &Tgt) -> bool {
        let Ev { cfg, .. } = *tk;
        let hooks = tk.hooks.clone();
        let target = tg.target;
        let value = tg.value;
        let origin = &tg.origin;
        // §14a: Akku lädt höchstens mit seinem Anteil am Budget
        let p14a = self.ctx.state.get(Slice::P14a);
        if target == "gridSetpointW" && is_true(p14a.get("active")) && value > 0.0 {
            let hold = dvhub_control::js::min(0.0, cfg_num(cfg, &["schedule", "defaultGridSetpointW"], 0.0));
            let cap = dvhub_control::js::max(hold, hooks.p14a_battery_grid_w().map_or(0.0, dvhub_control::js::or_zero));
            if value > cap {
                let r = Box::pin(self.apply_control_target(st, "gridSetpointW", cap, "paragraph14a_limit", origin)).await;
                self.default_after_rejection(st, tk, &r).await;
                if !truthy(st.ctrl_get("_p14aHoldLogged")) {
                    self.info(
                        "paragraph14a_grid_charge_capped",
                        json!({"limitW": p14a.get("limitW"), "source": p14a.get("source"), "suppressed": n(value), "capW": n(cap)}),
                    );
                    st.set_ctrl("_p14aHoldLogged", json!(true));
                }
                return true;
            }
        }
        st.set_ctrl("_p14aHoldLogged", json!(false));
        false
    }

    /// Negativer Preis: Sollwert auf den Puffer pinnen, Einspeisung sperren. `true` = naechstes Ziel.
    async fn eval_negative_price_pin(&self, st: &mut KernState, tk: &mut Ev<'_>, tg: &Tgt) -> bool {
        let Ev { cfg, price_now, price_negative, npp, .. } = *tk;
        let target = tg.target;
        let value = tg.value;
        if target == "gridSetpointW" && price_negative {
            let limit = negative_price_limit(cfg, npp);
            if !truthy(st.ctrl_get("negativePriceActive")) {
                self.info("negative_price_protection_on", json!({"price": price_now.map(n), "limit": n(limit)}));
                self.control_event(
                    "negative_price_protection_on",
                    "dv_control",
                    price_now,
                    "negative_price",
                    "runtime",
                    json!({"price": price_now.map(n), "limit": n(limit)}),
                );
            }
            st.set_ctrl("negativePriceActive", json!(true));
            if truthy(cfg_get(cfg, &["dvControl", "enabled"])) && !truthy(st.ctrl_get("forcedOff")) {
                Box::pin(self.apply_dv_victron_control(st, cfg, false, false, Some("negative_price_protection"))).await;
            }
            if value <= 0.0 {
                let r = Box::pin(self.apply_control_target(st, target, limit, "negative_price_protection", &Origin::default())).await;
                if tk.hold_tick.is_some() && r.get("ok") != Some(&Value::Bool(false)) {
                    tk.hold_confirmed.clone_from(&tk.hold_tick);
                }
                return true;
            }
        }
        false
    }

    /// Verkaufs-Preisboden (T-0118), nicht fuer EOS. `true` = naechstes Ziel.
    async fn eval_sell_price_floor(&self, st: &mut KernState, tk: &Ev<'_>, tg: &Tgt) -> bool {
        let Ev { cfg, price_now, .. } = *tk;
        let target = tg.target;
        let value = tg.value;
        let eff = &tg.eff;
        let rule = &tg.rule;
        let is_eos = tg.is_eos;
        if target == "gridSetpointW" && !is_eos {
            let floor = to_number(cfg_get(cfg, &["optimizer", "minSellPriceCtKwh"]));
            let forced = value <= FORCED_EXPORT_THRESHOLD_W;
            if floor.is_finite() && forced && price_now.is_some_and(|p| p < floor) {
                let hold = cfg_num(cfg, &["schedule", "defaultGridSetpointW"], -100.0);
                Box::pin(self.apply_control_target(st, "gridSetpointW", hold, "sell_price_floor", &Origin::default())).await;
                let key =
                    rule.get("id").filter(|x| !x.is_null()).map_or_else(|| eff.source.clone(), |x| dvhub_config::js::to_js_string(Some(x)));
                if st.ctrl_get("_sellFloorKey").and_then(Value::as_str) != Some(key.as_str()) {
                    self.info("sell_price_floor_hold", json!({"price": price_now.map(n), "floor": n(floor), "suppressed": n(value), "held": n(hold), "source": eff.source}));
                    st.set_ctrl("_sellFloorKey", json!(key));
                }
                return true;
            }
            if !st.ctrl_get("_sellFloorKey").is_none_or(Value::is_null) {
                st.set_ctrl("_sellFloorKey", Value::Null);
            }
        }
        false
    }

    /// Sollwert schreiben (ausser der DC-Export faehrt ihn). `true` = uebersprungen.
    async fn eval_write_target(&self, st: &mut KernState, tk: &mut Ev<'_>, tg: &Tgt) -> bool {
        let Ev { dc_active, .. } = *tk;
        let pv_now = tk.pv_now;
        let stretch = &tk.stretch;
        let target = tg.target;
        let value = tg.value;
        let eff = &tg.eff;
        let origin = &tg.origin;
        if target == "gridSetpointW" && dc_active && (stretch.is_some() || pv_now() > 50.0) {
            return true;
        }
        let r = Box::pin(self.apply_control_target(st, target, value, &eff.source, origin)).await;
        if target == "gridSetpointW" && eff.source != "default" {
            self.default_after_rejection(st, tk, &r).await;
        }
        if target == "gridSetpointW" && tk.hold_tick.is_some() && eff.source == "eos_grid_hold" && r.get("ok") != Some(&Value::Bool(false))
        {
            tk.hold_confirmed.clone_from(&tk.hold_tick);
        }
        false
    }

    /// Regel oder Handvorgabe ohne Freigabe (Netzladen, Akku ins Netz): Der abgelehnte Wert löst den vorigen nicht ab, also gilt der
    /// Netz-Standard, ohne ihn 0 W. Akku-Treiber und Sungrow geben nach einer Ablehnung selbst zurück.
    async fn default_after_rejection(&self, st: &mut KernState, tk: &Ev<'_>, result: &Value) {
        let cfg = tk.cfg;
        let denied = matches!(result.get("error").and_then(Value::as_str), Some("grid_charge_not_allowed" | "grid_discharge_not_allowed"));
        if !denied || sungrow_ems_conf(cfg) || registry_emulate(cfg_get(cfg, &["controlWrite", "gridSetpointW"])).is_some() {
            return;
        }
        // Bei negativem Preis gilt statt des Standards die Grenze des Negativpreis-Schutzes.
        if tk.price_negative {
            let limit = negative_price_limit(cfg, tk.npp);
            Box::pin(self.apply_control_target(st, "gridSetpointW", limit, "negative_price_protection", &Origin::default())).await;
            return;
        }
        let default =
            st.schedule.get("config").and_then(|c| c.get("defaultGridSetpointW")).filter(|v| !v.is_null()).map(|v| to_number(Some(v)));
        match default {
            Some(w) => {
                Box::pin(self.apply_control_target(st, "gridSetpointW", w, "default", &Origin::default())).await;
            }
            None => self.end_setpoint_without_default(st, cfg).await,
        }
    }

    /// feedExcessDcPv: Entscheidung und Schreiben (Not-Halt, Zwangs-Aus, Preis, Regel).
    async fn eval_feed_excess_dc_pv(&self, st: &mut KernState, tk: &Ev<'_>) {
        let Ev { cfg, now, price_negative, .. } = *tk;
        if truthy(cfg_get(cfg, &["dvControl", "enabled"])) {
            let mut dc_feed = false;
            let mut dc_source = String::new();
            let nh = if st.paused() { Some(self.not_halt_dv_decision(st, price_negative)) } else { None };
            if let Some(nh) = &nh {
                if nh.write {
                    Box::pin(self.apply_dv_victron_control(st, cfg, nh.feed_in.unwrap_or(false), false, Some(nh.source))).await;
                }
                self.note_pv_decision(st, nh);
                let v = if nh.write { nh.feed_in.unwrap_or(false) } else { st.ctrl_get("_lastDvFeedIn") != Some(&Value::Bool(false)) };
                st.active_set("feedExcessDcPv", json!({"value": u8::from(v), "source": nh.source, "at": now}));
            } else if truthy(st.ctrl_get("forcedOff")) {
                dc_source = "dv_forced_off".into();
            } else if is_true(st.ctrl_get("eebusProductionBlock")) {
                dc_source = "paragraph14a_production_block".into();
            } else if price_negative {
                dc_source = "negative_price_protection".into();
            } else {
                let eff = self.effective_target_value(st, cfg, "feedExcessDcPv", now);
                dc_feed = eff.value == Some(1.0);
                dc_source = eff.source;
            }
            if nh.is_none() {
                Box::pin(self.apply_dv_victron_control(st, cfg, dc_feed, false, Some(&dc_source))).await;
                st.active_set("feedExcessDcPv", json!({"value": u8::from(dc_feed), "source": dc_source, "at": now}));
            }
        } else if cfg.get("dvControl").is_some_and(|d| truthy(Some(d))) {
            let nh = if st.paused() { Some(self.not_halt_dv_decision(st, false)) } else { None };
            match &nh {
                None => Box::pin(self.apply_dv_victron_control(st, cfg, true, false, Some("control_disabled_release"))).await,
                Some(d) if d.write && d.feed_in == Some(true) => {
                    Box::pin(self.apply_dv_victron_control(st, cfg, true, false, Some(d.source))).await
                }
                Some(_) => {}
            }
            if let Some(d) = &nh {
                self.note_pv_decision(st, d);
            }
            let src = nh.map_or("control_disabled_release", |d| d.source);
            st.active_set("feedExcessDcPv", json!({"value": 1, "source": src, "at": now}));
        }
    }

    /// Ergebnis der PV-Freigabe im Not-Halt für `release`. Eine Pflicht-Sperre, die weiterläuft, ist keine offene Rücknahme.
    fn note_pv_decision(&self, st: &KernState, d: &se::NotHaltDvDecision) {
        if d.write && d.feed_in == Some(true) {
            self.note_pv_release(st);
        } else if d.write {
            self.releases().keep_standing(crate::halt_retry::PV_BLOCK);
        } else {
            self.note_pv_release(st);
        }
    }

    /// Abgelaufene Regeln abschalten, Negativpreis-Schutz beenden.
    fn eval_expire_rules(&self, st: &mut KernState, tk: &Ev<'_>) {
        let Ev { now, now_min, price_now, price_negative, .. } = *tk;
        // Abgelaufene Regeln abschalten
        let rules_v = st.schedule.get("rules").cloned();
        let ad = sr::auto_disable_expired_schedule_rules(rules_v.as_ref(), now_min, now as f64);
        if ad.changed {
            for (alt, neu) in st.rules().iter().zip(&ad.rules) {
                if alt.get("enabled") != neu.get("enabled") {
                    self.info("schedule_auto_disabled", json!({"id": alt.get("id"), "target": alt.get("target")}));
                }
            }
            st.set_rules(ad.rules);
            self.persist_rules(st, "config_persist", false);
        }
        if truthy(st.ctrl_get("negativePriceActive")) && !price_negative {
            st.set_ctrl("negativePriceActive", json!(false));
            self.info("negative_price_protection_off", json!({"price": price_now.map(n)}));
            self.control_event(
                "negative_price_protection_off",
                "dv_control",
                price_now,
                // Ohne Preis gibt es keinen Schutz (Christin 29.11.2026); der Grund sagt das auch (16.12.2026).
                if price_now.is_some() { "price_positive" } else { "price_unknown" },
                "runtime",
                json!({"price": price_now.map(n)}),
            );
        }
    }

    fn not_halt_dv_decision(&self, st: &mut KernState, price_negative: bool) -> se::NotHaltDvDecision {
        let c = dv_ctrl(&st.ctrl);
        let paused_at = to_number(st.ctrl_get("pausedAt"));
        let prev = st.ctrl_get("_notHaltDv").map(|v| se::NotHaltDvState {
            at: to_number(v.get("at")),
            release_tried: is_true(v.get("releaseTried")),
            mandatory_block: is_true(v.get("mandatoryBlock")),
            blocked_logged: is_true(v.get("blockedLogged")),
        });
        let mut nh = se::NotHaltDvState::current(prev.as_ref(), if paused_at.is_finite() { paused_at } else { 0.0 });
        let d = se::not_halt_dv_decision(&c, price_negative, &mut nh, &self.policy);
        st.set_ctrl(
            "_notHaltDv",
            json!({"at": n(nh.at), "releaseTried": nh.release_tried, "mandatoryBlock": nh.mandatory_block, "blockedLogged": nh.blocked_logged}),
        );
        d
    }
}

/// Merker `_notHaltDv` (Node `notHaltDvState`) als veränderbares Objekt, neu je Not-Halt (`pausedAt`).
pub(crate) fn not_halt_dv_state(ctrl: &mut Value) -> &mut Map<String, Value> {
    let at = to_number(ctrl.get("pausedAt"));
    let at = if at.is_finite() { at } else { 0.0 };
    let fresh = ctrl.get("_notHaltDv").is_none_or(|v| to_number(v.get("at")) != at);
    if fresh {
        obj_root(ctrl)
            .insert("_notHaltDv".into(), json!({"at": n(at), "releaseTried": false, "mandatoryBlock": false, "blockedLogged": false}));
    }
    obj(ctrl, "_notHaltDv")
}

/// Scheibe `schedule` (Node `buildScheduleSnapshot`: nur die benannten Felder, in dieser Reihenfolge).
pub fn schedule_slice(schedule: &Value) -> Value {
    let mut m = Map::new();
    for k in ["config", "rules", "active", "lastWrite", "manualOverride", "lastEvalAt", "smallMarketAutomation"] {
        if let Some(v) = schedule.get(k) {
            m.insert(k.into(), v.clone());
        }
    }
    Value::Object(m)
}

/// Vorgabe von Hand setzen (`Some`) oder entfernen (`None`).
pub fn set_override(st: &mut KernState, target: &str, v: Option<Value>) {
    let m = obj(&mut st.schedule, "manualOverride");
    match v {
        Some(v) => {
            m.insert(target.into(), v);
        }
        None => {
            m.remove(target);
        }
    }
}

/// Node `notHaltOneShotState(ctrl)`: je Not-Halt (erkannt an `pausedAt`) höchstens eine Rücknahme je Quelle.
fn not_halt_one_shot_state(ctrl: &mut Value) -> &mut Map<String, Value> {
    let at = dvhub_control::js::or_zero(to_number(ctrl.get("pausedAt")));
    if ctrl.get("_notHaltOneShot").is_none_or(|o| to_number(o.get("at")) != at) {
        obj_root(ctrl).insert("_notHaltOneShot".into(), json!({"at": n(at), "used": {}}));
    }
    obj(ctrl, "_notHaltOneShot")
}

fn one_shot_used(ctrl: &mut Value, source: &str) -> bool {
    is_true(not_halt_one_shot_state(ctrl).get("used").and_then(|u| u.get(source)))
}

/// `state.ctrl` → Eingang der DV-Bausteine.
pub(crate) fn dv_ctrl(ctrl: &Value) -> se::DvCtrl {
    se::DvCtrl {
        forced_off: truthy(ctrl.get("forcedOff")),
        eebus_production_block: is_true(ctrl.get("eebusProductionBlock")),
        negative_price_active: is_true(ctrl.get("negativePriceActive")),
        last_dv_feed_in: ctrl.get("_lastDvFeedIn").and_then(Value::as_bool),
        dv_partial_block: is_true(ctrl.get("_dvPartialBlock")),
        dv_seq_saved: ctrl.get("_dvSeqSaved").and_then(Value::as_object).map(|m| m.keys().cloned().collect()).unwrap_or_default(),
    }
}

fn gate_kind(k: se::ControlKind) -> Kind {
    match k {
        se::ControlKind::Neutralize => Kind::Neutralize,
        se::ControlKind::Write => Kind::Write,
        se::ControlKind::Keepalive => Kind::Keepalive,
        se::ControlKind::Restore => Kind::Restore,
    }
}

fn gate_action(a: se::ControlAction) -> Action {
    match a {
        se::ControlAction::HaltNeutralize => Action::HaltNeutralize,
        se::ControlAction::ProtectiveLimit => Action::ProtectiveLimit,
        se::ControlAction::AutoRestore => Action::AutoRestore,
        se::ControlAction::Keepalive => Action::Keepalive,
        se::ControlAction::Command => Action::Command,
    }
}

fn battery_target(t: &str) -> Option<BatteryTarget> {
    Some(match t {
        "gridSetpointW" => BatteryTarget::GridSetpointW,
        "chargeCurrentA" => BatteryTarget::ChargeCurrentA,
        "minSocPct" => BatteryTarget::MinSocPct,
        "maxDischargeW" => BatteryTarget::MaxDischargeW,
        _ => return None,
    })
}

/// Node `isRegisterAddress`: ganze Zahl ≥ 0 (auch als Text).
fn is_register_address(a: Option<&Value>) -> bool {
    match a {
        Some(Value::Number(x)) => x.as_f64().is_some_and(|f| f.is_finite() && f >= 0.0 && f.fract() == 0.0),
        Some(Value::String(s)) if !s.trim().is_empty() => {
            let f = dvhub_config::js::string_to_number(s);
            f.is_finite() && f >= 0.0 && f.fract() == 0.0
        }
        _ => false,
    }
}

pub(crate) fn transport_is_mqtt(cfg: &Value) -> bool {
    cfg_get(cfg, &["victron", "transport"]).and_then(Value::as_str) == Some("mqtt")
}

fn id_str(r: &Value) -> String {
    match r.get("id") {
        Some(x) if truthy(Some(x)) => dvhub_config::js::to_js_string(Some(x)),
        _ => "unnamed".into(),
    }
}

fn id_or(r: &Value, d: &str) -> Value {
    match r.get("id") {
        Some(x) if truthy(Some(x)) => x.clone(),
        _ => json!(d),
    }
}

/// Nicht-Sungrow-Aktuator der Registry (Node `registryEmulate`).
fn registry_emulate(conf: Option<&Value>) -> Option<String> {
    let e = conf?.get("emulate").filter(|e| !e.is_null())?;
    let s = dvhub_config::js::to_js_string(Some(e));
    (s != "sungrow-ems").then_some(s)
}

/// Node `sungrowEmsConf(cfg)`.
pub fn sungrow_ems_conf(cfg: &Value) -> bool {
    let c = cfg_get(cfg, &["controlWrite", "gridSetpointW"]);
    c.is_some_and(|c| is_true(c.get("enabled")) && c.get("emulate").and_then(Value::as_str) == Some("sungrow-ems"))
}

/// Sollwert des Negativpreis-Schutzes: der Wert aus dem Schutz, sonst der Netz-Standard, nie über 0.
fn negative_price_limit(cfg: &Value, npp: Option<&Value>) -> f64 {
    let bw = match npp.and_then(|p| p.get("gridSetpointW")).filter(|v| !v.is_null()) {
        Some(v) => to_number(Some(v)),
        None => cfg_num(cfg, &["schedule", "defaultGridSetpointW"], -40.0),
    };
    if bw.is_finite() { dvhub_control::js::min(0.0, dvhub_control::js::max(bw, CURTAILMENT_BUFFER_LIMIT_W)) } else { -40.0 }
}

/// Node `isGridChargeLicensed(cfg)` (`grid-storage.js`).
pub fn is_grid_charge_licensed(cfg: &Value) -> bool {
    if !is_true(cfg_get(cfg, &["optimizer", "allowGridCharge"])) {
        return false;
    }
    if is_true(cfg_get(cfg, &["optimizer", "gridStorageOnly"])) || is_true(cfg_get(cfg, &["optimizer", "gridChargeWithoutMispel"])) {
        return true;
    }
    matches!(cfg_get(cfg, &["optimizer", "mispel", "mode"]).and_then(Value::as_str), Some("pauschal" | "abgrenzung"))
}

/// Node `isEosGridChargeRule(rule)`.
pub fn is_eos_grid_charge_rule(rule: Option<&Value>) -> bool {
    let Some(r) = rule else { return false };
    r.get("source").and_then(Value::as_str) == Some("forecast_optimizer")
        && r.get("optimizer").and_then(Value::as_str) != Some("internal")
        && r.get("target").and_then(Value::as_str) == Some("gridSetpointW")
        && get_num(r.get("value")) > 0.0
        && !(r.get("optimizer").and_then(Value::as_str) == Some("eos") && is_true(r.get("closedLoopHold")))
}

/// Node `mayExecuteGridCharge(cfg, {eos})`.
pub fn may_execute_grid_charge(cfg: &Value, eos: bool) -> bool {
    if eos { is_grid_charge_licensed(cfg) } else { truthy(cfg_get(cfg, &["optimizer", "allowGridCharge"])) }
}

/// Node `planRuleGridChargeOk(rule, cfg)`.
pub fn plan_rule_grid_charge_ok(rule: &Value, cfg: &Value) -> bool {
    if rule.get("target").and_then(Value::as_str) != Some("gridSetpointW")
        || get_num(rule.get("value")).partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater)
        || se::is_eos_grid_hold_rule(rule)
    {
        return true;
    }
    may_execute_grid_charge(cfg, is_eos_grid_charge_rule(Some(rule))) || sungrow_ems_conf(cfg)
}

/// Node `eosPlanKeepMs(cfg)` (`plan-age.js`): Vorgabe 12 h.
pub fn eos_plan_keep_ms(cfg: &Value) -> f64 {
    let h = to_number(cfg_get(cfg, &["optimizer", "eosPlanKeepHours"]));
    (if h.is_finite() && h >= 0.0 { h } else { 12.0 }) * 3_600_000.0
}

/// Toleranz für Pläne „aus der Zukunft“ (Uhr sprang zurück).
pub const PLAN_FUTURE_TOLERANCE_MS: f64 = 5.0 * 60_000.0;

/// Node `planRuleAgeState(rule, keepMs, nowMs, monoMs)`: nur Regeln aus der Ablage (`_stored`) altern.
/// `_stored.mono` ist hier die Wanduhr-freie Marke in ms seit Prozessstart (siehe P02-3); ohne Marke zählt die Wanduhr.
pub fn plan_rule_age_state(rule: &Value, keep_ms: f64, now_ms: i64, _mono: Instant) -> &'static str {
    let Some(stored) = rule.get("_stored").filter(|s| truthy(Some(s))) else { return "ok" };
    let plan_at = match rule.get("planAt") {
        Some(Value::Number(x)) => x.as_f64().unwrap_or(f64::NAN),
        _ => f64::NAN,
    };
    if !plan_at.is_finite() {
        return "unknown";
    }
    if keep_ms.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return "expired";
    }
    let wall_age = now_ms as f64 - plan_at;
    let mono_age = to_number(stored.get("ageMs"));
    let mono_age = if mono_age.is_finite() { mono_age } else { 0.0 };
    if dvhub_control::js::max(wall_age, mono_age) > keep_ms {
        return "expired";
    }
    if wall_age < -PLAN_FUTURE_TOLERANCE_MS { "future" } else { "ok" }
}

/// Node `planOrigin(rule)`.
pub fn plan_origin(rule: Option<&Value>) -> Origin {
    Origin {
        eos_grid_charge: is_eos_grid_charge_rule(rule),
        stored_plan: rule
            .filter(|r| truthy(r.get("_stored")))
            .map(|r| json!({"planAt": r.get("planAt").cloned().unwrap_or(Value::Null), "_stored": r.get("_stored")})),
    }
}

/// Node `dcExportRuleActive(r, mod, now, cfg)`.
fn dc_export_rule_active(r: &Value, mod_: u32, now: i64, mono: Instant, cfg: &Value, pro_closed: bool) -> bool {
    if r.get("target").and_then(Value::as_str) != Some("dcExportMode")
        || r.get("enabled") == Some(&Value::Bool(false))
        || !se::rule_window_open(r, mod_, now as f64)
    {
        return false;
    }
    if r.get("source").and_then(Value::as_str) == Some("forecast_optimizer") {
        if !is_true(cfg_get(cfg, &["optimizer", "enabled"])) || pro_closed {
            return false;
        }
        if plan_rule_age_state(r, eos_plan_keep_ms(cfg), now, mono) != "ok" {
            return false;
        }
    }
    true
}

/// Wechselrichter-Nennleistung (Node `getPowerLimits(cfg).limits.inverterMaxPowerW`).
pub(crate) fn inverter_max_power_w(cfg: &Value) -> f64 {
    dvhub_control::power_limits::get_power_limits(Some(cfg)).inverter_max_power_w.value
}

/// Stufe eines Protokoll-Ereignisses aus dem Namen (Node `inferLogLevel`).
pub fn infer_severity(event: &str) -> Severity {
    let e = event.to_ascii_lowercase();
    let seg = |words: &[&str]| e.split('_').any(|s| words.contains(&s));
    if seg(&["error", "failed", "failure", "crash", "fatal"]) {
        Severity::Error
    } else if seg(&["warn", "warning", "stale", "rejected", "skipped", "rollback"]) {
        Severity::Warn
    } else {
        Severity::Info
    }
}

#[cfg(test)]
mod tests;

/// `address: conf.address` fällt in Node bei fehlender Adresse (MQTT) aus dem JSON (`undefined`).
fn without_undefined_address(mut v: Value, addr: Option<&Value>) -> Value {
    if addr.is_none()
        && let Some(o) = v.as_object_mut()
    {
        o.remove("address");
    }
    v
}

/// Teil von Node `deviceWriteGate` nach der C2-Prüfung (schedule-eval.js:390–398): Gerät erkannt und unterstützt?
/// Ohne Nebenwirkung (kein Protokoll); der Alarm zur unsicheren Konfiguration bleibt im Takt.
pub(crate) fn device_gate_reason(cfg: &Value, victron: &Value) -> Option<String> {
    if let Some(ws) = cfg.get("writeSafety").filter(|w| w.get("ok") == Some(&Value::Bool(false))) {
        return Some(format!("config_unsafe_{}", ws.get("reason").and_then(Value::as_str).unwrap_or("config_invalid")));
    }
    if !is_true(cfg_get(cfg, &["identify", "requiredForWrites"])) {
        return None;
    }
    let Some(d) = victron.get("device").filter(|d| d.is_object()) else { return Some("device_not_identified".into()) };
    // Erkannt gilt nur für die Verbindung, an der erkannt wurde (Node schedule-eval.js:396).
    let ep = crate::zero_feed_in::endpoint_key_of(cfg.get("victron"));
    if d.get("endpointKey").and_then(Value::as_str) != Some(ep.as_str())
        || !device_matches_identify(cfg, d)
        || d.get("identified") == Some(&Value::Bool(false))
    {
        return Some("device_not_identified".into());
    }
    if !is_true(d.get("supported")) {
        return Some("device_not_supported".into());
    }
    None
}

/// Node `registerIdentifyKey(cfg)` (register-identify.js:4): Schlüssel der Kennungsregister-Erkennung.
pub(crate) fn register_identify_key(cfg: &Value) -> String {
    let idc = cfg.get("identify").cloned().unwrap_or(Value::Null);
    let g = |k: &str| js_json(idc.get(k).cloned().unwrap_or(Value::Null));
    let parts = [
        js_json(cfg.get("manufacturer").cloned().unwrap_or(Value::Null)),
        g("fc"),
        g("address"),
        g("quantity"),
        g("accept"),
        g("asciiPrefix"),
        g("asciiContains"),
        g("range"),
        g("scale"),
    ];
    dvhub_core::http::json_text(&Value::Array(parts.to_vec()))
}

/// Ganze Zahlen wie `JSON.stringify` ohne `.0`.
fn js_json(v: Value) -> Value {
    match v {
        Value::Number(x) => x.as_f64().map_or(Value::Number(x), dvhub_config::js::num),
        Value::Array(a) => Value::Array(a.into_iter().map(js_json).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, js_json(v))).collect()),
        other => other,
    }
}

/// Node `deviceMatchesIdentify(cfg, device)`: Kennungsregister nur mit gleichem Schlüssel, sonst kein Register-Gerät.
pub(crate) fn device_matches_identify(cfg: &Value, d: &Value) -> bool {
    let dev_kind = d.get("kind").and_then(Value::as_str).unwrap_or("sungrow");
    if cfg_get(cfg, &["identify", "kind"]).and_then(Value::as_str) == Some("register") {
        return dev_kind == "register" && d.get("identifyKey").and_then(Value::as_str) == Some(register_identify_key(cfg).as_str());
    }
    dev_kind != "register"
}

#[cfg(test)]
mod port_hooks_tests {
    use super::*;

    struct Locked;
    impl dvhub_core::ports::GridHooks for Locked {
        fn grid_share_locked(&self) -> bool {
            true
        }
        fn battery_ceiling_w(&self) -> Option<f64> {
            Some(4200.0)
        }
    }

    /// Ein Paket setzt seinen Port in `ctx.ports`, der laufende Kern sieht ihn sofort.
    #[tokio::test]
    async fn port_nach_dem_start_gilt_sofort() {
        let dir = std::env::temp_dir().join(format!("dvhub-kern-porthooks-{}", std::process::id()));
        let clock: Arc<dyn dvhub_types::Clock> = Arc::new(dvhub_types::FakeClock::new(1_765_000_000_000));
        let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), clock, dvhub_core::paths::Paths::for_tests(&dir));
        let kern = Kern::new(ctx.clone());
        assert!(!kern.hooks().grid_share_locked());
        assert_eq!(kern.hooks().planning_soc_pct(&json!({"soc": 55})), Some(json!(55)));
        ctx.ports.grid_hooks.install(Arc::new(Locked));
        assert!(kern.hooks().grid_share_locked());
        assert_eq!(kern.hooks().battery_ceiling_w(), Some(4200.0));
        assert_eq!(kern.hooks().discharge_floor_w(), None);
    }
}

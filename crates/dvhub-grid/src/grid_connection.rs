//! Netzanschluss-Wächter als Dienst: Port von Node `createGridConnectionGuard` (services/grid-connection/index.js
//! @84694cce, Z. 1076–1833).
//!
//! Der Regelkreis selbst (`guardStep`), die Auflösung der Grenze (`gridConnectionFromState`) und die Akku-Hebel liegen
//! schon in `dvhub_control::grid_connection`; hier steht die Hülle um sie herum: steuerbare Geräte einsammeln, Akku-
//! Eingänge, Merker der Akku-Hilfe auf der Platte, Durchsetzen (Entladegrenze, Wallbox-Brücke, EEBUS, Sollwert-Decke),
//! Not-Halt, Akku-Hilfe für andere Quellen (§14a, Peak Shaving, EOS-Schwelle) und die Leitstand-Kachel.
//!
//! Alles, was Node über `ctx`/`deps` liest oder auslöst, geht über [`GcEnv`] – in derselben Reihenfolge wie Node (der
//! Spur-Abspieltest `tests/gc_service_trace.rs` prüft das Aufruf für Aufruf). Asynchrone Fortsetzungen (Ergebnis von
//! `applyControlTarget`, Wallbox-Brücke) kommen als eigene Aufrufe zurück ([`GcService::assist_done`] …).

use crate::p14a_paragraph14a::{BridgeCfg, bridge_cfg, direct_wallbox_configured};
use dvhub_config::js::{num, prop, to_js_string, to_number, truthy};
use dvhub_control::grid_connection::*;
use dvhub_control::import_limit::{MeterSample, finite_value, smallest_limit};
use dvhub_control::power_limits::get_power_limits;
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};

/// Schritt der Deckel (Node `STEP_W`).
pub const STEP_W: f64 = 100.0;
/// Rückfalltakt, wenn die Zählerabfrage hängt.
pub const FALLBACK_TICK_MS: f64 = 5000.0;
/// So lange gilt eine gemeldete Lade-Kappung als aktuell (Kachel).
pub const CLAMP_FRESH_MS: f64 = 30_000.0;
/// Höchstalter des zuletzt geschriebenen Netz-Sollwerts.
pub const SETPOINT_MAX_AGE_MS: f64 = 120_000.0;
/// Rücklesung der Entladegrenze gilt erst so lange nach dem eigenen Write.
pub const ASSIST_READBACK_GRACE_MS: f64 = 10_000.0;
/// Offenes Zurückschreiben höchstens so oft neu versuchen.
pub const ASSIST_RETRY_MS: f64 = 30_000.0;

const KIND_LABEL: [(&str, &str); 3] = [("wallbox", "Wallbox"), ("heater", "Heizstab"), ("eebus", "EEBUS-Gerät")];

fn kind_label(kind: &str) -> String {
    KIND_LABEL.iter().find(|(k, _)| *k == kind).map_or_else(|| "undefined".to_string(), |(_, l)| (*l).to_string())
}

/// Node `kwText`: `(w/1000).toLocaleString('de-DE', 1 Nachkommastelle) + ' kW'`.
pub fn kw_text(w: f64) -> String {
    format!("{} kW", de_one_decimal(w / 1000.0))
}

fn n(x: f64) -> Value {
    num(x)
}
fn on(x: Option<f64>) -> Value {
    x.map_or(Value::Null, n)
}
/// Node `finite(v)`.
fn finite(v: Option<&Value>) -> bool {
    finite_value(v).is_some()
}
/// `Number(v) || 0`
fn num0(v: Option<&Value>) -> f64 {
    dvhub_types::js::or_zero(to_number(v))
}
/// `Math.max` mit NaN wie JS.
fn jmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}
fn jmin(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}
fn down(w: f64) -> f64 {
    (w / STEP_W).floor() * STEP_W
}
fn path<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().try_fold(v, |acc, k| prop(Some(acc), k))
}
/// `String(x)` für Zahlen/Werte (Schlüssel, Texte).
fn js_str(v: &Value) -> String {
    to_js_string(Some(v))
}

// --- Umgebung ------------------------------------------------------------------------------------------------------------

/// Was es in `ctx` gibt (Node prüft vor jedem Aufruf mit `?.`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GcCap {
    /// `ctx.evccIntegration.getStatus`
    EvccStatus,
    /// `ctx.chargerStatus.fresh`
    ChargerFresh,
    /// `ctx.eosEvccBridge` (Objekt vorhanden)
    Bridge,
    /// `ctx.eosEvccBridge.getOverride`
    BridgeOverride,
    /// `ctx.eosEvccBridge.apply`
    BridgeApply,
    /// `ctx.licenseService.isProActive`
    LicensePro,
    /// `ctx.mypvRegulator` (Objekt vorhanden)
    Mypv,
    /// `ctx.mypvRegulator.getStatus`
    MypvStatus,
    /// `ctx.eebus.consumptionDevices`
    EebusDevices,
    /// `ctx.p14a.update`
    P14aUpdate,
    /// `ctx.eosConfigSync.sync`
    EosSync,
    /// `ctx.applyControlTarget`
    ApplyControlTarget,
    /// `ctx.telemetrySafeWrite` (Protokoll in die Datenbank)
    TelemetrySafeWrite,
    /// `ctx.gridConnectionAssistPath` (Merker der Akku-Hilfe)
    AssistPath,
}

/// Wozu ein `applyControlTarget` gehört (bestimmt die Fortsetzung).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cont {
    /// Entladegrenze der Akku-Hilfe → [`GcService::assist_done`]/[`GcService::assist_fail`], dann
    /// [`GcService::assist_end`].
    Assist,
    /// Netz-Sollwert neu durch den Steuerpfad → bei Fehler [`GcService::reassert_fail`].
    Reassert,
}

/// Alles, was der Dienst von außen liest oder auslöst (Node `ctx`, `deps`).
pub trait GcEnv {
    /// `deps.now()` (Wanduhr, im Test eingespielt).
    fn now(&mut self) -> f64;
    /// Monotone Uhr (`pickMonoNow`).
    fn mono(&mut self) -> f64;
    /// Echtes `Date.now()` (nur `assistRestore.at`).
    fn wall(&mut self) -> f64;
    fn cfg(&mut self) -> dvhub_core::SharedConfig;
    /// Node `ctx.state` (Laufzeitzustand in Node-Form).
    fn state(&mut self) -> Value;
    fn has(&self, cap: GcCap) -> bool;
    /// `monoStampAge(container, key, clock)` – Alter aus der monotonen Erzeuger-Marke (A24/A26), `None` ohne Marke.
    /// `at` benennt Behälter und Schlüssel (`meter.updatedAt`, `victron.fieldUpdatedAt.soc`, …).
    fn stamp_age(&mut self, at: &str) -> Option<f64>;
    /// `monoStampOf(container, key, clock)` – monotone Zeit der Marke.
    fn stamp_of(&mut self, at: &str) -> Option<f64>;
    /// `ctx.evccIntegration.getStatus()` (`Null` = undefined/null).
    fn evcc_status(&mut self) -> Value;
    /// `ctx.chargerStatus.fresh()`
    fn charger_fresh(&mut self) -> Value;
    /// `ctx.eosEvccBridge.getOverride()`
    fn bridge_override(&mut self) -> Value;
    /// `ctx.eosEvccBridge.apply()` – asynchron; Ergebnis über [`GcService::wallbox_done`]/[`GcService::wallbox_fail`].
    fn bridge_apply(&mut self);
    /// `ctx.licenseService.isProActive()`
    fn license_pro_active(&mut self) -> Value;
    /// `ctx.mypvRegulator.getStatus()`
    fn mypv_status(&mut self) -> Value;
    /// `ctx.eebus.consumptionDevices()`
    fn eebus_devices(&mut self) -> Value;
    /// `ctx.p14a.update()`; `Err` = wirft.
    fn p14a_update(&mut self) -> Result<(), String>;
    /// `ctx.eosConfigSync.sync()` (Ergebnis egal).
    fn eos_sync(&mut self);
    /// `ctx.applyControlTarget(target, value, source[, opts])` – asynchron, siehe [`Cont`].
    fn apply_control_target(&mut self, target: &str, value: Value, source: Value, opts: Option<Value>, cont: Cont);
    /// `ctx.telemetrySafeWrite(() => telemetryStore.writeControlEvent({...}))`.
    fn protocol(&mut self, event: Value);
    /// `ctx.pushLog(event, data, level)`.
    fn log(&mut self, event: &str, data: Value, level: Option<&str>);
    /// Merker lesen (`fs.readFileSync`); `None` = wirft (fehlt).
    fn assist_read(&mut self) -> Option<String>;
    /// Merker schreiben (`atomicWriteControlState`).
    fn assist_write(&mut self, data: &Value) -> Result<(), String>;
    /// Merker löschen (`fs.rmSync(p, {force: true})`).
    fn assist_rm(&mut self) -> Result<(), String>;
}

// --- Zustand -------------------------------------------------------------------------------------------------------------

/// Zusatz zu `st.assistRestore` (Node hängt die Felder an dasselbe Objekt): Herkunft vom Merker und der Zeitpunkt, ab
/// dem eine fremde Vorgabe das Zurückschreiben überholt. `ident` steht für die Objekt-Identität (`=== wanted`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct RestoreX {
    ident: u64,
    from_disk: bool,
    at: Option<f64>,
    at_mono: Option<f64>,
}

/// Anforderung einer Quelle (Node `requests`-Eintrag).
#[derive(Debug, Clone, PartialEq)]
struct Req {
    source: String,
    max_import_w: Option<f64>,
    cover_w: Option<f64>,
    at: f64,
    expires_at: f64,
    expires_mono: f64,
    last_target_w: Option<f64>,
}

/// Messung am Anschlusspunkt (Node `meterImport()`-Ergebnis, ohne `ageMs`).
#[derive(Debug, Clone, PartialEq)]
struct Meas {
    fresh: bool,
    reason: Option<&'static str>,
    import_w: Option<f64>,
    phases_w: Option<[f64; 3]>,
}

/// Akku-Eingänge eines Takts (Node `batteryInput()`).
#[derive(Debug, Clone, PartialEq, Default)]
struct BatIn {
    g: GuardBattery,
    battery_fresh: bool,
}

#[derive(Debug, Clone, Default)]
struct Last {
    meas: Option<Meas>,
    devices: Vec<GuardDevice>,
    battery: Option<BatIn>,
}

/// Laufende Akku-Hilfe-Schreibung (Node-Closure in `enforceAssist`).
#[derive(Debug, Clone, PartialEq)]
struct Pending {
    value: Value,
    restore: bool,
    wanted: Option<u64>,
}

/// Konfig und Zustand eines Einstiegs (Node liest `getCfg()`/`ctx.state` ohne Seiteneffekt).
struct Snap {
    cfg: dvhub_core::SharedConfig,
    state: Value,
}

/// Der Dienst (Node-Closure von `createGridConnectionGuard`).
#[derive(Debug, Default)]
pub struct GcService {
    pub st: GuardState,
    rx: RestoreX,
    ident: u64,
    last_tick_at: f64,
    last_tick_mono: Option<f64>,
    timer: bool,
    last_limit_key: Option<String>,
    last_synced_key: Option<String>,
    last_eos_sync_mono: Option<f64>,
    last_victron_error: bool,
    last_victron_ignored: Option<f64>,
    last: Last,
    held: Option<VictronHeld>,
    assist_writing: bool,
    assist_dirty: bool,
    assist_restore_tried_mono: Option<f64>,
    pending: Option<Pending>,
    paused_seen: bool,
    requests: Vec<Req>,
}

fn snap(env: &mut dyn GcEnv) -> Snap {
    let cfg = env.cfg();
    let cfg = if truthy(Some(&cfg)) { cfg } else { json!({}).into() };
    let state = env.state();
    Snap { cfg, state }
}

impl GcService {
    /// Node `createGridConnectionGuard(ctx, deps)`: Merker der Akku-Hilfe aus dem letzten Lauf einlesen.
    pub fn new(env: &mut dyn GcEnv) -> Self {
        let mut s = GcService::default();
        if env.has(GcCap::AssistPath) {
            let saved = env.assist_read().and_then(|t| serde_json::from_str::<Value>(&t).ok());
            if let Some(saved) = saved.filter(|v| truthy(Some(v))) {
                let base = finite_value(saved.get("baseW"));
                if let Some(base) = base.filter(|b| *b >= 0.0) {
                    s.st.assist_restore = Some(AssistRestore { value_w: Some(base) });
                    s.ident += 1;
                    s.rx = RestoreX { ident: s.ident, from_disk: true, at: None, at_mono: None };
                    let value = saved.get("valueW").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
                    env.log(
                        "grid_connection_assist_restored",
                        json!({"valueW": value, "baseW": n(base), "text": "Netzanschluss: Akku-Hilfe aus dem letzten Lauf — die Entladegrenze davor wird zurückgeschrieben."}),
                        Some("warn"),
                    );
                }
            }
        }
        s
    }

    fn paused(x: &Snap) -> bool {
        path(&x.state, &["ctrl", "discretionaryWritesPaused"]) == Some(&Value::Bool(true))
    }

    fn resolve(&mut self, env: &mut dyn GcEnv, x: &Snap) -> GridConnection {
        let t = env.now();
        grid_connection_from_state(Some(&x.cfg), &VictronView::from_json(Some(&x.state)), t, &mut self.held)
    }

    /// Node `stampAge(box, key, t = now())`.
    fn stamp_age(env: &mut dyn GcEnv, bx: Option<&Value>, key: &str, label: &str, t: Option<f64>) -> Option<f64> {
        let t = t.unwrap_or_else(|| env.now());
        let at = num0(prop(bx, key));
        if at > 0.0 { Some(env.stamp_age(label).unwrap_or(t - at)) } else { None }
    }

    fn evcc_stale(env: &mut dyn GcEnv, s: &Value) -> bool {
        if prop(Some(s), "lastPolledAt").is_none_or(Value::is_null) {
            return false;
        }
        Self::stamp_age(env, Some(s), "lastPolledAt", "evcc.lastPolledAt", None).unwrap_or(f64::INFINITY) > 90_000.0
    }

    fn evcc_status(env: &mut dyn GcEnv) -> Value {
        if env.has(GcCap::EvccStatus) { env.evcc_status() } else { Value::Null }
    }

    fn wallbox_power_w(env: &mut dyn GcEnv, bc: &BridgeCfg) -> Option<f64> {
        if bc.charger == "evcc" {
            let st = Self::evcc_status(env);
            if truthy(prop(Some(&st), "lastError")) || Self::evcc_stale(env, &st) {
                return None;
            }
            let lp = prop(Some(&st), "loadpoints").and_then(Value::as_array).and_then(|a| a.get((bc.loadpoint - 1.0) as usize));
            return finite_value(prop(lp, "chargePowerW"));
        }
        let st2 = if env.has(GcCap::ChargerFresh) { env.charger_fresh() } else { Value::Null };
        finite_value(prop(Some(&st2), "powerW"))
    }

    /// Steuerbare Lasten, die DVhub wirklich zurücknehmen kann (Node `devices(c)`).
    fn devices(&mut self, env: &mut dyn GcEnv, c: &Value) -> Vec<GuardDevice> {
        let mut list = Vec::new();
        let bc = bridge_cfg(c);
        let has_bridge = env.has(GcCap::Bridge);
        let ov = if has_bridge && env.has(GcCap::BridgeOverride) { env.bridge_override() } else { Value::Null };
        let override_charging = !ov.is_null() && prop(Some(&ov), "kind") != Some(&json!("stop"));
        let via_bridge = (bc.enabled || override_charging) && {
            let pro = if env.has(GcCap::LicensePro) { env.license_pro_active() } else { Value::Null };
            pro != Value::Bool(false)
        };
        let evcc_st = Self::evcc_status(env);
        let evcc_st = if truthy(Some(&evcc_st)) { evcc_st } else { Value::Null };
        let evcc_on = truthy(prop(Some(&evcc_st), "url"));
        let direct = bc.charger != "evcc" && direct_wallbox_configured(c);
        // Wie §14a (1.1.1): Was evcc als Heizung oder fest angeschlossen führt, ist kein Ladepunkt. Mit EOS-Steuerung oder laufendem
        // „Sofort laden“ hat der Nutzer ihn selbst als Auto gewählt.
        let no_car = |lp: &Value| ["heating", "integratedDevice"].iter().any(|k| prop(Some(lp), k) == Some(&Value::Bool(true)));
        let selected = prop(Some(&evcc_st), "loadpoints")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|l| to_number(prop(Some(l), "id")) == bc.loadpoint);
        let evcc_car = via_bridge || (evcc_on && !selected.is_some_and(no_car));
        if ((bc.charger == "evcc" && evcc_car) || direct) && has_bridge {
            let release_w = if via_bridge { bc.max_charge_w } else { bc.max_charge_w.max(math_round(32.0 * 230.0 * bc.phases)) };
            let current_w = Self::wallbox_power_w(env, &bc);
            list.push(GuardDevice {
                id: "wallbox".into(),
                kind: DeviceKind::parse("wallbox"),
                name: Some("Wallbox".into()),
                current_w,
                measured_w: None,
                max_w: release_w,
                min_w: (bc.min_current_a * bc.voltage_v * bc.phases).ceil(),
                three_phase: bc.phases == 3.0,
            });
        }
        if evcc_on && has_bridge {
            let fresh = !(truthy(prop(Some(&evcc_st), "lastError")) || Self::evcc_stale(env, &evcc_st));
            let lps = prop(Some(&evcc_st), "loadpoints").and_then(Value::as_array).cloned().unwrap_or_default();
            for lp in &lps {
                let lp_id = to_number(prop(Some(lp), "id"));
                // `!(lpId >= 1)`: auch NaN fällt heraus
                if lp_id.partial_cmp(&1.0).is_none_or(|o| o.is_lt()) || no_car(lp) || (bc.charger == "evcc" && lp_id == bc.loadpoint) {
                    continue;
                }
                let id = format!("wallbox:evcc:{}", js_str(&n(lp_id)));
                let power_w = if fresh { finite_value(prop(Some(lp), "chargePowerW")) } else { None };
                let charging = if fresh {
                    power_w.is_some_and(|p| p > 0.0)
                } else {
                    prop(Some(lp), "charging") == Some(&Value::Bool(true)) || to_number(prop(Some(lp), "chargePowerW")) > 0.0
                };
                if !charging && self.st.caps.get(&id).is_none() {
                    continue;
                }
                let pa = to_number(prop(Some(lp), "phasesActive"));
                let pc = to_number(prop(Some(lp), "phasesConfigured"));
                let ph = if [3.0, 1.0, 2.0].contains(&pa) {
                    pa
                } else if [1.0, 2.0, 3.0].contains(&pc) {
                    pc
                } else {
                    3.0
                };
                let title = prop(Some(lp), "title");
                let name = if truthy(title) { js_str(title.unwrap_or(&Value::Null)) } else { format!("Ladepunkt {}", js_str(&n(lp_id))) };
                let min_a = num0(prop(Some(lp), "minCurrentA"));
                list.push(GuardDevice {
                    id,
                    kind: DeviceKind::parse("wallbox"),
                    name: Some(name).filter(|s| !s.is_empty()),
                    current_w: power_w,
                    measured_w: None,
                    max_w: math_round(32.0 * 230.0 * ph),
                    min_w: math_round((if min_a == 0.0 { 6.0 } else { min_a }) * 230.0 * ph),
                    three_phase: ph == 3.0,
                });
            }
        }
        if env.has(GcCap::Mypv) {
            let heaters = schedulable_mypv_heaters(c);
            let status = if env.has(GcCap::MypvStatus) { env.mypv_status() } else { Value::Null };
            for h in &heaters {
                let hid = prop(Some(h), "id").map(js_str).unwrap_or_default();
                let s = prop(Some(&status), &hid);
                let meas = finite_value(prop(s, "powerW")).map(|p| jmax(0.0, p));
                let own = finite_value(prop(s, "setpointW")).map(|p| jmax(0.0, p));
                let cur = match own {
                    Some(o) => Some(meas.map_or(o, |m| jmin(m, o))),
                    None => meas,
                };
                let name = prop(Some(h), "name");
                let max = num0(path(h, &["plan", "maxPowerW"]));
                list.push(GuardDevice {
                    id: format!("heater:{hid}"),
                    kind: DeviceKind::parse("heater"),
                    name: Some(if truthy(name) { js_str(name.unwrap_or(&Value::Null)) } else { "Heizstab".into() }),
                    current_w: cur,
                    measured_w: meas,
                    max_w: max,
                    min_w: num0(path(h, &["plan", "minPowerW"])),
                    three_phase: false,
                });
            }
        }
        let wallbox_ski = if list.iter().any(|d| d.id == "wallbox") && path(c, &["wallbox", "type"]) == Some(&json!("eebus")) {
            let ski = path(c, &["wallbox", "eebus", "ski"]);
            Some(if truthy(ski) { js_str(ski.unwrap_or(&Value::Null)) } else { String::new() }.trim().to_lowercase())
        } else {
            None
        };
        let eebus = if env.has(GcCap::EebusDevices) { env.eebus_devices() } else { Value::Null };
        for d in eebus.as_array().cloned().unwrap_or_default() {
            if let Some(ws) = wallbox_ski.as_deref().filter(|s| !s.is_empty()) {
                let ski = prop(Some(&d), "ski");
                let raw = if truthy(ski) {
                    js_str(ski.unwrap_or(&Value::Null))
                } else {
                    prop(Some(&d), "id")
                        .and_then(Value::as_str)
                        .map(|s| s.strip_prefix("eebus:").unwrap_or(s).to_string())
                        .unwrap_or_default()
                };
                if raw.to_lowercase() == ws {
                    continue;
                }
            }
            let name = prop(Some(&d), "name");
            list.push(GuardDevice {
                id: prop(Some(&d), "id").map(js_str).unwrap_or_else(|| "undefined".into()),
                kind: DeviceKind::parse("eebus"),
                name: Some(if truthy(name) { js_str(name.unwrap_or(&Value::Null)) } else { "EEBUS-Gerät".into() }),
                current_w: finite_value(prop(Some(&d), "powerW")),
                measured_w: None,
                max_w: num0(prop(Some(&d), "maxW")),
                min_w: 0.0,
                three_phase: false,
            });
        }
        list
    }

    /// Node `meterImport(state(), c, { now, maxAgeMs: METER_MAX_AGE_MS, clock: mono })`.
    fn meter_import(env: &mut dyn GcEnv, x: &Snap, now_ms: f64) -> Meas {
        let m = prop(Some(&x.state), "meter").filter(|v| truthy(Some(v)));
        let sample = MeterSample::from_json(m);
        let polled = sample.updated_at_ms;
        let src = sample.source_at_ms;
        let at = if src > 0.0 { jmin(polled, src) } else { polled };
        let mono_polled = if polled > 0.0 { env.stamp_age("meter.updatedAt") } else { None };
        let mono_src = if src > 0.0 { env.stamp_age("meter.sourceAt") } else { None };
        let mono_age = match (mono_polled, src > 0.0, mono_src) {
            (Some(p), true, Some(s)) if at > 0.0 => Some(jmax(p, s)),
            (Some(p), false, _) if at > 0.0 => Some(p),
            _ => None,
        };
        let age_ms = if at > 0.0 { Some(math_round(mono_age.unwrap_or(now_ms - at))) } else { None };
        let sign = if prop(Some(&x.cfg), "gridPositiveMeans") == Some(&json!("grid_import")) { 1.0 } else { -1.0 };
        let reason = if !sample.ok {
            Some("meter_error")
        } else if age_ms.is_none_or(|a| a > METER_MAX_AGE_MS) {
            Some("meter_stale")
        } else if sample.grid_total_w.is_none() {
            Some("meter_no_value")
        } else {
            None
        };
        if reason.is_some() {
            return Meas { fresh: false, reason, import_w: None, phases_w: None };
        }
        let phases_w = match sample.grid_phases_w {
            [Some(a), Some(b), Some(c)] => Some([a * sign, b * sign, c * sign]),
            _ => None,
        };
        Meas { fresh: true, reason: None, import_w: sample.grid_total_w.map(|t| t * sign), phases_w }
    }

    fn max_age(c: &Value) -> f64 {
        match path(c, &["victron", "telemetryMaxAgeMs"]) {
            None | Some(Value::Null) => 90_000.0,
            v => to_number(v),
        }
    }

    /// Node `batteryInput(c, r)`.
    fn battery_input(&mut self, env: &mut dyn GcEnv, x: &Snap, r: &GridConnection) -> BatIn {
        let s = &x.state;
        let c = &x.cfg;
        let lw = path(s, &["schedule", "lastWrite", "gridSetpointW"]).filter(|v| truthy(Some(v)));
        let t = env.now();
        let act = path(s, &["schedule", "active", "gridSetpointW"]).filter(|v| truthy(Some(v)));
        let act_same = match (act, lw) {
            (Some(a), Some(l)) => {
                let (p, q) = (to_number(prop(Some(a), "value")), to_number(prop(Some(l), "value")));
                p == q
            }
            _ => false,
        };
        let mut ages = Vec::new();
        if let Some(l) = lw {
            ages.extend(Self::stamp_age(env, Some(l), "at", "schedule.lastWrite.gridSetpointW.at", Some(t)));
        }
        if act_same {
            ages.extend(Self::stamp_age(env, act, "at", "schedule.active.gridSetpointW.at", Some(t)));
        }
        let seen_age = ages.iter().copied().fold(f64::INFINITY, jmin);
        let setpoint_w = lw.and_then(|l| finite_value(prop(Some(l), "value"))).filter(|_| seen_age <= SETPOINT_MAX_AGE_MS);
        let v = prop(Some(s), "victron").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
        let fu = prop(Some(&v), "fieldUpdatedAt");
        let bat_age = Self::stamp_age(env, fu, "batteryPowerW", "victron.fieldUpdatedAt.batteryPowerW", Some(t));
        let max_age = Self::max_age(c);
        let bat_ok = bat_age.is_some_and(|a| a <= max_age);
        let charge_w = if bat_ok { jmax(0.0, num0(prop(Some(&v), "batteryChargeW"))) } else { 0.0 };
        let err_bat = truthy(path(&v, &["errors", "batteryPowerW"]));
        let fresh = bat_ok && !err_bat;
        let discharge_w = if fresh { jmax(0.0, num0(prop(Some(&v), "batteryDischargeW"))) } else { 0.0 };
        if !r.battery_native {
            return BatIn { g: GuardBattery { setpoint_w, charge_w, discharge_w, ..GuardBattery::default() }, battery_fresh: fresh };
        }
        let pl = get_power_limits(Some(c));
        let max_w = jmin(num0(Some(&n(pl.battery_max_discharge_dc_w.value))), num0(Some(&n(pl.inverter_max_power_w.value))));
        let soc_ok = fresh && self.soc_usable(env, x, t);
        let limit_w = self.known_discharge_limit(env, x, t);
        let req = path(s, &["ctrl", "_gridConnection", "dischargeRequest"]).filter(|v| truthy(Some(v)));
        let lwd = path(s, &["schedule", "lastWrite", "maxDischargeW"]).filter(|v| truthy(Some(v)));
        BatIn {
            g: GuardBattery {
                setpoint_w,
                charge_w,
                discharge_w,
                soc_ok,
                limit_w,
                max_w,
                request: req.map(|q| AssistRequest {
                    requested_w: to_number(prop(Some(q), "requestedW")),
                    seq: to_number(prop(Some(q), "seq")),
                    clamped: truthy(prop(Some(q), "clamped")),
                }),
                last_write_w: lwd.map(|l| to_number(prop(Some(l), "value"))),
            },
            battery_fresh: fresh,
        }
    }

    /// Node `socUsable(c, t)`.
    fn soc_usable(&mut self, env: &mut dyn GcEnv, x: &Snap, t: f64) -> bool {
        let v = prop(Some(&x.state), "victron").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
        let max_age = Self::max_age(&x.cfg);
        let fu = prop(Some(&v), "fieldUpdatedAt").cloned();
        let fresh = |env: &mut dyn GcEnv, f: &str| {
            let age = Self::stamp_age(env, fu.as_ref(), f, &format!("victron.fieldUpdatedAt.{f}"), Some(t));
            age.is_some_and(|a| a <= max_age) && !truthy(path(&v, &["errors", f]))
        };
        let soc_v = prop(Some(&v), "soc");
        let soc = to_number(soc_v);
        if soc_v.is_none_or(Value::is_null) || soc_v == Some(&json!("")) || !soc.is_finite() || !fresh(env, "soc") {
            return false;
        }
        if path(&v, &["freeze", "active"]) == Some(&Value::Bool(true))
            || path(&v, &["sourceMismatch", "active"]) == Some(&Value::Bool(true))
        {
            return false;
        }
        let mut floor = num0(Some(&n(get_power_limits(Some(&x.cfg)).hard_floor_soc_pct.value)));
        if fresh(env, "minSocPct") {
            let m = to_number(prop(Some(&v), "minSocPct"));
            if m.is_finite() {
                floor = jmax(floor, m);
            }
        }
        soc > floor
    }

    /// Node `knownDischargeLimit(c, t)`: Wert (−1 = unbegrenzt) oder `None`.
    fn known_discharge_limit(&mut self, env: &mut dyn GcEnv, x: &Snap, t: f64) -> Option<f64> {
        let s = &x.state;
        let v = prop(Some(s), "victron").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
        let max_age = Self::max_age(&x.cfg);
        let lw = path(s, &["schedule", "lastWrite", "maxDischargeW"]).filter(|v| truthy(Some(v)));
        let lw_val = lw.and_then(|l| finite_value(prop(Some(l), "value")));
        let fu = prop(Some(&v), "fieldUpdatedAt");
        let rb_at = num0(prop(fu, "maxDischargeW"));
        let rb_age = Self::stamp_age(env, fu, "maxDischargeW", "victron.fieldUpdatedAt.maxDischargeW", Some(t));
        let rb_val = finite_value(prop(Some(&v), "maxDischargeW"));
        let rb_ok = path(&x.cfg, &["points", "maxDischargeW", "enabled"]) == Some(&Value::Bool(true))
            && rb_age.is_some_and(|a| a <= max_age)
            && !truthy(path(&v, &["errors", "maxDischargeW"]))
            && rb_val.is_some();
        let rb_mono = env.stamp_of("victron.fieldUpdatedAt.maxDischargeW");
        let lw_mono = if lw_val.is_some() { env.stamp_of("schedule.lastWrite.maxDischargeW.at") } else { None };
        let rb_after_write = match (rb_mono, lw_mono) {
            (Some(r), Some(l)) => r > l + ASSIST_READBACK_GRACE_MS,
            _ => rb_at > num0(prop(lw, "at")) + ASSIST_READBACK_GRACE_MS,
        };
        if rb_ok && (lw_val.is_none() || rb_after_write) {
            return rb_val;
        }
        if lw_val.is_some() {
            return lw_val;
        }
        if rb_ok {
            return rb_val;
        }
        None
    }

    fn persist_assist(&mut self, env: &mut dyn GcEnv) {
        if !env.has(GcCap::AssistPath) {
            return;
        }
        let r = if let Some(a) = &self.st.assist {
            env.assist_write(&json!({"valueW": n(a.value_w), "baseW": n(a.base_w), "since": n(a.since)}))
        } else if self.st.assist_restore.is_none() {
            env.assist_rm()
        } else {
            Ok(())
        };
        if let Err(e) = r {
            env.log("grid_connection_error", json!({"phase": "assist_persist", "error": e}), Some("warn"));
        }
    }

    /// Node `stopRestore()`: Rückkehrwert beim Not-Halt (`None` = eine neuere Vorgabe steht schon).
    fn stop_restore(&self, x: &Snap) -> Option<AssistRestore> {
        let a = self.st.assist.as_ref()?;
        let req = path(&x.state, &["ctrl", "_gridConnection", "dischargeRequest"]).filter(|v| truthy(Some(v)));
        let lw = path(&x.state, &["schedule", "lastWrite", "maxDischargeW"]).filter(|v| truthy(Some(v)));
        let seq0 = if a.seq.is_nan() || a.seq == 0.0 { 0.0 } else { a.seq };
        if let Some(req) = req.filter(|q| to_number(prop(Some(q), "seq")) > seq0) {
            let requested = to_number(prop(Some(req), "requestedW"));
            if !truthy(prop(Some(req), "clamped")) && lw.is_some_and(|l| to_number(prop(Some(l), "value")) == requested) {
                return None;
            }
            return Some(AssistRestore { value_w: Some(requested) });
        }
        Some(AssistRestore { value_w: Some(a.base_w) })
    }

    fn set_restore(&mut self, r: Option<AssistRestore>) {
        self.st.assist_restore = r;
        if r.is_some() {
            self.ident += 1;
            self.rx = RestoreX { ident: self.ident, ..RestoreX::default() };
        } else {
            self.rx = RestoreX::default();
        }
    }

    /// Node `dropSupersededRestore()`; `true` = verworfen.
    fn drop_superseded_restore(&mut self, env: &mut dyn GcEnv, x: &Snap) -> bool {
        if self.st.assist_restore.is_none() || self.st.assist.is_some() {
            return false;
        }
        if self.rx.at.is_none() {
            self.rx.at = Some(env.wall());
        }
        if self.rx.at_mono.is_none() {
            self.rx.at_mono = Some(env.mono());
        }
        let lw = path(&x.state, &["schedule", "lastWrite", "maxDischargeW"]).filter(|v| truthy(Some(v)));
        let lw_mono = if lw.is_some() { env.stamp_of("schedule.lastWrite.maxDischargeW.at") } else { None };
        let newer = match lw_mono {
            Some(m) => m >= self.rx.at_mono.unwrap_or(f64::NAN),
            None => to_number(prop(lw, "at")) >= self.rx.at.unwrap_or(f64::NAN),
        };
        let Some(lw) = lw else { return false };
        let src = prop(Some(lw), "source");
        let src_s = if truthy(src) { js_str(src.unwrap_or(&Value::Null)) } else { String::new() };
        if src_s.starts_with("grid_connection") || !newer {
            return false;
        }
        let mut d = Map::new();
        d.insert("valueW".into(), on(self.st.assist_restore.and_then(|r| r.value_w)));
        if let Some(s) = src {
            d.insert("by".into(), s.clone());
        }
        d.insert("text".into(), json!("Netzanschluss: Zurückschreiben der Entladegrenze entfällt — eine neuere Vorgabe gilt."));
        env.log("grid_connection_assist_superseded", Value::Object(d), None);
        self.set_restore(None);
        self.persist_assist(env);
        true
    }

    /// Node `enforceAssist({ force })`.
    fn enforce_assist(&mut self, env: &mut dyn GcEnv, x: &Snap, force: bool) {
        if !env.has(GcCap::ApplyControlTarget) {
            return;
        }
        if self.assist_writing {
            if force {
                self.assist_dirty = true;
            }
            return;
        }
        let (value, source) = if let Some(a) = &self.st.assist {
            (n(a.value_w), ASSIST_SOURCE)
        } else if self.st.assist_restore.is_some() {
            if self.drop_superseded_restore(env, x) {
                return;
            }
            if !force
                && let Some(tried) = self.assist_restore_tried_mono
                && env.mono() - tried < ASSIST_RETRY_MS
            {
                return;
            }
            self.assist_restore_tried_mono = Some(env.mono());
            (on(self.st.assist_restore.and_then(|r| r.value_w)), ASSIST_RESTORE_SOURCE)
        } else {
            return;
        };
        let restore = source == ASSIST_RESTORE_SOURCE;
        let wanted = self.st.assist_restore.map(|_| self.rx.ident);
        self.assist_writing = true;
        self.pending = Some(Pending { value: value.clone(), restore, wanted });
        env.apply_control_target("maxDischargeW", value, json!(source), None, Cont::Assist);
    }

    /// Fortsetzung von `enforceAssist`: `applyControlTarget` hat mit `res` geantwortet.
    pub fn assist_done(&mut self, env: &mut dyn GcEnv, res: &Value) {
        let x = snap(env);
        let Some(p) = self.pending.clone() else { return };
        let value = to_number(Some(&p.value));
        let lw = path(&x.state, &["schedule", "lastWrite", "maxDischargeW"]).filter(|v| truthy(Some(v)));
        let lw_val = lw.map(|l| to_number(prop(Some(l), "value")));
        let ok = truthy(prop(Some(res), "ok"));
        if p.restore {
            let landed = ok
                && ((prop(Some(res), "skipped") == Some(&Value::Bool(true)) && prop(Some(res), "reason") == Some(&json!("already_set")))
                    || lw_val.is_some_and(|l| l == value));
            let same = self.st.assist_restore.is_some() && p.wanted == Some(self.rx.ident);
            if landed && same {
                self.set_restore(None);
                let txt = if value == -1.0 { "unbegrenzt".to_string() } else { kw_text(value) };
                env.log(
                    "grid_connection_assist_end",
                    json!({"valueW": p.value, "text": format!("Netzanschluss: Akku-Hilfe beendet — Entladegrenze zurück auf {txt}")}),
                    None,
                );
                self.protocol(env, "grid_connection_assist_end", json!({"valueW": p.value}), p.value.clone());
            } else if !ok {
                let err = prop(Some(res), "error").filter(|e| truthy(Some(e))).cloned().unwrap_or(json!("unknown"));
                env.log("grid_connection_assist_failed", json!({"phase": "restore", "valueW": p.value, "error": err}), Some("warn"));
            } else {
                env.log(
                    "grid_connection_assist_restore_deferred",
                    json!({"valueW": p.value, "written": on(lw_val), "text": "Netzanschluss: Akku-Hilfe-Ende verschoben — Entladegrenze steht wegen SoC-Boden noch nicht zurück, wird nachgezogen."}),
                    None,
                );
            }
        } else if !ok || (lw_val.is_some_and(|l| l != value) && !truthy(prop(Some(res), "skipped"))) {
            let err = prop(Some(res), "error").filter(|e| truthy(Some(e))).cloned().unwrap_or(Value::Null);
            env.log(
                "grid_connection_assist_failed",
                json!({"phase": "raise", "valueW": p.value, "written": on(lw_val), "error": err}),
                Some("warn"),
            );
        }
        self.persist_assist(env);
    }

    /// Fortsetzung von `enforceAssist`: `applyControlTarget` hat geworfen.
    pub fn assist_fail(&mut self, env: &mut dyn GcEnv, error: &str) {
        env.log("grid_connection_error", json!({"phase": "assist", "error": error}), Some("warn"));
    }

    /// Fortsetzung von `enforceAssist` (`finally`): Schreibung vorbei, ein zwischendurch geänderter Stand geht nach.
    pub fn assist_end(&mut self, env: &mut dyn GcEnv) {
        self.assist_writing = false;
        self.pending = None;
        if self.assist_dirty {
            self.assist_dirty = false;
            let x = snap(env);
            self.enforce_assist(env, &x, true);
        }
    }

    fn protocol(&mut self, env: &mut dyn GcEnv, event_type: &str, meta: Value, value_num: Value) {
        if env.has(GcCap::TelemetrySafeWrite) {
            env.protocol(json!({
                "eventType": event_type, "target": "grid_connection", "valueNum": value_num, "reason": event_type,
                "source": "runtime", "meta": meta,
            }));
        }
    }

    fn report(&mut self, env: &mut dyn GcEnv, r: &GridConnection, events: &[GuardEvent]) {
        for e in events {
            let ej = event_json(e);
            let with = |extra: Value| {
                let mut m = ej.as_object().cloned().unwrap_or_default();
                if let Value::Object(x) = extra {
                    m.extend(x);
                }
                Value::Object(m)
            };
            match e {
                GuardEvent::Cut { kind, cap_w, .. } => {
                    let label = KIND_LABEL.iter().find(|(k, _)| *k == kind.as_str()).map_or(kind.as_str().to_string(), |(_, l)| (*l).to_string());
                    let text = if *cap_w == 0.0 { format!("{label} pausiert") } else { format!("begrenzt {label} auf {}", kw_text(*cap_w)) };
                    env.log(
                        "grid_connection_limit",
                        with(json!({"limitW": on(r.limit_w), "targetW": on(r.target_w), "text": format!("Netzanschluss: {text}")})),
                        Some("warn"),
                    );
                    self.protocol(env, "grid_connection_limit", with(json!({"limitW": on(r.limit_w)})), n(*cap_w));
                }
                GuardEvent::Raise { cap_w, .. } => {
                    env.log("grid_connection_release", with(json!({"limitW": on(r.limit_w)})), None);
                    self.protocol(env, "grid_connection_release", with(json!({"limitW": on(r.limit_w)})), n(*cap_w));
                }
                GuardEvent::Release { .. } => {
                    env.log("grid_connection_release", with(json!({"limitW": on(r.limit_w)})), None);
                    self.protocol(env, "grid_connection_release", with(json!({"limitW": on(r.limit_w)})), Value::Null);
                }
                GuardEvent::FailsafeOn { reason } => {
                    let caps = idmap_json(&self.st.caps);
                    env.log(
                        "grid_connection_failsafe",
                        json!({"reason": reason, "limitW": on(r.limit_w), "ceilingW": on(self.st.ceiling_w), "caps": caps}),
                        Some("warn"),
                    );
                    self.protocol(env, "grid_connection_failsafe", json!({"reason": reason, "ceilingW": on(self.st.ceiling_w), "caps": caps}), Value::Null);
                }
                GuardEvent::FailsafeOff => {
                    env.log("grid_connection_failsafe_end", json!({"limitW": on(r.limit_w)}), None);
                    self.protocol(env, "grid_connection_failsafe_end", json!({}), Value::Null);
                }
                GuardEvent::Exhausted { rest_w, .. } => {
                    env.log(
                        "grid_connection_exhausted",
                        with(json!({"limitW": on(r.limit_w), "text": "Netzanschluss: keine steuerbare Last mehr übrig — der Rest kommt von Verbrauchern, die DVhub nicht schalten kann."})),
                        Some("warn"),
                    );
                    self.protocol(env, "grid_connection_exhausted", ej.clone(), n(*rest_w));
                }
                GuardEvent::PhasesMissing => env.log(
                    "grid_connection_phases_missing",
                    json!({"text": "Phasengrenze eingetragen, aber der Zähler liefert keine Phasenwerte — DVhub regelt nur auf die Gesamtgrenze."}),
                    Some("warn"),
                ),
                GuardEvent::Off { reason } => env.log("grid_connection_off", json!({"reason": reason.as_str()}), None),
                GuardEvent::Assist { value_w, base_w, .. } => {
                    let before = if *base_w == -1.0 { "unbegrenzt".to_string() } else { kw_text(*base_w) };
                    let text = format!("Netzanschluss: Akku zuerst — Entladegrenze auf {} angehoben (vorher {before})", kw_text(*value_w));
                    env.log("grid_connection_assist", with(json!({"limitW": on(r.limit_w), "targetW": on(r.target_w), "text": text})), None);
                    self.protocol(env, "grid_connection_assist", with(json!({"limitW": on(r.limit_w)})), n(*value_w));
                }
                GuardEvent::AssistLower { value_w, .. } => {
                    let text = format!("Netzanschluss: Akku-Hilfe gesenkt auf {}", kw_text(*value_w));
                    env.log("grid_connection_assist", with(json!({"limitW": on(r.limit_w), "targetW": on(r.target_w), "text": text})), None);
                    self.protocol(env, "grid_connection_assist", with(json!({"limitW": on(r.limit_w)})), n(*value_w));
                }
                GuardEvent::AssistEnd { restore_w: None, .. } => env.log(
                    "grid_connection_assist_superseded",
                    with(json!({"text": "Netzanschluss: Akku-Hilfe beendet — eine neuere Vorgabe für die Entladegrenze gilt."})),
                    None,
                ),
                _ => {}
            }
        }
    }

    /// Node `reassertSetpoint()`.
    fn reassert_setpoint(&mut self, env: &mut dyn GcEnv, x: &Snap) {
        let lw = path(&x.state, &["schedule", "lastWrite", "gridSetpointW"]).filter(|v| truthy(Some(v))).cloned();
        let req = path(&x.state, &["ctrl", "_gridConnection", "request"]).filter(|v| truthy(Some(v))).cloned();
        let ceiling = self.ceiling_now(env, x);
        let Some(lw) = lw else { return };
        let Some(ceiling) = ceiling else { return };
        // `!(Number(lw.value) > ceiling)`: auch NaN bricht ab
        if to_number(prop(Some(&lw), "value")).partial_cmp(&ceiling).is_none_or(|o| o.is_le()) {
            return;
        }
        if req.as_ref().is_some_and(|q| prop(Some(q), "source") != prop(Some(&lw), "source")) {
            return;
        }
        if Self::stamp_age(env, Some(&lw), "at", "schedule.lastWrite.gridSetpointW.at", None).unwrap_or(f64::INFINITY) > SETPOINT_MAX_AGE_MS
        {
            return;
        }
        let (requested, source, egc, plan) = match &req {
            Some(q) => (
                prop(Some(q), "requestedW").cloned(),
                prop(Some(q), "source").cloned(),
                prop(Some(q), "eosGridCharge"),
                prop(Some(q), "storedPlan"),
            ),
            None => (
                Some(n(to_number(prop(Some(&lw), "value")))),
                prop(Some(&lw), "source").cloned(),
                prop(Some(&lw), "eosGridCharge"),
                prop(Some(&lw), "storedPlan"),
            ),
        };
        let opts = json!({
            "eosGridCharge": egc == Some(&Value::Bool(true)),
            "storedPlan": if truthy(plan) { plan.cloned().unwrap_or(Value::Null) } else { Value::Null },
        });
        if env.has(GcCap::ApplyControlTarget) {
            env.apply_control_target(
                "gridSetpointW",
                requested.unwrap_or(Value::Null),
                source.unwrap_or(Value::Null),
                Some(opts),
                Cont::Reassert,
            );
        }
    }

    /// Fortsetzung von `reassertSetpoint`: der Steuerpfad hat geworfen.
    pub fn reassert_fail(&mut self, env: &mut dyn GcEnv, error: &str) {
        env.log("grid_connection_error", json!({"phase": "reassert_setpoint", "error": error}), Some("warn"));
    }

    fn enforce(&mut self, env: &mut dyn GcEnv, x: &Snap, o: &GuardOutcome) {
        if o.has("wallbox") {
            if env.has(GcCap::Bridge) && env.has(GcCap::BridgeApply) {
                env.bridge_apply();
            } else {
                // Node: `Promise.resolve(undefined).then(...)` – die Fortsetzung läuft mit `undefined` und tut nichts.
            }
        }
        if o.has("eebus")
            && env.has(GcCap::P14aUpdate)
            && let Err(e) = env.p14a_update()
        {
            env.log("grid_connection_error", json!({"phase": "eebus", "error": e}), Some("warn"));
        }
        if o.ceiling_tightened {
            self.reassert_setpoint(env, x);
        }
        if o.has("battery_assist") {
            self.persist_assist(env);
            self.enforce_assist(env, x, true);
        }
    }

    /// Fortsetzung der Wallbox-Brücke (`apply()` erledigt mit `r`).
    pub fn wallbox_done(&mut self, env: &mut dyn GcEnv, r: &Value) {
        if !truthy(Some(r)) || prop(Some(r), "ok") != Some(&Value::Bool(false)) {
            return;
        }
        let cap = self.st.caps.get("wallbox");
        if truthy(prop(Some(r), "error")) || cap.is_some() {
            let err = [prop(Some(r), "error"), prop(Some(r), "skipped")]
                .into_iter()
                .find(|v| truthy(*v))
                .flatten()
                .cloned()
                .unwrap_or(json!("unknown"));
            env.log("grid_connection_wallbox_failed", json!({"capW": on(cap), "error": err}), Some("warn"));
        }
    }

    /// Fortsetzung der Wallbox-Brücke: `apply()` hat geworfen.
    pub fn wallbox_fail(&mut self, env: &mut dyn GcEnv, error: &str) {
        env.log("grid_connection_error", json!({"phase": "wallbox", "error": error}), Some("warn"));
    }

    /// Je Zählerabfrage (Node `pollTick`/`tick`). Ergebnis in Node-Form (`null` im Not-Halt).
    pub fn tick(&mut self, env: &mut dyn GcEnv) -> Value {
        let x = snap(env);
        self.last_tick_at = env.now();
        self.last_tick_mono = Some(env.mono());
        if Self::paused(&x) {
            if !self.paused_seen {
                self.paused_seen = true;
                let (restore, keep_rx) =
                    if self.st.assist.is_some() { (self.stop_restore(&x), None) } else { (self.st.assist_restore, Some(self.rx)) };
                self.st = GuardState::new();
                env.log(
                    "grid_connection_paused",
                    json!({"text": "Not-Halt aktiv — der Netzanschluss-Wächter greift nicht ein."}),
                    Some("warn"),
                );
                if let Some(r) = restore {
                    match keep_rx {
                        Some(rx) => {
                            self.st.assist_restore = Some(r);
                            self.rx = rx;
                        }
                        None => self.set_restore(Some(r)),
                    }
                    self.enforce_assist(env, &x, true);
                } else {
                    self.rx = RestoreX::default();
                    self.persist_assist(env);
                }
            }
            return Value::Null;
        }
        self.paused_seen = false;
        let c = x.cfg.clone();
        let r = self.resolve(env, &x);
        let key = format!(
            "{}|{}|{}|{}|{}",
            r.limit_source.map_or("null", LimitSource::as_str),
            fmt_opt(r.dvhub_limit_w),
            fmt_opt(r.victron_phase_limit_a),
            fmt_opt(r.phase_limit_a),
            r.margin_w == 0.0
        );
        if self.last_limit_key.as_deref() != Some(key.as_str()) {
            if self.last_limit_key.is_some() {
                env.log(
                    "grid_connection_limit_changed",
                    json!({"limitW": on(r.limit_w), "phaseLimitA": on(r.phase_limit_a), "source": r.limit_source.map(LimitSource::as_str), "text": r.limit_text}),
                    None,
                );
            }
            if self.last_synced_key.is_none() {
                self.last_synced_key = Some(key.clone());
            }
            self.last_limit_key = Some(key.clone());
        }
        if self.last_synced_key.as_deref() != Some(key.as_str()) {
            let due = match self.last_eos_sync_mono {
                None => true,
                Some(m) => env.mono() - m >= 60_000.0,
            };
            if due {
                self.last_eos_sync_mono = Some(env.mono());
                self.last_synced_key = Some(key);
                if env.has(GcCap::EosSync) {
                    env.eos_sync();
                }
            }
        }
        if r.victron_ignored_a != self.last_victron_ignored {
            self.last_victron_ignored = r.victron_ignored_a;
            if let Some(a) = r.victron_ignored_a {
                env.log(
                    "grid_connection_victron_ignored",
                    json!({"valueA": n(a), "text": format!("Victron-Bezugsgrenze (Reg. 2714) steht auf {} A — unter 6 A ist das kein plausibler Anschluss, DVhub nimmt den Wert nicht als Grenze.", js_str(&n(a)))}),
                    Some("warn"),
                );
            }
        }
        if r.victron_read_error != self.last_victron_error {
            self.last_victron_error = r.victron_read_error;
            if r.victron_read_error {
                env.log(
                    "grid_connection_victron_unreadable",
                    json!({"text": format!("Victron-Bezugsgrenze (Reg. 2714) nicht lesbar — der zuletzt gelesene Wert gilt noch bis {} min nach der letzten Lesung, danach nur die DVhub-Werte.", math_round(VICTRON_LIMIT_MAX_AGE_MS / 60_000.0))}),
                    Some("warn"),
                );
            }
        }
        let wants_assist = (r.battery_native || r.battery_supported) && !self.live_requests(env, &x).is_empty();
        let meas = if r.active || wants_assist { Some(Self::meter_import(env, &x, self.last_tick_at)) } else { None };
        let list = if r.active { self.devices(env, &c) } else { Vec::new() };
        self.drop_superseded_restore(env, &x);
        let battery = self.battery_input(env, &x, &r);
        let assist_target_w = if r.battery_native { self.external_target_w(env, &x, meas.as_ref(), Some(&battery)) } else { None };
        let gm = match &meas {
            Some(m) => GuardMeas {
                fresh: m.fresh,
                reason: m.reason.map(str::to_string),
                import_w: m.import_w.unwrap_or(0.0),
                phases_w: m.phases_w,
            },
            None => GuardMeas { fresh: false, reason: None, import_w: f64::NAN, phases_w: None },
        };
        let had = self.st.assist_restore;
        let out = guard_step(
            &mut self.st,
            &GuardInput {
                resolved: &r,
                meas: &gm,
                devices: &list,
                battery: &battery.g,
                now_ms: self.last_tick_mono.unwrap_or(f64::NAN),
                wall_now_ms: Some(self.last_tick_at),
                assist_target_w,
            },
        );
        if out.events.iter().any(|e| matches!(e, GuardEvent::AssistEnd { restore_w: Some(_), .. })) {
            let r2 = self.st.assist_restore;
            self.set_restore(r2);
        } else if self.st.assist_restore.is_none() && had.is_some() {
            self.rx = RestoreX::default();
        }
        self.last = Last { meas, devices: list, battery: Some(battery) };
        self.report(env, &r, &out.events);
        if !out.changed.is_empty() || out.ceiling_tightened {
            self.enforce(env, &x, &out);
        }
        if self.st.assist_restore.is_some() && self.st.assist.is_none() && !out.has("battery_assist") {
            self.enforce_assist(env, &x, false);
        }
        json!({
            "events": out.events.iter().map(event_json).collect::<Vec<_>>(),
            "changed": {},
            "ceilingTightened": out.ceiling_tightened,
        })
    }

    /// Rückfalltakt (Node `safeInterval('grid-connection.fallback', …)`).
    pub fn interval(&mut self, env: &mut dyn GcEnv) {
        let due = match self.last_tick_mono {
            None => true,
            Some(m) => env.mono() - m >= FALLBACK_TICK_MS - 500.0,
        };
        if due {
            self.tick(env);
        }
    }

    /// `start()`: `true`, wenn der Rückfalltakt neu anläuft.
    pub fn start(&mut self) -> bool {
        if self.timer {
            return false;
        }
        self.timer = true;
        true
    }
    pub fn stop(&mut self) {
        self.timer = false;
    }

    fn active(&mut self, env: &mut dyn GcEnv, x: &Snap) -> bool {
        !Self::paused(x) && self.resolve(env, x).active
    }

    /// Node `liveRequests()`: abgelaufene verwerfen; im Not-Halt keine.
    fn live_requests(&mut self, env: &mut dyn GcEnv, x: &Snap) -> Vec<Req> {
        let m = env.mono();
        // `m > q.expiresMono` löscht; NaN behält
        self.requests.retain(|q| m.partial_cmp(&q.expires_mono).is_none_or(|o| o.is_le()));
        if Self::paused(x) { Vec::new() } else { self.requests.clone() }
    }

    /// Node `externalTargetW(meas, battery)`; `None` für die Vorgabe `last.*`.
    fn external_target_w(&mut self, env: &mut dyn GcEnv, x: &Snap, meas: Option<&Meas>, battery: Option<&BatIn>) -> Option<f64> {
        let list = self.live_requests(env, x);
        if list.is_empty() {
            return None;
        }
        let fresh = meas.is_some_and(|m| m.fresh && m.import_w.is_some_and(f64::is_finite));
        let dis = jmax(0.0, battery.map_or(0.0, |b| b.g.discharge_w));
        let chg = jmax(0.0, battery.map_or(0.0, |b| b.g.charge_w));
        let demand =
            if fresh && battery.is_some_and(|b| b.battery_fresh) { meas.and_then(|m| m.import_w).map(|i| i + dis - chg) } else { None };
        if Self::paused(x) {
            return None;
        }
        let mut targets = Vec::new();
        for q in self.requests.iter_mut() {
            if let Some(mx) = q.max_import_w {
                targets.push(mx);
                continue;
            }
            if let Some(d) = demand {
                q.last_target_w = Some(jmax(0.0, d - q.cover_w.unwrap_or(f64::NAN)));
            }
            if let Some(t) = q.last_target_w {
                targets.push(t);
            }
        }
        smallest_limit(targets)
    }

    fn external_target_last(&mut self, env: &mut dyn GcEnv, x: &Snap) -> Option<f64> {
        let meas = self.last.meas.clone();
        let bat = self.last.battery.clone();
        self.external_target_w(env, x, meas.as_ref(), bat.as_ref())
    }

    /// Node `ceilingNow()`: wirksame Decke für positive Netz-Sollwerte.
    fn ceiling_now(&mut self, env: &mut dyn GcEnv, x: &Snap) -> Option<f64> {
        if Self::paused(x) {
            return None;
        }
        let r = self.resolve(env, x);
        if !r.battery_supported {
            return None;
        }
        let grid = if r.active { self.st.ceiling_w.or(r.ceiling_target_w).or(r.target_w) } else { None };
        let ext = self.external_target_last(env, x);
        smallest_limit([grid, ext.map(down)].into_iter().flatten()).map(|c| jmax(0.0, c))
    }

    fn eos_threshold_info(x: &Snap) -> Value {
        let e = path(&x.state, &["ctrl", "eosThreshold"]).filter(|v| truthy(Some(v)));
        let Some(e) = e.filter(|e| !Self::paused(x) && finite(prop(Some(e), "thresholdW"))) else { return Value::Null };
        let or_null = |k: &str| prop(Some(e), k).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
        json!({
            "thresholdW": prop(Some(e), "thresholdW").cloned().unwrap_or(Value::Null),
            "requested": prop(Some(e), "requested") == Some(&Value::Bool(true)),
            "coveredBy": or_null("coveredBy"),
            "reason": or_null("reason"),
        })
    }

    fn assist_only_summary(&mut self, env: &mut dyn GcEnv, x: &Snap, r: &GridConnection) -> Value {
        let list = self.live_requests(env, x);
        if list.is_empty() && self.st.assist.is_none() {
            return Value::Null;
        }
        let paused = Self::paused(x);
        let dis_w = jmax(0.0, math_round(self.last.battery.as_ref().map_or(0.0, |b| b.g.discharge_w)));
        let assist = if paused {
            None
        } else if let Some(a) = &self.st.assist {
            Some((Some(a.value_w), Some(a.base_w), Some(a.since), jmax(0.0, dis_w - jmax(0.0, a.base_w))))
        } else if r.battery.kind.as_str() != "none" && dis_w > 0.0 {
            Some((None, None, None, dis_w))
        } else {
            None
        };
        let names: Vec<String> = list
            .iter()
            .map(|q| match q.source.as_str() {
                "p14a" => "§14a".to_string(),
                "eos-threshold" => "EOS-Schwelle".to_string(),
                "peak-shaving" => "Peak Shaving".to_string(),
                s => s.to_string(),
            })
            .collect();
        let who = if names.join(", ").is_empty() { "Akku-Hilfe".to_string() } else { names.join(", ") };
        let text = if paused {
            "Not-Halt aktiv — DVhub greift nicht ein.".to_string()
        } else if let Some((value, base, _, help)) = assist {
            let tail = match value {
                Some(v) => format!(
                    " (Entladegrenze {} statt {})",
                    kw_text(v),
                    if base == Some(-1.0) { "unbegrenzt".to_string() } else { kw_text(base.unwrap_or(f64::NAN)) }
                ),
                None => " (über den Netz-Sollwert)".to_string(),
            };
            format!("{who}: Akku hilft mit {}{tail}", kw_text(help))
        } else {
            format!("{who}: Akku-Hilfe angefordert")
        };
        let target = self.external_target_last(env, x);
        let meas = self.last.meas.as_ref();
        json!({
            "enabled": true, "active": false, "reason": r.reason.map(GridReason::as_str), "assistOnly": true,
            "limitW": null, "limitSource": null, "limitText": null, "victronReadError": false,
            "marginW": null, "marginText": null, "targetW": on(target), "phaseLimitA": null, "phaseLimitW": null,
            "importW": meas.filter(|m| m.fresh).map_or(Value::Null, |m| n(jmax(0.0, math_round(m.import_w.unwrap_or(f64::NAN))))),
            "phasesW": null, "failsafe": false, "paused": paused, "exhausted": false,
            "batterySupported": r.battery_supported, "battery": lever_json(&r.battery),
            "assist": assist.map_or(Value::Null, |(v, b, s, h)| json!({"valueW": on(v), "baseW": on(b), "since": on(s), "helpW": n(h)})),
            "assistSources": list.iter().map(|q| q.source.clone()).collect::<Vec<_>>(),
            "eosThreshold": Self::eos_threshold_info(x),
            "ceilingW": null, "clamp": null, "caps": [], "acting": assist.is_some(), "text": text,
        })
    }

    /// Kachel im Leitstand (Node `summary()`).
    pub fn summary(&mut self, env: &mut dyn GcEnv) -> Value {
        let x = snap(env);
        let r = self.resolve(env, &x);
        if r.reason == Some(GridReason::NotSet) && !r.victron_read_error {
            return self.assist_only_summary(env, &x, &r);
        }
        let t = env.now();
        let paused = Self::paused(&x);
        let clamp_raw = path(&x.state, &["ctrl", "_gridConnection", "clamp"]).filter(|v| truthy(Some(v))).cloned();
        let clamp = clamp_raw.and_then(|c| {
            let age = Self::stamp_age(env, Some(&c), "at", "ctrl._gridConnection.clamp.at", Some(t)).unwrap_or(f64::INFINITY);
            (age <= CLAMP_FRESH_MS).then(|| {
                let mut m = Map::new();
                for k in ["requestedW", "valueW", "source"] {
                    if let Some(v) = c.get(k) {
                        m.insert(k.into(), v.clone());
                    }
                }
                Value::Object(m)
            })
        });
        let caps: Vec<(GuardDevice, f64)> =
            self.last.devices.iter().filter_map(|d| self.st.caps.get(&d.id).map(|w| (d.clone(), w))).collect();
        let mut parts = Vec::new();
        let dis = self.last.battery.as_ref().map_or(0.0, |b| b.g.discharge_w);
        let assist = self.st.assist.as_ref().filter(|_| !paused).map(|a| {
            let help = jmax(0.0, math_round(dis - jmax(0.0, a.base_w)));
            (a.value_w, a.base_w, a.since, help)
        });
        if let Some((v, b, _, h)) = assist {
            parts.push(format!(
                "Akku hilft mit {} (Entladegrenze {} statt {})",
                kw_text(h),
                kw_text(v),
                if b == -1.0 { "unbegrenzt".to_string() } else { kw_text(b) }
            ));
        }
        if let Some(c) = &clamp {
            parts.push(format!("begrenzt Akku-Ladung auf {}", kw_text(to_number(c.get("valueW")))));
        }
        for (d, w) in &caps {
            let label = d.name.clone().unwrap_or_else(|| kind_label(d.kind.as_str()));
            parts.push(if *w == 0.0 { format!("{label} pausiert") } else { format!("begrenzt {label} auf {}", kw_text(*w)) });
        }
        let text = if paused {
            Value::from("Netzanschluss: Not-Halt aktiv — DVhub greift nicht ein.")
        } else if !r.active && r.reason == Some(GridReason::NotSet) && r.victron_read_error {
            Value::from("Netzanschluss: Victron-Grenze (Reg. 2714) nicht lesbar — DVhub regelt nicht.")
        } else if !r.active {
            Value::from("Netzanschluss: Grenze ungültig (2 kW bis 2 000 kW) — DVhub regelt nicht.")
        } else if self.st.failsafe {
            Value::from("Netzanschluss: Zähler gestört oder veraltet — DVhub gibt keine neue Last frei.")
        } else if !parts.is_empty() {
            Value::from(format!("Netzanschluss: {}", parts.join(" · ")))
        } else {
            Value::Null
        };
        let meas = self.last.meas.clone();
        let fresh = meas.as_ref().is_some_and(|m| m.fresh);
        let sources: Vec<String> = self.live_requests(env, &x).into_iter().map(|q| q.source).collect();
        let caps_json: Vec<Value> = caps
            .iter()
            .map(|(d, w)| {
                json!({"id": d.id, "kind": d.kind.as_str(), "name": d.name, "capW": n(*w),
                    "currentW": d.current_w.map_or(Value::Null, |c| n(math_round(c)))})
            })
            .collect();
        let acting = clamp.is_some() || !caps.is_empty() || self.st.failsafe || assist.is_some();
        json!({
            "enabled": true,
            "active": r.active,
            "reason": r.reason.map(GridReason::as_str),
            "limitW": on(r.limit_w),
            "limitSource": r.limit_source.map(LimitSource::as_str),
            "limitText": r.limit_text,
            "victronReadError": r.victron_read_error,
            "marginW": n(r.margin_w),
            "marginText": r.margin_text,
            "targetW": on(r.target_w),
            "phaseLimitA": on(r.phase_limit_a),
            "phaseLimitW": on(r.phase_limit_w),
            "importW": if fresh { meas.as_ref().map_or(Value::Null, |m| n(jmax(0.0, math_round(m.import_w.unwrap_or(f64::NAN))))) } else { Value::Null },
            "phasesW": match meas.as_ref().filter(|m| m.fresh).and_then(|m| m.phases_w) {
                Some(p) => json!(p.map(|w| n(math_round(w)))),
                None => Value::Null,
            },
            "failsafe": self.st.failsafe,
            "paused": paused,
            "exhausted": self.st.exhausted,
            "batterySupported": r.battery_supported,
            "battery": lever_json(&r.battery),
            "assist": assist.map_or(Value::Null, |(v, b, s, h)| json!({"valueW": n(v), "baseW": n(b), "since": n(s), "helpW": n(h)})),
            "assistSources": sources,
            "eosThreshold": Self::eos_threshold_info(&x),
            "ceilingW": if r.active && r.battery_supported { on(self.st.ceiling_w.or(r.ceiling_target_w).or(r.target_w)) } else { Value::Null },
            "clamp": clamp.unwrap_or(Value::Null),
            "caps": caps_json,
            "acting": acting,
            "text": text,
        })
    }

    /// Decke für positive Netz-Sollwerte (W) oder `None` (Node `batteryCeilingW()`).
    pub fn battery_ceiling_w(&mut self, env: &mut dyn GcEnv) -> Option<f64> {
        let x = snap(env);
        self.ceiling_now(env, &x)
    }

    /// Untergrenze der Entladegrenze während der Akku-Hilfe (Node `dischargeFloorW()`).
    pub fn discharge_floor_w(&mut self, env: &mut dyn GcEnv) -> Option<f64> {
        let x = snap(env);
        if Self::paused(&x) {
            return None;
        }
        self.st.assist.as_ref().map(|a| a.value_w)
    }

    /// Rückkehrwert aus dem Merker des letzten Laufs (Node `persistedRestoreW()`).
    pub fn persisted_restore_w(&self) -> Option<f64> {
        if self.rx.from_disk && self.st.assist.is_none() { self.st.assist_restore.and_then(|r| r.value_w) } else { None }
    }

    /// Grenze eines Geräts (Node `capW(id)`).
    pub fn cap_w(&mut self, env: &mut dyn GcEnv, id: &str) -> Option<f64> {
        let x = snap(env);
        if !self.active(env, &x) {
            return None;
        }
        self.st.caps.get(id)
    }

    /// Grenzen der EEBUS-Geräte (Node `eebusCaps()`).
    pub fn eebus_caps(&mut self, env: &mut dyn GcEnv) -> Value {
        let x = snap(env);
        if !self.active(env, &x) {
            return json!({});
        }
        Value::Object(
            self.st.caps.entries().into_iter().filter(|(k, _)| k.starts_with("eebus:")).map(|(k, w)| (k.to_string(), n(w))).collect(),
        )
    }

    /// Akku-Hilfe anfordern bzw. erneuern (Node `batteryAssist.request(q)`).
    pub fn assist_request(&mut self, env: &mut dyn GcEnv, q: &Value) -> Value {
        let x = snap(env);
        let g = |k: &str| prop(Some(q), k);
        let source = g("source").and_then(Value::as_str).map_or(String::new(), |s| s.trim().to_string());
        if source.is_empty() || source == "grid-connection" {
            return json!({"ok": false, "reason": "invalid_source", "acceptedW": 0});
        }
        let cover = g("coverW");
        if cover.is_some_and(|c| !c.is_null()) && to_number(cover) == 0.0 && g("maxImportW").is_none_or(Value::is_null) {
            self.requests.retain(|r| r.source != source);
            return json!({"ok": true, "acceptedW": 0});
        }
        let has_max = finite(g("maxImportW")) && to_number(g("maxImportW")) >= 0.0;
        let has_cover = finite(cover) && to_number(cover) > 0.0;
        if has_max == has_cover {
            return json!({"ok": false, "reason": "invalid_request", "acceptedW": 0});
        }
        let until = finite_value(g("untilMs")).filter(|u| *u > 0.0);
        if let Some(u) = until
            && u <= env.now()
        {
            return json!({"ok": false, "reason": "expired", "acceptedW": 0});
        }
        if Self::paused(&x) {
            return json!({"ok": false, "reason": "emergency_stop", "acceptedW": 0});
        }
        let r = self.resolve(env, &x);
        if r.battery.kind.as_str() == "none" {
            return json!({"ok": false, "kind": "none", "reason": "battery_not_steerable", "acceptedW": 0});
        }
        let before = self.ceiling_now(env, &x);
        let t = env.now();
        let m = env.mono();
        let last_target_w = self.requests.iter().find(|r| r.source == source).and_then(|r| r.last_target_w);
        let req = Req {
            source: source.clone(),
            max_import_w: has_max.then(|| math_round(to_number(g("maxImportW")))),
            cover_w: has_cover.then(|| math_round(to_number(cover))),
            at: t,
            expires_at: until.unwrap_or(t + ASSIST_REQUEST_MAX_AGE_MS),
            expires_mono: m + until.map_or(ASSIST_REQUEST_MAX_AGE_MS, |u| u - t),
            last_target_w,
        };
        match self.requests.iter_mut().find(|r| r.source == source) {
            Some(slot) => *slot = req,
            None => self.requests.push(req),
        }
        let after = self.ceiling_now(env, &x);
        if let Some(a) = after
            && before.is_none_or(|b| a < b)
        {
            self.reassert_setpoint(env, &x);
        }
        let pl = get_power_limits(Some(&x.cfg));
        let max_w = jmin(
            jmin(num0(Some(&n(pl.battery_max_discharge_dc_w.value))), num0(Some(&n(pl.inverter_max_power_w.value)))),
            MAX_BATTERY_DISCHARGE_W,
        );
        json!({
            "ok": true,
            "kind": r.battery.kind.as_str(),
            "acceptedW": if has_cover { n(jmin(math_round(to_number(cover)), max_w)) } else { Value::Null },
        })
    }

    /// Anforderung zurücknehmen (Node `batteryAssist.release(source)`).
    pub fn assist_release(&mut self, source: &Value) -> Value {
        let s = if truthy(Some(source)) { js_str(source) } else { String::new() };
        let s = s.trim();
        let before = self.requests.len();
        self.requests.retain(|r| r.source != s);
        json!({"ok": self.requests.len() != before})
    }

    /// Rückmeldung für die Quellen (Node `batteryAssist.status(source)`).
    pub fn assist_status(&mut self, env: &mut dyn GcEnv, source: &Value) -> Value {
        let x = snap(env);
        let r = self.resolve(env, &x);
        let list = self.live_requests(env, &x);
        let src = truthy(Some(source)).then(|| source.as_str().map(str::to_string));
        let own = match &src {
            Some(Some(s)) => list.iter().find(|q| &q.source == s).cloned(),
            _ => None,
        };
        let ext = self.external_target_last(env, &x);
        let target_w = smallest_limit([if r.active { r.target_w } else { None }, ext].into_iter().flatten());
        let paused = Self::paused(&x);
        let help_w = if paused { 0.0 } else { jmax(0.0, math_round(self.last.battery.as_ref().map_or(0.0, |b| b.g.discharge_w))) };
        let kind_none = r.battery.kind.as_str() == "none";
        let active = !paused && !kind_none && if src.is_some() { own.is_some() } else { self.st.assist.is_some() || !list.is_empty() };
        json!({
            "kind": r.battery.kind.as_str(),
            "paused": paused,
            "active": active,
            "targetW": on(target_w),
            "gridTargetW": if r.active && !paused { on(r.target_w) } else { Value::Null },
            "sourceTargetW": own.as_ref().map_or(Value::Null, |o| on(o.max_import_w)),
            "helpW": n(help_w),
            "valueW": on(self.st.assist.as_ref().map(|a| a.value_w)),
            "sources": list.iter().map(|q| json!({
                "source": q.source, "maxImportW": on(q.max_import_w), "coverW": on(q.cover_w), "at": n(q.at), "expiresAt": n(q.expires_at),
            })).collect::<Vec<_>>(),
        })
    }

    /// Node `_state` (mit den Zusatzfeldern von `assistRestore`).
    pub fn state_json(&self) -> Value {
        let mut v = guard_state_json(&self.st);
        if let Some(r) = self.st.assist_restore {
            let mut m = Map::new();
            m.insert("valueW".into(), on(r.value_w));
            if self.rx.from_disk {
                m.insert("fromDisk".into(), json!(true));
            }
            if let Some(a) = self.rx.at {
                m.insert("at".into(), n(a));
            }
            if let Some(a) = self.rx.at_mono {
                m.insert("atMono".into(), n(a));
            }
            v["assistRestore"] = Value::Object(m);
        }
        v
    }
}

fn fmt_opt(x: Option<f64>) -> String {
    x.map_or_else(|| "null".into(), |v| js_str(&n(v + 0.0)))
}

/// Heizstäbe mit my-PV-Anschluss aus `cfg.devices` (Auszug aus Node `loadSchedulableDevices`, nur die Felder, die
/// der Wächter liest; die volle Prüfung liegt in dvhub-devices, das dvhub-grid nicht einbinden darf).
fn schedulable_mypv_heaters(c: &Value) -> Vec<Value> {
    prop(Some(c), "devices")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|h| {
                    prop(Some(h), "enabled") != Some(&Value::Bool(false))
                        && prop(Some(h), "kind") == Some(&json!("modulating"))
                        && path(h, &["endpoint", "type"]) == Some(&json!("mypv"))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

// --- Node-Form der Bausteine ---------------------------------------------------------------------------------------------

/// `r.battery` (Hebel).
pub fn lever_json(b: &BatteryLever) -> Value {
    json!({"kind": b.kind.as_str(), "setpoint": b.setpoint, "discharge": b.discharge, "text": b.text})
}

fn idmap_json(m: &IdMap) -> Value {
    Value::Object(m.entries().into_iter().map(|(k, w)| (k.to_string(), n(w))).collect())
}

/// Node `createGuardState()`-Objekt.
pub fn guard_state_json(st: &GuardState) -> Value {
    json!({
        "caps": idmap_json(&st.caps),
        "capAt": idmap_json(&st.cap_at),
        "ceilingW": on(st.ceiling_w),
        "ceilingUnderSince": on(st.ceiling_under_since),
        "over": st.over,
        "underSince": on(st.under_since),
        "stale": st.stale,
        "lastCutAt": n(st.last_cut_at),
        "batteryPendingSince": on(st.battery_pending_since),
        "batteryStuckAt": on(st.battery_stuck_at),
        "batteryStuckChargeW": on(st.battery_stuck_charge_w),
        "failsafe": st.failsafe,
        "exhausted": st.exhausted,
        "phasesMissing": st.phases_missing,
        "cutFrom": idmap_json(&st.cut_from),
        "disobey": idmap_json(&st.disobey),
        "reassertAt": idmap_json(&st.reassert_at),
        "assist": st.assist.as_ref().map_or(Value::Null, |a| json!({
            "valueW": n(a.value_w), "baseW": n(a.base_w), "since": n(a.since), "raisedAt": n(a.raised_at),
            "seq": n(a.seq), "roomSince": on(a.room_since), "lowerSince": on(a.lower_since),
        })),
        "assistRestore": st.assist_restore.map_or(Value::Null, |r| json!({"valueW": on(r.value_w)})),
        "disSince": on(st.dis_since),
    })
}

fn device_ev(id: &str, kind: &DeviceKind, name: &Option<String>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("id".into(), json!(id));
    m.insert("kind".into(), json!(kind.as_str()));
    m.insert("name".into(), json!(name));
    m
}

/// Ereignis von `guardStep` in Node-Form.
pub fn event_json(e: &GuardEvent) -> Value {
    let mut m = match e {
        GuardEvent::Off { reason } => json!({"reason": reason.as_str()}),
        GuardEvent::FailsafeOn { reason } => json!({"reason": reason}),
        GuardEvent::FailsafeOff | GuardEvent::PhasesMissing => json!({}),
        GuardEvent::Reassert { id, kind, name, cap_w, current_w } => {
            let mut m = device_ev(id, kind, name);
            m.insert("capW".into(), n(*cap_w));
            m.insert("currentW".into(), n(*current_w));
            Value::Object(m)
        }
        GuardEvent::BatteryFollows { charge_w, stuck_charge_w } => json!({"chargeW": n(*charge_w), "stuckChargeW": n(*stuck_charge_w)}),
        GuardEvent::Cut { id, kind, name, from_w, cap_w, import_w, max_phase_w, excess_w, power_unknown } => {
            let mut m = device_ev(id, kind, name);
            m.insert("fromW".into(), n(*from_w));
            m.insert("capW".into(), n(*cap_w));
            m.insert("importW".into(), n(*import_w));
            m.insert("maxPhaseW".into(), on(*max_phase_w));
            m.insert("excessW".into(), n(*excess_w));
            if *power_unknown {
                m.insert("powerUnknown".into(), json!(true));
            }
            Value::Object(m)
        }
        GuardEvent::Exhausted { rest_w, import_w } => json!({"restW": n(*rest_w), "importW": n(*import_w)}),
        GuardEvent::Release { id, kind, name, import_w } => {
            let mut m = device_ev(id, kind, name);
            m.insert("capW".into(), Value::Null);
            m.insert("importW".into(), n(*import_w));
            Value::Object(m)
        }
        GuardEvent::Raise { id, kind, name, cap_w, import_w } => {
            let mut m = device_ev(id, kind, name);
            m.insert("capW".into(), n(*cap_w));
            m.insert("importW".into(), n(*import_w));
            Value::Object(m)
        }
        GuardEvent::Assist { value_w, base_w, discharge_w, excess_w, import_w, target_w } => json!({
            "valueW": n(*value_w), "baseW": n(*base_w), "dischargeW": n(*discharge_w), "excessW": n(*excess_w),
            "importW": n(*import_w), "targetW": n(*target_w),
        }),
        GuardEvent::AssistLower { value_w, base_w, import_w } => {
            json!({"valueW": n(*value_w), "baseW": n(*base_w), "importW": n(*import_w)})
        }
        GuardEvent::AssistEnd { reason, value_w, restore_w } => {
            json!({"reason": reason.as_str(), "valueW": n(*value_w), "restoreW": on(*restore_w)})
        }
    };
    m["type"] = json!(e.type_str());
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kw_wie_node() {
        assert_eq!(kw_text(3200.0), "3,2 kW");
        assert_eq!(kw_text(0.0), "0,0 kW");
        assert_eq!(kw_text(1_234_560.0), "1.234,6 kW");
    }
}

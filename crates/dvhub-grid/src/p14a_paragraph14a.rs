//! §14a-Dienst: Node `createParagraph14aService` aus `services/paragraph14a/index.js` @84694cce.
//!
//! Führt die Vorgaben des Netzbetreibers zusammen (EEBUS-Steuerbox LPC, Relaiskontakt einer FNN-Steuerbox), teilt das
//! Budget (Grenze + PV-Überschuss) auf Wallbox, Speicher und EEBUS-Geräte auf, hält die Wallbox-Kette „erst senken,
//! dann anheben“ ein (die übrigen Geräte bekommen erst mehr, wenn die Wallbox ihre kleinere Grenze quittiert hat) und
//! fordert die Akku-Hilfe an. Die Rechenregeln stehen in `dvhub_control::paragraph14a`.
//!
//! Alles, was Node über `ctx`/`deps` liest oder auslöst, geht über [`P14aEnv`] – in genau der Reihenfolge wie Node
//! (Uhr, Geräte, Wallbox-Brücke, Akku-Hilfe, EEBUS, Protokoll, Relais-Datei). So spielt der Test die Node-Spur
//! (`tests/data/p14a-service.jsonl.gz`) Aufruf für Aufruf ab. Asynchrones (Promise in Node) läuft über eigene Einstiege:
//! [`P14aService::assist_done`], [`P14aService::bridge_tick`]/[`P14aService::after_tick`],
//! [`P14aService::limits_error`], [`P14aService::relay_message`].

use dvhub_config::js::{number_to_string, prop, strict_eq, to_js_string, to_number, trim, truthy};
use dvhub_control::import_limit::merge_device_caps;
use dvhub_control::paragraph14a::{
    AllocateOptions, BudgetInput, Consumer, DemandInput, Device, P14A_MIN_W, P14aConfig, Pmin14a, RelayLevel, SteuveKind, allocate_budget,
    budget_w, compute_pmin14a, demand_w, parse_relay_payload, relay_payload_text, resolve_config,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub const TICK_MS: f64 = 5_000.0;
const SHARE_STEP_W: f64 = 100.0;
const SHARE_HYSTERESIS_W: f64 = 300.0;
const DEMAND_HOLD_MS: f64 = 60_000.0;
const HOLD_LOG_AFTER_MS: f64 = 30_000.0;
const OVER_HOLD_MIN_MS: f64 = 30_000.0;
const AT_CAP_TOL_MIN_W: f64 = 200.0;
const AT_CAP_TOL_SHARE: f64 = 0.1;
const METER_MAX_AGE_MS: f64 = 30_000.0;
const BATTERY_WANT_MAX_AGE_MS: f64 = 120_000.0;
const EVCC_MEASUREMENT_MIN_AGE_MS: f64 = 60_000.0;
pub const RELAY_STATE_FILE: &str = "p14a_relay.json";
pub const RELAY_RESTORED_MAX_MS: f64 = 24.0 * 3_600_000.0;
const RELAY_CONFIRM_PERSIST_MS: f64 = 10.0 * 60_000.0;
const RELAY_UNKNOWN_MS: f64 = 60_000.0;

/// Welche Fähigkeiten `ctx` hat (Node `typeof ctx.x?.y === 'function'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cap {
    EvccStatus,
    ChargerStatus,
    EebusDevices,
    EebusLost,
    EebusApply,
    EebusIssues,
    EebusGridLimitKnown,
    BridgeGridCapBound,
    BridgeSteerable,
    BridgeTick,
    BridgeLimitsChanged,
    BatteryAssist,
    GridConnectionCaps,
    MqttSubscribe,
}

/// Antwort von `ctx.batteryAssist.request(…)`.
#[derive(Debug, Clone, PartialEq)]
pub enum AssistCall {
    /// Sofort (auch `undefined` → `Value::Null` mit `undefined = true`).
    Sync(Option<Value>),
    /// Promise: Ergebnis kommt über [`P14aService::assist_done`].
    Pending,
    /// Aufruf warf.
    Threw(String),
}

/// Zustandsausschnitt, den der Dienst liest (Node `state.victron`, `state.ctrl`, `state.meter`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct P14aState {
    pub battery_power_w: Option<Value>,
    /// `state.ctrl.p14aBatteryWantW` (`{ w, at }`).
    pub battery_want: Option<Value>,
    pub eebus_limit_w: Option<Value>,
    pub eebus_limit_until: Option<Value>,
    pub writes_paused: bool,
    /// `state.meter` (ok, updatedAt, sourceAt, grid_total_w …).
    pub meter: Option<Value>,
    /// A26: monotones Alter je Stempel (`updatedAt`, `sourceAt`), wenn der Erzeuger Marken gesetzt hat.
    pub meter_mono: Option<(Option<f64>, Option<f64>)>,
}

/// Alles, was der Dienst von außen braucht. Reihenfolge der Aufrufe wie Node.
pub trait P14aEnv {
    fn now(&mut self) -> f64;
    /// `getCfg()` (wirksame Konfiguration).
    fn cfg(&mut self) -> Value;
    fn state(&mut self) -> P14aState;
    fn has(&self, cap: Cap) -> bool;
    /// Mit diesem Herstellerprofil ist die Victron-Wallbox nicht steuerbar (`victronWallboxBlocked(cfg)`).
    fn victron_wallbox_blocked(&mut self, cfg: &Value) -> bool;
    fn data_dir(&self) -> bool;
    /// `ctx.evccIntegration.getStatus()` und das monotone Alter von `lastPolledAt` (A26), falls markiert.
    fn evcc_status(&mut self) -> (Option<Value>, Option<f64>);
    fn charger_status(&mut self) -> Option<Value>;
    fn eebus_devices(&mut self) -> Option<Value>;
    fn eebus_lost(&mut self) -> Option<Value>;
    fn eebus_apply(&mut self, shares: &Map<String, Value>, until: &Value, until_by_id: &Map<String, Value>);
    fn eebus_issues(&mut self) -> Option<Value>;
    fn eebus_grid_limit_known(&mut self) -> Option<Value>;
    fn bridge_grid_cap_bound(&mut self) -> Option<Value>;
    /// Weitere Autos neben dem ersten (1.1); leer = wie Node.
    fn extra_cars(&mut self) -> Vec<dvhub_core::ports::ExtraCarRange> {
        Vec::new()
    }
    fn bridge_steerable(&mut self) -> Result<Option<Value>, String>;
    fn bridge_tick(&mut self);
    fn bridge_limits_changed(&mut self);
    fn assist_request(&mut self, cover_w: f64, until: &Value) -> AssistCall;
    fn grid_connection_caps(&mut self) -> Option<Value>;
    fn mqtt_subscribe(&mut self, topic: &str);
    /// Relais-Datei lesen (`p14a_relay.json`); `Err` = fehlt/unlesbar.
    fn relay_read(&mut self) -> Result<String, String>;
    /// Relais-Datei atomar schreiben (mkdir, `.tmp`, rename); `Err(message)` bei einem Fehler.
    fn relay_write(&mut self, text: &str) -> Result<(), String>;
    fn set_interval(&mut self, ms: f64) -> Value;
    fn clear_interval(&mut self, handle: &Value);
    /// `pushLog(event, details[, level])`.
    fn log(&mut self, event: &str, details: Value, level: Option<&str>);
    /// `state.ctrl.p14aBatteryGridW` / `p14aWallboxCapW`.
    fn set_ctrl(&mut self, battery_grid_w: Value, wallbox_cap_w: Value);
}

// --- JS-Helfer --------------------------------------------------------------------------------------------------------

fn n(x: f64) -> Value {
    dvhub_config::js::num(x)
}

fn on(x: Option<f64>) -> Value {
    x.map_or(Value::Null, n)
}

/// `v != null && Number.isFinite(Number(v)) ? Math.max(0, Number(v)) : null`
fn fin(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        x => {
            let f = to_number(x);
            f.is_finite().then_some(f.max(0.0))
        }
    }
}

/// `Number.isFinite(x)` ohne Umwandlung.
fn is_num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|f| f.is_finite())
}

fn get_f(t: &Map<String, Value>, id: &str) -> Option<f64> {
    t.get(id).and_then(Value::as_f64)
}

fn set_f(t: &mut Map<String, Value>, id: &str, w: f64) -> f64 {
    t.insert(id.to_string(), n(w));
    w
}

/// Einfache Zuweisung `o[id] = v`: `__proto__` legt keine eigene Eigenschaft an.
fn assign(t: &mut Map<String, Value>, id: &str, v: Value) {
    if id != "__proto__" {
        t.insert(id.to_string(), v);
    }
}

fn sum(t: &Map<String, Value>) -> f64 {
    t.values().map(|v| v.as_f64().unwrap_or(f64::NAN)).sum()
}

fn key_of(id: &Option<Value>) -> String {
    to_js_string(id.as_ref())
}

/// JS-Objekt-Reihenfolge: Array-Index-Schlüssel aufsteigend zuerst.
pub fn js_ordered(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(dvhub_config::js::js_key_order(m).into_iter().map(|(k, x)| (k.clone(), js_ordered(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(js_ordered).collect()),
        x => x.clone(),
    }
}

// --- Wallbox-Brücke (Auszug aus eos-evcc-bridge.js / wallbox/types.js) ----------------------------------------

const DIRECT_WALLBOX_TYPES: [&str; 23] = [
    "openevse",
    "goe",
    "wattpilot",
    "victron",
    "openwb",
    "eebus",
    "charx",
    "warp",
    "ocpp",
    "keba",
    "heidelberg",
    "bender",
    "salia",
    "peblar",
    "nrgkick",
    "abl",
    "smartwb",
    "nexblue",
    "smartevse",
    "em2go",
    "daheimladen",
    "schneider",
    "phoenix",
];
const ONE_PHASE_MAX_A: f64 = 20.0;
const DEFAULT_VOLTAGE_V: f64 = 230.0;

/// Auszug aus Node `resolveEvccBridgeConfig(cfg)` (nur die Felder, die §14a liest).
#[derive(Debug, Clone, PartialEq)]
pub struct BridgeCfg {
    pub enabled: bool,
    pub loadpoint: f64,
    pub phases: f64,
    pub voltage_v: f64,
    pub min_current_a: f64,
    pub max_charge_w: f64,
    pub charger: String,
}

pub fn bridge_cfg(cfg: &Value) -> BridgeCfg {
    let opt = prop(Some(cfg), "optimizer");
    let numd = |k: &str, d: f64| {
        let v = to_number(prop(opt, k));
        if v.is_finite() && v > 0.0 { v } else { d }
    };
    let phases = if to_number(prop(opt, "evPhases")) == 1.0 { 1.0 } else { 3.0 };
    let one_max = ONE_PHASE_MAX_A.min(numd("evOnePhaseMaxCurrentA", ONE_PHASE_MAX_A));
    let max_charge_w =
        if phases == 1.0 { numd("evMaxChargeW", 5000.0).min(one_max * DEFAULT_VOLTAGE_V) } else { numd("evMaxChargeW", 5000.0) };
    let lp = to_number(prop(opt, "evEvccLoadpoint"));
    let wtype = prop(prop(Some(cfg), "wallbox"), "type");
    let charger = match wtype.and_then(Value::as_str) {
        Some(t) if t == "evcc" || DIRECT_WALLBOX_TYPES.contains(&t) => t.to_string(),
        _ => "evcc".into(),
    };
    BridgeCfg {
        enabled: prop(opt, "eosOptimizeEv") == Some(&Value::Bool(true)) && prop(opt, "evEvccControl") == Some(&Value::Bool(true)),
        loadpoint: if lp.fract() == 0.0 && lp >= 1.0 { lp } else { 1.0 },
        phases,
        voltage_v: DEFAULT_VOLTAGE_V,
        min_current_a: numd("evMinCurrentA", 6.0),
        max_charge_w,
        charger,
    }
}

/// Node `directWallboxConfigured(cfg)`.
pub fn direct_wallbox_configured(cfg: &Value) -> bool {
    let w = prop(Some(cfg), "wallbox");
    let sub = |k: &str, f: &str| prop(prop(w, k), f);
    let host = |k: &str| !trim(&if truthy(sub(k, "host")) { to_js_string(sub(k, "host")) } else { String::new() }).is_empty();
    match prop(w, "type").and_then(Value::as_str).unwrap_or("") {
        "openevse" => truthy(sub("openevse", "url")),
        "goe" => truthy(sub("goe", "url")),
        "wattpilot" => truthy(sub("wattpilot", "host")),
        "victron" => truthy(prop(prop(Some(cfg), "victron"), "host")),
        "ocpp" => prop(prop(Some(cfg), "ocpp"), "enabled") == Some(&Value::Bool(true)),
        "eebus" => {
            let s = if truthy(sub("eebus", "ski")) { to_js_string(sub("eebus", "ski")) } else { String::new() };
            let s = trim(&s);
            s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())
        }
        t @ ("openwb" | "phoenix" | "em2go" | "daheimladen" | "schneider" | "smartevse" | "nexblue" | "smartwb" | "abl" | "nrgkick"
        | "peblar" | "salia" | "bender" | "heidelberg" | "keba" | "charx" | "warp") => host(t),
        _ => false,
    }
}

// --- Geräte -----------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Dev {
    id: Option<Value>,
    name: Value,
    kind: Value,
    power_w: Value,
    control: Value,
    controllable: bool,
    current_w: f64,
    measured_w: Option<f64>,
    start_w: Option<f64>,
    available: bool,
    source: &'static str,
    /// `Some(x)` = `fixedNeedKnown` (Speicher), `x` = `fixedNeedW`.
    fixed_need: Option<Option<f64>>,
    unreachable: bool,
    reserve_w: Option<f64>,
    lpc_id: Option<Option<Value>>,
    /// Anteil der weiteren Autos an `power_w` (nur Wallbox; 0 = ein Auto).
    extra_w: f64,
}

impl Dev {
    fn key(&self) -> String {
        key_of(&self.id)
    }
    fn is(&self, id: &str) -> bool {
        self.id.as_ref().and_then(Value::as_str) == Some(id)
    }
    fn kind_str(&self) -> Option<&str> {
        self.kind.as_str()
    }
    fn steuve_kind(&self) -> Option<SteuveKind> {
        self.kind_str().and_then(SteuveKind::parse)
    }
    fn pmin_device(&self) -> Device {
        let kind = if truthy(Some(&self.kind)) { SteuveKind::parse(&to_js_string(Some(&self.kind))) } else { None };
        Device {
            id: self.id.clone(),
            kind,
            // Die Wallbox zählt für Pmin,14a wie in Node als ein Gerät mit der Leistung des ersten Autos.
            power_w: to_number(Some(&self.power_w)) - self.extra_w,
            control: dvhub_control::paragraph14a::Control::from_json(Some(&self.control)),
        }
    }
}

#[derive(Debug, Clone)]
struct ConsumerX {
    id: String,
    kind: Option<SteuveKind>,
    kind_raw: Value,
    max_w: f64,
    need_w: Option<f64>,
    at_cap: bool,
}

impl ConsumerX {
    fn rules(&self) -> Consumer {
        Consumer { id: self.id.clone(), kind: self.kind, max_w: self.max_w, need_w: self.need_w, at_cap: self.at_cap }
    }
    fn is_storage(&self) -> bool {
        self.kind_raw.as_str() == Some("speicher")
    }
}

// --- Relais -------------------------------------------------------------------------------------------------------

/// Relais-Zustand (Node `relay`, im Test `_relay`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RelayState {
    pub level: Option<RelayLevel>,
    pub at: Option<f64>,
    pub subscribed_topic: Option<String>,
    pub restored: bool,
    pub restored_at: Option<f64>,
    pub restored_expired: bool,
    pub persisted_at: Option<f64>,
}

fn level_json(l: Option<RelayLevel>) -> Value {
    l.map_or(Value::Null, |l| Value::String(l.as_str().into()))
}

impl RelayState {
    pub fn to_json(&self) -> Value {
        json!({
            "level": level_json(self.level), "at": on(self.at),
            "subscribedTopic": self.subscribed_topic.clone().map_or(Value::Null, Value::String),
            "restored": self.restored, "restoredAt": on(self.restored_at), "restoredExpired": self.restored_expired,
            "persistedAt": on(self.persisted_at),
        })
    }
    pub fn from_json(v: &Value) -> Self {
        let level = match prop(Some(v), "level").and_then(Value::as_str) {
            Some("high") => Some(RelayLevel::High),
            Some("low") => Some(RelayLevel::Low),
            _ => None,
        };
        let f = |k: &str| prop(Some(v), k).and_then(Value::as_f64);
        RelayState {
            level,
            at: f("at"),
            subscribed_topic: prop(Some(v), "subscribedTopic").and_then(Value::as_str).map(str::to_string),
            restored: prop(Some(v), "restored") == Some(&Value::Bool(true)),
            restored_at: f("restoredAt"),
            restored_expired: prop(Some(v), "restoredExpired") == Some(&Value::Bool(true)),
            persisted_at: f("persistedAt"),
        }
    }
}

// --- Dienst -----------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Held {
    w: f64,
    at: f64,
}

#[derive(Debug, Clone)]
struct Over {
    last_high_at: f64,
    peak_w: f64,
}

#[derive(Debug, Clone)]
struct WallboxHold {
    hold_w: f64,
    share_w: f64,
    reason: Option<&'static str>,
}

/// Welche Quelle gerade begrenzt (EEBUS-Vorgabe oder Relais), die wirksame Grenze und ob Schreiben pausiert ist.
struct Limit {
    source: Option<&'static str>,
    limit_w: Option<f64>,
    eebus_w: Option<f64>,
    relay_w: Option<f64>,
    active: bool,
    suspended: bool,
}

/// Ergebnis der Aufteilung eines Durchlaufs.
#[derive(Default)]
struct Allocation {
    budget: Option<f64>,
    shares: Map<String, Value>,
    wallbox_hold: Option<WallboxHold>,
    consumer_hold: Option<Map<String, Value>>,
    consumers: Vec<ConsumerX>,
    reserved: Map<String, Value>,
    assist_needed: f64,
    assist_reason: Option<&'static str>,
}

/// Node `createParagraph14aService(ctx, deps)`.
pub struct P14aService {
    relay: RelayState,
    timer: Value,
    last_shares: Map<String, Value>,
    last_active_key: Option<String>,
    held_need: HashMap<String, Held>,
    assist_requested_w: f64,
    assist_acked_w: Option<f64>,
    assist_reply: Option<Value>,
    assist_inflight: bool,
    assist_inflight_w: Option<f64>,
    assist_inflight_until: Value,
    assist_queued: Option<(f64, Value)>,
    ui: Map<String, Value>,
    hold_since: Option<f64>,
    hold_logged: bool,
    hold_logged_reason: Option<&'static str>,
    consumer_hold_since: Option<f64>,
    consumer_hold_logged: bool,
    last_wallbox_cap_w: Option<f64>,
    wallbox_hold_active: bool,
    first_update_at: Option<f64>,
    measured_hold_on: bool,
    hold_reason: Option<&'static str>,
    /// Einfüge-Reihenfolge wie Node `Map` (`overOn.keys()`).
    over_on: Vec<(String, Over)>,
    /// Fällige Wallbox-Takte (Node `Promise.resolve().then(() => bridge.tick())`).
    pending_ticks: usize,
}

impl Default for P14aService {
    fn default() -> Self {
        Self::new()
    }
}

impl P14aService {
    pub fn new() -> Self {
        let ui = json!({
            "active": false, "limitW": null, "source": null, "belowPmin": false,
            "sources": {"eebus": null, "relay": null}, "pminW": 0, "n": 0, "gzf": 1, "formula": "none",
            "devices": [], "ignored": [], "budgetW": null, "shares": {}, "reserved": {},
            "batteryAssist": {"neededW": 0, "requestedW": 0, "acceptedW": null, "reason": null},
            "batteryGridW": null, "wallboxCapW": null, "wallboxHoldW": null, "wallboxHoldReason": null,
            "consumerHoldW": null, "relay": {"enabled": false, "topic": "", "level": null, "at": null},
        });
        let Value::Object(ui) = ui else { unreachable!() };
        P14aService {
            relay: RelayState::default(),
            timer: Value::Null,
            last_shares: Map::new(),
            last_active_key: None,
            held_need: HashMap::new(),
            assist_requested_w: 0.0,
            assist_acked_w: Some(0.0),
            assist_reply: None,
            assist_inflight: false,
            assist_inflight_w: None,
            assist_inflight_until: Value::Null,
            assist_queued: None,
            ui,
            hold_since: None,
            hold_logged: false,
            hold_logged_reason: None,
            consumer_hold_since: None,
            consumer_hold_logged: false,
            last_wallbox_cap_w: None,
            wallbox_hold_active: false,
            first_update_at: None,
            measured_hold_on: false,
            hold_reason: None,
            over_on: Vec::new(),
            pending_ticks: 0,
        }
    }

    /// `state.p14a` (Anzeige).
    pub fn ui(&self) -> Value {
        Value::Object(self.ui.clone())
    }

    pub fn relay_state(&self) -> &RelayState {
        &self.relay
    }

    /// Von außen geänderter Relais-Zustand (Test schreibt `_relay`).
    pub fn set_relay_state(&mut self, r: RelayState) {
        self.relay = r;
    }

    /// Fällige Wallbox-Takte abholen (die Schale ruft je Takt [`Self::bridge_tick`], danach [`Self::after_tick`]).
    pub fn take_ticks(&mut self) -> usize {
        std::mem::take(&mut self.pending_ticks)
    }

    pub fn pending_ticks(&self) -> usize {
        self.pending_ticks
    }

    fn cfg_now(env: &mut dyn P14aEnv) -> P14aConfig {
        let cfg = env.cfg();
        resolve_config(Some(&cfg))
    }

    // --- Geräte ---------------------------------------------------------------------------------------------------

    /// `evccIntegration.getStatus()`, solange frisch (höchstens drei Abfragetakte alt, ohne Fehler).
    fn evcc_fresh(env: &mut dyn P14aEnv, cfg: &Value) -> Option<Value> {
        let (st, mono) = if env.has(Cap::EvccStatus) { env.evcc_status() } else { (None, None) };
        let poll = to_number(prop(prop(Some(cfg), "evcc"), "pollIntervalMs"));
        let poll_ms = 5_000f64.max(if poll.is_nan() || poll == 0.0 { 15_000.0 } else { poll });
        let max_age = EVCC_MEASUREMENT_MIN_AGE_MS.max(3.0 * poll_ms);
        let p = to_number(prop(st.as_ref(), "lastPolledAt"));
        let polled_at = if p.is_nan() { 0.0 } else { p };
        let fresh = matches!(prop(st.as_ref(), "lastError"), None | Some(Value::Null))
            && polled_at > 0.0
            && mono.unwrap_or_else(|| env.now() - polled_at) <= max_age;
        st.filter(|_| fresh)
    }

    fn wallbox_state(env: &mut dyn P14aEnv, cfg: &Value, bc: &BridgeCfg) -> (Option<f64>, bool) {
        if bc.charger == "evcc" {
            let Some(st) = Self::evcc_fresh(env, cfg) else { return (None, true) };
            let lp = prop(prop(Some(&st), "loadpoints"), &number_to_string(bc.loadpoint - 1.0));
            return (fin(prop(lp, "chargePowerW")), prop(lp, "connected") != Some(&Value::Bool(false)));
        }
        let st = if env.has(Cap::ChargerStatus) { env.charger_status() } else { None };
        (fin(prop(st.as_ref(), "powerW")), prop(st.as_ref(), "connected") != Some(&Value::Bool(false)))
    }

    /// Weitere Autos zur Wallbox dazurechnen: Höchstleistung, Messwert und Anlauf als Summe aller Ladepunkte. Fehlt der
    /// Messwert eines Autos, fehlt er für die Summe (dann gilt die quittierte bzw. die höchste Leistung).
    fn add_extra_cars(env: &mut dyn P14aEnv, cfg: &Value, wb: &mut Dev) {
        let cars = env.extra_cars();
        if cars.is_empty() {
            return;
        }
        let evcc = Self::evcc_fresh(env, cfg);
        let lps = prop(evcc.as_ref(), "loadpoints").and_then(Value::as_array);
        // Anlauf: was ein Auto schon zieht, mindestens aber die Mindestleistung eines angesteckten.
        let start = |m: Option<f64>, available: bool, start_w: f64| if available { start_w.max(m.unwrap_or(0.0)) } else { 0.0 };
        let mut start_w = start(wb.measured_w, wb.available, wb.start_w.unwrap_or(0.0));
        for car in cars {
            let lp = lps.and_then(|l| l.iter().find(|l| to_number(prop(Some(l), "id")) == car.loadpoint));
            let (measured, available) = match (lps, lp) {
                (_, Some(lp)) => (fin(prop(Some(lp), "chargePowerW")), prop(Some(lp), "connected") != Some(&Value::Bool(false))),
                // evcc antwortet, kennt den Ladepunkt aber nicht: dort lädt nichts.
                (Some(l), None) if !l.is_empty() => (Some(0.0), false),
                _ => (None, true),
            };
            wb.extra_w += car.max_w;
            wb.measured_w = wb.measured_w.zip(measured).map(|(a, b)| a + b);
            wb.available |= available;
            start_w += start(measured, available, car.start_w);
        }
        wb.power_w = n(or0(to_number(Some(&wb.power_w))) + wb.extra_w);
        wb.current_w = wb.measured_w.unwrap_or(0.0);
        wb.start_w = Some(js_round(start_w));
    }

    /// Die eigene Wallbox aus der Brücken-Konfiguration samt weiteren Autos am selben Ladepunkt.
    fn auto_wallbox(env: &mut dyn P14aEnv, cfg: &Value, bc: &BridgeCfg) -> Dev {
        let (measured, available) = Self::wallbox_state(env, cfg, bc);
        let mut wb = Dev {
            id: Some(json!("wallbox")),
            name: json!("Wallbox"),
            kind: json!("ladepunkt"),
            power_w: n(bc.max_charge_w),
            control: json!("ems"),
            controllable: true,
            current_w: measured.unwrap_or(0.0),
            measured_w: measured,
            start_w: Some(js_round(bc.min_current_a * bc.phases * bc.voltage_v)),
            available,
            source: "auto",
            fixed_need: None,
            unreachable: false,
            reserve_w: None,
            lpc_id: None,
            extra_w: 0.0,
        };
        Self::add_extra_cars(env, cfg, &mut wb);
        wb
    }

    /// Der Stromspeicher als steuerbares Gerät, wenn eine Höchst-Ladeleistung eingestellt ist.
    fn auto_battery(env: &mut dyn P14aEnv, cfg: &Value) -> Option<Dev> {
        let bat_w = to_number(prop(prop(Some(cfg), "optimizer"), "maxChargeW"));
        if bat_w > 0.0 {
            let st = env.state();
            let measured = fin(st.battery_power_w.as_ref());
            let want = st.battery_want.as_ref();
            let want_w = to_number(prop(want, "w"));
            let want_fresh = truthy(want) && want_w.is_finite() && env.now() - to_number(prop(want, "at")) <= BATTERY_WANT_MAX_AGE_MS;
            Some(Dev {
                id: Some(json!("speicher")),
                name: json!("Stromspeicher"),
                kind: json!("speicher"),
                power_w: n(bat_w),
                control: json!("ems"),
                controllable: true,
                current_w: measured.unwrap_or(0.0),
                measured_w: measured,
                start_w: None,
                available: true,
                source: "auto",
                fixed_need: Some(want_fresh.then(|| want_w.max(0.0))),
                unreachable: false,
                reserve_w: None,
                lpc_id: None,
                extra_w: 0.0,
            })
        } else {
            None
        }
    }

    /// Geräte aus EEBUS: Haupt-Wallbox (gleiche SKI) ergänzen, weitere Geräte anhängen; verlorene Geräte als nicht
    /// erreichbar mit Rückfallleistung.
    fn add_eebus_devices(env: &mut dyn P14aEnv, cfg: &Value, bc: &BridgeCfg, list: &mut Vec<Dev>) {
        let main_ski = if bc.charger == "eebus" && list.iter().any(|d| d.is("wallbox")) {
            let ski = prop(prop(prop(Some(cfg), "wallbox"), "eebus"), "ski");
            trim(&if truthy(ski) { to_js_string(ski) } else { String::new() }).to_lowercase()
        } else {
            String::new()
        };
        let is_main = |d: &Value| !main_ski.is_empty() && prop(Some(d), "ski").and_then(Value::as_str) == Some(main_ski.as_str());
        let devs = if env.has(Cap::EebusDevices) { env.eebus_devices() } else { None };
        for d in iter_list(devs.as_ref()) {
            if is_main(d) {
                if let Some(wb) = list.iter_mut().find(|x| x.is("wallbox")) {
                    let a = or0(to_number(Some(&wb.power_w))) - wb.extra_w;
                    let b = or0(to_number(prop(Some(d), "maxW")));
                    wb.power_w = n(a.max(b) + wb.extra_w);
                    wb.lpc_id = Some(prop(Some(d), "id").cloned());
                }
                continue;
            }
            let measured = fin(prop(Some(d), "powerW"));
            let sw = prop(Some(d), "startW");
            let start_w = match sw {
                None | Some(Value::Null) => None,
                x => Some(to_number(x)).filter(|f| f.is_finite()),
            };
            list.push(Dev {
                id: prop(Some(d), "id").cloned(),
                name: name_or(prop(Some(d), "name")),
                kind: prop(Some(d), "kind").cloned().unwrap_or(Value::Null),
                power_w: prop(Some(d), "maxW").cloned().unwrap_or(Value::Null),
                control: json!("ems"),
                controllable: true,
                current_w: measured.unwrap_or(0.0),
                measured_w: measured,
                start_w,
                available: prop(Some(d), "available") != Some(&Value::Bool(false)),
                source: "eebus",
                fixed_need: None,
                unreachable: false,
                reserve_w: None,
                lpc_id: None,
                extra_w: 0.0,
            });
        }
        let lost = if env.has(Cap::EebusLost) { env.eebus_lost() } else { None };
        for d in iter_list(lost.as_ref()) {
            let max_w = to_number(prop(Some(d), "maxW"));
            let failsafe = prop(Some(d), "failsafeW").filter(|v| !v.is_null());
            if is_main(d) {
                if let Some(wb) = list.iter_mut().find(|x| x.is("wallbox")) {
                    let p = to_number(Some(&wb.power_w)) - wb.extra_w;
                    let base = if p.is_nan() || p == 0.0 { max_w } else { p };
                    let fs = failsafe.map_or(base, |v| to_number(Some(v)));
                    wb.controllable = false;
                    wb.unreachable = true;
                    wb.current_w = 0.0;
                    wb.measured_w = None;
                    // Weitere Autos laden über evcc ohne die Box des ersten weiter: ihre volle Leistung bleibt reserviert.
                    wb.reserve_w = Some(js_min(base, fs) + wb.extra_w);
                }
                continue;
            }
            let id = prop(Some(d), "id");
            if list.iter().any(|x| strict_eq(x.id.as_ref(), id)) {
                continue;
            }
            let fs = failsafe.map_or(max_w, |v| to_number(Some(v)));
            list.push(Dev {
                id: id.cloned(),
                name: name_or(prop(Some(d), "name")),
                kind: prop(Some(d), "kind").cloned().unwrap_or(Value::Null),
                power_w: prop(Some(d), "maxW").cloned().unwrap_or(Value::Null),
                control: json!("ems"),
                controllable: false,
                current_w: 0.0,
                measured_w: None,
                start_w: None,
                available: true,
                source: "eebus",
                fixed_need: None,
                unreachable: true,
                reserve_w: Some(js_min(max_w, fs)),
                lpc_id: None,
                extra_w: 0.0,
            });
        }
    }

    fn devices(env: &mut dyn P14aEnv) -> Vec<Dev> {
        let c = Self::cfg_now(env);
        let cfg = env.cfg();
        let mut list: Vec<Dev> = Vec::new();
        if c.auto_devices {
            let bc = bridge_cfg(&cfg);
            let direct = bc.charger != "evcc" && direct_wallbox_configured(&cfg);
            if bc.enabled || direct {
                list.push(Self::auto_wallbox(env, &cfg, &bc));
            }
            if let Some(speicher) = Self::auto_battery(env, &cfg) {
                list.push(speicher);
            }
            Self::add_eebus_devices(env, &cfg, &bc, &mut list);
        }
        for d in &c.devices {
            let ems = d.control.as_str() == "ems";
            list.push(Dev {
                id: Some(Value::String(d.id.clone())),
                name: Value::String(d.name.clone()),
                kind: Value::String(d.kind.as_str().into()),
                power_w: n(d.power_w),
                control: Value::String(d.control.as_str().into()),
                controllable: false,
                current_w: 0.0,
                measured_w: None,
                start_w: None,
                available: true,
                source: "manual",
                fixed_need: None,
                unreachable: false,
                reserve_w: ems.then_some(d.power_w),
                lpc_id: None,
                extra_w: 0.0,
            });
        }
        list
    }

    /// Eine Victron-Wallbox, die mit diesem Profil nicht steuerbar ist, zählt nicht für Pmin,14a.
    fn for_pmin(env: &mut dyn P14aEnv, list: &[Dev]) -> Vec<Device> {
        let cfg = env.cfg();
        let drop_wb = bridge_cfg(&cfg).charger == "victron" && env.victron_wallbox_blocked(&cfg);
        list.iter().filter(|d| !(drop_wb && d.is("wallbox"))).map(Dev::pmin_device).collect()
    }

    // --- Relais ---------------------------------------------------------------------------------------------------

    fn load_relay_state(env: &mut dyn P14aEnv, topic: &str) -> Option<(RelayLevel, Option<f64>)> {
        if !env.data_dir() {
            return None;
        }
        let text = env.relay_read().ok()?;
        let saved: Value = serde_json::from_str(&text).ok()?;
        if prop(Some(&saved), "topic").and_then(Value::as_str) != Some(topic) {
            return None;
        }
        let level = match prop(Some(&saved), "level").and_then(Value::as_str) {
            Some("high") => RelayLevel::High,
            Some("low") => RelayLevel::Low,
            _ => return None,
        };
        let at = to_number(prop(Some(&saved), "at"));
        Some((level, (at.is_finite() && at != 0.0).then_some(at)))
    }

    fn save_relay_state(&mut self, env: &mut dyn P14aEnv, topic: &str) {
        if !env.data_dir() {
            return;
        }
        let text = format!(
            "{{\"topic\":{},\"level\":{},\"at\":{}}}",
            Value::String(topic.into()),
            level_json(self.relay.level),
            on(self.relay.at)
        );
        match env.relay_write(&text) {
            Ok(()) => self.relay.persisted_at = self.relay.at,
            Err(e) => env.log("paragraph14a_relay_persist_error", json!({"error": e}), Some("warn")),
        }
    }

    fn sync_relay_subscription(&mut self, env: &mut dyn P14aEnv, c: &P14aConfig) {
        let topic = c.relay.enabled.then(|| c.relay.topic.clone());
        if topic == self.relay.subscribed_topic {
            return;
        }
        self.relay.subscribed_topic = topic.clone();
        let saved = topic.as_deref().and_then(|t| Self::load_relay_state(env, t));
        self.relay.level = saved.map(|s| s.0);
        self.relay.at = saved.and_then(|s| s.1);
        self.relay.restored = saved.is_some();
        self.relay.restored_at = if saved.is_some() { Some(env.now()) } else { None };
        self.relay.persisted_at = saved.and_then(|s| s.1);
        self.relay.restored_expired = false;
        if let (Some((level, at)), Some(t)) = (saved, topic.as_deref()) {
            env.log("paragraph14a_relay_restored", json!({"topic": t, "level": level.as_str(), "at": on(at)}), None);
        }
        let Some(t) = topic else { return };
        if t.is_empty() || !env.has(Cap::MqttSubscribe) {
            return;
        }
        env.mqtt_subscribe(&t);
    }

    /// Relais-Nachricht auf dem abonnierten Thema `sub_topic` (Node: Rückruf von `mqttHub.subscribe`).
    pub fn relay_message(&mut self, env: &mut dyn P14aEnv, sub_topic: &str, t: &Value, payload: &Value) {
        if self.relay.subscribed_topic.as_deref() != Some(sub_topic) {
            return;
        }
        let Some(level) = parse_relay_payload(&relay_payload_text(Some(payload))) else { return };
        let changed = Some(level) != self.relay.level;
        let was_restored = self.relay.restored;
        self.relay.level = Some(level);
        let at = env.now();
        self.relay.at = Some(at);
        self.relay.restored = false;
        self.relay.restored_expired = false;
        if changed || was_restored || self.relay.persisted_at.is_none_or(|p| at - p >= RELAY_CONFIRM_PERSIST_MS) {
            self.save_relay_state(env, sub_topic);
        }
        if changed {
            env.log("paragraph14a_relay", json!({"topic": t, "level": level.as_str()}), None);
        }
        if changed || was_restored {
            self.update(env);
        }
    }

    fn relay_active(&mut self, env: &mut dyn P14aEnv, c: &P14aConfig) -> bool {
        let Some(level) = self.relay.level else { return false };
        if !c.relay.enabled || level != c.relay.active_when {
            return false;
        }
        if self.relay.restored {
            let since = self.relay.at.or(self.relay.restored_at);
            if let Some(since) = since
                && env.now() - since > RELAY_RESTORED_MAX_MS
            {
                if !self.relay.restored_expired {
                    self.relay.restored_expired = true;
                    env.log(
                        "paragraph14a_relay_restored_expired",
                        json!({"topic": self.relay.subscribed_topic, "level": level_json(self.relay.level),
                               "at": on(self.relay.at), "maxH": RELAY_RESTORED_MAX_MS / 3_600_000.0}),
                        Some("warn"),
                    );
                }
                return false;
            }
        }
        true
    }

    // --- Umsetzung ------------------------------------------------------------------------------------------------

    fn stable(&self, next: &Map<String, Value>, budget: f64) -> Map<String, Value> {
        let mut out = Map::new();
        let mut rounded = Map::new();
        for (id, w) in next {
            let w = w.as_f64().unwrap_or(f64::NAN);
            let prev = get_f(&self.last_shares, id);
            let r = set_f(&mut rounded, id, (w / SHARE_STEP_W).floor() * SHARE_STEP_W);
            let keep = prev.is_some_and(|p| r != 0.0 && p != 0.0 && (r - p).abs() < SHARE_HYSTERESIS_W);
            set_f(&mut out, id, if keep { prev.unwrap_or(r) } else { r });
        }
        let total = sum(&out);
        if budget.is_finite() && total > budget {
            let ids: Vec<String> = out.keys().cloned().collect();
            for id in ids {
                let (o, r) = (get_f(&out, &id).unwrap_or(f64::NAN), get_f(&rounded, &id).unwrap_or(f64::NAN));
                if o > r {
                    set_f(&mut out, &id, r);
                }
            }
        }
        out
    }

    fn held_demand(&mut self, env: &mut dyn P14aEnv, id: &str, w: f64) -> f64 {
        let t = env.now();
        match self.held_need.get(id) {
            Some(h) if !(w >= h.w || t - h.at >= DEMAND_HOLD_MS) => h.w,
            _ => {
                self.held_need.insert(id.to_string(), Held { w, at: t });
                w
            }
        }
    }

    /// „Erst senken, dann anheben“: was die Wallbox noch ziehen darf, bis ihre kleinere Grenze quittiert ist.
    fn wallbox_hold_w(&mut self, env: &mut dyn P14aEnv, wb: &Dev) -> f64 {
        self.hold_reason = None;
        if !env.has(Cap::BridgeGridCapBound) {
            return 0.0;
        }
        let max_w = or0(to_number(Some(&wb.power_w))).max(0.0);
        let bound = env.bridge_grid_cap_bound();
        let bound_n = match bound.as_ref() {
            None | Some(Value::Null) => None,
            x => Some(to_number(x)).filter(|f| f.is_finite()),
        };
        let base = bound_n.map_or(max_w, |b| max_w.min(b.max(0.0)));
        let mut steerable: Option<Value> = None;
        if bound_n.is_none() && env.has(Cap::BridgeSteerable) {
            steerable = env.bridge_steerable().ok().flatten();
        }
        self.hold_reason = Some(if steerable == Some(Value::Bool(false)) { "not_steerable" } else { "unconfirmed" });
        let Some(measured) = wb.measured_w.filter(|m| m.is_finite()) else {
            self.measured_hold_on = false;
            return base;
        };
        let tol = 300f64.max(base * 0.05);
        if measured > base + tol {
            self.measured_hold_on = true;
        } else if measured < base + tol / 2.0 {
            self.measured_hold_on = false;
        }
        if self.measured_hold_on && measured > base {
            self.hold_reason = Some("measured");
        }
        if self.measured_hold_on { base.max(js_round(measured)) } else { base }
    }

    fn consumer_over_w(&mut self, env: &mut dyn P14aEnv, d: &Dev, share_w: f64) -> f64 {
        let id = d.key();
        let pos = self.over_on.iter().position(|(k, _)| *k == id);
        let Some(measured) = d.measured_w.filter(|m| m.is_finite()) else {
            if let Some(p) = pos {
                self.over_on.remove(p);
            }
            return 0.0;
        };
        let tol = 300f64.max(share_w * 0.05);
        let over = (js_round(measured) - share_w).max(0.0);
        if measured > share_w + tol {
            let peak = over.max(pos.map_or(0.0, |p| self.over_on[p].1.peak_w));
            let v = Over { last_high_at: env.now(), peak_w: peak };
            match pos {
                Some(p) => self.over_on[p].1 = v,
                None => self.over_on.push((id, v)),
            }
            return peak;
        }
        let Some(p) = pos else { return 0.0 };
        if measured < share_w + tol / 2.0 && env.now() - self.over_on[p].1.last_high_at >= OVER_HOLD_MIN_MS {
            self.over_on.remove(p);
            return 0.0;
        }
        self.over_on[p].1.peak_w
    }

    fn consumers_for(&mut self, env: &mut dyn P14aEnv, controllable: &[Dev], c: &P14aConfig) -> Vec<ConsumerX> {
        let mut out = Vec::new();
        for d in controllable {
            let max_w = to_number(Some(&d.power_w));
            let mut x = ConsumerX { id: d.key(), kind: d.steuve_kind(), kind_raw: d.kind.clone(), max_w, need_w: None, at_cap: false };
            if c.demand_first {
                let raw = match d.fixed_need {
                    Some(f) => js_min(max_w, f.unwrap_or(max_w)),
                    None => demand_w(&DemandInput {
                        kind: d.steuve_kind(),
                        max_w,
                        current_w: d.measured_w,
                        start_w: d.start_w,
                        available: d.available,
                    }),
                };
                let need = self.held_demand(env, &x.id, js_min(max_w, (raw / SHARE_STEP_W).ceil() * SHARE_STEP_W));
                let prev = get_f(&self.last_shares, &x.id);
                x.need_w = Some(need);
                x.at_cap = match (d.measured_w, prev) {
                    (Some(m), Some(p)) if p > 0.0 => m >= p - AT_CAP_TOL_MIN_W.max(AT_CAP_TOL_SHARE * p),
                    _ => false,
                };
            }
            out.push(x);
        }
        out
    }

    // --- Akku-Hilfe ------------------------------------------------------------------------------------------------

    fn assist_needed_w(st: &P14aState, consumers: &[ConsumerX], limit_w: f64, reserved_w: f64, grid_import_w: f64, steuve_w: f64) -> f64 {
        let bp = to_number(st.battery_power_w.as_ref());
        let discharge = if bp.is_finite() { (-bp).max(0.0) } else { 0.0 };
        let house = grid_import_w - steuve_w + discharge;
        let need_sum: f64 = consumers.iter().filter(|x| !x.is_storage()).map(|x| x.need_w.unwrap_or(x.max_w)).sum();
        let w = need_sum - (limit_w - reserved_w) + house;
        if w > 0.0 { (w / SHARE_STEP_W).ceil() * SHARE_STEP_W } else { 0.0 }
    }

    fn request_assist(&mut self, env: &mut dyn P14aEnv, cover_w: f64, until: Value) {
        if !env.has(Cap::BatteryAssist) {
            return;
        }
        self.assist_requested_w = cover_w;
        if cover_w == 0.0 && self.assist_acked_w == Some(0.0) && !self.assist_inflight && self.assist_queued.is_none() {
            return;
        }
        if self.assist_inflight {
            let same = Some(cover_w) == self.assist_inflight_w && strict_eq(Some(&until), Some(&self.assist_inflight_until));
            self.assist_queued = if same { None } else { Some((cover_w, until)) };
            return;
        }
        self.send_assist(env, cover_w, until);
    }

    fn send_assist(&mut self, env: &mut dyn P14aEnv, cover_w: f64, until: Value) {
        match env.assist_request(cover_w, &until) {
            AssistCall::Threw(e) => self.assist_finish(env, Some(json!({"ok": false, "reason": e})), cover_w),
            AssistCall::Pending => {
                self.assist_inflight = true;
                self.assist_inflight_w = Some(cover_w);
                self.assist_inflight_until = until;
            }
            AssistCall::Sync(r) => self.assist_finish(env, r, cover_w),
        }
    }

    fn assist_finish(&mut self, env: &mut dyn P14aEnv, r: Option<Value>, cover_w: f64) {
        self.assist_reply = r.filter(|v| truthy(Some(v)));
        self.assist_acked_w = if prop(self.assist_reply.as_ref(), "ok") == Some(&Value::Bool(true)) { Some(cover_w) } else { None };
        self.assist_inflight = false;
        self.assist_inflight_w = None;
        self.assist_inflight_until = Value::Null;
        if let Some((w, until)) = self.assist_queued.take() {
            self.request_assist(env, w, until);
        }
    }

    /// Die Akku-Hilfe hat geantwortet (Promise erledigt; Ablehnung als `{ok:false, reason}`).
    pub fn assist_done(&mut self, env: &mut dyn P14aEnv, reply: Option<Value>) {
        let w = self.assist_inflight_w.unwrap_or(f64::NAN);
        self.assist_finish(env, reply, w);
    }

    /// `limitsChanged()` der Brücke schlug fehl.
    pub fn limits_error(&mut self, env: &mut dyn P14aEnv, message: &str) {
        env.log("paragraph14a_wallbox_error", json!({"error": message}), Some("warn"));
    }

    /// Wallbox-Takt nach einer kleineren Grenze (Node `bridge.tick()` im Mikrotask).
    pub fn bridge_tick(&mut self, env: &mut dyn P14aEnv) {
        self.pending_ticks = self.pending_ticks.saturating_sub(1);
        if env.has(Cap::BridgeTick) {
            env.bridge_tick();
        }
    }

    /// Nach der Quittung gleich neu aufteilen, nicht erst im nächsten Takt.
    pub fn after_tick(&mut self, env: &mut dyn P14aEnv) {
        if !self.timer.is_null() && self.wallbox_hold_active {
            self.update(env);
        }
    }

    /// Ein Durchlauf (Node `update()`).
    pub fn update(&mut self, env: &mut dyn P14aEnv) {
        let c = Self::cfg_now(env);
        if self.first_update_at.is_none() {
            self.first_update_at = Some(env.now());
        }
        self.sync_relay_subscription(env, &c);
        let list = Self::devices(env);
        let pmin_devs = Self::for_pmin(env, &list);
        let pmin = compute_pmin14a(&pmin_devs);
        let st = env.state();
        let eebus_w = is_num(st.eebus_limit_w.as_ref());
        let relay_w = if self.relay_active(env, &c) { Some(P14A_MIN_W.max(pmin.pmin_w)) } else { None };
        let (source, limit_w) = match (eebus_w, relay_w) {
            (Some(e), Some(r)) if r < e => (Some("relay"), Some(r)),
            (Some(e), _) => (Some("eebus"), Some(e)),
            (None, Some(r)) => (Some("relay"), Some(r)),
            (None, None) => (None, None),
        };
        let lim = Limit { source, limit_w, eebus_w, relay_w, active: limit_w.is_some(), suspended: st.writes_paused };
        let until = st.eebus_limit_until.clone().filter(|v| !v.is_null()).unwrap_or(Value::Null);
        let al = self.allocate(env, &st, &list, &c, &lim, &until);
        let accepted = (self.assist_requested_w > 0.0
            && self.assist_acked_w == Some(self.assist_requested_w)
            && prop(self.assist_reply.as_ref(), "ok") == Some(&Value::Bool(true)))
        .then(|| to_number(prop(self.assist_reply.as_ref(), "acceptedW")))
        .filter(|f| f.is_finite());
        let assist = json!({"neededW": n(al.assist_needed), "requestedW": n(self.assist_requested_w), "acceptedW": on(accepted),
                            "reason": al.assist_reason});
        self.last_shares = al.shares.clone();
        let mut need_by_id = Map::new();
        for x in al.consumers.iter().filter(|x| x.need_w.is_some()) {
            need_by_id.insert(x.id.clone(), n(x.need_w.unwrap_or(0.0)));
        }

        let below_pmin = lim.active && pmin.pmin_w > 0.0 && limit_w.is_some_and(|l| l < pmin.pmin_w);
        self.log_limit_change(env, &lim, &pmin, below_pmin, &al);
        let (battery_grid_w, wallbox_cap_w) = self.publish_ui(&c, &lim, &pmin, below_pmin, &list, &al, &need_by_id, assist);
        env.set_ctrl(battery_grid_w, wallbox_cap_w.clone());
        self.wallbox_hold_active = al.wallbox_hold.is_some();
        self.log_wallbox_hold(env, al.wallbox_hold.as_ref());
        self.log_consumer_hold(env, al.consumer_hold.as_ref(), &al.shares);
        let cap_now = wallbox_cap_w.as_f64();
        if let Some(cn) = cap_now
            && self.last_wallbox_cap_w.is_none_or(|l| cn < l)
        {
            self.pending_ticks += 1;
        }
        self.last_wallbox_cap_w = cap_now;
        if lim.suspended {
            return;
        }
        Self::apply_caps(env, &list, lim.active, &al.shares, &until);
    }

    /// Wallbox, Speicher und Verbraucher auf das Budget aufteilen (Akku-Hilfe anfordern, Haltewerte der Wallbox und
    /// Mehrverbrauch einrechnen). Ohne Grenze oder bei pausiertem Schreiben Merker zurücksetzen und eine bestehende
    /// Akku-Hilfe zurücknehmen (`request_assist` mit 0 W).
    fn allocate(&mut self, env: &mut dyn P14aEnv, st: &P14aState, list: &[Dev], c: &P14aConfig, lim: &Limit, until: &Value) -> Allocation {
        if let (Some(limit_w), false) = (lim.limit_w, lim.suspended) {
            return self.allocate_limited(env, st, list, c, limit_w, until);
        }
        self.held_need.clear();
        self.over_on.clear();
        self.request_assist(env, 0.0, Value::Null);
        Allocation { assist_reason: (lim.suspended && lim.active).then_some("not_halt"), ..Allocation::default() }
    }

    /// `allocate` mit aktiver Grenze `limit_w`.
    fn allocate_limited(
        &mut self,
        env: &mut dyn P14aEnv,
        st: &P14aState,
        list: &[Dev],
        c: &P14aConfig,
        limit_w: f64,
        until: &Value,
    ) -> Allocation {
        let controllable: Vec<Dev> = list.iter().filter(|d| d.controllable).cloned().collect();
        let steuve_w: f64 = controllable.iter().map(|d| d.current_w).sum();
        let now = env.now();
        let cfg = env.cfg();
        let grid_import_w = meter_import_w(st, &cfg, now);
        let b = budget_w(&BudgetInput { limit_w, grid_import_w, steuve_w, use_pv_surplus: c.use_pv_surplus });
        let budget = Some(b);
        let mut free = b;
        let mut reserved = Map::new();
        for d in list.iter().filter(|x| !x.controllable && x.reserve_w.is_some_and(|r| r > 0.0)) {
            let r = js_min(free, d.reserve_w.unwrap_or(0.0));
            free -= set_f(&mut reserved, &d.key(), r);
        }
        let consumers = self.consumers_for(env, &controllable, c);
        let provider = env.has(Cap::BatteryAssist);
        let reserved_w = sum(&reserved);
        let assist_needed = match grid_import_w {
            Some(g) if g.is_finite() => Self::assist_needed_w(st, &consumers, limit_w, reserved_w, g, steuve_w),
            _ => 0.0,
        };
        let assist_reason = if !c.battery_assist {
            Some("off")
        } else if !provider {
            Some("no_provider")
        } else if st.writes_paused {
            Some("not_halt")
        } else if !c.use_pv_surplus || !grid_import_w.is_some_and(f64::is_finite) {
            Some("no_measurement")
        } else {
            None
        };
        let assisting = assist_reason.is_none() && assist_needed > 0.0;
        self.request_assist(env, if assist_reason.is_none() { assist_needed } else { 0.0 }, until.clone());
        let alloc_consumers: Vec<ConsumerX> =
            if assisting { consumers.iter().filter(|x| !x.is_storage()).cloned().collect() } else { consumers.clone() };
        let opts = AllocateOptions { mode: c.allocation, priority: c.priority.to_vec(), demand: c.demand_first };
        let rules: Vec<Consumer> = alloc_consumers.iter().map(ConsumerX::rules).collect();
        let mut alloc: Map<String, Value> = allocate_budget(free, &rules, &opts).into_iter().map(|(k, w)| (k, n(w))).collect();
        let (hold_extra, wallbox_hold) = self.hold_wallbox_share(env, &controllable, &alloc_consumers, &rules, &mut alloc, free, &opts);
        let mut shares = self.stable(&alloc, free - hold_extra);
        if let Some(h) = &wallbox_hold {
            let others_w: f64 = shares.iter().map(|(id, w)| if id == "wallbox" { 0.0 } else { w.as_f64().unwrap_or(f64::NAN) }).sum();
            if others_w + get_f(&shares, "wallbox").unwrap_or(0.0).max(h.hold_w) > free {
                let ids: Vec<String> = shares.keys().cloned().collect();
                for id in ids {
                    set_f(&mut shares, &id, (get_f(&alloc, &id).unwrap_or(0.0) / SHARE_STEP_W).floor() * SHARE_STEP_W);
                }
            }
        }
        let consumer_hold = self.cut_consumer_overdraw(env, &controllable, &mut shares, free);
        if assisting {
            for x in consumers.iter().filter(|x| x.is_storage()) {
                assign(&mut shares, &x.id, n(0.0));
            }
        }
        if list.iter().any(|d| d.is("wallbox") && d.unreachable) {
            shares.insert("wallbox".into(), n(0.0));
        }
        Allocation { budget, shares, wallbox_hold, consumer_hold, consumers, reserved, assist_needed, assist_reason }
    }

    /// Hält die Wallbox mehr, als ihr Anteil hergibt, zählt der Mehrbedarf gegen die anderen Verbraucher: deren Anteile
    /// werden auf das Budget ohne Haltewert gedeckelt. Liefert den Mehrbedarf und den Halte-Befund.
    #[allow(clippy::too_many_arguments)]
    fn hold_wallbox_share(
        &mut self,
        env: &mut dyn P14aEnv,
        controllable: &[Dev],
        alloc_consumers: &[ConsumerX],
        rules: &[Consumer],
        alloc: &mut Map<String, Value>,
        free: f64,
        opts: &AllocateOptions,
    ) -> (f64, Option<WallboxHold>) {
        let mut hold_extra = 0.0;
        let mut wallbox_hold = None;
        if let Some(wb) = controllable.iter().find(|d| d.is("wallbox"))
            && alloc_consumers.iter().any(|x| x.id == "wallbox")
        {
            let hold_w = self.wallbox_hold_w(env, wb);
            let wb_share = (get_f(alloc, "wallbox").unwrap_or(0.0) / SHARE_STEP_W).floor() * SHARE_STEP_W;
            hold_extra = (hold_w - wb_share).max(0.0);
            if hold_extra > 0.0 {
                let others: Vec<Consumer> = rules.iter().filter(|x| x.id != "wallbox").cloned().collect();
                let rest: Map<String, Value> =
                    allocate_budget((free - hold_w).max(0.0), &others, opts).into_iter().map(|(k, w)| (k, n(w))).collect();
                for x in &others {
                    let v = js_min(get_f(alloc, &x.id).unwrap_or(0.0), get_f(&rest, &x.id).unwrap_or(0.0));
                    set_f(alloc, &x.id, v);
                }
            }
            wallbox_hold = (hold_extra > 0.0).then_some(WallboxHold { hold_w, share_w: wb_share, reason: self.hold_reason });
        }
        (hold_extra, wallbox_hold)
    }

    /// Verbraucher, die trotz Anteil mehr ziehen (Mehrverbrauch): ihr Ist als Haltewert melden und den Überschuss über
    /// das Budget bei den anderen kürzen. Liefert die Haltewerte (`None` ohne Mehrverbrauch).
    fn cut_consumer_overdraw(
        &mut self,
        env: &mut dyn P14aEnv,
        controllable: &[Dev],
        shares: &mut Map<String, Value>,
        free: f64,
    ) -> Option<Map<String, Value>> {
        let mut consumer_hold: Option<Map<String, Value>> = None;
        let mut over_w = 0.0;
        for d in controllable {
            if d.is("wallbox") || d.kind.as_str() == Some("speicher") {
                continue;
            }
            let share = get_f(shares, &d.key()).unwrap_or(0.0);
            let over = self.consumer_over_w(env, d, share);
            if over > 0.0 {
                over_w += over;
                set_f(consumer_hold.get_or_insert_with(Map::new), &d.key(), share + over);
            }
        }
        self.over_on.retain(|(id, _)| controllable.iter().any(|d| d.key() == *id));
        if over_w > 0.0 {
            let mut excess = shares.values().map(|w| w.as_f64().filter(|f| !f.is_nan()).unwrap_or(0.0)).sum::<f64>() + over_w - free;
            let held = consumer_hold.clone().unwrap_or_default();
            let mut cut = |shares: &mut Map<String, Value>, id: &str, max_cut: f64| {
                if excess <= 0.0 || max_cut <= 0.0 {
                    return;
                }
                let cur = get_f(shares, id).unwrap_or(0.0);
                let c = cur.min(max_cut).min((excess / SHARE_STEP_W).ceil() * SHARE_STEP_W);
                set_f(shares, id, cur - c);
                excess -= c;
            };
            let ids: Vec<String> = shares.keys().filter(|id| !held.contains_key(*id)).cloned().collect();
            for id in &ids {
                let m = get_f(shares, id).unwrap_or(0.0) - get_f(&self.last_shares, id).unwrap_or(0.0);
                cut(shares, id, m);
            }
            if ids.iter().any(|i| i == "wallbox") {
                cut(shares, "wallbox", f64::INFINITY);
            }
            for id in &ids {
                cut(shares, id, f64::INFINITY);
            }
        } else if consumer_hold.is_none() {
            self.over_on.clear();
        }
        consumer_hold
    }

    /// Übergang zwischen begrenzt, ausgesetzt (Not-Halt) und frei einmal ins Protokoll (Schlüssel aus Quelle, Grenze und
    /// Aussetzen), dazu die Unterschreitung von Pmin,14a.
    fn log_limit_change(&mut self, env: &mut dyn P14aEnv, lim: &Limit, pmin: &Pmin14a, below_pmin: bool, al: &Allocation) {
        let (active, source, limit_w, suspended) = (lim.active, lim.source, lim.limit_w, lim.suspended);
        let key = format!(
            "{}{}",
            match (active, source, limit_w) {
                (true, Some(s), Some(l)) => format!("{s}:{}", number_to_string(l)),
                _ => "off".into(),
            },
            if suspended { ":not_halt" } else { "" }
        );
        if self.last_active_key.as_deref() != Some(key.as_str()) {
            self.last_active_key = Some(key);
            if suspended {
                env.log("paragraph14a_suspended_nothalt", json!({"source": source, "limitW": on(limit_w)}), Some("warn"));
            } else if active {
                env.log(
                    "paragraph14a_limited",
                    json!({"source": source, "limitW": on(limit_w), "pminW": n(pmin.pmin_w), "budgetW": on(al.budget),
                           "shares": Value::Object(al.shares.clone())}),
                    None,
                );
            } else {
                env.log("paragraph14a_released", json!({}), None);
            }
            if below_pmin {
                env.log(
                    "paragraph14a_below_minimum",
                    json!({"source": source, "limitW": on(limit_w), "pminW": n(pmin.pmin_w)}),
                    Some("warn"),
                );
            }
        }
    }

    /// Anzeige-Zustand (`ui`) fortschreiben. Liefert die Akku- und Wallbox-Netzgrenze für `set_ctrl`.
    #[allow(clippy::too_many_arguments)]
    fn publish_ui(
        &mut self,
        c: &P14aConfig,
        lim: &Limit,
        pmin: &Pmin14a,
        below_pmin: bool,
        list: &[Dev],
        al: &Allocation,
        need_by_id: &Map<String, Value>,
        assist: Value,
    ) -> (Value, Value) {
        let (active, suspended) = (lim.active, lim.suspended);
        let devices: Vec<Value> = list
            .iter()
            .map(|d| {
                let mut m = Map::new();
                if let Some(id) = &d.id {
                    m.insert("id".into(), id.clone());
                }
                m.insert("name".into(), d.name.clone());
                m.insert("kind".into(), d.kind.clone());
                m.insert("powerW".into(), d.power_w.clone());
                m.insert("control".into(), d.control.clone());
                m.insert("controllable".into(), Value::Bool(d.controllable));
                m.insert("source".into(), json!(d.source));
                m.insert("unreachable".into(), Value::Bool(d.unreachable));
                m.insert("currentW".into(), if d.controllable { on(d.measured_w) } else { Value::Null });
                m.insert("needW".into(), need_by_id.get(&d.key()).cloned().unwrap_or(Value::Null));
                m.insert("reservedW".into(), al.reserved.get(&d.key()).cloned().unwrap_or(Value::Null));
                Value::Object(m)
            })
            .collect();
        let battery_grid_w = if active && !suspended { al.shares.get("speicher").cloned().unwrap_or(n(0.0)) } else { Value::Null };
        let wallbox_cap_w = if active && !suspended { al.shares.get("wallbox").cloned().unwrap_or(Value::Null) } else { Value::Null };
        let u = &mut self.ui;
        u.insert("active".into(), Value::Bool(active));
        u.insert("suspended".into(), if suspended { json!("not_halt") } else { Value::Null });
        u.insert("limitW".into(), on(lim.limit_w));
        u.insert("source".into(), json!(lim.source));
        u.insert("belowPmin".into(), Value::Bool(below_pmin));
        u.insert("sources".into(), json!({"eebus": on(lim.eebus_w), "relay": on(lim.relay_w)}));
        u.insert("pminW".into(), n(pmin.pmin_w));
        u.insert("n".into(), n(pmin.n as f64));
        u.insert("gzf".into(), n(pmin.gzf));
        u.insert("formula".into(), json!(pmin.formula.as_str()));
        u.insert("devices".into(), Value::Array(devices));
        u.insert("ignored".into(), ignored_json(pmin));
        u.insert("budgetW".into(), on(al.budget));
        u.insert("shares".into(), Value::Object(al.shares.clone()));
        u.insert("reserved".into(), Value::Object(al.reserved.clone()));
        u.insert("batteryAssist".into(), assist);
        u.insert("batteryGridW".into(), battery_grid_w.clone());
        u.insert("wallboxCapW".into(), wallbox_cap_w.clone());
        u.insert("wallboxHoldW".into(), al.wallbox_hold.as_ref().map_or(Value::Null, |h| n(h.hold_w)));
        u.insert("wallboxHoldReason".into(), json!(al.wallbox_hold.as_ref().and_then(|h| h.reason)));
        u.insert("consumerHoldW".into(), al.consumer_hold.clone().map_or(Value::Null, Value::Object));
        u.insert(
            "relay".into(),
            json!({"enabled": c.relay.enabled, "topic": c.relay.topic, "level": level_json(self.relay.level), "at": on(self.relay.at),
                   "activeWhen": c.relay.active_when.as_str(), "restored": self.relay.restored,
                   "restoredExpired": self.relay.restored_expired}),
        );
        (battery_grid_w, wallbox_cap_w)
    }

    /// Wallbox-Halten: nach `HOLD_LOG_AFTER_MS` (oder bei neuem Grund) einmal warnen, beim Ende einmal melden.
    fn log_wallbox_hold(&mut self, env: &mut dyn P14aEnv, wallbox_hold: Option<&WallboxHold>) {
        if let Some(h) = wallbox_hold {
            if self.hold_since.is_none() {
                self.hold_since = Some(env.now());
            }
            let due = if self.hold_logged {
                self.hold_logged_reason != h.reason
            } else {
                env.now() - self.hold_since.unwrap_or(f64::NAN) >= HOLD_LOG_AFTER_MS
            };
            if due {
                self.hold_logged = true;
                self.hold_logged_reason = h.reason;
                env.log(
                    "paragraph14a_wallbox_hold",
                    json!({"shareW": n(h.share_w), "holdW": n(h.hold_w), "reason": h.reason}),
                    Some("warn"),
                );
            }
        } else {
            if self.hold_logged {
                env.log("paragraph14a_wallbox_hold_end", json!({}), None);
            }
            self.hold_since = None;
            self.hold_logged = false;
        }
    }

    /// Mehrverbrauch von Verbrauchern: nach `HOLD_LOG_AFTER_MS` einmal warnen, beim Ende einmal melden.
    fn log_consumer_hold(&mut self, env: &mut dyn P14aEnv, consumer_hold: Option<&Map<String, Value>>, shares: &Map<String, Value>) {
        if let Some(ch) = consumer_hold {
            if self.consumer_hold_since.is_none() {
                self.consumer_hold_since = Some(env.now());
            }
            if !self.consumer_hold_logged && env.now() - self.consumer_hold_since.unwrap_or(f64::NAN) >= HOLD_LOG_AFTER_MS {
                self.consumer_hold_logged = true;
                env.log("paragraph14a_consumer_hold", json!({"drawW": ch, "shares": shares}), Some("warn"));
            }
        } else {
            if self.consumer_hold_logged {
                env.log("paragraph14a_consumer_hold_end", json!({}), None);
            }
            self.consumer_hold_since = None;
            self.consumer_hold_logged = false;
        }
    }

    /// Anteile an EEBUS-Geräte und die Haupt-Wallbox weitergeben (zusammengeführt mit den Netzanschluss-Grenzen) und die
    /// Wallbox-Brücke auf neue Grenzen hinweisen.
    fn apply_caps(env: &mut dyn P14aEnv, list: &[Dev], active: bool, shares: &Map<String, Value>, until: &Value) {
        let mut eebus_shares = Map::new();
        for d in list.iter().filter(|d| d.source == "eebus" && !d.unreachable) {
            let v = if active { shares.get(&d.key()).cloned().unwrap_or(n(0.0)) } else { Value::Null };
            assign(&mut eebus_shares, &d.key(), v);
        }
        if let Some(wb) = list.iter().find(|d| d.is("wallbox") && d.lpc_id.is_some()) {
            let lpc = key_of(wb.lpc_id.as_ref().unwrap_or(&None));
            let v = if active { shares.get("wallbox").cloned().unwrap_or(n(0.0)) } else { Value::Null };
            assign(&mut eebus_shares, &lpc, v);
        }
        let gc_caps = if env.has(Cap::GridConnectionCaps) { env.grid_connection_caps() } else { None }.filter(|v| truthy(Some(v)));
        let eebus_v = Value::Object(eebus_shares);
        let merged: Map<String, Value> =
            merge_device_caps([Some(&eebus_v), gc_caps.as_ref()]).into_iter().map(|(k, w)| (k, on(w))).collect();
        let mut until_by_id = Map::new();
        if let Some(Value::Object(g)) = &gc_caps {
            for (id, w) in g {
                if !w.is_null() && w.is_number() && merged.get(id).and_then(Value::as_f64) == w.as_f64() {
                    assign(&mut until_by_id, id, Value::Null);
                }
            }
        }
        if env.has(Cap::EebusApply) {
            env.eebus_apply(&merged, until, &until_by_id);
        }
        if env.has(Cap::BridgeLimitsChanged) {
            env.bridge_limits_changed();
        }
    }

    pub fn start(&mut self, env: &mut dyn P14aEnv) {
        if truthy(Some(&self.timer)) {
            return;
        }
        self.update(env);
        self.timer = env.set_interval(TICK_MS);
    }

    pub fn stop(&mut self, env: &mut dyn P14aEnv) {
        if truthy(Some(&self.timer)) {
            let t = self.timer.clone();
            env.clear_interval(&t);
        }
        self.timer = Value::Null;
    }

    /// Ist die Vorgabe nach dem Start schon bekannt?
    pub fn limits_known(&mut self, env: &mut dyn P14aEnv) -> bool {
        let Some(first) = self.first_update_at else { return false };
        let c = Self::cfg_now(env);
        if c.relay.enabled && self.relay.level.is_none() && env.now() - first < RELAY_UNKNOWN_MS {
            return false;
        }
        let known = if env.has(Cap::EebusGridLimitKnown) { env.eebus_grid_limit_known() } else { None };
        known != Some(Value::Bool(false))
    }

    /// Mindestleistung der aktuellen Geräteliste (für den Failsafe-Vorgabewert).
    pub fn pmin_w(&mut self, env: &mut dyn P14aEnv) -> f64 {
        let list = Self::devices(env);
        let devs = Self::for_pmin(env, &list);
        compute_pmin14a(&devs).pmin_w
    }

    /// Kurzfassung für Leitstand und Installateurportal (`/api/p14a/status`).
    pub fn summary(&mut self, env: &mut dyn P14aEnv) -> Value {
        let u = &self.ui;
        let g = |k: &str| u.get(k).cloned().unwrap_or(Value::Null);
        let c1 = Self::cfg_now(env);
        let allocation = c1.allocation.as_str();
        let c2 = Self::cfg_now(env);
        let issues = if env.has(Cap::EebusIssues) { env.eebus_issues() } else { None }.filter(|v| truthy(Some(v))).unwrap_or(json!([]));
        json!({
            "active": g("active"), "suspended": g("suspended"), "limitW": g("limitW"), "source": g("source"),
            "belowPmin": g("belowPmin"), "pminW": g("pminW"), "n": g("n"), "gzf": g("gzf"), "formula": g("formula"),
            "allocation": allocation, "demandFirst": c2.demand_first, "budgetW": g("budgetW"), "shares": g("shares"),
            "reserved": g("reserved"), "wallboxHoldW": g("wallboxHoldW"), "wallboxHoldReason": g("wallboxHoldReason"),
            "consumerHoldW": g("consumerHoldW"), "batteryAssist": g("batteryAssist"), "issues": issues,
            "devices": g("devices"), "relay": g("relay"),
        })
    }
}

fn ignored_json(p: &Pmin14a) -> Value {
    Value::Array(
        p.ignored
            .iter()
            .map(|i| {
                let mut m = Map::new();
                if let Some(id) = &i.id {
                    m.insert("id".into(), id.clone());
                }
                m.insert("reason".into(), json!(i.reason.as_str()));
                Value::Object(m)
            })
            .collect(),
    )
}

/// `Math.round` wie JS (halbe nach oben).
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `Math.min` wie JS (NaN gewinnt).
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

use dvhub_types::js::nan_to_zero as or0;

/// `d.name || 'EEBUS-Gerät'`
fn name_or(v: Option<&Value>) -> Value {
    if truthy(v) { v.cloned().unwrap_or(Value::Null) } else { json!("EEBUS-Gerät") }
}

/// `for (const d of x || [])` über eine Liste.
fn iter_list(v: Option<&Value>) -> impl Iterator<Item = &Value> {
    v.and_then(Value::as_array).into_iter().flatten()
}

/// Netzbezug am Anschlusspunkt, nur gültig und frisch (Node `meterImport(state, cfg, { now, maxAgeMs: 30 s })`, A26
/// monoton aus den Marken, wenn jeder beteiligte Stempel eine hat).
fn meter_import_w(st: &P14aState, cfg: &Value, now: f64) -> Option<f64> {
    let m = st.meter.as_ref();
    let z = |k: &str| {
        let v = to_number(prop(m, k));
        if v.is_nan() { 0.0 } else { v }
    };
    let polled = z("updatedAt");
    let src = z("sourceAt");
    let at = if src > 0.0 { polled.min(src) } else { polled };
    let (mp, ms) = st.meter_mono.unwrap_or((None, None));
    let mono_polled = if polled > 0.0 { mp } else { None };
    let mono_src = if src > 0.0 { ms } else { None };
    let mono = match (at > 0.0, mono_polled) {
        (true, Some(p)) if src <= 0.0 => Some(p),
        (true, Some(p)) => mono_src.map(|s| p.max(s)),
        _ => None,
    };
    let age = (at > 0.0).then(|| js_round(mono.unwrap_or(now - at)));
    let sign = if prop(Some(cfg), "gridPositiveMeans").and_then(Value::as_str) == Some("grid_import") { 1.0 } else { -1.0 };
    let total = prop(m, "grid_total_w");
    let ok = prop(m, "ok") == Some(&Value::Bool(true));
    let fresh = ok && age.is_some_and(|a| a <= METER_MAX_AGE_MS);
    let t = match total {
        None | Some(Value::Null) => f64::NAN,
        Some(Value::String(x)) if x.is_empty() => f64::NAN,
        x => to_number(x),
    };
    (fresh && t.is_finite()).then_some(t * sign)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kleinste Umgebung: nur Uhr, Konfig, Relais-Datei und Protokoll.
    struct Fake {
        now: f64,
        cfg: Value,
        writes: Vec<String>,
        logs: Vec<String>,
    }

    impl P14aEnv for Fake {
        fn now(&mut self) -> f64 {
            self.now
        }
        fn cfg(&mut self) -> Value {
            self.cfg.clone()
        }
        fn state(&mut self) -> P14aState {
            P14aState::default()
        }
        fn has(&self, cap: Cap) -> bool {
            cap == Cap::MqttSubscribe
        }
        fn victron_wallbox_blocked(&mut self, _: &Value) -> bool {
            false
        }
        fn data_dir(&self) -> bool {
            true
        }
        fn evcc_status(&mut self) -> (Option<Value>, Option<f64>) {
            (None, None)
        }
        fn charger_status(&mut self) -> Option<Value> {
            None
        }
        fn eebus_devices(&mut self) -> Option<Value> {
            None
        }
        fn eebus_lost(&mut self) -> Option<Value> {
            None
        }
        fn eebus_apply(&mut self, _: &Map<String, Value>, _: &Value, _: &Map<String, Value>) {}
        fn eebus_issues(&mut self) -> Option<Value> {
            None
        }
        fn eebus_grid_limit_known(&mut self) -> Option<Value> {
            None
        }
        fn bridge_grid_cap_bound(&mut self) -> Option<Value> {
            None
        }
        fn bridge_steerable(&mut self) -> Result<Option<Value>, String> {
            Ok(None)
        }
        fn bridge_tick(&mut self) {}
        fn bridge_limits_changed(&mut self) {}
        fn assist_request(&mut self, _: f64, _: &Value) -> AssistCall {
            AssistCall::Sync(None)
        }
        fn grid_connection_caps(&mut self) -> Option<Value> {
            None
        }
        fn mqtt_subscribe(&mut self, _: &str) {}
        fn relay_read(&mut self) -> Result<String, String> {
            Err("ENOENT".into())
        }
        fn relay_write(&mut self, text: &str) -> Result<(), String> {
            self.writes.push(text.to_string());
            Ok(())
        }
        fn set_interval(&mut self, _: f64) -> Value {
            json!(1)
        }
        fn clear_interval(&mut self, _: &Value) {}
        fn log(&mut self, event: &str, _: Value, _: Option<&str>) {
            self.logs.push(event.to_string());
        }
        fn set_ctrl(&mut self, _: Value, _: Value) {}
    }

    /// Node: „wiederholte gleiche Relais-Meldungen höchstens alle 10 min speichern“ – die Spur hat keinen
    /// Fall zwischen 5 und 10 min, darum von Hand.
    #[test]
    fn gleiche_relais_meldung_hoechstens_alle_zehn_minuten_gespeichert() {
        let mut env = Fake {
            now: 1_000_000.0,
            cfg: json!({"paragraph14a": {"relay": {"enabled": true, "topic": "box/relay"}}}),
            writes: vec![],
            logs: vec![],
        };
        let mut s = P14aService::new();
        s.update(&mut env);
        assert_eq!(s.relay_state().subscribed_topic.as_deref(), Some("box/relay"));
        let t = json!("box/relay");
        s.relay_message(&mut env, "box/relay", &t, &json!("1"));
        assert_eq!(env.writes.len(), 1, "Wechsel wird gespeichert");
        env.now += 6.0 * 60_000.0;
        s.relay_message(&mut env, "box/relay", &t, &json!("1"));
        assert_eq!(env.writes.len(), 1, "nach 6 min noch nicht");
        env.now += 4.0 * 60_000.0;
        s.relay_message(&mut env, "box/relay", &t, &json!("1"));
        assert_eq!(env.writes.len(), 2, "nach 10 min wieder");
        assert_eq!(env.writes[1], format!("{{\"topic\":\"box/relay\",\"level\":\"high\",\"at\":{}}}", env.now));
        // Abbestelltes Thema: nicht gewertet
        s.relay_message(&mut env, "anderes", &t, &json!("0"));
        assert_eq!(s.relay_state().level, Some(RelayLevel::High));
    }
}

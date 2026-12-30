//! EOS → evcc/Wallbox: reicht EOS' E-Auto-Plan an einen Ladepunkt weiter.
//!
//! Port von Node `services/optimizer/eos-evcc-bridge.js` @84694cce (Besitz `dvhub-ev`). EOS plant das Fahrzeug als zweiten
//! Speicher und liefert je Slot `evChargeFactor` (Anteil der Höchstleistung). Die Brücke übersetzt den Faktor des
//! laufenden Slots in einen Befehl an evcc oder eine direkt angebundene Wallbox (Laden mit Strom X / Stopp), setzt
//! Leistungsgrenzen (§14a, Netzanschluss) „erst senken, dann anheben“ mit Nachweis durch, führt „Sofort laden“ /
//! „Laden stoppen“ (Override), Max-Ladestand, Phasenumschaltung und Eigentum je Ziel (`ev_owned.json`).
//!
//! * Reine Exporte hier (Namen wie Node in snake_case), JSON-Objekte als `serde_json::Value` wie in Node.
//! * Adapter-Schnittstelle [`ChargerAdapter`] (Node: die Objekte aus `services/wallbox/adapters.js`), damit die Brücke
//!   nicht von `dvhub-devices` abhängt.
//! * Die Brücke selbst: [`EosEvccBridge`] mit [`BridgeDeps`] (Node `createEosEvccBridge(deps)`).

mod adapter;
mod bridge;

pub use adapter::{AdapterCaps, ChargeOpts, ChargerAdapter, LimitOpts, ModeHook, Proceed, StopOpts};
pub use bridge::{AfterTick, BridgeDeps, CarPower, EosEvccBridge, ModeCommand};

use dvhub_config::js::{num, to_js_string, to_number, trim, truthy};
use dvhub_types::js::math_round;
use dvhub_types::jsdate::{date_parse, iso};
use serde_json::{Map, Value, json};

/// Standardspannung (V).
pub const DEFAULT_VOLTAGE_V: f64 = 230.0;
/// Höchster Strom einphasig (VDE-AR-N 4100: 4,6 kVA Schieflast an 230 V).
pub const ONE_PHASE_MAX_A: f64 = 20.0;
const STOP_MODES: [&str; 3] = ["off", "pv", "minpv"];
/// Kein Treiber lädt mit weniger (IEC 61851).
pub const NORM_MIN_A: f64 = 6.0;
/// Direkte Wallbox-Typen (Node `services/wallbox/types.js` `DIRECT_WALLBOX_TYPES`).
pub const DIRECT_WALLBOX_TYPES: [&str; 23] = [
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
/// Ziel-Arten der Brücke (Node `CHARGER_TYPES = WALLBOX_TYPES`).
pub fn charger_types() -> impl Iterator<Item = &'static str> {
    std::iter::once("evcc").chain(DIRECT_WALLBOX_TYPES)
}
/// Override-Arten.
pub const OVERRIDE_KINDS: [&str; 2] = ["charge", "stop"];
/// Letzter EOS-Plan gilt so lange nach dem letzten erfolgreichen Abruf weiter.
pub const PLAN_GRACE_MS: f64 = 60.0 * 60_000.0;
/// Eine schwankende Grenze lockert die Wallbox höchstens so oft.
pub const LOOSEN_MIN_MS: f64 = 60_000.0;
/// Phasen: eigene Meldungen so lange nach dem Befehl nicht werten.
pub const EV_PHASE_SETTLE_MS: f64 = 60_000.0;
/// Phasen: zweite Abfrage frühestens so viel später (ohne Abfragezeit).
pub const EV_PHASE_CONFIRM_MS: f64 = 30_000.0;
/// Max-Ladestand: Haltebereich (Prozentpunkte).
pub const MAX_STOP_HOLD_PCT: f64 = 1.0;
/// Nach einem Fehler: Grenze nach 5 s, 10 s und danach alle 30 s erneut senden.
pub const LIMIT_RETRY_MS: [f64; 3] = [5_000.0, 10_000.0, 30_000.0];
/// Not-Halt/„Laden stoppen“ an einer gesperrten Victron-Box (Node `victron-host.js`).
pub const VICTRON_WALLBOX_BLOCKED_TEXT: &str = "Die Victron-Wallbox lässt sich mit diesem Wechselrichter nicht steuern – dafür muss als Hersteller Victron eingestellt sein. DVhub gibt ihr nichts vor, auch keine Leistungsgrenze. Die letzte Vorgabe kann dort noch gelten: Die Box lädt dann vielleicht weiter oder bleibt gedrosselt oder gestoppt. Bitte direkt an der Wallbox prüfen und umstellen.";
/// Not-Halt und „Laden stoppen“: nichts gesendet, also kein Erfolg.
pub const VICTRON_WALLBOX_UNTOUCHED_TEXT: &str = "DVhub kann die Victron-Wallbox mit diesem Wechselrichter nicht steuern und hat sie nicht angesprochen. Bitte direkt an der Wallbox prüfen und umstellen.";
/// Node `STEP_ABORTED` (`services/wallbox/steps.js`).
pub fn step_aborted() -> Value {
    json!({"ok": false, "aborted": true, "error": "abgebrochen (Not-Halt oder strengere Grenze)"})
}

/// Einstellungen der Brücke (Node `resolveEvccBridgeConfig` → `bc`).
#[derive(Debug, Clone, PartialEq)]
pub struct BridgeConfig {
    pub enabled: bool,
    pub loadpoint: f64,
    pub phases: f64,
    pub voltage_v: f64,
    pub min_current_a: f64,
    pub max_current_a: f64,
    pub one_phase_max_a: f64,
    pub max_charge_w: f64,
    pub stop_mode: String,
    pub phase_switch: bool,
    pub charger: String,
}

impl BridgeConfig {
    /// Node-Form (Schlüssel und Reihenfolge wie `resolveEvccBridgeConfig`).
    pub fn to_value(&self) -> Value {
        json!({
            "enabled": self.enabled, "loadpoint": num(self.loadpoint), "phases": num(self.phases), "voltageV": num(self.voltage_v),
            "minCurrentA": num(self.min_current_a), "maxCurrentA": num(self.max_current_a), "onePhaseMaxA": num(self.one_phase_max_a),
            "maxChargeW": num(self.max_charge_w), "stopMode": self.stop_mode, "phaseSwitch": self.phase_switch, "charger": self.charger,
        })
    }
    /// Aus einem (Teil-)Objekt wie in Node (`Number(bc.x)`; fehlend → NaN).
    pub fn from_value(v: &Value) -> Self {
        let n = |k: &str| to_number(v.get(k));
        Self {
            enabled: v.get("enabled") == Some(&Value::Bool(true)),
            loadpoint: n("loadpoint"),
            phases: n("phases"),
            voltage_v: n("voltageV"),
            min_current_a: n("minCurrentA"),
            max_current_a: n("maxCurrentA"),
            one_phase_max_a: n("onePhaseMaxA"),
            max_charge_w: n("maxChargeW"),
            stop_mode: v.get("stopMode").and_then(Value::as_str).unwrap_or("").to_string(),
            phase_switch: v.get("phaseSwitch") == Some(&Value::Bool(true)),
            charger: v.get("charger").and_then(Value::as_str).unwrap_or("").to_string(),
        }
    }
    /// Kopie mit anderem Ziel (`{...bc, charger, loadpoint}`).
    pub fn with_target(&self, charger: &str, loadpoint: f64) -> Self {
        Self { charger: charger.to_string(), loadpoint, ..self.clone() }
    }
    /// Kopie mit anderem Stopp-Modus (`{...bc, stopMode}`).
    pub fn with_stop_mode(&self, mode: &str) -> Self {
        Self { stop_mode: mode.to_string(), ..self.clone() }
    }
}

/// Nennleistungen meinen ganze Ampere: knapp (< 0,1 A) unter einer ganzen Zahl gilt die ganze Zahl.
pub fn snap_to_whole_amps(amps: f64) -> f64 {
    let up = amps.ceil();
    if up - amps < 0.1 { up } else { amps }
}

fn pos_or(v: Option<&Value>, d: f64) -> f64 {
    let x = to_number(v);
    if x.is_finite() && x > 0.0 { x } else { d }
}

/// Einstellungen der Brücke aus der Config, mit Standardwerten.
pub fn resolve_evcc_bridge_config(cfg: &Value) -> BridgeConfig {
    let opt = cfg.get("optimizer").filter(|o| truthy(Some(o)));
    let o = |k: &str| opt.and_then(|x| x.get(k));
    let phases = if to_number(o("evPhases")) == 1.0 { 1.0 } else { 3.0 };
    let min_current_a = pos_or(o("evMinCurrentA"), 6.0);
    let one_phase_max_a = ONE_PHASE_MAX_A.min(pos_or(o("evOnePhaseMaxCurrentA"), ONE_PHASE_MAX_A));
    let max_charge_w = if phases == 1.0 {
        pos_or(o("evMaxChargeW"), 5000.0).min(one_phase_max_a * DEFAULT_VOLTAGE_V)
    } else {
        pos_or(o("evMaxChargeW"), 5000.0)
    };
    let amps_from_w = snap_to_whole_amps(max_charge_w / (DEFAULT_VOLTAGE_V * phases));
    let lp = to_number(o("evEvccLoadpoint"));
    let wb_type = cfg.get("wallbox").and_then(|w| w.get("type")).and_then(Value::as_str);
    let charger = wb_type.filter(|t| charger_types().any(|c| c == *t)).unwrap_or("evcc");
    // Nur evcc und go-e haben einen eigenen Modus. Bei allen anderen hieße „freigeben“ weiterladen statt stoppen, und das Feld
    // ist dort ausgeblendet: Ein Rest aus evcc-Zeiten zählt nicht.
    let stop =
        o("evStopMode").and_then(Value::as_str).filter(|m| STOP_MODES.contains(m) && matches!(charger, "evcc" | "goe")).unwrap_or("off");
    BridgeConfig {
        enabled: o("eosOptimizeEv") == Some(&Value::Bool(true)) && o("evEvccControl") == Some(&Value::Bool(true)),
        loadpoint: if lp.is_finite() && lp.fract() == 0.0 && lp >= 1.0 { lp } else { 1.0 },
        phases,
        voltage_v: DEFAULT_VOLTAGE_V,
        min_current_a,
        max_current_a: if phases == 1.0 { one_phase_max_a.min(min_current_a.max(amps_from_w)) } else { min_current_a.max(amps_from_w) },
        one_phase_max_a,
        max_charge_w,
        stop_mode: stop.to_string(),
        phase_switch: phases == 3.0 && o("evPhaseSwitch") != Some(&Value::Bool(false)),
        charger: charger.to_string(),
    }
}

/// Höchste Ladeleistung, die DVhub dem Auto gibt (einphasig höchstens die Schieflast-Grenze).
pub fn effective_ev_max_charge_w(cfg: &Value) -> f64 {
    resolve_evcc_bridge_config(cfg).max_charge_w
}

fn round2(v: f64) -> f64 {
    math_round(v * 100.0) / 100.0
}

/// Ladestufen fürs Auto in EOS (Anteile der max. Ladeleistung). `args` wie Node
/// `{ maxChargeW, minCurrentA = 6, maxCurrentA = 16, phases = 3, onePhase = false, onePhaseMaxA = 20, voltageV = 230 }`.
pub fn ev_charge_rates(args: &Value) -> Vec<f64> {
    // Vorgaben gelten nur für `undefined` (Destrukturierung).
    let dflt = |k: &str, d: Value| args.get(k).cloned().unwrap_or(d);
    let max_w = {
        let x = to_number(args.get("maxChargeW"));
        if x > 0.0 { x } else { 5000.0 }
    };
    let min_a = {
        let x = to_number(Some(&dflt("minCurrentA", json!(6))));
        if x > 0.0 { x } else { 6.0 }
    };
    let ph = if to_number(Some(&dflt("phases", json!(3)))) == 1.0 { 1.0 } else { 3.0 };
    let one_max_a = ONE_PHASE_MAX_A.min({
        let x = to_number(Some(&dflt("onePhaseMaxA", json!(ONE_PHASE_MAX_A))));
        if x > 0.0 { x } else { ONE_PHASE_MAX_A }
    });
    let voltage = to_number(Some(&dflt("voltageV", json!(DEFAULT_VOLTAGE_V))));
    let max_current_a = to_number(Some(&dflt("maxCurrentA", json!(16))));
    let one_phase = truthy(args.get("onePhase"));
    let min_w = min_a * voltage * ph;
    let top_w = if ph == 1.0 { one_max_a * voltage } else { f64::INFINITY };
    let top_rate = if top_w < max_w { (top_w / max_w * 100.0 + 1e-9).floor() / 100.0 } else { 1.0 };
    let mut out: Vec<f64> = vec![0.0];
    let add = |x: f64, out: &mut Vec<f64>| {
        if !out.contains(&x) {
            out.push(x);
        }
    };
    for k in 1..=10 {
        let kf = f64::from(k);
        if kf / 10.0 * max_w >= min_w - 1e-6 && kf / 10.0 * max_w <= top_w + 1e-6 {
            add(round2(kf / 10.0), &mut out);
        }
    }
    if ph == 1.0 && top_w < max_w && top_w >= min_w - 1e-6 {
        add(top_rate, &mut out);
    }
    if one_phase && ph == 3.0 && min_a <= one_max_a {
        let lo = (min_a * voltage / max_w * 100.0 - 1e-9).ceil() / 100.0;
        let hi = ((max_current_a.min(one_max_a) * voltage).min(min_w - 1.0) / max_w * 100.0 + 1e-9).floor() / 100.0;
        if hi >= lo {
            add(lo, &mut out);
            let mut r = (lo * 20.0 + 1e-9).ceil() / 20.0;
            while r < hi - 1e-9 {
                add(round2(r), &mut out);
                r += 0.05;
            }
            add(hi, &mut out);
        }
    }
    if out.len() == 1 && !(ph == 1.0 && top_w < min_w - 1e-6) {
        add(if ph == 1.0 { top_rate } else { 1.0 }, &mut out);
    }
    out.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// Kann der eingestellte Ladepunkt gerade einphasig laden? (evcc: `phases1p3p`)
pub fn one_phase_charging_available(cfg: &Value, loadpoints: &[Value]) -> bool {
    let bc = resolve_evcc_bridge_config(cfg);
    if !bc.phase_switch || bc.charger != "evcc" || bc.min_current_a > bc.one_phase_max_a {
        return false;
    }
    loadpoints.iter().find(|l| to_number(l.get("id")) == bc.loadpoint).is_some_and(|lp| lp.get("phases1p3p") == Some(&Value::Bool(true)))
}

/// Ladeleistung → Ladestrom je Phase (mindestens der Mindeststrom, einphasig nie über die Schieflast-Grenze).
pub fn power_to_current_a(power_w: f64, bc: &BridgeConfig) -> f64 {
    let raw = snap_to_whole_amps(power_w / (bc.voltage_v * bc.phases));
    let one_max_a = if bc.one_phase_max_a > 0.0 { ONE_PHASE_MAX_A.min(bc.one_phase_max_a) } else { ONE_PHASE_MAX_A };
    let max_a = if bc.phases == 1.0 { js_min(bc.max_current_a, one_max_a) } else { bc.max_current_a };
    let clamped = js_min(max_a, js_max(bc.min_current_a, raw));
    math_round(clamped * 10.0) / 10.0
}

/// `Math.min` mit NaN-Ausbreitung.
pub(crate) fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}
/// `Math.max` mit NaN-Ausbreitung.
pub(crate) fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}

/// Plan je Slot aus den Zeilen von `getOptimizationSolution` (Node `buildEvPlan`).
pub fn build_ev_plan(solution: &Value, bc: &BridgeConfig) -> Vec<Value> {
    let rows = solution.get("rows").and_then(Value::as_array).cloned().unwrap_or_default();
    let sm = to_number(solution.get("slotMinutes"));
    let slot_ms = (if sm > 0.0 { sm } else { 15.0 }) * 60_000.0;
    let mut out = Vec::new();
    for row in &rows {
        let ts = row.get("ts_utc").and_then(Value::as_str).and_then(date_parse);
        let factor = row.get("evChargeFactor").and_then(Value::as_f64).filter(|f| f.is_finite());
        let charge_power_w = factor.map(|f| math_round(f * bc.max_charge_w));
        let action = factor.map(|f| if f > 0.0 { "charge" } else { "stop" });
        let Some(ts) = ts else { continue };
        let ts = ts as f64;
        let mut m = Map::new();
        m.insert("ts".into(), num(ts));
        m.insert("endTs".into(), num(ts + slot_ms));
        m.insert("chargeFactor".into(), factor.map_or(Value::Null, num_keep));
        m.insert("chargePowerW".into(), charge_power_w.map_or(Value::Null, num_keep));
        m.insert(
            "currentA".into(),
            if action == Some("charge") { num(power_to_current_a(charge_power_w.unwrap_or(f64::NAN), bc)) } else { Value::Null },
        );
        m.insert("action".into(), action.map_or(Value::Null, |a| Value::String(a.into())));
        m.insert("evSocPct".into(), row.get("evSocPct").filter(|v| v.is_number()).cloned().unwrap_or(Value::Null));
        if let Some(l) = row.get("evLimitW").and_then(Value::as_f64).filter(|f| f.is_finite()) {
            m.insert("planLimitW".into(), num(l));
        }
        out.push(Value::Object(m));
    }
    out
}

/// Zahl wie JS (auch −0 → 0 wie `JSON.stringify`).
fn num_keep(x: f64) -> Value {
    num(x)
}

/// `capW` als Zahl, wenn gesetzt und endlich (`capW == null || !Number.isFinite(Number(capW))` → keine Grenze).
fn cap_of(cap_w: Option<&Value>) -> Option<f64> {
    match cap_w {
        None | Some(Value::Null) => None,
        Some(v) => Some(to_number(Some(v))).filter(|x| x.is_finite()),
    }
}

/// §14a/Netzanschluss: Leistungsgrenze auf den Ladebefehl anwenden (Node `applyGridCap`). `slot` ist ein JS-Objekt.
pub fn apply_grid_cap(slot: &Value, bc: &BridgeConfig, cap_w: Option<&Value>) -> Value {
    let Some(cap) = cap_of(cap_w) else { return slot.clone() };
    if slot.get("action").and_then(Value::as_str) != Some("charge") {
        return slot.clone();
    }
    let cap_a = cap / (bc.voltage_v * bc.phases);
    let mut m = slot.as_object().cloned().unwrap_or_default();
    if cap_a < js_max(NORM_MIN_A, bc.min_current_a) {
        m.insert("action".into(), json!("stop"));
        m.insert("currentA".into(), Value::Null);
        m.insert("gridCapW".into(), num(cap));
        return Value::Object(m);
    }
    let cur = to_number(slot.get("currentA"));
    let current_a = js_min(cur, (cap_a * 10.0).floor() / 10.0);
    // `currentA === slot.currentA`: unverändert → dasselbe Objekt
    if slot.get("currentA").and_then(Value::as_f64) == Some(current_a) || (cur.is_infinite() && current_a == cur) {
        return slot.clone();
    }
    m.insert("currentA".into(), num_inf(current_a));
    m.insert("gridCapW".into(), num(cap));
    Value::Object(m)
}

/// Wie [`num`], aber ±∞ bleibt als Markierung erhalten (intern; nur für Zwischenwerte).
fn num_inf(x: f64) -> Value {
    if x.is_infinite() { json!({"$num": if x > 0.0 { "Infinity" } else { "-Infinity" }}) } else { num(x) }
}

/// Typisierte Form von [`apply_grid_cap`] für die Brücke: `(action, currentA, gridCapW)`.
pub(crate) fn grid_cap_amps(current_a: f64, bc: &BridgeConfig, cap_w: Option<f64>) -> (bool, f64, Option<f64>) {
    let Some(cap) = cap_w.filter(|c| c.is_finite()) else { return (true, current_a, None) };
    let cap_a = cap / (bc.voltage_v * bc.phases);
    if cap_a < js_max(NORM_MIN_A, bc.min_current_a) {
        return (false, f64::NAN, Some(cap));
    }
    let a = js_min(current_a, (cap_a * 10.0).floor() / 10.0);
    if a == current_a { (true, a, None) } else { (true, a, Some(cap)) }
}

/// Direkte Boxen nehmen nur ganze Ampere (Node `wholeFor`).
pub(crate) fn whole_for(charger: &str, amps: f64) -> f64 {
    if charger == "evcc" { amps } else { amps.floor() }
}

/// Kleinste Ladeleistung des Ladepunkts (Mindeststrom × Phasen).
pub fn min_charge_w(bc: &BridgeConfig) -> f64 {
    (bc.min_current_a * bc.voltage_v * bc.phases).ceil()
}

/// Erlaubte Override-Leistung `{minPowerW, maxPowerW}`.
pub fn override_limits(bc: &BridgeConfig) -> Value {
    let min_w = min_charge_w(bc);
    json!({"minPowerW": num(min_w), "maxPowerW": num(js_max(min_w, bc.max_charge_w))})
}

/// Override-Anfrage prüfen (Node `normalizeOverride({kind, powerW, untilMs}, bc, nowMs)`).
pub fn normalize_override(req: &Value, bc: &BridgeConfig, now_ms: f64) -> Value {
    let kind = match req.get("kind") {
        None => Value::String("charge".into()),
        Some(k) => k.clone(),
    };
    if !kind.as_str().is_some_and(|k| OVERRIDE_KINDS.contains(&k)) {
        return json!({"ok": false, "error": format!("kind must be {}", OVERRIDE_KINDS.join("|"))});
    }
    let until_v = req.get("untilMs").filter(|v| !v.is_null());
    if let Some(u) = until_v {
        let x = to_number(Some(u));
        if !x.is_finite() || x <= now_ms {
            return json!({"ok": false, "error": "until must lie in the future"});
        }
        if x > now_ms + 48.0 * 3_600_000.0 {
            return json!({"ok": false, "error": "until must be within 48 h"});
        }
    }
    let until = until_v.map_or(Value::Null, |u| Value::String(iso(to_number(Some(u)).trunc() as i64)));
    let started = iso(now_ms.trunc() as i64);
    if kind.as_str() == Some("stop") {
        return json!({"ok": true, "override": {"kind": "stop", "powerW": 0, "requestedW": 0, "startedAt": started, "until": until, "seenConnected": false}});
    }
    let p = to_number(req.get("powerW"));
    if !p.is_finite() || p <= 0.0 {
        return json!({"ok": false, "error": "powerW must be > 0"});
    }
    let lim = override_limits(bc);
    let lo = to_number(lim.get("minPowerW"));
    let hi = to_number(lim.get("maxPowerW"));
    let clamped = math_round(js_min(hi, js_max(lo, p)));
    json!({"ok": true, "override": {
        "kind": "charge", "powerW": num(clamped), "requestedW": num(math_round(p)), "startedAt": started, "until": until, "seenConnected": false
    }})
}

/// Slot, der `now_ms` enthält — oder `None`.
pub fn slot_at(plan: &[Value], now_ms: f64) -> Option<&Value> {
    plan.iter().find(|s| to_number(s.get("ts")) <= now_ms && now_ms < to_number(s.get("endTs")))
}

/// Max-Ladestand erreicht? Mit Haltebereich (Node `evaluateMaxStop(limit, hold, nowMs)` → `{stop, hold}`).
pub fn evaluate_max_stop(limit: Option<&Value>, hold: Option<&Value>, now_ms: f64) -> Value {
    let max = to_number(limit.and_then(|l| l.get("maxSocPct")));
    let soc = match limit.and_then(|l| l.get("socPct")) {
        None | Some(Value::Null) => f64::NAN,
        Some(v) => to_number(Some(v)),
    };
    if !max.is_finite() || !soc.is_finite() {
        return json!({"stop": false, "hold": null});
    }
    let hold = hold.filter(|h| truthy(Some(h)));
    let same = hold.is_some_and(|h| h.get("maxSocPct").and_then(Value::as_f64) == Some(max));
    if soc >= max {
        let h =
            if same { hold.cloned().unwrap_or(Value::Null) } else { json!({"maxSocPct": num(max), "since": iso(now_ms.trunc() as i64)}) };
        return json!({"stop": true, "hold": h});
    }
    if same && soc > max - MAX_STOP_HOLD_PCT {
        return json!({"stop": true, "hold": hold.cloned().unwrap_or(Value::Null)});
    }
    json!({"stop": false, "hold": null})
}

const IDENTITY_KEYS: [&str; 11] =
    ["url", "host", "baseUrl", "ip", "port", "unitId", "ski", "chargePointId", "connectorId", "chargepoint", "serial"];

fn str_or_empty(v: Option<&Value>) -> String {
    if truthy(v) { trim(&to_js_string(v)).to_string() } else { String::new() }
}

/// Geräte-Identität: welches physische Gerät DVhub angesprochen hat.
pub fn wallbox_identity(cfg: &Value, charger: &str) -> String {
    let path = |a: &str, b: &str| cfg.get(a).and_then(|x| x.get(b));
    if charger == "evcc" {
        return format!("evcc|{}", str_or_empty(path("evcc", "url")));
    }
    if charger == "victron" {
        let unit = cfg.get("wallbox").and_then(|w| w.get("victron")).and_then(|v| v.get("unitId"));
        let unit = match unit {
            None | Some(Value::Null) => String::new(),
            Some(u) => to_js_string(Some(u)),
        };
        return format!("victron|{}|{unit}", str_or_empty(path("victron", "host")));
    }
    let s = cfg.get("wallbox").and_then(|w| w.get(charger)).filter(|x| truthy(Some(x)));
    let mut parts = vec![charger.to_string()];
    for k in IDENTITY_KEYS {
        if let Some(v) = s.and_then(|s| s.get(k)) {
            if v.is_null() || v.as_str() == Some("") {
                continue;
            }
            parts.push(format!("{k}={}", trim(&to_js_string(Some(v)))));
        }
    }
    parts.join("|")
}

/// Ist die gewählte direkte Wallbox eingerichtet? (Node `services/wallbox/types.js` `directWallboxConfigured`)
pub fn direct_wallbox_configured(cfg: &Value) -> bool {
    let w = cfg.get("wallbox");
    let sub = |t: &str, k: &str| w.and_then(|w| w.get(t)).and_then(|s| s.get(k));
    let trimmed = |t: &str| !str_or_empty(sub(t, "host")).is_empty();
    match w.and_then(|w| w.get("type")).and_then(Value::as_str) {
        Some("openevse") => truthy(sub("openevse", "url")),
        Some("goe") => truthy(sub("goe", "url")),
        Some("wattpilot") => truthy(sub("wattpilot", "host")),
        Some("victron") => truthy(cfg.get("victron").and_then(|v| v.get("host"))),
        Some(
            t @ ("openwb" | "phoenix" | "em2go" | "daheimladen" | "schneider" | "smartevse" | "nexblue" | "smartwb" | "abl" | "nrgkick"
            | "peblar" | "salia" | "bender" | "heidelberg" | "keba" | "charx" | "warp"),
        ) => trimmed(t),
        Some("ocpp") => cfg.get("ocpp").and_then(|o| o.get("enabled")) == Some(&Value::Bool(true)),
        Some("eebus") => {
            let ski = str_or_empty(sub("eebus", "ski"));
            ski.len() == 40 && ski.bytes().all(|c| c.is_ascii_hexdigit())
        }
        _ => false,
    }
}

/// Victron-Box mit diesem Hersteller nicht steuerbar? (Node `victron-host.js` `victronWallboxBlocked`; `unsupported`
/// = Profile ohne Victron-Steuerung, `None` = Liste fehlt → im Zweifel gesperrt.)
pub fn victron_wallbox_blocked(cfg: &Value, unsupported: Option<&std::collections::BTreeSet<String>>) -> bool {
    let id = match cfg.get("manufacturer") {
        None | Some(Value::Null) => String::new(),
        Some(v) => trim(&to_js_string(Some(v))).to_lowercase(),
    };
    if id.is_empty() || id == "victron" {
        return false;
    }
    unsupported.is_none_or(|u| u.contains(&id))
}

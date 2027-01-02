//! Abspieltest: reine Exporte von Node `services/grid-connection/index.js` (@84694cce) gegen
//! `dvhub_control::grid_connection` – `resolveBatteryLever`, `assistValueW`, `resolveGridConnection`,
//! `eosGridChargeCapW`, `eosGridImportLimitW`, `victronLimitExtra`, `gridConnectionFromState`, `createGuardState`,
//! `guardStep`, `wallboxGridCapW`. Der Dienst `createGridConnectionGuard` ist im Hook ausgenommen (Zeitgeber, Dateien).
//!
//! `guardStep` verändert `st`: Rust liefert den neuen Zustand, verglichen mit `argsAfter[0]` (ohne `argsAfter` muss er
//! gleich `args[0]` bleiben); die Parameter dürfen sich nicht ändern. Ohne Vektor (`phaseVoltagesFromState`,
//! `capSetpointToGridConnection`) und für Abläufe über mehrere Takte stehen Hand-Tests unten (Node-Testname im
//! Kommentar).
//!
//! Pflicht: `volle_aufzeichnung_wie_node` spielt die vollständige Aufzeichnung aller eindeutigen Aufrufe aus 127
//! Node-Testdateien ab (`tests/data/grid-connection-voll.jsonl.gz`, 24 713 Vektoren, Werkzeug
//! `tools/gc-voll.mjs`); `DVHUB_GC_VOLL` setzt eine andere Datei.

mod common;

use common::{arg, num, opt_num, plain, who};
use dvhub_config::js::{js_key_order, prop, to_number, truthy};
use dvhub_control::grid_connection::*;
use dvhub_control::import_limit::finite_value;
use dvhub_vectors::{Cursor, Vector, as_f64, diff, load, same};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};

const MODUL: &str = "services/grid-connection/index.js";
const EXPORTE: [&str; 10] = [
    "resolveBatteryLever",
    "assistValueW",
    "resolveGridConnection",
    "eosGridChargeCapW",
    "eosGridImportLimitW",
    "victronLimitExtra",
    "gridConnectionFromState",
    "createGuardState",
    "guardStep",
    "wallboxGridCapW",
];
/// Exporte ohne reinen Vektor (84694cce: `phaseVoltagesFromState` 2 Aufrufe, beide beim Ziehen verworfen) – belegt
/// durch den Hand-Test `phasenspannungen_nur_frisch_und_plausibel` (Node `test/grid-connection-victron-margin.test.js`).
const NUR_HAND: [&str; 1] = ["phaseVoltagesFromState"];

/// Unreine Vektoren, die trotzdem abgespielt werden: der Test hat `performance.now` ersetzt (Hook-Sonde
/// `mocked:performance.now`), `resolveBatteryLever` liest aber keine Uhr – das Ergebnis hängt nur am Argument.
/// Seit dem Neuzug (performance.now aufgezeichnet) sind die 200 je Funktion schon mit reinen Vektoren voll;
/// die Ausnahme bleibt für einen späteren Neuzug mit weniger reinen Sitzungen.
fn replay_ok(v: &Vector) -> bool {
    v.replayable() || (v.function == "resolveBatteryLever" && v.impure.iter().all(|i| i == "mocked:performance.now"))
}

// --- Rust → JSON (Form wie Node) -----------------------------------------------------------------------------------------

fn lever_json(b: &BatteryLever) -> Value {
    json!({"kind": b.kind.as_str(), "setpoint": b.setpoint, "discharge": b.discharge, "text": b.text})
}

fn arr3(a: Option<[f64; 3]>) -> Value {
    a.map_or(Value::Null, |a| Value::Array(a.iter().map(|x| num(*x)).collect()))
}

fn gc_json(r: &GridConnection) -> Value {
    json!({
        "active": r.active,
        "reason": r.reason.map(GridReason::as_str),
        "limitW": opt_num(r.limit_w),
        "limitSource": r.limit_source.map(LimitSource::as_str),
        "limitText": r.limit_text,
        "dvhubLimitW": opt_num(r.dvhub_limit_w),
        "victronPhaseLimitA": opt_num(r.victron_phase_limit_a),
        "victronReadError": r.victron_read_error,
        "victronIgnoredA": opt_num(r.victron_ignored_a),
        "marginW": num(r.margin_w),
        "marginText": r.margin_text,
        "targetW": opt_num(r.target_w),
        "ceilingTargetW": opt_num(r.ceiling_target_w),
        "phaseLimitA": opt_num(r.phase_limit_a),
        "phaseSource": r.phase_source.map(LimitSource::as_str),
        "phaseLimitW": opt_num(r.phase_limit_w),
        "phaseLimitsW": arr3(r.phase_limits_w),
        "phaseMarginW": opt_num(r.phase_margin_w),
        "phaseTargetW": opt_num(r.phase_target_w),
        "phaseTargetsW": arr3(r.phase_targets_w),
        "releaseHysteresisW": num(r.release_hysteresis_w),
        "baseLoadW": num(r.base_load_w),
        "orderKey": r.order_key.as_str(),
        "order": r.order.map(LoadKind::as_str),
        "batteryPhases": r.battery_phases.map(BatteryPhases::as_str),
        "manufacturer": r.manufacturer,
        "battery": lever_json(&r.battery),
        "batterySupported": r.battery_supported,
        "batteryNative": r.battery_native,
    })
}

fn volts_json(p: Option<[Option<f64>; 3]>) -> Value {
    p.map_or(Value::Null, |p| Value::Array(p.iter().map(|x| opt_num(*x)).collect()))
}

fn victron_json(x: &VictronLimit) -> Value {
    let mut m = json!({
        "victronPhaseLimitA": opt_num(x.phase_limit_a),
        "victronReadError": x.read_error,
        "phaseVoltagesV": volts_json(x.phase_voltages_v),
        "victronLimitW": opt_num(x.limit_w),
    });
    if x.victron_profile {
        m["victronLimitAgeMs"] = opt_num(x.limit_age_ms);
        m["victronIgnoredA"] = opt_num(x.ignored_a);
    }
    m
}

fn idmap_json(m: &IdMap) -> Value {
    Value::Object(m.entries().into_iter().map(|(k, w)| (k.to_string(), num(w))).collect())
}

fn state_json(st: &GuardState) -> Value {
    json!({
        "caps": idmap_json(&st.caps),
        "capAt": idmap_json(&st.cap_at),
        "ceilingW": opt_num(st.ceiling_w),
        "ceilingUnderSince": opt_num(st.ceiling_under_since),
        "over": st.over,
        "underSince": opt_num(st.under_since),
        "stale": st.stale,
        "lastCutAt": num(st.last_cut_at),
        "batteryPendingSince": opt_num(st.battery_pending_since),
        "batteryStuckAt": opt_num(st.battery_stuck_at),
        "batteryStuckChargeW": opt_num(st.battery_stuck_charge_w),
        "failsafe": st.failsafe,
        "exhausted": st.exhausted,
        "phasesMissing": st.phases_missing,
        "cutFrom": idmap_json(&st.cut_from),
        "disobey": idmap_json(&st.disobey),
        "reassertAt": idmap_json(&st.reassert_at),
        "assist": st.assist.as_ref().map_or(Value::Null, |a| json!({
            "valueW": num(a.value_w), "baseW": num(a.base_w), "since": num(a.since), "raisedAt": num(a.raised_at),
            "seq": num(a.seq), "roomSince": opt_num(a.room_since), "lowerSince": opt_num(a.lower_since),
        })),
        "assistRestore": st.assist_restore.map_or(Value::Null, |r| json!({"valueW": opt_num(r.value_w)})),
        "disSince": opt_num(st.dis_since),
    })
}

fn device_ev(id: &str, kind: &DeviceKind, name: &Option<String>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("id".into(), json!(id));
    m.insert("kind".into(), json!(kind.as_str()));
    m.insert("name".into(), json!(name));
    m
}

fn event_json(e: &GuardEvent) -> Value {
    let mut m = match e {
        GuardEvent::Off { reason } => json!({"reason": reason.as_str()}),
        GuardEvent::FailsafeOn { reason } => json!({"reason": reason}),
        GuardEvent::FailsafeOff | GuardEvent::PhasesMissing => json!({}),
        GuardEvent::Reassert { id, kind, name, cap_w, current_w } => {
            let mut m = device_ev(id, kind, name);
            m.insert("capW".into(), num(*cap_w));
            m.insert("currentW".into(), num(*current_w));
            Value::Object(m)
        }
        GuardEvent::BatteryFollows { charge_w, stuck_charge_w } => json!({"chargeW": num(*charge_w), "stuckChargeW": num(*stuck_charge_w)}),
        GuardEvent::Cut { id, kind, name, from_w, cap_w, import_w, max_phase_w, excess_w, power_unknown } => {
            let mut m = device_ev(id, kind, name);
            m.insert("fromW".into(), num(*from_w));
            m.insert("capW".into(), num(*cap_w));
            m.insert("importW".into(), num(*import_w));
            m.insert("maxPhaseW".into(), opt_num(*max_phase_w));
            m.insert("excessW".into(), num(*excess_w));
            if *power_unknown {
                m.insert("powerUnknown".into(), json!(true));
            }
            Value::Object(m)
        }
        GuardEvent::Exhausted { rest_w, import_w } => json!({"restW": num(*rest_w), "importW": num(*import_w)}),
        GuardEvent::Release { id, kind, name, import_w } => {
            let mut m = device_ev(id, kind, name);
            m.insert("capW".into(), Value::Null);
            m.insert("importW".into(), num(*import_w));
            Value::Object(m)
        }
        GuardEvent::Raise { id, kind, name, cap_w, import_w } => {
            let mut m = device_ev(id, kind, name);
            m.insert("capW".into(), num(*cap_w));
            m.insert("importW".into(), num(*import_w));
            Value::Object(m)
        }
        GuardEvent::Assist { value_w, base_w, discharge_w, excess_w, import_w, target_w } => json!({
            "valueW": num(*value_w), "baseW": num(*base_w), "dischargeW": num(*discharge_w), "excessW": num(*excess_w),
            "importW": num(*import_w), "targetW": num(*target_w),
        }),
        GuardEvent::AssistLower { value_w, base_w, import_w } => {
            json!({"valueW": num(*value_w), "baseW": num(*base_w), "importW": num(*import_w)})
        }
        GuardEvent::AssistEnd { reason, value_w, restore_w } => {
            json!({"reason": reason.as_str(), "valueW": num(*value_w), "restoreW": opt_num(*restore_w)})
        }
    };
    m["type"] = json!(e.type_str());
    m
}

fn outcome_json(o: &GuardOutcome) -> Value {
    json!({
        "events": o.events.iter().map(event_json).collect::<Vec<_>>(),
        "changed": {"$set": o.changed.iter().map(|c| c.as_str()).collect::<Vec<_>>()},
        "ceilingTightened": o.ceiling_tightened,
    })
}

// --- JSON → Rust (Eingänge wie Node sie liest) ---------------------------------------------------------------------------

/// Zahl oder `null` (strikt: andere Typen sind im Vektor nicht vorgesehen).
fn on(v: Option<&Value>, what: &str) -> Result<Option<f64>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(x) => x.as_f64().map(Some).ok_or_else(|| format!("{what}: {x} keine Zahl")),
    }
}

fn n(v: Option<&Value>, what: &str) -> Result<f64, String> {
    on(v, what)?.ok_or_else(|| format!("{what} fehlt"))
}

fn b(v: Option<&Value>) -> bool {
    v == Some(&Value::Bool(true))
}

fn s(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}

fn arr3_in(v: Option<&Value>, what: &str) -> Result<Option<[f64; 3]>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) if a.len() == 3 => Ok(Some([n(a.first(), what)?, n(a.get(1), what)?, n(a.get(2), what)?])),
        Some(x) => Err(format!("{what}: {x} nicht vorgesehen")),
    }
}

fn source_in(v: Option<&Value>) -> Result<Option<LimitSource>, String> {
    match s(v) {
        None => Ok(None),
        Some("victron") => Ok(Some(LimitSource::Victron)),
        Some("dvhub") => Ok(Some(LimitSource::Dvhub)),
        Some(x) => Err(format!("Quelle {x}")),
    }
}

/// `resolved` aus einem Vektor (immer die volle Rückgabe von `resolveGridConnection`).
fn gc_from_json(r: &Value) -> Result<GridConnection, String> {
    let g = |k: &str| r.get(k);
    let reason = match s(g("reason")) {
        None => None,
        Some("not_set") => Some(GridReason::NotSet),
        Some("limit_invalid") => Some(GridReason::LimitInvalid),
        Some(x) => return Err(format!("Grund {x}")),
    };
    let order_key = s(g("orderKey")).and_then(OrderKey::parse).ok_or("orderKey")?;
    let order: Vec<LoadKind> = g("order")
        .and_then(Value::as_array)
        .ok_or("order")?
        .iter()
        .map(|x| s(Some(x)).and_then(LoadKind::parse))
        .collect::<Option<_>>()
        .ok_or("order")?;
    let order: [LoadKind; 3] = order.try_into().map_err(|_| "order: nicht drei Arten")?;
    let lever = g("battery").ok_or("battery")?;
    let kind = match s(lever.get("kind")) {
        Some("victron") => LeverKind::Victron,
        Some("native") => LeverKind::Native,
        Some("none") => LeverKind::None,
        x => return Err(format!("Hebel {x:?}")),
    };
    let gc = GridConnection {
        active: b(g("active")),
        reason,
        limit_w: on(g("limitW"), "limitW")?,
        limit_source: source_in(g("limitSource"))?,
        limit_text: s(g("limitText")).map(str::to_string),
        dvhub_limit_w: on(g("dvhubLimitW"), "dvhubLimitW")?,
        victron_phase_limit_a: on(g("victronPhaseLimitA"), "victronPhaseLimitA")?,
        victron_read_error: b(g("victronReadError")),
        victron_ignored_a: on(g("victronIgnoredA"), "victronIgnoredA")?,
        margin_w: n(g("marginW"), "marginW")?,
        margin_text: match s(g("marginText")) {
            None => None,
            Some("kein Abstand (Victron-Grenze)") => Some("kein Abstand (Victron-Grenze)"),
            Some(x) => return Err(format!("marginText {x}")),
        },
        target_w: on(g("targetW"), "targetW")?,
        ceiling_target_w: on(g("ceilingTargetW"), "ceilingTargetW")?,
        phase_limit_a: on(g("phaseLimitA"), "phaseLimitA")?,
        phase_source: source_in(g("phaseSource"))?,
        phase_limit_w: on(g("phaseLimitW"), "phaseLimitW")?,
        phase_limits_w: arr3_in(g("phaseLimitsW"), "phaseLimitsW")?,
        phase_margin_w: on(g("phaseMarginW"), "phaseMarginW")?,
        phase_target_w: on(g("phaseTargetW"), "phaseTargetW")?,
        phase_targets_w: arr3_in(g("phaseTargetsW"), "phaseTargetsW")?,
        release_hysteresis_w: n(g("releaseHysteresisW"), "releaseHysteresisW")?,
        base_load_w: n(g("baseLoadW"), "baseLoadW")?,
        order_key,
        order,
        battery_phases: s(g("batteryPhases")).map(|x| BatteryPhases::parse(x).ok_or(format!("batteryPhases {x}"))).transpose()?,
        manufacturer: s(g("manufacturer")).ok_or("manufacturer")?.to_string(),
        battery: BatteryLever {
            kind,
            setpoint: b(lever.get("setpoint")),
            discharge: b(lever.get("discharge")),
            text: s(lever.get("text")).unwrap_or_default().to_string(),
        },
        battery_supported: b(g("batterySupported")),
        battery_native: b(g("batteryNative")),
    };
    // Rundreise: dieselbe Form wie Node (sonst wäre der Adapter selbst falsch).
    if !same(&gc_json(&gc), r) {
        return Err(format!("resolved-Adapter: {}", diff(&gc_json(&gc), r).unwrap_or_default()));
    }
    Ok(gc)
}

fn idmap_in(v: Option<&Value>, what: &str) -> Result<IdMap, String> {
    let Some(Value::Object(m)) = v else { return Err(format!("{what}: kein Objekt")) };
    js_key_order(m).into_iter().map(|(k, x)| Ok((k.clone(), n(Some(x), what)?))).collect()
}

fn count(v: Option<&Value>, what: &str) -> Result<u32, String> {
    v.and_then(Value::as_u64).and_then(|x| u32::try_from(x).ok()).ok_or_else(|| format!("{what}: kein Zähler"))
}

fn state_from_json(v: &Value) -> Result<GuardState, String> {
    let g = |k: &str| v.get(k);
    let assist = match g("assist") {
        None | Some(Value::Null) => None,
        Some(a) => Some(Assist {
            value_w: n(a.get("valueW"), "valueW")?,
            base_w: n(a.get("baseW"), "baseW")?,
            since: n(a.get("since"), "since")?,
            raised_at: n(a.get("raisedAt"), "raisedAt")?,
            seq: n(a.get("seq"), "seq")?,
            room_since: on(a.get("roomSince"), "roomSince")?,
            lower_since: on(a.get("lowerSince"), "lowerSince")?,
        }),
    };
    let assist_restore = match g("assistRestore") {
        None | Some(Value::Null) => None,
        Some(x) => Some(AssistRestore { value_w: on(x.get("valueW"), "assistRestore.valueW")? }),
    };
    let st = GuardState {
        caps: idmap_in(g("caps"), "caps")?,
        cap_at: idmap_in(g("capAt"), "capAt")?,
        ceiling_w: on(g("ceilingW"), "ceilingW")?,
        ceiling_under_since: on(g("ceilingUnderSince"), "ceilingUnderSince")?,
        over: count(g("over"), "over")?,
        under_since: on(g("underSince"), "underSince")?,
        stale: count(g("stale"), "stale")?,
        last_cut_at: n(g("lastCutAt"), "lastCutAt")?,
        battery_pending_since: on(g("batteryPendingSince"), "batteryPendingSince")?,
        battery_stuck_at: on(g("batteryStuckAt"), "batteryStuckAt")?,
        battery_stuck_charge_w: on(g("batteryStuckChargeW"), "batteryStuckChargeW")?,
        failsafe: b(g("failsafe")),
        exhausted: b(g("exhausted")),
        phases_missing: b(g("phasesMissing")),
        cut_from: idmap_in(g("cutFrom"), "cutFrom")?,
        disobey: idmap_in(g("disobey"), "disobey")?,
        reassert_at: idmap_in(g("reassertAt"), "reassertAt")?,
        assist,
        assist_restore,
        dis_since: on(g("disSince"), "disSince")?,
    };
    if !same(&state_json(&st), v) {
        return Err(format!("Zustands-Adapter: {}", diff(&state_json(&st), v).unwrap_or_default()));
    }
    Ok(st)
}

/// `Number(x) || 0`
fn num0(v: Option<&Value>) -> f64 {
    let x = to_number(v);
    if x.is_nan() { 0.0 } else { x + 0.0 }
}

fn devices_in(v: Option<&Value>) -> Result<Vec<GuardDevice>, String> {
    let list = match v {
        None => return Ok(Vec::new()),
        Some(Value::Array(a)) => a,
        Some(x) => return Err(format!("devices {x}")),
    };
    list.iter()
        .map(|d| {
            let id = s(d.get("id")).ok_or_else(|| format!("Gerät ohne id: {d}"))?;
            let kind = s(d.get("kind")).ok_or_else(|| format!("Gerät ohne kind: {d}"))?;
            Ok(GuardDevice {
                id: id.to_string(),
                kind: DeviceKind::parse(kind),
                name: s(d.get("name")).filter(|x| !x.is_empty()).map(str::to_string),
                current_w: finite_value(d.get("currentW")),
                measured_w: finite_value(d.get("measuredW")),
                max_w: num0(d.get("maxW")),
                min_w: num0(d.get("minW")),
                three_phase: to_number(d.get("phases")) == 3.0,
            })
        })
        .collect()
}

fn battery_in(v: Option<&Value>) -> GuardBattery {
    let g = |k: &str| prop(v, k);
    let limit = g("limit");
    let req = g("request");
    let lw = g("lastWrite");
    GuardBattery {
        setpoint_w: finite_value(g("setpointW")),
        charge_w: num0(g("chargeW")),
        discharge_w: num0(g("dischargeW")),
        soc_ok: b(g("socOk")),
        limit_w: if truthy(limit) { finite_value(prop(limit, "value")) } else { None },
        max_w: num0(g("maxW")),
        request: truthy(req).then(|| AssistRequest {
            requested_w: to_number(prop(req, "requestedW")),
            seq: to_number(prop(req, "seq")),
            clamped: truthy(prop(req, "clamped")),
        }),
        last_write_w: truthy(lw).then(|| to_number(prop(lw, "value"))),
    }
}

fn meas_in(v: Option<&Value>) -> Result<GuardMeas, String> {
    let g = |k: &str| prop(v, k);
    Ok(GuardMeas {
        fresh: truthy(g("fresh")),
        reason: s(g("reason")).filter(|x| !x.is_empty()).map(str::to_string),
        import_w: to_number(g("importW")),
        phases_w: arr3_in(g("phasesW"), "phasesW")?,
    })
}

/// Ein `guardStep`-Aufruf: (Ergebnis, neuer Zustand).
fn guard_call(st0: &Value, p: &Value) -> Result<(Value, Value), String> {
    let mut st = state_from_json(st0)?;
    let resolved = gc_from_json(p.get("resolved").ok_or("resolved fehlt")?)?;
    let meas = meas_in(p.get("meas"))?;
    let devices = devices_in(p.get("devices"))?;
    let battery = battery_in(p.get("battery"));
    let now_ms = n(p.get("now"), "now")?;
    // `wallNow ?? now`
    let wall_now_ms = match p.get("wallNow") {
        None | Some(Value::Null) => None,
        Some(x) => Some(to_number(Some(x))),
    };
    let assist_target_w = finite_value(p.get("assistTargetW"));
    let out = guard_step(
        &mut st,
        &GuardInput { resolved: &resolved, meas: &meas, devices: &devices, battery: &battery, now_ms, wall_now_ms, assist_target_w },
    );
    Ok((outcome_json(&out), state_json(&st)))
}

// --- Abspielen -----------------------------------------------------------------------------------------------------------

/// Gemerkte Victron-Grenze je Laufzeit-Zustand (Node `WeakMap`). Für die Vektoren immer frisch (verify.mjs spielt
/// jeden Vektor in einer frischen Modulinstanz ab); die volle Aufzeichnung führt sie je Zustandsobjekt.
type Held = Option<VictronHeld>;

/// Uhr: `now` aus dem Argument, sonst `Date.now()` aus der Aufzeichnung.
fn now_of(v: &Vector, i: usize, cur: &mut Cursor<'_>) -> Result<f64, String> {
    match arg(v, i)? {
        Some(x) => Ok(to_number(Some(&x))),
        None => as_f64(cur.clock("Date.now").map_err(|e| e.to_string())?).ok_or_else(|| "Uhr ohne Zahl".to_string()),
    }
}

/// Rückruf-Markierungen (`{"$cb": …}`) durch ein leeres Objekt ersetzen (Funktion als Wert: nie Text, nie Zahl).
fn cb_as_object(v: &Value) -> Value {
    match v {
        Value::Object(m) if m.contains_key("$cb") => json!({}),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), cb_as_object(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(cb_as_object).collect()),
        other => other.clone(),
    }
}

/// Rust-Ergebnis und (bei `guardStep`) der neue Zustand.
fn rust_with(v: &Vector, held: &mut Held) -> Result<(Value, Option<Value>), String> {
    let mut cur = Cursor::new("now", &v.ext);
    let out = match v.function.as_str() {
        "resolveBatteryLever" => lever_json(&resolve_battery_lever(arg(v, 0)?.as_ref())),
        "assistValueW" => {
            let p = arg(v, 0)?;
            let p = p.as_ref();
            // Vorgabe `dischargeW = 0` nur bei undefined; `Number(x) || 0` macht die Funktion selbst.
            let dis = prop(p, "dischargeW").map_or(0.0, |x| to_number(Some(x)));
            num(assist_value_w(to_number(prop(p, "excessW")), dis, to_number(prop(p, "maxW"))))
        }
        "resolveGridConnection" => {
            // Ein Objekt mit eigener Methode (`order: {toString(){…}}`, Rückruf `$cb`) ist für den Leser nur „kein Text“.
            let cfg = plain(&cb_as_object(v.args.first().unwrap_or(&Value::Null)))?;
            gc_json(&resolve_grid_connection(cfg.as_ref(), &VictronInput::from_json(arg(v, 1)?.as_ref())))
        }
        "eosGridChargeCapW" => {
            let extra = arg(v, 1)?;
            let ev_planned = prop(extra.as_ref(), "evPlanned").map(|x| x == &Value::Bool(true));
            opt_num(eos_grid_charge_cap_w(arg(v, 0)?.as_ref(), &VictronInput::from_json(extra.as_ref()), ev_planned))
        }
        "eosGridImportLimitW" => num(eos_grid_import_limit_w(arg(v, 0)?.as_ref(), &VictronInput::from_json(arg(v, 1)?.as_ref()))),
        "victronLimitExtra" => {
            let now = now_of(v, 1, &mut cur)?;
            victron_json(&victron_limit_extra(&VictronView::from_json(arg(v, 0)?.as_ref()), now, arg(v, 2)?.as_ref(), held))
        }
        "gridConnectionFromState" => {
            let now = now_of(v, 2, &mut cur)?;
            gc_json(&grid_connection_from_state(arg(v, 0)?.as_ref(), &VictronView::from_json(arg(v, 1)?.as_ref()), now, held))
        }
        "createGuardState" => state_json(&GuardState::new()),
        "guardStep" => {
            let st0 = plain(v.args.first().ok_or("st fehlt")?)?.ok_or("st undefined")?;
            let p = plain(v.args.get(1).ok_or("Parameter fehlen")?)?.ok_or("Parameter undefined")?;
            let (res, st) = guard_call(&st0, &p)?;
            cur.finish().map_err(|e| e.to_string())?;
            return Ok((res, Some(st)));
        }
        "wallboxGridCapW" => opt_num(wallbox_grid_cap_w(finite_value(arg(v, 0)?.as_ref()), finite_value(arg(v, 1)?.as_ref()))),
        f => return Err(format!("unbekannter Export {f}")),
    };
    cur.finish().map_err(|e| e.to_string())?;
    Ok((out, None))
}

fn check_with(v: &Vector, want: &Value, want_after: Option<&Value>, held: &mut Held) -> Result<(), String> {
    let (got, st) = rust_with(v, held)?;
    if !same(&got, want) {
        return Err(format!("Ergebnis {}", diff(&got, want).unwrap_or_default()));
    }
    if let Some(st) = st {
        // Ohne `argsAfter` hat Node den Zustand nicht verändert.
        let want_st = want_after.or(v.args.first()).ok_or("st fehlt")?;
        if !same(&st, want_st) {
            return Err(format!("Zustand {}", diff(&st, want_st).unwrap_or_default()));
        }
        if let Some(after) = &v.args_after {
            let (p0, p1) = (v.args.get(1), after.get(1));
            if p0.zip(p1).is_none_or(|(a, b)| !same(a, b)) {
                return Err("Parameter verändert".into());
            }
        }
    }
    Ok(())
}

fn check(v: &Vector, want: &Value, want_after: Option<&Value>) -> Result<(), String> {
    check_with(v, want, want_after, &mut None)
}

fn vectors() -> Vec<Vector> {
    load(MODUL).expect("Vektoren")
}

fn after0(v: &Vector) -> Option<&Value> {
    v.args_after.as_ref().and_then(|a| a.first())
}

#[test]
fn netzanschluss_wie_node() {
    let all = vectors();
    let nicht_abspielbar: Vec<String> = all.iter().filter(|v| !replay_ok(v)).map(who).collect();
    assert!(nicht_abspielbar.is_empty(), "unreine Vektoren (müssten begründet werden): {nicht_abspielbar:?}");
    let mut fehler = Vec::new();
    let mut je_fn = BTreeMap::<String, usize>::new();
    let mut mit_zustand = 0;
    for v in &all {
        let want = v.returns().unwrap_or_else(|| panic!("{}: Node warf", who(v)));
        match check(v, want, after0(v)) {
            Ok(()) => {
                *je_fn.entry(v.function.clone()).or_default() += 1;
                mit_zustand += usize::from(v.args_after.is_some());
            }
            Err(e) => fehler.push(format!("{}: {e}", who(v))),
        }
    }
    eprintln!("{MODUL}: gleich je Export {je_fn:?}, davon guardStep mit verändertem Zustand {mit_zustand}");
    assert!(
        fehler.is_empty(),
        "Rust weicht von Node ab ({}):\n{}",
        fehler.len(),
        fehler.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
    );
    assert_eq!(je_fn.len(), EXPORTE.len(), "jeder Export verglichen");
    let soll = [
        ("assistValueW", 3),
        ("createGuardState", 1),
        ("eosGridChargeCapW", 48),
        ("eosGridImportLimitW", 200),
        ("gridConnectionFromState", 13),
        ("guardStep", 200),
        ("resolveBatteryLever", 200),
        ("resolveGridConnection", 60),
        ("victronLimitExtra", 200),
        ("wallboxGridCapW", 23),
    ];
    for (f, k) in soll {
        assert_eq!(je_fn.get(f), Some(&k), "{f}: Anzahl");
    }
    assert_eq!(mit_zustand, 10);
}

/// Wert verfälschen: Zahl +1, Wahrheitswert kippen, `null` → 1, Text anhängen; Objekt/Liste: erstes Feld (sortiert).
fn falsify(v: &Value) -> Value {
    match v {
        Value::Null => json!(1),
        Value::Bool(x) => json!(!x),
        Value::Number(x) => json!(x.as_f64().unwrap_or(0.0) + 1.0),
        Value::String(x) => json!(format!("{x}x")),
        Value::Array(a) if a.is_empty() => json!([1]),
        Value::Array(a) => Value::Array(a[1..].to_vec()),
        Value::Object(m) if as_f64(v).is_some() => json!(1.5),
        Value::Object(m) => {
            let mut m = m.clone();
            let k = m.keys().min().cloned().unwrap_or_default();
            let x = m.get(&k).map(falsify).unwrap_or(Value::Null);
            m.insert(k, x);
            Value::Object(m)
        }
    }
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    let mut zustand = 0;
    for v in vectors() {
        let want = v.returns().expect("Ergebnis");
        check(&v, want, after0(&v)).unwrap_or_else(|e| panic!("{}: unverfälscht rot: {e}", who(&v)));
        assert!(check(&v, &falsify(want), after0(&v)).is_err(), "{}: verfälschtes Ergebnis bliebe grün", who(&v));
        if v.function == "guardStep" {
            // Zustand verfälschen: ein Feld, das jeder Takt schreibt bzw. liest.
            let mut st = after0(&v).or(v.args.first()).cloned().expect("Zustand");
            st["over"] = json!(st["over"].as_u64().unwrap_or(0) + 7);
            assert!(check(&v, want, Some(&st)).is_err(), "{}: verfälschter Zustand bliebe grün", who(&v));
            zustand += 1;
        }
        n += 1;
    }
    assert_eq!((n, zustand), (948, 200));
}

#[test]
fn jeder_export_hat_gegenstueck() {
    let pin = dvhub_vectors::Pin::read().expect("PIN.txt");
    let m = pin.modul(MODUL).expect("Modul");
    for f in &m.fns {
        let name = f.name.rsplit('#').next().unwrap_or(&f.name);
        assert!(EXPORTE.contains(&name) || NUR_HAND.contains(&name), "neuer Export {} – Rust nachziehen", f.name);
        if NUR_HAND.contains(&name) {
            assert_eq!(f.rein, 0, "{name}: jetzt mit reinen Vektoren – in EXPORTE aufnehmen");
        }
    }
    assert_eq!(m.fns.len(), EXPORTE.len() + NUR_HAND.len());
}

// --- Volle Aufzeichnung (Pflicht) ---------------------------------------------------------------------------------------

const VOLL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/grid-connection-voll.jsonl.gz");
const VOLL_PIN: &str = include_str!("data/grid-connection-voll.pin.txt");

/// Aufzeichnung lesen; `.gz` über `gzip -dc` (kein Entpack-Crate in dvhub-control ohne Änderung der Cargo.lock).
fn voll_text(path: &str) -> String {
    if !path.ends_with(".gz") {
        return std::fs::read_to_string(path).expect("Aufzeichnung");
    }
    let out = std::process::Command::new("gzip").args(["-dc", path]).output().expect("gzip fehlt");
    assert!(out.status.success(), "gzip -dc {path}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("UTF-8")
}

fn pin_wert<'a>(key: &str) -> &'a str {
    VOLL_PIN.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).unwrap_or_else(|| panic!("{key} fehlt in der PIN"))
}

/// Spielt die volle Aufzeichnung ab (JSONL im Vektorformat; optional `test` = Node-Testname und `stateId` = Kennung des
/// Zustandsobjekts für die Victron-Hysterese, sonst frischer Zustand je Vektor wie `verify.mjs`). Ausgabe je Datei und
/// Funktion; jeder Vektor muss gleich sein, die Anzahl muss zur PIN passen (keine abgeschnittene Datei).
#[test]
fn volle_aufzeichnung_wie_node() {
    let eigene = std::env::var("DVHUB_GC_VOLL").ok();
    let text = voll_text(eigene.as_deref().unwrap_or(VOLL));
    if eigene.is_none() {
        assert_eq!(dvhub_vectors::sha256_hex(text.as_bytes()), pin_wert("sha256_jsonl"), "Aufzeichnung wie in der PIN");
    }
    let mut held: HashMap<(String, u64), Held> = HashMap::new();
    let mut je_fn = BTreeMap::<String, (usize, usize)>::new();
    let mut je_test = BTreeMap::<(String, String), (usize, usize, Vec<String>)>::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let raw: Value = serde_json::from_str(line).expect("JSON");
        let v = Vector::parse(line).expect("Vektor");
        let test = raw.get("test").and_then(Value::as_str).unwrap_or("?").to_string();
        let key = (v.src.clone(), test);
        let e = je_test.entry(key).or_default();
        let f = je_fn.entry(v.function.clone()).or_default();
        let res = match v.returns() {
            None => Err("Node warf".to_string()),
            Some(want) => {
                let sid = raw.get("stateId").and_then(Value::as_u64);
                let mut fresh = None;
                let h = match sid {
                    Some(id) => held.entry((v.src.clone(), id)).or_default(),
                    None => &mut fresh,
                };
                check_with(&v, want, after0(&v), h)
            }
        };
        match res {
            Ok(()) => {
                e.0 += 1;
                f.0 += 1;
            }
            Err(err) => {
                e.1 += 1;
                f.1 += 1;
                if e.2.len() < 2 {
                    e.2.push(format!("{}: {err}", v.function));
                }
            }
        }
    }
    for ((src, test), (ok, bad, why)) in &je_test {
        println!("TEST\t{src}\t{test}\t{ok}\t{bad}\t{}", why.join(" | "));
    }
    for (f, (ok, bad)) in &je_fn {
        println!("FN\t{f}\t{ok}\t{bad}");
    }
    let bad: usize = je_fn.values().map(|(_, b)| b).sum();
    assert_eq!(bad, 0, "Abweichungen in der vollen Aufzeichnung");
    let ok: usize = je_fn.values().map(|(o, _)| o).sum();
    assert!(ok > 0, "leere Aufzeichnung");
    if eigene.is_none() {
        assert_eq!(ok.to_string(), pin_wert("vektoren"), "Anzahl wie in der PIN");
        // je Funktion: rein + abgespielte unreine (`replay_ok`) = Zeilen in der PIN
        for l in VOLL_PIN.lines().filter(|l| l.starts_with("fn ")) {
            let name = l.split('#').nth(1).and_then(|x| x.split(' ').next()).expect("fn");
            let feld = |k: &str| -> usize {
                l.split(' ').find_map(|t| t.strip_prefix(k)?.strip_prefix('=')).and_then(|x| x.parse().ok()).unwrap_or(0)
            };
            let soll = feld("rein") + feld("unrein");
            assert_eq!(je_fn.get(name).map_or(0, |x| x.0), soll, "{name}: Anzahl wie in der PIN");
        }
    }
}

// --- Hand-Tests (Node-Fälle ohne Vektor) ---------------------------------------------------------------------------------

const NOW: f64 = 1_800_000_000_000.0;

fn resolve(cfg: Value, vic: VictronInput) -> GridConnection {
    resolve_grid_connection(Some(&cfg), &vic)
}

fn va(a: f64) -> VictronInput {
    VictronInput { phase_limit_a: Some(a), ..Default::default() }
}

/// Node `victronState(a, { at, error, gv })` aus test/grid-connection-fable-r1-limit.test.js.
fn victron_state(a: f64, at: f64, error: Option<&str>, gv: Option<Value>) -> VictronView {
    let mut v = json!({"acInputLimitA": a, "fieldUpdatedAt": {"acInputLimitA": at}, "errors": {}});
    if let Some(e) = error {
        v["errors"]["acInputLimitA"] = json!(e);
    }
    if let Some(gv) = gv {
        v["gridVoltage"] = gv;
    }
    VictronView::from_json(Some(
        &json!({"meter": {"ok": true, "updatedAt": NOW, "grid_total_w": -5000}, "victron": v, "schedule": {}, "ctrl": {}}),
    ))
}

fn volts(u: f64, at: f64) -> Value {
    json!({"l1": u, "l2": u, "l3": u, "updatedAt": at})
}

// Christin 07.11.2026: Reg. 2714 ist die Grenze, kein 1-kW-Abzug; DVhub-eigene Grenze mit ihrem Abstand; das strengere
// gilt. Node: grid-connection-victron-margin „Quelle Victron: kein Abstand …“, fable-r1-limit „P2-3 …“ (beide Seiten).
#[test]
fn victron_2714_ohne_abstand_dvhub_mit_abstand_strengeres_gilt() {
    // Nur Victron 40 A: 40 × 690 V = 27 600 W, Ziel = Grenze, kein Abstand; die Akku-Decke hält 300 W Einregel-Reserve.
    let r = resolve(json!({}), va(40.0));
    assert!(r.active);
    assert_eq!((r.limit_w, r.target_w, r.margin_w), (Some(27600.0), Some(27600.0), 0.0));
    assert_eq!(r.limit_source, Some(LimitSource::Victron));
    assert_eq!(r.margin_text, Some("kein Abstand (Victron-Grenze)"));
    assert_eq!(r.ceiling_target_w, Some(27300.0));
    // Je Phase ebenso ohne Abstand: 40 A × 230 V = 9 200 W.
    assert_eq!((r.phase_limit_w, r.phase_target_w, r.phase_margin_w), (Some(9200.0), Some(9200.0), Some(0.0)));
    // DVhub 34,5 kW, Victron 40 A strenger → Victron ohne Abzug.
    let r = resolve(json!({"gridConnection": {"limitKw": 34.5}}), va(40.0));
    assert_eq!((r.limit_w, r.target_w, r.margin_w), (Some(27600.0), Some(27600.0), 0.0));
    // DVhub 29 kW (Abstand 1 kW → 28 000) gegen Victron 42 A (28 980 → 28 900): DVhubs Ziel ist strenger und gilt.
    let r = resolve(json!({"gridConnection": {"limitKw": 29}}), va(42.0));
    assert_eq!((r.limit_w, r.target_w, r.margin_w, r.margin_text), (Some(28900.0), Some(28000.0), 900.0, None));
    // Je Phase: Victron 39 A (8 970 W) knapp unter DVhub 40 A (9 200 − 333 = 8 867): DVhubs Phasenziel gilt.
    let r = resolve(json!({"gridConnection": {"limitKw": 29, "phaseLimitA": 40}}), va(39.0));
    assert_eq!((r.phase_limit_w, r.phase_target_w), (Some(8970.0), Some(8867.0)));
    let r = resolve(json!({"gridConnection": {"limitKw": 29, "phaseLimitA": 40}}), va(35.0));
    assert_eq!(r.phase_target_w, Some(8050.0), "Victron deutlich strenger: ohne Abzug");
    // EOS bekommt bei Victron-Quelle die Grenze ohne Abzug (victron-margin „EOS bekommt …“).
    assert_eq!(eos_grid_import_limit_w(Some(&json!({"gridConnection": {"limitKw": 34.5}})), &va(40.0)), 27600.0);
}

// Wächter: Lasten dürfen bis an die Victron-Grenze (kein Abzug), nur die Akku-Decke hält die Einregel-Toleranz.
#[test]
fn waechter_kuerzt_erst_ueber_der_victron_grenze() {
    let r = resolve(json!({}), va(40.0)); // Grenze = Ziel = 27 600 W
    let wb = wallbox(11000.0);
    let mut st = GuardState::new();
    for i in 0..5 {
        let out =
            step(&mut st, &r, fresh(27600.0, Some([9200.0; 3])), std::slice::from_ref(&wb), GuardBattery::default(), f64::from(i) * 2000.0);
        assert!(out.events.is_empty(), "genau an der Victron-Grenze kein Eingriff");
    }
    assert_eq!(st.ceiling_w, Some(27300.0), "Decke = Grenze − 300 W Einregel-Toleranz");
    assert_eq!(st.caps.get("wallbox"), None);
    // Über der harten Grenze (L1 9 300 > 9 200) → sofort, ohne Entprellung: 3 × 100 W → 11 000 − 300 = 10 700 (Node).
    let mut st = GuardState::new();
    let out = step(&mut st, &r, fresh(27700.0, Some([9300.0, 9200.0, 9200.0])), std::slice::from_ref(&wb), GuardBattery::default(), 0.0);
    assert_eq!(st.caps.get("wallbox"), Some(10700.0));
    assert!(matches!(out.events.first(), Some(GuardEvent::Cut { excess_w, max_phase_w: Some(9300.0), .. }) if *excess_w == 300.0));
    // Victron-Grenze gilt je Phase: ohne Phasenwerte meldet der Wächter das (und regelt auf die Gesamtgrenze).
    let mut st = GuardState::new();
    let out = step(&mut st, &r, fresh(27600.0, None), std::slice::from_ref(&wb), GuardBattery::default(), 0.0);
    assert_eq!(out.events, vec![GuardEvent::PhasesMissing]);
}

// Node fable-r1-limit „P1-3: Lesefehler von 2714 — der letzte gültige Wert gilt bis zu seinem Höchstalter weiter“ und
// „P1-3: nach dem Höchstalter fällt die Grenze auf die DVhub-Einstellung zurück, nie auf ‚keine‘“.
#[test]
fn lesefehler_2714_fail_safe() {
    let cfg_v = json!({"manufacturer": "victron"});
    let state = victron_state(40.0, NOW - 70_000.0, Some("modbus timeout"), None);
    let x = victron_limit_extra(&state, NOW, Some(&cfg_v), &mut None);
    assert_eq!((x.phase_limit_a, x.read_error, x.limit_age_ms), (Some(40.0), true, Some(70_000.0)), "Wert der letzten Lesung gilt");
    let r = grid_connection_from_state(Some(&json!({"gridConnection": {"limitKw": 34.5}})), &state, NOW, &mut None);
    assert_eq!((r.limit_w, r.target_w, r.victron_read_error), (Some(27600.0), Some(27600.0), true), "springt nicht auf DVhub");
    assert!(grid_connection_from_state(Some(&json!({})), &state, NOW, &mut None).active, "nur Victron: bleibt aktiv");
    // Über dem Höchstalter: DVhub-Grenze, nie „keine“; ohne DVhub-Grenze regelt DVhub nicht (und sagt es).
    let old = victron_state(40.0, NOW - VICTRON_LIMIT_MAX_AGE_MS - 1000.0, Some("modbus timeout"), None);
    let r = grid_connection_from_state(Some(&json!({"gridConnection": {"limitKw": 34.5}})), &old, NOW, &mut None);
    assert_eq!((r.active, r.limit_w, r.limit_source), (true, Some(34500.0), Some(LimitSource::Dvhub)));
    let r = grid_connection_from_state(Some(&json!({})), &old, NOW, &mut None);
    assert_eq!((r.active, r.reason, r.victron_read_error), (false, Some(GridReason::NotSet), true));
    // Genau am Höchstalter gilt der Wert noch.
    let edge = victron_state(40.0, NOW - VICTRON_LIMIT_MAX_AGE_MS, Some("timeout"), None);
    assert_eq!(victron_limit_extra(&edge, NOW, None, &mut None).phase_limit_a, Some(40.0));
    // −1 (aus) ist keine Grenze; unter 6 A gilt nicht, wird aber gemeldet (P3-5); anderes Profil liest 2714 nicht.
    assert_eq!(victron_limit_extra(&victron_state(-1.0, NOW, None, None), NOW, None, &mut None).phase_limit_a, None);
    let low = victron_limit_extra(&victron_state(4.0, NOW, None, None), NOW, None, &mut None);
    assert_eq!((low.phase_limit_a, low.ignored_a), (None, Some(4.0)));
    let fr = victron_limit_extra(&victron_state(30.0, NOW, None, None), NOW, Some(&json!({"manufacturer": "fronius"})), &mut None);
    assert_eq!((fr.victron_profile, fr.phase_limit_a, fr.limit_w), (false, None, None));
}

// Node fable-r1-limit „P2-4: 40 A bei schwankender Spannung → Grenze auf 100 W, folgt nicht jeder Schwankung“,
// „P2-4: fällt die Spannung wirklich, folgt die Grenze sofort nach unten“ und R3 P2-2 (Wert für EOS stabil).
#[test]
fn victron_hysterese_je_zustand() {
    let mut held = None;
    let mut seen = Vec::new();
    let us = [230.4, 230.1, 229.8, 230.1, 230.4, 229.9, 230.3];
    for i in 0..40 {
        let u = us[i % us.len()];
        let state = victron_state(40.0, NOW, None, Some(volts(u, NOW)));
        let r = grid_connection_from_state(Some(&json!({})), &state, NOW, &mut held);
        let w = r.limit_w.expect("Grenze");
        assert!(w <= 40.0 * 3.0 * u, "nie über der echten Grenze ({w})");
        assert_eq!(w % 100.0, 0.0);
        if !seen.contains(&w) {
            seen.push(w);
        }
    }
    assert!(seen.len() <= 2, "höchstens ein Wechsel ({seen:?})");
    let mut held = None;
    let s233 = victron_state(40.0, NOW, None, Some(volts(233.0, NOW)));
    assert_eq!(grid_connection_from_state(Some(&json!({})), &s233, NOW, &mut held).limit_w, Some(27900.0));
    let s228 = victron_state(40.0, NOW, None, Some(volts(228.0, NOW)));
    assert_eq!(grid_connection_from_state(Some(&json!({})), &s228, NOW, &mut held).limit_w, Some(27300.0), "40 × 684 = 27 360 → 27 300");
    // R3 P2-2: der EOS-Wert bleibt bei Schwankung gleich.
    let mut held = None;
    let cfg = json!({"optimizer": {"allowGridCharge": true, "maxChargeW": 27000}});
    let mut eos = Vec::new();
    for u in [230.4, 230.1, 230.3, 230.2, 230.4] {
        let x = victron_limit_extra(&victron_state(40.0, NOW, None, Some(volts(u, NOW))), NOW, Some(&cfg), &mut held);
        let w = eos_grid_import_limit_w(Some(&cfg), &x.input());
        assert_eq!(w % 100.0, 0.0);
        if !eos.contains(&w) {
            eos.push(w);
        }
    }
    assert_eq!(eos.len(), 1, "ein einziger Wert ({eos:?})");
    // Ohne Merker (anderer Zustand) folgt die Grenze jeder Abrundung – der Merker gehört zum Zustand.
    let a = victron_limit_extra(&victron_state(40.0, NOW, None, Some(volts(230.4, NOW))), NOW, None, &mut None).limit_w;
    let b = victron_limit_extra(&victron_state(40.0, NOW, None, Some(volts(229.8, NOW))), NOW, None, &mut None).limit_w;
    assert_eq!((a, b), (Some(27600.0), Some(27500.0)));
}

// Kein Vektor: phaseVoltagesFromState (Node: grid-connection-victron-margin „Spannung nur frisch und plausibel“).
#[test]
fn phasenspannungen_nur_frisch_und_plausibel() {
    let view = |gv: Value| VictronView::from_json(Some(&json!({"victron": {"gridVoltage": gv}})));
    assert_eq!(phase_voltages_from_state(&view(volts(231.0, NOW)), NOW), Some([Some(231.0); 3]));
    assert_eq!(
        phase_voltages_from_state(&view(json!({"l1": 235, "l2": null, "l3": 400, "updatedAt": NOW - 10_000.0})), NOW),
        Some([Some(235.0), None, None])
    );
    assert_eq!(
        phase_voltages_from_state(&view(volts(231.0, NOW - PHASE_VOLTAGE_MAX_AGE_MS)), NOW),
        Some([Some(231.0); 3]),
        "genau 2 min gilt"
    );
    assert_eq!(phase_voltages_from_state(&view(volts(231.0, NOW - PHASE_VOLTAGE_MAX_AGE_MS - 1.0)), NOW), None, "veraltet");
    assert_eq!(
        phase_voltages_from_state(&view(json!({"l1": 149.9, "l2": 300.1, "l3": 0, "updatedAt": NOW})), NOW),
        None,
        "nichts plausibel"
    );
    assert_eq!(
        phase_voltages_from_state(&view(json!({"l1": "230", "l2": 150, "l3": 300, "updatedAt": NOW})), NOW),
        Some([None, Some(150.0), Some(300.0)]),
        "nur echte Zahlen"
    );
    assert_eq!(phase_voltages_from_state(&view(json!({"l1": 230, "updatedAt": 0})), NOW), None, "ohne Zeit");
    assert_eq!(phase_voltages_from_state(&view(json!({"l1": 230, "updatedAt": "x"})), NOW), None);
    assert_eq!(phase_voltages_from_state(&view(json!(230)), NOW), None, "kein Objekt");
    assert_eq!(phase_voltages_from_state(&VictronView::from_json(None), NOW), None);
    // Gemessene Spannung statt 230 V im Wächter: 40 A × (235 + 230 + 230) = 27 800 W.
    let x = victron_limit_extra(
        &victron_state(40.0, NOW, None, Some(json!({"l1": 235, "l2": null, "l3": 400, "updatedAt": NOW}))),
        NOW,
        None,
        &mut None,
    );
    assert_eq!(x.limit_w, Some(27800.0));
    let r = resolve_grid_connection(None, &x.input());
    assert_eq!(r.phase_limits_w, Some([9400.0, 9200.0, 9200.0]));
}

// Kein Vektor: capSetpointToGridConnection (Node grid-connection.test.js „capPositiveSetpoint senkt nur positive Werte
// über der Decke, nie unter 0“ – derselbe Kern).
#[test]
fn sollwert_deckel_nur_positiv() {
    let cap = |v: Value, c: Value| cap_setpoint_to_grid_connection(Some(&v), Some(&c));
    assert_eq!(cap(json!(34400), json!(28000)), Some(28000.0));
    assert_eq!(cap(json!(20000), json!(28000)), None, "unter der Decke unverändert");
    assert_eq!(cap(json!(-5000), json!(0)), None, "Einspeisung bleibt");
    assert_eq!(cap(json!(3000), json!(-200)), Some(0.0), "nie unter 0");
    assert_eq!(cap(json!(3000), Value::Null), None, "ohne Decke unverändert");
    assert_eq!(cap(json!(28000.4), json!(28000.4)), None, "gleich = nicht drüber");
    assert_eq!(cap(json!(30000), json!(27300.5)), Some(27301.0), "Math.round");
}

// §14a komplett: Wallbox-Grenze aus §14a und Netzanschluss – die kleinste gilt (Node grid-connection-devices/-e2e).
#[test]
fn wallbox_kleinste_grenze_gilt() {
    assert_eq!(wallbox_grid_cap_w(Some(4200.0), Some(8600.0)), Some(4200.0));
    assert_eq!(wallbox_grid_cap_w(Some(9000.0), Some(8600.0)), Some(8600.0));
    assert_eq!(wallbox_grid_cap_w(None, Some(8600.0)), Some(8600.0));
    assert_eq!(wallbox_grid_cap_w(Some(0.0), None), Some(0.0), "0 = Pause zählt");
    assert_eq!(wallbox_grid_cap_w(None, None), None);
}

#[test]
fn konstanten_wie_node() {
    assert_eq!((ENTER_TICKS, RELEASE_TICKS, FAILSAFE_TICKS, DISOBEY_TICKS), (2, 16, 2, 3));
    assert_eq!((RELEASE_MS, HOLD_AFTER_CUT_MS, OBEY_MS, REASSERT_MS), (30_000.0, 60_000.0, 20_000.0, 30_000.0));
    assert_eq!((BATTERY_OBEY_MS, BATTERY_OBEY_SOFT_MS, BATTERY_STUCK_HOLD_MS), (10_000.0, 30_000.0, 900_000.0));
    assert_eq!((METER_MAX_AGE_MS, VICTRON_LIMIT_MAX_AGE_MS, PHASE_VOLTAGE_MAX_AGE_MS), (90_000.0, 300_000.0, 120_000.0));
    assert_eq!((MIN_LIMIT_W, MAX_LIMIT_W, AUTO_MARGIN_MIN_W, EOS_GRID_IMPORT_OFF_W), (2000.0, 2_000_000.0, 1000.0, 1e9));
}

// --- Regeltakt über mehrere Takte (Node grid-connection.test.js, Helfer R/fresh/wallbox/heater/run) ----------------------

fn r29() -> GridConnection {
    resolve(json!({"gridConnection": {"limitKw": 29}}), VictronInput::default()) // Ziel 28 000 W, Grenze 29 000 W
}

fn fresh(import_w: f64, phases: Option<[f64; 3]>) -> GuardMeas {
    GuardMeas { fresh: true, reason: None, import_w, phases_w: phases }
}

fn stale() -> GuardMeas {
    GuardMeas { fresh: false, reason: Some("meter_error".into()), import_w: 0.0, phases_w: None }
}

fn wallbox(current_w: f64) -> GuardDevice {
    GuardDevice {
        id: "wallbox".into(),
        kind: DeviceKind::Load(LoadKind::Wallbox),
        name: Some("Wallbox".into()),
        current_w: Some(current_w),
        measured_w: None,
        max_w: 11000.0,
        min_w: 4140.0,
        three_phase: false,
    }
}

fn heater(current_w: f64) -> GuardDevice {
    GuardDevice {
        id: "heater:h1".into(),
        kind: DeviceKind::Load(LoadKind::Heater),
        name: Some("Heizstab".into()),
        current_w: Some(current_w),
        measured_w: None,
        max_w: 3000.0,
        min_w: 0.0,
        three_phase: false,
    }
}

fn charging(setpoint_w: f64, charge_w: f64) -> GuardBattery {
    GuardBattery { setpoint_w: Some(setpoint_w), charge_w, ..Default::default() }
}

fn step(
    st: &mut GuardState,
    r: &GridConnection,
    meas: GuardMeas,
    devices: &[GuardDevice],
    battery: GuardBattery,
    now_ms: f64,
) -> GuardOutcome {
    guard_step(st, &GuardInput { resolved: r, meas: &meas, devices, battery: &battery, now_ms, wall_now_ms: None, assist_target_w: None })
}

/// Node `run(st, n, args, t0, stepMs = 2000)`.
fn run(
    st: &mut GuardState,
    r: &GridConnection,
    n: u32,
    meas: &GuardMeas,
    devices: &[GuardDevice],
    battery: &GuardBattery,
    t0: f64,
) -> Option<GuardOutcome> {
    (0..n).map(|i| step(st, r, meas.clone(), devices, battery.clone(), t0 + f64::from(i) * 2000.0)).last()
}

// „Akku zuerst: Decke = Regelziel; lädt der Akku, kürzt DVhub keine Wallbox“.
#[test]
fn akku_zuerst_laedt_der_akku_bleibt_die_wallbox() {
    let mut st = GuardState::new();
    let res = run(&mut st, &r29(), 5, &fresh(29500.0, None), &[wallbox(11000.0)], &charging(28000.0, 15000.0), 0.0).expect("Takt");
    assert_eq!(st.ceiling_w, Some(28000.0));
    assert_eq!(st.caps.get("wallbox"), None);
    assert!(res.events.is_empty());
}

// „Akku lädt nicht (mehr): nach zwei Takten über dem Ziel wird die Wallbox gekürzt“ (ENTER_TICKS).
#[test]
fn erst_nach_zwei_takten_kuerzen() {
    let r = r29();
    let mut st = GuardState::new();
    let devs = [wallbox(11000.0), heater(2000.0)];
    let first = step(&mut st, &r, fresh(29000.0, None), &devs, charging(28000.0, 0.0), 0.0);
    assert!(first.events.is_empty(), "ein Takt reicht nicht (Entprellung)");
    let second = step(&mut st, &r, fresh(29000.0, None), &devs, charging(28000.0, 0.0), 2000.0);
    assert_eq!(st.caps.get("wallbox"), Some(10000.0));
    assert_eq!(st.caps.get("heater:h1"), None, "Heizstab erst nach der Wallbox");
    assert!(second.has("wallbox"));
    assert_eq!(second.events.first().map(GuardEvent::type_str), Some("cut"));
}

// „über der harten Grenze: sofort kürzen, ohne Entprellung“ und „unter dem Mindeststrom: Wallbox pausiert, dann der
// Heizstab“ und „nichts mehr steuerbar: Meldung ‚exhausted‘“.
#[test]
fn harte_grenze_mindeststrom_erschoepft() {
    let r = r29();
    let mut st = GuardState::new();
    step(&mut st, &r, fresh(31000.0, None), &[wallbox(11000.0)], GuardBattery::default(), 0.0);
    assert_eq!(st.caps.get("wallbox"), Some(8000.0));
    let mut st = GuardState::new();
    run(&mut st, &r, 2, &fresh(35000.0, None), &[wallbox(11000.0), heater(2000.0)], &GuardBattery::default(), 0.0);
    assert_eq!((st.caps.get("wallbox"), st.caps.get("heater:h1")), (Some(0.0), None));
    run(&mut st, &r, 2, &fresh(30000.0, None), &[wallbox(0.0), heater(2000.0)], &GuardBattery::default(), 30_000.0);
    assert_eq!(st.caps.get("heater:h1"), Some(0.0));
    let mut st = GuardState::new();
    let res = step(&mut st, &r, fresh(33000.0, None), &[wallbox(0.0)], GuardBattery::default(), 0.0);
    assert_eq!(res.events.last(), Some(&GuardEvent::Exhausted { rest_w: 5000.0, import_w: 33000.0 }));
    assert!(step(&mut st, &r, fresh(33000.0, None), &[wallbox(0.0)], GuardBattery::default(), 2000.0).events.is_empty(), "nur einmal");
}

// „Freigabe: erst nach 30 s Luft (Rückschalt-Abstand) und 60 s nach dem Eingriff, ohne Pendeln“.
#[test]
fn freigabe_nach_luft_und_haltezeit() {
    let r = r29();
    let mut st = GuardState::new();
    let none = GuardBattery::default();
    run(&mut st, &r, 2, &fresh(35000.0, None), &[wallbox(11000.0), heater(2000.0)], &none, 0.0);
    assert_eq!(st.caps.get("wallbox"), Some(0.0));
    let cut_at = st.last_cut_at;
    let devs = [wallbox(0.0), heater(2000.0)];
    run(&mut st, &r, RELEASE_TICKS + 5, &fresh(18000.0, None), &devs, &none, cut_at + 2000.0);
    assert_eq!(st.caps.get("wallbox"), Some(0.0), "Haltezeit nach dem Eingriff");
    run(&mut st, &r, 60, &fresh(27200.0, None), &devs, &none, cut_at + HOLD_AFTER_CUT_MS);
    assert_eq!(st.caps.get("wallbox"), Some(0.0), "Luft 800 W < 1 000 W Rückschalt-Abstand");
    let res = run(&mut st, &r, RELEASE_TICKS, &fresh(18000.0, None), &devs, &none, cut_at + 300_000.0).expect("Takt");
    assert_eq!(st.caps.get("wallbox"), Some(9000.0));
    assert_eq!(res.events.last().map(GuardEvent::type_str), Some("raise"));
    // Genau RELEASE_MS: 15 Takte à 2 s = 28 s Luft reichen nicht, der 16. (30 s) gibt frei.
    let mut st = GuardState::new();
    st.caps.set("heater:h1", 0.0);
    st.cap_at.set("heater:h1", 0.0);
    run(&mut st, &r, RELEASE_TICKS - 1, &fresh(10000.0, None), &[heater(0.0)], &none, HOLD_AFTER_CUT_MS);
    assert_eq!(st.caps.get("heater:h1"), Some(0.0), "28 s Luft reichen nicht");
    step(&mut st, &r, fresh(10000.0, None), &[heater(0.0)], none, HOLD_AFTER_CUT_MS + f64::from(RELEASE_TICKS - 1) * 2000.0);
    assert_eq!(st.caps.get("heater:h1"), None, "nach 30 s frei");
}

// „Fail-safe: Zähler gestört → keine neue Last, Akku-Decke = Ziel − Grundlast − laufende Geräte“ und „Grenze gelöscht:
// alle Begrenzungen fallen weg“.
#[test]
fn fail_safe_und_grenze_geloescht() {
    let r = r29();
    let mut st = GuardState::new();
    let devs = [wallbox(11000.0), heater(0.0)];
    let first = step(&mut st, &r, stale(), &devs, GuardBattery::default(), 0.0);
    assert!(first.events.is_empty(), "ein einzelner Lesefehler ist noch kein Fail-safe");
    let res = step(&mut st, &r, stale(), &devs, GuardBattery::default(), 2000.0);
    assert!(st.failsafe);
    assert_eq!(res.events.first(), Some(&GuardEvent::FailsafeOn { reason: "meter_error".into() }));
    assert_eq!((st.caps.get("wallbox"), st.caps.get("heater:h1")), (Some(11000.0), Some(0.0)));
    assert_eq!(st.ceiling_w, Some(16000.0), "28 000 − 1 000 − 11 000 − 0");
    run(&mut st, &r, 100, &stale(), &devs, &GuardBattery::default(), 10_000.0);
    assert_eq!(st.caps.get("heater:h1"), Some(0.0), "im Fail-safe nie Freigabe");
    let back = step(&mut st, &r, fresh(12000.0, None), &devs, GuardBattery::default(), 500_000.0);
    assert_eq!(back.events.first(), Some(&GuardEvent::FailsafeOff));
    assert!(!st.failsafe);
    // Grenze gelöscht.
    let mut st = GuardState::new();
    run(&mut st, &r, 2, &fresh(35000.0, None), &[wallbox(11000.0)], &GuardBattery::default(), 0.0);
    let off = resolve(json!({}), VictronInput::default());
    let res = step(&mut st, &off, stale(), &[], GuardBattery::default(), 10_000.0);
    assert!(st.caps.is_empty());
    assert_eq!(st.ceiling_w, None);
    assert!(res.has("wallbox"));
    assert_eq!(res.events.first(), Some(&GuardEvent::Off { reason: GridReason::NotSet }));
}

// Akku-Hilfe (Nicht-Victron, Entladegrenze): anheben, Akku bekommt BATTERY_OBEY_MS, dann Lasten; zurück auf den Wert
// davor (eigene Vorgabe, nichts anderes wird zurückgesetzt – H-8). Node grid-connection-battery-native (Auszug).
#[test]
fn akku_zuerst_nativ_hebt_entladegrenze_und_gibt_sie_zurueck() {
    let cfg = json!({
        "manufacturer": "bridge-mqtt", "victron": {"transport": "mqtt"},
        "controlWrite": {"maxDischargeW": {"enabled": true}},
        "gridConnection": {"limitKw": 29}
    });
    let r = resolve(cfg, VictronInput::default());
    assert!(r.battery_native && r.battery.discharge && !r.battery.setpoint);
    let bat = |dis: f64| GuardBattery { discharge_w: dis, soc_ok: true, limit_w: Some(0.0), max_w: 10_000.0, ..Default::default() };
    let mut st = GuardState::new();
    // 31 kW Bezug, Ziel 28 kW: Akku hält (Grenze 0) → Grenze auf 3 000 + 200 = 3 200 W, Wallbox bleibt (Akku hat Zeit).
    let out = step(&mut st, &r, fresh(31000.0, None), &[wallbox(11000.0)], bat(0.0), 0.0);
    assert_eq!(st.assist.as_ref().map(|a| (a.value_w, a.base_w)), Some((3200.0, 0.0)));
    assert!(out.has("battery_assist"));
    assert_eq!(st.caps.get("wallbox"), None, "Akku zuerst");
    // Akku folgt (entlädt 3 200 W, Bezug 27 800): Hilfe bleibt, solange der Bezug ohne sie über dem Ziel läge.
    run(&mut st, &r, 40, &fresh(27800.0, None), &[wallbox(11000.0)], &bat(3200.0), 2000.0);
    assert_eq!(st.assist.as_ref().map(|a| a.value_w), Some(3200.0));
    // Last weg (Bezug 20 kW bei 3 200 W Entladung): nach RELEASE_MS und frühestens HOLD_AFTER_CUT_MS zurück auf 0.
    let res = run(&mut st, &r, 40, &fresh(20000.0, None), &[wallbox(11000.0)], &bat(3200.0), 100_000.0).expect("Takt");
    assert!(st.assist.is_none());
    assert_eq!(st.assist_restore, Some(AssistRestore { value_w: Some(0.0) }), "Wert davor zurück");
    assert!(res.events.is_empty() || res.events.iter().all(|e| e.type_str() != "cut"));
    // Ladestand nicht ok: Hilfe endet sofort (mit Zurückschreiben).
    let mut st = GuardState::new();
    step(&mut st, &r, fresh(31000.0, None), &[], bat(0.0), 0.0);
    let out = step(&mut st, &r, fresh(31000.0, None), &[], GuardBattery { soc_ok: false, ..bat(0.0) }, 2000.0);
    assert!(st.assist.is_none());
    assert!(out.events.iter().any(|e| matches!(e, GuardEvent::AssistEnd { reason: AssistEndReason::Soc, restore_w: Some(0.0), .. })));
}

// Ungehorsam: Wallbox zieht trotz Deckel deutlich mehr → nach Befolgungszeit und DISOBEY_TICKS Takten erzwungen neu
// senden, höchstens alle REASSERT_MS (Christin 07.11.2026: Grenze nie überschreiten).
#[test]
fn ungehorsame_wallbox_wird_erzwungen_neu_gedeckelt() {
    let r = r29();
    let t0 = 1_000_000.0;
    let mut st = GuardState::new();
    st.caps.set("wallbox", 6000.0);
    st.cap_at.set("wallbox", t0);
    st.cut_from.set("wallbox", 11000.0);
    st.last_cut_at = t0;
    let devs = [wallbox(11000.0)];
    let mut forced = Vec::new();
    for i in 0..40u32 {
        let t = t0 + OBEY_MS + 2000.0 + f64::from(i) * 2000.0;
        let out = step(&mut st, &r, fresh(27500.0, None), &devs, GuardBattery::default(), t);
        if out.events.iter().any(|e| e.type_str() == "reassert") {
            assert_eq!(out.changed, vec![Changed::Device(DeviceKind::Load(LoadKind::Wallbox))]);
            forced.push(t - t0);
        }
    }
    // Node: dritter Takt nach der Befolgungszeit, dann alle 30 s.
    assert_eq!(forced, vec![26000.0, 56000.0, 86000.0]);
    assert!(forced.windows(2).all(|w| w[1] - w[0] >= REASSERT_MS));
    assert_eq!(st.caps.get("wallbox"), Some(6000.0), "Deckel bleibt");
}

// Haltezeit nach dem Eingriff (HOLD_AFTER_CUT_MS): Luft ist ab dem ersten Takt da, RELEASE_MS ist nach 32 s erfüllt –
// frei erst genau 60 s nach dem Kürzen (Node-Lauf: Freigabe bei t0 + 60 000, vorher kein Ereignis).
#[test]
fn freigabe_fruehestens_nach_der_haltezeit() {
    let r = r29();
    let t0 = 1_000_000.0;
    let mut st = GuardState::new();
    step(&mut st, &r, fresh(31000.0, None), &[wallbox(11000.0)], GuardBattery::default(), t0);
    assert_eq!((st.caps.get("wallbox"), st.last_cut_at), (Some(8000.0), t0));
    let mut t = t0 + 2000.0;
    while t <= t0 + 62_000.0 {
        let out = step(&mut st, &r, fresh(16000.0, None), &[wallbox(8000.0)], GuardBattery::default(), t);
        if t < t0 + HOLD_AFTER_CUT_MS {
            assert!(out.events.is_empty(), "vor der Haltezeit nichts ({})", t - t0);
        } else if t == t0 + HOLD_AFTER_CUT_MS {
            assert!(matches!(out.events.as_slice(), [GuardEvent::Release { import_w, .. }] if *import_w == 16000.0));
        }
        t += 2000.0;
    }
    assert_eq!(st.caps.get("wallbox"), None);
}

// Review 6dfe27c (P2): einphasiges Gerät, dreiphasige Akku-Entlastung, riesige Ladeleistung – die Schranke muss die
// Entlastung auf der eigenen Phase des Geräts mitrechnen (x ≤ 1,5·d), sonst zählt die Suche Milliarden Schritte ab.
#[test]
fn riesige_ladeleistung_einphasig_haengt_nicht() {
    let r = resolve(json!({"gridConnection": {"limitKw": 29, "phaseLimitA": 40, "batteryPhases": "three"}}), VictronInput::default());
    assert!(r.phase_target_w.is_some(), "Phasengrenze aktiv");
    for charge in [1e15, 1e12, 30_000.0] {
        let mut st = GuardState::new();
        st.caps.set("wallbox", 0.0);
        st.cap_at.set("wallbox", 0.0);
        st.cut_from.set("wallbox", 11000.0);
        let bat = GuardBattery { setpoint_w: Some(28000.0), charge_w: charge, ..Default::default() };
        let t = std::time::Instant::now();
        step(&mut st, &r, fresh(0.0, Some([0.0; 3])), &[wallbox(0.0)], bat, 1_000_000.0);
        assert!(t.elapsed().as_secs_f64() < SUCHE_MAX_S, "Ladeleistung {charge}: Suche zu lang");
        assert!(st.under_since.is_some(), "Ladeleistung {charge}: Phasen haben Luft, Freigabe-Takt beginnt");
    }
}

// Review 6dfe27c (P3): Rücknahme der Akku-Hilfe mit unsinniger Entladeleistung – die Suche endet bei MAX_SEARCH_W.
#[test]
fn ruecknahme_akku_hilfe_riesige_entladung_haengt_nicht() {
    let cfg = json!({
        "manufacturer": "bridge-mqtt", "victron": {"transport": "mqtt"},
        "controlWrite": {"maxDischargeW": {"enabled": true}},
        "gridConnection": {"limitKw": 29}
    });
    let r = resolve(cfg, VictronInput::default());
    assert!(r.battery_native && r.battery.discharge);
    // Angehoben auf 3e15 W, der Akku gibt 2e15 W ab, der Zähler zeigt −1e15 W: die Rücknahme-Suche endet bei
    // MAX_SEARCH_W (2^20 × 100 W) – das Ergebnis zeigt, dass gekappt wurde (Node fände ≈ 1e15 W).
    let mut st = GuardState::new();
    st.assist = Some(Assist { value_w: 3e15, base_w: 0.0, since: 0.0, raised_at: 0.0, seq: 0.0, room_since: None, lower_since: None });
    let bat = GuardBattery { discharge_w: 2e15, soc_ok: true, limit_w: Some(3e15), max_w: 10_000.0, ..Default::default() };
    let t0 = 1_000_000.0;
    let t = std::time::Instant::now();
    step(&mut st, &r, fresh(-1e15, None), &[wallbox(11000.0)], bat.clone(), t0);
    assert!(t.elapsed().as_secs_f64() < SUCHE_MAX_S, "Rücknahme-Suche zu lang");
    assert_eq!(st.assist.as_ref().and_then(|a| a.lower_since), Some(t0), "Rücknahme vorgemerkt");
    step(&mut st, &r, fresh(-1e15, None), &[wallbox(11000.0)], bat, t0 + RELEASE_MS);
    let max_search_w = 1_048_576.0 * 100.0;
    let want = ((2e15 - max_search_w) / 100.0f64).ceil() * 100.0;
    assert_eq!(st.assist.as_ref().map(|a| a.value_w), Some(want), "gesenkt um genau die gekappte Suche");
}

// Bewusste Abweichung: Node `maxFit` sucht bei unendlicher Luft (nicht endlicher Messwert) endlos; Rust findet dann
// keine passende Freigabe und kehrt zurück (Grenze bleibt).
#[test]
fn unendliche_luft_haengt_nicht_und_gibt_nichts_frei() {
    let r = resolve(json!({"gridConnection": {"limitKw": 29, "phaseLimitA": 40}}), VictronInput::default());
    let mut st = GuardState::new();
    st.caps.set("wallbox", 0.0);
    st.cap_at.set("wallbox", 0.0);
    st.cut_from.set("wallbox", 11000.0);
    let out = step(&mut st, &r, fresh(f64::NEG_INFINITY, Some([0.0; 3])), &[wallbox(0.0)], GuardBattery::default(), 1_000_000.0);
    assert!(out.events.is_empty());
    assert_eq!((st.caps.get("wallbox"), st.under_since), (Some(0.0), None));
}

/// Zeitgrenze der Hänge-Tests: nativ 2 s; auf armv7 (CI-Stufe unter qemu im Debug-Bau, dort braucht das
/// Sicherheitsnetz von 2^20 Versuchen einige Sekunden) 60 s. Ohne Schranke dauert dieselbe Suche Stunden.
const SUCHE_MAX_S: f64 = if cfg!(target_arch = "arm") { 60.0 } else { 2.0 };

// Review 9cab7a2 (P2): auch eine riesige ENDLICHE Luft (unsinniger Netzbezug −1e30 W) darf die Suche nicht hängen
// lassen. Die Schranke aus den Phasen begrenzt sie: einphasig passt höchstens die kleinste Phasen-Luft.
#[test]
fn riesige_endliche_luft_haengt_nicht() {
    let r = resolve(json!({"gridConnection": {"limitKw": 29, "phaseLimitA": 40}}), VictronInput::default());
    // ≥ 2^53 Schritte: keine Freigabe (Node hinge); darunter dasselbe Ergebnis wie Node nach seiner langen Suche –
    // die Phasen haben Luft, der Freigabe-Takt beginnt.
    for (import, frei) in [(-1e30, false), (-1e17, true), (-2e9, true), (-40_000.0, true)] {
        let mut st = GuardState::new();
        st.caps.set("wallbox", 0.0);
        st.cap_at.set("wallbox", 0.0);
        st.cut_from.set("wallbox", 11000.0);
        let t = std::time::Instant::now();
        step(&mut st, &r, fresh(import, Some([0.0; 3])), &[wallbox(0.0)], GuardBattery::default(), 1_000_000.0);
        assert!(t.elapsed().as_secs_f64() < SUCHE_MAX_S, "Bezug {import}: Suche zu lang");
        assert_eq!(st.under_since.is_some(), frei, "Bezug {import}");
    }
}

// Fail-safe: Ein Auto zieht stets etwas weniger als angeboten. Die Grenze wird einmal eingefroren, nicht nachgeführt.
#[test]
fn fail_safe_drosselt_die_wallbox_nicht_bis_zum_stopp() {
    let r = r29();
    let mut st = GuardState::new();
    let mut zieht = 10_800.0;
    for i in 0..60 {
        step(&mut st, &r, stale(), &[wallbox(zieht)], GuardBattery::default(), f64::from(i) * 2000.0);
        if let Some(c) = st.caps.get("wallbox") {
            zieht = c * 0.98;
        }
    }
    assert_eq!(st.caps.get("wallbox"), Some(10_800.0));
    // Ein Gerät, das gerade zieht, bekommt mindestens seine Mindestleistung; eines, das ruht, bleibt bei 0.
    let mut st = GuardState::new();
    run(&mut st, &r, 10, &stale(), &[wallbox(3680.0), heater(0.0)], &GuardBattery::default(), 0.0);
    assert_eq!((st.caps.get("wallbox"), st.caps.get("heater:h1")), (Some(4140.0), Some(0.0)));
}

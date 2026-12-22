//! Abspieltest: reine Exporte von Node `services/peak-shaving/index.js` (@84694cce) gegen
//! `dvhub_control::peak_shaving`.
//!
//! Alle elf aufgezeichneten Exporte haben ein Gegenstück; der Dienst `createPeakShaving` (Zeitgeber, Datenbank) ist im
//! Hook ausgenommen, ebenso `knownMaxDischargeW` (Uhr als Rückruf-Argument; Handtests im Modul). Die Uhr kommt aus
//! `ext` (`Date.now`) bei `peakShavingTelemetry`, `peakBillingReport` und `peakPeriods` ohne Zeitargument;
//! `peakBillingReport` fragt die Monatswerte über den aufgezeichneten Rückruf `getPeakBillingMonths` ab. `dischargeStep` verändert seinen Zustand `d` (`argsAfter`): verglichen wird der
//! getypte Zustand danach, und dass Node nichts außer `over`/`under`/`waiting` angefasst hat. Zwischenergebnisse, die
//! Node als Objekt weiterreicht (`resolved`, `tel`, `known`), liest der Test streng in die Rust-Typen ein und prüft, dass
//! sie verlustfrei zurück in die Node-Form gehen.

mod common;

use common::{arg, js_time_ms, num, opt_num, plain, plain_nonfinite_as_string, who};
use dvhub_config::js::{to_js_string, to_number, truthy};
use dvhub_control::import_limit::finite_value;
use dvhub_control::peak_shaving::{
    BillingReportStep, BudgetBattery, ClampMode, DischargeAction, DischargeInput, DischargeState, InactiveReason, KnownFrom,
    KnownMaxDischarge, LastWrite, Lever, PeakShaving, RawDecode, SocReason, Telemetry, TelemetryInputs, budget_battery_input,
    builtin_spec_valid, clamp_grid_setpoint, decode_max_discharge_raw, discharge_step, eos_peak_shaving_target_w,
    peak_billing_report_finish, peak_billing_report_start, peak_periods, peak_shaving_status_text, peak_shaving_telemetry,
    resolve_peak_shaving,
};
use dvhub_vectors::{Cursor, Outcome, Pin, Vector, as_f64, diff, is_undefined, load, same, tag};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const MODUL: &str = "services/peak-shaving/index.js";
const EXPORTE: [&str; 11] = [
    "resolvePeakShaving",
    "builtinSpecValid",
    "peakShavingStatusText",
    "peakShavingTelemetry",
    "clampGridSetpoint",
    "decodeMaxDischargeRaw",
    "dischargeStep",
    "peakPeriods",
    "eosPeakShavingTargetW",
    "peakBillingReport",
    "budgetBatteryInput",
];
/// Ohne Gegenstück (Dienst mit Zeitgeber und Datenbank; im Hook per `exclude` ausgenommen).
const DIENST: &str = "createPeakShaving";
/// Schlüssel, die der Dienst an das Ergebnis von `resolvePeakShaving` hängt (`adapted()`/`control()`, P1/P3) – Lagebild,
/// Deckel und Entlade-Freigabe lesen sie nicht (nur `active`, `reason`, `limitW`, `targetW`, `releaseHysteresisW`,
/// `minSocPct`, `extraFloorPct`; `limitW`/`targetW` sind dort schon die angepassten Werte).
const ANGEPASST: [&str; 6] = ["adaptScope", "adaptedFrom", "budget", "configuredLimitW", "configuredTargetW", "reachedPeakW"];
/// Stellen im Laufzeitzustand, an denen ein nicht endlicher Wert als Zeichenkette (`"NaN"`) abgespielt werden darf:
/// Node liest sie nur über `Number(x)` (`gridImportW`: `x != null && Number.isFinite(Number(x))`), nie als
/// Wahrheitswert.
const NAN_ALS_TEXT_OK: [&str; 1] = ["victron.gridImportW"];
/// Schlüssel von `d`, die `dischargeStep` setzen darf.
const D_SCHREIBT: [&str; 3] = ["over", "under", "waiting"];

// --- Node-Form ↔ Rust-Typen (streng: fehlende oder fremde Werte sind ein Fehler) ---------------------------------------

fn obj<'a>(v: &'a Value, what: &str) -> Result<&'a Map<String, Value>, String> {
    v.as_object().ok_or_else(|| format!("{what}: kein Objekt: {v}"))
}

fn key<'a>(o: &'a Map<String, Value>, k: &str, what: &str) -> Result<&'a Value, String> {
    o.get(k).ok_or_else(|| format!("{what}.{k} fehlt"))
}

fn boolean(o: &Map<String, Value>, k: &str, what: &str) -> Result<bool, String> {
    key(o, k, what)?.as_bool().ok_or_else(|| format!("{what}.{k} kein Wahrheitswert"))
}

fn number(o: &Map<String, Value>, k: &str, what: &str) -> Result<f64, String> {
    as_f64(key(o, k, what)?).ok_or_else(|| format!("{what}.{k} keine Zahl"))
}

fn opt_number(o: &Map<String, Value>, k: &str, what: &str) -> Result<Option<f64>, String> {
    match key(o, k, what)? {
        Value::Null => Ok(None),
        x => as_f64(x).map(Some).ok_or_else(|| format!("{what}.{k} weder Zahl noch null")),
    }
}

fn name<T>(o: &Map<String, Value>, k: &str, what: &str, parse: fn(&str) -> Option<T>) -> Result<Option<T>, String> {
    match key(o, k, what)? {
        Value::Null => Ok(None),
        Value::String(s) => parse(s).map(Some).ok_or_else(|| format!("{what}.{k} unbekannt: {s}")),
        x => Err(format!("{what}.{k} kein Name: {x}")),
    }
}

fn ps_of(v: &Value) -> Result<PeakShaving, String> {
    let w = "ps";
    let o = obj(v, w)?;
    Ok(PeakShaving {
        enabled: boolean(o, "enabled", w)?,
        configured: boolean(o, "configured", w)?,
        supported: boolean(o, "supported", w)?,
        active: boolean(o, "active", w)?,
        manufacturer: key(o, "manufacturer", w)?.as_str().ok_or("ps.manufacturer kein Text")?.to_string(),
        lever: name(o, "lever", w, Lever::from_name)?.ok_or("ps.lever null")?,
        lever_text: key(o, "leverText", w)?.as_str().ok_or("ps.leverText kein Text")?.to_string(),
        builtin_available: boolean(o, "builtinAvailable", w)?,
        limit_w: opt_number(o, "limitW", w)?,
        margin_w: number(o, "marginW", w)?,
        target_w: opt_number(o, "targetW", w)?,
        release_hysteresis_w: number(o, "releaseHysteresisW", w)?,
        min_soc_pct: opt_number(o, "minSocPct", w)?,
        billing_15min: boolean(o, "billing15min", w)?,
        adapt_to_reached_peak: boolean(o, "adaptToReachedPeak", w)?,
        reason: name(o, "reason", w, InactiveReason::from_name)?,
        extra_floor_pct: match o.get("extraFloorPct") {
            None => None,
            Some(_) => Some(number(o, "extraFloorPct", w)?),
        },
    })
}

fn ps_json(p: &PeakShaving) -> Value {
    let mut v = json!({
        "enabled": p.enabled, "configured": p.configured, "supported": p.supported, "active": p.active,
        "manufacturer": p.manufacturer, "lever": p.lever.as_str(), "leverText": p.lever_text,
        "builtinAvailable": p.builtin_available, "limitW": opt_num(p.limit_w), "marginW": num(p.margin_w),
        "targetW": opt_num(p.target_w), "releaseHysteresisW": num(p.release_hysteresis_w),
        "minSocPct": opt_num(p.min_soc_pct), "billing15min": p.billing_15min, "adaptToReachedPeak": p.adapt_to_reached_peak,
        "reason": p.reason.map(InactiveReason::as_str),
    });
    if let Some(x) = p.extra_floor_pct {
        v["extraFloorPct"] = num(x);
    }
    v
}

/// Ergebnis von `resolvePeakShaving` ggf. mit den Schlüsseln des Dienstes ([`ANGEPASST`]): diese fallen weg.
fn ps_lagebild(v: &Value) -> Result<PeakShaving, String> {
    let mut o = obj(v, "ps")?.clone();
    for k in ANGEPASST {
        o.remove(k);
    }
    rund(&Value::Object(o), ps_of, ps_json)
}

fn tel_of(v: &Value) -> Result<Telemetry, String> {
    let w = "tel";
    let o = obj(v, w)?;
    Ok(Telemetry {
        soc_ok: boolean(o, "socOk", w)?,
        soc_reason: name(o, "socReason", w, SocReason::from_name)?,
        soc: opt_number(o, "soc", w)?,
        floor_pct: number(o, "floorPct", w)?,
        load_known: boolean(o, "loadKnown", w)?,
        load_w: opt_number(o, "loadW", w)?,
        pv_w: number(o, "pvW", w)?,
        net_load_w: opt_number(o, "netLoadW", w)?,
        meter_fresh: boolean(o, "meterFresh", w)?,
        import_w: opt_number(o, "importW", w)?,
        battery_discharge_w: number(o, "batteryDischargeW", w)?,
        battery_fresh: boolean(o, "batteryFresh", w)?,
    })
}

fn tel_json(t: &Telemetry) -> Value {
    json!({
        "socOk": t.soc_ok, "socReason": t.soc_reason.map(SocReason::as_str), "soc": opt_num(t.soc),
        "floorPct": num(t.floor_pct), "loadKnown": t.load_known, "loadW": opt_num(t.load_w), "pvW": num(t.pv_w),
        "netLoadW": opt_num(t.net_load_w), "meterFresh": t.meter_fresh, "importW": opt_num(t.import_w),
        "batteryDischargeW": num(t.battery_discharge_w), "batteryFresh": t.battery_fresh,
    })
}

fn known_of(v: &Value) -> Result<KnownMaxDischarge, String> {
    let w = "known";
    let o = obj(v, w)?;
    let from = name(o, "from", w, KnownFrom::from_name)?.ok_or("known.from null")?;
    let readback = matches!(from, KnownFrom::Readback | KnownFrom::OwnReadback);
    Ok(KnownMaxDischarge {
        value: number(o, "value", w)?,
        from,
        at: number(o, "at", w)?,
        mono: opt_number(o, "mono", w)?,
        tick: if from == KnownFrom::OwnReadback { opt_number(o, "tick", w)? } else { None },
        ambiguous_zero: readback && boolean(o, "ambiguousZero", w)?,
        source: match (from, o.get("source")) {
            (KnownFrom::OwnWrite, Some(Value::String(s))) => Some(s.clone()),
            (KnownFrom::OwnWrite, Some(x)) if is_undefined(x) => None,
            (KnownFrom::OwnWrite, x) => return Err(format!("known.source nicht vorgesehen: {x:?}")),
            _ => None,
        },
    })
}

fn known_json(k: &KnownMaxDischarge) -> Value {
    let mut m = Map::new();
    m.insert("value".into(), num(k.value));
    m.insert("from".into(), json!(k.from.as_str()));
    m.insert("at".into(), num(k.at));
    m.insert("mono".into(), opt_num(k.mono));
    match k.from {
        KnownFrom::OwnReadback => {
            m.insert("tick".into(), opt_num(k.tick));
            m.insert("ambiguousZero".into(), json!(k.ambiguous_zero));
        }
        KnownFrom::Readback => {
            m.insert("ambiguousZero".into(), json!(k.ambiguous_zero));
        }
        KnownFrom::OwnWrite => {
            m.insert("source".into(), k.source.as_ref().map_or_else(|| json!({"$undefined": true}), |s| json!(s)));
        }
    }
    Value::Object(m)
}

fn action_json(a: &DischargeAction) -> Value {
    match a {
        DischargeAction::Lift { value_w } | DischargeAction::Raise { value_w } => json!({"type": a.kind(), "valueW": num(*value_w)}),
        DischargeAction::Restore { reason } => json!({"type": "restore", "reason": reason.as_str()}),
        DischargeAction::None | DischargeAction::Superseded => json!({"type": a.kind()}),
    }
}

/// Streng einlesen und verlustfrei zurück: sonst übersähe der Test ein Feld.
fn rund<T>(v: &Value, of: fn(&Value) -> Result<T, String>, back: fn(&T) -> Value) -> Result<T, String> {
    let t = of(v)?;
    let r = back(&t);
    if !same(&r, v) {
        return Err(format!("Rust-Typ nicht verlustfrei: {}", diff(&r, v).unwrap_or_default()));
    }
    Ok(t)
}

// --- Abspielen -----------------------------------------------------------------------------------------------------------

/// Ergebnis eines Abspielens.
struct Spiel {
    got: Value,
    /// `dischargeStep`: Rust-Zustand `d` nach dem Takt.
    d_after: Option<DischargeState>,
    /// Stellen mit nicht endlichem Wert, die als Zeichenkette abgespielt wurden.
    nan_als_text: usize,
}

fn uhr(v: &Vector) -> Result<f64, String> {
    let mut cur = Cursor::new(v.function.clone(), &v.ext);
    let now = as_f64(cur.clock("Date.now").map_err(|e| e.to_string())?).ok_or("Uhr ohne Zahl")?;
    cur.finish().map_err(|e| e.to_string())?;
    Ok(now)
}

fn keine_uhr(v: &Vector) -> Result<(), String> {
    Cursor::new(v.function.clone(), &v.ext).finish().map_err(|e| e.to_string())
}

fn rust(v: &Vector) -> Result<Spiel, String> {
    let mut nan_als_text = 0;
    let mut d_after = None;
    let got = match v.function.as_str() {
        "resolvePeakShaving" => {
            keine_uhr(v)?;
            ps_json(&resolve_peak_shaving(arg(v, 0)?.as_ref()))
        }
        "peakShavingStatusText" => {
            keine_uhr(v)?;
            let r = arg(v, 0)?;
            let ps = match r.as_ref() {
                Some(x) if truthy(Some(x)) => Some(rund(x, ps_of, ps_json)?),
                _ => None,
            };
            json!(peak_shaving_status_text(ps.as_ref()))
        }
        "peakShavingTelemetry" => {
            let (state, stellen) = match v.args.first() {
                Some(a) => plain_nonfinite_as_string(a)?,
                None => (None, Vec::new()),
            };
            if let Some(s) = stellen.iter().find(|s| !NAN_ALS_TEXT_OK.contains(&s.as_str())) {
                return Err(format!("nicht endlicher Wert an {s}: als Zeichenkette nicht gleichwertig"));
            }
            nan_als_text = stellen.len();
            let resolved = match arg(v, 2)? {
                Some(x) if truthy(Some(&x)) => Some(ps_lagebild(&x)?),
                _ => None,
            };
            let now = match arg(v, 3)? {
                Some(x) => {
                    keine_uhr(v)?;
                    to_number(Some(&x))
                }
                None => uhr(v)?,
            };
            let inp = TelemetryInputs::from_json(state.as_ref(), arg(v, 1)?.as_ref());
            tel_json(&peak_shaving_telemetry(&inp, resolved.as_ref(), now))
        }
        "clampGridSetpoint" => {
            keine_uhr(v)?;
            let raw = v.args.first().cloned().unwrap_or_else(|| json!({"$undefined": true}));
            let value = to_number(arg(v, 0)?.as_ref());
            let ps = ps_lagebild(&arg(v, 1)?.ok_or("resolved fehlt")?)?;
            let tel = match arg(v, 2)? {
                None | Some(Value::Null) => None,
                Some(x) => Some(rund(&x, tel_of, tel_json)?),
            };
            let r = clamp_grid_setpoint(value, &ps, tel.as_ref());
            // Ohne Deckel gibt Node den Eingangswert unverändert zurück (auch keine Zahl) – Rust muss `Number(wert)` liefern.
            let out = if r.clamped {
                num(r.value)
            } else if r.value.to_bits() == value.to_bits() {
                raw
            } else {
                return Err(format!("ohne Deckel verändert: {} → {}", value, r.value));
            };
            json!({"value": out, "clamped": r.clamped, "mode": r.mode.map(ClampMode::as_str), "reason": r.reason.map(|x| x.as_str())})
        }
        "builtinSpecValid" => {
            keine_uhr(v)?;
            json!(builtin_spec_valid(arg(v, 0)?.as_ref()))
        }
        "eosPeakShavingTargetW" => {
            keine_uhr(v)?;
            opt_num(eos_peak_shaving_target_w(arg(v, 0)?.as_ref()))
        }
        "budgetBatteryInput" => {
            keine_uhr(v)?;
            let tel = match arg(v, 1)? {
                None | Some(Value::Null) => None,
                Some(x) => Some(tel_teil(&x)?),
            };
            let live = match arg(v, 2)? {
                None => None,
                Some(o) => finite_value(o.get("liveLimitW")),
            };
            budget_json(&budget_battery_input(arg(v, 0)?.as_ref(), tel.as_ref(), live))
        }
        "peakBillingReport" => billing_report(v)?,
        "decodeMaxDischargeRaw" => {
            keine_uhr(v)?;
            if v.args.get(1) == Some(&Value::Null) {
                return Err("conf = null: Node wirft (TypeError) – nicht vorgesehen".into());
            }
            let conf = RawDecode::from_json(arg(v, 1)?.as_ref());
            opt_num(decode_max_discharge_raw(to_number(arg(v, 0)?.as_ref()), &conf))
        }
        "dischargeStep" => {
            keine_uhr(v)?;
            let mut d = DischargeState::from_json(Some(&arg(v, 0)?.ok_or("d fehlt")?));
            let o = arg(v, 1)?.ok_or("Optionen fehlen")?;
            let o = obj(&o, "Optionen")?;
            let ps_v = key(o, "ps", "Optionen")?;
            let ps = if ps_v.get("enabled").is_some() { ps_lagebild(ps_v)? } else { ps_entlade_teil(ps_v)? };
            let tel_v = key(o, "tel", "Optionen")?;
            let tel = if tel_v.get("loadKnown").is_some() { rund(tel_v, tel_of, tel_json)? } else { tel_entlade_teil(tel_v)? };
            let known = match o.get("known") {
                None | Some(Value::Null) => None,
                Some(k) => Some(rund(k, known_of, known_json)?),
            };
            let last_write = LastWrite::from_json(o.get("lastWrite"));
            let inp = DischargeInput {
                ps: &ps,
                tel: &tel,
                known: known.as_ref(),
                paused: truthy(o.get("paused")),
                cap_w: to_number(o.get("capW")),
                last_write: last_write.as_ref(),
                readback_supported: truthy(o.get("readbackSupported")),
            };
            let act = discharge_step(&mut d, &inp);
            d_after = Some(d);
            action_json(&act)
        }
        "peakPeriods" => {
            match arg(v, 1)? {
                None => {}
                Some(Value::String(z)) if z == "Europe/Berlin" => {}
                Some(z) => return Err(format!("Zeitzone {z} – Rust kennt nur Europe/Berlin (P5-3)")),
            }
            let now = match arg(v, 0)? {
                Some(_) => {
                    keine_uhr(v)?;
                    js_time_ms(v.args.first())?
                }
                None => uhr(v)?,
            };
            let p = peak_periods(now).ok_or("Rust: ungültige Zeit (Node würfe RangeError)")?;
            json!({"month": {"start": p.month.start, "end": p.month.end}, "year": {"start": p.year.start, "end": p.year.end}})
        }
        f => return Err(format!("unbekannter Export {f}")),
    };
    Ok(Spiel { got, d_after, nan_als_text })
}

/// Teil-Auflösung, wie ein Test sie `dischargeStep` direkt übergibt (Neuzug: `test/monotone-stempel-erzeuger`
/// mit `{ limitW, targetW }`): nur die Schlüssel, die `dischargeStep` liest; fehlende wie in Node (`active` falsch,
/// Zahlen `undefined` → Vergleiche falsch wie NaN). Fremde Schlüssel sind ein Fehler.
fn ps_entlade_teil(v: &Value) -> Result<PeakShaving, String> {
    const LIEST: [&str; 5] = ["active", "reason", "limitW", "targetW", "releaseHysteresisW"];
    let o = obj(v, "ps")?;
    if let Some(k) = o.keys().find(|k| !LIEST.contains(&k.as_str())) {
        return Err(format!("ps.{k}: von dischargeStep nicht gelesen – Test erweitern"));
    }
    let zahl = |k: &str| o.get(k).map_or(Ok(f64::NAN), |x| as_f64(x).ok_or(format!("ps.{k} keine Zahl")));
    let mut ps = resolve_peak_shaving(None);
    ps.active = o.get("active") == Some(&Value::Bool(true));
    ps.reason = match o.get("reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(r)) => Some(InactiveReason::from_name(r).ok_or_else(|| format!("ps.reason unbekannt: {r}"))?),
        Some(x) => return Err(format!("ps.reason kein Name: {x}")),
    };
    ps.limit_w = Some(zahl("limitW")?);
    ps.target_w = Some(zahl("targetW")?);
    ps.release_hysteresis_w = zahl("releaseHysteresisW")?;
    Ok(ps)
}

/// Teil-Lagebild für `dischargeStep` (wie [`ps_entlade_teil`]): fehlende Wahrheitswerte falsch, Zahlen NaN.
fn tel_entlade_teil(v: &Value) -> Result<Telemetry, String> {
    const LIEST: [&str; 6] = ["socOk", "socReason", "soc", "meterFresh", "importW", "batteryDischargeW"];
    let o = obj(v, "tel")?;
    if let Some(k) = o.keys().find(|k| !LIEST.contains(&k.as_str())) {
        return Err(format!("tel.{k}: von dischargeStep nicht gelesen – Test erweitern"));
    }
    let zahl = |k: &str| o.get(k).map_or(Ok(f64::NAN), |x| as_f64(x).ok_or(format!("tel.{k} keine Zahl")));
    Ok(Telemetry {
        soc_ok: o.get("socOk") == Some(&Value::Bool(true)),
        soc_reason: match o.get("socReason") {
            None | Some(Value::Null) => None,
            Some(Value::String(r)) => Some(SocReason::from_name(r).ok_or_else(|| format!("tel.socReason unbekannt: {r}"))?),
            Some(x) => return Err(format!("tel.socReason kein Name: {x}")),
        },
        soc: match o.get("soc") {
            None | Some(Value::Null) => None,
            Some(x) => Some(as_f64(x).ok_or("tel.soc keine Zahl")?),
        },
        floor_pct: 0.0,
        load_known: false,
        load_w: None,
        pv_w: 0.0,
        net_load_w: None,
        meter_fresh: o.get("meterFresh") == Some(&Value::Bool(true)),
        import_w: Some(zahl("importW")?),
        battery_discharge_w: zahl("batteryDischargeW")?,
        battery_fresh: false,
    })
}

/// Teil-Lagebild, wie die Budget-Tests es übergeben: nur die Schlüssel, die `budgetBatteryInput` liest (fehlende wie
/// in Node: `socOk`/`batteryFresh` falsch, `soc` null, `floorPct` 0). Fremde Schlüssel sind ein Fehler.
fn tel_teil(v: &Value) -> Result<Telemetry, String> {
    const LIEST: [&str; 6] = ["socOk", "socReason", "soc", "floorPct", "batteryFresh", "batteryDischargeW"];
    let o = obj(v, "tel")?;
    if let Some(k) = o.keys().find(|k| !LIEST.contains(&k.as_str())) {
        return Err(format!("tel.{k}: von budgetBatteryInput nicht gelesen – Test erweitern"));
    }
    Ok(Telemetry {
        soc_ok: o.get("socOk") == Some(&Value::Bool(true)),
        soc_reason: match o.get("socReason") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(SocReason::from_name(s).ok_or_else(|| format!("tel.socReason unbekannt: {s}"))?),
            Some(x) => return Err(format!("tel.socReason kein Name: {x}")),
        },
        soc: match o.get("soc") {
            None | Some(Value::Null) => None,
            Some(x) => Some(as_f64(x).ok_or("tel.soc keine Zahl")?),
        },
        floor_pct: o.get("floorPct").map_or(Ok(0.0), |x| as_f64(x).ok_or("tel.floorPct keine Zahl"))?,
        load_known: false,
        load_w: None,
        pv_w: 0.0,
        net_load_w: None,
        meter_fresh: false,
        import_w: None,
        battery_discharge_w: o.get("batteryDischargeW").map_or(f64::NAN, |x| to_number(Some(x))),
        battery_fresh: o.get("batteryFresh") == Some(&Value::Bool(true)),
    })
}

fn budget_json(b: &BudgetBattery) -> Value {
    json!({
        "socOk": b.soc_ok, "socReason": b.soc_reason, "soc": opt_num(b.soc), "floorPct": num(b.floor_pct),
        "dischargeW": opt_num(b.discharge_w), "maxDischargeW": opt_num(b.max_discharge_w), "capacityWh": opt_num(b.capacity_wh),
    })
}

/// `peakBillingReport(store, cfg, { view, date, nowMs })`: Uhr nur, wenn `nowMs` fehlt (Vorgabewert); die Monatswerte
/// kommen aus dem aufgezeichneten Rückruf `0.getPeakBillingMonths` (aufgelöstes Promise).
fn billing_report(v: &Vector) -> Result<Value, String> {
    let mut cur = Cursor::new(v.function.clone(), &v.ext);
    let o = arg(v, 2)?.unwrap_or(json!({}));
    let now = match o.get("nowMs") {
        None => as_f64(cur.clock("Date.now").map_err(|e| e.to_string())?).ok_or("Uhr ohne Zahl")?,
        Some(x) => to_number(Some(x)),
    };
    let store = v.args.first().cloned().unwrap_or(Value::Null);
    let store_ok = store.get("getPeakBillingMonths").and_then(tag).is_some_and(|(t, _)| t == "$cb");
    let view = o.get("view").map(|x| to_js_string(Some(x)));
    let step = peak_billing_report_start(arg(v, 1)?.as_ref(), view.as_deref(), o.get("date"), now, store_ok)?;
    let (status, body) = match step {
        BillingReportStep::Done(s, b) => (s, b),
        BillingReportStep::Query(q) => {
            let frage = json!({"start": q.start, "end": q.end, "timeZone": q.time_zone});
            let months = match cur.callback("0.getPeakBillingMonths", &[frage]).map_err(|e| e.to_string())? {
                Outcome::Returns(r) => match tag(r) {
                    Some(("$promise", p)) => p.get("resolved").cloned().ok_or("Promise nicht aufgelöst")?,
                    _ => return Err(format!("kein Promise: {r}")),
                },
                o => return Err(format!("Rückruf ohne Ergebnis: {o:?}")),
            };
            let months = months.as_array().cloned().ok_or("Monatswerte keine Liste")?;
            peak_billing_report_finish(&q, &months)
        }
    };
    cur.finish().map_err(|e| e.to_string())?;
    Ok(json!({"status": status, "body": body}))
}

/// `dischargeStep`: Node darf in `d` nur `over`/`under`/`waiting` setzen, die Optionen gar nicht.
fn nur_zaehler_veraendert(v: &Vector, after: &[Value]) -> Result<(), String> {
    let (vor, nach) = (obj(&v.args[0], "d vorher")?, obj(after.first().ok_or("argsAfter leer")?, "d nachher")?);
    for (k, x) in nach {
        if !D_SCHREIBT.contains(&k.as_str()) && !vor.get(k).is_some_and(|y| same(x, y)) {
            return Err(format!("Node änderte d.{k} – getypter Zustand zu eng"));
        }
    }
    if let Some(k) = vor.keys().find(|k| !nach.contains_key(*k)) {
        return Err(format!("Node entfernte d.{k}"));
    }
    if !after.get(1).is_some_and(|o| v.args.get(1).is_some_and(|p| same(o, p))) {
        return Err("Node änderte die Optionen".into());
    }
    Ok(())
}

/// Vergleich gegen das Soll; `want_after` = Argumente nach dem Aufruf (nur wenn Node sie verändert hat).
fn check(v: &Vector, want: &Value, want_after: Option<&[Value]>) -> Result<usize, String> {
    let s = rust(v)?;
    if !same(&s.got, want) {
        return Err(diff(&s.got, want).unwrap_or_default());
    }
    match (&s.d_after, want_after) {
        (Some(d), after) => {
            // Ohne `argsAfter` hat Node `d` nicht verändert: dann muss Rust beim Zustand von vorher bleiben.
            let node_d = match after {
                Some(a) => {
                    nur_zaehler_veraendert(v, a)?;
                    a.first().cloned().ok_or("argsAfter leer")?
                }
                None => v.args[0].clone(),
            };
            let want_d = DischargeState::from_json(plain(&node_d)?.as_ref());
            if *d != want_d {
                return Err(format!("Zustand danach: Rust {d:?} ≠ Node {want_d:?}"));
            }
        }
        (None, Some(_)) => return Err("Node veränderte Argumente, Rust-Gegenstück nicht".into()),
        (None, None) => {}
    }
    Ok(s.nan_als_text)
}

#[test]
fn peak_shaving_wie_node() {
    let alle = load(MODUL).expect("Vektoren");
    let gesamt = alle.len();
    let (rein, unrein): (Vec<Vector>, Vec<Vector>) = alle.into_iter().partition(Vector::replayable);
    // Bewusst nicht abgespielt: nur unreine Vektoren (Zufall, versteckter Zustand …); je Grund gezählt.
    let mut nicht = BTreeMap::<String, usize>::new();
    for v in &unrein {
        *nicht.entry(format!("{} ({})", v.function, v.impure.join(","))).or_default() += 1;
    }
    let mut fehler = Vec::new();
    let mut je_fn = BTreeMap::<String, usize>::new();
    let mut nan_vektoren = 0;
    for v in &rein {
        let Outcome::Returns(want) = &v.outcome else {
            fehler.push(format!("{}: Node warf – Rust hat dafür kein Gegenstück", who(v)));
            continue;
        };
        match check(v, want, v.args_after.as_deref()) {
            Ok(n) => {
                *je_fn.entry(v.function.clone()).or_default() += 1;
                nan_vektoren += usize::from(n > 0);
            }
            Err(e) => fehler.push(format!("{}: {e}", who(v))),
        }
    }
    eprintln!("{MODUL}: {gesamt} Vektoren, gleich je Export {je_fn:?}");
    eprintln!("  davon mit NaN als Zeichenkette (nur {NAN_ALS_TEXT_OK:?}): {nan_vektoren}");
    eprintln!("  nicht abgespielt (unrein): {} {nicht:?}", unrein.len());
    assert!(
        fehler.is_empty(),
        "Rust weicht von Node ab ({}):\n{}",
        fehler.len(),
        fehler.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
    );
    assert_eq!(je_fn.len(), EXPORTE.len(), "jeder Export verglichen");
    // Je Export genau so viele gleiche wie die PIN reine zählt: nichts still übersprungen.
    let pin = Pin::read().expect("PIN.txt");
    for f in &pin.modul(MODUL).expect("Modul in der PIN").fns {
        assert_eq!(je_fn.get(&f.name).copied().unwrap_or(0), f.rein, "{}: gleich ≠ rein laut PIN", f.name);
        assert_eq!(f.unrein, nicht.iter().filter(|(k, _)| k.starts_with(&format!("{} (", f.name))).map(|(_, n)| n).sum::<usize>());
    }
    assert_eq!(je_fn.values().sum::<usize>() + unrein.len(), gesamt);
}

/// Eine Abweichung je Stelle: Zahlen +1, Texte verlängert, Wahrheitswerte gedreht, `null` → 1.
fn verfaelscht(w: &Value) -> Value {
    match w {
        Value::Null => json!(1),
        Value::Bool(b) => json!(!b),
        Value::Number(x) => json!(x.as_f64().unwrap_or(0.0) + 1.0),
        Value::String(s) => json!(format!("{s}x")),
        Value::Array(a) => json!(a.iter().skip(1).cloned().collect::<Vec<_>>()),
        Value::Object(_) if as_f64(w).is_some() => json!(0.5),
        Value::Object(m) => {
            let mut m = m.clone();
            if let Some((k, x)) = m.iter().next().map(|(k, x)| (k.clone(), x.clone())) {
                m.insert(k, verfaelscht(&x));
            }
            Value::Object(m)
        }
    }
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    let mut stellen = 0;
    for v in load(MODUL).expect("Vektoren").into_iter().filter(Vector::replayable) {
        let want = v.returns().expect("Ergebnis");
        let after = v.args_after.as_deref();
        check(&v, want, after).unwrap_or_else(|e| panic!("{}: unverfälscht rot: {e}", who(&v)));
        // Jede Stelle des Ergebnisses einzeln verfälscht muss auffallen (bei Objekten jeder Schlüssel).
        let varianten: Vec<Value> = match want {
            Value::Object(m) if as_f64(want).is_none() => m
                .keys()
                .map(|k| {
                    let mut f = m.clone();
                    f.insert(k.clone(), verfaelscht(&m[k]));
                    Value::Object(f)
                })
                .collect(),
            other => vec![verfaelscht(other)],
        };
        for falsch in &varianten {
            assert!(check(&v, falsch, after).is_err(), "{}: verfälschter Vektor bliebe grün ({falsch})", who(&v));
            stellen += 1;
        }
        // `dischargeStep`: ein verfälschter Zustand danach (`under` + 1) muss ebenfalls auffallen.
        if v.function == "dischargeStep" {
            let mut a = after.map_or_else(|| v.args.clone(), <[Value]>::to_vec);
            let under = a[0].get("under").and_then(Value::as_f64).unwrap_or(0.0);
            a[0]["under"] = json!(under + 1.0);
            assert!(check(&v, want, Some(&a)).is_err(), "{}: verfälschter Zustand danach bliebe grün", who(&v));
            stellen += 1;
        }
        n += 1;
    }
    eprintln!("{MODUL}: Gegenprobe {n} Vektoren, {stellen} verfälschte Stellen");
    assert_eq!(n, 885);
}

#[test]
fn jeder_export_hat_gegenstueck() {
    let pin = Pin::read().expect("PIN.txt");
    let fns = &pin.modul(MODUL).expect("Modul").fns;
    for f in fns {
        assert!(EXPORTE.contains(&f.name.as_str()), "neuer Export {} – Rust nachziehen", f.name);
    }
    for e in EXPORTE {
        assert!(fns.iter().any(|f| f.name == e), "{e} fehlt in der PIN");
    }
    assert!(fns.iter().all(|f| f.name != DIENST), "{DIENST} ist Dienst, kein Kern");
}

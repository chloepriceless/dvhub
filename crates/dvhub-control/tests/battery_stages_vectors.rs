//! Abspieltest: Node `battery-stages.js` (@8c0f34ea) gegen `dvhub_control::battery_stages` (+ `tz`).
//!
//! Alle fünf Exporte haben ein Gegenstück. Zeitstempel kommen als ISO-Zeichenkette mit Zone, `Date` oder Zahl;
//! `resolveCurrentBatteryCapacityWh` ohne `now` liest die Uhr (Wert aus `ext`). Nur Europe/Berlin (P5-3). Bei
//! `sanitizeBatteryStages` mit Warnliste werden auch die angehängten Warnungen (`argsAfter`) verglichen.

mod common;

use common::{arg, js_time_ms, opt_num, who};
use dvhub_config::js::to_number;
use dvhub_control::battery_stages::{
    BatteryStage, is_iso_date_only, resolve_capacity_wh_for_date, resolve_capacity_wh_for_timestamp, resolve_current_capacity_wh,
    sanitize_battery_stages,
};
use dvhub_control::tz::local_date_berlin;
use dvhub_vectors::{Cursor, Vector, as_f64, diff, load, same};
use serde_json::{Value, json};

const MODUL: &str = "battery-stages.js";

/// Geprüfte Stufen aus dem Argument (Node: `Array.isArray(stages) ? stages : []`).
fn stages_of(v: Option<Value>) -> Result<Vec<BatteryStage>, String> {
    let Some(Value::Array(list)) = v else { return Ok(Vec::new()) };
    list.iter()
        .map(|s| {
            let txt = |k: &str| s.get(k).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("Stufe ohne {k}: {s}"));
            Ok(BatteryStage {
                id: txt("id")?,
                label: txt("label")?,
                start_date: txt("startDate")?,
                capacity_wh: s.get("capacityWh").and_then(Value::as_f64).ok_or_else(|| format!("Stufe ohne capacityWh: {s}"))?,
            })
        })
        .collect()
}

fn stage_json(s: &BatteryStage) -> Value {
    json!({"id": s.id, "label": s.label, "startDate": s.start_date, "capacityWh": s.capacity_wh})
}

/// Nur Europe/Berlin (Vorgabe).
fn zone_ok(v: &Vector, i: usize) -> Result<(), String> {
    match arg(v, i)? {
        None => Ok(()),
        Some(Value::String(z)) if z == "Europe/Berlin" => Ok(()),
        Some(z) => Err(format!("Zeitzone {z} – Rust kennt nur Europe/Berlin")),
    }
}

/// Node `Number(fallbackWh)` mit Vorgabe `null`.
fn fallback(v: &Vector, i: usize) -> Result<Option<f64>, String> {
    Ok(arg(v, i)?.map_or(Some(0.0), |x| Some(to_number(Some(&x)))))
}

/// Rust-Ergebnis und (bei `sanitizeBatteryStages`) die Warnliste nach dem Aufruf.
fn rust(v: &Vector) -> Result<(Value, Option<Value>), String> {
    Ok(match v.function.as_str() {
        "localDateOf" => {
            zone_ok(v, 1)?;
            (local_date_berlin(js_time_ms(v.args.first())?).map_or(Value::Null, Value::String), None)
        }
        "sanitizeBatteryStages" => {
            let mut warnings: Vec<String> = match arg(v, 1)? {
                Some(Value::Array(a)) => {
                    a.iter().map(|w| w.as_str().map(str::to_string).ok_or("Warnung keine Zeichenkette")).collect::<Result<_, _>>()?
                }
                None => Vec::new(),
                Some(o) => return Err(format!("Warnliste {o} nicht vorgesehen")),
            };
            let out = sanitize_battery_stages(arg(v, 0)?.as_ref(), &mut warnings);
            let after = v.args.get(1).map(|_| json!(warnings));
            (Value::Array(out.iter().map(stage_json).collect()), after)
        }
        "resolveBatteryCapacityWhForDate" => {
            let date = arg(v, 1)?;
            let date = date.as_ref().and_then(Value::as_str);
            (opt_num(resolve_capacity_wh_for_date(&stages_of(arg(v, 0)?)?, date, fallback(v, 2)?)), None)
        }
        "resolveBatteryCapacityWhForTimestamp" => {
            zone_ok(v, 3)?;
            (opt_num(resolve_capacity_wh_for_timestamp(&stages_of(arg(v, 0)?)?, js_time_ms(v.args.get(1))?, fallback(v, 2)?)), None)
        }
        "resolveCurrentBatteryCapacityWh" => {
            zone_ok(v, 3)?;
            let mut cur = Cursor::new("now", &v.ext);
            let now = match v.args.get(2) {
                Some(n) => js_time_ms(Some(n))?,
                None => as_f64(cur.clock("new Date()").map_err(|e| e.to_string())?).ok_or("Uhr ohne Zahl")?,
            };
            cur.finish().map_err(|e| e.to_string())?;
            (opt_num(resolve_current_capacity_wh(&stages_of(arg(v, 0)?)?, fallback(v, 1)?, now)), None)
        }
        f => return Err(format!("unbekannter Export {f}")),
    })
}

fn vectors() -> Vec<Vector> {
    load(MODUL).expect("Vektoren").into_iter().filter(Vector::replayable).collect()
}

fn check(v: &Vector, want: &Value, want_after: Option<&Value>) -> Result<(), String> {
    let (got, after) = rust(v)?;
    if !same(&got, want) {
        return Err(diff(&got, want).unwrap_or_default());
    }
    // `argsAfter` steht nur, wenn Node die Argumente verändert hat: dann muss Rust dieselben Warnungen anhängen,
    // sonst darf Rust keine anhängen.
    match (after, want_after) {
        (Some(a), Some(w)) if !same(&a, w) => Err(format!("Warnungen: {}", diff(&a, w).unwrap_or_default())),
        (Some(a), None) if !same(&a, v.args.get(1).unwrap_or(&Value::Null)) => Err(format!("Warnungen {a}, Node keine")),
        _ => Ok(()),
    }
}

#[test]
fn batteriestufen_wie_node() {
    let mut fehler = Vec::new();
    let mut je_fn = std::collections::BTreeMap::<String, usize>::new();
    for v in vectors() {
        let want = v.returns().unwrap_or_else(|| panic!("{}: Node warf", who(&v)));
        let want_after = v.args_after.as_ref().and_then(|a| a.get(1));
        match check(&v, want, want_after) {
            Ok(()) => *je_fn.entry(v.function.clone()).or_default() += 1,
            Err(e) => fehler.push(format!("{}: {e}", who(&v))),
        }
    }
    eprintln!("{MODUL}: gleich je Export {je_fn:?}");
    assert!(
        fehler.is_empty(),
        "Rust weicht von Node ab ({}):\n{}",
        fehler.len(),
        fehler.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
    );
    assert_eq!(je_fn.len(), 5, "jeder Export verglichen");
    assert!(je_fn.values().sum::<usize>() >= 250);
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    for v in vectors() {
        let want = v.returns().expect("Ergebnis");
        let want_after = v.args_after.as_ref().and_then(|a| a.get(1));
        check(&v, want, want_after).unwrap_or_else(|e| panic!("{}: unverfälscht rot: {e}", who(&v)));
        let falsch = match want {
            Value::Null => json!(1),
            Value::Number(x) => json!(x.as_f64().unwrap_or(0.0) + 1.0),
            Value::String(s) => json!(format!("{s}x")),
            Value::Array(a) if a.is_empty() => json!([{"id": "x"}]),
            Value::Array(a) => Value::Array(a[1..].to_vec()),
            other => panic!("{}: unerwartete Form {other}", who(&v)),
        };
        assert!(check(&v, &falsch, want_after).is_err(), "{}: verfälschter Vektor bliebe grün", who(&v));
        if let Some(Value::Array(w)) = want_after {
            let mut w = w.clone();
            w.pop();
            assert!(check(&v, want, Some(&json!(w))).is_err(), "{}: verfälschte Warnung bliebe grün", who(&v));
        }
        n += 1;
    }
    assert!(n >= 250);
}

#[test]
fn datumsform_wie_node() {
    for (s, ok) in [("2026-02-29", false), ("2028-02-29", true), ("2026-13-01", false), ("2026-00-10", false), ("irgendwann", false)] {
        assert_eq!(is_iso_date_only(s), ok, "{s}");
    }
}

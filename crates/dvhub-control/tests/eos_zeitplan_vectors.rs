//! Abspieltest: Node `co-export-setpoint.js`, `eos-zeitplan-map.js` und die reinen Exporte von `schedule-eval.js`
//! (@8c0f34ea) gegen `dvhub_control::eos_zeitplan` bzw. `dvhub_control::schedule_eval`.

mod common;

use common::{arg, num, who};
use dvhub_config::js::{to_js_string, to_number, truthy};
use dvhub_control::eos_zeitplan::{CoExportInput, SlotInput, classify_slot, co_export_setpoint};
use dvhub_control::schedule_eval::{export_buffer_floor_w, is_mandatory_control_source, resolve_control_write_verify};
use dvhub_vectors::{Vector, as_f64, diff, is_undefined, load, same, tag};
use serde_json::{Value, json};

const MODULE: [(&str, &[&str]); 3] = [
    ("co-export-setpoint.js", &["computeCoExportSetpointW"]),
    ("eos-zeitplan-map.js", &["classifyEosSlotAction"]),
    ("schedule-eval.js", &["exportBufferFloorW", "resolveControlWriteVerify", "isMandatoryControlSource"]),
];

/// `Number(v)` eines Felds im Vektorargument (auch `{"$num":"NaN"}`); fehlend/`undefined` → `None` (Vorgabe greift),
/// `null` → 0.
fn n(o: Option<&Value>, k: &str) -> Option<f64> {
    let x = o.and_then(|o| o.get(k)).filter(|x| !is_undefined(x))?;
    Some(if tag(x).is_some() { as_f64(x).unwrap_or(f64::NAN) } else { to_number(Some(x)) })
}

/// Wie [`n`], aber `null` zählt wie fehlend (`x == null`-Prüfung in Node).
fn n_nullish(o: Option<&Value>, k: &str) -> Option<f64> {
    o.and_then(|o| o.get(k)).filter(|x| !x.is_null()).and_then(|_| n(o, k))
}

/// JS-Wahrheitswert eines Felds im Vektorargument (`undefined` falsch, `$num` nach Zahl).
fn js_truthy(o: Option<&Value>, k: &str) -> bool {
    match o.and_then(|o| o.get(k)) {
        None => false,
        Some(x) if is_undefined(x) => false,
        Some(x) if tag(x).is_some() => as_f64(x).is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(x) => truthy(Some(x)),
    }
}

fn rust(v: &Vector) -> Result<Value, String> {
    let raw = v.args.first();
    let p = raw.filter(|x| x.is_object() && tag(x).is_none());
    Ok(match v.function.as_str() {
        "computeCoExportSetpointW" => {
            let r = co_export_setpoint(&CoExportInput {
                pv_w: n(p, "pvW"),
                battery_export_w: n(p, "batteryExportW"),
                soc_pct: n_nullish(p, "socPct"),
                stop_soc_pct: n_nullish(p, "stopSocPct"),
                buffer_w: n(p, "bufferW"),
                akku_ac_limit_w: n(p, "akkuAcLimitW"),
                connection_limit_w: n(p, "connectionLimitW"),
            });
            json!({
                "batteryShareW": num(r.battery_share_w), "exportW": num(r.export_w),
                "gridSetpointW": num(r.grid_setpoint_w), "reason": r.reason.as_str(),
            })
        }
        "classifyEosSlotAction" => {
            let r = classify_slot(&SlotInput {
                pv_w: n(p, "pvW"),
                feedin_w: n(p, "feedinW"),
                load_w: n_nullish(p, "loadW"),
                band_w: n(p, "bandW"),
                import_w: n(p, "importW"),
                discharge_allowed: js_truthy(p, "dischargeAllowed"),
                dc_charge_factor: n(p, "dcChargeFactor"),
                soc_pct: n_nullish(p, "socPct"),
                stop_soc_pct: n_nullish(p, "stopSocPct"),
                buffer_w: n(p, "bufferW"),
                akku_ac_limit_w: n(p, "akkuAcLimitW"),
                connection_limit_w: n(p, "connectionLimitW"),
                battery_hold: p.and_then(|o| o.get("batteryHold")) == Some(&Value::Bool(true)),
            });
            json!({
                "action": r.action.as_str(), "batteryExportW": num(r.battery_export_w),
                "gridSetpointW": num(r.grid_setpoint_w), "label": r.label, "target": r.action.target(),
            })
        }
        "exportBufferFloorW" => export_buffer_floor_w(&arg(v, 0)?.unwrap_or(Value::Null)).map_or(Value::Null, num),
        "resolveControlWriteVerify" => {
            let r = resolve_control_write_verify(&arg(v, 0)?.unwrap_or(Value::Null));
            json!({
                "delayMs": num(r.delay_ms), "enabled": r.enabled, "minIntervalMs": num(r.min_interval_ms),
                "toleranceAbs": num(r.tolerance_abs),
            })
        }
        "isMandatoryControlSource" => {
            let s = match v.args.first() {
                Some(x) if dvhub_vectors::is_undefined(x) => "undefined".to_owned(),
                None => "undefined".to_owned(),
                Some(x) => to_js_string(Some(x)),
            };
            json!(is_mandatory_control_source(&s))
        }
        f => return Err(format!("unbekannter Export {f}")),
    })
}

fn vectors() -> Vec<Vector> {
    MODULE.iter().flat_map(|(m, _)| load(m).expect("Vektoren")).filter(Vector::replayable).collect()
}

#[test]
fn eos_zeitplan_und_ausfuehrung_wie_node() {
    let mut fehler = Vec::new();
    let mut je_fn = std::collections::BTreeMap::<String, usize>::new();
    for v in vectors() {
        let want = v.returns().unwrap_or_else(|| panic!("{}: Node warf", who(&v)));
        match rust(&v) {
            Ok(got) if same(&got, want) => *je_fn.entry(v.function.clone()).or_default() += 1,
            Ok(got) => fehler.push(format!("{}: {}", who(&v), diff(&got, want).unwrap_or_default())),
            Err(e) => fehler.push(format!("{}: {e}", who(&v))),
        }
    }
    eprintln!("EOS-Zeitplan/Ausführung: gleich je Export {je_fn:?}");
    assert!(fehler.is_empty(), "Rust weicht von Node ab ({}):\n{}", fehler.len(), fehler.join("\n"));
    let alle: usize = MODULE.iter().map(|(_, f)| f.len()).sum();
    assert_eq!(je_fn.len(), alle, "jeder Export verglichen");
    assert!(je_fn["classifyEosSlotAction"] >= 60 && je_fn["computeCoExportSetpointW"] >= 15);
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    for v in vectors() {
        let got = rust(&v).expect("unverfälscht");
        let want = v.returns().expect("Ergebnis");
        let falsch = match want {
            Value::Bool(b) => json!(!b),
            Value::Null => json!(-1),
            Value::Number(x) => json!(x.as_f64().unwrap_or(0.0) + 1.0),
            Value::Object(m) if tag(want).is_some() => json!([m]),
            Value::Object(m) => {
                let mut m = m.clone();
                let k = if m.contains_key("gridSetpointW") { "gridSetpointW" } else { "delayMs" };
                let x = m.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                m.insert(k.into(), json!(x - 1.0));
                Value::Object(m)
            }
            other => panic!("{}: unerwartete Form {other}", who(&v)),
        };
        assert!(!same(&got, &falsch), "{}: verfälschter Vektor bliebe grün", who(&v));
        n += 1;
    }
    assert!(n >= 110);
}

#[test]
fn jeder_export_hat_gegenstueck() {
    let pin = dvhub_vectors::Pin::read().expect("PIN.txt");
    for (m, fns) in MODULE {
        for f in &pin.modul(m).expect("Modul").fns {
            assert!(fns.contains(&f.name.as_str()), "neuer Export {m}#{} – Rust nachziehen", f.name);
        }
    }
}

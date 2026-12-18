//! Abspieltest: Node `services/import-limit/core.js` (@84694cce) gegen `dvhub_control::import_limit`.
//!
//! Alle vier Exporte haben ein Gegenstück und werden verglichen. Unreine Vektoren (`opaque-arg`: Iterator/Map als
//! Argument) zählen nur als Beleg. `meterImport` ohne `now` liest die Uhr – deren Wert kommt aus `ext`.

mod common;

use common::{arg, num, opt_num, plain, who};
use dvhub_config::js::to_number;
use dvhub_control::import_limit::{MeterSample, cap_positive_setpoint, merge_device_caps, meter_import, smallest_limit_json};
use dvhub_vectors::{Cursor, Vector, as_f64, diff, load, same};
use serde_json::{Map, Value, json};

const MODUL: &str = "services/import-limit/core.js";
const EXPORTE: [&str; 4] = ["smallestLimit", "mergeDeviceCaps", "meterImport", "capPositiveSetpoint"];

fn rust(v: &Vector) -> Result<Value, String> {
    match v.function.as_str() {
        "smallestLimit" => Ok(opt_num(smallest_limit_json(arg(v, 0)?.as_ref()))),
        "mergeDeviceCaps" => {
            let src: Vec<Option<Value>> = v.args.iter().map(plain).collect::<Result<_, _>>()?;
            let out = merge_device_caps(src.iter().map(Option::as_ref));
            Ok(Value::Object(out.into_iter().map(|(k, w)| (k, opt_num(w))).collect::<Map<_, _>>()))
        }
        "meterImport" => {
            let state = arg(v, 0)?;
            let cfg = arg(v, 1)?;
            // 84694cce: `opts.clock` (monotone Uhr, Rückruf `$cb`) liest nur eine unsichtbare Erzeuger-Marke
            // (`monoStampAge`, WeakMap). Über den Hook kommt keine Marke mit – der Rückruf wird nie gerufen (die
            // Ereignisliste bleibt leer, `cur.finish()` prüft das), es gilt die Wanduhr. Die Marke selbst ist in Rust
            // `LiveSample.mono` und wird im Dienst geprüft, nicht hier.
            let opts = match v.args.get(2) {
                Some(Value::Object(m)) if m.get("clock").and_then(|c| c.get("$cb")).is_some() => {
                    let mut m = m.clone();
                    m.remove("clock");
                    plain(&Value::Object(m))?
                }
                Some(x) => plain(x)?,
                None => None,
            };
            let meter = state.as_ref().and_then(|s| s.get("meter")).filter(|m| dvhub_config::js::truthy(Some(m)));
            let sample = MeterSample::from_json(meter);
            let import = cfg.as_ref().and_then(|c| c.get("gridPositiveMeans")).and_then(Value::as_str) == Some("grid_import");
            let mut cur = Cursor::new(v.function.clone(), &v.ext);
            let now = match opts.as_ref().and_then(|o| o.get("now")) {
                Some(n) => to_number(Some(n)),
                None => as_f64(cur.clock("Date.now").map_err(|e| e.to_string())?).ok_or("Uhr ohne Zahl")?,
            };
            cur.finish().map_err(|e| e.to_string())?;
            let max_age = to_number(opts.as_ref().and_then(|o| o.get("maxAgeMs")));
            let r = meter_import(&sample, import, now, max_age);
            Ok(json!({
                "fresh": r.fresh(),
                "reason": r.fault.map_or(Value::Null, |f| json!(f.as_str())),
                "importW": opt_num(r.import_w),
                "phasesW": r.phases_w.map_or(Value::Null, |p| Value::Array(p.iter().map(|x| num(*x)).collect())),
                "ageMs": opt_num(r.age_ms),
            }))
        }
        "capPositiveSetpoint" => {
            let (value, ceiling) = (arg(v, 0)?, arg(v, 1)?);
            Ok(match cap_positive_setpoint(value.as_ref(), ceiling.as_ref()) {
                Some(w) => json!({"value": num(w), "clamped": true}),
                None => json!({"value": v.args.first().cloned().unwrap_or(json!({"$undefined": true})), "clamped": false}),
            })
        }
        f => Err(format!("unbekannter Export {f} – Rust-Gegenstück fehlt")),
    }
}

fn vectors() -> Vec<Vector> {
    load(MODUL).expect("Vektoren").into_iter().filter(Vector::replayable).collect()
}

#[test]
fn kern_der_grenzen_wie_node() {
    let mut fehler = Vec::new();
    let mut je_fn = std::collections::BTreeMap::<String, usize>::new();
    for v in vectors() {
        let want = v.returns().unwrap_or_else(|| panic!("{}: Node warf – nicht vorgesehen", who(&v)));
        match rust(&v) {
            Ok(got) if same(&got, want) => *je_fn.entry(v.function.clone()).or_default() += 1,
            Ok(got) => fehler.push(format!("{}: {}", who(&v), diff(&got, want).unwrap_or_default())),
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
    for f in EXPORTE {
        assert!(je_fn.get(f).copied().unwrap_or(0) >= 10, "{f}: zu wenige Vektoren – neu ziehen?");
    }
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    for v in vectors() {
        let got = rust(&v).expect("unverfälscht grün");
        let falsch = match v.returns().expect("Ergebnis") {
            Value::Null => json!(0),
            Value::Number(x) => json!(x.as_f64().unwrap_or(0.0) + 1.0),
            Value::Object(m) if m.contains_key("clamped") => {
                json!({"value": m["value"], "clamped": !m["clamped"].as_bool().unwrap_or(false)})
            }
            Value::Object(m) if m.contains_key("fresh") => {
                let mut m = m.clone();
                m.insert("fresh".into(), json!(!m["fresh"].as_bool().unwrap_or(false)));
                Value::Object(m)
            }
            Value::Object(m) => {
                let mut m = m.clone();
                m.insert("zusätzlich".into(), json!(1));
                Value::Object(m)
            }
            other => panic!("{}: unerwartete Form {other}", who(&v)),
        };
        assert!(!same(&got, &falsch), "{}: verfälschter Vektor bliebe grün", who(&v));
        n += 1;
    }
    assert!(n >= 300, "{n}");
}

#[test]
fn jeder_export_hat_gegenstueck() {
    let pin = dvhub_vectors::Pin::read().expect("PIN.txt");
    for f in &pin.modul(MODUL).expect("Modul in der PIN").fns {
        assert!(EXPORTE.contains(&f.name.as_str()), "neuer Export {} – Rust nachziehen", f.name);
    }
}

//! Problemaufbau des Optimierers bei unsinnigen Eingaben: der Lauf scheitert mit einem Fehler wie in Python (Ausnahme),
//! statt den Prozess zu beenden (`panic = "abort"` im Release).
#![allow(clippy::unwrap_used)]

use dvhub_optimizer::ohm_engine::{OhmEngine, Resolve};
use serde_json::{Value, json};

/// Aufnahme r005 (nur die Konfiguration) einspielen, `change` darf jeden Rumpf ändern; Ergebnis der Auflösung des Laufs.
fn task(change: &dyn Fn(&str, &mut Value)) -> Result<(), Resolve> {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine/r005.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let now = dvhub_optimizer::jsdate::date_parse(rec["now"].as_str().unwrap()).unwrap();
    let engine = OhmEngine::new(now);
    for ex in rec["exchange"].as_array().unwrap().iter().filter(|ex| ex["method"] == "PUT") {
        let path = ex["path"].as_str().unwrap();
        let mut body = ex.get("body").cloned().unwrap_or(Value::Null);
        change(path, &mut body);
        let reply = engine.handle("PUT", path, Some(body).filter(|b| !b.is_null()), now);
        assert_eq!(reply.status, 200, "{path}: {:?}", reply.body);
    }
    engine.task(json!({"battery1": 35}).as_object().unwrap(), now).map(|_| ())
}

#[test]
fn aufnahme_bleibt_loesbar() {
    task(&|_, _| {}).unwrap();
}

/// Kapazität 0 Wh (Profil mit Grenzen in W): Wirkungsgradkurve bei 0 W / 0 Wh = NaN. Python `bisect_right(x, nan) - 1`
/// zeigt hinter die Steigungen: IndexError.
#[test]
fn kurve_bei_nan_ist_ein_fehler() {
    let r = task(&|p, b| {
        if p.ends_with("/devices/batteries") {
            b["battery1"]["profile_adjustment"]["nominal_capacity_wh"] = json!(0);
        }
    });
    assert!(matches!(&r, Err(Resolve::Invalid(m)) if m.contains("tuple index out of range")), "{r:?}");
    let r = task(&|p, b| {
        if p.ends_with("/devices/inverters") {
            b["inverter1"]["profile_adjustment"]["nominal_power_w"] = json!(0);
        }
    });
    assert!(matches!(&r, Err(Resolve::Invalid(m)) if m.contains("tuple index out of range")), "{r:?}");
}

/// Vorhersage 1e12 h: Python `grid.start.add(hours=…)` (pendulum) wirft OverflowError, Rust legte 8 TB an.
#[test]
fn riesiger_vorhersagehorizont_ist_ein_fehler() {
    for (hours, text) in [(json!(1e12), "Python int too large to convert to C int"), (json!(100_000_000), "date value out of range")] {
        let r = task(&|p, b| {
            if p.ends_with("/prediction/hours") {
                *b = hours.clone();
            }
        });
        assert_eq!(r, Err(Resolve::Invalid(text.into())), "{hours}");
    }
}

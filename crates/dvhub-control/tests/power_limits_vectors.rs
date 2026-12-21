//! Abspieltest: Node `services/power-limits.js` `getPowerLimits` (@8c0f34ea) gegen `dvhub_control::power_limits`.
//!
//! Eingabe ist die Config des Node-Tests (meist die effektive Config aus `loadConfigFile`); `$undefined` in einem
//! Objekt ist ein fehlender Schlüssel. Verglichen werden alle zwölf Felder, ihre Herkunft und die drei abgeleiteten
//! Werte. Die Gegenprobe ändert je Vektor einen Wert bzw. eine Herkunft und verlangt Rot.

mod common;

use common::{arg, num, who};
use dvhub_config::EffectiveConfig;
use dvhub_control::power_limits::{PowerLimits, get_power_limits, power_limits};
use dvhub_vectors::{Vector, diff, load, same};
use serde_json::{Map, Value, json};

const MODUL: &str = "services/power-limits.js";

fn node_shape(l: &PowerLimits) -> Value {
    let mut limits = Map::new();
    let mut sources = Map::new();
    for (k, r) in l.fields() {
        limits.insert(k.into(), num(r.value));
        sources.insert(k.into(), json!(r.source.as_str()));
    }
    for (k, x) in l.derived() {
        limits.insert(k.into(), num(x));
    }
    json!({"limits": limits, "sources": sources})
}

fn rust(v: &Vector) -> Result<Value, String> {
    if v.function != "getPowerLimits" {
        return Err(format!("unbekannter Export {}", v.function));
    }
    Ok(node_shape(&match arg(v, 0)? {
        // Über die Konfig-Sicht, wie die Schale es tut.
        Some(cfg) => power_limits(&EffectiveConfig::new(cfg)),
        None => get_power_limits(None),
    }))
}

fn vectors() -> Vec<Vector> {
    load(MODUL).expect("Vektoren").into_iter().filter(Vector::pure_function).collect()
}

#[test]
fn leistungsgrenzen_wie_node() {
    let mut fehler = Vec::new();
    let mut gleich = 0;
    let mut quellen = std::collections::BTreeSet::new();
    for v in vectors() {
        let want = v.returns().unwrap_or_else(|| panic!("{}: Node warf", who(&v)));
        match rust(&v) {
            Ok(got) if same(&got, want) => {
                gleich += 1;
                if let Some(s) = want.get("sources").and_then(Value::as_object) {
                    quellen.extend(s.iter().map(|(k, x)| format!("{k}={}", x.as_str().unwrap_or("?"))));
                }
            }
            Ok(got) => fehler.push(format!("{}: {}", who(&v), diff(&got, want).unwrap_or_default())),
            Err(e) => fehler.push(format!("{}: {e}", who(&v))),
        }
    }
    eprintln!("{MODUL}: {gleich} gleich; Feld/Herkunft-Paare abgedeckt: {}", quellen.len());
    assert!(
        fehler.is_empty(),
        "Rust weicht von Node ab ({}):\n{}",
        fehler.len(),
        fehler.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
    );
    assert!(gleich >= 150, "zu wenige Vektoren ({gleich})");
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    for (k, v) in vectors().into_iter().enumerate() {
        let got = rust(&v).expect("Rust");
        let mut falsch = v.returns().expect("Ergebnis").clone();
        // abwechselnd einen Wert und eine Herkunft verfälschen
        if k % 2 == 0 {
            falsch["limits"]["batteryCapacityWh"] = json!(falsch["limits"]["batteryCapacityWh"].as_f64().unwrap_or(0.0) + 1.0);
        } else {
            let s = falsch["sources"]["maxSocPct"].as_str().unwrap_or("").to_string();
            falsch["sources"]["maxSocPct"] = json!(if s == "default" { "legacy" } else { "default" });
        }
        assert!(!same(&got, &falsch), "{}: verfälschter Vektor bliebe grün", who(&v));
        n += 1;
    }
    assert!(n >= 150);
}

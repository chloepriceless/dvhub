//! Abspieltest: Node `services/control-snapshot.js` @84694cce gegen `dvhub_kern::control_snapshot`.
//! Vektoren: `tools/control-snapshot-vectors.mjs` (deterministisch). Vergleich inkl. Schlüssel-Reihenfolge
//! (MQTT/Loxone-Ausgabe).

use dvhub_kern::control_snapshot as cs;
use serde_json::Value;

const DATA: &str = include_str!("data/control-snapshot.jsonl");
const NOW: f64 = 1_796_727_600_000.0;

fn same_ordered(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same_ordered(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|((ka, va), (kb, vb))| ka == kb && same_ordered(va, vb))
        }
        _ => a == b,
    }
}

fn rust(f: &str, a: &[Value]) -> Value {
    match f {
        "resolveControlOrigin" => cs::resolve_control_origin(a.first(), a.get(1)),
        "buildControlSnapshot" => cs::build_control_snapshot(&a[0], NOW),
        "controlSnapshotFlat" => cs::control_snapshot_flat(&a[0]),
        "buildGridLimitSnapshot" => cs::build_grid_limit_snapshot(&a[0]),
        "gridLimitSnapshotFlat" => cs::grid_limit_snapshot_flat(&a[0]),
        other => panic!("unbekannt {other}"),
    }
}

fn cases() -> Vec<(String, Vec<Value>, Value)> {
    DATA.lines()
        .map(|l| {
            let v: Value = serde_json::from_str(l).expect("Zeile");
            (v["fn"].as_str().expect("fn").to_owned(), v["args"].as_array().cloned().unwrap_or_default(), v["result"].clone())
        })
        .collect()
}

#[test]
fn spiegel_wie_node() {
    let mut fehler = Vec::new();
    let mut je = std::collections::BTreeMap::<String, usize>::new();
    for (f, a, want) in cases() {
        let got = rust(&f, &a);
        if same_ordered(&got, &want) {
            *je.entry(f).or_default() += 1;
        } else {
            fehler.push(format!("{f}({}):\n  Rust {got}\n  Node {want}", Value::Array(a)));
        }
    }
    eprintln!("control-snapshot.js gleich je Export: {je:?}");
    assert!(fehler.is_empty(), "{} Abweichungen:\n{}", fehler.len(), fehler.iter().take(5).cloned().collect::<Vec<_>>().join("\n"));
    assert_eq!(je.len(), 5);
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    for (f, a, want) in cases() {
        let falsch = match &want {
            Value::String(s) => Value::String(format!("{s}x")),
            Value::Object(m) => {
                let mut m = m.clone();
                m.insert("zusatz".into(), Value::Bool(true));
                Value::Object(m)
            }
            other => panic!("{f}: Form {other}"),
        };
        assert!(!same_ordered(&rust(&f, &a), &falsch), "{f}");
    }
}

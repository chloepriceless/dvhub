//! `services/input-push.js` @ 84694cce gegen Rust: Felder prüfen, Schlüsseldatei lesen und vergleichen.

use dvhub_read::input_push::{InputPush, PUSH_FIELDS, PUSH_HEADER, PUSH_KEY_FILE, parse_push_fields};
use serde_json::Value;

/// Zahlen nach Wert (JS: `-0` wird in JSON zu `0`).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

fn vectors() -> Value {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/input_push.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    d
}

#[test]
fn felder_wie_node() {
    let d = vectors();
    assert_eq!(d["header"], PUSH_HEADER);
    assert_eq!(d["keyFile"], PUSH_KEY_FILE);
    let fields: Value =
        PUSH_FIELDS.iter().map(|(k, f)| ((*k).to_string(), serde_json::to_value(f).expect("f"))).collect::<serde_json::Map<_, _>>().into();
    assert!(same(&fields, &d["fields"]), "PUSH_FIELDS: {fields} / {}", d["fields"]);
    let mut bad = Vec::new();
    let cases = d["parse"].as_array().expect("parse");
    assert!(cases.len() >= 500);
    for c in cases {
        let got = serde_json::to_value(parse_push_fields(c["input"].as_object().expect("obj"))).expect("v");
        if !same(&got, &serde_json::json!({ "values": c["values"], "errors": c["errors"] })) {
            bad.push(format!("{}:\n  node {} {}\n  rust {got}", c["input"], c["values"], c["errors"]));
        }
    }
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn schluessel_wie_node() {
    let d = vectors();
    let dir = std::env::temp_dir().join(format!("p05-push-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let ip = InputPush::new(&dir);
    let f = dir.join(PUSH_KEY_FILE);
    for k in d["keys"].as_array().expect("keys") {
        match k["content"].as_str() {
            Some(s) => std::fs::write(&f, s).expect("w"),
            None => {
                let _ = std::fs::remove_file(&f);
            }
        }
        assert_eq!(ip.read_key().map_or(Value::Null, Value::String), k["readKey"], "{}", k["content"]);
        assert_eq!(Value::Bool(ip.has_key()), k["hasKey"]);
        for v in k["verify"].as_array().expect("v") {
            assert_eq!(Value::Bool(ip.verify_key(Some(&v["candidate"]))), v["ok"], "{} / {}", k["content"], v["candidate"]);
        }
    }
    let n = ip.regenerate().expect("neu");
    assert_eq!(ip.read_key(), Some(n.clone()));
    assert!(ip.verify_key(Some(&Value::String(format!(" {n}\n")))));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&f).expect("m").permissions().mode() & 0o777, 0o600);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Jedes Push-Feld (`dvhub_types::input_push`, eine Quelle für `dvhub-read`/`dvhub-api`) hat einen Eingang im MQTT-Transport
/// (`DVHUB_INPUT_KEYS`), sonst nähme `ingest` den Wert nie an (Node: `INPUT_PUSH_FIELDS` ↔ `DVHUB_INPUT_KEYS`).
#[test]
fn push_felder_haben_transport_eingang() {
    use dvhub_io::mqtt::DVHUB_INPUT_KEYS;
    let inputs: Vec<&str> = dvhub_read::input_push::PUSH_FIELDS.iter().map(|(_, f)| f.input).collect();
    let keys: Vec<&str> = DVHUB_INPUT_KEYS.iter().map(|(i, _)| *i).collect();
    assert_eq!(inputs, keys, "gleiche Eingänge in gleicher Reihenfolge");
}

//! App-Sichten gegen Node @84694cce (`testdata/mobile/sichten.json`, erzeugt mit `tools/p17/vektoren-sichten.mjs`):
//! Integrationen, Börsenautomatik (Lesen/Schreiben), kompakter Live-Stand mit Steuer-Übersicht.

use dvhub_mobile::automation_view::{config_view, parse_patch, plant_max_discharge_w};
use dvhub_mobile::compact_status::{Extras, build_compact_status};
use dvhub_mobile::integrations_view::mobile_integrations_view;
use serde_json::{Value, json};

fn data() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/mobile/sichten.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("sichten.json")).expect("json")
}

/// Zahlen gleich behandeln (Node kennt nur f64).
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64()),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        x => x.clone(),
    }
}

#[test]
fn integrationen_wie_node() {
    for (i, c) in data()["integrations"].as_array().expect("a").iter().enumerate() {
        assert_eq!(norm(&mobile_integrations_view(&c["in"])), norm(&c["out"]), "Fall {i}");
    }
}

#[test]
fn automatik_wie_node() {
    let d = data();
    for (i, c) in d["automationView"].as_array().expect("a").iter().enumerate() {
        let got = config_view(Some(&c["config"]).filter(|v| !v.is_null()), plant_max_discharge_w(&c["cfg"]));
        assert_eq!(norm(&got), norm(&c["out"]), "Sicht {i}");
    }
    for (i, c) in d["automationPatch"].as_array().expect("a").iter().enumerate() {
        let got = match parse_patch(&c["body"], plant_max_discharge_w(&c["cfg"])) {
            Ok(p) => json!({ "ok": true, "patch": p }),
            Err((409, e)) => json!({ "ok": false, "status": 409, "error": e }),
            Err((_, e)) => json!({ "ok": false, "error": e }),
        };
        assert_eq!(norm(&got), norm(&c["out"]), "Schreiben {i}");
    }
}

#[test]
fn kompakter_stand_wie_node() {
    for (i, c) in data()["compact"].as_array().expect("a").iter().enumerate() {
        let payload = c["payload"].as_object().expect("p").clone();
        let now = c["now"].as_i64().expect("now");
        let got =
            build_compact_status(&c["cfg"], &payload, now, false, &Extras { version: Some("1.1.0-test".into()), ..Extras::default() });
        assert_eq!(norm(&got), norm(&c["out"]), "Fall {i}\nRust {got}\nNode {}", c["out"]);
    }
}

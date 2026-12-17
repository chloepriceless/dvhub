//! (sicherheitsrelevant): schmale Sicht der Börsenautomatik für `x-dvhub-client: mobile-link` gegen Node
//! @84694cce (`services/mobile-link/automation-view.js`, Vektoren aus pkg/17-app d84bbc7).

use dvhub_core::mobile_automation::{config_view, is_mobile_link, parse_patch, plant_max_discharge_w};
use serde_json::{Value, json};

fn data() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mobile-automation-84694cce.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("fixture")).expect("json")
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
fn sicht_und_schreiben_wie_node() {
    let d = data();
    let views = d["automationView"].as_array().expect("a");
    let patches = d["automationPatch"].as_array().expect("a");
    assert!(!views.is_empty() && !patches.is_empty());
    for (i, c) in views.iter().enumerate() {
        let got = config_view(Some(&c["config"]).filter(|v| !v.is_null()), plant_max_discharge_w(&c["cfg"]));
        assert_eq!(norm(&got), norm(&c["out"]), "Sicht {i}");
    }
    for (i, c) in patches.iter().enumerate() {
        let got = match parse_patch(&c["body"], plant_max_discharge_w(&c["cfg"])) {
            Ok(p) => json!({ "ok": true, "patch": p }),
            Err((409, e)) => json!({ "ok": false, "status": 409, "error": e }),
            Err((_, e)) => json!({ "ok": false, "error": e }),
        };
        assert_eq!(norm(&got), norm(&c["out"]), "Schreiben {i}");
    }
}

/// Standort, Stufen und Engine verlassen die Box nie über die App-Sicht und kommen über sie nie herein.
#[test]
fn standort_stufen_engine_nie_in_der_app_sicht() {
    let cfg = json!({
        "enabled": true, "minSocPct": 20,
        "location": { "latitude": 52.1, "longitude": 13.2 }, "stages": [{ "x": 1 }], "engine": "milp",
    });
    let v = config_view(Some(&cfg), None);
    for k in ["location", "stages", "engine"] {
        assert!(v.get(k).is_none(), "{k} in der Sicht: {v}");
    }
    for k in ["location", "stages", "engine", "batteryCapacityKwh"] {
        let e = parse_patch(&json!({ "enabled": true, k: 1 }), None).expect_err(k);
        assert_eq!(e.0, 400, "{k}");
        assert!(e.1.starts_with("field_not_allowed:"), "{k}: {}", e.1);
    }
}

#[test]
fn kennung_nur_exakt() {
    let mut h = http::HeaderMap::new();
    assert!(!is_mobile_link(&h));
    h.insert("X-DVhub-Client", http::HeaderValue::from_static("mobile-link"));
    assert!(is_mobile_link(&h));
    h.insert("x-dvhub-client", http::HeaderValue::from_static("Mobile-Link"));
    assert!(!is_mobile_link(&h), "Wert exakt wie Node ===");
}

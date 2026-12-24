//! `forecast.pv.fogMode` (A-P13-51): nur `auto` und `off`; Unsinn fällt weg, dann gilt die Vorgabe „Automatisch“.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_config::sanitize::sanitize_raw_config;
use serde_json::{Value, json};

#[test]
fn nur_bekannte_werte_bleiben() {
    let get = |v: Value| {
        let r = sanitize_raw_config(&json!({ "forecast": { "pv": { "totalKwp": 5, "fogMode": v } } }), 0).unwrap();
        assert_eq!(r.raw["forecast"]["pv"]["totalKwp"], json!(5));
        r.raw["forecast"]["pv"].get("fogMode").cloned()
    };
    assert_eq!(get(json!("auto")), Some(json!("auto")));
    assert_eq!(get(json!("off")), Some(json!("off")));
    assert_ne!(get(json!("vielleicht")), Some(json!("off")));
    assert_ne!(get(json!(7)), Some(json!("off")));
}

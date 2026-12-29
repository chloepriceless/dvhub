//! `optimizer.tariff.feedInCtKwh` (0–100) und `feedInValidFrom` (JJJJ-MM-TT), Issue #49.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_config::sanitize::sanitize_raw_config;
use serde_json::{Value, json};

fn run(tariff: Value) -> (Value, Vec<String>) {
    let r = sanitize_raw_config(&json!({ "optimizer": { "tariff": tariff } }), 0).unwrap();
    (r.raw["optimizer"]["tariff"].clone(), r.violations.iter().map(|v| v.path.clone()).collect())
}

#[test]
fn gueltige_werte_bleiben_genau_und_leere_fallen_weg() {
    let voll = json!({ "feedInMode": "fixed", "feedInCtKwh": 28.7412, "feedInValidFrom": "2012-06-30" });
    assert_eq!(run(voll.clone()), (voll, vec![]));
    assert_eq!(run(json!({ "feedInCtKwh": "", "feedInValidFrom": "" })), (json!({}), vec![]));
    assert_eq!(run(json!({ "feedInMode": "spot" })), (json!({ "feedInMode": "spot" }), vec![]), "nichts kommt dazu");
}

#[test]
fn ungueltige_werte_werden_abgelehnt() {
    for (feld, wert) in [
        ("feedInCtKwh", json!(-1)),
        ("feedInCtKwh", json!(101)),
        ("feedInCtKwh", json!("viel")),
        ("feedInValidFrom", json!("30.06.2012")),
        ("feedInValidFrom", json!("2026-02-30")),
    ] {
        let (t, v) = run(json!({ feld: wert }));
        assert_eq!(t, json!({}), "{feld}");
        assert_eq!(v, vec![format!("optimizer.tariff.{feld}")]);
    }
}

//! `telemetry-runtime.js` @ 84694cce gegen Rust: Zeilen, „veraltet“ und AC-PV-Summe je Fall (Wanduhr-Zweig).

use dvhub_read::telemetry_runtime::{MonoView, ac_pv_total_w, build_live_telemetry_samples, live_snapshot_stale};
use serde_json::Value;

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => {
            x.iter().all(|(k, v)| same(v, y.get(k).unwrap_or(&Value::Null))) && y.iter().all(|(k, v)| x.contains_key(k) || v.is_null())
        }
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

#[test]
fn live_telemetrie_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/telemetry_runtime.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let mono = MonoView::default();
    let mut bad = Vec::new();
    let (mut rows_n, mut stale_n) = (0usize, 0usize);
    let cases = d["cases"].as_array().expect("cases");
    for c in cases {
        let id = c["id"].as_str().unwrap_or("?");
        let ts = c["ts"].as_str().unwrap_or("");
        let stale = live_snapshot_stale(ts, &c["meter"], &c["victron"], &mono);
        if Some(stale) != c["stale"].as_bool() {
            bad.push(format!("{id}: stale node {} / rust {stale}", c["stale"]));
        }
        stale_n += usize::from(stale);
        let ac = ac_pv_total_w(&c["victron"]);
        if c["acPvTotalW"].as_f64() != ac {
            bad.push(format!("{id}: acPvTotalW node {} / rust {ac:?}", c["acPvTotalW"]));
        }
        let managed = c["managed"].get("exManagedW");
        let rows =
            build_live_telemetry_samples(ts, c["resolutionSeconds"].as_f64().unwrap_or(1.0), &c["meter"], &c["victron"], managed, &mono);
        let got = serde_json::to_value(&rows).expect("json");
        rows_n += rows.len();
        if !same(&c["rows"], &got) {
            bad.push(format!("{id}:\n  node {}\n  rust {got}", c["rows"]));
        }
    }
    assert!(cases.len() >= 200 && rows_n >= 5000 && stale_n >= 50, "zu wenig Abdeckung: {} Fälle, {rows_n} Zeilen", cases.len());
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn veraltet_monoton_bei_uhrsprung() {
    // Wanduhr sagt „gerade gelesen“, monoton liegt die Lesung 100 s zurück → veraltet (A26).
    let t0 = std::time::Instant::now();
    let ts_ms = 1_765_000_000_000i64;
    let ts = dvhub_types::tz::iso_string(ts_ms as f64).expect("iso");
    let meter = serde_json::json!({ "ok": true, "updatedAt": ts_ms });
    let victron = serde_json::json!({ "pvPowerW": 5, "fieldUpdatedAt": { "pvPowerW": ts_ms } });
    let mut fu = std::collections::BTreeMap::new();
    fu.insert("pvPowerW".to_string(), t0);
    let snap = t0 + std::time::Duration::from_secs(100);
    let mono = MonoView { meter_updated: Some(snap), field_updated: Some(&fu), ..Default::default() };
    assert!(live_snapshot_stale(&ts, &meter, &victron, &mono));
    // Ohne Marken: Wanduhr, frisch.
    assert!(!live_snapshot_stale(&ts, &meter, &victron, &MonoView::default()));
}

/// Profil ohne Netzzähler (SMA Sunny Island, `meter.absent`): Der Zähler meldet `ok: false` mit dem festen Grund. Das
/// ist kein Lesefehler: frische Werte des Geräts (hier der SoC) bleiben frisch (Codex 553a91ed).
#[test]
fn profil_ohne_zaehler_ist_nicht_veraltet() {
    let ts_ms = 1_765_000_000_000i64;
    let ts = dvhub_types::tz::iso_string(ts_ms as f64).expect("iso");
    let meter = serde_json::json!({ "ok": false, "error": dvhub_drivers::poller::METER_ABSENT_REASON, "updatedAt": ts_ms });
    let victron = serde_json::json!({ "soc": 55, "fieldUpdatedAt": { "soc": ts_ms } });
    assert!(!live_snapshot_stale(&ts, &meter, &victron, &MonoView::default()));
    // Ein echter Zählerfehler bleibt veraltet.
    let kaputt = serde_json::json!({ "ok": false, "error": "modbus timeout", "updatedAt": ts_ms });
    assert!(live_snapshot_stale(&ts, &kaputt, &victron, &MonoView::default()));
}

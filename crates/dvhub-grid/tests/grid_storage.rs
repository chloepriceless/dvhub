//! Node `test/grid-storage.test.js` @84694cce (alle sechs Tests) und der Port `ctx.ports.grid_storage` samt
//! Minuten-Messung (Node eos-forecast-bridge.js 772–781, 1564–1566).

use dvhub_core::ports::GridStorageSeries;
use dvhub_grid::grid_storage::*;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn parse(s: &str) -> f64 {
    dvhub_types::jsdate::date_parse(s).expect("Testwert") as f64
}

#[test]
fn netzladen_pv_braucht_schalter_und_mispel_netzspeicher_nur_schalter() {
    assert!(!is_grid_charge_licensed(&json!({"optimizer": {"allowGridCharge": true}})));
    assert!(is_grid_charge_licensed(&json!({"optimizer": {"allowGridCharge": true, "mispel": {"mode": "pauschal"}}})));
    assert!(is_grid_charge_licensed(&json!({"optimizer": {"allowGridCharge": true, "mispel": {"mode": "abgrenzung"}}})));
    assert!(is_grid_charge_licensed(&json!({"optimizer": {"allowGridCharge": true, "gridStorageOnly": true}})));
    assert!(!is_grid_charge_licensed(&json!({"optimizer": {"gridStorageOnly": true}})));
    assert!(!is_grid_storage_only(&json!({"optimizer": {"gridStorageOnly": "true"}})), "nur echtes true");
}

#[test]
fn netzbezug_aus_dem_zaehlerwert_je_nach_vorzeichenregel() {
    assert_eq!(grid_import_w(Some(&json!(120)), Some(&json!("grid_import"))), Some(120.0));
    assert_eq!(grid_import_w(Some(&json!(-120)), Some(&json!("feed_in"))), Some(120.0));
    assert_eq!(grid_import_w(None, Some(&json!("feed_in"))), None);
}

#[test]
fn ruhebedarf_median_nur_wenn_der_akku_ruht() {
    let mut est = StandbyEstimator::new();
    assert_eq!(est.estimate_w(), None);
    for i in 0..30 {
        est.sample(Some(&json!(80 + (i % 3) * 10)), Some(&json!(20)));
    }
    assert!(!est.sample(Some(&json!(9000)), Some(&json!(8800))), "Akku lädt");
    assert!(!est.sample(Some(&json!(-5000)), Some(&json!(0))), "Einspeisung ist kein Ruhebedarf");
    assert!(!est.sample(Some(&json!(90)), Some(&Value::Null)), "Akkuleistung unbekannt");
    assert_eq!(est.estimate_w(), Some(90.0));
}

#[test]
fn ruhebedarf_fuer_die_planung_fest_vor_messung_vor_100_w() {
    let mut est = StandbyEstimator::new();
    assert_eq!(resolve_standby_w(&json!({"optimizer": {}}), Some(&est)), (STANDBY_FALLBACK_W, "fallback"));
    for _ in 0..25 {
        est.sample(Some(&json!(60)), Some(&json!(0)));
    }
    assert_eq!(resolve_standby_w(&json!({"optimizer": {"gridStorageStandbyW": 0}}), Some(&est)), (60.0, "measured"));
    assert_eq!(resolve_standby_w(&json!({"optimizer": {"gridStorageStandbyW": 150}}), Some(&est)), (150.0, "config"));
}

#[test]
fn reihen_fuer_eos_pv_0_je_viertelstunde_ruhebedarf_je_stunde() {
    let now = parse("2026-10-06T10:20:00Z");
    let prices = [json!({"start": "2026-10-06T10:00:00Z"}), json!({"start": "2026-10-07T21:45:00Z"})];
    let (pv, load) = build_grid_storage_series(&prices, 120.0, now);
    assert_eq!(load[0]["start"], "2026-10-06T08:00:00.000Z", "zwei Stunden vor jetzt");
    assert_eq!(load.last().expect("Testwert")["start"], "2026-10-07T21:00:00.000Z");
    assert_eq!(pv.last().expect("Testwert")["start"], "2026-10-07T21:45:00.000Z");
    assert_eq!(pv.len(), load.len() * 4);
    assert!(pv.iter().all(|s| s["powerW"] == json!(0)));
    assert!(load.iter().all(|s| s["powerW"] == json!(120)));
    assert_eq!(build_grid_storage_series(&[], 120.0, now), (vec![], vec![]));
}

#[test]
fn netzladen_bewusst_ohne_mispel_nur_mit_allow_grid_charge() {
    assert!(is_grid_charge_licensed(&json!({"optimizer": {"allowGridCharge": true, "gridChargeWithoutMispel": true}})));
    assert!(!is_grid_charge_licensed(&json!({"optimizer": {"allowGridCharge": false, "gridChargeWithoutMispel": true}})));
    assert!(!is_grid_charge_licensed(&json!({"optimizer": {"allowGridCharge": true, "gridChargeWithoutMispel": false}})));
    assert!(is_mispel_released(&json!({"optimizer": {"gridChargeWithoutMispel": true}})));
    assert!(!is_mispel_released(&json!({"optimizer": {"mispel": {"mode": "none"}}})));
    assert!(!is_grid_charge_without_mispel(&json!({"optimizer": {"gridChargeWithoutMispel": "true"}})), "nur echtes true");
}

/// `sampleStandby` + Port: misst nur bei „Nur Netzspeicher“ und `meter.ok`, Vorzeichen über `gridPositiveMeans`;
/// der Port liefert `{pvSlots, loadSlots, gridStorage: {standbyW, standbySource, samples}}` wie die Brücke.
#[test]
fn minuten_messung_und_port_wie_die_bruecke() {
    let est = Arc::new(Mutex::new(StandbyEstimator::new()));
    let cfg = json!({"optimizer": {"gridStorageOnly": true}, "gridPositiveMeans": "feed_in"});
    let st = |ok: bool, w: f64| json!({"meter": {"ok": ok, "grid_total_w": w}, "victron": {"batteryPowerW": 5}});
    for _ in 0..25 {
        sample_standby(&mut est.lock().expect("Testwert"), &json!({"optimizer": {}}), &st(true, -70.0));
        sample_standby(&mut est.lock().expect("Testwert"), &cfg, &st(false, -70.0));
    }
    assert_eq!(est.lock().expect("Testwert").count(), 0, "ohne Betriebsart oder ohne meter.ok keine Messung");
    for _ in 0..25 {
        sample_standby(&mut est.lock().expect("Testwert"), &cfg, &st(true, -70.0));
    }
    assert_eq!(est.lock().expect("Testwert").count(), 25);
    let view = GridStorageView { estimator: Arc::clone(&est) };
    let now = parse("2026-10-06T10:20:00Z");
    let r = view.grid_storage_series(&cfg, &[json!({"ts": parse("2026-10-06T11:00:00Z")})], now).expect("Testwert");
    assert_eq!(r["gridStorage"], json!({"standbyW": 70, "standbySource": "measured", "samples": 25}));
    assert_eq!(r["loadSlots"].as_array().expect("Testwert").len(), 4, "08:00 bis 11:00");
    assert_eq!(r["loadSlots"][0], json!({"start": "2026-10-06T08:00:00.000Z", "powerW": 70}));
    assert_eq!(r["pvSlots"].as_array().expect("Testwert").len(), 16);
}

/// Ränder, die die Node-Tests nicht abdecken; Soll aus Node `grid-storage.js` @84694cce (Sonde 08.12.): Median
/// 60,5 → `Math.round` 61; Akku genau ±100 W ruht noch, 100,5 W nicht; Bezug genau 2000 W zählt, 2000,5 W nicht;
/// Text-Zahlen über `Number()`; 720 Werte Fenster; fester Wert höchstens 2000 W, auch als Text.
#[test]
fn raender_wie_node() {
    let mut e = StandbyEstimator::new();
    for _ in 0..10 {
        e.sample(Some(&json!(60)), Some(&json!(0)));
        e.sample(Some(&json!(61)), Some(&json!(0)));
    }
    assert_eq!(e.estimate_w(), Some(61.0));
    let mut e2 = StandbyEstimator::new();
    let acc: Vec<bool> = [
        (json!(50), json!(100)),
        (json!(50), json!(-100.5)),
        (json!(2000), json!(0)),
        (json!(2000.5), json!(0)),
        (json!("70"), json!("0")),
    ]
    .iter()
    .map(|(i, b)| e2.sample(Some(i), Some(b)))
    .collect();
    assert_eq!(acc, [true, false, true, false, true]);
    let mut e3 = StandbyEstimator::new();
    for _ in 0..720 {
        e3.sample(Some(&json!(10)), Some(&json!(0)));
    }
    for _ in 0..361 {
        e3.sample(Some(&json!(500)), Some(&json!(0)));
    }
    assert_eq!((e3.count(), e3.estimate_w()), (720, Some(500.0)));
    assert_eq!(resolve_standby_w(&json!({"optimizer": {"gridStorageStandbyW": 5000}}), Some(&e)), (2000.0, "config"));
    assert_eq!(resolve_standby_w(&json!({"optimizer": {"gridStorageStandbyW": "150"}}), None), (150.0, "config"));
}

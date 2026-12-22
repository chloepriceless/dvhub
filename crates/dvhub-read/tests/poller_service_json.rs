//! Zustandsscheiben des Poll-Dienstes in Node-Gestalt (Befund Eigen-Schatten 08.12.: Zählerfelder hießen gridL1W
//! statt grid_l1_w – die Live-Telemetrie fand dadurch keine Netzreihen).

use dvhub_drivers::poller::MeterState;
use dvhub_read::poller_service::meter_json;
use dvhub_read::telemetry_runtime::{MonoView, build_live_telemetry_samples};

#[test]
fn zaehler_mit_node_schluesseln_und_netzreihen() {
    let m = MeterState {
        ok: true,
        updated_at: Some(1_765_000_000_000),
        grid_l1_w: Some(-1061.0),
        grid_l2_w: Some(-911.0),
        grid_l3_w: Some(-761.0),
        grid_total_w: Some(-2733.0),
        ..Default::default()
    };
    let j = meter_json(&m);
    for k in ["grid_l1_w", "grid_l2_w", "grid_l3_w", "grid_total_w", "ok", "updatedAt", "consecutiveErrors", "nextRetryAt"] {
        assert!(j.get(k).is_some(), "{k} fehlt in {j}");
    }
    let ts = dvhub_types::tz::iso_string(1_765_000_000_000.0).expect("iso");
    let rows = build_live_telemetry_samples(&ts, 2.0, &j, &serde_json::json!({}), None, &MonoView::default());
    let keys: Vec<&str> = rows.iter().map(|r| r.series_key.as_str()).collect();
    assert_eq!(keys, ["grid_l1_w", "grid_l2_w", "grid_l3_w", "grid_total_w"]);
}

#[test]
fn victron_anfangsgestalt_wie_node() {
    let j = dvhub_read::poller_service::victron_json(&dvhub_drivers::poller::VictronState::default());
    for k in ["secondBatteryChargeW", "secondBatterySocPct", "batteryToSecondBatteryW", "acPv2L1W", "soc"] {
        assert!(j.get(k).is_some(), "{k} fehlt");
    }
    assert_eq!(j["secondBatteryChargeW"], serde_json::Value::Null);
}

#[test]
fn veraltet_reist_im_live_sample_mit() {
    // `meta.stale` der Zeile → `LiveSample.stale` (Energie zählt, Abdeckung nicht).
    let m = MeterState { ok: true, updated_at: Some(1_765_000_000_000), grid_total_w: Some(-2733.0), ..Default::default() };
    let ts = dvhub_types::tz::iso_string(1_765_000_000_000.0).expect("iso");
    let mut rows = build_live_telemetry_samples(&ts, 2.0, &meter_json(&m), &serde_json::json!({}), None, &MonoView::default());
    assert!(!rows.is_empty());
    let frisch = dvhub_read::telemetry_runtime::to_live_samples(&rows, 1, std::time::Instant::now());
    assert!(frisch.iter().all(|s| !s.stale));
    for r in &mut rows {
        r.meta = Some(serde_json::json!({"stale": true}));
    }
    let alt = dvhub_read::telemetry_runtime::to_live_samples(&rows, 1, std::time::Instant::now());
    assert!(alt.iter().all(|s| s.stale));
}

#[test]
fn kennungsprobe_steht_in_victron_wie_node() {
    // Befund Profil-Schatten (e3dc, kostal, solaredge): Node hält das Ergebnis in `state.victron.identityProbe`
    // (polling.js 705, /api/status `victron.identityProbe` und oben `identityProbe`); ohne Probe fehlt der Schlüssel.
    use dvhub_drivers::identity::{ProbeResult, ProbeState, Status};
    let leer = dvhub_read::poller_service::victron_json(&dvhub_drivers::poller::VictronState::default());
    assert!(leer.get("identityProbe").is_none(), "ohne Probe kein Schlüssel");
    let v = dvhub_drivers::poller::VictronState {
        identity_probe: Some(ProbeState {
            result: ProbeResult { status: Status::Mismatch, hidden: vec!["meter".into()], checks: vec![], text: "passt nicht".into() },
            checked_at: 1,
            recheck_error: None,
            recheck_failed_at: None,
        }),
        ..Default::default()
    };
    let j = dvhub_read::poller_service::victron_json(&v);
    assert_eq!(j["identityProbe"]["status"], "mismatch");
    assert_eq!(j["identityProbe"]["checkedAt"], 1);
}

#[test]
fn anfangsgestalt_fuer_zwischenstaende_wie_node() {
    // server.js 396: vor dem ersten Takt updatedAt 0, Ableitungen null, keine Netzspannung (Profil-Schatten SMA).
    let v = dvhub_read::poller_service::victron_initial();
    assert_eq!(v["updatedAt"], 0);
    for k in ["pvTotalW", "pvAcW", "solarToGridW", "batteryChargeW", "soc"] {
        assert_eq!(v[k], serde_json::Value::Null, "{k}");
    }
    assert!(v.get("gridVoltage").is_none());
}

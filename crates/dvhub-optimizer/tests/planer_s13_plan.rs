//! S13-Planer, Plan und Dienst (Korrekturen nach Gegenprüfung, Befunde aus `05-optimierer-dienst.md`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;

/// P2 „Viertelstundenpläne als Stundenleistung“: vier Viertelstunden mit 4000, 0, 0, 0 W ergeben 1000 W für die Stunde
/// (Node: 4000 W, erster Slot). Vorher rot.
#[test]
fn stundenreihe_ist_die_mittlere_leistung_der_viertelstunden() {
    use dvhub_optimizer::eos_service::build_run_record;
    use dvhub_optimizer::internal_planner::InternalPlan;
    let now = 1_700_000_000_000.0_f64;
    let hour = (now / 3_600_000.0).floor() * 3_600_000.0;
    let q = 900_000.0;
    let slots: Vec<_> = [4000, 0, 0, 0]
        .iter()
        .enumerate()
        .map(|(i, p)| json!({"ts": hour + q * i as f64, "endTs": hour + q * (i as f64 + 1.0), "powerW": p}))
        .collect();
    let rec = build_run_record("eos", &slots, &InternalPlan::default(), &json!(4), now);
    let first = rec["series"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["seriesKey"] == json!("battery_power_w") && p["ts"] == json!(dvhub_optimizer::jsv::iso(hour as i64)))
        .unwrap();
    assert_eq!(first["value"], json!(1000), "{first}");
}

/// P2 „Zugangsdaten“: der Zielschlüssel im Status enthält keine Zugangsdaten aus der Adresse. Vorher rot.
#[test]
fn zielschluessel_ohne_zugangsdaten() {
    let cfg = json!({"optimizer": {"eosProxy": {"url": "https://benutzer:geheim@eos.example.org:8503/pfad"}}});
    let key = dvhub_optimizer::eos_adapter::eos_target_key(&cfg);
    assert!(!key.contains("geheim") && !key.contains("benutzer"), "{key}");
    assert!(key.contains("eos.example.org:8503/pfad"), "{key}");
}

/// P2 „Abfahrten weiterer Autos“: nur das zweite Auto ist angemeldet, die Abfahrt zählt für die Horizontwahl. Vorher rot:
/// keine Frist.
#[test]
fn abfahrt_des_zweiten_autos_zaehlt_fuer_den_horizont() {
    use dvhub_optimizer::eos_push::{PushDeps, collect_planning_deadlines};
    struct D;
    impl PushDeps for D {
        fn ev_extra_car_ids(&self, _cfg: &serde_json::Value) -> Vec<String> {
            vec!["ev22".into()]
        }
        fn ev_car_departure(&self, car: &str, _cfg: &serde_json::Value, now: f64) -> serde_json::Value {
            assert_eq!(car, "ev22");
            json!({"enabled": true, "departureAt": dvhub_optimizer::jsv::iso((now + 10.0 * 3_600_000.0) as i64)})
        }
    }
    let now = 1_700_000_000_000.0;
    let cfg = json!({"optimizer": {"eosOptimizeEv": true}});
    let state = json!({"optimizer": {"eosEv": {"register": false}, "eosEvCars": {"ev22": {"decision": {"register": true}}}}});
    let d = collect_planning_deadlines(&cfg, &state, now, &D);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].kind, "ev");
    assert!((d[0].at_ms - (now + 10.0 * 3_600_000.0)).abs() < 1.0);
}

/// Codex 0.4.2 gesamt Runde 5, P1: Ein gemerkter Alt-Plan (`eos-last-plan.json`) mit „Akku speist für PV-Platz ein“ (`closedLoopExport` mit
/// `minSocPct`, A-P09-40, entfernt) läuft nie mehr, auch nicht mit Netzladen-Freigabe. Gewöhnliche Akku-Einspeisung bleibt.
#[test]
fn alter_platz_schaffen_slot_aus_gemerktem_plan_faellt_weg() {
    use dvhub_optimizer::eos_adapter::released_eos_grid_slots;
    let alt = json!({"lever": "gridSetpointW", "powerW": -3000, "batteryShareW": 3000, "closedLoopExport": true, "minSocPct": 40});
    let normal = json!({"lever": "gridSetpointW", "powerW": -1000, "batteryShareW": 1000, "closedLoopExport": true});
    for cfg in [
        json!({"optimizer": {"allowGridDischarge": true, "allowGridCharge": false}}),
        json!({"optimizer": {"allowGridDischarge": true, "allowGridCharge": true}}),
        json!({"optimizer": {}}),
    ] {
        let kept = released_eos_grid_slots(&[alt.clone(), normal.clone()], &cfg);
        assert!(kept.iter().all(|s| s.get("minSocPct").is_none()), "{cfg}: {kept:?}");
    }
}

/// Dasselbe für gespeicherte Regeln beim Start (`read_optimizer_rules`).
#[test]
fn alte_platz_schaffen_regel_wird_nicht_wiederhergestellt() {
    use dvhub_optimizer::rule_store::read_optimizer_rules;
    let now = 1_800_000_000_000.0_f64;
    let rule = |extra: serde_json::Value| {
        let mut r = json!({"source": "forecast_optimizer", "optimizer": "internal", "target": "gridSetpointW", "value": -3000,
            "slotEndTs": now + 900_000.0, "closedLoopExport": true, "batteryShareW": 3000});
        r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        r
    };
    let dir = std::env::temp_dir().join(format!("dvhub-regeln-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("rules.json");
    std::fs::write(&file, json!({"rules": [rule(json!({"minSocPct": 40})), rule(json!({}))]}).to_string()).unwrap();
    let (rules, _) = read_optimizer_rules(&file, now, 3_600_000.0, None);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(rules.len(), 1, "{rules:?}");
    assert!(rules[0].get("minSocPct").is_none());
}

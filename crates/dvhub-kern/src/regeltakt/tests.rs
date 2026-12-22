//! Hand-Tests des Regeltakts (Fälle aus den Node-Tests `schedule-eval*`, `nothalt-als-ob-aus`,
//! `c2-write-safety-gate`, `control-commands`).
use super::*;

#[test]
fn grenzen_wie_node() {
    assert_eq!(control_write_bounds_error("gridSetpointW", f64::NAN), Some(json!({"error": "value_not_finite"})));
    assert_eq!(control_write_bounds_error("gridSetpointW", 100_001.0).map(|e| e["error"].clone()), Some(json!("value_out_of_range")));
    assert_eq!(control_write_bounds_error("gridSetpointW", -100_000.0), None);
    assert_eq!(control_write_bounds_error("maxDischargeW", -1.0), None, "−1 = unbegrenzt");
    assert!(control_write_bounds_error("maxDischargeW", -2.0).is_some());
    assert!(control_write_bounds_error("feedExcessDcPv", 0.5).is_some());
    assert!(control_write_bounds_error("chargeCurrentA", 1000.5).is_some());
}

#[test]
fn min_soc_boden_und_schritte() {
    assert_eq!(clamp_min_soc(12.0, 5.0), (10.0, true));
    assert_eq!(clamp_min_soc(3.0, 5.0), (5.0, true));
    assert_eq!(clamp_min_soc(20.0, 5.0), (20.0, false));
    assert_eq!(clamp_min_soc(6.0, 7.0), (10.0, true), "nie unter den Boden");
    assert_eq!(clamp_min_soc(f64::NAN, 5.0), (5.0, true));
}

#[test]
fn lokale_minute_berlin() {
    // 2026-12-08 00:30 UTC = 01:30 MEZ
    assert_eq!(local_minutes_of_day(1_796_689_800_000), 90);
    // 2026-07-01 22:15 UTC = 00:15 MESZ
    assert_eq!(local_minutes_of_day(1_782_944_100_000), 15);
}

#[test]
fn plan_alter() {
    let mono = Instant::now();
    let keep = eos_plan_keep_ms(&json!({}));
    assert_eq!(keep, 12.0 * 3_600_000.0);
    assert_eq!(eos_plan_keep_ms(&json!({"optimizer": {"eosPlanKeepHours": 0}})), 0.0);
    assert_eq!(plan_rule_age_state(&json!({"value": 1}), keep, 0, mono), "ok", "nicht aus der Ablage");
    let r = |plan_at: Value, age: f64| json!({"planAt": plan_at, "_stored": {"ageMs": age}});
    assert_eq!(plan_rule_age_state(&r(json!(null), 0.0), keep, 0, mono), "unknown");
    assert_eq!(plan_rule_age_state(&r(json!(1000), 0.0), 0.0, 2000, mono), "expired");
    assert_eq!(plan_rule_age_state(&r(json!(1000), keep + 1.0), keep, 2000, mono), "expired", "monotones Alter zählt");
    assert_eq!(plan_rule_age_state(&r(json!(1_000_000), 0.0), keep, 1_000_000 - 300_001, mono), "future");
    assert_eq!(plan_rule_age_state(&r(json!(1_000_000), 0.0), keep, 1_000_000 + 1000, mono), "ok");
}

#[test]
fn netzladen_freigabe() {
    let eos_rule = json!({"source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW", "value": 3000});
    let int_rule = json!({"source": "forecast_optimizer", "optimizer": "internal", "target": "gridSetpointW", "value": 3000});
    let hold =
        json!({"source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW", "value": 3000, "closedLoopHold": true});
    assert!(is_eos_grid_charge_rule(Some(&eos_rule)));
    assert!(!is_eos_grid_charge_rule(Some(&int_rule)));
    assert!(!is_eos_grid_charge_rule(Some(&hold)));
    let allow = json!({"optimizer": {"allowGridCharge": true}});
    assert!(!plan_rule_grid_charge_ok(&eos_rule, &allow), "EOS braucht MiSpeL-Freigabe");
    assert!(plan_rule_grid_charge_ok(&int_rule, &allow));
    let mispel = json!({"optimizer": {"allowGridCharge": true, "mispel": {"mode": "pauschal"}}});
    assert!(plan_rule_grid_charge_ok(&eos_rule, &mispel));
    let ems = json!({"controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "sungrow-ems"}}});
    assert!(plan_rule_grid_charge_ok(&eos_rule, &ems), "Sungrow-EMS deckelt selbst auf die Last");
    assert!(plan_rule_grid_charge_ok(&json!({"target": "gridSetpointW", "value": -5}), &json!({})));
}

#[test]
fn stufe_aus_dem_namen() {
    assert_eq!(infer_severity("control_write_error"), Severity::Error);
    assert_eq!(infer_severity("control_write_rejected"), Severity::Warn);
    assert_eq!(infer_severity("control_write"), Severity::Info);
}

/// Node `JSON.stringify([...])`: der Schlüssel wird mit dem gespeicherten Node-Wert (`device.identifyKey`) verglichen.
#[test]
fn kennungs_schluessel_wie_json_stringify() {
    let cfg = json!({"manufacturer": "x", "identify": {"range": [1.5, 2.0, 0.000001], "scale": 1.2345678901234568e20}});
    assert_eq!(register_identify_key(&cfg), r#"["x",null,null,null,null,null,null,[1.5,2,0.000001],123456789012345680000]"#);
}

/// Node läuft einfädig: ein Speichern der Config gerät nie mitten in einen Regeltakt. Hier schon (der Takt wartet auf
/// den Wechselrichter): neue Standardwerte dürfen dann nicht vom Regel-Speichern des Takts zurückgedreht werden.
#[tokio::test]
async fn speichern_waehrend_des_takts_dreht_standardwerte_nicht_zurueck() {
    let dir = std::env::temp_dir().join(format!("dvhub-kern-standardwerte-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mit = |w: i64| json!({"schedule": {"rules": [], "defaultGridSetpointW": w, "defaultFeedExcessDcPv": 1}});
    let lade = |cfg: Value| {
        let mut lc = dvhub_core::empty_config(dir.join("config.json"));
        lc.effective_config = cfg.clone();
        lc.raw_config = cfg;
        lc
    };
    let ctx = dvhub_core::Ctx::for_tests(lade(mit(-40)), Arc::new(dvhub_core::SystemClock), dvhub_core::paths::Paths::for_tests(&dir));
    let kern = crate::service::boot(&ctx).await;
    let mut takt = kern.st.lock().await;
    ctx.config.publish(lade(mit(-55)));
    for d in ctx.ports.config_saved.all() {
        d.after_save(&["schedule.defaultGridSetpointW".into()], &mit(-55));
    }
    kern.persist_rules(&mut takt, "config_persist", false);
    assert_eq!(ctx.config.effective()["schedule"]["defaultGridSetpointW"], -55, "Config zurückgedreht");
    assert_eq!(takt.schedule["config"]["defaultGridSetpointW"], -55, "Takt rechnet mit dem alten Wert weiter");
    drop(takt);
    let _ = std::fs::remove_dir_all(&dir);
}

/// P2-1: Wird der FoxESS-Netz-Sollwert im Betrieb abgeschaltet, bleibt kein „aktiver“ Sollwert stehen. Andere Hersteller unverändert.
#[tokio::test]
async fn abgeschalteter_foxess_sollwert_ist_nicht_mehr_aktiv() {
    for (emulate, bleibt) in [("foxess-h1", false), ("sofar", true)] {
        let dir = std::env::temp_dir().join(format!("dvhub-kern-fox-{emulate}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("Ordner");
        let cfg = json!({"controlWrite": {"gridSetpointW": {"enabled": false, "emulate": emulate}}, "schedule": {"rules": []}});
        let mut lc = dvhub_core::empty_config(dir.join("config.json"));
        lc.effective_config = cfg.clone();
        lc.raw_config = cfg;
        let ctx = dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::SystemClock), dvhub_core::paths::Paths::for_tests(&dir));
        let kern = crate::service::boot(&ctx).await;
        kern.st.lock().await.active_set("gridSetpointW", json!({"value": -2000, "source": "eos_optimization"}));
        kern.evaluate_schedule().await;
        let st = kern.st.lock().await;
        let held = st.schedule.get("active").and_then(|a| a.get("gridSetpointW")).filter(|v| !v.is_null());
        assert_eq!(held.is_some(), bleibt, "{emulate}: {held:?}");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

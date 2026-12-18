//! Einspeisegrenze der Planung (A-P09-39): Auflösung wie `dvhub-watch`, Weitergabe an EOS, gestrecktes Laden vom
//! Kern bis zur Plan-Regel.
#![allow(clippy::unwrap_used)]

use dvhub_control::feed_in_cap::{export_limit_w, feed_in_cap_limit_w};
use dvhub_optimizer::eos_adapter::{clamp_eos_export, pull_grid_setpoints};
use dvhub_optimizer::eos_config_sync::pv_charge_stretch;
use serde_json::{Value, json};

#[test]
fn aufloesung_wie_der_waechter() {
    let plants = json!({"userEnergyPricing": {"pvPlants": [{"kwp": 9.0}, {"baseKwp": 18.005, "kwp": 3}, {"kwp": -1}]}});
    let total = json!({"forecast": {"pv": {"totalKwp": "12.5"}}});
    let caps = [
        json!(null),
        json!({}),
        json!({"mode": ""}),
        json!({"mode": "none"}),
        json!({"mode": "pct60"}),
        json!({"mode": "pct70"}),
        json!({"mode": "pct", "percent": 50}),
        json!({"mode": "pct", "percent": 0}),
        json!({"mode": "pct", "percent": 101}),
        json!({"mode": "pct"}),
        json!({"mode": "watts", "watts": 6000.5}),
        json!({"mode": "watts", "watts": 0}),
        json!({"mode": "watts", "watts": -0.4}),
        json!({"mode": "watts", "watts": ""}),
        json!({"mode": "watts", "watts": null}),
        json!({"mode": "watts"}),
        json!({"mode": "quatsch"}),
    ];
    for base in [json!({}), plants, total] {
        for cap in &caps {
            let mut cfg = base.clone();
            cfg["feedInCap"] = cap.clone();
            assert_eq!(feed_in_cap_limit_w(&cfg), dvhub_watch::feed_in_cap::resolve_feed_in_cap(&cfg).limit_w, "{cfg}");
        }
    }
}

#[test]
fn kleinere_grenze_gilt_und_kuerzt_den_sollwert() {
    let cfg = |connection: f64, cap: Value| json!({"system": {"power": {"gridConnectionExportLimitW": connection}}, "feedInCap": cap});
    let w = |x: f64| json!({"mode": "watts", "watts": x});
    assert_eq!(export_limit_w(&cfg(0.0, json!(null))), None);
    assert_eq!(export_limit_w(&cfg(5000.0, json!(null))), Some(5000.0));
    assert_eq!(export_limit_w(&cfg(0.0, w(6000.0))), Some(6000.0));
    assert_eq!(export_limit_w(&cfg(5000.0, w(6000.0))), Some(5000.0));
    assert_eq!(export_limit_w(&cfg(5000.0, w(4000.0))), Some(4000.0));
    assert_eq!(export_limit_w(&cfg(5000.0, w(0.0))), Some(0.0));
    let slots = vec![json!({"lever": "gridSetpointW", "powerW": -9000, "batteryShareW": 7000})];
    let cut = clamp_eos_export(slots, &cfg(0.0, w(6000.0)));
    assert_eq!((&cut[0]["powerW"], &cut[0]["batteryShareW"]), (&json!(-6000), &json!(6000)));
}

#[test]
fn strecken_nur_mit_grenze_fester_verguetung_und_victron() {
    let cfg = json!({"controlWrite": {"gridSetpointW": {"enabled": true}}});
    assert!(pv_charge_stretch(&cfg, Some(6000.0)));
    assert!(!pv_charge_stretch(&cfg, None));
    assert!(!pv_charge_stretch(&cfg, Some(1.0)), "Nulleinspeisung");
    for (path, value) in
        [("manufacturer", json!("sungrow")), ("optimizer", json!({"tariff": {"feedInMode": "Spot"}})), ("controlWrite", json!({}))]
    {
        let mut c = cfg.clone();
        c[path] = value;
        assert!(!pv_charge_stretch(&c, Some(6000.0)), "{path}");
    }
}

#[test]
fn plan_slot_wird_zur_stretch_regel() {
    let t0 = 1_781_000_000_000_i64 / 900_000 * 900_000;
    let row = |i: i64, set: f64, stretch: Value| json!({"ts_utc": dvhub_optimizer::jsdate::iso(t0 + i * 900_000), "dvhubSetpointW": set, "pvWh": 2000, "loadWh": 100, "socPct": 40, "pvStretch": stretch});
    let st = json!({"minChargeW": 1250, "minSocPct": 38.5, "minPvW": 4000});
    let sol = json!({"planner": "ohmrakel42", "slotMinutes": 15, "rows": [row(0, -6000.0, st.clone()), row(1, -6000.0, json!(null)), row(2, 0.0, st.clone())]});
    let slots = pull_grid_setpoints(
        Some(&sol),
        None,
        300.0,
        &json!({}),
        &mut json!({"eosRealPriceEnd": dvhub_optimizer::jsdate::iso(t0 + 86_400_000), "eosEstimatesClearedAt": 1}),
        t0 as f64,
    )
    .unwrap();
    assert_eq!(slots.len(), 2);
    assert_eq!((&slots[0]["lever"], &slots[0]["pvStretch"], &slots[0]["chargeReserveW"]), (&json!("dcExportMode"), &st, &Value::Null));
    assert_eq!(slots[1]["pvStretch"], Value::Null);
    let rules = dvhub_optimizer::schedule_builder::build_schedule_rules(&dvhub_optimizer::schedule_builder::RuleInput {
        slots: &slots,
        source: "forecast_optimizer",
        optimizer: "eos",
        timezone: "Europe/Berlin",
        plan_at: None,
    })
    .unwrap();
    assert_eq!(rules[0]["pvStretch"], st);
    assert_eq!(rules[1].get("pvStretch"), None);
}

struct KeinAuto;
impl dvhub_core::ports::EvPlanInput for KeinAuto {
    fn items(&self) -> Vec<dvhub_core::ports::EvPlanItem> {
        Vec::new()
    }
}

/// Aufnahme r005, umgestellt auf feste Vergütung, 10 kWp mit 60 % und zwei klare Tage ab Mitternacht UTC.
fn lauf(stretch: bool, room: bool) -> (Value, Value, Value, i64) {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine/r005.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let start = dvhub_optimizer::jsdate::date_parse("2026-06-21T00:00:00Z").unwrap();
    let engine = dvhub_optimizer::ohm_engine::OhmEngine::new(start);
    let series = |key: &str, f: &dyn Fn(f64) -> f64| {
        let data: serde_json::Map<String, Value> = (-12..4 * 72)
            .map(|i: i64| (dvhub_optimizer::jsdate::iso(start + i * 900_000), json!({key: f((i.rem_euclid(96)) as f64 / 4.0)})))
            .collect();
        json!({"data": data})
    };
    let sun = |h: f64| if h > 4.0 && h < 20.0 { 8400.0 * (std::f64::consts::PI * (h - 4.0) / 16.0).sin().powf(1.6) } else { 0.0 };
    let (mut solution, mut native, mut config) = (Value::Null, Value::Null, Value::Null);
    for ex in rec["exchange"].as_array().unwrap() {
        let (method, mut path) = (ex["method"].as_str().unwrap(), ex["path"].as_str().unwrap());
        let mut body = ex.get("body").filter(|b| !b.is_null()).cloned();
        match path {
            p if p.ends_with("export_limit_w") => body = Some(json!(6000)),
            p if p.ends_with("direct_marketing_enabled") => body = Some(json!(false)),
            p if p.ends_with("interval_sec") && p.contains("optimization") => body = Some(json!(900)),
            p if p.ends_with("/devices/batteries") => {
                let b = &mut body.as_mut().unwrap()["battery1"];
                b["profile_adjustment"]["nominal_capacity_wh"] = json!(10_000);
                b["profile_adjustment"]["max_charge_power_w"] = json!(5000);
                b["pv_charge_switchable"] = json!(false);
                if stretch {
                    b["pv_charge_stretch"] = json!(true);
                }
                if room {
                    b["grid_export_for_pv_room"] = json!(true);
                    // Die Reserve der Aufnahme (50 % ab 6 Uhr) ließe morgens keinen Platz.
                    b["reserve_soc_percentage"] = Value::Null;
                }
            }
            p if p.contains("PVForecastImport?") => body = Some(series("pvforecast_ac_power", &sun)),
            p if p.contains("LoadImport?") => body = Some(series("loadforecast_power_w", &|_| 400.0)),
            p if p.contains("ElecPriceImport?") => body = Some(series("elecprice_marketprice_wh", &|_| 0.32e-3)),
            p if p.contains("FeedInTariffImport?") => body = Some(series("feed_in_tariff_wh", &|_| 0.0778e-3)),
            p if p.contains("measurement/value") => {
                path = "/v1/measurement/value?datetime=2026-06-20T23%3A59%3A30Z&key=battery1-soc-factor&value=0.35";
            }
            _ => {}
        }
        let reply = engine.handle(method, path, body, start);
        assert!(reply.status == 200, "{method} {path}: {} {:?}", reply.status, reply.body);
        match path {
            "/v1/energy-management/optimization/solution" => solution = reply.body.unwrap(),
            "/v1/energy-management/optimization/solution/OHMRAKEL42" => native = reply.body.unwrap(),
            "/v1/config" => config = reply.body.unwrap(),
            _ => {}
        }
    }
    (solution, native, config, start)
}

#[test]
fn kern_bis_regel_gestreckt_und_ohne_schalter_wie_bisher() {
    let (plain, _, _, _) = lauf(false, false);
    assert!(!plain.to_string().contains("_pv_stretch_"), "ohne Schalter keine neuen Felder");
    let (doc, _, config, start) = lauf(true, false);
    assert_eq!(config["devices"]["batteries"]["battery1"]["pv_charge_stretch"], json!(true), "Rücklesen des Abgleichs");
    let sum = |d: &Value, key: &str| d["solution"]["data"].as_object().unwrap().values().filter_map(|r| r[key].as_f64()).sum::<f64>();
    assert!(sum(&doc, "grid_feedin_energy_wh") > sum(&plain, "grid_feedin_energy_wh") + 3000.0, "weniger abgeregelt");
    // Alte Leser sehen weiter „PV-Laden an“.
    assert!(doc["solution"]["data"].as_object().unwrap().values().all(|r| r["genetic_dc_charge_factor"] == json!(1.0)));

    let cfg = json!({"feedInCap": {"mode": "watts", "watts": 6000}, "optimizer": {"enabled": true}});
    let mut state = json!({"optimizer": {"eosRealPriceEnd": dvhub_optimizer::jsdate::iso(start + 2 * 86_400_000), "eosEstimatesClearedAt": 1,
        "eosOhm": {"approved": {"solutionId": doc["id"], "batteryExport": false, "directMarketing": false}}}});
    let (mut held, mut logs) = (None, Vec::new());
    let mut io = dvhub_optimizer::eos_adapter::AdapterIo {
        state: &mut state,
        cfg: &cfg,
        plan_cfg: &cfg,
        now_ms: start as f64,
        locked: false,
        peak_target: None,
        held: &mut held,
        ev: &KeinAuto,
        logs: &mut logs,
    };
    let sol = dvhub_optimizer::eos_adapter::EosAdapter::new().get_optimization_solution(&mut io, Some(&doc), 800).unwrap();
    let slots = pull_grid_setpoints(Some(&sol), None, 300.0, &cfg, &mut state["optimizer"], start as f64).unwrap();
    let stretched: Vec<&Value> = slots.iter().filter(|s| s["pvStretch"].is_object()).collect();
    assert!(stretched.len() >= 8, "{} gestreckte Slots", stretched.len());
    assert!(stretched.iter().all(|s| s["lever"] == json!("dcExportMode") && s["pvStretch"]["minPvW"].is_number()));
}

#[test]
fn platz_schaffen_nur_mit_freigabe() {
    use dvhub_optimizer::eos_config_sync::export_for_pv_room;
    let on = json!({"optimizer": {"eosExportForPvRoom": true, "allowGridDischarge": true}});
    assert!(export_for_pv_room(&on, false));
    assert!(!export_for_pv_room(&on, true), "Netzstrom im Akku gesperrt");
    assert!(export_for_pv_room(&json!({"optimizer": {"allowGridDischarge": true}}), false), "ab Werk an");
    assert!(!export_for_pv_room(&json!({"optimizer": {}}), false), "ohne Erlaubnis Akku → Netz");
    for (key, value) in [("allowGridCharge", true), ("allowGridDischarge", false), ("eosExportForPvRoom", false)] {
        let mut c = on.clone();
        c["optimizer"][key] = json!(value);
        assert!(!export_for_pv_room(&c, false), "{key}");
    }
}

#[test]
fn platz_schaffen_bis_zur_regel_und_in_der_planpruefung() {
    use dvhub_optimizer::eos_ohmrakel::{SolutionCheck, ohm_plan_rejection, verify_ohm_solution};
    let (doc, native, _, start) = lauf(true, true);
    let exports: Vec<f64> = serde_json::from_value(native["controls"]["battery1_export"].clone()).unwrap();
    assert!(exports.iter().any(|x| *x > 0.0) && exports.iter().all(|x| (0.0..=1.0).contains(x)), "{exports:?}");
    // Die Planprüfung nimmt Einspeisung ohne Direktvermarktung nur mit der Freigabe an.
    let reasons = |free: bool| {
        let expectation = [
            json!({"path": "devices.batteries", "want": {"deviceIds": ["battery1"]}}),
            json!({"path": "devices.batteries.battery1.grid_export_for_pv_room", "want": free}),
        ];
        let check = SolutionCheck { expectation: &expectation, soc: None, started_at: 0.0, done_at: 0.0, slack_ms: 0.0 };
        let text = verify_ohm_solution(Some(&native), &check)["mismatches"].to_string();
        (text.contains("controls.battery_export"), text.contains("controls.pv_charge"))
    };
    assert_eq!(reasons(false), (true, true));
    assert_eq!(reasons(true), (false, false));

    let approved = json!({"solutionId": doc["id"], "batteryExport": true, "directMarketing": false,
        "importLimitW": 1e9, "startMs": start, "firstSlotFraction": 1});
    let cfg = json!({"feedInCap": {"mode": "watts", "watts": 6000}, "optimizer": {"enabled": true, "ruleHorizonHours": 48}});
    let target = dvhub_optimizer::eos_adapter::eos_target_key(&cfg);
    let mut state = json!({"optimizer": {"eosEstimatesClearedTarget": target, "eosRealPriceEnd": dvhub_optimizer::jsdate::iso(start + 2 * 86_400_000), "eosEstimatesClearedAt": 1,
        "eosOhm": {"approved": approved}}});
    // Sperrt der Netzstrom-Zähler danach, gilt der ganze Plan nicht mehr.
    assert_eq!(ohm_plan_rejection(Some(&doc), "solution", Some(&state), true).unwrap()["reason"], json!("battery_export_locked"));
    let (mut held, mut logs) = (None, Vec::new());
    let mut io = dvhub_optimizer::eos_adapter::AdapterIo {
        state: &mut state,
        cfg: &cfg,
        plan_cfg: &cfg,
        now_ms: start as f64,
        locked: false,
        peak_target: Some(Ok(None)),
        held: &mut held,
        ev: &KeinAuto,
        logs: &mut logs,
    };
    let sol = dvhub_optimizer::eos_adapter::EosAdapter::new().get_optimization_solution(&mut io, Some(&doc), 800).unwrap();
    assert!(sol["rows"].as_array().unwrap().iter().any(|r| r["pvRoomExport"] == json!(true)));
    let slots = pull_grid_setpoints(Some(&sol), None, 300.0, &cfg, &mut state["optimizer"], start as f64).unwrap();
    let room: Vec<&Value> = slots.iter().filter(|s| s["closedLoopExport"] == json!(true)).collect();
    assert!(!room.is_empty() && room.iter().all(|s| s["minSocPct"].is_number() && s["powerW"].as_f64().unwrap() >= -6000.0));
}

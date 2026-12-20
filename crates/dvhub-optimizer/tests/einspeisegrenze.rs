//! Einspeisegrenze der Planung (A-P09-39): Auflösung wie `dvhub-watch`, Weitergabe an EOS, gestrecktes Laden vom
//! Kern bis zur Plan-Regel.
#![allow(clippy::unwrap_used)]

use dvhub_control::feed_in_cap::{export_limit_w, feed_in_cap_limit_w};
use dvhub_optimizer::eos_adapter::{clamp_eos_export, pull_grid_setpoints};
use dvhub_optimizer::eos_config_sync::pv_charge_limit_supported;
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
fn pv_ladegrenze_nur_mit_grenze_fester_verguetung_und_victron() {
    let cfg = json!({"controlWrite": {"gridSetpointW": {"enabled": true}}});
    assert!(pv_charge_limit_supported(&cfg, Some(6000.0), 1));
    assert!(!pv_charge_limit_supported(&cfg, None, 1));
    assert!(!pv_charge_limit_supported(&cfg, Some(1.0), 1), "Nulleinspeisung");
    // Harte Grenze: nur mit genau einem Akku an EOS.
    assert!(!pv_charge_limit_supported(&cfg, Some(6000.0), 0));
    assert!(!pv_charge_limit_supported(&cfg, Some(6000.0), 2));
    for (path, value) in
        [("manufacturer", json!("sungrow")), ("optimizer", json!({"tariff": {"feedInMode": "Spot"}})), ("controlWrite", json!({}))]
    {
        let mut c = cfg.clone();
        c[path] = value;
        assert!(!pv_charge_limit_supported(&c, Some(6000.0), 1), "{path}");
    }
}

#[test]
fn plan_slot_wird_zur_stretch_regel() {
    let t0 = 1_781_000_000_000_i64 / 900_000 * 900_000;
    let row = |i: i64, set: f64, stretch: Value| json!({"ts_utc": dvhub_optimizer::jsdate::iso(t0 + i * 900_000), "dvhubSetpointW": set, "pvWh": 2000, "loadWh": 100, "socPct": 40, "pvStretch": stretch});
    let st = json!({"minChargeW": 1250, "minSocPct": 38.5, "minPvW": 4000});
    let sol = json!({"planner": "ohmrakel42", "slotMinutes": 15, "rows": [row(0, -6000.0, st.clone()), row(1, -6000.0, json!(null)), row(2, 0.0, json!(null))]});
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

/// Aufnahme r005, umgestellt auf feste Vergütung, 10 kWp mit 60 % und zwei klare Tage ab Mitternacht UTC. `limit` = der Akku kann eine
/// PV-Ladegrenze ausführen (`adapter_supports_pv_charge_limit`, #1692).
fn lauf(limit: bool) -> (Value, Value, Value, i64) {
    let peak_w = 8400.0;
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine/r005.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let start = dvhub_optimizer::jsdate::date_parse("2026-06-21T00:00:00Z").unwrap();
    let engine = dvhub_optimizer::ohm_engine::OhmEngine::new(start);
    // Wie der Dienst: die PV-Ladegrenze kommt auch in den Ausführungsspalten (`_pv_stretch_*`) an.
    engine.set_mark_reserve(limit);
    let series = |key: &str, f: &dyn Fn(f64) -> f64| {
        let data: serde_json::Map<String, Value> = (-12..4 * 72)
            .map(|i: i64| (dvhub_optimizer::jsdate::iso(start + i * 900_000), json!({key: f((i.rem_euclid(96)) as f64 / 4.0)})))
            .collect();
        json!({"data": data})
    };
    let sun = |h: f64| if h > 4.0 && h < 20.0 { peak_w * (std::f64::consts::PI * (h - 4.0) / 16.0).sin().powf(1.6) } else { 0.0 };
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
                if limit {
                    b["adapter_supports_pv_charge_limit"] = json!(true);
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

/// #1692: Der Planer begrenzt das PV-Laden selbst; ausgeführt wird es über die Regel `pvStretch` (Netz-Sollwert durchs Schreibtor).
#[test]
fn pv_ladegrenze_bis_zur_regel() {
    use dvhub_optimizer::eos_ohmrakel::{SolutionCheck, verify_ohm_solution};
    let (plain, _, _, _) = lauf(false);
    let (doc, native, config, start) = lauf(true);
    assert_eq!(config["devices"]["batteries"]["battery1"]["adapter_supports_pv_charge_limit"], json!(true), "Rücklesen des Abgleichs");
    let data = doc["solution"]["data"].as_object().unwrap();
    let sum = |d: &Value, key: &str| d["solution"]["data"].as_object().unwrap().values().filter_map(|r| r[key].as_f64()).sum::<f64>();
    assert!(sum(&doc, "grid_feedin_energy_wh") > sum(&plain, "grid_feedin_energy_wh") + 3000.0, "weniger abgeregelt");
    let limits: Vec<f64> = data.values().filter_map(|r| r["battery1_pv_charge_limit_w"].as_f64()).collect();
    assert!(!limits.is_empty() && limits.iter().all(|w| (0.0..=5000.0).contains(w)) && limits.iter().any(|w| *w < 5000.0), "{limits:?}");
    assert!(plain.to_string().find("pv_charge_limit_w").is_none(), "ohne Fähigkeit keine neuen Felder");
    // Die Planprüfung nimmt Anteile unter 0,5 an, wenn der Akku die Grenze ausführen kann, und lehnt sie sonst ab (PV-Laden nicht immer an).
    let reasons = |limitable: bool| {
        let expectation = [
            json!({"path": "devices.batteries", "want": {"deviceIds": ["battery1"]}}),
            json!({"path": "devices.batteries.battery1.adapter_supports_pv_charge_limit", "want": limitable}),
        ];
        let check = SolutionCheck { expectation: &expectation, soc: None, started_at: 0.0, done_at: 0.0, slack_ms: 0.0 };
        verify_ohm_solution(Some(&native), &check)["mismatches"].to_string().contains("controls.pv_charge")
    };
    assert!(!reasons(true));
    assert!(reasons(false));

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
    let limited: Vec<&Value> = slots.iter().filter(|s| s["pvStretch"].is_object()).collect();
    assert!(limited.len() >= 8, "{} Slots mit Grenze", limited.len());
    assert!(limited.iter().all(|s| s["lever"] == json!("dcExportMode")
        && s["pvStretch"]["minPvW"].is_number()
        && s["pvStretch"]["minChargeW"].as_f64().unwrap() < 5000.0));
}

/// Codex 0.4.2 gesamt, P2 (C): Eine Plan-Regel der PV-Ladegrenze (`pvStretch`) ist kein Rauschwert. Bei kleiner Einspeisegrenze (200 W
/// unter dem 300-W-Band) darf das Band sie nicht verwerfen; der Ausführer rechnet die Leistung aus Grenze und Live-Werten.
fn pv_stretch_rows(grid_w: &[f64], with_stretch: bool, start: i64) -> Value {
    let rows: Vec<Value> = grid_w
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let mut row = json!({"ts_utc": dvhub_optimizer::jsdate::iso(start + i as i64 * 900_000), "dvhubSetpointW": w, "socPct": 50});
            if with_stretch {
                row["pvStretch"] = json!({"minChargeW": 0, "minSocPct": 40, "minPvW": 500});
            }
            row
        })
        .collect();
    json!({"rows": rows, "slotMinutes": 15})
}

#[test]
fn pv_grenze_kommt_auch_unter_dem_band_an() {
    let start = 1_800_000_000_000_i64;
    let cfg = json!({"optimizer": {"ruleHorizonHours": 48}});
    for band in [0.0, 50.0, 300.0, 1000.0] {
        // Netto-Export 200 W: unter dem Band bei 300/1000 W.
        let sol = pv_stretch_rows(&[-200.0], true, start);
        let mut opt = json!({});
        let slots = pull_grid_setpoints(Some(&sol), None, band, &cfg, &mut opt, start as f64).unwrap_or_default();
        assert_eq!(slots.len(), 1, "Band {band}: {slots:?}");
        assert_eq!(slots[0]["lever"], json!("dcExportMode"));
        assert!(slots[0]["pvStretch"].is_object());
    }
}

/// Codex 0.4.2 gesamt Runde 6, P2: Bezug und Einspeisung rechnet der Kern getrennt; ein Slot mit Grenze kann einen positiven Netto-Sollwert
/// haben (+164 W). Die Regel bleibt, aber Netzladen und Halten behalten ihren Vorrang.
#[test]
fn pv_grenze_mit_positivem_netto_sollwert_und_vorrang_von_laden_und_halten() {
    let start = 1_800_000_000_000_i64;
    let run = |cfg: Value, extra: Value| {
        let mut sol = pv_stretch_rows(&[164.0], true, start);
        sol["rows"][0].as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let mut opt = json!({});
        pull_grid_setpoints(Some(&sol), None, 300.0, &cfg, &mut opt, start as f64).unwrap_or_default()
    };
    let cfg = json!({"optimizer": {"ruleHorizonHours": 48}});
    let plain = run(cfg.clone(), json!({}));
    assert_eq!(plain.len(), 1, "{plain:?}");
    assert_eq!(plain[0]["lever"], json!("dcExportMode"));
    // Netto über dem Band (+2000 W) ohne Lade-/Halte-Regel: ebenfalls die PV-Grenze.
    let mut sol = pv_stretch_rows(&[2000.0], true, start);
    sol["rows"][0]["pvWh"] = json!(1000);
    let slots = pull_grid_setpoints(Some(&sol), None, 300.0, &cfg, &mut json!({}), start as f64).unwrap_or_default();
    assert_eq!(slots.len(), 1, "{slots:?}");
    // Halten (mit Freigabe) hat Vorrang, ebenso Netzladen mit Lizenz.
    let hold_cfg = json!({"optimizer": {"ruleHorizonHours": 48, "eosGridHoldEnabled": true}});
    let mut sol = pv_stretch_rows(&[2000.0], true, start);
    sol["rows"][0]["batteryHold"] = json!(true);
    let held = pull_grid_setpoints(Some(&sol), None, 300.0, &hold_cfg, &mut json!({}), start as f64).unwrap_or_default();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0]["planAction"], json!("eos_grid_hold"), "{held:?}");
}

/// Fallklasse: Jede Zeile mit `pvStretch` und Netto-Export wird zur Regel, ganz gleich wie klein der Export und wie groß das Band ist;
/// ohne `pvStretch` bleibt das Band wie bisher.
#[test]
fn pv_grenze_wird_nie_vom_band_verworfen() {
    let start = 1_800_000_000_000_i64;
    let cfg = json!({"optimizer": {"ruleHorizonHours": 48}});
    let grid: Vec<f64> = [164.0, 299.0, 301.0, 2000.0, 0.0, -1.0, -50.0, -200.0, -299.0, -300.0, -301.0, -2000.0].to_vec();
    for band in [0.0, 100.0, 300.0, 5000.0] {
        let with = pv_stretch_rows(&grid, true, start);
        let mut opt = json!({});
        let slots = pull_grid_setpoints(Some(&with), None, band, &cfg, &mut opt, start as f64).unwrap_or_default();
        assert_eq!(slots.iter().filter(|s| s["pvStretch"].is_object()).count(), grid.len(), "Band {band}");
        let without = pv_stretch_rows(&grid, false, start);
        let mut opt = json!({});
        let plain = pull_grid_setpoints(Some(&without), None, band, &cfg, &mut opt, start as f64).unwrap_or_default();
        assert!(plain.iter().all(|s| s["pvStretch"].is_null()));
        // Ohne die Regel bleibt es beim Band: nichts, was nicht über dem Band liegt.
        assert!(plain.len() <= grid.iter().filter(|w| **w < -band).count(), "Band {band}: {plain:?}");
    }
}

/// Codex 0.4.2 gesamt Runde 5, P2: Ohne Fähigkeit und ohne Direktvermarktung gilt nur PV-Laden 1 als „immer an“; ein Wert wie 0,75 ist eine
/// Obergrenze (#1692), die der Akku nicht ausführt, auch wenn er der einzige begrenzte Wert über 0,5 ist.
#[test]
fn gebrochene_pv_grenze_ohne_faehigkeit_wird_abgelehnt() {
    use dvhub_optimizer::eos_ohmrakel::{SolutionCheck, verify_ohm_solution};
    let rejected = |series: Value, limitable: bool| {
        let native = json!({"controls": {"battery1_pv_charge": series, "battery1_export": [0.0, 0.0]}});
        let expectation = [
            json!({"path": "devices.batteries", "want": {"deviceIds": ["battery1"]}}),
            json!({"path": "devices.batteries.battery1.adapter_supports_pv_charge_limit", "want": limitable}),
        ];
        let check = SolutionCheck { expectation: &expectation, soc: None, started_at: 0.0, done_at: 0.0, slack_ms: 0.0 };
        verify_ohm_solution(Some(&native), &check)["mismatches"].to_string().contains("controls.pv_charge")
    };
    assert!(!rejected(json!([1.0, 1.0]), false));
    assert!(!rejected(json!([1.0, 1.0 - 1e-12]), false), "Toleranz des Planers");
    assert!(rejected(json!([1.0, 0.75]), false));
    assert!(rejected(json!([0.6, 1.0]), false));
    assert!(!rejected(json!([1.0, 0.75]), true), "mit Fähigkeit ein Anteil von 0 bis 1");
}

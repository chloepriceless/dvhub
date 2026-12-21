//! Ablehnungen der Eingabeschicht (wie GENETIC/EOS sie ablehnt), ohne Python.

use eos_genetic::request::{EosConfig, Job, ResolveError, ResolveOptions, effective_config, resolve};
use serde_json::{Map, Value, json};

/// 2026-11-10T12:07:31.250+01:00
const NOW_MS: i64 = 1_794_308_851_250;

fn frame(col: &str, start_s: i64, n: usize, step: i64, f: impl Fn(usize) -> f64) -> Value {
    let mut data = Map::new();
    for i in 0..n {
        let t = chrono::DateTime::from_timestamp(start_s + i as i64 * step, 0).unwrap_or_default();
        data.insert(t.format("%Y-%m-%dT%H:%M:%SZ").to_string(), json!({ col: f(i) }));
    }
    json!({"data": data, "dtypes": {col: "float64"}, "tz": "Europe/Berlin", "datetime_columns": []})
}

fn base() -> Value {
    // ab 2026-11-09T23:00Z (Mitternacht Berlin), 72 h in Viertelstunden
    let s = 1_794_265_200;
    json!({
        "config": [
            ["devices/max_batteries", 1], ["devices/max_inverters", 1],
            ["devices/batteries", {"battery1": {"device_id": "battery1", "capacity_wh": 10000, "charge_rates": [1.0], "min_soc_percentage": 5}}],
            ["devices/inverters", {"inverter1": {"device_id": "inverter1", "max_power_w": 10000, "battery_id": "battery1"}}],
            ["devices/max_electric_vehicles", 0], ["devices/electric_vehicles", {}],
            ["devices/max_home_appliances", 0], ["devices/home_appliances", {}],
            ["general/timezone_override", "Europe/Berlin"],
            ["optimization/genetic/interval_sec", 900], ["optimization/genetic/horizon_hours", 24],
            ["pvforecast/provider", "PVForecastImport"], ["load/provider", "LoadImport"],
            ["elecprice/provider", "ElecPriceImport"], ["feedintariff/provider", "FeedInTariffImport"]
        ],
        "predictions": {
            "PVForecastImport": frame("pvforecast_ac_power", s, 288, 900, |i| (i % 40) as f64 * 10.0),
            "LoadImport": frame("loadforecast_power_w", s, 288, 900, |i| 300.0 + i as f64),
            "ElecPriceImport": frame("elecprice_marketprice_wh", s, 288, 900, |i| (20.0 + (i % 9) as f64) / 100.0 / 1000.0),
            "FeedInTariffImport": frame("feed_in_tariff_wh", s, 288, 900, |_| 7.78 / 100.0 / 1000.0)
        },
        "measurements": [],
        "optimize": {"soc": {"battery1": 50}}
    })
}

fn put(job: &mut Value, path: &str, v: Value) {
    if let Some(cfg) = job["config"].as_array_mut() {
        cfg.retain(|p| p[0] != path);
        cfg.push(json!([path, v]));
    }
}

fn run(job: &Value) -> Result<(), ResolveError> {
    let j: Job = serde_json::from_value(job.clone()).unwrap_or_default();
    resolve(&j, &ResolveOptions::at(NOW_MS)).map(|_| ())
}

fn resolve_msg(job: &Value) -> String {
    match run(job) {
        Err(ResolveError::Resolve(m)) => m,
        other => panic!("expected resolve error, got {other:?}"),
    }
}

#[test]
fn grundauftrag_geht_durch() {
    let j: Job = serde_json::from_value(base()).unwrap_or_default();
    let (p, run) = resolve(&j, &ResolveOptions::at(NOW_MS)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(run.start_datetime.to_rfc3339(), "2026-11-10T12:00:00+01:00");
    assert_eq!(p.forecast_interval_seconds, Some(900));
    // Mitternacht bis Start + 48 h
    assert_eq!(p.ems.pv_forecast_wh.len(), (12 + 48) * 4);
    assert_eq!(p.pv_battery.as_ref().map(|b| b.initial_soc_percentage), Some(50));
    assert_eq!(run.threads, 1);
}

#[test]
fn mehr_als_ein_geraet() {
    let mut j = base();
    put(&mut j, "devices/max_batteries", json!(2));
    put(&mut j, "devices/batteries", json!({"battery1": {"capacity_wh": 1000}, "battery2": {"capacity_wh": 1000}}));
    assert_eq!(resolve_msg(&j), "GENETIC supports at most one device in devices.batteries.");

    let mut j = base();
    put(&mut j, "devices/max_inverters", json!(1));
    put(
        &mut j,
        "devices/inverters",
        json!({"inverter1": {"max_power_w": 1000, "battery_id": "battery1"}, "inverter2": {"max_power_w": 1000}}),
    );
    assert_eq!(resolve_msg(&j), "devices.inverters exceeds configured maximum 1.");
    put(&mut j, "devices/max_inverters", json!(null));
    assert_eq!(resolve_msg(&j), "GENETIC supports at most one device in devices.inverters.");

    let mut j = base();
    put(&mut j, "devices/max_electric_vehicles", json!(null));
    put(&mut j, "devices/electric_vehicles", json!({"ev1": {}, "ev2": {}}));
    assert_eq!(resolve_msg(&j), "GENETIC supports at most one device in devices.electric_vehicles.");
}

#[test]
fn maximum_ueberschritten() {
    let mut j = base();
    put(&mut j, "devices/home_appliances", json!({"dw": {"consumption_wh": 1000, "duration_h": 2}}));
    assert_eq!(resolve_msg(&j), "devices.home_appliances exceeds configured maximum 0.");
}

#[test]
fn doppelte_geraete_id() {
    let mut j = base();
    put(&mut j, "devices/max_home_appliances", json!(1));
    put(&mut j, "devices/home_appliances", json!({"battery1": {"consumption_wh": 1000, "duration_h": 2}}));
    assert_eq!(resolve_msg(&j), "Configured device IDs must be unique across device groups.");
}

#[test]
fn soc_fuer_unbekanntes_geraet() {
    let mut j = base();
    j["optimize"] = json!({"soc": {"battery1": 1, "zz": 2, "ev1": 3}});
    assert_eq!(resolve_msg(&j), "SoC supplied for unconfigured devices: ['ev1', 'zz'].");
}

#[test]
fn wechselrichter() {
    let mut j = base();
    put(&mut j, "devices/inverters", json!({"inverter1": {"max_power_w": 1000, "battery_id": "battery9"}}));
    assert_eq!(resolve_msg(&j), "Inverter battery_id must match the configured battery.");
    let mut j = base();
    put(&mut j, "devices/inverters", json!({}));
    assert_eq!(resolve_msg(&j), "Configure an inverter to model PV and grid energy flows.");
    let mut j = base();
    put(&mut j, "devices/inverters", json!({"inverter1": {"battery_id": "battery1"}}));
    assert_eq!(resolve_msg(&j), "Inverter max_power_w is required for optimization");
}

#[test]
fn rumpf_wird_geprueft() {
    let mut j = base();
    j["optimize"] = json!({"soc": {"battery1": 101}});
    assert!(matches!(run(&j), Err(ResolveError::Request(_))));
    j["optimize"] = json!({"soc": {"battery1": 5.5}});
    assert!(matches!(run(&j), Err(ResolveError::Request(_))));
    j["optimize"] = json!({"soc": {}, "unbekannt": true});
    let e = run(&j).err();
    assert!(matches!(e, Some(ResolveError::Request(_))));
    assert_eq!(e.map(|e| e.http_status()), Some(422));
    j["optimize"] = json!({"start_solution": [1.0]});
    assert!(resolve_msg(&j).ends_with("Value error, Requires at least two values."));
}

#[test]
fn abgelehnte_konfiguration() {
    for (path, value) in [
        ("optimization/genetic/interval_sec", json!(1800)),
        ("optimization/genetic/individuals", json!(9)),
        ("optimization/genetic/horizon_hours", json!(-1)),
        ("optimization/genetic/measurement_max_age_seconds", json!(0)),
        ("pvforecast/provider", json!("PVForecastNirgends")),
        ("devices/batteries", json!({"battery1": {"capacity_wh": 0}})),
        ("devices/batteries", json!({"battery1": {"capacity_wh": 100.5}})),
        ("devices/batteries", json!({"battery1": {"charging_efficiency": 1.2}})),
        ("devices/batteries", json!({"battery1": {"charge_rates": [1.5]}})),
        ("devices/batteries", json!({"battery1": {"grid_export_rates": [0.0]}})),
        ("devices/batteries", json!({"battery1": {"min_soc_percentage": 60, "max_soc_percentage": 50}})),
        ("devices/batteries", json!({"battery1": {"device_id": "other"}})),
        ("devices/inverters", json!({"inverter1": {"max_power_w": 1000, "dc_to_ac_efficiency_curve": [[0.1, 0.9]]}})),
        ("devices/inverters", json!({"inverter1": {"max_power_w": 1000, "max_grid_import_power_w": -1}})),
        ("devices/home_appliances", json!({"dw": {"duration_h": 25}})),
        ("devices/home_appliances", json!({"dw": {"load_profile_power_w": [1.0], "consumption_wh": 100}})),
        ("general/timezone_override", json!("Mars/Olympus")),
        ("prediction/hours", json!(-1)),
        ("ems/mode", json!("SOMETIMES")),
        ("nosuchsection/x", json!(1)),
    ] {
        let mut j = base();
        put(&mut j, path, value.clone());
        match run(&j) {
            Err(ResolveError::Config { path: p, .. }) => assert_eq!(p, path, "{value}"),
            other => panic!("{path} = {value}: expected config rejection, got {other:?}"),
        }
    }
}

#[test]
fn nachsichtig_bleibt_abgelehnter_put_wirkungslos() {
    let mut j = base();
    put(&mut j, "optimization/genetic/interval_sec", json!(1800));
    let job: Job = serde_json::from_value(j).unwrap_or_default();
    let opts = ResolveOptions { strict: false, ..ResolveOptions::at(NOW_MS) };
    let (p, run) = resolve(&job, &opts).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(run.genetic.interval_sec, 3600);
    assert_eq!(p.forecast_interval_seconds, Some(3600));
    assert_eq!(effective_config(&job)["optimization"]["genetic"]["interval_sec"], json!(3600));
}

#[test]
fn messwerte_und_importe() {
    let mut j = base();
    j["measurements"] = json!([{"key": "ev1-soc-factor", "datetime": "2026-11-10T11:00:00Z", "value": 0.5}]);
    assert!(matches!(run(&j), Err(ResolveError::Measurement { status: 404, .. })));
    let mut j = base();
    j["measurements"] = json!([{"key": "battery1-soc-factor", "datetime": "kein Datum", "value": 0.5}]);
    assert!(matches!(run(&j), Err(ResolveError::Measurement { status: 400, .. })));
    let mut j = base();
    j["predictions"]["NoSuchImport"] = json!({"data": {}});
    assert!(matches!(run(&j), Err(ResolveError::Prediction { status: 404, .. })));
    let mut j = base();
    j["predictions"]["ElecPriceEnergyCharts"] = json!({"data": {}});
    assert!(matches!(run(&j), Err(ResolveError::Prediction { status: 400, .. })));
}

#[test]
fn soc_fehlt_oder_frisch_gemessen() {
    let mut j = base();
    j["optimize"] = json!({});
    let job: Job = serde_json::from_value(j.clone()).unwrap_or_default();
    let (p, _) = resolve(&job, &ResolveOptions::at(NOW_MS)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(p.pv_battery.map(|b| b.initial_soc_percentage), Some(0));
    j["measurements"] = json!([{"key": "battery1-soc-factor", "datetime": "2026-11-10T11:05:00Z", "value": 0.29}]);
    let job: Job = serde_json::from_value(j).unwrap_or_default();
    let (p, _) = resolve(&job, &ResolveOptions::at(NOW_MS)).unwrap_or_else(|e| panic!("{e}"));
    // int(0.29 * 100) = 28 wie Python
    assert_eq!(p.pv_battery.map(|b| b.initial_soc_percentage), Some(28));
}

#[test]
fn prognose_fehlt_im_steuerzeitraum() {
    let mut j = base();
    put(&mut j, "optimization/genetic/horizon_hours", json!(61));
    put(&mut j, "prediction/hours", json!(72));
    let m = resolve_msg(&j);
    // rc3-Wortlaut (die Angabe des ersten ungültigen Intervalls ist main).
    assert_eq!(m, "Missing or invalid PV within the control horizon.");
    let mut j = base();
    put(&mut j, "prediction/hours", json!(0));
    assert_eq!(resolve_msg(&j), "Configure a positive prediction horizon.");
    let mut j = base();
    put(&mut j, "prediction/hours", json!(12));
    assert_eq!(resolve_msg(&j), "Forecast does not cover the positive GENETIC control horizon.");
}

#[test]
fn netz_provider_nicht_unterstuetzt() {
    let mut j = base();
    put(&mut j, "elecprice/provider", json!("ElecPriceEnergyCharts"));
    assert!(matches!(run(&j), Err(ResolveError::Unsupported(_))));
}

#[test]
fn effektive_konfiguration_fuer_dvhub() {
    let job: Job = serde_json::from_value(base()).unwrap_or_default();
    let c = effective_config(&job);
    // eos-capabilities.js: 0.4 mit Gerätekarten, Kurve, Netzbezugsgrenze, Ladestart, Zeitzone.
    assert_eq!(c["optimization"]["genetic"]["interval_sec"], json!(900));
    assert!(c["optimization"].get("interval").is_none());
    assert!(c["devices"]["batteries"].is_object());
    assert!(
        c["devices"]["inverters"]["inverter1"]
            .as_object()
            .is_some_and(|i| i.contains_key("dc_to_ac_efficiency_curve") && i.contains_key("max_grid_import_power_w"))
    );
    assert!(c["devices"]["batteries"]["battery1"].as_object().is_some_and(|b| b.contains_key("charge_start_datetime")));
    assert!(c["feedintariff"].as_object().is_some_and(|f| f.contains_key("direct_marketing_enabled")));
    assert!(c["general"].as_object().is_some_and(|g| g.contains_key("timezone_override")));
    assert!(c["optimization"].as_object().is_some_and(|o| o.contains_key("self_consumption_interpolator")));
    assert_eq!(c["devices"]["measurement_keys"][0], json!("battery1-soc-factor"));
    let fresh = EosConfig::new(chrono_tz::Europe::Berlin).effective_json();
    assert_eq!(fresh["devices"]["batteries"], Value::Null);
    assert_eq!(fresh["devices"]["home_appliances"], json!({}));
}

fn config_err(job: &Value) -> (String, String) {
    match run(job) {
        Err(ResolveError::Config { path, message }) => (path, message),
        other => panic!("expected config rejection, got {other:?}"),
    }
}

fn ev_job(steps: Value) -> Value {
    let mut j = base();
    put(&mut j, "devices/max_electric_vehicles", json!(1));
    put(
        &mut j,
        "devices/electric_vehicles",
        json!({"ev11": {"device_id": "ev11", "capacity_wh": 50000, "min_soc_percentage": 80, "soc_value_steps": steps}}),
    );
    j["optimize"] = json!({"soc": {"battery1": 50, "ev11": 30}});
    j
}

/// E (#1532) aus der Gerätekonfiguration wie `to_genetic_ev_bat_param` (Erwartungen an der Referenz
/// db8aa0a7 geprüft): gültige Stufen (auch als Text) kommen in die Parameter, `[]` wird `None`,
/// eine unendliche Gutschrift fällt in der Vorbereitung weg (kein Fehler), ungültige Stufen lehnt
/// schon der PUT ab. Am Hausakku angenommen und ignoriert.
#[test]
fn e_auto_wertstufen_aus_der_geraetekonfiguration() {
    let params = |j: &Value| {
        let job: Job = serde_json::from_value(j.clone()).unwrap_or_default();
        resolve(&job, &ResolveOptions::at(NOW_MS)).unwrap_or_else(|e| panic!("{e}")).0
    };
    let p = params(&ev_job(json!([[85, "0.25"], ["95", 0.12]])));
    assert_eq!(p.ev.as_ref().and_then(|e| e.soc_value_steps.clone()), Some(vec![(85.0, 0.25), (95.0, 0.12)]));
    assert_eq!(params(&ev_job(json!([]))).ev.and_then(|e| e.soc_value_steps), None);
    assert_eq!(params(&ev_job(Value::Null)).ev.and_then(|e| e.soc_value_steps), None);
    let j = ev_job(json!([[90, 1e307]]));
    assert_eq!(params(&j).ev.and_then(|e| e.soc_value_steps), None, "unendliche Gutschrift fällt weg");
    let job: Job = serde_json::from_value(j).unwrap_or_default();
    assert_eq!(effective_config(&job)["devices"]["electric_vehicles"]["ev11"]["soc_value_steps"], json!([[90.0, 1e307]]));
    for (bad, msg) in [
        (json!([[85, 0.1], [95, 0.2]]), "SoC value step amounts must not rise with the state of charge; got 0.2 after 0.1."),
        (
            json!([[95, 0.2], [85, 0.1]]),
            "SoC value step states of charge must be strictly increasing (sorted, no duplicates); got 85.0 after 95.0.",
        ),
        (json!([[120, 0.1]]), "SoC value step state of charge 120.0 is outside of ]0, 100]."),
        (json!([[90, -0.1]]), "SoC value step amount -0.1 is negative or not finite."),
        (json!([[90]]), "Field required"),
        (json!("x"), "Input should be a valid list"),
    ] {
        let (path, m) = config_err(&ev_job(bad.clone()));
        assert_eq!(path, "devices/electric_vehicles", "{bad}");
        assert!(m.contains(msg), "{bad}: {m}");
    }
    let mut j = base();
    put(&mut j, "devices/batteries", json!({"battery1": {"capacity_wh": 10000, "charge_rates": [1.0], "soc_value_steps": [[90, 0.2]]}}));
    let job: Job = serde_json::from_value(j.clone()).unwrap_or_default();
    assert_eq!(effective_config(&job)["devices"]["batteries"]["battery1"]["soc_value_steps"], json!([[90.0, 0.2]]));
    assert!(params(&j).pv_battery.is_some());
}

/// rc3 kennt die periodische Vollladung nicht (#1486 ist main): `full_charge_*` und
/// `cell_chemistry` nimmt der PUT an (pydantic `extra="ignore"`, auch ungültige Werte) und verwirft
/// sie; sie erscheinen nicht in `GET /v1/config` und heben `max_soc` nicht an.
#[test]
fn vollladungs_felder_werden_verworfen() {
    let mut j = base();
    put(
        &mut j,
        "devices/batteries",
        json!({"battery1": {"capacity_wh": 10000, "charge_rates": [1.0], "max_soc_percentage": 90, "full_charge_soc_percentage": 500,
            "full_charge_interval_days": -3, "cell_chemistry": "XYZ", "full_charge_allow_grid": "kaputt"}}),
    );
    let job: Job = serde_json::from_value(j).unwrap_or_default();
    let (p, _) = resolve(&job, &ResolveOptions::at(NOW_MS)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(p.pv_battery.map(|b| b.max_soc_percentage), Some(90));
    let b = effective_config(&job)["devices"]["batteries"]["battery1"].clone();
    for k in [
        "full_charge_soc_percentage",
        "full_charge_interval_days",
        "full_charge_detect_percentage",
        "full_charge_allow_grid",
        "cell_chemistry",
    ] {
        assert!(b.get(k).is_none(), "{k} darf nicht in GET /v1/config stehen");
    }
    assert!(b.get("soc_value_steps").is_some_and(Value::is_null));
}

/// Netzbezugsgrenze im Auftrag wie `InverterCommonSettings` (rc3 + #1531): ein Wahrheitswert wird
/// abgelehnt, −0 (auch als Text) wird +0.
#[test]
fn netzbezugsgrenze_minus_null_und_wahrheitswert() {
    for limit in [json!(-0.0), json!("-0")] {
        let mut j = base();
        put(
            &mut j,
            "devices/inverters",
            json!({"inverter1": {"max_power_w": 10000, "battery_id": "battery1", "max_grid_import_power_w": limit}}),
        );
        let job: Job = serde_json::from_value(j).unwrap_or_default();
        let (p, _) = resolve(&job, &ResolveOptions::at(NOW_MS)).unwrap_or_else(|e| panic!("{e}"));
        let w = p.inverter.and_then(|i| i.max_grid_import_power_w).unwrap_or(f64::NAN);
        assert_eq!(w.to_bits(), 0.0f64.to_bits(), "{limit}");
        assert_eq!(
            effective_config(&job)["devices"]["inverters"]["inverter1"]["max_grid_import_power_w"].as_f64().map(f64::to_bits),
            Some(0)
        );
    }
    for limit in [json!(true), json!(false)] {
        let mut j = base();
        put(
            &mut j,
            "devices/inverters",
            json!({"inverter1": {"max_power_w": 10000, "battery_id": "battery1", "max_grid_import_power_w": limit}}),
        );
        let (path, m) = config_err(&j);
        assert_eq!(path, "devices/inverters");
        assert!(
            m.contains(&format!("Expected a power in watts, got the boolean {}.", if limit == json!(true) { "True" } else { "False" })),
            "{m}"
        );
    }
}

/// Strafen-Prüfung beim Setzen (`_reject_bool_penalty`, `_validate_penalties`, an db8aa0a7 geprüft):
/// `grid_import_limit_excess` muss eine endliche Zahl ≥ 0 sein (Text wird mit `float()` gelesen und
/// bleibt Text); ein Wahrheitswert wird abgelehnt, bei anderen Schlüsseln wird er 1.0/0.0.
#[test]
fn strafen_werden_beim_setzen_geprueft() {
    let pen = "optimization/genetic/penalties";
    for (bad, msg) in [
        (json!({"grid_import_limit_excess": true}), "penalties.grid_import_limit_excess must be a number, got True."),
        (json!({"grid_import_limit_excess": "abc"}), "penalties.grid_import_limit_excess must be a number, got 'abc'."),
        (json!({"grid_import_limit_excess": -1}), "penalties.grid_import_limit_excess must be finite and >= 0, got -1."),
        (json!({"grid_import_limit_excess": -0.5}), "penalties.grid_import_limit_excess must be finite and >= 0, got -0.5."),
        (json!({"grid_import_limit_excess": "inf"}), "penalties.grid_import_limit_excess must be finite and >= 0, got 'inf'."),
        (json!({"grid_import_limit_excess": "-1"}), "penalties.grid_import_limit_excess must be finite and >= 0, got '-1'."),
        (json!({"grid_import_limit_excess": null}), "Input should be a valid number"),
    ] {
        let mut j = base();
        put(&mut j, pen, bad.clone());
        let (path, m) = config_err(&j);
        assert_eq!(path, pen, "{bad}");
        assert!(m.contains(msg), "{bad}: {m}");
    }
    let mut j = base();
    put(&mut j, pen, json!({"grid_import_limit_excess": " 2 ", "ev_soc_miss": true}));
    let job: Job = serde_json::from_value(j).unwrap_or_default();
    let (_, run) = resolve(&job, &ResolveOptions::at(NOW_MS)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(run.genetic.penalties.get("grid_import_limit_excess"), Some(&json!(" 2 ")));
    assert_eq!(run.genetic.penalties.get("ev_soc_miss"), Some(&json!(1.0)));
}

/// Der ganze Abschnitt `devices` in einem PUT ist gültig (Review 9f70eb5 [P2], Referenzfall
/// `put_whole_devices_section`); ein Pfad unter einem Zahlenfeld nicht.
#[test]
fn ganzer_geraeteabschnitt_in_einem_put() {
    let mut j = base();
    put(
        &mut j,
        "devices",
        json!({"max_batteries": 1, "max_inverters": 1, "batteries": {"battery1": {"capacity_wh": 10000, "max_soc_percentage": 85}},
            "inverters": {"inverter1": {"max_power_w": 10000, "battery_id": "battery1"}}}),
    );
    let job: Job = serde_json::from_value(j.clone()).unwrap_or_default();
    let (p, _) = resolve(&job, &ResolveOptions::at(NOW_MS)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(p.pv_battery.map(|b| b.max_soc_percentage), Some(85));
    put(&mut j, "devices/max_batteries/x", json!(1));
    let (path, m) = config_err(&j);
    assert_eq!((path.as_str(), m.as_str()), ("devices/max_batteries/x", "Key 'x' not found in model."));
}

/// rc3 ohne #1447: der jüngste Messwert-Datensatz im Fenster entscheidet über den SoC, auch wenn er
/// keinen SoC trägt (dann 0 %, wie `value is None` → „Invalid or stale SoC factor“).
#[test]
fn soc_messwert_juengster_datensatz_wie_rc3() {
    let mut j = base();
    j["optimize"] = json!({});
    j["measurements"] = json!([
        {"key": "battery1-soc-factor", "datetime": "2026-11-10T11:04:00Z", "value": 0.29},
        {"key": "battery1-power-l1-w", "datetime": "2026-11-10T11:06:00Z", "value": 1200.0}
    ]);
    let job: Job = serde_json::from_value(j).unwrap_or_default();
    let (p, _) = resolve(&job, &ResolveOptions::at(NOW_MS)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(p.pv_battery.map(|b| b.initial_soc_percentage), Some(0));
}

/// DVhub schickt JS-Zahlen mit bis zu 17 signifikanten Stellen (z. B. ct/100/1000). Die Parität
/// verlangt, dass serde_json sie korrekt gerundet einliest (wie Python/jiter).
#[test]
fn serde_json_liest_17_stellen_exakt() {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut bad = 0;
    for _ in 0..200_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let f = f64::from_bits((x >> 12) | 0x3F00_0000_0000_0000) * if x & 1 == 0 { 1.0 } else { 1e-3 };
        for text in [format!("{f:?}"), format!("{f:.16e}"), format!("{:.17}", f)] {
            let parsed: f64 = serde_json::from_str(&text).unwrap_or(f64::NAN);
            let exact: f64 = text.parse().unwrap_or(f64::NAN);
            if parsed.to_bits() != exact.to_bits() {
                bad += 1;
            }
        }
    }
    assert_eq!(bad, 0, "serde_json rundet {bad} Zahlen anders als korrekt gerundet");
}

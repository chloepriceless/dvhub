//! Randfälle der Lösungs-Ausgabeschicht (ohne Python-Fixture; Erwartungen aus dem Python-Code
//! von `geneticsolution.py`/`emplan.py` abgeleitet, siehe Kommentare).

use chrono::{DateTime, TimeZone, Utc};
use chrono_tz::Tz;
use eos_genetic::solution::{
    GeneticSolution, InstructionIds, SolutionContext, energy_management_plan, optimization_solution, optimize_response,
};
use serde_json::{Value, json};

const N: usize = 4;

fn berlin() -> Tz {
    "Europe/Berlin".parse().unwrap_or(Tz::UTC)
}

fn ctx() -> SolutionContext {
    let gen_at: DateTime<Utc> = Utc.with_ymd_and_hms(2026, 11, 10, 9, 7, 31).single().unwrap_or_default();
    SolutionContext::new(berlin(), berlin(), gen_at, 42)
}

/// Minimale Lösung: 4 Slots à 15 min ab 10:00 (Berlin), ohne Geräte.
fn base() -> Value {
    let z = vec![0.0; N];
    json!({
        "parameters": {
            "ems": {"pv_forecast_wh": [100.0, 200.0, 300.0, 400.0],
                    "electricity_price_per_wh": [0.0003, 0.0003, 0.0002, 0.0001],
                    "feed_in_tariff_per_wh": 0.00008, "price_per_wh_battery": 0.0,
                    "total_load": [50.0, 60.0, 70.0, 80.0]},
            "pv_battery": null, "inverter": null, "ev": null, "dishwasher": null,
            "temperature_forecast": null, "start_solution": null, "forecast_interval_seconds": 900,
            "home_appliances": null, "start_solution_datetime": null
        },
        "ac_charge": z, "dc_charge": z, "discharge_allowed": [0, 0, 0, 0],
        "ev_charge_hours_float": null,
        "result": {
            "load_wh_per_hour": [50.0, 60.0, 70.0, 80.0], "ev_soc_per_hour": z, "revenue_per_hour": z,
            "total_losses": 0.0, "total_balance": -0.1, "total_revenue": 0.0, "total_costs": 0.1,
            "home_appliance_wh_per_hour": z, "costs_per_hour": [0.025, 0.025, 0.025, 0.025],
            "grid_consumption_wh_per_hour": z, "grid_feed_in_wh_per_hour": z, "losses_per_hour": z,
            "battery_soc_per_hour": z, "electricity_price": z
        },
        "ev_obj": null, "start_hour": 10, "controls_start_at_now": true, "interval_seconds": 900,
        "start_solution_datetime": "2026-11-10T10:00:00+01:00"
    })
}

fn sol(v: Value) -> GeneticSolution {
    serde_json::from_value(v).unwrap_or_else(|e| panic!("GeneticSolution: {e}"))
}

fn battery(v: &mut Value) {
    v["parameters"]["pv_battery"] = json!({
        "device_id": "bat", "capacity_wh": 10000, "charging_efficiency": 0.9, "discharging_efficiency": 0.9,
        "max_charge_power_w": 4000.0, "initial_soc_percentage": 50, "min_soc_percentage": 10,
        "max_soc_percentage": 100});
    v["parameters"]["inverter"] = json!({"device_id": "inv", "max_power_wh": 5000.0, "battery_id": "bat",
        "ac_to_dc_efficiency": 0.95, "max_ac_charge_power_w": 3000.0});
    v["result"]["battery_soc_per_hour"] = json!([50.0, 99.0, 100.0, 10.0]);
}

fn row(sol_json: &Value, i: usize) -> &Value {
    let data = &sol_json["solution"]["data"];
    let key = data.as_object().and_then(|m| m.keys().nth(i)).cloned().unwrap_or_default();
    &data[key.as_str()]
}

#[test]
fn ohne_geraete_leerer_plan_und_grundspalten() {
    let s = sol(base());
    let c = ctx();
    let plan = energy_management_plan(&s, &c).expect("plan");
    assert_eq!(plan["instructions"], json!([]));
    // Ohne Anweisungen setzt Python valid_from = start_datetime.
    assert_eq!(plan["valid_from"], json!("2026-11-10T10:00:00+01:00"));
    assert_eq!(plan["valid_until"], Value::Null);
    assert_eq!(plan["id"], json!("plan-genetic@2026-11-10T10:07:31+01:00"));
    let o = optimization_solution(&s, &c).expect("solution");
    let cols: Vec<&String> = o["solution"]["dtypes"].as_object().expect("dtypes").keys().collect();
    assert_eq!(
        cols,
        [
            "date_time",
            "load_energy_wh",
            "grid_feedin_energy_wh",
            "grid_consumption_energy_wh",
            "costs_amt",
            "revenue_amt",
            "losses_energy_wh"
        ]
    );
    // Skalare Einspeisevergütung wird auf alle Slots verteilt (×1000 → je kWh).
    assert_eq!(row(&o, 0).get("date_time"), Some(&json!("2026-11-10T10:00:00+01:00")));
    let pred = &o["prediction"]["data"]["2026-11-10T10:45:00+01:00"];
    assert_eq!(pred["feed_in_tariff_amt_kwh"].as_f64().map(f64::to_bits), Some((0.00008f64 * 1000.0).to_bits()));
    assert_eq!(o["valid_until"], json!("2026-11-10T11:00:00+01:00"));
    assert_eq!(o["fitness_score"], json!([0.1]));
}

#[test]
fn temperatur_nur_none_ist_object_sonst_float64() {
    let mut v = base();
    v["parameters"]["temperature_forecast"] = json!([null, null, null, null]);
    let o = optimization_solution(&sol(v.clone()), &ctx()).expect("solution");
    assert_eq!(o["prediction"]["dtypes"]["weather_air_temp_celcius"], json!("object"));
    v["parameters"]["temperature_forecast"] = json!([null, 3.5, null, 4.0]);
    let o = optimization_solution(&sol(v), &ctx()).expect("solution");
    assert_eq!(o["prediction"]["dtypes"]["weather_air_temp_celcius"], json!("float64"));
    assert_eq!(o["prediction"]["data"]["2026-11-10T10:00:00+01:00"]["weather_air_temp_celcius"], Value::Null);
}

#[test]
fn nan_wird_null() {
    let mut v = base();
    v["result"]["load_wh_per_hour"] = json!([null, 60.0, 70.0, 80.0]);
    v["result"]["home_appliance_wh_per_hour"] = json!([0.0, null, 0.0, 0.0]);
    let s = sol(v);
    assert!(s.result.load_wh_per_hour[0].is_nan());
    let r = optimize_response(&s, &ctx());
    assert_eq!(r["result"]["load_wh_per_hour"][0], Value::Null);
    assert_eq!(r["result"]["Last_Wh_pro_Stunde"][0], Value::Null);
    assert_eq!(r["result"]["home_appliance_wh_per_hour"][1], Value::Null);
    let o = optimization_solution(&s, &ctx()).expect("solution");
    assert_eq!(row(&o, 0)["load_energy_wh"], Value::Null);
    assert_eq!(o["solution"]["dtypes"]["load_energy_wh"], json!("float64"));
}

#[test]
fn akku_klemmung_und_betriebsarten() {
    let mut v = base();
    battery(&mut v);
    // Slot 0: AC 0.5 bei 50 % → passt (0.5·3000·0.25·0.95·0.9 = 320.625 Wh < 5000 Wh Kopfraum).
    // Slot 1: AC 1.0 bei 99 % → Kopfraum 100 Wh < 641.25 Wh → skaliert.
    // Slot 2: DC erlaubt bei 100 % → DC 0 → IDLE.
    // Slot 3: Entladen bei Min-SoC → gesperrt → IDLE (gleich wie Slot 2 → keine neue Anweisung).
    v["ac_charge"] = json!([0.5, 1.0, 0.0, 0.0]);
    v["dc_charge"] = json!([0.0, 0.0, 1.0, 0.0]);
    v["discharge_allowed"] = json!([0, 0, 0, 1]);
    let s = sol(v);
    let plan = energy_management_plan(&s, &ctx()).expect("plan");
    let ins = plan["instructions"].as_array().expect("instructions");
    assert_eq!(ins.len(), 3);
    assert_eq!(ins[0]["operation_mode_id"], json!("GRID_SUPPORT_IMPORT"));
    assert_eq!(ins[0]["operation_mode_factor"], json!(0.5));
    let headroom = (100.0f64 - 99.0) / 100.0 * 10000.0;
    let expected = 1.0 * (headroom / (1.0f64 * 3000.0 * 0.25 * 0.95 * 0.9));
    assert_eq!(ins[1]["operation_mode_factor"].as_f64().map(f64::to_bits), Some(expected.to_bits()));
    assert_eq!(ins[2]["operation_mode_id"], json!("IDLE"));
    assert_eq!(ins[2]["execution_time"], json!("2026-11-10T10:30:00+01:00"));
    assert!(ins[0]["id"].as_str().is_some_and(|id| id.starts_with("bat@") && id.len() == 4 + 36));
    let o = optimization_solution(&s, &ctx()).expect("solution");
    // Rohwerte der Gene bleiben unverändert in genetic_*.
    assert_eq!(row(&o, 1)["genetic_ac_charge_factor"], json!(1.0));
    assert_eq!(row(&o, 1)["bat_soc_factor"], json!(0.99));
    assert_eq!(row(&o, 3)["bat_idle_op_mode"], json!(1.0));
    assert_eq!(row(&o, 3)["genetic_discharge_allowed_factor"], json!(1.0));
}

#[test]
fn unzulaessige_kombination_ist_fehler() {
    let mut v = base();
    battery(&mut v);
    v["ac_charge"] = json!([0.5, 0.0, 0.0, 0.0]);
    v["discharge_allowed"] = json!([1, 0, 0, 0]);
    let s = sol(v);
    let e = energy_management_plan(&s, &ctx()).expect_err("ac + discharge");
    assert!(e.0.contains("Illegal state: ac_charge: 0.5 and discharge_allowed: True"), "{e}");
    assert!(optimization_solution(&s, &ctx()).is_err());
}

#[test]
fn zu_kurze_reihe_ist_fehler() {
    let mut v = base();
    v["result"]["losses_per_hour"] = json!([0.0, 0.0]);
    assert!(optimization_solution(&sol(v), &ctx()).is_err());
}

#[test]
fn ohne_startzeit_aus_ems() {
    let mut v = base();
    v["start_solution_datetime"] = Value::Null;
    let s = sol(v);
    assert!(optimization_solution(&s, &ctx()).is_err());
    let mut c = ctx();
    c.ems_start_datetime = DateTime::parse_from_rfc3339("2026-11-10T09:00:00Z").ok();
    let o = optimization_solution(&s, &c).expect("solution");
    assert_eq!(o["valid_from"], json!("2026-11-10T10:00:00+01:00"));
}

#[test]
fn e_auto_faktor_ueber_eins_ist_fehler_und_rueckfall_id() {
    let mut v = base();
    v["ev_obj"] = json!({"device_id": "x", "hours": 4, "charge_array": [0.0, 0.0, 0.0, 0.0],
        "discharge_array": [0, 0, 0, 0], "discharging_efficiency": 1.0, "capacity_wh": 50000,
        "charging_efficiency": 0.9, "max_charge_power_w": 11000, "soc_wh": 10000.0, "initial_soc_percentage": 20});
    v["ev_charge_hours_float"] = json!([0.0, 1.5, 0.0, 0.0]);
    assert!(energy_management_plan(&sol(v.clone()), &ctx()).is_err());
    v["ev_charge_hours_float"] = json!([0.0, 0.5, 0.5, 0.0]);
    let mut c = ctx();
    c.instruction_ids = InstructionIds::List(vec!["a".into(), "b".into(), "c".into()]);
    let plan = energy_management_plan(&sol(v), &c).expect("plan");
    // parameters.ev fehlt und keine Konfiguration → "ev1" (Python `_ev_device_id`).
    let ids: Vec<&str> = plan["instructions"].as_array().expect("ins").iter().filter_map(|i| i["id"].as_str()).collect();
    assert_eq!(ids, ["ev1@a", "ev1@b", "ev1@c"]);
}

#[test]
fn geraete_wechsel_und_belegung_kuerzer() {
    let mut v = base();
    v["result"]["home_appliance_energy_wh"] = json!({"dw": [0.0, 300.0, 0.0, 0.0], "wm": [0.0, 0.0, 0.0, 0.0]});
    // Belegung von dw nur für 2 Slots; danach entscheidet energy > 0.
    v["result"]["home_appliance_running"] = json!({"dw": [false, true], "wm": [false, false, true, false]});
    let s = sol(v);
    let plan = energy_management_plan(&s, &ctx()).expect("plan");
    let got: Vec<(String, String, String)> = plan["instructions"]
        .as_array()
        .expect("ins")
        .iter()
        .map(|i| {
            (
                i["resource_id"].as_str().unwrap_or("").to_string(),
                i["execution_time"].as_str().unwrap_or("").to_string(),
                i["operation_mode_id"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let t = |m: &str| format!("2026-11-10T10:{m}:00+01:00");
    // Stabil nach Zeit sortiert: bei gleicher Zeit erst dw, dann wm (Erzeugungsreihenfolge).
    assert_eq!(
        got,
        vec![
            ("dw".into(), t("00"), "OFF".into()),
            ("wm".into(), t("00"), "OFF".into()),
            ("dw".into(), t("15"), "RUN".into()),
            ("dw".into(), t("30"), "OFF".into()),
            ("wm".into(), t("30"), "RUN".into()),
            ("wm".into(), t("45"), "OFF".into()),
        ]
    );
    assert!(plan["instructions"][0]["type"] == json!("DDBCInstruction"));
    let o = optimization_solution(&s, &ctx()).expect("solution");
    assert_eq!(row(&o, 1)["dw_run_op_mode"], json!(1.0));
    assert_eq!(row(&o, 2)["wm_run_op_factor"], json!(1.0));
    assert_eq!(row(&o, 2)["dw_off_op_mode"], json!(1.0));
}

#[test]
fn altpfad_prognose_aus_kontext() {
    let mut v = base();
    v["controls_start_at_now"] = json!(false);
    // Steuerreihen ab Mitternacht: 10:00 = Slot 40.
    let pad = |tail: Value| {
        let mut a = vec![json!(0.0); 40];
        a.extend(tail.as_array().cloned().unwrap_or_default());
        Value::Array(a)
    };
    v["ac_charge"] = pad(json!([0.0, 0.0, 0.0, 0.0]));
    v["dc_charge"] = pad(json!([0.0, 0.0, 0.0, 0.0]));
    v["discharge_allowed"] = json!(vec![0; 44]);
    let s = sol(v);
    let mut c = ctx();
    c.legacy_prediction = vec![
        ("pvforecast_ac_power".into(), vec![400.0, 800.0, 1200.0, 1600.0]),
        ("loadforecast_power_w".into(), vec![1.0, f64::NAN, 1.0, 1.0]),
    ];
    let o = optimization_solution(&s, &c).expect("solution");
    let cols: Vec<&String> = o["prediction"]["dtypes"].as_object().expect("dtypes").keys().collect();
    assert_eq!(cols, ["date_time", "pvforecast_ac_energy_wh"]);
    assert_eq!(o["prediction"]["data"]["2026-11-10T10:15:00+01:00"]["pvforecast_ac_energy_wh"], json!(200.0));
    assert_eq!(o["solution"]["data"].as_object().map(|m| m.len()), Some(4));
}

#[test]
fn optimize_response_alte_namen_und_reihenfolge() {
    let mut v = base();
    battery(&mut v);
    let r = optimize_response(&sol(v), &ctx());
    let keys: Vec<&String> = r.as_object().expect("obj").keys().collect();
    assert_eq!(keys.first().map(|k| k.as_str()), Some("parameters"));
    assert_eq!(keys.last().map(|k| k.as_str()), Some("eauto_obj"));
    assert_eq!(r["parameters"]["pv_akku"], r["parameters"]["pv_battery"]);
    assert_eq!(r["parameters"]["ems"]["gesamtlast"], r["parameters"]["ems"]["total_load"]);
    assert_eq!(r["result"]["Feed_in_tariff"], json!([]));
    assert_eq!(r["interval_seconds"], json!(900));
}

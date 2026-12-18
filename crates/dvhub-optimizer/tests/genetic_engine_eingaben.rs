//! GENETIC im Prozess: Eingaben, die der Kern ablehnt, werden vorher abgefangen (Befunde 08, 14.12.).
#![allow(clippy::unwrap_used)]
use dvhub_optimizer::genetic_engine::GeneticEngine;
use serde_json::{Value, json};

fn iso(ms: i64) -> String {
    dvhub_optimizer::jsdate::iso(ms)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

fn frame(col: &str, t0: i64, n: usize, f: impl Fn(usize) -> f64) -> Value {
    let data: serde_json::Map<String, Value> = (0..n).map(|i| (iso(t0 + i as i64 * 900_000), json!({ col: f(i) }))).collect();
    json!({ "data": data, "dtypes": { col: "float64" }, "tz": "Europe/Berlin", "datetime_columns": [] })
}

struct Site {
    engine: GeneticEngine,
    now: i64,
}

impl Site {
    fn put(&self, path: &str, body: Value) {
        let r = self.engine.handle("PUT", &format!("/v1/config/{path}"), Some(body), self.now);
        assert_eq!(r.status, 200, "{path}");
    }
    fn optimize(&self, body: Value) -> (u16, Value) {
        let r = self.engine.handle("POST", "/v1/optimize", Some(body), self.now);
        (r.status, r.body.unwrap_or(Value::Null))
    }
    fn config(&self, path: &str) -> Value {
        self.engine.handle("GET", &format!("/v1/config/{path}"), None, self.now).body.unwrap_or(Value::Null)
    }
}

/// Anlage mit Akku und Wechselrichter; `extra` ergänzt Geräte.
fn site(extra: &[(&str, Value)]) -> Site {
    let now = now_ms();
    let now = now - now.rem_euclid(900_000);
    let s = Site { engine: GeneticEngine::new(now), now };
    let mut puts = vec![
        ("devices/max_batteries", json!(1)),
        ("devices/max_inverters", json!(1)),
        (
            "devices/batteries",
            json!({ "battery1": { "device_id": "battery1", "capacity_wh": 10000, "max_charge_power_w": 5000, "min_soc_percentage": 5 } }),
        ),
        ("devices/inverters", json!({ "inverter1": { "device_id": "inverter1", "max_power_w": 10000, "battery_id": "battery1" } })),
        ("devices/max_electric_vehicles", json!(0)),
        ("devices/electric_vehicles", json!({})),
        ("devices/max_home_appliances", json!(0)),
        ("devices/home_appliances", json!({})),
        ("general/timezone_override", json!("Europe/Berlin")),
        ("optimization/genetic/interval_sec", json!(900)),
        ("optimization/genetic/horizon_hours", json!(4)),
        ("optimization/genetic/individuals", json!(10)),
        ("optimization/genetic/generations", json!(10)),
        ("optimization/genetic/seed", json!(7)),
        ("prediction/hours", json!(8)),
        ("pvforecast/provider", json!("PVForecastImport")),
        ("load/provider", json!("LoadImport")),
        ("elecprice/provider", json!("ElecPriceImport")),
        ("feedintariff/provider", json!("FeedInTariffImport")),
    ];
    for (k, v) in extra {
        puts.retain(|(p, _)| p != k);
        puts.push((k, v.clone()));
    }
    for (p, v) in puts {
        s.put(p, v);
    }
    let t0 = now - 3_600_000;
    for (provider, col, f) in [
        ("PVForecastImport", "pvforecast_ac_power", (|i: usize| (i % 8) as f64 * 300.0) as fn(usize) -> f64),
        ("LoadImport", "loadforecast_power_w", |i| 1500.0 + (i % 5) as f64 * 700.0),
        ("ElecPriceImport", "elecprice_marketprice_wh", |i| (25.0 + (i % 7) as f64) / 100_000.0),
        ("FeedInTariffImport", "feed_in_tariff_wh", |_| 0.000_08),
    ] {
        let r = s.engine.handle("PUT", &format!("/v1/prediction/import/{provider}"), Some(frame(col, t0, 48, f)), now);
        assert_eq!(r.status, 200, "{provider}");
    }
    s
}

fn car(id: &str) -> Value {
    json!({ "device_id": id, "capacity_wh": 50000, "max_charge_power_w": 11000, "min_soc_percentage": 40 })
}

#[test]
fn aufloesung_1800_wird_900() {
    let s = site(&[("optimization/genetic/interval_sec", json!(1800))]);
    assert_eq!(s.config("optimization/genetic/interval_sec"), json!(900));
    let (status, body) = s.optimize(json!({ "soc": { "battery1": 50 } }));
    assert_eq!(status, 200, "{body}");
}

#[test]
fn mehrere_autos_plant_nur_das_erste() {
    let s = site(&[
        ("devices/max_electric_vehicles", json!(2)),
        ("devices/electric_vehicles", json!({ "ev11": car("ev11"), "ev22": car("ev22") })),
    ]);
    let (status, body) = s.optimize(json!({ "soc": { "battery1": 50, "ev11": 30 } }));
    assert_eq!(status, 200, "{body}");
    let plan = s.engine.handle("GET", "/v1/energy-management/plan", None, s.now).body.unwrap();
    let ids: Vec<&str> = plan["instructions"].as_array().unwrap().iter().filter_map(|i| i["resource_id"].as_str()).collect();
    assert!(ids.contains(&"ev11") && !ids.contains(&"ev22"), "{ids:?}");
}

#[test]
fn gebrochener_geraeteverbrauch_wird_ganze_wh() {
    let dishwasher = json!({ "device_id": "appl_dw", "consumption_wh": 1250.5, "duration_h": 2 });
    let s = site(&[("devices/max_home_appliances", json!(1)), ("devices/home_appliances", json!({ "appl_dw": dishwasher }))]);
    assert_eq!(s.config("devices/home_appliances")["appl_dw"]["consumption_wh"], json!(1251));
    let (status, body) = s.optimize(json!({ "soc": { "battery1": 50 } }));
    assert_eq!(status, 200, "{body}");
}

#[test]
fn geraet_ausserhalb_des_horizonts_blockiert_den_akkuplan_nicht() {
    let late = iso(now_ms() + 10 * 3_600_000);
    let device = json!({ "device_id": "appl_dw", "consumption_wh": 1500, "duration_h": 2, "earliest_start_datetime": late });
    let s = site(&[("devices/max_home_appliances", json!(1)), ("devices/home_appliances", json!({ "appl_dw": device }))]);
    let (status, body) = s.optimize(json!({ "soc": { "battery1": 50 } }));
    assert_eq!(status, 200, "{body}");
    let plan = s.engine.handle("GET", "/v1/energy-management/plan", None, s.now).body.unwrap();
    assert!(plan["instructions"].as_array().unwrap().iter().any(|i| i["resource_id"] == "battery1"), "{plan}");
}

#[test]
fn angenommener_zeitstempel_ohne_sekunden_kommt_im_speicher_an() {
    let device = json!({"device_id":"appl_dw","consumption_wh":1200,"duration_h":1});
    let s = site(&[("devices/max_home_appliances", json!(1)), ("devices/home_appliances", json!({"appl_dw":device}))]);
    s.put("devices/home_appliances/appl_dw/cycles_completed_measurement_key", json!("zaehler"));
    // `Date.parse` nimmt `…T14:05Z` an. Der Speicher liest strenger und verwarf den Wert trotz Antwort 200.
    // `2026-12-17T14:00:00.000Z` wird `2026-12-17T14:00Z`: nur Sekunden und Millisekunden fallen weg.
    let minute = format!("{}Z", &iso(s.now - s.now % 60_000)[..16]);
    let uri = format!("/v1/measurement/value?key=zaehler&value=2&datetime={minute}");
    assert_eq!(s.engine.handle("PUT", &uri, None, s.now).status, 200, "{uri}");
    let (status, body) = s.optimize(json!({"soc":{"battery1":50}}));
    assert_eq!(status, 503, "{body}");
    assert!(body["detail"].as_str().unwrap().contains("Invalid completed cycle count for appl_dw"), "{body}");
}

#[test]
fn eigener_zaehler_beruecksichtigt_den_wert_zum_planungszeitpunkt() {
    let device = json!({"device_id":"appl_dw","consumption_wh":1200,"duration_h":1});
    let s = site(&[("devices/max_home_appliances", json!(1)), ("devices/home_appliances", json!({"appl_dw":device}))]);
    s.put("devices/home_appliances/appl_dw/cycles_completed_measurement_key", json!("zaehler"));
    let keys = s.engine.handle("GET", "/v1/measurement/keys", None, s.now).body.unwrap();
    assert!(keys.as_array().unwrap().contains(&json!("zaehler")), "{keys}");
    let measure = |at, value| {
        let uri = format!("/v1/measurement/value?key=zaehler&value={value}&datetime={}", iso(at));
        assert_eq!(s.engine.handle("PUT", &uri, None, s.now).status, 200);
    };
    // Der zukünftige Wert darf einen ungültigen aktuellen Stand nicht verdecken.
    measure(s.now, 2);
    measure(s.now + 3_600_000, 0);
    let req = json!({"soc":{"battery1":50}});
    let (status, body) = s.optimize(req.clone());
    assert_eq!(status, 503, "{body}");
    assert!(body["detail"].as_str().unwrap().contains("Invalid completed cycle count for appl_dw"), "{body}");
    measure(s.now, 1);
    let (status, body) = s.optimize(req);
    assert_eq!(status, 200, "{body}");
}

//! Golden-Vektoren der reinen Geräte-/Fahrzeug-Bausteine gegen Node 84694cce (`tools/geraete-referenz.mjs` →
//! `tests/data/geraete-84694cce.jsonl`). Jede Zeile: gleiche Eingabe, gleiches Ergebnis (JSON-Gleichheit).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_devices::*;
use serde_json::{Value, json};
use std::sync::Mutex;

fn lines() -> Vec<Value> {
    include_str!("data/geraete-84694cce.jsonl").lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// Node-Zahlen (Doubles): `3.0` und `3` gleich.
fn norm(mut v: Value) -> Value {
    dvhub_config::js::normalize_numbers(&mut v);
    v
}

/// Lokales Datum UTC+1 fest (wie das Werkzeug).
fn ld(ms: f64) -> String {
    dvhub_types::tz::iso_string(ms + 3_600_000.0).unwrap()[..10].to_string()
}

struct FakeAct {
    hub: String,
    prefix: Option<String>,
    calls: Mutex<Vec<Value>>,
}

#[async_trait]
impl device_actuator::ActuatorIo for FakeAct {
    async fn set_device_output(&self, id: &str, on: bool) -> Option<Value> {
        self.calls.lock().unwrap().push(json!(["set", id, on]));
        Some(if id == "plug1" {
            json!({"ok": true, "output": on})
        } else {
            json!({"ok": false, "error": "device_not_found_or_not_switchable"})
        })
    }
    async fn publish(&self, topic: &str, payload: &str, retain: bool) -> Result<(), String> {
        match self.hub.as_str() {
            "none" => return Err("mqtt_hub_unavailable".into()),
            "disconnected" => return Err("mqtt_disconnected".into()),
            _ => {}
        }
        self.calls.lock().unwrap().push(json!(["pub", topic, payload, {"retain": retain}]));
        Ok(())
    }
    fn prefix(&self) -> String {
        self.prefix.clone().unwrap_or_else(|| "dvhub".into())
    }
}

async fn run(l: &Value) -> Value {
    let i = &l["in"];
    let f = l["fn"].as_str().unwrap();
    match (l["mod"].as_str().unwrap(), f) {
        ("schedulable", "validate") => device_schedulable::validate_json(i),
        ("schedulable", "allowed") => json!(device_schedulable::allowed_endpoints_for_kind(i.as_str().unwrap())),
        ("schedulable", "load") => {
            let (d, e) = device_schedulable::load_schedulable_devices(i);
            json!({"devices": d, "errors": e})
        }
        ("heater_reservation", "reserve") => device_heater_load_reservation::reserve_heater_load(i, Some(&ld)),
        ("heater_reservation", "reserve_no_fn") => device_heater_load_reservation::reserve_heater_load(i, None),
        ("modulating_heater", "compute") => device_modulating_heater::compute_heater_power_w(i, 0.0),
        ("modulating_heater", "expected") => dvhub_config::js::num(device_modulating_heater::expected_heater_energy_wh(i)),
        ("mypv", "parse") => device_mypv::parse_mypv_registers(i),
        ("mypv_regulator", "car") => json!(device_mypv_regulator::car_state_from_charger(Some(i)).map(|s| json!({"state": s}))),
        ("mypv_regulator", "decide") => {
            device_mypv_regulator::decide_mypv_setpoint(&i["plan"], &i["live"], &i["prev"], i["now"].as_f64().unwrap())
        }
        ("managed_load", "compute") => managed_load::compute_managed_load(i, 0.0, None),
        ("vehicle_mqtt", "extract") => vehicle_mqtt::extract_mqtt_value(i["raw"].as_str(), i["field"].as_str().unwrap()),
        ("vehicle_mqtt", "soc") => json!(vehicle_mqtt::parse_soc_pct(i)),
        ("vehicle_mqtt", "plugged") => json!(vehicle_mqtt::parse_plugged(i)),
        ("vehicle_pull", "allowed") => json!(vehicle_pull::is_allowed_vehicle_url(i.as_str().unwrap())),
        ("vehicle_pull", "path") => {
            let (found, value) = vehicle_pull::read_json_path(&i["doc"], i["path"].as_str().unwrap());
            if found { json!({"found": true, "value": value}) } else { json!({"found": false}) }
        }
        ("vehicle_evcc", "catalog_meta") => {
            let c = vehicle_evcc::load_catalog();
            json!({"evccVersion": c["evccVersion"], "n": c["templates"].as_array().unwrap().len(), "products": c["products"].as_array().unwrap().len(), "excluded": c["excluded"].as_array().unwrap().len()})
        }
        ("vehicle_evcc", "validate") => vehicle_evcc::validate_vehicle_settings(i),
        ("vehicle_evcc", "yaml") => match vehicle_evcc::build_evcc_yaml(i) {
            Ok(y) => json!(y),
            Err(e) => json!({"throws": e}),
        },
        ("vehicle_evcc", "parse") => vehicle_evcc::parse_vehicle_output(i.as_str().unwrap()),
        ("vehicle_evcc", "scrub") => json!(vehicle_evcc::scrub_evcc_error(Some(&i["text"]), &i["v"])),
        ("vehicle_evcc", "mask") => vehicle_evcc::mask_vehicle_settings(i),
        ("vehicle_evcc", "merge") => vehicle_evcc::merge_vehicle_settings(&i["stored"], &i["input"]),
        ("vehicle_evcc", "asset") => json!(vehicle_evcc::evcc_asset(i["platform"].as_str().unwrap(), i["arch"].as_str().unwrap())),
        ("actuator", "apply") => {
            let io =
                FakeAct { hub: i["hub"].as_str().unwrap().into(), prefix: i["prefix"].as_str().map(Into::into), calls: Mutex::default() };
            let r = device_actuator::apply(&io, &i["device"], &i["command"]).await;
            let key = if i["device"].get("kind").is_some() {
                json!(device_actuator::command_key(&i["device"], &i["command"]))
            } else {
                Value::Null
            };
            json!({"r": r, "calls": *io.calls.lock().unwrap(), "key": key})
        }
        other => panic!("unbekannt: {other:?}"),
    }
}

#[tokio::test]
async fn alle_vektoren_wie_node() {
    let mut bad = Vec::new();
    let all = lines();
    assert!(all.len() > 290, "Aufnahme unvollständig: {}", all.len());
    for (n, l) in all.iter().enumerate() {
        let want = norm(l["out"].clone());
        let got = norm(run(l).await);
        if want != got {
            bad.push(format!("#{n} {}.{} in={}\n  node={}\n  rust={}", l["mod"], l["fn"], l["in"], want, got));
        }
    }
    assert!(bad.is_empty(), "{} von {} abweichend:\n{}", bad.len(), all.len(), bad.join("\n"));
}

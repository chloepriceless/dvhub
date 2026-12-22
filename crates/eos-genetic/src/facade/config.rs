//! Wie sich die Fassade gegenüber DVhub ausgibt (`GET /v1/config`, `GET /v1/measurement/keys`).
//!
//! Vorbild: `services/optimizer/eos-remote-profile.js` (`EOS_REMOTE_PROFILE`,
//! `EOS_REMOTE_DEVICE_TEMPLATES`) und `buildConfig()` in `eos-remote.js`. An diesen Schlüsseln
//! liest DVhub (`eos-capabilities.js`) Fassung und Fähigkeiten ab:
//! * EOS 0.4 / GENETIC: `optimization.genetic.interval_sec`, kein `optimization.interval`,
//!   Geräte als Abbildung nach `device_id`;
//! * Wirkungsgradkurve: `dc_to_ac_efficiency_curve` am Wechselrichter (Vorlage, null);
//! * `general.timezone_override`, `optimization.self_consumption_interpolator`.
//!
//! BEWUSST WEGGELASSEN: `ems.notify_url` (die Fassade antwortet auf `POST /v1/optimize` erst
//! mit dem fertigen Plan). ANGEBOTEN wie DVhub-EOS („rc3 + unsere“, Referenz db8aa0a7): die
//! Felder, die der native Kern kennt – `max_grid_import_power_w` (Wechselrichter; C und D, die
//! Schwellen-Spitzenkappung hat kein eigenes Feld, der Plan trägt `peak_shaving_threshold_w`),
//! `charge_start_datetime` und `soc_value_steps` (E, #1532) an Akku- und E-Auto-Vorlage (rc3 führt
//! beide im gemeinsamen `BatteriesCommonSettings`) und `optimization.genetic.fitness_cache_max_entries`;
//! DVhub schickt dann seinen Wert (Standard 0 = kein Cache, sonst wüchse der Lauf um mehrere MB).
//! NICHT angeboten: `cell_chemistry`, `full_charge_*` (#1486 ist main) – rc3 verwirft sie, also
//! erscheinen sie auch dann nicht, wenn ein PUT sie mitschickt.
//!
//! Anders als im Fernbetrieb behält die native Fassade ALLE Pfade (auch `prediction/hours`,
//! `ems/*`, `measurement/*`, `database/*`): sie stehen im Auftrag und im Rückgabewert.

use serde_json::{Map, Value, json};

use crate::request::Job;

/// Die EOS-Fassung, die die Fassade nachbildet (DVhubs `EOS_PIN`).
pub const EOS_COMPAT_VERSION: &str = "v0.4.0rc3";
/// So meldet EOS v0.4.0rc3 seine Fassung in `GET /v1/health` (ohne „v“, gemessen 10.11.2026).
pub const EOS_HEALTH_VERSION: &str = "0.4.0rc3";

/// Grundgerüst von `GET /v1/config` (Stand `EOS_REMOTE_PROFILE`, DVhub 1.0.10).
pub fn profile() -> Value {
    json!({
        "general": { "timezone_override": null },
        "optimization": {
            "algorithm": "GENETIC",
            "algorithms": ["GENETIC", "GENETIC0"],
            "self_consumption_interpolator": "scipy",
            "genetic": {
                "interval_sec": 3600,
                "horizon_hours": 24,
                "individuals": 300,
                "generations": 400,
                "measurement_max_age_seconds": 300,
                "tail_horizon_hours": 48,
                "fitness_cache_max_entries": null
            }
        },
        "devices": {
            "max_batteries": null,
            "max_inverters": null,
            "max_electric_vehicles": null,
            "max_home_appliances": null,
            "batteries": {},
            "inverters": {},
            "electric_vehicles": {},
            "home_appliances": {}
        },
        "ems": { "mode": null, "interval": null },
        "pvforecast": { "provider": null },
        "load": { "provider": null },
        "elecprice": { "provider": null },
        "feedintariff": { "provider": null, "direct_marketing_enabled": false }
    })
}

/// So legt EOS ein Gerät an, wenn nur ein Teil der Felder kommt (unbelegt = null).
pub fn device_template(section: &str) -> Option<Value> {
    let v = match section {
        "batteries" => json!({
            "device_id": null, "capacity_wh": null, "charging_efficiency": null, "discharging_efficiency": null,
            "max_charge_power_w": null, "min_soc_percentage": 0, "max_soc_percentage": 100,
            "charge_start_datetime": null, "soc_value_steps": null
        }),
        "inverters" => json!({
            "device_id": null, "max_power_w": null, "battery_id": null, "ac_to_dc_efficiency": 1.0,
            "dc_to_ac_efficiency": 1.0, "dc_to_ac_efficiency_curve": null,
            "dc_to_ac_efficiency_reference_load_fraction": 1.0, "max_ac_charge_power_w": null,
            "max_grid_import_power_w": null
        }),
        "electric_vehicles" => json!({
            "device_id": null, "capacity_wh": null, "min_soc_percentage": 0, "max_soc_percentage": 100,
            "min_soc_deadline_datetime": null, "charge_start_datetime": null, "soc_value_steps": null
        }),
        "home_appliances" => json!({
            "device_id": null, "consumption_wh": null, "duration_h": null, "earliest_start_datetime": null,
            "deadline_datetime": null
        }),
        _ => return None,
    };
    Some(v)
}

/// Gerätefelder von main #1486, die rc3 annimmt und verwirft (pydantic `extra="ignore"`).
const MAIN_ONLY_BATTERY_FIELDS: &[&str] = &[
    "cell_chemistry",
    "full_charge_interval_days",
    "full_charge_soc_percentage",
    "full_charge_detect_percentage",
    "full_charge_allow_grid",
    "full_charge_deadline_datetime",
];

fn device_section(path: &str) -> Option<&str> {
    let s = path.strip_prefix("devices/")?;
    matches!(s, "batteries" | "inverters" | "electric_vehicles" | "home_appliances").then_some(s)
}

/// Wirksame Konfiguration (Antwort von `GET /v1/config`).
///
/// Austauschpunkt: Sobald der Eingangs-Auflöser `request::effective_config(&Job)` liefert,
/// ruft diese Funktion ihn auf; bis dahin gilt [`fallback_effective_config`].
pub fn effective_config(job: &Job) -> Value {
    fallback_effective_config(job)
}

/// `buildConfig()` aus `eos-remote.js`: Profil + gespeicherte Pfade, Geräte mit Vorlage ergänzt.
pub fn fallback_effective_config(job: &Job) -> Value {
    let mut out = profile();
    for (path, value) in &job.config {
        let parts: Vec<&str> = path.split('/').collect();
        let Some((last, dirs)) = parts.split_last() else { continue };
        let mut node = &mut out;
        for part in dirs {
            let Value::Object(map) = node else { break };
            let entry = map.entry((*part).to_string()).or_insert_with(|| Value::Object(Map::new()));
            if !entry.is_object() {
                *entry = Value::Object(Map::new());
            }
            node = entry;
        }
        let Value::Object(map) = node else { continue };
        let merged = match (device_section(path).and_then(device_template), value) {
            (Some(Value::Object(tpl)), Value::Object(devices)) => {
                let mut m = Map::new();
                for (id, dev) in devices {
                    let mut d = tpl.clone();
                    if let Value::Object(fields) = dev {
                        for (k, v) in fields {
                            d.insert(k.clone(), v.clone());
                        }
                    }
                    m.insert(id.clone(), Value::Object(d));
                }
                Value::Object(m)
            }
            _ => value.clone(),
        };
        map.insert((*last).to_string(), merged);
    }
    // Auf jedem Weg (Gerätekarte, einzelnes Gerät, Tiefpfad) ohne die main-Felder.
    for section in ["batteries", "electric_vehicles"] {
        if let Some(Value::Object(devices)) = out.get_mut("devices").and_then(|d| d.get_mut(section)) {
            for dev in devices.values_mut() {
                if let Value::Object(fields) = dev {
                    fields.retain(|k, _| !MAIN_ONLY_BATTERY_FIELDS.contains(&k.as_str()));
                }
            }
        }
    }
    out
}

fn config_tree(config: &[(String, Value)]) -> Value {
    // Wirksamer Stand: alle PUTs in Reihenfolge abspielen (auch `devices` oder ein einzelnes
    // Gerät `devices/batteries/<id>`), dann `devices.<section>` lesen (Codex 4154ae2).
    let mut root = Value::Object(serde_json::Map::new());
    for (path, value) in config {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut node = &mut root;
        for part in &parts[..parts.len() - 1] {
            if !node.is_object() {
                *node = Value::Object(serde_json::Map::new());
            }
            let map = node.as_object_mut().expect("object");
            node = map.entry(part.to_string()).or_insert_with(|| Value::Object(serde_json::Map::new()));
        }
        if !node.is_object() {
            *node = Value::Object(serde_json::Map::new());
        }
        if let Some(map) = node.as_object_mut() {
            map.insert(parts[parts.len() - 1].to_string(), value.clone());
        }
    }
    root
}

pub fn device_ids(config: &[(String, Value)], section: &str) -> Vec<String> {
    match config_tree(config).get("devices").and_then(|d| d.get(section)) {
        Some(Value::Object(m)) => m.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

/// Dieselben Schlüssel wie im Resolver verwenden, auch nach einem einzelnen PUT.
pub(crate) fn cycle_keys(config: &[(String, Value)]) -> Vec<String> {
    let root = config_tree(config);
    let Some(devices) = root.pointer("/devices/home_appliances").and_then(Value::as_object) else { return Vec::new() };
    devices
        .iter()
        .map(|(name, device)| {
            let id = device.get("device_id").and_then(Value::as_str).unwrap_or(name);
            device
                .get("cycles_completed_measurement_key")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{id}.cycles_completed"))
        })
        .collect()
}

pub fn measurement_keys(config: &[(String, Value)]) -> Vec<String> {
    let mut keys = vec![String::from("date_time")];
    for id in device_ids(config, "batteries").into_iter().chain(device_ids(config, "electric_vehicles")) {
        keys.push(format!("{id}-soc-factor"));
    }
    keys.extend(cycle_keys(config));
    keys
}

/// Wert unter einem Pfad (`optimization/genetic/interval_sec`) in der wirksamen Konfiguration.
pub fn lookup<'a>(config: &'a Value, path: &str) -> Option<&'a Value> {
    let mut node = config;
    for part in path.split('/') {
        node = node.as_object()?.get(part)?;
    }
    Some(node)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geraete_mit_vorlage_und_neue_pfade() {
        let job = Job {
            config: vec![
                ("devices/inverters".into(), json!({ "inverter1": { "device_id": "inverter1", "max_power_w": 10000 } })),
                ("prediction/hours".into(), json!(60)),
                ("ems/mode".into(), json!("DISABLED")),
            ],
            ..Job::default()
        };
        let c = effective_config(&job);
        let inv = lookup(&c, "devices/inverters/inverter1").cloned().unwrap_or_default();
        assert_eq!(inv["max_power_w"], json!(10000));
        assert!(inv.as_object().is_some_and(|m| m.contains_key("dc_to_ac_efficiency_curve")));
        assert_eq!(lookup(&c, "prediction/hours"), Some(&json!(60)));
        assert_eq!(lookup(&c, "ems/mode"), Some(&json!("DISABLED")));
        assert_eq!(lookup(&c, "optimization/genetic/interval_sec"), Some(&json!(3600)));
        assert!(lookup(&c, "optimization/interval").is_none());
        assert_eq!(measurement_keys(&job.config), vec!["date_time".to_string()]);
    }
}

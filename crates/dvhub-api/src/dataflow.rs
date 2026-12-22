//! Datenfluss-Übersicht (Node `services/dataflow.js` @84694cce) – Besitz `dvhub-api`.
//!
//! Rein: aus Konfig, Zustand (Node-Form `state.victron/meter/schedule/ctrl`), Transport, Abhol-Urteil und Kanälen.
//! Alter: Node nimmt bei Erzeuger-Marken (A24/A26) monotone Zeit, sonst Wanduhr – der Rust-Zustand trägt keine
//! Marken, es gilt die Wanduhr (Abweichung A15).

use crate::input_routes::PUSH_FIELDS;
use crate::status::grid_direction;
use serde_json::{Map, Value, json};

const REQUIRED_INPUTS: [&str; 2] = ["grid_total", "battery_soc"];

fn input_label(input: &str) -> Option<(&'static str, &'static str)> {
    PUSH_FIELDS.iter().find(|(_, f)| f.input == input).map(|(k, f)| (*k, f.label))
}

/// Node `num(v)`: nur echte endliche Zahlen.
fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}

fn age_ms(at: Option<&Value>, now: f64) -> Value {
    match num(at) {
        Some(a) => dvhub_config::js::num(((now - a).max(0.0) + 0.5).floor()),
        None => Value::Null,
    }
}

fn opt(v: Option<f64>) -> Value {
    v.map_or(Value::Null, dvhub_config::js::num)
}

use dvhub_types::jsvalue::dig as g;

fn truthy(v: Option<&Value>) -> bool {
    dvhub_config::js::truthy(v)
}

fn str_or<'a>(v: Option<&'a Value>, d: &'a str) -> Value {
    v.filter(|x| truthy(Some(x))).cloned().unwrap_or_else(|| d.into())
}

fn is_dvhub(t: &Value) -> bool {
    t.get("type").and_then(Value::as_str) == Some("mqtt") && t.get("schema").and_then(Value::as_str) == Some("dvhub")
}

fn describe_source(cfg: &Value, t: &Value) -> Value {
    if is_dvhub(t) {
        let push_only = t.get("brokerMode").and_then(Value::as_str) == Some("push-only");
        let prefix = str_or(g(cfg, &["victron", "mqtt", "topicPrefix"]), "dvhub");
        return json!({
            "kind": if push_only { "http_push" } else { "mqtt" },
            "label": if push_only { "HTTP-Push (Loxone, Home Assistant, Skript)" } else { "MQTT (DVhub-Schema)" },
            "endpoint": if push_only { "/api/input/push".to_string() } else { format!("{}/input/…", dvhub_config::js::to_js_string(Some(&prefix))) }
        });
    }
    if t.get("type").and_then(Value::as_str) == Some("mqtt") {
        return json!({ "kind": "mqtt", "label": "MQTT (Gerät)", "endpoint": g(cfg, &["victron", "host"]).filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null) });
    }
    let host = g(cfg, &["victron", "host"]).filter(|v| truthy(Some(v)));
    let port = str_or(g(cfg, &["victron", "port"]), "").clone();
    let port = if truthy(Some(&port)) { dvhub_config::js::to_js_string(Some(&port)) } else { "502".into() };
    json!({ "kind": "modbus", "label": "Modbus TCP (Gerät)", "endpoint": host.map_or(Value::Null, |h| format!("{}:{port}", dvhub_config::js::to_js_string(Some(h))).into()) })
}

fn input_rows(cfg: &Value, state: &Value, t: &Value, now: f64) -> Vec<Value> {
    if is_dvhub(t)
        && let Some(st) = t.get("inputStatus")
    {
        let empty = Map::new();
        let st = st.as_object().unwrap_or(&empty);
        return st
            .iter()
            .map(|(input, s)| {
                let l = input_label(input);
                let value = num(s.get("value"));
                json!({
                    "key": input,
                    "label": l.map_or(input.as_str(), |x| x.1),
                    "pushField": l.map(|x| x.0),
                    "topic": s.get("topic").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null),
                    "value": opt(value),
                    "unit": if input == "battery_soc" { "%" } else { "W" },
                    "ageMs": opt(num(s.get("ageMs"))),
                    "fresh": s.get("fresh") == Some(&Value::Bool(true)),
                    "received": value.is_some(),
                    "optional": !REQUIRED_INPUTS.contains(&input.as_str()),
                    "error": null
                })
            })
            .collect();
    }
    let v = state.get("victron").cloned().unwrap_or(json!({}));
    let errors = v.get("errors").cloned().unwrap_or(json!({}));
    let field_at = v.get("fieldUpdatedAt").cloned().unwrap_or(json!({}));
    let max_age = {
        let m = g(cfg, &["victron", "telemetryMaxAgeMs"]).filter(|x| !x.is_null());
        m.map_or(90_000.0, |x| dvhub_config::js::to_number(Some(x)))
    };
    let mut rows: Vec<Value> = Vec::new();
    if let Some(points) = cfg.get("points").and_then(Value::as_object) {
        for (key, p) in points {
            if !truthy(Some(p)) || p.get("enabled") == Some(&Value::Bool(false)) {
                continue;
            }
            let age = if field_at.get(key).is_some_and(|x| !x.is_null()) {
                age_ms(field_at.get(key), now)
            } else {
                age_ms(v.get("updatedAt"), now)
            };
            let val = num(v.get(key));
            let err = errors.get(key).filter(|e| truthy(Some(e)));
            let stale = age.as_f64().is_some_and(|a| max_age.is_finite() && a > max_age);
            rows.push(json!({
                "key": key, "label": key, "pushField": null, "topic": null,
                "value": opt(val),
                "unit": if key == "soc" || key.ends_with("Pct") { "%" } else { "W" },
                "ageMs": age,
                "fresh": err.is_none() && val.is_some() && !stale,
                "received": val.is_some(),
                "error": err.cloned().unwrap_or(Value::Null)
            }));
        }
    }
    let m = state.get("meter").cloned().unwrap_or(json!({}));
    rows.insert(
        0,
        json!({
            "key": "meter", "label": "Netzzähler", "pushField": null, "topic": null,
            "value": opt(num(m.get("grid_total_w"))), "unit": "W", "ageMs": age_ms(m.get("updatedAt"), now),
            "fresh": m.get("ok") == Some(&Value::Bool(true)), "received": num(m.get("grid_total_w")).is_some(),
            "error": m.get("error").filter(|e| truthy(Some(e))).cloned().unwrap_or(Value::Null)
        }),
    );
    rows
}

fn load_is_derived(cfg: &Value, inputs: &[Value]) -> bool {
    if !truthy(g(cfg, &["points", "selfConsumptionW", "derive"])) {
        return false;
    }
    !inputs.iter().any(|i| i["key"] == "consumption_total" && i["received"] == true)
}

fn seen_rows(cfg: &Value, state: &Value, now: f64, inputs: &[Value]) -> Vec<Value> {
    let v = state.get("victron").cloned().unwrap_or(json!({}));
    let m = state.get("meter").cloned().unwrap_or(json!({}));
    let derived = load_is_derived(cfg, inputs);
    let grid = num(m.get("grid_total_w"));
    let means = cfg.get("gridPositiveMeans");
    let sign = if means.and_then(Value::as_str) == Some("grid_import") { "+ = Bezug" } else { "+ = Einspeisung" };
    let vage = age_ms(v.get("updatedAt"), now);
    let row = |key: &str, label: &str, unit: &str| json!({ "key": key, "label": label, "value": opt(num(v.get(key))), "unit": unit, "ageMs": vage });
    let mut sc = row("selfConsumptionW", "Hausverbrauch", "W");
    sc["note"] = if derived { "berechnet aus Energiebilanz".into() } else { Value::Null };
    let ordered = |r: Value, note: bool| -> Value {
        // Node-Reihenfolge der Felder: key, label, value, unit, (note), ageMs
        let mut o = Map::new();
        for k in ["key", "label", "value", "unit"] {
            o.insert(k.into(), r[k].clone());
        }
        if note {
            o.insert("note".into(), r["note"].clone());
        }
        o.insert("ageMs".into(), r["ageMs"].clone());
        Value::Object(o)
    };
    let grid_note = grid.map_or(Value::Null, |gv| {
        let d = grid_direction(Some(&json!(gv)), means);
        format!("{} (Vorzeichen: {sign})", d["label"].as_str().unwrap_or("")).into()
    });
    vec![
        ordered(
            json!({ "key": "grid", "label": "Netz", "value": opt(grid), "unit": "W", "note": grid_note, "ageMs": age_ms(m.get("updatedAt"), now) }),
            true,
        ),
        ordered(row("gridImportW", "Netzbezug", "W"), false),
        ordered(row("gridExportW", "Einspeisung", "W"), false),
        ordered(row("pvTotalW", "PV gesamt", "W"), false),
        ordered(row("batteryPowerW", "Akku (Laden +)", "W"), false),
        ordered(row("soc", "Ladestand", "%"), false),
        ordered(sc, true),
    ]
}

/// Node `effectivePvKwp(cfg)` (`services/forecast/effective-pv.js`).
pub fn effective_pv_kwp(cfg: &Value) -> Option<f64> {
    let plants = g(cfg, &["userEnergyPricing", "pvPlants"]).and_then(Value::as_array);
    let mut total = dvhub_config::pv_plants::plant_size_kwp(cfg).unwrap_or(0.0);
    if total == 0.0 {
        total = plants.map_or(0.0, |a| {
            a.iter()
                .map(|p| {
                    let k = dvhub_config::js::to_number(p.get("kwp"));
                    if p.get("kwpSource").and_then(Value::as_str) != Some("plant") && k > 0.0 { k } else { 0.0 }
                })
                .sum()
        });
    }
    if total == 0.0 {
        total = dvhub_config::pv_plants::second_inverter_pv_kwp(cfg);
    }
    (total > 0.0).then(|| ((total * 100.0) + 0.5).floor() / 100.0)
}

fn round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn n2s(x: f64) -> String {
    dvhub_config::js::number_to_string(x)
}

/// Node `plausibilityChecks({ cfg, state, inputs })`.
pub fn plausibility_checks(cfg: &Value, state: &Value, inputs: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    let v = state.get("victron").cloned().unwrap_or(json!({}));
    let kwp = effective_pv_kwp(cfg);
    let pv = num(v.get("pvTotalW"));
    if let (Some(k), Some(p)) = (kwp, pv)
        && p > k * 1000.0 * 1.2
    {
        out.push(json!({ "key": "pvTotalW", "level": "warn", "text": format!("PV {} W liegt über 120 % der eingetragenen PV-Leistung ({} kWp). Zuordnung oder Einheit der PV-Quelle prüfen (z. B. PV und Akku addiert, kW statt W).", n2s(round(p)), n2s(k)) }));
    }
    if let Some(soc) = num(v.get("soc"))
        && !(0.0..=100.0).contains(&soc)
    {
        out.push(json!({ "key": "soc", "level": "error", "text": format!("Ladestand {} % ist kein gültiger Wert (0–100 %).", n2s(soc)) }));
    }
    let bat = num(v.get("batteryPowerW"));
    let nz = |x: Option<&Value>| {
        let n = dvhub_config::js::to_number(x);
        if n.is_nan() { 0.0 } else { n.abs() }
    };
    let bat_max = nz(g(cfg, &["optimizer", "maxChargeW"])).max(nz(g(cfg, &["optimizer", "maxDischargeW"])));
    if let Some(b) = bat
        && bat_max > 0.0
        && b.abs() > bat_max * 1.3
    {
        out.push(json!({ "key": "batteryPowerW", "level": "warn", "text": format!("Akku-Leistung {} W ist deutlich größer als die eingetragene Lade-/Entladeleistung ({} W). Einheit oder Zuordnung prüfen.", n2s(round(b)), n2s(bat_max)) }));
    }
    let load = num(v.get("selfConsumptionW"));
    let imp = num(v.get("gridImportW"));
    let exp = num(v.get("gridExportW"));
    if !load_is_derived(cfg, inputs)
        && let (Some(pv), Some(imp), Some(exp), Some(bat), Some(load)) = (pv, imp, exp, bat, load)
    {
        let residual = pv + imp - exp - bat - load;
        let tol = 1500f64.max(0.15 * pv.max(load).max(bat.abs()));
        if residual.abs() > tol {
            out.push(json!({ "key": "balance", "level": "warn", "text": format!("Energiebilanz geht nicht auf: PV + Bezug − Einspeisung − Akku − Haus = {} W. Meist ein Vorzeichen (Akku „Laden +“, Netz „Bezug +“) oder ein doppelt gezählter Wert.", n2s(round(residual))) }));
        }
    }
    for i in inputs {
        if i["received"] == true && i["fresh"] != true {
            let age = i["ageMs"].as_f64().map_or(String::new(), |a| format!(" ({} s)", n2s(round(a / 1000.0))));
            out.push(json!({ "key": i["key"], "level": "warn", "text": format!("{}: letzter Wert ist veraltet{age} — sendet die Quelle noch?", i["label"].as_str().unwrap_or("")) }));
        }
    }
    for (key, label) in [("grid_total", "Netz gesamt"), ("battery_soc", "Batterie-SoC")] {
        if let Some(i) = inputs.iter().rev().find(|i| i["key"] == key)
            && i["received"] != true
        {
            out.push(json!({ "key": key, "level": "error", "text": format!("{label} kommt nicht an — ohne diesen Wert kann DVhub nicht steuern.") }));
        }
    }
    out
}

fn control_rows(snap: &Value) -> Vec<Value> {
    let labels = |k: &str| match k {
        "gridSetpointW" => Some(("Netz-Sollwert", "W")),
        "chargeCurrentA" => Some(("Ladestrom", "A")),
        "minSocPct" => Some(("Mindest-Ladestand", "%")),
        "maxDischargeW" => Some(("Max. Entladeleistung", "W")),
        _ => None,
    };
    let Some(values) = snap.get("values").and_then(Value::as_object) else { return Vec::new() };
    values
        .iter()
        .map(|(k, v)| {
            let l = labels(k);
            let nn = |x: Option<&Value>| x.filter(|y| !y.is_null()).cloned().unwrap_or(Value::Null);
            json!({
                "key": k,
                "label": l.map_or(k.as_str(), |x| x.0),
                "unit": l.map_or("", |x| x.1),
                "value": nn(v.get("value")),
                "source": v.get("source").filter(|y| truthy(Some(y))).cloned().unwrap_or(Value::Null),
                "origin": v.get("origin").filter(|y| truthy(Some(y))).cloned().unwrap_or(Value::Null),
                "at": nn(v.get("at"))
            })
        })
        .collect()
}

/// Zutaten für [`build_dataflow`] (Node-Parameterobjekt).
pub struct DataflowInput<'a> {
    pub cfg: &'a Value,
    pub state: &'a Value,
    pub transport: &'a Value,
    pub control_snapshot: &'a Value,
    pub grid_limit: &'a Value,
    pub channels: Vec<Value>,
    pub dv_control_value: Value,
    pub dv_signal_suspended: Option<String>,
    pub now: f64,
}

/// Node `buildDataflow(p)`.
pub fn build_dataflow(p: DataflowInput<'_>) -> Value {
    let inputs = input_rows(p.cfg, p.state, p.transport, p.now);
    let snap = p.control_snapshot;
    let mut control = Map::new();
    let tv = |k: &str| snap.get(k).filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
    control.insert("source".into(), tv("source"));
    control.insert("rule".into(), tv("rule"));
    control.insert("updatedAt".into(), tv("updatedAt"));
    control.insert("paused".into(), truthy(snap.get("paused")).into());
    control.insert("rows".into(), control_rows(snap).into());
    if truthy(snap.get("suspended")) {
        control.insert("suspended".into(), snap["suspended"].clone());
    }
    let dv = match &p.dv_signal_suspended {
        Some(s) if !s.is_empty() => json!({ "value": null, "forcedOff": null, "suspended": s }),
        _ => json!({ "value": p.dv_control_value, "forcedOff": truthy(g(p.state, &["ctrl", "forcedOff"])) }),
    };
    let last_writes: Vec<Value> = g(p.state, &["schedule", "lastWrite"])
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter(|(_, w)| truthy(Some(w)))
                .map(|(k, w)| {
                    let nn = |x: Option<&Value>| x.filter(|y| !y.is_null()).cloned().unwrap_or(Value::Null);
                    json!({ "key": k, "value": nn(w.get("value")), "writeType": str_or(w.get("writeType"), "").clone(), "source": str_or(w.get("source"), "").clone(), "at": nn(w.get("at")) })
                })
                .map(|mut v| {
                    for k in ["writeType", "source"] {
                        if v[k] == "" {
                            v[k] = Value::Null;
                        }
                    }
                    v
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "ok": true,
        "generatedAt": dvhub_types::tz::iso_string(p.now),
        "profile": str_or(p.cfg.get("manufacturer"), "victron"),
        "in": {
            "source": describe_source(p.cfg, p.transport),
            "staleMaxAgeMs": opt(num(p.transport.get("staleMaxAgeMs"))),
            "inputs": inputs
        },
        "seen": seen_rows(p.cfg, p.state, p.now, &inputs),
        "checks": plausibility_checks(p.cfg, p.state, &inputs),
        "out": {
            "control": Value::Object(control),
            "dvSignal": dv,
            "gridLimit": if truthy(Some(p.grid_limit)) { p.grid_limit.clone() } else { Value::Null },
            "lastWrites": last_writes,
            "channels": p.channels
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plausibilitaet_wie_node() {
        let cfg = json!({ "forecast": { "pv": { "totalKwp": 10 } }, "optimizer": { "maxChargeW": 5000, "maxDischargeW": -6000 } });
        let state = json!({ "victron": { "pvTotalW": 12500.4, "soc": 104, "batteryPowerW": -8000, "gridImportW": 0, "gridExportW": 0, "selfConsumptionW": 0 } });
        let c = plausibility_checks(&cfg, &state, &[]);
        let keys: Vec<&str> = c.iter().filter_map(|x| x["key"].as_str()).collect();
        assert_eq!(keys, ["pvTotalW", "soc", "batteryPowerW", "balance"]);
        assert_eq!(
            c[0]["text"],
            "PV 12500 W liegt über 120 % der eingetragenen PV-Leistung (10 kWp). Zuordnung oder Einheit der PV-Quelle prüfen (z. B. PV und Akku addiert, kW statt W)."
        );
        assert_eq!(
            c[2]["text"],
            "Akku-Leistung -8000 W ist deutlich größer als die eingetragene Lade-/Entladeleistung (6000 W). Einheit oder Zuordnung prüfen."
        );
        assert_eq!(
            effective_pv_kwp(&json!({ "userEnergyPricing": { "pvPlants": [{ "kwp": 9.999 }, { "kwp": 5, "kwpSource": "plant" }] } })),
            Some(10.0)
        );
        assert_eq!(effective_pv_kwp(&json!({})), None);
    }

    #[test]
    fn eingaenge_aus_dem_profil() {
        let cfg = json!({ "points": { "soc": { "address": 1 }, "pvTotalW": { "enabled": false }, "gridImportW": { "address": 2 } }, "victron": { "host": "10.0.0.2" } });
        let state = json!({ "meter": { "grid_total_w": -300, "updatedAt": 1000, "ok": true }, "victron": { "soc": 55, "updatedAt": 900, "fieldUpdatedAt": { "gridImportW": 0 }, "errors": { "gridImportW": "timeout" } } });
        let d = build_dataflow(DataflowInput {
            cfg: &cfg,
            state: &state,
            transport: &json!({ "type": "modbus" }),
            control_snapshot: &json!({}),
            grid_limit: &Value::Null,
            channels: vec![],
            dv_control_value: Value::Null,
            dv_signal_suspended: Some("not_halt".into()),
            now: 2000.0,
        });
        assert_eq!(d["in"]["source"], json!({ "kind": "modbus", "label": "Modbus TCP (Gerät)", "endpoint": "10.0.0.2:502" }));
        let inputs = d["in"]["inputs"].as_array().expect("inputs");
        assert_eq!(inputs.iter().map(|i| i["key"].as_str().unwrap_or("")).collect::<Vec<_>>(), ["meter", "soc", "gridImportW"]);
        assert_eq!(inputs[0]["ageMs"], 1000);
        assert_eq!(inputs[1]["unit"], "%");
        assert_eq!(
            (inputs[2]["fresh"].clone(), inputs[2]["error"].clone(), inputs[2]["ageMs"].clone()),
            (json!(false), json!("timeout"), json!(2000))
        );
        assert_eq!(d["out"]["dvSignal"], json!({ "value": null, "forcedOff": null, "suspended": "not_halt" }));
        assert_eq!(d["seen"][0]["note"], "Netzbezug (Vorzeichen: + = Einspeisung)");
        assert_eq!(d["generatedAt"], "1970-01-01T00:00:02.000Z");
    }
}

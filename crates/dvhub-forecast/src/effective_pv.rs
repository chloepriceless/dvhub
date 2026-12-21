//! Wirksame PV-Größe (Node `services/forecast/effective-pv.js`): Strings > Anlagengröße (`forecast.pv.totalKwp` plus
//! zweiter Sungrow-WR) > Summe der Anlagen ohne `kwpSource: 'plant'` > zweiter WR allein. Die Grundfunktionen
//! `plantSizeKwp`, `plantBaseKwp`, `secondInverterPvKwp` liegen schon in `dvhub_config::pv_plants` (Konfig-Normalform).

use crate::js;
use dvhub_types::js::math_round;
use serde_json::Value;

pub use dvhub_config::pv_plants::{plant_base_kwp, plant_size_kwp, second_inverter_pv_kwp};

fn kwp_of(v: Option<&Value>) -> f64 {
    let k = js::number(v);
    if k.is_finite() && k > 0.0 { k } else { 0.0 }
}

fn strings_kwp(pv: Option<&Value>) -> f64 {
    match pv.and_then(|p| p.get("strings")).and_then(Value::as_array) {
        Some(a) => a.iter().map(|s| if js::number(s.get("kwp")) > 0.0 { js::number(s.get("kwp")) } else { 0.0 }).sum(),
        None => 0.0,
    }
}

/// `stringsCoverWholePlant(cfg)`.
pub fn strings_cover_whole_plant(cfg: &Value) -> bool {
    strings_kwp(cfg.get("forecast").and_then(|f| f.get("pv"))) > 0.0
}

/// `effectivePvKwp(cfg)` → kWp auf 2 Stellen oder `None`.
pub fn effective_pv_kwp(cfg: &Value) -> Option<f64> {
    let plants = cfg.get("userEnergyPricing").and_then(|u| u.get("pvPlants"));
    let mut total = plant_size_kwp(cfg).unwrap_or(0.0);
    if total == 0.0 || total.is_nan() {
        total = match plants.and_then(Value::as_array) {
            Some(a) => a
                .iter()
                .map(|p| {
                    let k = js::number(p.get("kwp"));
                    if p.get("kwpSource").and_then(Value::as_str) != Some("plant") && k > 0.0 { k } else { 0.0 }
                })
                .sum(),
            None => 0.0,
        };
    }
    if total == 0.0 || total.is_nan() {
        total = second_inverter_pv_kwp(cfg);
    }
    (total > 0.0).then(|| math_round(total * 100.0) / 100.0)
}

/// `premiumKwpOf(plant)`: `premiumKwp ?? kwp`.
pub fn premium_kwp_of(plant: Option<&Value>) -> Option<&Value> {
    let p = plant?;
    match p.get("premiumKwp") {
        Some(v) if !v.is_null() => Some(v),
        _ => p.get("kwp"),
    }
}

fn sum_kwp<'a>(plants: Option<&'a Value>, kwp: impl Fn(&'a Value) -> Option<&'a Value>) -> f64 {
    plants.and_then(Value::as_array).map_or(0.0, |a| a.iter().map(|p| kwp_of(kwp(p))).sum())
}

/// `premiumPlantsKwp(plants)`.
pub fn premium_plants_kwp(plants: Option<&Value>) -> f64 {
    sum_kwp(plants, |p| premium_kwp_of(Some(p)))
}

/// `basePlantsKwp(plants)`: `baseKwp ?? kwp`.
pub fn base_plants_kwp(plants: Option<&Value>) -> f64 {
    sum_kwp(plants, |p| match p.get("baseKwp") {
        Some(v) if !v.is_null() => Some(v),
        _ => p.get("kwp"),
    })
}

/// `controlPlantsKwp(plants)`.
pub fn control_plants_kwp(plants: Option<&Value>) -> f64 {
    sum_kwp(plants, |p| p.get("kwp"))
}

/// `visiblePlants(plants)`: ohne `sizeMissing: true`.
pub fn visible_plants(plants: Option<&Value>) -> Vec<Value> {
    plants
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |a| a.iter().filter(|p| p.get("sizeMissing").and_then(Value::as_bool) != Some(true)).cloned().collect())
}

/// `forecastPlants(cfg)`.
pub fn forecast_plants(cfg: &Value) -> Vec<Value> {
    visible_plants(cfg.get("userEnergyPricing").and_then(|u| u.get("pvPlants")))
}

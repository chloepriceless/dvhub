//! Effektive PV-Größe und „welche Größe gilt wofür“ (M34) – `services/forecast/effective-pv.js` @84694cce, reine
//! Funktionen auf der Konfig. Liegt in `dvhub-config`, damit `dvhub-history`, `dvhub-forecast`, `dvhub-prices` und `dvhub-api` dieselben nutzen; `plant_size_kwp`, `plant_base_kwp` und `second_inverter_pv_kwp` stehen schon in [`crate::pv_plants`].

use crate::js::{nullish, prop, to_number};
use serde_json::Value;

pub use crate::pv_plants::{plant_base_kwp, plant_size_kwp, second_inverter_pv_kwp};

/// `stringsCoverWholePlant(cfg)`: Dachflächen mit kWp beschreiben beide WR (M13/M34).
pub fn strings_cover_whole_plant(cfg: &Value) -> bool {
    crate::pv_plants::strings_kwp(crate::pv_plants::forecast_pv(cfg)) > 0.0
}

/// `effectivePvKwp(cfg)`: Größe aus „Meine Anlage“, sonst Summe der festen PV-Anlagen (ohne verknüpfte), sonst nur
/// der zweite WR; auf zwei Stellen gerundet, `None` ohne Größe.
pub fn effective_pv_kwp(cfg: &Value) -> Option<f64> {
    let plants = prop(prop(Some(cfg), "userEnergyPricing"), "pvPlants");
    let plants_sum = match plants {
        Some(Value::Array(a)) => a.iter().fold(0.0, |sum, p| {
            let linked = matches!(prop(Some(p), "kwpSource"), Some(Value::String(s)) if s == "plant");
            let k = to_number(prop(Some(p), "kwp"));
            sum + if !linked && k > 0.0 { k } else { 0.0 }
        }),
        _ => 0.0,
    };
    // JS `a || b || c` auf Zahlen: null, 0 und NaN sind falsch.
    let truthy = |x: f64| x != 0.0 && !x.is_nan();
    let total = plant_size_kwp(cfg)
        .filter(|x| truthy(*x))
        .or_else(|| truthy(plants_sum).then_some(plants_sum))
        .unwrap_or_else(|| second_inverter_pv_kwp(cfg));
    (total > 0.0).then(|| dvhub_types::js::math_round(total * 100.0) / 100.0)
}

/// `a ?? b` für Eigenschaften (`null` und fehlend gelten als leer).
fn coalesce<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    if nullish(a) { b } else { a }
}

fn sum_kwp<'a>(plants: Option<&'a Value>, kwp_of: impl Fn(&'a Value) -> Option<&'a Value>) -> f64 {
    let Some(Value::Array(a)) = plants else { return 0.0 };
    a.iter().fold(0.0, |sum, p| {
        let k = to_number(kwp_of(p));
        sum + if k.is_finite() && k > 0.0 { k } else { 0.0 }
    })
}

/// `premiumKwpOf(plant)`: Marktprämie, anzulegender Wert, §51 – bestätigte Größe, solange die Zubau-Frage offen ist.
pub fn premium_kwp_of(plant: &Value) -> Option<&Value> {
    coalesce(prop(Some(plant), "premiumKwp"), prop(Some(plant), "kwp"))
}

/// `premiumPlantsKwp(plants)`.
pub fn premium_plants_kwp(plants: Option<&Value>) -> f64 {
    sum_kwp(plants, premium_kwp_of)
}

/// `basePlantsKwp(plants)`: Lizenz und Prozent-Deckel (`baseKwp ?? kwp`).
pub fn base_plants_kwp(plants: Option<&Value>) -> f64 {
    sum_kwp(plants, |p| coalesce(prop(Some(p), "baseKwp"), prop(Some(p), "kwp")))
}

/// `controlPlantsKwp(plants)`: LUOX und EEBUS (aktuelle Größe `kwp`).
pub fn control_plants_kwp(plants: Option<&Value>) -> f64 {
    sum_kwp(plants, |p| prop(Some(p), "kwp"))
}

/// `visiblePlants(plants)`: ohne Anlagen mit `sizeMissing === true`; keine Liste → leer.
pub fn visible_plants(plants: Option<&Value>) -> Vec<Value> {
    match plants {
        Some(Value::Array(a)) => a.iter().filter(|p| prop(Some(p), "sizeMissing") != Some(&Value::Bool(true))).cloned().collect(),
        _ => Vec::new(),
    }
}

/// `forecastPlants(cfg)`: Prognosen, Anzeigen und Abregelung.
pub fn forecast_plants(cfg: &Value) -> Vec<Value> {
    visible_plants(prop(prop(Some(cfg), "userEnergyPricing"), "pvPlants"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `test/effective-pv.test.js` @84694cce.
    #[test]
    fn wie_node_tests() {
        let two_wr = json!({"manufacturer": "sungrow", "forecast": {"pv": {"totalKwp": 12.32}},
            "sungrow": {"secondInverter": {"host": "wr2", "pvKwp": 11.88}}});
        assert_eq!(effective_pv_kwp(&two_wr), Some(24.2));
        assert_eq!(second_inverter_pv_kwp(&two_wr), 11.88);
        assert_eq!(effective_pv_kwp(&json!({"manufacturer": "sungrow", "forecast": {"pv": {"totalKwp": 10}}, "sungrow": {}})), Some(10.0));
        assert_eq!(
            effective_pv_kwp(
                &json!({"manufacturer": "victron", "forecast": {"pv": {"totalKwp": 10}}, "sungrow": {"secondInverter": {"host": "x", "pvKwp": 5}}})
            ),
            Some(10.0)
        );
        assert_eq!(
            effective_pv_kwp(
                &json!({"manufacturer": "sungrow", "forecast": {"pv": {"totalKwp": 10}}, "sungrow": {"secondInverter": {"host": "", "pvKwp": 5}}})
            ),
            Some(10.0)
        );
        let cfg = json!({"manufacturer": "sungrow", "forecast": {"pv": {}}, "userEnergyPricing": {"pvPlants": [{"kwp": 12.32}, {"kwp": 11.88}]},
            "sungrow": {"secondInverter": {"host": "x", "pvKwp": 11.88}}});
        assert_eq!(effective_pv_kwp(&cfg), Some(24.2));
        let mut leer = cfg.clone();
        leer["userEnergyPricing"] = json!({"pvPlants": []});
        assert_eq!(effective_pv_kwp(&leer), Some(11.88));
        assert_eq!(effective_pv_kwp(&json!({"forecast": {"pv": {}}})), None);
        let detailed = json!({"manufacturer": "sungrow", "forecast": {"pv": {"configLevel": "detailed", "totalKwp": 24.2,
            "strings": [{"kwp": 12.32}, {"kwp": 11.88}]}}, "sungrow": {"secondInverter": {"host": "wr2", "pvKwp": 11.88}}});
        assert!(strings_cover_whole_plant(&detailed));
        assert_eq!(effective_pv_kwp(&detailed), Some(24.2));
        assert!(!strings_cover_whole_plant(&json!({"forecast": {"pv": {"strings": [{"kwp": 0}]}}})));
        assert!(strings_cover_whole_plant(&json!({"forecast": {"pv": {"configLevel": "simple", "strings": [{"kwp": 5}]}}})));
        assert!(!strings_cover_whole_plant(&json!({"forecast": {"pv": {}}})));
    }

    #[test]
    fn groessen_je_zweck() {
        let plants = json!([
            {"kwp": 10, "premiumKwp": 8, "baseKwp": 9},
            {"kwp": 5, "premiumKwp": null},
            {"kwp": "2", "sizeMissing": true},
            {"kwp": -1}
        ]);
        assert_eq!(premium_kwp_of(&plants[0]), Some(&json!(8)));
        assert_eq!(premium_kwp_of(&plants[1]), Some(&json!(5)), "null ?? kwp");
        assert_eq!(premium_plants_kwp(Some(&plants)), 15.0);
        assert_eq!(base_plants_kwp(Some(&plants)), 16.0);
        assert_eq!(control_plants_kwp(Some(&plants)), 17.0);
        assert_eq!(visible_plants(Some(&plants)).len(), 3);
        assert_eq!(forecast_plants(&json!({"userEnergyPricing": {"pvPlants": plants}})).len(), 3);
        assert!(visible_plants(Some(&json!({}))).is_empty());
    }
}

//! PV-Anlagen für Marktprämie, §51, Lizenz, LUOX, EEBUS (M34) – `services/pv-plants.js` @84694cce, dazu
//! `plantSizeKwp`/`plantBaseKwp`/`secondInverterPvKwp` aus `services/forecast/effective-pv.js` und `cleanKwp` aus
//! `services/license/kwp-tier.js` (nur was die Konfig braucht).
//!
//! Ohne `userEnergyPricing.pvPlantSet` gilt die Liste `pvPlants` wie bisher. Mit `pvPlantSet` gelten nur dessen
//! `plants` (eine mit „Meine Anlage“ verknüpfte Anlage oder feste Anlagen); `pvPlants` bleibt, wie es war, und zählt
//! nie zusätzlich. Weicht `pvPlants` von `legacy` ab, gilt die Liste.

use crate::js::{self, is_empty_str, nullish, num, prop, to_js_string, to_number, truthy};
use serde_json::{Map, Value};

pub const PV_PLANT_SET_VERSION: i64 = 1;

/// `cleanKwp(kwp)`: `Math.round(Number(kwp) * 1e6) / 1e6`.
pub fn clean_kwp(x: f64) -> f64 {
    dvhub_types::js::math_round(x * 1e6) / 1e6
}

/// `typeof v === 'number' && Number.isFinite(v) && v > 0 ? cleanKwp(v) : null`.
fn positive_kwp(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite() && *x > 0.0).map(clean_kwp),
        _ => None,
    }
}

pub fn is_ymd(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// `isCalendarDate(v)`: Muster `YYYY-MM-DD` und den Tag gibt es (proleptischer Gregorianischer Kalender wie `Date`).
fn is_calendar_date(v: Option<&Value>) -> bool {
    let Some(Value::String(s)) = v else { return false };
    if !is_ymd(s) {
        return false;
    }
    let p = |a: usize, b: usize| s[a..b].parse::<u32>().unwrap_or(0);
    let (y, m, d) = (p(0, 4), p(5, 7), p(8, 10));
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    d >= 1 && d <= dim
}

/// `sanitizePlantExtras(entry, prefix, warnings)`.
fn plant_extras(e: &Map<String, Value>, prefix: &str, warnings: &mut Vec<String>) -> Map<String, Value> {
    let mut out = Map::new();
    let mut ranged = |key: &str, hi: f64, msg: &str| -> Option<f64> {
        let v = e.get(key);
        if nullish(v) || is_empty_str(v) {
            return None;
        }
        let n = to_number(v);
        if n.is_finite() && (0.0..=hi).contains(&n) {
            Some(n)
        } else {
            warnings.push(format!("{prefix}: {msg}"));
            None
        }
    };
    let tilt = ranged("tiltDeg", 90.0, "tiltDeg must be 0..90 degrees");
    let az = ranged("azimuthDeg", 360.0, "azimuthDeg must be 0..360 (0=N, 180=S)");
    if let Some(t) = tilt {
        out.insert("tiltDeg".into(), num(t));
    }
    if let Some(a) = az {
        out.insert("azimuthDeg".into(), num(a));
    }
    for key in ["skyObstructionConfig", "shadingConfig"] {
        if let Some(Value::String(s)) = e.get(key)
            && !s.is_empty()
        {
            out.insert(key.into(), Value::String(js::utf16_prefix(s, 2000)));
        }
    }
    out
}

/// `sanitizePvPlants(value, warnings)`.
pub fn sanitize_pv_plants(value: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let Some(Value::Array(items)) = value else {
        return Value::Array(vec![]);
    };
    let mut out = Vec::new();
    for (index, entry) in items.iter().enumerate() {
        let Value::Object(e) = entry else {
            warnings.push(format!("userEnergyPricing.pvPlants.{index}: invalid entry ignored"));
            continue;
        };
        let kwp = if nullish(e.get("kwp")) || is_empty_str(e.get("kwp")) { f64::NAN } else { to_number(e.get("kwp")) };
        let commissioned = if nullish(e.get("commissionedAt")) { String::new() } else { to_js_string(e.get("commissionedAt")) };
        if !kwp.is_finite() || kwp <= 0.0 {
            warnings.push(format!("userEnergyPricing.pvPlants.{index}: kwp must be a positive number"));
            continue;
        }
        if !is_ymd(&commissioned) {
            warnings.push(format!("userEnergyPricing.pvPlants.{index}: commissionedAt must use YYYY-MM-DD"));
            continue;
        }
        let mut next = Map::new();
        next.insert("kwp".into(), num(dvhub_types::js::math_round((kwp + f64::EPSILON) * 100.0) / 100.0));
        next.insert("commissionedAt".into(), Value::String(commissioned));
        next.extend(plant_extras(e, &format!("userEnergyPricing.pvPlants.{index}"), warnings));
        out.push(Value::Object(next));
    }
    Value::Array(out)
}

/// Geprüfter `pvPlantSet`.
#[derive(Debug, Clone, PartialEq)]
pub struct PvPlantSet {
    /// `{ v, legacy, plants, lastSizeKwp?, lastBaseKwp? }` in Node-Schlüsselreihenfolge.
    pub value: Map<String, Value>,
}

impl PvPlantSet {
    fn plants(&self) -> &[Value] {
        self.value.get("plants").and_then(Value::as_array).map_or(&[], Vec::as_slice)
    }
    fn legacy_len(&self) -> usize {
        self.value.get("legacy").and_then(Value::as_array).map_or(0, Vec::len)
    }
    fn linked(&self) -> Option<&Map<String, Value>> {
        self.plants().iter().filter_map(Value::as_object).find(|p| p.get("kwpSource").and_then(Value::as_str) == Some("plant"))
    }
    fn last(&self, key: &str) -> Option<f64> {
        self.value.get(key).and_then(Value::as_f64)
    }
}

/// `parsePvPlantSet(value)`: ungültige oder neuere Fassungen werden nie repariert oder gekürzt.
pub fn parse_pv_plant_set(value: Option<&Value>) -> Result<PvPlantSet, &'static str> {
    let Some(Value::Object(v)) = value else { return Err("not_an_object") };
    if !matches!(v.get("v"), Some(Value::Number(n)) if n.as_f64() == Some(PV_PLANT_SET_VERSION as f64)) {
        return Err("unknown_version");
    }
    let Some(Value::Array(legacy)) = v.get("legacy") else { return Err("legacy_missing") };
    let plants_in = match v.get("plants") {
        Some(Value::Array(p)) if !p.is_empty() => p,
        _ => return Err("plants_missing"),
    };
    let mut plants = Vec::new();
    for (index, entry) in plants_in.iter().enumerate() {
        let Value::Object(e) = entry else { return Err("plant_invalid") };
        if !is_calendar_date(e.get("commissionedAt")) {
            return Err("commissioned_at_invalid");
        }
        let source = e.get("kwpSource");
        let linked = matches!(source, Some(Value::String(s)) if s == "plant");
        if !linked && source.is_some() && !matches!(source, Some(Value::String(s)) if s == "manual") {
            return Err("kwp_source_invalid");
        }
        let Some(kwp) = positive_kwp(e.get(if linked { "confirmedKwp" } else { "kwp" })) else {
            return Err(if linked { "confirmed_kwp_invalid" } else { "kwp_invalid" });
        };
        let mut w = Vec::new();
        let extras = plant_extras(e, &format!("plants.{index}"), &mut w);
        if !w.is_empty() {
            return Err("extras_invalid");
        }
        let mut p = Map::new();
        p.insert("commissionedAt".into(), e.get("commissionedAt").cloned().unwrap_or(Value::Null));
        if linked {
            p.insert("kwpSource".into(), Value::String("plant".into()));
            p.insert("confirmedKwp".into(), num(kwp));
        } else {
            p.insert("kwp".into(), num(kwp));
        }
        p.extend(extras);
        plants.push(Value::Object(p));
    }
    let n_linked = plants.iter().filter(|p| p.get("kwpSource").and_then(Value::as_str) == Some("plant")).count();
    if plants.len() > 1 && n_linked > 0 {
        return Err("linked_with_others");
    }
    let mut out = Map::new();
    out.insert("v".into(), num(PV_PLANT_SET_VERSION as f64));
    out.insert("legacy".into(), sanitize_pv_plants(Some(&Value::Array(legacy.clone())), &mut Vec::new()));
    out.insert("plants".into(), Value::Array(plants));
    if let Some(x) = positive_kwp(v.get("lastSizeKwp")) {
        out.insert("lastSizeKwp".into(), num(x));
    }
    if let Some(x) = positive_kwp(v.get("lastBaseKwp")) {
        out.insert("lastBaseKwp".into(), num(x));
    }
    Ok(PvPlantSet { value: out })
}

/// `secondInverterPvKwp(cfg)`.
pub fn second_inverter_pv_kwp(cfg: &Value) -> f64 {
    if !matches!(cfg.get("manufacturer"), Some(Value::String(s)) if s == "sungrow") {
        return 0.0;
    }
    let si = prop(prop(Some(cfg), "sungrow"), "secondInverter");
    if !truthy(si) {
        return 0.0;
    }
    let host = prop(si, "host");
    let host = if truthy(host) { to_js_string(host) } else { String::new() };
    if js::trim(&host).is_empty() {
        return 0.0;
    }
    let k = to_number(prop(si, "pvKwp"));
    if k.is_finite() && k > 0.0 { k } else { 0.0 }
}

pub(crate) fn forecast_pv(cfg: &Value) -> Option<&Value> {
    prop(prop(Some(cfg), "forecast"), "pv").filter(|v| truthy(Some(v)))
}

pub(crate) fn strings_kwp(pv: Option<&Value>) -> f64 {
    let Some(Value::Array(strings)) = prop(pv, "strings") else { return 0.0 };
    strings.iter().fold(0.0, |sum, s| {
        let k = to_number(prop(Some(s), "kwp"));
        sum + if k > 0.0 { k } else { 0.0 }
    })
}

/// `plantSizeKwp(cfg)`: Strings (beide WR) oder `totalKwp` plus zweiter Sungrow-WR; sonst `None`.
pub fn plant_size_kwp(cfg: &Value) -> Option<f64> {
    let pv = forecast_pv(cfg);
    let strings = strings_kwp(pv);
    if strings > 0.0 {
        return Some(dvhub_types::js::math_round(strings * 100.0) / 100.0);
    }
    let total = to_number(prop(pv, "totalKwp"));
    (total.is_finite() && total > 0.0).then(|| clean_kwp(total + second_inverter_pv_kwp(cfg)))
}

/// `plantBaseKwp(cfg)`: wie [`plant_size_kwp`], ohne zweiten WR.
pub fn plant_base_kwp(cfg: &Value) -> Option<f64> {
    let pv = forecast_pv(cfg);
    let strings = strings_kwp(pv);
    if strings > 0.0 {
        return Some(dvhub_types::js::math_round(strings * 100.0) / 100.0);
    }
    let total = to_number(prop(pv, "totalKwp"));
    (total.is_finite() && total > 0.0).then(|| clean_kwp(total))
}

/// `linkedBaseKwp(cfg, set)`.
fn linked_base_kwp(cfg: &Value, set: &PvPlantSet) -> Option<f64> {
    if set.legacy_len() > 0 { plant_size_kwp(cfg) } else { plant_base_kwp(cfg) }
}

/// `sanitizePvPlantSet(raw, warnings)` – beim Laden und Speichern (nach `sanitizeUserEnergyPricing`).
pub fn sanitize_pv_plant_set(raw: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let Some(Value::Object(pricing)) = raw.get("userEnergyPricing") else { return };
    let Some(cur) = pricing.get("pvPlantSet") else { return };
    let mut set = match parse_pv_plant_set(Some(cur)) {
        Ok(s) => s,
        Err(error) => {
            warnings.push(format!("userEnergyPricing.pvPlantSet: {error} — kept as is, pvPlants is used"));
            return;
        }
    };
    if set.linked().is_some() {
        let cfg = Value::Object(raw.clone());
        let size = plant_size_kwp(&cfg);
        let base = linked_base_kwp(&cfg, &set);
        if let Some(s) = size {
            set.value.insert("lastSizeKwp".into(), num(s));
        }
        if let Some(b) = base {
            set.value.insert("lastBaseKwp".into(), num(b));
        }
    }
    if let Some(Value::Object(p)) = raw.get_mut("userEnergyPricing") {
        p.insert("pvPlantSet".into(), Value::Object(set.value));
    }
}

fn plant_set_of(raw: &Value) -> Option<&Value> {
    prop(prop(Some(raw), "userEnergyPricing"), "pvPlantSet")
}

/// `knownSize(previousRaw, set)`.
fn known_size(previous_raw: &Value, set: &PvPlantSet) -> (Option<f64>, Option<f64>) {
    let previous = parse_pv_plant_set(plant_set_of(previous_raw)).ok();
    (
        plant_size_kwp(previous_raw).or_else(|| previous.as_ref().and_then(|p| p.last("lastSizeKwp"))),
        linked_base_kwp(previous_raw, set).or_else(|| previous.as_ref().and_then(|p| p.last("lastBaseKwp"))),
    )
}

/// `keepLastPlantSize(nextRaw, previousRaw)` (vor jedem Speichern, `saveAndApplyConfig`): `lastSizeKwp`/
/// `lastBaseKwp` führt der Server; fehlt die Größe in der neuen Konfig, gilt der Stand der Box.
pub fn keep_last_plant_size(next_raw: &mut Value, previous_raw: &Value) {
    let Ok(set) = parse_pv_plant_set(plant_set_of(next_raw)) else { return };
    if set.linked().is_none() {
        return;
    }
    let (size, base) = known_size(previous_raw, &set);
    if let Some(Value::Object(p)) = next_raw.get_mut("userEnergyPricing").and_then(|u| u.get_mut("pvPlantSet")) {
        if let Some(s) = size {
            p.insert("lastSizeKwp".into(), num(s));
        }
        if let Some(b) = base {
            p.insert("lastBaseKwp".into(), num(b));
        }
    }
}

/// `pvPlantSetSaveError(nextRaw, previousRaw)`: Fehlercode oder `None`.
pub fn pv_plant_set_save_error(next_raw: &Value, previous_raw: &Value) -> Option<String> {
    let value = plant_set_of(next_raw)?;
    match parse_pv_plant_set(Some(value)) {
        Err(error) => {
            let unchanged = js::stringify(Some(value)) == js::stringify(plant_set_of(previous_raw));
            (!unchanged).then(|| format!("pv_plant_set_{error}"))
        }
        Ok(set) => {
            let missing = set.linked().is_some()
                && plant_size_kwp(next_raw).is_none()
                && !set.value.contains_key("lastSizeKwp")
                && known_size(previous_raw, &set).0.is_none();
            missing.then(|| "pv_plant_set_size_missing".to_string())
        }
    }
}

/// `resolvePvPlants(cfg)` – am Ende von `applyVictronDefaults` auf der Kopie; gespeichert wird davon nichts.
pub fn resolve_pv_plants(cfg: &mut Value) {
    let Some(Value::Object(pricing)) = cfg.get("userEnergyPricing") else { return };
    let Some(cur) = pricing.get("pvPlantSet") else { return };
    let parsed = parse_pv_plant_set(Some(cur));
    let legacy_now = js::stringify(Some(&sanitize_pv_plants(pricing.get("pvPlants"), &mut Vec::new())));
    let size = plant_size_kwp(cfg);
    let state_list = |reason: &str| {
        let mut m = Map::new();
        m.insert("active".into(), Value::String("list".into()));
        m.insert("reason".into(), Value::String(reason.into()));
        Value::Object(m)
    };
    let (plants, state) = match parsed {
        Err(_) => (None, state_list("invalid")),
        Ok(set) if js::stringify(set.value.get("legacy")) != legacy_now => (None, state_list("legacy_changed")),
        Ok(set) => {
            let base = linked_base_kwp(cfg, &set);
            let linked = set.linked().cloned();
            let confirmed = linked.as_ref().and_then(|l| l.get("confirmedKwp")).and_then(Value::as_f64);
            let changed = linked.is_some() && size.is_some() && size != confirmed;
            let plants: Vec<Value> = set
                .plants()
                .iter()
                .filter_map(Value::as_object)
                .map(|plant| {
                    let is_linked = plant.get("kwpSource").and_then(Value::as_str) == Some("plant");
                    let mut p = plant.clone();
                    if !is_linked {
                        p.insert("premiumKwp".into(), plant.get("kwp").cloned().unwrap_or(Value::Null));
                        return Value::Object(p);
                    }
                    let c = p.shift_remove("confirmedKwp").and_then(|v| v.as_f64()).unwrap_or(f64::NAN);
                    p.insert("kwp".into(), num(size.or(set.last("lastSizeKwp")).unwrap_or(c)));
                    p.insert("premiumKwp".into(), num(c));
                    p.insert("baseKwp".into(), num(base.or(set.last("lastBaseKwp")).unwrap_or(c)));
                    if size.is_none() {
                        p.insert("sizeMissing".into(), Value::Bool(true));
                    }
                    Value::Object(p)
                })
                .collect();
            let mut st = Map::new();
            st.insert("active".into(), Value::String("set".into()));
            st.insert("reason".into(), Value::Null);
            st.insert("sizeMissing".into(), Value::Bool(linked.is_some() && size.is_none()));
            st.insert(
                "sizeChange".into(),
                if changed {
                    let mut sc = Map::new();
                    sc.insert("confirmedKwp".into(), confirmed.map_or(Value::Null, num));
                    sc.insert("currentKwp".into(), size.map_or(Value::Null, num));
                    Value::Object(sc)
                } else {
                    Value::Null
                },
            );
            (Some(plants), Value::Object(st))
        }
    };
    if let Some(Value::Object(p)) = cfg.get_mut("userEnergyPricing") {
        p.shift_remove("pvPlantSet");
        if let Some(pl) = plants {
            p.insert("pvPlants".into(), Value::Array(pl));
        }
        p.insert("pvPlantsState".into(), state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kalendertag() {
        assert!(is_calendar_date(Some(&json!("2024-02-29"))));
        assert!(!is_calendar_date(Some(&json!("2023-02-29"))));
        assert!(!is_calendar_date(Some(&json!("2024-02-31"))));
        assert!(!is_calendar_date(Some(&json!("2024-13-01"))));
        assert!(!is_calendar_date(Some(&json!("2024-1-01"))));
    }

    #[test]
    fn verknuepfte_anlage_bekommt_groesse() {
        let mut cfg = json!({
            "forecast": {"pv": {"totalKwp": 29.7}},
            "userEnergyPricing": {"pvPlants": [{"kwp": 30, "commissionedAt": "2020-01-01"}], "pvPlantSet": {
                "v": 1, "legacy": [{"kwp": 30, "commissionedAt": "2020-01-01"}],
                "plants": [{"commissionedAt": "2020-01-01", "kwpSource": "plant", "confirmedKwp": 30}]
            }}
        });
        resolve_pv_plants(&mut cfg);
        let p = &cfg["userEnergyPricing"];
        assert!(p.get("pvPlantSet").is_none());
        assert_eq!(p["pvPlants"][0]["kwp"], json!(29.7));
        assert_eq!(p["pvPlants"][0]["premiumKwp"], json!(30));
        assert_eq!(p["pvPlantsState"]["sizeChange"], json!({"confirmedKwp": 30, "currentKwp": 29.7}));
        assert_eq!(
            js::stringify(Some(&p["pvPlants"][0])),
            r#"{"commissionedAt":"2020-01-01","kwpSource":"plant","kwp":29.7,"premiumKwp":30,"baseKwp":29.7}"#
        );
    }

    #[test]
    fn speicherpruefung() {
        let next = json!({"userEnergyPricing": {"pvPlantSet": {"v": 2}}});
        assert_eq!(pv_plant_set_save_error(&next, &json!({})).as_deref(), Some("pv_plant_set_unknown_version"));
        assert_eq!(pv_plant_set_save_error(&next, &next), None, "unverändert ungültig sperrt nicht");
        let linked = json!({"userEnergyPricing": {"pvPlantSet": {"v": 1, "legacy": [],
            "plants": [{"commissionedAt": "2020-01-01", "kwpSource": "plant", "confirmedKwp": 10}]}}});
        assert_eq!(pv_plant_set_save_error(&linked, &json!({})).as_deref(), Some("pv_plant_set_size_missing"));
        let prev = json!({"forecast": {"pv": {"totalKwp": 12}}});
        assert_eq!(pv_plant_set_save_error(&linked, &prev), None);
        let mut n = linked.clone();
        keep_last_plant_size(&mut n, &prev);
        assert_eq!(n["userEnergyPricing"]["pvPlantSet"]["lastSizeKwp"], json!(12));
        assert_eq!(n["userEnergyPricing"]["pvPlantSet"]["lastBaseKwp"], json!(12));
    }
}

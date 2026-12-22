//! Zwischenspeicher der Sonnenzeiten (Node `sun-times-cache.js`): Schlüssel, Lesen je Tag, Veralten, Datei.

use serde_json::Value;
use std::path::Path;

/// `buildSunTimesCacheKey({latitude, longitude, year})`.
pub fn build_sun_times_cache_key(latitude: Option<&Value>, longitude: Option<&Value>, year: Option<&Value>) -> String {
    let s = |v: Option<&Value>| v.map_or_else(|| "undefined".to_string(), |x| crate::js::to_js_string(Some(x)));
    format!("{}:{}:{}", s(latitude), s(longitude), s(year))
}

/// `readSunTimesForDate({cache, dateKey})`: Eintrag oder `null` (falsy → `null`).
pub fn read_sun_times_for_date(cache: Option<&Value>, date_key: &str) -> Value {
    cache.and_then(|c| c.get(date_key)).filter(|v| crate::js::truthy(Some(v))).cloned().unwrap_or(Value::Null)
}

/// `toFiniteNumber` (util.js): endliche Zahl oder `null`.
fn to_finite(v: Option<&Value>) -> Option<f64> {
    let n = crate::js::number(v);
    n.is_finite().then_some(n)
}

/// `===` für JSON-Werte (Zahlen nach Wert, `undefined` = `None`).
fn strict_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        (Some(Value::Object(_) | Value::Array(_)), _) | (_, Some(Value::Object(_) | Value::Array(_))) => false,
        _ => a == b,
    }
}

/// `isSunTimesCacheStale({cachedLocation, requestedLocation, cachedYear, requestedYear})` (Jahr streng verglichen).
pub fn is_sun_times_cache_stale(
    cached: Option<&Value>,
    requested: Option<&Value>,
    cached_year: Option<&Value>,
    requested_year: Option<&Value>,
) -> bool {
    !strict_eq(cached_year, requested_year)
        || to_finite(cached.and_then(|c| c.get("latitude"))) != to_finite(requested.and_then(|c| c.get("latitude")))
        || to_finite(cached.and_then(|c| c.get("longitude"))) != to_finite(requested.and_then(|c| c.get("longitude")))
}

/// `readSunTimesCacheStore(path)`: Objekt oder `None` (fehlt, leer, kaputt).
pub fn read_sun_times_cache_store(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(&text).ok().filter(|v| v.is_object() || v.is_array())
}

/// `writeSunTimesCacheStore(path, store)`: über `.tmp` + Umbenennen, eingerückt wie `JSON.stringify(x, null, 2)`.
pub fn write_sun_times_cache_store(path: &Path, store: &Value) -> std::io::Result<()> {
    dvhub_core::disk::blocking(|| {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_file_name(format!("{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("sun-times")));
        std::fs::write(&tmp, format!("{}\n", serde_json::to_string_pretty(store).unwrap_or_default()))?;
        std::fs::rename(tmp, path)
    })
}

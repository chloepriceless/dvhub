//! Datenhaltung für Prognosen und Messwerte wie EOS (`core/dataabc.py`):
//! Datensätze je Sekunde (`DatabaseTimestamp`, UTC `YYYYMMDDTHHmmssZ`), ein Datensatz trägt
//! mehrere Spalten, sein `date_time` ist der Zeitpunkt (mit Mikrosekunden), mit dem er
//! zuletzt geschrieben wurde.
//!
//! Import (`PUT /v1/prediction/import/<Provider>`, `PydanticDateTimeDataFrame` →
//! `_import_from_dataframe`): Spalten in Reihenfolge der ersten Zeile, nur schreibbare
//! Schlüssel des Providers; `null`/NaN wird nicht geschrieben. Danach schreibt EOS die von
//! `to_dataframe()` angehängte Spalte `date_time` – dadurch entsteht für JEDE Zeile ein
//! Datensatz, auch wenn ihr Wert `null` ist (er zählt dann als NaN-Stützstelle).

use std::collections::BTreeMap;

use chrono::DateTime;
use chrono_tz::Tz;
use serde_json::{Map, Value};

use super::zeit;

/// Ein Datensatz: Zeitpunkt [µs seit 1970] und Spaltenwerte.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub us: i64,
    pub values: BTreeMap<String, f64>,
}

/// Datensätze eines Providers bzw. der Messwerte, nach Sekunde.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sequence {
    pub records: BTreeMap<i64, Record>,
}

fn us_of(dt: &DateTime<Tz>) -> i64 {
    dt.timestamp() * 1_000_000 + i64::from(dt.timestamp_subsec_micros())
}

impl Sequence {
    /// `_update_value(date, key, value)`.
    pub fn update_value(&mut self, dt: &DateTime<Tz>, key: &str, value: f64) {
        let rec = self.records.entry(dt.timestamp()).or_insert_with(|| Record { us: us_of(dt), values: BTreeMap::new() });
        rec.values.insert(key.to_string(), value);
    }

    /// `_update_value(date, "date_time", date)`: Zeitpunkt eines vorhandenen Datensatzes setzen.
    /// Gibt es keinen (Zeile ohne einen einzigen Wert), scheitert EOS am doppelten
    /// Schlüsselwort `date_time` (`TypeError` → HTTP 500) – hier ebenso ein Fehler.
    pub fn touch(&mut self, dt: &DateTime<Tz>, record_class: &str) -> Result<(), String> {
        match self.records.get_mut(&dt.timestamp()) {
            Some(r) => {
                r.us = us_of(dt);
                Ok(())
            }
            None => {
                Err(format!("Error processing column 'date_time': {record_class}() got multiple values for keyword argument 'date_time'"))
            }
        }
    }

    /// `delete_by_datetime(end_datetime=keep)`: alles vor der Sekunde von `keep` entfernen.
    pub fn delete_before(&mut self, keep: &DateTime<Tz>) {
        let cut = keep.timestamp();
        self.records = self.records.split_off(&cut);
    }

    /// `key_to_lists(key, start, end, dropna=False)`: (µs, Wert) aller Datensätze mit
    /// start ≤ Sekunde < end. `None` = Datensatz ohne Wert für diesen Schlüssel.
    pub fn key_to_lists(&self, key: &str, start: Option<&DateTime<Tz>>, end: Option<&DateTime<Tz>>) -> Vec<(i64, Option<f64>)> {
        let lo = start.map_or(i64::MIN, DateTime::timestamp);
        let hi = end.map_or(i64::MAX, DateTime::timestamp);
        if lo >= hi {
            return Vec::new();
        }
        self.records.range(lo..hi).map(|(_, r)| (r.us, r.values.get(key).copied())).collect()
    }

    /// `key_to_raw_series(key, dropna=False)` als (Unix-Sekunden wie `asi8 / 1e9`, Wert; NaN
    /// für fehlende Werte), aufsteigend.
    pub fn raw_series(&self, key: &str) -> Vec<(f64, f64)> {
        self.records.values().map(|r| ((r.us * 1000) as f64 / 1e9, r.values.get(key).copied().unwrap_or(f64::NAN))).collect()
    }
}

/// Schreibbare Datensatz-Schlüssel der Import-Provider (ohne `date_time`).
pub fn writable_keys(provider: &str) -> Option<&'static [&'static str]> {
    match provider {
        "PVForecastImport" => Some(&["pvforecast_dc_power", "pvforecast_ac_power"]),
        "LoadImport" => Some(&["loadforecast_power_w"]),
        "ElecPriceImport" => Some(&["elecprice_marketprice_raw_wh", "elecprice_marketprice_wh"]),
        "FeedInTariffImport" => Some(&["feed_in_tariff_raw_wh", "feed_in_tariff_wh"]),
        _ => None,
    }
}

/// Provider, deren Import EOS annimmt, die den Lauf aber nicht betreffen.
pub fn is_ignored_import_provider(provider: &str) -> bool {
    matches!(provider, "WeatherImport" | "ElecFeeImport")
}

/// Ergebnis eines Imports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportOutcome {
    Imported,
    /// EOS quittiert mit 200, übernimmt aber nichts (Form nicht als DataFrame erkannt).
    Ignored,
}

/// Wert einer Zelle nach `dtypes` (`astype(float)`); `None` = nicht schreiben.
fn cell(v: &Value, as_float: bool) -> Result<Option<f64>, String> {
    let f = match v {
        Value::Null => return Ok(None),
        Value::Number(n) => n.as_f64().ok_or("invalid number")?,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::String(s) if as_float => s.trim().parse::<f64>().map_err(|_| format!("could not convert string to float: '{s}'"))?,
        _ => return Err(format!("Input should be a valid number: {v}")),
    };
    Ok(if f.is_nan() { None } else { Some(f) })
}

/// Einen DataFrame-Import in die Sequenz eines Providers übernehmen.
pub fn import_frame(seq: &mut Sequence, provider: &str, frame: &Value, local_tz: Tz) -> Result<ImportOutcome, String> {
    let Some(writable) = writable_keys(provider) else {
        return Ok(ImportOutcome::Ignored);
    };
    let Some(obj) = frame.as_object() else {
        return Ok(ImportOutcome::Ignored);
    };
    let Some(Value::Object(data)) = obj.get("data") else {
        if obj.contains_key("start_datetime") || writable.iter().any(|k| obj.contains_key(*k)) {
            return Err("prediction import: only the DataFrame format (data/dtypes/tz) is supported".into());
        }
        return Ok(ImportOutcome::Ignored);
    };
    // Spalten wie `validate_data`: alle Zeilen gleiche Spaltenmenge, sonst kein DataFrame.
    let mut columns: Vec<String> = Vec::new();
    let mut first_set: Option<Vec<&String>> = None;
    for row in data.values() {
        let Some(r) = row.as_object() else {
            return Ok(ImportOutcome::Ignored);
        };
        let mut keys: Vec<&String> = r.keys().collect();
        keys.sort();
        match &first_set {
            None => {
                columns = r.keys().cloned().collect();
                first_set = Some(keys);
            }
            Some(f) if *f != keys => return Ok(ImportOutcome::Ignored),
            Some(_) => {}
        }
    }
    let tz = match obj.get("tz") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match s.parse::<Tz>() {
            Ok(t) => Some(t),
            Err(_) => return Ok(ImportOutcome::Ignored),
        },
        Some(_) => return Ok(ImportOutcome::Ignored),
    };
    let _ = tz; // Zeitpunkte zählen nur absolut.
    let mut float_cols: Vec<String> = Vec::new();
    match obj.get("dtypes") {
        None | Some(Value::Null) => {}
        Some(Value::Object(dt)) => {
            for (col, ty) in dt {
                let Some(ty) = ty.as_str() else {
                    return Ok(ImportOutcome::Ignored);
                };
                let valid = matches!(ty, "int64" | "float64" | "bool" | "object" | "string")
                    || ty.starts_with("datetime64[ns")
                    || ty.starts_with("datetime64[us");
                if !valid || (!data.is_empty() && !columns.contains(col)) {
                    return Ok(ImportOutcome::Ignored);
                }
                if ty == "float64" {
                    float_cols.push(col.clone());
                } else if ty == "int64" || ty == "bool" {
                    return Err(format!("prediction import: dtype '{ty}' is not supported"));
                }
            }
        }
        Some(_) => return Ok(ImportOutcome::Ignored),
    }
    // Zeitstempel (zeitzonenlose als Ortszeit).
    let mut rows: Vec<(DateTime<Tz>, &Map<String, Value>)> = Vec::with_capacity(data.len());
    for (ts, row) in data {
        let Ok(dt) = zeit::parse_str(ts, local_tz) else {
            return Ok(ImportOutcome::Ignored);
        };
        let Some(r) = row.as_object() else {
            return Ok(ImportOutcome::Ignored);
        };
        rows.push((dt, r));
    }
    let valid: Vec<&String> = columns.iter().filter(|c| writable.contains(&c.as_str())).collect();
    for col in &valid {
        let as_float = float_cols.contains(col);
        for (dt, r) in &rows {
            if let Some(v) = cell(r.get(col.as_str()).unwrap_or(&Value::Null), as_float)? {
                seq.update_value(dt, col, v);
            }
        }
    }
    let class = match provider {
        "PVForecastImport" => "akkudoktoreos.prediction.pvforecastabc.PVForecastDataRecord",
        "LoadImport" => "akkudoktoreos.prediction.loadabc.LoadDataRecord",
        "ElecPriceImport" => "akkudoktoreos.prediction.elecpriceabc.ElecPriceDataRecord",
        _ => "akkudoktoreos.prediction.feedintariffabc.FeedInTariffDataRecord",
    };
    for (dt, _) in &rows {
        seq.touch(dt, class)?;
    }
    Ok(ImportOutcome::Imported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn null_zeile() {
        let tz = Tz::UTC;
        // Nur eine Spalte, Wert null: EOS scheitert (HTTP 500).
        let mut s = Sequence::default();
        let frame = json!({"data": {"2026-11-10T00:00:00Z": {"loadforecast_power_w": 1.0}, "2026-11-10T00:15:00Z": {"loadforecast_power_w": null}}, "dtypes": {"loadforecast_power_w": "float64"}, "tz": "UTC", "datetime_columns": []});
        assert!(import_frame(&mut s, "LoadImport", &frame, tz).is_err());
        // Andere Spalte belegt: Datensatz mit NaN-Wert.
        let mut s = Sequence::default();
        let frame = json!({"data": {"2026-11-10T00:00:00Z": {"pvforecast_ac_power": 1.0, "pvforecast_dc_power": 1.0}, "2026-11-10T00:15:00Z": {"pvforecast_ac_power": null, "pvforecast_dc_power": 2.0}}, "dtypes": {"pvforecast_ac_power": "float64"}});
        assert_eq!(import_frame(&mut s, "PVForecastImport", &frame, tz), Ok(ImportOutcome::Imported));
        let series = s.raw_series("pvforecast_ac_power");
        assert_eq!(series.len(), 2);
        assert!(series[1].1.is_nan());
    }

    #[test]
    fn ungleiche_spalten_werden_ignoriert() {
        let mut s = Sequence::default();
        let frame = json!({"data": {"2026-11-10T00:00:00Z": {"loadforecast_power_w": 1.0}, "2026-11-10T00:15:00Z": {"x": 2.0}}});
        assert_eq!(import_frame(&mut s, "LoadImport", &frame, Tz::UTC), Ok(ImportOutcome::Ignored));
        assert!(s.records.is_empty());
    }
}

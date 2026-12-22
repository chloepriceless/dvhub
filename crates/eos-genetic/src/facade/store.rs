//! Zustand der Fassade: Konfigurationspfade, Prognosen, Messwerte, letztes Ergebnis.
//!
//! Wie `createEosRemoteFacade` (DVhub `eos-remote.js`): Prognosen werden nach Zeitstempel
//! zusammengeführt (Import = Upsert, wie EOS), Werte älter als 2 Tage fallen weg; für einen
//! Lauf geht das Fenster 6 h zurück bis 8 Tage voraus (höchstens 2000 Zeilen je Provider).

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::config::{cycle_keys, measurement_keys};
use super::time::{iso_z, parse_interval_ms, parse_ms};
use crate::api::RunOutput;
use crate::request::{Job, Measurement};

pub const PRED_PAST_MS: i64 = 6 * 3_600_000;
pub const PRED_FUTURE_MS: i64 = 8 * 24 * 3_600_000;
pub const PRED_KEEP_MS: i64 = 2 * 24 * 3_600_000;
pub const MAX_ROWS: usize = 2000;
/// So weit darf ein Messwert-Zeitstempel vor der Uhr des Dienstes liegen, ohne als „aus der Zukunft“ zu gelten.
pub const FUTURE_SLACK_MS: i64 = 5 * 60_000;

/// Provider → Hauptspalte (`PROVIDER_COLUMNS` in eos-remote.js).
pub const PROVIDERS: [(&str, &str); 4] = [
    ("PVForecastImport", "pvforecast_ac_power"),
    ("LoadImport", "loadforecast_power_w"),
    ("ElecPriceImport", "elecprice_marketprice_wh"),
    ("FeedInTariffImport", "feed_in_tariff_wh"),
];

pub fn provider_column(provider: &str) -> Option<&'static str> {
    PROVIDERS.iter().find(|(p, _)| *p == provider).map(|(_, c)| *c)
}

/// Prognose eines Providers: Spalte → (ms → Wert).
#[derive(Debug, Clone, Default)]
pub struct Prediction {
    pub tz: String,
    pub columns: BTreeMap<String, BTreeMap<i64, f64>>,
}

/// Letztes erfolgreiches Ergebnis (für Plan/Lösung und den Warmstart).
#[derive(Debug, Clone)]
pub struct LastResult {
    pub output: RunOutput,
    /// Zeitpunkt des Ergebnisses [Unix-ms].
    pub at_ms: i64,
    /// `start_solution` + `start_solution_datetime` aus der Antwort von `/v1/optimize`.
    pub start_solution: Option<(Vec<f64>, String)>,
}

impl LastResult {
    pub fn new(output: RunOutput, at_ms: i64) -> Self {
        let start_solution = start_solution_of(&output.optimize);
        LastResult { output, at_ms, start_solution }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "version": 1,
            "savedAt": iso_z(self.at_ms),
            "atMs": self.at_ms,
            "result": self.output,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let output: RunOutput = serde_json::from_value(v.get("result")?.clone()).ok()?;
        let at_ms = v.get("atMs").and_then(Value::as_i64).unwrap_or(0);
        Some(LastResult::new(output, at_ms))
    }
}

/// Warmstart-Gene aus einer `/v1/optimize`-Antwort.
pub fn start_solution_of(optimize: &Value) -> Option<(Vec<f64>, String)> {
    let genes = optimize.get("start_solution")?.as_array()?;
    let dt = optimize.get("start_solution_datetime")?.as_str()?;
    let genes: Option<Vec<f64>> = genes.iter().map(Value::as_f64).collect();
    Some((genes?, dt.to_string()))
}

#[derive(Debug, Default)]
pub struct Store {
    /// Pfad → Wert, Reihenfolge des ersten Eintreffens (wie `Map` in JS).
    pub config: Map<String, Value>,
    pub predictions: BTreeMap<String, Prediction>,
    /// Provider in Reihenfolge des ersten Imports (für den Auftrag).
    pub provider_order: Vec<String>,
    /// Messwert-Schlüssel → (Zeitstempel, Wert), jeweils der zuletzt geschriebene.
    pub measurements: Map<String, Value>,
    /// GENETIC bestimmt den Stand zum Beobachtungszeitpunkt. Ein später
    /// eingetroffener Messwert darf frühere Zeitpunkte nicht verdrängen.
    measurement_history: BTreeMap<String, BTreeMap<i64, Measurement>>,
    pub last: Option<LastResult>,
    pub last_error: Option<Value>,
    /// Beginn (auf das Raster abgerundet) und Ende des letzten Laufs [Unix-ms] (`/v1/health`).
    pub last_run: Option<(i64, i64)>,
    pub runs_ok: u64,
    pub runs_failed: u64,
}

/// Fehler beim Import mit HTTP-Status.
#[derive(Debug)]
pub struct StoreError {
    pub status: u16,
    pub detail: String,
}

fn err(status: u16, detail: impl Into<String>) -> StoreError {
    StoreError { status, detail: detail.into() }
}

fn prediction_number(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => v.as_f64(),
    }
    .filter(|n| n.is_finite())
}

impl Store {
    pub fn config_pairs(&self) -> Vec<(String, Value)> {
        self.config.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// Ein PUT ersetzt den Pfad samt Unterpfaden und steht danach zuletzt in der
    /// Abspielreihenfolge (sonst überschriebe ein älterer Kind-Pfad die neuere Eltern-Ersetzung;
    /// Codex a5a81d6).
    pub fn set_config(&mut self, path: &str, value: Value) {
        let prefix = format!("{path}/");
        self.config.retain(|k, _| k != path && !k.starts_with(&prefix));
        self.config.insert(path.to_string(), value);
    }

    /// `PUT /v1/prediction/import/<Provider>`: DataFrame-JSON (`data: {ts: {spalte: wert}}`)
    /// oder Reihe (`start_datetime`, `interval`, `<spalte>: [..]`).
    pub fn import_prediction(&mut self, provider: &str, body: &Value, now_ms: i64) -> Result<usize, StoreError> {
        let Some(column) = provider_column(provider) else {
            return Err(err(404, format!("Provider '{provider}' not found.")));
        };
        if !self.predictions.contains_key(provider) {
            self.provider_order.push(provider.to_string());
        }
        let entry = self
            .predictions
            .entry(provider.to_string())
            .or_insert_with(|| Prediction { tz: String::from("Europe/Berlin"), columns: BTreeMap::new() });
        let mut n = 0usize;
        if let Some(data) = body.get("data").and_then(Value::as_object) {
            for (ts, row) in data {
                let Some(ms) = parse_ms(ts) else { continue };
                let Some(row) = row.as_object() else { continue };
                for (col, v) in row {
                    if let Some(x) = prediction_number(v) {
                        entry.columns.entry(col.clone()).or_default().insert(ms, x);
                        n += 1;
                    }
                }
            }
            if let Some(tz) = body.get("tz").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                entry.tz = tz.to_string();
            }
        } else if let (Some(start), Some(values)) =
            (body.get("start_datetime").and_then(Value::as_str), body.get(column).and_then(Value::as_array))
        {
            let start = parse_ms(start).ok_or_else(|| err(400, "invalid start_datetime"))?;
            let step = parse_interval_ms(body.get("interval").and_then(Value::as_str).unwrap_or(""));
            let col = entry.columns.entry(column.to_string()).or_default();
            for (i, v) in values.iter().enumerate() {
                if let Some(x) = prediction_number(v) {
                    col.insert(start + i as i64 * step, x);
                    n += 1;
                }
            }
        }
        let cutoff = now_ms - PRED_KEEP_MS;
        for col in entry.columns.values_mut() {
            col.retain(|ms, _| *ms >= cutoff);
        }
        Ok(n)
    }

    fn column_mut(&mut self, key: &str) -> Option<&mut BTreeMap<i64, f64>> {
        self.predictions.values_mut().find_map(|p| p.columns.get_mut(key))
    }

    fn column(&self, key: &str) -> Option<&BTreeMap<i64, f64>> {
        self.predictions.values().find_map(|p| p.columns.get(key))
    }

    /// Alle bekannten Prognoseschlüssel (Spalten).
    pub fn prediction_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.predictions.values().flat_map(|p| p.columns.keys().cloned()).collect();
        keys.sort();
        keys.dedup();
        keys
    }

    /// `DELETE /v1/prediction/range`: Werte im Bereich `[from, to)` löschen, Rest zurückgeben.
    pub fn delete_range(&mut self, key: &str, from: Option<i64>, to: Option<i64>) -> Result<Value, StoreError> {
        let col = self.column_mut(key).ok_or_else(|| err(404, format!("Key '{key}' not found in predictions")))?;
        let (lo, hi) = (from.unwrap_or(i64::MIN), to.unwrap_or(i64::MAX));
        col.retain(|ms, _| !(*ms >= lo && *ms < hi));
        Ok(json!({ "data": series_json(col, None, None) }))
    }

    /// `GET /v1/prediction/series`: `{ data: { ts: wert } }`, optional `[start, end)`.
    pub fn series(&self, key: &str, from: Option<i64>, to: Option<i64>) -> Result<Value, StoreError> {
        let col = self.column(key).ok_or_else(|| err(404, format!("Key '{key}' not found in predictions")))?;
        Ok(json!({ "data": series_json(col, from, to) }))
    }

    /// `PUT /v1/measurement/value` (Schlüssel bereits geprüft). `now_ms` ist die Uhr des Dienstes.
    pub fn set_measurement(&mut self, key: &str, datetime: String, value: f64, now_ms: i64) {
        let value = if cycle_keys(&self.config_pairs()).iter().any(|k| k == key) { value.trunc() } else { value };
        let Some(ms) = parse_ms(&datetime) else { return };
        let hist = self.measurement_history.entry(key.to_string()).or_default();
        hist.insert(ms, Measurement { key: key.to_owned(), datetime, value });
        // „Neuester“ ist der jüngste Wert, der nicht in der Zukunft liegt. Ein Zeitstempel aus der Zukunft (die Uhr
        // stand vor und wurde gestellt, oder ein vorab gemeldeter Stand) bleibt im Verlauf, bestimmt aber weder den
        // aktuellen Wert noch die Aufbewahrung: sonst würde jeder richtige Wert danach sofort verworfen.
        let horizon = now_ms.saturating_add(FUTURE_SLACK_MS);
        let newest = hist.range(..=horizon).next_back().map(|(&t, m)| (t, m.datetime.clone(), m.value));
        let keep_from = newest.as_ref().map_or(ms, |n| n.0).min(horizon).saturating_sub(PRED_KEEP_MS);
        while hist.len() > MAX_ROWS || hist.first_key_value().is_some_and(|(&t, _)| t < keep_from) {
            hist.pop_first();
        }
        // Immer aus dem Verlauf: ein vorab gemeldeter Stand wird auch dann aktuell, wenn gerade ein älterer Wert kommt.
        if let Some((_, datetime, value)) = newest {
            self.set_latest_measurement(key, datetime, value);
        } else {
            self.measurements.remove(key);
        }
    }

    /// OHMRAKEL hält den Verlauf bereits im eigenen Speicher.
    pub fn set_latest_measurement(&mut self, key: &str, datetime: String, value: f64) {
        self.measurements.insert(key.to_string(), json!({"datetime":datetime,"value":value}));
    }

    /// Prognosen für einen Lauf (Fenster um `now`, sortiert, höchstens `MAX_ROWS` je Provider).
    pub fn predictions_for_job(&self, now_ms: i64) -> Map<String, Value> {
        let (lo, hi) = (now_ms - PRED_PAST_MS, now_ms + PRED_FUTURE_MS);
        let mut out = Map::new();
        for provider in &self.provider_order {
            let Some(p) = self.predictions.get(provider) else { continue };
            let mut rows: BTreeMap<i64, Map<String, Value>> = BTreeMap::new();
            for (col, series) in &p.columns {
                for (ms, v) in series.range(lo..=hi) {
                    rows.entry(*ms).or_default().insert(col.clone(), json!(v));
                }
            }
            if rows.is_empty() {
                continue;
            }
            // Jede Zeile trägt alle Spalten (fehlende Zellen null), passend zu `dtypes` – sonst
            // verwirft der Import den ganzen Frame (Codex a5a81d6).
            for row in rows.values_mut() {
                for col in p.columns.keys() {
                    row.entry(col.clone()).or_insert(Value::Null);
                }
            }
            let data: Map<String, Value> = rows.into_iter().take(MAX_ROWS).map(|(ms, row)| (iso_z(ms), Value::Object(row))).collect();
            let dtypes: Map<String, Value> = p.columns.keys().map(|c| (c.clone(), json!("float64"))).collect();
            out.insert(provider.clone(), json!({ "data": data, "dtypes": dtypes, "tz": p.tz, "datetime_columns": [] }));
        }
        out
    }

    /// Messwerte für einen Lauf: Zähler der angemeldeten Geräte (wie die Node-Fassade) und
    /// – falls DVhub sie schreibt (`eosStartAfterPreviousRun`) – SoC der Akkus/Autos.
    pub fn measurements_for_job(&self) -> Vec<Measurement> {
        let keys = measurement_keys(&self.config_pairs());
        self.measurement_history.iter().filter(|(k, _)| keys.contains(k)).flat_map(|(_, h)| h.values().cloned()).collect()
    }

    pub fn job(&self, optimize: Value, now_ms: i64) -> Job {
        Job {
            config: self.config_pairs(),
            predictions: self.predictions_for_job(now_ms),
            measurements: self.measurements_for_job(),
            optimize: if optimize.is_object() { optimize } else { Value::Object(Map::new()) },
        }
    }

    /// Nur die Konfiguration (für `GET /v1/config`).
    pub fn config_job(&self) -> Job {
        Job { config: self.config_pairs(), ..Job::default() }
    }
}

fn series_json(col: &BTreeMap<i64, f64>, from: Option<i64>, to: Option<i64>) -> Map<String, Value> {
    let (lo, hi) = (from.unwrap_or(i64::MIN), to.unwrap_or(i64::MAX));
    col.iter().filter(|(ms, _)| **ms >= lo && **ms < hi).map(|(ms, v)| (iso_z(*ms), json!(v))).collect()
}

/// Auftrag als JSON (Form von `Job`, `config` als Objekt in Eingangsreihenfolge).
pub fn job_json(job: &Job) -> Value {
    let config: Map<String, Value> = job.config.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    json!({
        "config": config,
        "predictions": job.predictions,
        "measurements": job.measurements,
        "optimize": job.optimize,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_762_776_900_000; // 2025-11-10T12:15:00Z

    #[test]
    fn import_upsert_fenster_und_loeschen() {
        let mut s = Store::default();
        let body = json!({ "data": { iso_z(T0): { "pvforecast_ac_power": 100.0 }, iso_z(T0 + 900_000): { "pvforecast_ac_power": 200.0 } }, "tz": "Europe/Berlin" });
        assert_eq!(s.import_prediction("PVForecastImport", &body, T0).ok(), Some(2));
        let again = json!({ "data": { iso_z(T0 + 900_000): { "pvforecast_ac_power": 250.0 } } });
        assert!(s.import_prediction("PVForecastImport", &again, T0).is_ok());
        let series = s.series("pvforecast_ac_power", None, None).ok().unwrap_or_default();
        assert_eq!(series["data"][iso_z(T0 + 900_000)], json!(250.0));
        assert_eq!(series["data"][iso_z(T0)], json!(100.0));
        let reihe = json!({ "start_datetime": iso_z(T0), "interval": "15 minutes", "elecprice_marketprice_wh": [0.0001, 0.0002] });
        assert_eq!(s.import_prediction("ElecPriceImport", &reihe, T0).ok(), Some(2));
        assert!(s.import_prediction("Unbekannt", &reihe, T0).is_err());
        let rest = s.delete_range("elecprice_marketprice_wh", Some(T0 + 900_000), None).ok().unwrap_or_default();
        assert_eq!(rest["data"].as_object().map(Map::len), Some(1));
        assert_eq!(s.delete_range("gibtsnicht", None, None).err().map(|e| e.status), Some(404));
        // Fenster: 7 h zurück fällt aus dem Auftrag
        let alt = json!({ "data": { iso_z(T0 - 7 * 3_600_000): { "pvforecast_ac_power": 1.0 } } });
        assert!(s.import_prediction("PVForecastImport", &alt, T0).is_ok());
        let p = s.predictions_for_job(T0);
        assert_eq!(p["PVForecastImport"]["data"].as_object().map(Map::len), Some(2));
        assert_eq!(p.keys().cloned().collect::<Vec<_>>(), vec!["PVForecastImport", "ElecPriceImport"]);
    }

    #[test]
    fn messverlauf_und_eigener_zaehlerschluessel() {
        let mut s = Store::default();
        s.set_config("devices", json!({"batteries":{"bat":{}},"home_appliances":{"wm":{}}}));
        s.set_config("devices/home_appliances/wm/cycles_completed_measurement_key", json!("zaehler"));
        let keys = measurement_keys(&s.config_pairs());
        assert!(keys.contains(&"zaehler".to_owned()));
        assert!(!keys.contains(&"wm.cycles_completed".to_owned()));
        s.set_measurement("zaehler", iso_z(T0), 1.0, T0);
        for (t, x) in [(1, 0.8), (0, 0.4), (0, 0.5)] {
            s.set_measurement("bat-soc-factor", iso_z(T0 + t * 1000), x, T0 + 1000);
        }
        assert_eq!(s.measurements["bat-soc-factor"]["value"], 0.8);
        let rows = s.measurements_for_job();
        assert_eq!(rows.iter().map(|r| r.value).collect::<Vec<_>>(), [0.5, 0.8, 1.0]);
        s.set_measurement("bat-soc-factor", iso_z(T0 + PRED_KEEP_MS + 2000), 0.9, T0 + PRED_KEEP_MS + 2000);
        assert_eq!(s.measurements_for_job().len(), 2);
    }

    #[test]
    fn zeitstempel_aus_der_zukunft_verdraengt_keine_aktuellen_werte() {
        let mut s = Store::default();
        s.set_config("devices", json!({"batteries":{"bat":{}}}));
        s.set_measurement("bat-soc-factor", iso_z(T0), 0.4, T0);
        // Die Uhr der Box stand drei Tage vor (kein Uhrenbaustein), dann stellt NTP sie richtig.
        let ahead = T0 + 3 * 24 * 3_600_000;
        s.set_measurement("bat-soc-factor", iso_z(ahead), 0.9, ahead);
        s.set_measurement("bat-soc-factor", iso_z(T0 + 60_000), 0.5, T0 + 60_000);
        assert_eq!(s.measurements["bat-soc-factor"]["value"], 0.5);
        assert_eq!(s.measurements_for_job().iter().map(|r| r.value).collect::<Vec<_>>(), [0.5, 0.9]);
        // Auch ein vorab gemeldeter Stand überschreibt den aktuellen Wert nicht.
        s.set_measurement("bat-soc-factor", iso_z(T0 + 3_600_000), 0.7, T0 + 120_000);
        assert_eq!(s.measurements["bat-soc-factor"]["value"], 0.5);
        // Ist er gültig geworden, zählt er, auch wenn gerade ein älterer Wert nachgetragen wird.
        s.set_measurement("bat-soc-factor", iso_z(T0 + 1_800_000), 0.6, T0 + 3_601_000);
        assert_eq!(s.measurements["bat-soc-factor"]["value"], 0.7);
        // Gibt es nur einen Wert aus der Zukunft, ist er nicht der aktuelle.
        let mut only = Store::default();
        only.set_config("devices", json!({"batteries":{"bat":{}}}));
        only.set_measurement("bat-soc-factor", iso_z(T0 + 3_600_000), 0.9, T0);
        assert!(only.measurements.get("bat-soc-factor").is_none());
        only.set_measurement("bat-soc-factor", iso_z(T0 + 3_600_000), 0.8, T0 + 3_600_000);
        assert_eq!(only.measurements["bat-soc-factor"]["value"], 0.8);
        // Wird die Uhr zurückgestellt, liegt er wieder in der Zukunft und ist nicht mehr der aktuelle.
        only.set_measurement("bat-soc-factor", iso_z(T0 + 3_600_000), 0.85, T0);
        assert!(only.measurements.get("bat-soc-factor").is_none());
    }

    #[test]
    fn numerischer_text_und_ungueltige_werte() {
        let mut s = Store::default();
        let data = json!({"data":{iso_z(T0):{"a":" -2.50 ","b":"0","c":" ","d":"NaN","e":"inf","f":false}}});
        assert_eq!(s.import_prediction("LoadImport", &data, T0).unwrap(), 2);
        assert_eq!(s.predictions_for_job(T0)["LoadImport"]["data"][iso_z(T0)], json!({"a":-2.5,"b":0.0}));
        let series = json!({"start_datetime":iso_z(T0),"interval":"15 minutes","pvforecast_ac_power":["42.1",null,"0","NaN"]});
        assert_eq!(s.import_prediction("PVForecastImport", &series, T0).unwrap(), 2);
        let data = s.series("pvforecast_ac_power", None, None).unwrap();
        assert_eq!(data["data"], json!({iso_z(T0):42.1,iso_z(T0+1_800_000):0.0}));
    }

    #[test]
    fn warmstart_aus_antwort() {
        let o = json!({ "start_solution": [1.0, 2.0], "start_solution_datetime": "2026-11-10T12:15:00Z" });
        assert_eq!(start_solution_of(&o), Some((vec![1.0, 2.0], "2026-11-10T12:15:00Z".to_string())));
        assert_eq!(start_solution_of(&json!({})), None);
    }
}

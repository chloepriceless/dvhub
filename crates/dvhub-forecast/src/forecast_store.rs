//! Prognose-Ablage (Node `services/forecast/forecast-store.js`): Schema (Wetter, beobachtete Einstrahlung,
//! **`pv_calibration`**, PV-/Last-Prognosen, Genauigkeit, Schnappschüsse, Nowcast-Genauigkeit, pvnode-Kontingent),
//! Schreib-/Lesewege mit denselben SQL-Texten wie Node und die Platz-Wache (`runSmartRetention`).
//!
//! Zugriff über [`Sql`] (Kopie der `dvhub-store`-Schicht, Parameter/Zeilen wie `pg`). Bis `ensure_schema` gelaufen ist, ist die
//! Ablage nicht bereit (`is_ready`, Node: `pool === null`).

use crate::env::Env;
use crate::js;
use crate::sql::{DbError, DbResult, Rows, Sql};
use serde_json::{Map, Value, json};
use std::sync::{Arc, RwLock};

/// Das Schema wörtlich wie Node (`SCHEMA_SQL`).
pub const SCHEMA_SQL: &str = include_str!("forecast_schema.sql");
/// Einmalige Umstellung des gespeicherten Wetters auf den heutigen Zeitbezug und Wind in m/s.
pub const WEATHER_BASIS_SQL: &str = include_str!("weather_basis.sql");

/// `getFreeDiskPct(mountPath)`: `100 − Belegung` aus `df -P`; `None`, wenn das nicht geht.
pub fn get_free_disk_pct(mount_path: &str) -> Option<f64> {
    let out = std::process::Command::new("df").args(["-P", mount_path]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    parse_df_free_pct(&text)
}

/// Auswertung der `df -P`-Ausgabe (zweite Zeile, fünfte Spalte `42%`).
pub fn parse_df_free_pct(text: &str) -> Option<f64> {
    let lines: Vec<&str> = text.trim().split('\n').collect();
    let cap = lines.get(1)?.split_whitespace().nth(4)?;
    let digits: String = cap.trim_start().chars().take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '+').collect();
    let used: i64 = digits.parse().ok()?;
    Some(100.0 - used as f64)
}

fn nn(v: Option<&Value>) -> Value {
    match v {
        None => Value::Null,
        Some(x) => x.clone(),
    }
}

fn power_or_zero(v: Option<&Value>) -> Value {
    let p = js::number(v);
    js::jnum(if p.is_finite() { p } else { 0.0 })
}

fn or_default(v: Option<&Value>, d: Value) -> Value {
    match v {
        Some(x) if !x.is_null() => x.clone(),
        _ => d,
    }
}

fn values_groups(rows: usize, cols: usize) -> String {
    (0..rows)
        .map(|i| {
            let o = i * cols;
            format!("({})", (1..=cols).map(|c| format!("${}", o + c)).collect::<Vec<_>>().join(", "))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn month_key(now_ms: i64) -> String {
    format!("{}-01", &js::iso(now_ms)[..7])
}

/// Prognose-Ablage.
pub struct ForecastStore {
    pool: RwLock<Option<Arc<dyn Sql>>>,
    env: Env,
    /// Die Umstellung des gespeicherten Wetters steht noch aus: Solange geht kein Wetter in die Ablage.
    weather_basis_open: std::sync::atomic::AtomicBool,
    /// Platz-Wache: freier Anteil in % (Node `getFreeDiskPct('/')`), in Tests ersetzbar.
    pub free_disk_pct: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
}

impl ForecastStore {
    pub fn new(env: Env) -> Self {
        Self { pool: RwLock::new(None), env, weather_basis_open: Default::default(), free_disk_pct: Arc::new(|| get_free_disk_pct("/")) }
    }

    fn pool(&self) -> DbResult<Arc<dyn Sql>> {
        self.pool
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| DbError::msg("Cannot read properties of null (reading 'query')"))
    }

    async fn q(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        self.pool()?.query(sql, params).await
    }

    /// `ensureSchema(dbPool)`.
    pub async fn ensure_schema(&self, pool: Arc<dyn Sql>) -> DbResult<()> {
        *self.pool.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&pool));
        // Node `pool.query(SCHEMA_SQL)` ohne Werte = einfaches Protokoll (mehrere Anweisungen in einem Text).
        pool.batch(SCHEMA_SQL).await
    }

    /// Tabelle der Prognosestände mit Vorlauf ([`crate::pv_vintages`], nur 1.1).
    pub async fn ensure_vintage_schema(&self) -> DbResult<()> {
        self.pool()?.batch(include_str!("pv_vintages.sql")).await
    }

    /// Je Spalte bleibt der letzte Stand stehen, der dafür in Frage kam: Fehlt sie im neuen, gilt die alte weiter.
    pub async fn upsert_vintages(&self, rows: &[Value]) -> DbResult<()> {
        let columns = crate::pv_vintages::COLUMNS;
        let width = columns.len() + 2;
        let keep: Vec<String> = columns.iter().map(|c| format!("{c} = COALESCE(EXCLUDED.{c}, pv_forecast_vintages.{c})")).collect();
        // Nur Zeilen mit geändertem Wert neu schreiben (SD-Karten); ein neuer Zeitpunkt allein zählt nicht.
        let values = columns.iter().filter(|c| !c.ends_with("_issued_at"));
        let (old, new): (Vec<String>, Vec<String>) =
            values.map(|c| (format!("pv_forecast_vintages.{c}"), format!("COALESCE(EXCLUDED.{c}, pv_forecast_vintages.{c})"))).unzip();
        let changed = format!("ROW({}) IS DISTINCT FROM ROW({})", old.join(", "), new.join(", "));
        for chunk in rows.chunks(2000) {
            let params: Vec<Value> = chunk
                .iter()
                .flat_map(|r| ["layer", "slot_utc"].iter().chain(columns.iter()).map(|k| r.get(*k).cloned().unwrap_or(Value::Null)))
                .collect();
            let sql = format!(
                "INSERT INTO pv_forecast_vintages (layer, slot_utc, {}) VALUES {} ON CONFLICT (layer, slot_utc) DO UPDATE SET {} WHERE {changed}",
                columns.join(", "),
                values_groups(chunk.len(), width),
                keep.join(", ")
            );
            self.q(&sql, &params).await?;
        }
        Ok(())
    }

    pub async fn prune_vintages(&self, before: &str) -> DbResult<()> {
        self.q("DELETE FROM pv_forecast_vintages WHERE slot_utc < $1", &[json!(before)]).await.map(|_| ())
    }

    /// Gespeichertes Wetter auf den heutigen Zeitbezug umstellen (einmalig, nur 1.1). Muss vor dem ersten Schreiben laufen.
    pub async fn ensure_weather_basis(&self) -> DbResult<()> {
        self.require_weather_basis();
        self.pool()?.batch(WEATHER_BASIS_SQL).await?;
        self.weather_basis_open.store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    /// Ab jetzt wird Wetter erst nach gelungener Umstellung geschrieben.
    pub fn require_weather_basis(&self) {
        self.weather_basis_open.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Vor jedem Schreiben von Wetter: eine ausstehende Umstellung erneut versuchen.
    async fn weather_writable(&self) -> DbResult<()> {
        if !self.weather_basis_open.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        self.ensure_weather_basis().await.map_err(|e| {
            let error = format!("Wetter wird nicht gespeichert, die Umstellung der Ablage scheitert: {}", e.message);
            self.env.log("forecast_schema_error", json!({ "step": "weather_basis", "error": error }));
            DbError::msg(error)
        })
    }

    /// Tabellen des Nebelmodus und des pvnode-Wetters (nur 1.1, getrennt vom Node-Schema).
    pub async fn ensure_fog_schema(&self) -> DbResult<()> {
        self.pool()?.batch(crate::fog_guard::FOG_SCHEMA_SQL).await
    }

    /// Ersten Start mit 1.1.1 merken: Erst ab hier enthält `load_power_w_ex_managed` genau das, was DVhub selbst plant (A-P13-50).
    /// Ein Zeitpunkt in der Zukunft (Uhr ging vor) wird auf jetzt gesetzt. Eine offensichtlich zu alte Uhrzeit (Gerät ohne
    /// Uhrenbatterie) wird nie gemerkt; bis die Uhr stimmt, gilt die gemessene Last.
    pub async fn mark_load_separation(&self) -> DbResult<()> {
        let pool = self.pool()?;
        pool.batch("CREATE TABLE IF NOT EXISTS load_separation_since (one BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (one), since TIMESTAMPTZ NOT NULL)")
            .await?;
        let now = json!(js::iso((self.env.now)()));
        let sql = "
      INSERT INTO load_separation_since (since)
      SELECT $1::timestamptz WHERE $1::timestamptz > '2026-12-01T00:00:00Z'
      ON CONFLICT (one) DO UPDATE SET since = EXCLUDED.since
      WHERE load_separation_since.since > EXCLUDED.since";
        pool.query(sql, &[now]).await.map(|_| ())
    }

    /// Stand und Abrufzählung von Forecast.Solar ([`crate::forecast_solar`]); `None` = noch nie gespeichert.
    pub async fn forecast_solar_state(&self) -> DbResult<Option<Value>> {
        self.pool()?
            .batch(
                "CREATE TABLE IF NOT EXISTS forecast_solar_state (one BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (one), state TEXT NOT NULL)",
            )
            .await?;
        let r = self.q("SELECT state FROM forecast_solar_state WHERE one", &[]).await?;
        Ok(r.rows.first().and_then(|r| r.get("state")).and_then(Value::as_str).and_then(|s| js::json_parse(s).ok()))
    }

    pub async fn set_forecast_solar_state(&self, state: &Value) -> DbResult<()> {
        let sql = "
      INSERT INTO forecast_solar_state (one, state) VALUES (TRUE, $1)
      ON CONFLICT (one) DO UPDATE SET state = EXCLUDED.state";
        self.q(sql, &[json!(js::stringify(state))]).await.map(|_| ())
    }

    /// `isReady()`.
    pub fn is_ready(&self) -> bool {
        self.pool.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_some()
    }

    /// `close()`.
    pub fn close(&self) {
        *self.pool.write().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// `query(sql, params)`.
    pub async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        self.q(sql, params).await
    }

    /// `insertWeather(row)`.
    pub async fn insert_weather(&self, row: &Value) -> DbResult<Rows> {
        let sql = "
      INSERT INTO weather_forecasts (provider, ts_utc, ghi_wm2, dni_wm2, dhi_wm2, temperature_c, wind_speed_ms, cloud_cover_pct, visibility_m, humidity_pct)
      VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
      ON CONFLICT (provider, ts_utc) DO UPDATE SET
        ghi_wm2 = COALESCE(EXCLUDED.ghi_wm2, weather_forecasts.ghi_wm2),
        dni_wm2 = CASE WHEN EXCLUDED.ghi_wm2 IS NULL THEN COALESCE(EXCLUDED.dni_wm2, weather_forecasts.dni_wm2) ELSE EXCLUDED.dni_wm2 END,
        dhi_wm2 = CASE WHEN EXCLUDED.ghi_wm2 IS NULL THEN COALESCE(EXCLUDED.dhi_wm2, weather_forecasts.dhi_wm2) ELSE EXCLUDED.dhi_wm2 END,
        temperature_c = EXCLUDED.temperature_c, wind_speed_ms = EXCLUDED.wind_speed_ms,
        cloud_cover_pct = EXCLUDED.cloud_cover_pct, visibility_m = EXCLUDED.visibility_m,
        humidity_pct = EXCLUDED.humidity_pct, fetched_at = NOW()
    ";
        let provider = row.get("provider").filter(|v| js::truthy(Some(v))).cloned().unwrap_or_else(|| json!("open_meteo"));
        let mut p = vec![provider, nn(row.get("ts_utc"))];
        for k in ["ghi_wm2", "dni_wm2", "dhi_wm2", "temperature_c", "wind_speed_ms", "cloud_cover_pct", "visibility_m", "humidity_pct"] {
            p.push(or_default(row.get(k), Value::Null));
        }
        self.weather_writable().await?;
        self.q(sql, &p).await
    }

    /// `insertPvForecast(row)`.
    pub async fn insert_pv_forecast(&self, row: &Value) -> DbResult<Rows> {
        let sql = "
      INSERT INTO pv_forecasts (model, ts_utc, power_w, confidence, meta_json)
      VALUES ($1, $2, $3, $4, $5)
      ON CONFLICT (model, ts_utc) DO UPDATE SET
        power_w = EXCLUDED.power_w, confidence = EXCLUDED.confidence,
        meta_json = EXCLUDED.meta_json, fetched_at = NOW()
    ";
        let p = vec![
            nn(row.get("model")),
            nn(row.get("ts_utc")),
            power_or_zero(row.get("power_w")),
            or_default(row.get("confidence"), json!(0.3)),
            or_default(row.get("meta_json"), Value::Null),
        ];
        self.q(sql, &p).await
    }

    /// `insertPvForecastBatch(rows)` (= `writePvForecasts`). Leer → nichts.
    pub async fn insert_pv_forecast_batch(&self, rows: &[Value]) -> DbResult<Option<Rows>> {
        if rows.is_empty() {
            return Ok(None);
        }
        let mut params = Vec::with_capacity(rows.len() * 5);
        for r in rows {
            params.extend([
                nn(r.get("model")),
                nn(r.get("ts_utc")),
                power_or_zero(r.get("power_w")),
                or_default(r.get("confidence"), json!(0.3)),
                or_default(r.get("meta_json"), Value::Null),
            ]);
        }
        let sql = format!(
            "
      INSERT INTO pv_forecasts (model, ts_utc, power_w, confidence, meta_json)
      VALUES {}
      ON CONFLICT (model, ts_utc) DO UPDATE SET
        power_w = EXCLUDED.power_w, confidence = EXCLUDED.confidence,
        meta_json = EXCLUDED.meta_json, fetched_at = NOW()
      -- Eine vergangene Viertelstunde behält, was vorher gesagt war (nicht die nachträgliche Schätzung des Dienstes).
      WHERE pv_forecasts.ts_utc > NOW() - INTERVAL '15 minutes'
    ",
            values_groups(rows.len(), 5)
        );
        let done = self.q(&sql, &params).await?;
        self.drop_finer_rows(rows).await?;
        Ok(Some(done))
    }

    /// Liefert ein Anbieter jetzt ein gröberes Raster (Stunden statt Viertelstunden), bleiben sonst die alten Zwischenwerte
    /// stehen und mischen sich mit den neuen. Gelöscht wird nur zwischen den Zeilen einer Reihe, deren kleinster Abstand über
    /// einer Viertelstunde liegt; die Mischung (`combined`) ist immer viertelstündlich und schreibt auch Teilmengen.
    pub async fn drop_finer_rows(&self, rows: &[Value]) -> DbResult<()> {
        let mut by_model: std::collections::BTreeMap<String, Vec<i64>> = std::collections::BTreeMap::new();
        for r in rows {
            if let Some((model, t)) = r.get("model").and_then(Value::as_str).zip(js::ts_of(r.get("ts_utc"))) {
                by_model.entry(model.to_string()).or_default().push(t);
            }
        }
        let (mut groups, mut params) = (Vec::new(), Vec::new());
        for (model, mut times) in by_model {
            times.sort_unstable();
            times.dedup();
            let Some(step) = times.windows(2).map(|w| w[1] - w[0]).min() else { continue };
            if model == "combined" || step <= 900_000 {
                continue;
            }
            let step = step.min(3_600_000);
            for (i, t) in times.iter().enumerate() {
                let end = times.get(i + 1).copied().unwrap_or(t + step).min(t + step);
                let n = params.len();
                groups.push(format!("(${}::text, ${}::text::timestamptz, ${}::text::timestamptz)", n + 1, n + 2, n + 3));
                params.extend([json!(model), json!(js::iso(*t)), json!(js::iso(end))]);
            }
        }
        if groups.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "DELETE FROM pv_forecasts p USING (VALUES {}) v(model, a, b) WHERE p.model = v.model AND p.ts_utc > v.a AND p.ts_utc < v.b",
            groups.join(", ")
        );
        self.q(&sql, &params).await.map(|_| ())
    }

    /// `insertLoadForecast(row)`.
    pub async fn insert_load_forecast(&self, row: &Value) -> DbResult<Rows> {
        let sql = "
      INSERT INTO load_forecasts (model, ts_utc, power_w, confidence, meta_json)
      VALUES ($1, $2, $3, $4, $5)
      ON CONFLICT (model, ts_utc) DO UPDATE SET
        power_w = EXCLUDED.power_w, confidence = EXCLUDED.confidence,
        meta_json = EXCLUDED.meta_json, fetched_at = NOW()
    ";
        let model = row.get("model").filter(|v| js::truthy(Some(v))).cloned().unwrap_or_else(|| json!("sql_weekday"));
        let p = vec![
            model,
            nn(row.get("ts_utc")),
            power_or_zero(row.get("power_w")),
            or_default(row.get("confidence"), json!(0.3)),
            or_default(row.get("meta_json"), Value::Null),
        ];
        self.q(sql, &p).await
    }

    /// `insertAccuracy(row)`.
    pub async fn insert_accuracy(&self, row: &Value) -> DbResult<Rows> {
        let sql = "
      INSERT INTO forecast_accuracy (forecast_type, model, evaluation_date, mae, rmse, mape, sample_count, confidence_score, meta_json)
      VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
      ON CONFLICT (forecast_type, model, evaluation_date) DO UPDATE SET
        mae = EXCLUDED.mae, rmse = EXCLUDED.rmse, mape = EXCLUDED.mape,
        sample_count = EXCLUDED.sample_count, confidence_score = EXCLUDED.confidence_score,
        meta_json = EXCLUDED.meta_json
    ";
        let mut p = vec![nn(row.get("forecast_type")), nn(row.get("model")), nn(row.get("evaluation_date"))];
        for k in ["mae", "rmse", "mape", "sample_count", "confidence_score", "meta_json"] {
            p.push(or_default(row.get(k), Value::Null));
        }
        self.q(sql, &p).await
    }

    /// `getLatestWeather({start, end, provider})`: je Zeitpunkt eine Zeile (bevorzugt der eingestellte bzw.
    /// angefragte Anbieter, dann Open-Meteo).
    pub async fn get_latest_weather(&self, start: &Value, end: &Value, provider: Option<&str>) -> DbResult<Vec<Value>> {
        let sql = "
      SELECT * FROM weather_forecasts
      WHERE ts_utc >= $1 AND ts_utc <= $2
      ORDER BY ts_utc ASC, fetched_at DESC
    ";
        let rows: Vec<Value> = self.q(sql, &[start.clone(), end.clone()]).await?.rows.into_iter().map(Value::Object).collect();
        if rows.is_empty() {
            return Ok(rows);
        }
        let mut distinct: Vec<&Value> = Vec::new();
        for r in &rows {
            let p = r.get("provider").unwrap_or(&Value::Null);
            if !distinct.contains(&p) {
                distinct.push(p);
            }
        }
        if distinct.len() <= 1 {
            return Ok(rows);
        }
        let cfg = self.env.cfg();
        let primary = provider.filter(|p| !p.is_empty()).map(str::to_string).unwrap_or_else(|| {
            cfg.pointer("/forecast/weather/provider")
                .filter(|v| js::truthy(Some(v)))
                .map_or_else(|| "open_meteo".to_string(), |v| js::to_js_string(Some(v)))
        });
        let rank = |r: &Value| {
            let p = r.get("provider").and_then(Value::as_str).unwrap_or("");
            if p == primary {
                0
            } else if p == "open_meteo" {
                1
            } else {
                2
            }
        };
        let mut order: Vec<i64> = Vec::new();
        let mut by_ts: std::collections::HashMap<i64, Value> = std::collections::HashMap::new();
        for r in rows {
            let key = js::ts_of(r.get("ts_utc")).unwrap_or(i64::MIN);
            match by_ts.get(&key) {
                Some(prev) if rank(&r) >= rank(prev) => {}
                Some(_) => {
                    by_ts.insert(key, r);
                }
                None => {
                    order.push(key);
                    by_ts.insert(key, r);
                }
            }
        }
        let mut out: Vec<(i64, Value)> = order.into_iter().filter_map(|k| by_ts.remove(&k).map(|v| (k, v))).collect();
        out.sort_by_key(|(k, _)| *k);
        Ok(out.into_iter().map(|(_, v)| v).collect())
    }

    async fn select_range(&self, sql: &str, start: &Value, end: &Value) -> DbResult<Vec<Value>> {
        Ok(self.q(sql, &[start.clone(), end.clone()]).await?.rows.into_iter().map(Value::Object).collect())
    }

    /// `getLatestPvForecast({start, end})`.
    pub async fn get_latest_pv_forecast(&self, start: &Value, end: &Value) -> DbResult<Vec<Value>> {
        self.select_range(
            "
      SELECT * FROM pv_forecasts
      WHERE ts_utc >= $1 AND ts_utc <= $2
      ORDER BY ts_utc ASC
    ",
            start,
            end,
        )
        .await
    }

    /// `getLatestLoadForecast({start, end})`.
    pub async fn get_latest_load_forecast(&self, start: &Value, end: &Value) -> DbResult<Vec<Value>> {
        self.select_range(
            "
      SELECT * FROM load_forecasts
      WHERE ts_utc >= $1 AND ts_utc <= $2
      ORDER BY ts_utc ASC
    ",
            start,
            end,
        )
        .await
    }

    /// `getAccuracyHistory({start, end})`.
    pub async fn get_accuracy_history(&self, start: &Value, end: &Value) -> DbResult<Vec<Value>> {
        self.select_range(
            "
      SELECT * FROM forecast_accuracy
      WHERE evaluation_date >= $1 AND evaluation_date <= $2
      ORDER BY evaluation_date ASC
    ",
            start,
            end,
        )
        .await
    }

    /// `runSmartRetention()`: unter `forecast.retention.minFreeDiskPct` (20 %) freiem Platz Wetter älter als 30 Tage
    /// löschen.
    pub async fn run_smart_retention(&self) -> DbResult<Value> {
        let cfg = self.env.cfg();
        let min_free = match cfg.pointer("/forecast/retention/minFreeDiskPct") {
            Some(v) if !v.is_null() => v.clone(),
            _ => json!(20),
        };
        let Some(free) = (self.free_disk_pct)() else {
            self.env.log("retention_skip", json!({ "reason": "disk_check_failed" }));
            return Ok(json!({ "action": "skip", "reason": "disk_check_failed" }));
        };
        // JS: freePct >= minFree (Vergleich mit Zahl-Umwandlung)
        if free >= js::number(Some(&min_free)) {
            return Ok(json!({ "action": "none", "freePct": js::jnum(free) }));
        }
        let weather = self
            .q(
                "
      DELETE FROM weather_forecasts
      WHERE fetched_at < NOW() - INTERVAL '30 days'
    ",
                &[],
            )
            .await?;
        // Nur 1.1; fehlt die Tabelle noch, ist nichts zu löschen.
        let _ = self.q("DELETE FROM pvnode_weather WHERE ts_utc < NOW() - INTERVAL '30 days'", &[]).await;
        let deleted = json!({ "weather_rows": weather.row_count, "telemetry_rows": 0 });
        self.env.log("retention_compress", json!({ "freePct": js::jnum(free), "minFree": min_free, "deleted": deleted }));
        Ok(json!({ "action": "compressed", "freePct": js::jnum(free), "deleted": deleted }))
    }

    /// `getForecastAccuracyRow(dateStr)`.
    pub async fn get_forecast_accuracy_row(&self, date: &str) -> DbResult<Option<Value>> {
        let r = self.q("SELECT * FROM forecast_accuracy WHERE evaluation_date = $1 ORDER BY id DESC LIMIT 1", &[json!(date)]).await?;
        Ok(r.rows.into_iter().next().map(Value::Object))
    }

    /// `getLatestAccuracyRow()`.
    pub async fn get_latest_accuracy_row(&self) -> DbResult<Option<Value>> {
        let r = self.q("SELECT * FROM forecast_accuracy ORDER BY evaluation_date DESC, id DESC LIMIT 1", &[]).await?;
        Ok(r.rows.into_iter().next().map(Value::Object))
    }

    /// `upsertNowcastAccuracy(nc)`.
    pub async fn upsert_nowcast_accuracy(&self, nc: &Value) -> DbResult<()> {
        let provider = nc.get("provider").filter(|v| js::truthy(Some(v))).cloned().unwrap_or_else(|| json!("pvnode"));
        let mut p = vec![provider, nn(nc.get("date"))];
        for k in ["sampleCount", "maeDayahead", "maeNowcast", "meanRevision", "absRevision", "improvementPct", "meanHorizonMin"] {
            p.push(or_default(nc.get(k), Value::Null));
        }
        self.q(
            "
      INSERT INTO forecast_nowcast_accuracy
        (provider, evaluation_date, sample_count, mae_dayahead, mae_nowcast,
         mean_revision, abs_revision, improvement_pct, mean_horizon_min, computed_at)
      VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NOW())
      ON CONFLICT (provider, evaluation_date) DO UPDATE SET
        sample_count = EXCLUDED.sample_count,
        mae_dayahead = EXCLUDED.mae_dayahead,
        mae_nowcast = EXCLUDED.mae_nowcast,
        mean_revision = EXCLUDED.mean_revision,
        abs_revision = EXCLUDED.abs_revision,
        improvement_pct = EXCLUDED.improvement_pct,
        mean_horizon_min = EXCLUDED.mean_horizon_min,
        computed_at = NOW()
    ",
            &p,
        )
        .await
        .map(|_| ())
    }

    /// `getNowcastAccuracyHistory(days)` (1…365, Vorgabe 30).
    pub async fn get_nowcast_accuracy_history(&self, days: Option<&Value>) -> DbResult<Vec<Value>> {
        let d = js::number(days);
        let n = (if d.is_nan() || d == 0.0 { 30.0 } else { d }).clamp(1.0, 365.0);
        let r = self
            .q(
                "SELECT * FROM forecast_nowcast_accuracy WHERE provider = 'pvnode'
       ORDER BY evaluation_date DESC LIMIT $1",
                &[js::jnum(n)],
            )
            .await?;
        Ok(r.rows.into_iter().map(Value::Object).collect())
    }

    fn slot_text(v: Option<&Value>) -> String {
        match v {
            Some(Value::String(s)) => s.clone(),
            other => js::ts_of(other).map(js::iso).unwrap_or_else(|| "Invalid Date".into()),
        }
    }

    /// `insertSnapshot(row)`.
    pub async fn insert_snapshot(&self, row: &Value) -> DbResult<Rows> {
        let today = js::iso(self.env.now())[..10].to_string();
        let slot = Self::slot_text(row.get("slot_utc"));
        let forecast_date = or_default(row.get("forecast_date"), json!(today));
        let target = or_default(row.get("target_date"), json!(slot.chars().take(10).collect::<String>()));
        self.q(
            "
      INSERT INTO forecast_snapshots (forecast_date, target_date, slot_utc, layer, power_w)
      VALUES ($1, $2, $3, $4, $5)
      ON CONFLICT (target_date, slot_utc, layer) DO UPDATE SET
        power_w = EXCLUDED.power_w,
        forecast_date = EXCLUDED.forecast_date,
        fetched_at = NOW()
    ",
            &[forecast_date, target, json!(slot), nn(row.get("layer")), nn(row.get("power_w"))],
        )
        .await
    }

    /// `insertSnapshotBatch(rows)`.
    pub async fn insert_snapshot_batch(&self, rows: &[Value]) -> DbResult<Option<Rows>> {
        if rows.is_empty() {
            return Ok(None);
        }
        let today = js::iso(self.env.now())[..10].to_string();
        let mut params = Vec::with_capacity(rows.len() * 5);
        for r in rows {
            let slot = Self::slot_text(r.get("slot_utc"));
            let forecast_date = or_default(r.get("forecast_date"), json!(today));
            let target = or_default(r.get("target_date"), json!(slot.chars().take(10).collect::<String>()));
            params.extend([forecast_date, target, json!(slot), nn(r.get("layer")), nn(r.get("power_w"))]);
        }
        let sql = format!(
            "
      INSERT INTO forecast_snapshots (forecast_date, target_date, slot_utc, layer, power_w)
      VALUES {}
      ON CONFLICT (target_date, slot_utc, layer) DO UPDATE SET
        power_w = EXCLUDED.power_w,
        forecast_date = EXCLUDED.forecast_date,
        fetched_at = NOW()
    ",
            values_groups(rows.len(), 5)
        );
        self.q(&sql, &params).await.map(Some)
    }

    /// `incrementPvnodeQuota(n)`.
    pub async fn increment_pvnode_quota(&self, n: f64) -> DbResult<()> {
        self.q(
            "
      INSERT INTO pvnode_quota (month_utc, calls_used, last_updated)
      VALUES ($1, $2, NOW())
      ON CONFLICT (month_utc) DO UPDATE SET
        calls_used = pvnode_quota.calls_used + EXCLUDED.calls_used,
        last_updated = NOW()
    ",
            &[json!(month_key(self.env.now())), js::jnum(n)],
        )
        .await
        .map(|_| ())
    }

    /// `getPvnodeQuotaUsed()`.
    pub async fn get_pvnode_quota_used(&self) -> DbResult<Value> {
        let r = self.q("SELECT calls_used FROM pvnode_quota WHERE month_utc = $1", &[json!(month_key(self.env.now()))]).await?;
        Ok(r.rows.first().and_then(|x| x.get("calls_used")).filter(|v| !v.is_null()).cloned().unwrap_or(json!(0)))
    }

    /// `insertObservedWeatherBatch(rows)` in Teilen zu 5000 Zeilen.
    pub async fn insert_observed_weather_batch(&self, rows: &[Value]) -> DbResult<Value> {
        let mut written = 0usize;
        if !rows.is_empty() {
            self.weather_writable().await?;
        }
        for chunk in rows.chunks(5000) {
            let mut params = Vec::with_capacity(chunk.len() * 5);
            for r in chunk {
                params.extend([
                    nn(r.get("source")),
                    nn(r.get("ts_utc")),
                    or_default(r.get("ghi_wm2"), Value::Null),
                    or_default(r.get("temperature_c"), Value::Null),
                    or_default(r.get("resolution_seconds"), Value::Null),
                ]);
            }
            let sql = format!(
                "
        INSERT INTO weather_observed (source, ts_utc, ghi_wm2, temperature_c, resolution_seconds)
        VALUES {}
        ON CONFLICT (source, ts_utc) DO UPDATE SET
          ghi_wm2 = COALESCE(EXCLUDED.ghi_wm2, weather_observed.ghi_wm2), temperature_c = EXCLUDED.temperature_c,
          resolution_seconds = EXCLUDED.resolution_seconds, observed_at = NOW()
      ",
                values_groups(chunk.len(), 5)
            );
            self.q(&sql, &params).await?;
            written += chunk.len();
        }
        Ok(json!({ "written": written }))
    }

    /// `getObservedWeather({start, end, source})`.
    pub async fn get_observed_weather(&self, start: &Value, end: &Value, source: Option<&str>) -> DbResult<Vec<Value>> {
        let mut cond = vec!["ts_utc >= $1".to_string(), "ts_utc <= $2".to_string()];
        let mut params = vec![start.clone(), end.clone()];
        if let Some(s) = source.filter(|s| !s.is_empty()) {
            params.push(json!(s));
            cond.push(format!("source = ${}", params.len()));
        }
        let sql = format!(
            "
      SELECT source, ts_utc, ghi_wm2, temperature_c, resolution_seconds
      FROM weather_observed WHERE {} ORDER BY ts_utc ASC
    ",
            cond.join(" AND ")
        );
        Ok(self.q(&sql, &params).await?.rows.into_iter().map(Value::Object).collect())
    }

    /// `getObservedGhiCoverage()`.
    pub async fn get_observed_ghi_coverage(&self) -> DbResult<Vec<Value>> {
        let sql = "
      SELECT source, MIN(ts_utc) AS min_ts, MAX(ts_utc) AS max_ts,
             COUNT(*)::int AS n, COUNT(ghi_wm2)::int AS n_ghi
      FROM weather_observed GROUP BY source ORDER BY source
    ";
        Ok(self.q(sql, &[]).await?.rows.into_iter().map(Value::Object).collect())
    }

    /// `upsertCalibrationBins(rows)` (Tabelle `pv_calibration`, ersetzt je Feld/Monat/Höhenband).
    pub async fn upsert_calibration_bins(&self, rows: &[Value]) -> DbResult<Value> {
        if rows.is_empty() {
            return Ok(json!({ "written": 0 }));
        }
        let mut params = Vec::with_capacity(rows.len() * 10);
        for r in rows {
            params.extend([
                nn(r.get("array_id")),
                nn(r.get("month")),
                nn(r.get("elev_band")),
                or_default(r.get("slope"), Value::Null),
                or_default(r.get("sample_count"), json!(0)),
                json!(js::truthy(r.get("trusted"))),
                or_default(r.get("p_ac_rated"), Value::Null),
                or_default(r.get("inputs_hash"), Value::Null),
                or_default(r.get("computed_from"), Value::Null),
                or_default(r.get("computed_to"), Value::Null),
            ]);
        }
        let sql = format!(
            "
      INSERT INTO pv_calibration (array_id, month, elev_band, slope, sample_count, trusted, p_ac_rated, inputs_hash, computed_from, computed_to)
      VALUES {}
      ON CONFLICT (array_id, month, elev_band) DO UPDATE SET
        slope = EXCLUDED.slope, sample_count = EXCLUDED.sample_count, trusted = EXCLUDED.trusted,
        p_ac_rated = EXCLUDED.p_ac_rated, inputs_hash = EXCLUDED.inputs_hash,
        computed_from = EXCLUDED.computed_from, computed_to = EXCLUDED.computed_to, updated_at = NOW()
    ",
            values_groups(rows.len(), 10)
        );
        self.q(&sql, &params).await?;
        Ok(json!({ "written": rows.len() }))
    }

    /// `getCalibrationBins(arrayId)`.
    pub async fn get_calibration_bins(&self, array_id: Option<&str>) -> DbResult<Vec<Value>> {
        let r = match array_id.filter(|a| !a.is_empty()) {
            Some(a) => self.q("SELECT * FROM pv_calibration WHERE array_id = $1 ORDER BY month, elev_band", &[json!(a)]).await?,
            None => self.q("SELECT * FROM pv_calibration ORDER BY array_id, month, elev_band", &[]).await?,
        };
        Ok(r.rows.into_iter().map(Value::Object).collect())
    }
}

/// Zeile in Node-Form (für Antworten wie `{rowCount, rows}`).
pub fn rows_json(r: &Rows) -> Value {
    json!({ "rowCount": r.row_count, "rows": r.rows.iter().cloned().map(Value::Object).collect::<Vec<_>>() })
}

/// Leere Zeile (Hilfe für Tests).
pub fn empty_row() -> Map<String, Value> {
    Map::new()
}

/// Wer PV-Prognosen schreiben kann (Node `store.writePvForecasts`, `store.isReady`).
#[async_trait::async_trait]
pub trait PvForecastWriter: Send + Sync {
    fn is_ready(&self) -> bool {
        true
    }
    async fn write_pv_forecasts(&self, rows: &[Value]) -> Result<(), String>;
}

#[async_trait::async_trait]
impl PvForecastWriter for ForecastStore {
    fn is_ready(&self) -> bool {
        ForecastStore::is_ready(self)
    }
    async fn write_pv_forecasts(&self, rows: &[Value]) -> Result<(), String> {
        self.insert_pv_forecast_batch(rows).await.map(|_| ()).map_err(|e| e.message)
    }
}

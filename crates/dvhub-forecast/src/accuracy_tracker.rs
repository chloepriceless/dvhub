//! Prognose-Genauigkeit (Node `services/forecast/accuracy-tracker.js`): MAE/RMSE/Konfidenz, Abgleich Prognose ↔
//! Ist (15-min-Slots), Ausschluss von Offline-Lücken und Negativpreis-Slots (Abregelung), tägliche Auswertung um
//! 02:00 Ortszeit (je Anbieter, gleitende 7 Tage, pvnode-Nowcast).

use crate::env::Env;
use crate::forecast_store::ForecastStore;
use crate::house_load::HouseLoad;
use crate::js;
use crate::tz;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// Ist-Leistung aus `energy_slots_15m` (kWh-Slots × 4000 = W).
pub const ACTUAL_POWER_W_SQL: &str = "CASE WHEN unit = 'kWh' THEN value_num * 4000 ELSE value_num END";

/// Anbieter der Tagesauswertung (Reihenfolge wie Node).
pub const PROVIDERS: [&str; 8] = ["pvnode", "solcast", "pvlib", "vrm", "forecast_solar", "open_meteo", "merged", "ml"];

/// `computeMAE` (leer oder ungleich lang → `None`).
pub fn compute_mae(f: &[f64], a: &[f64]) -> Option<f64> {
    if f.is_empty() || f.len() != a.len() {
        return None;
    }
    Some(f.iter().zip(a).fold(0.0, |s, (x, y)| s + (x - y).abs()) / f.len() as f64)
}

/// `computeRMSE`.
pub fn compute_rmse(f: &[f64], a: &[f64]) -> Option<f64> {
    if f.is_empty() || f.len() != a.len() {
        return None;
    }
    Some((f.iter().zip(a).fold(0.0, |s, (x, y)| s + (x - y).powi(2)) / f.len() as f64).sqrt())
}

/// Ergebnis `computeNowcastComparison`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NowcastCmp {
    pub sample_count: usize,
    pub mae_dayahead: Option<f64>,
    pub mae_nowcast: Option<f64>,
    pub mean_revision: Option<f64>,
    pub abs_revision: Option<f64>,
    pub improvement_pct: Option<f64>,
}

impl NowcastCmp {
    pub fn fill(&self, m: &mut Map<String, Value>) {
        m.insert("sampleCount".into(), json!(self.sample_count));
        m.insert("maeDayahead".into(), js::jopt(self.mae_dayahead));
        m.insert("maeNowcast".into(), js::jopt(self.mae_nowcast));
        m.insert("meanRevision".into(), js::jopt(self.mean_revision));
        m.insert("absRevision".into(), js::jopt(self.abs_revision));
        m.insert("improvementPct".into(), js::jopt(self.improvement_pct));
    }
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        self.fill(&mut m);
        Value::Object(m)
    }
}

/// `computeNowcastComparison(dayahead, nowcast, actual)`.
pub fn compute_nowcast_comparison(da: &[f64], nc: &[f64], act: &[f64]) -> NowcastCmp {
    let n = act.len();
    if n == 0 || da.len() != n || nc.len() != n {
        return NowcastCmp::default();
    }
    let (mut sa, mut sn, mut sr, mut sar) = (0.0, 0.0, 0.0, 0.0);
    for i in 0..n {
        sa += (da[i] - act[i]).abs();
        sn += (nc[i] - act[i]).abs();
        sr += nc[i] - da[i];
        sar += (nc[i] - da[i]).abs();
    }
    let nf = n as f64;
    let (mda, mnc) = (sa / nf, sn / nf);
    NowcastCmp {
        sample_count: n,
        mae_dayahead: Some(mda),
        mae_nowcast: Some(mnc),
        mean_revision: Some(sr / nf),
        abs_revision: Some(sar / nf),
        improvement_pct: (mda > 0.0).then(|| (mda - mnc) / mda * 100.0),
    }
}

/// `computeConfidenceFromMAE(mae, meanActual)`: `None` = keine endliche Zahl (Node `Number.isFinite`).
pub fn compute_confidence_from_mae(mae: Option<f64>, mean_actual: Option<f64>) -> f64 {
    let (Some(mae), Some(mean)) = (mae.filter(|x| x.is_finite()), mean_actual.filter(|x| x.is_finite())) else {
        return 0.3;
    };
    if mean == 0.0 {
        return 0.3;
    }
    let raw = 1.0 - mae / mean;
    0.3f64.max(1.0f64.min(dvhub_types::js::math_round(raw * 100.0) / 100.0))
}

/// `new Date(x).toISOString()`; ungültig → `RangeError: Invalid time value`.
pub fn iso_key(v: Option<&Value>) -> Result<String, String> {
    js::ts_of(v).map(js::iso).ok_or_else(|| "Invalid time value".to_string())
}

/// `matchForecastToActuals(forecast, actuals)` → `[{ts_utc, forecasted, actual}]`.
pub fn match_forecast_to_actuals(forecast: &[Value], actuals: &[Value]) -> Result<Vec<Value>, String> {
    let mut map: HashMap<String, f64> = HashMap::new();
    for a in actuals {
        map.insert(iso_key(a.get("ts_utc"))?, js::number(a.get("value_num")));
    }
    let mut out = Vec::new();
    for f in forecast {
        let key = iso_key(f.get("ts_utc"))?;
        if let Some(actual) = map.get(&key) {
            out.push(json!({ "ts_utc": key, "forecasted": js::jnum(js::number(f.get("power_w"))), "actual": js::jnum(*actual) }));
        }
    }
    Ok(out)
}

fn strict_zero(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Number(n)) if n.as_f64() == Some(0.0))
}

/// `filterOfflineGaps(matched)`: Läufe von ≥ 4 Slots mit Ist 0 und Prognose > 100 W fallen weg (Anlage aus).
pub fn filter_offline_gaps(matched: &[Value]) -> Vec<Value> {
    let mut kept = Vec::new();
    let mut run_start: Option<usize> = None;
    for (i, m) in matched.iter().enumerate() {
        let offline = strict_zero(m.get("actual")) && js::number(m.get("forecasted")) > 100.0;
        if offline {
            run_start.get_or_insert(i);
            continue;
        }
        if let Some(rs) = run_start.take()
            && i - rs < 4
        {
            kept.extend_from_slice(&matched[rs..i]);
        }
        kept.push(m.clone());
    }
    if let Some(rs) = run_start
        && matched.len() - rs < 4
    {
        kept.extend_from_slice(&matched[rs..]);
    }
    kept
}

/// `filterNegativePriceSlots(matched, negPriceSet)`: Slots mit negativem Preis fallen weg.
pub fn filter_negative_price_slots(matched: &[Value], neg: Option<&HashSet<String>>) -> Result<Vec<Value>, String> {
    if matched.is_empty() {
        return Ok(Vec::new());
    }
    let Some(neg) = neg.filter(|s| !s.is_empty()) else { return Ok(matched.to_vec()) };
    let mut out = Vec::new();
    for m in matched {
        if !neg.contains(&iso_key(m.get("ts_utc"))?) {
            out.push(m.clone());
        }
    }
    Ok(out)
}

fn nums(v: &[Value], key: &str) -> Vec<f64> {
    v.iter().map(|m| js::number(m.get(key))).collect()
}

/// Tägliche Auswertung.
pub struct AccuracyTracker {
    env: Env,
    store: Arc<ForecastStore>,
    /// `ctx.db` gesetzt?
    has_db: Arc<dyn Fn() -> bool + Send + Sync>,
    /// `state.forecast[type].confidence = c` (nur wenn es den Zweig gibt).
    set_confidence: Arc<dyn Fn(&str, f64) + Send + Sync>,
    /// Zone für „gestern“ und 02:00 (Node: Ortszeit des Prozesses).
    pub tz: String,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl AccuracyTracker {
    pub fn new(
        env: Env,
        store: Arc<ForecastStore>,
        has_db: Arc<dyn Fn() -> bool + Send + Sync>,
        set_confidence: Arc<dyn Fn(&str, f64) + Send + Sync>,
    ) -> Self {
        Self { env, store, has_db, set_confidence, tz: tz::process_tz(), task: Mutex::new(None) }
    }

    /// `getYesterdayRange()`: gestern 00:00 Ortszeit bis heute 00:00; `dateStr` = UTC-Datum des Beginns (Node
    /// schneidet `toISOString()` – in Berlin also der Vortag von „gestern“, wörtlich übernommen).
    pub fn yesterday_range(&self) -> (String, String, String) {
        let now = self.env.now();
        let y = tz::set_local_hms(tz::add_local_days(now, &self.tz, -1), &self.tz, 0, 0, 0, 0);
        let end = tz::add_local_days(y, &self.tz, 1);
        let start = js::iso(y);
        (start.clone(), js::iso(end), start[..10].to_string())
    }

    async fn load_negative_price_slots(&self, start: &str, end: &str) -> HashSet<String> {
        let mut set = HashSet::new();
        match self
            .store
            .query(
                "
        SELECT ts_utc FROM timeseries_samples
        WHERE series_key = 'price_ct_kwh' AND value_num < 0
          AND ts_utc >= $1 AND ts_utc < $2
      ",
                &[json!(start), json!(end)],
            )
            .await
        {
            Ok(r) => {
                for row in &r.rows {
                    if let Ok(k) = iso_key(row.get("ts_utc")) {
                        set.insert(k);
                    }
                }
                if !set.is_empty() {
                    self.env.log("accuracy_negprice_excluded", json!({ "slots": set.len() }));
                }
            }
            Err(e) => self.env.log("accuracy_negprice_query_error", json!({ "error": e.message })),
        }
        set
    }

    /// `evaluateAccuracy(forecastType)` (`pv` oder `load`) für gestern.
    pub async fn evaluate_accuracy(&self, forecast_type: &str) {
        if !(self.has_db)() {
            return;
        }
        let (start, end, date) = self.yesterday_range();
        if let Err(e) = self.evaluate_inner(forecast_type, &start, &end, &date).await {
            self.env.log("accuracy_error", json!({ "forecastType": forecast_type, "error": e }));
        }
    }

    async fn evaluate_inner(&self, ft: &str, start: &str, end: &str, date: &str) -> Result<(), String> {
        let (s, e) = (json!(start), json!(end));
        let rows =
            if ft == "pv" { self.store.get_latest_pv_forecast(&s, &e).await } else { self.store.get_latest_load_forecast(&s, &e).await }
                .map_err(|e| e.message)?;
        if rows.is_empty() {
            self.env.log("accuracy_skip", json!({ "forecastType": ft, "reason": "no_forecast_data", "date": date }));
            return Ok(());
        }
        let actual = if ft == "pv" {
            let sql = format!(
                "
        SELECT slot_start_utc AS ts_utc, {ACTUAL_POWER_W_SQL} AS value_num
        FROM energy_slots_15m
        WHERE series_key = $1
          AND source_kind IN ('vrm_import', 'local_live')
          AND slot_start_utc >= $2
          AND slot_start_utc < $3
        ORDER BY slot_start_utc ASC
      "
            );
            self.store.query(&sql, &[json!("pv_total_w"), s.clone(), e.clone()]).await
        } else {
            // Dieselbe Hauslast wie die Prognose: ohne Lasten, die DVhub plant (A-P13-54).
            let load = HouseLoad::for_config(&self.env.cfg());
            if load != HouseLoad::Measured
                && let Err(e) = self.store.mark_load_separation().await
            {
                self.env.log("load_separation_mark_error", json!({ "error": e.message }));
            }
            let house = load.sql("$3::timestamptz", "$1::timestamptz", "$2::timestamptz");
            // Alle drei Werte in jeder Form der Abfrage binden.
            let sql = format!(
                "
        SELECT slot_start_utc AS ts_utc, value_num * 4000 AS value_num
        FROM ({house}) l
        WHERE $3::timestamptz IS NOT NULL
        ORDER BY slot_start_utc ASC
      "
            );
            self.store.query(&sql, &[s.clone(), e.clone(), json!(js::iso(self.env.now()))]).await
        }
        .map_err(|e| e.message)?;
        let actuals: Vec<Value> = actual.rows.into_iter().map(Value::Object).collect();
        if actuals.is_empty() {
            self.env.log("accuracy_skip", json!({ "forecastType": ft, "reason": "no_actual_data", "date": date }));
            return Ok(());
        }
        let mut matched = match_forecast_to_actuals(&rows, &actuals)?;
        if ft == "pv" {
            let neg = self.load_negative_price_slots(start, end).await;
            matched = filter_negative_price_slots(&matched, Some(&neg))?;
        }
        if matched.is_empty() {
            self.env.log("accuracy_skip", json!({ "forecastType": ft, "reason": "no_matched_pairs", "date": date }));
            return Ok(());
        }
        let (f, a) = (nums(&matched, "forecasted"), nums(&matched, "actual"));
        let mae = compute_mae(&f, &a);
        let rmse = compute_rmse(&f, &a);
        let mean = a.iter().sum::<f64>() / a.len() as f64;
        let confidence = compute_confidence_from_mae(mae, Some(mean));
        let model = if ft == "pv" {
            rows[0].get("model").filter(|v| js::truthy(Some(v))).cloned().unwrap_or_else(|| json!("solcast"))
        } else {
            json!("sql_weekday")
        };
        self.store
            .insert_accuracy(&json!({
                "forecast_type": ft, "model": model, "evaluation_date": date,
                "mae": js::jopt(mae), "rmse": js::jopt(rmse), "sample_count": matched.len(), "confidence_score": js::jnum(confidence),
            }))
            .await
            .map_err(|e| e.message)?;
        (self.set_confidence)(ft, confidence);
        let r2 = |x: Option<f64>| js::jopt(x.map(|v| dvhub_types::js::math_round(v * 100.0) / 100.0));
        self.env.log(
            "accuracy_evaluated",
            json!({ "forecastType": ft, "model": model, "date": date, "mae": r2(mae), "rmse": r2(rmse),
                    "confidence": js::jnum(confidence), "pairs": matched.len() }),
        );
        Ok(())
    }

    fn day_range(date: &str) -> (String, String) {
        let s = js::date_parse_tag_ueberlauf(&format!("{date}T00:00:00.000Z"));
        match s {
            Some(ms) => (js::iso(ms), js::iso(ms + 86_400_000)),
            None => ("Invalid Date".into(), "Invalid Date".into()),
        }
    }

    fn empty_daily() -> Map<String, Value> {
        ["pvnode", "solcast", "pvlib", "vrm", "forecast_solar", "open_meteo", "merged", "ml"]
            .iter()
            .map(|p| (format!("mae_daily_{p}"), Value::Null))
            .collect()
    }

    async fn pv_actuals(&self, start: &str, end: &str, ordered: bool) -> Result<Vec<Value>, String> {
        let order = if ordered { "\n        ORDER BY slot_start_utc" } else { "" };
        let sql = format!(
            "
        SELECT slot_start_utc AS ts_utc, {ACTUAL_POWER_W_SQL} AS value_num
        FROM energy_slots_15m
        WHERE series_key = 'pv_total_w'
          AND source_kind IN ('local_live','vrm_import','live')
          AND slot_start_utc >= $1
          AND slot_start_utc < $2{order}
      "
        );
        let r = self.store.query(&sql, &[json!(start), json!(end)]).await.map_err(|e| e.message)?;
        Ok(r.rows.into_iter().map(Value::Object).collect())
    }

    /// `evaluatePerProvider(dateStr)` → `{mae_daily_<anbieter>: Zahl|null}`.
    pub async fn evaluate_per_provider(&self, date: &str) -> Result<Map<String, Value>, String> {
        let mut result = Self::empty_daily();
        let (start, end) = Self::day_range(date);
        let actuals = match self.pv_actuals(&start, &end, true).await {
            Ok(a) => a
                .into_iter()
                .map(|r| json!({ "ts_utc": r.get("ts_utc").cloned().unwrap_or(Value::Null), "value_num": r.get("value_num").cloned().unwrap_or(Value::Null) }))
                .collect::<Vec<_>>(),
            Err(e) => {
                self.env.log("accuracy_actuals_query_error", json!({ "dateStr": date, "error": e }));
                // (abweichend von Node): ein Abfragefehler ist kein „kein Wert“ – sonst überschreibt
                // der anschließende UPSERT vorhandene Tageswerte mit NULL.
                return Err(e);
            }
        };
        if actuals.is_empty() {
            self.env.log("accuracy_skip", json!({ "reason": "no_actual_data", "date": date }));
            return Ok(result);
        }
        let neg = self.load_negative_price_slots(&start, &end).await;
        for p in PROVIDERS {
            let fc = match self
                .store
                .query(
                    "
          SELECT slot_utc AS ts_utc, power_w
          FROM forecast_snapshots
          WHERE target_date = $1 AND layer = $2
          ORDER BY slot_utc
        ",
                    &[json!(date), json!(p)],
                )
                .await
            {
                Ok(r) => r.rows.into_iter().map(Value::Object).collect::<Vec<_>>(),
                Err(e) => {
                    self.env.log("accuracy_forecast_query_error", json!({ "dateStr": date, "provider": p, "error": e.message }));
                    return Err(e.message);
                }
            };
            if fc.is_empty() {
                continue;
            }
            // Node: ungültige Zeiten werfen hier ohne eigenes try (→ `accuracy_per_provider_error`).
            let m = match_forecast_to_actuals(&fc, &actuals)?;
            let m = filter_offline_gaps(&m);
            let m = filter_negative_price_slots(&m, Some(&neg))?;
            if m.is_empty() {
                continue;
            }
            result.insert(format!("mae_daily_{p}"), js::jopt(compute_mae(&nums(&m, "forecasted"), &nums(&m, "actual"))));
        }
        Ok(result)
    }

    /// `computeRolling7dMae(dateStr)`.
    pub async fn compute_rolling_7d_mae(&self, date: &str) {
        if let Err(e) = self.store.query(ROLLING_7D_SQL, &[json!(date)]).await {
            self.env.log("accuracy_rolling_7d_error", json!({ "dateStr": date, "error": e.message }));
        }
    }

    /// `evaluatePvnodeNowcast(dateStr)`.
    pub async fn evaluate_pvnode_nowcast(&self, date: &str) -> Value {
        let base = |cmp: &NowcastCmp, h: Option<f64>| {
            let mut m = Map::new();
            m.insert("date".into(), json!(date));
            m.insert("provider".into(), json!("pvnode"));
            cmp.fill(&mut m);
            m.insert("meanHorizonMin".into(), js::jopt(h));
            Value::Object(m)
        };
        let (start, end) = Self::day_range(date);
        let r = async {
            let da = self
                .store
                .query(
                    "SELECT slot_utc AS ts_utc, power_w FROM forecast_snapshots WHERE target_date = $1 AND layer = 'pvnode'",
                    &[json!(date)],
                )
                .await
                .map_err(|e| e.message)?;
            // „Nowcast“ = letzter Stand vor Beginn: aus den Vorlauf-Ständen, sonst aus den Zeilen, die vor ihrer
            // Viertelstunde entstanden sind.
            let stands = "SELECT slot_utc AS ts_utc, r0 AS power_w, r0_issued_at AS fetched_at FROM pv_forecast_vintages
                WHERE layer = 'pvnode' AND slot_utc >= $1 AND slot_utc < $2 AND r0 IS NOT NULL";
            let mut now = self.store.query(stands, &[json!(start), json!(end)]).await.unwrap_or_default();
            if now.rows.is_empty() {
                now = self
                    .store
                    .query(
                        "SELECT ts_utc, power_w, fetched_at FROM pv_forecasts WHERE model = 'pvnode' AND ts_utc >= $1 AND ts_utc < $2 AND fetched_at < ts_utc",
                        &[json!(start), json!(end)],
                    )
                    .await
                    .map_err(|e| e.message)?;
            }
            let act = self.pv_actuals(&start, &end, false).await?;
            let mut da_map = HashMap::new();
            for r in &da.rows {
                da_map.insert(iso_key(r.get("ts_utc"))?, js::number(r.get("power_w")));
            }
            let mut now_map = HashMap::new();
            for r in &now.rows {
                now_map.insert(iso_key(r.get("ts_utc"))?, (js::number(r.get("power_w")), r.get("fetched_at").cloned()));
            }
            let neg = self.load_negative_price_slots(&start, &end).await;
            let (mut d, mut n, mut a) = (Vec::new(), Vec::new(), Vec::new());
            let (mut hs, mut hn) = (0.0, 0usize);
            for r in &act {
                let k = iso_key(r.get("ts_utc"))?;
                if neg.contains(&k) {
                    continue;
                }
                let (Some(dv), Some((np, fetched))) = (da_map.get(&k), now_map.get(&k)) else { continue };
                if !dv.is_finite() || !np.is_finite() {
                    continue;
                }
                d.push(*dv);
                n.push(*np);
                a.push(js::number(r.get("value_num")));
                let t = js::ts_of(r.get("ts_utc"));
                let f = js::ts_of(fetched.as_ref());
                if let (Some(t), Some(f)) = (t, f) {
                    let h = (t - f) as f64 / 60000.0;
                    if h >= 0.0 {
                        hs += h;
                        hn += 1;
                    }
                }
            }
            Ok::<_, String>((compute_nowcast_comparison(&d, &n, &a), (hn > 0).then(|| hs / hn as f64)))
        }
        .await;
        match r {
            Ok((cmp, h)) => base(&cmp, h),
            Err(e) => {
                self.env.log("nowcast_track_error", json!({ "dateStr": date, "error": e }));
                base(&NowcastCmp::default(), None)
            }
        }
    }

    /// `evaluateAndWrite(dateStr)`.
    pub async fn evaluate_and_write(&self, date: &str) -> Result<Map<String, Value>, String> {
        let daily = self.evaluate_per_provider(date).await?;
        let g = |p: &str| daily.get(&format!("mae_daily_{p}")).cloned().unwrap_or(Value::Null);
        let params =
            vec![json!(date), g("pvnode"), g("solcast"), g("pvlib"), g("merged"), g("ml"), g("vrm"), g("forecast_solar"), g("open_meteo")];
        if let Err(e) = self.store.query(UPSERT_DAILY_SQL, &params).await {
            self.env.log("accuracy_upsert_error", json!({ "dateStr": date, "error": e.message }));
            return Err(e.message);
        }
        self.compute_rolling_7d_mae(date).await;
        let nc = self.evaluate_pvnode_nowcast(date).await;
        if nc.get("sampleCount").and_then(Value::as_u64).unwrap_or(0) > 0 {
            match self.store.upsert_nowcast_accuracy(&nc).await {
                Ok(()) => self.env.log(
                    "nowcast_track_written",
                    json!({ "dateStr": date, "sampleCount": nc["sampleCount"], "improvementPct": nc["improvementPct"] }),
                ),
                Err(e) => self.env.log("nowcast_track_persist_error", json!({ "dateStr": date, "error": e.message })),
            }
        }
        self.env.log("accuracy_evaluated_per_provider", json!({ "dateStr": date, "daily": daily }));
        Ok(daily)
    }

    /// Ein Tageslauf (pv, load, je Anbieter).
    pub async fn run_daily(&self) {
        self.evaluate_accuracy("pv").await;
        self.evaluate_accuracy("load").await;
        let (_, _, date) = self.yesterday_range();
        if let Err(e) = self.evaluate_and_write(&date).await {
            self.env.log("accuracy_per_provider_error", json!({ "error": e }));
        }
    }

    /// Nächstes 02:00 Ortszeit (heute, sonst morgen).
    pub fn next_0200(&self) -> i64 {
        let now = self.env.now();
        let t = tz::set_local_hms(now, &self.tz, 2, 0, 0, 0);
        if t <= now { tz::add_local_days(t, &self.tz, 1) } else { t }
    }

    /// `start()`: ohne DB nur Protokoll; sonst erster Lauf um 02:00, danach alle 24 h.
    pub fn start(self: &Arc<Self>) {
        if !(self.has_db)() {
            self.env.log("accuracy_tracker_skip", json!({ "reason": "no_db" }));
            return;
        }
        let next = self.next_0200();
        let delay = (next - self.env.now()).max(0) as u64;
        let me = Arc::clone(self);
        let h = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            let mut iv = tokio::time::interval(std::time::Duration::from_millis(86_400_000));
            loop {
                iv.tick().await; // erster Tick sofort = der 02:00-Lauf
                me.run_daily().await;
            }
        });
        if let Some(old) = self.task.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(h) {
            old.abort();
        }
        self.env.log("accuracy_tracker_scheduled", json!({ "nextRunAt": js::iso(next) }));
    }

    /// `close()`.
    pub fn close(&self) {
        if let Some(h) = self.task.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            h.abort();
        }
    }
}

pub const ROLLING_7D_SQL: &str = "
        UPDATE forecast_accuracy SET
          mae_7d_pvnode  = sub.mae_7d_pvnode,
          mae_7d_solcast = sub.mae_7d_solcast,
          mae_7d_pvlib   = sub.mae_7d_pvlib,
          mae_7d_vrm            = sub.mae_7d_vrm,
          mae_7d_forecast_solar = sub.mae_7d_forecast_solar,
          mae_7d_open_meteo     = sub.mae_7d_open_meteo,
          mae_7d_merged  = sub.mae_7d_merged,
          mae_7d_ml      = sub.mae_7d_ml
        FROM (
          SELECT
            AVG(mae_daily_pvnode)  FILTER (WHERE mae_daily_pvnode  IS NOT NULL) AS mae_7d_pvnode,
            AVG(mae_daily_solcast) FILTER (WHERE mae_daily_solcast IS NOT NULL) AS mae_7d_solcast,
            AVG(mae_daily_pvlib)   FILTER (WHERE mae_daily_pvlib   IS NOT NULL) AS mae_7d_pvlib,
            AVG(mae_daily_vrm)            FILTER (WHERE mae_daily_vrm            IS NOT NULL) AS mae_7d_vrm,
            AVG(mae_daily_forecast_solar) FILTER (WHERE mae_daily_forecast_solar IS NOT NULL) AS mae_7d_forecast_solar,
            AVG(mae_daily_open_meteo)     FILTER (WHERE mae_daily_open_meteo     IS NOT NULL) AS mae_7d_open_meteo,
            AVG(mae_daily_merged)  FILTER (WHERE mae_daily_merged  IS NOT NULL) AS mae_7d_merged,
            AVG(mae_daily_ml)      FILTER (WHERE mae_daily_ml      IS NOT NULL) AS mae_7d_ml
          FROM forecast_accuracy
          WHERE evaluation_date BETWEEN $1::date - INTERVAL '6 days' AND $1::date
        ) sub
        WHERE evaluation_date = $1
      ";

pub const UPSERT_DAILY_SQL: &str = "
        INSERT INTO forecast_accuracy (
          forecast_type, model, evaluation_date,
          mae_daily_pvnode, mae_daily_solcast, mae_daily_pvlib, mae_daily_merged, mae_daily_ml,
          mae_daily_vrm, mae_daily_forecast_solar, mae_daily_open_meteo
        ) VALUES ('pv', 'ensemble_daily', $1, $2, $3, $4, $5, $6, $7, $8, $9)
        ON CONFLICT (forecast_type, model, evaluation_date) DO UPDATE SET
          mae_daily_pvnode  = EXCLUDED.mae_daily_pvnode,
          mae_daily_solcast = EXCLUDED.mae_daily_solcast,
          mae_daily_pvlib   = EXCLUDED.mae_daily_pvlib,
          mae_daily_merged  = EXCLUDED.mae_daily_merged,
          mae_daily_ml      = EXCLUDED.mae_daily_ml,
          mae_daily_vrm            = EXCLUDED.mae_daily_vrm,
          mae_daily_forecast_solar = EXCLUDED.mae_daily_forecast_solar,
          mae_daily_open_meteo     = EXCLUDED.mae_daily_open_meteo
      ";

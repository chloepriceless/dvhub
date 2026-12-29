//! Lastprognose (Node `services/forecast/load-forecast.js`): Mittel der letzten 28 Tage je Wochentag und
//! Stunde in Ortszeit (SQL), Kaltstart mit Standardlast, Nacht-Korrektur, VRM-Rückfall bei flacher/leerer Prognose, Zustand
//! (`ok`/`degraded`/`failed`). StatsForecast (Python) gibt es in 1.1 erst in einer späteren Ausbaustufe (A13): bis dahin verhält sich
//! der Baustein wie Node ohne venv (kein `sf`-Haken → SQL-Rollup).

use crate::env::{Bump, DbFn, Env, SharedState, lock};
use crate::forecast_store::ForecastStore;
use crate::house_load::HouseLoad;
use crate::js;
use crate::load_bias_corrector::LoadBiasCorrector;
use crate::tz;
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub const LOAD_FORECAST_HOURS: f64 = 72.0;
pub const LOAD_FORECAST_MAX_HOURS: f64 = 169.0;

/// `nextLoadForecastState(current, source)`.
pub fn next_load_forecast_state(current: &Value, source: &str, now_ms: i64) -> Value {
    let mut next: Map<String, Value> = current.as_object().cloned().unwrap_or_default();
    next.insert("source".into(), json!(source));
    next.insert("lastUpdatedAt".into(), json!(js::iso(now_ms)));
    if source == "statsforecast" {
        next.insert("consecutiveNonSfRuns".into(), json!(0));
        next.insert("status".into(), json!("ok"));
    } else {
        // `(c || 0) + 1`
        let c = current.get("consecutiveNonSfRuns");
        let runs = match c.filter(|v| js::truthy(Some(v))) {
            Some(Value::String(s)) => json!(format!("{s}1")),
            Some(v) => js::jnum(js::number(Some(v)) + 1.0),
            None => json!(1),
        };
        let n = js::number(Some(&runs));
        next.insert("consecutiveNonSfRuns".into(), runs);
        let status = if n >= 4.0 {
            "failed"
        } else if n >= 2.0 {
            "degraded"
        } else {
            "ok"
        };
        next.insert("status".into(), json!(status));
    }
    Value::Object(next)
}

/// Mittlere Last je Wochentag und Stunde der letzten 28 Tage, beides in der Zone der Anlage (`$1`), Stand `$2`. Node
/// mittelte nur den heutigen Wochentag (A-P13-48). Was als Last zählt, entscheidet [`HouseLoad`].
pub fn load_forecast_query(load: HouseLoad) -> String {
    let house = load.sql("$2::timestamptz", "$2::timestamptz - INTERVAL '28 days'", "$2::timestamptz");
    format!(
        "
    SELECT
      EXTRACT(DOW FROM l.slot_start_utc AT TIME ZONE $1) AS day_of_week,
      EXTRACT(HOUR FROM l.slot_start_utc AT TIME ZONE $1) AS hour_of_day,
      AVG(GREATEST(l.value_num, 0) * 4000) AS avg_power_w,
      COUNT(*) AS sample_count
    FROM ({house}) l
    GROUP BY 1, 2
    ORDER BY 1, 2
  "
    )
}

/// Steht in `load_power_w_ex_managed`, was DVhub selbst plant (A-P13-49)? Mit E-Auto-Planung ja. Ohne sie nur mit einem
/// geplanten Gerät – und nicht mit TeslaMate: Bis 1.1.0 zog die Reihe auch ein Auto ab, das DVhub nicht plant.
pub(crate) fn planned_loads_separated(cfg: &Value) -> bool {
    let on = |p: &str| cfg.pointer(p) == Some(&json!(true));
    if !on("/optimizer/enabled") || !js::truthy(cfg.pointer("/optimizer/eosProxy/enabled")) {
        return false;
    }
    let planned_device = |d: &Value| {
        d.get("enabled") != Some(&json!(false)) && matches!(d.get("kind").and_then(Value::as_str), Some("deferrable" | "modulating"))
    };
    on("/optimizer/eosOptimizeEv")
        || (!js::truthy(cfg.pointer("/integrations/tesla/enabled"))
            && cfg.get("devices").and_then(Value::as_array).is_some_and(|l| l.iter().any(planned_device)))
}

/// `computeLoadConfidence(sampleCount)`.
pub fn compute_load_confidence(sample_count: f64) -> f64 {
    if sample_count < 7.0 {
        0.3
    } else if sample_count < 14.0 {
        0.5
    } else if sample_count < 28.0 {
        0.7
    } else {
        0.85
    }
}

/// `loadForecastHours(cfg)`: der gemeinsame Zeitraum, über 72 h eine Stunde mehr (72…169 h).
pub fn load_forecast_hours(cfg: &Value) -> f64 {
    // Wie bisher: Der Text „Infinity“ gilt hier als „keine Angabe“, auch mit Steuerzeitraum „forecast“ (EOS: 168 h).
    let endless = js::number(cfg.pointer("/optimizer/eosPredictionHours")) == f64::INFINITY;
    let window = dvhub_config::forecast_window::forecast_window_hours(Some(cfg));
    if endless || window <= LOAD_FORECAST_HOURS { LOAD_FORECAST_HOURS } else { LOAD_FORECAST_MAX_HOURS.min(window + 1.0) }
}

/// Zone der Anlage (`schedule.timezone`), sonst Berlin.
fn site_tz(cfg: &Value) -> &str {
    cfg.pointer("/schedule/timezone").and_then(Value::as_str).filter(|z| tz::is_known_zone(z)).unwrap_or(tz::BERLIN)
}

/// Ab so vielen Viertelstunden gilt ein Mittel als belastbar (Konfidenz ≥ 0,5, zwei Wochen desselben Wochentags).
const SOLID_SAMPLES: f64 = 7.0;
/// Mindestens eine volle Stunde Messwerte.
const HOUR_SAMPLES: f64 = 4.0;
/// So viele Stunden am Stück werden aus den Nachbarstunden gefüllt: Länger kann weggelassenes Laden nicht sein (höchstens ein
/// Fünftel der Werte, `house_load.rs`).
const MAX_GAP_HOURS: usize = 5;
const HOUR_MS: i64 = 3_600_000;

/// Gemessenes Lastprofil: Summe und Anzahl je Wochentag (0 = Sonntag) und Stunde, Ortszeit.
pub struct LoadProfile([[(f64, f64); 24]; 7]);

impl LoadProfile {
    pub fn from_rows(rows: &[Value]) -> Self {
        let mut cells = [[(0.0, 0.0); 24]; 7];
        for r in rows {
            let n = |k: &str| js::number(r.get(k).filter(|v| !v.is_null()));
            let (dow, hour, w, count) = (n("day_of_week"), n("hour_of_day"), n("avg_power_w"), n("sample_count"));
            if w.is_finite() && count > 0.0 && (0.0..7.0).contains(&dow) && (0.0..24.0).contains(&hour) {
                let c = &mut cells[dow as usize][hour as usize];
                *c = (c.0 + w * count, c.1 + count);
            }
        }
        Self(cells)
    }

    /// Tagesstunden mit mindestens einem Messwert.
    pub fn hours_with_data(&self) -> usize {
        (0..24).filter(|h| self.0.iter().any(|day| day[*h].1 > 0.0)).count()
    }

    fn mean(&self, days: &[usize], hour: usize) -> (f64, f64) {
        let (sum, n) = days.iter().fold((0.0, 0.0), |(s, n), d| (s + self.0[*d][hour].0, n + self.0[*d][hour].1));
        (sum / n, n)
    }

    /// Last und Konfidenz für Wochentag und Stunde. Reichen die Werte des Wochentags nicht, gelten die ähnlichen Tage
    /// (Montag bis Freitag bzw. Samstag und Sonntag), zuletzt alle Tage.
    fn power(&self, dow: usize, hour: usize) -> Option<(f64, f64)> {
        let own = self.mean(&[dow], hour);
        let similar = self.mean(if dow == 0 || dow == 6 { &[0, 6] } else { &[1, 2, 3, 4, 5] }, hour);
        if own.1 >= SOLID_SAMPLES {
            return Some((own.0, compute_load_confidence(own.1)));
        }
        if similar.1 >= SOLID_SAMPLES {
            return Some((similar.0, 0.5));
        }
        [own, similar]
            .into_iter()
            .find(|m| m.1 >= HOUR_SAMPLES)
            .or_else(|| Some(self.mean(&[0, 1, 2, 3, 4, 5, 6], hour)).filter(|m| m.1 > 0.0))
            .map(|m| (m.0, 0.3))
    }

    /// Wie [`Self::power`] für die Wochenstunde (0 = Sonntag 0 Uhr). Eine leere oder dünn belegte Stunde zwischen belastbaren
    /// Nachbarn ist kein Zeichen für zu wenig Daten (täglich zur selben Zeit geladen, A-P13-54): Sie behält ihren Messwert,
    /// ohne eine volle Stunde Messwerte liegt sie geradlinig zwischen den Nachbarn.
    fn power_or_neighbours(&self, week_hour: usize) -> Option<(f64, f64)> {
        let at = |h: usize| self.power(h % 168 / 24, h % 24);
        let own = at(week_hour);
        let solid = |m: &(f64, f64)| m.1 >= 0.5;
        if own.as_ref().is_some_and(solid) {
            return own;
        }
        let next = |step: usize| (1..=MAX_GAP_HOURS).find_map(|k| at(week_hour + k * step).filter(solid).map(|m| (k, m.0)));
        // 167 Stunden vor = eine zurück.
        let (Some((before, a)), Some((after, b))) = (next(167), next(1)) else { return own };
        if before + after > MAX_GAP_HOURS + 1 {
            return own;
        }
        let measured = own.filter(|_| self.mean(&[0, 1, 2, 3, 4, 5, 6], week_hour % 24).1 >= HOUR_SAMPLES);
        Some((measured.map_or(a + (b - a) * before as f64 / (before + after) as f64, |m| m.0), 0.5))
    }
}

/// Stundenslots ab der vollen Stunde, jeder mit dem Profil seines Wochentags in Ortszeit (`tz`). Weniger als sieben
/// Tagesstunden mit Messwerten: Kaltstart mit der Standardlast wie in Node.
pub fn format_load_slots(
    profile: &LoadProfile,
    default_power_w: Option<&Value>,
    now_ms: i64,
    slot_count: Option<&Value>,
    tz: &str,
) -> Vec<Value> {
    let sc = js::number(slot_count.or(Some(&json!(LOAD_FORECAST_HOURS)))).floor();
    let count = 1f64.max(if sc.is_nan() || sc == 0.0 { LOAD_FORECAST_HOURS } else { sc });
    let cold = profile.hours_with_data() < 7;
    let default = js::number(default_power_w);
    // Volle UTC-Stunde = volle Ortsstunde (alle unterstützten Zonen haben ganze Stunden Versatz).
    let start = now_ms.div_euclid(3_600_000) * 3_600_000;
    (0..count as i64)
        .map(|i| {
            let ts = start + i * 3_600_000;
            let local_hours = (ts + tz::offset_ms(ts, tz)).div_euclid(3_600_000);
            // Der 01.01.1970 war ein Donnerstag (4).
            let (dow, hour) = ((local_hours.div_euclid(24) + 4).rem_euclid(7), local_hours.rem_euclid(24));
            let (power, confidence) =
                (!cold).then_some(profile).and_then(|p| p.power_or_neighbours((dow * 24 + hour) as usize)).unwrap_or((default, 0.3));
            json!({ "ts_utc": js::iso(ts), "power_w": js::jnum(dvhub_types::js::math_round(power * 100.0) / 100.0), "confidence": js::jnum(confidence) })
        })
        .collect()
}

/// VRM-Lastprognose als Rückfall (Node `vrmForecast.isAvailable/readLoadForecast`).
#[async_trait]
pub trait VrmLoad: Send + Sync {
    fn is_available(&self) -> bool;
    async fn read_load_forecast(&self) -> Result<Option<Vec<Value>>, String>;
}

/// StatsForecast-Haken; im Betrieb immer `None` = wie Node ohne venv (A-P13-2: nicht auf Referenzgenauigkeit zu bringen).
#[async_trait]
pub trait StatsForecastLoad: Send + Sync {
    /// Rohantwort wie `pythonBridge.call(load_forecast_sf.py, {history, horizon, use_mstl})`.
    async fn call(&self, history: Vec<Value>, horizon: f64, use_mstl: bool) -> Result<Value, String>;
}

pub struct LoadForecast {
    env: Env,
    db: DbFn,
    store: Arc<ForecastStore>,
    state: SharedState,
    bump: Bump,
    vrm: Option<Arc<dyn VrmLoad>>,
    sf: Option<Arc<dyn StatsForecastLoad>>,
    corrector: LoadBiasCorrector,
    lf_state: Mutex<Value>,
    /// Ausgelieferte Werte je Stunde (mit Nachtkorrektur), Grundlage der Tagessumme. `None` = in dieser Stunde lief
    /// keine eigene Prognose (VRM-Rückfall, Standardlast).
    served: Mutex<BTreeMap<i64, Option<f64>>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    running: tokio::sync::Mutex<()>,
}

fn sf_slots(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .map(|r| {
            let p = match r.get("power_w") {
                Some(Value::Number(n)) => js::jnum(dvhub_types::js::math_round(n.as_f64().unwrap_or(0.0) * 100.0) / 100.0),
                _ => json!(0),
            };
            let c = match r.get("confidence") {
                Some(v @ Value::Number(_)) => v.clone(),
                _ => json!(0.7),
            };
            json!({ "ts_utc": r.get("ts_utc").cloned().unwrap_or(Value::Null), "power_w": p, "confidence": c })
        })
        .collect()
}

/// Gleichheitsschlüssel wie JS `Set` (SameValueZero).
fn same_value_zero_key(x: f64) -> u64 {
    if x.is_nan() {
        f64::NAN.to_bits()
    } else if x == 0.0 {
        0
    } else {
        x.to_bits()
    }
}

impl LoadForecast {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        env: Env,
        db: DbFn,
        store: Arc<ForecastStore>,
        state: SharedState,
        bump: Bump,
        vrm: Option<Arc<dyn VrmLoad>>,
        sf: Option<Arc<dyn StatsForecastLoad>>,
    ) -> Arc<Self> {
        let corrector = LoadBiasCorrector::new(env.clone(), Arc::clone(&db));
        Arc::new(Self {
            env,
            db,
            store,
            state,
            bump,
            vrm,
            sf,
            corrector,
            lf_state: Mutex::new(
                json!({ "source": "unknown", "status": "ok", "consecutiveNonSfRuns": 0, "lastUpdatedAt": null, "coldStart": null }),
            ),
            served: Mutex::new(BTreeMap::new()),
            task: Mutex::new(None),
            running: tokio::sync::Mutex::new(()),
        })
    }

    /// `getState()`.
    pub fn get_state(&self) -> Value {
        self.lf_state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn set_state(&self, source: &str, cold_start: Value) {
        let mut s = self.lf_state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = next_load_forecast_state(&s, source, self.env.now());
        if let Value::Object(m) = &mut next {
            m.insert("coldStart".into(), cold_start);
        }
        *s = next.clone();
        drop(s);
        self.env.log("load_forecast_state", next);
    }

    fn set_load(&self, slots: Vec<Value>, confidence: Value) {
        let now = js::iso(self.env.now());
        let mut st = lock(&self.state);
        if let Some(l) = st.pointer_mut("/load").and_then(Value::as_object_mut) {
            l.insert("data".into(), Value::Array(slots));
            l.insert("lastFetchAt".into(), json!(now));
            l.insert("confidence".into(), confidence);
        }
    }

    async fn correct_night_and_bump(&self) {
        let mut data = lock(&self.state).pointer("/load/data").and_then(Value::as_array).cloned();
        if let Some(d) = data.as_mut() {
            self.corrector.apply_night_correction(d).await;
            if let Some(l) = lock(&self.state).pointer_mut("/load/data") {
                *l = Value::Array(d.clone());
            }
        } else {
            // Node: applyNightCorrection(null) → `no_slots`, ohne Fehler.
        }
        (self.bump)();
    }

    async fn try_stats_forecast(&self) -> Option<(Vec<Value>, &'static str, f64)> {
        let cfg = self.env.cfg();
        let sf = self.sf.as_ref()?;
        if !js::truthy(cfg.pointer("/ml/sfEnabled")) {
            return None;
        }
        let r: Result<Option<(Vec<Value>, &'static str, f64)>, String> = async {
            let months = cfg.pointer("/ml/mlSlidingWindowMonths").filter(|v| !v.is_null()).cloned().unwrap_or(json!(1));
            let history = self.store.query(LOAD_HISTORY_SQL, &[months]).await.map_err(|e| e.message)?.rows;
            if history.len() < 48 {
                self.env.log(
                    "sf_load_forecast_skip",
                    json!({ "reason": "insufficient_history", "rows": history.len(), "minimum": 48,
                            "hint": "load_power_w series in energy_slots_15m needs >= 48 rows (2 days of 15min data)" }),
                );
                return Ok(None);
            }
            let n = history.len();
            let use_mstl = cfg.pointer("/ml/sfUseMstl").filter(|v| !v.is_null()).is_some_and(|v| js::truthy(Some(v)));
            let res = sf.call(history.into_iter().map(Value::Object).collect(), load_forecast_hours(&cfg), use_mstl).await?;
            if let Value::Object(o) = &res
                && o.get("ok") == Some(&json!(false))
            {
                let err = o.get("error").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(json!("Python script returned error object"));
                self.env.log("sf_load_forecast_error", json!({ "error": err, "historyRows": n }));
                return Ok(None);
            }
            if let Value::Array(rows) = &res {
                let mut uniq: Vec<u64> = Vec::new();
                let mut uniq_vals: Vec<Value> = Vec::new();
                for r in rows {
                    let x = dvhub_types::js::math_round(js::number(r.get("power_w")));
                    let k = same_value_zero_key(x);
                    if !uniq.contains(&k) {
                        uniq.push(k);
                        uniq_vals.push(js::jnum(x));
                    }
                }
                if uniq.len() == 1 && rows.len() > 1 {
                    self.env.log(
                        "sf_load_forecast_flat_detected",
                        json!({ "reason": "flat_prediction", "uniqueValues": uniq_vals, "resultLength": rows.len() }),
                    );
                    return Ok(None);
                }
                return Ok(Some((sf_slots(rows), "statsforecast", 0.7)));
            }
            Ok(None)
        }
        .await;
        match r {
            Ok(x) => x,
            Err(e) => {
                self.env.log("sf_load_forecast_error", json!({ "error": e }));
                None
            }
        }
    }

    /// SQL-Rollup rechnen und speichern → (Slots, Konfidenz, Kaltstart, Stunden mit Daten, Modell).
    async fn compute_and_persist_sql_weekday(
        &self,
        default_power: &Value,
    ) -> Result<(Vec<Value>, Value, bool, usize, &'static str), String> {
        let db = (self.db)().ok_or_else(|| "Cannot read properties of null (reading 'query')".to_string())?;
        let (cfg, now) = (self.env.cfg(), self.env.now());
        // Nachholen, falls die Datenbank beim Start noch nicht bereit war (die Abfrage braucht die Tabelle).
        if let Err(e) = self.store.mark_load_separation().await {
            self.env.log("load_separation_mark_error", json!({ "error": e.message }));
        }
        let rows: Vec<Value> = db
            .query(&load_forecast_query(HouseLoad::for_config(&cfg)), &[json!(site_tz(&cfg)), json!(js::iso(now))])
            .await
            .map_err(|e| e.message)?
            .rows
            .into_iter()
            .map(Value::Object)
            .collect();
        let profile = LoadProfile::from_rows(&rows);
        let hours = load_forecast_hours(&cfg);
        let slots = format_load_slots(&profile, Some(default_power), now, Some(&js::jnum(hours)), site_tz(&cfg));
        // Die Reihe ist so sicher wie ihre unsicherste Stunde.
        let lowest = slots.iter().filter_map(|s| s["confidence"].as_f64()).fold(f64::INFINITY, f64::min);
        let cold = lowest <= 0.3;
        let confidence = js::jnum(lowest);
        let model = if cold { "sql_weekday_fallback" } else { "sql_weekday" };
        for s in &slots {
            self.store
                .insert_load_forecast(
                    &json!({ "model": model, "ts_utc": s["ts_utc"], "power_w": s["power_w"], "confidence": s["confidence"] }),
                )
                .await
                .map_err(|e| e.message)?;
        }
        Ok((slots, confidence, cold, profile.hours_with_data(), model))
    }

    fn served(&self) -> std::sync::MutexGuard<'_, BTreeMap<i64, Option<f64>>> {
        self.served.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Eigener Verbrauch in kWh für `[start, end)`; `None`, sobald eine Stunde davon keine eigene Prognose hat.
    pub fn own_kwh(&self, start: i64, end: i64) -> Option<f64> {
        let served = self.served();
        let wh: Option<f64> = (start..end).step_by(HOUR_MS as usize).map(|h| served.get(&h).copied().flatten()).sum();
        wh.map(|wh| dvhub_types::js::math_round(wh / 10.0) / 100.0)
    }

    /// Nach einem Lauf: die ausgelieferten Werte merken. Fehlende Stunden seit Mitternacht (Neustart) kommen aus der
    /// Datenbank, nur aus Zeilen einer eigenen Prognose, mit derselben Nachtkorrektur. Geschrieben wird nichts.
    async fn remember_served(&self) {
        let source = self.get_state();
        let model = match source.get("source").and_then(Value::as_str) {
            Some("sql_rollup") => Some("sql_weekday"),
            Some("statsforecast") => Some("statsforecast"),
            _ => None,
        };
        let hour_value = |s: &Value| Some((js::ts_of(s.get("ts_utc"))?, js::number(s.get("power_w"))));
        let data = lock(&self.state).pointer("/load/data").and_then(Value::as_array).cloned().unwrap_or_default();
        let slots: Vec<(i64, f64)> = data.iter().filter_map(hour_value).collect();
        let Some(first) = slots.iter().map(|s| s.0).min() else { return };
        let zone = dvhub_config::system_timezone::effective_time_zone(&self.env.cfg());
        let today = tz::set_local_hms(self.env.now(), &zone, 0, 0, 0, 0);
        let missing = {
            let served = self.served();
            (today..first).step_by(HOUR_MS as usize).any(|h| !served.contains_key(&h))
        };
        let mut past = Vec::new();
        if let Some(model) = model.filter(|_| missing) {
            match self.store.get_latest_load_forecast(&json!(js::iso(today)), &json!(js::iso(first - 1))).await {
                Ok(mut rows) => {
                    rows.retain(|r| r.get("model").and_then(Value::as_str) == Some(model));
                    self.corrector.apply_night_correction(&mut rows).await;
                    past = rows.iter().filter_map(hour_value).collect();
                }
                Err(e) => self.env.log("load_forecast_history_error", json!({ "error": e.message })),
            }
        }
        let mut served = self.served();
        // Ab dem Lauf gilt nur er; Älteres als gestern braucht niemand mehr.
        served.split_off(&first);
        served.retain(|t, _| *t >= today - 24 * HOUR_MS);
        for (t, w) in past {
            served.entry(t).or_insert(Some(w).filter(|w| w.is_finite()));
        }
        for (t, w) in slots {
            served.insert(t, Some(w).filter(|w| model.is_some() && w.is_finite()));
        }
    }

    /// `runForecast()`.
    pub async fn run_forecast(self: &Arc<Self>) -> Result<(), String> {
        let result = self.forecast_once().await;
        if result.is_ok() {
            self.remember_served().await;
        }
        result
    }

    async fn forecast_once(self: &Arc<Self>) -> Result<(), String> {
        let cfg = self.env.cfg();
        let default_power = cfg.pointer("/forecast/load/defaultPowerW").filter(|v| !v.is_null()).cloned().unwrap_or(json!(800));
        if let Some((slots, source, confidence)) = self.try_stats_forecast().await {
            for s in &slots {
                if let Err(e) = self
                    .store
                    .insert_load_forecast(
                        &json!({ "model": source, "ts_utc": s["ts_utc"], "power_w": s["power_w"], "confidence": s["confidence"] }),
                    )
                    .await
                {
                    // Node: Fehler hier fliegen aus runForecast heraus (Aufrufer protokolliert).
                    return Err(e.message);
                }
            }
            let n = slots.len();
            self.set_load(slots, js::jnum(confidence));
            self.correct_night_and_bump().await;
            self.set_state("statsforecast", Value::Null);
            self.env.log("load_forecast_updated", json!({ "slots": n, "confidence": js::jnum(confidence), "source": source }));
            let me = Arc::clone(self);
            tokio::spawn(async move {
                match me.compute_and_persist_sql_weekday(&default_power).await {
                    Ok((s, _, cold, _, model)) => {
                        me.env.log("load_forecast_shadow_sql_weekday", json!({ "slots": s.len(), "model": model, "coldStart": cold }))
                    }
                    Err(e) => me.env.log("load_forecast_shadow_sql_weekday_error", json!({ "error": e })),
                }
            });
            return Ok(());
        }
        let (mut ok, mut cold, mut hours_with_data) = (false, false, Value::Null);
        match self.compute_and_persist_sql_weekday(&default_power).await {
            Ok((slots, confidence, c, n, model)) => {
                ok = true;
                cold = c;
                hours_with_data = json!(n);
                let len = slots.len();
                self.set_load(slots, confidence.clone());
                self.correct_night_and_bump().await;
                self.env.log("load_forecast_updated", json!({ "slots": len, "confidence": confidence, "coldStart": c, "model": model }));
            }
            Err(e) => self.env.log("load_forecast_error", json!({ "error": e })),
        }
        let data = lock(&self.state).pointer("/load/data").and_then(Value::as_array).cloned().unwrap_or_default();
        let pw = |s: &Value| {
            // `s.power_w ?? s.powerW ?? 0`
            js::number(js::get(Some(s), "power_w").or_else(|| js::get(Some(s), "powerW")).or(Some(&json!(0))))
        };
        let has_real = data.iter().any(|s| {
            // `(s.power_w || s.powerW || 0) > 0`
            let v = [s.get("power_w"), s.get("powerW")].into_iter().flatten().find(|v| js::truthy(Some(v)));
            v.map_or(0.0, |v| js::number(Some(v))) > 0.0
        });
        let mut distinct: Vec<u64> = Vec::new();
        for s in &data {
            let k = same_value_zero_key(dvhub_types::js::math_round(pw(s) * 100.0) / 100.0);
            if !distinct.contains(&k) {
                distinct.push(k);
            }
        }
        let degenerate = cold || !ok || (data.len() > 1 && distinct.len() == 1);
        let mut vrm_applied = false;
        if (!has_real || degenerate)
            && let Some(vrm) = self.vrm.as_ref().filter(|v| v.is_available())
        {
            match vrm.read_load_forecast().await {
                Ok(Some(rows)) if !rows.is_empty() => {
                    let slots: Vec<Value> = rows
                        .iter()
                        .map(|r| json!({ "ts_utc": r.get("ts_utc").cloned().unwrap_or(Value::Null), "power_w": r.get("power_w").cloned().unwrap_or(Value::Null), "confidence": 0.25 }))
                        .collect();
                    let n = slots.len();
                    self.set_load(slots, json!(0.25));
                    self.correct_night_and_bump().await;
                    self.env.log(
                        "load_forecast_vrm_fallback",
                        json!({ "slots": n, "reason": if has_real { "cold_start_flat" } else { "all_zero_history" } }),
                    );
                    vrm_applied = true;
                }
                Ok(_) => {}
                Err(e) => self.env.log("load_forecast_vrm_error", json!({ "error": e })),
            }
        }
        if vrm_applied {
            self.set_state("vrm_fallback", Value::Null);
        } else if ok && !cold {
            self.set_state("sql_rollup", Value::Null);
        } else {
            self.set_state("naive_constant", json!({ "defaultPowerW": default_power, "hoursWithData": hours_with_data }));
        }
        Ok(())
    }

    /// `start()`: ohne DB nur Protokoll; sonst sofort ein Lauf, danach alle 6 h (kein Überlappen).
    pub fn start(self: &Arc<Self>) {
        if (self.db)().is_none() {
            self.env.log("load_forecast_skip", json!({ "reason": "no_db" }));
            return;
        }
        let me = Arc::clone(self);
        let h = tokio::spawn(async move {
            if let Err(e) = me.run_forecast().await {
                me.env.log("load_forecast_first_run_error", json!({ "error": e }));
            }
            let period = std::time::Duration::from_secs(6 * 3600);
            let mut iv = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            loop {
                iv.tick().await;
                // `running`-Sperre: ein noch laufender Lauf wird nicht doppelt gestartet.
                let Ok(_g) = me.running.try_lock() else { continue };
                if let Err(e) = me.run_forecast().await {
                    me.env.log("load_forecast_interval_error", json!({ "error": e }));
                }
            }
        });
        if let Some(old) = self.task.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(h) {
            old.abort();
        }
    }

    /// `close()`.
    pub fn close(&self) {
        if let Some(h) = self.task.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            h.abort();
        }
    }
}

const LOAD_HISTORY_SQL: &str = "
    SELECT
      slot_start_utc AS ts_utc,
      value_num * 4000 AS power_w
    FROM energy_slots_15m
    WHERE series_key = 'load_power_w'
      AND source_kind IN ('vrm_import', 'local_live')
      AND unit = 'kWh'
      AND slot_start_utc >= NOW() - ($1 || ' months')::INTERVAL
    ORDER BY slot_start_utc ASC
  ";

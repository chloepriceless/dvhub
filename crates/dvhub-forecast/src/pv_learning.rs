//! Lernende PV-Korrektur: je Dienst das Verhältnis Ertrag / Prognose der letzten 14 Tage (gekappt 0,5–1,3) und Gewichte aus
//! den Fehlern der letzten 28 Tage (1/MAE²). Gelernt wird nur aus Viertelstunden, in denen nichts die Erzeugung begrenzt hat.
//! Grundlage sind die Tagesschnappschüsse (`forecast_snapshots`, nur vor der Viertelstunde geschrieben) und `pv_total_w`.

use crate::accuracy_tracker::ACTUAL_POWER_W_SQL;
use crate::env::Env;
use crate::forecast_store::ForecastStore;
use crate::js;
use crate::pvlib::solar_position;
use crate::tz;
use crate::weather_fetch::resolve_weather_location;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

const Q: i64 = 900_000;
const DAY: i64 = 86_400_000;
const BIAS_DAYS: usize = 14;
pub(crate) const BIAS_MIN_DAYS: usize = 5;
const BIAS_CLAMP: (f64, f64) = (0.5, 1.3);
const LONG_DAYS: usize = 28;
const LONG_MIN_DAYS: usize = 7;
const PROVIDERS: [&str; 6] = ["pvnode", "solcast", "vrm", "forecast_solar", "open_meteo", "pvlib"];
/// Dienste, die aus dem gespeicherten Wetter rechnen: ältere Schnappschüsse passen nicht mehr zur Zeitlage.
const WEATHER_MODELS: [&str; 2] = ["open_meteo", "pvlib"];

/// Warum die Erzeugung gerade begrenzt ist. `live`: `{ctrl, victron, eebus, feedInLimitW}`.
pub fn curtail_reason(live: &Value, cfg: &Value) -> Option<&'static str> {
    let num = |p: &str| live.pointer(p).and_then(Value::as_f64);
    if live.pointer("/ctrl/forcedOff") == Some(&Value::Bool(true)) {
        return Some("Direktvermarkter-Abregelung");
    }
    if live.pointer("/eebus/applied/productionBlock") == Some(&Value::Bool(true)) || num("/eebus/applied/productionLimitW").is_some() {
        return Some("Erzeugungsgrenze des Netzbetreibers");
    }
    if num("/victron/soc").is_some_and(|s| s >= 95.0) {
        return Some("Akku fast voll");
    }
    if let (Some(limit), Some(export)) = (num("/feedInLimitW"), num("/victron/gridExportW"))
        && limit > 0.0
        && export >= limit - (limit * 0.02).max(100.0)
    {
        return Some("Einspeisegrenze erreicht");
    }
    let inverter = js::number(cfg.pointer("/optimizer/inverterMaxPowerW")).abs();
    if inverter > 0.0
        && let Some(pv) = num("/victron/pvTotalW")
    {
        let ac = pv - num("/victron/batteryChargeW").unwrap_or(0.0) + num("/victron/batteryDischargeW").unwrap_or(0.0);
        if ac >= inverter * 0.98 {
            return Some("Wechselrichter an der Leistungsgrenze");
        }
    }
    None
}

/// Viertelstunden an einer harten Grenze (Laderegler oder Wechselrichter): mindestens 1,5 h am Stück höchstens 0,5 % unter
/// dem Tageshöchstwert. Ein klarer Himmel ist über diese Dauer nicht so flach.
pub fn plateau_slots(actual: &BTreeMap<i64, f64>) -> HashSet<i64> {
    let mut by_day: BTreeMap<i64, f64> = BTreeMap::new();
    for (t, w) in actual {
        let m = by_day.entry(t.div_euclid(DAY)).or_insert(0.0);
        *m = m.max(*w);
    }
    let (mut out, mut run) = (HashSet::new(), Vec::<i64>::new());
    for (t, w) in actual.iter().chain([(&i64::MAX, &0.0)]) {
        let max = by_day.get(&t.div_euclid(DAY)).copied().unwrap_or(0.0);
        let flat = max > 500.0 && *w >= max * 0.995;
        if !flat || run.last().is_some_and(|l| *t - l != Q) {
            if run.len() >= 6 {
                out.extend(run.iter().copied());
            }
            run.clear();
        }
        if flat {
            run.push(*t);
        }
    }
    out
}

/// Gelerntes: Faktor je Dienst und (ab sieben Tagen) Gewichte.
#[derive(Debug, Clone, Default)]
pub struct Learned {
    pub factor: HashMap<String, f64>,
    pub weights: Option<Map<String, Value>>,
    /// Gewichte aus den Fehlern ohne Faktor (gelten, wenn der Faktor abgeschaltet ist).
    pub weights_raw: Option<Map<String, Value>>,
    pub days: HashMap<String, usize>,
    /// Erster Ortstag mit gezähltem Stand je Dienst (für die Anzeige).
    pub since: HashMap<String, String>,
}

pub struct History<'a> {
    /// Dienst → Viertelstunde → W.
    pub snapshots: &'a HashMap<String, BTreeMap<i64, f64>>,
    pub actual: &'a BTreeMap<i64, f64>,
    pub curtailed: &'a HashSet<i64>,
    pub today: &'a str,
    pub zone: &'a str,
    pub location: (f64, f64),
}

/// Bewertet die Tage vor `today`. Tage mit Messlücke oder Ausfall (eine Stunde 0 W bei Sonne über 10°) zählen nicht.
pub fn learn(h: &History<'_>) -> Learned {
    let elevation = |t: i64| 90.0 - solar_position((t + Q / 2) as f64 / 1000.0, h.location.0, h.location.1, 1013.25, 12.0).0;
    // Tag → Tageslicht-Viertelstunden.
    let mut days: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let all = h.snapshots.values().flat_map(BTreeMap::keys);
    let (Some(first), Some(last)) = (all.clone().min().copied(), all.max().copied()) else { return Learned::default() };
    let mut t = first - first.rem_euclid(DAY) - DAY;
    while t <= last + DAY {
        if elevation(t) > 0.0 {
            let d = tz::local_date(t, h.zone);
            if d.as_str() < h.today {
                days.entry(d).or_default().push(t);
            }
        }
        t += Q;
    }
    days.retain(|_, slots| {
        let mut zero = 0;
        slots.iter().all(|t| {
            let Some(w) = h.actual.get(t) else { return false };
            zero = if *w <= 0.0 && elevation(*t) > 10.0 { zero + 1 } else { 0 };
            zero < 4
        })
    });
    let oldest = |n: usize| tz::add_days(h.today, -(n as i64)).unwrap_or_default();
    let (bias_from, long_from) = (oldest(BIAS_DAYS), oldest(LONG_DAYS));
    let mut out = Learned::default();
    let (mut inverse, mut inverse_raw) = (Vec::new(), Vec::new());
    for p in PROVIDERS {
        let Some(s) = h.snapshots.get(p) else { continue };
        // (Tag, freie Viertelstunden): nur Tage, an denen der Dienst alle davon vorhergesagt hat.
        let usable: Vec<(&String, Vec<i64>)> = days
            .iter()
            .filter_map(|(d, slots)| {
                let free: Vec<i64> = slots.iter().copied().filter(|t| !h.curtailed.contains(t)).collect();
                (!free.is_empty() && free.iter().all(|t| s.contains_key(t))).then_some((d, free))
            })
            .collect();
        let recent: Vec<&(&String, Vec<i64>)> = usable.iter().filter(|(d, _)| **d >= bias_from).collect();
        let sum = |m: &BTreeMap<i64, f64>| recent.iter().flat_map(|(_, f)| f).filter_map(|t| m.get(t)).sum::<f64>();
        let (forecast, actual) = (sum(s), sum(h.actual));
        let k = if recent.len() >= BIAS_MIN_DAYS && forecast > 0.0 { (actual / forecast).clamp(BIAS_CLAMP.0, BIAS_CLAMP.1) } else { 1.0 };
        out.factor.insert(p.to_string(), k);
        out.days.insert(p.to_string(), recent.len());
        let long: Vec<&(&String, Vec<i64>)> = usable.iter().filter(|(d, _)| **d >= long_from).collect();
        let n: usize = long.iter().map(|(_, f)| f.len()).sum();
        let error = |k: f64| long.iter().flat_map(|(_, f)| f).map(|t| (s[t] * k - h.actual[t]).abs()).sum::<f64>();
        for (k, list) in [(k, &mut inverse), (1.0, &mut inverse_raw)] {
            let e = error(k);
            if long.len() >= LONG_MIN_DAYS && e > 0.0 {
                list.push((p, (n as f64 / e).powi(2)));
            }
        }
    }
    let shares = |list: Vec<(&str, f64)>| {
        let total: f64 = list.iter().map(|(_, v)| v).sum();
        (total > 0.0).then(|| list.into_iter().map(|(p, v)| (p.to_string(), js::jnum(v / total))).collect())
    };
    (out.weights, out.weights_raw) = (shares(inverse), shares(inverse_raw));
    out
}

/// Reihe eines Dienstes mal Faktor.
pub fn scaled(rows: &[Value], factor: f64) -> Vec<Value> {
    rows.iter()
        .map(|r| {
            let mut r = r.clone();
            if let Some(w) = r.get("power_w").and_then(Value::as_f64) {
                r["power_w"] = js::jnum((w * factor * 10.0).round() / 10.0);
            }
            r
        })
        .collect()
}

pub struct PvLearning {
    env: Env,
    store: Arc<ForecastStore>,
    /// Stand je Ortstag; `None` mit Zeit = gescheitert, in 30 min erneut.
    cache: Mutex<Option<(String, i64, Option<Learned>)>>,
}

impl PvLearning {
    pub fn new(env: Env, store: Arc<ForecastStore>) -> Arc<Self> {
        Arc::new(Self { env, store, cache: Mutex::new(None) })
    }

    fn cached(&self) -> std::sync::MutexGuard<'_, Option<(String, i64, Option<Learned>)>> {
        self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Der zuletzt gelernte Faktor eines Dienstes (1 = keiner).
    pub fn factor(&self, model: &str) -> f64 {
        self.cached().as_ref().and_then(|c| c.2.as_ref()?.factor.get(model).copied()).unwrap_or(1.0)
    }

    /// Vermerkt die laufende Viertelstunde als begrenzt.
    pub async fn note_curtailed(&self, reason: &str) {
        let slot = js::iso(self.env.now() - self.env.now().rem_euclid(Q));
        let sql = "INSERT INTO pv_curtailed_slots (slot_utc, reason) VALUES ($1::text::timestamptz, $2) ON CONFLICT DO NOTHING";
        if self.store.is_ready()
            && let Err(e) = self.store.query(sql, &[json!(slot), json!(reason)]).await
        {
            self.env.log("pv_learning_error", json!({ "step": "mark", "error": e.message }));
        }
    }

    /// Begrenzte Viertelstunden seit `from` (vermerkt, Börsenpreis ≤ 0, Akku voll).
    pub async fn curtailed_since(&self, from: i64) -> Result<HashSet<i64>, String> {
        let sql = "
          SELECT slot_utc AS ts FROM pv_curtailed_slots WHERE slot_utc >= $1::text::timestamptz
          UNION SELECT ts_utc FROM timeseries_samples
            WHERE ts_utc >= $1::text::timestamptz
              AND ((series_key = 'price_ct_kwh' AND value_num <= 0) OR (series_key = 'battery_soc_pct' AND value_num >= 95))";
        let r = self.store.query(sql, &[json!(js::iso(from))]).await.map_err(|e| e.message)?;
        Ok(r.rows.iter().filter_map(|r| js::ts_of(r.get("ts"))).map(|t| t - t.rem_euclid(Q)).collect())
    }

    /// Viertelstunden mit eigenem, nur teilweise erfasstem Ertrag (DVhub war zeitweise aus): kein voller Messwert.
    /// Ohne gespeicherte Abdeckung (ältere Zeilen, VRM) gilt der Wert. Je Probe zählen höchstens 90 s: Bei seltenerer Abfrage
    /// (`maxResS`) ist entsprechend weniger Abdeckung die volle.
    pub async fn partial_slots(&self, from: i64) -> Result<HashSet<i64>, String> {
        let sql = "
          SELECT slot_start_utc AS ts FROM energy_slots_15m
          WHERE series_key = 'pv_total_w' AND source_kind = 'local_live' AND slot_start_utc >= $1::text::timestamptz
            AND (nullif(meta_json::text, '')::jsonb ->> 'coverageS')::float8
              < 810 * LEAST(1.0, 90.0 / GREATEST(COALESCE((nullif(meta_json::text, '')::jsonb ->> 'maxResS')::float8, 1), 1))";
        let r = self.store.query(sql, &[json!(js::iso(from))]).await.map_err(|e| e.message)?;
        Ok(r.rows.iter().filter_map(|r| js::ts_of(r.get("ts"))).collect())
    }

    /// Ein einzelner Laderegler an seiner Grenze verschwindet in der Summe, solange die anderen noch steigen: Deshalb zählt
    /// jede Reihe je Regler (`pv_mppt_N_w`) auch für sich.
    pub async fn controller_plateaus(&self, from: i64) -> Result<HashSet<i64>, String> {
        let sql = format!(
            "SELECT slot_start_utc AS ts, series_key, {ACTUAL_POWER_W_SQL} AS w FROM energy_slots_15m
             WHERE series_key ~ '^pv_mppt_[0-9]+_w$' AND source_kind = 'local_live'
               AND slot_start_utc >= $1::text::timestamptz AND value_num IS NOT NULL"
        );
        let rows = self.store.query(&sql, &[json!(js::iso(from))]).await.map_err(|e| e.message)?.rows;
        let mut series: HashMap<String, BTreeMap<i64, f64>> = HashMap::new();
        for r in &rows {
            if let (Some(k), Some(t), w) = (r.get("series_key").and_then(Value::as_str), js::ts_of(r.get("ts")), js::number(r.get("w")))
                && w.is_finite()
            {
                series.entry(k.to_string()).or_default().insert(t, w);
            }
        }
        Ok(series.values().flat_map(plateau_slots).collect())
    }

    async fn load(&self, location: (f64, f64), zone: &str, today: &str) -> Result<Learned, String> {
        let from = self.env.now() - (LONG_DAYS as i64 + 2) * DAY;
        let err = |e: crate::sql::DbError| e.message;
        let snap = "
          SELECT s.slot_utc, s.layer, s.power_w FROM forecast_snapshots s
          WHERE s.slot_utc >= $1::text::timestamptz AND s.fetched_at < s.slot_utc
            AND (s.layer <> ALL($2::text[]) OR s.fetched_at >= (SELECT at FROM pv_learning_basis WHERE key = 'weather'))
            AND (s.layer <> 'pvlib' OR s.fetched_at >= (SELECT at FROM pv_learning_basis WHERE key = 'pvlib'))
            AND (s.layer NOT IN ('pvnode', 'solcast', 'vrm', 'forecast_solar')
                 OR s.fetched_at >= (SELECT at FROM pv_learning_basis WHERE key = 'services'))";
        let weather = format!("{{{}}}", WEATHER_MODELS.join(","));
        let first = "
          SELECT s.layer, MIN(s.slot_utc) AS since FROM forecast_snapshots s
          WHERE s.fetched_at < s.slot_utc
            AND (s.layer <> ALL($1::text[]) OR s.fetched_at >= (SELECT at FROM pv_learning_basis WHERE key = 'weather'))
            AND (s.layer <> 'pvlib' OR s.fetched_at >= (SELECT at FROM pv_learning_basis WHERE key = 'pvlib'))
            AND (s.layer NOT IN ('pvnode', 'solcast', 'vrm', 'forecast_solar')
                 OR s.fetched_at >= (SELECT at FROM pv_learning_basis WHERE key = 'services'))
          GROUP BY s.layer";
        let since: HashMap<String, String> = self
            .store
            .query(first, &[json!(weather)])
            .await
            .map_err(err)?
            .rows
            .iter()
            .filter_map(|r| Some((r.get("layer")?.as_str()?.to_string(), tz::local_date(js::ts_of(r.get("since"))?, zone))))
            .collect();
        let mut snapshots: HashMap<String, BTreeMap<i64, f64>> = HashMap::new();
        for r in self.store.query(snap, &[json!(js::iso(from)), json!(weather)]).await.map_err(err)?.rows {
            if let (Some(p), Some(t), w) =
                (r.get("layer").and_then(Value::as_str), js::ts_of(r.get("slot_utc")), js::number(r.get("power_w")))
                && PROVIDERS.contains(&p)
                && w.is_finite()
            {
                snapshots.entry(p.to_string()).or_default().insert(t, w);
            }
        }
        let act = format!(
            "SELECT slot_start_utc AS ts, source_kind, {ACTUAL_POWER_W_SQL} AS w FROM energy_slots_15m
             WHERE series_key = 'pv_total_w' AND source_kind IN ('local_live', 'vrm_import')
               AND slot_start_utc >= $1::text::timestamptz AND value_num IS NOT NULL
             ORDER BY (source_kind = 'local_live')"
        );
        // Eigene Werte kommen zuletzt und gewinnen.
        let actual: BTreeMap<i64, f64> = self
            .store
            .query(&act, &[json!(js::iso(from))])
            .await
            .map_err(err)?
            .rows
            .iter()
            .filter_map(|r| Some((js::ts_of(r.get("ts"))?, js::number(r.get("w")))))
            .filter(|(_, w)| w.is_finite())
            .collect();
        let mut curtailed = self.curtailed_since(from).await?;
        curtailed.extend(plateau_slots(&actual));
        curtailed.extend(self.controller_plateaus(from).await?);
        let _ = self
            .store
            .query("DELETE FROM pv_curtailed_slots WHERE slot_utc < $1::text::timestamptz", &[json!(js::iso(from - 30 * DAY))])
            .await;
        Ok(Learned { since, ..learn(&History { snapshots: &snapshots, actual: &actual, curtailed: &curtailed, today, zone, location }) })
    }

    /// Gelerntes für heute, mit den Schaltern `forecast.pv.correction.{biasEnabled,longWeightsEnabled}` (ab Werk an).
    pub async fn current(&self) -> Learned {
        let cfg = self.env.cfg();
        let on = |k: &str| cfg.pointer("/forecast/pv/correction").and_then(|c| c.get(k)) != Some(&Value::Bool(false));
        let (bias, long) = (on("biasEnabled"), on("longWeightsEnabled"));
        let location = resolve_weather_location(&cfg)
            .map(|l| (js::number(l.get("lat")), js::number(l.get("lon"))))
            .filter(|(a, b)| a.is_finite() && b.is_finite());
        let Some(location) = location.filter(|_| (bias || long) && self.store.is_ready()) else { return Learned::default() };
        let zone = tz::process_tz();
        let now = self.env.now();
        let today = tz::local_date(now, &zone);
        let cached = self
            .cached()
            .as_ref()
            .filter(|c| c.0 == today && (c.2.is_some() || now - c.1 < 30 * 60_000))
            .map(|c| c.2.clone().unwrap_or_default());
        let mut learned = match cached {
            Some(l) => l,
            None => {
                let r = self.load(location, &zone, &today).await;
                match &r {
                    Ok(l) => self.env.log("pv_learning", json!({ "day": today, "factor": l.factor, "days": l.days, "weights": l.weights })),
                    Err(e) => self.env.log("pv_learning_error", json!({ "step": "history", "error": e })),
                }
                let learned = r.ok();
                *self.cached() = Some((today, now, learned.clone()));
                learned.unwrap_or_default()
            }
        };
        if !bias {
            learned.factor.clear();
            learned.weights = learned.weights_raw.take();
        }
        if !long {
            learned.weights = None;
        }
        learned
    }
}

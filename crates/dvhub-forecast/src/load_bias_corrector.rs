//! Nacht-Korrektur der Lastprognose (Node `services/forecast/load-bias-corrector.js`): misst die echte Nachtlast der
//! letzten Nächte (15-min-Slots, Berliner Stunde), erkennt eine dauerhafte Abweichung („3 Nächte in Folge“) und zieht
//! die Nacht-Slots der Prognose zum gemessenen Stunden-Median (schnell bei Abweichung, sonst sanft).

use crate::env::{DbFn, Env};
use crate::js;
use crate::tz;
use serde_json::{Value, json};

const NIGHT_QUERY: &str = include_str!("night_query.sql");

/// Wirksame Einstellungen (`selectNightConfig`).
#[derive(Debug, Clone, PartialEq)]
pub struct NightConfig {
    pub enabled: bool,
    pub night_start_hour: f64,
    pub night_end_hour: f64,
    pub consecutive_nights: f64,
    pub window_nights: f64,
    pub margin_w: f64,
    pub min_grid_import_w: f64,
    pub alpha_fast: f64,
    pub alpha_slow: f64,
    pub min_night_load_w: f64,
    pub max_night_load_w: f64,
    pub lookback_days: f64,
}

impl NightConfig {
    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "nightStartHour": js::jnum(self.night_start_hour),
            "nightEndHour": js::jnum(self.night_end_hour),
            "consecutiveNights": js::jnum(self.consecutive_nights),
            "windowNights": js::jnum(self.window_nights),
            "marginW": js::jnum(self.margin_w),
            "minGridImportW": js::jnum(self.min_grid_import_w),
            "alphaFast": js::jnum(self.alpha_fast),
            "alphaSlow": js::jnum(self.alpha_slow),
            "minNightLoadW": js::jnum(self.min_night_load_w),
            "maxNightLoadW": js::jnum(self.max_night_load_w),
            "lookbackDays": js::jnum(self.lookback_days),
        })
    }
}

/// `selectNightConfig(cfg)` (`forecast.load.adaptiveNight`).
pub fn select_night_config(cfg: &Value) -> NightConfig {
    let an = cfg.pointer("/forecast/load/adaptiveNight").filter(|v| js::truthy(Some(v)));
    // Rohzugriff: `null` bleibt `null` (Number(null) = 0).
    let raw = |k: &str| an.and_then(|a| a.get(k));
    let num = |k: &str, d: f64| {
        let n = js::number(raw(k));
        if n.is_finite() { n } else { d }
    };
    let int = |k: &str, d: f64| {
        let n = js::number(raw(k));
        if n.is_finite() && n.fract() == 0.0 { n } else { d }
    };
    let hour = |k: &str, d: f64| {
        let h = int(k, d);
        if (0.0..=23.0).contains(&h) { h } else { d }
    };
    NightConfig {
        enabled: raw("enabled") != Some(&Value::Bool(false)),
        night_start_hour: hour("nightStartHour", 22.0),
        night_end_hour: hour("nightEndHour", 6.0),
        consecutive_nights: 1f64.max(int("consecutiveNights", 3.0)),
        window_nights: 1f64.max(int("windowNights", 3.0)),
        margin_w: 0f64.max(num("marginW", 150.0)),
        min_grid_import_w: 0f64.max(num("minGridImportW", 150.0)),
        alpha_fast: 1f64.min(0f64.max(num("alphaFast", 0.6))),
        alpha_slow: 1f64.min(0f64.max(num("alphaSlow", 0.25))),
        min_night_load_w: 0f64.max(num("minNightLoadW", 0.0)),
        max_night_load_w: 0f64.max(num("maxNightLoadW", 6000.0)),
        lookback_days: 1f64.max(int("lookbackDays", 10.0)),
    }
}

/// `isNightHour(h, start, end)` (Fenster über Mitternacht, wenn start > end).
pub fn is_night_hour(h: f64, start: f64, end: f64) -> bool {
    if start <= end { h >= start && h < end } else { h >= start || h < end }
}

/// `median(values)` über endliche Werte.
pub fn median(values: &[f64]) -> Option<f64> {
    let mut a: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    a.sort_by(f64::total_cmp);
    let n = a.len();
    if n == 0 {
        return None;
    }
    Some(if n % 2 == 1 { a[(n - 1) / 2] } else { (a[n / 2 - 1] + a[n / 2]) / 2.0 })
}

/// JS `x | 0` (ToInt32).
pub fn to_int32(x: f64) -> i32 {
    if !x.is_finite() {
        return 0;
    }
    let t = x.trunc().rem_euclid(4_294_967_296.0);
    (if t >= 2_147_483_648.0 { t - 4_294_967_296.0 } else { t }) as i32
}

/// `buildNightQuery(start, end)`: Text wörtlich wie Node.
pub fn build_night_query(start: Option<&Value>, end: Option<&Value>) -> String {
    let s = to_int32(js::number(start));
    let e = to_int32(js::number(end));
    let pred = if s <= e { format!("h >= {s} AND h < {e}") } else { format!("(h >= {s} OR h < {e})") };
    NIGHT_QUERY.replace("{NIGHT_PRED}", &pred)
}

/// Nacht-Abfrage ohne die Lasten, die DVhub selbst plant (A-P13-49): je Viertelstunde der Unterschied der eigenen Reihen
/// `load_power_w` und `load_power_w_ex_managed`.
fn without_planned_loads(night_query: &str) -> String {
    const VALUE: &str = "value_num * 4000 AS w";
    debug_assert!(night_query.contains(VALUE));
    night_query.replace(
        VALUE,
        "GREATEST(value_num - CASE WHEN series_key = 'load_power_w' THEN COALESCE((
          SELECT GREATEST(a.value_num - b.value_num, 0)
          FROM energy_slots_15m a JOIN energy_slots_15m b ON b.slot_start_utc = a.slot_start_utc
          WHERE a.slot_start_utc = energy_slots_15m.slot_start_utc
            AND a.series_key = 'load_power_w' AND b.series_key = 'load_power_w_ex_managed'
            AND a.source_kind = 'local_live' AND b.source_kind = 'local_live'
            AND a.unit = 'kWh' AND b.unit = 'kWh'
            AND b.slot_start_utc >= (SELECT since FROM load_separation_since)), 0) ELSE 0 END, 0) * 4000 AS w",
    )
}

/// Eine Nacht (`aggregateNights`-Element). `load_by_hour` in Einfügereihenfolge (JS `Map`).
#[derive(Debug, Clone, PartialEq)]
pub struct Night {
    pub date: String,
    pub load_mean_w: Option<f64>,
    pub grid_mean_w: Option<f64>,
    pub load_by_hour: Vec<(f64, f64)>,
}

fn map_set(m: &mut Vec<(f64, f64)>, k: f64, v: f64) {
    // JS-Map: SameValueZero (NaN == NaN), Stelle bleibt beim Überschreiben.
    match m.iter_mut().find(|(x, _)| *x == k || (x.is_nan() && k.is_nan())) {
        Some(e) => e.1 = v,
        None => m.push((k, v)),
    }
}

pub fn map_json(m: &[(f64, f64)]) -> Value {
    json!({ "$map": m.iter().map(|(k, v)| json!([js::jnum(*k), js::jnum(*v)])).collect::<Vec<_>>() })
}

impl Night {
    pub fn to_json(&self) -> Value {
        json!({ "date": self.date, "loadMeanW": js::jopt(self.load_mean_w), "gridMeanW": js::jopt(self.grid_mean_w),
                "loadByHour": map_json(&self.load_by_hour) })
    }
}

/// `aggregateNights(rows)`: je Nachtdatum Mittel der Last- und Netzbezugsstunden, Last je Stunde.
pub fn aggregate_nights(rows: &[Value]) -> Vec<Night> {
    struct Acc {
        date: String,
        ls: f64,
        lc: usize,
        gs: f64,
        gc: usize,
        by_hour: Vec<(f64, f64)>,
    }
    let mut order: Vec<Acc> = Vec::new();
    for r in rows {
        let nd = r.get("night_date");
        let date: String = match nd {
            Some(Value::Object(o)) if o.contains_key("$date") => js::ts_of(nd).map(|ms| js::iso(ms)[..10].to_string()).unwrap_or_default(),
            other => js::to_js_string(other).chars().take(10).collect(),
        };
        let h = js::number(r.get("h"));
        let w = js::number(r.get("avg_w"));
        let key = js::to_js_string(r.get("series_key"));
        let idx = match order.iter().position(|a| a.date == date) {
            Some(i) => i,
            None => {
                order.push(Acc { date: date.clone(), ls: 0.0, lc: 0, gs: 0.0, gc: 0, by_hour: Vec::new() });
                order.len() - 1
            }
        };
        if !w.is_finite() {
            continue;
        }
        let n = &mut order[idx];
        if key == "load_power_w" {
            n.ls += w;
            n.lc += 1;
            map_set(&mut n.by_hour, h, w);
        } else if key == "grid_import_w" {
            n.gs += w;
            n.gc += 1;
        }
    }
    let mut out: Vec<Night> = order
        .into_iter()
        .map(|a| Night {
            date: a.date,
            load_mean_w: (a.lc > 0).then(|| a.ls / a.lc as f64),
            grid_mean_w: (a.gc > 0).then(|| a.gs / a.gc as f64),
            load_by_hour: a.by_hour,
        })
        .collect();
    // JS-Vergleich der Texte (UTF-16), stabil.
    out.sort_by(|a, b| a.date.encode_utf16().cmp(b.date.encode_utf16()));
    out
}

/// `computeConsecutiveBias(nights, base, margin)` → (Richtung, Zahl der Nächte am Ende in gleicher Richtung).
pub fn compute_consecutive_bias(load_means: &[Option<f64>], base: f64, margin: f64) -> (&'static str, usize) {
    let mut dir: Option<&'static str> = None;
    let mut count = 0;
    for m in load_means.iter().rev() {
        let Some(m) = m.filter(|x| x.is_finite()) else { break };
        let diff = m - base;
        let nd = if diff > margin {
            "up"
        } else if diff < -margin {
            "down"
        } else {
            break;
        };
        if *dir.get_or_insert(nd) != nd {
            break;
        }
        count += 1;
    }
    (dir.unwrap_or("none"), count)
}

/// `medianByHour(nights, windowNights)`.
pub fn median_by_hour(nights: &[Vec<(f64, f64)>], window: f64) -> Vec<(f64, f64)> {
    // `slice(-w)`: w ≥ Länge → alles; w = 0 → alles (slice(-0) = slice(0)).
    let w = window.trunc();
    let start = if w > 0.0 {
        nights.len().saturating_sub(w as usize)
    } else if w < 0.0 {
        (-w as usize).min(nights.len())
    } else {
        0
    };
    let mut buckets: Vec<(f64, Vec<f64>)> = Vec::new();
    for nt in &nights[start..] {
        for (h, v) in nt {
            match buckets.iter_mut().find(|(k, _)| k == h) {
                Some(b) => b.1.push(*v),
                None => buckets.push((*h, vec![*v])),
            }
        }
    }
    buckets.into_iter().filter_map(|(h, a)| median(&a).map(|m| (h, m))).collect()
}

/// `blendSlot(base, measured, alpha, min, max)` (auf 0,01 gerundet).
pub fn blend_slot(base: f64, measured: f64, alpha: f64, min: f64, max: f64) -> f64 {
    let b = alpha * measured + (1.0 - alpha) * base;
    let c = max.min(min.max(b));
    dvhub_types::js::math_round(c * 100.0) / 100.0
}

/// Stunde in Berlin (Node `Intl.DateTimeFormat` mit `Europe/Berlin`).
pub fn berlin_hour(ms: i64) -> f64 {
    tz::local_minute_of_day(ms, tz::BERLIN).div_euclid(60) as f64
}

fn slot_ts(s: &Value) -> Option<i64> {
    let t = s.get("ts_utc").filter(|v| js::truthy(Some(v)))?;
    js::ts_of(Some(t))
}

/// Korrektor (Node `createLoadBiasCorrector`).
pub struct LoadBiasCorrector {
    env: Env,
    db: DbFn,
}

impl LoadBiasCorrector {
    pub fn new(env: Env, db: DbFn) -> Self {
        Self { env, db }
    }

    /// `applyNightCorrection(slots)`: ändert die Nacht-Slots an Ort und Stelle (`power_w`, `nightCorrected`).
    pub async fn apply_night_correction(&self, slots: &mut [Value]) -> Value {
        let cfg = self.env.cfg();
        let c = select_night_config(&cfg);
        if !c.enabled {
            return json!({ "applied": false, "reason": "disabled" });
        }
        if slots.is_empty() {
            return json!({ "applied": false, "reason": "no_slots" });
        }
        let Some(db) = (self.db)() else { return json!({ "applied": false, "reason": "no_db" }) };
        let night_hour = |s: &Value| slot_ts(s).map(berlin_hour).filter(|h| is_night_hour(*h, c.night_start_hour, c.night_end_hour));
        let night: Vec<f64> = slots.iter().filter(|s| night_hour(s).is_some()).map(|s| js::number(s.get("power_w"))).collect();
        if night.is_empty() {
            return json!({ "applied": false, "reason": "no_night_slots" });
        }
        let base = night.iter().map(|p| if p.is_nan() { 0.0 } else { *p }).sum::<f64>() / night.len() as f64;
        let mut sql = build_night_query(Some(&js::jnum(c.night_start_hour)), Some(&js::jnum(c.night_end_hour)));
        if crate::load_forecast::planned_loads_separated(&cfg) {
            sql = without_planned_loads(&sql);
        }
        let nights = match db.query(&sql, &[json!(js::num_to_string(c.lookback_days)), js::jnum(c.night_start_hour)]).await {
            Ok(r) => aggregate_nights(&r.rows.into_iter().map(Value::Object).collect::<Vec<_>>()),
            Err(e) => {
                self.env.log("load_forecast_night_correction_error", json!({ "error": e.message }));
                return json!({ "applied": false, "reason": "query_error", "error": e.message });
            }
        };
        if nights.is_empty() {
            return json!({ "applied": false, "reason": "no_telemetry" });
        }
        let means: Vec<Option<f64>> = nights.iter().map(|n| n.load_mean_w).collect();
        let (direction, count) = compute_consecutive_bias(&means, base, c.margin_w);
        let signal = count as f64 >= c.consecutive_nights && direction != "none";
        let alpha = if signal { c.alpha_fast } else { c.alpha_slow };
        let by_hour = median_by_hour(&nights.iter().map(|n| n.load_by_hour.clone()).collect::<Vec<_>>(), c.window_nights);
        let mut grid_nights = 0;
        for n in nights.iter().rev() {
            match n.grid_mean_w {
                Some(g) if g.is_finite() && g > c.min_grid_import_w => grid_nights += 1,
                _ => break,
            }
        }
        let (mut corrected, mut up, mut down) = (0usize, 0f64, 0f64);
        for s in slots.iter_mut() {
            let Some(h) = night_hour(s) else { continue };
            let Some(measured) = by_hour.iter().find(|(k, _)| *k == h).map(|(_, m)| *m).filter(|m| m.is_finite()) else {
                continue;
            };
            let p = js::number(s.get("power_w"));
            let base_w = if p.is_nan() { 0.0 } else { p };
            let new_w = blend_slot(base_w, measured, alpha, c.min_night_load_w, c.max_night_load_w);
            let delta = new_w - base_w;
            up = up.max(delta);
            down = down.min(delta);
            if let Value::Object(m) = s {
                m.insert("power_w".into(), js::jnum(new_w));
                m.insert("nightCorrected".into(), json!(true));
            }
            corrected += 1;
        }
        let r = |x: f64| js::jnum(dvhub_types::js::math_round(x));
        let summary = json!({
            "applied": corrected > 0,
            "direction": direction,
            "consecutiveBiasNights": count,
            "signalActive": signal,
            "alpha": js::jnum(alpha),
            "baseNightW": r(base),
            "gridImportNights": grid_nights,
            "correctedSlots": corrected,
            "maxUpliftW": r(up),
            "maxReductionW": r(down),
            "nightsSeen": nights.len(),
        });
        self.env.log("load_forecast_night_correction", summary.clone());
        summary
    }
}

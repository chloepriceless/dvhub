//! PV-Prognose (Node `services/forecast/pv-forecast.js` @84694cce): alle eingerichteten Dienste abfragen, auf 15 min
//! bringen, bei ≥ 2 Diensten nach inverser 7-Tage-MAE mischen (`combined`), sonst den besten Einzeldienst nehmen;
//! alle 6 h voll, alle 15 min nur pvnode nachziehen (Nowcast).

use crate::ensemble::{compute_weights, merge_forecasts, resample_to_15min};
use crate::env::{Bump, Env, SharedState, Tasks, lock, spawn_every};
use crate::fog_guard::FogGuard;
use crate::js;
use crate::pv_provider_setup::{PvPlan, plan_pv_providers};
use crate::radiation;
use crate::tz;
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub const FORECAST_INTERVAL_MS: u64 = 6 * 60 * 60 * 1000;
pub const PVNODE_REFRESH_TICK_MS: u64 = 15 * 60 * 1000;
pub const PROVIDER_KEYS: [&str; 6] = ["pvnode", "solcast", "pvlib", "vrm", "forecast_solar", "open_meteo"];

/// Beginn der laufenden Stunde: Wetterwerte sind stündlich. Ab „jetzt“ gelesen fehlte die laufende Stunde in der
/// Prognose, und der Planer lehnte bis zur nächsten vollen Stunde jeden Lauf ab (Abweichung A-P13-STUNDE).
pub fn hour_start(now_ms: i64) -> i64 {
    now_ms.div_euclid(3_600_000) * 3_600_000
}

/// Ein PV-Dienst: `fetchForecast()` / `fetchPvForecast()` / `readPvForecast()` / `generateForecast()`.
#[async_trait]
pub trait PvProvider: Send + Sync {
    async fn fetch(&self) -> Result<Option<Vec<Value>>, String>;
}

/// pvlib-Rechnung (Node `pythonBridge.call(pv_forecast.py, input)`; 1.1: native Teilmenge).
#[async_trait]
pub trait PvlibEngine: Send + Sync {
    async fn call(&self, input: &Value) -> Result<Option<Vec<Value>>, String>;
}

/// Ablage-Seite der PV-Prognose (Node `store`). `None` = Methode fehlt (Node `store?.x?.()`).
#[async_trait]
pub trait PvStore: Send + Sync {
    async fn get_forecast_accuracy_row(&self, date: &str) -> Option<Result<Option<Value>, String>>;
    async fn get_latest_accuracy_row(&self) -> Option<Result<Option<Value>, String>>;
    async fn insert_pv_forecast_batch(&self, rows: &[Value]) -> Result<(), String>;
    async fn get_latest_weather(&self, start: &str, end: &str) -> Result<Vec<Value>, String>;
}

#[async_trait]
impl PvStore for crate::forecast_store::ForecastStore {
    async fn get_forecast_accuracy_row(&self, date: &str) -> Option<Result<Option<Value>, String>> {
        Some(crate::forecast_store::ForecastStore::get_forecast_accuracy_row(self, date).await.map_err(|e| e.message))
    }
    async fn get_latest_accuracy_row(&self) -> Option<Result<Option<Value>, String>> {
        Some(crate::forecast_store::ForecastStore::get_latest_accuracy_row(self).await.map_err(|e| e.message))
    }
    async fn insert_pv_forecast_batch(&self, rows: &[Value]) -> Result<(), String> {
        crate::forecast_store::ForecastStore::insert_pv_forecast_batch(self, rows).await.map(|_| ()).map_err(|e| e.message)
    }
    async fn get_latest_weather(&self, start: &str, end: &str) -> Result<Vec<Value>, String> {
        crate::forecast_store::ForecastStore::get_latest_weather(self, &json!(start), &json!(end), None).await.map_err(|e| e.message)
    }
}

/// `ctx.forecastSnapshots.writeSnapshot(layers)`.
#[async_trait]
pub trait SnapshotSink: Send + Sync {
    async fn write_snapshot(&self, layers: Value) -> Result<(), String>;
}

/// `buildPvlibInput(cfg)` (Tag = heute in Berlin).
pub fn build_pvlib_input(cfg: &Value, now_ms: i64) -> Result<Value, String> {
    let fc = cfg.get("forecast").filter(|v| !v.is_null()).ok_or("Cannot read properties of undefined (reading 'pv')")?;
    let empty = json!({});
    let pv = fc.get("pv").filter(|v| js::truthy(Some(v))).unwrap_or(&empty);
    let loc = fc.get("location").filter(|v| !v.is_null()).ok_or("Cannot read properties of undefined (reading 'latitude')")?;
    let mut base = Map::new();
    if let Some(v) = loc.get("latitude") {
        base.insert("lat".into(), v.clone());
    }
    if let Some(v) = loc.get("longitude") {
        base.insert("lon".into(), v.clone());
    }
    base.insert("start".into(), json!(tz::local_date(now_ms, tz::BERLIN)));
    base.insert("periods".into(), json!(288));
    base.insert("weather".into(), json!([]));
    let level = pv.get("configLevel").filter(|v| js::truthy(Some(v))).and_then(Value::as_str).unwrap_or("simple");
    let nn = |k: &str, d: Value| pv.get(k).filter(|v| !v.is_null()).cloned().unwrap_or(d);
    let strings = pv.get("strings").and_then(Value::as_array).filter(|s| !s.is_empty());
    let mut put = |kwp: Option<Value>, tilt: Value, az: Value, strings: Value| {
        if let Some(k) = kwp {
            base.insert("kwp".into(), k);
        }
        base.insert("tilt".into(), tilt);
        base.insert("azimuth".into(), az);
        base.insert("strings".into(), strings);
    };
    if level == "detailed"
        && let Some(st) = strings
    {
        let kwp = pv
            .get("totalKwp")
            .filter(|v| js::truthy(Some(v)))
            .cloned()
            .unwrap_or_else(|| js::jnum(st.iter().fold(0.0, |s, x| s + js::number(x.get("kwp")))));
        put(Some(kwp), nn("tiltDeg", json!(35)), nn("azimuthDeg", json!(180)), Value::Array(st.clone()));
        return Ok(Value::Object(base));
    }
    let eff = crate::effective_pv::effective_pv_kwp(cfg).map(js::jnum).or_else(|| pv.get("totalKwp").cloned());
    if level == "standard" {
        put(eff, nn("tiltDeg", json!(35)), nn("azimuthDeg", json!(180)), json!([]));
    } else {
        put(eff, json!(35), json!(180), json!([]));
    }
    Ok(Value::Object(base))
}

/// Systemverlust der Anlage in Prozent, ab Werk 14 (wie bei PVGIS).
const SYSTEM_LOSS_PCT: f64 = 14.0;

/// Verluste für die Rechnung: Einfallswinkel, Systemverlust (`forecast.pv.systemLossPct`, 0 bis 50) und die
/// Wechselstrom-Grenze der Anlage (`forecast.pv.inverterAcKw`, leer = keine).
fn add_pvlib_losses(input: &mut Value, cfg: &Value) {
    let of = |k: &str| {
        let v = cfg.pointer("/forecast/pv").and_then(|p| p.get(k)).filter(|v| !v.is_null() && v.as_str() != Some(""));
        v.map(|v| js::number(Some(v))).filter(|x| x.is_finite())
    };
    input["aoi"] = json!("physical");
    input["lossPct"] = js::jnum(of("systemLossPct").filter(|l| (0.0..=50.0).contains(l)).unwrap_or(SYSTEM_LOSS_PCT));
    if let Some(kw) = of("inverterAcKw").filter(|k| *k > 0.0) {
        input["acLimitKw"] = js::jnum(kw);
    }
}

/// Mindestanteil von pvnode bei eingeschalteter Nowcast-Anhebung.
const NOWCAST_SHARE: f64 = 0.6;

/// `mergePvForecasts(solcastRows, pvlibRows)` (alter Zweier-Mix, `{ts, power_w}`).
pub fn merge_pv_forecasts(solcast: &[Value], pvlib: &[Value]) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut map: std::collections::HashMap<String, (Option<f64>, Option<f64>)> = std::collections::HashMap::new();
    let key = |r: &Value| js::to_js_string(r.get("ts"));
    for r in solcast {
        let k = key(r);
        if !map.contains_key(&k) {
            order.push(k.clone());
        }
        map.insert(k, (Some(js::number(r.get("power_w"))), None));
    }
    for r in pvlib {
        let k = key(r);
        let p = js::number(r.get("power_w"));
        match map.get_mut(&k) {
            Some(e) => e.1 = Some(p),
            None => {
                order.push(k.clone());
                map.insert(k, (None, Some(p)));
            }
        }
    }
    let mut out: Vec<Value> = order
        .into_iter()
        .map(|ts| {
            let (s, p) = map[&ts];
            let power = match (s, p) {
                (Some(a), Some(b)) => dvhub_types::js::math_round(f64::midpoint(a, b)),
                (a, b) => a.or(b).unwrap_or(f64::NAN),
            };
            json!({ "model": "combined", "ts_utc": ts, "power_w": js::jnum(power), "confidence": 0.5 })
        })
        .collect();
    // localeCompare auf gleich gebauten ISO-Texten = Textvergleich
    out.sort_by(|a, b| a["ts_utc"].as_str().unwrap_or("").cmp(b["ts_utc"].as_str().unwrap_or("")));
    out
}

/// `normalizeProviderRows(rows)` → `{ts_utc, power_w}`.
pub fn normalize_provider_rows(rows: Option<&Value>) -> Vec<Value> {
    let Some(Value::Array(rows)) = rows else { return Vec::new() };
    let mut out = Vec::new();
    for r in rows {
        let ts = ["ts_utc", "ts"].iter().find_map(|k| r.get(*k).filter(|v| !v.is_null())).or_else(|| r.get("start"));
        let pv = r.get("power_w").filter(|v| !v.is_null()).or_else(|| r.get("powerW"));
        let p = js::number(pv);
        let Some(ts) = ts.filter(|t| js::truthy(Some(t))) else { continue };
        if !p.is_finite() {
            continue;
        }
        let ts = match ts {
            Value::String(s) => s.clone(),
            other => match js::ts_of(Some(other)) {
                Some(t) => js::iso(t),
                None => continue, // Node: RangeError „Invalid time value“ – hier übersprungen (A-P13)
            },
        };
        out.push(json!({ "ts_utc": ts, "power_w": js::jnum(p) }));
    }
    out
}

/// Fertige Prognose vor der Nebeldämpfung: genug, um sie nach neuem Wetter ohne Anbieterabruf noch einmal zu veröffentlichen.
#[derive(Clone)]
struct Published {
    model: String,
    confidence: f64,
    /// Nur bei der Mischung.
    weights: Option<Value>,
    /// Ungedämpfte 15-min-Reihe `{ts_utc, power_w}`.
    raw: Arc<Vec<Value>>,
}

impl Published {
    fn single(model: &str, confidence: f64, slots: &[Value]) -> Self {
        Self { model: model.into(), confidence, weights: None, raw: Arc::new(slots.to_vec()) }
    }

    fn combined(merged: Vec<Value>, weights: &Value) -> Self {
        Self { model: "combined".into(), confidence: 0.5, weights: Some(weights.clone()), raw: Arc::new(merged) }
    }

    /// Zustand `state.forecast.pv` mit den ausgelieferten (gegebenenfalls gedämpften) Zeilen.
    fn state(&self, served: &[Value], fetched_at: Value) -> Value {
        let with_conf = self.weights.is_some();
        let data: Vec<Value> = served
            .iter()
            .map(|r| {
                let mut o = json!({ "ts": r["ts_utc"], "ts_utc": r["ts_utc"], "power_w": r["power_w"] });
                if with_conf {
                    o["confidence"] = json!(self.confidence);
                }
                o
            })
            .collect();
        let mut v = json!({ "lastFetchAt": fetched_at, "model": self.model, "data": data, "confidence": self.confidence });
        if let Some(w) = &self.weights {
            v["ensembleWeights"] = w.clone();
        }
        v
    }
}

/// Zeilen der Mischung für die Ablage.
fn combined_rows(served: &[Value]) -> Vec<Value> {
    served.iter().map(|r| json!({ "model": "combined", "ts_utc": r["ts_utc"], "power_w": r["power_w"], "confidence": 0.5 })).collect()
}

/// Größte Lücke innerhalb einer zusammenhängenden Prognose. Open-Meteo reicht höchstens 16 Tage
/// voraus; ein Punkt weiter weg – etwa ein Datenfehler im Jahr 9999 – gehört zu keiner echten Reihe und würde sonst
/// zu Millionen Viertelstunden aufgefüllt.
const MAX_GAP_MS: i64 = 10 * 86_400_000;

/// Behält nur die zusammenhängende Gruppe (Lücken ≤ [`MAX_GAP_MS`]) mit den meisten Punkten; bei Gleichstand die, die
/// der Systemzeit am nächsten liegt (die Uhr der Anlage wird hier nicht gelesen, damit aufgezeichnete Abläufe stimmen).
fn drop_outliers(rows: Vec<Value>) -> Vec<Value> {
    let mut ts: Vec<(i64, usize)> = rows.iter().enumerate().filter_map(|(i, r)| js::ts_of(r.get("ts_utc")).map(|t| (t, i))).collect();
    ts.sort_unstable();
    let mut groups: Vec<Vec<(i64, usize)>> = Vec::new();
    for p in ts {
        match groups.last_mut() {
            Some(g) if p.0 - g[g.len() - 1].0 <= MAX_GAP_MS => g.push(p),
            _ => groups.push(vec![p]),
        }
    }
    if groups.len() <= 1 {
        return rows;
    }
    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let dist = |g: &Vec<(i64, usize)>| (g[g.len() / 2].0 - wall).abs();
    let best = groups.iter().max_by(|a, b| a.len().cmp(&b.len()).then_with(|| dist(b).cmp(&dist(a)))).cloned().unwrap_or_default();
    let keep: std::collections::HashSet<usize> = best.into_iter().map(|(_, i)| i).collect();
    rows.into_iter().enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, r)| r).collect()
}

fn resample(rows: &[Value]) -> Vec<Value> {
    let rows = drop_outliers(normalize_provider_rows(Some(&Value::Array(rows.to_vec()))));
    resample_to_15min(Some(&Value::Array(rows)))
}

/// Solcast (30 min) und VRM (1 h) liefern Mittelwerte ab dem Zeitstempel. Linear zwischen den Stempeln verbunden läge die
/// Erzeugung um eine halbe Periode zu spät; deshalb gilt ein Wert für seine Periode, die Stunde im Verlauf eines klaren
/// Himmels (Stundenmittel bleibt). Reihen im 15-min-Raster bleiben, wie sie sind.
fn period_means(rows: &[Value], location: Option<(f64, f64)>) -> Vec<Value> {
    let mut points: Vec<(i64, f64)> = normalize_provider_rows(Some(&Value::Array(rows.to_vec())))
        .iter()
        .filter_map(|r| Some((js::ts_of(r.get("ts_utc"))?, r.get("power_w")?.as_f64()?)))
        .collect();
    points.sort_by_key(|p| p.0);
    let Some(step) = points.windows(2).map(|w| w[1].0 - w[0].0).filter(|d| *d > 0).min().filter(|d| *d > 900_000) else {
        return rows.to_vec();
    };
    let step = step.min(3_600_000);
    points
        .iter()
        .flat_map(|(t, w)| {
            let shares = if step == 3_600_000 { radiation::quarter_shares(*t, location) } else { [1.0; 4] };
            (0..step / 900_000).map(move |q| {
                let w = (w * shares[q as usize] * 10.0).round() / 10.0;
                json!({ "ts_utc": js::iso(t + q * 900_000), "power_w": js::jnum(w) })
            })
        })
        .collect()
}

const MAE_KEYS: [(&str, &str); 6] = [
    ("pvnode", "mae_7d_pvnode"),
    ("solcast", "mae_7d_solcast"),
    ("pvlib", "mae_7d_pvlib"),
    ("vrm", "mae_7d_vrm"),
    ("forecast_solar", "mae_7d_forecast_solar"),
    ("open_meteo", "mae_7d_open_meteo"),
];

fn has_mae7d(r: Option<&Value>) -> bool {
    r.is_some_and(|r| {
        js::truthy(Some(r))
            && MAE_KEYS.iter().any(|(_, c)| {
                let n = js::number(r.get(*c));
                n.is_finite() && n > 0.0
            })
    })
}

/// `mergePvForecastsWeighted({providersBySlot, store, pushLog})` → `(merged, weights)`.
pub async fn merge_pv_forecasts_weighted(providers_by_slot: &Value, store: Option<&dyn PvStore>, env: Option<&Env>) -> (Vec<Value>, Value) {
    let log = |e: &str, d: Value| {
        if let Some(env) = env {
            env.log(e, d);
        }
    };
    let present: Vec<String> = providers_by_slot
        .as_object()
        .map(|m| m.iter().filter(|(_, r)| r.as_array().is_some_and(|a| !a.is_empty())).map(|(k, _)| k.clone()).collect())
        .unwrap_or_default();
    let mut mae7d = Map::new();
    let now = env.map_or(0, Env::now);
    let r: Result<(), String> = async {
        let y = tz::add_local_days(now, &tz::process_tz(), -1);
        let ystr = js::iso(y)[..10].to_string();
        let mut row = match store {
            Some(s) => s.get_forecast_accuracy_row(&ystr).await.transpose()?.flatten(),
            None => None,
        };
        if !has_mae7d(row.as_ref())
            && let Some(s) = store
            && let Some(latest) = s.get_latest_accuracy_row().await
        {
            let latest = latest?;
            if has_mae7d(latest.as_ref()) {
                let l = latest.expect("geprüft");
                log("ensemble_mae_stale_fallback", json!({ "usedDate": l.get("evaluation_date").cloned(), "missing": ystr }));
                row = Some(l);
            }
        }
        if let Some(row) = row.filter(|r| js::truthy(Some(r))) {
            for (k, c) in MAE_KEYS {
                if let Some(v) = row.get(c) {
                    mae7d.insert(k.into(), v.clone());
                }
            }
        }
        Ok(())
    }
    .await;
    if let Err(e) = r {
        log("ensemble_mae_read_error", json!({ "error": e }));
    }
    let num = |p: &str| js::number(mae7d.get(p));
    let finite: Vec<f64> = present.iter().map(|p| num(p)).filter(|v| v.is_finite() && *v > 0.0).collect();
    let prior = (!finite.is_empty()).then(|| finite.iter().sum::<f64>() / finite.len() as f64);
    let mut for_weights = Map::new();
    let mut priored = Vec::new();
    for p in &present {
        let v = num(p);
        if v.is_finite() && v > 0.0 {
            for_weights.insert(p.clone(), js::jnum(v));
        } else if let Some(pr) = prior {
            for_weights.insert(p.clone(), js::jnum(pr));
            priored.push(p.clone());
        }
    }
    let weights = compute_weights(Some(&Value::Object(for_weights)));
    if weights.is_empty() {
        let u = if present.is_empty() { 0.0 } else { 1.0 / present.len() as f64 };
        let uniform: Map<String, Value> = present.iter().map(|k| (k.clone(), js::jnum(u))).collect();
        log("ensemble_uniform_fallback", json!({ "providers": present }));
        let w = Value::Object(uniform);
        return (merge_forecasts(Some(providers_by_slot), Some(&w)), w);
    }
    if !priored.is_empty() {
        let weighted: Vec<&String> = present.iter().filter(|p| !priored.contains(p)).collect();
        log(
            "ensemble_mae_neutral_prior",
            json!({ "priored": priored, "weighted": weighted, "priorMaeW": js::jnum(dvhub_types::js::math_round(prior.unwrap_or(0.0))) }),
        );
    }
    let w = Value::Object(weights);
    (merge_forecasts(Some(providers_by_slot), Some(&w)), w)
}

/// Dienste, die `createPvForecast` bekommt (`None` = nicht vorhanden).
#[derive(Default, Clone)]
pub struct PvProviders {
    pub pvnode: Option<Arc<dyn PvProvider>>,
    pub solcast: Option<Arc<dyn PvProvider>>,
    pub vrm: Option<Arc<dyn PvProvider>>,
    pub forecast_solar: Option<Arc<dyn PvProvider>>,
    pub open_meteo: Option<Arc<dyn PvProvider>>,
    pub pvlib: Option<Arc<dyn PvlibEngine>>,
}

fn pvnode_sig_of(slots: &[Value]) -> String {
    use std::hash::{Hash, Hasher};
    if slots.is_empty() {
        return "empty".into();
    }
    let sum: f64 = slots
        .iter()
        .map(|s| {
            let n = js::number(s.get("power_w"));
            dvhub_types::js::math_round(if n.is_nan() || n == 0.0 { 0.0 } else { n })
        })
        .sum();
    // (abweichend von Node): Länge, Start und Summe sehen eine zeitliche Verschiebung bei gleicher
    // Summe nicht; deshalb zusätzlich ein Fingerabdruck über die ganze geordnete Folge aus Zeit und Leistung.
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for s in slots {
        js::to_js_string(s.get("ts_utc")).hash(&mut h);
        js::to_js_string(s.get("power_w")).hash(&mut h);
    }
    format!(
        "{}:{}:{}:{:x}",
        slots.len(),
        slots[0].get("ts_utc").filter(|v| !v.is_null()).map_or(String::new(), |v| js::to_js_string(Some(v))),
        js::num_to_string(sum),
        h.finish()
    )
}

fn weather_to_input(rows: &[Value]) -> Vec<Value> {
    let nn = |w: &Value, k: &str, d: f64| w.get(k).filter(|v| !v.is_null()).cloned().unwrap_or_else(|| js::jnum(d));
    rows.iter()
        .map(|w| {
            json!({
                "timestamp": w.get("ts_utc").cloned().unwrap_or(Value::Null),
                "sun_timestamp": w.get("sun_ts").cloned().unwrap_or(Value::Null),
                "ghi": w["ghi_wm2"],
                "dni": w["dni_wm2"],
                "dhi": w["dhi_wm2"],
                "temperature": nn(w, "temperature_c", 15.0),
                "wind_speed": nn(w, "wind_speed_ms", 3.0),
            })
        })
        .collect()
}

/// Rohreihen eines Laufs je Dienst.
struct Series {
    vrm: Vec<Value>,
    fsolar: Vec<Value>,
    ometeo: Vec<Value>,
    pvnode: Vec<Value>,
    solcast: Vec<Value>,
    pvlib: Vec<Value>,
}

/// So weit muss die veröffentlichte PV-Prognose mindestens reichen, sonst fehlt dem Planer etwas.
const PV_COVER_MS: i64 = 24 * 3_600_000;

#[derive(Default)]
struct Inner {
    last_provider_slots: Option<Map<String, Value>>,
    last_pvnode_sig: Option<String>,
    last_plan_key: Option<String>,
    last_plan_log_key: Option<String>,
    published: Option<Published>,
    /// `forecast.pv.correction.nowcastBoostEnabled` des letzten Laufs.
    nowcast_boost: bool,
}

pub struct PvForecast {
    env: Env,
    state: SharedState,
    bump: Option<Bump>,
    store: Arc<dyn PvStore>,
    p: PvProviders,
    snapshots: Mutex<Option<Arc<dyn SnapshotSink>>>,
    fog: std::sync::OnceLock<Arc<FogGuard>>,
    inner: Mutex<Inner>,
    radiation_gap: radiation::GapNotice,
    /// Lernende Korrektur; ohne sie gehen die Dienste unverändert in die Mischung.
    learning: std::sync::OnceLock<Arc<crate::pv_learning::PvLearning>>,
    vintages: std::sync::OnceLock<Arc<crate::pv_vintages::PvVintages>>,
    /// Ein Lauf zur Zeit. Wer es hält, ruft nie selbst einen Weg, der darauf wartet; bei Abbruch oder Absturz wird es frei.
    running: tokio::sync::Mutex<()>,
    /// Laufende Nummer der Anlässe für einen vollen Lauf.
    wanted: AtomicU64,
    /// Bis zu dieser Nummer sind die Anlässe durch einen vollen Lauf erledigt, der nach ihnen begonnen hat.
    covered: AtomicU64,
    tasks: Tasks,
}

async fn run_provider(env: &Env, p: &Option<Arc<dyn PvProvider>>, want: bool, err_event: &str) -> Vec<Value> {
    let Some(p) = p.as_ref().filter(|_| want) else { return Vec::new() };
    match p.fetch().await {
        Ok(r) => r.unwrap_or_default(),
        Err(e) => {
            env.log(err_event, json!({ "error": e }));
            Vec::new()
        }
    }
}

impl PvForecast {
    pub fn new(env: Env, state: SharedState, bump: Option<Bump>, store: Arc<dyn PvStore>, providers: PvProviders) -> Arc<Self> {
        Arc::new(Self {
            env,
            state,
            bump,
            store,
            p: providers,
            snapshots: Mutex::new(None),
            fog: std::sync::OnceLock::new(),
            inner: Mutex::new(Inner::default()),
            radiation_gap: Default::default(),
            learning: std::sync::OnceLock::new(),
            vintages: std::sync::OnceLock::new(),
            running: tokio::sync::Mutex::new(()),
            wanted: AtomicU64::new(0),
            covered: AtomicU64::new(0),
            tasks: Tasks::default(),
        })
    }

    /// `ctx.forecastSnapshots` (wird nach dem Bau gesetzt, wie in Node).
    pub fn set_snapshots(&self, s: Arc<dyn SnapshotSink>) {
        *self.snapshots.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(s);
    }

    /// Nebelmodus einhängen (einmal beim Bau); ohne ihn wird nie gedämpft.
    pub fn set_fog(&self, f: Arc<FogGuard>) {
        let _ = self.fog.set(f);
    }

    /// Einzige Stelle, an der gedämpft wird: ungedämpfte Reihe hinein, auszuliefernde Reihe heraus.
    pub fn set_vintages(&self, v: Arc<crate::pv_vintages::PvVintages>) {
        let _ = self.vintages.set(v);
    }

    pub fn set_learning(&self, l: Arc<crate::pv_learning::PvLearning>) {
        let _ = self.learning.set(l);
    }

    /// Reihen mal gelerntem Faktor, dazu die gelernten Gewichte.
    async fn corrected(&self, by_slot: &Map<String, Value>) -> (Map<String, Value>, Option<Map<String, Value>>) {
        let Some(l) = self.learning.get() else { return (by_slot.clone(), None) };
        let learned = l.current().await;
        let rows = by_slot
            .iter()
            .map(|(k, v)| {
                let f = learned.factor.get(k).copied().unwrap_or(1.0);
                let v = v.as_array().map_or_else(|| v.clone(), |a| Value::Array(crate::pv_learning::scaled(a, f)));
                (k.clone(), v)
            })
            .collect();
        (rows, learned.weights)
    }

    /// Mischung mit den gelernten Gewichten; Viertelstunden, für die sie keinen Dienst haben, mit den üblichen.
    async fn merged(&self, by_slot: &Map<String, Value>, weights: Option<Map<String, Value>>) -> (Vec<Value>, Value) {
        let all = Value::Object(by_slot.clone());
        let (merged, used) = merge_pv_forecasts_weighted(&all, Some(self.store.as_ref()), Some(&self.env)).await;
        let boost = self.inner().nowcast_boost;
        let Some(long) = weights else {
            let merged = if boost { self.boosted(&all, &used, merged) } else { merged };
            return (merged, used);
        };
        let long = Value::Object(long);
        let mut by_ts: std::collections::BTreeMap<i64, Value> =
            merged.into_iter().filter_map(|r| Some((js::ts_of(r.get("ts_utc"))?, r))).collect();
        let learned = crate::ensemble::merge_forecasts(Some(&all), Some(&long));
        let used = if learned.is_empty() { used } else { long };
        by_ts.extend(learned.into_iter().filter_map(|r| Some((js::ts_of(r.get("ts_utc"))?, r))));
        let merged = by_ts.into_values().collect();
        let merged = if boost { self.boosted(&all, &used, merged) } else { merged };
        (merged, used)
    }

    /// Nowcast: In den nächsten sechs Stunden des laufenden Tages zählt pvnode mindestens zu [`NOWCAST_SHARE`], die
    /// übrigen Dienste teilen sich den Rest in ihrem Verhältnis. Viertelstunden ohne pvnode bleiben, wie sie sind.
    fn boosted(&self, all: &Value, weights: &Value, merged: Vec<Value>) -> Vec<Value> {
        let Some(base) = weights.as_object() else { return merged };
        let of = |k: &str| base.get(k).map(|v| js::number(Some(v))).filter(|w| w.is_finite() && *w > 0.0);
        let total: f64 = base.keys().filter_map(|k| of(k)).sum();
        let own = of("pvnode").unwrap_or(0.0);
        let others = total - own;
        if others <= 0.0 || own >= NOWCAST_SHARE * total {
            return merged;
        }
        let raised: Map<String, Value> = base
            .keys()
            .filter_map(|k| Some((k.clone(), of(k).filter(|_| k != "pvnode")? / others * (1.0 - NOWCAST_SHARE))))
            .chain([("pvnode".to_string(), NOWCAST_SHARE)])
            .map(|(k, w)| (k, js::jnum(w)))
            .collect();
        let now = self.env.now();
        let zone = tz::process_tz();
        let today = tz::local_date(now, &zone);
        let ahead = |t: i64| t + 15 * 60_000 > now && t <= now + 6 * 3_600_000 && tz::local_date(t, &zone) == today;
        let with_pvnode: std::collections::HashSet<i64> =
            all["pvnode"].as_array().into_iter().flatten().filter_map(|r| js::ts_of(r.get("ts_utc"))).filter(|t| ahead(*t)).collect();
        let again: std::collections::HashMap<i64, Value> = crate::ensemble::merge_forecasts(Some(all), Some(&Value::Object(raised)))
            .into_iter()
            .filter_map(|r| Some((js::ts_of(r.get("ts_utc"))?, r)))
            .filter(|(t, _)| with_pvnode.contains(t))
            .collect();
        merged.into_iter().map(|r| js::ts_of(r.get("ts_utc")).and_then(|t| again.get(&t).cloned()).unwrap_or(r)).collect()
    }

    async fn served(&self, raw: &[Value]) -> Vec<Value> {
        match self.fog.get() {
            Some(f) => f.evaluate(raw).await.apply(raw),
            None => raw.to_vec(),
        }
    }

    /// Einzige Stelle, an der eine Prognose in den Zustand kommt.
    fn publish(&self, p: Published, served: &[Value]) {
        self.set_pv(p.state(served, json!(js::iso(self.env.now()))));
        self.inner().published = Some(p);
    }

    /// Nach neuem Wetter und viertelstündlich: Nebel neu beurteilen und die letzte Prognose, wenn sich etwas ändert, anders
    /// gedämpft noch einmal veröffentlichen. Fragt keinen Anbieter. `true`: die Prognose hat sich geändert.
    pub async fn refresh_fog(&self) -> bool {
        let Some(fog) = self.fog.get() else { return false };
        fog.daily().await;
        let _running = self.running.lock().await;
        self.republish().await
    }

    async fn republish(&self) -> bool {
        let Some(p) = self.inner().published.clone() else { return false };
        let served = self.served(&p.raw).await;
        let old = lock(&self.state).get("pv").cloned().unwrap_or(Value::Null);
        // Der Abruf bleibt so alt, wie er ist.
        let new = p.state(&served, old.get("lastFetchAt").cloned().unwrap_or(Value::Null));
        if old.get("data") == new.get("data") {
            return false;
        }
        if p.weights.is_some() {
            let from = self.env.now() - 15 * 60_000;
            let old_power: std::collections::HashMap<&str, &Value> = old
                .get("data")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|r| Some((r.get("ts_utc")?.as_str()?, r.get("power_w")?))).collect())
                .unwrap_or_default();
            let changed: Vec<Value> = served
                .iter()
                .filter(|r| js::ts_of(r.get("ts_utc")).is_some_and(|t| t > from))
                .filter(|r| r["ts_utc"].as_str().and_then(|t| old_power.get(t)) != Some(&&r["power_w"]))
                .cloned()
                .collect();
            if !changed.is_empty()
                && let Err(e) = self.store.insert_pv_forecast_batch(&combined_rows(&changed)).await
            {
                self.env.log("pv_fog_error", json!({ "step": "combined", "error": e }));
            }
        }
        self.set_pv(new);
        self.bump();
        true
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn bump(&self) {
        if let Some(b) = &self.bump {
            b();
        }
    }

    fn set_pv(&self, v: Value) {
        let mut s = lock(&self.state);
        if s.is_object() {
            s["pv"] = v;
        }
    }

    /// Plan wie `currentPlan(cfg)`.
    pub fn current_plan(&self, cfg: &Value) -> PvPlan {
        plan_pv_providers(cfg, self.p.pvlib.is_some())
    }

    fn note_plan(&self, plan: &PvPlan) {
        let fb = plan
            .fallback
            .as_ref()
            .map_or(String::new(), |f| format!("{}:{}", js::to_js_string(f.get("model")), js::to_js_string(f.get("reason"))));
        let key = format!("{}|{}|{}", plan.requested_model, plan.fetch.join(","), fb);
        {
            let mut i = self.inner();
            if i.last_plan_log_key.as_deref() == Some(key.as_str()) {
                return;
            }
            i.last_plan_log_key = Some(key);
        }
        let mut excluded = Map::new();
        if let Some(ps) = plan.providers.as_object() {
            for (k, p) in ps {
                if !js::truthy(p.get("willFetch")) {
                    excluded.insert(k.clone(), p.get("reason").cloned().unwrap_or(Value::Null));
                }
            }
        }
        self.env.log("pv_forecast_providers", json!({ "model": plan.requested_model, "active": plan.fetch, "excluded": excluded }));
        if let Some(f) = &plan.fallback {
            self.env.log_at(
                "pv_forecast_model_fallback",
                json!({ "model": f.get("model"), "reason": f.get("reason"), "hint": f.get("hint"), "using": plan.model }),
                "warn",
            );
        }
    }

    /// `runForecast()`.
    pub async fn run_forecast(&self) -> Result<(), String> {
        let cfg = self.env.cfg();
        let plan = self.current_plan(&cfg);
        self.note_plan(&plan);
        self.inner().last_plan_key = Some(plan.fetch.join(","));
        let want = |k: &str| plan.wants(k);

        if plan.fetch.is_empty() {
            self.inner().published = None;
            let reset = {
                let s = lock(&self.state);
                s.get("pv")
                    .filter(|p| p.is_object())
                    .is_some_and(|p| ["data", "model", "ensembleWeights"].iter().any(|k| p.get(*k).is_some_and(|v| !v.is_null())))
            };
            if reset {
                self.set_pv(json!({ "lastFetchAt": null, "model": null, "data": null, "confidence": 0.3, "ensembleWeights": null }));
                self.bump();
            }
        }

        let vrm = run_provider(&self.env, &self.p.vrm, want("vrm"), "pv_vrm_error").await;
        let fsolar = run_provider(&self.env, &self.p.forecast_solar, want("forecast_solar"), "pv_forecast_solar_error").await;
        let ometeo = run_provider(&self.env, &self.p.open_meteo, want("open_meteo"), "pv_open_meteo_solar_error").await;
        let pvnode = run_provider(&self.env, &self.p.pvnode, want("pvnode"), "pv_pvnode_error").await;
        let solcast = run_provider(&self.env, &self.p.solcast, want("solcast"), "pv_solcast_error").await;
        let pvlib = self.run_pvlib(&cfg, want("pvlib")).await;
        self.merge_and_publish(&cfg, &plan, Series { vrm, fsolar, ometeo, pvnode, solcast, pvlib }).await
    }

    /// Mischt die Reihen der Dienste, speichert und veröffentlicht sie.
    async fn merge_and_publish(&self, cfg: &Value, plan: &PvPlan, series: Series) -> Result<(), String> {
        let Series { vrm, fsolar, ometeo, pvnode, solcast, pvlib } = series;
        let location = crate::weather_fetch::resolve_weather_location(cfg)
            .map(|l| (js::number(l.get("lat")), js::number(l.get("lon"))))
            .filter(|(a, b)| a.is_finite() && b.is_finite());
        let slots: Vec<(&str, Vec<Value>)> = vec![
            ("pvnode", resample(&pvnode)),
            ("solcast", resample(&period_means(&solcast, location))),
            ("pvlib", resample(&pvlib)),
            ("vrm", resample(&period_means(&vrm, location))),
            ("forecast_solar", resample(&fsolar)),
            ("open_meteo", resample(&ometeo)),
        ];
        let by_slot: Map<String, Value> = slots.iter().map(|(k, v)| ((*k).to_string(), Value::Array(v.clone()))).collect();
        {
            let mut i = self.inner();
            i.last_pvnode_sig = Some(pvnode_sig_of(&slots[0].1));
            i.last_provider_slots = Some(by_slot.clone());
        }
        let present = slots.iter().filter(|(_, v)| !v.is_empty()).count();
        self.inner().nowcast_boost = cfg.pointer("/forecast/pv/correction/nowcastBoostEnabled") == Some(&json!(true));
        // Ab hier korrigiert; Schnappschüsse und `last_provider_slots` behalten die Reihen der Dienste.
        let (corrected, long) = self.corrected(&by_slot).await;
        let slots: Vec<(&str, Vec<Value>)> =
            slots.iter().map(|(k, _)| (*k, corrected.get(*k).and_then(Value::as_array).cloned().unwrap_or_default())).collect();

        let mut weights: Option<Value> = None;
        let mut updated = false;
        if present >= 2 {
            let (merged, w) = self.merged(&corrected, long).await;
            weights = Some(w);
            if !merged.is_empty() {
                let served = self.served(&merged).await;
                self.store.insert_pv_forecast_batch(&combined_rows(&served)).await?;
                // Issue #36: pvlib schreibt seine Zeilen nicht selbst (anders als VRM, Open-Meteo, Forecast.Solar, Solcast und
                // pvnode in ihren Clients). Ohne sie fehlen im Leitstand Tages-Peak, kWh, Zeit und Einzelkurve von pvlib.
                if !pvlib.is_empty() {
                    let own: Vec<Value> = pvlib
                        .iter()
                        .map(|r| {
                            let ts =
                                ["ts", "ts_utc"].iter().find_map(|k| r.get(*k).filter(|v| !v.is_null()).cloned()).unwrap_or(Value::Null);
                            json!({ "model": "pvlib", "ts_utc": ts, "power_w": r.get("power_w"), "confidence": 0.4 })
                        })
                        .collect();
                    // Zusatzzeilen: ein Fehler hier darf die schon gespeicherte Mischung nicht unveröffentlicht lassen.
                    if let Err(e) = self.store.insert_pv_forecast_batch(&own).await {
                        self.env.log("pv_pvlib_rows_error", json!({ "error": e }));
                    }
                }
                self.publish(Published::combined(merged, weights.as_ref().unwrap_or(&Value::Null)), &served);
                updated = true;
                self.bump();
            }
        }

        if !updated {
            updated = self.publish_single_provider(&slots, &pvlib, &solcast, &pvnode, &vrm, &fsolar, &ometeo).await?;
        }

        self.env.log(
            "pv_forecast_complete",
            json!({
                "model": plan.requested_model,
                "providers": plan.fetch,
                "solcastCount": solcast.len(),
                "pvlibCount": pvlib.len(),
                "forecastSolarCount": fsolar.len(),
                "openMeteoCount": ometeo.len(),
                "pvnodeCount": pvnode.len(),
                "vrmCount": vrm.len(),
                "ensembleActive": weights.is_some(),
                "ensembleWeights": weights,
            }),
        );

        self.write_forecast_snapshot(updated, by_slot).await;
        Ok(())
    }

    /// Rechnet die pvlib-Prognose (nur wenn im Anbieterplan); ein Fehler wird protokolliert und ergibt eine leere Reihe.
    async fn run_pvlib(&self, cfg: &Value, want_pvlib: bool) -> Vec<Value> {
        let mut pvlib = Vec::new();
        if let Some(engine) = self.p.pvlib.as_ref().filter(|_| want_pvlib) {
            let r: Result<Vec<Value>, String> = async {
                let mut input = build_pvlib_input(cfg, self.env.now())?;
                let now = self.env.now();
                let end = now + 72 * 3600 * 1000;
                let w = self.store.get_latest_weather(&js::iso(hour_start(now)), &js::iso(end)).await?;
                let location = input["lat"].as_f64().zip(input["lon"].as_f64());
                let quarters = radiation::quarter_rows(&w, location, true);
                self.radiation_gap.note(&self.env, "pvlib", quarters.gap);
                add_pvlib_losses(&mut input, cfg);
                if !quarters.rows.is_empty() {
                    input["weather"] = Value::Array(weather_to_input(&quarters.rows));
                }
                Ok(engine.call(&input).await?.unwrap_or_default())
            }
            .await;
            match r {
                Ok(v) => pvlib = v,
                Err(e) => self.env.log("pv_pvlib_error", json!({ "error": e })),
            }
        }
        pvlib
    }

    /// Ohne Mischung wird der erste vorhandene Dienst in der Reihenfolge pvlib, Solcast, pvnode, VRM, Forecast.Solar, Open-Meteo
    /// veröffentlicht. `true`, wenn einer veröffentlicht wurde.
    #[allow(clippy::too_many_arguments)]
    async fn publish_single_provider(
        &self,
        slots: &[(&str, Vec<Value>)],
        pvlib: &[Value],
        solcast: &[Value],
        pvnode: &[Value],
        vrm: &[Value],
        fsolar: &[Value],
        ometeo: &[Value],
    ) -> Result<bool, String> {
        // (abweichend von Node): ein einzelner Dienst wird – wie die Mischung – als 15-min-Reihe
        // veröffentlicht. Die Roh-Stunden-/30-min-/5-min-Werte zählten Abnehmer (Vermarktungsautomatik, /api/forecast)
        // je 15 min, bei Stundenwerten also nur ein Viertel der Energie (A-P15-1).
        let nn = |r: &Value, keys: &[&str]| keys.iter().find_map(|k| r.get(*k).filter(|v| !v.is_null()).cloned()).unwrap_or(Value::Null);
        if !pvlib.is_empty() {
            let rows: Vec<Value> = pvlib
                .iter()
                .map(|r| json!({ "model": "pvlib", "ts_utc": r.get("ts"), "power_w": r.get("power_w"), "confidence": 0.4 }))
                .collect();
            self.store.insert_pv_forecast_batch(&rows).await?;
            self.publish_single(slots, "pvlib", 0.4).await;
            return Ok(true);
        } else if !solcast.is_empty() {
            let rows: Vec<Value> = solcast
                .iter()
                .map(|r| json!({ "model": "solcast", "ts_utc": nn(r, &["ts", "ts_utc"]), "power_w": nn(r, &["power_w", "powerW"]), "confidence": 0.6 }))
                .collect();
            self.store.insert_pv_forecast_batch(&rows).await?;
            self.publish_single(slots, "solcast", 0.6).await;
            return Ok(true);
        } else if !pvnode.is_empty() {
            let rows: Vec<Value> = pvnode
                .iter()
                .map(|r| json!({ "model": "pvnode", "ts_utc": nn(r, &["ts_utc", "ts"]), "power_w": r.get("power_w"), "confidence": 0.5 }))
                .filter(|r| !r["ts_utc"].is_null())
                .collect();
            self.store.insert_pv_forecast_batch(&rows).await?;
            self.publish_single(slots, "pvnode", 0.5).await;
            return Ok(true);
        } else if !vrm.is_empty() {
            self.publish_single(slots, "vrm", 0.5).await;
            return Ok(true);
        } else if !fsolar.is_empty() {
            self.publish_single(slots, "forecast_solar", 0.35).await;
            return Ok(true);
        } else if !ometeo.is_empty() {
            self.publish_single(slots, "open_meteo", 0.3).await;
            return Ok(true);
        }
        Ok(false)
    }

    async fn publish_single(&self, slots: &[(&str, Vec<Value>)], model: &str, confidence: f64) {
        let raw = slots.iter().find(|(k, _)| *k == model).map(|(_, v)| v.as_slice()).unwrap_or_default();
        let served = self.served(raw).await;
        self.publish(Published::single(model, confidence, raw), &served);
        self.bump();
    }

    /// Ungedämpfte Zeilen der Viertelstunden, die gedämpft ausgeliefert wurden.
    fn raw_where_damped(&self, served: &[Value]) -> Vec<Value> {
        let Some(p) = self.inner().published.clone() else { return Vec::new() };
        let of: std::collections::HashMap<&str, f64> =
            served.iter().filter_map(|s| Some((s["ts_utc"].as_str()?, js::number(s.get("power_w"))))).collect();
        let damped = |r: &&Value| r["ts_utc"].as_str().and_then(|t| of.get(t)).is_some_and(|w| *w < js::number(r.get("power_w")));
        p.raw.iter().filter(damped).cloned().collect()
    }

    /// Schreibt die Schichten (je Dienst, ausgelieferte Prognose, an Nebeltagen dazu die ungedämpfte) als Schnappschuss, wenn die
    /// Prognose neu gesetzt wurde.
    async fn write_forecast_snapshot(&self, updated: bool, by_slot: Map<String, Value>) {
        let snaps = self.snapshots.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if updated && let Some(sn) = snaps {
            let data = lock(&self.state).pointer("/pv/data").cloned();
            let served = normalize_provider_rows(data.as_ref());
            let raw = self.raw_where_damped(&served);
            let mut layers = by_slot;
            // `merged_v0`: die Mischung ohne gelernte Korrektur, zum Vergleich.
            if self.learning.get().is_some() && layers.values().filter(|v| v.as_array().is_some_and(|a| !a.is_empty())).count() >= 2 {
                let (plain, _) =
                    merge_pv_forecasts_weighted(&Value::Object(layers.clone()), Some(self.store.as_ref()), Some(&self.env)).await;
                layers.insert(crate::forecast_snapshots::PLAIN_LAYER.into(), Value::Array(plain));
            }
            layers.insert("merged".into(), Value::Array(served));
            if let Some(v) = self.vintages.get() {
                v.record(&layers).await;
            }
            if !raw.is_empty() {
                layers.insert(crate::forecast_snapshots::RAW_LAYER.into(), Value::Array(raw));
            }
            layers.insert("ml".into(), json!([]));
            layers.insert("source".into(), json!("forecast_version_bump"));
            if let Err(e) = sn.write_snapshot(Value::Object(layers)).await {
                self.env.log("snapshots_event_error", json!({ "error": e }));
            }
        }
    }

    /// Nach dem ersten VRM-Import (abweichend von Node): ist VRM im Anbieterplan, die PV-Prognose
    /// noch einmal rechnen, damit sie nicht bis zum nächsten 6-h-Lauf auf einer leeren VRM-Tabelle sitzt.
    pub async fn rerun_after_vrm_import(&self) {
        let plan = self.current_plan(&self.env.cfg());
        if plan.wants("vrm") {
            self.full_run("pv_forecast_interval_error").await;
        }
    }

    /// Voller Lauf für einen Anlass (Start, 6-h-Takt, VRM-Import). Rechnet gerade ein anderer, wartet der Anlass, statt
    /// auszufallen (abweichend von Node). Warten mehrere, rechnet nur der erste: Sein Lauf beginnt nach allen und erledigt sie mit.
    async fn full_run(&self, err_event: &str) {
        let ticket = self.wanted.fetch_add(1, Ordering::SeqCst) + 1;
        let _running = self.running.lock().await;
        if self.covered.load(Ordering::SeqCst) < ticket {
            self.run_locked(err_event).await;
        }
    }

    /// Voller Lauf; der Aufrufer hält `running`. Erledigt sind die Anlässe erst am Ende: Bricht der Lauf ab, rechnet der nächste.
    async fn run_locked(&self, err_event: &str) {
        let upto = self.wanted.load(Ordering::SeqCst);
        if let Err(e) = self.run_forecast().await {
            self.env.log(err_event, json!({ "error": e }));
        }
        self.covered.store(upto, Ordering::SeqCst);
    }

    /// Endet die veröffentlichte PV-Prognose zu früh (oder fehlt sie)?
    fn pv_gap(&self) -> bool {
        let last = lock(&self.state)
            .pointer("/pv/data")
            .and_then(Value::as_array)
            .and_then(|a| a.last())
            .and_then(|r| ["ts_utc", "ts"].iter().find_map(|k| js::ts_of(r.get(*k))));
        last.is_none_or(|t| t < self.env.now() + PV_COVER_MS)
    }

    /// Nach einem Wetterabruf (abweichend von Node): Beim Start rechnet die PV-Prognose, bevor Wetterdaten da sind, und bliebe
    /// bis zum nächsten 6-h-Lauf leer. Fehlt noch etwas, rechnen hier nur die Dienste neu, die aus den gespeicherten Wetterdaten
    /// rechnen (pvlib, Open-Meteo); die Reihen der anderen bleiben, es geht keine Anfrage hinaus. `true`, wenn die Prognose
    /// vorher zu kurz war und jetzt reicht.
    pub async fn rerun_after_weather(&self) -> bool {
        let cfg = self.env.cfg();
        let plan = self.current_plan(&cfg);
        if !plan.wants("pvlib") && !plan.wants("open_meteo") {
            return false;
        }
        // Der erste Lauf kann noch auf einen anderen Dienst warten; danach steht fest, was fehlt.
        let _running = self.running.lock().await;
        self.rerun_from_weather(&cfg, &plan).await.unwrap_or_else(|e| {
            self.env.log("pv_forecast_interval_error", json!({ "error": e }));
            false
        })
    }

    async fn rerun_from_weather(&self, cfg: &Value, plan: &PvPlan) -> Result<bool, String> {
        let last = self.inner().last_provider_slots.clone().unwrap_or_default();
        let kept = |k: &str| last.get(k).filter(|_| plan.wants(k)).and_then(Value::as_array).cloned().unwrap_or_default();
        let gap = self.pv_gap();
        if !gap && ["pvlib", "open_meteo"].iter().all(|k| !plan.wants(k) || !kept(k).is_empty()) {
            return Ok(false);
        }
        let ometeo = run_provider(&self.env, &self.p.open_meteo, plan.wants("open_meteo"), "pv_open_meteo_solar_error").await;
        let pvlib = self.run_pvlib(cfg, plan.wants("pvlib")).await;
        if ometeo.is_empty() && pvlib.is_empty() {
            return Ok(false);
        }
        self.env.log("pv_forecast_after_weather", json!({ "pvlibCount": pvlib.len(), "openMeteoCount": ometeo.len() }));
        let series =
            Series { vrm: kept("vrm"), fsolar: kept("forecast_solar"), pvnode: kept("pvnode"), solcast: kept("solcast"), ometeo, pvlib };
        self.merge_and_publish(cfg, plan, series).await?;
        Ok(gap && !self.pv_gap())
    }

    /// `refreshPvnodeOnly()`: alle 15 min nur pvnode neu holen und – wenn sich etwas geändert hat – neu mischen.
    /// Rechnet gerade ein anderer, wartet der Nachzug; war das ein voller Lauf, ist pvnode schon gefragt.
    pub async fn refresh_pvnode_only(&self) -> Result<(), String> {
        if self.inner().last_provider_slots.is_none() {
            return Ok(());
        }
        let covered = self.covered.load(Ordering::SeqCst);
        let _running = self.running.lock().await;
        let cfg = self.env.cfg();
        let plan = self.current_plan(&cfg);
        let key = plan.fetch.join(",");
        let last = self.inner().last_plan_key.clone();
        if Some(&key) != last.as_ref() {
            let before: Vec<String> = last.filter(|l| !l.is_empty()).map(|l| l.split(',').map(String::from).collect()).unwrap_or_default();
            self.env.log("pv_forecast_setup_changed", json!({ "before": before, "after": plan.fetch }));
            self.run_locked("pv_forecast_interval_error").await;
            return Ok(());
        }
        if self.covered.load(Ordering::SeqCst) != covered {
            return Ok(());
        }
        let Some(client) = self.p.pvnode.as_ref().filter(|_| plan.wants("pvnode")) else { return Ok(()) };
        if let Err(e) = self.refresh_inner(client.as_ref(), &plan).await {
            self.env.log("ensemble_merge_error", json!({ "error": e }));
        }
        Ok(())
    }

    async fn refresh_inner(&self, client: &dyn PvProvider, plan: &PvPlan) -> Result<(), String> {
        let result = match client.fetch().await {
            Ok(r) => r.unwrap_or_default(),
            Err(e) => {
                self.env.log("pv_pvnode_error", json!({ "error": e }));
                return Ok(());
            }
        };
        let slots = resample(&result);
        if slots.is_empty() {
            return Ok(());
        }
        let sig = pvnode_sig_of(&slots);
        let baseline = {
            let i = self.inner();
            if i.last_pvnode_sig.as_deref() == Some(sig.as_str()) {
                return Ok(());
            }
            i.last_provider_slots.clone().unwrap_or_default()
        };
        let mut by_slot: Map<String, Value> = baseline.into_iter().filter(|(k, _)| plan.wants(k)).collect();
        by_slot.insert("pvnode".into(), Value::Array(slots.clone()));
        let present = by_slot.values().filter(|s| s.as_array().is_some_and(|a| !a.is_empty())).count();
        let pvnode_rows: Vec<Value> = slots
            .iter()
            .map(|r| {
                let ts = ["ts_utc", "ts"].iter().find_map(|k| r.get(*k).filter(|v| !v.is_null()).cloned()).unwrap_or(Value::Null);
                json!({ "model": "pvnode", "ts_utc": ts, "power_w": r.get("power_w"), "confidence": 0.5 })
            })
            .filter(|r| !r["ts_utc"].is_null())
            .collect();
        if present < 2 {
            self.store.insert_pv_forecast_batch(&pvnode_rows).await?;
            let (corrected, _) = self.corrected(&by_slot).await;
            let slots = corrected.get("pvnode").and_then(Value::as_array).cloned().unwrap_or_default();
            let served = self.served(&slots).await;
            self.publish(Published::single("pvnode", 0.5, &slots), &served);
            {
                let mut i = self.inner();
                i.last_provider_slots = Some(by_slot);
                i.last_pvnode_sig = Some(sig);
            }
            self.bump();
            self.env.log("pvnode_refresh_single", json!({ "slots": slots.len() }));
            return Ok(());
        }
        let (corrected, long) = self.corrected(&by_slot).await;
        let (merged, weights) = self.merged(&corrected, long).await;
        if !merged.is_empty() {
            let served = self.served(&merged).await;
            self.store.insert_pv_forecast_batch(&combined_rows(&served)).await?;
            self.store.insert_pv_forecast_batch(&pvnode_rows).await?;
            self.publish(Published::combined(merged, &weights), &served);
            {
                let mut i = self.inner();
                i.last_provider_slots = Some(by_slot);
                i.last_pvnode_sig = Some(sig);
            }
            self.bump();
            self.env.log("pvnode_refresh_merged", json!({ "slots": served.len() }));
        }
        Ok(())
    }

    /// `start()`: erster Lauf sofort, dann alle 6 h; pvnode-Nachzug alle 15 min.
    pub async fn start(self: &Arc<Self>) {
        self.full_run("pv_forecast_first_run_error").await;
        let me = Arc::clone(self);
        self.tasks.push(spawn_every(FORECAST_INTERVAL_MS, move || {
            let me = Arc::clone(&me);
            async move { me.full_run("pv_forecast_interval_error").await }
        }));
        let me = Arc::clone(self);
        self.tasks.push(spawn_every(PVNODE_REFRESH_TICK_MS, move || {
            let me = Arc::clone(&me);
            async move {
                if let Err(e) = me.refresh_pvnode_only().await {
                    me.env.log("pvnode_refresh_error", json!({ "error": e }));
                }
            }
        }));
    }

    pub fn close(&self) {
        self.tasks.close();
    }
}

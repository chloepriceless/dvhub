//! VRM-Prognose (Victron): Abruf `fetchVrmForecast` (Node `epex-fetch.js:294`, alle 2 h, erster Lauf nach 10 s) in
//! die Tabelle `vrm_forecasts`, Lesen für PV (mit Spiegel nach `pv_forecasts`) und Last (Node
//! `services/forecast/vrm-forecast.js`), Tagessummen.

use crate::env::{DbFn, Env, SharedState, Tasks, lock, spawn_every};
use crate::fetch::{Fetch, Request, node_fetch_message};
use crate::forecast_store::PvForecastWriter;
use crate::js;
use crate::tz;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const VRM_API_BASE: &str = "https://vrmapi.victronenergy.com";
pub const EMPTY_LOG_THROTTLE_MS: i64 = 15 * 60 * 1000;
pub const MIRROR_REFRESH_MS: i64 = 60 * 60 * 1000;

/// VRM-Anlage auflösen (Node `resolveVrmSiteId`, `dvhub_read::vrm_site`). Im Betrieb übersetzt [`PortSites`] über den Port
/// `vrm_site`; [`NumericSiteOnly`] ist die Rückfall-Fassung ohne Port.
#[async_trait]
pub trait VrmSiteResolver: Send + Sync {
    async fn resolve(&self, reference: &Value, token: &str) -> Result<String, String>;
}

/// Übergang: eine Zahl ist die Site-ID (wie Node), eine Portal-ID kann ohne `dvhub-read`-Port nicht übersetzt werden.
pub struct NumericSiteOnly;

#[async_trait]
impl VrmSiteResolver for NumericSiteOnly {
    async fn resolve(&self, reference: &Value, _token: &str) -> Result<String, String> {
        let s = js::to_js_string(Some(reference)).trim().to_string();
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
            Ok(s)
        } else {
            Err("VRM-Portal-ID kann noch nicht in die Site-ID übersetzt werden (P05-Port fehlt)".into())
        }
    }
}

/// `telemetryStore.writeForecastPoints(points)` (Node: eine Transaktion, Upsert je Punkt).
#[async_trait]
pub trait ForecastPointsSink: Send + Sync {
    async fn write_forecast_points(&self, points: &[Value]) -> Result<usize, String>;
}

pub const WRITE_FORECAST_POINT_SQL: &str = "
            INSERT INTO vrm_forecasts (forecast_type, ts_utc, value_w, fetched_at, forecast_for_date, source, meta_json)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (forecast_type, ts_utc, forecast_for_date)
            DO UPDATE SET value_w = EXCLUDED.value_w, fetched_at = EXCLUDED.fetched_at, source = EXCLUDED.source
          ";

/// VRM-Anlage über den Port `ctx.ports.vrm_site` (`dvhub_read::vrm_site`, Leer: nur Zahlen wie Node ohne API).
pub struct PortSites(pub dvhub_core::Slot<dyn dvhub_core::ports::VrmSiteResolver>);

#[async_trait]
impl VrmSiteResolver for PortSites {
    async fn resolve(&self, reference: &Value, token: &str) -> Result<String, String> {
        self.0.get().resolve(reference, token).await.map_err(|e| e.message)
    }
}

/// Schreiben über den Port `SlotStore` (`dvhub-store`, eine Transaktion wie Node); ohne Port direkt über die Datenbank, Punkt
/// für Punkt ohne gemeinsame Transaktion (A-P13-10).
pub struct DbPointsSink(pub DbFn, pub crate::forecast::SlotStoreFn);

#[async_trait]
impl ForecastPointsSink for DbPointsSink {
    async fn write_forecast_points(&self, points: &[Value]) -> Result<usize, String> {
        if points.is_empty() {
            return Ok(0);
        }
        if let Some(port) = (self.1)() {
            return port.write_forecast_points(points).await.map_err(crate::forecast::port_message);
        }
        let db = (self.0)().ok_or("Cannot read properties of null (reading 'connect')")?;
        let mut n = 0;
        for pt in points {
            let meta = pt.get("meta").filter(|v| js::truthy(Some(v))).map_or(Value::Null, |m| json!(js::stringify(m)));
            let p = [
                pt.get("forecastType").cloned().unwrap_or(Value::Null),
                pt.get("tsUtc").cloned().unwrap_or(Value::Null),
                pt.get("valueW").cloned().unwrap_or(Value::Null),
                pt.get("fetchedAt").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(Value::Null),
                pt.get("forecastForDate").cloned().unwrap_or(Value::Null),
                pt.get("source").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(json!("vrm")),
                meta,
            ];
            db.query(WRITE_FORECAST_POINT_SQL, &p).await.map_err(|e| e.message)?;
            n += 1;
        }
        Ok(n)
    }
}

/// Punkte einer `stats`-Antwort (`solar_yield_forecast`, `vrm_consumption_fc` als `[ms, W]`).
pub fn stats_points(data: &Value, fetched_at: &str, for_date: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for (key, kind) in [("solar_yield_forecast", "solar_yield"), ("vrm_consumption_fc", "consumption")] {
        let Some(list) = data.pointer(&format!("/records/{key}")).and_then(Value::as_array) else { continue };
        for e in list {
            if !e.is_array() {
                return Err("object is not iterable (cannot read property Symbol(Symbol.iterator))".into());
            }
            let Some(w) = e.get(1).and_then(Value::as_f64).filter(|w| w.is_finite()) else { continue };
            let t = js::ts_of(e.get(0)).ok_or("Invalid time value")?;
            out.push(json!({
                "forecastType": kind,
                "tsUtc": js::iso(t),
                "valueW": js::jnum(dvhub_types::js::math_round(w * 10.0) / 10.0),
                "fetchedAt": fetched_at,
                "forecastForDate": for_date,
                "source": "vrm",
            }));
        }
    }
    Ok(out)
}

pub struct VrmForecast {
    env: Env,
    db: DbFn,
    store: Arc<dyn PvForecastWriter>,
    fetch: Arc<dyn Fetch>,
    state: SharedState,
    sites: Arc<dyn VrmSiteResolver>,
    sink: Arc<dyn ForecastPointsSink>,
    mirrored: Mutex<HashMap<String, (f64, i64)>>,
    last_empty_log_at: Mutex<i64>,
    tasks: Tasks,
    /// Nach dem ersten Abruf mit Daten: die PV-Prognose neu rechnen lassen.
    first_import: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

fn row_slot(r: &Value) -> Value {
    let v = r.get("value_w");
    // parseFloat(x): Zahl bleibt, Text wird gelesen, sonst NaN.
    let w = match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => js::parse_float(s),
        _ => f64::NAN,
    };
    json!({ "ts_utc": js::ts_of(r.get("ts_utc")).map(js::iso), "power_w": js::jnum(dvhub_types::js::math_round(w * 10.0) / 10.0) })
}

impl VrmForecast {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        env: Env,
        db: DbFn,
        store: Arc<dyn PvForecastWriter>,
        fetch: Arc<dyn Fetch>,
        state: SharedState,
        sites: Arc<dyn VrmSiteResolver>,
        sink: Arc<dyn ForecastPointsSink>,
    ) -> Arc<Self> {
        Arc::new(Self {
            env,
            db,
            store,
            fetch,
            state,
            sites,
            sink,
            mirrored: Mutex::new(HashMap::new()),
            last_empty_log_at: Mutex::new(0),
            tasks: Tasks::default(),
            first_import: Mutex::new(None),
        })
    }

    /// Hängt einen Rückruf ein, der einmal nach dem ersten Abruf mit Daten läuft (nur dieser Prozesslauf).
    pub fn on_first_import(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.first_import.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(f);
    }

    /// `isAvailable()`: VRM-Token eingetragen.
    pub fn is_available(&self) -> bool {
        js::truthy(self.env.cfg().pointer("/telemetry/historyImport/vrmToken"))
    }

    async fn read(&self, kind: &str) -> Result<Vec<Value>, String> {
        let db = (self.db)().ok_or("no db")?;
        let sql = format!(
            "
        SELECT ts_utc, value_w
        FROM vrm_forecasts
        WHERE forecast_type = '{kind}'
          AND ts_utc >= $1
          AND source = 'vrm'
        ORDER BY ts_utc ASC
        LIMIT 288
      "
        );
        Ok(db.query(&sql, &[json!(js::iso(self.env.now()))]).await.map_err(|e| e.message)?.rows.into_iter().map(Value::Object).collect())
    }

    /// `readPvForecast()`: kommende VRM-PV-Prognose; spiegelt geänderte Werte stündlich nach `pv_forecasts` (`vrm`).
    pub async fn read_pv_forecast(&self) -> Option<Vec<Value>> {
        if (self.db)().is_none() || !self.is_available() {
            return None;
        }
        let rows = match self.read("solar_yield").await {
            Ok(r) => r,
            Err(e) => {
                self.env.log("vrm_forecast_read_error", json!({ "error": e }));
                return None;
            }
        };
        if rows.is_empty() {
            let now = self.env.now();
            let mut last = self.last_empty_log_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if now - *last >= EMPTY_LOG_THROTTLE_MS {
                *last = now;
                drop(last);
                self.env.log("vrm_forecast_read_empty", json!({ "reason": "no_solar_yield_data", "throttleMs": EMPTY_LOG_THROTTLE_MS }));
            }
            return None;
        }
        let slots: Vec<Value> = rows.iter().map(row_slot).collect();
        if self.store.is_ready() {
            let now = self.env.now();
            let fresh = |m: &HashMap<String, (f64, i64)>, s: &Value| {
                let k = s["ts_utc"].as_str().unwrap_or("");
                let p = js::number(s.get("power_w"));
                m.get(k).is_some_and(|(w, at)| *w == p && now - at >= 0 && now - at < MIRROR_REFRESH_MS)
            };
            let snapshot = self.mirrored.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            let mirror_rows: Vec<Value> = slots
                .iter()
                .filter(|s| !fresh(&snapshot, s))
                .map(|s| json!({ "model": "vrm", "ts_utc": s["ts_utc"], "power_w": s["power_w"], "confidence": 0.6 }))
                .collect();
            if !mirror_rows.is_empty() {
                match self.store.write_pv_forecasts(&mirror_rows).await {
                    Ok(()) => {
                        let mut next = HashMap::new();
                        for s in &slots {
                            let k = s["ts_utc"].as_str().unwrap_or("").to_string();
                            let v = if fresh(&snapshot, s) { snapshot.get(&k).copied() } else { Some((js::number(s.get("power_w")), now)) };
                            if let Some(v) = v {
                                next.insert(k, v);
                            }
                        }
                        *self.mirrored.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = next;
                    }
                    Err(e) => self.env.log("vrm_forecast_persist_error", json!({ "error": e, "rows": mirror_rows.len() })),
                }
            }
        }
        Some(slots)
    }

    /// `readLoadForecast()`.
    pub async fn read_load(&self) -> Option<Vec<Value>> {
        if (self.db)().is_none() || !self.is_available() {
            return None;
        }
        match self.read("consumption").await {
            Ok(r) if r.is_empty() => None,
            Ok(r) => Some(r.iter().map(row_slot).collect()),
            Err(e) => {
                self.env.log("vrm_forecast_load_error", json!({ "error": e }));
                None
            }
        }
    }

    /// `readDailyTotals()` → `{today, tomorrow}` mit kWh und Slot-Zahl für PV und Last.
    pub async fn read_daily_totals(&self) -> Option<Value> {
        let db = (self.db)()?;
        // Abfrage und Zuordnung müssen dieselbe Uhr und dieselbe Anlagenzone verwenden.
        let zone = dvhub_config::system_timezone::effective_time_zone(&self.env.cfg());
        let start = tz::set_local_hms(self.env.now(), &zone, 0, 0, 0, 0);
        let end = tz::add_local_days(start, &zone, 2);
        let args = [json!(zone), json!(js::iso(start)), json!(js::iso(end))];
        let r = match db.query(DAILY_TOTALS_SQL, &args).await {
            Ok(r) => r,
            Err(e) => {
                self.env.log("vrm_daily_totals_error", json!({ "error": e.message }));
                return None;
            }
        };
        let today = tz::local_date(start, &zone);
        // Folgetag als Kalendertag: +24 h trifft am 25.10. den gleichen, am Abend vor der
        // Frühjahrsumstellung den übernächsten Tag. Node (vrm-forecast.js:203–218) rechnet +24 h.
        let tomorrow = tz::local_date(tz::add_local_days(start, &zone, 1), &zone);
        let blank = || json!({ "pvKwh": 0, "loadKwh": 0, "pvSlots": 0, "loadSlots": 0 });
        let mut out = json!({ "today": blank(), "tomorrow": blank() });
        for row in &r.rows {
            let day: String = row
                .get("day_local")
                .filter(|v| js::truthy(Some(v)))
                .map_or_else(String::new, |v| js::to_js_string(Some(v)))
                .chars()
                .take(10)
                .collect();
            let bucket = if day == today {
                "today"
            } else if day == tomorrow {
                "tomorrow"
            } else {
                continue;
            };
            let or0 = |v: Option<&Value>| {
                let n = js::number(v);
                if n.is_nan() { 0.0 } else { n }
            };
            let kwh = or0(row.get("kwh"));
            let slots = or0(row.get("slots"));
            let b = &mut out[bucket];
            match row.get("forecast_type").and_then(Value::as_str) {
                Some("solar_yield") => {
                    b["pvKwh"] = js::jnum(kwh);
                    b["pvSlots"] = js::jnum(slots);
                }
                Some("consumption") => {
                    b["loadKwh"] = js::jnum(kwh);
                    b["loadSlots"] = js::jnum(slots);
                }
                _ => {}
            }
        }
        Some(out)
    }

    /// `fetchVrmForecast()`: heute, morgen, übermorgen (Ortszeit) von der VRM-API holen und ablegen.
    pub async fn fetch_vrm_forecast(&self) {
        let cfg = self.env.cfg();
        let hi = cfg.pointer("/telemetry/historyImport");
        let g = |k: &str| hi.and_then(|h| h.get(k)).filter(|v| js::truthy(Some(v)));
        let (Some(_), Some(portal), Some(token)) = (g("enabled"), g("vrmPortalId"), g("vrmToken")) else { return };
        if (self.db)().is_none() {
            return; // Node: `ctx.telemetryStore?.writeForecastPoints` fehlt ohne Telemetrie
        }
        let token = js::to_js_string(Some(token));
        let site = match self.sites.resolve(portal, &token).await {
            Ok(s) => s,
            Err(e) => {
                self.env.log("vrm_forecast_error", json!({ "stage": "site_id", "error": e }));
                return;
            }
        };
        let now = self.env.now();
        let fetched_at = js::iso(now);
        let mut http_error: Option<(i64, u16)> = None;
        let mut total = 0usize;
        // Node stellt die Prozesszeit auf `schedule.timezone`: hier die Zone der Anlage, nicht
        // die Umgebungsvariable `TZ` – sonst weicht der Schlüssel `forecast_for_date` von dem der Node-Datenbank ab.
        let zone = dvhub_config::system_timezone::effective_time_zone(&cfg);
        for off in 0..3i64 {
            let start = tz::add_local_days(tz::set_local_hms(now, &zone, 0, 0, 0, 0), &zone, off);
            let end = tz::set_local_hms(start, &zone, 23, 59, 59, 999);
            let for_date = js::iso(start)[..10].to_string();
            let r: Result<(), String> = async {
                let q = js::form_urlencode(&[
                    ("type", "forecast"),
                    ("start", &start.div_euclid(1000).to_string()),
                    ("end", &end.div_euclid(1000).to_string()),
                ]);
                let url = format!("{VRM_API_BASE}/v2/installations/{}/stats?{q}", js::encode_uri_component(&site));
                let req = Request::get(url, 15_000)
                    .header("accept", "application/json")
                    .header("x-authorization", format!("Token {token}"))
                    .follow();
                let res = self.fetch.fetch(req).await.map_err(|e| node_fetch_message(&e))?;
                if !res.ok() {
                    http_error.get_or_insert((off, res.status));
                    return Ok(());
                }
                let data = js::json_parse(&res.text())?;
                if !js::truthy(data.get("success")) || !js::truthy(data.get("records")) {
                    return Ok(());
                }
                let points = stats_points(&data, &fetched_at, &for_date)?;
                if !points.is_empty() {
                    total += self.sink.write_forecast_points(&points).await?;
                }
                Ok(())
            }
            .await;
            if let Err(e) = r {
                self.env.log("vrm_forecast_error", json!({ "dayOffset": off, "error": e }));
            }
        }
        if total > 0 {
            self.env.log("vrm_forecast_ok", json!({ "upserted": total }));
            let hook = self.first_import.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
            if let Some(f) = hook {
                f();
            }
        }
        if let Some((off, st)) = http_error {
            self.env.log("vrm_forecast_error", json!({ "stage": "stats", "dayOffset": off, "error": format!("VRM HTTP {st}") }));
        }
        let mut s = lock(&self.state);
        if let Some(m) = s.as_object_mut() {
            m.insert("lastFetchAt".into(), json!(fetched_at));
            m.insert("lastUpserted".into(), json!(total));
        }
    }

    /// Takt wie `epex-fetch.js start()`: erster Abruf nach 10 s, dann alle 2 h.
    pub fn start(self: &Arc<Self>) {
        let me = Arc::clone(self);
        self.tasks.push(tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            me.fetch_vrm_forecast().await;
        }));
        let me = Arc::clone(self);
        self.tasks.push(spawn_every(2 * 3600 * 1000, move || {
            let me = Arc::clone(&me);
            async move { me.fetch_vrm_forecast().await }
        }));
    }

    pub fn close(&self) {
        self.tasks.close();
    }
}

#[async_trait]
impl crate::load_forecast::VrmLoad for VrmForecast {
    fn is_available(&self) -> bool {
        VrmForecast::is_available(self)
    }
    async fn read_load_forecast(&self) -> Result<Option<Vec<Value>>, String> {
        Ok(self.read_load().await)
    }
}

pub const DAILY_TOTALS_SQL: &str = "
        SELECT
          forecast_type,
          to_char((ts_utc AT TIME ZONE $1::text)::date, 'YYYY-MM-DD') AS day_local,
          ROUND((SUM(value_w) / 1000.0)::numeric, 2) AS kwh,
          COUNT(*) AS slots
        FROM vrm_forecasts
        WHERE source = 'vrm'
          AND forecast_type IN ('solar_yield', 'consumption')
          AND ts_utc >= $2::timestamptz
          AND ts_utc < $3::timestamptz
        GROUP BY forecast_type, day_local
      ";

//! Tägliche Prognose-Schnappschüsse (Node `services/forecast/forecast-snapshots.js` @84694cce): der erste Stand
//! eines Tages je Schicht (pvnode, solcast, …, merged) wird in `forecast_snapshots` festgehalten; ereignisgesteuert
//! nach jeder neuen PV-Prognose, Rückfall täglich 00:05 Ortszeit.

use crate::env::{Env, Tasks};
use crate::js;
use crate::sql::Rows;
use crate::tz;
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

/// `merged` = wie ausgeliefert.
pub const LAYERS: [&str; 8] = ["pvnode", "solcast", "pvlib", "vrm", "forecast_solar", "open_meteo", "merged", "ml"];
/// Nur 1.1 und nur für gedämpfte Viertelstunden an Nebeltagen: `merged` ohne Dämpfung ([`crate::fog_guard`]).
pub const RAW_LAYER: &str = "merged_raw";
/// Nur 1.1: die Mischung ohne gelernte Korrektur, zum Vergleich mit `merged`.
pub const PLAIN_LAYER: &str = "merged_v0";

pub const EXISTING_SQL: &str = "SELECT 1 FROM forecast_snapshots
          WHERE forecast_date = $1 AND layer = 'merged'
          LIMIT 1";

/// Ablage-Seite (Node `store.isReady`, `store.query`, `store.insertSnapshot`).
#[async_trait]
pub trait SnapshotStore: Send + Sync {
    /// `None` = keine `isReady`-Methode (gilt als bereit).
    fn is_ready(&self) -> Option<bool>;
    async fn query(&self, sql: &str, params: &[Value]) -> Result<Rows, String>;
    async fn insert_snapshot(&self, row: &Value) -> Result<(), String>;
}

#[async_trait]
impl SnapshotStore for crate::forecast_store::ForecastStore {
    fn is_ready(&self) -> Option<bool> {
        Some(crate::forecast_store::ForecastStore::is_ready(self))
    }
    async fn query(&self, sql: &str, params: &[Value]) -> Result<Rows, String> {
        crate::forecast_store::ForecastStore::query(self, sql, params).await.map_err(|e| e.message)
    }
    async fn insert_snapshot(&self, row: &Value) -> Result<(), String> {
        crate::forecast_store::ForecastStore::insert_snapshot(self, row).await.map(|_| ()).map_err(|e| e.message)
    }
}

/// `forecastService.getCurrentForecasts()`.
#[async_trait]
pub trait CurrentForecasts: Send + Sync {
    async fn get_current_forecasts(&self) -> Result<Value, String>;
}

fn derive_target_date(ts: &Value) -> Option<String> {
    if !js::truthy(Some(ts)) {
        return None;
    }
    if let Value::String(s) = ts
        && s.encode_utf16().count() >= 10
    {
        return Some(s.chars().take(10).collect());
    }
    js::ts_of(Some(ts)).map(|t| js::iso(t)[..10].to_string())
}

pub struct ForecastSnapshots {
    env: Env,
    store: Arc<dyn SnapshotStore>,
    service: Mutex<Option<Arc<dyn CurrentForecasts>>>,
    last: Mutex<Option<String>>,
    tasks: Tasks,
    /// Zone für 00:05 (Node: Ortszeit des Prozesses).
    pub tz: String,
}

impl ForecastSnapshots {
    pub fn new(env: Env, store: Arc<dyn SnapshotStore>) -> Arc<Self> {
        Arc::new(Self { env, store, service: Mutex::new(None), last: Mutex::new(None), tasks: Tasks::default(), tz: tz::process_tz() })
    }

    pub fn set_forecast_service(&self, s: Arc<dyn CurrentForecasts>) {
        *self.service.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(s);
    }

    fn last(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `getLastSnapshotForecastDate()`.
    pub fn last_snapshot_forecast_date(&self) -> Option<String> {
        self.last().clone()
    }

    fn today_utc(&self) -> String {
        js::iso(self.env.now())[..10].to_string()
    }

    /// `writeSnapshot(params)`.
    pub async fn write_snapshot(&self, params: &Value) -> Value {
        let source = params.get("source");
        if let Some(s) = source.and_then(Value::as_str).filter(|s| *s == "nowcast" || *s == "pvnode-nowcast") {
            self.env.log("snapshots_skip_nowcast", json!({ "source": s }));
            return json!({ "ok": false, "reason": "nowcast_source_not_allowed" });
        }
        let fd =
            params.get("forecast_date").filter(|v| js::truthy(Some(v))).map_or_else(|| self.today_utc(), |v| js::to_js_string(Some(v)));
        if self.last().as_deref() == Some(fd.as_str()) {
            self.env.log("snapshots_skip_already_written_memory", json!({ "forecastDate": fd }));
            return json!({ "ok": true, "skipped": true, "forecastDate": fd });
        }
        if self.store.is_ready() == Some(false) {
            self.env.log("snapshots_skip_db_not_ready", json!({ "forecastDate": fd }));
            return json!({ "ok": false, "reason": "db_not_ready" });
        }
        match self.store.query(EXISTING_SQL, &[json!(fd)]).await {
            Ok(r) if r.row_count > 0 || !r.rows.is_empty() => {
                *self.last() = Some(fd.clone());
                self.env.log("snapshots_skip_existing_db", json!({ "forecastDate": fd }));
                return json!({ "ok": true, "skipped": true, "forecastDate": fd });
            }
            Ok(_) => {}
            Err(e) => self.env.log("snapshots_idempotency_query_error", json!({ "error": e })),
        }
        let mut written = 0usize;
        let mut skipped = 0usize;
        let layers: Vec<&str> = LAYERS
            .into_iter()
            .chain(params.get(RAW_LAYER).map(|_| RAW_LAYER))
            .chain(params.get(PLAIN_LAYER).map(|_| PLAIN_LAYER))
            .collect();
        for layer in layers.iter().copied() {
            let Some(Value::Array(slots)) = params.get(layer) else { continue };
            for slot in slots {
                let ts = ["ts_utc", "ts"].iter().find_map(|k| slot.get(*k).filter(|v| !v.is_null())).or_else(|| slot.get("start"));
                let pw = js::number(slot.get("power_w").filter(|v| !v.is_null()).or_else(|| slot.get("powerW")));
                let Some(ts) = ts.filter(|t| js::truthy(Some(t)) && pw.is_finite()) else {
                    skipped += 1;
                    continue;
                };
                let Some(target) = derive_target_date(ts) else {
                    skipped += 1;
                    continue;
                };
                let slot_utc = match ts {
                    Value::String(s) => s.clone(),
                    other => js::ts_of(Some(other)).map_or_else(String::new, js::iso),
                };
                let row =
                    json!({ "forecast_date": fd, "target_date": target, "slot_utc": slot_utc, "layer": layer, "power_w": js::jnum(pw) });
                match self.store.insert_snapshot(&row).await {
                    Ok(()) => written += 1,
                    Err(e) => self.env.log("snapshots_insert_error", json!({ "layer": layer, "error": e })),
                }
            }
        }
        *self.last() = Some(fd.clone());
        self.env.log(
            "snapshots_written",
            json!({
                "forecastDate": fd,
                "slotsWritten": written,
                "slotsSkipped": skipped,
                "layers": layers,
                "source": source.filter(|v| !v.is_null()).cloned().unwrap_or(json!("event_driven")),
            }),
        );
        json!({ "ok": true, "forecastDate": fd, "slotsWritten": written })
    }

    /// `writeTodaySnapshot(source)`: Rückfall, falls heute noch nichts geschrieben wurde.
    pub async fn write_today_snapshot(&self, source: &str) -> Value {
        let today = self.today_utc();
        if self.last().as_deref() == Some(today.as_str()) {
            self.env.log("snapshots_recovery_skip_already_done", json!({ "forecastDate": today }));
            return json!({ "ok": true, "skipped": true, "forecastDate": today });
        }
        let svc = self.service.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let Some(svc) = svc else {
            self.env.log("snapshots_recovery_skip_no_forecast_service", json!({}));
            return json!({ "ok": false, "reason": "forecast_service_unavailable" });
        };
        let current = match svc.get_current_forecasts().await {
            Ok(c) => c,
            Err(e) => {
                self.env.log("snapshots_recovery_error", json!({ "error": e }));
                return json!({ "ok": false, "reason": "forecast_service_error" });
            }
        };
        let mut p: Map<String, Value> = current.as_object().cloned().unwrap_or_default();
        p.insert("source".into(), json!(source));
        self.write_snapshot(&Value::Object(p)).await
    }

    /// `start()`: erster Rückfall-Lauf um 00:05 Ortszeit, dann alle 24 h.
    pub fn start(self: &Arc<Self>) {
        let now = self.env.now();
        let mut next = tz::set_local_hms(now, &self.tz, 0, 5, 0, 0);
        if next <= now {
            next = tz::add_local_days(next, &self.tz, 1);
        }
        let delay = next - now;
        let me = Arc::clone(self);
        self.tasks.push(tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(u64::try_from(delay).unwrap_or(0))).await;
            loop {
                me.write_today_snapshot("scheduler_recovery").await;
                tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
            }
        }));
        self.env.log("snapshots_started", json!({ "nextRunInMs": delay, "role": "recovery_fallback" }));
    }

    pub fn close(&self) {
        self.tasks.close();
    }
}

#[async_trait]
impl crate::pv_forecast::SnapshotSink for ForecastSnapshots {
    async fn write_snapshot(&self, layers: Value) -> Result<(), String> {
        ForecastSnapshots::write_snapshot(self, &layers).await;
        Ok(())
    }
}

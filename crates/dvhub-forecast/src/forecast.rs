//! Prognose-Dienst (Node `services/forecast/index.js` @84694cce, Verdrahtung wie `server.js`): Zustand
//! `state.forecast`, Ablage, Wetter (Open-Meteo/MQTT), PV-Dienste, PV-Prognose, Last, Genauigkeit, Schnappschüsse,
//! pvnode-Kontingent, Inspektor, VRM-Prognose; `buildForecastResponse` und `forecastVersion`.

use crate::accuracy_tracker::AccuracyTracker;
use crate::env::{Bump, DbFn, Env, SharedState, Tasks, initial_forecast_state, lock, spawn_every};
use crate::fetch::Fetch;
use crate::fog_guard::{DbFog, FogGuard};
use crate::forecast_snapshots::ForecastSnapshots;
use crate::forecast_solar::ForecastSolar;
use crate::forecast_store::ForecastStore;
use crate::inspector::{Inspector, LoadActuals};
use crate::js;
use crate::load_forecast::{LoadForecast, Served};
use crate::mqtt_weather::MqttWeather;
use crate::open_meteo_archive::{ARCHIVE_SOURCE, backfill_observed_ghi, compute_backfill_windows};
use crate::open_meteo_solar::OpenMeteoSolar;
use crate::pv_forecast::{PvForecast, PvProvider, PvProviders};
use crate::pv_intraday_correction;
use crate::pv_learning::PvLearning;
use crate::pv_provider_setup::plan_pv_providers;
use crate::pvnode_client::PvnodeClient;
use crate::pvnode_quota::PvnodeQuota;
use crate::solcast_client::SolcastClient;
use crate::tz;
use crate::vrm_forecast::{DbPointsSink, VrmForecast, VrmSiteResolver};
use crate::weather_fetch::WeatherFetch;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Port `SlotStore` (`dvhub-store`) zum Abrufzeitpunkt; `None` = nicht da (Leer-Port oder keine Datenbank).
pub type SlotStoreFn = Arc<dyn Fn() -> Option<Arc<dyn dvhub_core::ports::SlotStore>> + Send + Sync>;

/// Ohne Port (Tests, Leer-Umsetzung).
pub fn no_slot_store() -> SlotStoreFn {
    Arc::new(|| None)
}

/// Port-Fehler als Node-Text (die Ablage liefert die Datenbank-Meldung in `Unavailable`).
pub fn port_message(e: dvhub_core::ports::PortError) -> String {
    match e {
        dvhub_core::ports::PortError::Unavailable(m) => m,
        other => other.to_string(),
    }
}

/// Gemessene Werte aus `energy_slots_15m` (Node `telemetryStore.listPvActualSlots` / `listLoadActualSlots`): über den
/// Port `SlotStore` (`dvhub-store`); ohne Port direkt über die Datenbank (gleiche Abfrage).
pub struct DbActuals {
    pub db: DbFn,
    pub slots: SlotStoreFn,
}

pub const ACTUAL_SLOTS_SQL: &str = "
        SELECT slot_start_utc, value_num, source_kind
        FROM energy_slots_15m
        WHERE series_key = $3
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
        ORDER BY slot_start_utc ASC, source_kind ASC
      ";

impl DbActuals {
    /// `[{start, powerW}]` je Slot (kWh/15 min × 4000), `local_live` vor `vrm_import`.
    pub async fn list(&self, series: &str, from: &Value, to: &Value) -> Result<Vec<Value>, String> {
        if let Some(port) = (self.slots)() {
            // Node `isoTimestamp(start)`: ungültig → `RangeError: Invalid time value`.
            let iso = |v: &Value| js::ts_of(Some(v)).map(js::iso).ok_or_else(|| "Invalid time value".to_string());
            return port.list_actual_slots(series, &iso(from)?, &iso(to)?).await.map_err(port_message);
        }
        let db = (self.db)().ok_or("Cannot read properties of null (reading 'query')")?;
        let iso = |v: &Value| js::ts_of(Some(v)).map_or(Value::Null, |t| json!(js::iso(t)));
        let r = db.query(ACTUAL_SLOTS_SQL, &[iso(from), iso(to), json!(series)]).await.map_err(|e| e.message)?;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for row in &r.rows {
            let Some(t) = js::ts_of(row.get("slot_start_utc")) else { continue };
            if seen.insert(t) {
                out.push(json!({ "start": js::iso(t), "powerW": js::jnum(js::number(row.get("value_num")) * 4000.0) }));
            }
        }
        Ok(out)
    }
}

#[async_trait]
impl LoadActuals for DbActuals {
    async fn list_load_actual_slots(&self, from: &Value, to: &Value) -> Result<Vec<Value>, String> {
        self.list("load_power_w", from, to).await
    }
}

struct Prov<F>(F);
#[async_trait]
impl<F, Fut> PvProvider for Prov<F>
where
    F: Fn() -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<Option<Vec<Value>>, String>> + Send,
{
    async fn fetch(&self) -> Result<Option<Vec<Value>>, String> {
        (self.0)().await
    }
}

fn prov<F, Fut>(f: F) -> Arc<dyn PvProvider>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Option<Vec<Value>>, String>> + Send + 'static,
{
    Arc::new(Prov(f))
}

/// Haken des Dienstes nach außen (Lizenz-Kappung, Day-Ahead-Reihe, Zustand veröffentlichen).
#[derive(Clone)]
pub struct Hooks {
    /// Node `ctx.licenseService.getCapKwp()` (`None` = keine Kappung).
    pub cap_kwp: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
    /// Node `state.epex.data`.
    pub epex_data: Arc<dyn Fn() -> Value + Send + Sync>,
    /// Zustand `state.forecast` sichtbar machen (Scheibe `forecast`).
    pub publish: Arc<dyn Fn(&Value) + Send + Sync>,
    /// Hat die Ablage gemessene Werte (Node `ctx.telemetryStore`)?
    pub has_telemetry: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Ist die Datenbank eingerichtet (Node `telemetryReady`)?
    pub db_ready: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Node `ctx.curtailmentService.recalibrate({calFrom, calTo})` (`dvhub-actuators`); `None` = nicht da.
    pub recalibrate: Option<Recalibrate>,
    /// Port `SlotStore` (`dvhub-store`): gemessene Slots und VRM-Prognose-Ablage.
    pub slot_store: SlotStoreFn,
    /// Port `ForecastAgeSink` (Node `services/forecast/index.js:449-459`): den Gauge `forecastAgeSeconds` bei jedem
    /// Bau einer Prognose-Antwort setzen; `dvhub-api` (über `serve`) liefert die Umsetzung,
    /// [`dvhub_core::ports::NoForecastAgeSink`] sonst.
    pub forecast_age: Arc<dyn dvhub_core::ports::ForecastAgeSink>,
    /// Port `EosReplan`: neuen Plan anstoßen (Anlass).
    pub replan: Arc<dyn Fn(&str) + Send + Sync>,
    /// Was die Erzeugung gerade begrenzen kann: `{ctrl, victron, eebus, feedInLimitW}`.
    pub live: Arc<dyn Fn() -> Value + Send + Sync>,
}

/// `recalibrate(calFrom, calTo)` → Ergebnis in Node-Form (`{ok, trustedBins, sampleCount}`) oder Fehlertext.
pub type Recalibrate =
    Arc<dyn Fn(String, String) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, String>> + Send>> + Send + Sync>;

impl Default for Hooks {
    fn default() -> Self {
        Self {
            cap_kwp: Arc::new(|| None),
            epex_data: Arc::new(|| Value::Null),
            publish: Arc::new(|_| {}),
            has_telemetry: Arc::new(|| false),
            db_ready: Arc::new(|| true),
            recalibrate: None,
            slot_store: no_slot_store(),
            forecast_age: Arc::new(dvhub_core::ports::NoForecastAgeSink),
            replan: Arc::new(|_| {}),
            live: Arc::new(|| Value::Null),
        }
    }
}

pub struct ForecastRuntime {
    pub env: Env,
    pub state: SharedState,
    version: Arc<AtomicU64>,
    pub db: DbFn,
    pub fetch: Arc<dyn Fetch>,
    pub store: Arc<ForecastStore>,
    pub weather: Arc<WeatherFetch>,
    pub mqtt: Arc<MqttWeather>,
    pub solcast: Arc<SolcastClient>,
    pub forecast_solar: Arc<ForecastSolar>,
    pub vrm: Arc<VrmForecast>,
    pub open_meteo: Arc<OpenMeteoSolar>,
    pub pvnode: Arc<PvnodeClient>,
    pub quota: Arc<PvnodeQuota>,
    pub pv: Arc<PvForecast>,
    pub load: Arc<LoadForecast>,
    pub accuracy: Arc<AccuracyTracker>,
    pub snapshots: Arc<ForecastSnapshots>,
    pub fog: Arc<FogGuard>,
    pub inspector: Inspector,
    pub learning: Arc<PvLearning>,
    /// Zustand der PV-Tageskorrektur (Hysterese, Schnee-Übertrag), nur im Speicher.
    intraday: std::sync::Mutex<Option<pv_intraday_correction::State>>,
    pub actuals: Arc<DbActuals>,
    pub hooks: Hooks,
    /// Zugriff ins Heimnetz für die EOS-Probe; `None` (Tests) = der Internet-Zugriff `fetch`.
    pub lan_fetch: std::sync::Mutex<Option<Arc<dyn Fetch>>>,
    /// Letzte `buildForecastResponse()`-Antwort für den synchronen Port `ForecastSource::forecast_response`.
    last_response: std::sync::Mutex<Option<Value>>,
    tasks: Tasks,
}

impl ForecastRuntime {
    /// `createForecastService(ctx)` + die Teile aus `server.js` (Kontingent, Schnappschüsse, Inspektor).
    pub fn new(env: Env, db: DbFn, fetch: Arc<dyn Fetch>, total_mb: u64, sites: Arc<dyn VrmSiteResolver>, hooks: Hooks) -> Arc<Self> {
        let state: SharedState = Arc::new(std::sync::Mutex::new(initial_forecast_state(total_mb)));
        env.log("forecast_init", json!({ "totalMB": total_mb, "pythonAvailable": true }));
        let version = Arc::new(AtomicU64::new(0));
        let bump: Bump = {
            let (v, st, publish) = (Arc::clone(&version), Arc::clone(&state), Arc::clone(&hooks.publish));
            Arc::new(move || {
                v.fetch_add(1, Ordering::SeqCst);
                let snap = lock(&st).clone();
                publish(&snap);
            })
        };
        let store = Arc::new(ForecastStore::new(env.clone()));
        let weather = WeatherFetch::new(env.clone(), Arc::clone(&fetch), Arc::clone(&store), Arc::clone(&state), Arc::clone(&bump));
        let mqtt = MqttWeather::new(env.clone(), store.clone(), Arc::clone(&state), Arc::clone(&bump));
        let solcast =
            Arc::new(SolcastClient::new(env.clone(), Arc::clone(&fetch), Arc::clone(&store), Arc::clone(&state), Arc::clone(&bump)));
        let forecast_solar = Arc::new(ForecastSolar::new(env.clone(), Arc::clone(&fetch), Arc::clone(&store)));
        let vrm = VrmForecast::new(
            env.clone(),
            Arc::clone(&db),
            store.clone(),
            Arc::clone(&fetch),
            Arc::clone(&state),
            sites,
            Arc::new(DbPointsSink(Arc::clone(&db), Arc::clone(&hooks.slot_store))),
        );
        let open_meteo = Arc::new(OpenMeteoSolar::new(env.clone(), Arc::clone(&store)));
        // Node `createPvnodeClient(ctx, { store })`: ohne Kontingent-Dienst (zählt über die Ablage).
        let pvnode = Arc::new(PvnodeClient::new(env.clone(), Arc::clone(&fetch), Arc::clone(&store), None));
        let providers = PvProviders {
            pvnode: Some({
                let c = Arc::clone(&pvnode);
                prov(move || {
                    let c = Arc::clone(&c);
                    async move { c.fetch_forecast().await }
                })
            }),
            solcast: Some({
                let c = Arc::clone(&solcast);
                prov(move || {
                    let c = Arc::clone(&c);
                    async move { Ok(c.fetch_pv_forecast().await) }
                })
            }),
            vrm: Some({
                let c = Arc::clone(&vrm);
                prov(move || {
                    let c = Arc::clone(&c);
                    async move { Ok(c.read_pv_forecast().await) }
                })
            }),
            forecast_solar: Some({
                let c = Arc::clone(&forecast_solar);
                prov(move || {
                    let c = Arc::clone(&c);
                    async move { Ok(c.fetch_forecast().await) }
                })
            }),
            open_meteo: Some({
                let c = Arc::clone(&open_meteo);
                prov(move || {
                    let c = Arc::clone(&c);
                    async move { Ok(c.generate_forecast().await) }
                })
            }),
            // Statt `pythonBridge.call(pv_forecast.py)`: die native pvlib-Teilmenge (A-P13-1), immer „vorhanden“.
            pvlib: Some(Arc::new(crate::pvlib::NativePvlib::new(env.clone()))),
        };
        let pv = PvForecast::new(env.clone(), Arc::clone(&state), Some(Arc::clone(&bump)), store.clone(), providers);
        let load = LoadForecast::new(
            env.clone(),
            Arc::clone(&db),
            Arc::clone(&store),
            Arc::clone(&state),
            Arc::clone(&bump),
            Some(vrm.clone() as Arc<dyn crate::load_forecast::VrmLoad>),
            None,
        );
        let accuracy = {
            let st = Arc::clone(&state);
            let db2 = Arc::clone(&db);
            Arc::new(AccuracyTracker::new(
                env.clone(),
                Arc::clone(&store),
                Arc::new(move || db2().is_some()),
                Arc::new(move |ft: &str, c: f64| {
                    if let Some(o) = lock(&st).get_mut(ft).filter(|o| js::truthy(Some(o))).and_then(Value::as_object_mut) {
                        o.insert("confidence".into(), js::jnum(c));
                    }
                }),
            ))
        };
        let quota = Arc::new(PvnodeQuota::new(env.clone(), store.clone()));
        let snapshots = ForecastSnapshots::new(env.clone(), store.clone());
        pv.set_snapshots(snapshots.clone());
        let actuals = Arc::new(DbActuals { db: Arc::clone(&db), slots: Arc::clone(&hooks.slot_store) });
        let fog = FogGuard::new(env.clone(), Arc::new(DbFog { store: Arc::clone(&store), actuals: Arc::clone(&actuals) }));
        pv.set_fog(Arc::clone(&fog));
        let learning = PvLearning::new(env.clone(), Arc::clone(&store));
        pv.set_learning(Arc::clone(&learning));
        pv.set_vintages(Arc::new(crate::pv_vintages::PvVintages::new(env.clone(), Arc::clone(&store))));
        weather.set_fog(Arc::clone(&fog));
        pvnode.set_weather_sink(Arc::clone(&fog));
        let has_tel = Arc::clone(&hooks.has_telemetry);
        let plan_cfg = env.clone();
        let inspector = Inspector::new(
            env.clone(),
            Some(Arc::clone(&state)),
            Some(store.clone()),
            has_tel().then(|| actuals.clone() as Arc<dyn LoadActuals>),
            Some(Arc::new(move || plan_pv_providers(&plan_cfg.cfg(), true).to_json())),
        )
        .with_learning(Arc::clone(&learning));
        let rt = Arc::new(Self {
            env,
            state,
            version,
            db,
            fetch,
            store,
            weather,
            mqtt,
            solcast,
            forecast_solar,
            vrm,
            open_meteo,
            pvnode,
            quota,
            pv,
            load,
            accuracy,
            snapshots,
            fog,
            inspector,
            learning,
            intraday: std::sync::Mutex::new(None),
            actuals,
            hooks,
            lan_fetch: std::sync::Mutex::new(None),
            last_response: std::sync::Mutex::new(None),
            tasks: Tasks::default(),
        });
        // Node `forecastService` hat kein `getCurrentForecasts` → der 00:05-Rückfall meldet
        // `forecast_service_unavailable`; maßgeblich ist der Schreibweg nach jedem `bumpForecastVersion`.
        rt
    }

    /// `forecastVersion` (zählt jede neue Prognose).
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    /// `pvProviderPlan()` (pvlib ist in 1.1 immer verfügbar: native Teilmenge statt Python-Brücke).
    pub fn pv_provider_plan(&self) -> Value {
        plan_pv_providers(&self.env.cfg(), true).to_json()
    }

    /// `start()` (nach `telemetryReady`): Schema, Teildienste, GHI-Nachholen nach 25 s und täglich; danach
    /// `forecastSnapshots.start()`.
    pub async fn start(self: &Arc<Self>) {
        // Node wartet auf `telemetryReady` (Datenbank eingerichtet oder ohne Telemetrie fertig).
        for _ in 0..600 {
            if (self.hooks.db_ready)() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        if let Some(db) = (self.db)() {
            // Auch wenn schon das Schema scheitert: kein Wetter vor der Umstellung.
            self.store.require_weather_basis();
            match self.store.ensure_schema(db).await {
                Ok(()) => {
                    self.env.log("forecast_schema_ready", json!({}));
                    // Vor dem ersten Wetterabruf, sonst würden neue Zeilen mit umgestellt.
                    if let Err(e) = self.store.ensure_weather_basis().await {
                        self.env.log("forecast_schema_error", json!({ "step": "weather_basis", "error": e.message }));
                    }
                    // Scheitert es hier, holt es die Lastprognose vor ihrer Abfrage nach.
                    let _ = self.store.mark_load_separation().await;
                    // Scheitert es hier, meldet jeder Schreibversuch den Fehler.
                    if let Err(e) = self.store.ensure_vintage_schema().await {
                        self.env.log("forecast_schema_error", json!({ "step": "vintages", "error": e.message }));
                    }
                    // Scheitert es hier, wird nur nicht gedämpft.
                    if let Err(e) = self.store.ensure_fog_schema().await {
                        self.env.log("pv_fog_error", json!({ "step": "schema", "error": e.message }));
                    }
                }
                Err(e) => self.env.log("forecast_schema_error", json!({ "error": e.message })),
            }
        }
        let (pv, replan) = (Arc::clone(&self.pv), Arc::clone(&self.hooks.replan));
        self.weather.on_fetched(Arc::new(move || {
            let (pv, replan) = (Arc::clone(&pv), Arc::clone(&replan));
            tokio::spawn(async move {
                let filled = pv.rerun_after_weather().await;
                if pv.refresh_fog().await || filled {
                    replan("pv_forecast");
                }
            });
        }));
        self.weather.start();
        self.mqtt.start();
        let me = Arc::clone(self);
        self.tasks.push(spawn_every(60_000, move || {
            let me = Arc::clone(&me);
            async move {
                if let Some(reason) = crate::pv_learning::curtail_reason(&(me.hooks.live)(), &me.env.cfg()) {
                    me.learning.note_curtailed(reason).await;
                }
            }
        }));
        self.pv.start().await;
        let (pv, replan) = (Arc::clone(&self.pv), Arc::clone(&self.hooks.replan));
        self.tasks.push(spawn_every(15 * 60_000, move || {
            let (pv, replan) = (Arc::clone(&pv), Arc::clone(&replan));
            async move {
                if pv.refresh_fog().await {
                    replan("pv_forecast");
                }
            }
        }));
        self.load.start();
        self.accuracy.start();
        self.env.log("forecast_started", json!({ "subsystems": ["weather", "mqtt_weather", "pv", "load", "accuracy"] }));
        let me = Arc::clone(self);
        self.tasks.push(tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(25)).await;
            loop {
                me.run_ghi_and_recalibrate().await;
                tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
            }
        }));
        self.snapshots.start();
        let pv = Arc::clone(&self.pv);
        self.vrm.on_first_import(Arc::new(move || {
            let pv = Arc::clone(&pv);
            tokio::spawn(async move { pv.rerun_after_vrm_import().await });
        }));
        self.vrm.start();
        (self.hooks.publish)(&lock(&self.state).clone());
    }

    async fn run_ghi_and_recalibrate(&self) {
        self.run_opportunistic_ghi_backfill().await;
        let Some(rc) = &self.hooks.recalibrate else { return };
        let now = self.env.now();
        let cal_to = js::iso(now)[..10].to_string();
        let n = js::number(self.env.cfg().pointer("/forecast/ghiCalibrationLookbackDays"));
        let lookback = if n.is_nan() || n == 0.0 { 270.0 } else { n };
        let from_ms = now as f64 - lookback * 86_400_000.0;
        let cal_from =
            if from_ms.is_finite() && from_ms.abs() <= 8.64e15 { js::iso(from_ms as i64)[..10].to_string() } else { String::new() };
        match rc(cal_from, cal_to).await {
            Ok(r) => {
                if js::truthy(r.get("ok")) {
                    self.env.log("curtail_recalibrate", json!({ "trustedBins": r.get("trustedBins"), "samples": r.get("sampleCount") }));
                }
            }
            Err(e) => self.env.log("curtail_recalibrate_error", json!({ "error": e })),
        }
    }

    fn ghi_location(&self) -> Option<(Value, Value)> {
        let cfg = self.env.cfg();
        let g = |p: &str| cfg.pointer(p).filter(|v| !v.is_null()).cloned();
        match (g("/forecast/location/latitude"), g("/forecast/location/longitude")) {
            (Some(a), Some(b)) => Some((a, b)),
            _ => match (g("/schedule/smallMarketAutomation/location/latitude"), g("/schedule/smallMarketAutomation/location/longitude")) {
                (Some(a), Some(b)) => Some((a, b)),
                _ => None,
            },
        }
    }

    /// `runOpportunisticGhiBackfill()`: fehlende GHI-Beobachtungen ab der ersten PV-Messung nachholen.
    pub async fn run_opportunistic_ghi_backfill(&self) -> Value {
        if !self.store.is_ready() {
            return Value::Null;
        }
        let r: Result<Value, String> = async {
            let Some((lat, lon)) = self.ghi_location() else { return Ok(Value::Null) };
            let r = self
                .store
                .query(
                    "SELECT MIN(slot_start_utc) AS min_ts FROM energy_slots_15m
           WHERE series_key = 'pv_total_w' AND source_kind IN ('local_live', 'vrm_import')",
                    &[],
                )
                .await
                .map_err(|e| e.message)?;
            let earliest = r.rows.first().and_then(|row| row.get("min_ts")).filter(|v| js::truthy(Some(v))).cloned();
            let Some(earliest) = earliest else { return Ok(Value::Null) };
            let start = js::iso(js::ts_of(Some(&earliest)).ok_or("Invalid time value")?)[..10].to_string();
            let end = js::iso(self.env.now() - 2 * 86_400_000)[..10].to_string();
            let cov = self.store.get_observed_ghi_coverage().await.map_err(|e| e.message)?;
            let arch = cov.iter().find(|c| c.get("source").and_then(Value::as_str) == Some(ARCHIVE_SOURCE));
            let windows = compute_backfill_windows(arch, &start, &end)?;
            if windows.is_empty() {
                return Ok(json!({ "skipped": true, "reason": "covered", "from": start, "to": end }));
            }
            let mut total = 0.0;
            for (s, e) in &windows {
                let res = backfill_observed_ghi(&self.env, self.fetch.as_ref(), &self.store, Some(&lat), Some(&lon), s, e).await?;
                let w = js::number(res.get("written"));
                if !w.is_nan() {
                    total += w;
                }
            }
            self.env.log("ghi_backfill_done", json!({ "from": start, "to": end, "windows": windows.len(), "written": js::jnum(total) }));
            Ok(json!({ "written": js::jnum(total), "windows": windows.len(), "from": start, "to": end }))
        }
        .await;
        r.unwrap_or_else(|e| {
            self.env.log("ghi_backfill_error", json!({ "error": e }));
            Value::Null
        })
    }

    pub fn close(&self) {
        self.tasks.close();
        self.weather.close();
        self.mqtt.close();
        self.pv.close();
        self.load.close();
        self.accuracy.close();
        self.snapshots.close();
        self.vrm.close();
        self.store.close();
    }

    /// Die Zeilen einzelner Dienste liegen ungedämpft in der Ablage. Fürs Diagramm zählt, was ausgeliefert wurde.
    fn as_served(&self, rows: Vec<Value>) -> Vec<Value> {
        let damping = self.fog.last();
        if damping.is_none() {
            return rows;
        }
        rows.into_iter()
            .flat_map(|r| if r.get("model").and_then(Value::as_str) == Some("combined") { vec![r] } else { damping.apply(&[r]) })
            .collect()
    }

    /// PV-Tageskorrektur auf die ausgelieferten Viertelstunden; Rückgabe `meta.pvCorrection`.
    async fn correct_intraday(&self, st: &Value, cfg: &Value, pv: &mut Value, actual: &[Value]) -> Option<Value> {
        use pv_intraday_correction::{Input, Slot, WeatherHour, correct_pv_forecast};
        let slot = |r: &Value, ts: &str, w: &str| Some(Slot { start_ms: js::ts_of(r.get(ts))?, power_w: r.get(w).and_then(Value::as_f64) });
        let ahead: Vec<Slot> = pv["slots"].as_array()?.iter().filter_map(|r| slot(r, "start", "powerW")).collect();
        if ahead.is_empty() || !self.store.is_ready() {
            return None;
        }
        let now = self.env.now();
        // Das Messfenster vergleicht mit der gespeicherten Prognose derselben Quelle.
        // Die Regel braucht die Tagesspitze, also die Prognose seit Mitternacht.
        let zone = dvhub_config::system_timezone::effective_time_zone(cfg);
        let from = tz::set_local_hms(now, &zone, 0, 0, 0, 0);
        let model = st.pointer("/pv/model").and_then(Value::as_str).unwrap_or("combined");
        let rows = match self.store.get_latest_pv_forecast(&json!(js::iso(from)), &json!(js::iso(now))).await {
            Ok(r) => r,
            Err(e) => {
                self.env.log("pv_correction_error", json!({ "error": e.message }));
                return None;
            }
        };
        // Die Mischung ist schon gelernt korrigiert gespeichert, einzelne Dienste nicht.
        let factor = self.learning.factor(model);
        let mut slots: Vec<Slot> = self
            .as_served(rows)
            .iter()
            .filter(|r| r.get("model").and_then(Value::as_str) == Some(model))
            .filter_map(|r| slot(r, "ts_utc", "power_w"))
            .filter(|p| ahead.iter().all(|a| a.start_ms != p.start_ms))
            .map(|p| Slot { power_w: p.power_w.map(|w| w * factor), ..p })
            .collect();
        slots.extend(ahead);
        let measured: Vec<Slot> = actual.iter().filter_map(|r| slot(r, "start", "powerW")).collect();
        let mut curtailed = self.learning.curtailed_since(from).await.unwrap_or_default();
        let price = (self.hooks.epex_data)();
        for r in price.as_array().into_iter().flatten() {
            if let Some(t) = r.get("ts").and_then(Value::as_i64)
                && js::number(r.get("ct_kwh")) <= 0.0
            {
                curtailed.extend((0..4).map(|q| t + q * 900_000).filter(|q| *q < t + 3_600_000));
            }
        }
        let curtailed: Vec<i64> = curtailed.into_iter().collect();
        let weather: Vec<WeatherHour> = st
            .pointer("/weather/data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|w| {
                let f = |k: &str| w.get(k).and_then(Value::as_f64);
                Some(WeatherHour {
                    ts: js::ts_of(w.get("ts_utc"))?,
                    snowfall_cm: f("snowfall_cm"),
                    snow_depth_cm: f("snow_depth_cm"),
                    temperature_c: f("temperature_c"),
                    weather_code: f("weather_code"),
                    visibility_m: f("visibility_m"),
                })
            })
            .collect();
        let mut state = self.intraday.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let out = correct_pv_forecast(&Input {
            now_ms: now,
            time_zone: &zone,
            forecast: &slots,
            measured: &measured,
            weather: &weather,
            state: state.as_ref(),
            curtailed_starts: &curtailed,
            hold_reason: crate::pv_learning::curtail_reason(&(self.hooks.live)(), cfg),
        });
        let meta = json!({
            "stage": out.info.stage, "ratio": js::jopt(out.info.ratio), "reason": out.info.reason,
            "factor": js::jnum(out.state.factor), "carryFactor": out.state.carry.as_ref().map(|c| c.factor),
        });
        *state = Some(out.state);
        if out.info.stage != "none" {
            let by: std::collections::HashMap<i64, f64> = out.slots.iter().filter_map(|s| Some((s.start_ms, s.power_w?))).collect();
            for r in pv["slots"].as_array_mut()? {
                if let Some(w) = js::ts_of(r.get("start")).and_then(|t| by.get(&t)) {
                    r["powerW"] = js::jnum((w * 10.0).round() / 10.0);
                }
            }
        }
        Some(meta)
    }

    fn price_section(&self) -> Value {
        let data = (self.hooks.epex_data)();
        let Some(rows) = data.as_array().filter(|a| !a.is_empty()) else { return json!({ "resolution": "15min", "slots": [] }) };
        let now = self.env.now() as f64;
        let slots: Vec<Value> = rows
            .iter()
            .map(|row| {
                let ts = js::number(row.get("ts"));
                let ahead = (ts - now) / 3_600_000.0;
                let conf = if ahead <= 24.0 {
                    0.95
                } else if ahead <= 48.0 {
                    0.85
                } else {
                    0.7
                };
                let ct = row.get("ct_kwh").filter(|v| !v.is_null()).map_or(0.0, |v| js::number(Some(v)));
                json!({
                    "start": iso_or_null(ts),
                    "end": iso_or_null(ts + 900_000.0),
                    "ctKwh": js::jnum(ct),
                    "confidence": conf,
                })
            })
            .collect();
        json!({ "resolution": "15min", "slots": slots })
    }

    fn pv_section(&self, st: &Value) -> Value {
        let Some(rows) = st.pointer("/pv/data").and_then(Value::as_array).filter(|a| !a.is_empty()) else {
            return json!({ "resolution": "15min", "slots": [] });
        };
        let def_conf = st.pointer("/pv/confidence").filter(|v| !v.is_null()).cloned().unwrap_or(json!(0.3));
        let nn = |v: Option<&Value>| v.filter(|x| !x.is_null()).cloned();
        let slots: Vec<Value> = rows
            .iter()
            .map(|row| {
                let ts = row.get("ts").filter(|v| js::truthy(Some(v))).map(|v| js::ts_of(Some(v)));
                let (start, end) = match ts {
                    Some(t) => (t.map_or(Value::Null, |t| json!(js::iso(t))), t.map_or(Value::Null, |t| json!(js::iso(t + 900_000)))),
                    None => (row.get("ts_utc").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(json!("")), json!("")),
                };
                json!({
                    "start": start,
                    "end": end,
                    "powerW": nn(row.get("powerW")).or_else(|| nn(row.get("power_w"))).unwrap_or(json!(0)),
                    "confidence": nn(row.get("confidence")).unwrap_or_else(|| def_conf.clone()),
                })
            })
            .collect();
        json!({ "resolution": "15min", "slots": slots })
    }

    fn load_section(st: &Value) -> Value {
        let Some(rows) = st.pointer("/load/data").and_then(Value::as_array).filter(|a| !a.is_empty()) else {
            return json!({ "resolution": "1h", "slots": [] });
        };
        let def_conf = st.pointer("/load/confidence").filter(|v| !v.is_null()).cloned().unwrap_or(json!(0.3));
        let slots: Vec<Value> = rows
            .iter()
            .map(|row| {
                let ts = row.get("ts_utc").filter(|v| js::truthy(Some(v)));
                json!({
                    "start": ts.cloned().unwrap_or(json!("")),
                    "end": ts.map_or(json!(""), |t| js::ts_of(Some(t)).map_or(Value::Null, |t| json!(js::iso(t + 3_600_000)))),
                    "powerW": row.get("power_w").filter(|v| !v.is_null()).cloned().unwrap_or(json!(0)),
                    "confidence": row.get("confidence").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| def_conf.clone()),
                })
            })
            .collect();
        json!({ "resolution": "1h", "slots": slots })
    }

    /// `dailyTotals.*.loadKwh` (Kachel „Erwarteter Verbrauch“): die eigene Prognose, wenn sie den ganzen Kalendertag
    /// der Anlagenzone abdeckt. Die VRM-Summe bleibt nur, wenn auch die Reihe von VRM kommt (sie enthielt z. B. altes
    /// Autoladen); sonst gibt es keine Summe. Rückgabe: Quelle je Tag (`dvhub`, `vrm`, `null`).
    fn own_daily_load(&self, now: i64, zone: &str, served: &Served, daily: &mut Value) -> Option<Value> {
        let start = tz::set_local_hms(now, zone, 0, 0, 0, 0);
        let tomorrow = tz::add_local_days(start, zone, 1);
        let days = [("today", start, tomorrow), ("tomorrow", tomorrow, tz::add_local_days(start, zone, 2))];
        let own = days.map(|(key, from, to)| (key, served.own_kwh(from, to), (to - from) / 3_600_000));
        if daily.is_null() {
            if own.iter().all(|d| d.1.is_none()) {
                return None;
            }
            let blank = json!({ "pvKwh": 0, "loadKwh": 0, "pvSlots": 0, "loadSlots": 0 });
            *daily = json!({ "today": blank.clone(), "tomorrow": blank });
        }
        let mut sources = json!({});
        for (key, kwh, hours) in own {
            let vrm = kwh.is_none() && served.from_vrm && js::number(daily[key].get("loadSlots")) > 0.0;
            sources[key] = if vrm { json!("vrm") } else { kwh.map_or(Value::Null, |_| json!("dvhub")) };
            if !vrm {
                daily[key]["loadKwh"] = js::jnum(kwh.unwrap_or(0.0));
                daily[key]["loadSlots"] = json!(kwh.map_or(0, |_| hours));
            }
        }
        Some(sources)
    }

    /// `buildForecastResponse()`.
    pub async fn build_forecast_response(&self) -> Value {
        let cfg = self.env.cfg();
        // Lastreihe und Tagessumme aus demselben Stand, bevor auf VRM gewartet wird.
        let (st, served) = {
            let st = lock(&self.state);
            (st.clone(), self.load.served())
        };
        let mut pv = self.pv_section(&st);
        let load = Self::load_section(&st);
        let points = |sec: &Value| -> Vec<Value> {
            sec["slots"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|s| {
                            let w = js::number(s.get("powerW"));
                            json!({ "ts": js::ts_of(s.get("start")).map_or(Value::Null, |t| json!(t)), "w": js::jnum(if w.is_nan() || w == 0.0 { 0.0 } else { w }) })
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let consumption = points(&load);
        let vrm_rows = if self.vrm.is_available() { self.vrm.read_pv_forecast().await.unwrap_or_default() } else { Vec::new() };
        let vrm_solar: Vec<Value> = vrm_rows
            .iter()
            .filter_map(|r| {
                let t = js::ts_of(r.get("ts_utc"))?;
                let w = js::number(r.get("power_w"));
                Some(json!({ "ts": t, "w": js::jnum(if w.is_nan() || w == 0.0 { 0.0 } else { w }) }))
            })
            .collect();
        // PV- und Verbrauchssumme für denselben Tag, auch wenn die Abfrage über Mitternacht läuft.
        let now = self.env.now();
        let zone = dvhub_config::system_timezone::effective_time_zone(&cfg);
        let mut daily = self.vrm.read_daily_totals(now, &zone).await.unwrap_or(Value::Null);
        // Die VRM-Tagessummen gehen in der Oberfläche vor und wären sonst an Nebeltagen höher als die Prognose daneben.
        for (key, f) in [("today", self.fog.day_factor(0)), ("tomorrow", self.fog.day_factor(1))] {
            if f < 1.0
                && let Some(kwh) = daily.get_mut(key).and_then(|d| d.get_mut("pvKwh"))
            {
                *kwh = js::jnum(js::number(Some(kwh)) * f);
            }
        }

        let load_sources = self.own_daily_load(now, &zone, &served, &mut daily);

        let mut actual: Vec<Value> = Vec::new();
        let mut past: Vec<Value> = Vec::new();
        if (self.hooks.has_telemetry)() {
            let end = self.env.now();
            let start = end - 12 * 3_600_000;
            match self.actuals.list("pv_total_w", &json!(js::iso(start)), &json!(js::iso(end))).await {
                Ok(a) => {
                    actual = a;
                    if self.store.is_ready() {
                        match self.store.get_latest_pv_forecast(&json!(js::iso(start)), &json!(js::iso(end))).await {
                            Ok(rows) => past = past_forecast(&self.as_served(rows)),
                            Err(e) => self.env.log("forecast_historic_query_error", json!({ "error": e.message })),
                        }
                    }
                }
                Err(e) => self.env.log("forecast_actual_query_error", json!({ "error": e })),
            }
        }

        let cap_kwp = (self.hooks.cap_kwp)();
        // Nebel, Dunkelheit und Schnee am Ertrag erkennen; trifft Planung und Anzeige, Gespeichertes bleibt unverändert.
        let intraday = self.correct_intraday(&st, &cfg, &mut pv, &actual).await;
        let solar = points(&pv);
        let cap_w = cap_kwp.filter(|c| c.is_finite() && *c > 0.0).map(|c| c * 1000.0);
        let cap = |arr: Vec<Value>, key: &str| -> Vec<Value> {
            let Some(cw) = cap_w else { return arr };
            arr.into_iter()
                .map(|mut s| {
                    if js::number(s.get(key)) > cw {
                        s[key] = js::jnum(cw);
                    }
                    s
                })
                .collect()
        };
        let cap_section = |sec: &Value| -> Value {
            let mut sec = sec.clone();
            if cap_w.is_some()
                && let Some(sl) = sec.get("slots").and_then(Value::as_array).cloned()
            {
                sec["slots"] = Value::Array(cap(sl, "powerW"));
            }
            sec
        };
        let pv_model = st
            .pointer("/pv/model")
            .filter(|v| js::truthy(Some(v)))
            .or_else(|| cfg.pointer("/forecast/pv/model").filter(|v| js::truthy(Some(v))))
            .cloned()
            .unwrap_or(json!("solcast"));
        // Node `services/forecast/index.js:449-459`: bei JEDEM Antwortbau den Gauge setzen, nicht nur beim
        // Forecast.Solar-Abruf – wer Solcast, pvnode, VRM oder Open-Meteo fährt, bekommt sonst nie einen Wert.
        // Modell wie :455 `state.forecast?.pv?.model || cfg.forecast?.pv?.model || 'solcast'` (hier `pv_model`),
        // Sekunden wie :457 `Math.max(0, (Date.now() - lastFetchAt) / 1000)`; ohne `lastFetchAt` (`if (lastFetchAt)`,
        // :456) bleibt der Gauge stehen. Wie Node in `try`/`catch` (:453/:459) kostet eine kaputte Marke nur die Meldung.
        let last_fetch_at = st.pointer("/pv/lastFetchAt").filter(|v| js::truthy(Some(v))).and_then(|v| js::ts_of(Some(v)));
        if let Some(last) = last_fetch_at {
            let seconds = ((self.env.now() - last) as f64 / 1000.0).max(0.0);
            (self.hooks.forecast_age).set(&js::to_js_string(Some(&pv_model)), seconds);
        }
        let ls = self.load.get_state();
        let live = ls.get("source").filter(|v| js::truthy(Some(v)) && v.as_str() != Some("unknown")).cloned();
        let load_model =
            live.or_else(|| cfg.pointer("/forecast/load/model").filter(|v| js::truthy(Some(v))).cloned()).unwrap_or(json!("sql_weekday"));
        let mut resp = json!({
            "ok": true,
            "meta": {
                "generatedAt": js::iso(self.env.now()),
                "horizon": "72h",
                "pvCapKwp": js::jopt(cap_kwp),
                "pvModel": pv_model,
                "loadModel": load_model,
                "loadColdStart": ls.get("coldStart").cloned().unwrap_or(Value::Null),
                "ensembleWeights": st.pointer("/pv/ensembleWeights").cloned().unwrap_or(Value::Null),
            },
            "price": self.price_section(),
            "pv": cap_section(&pv),
            "rawPv": cap_section(&pv),
            "load": load,
            "actual": actual,
            "pastForecast": cap(past, "powerW"),
            "dailyTotals": daily,
            "solar": cap(solar, "w"),
            "consumption": consumption,
            "vrmSolar": cap(vrm_solar, "w"),
        });
        if let Some(s) = load_sources {
            resp["meta"]["dailyLoadSource"] = s;
        }
        if let Some(f) = self.fog.status() {
            resp["meta"]["nebel"] = f;
        }
        if let Some(c) = intraday {
            resp["meta"]["pvCorrection"] = c;
        }
        *self.last_response.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(resp.clone());
        resp
    }

    /// Zuletzt gebaute Antwort (`None` = noch keine).
    pub fn last_forecast_response(&self) -> Option<Value> {
        self.last_response.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Port `ForecastSource`: Abschnitte aus `state.forecast.pv/load.data`.
    pub fn slots(&self, kind: dvhub_core::ports::ForecastKind, from_ms: i64, to_ms: i64) -> Vec<dvhub_core::ports::ForecastSlot> {
        let st = lock(&self.state).clone();
        let (path, len, model) = match kind {
            dvhub_core::ports::ForecastKind::Pv => ("/pv", 900_000, st.pointer("/pv/model").cloned()),
            dvhub_core::ports::ForecastKind::Load => {
                ("/load", 3_600_000, Some(st.pointer("/load/source").cloned().unwrap_or(json!("sql_rollup"))))
            }
        };
        let sec = st.pointer(path).cloned().unwrap_or(Value::Null);
        let rows = sec.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        let source = model.filter(|m| js::truthy(Some(m))).map_or_else(|| "unknown".into(), |m| js::to_js_string(Some(&m)));
        rows.iter()
            .filter_map(|r| {
                let ts = js::ts_of(r.get("ts").filter(|v| js::truthy(Some(v)))).or_else(|| js::ts_of(r.get("ts_utc")))?;
                let w = js::number(r.get("powerW").filter(|v| !v.is_null()).or_else(|| r.get("power_w")));
                (ts >= from_ms && ts < to_ms && w.is_finite()).then(|| dvhub_core::ports::ForecastSlot {
                    ts_ms: ts,
                    end_ts_ms: ts + len,
                    w,
                    source: source.clone(),
                    confidence: r.get("confidence").and_then(Value::as_f64).or_else(|| sec.get("confidence").and_then(Value::as_f64)),
                })
            })
            .collect()
    }
}

fn iso_or_null(ms: f64) -> Value {
    if ms.is_finite() { json!(js::iso(ms as i64)) } else { Value::Null }
}

/// Vergangene PV-Prognose fürs Diagramm: das Modell mit den meisten Werten > 0 (dann meisten Zeilen, dann Rang).
pub fn past_forecast(rows: &[Value]) -> Vec<Value> {
    const RANK: [&str; 7] = ["combined", "solcast", "vrm", "open_meteo", "forecast_solar", "pvlib", "pvnode"];
    let rank = |m: &Value| m.as_str().and_then(|m| RANK.iter().position(|r| *r == m)).map_or(999, |i| i as i64);
    let mut order: Vec<Value> = Vec::new();
    let mut by: Vec<Vec<&Value>> = Vec::new();
    for r in rows {
        let m = r.get("model").cloned().unwrap_or(Value::Null);
        match order.iter().position(|x| *x == m) {
            Some(i) => by[i].push(r),
            None => {
                order.push(m);
                by.push(vec![r]);
            }
        }
    }
    let mut best: Option<(usize, (usize, usize, i64))> = None;
    for (i, rs) in by.iter().enumerate() {
        let score = (rs.iter().filter(|r| js::number(r.get("power_w")) > 0.0).count(), rs.len(), -rank(&order[i]));
        if best.is_none_or(|(_, b)| score > b) {
            best = Some((i, score));
        }
    }
    let Some((bi, _)) = best else { return Vec::new() };
    let mut by_ts: Vec<(i64, &Value)> = Vec::new();
    for r in &by[bi] {
        let Some(t) = js::ts_of(r.get("ts_utc")) else { continue };
        let ca = |x: &Value| x.get("created_at").filter(|v| js::truthy(Some(v))).map_or(String::new(), |v| js::to_js_string(Some(v)));
        match by_ts.iter_mut().find(|(k, _)| *k == t) {
            Some(e) => {
                if ca(r) >= ca(e.1) {
                    e.1 = r;
                }
            }
            None => by_ts.push((t, r)),
        }
    }
    by_ts.sort_by_key(|(t, _)| *t);
    by_ts
        .into_iter()
        .map(|(t, r)| {
            let p = js::number(r.get("power_w"));
            json!({ "start": js::iso(t), "powerW": js::jnum(if p.is_nan() { 0.0 } else { p }), "model": r.get("model") })
        })
        .collect()
}

/// Installierter Speicher in MB (Node `Math.floor(os.totalmem() / 1048576)`; Linux `MemTotal`, sonst 0).
pub fn total_mb() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("MemTotal:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|k| k.parse::<u64>().ok())
        })
        .map_or(0, |kb| kb / 1024)
}

/// Node `licenseService.getCapKwp()` – liegt in `dvhub_core::pv_cap`.
pub use dvhub_core::pv_cap::cap_kwp;

/// Haken aus dem `Ctx` (Betrieb).
pub fn hooks_from_ctx(ctx: &dvhub_core::Ctx) -> Hooks {
    use dvhub_core::Slice;
    let lic = Arc::clone(&ctx.license);
    let state = ctx.state.clone();
    let live_state = ctx.state.clone();
    let limit = ctx.ports.feed_in_limit.clone();
    let writer = ctx.state.writer(Slice::Forecast).ok();
    let db1 = ctx.db.clone();
    let db2 = ctx.db.clone();
    Hooks {
        cap_kwp: Arc::new(move || cap_kwp(lic.kwp())),
        epex_data: Arc::new(move || state.get(Slice::Epex).get("data").cloned().unwrap_or(Value::Null)),
        publish: Arc::new(move |v: &Value| {
            if let Some(w) = &writer {
                w.set(v.clone());
            }
        }),
        has_telemetry: Arc::new(move || db1.is_some()),
        db_ready: Arc::new(move || db2.as_ref().is_none_or(|d| d.ready())),
        recalibrate: Some(recalibrate_over_bus(ctx.bus.clone())),
        slot_store: {
            let slot = ctx.ports.slot_store.clone();
            Arc::new(move || {
                let p = slot.get();
                p.available().then_some(p)
            })
        },
        forecast_age: Arc::new(PortForecastAge(ctx.ports.forecast_age.clone())),
        live: Arc::new(move || {
            let l = limit.get();
            json!({
                "ctrl": &*live_state.get(Slice::Ctrl), "victron": &*live_state.get(Slice::Victron), "eebus": &*live_state.get(Slice::Eebus),
                "feedInLimitW": l.effective_limit_w().or_else(|| l.feed_in_cap_limit_w()),
            })
        }),
        replan: {
            let slot = ctx.ports.eos_replan.clone();
            Arc::new(move |reason: &str| slot.get().request_replan(reason))
        },
    }
}

/// Port `ForecastAgeSink` aus dem `Ctx` (Wunsch aus der Nachbesserung: kein prozessweites `OnceLock`, sondern der
/// Slot aus `ctx.ports`): je Aufruf die aktuelle Umsetzung holen, damit `dvhub serve` den `dvhub-api`-Adapter einsetzen und
/// ihn später ersetzen kann. Ohne Einsatz bleibt [`dvhub_core::ports::NoForecastAgeSink`] (Node bis zum ersten
/// erfolgreichen Abruf: Gauge 0).
pub struct PortForecastAge(pub dvhub_core::Slot<dyn dvhub_core::ports::ForecastAgeSink>);

impl dvhub_core::ports::ForecastAgeSink for PortForecastAge {
    fn set(&self, model: &str, seconds: f64) {
        self.0.get().set(model, seconds);
    }
}

/// Bus-Ziel und Befehl des Abregel-Dienstes (`dvhub_actuators::curtailment_service`, kein Crate-Bezug).
pub const CURTAILMENT_BUS_TARGET: &str = "curtailment";
/// Node wartet ohne Frist auf `recalibrate`; hier höchstens 30 min (der Lauf rechnet über bis zu 270 Tage).
pub const RECALIBRATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// `ctx.curtailmentService.recalibrate({calFrom, calTo})` über den Bus. Ohne angemeldeten Dienst wie
/// Node ohne `curtailmentService`: `{}` (kein Protokolleintrag); fachliche Fehler als Text (`curtail_recalibrate_error`).
pub fn recalibrate_over_bus(bus: dvhub_core::CommandBus) -> Recalibrate {
    Arc::new(move |cal_from: String, cal_to: String| {
        let bus = bus.clone();
        Box::pin(async move {
            let cmd = dvhub_core::Command::new(
                "curtailment_recalibrate",
                json!({ "calFrom": cal_from, "calTo": cal_to }),
                dvhub_core::CommandOrigin::Internal("forecast"),
            );
            match bus.call(CURTAILMENT_BUS_TARGET, cmd, RECALIBRATE_TIMEOUT).await {
                Ok(v) => Ok(v),
                Err(dvhub_core::CommandError::NoTarget(_)) => Ok(json!({})),
                Err(dvhub_core::CommandError::Rejected { error, .. }) => Err(error),
                Err(e) => Err(e.to_string()),
            }
        })
    })
}

/// Datenbank aus dem `Ctx` (Node `ctx.db`, über den Port `DbPort`).
pub fn db_from_ctx(ctx: &dvhub_core::Ctx) -> DbFn {
    let db = ctx.db.clone();
    Arc::new(move || db.clone().map(|d| Arc::new(crate::sql::PortSql(d)) as Arc<dyn crate::sql::Sql>))
}

type Registry = std::sync::Mutex<std::collections::HashMap<usize, Arc<ForecastRuntime>>>;

fn registry() -> &'static Registry {
    static R: std::sync::OnceLock<Registry> = std::sync::OnceLock::new();
    R.get_or_init(Registry::default)
}

fn key(ctx: &dvhub_core::Ctx) -> usize {
    Arc::as_ptr(&ctx.clock) as *const () as usize
}

/// Die Laufzeit zu diesem `Ctx` (einmal je Prozess angelegt, Routen und Dienst teilen sie).
pub fn runtime(ctx: &dvhub_core::Ctx) -> Arc<ForecastRuntime> {
    let mut r = registry().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(r.entry(key(ctx)).or_insert_with(|| {
        let fetch: Arc<dyn Fetch> = Arc::new(crate::fetch::Redirecting(crate::fetch::OutboundFetch::new(ctx.http.clone())));
        let rt = ForecastRuntime::new(
            Env::from_ctx(ctx),
            db_from_ctx(ctx),
            fetch,
            total_mb(),
            Arc::new(crate::vrm_forecast::PortSites(ctx.ports.vrm_site.clone())),
            hooks_from_ctx(ctx),
        );
        let lan: Arc<dyn Fetch> = Arc::new(crate::fetch::Redirecting(crate::fetch::OutboundFetch::new_lan(ctx.http.clone())));
        *rt.lan_fetch.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(lan);
        rt
    }))
}

/// Tests: eine selbst gebaute Laufzeit für diesen `Ctx` einsetzen.
pub fn install(ctx: &dvhub_core::Ctx, rt: Arc<ForecastRuntime>) {
    registry().lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key(ctx), rt);
}

/// Port `ForecastSource` über die Laufzeit.
pub struct RuntimeForecastSource(pub std::sync::Weak<ForecastRuntime>);

#[async_trait::async_trait]
impl dvhub_core::ports::ForecastSource for RuntimeForecastSource {
    fn slots(&self, kind: dvhub_core::ports::ForecastKind, from_ms: i64, to_ms: i64) -> Vec<dvhub_core::ports::ForecastSlot> {
        self.0.upgrade().map(|rt| rt.slots(kind, from_ms, to_ms)).unwrap_or_default()
    }
    /// Node `await forecastService.buildForecastResponse()` (Port asynchron, baut frisch aus der
    /// Datenbank wie `GET /api/forecast`).
    async fn forecast_response(&self) -> Option<Value> {
        let rt = self.0.upgrade()?;
        Some(rt.build_forecast_response().await)
    }
    fn version(&self) -> u64 {
        self.0.upgrade().map_or(0, |rt| rt.version())
    }
}

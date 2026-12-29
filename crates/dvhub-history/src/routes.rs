//! Routen und Verdrahtung `dvhub-history` – `routes-api.js` @84694cce (`/api/history/*`, `/api/costs`, `/api/eeg/extension`,
//! `/api/inverter-efficiency/curve`, `/api/pv-strings/*`, `/api/admin/backfill*`) und `server.js` 2837–2890
//! (`createHistoryRuntime`, `createHistoryApiHandlers`).
//!
//! Routen, deren Dienst noch nicht portiert ist, liefert dieses Paket nicht: das Gerüst beantwortet sie mit 501
//! `not_yet_ported` (ehrlicher als ein Rückfall, den Node so nie zeigt).

use crate::api::{ApiResponse, HistoryApi, SolarSummaryFn};
use crate::energy_costs::EnergyCosts;
use crate::history_runtime::{HistoryDeps, HistoryRuntime};
use crate::pg::{Pool, PortDb};
use crate::store::{PgHistoryStore, StoreHistoryHooks};
use crate::tariff_model::{ApplicableLoader, CapacityForDay, PortApplicable, StorageEfficiencyFn};
use dvhub_core::Ctx;
use dvhub_core::heavy::HeavyQueue;
use dvhub_core::http::{self as dh, AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

const P: &str = "P12";
/// Node `HISTORY_PREMIUM_VIEWS`.
pub const HISTORY_PREMIUM_VIEWS: [&str; 4] = ["week", "month", "year", "all"];
const PRO_FEATURE: &str = "history-multiperiod";
/// Node `EEG_EXTENSION_CACHE_MS`.
pub const EEG_EXTENSION_CACHE_MS: i64 = 15 * 60 * 1000;

/// `url.searchParams` (Reihenfolge, erster Wert je Schlüssel bei `get`).
#[derive(Debug, Clone, Default)]
pub struct Query(pub Vec<(String, String)>);

fn decode_form(s: &str) -> String {
    let spaced = s.replace('+', " ");
    let b = spaced.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Query {
    pub fn parse(q: Option<&str>) -> Self {
        Self(
            q.unwrap_or("")
                .split('&')
                .filter(|s| !s.is_empty())
                .map(|kv| {
                    let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                    (decode_form(k), decode_form(v))
                })
                .collect(),
        )
    }
    pub fn of(req: &Request) -> Self {
        Self::parse(req.uri().query())
    }
    /// `searchParams.get(key)`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    /// `{ a: searchParams.get('a'), … }` für die Handler (fehlend → `null`).
    pub fn pick(&self, keys: &[&str]) -> Map<String, Value> {
        keys.iter().map(|k| ((*k).to_string(), self.get(k).map_or(Value::Null, |v| json!(v)))).collect()
    }
}

/// Paket-Zustand: Historie (Laufzeit + API), Warteschlangen, Tageskosten.
pub struct HistoryPackage {
    pub ctx: Ctx,
    pub store: Option<Arc<PgHistoryStore>>,
    pub api: Arc<HistoryApi>,
    pub history_q: HeavyQueue<ApiResponse>,
    pub viz_q: HeavyQueue<ApiResponse>,
    /// `ctx.historyVizApi` (Diagramm-Karten).
    pub viz: Arc<crate::aggregator::VizAggregator>,
    pub costs: Arc<EnergyCosts>,
    eeg_cache: Mutex<Option<(String, i64, Value)>>,
    /// `/api/history/raw`: Seiten-Zwischenspeicher (60 s, 100 Einträge).
    pub raw_cache: crate::raw_export::RawCache,
    pub live_tables: crate::raw_export::LiveTables,
    /// `ctx.historyImportManager` (nur mit Ablage).
    pub import: Option<Arc<crate::history_import::HistoryImportManager>>,
    /// Schreibrecht `historyImport` im Laufzeit-Zustand (setzt der Dienst).
    pub import_writer: std::sync::OnceLock<dvhub_core::state::SliceWriter>,
    /// Wechselrichter-/Speicher-Tagesjob und Kurve (`ctx.inverterCurve`).
    pub efficiency: Arc<crate::efficiency_calibrator::EfficiencyJobs>,
    /// PV-Strings / Solar-Logger (`ctx.pvStrings`).
    pub pv_strings: Arc<crate::pv_strings::PvStringsService>,
    /// Abdeckung der eigenen Viertelstunden aus den Rohwerten nachrechnen (`coverageBackfill`).
    pub coverage: Arc<crate::backfill_coverage::CoverageBackfill>,
    /// AC-PV der eigenen Viertelstunden nachtragen (`pvAcBackfill`).
    pub pv_ac: Arc<crate::backfill_pv_ac::PvAcBackfill>,
}

fn cfg_obj(ctx: &Ctx, key: &str) -> Value {
    ctx.config.effective().get(key).filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(json!({}))
}

/// Laufzeit-Abhängigkeiten aus dem Kontext (Node `server.js` 2853–2876).
pub fn history_deps(ctx: &Ctx, store: Arc<PgHistoryStore>, pool: Arc<dyn Pool>) -> HistoryDeps {
    let tariff: Arc<dyn dvhub_core::ports::TariffModel> = Arc::new(SlotTariff(ctx.clone()));
    let mut d = HistoryDeps::new(store, tariff);
    let c = ctx.clone();
    d.pricing = Arc::new(move || cfg_obj(&c, "userEnergyPricing"));
    let c = ctx.clone();
    d.optimizer = Arc::new(move || cfg_obj(&c, "optimizer"));
    let c = ctx.clone();
    d.time_zone = Arc::new(move || crate::feed_in::time_zone(&c.config.effective().to_value()));
    let c = ctx.clone();
    d.forecast_config = Arc::new(move || cfg_obj(&c, "forecast"));
    let c = ctx.clone();
    d.now_ms = Arc::new(move || c.clock.now_ms());
    let c = ctx.clone();
    d.current_date = Arc::new(move || crate::jsv::local_date(c.clock.now_ms()));
    let c = ctx.clone();
    d.second_battery_capacity_kwh = Arc::new(move || {
        let wh = crate::jsv::number(c.config.effective().pointer("/multiGx/batteryCapacityWh"));
        (wh > 0.0).then(|| wh / 1000.0)
    });
    let c = ctx.clone();
    d.cap_kwp = Arc::new(move || cap_kwp(&c));
    // WS3: PVGIS-Monatswerte aus dem Zwischenspeicher (Node `history-runtime.js` 1129 `readCachedPvgisMonthly`).
    let cache = crate::pvgis_expected_production::cache_path(&ctx.paths.data_dir);
    d.pvgis_monthly = Arc::new(move || crate::pvgis_expected_production::read_cached_monthly_numbers(&cache));
    let c = ctx.clone();
    let loader: ApplicableLoader = Arc::new(move |year, plants| {
        let mv = c.ports.market_values.get();
        Box::pin(PortApplicable::load(mv, year, plants))
    });
    d.applicable_loader = Some(loader);
    let c = ctx.clone();
    let storage: StorageEfficiencyFn = Arc::new(move |from: String, to: String, cap: CapacityForDay| {
        let capability = crate::efficiency_storage::storage_efficiency_capability(&c.config.effective());
        let pool = pool.clone();
        Box::pin(async move {
            if capability.get("measurable") != Some(&Value::Bool(true)) {
                return Some(json!({ "capability": capability, "totals": null }));
            }
            // Node: ein Fehler kostet nur den Systemwirkungsgrad (`catch → storage = null`).
            let totals = crate::efficiency_storage::load_storage_efficiency(pool.as_ref(), &from, &to, Some(cap.as_ref()))
                .await
                .ok()?
                .unwrap_or(Value::Null);
            Some(json!({ "capability": capability, "totals": totals }))
        })
    });
    d.storage_efficiency = Some(storage);
    d
}

/// Node `licenseService.getCapKwp()`: Deckel nur mit endlichem `max_kwp`; passt die Anlage (volle kWp), gilt sie.
fn cap_kwp(ctx: &Ctx) -> Option<f64> {
    let (max, system) = ctx.license.kwp()?;
    if !(max.is_finite() && max > 0.0) {
        return None;
    }
    Some(if system > 0.0 && system.trunc() <= max { system } else { max })
}

/// Port `TariffModel` je Aufruf aus dem Slot (`dvhub-prices` setzt ihn beim Start ein, nach dem Bau der Historie).
struct SlotTariff(Ctx);

#[async_trait::async_trait]
impl dvhub_core::ports::TariffModel for SlotTariff {
    fn provider_mode_in_use(&self, pricing: &Value) -> bool {
        self.0.ports.tariff_model.get().provider_mode_in_use(pricing)
    }
    async fn when_provider_prices_loaded(&self) {
        let t = self.0.ports.tariff_model.get();
        t.when_provider_prices_loaded().await;
    }
    fn provider_prices_loaded(&self) -> bool {
        self.0.ports.tariff_model.get().provider_prices_loaded()
    }
    fn first_provider_slot_ms(&self) -> Option<i64> {
        self.0.ports.tariff_model.get().first_provider_slot_ms()
    }
    fn provider_slot_at(&self, ts_ms: i64) -> bool {
        self.0.ports.tariff_model.get().provider_slot_at(ts_ms)
    }
    fn has_provider_estimate(&self) -> bool {
        self.0.ports.tariff_model.get().has_provider_estimate()
    }
    fn resolve_base_tariff_valid_from(&self, pricing: &Value, today: &str, first: Option<&str>) -> Value {
        self.0.ports.tariff_model.get().resolve_base_tariff_valid_from(pricing, today, first)
    }
    fn resolve_user_import_price_ct_kwh_for_slot(&self, ts: &str, market: Option<f64>, pricing: &Value) -> Option<f64> {
        self.0.ports.tariff_model.get().resolve_user_import_price_ct_kwh_for_slot(ts, market, pricing)
    }
    fn describe_user_import_tariff_for_slot(&self, ts: &str, pricing: &Value) -> Value {
        self.0.ports.tariff_model.get().describe_user_import_tariff_for_slot(ts, pricing)
    }
    fn resolve_user_import_tariff_mode_for_timestamp(&self, ts: &str, pricing: &Value) -> String {
        self.0.ports.tariff_model.get().resolve_user_import_tariff_mode_for_timestamp(ts, pricing)
    }
    fn resolve_comparison_fixed_price_for_date(&self, d: &str, pricing: &Value) -> Value {
        self.0.ports.tariff_model.get().resolve_comparison_fixed_price_for_date(d, pricing)
    }
    fn resolve_comparison_base_fee_for_date(&self, d: &str, pricing: &Value) -> Value {
        self.0.ports.tariff_model.get().resolve_comparison_base_fee_for_date(d, pricing)
    }
}

impl HistoryPackage {
    /// Baut die Historie über `ctx.db` (ohne Datenbank: Node `telemetryEnabled = false`, Routen 503).
    pub fn new(ctx: &Ctx) -> Arc<Self> {
        Self::new_with(ctx, |_| {})
    }

    /// Wie [`HistoryPackage::new`], die Abhängigkeiten vor dem Bau anpassbar (Vergleichslauf, Tests).
    pub fn new_with(ctx: &Ctx, tweak: impl FnOnce(&mut HistoryDeps)) -> Arc<Self> {
        let mut viz_db: Option<Arc<dyn Pool>> = None;
        let viz_raw = ctx.db.clone();
        let (store, runtime) = match ctx.db.clone() {
            Some(db) => {
                let pool: Arc<dyn Pool> = Arc::new(PortDb(db.clone()));
                viz_db = Some(pool.clone());
                let ports = ctx.ports.clone();
                let c = ctx.clone();
                let store = PgHistoryStore::with_raw(
                    pool.clone(),
                    db.clone(),
                    Arc::new(move || ports.price_store.get()),
                    Arc::new(move || c.clock.now_ms()),
                );
                let mut deps = history_deps(ctx, store.clone(), pool);
                tweak(&mut deps);
                let rt = Arc::new(HistoryRuntime::new(deps));
                (Some(store), Some(rt))
            }
            None => (None, None),
        };
        let c = ctx.clone();
        let solar: SolarSummaryFn = Arc::new(move |year: Option<i64>| {
            let mv = c.ports.market_values.get();
            Box::pin(async move {
                let v = mv.solar_market_values(year.unwrap_or(0) as i32).await;
                (!v.is_null()).then_some(v)
            })
        });
        let api = Arc::new(HistoryApi {
            telemetry_enabled: runtime.is_some(),
            runtime,
            app_version: dvhub_core::app_version::app_version(&ctx.paths.public_dir),
            solar_summary: Some(solar),
        });
        let c = ctx.clone();
        let c2 = ctx.clone();
        let c3 = ctx.clone();
        let viz = crate::aggregator::VizAggregator::new(crate::aggregator::VizDeps {
            db: viz_db,
            raw: viz_raw,
            store: store.clone().map(|s| s as Arc<dyn crate::store::HistoryStore>),
            cfg: Arc::new(move || c.config.effective().to_value()),
            now_ms: Arc::new(move || c2.clock.now_ms()),
            log: Arc::new(move |ev: &str, details: Value| c3.events.push(ev, details, dvhub_core::Severity::Info)),
        });
        Arc::new(Self {
            ctx: ctx.clone(),
            viz,
            store,
            api,
            history_q: HeavyQueue::new(2),
            viz_q: HeavyQueue::new(3),
            costs: EnergyCosts::new(ctx),
            eeg_cache: Mutex::new(None),
            raw_cache: crate::raw_export::RawCache::default(),
            live_tables: crate::raw_export::LiveTables::default(),
            import: crate::import_routes::build_manager(ctx),
            import_writer: std::sync::OnceLock::new(),
            efficiency: Arc::new(crate::efficiency_calibrator::EfficiencyJobs::new(ctx)),
            pv_strings: crate::pv_strings_routes::build_pv_strings(ctx),
            coverage: Arc::default(),
            pv_ac: Arc::default(),
        })
    }

    /// Dasselbe Paket mit frischem Diagramm-Aggregator (leerer Speicher, gleiche Ablage) – für Vergleichsläufe wie Node
    /// (`createHistoryVizAggregator` je Anfrage, ein `telemetryStore`).
    pub fn with_fresh_viz(&self) -> Arc<Self> {
        let viz = crate::aggregator::VizAggregator::new(self.viz.d.clone());
        Arc::new(Self {
            ctx: self.ctx.clone(),
            viz,
            store: self.store.clone(),
            api: self.api.clone(),
            history_q: HeavyQueue::new(2),
            viz_q: HeavyQueue::new(3),
            costs: self.costs.clone(),
            eeg_cache: Mutex::new(None),
            raw_cache: crate::raw_export::RawCache::default(),
            live_tables: crate::raw_export::LiveTables::default(),
            import: self.import.clone(),
            import_writer: std::sync::OnceLock::new(),
            efficiency: self.efficiency.clone(),
            pv_strings: self.pv_strings.clone(),
            coverage: self.coverage.clone(),
            pv_ac: self.pv_ac.clone(),
        })
    }

    /// Port `HistoryHooks` für `dvhub-store` (Schreiben in die Vergangenheit verwirft die Merkspeicher).
    pub fn install_ports(&self) {
        if let Some(store) = &self.store {
            // Node `server.js` 3052 `rawConsumersReady`: die Profil-Aufbewahrung löscht Rohwerte erst, wenn die Nachrechnungen
            // aus Rohwerten (Abdeckung, AC-PV, Speicherweg) durch sind.
            let (cov, pv_ac, eff) = (self.coverage.clone(), self.pv_ac.clone(), self.efficiency.clone());
            let raw_ready: Arc<dyn Fn() -> bool + Send + Sync> =
                Arc::new(move || cov.is_done() && pv_ac.is_done() && eff.storage.is_backfill_done() && eff.charger.is_backfill_done());
            self.ctx.ports.history_hooks.install(Arc::new(StoreHistoryHooks { store: store.clone(), raw_ready }));
            // S13-7: Monatsablage für die Abregel-Schätzung (`dvhub-actuators` `computeForRange({sections, cache})`).
            self.ctx.ports.history_cache.install(Arc::new(StoreHistoryCache(store.clone())));
        }
        self.ctx.ports.poll_cycle.add("energyCosts", self.costs.clone());
        // Kalibrierte Wechselrichter-Kurve für `dvhub-optimizer`/`dvhub-iface` (Node `ctx.inverterCurve.get()`).
        self.ctx.ports.inverter_curve.install(Arc::new(CurveView(self.efficiency.clone())));
    }
}

/// Port `HistoryCache` über die Tabelle `history_summary_cache` (Node `getHistoryCacheEntries`/`putHistoryCacheEntry`).
struct StoreHistoryCache(Arc<PgHistoryStore>);

#[async_trait::async_trait]
impl dvhub_core::ports::HistoryCache for StoreHistoryCache {
    fn available(&self) -> bool {
        true
    }
    async fn get(&self, prefix: &str) -> Result<std::collections::HashMap<String, (String, Vec<u8>)>, String> {
        use crate::store::HistoryStore as _;
        let m = self.0.get_history_cache_entries(prefix).await.map_err(|e| e.to_string())?;
        Ok(m.into_iter().map(|(k, e)| (k, (e.fingerprint, e.payload))).collect())
    }
    async fn put(&self, key: &str, fingerprint: &str, payload: Vec<u8>) -> Result<(), String> {
        use crate::store::HistoryStore as _;
        self.0.put_history_cache_entry(key, fingerprint, &payload).await.map_err(|e| e.to_string())
    }
}

/// Port `InverterCurveView` über die Kurve der Wirkungsgrad-Jobs.
struct CurveView(Arc<crate::efficiency_calibrator::EfficiencyJobs>);

impl dvhub_core::ports::InverterCurveView for CurveView {
    fn get(&self) -> Option<Value> {
        self.0.curve.get()
    }
    fn charge_curve(&self) -> Option<Value> {
        self.0.charge_curve.get()
    }
}

fn status(n: u16) -> StatusCode {
    StatusCode::from_u16(n).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// `json(res, result.status, result.body)` bzw. Rohtext mit Kopfzeilen.
pub fn respond(r: &ApiResponse) -> Response {
    match &r.raw {
        Some((headers, body)) => {
            let mut resp = dh::text(status(r.status), body.clone());
            for (k, v) in headers {
                if let (Ok(k), Ok(v)) = (http::HeaderName::from_bytes(k.as_bytes()), http::HeaderValue::from_str(v)) {
                    resp.headers_mut().insert(k, v);
                }
            }
            resp
        }
        None => dh::json(status(r.status), &r.body),
    }
}

fn pro_denied(ctx: &Ctx) -> Option<Response> {
    (!ctx.license.require_pro(PRO_FEATURE))
        .then(|| dh::json(StatusCode::FORBIDDEN, &json!({ "error": "pro_required", "feature": PRO_FEATURE })))
}

fn premium_view(q: &Query) -> bool {
    q.get("view").is_some_and(|v| HISTORY_PREMIUM_VIEWS.contains(&v))
}

fn queue_key(req: &Request) -> String {
    req.uri().path_and_query().map_or_else(|| req.uri().path().to_string(), |p| p.as_str().to_string())
}

impl HistoryPackage {
    async fn queued<F, Fut>(&self, q: &HeavyQueue<ApiResponse>, key: &str, f: F) -> Response
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = ApiResponse>,
    {
        match q.run(Some(key), || false, f).await {
            Ok(r) => respond(&r),
            // Node `HEAVY_SKIPPED`: der Aufrufer ist weg, es wird nichts mehr geschrieben.
            Err(_) => dh::json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "ok": false, "error": "skipped" })),
        }
    }

    async fn summary(self: Arc<Self>, req: Request) -> Response {
        let q = Query::of(&req);
        if premium_view(&q)
            && let Some(r) = pro_denied(&self.ctx)
        {
            return r;
        }
        if !self.api.telemetry_enabled {
            return disabled();
        }
        let query = q.pick(&["view", "date", "slots", "estimated", "lean"]);
        let api = self.api.clone();
        self.queued(&self.history_q, &queue_key(&req), || async move { api.get_summary(&query).await }).await
    }

    async fn tariff_scatter(self: Arc<Self>, req: Request) -> Response {
        if let Some(r) = pro_denied(&self.ctx) {
            return r;
        }
        if !self.api.telemetry_enabled {
            return disabled();
        }
        let query = Query::of(&req).pick(&["view", "date", "estimated"]);
        let api = self.api.clone();
        self.queued(&self.history_q, &queue_key(&req), || async move { api.get_tariff_scatter(&query).await }).await
    }

    async fn mispel(self: Arc<Self>, req: Request) -> Response {
        if !self.api.telemetry_enabled {
            return disabled();
        }
        let query = Query::of(&req).pick(&["year"]);
        let api = self.api.clone();
        self.queued(&self.history_q, &queue_key(&req), || async move { api.get_mispel(&query).await }).await
    }

    async fn export(self: Arc<Self>, req: Request) -> Response {
        let q = Query::of(&req);
        if premium_view(&q)
            && let Some(r) = pro_denied(&self.ctx)
        {
            return r;
        }
        if !self.api.telemetry_enabled {
            return disabled();
        }
        let r = self.api.get_export_csv(&q.pick(&["view", "date"])).await;
        match &r.raw {
            Some((headers, body)) if r.status == 200 => {
                let mut resp = dh::text(StatusCode::OK, body.clone());
                for (k, v) in headers {
                    if let (Ok(k), Ok(v)) = (http::HeaderName::from_bytes(k.as_bytes()), http::HeaderValue::from_str(v)) {
                        resp.headers_mut().insert(k, v);
                    }
                }
                resp.headers_mut().insert(http::header::CONTENT_LENGTH, http::HeaderValue::from(body.len()));
                resp
            }
            _ => {
                let body = if r.body.is_null() { json!({ "ok": false, "error": "export failed" }) } else { r.body.clone() };
                dh::json(status(if r.status == 0 { 400 } else { r.status }), &body)
            }
        }
    }

    async fn import_status(self: Arc<Self>) -> Response {
        let cfg = self.ctx.config.effective();
        let telemetry = self.ctx.state.get(dvhub_core::Slice::Telemetry);
        let import = self.ctx.state.get(dvhub_core::Slice::HistoryImport);
        let body = if telemetry.is_object() {
            json!({
                "ok": true,
                "telemetryEnabled": dvhub_config::js::truthy(telemetry.get("enabled")),
                "historyImport": telemetry.get("historyImport").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| (*import).clone()),
            })
        } else {
            json!({
                "ok": true,
                "telemetryEnabled": dvhub_config::js::truthy(cfg.pointer("/telemetry/enabled")),
                "historyImport": (*import).clone(),
            })
        };
        dh::json(StatusCode::OK, &body)
    }

    /// Node `peakBillingReport(ctx.telemetryStore, cfg, {view, date})` (`dvhub-grid`-Kern `dvhub_control::peak_shaving`), Monatswerte
    /// über den Port `peak_store` (`dvhub-store`). Pro immer (auch ohne `view`).
    async fn peak_billing(self: Arc<Self>, req: Request) -> Response {
        use dvhub_control::peak_shaving::{BillingReportStep, peak_billing_report_finish, peak_billing_report_start};
        if let Some(r) = pro_denied(&self.ctx) {
            return r;
        }
        let q = Query::of(&req);
        let view = q.get("view").map(str::to_string);
        let date = q.get("date").map(|d| json!(d));
        let ctx = self.ctx.clone();
        self.queued(&self.history_q, &queue_key(&req), || async move {
            let fail = || ApiResponse::err(500, "peak billing query failed");
            let cfg = ctx.config.effective();
            let store = ctx.ports.peak_store.get();
            let now = ctx.clock.now_ms() as f64;
            match peak_billing_report_start(Some(&cfg), view.as_deref(), date.as_ref(), now, store.available()) {
                Ok(BillingReportStep::Done(s, b)) => ApiResponse::json(s, b),
                Ok(BillingReportStep::Query(bq)) => {
                    match store.peak_billing_months(json!({ "start": bq.start, "end": bq.end, "timeZone": bq.time_zone })).await {
                        Ok(Value::Array(months)) => {
                            let (s, b) = peak_billing_report_finish(&bq, &months);
                            ApiResponse::json(s, b)
                        }
                        _ => fail(),
                    }
                }
                Err(_) => fail(),
            }
        })
        .await
    }

    /// Node `/api/history/raw` (7852): Seite neuester Rohwerte mit Zwischenspeicher.
    async fn raw(self: Arc<Self>, req: Request) -> Response {
        use crate::raw_export as rx;
        let Some(db) = self.ctx.db.clone() else {
            return dh::json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "ok": false, "error": "db not available" }));
        };
        let q = match rx::parse_raw_query(&Query::of(&req)) {
            Ok(q) => q,
            Err(b) => return dh::json(StatusCode::BAD_REQUEST, &b),
        };
        let key = rx::cache_key(&q);
        let now = self.ctx.clock.now_ms();
        if let Some(hit) = self.raw_cache.get(&key, now) {
            return dh::json(StatusCode::OK, &hit);
        }
        let sql_db = PortDb(db);
        let ready = self.live_tables.ready(&sql_db).await;
        let (sql, params) = rx::raw_sql(&q, ready, true);
        let t0 = std::time::Instant::now();
        match crate::store::timed_query(&sql_db, &sql, &params).await {
            Ok(rows) => {
                let payload = rx::raw_page(&rows, q.limit, t0.elapsed().as_millis() as i64);
                self.raw_cache.put(key, now + rx::RAW_CACHE_TTL_MS, payload.clone());
                dh::json(StatusCode::OK, &payload)
            }
            Err(e) => {
                self.ctx.events.push("history_raw_error", json!({ "error": e.to_string() }), dvhub_core::Severity::Info);
                dh::json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e.to_string() }))
            }
        }
    }

    /// Node `/api/history/raw/export.csv` (7980) und `.parquet` (8151): ganze Spanne gestreamt.
    async fn raw_export(self: Arc<Self>, req: Request, format: crate::raw_export::Format) -> Response {
        use crate::raw_export as rx;
        let Some(db) = self.ctx.db.clone() else {
            return dh::json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "ok": false, "error": "db not available" }));
        };
        let q = match rx::parse_raw_query(&Query::of(&req)) {
            Ok(q) => q,
            Err(b) => return dh::json(StatusCode::BAD_REQUEST, &b),
        };
        let ready = self.live_tables.ready(&PortDb(db.clone())).await;
        let (sql, params) = rx::raw_sql(&q, ready, false);
        rx::stream_export(&self.ctx, &db, sql, params, format).await
    }

    /// `/api/history/viz/<karte>` (Node 8793): Pro nur für Woche/Monat/Jahr/Alle, unbekannte Karte 404, Warteschlange
    /// `vizQueue` (3) je `pathname + search`.
    async fn viz(self: Arc<Self>, req: Request) -> Response {
        let q = Query::of(&req);
        if premium_view(&q)
            && let Some(r) = pro_denied(&self.ctx)
        {
            return r;
        }
        let card = req.uri().path().strip_prefix("/api/history/viz/").unwrap_or("").to_string();
        let (view, date, gran) =
            (q.get("view").map(str::to_string), q.get("date").map(str::to_string), q.get("granularity").map(str::to_string));
        if !crate::aggregator::is_known_card(&card) {
            return dh::json(StatusCode::NOT_FOUND, &json!({ "ok": false, "error": format!("unknown viz card: {card}") }));
        }
        let viz = self.viz.clone();
        self.queued(&self.viz_q, &queue_key(&req), || async move {
            viz.card(&card, view.as_deref(), date.as_deref(), gran.as_deref())
                .await
                .unwrap_or_else(|| ApiResponse::err(404, "unknown viz card"))
        })
        .await
    }

    /// `GET /api/inverter-efficiency/curve` (Node `routes-api.js` 5966).
    async fn inverter_curve(self: Arc<Self>) -> Response {
        let curve = self.efficiency.curve.get();
        let auto = self.ctx.config.effective().pointer("/optimizer/inverterEfficiencyAuto") != Some(&Value::Bool(false));
        let applied = auto && curve.as_ref().is_some_and(|c| c.get("status").and_then(Value::as_str) == Some("ok"));
        dh::json(StatusCode::OK, &json!({ "ok": true, "auto": auto, "applied": applied, "curve": curve }))
    }

    async fn costs(self: Arc<Self>) -> Response {
        dh::json(StatusCode::OK, &self.costs.summary())
    }

    async fn eeg_extension(self: Arc<Self>) -> Response {
        let tq = self.ctx.ports.telemetry_query.get();
        if !tq.available() {
            return dh::json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "ok": false, "error": "telemetry store not available" }));
        }
        let cfg = self.ctx.config.effective();
        let plants: Vec<Value> = cfg.pointer("/userEnergyPricing/pvPlants").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut commissioned: Vec<String> = plants
            .iter()
            .filter_map(|p| p.get("commissionedAt").and_then(Value::as_str))
            .filter(|d| {
                let b = d.as_bytes();
                b.len() >= 10
                    && b[..4].iter().all(u8::is_ascii_digit)
                    && b[4] == b'-'
                    && b[5..7].iter().all(u8::is_ascii_digit)
                    && b[7] == b'-'
                    && b[8..10].iter().all(u8::is_ascii_digit)
            })
            .map(str::to_string)
            .collect();
        commissioned.sort();
        let earliest = commissioned.first().cloned();
        let plants_v = Value::Array(plants);
        let total_kwp = dvhub_config::effective_pv::premium_plants_kwp(Some(&plants_v));
        let key = format!("{}|{}", earliest.as_deref().unwrap_or("null"), dvhub_config::js::number_to_string(total_kwp));
        let now = self.ctx.clock.now_ms();
        {
            let g = self.eeg_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((k, at, payload)) = g.as_ref()
                && *k == key
                && now - at < EEG_EXTENSION_CACHE_MS
            {
                let mut m = payload.as_object().cloned().unwrap_or_default();
                m.insert("cached".into(), json!(true));
                return dh::json(StatusCode::OK, &Value::Object(m));
            }
        }
        let store = |payload: &Value| {
            *self.eeg_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((key.clone(), now, payload.clone()));
        };
        let rule = crate::eeg_rules::get_eeg_negative_price_rule(earliest.as_ref().map(|e| json!(e)).as_ref(), Some(total_kwp));
        let rule_name = rule.rule;
        let desc = Some(rule.description.to_string());
        let Some(earliest) = earliest.filter(|_| rule_name != "none") else {
            let payload = json!({
                "ok": true, "applicable": false, "rule": rule_name,
                "reason": if earliest_present(&commissioned) {
                    desc.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| "Anlage nicht §51-betroffen".into())
                } else {
                    "Kein Inbetriebnahmedatum konfiguriert (Einstellungen → Meine Anlage → PV-Anlage → Inbetriebnahme)".into()
                },
                "commissionedAt": commissioned.first(),
            });
            store(&payload);
            return dh::json(StatusCode::OK, &payload);
        };
        if rule_name != "15min" {
            let payload = json!({
                "ok": true, "applicable": false, "rule": rule_name,
                "reason": format!("Bestandsanlage ({}) — der Lebenszeit-Zähler unterstützt aktuell die 15-min-Regel (Inbetriebnahme ab 25.02.2025).",
                    desc.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| rule_name.to_string())),
                "commissionedAt": earliest,
            });
            store(&payload);
            return dh::json(StatusCode::OK, &payload);
        }
        let start_iso = format!("{}T00:00:00.000Z", &earliest[..10]);
        let end_iso = crate::jsv::iso(now);
        let keys = vec!["price_ct_kwh".to_string(), "spot_price_ct_kwh".to_string()];
        let all = match tq.query_series(&keys, &start_iso, &end_iso, Some(3600), None).await {
            Ok(r) => r,
            Err(e) => return dh::json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e.to_string() })),
        };
        let live: Vec<&Value> = all.iter().filter(|r| r.get("key").and_then(Value::as_str) == Some("price_ct_kwh")).collect();
        let rows: Vec<&Value> = if live.is_empty() {
            all.iter().filter(|r| r.get("key").and_then(Value::as_str) == Some("spot_price_ct_kwh")).collect()
        } else {
            live
        };
        let (count, first_ts, last_ts) = count_negative_quarter_slots(&rows);
        let vlvs = crate::eeg_extension::vollast_viertelstunden(count as f64);
        let ext = crate::eeg_extension::extension_from_vollast(vlvs);
        let payload = json!({
            "ok": true, "applicable": true, "rule": rule_name, "commissionedAt": earliest,
            "negQuarterSlots": count, "vollastViertelstunden": crate::jsv::jn(vlvs), "extension": ext,
            "coverage": { "firstPriceTs": first_ts, "lastPriceTs": last_ts, "priceRows": rows.len() },
            "generatedAt": crate::jsv::iso(now),
        });
        store(&payload);
        dh::json(StatusCode::OK, &payload)
    }
}

fn earliest_present(commissioned: &[String]) -> bool {
    !commissioned.is_empty()
}

/// `countNegativeQuarterSlots(priceRows)` (eeg-extension.js).
pub fn count_negative_quarter_slots(rows: &[&Value]) -> (u64, Value, Value) {
    let (mut count, mut first, mut last) = (0u64, Value::Null, Value::Null);
    for r in rows {
        let v = crate::jsv::number(r.get("value"));
        if !v.is_finite() {
            continue;
        }
        if first.is_null() {
            first = r.get("ts").cloned().unwrap_or(Value::Null);
        }
        last = r.get("ts").cloned().unwrap_or(Value::Null);
        if v < 0.0 {
            count += 1;
        }
    }
    (count, first, last)
}

pub(crate) fn disabled() -> Response {
    dh::json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "ok": false, "error": "internal telemetry store disabled" }))
}

type H = fn(Arc<HistoryPackage>, Request) -> std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send>>;

/// Die Routen dieses Pakets (Auth/LAN-Gruppe wie `schema/routes.json`). Pro: tariff-scatter und peak-billing immer (Rahmen,
/// `.pro`); summary/export/viz nur für Woche/Monat/Jahr/Alle (Node `HISTORY_PREMIUM_VIEWS`) – im Handler, darum ohne `.pro`
/// (sonst sperrte der Rahmen auch die Tagesansicht).
pub fn routes_of(pkg: &Arc<HistoryPackage>) -> Vec<RouteDef> {
    let r = |f: H| {
        let p = pkg.clone();
        handler(move |req, _ctx| f(p.clone(), req))
    };
    let get = |path: &'static str, f: H| RouteDef::new(P, Method::GET, PathMatch::Exact(path), AuthClass::LanOrToken, r(f));
    let post = |path: &'static str, f: H| RouteDef::new(P, Method::POST, PathMatch::Exact(path), AuthClass::LanOrToken, r(f));
    vec![
        get("/api/history/summary", |p, q| Box::pin(p.summary(q))).lan_group("history"),
        get("/api/history/tariff-scatter", |p, q| Box::pin(p.tariff_scatter(q))).lan_group("history").pro(PRO_FEATURE),
        get("/api/history/mispel", |p, q| Box::pin(p.mispel(q))).lan_group("history"),
        get("/api/history/export", |p, q| Box::pin(p.export(q))),
        get("/api/history/import/status", |p, _q| Box::pin(p.import_status())).lan_group("history"),
        get("/api/history/peak-billing", |p, q| Box::pin(p.peak_billing(q))).pro(PRO_FEATURE),
        get("/api/history/raw", |p, q| Box::pin(p.raw(q))).lan_group("history"),
        get("/api/history/raw/export.csv", |p, q| Box::pin(p.raw_export(q, crate::raw_export::Format::Csv))).lan_group("history"),
        get("/api/history/raw/export.parquet", |p, q| Box::pin(p.raw_export(q, crate::raw_export::Format::Parquet))).lan_group("history"),
        RouteDef::new(P, Method::GET, PathMatch::Prefix("/api/history/viz/"), AuthClass::LanOrToken, r(|p, q| Box::pin(p.viz(q))))
            .lan_group("history"),
        post("/api/history/import", |p, q| Box::pin(p.import_post(q))),
        post("/api/history/backfill/vrm", |p, q| Box::pin(p.backfill_vrm(q))),
        post("/api/history/backfill/prices", |p, q| Box::pin(p.backfill_prices(q))),
        get("/api/costs", |p, _q| Box::pin(p.costs())).lan_group("status"),
        get("/api/inverter-efficiency/curve", |p, _q| Box::pin(p.inverter_curve())).lan_group("status"),
        get("/api/eeg/extension", |p, _q| Box::pin(p.eeg_extension())).lan_group("history"),
        post("/api/admin/backfill", |p, q| Box::pin(p.admin_backfill(q))),
        get("/api/admin/backfill/status", |p, q| Box::pin(p.admin_backfill_status(q))),
        get("/api/pv-strings", |p, q| Box::pin(p.pv_overview(q))),
        post("/api/pv-strings", |p, q| Box::pin(p.pv_save(q))),
        post("/api/pv-strings/backfill", |p, q| Box::pin(p.pv_backfill(q))),
        get("/api/pv-strings/discover", |p, q| Box::pin(p.pv_discover(q))),
        get("/api/pv-strings/discover-fronius", |p, q| Box::pin(p.pv_discover_fronius(q))),
        get("/api/pv-strings/export.csv", |p, q| Box::pin(p.pv_export(q))),
        get("/api/pv-strings/mppt", |p, q| Box::pin(p.pv_mppt(q))),
        RouteDef::new(
            P,
            Method::GET,
            PathMatch::Exact("/api/pv-strings/mppt-export.csv"),
            AuthClass::TokenOnly,
            r(|p, q| Box::pin(p.pv_mppt_export(q))),
        ),
    ]
}

#[cfg(test)]
mod slot_tarif_tests {
    use super::*;
    use dvhub_core::ports::TariffModel;

    struct NochNichtGeladen;
    impl TariffModel for NochNichtGeladen {
        fn provider_prices_loaded(&self) -> bool {
            false
        }
    }

    /// F2-3: Im Betrieb läuft die Historie über diese Hülle. Reicht sie die Frage nicht durch, gilt still „geladen“.
    #[test]
    fn huelle_reicht_den_ladestand_durch() {
        let dir = std::env::temp_dir().join(format!("dvhub-slot-tarif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("Ordner");
        let ctx = Ctx::for_tests(
            dvhub_core::empty_config(dir.join("config.json")),
            Arc::new(dvhub_core::FakeClock::new(0)),
            dvhub_core::Paths::for_tests(dir),
        );
        ctx.ports.tariff_model.install(Arc::new(NochNichtGeladen));
        assert!(!SlotTariff(ctx).provider_prices_loaded());
    }
}

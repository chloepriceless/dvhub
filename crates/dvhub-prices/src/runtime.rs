//! Laufzeit von `dvhub-prices`: ein Satz Dienste je Prozess (Day-Ahead, Anbieterpreis, LUOX, Preisprognose), Port
//! `PriceSource`, Scheiben `epex`/`userEnergyPricing`/`prices` und der Systemhinweis `pricing_period_ending`.
//!
//! Node verdrahtet das in `server.js`; `routes(ctx)` und `services(ctx)` teilen sich hier dieselbe Laufzeit (je
//! `Ctx`, erkannt an seiner Uhr).

use crate::applicable_values::{ApplicableValueConfig, ApplicableValueService, FetchSources};
use crate::epex_fetch::{EpexFetcher, EpexHooks, price_slots};
use crate::fetch::{Fetch, OutboundFetch, Redirecting};
use crate::luox_service::LuoxService;
use crate::market_values::MarketValueService;
use crate::price_outlook::{GetCfg, ImportMemo, PriceOutlookService};
use crate::price_store::ProviderStore;
use crate::pricing_period_warning::{WARNING_ID, pricing_period_end_warning};
use crate::store::{PortError, PortResult, Store, store_from_ctx};
use crate::tariff_tariff_provider::{LiveClients, TariffProviderService};
use crate::user_energy_pricing::CompiledPricing;
use dvhub_core::bus::CommandOrigin;
use dvhub_core::ports::{MarketValues, PriceSlot, PriceSource, UserPrice};
use dvhub_core::{Command, Ctx, EventLog, Severity, Slice};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

/// Node `telemetryStore.getTelemetryBounds()` → `{earliest, latest}` (ISO oder `null`). Im Betrieb kommt sie von der Ablage (`PriceStore::telemetry_bounds`); ohne Ablage liefert sie `NotYet` und der Nachholtakt ruht still.
pub type BoundsFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = PortResult<Value>> + Send>> + Send + Sync>;

/// Node `MARKET_VALUE_BACKFILL_INTERVAL_MS`.
pub const MARKET_VALUE_BACKFILL_INTERVAL_MS: u64 = 30 * 60 * 1000;
/// Node `MARKET_VALUE_BACKFILL_MAX_YEARS_PER_RUN`.
pub const MARKET_VALUE_BACKFILL_MAX_YEARS_PER_RUN: f64 = 2.0;

/// `historicalMarketValueBackfillYears({bounds, now})`: Jahre von `earliest` bis `min(latest, Vorjahr)`. Wie Node:
/// fehlende Grenzen werden zu `Number('') = 0` (beide fehlen → `[0]`).
pub fn historical_market_value_backfill_years(bounds: &Value, now_ms: i64) -> Vec<i64> {
    let current_year = dvhub_types::tz::civil_from_days(now_ms.div_euclid(86_400_000)).0;
    let year_of = |k: &str| -> Option<i64> {
        let v = bounds.get(k);
        let s = if crate::js::truthy(v) { crate::js::to_js_string(v) } else { String::new() };
        let head: String = s.chars().take(4).collect();
        let n = crate::js::number(Some(&Value::String(head)));
        (n.is_finite() && n.fract() == 0.0).then_some(n as i64)
    };
    let (Some(earliest), Some(latest)) = (year_of("earliest"), year_of("latest")) else { return Vec::new() };
    let end = latest.min(current_year - 1);
    if end < earliest {
        return Vec::new();
    }
    (earliest..=end).collect()
}

/// Alle Dienste von `dvhub-prices`.
pub struct PricesRuntime {
    pub get_cfg: GetCfg,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub prices: Arc<ProviderStore>,
    pub epex: Arc<EpexFetcher>,
    pub tariff: Arc<TariffProviderService>,
    pub luox: Arc<LuoxService>,
    pub outlook: Arc<PriceOutlookService>,
    pub memo: ImportMemo,
    pub store: Store,
    /// Abrufschicht (Upstream-Routen `/api/epex/zones|gaps|backfill`).
    pub fetch: Arc<dyn Fetch>,
    /// Anzulegende Werte (BNetzA, zentral mit Rückfall).
    pub applicable: Arc<ApplicableValueService>,
    /// Marktwerte Solar.
    pub market_values: Arc<MarketValueService>,
    /// Grenzen der Messreihen für den Marktwert-Nachholtakt.
    pub telemetry_bounds: BoundsFn,
    pub events: EventLog,
    /// Zuletzt vorberechnete Preis-Einstellung je `pricing`: die Historie fragt je Viertelstunde
    /// mit derselben Einstellung; Konfig-Speichern ändert `pricing` und baut damit neu.
    compiled_pricing: Mutex<Option<(Value, Arc<CompiledPricing>)>>,
}

/// Je `Ctx` eine Laufzeit. Die Laufzeit hält die Uhr des `Ctx` selbst fest, ihre Adresse kann also nicht neu vergeben
/// werden, solange der Eintrag lebt.
type Registry = Mutex<HashMap<usize, Arc<PricesRuntime>>>;

fn registry() -> &'static Registry {
    static R: OnceLock<Registry> = OnceLock::new();
    R.get_or_init(Registry::default)
}

fn key(ctx: &Ctx) -> usize {
    Arc::as_ptr(&ctx.clock) as *const () as usize
}

/// Die Laufzeit zu diesem `Ctx` (einmal je Prozess angelegt).
pub fn runtime(ctx: &Ctx) -> Arc<PricesRuntime> {
    let mut r = registry().lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(r.entry(key(ctx)).or_insert_with(|| {
        Arc::new(PricesRuntime::new(ctx, Arc::new(Redirecting(OutboundFetch::new(ctx.http.clone()))), store_from_ctx(ctx)))
    }))
}

/// Tests: eine selbst gebaute Laufzeit (z. B. mit `ScriptedFetch` und `MemStore`) für diesen `Ctx` einsetzen.
pub fn install(ctx: &Ctx, rt: Arc<PricesRuntime>) {
    registry().lock().unwrap_or_else(PoisonError::into_inner).insert(key(ctx), rt);
}

/// Node: `eosForecastBridge.push()` + `optimizerService.requestEosReplanIfSparse(reason)` – an `dvhub-optimizer` als Befehl.
fn eos_push(ctx: &Ctx, reason: &'static str) -> Arc<dyn Fn(&str) + Send + Sync> {
    let bus = ctx.bus.clone();
    let events = ctx.events.clone();
    Arc::new(move |date: &str| {
        let (bus, events, date) = (bus.clone(), events.clone(), date.to_string());
        tokio::spawn(async move {
            let cmd = Command::new("eos_forecast_push", json!({ "reason": reason, "date": date }), CommandOrigin::Internal("prices"));
            match bus.send("optimizer", cmd).await {
                Ok(()) | Err(dvhub_core::CommandError::NoTarget(_)) => {}
                Err(e) => events.push(
                    "eos_forecast_bridge_error",
                    json!({ "phase": format!("{reason}_arrived"), "error": e.to_string() }),
                    Severity::Info,
                ),
            }
        });
    })
}

impl PricesRuntime {
    /// Aufbau mit eigener Abrufschicht (Tests: `ScriptedFetch`) und Preis-Ablage (`None` = keine; Betrieb:
    /// [`store_from_ctx`]). Die Marktwert-Ablage kommt aus dem `Ctx` (Port, nur mit `ctx.db`).
    pub fn new(ctx: &Ctx, fetch: Arc<dyn Fetch>, store: Store) -> Self {
        let config = ctx.config.clone();
        let get_cfg: GetCfg = Arc::new(move || config.effective().to_value());
        let clock = Arc::clone(&ctx.clock);
        let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(move || clock.now_ms());
        let prices = Arc::new(ProviderStore::new());
        let epex_state = ctx.state.writer(Slice::Epex).ok();
        let changed: Option<Arc<dyn Fn(&Value) + Send + Sync>> =
            epex_state.map(|w| Arc::new(move |v: &Value| w.set(v.clone())) as Arc<dyn Fn(&Value) + Send + Sync>);
        // Node `epex-fetch.js:266,279` `ctx.healthTracker?.recordSample('epex', { latencyMs, success })`: der Haken geht
        // an den Port `IntegrationHealthSink` (je Abruf neu gelesen; `serve` setzt den `dvhub-api`-Adapter auf
        // `integrations_health::record_sample` ein, sonst die Leer-Umsetzung).
        let health_sink = ctx.ports.integration_health.clone();
        let epex = Arc::new(EpexFetcher::new(
            Arc::clone(&get_cfg),
            Arc::clone(&fetch),
            Arc::clone(&now),
            Some(ctx.events.clone()),
            store.clone(),
            EpexHooks {
                tomorrow_arrived: Some(eos_push(ctx, "dayahead")),
                changed,
                health: Some(Arc::new(move |ok: bool, ms: i64| health_sink.get().record("epex", ok, ms))),
            },
        ));
        let luox = Arc::new(LuoxService::new(
            Arc::clone(&get_cfg),
            Arc::clone(&fetch),
            Arc::clone(&now),
            Some(ctx.events.clone()),
            store.clone(),
            ctx.paths.data_dir.clone(),
        ));
        epex.set_luox(Arc::clone(&luox) as Arc<dyn crate::epex_fetch::LuoxDayAhead>);
        let clients = Arc::new(LiveClients {
            fetch: Arc::clone(&fetch),
            cache_file: ctx.paths.data_dir.join("tariff-provider").join("lichtblick-token.json"),
            now: Arc::clone(&now),
            luox: Some(Arc::clone(&luox)),
        });
        let e2 = Arc::clone(&epex);
        let tariff = Arc::new(TariffProviderService::new(
            Arc::clone(&get_cfg),
            Arc::clone(&now),
            Some(ctx.events.clone()),
            store.clone(),
            Arc::clone(&prices),
            clients,
            Arc::new(move || e2.state().get("data").cloned().unwrap_or(Value::Null)),
            Some(eos_push(ctx, "tariff")),
        ));
        let ua = format!(
            "DVhub/{} (price-outlook)",
            env!("CARGO_PKG_VERSION").chars().filter(|c| c.is_ascii_alphanumeric() || ".+-".contains(*c)).collect::<String>()
        );
        let outlook = Arc::new(PriceOutlookService::new(
            Arc::clone(&get_cfg),
            Arc::clone(&fetch),
            Some(ctx.paths.data_dir.join("price_outlook_cache.json")),
            Arc::clone(&ctx.clock),
            Some(ctx.events.clone()),
            ua,
        ));
        let applicable = Arc::new(ApplicableValueService::new(
            Some(ctx.paths.data_dir.join(crate::applicable_values::CACHE_FILE)),
            ApplicableValueConfig::from_cfg(Arc::clone(&get_cfg)),
            Arc::new(FetchSources(Arc::clone(&fetch))),
            Arc::clone(&now),
            Some(ctx.events.clone()),
        ));
        let market_values = Arc::new(
            MarketValueService::new(
                Arc::clone(&fetch),
                Arc::clone(&fetch),
                crate::market_values::market_value_store_from_ctx(ctx),
                Arc::clone(&now),
                MarketValueService::central_base_url_from_cfg(Arc::clone(&get_cfg)),
            )
            .with_events(ctx.events.clone()),
        );
        // Node `telemetryStore.getTelemetryBounds()`: über die Ablage (Port `ctx.ports.price_store`, `dvhub-store`), bei jedem
        // Takt neu gelesen; ohne Ablage läuft der Takt gar nicht (siehe `market_value_backfill_tick`).
        let bounds_store = store.clone();
        let telemetry_bounds: BoundsFn = Arc::new(move || {
            let s = bounds_store.clone();
            Box::pin(async move {
                match s {
                    Some(s) => s.telemetry_bounds().await,
                    None => Err(PortError::NotYet("telemetry_bounds ohne Ablage")),
                }
            })
        });
        Self {
            get_cfg,
            now,
            prices,
            epex,
            tariff,
            luox,
            outlook,
            memo: ImportMemo::default(),
            store,
            fetch,
            applicable,
            market_values,
            telemetry_bounds,
            events: ctx.events.clone(),
            compiled_pricing: Mutex::new(None),
        }
    }

    /// Vorberechnete Preis-Einstellung für `pricing` (die letzte wird wiederverwendet, solange `pricing` gleich ist).
    pub fn compiled_pricing(&self, pricing: &Value) -> Arc<CompiledPricing> {
        let mut g = self.compiled_pricing.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((p, c)) = g.as_ref()
            && p == pricing
        {
            return Arc::clone(c);
        }
        let c = Arc::new(CompiledPricing::new(pricing));
        *g = Some((pricing.clone(), Arc::clone(&c)));
        c
    }

    /// Andere Quelle für die Messreihen-Grenzen (Tests); im Betrieb die Ablage (`PriceStore::telemetry_bounds`).
    #[must_use]
    pub fn with_telemetry_bounds(mut self, f: BoundsFn) -> Self {
        self.telemetry_bounds = f;
        self
    }

    /// `startAutomaticMarketValueBackfill()`: nur mit Ablage; Jahre aus den Messreihen-Grenzen, höchstens zwei je
    /// Lauf. Fehler → `market_value_backfill_error`.
    pub async fn market_value_backfill_tick(&self) -> Value {
        if self.store.is_none() {
            return Value::Null;
        }
        match (self.telemetry_bounds)().await {
            Err(PortError::NotYet(_)) => Value::Null,
            Err(e) => {
                self.events.push("market_value_backfill_error", json!({ "error": e.to_string() }), Severity::Error);
                Value::Null
            }
            Ok(bounds) => {
                let years = historical_market_value_backfill_years(&bounds, (self.now)());
                if years.is_empty() {
                    return Value::Null;
                }
                let years: Vec<Value> = years.into_iter().map(Value::from).collect();
                self.market_values.backfill_missing_solar_market_values(&years, Some(MARKET_VALUE_BACKFILL_MAX_YEARS_PER_RUN), 1500).await
            }
        }
    }

    /// `GET /api/price/outlook` ohne `horizonHint` (gehört `dvhub-optimizer`, siehe Abweichungen).
    pub fn outlook_payload(&self, ctx: &Ctx) -> Value {
        let cfg = (self.get_cfg)();
        let now = (self.now)() as f64;
        let epex = self.epex.state();
        // Node `state.optimizer.eosPriceTail`: `dvhub-optimizer` schreibt ihn in die eigene Scheibe `optimizer` (ports::plan).
        let optimizer = ctx.state.get(Slice::Optimizer);
        let cur = self.outlook.current(now);
        let mut payload = crate::price_outlook::build_price_outlook_payload(
            &self.prices,
            &self.memo,
            epex.get("data"),
            optimizer.get("eosPriceTail"),
            &cfg,
            Some(&cur),
            now,
        );
        let end = horizon_outlook_end_ms(epex.get("data"), cur.outlook.as_deref(), now);
        let hint = ctx.ports.eos_horizon_hint.get().horizon_hint(end, now);
        if let Value::Object(m) = &mut payload {
            m.insert("horizonHint".into(), hint);
        }
        payload
    }

    /// `userEnergyPricingSummary()` für `/api/status`.
    pub fn user_energy_pricing_summary(&self) -> Value {
        let cfg = (self.get_cfg)();
        let tz = cfg.get("schedule").and_then(|s| s.get("timezone")).and_then(Value::as_str).unwrap_or("Europe/Berlin").to_string();
        let st = self.epex.state();
        let current_ts = self.epex.now_next((self.now)()).get("current").and_then(|c| c.get("ts")).cloned();
        crate::user_energy_pricing::user_energy_pricing_summary(&self.prices, &cfg, st.get("data"), current_ts.as_ref(), (self.now)(), &tz)
    }

    /// Systemhinweis `pricing_period_ending` neu bewerten (Start, alle 10 min, Konfig-Änderung).
    pub fn refresh_period_warning(&self, ctx: &Ctx) {
        let cfg = (self.get_cfg)();
        let tz = cfg.get("schedule").and_then(|s| s.get("timezone")).and_then(Value::as_str);
        match pricing_period_end_warning(cfg.get("userEnergyPricing").unwrap_or(&Value::Null), (self.now)(), tz, None) {
            Some(msg) => ctx.state.warn(WARNING_ID, &msg, false),
            None => ctx.state.clear_warning(WARNING_ID),
        }
    }
}

/// Port `PriceSource`: Day-Ahead-Abschnitte und Nutzerpreis je Zeitpunkt.
pub struct RuntimePriceSource(pub Weak<PricesRuntime>);

impl PriceSource for RuntimePriceSource {
    fn slots(&self, from_ms: i64, to_ms: i64) -> Vec<PriceSlot> {
        self.0.upgrade().map(|rt| price_slots(&rt.epex.state(), from_ms, to_ms)).unwrap_or_default()
    }
    /// Wie Node `epexNowNext().current`: bei einer Lücke gilt der letzte vorhandene Wert, auch nach einem gescheiterten Abruf.
    fn current_price(&self, now_ms: i64) -> Option<f64> {
        let rt = self.0.upgrade()?;
        dvhub_core::ports::market::market_row_at(&rt.epex.state(), now_ms)?.get("ct_kwh")?.as_f64()
    }
    fn slot_price(&self, ts_ms: i64) -> Option<UserPrice> {
        let rt = self.0.upgrade()?;
        let cfg = (rt.get_cfg)();
        let tz = cfg.get("schedule").and_then(|s| s.get("timezone")).and_then(Value::as_str).unwrap_or("Europe/Berlin").to_string();
        let st = rt.epex.state();
        let market = dvhub_core::ports::market::market_row_at(&st, ts_ms).and_then(|r| r["ct_kwh"].as_f64());
        let pricing = rt.compiled_pricing(cfg.get("userEnergyPricing").unwrap_or(&json!({})));
        let row = json!({"ts":ts_ms, "ct_kwh":market});
        let import = Some(pricing.import_price(&rt.prices, Some(&row), &tz)?);
        let period = Some(pricing.context_at_ms(Some(ts_ms), &tz).tariff_key.clone()).filter(|k| !k.is_empty());
        Some(UserPrice { import_ct_kwh: import, export_ct_kwh: None, period_id: period })
    }
}

/// Ports dieses Pakets einsetzen: `PriceSource` und `MarketValues` (beim Start des Dienstes `prices`).
pub fn install_ports(ctx: &Ctx, rt: &Arc<PricesRuntime>) {
    ctx.ports.prices.install(Arc::new(RuntimePriceSource(Arc::downgrade(rt))));
    ctx.ports.market_values.install(Arc::new(RuntimeMarketValues(Arc::downgrade(rt))));
    ctx.ports.tariff_model.install(Arc::new(RuntimeTariffModel(Arc::downgrade(rt))));
    // Node `server.js:2334` legt `ctx.priceOutlook` immer an; EOS-Brücke (`dvhub-optimizer`) und `/api/eos/plan` lesen ihn.
    ctx.ports.price_outlook.install(Arc::new(RuntimePriceOutlook(Arc::downgrade(rt))));
}

/// Port `PriceOutlookPort`: der Preisausblick dieser Laufzeit.
pub struct RuntimePriceOutlook(pub Weak<PricesRuntime>);

#[async_trait::async_trait]
impl dvhub_core::ports::PriceOutlookPort for RuntimePriceOutlook {
    /// Node `priceSlotsForEos`: `await svc.ensureFresh()` (Fehler still), dann `svc.current(Date.now())` – die Uhr wird
    /// nach dem Abruf neu gelesen wie Node; `_now_ms` (Zeit vor dem Abruf) bleibt unbenutzt.
    async fn current(&self, _now_ms: f64) -> Option<Value> {
        let rt = self.0.upgrade()?;
        rt.outlook.ensure_fresh(false).await;
        Some(rt.outlook.current((rt.now)() as f64).to_json())
    }
    /// Node `fillPriceSlotsFromOutlook(realSlots, {outlook, untilMs, nowMs})` mit der Prognose aus `current()`.
    fn fill_price_slots(&self, real: &[Value], outlook: &Value, until_ms: f64, now_ms: f64) -> Value {
        let o = Some(outlook).filter(|o| crate::js::truthy(Some(o))).and_then(crate::price_outlook::Outlook::from_json);
        crate::price_outlook::fill_price_slots_from_outlook(real, o.as_ref(), until_ms, now_ms).to_json()
    }
    /// Node `horizonHintFor`: `priceOutlook.current(nowMs).outlook` (ohne Abruf) → [`horizon_outlook_end_ms`].
    fn horizon_outlook_end_ms(&self, epex_data: Option<&Value>, now_ms: f64) -> Option<f64> {
        let rt = self.0.upgrade()?;
        let cur = rt.outlook.current(now_ms);
        horizon_outlook_end_ms(epex_data, cur.outlook.as_deref(), now_ms)
    }
}

/// Node `ctx.priceOutlook?.current?.()` für `/api/integrations` (`priceOutlook`-Feld, `dvhub-api`): ohne Abruf, Uhr des `Ctx`.
/// `serve` (`dvhub`) reicht das über `DienstHaken::price_outlook_current` weiter.
pub fn outlook_current_json(ctx: &Ctx) -> Value {
    let rt = runtime(ctx);
    rt.outlook.current((rt.now)() as f64).to_json()
}

/// Ende der Preisprognose für den Horizont-Hinweis (Node `horizonHintFor`): ab dem Ende der festen Preise lückenlos,
/// nur wenn die festen Preise mindestens jetzt + 1 h 15 min decken; sonst `None`.
pub fn horizon_outlook_end_ms(epex_data: Option<&Value>, outlook: Option<&crate::price_outlook::Outlook>, now_ms: f64) -> Option<f64> {
    let rows: Vec<Value> = epex_data
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|r| {
                    let ts = crate::js::number(r.get("ts"));
                    let ct = crate::js::number(r.get("ct_kwh"));
                    // `new Date(ts).toISOString()` wirft jenseits von ±8,64e15 → Node fängt und gibt `null`
                    (ts.is_finite() && ct.is_finite())
                        .then(|| (ts.abs() <= 8.64e15).then(|| json!({ "start": dvhub_types::jsdate::iso(ts as i64), "ctKwh": ct })))
                })
                .collect::<Option<Vec<Value>>>()
        })
        .unwrap_or(Some(Vec::new()))?;
    let (real_end, _) = crate::price_outlook::real_price_coverage(&rows);
    let o = outlook?;
    if real_end.is_finite() && real_end >= now_ms + crate::price_outlook::MIN_REAL_AHEAD_MS as f64 {
        crate::price_outlook::outlook_contiguous_end_ms(Some(o), real_end)
    } else {
        None
    }
}

/// Port `TariffModel` für die Historie: Anbieterpreis-Speicher dieser Laufzeit und die Tarif-
/// Funktionen aus `config-model.js`. Die Zeitzone kommt vom Aufrufer (`tz`, wie Node `options.timeZone`):
/// `dvhub-optimizer` gibt `optimizer.timezone` weiter (Node `cost-model.js:122`), `dvhub-history` bleibt bei Berlin (Node
/// `history-runtime.js:2130–2136` ruft die Funktionen ohne `options`; Fallback Berlin in `config-model.js`
/// `const timeZone = options.timeZone || BERLIN_TIME_ZONE`). Umgekehrte Default-Richtung (Q6, s. Zonen-Vertrag
/// in `dvhub-core::ports::market`): die Impl übersteuert die alten Signaturen ohne Zone mit dem Fallback
/// Berlin auf die respective `…_with_tz`-Methode — die Historie bleibt damit Berlin wie Node.
pub struct RuntimeTariffModel(pub Weak<PricesRuntime>);

#[async_trait::async_trait]
impl dvhub_core::ports::TariffModel for RuntimeTariffModel {
    fn provider_mode_in_use(&self, pricing: &Value) -> bool {
        crate::provider_pricing::provider_mode_in_use(pricing, None)
    }
    async fn when_provider_prices_loaded(&self) {
        if let Some(rt) = self.0.upgrade() {
            rt.prices.when_loaded(std::time::Duration::from_millis(15_000)).await;
        }
    }
    fn provider_prices_loaded(&self) -> bool {
        self.0.upgrade().is_some_and(|rt| rt.tariff.stored_prices_loaded())
    }
    fn first_provider_slot_ms(&self) -> Option<i64> {
        self.0.upgrade()?.prices.first_slot_ms()
    }
    fn provider_slot_at(&self, ts_ms: i64) -> bool {
        self.0.upgrade().is_some_and(|rt| rt.prices.slot_at_ms(ts_ms).is_some())
    }
    fn has_provider_estimate(&self) -> bool {
        self.0.upgrade().is_some_and(|rt| rt.prices.estimate().is_some())
    }
    fn resolve_base_tariff_valid_from(&self, pricing: &Value, today: &str, first_provider_price_date: Option<&str>) -> Value {
        crate::user_energy_pricing::resolve_base_tariff_valid_from(
            pricing,
            Some(&json!(today)),
            first_provider_price_date.map(|d| json!(d)).as_ref(),
        )
    }
    fn resolve_user_import_price_ct_kwh_for_slot_with_tz(
        &self,
        ts: &str,
        market_ct_kwh: Option<f64>,
        tz: &str,
        pricing: &Value,
    ) -> Option<f64> {
        let rt = self.0.upgrade()?;
        let row = json!({ "ts": ts, "ct_kwh": market_ct_kwh });
        rt.compiled_pricing(pricing).import_price(&rt.prices, Some(&row), tz)
    }
    /// Alte Signatur ohne Zone – Historie bleibt Berlin wie Node (Fallback `config-model.js:7557`).
    fn resolve_user_import_price_ct_kwh_for_slot(&self, ts: &str, market_ct_kwh: Option<f64>, pricing: &Value) -> Option<f64> {
        self.resolve_user_import_price_ct_kwh_for_slot_with_tz(ts, market_ct_kwh, "Europe/Berlin", pricing)
    }
    fn describe_user_import_tariff_for_slot_with_tz(&self, ts: &str, tz: &str, pricing: &Value) -> Value {
        match self.0.upgrade() {
            // Historie je Viertelstunde: ohne Blick nach vorn (A-P14-22); ohne Bänder gleich `describe`.
            Some(rt) => rt.compiled_pricing(pricing).describe_brief(crate::js::ts_of(Some(&json!(ts))), tz),
            None => crate::user_energy_pricing::CompiledPricing::new(pricing).describe_brief(crate::js::ts_of(Some(&json!(ts))), tz),
        }
    }
    /// Alte Signatur ohne Zone; s. o. (Fallback Berlin).
    fn describe_user_import_tariff_for_slot(&self, ts: &str, pricing: &Value) -> Value {
        self.describe_user_import_tariff_for_slot_with_tz(ts, "Europe/Berlin", pricing)
    }
    fn resolve_user_import_tariff_mode_for_timestamp_with_tz(&self, ts: &str, tz: &str, pricing: &Value) -> String {
        match self.0.upgrade() {
            Some(rt) => rt.compiled_pricing(pricing).tariff_mode_at(crate::js::ts_of(Some(&json!(ts))), tz).to_string(),
            None => crate::user_energy_pricing::resolve_user_import_tariff_mode_for_timestamp(Some(&json!(ts)), pricing, tz).to_string(),
        }
    }
    /// Alte Signatur ohne Zone; s. o. (Fallback Berlin).
    fn resolve_user_import_tariff_mode_for_timestamp(&self, ts: &str, pricing: &Value) -> String {
        self.resolve_user_import_tariff_mode_for_timestamp_with_tz(ts, "Europe/Berlin", pricing)
    }
    // Die Vergleichs-Funktionen hängen am lokalen Datum (Node `resolveComparisonFixedPriceForDate(localDate, pricing)`
    // ohne `options`); `tz` wird nur für die signaturgleiche Kette mitgeführt.
    fn resolve_comparison_fixed_price_for_date_with_tz(&self, local_date: &str, _tz: &str, pricing: &Value) -> Value {
        crate::user_energy_pricing::resolve_comparison_fixed_price_for_date(Some(&json!(local_date)), pricing)
    }
    /// Alte Signatur ohne Zone; s. o. (Fallback Berlin).
    fn resolve_comparison_fixed_price_for_date(&self, local_date: &str, pricing: &Value) -> Value {
        self.resolve_comparison_fixed_price_for_date_with_tz(local_date, "Europe/Berlin", pricing)
    }
    fn resolve_comparison_base_fee_for_date_with_tz(&self, local_date: &str, _tz: &str, pricing: &Value) -> Value {
        crate::user_energy_pricing::resolve_comparison_base_fee_for_date(Some(&json!(local_date)), pricing)
    }
    /// Alte Signatur ohne Zone; s. o. (Fallback Berlin).
    fn resolve_comparison_base_fee_for_date(&self, local_date: &str, pricing: &Value) -> Value {
        self.resolve_comparison_base_fee_for_date_with_tz(local_date, "Europe/Berlin", pricing)
    }
}

/// Port `MarketValues` (Node `ctx.getSolarMarketValueSummary`, `ctx.getApplicableValueSummary`,
/// `ctx.getApplicableValueStatus`) für Historie, EOS und `/api/config`.
pub struct RuntimeMarketValues(pub Weak<PricesRuntime>);

#[async_trait::async_trait]
impl MarketValues for RuntimeMarketValues {
    async fn solar_market_values(&self, year: i32) -> Value {
        let Some(rt) = self.0.upgrade() else { return Value::Null };
        // Node: `getSolarMarketValueSummary({year})` ohne throwOnError; ein Fehlschlag (ohne Ablage) lehnt ab → `Null`.
        rt.market_values.get_solar_market_value_summary(Some(&json!(year)), false).await.unwrap_or(Value::Null)
    }
    async fn backfill_solar_market_values(&self, years: &[i32]) {
        if let Some(rt) = self.0.upgrade() {
            let years: Vec<Value> = years.iter().map(|y| json!(y)).collect();
            rt.market_values.backfill_missing_solar_market_values(&years, None, 1500).await;
        }
    }
    /// Node `resolveApplicableValueCtKwh(cfg)` (`eos-forecast-bridge.js:948–966`) = `summarizeWeightedApplicableValue`.
    async fn weighted_applicable_value_ct(&self, year: i32, uep: &Value) -> Option<f64> {
        let ov = dvhub_config::js::to_number(uep.get("applicableValueOverrideCtKwh"));
        if ov.is_finite() && ov > 0.0 {
            return Some(ov);
        }
        let rt = self.0.upgrade()?;
        let plants = uep.get("pvPlants").filter(|v| v.is_array()).cloned().unwrap_or_else(|| json!([]));
        let summary = rt.applicable.get_applicable_value_summary(Some(&json!(year)), Some(&plants));
        weighted_applicable_value(&plants, |at, kwp| {
            summary.get_applicable_value_ct_kwh(Some(&json!(at)), Some(&crate::js::jnum(kwp)), None)
        })
    }
    async fn applicable_values_by_month(&self, year: i32, pv_plants: &Value) -> Value {
        let Some(rt) = self.0.upgrade() else { return Value::Null };
        rt.applicable.get_applicable_value_summary(Some(&json!(year)), Some(pv_plants)).to_json()
    }
    async fn applicable_value_ct_kwh(&self, year: i32, commissioned_at: &str, kwp: f64, feed_type: &str) -> Option<f64> {
        let rt = self.0.upgrade()?;
        let s = rt.applicable.get_applicable_value_summary(Some(&json!(year)), None);
        s.get_applicable_value_ct_kwh(Some(&json!(commissioned_at)), Some(&crate::js::jnum(kwp)), Some(feed_type))
    }
    fn applicable_value_status(&self) -> Value {
        self.0.upgrade().map_or(Value::Null, |rt| rt.applicable.get_status())
    }
}

/// Nach kWp gewichteter anzulegender Wert (`summarizeWeightedApplicableValue`, history-runtime.js:998ff.) für den Fall ohne
/// Handwert: `None` (Node `null`), sobald eine Anlage ohne Inbetriebnahme, ohne Größe oder ohne Wert für ihren Monat ist.
fn weighted_applicable_value(plants: &Value, lookup: impl Fn(&str, f64) -> Option<f64>) -> Option<f64> {
    let plants = plants.as_array().filter(|a| !a.is_empty())?;
    let (mut total, mut weighted) = (0.0, 0.0);
    let mut unresolved = false;
    for p in plants {
        let kwp = dvhub_config::js::to_number(dvhub_config::effective_pv::premium_kwp_of(p));
        if !kwp.is_finite() || kwp <= 0.0 {
            continue;
        }
        total += kwp;
        let at = p.get("commissionedAt").and_then(Value::as_str).unwrap_or_default();
        let b = at.as_bytes();
        if !(b.len() >= 7 && b[..4].iter().all(u8::is_ascii_digit) && b[4] == b'-' && b[5..7].iter().all(u8::is_ascii_digit)) {
            unresolved = true;
            continue;
        }
        match lookup(at, kwp).filter(|x| x.is_finite()) {
            Some(ct) => weighted += kwp * ct,
            None => unresolved = true,
        }
    }
    if total <= 0.0 || unresolved {
        return None;
    }
    Some(((weighted / total) * 100.0).round() / 100.0)
}

#[cfg(test)]
mod weighted_tests {
    use super::weighted_applicable_value;
    use serde_json::json;

    #[test]
    fn gewichtet_nach_kwp_und_gibt_bei_luecke_nichts() {
        let plants = json!([{ "kwp": 10, "commissionedAt": "2024-03" }, { "kwp": 30, "commissionedAt": "2025-01-15" }]);
        let ct = |at: &str, _k: f64| Some(if at.starts_with("2024") { 9.0 } else { 7.0 });
        assert_eq!(weighted_applicable_value(&plants, ct), Some(7.5));
        assert_eq!(weighted_applicable_value(&plants, |at, _| (!at.starts_with("2025")).then_some(9.0)), None);
        assert_eq!(weighted_applicable_value(&json!([{ "kwp": 5 }]), ct), None);
        assert_eq!(weighted_applicable_value(&json!([]), ct), None);
    }
}

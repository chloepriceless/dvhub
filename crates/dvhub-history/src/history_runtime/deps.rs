//! Abhängigkeiten und Argumente (`createHistoryRuntime`, `getSummary`).

use super::*;

// ── Abhängigkeiten ─────────────────────────────────────────────────────────

/// Lader für Marktwerte weiterer Jahre (Node `loadSolarMarketValues(year)`).
pub type MarketValueLoader = Arc<dyn Fn(i64) -> Pin<Box<dyn Future<Output = Option<Value>> + Send>> + Send + Sync>;

/// `curtailmentService.computeForRange({from, to, sections?})` (Node `history-runtime.js:1186-1219`, Anschluss
/// `getCurtailmentService` :1734 und `server.js:2860`). Argument: zwei UTC-ISO-Zeiten (`from`, `to`);
/// Drittes Argument: abgeschlossene Monate am Anfang des Fensters `[{startUtc, endUtc, dataFp}]` aus der
/// Monatsablage der Jahresansicht (Node `sections`, nur mit Ablage; die Ablage selbst liegt am Port `history_cache`).
/// Ergebnis in Node-Form `{ok, curtailedKwh, negSlots, computedSlots, fallbackSlots, …}`; `None` = Dienstfehler
/// (Node `catch`), dann wie ohne Dienst der PVGIS-Rückfall.
pub type CurtailmentEstimateFn =
    Arc<dyn Fn(String, String, Option<Value>) -> Pin<Box<dyn Future<Output = Option<Value>> + Send>> + Send + Sync>;

pub(super) static CURTAILMENT_ESTIMATE: std::sync::OnceLock<CurtailmentEstimateFn> = std::sync::OnceLock::new();

/// Prozessweiten Haken setzen (Verdrahtung in `dvhub` `serve`: Bus-Befehl `curtailment_compute` an den `dvhub-actuators`-Dienst);
/// die erste Verdrahtung gewinnt, wie die Fassaden der übrigen Pakete.
pub fn set_curtailment_estimate(hook: CurtailmentEstimateFn) {
    let _ = CURTAILMENT_ESTIMATE.set(hook);
}

/// Node-Argumente von `createHistoryRuntime`.
#[derive(Clone)]
pub struct HistoryDeps {
    pub store: Arc<dyn HistoryStore>,
    pub tariff: Arc<dyn TariffModel>,
    pub pricing: Arc<dyn Fn() -> Value + Send + Sync>,
    pub optimizer: Arc<dyn Fn() -> Value + Send + Sync>,
    /// Eingestellte Zeitzone der Anlage; in ihr beginnt der „gilt ab“-Tag der festen Einspeisevergütung (Issue #49).
    pub time_zone: Arc<dyn Fn() -> String + Send + Sync>,
    /// `getSolarMarketValueSummary({year})` (Vorgabe: leer).
    pub solar_summary: Arc<dyn Fn(Option<i64>) -> Value + Send + Sync>,
    pub applicable: Arc<dyn ApplicableValues>,
    /// Asynchroner Lader je Anfrage (Port `MarketValues`, `dvhub-prices`): ersetzt `applicable`, wenn gesetzt.
    pub applicable_loader: Option<crate::tariff_model::ApplicableLoader>,
    /// `getStorageEfficiency({from, toExclusive, capacityKwhForDay})` (T12); `None` = nicht verdrahtet.
    pub storage_efficiency: Option<crate::tariff_model::StorageEfficiencyFn>,
    /// `getCurrentDate()`.
    pub current_date: Arc<dyn Fn() -> String + Send + Sync>,
    /// Wanduhr für `currentBerlinDate()`.
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub cap_kwp: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
    pub second_battery_capacity_kwh: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
    pub forecast_config: Arc<dyn Fn() -> Value + Send + Sync>,
    /// `readCachedPvgisMonthly()` (12 Monatswerte oder `None`).
    pub pvgis_monthly: Arc<dyn Fn() -> Option<Vec<f64>> + Send + Sync>,
    /// `getCurtailmentService()` (T-CURTAIL): kalibrierte Abregel-Schätzung über den `dvhub-actuators`-Dienst; `None` =
    /// Dienst nicht da, nur PVGIS-Rückfall (Node-Vorgabe `getCurtailmentService = () => null`).
    pub curtailment_estimate: Option<CurtailmentEstimateFn>,
}

impl HistoryDeps {
    /// Vorgaben wie Node (`createHistoryRuntime` ohne optionale Argumente).
    pub fn new(store: Arc<dyn HistoryStore>, tariff: Arc<dyn TariffModel>) -> Self {
        Self {
            store,
            tariff,
            pricing: Arc::new(|| json!({})),
            optimizer: Arc::new(|| json!({})),
            time_zone: Arc::new(|| dvhub_types::zones::BERLIN.to_string()),
            solar_summary: Arc::new(|_| json!({ "monthlyCtKwhByMonth": {}, "annualCtKwhByYear": {} })),
            applicable: Arc::new(crate::tariff_model::StaticApplicableValues(json!({ "applicableValueCtKwhByMonth": {} }))),
            applicable_loader: None,
            storage_efficiency: None,
            current_date: Arc::new(|| local_date(now_wall_ms())),
            now_ms: Arc::new(now_wall_ms),
            cap_kwp: Arc::new(|| None),
            second_battery_capacity_kwh: Arc::new(|| None),
            forecast_config: Arc::new(|| json!({})),
            pvgis_monthly: Arc::new(|| None),
            curtailment_estimate: CURTAILMENT_ESTIMATE.get().cloned(),
        }
    }
}

pub(super) fn now_wall_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Argumente von `getSummary`.
#[derive(Clone, Default)]
pub struct SummaryArgs {
    pub view: String,
    pub date: String,
    pub solar_market_values: Option<Value>,
    pub include_slots: bool,
    pub exclude_estimated: bool,
    pub include_tariff_scatter: bool,
    pub load_solar_market_values: Option<MarketValueLoader>,
}

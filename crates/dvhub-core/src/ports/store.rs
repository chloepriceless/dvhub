//! Ablage-Ports für Preise und Marktwerte (08.12.2026): `dvhub-prices` nutzt sie, `dvhub-store`
//! (`dvhub-store`) setzt sie um. Zeilen in Node-Form (`serde_json::Value`, Schlüssel wie `telemetryStore`), damit
//! die Abspiel-Vektoren unverändert passen.

use super::{PortError, PortResult};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;

/// Preisreihen in der Zeitreihen-Ablage (Node `ctx.telemetryStore`).
#[async_trait]
pub trait PriceStore: Send + Sync {
    /// `writeSamples(rows)`: Zeilen `{seriesKey, scope, source, quality, ts, resolutionSeconds, value, unit, meta}`,
    /// Upsert auf Reihe/Scope/Quelle/Zeit (`price_ct_kwh`, `price_eur_mwh`, `tariff_import_ct_kwh`, LUOX-Abgleich).
    async fn write_samples(&self, rows: Vec<Value>) -> PortResult<()>;
    /// `listSeriesSamples({seriesKey, scope, start, end})` → `{ts, source, resolutionSeconds, value}` aufsteigend.
    async fn list_series_samples(
        &self,
        series_key: &str,
        scope: Option<&str>,
        start: Option<&str>,
        end: Option<&str>,
    ) -> PortResult<Vec<Value>>;
    /// `listPriceSlots({start, end, bucketSeconds})` → `{ts, priceCtKwh, priceEurMwh}` (mit `expandHourlyPriceRows`).
    async fn list_price_slots(&self, start: &str, end: &str, bucket_seconds: i64) -> PortResult<Vec<Value>>;
    /// `listMaterializedEnergySlots({start, end})` → mindestens `{ts, exportKwh}` (LUOX-Abgleich).
    async fn list_materialized_energy_slots(&self, _start: &str, _end: &str) -> PortResult<Vec<Value>> {
        Ok(Vec::new())
    }
    /// Node `getTelemetryBounds()` → `{earliest, latest}` (ISO oder `null`), ohne `price_*`-Reihen; für den
    /// Marktwert-Nachholtakt.
    async fn telemetry_bounds(&self) -> PortResult<Value> {
        Err(PortError::NotYet("PriceStore::telemetry_bounds (P11)"))
    }
}

/// Leer: keine Datenbank (Node ohne `telemetry.enabled`). Schreiben/Lesen → `NotYet`.
pub struct NoPriceStore;

#[async_trait]
impl PriceStore for NoPriceStore {
    async fn write_samples(&self, _rows: Vec<Value>) -> PortResult<()> {
        Err(PortError::NotYet("PriceStore (P11)"))
    }
    async fn list_series_samples(&self, _k: &str, _s: Option<&str>, _a: Option<&str>, _b: Option<&str>) -> PortResult<Vec<Value>> {
        Err(PortError::NotYet("PriceStore (P11)"))
    }
    async fn list_price_slots(&self, _a: &str, _b: &str, _n: i64) -> PortResult<Vec<Value>> {
        Err(PortError::NotYet("PriceStore (P11)"))
    }
}

/// Solar-Marktwerte je Jahr (Node `telemetryStore` `listSolarMarketValuesForYear`, `upsertSolarMarketValue`,
/// `markSolarMarketValueAttempt`). Signaturen wie `dvhub_prices::market_values::MarketValueStore`.
#[async_trait]
pub trait MarketValueStore: Send + Sync {
    /// `{hasAny, hasComplete, summary, attempt: {status, lastAttemptAt}, cooldownUntil}` oder `None`.
    async fn list_solar_market_values_for_year(&self, year: i64) -> Option<Value>;
    /// `{scope: monthly|running|annual, key, ctKwh, source}`.
    async fn upsert_solar_market_value(&self, row: Value);
    /// `{year, attemptedAt, status, error, cooldownUntil}`.
    async fn mark_solar_market_value_attempt(&self, row: Value);
}

/// Leer: nichts gespeichert, Schreiben verworfen.
pub struct NoMarketValueStore;

#[async_trait]
impl MarketValueStore for NoMarketValueStore {
    async fn list_solar_market_values_for_year(&self, _year: i64) -> Option<Value> {
        None
    }
    async fn upsert_solar_market_value(&self, _row: Value) {}
    async fn mark_solar_market_value_attempt(&self, _row: Value) {}
}

/// Rückmeldungen der Historie an die Ablage (`dvhub-history` setzt ein; `dvhub-store` ruft).
pub trait HistoryHooks: Send + Sync {
    /// Node `rawConsumersReady` = `coverageBackfill.isDone() && pvAcBackfill.isDone() &&
    /// storageEfficiencyDaily.isBackfillDone()`: erst dann löscht die Aufbewahrung Rohwerte. Vorgabe ohne `dvhub-history`: `true`
    /// (keine Nachrechnung wartet).
    fn raw_consumers_ready(&self) -> bool {
        true
    }
    /// Node `noteHistoryWrite(rows)`: Historien-Zwischenspeicher für diese Zeilen ungültig machen.
    fn note_history_write(&self, _rows: &[Value]) {}
}

/// Leer: keine Historie, nichts wartet.
pub struct NoHistoryHooks;
impl HistoryHooks for NoHistoryHooks {}

/// Monatsablage der Historie (Node `store.getHistoryCacheEntries(prefix)` / `putHistoryCacheEntry(key, fingerprint,
/// payload)`, Tabelle `history_summary_cache`). `dvhub-history` setzt ein, `dvhub-actuators` (`curtailment`) legt abgeschlossene Monate der
/// Abregel-Schätzung darin ab (Node `computeForRange({sections, cache})`).
#[async_trait]
pub trait HistoryCache: Send + Sync {
    /// `false` ohne `dvhub-history`/Datenbank (Node: `cache = null`).
    fn available(&self) -> bool {
        false
    }
    /// Einträge `{Schlüssel → (Prüfwert, Inhalt)}` zum Schlüsselanfang.
    async fn get(&self, _prefix: &str) -> Result<HashMap<String, (String, Vec<u8>)>, String> {
        Err("history_cache_unavailable".into())
    }
    async fn put(&self, _key: &str, _fingerprint: &str, _payload: Vec<u8>) -> Result<(), String> {
        Err("history_cache_unavailable".into())
    }
}

/// Leer: keine Monatsablage.
pub struct NoHistoryCache;
impl HistoryCache for NoHistoryCache {}

/// Abfrage des Telemetrie-Speichers (`dvhub-store` setzt ein, `dvhub-read` nutzt für `GET /api/telemetry/series`).
/// Node `telemetryStore.querySeries({seriesKeys, start, end, maxResolution = 900, bucketSec = null})`: Zeilen
/// `{series_key, ts_utc, resolution_seconds, value_num, unit}` aufsteigend, je Reihe und Fenster die feinste
/// Auflösung.
#[async_trait]
pub trait TelemetryQuery: Send + Sync {
    /// `start`/`end` als ISO-Zeit; `max_resolution_s` Vorgabe 900; `bucket_s` = auf dieses Fenster zusammenfassen.
    async fn query_series(
        &self,
        series_keys: &[String],
        start: &str,
        end: &str,
        max_resolution_s: Option<i64>,
        bucket_s: Option<i64>,
    ) -> PortResult<Vec<Value>>;
    /// Ablage da (Node `!!ctx.telemetryStore?.querySeries`): sonst antwortet die Route 503, **vor** der
    /// Parameterprüfung. Vorgabe `true`; die Leer-Umsetzung sagt `false`.
    fn available(&self) -> bool {
        true
    }
    /// Gestreamter Zugang (Node `iterateSeriesBuckets({seriesKeys, start, end, bucketSec})`):
    /// je Zeitfenster (Node 6 h) ein Paket `{key, ts, value, unit, resolution[, tier]}`, aufsteigend; der Aufrufer
    /// schreibt jedes Paket sofort weg (Speicher!). `bucket_s` muss in [`STREAM_BUCKET_SECONDS`] liegen.
    /// `None` = kein gestreamter Weg (Node ohne `iterateSeriesBuckets` → `querySeries`, begrenzt).
    fn iterate_series_buckets(
        &self,
        _series_keys: &[String],
        _start: &str,
        _end: &str,
        _bucket_s: i64,
    ) -> Option<tokio::sync::mpsc::Receiver<PortResult<Vec<Value>>>> {
        None
    }
}

/// Fenster, die der gestreamte Zugang kann (Node `telemetry-store-pg.js` `STREAM_BUCKET_SECONDS`).
pub const STREAM_BUCKET_SECONDS: [i64; 6] = [5, 10, 15, 30, 60, 300];

/// Leer: keine Datenbank (Node ohne `telemetryStore.querySeries` → 503).
pub struct NoTelemetryQuery;

#[async_trait]
impl TelemetryQuery for NoTelemetryQuery {
    async fn query_series(&self, _k: &[String], _s: &str, _e: &str, _m: Option<i64>, _b: Option<i64>) -> PortResult<Vec<Value>> {
        Err(PortError::NotYet("TelemetryQuery (P11)"))
    }
    fn available(&self) -> bool {
        false
    }
}

/// Spitzenwerte für Peak Shaving (Node `ctx.telemetryStore.getGridImportPeak`/`getPeakBillingMonths`). `dvhub-store` setzt ein, `dvhub-grid` (`PsRuntime::set_store`) nutzt. Ein- und Ausgaben in Node-Form; `Err` mit
/// Node-Text.
#[async_trait]
pub trait PeakStore: Send + Sync {
    /// `getGridImportPeak({ start, end })` → `{ slotStart, powerW }` oder `null`.
    async fn grid_import_peak(&self, _period: Value) -> Result<Value, String> {
        Err("no_database".into())
    }
    /// `getPeakBillingMonths({ start, end, timeZone })` → Monatswerte.
    async fn peak_billing_months(&self, _q: Value) -> Result<Value, String> {
        Err("no_database".into())
    }
    /// Ablage da; ohne meldet Peak Shaving wie Node `peaks.error = 'no_database'`.
    fn available(&self) -> bool {
        true
    }
}

/// Leer: keine Datenbank.
pub struct NoPeakStore;

#[async_trait]
impl PeakStore for NoPeakStore {
    fn available(&self) -> bool {
        false
    }
}

/// Gemessene Viertelstunden und VRM-Prognose-Ablage (Node `ctx.telemetryStore.listPvActualSlots`,
/// `listLoadActualSlots`, `listBatteryActualSlots`, `writeForecastPoints`). `dvhub-store` setzt ein, `dvhub-forecast`
/// (Genauigkeit, Nowcast, Last-Inspektor, Nacht-Korrektur, VRM-Prognose) nutzt. Eigener Port statt Methoden an
/// [`TelemetryQuery`], damit ein `dvhub-store`-`TelemetryQuery` ohne diese Teile `dvhub-forecast` nicht auf „fehlt“ stellt.
#[async_trait]
pub trait SlotStore: Send + Sync {
    /// `list{Pv,Load,Battery}ActualSlots({ start, end })` mit `series` = `pv_total_w` | `load_power_w` |
    /// `battery_power_w`: `energy_slots_15m`, `local_live` vor `vrm_import`, je Slot einmal, Antwort in Node-Form
    /// `[{ start: ISO, powerW: kWh × 4000 }]`, aufsteigend. `start`/`end` wie Node `isoTimestamp(…)`.
    async fn list_actual_slots(&self, series: &str, start: &str, end: &str) -> PortResult<Vec<Value>>;
    /// `writeForecastPoints(points)`: Punkte `{forecastType, tsUtc, valueW, fetchedAt?, forecastForDate, source?,
    /// meta?}` in **einer** Transaktion nach `vrm_forecasts` (Upsert); Anzahl der Punkte, leer → 0. Fehler: alles
    /// zurückgerollt.
    async fn write_forecast_points(&self, points: &[Value]) -> PortResult<usize>;
    /// Ablage da (Leer: `false`, Nutzer bleiben dann bei ihrem Rückfall).
    fn available(&self) -> bool {
        true
    }
}

/// Leer: keine Datenbank.
pub struct NoSlotStore;

#[async_trait]
impl SlotStore for NoSlotStore {
    async fn list_actual_slots(&self, _series: &str, _start: &str, _end: &str) -> PortResult<Vec<Value>> {
        Err(PortError::NotYet("SlotStore (P11)"))
    }
    async fn write_forecast_points(&self, _points: &[Value]) -> PortResult<usize> {
        Err(PortError::NotYet("SlotStore (P11)"))
    }
    fn available(&self) -> bool {
        false
    }
}

/// Fehler beim Auflösen einer VRM-Anlage (Node `VrmSiteResolveError`): `code` = `missing | invalid | network | auth
/// | http | unexpected | not_in_account | ambiguous` (Leer-Umsetzung zusätzlich `unavailable`), `status` HTTP oder 0.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct VrmSiteError {
    pub message: String,
    pub code: String,
    pub status: u16,
}

/// VRM-Portal-ID oder Site-ID → numerische Site-ID (Node `resolveVrmSiteId({ ref, token })` aus `vrm-site.js`, mit
/// Zwischenspeicher). `dvhub_read::vrm_site` setzt ein, `dvhub-forecast` (VRM-Prognose), `dvhub-history`
/// (VRM-Import) und `dvhub-prices` (`epex-fetch`) nutzen.
#[async_trait]
pub trait VrmSiteResolver: Send + Sync {
    async fn resolve(&self, reference: &Value, token: &str) -> Result<String, VrmSiteError>;
}

/// Leer (bis `dvhub-read` einsetzt): eine Zahl (Text aus Ziffern) ist die Site-ID wie in Node; eine Portal-ID lässt sich ohne
/// `dvhub-read` nicht übersetzen (`unavailable`). Leer/`null` → `missing` wie Node.
pub struct NoVrmSiteResolver;

#[async_trait]
impl VrmSiteResolver for NoVrmSiteResolver {
    async fn resolve(&self, reference: &Value, _token: &str) -> Result<String, VrmSiteError> {
        let s = match reference {
            Value::String(s) => s.trim().to_string(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        if s.is_empty() {
            return Err(VrmSiteError {
                message: "VRM-Portal-ID oder Site-ID fehlt (Integrationen → VRM Cloud)".into(),
                code: "missing".into(),
                status: 0,
            });
        }
        if s.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(s);
        }
        Err(VrmSiteError {
            message: "VRM-Portal-ID kann noch nicht in die Site-ID übersetzt werden (P05-Port fehlt)".into(),
            code: "unavailable".into(),
            status: 0,
        })
    }
}

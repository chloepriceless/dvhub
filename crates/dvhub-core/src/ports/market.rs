//! Ports `PriceSource`, `MarketValues` (`dvhub-prices`) und `ForecastSource` (`dvhub-forecast`).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Technische Grenzen des Day-Ahead-Markts (SDAC) [EUR/MWh]: −600 seit dem Handelstag 28.05.2026 (NEMO Committee,
/// 07.05.2026), +4000 (ACER-Entscheidung 02/2026, Anhang I). Die Börse weitet sie nach festen Regeln, sobald Preise 70 % der
/// Grenze erreichen, mit mindestens 21 Tagen Ankündigung; dann hier nachziehen, sonst wird ein echter Preis zur Lücke.
pub const DAY_AHEAD_MIN_EUR_MWH: f64 = -600.0;
pub const DAY_AHEAD_MAX_EUR_MWH: f64 = 4000.0;

/// Kann das ein Day-Ahead-Preis sein? Alles andere ist ein Fehler der Quelle und bleibt eine Lücke.
pub fn is_day_ahead_price(eur_mwh: f64) -> bool {
    (DAY_AHEAD_MIN_EUR_MWH..=DAY_AHEAD_MAX_EUR_MWH).contains(&eur_mwh)
}

/// Aktuelle Zeile eines sortierten EPEX-Stands. Der letzte Wert überbrückt
/// kurze Lücken, gilt aber höchstens eine Stunde. Auch die Tageskosten
/// verwenden diese Regel mit dem Messzeitpunkt statt der aktuellen Systemzeit.
///
/// `ok` zählt hier bewusst nicht: Es sagt nur, ob der letzte Abruf gelang. Ein Day-Ahead-Preis ändert sich nicht, weil das
/// Internet ausfällt; ohne ihn endete der Negativpreis-Schutz mitten in der negativen Stunde.
pub fn market_row_at(state: &Value, at: i64) -> Option<&Value> {
    let rows = state.get("data")?.as_array()?;
    let end = rows.partition_point(|r| r.get("ts").and_then(Value::as_f64).is_some_and(|t| t <= at as f64));
    let row = rows.get(end.checked_sub(1)?)?;
    let start = row.get("ts")?.as_f64()?;
    ((at as f64) < start + 3_600_000.0).then_some(row)
}

/// Ein Preisabschnitt (Node `epex`-Slots `{ ts, end_ts?, ct_kwh, … }`; seit 22.10. nur Day-Ahead).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PriceSlot {
    pub ts_ms: i64,
    pub end_ts_ms: i64,
    /// Börsenpreis ct/kWh.
    pub ct_kwh: f64,
    /// Quelle (`dvhub_online`, `luox`, `epex_scraper`, `outlook` …).
    pub source: String,
    /// Prognose-Schwanz (kein bestätigter Preis).
    pub estimated: bool,
}

/// Nutzerpreis eines Abschnitts (Node `user-energy-pricing.js`): Bezug/Einspeisung inkl. Aufschläge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPrice {
    pub import_ct_kwh: Option<f64>,
    pub export_ct_kwh: Option<f64>,
    /// Zeitraum/Tarif, aus dem der Preis stammt.
    pub period_id: Option<String>,
}

pub trait PriceSource: Send + Sync {
    /// Abschnitte, die `[from_ms, to_ms)` berühren, aufsteigend.
    fn slots(&self, from_ms: i64, to_ms: i64) -> Vec<PriceSlot>;
    /// Nutzerpreis zum Zeitpunkt.
    fn slot_price(&self, ts_ms: i64) -> Option<UserPrice>;
    /// Aktueller Börsenpreis in ct/kWh für den Regeltakt (Node `epexNowNext().current.ct_kwh`): der letzte Wert mit
    /// Beginn vor `now_ms`, auch bei einer Lücke in der Reihe; `None` ohne gültige Daten (z. B. nach einem
    /// fehlgeschlagenen Abruf). Standard: der Abschnitt, der `now_ms` überdeckt.
    fn current_price(&self, now_ms: i64) -> Option<f64> {
        self.slots(now_ms, now_ms + 1)
            .into_iter()
            .find(|s| s.ts_ms <= now_ms && now_ms < s.end_ts_ms)
            .map(|s| s.ct_kwh)
            .filter(|x| x.is_finite())
    }
}

pub struct NoPrices;

impl PriceSource for NoPrices {
    fn slots(&self, _f: i64, _t: i64) -> Vec<PriceSlot> {
        Vec::new()
    }
    fn slot_price(&self, _ts: i64) -> Option<UserPrice> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForecastKind {
    Pv,
    Load,
}

/// Ein Prognoseabschnitt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForecastSlot {
    pub ts_ms: i64,
    pub end_ts_ms: i64,
    /// Mittlere Leistung im Abschnitt (W).
    pub w: f64,
    /// Quelle (`pvnode`, `solcast`, `forecast_solar`, `vrm`, `ensemble`, `sql_rollup` …).
    pub source: String,
    /// 0…1, falls die Quelle eine liefert.
    pub confidence: Option<f64>,
}

#[async_trait]
pub trait ForecastSource: Send + Sync {
    fn slots(&self, kind: ForecastKind, from_ms: i64, to_ms: i64) -> Vec<ForecastSlot>;
    /// Die ganze `GET /api/forecast`-Antwort (Node `await forecastService.buildForecastResponse()`; EOS-Eingang,
    /// Inspektor `optimizer-cold`); `None` = keine Prognose da (asynchron).
    async fn forecast_response(&self) -> Option<Value> {
        None
    }
    /// Änderungszähler (Node `state.forecast.version`) für Neuberechnungen; 0 = nie geladen.
    fn version(&self) -> u64 {
        0
    }
}

pub struct NoForecast;

#[async_trait]
impl ForecastSource for NoForecast {
    fn slots(&self, _k: ForecastKind, _f: i64, _t: i64) -> Vec<ForecastSlot> {
        Vec::new()
    }
}

/// Marktwerte und anzulegende Werte (08.12.2026): Node `ctx.getSolarMarketValueSummary`,
/// `ctx.getApplicableValueSummary`, `ctx.getApplicableValueStatus` für Historie, EOS (Marktprämie) und
/// `GET /api/config` (`referenceData.applicableValues`). `dvhub-prices` setzt ein. Antworten in Node-Form.
#[async_trait]
pub trait MarketValues: Send + Sync {
    /// `getSolarMarketValueSummary({year})` → `{year, monthlyCtKwhByMonth, annualCtKwh, …}`; `Null` = nichts da.
    async fn solar_market_values(&self, _year: i32) -> Value {
        Value::Null
    }
    /// `backfillMissingSolarMarketValues({years})` (Nachholtakt; ohne Ablage nichts).
    async fn backfill_solar_market_values(&self, _years: &[i32]) {}
    /// Node `summarizeWeightedApplicableValue({pvPlants, applicableValueSummary, applicableValueOverrideCtKwh})` →
    /// `weightedApplicableValueCtKwh` (history-runtime.js Z. 998). `None` = ohne anzulegenden Wert.
    async fn weighted_applicable_value_ct(&self, _year: i32, _user_energy_pricing: &Value) -> Option<f64> {
        None
    }
    /// `getApplicableValueSummary({year, pvPlants})` → Monatswerte je Anlage (Node-Form); `Null` = nichts da.
    async fn applicable_values_by_month(&self, _year: i32, _pv_plants: &Value) -> Value {
        Value::Null
    }
    /// `summary.getApplicableValueCtKwh(commissionedAt, kwp, feedType)` für das Jahr `year`.
    async fn applicable_value_ct_kwh(&self, _year: i32, _commissioned_at: &str, _kwp: f64, _feed_type: &str) -> Option<f64> {
        None
    }
    /// `getApplicableValueStatus()` (Einstellungen → Marktprämie); `Null` = Dienst nicht da.
    fn applicable_value_status(&self) -> Value {
        Value::Null
    }
}

/// Leer: keine Marktwerte.
pub struct NoMarketValues;
#[async_trait]
impl MarketValues for NoMarketValues {}

/// Tarif-Modell für die Historie: Funktionen aus `config-model.js` und
/// `services/tariff-provider/*`, die `history-runtime.js` braucht. Anbieter `dvhub-prices` (mit dem Anbieterpreis-Speicher und den
/// reinen Funktionen aus `dvhub-prices::user_energy_pricing`), Nutzer `dvhub-history`.
///
/// Zonen-Vertrag (Q6/P09b-5): Node reicht die Zeitzone als `options.timeZone` an die Tarif-Funktionen weiter
/// (z. B. `cost-model.js:122` `const timeZone = cfg?.optimizer?.timezone || 'Europe/Berlin'` →
/// `resolveUserImportPriceCtKwhForSlot(…, { timeZone })`, Node `:132`). Der Port spiegelt das mit den
/// `…_with_tz`-Methoden: sie tragen die Zone als expliziten Parameter `tz: &str` und werden von der `dvhub-prices`-
/// Implementierung (`dvhub-prices::runtime::RuntimeTariffModel`) zonnbewusst gerechnet. Umgekehrte
/// Default-Richtung (Q6, Befund Prüfer 1): die alten Signaturen ohne Zone sind die Default-Methoden
/// (`None`/`Null`/leer) und bleiben der Übersteuerungspunkt; die `…_with_tz`-Defaults delegieren ohne Zone auf
/// die alte Signatur — so verlieren Implementierungen, die nur die alte Signatur übersteuern, den Aufruf nicht
/// still. `RuntimeTariffModel` übersteuert die alten Signaturen mit dem Node-Fallback Berlin
/// (`config-model.js:7557`: `const timeZone = options.timeZone || BERLIN_TIME_ZONE`) auf die respective
/// `…_with_tz`-Methode (Pfade ohne Zone wie die Historie bleiben damit Berlin wie Node —
/// `history-runtime.js:2130–2136` ruft die Funktionen ohne `options` auf).
///
/// Vorgabe [`NoTariffModel`]: keine Anbieterpreise, und für die Tarif-Fragen `null`/`None`/leerer Text – solange `dvhub-prices`
/// nichts einsetzt, rechnet die Historie ohne Tarif (`dvhub-history` meldet das selbst).
#[async_trait]
pub trait TariffModel: Send + Sync {
    /// `providerModeInUse(pricing)`.
    fn provider_mode_in_use(&self, _pricing: &Value) -> bool {
        false
    }
    /// `await whenProviderPricesLoaded()` (Node wartet höchstens 15 s).
    async fn when_provider_prices_loaded(&self) {}
    /// Liegen die gespeicherten Anbieterpreise im Speicher? Vorher gerechnete Beträge gelten nur für diese Antwort und
    /// dürfen nicht abgelegt werden.
    fn provider_prices_loaded(&self) -> bool {
        true
    }
    /// `firstProviderSlotMs()`.
    fn first_provider_slot_ms(&self) -> Option<i64> {
        None
    }
    /// `providerSlotAt(ts) != null`.
    fn provider_slot_at(&self, _ts_ms: i64) -> bool {
        false
    }
    /// `getProviderEstimate() != null`.
    fn has_provider_estimate(&self) -> bool {
        false
    }
    /// `resolveBaseTariffValidFrom(pricing, {today, firstProviderPriceDate})` → `{date, source}`.
    fn resolve_base_tariff_valid_from(&self, _pricing: &Value, _today: &str, _first_provider_price_date: Option<&str>) -> Value {
        Value::Null
    }
    /// `resolveUserImportPriceCtKwhForSlot({ts, ct_kwh}, pricing)` ohne Zone – Default (`None`) und
    /// Übersteuerungspunkt für Implementierungen ohne Zonenwissen (s. o. Zonen-Vertrag).
    fn resolve_user_import_price_ct_kwh_for_slot(&self, _ts: &str, _market_ct_kwh: Option<f64>, _pricing: &Value) -> Option<f64> {
        None
    }
    /// Wie `resolve_user_import_price_ct_kwh_for_slot`, mit Zone `tz` wie Node `options.timeZone` (Zonen-
    /// bewusste Fassung Q6/P09b-5; Fallback Berlin in `config-model.js`:
    /// `const timeZone = options.timeZone || BERLIN_TIME_ZONE`). Default delegiert ohne Zone auf die alte
    /// Signatur — so bleibt eine Implementierung, die nur die alte Signatur übersteuert, wirksam.
    fn resolve_user_import_price_ct_kwh_for_slot_with_tz(
        &self,
        ts: &str,
        market_ct_kwh: Option<f64>,
        _tz: &str,
        pricing: &Value,
    ) -> Option<f64> {
        self.resolve_user_import_price_ct_kwh_for_slot(ts, market_ct_kwh, pricing)
    }
    /// `describeUserImportTariffForSlot(ts, pricing)` ohne Zone – Default (`Null`) und Übersteuerungspunkt; s. o.
    fn describe_user_import_tariff_for_slot(&self, _ts: &str, _pricing: &Value) -> Value {
        Value::Null
    }
    /// Wie `describe_user_import_tariff_for_slot`, mit Zone `tz` wie Node `options.timeZone`; Default delegiert
    /// ohne Zone auf die alte Signatur.
    fn describe_user_import_tariff_for_slot_with_tz(&self, ts: &str, _tz: &str, pricing: &Value) -> Value {
        self.describe_user_import_tariff_for_slot(ts, pricing)
    }
    /// `resolveUserImportTariffModeForTimestamp(ts, pricing)` ohne Zone – Default (leer) und
    /// Übersteuerungspunkt; s. o.
    fn resolve_user_import_tariff_mode_for_timestamp(&self, _ts: &str, _pricing: &Value) -> String {
        String::new()
    }
    /// Wie `resolve_user_import_tariff_mode_for_timestamp`, mit Zone `tz` wie Node `options.timeZone`; Default
    /// delegiert ohne Zone auf die alte Signatur.
    fn resolve_user_import_tariff_mode_for_timestamp_with_tz(&self, ts: &str, _tz: &str, pricing: &Value) -> String {
        self.resolve_user_import_tariff_mode_for_timestamp(ts, pricing)
    }
    /// `resolveComparisonFixedPriceForDate(localDate, pricing)` ohne Zone – Default (`Null`) und
    /// Übersteuerungspunkt; s. o. (Node rechnet über das lokale Datum, der Fallback ist Berlin).
    fn resolve_comparison_fixed_price_for_date(&self, _local_date: &str, _pricing: &Value) -> Value {
        Value::Null
    }
    /// Wie `resolve_comparison_fixed_price_for_date`, mit Zone `tz` wie Node `options.timeZone`; Default
    /// delegiert ohne Zone auf die alte Signatur.
    fn resolve_comparison_fixed_price_for_date_with_tz(&self, local_date: &str, _tz: &str, pricing: &Value) -> Value {
        self.resolve_comparison_fixed_price_for_date(local_date, pricing)
    }
    /// `resolveComparisonBaseFeeForDate(localDate, pricing)` ohne Zone – Default (`Null`) und
    /// Übersteuerungspunkt; s. o.
    fn resolve_comparison_base_fee_for_date(&self, _local_date: &str, _pricing: &Value) -> Value {
        Value::Null
    }
    /// Wie `resolve_comparison_base_fee_for_date`, mit Zone `tz` wie Node `options.timeZone`; Default
    /// delegiert ohne Zone auf die alte Signatur.
    fn resolve_comparison_base_fee_for_date_with_tz(&self, local_date: &str, _tz: &str, pricing: &Value) -> Value {
        self.resolve_comparison_base_fee_for_date(local_date, pricing)
    }
}

/// Leer: ohne Anbieterpreise und ohne Tarif-Funktionen (bis `dvhub-prices` einsetzt).
pub struct NoTariffModel;
#[async_trait]
impl TariffModel for NoTariffModel {}

/// PV-Prognose-Nachimport (Node `ctx.pvnodeBackfill`, `services/forecast/pvnode-backfill.js`). Routen
/// `POST /api/admin/backfill` und `GET /api/admin/backfill/status` bei `dvhub-history`, Umsetzung `dvhub_forecast::pvnode_backfill`
/// (in serve verdrahtet).
#[async_trait]
pub trait PvnodeBackfillPort: Send + Sync {
    /// Gibt es den Dienst? Nein → Route 503 `{ error: 'pvnode_backfill_service_unavailable' }` wie Node ohne Dienst.
    fn available(&self) -> bool {
        false
    }
    /// Node `run({from, to})`: Ergebnis wie Node (`{ok, …}`).
    async fn run(&self, _from: &Value, _to: &Value) -> Value {
        Value::Null
    }
    /// Node `getStatus()`.
    fn get_status(&self) -> Value {
        Value::Null
    }
}

/// Leer: kein Nachimport-Dienst.
pub struct NoPvnodeBackfill;
impl PvnodeBackfillPort for NoPvnodeBackfill {}

/// Kalibrierte Wechselrichter-Kurve (Node `ctx.inverterCurve.get()`). `dvhub-history` setzt den Slot, `dvhub-optimizer`
/// (EOS-Abstimmung) und `dvhub-iface` (Börsenautomatik) lesen und wenden `effectiveInverterCurve` selbst an.
pub trait InverterCurveView: Send + Sync {
    fn get(&self) -> Option<Value> {
        None
    }
    /// Gemessene Ladekurve (AC → Akku-DC, `charger-curve.json`), roh wie [`Self::get`]; `None` = keine. Die Abstimmung
    /// entscheidet selbst, ob sie gilt oder die gespiegelte Entladekurve einspringt.
    fn charge_curve(&self) -> Option<Value> {
        None
    }
}

/// Leer: keine Kurve.
pub struct NoInverterCurve;
impl InverterCurveView for NoInverterCurve {}

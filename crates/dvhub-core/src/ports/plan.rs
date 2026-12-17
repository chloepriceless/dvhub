//! Ports `EosEngine` (`eos-ohmrakel`, `eos-genetic` → `dvhub-optimizer`) und `EvPlanInput` (`dvhub-ev` → `dvhub-optimizer`).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{PortError, PortResult};

/// Welcher Optimierer (F1: im 1.1-Binary nur OHMRAKEL; GENETIC bleibt für 1.0.x).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EosFlavor {
    Ohmrakel,
    Genetic,
}

/// Kennung eines Optimierer-Laufs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunId(pub String);

/// Lauf anstoßen (Node `eos-run-trigger.js`: `POST /v1/optimize`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptimizeRequest {
    /// Planbeginn (Wanduhr, ms).
    pub start_ms: i64,
    /// Horizont in Stunden (A: Steuerhorizont = Preishorizont, nie kürzen).
    pub hours: u32,
    /// Zusätzliche Lauf-Parameter wortgleich wie Node (z. B. SoC zum Laufbeginn).
    pub extra: Value,
}

/// Optimierer im Prozess, **gleiche JSON-Grenze wie OHMRAKEL-REST** (A5): jedes Dokument ist das, was Node per HTTP
/// an EOS schickt bzw. von dort liest.
#[async_trait]
pub trait EosEngine: Send + Sync {
    fn flavor(&self) -> EosFlavor;
    async fn version(&self) -> PortResult<Value>;
    async fn put_config(&self, config: Value) -> PortResult<Value>;
    async fn get_config(&self) -> PortResult<Value>;
    async fn put_profile(&self, id: &str, profile: Value) -> PortResult<Value>;
    async fn put_measurement(&self, measurement: Value) -> PortResult<Value>;
    async fn import_prediction(&self, key: &str, data: Value) -> PortResult<Value>;
    async fn optimize(&self, req: OptimizeRequest) -> PortResult<RunId>;
    async fn solution(&self, run: &RunId) -> PortResult<Value>;
    async fn plan(&self, run: &RunId) -> PortResult<Value>;
}

pub struct NoEosEngine;

const NO_EOS: PortError = PortError::NotYet("EosEngine (P01)");

#[async_trait]
impl EosEngine for NoEosEngine {
    fn flavor(&self) -> EosFlavor {
        EosFlavor::Ohmrakel
    }
    async fn version(&self) -> PortResult<Value> {
        Err(NO_EOS)
    }
    async fn put_config(&self, _c: Value) -> PortResult<Value> {
        Err(NO_EOS)
    }
    async fn get_config(&self) -> PortResult<Value> {
        Err(NO_EOS)
    }
    async fn put_profile(&self, _id: &str, _p: Value) -> PortResult<Value> {
        Err(NO_EOS)
    }
    async fn put_measurement(&self, _m: Value) -> PortResult<Value> {
        Err(NO_EOS)
    }
    async fn import_prediction(&self, _k: &str, _d: Value) -> PortResult<Value> {
        Err(NO_EOS)
    }
    async fn optimize(&self, _r: OptimizeRequest) -> PortResult<RunId> {
        Err(NO_EOS)
    }
    async fn solution(&self, _r: &RunId) -> PortResult<Value> {
        Err(NO_EOS)
    }
    async fn plan(&self, _r: &RunId) -> PortResult<Value> {
        Err(NO_EOS)
    }
}

/// E-Auto-Vorgabe für den Planer (Gedächtnis „E-Auto-Planung in SoC“: Min-SoC bis Abfahrt, Max-SoC wenn günstig,
/// Einmal-Ziel).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvPlanItem {
    pub vehicle: String,
    pub soc_pct: Option<f64>,
    pub capacity_kwh: Option<f64>,
    pub min_soc_pct: Option<f64>,
    pub departure_ms: Option<i64>,
    pub max_soc_pct: Option<f64>,
    pub once_target_soc_pct: Option<f64>,
    pub once_target_ms: Option<i64>,
    pub max_charge_w: Option<f64>,
    pub phases: Option<u8>,
    pub connected: bool,
}

/// E-Auto-Eingänge der EOS-Anbindung (`dvhub-ev` → `dvhub-optimizer`). Koordinator 09.12.: **keine** Kante `dvhub-optimizer → dvhub-ev`
/// (CI-Regel Fach-an-Fach) – `dvhub-optimizer` bekommt die Node-Funktionen aus `ev-registration.js`, `ev-targets.js`,
/// `ev-departure.js` und `eos-evcc-bridge.js` über diesen Port; `dvhub-ev` setzt ihn mit seinen Funktionen ein. Werte in
/// Node-Form. Vorgaben = „Auto bleibt abgemeldet“ (`Null`/`None`/leer), so wie `dvhub-optimizer` heute ohne `dvhub-ev` rechnet.
pub trait EvPlanInput: Send + Sync {
    /// Kurzform je Auto (bisher).
    fn items(&self) -> Vec<EvPlanItem>;
    /// Ist `dvhub-ev` eingesetzt? Leer: `false`.
    fn available(&self) -> bool {
        true
    }
    /// `computeEvRegistration(ctx, cfg, {chargeStartSupported, plugged, nowMs})`; `plugged: None` = `undefined`.
    fn registration(&self, _cfg: &Value, _charge_start_supported: bool, _plugged: Option<Value>, _now_ms: f64) -> Value {
        Value::Null
    }
    /// `resolveEvTargets(ctx, cfg, {decision, valueSupported, nowMs})`.
    fn targets(&self, _cfg: &Value, _decision: Option<&Value>, _value_supported: bool, _now_ms: f64) -> Value {
        Value::Null
    }
    /// `evSocForEos(ctx)` (erwarteter Ladestand bei Ankunft in der Vorplanung, sonst der echte).
    fn soc_for_eos(&self, _now_ms: f64) -> Option<Value> {
        None
    }
    /// `resolveEvDeparture(cfg, nowMs)`.
    fn departure(&self, _cfg: &Value, _now_ms: f64) -> Value {
        Value::Null
    }
    /// `configuredMaxSocPct(cfg.optimizer)`.
    fn configured_max_soc_pct(&self, _optimizer: &Value) -> Option<f64> {
        None
    }
    /// `buildEvValueInputs({priceSlots, importCtOf, feedInCtOf, pvSlots, loadSlots, nowMs})`.
    fn value_inputs(
        &self,
        _price_slots: &Value,
        _import_ct_of: &dyn Fn(&Value) -> f64,
        _feed_in_ct_of: &dyn Fn(&Value) -> f64,
        _pv_slots: &Value,
        _load_slots: &Value,
        _now_ms: f64,
    ) -> Value {
        Value::Null
    }
    /// `effectiveEvMaxChargeW(cfg)`.
    fn effective_max_charge_w(&self, _cfg: &Value) -> Option<f64> {
        None
    }
    /// `evChargeRates({maxChargeW, minCurrentA, maxCurrentA, phases, onePhase, onePhaseMaxA})`.
    fn charge_rates(&self, _args: &Value) -> Vec<f64> {
        Vec::new()
    }
    /// `onePhaseChargingAvailable(cfg, loadpoints)`.
    fn one_phase_charging_available(&self, _cfg: &Value, _loadpoints: &[Value]) -> bool {
        false
    }
    /// `resolveEvccBridgeConfig(cfg)` → `bc` in Node-Form.
    fn bridge_config(&self, _cfg: &Value) -> Value {
        Value::Null
    }
    /// `powerToCurrentA(powerW, bc)` (`bc` in Node-Form).
    fn power_to_current_a(&self, _power_w: f64, _bridge_config: &Value) -> Option<f64> {
        None
    }
    /// Fahrten des Autos als (Abfahrt, Rückkehr) in ms, nur echte Abwesenheit (`buildEvTrips`); leer = unbekannt.
    fn trips(&self, _cfg: &Value, _now_ms: f64) -> Vec<(f64, f64)> {
        Vec::new()
    }
    /// Kennungen der weiteren Autos neben dem ersten (`optimizer.evCars`, Plan MEHRERE-AUTOS.md); leer = ein Auto.
    fn extra_car_ids(&self, _cfg: &Value) -> Vec<String> {
        Vec::new()
    }
    /// Config-Sicht eines weiteren Autos (Ladepunkt, evcc-Werte, eigene Felder); damit rufen Planer und Abgleich die
    /// Methoden dieses Ports für das Auto auf.
    fn car_cfg(&self, _car: &str, _cfg: &Value) -> Option<Value> {
        None
    }
    /// Sicht auf ein weiteres Auto: dieselben Fragen wie oben, beantwortet für dessen Ladepunkt und Quellen. Die
    /// übergebene Config ist die Sicht aus [`Self::car_cfg`].
    fn car_view(&self, _car: &str, _cfg: &Value) -> Option<std::sync::Arc<dyn EvPlanInput>> {
        None
    }
}

pub struct NoEvPlan;

impl EvPlanInput for NoEvPlan {
    fn items(&self) -> Vec<EvPlanItem> {
        Vec::new()
    }
    fn available(&self) -> bool {
        false
    }
}

/// Letzte EOS-Lösung für die E-Auto-Planung (Node `ctx.eosMonitor`): `dvhub-optimizer` setzt ein, `dvhub-ev` liest
/// (`GET /api/ev` → `plan`). Ohne: `plan: null, planError: null` wie Node ohne Inspektor.
#[async_trait]
pub trait EosSolutionView: Send + Sync {
    /// `latestSolution()` in Inspektor-Form `{rows, generatedAt, slotMinutes}`.
    async fn latest_solution(&self) -> Option<Value> {
        None
    }
    /// `isUp()`.
    fn is_up(&self) -> bool {
        false
    }
}

/// Leer: kein Inspektor.
pub struct NoEosSolutionView;
impl EosSolutionView for NoEosSolutionView {}

/// Hinweis „mit der Preisprognose bis zu ~5 Tage vorausplanen“ für `GET /api/price/outlook` (Node `horizonHintFor`). `dvhub-optimizer` setzt ein, `dvhub-prices` liest. `outlook_end_ms`: Ende der lückenlosen Preisprognose
/// hinter den festen Preisen, nur wenn die festen Preise mindestens jetzt + 1 h 15 min decken (`dvhub-prices` rechnet es mit
/// `real_price_coverage` + `outlook_contiguous_end_ms`). Rückgabe `null` = kein Hinweis (Node: Feld immer da).
///
/// `eosPriceTail` läuft nicht über einen Port: `dvhub-optimizer` schreibt ihn in die eigene Scheibe
/// `optimizer` (Node `state.optimizer.eosPriceTail`), `dvhub-prices` liest ihn dort (Scheibe `prices` bleibt allein bei `dvhub-prices`).
pub trait EosHorizonHint: Send + Sync {
    fn horizon_hint(&self, _outlook_end_ms: Option<f64>, _now_ms: f64) -> Value {
        Value::Null
    }
}

/// Leer: kein Hinweis (`null`).
pub struct NoEosHorizonHint;
impl EosHorizonHint for NoEosHorizonHint {}

/// EOS-Einstellungen neu abgleichen (Node `ctx.eosConfigSync.sync()`): Peak Shaving ruft es, wenn sich
/// das wirksame Ziel ändert (höchstens 1/min). `dvhub-optimizer`/`dvhub-ev` setzt ein; Antwort in Node-Form.
#[async_trait]
pub trait EosConfigSync: Send + Sync {
    async fn sync(&self) -> Value {
        Value::Null
    }
    /// Node `eosConfigSync.syncEv()`: nur die E-Auto-Felder (Abfahrt, Ziel, Ladestart, Wertstufen) an EOS
    /// (Aufrufer `ev-watch`). `Null` = nicht vorhanden – `dvhub-ev` ruft dann `sync()`.
    async fn sync_ev(&self) -> Value {
        Value::Null
    }
    /// Abgleich vorhanden (Node `ctx.eosConfigSync?.sync`); ohne bleibt der Neuabgleich aus.
    fn available(&self) -> bool {
        true
    }
}

/// Leer: kein EOS-Abgleich.
pub struct NoEosConfigSync;

#[async_trait]
impl EosConfigSync for NoEosConfigSync {
    fn available(&self) -> bool {
        false
    }
}

/// Preisausblick für die Prognose-Brücke: `dvhub-prices` setzt ein, `dvhub-optimizer` liest. Vorgaben = Node ohne Ausblick.
#[async_trait]
pub trait PriceOutlookPort: Send + Sync {
    /// Node `priceOutlook.ensureFresh()` + `current(Date.now())`: `{status, reason, issuedAt, fetchedAt,
    /// unavailableSince, outlook}`; `None` = kein Dienst.
    async fn current(&self, _now_ms: f64) -> Option<Value> {
        None
    }
    /// Node `fillPriceSlotsFromOutlook(slots, {outlook, untilMs, nowMs})` → `{slots, estimate, reason}`.
    fn fill_price_slots(&self, real: &[Value], _outlook: &Value, _until_ms: f64, _now_ms: f64) -> Value {
        serde_json::json!({ "slots": real, "estimate": null, "reason": "no_outlook" })
    }
    /// Ende der Preisprognose (ms) für `/api/eos/plan` `horizonHint` (Node `horizonHintFor({state, cfg,
    /// priceOutlook})`): `dvhub_prices::runtime::horizon_outlook_end_ms` mit dem eigenen
    /// Ausblick. `None` = kein Dienst bzw. kein Ende.
    fn horizon_outlook_end_ms(&self, _epex_data: Option<&Value>, _now_ms: f64) -> Option<f64> {
        None
    }
}

/// Leer: kein Preisausblick.
pub struct NoPriceOutlook;
impl PriceOutlookPort for NoPriceOutlook {}

/// Planbare Geräte und Heizstab-Reservierung für die Prognose-Brücke: `dvhub-devices`/`dvhub-sungrow` setzt ein, `dvhub-optimizer` liest.
pub trait ApplianceInput: Send + Sync {
    /// Geräte-Teil von Node `collectPlanningDeadlines`: je planbarem Gerät (`deferrable`, heute nicht gelaufen laut
    /// `cycles_today`) `(device_id, atMs)` aus `buildEosHomeAppliances`.
    fn appliance_deadlines(&self, _cfg: &Value, _cycles_today: &Value, _now_ms: f64) -> Vec<(String, f64)> {
        Vec::new()
    }
    /// Node `reserveHeaterLoad({...})` samt Geräteauswahl: `{slots, reservedWh, byDay}`; `None` = keine Reservierung.
    fn reserve_heater_load(&self, _cfg: &Value, _input: &Value) -> Option<Value> {
        None
    }
}

/// Leer: keine planbaren Geräte.
pub struct NoApplianceInput;
impl ApplianceInput for NoApplianceInput {}

/// Netzspeicher-Reihen (`gridStorageOnly`): `dvhub-grid` setzt ein, `dvhub-optimizer` liest.
pub trait GridStorageSeries: Send + Sync {
    /// Node `resolveStandbyW(cfg, estimator)` + `buildGridStorageSeries(priceSlots, standby.watts, nowMs)`:
    /// `{pvSlots, loadSlots, gridStorage: {standbyW, standbySource, samples}}`; `None` = kein Dienst.
    fn grid_storage_series(&self, _cfg: &Value, _price_slots: &[Value], _now_ms: f64) -> Option<Value> {
        None
    }
}

/// Leer: keine Netzspeicher-Reihen.
pub struct NoGridStorageSeries;
impl GridStorageSeries for NoGridStorageSeries {}

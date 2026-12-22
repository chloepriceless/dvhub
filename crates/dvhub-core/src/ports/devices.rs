//! Ports `WallboxPort` (`dvhub-devices`), `EebusPort` (`dvhub-iface`) und `GridConstraints` (`dvhub-grid`).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{PortError, PortResult};

/// Die am Gerät **angekommene** Grenze (§14a-Kette 07.12.: Nachweis, nicht nur Anfrage – „angefragt ≠ geliefert“).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedLimit {
    pub wallbox: String,
    /// Angefragt (W); `None` = Grenze aufgehoben.
    pub requested_w: Option<f64>,
    /// Laut Rücklesung wirksam (W); `None` = unbekannt.
    pub applied_w: Option<f64>,
    /// Rücklesung bestätigt.
    pub confirmed: bool,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WallboxStatus {
    pub id: String,
    pub adapter: String,
    pub connected: Option<bool>,
    pub charging: Option<bool>,
    pub power_w: Option<f64>,
    pub limit_w: Option<f64>,
    pub phases: Option<u8>,
    /// Übrige Adapter-Felder wortgleich wie Node.
    pub extra: Value,
}

/// Leistungsbereich eines weiteren Autos an seinem evcc-Ladepunkt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExtraCarRange {
    /// evcc-Ladepunkt (ab 1).
    pub loadpoint: f64,
    /// Höchste Ladeleistung, die der Ladepunkt ziehen kann.
    pub max_w: f64,
    /// Kleinste Ladeleistung (Mindeststrom).
    pub start_w: f64,
}

/// Wallboxen (`dvhub-devices`). Die Methoden ab [`WallboxPort::has_evcc_bridge`] bilden Node `ctx.eosEvccBridge` und
/// `ctx.evccIntegration`/`ctx.chargerStatus` für den §14a-Dienst ab; Vorgaben = Node ohne Brücke.
#[async_trait]
pub trait WallboxPort: Send + Sync {
    fn list(&self) -> Vec<WallboxStatus>;
    /// Grenze setzen (durchs Tor) und die angekommene Grenze melden.
    async fn set_limit(&self, id: &str, w: Option<f64>, reason: &str) -> PortResult<AppliedLimit>;
    /// Wallbox-Steuerung vorhanden (Node `typeof ctx.eosEvccBridge?.gridCapBoundW === 'function'`). Ohne Brücke hält
    /// §14a nichts für die Wallbox zurück (`wallboxHoldW` → 0).
    fn has_evcc_bridge(&self) -> bool {
        false
    }
    /// An der Wallbox **quittierte** Netzgrenze in W (Node `bridge.gridCapBoundW()`); `None` = unbekannt/unterwegs.
    fn grid_cap_bound_w(&self) -> Option<f64> {
        None
    }
    /// Weitere Autos neben dem ersten (1.1, `optimizer.evCars`); leer = wie Node genau eins. §14a rechnet die Wallbox als
    /// Summe aller Autos.
    fn extra_cars(&self) -> Vec<ExtraCarRange> {
        Vec::new()
    }
    /// Höchststrom eines evcc-Ladepunkts, bevor DVhub ihn gesenkt hat (1.1.1). `None` = DVhub hat dort nichts verstellt,
    /// `Some(None)` = verstellt, Wert davor unbekannt.
    fn evcc_max_before(&self, _loadpoint: i64) -> Option<Option<f64>> {
        None
    }
    /// Kann DVhub die Box gerade steuern (Node `bridge.chargerSteerable()`); `None` = unbekannt bzw. Methode fehlt.
    fn charger_steerable(&self) -> Option<bool> {
        None
    }
    /// Sofortiger Brücken-Takt (Node `bridge.tick()`).
    async fn tick(&self) {}
    /// Grenzen haben sich geändert – „erst senken, dann anheben“ sofort an der Box (Node `bridge.limitsChanged()`).
    /// `Err` mit Node-Text (§14a protokolliert `paragraph14a_wallbox_error`).
    async fn limits_changed(&self) -> PortResult<()> {
        Ok(())
    }
    /// Wallbox-Messwert in Node-Form (`ctx.evccIntegration.getStatus()`, frisch laut `ctx.chargerStatus.fresh()`);
    /// `Value::Null` = keine Wallbox-Integration.
    fn status_json(&self) -> Value {
        Value::Null
    }
    /// Node `victronWallboxBlocked(cfg)` (`services/wallbox/victron-host.js`) mit der Liste der mitgelieferten
    /// Profile (`hersteller/.shipped-hashes.json`); `None` = dieser Port kennt die Liste nicht (Aufrufer rechnet dann
    /// wie Node ohne Liste).
    fn victron_wallbox_blocked(&self, _cfg: &Value) -> Option<bool> {
        None
    }
}

pub struct NoWallboxes;

#[async_trait]
impl WallboxPort for NoWallboxes {
    fn list(&self) -> Vec<WallboxStatus> {
        Vec::new()
    }
    async fn set_limit(&self, _id: &str, _w: Option<f64>, _r: &str) -> PortResult<AppliedLimit> {
        Err(PortError::NotYet("WallboxPort (P08)"))
    }
}

/// Eine EEBUS-Grenze (LPC = Bezug, LPP = Einspeisung).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EebusLimit {
    pub active: bool,
    pub limit_w: Option<f64>,
    pub duration_s: Option<u64>,
    /// Fail-Safe-Wert bei Verbindungsverlust.
    pub failsafe_w: Option<f64>,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EebusLimits {
    pub lpc: Option<EebusLimit>,
    pub lpp: Option<EebusLimit>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EebusDevice {
    pub ski: String,
    pub name: Option<String>,
    pub trusted: bool,
    pub connected: bool,
}

/// EEBUS (`dvhub-iface`). Die Verbrauchsgeräte-Methoden bilden Node `ctx.eebus.*` für den §14a-Dienst ab;
/// Werte in Node-Form, Vorgaben = Node ohne EEBUS (`?.() || []`).
#[async_trait]
pub trait EebusPort: Send + Sync {
    fn limits(&self) -> EebusLimits;
    fn devices(&self) -> Vec<EebusDevice>;
    async fn set_device_limit(&self, ski: &str, w: Option<f64>) -> PortResult<()>;
    /// Steuerbare Verbraucher (Node `consumptionDevices()`): je Gerät `{id, ski, name, kind, maxW, powerW, startW,
    /// available, failsafeW}`.
    fn consumption_devices(&self) -> Vec<Value> {
        Vec::new()
    }
    /// Verlorene Verbraucher (Node `lostConsumptionDevices()`), gleiche Form.
    fn lost_consumption_devices(&self) -> Vec<Value> {
        Vec::new()
    }
    /// Anteile setzen (Node `applyConsumptionShares(shares, untilMs, untilById)`): `shares` = `{id: W}`,
    /// `until_by_id` = `{id: null|ms}` oder `null`.
    fn apply_consumption_shares(&self, _shares: &Value, _until_ms: Option<i64>, _until_by_id: &Value) {}
    /// Steuer-Probleme für die Anzeige (Node `controlIssues()`).
    fn control_issues(&self) -> Vec<Value> {
        Vec::new()
    }
    /// Netzgrenze bekannt (Node `gridLimitKnown() !== false`; ohne EEBUS `true`).
    fn grid_limit_known(&self) -> bool {
        true
    }
    // --- EEBUS-Wallbox (Vorgaben = „EEBUS nicht verfügbar“) ---
    /// Node `deviceInfo(ski)`: `{ connected, hasLpc, name, powerW, ev: { connected, opev, opevStop, maxA, powerW,
    /// phasesA, soc } }`; `None` = unbekannt bzw. EEBUS aus.
    fn device_info(&self, _ski: &str) -> Option<Value> {
        None
    }
    /// Node `setEmsLimit(ski, w)` (`None` = Grenze zurücknehmen).
    async fn set_ems_limit(&self, _ski: &str, _w: Option<f64>) -> Value {
        serde_json::json!({ "ok": false, "error": "eebus not running" })
    }
    /// Node `setEvCurrentLimits(ski, amps)` (`None` = keine Strom-Vorgabe).
    async fn set_ev_current_limits(&self, _ski: &str, _amps: Option<Vec<f64>>) -> Value {
        serde_json::json!({ "ok": false, "error": "eebus not running" })
    }
    /// Node `typeof ctx.eebus.setEvCurrentLimits === 'function'` – Fähigkeit des Dienstes, kein Gerätewert.
    fn has_ev_limits(&self) -> bool {
        false
    }
    /// Node `evMinCurrentA(ski)`.
    fn ev_min_current_a(&self, _ski: &str) -> Option<f64> {
        None
    }
    // --- Not-Halt (`dvhub-kern` ruft im Fenster `_notHaltNeutralizing`) ---
    /// Node `ctx.eebus.emergencyStop()`.
    async fn emergency_stop(&self) -> Value {
        serde_json::json!({ "ok": true, "skipped": "not_running" })
    }
    /// Im Not-Halt: noch ausstehende Rücknahmen erneut versuchen, gleiches Format wie `emergency_stop`; ohne Ausstehendes
    /// `skipped`. `Null` = keine Wiederholung möglich.
    async fn emergency_stop_retry(&self) -> Value {
        Value::Null
    }
    /// Node `ctx.eebus.resumeAfterEmergencyStop()`.
    fn resume_after_emergency_stop(&self) -> Value {
        serde_json::json!({ "ok": true, "skipped": "not_running" })
    }
    /// Felder, die Node direkt in `state.ctrl` schreibt (`eebusConsumptionLimitW`, `eebusConsumptionLimitUntil`,
    /// `eebusProductionBlock`, `eebusWallboxCapW`). `dvhub-kern` legt sie vor jedem Takt und beim
    /// Veröffentlichen auf `state.ctrl`; ein fehlendes Feld bleibt ungesetzt.
    fn ctrl_values(&self) -> serde_json::Map<String, Value> {
        serde_json::Map::new()
    }
    /// `state.ctrl.discretionaryWritesPaused` aus Sicht von EEBUS: im Not-Halt-Übergang schon der neue Stand, bevor
    /// der Kern ihn veröffentlicht. §14a rechnet damit, wenn EEBUS es beim Aufheben neu rechnen lässt. `None` = kein
    /// eigener Stand, es gilt der Kern.
    fn writes_paused(&self) -> Option<bool> {
        None
    }
    /// Node `status()` (Routen).
    fn status(&self) -> Value {
        Value::Null
    }
    /// Node `summary()` (`/api/status` → `eebus`).
    fn summary(&self) -> Value {
        serde_json::json!({ "enabled": false })
    }
}

/// Unit-ID eines Geräts am Victron-GX (Node `ctx.victronGx.findUnit(kind)`, z. B. `evcharger` für die
/// Victron-Wallbox): `dvhub-read` setzt ein (`victron_gx_devices`), `dvhub-devices` liest. `None` = kein Gerät dieser Art bekannt.
pub trait VictronGxUnits: Send + Sync {
    fn find_unit(&self, _kind: &str) -> Option<u8> {
        None
    }
}

/// Leer: kein GX-Gerätescan.
pub struct NoVictronGxUnits;
impl VictronGxUnits for NoVictronGxUnits {}

pub struct NoEebus;

#[async_trait]
impl EebusPort for NoEebus {
    fn limits(&self) -> EebusLimits {
        EebusLimits::default()
    }
    fn devices(&self) -> Vec<EebusDevice> {
        Vec::new()
    }
    async fn set_device_limit(&self, _ski: &str, _w: Option<f64>) -> PortResult<()> {
        Err(PortError::NotYet("EebusPort (P18)"))
    }
}

/// Woher eine Grenze kommt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LimitSource {
    PeakShaving,
    P14a,
    GridConnection,
    BatteryAssist,
    Eebus,
    Other(String),
}

/// Bezugs-/Einspeisegrenzen (W) aus Peak Shaving, §14a, Netzanschluss, Akku-Hilfe. `None` = keine Grenze.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GridLimits {
    pub import_max_w: Option<f64>,
    pub export_max_w: Option<f64>,
    /// Wer die engste Grenze setzt (für Anzeige und Protokoll).
    pub import_by: Option<LimitSource>,
    pub export_by: Option<LimitSource>,
}

pub trait GridConstraints: Send + Sync {
    fn limits(&self) -> GridLimits;
    /// Netzanschluss-Deckel je Gerät (W), Node `ctx.gridConnection.capW(id)` mit `'wallbox'`, `'wallbox:evcc:<n>'`,
    /// `'heater'`, … (Absprache mit `dvhub-devices`). `None` = kein Deckel bzw. Dienst fehlt (Node ohne
    /// `gridConnection`). `dvhub-grid` setzt ein; `dvhub-devices` (Heizstab, Geräte), `dvhub-ev` (Brücke) begrenzen damit.
    fn cap_w(&self, _id: &str) -> Option<f64> {
        None
    }
}

pub struct NoGridConstraints;

impl GridConstraints for NoGridConstraints {
    fn limits(&self) -> GridLimits {
        GridLimits::default()
    }
}

/// Schritt-Optionen der Wallbox, die die Brücke einem Moduswechsel mitgibt (Node `req.command(opts)`:
/// `{limited, resend, stepwise, resume, proceed}`). `dvhub-devices` nutzt denselben Typ.
#[derive(Clone, Default)]
pub struct EvccStepOpts {
    pub limited: bool,
    pub resend: bool,
    pub stepwise: bool,
    pub resume: bool,
    /// `proceed()`; `None` = keine Prüfung.
    pub proceed: Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl std::fmt::Debug for EvccStepOpts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EvccStepOpts")
            .field("limited", &self.limited)
            .field("resend", &self.resend)
            .field("stepwise", &self.stepwise)
            .field("resume", &self.resume)
            .field("proceed", &self.proceed.is_some())
            .finish()
    }
}

/// Befehl, den die Brücke unter ihrem Schloss ausführt (Node `manualMode({…, command})`).
pub type EvccModeCommand = Box<dyn FnOnce(EvccStepOpts) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>> + Send>;

/// Die EOS-evcc-Brücke (Node `ctx.eosEvccBridge`, `services/optimizer/eos-evcc-bridge.js`): `dvhub-ev` setzt
/// sie in `ctx.ports.evcc_bridge` ein, `dvhub-devices` (Hauptwallbox, `WallboxPort`) liest sie je Aufruf – so hängt `dvhub-ev`
/// nicht an `dvhub-devices`. Vorgaben = Node ohne Brücke.
#[async_trait]
pub trait EvccBridgePort: Send + Sync {
    /// Brücke vorhanden (Node `ctx.eosEvccBridge` gesetzt). Ohne führt die Hauptwallbox den Befehl selbst aus.
    fn available(&self) -> bool {
        true
    }
    /// `bridge.manualMode({mode, loadpoint?, command})`.
    async fn manual_mode(&self, _mode: &str, _loadpoint: Option<i64>, _command: EvccModeCommand) -> Value {
        serde_json::json!({ "ok": false, "error": "evcc_bridge_unavailable" })
    }
    /// Gehört dieser evcc-Ladepunkt einem weiteren Auto (`optimizer.evCars`, nur 1.1)? Dann gelten die `*_at`-Aufrufe.
    fn has_extra_car(&self, _loadpoint: i64) -> bool {
        false
    }
    /// „Laden stoppen“ für das weitere Auto an diesem Ladepunkt (Antwort wie `setOverride({kind:'stop'})`).
    async fn set_stop_at(&self, _loadpoint: i64) -> Value {
        serde_json::json!({ "ok": false, "error": "evcc_bridge_unavailable" })
    }
    /// `clearOverride()` für das weitere Auto an diesem Ladepunkt.
    async fn clear_override_at(&self, _loadpoint: i64) -> Value {
        serde_json::json!({ "ok": false, "error": "evcc_bridge_unavailable" })
    }
    /// `getOverride()` des weiteren Autos an diesem Ladepunkt; `Null` = keins.
    fn get_override_at(&self, _loadpoint: i64) -> Value {
        Value::Null
    }
    /// `bridge.gridCapBoundW()`: an der Box quittierte Netzgrenze (W); `None` = unbekannt/unterwegs.
    fn grid_cap_bound_w(&self) -> Option<f64> {
        None
    }
    /// Leistungsbereich der weiteren Autos ([`WallboxPort::extra_cars`]).
    fn extra_cars(&self) -> Vec<ExtraCarRange> {
        Vec::new()
    }
    /// Höchststrom eines evcc-Ladepunkts, bevor DVhub ihn gesenkt hat (1.1.1). `None` = DVhub hat dort nichts verstellt,
    /// `Some(None)` = verstellt, Wert davor unbekannt.
    fn evcc_max_before(&self, _loadpoint: i64) -> Option<Option<f64>> {
        None
    }
    /// `bridge.chargerSteerable()`; `None` = unbekannt.
    fn charger_steerable(&self) -> Option<bool> {
        None
    }
    /// `bridge.tick()`.
    async fn tick(&self) {}
    /// `bridge.limitsChanged()`; `Err` mit Node-Text (`e.message`).
    async fn limits_changed(&self) -> Result<(), String> {
        Ok(())
    }
    /// `bridge.emergencyStop()` (Node `control-commands.js:229`, Not-Halt-Eintritt, `dvhub-kern` ruft): DVhub-eigene Ladung
    /// einmal zurücknehmen, dann nichts mehr. Ergebnis in Node-Form (`{ok, stopped, released, skipped, …}`);
    /// `Null` = keine Brücke (Node `ctx.eosEvccBridge?.emergencyStop?.()` → `undefined`). Durchs Tor geht die
    /// Rücknahme nur innerhalb von [`crate::halt_release::run_once`] (sicherheitsrelevant).
    async fn emergency_stop(&self) -> Value {
        Value::Null
    }
    /// Im Not-Halt: noch ausstehende Rücknahmen erneut versuchen, gleiches Format wie [`Self::emergency_stop`]. `ok:false` =
    /// Wallbox nicht zurückgesetzt; `retry:false` dazu = Wiederholen ändert nichts. `Null` = keine Wiederholung möglich.
    async fn emergency_stop_retry(&self) -> Value {
        Value::Null
    }
    /// `bridge.getStatus()`; `Null` = keine Brücke.
    fn status(&self) -> Value {
        Value::Null
    }
    /// `bridge.apply()` (Node `POST /api/integration/evcc/eos/apply`): Ergebnis in Node-Form
    /// (`{ok, error|skipped, …}`); `dvhub-optimizer` antwortet `ok ? 200 : 409`. Schreibt nur über das Tor.
    async fn apply(&self) -> Value {
        serde_json::json!({ "ok": false, "error": "evcc_bridge_unavailable" })
    }
    /// `bridge.getOverride()` (Node grid-connection/index.js 1129): laufende Override-Ladung in
    /// Node-Form (`{kind, powerW, untilMs, …}`) oder `Null`. Der Netzanschluss-Wächter zählt eine Ladung ≠ `stop` als
    /// Brücken-Weitergabe. Vorgabe `Null` (keine Override-Ladung).
    fn get_override(&self) -> Value {
        Value::Null
    }
}

/// Leer: keine Brücke.
pub struct NoEvccBridge;
impl EvccBridgePort for NoEvccBridge {
    fn available(&self) -> bool {
        false
    }
}

/// Fahrzeug- und Wallbox-Quellen der E-Auto-Planung: `dvhub-devices` setzt ein, `dvhub-ev` liest. Werte in
/// Node-Form; `None` = Dienst bzw. Methode fehlt (Node `ctx.x?.getState?.()` → `undefined`).
pub trait VehicleView: Send + Sync {
    /// `ctx.teslamateService.getState()`.
    fn teslamate_state(&self) -> Option<Value> {
        None
    }
    /// `ctx.teslamateService.getFieldUpdatedAt?.()`.
    fn teslamate_field_updated_at(&self) -> Option<Value> {
        None
    }
    /// `ctx.teslamateService.lastUpdateAt`.
    fn teslamate_last_update_at(&self) -> Value {
        Value::Null
    }
    /// Node `computeManagedLoad({loadW, tesla, teslaUpdatedAt, devices, nowMs, monoNow, freshnessSeconds, homeGeofence})`
    /// (server.js `onPollComplete`): Ergebnis in Node-Form (`{managedW, exManagedW, applied, reason, …}`); `None` = kein
    /// Geräte-Dienst. Der Poller schreibt `exManagedW` als Reihe `load_power_w_ex_managed`; abgezogen werden nur
    /// Lasten, die DVhub selbst plant (A-P13-49).
    fn managed_load(&self, _load_w: Option<f64>) -> Option<Value> {
        None
    }
    /// `ctx.mainWallbox.state()`.
    fn main_wallbox_state(&self) -> Option<Value> {
        None
    }
    /// `ctx.mainWallbox.isDirect()`.
    fn main_wallbox_is_direct(&self) -> bool {
        false
    }
    /// `ctx.mainWallbox.label()`.
    fn main_wallbox_label(&self) -> Value {
        Value::Null
    }
    /// `ctx.evccIntegration.getLoadpoints()`.
    fn evcc_loadpoints(&self) -> Option<Value> {
        None
    }
    /// `ctx.evccIntegration.getStatus()`.
    fn evcc_status(&self) -> Option<Value> {
        None
    }
    /// `ctx.vehicleEvcc.getState()`.
    fn vehicle_evcc_state(&self) -> Option<Value> {
        None
    }
    /// `ctx.vehicleMqtt.getState()`.
    fn vehicle_mqtt_state(&self) -> Option<Value> {
        None
    }
    /// `ctx.vehiclePull.getState(kind)` (`http` | `homeassistant`).
    fn vehicle_pull_state(&self, _kind: &str) -> Option<Value> {
        None
    }
    /// `ctx.chargerStatus.fresh()`.
    fn charger_fresh(&self) -> Option<Value> {
        None
    }
    /// `ctx.chargerStatus.raw()` (letzte Rohantwort der Box samt `error`); `None` = keine Wallbox-Abfrage.
    fn charger_raw(&self) -> Option<Value> {
        None
    }
    /// `ctx.mainWallbox.loadpoints()`; `None` = keine Hauptwallbox.
    fn main_wallbox_loadpoints(&self) -> Option<Vec<Value>> {
        None
    }
}

/// Leer: keine Fahrzeug-/Wallbox-Dienste.
pub struct NoVehicleView;
impl VehicleView for NoVehicleView {}

/// §14a-Sicht für die Brücke: `dvhub-grid` setzt ein, `dvhub-ev` liest.
pub trait P14aView: Send + Sync {
    /// Node `ctx.p14a.limitsKnown()`; Vorgabe `true` = Node ohne §14a-Dienst.
    fn limits_known(&self) -> bool {
        true
    }
    /// §14a-Anteil eines weiteren evcc-Ladepunkts (`wallbox:evcc:<n>`, 1.1.1); den Anteil der gewählten Wallbox liefert
    /// `GridHooks::p14a_wallbox_cap_w`. `None` = keine Grenze.
    fn evcc_cap_w(&self, _id: &str) -> Option<f64> {
        None
    }
}

/// Leer: kein §14a-Dienst.
pub struct NoP14aView;
impl P14aView for NoP14aView {}

/// Heizstab-Regler im Not-Halt (Node `control-commands.js` Not-Halt-Schleife: `['heater', () =>
/// ctx.mypvRegulator?.emergencyStop?.()]`, gleich nach der Wallbox, Entscheidung Koordinator:
/// genau wie Node). `dvhub-devices` setzt ein, der Regeltakt (`dvhub-kern`) ruft nach `enter_halt`. Den Rücknahme-Lauf legt **der Port
/// selbst** je Heizstab (`crate::halt_release::run_once(ctx, "mypv-<id>", …)`), wie die evcc-Brücke – der Kern umhüllt
/// nicht (verschachtelt gäbe es `halt_release_used` und nichts ginge hinaus).
#[async_trait]
pub trait HeaterHalt: Send + Sync {
    /// `mypvRegulator.emergencyStop()` in Node-Form (`{ok}` bzw. `{ok:false, error}`); `Null` = kein Regler
    /// (Node `?.` → `undefined` → `devices.heater = null`).
    async fn emergency_stop(&self) -> Value {
        Value::Null
    }
    /// Im Not-Halt: noch ausstehende Rücknahmen erneut versuchen, gleiches Format wie `emergency_stop`; ohne Ausstehendes
    /// `skipped`. `Null` = keine Wiederholung möglich.
    async fn emergency_stop_retry(&self) -> Value {
        Value::Null
    }
    /// `mypvRegulator.getStatus()` (Node grid-connection/index.js 1162–1180): `None` = kein
    /// Regler (Node `ctx.mypvRegulator` fehlt → keine Heizstäbe als Geräte), sonst Node-Form
    /// `{<id>: {powerW, setpointW}}`. Damit begrenzt der Netzanschluss-Wächter Heizstäbe (`heater:<id>`).
    fn status(&self) -> Option<Value> {
        None
    }
}

/// Eigene Vorgaben von `dvhub-grid` außerhalb des Regeltakts: zweites Victron-GX (`gx2`), Peak Shaving im Wechselrichter
/// (`peakShaving`). Ergebnisse wie bei den Akku-Aktuatoren als Paare (Ziel, Ergebnis); leer = nichts Eigenes.
#[async_trait]
pub trait GridHalt: Send + Sync {
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        Vec::new()
    }
    async fn emergency_stop_retry(&self) -> Vec<(String, Value)> {
        Vec::new()
    }
}

/// Leer: weder zweites GX noch eingebautes Peak Shaving.
pub struct NoGridHalt;
impl GridHalt for NoGridHalt {}

/// Leer: kein Heizstab-Regler.
pub struct NoHeaterHalt;
impl HeaterHalt for NoHeaterHalt {}

/// EOS-Geräte-Brücke (Node `ctx.eosDeviceBridge`, `services/optimizer/eos-device-bridge.js`): `dvhub-optimizer`
/// setzt ein, `dvhub-devices` liest (`GET /api/devices/schedulable` Feld `bridge`, Neuplanung nach dem Speichern), der Regeltakt
/// (`dvhub-kern`) ruft im Not-Halt `emergency_stop` (Node-Schleife `['devices', …]` nach dem Heizstab). Vorgaben = keine Brücke.
#[async_trait]
pub trait DeviceBridgeView: Send + Sync {
    /// `getStatus()`; `Null` = keine Brücke.
    fn status(&self) -> Value {
        Value::Null
    }
    /// `apply()` = `tick({force: true})` → `{ok, status}` bzw. `{ok:false, error}`; `Null` = keine Brücke.
    async fn apply(&self) -> Value {
        Value::Null
    }
    /// `emergencyStop()`: von DVhub geplante Geräte einmal aus; den Rücknahme-Lauf je Gerät
    /// (`crate::halt_release::run_once`) legt der Port selbst. `Null` = keine Brücke.
    async fn emergency_stop(&self) -> Value {
        Value::Null
    }
    /// Im Not-Halt: noch ausstehende Rücknahmen erneut versuchen, gleiches Format wie `emergency_stop`; ohne Ausstehendes
    /// `skipped`. `Null` = keine Wiederholung möglich.
    async fn emergency_stop_retry(&self) -> Value {
        Value::Null
    }
}

/// Leer: keine Geräte-Brücke.
pub struct NoDeviceBridge;
impl DeviceBridgeView for NoDeviceBridge {}

/// Der I/O-Anteil der EOS-Geräte-Brücke (Node `deviceActuator.apply`, `deviceSchedulable`,
/// `deviceModulatingHeater`, `ev-charging`): `dvhub-devices` setzt die Umsetzung ein, `dvhub-optimizer`
/// (`dvhub-optimizer`, `eos_device_bridge`) holt sie je Aufruf fresh per
/// `ctx.ports.device_bridge_io.get()` — so hängt der Optimizer nicht an `dvhub-devices`. Nur
/// `serde_json::Value`/`f64`/`String` an der Grenze; die Umsetzung schreibt durch das Tor mit der
/// Tor-Identität `Loop::DeviceBridge`. Vorgaben = Leer-Umsetzung (Geräte-Brücke-I/O nicht verfügbar).
#[async_trait]
pub trait DeviceBridgeIo: Send + Sync {
    /// Ist eine echte Umsetzung verdrahtet? Vorgaben (Leer-Umsetzung): `false` — die Brücke meldet dann
    /// `device_bridge_io_unavailable`, sobald die Konfiguration planbare Geräte trägt, und schaltet nichts.
    fn available(&self) -> bool {
        false
    }
    /// Schalt-Aufruf (Node `deviceActuator.apply(device, command)`): `{ok: true, …}` bzw.
    /// `{ok: false, error}`; Vorgaben: `device_bridge_io_unavailable`.
    async fn actuate(&self, _device: &Value, _command: &Value) -> Value {
        serde_json::json!({ "ok": false, "error": "device_bridge_io_unavailable" })
    }
    /// Idempotenz-Schlüssel des Befehls (Node `${id}:${JSON.stringify(command)}`); leerer String = keiner.
    fn command_key(&self, _device: &Value, _command: &Value) -> String {
        String::new()
    }
    /// Planbare Geräte (Node `load_schedulable_devices(cfg)`): `(schedulable_devices,
    /// modulating_heaters)`; Vorgaben: leer, leer.
    fn schedulable_devices(&self, _cfg: &Value) -> (Vec<Value>, Vec<Value>) {
        (Vec::new(), Vec::new())
    }
    /// Heizstab-Sollleistung aus den Geräte-Args (Node `compute_heater_power_w(args, nowMs)`);
    /// `Value::Null` = kein Heizstab.
    fn heater_power_w(&self, _args: &Value, _now_ms: f64) -> Value {
        Value::Null
    }
    /// Erwarteter Heizstab-Verbrauch in der Lastprognose (Node `reserveHeaterLoad({loadSlots, pvSlots, feedInSlots,
    /// heaters, localDateOf, nowMs, deliveredToday})`, `heater-load-reservation.js`): `args` in Node-Form ohne
    /// `localDateOf`, `tz` = Zone für den Kalendertag. Ergebnis `{slots, reservedWh, byDay}`; `Value::Null` =
    /// nicht verfügbar.
    fn reserve_heater_load(&self, _args: &Value, _tz: &str) -> Value {
        Value::Null
    }
    /// Ergebnis der E-Auto-Ladungs-Probe (Node `deps.isEvCharging()`,
    /// `services/wallbox/ev-charging.js`): `{ok, charging}` o. ä. in Node-Form;
    /// `Value::Null` = unbekannt/nicht verfügbar (Fail-safe: Heizstab regelt normal weiter).
    async fn ev_charging(&self, _ctx_now_ms: f64) -> Value {
        Value::Null
    }
}

/// Leer: kein Geräte-Brücke-I/O (alle Vorgaben wie oben: nicht verfügbar / leer / `Null`, nie Panik).
pub struct NoDeviceBridgeIo;

#[async_trait]
impl DeviceBridgeIo for NoDeviceBridgeIo {}

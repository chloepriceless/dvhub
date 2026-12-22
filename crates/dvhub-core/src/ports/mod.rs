//! Fachliche Ports zwischen den Paketen (BAUPLAN §3.1, Tabelle „Fachliche Ports“).
//!
//! Jeder Port ist ein objekt-sicherer Trait mit einer **Leer-Umsetzung** (`No…`), damit jedes Paket allein baut und
//! testet. Beim Verdrahten (`dvhub serve`) setzt das anbietende Paket seine Umsetzung in den passenden [`Slot`] von
//! [`Ports`] ein; Nutzer holen sie sich je Aufruf mit `ctx.ports.<port>.get()` (so darf die Reihenfolge der
//! Dienst-Starts beliebig sein und ein Port kann zur Laufzeit ersetzt werden, z. B. nach Config-Änderung).
//!
//! | Port | Anbieter → Nutzer | Modul |
//! |---|---|---|
//! | [`Telemetry`] | `dvhub-read` → `dvhub-kern`, `dvhub-watch`, `dvhub-grid`, `dvhub-store`, `dvhub-history` | [`telemetry`] |
//! | [`TelemetrySink`] | `dvhub-read`/`dvhub-kern` → `dvhub-store` | [`telemetry`] |
//! | [`BatteryActuator`] | `dvhub-actuators`, `dvhub-sungrow` → `dvhub-kern` | [`actuators`] |
//! | [`EosEngine`] | `eos-ohmrakel`, `eos-genetic` → `dvhub-optimizer` | [`plan`] |
//! | [`EvPlanInput`] | `dvhub-ev` → `dvhub-optimizer` | [`plan`] |
//! | [`PriceSource`] | `dvhub-prices` → `dvhub-kern`, `dvhub-optimizer`, `dvhub-history`, `dvhub-forecast` | [`market`] |
//! | [`ForecastSource`] | `dvhub-forecast` → `dvhub-optimizer`, `dvhub-kern`, `dvhub-history`, `dvhub-mobile` | [`market`] |
//! | [`WallboxPort`] | `dvhub-devices` → `dvhub-grid`, `dvhub-ev`, `dvhub-kern` | [`devices`] |
//! | [`EebusPort`] | `dvhub-iface` → `dvhub-grid` | [`devices`] |
//! | [`GridConstraints`] | `dvhub-grid` → `dvhub-kern`, `dvhub-optimizer` | [`devices`] |
//! | [`Notifier`], [`LicenseView`] | `dvhub-ops` → alle | [`ops`] |
//! | [`DbPort`] ([`Db`]) | `dvhub-store` → alle | [`db`] |
//! | [`GridHooks`], [`SocHooks`], [`MarketAutomation`], [`SchedulePersist`] | `dvhub-grid`, `dvhub-sungrow`, `dvhub-iface`, `dvhub-store` → `dvhub-kern` (Regeltakt) | [`control`] |
//! | [`ControlStateView`] | `dvhub-kern` → `dvhub-actuators`, `dvhub-sungrow` | [`control`] |
//! | [`FeedInLimitHooks`], [`DvFeedInLimit`], [`PollCycleListener`] (Liste) | `dvhub-watch` ↔ `dvhub-kern`, `dvhub-read` → `dvhub-watch` | [`control`] |
//! | [`ConfigSaved`] (Liste), [`ScheduleRules`], [`EosReplan`] | `dvhub-ops`/`dvhub-prices`/`dvhub-actuators`/`dvhub-optimizer`/`dvhub-forecast`, `dvhub-kern`, `dvhub-optimizer` → `dvhub-api` | [`config`] |
//! | [`ConfigWriter`] | `dvhub-api` (über `serve`) → `dvhub-ops` und andere | [`config`] |
//! | [`MarketValues`] | `dvhub-prices` → `dvhub-history`, `dvhub-optimizer`, `dvhub-api` | [`market`] |
//! | [`TariffModel`] | `dvhub-prices` → `dvhub-history` | [`market`] |
//! | [`EosHorizonHint`] | `dvhub-optimizer` → `dvhub-prices` | [`plan`] |
//! | [`PriceStore`], [`MarketValueStore`] | `dvhub-store` → `dvhub-prices` | [`store`] |
//! | [`RegisterRead`] | `dvhub-read` → `dvhub-actuators`, `dvhub-sungrow`, `dvhub-read`-Scan | [`io`] |
//! | [`HistoryHooks`] | `dvhub-history` → `dvhub-store` | [`store`] |
//! | [`HistoryCache`] | `dvhub-history` → `dvhub-actuators` | [`store`] |
//! | [`OpsControl`] | `dvhub-ops` → `dvhub-store` (Neustart, Portal-Quittung) | [`ops`] |
//! | [`TelemetryQuery`] | `dvhub-store` → `dvhub-read` (`/api/telemetry/series`) | [`store`] |
//! | [`PlanningBatteryView`] | `dvhub-grid`/`dvhub-sungrow` → `dvhub-read` (`energyBalance.battery`) | [`control`] |
//! | [`GridTakt`], [`KernTakt`] | `dvhub-grid` → `dvhub-kern` (Takt mit Kern-Zugang) | [`control`] |
//! | [`CtrlView`] | `dvhub-kern` → `dvhub-grid`, `dvhub-iface` (`state.ctrl` lesen) | [`control`] |
//! | [`PeakStore`] | `dvhub-store` → `dvhub-grid` (Spitzen, Leistungsentgelt) | [`store`] |
//! | [`AlertPush`], [`RequestTracker`] | `dvhub-ops` → `dvhub-watch`, HTTP-Kette (Uptime Kuma, Speicher-Beobachtung) | [`ops`] |
//! | [`IntegrationHealthSink`] | `dvhub-api` (über `serve`) → `dvhub-prices` (EPEX-Gesundheit) | [`ops`] |
//! | [`ForecastAgeSink`] | `dvhub-forecast` → `dvhub-api` (Prognose-Dienst meldet `forecastAgeSeconds` bei jedem Prognose-Antwortbau) | [`ops`] |
//! | [`SlotStore`], [`VrmSiteResolver`] | `dvhub-store`, `dvhub-read` → `dvhub-forecast` (gemessene Slots, VRM-Prognose, VRM-Anlage) | [`store`] |
//! | [`EosConfigSync`] | `dvhub-optimizer`/`dvhub-ev` → `dvhub-grid` | [`plan`] |
//! | [`EvccBridgePort`] | `dvhub-ev` → `dvhub-devices`, `dvhub-grid` (EOS-evcc-Brücke) | [`devices`] |
//! | [`DeviceServiceView`] | `dvhub-devices` → `dvhub-optimizer` (EOS-Geräte-Brücke; A-P09-26) | dieses Modul |
//! | [`DeviceBridgeIo`] | `dvhub-devices` → `dvhub-optimizer` (EOS-Geräte-Brücke ohne Abhängigkeit an `dvhub-devices`) | [`devices`] |
//! | [`MqttHubPort`], [`MqttTransportPort`] | `dvhub-read` → `dvhub-api`, `dvhub-mobile`, `dvhub-devices`, `dvhub-grid`, `dvhub-gate` | [`mqtt`] |
//! | [`MqttTunnelPort`] | `dvhub-iface` → `dvhub-forecast` (MQTT-Wetter-Tunnel) | [`mqtt`] |
//! | [`crate::ui_nonce::UiNonce`] (kein Trait, ein Wert für alle) | `dvhub` → `dvhub-read`, `dvhub-api`, `dvhub-mobile` | `ui_nonce` |
//!
//! Fehler einheitlich [`PortError`]; die Leer-Umsetzungen liefern `PortError::NotYet` bzw. „nichts da“ (leere
//! Listen, `None`), **nie** `todo!()`/Panik.

pub mod actuators;
pub mod charger;
pub mod config;
pub mod control;
pub mod crosscheck;
pub mod db;
pub mod devices;
pub mod io;
pub mod market;
pub mod mqtt;
pub mod ops;
pub mod plan;
pub mod store;
pub mod telemetry;

pub use actuators::{ActuatorApply, ActuatorStatus, ApplyOptions, BatteryActuator, BatteryTarget, NoBatteryActuator, Revoke};
pub use charger::{AdapterCaps, ChargeOpts, ChargerAdapter, ChargerAdapters, LimitOpts, ModeHook, NoChargerAdapters, Proceed, StopOpts};
pub use config::{ConfigSaved, ConfigWriter, EosReplan, NoConfigWriter, NoEosReplan, NoScheduleRules, ReplacedRules, ScheduleRules};
pub use control::{
    ControlFlags, ControlStateView, CtrlView, DvFeedInLimit, FeedInLimitHooks, FeedInStop, GridHooks, GridTakt, KernTakt, MarketAutomation,
    NoControlState, NoCtrlView, NoDvFeedInLimit, NoFeedInLimitHooks, NoGridHooks, NoGridTakt, NoMarketAutomation, NoPlanningBattery,
    NoSchedulePersist, NoSocHooks, PeakClamp, PlanningBattery, PlanningBatteryView, PollCycle, PollCycleListener, SchedulePersist,
    SocHooks, StatePatch, StillValid,
};
pub use crosscheck::{CrossCheckConn, CrossCheckPeer, CrossCheckWire, NoCrossCheckWire};
pub use db::{Db, DbPort, NoDb, PortSql};
pub use devices::{
    AppliedLimit, DeviceBridgeIo, DeviceBridgeView, EebusDevice, EebusLimit, EebusLimits, EebusPort, EvccBridgePort, EvccModeCommand,
    EvccStepOpts, ExtraCarRange, GridConstraints, GridHalt, GridLimits, HeaterHalt, LimitSource, NoDeviceBridge, NoDeviceBridgeIo, NoEebus,
    NoEvccBridge, NoGridConstraints, NoGridHalt, NoHeaterHalt, NoP14aView, NoVehicleView, NoVictronGxUnits, NoWallboxes, P14aView,
    VehicleView, VictronGxUnits, WallboxPort, WallboxStatus,
};
pub use io::{NoRegisterRead, RegisterRead, RegisterReadRequest, RegisterTarget};
pub use market::{
    DAY_AHEAD_MAX_EUR_MWH, DAY_AHEAD_MIN_EUR_MWH, ForecastKind, ForecastSlot, ForecastSource, InverterCurveView, MarketValues, NoForecast,
    NoInverterCurve, NoMarketValues, NoPrices, NoPvnodeBackfill, NoTariffModel, PriceSlot, PriceSource, PvnodeBackfillPort, TariffModel,
    UserPrice, is_day_ahead_price,
};
pub use mqtt::{
    MqttHandler, MqttHubPort, MqttTransportPort, MqttTunnelEndpoint, MqttTunnelFail, MqttTunnelHandle, MqttTunnelPort, NoMqttHub,
    NoMqttTransport, NoMqttTunnel,
};
pub use ops::{
    AlertPush, ForecastAgeSink, HistorySummaryRead, IntegrationHealthSink, IntegrationsStatus, LicenseStatus, LicenseView, ModbusListen,
    ModbusListenView, NoAlertPush, NoForecastAgeSink, NoHistorySummaryRead, NoIntegrationHealthSink, NoIntegrationsStatus, NoLicense,
    NoModbusListenView, NoNotifier, NoOpsControl, NoPollMetricsSink, NoPortalCompactStatus, NoRequestTracker, Notification, Notifier,
    OpsControl, PollMetricsSink, PortalCompactStatus, ProActiveListener, RequestTracker, ServeInfo,
};
pub use plan::{
    ApplianceInput, EosConfigSync, EosEngine, EosFlavor, EosHorizonHint, EosSolutionView, EvPlanInput, EvPlanItem, GridStorageSeries,
    NoApplianceInput, NoEosConfigSync, NoEosEngine, NoEosHorizonHint, NoEosSolutionView, NoEvPlan, NoGridStorageSeries, NoPriceOutlook,
    OptimizeRequest, PriceOutlookPort, RunId,
};
pub use store::{
    HistoryCache, HistoryHooks, MarketValueStore, NoHistoryCache, NoHistoryHooks, NoMarketValueStore, NoPeakStore, NoPriceStore,
    NoSlotStore, NoTelemetryQuery, NoVrmSiteResolver, PeakStore, PriceStore, STREAM_BUCKET_SECONDS, SlotStore, TelemetryQuery,
    VrmSiteError, VrmSiteResolver,
};
pub use telemetry::{ControlEvent, NoTelemetry, NoTelemetrySink, Telemetry, TelemetrySink};

use crate::{Slot, SlotList};
use std::sync::Arc;

/// Fehler eines Ports.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PortError {
    /// Der Anbieter ist (noch) nicht portiert bzw. nicht verdrahtet.
    #[error("noch nicht portiert: {0}")]
    NotYet(&'static str),
    /// Anbieter da, aber gerade nicht nutzbar (Gerät weg, DB zu, Dienst aus).
    #[error("nicht verfügbar: {0}")]
    Unavailable(String),
    /// Fachlich abgelehnt, Kennung wie Node (`error`-Feld, z. B. `grid_charge_not_allowed`).
    #[error("abgelehnt: {code}")]
    Rejected { code: String, message: Option<String> },
    #[error("Zeitüberschreitung")]
    Timeout,
    #[error("{0}")]
    Other(String),
}

impl PortError {
    /// Fehlertext wie in Node (`e.message`), z. B. `modbus exception 2`. Für Stellen, die den Text auswerten: die
    /// Anzeige (`Display`) nennt bei [`PortError::Rejected`] nur die Kennung.
    pub fn node_text(&self) -> String {
        match self {
            Self::Rejected { code, message } => message.clone().unwrap_or_else(|| code.clone()),
            e => e.to_string(),
        }
    }
}

pub type PortResult<T> = Result<T, PortError>;

/// Zugriff auf den laufenden Geräte-Dienst (Node `ctx.deviceService`, `services/devices/index.js`;
/// Nacheinanderstellung A-P09-26): `dvhub-devices` setzt ihn in `DevicesService::start` ein — dieselbe Instanz wie
/// `services(ctx)`, keine zweite `DeviceService`. `dvhub-optimizer` (`device_actuator::CtxActuatorIo`, EOS-Geräte-Brücke)
/// holt das Handle je Aufruf fresh per `ctx.ports.device_service.get()` — der Dienst darf NACH der Brücke
/// starten; ein leerer Slot ⇒ `None` ⇒ der Endpunkt meldet `device_service_unavailable`.
///
/// Notiz 10.12. (Neu-Verdrahtung A-P09-26): Dieser Port-Slot ersetzt den früheren globalen Static
/// `CURRENT_DEVICE_SERVICE` aus dvhub-devices — jeder `Ctx` sieht damit nur den eigenen Dienst (kein
/// Prozess-Übergreifen), die Brücke holt das Handle je Aufruf fresh, Logik unverändert, nur Verdrahtung.
#[async_trait::async_trait]
pub trait DeviceServiceView: Send + Sync {
    /// Node `deviceService.setDeviceOutput(id, on)`; `None` = kein Geräte-Dienst.
    async fn set_device_output(&self, _id: &str, _on: bool) -> Option<serde_json::Value> {
        None
    }
    /// Node `deviceService.getDevices()` (Handy-App, MQTT-Ausgabe, HA-Discovery); `None` = kein Geräte-Dienst.
    fn devices(&self) -> Option<Vec<serde_json::Value>> {
        None
    }
}

/// Leer: kein Geräte-Dienst.
pub struct NoDeviceServiceView;

#[async_trait::async_trait]
impl DeviceServiceView for NoDeviceServiceView {}

/// Alle Ports, je einer in einem [`Slot`] (beim Verdrahten ersetzt). `Default` = überall die Leer-Umsetzung.
#[derive(Clone)]
pub struct Ports {
    pub telemetry: Slot<dyn Telemetry>,
    pub telemetry_sink: Slot<dyn TelemetrySink>,
    pub battery: Slot<dyn BatteryActuator>,
    pub eos: Slot<dyn EosEngine>,
    pub ev_plan: Slot<dyn EvPlanInput>,
    pub prices: Slot<dyn PriceSource>,
    pub forecast: Slot<dyn ForecastSource>,
    pub wallbox: Slot<dyn WallboxPort>,
    pub eebus: Slot<dyn EebusPort>,
    pub grid: Slot<dyn GridConstraints>,
    /// Regeltakt-Beiträge: `dvhub-grid`, `dvhub-sungrow`, `dvhub-iface`, `dvhub-api`.
    pub grid_hooks: Slot<dyn GridHooks>,
    pub soc_hooks: Slot<dyn SocHooks>,
    pub market_automation: Slot<dyn MarketAutomation>,
    pub schedule_persist: Slot<dyn SchedulePersist>,
    /// Sperr-Zustand der Steuerung: `dvhub-kern`.
    pub control_state: Slot<dyn ControlStateView>,
    /// Folgen eines Konfig-Speicherns: je Besitzer ein Eintrag.
    pub config_saved: SlotList<dyn ConfigSaved>,
    /// Rohe Konfig speichern: `dvhub-api`-Weg, eingesetzt von `dvhub serve`.
    pub config_writer: Slot<dyn ConfigWriter>,
    pub schedule_rules: Slot<dyn ScheduleRules>,
    pub eos_replan: Slot<dyn EosReplan>,
    /// `horizonHint` für `/api/price/outlook`: `dvhub-optimizer` → `dvhub-prices`.
    pub eos_horizon_hint: Slot<dyn EosHorizonHint>,
    /// Marktwerte/anzulegende Werte: `dvhub-prices`.
    pub market_values: Slot<dyn MarketValues>,
    /// Tarif-Modell für die Historie: `dvhub-prices` → `dvhub-history`.
    pub tariff_model: Slot<dyn TariffModel>,
    /// Ablagen für `dvhub-prices`: `dvhub-store`.
    pub price_store: Slot<dyn PriceStore>,
    pub market_value_store: Slot<dyn MarketValueStore>,
    /// Rohes Register-Lesen: `dvhub-read`.
    pub register_read: Slot<dyn RegisterRead>,
    /// Historie → Ablage: `dvhub-history`.
    pub history_hooks: Slot<dyn HistoryHooks>,
    pub history_cache: Slot<dyn HistoryCache>,
    /// Neustart, Portal-Quittung: `dvhub-ops`.
    pub ops_control: Slot<dyn OpsControl>,
    /// Kompakt-Status fürs Installateur-Portal: `dvhub-mobile` (dvhub-mobile) → `dvhub-ops`.
    pub portal_compact_status: Slot<dyn PortalCompactStatus>,
    /// Tages-/Monats-Zusammenfassung für den Tagesbericht ans Portal: `dvhub-history` → `dvhub-ops`.
    pub history_summary: Slot<dyn HistorySummaryRead>,
    /// Telemetrie-Abfrage: `dvhub-store`.
    pub telemetry_query: Slot<dyn TelemetryQuery>,
    /// Planungs-Akku Mehr-GX/Sungrow: `dvhub-grid`/`dvhub-sungrow`.
    pub planning_battery: Slot<dyn PlanningBatteryView>,
    /// CSRF-Nonce `uiToken`: ein Wert für alle Pakete.
    pub ui_nonce: crate::ui_nonce::UiNonce,
    /// Feste Einspeisegrenze/Begrenzer → Regeltakt: `dvhub-watch`.
    pub feed_in_limit: Slot<dyn FeedInLimitHooks>,
    /// Schreibweg DV-Einspeisegrenze: `dvhub-kern`.
    pub dv_feed_in_limit: Slot<dyn DvFeedInLimit>,
    /// Nach jedem Poll-Durchlauf: `dvhub-watch` trägt die Wächter ein, `dvhub-read` ruft.
    pub poll_cycle: SlotList<dyn PollCycleListener>,
    /// `state.ctrl` lesen: `dvhub-kern`.
    pub ctrl_view: Slot<dyn CtrlView>,
    /// Spitzenwerte für Peak Shaving: `dvhub-store`.
    pub peak_store: Slot<dyn PeakStore>,
    /// EOS-Einstellungen neu abgleichen: `dvhub-optimizer`/`dvhub-ev`.
    pub eos_config_sync: Slot<dyn EosConfigSync>,
    /// Gemeinsamer MQTT-Client: `dvhub-read`.
    pub mqtt_hub: Slot<dyn MqttHubPort>,
    /// Lese-Transport im MQTT-Fall, Schreib-Senke fürs Tor: `dvhub-read`.
    pub mqtt_transport: Slot<dyn MqttTransportPort>,
    /// MQTT-Tunnel (TLS/WebSocket-Broker-URL → lokaler Endpunkt für `rumqttc`): `dvhub-iface` setzt ein,
    /// `dvhub-forecast` (`mqtt_weather`) nutzt.
    pub mqtt_tunnel: Slot<dyn MqttTunnelPort>,
    /// EOS-evcc-Brücke: `dvhub-ev` setzt ein, `dvhub-devices` liest.
    pub evcc_bridge: Slot<dyn EvccBridgePort>,
    /// Takt-Teile von `dvhub-grid` mit Kern-Zugang: `dvhub-grid` setzt ein, `dvhub-kern` ruft.
    pub grid_takt: Slot<dyn GridTakt>,
    /// Gemessene Slots, VRM-Prognose schreiben: `dvhub-store` setzt ein, `dvhub-forecast` nutzt.
    pub slot_store: Slot<dyn SlotStore>,
    /// VRM-Portal-ID → Site-ID: `dvhub-read` setzt ein, `dvhub-forecast`/`dvhub-history`/`dvhub-prices` nutzen.
    pub vrm_site: Slot<dyn VrmSiteResolver>,
    /// Uptime-Kuma-Alarm: `dvhub-ops` setzt ein, `dvhub-watch`/`dvhub-ops` rufen.
    pub alert_push: Slot<dyn AlertPush>,
    /// Laufende Anfragen für die Speicher-Beobachtung: `dvhub-ops` setzt ein, die HTTP-Kette ruft.
    pub request_tracker: Slot<dyn RequestTracker>,
    /// Anschluss der MQTT-Kreuzprobe an ihren Client: `dvhub-watch`-Wächter (bis dahin `serve`) setzt
    /// ein, `dvhub-read` `mqttCrossCheck` liest.
    pub crosscheck_wire: Slot<dyn CrossCheckWire>,
    /// Fahrzeug-/Wallbox-Quellen der E-Auto-Planung: `dvhub-devices` setzt ein, `dvhub-ev` liest.
    pub vehicle_view: Slot<dyn VehicleView>,
    /// Letzte EOS-Lösung: `dvhub-optimizer` setzt ein, `dvhub-ev` liest.
    pub eos_solution: Slot<dyn EosSolutionView>,
    /// §14a-Grenzen bekannt: `dvhub-grid` setzt ein, `dvhub-ev` liest.
    pub p14a_view: Slot<dyn P14aView>,
    /// Wallbox-Treiber für die Brücke: `dvhub-devices` setzt ein, `dvhub-ev` liest.
    pub charger_adapters: Slot<dyn ChargerAdapters>,
    /// Not-Halt-Rücknahme genau einmal je Not-Halt und Gerät (Absprache mit `dvhub-devices`).
    pub halt_release: crate::halt_release::HaltReleaseLatch,
    /// Übersicht `/api/integrations/status`: `serve` setzt `dvhub-api` ein, `dvhub-mobile` liest.
    pub integrations_status: Slot<dyn IntegrationsStatus>,
    /// Gesundheits-Proben (Node `healthTracker.recordSample`): `dvhub-prices` meldet den EPEX-Abruf, `serve`
    /// setzt den `dvhub-api`-Adapter auf `integrations_health::record_sample` ein.
    pub integration_health: Slot<dyn IntegrationHealthSink>,
    /// Kennzahl `forecastAgeSeconds` (`/metrics`, Node `services/forecast/index.js:457`): `dvhub-api` (über `serve`) setzt
    /// sie ein, der Prognose-Dienst (`dvhub-forecast`) ruft bei jedem Bau einer Prognose-Antwort auf.
    pub forecast_age: Slot<dyn ForecastAgeSink>,
    /// Kennzahlen des Poll-Takts (`/api/metrics`, Node `polling.js:1273,1307,1778`): `serve` setzt `dvhub-api` ein, der Poll-Dienst ruft je Takt.
    pub poll_metrics: Slot<dyn PollMetricsSink>,
    /// Gebundener HTTP-Port: `serve` setzt, `dvhub-mobile` (Box-Agent, Loopback) liest.
    pub serve_info: ServeInfo,
    /// Unit-ID am Victron-GX: `dvhub-read` setzt ein, `dvhub-devices` liest.
    pub victron_gx: Slot<dyn VictronGxUnits>,
    /// Preisausblick der Prognose-Brücke: `dvhub-prices` setzt ein, `dvhub-optimizer` liest.
    pub price_outlook: Slot<dyn PriceOutlookPort>,
    /// Planbare Geräte/Heizstab-Reservierung: `dvhub-devices`/`dvhub-sungrow` setzt ein, `dvhub-optimizer` liest.
    pub appliances: Slot<dyn ApplianceInput>,
    /// Netzspeicher-Reihen: `dvhub-grid` setzt ein, `dvhub-optimizer` liest.
    pub grid_storage: Slot<dyn GridStorageSeries>,
    /// Modbus-Server lauscht (`dvhub-iface` meldet, `dvhub-ops` leitet am Tunnel um).
    pub modbus_listen: SlotList<dyn ModbusListen>,
    /// Lesesicht `state.modbusListen` des DV-Modbus-Servers (`dvhub-iface` setzt, `/api/integrations` liest).
    pub modbus_listen_view: Slot<dyn ModbusListenView>,
    /// Heizstab-Regler im Not-Halt (`dvhub-devices` setzt ein, `dvhub-kern` ruft).
    pub heater_halt: Slot<dyn HeaterHalt>,
    /// Zweites Victron-GX und eingebautes Peak Shaving im Not-Halt: `dvhub-grid` setzt ein, `dvhub-kern` ruft.
    pub grid_halt: Slot<dyn GridHalt>,
    /// EOS-Geräte-Brücke (`dvhub-optimizer` setzt ein, `dvhub-devices`/`dvhub-kern` lesen).
    pub device_bridge: Slot<dyn DeviceBridgeView>,
    /// Zugriff auf den laufenden Geräte-Dienst (Node `ctx.deviceService`; Nacheinanderstellung A-P09-26):
    /// `dvhub-devices` setzt ihn in `DevicesService::start` ein (und leert ihn bei `stop`), `dvhub-optimizer` holt ihn je Aufruf fresh.
    pub device_service: Slot<dyn DeviceServiceView>,
    /// I/O der EOS-Geräte-Brücke (`dvhub-optimizer` `eos_device_bridge` ohne Abhängigkeit an `dvhub-devices`):
    /// `dvhub-devices` setzt die Umsetzung ein, `dvhub-optimizer` holt sie je Aufruf fresh; leer = nicht verfügbar.
    pub device_bridge_io: Slot<dyn DeviceBridgeIo>,
    /// PV-Prognose-Nachimport: serve setzt ihn aus `dvhub_forecast::pvnode_backfill`, `dvhub-history` liest.
    pub pvnode_backfill: Slot<dyn PvnodeBackfillPort>,
    /// Kalibrierte Wechselrichter-Kurve: `dvhub-history` setzt, `dvhub-optimizer`/`dvhub-iface` lesen.
    pub inverter_curve: Slot<dyn InverterCurveView>,
}

impl Default for Ports {
    fn default() -> Self {
        Self {
            telemetry: Slot::new(Arc::new(NoTelemetry::default())),
            telemetry_sink: Slot::new(Arc::new(NoTelemetrySink)),
            battery: Slot::new(Arc::new(NoBatteryActuator)),
            eos: Slot::new(Arc::new(NoEosEngine)),
            ev_plan: Slot::new(Arc::new(NoEvPlan)),
            prices: Slot::new(Arc::new(NoPrices)),
            forecast: Slot::new(Arc::new(NoForecast)),
            wallbox: Slot::new(Arc::new(NoWallboxes)),
            eebus: Slot::new(Arc::new(NoEebus)),
            grid: Slot::new(Arc::new(NoGridConstraints)),
            grid_hooks: Slot::new(Arc::new(NoGridHooks)),
            soc_hooks: Slot::new(Arc::new(NoSocHooks)),
            market_automation: Slot::new(Arc::new(NoMarketAutomation)),
            schedule_persist: Slot::new(Arc::new(NoSchedulePersist)),
            control_state: Slot::new(Arc::new(NoControlState)),
            config_saved: SlotList::default(),
            config_writer: Slot::new(Arc::new(NoConfigWriter)),
            schedule_rules: Slot::new(Arc::new(NoScheduleRules)),
            eos_replan: Slot::new(Arc::new(NoEosReplan)),
            eos_horizon_hint: Slot::new(Arc::new(NoEosHorizonHint)),
            market_values: Slot::new(Arc::new(NoMarketValues)),
            tariff_model: Slot::new(Arc::new(NoTariffModel)),
            price_store: Slot::new(Arc::new(NoPriceStore)),
            market_value_store: Slot::new(Arc::new(NoMarketValueStore)),
            register_read: Slot::new(Arc::new(NoRegisterRead)),
            history_hooks: Slot::new(Arc::new(NoHistoryHooks)),
            history_cache: Slot::new(Arc::new(NoHistoryCache)),
            ops_control: Slot::new(Arc::new(NoOpsControl)),
            portal_compact_status: Slot::new(Arc::new(NoPortalCompactStatus)),
            history_summary: Slot::new(Arc::new(NoHistorySummaryRead)),
            telemetry_query: Slot::new(Arc::new(NoTelemetryQuery)),
            planning_battery: Slot::new(Arc::new(NoPlanningBattery)),
            ui_nonce: crate::ui_nonce::UiNonce::default(),
            feed_in_limit: Slot::new(Arc::new(NoFeedInLimitHooks)),
            dv_feed_in_limit: Slot::new(Arc::new(NoDvFeedInLimit)),
            poll_cycle: SlotList::default(),
            ctrl_view: Slot::new(Arc::new(NoCtrlView)),
            peak_store: Slot::new(Arc::new(NoPeakStore)),
            eos_config_sync: Slot::new(Arc::new(NoEosConfigSync)),
            mqtt_hub: Slot::new(Arc::new(NoMqttHub)),
            mqtt_transport: Slot::new(Arc::new(NoMqttTransport)),
            mqtt_tunnel: Slot::new(Arc::new(NoMqttTunnel)),
            evcc_bridge: Slot::new(Arc::new(NoEvccBridge)),
            grid_takt: Slot::new(Arc::new(NoGridTakt)),
            slot_store: Slot::new(Arc::new(NoSlotStore)),
            vrm_site: Slot::new(Arc::new(NoVrmSiteResolver)),
            alert_push: Slot::new(Arc::new(NoAlertPush)),
            request_tracker: Slot::new(Arc::new(NoRequestTracker)),
            crosscheck_wire: Slot::new(Arc::new(NoCrossCheckWire)),
            vehicle_view: Slot::new(Arc::new(NoVehicleView)),
            eos_solution: Slot::new(Arc::new(NoEosSolutionView)),
            p14a_view: Slot::new(Arc::new(NoP14aView)),
            charger_adapters: Slot::new(Arc::new(NoChargerAdapters)),
            halt_release: crate::halt_release::HaltReleaseLatch::default(),
            integrations_status: Slot::new(Arc::new(NoIntegrationsStatus)),
            integration_health: Slot::new(Arc::new(NoIntegrationHealthSink)),
            forecast_age: Slot::new(Arc::new(NoForecastAgeSink)),
            poll_metrics: Slot::new(Arc::new(NoPollMetricsSink)),
            serve_info: ServeInfo::default(),
            victron_gx: Slot::new(Arc::new(NoVictronGxUnits)),
            price_outlook: Slot::new(Arc::new(NoPriceOutlook)),
            appliances: Slot::new(Arc::new(NoApplianceInput)),
            grid_storage: Slot::new(Arc::new(NoGridStorageSeries)),
            modbus_listen: SlotList::default(),
            modbus_listen_view: Slot::new(Arc::new(NoModbusListenView)),
            heater_halt: Slot::new(Arc::new(NoHeaterHalt)),
            grid_halt: Slot::new(Arc::new(NoGridHalt)),
            device_bridge: Slot::new(Arc::new(NoDeviceBridge)),
            device_service: Slot::new(Arc::new(NoDeviceServiceView)),
            device_bridge_io: Slot::new(Arc::new(NoDeviceBridgeIo)),
            pvnode_backfill: Slot::new(Arc::new(NoPvnodeBackfill)),
            inverter_curve: Slot::new(Arc::new(NoInverterCurve)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn leer_ports_antworten_ohne_panik() {
        let p = Ports::default();
        assert!(p.telemetry.get().snapshot().values.is_empty());
        assert!(!p.battery.get().supports("deye-hp3"));
        assert_eq!(p.eos.get().version().await, Err(PortError::NotYet("EosEngine (P01)")));
        assert!(p.prices.get().slots(0, i64::MAX).is_empty());
        assert_eq!(p.grid.get().limits(), GridLimits::default());
        assert!(p.wallbox.get().set_limit("wb1", Some(4200.0), "test").await.is_err());
        // Ersetzen zur Laufzeit
        struct Fixed;
        impl GridConstraints for Fixed {
            fn limits(&self) -> GridLimits {
                GridLimits { import_max_w: Some(28_000.0), ..GridLimits::default() }
            }
        }
        p.grid.install(Arc::new(Fixed));
        assert_eq!(p.grid.get().limits().import_max_w, Some(28_000.0));
        // Neue Ports: leer, ohne Panik.
        assert_eq!(p.control_state.get().flags(), ControlFlags::default());
        assert!(p.config_saved.all().is_empty());
        assert!(p.schedule_rules.get().manual_rules().await.is_none());
        assert!(p.market_values.get().applicable_value_status().is_null());
        assert_eq!(p.price_store.get().list_price_slots("a", "b", 900).await, Err(PortError::NotYet("PriceStore (P11)")));
        assert!(p.market_value_store.get().list_solar_market_values_for_year(2026).await.is_none());
        let req = RegisterReadRequest { target: None, fc: 3, address: 0, quantity: 1, unit_id: None, timeout_ms: None };
        assert_eq!(p.register_read.get().read(req).await, Err(PortError::NotYet("RegisterRead (P05)")));
        assert!(p.history_hooks.get().raw_consumers_ready());
        assert!(!p.history_cache.get().available());
        assert!(p.ops_control.get().error_ack_id().is_none());
        assert!(p.planning_battery.get().planning_battery().is_none());
        assert_eq!(
            p.telemetry_query.get().query_series(&["soc".into()], "a", "b", None, None).await,
            Err(PortError::NotYet("TelemetryQuery (P11)"))
        );
        // Leer, ohne Panik, Node-Vorgaben ohne Dienst.
        assert!(p.ctrl_view.get().get("p14aBatteryWantW").is_none());
        assert!(!p.wallbox.get().has_evcc_bridge());
        assert!(p.wallbox.get().grid_cap_bound_w().is_none());
        assert!(p.wallbox.get().limits_changed().await.is_ok());
        assert!(p.eebus.get().consumption_devices().is_empty());
        assert!(p.eebus.get().grid_limit_known());
        assert!(p.grid_hooks.get().eos_threshold_tick(None).is_null());
        assert!(p.grid_hooks.get().peak_shaving_eos_target_w(&serde_json::json!({})).is_none());
        assert!(p.soc_hooks.get().planning_cfg(&serde_json::json!({})).is_none());
        // Vorgaben ohne Anbieter.
        assert!(p.feed_in_limit.get().effective_limit_w().is_none());
        assert_eq!(p.feed_in_limit.get().limit_sources(), serde_json::json!({}));
        assert!(p.integrations_status.get().payload().is_none());
        assert_eq!(p.serve_info.http_port(), None);
        p.serve_info.clone().set_http_port(0);
        assert_eq!(p.serve_info.http_port(), Some(0), "Klon teilt den Wert, Port 0 ist gesetzt");
        // Vorgaben = Node ohne Ausblick/Geräte/Netzspeicher.
        assert!(p.price_outlook.get().current(0.0).await.is_none());
        assert_eq!(p.price_outlook.get().fill_price_slots(&[], &serde_json::Value::Null, 0.0, 0.0)["reason"], "no_outlook");
        // Vorgaben ohne Dienst.
        assert!(p.price_outlook.get().horizon_outlook_end_ms(None, 0.0).is_none());
        assert_eq!(p.evcc_bridge.get().apply().await["error"], "evcc_bridge_unavailable");
        // Ohne Brücke keine Override-Ladung, ohne Regler kein Heizstab-Status.
        assert!(p.evcc_bridge.get().get_override().is_null());
        assert!(p.heater_halt.get().status().is_none());
        assert!(p.appliances.get().appliance_deadlines(&serde_json::json!({}), &serde_json::json!({}), 0.0).is_empty());
        assert!(p.appliances.get().reserve_heater_load(&serde_json::json!({}), &serde_json::json!({})).is_none());
        assert!(p.grid_storage.get().grid_storage_series(&serde_json::json!({}), &[], 0.0).is_none());
        assert!(p.market_values.get().weighted_applicable_value_ct(2026, &serde_json::json!({})).await.is_none());
        // Vorgaben = Node ohne Mehr-GX.
        assert!(p.grid_hooks.get().floor_hold(&serde_json::json!({}), &serde_json::json!({}), &serde_json::json!({})).is_none());
        assert!(!p.grid_hooks.get().floor_stop_restore(0.0));
        // P18-2: Vorgaben = EEBUS nicht verfügbar, kein GX-Scan.
        assert!(p.eebus.get().device_info("ski").is_none());
        assert_eq!(p.eebus.get().set_ems_limit("ski", Some(1.0)).await["error"], serde_json::json!("eebus not running"));
        assert_eq!(p.eebus.get().set_ev_current_limits("ski", None).await["ok"], serde_json::json!(false));
        assert!(!p.eebus.get().has_ev_limits() && p.eebus.get().ev_min_current_a("ski").is_none());
        assert_eq!(p.eebus.get().emergency_stop().await["skipped"], serde_json::json!("not_running"));
        assert_eq!(p.eebus.get().resume_after_emergency_stop()["skipped"], serde_json::json!("not_running"));
        assert!(p.eebus.get().ctrl_values().is_empty() && p.eebus.get().status().is_null());
        assert_eq!(p.eebus.get().summary(), serde_json::json!({ "enabled": false }));
        assert!(p.victron_gx.get().find_unit("evcharger").is_none());
        // Vorgaben = Node ohne Sungrow und ohne zweite GX.
        assert_eq!(p.grid_hooks.get().planning_soc_pct(&serde_json::json!({"soc": 42})), Some(serde_json::json!(42)));
        assert_eq!(p.grid_hooks.get().planning_min_soc_pct(12.0), 12.0);
        assert_eq!(p.soc_hooks.get().planning_min_soc_pct(12.0), 12.0);
        assert!(!p.peak_store.get().available());
        assert_eq!(p.peak_store.get().grid_import_peak(serde_json::json!({})).await, Err("no_database".to_string()));
        assert!(!p.eos_config_sync.get().available());
        assert!(!p.telemetry_query.get().available());
        assert!(p.telemetry_query.get().iterate_series_buckets(&["soc".into()], "a", "b", 60).is_none());
        assert!(!p.mqtt_hub.get().connected());
        assert_eq!(p.mqtt_hub.get().subscribe("a/#", Arc::new(|_, _, _| {})), 0);
        assert_eq!(p.mqtt_hub.get().action("connect").await["ok"], serde_json::json!(false));
        assert_eq!(p.mqtt_transport.get().read_point("soc").await, Err(PortError::NotYet("MqttTransportPort (P05)")));
        assert!(matches!(p.mqtt_transport.get().publish("W/x", vec![], 0).await, Err((false, _))));
        assert!(!p.evcc_bridge.get().available());
        assert!(!p.crosscheck_wire.get().available());
        assert!(p.crosscheck_wire.get().conn(&serde_json::json!({"updateChannel": "dev"})).is_none());
        assert!(p.register_read.get().drop_connections().is_none());
        assert!(p.evcc_bridge.get().emergency_stop().await.is_null());
        assert!(p.evcc_bridge.get().status().is_null());
        assert!(p.eos_config_sync.get().sync_ev().await.is_null());
        assert!(!p.ev_plan.get().available());
        assert!(p.ev_plan.get().registration(&serde_json::json!({}), true, None, 0.0).is_null());
        assert!(p.vehicle_view.get().main_wallbox_state().is_none());
        assert!(p.eos_solution.get().latest_solution().await.is_none());
        assert!(p.p14a_view.get().limits_known());
        assert!(p.charger_adapters.get().get(&serde_json::json!({}), &serde_json::json!({"charger": "evcc"})).is_none());
        assert!(p.grid.get().cap_w("wallbox").is_none());
        assert!(!p.slot_store.get().available());
        assert_eq!(p.slot_store.get().list_actual_slots("pv_total_w", "a", "b").await, Err(PortError::NotYet("SlotStore (P11)")));
        assert_eq!(p.slot_store.get().write_forecast_points(&[]).await, Err(PortError::NotYet("SlotStore (P11)")));
        assert_eq!(p.vrm_site.get().resolve(&serde_json::json!(" 123456 "), "").await.as_deref(), Ok("123456"));
        assert_eq!(p.vrm_site.get().resolve(&serde_json::json!(4711), "").await.as_deref(), Ok("4711"));
        assert_eq!(p.vrm_site.get().resolve(&serde_json::json!(null), "t").await.map_err(|e| e.code), Err("missing".into()));
        assert_eq!(p.vrm_site.get().resolve(&serde_json::json!("a1b2c3d4e5f6"), "t").await.map_err(|e| e.code), Err("unavailable".into()));
        assert!(p.forecast.get().forecast_response().await.is_none());
        assert_eq!(p.forecast.get().version(), 0);
        p.alert_push.get().alert_push("down", "x", None);
        assert!(p.request_tracker.get().track("GET", "/", 0).is_none());
        let cmd: EvccModeCommand = Box::new(|_o| Box::pin(async { serde_json::json!({"ok": true}) }));
        assert_eq!(p.evcc_bridge.get().manual_mode("pv", None, cmd).await["error"], "evcc_bridge_unavailable");
        assert!(p.evcc_bridge.get().limits_changed().await.is_ok());
        // GridTakt leer: rührt den Kern nicht an.
        struct Kern(Vec<String>);
        #[async_trait::async_trait]
        impl KernTakt for Kern {
            async fn apply_control_target(&mut self, t: &str, _v: f64, _s: &str, _o: &serde_json::Value) -> serde_json::Value {
                self.0.push(t.into());
                serde_json::json!({"ok": true})
            }
            fn ctrl_get(&self, _k: &str) -> Option<serde_json::Value> {
                None
            }
            fn ctrl_set(&mut self, k: &str, _v: serde_json::Value) {
                self.0.push(k.into());
            }
            fn last_write(&self, _t: &str) -> Option<serde_json::Value> {
                None
            }
            fn forget_last_write(&mut self, t: &str) {
                self.0.push(t.into());
            }
            fn device_write_gate(&mut self, _cfg: &serde_json::Value) -> Option<String> {
                None
            }
        }
        let mut k = Kern(Vec::new());
        p.grid_takt.get().floor_handoff_maintain(&serde_json::json!({}), &mut k).await;
        p.grid_takt.get().after_setpoints(&serde_json::json!({}), &mut k).await;
        assert!(k.0.is_empty());
        let t = p.ui_nonce.issue();
        assert!(p.clone().ui_nonce.check(Some(&t)));
        // Vorgaben = Node ohne den Dienst.
        let fl = p.feed_in_limit.get();
        assert!(!fl.has_source_limit());
        assert_eq!(fl.set_source_limit("eebus_lpp", Some(4200.0)).await, Ok(()));
        assert!(!p.grid_hooks.get().p14a_update());
        assert!(p.grid_hooks.get().p14a_pmin_w().is_nan());
        assert!(p.heater_halt.get().emergency_stop().await.is_null());
        assert!(p.device_bridge.get().status().is_null());
        // Ohne Aktuator keine Paare (Kern meldet `null`).
        assert!(p.battery.get().emergency_stop().await.is_empty());
        // Ohne Store verworfen (kein Absturz, kein Warten).
        p.telemetry_sink.get().enqueue_rows(vec![serde_json::json!({"seriesKey": "tesla_soc", "value": 50})]);
        assert!(!p.pvnode_backfill.get().available() && p.pvnode_backfill.get().get_status().is_null());
        assert!(p.inverter_curve.get().get().is_none());
        assert!(p.modbus_listen_view.get().listen().is_null());
        assert!(p.device_bridge.get().emergency_stop().await.is_null());
        assert!(p.modbus_listen.all().is_empty());
    }
}

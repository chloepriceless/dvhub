//! `dvhub-core` – das Gerüst, an das alle Pakete von DVhub 1.1 andocken (BAUPLAN §3.1).
//!
//! Besitz: nur `dvhub` ändert diese Crate.
//!
//! | Baustein | Modul | Node-Vorlage (@84694cce) |
//! |---|---|---|
//! | Laufzeit-Kontext für jeden Dienst | [`Ctx`] | `server.js` `ctx` |
//! | Dienst-Vertrag, Startreihenfolge, geordnetes Herunterfahren | [`service`] | `server.js` Start + `gracefulShutdown` |
//! | Konfig mit Neuladen | [`config`] | `getCfg()`/`loadConfigFile` |
//! | Zustandsscheiben (je Scheibe genau EIN Schreiber) | [`state`] | `runtime-state.js`, `/api/status` |
//! | Befehle zwischen Diensten | [`bus`] | `runtime-commands.js`, `services/control-commands.js` |
//! | Schreibtor als Objekt | [`gate`] | `services/gate/*` (Rust: `dvhub-gate`) |
//! | HTTP-Routen-Vertrag, Antwort-Helfer, Einhängen | [`http`] | `routes-api.js` (Rahmen), `server-utils.js` |
//! | Ausgehende HTTP-Anfragen mit Filter | [`outbound`] | `services/outbound-fetch.js`, `host-address.js` |
//! | Ereignis-Protokoll (`pushLog`) | [`events`] | `server.js` `pushLog` |
//! | Log-Format | [`log`] | `services/log.js` |
//! | Schwere Anfragen in Reihe | [`heavy`] | `services/heavy-queue.js` |
//! | Wiederkehrende Aufgaben ohne Abbruch | [`safe`] | `services/safe-async.js` |
//! | Statische Oberfläche `public/` | [`statik`] | `routes-api.js` `serveStatic` |
//! | Fachliche Ports zwischen Paketen | [`ports`] | – |
//!
//! Uhr: [`Clock`] (Wanduhr `now_ms` für Zeitpunkte, `mono` für Abstände/Fristen/Frische, A11).

pub mod app_version;
pub mod bus;
pub mod config;
pub mod config_redaction;
pub mod control_snapshot;
pub mod durable;
pub mod events;
pub mod fetch;
pub mod gate;
pub mod halt_release;
pub mod heavy;
pub mod host_address;
pub mod http;
pub mod log;
pub mod mobile_automation;
pub mod outbound;
pub mod paths;
pub mod ports;
mod pro_page;
pub mod pv_cap;
pub mod safe;
pub mod service;
pub mod slot;
pub mod state;
pub mod statik;
pub mod support_audit;
pub mod time;
pub mod ui_nonce;
pub mod wurl;

use std::sync::Arc;

pub use bus::{Command, CommandBus, CommandError, CommandInbox, CommandOrigin, CommandReply};
pub use config::{ConfigHandle, SharedConfig};
pub use dvhub_types::disk;
pub use dvhub_types::{Clock, EpochMs, FakeClock, SystemClock};
pub use events::{Actor, EventLog, LogEntry, Severity};
pub use gate::{GateHandle, GatePort, LegacyFn, LegacyRun, LegacyTarget, LegacyWire, MqttPortPublisher, ReadOnlyGate};
pub use http::{AuthClass, Authorizer, Handler, PathMatch, RouteDef, RouteProvider, RouteTable};
pub use outbound::OutboundHttp;
pub use paths::Paths;
pub use ports::{Db, PortError, Ports};
pub use service::{Phase, Service, ShutdownSignal, StopStage, Supervisor};
pub use slot::{Slot, SlotList};
pub use state::{Slice, SliceWriter, StateHub};

/// Fehler „noch nicht portiert“ – Platzhalter des Gerüsts liefern ihn statt `todo!()` (BAUPLAN §3.1).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("noch nicht portiert: {0}")]
pub struct NotYet(pub &'static str);

/// Laufzeit-Kontext, den jeder Dienst und jeder HTTP-Handler bekommt (BAUPLAN §3.1).
///
/// Billig zu klonen (nur `Arc`s/Kanäle). Abweichung vom Entwurf: `db` ist ein Port ([`Db`] = `Arc<dyn DbPort>`)
/// statt des konkreten Typs aus `dvhub-store` – sonst hingen `dvhub-core` und `dvhub-store` im Kreis voneinander ab.
/// `dvhub-store` liefert die Umsetzung. Neu gegenüber dem Entwurf: [`Ctx::events`] (Node `pushLog`), [`Ctx::ports`] (die
/// fachlichen Ports, je Port ein [`Slot`]) und [`Ctx::shutdown`] (Ende-Signal für eigene Schleifen).
#[derive(Clone)]
pub struct Ctx {
    /// Konfig (`config.json`), Neuladen über [`ConfigHandle::publish`].
    pub config: ConfigHandle,
    /// Zustandsscheiben (`/api/status`), je Scheibe genau ein Schreiber.
    pub state: StateHub,
    /// Befehle zwischen Diensten (mpsc + Antwortkanal).
    pub bus: CommandBus,
    /// Das Schreibtor – der einzige Weg, ein Gerät zu verändern (A12).
    pub gate: GateHandle,
    /// Datenbank; `None`, wenn Telemetrie aus ist oder die DB (noch) nicht erreichbar ist.
    pub db: Option<Db>,
    /// Ausgehende HTTP-Anfragen (Internet gefiltert, Heimnetz für Geräte).
    pub http: OutboundHttp,
    pub clock: Arc<dyn Clock>,
    pub paths: Paths,
    /// Benachrichtigungen (`dvhub-ops`).
    pub notify: Arc<dyn ports::Notifier>,
    /// Lizenz-Sicht (`dvhub-ops`).
    pub license: Arc<dyn ports::LicenseView>,
    /// Ereignis-Protokoll (Node `pushLog`).
    pub events: EventLog,
    /// Fachliche Ports zwischen den Paketen.
    pub ports: Ports,
    /// Wird beim Herunterfahren gesetzt; eigene Schleifen enden darauf.
    pub shutdown: ShutdownSignal,
}

impl Ctx {
    /// Kontext für Tests und Werkzeuge: Leer-Ports, Nur-Lese-Tor, keine DB, gestellte Uhr möglich.
    pub fn for_tests(config: dvhub_config::LoadedConfig, clock: Arc<dyn Clock>, paths: Paths) -> Self {
        Self {
            config: ConfigHandle::new(config),
            state: StateHub::new(),
            bus: CommandBus::new(),
            gate: Arc::new(ReadOnlyGate::new("tests")),
            db: None,
            http: OutboundHttp::new(outbound::OutboundOptions::default()),
            clock,
            paths,
            notify: Arc::new(ports::NoNotifier),
            license: Arc::new(ports::NoLicense),
            events: EventLog::new(events::DEFAULT_CAPACITY),
            ports: Ports::default(),
            shutdown: ShutdownSignal::new(),
        }
    }
}

/// Leere, gültige Konfig ohne Datei (für Tests und Werkzeuge).
pub fn empty_config(path: impl Into<std::path::PathBuf>) -> dvhub_config::LoadedConfig {
    dvhub_config::LoadedConfig {
        path: path.into(),
        exists: false,
        valid: true,
        parse_error: None,
        parse_error_kind: None,
        needs_setup: true,
        broken: false,
        broken_copy_path: None,
        manufacturer: "victron".into(),
        raw_config: serde_json::json!({}),
        persisted_config: serde_json::json!({}),
        effective_config: serde_json::json!({}),
        warnings: Vec::new(),
        violations: Vec::new(),
        manufacturer_profile: None,
        manufacturer_profile_path: None,
        manufacturer_profile_error: None,
        profile_report: None,
    }
}

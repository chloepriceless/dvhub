//! Zustandsscheiben ([`Slice`]) und der [`StateHub`] (BAUPLAN §3.1).
//!
//! Eine Scheibe ist ein Schlüssel des Node-Status (`GET /api/status` an 84694cce, Liste mit Besitzer in
//! `schema/status-slices.json`, daraus ist dieses Enum erzeugt). **Je Scheibe genau EIN Schreiber**: wer schreibt,
//! holt sich einmal beim Start einen [`SliceWriter`] ([`StateHub::writer`]); ein zweiter Versuch scheitert. Lesen
//! darf jeder ([`StateHub::get`], [`StateHub::subscribe`], [`StateHub::status_map`]).
//!
//! Werte sind JSON in Node-Form – `/api/status` setzt sie nur noch zusammen (`dvhub-api`). Ausnahme `systemWarnings`: alle
//! Pakete melden über [`StateHub::warn`]/[`StateHub::clear_warning`], die Scheibe hält `dvhub-api`.
//!
//! Test: `scheiben_passen_zum_schema` prüft Enum und `schema/status-slices.json` gegeneinander.

use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// Schlüssel einer Zustandsscheibe (Reihenfolge wie die Node-Antwort, danach die internen Scheiben).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Slice {
    /// Serverzeit der Antwort (berechnet, keine Scheibe im engeren Sinn) – Schreiber `dvhub-api`.
    Now,
    /// cfg.schedule.timezone – Schreiber `dvhub-api`.
    TimeZone,
    /// DV-Steuerwert 0/1 – Schreiber `dvhub-iface`.
    DvControlValue,
    /// DC-Einspeise-Modus – Schreiber `dvhub-kern`.
    DcExportMode,
    /// DV-Register – Schreiber `dvhub-iface`.
    DvRegs,
    /// Steuerzustand (forcedOff, Not-Halt-Felder, dvControl) – Schreiber `dvhub-kern`.
    Ctrl,
    /// DV-Keepalive (modbusLastQuery, appPulse) – Schreiber `dvhub-iface`.
    Keepalive,
    /// Zähler – Schreiber `dvhub-read`.
    Meter,
    /// Wechselrichter/Akku/PV (Victron und Herstellerprofile) – Schreiber `dvhub-read`.
    Victron,
    /// Zähler-Scan – Schreiber `dvhub-read`.
    Scan,
    /// Zeitplan, aktive Regeln, letzter Write – Schreiber `dvhub-kern`.
    Schedule,
    /// Tageskosten aus Live-Werten und Preisen – Schreiber `dvhub-history`.
    Costs,
    /// Nutzerpreise (validFrom, §14a Modul 3) – Schreiber `dvhub-prices`.
    UserEnergyPricing,
    /// Day-Ahead-Preise + jetzt/nächste – Schreiber `dvhub-prices`.
    Epex,
    /// EEBUS-Zusammenfassung – Schreiber `dvhub-iface`.
    Eebus,
    /// §14a-Dienst – Schreiber `dvhub-grid`.
    P14a,
    /// Peak Shaving RLM – Schreiber `dvhub-grid`.
    PeakShaving,
    /// Netzanschluss-Wächter – Schreiber `dvhub-grid`.
    GridConnection,
    /// Energiebilanz Akku – Schreiber `dvhub-read`.
    EnergyBalance,
    /// Netzstrom im Akku – Schreiber `dvhub-grid`.
    GridShare,
    /// Uhrprüfung – Schreiber `dvhub-ops`.
    Clock,
    /// Lizenz-Bindungshinweis – Schreiber `dvhub-ops`.
    LicenseBinding,
    /// Heizstab: Reservierung, Energie heute – Schreiber `dvhub-devices`.
    Heater,
    /// Datenbank/Telemetrie + historyImport (`dvhub-history` liefert historyImport zu) – Schreiber `dvhub-store`.
    Telemetry,
    /// Prognose-Zustand – Schreiber `dvhub-forecast`.
    Forecast,
    /// Laufzeit-Meta (ready, mode …) – Schreiber `dvhub-api`.
    Runtime,
    /// Konfig-Meta (configMetaPayload) – Schreiber `dvhub-api`.
    Setup,
    /// Fern-Support (liteStatus) – Schreiber `dvhub-ops`.
    SupportTunnel,
    /// Not-Halt (aktiv, Grund, ausgesetzt) – Schreiber `dvhub-kern`.
    EmergencyStop,
    /// Zweite Victron-GX – Schreiber `dvhub-grid`.
    MultiGx,
    /// Zweiter Sungrow-WR (Slave-Zusammenfassung) – Schreiber `dvhub-sungrow`.
    SungrowSecond,
    /// Sungrow-EMS Master – Schreiber `dvhub-sungrow`.
    SungrowEms,
    /// Sungrow-EMS Slave – Schreiber `dvhub-sungrow`.
    SungrowEmsSlave,
    /// Akku-Aktuatoren der 11 Hersteller – Schreiber `dvhub-actuators`.
    BatteryActuators,
    /// M14b Tagesbudget dvControl-Sequenz – Schreiber `dvhub-sungrow`.
    DvSeqBudget,
    /// Victron-Gerätealarme – Schreiber `dvhub-read`.
    VictronAlarms,
    /// Einfrier-Wächter – Schreiber `dvhub-watch`.
    TelemetryFreeze,
    /// Netzspannung L1–L3 + Frequenz – Schreiber `dvhub-read`.
    GridVoltage,
    /// Systemhinweise (Sammelscheibe: alle Pakete melden über StateHub::warn, `dvhub-api` liefert aus) – Schreiber `dvhub-api`.
    SystemWarnings,
    /// Kennungsprobe des Herstellerprofils – Schreiber `dvhub-read`.
    IdentityProbe,
    /// Kreuzprüfung MQTT/Modbus – Schreiber `dvhub-watch`.
    TelemetrySourceMismatch,
    /// Tag/Nacht (Sonnenzeiten) – Schreiber `dvhub-forecast`.
    IsDay,
    /// Optimierer: Lauf, Plan, Freigabe, Reserve (Node state.optimizer, /api/optimizer/status, eosRun im Runtime-Snapshot) – Schreiber `dvhub-optimizer` (intern, kein eigener /api/status-Schlüssel).
    Optimizer,
    /// E-Auto-Planung (/api/ev) – Schreiber `dvhub-ev` (intern, kein eigener /api/status-Schlüssel).
    Ev,
    /// Wallboxen und Ladezustand – Schreiber `dvhub-devices` (intern, kein eigener /api/status-Schlüssel).
    Wallbox,
    /// Geräte (/api/devices) – Schreiber `dvhub-devices` (intern, kein eigener /api/status-Schlüssel).
    Devices,
    /// Preisreihe inkl. Prognose-Schwanz (eosPriceTail im Runtime-Snapshot) – Schreiber `dvhub-prices` (intern, kein eigener /api/status-Schlüssel).
    Prices,
    /// Speicherplatz/Profil (storage im Runtime-Snapshot, /api/storage/status) – Schreiber `dvhub-store` (intern, kein eigener /api/status-Schlüssel).
    Storage,
    /// Lizenzstatus (/api/license) – Schreiber `dvhub-ops` (intern, kein eigener /api/status-Schlüssel).
    License,
    /// Handy-App-Kopplung (/api/mobile-link/status) – Schreiber `dvhub-mobile` (intern, kein eigener /api/status-Schlüssel).
    Mobile,
    /// Abregelung (/api/curtailment/*) – Schreiber `dvhub-actuators` (intern, kein eigener /api/status-Schlüssel).
    Curtailment,
    /// Integrations-Gesundheit (/api/integrations/health) – Schreiber `dvhub-api` (intern, kein eigener /api/status-Schlüssel).
    IntegrationsHealth,
    /// VPN (vpn im Runtime-Snapshot) – Schreiber `dvhub-ops` (intern, kein eigener /api/status-Schlüssel).
    Vpn,
    /// Historie-Import (historyImport im Runtime-Snapshot, telemetry.historyImport im Status) – Schreiber `dvhub-history` (intern, kein eigener /api/status-Schlüssel).
    HistoryImport,
}

impl Slice {
    /// Alle Scheiben in Schema-Reihenfolge.
    pub const ALL: &'static [Slice] = &[
        Slice::Now,
        Slice::TimeZone,
        Slice::DvControlValue,
        Slice::DcExportMode,
        Slice::DvRegs,
        Slice::Ctrl,
        Slice::Keepalive,
        Slice::Meter,
        Slice::Victron,
        Slice::Scan,
        Slice::Schedule,
        Slice::Costs,
        Slice::UserEnergyPricing,
        Slice::Epex,
        Slice::Eebus,
        Slice::P14a,
        Slice::PeakShaving,
        Slice::GridConnection,
        Slice::EnergyBalance,
        Slice::GridShare,
        Slice::Clock,
        Slice::LicenseBinding,
        Slice::Heater,
        Slice::Telemetry,
        Slice::Forecast,
        Slice::Runtime,
        Slice::Setup,
        Slice::SupportTunnel,
        Slice::EmergencyStop,
        Slice::MultiGx,
        Slice::SungrowSecond,
        Slice::SungrowEms,
        Slice::SungrowEmsSlave,
        Slice::BatteryActuators,
        Slice::DvSeqBudget,
        Slice::VictronAlarms,
        Slice::TelemetryFreeze,
        Slice::GridVoltage,
        Slice::SystemWarnings,
        Slice::IdentityProbe,
        Slice::TelemetrySourceMismatch,
        Slice::IsDay,
        Slice::Optimizer,
        Slice::Ev,
        Slice::Wallbox,
        Slice::Devices,
        Slice::Prices,
        Slice::Storage,
        Slice::License,
        Slice::Mobile,
        Slice::Curtailment,
        Slice::IntegrationsHealth,
        Slice::Vpn,
        Slice::HistoryImport,
    ];

    /// Node-Schlüssel (`/api/status`).
    pub fn key(self) -> &'static str {
        match self {
            Slice::Now => "now",
            Slice::TimeZone => "timeZone",
            Slice::DvControlValue => "dvControlValue",
            Slice::DcExportMode => "dcExportMode",
            Slice::DvRegs => "dvRegs",
            Slice::Ctrl => "ctrl",
            Slice::Keepalive => "keepalive",
            Slice::Meter => "meter",
            Slice::Victron => "victron",
            Slice::Scan => "scan",
            Slice::Schedule => "schedule",
            Slice::Costs => "costs",
            Slice::UserEnergyPricing => "userEnergyPricing",
            Slice::Epex => "epex",
            Slice::Eebus => "eebus",
            Slice::P14a => "p14a",
            Slice::PeakShaving => "peakShaving",
            Slice::GridConnection => "gridConnection",
            Slice::EnergyBalance => "energyBalance",
            Slice::GridShare => "gridShare",
            Slice::Clock => "clock",
            Slice::LicenseBinding => "licenseBinding",
            Slice::Heater => "heater",
            Slice::Telemetry => "telemetry",
            Slice::Forecast => "forecast",
            Slice::Runtime => "runtime",
            Slice::Setup => "setup",
            Slice::SupportTunnel => "supportTunnel",
            Slice::EmergencyStop => "emergencyStop",
            Slice::MultiGx => "multiGx",
            Slice::SungrowSecond => "sungrowSecond",
            Slice::SungrowEms => "sungrowEms",
            Slice::SungrowEmsSlave => "sungrowEmsSlave",
            Slice::BatteryActuators => "batteryActuators",
            Slice::DvSeqBudget => "dvSeqBudget",
            Slice::VictronAlarms => "victronAlarms",
            Slice::TelemetryFreeze => "telemetryFreeze",
            Slice::GridVoltage => "gridVoltage",
            Slice::SystemWarnings => "systemWarnings",
            Slice::IdentityProbe => "identityProbe",
            Slice::TelemetrySourceMismatch => "telemetrySourceMismatch",
            Slice::IsDay => "isDay",
            Slice::Optimizer => "optimizer",
            Slice::Ev => "ev",
            Slice::Wallbox => "wallbox",
            Slice::Devices => "devices",
            Slice::Prices => "prices",
            Slice::Storage => "storage",
            Slice::License => "license",
            Slice::Mobile => "mobile",
            Slice::Curtailment => "curtailment",
            Slice::IntegrationsHealth => "integrationsHealth",
            Slice::Vpn => "vpn",
            Slice::HistoryImport => "historyImport",
        }
    }

    /// Paket, das die Scheibe schreibt.
    pub fn owner(self) -> &'static str {
        match self {
            Slice::Now => "P15",
            Slice::TimeZone => "P15",
            Slice::DvControlValue => "P18",
            Slice::DcExportMode => "P02",
            Slice::DvRegs => "P18",
            Slice::Ctrl => "P02",
            Slice::Keepalive => "P18",
            Slice::Meter => "P05",
            Slice::Victron => "P05",
            Slice::Scan => "P05",
            Slice::Schedule => "P02",
            Slice::Costs => "P12",
            Slice::UserEnergyPricing => "P14",
            Slice::Epex => "P14",
            Slice::Eebus => "P18",
            Slice::P14a => "P04",
            Slice::PeakShaving => "P04",
            Slice::GridConnection => "P04",
            Slice::EnergyBalance => "P05",
            Slice::GridShare => "P04",
            Slice::Clock => "P16",
            Slice::LicenseBinding => "P16",
            Slice::Heater => "P08",
            Slice::Telemetry => "P11",
            Slice::Forecast => "P13",
            Slice::Runtime => "P15",
            Slice::Setup => "P15",
            Slice::SupportTunnel => "P16",
            Slice::EmergencyStop => "P02",
            Slice::MultiGx => "P04",
            Slice::SungrowSecond => "P05",
            Slice::SungrowEms => "P07",
            Slice::SungrowEmsSlave => "P07",
            Slice::BatteryActuators => "P06",
            Slice::DvSeqBudget => "P07",
            Slice::VictronAlarms => "P05",
            Slice::TelemetryFreeze => "P03",
            Slice::GridVoltage => "P05",
            Slice::SystemWarnings => "P15",
            Slice::IdentityProbe => "P05",
            Slice::TelemetrySourceMismatch => "P03",
            Slice::IsDay => "P13",
            Slice::Optimizer => "P09",
            Slice::Ev => "P10",
            Slice::Wallbox => "P08",
            Slice::Devices => "P08",
            Slice::Prices => "P14",
            Slice::Storage => "P11",
            Slice::License => "P16",
            Slice::Mobile => "P17",
            Slice::Curtailment => "P06",
            Slice::IntegrationsHealth => "P15",
            Slice::Vpn => "P16",
            Slice::HistoryImport => "P12",
        }
    }

    /// Eigener Schlüssel in `/api/status`.
    pub fn in_status(self) -> bool {
        matches!(
            self,
            Slice::Now
                | Slice::TimeZone
                | Slice::DvControlValue
                | Slice::DcExportMode
                | Slice::DvRegs
                | Slice::Ctrl
                | Slice::Keepalive
                | Slice::Meter
                | Slice::Victron
                | Slice::Scan
                | Slice::Schedule
                | Slice::Costs
                | Slice::UserEnergyPricing
                | Slice::Epex
                | Slice::Eebus
                | Slice::P14a
                | Slice::PeakShaving
                | Slice::GridConnection
                | Slice::EnergyBalance
                | Slice::GridShare
                | Slice::Clock
                | Slice::LicenseBinding
                | Slice::Heater
                | Slice::Telemetry
                | Slice::Forecast
                | Slice::Runtime
                | Slice::Setup
                | Slice::SupportTunnel
                | Slice::EmergencyStop
                | Slice::MultiGx
                | Slice::SungrowSecond
                | Slice::SungrowEms
                | Slice::SungrowEmsSlave
                | Slice::BatteryActuators
                | Slice::DvSeqBudget
                | Slice::VictronAlarms
                | Slice::TelemetryFreeze
                | Slice::GridVoltage
                | Slice::SystemWarnings
                | Slice::IdentityProbe
                | Slice::TelemetrySourceMismatch
                | Slice::IsDay
        )
    }

    pub fn from_key(key: &str) -> Option<Slice> {
        Self::ALL.iter().copied().find(|s| s.key() == key)
    }
}

/// Fehler beim Holen eines Schreibers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Scheibe {0:?} hat schon einen Schreiber")]
pub struct AlreadyClaimed(pub Slice);

struct Entry {
    tx: watch::Sender<Arc<Value>>,
    claimed: std::sync::atomic::AtomicBool,
}

/// Ein Systemhinweis (Node `state.systemWarnings[]`: `{id, message, severity?}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub id: String,
    pub message: String,
    /// `true` = `severity: 'error'` (sonst ohne Feld, wie Node).
    pub error: bool,
}

/// Alle Zustandsscheiben.
#[derive(Clone)]
pub struct StateHub {
    entries: Arc<BTreeMap<Slice, Entry>>,
    warnings: Arc<Mutex<Vec<Warning>>>,
}

impl Default for StateHub {
    fn default() -> Self {
        Self::new()
    }
}

impl StateHub {
    /// Jede Scheibe beginnt mit `null` (wie ein Node-Dienst, der noch nicht gestartet ist).
    pub fn new() -> Self {
        let entries = Slice::ALL
            .iter()
            .map(|s| {
                let (tx, _rx) = watch::channel(Arc::new(Value::Null));
                (*s, Entry { tx, claimed: std::sync::atomic::AtomicBool::new(false) })
            })
            .collect();
        Self { entries: Arc::new(entries), warnings: Arc::new(Mutex::new(Vec::new())) }
    }

    fn entry(&self, s: Slice) -> &Entry {
        // Jede Scheibe steht seit `new` in der Tabelle.
        #[allow(clippy::expect_used)]
        self.entries.get(&s).expect("Scheibe angelegt")
    }

    /// Schreiber holen – genau einmal je Scheibe.
    pub fn writer(&self, s: Slice) -> Result<SliceWriter, AlreadyClaimed> {
        let e = self.entry(s);
        if e.claimed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(AlreadyClaimed(s));
        }
        Ok(SliceWriter { slice: s, tx: e.tx.clone() })
    }

    /// Aktueller Wert einer Scheibe.
    pub fn get(&self, s: Slice) -> Arc<Value> {
        Arc::clone(&self.entry(s).tx.borrow())
    }

    /// Änderungen einer Scheibe abonnieren.
    pub fn subscribe(&self, s: Slice) -> watch::Receiver<Arc<Value>> {
        self.entry(s).tx.subscribe()
    }

    /// Alle `/api/status`-Scheiben als Objekt in Node-Reihenfolge (ohne die internen). `systemWarnings` kommt aus
    /// den gemeldeten Hinweisen, solange `dvhub-api` die Scheibe nicht selbst schreibt.
    pub fn status_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        for s in Slice::ALL.iter().copied().filter(|s| s.in_status()) {
            let v = if s == Slice::SystemWarnings && self.get(s).is_null() { self.warnings_json() } else { (*self.get(s)).clone() };
            m.insert(s.key().to_string(), v);
        }
        m
    }

    /// Systemhinweis setzen oder ersetzen (gleiche `id` = ersetzen).
    pub fn warn(&self, id: &str, message: &str, error: bool) {
        let mut w = self.warnings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let item = Warning { id: id.to_string(), message: message.to_string(), error };
        match w.iter_mut().find(|x| x.id == id) {
            Some(x) => *x = item,
            None => w.push(item),
        }
    }

    /// Systemhinweis entfernen.
    pub fn clear_warning(&self, id: &str) {
        self.warnings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|x| x.id != id);
    }

    /// Hinweise in Node-Form (`[{id, message, severity?}]`).
    pub fn warnings_json(&self) -> Value {
        let w = self.warnings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Value::Array(
            w.iter()
                .map(|x| {
                    let mut o = Map::new();
                    o.insert("id".into(), x.id.clone().into());
                    o.insert("message".into(), x.message.clone().into());
                    if x.error {
                        o.insert("severity".into(), "error".into());
                    }
                    Value::Object(o)
                })
                .collect(),
        )
    }
}

/// Schreibrecht für genau eine Scheibe.
pub struct SliceWriter {
    slice: Slice,
    tx: watch::Sender<Arc<Value>>,
}

impl SliceWriter {
    pub fn slice(&self) -> Slice {
        self.slice
    }

    /// Neuen Wert veröffentlichen (alle Leser werden geweckt).
    pub fn set(&self, v: Value) {
        self.tx.send_replace(Arc::new(v));
    }

    /// Wert ändern (Lesen–Ändern–Schreiben ohne Fremdschreiber, weil es nur diesen einen Schreiber gibt).
    pub fn update(&self, f: impl FnOnce(&mut Value)) {
        let mut v = (**self.tx.borrow()).clone();
        f(&mut v);
        self.set(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn genau_ein_schreiber() {
        let hub = StateHub::new();
        let w = hub.writer(Slice::Meter).expect("erster");
        assert_eq!(hub.writer(Slice::Meter).err(), Some(AlreadyClaimed(Slice::Meter)));
        w.set(serde_json::json!({"ok": true}));
        assert_eq!(hub.get(Slice::Meter)["ok"], true);
        w.update(|v| v["grid_total_w"] = 5.into());
        assert_eq!(hub.get(Slice::Meter)["grid_total_w"], 5);
    }

    #[test]
    fn status_in_node_reihenfolge_mit_hinweisen() {
        let hub = StateHub::new();
        hub.warn("disk", "Speicher knapp", true);
        hub.warn("dv", "unbekannter DV-Befehl", false);
        hub.warn("disk", "Speicher sehr knapp", true);
        let m = hub.status_map();
        let keys: Vec<&String> = m.keys().collect();
        assert_eq!(keys.first().map(|s| s.as_str()), Some("now"));
        assert_eq!(keys.last().map(|s| s.as_str()), Some("isDay"));
        assert!(!m.contains_key("optimizer"), "interne Scheiben nicht im Status");
        assert_eq!(
            m["systemWarnings"],
            serde_json::json!([{"id": "disk", "message": "Speicher sehr knapp", "severity": "error"}, {"id": "dv", "message": "unbekannter DV-Befehl"}])
        );
        hub.clear_warning("disk");
        assert_eq!(hub.warnings_json().as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn scheiben_passen_zum_schema() {
        let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/status-slices.json")).expect("Schema");
        let v: Value = serde_json::from_str(&text).expect("JSON");
        let list = v["slices"].as_array().expect("slices");
        assert_eq!(list.len(), Slice::ALL.len(), "Enum und Schema gleich lang");
        for (s, e) in Slice::ALL.iter().zip(list) {
            assert_eq!(s.key(), e["key"], "Reihenfolge/Schlüssel");
            assert_eq!(s.owner(), e["owner"], "Besitzer {}", s.key());
            assert_eq!(s.in_status(), e["inStatus"], "inStatus {}", s.key());
            assert_eq!(Slice::from_key(s.key()), Some(*s));
        }
    }
}

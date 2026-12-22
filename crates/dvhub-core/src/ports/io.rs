//! Port [`RegisterRead`] (08.12.2026): rohes Modbus-Lesen (FC 3/4) für
//! Pakete, die nicht an `dvhub-io` hängen dürfen. `dvhub-read` hält den Transport und setzt ihn ein.
//!
//! Nur Lesen: Schreiben geht ausschließlich durchs Tor ([`crate::GatePort`]). Nutzer: `dvhub-actuators` (Akku-Aktuatoren), `dvhub-kern`
//! (Kern: Sichern vor der Sperre, Rücklesen, Deckel-Drift), `dvhub-read` (Register-Scan).

use super::{PortError, PortResult};
use async_trait::async_trait;

/// Fremdes Ziel (Register-Scan `/api/meter/scan`); `None` = das konfigurierte Gerät des Pollers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterTarget {
    pub host: String,
    pub port: u16,
}

/// Eine Leseanfrage (Node `deps.read({fc, address, quantity, unitId})` bzw. `scanTransport.mbRequest`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterReadRequest {
    /// `None` = Transport des konfigurierten Geräts. Bei `Some` prüft der Anbieter wie Node (RFC 1918/Loopback).
    pub target: Option<RegisterTarget>,
    /// Funktionscode: 3 (Holding) oder 4 (Input). Andere → `PortError::Rejected { code: "invalid_fc" }`.
    pub fc: u8,
    pub address: u16,
    /// 1–125 Register.
    pub quantity: u16,
    /// Unit-ID; `None` = die des Geräts.
    pub unit_id: Option<u8>,
    /// Zeitlimit; `None` = das des Transports.
    pub timeout_ms: Option<u64>,
}

/// Rohe Register lesen.
///
/// Fehler: Modbus-Fehler als `PortError::Other(<Node-Text>)` (`modbus exception 2 …`, Zeitüberschreitung wie der
/// Node-Transport), damit Nutzer die Ausnahmen wie Node erkennen (`isMissingRegisterError`, `dvhub-kern`).
#[async_trait]
pub trait RegisterRead: Send + Sync {
    async fn read(&self, req: RegisterReadRequest) -> PortResult<Vec<u16>>;
    /// MQTT: kann der Transport einen Punkt nach dem Write zurücklesen (Node `transport.readPointSince`)?
    fn supports_point_read(&self) -> bool {
        false
    }
    /// MQTT `readPointSince(point, sinceMs)` → Wert des Punkts, frühestens ab `since_ms` (Wanduhr) empfangen.
    async fn read_point_since(&self, _point: &str, _since_ms: i64) -> PortResult<f64> {
        Err(PortError::NotYet("RegisterRead (P05)"))
    }
    /// Node `transport.dropConnections()` (Einfrier-Wächter, `dvhub-watch`): die Sitzungen des Poll-Lese-Griffs verwerfen.
    /// `Some(n)` = n Sitzungen verworfen, `None` = kein Griff bzw. MQTT. Der Schreib-Client des
    /// Tors bleibt unberührt (A-P05-29).
    fn drop_connections(&self) -> Option<usize> {
        None
    }
}

/// Leer: kein Transport (`dvhub-read` noch nicht verdrahtet).
pub struct NoRegisterRead;

#[async_trait]
impl RegisterRead for NoRegisterRead {
    async fn read(&self, _req: RegisterReadRequest) -> PortResult<Vec<u16>> {
        Err(PortError::NotYet("RegisterRead (P05)"))
    }
}

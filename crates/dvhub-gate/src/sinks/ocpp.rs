//! OCPP-Senke: Ladestrom an eine Wallbox über DVhubs OCPP-Zentrale (OCPP 1.6J; Node `services/wallbox/ocpp.js`
//! `createOcppAdapter` @84694cce, Zentrale `ocpp-server.js`). In Node rufen die Wallbox-Regeln den Adapter direkt
//! auf; in Rust geht der Befehl durchs Tor (A12).
//!
//! Punkte:
//! * `chargeCurrentA`: Zahl > 0 → `SetChargingProfile` (TxDefaultProfile, Profil-ID 4711, Einheit A, Grenze
//!   `max(6, floor(A))`), steckt das Auto ohne laufenden Vorgang → danach `RemoteStartTransaction` (idTag `DVhub`);
//!   Zahl ≤ 0 → Profil mit 0 A (Stopp; der Vorgang bleibt offen, die Box pausiert).
//! * `chargeCurrentA` = `false` bzw. `release` = `true`: `ClearChargingProfile` (die Box lädt nach eigener
//!   Einstellung) – der Neutralwert im Not-Halt.
//!
//! Zustellung: kein Ladepunkt verbunden → `notSent`; Antwort `Accepted` → `acked`; andere Antwort (`Rejected`,
//! `NotSupported`) → `rejected`; Zeitüberschreitung/Verbindungsabbruch nach dem Senden → `unknown`.

use super::BoxFut;
use crate::{ReadBack, Sink, SinkError, WireOp};
use dvhub_record::write::EngValue;
use serde_json::{Value as J, json};
use std::sync::Arc;

/// Profil-ID der DVhub-Ladeprofile (Node `PROFILE_ID`).
pub const PROFILE_ID: u32 = 4711;
/// Steckzustände „Auto steckt“ (Node `PLUGGED`).
pub const PLUGGED: &[&str] = &["Preparing", "Charging", "SuspendedEV", "SuspendedEVSE", "Finishing"];

/// Antwort der Ladestation auf einen Aufruf (`CALLRESULT`), `status` falls vorhanden.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcppReply {
    pub status: Option<String>,
}

/// Fehler eines Aufrufs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OcppError {
    /// Zentrale aus oder Ladepunkt nicht verbunden – nichts gesendet.
    #[error("OCPP: Ladepunkt nicht verbunden")]
    NotConnected,
    /// `CALLERROR` der Station (z. B. `NotImplemented`) – nachgewiesen nicht ausgeführt.
    #[error("OCPP CALLERROR {0}")]
    CallError(String),
    /// Nach dem Senden keine Antwort (Zeitüberschreitung, Verbindung weg).
    #[error("{0}")]
    Other(String),
}

/// DVhubs OCPP-Zentrale, wie die Senke sie braucht (Umsetzung: P08).
pub trait OcppChannel: Send + Sync + 'static {
    fn call<'a>(&'a self, charge_point: &'a str, action: &'a str, payload: J) -> BoxFut<'a, Result<OcppReply, OcppError>>;
    /// Status des Connectors und ob ein Vorgang läuft (`None` = unbekannt).
    fn connector(&self, _charge_point: &str, _connector_id: u32) -> Option<(String, bool)> {
        None
    }
}

/// OCPP-Senke für einen Ladepunkt.
pub struct OcppSink {
    charge_point: String,
    connector_id: u32,
    channel: Arc<dyn OcppChannel>,
}

fn profile(connector_id: u32, limit_a: i64) -> J {
    json!({
        "connectorId": connector_id,
        "csChargingProfiles": {
            "chargingProfileId": PROFILE_ID,
            "stackLevel": 1,
            "chargingProfilePurpose": "TxDefaultProfile",
            "chargingProfileKind": "Relative",
            "chargingSchedule": { "chargingRateUnit": "A", "chargingSchedulePeriod": [{ "startPeriod": 0, "limit": limit_a }] },
        },
    })
}

impl OcppSink {
    pub fn new(charge_point: &str, connector_id: u32, channel: Arc<dyn OcppChannel>) -> Self {
        Self { charge_point: charge_point.to_string(), connector_id: connector_id.max(1), channel }
    }

    /// Erster Aufruf (Aktion, Nutzlast) für Punkt und Wert.
    pub fn call_for(&self, point: &str, v: &EngValue) -> Result<(&'static str, J), String> {
        match (point, v) {
            ("chargeCurrentA", EngValue::Number(a)) if a.is_finite() => {
                let limit = if *a <= 0.0 { 0 } else { (a.floor() as i64).max(6) };
                Ok(("SetChargingProfile", profile(self.connector_id, limit)))
            }
            // Neutralwert des Ladestroms (Not-Halt „als ob aus“: DVhubs Vorgabe zurücknehmen) = Profil löschen.
            ("chargeCurrentA", EngValue::Bool(false)) | ("release", EngValue::Bool(true)) => {
                Ok(("ClearChargingProfile", json!({ "id": PROFILE_ID })))
            }
            _ => Err(format!("kein OCPP-Befehl für {point}")),
        }
    }

    async fn call(&self, action: &str, payload: J) -> Result<(), SinkError> {
        match self.channel.call(&self.charge_point, action, payload).await {
            Ok(OcppReply { status: None }) => Ok(()),
            Ok(OcppReply { status: Some(s) }) if s == "Accepted" => Ok(()),
            Ok(OcppReply { status: Some(s) }) => Err(SinkError::Rejected(format!("OCPP {action}: {s}"))),
            Err(e @ OcppError::NotConnected) => Err(SinkError::NotSent(e.to_string())),
            Err(e @ OcppError::CallError(_)) => Err(SinkError::Rejected(e.to_string())),
            Err(e @ OcppError::Other(_)) => Err(SinkError::Unknown(e.to_string())),
        }
    }
}

impl Sink for OcppSink {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        let (action, payload) = self.call_for(&op.point, &op.value).map_err(SinkError::NotSent)?;
        let starting = action == "SetChargingProfile" && matches!(op.value, EngValue::Number(a) if a > 0.0);
        self.call(action, payload).await?;
        if starting
            && let Some((status, tx)) = self.channel.connector(&self.charge_point, self.connector_id)
            && PLUGGED.contains(&status.as_str())
            && !tx
        {
            // Teil derselben Absicht „laden mit A“ (Node charge): ein Fehler hier → unbestimmt, das Profil wirkt schon.
            self.call("RemoteStartTransaction", json!({ "connectorId": self.connector_id, "idTag": "DVhub" }))
                .await
                .map_err(|e| SinkError::Unknown(e.to_string()))?;
        }
        Ok(())
    }

    async fn read_back(&self, _device: &str, _point: &str) -> ReadBack {
        ReadBack::Unsupported
    }

    fn encode(&self, op: &mut WireOp) -> Result<(), String> {
        let (action, _) = self.call_for(&op.point, &op.value)?;
        op.wire.cmd = Some(action.to_string());
        Ok(())
    }
}

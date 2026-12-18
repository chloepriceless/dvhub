//! EEBUS-Senke: Gerätebefehle an den Go-Hilfsprozess (`dvhub/eebus/go`, eine JSON-Zeile je Befehl über stdin, Antwort
//! mit derselben `id` über stdout; Node `services/eebus/index.js` `send` @84694cce, Protokoll `eebus/go/PROTOKOLL.md`).
//! In Node gehen diese Befehle noch direkt an den Prozess (`rt1-direct-writes.json`); in Rust nur durchs Tor (A12).
//!
//! Gerätebefehle (Node `DEVICE_CONTROL_CMDS`): `device_limit` (LPC/LPP-Grenze an Wallbox/Wärmepumpe),
//! `ev_current_limits` (Ladestrom je Phase), `ohpcf` (Verdichterlauf). Die Not-Halt- und Lese-Modus-Sperre, die Node
//! in `send` als letzte Sperre hat, liegt in Rust im Tor davor (Vorprüfungen 1 und 3).
//!
//! Zustellung: Prozess läuft nicht / Zeile nicht geschrieben → `notSent`; Antwort `ok` → `acked`; Antwort mit Fehler
//! des Hilfsprozesses (`unknown device entity`, `unknown compressor entity`, `unknown command`) → `rejected`; jeder
//! andere Fehler und Zeitüberschreitung (Node `REQUEST_TIMEOUT_MS`) → `unknown`.

use super::BoxFut;
use crate::{ReadBack, Sink, SinkError, WireOp};
use dvhub_record::write::EngValue;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Antwort des Hilfsprozesses auf einen Befehl.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EebusReply {
    pub ok: bool,
    pub error: Option<String>,
}

/// Fehler des Kanals zum Hilfsprozess.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EebusError {
    /// Hilfsprozess läuft nicht oder stdin nicht beschreibbar (Node `eebus not running`).
    #[error("eebus not running")]
    NotRunning,
    /// Schreiben der Zeile gescheitert (Node `write failed`) – nichts beim Prozess angekommen.
    #[error("{0}")]
    WriteFailed(String),
    /// Keine Antwort in der Frist (Node `timeout`).
    #[error("timeout")]
    Timeout,
}

/// Kanal zum Go-Hilfsprozess (Umsetzung: P18). Der Kanal vergibt die `id` und wartet auf die Antwort.
pub trait EebusChannel: Send + Sync + 'static {
    fn send(&self, cmd: J) -> BoxFut<'_, Result<EebusReply, EebusError>>;
}

/// Befehl hinter einem Punkt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EebusCommand {
    /// `device_limit`: Zahl = Grenze in W (aktiv), `false` = Grenze aufheben (`active:false`, `w:0`).
    DeviceLimit { uc: String, entity: String, duration_s: i64 },
    /// `ev_current_limits`: Zahl = Ampere je Phase.
    EvCurrentLimits { ski: String, entity: Option<String>, uc: String, phases: usize },
    /// `ohpcf`: Text = Aktion (`schedule`, `stop`, `pause`, `resume`), Start sofort.
    Ohpcf { entity: String },
}

impl EebusCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::DeviceLimit { .. } => "device_limit",
            Self::EvCurrentLimits { .. } => "ev_current_limits",
            Self::Ohpcf { .. } => "ohpcf",
        }
    }

    /// Befehlszeile (ohne `id`) für einen Wert; `Err` = Wert passt nicht zum Befehl.
    pub fn line(&self, v: &EngValue) -> Result<J, String> {
        match (self, v) {
            (Self::DeviceLimit { uc, entity, duration_s }, EngValue::Number(w)) if w.is_finite() && *w >= 0.0 => Ok(
                json!({ "cmd": "device_limit", "uc": uc, "entity": entity, "w": w.round() as i64, "duration_s": duration_s, "active": true }),
            ),
            (Self::DeviceLimit { uc, entity, duration_s }, EngValue::Bool(false)) => {
                Ok(json!({ "cmd": "device_limit", "uc": uc, "entity": entity, "w": 0, "duration_s": duration_s, "active": false }))
            }
            (Self::EvCurrentLimits { ski, entity, uc, phases }, EngValue::Number(a)) if a.is_finite() && *a >= 0.0 => {
                let mut c = json!({ "cmd": "ev_current_limits", "ski": ski, "uc": uc, "amps": vec![*a; (*phases).max(1)] });
                if let Some(e) = entity {
                    c["entity"] = json!(e);
                }
                Ok(c)
            }
            (Self::Ohpcf { entity }, EngValue::Text(a)) if matches!(a.as_str(), "schedule" | "stop" | "pause" | "resume") => {
                Ok(json!({ "cmd": "ohpcf", "action": a, "entity": entity, "start_in_s": 0 }))
            }
            _ => Err(format!("Wert passt nicht zu {}", self.name())),
        }
    }
}

/// EEBUS-Senke für ein Gerät.
pub struct EebusSink {
    points: BTreeMap<String, EebusCommand>,
    channel: Arc<dyn EebusChannel>,
}

/// Fehlertexte des Hilfsprozesses, die eine nachgewiesene Nichtwirkung bedeuten (PROTOKOLL.md, Tabelle Befehle).
const REJECTING: &[&str] = &["unknown device entity", "unknown compressor entity", "unknown command"];

impl EebusSink {
    pub fn new(channel: Arc<dyn EebusChannel>) -> Self {
        Self { points: BTreeMap::new(), channel }
    }

    pub fn with_point(mut self, point: &str, cmd: EebusCommand) -> Self {
        self.points.insert(point.to_string(), cmd);
        self
    }

    fn command(&self, point: &str) -> Result<&EebusCommand, String> {
        self.points.get(point).ok_or_else(|| format!("kein EEBUS-Befehl für {point}"))
    }
}

impl Sink for EebusSink {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        let line = self.command(&op.point).and_then(|c| c.line(&op.value)).map_err(SinkError::NotSent)?;
        match self.channel.send(line).await {
            Ok(EebusReply { ok: true, .. }) => Ok(()),
            Ok(EebusReply { error, .. }) => {
                let e = error.unwrap_or_else(|| "eebus error".into());
                if REJECTING.contains(&e.as_str()) { Err(SinkError::Rejected(e)) } else { Err(SinkError::Unknown(e)) }
            }
            Err(e @ (EebusError::NotRunning | EebusError::WriteFailed(_))) => Err(SinkError::NotSent(e.to_string())),
            Err(e @ EebusError::Timeout) => Err(SinkError::Unknown(e.to_string())),
        }
    }

    async fn read_back(&self, _device: &str, _point: &str) -> ReadBack {
        ReadBack::Unsupported
    }

    fn encode(&self, op: &mut WireOp) -> Result<(), String> {
        let c = self.command(&op.point)?;
        c.line(&op.value)?;
        op.wire.cmd = Some(c.name().to_string());
        Ok(())
    }
}

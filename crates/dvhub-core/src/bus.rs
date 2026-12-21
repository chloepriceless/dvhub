//! [`CommandBus`] – Befehle zwischen Diensten (BAUPLAN §3.1: „mpsc + Antwortkanal“).
//!
//! Node ruft Dienste direkt (`ctx.optimizer.runNow()`, `runtime-commands.js` über IPC zum Runtime-Worker). In Rust
//! meldet jeder Dienst, der Befehle annimmt, ein Postfach unter seinem Namen an ([`CommandBus::register`]); andere
//! schicken ihm Befehle mit Antwort ([`CommandBus::call`]) oder ohne ([`CommandBus::send`]). Befehlsnamen und
//! Nutzlast bestimmt das empfangende Paket (in Node-Form, z. B. `control.write` mit `{target, value}`).

use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// Wer einen Befehl auslöst (für Protokoll und Rechte).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOrigin {
    /// HTTP-API (Leitstand, Skripte); `actor` = Kennung aus der Auth-Kette (IP/Sitzung), wie Node `actorContext`.
    Api { actor: String },
    /// Handy-App über das Relay.
    Mobile { device: String },
    /// MQTT-Befehls-Abo (`services/mqtt/command-subscriber.js`).
    Mqtt,
    /// DV-Schnittstelle (Modbus-Server, LUOX-DV).
    Dv,
    /// Ein anderer Dienst.
    Internal(&'static str),
}

/// Ein Befehl.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub name: String,
    pub payload: Value,
    pub origin: CommandOrigin,
}

impl Command {
    pub fn new(name: impl Into<String>, payload: Value, origin: CommandOrigin) -> Self {
        Self { name: name.into(), payload, origin }
    }
}

/// Fehler beim Zustellen oder Ausführen.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CommandError {
    #[error("kein Dienst „{0}“ angemeldet")]
    NoTarget(String),
    #[error("Dienst „{0}“ nimmt nichts mehr an")]
    Closed(String),
    #[error("Dienst „{0}“ antwortet nicht rechtzeitig")]
    Timeout(String),
    #[error("Dienst „{0}“ ist schon angemeldet")]
    AlreadyRegistered(String),
    #[error("unbekannter Befehl „{0}“")]
    UnknownCommand(String),
    /// Fachliche Ablehnung in Node-Form (`{ok:false, error}`): HTTP-Status + Fehlerkennung.
    #[error("abgelehnt ({status}): {error}")]
    Rejected { status: u16, error: String, detail: Option<Value> },
    #[error("noch nicht portiert: {0}")]
    NotYet(&'static str),
}

/// Antwort auf einen Befehl.
pub type CommandReply = Result<Value, CommandError>;

/// Ein Eintrag im Postfach.
#[derive(Debug)]
pub struct Envelope {
    pub cmd: Command,
    /// `None` bei [`CommandBus::send`] (keine Antwort erwartet).
    pub reply: Option<oneshot::Sender<CommandReply>>,
}

impl Envelope {
    /// Antworten (ohne Wirkung, wenn niemand wartet).
    pub fn respond(self, r: CommandReply) {
        if let Some(tx) = self.reply {
            let _ = tx.send(r);
        }
    }
}

/// Postfach eines Dienstes.
pub type CommandInbox = mpsc::Receiver<Envelope>;

/// Vorgabe-Frist für [`CommandBus::call`].
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Default)]
pub struct CommandBus {
    targets: Arc<Mutex<HashMap<String, mpsc::Sender<Envelope>>>>,
}

impl CommandBus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Postfach anmelden (einmal je Name). `capacity` = Puffer; ist er voll, wartet `call`/`send` (Rückstau).
    pub fn register(&self, target: &str, capacity: usize) -> Result<CommandInbox, CommandError> {
        let mut t = self.targets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if t.get(target).is_some_and(|tx| !tx.is_closed()) {
            return Err(CommandError::AlreadyRegistered(target.into()));
        }
        let (tx, rx) = mpsc::channel(capacity.max(1));
        t.insert(target.into(), tx);
        Ok(rx)
    }

    fn sender(&self, target: &str) -> Result<mpsc::Sender<Envelope>, CommandError> {
        let t = self.targets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        t.get(target).cloned().ok_or_else(|| CommandError::NoTarget(target.into()))
    }

    /// Befehl mit Antwort, höchstens `timeout` warten.
    pub async fn call(&self, target: &str, cmd: Command, timeout: Duration) -> CommandReply {
        let tx = self.sender(target)?;
        let (rtx, rrx) = oneshot::channel();
        let fut = async {
            tx.send(Envelope { cmd, reply: Some(rtx) }).await.map_err(|_| CommandError::Closed(target.into()))?;
            rrx.await.map_err(|_| CommandError::Closed(target.into()))?
        };
        tokio::time::timeout(timeout, fut).await.map_err(|_| CommandError::Timeout(target.into()))?
    }

    /// Befehl ohne Antwort (wartet nur, bis er im Postfach liegt).
    pub async fn send(&self, target: &str, cmd: Command) -> Result<(), CommandError> {
        let tx = self.sender(target)?;
        tx.send(Envelope { cmd, reply: None }).await.map_err(|_| CommandError::Closed(target.into()))
    }

    /// Angemeldete Dienste (für Diagnose).
    pub fn targets(&self) -> Vec<String> {
        let t = self.targets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut v: Vec<String> = t.iter().filter(|(_, tx)| !tx.is_closed()).map(|(k, _)| k.clone()).collect();
        v.sort();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn aufruf_mit_antwort_und_fehlerfaelle() {
        let bus = CommandBus::new();
        let mut inbox = bus.register("scheduler", 4).expect("anmelden");
        assert_eq!(bus.register("scheduler", 4).err(), Some(CommandError::AlreadyRegistered("scheduler".into())));
        tokio::spawn(async move {
            while let Some(env) = inbox.recv().await {
                let r = if env.cmd.name == "ping" {
                    Ok(serde_json::json!({"ok": true}))
                } else {
                    Err(CommandError::UnknownCommand(env.cmd.name.clone()))
                };
                env.respond(r);
            }
        });
        let ping = Command::new("ping", Value::Null, CommandOrigin::Internal("test"));
        assert_eq!(bus.call("scheduler", ping, DEFAULT_CALL_TIMEOUT).await, Ok(serde_json::json!({"ok": true})));
        let x = Command::new("x", Value::Null, CommandOrigin::Internal("test"));
        assert_eq!(bus.call("scheduler", x.clone(), DEFAULT_CALL_TIMEOUT).await, Err(CommandError::UnknownCommand("x".into())));
        assert_eq!(bus.call("fehlt", x, DEFAULT_CALL_TIMEOUT).await, Err(CommandError::NoTarget("fehlt".into())));
        assert_eq!(bus.targets(), vec!["scheduler".to_string()]);
    }

    #[tokio::test]
    async fn frist() {
        let bus = CommandBus::new();
        let _inbox = bus.register("stumm", 1).expect("anmelden");
        let c = Command::new("ping", Value::Null, CommandOrigin::Internal("test"));
        assert_eq!(bus.call("stumm", c, Duration::from_millis(20)).await, Err(CommandError::Timeout("stumm".into())));
    }
}

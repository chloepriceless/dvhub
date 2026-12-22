//! [`CommandBus`] – Befehle zwischen Diensten (BAUPLAN §3.1: „mpsc + Antwortkanal“).
//!
//! Node ruft Dienste direkt (`ctx.optimizer.runNow()`, `runtime-commands.js` über IPC zum Runtime-Worker). In Rust
//! meldet jeder Dienst, der Befehle annimmt, ein Postfach unter seinem Namen an ([`CommandBus::register`]); andere
//! schicken ihm Befehle mit Antwort ([`CommandBus::call`]) oder ohne ([`CommandBus::send`]). Befehlsnamen und
//! Nutzlast bestimmt das empfangende Paket (in Node-Form, z. B. `control.write` mit `{target, value}`).
//!
//! **Vorrang** ([`CommandBus::register_priority`], Not-Halt): ein Dienst kann einzelne Befehle vorziehen. Sie haben ein
//! eigenes, unbegrenztes Postfach, und vor jedem Warten läuft der Eingangshaken des Dienstes. Zugleich trägt jeder Befehl
//! an diesen Dienst die Marke von seinem Eintreffen ([`Envelope::stamp`]); liegt er vorher in einer anderen Reihe (MQTT),
//! gibt [`with_stamp`] die Marke von dort mit.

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
    /// Marke des Empfängers beim Eintreffen ([`Priority::stamp`]); 0 ohne Vorrang-Anmeldung.
    pub stamp: u64,
}

impl Envelope {
    /// Wartet niemand mehr auf die Antwort (Frist des Aufrufers abgelaufen)? Ohne Antwortkanal nie.
    pub fn abandoned(&self) -> bool {
        self.reply.as_ref().is_some_and(oneshot::Sender::is_closed)
    }

    /// Antworten (ohne Wirkung, wenn niemand wartet).
    pub fn respond(self, r: CommandReply) {
        if let Some(tx) = self.reply {
            let _ = tx.send(r);
        }
    }
}

/// Postfach eines Dienstes.
pub type CommandInbox = mpsc::Receiver<Envelope>;

/// Postfach der vorgezogenen Befehle.
pub type PriorityInbox = mpsc::UnboundedReceiver<Envelope>;

/// Vorrang eines Dienstes: welche Befehle er vorzieht und was bei ihrem Eintreffen sofort geschieht.
#[derive(Clone)]
pub struct Priority {
    /// Namen der vorgezogenen Befehle.
    pub names: &'static [&'static str],
    /// Läuft synchron beim Eintreffen, bevor der Befehl irgendwo wartet. Darf nicht blockieren.
    pub on_arrival: Arc<dyn Fn(&Command) + Send + Sync>,
    /// Marke für jeden Befehl an diesen Dienst, gelesen beim Eintreffen (bei vorgezogenen nach dem Haken).
    pub stamp: Arc<dyn Fn() -> u64 + Send + Sync>,
}

tokio::task_local! {
    static STAMP: u64;
}

/// `fut` ausführen; Befehle daraus tragen `stamp` statt der Marke beim Absenden. Für Befehle, die nach dem Empfang noch in
/// einer Reihe standen.
pub async fn with_stamp<F: std::future::Future>(stamp: u64, fut: F) -> F::Output {
    STAMP.scope(stamp, fut).await
}

/// Vorgabe-Frist für [`CommandBus::call`].
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Default)]
pub struct CommandBus {
    targets: Arc<Mutex<HashMap<String, mpsc::Sender<Envelope>>>>,
    priority: Arc<Mutex<HashMap<String, (Priority, mpsc::UnboundedSender<Envelope>)>>>,
}

/// Wohin ein Befehl geht.
enum Route {
    Queue(mpsc::Sender<Envelope>),
    Priority(mpsc::UnboundedSender<Envelope>),
}

impl Route {
    async fn deliver(self, target: &str, e: Envelope) -> Result<(), CommandError> {
        let sent = match self {
            Self::Queue(tx) => tx.send(e).await.is_ok(),
            Self::Priority(tx) => tx.send(e).is_ok(),
        };
        if sent { Ok(()) } else { Err(CommandError::Closed(target.into())) }
    }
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

    /// Vorrang für einzelne Befehle an `target` anmelden (einmal je Name); die übrigen gehen ins Postfach von
    /// [`Self::register`].
    pub fn register_priority(&self, target: &str, priority: Priority) -> Result<PriorityInbox, CommandError> {
        let mut t = self.priority.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if t.get(target).is_some_and(|(_, tx)| !tx.is_closed()) {
            return Err(CommandError::AlreadyRegistered(target.into()));
        }
        let (tx, rx) = mpsc::unbounded_channel();
        t.insert(target.into(), (priority, tx));
        Ok(rx)
    }

    /// Marke, die ein Befehl an `target` jetzt trüge (für [`with_stamp`]).
    pub fn stamp(&self, target: &str) -> u64 {
        let p = self.priority.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(target).map(|(p, _)| p.clone());
        p.map_or(0, |p| (p.stamp)())
    }

    /// Eintreffen eines Befehls, ohne zu warten: Haken, Marke, Ziel.
    fn arrive(&self, target: &str, cmd: &Command) -> Result<(Route, u64), CommandError> {
        let p = self.priority.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(target).cloned();
        let ahead = p.filter(|(p, _)| p.names.contains(&cmd.name.as_str()));
        if let Some((p, _)) = &ahead {
            (p.on_arrival)(cmd);
        }
        let stamp = STAMP.try_with(|s| *s).unwrap_or_else(|_| self.stamp(target));
        if let Some((_, tx)) = ahead {
            return Ok((Route::Priority(tx), stamp));
        }
        let t = self.targets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = t.get(target).cloned().ok_or_else(|| CommandError::NoTarget(target.into()))?;
        Ok((Route::Queue(tx), stamp))
    }

    /// Befehl mit Antwort, höchstens `timeout` warten.
    pub async fn call(&self, target: &str, cmd: Command, timeout: Duration) -> CommandReply {
        let (route, stamp) = self.arrive(target, &cmd)?;
        let (rtx, rrx) = oneshot::channel();
        let fut = async {
            route.deliver(target, Envelope { cmd, reply: Some(rtx), stamp }).await?;
            rrx.await.map_err(|_| CommandError::Closed(target.into()))?
        };
        tokio::time::timeout(timeout, fut).await.map_err(|_| CommandError::Timeout(target.into()))?
    }

    /// Befehl ohne Antwort (wartet nur, bis er im Postfach liegt).
    pub async fn send(&self, target: &str, cmd: Command) -> Result<(), CommandError> {
        let (route, stamp) = self.arrive(target, &cmd)?;
        route.deliver(target, Envelope { cmd, reply: None, stamp }).await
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

    /// Vorrang: der Haken läuft beim ersten Anstoß, auch wenn das gewöhnliche Postfach voll ist; andere Befehle tragen die
    /// Marke vom Eintreffen bzw. die mitgegebene.
    #[tokio::test]
    async fn vorrang_wartet_nicht_auf_das_postfach() {
        use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
        let bus = CommandBus::new();
        let mut inbox = bus.register("kern", 1).expect("anmelden");
        let n = Arc::new(AtomicU64::new(0));
        let (a, b) = (n.clone(), n.clone());
        let prio = Priority {
            names: &["stopp"],
            on_arrival: Arc::new(move |_| {
                a.fetch_add(1, SeqCst);
            }),
            stamp: Arc::new(move || b.load(SeqCst)),
        };
        let mut vorn = bus.register_priority("kern", prio.clone()).expect("anmelden");
        assert!(matches!(bus.register_priority("kern", prio), Err(CommandError::AlreadyRegistered(_))));
        let c = |n: &str| Command::new(n, Value::Null, CommandOrigin::Internal("test"));
        bus.send("kern", c("x")).await.expect("liegt im Postfach");
        {
            let mut stopp = Box::pin(bus.call("kern", c("stopp"), DEFAULT_CALL_TIMEOUT));
            assert!(std::future::Future::poll(stopp.as_mut(), &mut std::task::Context::from_waker(std::task::Waker::noop())).is_pending());
            assert_eq!(n.load(SeqCst), 1, "Haken beim ersten Anstoß");
        }
        let e = vorn.try_recv().expect("zugestellt");
        assert_eq!((e.cmd.name.as_str(), e.stamp, e.abandoned()), ("stopp", 1, true));
        assert_eq!(inbox.recv().await.expect("x").stamp, 0);
        with_stamp(0, bus.send("kern", c("alt"))).await.expect("senden");
        assert_eq!(inbox.recv().await.expect("alt").stamp, 0);
        bus.send("kern", c("neu")).await.expect("senden");
        assert_eq!(inbox.recv().await.expect("neu").stamp, 1);
    }

    #[tokio::test]
    async fn frist() {
        let bus = CommandBus::new();
        let _inbox = bus.register("stumm", 1).expect("anmelden");
        let c = Command::new("ping", Value::Null, CommandOrigin::Internal("test"));
        assert_eq!(bus.call("stumm", c, Duration::from_millis(20)).await, Err(CommandError::Timeout("stumm".into())));
    }
}

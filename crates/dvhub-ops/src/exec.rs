//! Ausführer für Systembefehle (Node `execFile`/`spawn` in `server.js`, `vpn-manager.js`, `support-tunnel.js`).
//!
//! Alles, was `dvhub-ops` an Programmen startet (systemctl, `dvhub-vpn`, Support-Helfer), geht über [`runner`]. Mit
//! `DVHUB_PRUEF_AUSFUEHRER=1` (Prüfstand, `dvhub-replay`-Bank) oder in Tests ist das der [`PruefAusfuehrer`]: er führt nichts
//! aus, merkt sich die Aufrufe und antwortet mit vorgegebenen Ergebnissen (Vorgabe: Erfolg, leere Ausgabe).

use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// Ergebnis (Node `{ stdout, stderr }`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOut {
    pub stdout: String,
    pub stderr: String,
}

/// Fehler (Node: `code` Exit-Code, `None` bei Zeitüberschreitung/Signal/Start-Fehler).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecErr {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub message: String,
}

#[async_trait]
pub trait Runner: Send + Sync {
    /// Programm laufen lassen und warten (mit Frist).
    async fn run(&self, cmd: &str, args: &[String], timeout_ms: u64) -> Result<ExecOut, ExecErr>;
}

/// Echte Prozesse (`tokio::process`, Abbruch bei Zeitüberschreitung, stdin zu).
pub struct RealRunner;

#[async_trait]
impl Runner for RealRunner {
    async fn run(&self, cmd: &str, args: &[String], timeout_ms: u64) -> Result<ExecOut, ExecErr> {
        let mut c = tokio::process::Command::new(cmd);
        c.args(args).kill_on_drop(true).stdin(std::process::Stdio::null());
        let line = std::iter::once(cmd.to_string()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
        let out = match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), c.output()).await {
            Err(_) => return Err(ExecErr { code: None, message: format!("Command failed: {line}\n"), ..ExecErr::default() }),
            Ok(Err(e)) => return Err(ExecErr { code: None, message: format!("spawn {cmd} {e}"), ..ExecErr::default() }),
            Ok(Ok(o)) => o,
        };
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if out.status.success() {
            Ok(ExecOut { stdout, stderr })
        } else {
            Err(ExecErr { code: out.status.code(), message: format!("Command failed: {line}\n{stderr}"), stdout, stderr })
        }
    }
}

/// Prüf-Ausführer: führt nichts aus. Aufrufe in [`PruefAusfuehrer::calls`], Antworten aus der Warteschlange.
#[derive(Default)]
pub struct PruefAusfuehrer {
    pub calls: Mutex<Vec<(String, Vec<String>)>>,
    pub answers: Mutex<VecDeque<Result<ExecOut, ExecErr>>>,
}

impl PruefAusfuehrer {
    pub fn push(&self, r: Result<ExecOut, ExecErr>) {
        self.answers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push_back(r);
    }
    pub fn calls(&self) -> Vec<(String, Vec<String>)> {
        self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

#[async_trait]
impl Runner for PruefAusfuehrer {
    async fn run(&self, cmd: &str, args: &[String], _timeout_ms: u64) -> Result<ExecOut, ExecErr> {
        self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((cmd.to_string(), args.to_vec()));
        self.answers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pop_front().unwrap_or(Ok(ExecOut::default()))
    }
}

fn slot() -> &'static RwLock<Arc<dyn Runner>> {
    static S: OnceLock<RwLock<Arc<dyn Runner>>> = OnceLock::new();
    S.get_or_init(|| {
        let r: Arc<dyn Runner> = if std::env::var("DVHUB_PRUEF_AUSFUEHRER").is_ok_and(|v| v == "1") {
            Arc::new(PruefAusfuehrer::default())
        } else {
            Arc::new(RealRunner)
        };
        RwLock::new(r)
    })
}

/// Der aktuelle Ausführer.
pub fn runner() -> Arc<dyn Runner> {
    slot().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Ausführer ersetzen (Tests, Prüfstand).
pub fn set_runner(r: Arc<dyn Runner>) {
    *slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = r;
}

/// Kurzform mit `&str`-Argumenten.
pub async fn run(cmd: &str, args: &[&str], timeout_ms: u64) -> Result<ExecOut, ExecErr> {
    let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    runner().run(cmd, &a, timeout_ms).await
}

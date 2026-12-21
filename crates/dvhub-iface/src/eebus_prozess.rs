//! Prozess-Schale des EEBUS-Dienstes: echte Zeitgeber und der echte Hilfsprozess `dvhub-eebus` auf tokio.
//!
//! Node nimmt dafür `setTimeout`/`setInterval`, `child_process.spawn` (stdio als Pipes, stdout/stderr als UTF-8),
//! `execFile(bin, ['--gen-cert', …], {timeout: 15 s})`, `fs.accessSync(p, X_OK)` und `os.hostname()`
//! (`services/eebus/index.js` 170–178, 334, 346, 358, 475–521). [`EebusProzess`] bietet genau diese Teile; eine
//! [`crate::eebus::EebusEnv`] des laufenden Kerns reicht sie durch und nimmt den Rest (Konfig, `state`, Protokoll,
//! §14a) aus dem Kern.
//!
//! Abweichungen (P18-11):
//! * Signale gehen über das Programm `kill` (keine Signal-Abhängigkeit, kein `unsafe`).
//! * Das Ende des Prozesses kommt erst, wenn stdout und stderr gelesen sind (höchstens 1 s Wartezeit). In Node kann
//!   `exit` vor den letzten `data`-Stücken kommen; hier gehen keine Antworten verloren.
//! * Der Kommando-Spawn (`spawn` und `--gen-cert`) wird bei ETXTBSY (errno 26, „Text file busy“ – ein paralleler
//!   Test schreibt das Skript gerade) bis zu 5× mit 20 ms Pause wiederholt (`mit_etxtbsy_wiederholung`); Node
//!   kennt diese Wiederholung nicht.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::eebus::{BoxFut, ChildEvent, ChildIo, ChildSink};
use crate::eebus_limit_state::Now;

/// Frist für `--gen-cert` (Node `execFile(…, {timeout: 15_000})`).
const GEN_CERT_TIMEOUT: Duration = Duration::from_secs(15);
/// errno von ETXTBSY („Text file busy“).
const ETXTBSY: i32 = 26;
/// Höchstens so viele Versuche für den Kommando-Spawn bei ETXTBSY.
const ETXTBSY_VERSUCHE: usize = 5;
/// Pause zwischen zwei ETXTBSY-Versuchen.
const ETXTBSY_PAUSE: Duration = Duration::from_millis(20);

/// Führt den Kommando-Spawn mit ETXTBSY-Wiederholung aus: Scheitert ein Versuch an ETXTBSY (errno 26,
/// „Text file busy“, z. B. weil ein paralleler Test das Skript noch schreibt), wird bis zu `ETXTBSY_VERSUCHE`
/// Versuchen mit je `ETXTBSY_PAUSE` Pause wiederholt. Jeder andere Fehler geht unverändert durch.
/// `versuch` zählt bei 1; der letzte Versuch ist der `ETXTBSY_VERSUCHE.`te.
pub fn mit_etxtbsy_wiederholung<T, F>(mut versuch: F) -> std::io::Result<T>
where
    F: FnMut(usize) -> std::io::Result<T>,
{
    for i in 1..=ETXTBSY_VERSUCHE {
        match versuch(i) {
            Err(e) if e.raw_os_error() == Some(ETXTBSY) && i < ETXTBSY_VERSUCHE => {
                std::thread::sleep(ETXTBSY_PAUSE);
            }
            Err(e) => return Err(e),
            Ok(wert) => return Ok(wert),
        }
    }
    unreachable!("letzte Wiederholung kehrt immer zurück")
}
/// Höchstens so lange wartet das Prozessende auf den Rest von stdout/stderr.
const DRAIN_MAX: Duration = Duration::from_secs(1);

/// Zeitgeber, Uhr und Prozesse für den EEBUS-Dienst. Muss innerhalb einer tokio-Laufzeit angelegt werden.
pub struct EebusProzess {
    basis: Instant,
    naechste: AtomicU64,
    zeitgeber: Arc<Mutex<HashMap<u64, AbortHandle>>>,
    rt: tokio::runtime::Handle,
}

impl Default for EebusProzess {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for EebusProzess {
    fn drop(&mut self) {
        for (_, h) in self.lock().drain() {
            h.abort();
        }
    }
}

/// Node-Verzögerung: unter 1 ms, NaN oder über 2³¹−1 ms gilt 1 ms (`setTimeout`-Regel).
fn verzoegerung(ms: f64) -> Duration {
    let ms = if ms.is_finite() && (1.0..=2_147_483_647.0).contains(&ms) { ms } else { 1.0 };
    Duration::from_secs_f64(ms.trunc() / 1000.0)
}

/// Orte des mitgelieferten `dvhub-eebus` neben dem laufenden Programm: im nativen Paket liegt `dvhub` unter
/// `releases/<version>/bin` und der Helfer unter `releases/<version>/dvhub/eebus/dist`, im Container beide in einem Ordner.
pub fn mitgelieferte_helfer(exe: &std::path::Path) -> Vec<String> {
    let Some(bin) = exe.parent() else { return Vec::new() };
    let mut v = vec![bin.join("dvhub-eebus")];
    v.extend(bin.parent().map(|r| r.join("dvhub/eebus/dist/dvhub-eebus")));
    v.into_iter().map(|p| p.to_string_lossy().into_owned()).collect()
}

impl EebusProzess {
    pub fn new() -> Self {
        Self { basis: Instant::now(), naechste: AtomicU64::new(0), zeitgeber: Arc::default(), rt: tokio::runtime::Handle::current() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, AbortHandle>> {
        self.zeitgeber.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Wanduhr (`Date.now()`) und monotone Uhr (ms seit Anlage, wie `performance.now()`).
    pub fn now(&self) -> Now {
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64);
        Now { wall, mono: self.basis.elapsed().as_secs_f64() * 1000.0 }
    }

    /// Anzahl offener Zeitgeber und Intervalle (für Prüfungen).
    pub fn offene_zeitgeber(&self) -> usize {
        self.lock().len()
    }

    pub fn set_timeout(&self, ms: f64, f: Box<dyn FnOnce() + Send>) -> u64 {
        let id = self.naechste.fetch_add(1, Ordering::SeqCst) + 1;
        let karte = self.zeitgeber.clone();
        let d = verzoegerung(ms);
        // Erst eintragen, dann darf der Task die Karte sehen: die Sperre hält, bis der Griff drin ist.
        let mut m = self.lock();
        let h = self.rt.spawn(async move {
            tokio::time::sleep(d).await;
            let noch = karte.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&id).is_some();
            if noch {
                f();
            }
        });
        m.insert(id, h.abort_handle());
        id
    }

    pub fn clear_timeout(&self, id: u64) {
        if let Some(h) = self.lock().remove(&id) {
            h.abort();
        }
    }

    pub fn set_interval(&self, ms: f64, f: Arc<dyn Fn() + Send + Sync>) -> u64 {
        let id = self.naechste.fetch_add(1, Ordering::SeqCst) + 1;
        let karte = self.zeitgeber.clone();
        let d = verzoegerung(ms);
        let mut m = self.lock();
        let h = self.rt.spawn(async move {
            let mut iv = tokio::time::interval_at(tokio::time::Instant::now() + d, d);
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                iv.tick().await;
                if !karte.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains_key(&id) {
                    break;
                }
                f();
            }
        });
        m.insert(id, h.abort_handle());
        id
    }

    pub fn clear_interval(&self, id: u64) {
        self.clear_timeout(id);
    }

    /// `spawn(bin, args, {stdio: ['pipe','pipe','pipe']})`. Alle Ereignisse kommen aus eigenen Tasks, nie aus diesem
    /// Aufruf selbst (der Dienst hält dabei seine Sperre).
    pub fn spawn(&self, bin: &str, args: &[String], sink: ChildSink) -> Result<Box<dyn ChildIo>, String> {
        let _rt = self.rt.enter();
        let mut kind = mit_etxtbsy_wiederholung(|_versuch| {
            tokio::process::Command::new(bin).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
        })
        .map_err(|e| format!("spawn {bin} {}", errno_name(&e)))?;
        let pid = kind.id();
        let schreibbar = Arc::new(AtomicBool::new(true));
        let beendet = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        if let Some(mut stdin) = kind.stdin.take() {
            let s = schreibbar.clone();
            self.rt.spawn(async move {
                while let Some(zeile) = rx.recv().await {
                    if stdin.write_all(zeile.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                        s.store(false, Ordering::SeqCst);
                        break;
                    }
                }
                // Ende von stdin: `stdin.end()` bzw. Prozess weg.
                drop(stdin);
            });
        }
        let aus = kind.stdout.take().map(|r| self.rt.spawn(lesen(r, sink.clone(), ChildEvent::Stdout)));
        let err = kind.stderr.take().map(|r| self.rt.spawn(lesen(r, sink.clone(), ChildEvent::Stderr)));
        let b = beendet.clone();
        self.rt.spawn(async move {
            let st = kind.wait().await;
            b.store(true, Ordering::SeqCst);
            let _ = tokio::time::timeout(DRAIN_MAX, async {
                for h in [aus, err].into_iter().flatten() {
                    let _ = h.await;
                }
            })
            .await;
            match st {
                Ok(st) => {
                    use std::os::unix::process::ExitStatusExt;
                    sink(ChildEvent::Exit(st.code().map(i64::from), st.signal().map(signal_name)));
                }
                Err(e) => sink(ChildEvent::Error(e.to_string())),
            }
        });
        Ok(Box::new(TokioKind { tx: Some(tx), schreibbar, beendet, pid }))
    }

    /// `fs.accessSync(p, X_OK)`: ein Ausführ-Bit gesetzt (der Dienst läuft als root, dann reicht irgendeins).
    pub fn executable(&self, path: &str) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }

    /// `os.hostname()` (Kernel-Name des Rechners).
    pub fn hostname(&self) -> String {
        ["/proc/sys/kernel/hostname", "/etc/hostname"]
            .iter()
            .find_map(|p| std::fs::read_to_string(p).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()))
            .unwrap_or_default()
    }

    /// `execFile(bin, args, {timeout: 15_000})`; Fehlertext wie Node (`Command failed: …`).
    pub fn gen_cert(&self, bin: &str, args: Vec<String>) -> BoxFut<Result<(), String>> {
        let bin = bin.to_owned();
        let _rt = self.rt.enter();
        Box::pin(async move {
            let zeile = std::iter::once(bin.clone()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
            let kind = mit_etxtbsy_wiederholung(|_versuch| {
                tokio::process::Command::new(&bin)
                    .args(&args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()
            })
            .map_err(|e| format!("spawn {bin} {}", errno_name(&e)))?;
            match tokio::time::timeout(GEN_CERT_TIMEOUT, kind.wait_with_output()).await {
                Err(_) => Err(format!("Command failed: {zeile}\n")),
                Ok(Err(e)) => Err(e.to_string()),
                Ok(Ok(o)) if o.status.success() => Ok(()),
                Ok(Ok(o)) => Err(format!("Command failed: {zeile}\n{}", String::from_utf8_lossy(&o.stderr))),
            }
        })
    }
}

/// Liest einen Strom in Stücken und gibt sie als UTF-8 weiter (Node `setEncoding('utf8')`: ein angerissenes
/// Zeichen am Stückende wartet auf das nächste Stück).
async fn lesen<R: AsyncRead + Unpin>(mut r: R, sink: ChildSink, art: fn(String) -> ChildEvent) {
    let mut buf = vec![0u8; 8192];
    let mut rest = Vec::new();
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let s = utf8_stueck(&mut rest, &buf[..n]);
                if !s.is_empty() {
                    sink(art(s));
                }
            }
        }
    }
    if !rest.is_empty() {
        sink(art(String::from_utf8_lossy(&rest).into_owned()));
    }
}

/// Hängt `neu` an `rest` und gibt den vollständigen UTF-8-Teil zurück; ein angerissenes Zeichen bleibt in `rest`.
pub fn utf8_stueck(rest: &mut Vec<u8>, neu: &[u8]) -> String {
    rest.extend_from_slice(neu);
    let gut = match std::str::from_utf8(rest) {
        Ok(_) => rest.len(),
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        Err(_) => rest.len(),
    };
    let s = String::from_utf8_lossy(&rest[..gut]).into_owned();
    rest.drain(..gut);
    s
}

/// Node-Fehlerkennung (`spawn <bin> ENOENT`).
fn errno_name(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "ENOENT".into(),
        std::io::ErrorKind::PermissionDenied => "EACCES".into(),
        _ => e.to_string(),
    }
}

/// Signalname wie Node (`'SIGTERM'`).
pub fn signal_name(n: i32) -> String {
    match n {
        1 => "SIGHUP".into(),
        2 => "SIGINT".into(),
        3 => "SIGQUIT".into(),
        4 => "SIGILL".into(),
        6 => "SIGABRT".into(),
        7 => "SIGBUS".into(),
        8 => "SIGFPE".into(),
        9 => "SIGKILL".into(),
        10 => "SIGUSR1".into(),
        11 => "SIGSEGV".into(),
        12 => "SIGUSR2".into(),
        13 => "SIGPIPE".into(),
        14 => "SIGALRM".into(),
        15 => "SIGTERM".into(),
        n => format!("SIG{n}"),
    }
}

struct TokioKind {
    tx: Option<mpsc::UnboundedSender<String>>,
    schreibbar: Arc<AtomicBool>,
    beendet: Arc<AtomicBool>,
    pid: Option<u32>,
}

impl ChildIo for TokioKind {
    fn writable(&self) -> bool {
        self.tx.is_some() && self.schreibbar.load(Ordering::SeqCst)
    }

    fn write_line(&mut self, line: &str) -> Result<(), String> {
        let Some(tx) = &self.tx else { return Err("write after end".into()) };
        tx.send(format!("{line}\n")).map_err(|_| "write EPIPE".to_string())
    }

    fn end_stdin(&mut self) {
        self.tx = None;
        self.schreibbar.store(false, Ordering::SeqCst);
    }

    fn kill(&mut self, signal: &str) {
        if self.beendet.load(Ordering::SeqCst) {
            return;
        }
        let Some(pid) = self.pid else { return };
        let sig = signal.strip_prefix("SIG").unwrap_or(signal);
        let _ = std::process::Command::new("kill")
            .arg(format!("-{sig}"))
            .arg(pid.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_angerissen_wartet() {
        let mut rest = Vec::new();
        let ae = "ä".as_bytes();
        assert_eq!(utf8_stueck(&mut rest, &[b'a', ae[0]]), "a");
        assert_eq!(rest, vec![ae[0]]);
        assert_eq!(utf8_stueck(&mut rest, &[ae[1], b'b']), "äb");
        assert!(rest.is_empty());
        // Kaputtes Byte mitten im Strom: ersetzt wie Node (U+FFFD).
        assert_eq!(utf8_stueck(&mut rest, &[0xff, b'c']), "\u{fffd}c");
    }

    #[test]
    fn verzoegerung_wie_node() {
        assert_eq!(verzoegerung(0.0), Duration::from_millis(1));
        assert_eq!(verzoegerung(f64::NAN), Duration::from_millis(1));
        assert_eq!(verzoegerung(3e9), Duration::from_millis(1));
        assert_eq!(verzoegerung(5000.7), Duration::from_millis(5000));
    }

    #[test]
    fn signalnamen() {
        assert_eq!(signal_name(15), "SIGTERM");
        assert_eq!(signal_name(9), "SIGKILL");
        assert_eq!(signal_name(40), "SIG40");
    }
}

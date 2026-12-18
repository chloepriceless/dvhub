//! `GET /api/db/backup`: pg_dump direkt in die Antwort streamen – Node `streamPgDump` (`services/db-backup.js`
//! @84694cce).
//!
//! Ablauf wie Node: Startfehler → 503 `pg_dump_unavailable`; erst mit dem ersten Byte auf stdout gehen Status 200
//! und Kopfzeilen raus, der Rest fließt durch. Endet pg_dump mit Fehler, bevor ein Byte kam → 500 `pg_dump_failed`
//! (stderr bis 500 Zeichen); mitten im Strom → Verbindung abbrechen (Körper-Fehler), damit die Teildatei erkennbar
//! kaputt ist. Bricht der Client ab, wird pg_dump beendet und `db_backup_aborted` gemeldet.
//!
//! Abweichung: Node beendet pg_dump mit SIGTERM, Rust mit SIGKILL (`kill_on_drop`, ohne `unsafe`/Signal-Crate);
//! PostgreSQL räumt die Sitzung in beiden Fällen ab, die Datei auf dem Client ist so oder so unvollständig.

use bytes::Bytes;
use http_body::{Body, Frame};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::process::{Child, ChildStdout};

/// Protokoll-Rückruf (`pushLog(event, data)`).
pub type DumpLog = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Node sammelt stderr bis etwa 4000 Zeichen.
const STDERR_KEEP: usize = 4000;
const CHUNK: usize = 64 * 1024;

/// Ergebnis vor dem ersten Byte.
pub enum DumpStart {
    /// Fehlerantwort (Status, JSON).
    Error(u16, Value),
    /// Strom mit Status 200.
    Stream(Box<DumpBody>),
}

type WaitFut = Pin<Box<dyn Future<Output = (Option<i32>, bool, String)> + Send>>;

/// Antwortkörper: erstes Stück, dann der Rest von stdout; am Ende Prüfung des Rückgabewerts.
pub struct DumpBody {
    first: Option<Bytes>,
    stdout: Option<ChildStdout>,
    child: Option<Child>,
    stderr: Option<tokio::task::JoinHandle<String>>,
    wait: Option<WaitFut>,
    done: bool,
    log: DumpLog,
    scope: String,
}

fn spawn_stderr(child: &mut Child) -> tokio::task::JoinHandle<String> {
    let se = child.stderr.take();
    tokio::spawn(async move {
        let Some(mut se) = se else { return String::new() };
        let mut keep = Vec::new();
        let mut buf = vec![0u8; 4096];
        // bis zum Ende lesen (sonst blockiert pg_dump an voller Leitung), aber nur den Anfang behalten
        while let Ok(n) = se.read(&mut buf).await {
            if n == 0 {
                break;
            }
            if keep.len() < STDERR_KEEP {
                keep.extend_from_slice(&buf[..n]);
            }
        }
        String::from_utf8_lossy(&keep).into_owned()
    })
}

fn chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// pg_dump (oder ein anderes Programm in Tests) starten und bis zum ersten Byte bzw. Ende warten.
pub async fn start_dump(cmd: &str, args: &[String], env: &[(String, String)], scope: &str, log: DumpLog) -> DumpStart {
    let mut c = tokio::process::Command::new(cmd);
    c.args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            let m = crate::db_backup::node_spawn_error(cmd, &e);
            log("db_backup_error", json!({"scope": scope, "detail": m}));
            return DumpStart::Error(503, json!({"ok": false, "error": "pg_dump_unavailable", "detail": m}));
        }
    };
    let err_task = spawn_stderr(&mut child);
    let Some(mut so) = child.stdout.take() else {
        return DumpStart::Error(503, json!({"ok": false, "error": "pg_dump_unavailable", "detail": "no stdout"}));
    };
    let mut buf = vec![0u8; CHUNK];
    let n = so.read(&mut buf).await.unwrap_or(0);
    if n == 0 {
        // Kein Byte: Ende abwarten.
        let st = child.wait().await.ok();
        let stderr = err_task.await.unwrap_or_default();
        let code = st.and_then(|s| s.code());
        if st.is_some_and(|s| s.success()) {
            log("db_backup_ok", json!({"scope": scope}));
            return DumpStart::Stream(Box::new(DumpBody::finished(log, scope)));
        }
        log("db_backup_failed", json!({"scope": scope, "code": code, "stderr": chars(&stderr, 300)}));
        return DumpStart::Error(500, json!({"ok": false, "error": "pg_dump_failed", "detail": chars(&stderr, 500)}));
    }
    buf.truncate(n);
    DumpStart::Stream(Box::new(DumpBody {
        first: Some(Bytes::from(buf)),
        stdout: Some(so),
        child: Some(child),
        stderr: Some(err_task),
        wait: None,
        done: false,
        log,
        scope: scope.to_string(),
    }))
}

impl DumpBody {
    fn finished(log: DumpLog, scope: &str) -> Self {
        Self { first: None, stdout: None, child: None, stderr: None, wait: None, done: true, log, scope: scope.to_string() }
    }
}

impl Body for DumpBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        let this = &mut *self;
        if this.done {
            return Poll::Ready(None);
        }
        if let Some(b) = this.first.take() {
            return Poll::Ready(Some(Ok(Frame::data(b))));
        }
        if let Some(so) = this.stdout.as_mut() {
            let mut raw = vec![0u8; CHUNK];
            let mut rb = ReadBuf::new(&mut raw);
            match Pin::new(so).poll_read(cx, &mut rb) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(e)));
                }
                Poll::Ready(Ok(())) if !rb.filled().is_empty() => {
                    let n = rb.filled().len();
                    raw.truncate(n);
                    return Poll::Ready(Some(Ok(Frame::data(Bytes::from(raw)))));
                }
                Poll::Ready(Ok(())) => {
                    this.stdout = None;
                    let mut child = this.child.take();
                    let err = this.stderr.take();
                    this.wait = Some(Box::pin(async move {
                        let st = match child.as_mut() {
                            Some(c) => c.wait().await.ok(),
                            None => None,
                        };
                        let stderr = match err {
                            Some(t) => t.await.unwrap_or_default(),
                            None => String::new(),
                        };
                        (st.and_then(|s| s.code()), st.is_some_and(|s| s.success()), stderr)
                    }));
                }
            }
        }
        if let Some(w) = this.wait.as_mut() {
            let (code, ok, stderr) = match w.as_mut().poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(x) => x,
            };
            this.wait = None;
            this.done = true;
            if ok {
                (this.log)("db_backup_ok", json!({"scope": this.scope}));
                return Poll::Ready(None);
            }
            (this.log)("db_backup_failed", json!({"scope": this.scope, "code": code, "stderr": chars(&stderr, 300)}));
            // Verbindung abbrechen: Teildatei erkennbar kaputt (Node `res.destroy()`).
            return Poll::Ready(Some(Err(std::io::Error::other("pg_dump_failed"))));
        }
        this.done = true;
        Poll::Ready(None)
    }

    fn is_end_stream(&self) -> bool {
        self.done
    }
}

impl Drop for DumpBody {
    fn drop(&mut self) {
        // Client weg, bevor pg_dump fertig war → beenden (kill_on_drop) und melden (Node `db_backup_aborted`).
        if !self.done {
            if let Some(c) = self.child.as_mut() {
                let _ = c.start_kill();
            }
            (self.log)("db_backup_aborted", json!({"scope": self.scope}));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn logger() -> (DumpLog, Arc<Mutex<Vec<(String, Value)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        (Arc::new(move |e: &str, d: Value| s.lock().unwrap().push((e.to_string(), d))), seen)
    }

    async fn collect(mut b: Box<DumpBody>) -> (Vec<u8>, Option<String>) {
        let mut out = Vec::new();
        loop {
            match std::future::poll_fn(|cx| Pin::new(&mut *b).poll_frame(cx)).await {
                None => return (out, None),
                Some(Err(e)) => return (out, Some(e.to_string())),
                Some(Ok(f)) => out.extend_from_slice(&f.into_data().unwrap()),
            }
        }
    }

    fn sh(script: &str) -> Vec<String> {
        vec!["-c".into(), script.into()]
    }

    #[tokio::test]
    async fn strom_wie_node() {
        // groß (mehrere Stücke) und erfolgreich
        let (log, seen) = logger();
        let DumpStart::Stream(b) = start_dump("sh", &sh("head -c 300000 /dev/zero; exit 0"), &[], "full", log).await else { panic!() };
        let (bytes, err) = collect(b).await;
        assert_eq!((bytes.len(), err), (300_000, None));
        assert_eq!(seen.lock().unwrap().last().unwrap().0, "db_backup_ok");

        // Fehler vor dem ersten Byte → 500 mit stderr
        let (log, seen) = logger();
        let DumpStart::Error(st, body) = start_dump("sh", &sh("echo kaputt >&2; exit 3"), &[], "full", log).await else { panic!() };
        assert_eq!((st, body["error"].as_str(), body["detail"].as_str()), (500, Some("pg_dump_failed"), Some("kaputt\n")));
        assert_eq!(seen.lock().unwrap()[0].1["code"], json!(3));

        // Fehler mitten im Strom → Körper-Fehler (Verbindung bricht ab)
        let (log, seen) = logger();
        let DumpStart::Stream(b) = start_dump("sh", &sh("printf abc; echo weg >&2; exit 2"), &[], "full", log).await else { panic!() };
        let (bytes, err) = collect(b).await;
        assert_eq!((bytes, err.as_deref()), (b"abc".to_vec(), Some("pg_dump_failed")));
        assert_eq!(seen.lock().unwrap().last().unwrap().0, "db_backup_failed");

        // Programm fehlt → 503
        let (log, _) = logger();
        let DumpStart::Error(st, body) = start_dump("/gibt/es/nicht", &[], &[], "full", log).await else { panic!() };
        assert_eq!(
            (st, body["error"].as_str(), body["detail"].as_str()),
            (503, Some("pg_dump_unavailable"), Some("spawn /gibt/es/nicht ENOENT"))
        );

        // Client bricht ab → gemeldet
        let (log, seen) = logger();
        let DumpStart::Stream(b) = start_dump("sh", &sh("printf x; sleep 30"), &[], "energy15m", log).await else { panic!() };
        drop(b);
        assert_eq!(seen.lock().unwrap().last().unwrap(), &("db_backup_aborted".to_string(), json!({"scope": "energy15m"})));
    }
}

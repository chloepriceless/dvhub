//! Endpunkte der Fassade (rein, ohne Netz testbar) und der `tiny_http`-Server.
//!
//! | Endpunkt | Verhalten |
//! |---|---|
//! | `GET /v1/health` | `{status:"alive", pid, started_at, version}` – `pid`/`started_at` des Servers (Neustart-Erkennung in eos-monitor) |
//! | `GET /v1/config` | wirksame Konfiguration ([`super::config::effective_config`]) |
//! | `GET /v1/config/<pfad>` | Teilbaum, sonst 404 |
//! | `PUT /v1/config/<pfad>` | Wert merken (alle Pfade), `{}` |
//! | `PUT /v1/config/file` | mit `--state-dir`: Konfiguration sichern (wird beim Start geladen), `{}` |
//! | `GET /v1/measurement/keys` | `date_time`, `<id>-soc-factor`, `<id>.cycles_completed` |
//! | `PUT /v1/measurement/value?key&value&datetime` | Messwert merken; unbekannter Schlüssel 404 wie EOS |
//! | `PUT /v1/prediction/import/<Provider>` | nach Zeitstempel zusammenführen; unbekannter Provider 404 |
//! | `DELETE /v1/prediction/range?key&start_datetime&end_datetime` | Bereich `[start, end)` löschen |
//! | `GET /v1/prediction/series?key[&start_datetime&end_datetime]` | `{data:{ts:wert}}` |
//! | `GET /v1/prediction/keys` | bekannte Prognoseschlüssel |
//! | `POST /v1/optimize` | ein Lauf zur Zeit (Kindprozess), antwortet mit dem Ergebnis; Fehler 503 `{detail}` |
//! | `GET /v1/energy-management/plan` | Plan des letzten Laufs, sonst 404 |
//! | `GET /v1/energy-management/optimization/solution` | Lösung des letzten Laufs, sonst 404 |
//! | alles andere | 404 `{"detail":"Not Found"}` (wie FastAPI) |

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use serde_json::{Map, Value, json};

use super::config::{self, EOS_HEALTH_VERSION};
use super::runner::{ChildRunner, envelope};
use super::store::{LastResult, Store, job_json};
use super::time::{iso_z, now_ms, parse_ms};
use crate::api::{RunError, RunOptions, RunOutput};

/// Höchstgröße eines Anfrage-Rumpfs (wie die Node-Fassade).
pub const MAX_BODY: usize = 8 * 1024 * 1024;
/// Gleichzeitig bearbeitete Anfragen (je eine eigene Ausführung).
const MAX_INFLIGHT: usize = 64;

/// Antwort eines Endpunkts.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub status: u16,
    /// `None` = leerer Rumpf (wie EOS bei Importen).
    pub body: Option<Value>,
}

impl Reply {
    fn json(status: u16, v: Value) -> Self {
        Reply { status, body: Some(v) }
    }
    fn empty() -> Self {
        Reply { status: 200, body: None }
    }
    fn detail(status: u16, msg: impl Into<String>) -> Self {
        Reply::json(status, json!({ "detail": msg.into() }))
    }
}

/// Wer einen Lauf rechnet (im Betrieb der Kindprozess).
pub type RunFn = dyn Fn(&Value) -> Result<RunOutput, RunError> + Send + Sync;

/// Einstellungen der Fassade.
#[derive(Debug, Clone, Default)]
pub struct FacadeOptions {
    pub state_dir: Option<PathBuf>,
    /// An den Kindprozess (`--threads`).
    pub threads: usize,
}

pub struct Facade {
    store: Mutex<Store>,
    /// Ein Lauf zur Zeit (weitere warten, wie `chain` in eos-remote.js).
    run_lock: Mutex<()>,
    opts: FacadeOptions,
    started_at: String,
    pid: u32,
    runner: Box<RunFn>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Datei atomar schreiben (tmp + rename).
fn write_atomic(path: &Path, v: &Value) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(v).map_err(std::io::Error::other)?)?;
    std::fs::rename(&tmp, path)
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// `?a=b&c=d` → Paare, prozent-dekodiert (`+` = Leerzeichen, wie URLSearchParams).
pub fn query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(x) => {
                        out.push(x);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn param<'a>(q: &'a [(String, String)], key: &str) -> Option<&'a str> {
    q.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// Optionaler Zeitstempel aus der Anfrage: fehlt → `Ok(None)`, kaputt → `Err`.
fn opt_time(q: &[(String, String)], key: &str) -> Result<Option<i64>, Reply> {
    match param(q, key).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => parse_ms(s).map(Some).ok_or_else(|| Reply::detail(400, format!("invalid datetime: {key}"))),
    }
}

impl Facade {
    pub fn new(opts: FacadeOptions, runner: Box<RunFn>) -> Self {
        let mut store = Store::default();
        if let Some(dir) = &opts.state_dir {
            if let Some(Value::Object(mut cfg)) = read_json(&dir.join("config.json")).and_then(|v| v.get("config").cloned()) {
                // Pfade, die EOS ablehnt (z. B. vor 00dd9e7 gespeichert), ließen jeden Lauf scheitern
                // und ließen sich per PUT nicht mehr ersetzen: beim Laden verwerfen.
                cfg.retain(|path, _| match crate::request::config::check_config_path(path) {
                    Ok(()) => true,
                    Err(e) => {
                        eprintln!("dvhub-optimize: gespeicherter Pfad {path} verworfen: {e}");
                        false
                    }
                });
                store.config = cfg;
            }
            store.last = read_json(&dir.join("last-result.json")).as_ref().and_then(LastResult::from_json);
        }
        Facade { store: Mutex::new(store), run_lock: Mutex::new(()), opts, started_at: iso_z(now_ms()), pid: std::process::id(), runner }
    }

    /// Fassade mit Läufen im Kindprozess.
    pub fn with_child_runner(opts: FacadeOptions, runner: ChildRunner) -> Self {
        Facade::new(opts, Box::new(move |input: &Value| runner.run(input)))
    }

    /// Schreibt, wenn ein Zustandsordner gesetzt ist; ein Fehler geht an den Aufrufer.
    fn try_persist(&self, name: &str, v: &Value) -> Result<(), String> {
        match &self.opts.state_dir {
            Some(dir) => write_atomic(&dir.join(name), v).map_err(|e| format!("{name} nicht gespeichert: {e}")),
            None => Ok(()),
        }
    }

    fn persist(&self, name: &str, v: &Value) {
        if let Err(e) = self.try_persist(name, v) {
            eprintln!("dvhub-optimize: {e}");
        }
    }

    /// Eine Anfrage beantworten. `body`: geparster JSON-Rumpf (`None` = leer).
    pub fn handle(&self, method: &str, url: &str, body: Option<Value>) -> Reply {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let q = query_pairs(query);
        match (method, path) {
            ("GET", "/v1/health") => {
                let last = lock(&self.store).last_run;
                Reply::json(
                    200,
                    json!({
                        "status": "alive", "pid": self.pid, "started_at": self.started_at,
                        "version": EOS_HEALTH_VERSION,
                        "energy-management": {
                            "start_datetime": last.map(|(s, _)| iso_z(s)),
                            "last_run_datetime": last.map(|(_, e)| iso_z(e)),
                        },
                        "native": true,
                        "engine": format!("dvhub-optimize {}", env!("CARGO_PKG_VERSION")),
                    }),
                )
            }
            ("GET", "/v1/config") => Reply::json(200, config::effective_config(&lock(&self.store).config_job())),
            ("PUT", "/v1/config/file") => {
                let cfg = Value::Object(lock(&self.store).config.clone());
                // Schlägt das Speichern fehl (Platte voll, schreibgeschützt), darf der Aufrufer keinen Erfolg sehen.
                match self.try_persist("config.json", &json!({ "version": 1, "savedAt": iso_z(now_ms()), "config": cfg })) {
                    Ok(()) => Reply::json(200, json!({})),
                    Err(e) => {
                        eprintln!("dvhub-optimize: {e}");
                        Reply::detail(500, e)
                    }
                }
            }
            ("PUT", p) if p.starts_with("/v1/config/") => {
                let key = percent_decode(&p["/v1/config/".len()..]);
                if key.is_empty() || key.split('/').any(str::is_empty) {
                    return Reply::detail(404, "Not Found");
                }
                // Einen Pfad, den EOS ablehnt, gar nicht erst speichern (sonst scheiterte jeder
                // folgende Lauf daran, Review 5710e17 [P2]); rc3 antwortet dann immer mit 400.
                // Werte prüft erst der Lauf.
                if let Err(m) = crate::request::config::check_config_path(&key) {
                    return Reply::detail(400, m);
                }
                lock(&self.store).set_config(&key, body.unwrap_or(Value::Null));
                Reply::json(200, json!({}))
            }
            ("GET", p) if p.starts_with("/v1/config/") => {
                let key = percent_decode(&p["/v1/config/".len()..]);
                let cfg = config::effective_config(&lock(&self.store).config_job());
                match config::lookup(&cfg, &key) {
                    Some(v) => Reply::json(200, v.clone()),
                    None => Reply::detail(404, "unknown key"),
                }
            }
            ("GET", "/v1/measurement/keys") => Reply::json(200, json!(config::measurement_keys(&lock(&self.store).config_pairs()))),
            ("PUT", "/v1/measurement/value") => self.measurement_value(&q),
            ("PUT", p) if p.starts_with("/v1/prediction/import/") => {
                let provider = percent_decode(&p["/v1/prediction/import/".len()..]);
                let body = body.unwrap_or(Value::Null);
                match lock(&self.store).import_prediction(&provider, &body, now_ms()) {
                    Ok(_) => Reply::empty(),
                    Err(e) => Reply::detail(e.status, e.detail),
                }
            }
            ("DELETE", "/v1/prediction/range") => {
                let key = param(&q, "key").unwrap_or("");
                let (from, to) = match (opt_time(&q, "start_datetime"), opt_time(&q, "end_datetime")) {
                    (Ok(f), Ok(t)) => (f, t),
                    (Err(r), _) | (_, Err(r)) => return r,
                };
                match lock(&self.store).delete_range(key, from, to) {
                    Ok(v) => Reply::json(200, v),
                    Err(e) => Reply::detail(e.status, e.detail),
                }
            }
            ("GET", "/v1/prediction/series") => {
                let key = param(&q, "key").unwrap_or("");
                let (from, to) = match (opt_time(&q, "start_datetime"), opt_time(&q, "end_datetime")) {
                    (Ok(f), Ok(t)) => (f, t),
                    (Err(r), _) | (_, Err(r)) => return r,
                };
                match lock(&self.store).series(key, from, to) {
                    Ok(v) => Reply::json(200, v),
                    Err(e) => Reply::detail(e.status, e.detail),
                }
            }
            ("GET", "/v1/prediction/keys") => Reply::json(200, json!(lock(&self.store).prediction_keys())),
            ("POST", "/v1/optimize") => self.optimize(body.unwrap_or(Value::Null)),
            ("GET", "/v1/energy-management/plan") => match &lock(&self.store).last {
                Some(l) => Reply::json(200, l.output.plan.clone()),
                None => Reply::detail(404, "Did not find plan."),
            },
            ("GET", "/v1/energy-management/optimization/solution") => match &lock(&self.store).last {
                Some(l) => Reply::json(200, l.output.solution.clone()),
                None => Reply::detail(404, "Did not find optimization solution."),
            },
            _ => Reply::detail(404, "Not Found"),
        }
    }

    fn measurement_value(&self, q: &[(String, String)]) -> Reply {
        let key = param(q, "key").unwrap_or("");
        let mut store = lock(&self.store);
        if !config::measurement_keys(&store.config_pairs()).iter().any(|k| k == key) || key == "date_time" {
            return Reply::detail(404, format!("Key '{key}' not found in measurements"));
        }
        let Some(value) = param(q, "value").and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite()) else {
            return Reply::detail(400, "invalid value");
        };
        let datetime = match param(q, "datetime").filter(|s| !s.is_empty()) {
            Some(s) if parse_ms(s).is_some() => s.to_string(),
            Some(_) => return Reply::detail(400, "invalid datetime"),
            None => iso_z(now_ms()),
        };
        store.set_measurement(key, datetime, value, now_ms());
        Reply::empty()
    }

    fn optimize(&self, body: Value) -> Reply {
        let _turn = lock(&self.run_lock);
        let now = now_ms();
        let (job, last_start, slot_ms) = {
            let store = lock(&self.store);
            let slot_s = store.config.get("optimization/genetic/interval_sec").and_then(Value::as_i64).filter(|s| *s > 0);
            // Ohne Überlauf und nie 0 (sonst teilt `rem_euclid` durch null und der Dienst bricht ab).
            let slot_ms = slot_s.unwrap_or(3600).saturating_mul(1000).max(1);
            // Ein Warmstart mit weniger als zwei Genen ist ungültig (Mindestlänge): kalt rechnen.
            let start = store.last.as_ref().and_then(|l| l.start_solution.clone()).filter(|(genes, _)| genes.len() >= 2);
            (store.job(body, now), start, slot_ms)
        };
        let opts = RunOptions { now_ms: None, last_start_solution: last_start, threads: self.opts.threads };
        let job_v = job_json(&job);
        self.persist("last-job.json", &envelope(job_v.clone(), &opts));
        let result = (self.runner)(&envelope(job_v, &opts));
        let mut store = lock(&self.store);
        store.last_run = Some((now - now.rem_euclid(slot_ms), now_ms()));
        match result {
            Ok(out) => {
                let reply = Reply::json(200, out.optimize.clone());
                let last = LastResult::new(out, now_ms());
                self.persist("last-result.json", &last.to_json());
                store.last = Some(last);
                store.last_error = None;
                store.runs_ok += 1;
                reply
            }
            Err(e) => {
                store.runs_failed += 1;
                store.last_error = Some(json!({ "code": e.code, "message": e.message, "at": iso_z(now_ms()) }));
                eprintln!("dvhub-optimize: Lauf fehlgeschlagen: {e}");
                Reply::json(503, json!({ "title": "Optimierung fehlgeschlagen", "detail": format!("{}: {}", e.code, e.message) }))
            }
        }
    }
}

/// Rumpf lesen (höchstens `MAX_BODY`) und als JSON parsen.
fn read_body(req: &mut tiny_http::Request) -> Result<Option<Value>, Reply> {
    if req.body_length().is_some_and(|n| n > MAX_BODY) {
        return Err(Reply::detail(413, "body too large"));
    }
    let mut buf = Vec::new();
    req.as_reader().take(MAX_BODY as u64 + 1).read_to_end(&mut buf).map_err(|e| Reply::detail(400, format!("body: {e}")))?;
    if buf.len() > MAX_BODY {
        return Err(Reply::detail(413, "body too large"));
    }
    if buf.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(&buf).map(Some).map_err(|_| Reply::detail(400, "invalid json"))
}

fn respond(req: tiny_http::Request, reply: Reply) {
    let data = reply.body.map(|v| serde_json::to_vec(&v).unwrap_or_default()).unwrap_or_default();
    let mut resp = tiny_http::Response::from_data(data).with_status_code(reply.status);
    if let Ok(h) = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]) {
        resp = resp.with_header(h);
    }
    let _ = req.respond(resp);
}

fn handle_request(facade: &Facade, mut req: tiny_http::Request) {
    let method = req.method().as_str().to_ascii_uppercase();
    let url = req.url().to_string();
    let body = if matches!(method.as_str(), "PUT" | "POST") { read_body(&mut req) } else { Ok(None) };
    let reply = match body {
        Ok(b) => facade.handle(&method, &url, b),
        Err(r) => r,
    };
    respond(req, reply);
}

/// Server betreiben: je Anfrage ein Thread (Läufe blockieren nur ihren eigenen). Kehrt nur bei
/// einem Fehler zurück.
pub fn serve(server: tiny_http::Server, facade: Arc<Facade>) -> Result<(), String> {
    let inflight = Arc::new(AtomicUsize::new(0));
    loop {
        let req = server.recv().map_err(|e| format!("recv: {e}"))?;
        if inflight.load(Ordering::SeqCst) >= MAX_INFLIGHT {
            respond(req, Reply::detail(503, "busy"));
            continue;
        }
        inflight.fetch_add(1, Ordering::SeqCst);
        let (f, n) = (Arc::clone(&facade), Arc::clone(&inflight));
        let spawned = thread::Builder::new().name("dvhub-optimize-http".into()).spawn(move || {
            handle_request(&f, req);
            n.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            inflight.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Kurzer Zustand für Diagnose (nicht Teil der EOS-Schnittstelle).
pub fn snapshot(facade: &Facade) -> Value {
    let s = lock(&facade.store);
    let mut m = Map::new();
    m.insert("configPaths".into(), json!(s.config.keys().collect::<Vec<_>>()));
    m.insert("providers".into(), json!(s.provider_order));
    m.insert("hasPlan".into(), json!(s.last.is_some()));
    m.insert("runsOk".into(), json!(s.runs_ok));
    m.insert("runsFailed".into(), json!(s.runs_failed));
    m.insert("lastError".into(), s.last_error.clone().unwrap_or(Value::Null));
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dekodieren() {
        assert_eq!(percent_decode("2026-11-10T12%3A15%3A00.000Z"), "2026-11-10T12:15:00.000Z");
        assert_eq!(percent_decode("a+b%2"), "a b%2");
        assert_eq!(percent_decode("%zz"), "%zz");
        let q = query_pairs("key=battery1-soc-factor&value=0.5&datetime=2026-11-10T12%3A15%3A00Z");
        assert_eq!(param(&q, "value"), Some("0.5"));
    }
}

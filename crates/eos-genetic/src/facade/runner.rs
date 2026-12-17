//! Ein Lauf im Kindprozess: `dvhub-optimize run --in - --out -`, Auftrag auf stdin, Ergebnis
//! auf stdout. So geht der Speicher nach jedem Lauf an das Betriebssystem zurück, und ein
//! hängender Lauf lässt sich beenden (Frist `--run-timeout-s`).
//!
//! Auf stdin geht ein Umschlag `{ "job": <Job>, "options": { "lastStartSolution": {...},
//! "threads": n, "nowMs": ms } }`; `run` nimmt auch einen nackten Auftrag.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::api::{RunError, RunOptions, RunOutput};
use crate::request::Job;

/// Höchstgröße der Ausgabe eines Laufs (Plan + Lösung + Diagnose).
const MAX_OUTPUT: u64 = 256 * 1024 * 1024;

/// Umschlag für den Kindprozess.
pub fn envelope(job_json: Value, opts: &RunOptions) -> Value {
    let last = opts.last_start_solution.as_ref().map(|(genes, dt)| json!({ "genes": genes, "datetime": dt })).unwrap_or(Value::Null);
    json!({
        "job": job_json,
        "options": { "nowMs": opts.now_ms, "lastStartSolution": last, "threads": opts.threads },
    })
}

/// Eingabe von `run` lesen: Umschlag oder nackter Auftrag.
pub fn parse_input(text: &str) -> Result<(Job, RunOptions), String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("invalid json: {e}"))?;
    let is_envelope = v.get("job").is_some_and(Value::is_object)
        && v.get("config").is_none()
        && v.get("predictions").is_none()
        && v.get("optimize").is_none();
    if !is_envelope {
        let job: Job = serde_json::from_value(v).map_err(|e| format!("invalid job: {e}"))?;
        return Ok((job, RunOptions::default()));
    }
    let job: Job = serde_json::from_value(v["job"].clone()).map_err(|e| format!("invalid job: {e}"))?;
    let o = &v["options"];
    let last_start_solution = o.get("lastStartSolution").and_then(|l| {
        let genes: Option<Vec<f64>> = l.get("genes")?.as_array()?.iter().map(Value::as_f64).collect();
        Some((genes?, l.get("datetime")?.as_str()?.to_string()))
    });
    let opts = RunOptions {
        now_ms: o.get("nowMs").and_then(Value::as_i64),
        last_start_solution,
        threads: o.get("threads").and_then(Value::as_u64).map_or(0, |t| t as usize),
    };
    Ok((job, opts))
}

/// JSON-Fehler, wie `run` ihn bei einem Fehlschlag ausgibt.
pub fn error_json(code: &str, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}

fn run_error(code: &str, message: impl Into<String>) -> RunError {
    RunError { code: code.to_string(), message: message.into() }
}

/// Startet Läufe als Kindprozess.
#[derive(Debug, Clone)]
pub struct ChildRunner {
    pub exe: PathBuf,
    pub timeout: Duration,
}

impl ChildRunner {
    /// Einen Lauf rechnen; `input` ist der Umschlag (siehe [`envelope`]).
    pub fn run(&self, input: &Value) -> Result<RunOutput, RunError> {
        let payload = serde_json::to_vec(input).map_err(|e| run_error("client_error", e.to_string()))?;
        let mut child = Command::new(&self.exe)
            .args(["run", "--in", "-", "--out", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| run_error("spawn_failed", format!("{}: {e}", self.exe.display())))?;
        let mut stdin = child.stdin.take();
        let writer = thread::spawn(move || {
            if let Some(w) = stdin.as_mut() {
                // Ein vorzeitig beendetes Kind schließt die Leitung – das meldet der Exit-Code.
                let _ = w.write_all(&payload);
            }
            drop(stdin);
        });
        let stdout = child.stdout.take();
        let reader = thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(r) = stdout {
                let _ = r.take(MAX_OUTPUT).read_to_end(&mut buf);
            }
            buf
        });
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) if started.elapsed() >= self.timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(run_error("run_timeout", format!("Lauf nach {} s abgebrochen (--run-timeout-s)", self.timeout.as_secs())));
                }
                Ok(None) => thread::sleep(Duration::from_millis(25)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(run_error("child_error", e.to_string()));
                }
            }
        };
        let _ = writer.join();
        let out = reader.join().unwrap_or_default();
        let status = status?;
        let parsed: Option<Value> = serde_json::from_slice(&out).ok();
        if status.success() {
            let v = parsed.ok_or_else(|| run_error("result_invalid", "Lauf lieferte kein gültiges JSON"))?;
            return serde_json::from_value::<RunOutput>(v).map_err(|e| run_error("result_invalid", format!("Ergebnis unvollständig: {e}")));
        }
        if let Some(e) = parsed.as_ref().and_then(|v| v.get("error")) {
            let code = e.get("code").and_then(Value::as_str).unwrap_or("run_failed");
            let msg = e.get("message").and_then(Value::as_str).unwrap_or("");
            return Err(run_error(code, msg));
        }
        Err(run_error("run_crashed", format!("Rechenprozess beendet: {status}")))
    }
}

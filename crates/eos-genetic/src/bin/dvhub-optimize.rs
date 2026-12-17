//! `dvhub-optimize` – nativer EOS-GENETIC-Optimierer (CLI und EOS-kompatible HTTP-Fassade).
//!
//! ```text
//! dvhub-optimize run   [--in job.json|-] [--out result.json|-] [--now <iso|ms>] [--threads N]
//! dvhub-optimize serve [--listen 127.0.0.1:8503] [--state-dir DIR] [--run-timeout-s 1200] [--threads N]
//! dvhub-optimize version | --version | --help
//! ```
//!
//! `run` liest einen Auftrag (Form siehe `request::Job`, oder den Umschlag der Fassade
//! `{job, options}`), rechnet ihn und schreibt `RunOutput` als JSON. Fehler: JSON
//! `{"error":{"code","message"}}` an dieselbe Stelle, Exit-Code 1 (Lauf) bzw. 2 (Aufruf/Eingabe).
//!
//! Nur für Tests (Erfolgsweg ohne GA-Kern, Fristen, Mitschnitt):
//! `DVHUB_OPTIMIZE_FAKE_RESULT=<datei>` (Ergebnis aus Datei statt Rechnung),
//! `DVHUB_OPTIMIZE_FAKE_ERROR=<code>:<text>`, `DVHUB_OPTIMIZE_FAKE_DELAY_MS=<ms>`,
//! `DVHUB_OPTIMIZE_FAKE_RECORD=<datei>` (Eingabe von `run` dort ablegen).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use eos_genetic::api::{RunOutput, run_job};
use eos_genetic::facade::config::EOS_COMPAT_VERSION;
use eos_genetic::facade::runner::{error_json, parse_input};
use eos_genetic::facade::time::{iso_z, parse_now_arg};
use eos_genetic::facade::{ChildRunner, Facade, FacadeOptions};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
dvhub-optimize – nativer EOS-GENETIC-Optimierer für DVhub

Aufruf:
  dvhub-optimize run   [--in job.json|-] [--out result.json|-] [--now <iso|ms>] [--threads N]
      Einen Auftrag rechnen (Standard: stdin → stdout). Ergebnis: {optimize, plan, solution,
      runMs, diagnostics}. Fehler: {\"error\":{\"code\",\"message\"}}, Exit-Code 1 (Lauf) / 2 (Eingabe).
  dvhub-optimize serve [--listen 127.0.0.1:8503] [--state-dir DIR] [--run-timeout-s 1200] [--threads N]
      EOS-kompatible HTTP-Fassade (wie ein lokales EOS v0.4 für DVhub). Jeder POST /v1/optimize
      rechnet in einem eigenen Kindprozess (`run`), höchstens --run-timeout-s Sekunden.
      --state-dir: letztes Ergebnis (Plan/Lösung/Warmstart) und PUT /v1/config/file überdauern
      einen Neustart; last-job.json hält den letzten Auftrag zur Diagnose.
  dvhub-optimize version
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("run") => cmd_run(&args[1..]),
        Some("serve") => cmd_serve(&args[1..]),
        Some("version" | "--version" | "-V") => {
            println!("dvhub-optimize {VERSION} (eos-genetic, EOS-Fassade wie Akkudoktor-EOS {EOS_COMPAT_VERSION})");
            ExitCode::SUCCESS
        }
        Some("help" | "--help" | "-h") | None => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => usage_error(&format!("unbekannter Befehl: {other}")),
    }
}

fn usage_error(msg: &str) -> ExitCode {
    eprintln!("dvhub-optimize: {msg}\n\n{USAGE}");
    ExitCode::from(2)
}

/// `--name wert`-Paare; jede Option genau einmal aus `allowed`.
fn parse_flags(args: &[String], allowed: &[&str]) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        if !allowed.contains(&name.as_str()) {
            return Err(format!("unbekannte Option: {a}"));
        }
        let value = match inline {
            Some(v) => v,
            None => it.next().cloned().ok_or_else(|| format!("{name} braucht einen Wert"))?,
        };
        if out.iter().any(|(n, _)| *n == name) {
            return Err(format!("{name} doppelt"));
        }
        out.push((name, value));
    }
    Ok(out)
}

fn flag<'a>(flags: &'a [(String, String)], name: &str) -> Option<&'a str> {
    flags.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

fn write_output(dest: &str, v: &serde_json::Value) -> std::io::Result<()> {
    let mut data = serde_json::to_vec(v).map_err(std::io::Error::other)?;
    data.push(b'\n');
    if dest == "-" {
        let mut out = std::io::stdout().lock();
        out.write_all(&data)?;
        out.flush()
    } else {
        std::fs::write(dest, data)
    }
}

fn fail(dest: &str, code: &str, message: &str, exit: u8) -> ExitCode {
    eprintln!("dvhub-optimize run: {code}: {message}");
    let _ = write_output(dest, &error_json(code, message));
    ExitCode::from(exit)
}

fn cmd_run(args: &[String]) -> ExitCode {
    let flags = match parse_flags(args, &["--in", "--out", "--now", "--threads"]) {
        Ok(f) => f,
        Err(e) => return usage_error(&e),
    };
    let dest = flag(&flags, "--out").unwrap_or("-").to_string();
    let src = flag(&flags, "--in").unwrap_or("-");
    let mut text = String::new();
    let read = if src == "-" {
        std::io::stdin().lock().read_to_string(&mut text).map(|_| ())
    } else {
        std::fs::read_to_string(src).map(|t| text = t)
    };
    if let Err(e) = read {
        return fail(&dest, "invalid_input", &format!("{src}: {e}"), 2);
    }
    if let Ok(rec) = std::env::var("DVHUB_OPTIMIZE_FAKE_RECORD") {
        let _ = std::fs::write(rec, &text);
    }
    let (job, mut opts) = match parse_input(&text) {
        Ok(x) => x,
        Err(e) => return fail(&dest, "invalid_input", &e, 2),
    };
    if let Some(now) = flag(&flags, "--now") {
        match parse_now_arg(now) {
            Some(ms) => opts.now_ms = Some(ms),
            None => return fail(&dest, "invalid_input", &format!("--now: kein Zeitpunkt: {now}"), 2),
        }
    }
    if let Some(t) = flag(&flags, "--threads") {
        match t.parse::<usize>() {
            Ok(n) => opts.threads = n,
            Err(_) => return fail(&dest, "invalid_input", &format!("--threads: keine Zahl: {t}"), 2),
        }
    }
    if let Some(ms) = std::env::var("DVHUB_OPTIMIZE_FAKE_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    if let Ok(e) = std::env::var("DVHUB_OPTIMIZE_FAKE_ERROR") {
        let (code, msg) = e.split_once(':').unwrap_or((e.as_str(), ""));
        return fail(&dest, code, msg, 1);
    }
    let result = match std::env::var("DVHUB_OPTIMIZE_FAKE_RESULT") {
        Ok(file) => std::fs::read(&file)
            .map_err(|e| format!("{file}: {e}"))
            .and_then(|b| serde_json::from_slice::<RunOutput>(&b).map_err(|e| format!("{file}: {e}")))
            .map_err(|m| eos_genetic::api::RunError { code: "fake_result_invalid".into(), message: m }),
        Err(_) => run_job(&job, &opts),
    };
    match result {
        Ok(out) => match serde_json::to_value(&out).map_err(std::io::Error::other).and_then(|v| write_output(&dest, &v)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("dvhub-optimize run: Ausgabe: {e}");
                ExitCode::from(1)
            }
        },
        Err(e) => fail(&dest, &e.code, &e.message, 1),
    }
}

fn cmd_serve(args: &[String]) -> ExitCode {
    let flags = match parse_flags(args, &["--listen", "--state-dir", "--run-timeout-s", "--threads"]) {
        Ok(f) => f,
        Err(e) => return usage_error(&e),
    };
    let listen = flag(&flags, "--listen").unwrap_or("127.0.0.1:8503");
    let timeout_s = match flag(&flags, "--run-timeout-s").map(str::parse::<u64>) {
        None => 20 * 60,
        Some(Ok(s)) if s > 0 => s,
        Some(_) => return usage_error("--run-timeout-s: ganze Sekunden > 0"),
    };
    let threads = match flag(&flags, "--threads").map(str::parse::<usize>) {
        None => 0,
        Some(Ok(n)) => n,
        Some(Err(_)) => return usage_error("--threads: keine Zahl"),
    };
    let state_dir = flag(&flags, "--state-dir").map(PathBuf::from);
    if let Some(dir) = &state_dir
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        eprintln!("dvhub-optimize serve: --state-dir {}: {e}", dir.display());
        return ExitCode::from(2);
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("dvhub-optimize serve: eigenes Programm nicht gefunden: {e}");
            return ExitCode::from(1);
        }
    };
    let server = match tiny_http::Server::http(listen) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("dvhub-optimize serve: {listen}: {e}");
            return ExitCode::from(1);
        }
    };
    let ip = server.server_addr().to_ip();
    if ip.is_some_and(|a| !a.ip().is_loopback()) {
        eprintln!("dvhub-optimize serve: Achtung, {listen} ist nicht nur lokal erreichbar (keine Anmeldung, wie EOS)");
    }
    let addr = ip.map_or_else(|| listen.to_string(), |a| a.to_string());
    let facade = Arc::new(Facade::with_child_runner(
        FacadeOptions { state_dir, threads },
        ChildRunner { exe, timeout: Duration::from_secs(timeout_s) },
    ));
    let line = serde_json::json!({
        "event": "listening", "url": format!("http://{addr}"), "pid": std::process::id(),
        "version": VERSION, "eos": EOS_COMPAT_VERSION, "runTimeoutS": timeout_s, "at": iso_z(eos_genetic::facade::time::now_ms()),
    });
    {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
    match eos_genetic::facade::http::serve(server, facade) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dvhub-optimize serve: {e}");
            ExitCode::from(1)
        }
    }
}

//! Vergleich mit den Python-Aufnahmen und Zeitmessung.
//!
//! ```text
//! ohmrakel-bench check [--threads 1] [--bis simulation|zielfunktion|aktionen|zuege|starts|suche] DATEI...
//! ohmrakel-bench zeit [--threads 1] [--lauf cold] [--anzahl 10] DATEI
//! ```
//! `--threads`: Höchstzahl der Such-Threads (Vorgabe 1), 0 = einer je Startplan wie in Python.
//!
//! `check` endet mit 0, wenn alles bis zur Suche bitgleich ist, mit 1 bei jeder Abweichung und mit 3, wenn etwas
//! nicht geprüft wurde. Bedien- und Lesefehler enden mit 2.
use std::process::ExitCode;
use std::time::Instant;

use eos_ohmrakel::io::parity::{Level, Status, Verdict, check, solve};
use eos_ohmrakel::io::{Fixture, Res, read_fixture};

fn load(path: &str) -> Res<Fixture> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    read_fixture(&text).map_err(|e| format!("{path}: {e}"))
}

/// Wert eines Schalters oder `None`; der Schalter wird aus den Argumenten entfernt.
fn take(args: &mut Vec<String>, name: &str) -> Res<Option<String>> {
    let Some(at) = args.iter().position(|a| a == name) else { return Ok(None) };
    if at + 1 >= args.len() {
        return Err(format!("{name} braucht einen Wert"));
    }
    args.remove(at);
    Ok(Some(args.remove(at)))
}

/// Such-Threads: Vorgabe 1, 0 heißt einer je Startplan.
fn take_threads(args: &mut Vec<String>) -> Res<Option<usize>> {
    match take(args, "--threads")? {
        None => Ok(Some(1)),
        Some(n) => match n.parse::<usize>().map_err(|e| format!("--threads: {e}"))? {
            0 => Ok(None),
            n => Ok(Some(n)),
        },
    }
}

fn run_check(mut args: Vec<String>) -> Res<ExitCode> {
    let threads = take_threads(&mut args)?;
    let last = match take(&mut args, "--bis")?.as_deref() {
        Some("simulation") => Level::Simulation,
        Some("zielfunktion") => Level::Objective,
        Some("aktionen") => Level::Actions,
        Some("zuege") => Level::Moves,
        Some("starts") => Level::Starts,
        None | Some("suche") => Level::Search,
        Some(other) => return Err(format!("unbekannte Stufe {other}")),
    };
    if args.is_empty() {
        return Err("keine Aufnahme angegeben".to_string());
    }
    let (mut different, mut open) = (false, false);
    let mut summary = Vec::new();
    for path in &args {
        let report = check(&load(path)?, last, threads);
        print!("{report}");
        for c in &report.checks {
            match c.status {
                Status::Same => {}
                Status::Different | Status::Failed(_) => different = true,
                Status::NotChecked(_) => open = true,
            }
        }
        open |= report.verdict == Verdict::NotChecked;
        let extra = match report.largest() {
            Some((c, d)) => format!("; größte Abweichung {:e} ({}, {} {})", d.size, c.name, d.field, d.index),
            None if report.all_same() => "; alle Zwischenstufen bitgleich".to_string(),
            None => "; in den geprüften Teilen keine Abweichung".to_string(),
        };
        summary.push(format!("{}: {}{extra}", report.case, report.verdict));
    }
    println!("== Zusammenfassung");
    for line in summary {
        println!("{line}");
    }
    Ok(ExitCode::from(if different {
        1
    } else if open {
        3
    } else {
        0
    }))
}

/// Höchster Speicherbedarf des Prozesses in MB (nur Linux).
fn peak_mb() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmHWM:"))?;
    let kb: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024.0)
}

fn run_time(mut args: Vec<String>, start: Instant) -> Res<ExitCode> {
    let threads = take_threads(&mut args)?;
    let name = take(&mut args, "--lauf")?.unwrap_or_else(|| "cold".to_string());
    let count: usize = match take(&mut args, "--anzahl")? {
        Some(n) => n.parse().map_err(|e| format!("--anzahl: {e}"))?,
        None => 10,
    };
    let [path] = args.as_slice() else { return Err("genau eine Aufnahme angeben".to_string()) };
    if count == 0 {
        return Err("--anzahl muss mindestens 1 sein".to_string());
    }
    let fixture = load(path)?;
    let run = fixture.runs.iter().find(|r| r.name == name).ok_or_else(|| format!("kein Lauf {name}"))?;
    let load_s = start.elapsed().as_secs_f64();
    let mut seconds = Vec::with_capacity(count);
    for _ in 0..count {
        let clock = Instant::now();
        let found = solve(&fixture, run, threads)?;
        seconds.push(clock.elapsed().as_secs_f64());
        if found.plan != run.plan {
            println!("{}: ANDERER PLAN, Zeitmessung ungültig", fixture.case);
            return Ok(ExitCode::from(1));
        }
    }
    let first = seconds[0];
    let mut sorted = seconds.clone();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    let median = if sorted.len() % 2 == 1 { sorted[middle] } else { (sorted[middle - 1] + sorted[middle]) / 2.0 };
    let peak = peak_mb().map_or("null".to_string(), |mb| format!("{mb:.1}"));
    println!(
        "{{\"engine\":\"rust\",\"case\":\"{}\",\"run\":\"{name}\",\"same_plan\":true,\"load_s\":{load_s:.4},\"first_s\":{first:.4},\"median_s\":{median:.4},\"min_s\":{:.4},\"max_s\":{:.4},\"runs\":{count},\"threads\":{},\"peak_mb\":{peak}}}",
        fixture.case,
        sorted[0],
        sorted[sorted.len() - 1],
        threads.unwrap_or(0),
    );
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    let start = Instant::now();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let command = if args.is_empty() { String::new() } else { args.remove(0) };
    let result = match command.as_str() {
        "check" => run_check(args),
        "zeit" => run_time(args, start),
        _ => Err("Aufruf: ohmrakel-bench check|zeit ...".to_string()),
    };
    result.unwrap_or_else(|e| {
        eprintln!("Fehler: {e}");
        ExitCode::from(2)
    })
}

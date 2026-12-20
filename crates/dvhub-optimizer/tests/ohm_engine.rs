//! OHMRAKEL42 im Prozess gegen aufgezeichnete EOS-Austausche (Python-EOS v0.4.2, Commit 3f332dda, seit 20.12.2026 mit
//! EOS #1761 bis 48cbfce5 darauf, Aufnahmen aus `tools/ohm-orakel/nachzug-1761`; Rust-Kern per `EOS_OHMRAKEL_RUST_BIN`). Jede Aufnahme: die Anfragen, die DVhub (Node 84694cce, `buildOhm*Tasks`) an EOS schickt,
//! die Kern-Eingabe, die Python daraus gebaut hat, und die Antworten auf Lösung, Plan und native Lösung.
//!
//! Geprüft: Kern-Eingabe bitgleich (Zahlen als f64-Bits), Antworten gleich bis auf Kennungen, Zeitstempel des Laufs
//! und Laufzeit (A-P09-13). Im Repo liegen wenige kleine Aufnahmen (`testdata/ohm-engine/`); der volle Satz liegt
//! außerhalb (`DVHUB_OHM_REC_DIR`).

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use dvhub_optimizer::ohm_engine::OhmEngine;
use serde_json::{Value, json};

const IGNORE: &[&str] = &["id", "generated_at", "energy_management_plan_id", "optimization_solution_id", "seconds", "pid", "started_at"];

fn num_eq(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || (a == b) || (a.is_nan() && b.is_nan())
}

/// Zahl aus Text (Kern-JSON) oder Zahl.
fn as_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => match s.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            t => t.parse().ok().filter(|_| t.bytes().all(|c| c.is_ascii_digit() || b"+-.eE".contains(&c))),
        },
        _ => None,
    }
}

fn diff(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    if out.len() > 25 {
        return;
    }
    if let (Some(x), Some(y)) = (as_num(a), as_num(b)) {
        if !num_eq(x, y) {
            out.push(format!("{path}: rust {x:?} python {y:?}"));
        }
        return;
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                if IGNORE.contains(&k.as_str()) {
                    continue;
                }
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(&format!("{path}/{k}"), p, q, out),
                    (p, q) => out.push(format!("{path}/{k}: rust {} python {}", p.is_some(), q.is_some())),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{path}: Länge rust {} python {}", x.len(), y.len()));
                return;
            }
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                diff(&format!("{path}[{i}]"), p, q, out);
            }
        }
        _ if a == b => {}
        _ => out.push(format!("{path}: rust {} python {}", trim(a), trim(b))),
    }
}

fn trim(v: &Value) -> String {
    let s = v.to_string();
    if s.len() > 200 { format!("{}…", &s[..200]) } else { s }
}

fn query_now(rec: &Value) -> i64 {
    dvhub_optimizer::jsdate::date_parse(rec["now"].as_str().expect("now")).expect("now lesbar")
}

/// Spielt eine Aufnahme ab; liefert die Abweichungen.
fn replay(rec: &Value) -> Vec<String> {
    let now = query_now(rec);
    let engine = OhmEngine::new(now);
    let mut out = Vec::new();
    for ex in rec["exchange"].as_array().expect("exchange") {
        let (method, path) = (ex["method"].as_str().unwrap(), ex["path"].as_str().unwrap());
        let body = ex.get("body").filter(|b| !b.is_null()).cloned();
        if path == "/v1/optimize" {
            let soc = body.as_ref().and_then(|b| b.get("soc")).and_then(Value::as_object).cloned().unwrap_or_default();
            if let Some(kernel) = rec.get("kernel").filter(|k| !k.is_null()) {
                match engine.task(&soc, now) {
                    Ok(task) => diff("kernel", &task.kernel, kernel, &mut out),
                    Err(e) => out.push(format!("kernel: Auflösung scheitert: {e:?}")),
                }
            }
        }
        let reply = engine.handle(method, path, body, now);
        let status = ex["status"].as_u64().unwrap_or(0) as u16;
        if reply.status != status {
            out.push(format!("{method} {path}: Status rust {} python {status} ({:?})", reply.status, reply.body));
            continue;
        }
        // Fehlerrümpfe (404/503) liest DVhub nicht, nur den Status (A-P09-13).
        if path.starts_with("/v1/energy-management") && status == 200 {
            diff(path, reply.body.as_ref().unwrap_or(&Value::Null), &ex["reply"], &mut out);
        }
        // Antwort des Laufs: nur die Felder, die DVhub liest (Aufnahme trägt genau diese, `start_solution_datetime` seit v0.4.2).
        if path == "/v1/optimize" && status == 200 {
            diff(path, reply.body.as_ref().unwrap_or(&Value::Null), &ex["reply"], &mut out);
        }
        // Berechnete Felder der Geräte (`effective_*`), die DVhub beim Rücklesen prüft.
        if path == "/v1/config"
            && method == "GET"
            && let Some(want) = ex.get("effective")
        {
            diff("effective", &effective(reply.body.as_ref().unwrap_or(&Value::Null)), want, &mut out);
        }
    }
    out
}

/// `effective_*` aller Geräte einer Konfiguration.
fn effective(cfg: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for group in ["batteries", "electric_vehicles", "inverters"] {
        for (id, dev) in cfg.pointer(&format!("/devices/{group}")).and_then(Value::as_object).into_iter().flatten() {
            let f: serde_json::Map<String, Value> = dev
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, _)| k.starts_with("effective_"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            out.insert(format!("{group}/{id}"), Value::Object(f));
        }
    }
    Value::Object(out)
}

fn dirs() -> Vec<PathBuf> {
    // `ohm-engine-pv`: Aufnahmen mit PV-Ladegrenze (EOS v0.4.2, #1692); `ohm-engine-1761`: Reserve als Aufschlag auf die
    // Lastprognose (EOS #1761, `reserve_mode = "load_margin"`, A-P09-52). Die Dienst-Tests lesen nur `ohm-engine`.
    let mut d = vec![
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine-pv"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine-1761"),
    ];
    if let Ok(extra) = std::env::var("DVHUB_OHM_REC_DIR") {
        d.push(PathBuf::from(extra));
    }
    d
}

#[test]
fn aufnahmen_gleich() {
    let filter = std::env::var("DVHUB_OHM_REC_ONLY").ok();
    let mut cases = 0;
    let mut failed = Vec::new();
    for dir in dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut files: Vec<PathBuf> =
            rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
        files.sort();
        for f in files {
            let name = f.file_name().unwrap().to_string_lossy().to_string();
            if filter.as_ref().is_some_and(|only| !name.contains(only.as_str())) {
                continue;
            }
            let rec: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
            let d = replay(&rec);
            cases += 1;
            if !d.is_empty() {
                eprintln!("── {name}: {} Abweichungen\n  {}", d.len(), d.join("\n  "));
                failed.push(name);
            }
        }
    }
    eprintln!("ohm_engine: {cases} Aufnahmen, {} abweichend", failed.len());
    assert!(cases > 0, "keine Aufnahmen gefunden");
    assert!(failed.is_empty(), "abweichend: {failed:?}");
}

/// EOS `OptimizationRequest.soc` (`Field(ge=0, le=100)`): ein Lauf mit SoC außerhalb 0–100 % wird mit 422 abgelehnt, bevor
/// der Kern den ungekappten Start-SoC (d461b80d) bewertet.
#[test]
fn lauf_mit_soc_ueber_100_abgelehnt() {
    let engine = OhmEngine::new(0);
    for bad in [150.0, 100.5, -1.0] {
        let r = engine.handle("POST", "/v1/optimize", Some(json!({"soc": {"bat1": bad}})), 0);
        assert_eq!(r.status, 422, "soc {bad}: {:?}", r.body);
    }
    let r = engine.handle("POST", "/v1/optimize", Some(json!({"soc": {"bat1": 100.0}})), 0);
    assert_ne!(r.status, 422, "soc 100 ist gültig: {:?}", r.body);
}

/// Codex 0.4.2, P2: Slots mit geplanter Akku-Einspeisung (PV-Laden aus) bekommen keine Streck-Ausführungsspalten, sonst liefe die Einspeisung
/// über `pvStretch` (nur Überschuss) statt über `closedLoopExport`. Die native PV-Grenze bleibt.
#[test]
fn einspeisung_ohne_streck_spalten() {
    let rec: Value = serde_json::from_slice(
        &std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine-pv/pv-direktvermarktung.json")).unwrap(),
    )
    .unwrap();
    let now = query_now(&rec);
    let engine = OhmEngine::new(now);
    engine.set_mark_reserve(true);
    let (mut native, mut solution) = (Value::Null, Value::Null);
    for ex in rec["exchange"].as_array().unwrap() {
        let (method, path) = (ex["method"].as_str().unwrap(), ex["path"].as_str().unwrap());
        let reply = engine.handle(method, path, ex.get("body").filter(|b| !b.is_null()).cloned(), now);
        match path {
            "/v1/energy-management/optimization/solution/OHMRAKEL42" => native = reply.body.unwrap(),
            "/v1/energy-management/optimization/solution" => solution = reply.body.unwrap(),
            _ => {}
        }
    }
    let exports: Vec<f64> = serde_json::from_value(native["controls"]["battery1_export"].clone()).unwrap();
    let limits: Vec<f64> = serde_json::from_value(native["controls"]["battery1_pv_charge"].clone()).unwrap();
    let rows: Vec<&Value> = solution["solution"]["data"].as_object().unwrap().values().collect();
    let mut checked = 0;
    for (i, x) in exports.iter().enumerate() {
        if *x > 0.0 {
            checked += 1;
            assert!(rows[i]["battery1_pv_stretch_min_charge_w"].is_null(), "Slot {i}: Einspeisung mit Streck-Spalte: {}", rows[i]);
        }
    }
    assert!(checked > 0, "Aufnahme ohne Akku-Einspeisung");
    assert!(limits.iter().any(|p| *p > 0.0 && *p < 1.0));
    assert!(rows.iter().any(|r| r["battery1_pv_stretch_min_charge_w"].is_number()), "Streck-Spalten fehlen ganz");
}

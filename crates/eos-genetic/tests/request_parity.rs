//! Parität der Eingabeschicht: `request::resolve` gegen Python-EOS (Referenzen aus
//! `parity/request/run_reference.py`, Fixtures in `parity/fixtures/request/`).
//!
//! Je Fall:
//! 1. Hat EOS einen PUT/Import/Messwert abgelehnt, muss `resolve` im strengen Modus
//!    (Rechendienst) mit genau dieser Stelle scheitern.
//! 2. Nachsichtig (dauerhaft laufendes EOS: abgelehnte Aufrufe wirkungslos) muss dasselbe
//!    herauskommen wie in Python: 422 → `Request`, Fehler in `resolve()` → `Resolve` mit
//!    gleicher Meldung, sonst Parameter und Laufwerte – jede Gleitkommazahl bitgleich,
//!    ganze Zahlen/Texte gleich, Zeitpunkte gleicher Augenblick.
//! 3. `effective_config`: jeder Schlüssel, den Rust ausgibt, hat in Pythons
//!    `GET /v1/config` denselben Wert.

use std::fs;
use std::path::PathBuf;

use chrono::DateTime;
use eos_genetic::request::{Job, LastSolution, ResolveError, ResolveOptions, effective_config, resolve};
use serde_json::Value;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("parity/fixtures/request")
}

fn read_json(p: &PathBuf) -> Value {
    let text = fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[derive(Default)]
struct Tally {
    floats: usize,
    ints: usize,
    strings: usize,
    datetimes: usize,
    mismatches: Vec<String>,
}

const COMPUTED_ALIASES: &[&str] = &[
    "pv_prognose_wh",
    "strompreis_euro_pro_wh",
    "einspeiseverguetung_euro_pro_wh",
    "preis_euro_pro_wh_akku",
    "gesamtlast",
    "pv_akku",
    "eauto",
];

fn dt_ts(s: &str) -> Option<f64> {
    let d = DateTime::parse_from_rfc3339(s).ok()?;
    Some(d.timestamp() as f64 + f64::from(d.timestamp_subsec_micros()) / 1e6)
}

/// Python-Typbaum (`{"f": bits}`, `{"dt", "ts"}`) gegen Rust-Wert.
fn cmp_typed(path: &str, py: &Value, rs: &Value, t: &mut Tally) {
    match py {
        Value::Object(m) if m.contains_key("f") && m.len() == 1 => {
            let bits = u64::from_str_radix(m["f"].as_str().unwrap_or("").trim_start_matches("0x"), 16).unwrap_or(0);
            let want = f64::from_bits(bits);
            t.floats += 1;
            let ok = match rs {
                Value::Number(n) => n.as_f64().is_some_and(|x| x.to_bits() == bits),
                Value::Null => want.is_nan(),
                _ => false,
            };
            if !ok {
                t.mismatches.push(format!("{path}: python {want:e} ({bits:#018x}) rust {rs}"));
            }
        }
        Value::Object(m) if m.contains_key("dt") && m.contains_key("ts") => {
            t.datetimes += 1;
            let want = m["ts"].as_f64();
            let got = rs.as_str().and_then(dt_ts);
            if want.is_none() || got.is_none() || (want.unwrap_or(0.0) - got.unwrap_or(1.0)).abs() > 5e-7 {
                t.mismatches.push(format!("{path}: python {} rust {rs}", m["dt"]));
            }
        }
        Value::Object(m) => {
            let Some(r) = rs.as_object() else {
                t.mismatches.push(format!("{path}: python object, rust {rs}"));
                return;
            };
            for (k, v) in m {
                if COMPUTED_ALIASES.contains(&k.as_str()) {
                    continue;
                }
                match r.get(k) {
                    Some(rv) => cmp_typed(&format!("{path}.{k}"), v, rv, t),
                    None if v.is_null() => {}
                    None => t.mismatches.push(format!("{path}.{k}: missing in rust")),
                }
            }
            for k in r.keys() {
                if !m.contains_key(k) && !r[k].is_null() {
                    t.mismatches.push(format!("{path}.{k}: only in rust"));
                }
            }
        }
        Value::Array(a) => {
            let Some(r) = rs.as_array() else {
                t.mismatches.push(format!("{path}: python list, rust {rs}"));
                return;
            };
            if a.len() != r.len() {
                t.mismatches.push(format!("{path}: length python {} rust {}", a.len(), r.len()));
                return;
            }
            for (i, (x, y)) in a.iter().zip(r).enumerate() {
                cmp_typed(&format!("{path}[{i}]"), x, y, t);
            }
        }
        Value::Number(n) => {
            t.ints += 1;
            let ok = match (n.as_i64(), rs.as_i64()) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            };
            if !ok {
                t.mismatches.push(format!("{path}: python {n} rust {rs}"));
            }
        }
        Value::String(_) | Value::Bool(_) | Value::Null => {
            t.strings += 1;
            if py != rs {
                t.mismatches.push(format!("{path}: python {py} rust {rs}"));
            }
        }
    }
}

/// Jeder Schlüssel der Rust-Konfiguration muss in Pythons Konfiguration gleich sein.
fn cmp_config(path: &str, rs: &Value, py: &Value, t: &mut Tally) {
    match (rs, py) {
        (Value::Object(r), Value::Object(p)) => {
            for (k, v) in r {
                match p.get(k) {
                    Some(pv) => cmp_config(&format!("{path}.{k}"), v, pv, t),
                    None => t.mismatches.push(format!("config {path}.{k}: not in python")),
                }
            }
        }
        (Value::Array(r), Value::Array(p)) if r.len() == p.len() => {
            for (i, (x, y)) in r.iter().zip(p).enumerate() {
                cmp_config(&format!("{path}[{i}]"), x, y, t);
            }
        }
        (Value::Number(a), Value::Number(b)) => {
            t.floats += 1;
            if a.as_f64().map(f64::to_bits) != b.as_f64().map(f64::to_bits) {
                t.mismatches.push(format!("config {path}: rust {a} python {b}"));
            }
        }
        (Value::String(a), Value::String(b)) if dt_ts(a).is_some() && dt_ts(b).is_some() => {
            t.datetimes += 1;
            if dt_ts(a) != dt_ts(b) {
                t.mismatches.push(format!("config {path}: rust {a} python {b}"));
            }
        }
        _ => {
            t.strings += 1;
            if rs != py {
                t.mismatches.push(format!("config {path}: rust {rs} python {py}"));
            }
        }
    }
}

/// Erste von EOS abgelehnte Stelle: (Art, Pfad/Provider/Schlüssel, HTTP-Status).
fn first_rejection(r: &Value) -> Option<(&'static str, String, i64)> {
    for (section, key, kind) in [("puts", "path", "config"), ("imports", "provider", "prediction"), ("measurements", "key", "measurement")]
    {
        for e in r[section].as_array().into_iter().flatten() {
            let status = e["status"].as_i64().unwrap_or(200);
            if status >= 300 {
                return Some((kind, e[key].as_str().unwrap_or_default().to_string(), status));
            }
        }
    }
    None
}

fn last_solution(case: &Value) -> Option<LastSolution> {
    let l = case.get("last_solution")?;
    if l.is_null() {
        return None;
    }
    Some(LastSolution {
        start_solution: l["start_solution"].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()),
        start_solution_datetime: l["start_solution_datetime"].as_str().map(str::to_string),
    })
}

#[test]
fn request_parity_against_python_eos() {
    let cases = read_json(&fixtures().join("cases.json"));
    let mut total = Tally::default();
    let mut compared = 0;
    let mut ok_runs = 0;
    let mut err_runs = 0;
    let mut failures: Vec<String> = Vec::new();
    for case in cases.as_array().into_iter().flatten() {
        let name = case["name"].as_str().unwrap_or_default();
        let ref_path = fixtures().join(format!("{name}.ref.json"));
        if !ref_path.exists() {
            continue;
        }
        let job: Job =
            serde_json::from_value(read_json(&fixtures().join(format!("{name}.job.json")))).unwrap_or_else(|e| panic!("{name}: {e}"));
        let r = read_json(&ref_path);
        let now_ms = r["now_ms"].as_i64().unwrap_or_default();
        compared += 1;
        let mut t = Tally::default();

        // 1. strenger Modus
        let strict = ResolveOptions { now_ms, last_solution: last_solution(case), strict: true };
        if let Some((kind, at, status)) = first_rejection(&r) {
            let got = resolve(&job, &strict);
            let hit = match (&got, kind) {
                (Err(ResolveError::Config { path, .. }), "config") => *path == at,
                (Err(ResolveError::Prediction { provider, .. }), "prediction") => *provider == at,
                (Err(ResolveError::Measurement { key, .. }), "measurement") => *key == at,
                _ => false,
            };
            if !hit {
                t.mismatches.push(format!("strict: expected rejection of {kind} {at}, got {:?}", got.err()));
            } else if let Err(e) = &got {
                // Gleicher HTTP-Status wie EOS (die Fassade meldet ihn DVhub, z. B. 400 statt 404).
                if i64::from(e.http_status()) != status {
                    t.mismatches.push(format!("strict: {kind} {at}: python status {status}, rust {} ({e})", e.http_status()));
                }
            }
        }

        // 2. nachsichtig = Python-Lauf
        let lenient = ResolveOptions { strict: false, ..strict };
        let got = resolve(&job, &lenient);
        let status = r["optimize_status"].as_i64().unwrap_or_default();
        let py_err = r["error"].as_str();
        match (&got, status, py_err) {
            (Err(ResolveError::Request(_)), 422, _) => err_runs += 1,
            (Err(ResolveError::Resolve(m)), 503, Some(pe)) => {
                err_runs += 1;
                let pe_msg = pe.split_once(": ").map_or(pe, |(_, m)| m);
                let same = if pe.starts_with("ValidationError") { pe_msg.lines().next() == m.lines().next() } else { pe_msg == m };
                if !same {
                    t.mismatches.push(format!("error message: python {pe_msg:?} rust {m:?}"));
                }
            }
            (Ok((params, run)), 503, None) if !r["params_typed"].is_null() => {
                ok_runs += 1;
                let rs = serde_json::to_value(params).unwrap_or(Value::Null);
                cmp_typed("params", &r["params_typed"], &rs, &mut t);
                let pr = &r["run"];
                cmp_typed("run.start_datetime", &pr["start_datetime"], &Value::String(run.start_datetime.to_rfc3339()), &mut t);
                cmp_typed(
                    "run.observation_datetime",
                    &pr["observation_datetime"],
                    &Value::String(run.observation_datetime.to_rfc3339()),
                    &mut t,
                );
                let mut g = serde_json::to_value(&run.genetic).unwrap_or(Value::Null);
                if let Value::Object(m) = &mut g {
                    m.insert("horizon".into(), Value::from(run.genetic.horizon()));
                }
                cmp_typed("run.genetic", &pr["genetic"], &g, &mut t);
                cmp_typed("run.prediction_hours", &pr["prediction_hours"], &Value::from(run.prediction_hours), &mut t);
                cmp_typed(
                    "run.direct_marketing_enabled",
                    &pr["direct_marketing_enabled"],
                    &Value::from(run.direct_marketing_enabled),
                    &mut t,
                );
                cmp_typed("run.timezone", &pr["timezone"], &Value::from(run.timezone.name()), &mut t);
                cmp_typed("run.ngen", &pr["ngen"], &serde_json::to_value(run.genetic.generations).unwrap_or(Value::Null), &mut t);
                cmp_typed("run.fixed_seed", &pr["fixed_seed"], &serde_json::to_value(run.genetic.seed).unwrap_or(Value::Null), &mut t);
                cmp_typed("run.start_hour", &pr["start_hour"], &Value::from(chrono::Timelike::hour(&run.start_datetime)), &mut t);
                for (k, v) in [
                    ("fallback_battery_charge_rates", &run.fallback_battery_charge_rates),
                    ("fallback_battery_grid_export_rates", &run.fallback_battery_grid_export_rates),
                    ("fallback_ev_charge_rates", &run.fallback_ev_charge_rates),
                ] {
                    cmp_typed(&format!("run.{k}"), &pr[k], &serde_json::to_value(v).unwrap_or(Value::Null), &mut t);
                }
            }
            _ => t.mismatches.push(format!(
                "outcome: python status {status} error {py_err:?}, rust {:?}",
                got.as_ref().map(|_| "Ok").map_err(|e| e.to_string())
            )),
        }

        // 3. GET /v1/config
        cmp_config("", &effective_config(&job), &r["config"], &mut t);

        println!(
            "{name}: {} floats, {} ints, {} strings, {} datetimes, {} mismatches",
            t.floats,
            t.ints,
            t.strings,
            t.datetimes,
            t.mismatches.len()
        );
        for m in t.mismatches.iter().take(8) {
            println!("    {m}");
        }
        if !t.mismatches.is_empty() {
            failures.push(format!("{name} ({} mismatches)", t.mismatches.len()));
        }
        total.floats += t.floats;
        total.ints += t.ints;
        total.strings += t.strings;
        total.datetimes += t.datetimes;
        total.mismatches.extend(t.mismatches);
    }
    println!(
        "TOTAL: {compared} jobs ({ok_runs} with parameters, {err_runs} rejected), {} floats, {} ints, {} strings, {} datetimes, {} mismatches",
        total.floats,
        total.ints,
        total.strings,
        total.datetimes,
        total.mismatches.len()
    );
    assert!(compared > 0, "keine Referenzen gefunden");
    assert!(failures.is_empty(), "Abweichungen: {failures:?}");
}

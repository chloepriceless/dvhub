//! Paritäts-Vergleich mit der Python-Referenz (`parity/core/dump_core.py`): P1 Einzelbewertungen,
//! P2 ganze Läufe mit festem Seed. Genutzt vom Werkzeug `eos-genetic-parity` und den Tests.

use std::path::Path;

use chrono::DateTime;
use chrono_tz::Tz;
use serde_json::{Value, json};

use crate::genetic;
use crate::numpy::NumericProfile;
use crate::params::GeneticOptimizationParameters;
use crate::settings::{GeneticSettings, RunConfig};
use crate::simulation::Evaluator;

fn read_json(p: &Path) -> Result<Value, String> {
    let t = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
    serde_json::from_str(&t).map_err(|e| format!("{}: {e}", p.display()))
}

fn parse_dt(s: Option<&str>, what: &str, tz: Tz) -> Result<DateTime<Tz>, String> {
    let s = s.ok_or_else(|| format!("run.json: {what} fehlt"))?;
    let d = DateTime::parse_from_rfc3339(s).map_err(|e| format!("run.json: {what} {s:?}: {e}"))?;
    Ok(if d.offset().local_minus_utc() == 0 { d.with_timezone(&chrono_tz::UTC) } else { d.with_timezone(&tz) })
}

/// Höchststand des Arbeitsspeichers (VmHWM, kB) aus /proc/self/status, falls vorhanden.
fn vm_hwm_kb() -> Option<u64> {
    let t = std::fs::read_to_string("/proc/self/status").ok()?;
    t.lines().find(|l| l.starts_with("VmHWM:"))?.split_whitespace().nth(1)?.parse().ok()
}

fn bits(x: f64) -> String {
    format!("{:016x}", x.to_bits())
}

fn opt_rates(v: &Value) -> Option<Vec<f64>> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
}

/// Wie [`try_load`], bricht bei ungültiger Eingabe ab (für Tests).
pub fn load(dir: &Path) -> (GeneticOptimizationParameters, RunConfig, Value) {
    try_load(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
}

/// Referenzlauf laden: Parameter, Laufkonfiguration, `run.json`.
pub fn try_load(dir: &Path) -> Result<(GeneticOptimizationParameters, RunConfig, Value), String> {
    let params =
        GeneticOptimizationParameters::from_json_value(read_json(&dir.join("params.json"))?).map_err(|e| format!("params: {e}"))?;
    let run = read_json(&dir.join("run.json"))?;
    let genetic: GeneticSettings = serde_json::from_value(run["genetic"].clone()).map_err(|e| format!("genetic: {e}"))?;
    let tz: Tz = run["timezone"].as_str().unwrap_or("Europe/Berlin").parse().map_err(|e| format!("tz: {e}"))?;
    let threads = std::env::var("EOS_GENETIC_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let cfg = RunConfig {
        genetic,
        prediction_hours: run["prediction_hours"].as_i64().unwrap_or(48),
        direct_marketing_enabled: run["direct_marketing_enabled"].as_bool().unwrap_or(false),
        timezone: tz,
        start_datetime: parse_dt(run["start_datetime"].as_str(), "start_datetime", tz)?,
        observation_datetime: parse_dt(run["observation_datetime"].as_str(), "observation_datetime", tz)?,
        fallback_battery_charge_rates: opt_rates(&run["fallback_battery_charge_rates"]),
        fallback_battery_grid_export_rates: opt_rates(&run["fallback_battery_grid_export_rates"]),
        fallback_ev_charge_rates: opt_rates(&run["fallback_ev_charge_rates"]),
        last_solution: None,
        dot_kernel: crate::numpy::DotKernel::detect(),
        threads,
    };
    Ok((params, cfg, run))
}

/// Ergebnis eines Falls, der nicht gerechnet werden konnte (statt Panik: wirkt auch mit
/// `panic = "abort"`, dem Release-Profil des Workspace).
fn fehler(dir: &Path, msg: String) -> Value {
    json!({"dir": dir.display().to_string(), "fehler": msg})
}

pub fn p1(dir: &Path, numeric: NumericProfile) -> Value {
    let (params, cfg, _) = match try_load(dir) {
        Ok(x) => x,
        Err(e) => return fehler(dir, e),
    };
    let (opt, _b) = match genetic::build(&params, &cfg, None, numeric) {
        Ok(x) => x,
        Err(e) => return fehler(dir, format!("build: {e}")),
    };
    let mut ev = Evaluator::new(&opt.rc);
    let text = match std::fs::read_to_string(dir.join("p1.jsonl")) {
        Ok(t) => t,
        Err(e) => return fehler(dir, format!("p1.jsonl: {e}")),
    };
    let (mut n, mut fit_eq, mut genome_eq, mut extra_eq) = (0u64, 0u64, 0u64, 0u64);
    let mut max_rel = 0.0f64;
    let mut first_mismatch: Vec<Value> = Vec::new();
    for (no, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let c: Value = match serde_json::from_str(line) {
            Ok(c) => c,
            Err(e) => return fehler(dir, format!("p1.jsonl Zeile {}: {e}", no + 1)),
        };
        let (Some(gin), Some(gout)) = (c["in"].as_array(), c["out"].as_array()) else {
            return fehler(dir, format!("p1.jsonl Zeile {}: in/out fehlt", no + 1));
        };
        let mut g: Vec<i64> = gin.iter().map(|v| v.as_i64().unwrap_or(0)).collect();
        let want_out: Vec<i64> = gout.iter().map(|v| v.as_i64().unwrap_or(0)).collect();
        let e = ev.evaluate(&opt.rc, &mut g);
        n += 1;
        let want_fit = f64::from_bits(u64::from_str_radix(c["fitness"].as_str().unwrap_or("0"), 16).unwrap_or(0));
        let ok_f = e.fitness.to_bits() == want_fit.to_bits();
        let ok_g = g == want_out;
        let want_extra: Option<Vec<String>> =
            c["extra"].as_array().map(|a| a.iter().map(|v| v.as_str().unwrap_or("").to_string()).collect());
        let got_extra: Option<Vec<String>> = e.extra.map(|x| vec![bits(x.0), bits(x.1), bits(x.2)]);
        let ok_x = want_extra == got_extra;
        fit_eq += u64::from(ok_f);
        genome_eq += u64::from(ok_g);
        extra_eq += u64::from(ok_x);
        if !ok_f {
            let rel = ((e.fitness - want_fit) / want_fit.abs().max(1e-300)).abs();
            if rel > max_rel {
                max_rel = rel;
            }
        }
        if (!ok_f || !ok_g || !ok_x) && first_mismatch.len() < 5 {
            first_mismatch
                .push(json!({"src": c["src"], "k": c["k"], "py": want_fit, "rs": e.fitness, "genome_eq": ok_g, "extra_eq": ok_x}));
        }
    }
    json!({"dir": dir.display().to_string(), "p1_n": n, "fitness_bitgleich": fit_eq, "genome_gleich": genome_eq,
           "extra_bitgleich": extra_eq, "max_rel": max_rel, "mismatches": first_mismatch,
           "profile": {"dot": numeric.dot.name(), "interp_fma": numeric.interp_fma}})
}

/// `TerminalValueResult.tail_plan` (Python: Floats als Bitmuster, Ganzzahlen/Texte wie geliefert).
fn cmp_tail_plan(want: &[Value], got: &[crate::curves::TailPlanSlot], out: &mut Vec<Value>) {
    if want.len() != got.len() {
        out.push(json!({"field": "tail_plan", "len_py": want.len(), "len_rs": got.len()}));
        return;
    }
    for (w, g) in want.iter().zip(got) {
        let floats = [
            ("hour_from_start", g.hour_from_start),
            ("decision_margin_euro", g.decision_margin_euro),
            ("soc_start_percentage", g.soc_start_percentage),
            ("soc_end_percentage", g.soc_end_percentage),
            ("pv_wh", g.pv_wh),
            ("load_wh", g.load_wh),
            ("grid_import_wh", g.grid_import_wh),
            ("grid_export_wh", g.grid_export_wh),
            ("battery_charge_wh", g.battery_charge_wh),
            ("battery_discharge_wh", g.battery_discharge_wh),
            ("import_price_euro_per_kwh", g.import_price_euro_per_kwh),
            ("feed_in_tariff_euro_per_kwh", g.feed_in_tariff_euro_per_kwh),
            ("slot_value_euro", g.slot_value_euro),
            ("remaining_value_euro", g.remaining_value_euro),
            ("ac_charge_factor", g.ac_charge_factor),
            ("battery_grid_export_factor", g.battery_grid_export_factor),
        ];
        let mut bad: Vec<&str> = floats.iter().filter(|(k, v)| w[*k].as_str() != Some(bits(*v).as_str())).map(|(k, _)| *k).collect();
        if w["slot"].as_u64() != Some(g.slot as u64) {
            bad.push("slot");
        }
        if w["action"].as_str() != Some(g.action.as_str()) {
            bad.push("action");
        }
        if w["alternative_action"].as_str() != Some(g.alternative_action.as_str()) {
            bad.push("alternative_action");
        }
        if w["dc_charge_allowed"].as_i64() != Some(i64::from(g.dc_charge_allowed)) {
            bad.push("dc_charge_allowed");
        }
        if w["discharge_allowed"].as_i64() != Some(i64::from(g.discharge_allowed)) {
            bad.push("discharge_allowed");
        }
        if !bad.is_empty() {
            out.push(json!({"field": "tail_plan", "slot": g.slot, "fields": bad,
                "py": {"action": w["action"], "alternative_action": w["alternative_action"]},
                "rs": {"action": g.action, "alternative_action": g.alternative_action}}));
            return;
        }
    }
}

fn cmp_series(name: &str, want: &Value, got: &[f64], out: &mut Vec<Value>) -> bool {
    let w: Vec<String> = want.as_array().map(|a| a.iter().map(|v| v.as_str().unwrap_or("").to_string()).collect()).unwrap_or_default();
    let g: Vec<String> = got.iter().map(|v| bits(*v)).collect();
    let ok = w == g;
    if !ok {
        let first = w.iter().zip(g.iter()).position(|(a, b)| a != b);
        out.push(json!({"field": name, "len_py": w.len(), "len_rs": g.len(), "first_diff": first}));
    }
    ok
}

pub fn p2(dir: &Path, compare: bool, numeric: NumericProfile) -> Value {
    let (params, cfg, run) = match try_load(dir) {
        Ok(x) => x,
        Err(e) => return fehler(dir, e),
    };
    let t0 = std::time::Instant::now();
    let sol = match genetic::optimize_ems(&params, &cfg, run["generations"].as_i64(), run["individuals"].as_i64(), numeric) {
        Ok(s) => s,
        Err(e) => return fehler(dir, format!("run: {e}")),
    };
    let el = t0.elapsed().as_secs_f64();
    let h = &sol.fitness_history;
    let mut summary = json!({"dir": dir.display().to_string(), "el_s": el, "evaluations": sol.evaluations,
        "best": h.min.last(), "cache_hits": h.cache_hits, "cache_misses": h.cache_misses,
        "net_euro": sol.result.total_cost - sol.result.total_revenue - sol.terminal_value.credited_euro,
        "profile": {"dot": numeric.dot.name(), "interp_fma": numeric.interp_fma},
        "threads": cfg.threads, "vm_hwm_kb": vm_hwm_kb(), "local_grid_limit_candidates": h.local_grid_limit_candidates, "eval_s": sol.eval_seconds, "prof_s": sol.profile_seconds});
    if !compare {
        return summary;
    }
    let want = match read_json(&dir.join("result.json")) {
        Ok(w) => w,
        Err(e) => return fehler(dir, e),
    };
    let fh = &want["fitness_history"];
    let mut diffs: Vec<Value> = Vec::new();
    let f64s =
        |v: &Value| -> Vec<f64> { v.as_array().map(|a| a.iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect()).unwrap_or_default() };
    let i64s = |v: &Value| -> Vec<i64> { v.as_array().map(|a| a.iter().map(|x| x.as_i64().unwrap_or(-1)).collect()).unwrap_or_default() };
    let mut check_f = |name: &str, py: Vec<f64>, rs: &[f64]| {
        if py.len() != rs.len() || py.iter().zip(rs).any(|(a, b)| a.to_bits() != b.to_bits()) {
            let first = py.iter().zip(rs).position(|(a, b)| a.to_bits() != b.to_bits());
            diffs.push(json!({"field": name, "len_py": py.len(), "len_rs": rs.len(), "first_diff": first}));
        }
    };
    check_f("min", f64s(&fh["min"]), &h.min);
    check_f("avg", f64s(&fh["avg"]), &h.avg);
    check_f("max", f64s(&fh["max"]), &h.max);
    check_f("diversity", f64s(&fh["diversity"]), &h.diversity);
    let check_i = |name: &str, py: Vec<i64>, rs: &[i64], diffs: &mut Vec<Value>| {
        if py != rs {
            let first = py.iter().zip(rs).position(|(a, b)| a != b);
            diffs.push(json!({"field": name, "len_py": py.len(), "len_rs": rs.len(), "first_diff": first}));
        }
    };
    check_i("stagnation", i64s(&fh["stagnation"]), &h.stagnation, &mut diffs);
    check_i("immigrants", i64s(&fh["immigrants"]), &h.immigrants, &mut diffs);
    check_i("restart", i64s(&fh["restart"]), &h.restart, &mut diffs);
    check_i("start_solution", i64s(&want["start_solution"]), &sol.start_solution, &mut diffs);
    let fc = &fh["fitness_cache"];
    if fc["hits"].as_u64() != Some(h.cache_hits)
        || fc["misses"].as_u64() != Some(h.cache_misses)
        || fc["keys"].as_u64() != Some(h.cache_keys as u64)
    {
        diffs.push(json!({"field": "fitness_cache", "py": fc, "rs": [h.cache_hits, h.cache_misses, h.cache_keys]}));
    }
    let ls = &fh["local_search"];
    if ls["evaluations"].as_i64() != Some(h.local_evaluations) || ls["improvements"].as_i64() != Some(h.local_improvements) {
        diffs.push(json!({"field": "local_search", "py": ls, "rs": [h.local_evaluations, h.local_improvements]}));
    }
    cmp_series("ac_charge", &want["ac_charge"], &sol.ac_charge, &mut diffs);
    cmp_series("dc_charge", &want["dc_charge"], &sol.dc_charge, &mut diffs);
    cmp_series("discharge_allowed", &want["discharge_allowed"], &sol.discharge_allowed, &mut diffs);
    cmp_series("battery_grid_export_factor", &want["battery_grid_export_factor"], &sol.battery_grid_export_factor, &mut diffs);
    // Auch „nur eine Seite liefert eine E-Auto-Reihe“ ist eine Abweichung (z. B. E: Python optimiert
    // ein E-Auto mit erreichtem Ziel weiter, wenn Wertstufen Luft lassen).
    match (&sol.ev_charge_hours_float, want["ev_charge_hours_float"].is_null()) {
        (Some(evf), false) => {
            cmp_series("ev_charge_hours_float", &want["ev_charge_hours_float"], evf, &mut diffs);
        }
        (None, true) => {}
        (rs, _) => {
            diffs.push(
                json!({"field": "ev_charge_hours_float", "py_null": want["ev_charge_hours_float"].is_null(), "rs_none": rs.is_none()}),
            );
        }
    }
    // D (#1531): mit Netzbezugsgrenze liefert Python je Slot die Energie der Spitzenkappung
    // (`peak_shaving_wh_per_hour`, dump_core.py → `peak_shaving_wh`), ohne Grenze `null`. Auch „nur
    // eine Seite hat die Reihe“ ist eine Abweichung.
    match (&sol.result.peak_shaving, want["peak_shaving_wh"].is_null()) {
        (Some(ps), false) => {
            cmp_series("peak_shaving_wh", &want["peak_shaving_wh"], ps, &mut diffs);
        }
        (None, true) => {}
        (rs, _) => {
            diffs.push(json!({"field": "peak_shaving_wh", "py_null": want["peak_shaving_wh"].is_null(), "rs_none": rs.is_none()}));
        }
    }
    cmp_series("grid_consumption_wh", &want["grid_consumption_wh"], &sol.result.import, &mut diffs);
    cmp_series("battery_soc", &want["battery_soc"], &sol.result.soc, &mut diffs);
    for (name, got) in [
        ("total_costs", sol.result.total_cost),
        ("total_revenue", sol.result.total_revenue),
        ("total_losses", sol.result.total_losses),
        ("tv_credited", sol.terminal_value.credited_euro),
    ] {
        if want[name].as_str() != Some(bits(got).as_str()) {
            diffs.push(json!({"field": name, "py": want[name], "rs": bits(got)}));
        }
    }
    if let Some(py_plan) = want["tail_plan"].as_array() {
        cmp_tail_plan(py_plan, &sol.terminal_value.tail_plan, &mut diffs);
    }
    let py_net = want["net_euro"].as_f64().unwrap_or(f64::NAN);
    summary["py_net_euro"] = json!(py_net);
    summary["py_el_s"] = want["elapsed_s"].clone();
    summary["bitgleich"] = json!(diffs.is_empty());
    summary["diffs"] = json!(diffs);
    summary
}

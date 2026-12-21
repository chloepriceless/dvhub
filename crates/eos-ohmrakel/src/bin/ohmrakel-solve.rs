//! Brücke für den Python-Server von OHMRAKEL42 (Weg B: Rust-Kern im Python-EOS).
//!
//! Liest eine Suchaufgabe als JSON von stdin und schreibt das Ergebnis der Suche als JSON nach stdout:
//!
//! ```text
//! ein:  {"schema": 1, "problem": …, "objective_settings": …, "search_settings": …, "search_space": …,
//!        "start": Plan oder null, "affected": [[Art, Index], …], "threads": Zahl oder null}
//! aus:  {"schema": 1, "plan": …, "objective": …, "start_objective": …, "trace": […], "stats": {…}, "violations": Zahl}
//! ```
//!
//! Zahlen und Felder wie in den Aufnahmen (`dump_fixtures.py`): Gleitkommazahlen als Text in Pythons kürzester
//! Schreibweise (`NaN`, `Infinity`), mehrdimensionale Felder als `{"shape": […], "data": […]}`. Python rechnet
//! Simulation und Zielwert aus dem Plan selbst nach und vergleicht den Zielwert bitgleich.
//!
//! Exit 0: gerechnet. 3: von Rust nicht unterstützt (`check_supported`), Python rechnet selbst. 2: Lese- oder
//! Rechenfehler, Python rechnet ebenfalls selbst und meldet ihn.
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::ExitCode;

use serde_json::{Map, Value, json};

use eos_ohmrakel::arr::Arr2;
use eos_ohmrakel::io::{
    Obj, Res, device_ref, list, objective_settings, option, planning_problem, read_plan, search_settings, search_space, size,
};
use eos_ohmrakel::kernel::problem::Plan;
use eos_ohmrakel::objective::{Objective, ObjectiveBreakdown};
use eos_ohmrakel::search::search::{DeviceSearch, SearchResult};

/// Gleitkommazahl wie Pythons `repr` (kürzeste Schreibweise, die genau zurückgelesen wird).
fn num(x: f64) -> Value {
    if x.is_nan() {
        return Value::String("NaN".into());
    }
    if x.is_infinite() {
        return Value::String(if x > 0.0 { "Infinity" } else { "-Infinity" }.into());
    }
    Value::String(py_repr(x))
}

/// Pythons `repr(float)`: kürzeste Ziffernfolge, Festkomma für Exponenten -4 bis 15, sonst `1.5e-07`/`1e+16`.
fn py_repr(x: f64) -> String {
    let sci = format!("{x:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let (sign, mantissa) = mantissa.strip_prefix('-').map_or(("", mantissa), |m| ("-", m));
    if (-4..16).contains(&exp) {
        let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
        let n = digits.len() as i32;
        let body = if exp >= n - 1 {
            format!("{digits}{}.0", "0".repeat((exp - (n - 1)) as usize))
        } else if exp >= 0 {
            let (a, b) = digits.split_at((exp + 1) as usize);
            format!("{a}.{b}")
        } else {
            format!("0.{}{digits}", "0".repeat((-exp - 1) as usize))
        };
        format!("{sign}{body}")
    } else {
        format!("{sign}{mantissa}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    }
}

#[cfg(test)]
mod tests {
    use super::py_repr;

    #[test]
    fn like_python_repr() {
        for (x, want) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (0.1, "0.1"),
            (123.456, "123.456"),
            (1e-4, "0.0001"),
            (1e-5, "1e-05"),
            (2.883100554317276e-7, "2.883100554317276e-07"),
            (1e16, "1e+16"),
            (1.5e16, "1.5e+16"),
            (9999999999999998.0, "9999999999999998.0"),
            (-0.00012, "-0.00012"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (100.0, "100.0"),
            (0.3, "0.3"),
        ] {
            assert_eq!(py_repr(x), want, "{x:e}");
        }
    }
}

fn arr_f(a: &Arr2<f64>) -> Value {
    json!({"shape": [a.rows, a.cols], "data": a.data.iter().map(|&x| num(x)).collect::<Vec<_>>()})
}

fn arr_i(a: &Arr2<i64>) -> Value {
    json!({"shape": [a.rows, a.cols], "data": a.data})
}

fn plan_json(plan: &Plan) -> Value {
    json!({
        "battery_grid_charge": arr_f(&plan.battery_grid_charge),
        "battery_discharge_limit": arr_f(&plan.battery_discharge_limit),
        "battery_pv_charge": arr_f(&plan.battery_pv_charge),
        "battery_export": arr_f(&plan.battery_export),
        "vehicle_charge": arr_f(&plan.vehicle_charge),
        "appliance_starts": arr_i(&plan.appliance_starts),
        // Ohne Wärmegeräte leer; damit taugt der Plan wieder als Startplan einer Anfrage.
        "thermal_heat_w": arr_f(&plan.thermal_heat_w),
    })
}

fn breakdown_json(b: &ObjectiveBreakdown) -> Value {
    json!({
        "balance_eur": num(b.balance_eur), "terminal_value_eur": num(b.terminal_value_eur),
        "vehicle_target_penalty_eur": num(b.vehicle_target_penalty_eur),
        "full_charge_penalty_eur": num(b.full_charge_penalty_eur),
        "ac_break_even_penalty_eur": num(b.ac_break_even_penalty_eur),
        "import_limit_penalty_eur": num(b.import_limit_penalty_eur), "total_eur": num(b.total_eur),
        "comfort_penalty_eur": num(b.comfort_penalty_eur), "protection_penalty_eur": num(b.protection_penalty_eur),
        "heat_terminal_eur": num(b.heat_terminal_eur), "vehicle_value_eur": num(b.vehicle_value_eur),
        "reserve_penalty_eur": num(b.reserve_penalty_eur),
    })
}

fn counts(m: &BTreeMap<String, usize>) -> Value {
    Value::Object(m.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<Map<_, _>>())
}

fn floats(m: &BTreeMap<String, f64>) -> Value {
    Value::Object(m.iter().map(|(k, &v)| (k.clone(), num(v))).collect::<Map<_, _>>())
}

fn result_json(found: &SearchResult) -> Value {
    let s = &found.stats;
    json!({
        "schema": 1,
        "plan": plan_json(&found.plan),
        "objective": breakdown_json(&found.objective),
        "start_objective": breakdown_json(&found.start_objective),
        "trace": found.trace.iter().map(|&x| num(x)).collect::<Vec<_>>(),
        "violations": found.violations.len(),
        "stats": {
            "passes": s.passes, "accepted": counts(&s.accepted), "rejected": counts(&s.rejected),
            "unchanged": counts(&s.unchanged), "pruned": counts(&s.pruned), "excess_eur": floats(&s.excess_eur),
            "excess_max_eur": floats(&s.excess_max_eur), "clipped_slots": s.clipped_slots, "seconds": floats(&s.seconds),
            "full_simulations": s.full_simulations, "partial_simulations": s.partial_simulations, "stop": s.stop,
            "starts": s.starts, "winner": s.winner,
        },
    })
}

enum Failure {
    Unsupported(String),
    Error(String),
}

fn run(text: &str) -> Result<Value, Failure> {
    let value: Value = serde_json::from_str(text).map_err(|e| Failure::Error(format!("JSON: {e}")))?;
    let read = || -> Res<_> {
        let o = Obj::new(&value, "$")?;
        let schema = o.get("schema", size)?;
        if schema != 1 {
            return Err(format!("Schema {schema} wird nicht unterstützt"));
        }
        let problem = o.get("problem", planning_problem)?;
        let settings = o.get("objective_settings", objective_settings)?;
        let search = o.get("search_settings", search_settings)?;
        let space = o.get("search_space", search_space)?;
        let start = o.get("start", option(read_plan))?;
        let affected = o.get("affected", list(device_ref))?;
        let threads = o.get("threads", option(size))?;
        o.finish()?;
        Ok((problem, settings, search, space, start, affected, threads))
    };
    let (problem, settings, search, space, start, affected, threads) = read().map_err(Failure::Error)?;
    problem.check_supported().map_err(Failure::Unsupported)?;
    let objective = Objective::new(&problem, Some(settings)).map_err(Failure::Error)?;
    let mut device_search = DeviceSearch::new(&problem, &objective, Some(space), Some(search)).map_err(Failure::Error)?;
    device_search.threads = match threads {
        Some(0) | None => None,
        Some(n) => Some(n),
    };
    let found = device_search.solve(start.as_ref(), &affected).map_err(Failure::Error)?;
    Ok(result_json(&found))
}

fn main() -> ExitCode {
    let mut text = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut text) {
        eprintln!("ohmrakel-solve: stdin: {e}");
        return ExitCode::from(2);
    }
    match run(&text) {
        Ok(out) => {
            let mut stdout = std::io::stdout().lock();
            if writeln!(stdout, "{out}").and_then(|()| stdout.flush()).is_err() {
                return ExitCode::from(2);
            }
            ExitCode::SUCCESS
        }
        Err(Failure::Unsupported(e)) => {
            eprintln!("ohmrakel-solve: nicht unterstützt: {e}");
            ExitCode::from(3)
        }
        Err(Failure::Error(e)) => {
            eprintln!("ohmrakel-solve: {e}");
            ExitCode::from(2)
        }
    }
}

//! Regelwerte wie Node (A-P09-14): `getOptimizationSolution`, `pullSchedule`, `pullGridSetpoints` und
//! `releasedEosGridSlots` gegen Golden-Fälle aus Node 84694cce (`testdata/gen-adapter.mjs`). Eingaben sind echte
//! OHMRAKEL42-Antworten (Aufnahmen `testdata/ohm-engine/` bzw. `DVHUB_OHM_REC_DIR`) mit Varianten von Konfig,
//! Zustand, Netzstrom-Sperre und Manipulationen (fehlende Werte, alter Plan, verschobener Start, Schwellen).
//! Im Repo: `testdata/vectors/eos-adapter.jsonl` (7 Aufnahmen × 6 Varianten); voller Satz über
//! `DVHUB_ADAPTER_GOLDEN` (Datei) + `DVHUB_OHM_REC_DIR`.
//!
//! Verglichen wird alles: Zeilen, Slots, Regelwerte, freigegebene Slots, Protokoll, Zustand danach. Zahlen gleich als
//! f64 (Ganzzahl und Gleitkomma gelten als gleich, wenn der Wert gleich ist).

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use dvhub_optimizer::eos_adapter::{AdapterIo, DEFAULT_BAND_W, EosAdapter, pull_grid_setpoints, released_eos_grid_slots};
use serde_json::{Value, json};

/// Bausteine aus `dvhub-ev` an der Port-Grenze (echte `dvhub_ev`-Funktionen, nur im Test).
struct Ev;
impl dvhub_core::ports::EvPlanInput for Ev {
    fn items(&self) -> Vec<dvhub_core::ports::EvPlanItem> {
        Vec::new()
    }
    fn bridge_config(&self, cfg: &Value) -> Value {
        dvhub_ev::eos_evcc_bridge::resolve_evcc_bridge_config(cfg).to_value()
    }
    fn power_to_current_a(&self, power_w: f64, bc: &Value) -> Option<f64> {
        Some(dvhub_ev::eos_evcc_bridge::power_to_current_a(power_w, &dvhub_ev::eos_evcc_bridge::BridgeConfig::from_value(bc)))
    }
}

fn diff(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    if out.len() > 20 {
        return;
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            if x != y {
                out.push(format!("{path}: rust {x:?} node {y:?}"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(&format!("{path}/{k}"), p, q, out),
                    (p, q) => out.push(format!("{path}/{k}: rust {:?} node {:?}", p.map(|_| "da"), q)),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{path}: Länge rust {} node {}", x.len(), y.len()));
                return;
            }
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                diff(&format!("{path}[{i}]"), p, q, out);
            }
        }
        _ => {
            if a != b {
                out.push(format!("{path}: rust {a} node {b}"));
            }
        }
    }
}

/// Dieselben Manipulationen wie `tamper` in gen-adapter.mjs.
fn tamper(solution: &mut Value, plan: &mut Value, ops: &[Value]) {
    for op in ops {
        let keys: Vec<String> =
            solution.pointer("/solution/data").and_then(Value::as_object).map(|m| m.keys().cloned().collect()).unwrap_or_default();
        let idx = |op: &Value| op["index"].as_u64().unwrap() as usize % keys.len().max(1);
        match op["op"].as_str().unwrap() {
            "null_solution" => {
                if let Some(k) = keys.get(idx(op)) {
                    solution["solution"]["data"][k][op["field"].as_str().unwrap()] = Value::Null;
                }
            }
            "null_prediction" => {
                if let Some(k) = keys.get(idx(op))
                    && solution.pointer(&format!("/prediction/data/{k}")).is_some()
                {
                    solution["prediction"]["data"][k][op["field"].as_str().unwrap()] = Value::Null;
                }
            }
            "drop_prediction" => {
                if let Some(k) = keys.get(idx(op))
                    && let Some(m) = solution.pointer_mut("/prediction/data").and_then(Value::as_object_mut)
                {
                    m.shift_remove(k);
                }
            }
            "legacy" => {
                solution["id"] = json!("legacy-solution");
                solution.as_object_mut().unwrap().shift_remove("comment");
                plan["id"] = json!("legacy-plan");
                plan.as_object_mut().unwrap().shift_remove("comment");
            }
            "plan_drop_factor" => {
                let list = plan["instructions"].as_array_mut().unwrap();
                if let Some(x) = list.iter_mut().find(|x| {
                    x["type"] == "FRBCInstruction" && x.get("actuator_id").and_then(Value::as_str).unwrap_or("").starts_with("battery")
                }) {
                    x.as_object_mut().unwrap().shift_remove("operation_mode_factor");
                }
            }
            "threshold" => {
                for x in plan["instructions"].as_array_mut().unwrap() {
                    if x["type"] == "FRBCInstruction" {
                        x["peak_shaving_threshold_w"] = op["w"].clone();
                    }
                }
            }
            "no_generated" => {
                solution.as_object_mut().unwrap().shift_remove("generated_at");
            }
            other => panic!("unbekannte Manipulation {other}"),
        }
    }
}

fn reply(rec: &Value, path: &str) -> Value {
    rec["exchange"].as_array().unwrap().iter().find(|e| e["method"] == "GET" && e["path"] == path).unwrap()["reply"].clone()
}

fn logs_json(logs: &[(String, Value)]) -> Value {
    Value::Array(logs.iter().map(|(t, d)| json!({"type": t, "data": d})).collect())
}

/// Einen Golden-Fall abspielen; Rückgabe: Abweichungen.
fn play(case: &Value, rec_dirs: &[PathBuf]) -> Vec<String> {
    if case["direct"] == true {
        return play_direct(case);
    }
    let name = case["rec"].as_str().unwrap();
    let file = rec_dirs.iter().map(|d| d.join(format!("{name}.json"))).find(|p| p.exists()).unwrap();
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let mut solution = reply(&rec, "/v1/energy-management/optimization/solution");
    let mut plan = reply(&rec, "/v1/energy-management/plan");
    tamper(&mut solution, &mut plan, case["ops"].as_array().unwrap());
    let cfg = case["cfg"].clone();
    let mut state = case["state"].clone();
    let now = case["now"].as_f64().unwrap();
    let mut held = None;
    let mut logs = Vec::new();
    let mut adapter = EosAdapter::new();
    let (sol, schedule) = {
        let mut io = AdapterIo {
            state: &mut state,
            cfg: &cfg,
            plan_cfg: &cfg,
            now_ms: now,
            locked: case["locked"] == true,
            peak_target: None,
            held: &mut held,
            ev: &Ev,
            logs: &mut logs,
        };
        let sol = adapter.get_optimization_solution(&mut io, Some(&solution), 800);
        let schedule = adapter.pull_schedule(&mut io, Some(&plan), sol.as_ref());
        (sol, schedule)
    };
    let opt = state.get_mut("optimizer").unwrap();
    let setpoints = pull_grid_setpoints(sol.as_ref(), schedule.as_deref(), DEFAULT_BAND_W, &cfg, opt, now);
    let released = released_eos_grid_slots(setpoints.as_deref().unwrap_or(&[]), &cfg);
    let mut off = cfg.clone();
    off["optimizer"]["allowGridCharge"] = json!(false);
    let released_off = released_eos_grid_slots(setpoints.as_deref().unwrap_or(&[]), &off);
    let o = &state["optimizer"];
    let got = json!({
        "solution": sol,
        "schedule": schedule,
        "setpoints": setpoints,
        "released": released,
        "releasedOff": released_off,
        "logs": logs_json(&logs),
        "after": {
            "eosOhm": o.get("eosOhm").cloned().unwrap_or(Value::Null),
            "eosPlan": o.get("eosPlan").cloned().unwrap_or(Value::Null),
            "eosUnknownPlanCutoffs": o.get("eosUnknownPlanCutoffs").cloned().unwrap_or(Value::Null),
        },
    });
    // Gewollte Abweichung A-P09-56: Fehlt die Entladeleistung, gilt die Ladeleistung. Node nahm im Zeitplan fest 5000 W.
    let mut want = case.clone();
    let power = |k: &str| cfg["optimizer"][k].as_f64().filter(|w| *w != 0.0);
    if let (Some(charge), None) = (power("maxChargeW"), power("maxDischargeW")) {
        for slot in want["schedule"].as_array_mut().into_iter().flatten() {
            if let Some(w) = slot["powerW"].as_f64().filter(|w| *w < 0.0) {
                slot["powerW"] = json!(w / 5000.0 * charge);
            }
        }
    }
    let mut out = Vec::new();
    for key in ["solution", "schedule", "setpoints", "released", "releasedOff", "logs", "after"] {
        diff(&format!("{name}/v{}/{key}", case["variant"]), &got[key], &want[key], &mut out);
    }
    out
}

/// Direkter Fall: `pullGridSetpoints(band, {solution, planSlots})` auf einer handgebauten Lösung.
fn play_direct(case: &Value) -> Vec<String> {
    let mut state = case["state"].clone();
    let band = case["band"].as_f64().unwrap_or(DEFAULT_BAND_W);
    let slots = case["planSlots"].as_array().cloned();
    let got = pull_grid_setpoints(
        Some(&case["solution"]),
        slots.as_deref(),
        band,
        &case["cfg"],
        state.get_mut("optimizer").unwrap(),
        case["now"].as_f64().unwrap(),
    );
    let mut out = Vec::new();
    let name = format!("direkt{}", case["case"]);
    diff(&format!("{name}/setpoints"), &json!(got), &case["setpoints"], &mut out);
    let after = state["optimizer"].get("eosUnknownPlanCutoffs").cloned().unwrap_or(Value::Null);
    diff(&format!("{name}/after"), &after, &case["after"]["eosUnknownPlanCutoffs"], &mut out);
    out
}

fn run_file(golden: &std::path::Path, rec_dirs: &[PathBuf]) -> usize {
    let text = std::fs::read_to_string(golden).unwrap();
    let mut bad = Vec::new();
    let mut bad_idx = Vec::new();
    let mut n = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let case: Value = serde_json::from_str(line).unwrap();
        n += 1;
        let d = play(&case, rec_dirs);
        if !d.is_empty() {
            bad.push(d.join("\n"));
            bad_idx.push((n - 1).to_string());
        }
    }
    // Ausdünnen des Repo-Satzes: welche Fälle eine Hand-Mutation erkennen (Zeilennummern ab 0).
    if let Ok(out) = std::env::var("DVHUB_ADAPTER_FAILS") {
        std::fs::write(out, bad_idx.join("\n")).unwrap();
    }
    assert!(
        bad.is_empty(),
        "{} von {n} Fällen weichen ab:\n{}",
        bad.len(),
        bad.iter().take(4).cloned().collect::<Vec<_>>().join("\n---\n")
    );
    n
}

fn testdata() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata")
}

#[test]
fn regelwerte_wie_node_aufnahmen_im_repo() {
    let n = run_file(&testdata().join("vectors/eos-adapter.jsonl"), &[testdata().join("ohm-engine")]);
    assert!(n >= 77, "{n} Fälle");
}

#[test]
fn regelwerte_wie_node_voller_satz() {
    let (Ok(golden), Ok(dir)) = (std::env::var("DVHUB_ADAPTER_GOLDEN"), std::env::var("DVHUB_OHM_REC_DIR")) else {
        eprintln!("DVHUB_ADAPTER_GOLDEN/DVHUB_OHM_REC_DIR nicht gesetzt – voller Satz übersprungen");
        return;
    };
    let n = run_file(std::path::Path::new(&golden), &[PathBuf::from(dir)]);
    eprintln!("{n} Fälle gleich");
}

/// Ausgeführte Auto-Leistung je Stufe über den Port aus `dvhub-ev` (A-P09-16) gegen Node (`testdata/gen-ev-exec.mjs`).
#[test]
fn auto_leistung_je_stufe_wie_node() {
    let text = std::fs::read_to_string(testdata().join("vectors/eos-ev-exec.jsonl")).unwrap();
    let mut n = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let c: Value = serde_json::from_str(line).unwrap();
        let bc = dvhub_core::ports::EvPlanInput::bridge_config(&Ev, &c["cfg"]);
        let got = dvhub_optimizer::eos_adapter::ev_exec_w(&Ev, &bc, c["rate"].as_f64().unwrap());
        assert_eq!(got, c["w"].as_f64().unwrap(), "{line}");
        n += 1;
    }
    assert!(n >= 1000, "{n}");
}

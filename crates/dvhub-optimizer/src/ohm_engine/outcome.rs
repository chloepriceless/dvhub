//! Ergebnis eines Laufs wie `optimization/solution.py` (`solution_frames`, `optimization_solution_of`,
//! `energy_management_plan_of`, `build_outcome`, `terminal_value_of`, `vehicle_target_warnings`).
//!
//! Abweichungen (A-P09-13): Kennungen der Anweisungen sind fortlaufend statt UUID; die Antwort auf `POST /v1/optimize`
//! trägt nur, was DVhub liest (`start_solution` null: OHMRAKEL hat keinen Genom-Warmstart; `start_solution_datetime` ist
//! seit EOS v0.4.2 (#1721) der Beginn des Rasters wie in Python `configured_response`).

use eos_ohmrakel::kernel::problem::{Plan, PlanningProblem};
use eos_ohmrakel::kernel::simulate::SimulationResult;
use eos_ohmrakel::objective::{Objective, ObjectiveBreakdown};
use eos_ohmrakel::search::discharge_allowed::ReserveSlots;
use eos_ohmrakel::search::search::SearchResult;
use eos_ohmrakel::tailvalue::{tail_diagnostics, tail_plan};
use eos_ohmrakel::terminalvalue::interpolate;
use serde_json::{Map, Value, json};

use super::resolve::{Task, local_iso};

/// Betriebsarten (`BatteryOperationMode`), Reihenfolge der Spalten.
pub const MODES: [&str; 13] = [
    "IDLE",
    "SELF_CONSUMPTION",
    "NON_EXPORT",
    "PEAK_SHAVING",
    "GRID_SUPPORT_EXPORT",
    "GRID_SUPPORT_IMPORT",
    "FREQUENCY_REGULATION",
    "RAMP_RATE_CONTROL",
    "RESERVE_BACKUP",
    "OUTAGE_SUPPLY",
    "FORCED_CHARGE",
    "FORCED_DISCHARGE",
    "FAULT",
];
const LEVEL_TOLERANCE: f64 = 1e-9;

/// Spalten der Lösung (`HOUSE_COLUMNS`) und der Prognose (`FORECAST_COLUMNS`), die zu keinem Gerät gehören.
const HOUSE_COLUMNS: [&str; 11] = [
    "load_energy_wh",
    "grid_feedin_energy_wh",
    "grid_consumption_energy_wh",
    "costs_amt",
    "revenue_amt",
    "losses_energy_wh",
    "genetic_ac_charge_factor",
    "genetic_dc_charge_factor",
    "genetic_discharge_allowed_factor",
    "genetic_battery_grid_export_allowed_factor",
    "genetic_ev_charge_factor",
];
const FORECAST_COLUMNS: [&str; 5] =
    ["pvforecast_ac_energy_wh", "loadforecast_energy_wh", "elec_price_amt_kwh", "feed_in_tariff_amt_kwh", "weather_air_temp_celcius"];
/// Spalten der Prognose je Wärmequelle (`HEAT_SOURCE_COLUMNS`).
const HEAT_SOURCE_COLUMNS: [&str; 5] =
    ["planned_heat_w", "presence_probability", "presence_comfort_weight", "planned_electric_w", "room_temperature_c"];
/// `ApplianceOperationMode`.
const APPLIANCE_MODES: [&str; 8] = ["OFF", "RUN", "DEFER", "PAUSE", "RESUME", "LIMIT_POWER", "FORCED_RUN", "FAULT"];

/// Python `repr` einer Zeichenkette.
fn py_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `output_names` (EOS d461b80d `solution.py`): je Tabelle (Steuerung, Lösung, Prognose) die Namen der Ergebnisse mit
/// dem Gerät, dem sie gehören (leer = Haus).
fn output_names(batteries: &[String], vehicles: &[String], appliances: &[String], heat_sources: &[String]) -> [Vec<(String, String)>; 3] {
    let modes = |device: &str, all: &[&str]| -> Vec<(String, String)> {
        all.iter()
            .flat_map(|mode| ["op_mode", "op_factor"].map(|part| (device.to_string(), format!("{device}_{}_{part}", mode.to_lowercase()))))
            .collect()
    };
    let house = |names: &[&str]| -> Vec<(String, String)> {
        std::iter::once("date_time").chain(names.iter().copied()).map(|n| (String::new(), n.to_string())).collect()
    };
    let mut controls = Vec::new();
    let mut solution = house(&HOUSE_COLUMNS);
    let mut prediction = house(&FORECAST_COLUMNS);
    for d in batteries {
        for part in ["grid_charge", "discharge_limit", "pv_charge", "export"] {
            controls.push((d.clone(), format!("{d}_{part}")));
        }
        solution.push((d.clone(), format!("{d}_soc_factor")));
        solution.extend(modes(d, &MODES));
    }
    for d in vehicles {
        controls.push((d.clone(), format!("{d}_charge")));
        for part in ["soc_factor", "energy_wh"] {
            solution.push((d.clone(), format!("{d}_{part}")));
        }
        solution.extend(modes(d, &MODES));
    }
    for d in appliances {
        controls.push((d.clone(), format!("{d}_starts")));
        solution.push((d.clone(), format!("{d}_energy_wh")));
        solution.extend(modes(d, &APPLIANCE_MODES));
    }
    for d in heat_sources {
        controls.push((d.clone(), format!("{d}_heat_w")));
        for part in HEAT_SOURCE_COLUMNS {
            prediction.push((d.clone(), format!("{d}_{part}")));
        }
    }
    [controls, solution, prediction]
}

/// `check_output_names` (EOS d461b80d `solution.py`, aufgerufen zu Beginn von `run_planning`): Kein Gerät darf die
/// Ergebnisse eines anderen oder des Hauses überschreiben, etwa das Netzladen des Akkus `bat` und das Laden des
/// Fahrzeugs `bat_grid`.
pub fn check_output_names(batteries: &[String], vehicles: &[String], appliances: &[String], heat_sources: &[String]) -> Result<(), String> {
    for names in output_names(batteries, vehicles, appliances, heat_sources) {
        let mut owners: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        for (device, name) in names {
            if let Some(owner) = owners.get(&name) {
                let ids: Vec<String> = [owner.as_str(), device.as_str()].iter().filter(|d| !d.is_empty()).map(|d| py_repr(d)).collect();
                return Err(format!(
                    "The results of the device {} would overwrite others: the name {} is not unique. Change a device id.",
                    ids.join(" and "),
                    py_repr(&name)
                ));
            }
            owners.insert(name, device);
        }
    }
    Ok(())
}

/// `battery_operation` (EOS v0.4.2): `carries_pv_limit` = die Anweisungen des Akkus tragen die PV-Obergrenze als Leistung (#1692).
pub fn battery_operation(g: f64, d: f64, p: f64, e: f64, carries_pv_limit: bool) -> Result<(&'static str, f64), String> {
    let pv_on = p > LEVEL_TOLERANCE;
    let pv_full = p > 1.0 - LEVEL_TOLERANCE;
    if g > 0.0 {
        if d > 0.0 || e > 0.0 || !pv_full {
            return Err(format!(
                "Grid charging together with discharging, export or limited PV charging is illegal (g={g}, d={d}, p={p}, e={e})."
            ));
        }
        return Ok(("FORCED_CHARGE", g));
    }
    if e > 0.0 {
        if pv_on || (d - 1.0).abs() > LEVEL_TOLERANCE {
            return Err(format!(
                "No operation mode carries export with PV charging on or with a discharge ceiling below 1 (d={d}, p={p}, e={e})."
            ));
        }
        return Ok(("GRID_SUPPORT_EXPORT", e));
    }
    if pv_on && !pv_full && !carries_pv_limit {
        return Err(format!("No operation mode carries a PV charge limit (p={p}); set adapter_supports_pv_charge_limit of the battery."));
    }
    if d > 0.0 {
        if !pv_on && !carries_pv_limit {
            return Err(format!(
                "No operation mode carries discharging with PV charging switched off (d={d}); disable pv_charge_switchable of the battery."
            ));
        }
        return Ok(("SELF_CONSUMPTION", d));
    }
    Ok(if pv_on { ("NON_EXPORT", 1.0) } else { ("IDLE", 1.0) })
}

/// Abschlag der PV-Prognose für die Schutzgrenze der Ausführung (`<id>_pv_stretch_min_pv_w`): Kommt weniger als die Hälfte der
/// vorhergesagten PV, lädt der Akku normal.
const CAUTIOUS_FACTOR: f64 = 0.5;

/// PV-Ladegrenze eines Akkus, dessen Adapter sie ausführt [W] je Slot (`pv_charge_limits_w`); die Nennladeleistung heißt „keine Grenze“.
fn pv_charge_limit_w(task: &Task, problem: &PlanningProblem, plan: &Plan, b: usize, slot: usize) -> Option<f64> {
    task.pv_limitable.get(b).copied().unwrap_or(false).then(|| plan.battery_pv_charge[(b, slot)] * problem.batteries[b].max_charge_power_w)
}

/// Mindestladeleistung für den Ausführungsweg des gestreckten Ladens: dort, wo die Grenze unter der Nennleistung liegt, ist die
/// PV-Ladegrenze die Leistung, die der Akku aus dem Überschuss nimmt; der Rest wird eingespeist, der Überlauf über der Einspeisegrenze
/// lädt in den Akku (so rechnet `dvhub_control::pv_stretch`).
fn limit_charge_w(task: &Task, problem: &PlanningProblem, plan: &Plan, b: usize, slot: usize) -> Option<f64> {
    // Geplante Akku-Einspeisung (GRID_SUPPORT_EXPORT, PV-Laden aus) läuft über `closedLoopExport`; `pvStretch` ginge dem vor und exportierte nur den PV-Überschuss.
    pv_charge_limit_w(task, problem, plan, b, slot)
        .filter(|_| plan.battery_pv_charge[(b, slot)] < 1.0 && plan.battery_export[(b, slot)] <= 0.0)
}

fn vehicle_operation(level: f64) -> (&'static str, f64) {
    if level > 0.0 { ("GRID_SUPPORT_IMPORT", level) } else { ("IDLE", 1.0) }
}

/// Alles, was der Lauf veröffentlicht.
#[derive(Debug, Clone)]
pub struct Outputs {
    pub optimize: Value,
    pub solution: Value,
    pub plan: Value,
    pub native: Value,
    /// Wärmepläne (`thermal_plans_of`): je Quelle einer, über `/v1/energy-management/thermal-plan`.
    pub thermal_plans: Value,
}

/// Python `solution.PLAN_MARGIN_K`: Marge unter der geplanten Raumtemperatur eines Slots, ab
/// der ein Executor heizt [K].
const PLAN_MARGIN_K: f64 = 0.2;
/// Python `solution.PLAN_SOURCE`: Kennung der Wärmepläne.
const PLAN_SOURCE: &str = "EOS OHMRAKEL42 optimizer";
/// Leasingdauer der Wärmepläne [s] (Vorgabe `plan_ttl_seconds` von `run_planning`).
const PLAN_TTL_SECONDS: i64 = 1800;

fn utc_id(now_ms: i64) -> String {
    let s = crate::jsdate::iso(now_ms - now_ms.rem_euclid(1000));
    format!("{}+00:00", &s[..19])
}
fn utc_z(now_ms: i64) -> String {
    let s = crate::jsdate::iso(now_ms);
    if now_ms.rem_euclid(1000) == 0 { format!("{}Z", &s[..19]) } else { format!("{}.{:06}Z", &s[..19], now_ms.rem_euclid(1000) * 1000) }
}

fn battery_modes(task: &Task, plan: &Plan, b: usize, slots: usize) -> Result<Vec<(&'static str, f64)>, String> {
    (0..slots)
        .map(|s| {
            battery_operation(
                plan.battery_grid_charge[(b, s)],
                plan.battery_discharge_limit[(b, s)],
                plan.battery_pv_charge[(b, s)],
                plan.battery_export[(b, s)],
                task.pv_limitable.get(b).copied().unwrap_or(false),
            )
            .map_err(|e| format!("Battery {}, slot {s}: {e}", task.battery_ids[b]))
        })
        .collect()
}

fn mode_columns(frame: &mut Vec<(String, Vec<f64>)>, device: &str, modes: &[(&str, f64)]) {
    for mode in MODES {
        let low = mode.to_lowercase();
        frame.push((format!("{device}_{low}_op_mode"), modes.iter().map(|(m, _)| if *m == mode { 1.0 } else { 0.0 }).collect()));
        frame.push((format!("{device}_{low}_op_factor"), modes.iter().map(|(m, f)| if *m == mode { *f } else { 0.0 }).collect()));
    }
}

fn frame_json(task: &Task, cols: Vec<(String, Vec<f64>)>, slots: usize) -> Value {
    let tz = &task.grid.tz;
    let mut data = Map::new();
    for s in 0..slots {
        let iso = local_iso(task.grid.slot_start_s(s as i64) * 1000, tz);
        let mut row = Map::new();
        row.insert("date_time".into(), json!(iso));
        for (k, v) in &cols {
            row.insert(k.clone(), json_f(v[s]));
        }
        data.insert(iso, Value::Object(row));
    }
    let mut dtypes = Map::new();
    dtypes.insert("date_time".into(), json!(format!("datetime64[us, {tz}]")));
    for (k, _) in &cols {
        // Python solution.py:376–379: die Anwesenheitsspalte ist `pd.Series(..., dtype=object)`.
        let dtype = if k.ends_with("_presence_probability") { "object" } else { "float64" };
        dtypes.insert(k.clone(), json!(dtype));
    }
    json!({"data": data, "dtypes": dtypes, "tz": tz, "datetime_columns": ["date_time"]})
}

/// Zahl wie pydantic/JSON (NaN → null).
fn json_f(x: f64) -> Value {
    if x.is_finite() { json!(x) } else { Value::Null }
}

#[allow(clippy::too_many_arguments)]
pub fn build(
    task: &Task,
    problem: &PlanningProblem,
    objective: &Objective,
    found: &SearchResult,
    result: &SimulationResult,
    warm_started: bool,
    now_ms: i64,
    // Gerät → Zahl der Verstöße, die `super::heat_hold::hold_valid_heat` ersetzt hat (leer ohne Ersatz).
    held: &std::collections::BTreeMap<usize, usize>,
) -> Result<Outputs, String> {
    build_with_marks(task, problem, objective, found, result, warm_started, now_ms, held, None, false)
}

/// Slots, in denen der Akku laut Plan an der Reserve steht (A-P09-43), siehe
/// [`eos_ohmrakel::search::discharge_allowed::fixed_reserve_holds`] (dieselbe Regel prüft das Glätten).
fn at_reserve(capacity: f64, objective: &Objective, result: &SimulationResult, slots: usize) -> Vec<f64> {
    let marks = eos_ohmrakel::search::discharge_allowed::fixed_reserve_holds(capacity, objective, result, 0);
    (0..slots).map(|s| f64::from(u8::from(marks.get(s).copied().unwrap_or(false)))).collect()
}

/// [`build`] mit den Zusatzfeldern der Reserve (A-P09-43, A-P09-46) und der PV-Ladegrenze (Ausführungsspalten);
/// `None` = Ausgabe genau wie Python. `marks`: je Akku `reserve_discharge_allowed`.
#[allow(clippy::too_many_arguments)]
pub fn build_with_marks(
    task: &Task,
    problem: &PlanningProblem,
    objective: &Objective,
    found: &SearchResult,
    result: &SimulationResult,
    warm_started: bool,
    now_ms: i64,
    held: &std::collections::BTreeMap<usize, usize>,
    marks: Option<&[Option<ReserveSlots>]>,
    service_columns: bool,
) -> Result<Outputs, String> {
    let plan = &found.plan;
    let slots = problem.slots();
    let tz = &task.grid.tz;
    let stamp = utc_id(now_ms);
    let generated = utc_z(now_ms);
    let start_iso = local_iso(task.grid.start_s * 1000, tz);
    let end_iso = local_iso(task.grid.slot_start_s(slots as i64) * 1000, tz);
    let (cols, bmodes, vmodes) = solution_columns(task, problem, objective, result, plan, marks, service_columns, slots)?;
    let pred_cols = prediction_columns(task, problem, result, plan, slots);
    let breakdown = &found.objective;
    let solution_id = format!("optimization-ohmrakel42@{stamp}");
    let solution = json!({
        "id": solution_id, "generated_at": generated, "comment": "OHMRAKEL42 optimization solution.",
        "valid_from": start_iso, "valid_until": end_iso,
        "total_losses_energy_wh": result.total_losses_wh,
        "total_revenues_amt": result.total_revenue_eur, "total_costs_amt": result.total_cost_eur,
        "fitness_score": [breakdown.total_eur],
        "prediction": frame_json(task, pred_cols, slots),
        "solution": frame_json(task, cols, slots),
    });
    // Anweisungen
    let plan_id = format!("plan-ohmrakel42@{stamp}");
    // Anweisungen. Python `EnergyManagementPlan.add_instruction` sortiert die Liste stabil nach
    // dem Zeitpunkt (`emplan.py`); der ISO-Text wäre bei Zeitumstellungen eine andere Ordnung.
    let mut instructions: Vec<(i64, Value)> = Vec::new();
    let mut add = |resource: &str, modes: &[(&str, f64)], threshold: Option<f64>, limit: &dyn Fn(usize) -> Option<f64>| {
        let mut last: Option<(&str, f64, Option<f64>)> = None;
        for (slot, (mode, factor)) in modes.iter().enumerate() {
            let limit_w = limit(slot);
            if last != Some((mode, *factor, limit_w)) {
                last = Some((mode, *factor, limit_w));
                let instruction = json!({
                        "id": format!("{resource}@{}", instructions.len()),
                        "execution_time": local_iso(task.grid.slot_start_s(slot as i64) * 1000, tz),
                        "abnormal_condition": false, "type": "FRBCInstruction", "actuator_id": resource,
                        "operation_mode_id": mode, "operation_mode_factor": factor,
                        "peak_shaving_threshold_w": threshold, "resource_id": resource,
                        // v0.4.2 (#1692): die PV-Ladegrenze in Watt, wo der Adapter des Akkus sie ausführt, sonst null.
                        "pv_charge_limit_w": limit_w,
                });
                instructions.push((task.grid.slot_start_s(slot as i64) * 1000, instruction));
            }
        }
    };
    let ddbc = ddbc_events(task, plan, slots);
    for (b, id) in task.battery_ids.iter().enumerate() {
        let shaves = problem.batteries[b].peak_shaving;
        add(id, &bmodes[b], if shaves { task.import_limit_w } else { None }, &|s| pv_charge_limit_w(task, problem, plan, b, s));
    }
    for (v, id) in task.vehicle_ids.iter().enumerate() {
        add(id, &vmodes[v], None, &|_| None);
    }
    for (resource, at, mode) in ddbc {
        instructions.push((
            at,
            json!({
                "id": format!("{resource}@{}", instructions.len()),
                "execution_time": local_iso(at, tz),
                "abnormal_condition": false, "type": "DDBCInstruction", "actuator_id": resource,
                "operation_mode_id": mode, "operation_mode_factor": 1.0, "resource_id": resource,
            }),
        ));
    }
    instructions.sort_by_key(|entry| entry.0);
    let instructions: Vec<Value> = instructions.into_iter().map(|(_, v)| v).collect();
    let plan_json = json!({
        "id": plan_id, "generated_at": generated, "valid_from": start_iso, "valid_until": end_iso,
        "instructions": instructions, "comment": "OHMRAKEL42 energy management plan.",
    });
    // Native Lösung
    let mut parts = Map::new();
    for (k, v) in breakdown_parts(breakdown) {
        parts.insert(k.into(), json!(v));
    }
    if task.reserve || task.soft {
        parts.insert("reserve_penalty_eur".into(), json!(breakdown.reserve_penalty_eur));
    }
    let (limits, controls) = limits_and_controls(task, plan);
    let st = &found.stats;
    let round6 = |m: &std::collections::BTreeMap<String, f64>| -> Value {
        Value::Object(m.iter().map(|(k, v)| (k.clone(), json!(py_round(*v, 6)))).collect())
    };
    let statistics = json!({
        "passes": st.passes, "starts": st.starts, "winner": st.winner, "stop": st.stop,
        "accepted": st.accepted, "rejected": st.rejected, "unchanged": st.unchanged, "pruned": st.pruned,
        "excess_eur": round6(&st.excess_eur), "excess_max_eur": round6(&st.excess_max_eur),
        "full_simulations": st.full_simulations, "partial_simulations": st.partial_simulations,
        "clipped_slots": st.clipped_slots, "seconds": py_round(st.seconds.get("total").copied().unwrap_or(0.0), 3),
    });
    let warnings = plan_warnings(task, problem, result, found, held);
    let terminal = terminal_value_of(task, problem, objective, breakdown, result);
    let native = json!({
        "algorithm": "OHMRAKEL42", "id": format!("ohmrakel42@{stamp}"), "generated_at": generated,
        "start_datetime": start_iso, "observation_datetime": local_iso(task.grid.observation_ms, tz),
        "interval_seconds": task.grid.interval, "first_slot_fraction": task.grid.first_slot_fraction(),
        "battery_ids": task.battery_ids, "vehicle_ids": task.vehicle_ids, "appliance_ids": task.appliance_ids, "thermal_ids": task.thermal_ids,
        "energy_management_plan_id": plan_id, "optimization_solution_id": solution_id,
        "storage_limits": limits, "controls": controls, "objective": parts,
        "start_objective_eur": found.start_objective.total_eur, "statistics": statistics,
        "warm_started": warm_started, "terminal_value": terminal, "warnings": warnings,
    });
    let optimize = json!({
        "start_solution": null, "start_solution_datetime": start_iso, "interval_seconds": task.grid.interval,
        "first_slot_fraction": task.grid.first_slot_fraction(), "controls_start_at_now": true,
    });
    let thermal_plans = thermal_plans_json(task, problem, result, plan);
    Ok(Outputs { optimize, solution, plan: plan_json, native, thermal_plans })
}

type SolutionColumns = (Vec<(String, Vec<f64>)>, Vec<Vec<(&'static str, f64)>>, Vec<Vec<(&'static str, f64)>>);

/// Spalten des Lösungsrahmens (`solution`): Summen, je Akku und Fahrzeug SoC, Energie und Betriebsart, je Haushaltsgerät
/// Energie und Betriebsart, dazu die `genetic_*`-Spalten für höchstens einen Akku (`genetic_ev_charge_factor` für
/// höchstens ein Fahrzeug). Gibt außerdem die Betriebsarten je Akku und Fahrzeug für die Anweisungen zurück.
#[allow(clippy::too_many_arguments)]
fn solution_columns(
    task: &Task,
    problem: &PlanningProblem,
    objective: &Objective,
    result: &SimulationResult,
    plan: &Plan,
    marks: Option<&[Option<ReserveSlots>]>,
    service_columns: bool,
    slots: usize,
) -> Result<SolutionColumns, String> {
    let nb = task.battery_ids.len();
    let mut cols: Vec<(String, Vec<f64>)> = vec![
        ("load_energy_wh".into(), result.load_wh.clone()),
        ("grid_feedin_energy_wh".into(), result.grid_export_wh.clone()),
        ("grid_consumption_energy_wh".into(), result.grid_import_wh.clone()),
        ("costs_amt".into(), result.cost_eur.clone()),
        ("revenue_amt".into(), result.revenue_eur.clone()),
        ("losses_energy_wh".into(), result.losses_wh.clone()),
    ];
    let mut bmodes = Vec::new();
    for (b, id) in task.battery_ids.iter().enumerate() {
        cols.push((format!("{id}_soc_factor"), result.soc_pct.row(b).iter().map(|x| x / 100.0).collect()));
        let modes = battery_modes(task, plan, b, slots)?;
        mode_columns(&mut cols, id, &modes);
        bmodes.push(modes);
        if task.pv_limitable.get(b).copied().unwrap_or(false) {
            cols.push((
                format!("{id}_pv_charge_limit_w"),
                (0..slots).map(|s| plan.battery_pv_charge[(b, s)] * problem.batteries[b].max_charge_power_w).collect(),
            ));
        }
        if service_columns && task.pv_limitable.get(b).copied().unwrap_or(false) {
            // Zusatzspalten nur für den DVhub-Dienst (nicht in Python): Ausführungsweg des gestreckten Ladens (Victron: Netz-Sollwert = Überschuss minus Ladeleistung, `dvhub_control::pv_stretch`): nur in
            // Slots mit Grenze unter der Nennleistung. Ladestand und PV der Prognose bleiben als Schutz: liegt der Akku zurück oder kommt viel
            // weniger PV, lädt er normal.
            let scale = eos_ohmrakel::search::actions::slot_scale(problem);
            let only = |f: &dyn Fn(usize) -> f64| -> Vec<f64> {
                (0..slots).map(|s| limit_charge_w(task, problem, plan, b, s).map_or(f64::NAN, |_| f(s))).collect()
            };
            cols.push((format!("{id}_pv_stretch_min_charge_w"), only(&|s| limit_charge_w(task, problem, plan, b, s).unwrap_or(f64::NAN))));
            cols.push((format!("{id}_pv_stretch_min_soc_pct"), only(&|s| result.soc_pct[(b, s)])));
            cols.push((
                format!("{id}_pv_stretch_min_pv_w"),
                only(&|s| CAUTIOUS_FACTOR * problem.pv_wh[s] / (problem.slot_duration_h * scale[s])),
            ));
        }
        if let Some(allowed) = marks.and_then(|m| m.get(b)).and_then(Option::as_ref) {
            cols.push((format!("{id}_discharge_allowed"), allowed.discharge_allowed.iter().map(|ok| f64::from(u8::from(*ok))).collect()));
        }
    }
    let mut vmodes = Vec::new();
    for (v, id) in task.vehicle_ids.iter().enumerate() {
        cols.push((format!("{id}_soc_factor"), result.vehicle_soc_pct.row(v).iter().map(|x| x / 100.0).collect()));
        cols.push((format!("{id}_energy_wh"), result.charge_raw_wh.row(nb + v).to_vec()));
        let modes: Vec<(&str, f64)> = plan.vehicle_charge.row(v).iter().map(|l| vehicle_operation(*l)).collect();
        mode_columns(&mut cols, id, &modes);
        vmodes.push(modes);
    }
    // Haushaltsgeräte: Energie und Betriebsart je Slot (`appliance_energy`, `appliance_running`)
    for (a, id) in task.appliance_ids.iter().enumerate() {
        let (energy, running) = appliance_rows(task, plan, a, slots);
        cols.push((format!("{id}_energy_wh"), energy));
        for (mode, on) in [("run", true), ("off", false)] {
            let col: Vec<f64> = running.iter().map(|r| if *r == on { 1.0 } else { 0.0 }).collect();
            cols.push((format!("{id}_{mode}_op_mode"), col.clone()));
            cols.push((format!("{id}_{mode}_op_factor"), col));
        }
    }
    if nb <= 1 {
        let col = |a: &eos_ohmrakel::arr::Arr2<f64>, f: &dyn Fn(f64) -> f64| -> Vec<f64> {
            if nb == 1 { a.row(0).iter().map(|x| f(*x)).collect() } else { vec![0.0; slots] }
        };
        cols.push(("genetic_ac_charge_factor".into(), col(&plan.battery_grid_charge, &|x| x)));
        cols.push(("genetic_dc_charge_factor".into(), col(&plan.battery_pv_charge, &|x| x.min(1.0))));
        cols.push(("genetic_discharge_allowed_factor".into(), col(&plan.battery_discharge_limit, &|x| if x > 0.0 { 1.0 } else { 0.0 })));
        cols.push(("genetic_battery_grid_export_allowed_factor".into(), col(&plan.battery_export, &|x| x)));
        // Weiche Reserve (A-P09-46): Slots, die der Plan nur ihretwegen hält. Wie bei der festen gilt dort der geplante Bezug.
        if task.soft
            && let Some([Some(slots)]) = marks
        {
            let held = slots.spares_soft_reserve.iter().map(|spared| f64::from(u8::from(*spared))).collect();
            cols.push(("genetic_battery_reserve_hold_factor".into(), held));
        }
        if marks.is_some() && task.reserve && nb == 1 {
            cols.push(("genetic_battery_reserve_hold_factor".into(), at_reserve(task.storages[0].capacity_wh, objective, result, slots)));
        }
    }
    if task.vehicle_ids.len() <= 1 {
        cols.push((
            "genetic_ev_charge_factor".into(),
            if task.vehicle_ids.is_empty() { vec![0.0; slots] } else { plan.vehicle_charge.row(0).to_vec() },
        ));
    }
    Ok((cols, bmodes, vmodes))
}

/// Spalten der Prognose im Lösungsrahmen: PV, Last, Preise, Wärme (Außentemperatur, geplante Wärme und Leistung, Anwesenheit).
fn prediction_columns(
    task: &Task,
    problem: &PlanningProblem,
    result: &SimulationResult,
    plan: &Plan,
    slots: usize,
) -> Vec<(String, Vec<f64>)> {
    let fc = &task.forecasts;
    let c = fc.control;
    let mut pred_cols = vec![
        ("pvforecast_ac_energy_wh".to_string(), fc.pv_wh[..c].to_vec()),
        ("loadforecast_energy_wh".to_string(), fc.load_wh[..c].to_vec()),
        ("elec_price_amt_kwh".to_string(), fc.price_per_wh[..c].iter().map(|x| x * 1000.0).collect()),
        ("feed_in_tariff_amt_kwh".to_string(), fc.tariff_per_wh[..c].iter().map(|x| x * 1000.0).collect()),
    ];
    // Wärme (`solution_frames`): Außentemperatur des ersten Geräts, je Quelle geplante Wärme, die
    // Anwesenheitsspalten (nur mit Prognose) und elektrische Leistung und Raumtemperatur.
    if let Some(first) = problem.thermal.first() {
        pred_cols.push(("weather_air_temp_celcius".to_string(), first.outdoor_c.clone()));
    }
    for (number, id) in task.thermal_ids.iter().enumerate() {
        let unit = &problem.thermal[number];
        let info = &task.thermal[number];
        pred_cols.push((format!("{id}_planned_heat_w"), plan.thermal_heat_w.row(number).to_vec()));
        if let Some(raw) = &info.presence_probability {
            pred_cols.push((format!("{id}_presence_probability"), raw.iter().map(|x| x.unwrap_or(f64::NAN)).collect()));
        }
        if let Some(weight) = &info.presence_comfort_weight {
            pred_cols.push((format!("{id}_presence_comfort_weight"), weight.clone()));
        }
        if let Some(thermal) = &result.thermal {
            pred_cols.push((
                format!("{id}_planned_electric_w"),
                thermal.electric_wh.row(number).iter().zip(&unit.slot_hours).map(|(e, h)| e / h).collect(),
            ));
            pred_cols.push((format!("{id}_room_temperature_c"), (0..slots).map(|slot| thermal.temperature_c[number][(slot, 0)]).collect()));
        }
    }
    pred_cols
}

/// `_period_in_progress` (EOS d461b80d): der Rest des laufenden Laufs ab dem Beginn von Slot 0 [s]. Er dauert bis zu
/// seinem erwarteten Ende; danach durch Slot 0, solange das Gerät ihn noch meldet.
fn period_in_progress(task: &Task, a: usize) -> Option<(f64, f64)> {
    let model = &task.appliances[a].model;
    let mut end = model.pinned_end?;
    if end <= task.grid.observation_ms as f64 / 1000.0 {
        end = task.grid.slot_start_s(model.pinned_end_slot) as f64;
    }
    Some((task.grid.start_s as f64, end))
}

/// `appliance_periods` (EOS d461b80d): tatsächlicher Beginn und tatsächliches Ende der Zeiten, in denen ein Gerät läuft,
/// in Sekunden. Ein Lauf in Slot 0 beginnt zum Planungszeitpunkt, nicht mit dem Slot; sein Ende liegt dann in einem Slot.
/// Läufe, die sich berühren oder überlappen, sind eine Zeit.
fn appliance_periods(task: &Task, plan: &Plan, a: usize) -> Vec<(f64, f64)> {
    let model = &task.appliances[a].model;
    let slot0 = task.grid.start_s as f64;
    let mut runs: Vec<(f64, f64)> = period_in_progress(task, a).into_iter().collect();
    for &slot in plan.appliance_starts.row(a).iter().filter(|s| **s >= 0) {
        let now = slot == 0 && task.grid.first_slot_fraction() < 1.0;
        let begin = if now { task.grid.observation_ms as f64 / 1000.0 } else { task.grid.slot_start_s(slot) as f64 };
        runs.push((begin, model.run_end(slot, slot0)));
    }
    let mut periods: Vec<(f64, f64)> = Vec::new();
    for (begin, end) in runs {
        match periods.last_mut() {
            Some(last) if begin <= last.1 => {
                if end > last.1 {
                    last.1 = end;
                }
            }
            _ => periods.push((begin, end)),
        }
    }
    periods
}

/// DDBC-Anweisungen der Geräte (Name, Zeitpunkt in ms, RUN/OFF) wie EOS d461b80d `energy_management_plan_of`: OFF am
/// Beginn, wenn das Gerät jetzt nicht läuft, RUN am tatsächlichen Beginn jeder Laufzeit und OFF an ihrem tatsächlichen
/// Ende, wenn es vor dem Ende des Horizonts liegt.
fn ddbc_events(task: &Task, plan: &Plan, slots: usize) -> Vec<(String, i64, &'static str)> {
    let mut ddbc: Vec<(String, i64, &'static str)> = Vec::new();
    let horizon_end = task.grid.slot_start_s(slots as i64) as f64;
    let ms = |t: f64| (t * 1000.0).round() as i64;
    for (a, id) in task.appliance_ids.iter().enumerate() {
        let periods = appliance_periods(task, plan, a);
        if periods.first().is_none_or(|(begin, _)| *begin > task.grid.observation_ms as f64 / 1000.0) {
            ddbc.push((id.clone(), task.grid.start_s * 1000, "OFF"));
        }
        for (begin, end) in periods {
            ddbc.push((id.clone(), ms(begin), "RUN"));
            if end < horizon_end {
                ddbc.push((id.clone(), ms(end), "OFF"));
            }
        }
    }
    ddbc
}

/// Python `_plan`: Schutz-, Ersatz- und Solver-Warnungen der Wärme vor den Fahrzeug-Warnungen.
fn plan_warnings(
    task: &Task,
    problem: &PlanningProblem,
    result: &SimulationResult,
    found: &SearchResult,
    held: &std::collections::BTreeMap<usize, usize>,
) -> Vec<Value> {
    let mut warnings = task.warnings.clone();
    warnings.extend(protection_warnings(task, problem, result));
    if !held.is_empty() {
        let list: Vec<String> = held.iter().map(|(i, n)| format!("{}: {n} violations", task.thermal_ids[*i])).collect();
        warnings.push(json!({
            "code": "thermal_heat_plan_failed",
            "message": format!(
                "The heat plan violated the allowed values and was replaced by the last valid heat plan (or no heat): {}.",
                list.join(", ")
            ),
            "devices": held.keys().map(|i| task.thermal_ids[*i].clone()).collect::<Vec<_>>(),
        }));
    }
    let failed = found.stats.unchanged.get("thermal_failed").copied().unwrap_or(0);
    if failed > 0 {
        let devices: Vec<String> = found.stats.failed_heat_sources.iter().map(|i| task.thermal_ids[*i].clone()).collect();
        warnings.push(json!({
            "code": "thermal_heat_plan_failed",
            "message": format!(
                "The heat plan could not be computed {failed} times during the search (solver failure, see the log); the heat plan of the other results was kept."
            ),
            "devices": devices,
        }));
    }
    warnings.extend(vehicle_target_warnings(task, problem, result));
    warnings
}

/// `storage_limits` und `controls` der nativen Lösung: Grenzen je Speicher, Steuerreihen je Akku, Fahrzeug, Gerät und Wärmequelle.
fn limits_and_controls(task: &Task, plan: &Plan) -> (Map<String, Value>, Map<String, Value>) {
    let mut limits = Map::new();
    let ids: Vec<&String> = task.battery_ids.iter().chain(&task.vehicle_ids).collect();
    for (i, s) in task.storages.iter().enumerate() {
        let grid_charge = task.inverters.iter().find(|(bi, _, _)| *bi == Some(i) && !s.is_vehicle).map(|(_, max_ac, eff)| max_ac * eff);
        limits.insert(
            ids[i].clone(),
            json!({
                "capacity_wh": s.capacity_wh, "initial_soc_percentage": s.initial_soc_pct, "min_soc_percentage": s.min_soc_pct,
                "max_charge_power_w": s.max_charge_power_w,
                "max_discharge_power_w": if s.is_vehicle { 0.0 } else { s.max_discharge_power_w },
                "max_grid_charge_power_dc_w": grid_charge, "discharging_efficiency": s.discharging_efficiency,
            }),
        );
    }
    let mut controls = Map::new();
    for (b, id) in task.battery_ids.iter().enumerate() {
        controls.insert(format!("{id}_grid_charge"), json!(plan.battery_grid_charge.row(b)));
        controls.insert(format!("{id}_discharge_limit"), json!(plan.battery_discharge_limit.row(b)));
        // Alte Leser sehen „PV-Laden an“; das Strecken steht in einem eigenen Feld (null = normal laden).
        controls.insert(format!("{id}_pv_charge"), json!(plan.battery_pv_charge.row(b).iter().map(|x| x.min(1.0)).collect::<Vec<_>>()));
        controls.insert(format!("{id}_export"), json!(plan.battery_export.row(b)));
    }
    for (v, id) in task.vehicle_ids.iter().enumerate() {
        controls.insert(format!("{id}_charge"), json!(plan.vehicle_charge.row(v)));
    }
    for (a, id) in task.appliance_ids.iter().enumerate() {
        let starts: Vec<f64> = plan.appliance_starts.row(a).iter().map(|s| *s as f64).collect();
        controls.insert(format!("{id}_starts"), json!(starts));
    }
    for (d, id) in task.thermal_ids.iter().enumerate() {
        controls.insert(format!("{id}_heat_w"), json!(plan.thermal_heat_w.row(d)));
    }
    (limits, controls)
}

/// Python `solution.py::_protection_warnings`: eine Warnung je Fläche, deren geplanter Raum unter
/// das Schutzminimum fällt (Hitzesperren sind hart, das Schutzminimum nur ein Preis).
fn protection_warnings(task: &Task, problem: &PlanningProblem, result: &SimulationResult) -> Vec<Value> {
    let mut out = Vec::new();
    let Some(thermal) = &result.thermal else { return out };
    let slots = problem.slots();
    for (device, id) in task.thermal_ids.iter().enumerate() {
        let unit = &problem.thermal[device];
        let zone_id = &task.thermal[device].zone_id;
        if thermal.temperature_c[device].rows < 2 {
            continue;
        }
        // `rooms = temperature_c[1:, 0]`, `band = minimum(arange(1, rooms+1), slots-1)`.
        let rooms: Vec<f64> = (1..thermal.temperature_c[device].rows).map(|i| thermal.temperature_c[device][(i, 0)]).collect();
        let limit: Vec<f64> = rooms.iter().enumerate().map(|(i, _)| unit.protection_min_c[(i + 1).min(slots - 1)]).collect();
        // `below = flatnonzero(rooms < limit)`; der erste Treffer trägt die Meldung.
        if let Some(i) = (0..rooms.len()).find(|i| rooms[*i] < limit[*i]) {
            let first = i + 1;
            // numpy: eine NaN-Raumtemperatur macht `min` zu NaN (Python formatiert das als "nan").
            let lowest = if rooms.iter().any(|x| x.is_nan()) {
                "nan".to_string()
            } else {
                format!("{:.1}", rooms.iter().cloned().fold(f64::INFINITY, f64::min))
            };
            out.push(json!({
                "code": "thermal_protection_violated",
                "message": format!(
                    "The room of zone {zone_id} falls below its protection minimum {:.1} C from slot {first} ({}) on, lowest {lowest} C; heating blocks stay in force.",
                    limit[i],
                    local_iso(task.grid.slot_start_s(first as i64) * 1000, &task.grid.tz)
                ),
                "devices": [id],
            }));
        }
    }
    out
}

/// Python `solution.py::thermal_plans_of`: ein Plan je Wärmequelle – Ziel- und Grenztemperaturen
/// je Slot. Leere Liste ohne Wärmeergebnis. Die drei Abtau-Spalten trägt `defrost_at` nur mit
/// `frost_physics` (`defrost_rate_per_hour` vorhanden), sonst null/leer.
fn thermal_plans_json(task: &Task, problem: &PlanningProblem, result: &SimulationResult, plan: &Plan) -> Value {
    let Some(thermal) = &result.thermal else { return Value::Array(Vec::new()) };
    let now = task.grid.observation_ms;
    let slots = problem.slots();
    let mut plans = Vec::new();
    for (number, id) in task.thermal_ids.iter().enumerate() {
        let unit = &problem.thermal[number];
        let info = &task.thermal[number];
        // `room = temperature_c[number][:slots + 1, 0]`: Temperaturen an den Slot-Grenzen.
        let temps = &thermal.temperature_c[number];
        let room: Vec<f64> = (0..=slots.min(temps.rows - 1)).map(|i| temps[(i, 0)]).collect();
        let tiered = unit.tiered();
        let protection = &unit.protection_min_c;
        // `solution.py::thermal_plans_of` (549-551 von 0974b4cc): Abtau-Spalten nur mit
        // `frost_physics`; dann liest jedes Intervall `defrost_at` aus der geplanten Wärme.
        let heat_plan = if unit.defrost_rate_per_hour.is_some() { Some(plan.thermal_heat_w.row(number)) } else { None };
        let mut intervals = Vec::new();
        for slot in 0..slots {
            let defrost = heat_plan.and_then(|heat| eos_ohmrakel::devices::thermal::defrost_at(unit, slot, heat[slot]));
            let band = &info.bands[slot];
            let following = &info.bands[(slot + 1).min(slots - 1)];
            let barred = unit.heat_range_w(slot).is_none();
            let current_protection = protection[slot];
            let mut target_min = following.min;
            let mut floor = band.min;
            if tiered {
                target_min = protection[(slot + 1).min(slots - 1)];
                let planned_low = room[slot].min(room[slot + 1]);
                floor = current_protection.max(floor.min(planned_low - PLAN_MARGIN_K));
            }
            let mut target = room[slot + 1].min(following.max);
            if !barred {
                target = target.max(target_min).max(current_protection);
            }
            intervals.push(json!({
                "min_temperature_c": floor.min(target),
                "target_temperature_c": target,
                "max_temperature_c": band.max.max(target),
                // `TemperatureInterval.start_datetime/end_datetime` sind `UTCDatetime`
                // (`thermalmodels.py::_as_utc`): die Pläne tragen UTC-Zeiten (Pydantic: „…Z“).
                "start_datetime": utc_z(task.grid.slot_start_s(slot as i64) * 1000),
                "end_datetime": utc_z(task.grid.slot_start_s(slot as i64 + 1) * 1000),
                "heating_allowed": !barred,
                // `solution.py::thermal_plans_of` (536-585 von 0974b4cc): die drei Abtau-Spalten
                // sind nur mit `frost_physics` gefüllt (`defrost_rate_per_run_hour` usw.); ohne
                // bleiben sie null.
                "defrost_rate_per_run_hour": defrost.map_or(Value::Null, |v| json_f(v.0)),
                "defrost_extra_electric_w": defrost.map_or(Value::Null, |v| json_f(v.1)),
                "defrost_probability": defrost.map_or(Value::Null, |v| json_f(v.2)),
            }));
        }
        let valid_until = (now + PLAN_TTL_SECONDS * 1000).min(task.grid.slot_start_s(slots as i64) * 1000);
        plans.push(json!({
            "zone_id": info.zone_id,
            // `plan_id` hängt `now.to_iso8601_string()` an (solution.py::thermal_plans_of): die
            // ÖRTliche Zeit mit Versatz; `issued_at`/`valid_until` sind `UTCDatetime` wie die Intervalle.
            "plan_id": format!("{id}@{}", local_iso(now, &task.grid.tz)),
            "source": PLAN_SOURCE,
            "revision": 0,
            "basis_control_revision": 0,
            "issued_at": utc_z(now),
            "valid_until": utc_z(valid_until),
            "intervals": intervals,
            // `defrost_flags` der Abtau-Korrektur (`thermal.py`:117-151 von 0974b4cc): die Flags
            // des Wärmegeräts; leer ohne `frost_physics` (Python-Standard `()`).
            "defrost_flags": unit.defrost_flags.clone(),
        }));
    }
    Value::Array(plans)
}

/// Energie [Wh] und „läuft“ je Slot eines Geräts (`appliance_energy`, `appliance_running`).
fn appliance_rows(task: &Task, plan: &Plan, a: usize, slots: usize) -> (Vec<f64>, Vec<bool>) {
    let model = &task.appliances[a].model;
    let profile = &model.run_energy_wh;
    let mut energy = vec![0.0; slots];
    if model.run_in_progress() {
        let n = slots.min(model.pinned_load.len());
        for (e, p) in energy[..n].iter_mut().zip(&model.pinned_load[..n]) {
            *e += p;
        }
    }
    let mut running = vec![false; slots];
    for r in running.iter_mut().take((model.pinned_end_slot.max(0) as usize).min(slots)) {
        *r = true;
    }
    for &start in plan.appliance_starts.row(a) {
        if start < 0 {
            continue;
        }
        let start = start as usize;
        let end = (start + profile.len()).min(slots);
        for k in start..end {
            energy[k] += profile[k - start];
            running[k] = true;
        }
    }
    (energy, running)
}

/// Python `round(x, n)` (Bankrundung auf die Dezimaldarstellung) für Statistikwerte.
fn py_round(x: f64, n: i32) -> f64 {
    let s = format!("{:.*}", n as usize, x);
    s.parse().unwrap_or(x)
}

fn breakdown_parts(b: &ObjectiveBreakdown) -> [(&'static str, f64); 11] {
    [
        ("balance_eur", b.balance_eur),
        ("terminal_value_eur", b.terminal_value_eur),
        ("vehicle_target_penalty_eur", b.vehicle_target_penalty_eur),
        ("vehicle_value_eur", b.vehicle_value_eur),
        ("full_charge_penalty_eur", b.full_charge_penalty_eur),
        ("ac_break_even_penalty_eur", b.ac_break_even_penalty_eur),
        ("import_limit_penalty_eur", b.import_limit_penalty_eur),
        ("comfort_penalty_eur", b.comfort_penalty_eur),
        ("protection_penalty_eur", b.protection_penalty_eur),
        ("heat_terminal_eur", b.heat_terminal_eur),
        ("total_eur", b.total_eur),
    ]
}

fn vehicle_target_warnings(task: &Task, problem: &PlanningProblem, result: &SimulationResult) -> Vec<Value> {
    let nb = task.battery_ids.len();
    let mut out = Vec::new();
    for (i, id) in task.vehicle_ids.iter().enumerate() {
        let Some(Some((target, deadline))) = task.vehicle_targets.get(i) else { continue };
        let unit = &problem.vehicles[i];
        if *target <= unit.initial_soc_pct {
            continue;
        }
        let series = result.vehicle_soc_pct.row(i);
        let (reached, when) = match deadline {
            Some(d) if *d - result.start_slot as i64 >= 0 && ((*d - result.start_slot as i64) as usize) < series.len() => (
                series[(*d - result.start_slot as i64) as usize],
                format!("by {}", local_iso(task.grid.slot_start_s(*d) * 1000, &task.grid.tz).replace('T', " ")),
            ),
            _ => (result.final_soc_wh[nb + i] / unit.capacity_wh * 100.0, "by the end of the horizon".to_string()),
        };
        let shortfall = target - reached;
        if shortfall > 0.1 {
            out.push(json!({
                "code": "vehicle_target_unreachable",
                "message": format!("The target of {id} ({target:.1} %) is not reached {when}: the plan charges as much as possible and reaches {reached:.1} % (short by {shortfall:.1} percentage points)."),
                "devices": [id],
            }));
        }
    }
    out
}

fn terminal_value_of(
    task: &Task,
    problem: &PlanningProblem,
    objective: &Objective,
    b: &ObjectiveBreakdown,
    result: &SimulationResult,
) -> Value {
    if task.battery_ids.is_empty() {
        return Value::Null;
    }
    let auto = task.kernel.pointer("/objective_settings/terminal_value/mode").and_then(Value::as_str) == Some("AUTO");
    let mode = if auto { "AUTO" } else { "FIXED" };
    let slot_h = task.grid.slot_duration_h();
    let control_hours = problem.slots() as f64 * slot_h;
    let requested = task.grid.configured_tail as f64 * slot_h;
    let effective = task.forecasts.tail_slots() as f64 * slot_h;
    let energy = objective.terminal_energy_wh(&result.final_soc_wh);
    let curve = objective.curve();
    let (mut value_curve, mut operating, mut continuation, mut plan, mut diag) = (Value::Null, None, None, Vec::new(), Value::Null);
    if !curve.empty() {
        let marginal: Vec<f64> = (0..curve.energy_wh.len().saturating_sub(1))
            .map(|i| {
                let w = curve.energy_wh[i + 1] - curve.energy_wh[i];
                let s = 1000.0 * (curve.value_eur[i + 1] - curve.value_eur[i]);
                if w > 0.0 { s / w } else { 0.0 }
            })
            .collect();
        value_curve = json!({
            "energy_wh": curve.energy_wh, "value_euro": curve.value_eur, "operating_value_euro": curve.operating_eur,
            "continuation_value_euro": curve.continuation_eur, "marginal_euro_per_kwh": marginal,
            "residual_energy_wh": curve.residual_energy_wh,
            "window_slots": task.kernel.pointer("/objective_settings/terminal_value/window_slots"),
        });
        if !curve.operating_eur.is_empty() {
            operating = Some(interpolate(&curve.energy_wh, &curve.operating_eur, energy, false));
        }
        if !curve.continuation_eur.is_empty() {
            continuation = Some(interpolate(&curve.energy_wh, &curve.continuation_eur, energy, false));
        }
        plan = tail_plan(curve, energy, control_hours)
            .into_iter()
            .map(|p| {
                json!({
                    "slot": p.slot, "hour_from_start": p.hour_from_start, "action": p.action, "alternative_action": p.alternative_action,
                    "decision_margin_euro": p.decision_margin_euro, "soc_start_percentage": p.soc_start_percentage,
                    "soc_end_percentage": p.soc_end_percentage, "pv_wh": p.pv_wh, "load_wh": p.load_wh,
                    "grid_import_wh": p.grid_import_wh, "grid_export_wh": p.grid_export_wh, "battery_charge_wh": p.battery_charge_wh,
                    "battery_discharge_wh": p.battery_discharge_wh, "import_price_euro_per_kwh": p.import_price_euro_per_kwh,
                    "feed_in_tariff_euro_per_kwh": p.feed_in_tariff_euro_per_kwh, "slot_value_euro": p.slot_value_euro,
                    "remaining_value_euro": p.remaining_value_euro, "ac_charge_factor": p.ac_charge_factor,
                    "dc_charge_allowed": p.dc_charge_allowed, "discharge_allowed": p.discharge_allowed,
                    "battery_grid_export_factor": p.battery_grid_export_factor,
                })
            })
            .collect();
        if let Some(d) = tail_diagnostics(curve) {
            diag = json!({
                "slots": d.slots, "slot_hours": d.slot_hours, "soc_grid_points": d.soc_grid_points,
                "min_import_price_euro_per_kwh": d.min_import_price_euro_per_kwh, "max_import_price_euro_per_kwh": d.max_import_price_euro_per_kwh,
                "min_feed_in_tariff_euro_per_kwh": d.min_feed_in_tariff_euro_per_kwh, "max_feed_in_tariff_euro_per_kwh": d.max_feed_in_tariff_euro_per_kwh,
                "negative_import_price_slots": d.negative_import_price_slots, "positive_battery_export_slots": d.positive_battery_export_slots,
            });
        }
    }
    let cause =
        if task.forecasts.tail_limited_by.is_empty() { "prediction.hours".to_string() } else { task.forecasts.tail_limited_by.join(", ") };
    let reason = if requested <= 0.0 {
        "No tail requested (tail_horizon_hours is 0).".to_string()
    } else if effective <= 0.0 {
        format!(
            "No tail: the forecasts end with the control horizon (requested {} h, limited by {cause}); the continuation value starts there.",
            g(requested)
        )
    } else if effective < requested {
        format!(
            "Tail shortened: requested {} h, effective {} h (limited by {cause}); the continuation value starts at the tail end.",
            g(requested),
            g(effective)
        )
    } else {
        String::new()
    };
    json!({
        "control_horizon_hours": control_hours, "requested_tail_hours": requested, "effective_tail_hours": effective,
        "tail_end_hour": control_hours + effective, "continuation_mode": mode,
        "mode": if operating.is_some() { "TAIL" } else { mode },
        "battery_energy_wh": energy, "credited_euro": b.terminal_value_eur,
        "tail_operating_euro": operating.unwrap_or(0.0), "continuation_value_euro": continuation.unwrap_or(0.0),
        "curve": value_curve.clone(),
        "continuation_curve": if auto && operating.is_none() { value_curve } else { Value::Null },
        "tail_diagnostics": diag, "tail_plan": plan, "reason": reason,
    })
}

/// Python `f"{x:g}"`.
fn g(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e16 { format!("{}", x as i64) } else { format!("{x}") }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// `battery_operation` wie EOS v0.4.2 (`testdata/ohm-pv/betriebsarten.json`, Bild eos-main:3f332dda): Betriebsart und Faktor, bei einem Fehler
    /// der Text bis zur Wertangabe (Python schreibt Gleitkommazahlen mit `repr`, Rust ohne Exponent).
    #[test]
    fn betriebsarten_wie_python() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../testdata/ohm-pv/betriebsarten.json")).unwrap();
        assert!(cases.len() > 100);
        for c in &cases {
            let f = |k: &str| c[k].as_f64().unwrap();
            let got = battery_operation(f("g"), f("d"), f("p"), f("e"), c["carries"].as_bool().unwrap());
            match (got, c["mode"].as_str()) {
                (Ok((mode, factor)), Some(want)) => {
                    assert_eq!(mode, want, "{c}");
                    assert_eq!(factor.to_bits(), f("factor").to_bits(), "{c}");
                }
                (Err(text), None) => {
                    let want = c["error"].as_str().unwrap();
                    let head = |t: &str| t.split(" (").next().unwrap_or_default().to_string();
                    assert_eq!(head(&text), head(want), "{c}");
                }
                (got, _) => panic!("{c}: Rust {got:?}"),
            }
        }
    }

    #[test]
    fn ergebnisnamen_eindeutig() {
        // EOS d461b80d tests: Akku `bat` und Auto `bat_grid` hießen beide `bat_grid_charge`.
        let err = check_output_names(&ids(&["bat"]), &ids(&["bat_grid"]), &[], &[]).unwrap_err();
        assert_eq!(
            err,
            "The results of the device 'bat' and 'bat_grid' would overwrite others: the name 'bat_grid_charge' is not unique. Change a device id."
        );
        // Ein Gerät, das eine Hausspalte trifft, nennt nur sich selbst.
        let err = check_output_names(&[], &[], &ids(&["load"]), &[]).unwrap_err();
        assert_eq!(
            err,
            "The results of the device 'load' would overwrite others: the name 'load_energy_wh' is not unique. Change a device id."
        );
        // Wärmequelle und Prognosespalten.
        assert!(check_output_names(&[], &[], &[], &ids(&["weather_air_temp"])).is_ok());
        assert!(check_output_names(&ids(&["bat1"]), &ids(&["ev1"]), &ids(&["dw"]), &ids(&["hp1"])).is_ok());
        assert_eq!(py_repr("it's"), "\"it's\"");
    }
}

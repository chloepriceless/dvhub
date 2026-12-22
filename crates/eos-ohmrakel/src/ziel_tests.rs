//! Vergleich mit Werten aus dem echten Python-OHMRAKEL42 (`testdata/ziel.json`, erzeugt mit
//! `eos-bench/ohmrakel42/rust-release/gen/ziel/gen.py`; `null` steht für NaN, `"-inf"`/`"inf"` für
//! unendlich).
#![allow(clippy::unwrap_used)]
use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::Value;

use super::*;
use crate::devices::appliance::ApplianceParams;
use crate::kernel::problem::GridConnection;
use crate::kernel::simulate::simulate;
use crate::tailvalue::{RP_COLUMNS, replay_tail, tail_actions, tail_diagnostics, tail_plan};

static DATA: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("../testdata/ziel.json")).unwrap());

fn num(v: &Value) -> f64 {
    match v.as_str() {
        Some("-inf") => f64::NEG_INFINITY,
        Some("inf") => f64::INFINITY,
        _ if v.is_null() => f64::NAN,
        _ => v.as_f64().unwrap(),
    }
}
fn vec(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(num).collect()
}
fn opt(v: &Value) -> Option<f64> {
    v.as_f64()
}
fn curve(v: &Value) -> Option<Vec<(f64, f64)>> {
    v.as_array().map(|points| points.iter().map(|p| (num(&p[0]), num(&p[1]))).collect())
}
fn arr2(v: &Value, cols: usize) -> Arr2<f64> {
    let rows: Vec<Vec<f64>> = v.as_array().unwrap().iter().map(vec).collect();
    Arr2::from_rows(&rows, cols)
}
fn storage(v: &Value) -> StorageParams {
    StorageParams {
        capacity_wh: num(&v["capacity_wh"]),
        initial_soc_pct: num(&v["initial_soc_pct"]),
        min_soc_pct: num(&v["min_soc_pct"]),
        max_soc_pct: num(&v["max_soc_pct"]),
        charging_efficiency: num(&v["charging_efficiency"]),
        discharging_efficiency: num(&v["discharging_efficiency"]),
        max_charge_power_w: num(&v["max_charge_power_w"]),
        max_discharge_power_w: num(&v["max_discharge_power_w"]),
        lcos_per_kwh: num(&v["lcos_per_kwh"]),
        charge_rates: vec(&v["charge_rates"]),
        charge_power_limit_w_by_soc: v["charge_power_limit_w_by_soc"].as_array().map(|_| vec(&v["charge_power_limit_w_by_soc"])),
        discharge_power_limit_w_by_soc: v["discharge_power_limit_w_by_soc"].as_array().map(|_| vec(&v["discharge_power_limit_w_by_soc"])),
        charging_efficiency_curve: curve(&v["charging_efficiency_curve"]),
        discharging_efficiency_curve: curve(&v["discharging_efficiency_curve"]),
        is_vehicle: v["is_vehicle"].as_bool().unwrap(),
        available: None,
        discharge_floor_pct: v["discharge_floor_pct"].as_array().map(|_| vec(&v["discharge_floor_pct"])),
        ..Default::default()
    }
}
fn inverter(v: &Value) -> InverterParams {
    InverterParams {
        max_power_w: num(&v["max_power_w"]),
        battery_index: v["battery_index"].as_u64().map(|b| b as usize),
        dc_to_ac_efficiency: num(&v["dc_to_ac_efficiency"]),
        ac_to_dc_efficiency: num(&v["ac_to_dc_efficiency"]),
        dc_to_ac_efficiency_curve: curve(&v["dc_to_ac_efficiency_curve"]),
        ac_to_dc_efficiency_curve: curve(&v["ac_to_dc_efficiency_curve"]),
        max_ac_charge_power_w: opt(&v["max_ac_charge_power_w"]),
        ac_charge_limits_total_charge: v["ac_charge_limits_total_charge"].as_bool().unwrap(),
        dc_to_ac_efficiency_reference_load_fraction: num(&v["dc_to_ac_efficiency_reference_load_fraction"]),
    }
}
fn list<T>(v: &Value, item: fn(&Value) -> T) -> Vec<T> {
    v.as_array().unwrap().iter().map(item).collect()
}

fn problem(p: &Value) -> PlanningProblem {
    PlanningProblem {
        slot_duration_h: num(&p["slot_duration_h"]),
        pv_wh: vec(&p["pv_wh"]),
        load_wh: vec(&p["load_wh"]),
        import_price_per_wh: vec(&p["import_price_per_wh"]),
        feed_in_tariff_per_wh: vec(&p["feed_in_tariff_per_wh"]),
        batteries: list(&p["batteries"], storage),
        vehicles: list(&p["vehicles"], storage),
        inverters: list(&p["inverters"], inverter),
        appliances: list(&p["appliances"], |run| ApplianceParams { run_energy_wh: vec(run), pinned_load_wh: None }),
        appliance_cycles: list(&p["appliance_cycles"], |c| c.as_u64().unwrap() as usize),
        grid: GridConnection { import_limit_w: opt(&p["import_limit_w"]), export_limit_w: opt(&p["export_limit_w"]) },
        first_slot_fraction: num(&p["first_slot_fraction"]),
        direct_marketing: p["direct_marketing"].as_bool().unwrap(),
        tail_pv_wh: vec(&p["tail_pv_wh"]),
        tail_load_wh: vec(&p["tail_load_wh"]),
        tail_import_price_per_wh: vec(&p["tail_import_price_per_wh"]),
        tail_feed_in_tariff_per_wh: vec(&p["tail_feed_in_tariff_per_wh"]),
        ..PlanningProblem::default()
    }
    .validated()
    .unwrap()
}
fn settings(s: &Value) -> ObjectiveSettings {
    let estimate = |v: &Value| v.as_array().map(|_| vec(v));
    ObjectiveSettings {
        terminal_value: TerminalValueSettings {
            mode: if s["mode"] == "AUTO" { TerminalValueMode::Auto } else { TerminalValueMode::Fixed },
            fixed_price_per_wh: num(&s["fixed_price_per_wh"]),
            lookahead: s["lookahead"].as_bool().unwrap(),
            window_slots: s["window_slots"].as_u64().unwrap() as usize,
            tail_charge_rates: vec(&s["tail_charge_rates"]),
            tail_discharge_limit: 1.0,
            tail_export_rates: vec(&s["tail_export_rates"]),
            appliance_estimate_window_wh: estimate(&s["window_estimate"]),
            appliance_estimate_tail_wh: estimate(&s["tail_estimate"]),
            tail_pv_charge_switchable: s["tail_pv_switchable"].as_bool().unwrap(),
        },
        vehicle_targets: list(&s["vehicle_targets"], |t| {
            t.is_array().then(|| VehicleTarget {
                target_soc_pct: num(&t[0]),
                deadline_slot: t[1].as_u64().map(|d| d as usize),
                value_steps: Vec::new(),
            })
        }),
        full_charge_targets: list(&s["full_charge_targets"], |t| {
            t.is_array().then(|| FullChargeTarget {
                target_soc_pct: num(&t[0]),
                deadline_slot: t[1].as_u64().unwrap() as usize,
                hold_slots: 0,
            })
        }),
        ac_break_even_factor: num(&s["ac_break_even_factor"]),
        reserve_targets: s.get("reserve_targets").map_or_else(Vec::new, |targets| {
            list(targets, |t| {
                t.is_array().then(|| ReserveTargets {
                    floor_percent: vec(&t[0]),
                    required_percent: vec(&t[1]),
                    relaxed_slots: t[2].as_u64().unwrap() as usize,
                })
            })
        }),
        reserve_miss_eur_per_pct_h: s.get("reserve_miss").map_or(10.0, num),
        ..ObjectiveSettings::default()
    }
}
fn plan(v: &Value, problem: &PlanningProblem) -> Plan {
    let mut plan = Plan::idle(problem);
    let slots = problem.slots();
    plan.battery_grid_charge = arr2(&v["battery_grid_charge"], slots);
    plan.battery_discharge_limit = arr2(&v["battery_discharge_limit"], slots);
    plan.battery_pv_charge = arr2(&v["battery_pv_charge"], slots);
    plan.battery_export = arr2(&v["battery_export"], slots);
    plan.vehicle_charge = arr2(&v["vehicle_charge"], slots);
    let starts: Vec<i64> = v["appliance_starts"].as_array().unwrap().iter().flat_map(|row| list(row, |s| s.as_i64().unwrap())).collect();
    assert_eq!(starts.len(), plan.appliance_starts.data.len());
    plan.appliance_starts.data = starts;
    plan
}
fn parts_of(b: &ObjectiveBreakdown) -> Vec<f64> {
    vec![
        b.balance_eur,
        b.terminal_value_eur,
        b.vehicle_target_penalty_eur,
        b.full_charge_penalty_eur,
        b.ac_break_even_penalty_eur,
        b.import_limit_penalty_eur,
        b.total_eur,
        b.comfort_penalty_eur,
        b.protection_penalty_eur,
        b.heat_terminal_eur,
        b.vehicle_value_eur,
        b.reserve_penalty_eur,
    ]
}

/// Sammelt je Funktion Wertezahl, nicht bitgleiche Werte und größte Abweichung.
#[derive(Default)]
struct Report(BTreeMap<&'static str, (usize, usize, f64, String)>);

impl Report {
    fn all(&mut self, name: &'static str, context: &str, got: &[f64], want: &[f64]) {
        assert_eq!(got.len(), want.len(), "{name} {context}: Länge");
        let entry = self.0.entry(name).or_default();
        for (index, (g, w)) in got.iter().zip(want).enumerate() {
            entry.0 += 1;
            if g.to_bits() == w.to_bits() || (g.is_nan() && w.is_nan()) {
                continue;
            }
            entry.1 += 1;
            let gap = (g - w).abs();
            if entry.3.is_empty() || gap.is_nan() || gap > entry.2 {
                (entry.2, entry.3) = (gap, format!("{context}[{index}]: {g:e} statt {w:e}"));
            }
        }
    }
    /// Druckt die Tabelle und verlangt bitgleiche Werte. Einzige Ausnahme ist
    /// `terminal_credit_many`: `np.interp` rechnet auf dem Mac mit fma und weicht deshalb um bis zu
    /// 4,5e-16 ab (belegt mit `interp_fma.py`). Im Original braucht es nur der Wärmeplan.
    fn finish(&self) {
        for (name, (count, different, gap, example)) in &self.0 {
            println!("{name}: {count} Werte, {different} nicht bitgleich, größte Abweichung {gap:e} {example}");
        }
        let fine =
            |(name, entry): (&&str, &(usize, usize, f64, String))| entry.1 == 0 || (*name == "terminal_credit_many" && entry.2 <= 4.5e-16);
        assert!(self.0.iter().all(fine), "nicht bitgleich, siehe Ausgabe");
    }
}

#[test]
fn interpolate_matches_python() {
    let mut report = Report::default();
    for (index, row) in DATA["interpolate"].as_array().unwrap().iter().enumerate() {
        let (xp, fp) = (vec(&row["xp"]), vec(&row["fp"]));
        let clamp = row["clamp"].as_bool().unwrap();
        let got: Vec<f64> = vec(&row["x"]).iter().map(|x| interpolate(&xp, &fp, *x, clamp)).collect();
        report.all("interpolate", &format!("Feld {index}"), &got, &vec(&row["y"]));
    }
    report.finish();
}

#[test]
fn trailing_window_matches_python() {
    for row in DATA["trailing"].as_array().unwrap() {
        let (end, window) = (row["end"].as_u64().unwrap() as usize, row["window"].as_u64().unwrap() as usize);
        assert_eq!(trailing_window(Some(&vec(&row["values"])), end, window), vec(&row["y"]));
    }
    assert!(trailing_window(None, 5, 5).is_empty());
}

#[test]
fn combine_batteries_matches_python() {
    for row in DATA["combine"].as_array().unwrap() {
        let (battery, unit) = combine_batteries(&list(&row["batteries"], storage), &list(&row["inverters"], inverter)).unwrap();
        assert_eq!(battery, storage(&row["battery"]));
        assert_eq!(unit, inverter(&row["inverter"]));
    }
    assert!(combine_batteries(&[], &[]).is_err());
}

#[test]
fn tail_actions_match_python() {
    for row in DATA["tail_actions"].as_array().unwrap() {
        let got = tail_actions(&vec(&row["charge"]), &vec(&row["export"]), row["dm"].as_bool().unwrap(), row["sw"].as_bool().unwrap(), 1.0);
        let want = list(&row["y"], |a| (a[0].as_i64().unwrap(), a[1].as_f64().unwrap(), num(&a[2]), num(&a[3])));
        assert_eq!(got, want);
    }
}

/// Einstellungen, Kurven und Strafspalten je Fall (ohne `run_plan`, außer der Schwanzkurve).
#[test]
fn objective_setup_matches_python() {
    let mut report = Report::default();
    for case in DATA["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let problem = problem(&case["problem"]);
        let objective = Objective::new(&problem, Some(settings(&case["settings"]))).unwrap();
        let (got, want) = (objective.curve(), &case["curve"]);
        assert_eq!(got.clamp_at_zero, want["clamp_at_zero"].as_bool().unwrap(), "{name}");
        let label = if got.clamp_at_zero { "konkave Kurve" } else { "Schwanzkurve" };
        report.all(label, &format!("{name} energy"), &got.energy_wh, &vec(&want["energy_wh"]));
        report.all(label, &format!("{name} value"), &got.value_eur, &vec(&want["value_eur"]));
        report.all(label, &format!("{name} operating"), &got.operating_eur, &vec(&want["operating_eur"]));
        report.all(label, &format!("{name} continuation"), &got.continuation_eur, &vec(&want["continuation_eur"]));
        report.all(label, &format!("{name} residual"), &[got.residual_energy_wh], &[num(&want["residual_energy_wh"])]);
        let columns = arr2(&case["battery_columns"], N_BATTERY_COLUMNS);
        report.all("battery_columns", name, &objective.battery_columns.data, &columns.data);
        let columns = arr2(&case["vehicle_columns"], N_VEHICLE_COLUMNS);
        report.all("vehicle_columns", name, &objective.vehicle_columns.data, &columns.data);
        report.all("best_uncovered_prices", name, &objective.break_even_best, &vec(&case["break_even_best"]));
        for (battery, want) in case["break_even_cost"].as_array().unwrap().iter().enumerate() {
            report.all("break_even_unit_cost", name, &objective.break_even_cost_per_level(battery), &vec(want));
        }
        let many = &case["credit_many"];
        let states = arr2(&many["states"], problem.batteries.len() + problem.vehicles.len());
        report.all("terminal_credit_many", name, &objective.terminal_credit_many(&states), &vec(&many["y"]));
    }
    report.finish();
}

/// `objective_parts` mit den Simulationswerten aus Python, also unabhängig von `run_plan`.
#[test]
fn objective_parts_match_python() {
    let mut report = Report::default();
    for case in DATA["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let problem = problem(&case["problem"]);
        let mut objective = Objective::new(&problem, Some(settings(&case["settings"]))).unwrap();
        // Auch die Kurve kommt aus Python, sonst hinge der Test doch an `run_plan`.
        objective.curve.energy_wh = vec(&case["curve"]["energy_wh"]);
        objective.curve.value_eur = vec(&case["curve"]["value_eur"]);
        let s = &objective.settings;
        let batteries = problem.batteries.len();
        for (index, entry) in case["plans"].as_array().unwrap().iter().enumerate() {
            let plan = plan(&entry["plan"], &problem);
            for run in entry["runs"].as_array().unwrap() {
                let start = run["start"].as_u64().unwrap() as usize;
                let soc_pct = arr2(&run["soc_pct"], problem.slots() - start);
                let final_soc = vec(&run["final_soc_wh"]);
                let mut earlier = vec![f64::NEG_INFINITY; batteries];
                if objective.has_full_charge && start > 0 {
                    let history = arr2(&run["earlier"], start);
                    for (battery, highest) in earlier.iter_mut().enumerate() {
                        *highest = history.row(battery).iter().copied().fold(*highest, f64::max);
                    }
                }
                let mut parts = vec![0.0; N_PARTS];
                objective_parts(
                    start,
                    problem.slots(),
                    problem.slot_duration_h,
                    problem.first_slot_fraction,
                    num(&run["balance"]),
                    num(&run["excess"]),
                    SocView::of_rows(&soc_pct),
                    &earlier,
                    &final_soc,
                    &plan.battery_grid_charge,
                    batteries,
                    &objective.battery_columns,
                    &objective.vehicle_columns,
                    &problem.import_price_per_wh,
                    &objective.break_even_best,
                    &objective.curve.energy_wh,
                    &objective.curve.value_eur,
                    objective.curve.clamp_at_zero,
                    s.terminal_value.fixed_price_per_wh,
                    s.ac_break_even_factor,
                    s.vehicle_miss_eur_per_pct,
                    s.full_charge_miss_eur_per_pct,
                    s.import_limit_eur_per_kwh,
                    &objective.vehicle_values,
                    &objective.reserve_pct,
                    s.reserve_miss_eur_per_pct_h,
                    &mut parts,
                );
                let context = format!("{name} Plan {index} ab {start}");
                // `parts` nach den P_-Indizes, `run["parts"]` in der Feldreihenfolge von ObjectiveBreakdown.
                let named = vec(&run["parts"]);
                let want: Vec<f64> = [0, 1, 2, 3, 4, 5, 6, 10, 11].iter().map(|&field| named[field]).collect();
                assert_eq!(want.len(), N_PARTS);
                report.all("objective_parts", &context, &parts, &want);
                report.all(
                    "terminal_energy_wh/terminal_credit",
                    &context,
                    &[objective.terminal_energy_wh(&final_soc), objective.terminal_credit(&final_soc)],
                    &[num(&run["energy"]), num(&run["credit"])],
                );
            }
        }
    }
    report.finish();
}

/// Simulation und Bewertung zusammen: `evaluate` (auch ab späterem Slot) und `evaluate_batch`.
#[test]
fn evaluate_matches_python() {
    let mut report = Report::default();
    for case in DATA["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let problem = problem(&case["problem"]);
        let objective = Objective::new(&problem, Some(settings(&case["settings"]))).unwrap();
        let entries = case["plans"].as_array().unwrap();
        let plans: Vec<Plan> = entries.iter().map(|e| plan(&e["plan"], &problem)).collect();
        let batch = objective.evaluate_batch(&plans).unwrap();
        for (index, (entry, plan)) in entries.iter().zip(&plans).enumerate() {
            let want = vec(&entry["batch"]);
            let got = [
                batch.balance_eur[index],
                batch.terminal_value_eur[index],
                batch.vehicle_target_penalty_eur[index],
                batch.full_charge_penalty_eur[index],
                batch.ac_break_even_penalty_eur[index],
                batch.import_limit_penalty_eur[index],
                batch.total_eur[index],
                batch.comfort_penalty_eur[index],
                batch.protection_penalty_eur[index],
                batch.heat_terminal_eur[index],
                batch.vehicle_value_eur[index],
                batch.reserve_penalty_eur[index],
            ];
            report.all("evaluate_batch", &format!("{name} Plan {index}"), &got, &want);
            for run in entry["runs"].as_array().unwrap() {
                let start = run["start"].as_u64().unwrap() as usize;
                let initial = run["initial"].as_array().map(|_| vec(&run["initial"]));
                let result = simulate(&problem, plan, start, initial.as_deref(), None).unwrap();
                let earlier = run["earlier"].as_array().map(|_| arr2(&run["earlier"], start));
                let got = objective.evaluate(plan, &result, earlier.as_ref());
                report.all("evaluate", &format!("{name} Plan {index} ab {start}"), &parts_of(&got), &vec(&run["parts"]));
            }
        }
    }
    report.finish();
}

/// Wertetabelle und Vorwärtslauf des Schwanzes.
#[test]
fn replay_tail_matches_python() {
    let mut report = Report::default();
    for case in DATA["cases"].as_array().unwrap() {
        let Some(replays) = case.get("replay").and_then(Value::as_array) else { continue };
        let name = case["name"].as_str().unwrap();
        let problem = problem(&case["problem"]);
        let objective = Objective::new(&problem, Some(settings(&case["settings"]))).unwrap();
        let t = objective.curve().trace.as_ref().unwrap();
        for (row, want) in case["value_table_rows"].as_object().unwrap() {
            report.all("value_table", name, t.value_table.row(row.parse().unwrap()), &vec(want));
        }
        let (axis, levels, values, fields, tables, rates, i_fields, curve_x, curve_y) = &t.kernel_args;
        let (prices, loads, pvs, tariffs) = &t.arrays;
        for replay in replays {
            let mut steps = Arr2::filled(prices.len(), RP_COLUMNS, 0.0);
            let mut candidates = Arr2::filled(prices.len(), t.actions.rows, 0.0);
            replay_tail(
                prices,
                loads,
                pvs,
                tariffs,
                &t.states,
                &t.value_table,
                &t.actions,
                &t.constants,
                axis,
                levels,
                values,
                fields,
                tables,
                rates,
                i_fields,
                curve_x,
                curve_y,
                num(&replay["start"]),
                &mut steps,
                &mut candidates,
                t.import_excess_eur_per_wh,
            );
            report.all("replay_tail", name, &steps.data, &arr2(&replay["steps"], RP_COLUMNS).data);
            let want = arr2(&replay["candidates"], t.actions.rows);
            report.all("replay_tail", name, &candidates.data, &want.data);
        }
    }
    report.finish();
}

/// Schwanzplan und Übersicht; beide dienen nur der Diagnose.
#[test]
fn tail_reports_match_python() {
    let mut report = Report::default();
    for case in DATA["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let problem = problem(&case["problem"]);
        let objective = Objective::new(&problem, Some(settings(&case["settings"]))).unwrap();
        let want = &case["diagnostics"];
        let got = tail_diagnostics(objective.curve());
        assert_eq!(got.is_some(), want.is_object(), "{name}");
        if let Some(d) = got {
            let got = [
                d.slots as f64,
                d.slot_hours,
                d.soc_grid_points as f64,
                d.min_import_price_euro_per_kwh,
                d.max_import_price_euro_per_kwh,
                d.min_feed_in_tariff_euro_per_kwh,
                d.max_feed_in_tariff_euro_per_kwh,
                d.negative_import_price_slots as f64,
                d.positive_battery_export_slots as f64,
            ];
            let keys = [
                "slots",
                "slot_hours",
                "soc_grid_points",
                "min_import_price_euro_per_kwh",
                "max_import_price_euro_per_kwh",
                "min_feed_in_tariff_euro_per_kwh",
                "max_feed_in_tariff_euro_per_kwh",
                "negative_import_price_slots",
                "positive_battery_export_slots",
            ];
            report.all("tail_diagnostics", name, &got, &keys.map(|key| num(&want[key])));
        }
        for entry in case["tail_plans"].as_array().unwrap() {
            let plan = tail_plan(objective.curve(), num(&entry["energy"]), num(&entry["hours"]));
            let rows = entry["rows"].as_array().unwrap();
            assert_eq!(plan.len(), rows.len(), "{name}");
            for (p, want) in plan.iter().zip(rows) {
                assert_eq!(p.action, want["action"].as_str().unwrap(), "{name}");
                assert_eq!(p.alternative_action, want["alternative_action"].as_str().unwrap(), "{name}");
                let got = [
                    p.slot as f64,
                    p.hour_from_start,
                    p.decision_margin_euro,
                    p.soc_start_percentage,
                    p.soc_end_percentage,
                    p.pv_wh,
                    p.load_wh,
                    p.grid_import_wh,
                    p.grid_export_wh,
                    p.battery_charge_wh,
                    p.battery_discharge_wh,
                    p.import_price_euro_per_kwh,
                    p.feed_in_tariff_euro_per_kwh,
                    p.slot_value_euro,
                    p.remaining_value_euro,
                    p.ac_charge_factor,
                    p.dc_charge_allowed as f64,
                    p.discharge_allowed as f64,
                    p.battery_grid_export_factor,
                ];
                let keys = [
                    "slot",
                    "hour_from_start",
                    "decision_margin_euro",
                    "soc_start_percentage",
                    "soc_end_percentage",
                    "pv_wh",
                    "load_wh",
                    "grid_import_wh",
                    "grid_export_wh",
                    "battery_charge_wh",
                    "battery_discharge_wh",
                    "import_price_euro_per_kwh",
                    "feed_in_tariff_euro_per_kwh",
                    "slot_value_euro",
                    "remaining_value_euro",
                    "ac_charge_factor",
                    "dc_charge_allowed",
                    "discharge_allowed",
                    "battery_grid_export_factor",
                ];
                report.all("tail_plan", name, &got, &keys.map(|key| num(&want[key])));
            }
        }
    }
    report.finish();
}

#[test]
fn invalid_input_is_rejected() {
    let case = &DATA["cases"][0];
    let problem = problem(&case["problem"]);
    let mut thermal = problem.clone();
    thermal.thermal = vec![crate::devices::thermal::ThermalParams::sample(thermal.slots())];
    assert!(Objective::new(&thermal, None).is_ok());
    let wrong = ObjectiveSettings { vehicle_targets: vec![None, None], ..ObjectiveSettings::default() };
    assert!(Objective::new(&problem, Some(wrong)).is_err());
}

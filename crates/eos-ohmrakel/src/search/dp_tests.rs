//! Vergleich von actions/checks/appliances/dpkernel mit Werten aus dem echten OHMRAKEL42
//! (`dp_testdata.json`, erzeugt mit `rust/raw/dp/gen.py`).
use super::*;
use crate::devices::appliance::ApplianceParams;
use crate::devices::inverter::InverterParams;
use crate::devices::storage::StorageParams;
use crate::kernel::problem::{GridConnection, Plan, PlanningProblem};
use crate::kernel::simulate::simulate;
use crate::objective::{Objective, ObjectiveSettings, TerminalValueSettings};
use crate::search::actions::{ActionTable, battery_actions, drop_cut_charge, normalize_discharge, release_reserve, thin, vehicle_actions};
use crate::search::appliances::{cycle_rows, joint_rows, joint_size};
use crate::search::checks::{Violation, check_plan, repair_plan};
use crate::search::settings::{ApplianceSchedule, SearchEffort, SearchSettings, SearchSpace};
use serde_json::Value;

fn data() -> Value {
    serde_json::from_str(include_str!("dp_testdata.json")).unwrap()
}
fn arr(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap()
}
fn num(v: &Value) -> f64 {
    v.as_f64().unwrap()
}
fn int(v: &Value) -> i64 {
    v.as_i64().unwrap()
}
fn f64s(v: &Value) -> Vec<f64> {
    arr(v).iter().map(num).collect()
}
fn i64s(v: &Value) -> Vec<i64> {
    arr(v).iter().map(int).collect()
}
fn rows_f(v: &Value, cols: usize) -> Arr2<f64> {
    Arr2::from_rows(&arr(v).iter().map(f64s).collect::<Vec<_>>(), cols)
}
fn rows_i(v: &Value, cols: usize) -> Arr2<i64> {
    Arr2::from_rows(&arr(v).iter().map(i64s).collect::<Vec<_>>(), cols)
}
fn curve(v: &Value) -> Option<Vec<(f64, f64)>> {
    v.as_array().map(|points| points.iter().map(|p| (num(&p[0]), num(&p[1]))).collect())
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
        charge_rates: f64s(&v["charge_rates"]),
        is_vehicle: v["is_vehicle"].as_bool().unwrap(),
        available: v["available"].as_array().map(|a| a.iter().map(|x| x.as_bool().unwrap()).collect()),
        peak_shaving: v["peak_shaving"].as_bool().unwrap(),
        discharge_floor_pct: v["discharge_floor_pct"].as_array().map(|_| f64s(&v["discharge_floor_pct"])),
        ..Default::default()
    }
}

fn problem(v: &Value) -> PlanningProblem {
    let inverter = |i: &Value| InverterParams {
        max_power_w: num(&i["max_power_w"]),
        battery_index: i["battery_index"].as_u64().map(|b| b as usize),
        dc_to_ac_efficiency: num(&i["dc_to_ac_efficiency"]),
        ac_to_dc_efficiency: num(&i["ac_to_dc_efficiency"]),
        dc_to_ac_efficiency_curve: curve(&i["dc_to_ac_efficiency_curve"]),
        ac_to_dc_efficiency_curve: curve(&i["ac_to_dc_efficiency_curve"]),
        max_ac_charge_power_w: i["max_ac_charge_power_w"].as_f64(),
        ac_charge_limits_total_charge: i["ac_charge_limits_total_charge"].as_bool().unwrap(),
        dc_to_ac_efficiency_reference_load_fraction: num(&i["dc_to_ac_efficiency_reference_load_fraction"]),
    };
    PlanningProblem {
        slot_duration_h: num(&v["slot_duration_h"]),
        pv_wh: f64s(&v["pv_wh"]),
        load_wh: f64s(&v["load_wh"]),
        import_price_per_wh: f64s(&v["import_price_per_wh"]),
        feed_in_tariff_per_wh: f64s(&v["feed_in_tariff_per_wh"]),
        batteries: arr(&v["batteries"]).iter().map(storage).collect(),
        vehicles: arr(&v["vehicles"]).iter().map(storage).collect(),
        inverters: arr(&v["inverters"]).iter().map(inverter).collect(),
        appliances: arr(&v["appliances"])
            .iter()
            .map(|a| ApplianceParams {
                run_energy_wh: f64s(&a["run_energy_wh"]),
                pinned_load_wh: a["pinned_load_wh"].as_array().map(|p| p.iter().map(num).collect()),
            })
            .collect(),
        appliance_cycles: i64s(&v["appliance_cycles"]).iter().map(|&c| c as usize).collect(),
        grid: GridConnection { import_limit_w: v["import_limit_w"].as_f64(), export_limit_w: v["export_limit_w"].as_f64() },
        first_slot_fraction: num(&v["first_slot_fraction"]),
        direct_marketing: v["direct_marketing"].as_bool().unwrap(),
        ..Default::default()
    }
    .validated()
    .unwrap()
}

fn settings(v: &Value) -> SearchSettings {
    let lists = |v: &Value| arr(v).iter().map(f64s).collect::<Vec<_>>();
    let out = SearchSettings {
        discharge_levels: f64s(&v["discharge_levels"]),
        export_levels: f64s(&v["export_levels"]),
        pv_charge_switchable: v["pv_charge_switchable"].as_bool().unwrap(),
        battery_discharge_levels: lists(&v["battery_discharge_levels"]),
        battery_export_levels: lists(&v["battery_export_levels"]),
        battery_pv_switchable: arr(&v["battery_pv_switchable"]).iter().map(|x| x.as_bool().unwrap()).collect(),
        ..Default::default()
    };
    out.validate().unwrap();
    // Die Paarvorgaben stammen aus den Python-Vorgabewerten.
    assert_eq!(out.pair_cells as i64, int(&v["pair_cells"]));
    assert_eq!(out.pair_corridor as i64, int(&v["pair_corridor"]));
    assert_eq!(out.pair_levels as i64, int(&v["pair_levels"]));
    out
}

fn plan(v: &Value, problem: &PlanningProblem) -> Plan {
    let slots = problem.slots();
    let starts = &v["appliance_starts"];
    let cols = arr(starts).first().map_or(1, |row| arr(row).len());
    Plan {
        battery_grid_charge: rows_f(&v["battery_grid_charge"], slots),
        battery_discharge_limit: rows_f(&v["battery_discharge_limit"], slots),
        battery_pv_charge: rows_f(&v["battery_pv_charge"], slots),
        battery_export: rows_f(&v["battery_export"], slots),
        vehicle_charge: rows_f(&v["vehicle_charge"], slots),
        appliance_starts: rows_i(starts, cols),
        thermal_heat_w: Arr2::filled(0, slots, 0.0),
    }
}

fn table(v: &Value) -> ActionTable {
    let slots = arr(&v["values"]).len();
    let count = arr(&v["values"][0]).len();
    let mut values = Arr3::filled(slots, count, 4, 0.0);
    for t in 0..slots {
        for a in 0..count {
            for c in 0..4 {
                values[(t, a, c)] = num(&v["values"][t][a][c]);
            }
        }
    }
    let valid = rows_i(&v["valid"], count);
    ActionTable {
        values,
        valid: Arr2 { rows: slots, cols: count, data: valid.data.iter().map(|&x| x as u8).collect() },
        extra: rows_f(&v["extra"], count),
    }
}

fn violations(v: &Value) -> Vec<Violation> {
    arr(v)
        .iter()
        .map(|x| Violation {
            device: x[0].as_str().unwrap().to_string(),
            index: int(&x[1]) as usize,
            slot: int(&x[2]) as usize,
            reason: x[3].as_str().unwrap().to_string(),
        })
        .collect()
}

fn objective(problem: &PlanningProblem) -> Objective {
    let settings = ObjectiveSettings {
        terminal_value: TerminalValueSettings { fixed_price_per_wh: 0.0002, ..Default::default() },
        ..Default::default()
    };
    Objective::new(problem, Some(settings)).unwrap()
}

/// Größte Abweichung; jede Abweichung wird gemeldet, gefordert ist bitgleich (0).
fn max_diff(a: &[f64], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).fold(0.0, |worst: f64, (x, y)| {
        if x.to_bits() == y.to_bits() || x == y {
            worst
        } else {
            let diff = (x - y).abs();
            assert!(diff.is_finite(), "{x} gegen {y}");
            worst.max(diff)
        }
    })
}

/// Fälle der alten Referenz (Python 5ac39467 mit SoC-Vorfilter), deren Release-Sollwerte seit
/// EOS 0974b4cc überholt sind: `release_reserve` hat den SoC-Vorfilter entfernt und gibt auch
/// Slots über der Entladeuntergrenze frei (einziger Unterschied je Eintrag: die Freigabe
/// `battery_discharge_limit` 0.0 → 1.0 an genau den vom Vorfilter ausgeschlossenen Slots,
/// `soc_wh > floors + 1e-6`; Messung in `.qwen/ursache.md` §10.4). Das Orakel
/// `tools/ohm-orakel/nachzug-0974b4cc` prüft das neue Verhalten. Einträge als (Fallname, Index in
/// `case["release"]`); Muster wie `UEBERHOLT_0974B4CC` in `search/search/tests.rs`: Erwartung
/// unverändert, Eintrag nur übersprungen.
const RELEASE_UEBERHOLT_0974B4CC: [(&str, usize); 6] = [
    ("reserve_last", 1),
    ("reserve_last", 3),
    ("reserve_spitze", 0),
    ("reserve_spitze", 1),
    ("reserve_spitze", 2),
    ("reserve_spitze", 3),
];

#[test]
fn vorgaben_und_stufen() {
    let s = SearchSettings::default();
    s.validate().unwrap();
    assert_eq!(s.discharge_levels, [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0]);
    for (name, transitions, passes) in [("LOW", 10_000, 4), ("NORMAL", 30_000, 8), ("HIGH", 100_000, 12)] {
        let s = SearchSettings::with_effort(SearchEffort::parse(name).unwrap());
        assert_eq!((s.dp_transitions, s.max_passes), (transitions, passes));
    }
    let bad = SearchSettings { export_levels: vec![0.0], ..Default::default() };
    assert!(bad.validate().is_err());
}

#[test]
fn ausduennen_wie_python() {
    for case in arr(&data()["thin"]) {
        let n = int(&case["n"]);
        let levels: Vec<f64> = (1..=n).map(|j| j as f64 / n as f64).collect();
        assert_eq!(thin(&levels, int(&case["count"]) as usize), f64s(&case["out"]), "{case}");
    }
}

#[test]
fn brauchbare_zustaende_wie_python() {
    let data = data();
    let cases = arr(&data["usable"]);
    assert_eq!(cases.len(), 70);
    for c in cases {
        let vehicle = c[4].as_bool().unwrap();
        let got = usable(&f64s(&c[0]), num(&c[1]), num(&c[2]), num(&c[3]), vehicle);
        assert_eq!(got, c[5].as_bool().unwrap(), "{c}");
    }
}

#[test]
fn geraetestarts_wie_python() {
    for case in arr(&data()["appliances"]) {
        let schedule = ApplianceSchedule {
            allowed_starts: arr(&case["allowed_starts"]).iter().map(i64s).collect(),
            min_gap_slots: int(&case["min_gap_slots"]),
            first_gap_slots: None,
        };
        let cycles = int(&case["cycles"]) as usize;
        let lists = |v: &Value| arr(v).iter().map(i64s).collect::<Vec<_>>();
        let (count, windows) = schedule.runnable(cycles);
        assert_eq!((count as i64, windows), (int(&case["count"]), lists(&case["windows"])));
        assert_eq!(joint_size(&schedule, cycles) as i64, int(&case["size"]));
        let rows = joint_rows(&schedule, cycles);
        assert_eq!(rows, lists(&case["rows"]));
        for cycle in 0..cycles {
            let moved = cycle_rows(&schedule, &rows[rows.len() / 2], cycle);
            assert_eq!(moved, lists(&case["cycle_rows"][cycle]));
        }
    }
}

#[test]
fn aktionslisten_wie_python() {
    for case in arr(&data()["cases"]) {
        let name = case["name"].as_str().unwrap();
        let problem = problem(&case["problem"]);
        let settings = settings(&case["settings"]);
        let plan = plan(&case["plan"], &problem);
        let objective = objective(&problem);
        for battery in 0..problem.batteries.len() {
            let cost = objective.break_even_cost_per_level(battery);
            assert_eq!(cost, f64s(&case["cost_per_level"][battery]), "{name}");
            for (n, count) in [None, Some(2)].into_iter().enumerate() {
                let got = battery_actions(&problem, &objective, &settings, &plan, battery, count);
                let want = table(&case["battery_actions"][battery][n]);
                assert_eq!(got.unwrap(), want, "{name} Akku {battery} {count:?}");
            }
        }
        for vehicle in 0..problem.vehicles.len() {
            for (n, count) in [None, Some(2)].into_iter().enumerate() {
                let got = vehicle_actions(&problem, &plan, vehicle, count).unwrap();
                let want = table(&case["vehicle_actions"][vehicle][n]);
                assert_eq!(got, want, "{name} Auto {vehicle} {count:?}");
            }
        }
    }
}

#[test]
fn pruefen_reparieren_normalisieren_wie_python() {
    for case in arr(&data()["cases"]) {
        let name = case["name"].as_str().unwrap();
        let problem = problem(&case["problem"]);
        let settings = settings(&case["settings"]);
        let rough = plan(&case["rough"], &problem);
        for check in arr(&case["checks"]) {
            let space = check["space"].as_array().map(|list| SearchSpace {
                appliances: list
                    .iter()
                    .map(|s| ApplianceSchedule {
                        allowed_starts: arr(&s["allowed_starts"]).iter().map(i64s).collect(),
                        min_gap_slots: int(&s["min_gap_slots"]),
                        first_gap_slots: None,
                    })
                    .collect(),
            });
            let space = space.as_ref();
            let run = |p: &Plan| check_plan(&problem, p, space, Some(&settings)).unwrap();
            assert_eq!(run(&rough), violations(&check["rough_violations"]), "{name}");
            let mixed = plan(&check["mixed"], &problem);
            assert_eq!(run(&mixed), violations(&check["mixed_violations"]), "{name}");
            let repaired = repair_plan(&problem, &rough, space, Some(&settings)).unwrap();
            assert_eq!(repaired, plan(&check["repaired"], &problem), "{name}");
            assert_eq!(run(&repaired), violations(&check["repaired_violations"]), "{name}");
        }
        let loose = plan(&case["normalize_in"], &problem);
        let want = plan(&case["normalize_out"], &problem);
        assert_eq!(normalize_discharge(&problem, &loose, &settings, None).unwrap(), want, "{name}");
        let reference = simulate(&problem, &loose, 0, None, None).unwrap();
        let got = normalize_discharge(&problem, &loose, &settings, Some(&reference)).unwrap();
        assert_eq!(got, want, "{name}");
        // Neu im Release 5ac39467: Freigabe an der Reserve und Kappung mit gespeicherter Energie.
        for (index, entry) in arr(&case["release"]).iter().enumerate() {
            let input = plan(&entry["in"], &problem);
            let reference = simulate(&problem, &input, 0, None, None).unwrap();
            let released = release_reserve(&problem, &input, &settings, None).unwrap();
            // Überholte Alt-Sollwerte (siehe RELEASE_UEBERHOLT_0974B4CC): wie UEBERHOLT_0974B4CC
            // (search/search/tests.rs) nur den Sollwert-Vergleich überspringen – Erwartung unverändert, die übrigen Prüfungen laufen.
            if !RELEASE_UEBERHOLT_0974B4CC.contains(&(name, index)) {
                assert_eq!(released, plan(&entry["out"], &problem), "{name} release_reserve {index}");
            }
            let again = release_reserve(&problem, &input, &settings, Some(&reference)).unwrap();
            assert_eq!(again, released, "{name} release_reserve mit Referenz {index}");
            let dropped = drop_cut_charge(&problem, &input).unwrap();
            assert_eq!(dropped, plan(&entry["drop"], &problem), "{name} drop_cut_charge {index}");
        }
    }
}

fn kern(problem: &PlanningProblem) -> Kern {
    let data = problem.kernel_arrays();
    let mut constants_rest = data.constants.clone();
    constants_rest[1] = 1.0;
    Kern {
        constants_first: data.constants.clone(),
        constants_rest,
        load_axis: data.load_axis,
        load_levels: data.load_levels,
        load_values: data.load_values,
        s_fields: data.storage_fields.clone(),
        s_tables: data.storage_tables.clone(),
        s_rates: data.storage_rates.clone(),
        i_fields: data.inverter_fields.clone(),
        curve_x: data.curve_x.clone(),
        curve_y: data.curve_y.clone(),
        s_floor: data.storage_floor.clone(),
    }
}

#[test]
fn einzelplanung_wie_python() {
    let (mut runs, mut worst) = (0, 0.0f64);
    for case in arr(&data()["cases"]) {
        let name = case["name"].as_str().unwrap();
        // Sollwert seit EOS 0974b4cc überholt (Spitzenkappung bis zur Entladeuntergrenze, OHM-Nachzug 02).
        if crate::search::search::tests::UEBERHOLT_0974B4CC.contains(&name) {
            continue;
        }
        let problem = problem(&case["problem"]);
        let kern = kern(&problem);
        let slots = problem.slots();
        let plan = plan(&case["plan"], &problem);
        let dp = &case["dp"];
        let soc_path = rows_f(&dp["soc_path"], slots);
        for run in arr(&dp["single"]) {
            let storage = int(&run["storage"]) as usize;
            let table = table(&run["table"]);
            let mut chosen = Arr2::filled(slots, 4, 0.0);
            let value = solve_single(
                &kern,
                storage,
                problem.batteries.len(),
                &problem.pv_wh,
                &f64s(&dp["load"]),
                &problem.import_price_per_wh,
                &problem.feed_in_tariff_per_wh,
                &problem.kernel_arrays().storage_available,
                &soc_path,
                &plan.battery_grid_charge,
                &plan.battery_discharge_limit,
                &plan.battery_pv_charge,
                &plan.battery_export,
                &plan.vehicle_charge,
                &f64s(&run["nodes"]),
                &f64s(&run["value_end"]),
                &table.values,
                &table.valid,
                &table.extra,
                num(&run["low"]),
                num(&run["high"]),
                int(&run["deadline"]),
                num(&run["target"]),
                num(&run["per_wh"]),
                &[],
                num(&dp["import_penalty_per_wh"]),
                soc_path[(storage, 0)],
                num(&run["flag"]),
                int(&run["last"]),
                &f64s(&run["reserve_wh"]),
                num(&run["reserve_per_wh"]),
                &mut chosen,
            );
            assert_eq!(chosen, rows_f(&run["chosen"], 4), "{name} Speicher {storage}");
            worst = worst.max(max_diff(&[value], &[num(&run["value"])]));
            runs += 1;
        }
    }
    println!("solve_single: {runs} Läufe, größte Abweichung {worst:e} EUR");
    // 168 Läufe der alten Referenz minus 12 von `reserve_spitze` (seit EOS 0974b4cc überholt, siehe oben).
    assert_eq!((runs, worst), (156, 0.0));
}

#[test]
fn paarplanung_wie_python() {
    let (mut runs, mut worst) = (0, 0.0f64);
    for case in arr(&data()["cases"]) {
        let name = case["name"].as_str().unwrap();
        let problem = problem(&case["problem"]);
        let kern = kern(&problem);
        let slots = problem.slots();
        let plan = plan(&case["plan"], &problem);
        let dp = &case["dp"];
        let corridor = int(&case["settings"]["pair_corridor"]) as usize;
        let labels = (2 * corridor + 1).pow(2);
        for run in arr(&dp["pair"]) {
            let (a, b) = (int(&run["a"]) as usize, int(&run["b"]) as usize);
            let (table_a, table_b) = (table(&run["table_a"]), table(&run["table_b"]));
            let reserve_rows = arr(&run["reserve_wh"]);
            let reserve_cols = reserve_rows.first().map_or(0, |row| arr(row).len());
            let reserve_wh = rows_f(&run["reserve_wh"], reserve_cols);
            assert_eq!(reserve_wh.rows, 2);
            let reserve_per_wh = f64s(&run["reserve_per_wh"]);
            let float = || Arr2::filled(slots + 1, labels, 0.0);
            let whole = || Arr2::filled(slots + 1, labels, 0i64);
            let (mut cost, mut state_a, mut state_b) = (float(), float(), float());
            let (mut back, mut back_a, mut back_b) = (whole(), whole(), whole());
            solve_pair(
                &kern,
                a,
                b,
                problem.batteries.len(),
                &problem.pv_wh,
                &f64s(&dp["load"]),
                &problem.import_price_per_wh,
                &problem.feed_in_tariff_per_wh,
                &problem.kernel_arrays().storage_available,
                &rows_f(&dp["soc_path"], slots),
                &f64s(&dp["soc_final"]),
                &plan.battery_grid_charge,
                &plan.battery_discharge_limit,
                &plan.battery_pv_charge,
                &plan.battery_export,
                &plan.vehicle_charge,
                &table_a.values,
                &table_a.valid,
                &table_a.extra,
                &table_b.values,
                &table_b.valid,
                &table_b.extra,
                &rows_f(&run["geometry"], 6),
                corridor,
                &i64s(&run["deadlines"]),
                [&[], &[]],
                num(&dp["import_penalty_per_wh"]),
                &reserve_wh,
                [reserve_per_wh[0], reserve_per_wh[1]],
                &mut cost,
                &mut state_a,
                &mut state_b,
                &mut back,
                &mut back_a,
                &mut back_b,
            );
            assert_eq!(back, rows_i(&run["back_label"], labels), "{name} {a}/{b}");
            assert_eq!(back_a, rows_i(&run["back_a"], labels), "{name} {a}/{b}");
            assert_eq!(back_b, rows_i(&run["back_b"], labels), "{name} {a}/{b}");
            let want: Vec<f64> =
                arr(&run["cost"]).iter().flat_map(|row| arr(row).iter().map(|x| x.as_f64().unwrap_or(f64::INFINITY))).collect();
            worst = worst.max(max_diff(&cost.data, &want));
            worst = worst.max(max_diff(&state_a.data, &rows_f(&run["state_a"], labels).data));
            worst = worst.max(max_diff(&state_b.data, &rows_f(&run["state_b"], labels).data));
            runs += 1;
        }
    }
    println!("solve_pair: {runs} Läufe, größte Abweichung {worst:e}");
    assert_eq!((runs, worst), (20, 0.0));
}

#[test]
fn waerme_wird_geprueft_und_repariert() {
    // Wärmegeräte sind unterstützt: Prüfung, Reparatur und die Aktionslisten rechnen mit ihnen.
    let case = &data()["cases"][0];
    let mut problem = problem(&case["problem"]);
    problem.thermal = vec![crate::devices::thermal::ThermalParams::sample(problem.slots())];
    let mut plan = crate::kernel::problem::Plan::idle(&problem);
    assert!(check_plan(&problem, &plan, None, None).unwrap().iter().all(|v| v.device != "thermal"));
    // Eine Wärme über der Betriebstabelle wird gemeldet, die Reparatur schneidet sie zurück.
    plan.thermal_heat_w[(0, 0)] = 1e9;
    let found = check_plan(&problem, &plan, None, None).unwrap();
    assert!(found.iter().any(|v| v.device == "thermal" && v.reason == "heat not finite or above the table"), "{found:?}");
    let repaired = repair_plan(&problem, &plan, None, None).unwrap();
    assert!(repaired.thermal_heat_w[(0, 0)] < 1e9);
    assert!(check_plan(&problem, &repaired, None, None).unwrap().iter().all(|v| v.device != "thermal"));
}

/// Fix (b) aus 0f55a853, wie `test_a_cut_level_that_changes_the_stored_energy_stays`: Mit Ladekurve und
/// `ac_charge_limits_total_charge` senkt die auf 0 Wh gekappte Netzladestufe noch die PV-Ladeleistung, die
/// die Kurve besser speichert. Rohladung und Bezug bleiben gleich, die gespeicherte Energie nicht: die
/// Stufe bleibt.
#[test]
fn a_cut_level_that_changes_the_stored_energy_stays() {
    let storage = StorageParams {
        capacity_wh: 1000.0,
        initial_soc_pct: 55.0,
        charging_efficiency: 0.9,
        discharging_efficiency: 1.0,
        max_charge_power_w: 1000.0,
        max_discharge_power_w: 1000.0,
        peak_shaving: true,
        charging_efficiency_curve: Some(vec![(0.5, 0.8), (1.0, 0.9)]),
        ..Default::default()
    };
    let inverter = InverterParams {
        max_power_w: 5000.0,
        battery_index: Some(0),
        ac_to_dc_efficiency: 1.0,
        dc_to_ac_efficiency: 1.0,
        ac_charge_limits_total_charge: true,
        ..Default::default()
    };
    let problem = PlanningProblem {
        slot_duration_h: 1.0,
        pv_wh: vec![1000.0, 0.0],
        load_wh: vec![0.0; 2],
        import_price_per_wh: vec![3e-4; 2],
        feed_in_tariff_per_wh: vec![0.0; 2],
        batteries: vec![storage],
        inverters: vec![inverter],
        grid: GridConnection { import_limit_w: Some(0.0), export_limit_w: None },
        ..Default::default()
    }
    .validated()
    .unwrap();
    let mut plan = Plan::idle(&problem);
    plan.battery_discharge_limit.row_mut(0).fill(0.0);
    plan.battery_pv_charge.row_mut(0).fill(1.0);
    plan.battery_grid_charge.row_mut(0).fill(0.0);
    plan.battery_grid_charge[(0, 0)] = 0.5;
    let before = simulate(&problem, &plan, 0, None, None).unwrap();
    assert_eq!(before.battery_grid_charge_ac_wh[(0, 0)], 0.0);
    let after = simulate(&problem, &drop_cut_charge(&problem, &plan).unwrap(), 0, None, None).unwrap();
    assert_eq!(after.charge_stored_wh, before.charge_stored_wh);
    assert_eq!(after.soc_wh, before.soc_wh);
    assert_eq!(after.final_soc_wh, before.final_soc_wh);
}

/// Vier Akku-Spalten eines Plans je Akku, zum Vergleich mit den Werten aus Python.
fn battery_rows(plan: &Plan) -> [Vec<Vec<f64>>; 4] {
    let rows = |a: &Arr2<f64>| (0..a.rows).map(|r| a.row(r).to_vec()).collect::<Vec<_>>();
    [rows(&plan.battery_grid_charge), rows(&plan.battery_discharge_limit), rows(&plan.battery_pv_charge), rows(&plan.battery_export)]
}

/// Mutante 51: `release_reserve` vergleicht auch die gespeicherte Ladeenergie mit der Referenz. Problem wie
/// `test_release_allows_discharging_only_where_the_plan_holds_at_the_floor` (Python): Slot 3 hält an der
/// Untergrenze und wird freigegeben. Weicht in der Referenz nur `charge_stored_wh` in Slot 3 ab, bleibt das Halten.
/// Sollwerte aus Release 5ac39467 (`rust-release/gen/einzel`, `release_reserve(..., reference)`). Im Simulator
/// selbst ändert eine Freigabe die gespeicherte Energie nie ohne die Rohladung; der Test prüft den Vertrag
/// gegen eine übergebene Referenz.
#[test]
fn release_compares_the_stored_charge_with_the_reference() {
    let storage = StorageParams {
        capacity_wh: 10_000.0,
        initial_soc_pct: 50.0,
        min_soc_pct: 10.0,
        charging_efficiency: 1.0,
        discharging_efficiency: 1.0,
        max_charge_power_w: 5_000.0,
        max_discharge_power_w: 5_000.0,
        discharge_floor_pct: Some(vec![0.0, 40.0, 40.0, 40.0]),
        ..Default::default()
    };
    let inverter =
        InverterParams { max_power_w: 10_000.0, battery_index: Some(0), max_ac_charge_power_w: Some(5_000.0), ..Default::default() };
    let problem = PlanningProblem {
        slot_duration_h: 1.0,
        pv_wh: vec![0.0; 4],
        load_wh: vec![1000.0; 4],
        import_price_per_wh: vec![3e-4; 4],
        feed_in_tariff_per_wh: vec![7e-5; 4],
        batteries: vec![storage],
        inverters: vec![inverter],
        ..Default::default()
    }
    .validated()
    .unwrap();
    let mut plan = Plan::idle(&problem);
    plan.battery_discharge_limit.row_mut(0).fill(0.0);
    plan.battery_pv_charge.row_mut(0).fill(0.0);
    plan.battery_discharge_limit[(0, 2)] = 1.0;
    let settings = SearchSettings { discharge_levels: vec![1.0], ..Default::default() };
    let sim = simulate(&problem, &plan, 0, None, None).unwrap();
    assert_eq!(sim.charge_stored_wh.row(0), &[0.0; 4]);
    let plain = release_reserve(&problem, &plan, &settings, Some(&sim)).unwrap();
    let mut changed = sim.clone();
    changed.charge_stored_wh[(0, 3)] += 1.0;
    let kept = release_reserve(&problem, &plan, &settings, Some(&changed)).unwrap();
    let zeros = vec![vec![0.0; 4]];
    assert_eq!(battery_rows(&plain), [zeros.clone(), vec![vec![0.0, 0.0, 1.0, 1.0]], vec![vec![0.0, 0.0, 0.0, 1.0]], zeros.clone()]);
    assert_eq!(battery_rows(&kept), battery_rows(&plan));
}

/// Mutante 55: Der Paarzug bepreist den Fehlbetrag zur Reserve nach dem letzten Slot (nur dort gefordert, 50 %).
/// Ohne diesen Endterm entlädt der Zug den zweiten Akku bis zum Mindestladestand (1000 statt 1500 Wh).
/// Sollwerte aus Release 5ac39467 (`rust-release/gen/einzel`, `MoveContext.plan_pair`).
#[test]
fn a_pair_move_prices_the_reserve_after_the_last_slot() {
    use crate::objective::ReserveTargets;
    use crate::search::moves::MoveContext;
    let storage = StorageParams {
        capacity_wh: 10_000.0,
        initial_soc_pct: 55.0,
        min_soc_pct: 10.0,
        charging_efficiency: 1.0,
        discharging_efficiency: 1.0,
        max_charge_power_w: 5_000.0,
        max_discharge_power_w: 5_000.0,
        ..Default::default()
    };
    let inverter = |battery| InverterParams {
        max_power_w: 10_000.0,
        battery_index: Some(battery),
        max_ac_charge_power_w: Some(5_000.0),
        ..Default::default()
    };
    let problem = PlanningProblem {
        slot_duration_h: 1.0,
        pv_wh: vec![0.0; 4],
        load_wh: vec![3000.0; 4],
        import_price_per_wh: vec![3e-4, 3e-4, 3e-4, 2e-3],
        feed_in_tariff_per_wh: vec![7e-5; 4],
        batteries: vec![storage.clone(), storage],
        inverters: vec![inverter(0), inverter(1)],
        ..Default::default()
    }
    .validated()
    .unwrap();
    let end_only = ReserveTargets { floor_percent: vec![0.0; 4], required_percent: vec![0.0, 0.0, 0.0, 0.0, 50.0], relaxed_slots: 0 };
    let objective = Objective::new(
        &problem,
        Some(ObjectiveSettings {
            terminal_value: TerminalValueSettings { fixed_price_per_wh: 0.0, ..Default::default() },
            reserve_targets: vec![Some(end_only.clone()), Some(end_only)],
            reserve_miss_eur_per_pct_h: 0.5,
            ..Default::default()
        }),
    )
    .unwrap();
    let moves = MoveContext::new(&problem, &objective, SearchSettings::default());
    assert_eq!(moves.reserve(0), (vec![0.0, 0.0, 0.0, 0.0, 5000.0], 0.005));
    assert_eq!(moves.reserve(1), (vec![0.0, 0.0, 0.0, 0.0, 5000.0], 0.005));
    let plan = Plan::idle(&problem);
    let sim = simulate(&problem, &plan, 0, None, None).unwrap();
    let got = moves.plan_pair(&plan, &sim, 0, 1).unwrap().expect("ein Paarzug");
    let zeros = vec![vec![0.0; 4]; 2];
    assert_eq!(
        battery_rows(&got),
        [
            zeros.clone(),
            vec![vec![1.0, 0.5, 0.0, 0.0], vec![0.0, 0.5, 0.5, 0.0]],
            vec![vec![1.0, 1.0, 0.0, 0.0], vec![0.0, 1.0, 1.0, 0.0]],
            zeros,
        ]
    );
    assert_eq!(simulate(&problem, &got, 0, None, None).unwrap().final_soc_wh, vec![1000.0, 1500.0]);
}

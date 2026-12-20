//! Vergleich mit den echten Python-Funktionen (Sollwerte aus `rust/raw/kern/gen.py`).
//! Plattform der Sollwerte: Python unter Linux/aarch64 (seit dem Release Image `eos-sammel-test3:5ac394673159`, numpy 2.4.6).
//! Sollwerte vom Mac passen nicht: `np.interp` rechnet dort mit FMA (siehe `dense_curve`).
//! Alle Zahlen stehen als Bitmuster in der Datei, der Vergleich ist bitgenau (±0 zählt als Unterschied).
#![allow(clippy::unwrap_used)]
use serde_json::Value;

use crate::arr::Arr2;
use crate::devices::appliance::{ApplianceParams, appliance_load_wh, pack_appliances};
use crate::devices::inverter::{self as inv, InverterParams, pack_inverters};
use crate::devices::storage::{self as sto, StorageParams, pack_storages};
use crate::kernel::core;
use crate::kernel::problem::{GridConnection, Plan, PlanningProblem};
use crate::kernel::selfconsumption::{expected_direct_power_w, load_table};
use crate::kernel::simulate::{SimulationResult, simulate, simulate_batch};

const SOLL: &str = include_str!("../../data/kern_soll.json");
/// EOS v0.4.2 (#1692): PV-Obergrenze je Akku und Slot zwischen 0 und 1 (Bild eos-main:3f332dda, `kern_pv_gen.py`).
const SOLL_PV: &str = include_str!("../../data/kern_pv_soll.json");

fn floats(value: &Value) -> Vec<f64> {
    let text = value.as_str().unwrap();
    (0..text.len() / 16).map(|i| f64::from_bits(u64::from_str_radix(&text[16 * i..16 * i + 16], 16).unwrap())).collect()
}
fn float(value: &Value) -> f64 {
    floats(value)[0]
}
fn some<T>(value: &Value, read: impl Fn(&Value) -> T) -> Option<T> {
    (!value.is_null()).then(|| read(value))
}
fn list<T>(value: &Value, read: impl Fn(&Value) -> T) -> Vec<T> {
    value.as_array().unwrap().iter().map(read).collect()
}
fn curve(value: &Value) -> Option<Vec<(f64, f64)>> {
    some(value, |v| floats(v).chunks_exact(2).map(|p| (p[0], p[1])).collect())
}
fn grid(value: &Value, rows: usize, cols: usize) -> Arr2<f64> {
    let data = floats(value);
    assert_eq!(data.len(), rows * cols);
    Arr2 { rows, cols, data }
}

fn storage(v: &Value) -> StorageParams {
    let s = floats(&v["scalars"]);
    StorageParams {
        capacity_wh: s[0],
        initial_soc_pct: s[1],
        min_soc_pct: s[2],
        max_soc_pct: s[3],
        charging_efficiency: s[4],
        discharging_efficiency: s[5],
        max_charge_power_w: s[6],
        max_discharge_power_w: s[7],
        lcos_per_kwh: s[8],
        charge_rates: floats(&v["rates"]),
        peak_shaving: v["peak"].as_bool().unwrap(),
        charge_power_step_w: some(&v["step"], floats).map(|step| step[0]),
        charge_power_limit_w_by_soc: some(&v["cl"], floats),
        discharge_power_limit_w_by_soc: some(&v["dl"], floats),
        charging_efficiency_curve: curve(&v["cc"]),
        discharging_efficiency_curve: curve(&v["dc"]),
        is_vehicle: v["vehicle"].as_bool().unwrap(),
        available: some(&v["available"], |a| list(a, |x| x.as_bool().unwrap())),
        discharge_floor_pct: some(&v["floor"], floats),
        // OHM-Nachzug 01: `full_charge_hold_slots` ist nur Empfang ohne Logik; die Solldaten
        // (kern_soll.json, Stand vor 0974b4cc) tragen das Feld nicht, also der Python-Standard 0.
        full_charge_hold_slots: 0,
    }
}
fn inverter(v: &Value) -> InverterParams {
    let s = floats(&v["scalars"]);
    InverterParams {
        max_power_w: s[0],
        battery_index: v["battery"].as_u64().map(|b| b as usize),
        dc_to_ac_efficiency: s[1],
        ac_to_dc_efficiency: s[2],
        dc_to_ac_efficiency_curve: curve(&v["d"]),
        ac_to_dc_efficiency_curve: curve(&v["a"]),
        max_ac_charge_power_w: some(&v["max_ac"], float),
        ac_charge_limits_total_charge: v["total"].as_bool().unwrap(),
        dc_to_ac_efficiency_reference_load_fraction: s[3],
    }
}
fn appliance(v: &Value) -> ApplianceParams {
    ApplianceParams { run_energy_wh: floats(&v["run"]), pinned_load_wh: some(&v["pinned"], floats) }
}
fn problem(v: &Value) -> PlanningProblem {
    PlanningProblem {
        slot_duration_h: float(&v["slot_h"]),
        pv_wh: floats(&v["pv"]),
        load_wh: floats(&v["load"]),
        import_price_per_wh: floats(&v["price"]),
        feed_in_tariff_per_wh: floats(&v["tariff"]),
        batteries: list(&v["batteries"], storage),
        vehicles: list(&v["vehicles"], storage),
        inverters: list(&v["inverters"], inverter),
        appliances: list(&v["appliances"], appliance),
        appliance_cycles: list(&v["cycles"], |c| c.as_u64().unwrap() as usize),
        grid: GridConnection { import_limit_w: some(&v["imp"], float), export_limit_w: some(&v["exp"], float) },
        first_slot_fraction: float(&v["first"]),
        direct_marketing: v["dm"].as_bool().unwrap(),
        ..Default::default()
    }
    .validated()
    .unwrap()
}
fn plan(v: &Value, p: &PlanningProblem) -> Plan {
    let (b, n) = (p.batteries.len(), p.slots());
    let rows = list(&v["starts"], |r| list(r, |x| x.as_i64().unwrap()));
    Plan {
        battery_grid_charge: grid(&v["grid"], b, n),
        battery_discharge_limit: grid(&v["limit"], b, n),
        battery_pv_charge: grid(&v["pv"], b, n),
        battery_export: grid(&v["export"], b, n),
        vehicle_charge: grid(&v["vehicle"], p.vehicles.len(), n),
        appliance_starts: Arr2::from_rows(&rows, v["cycles"].as_u64().unwrap() as usize),
        thermal_heat_w: Arr2::filled(0, n, 0.0),
    }
}

/// Alle Felder von `SimulationResult` außer `start_slot`, mit den Python-Namen.
fn result_fields(r: &SimulationResult) -> Vec<(&'static str, Vec<f64>)> {
    macro_rules! fields {
        ($($vec:ident),*; $($arr:ident),*; $($num:ident),*) => {
            vec![$((stringify!($vec), r.$vec.clone()),)* $((stringify!($arr), r.$arr.data.clone()),)* $((stringify!($num), vec![r.$num]),)*]
        };
    }
    fields!(
        load_wh, grid_import_wh, grid_export_wh, cost_eur, revenue_eur, losses_wh, appliance_wh, import_price_per_wh,
        feed_in_tariff_per_wh, import_excess_wh, export_curtailed_wh, energy_balance_residual_wh, vehicle_loss_wh, final_soc_wh;
        soc_pct, vehicle_soc_pct, soc_wh, battery_power_w, battery_discharge_ac_wh, battery_pv_charge_wh,
        battery_grid_charge_ac_wh, vehicle_power_w, charge_raw_wh, charge_stored_wh, discharge_raw_wh, discharge_dc_wh;
        total_cost_eur, total_revenue_eur, total_balance_eur, total_losses_wh, total_import_excess_wh, total_export_curtailed_wh
    )
}

/// Sammelt Abweichungen, statt beim ersten Unterschied abzubrechen.
#[derive(Default)]
struct Check {
    values: usize,
    different: usize,
    largest: f64,
    first: String,
}

impl Check {
    fn compare(&mut self, name: &str, got: &[f64], want: &[f64]) {
        assert_eq!(got.len(), want.len(), "{name}: andere Länge");
        for (i, (g, w)) in got.iter().zip(want).enumerate() {
            self.values += 1;
            if g.to_bits() == w.to_bits() || (g.is_nan() && w.is_nan()) {
                continue;
            }
            let difference = if (g - w).is_nan() { f64::INFINITY } else { (g - w).abs() };
            self.largest = self.largest.max(difference);
            if self.different == 0 {
                self.first = format!("{name}[{i}]: Rust {g:e}, Python {w:e}");
            }
            self.different += 1;
        }
    }
    fn finish(&self, title: &str) {
        println!("{title}: {} Werte, {} verschieden, größte Abweichung {:e}", self.values, self.different, self.largest);
        assert!(self.values > 0);
        assert_eq!(self.different, 0, "{title}: größte Abweichung {:e}, zuerst {}", self.largest, self.first);
    }
}

fn check_cases(root: &Value, title: &str) {
    let mut check = Check::default();
    for case in root["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let p = problem(&case["problem"]);
        let start = case["start"].as_u64().unwrap() as usize;
        let soc = some(&case["soc"], floats);
        let reference = some(&case["ref"], |v| grid(v, p.batteries.len() + p.vehicles.len(), p.slots() - start));
        let result = simulate(&p, &plan(&case["plan"], &p), start, soc.as_deref(), reference.as_ref()).unwrap();
        assert_eq!(result.start_slot, start);
        let fields = result_fields(&result);
        let expected = case["expected"].as_object().unwrap();
        assert_eq!(fields.len(), expected.len());
        for (field, got) in fields {
            check.compare(&format!("{name}.{field}"), &got, &floats(&expected[field]));
        }
    }
    let batch = &root["batch"];
    if batch.is_null() {
        check.finish(title);
        return;
    }
    let p = problem(&batch["problem"]);
    let plans = list(&batch["plans"], |v| plan(v, &p));
    let r = simulate_batch(&p, &plans).unwrap();
    let got = [
        &r.total_cost_eur,
        &r.total_revenue_eur,
        &r.total_balance_eur,
        &r.total_losses_wh,
        &r.total_import_excess_wh,
        &r.total_export_curtailed_wh,
    ];
    for (position, values) in got.into_iter().enumerate() {
        check.compare(&format!("batch[{position}]"), values, &floats(&batch["expected"][position]));
    }
    check.finish(title);
}

fn check_units(root: &Value, title: &str) {
    let unit = &root["unit"];
    let storages = list(&unit["storages"], storage);
    let inverters = list(&unit["inverters"], inverter);
    let appliances = list(&unit["appliances"], appliance);
    let (fields, tables, rates, available) = pack_storages(&storages, 0.25, 12);
    let (i_fields, curve_x, curve_y) = pack_inverters(&inverters);
    let (run_energy, run_slots, pinned) = pack_appliances(&appliances, 12);
    let mut check = Check::default();
    for (name, got) in [
        ("fields", &fields.data),
        ("tables", &tables.data),
        ("rates", &rates.data),
        ("available", &available.data),
        ("ifields", &i_fields.data),
        ("cx", &curve_x.data),
        ("cy", &curve_y.data),
        ("run", &run_energy.data),
        ("pinned", &pinned.data),
    ] {
        check.compare(name, got, &floats(&unit[name]));
    }
    assert_eq!(run_slots, list(&unit["slots"], |v| v.as_i64().unwrap()));
    let reference: Vec<f64> = inverters[..inverters.len() - 1].iter().map(|i| inv::reference_dc_to_ac_efficiency(i, 0.25)).collect();
    check.compare("reference", &reference, &floats(&unit["reference"]));
    for load in unit["loads"].as_array().unwrap() {
        let mut out = vec![7.7; 12];
        let starts = list(&load["starts"], |v| v.as_i64().unwrap());
        let a = load["a"].as_u64().unwrap() as usize;
        appliance_load_wh(&run_energy, &run_slots, &pinned, &starts, a, 12, &mut out);
        check.compare("appliance_load_wh", &out, &floats(&load["out"]));
    }
    let calls = &unit["calls"];
    let count = storages.len();
    let filled = |index: usize, value: f64| {
        let mut array = vec![0.0; count];
        array[index] = value;
        array
    };
    // Gemeinsame Eingaben: Speicher, Wechselrichter, SoC, entnommen, geliefert, Anforderung, Faktor, Slot, Anteil.
    for c in floats(&calls["discharge"]).chunks_exact(14) {
        let s = c[0] as usize;
        let (mut soc, mut raw, mut dc) = (filled(s, c[2]), filled(s, c[3]), filled(s, c[4]));
        let (a, b) = sto::discharge(&fields, &tables, &mut soc, &mut raw, &mut dc, s, c[5], c[7], c[8], c[6], 0.0);
        check.compare("discharge", &[a, b, soc[s], raw[s], dc[s]], &c[9..]);
    }
    for c in floats(&calls["ac"]).chunks_exact(14) {
        let (s, i) = (c[0] as usize, c[1] as usize);
        let (mut soc, mut raw, mut dc) = (filled(s, c[2]), filled(s, c[3]), filled(s, c[4]));
        let (a, b) = core::discharge_to_ac(
            &fields, &tables, &mut soc, &mut raw, &mut dc, &i_fields, &curve_x, &curve_y, i, s, c[5], c[6], c[7], c[8], 0.0,
        );
        check.compare("discharge_to_ac", &[a, b, soc[s], raw[s], dc[s]], &c[9..]);
    }
    for c in floats(&calls["charge"]).chunks_exact(16) {
        let s = c[0] as usize;
        let (mut soc, mut raw, mut dc) = (filled(s, c[2]), filled(s, c[3]), filled(s, c[4]));
        let cap = vec![c[10]; count];
        let (a, b) = sto::charge(&fields, &tables, &rates, &mut soc, &mut raw, &mut dc, &cap, s, c[5], c[6], c[9] != 0.0, c[7], c[8]);
        check.compare("charge", &[a, b, soc[s], raw[s], dc[s]], &c[11..]);
    }
    for c in floats(&calls["rest"]).chunks_exact(14) {
        let (s, i) = (c[0] as usize, c[1] as usize);
        let got = [
            sto::discharge_slot_cap_wh(&fields, &tables, c[2], s, c[7], c[8]),
            sto::discharging_efficiency_at(&fields, &tables, s, c[5], c[8]),
            sto::rated_discharge_energy_dc_wh(&fields, &tables, s, c[8]),
            sto::remaining_discharge_energy_dc_wh(&fields, &tables, c[2], c[3], s, c[7], c[8], 0.0),
            // neu in 097d796a: Exportgrenze je Stufe (Stufe = c[6])
            core::rated_export_energy_ac_wh(&fields, &tables, &i_fields, &curve_x, &curve_y, i, s, c[6], c[7], c[8]),
        ];
        check.compare("Restenergie", &got, &c[9..]);
    }
    // Neu im Release 5ac39467: dieselben Eingaben mit Entladeuntergrenze `c[9]`.
    for c in floats(&calls["boden"]).chunks_exact(21) {
        let (s, i, floor) = (c[0] as usize, c[1] as usize, c[9]);
        let (mut soc, mut raw, mut dc) = (filled(s, c[2]), filled(s, c[3]), filled(s, c[4]));
        let (a, b) = sto::discharge(&fields, &tables, &mut soc, &mut raw, &mut dc, s, c[5], c[7], c[8], c[6], floor);
        check.compare("discharge mit Untergrenze", &[a, b, soc[s], raw[s], dc[s]], &c[10..15]);
        let (mut soc, mut raw, mut dc) = (filled(s, c[2]), filled(s, c[3]), filled(s, c[4]));
        let (a, b) = core::discharge_to_ac(
            &fields, &tables, &mut soc, &mut raw, &mut dc, &i_fields, &curve_x, &curve_y, i, s, c[5], c[6], c[7], c[8], floor,
        );
        check.compare("discharge_to_ac mit Untergrenze", &[a, b, soc[s], raw[s], dc[s]], &c[15..20]);
        let rest = sto::remaining_discharge_energy_dc_wh(&fields, &tables, c[2], c[3], s, c[7], c[8], floor);
        check.compare("Restenergie mit Untergrenze", &[rest], &c[20..]);
    }
    for c in floats(&calls["wr"]).chunks_exact(14) {
        let (s, i) = (c[0] as usize, c[1] as usize);
        let points = |kind: usize| i_fields[(i, inv::F_DC_TO_AC_POINTS + kind)] as usize;
        let (to_ac, to_dc) = (points(inv::DC_TO_AC), points(inv::AC_TO_DC));
        let rated = i_fields[(i, inv::F_MAX_POWER_W)] * c[7] * c[8];
        let got = [
            inv::dc_to_ac_efficiency_at(&i_fields, &curve_x, &curve_y, i, c[5], c[7], c[8]),
            inv::ac_charge_factor(&i_fields, fields[(s, sto::F_MAX_CHARGE_W)], i, c[6]),
            if to_ac > 0 { inv::solve_ac_for_dc_energy(&curve_x, &curve_y, i, to_ac, c[5], rated, c[9]) } else { 0.0 },
            if to_dc > 0 { inv::solve_ac_for_charge_dc_energy(&curve_x, &curve_y, i, to_dc, c[5], rated) } else { 0.0 },
        ];
        check.compare("Wechselrichter", &got, &c[10..]);
    }
    let (axis, levels, values) = load_table();
    for c in floats(&calls["direkt"]).chunks_exact(3) {
        check.compare("expected_direct_power_w", &[expected_direct_power_w(c[0], c[1], axis, levels, values)], &c[2..]);
    }
    check.finish(title);
}

/// Sollwerte, nur von der Referenzplattform.
fn parse(text: &str) -> Value {
    let root: Value = serde_json::from_str(text).unwrap();
    let platform = root["platform"].as_str().unwrap();
    assert!(platform.starts_with("Linux/aarch64"), "Sollwerte von {platform} statt Linux/aarch64");
    root
}

fn soll() -> Value {
    parse(SOLL)
}

#[test]
fn plans_match_python() {
    check_cases(&soll(), "Planläufe");
}

#[test]
fn pv_ceilings_match_python() {
    check_cases(&parse(SOLL_PV), "PV-Obergrenzen");
}

#[test]
fn single_functions_match_python() {
    check_units(&soll(), "Einzelfunktionen");
}

/// Großer Vergleich außerhalb des Repos (`gen.py` mit vielen Zufallsfällen).
/// Aufruf: `KERN_SOLL=/raw/kern/gross.json cargo test -- --ignored large_comparison --nocapture`
#[test]
#[ignore = "braucht die große Solldatei"]
fn large_comparison() {
    let path = std::env::var("KERN_SOLL").unwrap_or_else(|_| "/raw/kern/gross.json".to_string());
    let root = parse(&std::fs::read_to_string(path).unwrap());
    check_all_supported(&root, "Unterstützt groß");
    check_cases(&root, "Planläufe groß");
    check_units(&root, "Einzelfunktionen groß");
}

#[test]
fn thermal_problem_is_simulated_but_not_searched() {
    let mut p = problem(&soll()["cases"][0]["problem"]);
    let slots = p.slots();
    p.thermal = vec![crate::devices::thermal::ThermalParams::sample(slots)];
    let idle = Plan::idle(&p);
    assert_eq!((idle.thermal_heat_w.rows, idle.thermal_heat_w.cols), (1, slots));
    assert!(p.clone().validated().is_ok());
    let result = simulate(&p, &idle, 0, None, None).unwrap();
    assert!(result.thermal.is_some());
    assert!(simulate_batch(&p, &[idle.clone()]).is_ok());
    assert!(idle.validate(&p).is_ok());
    // Falsche Slotzahl und falsche Planform.
    let mut wrong = p.clone();
    wrong.thermal = vec![crate::devices::thermal::ThermalParams::sample(slots + 1)];
    assert!(wrong.validated().unwrap_err().contains("A thermal device covers"));
    let mut bad_plan = idle.clone();
    bad_plan.thermal_heat_w = Arr2::filled(0, slots, 0.0);
    assert!(bad_plan.validate(&p).unwrap_err().contains("thermal_heat_w has shape"));
}

#[test]
fn invalid_problems_and_calls_are_errors() {
    let p = problem(&soll()["cases"][0]["problem"]);
    let bad = |change: &dyn Fn(&mut PlanningProblem)| {
        let mut q = p.clone();
        change(&mut q);
        q.validated().unwrap_err()
    };
    assert!(bad(&|q| q.load_wh.truncate(3)).contains("load_wh"));
    assert!(bad(&|q| q.tail_pv_wh.push(1.0)).contains("tail"));
    assert!(bad(&|q| q.slot_duration_h = f64::NAN).contains("slot_duration_h"));
    assert!(bad(&|q| q.first_slot_fraction = 0.0).contains("first_slot_fraction"));
    assert!(bad(&|q| q.inverters.clear()).contains("inverter"));
    assert!(bad(&|q| q.inverters[0].battery_index = None).contains("battery"));
    assert!(bad(&|q| q.vehicles.push(StorageParams::default())).contains("Vehicles"));
    assert!(bad(&|q| q.appliance_cycles = vec![1]).contains("appliance_cycles"));
    let idle = Plan::idle(&p);
    assert!(simulate(&p, &idle, 1, None, None).is_err());
    assert!(simulate(&p, &idle, p.slots() + 1, Some(&[0.0]), None).is_err());
    assert!(simulate(&p, &idle, 0, Some(&[]), None).is_err());
    assert!(simulate(&p, &idle, 0, None, Some(&Arr2::filled(1, 2, 0.0))).is_err());
    let mut wrong = idle.clone();
    wrong.battery_export = Arr2::filled(1, 2, 0.0);
    assert!(simulate(&p, &wrong, 0, None, None).is_err());
}

/// Ein geänderter Klon darf die Kernfelder des Originals nicht erben.
#[test]
fn changed_clone_rebuilds_kernel_arrays() {
    let p = problem(&soll()["cases"][0]["problem"]);
    let before = p.kernel_arrays().constants[core::C_SLOT_H];
    let mut q = p.clone();
    q.slot_duration_h = before * 2.0;
    assert_eq!(q.kernel_arrays().constants[core::C_SLOT_H], before * 2.0);
    assert_eq!(p.kernel_arrays().constants[core::C_SLOT_H], before);
}

/// Die eingebettete Tabelle hat die Form des Originals und fängt bei 0 an.
#[test]
fn load_table_has_expected_shape() {
    let (axis, levels, values) = load_table();
    assert_eq!((axis.len(), levels.len(), values.rows, values.cols), (70, 100, 70, 100));
    assert_eq!((axis[0], axis[69], levels[0], levels[99]), (0.0, 3450.0, 0.0, 4950.0));
}

/// Stelle 0,17 der Kurve, an der sich Mac (FMA, 0.8724) und Linux/aarch64 unterscheiden.
#[test]
fn dense_curve_matches_linux_aarch64() {
    let curve = [(0.05, 0.81), (0.3, 0.94), (1.0, 0.91)];
    assert_eq!(sto::dense_curve(&curve)[17], 0.8724000000000001);
}

/// Aufgabe mit zwei Akkus, zwei Wechselrichtern, E-Auto und Gerät, ohne Kurven; gilt als unterstützt.
fn supported() -> PlanningProblem {
    let battery = StorageParams { capacity_wh: 10000.0, ..Default::default() };
    let unit = |battery| InverterParams { max_power_w: 5000.0, battery_index: Some(battery), ..Default::default() };
    let series = vec![1.0; 2];
    PlanningProblem {
        slot_duration_h: 0.25,
        pv_wh: series.clone(),
        load_wh: series.clone(),
        import_price_per_wh: series.clone(),
        feed_in_tariff_per_wh: series.clone(),
        batteries: vec![battery.clone(), battery.clone()],
        vehicles: vec![StorageParams { is_vehicle: true, max_discharge_power_w: 0.0, ..battery }],
        inverters: vec![unit(0), unit(1)],
        appliances: vec![ApplianceParams { run_energy_wh: vec![1.0], pinned_load_wh: Some(vec![1.0]) }],
        tail_pv_wh: series.clone(),
        tail_load_wh: series.clone(),
        tail_import_price_per_wh: series.clone(),
        tail_feed_in_tariff_per_wh: series,
        ..Default::default()
    }
    .validated()
    .unwrap()
}

/// EOS #1761 (`problem.py` `__post_init__`): `load_margin_wh` ist leer oder so lang wie `pv_wh` und nie negativ; NaN und
/// Unendlich nimmt `validated` an (wie numpy), `check_supported` lehnt sie ab.
#[test]
fn load_margin_checked() {
    let mut p = supported();
    p.load_margin_wh = vec![0.0, 2.5];
    p.validated().unwrap().check_supported().unwrap();
    let mut p = supported();
    p.load_margin_wh = vec![1.0];
    assert_eq!(p.validated().unwrap_err(), "load_margin_wh must be empty or have 2 values like pv_wh.");
    let mut p = supported();
    p.load_margin_wh = vec![0.0, -1.0];
    assert_eq!(p.validated().unwrap_err(), "load_margin_wh must not be negative.");
    for bad in [f64::NAN, f64::INFINITY] {
        assert_rejected("load_margin_wh:", &|p| p.load_margin_wh = vec![0.0, bad]);
    }
}

/// Ändert die unterstützte Aufgabe; `validated` nimmt sie (wie Python) an, `check_supported` lehnt ab.
fn assert_rejected(field: &str, change: &dyn Fn(&mut PlanningProblem)) {
    let mut p = supported();
    change(&mut p);
    let p = p.validated().unwrap();
    let error = p.check_supported().expect_err(field);
    assert!(error.starts_with(field), "erwartet {field}, gemeldet: {error}");
}

const BAD: [f64; 4] = [0.0, -0.5, f64::NAN, f64::INFINITY];

#[test]
fn unsupported_constant_efficiencies() {
    supported().check_supported().unwrap();
    for bad in BAD {
        assert_rejected("batteries[1].charging_efficiency:", &|p| p.batteries[1].charging_efficiency = bad);
        assert_rejected("batteries[1].discharging_efficiency:", &|p| p.batteries[1].discharging_efficiency = bad);
        assert_rejected("vehicles[0].charging_efficiency:", &|p| p.vehicles[0].charging_efficiency = bad);
        assert_rejected("inverters[1].dc_to_ac_efficiency:", &|p| p.inverters[1].dc_to_ac_efficiency = bad);
    }
    // 0 und negativ schalten das Netzladen ab, nur nicht endliche Werte sind ein Fehler.
    for bad in [f64::NAN, f64::INFINITY] {
        assert_rejected("inverters[1].ac_to_dc_efficiency:", &|p| p.inverters[1].ac_to_dc_efficiency = bad);
    }
    // Den festen Entladewert braucht `discharge` auch mit Kurve.
    assert_rejected("batteries[0].discharging_efficiency:", &|p| {
        p.batteries[0].discharging_efficiency = 0.0;
        p.batteries[0].discharging_efficiency_curve = Some(vec![(0.0, 0.9), (1.0, 0.95)]);
    });
}

#[test]
fn unsupported_curve_efficiencies() {
    for bad in BAD {
        let curve = || Some(vec![(0.0, 0.9), (0.5, bad), (1.0, 0.9)]);
        assert_rejected("batteries[0].charging_efficiency_curve", &|p| p.batteries[0].charging_efficiency_curve = curve());
        assert_rejected("batteries[0].discharging_efficiency_curve", &|p| p.batteries[0].discharging_efficiency_curve = curve());
        assert_rejected("vehicles[0].charging_efficiency_curve", &|p| p.vehicles[0].charging_efficiency_curve = curve());
        assert_rejected("inverters[0].dc_to_ac_efficiency_curve", &|p| p.inverters[0].dc_to_ac_efficiency_curve = curve());
        assert_rejected("inverters[0].ac_to_dc_efficiency_curve", &|p| p.inverters[0].ac_to_dc_efficiency_curve = curve());
    }
}

/// Bei verschiedenen Kurven rechnet `combine_batteries` mit den festen Werten aller Geräte.
#[test]
fn unsupported_constants_behind_different_curves() {
    let curve = || Some(vec![(0.0, 0.9), (1.0, 0.95)]);
    assert_rejected("batteries[0].charging_efficiency:", &|p| {
        p.batteries[0].charging_efficiency = 0.0;
        p.batteries[0].charging_efficiency_curve = curve();
    });
    assert_rejected("inverters[0].dc_to_ac_efficiency:", &|p| {
        p.inverters[0].dc_to_ac_efficiency = 0.0;
        p.inverters[0].dc_to_ac_efficiency_curve = curve();
    });
    // Mit gleichen Kurven kommt der feste Wert in keinem Nenner vor.
    let mut p = supported();
    for battery in &mut p.batteries {
        battery.charging_efficiency = 0.0;
        battery.charging_efficiency_curve = curve();
    }
    for inverter in &mut p.inverters {
        inverter.dc_to_ac_efficiency = 0.0;
        inverter.dc_to_ac_efficiency_curve = curve();
    }
    p.validated().unwrap().check_supported().unwrap();
}

#[test]
fn unsupported_curve_positions() {
    for x in [0.5, 0.4] {
        let curve = || Some(vec![(0.0, 0.8), (0.5, 0.9), (x, 0.95), (1.0, 0.9)]);
        assert_rejected("inverters[0].dc_to_ac_efficiency_curve: x-Werte", &|p| p.inverters[0].dc_to_ac_efficiency_curve = curve());
        assert_rejected("inverters[0].ac_to_dc_efficiency_curve: x-Werte", &|p| p.inverters[0].ac_to_dc_efficiency_curve = curve());
    }
    let falling = || Some(vec![(0.0, 0.8), (0.5, 0.9), (0.4, 0.95)]);
    assert_rejected("batteries[0].charging_efficiency_curve: x-Wert", &|p| p.batteries[0].charging_efficiency_curve = falling());
    assert_rejected("vehicles[0].discharging_efficiency_curve: x-Wert", &|p| p.vehicles[0].discharging_efficiency_curve = falling());
    assert_rejected("batteries[0].charging_efficiency_curve: Punkt", &|p| {
        p.batteries[0].charging_efficiency_curve = Some(vec![(f64::NAN, 0.9)]);
    });
}

/// Solche Kurven und Tabellen kann schon das Packen nicht verarbeiten (Panic).
#[test]
fn unsupported_curve_and_table_lengths() {
    assert_rejected("batteries[0].charging_efficiency_curve: Die Kurve hat keine", &|p| {
        p.batteries[0].charging_efficiency_curve = Some(Vec::new());
    });
    assert_rejected("batteries[0].charge_power_limit_w_by_soc: 3", &|p| {
        p.batteries[0].charge_power_limit_w_by_soc = Some(vec![1.0; 3]);
    });
    assert_rejected("vehicles[0].discharge_power_limit_w_by_soc: Wert", &|p| {
        p.vehicles[0].discharge_power_limit_w_by_soc = Some(vec![f64::NAN; 101]);
    });
}

#[test]
fn inverters_derated_to_zero_give_finite_results() {
    let mut p = supported();
    assert!(p.inverters.len() > 1);
    p.inverters.iter_mut().for_each(|inverter| inverter.max_power_w = 0.0);
    p.check_supported().unwrap();
    let result = simulate(&p, &Plan::idle(&p), 0, None, None).unwrap();
    assert!(result.total_balance_eur.is_finite());
    assert!(result.grid_import_wh.iter().chain(&result.energy_balance_residual_wh).all(|value| value.is_finite()));
}

/// Bis 097d796a abgelehnt (Python überschritt die Bezugsgrenze); seit dem Fix e6e56592 rechnet die Kappung
/// mit dem letzten Kurvenpunkt wie das Laden, und der Port lässt den Fall zu. Die Grenze hält.
#[test]
fn zero_rated_inverter_that_shaves_peaks_with_a_charge_curve_keeps_the_limit() {
    for total in [false, true] {
        zero_rated_case(total);
    }
}

fn zero_rated_case(total: bool) {
    let mut p = supported();
    p.grid.import_limit_w = Some(2000.0);
    p.batteries[0].peak_shaving = true;
    let at = p.inverters.iter().rposition(|unit| unit.battery_index == Some(0)).unwrap();
    let unit = &mut p.inverters[at];
    unit.max_power_w = 0.0;
    unit.ac_to_dc_efficiency = 1.0;
    unit.max_ac_charge_power_w = None;
    unit.ac_to_dc_efficiency_curve = Some(vec![(0.1, 0.8), (1.0, 0.8)]);
    unit.ac_charge_limits_total_charge = total;
    let p = p.validated().unwrap();
    p.check_supported().unwrap();
    let mut plan = Plan::idle(&p);
    plan.battery_grid_charge.row_mut(0).fill(1.0);
    plan.battery_discharge_limit.row_mut(0).fill(0.0);
    let result = simulate(&p, &plan, 0, None, None).unwrap();
    let limit_wh = 2000.0 * p.slot_duration_h;
    assert!(result.grid_import_wh.iter().all(|&wh| wh <= limit_wh * (1.0 + 1e-12)), "{:?}", result.grid_import_wh);
    assert!(result.battery_grid_charge_ac_wh.row(0).iter().any(|&wh| wh > 0.0));
}

#[test]
fn unsupported_charge_power_steps() {
    for step_w in [0.0, -100.0, f64::NAN, f64::INFINITY, 1e-9] {
        assert_rejected("batteries[0].charge_power_step_w", &|p| p.batteries[0].charge_power_step_w = Some(step_w));
        assert_rejected("vehicles[0].charge_power_step_w", &|p| p.vehicles[0].charge_power_step_w = Some(step_w));
    }
}

#[test]
fn thermal_devices_pass_check_supported() {
    let mut p = supported();
    p.thermal = vec![crate::devices::thermal::ThermalParams::sample(p.slots())];
    assert!(p.check_supported().is_ok());
}

#[test]
fn unsupported_values_that_are_not_finite() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_rejected("pv_wh:", &|p| p.pv_wh[1] = bad);
        assert_rejected("load_wh:", &|p| p.load_wh[1] = bad);
        assert_rejected("import_price_per_wh:", &|p| p.import_price_per_wh[1] = bad);
        assert_rejected("feed_in_tariff_per_wh:", &|p| p.feed_in_tariff_per_wh[1] = bad);
        assert_rejected("tail_pv_wh:", &|p| p.tail_pv_wh[1] = bad);
        assert_rejected("tail_load_wh:", &|p| p.tail_load_wh[1] = bad);
        assert_rejected("tail_import_price_per_wh:", &|p| p.tail_import_price_per_wh[1] = bad);
        assert_rejected("tail_feed_in_tariff_per_wh:", &|p| p.tail_feed_in_tariff_per_wh[1] = bad);
        assert_rejected("appliances[0].run_energy_wh:", &|p| p.appliances[0].run_energy_wh[0] = bad);
        assert_rejected("appliances[0].pinned_load_wh:", &|p| p.appliances[0].pinned_load_wh = Some(vec![bad]));
        assert_rejected("batteries[1].capacity_wh:", &|p| p.batteries[1].capacity_wh = bad);
        assert_rejected("batteries[1].initial_soc_pct:", &|p| p.batteries[1].initial_soc_pct = bad);
        assert_rejected("batteries[1].min_soc_pct:", &|p| p.batteries[1].min_soc_pct = bad);
        assert_rejected("batteries[1].max_soc_pct:", &|p| p.batteries[1].max_soc_pct = bad);
        assert_rejected("batteries[1].max_charge_power_w:", &|p| p.batteries[1].max_charge_power_w = bad);
        assert_rejected("batteries[1].max_discharge_power_w:", &|p| p.batteries[1].max_discharge_power_w = bad);
        assert_rejected("vehicles[0].lcos_per_kwh:", &|p| p.vehicles[0].lcos_per_kwh = bad);
        assert_rejected("vehicles[0].charge_rates:", &|p| p.vehicles[0].charge_rates[0] = bad);
        assert_rejected("inverters[1].max_power_w:", &|p| p.inverters[1].max_power_w = bad);
    }
    assert_rejected("slot_duration_h:", &|p| p.slot_duration_h = f64::INFINITY);
}

/// Erlaubte Grenzfälle, die keine Teilung durch null auslösen.
#[test]
fn supported_edge_cases() {
    let accepted: [&dyn Fn(&mut PlanningProblem); 10] = [
        &|p| p.batteries[0].max_charge_power_w = 0.0,
        &|p| p.batteries[0].max_discharge_power_w = 0.0,
        &|p| p.batteries[0].capacity_wh = 0.0,
        &|p| p.vehicles[0].discharging_efficiency = 0.0,
        &|p| p.inverters[0].max_power_w = 0.0,
        &|p| p.inverters[0].max_ac_charge_power_w = Some(0.0),
        // Netzladen abgeschaltet: Die AC→DC-Kurve wird nicht benutzt.
        &|p| {
            p.inverters[0].ac_to_dc_efficiency = 0.0;
            p.inverters[0].ac_to_dc_efficiency_curve = Some(vec![(0.0, 0.0), (1.0, 0.9)]);
        },
        // Ohne Akku wandelt der Wechselrichter nichts über seinen Wirkungsgrad um.
        &|p| p.inverters.push(InverterParams { battery_index: None, dc_to_ac_efficiency: 0.0, ..Default::default() }),
        &|p| p.batteries[0].charging_efficiency_curve = Some(vec![(0.0, 0.8), (0.5, 0.9), (0.5, 0.95), (1.0, 0.9)]),
        &|p| p.grid = GridConnection { import_limit_w: Some(f64::INFINITY), export_limit_w: Some(0.0) },
    ];
    for (index, change) in accepted.into_iter().enumerate() {
        let mut p = supported();
        change(&mut p);
        let p = p.validated().unwrap();
        p.check_supported().unwrap_or_else(|error| panic!("Grenzfall {index}: {error}"));
        let result = simulate(&p, &Plan::idle(&p), 0, None, None).unwrap();
        assert!(result.total_balance_eur.is_finite(), "Grenzfall {index}");
    }
    // Ein einzelner Wechselrichter darf 0 W haben (keine Aufteilung).
    let mut p = supported();
    p.batteries.truncate(1);
    p.inverters.truncate(1);
    p.inverters[0].max_power_w = 0.0;
    p.validated().unwrap().check_supported().unwrap();
}

/// Zählt die Aufgaben und nennt jede abgelehnte mit Grund.
fn check_all_supported(root: &Value, title: &str) {
    let cases = root["cases"].as_array().unwrap();
    let mut rejected = Vec::new();
    for case in cases.iter().chain([&root["batch"]]) {
        if let Err(error) = problem(&case["problem"]).check_supported() {
            rejected.push(format!("{}: {error}", case["name"]));
        }
    }
    println!("{title}: {} Aufgaben, {} abgelehnt", cases.len() + 1, rejected.len());
    assert!(rejected.is_empty(), "{rejected:#?}");
}

#[test]
fn parity_problems_are_supported() {
    check_all_supported(&soll(), "Unterstützt");
}

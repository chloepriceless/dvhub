//! Stufenweiser Vergleich des Ports mit einer Python-Aufnahme (genutzt von `ohmrakel-bench` und `tests/parity.rs`).
//!
//! Verglichen wird bitweise (NaN gleich NaN, `-0.0` ungleich `0.0`). Was der Port noch nicht kann, steht als
//! „nicht geprüft“ im Ergebnis und zählt nie als bestanden.
use std::fmt;

use super::{Counts, Fixture, ObjectiveBuilt, Packed, Res, Run, Stage, TableSum};
use crate::arr::{Arr2, Arr3};
use crate::kernel::problem::Plan;
use crate::kernel::simulate::{SimulationResult, simulate, simulate_from};
use crate::objective::{Objective, ObjectiveBreakdown};
use crate::search::actions::{ActionTable, battery_actions, drop_cut_charge, normalize_discharge, release_reserve, vehicle_actions};
use crate::search::checks::{check_plan, repair_plan};
use crate::search::moves::MoveContext;
use crate::search::search::DeviceSearch;
use crate::search::warmstart::{empty_plan, secure_full_charge, shift_plan, vehicle_rule_plan};

/// Kennzeichen in Fehlertexten von Teilen, die es noch nicht gibt.
pub const NOT_PORTED: &str = "noch nicht portiert";

/// Die größte Abweichung eines Feldes.
#[derive(Clone, Debug)]
pub struct Diff {
    pub field: String,
    pub index: String,
    pub python: String,
    pub rust: String,
    /// Betrag der größten Abweichung; unendlich bei Form-, Text- oder NaN-Unterschieden.
    pub size: f64,
    /// Zahl der abweichenden Werte im Feld.
    pub count: usize,
    /// Erste Stelle mit einer Abweichung.
    pub first: String,
}

/// Sammelt Vergleiche.
#[derive(Clone, Debug, Default)]
pub struct Compare {
    pub values: usize,
    pub diffs: Vec<Diff>,
}

impl Compare {
    fn other(&mut self, field: &str, python: String, rust: String) {
        self.values += 1;
        if python != rust {
            self.diffs.push(Diff {
                field: field.to_string(),
                index: "-".to_string(),
                python,
                rust,
                size: f64::INFINITY,
                count: 1,
                first: "-".to_string(),
            });
        }
    }

    fn debug<T: fmt::Debug + PartialEq + ?Sized>(&mut self, field: &str, python: &T, rust: &T) {
        self.values += 1;
        if python != rust {
            self.other(field, format!("{python:?}"), format!("{rust:?}"));
        }
    }

    fn data(&mut self, field: &str, python: &[f64], rust: &[f64], place: impl Fn(usize) -> String) {
        if python.len() != rust.len() {
            self.other(field, format!("{} Werte", python.len()), format!("{} Werte", rust.len()));
            return;
        }
        self.values += python.len();
        let mut worst: Option<Diff> = None;
        for (i, (&p, &r)) in python.iter().zip(rust).enumerate() {
            if p.to_bits() == r.to_bits() || (p.is_nan() && r.is_nan()) {
                continue;
            }
            let gap = (p - r).abs();
            let size = if gap.is_nan() { f64::INFINITY } else { gap };
            match &mut worst {
                None => {
                    worst = Some(Diff {
                        field: field.to_string(),
                        index: place(i),
                        python: format!("{p:?}"),
                        rust: format!("{r:?}"),
                        size,
                        count: 1,
                        first: place(i),
                    });
                }
                Some(diff) => {
                    diff.count += 1;
                    if size > diff.size {
                        diff.index = place(i);
                        diff.python = format!("{p:?}");
                        diff.rust = format!("{r:?}");
                        diff.size = size;
                    }
                }
            }
        }
        self.diffs.extend(worst);
    }

    pub fn one(&mut self, field: &str, python: f64, rust: f64) {
        self.data(field, &[python], &[rust], |_| "-".to_string());
    }

    pub fn row(&mut self, field: &str, python: &[f64], rust: &[f64]) {
        self.data(field, python, rust, |i| format!("{i}"));
    }

    pub fn arr2(&mut self, field: &str, python: &Arr2<f64>, rust: &Arr2<f64>) {
        if (python.rows, python.cols) != (rust.rows, rust.cols) {
            let shape = |a: &Arr2<f64>| format!("Form ({}, {})", a.rows, a.cols);
            self.other(field, shape(python), shape(rust));
            return;
        }
        let cols = python.cols.max(1);
        self.data(field, &python.data, &rust.data, |i| format!("[{}, {}]", i / cols, i % cols));
    }

    pub fn arr3(&mut self, field: &str, python: &Arr3<f64>, rust: &Arr3<f64>) {
        if python.dims != rust.dims {
            self.other(field, format!("Form {:?}", python.dims), format!("Form {:?}", rust.dims));
            return;
        }
        let [_, b, c] = python.dims.map(|n| n.max(1));
        self.data(field, &python.data, &rust.data, |i| format!("[{}, {}, {}]", i / (b * c), i / c % b, i % c));
    }

    /// Alle Planfelder; die leere Wärmetabelle zählt nur mit ihrer Wertezahl (Form `(0, 0)` oder `(0, Slots)`).
    pub fn plan(&mut self, field: &str, python: &Plan, rust: &Plan) {
        let name = |part: &str| format!("{field}.{part}");
        self.arr2(&name("battery_grid_charge"), &python.battery_grid_charge, &rust.battery_grid_charge);
        self.arr2(&name("battery_discharge_limit"), &python.battery_discharge_limit, &rust.battery_discharge_limit);
        self.arr2(&name("battery_pv_charge"), &python.battery_pv_charge, &rust.battery_pv_charge);
        self.arr2(&name("battery_export"), &python.battery_export, &rust.battery_export);
        self.arr2(&name("vehicle_charge"), &python.vehicle_charge, &rust.vehicle_charge);
        self.debug(&name("appliance_starts"), &python.appliance_starts, &rust.appliance_starts);
        self.row(&name("thermal_heat_w"), &python.thermal_heat_w.data, &rust.thermal_heat_w.data);
    }

    pub fn plan_option(&mut self, field: &str, python: &Option<Plan>, rust: &Option<Plan>) {
        match (python, rust) {
            (Some(p), Some(r)) => self.plan(field, p, r),
            (p, r) => self.debug(field, &p.is_some(), &r.is_some()),
        }
    }

    pub fn objective(&mut self, field: &str, python: &ObjectiveBreakdown, rust: &ObjectiveBreakdown) {
        macro_rules! parts { ($($part:ident),* $(,)?) => {
            $(self.one(&format!("{field}.{}", stringify!($part)), python.$part, rust.$part);)*
        } }
        parts!(
            balance_eur,
            terminal_value_eur,
            reserve_penalty_eur,
            vehicle_target_penalty_eur,
            full_charge_penalty_eur,
            ac_break_even_penalty_eur,
            import_limit_penalty_eur,
            total_eur,
            comfort_penalty_eur,
            protection_penalty_eur,
            heat_terminal_eur,
            vehicle_value_eur,
        );
    }

    pub fn simulation(&mut self, field: &str, python: &SimulationResult, rust: &SimulationResult) {
        self.debug(&format!("{field}.start_slot"), &python.start_slot, &rust.start_slot);
        macro_rules! parts { ($call:ident: $($part:ident),* $(,)?) => {
            $(self.$call(&format!("{field}.{}", stringify!($part)), &python.$part, &rust.$part);)*
        } }
        parts!(row: load_wh, grid_import_wh, grid_export_wh, cost_eur, revenue_eur, losses_wh, appliance_wh,
            import_price_per_wh, feed_in_tariff_per_wh, import_excess_wh, export_curtailed_wh,
            energy_balance_residual_wh, vehicle_loss_wh, final_soc_wh);
        parts!(arr2: soc_pct, vehicle_soc_pct, soc_wh, battery_power_w, battery_discharge_ac_wh,
            battery_pv_charge_wh, battery_grid_charge_ac_wh, vehicle_power_w, charge_raw_wh, charge_stored_wh,
            discharge_raw_wh, discharge_dc_wh);
        for (name, p, r) in [
            ("total_cost_eur", python.total_cost_eur, rust.total_cost_eur),
            ("total_revenue_eur", python.total_revenue_eur, rust.total_revenue_eur),
            ("total_balance_eur", python.total_balance_eur, rust.total_balance_eur),
            ("total_losses_wh", python.total_losses_wh, rust.total_losses_wh),
            ("total_import_excess_wh", python.total_import_excess_wh, rust.total_import_excess_wh),
            ("total_export_curtailed_wh", python.total_export_curtailed_wh, rust.total_export_curtailed_wh),
        ] {
            self.one(&format!("{field}.{name}"), p, r);
        }
        match (&python.thermal, &rust.thermal) {
            (None, None) => {}
            (Some(p), Some(r)) => {
                let name = |part: &str| format!("{field}.thermal.{part}");
                self.debug(&name("start_slot"), &p.start_slot, &r.start_slot);
                if p.temperature_c.len() != r.temperature_c.len() {
                    self.other(
                        &name("temperature_c"),
                        format!("{} Geräte", p.temperature_c.len()),
                        format!("{} Geräte", r.temperature_c.len()),
                    );
                } else {
                    for (device, (a, b)) in p.temperature_c.iter().zip(&r.temperature_c).enumerate() {
                        self.arr2(&format!("{}[{device}]", name("temperature_c")), a, b);
                    }
                }
                self.arr2(&name("heat_w"), &p.heat_w, &r.heat_w);
                self.arr2(&name("electric_wh"), &p.electric_wh, &r.electric_wh);
                self.arr2(&name("share"), &p.share, &r.share);
                self.row(&name("under_kh"), &p.under_kh, &r.under_kh);
                self.row(&name("over_kh"), &p.over_kh, &r.over_kh);
                self.row(&name("protection_kh"), &p.protection_kh, &r.protection_kh);
                self.row(&name("initial_share"), &p.initial_share, &r.initial_share);
            }
            (p, r) => self.other(&format!("{field}.thermal"), format!("{}", p.is_some()), format!("{}", r.is_some())),
        }
    }

    pub fn table(&mut self, field: &str, python: &ActionTable, rust: &ActionTable) {
        self.arr3(&format!("{field}.values"), &python.values, &rust.values);
        let valid =
            |t: &ActionTable| Arr2 { rows: t.valid.rows, cols: t.valid.cols, data: t.valid.data.iter().map(|&v| f64::from(v)).collect() };
        self.arr2(&format!("{field}.valid"), &valid(python), &valid(rust));
        self.arr2(&format!("{field}.extra"), &python.extra, &rust.extra);
    }
}

/// Stufe eines Vergleichs, in der Reihenfolge der Fehlersuche.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Simulation,
    Objective,
    Actions,
    Moves,
    Starts,
    Search,
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Level::Simulation => "Simulation",
            Level::Objective => "Zielfunktion",
            Level::Actions => "Aktionslisten",
            Level::Moves => "Einzel- und Paarzüge",
            Level::Starts => "Startpläne und Reparatur",
            Level::Search => "ganze Suche",
        })
    }
}

#[derive(Clone, Debug)]
pub enum Status {
    /// Alle Werte bitgleich.
    Same,
    /// Mindestens ein Wert weicht ab.
    Different,
    /// Fehler oder Rückgabe ohne Ergebnis.
    Failed(String),
    /// Teil fehlt noch im Port.
    NotChecked(String),
}

#[derive(Clone, Debug)]
pub struct Check {
    pub level: Level,
    pub name: String,
    pub status: Status,
    pub values: usize,
    pub diffs: Vec<Diff>,
}

/// Urteil zu den ganzen Suchen eines Falls.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    BitIdentical,
    /// Gleiche Pläne; größter Unterschied im Zielwert [EUR] (0, wenn nur andere Ergebnisfelder abweichen).
    SamePlan(f64),
    OtherPlan,
    /// Mindestens eine Suche lief nicht oder brach ab.
    NotChecked,
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Verdict::BitIdentical => f.write_str("bitgleich"),
            Verdict::SamePlan(size) => write!(f, "gleicher Plan, Zielwert-Abweichung {size:e} EUR"),
            Verdict::OtherPlan => f.write_str("ANDERER PLAN"),
            Verdict::NotChecked => f.write_str("nicht geprüft"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Report {
    pub case: String,
    pub checks: Vec<Check>,
    pub verdict: Verdict,
}

impl Report {
    fn add(&mut self, level: Level, name: impl Into<String>, result: Res<Compare>) {
        let (status, values, diffs) = match result {
            Ok(c) if c.values == 0 => (Status::Failed("kein Wert verglichen".to_string()), 0, c.diffs),
            Ok(c) if c.diffs.is_empty() => (Status::Same, c.values, c.diffs),
            Ok(c) => (Status::Different, c.values, c.diffs),
            Err(e) if e.contains(NOT_PORTED) => (Status::NotChecked(e), 0, Vec::new()),
            Err(e) => (Status::Failed(e), 0, Vec::new()),
        };
        self.checks.push(Check { level, name: name.into(), status, values, diffs });
    }

    /// Alles geprüft und bitgleich, auch jede Zwischenstufe.
    pub fn all_same(&self) -> bool {
        self.verdict == Verdict::BitIdentical && self.checks.iter().all(|c| matches!(c.status, Status::Same))
    }

    /// Größte endliche Abweichung über alle Stufen.
    pub fn largest(&self) -> Option<(&Check, &Diff)> {
        let all = self.checks.iter().flat_map(|c| c.diffs.iter().map(move |d| (c, d)));
        all.max_by(|a, b| a.1.size.total_cmp(&b.1.size))
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "== {}", self.case)?;
        let mut levels: Vec<Level> = self.checks.iter().map(|c| c.level).collect();
        levels.sort_unstable();
        levels.dedup();
        for level in levels {
            let of: Vec<&Check> = self.checks.iter().filter(|c| c.level == level).collect();
            let count = |test: fn(&Status) -> bool| of.iter().filter(|c| test(&c.status)).count();
            writeln!(
                f,
                "  {level}: {} bitgleich, {} abweichend, {} Fehler, {} nicht geprüft ({} Werte)",
                count(|s| matches!(s, Status::Same)),
                count(|s| matches!(s, Status::Different)),
                count(|s| matches!(s, Status::Failed(_))),
                count(|s| matches!(s, Status::NotChecked(_))),
                of.iter().map(|c| c.values).sum::<usize>(),
            )?;
            for check in of {
                match &check.status {
                    Status::Same => {}
                    Status::Failed(e) => writeln!(f, "    FEHLER {}: {e}", check.name)?,
                    Status::NotChecked(e) => writeln!(f, "    nicht geprüft {}: {e}", check.name)?,
                    Status::Different => {
                        for d in &check.diffs {
                            writeln!(
                                f,
                                "    ABWEICHUNG {}: {} bei {}: Python {} Rust {} (Betrag {:e}, {} Werte, erste Stelle {})",
                                check.name, d.field, d.index, d.python, d.rust, d.size, d.count, d.first
                            )?;
                        }
                    }
                }
            }
        }
        writeln!(f, "  ERGEBNIS {}: {}", self.case, self.verdict)?;
        if self.verdict == Verdict::BitIdentical && !self.all_same() {
            writeln!(f, "  ACHTUNG {}: Suche bitgleich, aber nicht alle Zwischenstufen", self.case)?;
        }
        Ok(())
    }
}

fn packed(expected: &Packed, fixture: &Fixture) -> Compare {
    let mut c = Compare::default();
    let k = fixture.problem.kernel_arrays();
    c.row("constants", &expected.constants, &k.constants);
    c.arr2("storage_fields", &expected.storage_fields, &k.storage_fields);
    c.arr3("storage_tables", &expected.storage_tables, &k.storage_tables);
    c.arr2("storage_rates", &expected.storage_rates, &k.storage_rates);
    c.arr2("storage_available", &expected.storage_available, &k.storage_available);
    c.arr2("storage_floor", &expected.storage_floor, &k.storage_floor);
    c.arr2("inverter_fields", &expected.inverter_fields, &k.inverter_fields);
    c.arr3("curve_x", &expected.curve_x, &k.curve_x);
    c.arr3("curve_y", &expected.curve_y, &k.curve_y);
    c.arr2("run_energy", &expected.run_energy, &k.run_energy);
    c.debug("run_slots", &expected.run_slots, &k.run_slots);
    c.arr2("pinned", &expected.pinned, &k.pinned);
    c.row("initial_soc_wh", &expected.initial_soc_wh, &k.initial_soc_wh);
    let mut sum = |name: &str, want: &TableSum, shape: Vec<usize>, data: &[f64]| {
        c.debug(&format!("{name}.shape"), &want.shape, &shape);
        c.one(&format!("{name}.sum"), want.sum, data.iter().fold(0.0, |total, v| total + v));
    };
    let table = &fixture.load_table;
    sum("load_axis", &table.load_axis, vec![k.load_axis.len()], k.load_axis);
    sum("load_levels", &table.load_levels, vec![k.load_levels.len()], k.load_levels);
    sum("load_values", &table.load_values, vec![k.load_values.rows, k.load_values.cols], &k.load_values.data);
    c
}

fn built(expected: &ObjectiveBuilt, objective: &Objective) -> Compare {
    let mut c = Compare::default();
    c.arr2("battery_columns", &expected.battery_columns, &objective.battery_columns);
    c.arr2("vehicle_columns", &expected.vehicle_columns, &objective.vehicle_columns);
    c.arr3("vehicle_values", &expected.vehicle_values, &objective.vehicle_values);
    c.row("break_even_best", &expected.break_even_best, &objective.break_even_best);
    let (p, r) = (&expected.curve, &objective.curve);
    c.row("curve.energy_wh", &p.energy_wh, &r.energy_wh);
    c.row("curve.value_eur", &p.value_eur, &r.value_eur);
    c.row("curve.operating_eur", &p.operating_eur, &r.operating_eur);
    c.row("curve.continuation_eur", &p.continuation_eur, &r.continuation_eur);
    c.debug("curve.clamp_at_zero", &p.clamp_at_zero, &r.clamp_at_zero);
    c.one("curve.residual_energy_wh", p.residual_energy_wh, r.residual_energy_wh);
    c
}

/// Die Simulation eines festen Plans; sie braucht keine Zielfunktion.
fn check_simulation(report: &mut Report, problem: &crate::kernel::problem::PlanningProblem, stage: &Stage) {
    let name = &stage.name;
    report.add(Level::Simulation, format!("{name}: ganzer Plan"), {
        simulate(problem, &stage.plan, 0, None, None).map(|sim| {
            let mut c = Compare::default();
            c.simulation("sim", &stage.sim, &sim);
            c
        })
    });
    for part in &stage.partial {
        let label = format!("{name}: ab Slot {}", part.start_slot);
        report.add(Level::Simulation, label, {
            // Mit Wärmegeräten braucht eine Teilsimulation deren Zustand zu Beginn des Slots (aus der ganzen Simulation).
            let thermal = match (&stage.sim.thermal, part.start_slot) {
                (Some(result), slot) if slot > 0 => result.state_at(slot).map(Some),
                _ => Ok(None),
            };
            thermal
                .and_then(|thermal| {
                    simulate_from(problem, &stage.plan, part.start_slot, Some(&part.initial_soc_wh), thermal.as_ref(), None)
                })
                .map(|sim| {
                    let mut c = Compare::default();
                    c.simulation("sim", &part.sim, &sim);
                    c
                })
        });
    }
}

/// Alle weiteren Stufen eines festen Plans bis einschließlich `last`, stets mit der Simulation aus
/// Python, damit jede Stufe für sich geprüft ist.
fn check_stage(report: &mut Report, fixture: &Fixture, objective: &Objective, stage: &Stage, last: Level) {
    let (problem, space, settings) = (&fixture.problem, Some(&fixture.search_space), Some(&fixture.search_settings));
    let name = &stage.name;
    report.add(Level::Objective, format!("{name}: ganzer Plan"), {
        let mut c = Compare::default();
        c.objective("objective", &stage.objective, &objective.evaluate(&stage.plan, &stage.sim, None));
        Ok(c)
    });
    for part in &stage.partial {
        report.add(Level::Objective, format!("{name}: ab Slot {}", part.start_slot), {
            let got = objective.evaluate(&stage.plan, &part.sim, Some(&part.earlier_soc_pct));
            let mut c = Compare::default();
            c.objective("objective", &part.objective, &got);
            Ok(c)
        });
    }
    if last < Level::Actions {
        return;
    }
    for want in &stage.actions {
        let label = format!("{name}: {} {} (Stufen {:?})", want.kind, want.index, want.levels_count);
        let got = match want.kind.as_str() {
            "battery" => battery_actions(problem, objective, &fixture.search_settings, &stage.plan, want.index, want.levels_count),
            "vehicle" => vehicle_actions(problem, &stage.plan, want.index, want.levels_count),
            other => Err(format!("unbekannte Geräteart {other}")),
        };
        report.add(
            Level::Actions,
            label,
            got.map(|table| {
                let mut c = Compare::default();
                c.table("table", &want.table, &table);
                c
            }),
        );
    }
    let normalized = normalize_discharge(problem, &stage.plan, &fixture.search_settings, Some(&stage.sim));
    report.add(
        Level::Actions,
        format!("{name}: normalize_discharge"),
        normalized.map(|plan| {
            let mut c = Compare::default();
            c.plan("plan", &stage.normalized, &plan);
            c
        }),
    );
    let dropped = drop_cut_charge(problem, &stage.plan);
    report.add(
        Level::Actions,
        format!("{name}: drop_cut_charge"),
        dropped.map(|plan| {
            let mut c = Compare::default();
            c.plan("plan", &stage.dropped, &plan);
            c
        }),
    );
    let released = release_reserve(problem, &stage.plan, &fixture.search_settings, None);
    report.add(
        Level::Actions,
        format!("{name}: release_reserve"),
        released.map(|plan| {
            let mut c = Compare::default();
            c.plan("plan", &stage.released, &plan);
            c
        }),
    );
    if last < Level::Moves {
        return;
    }
    if let Some(moves) = &stage.moves {
        let context = MoveContext::new(problem, objective, fixture.search_settings.clone());
        for want in &moves.single {
            let got = context.plan_single(&stage.plan, &stage.sim, want.storage);
            report.add(
                Level::Moves,
                format!("{name}: plan_single({})", want.storage),
                got.map(|plan| {
                    let mut c = Compare::default();
                    c.plan_option("plan", &want.plan, &plan);
                    c
                }),
            );
        }
        for want in &moves.pair {
            let got = context.plan_pair(&stage.plan, &stage.sim, want.first, want.second);
            let label = format!("{name}: plan_pair({}, {})", want.first, want.second);
            report.add(
                Level::Moves,
                label,
                got.map(|plan| {
                    let mut c = Compare::default();
                    c.plan_option("plan", &want.plan, &plan);
                    c
                }),
            );
        }
    }
    if last < Level::Starts {
        return;
    }
    report.add(Level::Starts, format!("{name}: check_plan"), {
        check_plan(problem, &stage.plan, space, settings).map(|found| {
            let got: Vec<_> = found.into_iter().map(|v| (v.device, v.index, v.slot, v.reason)).collect();
            let mut c = Compare::default();
            c.debug("violations", &stage.violations, &got);
            c
        })
    });
    report.add(Level::Starts, format!("{name}: repair_plan"), {
        repair_plan(problem, &stage.plan, space, settings).map(|plan| {
            let mut c = Compare::default();
            c.plan("plan", &stage.repaired, &plan);
            c
        })
    });
}

fn check_starts(report: &mut Report, fixture: &Fixture, objective: &Objective) {
    let (problem, space, settings) = (&fixture.problem, Some(&fixture.search_space), Some(&fixture.search_settings));
    for want in &fixture.rule_plans {
        let got = vehicle_rule_plan(problem, objective, space, settings, want.noise, want.seed);
        let label = format!("vehicle_rule_plan(noise {}, seed {})", want.noise, want.seed);
        report.add(
            Level::Starts,
            label,
            got.map(|plan| {
                let mut c = Compare::default();
                c.plan_option("plan", &want.plan, &plan);
                c
            }),
        );
    }
    let secured = empty_plan(problem, space, settings).and_then(|plan| secure_full_charge(problem, objective, &plan, space, settings));
    report.add(
        Level::Starts,
        "secure_full_charge(empty_plan)",
        secured.map(|plan| {
            let mut c = Compare::default();
            c.plan("plan", &fixture.secured_empty, &plan);
            c
        }),
    );
    for run in &fixture.runs {
        if let (Some(previous), Some(start)) = (&run.previous, &run.start) {
            let got =
                i64::try_from(run.shift).map_err(|e| e.to_string()).and_then(|shift| shift_plan(problem, previous, shift, space, settings));
            report.add(
                Level::Starts,
                format!("{}: shift_plan({})", run.name, run.shift),
                got.map(|plan| {
                    let mut c = Compare::default();
                    c.plan("plan", start, &plan);
                    c
                }),
            );
        }
    }
}

/// Baut die Zielfunktion. `check_supported` muss davor stehen: `Objective::new` rechnet schon mit den Werten.
fn build_objective(fixture: &Fixture) -> Res<Objective> {
    fixture.problem.check_supported()?;
    Objective::new(&fixture.problem, Some(fixture.objective_settings.clone()))
}

/// Eine ganze Suche samt Aufbau der Zielfunktion, mit dem Startplan aus der Aufnahme.
/// `threads`: Höchstzahl der Such-Threads, `None` für einen je Startplan.
pub fn solve(fixture: &Fixture, run: &Run, threads: Option<usize>) -> Res<crate::search::search::SearchResult> {
    let objective = build_objective(fixture)?;
    let (space, settings) = (Some(fixture.search_space.clone()), Some(fixture.search_settings.clone()));
    let mut search = DeviceSearch::new(&fixture.problem, &objective, space, settings)?;
    search.threads = threads;
    search.solve(run.start.as_ref(), &run.affected)
}

/// Vergleicht eine ganze Suche; das Urteil hängt nur an Plan, Zielwert und allen Ergebnisfeldern.
fn check_run(report: &mut Report, fixture: &Fixture, run: &Run, threads: Option<usize>) -> Verdict {
    let label = format!("Lauf {}", run.name);
    let found = match solve(fixture, run, threads) {
        Ok(found) => found,
        Err(e) => {
            report.add(Level::Search, label, Err(e));
            return Verdict::NotChecked;
        }
    };
    let mut plan = Compare::default();
    plan.plan("plan", &run.plan, &found.plan);
    let mut c = Compare::default();
    c.objective("objective", &run.objective, &found.objective);
    c.objective("start_objective", &run.start_objective, &found.start_objective);
    c.row("trace", &run.trace, &found.trace);
    let s = &found.stats;
    c.debug("violations", &0, &found.violations.len());
    c.debug("winner", &run.winner, &s.winner);
    c.debug("stop", &run.stop, &s.stop);
    let numbers: [(&str, usize, usize); 4] = [
        ("passes", run.passes, s.passes),
        ("starts", run.starts, s.starts),
        ("full_simulations", run.full_simulations, s.full_simulations),
        ("partial_simulations", run.partial_simulations, s.partial_simulations),
    ];
    for (name, python, rust) in numbers {
        c.debug(name, &python, &rust);
    }
    let tables: [(&str, &Counts, &Counts); 4] = [
        ("accepted", &run.accepted, &s.accepted),
        ("rejected", &run.rejected, &s.rejected),
        ("unchanged", &run.unchanged, &s.unchanged),
        ("pruned", &run.pruned, &s.pruned),
    ];
    for (name, python, rust) in tables {
        c.debug(name, python, rust);
    }
    match simulate(&fixture.problem, &found.plan, 0, None, None) {
        Ok(sim) => c.simulation("sim", &run.sim, &sim),
        Err(e) => c.other("sim", "Ergebnis".to_string(), e),
    }
    let verdict = if !plan.diffs.is_empty() {
        Verdict::OtherPlan
    } else if c.diffs.is_empty() {
        Verdict::BitIdentical
    } else {
        Verdict::SamePlan((run.objective.total_eur - found.objective.total_eur).abs())
    };
    plan.values += c.values;
    plan.diffs.append(&mut c.diffs);
    report.add(Level::Search, label, Ok(plan));
    verdict
}

/// Das schlechteste Urteil zählt; bei gleichem Plan die größte Abweichung.
fn worse(a: Verdict, b: Verdict) -> Verdict {
    use Verdict::{BitIdentical, NotChecked, OtherPlan, SamePlan};
    match (a, b) {
        (OtherPlan, _) | (_, OtherPlan) => OtherPlan,
        (NotChecked, _) | (_, NotChecked) => NotChecked,
        (SamePlan(x), SamePlan(y)) => SamePlan(x.max(y)),
        (SamePlan(x), BitIdentical) | (BitIdentical, SamePlan(x)) => SamePlan(x),
        (BitIdentical, BitIdentical) => BitIdentical,
    }
}

/// Rechnet nur die Stufen bis einschließlich `last`. Ohne die Suche lautet das Urteil „nicht geprüft“.
/// Eine nicht unterstützte Aufgabe ist ein Fehler, und es wird nichts gerechnet.
pub fn check(fixture: &Fixture, last: Level, threads: Option<usize>) -> Report {
    let mut report = Report { case: fixture.case.clone(), checks: Vec::new(), verdict: Verdict::NotChecked };
    // Vor allem anderen: Schon das Packen der Kernfelder rechnet mit den Werten.
    if let Err(e) = fixture.problem.check_supported() {
        report.add(Level::Simulation, "Aufgabe nicht unterstützt", Err(e));
        return report;
    }
    report.add(Level::Simulation, "gepackte Kernfelder", Ok(packed(&fixture.packed, fixture)));
    for stage in &fixture.stages {
        check_simulation(&mut report, &fixture.problem, stage);
    }
    if last < Level::Objective {
        return report;
    }
    match build_objective(fixture) {
        Ok(objective) => {
            report.add(Level::Objective, "Aufbau (Spalten, Wertkurve)", Ok(built(&fixture.objective_built, &objective)));
            for stage in &fixture.stages {
                check_stage(&mut report, fixture, &objective, stage, last);
            }
            if last >= Level::Starts {
                check_starts(&mut report, fixture, &objective);
            }
        }
        Err(e) => report.add(Level::Objective, "Aufbau (Spalten, Wertkurve)", Err(e)),
    }
    if last >= Level::Search {
        let verdicts: Vec<Verdict> = fixture.runs.iter().map(|run| check_run(&mut report, fixture, run, threads)).collect();
        report.verdict = verdicts.into_iter().reduce(worse).unwrap_or(Verdict::NotChecked);
    }
    report
}

#[cfg(test)]
mod befund_tests {
    use super::*;
    use crate::arr::Arr2;
    use crate::devices::inverter::InverterParams;
    use crate::devices::storage::StorageParams;
    use crate::devices::thermal::ThermalParams;
    use crate::io::Partial;
    use crate::kernel::problem::PlanningProblem;

    /// Befund 07 (14.12.): `reserve_penalty_eur` zählt beim Vergleich der Zielwerte mit.
    #[test]
    fn objective_compare_sees_the_reserve_penalty() {
        let python = ObjectiveBreakdown::default();
        let rust = ObjectiveBreakdown { reserve_penalty_eur: 1.0, ..Default::default() };
        let mut c = Compare::default();
        c.objective("objective", &python, &rust);
        assert_eq!(c.diffs.len(), 1);
    }

    /// Befund 07 (14.12.): eine Teilsimulation mit Wärmegerät ab einem späteren Slot bekommt dessen Zustand.
    #[test]
    fn partial_simulation_with_a_thermal_device_is_compared() {
        let problem = PlanningProblem {
            slot_duration_h: 1.0,
            pv_wh: vec![0.0; 4],
            load_wh: vec![100.0; 4],
            import_price_per_wh: vec![0.0003; 4],
            feed_in_tariff_per_wh: vec![0.00007; 4],
            batteries: vec![StorageParams { capacity_wh: 5000.0, initial_soc_pct: 40.0, ..Default::default() }],
            inverters: vec![InverterParams { max_power_w: 5000.0, ..Default::default() }],
            thermal: vec![ThermalParams::sample(4)],
            ..Default::default()
        }
        .validated()
        .unwrap();
        let mut plan = Plan::idle(&problem);
        plan.thermal_heat_w.data.fill(3000.0);
        let sim = simulate(&problem, &plan, 0, None, None).unwrap();
        let start = 2;
        let soc: Vec<f64> = vec![sim.soc_wh[(0, start)]];
        let state = sim.thermal.as_ref().unwrap().state_at(start).unwrap();
        let part_sim = simulate_from(&problem, &plan, start, Some(&soc), Some(&state), None).unwrap();
        let part = Partial {
            start_slot: start,
            initial_soc_wh: soc,
            sim: part_sim,
            earlier_soc_pct: Arr2::filled(1, 4, 0.0),
            objective: ObjectiveBreakdown::default(),
        };
        let stage = Stage {
            name: "t".into(),
            plan: plan.clone(),
            sim,
            objective: ObjectiveBreakdown::default(),
            partial: vec![part],
            repaired: plan.clone(),
            violations: Vec::new(),
            actions: Vec::new(),
            normalized: plan.clone(),
            dropped: plan.clone(),
            released: plan,
            moves: None,
        };
        let mut report = Report { case: "t".into(), checks: Vec::new(), verdict: Verdict::NotChecked };
        check_simulation(&mut report, &problem, &stage);
        let bad: Vec<_> = report.checks.iter().filter(|c| !matches!(c.status, Status::Same)).map(|c| (&c.name, &c.status)).collect();
        assert!(bad.is_empty(), "{bad:?}");
    }
}

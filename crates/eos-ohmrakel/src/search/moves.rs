//! Port von `optimization/search/moves.py`: ein Speicher, ein Speicherpaar oder ein Wärmegerät wird
//! gegen den Rest des Hauses neu geplant. Ob der Kandidat übernommen wird, entscheidet der Wächter der Suche.
use crate::arr::{Arr2, Arr3};
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::SimulationResult;
use crate::objective::{N_VALUE_COLUMNS, Objective, VS_EUR_PER_WH, stored_energy_value};
use crate::search::actions::{ActionTable, battery_actions, vehicle_actions};
use crate::search::dpkernel;
use crate::search::heatplan::{self, HeatPrices};
use crate::search::settings::SearchSettings;
use crate::search::soft_dp::{self, SoftTask};
use crate::softreserve::soc_at;

pub const G_LOW: usize = 0;
pub const G_WIDTH: usize = 1;
pub const G_HIGH: usize = 2;
pub const G_TARGET: usize = 3;
pub const G_PENALTY: usize = 4;
pub const G_VEHICLE: usize = 5;

/// Feste Daten der Planer, einmal je Problem vorbereitet.
#[derive(Clone, Debug)]
pub struct MoveContext<'a> {
    pub problem: &'a PlanningProblem,
    pub objective: &'a Objective,
    pub settings: SearchSettings,
    pub kern: dpkernel::Kern,
    pub batteries: usize,
    pub import_penalty_per_wh: f64,
}

/// `np.linspace(low, high, count)` für `count >= 2`.
fn linspace(low: f64, high: f64, count: usize) -> Vec<f64> {
    let delta = high - low;
    let step = delta / (count - 1) as f64;
    let mut out: Vec<f64> =
        (0..count).map(|i| if step == 0.0 { i as f64 / (count - 1) as f64 * delta + low } else { i as f64 * step + low }).collect();
    out[count - 1] = high;
    out
}

/// `np.unique(np.append(nodes, value))`
fn unique_append(nodes: &mut Vec<f64>, value: f64) {
    nodes.push(value);
    nodes.sort_by(f64::total_cmp);
    nodes.dedup();
}

/// Python `max(value, 0.0)`.
fn max0(value: f64) -> f64 {
    if 0.0 > value { 0.0 } else { value }
}

impl<'a> MoveContext<'a> {
    pub fn new(problem: &'a PlanningProblem, objective: &'a Objective, settings: SearchSettings) -> Self {
        let data = problem.kernel_arrays();
        let mut constants_rest = data.constants.clone();
        constants_rest[1] = 1.0; // first_slot_fraction gilt nur für Slot 0
        let kern = dpkernel::Kern {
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
        };
        Self {
            problem,
            objective,
            settings,
            kern,
            batteries: problem.batteries.len(),
            import_penalty_per_wh: objective.settings.import_limit_eur_per_kwh / 1000.0,
        }
    }

    /// Last des Hauses: Grundlast, Haushaltsgeräte und die Elektrizität der Wärmegeräte (`without_thermal` lässt eines weg).
    fn load(&self, sim: &SimulationResult) -> Vec<f64> {
        self.load_without(sim, None)
    }

    fn load_without(&self, sim: &SimulationResult, without_thermal: Option<usize>) -> Vec<f64> {
        let mut load: Vec<f64> = self.problem.load_wh.iter().zip(&sim.appliance_wh).map(|(a, b)| a + b).collect();
        if let Some(thermal) = &sim.thermal {
            for device in 0..thermal.electric_wh.rows {
                if Some(device) != without_thermal {
                    for (value, add) in load.iter_mut().zip(thermal.electric_wh.row(device)) {
                        *value += add;
                    }
                }
            }
        }
        load
    }

    /// Plant ein Wärmegerät als exakte Lösung eines linearen Programms neu (`plan_thermal`).
    ///
    /// Die Kostenkurve des Hauses bei einem Dutzend Wärmestufen wird gegen die jetzigen Pläne der anderen Geräte
    /// gerechnet (einmal je Slot und Stufe, der Start bei der obersten Stufe), `heatplan::plan_heat` löst die Wärme
    /// dagegen mit Gebäudedynamik, Komfortband und Endwert der Wärme. Ob der Kandidat gilt, entscheidet der Wächter.
    /// Liefert den Kandidaten (oder `None`) und die Zahl der Slots, die das Zurückschneiden auf die elektrische Grenze
    /// geändert hat (Python: `self.clipped_slots`).
    pub fn plan_thermal(
        &self,
        plan: &Plan,
        sim: &SimulationResult,
        device: usize,
        time_limit_s: Option<f64>,
    ) -> Result<(Option<Plan>, usize), String> {
        let problem = self.problem;
        let unit = &problem.thermal[device];
        let (levels, counts) = heatplan::heat_levels(unit)?;
        if sim.thermal.is_none() {
            return Ok((None, 0)); // keine Wärmesimulation zum Planen: kein Kandidat
        }
        let thermal = sim.thermal.as_ref().ok_or_else(|| "plan_thermal: ohne Wärmeergebnis".to_string())?;
        let arrays = dpkernel::PlanArrays {
            grid: &plan.battery_grid_charge,
            discharge: &plan.battery_discharge_limit,
            pv_charge: &plan.battery_pv_charge,
            export: &plan.battery_export,
            vehicle: &plan.vehicle_charge,
        };
        let mut curve = dpkernel::thermal_cost_curve(
            &self.kern,
            self.batteries,
            &problem.pv_wh,
            &self.load(sim),
            &problem.import_price_per_wh,
            &problem.feed_in_tariff_per_wh,
            &problem.kernel_arrays().storage_available,
            &sim.soc_wh,
            &arrays,
            unit,
            &levels,
            &counts,
            self.import_penalty_per_wh,
            thermal.electric_wh.row(device),
        );
        self.add_end_value(&mut curve);
        let prices = HeatPrices {
            comfort_price: self.objective.settings.thermal.comfort_eur_per_kh,
            protection_price: self.objective.settings.thermal.protection_eur_per_kh,
            heat_value_per_wh: self.objective.heat_value[device],
        };
        let Some((heat, clipped)) = heatplan::plan_heat(unit, &levels, &counts, &curve.curve, prices, time_limit_s) else {
            return Ok((None, 0));
        };
        if unit.unsupported_heat(&heat).iter().any(|&bad| bad) {
            return Ok((None, clipped)); // die Simulation kann sie nicht nehmen: kein Kandidat
        }
        let mut candidate = plan.clone();
        candidate.thermal_heat_w.row_mut(device).copy_from_slice(&heat);
        Ok((Some(candidate), clipped))
    }

    /// Zählt den Endwert der Akkuenergie zu den gerechneten Einträgen einer Wärme-Kostenkurve.
    fn add_end_value(&self, curve: &mut dpkernel::ThermalCurve) {
        let storages = curve.storages;
        let computed: Vec<usize> = (0..curve.curve.data.len()).filter(|&i| curve.curve.data[i].is_finite()).collect();
        let mut finals = Arr2::filled(computed.len(), storages, 0.0);
        for (row, &i) in computed.iter().enumerate() {
            finals.row_mut(row).copy_from_slice(&curve.final_soc[i * storages..(i + 1) * storages]);
        }
        let credit = self.objective.terminal_credit_many(&finals);
        for (&i, credit) in computed.iter().zip(credit) {
            curve.curve.data[i] -= credit;
        }
    }

    /// Stand, ab dem ein Speicher nicht geladen wird [Wh] (`MoveContext.full_wh`, EOS d461b80d).
    pub fn full_wh(&self, storage: usize) -> f64 {
        let unit =
            if storage < self.batteries { &self.problem.batteries[storage] } else { &self.problem.vehicles[storage - self.batteries] };
        unit.max_soc_pct / 100.0 * unit.capacity_wh
    }

    /// Niedrigster und höchster erreichbarer Ladestand, `None`: der Speicher ist fest. Ein Akku kann über seiner
    /// Obergrenze beginnen; sein Bereich beginnt dann dort (EOS d461b80d).
    pub fn storage_range(&self, storage: usize, sim: &SimulationResult) -> Option<(f64, f64)> {
        let first = sim.soc_wh[(storage, 0)];
        let (unit, low, high) = if storage < self.batteries {
            let unit = &self.problem.batteries[storage];
            let low = unit.min_soc_pct / 100.0 * unit.capacity_wh;
            let full = self.full_wh(storage);
            // Python `min`/`max` mit dem Gitterwert zuerst: bei Gleichheit oder NaN bleibt er.
            (unit, if first < low { first } else { low }, if first > full { first } else { full })
        } else {
            (&self.problem.vehicles[storage - self.batteries], first, self.full_wh(storage))
        };
        if unit.capacity_wh <= 0.0 || high - low < 1.0 {
            return None;
        }
        Some((low, high))
    }

    /// `(Frist, Ziel in Wh, Strafe je Wh)`; Frist -1 = Ende des Horizonts, Strafe 0 = kein Ziel.
    pub fn target_penalty(&self, storage: usize) -> (i64, f64, f64) {
        let miss = &self.objective.settings;
        if storage < self.batteries {
            let capacity = self.problem.batteries[storage].capacity_wh;
            return match self.objective.full_charge_target(storage) {
                Some((pct, deadline)) if capacity > 0.0 => {
                    (deadline as i64, pct / 100.0 * capacity, miss.full_charge_miss_eur_per_pct * 100.0 / capacity)
                }
                _ => (-1, 0.0, 0.0),
            };
        }
        let index = storage - self.batteries;
        let deadline = self.objective.vehicle_deadline(index).map_or(-1, |d| d as i64);
        let capacity = self.problem.vehicles[index].capacity_wh;
        match self.objective.vehicle_target(index) {
            Some((target_pct, _)) if capacity > 0.0 => {
                (deadline, target_pct / 100.0 * capacity, miss.vehicle_miss_eur_per_pct * 100.0 / capacity)
            }
            _ => (deadline, 0.0, 0.0),
        }
    }

    /// Reserve eines Speichers je Slotbeginn und am Ende [Wh] und ihr Preis (Strafe je fehlender Wh an
    /// einem Slotbeginn). Leer bei einem E-Auto oder wenn kein Akku der Aufgabe eine Reserve hat.
    pub fn reserve(&self, storage: usize) -> (Vec<f64>, f64) {
        if storage >= self.batteries || !self.objective.has_reserve() {
            return (Vec::new(), 0.0);
        }
        (self.objective.reserve_wh(storage), self.objective.reserve_miss_per_wh(storage))
    }

    /// Größte Unterschreitung der weichen Reserve je Vorkommen im Plan [Wh] (A-P09-46); leer ohne weiche Reserve.
    fn soft_shortfalls_wh(&self, storage: usize, sim: &SimulationResult) -> Vec<f64> {
        if storage >= self.batteries {
            return Vec::new();
        }
        let Some(reserve) = self.objective.soft_reserve(storage) else { return Vec::new() };
        let per_pct = self.problem.batteries[storage].capacity_wh / 100.0;
        let shortfalls = reserve.shortfalls_pct(|boundary| soc_at(self.problem, sim, None, storage, boundary));
        shortfalls.into_iter().map(|pct| pct * per_pct).collect()
    }

    /// Reserve eines Speichers im Paarzug: die feste wie in Python ([`MoveContext::reserve`]). Bei einer weichen
    /// (A-P09-46) ist die jetzige Unterschreitung jedes Vorkommens frei und jede tiefere kostet ihren Wert; eine andere
    /// Tiefe findet danach die Einzelplanung.
    fn pair_reserve(&self, storage: usize, sim: &SimulationResult) -> (Vec<f64>, f64) {
        let Some(soft) = (storage < self.batteries).then(|| self.objective.soft_reserve(storage)).flatten() else {
            return self.reserve(storage);
        };
        let per_pct = self.problem.batteries[storage].capacity_wh / 100.0;
        let mut wh = vec![0.0; self.problem.slots() + 1];
        for (occurrence, free) in soft.occurrences.iter().zip(self.soft_shortfalls_wh(storage, sim)) {
            for (offset, pct) in occurrence.floor_pct.iter().enumerate() {
                let level = &mut wh[occurrence.first + offset];
                *level = f64::max(*level, pct * per_pct - free);
            }
        }
        (wh, soft.value_eur_per_kwh / 1000.0)
    }

    /// Wert der Energie eines Speichers, leer bei einem Akku oder ohne Wert. Er zählt an derselben Frist.
    pub fn vehicle_value(&self, storage: usize) -> &'a [f64] {
        if storage < self.batteries {
            return &[];
        }
        self.objective.vehicle_value(storage - self.batteries)
    }

    pub fn actions(&self, plan: &Plan, storage: usize, thinned: bool) -> Result<ActionTable, String> {
        let count = thinned.then_some(self.settings.pair_levels);
        if storage < self.batteries {
            battery_actions(self.problem, self.objective, &self.settings, plan, storage, count)
        } else {
            vehicle_actions(self.problem, plan, storage - self.batteries, count)
        }
    }

    /// Negativer Restwert der Endstände, mit ersetzten `states`.
    pub fn terminal_energy(&self, final_soc_wh: &[f64], states: &[(usize, f64)]) -> f64 {
        let mut finals = final_soc_wh.to_vec();
        for &(storage, value) in states {
            finals[storage] = value;
        }
        -self.objective.terminal_credit(&finals)
    }

    /// Plant einen Speicher mit dynamischer Programmierung neu; `None`: er kann nichts ändern.
    pub fn plan_single(&self, plan: &Plan, sim: &SimulationResult, storage: usize) -> Result<Option<Plan>, String> {
        let Some((low, high)) = self.storage_range(storage, sim) else { return Ok(None) };
        let settings = &self.settings;
        let (mut deadline, mut target_wh, per_wh) = self.target_penalty(storage);
        let slots = self.problem.slots();
        let end = slots as i64;
        // Vollladung eines Akkus wie im Zielwert: höchster Stand bis zur Frist (Merker im Zustand).
        let (mut flag_target_wh, mut flag_last) = (0.0, 0i64);
        if storage < self.batteries && target_wh > 0.0 && per_wh > 0.0 {
            flag_target_wh = target_wh;
            flag_last = if deadline < 0 || deadline >= end { end } else { deadline };
            (deadline, target_wh) = (-1, 0.0);
        }
        let table = self.actions(plan, storage, false)?;
        let valid = table.valid.data.iter().filter(|&&v| v != 0).count();
        let effort = settings.dp_transitions / valid.max(1);
        let count = effort.max(settings.soc_nodes).min(settings.soc_nodes_max);
        let mut nodes = linspace(low, high, count);
        if deadline != -1 && low < target_wh && target_wh < high {
            unique_append(&mut nodes, target_wh);
        }
        if flag_target_wh > 0.0 && low < flag_target_wh && flag_target_wh < high {
            unique_append(&mut nodes, flag_target_wh);
        }
        let full = self.full_wh(storage);
        if low < full && full < high {
            unique_append(&mut nodes, full);
        }
        // Die Strafe der Reserve ändert an der Reserve ihre Steigung: ihre Stufen sind Knoten.
        let (reserve_wh, reserve_per_wh) = self.reserve(storage);
        if !reserve_wh.is_empty() {
            let before = nodes.len();
            nodes.extend(reserve_wh.iter().copied().filter(|&level| level > low && level < high));
            if nodes.len() > before {
                nodes.sort_by(f64::total_cmp);
                nodes.dedup();
            }
        }
        // Weiche Reserve (A-P09-46): auch sie knickt an der Reserve, am Startstand und an der jetzigen Unterschreitung.
        let soft = if storage < self.batteries { self.objective.soft_reserve(storage) } else { None };
        let soft_depths: Vec<f64> = match soft {
            None => Vec::new(),
            Some(reserve) => {
                let per_pct = self.problem.batteries[storage].capacity_wh / 100.0;
                let mut depths = self.soft_shortfalls_wh(storage, sim);
                depths.extend(reserve.occurrences.first().and_then(|o| o.floor(0)).map(|pct| pct * per_pct - sim.soc_wh[(storage, 0)]));
                let mut levels: Vec<f64> = reserve.occurrences.iter().flat_map(|o| &o.floor_pct).map(|pct| pct * per_pct).collect();
                levels.sort_by(f64::total_cmp);
                levels.dedup();
                for floor in levels {
                    for level in depths.iter().map(|depth| floor - depth.max(0.0)).chain([floor]) {
                        if level > low && level < high {
                            unique_append(&mut nodes, level);
                        }
                    }
                }
                depths
            }
        };
        // An den Grenzen seiner Abschnitte ändert der Wert seine Steigung: auch sie sind Knoten.
        let vehicle_value = self.vehicle_value(storage);
        for segment in vehicle_value.chunks(N_VALUE_COLUMNS) {
            for &kink in &segment[..VS_EUR_PER_WH] {
                if kink > low && kink < high {
                    unique_append(&mut nodes, kink);
                }
            }
        }
        let at_end = deadline == -1 || deadline >= end;
        let mut value_end = vec![0.0; nodes.len()];
        for (value, &node) in value_end.iter_mut().zip(&nodes) {
            if storage < self.batteries {
                *value = self.terminal_energy(&sim.final_soc_wh, &[(storage, node)]);
            }
            if target_wh > 0.0 && at_end {
                *value += max0(target_wh - node) * per_wh;
            }
            if !vehicle_value.is_empty() && at_end {
                *value -= stored_energy_value(vehicle_value, node);
            }
            if !reserve_wh.is_empty() {
                *value += max0(reserve_wh[slots] - node) * reserve_per_wh;
            }
        }
        // Eine Frist am oder nach dem Ende ist eine Strafe auf den Endzustand.
        let dp_deadline = if 0 < deadline && deadline < end { deadline } else { -1 };
        let mut chosen = Arr2::filled(slots, 4, 0.0);
        if let Some(reserve) = soft {
            let capacity_wh = self.problem.batteries[storage].capacity_wh;
            let task = SoftTask {
                kern: &self.kern,
                battery: storage,
                batteries: self.batteries,
                pv: &self.problem.pv_wh,
                load: &self.load(sim),
                price: &self.problem.import_price_per_wh,
                tariff: &self.problem.feed_in_tariff_per_wh,
                available: &self.problem.kernel_arrays().storage_available,
                soc_path: &sim.soc_wh,
                plan_grid: &plan.battery_grid_charge,
                plan_discharge: &plan.battery_discharge_limit,
                plan_pv: &plan.battery_pv_charge,
                plan_export: &plan.battery_export,
                plan_vehicle: &plan.vehicle_charge,
                nodes: &nodes,
                value_end: &value_end,
                table: &table,
                low_wh: low,
                high_wh: full,
                import_penalty_per_wh: self.import_penalty_per_wh,
                soc_start: sim.soc_wh[(storage, 0)],
                flag_target_wh,
                flag_last,
                flag_per_wh: per_wh,
                reserve,
                capacity_wh,
                layers: &soft_dp::layers_wh(reserve, capacity_wh, low, &soft_depths),
            };
            if !soft_dp::solve_soft(&task, &mut chosen) {
                return Ok(None);
            }
            return Ok(Some(self.with_rows(plan, &[(storage, &chosen)])));
        }
        let value = dpkernel::solve_single(
            &self.kern,
            storage,
            self.batteries,
            &self.problem.pv_wh,
            &self.load(sim),
            &self.problem.import_price_per_wh,
            &self.problem.feed_in_tariff_per_wh,
            &self.problem.kernel_arrays().storage_available,
            &sim.soc_wh,
            &plan.battery_grid_charge,
            &plan.battery_discharge_limit,
            &plan.battery_pv_charge,
            &plan.battery_export,
            &plan.vehicle_charge,
            &nodes,
            &value_end,
            &table.values,
            &table.valid,
            &table.extra,
            low,
            full,
            dp_deadline,
            target_wh,
            per_wh,
            vehicle_value,
            self.import_penalty_per_wh,
            sim.soc_wh[(storage, 0)],
            flag_target_wh,
            flag_last,
            &reserve_wh,
            reserve_per_wh,
            &mut chosen,
        );
        if !value.is_finite() {
            return Ok(None);
        }
        Ok(Some(self.with_rows(plan, &[(storage, &chosen)])))
    }

    /// Plant zwei Speicher gemeinsam mit Marken auf dem Produkt ihrer Zustandsgitter.
    pub fn plan_pair(&self, plan: &Plan, sim: &SimulationResult, first: usize, second: usize) -> Result<Option<Plan>, String> {
        let (Some(range_a), Some(range_b)) = (self.storage_range(first, sim), self.storage_range(second, sim)) else {
            return Ok(None);
        };
        let settings = &self.settings;
        let slots = self.problem.slots();
        let end = slots as i64;
        let members = [first, second];
        let mut geometry = Arr2::filled(2, 6, 0.0);
        let mut deadlines = [-1i64; 2];
        let mut final_penalty = [false; 2]; // Ziel des E-Autos erst nach dem letzten Slot geprüft
        let mut final_value = [false; 2]; // Wert des E-Autos zählt erst nach dem letzten Slot
        let values = members.map(|storage| self.vehicle_value(storage));
        let reserves = members.map(|storage| self.pair_reserve(storage, sim));
        let reserved = reserves.iter().any(|(wh, _)| !wh.is_empty());
        let mut reserve_wh = Arr2::filled(2, if reserved { slots + 1 } else { 0 }, 0.0);
        if reserved {
            for (row, (wh, _)) in reserves.iter().enumerate() {
                for (slot, &level) in wh.iter().enumerate() {
                    reserve_wh[(row, slot)] = level;
                }
            }
        }
        let reserve_per_wh = [reserves[0].1, reserves[1].1];
        for (row, &storage) in members.iter().enumerate() {
            let (low, high) = if row == 0 { range_a } else { range_b };
            geometry[(row, G_LOW)] = low;
            geometry[(row, G_HIGH)] = self.full_wh(storage);
            geometry[(row, G_WIDTH)] = (high - low) / settings.pair_cells as f64;
            if storage >= self.batteries {
                let (deadline, target_wh, per_wh) = self.target_penalty(storage);
                geometry[(row, G_VEHICLE)] = 1.0;
                geometry[(row, G_TARGET)] = target_wh;
                geometry[(row, G_PENALTY)] = per_wh;
                deadlines[row] = if 0 < deadline && deadline < end { deadline } else { -1 };
                let at_end = deadline == -1 || deadline >= end;
                final_penalty[row] = target_wh > 0.0 && at_end;
                final_value[row] = !values[row].is_empty() && at_end;
            }
        }
        let table_a = self.actions(plan, first, true)?;
        let table_b = self.actions(plan, second, true)?;
        let width = 2 * settings.pair_corridor + 1;
        let labels = width * width;
        let mut cost = Arr2::filled(slots + 1, labels, f64::INFINITY);
        let mut state_a = Arr2::filled(slots + 1, labels, 0.0);
        let mut state_b = Arr2::filled(slots + 1, labels, 0.0);
        let mut back_label = Arr2::filled(slots + 1, labels, 0i64);
        let mut back_a = Arr2::filled(slots + 1, labels, 0i64);
        let mut back_b = Arr2::filled(slots + 1, labels, 0i64);
        dpkernel::solve_pair(
            &self.kern,
            first,
            second,
            self.batteries,
            &self.problem.pv_wh,
            &self.load(sim),
            &self.problem.import_price_per_wh,
            &self.problem.feed_in_tariff_per_wh,
            &self.problem.kernel_arrays().storage_available,
            &sim.soc_wh,
            &sim.final_soc_wh,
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
            &geometry,
            settings.pair_corridor,
            &deadlines,
            values,
            self.import_penalty_per_wh,
            &reserve_wh,
            reserve_per_wh,
            &mut cost,
            &mut state_a,
            &mut state_b,
            &mut back_label,
            &mut back_a,
            &mut back_b,
        );
        let mut best: Option<usize> = None;
        let mut best_total = f64::INFINITY;
        for label in 0..labels {
            if !cost[(slots, label)].is_finite() {
                continue;
            }
            let finals = [(first, state_a[(slots, label)]), (second, state_b[(slots, label)])];
            let mut total = cost[(slots, label)] + self.terminal_energy(&sim.final_soc_wh, &finals);
            for row in 0..2 {
                if final_penalty[row] {
                    let missing = max0(geometry[(row, G_TARGET)] - finals[row].1);
                    total += missing * geometry[(row, G_PENALTY)];
                }
                if final_value[row] {
                    total -= stored_energy_value(values[row], finals[row].1);
                }
                if reserve_wh.cols > 0 {
                    let missing = max0(reserve_wh[(row, slots)] - finals[row].1);
                    total += missing * reserve_per_wh[row];
                }
            }
            if total < best_total {
                best_total = total;
                best = Some(label);
            }
        }
        let Some(mut label) = best else { return Ok(None) };
        let mut rows_a = Arr2::filled(slots, 4, 0.0);
        let mut rows_b = Arr2::filled(slots, 4, 0.0);
        let copy_action = |rows: &mut Arr2<f64>, values: &Arr3<f64>, slot: usize, action: usize| {
            for column in 0..4 {
                rows[(slot, column)] = values[(slot, action, column)];
            }
        };
        for slot in (1..=slots).rev() {
            copy_action(&mut rows_a, &table_a.values, slot - 1, back_a[(slot, label)] as usize);
            copy_action(&mut rows_b, &table_b.values, slot - 1, back_b[(slot, label)] as usize);
            label = back_label[(slot, label)] as usize;
        }
        Ok(Some(self.with_rows(plan, &[(first, &rows_a), (second, &rows_b)])))
    }

    /// Kopie von `plan` mit den gewählten Zeilen der Speicher.
    fn with_rows(&self, plan: &Plan, rows: &[(usize, &Arr2<f64>)]) -> Plan {
        let mut candidate = plan.clone();
        for &(storage, chosen) in rows {
            for slot in 0..chosen.rows {
                if storage < self.batteries {
                    candidate.battery_grid_charge[(storage, slot)] = chosen[(slot, 0)];
                    candidate.battery_discharge_limit[(storage, slot)] = chosen[(slot, 1)];
                    candidate.battery_pv_charge[(storage, slot)] = chosen[(slot, 2)];
                    candidate.battery_export[(storage, slot)] = chosen[(slot, 3)];
                } else {
                    candidate.vehicle_charge[(storage - self.batteries, slot)] = chosen[(slot, 0)];
                }
            }
        }
        candidate
    }
}

//! Port von `optimization/search/search.py`: Suche Gerät für Gerät, Paarzüge, Wächter, Startpläne.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::arr::Arr2;
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::{SimulationResult, simulate, simulate_from};
use crate::objective::{Objective, ObjectiveBreakdown, ObjectiveSettings};
use crate::search::actions::{
    ROUNDING_EUR, drop_cut_charge, end_waiting, feed_in_first, import_headroom, normalize_discharge, pv_limit_possible, release_pv_limit,
    release_reserve,
};
use crate::search::appliances;
use crate::search::checks::{Violation, check_plan, repair_plan};
use crate::search::moves::MoveContext;
use crate::search::settings::{SearchSettings, SearchSpace};
use crate::search::soft_dp::drop_losing_charge;
use crate::search::warmstart::{Signature, WarmStart, empty_plan, secure_full_charge, shifted_start, thermal_rule_heat, vehicle_rule_plan};

pub const STOP_CONVERGED: &str = "converged";
pub const STOP_MAX_PASSES: &str = "max_passes";
pub const STOP_TIME: &str = "time";

/// Ein Gerät des Problems; `kind`: `battery`, `vehicle`, `thermal` oder `appliance`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DeviceRef {
    pub kind: String,
    pub index: usize,
}

impl DeviceRef {
    pub fn new(kind: &str, index: usize) -> Self {
        Self { kind: kind.to_string(), index }
    }
}

/// Was eine Suche getan hat (Felder wie im Original).
#[derive(Clone, Debug)]
pub struct SearchStats {
    pub passes: usize,
    pub accepted: BTreeMap<String, usize>,
    pub rejected: BTreeMap<String, usize>,
    pub unchanged: BTreeMap<String, usize>,
    pub pruned: BTreeMap<String, usize>,
    pub excess_eur: BTreeMap<String, f64>,
    pub excess_max_eur: BTreeMap<String, f64>,
    pub clipped_slots: usize,
    /// Wärmequellen mit einem gescheiterten Zug über alle Starts.
    pub failed_heat_sources: BTreeSet<usize>,
    pub seconds: BTreeMap<String, f64>,
    pub full_simulations: usize,
    pub partial_simulations: usize,
    pub stop: String,
    pub starts: usize,
    pub winner: String,
}

impl Default for SearchStats {
    fn default() -> Self {
        Self {
            passes: 0,
            accepted: BTreeMap::new(),
            rejected: BTreeMap::new(),
            unchanged: BTreeMap::new(),
            pruned: BTreeMap::new(),
            excess_eur: BTreeMap::new(),
            excess_max_eur: BTreeMap::new(),
            clipped_slots: 0,
            failed_heat_sources: BTreeSet::new(),
            seconds: BTreeMap::new(),
            full_simulations: 0,
            partial_simulations: 0,
            stop: STOP_CONVERGED.to_string(),
            starts: 1,
            winner: "cold".to_string(),
        }
    }
}

/// Ergebnis einer Suche.
#[derive(Clone, Debug)]
pub struct SearchResult {
    pub plan: Plan,
    pub objective: ObjectiveBreakdown,
    pub start_objective: ObjectiveBreakdown,
    pub stats: SearchStats,
    pub trace: Vec<f64>,
    pub violations: Vec<Violation>,
}

/// Erster Slot, in dem sich zwei Pläne unterscheiden; `None`, wenn sie gleich sind.
fn first_changed_slot(old: &Plan, new: &Plan) -> Option<usize> {
    let mut first: Option<usize> = None;
    for (before, after) in [
        (&old.battery_grid_charge, &new.battery_grid_charge),
        (&old.battery_discharge_limit, &new.battery_discharge_limit),
        (&old.battery_pv_charge, &new.battery_pv_charge),
        (&old.battery_export, &new.battery_export),
        (&old.vehicle_charge, &new.vehicle_charge),
        (&old.thermal_heat_w, &new.thermal_heat_w),
    ] {
        for row in 0..before.rows {
            let changed = before.row(row).iter().zip(after.row(row)).position(|(a, b)| a != b);
            if let Some(slot) = changed {
                first = Some(first.map_or(slot, |f| f.min(slot)));
            }
        }
    }
    for (&a, &b) in old.appliance_starts.data.iter().zip(&new.appliance_starts.data) {
        if a == b {
            continue;
        }
        let start = [a, b].into_iter().filter_map(|s| usize::try_from(s).ok()).min();
        match start {
            Some(start) => first = Some(first.map_or(start, |f| f.min(start))),
            None => first = Some(first.unwrap_or(0)),
        }
    }
    first
}

/// Die Spalten `0..slot` einer Matrix (`array[:, :slot]`).
fn columns_before(array: &Arr2<f64>, slot: usize) -> Arr2<f64> {
    let mut data = Vec::with_capacity(array.rows * slot);
    for row in 0..array.rows {
        data.extend_from_slice(&array.row(row)[..slot]);
    }
    Arr2 { rows: array.rows, cols: slot, data }
}

/// Fehler, wenn der Zielwert oder ein Wert des Plans nicht endlich ist.
fn check_finite(plan: &Plan, total_eur: f64) -> Result<(), String> {
    if !total_eur.is_finite() {
        return Err(format!("The objective of the plan is not finite ({total_eur})."));
    }
    for (name, values) in [
        ("battery_grid_charge", &plan.battery_grid_charge),
        ("battery_discharge_limit", &plan.battery_discharge_limit),
        ("battery_pv_charge", &plan.battery_pv_charge),
        ("battery_export", &plan.battery_export),
        ("vehicle_charge", &plan.vehicle_charge),
        ("thermal_heat_w", &plan.thermal_heat_w),
    ] {
        if !values.data.iter().all(|value| value.is_finite()) {
            return Err(format!("The plan has a value that is not finite in {name}."));
        }
    }
    Ok(())
}

fn add<V: Copy + Default + std::ops::Add<Output = V>>(table: &mut BTreeMap<String, V>, key: &str, value: V) {
    let entry = table.entry(key.to_string()).or_default();
    *entry = *entry + value;
}

/// Ergebnis der Suche ab einem Startplan (`_Outcome`).
#[derive(Clone, Debug)]
struct Outcome {
    plan: Plan,
    sim: SimulationResult,
    breakdown: ObjectiveBreakdown,
    start: ObjectiveBreakdown,
    trace: Vec<f64>,
    stats: SearchStats,
}

/// Ein Startplan mit Gerätereihenfolge und den Geräten eines Ereignisses.
struct Start<'s> {
    plan: Plan,
    order: &'s str,
    affected: &'s [DeviceRef],
}

/// Die Suche zu einem Problem. Einstieg: `DeviceSearch::new(..)?.solve(start, affected)?`.
/// Das Verschieben des letzten Plans (`planner.shifted_start`) macht `warmstart::shift_plan`.
pub struct DeviceSearch<'a> {
    pub problem: &'a PlanningProblem,
    pub objective: &'a Objective,
    pub space: SearchSpace,
    pub settings: SearchSettings,
    /// Höchstzahl der Threads für die Startpläne. `None`: einer je Startplan wie im Original, ohne Zeitbudget höchstens
    /// so viele wie Kerne.
    /// Ohne Zeitbudget hängt das Ergebnis nicht davon ab; mit Budget bestimmt die Zahl, wie viele
    /// Startpläne vor der gemeinsamen Frist an die Reihe kommen.
    pub threads: Option<usize>,
}

impl<'a> DeviceSearch<'a> {
    /// Öffentlicher Einstieg: lehnt einmal alles ab, was der Port nicht unterstützt
    /// ([`PlanningProblem::check_supported`]). `Objective::new` packt mit Ausblick schon Kurven; wer
    /// es selbst aufruft, prüft besser vorher. [`run_planning`] macht das in der richtigen Reihenfolge.
    pub fn new(
        problem: &'a PlanningProblem,
        objective: &'a Objective,
        space: Option<SearchSpace>,
        settings: Option<SearchSettings>,
    ) -> Result<Self, String> {
        problem.check_supported()?;
        Self::prepare(problem, objective, space, settings)
    }

    /// Wie [`DeviceSearch::new`], aber für eine schon geprüfte Aufgabe.
    fn prepare(
        problem: &'a PlanningProblem,
        objective: &'a Objective,
        space: Option<SearchSpace>,
        settings: Option<SearchSettings>,
    ) -> Result<Self, String> {
        // Python prüft die Identität; `Objective` besitzt hier eine unveränderte Kopie, also Vergleich aller Daten.
        if !objective.problem.same_data(problem) {
            return Err("The objective belongs to another problem.".to_string());
        }
        let space = space.unwrap_or_else(|| SearchSpace::default_for(problem));
        let settings = settings.unwrap_or_default();
        settings.validate()?;
        if space.appliances.len() != problem.appliances.len() {
            return Err("The search space needs one schedule per appliance.".to_string());
        }
        space.check_cycles(problem)?;
        Ok(Self { problem, objective, space, settings, threads: None })
    }

    /// `start`: Startplan (Warmstart, schon verschoben) oder `None`; `affected`: Ereignis-Geräte.
    pub fn solve(&mut self, start: Option<&Plan>, affected: &[DeviceRef]) -> Result<SearchResult, String> {
        let clock = Instant::now();
        let (problem, objective) = (self.problem, self.objective);
        for device in affected {
            let count = match device.kind.as_str() {
                "battery" => problem.batteries.len(),
                "vehicle" => problem.vehicles.len(),
                "thermal" => problem.thermal.len(),
                "appliance" => problem.appliances.len(),
                _ => 0,
            };
            if device.index >= count {
                return Err(format!("Unbekanntes Gerät: {} {}.", device.kind, device.index));
            }
        }
        let settings = &self.settings;
        let (space, set) = (Some(&self.space), Some(settings));
        // Ein zu großes Budget heißt: keine Frist; ein negatives: sofort abgelaufen.
        let deadline =
            settings.time_budget_s.and_then(|budget| Duration::try_from_secs_f64(budget.max(0.0)).ok().and_then(|d| clock.checked_add(d)));
        let secure = |plan: Plan| -> Result<Plan, String> {
            if settings.secure_targets { secure_full_charge(problem, objective, &plan, space, set) } else { Ok(plan) }
        };
        let orders = &settings.start_orders;
        let mut starts: Vec<Start<'_>> = Vec::new();
        let warm = match start {
            None => false,
            Some(plan) => {
                // Der Plan des letzten Laufs kann auf eine Spitze warten, die die neue Prognose nicht mehr hat.
                let plan = end_waiting(problem, &repair_plan(problem, plan, space, set)?, settings)?;
                let plan = secure(plan)?;
                starts.push(Start { plan, order: &orders[0], affected });
                true
            }
        };
        if !warm || settings.warm_start_compare {
            let cold_affected: &[DeviceRef] = if warm { &[] } else { affected };
            let mut push = |plan: &Plan, order| {
                starts.push(Start { plan: plan.clone(), order, affected: cold_affected });
            };
            let plan = secure(empty_plan(problem, space, set)?)?;
            for order in orders {
                push(&plan, order);
            }
            // Alle Akkus warten auf die abgeregelte PV (nur mit mindestens zwei begrenzbaren Akkus).
            if let Some(waiting) = feed_in_first(problem, &plan, settings)? {
                for order in orders {
                    push(&waiting, order);
                }
            }
            // Ein früherer Akku kann den ganzen PV-Überschuss belegen. Ein Zug für ihn
            // allein sieht den Nutzen für die Reserve des nächsten Akkus nicht (#1689).
            if problem.batteries.len() > 1 && objective.has_soft_reserve() {
                let mut pv = Plan::idle(problem);
                let mut changed = false;
                for b in 0..problem.batteries.len() {
                    if objective.soft_reserve(b).is_some() || !settings.pv_switchable_of(b) {
                        continue;
                    }
                    for slot in 0..problem.slots() {
                        if problem.pv_wh[slot] > problem.load_wh[slot] {
                            pv.battery_discharge_limit[(b, slot)] = 0.0;
                            pv.battery_pv_charge[(b, slot)] = 0.0;
                            changed = true;
                        }
                    }
                }
                if changed {
                    push(&secure(repair_plan(problem, &pv, space, set)?)?, &orders[0]);
                }
            }
            if settings.rule_starts
                && let Some(rule) = vehicle_rule_plan(problem, objective, space, set, 0.0, 0)?
            {
                let rule = secure(rule)?;
                for order in orders {
                    push(&rule, order);
                }
                // Wie im Original ohne `secure_full_charge`.
                for number in 0..settings.random_starts {
                    let noise = settings.random_start_noise;
                    let seed = number as u64;
                    let jittered = vehicle_rule_plan(problem, objective, space, set, noise, seed)?;
                    if let Some(jittered) = jittered {
                        push(&jittered, &orders[number % orders.len()]);
                    }
                }
            }
        }
        let moves = MoveContext::new(problem, objective, settings.clone());
        let mut outcomes = self.search_all(&moves, &starts, deadline)?;
        // Mit PV-Grenzen senken freigegebene Obergrenzen die Zielfunktion: Verglichen wird, was jeder Plan am Ende wird.
        let limits_pv = (0..problem.batteries.len()).any(|battery| pv_limit_possible(problem, settings, battery));
        if limits_pv {
            outcomes = outcomes.into_iter().map(|outcome| self.finished(outcome, deadline)).collect::<Result<_, _>>()?;
        }
        let first_cold = usize::from(warm);
        let has_cold = outcomes.len() > first_cold;
        let candidates = if has_cold { &outcomes[first_cold..] } else { &outcomes[..] };
        // Ein Kandidat mit unerlaubten Werten gewinnt nie, solange ein anderer die Prüfung besteht.
        let (mut best, mut best_valid) = self.cheapest_valid(candidates)?;
        if has_cold && settings.refine_factor > 1 {
            // Feineres Ladestandsgitter für den besten Plan.
            let mut fine = settings.clone();
            fine.dp_transitions = settings.dp_transitions * settings.refine_factor;
            fine.refine_factor = 1;
            let fine_moves = MoveContext::new(problem, objective, fine);
            let refiners: Vec<Start<'_>> = orders.iter().map(|order| Start { plan: best.plan.clone(), order, affected: &[] }).collect();
            let refined = self.search_all(&fine_moves, &refiners, deadline)?;
            if limits_pv {
                outcomes.extend(refined.into_iter().map(|outcome| self.finished(outcome, deadline)).collect::<Result<Vec<_>, _>>()?);
            } else {
                outcomes.extend(refined);
            }
            (best, best_valid) = self.cheapest_valid(&outcomes[first_cold..])?;
        }
        let mut winner = "cold";
        if warm {
            let warm_outcome = &outcomes[0];
            if !has_cold {
                (best, winner) = (warm_outcome.clone(), "warm");
            } else if self.passes_check(warm_outcome)?
                && (!best_valid || warm_outcome.breakdown.total_eur <= best.breakdown.total_eur + settings.warm_start_keep_margin_eur)
            {
                // Der Warmstart hält den Plan ruhig: Er gewinnt, solange der beste kalte Plan nicht
                // um mehr als die Schwelle günstiger ist.
                (best, winner) = (warm_outcome.clone(), "warm");
            }
        }
        let mut stats =
            SearchStats { stop: best.stats.stop.clone(), starts: outcomes.len(), winner: winner.to_string(), ..SearchStats::default() };
        for Outcome { stats: part, .. } in &outcomes {
            stats.passes += part.passes;
            stats.clipped_slots += part.clipped_slots;
            stats.failed_heat_sources.extend(&part.failed_heat_sources);
            stats.full_simulations += part.full_simulations;
            stats.partial_simulations += part.partial_simulations;
            for (target, source) in [
                (&mut stats.accepted, &part.accepted),
                (&mut stats.rejected, &part.rejected),
                (&mut stats.unchanged, &part.unchanged),
                (&mut stats.pruned, &part.pruned),
            ] {
                source.iter().for_each(|(key, &value)| add(target, key, value));
            }
            for (target, source) in [(&mut stats.excess_eur, &part.excess_eur), (&mut stats.seconds, &part.seconds)] {
                source.iter().for_each(|(key, &value)| add(target, key, value));
            }
            for (key, &value) in &part.excess_max_eur {
                let entry = stats.excess_max_eur.entry(key.clone()).or_insert(0.0);
                if value > *entry {
                    *entry = value;
                }
            }
        }
        // Der Siegerplan wird so ausgegeben, wie er ist (ohne PV-Grenzen wird nur er fertig gemacht, mit ihnen sind es schon alle).
        if !limits_pv {
            best = self.finished(best, deadline)?;
        }
        let last = best.plan.clone();
        // Weiche Reserve (A-P09-46, nicht in Python): kein Netzladen, das sich nicht lohnt.
        let last = drop_losing_charge(problem, objective, last)?;
        if last != best.plan {
            best.sim = simulate(problem, &last, 0, None, None)?;
            best.breakdown = objective.evaluate(&last, &best.sim, None);
            best.plan = last;
        }
        stats.seconds.insert("total".to_string(), clock.elapsed().as_secs_f64());
        check_finite(&best.plan, best.breakdown.total_eur)?;
        let violations = check_plan(problem, &best.plan, space, set)?;
        Ok(SearchResult { plan: best.plan, objective: best.breakdown, start_objective: best.start, stats, trace: best.trace, violations })
    }

    /// Der Plan eines Ergebnisses, wie er ausgegeben wird (`_finished`): größte gleichwertige Entladegrenzen, Akkus decken
    /// ungeplanten Verbrauch aus einer Reserve, an der sie nur gehalten werden, und laden ungeplante PV, wo der Plan sie nicht einspeist.
    /// Mit PV-Grenzen kann neu gespeicherte PV die Zielfunktion senken, darum werden die Kandidaten vor dem Vergleich fertig gemacht.
    fn finished(&self, outcome: Outcome, deadline: Option<Instant>) -> Result<Outcome, String> {
        let (problem, settings) = (self.problem, &self.settings);
        // Python vergleicht die Objekte; ein neues Objekt weicht dort immer in mindestens einem Wert ab, der Vergleich der Werte ist gleich.
        let last = normalize_discharge(problem, &outcome.plan, settings, Some(&outcome.sim))?;
        let last = drop_cut_charge(problem, &last)?;
        let kept = release_reserve(problem, &last, settings, None)?;
        let last = release_pv_limit(problem, self.objective, &kept, settings, deadline)?;
        if last == outcome.plan {
            return Ok(outcome);
        }
        let sim = simulate(problem, &last, 0, None, None)?;
        let breakdown = self.objective.evaluate(&last, &sim, None);
        let mut trace = outcome.trace.clone();
        // Neu abgeregelte PV wird gespeichert.
        if last != kept && trace.last().is_some_and(|&previous| breakdown.total_eur < previous - ROUNDING_EUR) {
            trace.push(breakdown.total_eur);
        }
        Ok(Outcome { plan: last, sim, breakdown, start: outcome.start, trace, stats: outcome.stats })
    }

    /// Jeder Startplan ist eine eigene Suche. Die Ergebnisse stehen immer in der Reihenfolge der
    /// Startpläne, unabhängig davon, welcher Thread zuerst fertig ist.
    fn search_all(&self, moves: &MoveContext<'_>, starts: &[Start<'_>], deadline: Option<Instant>) -> Result<Vec<Outcome>, String> {
        let search = |start: &Start<'_>| Run::search_from(moves, &self.space, start, deadline);
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let workers = search_workers(self.threads, starts.len(), deadline.is_some(), cores);
        if workers == 1 {
            return starts.iter().map(search).collect();
        }
        let next = AtomicUsize::new(0);
        let work = || {
            let mut done = Vec::new();
            loop {
                let number = next.fetch_add(1, Ordering::Relaxed);
                let Some(start) = starts.get(number) else { return done };
                done.push((number, search(start)));
            }
        };
        let mut all = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let spawned = std::thread::Builder::new().spawn_scoped(scope, work);
                handles.push(spawned.map_err(|e| format!("The search thread failed: {e}"))?);
            }
            let mut all = Vec::with_capacity(starts.len());
            for handle in handles {
                all.extend(handle.join().map_err(|_| "A search thread panicked.".to_string())?);
            }
            Ok::<_, String>(all)
        })?;
        all.sort_by_key(|(number, _)| *number);
        all.into_iter().map(|(_, outcome)| outcome).collect()
    }

    fn passes_check(&self, outcome: &Outcome) -> Result<bool, String> {
        let (space, settings) = (Some(&self.space), Some(&self.settings));
        Ok(check_plan(self.problem, &outcome.plan, space, settings)?.is_empty())
    }

    /// Günstigster Kandidat, der die Prüfung besteht, sonst der günstigste überhaupt.
    fn cheapest_valid(&self, candidates: &[Outcome]) -> Result<(Outcome, bool), String> {
        // Mit NaN gäbe es keine gültige Reihenfolge (Rust darf beim Sortieren dann abbrechen).
        if candidates.iter().any(|outcome| outcome.breakdown.total_eur.is_nan()) {
            return Err("The objective of a searched plan is not a number.".to_string());
        }
        let mut ordered: Vec<&Outcome> = candidates.iter().collect();
        ordered.sort_by(|a, b| {
            let (x, y) = (a.breakdown.total_eur, b.breakdown.total_eur);
            x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
        });
        for outcome in &ordered {
            if self.passes_check(outcome)? {
                return Ok(((*outcome).clone(), true));
            }
        }
        let first = ordered.first().ok_or("The search has no start.")?;
        Ok(((*first).clone(), false))
    }
}

/// Zahl der Such-Threads. Ohne Zeitbudget hängt das Ergebnis nicht davon ab, mehr als Kerne lohnen sich also nie. Mit Zeitbudget
/// bestimmt die Zahl, welche Startpläne vor der Frist an die Reihe kommen: dort bleibt es bei einem Thread je Startplan.
fn search_workers(threads: Option<usize>, starts: usize, budget: bool, cores: usize) -> usize {
    let most = if budget { starts } else { starts.min(cores) };
    threads.unwrap_or(most).clamp(1, starts.max(1))
}

/// `planner.devices_of`: Geräte zu ihren Kennungen, jedes nur einmal, sonst ein Fehler.
pub fn devices_of(signature: &Signature, ids: &[String]) -> Result<Vec<DeviceRef>, String> {
    let mut known: BTreeMap<&str, DeviceRef> = BTreeMap::new();
    for (kind, names) in [("battery", &signature.battery_ids), ("vehicle", &signature.vehicle_ids), ("appliance", &signature.appliance_ids)]
    {
        for (index, name) in names.iter().enumerate() {
            known.insert(name, DeviceRef::new(kind, index));
        }
    }
    let mut found: Vec<DeviceRef> = Vec::new();
    for id in ids {
        let device = known.get(id.as_str()).ok_or_else(|| {
            let planned: Vec<&&str> = known.keys().collect();
            format!("Unknown device in changed_devices: {id:?}; planned devices are {planned:?}.")
        })?;
        if !found.contains(device) {
            found.push(device.clone());
        }
    }
    Ok(found)
}

/// Rechenteil von `planner.run_planning`: Zielfunktion, letzter Plan, Suche. Ein Verstoß gegen die
/// erlaubten Werte ist ein Fehler. Die Ausgabeformate (`build_outcome`) gehören nicht zum Port.
pub fn run_planning(
    problem: &PlanningProblem,
    objective_settings: &ObjectiveSettings,
    space: &SearchSpace,
    settings: &SearchSettings,
    signature: &Signature,
    start_epoch_s: f64,
    previous: Option<&WarmStart>,
    changed_devices: &[String],
) -> Result<SearchResult, String> {
    problem.check_supported()?; // vor `Objective::new`, das schon mit den Werten rechnet
    let affected = devices_of(signature, changed_devices)?;
    let objective = Objective::new(problem, Some(objective_settings.clone()))?;
    let mut search = DeviceSearch::prepare(problem, &objective, Some(space.clone()), Some(settings.clone()))?;
    let (allowed, set) = (Some(space), Some(settings));
    let start = shifted_start(problem, signature, start_epoch_s, previous, allowed, set)?;
    let found = search.solve(start.as_ref(), &affected)?;
    if let Some(first) = found.violations.first() {
        return Err(format!(
            "The plan violates the allowed values ({} times), first: {} {}, slot {}: {}.",
            found.violations.len(),
            first.device,
            first.index,
            first.slot,
            first.reason
        ));
    }
    Ok(found)
}

/// Zustand der Suche ab einem Startplan (im Original Felder von `DeviceSearch`).
struct Run<'r> {
    moves: &'r MoveContext<'r>,
    space: &'r SearchSpace,
    plan: Plan,
    sim: SimulationResult,
    breakdown: ObjectiveBreakdown,
    version: u64,
    tried: HashMap<(String, usize, i64), u64>,
    trace: Vec<f64>,
    stats: SearchStats,
    deadline: Option<Instant>,
    order_name: &'r str,
}

impl<'r> Run<'r> {
    fn search_from(
        moves: &'r MoveContext<'r>,
        space: &'r SearchSpace,
        start: &'r Start<'r>,
        deadline: Option<Instant>,
    ) -> Result<Outcome, String> {
        let plan = start.plan.clone();
        let sim = simulate(moves.problem, &plan, 0, None, None)?;
        let breakdown = moves.objective.evaluate(&plan, &sim, None);
        let mut run = Run {
            moves,
            space,
            trace: vec![breakdown.total_eur],
            plan,
            sim,
            breakdown: breakdown.clone(),
            version: 1,
            tried: HashMap::new(),
            stats: SearchStats { full_simulations: 1, ..SearchStats::default() },
            deadline,
            order_name: start.order,
        };
        run.run(start.affected)?;
        if !moves.problem.thermal.is_empty() && run.out_of_time() {
            run.finish_timed_out_heat()?;
        }
        Ok(Outcome { plan: run.plan, sim: run.sim, breakdown: run.breakdown, start: breakdown, trace: run.trace, stats: run.stats })
    }

    /// Bietet einen begrenzten Wärme-Startplan für jede Quelle an, die noch aus ist, wenn der Suche die Zeit ablief.
    fn finish_timed_out_heat(&mut self) -> Result<(), String> {
        let problem = self.moves.problem;
        let limited_import = problem.grid.import_limit_w.is_some();
        for (device, unit) in problem.thermal.iter().enumerate() {
            let Some(thermal) = self.sim.thermal.as_ref() else { continue };
            if self.plan.thermal_heat_w.row(device).iter().any(|&h| h != 0.0) {
                continue;
            }
            let mut available_wh = vec![f64::INFINITY; problem.slots()];
            if limited_import {
                let headroom = import_headroom(problem, &self.sim, false)?;
                for (t, value) in available_wh.iter_mut().enumerate() {
                    *value = (if headroom[t] > 0.0 || headroom[t].is_nan() { headroom[t] } else { 0.0 })
                        + self.sim.grid_export_wh[t]
                        + self.sim.export_curtailed_wh[t];
                }
            }
            let budget: Vec<f64> = (0..problem.slots()).map(|t| thermal.electric_wh[(device, t)] + available_wh[t]).collect();
            let room: Vec<f64> = (1..thermal.temperature_c[device].rows).map(|t| thermal.temperature_c[device][(t, 0)]).collect();
            let heat = thermal_rule_heat(unit, &room, &budget);
            if heat.iter().any(|&h| h != 0.0) {
                let mut candidate = self.plan.clone();
                candidate.thermal_heat_w.row_mut(device).copy_from_slice(&heat);
                self.consider_with(candidate, "thermal", limited_import)?;
            }
        }
        Ok(())
    }

    /// Ereignisphase, dann Durchgänge, bis nichts mehr besser wird.
    fn run(&mut self, affected: &[DeviceRef]) -> Result<(), String> {
        if !affected.is_empty() {
            let clock = Instant::now();
            self.event_phase(affected)?;
            self.add_time("event", clock);
        }
        self.stats.stop = STOP_MAX_PASSES.to_string();
        for _ in 0..self.moves.settings.max_passes {
            if self.out_of_time() {
                self.stats.stop = STOP_TIME.to_string();
                break;
            }
            self.stats.passes += 1;
            let mut changed = self.single_pass()?;
            if !changed {
                changed = self.pair_pass(None)?;
            }
            if !changed {
                let stop = if self.out_of_time() { STOP_TIME } else { STOP_CONVERGED };
                self.stats.stop = stop.to_string();
                break;
            }
        }
        Ok(())
    }

    fn add_time(&mut self, phase: &str, clock: Instant) {
        add(&mut self.stats.seconds, phase, clock.elapsed().as_secs_f64());
    }

    fn out_of_time(&self) -> bool {
        self.deadline.is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// Macht `plan` zum aktuellen Plan (volle Simulation und Zielwert).
    fn adopt(&mut self, plan: Plan) -> Result<(), String> {
        self.sim = simulate(self.moves.problem, &plan, 0, None, None)?;
        self.stats.full_simulations += 1;
        self.breakdown = self.moves.objective.evaluate(&plan, &self.sim, None);
        self.plan = plan;
        self.version += 1;
        self.trace.push(self.breakdown.total_eur);
        Ok(())
    }

    /// Zielwert von `plan` ab `slot`, ausgehend vom aktuellen Zustand.
    fn partial_total(&mut self, plan: &Plan, slot: usize) -> Result<f64, String> {
        let soc: Vec<f64> = (0..self.sim.soc_wh.rows).map(|s| self.sim.soc_wh[(s, slot)]).collect();
        let thermal = self.sim.thermal.as_ref().map(|t| t.state_at(slot)).transpose()?;
        let result = simulate_from(self.moves.problem, plan, slot, Some(&soc), thermal.as_ref(), None)?;
        self.stats.partial_simulations += 1;
        let earlier = columns_before(&self.sim.soc_pct, slot);
        Ok(self.moves.objective.evaluate(plan, &result, Some(&earlier)).total_eur)
    }

    /// Der Wächter: nimmt den Kandidaten nur, wenn der genaue Zielwert sinkt.
    fn consider(&mut self, candidate: Plan, kind: &str) -> Result<bool, String> {
        self.consider_with(candidate, kind, false)
    }

    /// Der Wächter; `preserve_grid_limit`: der Bezug über der Netzgrenze darf in keinem Slot wachsen (Wärme-Startplan).
    fn consider_with(&mut self, candidate: Plan, kind: &str, preserve_grid_limit: bool) -> Result<bool, String> {
        let clock = Instant::now();
        let eps = self.moves.settings.min_improvement_eur;
        let mut accepted = false;
        if let Some(first) = first_changed_slot(&self.plan, &candidate) {
            let mut promising = true;
            if first > 0 {
                let candidate_total = self.partial_total(&candidate, first)?;
                let current = self.plan.clone();
                promising = candidate_total < self.partial_total(&current, first)? - eps;
            }
            if promising {
                let result = simulate(self.moves.problem, &candidate, 0, None, None)?;
                self.stats.full_simulations += 1;
                let grows = preserve_grid_limit
                    && result.import_excess_wh.iter().zip(&self.sim.import_excess_wh).any(|(new, old)| *new > *old + 1e-6);
                let breakdown = self.moves.objective.evaluate(&candidate, &result, None);
                if grows {
                    // Wie im Original: weder angenommen noch als Überschuss gezählt.
                } else if breakdown.total_eur < self.breakdown.total_eur - eps {
                    self.trace.push(breakdown.total_eur);
                    (self.plan, self.sim, self.breakdown) = (candidate, result, breakdown);
                    self.version += 1;
                    accepted = true;
                } else {
                    let excess = breakdown.total_eur - self.breakdown.total_eur;
                    add(&mut self.stats.excess_eur, kind, excess);
                    let entry = self.stats.excess_max_eur.entry(kind.to_string()).or_insert(excess);
                    if excess > *entry {
                        *entry = excess;
                    }
                }
            } else {
                add(&mut self.stats.pruned, kind, 1);
            }
            let table = if accepted { &mut self.stats.accepted } else { &mut self.stats.rejected };
            add(table, kind, 1);
        } else {
            add(&mut self.stats.unchanged, kind, 1);
        }
        self.add_time("guard", clock);
        Ok(accepted)
    }

    fn storage_of(&self, device: &DeviceRef) -> usize {
        if device.kind == "battery" { device.index } else { self.moves.batteries + device.index }
    }

    /// Plant ein Gerät neu; liefert, ob sich der Plan geändert hat.
    fn device_move(&mut self, device: &DeviceRef) -> Result<bool, String> {
        let key = (device.kind.clone(), device.index, -1);
        if self.tried.get(&key) == Some(&self.version) {
            return Ok(false);
        }
        let clock = Instant::now();
        let before = self.version;
        match device.kind.as_str() {
            "appliance" => {
                self.appliance_move(device.index)?;
                self.add_time("appliance", clock);
            }
            "battery" | "vehicle" => {
                let storage = self.storage_of(device);
                let candidate = self.moves.plan_single(&self.plan, &self.sim, storage)?;
                self.add_time(&device.kind, clock);
                if let Some(candidate) = candidate {
                    self.consider(candidate, &device.kind)?;
                }
                if device.kind == "vehicle" && self.moves.settings.vehicle_frozen_view && self.moves.batteries > 0 {
                    self.vehicle_frozen_move(device)?;
                }
            }
            "thermal" => {
                let remaining = self.deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()).as_secs_f64());
                let (candidate, clipped) = self.moves.plan_thermal(&self.plan, &self.sim, device.index, remaining)?;
                self.stats.clipped_slots += clipped;
                self.add_time("thermal", clock);
                if let Some(candidate) = candidate {
                    // Ein abgelehnter Wärmeplan lässt den gehaltenen Plan stehen.
                    self.consider(candidate, "thermal")?;
                } else if self.moves.problem.thermal[device.index].heat_limit_w().iter().any(|&t| t != 0.0) {
                    add(&mut self.stats.unchanged, "thermal_failed", 1);
                    self.stats.failed_heat_sources.insert(device.index);
                }
            }
            other => {
                return Err(format!("Unbekannter Gerätetyp {other:?}."));
            }
        }
        let changed = self.version != before;
        if !changed {
            self.tried.insert(key, self.version);
        }
        Ok(changed)
    }

    /// Plant ein E-Auto so, als würden die Akkus nicht entladen, und legt es dem Wächter vor.
    fn vehicle_frozen_move(&mut self, device: &DeviceRef) -> Result<(), String> {
        let clock = Instant::now();
        let mut frozen = self.plan.clone();
        frozen.battery_discharge_limit.data.fill(0.0);
        let frozen_sim = simulate(self.moves.problem, &frozen, 0, None, None)?;
        self.stats.full_simulations += 1;
        let candidate = self.moves.plan_single(&frozen, &frozen_sim, self.storage_of(device))?;
        self.add_time("vehicle", clock);
        let Some(candidate) = candidate else { return Ok(()) };
        let mut merged = self.plan.clone();
        merged.vehicle_charge.row_mut(device.index).copy_from_slice(candidate.vehicle_charge.row(device.index));
        self.consider(merged, "vehicle_frozen")?;
        Ok(())
    }

    fn appliance_move(&mut self, index: usize) -> Result<(), String> {
        let space = self.space;
        let schedule = &space.appliances[index];
        let cycles = self.moves.problem.appliance_cycles[index];
        let limit = self.moves.settings.appliance_joint_limit;
        if appliances::joint_size(schedule, cycles) <= limit {
            self.try_rows(index, &appliances::joint_rows(schedule, cycles))?;
            return Ok(());
        }
        for _ in 0..2 {
            let mut moved = false;
            for cycle in 0..cycles {
                let current = &self.plan.appliance_starts.row(index)[..cycles];
                let rows = appliances::cycle_rows(schedule, current, cycle);
                moved |= self.try_rows(index, &rows)?;
            }
            if !moved {
                break;
            }
        }
        Ok(())
    }

    /// Bewertet Startzeilen eines Geräts als Stapel und nimmt die beste, wenn sie besser ist.
    fn try_rows(&mut self, index: usize, rows: &[Vec<i64>]) -> Result<bool, String> {
        if rows.is_empty() {
            return Ok(false);
        }
        let cycles = self.moves.problem.appliance_cycles[index];
        let mut plans = vec![self.plan.clone()];
        for row in rows {
            let mut candidate = self.plan.clone();
            candidate.appliance_starts.row_mut(index)[..cycles].copy_from_slice(row);
            plans.push(candidate);
        }
        let clock = Instant::now();
        let totals = self.moves.objective.evaluate_batch(&plans)?.total_eur;
        self.stats.full_simulations += plans.len();
        // np.argmin: erster Treffer, ein NaN gewinnt.
        let mut best = 1;
        for i in 2..totals.len() {
            if totals[best].is_nan() {
                break;
            }
            if totals[i] < totals[best] || totals[i].is_nan() {
                best = i;
            }
        }
        let accepted = totals[best] < totals[0] - self.moves.settings.min_improvement_eur;
        if accepted {
            self.adopt(plans.swap_remove(best))?;
        }
        let table = if accepted { &mut self.stats.accepted } else { &mut self.stats.rejected };
        add(table, "appliance", 1);
        self.add_time("guard", clock);
        Ok(accepted)
    }

    /// Plant zwei Speicher gemeinsam neu, solange es sich lohnt (höchstens dreimal).
    fn pair_move(&mut self, kind: &str, first: &DeviceRef, second: &DeviceRef) -> Result<bool, String> {
        let (a, b) = (self.storage_of(first), self.storage_of(second));
        let key = (kind.to_string(), a, b as i64);
        if self.tried.get(&key) == Some(&self.version) {
            return Ok(false);
        }
        let mut changed = false;
        for _ in 0..3 {
            if self.out_of_time() {
                break;
            }
            let clock = Instant::now();
            let candidate = self.moves.plan_pair(&self.plan, &self.sim, a, b)?;
            self.add_time("pair", clock);
            let Some(candidate) = candidate else { break };
            if !self.consider(candidate, &format!("pair_{kind}"))? {
                break;
            }
            changed = true;
        }
        if !changed {
            self.tried.insert(key, self.version);
        }
        Ok(changed)
    }

    /// Akkus nach Größe (absteigend), bei Gleichstand nach Index.
    fn batteries_by_size(&self) -> Vec<DeviceRef> {
        let batteries = &self.moves.problem.batteries;
        let mut order: Vec<usize> = (0..batteries.len()).collect();
        order.sort_by(|&a, &b| {
            let (x, y) = (batteries[a].capacity_wh, batteries[b].capacity_wh);
            y.partial_cmp(&x).unwrap_or_else(|| y.total_cmp(&x)).then(a.cmp(&b))
        });
        order.into_iter().map(|b| DeviceRef::new("battery", b)).collect()
    }

    /// Geräte in der Reihenfolge dieses Starts; Haushaltsgeräte immer zuletzt.
    fn order(&self) -> Vec<DeviceRef> {
        let problem = self.moves.problem;
        let available = &problem.kernel_arrays().storage_available;
        let departure = |vehicle: usize| {
            let row = available.row(self.moves.batteries + vehicle);
            row.iter().rposition(|&a| a > 0.0).map_or(-1, |slot| slot as i64)
        };
        let mut order: Vec<usize> = (0..problem.vehicles.len()).collect();
        order.sort_by_key(|&v| (departure(v), v));
        let vehicles = order.into_iter().map(|v| DeviceRef::new("vehicle", v));
        let sizes = self.batteries_by_size().into_iter();
        let heat = || (0..problem.thermal.len()).map(|t| DeviceRef::new("thermal", t));
        let position = self.moves.settings.thermal_order.as_str();
        let mut refs: Vec<DeviceRef> = Vec::new();
        if position == "first" || position == "firstlast" {
            refs.extend(heat());
        }
        if self.order_name == "batteries_first" {
            refs.extend(sizes.chain(vehicles));
        } else {
            refs.extend(vehicles.chain(sizes));
        }
        if position == "last" || position == "firstlast" {
            refs.extend(heat());
        }
        refs.extend((0..problem.appliances.len()).map(|a| DeviceRef::new("appliance", a)));
        refs
    }

    fn single_pass(&mut self) -> Result<bool, String> {
        let mut changed = false;
        for device in self.order() {
            if self.out_of_time() {
                break;
            }
            changed |= self.device_move(&device)?;
        }
        Ok(changed)
    }

    fn pairs(&self) -> Vec<(&'static str, DeviceRef, DeviceRef)> {
        fn combinations(kind: &'static str, list: &[DeviceRef]) -> Vec<(&'static str, DeviceRef, DeviceRef)> {
            let mut out = Vec::new();
            for (i, a) in list.iter().enumerate() {
                for b in &list[i + 1..] {
                    out.push((kind, a.clone(), b.clone()));
                }
            }
            out
        }
        let has = |kind: &str| self.moves.settings.pair_moves.iter().any(|k| k == kind);
        let vehicles: Vec<DeviceRef> = (0..self.moves.problem.vehicles.len()).map(|v| DeviceRef::new("vehicle", v)).collect();
        let batteries = self.batteries_by_size();
        let mut pairs = Vec::new();
        if has("ee") {
            pairs.extend(combinations("ee", &vehicles));
        }
        if has("eb") {
            for v in &vehicles {
                for b in &batteries {
                    pairs.push(("eb", v.clone(), b.clone()));
                }
            }
        }
        if has("bb") {
            pairs.extend(combinations("bb", &batteries));
        }
        pairs
    }

    fn pair_pass(&mut self, only: Option<&[DeviceRef]>) -> Result<bool, String> {
        let mut changed = false;
        for (kind, first, second) in self.pairs() {
            if only.is_some_and(|only| !only.contains(&first) && !only.contains(&second)) {
                continue;
            }
            if self.out_of_time() {
                break;
            }
            changed |= self.pair_move(kind, &first, &second)?;
        }
        Ok(changed)
    }

    /// Plant zuerst die Geräte eines Ereignisses, dann ihre Paarzüge.
    fn event_phase(&mut self, affected: &[DeviceRef]) -> Result<(), String> {
        for device in affected {
            if self.out_of_time() {
                return Ok(());
            }
            self.device_move(device)?;
        }
        self.pair_pass(Some(affected))?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;

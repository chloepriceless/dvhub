//! Gestrecktes Laden unter einer festen Einspeisegrenze (Zusatz, gibt es in Python-OHMRAKEL nicht).
//!
//! Die Suche kennt PV-Laden nur an/aus; „an“ füllt den Akku morgens, mittags wird dann abgeregelt. Dieser Schritt läuft
//! nach der Suche über den fertigen Plan und streckt je PV-Tag das Laden: Der Akku nimmt das Größere aus dem Überlauf
//! (Überschuss über der Grenze) und der Leistung, die er braucht, um voll zu werden. Bis zum Umschaltslot ist diese
//! Leistung 0, danach eine feste Stufe ([`LEVELS`]).
//!
//! Je Stufe gilt der späteste Umschaltslot, bei dem der Akku auch mit der vorsichtigen PV-Prognose (Prognose mal
//! `cautious_factor`) am Ende des PV-Überschusses so voll ist wie beim sofortigen Laden. Reicht sie dafür nicht, bleibt
//! der Tag, wie er war. Unter den Stufen entscheidet die Zielfunktion mit der echten Prognose; ohne Gewinn bleibt der
//! Tag ebenfalls unverändert. Tage ohne Abregelung werden nicht angefasst.
//!
//! Platz schaffen ([`Room`], nur mit eigener Freigabe): Reicht der freie Platz nicht für den Überlauf des Tages, speist
//! der Akku davor ein, so spät wie möglich und nur in die Lücke unter der Grenze. Wie viel, entscheidet die Zielfunktion
//! (Wirkungsgrad und Akkukosten zählen mit); die Regel mit der vorsichtigen Prognose gilt weiter, und der Netzbezug darf
//! dort nicht wachsen. Die Reserve (`discharge_floor_pct`) und der Mindestladestand begrenzen das Entladen im Kern.
use crate::kernel::core::{EXPORT_FOR_ROOM, PV_CHARGE_OVERFLOW};
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::{SimulationResult, simulate};
use crate::objective::{Objective, ObjectiveBreakdown};
use crate::search::actions::held_slots;

/// Unter dieser Abregelung je Tag lohnt kein Fenster [Wh].
const MIN_CURTAILED_WH: f64 = 10.0;
/// Erlaubter Abstand zum Ladestand des sofortigen Ladens (Anteil der Kapazität).
const SOC_TOLERANCE: f64 = 1e-3;
/// PV-Pausen bis zu dieser Länge gehören zum selben PV-Tag [h].
const MAX_GAP_H: f64 = 3.0;
/// Mindestleistungen nach dem Umschaltslot, Anteil der Nennladeleistung.
const LEVELS: [f64; 6] = [1.0, 0.5, 0.35, 0.25, 0.15, 0.1];
/// So viel muss eine kleinere Stufe bringen [EUR]: Mit der größeren ist der Akku nach dem Umschalten früher voll.
const LEVEL_GAIN_EUR: f64 = 0.005;

/// Abschlag der vorsichtigen Prognose. 0,5: Auch mit der halben PV wird der Akku so voll wie beim sofortigen Laden. In
/// der Rechnung über sieben Anlagengrößen (`tests/stretch.rs`) kostet das gegenüber 0,7 keine Abregelung mehr.
pub const CAUTIOUS_FACTOR: f64 = 0.5;

/// Schritte der eingespeisten Energie, Anteil der Kapazität.
const ROOM_STEP: f64 = 0.05;
/// Rundung beim Vergleich des Netzbezugs [Wh].
const IMPORT_TOLERANCE_WH: f64 = 10.0;

/// Freigabe, aus dem Akku bei fester Vergütung einzuspeisen, um Platz für den Überlauf zu schaffen.
#[derive(Clone, Debug)]
pub struct Room {
    /// Erlaubte Einspeisestufen je Akku (`grid_export_rates`), leer = dieser Akku nicht.
    pub export_levels: Vec<Vec<f64>>,
}

/// Ein Plan mit mindestens einem Fenster.
#[derive(Clone, Debug)]
pub struct Stretched {
    pub plan: Plan,
    pub objective: ObjectiveBreakdown,
    /// Ladestand zu Beginn jedes Slots mit der vorsichtigen Prognose [%], Form `(Akkus, Slots)`.
    pub cautious_soc_pct: crate::arr::Arr2<f64>,
    /// PV-Leistung der vorsichtigen Prognose je Slot [W].
    pub cautious_pv_w: Vec<f64>,
}

/// Zusammenhängende Slots mit PV-Erzeugung (`start..end`).
fn pv_days(problem: &PlanningProblem) -> Vec<(usize, usize)> {
    let gap = (MAX_GAP_H / problem.slot_duration_h).ceil() as usize;
    let mut days: Vec<(usize, usize)> = Vec::new();
    for slot in (0..problem.slots()).filter(|&t| problem.pv_wh[t] > 0.0) {
        match days.last_mut() {
            Some(day) if slot - day.1 <= gap => day.1 = slot + 1,
            _ => days.push((slot, slot + 1)),
        }
    }
    days
}

/// Der Plan mit gestrecktem Laden in `start..end`: bis `switch` nur Überlauf, danach mindestens `level`. Nur wo die
/// Akkus sonst normal aus PV laden dürften; Slots ohne Vergütung (§ 51 EEG) laden weiter normal, dort ist Einspeisen
/// nichts wert.
fn stretched(problem: &PlanningProblem, plan: &Plan, start: usize, switch: usize, end: usize, level: f64) -> Plan {
    let mut out = plan.clone();
    for battery in 0..problem.batteries.len() {
        for slot in start.max(held_slots(problem, battery))..end {
            let at = (battery, slot);
            if plan.battery_pv_charge[at] == 1.0
                && plan.battery_grid_charge[at] == 0.0
                && plan.battery_export[at] == 0.0
                && problem.feed_in_tariff_per_wh[slot] > 0.0
            {
                let least = if slot < switch { 0.0 } else { level };
                out.battery_pv_charge[at] = if least >= 1.0 { 1.0 } else { PV_CHARGE_OVERFLOW + least };
            }
        }
    }
    out
}

fn battery_wh(problem: &PlanningProblem, result: &SimulationResult, slot: usize) -> f64 {
    (0..problem.batteries.len()).map(|b| if slot < problem.slots() { result.soc_wh[(b, slot)] } else { result.final_soc_wh[b] }).sum()
}

/// Ein bewerteter Plan mit seinen Läufen: echte und vorsichtige Prognose.
struct State {
    plan: Plan,
    sim: SimulationResult,
    value: ObjectiveBreakdown,
    low: SimulationResult,
}

struct Stretch<'a> {
    problem: &'a PlanningProblem,
    cautious: &'a PlanningProblem,
    objective: &'a Objective,
}

impl Stretch<'_> {
    fn state(&self, plan: Plan) -> Result<State, String> {
        let sim = simulate(self.problem, &plan, 0, None, None)?;
        let value = self.objective.evaluate(&plan, &sim, None);
        let low = simulate(self.cautious, &plan, 0, None, None)?;
        Ok(State { plan, sim, value, low })
    }

    /// Bestes gestrecktes Laden in `start..end` auf `base`. Verglichen wird mit `old`, dem Plan vor diesem Tag: Am Slot
    /// `full` muss der Akku mit der vorsichtigen Prognose wieder so voll sein.
    fn charge_window(&self, base: &Plan, old: &State, start: usize, end: usize, full: usize) -> Result<Option<State>, String> {
        let capacity: f64 = self.problem.batteries.iter().map(|b| b.capacity_wh).sum();
        let wanted = battery_wh(self.problem, &old.low, full) - SOC_TOLERANCE * capacity;
        let mut found: Option<State> = None;
        for level in LEVELS {
            let fills = |switch: usize| -> Result<bool, String> {
                let trial = simulate(self.cautious, &stretched(self.problem, base, start, switch, end, level), 0, None, None)?;
                Ok(battery_wh(self.problem, &trial, full) >= wanted)
            };
            // Je später umgeschaltet wird, desto leerer ist der Akku am Ende: letzter Slot, der noch reicht.
            let (mut low, mut high) = (start, full + 1);
            while low < high {
                let middle = low.midpoint(high);
                if fills(middle)? { low = middle + 1 } else { high = middle }
            }
            if low == start {
                continue;
            }
            let new = self.state(stretched(self.problem, base, start, low - 1, end, level))?;
            let need = found.as_ref().map_or(old.value.total_eur, |f| f.value.total_eur - LEVEL_GAIN_EUR);
            // Mit der vorsichtigen Prognose darf es höchstens so viel kosten, wie es mit der echten bringt.
            let gain = old.value.total_eur - new.value.total_eur;
            if new.value.total_eur < need && new.low.total_balance_eur - old.low.total_balance_eur <= gain {
                found = Some(new);
            }
        }
        Ok(found)
    }

    /// `plan` mit Einspeisung aus den Akkus, zusammen höchstens `energy_wh`, rückwärts ab `until` bis `from`.
    fn with_export(&self, plan: &Plan, room: &Room, from: usize, until: usize, energy_wh: f64) -> Plan {
        let (problem, mut out, mut left) = (self.problem, plan.clone(), energy_wh);
        let hours = problem.slot_duration_h;
        let limit_wh = problem.grid.export_limit_w.unwrap_or(0.0) * hours;
        for slot in (from..until).rev() {
            let mut gap = limit_wh - (problem.pv_wh[slot] - problem.load_wh[slot]).max(0.0);
            for (battery, unit) in problem.batteries.iter().enumerate() {
                let at = (battery, slot);
                let free = slot >= held_slots(problem, battery)
                    && plan.battery_grid_charge[at] == 0.0
                    && plan.battery_export[at] == 0.0
                    && plan.battery_discharge_limit[at] > 0.0
                    && problem.feed_in_tariff_per_wh[slot] > 0.0;
                let rated = unit.max_discharge_power_w * hours;
                let levels = room.export_levels.get(battery).map_or(&[][..], Vec::as_slice);
                // Größte Stufe, die hineinpasst, sonst die kleinste; über der Grenze kürzt der Kern.
                let wanted = left.min(gap);
                let fits = levels.iter().copied().filter(|l| l * rated <= wanted).reduce(f64::max);
                let level = fits.or_else(|| levels.iter().copied().reduce(f64::min)).unwrap_or(0.0);
                if free && wanted > 0.0 && level > 0.0 {
                    let fed = (level * rated).min(gap);
                    left -= fed;
                    gap -= fed;
                    out.battery_export[at] = EXPORT_FOR_ROOM + level;
                    out.battery_pv_charge[at] = 0.0;
                    out.battery_discharge_limit[at] = 1.0;
                }
            }
        }
        out
    }
}

/// Legt die Fenster in `plan`; `None`, wenn keines hilft oder die Aufgabe nicht passt (keine Einspeisegrenze,
/// Direktvermarktung, kein Akku). `room`: Akkus dürfen davor Platz schaffen.
pub fn stretch_pv_charge(
    problem: &PlanningProblem,
    objective: &Objective,
    plan: &Plan,
    cautious_factor: f64,
    room: Option<&Room>,
) -> Result<Option<Stretched>, String> {
    let Some(limit_w) = problem.grid.export_limit_w.filter(|_| !problem.direct_marketing && !problem.batteries.is_empty()) else {
        return Ok(None);
    };
    let limit_wh = limit_w * problem.slot_duration_h;
    let mut cautious = problem.clone();
    for pv in &mut cautious.pv_wh {
        *pv *= cautious_factor;
    }
    let cautious = cautious.validated()?;
    let stretch = Stretch { problem, cautious: &cautious, objective };
    let mut best = stretch.state(plan.clone())?;
    let mut changed = false;
    // Ab hier darf für den nächsten Tag eingespeist werden: nach dem Ende des vorigen PV-Tages, damit dessen
    // Ladegarantie nicht verloren geht.
    let mut from = 0;
    for (start, end) in pv_days(problem) {
        let over = |t: &usize| problem.pv_wh[*t] - problem.load_wh[*t] > limit_wh;
        let first_over = (start..end).find(over);
        // Abregelung an der Einspeisegrenze und PV, die weder lädt noch durch die Wechselrichter passt.
        let curtailed: f64 = (start..end).map(|t| best.sim.export_curtailed_wh[t] + best.sim.inverter_curtailed_wh[t]).sum();
        // Ende des Überschusses mit der vorsichtigen Prognose: ab da entlädt der Akku.
        let last = (start..end).rev().find(|&t| cautious.pv_wh[t] > best.low.load_wh[t]);
        if let (true, Some(last)) = (curtailed >= MIN_CURTAILED_WH, last) {
            let mut found = stretch.charge_window(&best.plan, &best, start, end, last + 1)?;
            if let (Some(room), Some(until)) = (room, first_over) {
                let capacity: f64 = problem.batteries.iter().map(|b| b.capacity_wh).sum();
                let import = |s: &SimulationResult| s.grid_import_wh.iter().sum::<f64>();
                let allowed = import(&best.low).max(found.as_ref().map_or(0.0, |f| import(&f.low))) + IMPORT_TOLERANCE_WH;
                let mut step = 1.0;
                while step * ROOM_STEP <= 1.0 {
                    let base = stretch.with_export(&best.plan, room, from, until, step * ROOM_STEP * capacity);
                    if let Some(new) = stretch.charge_window(&base, &best, start, end, last + 1)?
                        && import(&new.low) <= allowed
                        && new.value.total_eur < found.as_ref().map_or(best.value.total_eur, |f| f.value.total_eur) - LEVEL_GAIN_EUR
                    {
                        found = Some(new);
                    }
                    step += 1.0;
                }
            }
            if let Some(f) = found {
                best = f;
                changed = true;
            }
        }
        from = end;
    }
    let scale = crate::search::actions::slot_scale(problem);
    let cautious_pv_w = cautious.pv_wh.iter().zip(&scale).map(|(wh, part)| wh / (problem.slot_duration_h * part)).collect();
    Ok(changed.then_some(Stretched { plan: best.plan, objective: best.value, cautious_soc_pct: best.low.soc_pct, cautious_pv_w }))
}

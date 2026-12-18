//! Gleichmäßiges Netzladen bei fast gleichen Preisen (Zusatz DVhub, gibt es in Python-OHMRAKEL nicht).
//!
//! Der Kern rechnet den Lade-Wirkungsgrad unabhängig von der Leistung. Liegen die Preise der Viertelstunden nur Zehntel-Cent
//! auseinander, ist Volllast in der billigsten Viertelstunde rechnerisch immer etwas günstiger als gleichmäßiges Laden;
//! der Plan springt dann zwischen voller Leistung und 0, und mit jeder neuen Prognose wandern die Volllast-Slots.
//!
//! Dieser Schritt läuft wie das gestreckte Laden ([`crate::search::stretch`]) nach der Suche über den fertigen Plan. Je Akku
//! sucht er zusammenhängende Netzladeblöcke, in denen die Preise aller beteiligten Slots höchstens `threshold` auseinander
//! liegen, nimmt benachbarte gehaltene Slots mit (gleiche Bedingung) und verteilt dort dieselbe Energie gleichmäßig: alle
//! Slots auf derselben erlaubten Ladestufe, die billigsten eine Stufe höher, bis der Ladestand am Ende des Blocks wieder
//! erreicht ist. Unter einer Bezugsgrenze bekommt ein Slot höchstens die Stufe, die noch darunter passt.
//!
//! Angenommen wird ein Block nur, wenn die echte Simulation zeigt: im Block ändert sich außer dem Netzladen nichts (Bezug
//! wächst genau um das Netzladen, Einspeisung, Entladen und PV-Laden gleich), danach lädt kein Slot mehr aus dem Netz, lädt
//! keiner weniger aus PV, und Einspeisung und Abregelung wachsen nicht; kein Slot überschreitet die Bezugsgrenze mehr als
//! vorher, keine Strafe (Reserve, Vollladung, E-Auto, Wärme, Bezugsgrenze) wächst, und sowohl die Zielfunktion als auch die
//! echten Bezugskosten werden höchstens um `threshold` × geladene Energie schlechter. Nach dem ersten Ladeslot eines Blocks
//! bleibt keiner auf 0 (DVhub setzt Halten ohne `eosGridHoldEnabled` nicht um). Je Lauf rechnet der Schritt höchstens
//! [`MAX_SIMULATIONS`] Simulationen, sonst bleibt der Plan. Sonst wird der Block kleiner versucht und am Ende so gelassen.
//! Entladen, Einspeisen, PV-Laden, E-Autos und Wärme fasst der Schritt nicht an; Slots mit PV-Laden gehören nie zu einem Block.
//! Nur wo es keine PV gibt, darf ein Slot mit abgeschaltetem PV-Laden dazukommen; lädt er dann aus dem Netz, wird das
//! PV-Laden dort eingeschaltet, wie es der Kern für Netzladen verlangt.
use std::cell::Cell;

use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::{SimulationResult, simulate};
use crate::objective::{Objective, ObjectiveBreakdown};
use crate::search::actions::{ac_charge_possible, held_slots, planned_levels, slot_scale};
use crate::search::checks::check_plan;
use crate::search::discharge_allowed::{fixed_reserve_holds, reserve_discharge_allowed};
use crate::search::settings::{SearchSettings, SearchSpace};

/// So weit darf der Ladestand am Blockende unter dem vorigen liegen [Wh].
const SOC_TOLERANCE_WH: f64 = 1.0;
/// Rundung beim Vergleich der Energieflüsse eines Slots [Wh].
const FLOW_TOLERANCE_WH: f64 = 1.0;
/// Rundung beim Vergleich der Preisspanne mit der Schwelle [EUR/Wh] (1e-7 ct/kWh): 30,5 − 30,0 ct liegt in 0,5 ct.
const PRICE_TOLERANCE: f64 = 1e-12;
/// Rundung beim Vergleich der Strafen [EUR].
const PENALTY_TOLERANCE_EUR: f64 = 1e-6;
/// Höchstens so viele Blockgrößen je Block (der Kern allein kommt immer dazu).
const MAX_TRIES: usize = 12;
/// Höchstens so viele Simulationen je Lauf; darüber bleibt der Plan unverändert.
pub const MAX_SIMULATIONS: usize = 1000;
/// Fehlertext, wenn `MAX_SIMULATIONS` erreicht ist (wird zu „Plan unverändert“).
const BUDGET: &str = "equalize: Rechenbudget erschöpft";

/// Ein geglätteter Plan.
#[derive(Clone, Debug)]
pub struct Equalized {
    pub plan: Plan,
    pub objective: ObjectiveBreakdown,
}

/// Ein bewerteter Plan.
struct State {
    plan: Plan,
    sim: SimulationResult,
    value: ObjectiveBreakdown,
}

struct Equalize<'a> {
    problem: &'a PlanningProblem,
    objective: &'a Objective,
    /// Schwelle [EUR/Wh].
    threshold: f64,
    scale: Vec<f64>,
    /// Mindestbezug eines Slots mit Netzladen [W]: darunter setzt die Ausführung keine Laderegel.
    min_grid_import_w: f64,
    /// Bisher gerechnete Simulationen.
    simulations: Cell<usize>,
    /// Für die Haltemarken der weichen Reserve; ohne werden nur die der festen verglichen.
    search: Option<&'a SearchSettings>,
    /// Nur Slots davor gehören zu Blöcken: dahinter rechnet der Plan mit geschätzten Preisen, die DVhub nicht ausführt.
    until: usize,
}

/// Netzladeblöcke eines Akkus: `(Kern, Grenzen)`, je Block der Bereich der geladenen Slots und der Bereich, bis zu dem er
/// wachsen darf (beides inklusive).
type Block = ((usize, usize), (usize, usize));

impl Equalize<'_> {
    fn simulate(&self, plan: &Plan) -> Result<SimulationResult, String> {
        if self.simulations.get() >= MAX_SIMULATIONS {
            return Err(BUDGET.to_string());
        }
        self.simulations.set(self.simulations.get() + 1);
        simulate(self.problem, plan, 0, None, None)
    }

    fn state(&self, plan: Plan) -> Result<State, String> {
        let sim = self.simulate(&plan)?;
        let value = self.objective.evaluate(&plan, &sim, None);
        Ok(State { plan, sim, value })
    }

    fn price(&self, slot: usize) -> f64 {
        self.problem.import_price_per_wh[slot]
    }

    /// Preisspanne über `from..=to`.
    fn spread(&self, from: usize, to: usize) -> f64 {
        let prices = (from..=to).map(|t| self.price(t));
        let (low, high) = prices.fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), p| (l.min(p), h.max(p)));
        high - low - PRICE_TOLERANCE
    }

    /// Darf der Slot zu einem Block gehören? Gehalten (kein Entladen, kein Export) und ohne PV-Laden; PV-Laden normal an
    /// oder aus, wo es keine PV gibt (mit Netzladen muss es an sein, siehe [`check_plan`]).
    fn eligible(&self, state: &State, battery: usize, slot: usize) -> bool {
        let at = (battery, slot);
        let pv = state.plan.battery_pv_charge[at];
        slot >= held_slots(self.problem, battery)
            && slot < self.until
            && self.price(slot).is_finite()
            && state.plan.battery_export[at] == 0.0
            && state.plan.battery_discharge_limit[at] == 0.0
            && ((pv - 1.0).abs() <= 1e-9 || (pv == 0.0 && self.problem.pv_wh[slot] <= 0.0))
            && state.sim.battery_pv_charge_wh[at] <= 1e-6
    }

    fn blocks(&self, state: &State, battery: usize) -> Vec<Block> {
        let slots = self.problem.slots();
        let grid = |t: usize| state.plan.battery_grid_charge[(battery, t)];
        let mut out: Vec<Block> = Vec::new();
        let mut slot = 0;
        while slot < slots {
            if !self.eligible(state, battery, slot) {
                slot += 1;
                continue;
            }
            let run_start = slot;
            while slot < slots && self.eligible(state, battery, slot) {
                slot += 1;
            }
            let run_end = slot - 1;
            // Geladene Slots zu Kernen zusammenfassen, solange die Spanne passt.
            let mut cores: Vec<(usize, usize)> = Vec::new();
            for t in (run_start..=run_end).filter(|&t| grid(t) > 0.0) {
                match cores.last_mut() {
                    Some(core) if self.spread(core.0, t) <= self.threshold => core.1 = t,
                    _ => cores.push((t, t)),
                }
            }
            // Jeder Kern darf bis an den vorigen Block und den nächsten Kern wachsen.
            let mut left_limit = run_start;
            for (i, &(first, last)) in cores.iter().enumerate() {
                let right_limit = cores.get(i + 1).map_or(run_end, |next| next.0 - 1);
                let (mut from, mut to) = (first, last);
                loop {
                    let mut grown = false;
                    if from > left_limit && self.spread(from - 1, to) <= self.threshold {
                        from -= 1;
                        grown = true;
                    }
                    if to < right_limit && self.spread(from, to + 1) <= self.threshold {
                        to += 1;
                        grown = true;
                    }
                    if !grown {
                        break;
                    }
                }
                out.push(((first, last), (from, to)));
                left_limit = to + 1;
            }
        }
        out
    }

    /// Ladestand des Akkus an der Grenze `boundary` (0 … Slots).
    fn soc_at(&self, sim: &SimulationResult, battery: usize, boundary: usize) -> f64 {
        if boundary < self.problem.slots() { sim.soc_wh[(battery, boundary)] } else { sim.final_soc_wh[battery] }
    }

    /// Gleichmäßiges Laden in `from..=to` auf `state`, wenn es alle Bedingungen erfüllt.
    fn try_window(&self, state: &State, battery: usize, levels: &[f64], from: usize, to: usize) -> Result<Option<State>, String> {
        let (problem, unit) = (self.problem, &self.problem.batteries[battery]);
        let window: Vec<usize> = (from..=to).collect();
        let n = window.len();
        let grid = |plan: &Plan, t: usize| plan.battery_grid_charge[(battery, t)];
        let old_max = window.iter().map(|&t| grid(&state.plan, t)).fold(0.0, f64::max);
        let old_min = window.iter().map(|&t| grid(&state.plan, t)).fold(f64::INFINITY, f64::min);
        if n < 2 || old_max <= 0.0 || old_max - old_min <= 1e-9 {
            return Ok(None);
        }
        let hours = problem.slot_duration_h;
        // Höchste Stufe je Slot, deren Ladeleistung noch unter die Bezugsgrenze passt.
        // Über der Preisgrenze der weichen Reserve (`drop_losing_charge`) lädt ein Slot nicht mehr als vorher.
        let ceiling =
            self.objective.soft_reserve(battery).and_then(|r| r.max_charge_price_eur_per_kwh).map_or(f64::INFINITY, |price| price / 1000.0);
        let cap: Vec<usize> = window
            .iter()
            .map(|&t| {
                let mut top = levels.len() - 1;
                if let Some(limit_w) = problem.grid.import_limit_w {
                    let rest = state.sim.grid_import_wh[t] - state.sim.battery_grid_charge_ac_wh[(battery, t)];
                    let room = limit_w * hours * self.scale[t] - rest;
                    top = levels.iter().rposition(|l| l * unit.max_charge_power_w * hours * self.scale[t] <= room + 1e-6).unwrap_or(0);
                }
                if self.price(t) > ceiling {
                    let old = grid(&state.plan, t);
                    top = top.min(levels.iter().rposition(|l| *l <= old + 1e-9).unwrap_or(0));
                }
                top
            })
            .collect();
        // Die billigsten Slots bekommen zuerst die höhere Stufe.
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| self.price(window[a]).total_cmp(&self.price(window[b])).then(a.cmp(&b)));
        let mut rank = vec![0; n];
        for (position, &i) in order.iter().enumerate() {
            rank[i] = position;
        }
        let candidate = |m: usize| -> Plan {
            let (base, raised) = (m / n, m % n);
            let mut plan = state.plan.clone();
            let mut charging = false;
            for (i, &t) in window.iter().enumerate() {
                let mut index = (if rank[i] < raised { base + 1 } else { base }).min(cap[i]);
                // Ein Slot, der lud, lädt weiter, und nach dem ersten Ladeslot bleibt keiner auf 0: Halten setzt DVhub ohne
                // `eosGridHoldEnabled` nicht um, dort entlüde der Akku sich fürs Haus.
                if grid(&state.plan, t) > 0.0 || charging {
                    index = index.max(1).min(cap[i].max(index));
                }
                charging |= index > 0;
                plan.battery_grid_charge[(battery, t)] = levels[index];
                if levels[index] > 0.0 {
                    // Ohne PV in diesem Slot ändert das nichts; die Prüfung unten vergleicht das PV-Laden trotzdem.
                    plan.battery_pv_charge[(battery, t)] = 1.0;
                }
            }
            plan
        };
        let target = self.soc_at(&state.sim, battery, to + 1) - SOC_TOLERANCE_WH;
        let reaches = |m: usize| -> Result<bool, String> {
            let sim = self.simulate(&candidate(m))?;
            Ok(self.soc_at(&sim, battery, to + 1) >= target)
        };
        // Kleinste Verteilung, die den Ladestand am Blockende wieder erreicht und deren höchste Stufe unter der alten liegt
        // (sonst wird nichts gleichmäßiger). Kurz vor voll ist das nicht monoton (der Kern weicht auf kleinere Stufen aus,
        // mehr Leistung lädt dann weniger): der Reihe nach, begrenzt durch `MAX_SIMULATIONS`.
        let old_index = levels.iter().rposition(|l| *l <= old_max + 1e-9).unwrap_or(0);
        let mut found = None;
        for m in 0..=n * old_index.saturating_sub(1) {
            if reaches(m)? {
                found = Some(m);
                break;
            }
        }
        let Some(found) = found else { return Ok(None) };
        let plan = candidate(found);
        if window.iter().map(|&t| grid(&plan, t)).fold(0.0, f64::max) >= old_max - 1e-9 {
            return Ok(None);
        }
        // Keine Lücke nach dem ersten Ladeslot und kein bisheriger Ladeslot auf 0, auch nicht vorne im Block (auch nicht,
        // wenn die Bezugsgrenze dort keine Stufe zulässt).
        if let Some(first) = window.iter().position(|&t| grid(&plan, t) > 0.0)
            && window[first..].iter().any(|&t| grid(&plan, t) <= 0.0)
        {
            return Ok(None);
        }
        if window.iter().any(|&t| grid(&state.plan, t) > 0.0 && grid(&plan, t) <= 0.0) {
            return Ok(None);
        }
        let new = self.state(plan)?;
        // Die Spitze zählt nach tatsächlicher Ladeleistung: kurz vor voll lädt eine kleinere Stufe auch mehr.
        let power = |sim: &SimulationResult, t: usize| sim.battery_grid_charge_ac_wh[(battery, t)] / (hours * self.scale[t]);
        let peak = |sim: &SimulationResult| window.iter().map(|&t| power(sim, t)).fold(0.0, f64::max);
        if peak(&new.sim) >= peak(&state.sim) - 1.0 {
            return Ok(None);
        }
        // Mehr laden als vorher nur um höchstens eine halbe Stufe (z. B. wenn der kurze erste Slot die Energie nicht
        // aufnimmt und eine Stufe in einem vollen Slot sie übertrifft).
        let step = levels.windows(2).map(|w| w[1] - w[0]).fold(f64::INFINITY, f64::min);
        let energy = |sim: &SimulationResult| window.iter().map(|&t| sim.battery_grid_charge_ac_wh[(battery, t)]).sum::<f64>();
        let bounded = energy(&new.sim) <= energy(&state.sim) + 0.5 * step * unit.max_charge_power_w * hours + FLOW_TOLERANCE_WH;
        let slots = self.scale.len();
        let charged = |sim: &SimulationResult, t: usize| sim.battery_grid_charge_ac_wh[(battery, t)];
        // Im Block: jeder Ladeslot lädt tatsächlich und ist ausführbar (unter dem Mindestbezug setzt die Ausführung keine
        // Laderegel; wie dort zählt der gerundete Netto-Bezug, `eos_adapter::plan_flow_row`).
        // Gerundet wie `jsv::round` (JavaScript `Math.round`: halbe Werte nach oben, auch negative).
        let js_round = |x: f64| (x + 0.5).floor();
        let per_w = |wh: f64, t: usize| wh / (hours * self.scale[t]);
        let net = |st: &State, t: usize| js_round(per_w(st.sim.grid_import_wh[t] - st.sim.grid_export_wh[t], t));
        let in_block = window
            .iter()
            .all(|&t| grid(&new.plan, t) <= 0.0 || (charged(&new.sim, t) > FLOW_TOLERANCE_WH && net(&new, t) > self.min_grid_import_w));
        // Über der Preisgrenze der Reserve lädt kein Slot im Block mehr Energie als vorher (die Stufe allein reicht nicht:
        // kurz vor voll lädt dieselbe Stufe mehr oder weniger).
        let under_ceiling =
            window.iter().all(|&t| self.price(t) <= ceiling || charged(&new.sim, t) <= charged(&state.sim, t) + FLOW_TOLERANCE_WH);
        // Außerhalb des Blocks lädt kein Slot mehr aus dem Netz als vorher (Spitze, Energie, Preisgrenze).
        let later = (0..slots).filter(|t| !window.contains(t)).all(|t| charged(&new.sim, t) <= charged(&state.sim, t) + FLOW_TOLERANCE_WH);
        // Ein Slot, der vorher tatsächlich aus dem Netz lud, bleibt nicht ohne Ladung, auch wenn PV den Ladestand gleich
        // hält (DVhub setzte dort eine Laderegel ohne Ladung).
        let kept = (0..slots)
            .filter(|t| !window.contains(t))
            .all(|t| charged(&state.sim, t) <= FLOW_TOLERANCE_WH || charged(&new.sim, t) > FLOW_TOLERANCE_WH);
        // Ab dem Blockende liegt der Ladestand nirgends tiefer als vorher (fängt auch spätere Slots, die weniger laden).
        let soc_kept =
            (to + 1..=slots).all(|k| self.soc_at(&new.sim, battery, k) >= self.soc_at(&state.sim, battery, k) - SOC_TOLERANCE_WH);
        // Außerhalb des Blocks erzeugt DVhub dieselben Regeln: Lade-/Halteregel über dem Band, Bezug überhaupt (Reserve-Halten),
        // Einspeiseregel unter dem Band. Der Plan ist dort gleich, nur der Netto-Bezug kann sich verschieben.
        let band = self.min_grid_import_w;
        // Beim Einspeisen zusätzlich wie dort: ob der Akku mit einspeist, und die PV-Ladereserve (`chargeReserveW`, wenn
        // PV-Überschuss plus Netto-Bezug über dem Band liegt).
        let rules = |st: &State, t: usize| {
            let w = net(st, t);
            let surplus = (per_w(self.problem.pv_wh[t], t) - per_w(self.problem.load_wh[t], t)).max(0.0);
            let exporting = w < -band;
            let battery_share = exporting && (-w - surplus).max(0.0) > 0.0;
            let charge_reserve = exporting && !battery_share && surplus + w > band;
            (w > band, w > 0.0, exporting, battery_share, charge_reserve)
        };
        let same_rules = (0..slots).filter(|t| !window.contains(t)).all(|t| rules(&new, t) == rules(state, t));
        if !(bounded
            && in_block
            && under_ceiling
            && later
            && kept
            && soc_kept
            && same_rules
            && self.acceptable(state, &new, battery, &window))
        {
            return Ok(None);
        }
        // Zuletzt (teuer): dieselben Halte-/Reservemarken. Im Block zählt eine Marke nicht, wo jetzt geladen wird (dort gilt
        // die Laderegel).
        let (old_marks, new_marks) = (self.marks(state)?, self.marks(&new)?);
        let marks_kept = old_marks
            .iter()
            .zip(&new_marks)
            .all(|(o, n)| (0..slots).all(|t| o[t] == n[t] || (window.contains(&t) && grid(&new.plan, t) > 0.0)));
        Ok(marks_kept.then_some(new))
    }

    /// Je Akku und Slot: hält DVhub dort wegen der festen oder weichen Reserve?
    fn marks(&self, st: &State) -> Result<Vec<Vec<bool>>, String> {
        (0..self.problem.batteries.len())
            .map(|b| {
                let mut out = fixed_reserve_holds(self.problem.batteries[b].capacity_wh, self.objective, &st.sim, b);
                // Die weichen Marken nur mit weicher Reserve (bei fester sind sie alle aus). Ihre Simulationen zählen ins
                // Budget: eine für den Plan, eine je gehaltenem Slot (`reserve_discharge_allowed`).
                if let Some(search) = self.search
                    && self.objective.soft_reserve(b).is_some()
                {
                    let plan = &st.plan;
                    let trials = (held_slots(self.problem, b)..self.problem.slots())
                        .filter(|&t| {
                            plan.battery_discharge_limit[(b, t)] == 0.0
                                && plan.battery_grid_charge[(b, t)] == 0.0
                                && plan.battery_export[(b, t)] == 0.0
                        })
                        .count();
                    let used = self.simulations.get() + 1 + trials;
                    if used > MAX_SIMULATIONS {
                        return Err(BUDGET.to_string());
                    }
                    self.simulations.set(used);
                    if let Some(soft) = reserve_discharge_allowed(self.problem, self.objective, plan, search, b)? {
                        for (mark, spared) in out.iter_mut().zip(soft.spares_soft_reserve) {
                            *mark |= spared;
                        }
                    }
                }
                Ok(out)
            })
            .collect()
    }

    /// Ändert sich im Block nur das Netzladen, und bleibt der Plan im Rahmen?
    fn acceptable(&self, old: &State, new: &State, battery: usize, window: &[usize]) -> bool {
        let (a, b) = (&old.sim, &new.sim);
        let batteries = self.problem.batteries.len();
        let close = |x: f64, y: f64| (x - y).abs() <= FLOW_TOLERANCE_WH;
        let only_grid_charge = window.iter().all(|&t| {
            let charged = b.battery_grid_charge_ac_wh[(battery, t)] - a.battery_grid_charge_ac_wh[(battery, t)];
            close(b.grid_import_wh[t] - a.grid_import_wh[t], charged)
                && close(b.grid_export_wh[t], a.grid_export_wh[t])
                && (0..batteries).all(|s| {
                    close(b.battery_discharge_ac_wh[(s, t)], a.battery_discharge_ac_wh[(s, t)])
                        && close(b.battery_pv_charge_wh[(s, t)], a.battery_pv_charge_wh[(s, t)])
                })
        });
        // Außerhalb des Blocks: kein PV-Laden weniger, keine Einspeisung oder Abregelung mehr.
        let outside = (0..self.problem.slots()).filter(|t| !window.contains(t)).all(|t| {
            b.grid_export_wh[t] <= a.grid_export_wh[t] + FLOW_TOLERANCE_WH
                && b.export_curtailed_wh[t] <= a.export_curtailed_wh[t] + FLOW_TOLERANCE_WH
                && b.inverter_curtailed_wh[t] <= a.inverter_curtailed_wh[t] + FLOW_TOLERANCE_WH
                && (0..batteries).all(|s| b.battery_pv_charge_wh[(s, t)] >= a.battery_pv_charge_wh[(s, t)] - FLOW_TOLERANCE_WH)
        });
        let no_excess = b.import_excess_wh.iter().zip(&a.import_excess_wh).all(|(n, o)| *n <= *o + 1e-6);
        let (x, y) = (&old.value, &new.value);
        let penalties = [
            (x.reserve_penalty_eur, y.reserve_penalty_eur),
            (x.import_limit_penalty_eur, y.import_limit_penalty_eur),
            (x.vehicle_target_penalty_eur, y.vehicle_target_penalty_eur),
            (x.full_charge_penalty_eur, y.full_charge_penalty_eur),
            (x.comfort_penalty_eur, y.comfort_penalty_eur),
            (x.protection_penalty_eur, y.protection_penalty_eur),
        ];
        let no_penalty = penalties.iter().all(|(before, after)| *after <= *before + PENALTY_TOLERANCE_EUR);
        let energy: f64 = window.iter().map(|&t| a.battery_grid_charge_ac_wh[(battery, t)]).sum();
        let allowed = self.threshold * energy;
        // Die Unterschreitung der festen Reserve wächst an keiner Grenze (die Strafe allein ist eine Summe).
        let reserve = &self.objective.reserve_pct;
        let pct = |sim: &SimulationResult, s: usize, k: usize| self.soc_at(sim, s, k) / self.problem.batteries[s].capacity_wh * 100.0;
        let reserve_kept = (0..batteries).all(|s| {
            (1..reserve.cols).all(|k| {
                let required = reserve[(s, k)];
                required <= 0.0 || (required - pct(b, s, k)).max(0.0) <= (required - pct(a, s, k)).max(0.0) + 1e-6
            })
        });
        // Bezugskosten nur mit der Ladung, die DVhub ausführt: unter dem Totband setzt es keine Laderegel.
        let hours = self.problem.slot_duration_h;
        let executed = |st: &State, t: usize| {
            let sim = &st.sim;
            let net_w = ((sim.grid_import_wh[t] - sim.grid_export_wh[t]) / (hours * self.scale[t]) + 0.5).floor();
            let dropped = st.plan.battery_grid_charge[(battery, t)] > 0.0 && net_w <= self.min_grid_import_w;
            sim.grid_import_wh[t] - if dropped { sim.battery_grid_charge_ac_wh[(battery, t)] } else { 0.0 }
        };
        // Die Zielfunktion und die echten Bezugskosten (ein höherer End-Ladestand gleicht in der Zielfunktion Mehrkosten aus).
        let import_cost = |st: &State| (0..self.problem.slots()).map(|t| executed(st, t) * self.price(t)).sum::<f64>();
        let cheap_enough = y.total_eur <= x.total_eur + allowed && import_cost(new) <= import_cost(old) + allowed + 1e-9;
        only_grid_charge && outside && reserve_kept && no_excess && no_penalty && cheap_enough && y.total_eur.is_finite()
    }
}

/// Glättet das Netzladen in `plan`; `None`, wenn nichts zu glätten ist, die Schwelle nicht positiv ist, der Plan nicht genau
/// einen Akku hat oder kein Block die Bedingungen erfüllt. `threshold_ct_kwh`: größter Preisunterschied im Block und höchster Aufpreis je geladener kWh.
/// `min_grid_import_w`: Jeder Slot, der nach dem Glätten aus dem Netz lädt, bezieht mehr als das (DVhub: Totband der
/// Ausführung, 300 W); 0 = keine Grenze.
pub fn equalize_grid_charge(
    problem: &PlanningProblem,
    objective: &Objective,
    plan: &Plan,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
    threshold_ct_kwh: f64,
    min_grid_import_w: f64,
) -> Result<Option<Equalized>, String> {
    equalize_counted(problem, objective, plan, space, settings, threshold_ct_kwh, min_grid_import_w).map(|(out, _)| out)
}

/// Wie [`equalize_grid_charge`], dazu die Zahl der gerechneten Simulationen (für Tests).
#[doc(hidden)]
pub fn equalize_counted(
    problem: &PlanningProblem,
    objective: &Objective,
    plan: &Plan,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
    threshold_ct_kwh: f64,
    min_grid_import_w: f64,
) -> Result<(Option<Equalized>, usize), String> {
    equalize_limited(problem, objective, plan, space, settings, threshold_ct_kwh, min_grid_import_w, problem.slots())
}

/// Wie [`equalize_counted`], aber nur Slots vor `until_slot` gehören zu Blöcken: dahinter rechnet der Plan mit geschätzten
/// Preisen, die DVhub nicht ausführt (`eos_adapter::pull_grid_setpoints`).
#[allow(clippy::too_many_arguments)]
pub fn equalize_limited(
    problem: &PlanningProblem,
    objective: &Objective,
    plan: &Plan,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
    threshold_ct_kwh: f64,
    min_grid_import_w: f64,
    until_slot: usize,
) -> Result<(Option<Equalized>, usize), String> {
    // Nur mit genau einem Akku: die Prüfungen sehen den geglätteten Akku, bei mehreren könnte das Glätten des einen
    // verschieben, wie die Last auf die anderen fällt.
    if !(threshold_ct_kwh.is_finite() && threshold_ct_kwh > 0.0) || problem.batteries.len() != 1 {
        return Ok((None, 0));
    }
    let threshold = threshold_ct_kwh / 100_000.0;
    let work = Equalize {
        problem,
        objective,
        threshold,
        scale: slot_scale(problem),
        min_grid_import_w,
        simulations: Cell::new(0),
        search: settings,
        until: until_slot.min(problem.slots()),
    };
    match equalize_all(&work, plan, space, settings) {
        Err(error) if error == BUDGET => Ok((None, work.simulations.get())),
        other => other.map(|out| (out, work.simulations.get())),
    }
}

fn equalize_all(
    work: &Equalize<'_>,
    plan: &Plan,
    space: Option<&SearchSpace>,
    settings: Option<&SearchSettings>,
) -> Result<Option<Equalized>, String> {
    let problem = work.problem;
    let mut best = work.state(plan.clone())?;
    let mut changed = false;
    for battery in 0..problem.batteries.len() {
        if !ac_charge_possible(problem, battery) {
            continue;
        }
        let mut levels = vec![0.0];
        levels.extend(planned_levels(problem, &problem.batteries[battery]));
        if levels.len() < 2 {
            continue;
        }
        for ((first, last), (from, to)) in work.blocks(&best, battery) {
            // Zuerst der größte Block, dann rechts kürzer bis zum Kern, zuletzt der Kern allein.
            let mut windows: Vec<(usize, usize)> = (last..=to).rev().map(|end| (from, end)).take(MAX_TRIES).collect();
            if !windows.contains(&(first, last)) {
                windows.push((first, last));
            }
            for (start, end) in windows {
                if let Some(new) = work.try_window(&best, battery, &levels, start, end)? {
                    best = new;
                    changed = true;
                    break;
                }
            }
        }
    }
    if !changed || !check_plan(problem, &best.plan, space, settings)?.is_empty() {
        return Ok(None);
    }
    Ok(Some(Equalized { plan: best.plan, objective: best.value }))
}

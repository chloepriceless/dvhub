//! Weiche Reserve (A-P09-46): kein Teil des Nachbaus von Release 5ac39467, sondern eine eigene Fassung der Idee aus
//! Akkudoktor-EOS #1689 (`reserve_mode = "planning_floor"`). Alles Eigene steht hier, in `search/soft_dp.rs` und in
//! `search/discharge_allowed.rs`; die nachgebauten Module rufen es nur auf, wenn ein Akku eine weiche Reserve hat.
//!
//! Die Reserve ist ein Preis, keine Grenze: Je Gruppe zusammengehöriger Fenster kostet die größte Unterschreitung des geplanten
//! Ladestands einmal `value_eur_per_kwh` je fehlender kWh.
use crate::arr::Arr2;
use crate::kernel::problem::{Plan, PlanningProblem};
use crate::kernel::simulate::{SimulationResult, simulate};
use crate::search::settings::SearchSettings;

/// Ein Vorkommen eines Reservefensters. Grenzen angrenzender Vorkommen gehören zu beiden.
#[derive(Clone, Debug, PartialEq)]
pub struct SoftOccurrence {
    /// Erste Slotgrenze (0 = Beginn des laufenden Slots).
    pub first: usize,
    /// Reserve [%] an den Grenzen `first`, `first + 1`, …
    pub floor_pct: Vec<f64>,
}

impl SoftOccurrence {
    /// Letzte Slotgrenze des Vorkommens.
    pub fn last(&self) -> usize {
        self.first + self.floor_pct.len().saturating_sub(1)
    }
    /// Reserve an einer Grenze [%], `None` außerhalb.
    pub fn floor(&self, boundary: usize) -> Option<f64> {
        boundary.checked_sub(self.first).and_then(|i| self.floor_pct.get(i)).copied()
    }
}

/// Weiche Reserve eines Akkus in einem Lauf.
#[derive(Clone, Debug, PartialEq)]
pub struct SoftReserve {
    /// Zeitlich geordnet; zwei Vorkommen teilen höchstens eine Grenze.
    pub occurrences: Vec<SoftOccurrence>,
    /// Preis einer fehlenden gespeicherten kWh [EUR].
    pub value_eur_per_kwh: f64,
    /// Teurer wird für die Reserve nicht aus dem Netz geladen ([`crate::search::soft_dp::drop_losing_charge`]).
    pub max_charge_price_eur_per_kwh: Option<f64>,
}

impl SoftReserve {
    /// Prüft Wert, Reichweite und Reihenfolge; `slots` = Zahl der Slots des Laufs.
    pub fn validate(&self, slots: usize) -> Result<(), String> {
        if !(self.value_eur_per_kwh.is_finite() && self.value_eur_per_kwh >= 0.0) {
            return Err(format!("The value of the soft reserve must be finite and not negative (got {} EUR/kWh).", self.value_eur_per_kwh));
        }
        if self.max_charge_price_eur_per_kwh.is_some_and(|price| !price.is_finite()) {
            return Err("The highest charging price of the soft reserve must be finite.".to_string());
        }
        let mut earliest = 0;
        for occurrence in &self.occurrences {
            if occurrence.floor_pct.is_empty() || occurrence.first < earliest || occurrence.last() > slots {
                return Err("The occurrences of the soft reserve must be ordered and lie within the run.".to_string());
            }
            if !occurrence.floor_pct.iter().all(|pct| (0.0..=100.0).contains(pct)) {
                return Err("The soft reserve must be between 0 and 100 %.".to_string());
            }
            earliest = occurrence.last();
        }
        Ok(())
    }

    /// Größte Unterschreitung je Vorkommen [Prozentpunkte]; `soc(grenze)` = `None`, wo kein Wert bekannt ist.
    pub fn shortfalls_pct(&self, soc: impl Fn(usize) -> Option<f64>) -> Vec<f64> {
        let shortfall = |occurrence: &SoftOccurrence| {
            let mut largest = 0.0;
            for (offset, floor) in occurrence.floor_pct.iter().enumerate() {
                let missing = soc(occurrence.first + offset).map_or(0.0, |pct| floor - pct);
                if missing > largest {
                    largest = missing;
                }
            }
            largest
        };
        self.occurrences.iter().map(shortfall).collect()
    }

    /// Letzte Grenze mit einer Reserve.
    pub fn last_boundary(&self) -> Option<usize> {
        self.occurrences.iter().filter(|o| o.floor_pct.iter().any(|pct| *pct > 0.0)).map(SoftOccurrence::last).max()
    }
}

/// #1689: Nur der durch Halten, PV und günstigen Netzbezug erreichbare Stand zählt als Ziel.
/// Einmal vor der Suche auflösen, damit Einzelplanung, Bewertung und Entladefreigabe dasselbe Ziel sehen.
pub fn prepare_reserves(problem: &PlanningProblem, settings: &SearchSettings, reserves: &mut [Option<SoftReserve>]) -> Result<(), String> {
    if reserves.is_empty() {
        return Ok(());
    }
    if reserves.len() != problem.batteries.len() {
        return Err("soft_reserves needs one entry per battery.".into());
    }
    problem.check_supported()?;
    for (index, reserve) in reserves.iter_mut().enumerate() {
        let Some(reserve) = reserve else { continue };
        reserve.validate(problem.slots())?;
        let unit = &problem.batteries[index];
        if unit.capacity_wh <= 0.0 || reserve.occurrences.is_empty() {
            continue;
        }
        let mut plan = Plan::idle(problem);
        plan.battery_discharge_limit.data.fill(0.0);
        for other in 0..problem.batteries.len() {
            if other != index && settings.pv_switchable_of(other) {
                plan.battery_pv_charge.row_mut(other).fill(0.0);
            }
        }
        let top = unit.charge_rates.iter().copied().fold(0.0, f64::max);
        let limit = reserve
            .max_charge_price_eur_per_kwh
            .unwrap_or(reserve.value_eur_per_kwh * unit.charging_efficiency * unit.discharging_efficiency);
        let grid_w = problem
            .inverters
            .iter()
            .filter(|inv| inv.battery_index == Some(index))
            .map(|inv| inv.max_ac_charge_power_w.unwrap_or(inv.max_power_w).min(inv.max_power_w) * inv.ac_to_dc_efficiency)
            .sum::<f64>();
        let mut refill = Vec::with_capacity(problem.slots());
        for (slot, price) in problem.import_price_per_wh.iter().enumerate() {
            let rate = if price * 1000.0 < limit { top } else { 0.0 };
            plan.battery_grid_charge[(index, slot)] = rate;
            // Die mögliche Ladung im Zwischenraum zählt auch dann, wenn der simulierte Akku schon voll ist.
            let fraction = if slot == 0 { problem.first_slot_fraction } else { 1.0 };
            let max_wh = unit.max_charge_power_w * problem.slot_duration_h * fraction;
            let pv = (problem.pv_wh[slot] - problem.load_wh[slot]).max(0.0) * fraction;
            let grid_wh = (rate * max_wh).min(grid_w * problem.slot_duration_h * fraction);
            refill.push((pv + grid_wh).min(max_wh) * unit.charging_efficiency / unit.capacity_wh * 100.0);
        }
        let reachable = simulate(problem, &plan, 0, None, None)?;
        let mut groups: Vec<SoftOccurrence> = Vec::new();
        for mut part in std::mem::take(&mut reserve.occurrences) {
            for (offset, floor) in part.floor_pct.iter_mut().enumerate() {
                if let Some(cap) = soc_at(problem, &reachable, None, index, part.first + offset) {
                    *floor = floor.min(cap.max(0.0));
                }
            }
            // Ohne mehr als einen Prozentpunkt Nachlademöglichkeit schützt dieselbe kWh beide Fenster.
            // Die Lücke erhält kein eigenes Ziel, der größte Fehlbetrag zählt für die ganze Gruppe einmal.
            if let Some(prev) = groups.last_mut()
                && refill[prev.last()..part.first].iter().sum::<f64>() <= 1.0
            {
                let offset = part.first - prev.first;
                prev.floor_pct.resize(offset + part.floor_pct.len(), 0.0);
                for (target, floor) in prev.floor_pct[offset..].iter_mut().zip(part.floor_pct) {
                    *target = target.max(floor);
                }
            } else {
                groups.push(part);
            }
        }
        reserve.occurrences = groups;
    }
    Ok(())
}

/// Ladestand eines Akkus an einer Slotgrenze [%]: vor `start_slot` aus dem Verlauf, am Ende aus dem Endstand.
pub fn soc_at(
    problem: &PlanningProblem,
    result: &SimulationResult,
    earlier_soc_pct: Option<&Arr2<f64>>,
    battery: usize,
    boundary: usize,
) -> Option<f64> {
    if boundary < result.start_slot {
        return earlier_soc_pct.filter(|e| boundary < e.cols).map(|e| e[(battery, boundary)]);
    }
    if boundary < problem.slots() {
        return Some(result.soc_pct[(battery, boundary - result.start_slot)]);
    }
    let capacity = problem.batteries[battery].capacity_wh;
    Some(if capacity > 0.0 { result.final_soc_wh[battery] / capacity * 100.0 } else { 0.0 })
}

/// Preis der weichen Reserven eines simulierten Plans [EUR].
pub fn penalty_eur(
    problem: &PlanningProblem,
    reserves: &[Option<SoftReserve>],
    result: &SimulationResult,
    earlier_soc_pct: Option<&Arr2<f64>>,
) -> f64 {
    let mut total = 0.0;
    for (battery, reserve) in reserves.iter().enumerate() {
        let Some(reserve) = reserve else { continue };
        let shortfalls = reserve.shortfalls_pct(|boundary| soc_at(problem, result, earlier_soc_pct, battery, boundary));
        let eur_per_pct = reserve.value_eur_per_kwh * problem.batteries[battery].capacity_wh / 100.0 / 1000.0;
        total += shortfalls.iter().filter(|missing| **missing > 1e-9).sum::<f64>() * eur_per_pct;
    }
    total
}

//! Port von `optimization/search/settings.py` (Suchvorgaben, erlaubte Gerätestarts).
use crate::kernel::problem::PlanningProblem;

/// Aufwandsstufe (`searchsettings.SearchEffort`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchEffort {
    Low,
    #[default]
    Normal,
    High,
}

impl SearchEffort {
    /// Wert wie in Python (`"LOW"`, `"NORMAL"`, `"HIGH"`).
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "LOW" => Some(Self::Low),
            "NORMAL" => Some(Self::Normal),
            "HIGH" => Some(Self::High),
            _ => None,
        }
    }

    /// `EFFORT_DP_TRANSITIONS` aus `request/request.py`.
    pub fn dp_transitions(self) -> usize {
        match self {
            Self::Low => 10_000,
            Self::Normal => 30_000,
            Self::High => 100_000,
        }
    }

    /// `EFFORT_MAX_PASSES` aus `request/request.py`.
    pub fn max_passes(self) -> usize {
        match self {
            Self::Low => 4,
            Self::Normal => 8,
            Self::High => 12,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchSettings {
    pub discharge_levels: Vec<f64>,
    pub export_levels: Vec<f64>,
    pub pv_charge_switchable: bool,
    pub battery_discharge_levels: Vec<Vec<f64>>,
    pub battery_export_levels: Vec<Vec<f64>>,
    pub battery_pv_switchable: Vec<bool>,
    pub soc_nodes: usize,
    pub soc_nodes_max: usize,
    pub dp_transitions: usize,
    pub pair_levels: usize,
    pub pair_cells: usize,
    pub pair_corridor: usize,
    pub pair_moves: Vec<String>,
    pub thermal_order: String,
    pub start_orders: Vec<String>,
    pub rule_starts: bool,
    pub vehicle_frozen_view: bool,
    pub warm_start_compare: bool,
    pub warm_start_keep_margin_eur: f64,
    pub secure_targets: bool,
    pub refine_factor: usize,
    pub random_starts: usize,
    pub random_start_noise: f64,
    pub max_passes: usize,
    pub time_budget_s: Option<f64>,
    pub min_improvement_eur: f64,
    pub appliance_joint_limit: usize,
    /// Je Akku, ob ein Plan seine PV-Ladeleistung begrenzen darf (EOS v0.4.2, #1692); fehlender Eintrag = nein. Nur mit Einspeisegrenze.
    pub battery_pv_limitable: Vec<bool>,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            discharge_levels: (1..=10).map(|j| f64::from(j) / 10.0).collect(),
            export_levels: vec![0.5, 1.0],
            pv_charge_switchable: true,
            battery_discharge_levels: Vec::new(),
            battery_export_levels: Vec::new(),
            battery_pv_switchable: Vec::new(),
            soc_nodes: 15,
            soc_nodes_max: 301,
            dp_transitions: 30_000,
            pair_levels: 2,
            pair_cells: 20,
            pair_corridor: 1,
            pair_moves: vec!["eb".to_string()],
            thermal_order: "firstlast".to_string(),
            start_orders: vec!["batteries_first".to_string(), "vehicles_first".to_string()],
            rule_starts: true,
            vehicle_frozen_view: true,
            warm_start_compare: true,
            warm_start_keep_margin_eur: 0.01,
            secure_targets: true,
            refine_factor: 4,
            random_starts: 4,
            random_start_noise: 0.3,
            max_passes: 8,
            time_budget_s: None,
            min_improvement_eur: 1e-9,
            appliance_joint_limit: 400,
            battery_pv_limitable: Vec::new(),
        }
    }
}

/// `tuple(sorted(levels))`
fn sorted(levels: &[f64]) -> Vec<f64> {
    let mut out = levels.to_vec();
    out.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    out
}

impl SearchSettings {
    /// Vorgaben mit den Grenzen einer Aufwandsstufe.
    pub fn with_effort(effort: SearchEffort) -> Self {
        Self { dp_transitions: effort.dp_transitions(), max_passes: effort.max_passes(), ..Self::default() }
    }

    /// `__post_init__`: in Rust ausdrücklich aufrufen, nachdem Felder gesetzt wurden.
    pub fn validate(&self) -> Result<(), String> {
        let bad = |levels: &[f64]| levels.iter().any(|&level| !(0.0 < level && level <= 1.0));
        if bad(&self.discharge_levels) {
            return Err("discharge_levels must lie in (0, 1].".into());
        }
        if bad(&self.export_levels) {
            return Err("export_levels must lie in (0, 1].".into());
        }
        if self.battery_discharge_levels.iter().any(|l| bad(l)) {
            return Err("battery_discharge_levels must lie in (0, 1].".into());
        }
        if self.battery_export_levels.iter().any(|l| bad(l)) {
            return Err("battery_export_levels must lie in (0, 1].".into());
        }
        if self.soc_nodes < 3 || self.pair_cells < 2 || self.pair_corridor < 1 {
            return Err("soc_nodes, pair_cells and pair_corridor are too small.".into());
        }
        if self.soc_nodes_max < self.soc_nodes {
            return Err("soc_nodes_max must not be smaller than soc_nodes.".into());
        }
        if self.start_orders.is_empty() || self.start_orders.iter().any(|o| o != "batteries_first" && o != "vehicles_first") {
            return Err("start_orders must name batteries_first and/or vehicles_first.".into());
        }
        if !["first", "last", "firstlast"].contains(&self.thermal_order.as_str()) {
            return Err("thermal_order must be first, last or firstlast.".into());
        }
        if self.warm_start_keep_margin_eur < 0.0 {
            return Err("warm_start_keep_margin_eur must not be negative.".into());
        }
        let mut unknown: Vec<&str> = self.pair_moves.iter().map(String::as_str).filter(|m| !["ee", "eb", "bb"].contains(m)).collect();
        if !unknown.is_empty() {
            unknown.sort_unstable();
            unknown.dedup();
            return Err(format!("Unknown pair moves {unknown:?}."));
        }
        Ok(())
    }

    pub fn discharge_levels_of(&self, battery: usize) -> Vec<f64> {
        sorted(self.battery_discharge_levels.get(battery).unwrap_or(&self.discharge_levels))
    }

    pub fn export_levels_of(&self, battery: usize) -> Vec<f64> {
        sorted(self.battery_export_levels.get(battery).unwrap_or(&self.export_levels))
    }

    pub fn pv_switchable_of(&self, battery: usize) -> bool {
        self.battery_pv_switchable.get(battery).copied().unwrap_or(self.pv_charge_switchable)
    }

    /// Darf ein Plan die Leistung begrenzen, mit der ein Akku PV lädt (Standard: nein)?
    pub fn pv_limitable_of(&self, battery: usize) -> bool {
        self.battery_pv_limitable.get(battery).copied().unwrap_or(false)
    }
}

/// Erlaubte Startslots eines Haushaltsgeräts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApplianceSchedule {
    /// Je Lauf die erlaubten Startslots, aufsteigend.
    pub allowed_starts: Vec<Vec<i64>>,
    /// Mindestabstand der Starts zweier Läufe.
    pub min_gap_slots: i64,
    /// Derselbe nach einem Lauf, der in Slot 0 beginnt, also sofort im Slot und damit bis einen Slot später
    /// laufen kann; `None` für `min_gap_slots` (EOS d461b80d `ApplianceSchedule.first_gap_slots`).
    pub first_gap_slots: Option<i64>,
}

impl ApplianceSchedule {
    /// Erster Slot, an dem der nächste Lauf nach dem in `start` beginnen darf.
    pub fn next_start(&self, start: i64) -> i64 {
        let first = self.first_gap_slots.unwrap_or(self.min_gap_slots);
        start + if start == 0 { first } else { self.min_gap_slots }
    }

    /// Die Starts eines Laufs, die den Abstand zum folgenden in `following` lassen.
    pub fn starts_before(&self, allowed: &[i64], following: i64) -> Vec<i64> {
        let after_zero = self.next_start(0) <= following;
        allowed.iter().copied().filter(|&a| if a == 0 { after_zero } else { a <= following - self.min_gap_slots }).collect()
    }

    /// Zahl der möglichen Läufe und je Lauf die Startslots, mit denen alle späteren noch passen.
    pub fn runnable(&self, cycles: usize) -> (usize, Vec<Vec<i64>>) {
        let mut count = 0;
        let mut previous: Option<i64> = None;
        for cycle in 0..cycles {
            let first = self.allowed_starts[cycle].iter().copied().find(|&a| previous.is_none_or(|p| a >= self.next_start(p)));
            let Some(first) = first else { break };
            previous = Some(first);
            count += 1;
        }
        let mut windows: Vec<Vec<i64>> = Vec::with_capacity(count);
        let mut latest: Option<i64> = None;
        for cycle in (0..count).rev() {
            let allowed: Vec<i64> = match latest {
                None => self.allowed_starts[cycle].clone(),
                Some(l) => self.starts_before(&self.allowed_starts[cycle], l),
            };
            // Das Original greift hier ungeprüft auf allowed[-1] zu (IndexError bei leerer Liste).
            latest = Some(allowed[allowed.len() - 1]);
            windows.push(allowed);
        }
        windows.reverse();
        (count, windows)
    }

    /// Jeder Start, bei dem der Lauf noch in den Horizont passt; Abstand ohne Angabe = Laufdauer.
    pub fn anywhere(problem: &PlanningProblem, appliance: usize, min_gap_slots: Option<i64>) -> Self {
        let length = problem.appliances[appliance].run_energy_wh.len() as i64;
        let slots: Vec<i64> = (0..(problem.pv_wh.len() as i64 - length + 1).max(0)).collect();
        let gap = min_gap_slots.unwrap_or(length);
        let cycles = problem.appliance_cycles[appliance];
        Self { allowed_starts: vec![slots; cycles], min_gap_slots: gap, first_gap_slots: None }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchSpace {
    pub appliances: Vec<ApplianceSchedule>,
}

impl SearchSpace {
    /// `SearchSpace.default(problem)`; heißt in Rust anders, weil `Default::default` den Namen belegt.
    pub fn default_for(problem: &PlanningProblem) -> Self {
        Self { appliances: (0..problem.appliances.len()).map(|a| ApplianceSchedule::anywhere(problem, a, None)).collect() }
    }

    /// Je Gerät eine Startliste je Lauf, sonst greift die Suche ins Leere.
    pub fn check_cycles(&self, problem: &PlanningProblem) -> Result<(), String> {
        if self.appliances.len() != problem.appliances.len() {
            return Err("The search space needs one schedule per appliance.".to_string());
        }
        for (index, (schedule, cycles)) in self.appliances.iter().zip(&problem.appliance_cycles).enumerate() {
            if schedule.allowed_starts.len() < *cycles {
                return Err(format!(
                    "The search space needs {cycles} start lists for appliance {index}, has {}.",
                    schedule.allowed_starts.len()
                ));
            }
        }
        Ok(())
    }
}

//! `GeneticSimulation.simulate` und die Bewertung eines Genoms
//! (`GeneticOptimization.evaluate_inner`, `_repair_ev_charge_at_full_soc`, `_evaluate_uncached`).
//!
//! Ein [`Evaluator`] hält die Gerätezustände und Zwischenspeicher einer Bewertung; je
//! Rechen-Thread gibt es einen. Die laufkonstanten Daten liegen in [`RunConst`].

use crate::devices::battery::{Battery, BatterySpec, SimError, SlotState};
use crate::devices::homeappliance::{ApplianceGene, HomeAppliance, StartDecoder};
use crate::devices::inverter::{GRID_IMPORT_LIMIT_TOLERANCE_WH, Inverter};
use crate::numpy::{self, DotKernel, NumericProfile, py_max};
use crate::selfconsumption::SelfConsumption;

/// Fitness bei einem Fehler in der Simulation (`except Exception: return (100000.0,)`).
pub const FAILED_FITNESS: f64 = 100000.0;

/// Entschlüsselung eines Akku-Zustands (`decode_charge_discharge`).
#[derive(Debug, Clone, Default)]
pub struct DecodeTable {
    pub ac: Vec<f64>,
    pub dc: Vec<f64>,
    pub dis: Vec<f64>,
    pub exp: Vec<f64>,
    /// Zustände außerhalb der Tabelle (nie vom Optimierer erzeugt): wie `_decode_states`.
    pub outside_dc: f64,
}

impl DecodeTable {
    #[inline]
    pub fn get(&self, state: i64) -> (f64, f64, f64, f64) {
        if state >= 0 && (state as usize) < self.ac.len() {
            let s = state as usize;
            (self.ac[s], self.dc[s], self.dis[s], self.exp[s])
        } else {
            (0.0, self.outside_dc, 0.0, 0.0)
        }
    }
}

/// Endwert der Energie im Akku am Horizontende.
#[derive(Debug, Clone)]
pub enum Terminal {
    /// Fester Preis je Wh (`price_per_wh_battery`).
    Fixed(f64),
    /// `TerminalValueCurve` (AUTO): 0 bei Energie ≤ 0.
    Auto { x: Vec<f64>, y: Vec<f64> },
    /// `TailValueCurve` (TAIL).
    Tail { x: Vec<f64>, y: Vec<f64> },
}

#[derive(Debug, Clone)]
pub struct BreakEven {
    pub rt_eff: f64,
    pub factor: f64,
    pub best_prices: Vec<f64>,
    pub n: usize,
    pub lcos_per_wh_dc: f64,
}

/// E-Auto-Ziel in der Fitness (`ev_soc_miss`, `_ev_soc_at_deadline`, E `_ev_soc_value_credit`).
#[derive(Debug, Clone)]
pub struct EvPenalty {
    pub penalty: f64,
    pub min_soc: f64,
    pub deadline_slot: Option<i64>,
    /// `_ev_soc_deadline_share` (#1532 A): Anteil des Fristslots vor der Frist, 0.0 ohne.
    pub deadline_share: f64,
    /// E (#1532): `soc_value_steps`, `None` ohne Wertstufen.
    pub soc_value_steps: Option<Vec<(f64, f64)>>,
    /// `_ev_target_soc_percentage` (untere Grenze der Gutschrift).
    pub target_soc_percentage: f64,
}

impl EvPenalty {
    /// `_ev_soc_value_credit(soc_percentage)`: jede kWh zwischen Ziel und Stufe bringt den
    /// Betrag der Stufe; nichts unter dem Ziel, über der letzten Stufe oder über `max_soc`.
    pub fn soc_value_credit(&self, ev: &BatterySpec, soc_percentage: f64) -> f64 {
        let Some(steps) = self.soc_value_steps.as_ref().filter(|s| !s.is_empty()) else {
            return 0.0;
        };
        let kwh_per_percent = ev.capacity_wh / 100.0 / 1000.0;
        let mut lower = self.target_soc_percentage;
        let top = numpy::py_min(soc_percentage, ev.max_soc_percentage);
        let mut credit = 0.0;
        for &(step_soc, amount) in steps {
            if lower >= top {
                break;
            }
            let upper = numpy::py_min(step_soc, top);
            if upper > lower {
                credit += (upper - lower) * kwh_per_percent * amount;
            }
            lower = numpy::py_max(lower, step_soc);
        }
        credit
    }
}

/// Alles, was eine Bewertung braucht und sich im Lauf nicht ändert.
#[derive(Debug, Clone)]
pub struct RunConst {
    pub ce: usize,
    pub slot_h: f64,
    pub load: Vec<f64>,
    pub pv: Vec<f64>,
    pub price: Vec<f64>,
    pub feed_in: Vec<f64>,
    pub direct_marketing: bool,
    pub optimize_ev: bool,
    pub optimize_dc_charge: bool,
    pub decode: DecodeTable,
    pub ev_rates: Vec<f64>,
    pub ev_zero_index: Option<usize>,
    pub ev_first_charge_slot: usize,
    pub ev_charge_start_slot: usize,
    /// Mit Netzbezugsgrenze und E-Auto (#1531 C): die Laderaten der Wallbox absteigend, eindeutig,
    /// mit 0.0 (`ev_rates_desc` in `simulate`); auf sie wird ein Slot über der Grenze gesenkt.
    pub ev_rates_desc: Vec<f64>,
    pub battery: Option<BatterySpec>,
    pub ev: Option<BatterySpec>,
    pub inverter: Option<Inverter>,
    pub appliances: Vec<HomeAppliance>,
    pub layout: Vec<ApplianceGene>,
    pub worst_case: bool,
    pub terminal: Terminal,
    pub break_even: Option<BreakEven>,
    pub grid_penalty_per_wh: f64,
    pub ev_penalty: Option<EvPenalty>,
    /// `parameters.ev.min_soc_percentage`, wenn E-Auto-Parameter und Simulation ein Auto haben.
    pub ev_extra_min_soc: Option<f64>,
    pub numeric: NumericProfile,
}

impl RunConst {
    pub fn genome_len(&self) -> usize {
        self.ce * if self.optimize_ev { 2 } else { 1 } + self.layout.len()
    }
}

/// Ergebnis einer Simulation (`simulate()`); die Reihen nur, wenn `record` gesetzt war.
#[derive(Debug, Clone, Default)]
pub struct SimResult {
    pub total_cost: f64,
    pub total_revenue: f64,
    pub total_losses: f64,
    pub load: Vec<f64>,
    pub feedin: Vec<f64>,
    pub import: Vec<f64>,
    pub costs: Vec<f64>,
    pub soc: Vec<f64>,
    pub revenue: Vec<f64>,
    pub ev_soc: Vec<f64>,
    pub losses: Vec<f64>,
    pub ha: Vec<f64>,
    pub price: Vec<f64>,
    pub tariff: Vec<f64>,
    /// `grid_limited_ac_charge_wh` (nur mit Netzbezugsgrenze): Slot → AC-Energie.
    pub grid_limited: Option<Vec<(usize, f64)>>,
    /// `peak_shaving_wh_per_hour` (D, nur mit Netzbezugsgrenze): AC-Energie, die ein gehaltener
    /// Akku je Slot für den Bezug über der Grenze lieferte.
    pub peak_shaving: Option<Vec<f64>>,
    /// `ev_grid_limited_charge_factors` (C, nur mit Grenze und E-Auto): Slot → ausgeführte
    /// E-Auto-Rate, wo die Grenze das Laden senkte.
    pub ev_grid_limited: Option<Vec<(usize, f64)>>,
}

impl SimResult {
    pub fn gesamtbilanz(&self) -> f64 {
        self.total_cost - self.total_revenue
    }
}

/// Ergebnis einer Bewertung.
#[derive(Debug, Clone)]
pub struct Evaluation {
    pub fitness: f64,
    /// `extra_data` (Gesamtbilanz, Verluste, E-Auto-Nebenbedingung); `None` bei Fehler.
    pub extra: Option<(f64, f64, f64)>,
}

/// Bewertungszustand (Gerätezustände, Zwischenspeicher, Puffer).
pub struct Evaluator {
    pub bat: Option<Battery>,
    pub ev: Option<Battery>,
    pub sc: SelfConsumption,
    /// Arbeitskopie des Wechselrichters für die Teile einer geteilten Slot 0
    /// (`_split_ev_slot_energy` skaliert Slotdauer, Leistung und Grenze je Teil).
    inv_part: Option<Inverter>,
    decoder: StartDecoder,
    appliance_cache: crate::numpy::FxHashMap<Vec<i64>, (Vec<i64>, Vec<Vec<usize>>, Vec<f64>)>,
    /// Steuerreihen der letzten Simulation (`simulation.ac_charge_hours` usw.).
    pub ac: Vec<f64>,
    pub dc: Vec<f64>,
    pub dis: Vec<f64>,
    pub exp: Vec<f64>,
    pub ev_charge: Vec<f64>,
    ac_read: Vec<f64>,
    ev_read: Vec<f64>,
    app_load: Vec<f64>,
    pub app_starts: Vec<Vec<usize>>,
    has_app_load: bool,
    // Ergebnisreihen (immer gefüllt, klein)
    pub res: SimResult,
    pub evaluations: u64,
    scratch: Vec<f64>,
}

impl Evaluator {
    pub fn new(rc: &RunConst) -> Evaluator {
        let ce = rc.ce;
        Evaluator {
            bat: rc.battery.clone().map(|s| Battery::new(s, ce)),
            ev: rc.ev.clone().map(|s| Battery::new(s, ce)),
            sc: SelfConsumption::new(rc.numeric.dot),
            inv_part: rc.inverter.clone(),
            decoder: StartDecoder::default(),
            appliance_cache: Default::default(),
            ac: vec![0.0; ce],
            dc: vec![0.0; ce],
            dis: vec![0.0; ce],
            exp: vec![0.0; ce],
            ev_charge: vec![0.0; ce],
            ac_read: vec![0.0; ce],
            ev_read: vec![0.0; ce],
            app_load: vec![0.0; ce],
            app_starts: Vec::new(),
            has_app_load: false,
            res: SimResult {
                load: vec![0.0; ce],
                feedin: vec![0.0; ce],
                import: vec![0.0; ce],
                costs: vec![0.0; ce],
                soc: vec![0.0; ce],
                revenue: vec![0.0; ce],
                ev_soc: vec![0.0; ce],
                losses: vec![0.0; ce],
                ha: vec![0.0; ce],
                price: vec![0.0; ce],
                tariff: vec![0.0; ce],
                ..SimResult::default()
            },
            evaluations: 0,
            scratch: Vec::new(),
        }
    }

    /// Reihenfolge des Skalarprodukts für die Eigenverbrauchstabelle.
    pub fn dot_kernel(rc: &RunConst) -> DotKernel {
        rc.numeric.dot
    }

    /// `_apply_appliance_starts`: Gene kanonisch machen, Lastkurven bauen (Summe aller Geräte).
    fn apply_appliance_starts(&mut self, rc: &RunConst, genes: &mut [i64]) -> Result<(), SimError> {
        if rc.appliances.is_empty() {
            self.has_app_load = false;
            return Ok(());
        }
        let key: Vec<i64> = genes.to_vec();
        if let Some((canon, starts, curve)) = self.appliance_cache.get(&key) {
            genes.copy_from_slice(canon);
            self.app_starts.clone_from(starts);
            self.app_load.copy_from_slice(curve);
            self.has_app_load = true;
            return Ok(());
        }
        let starts = self.decoder.decode(&rc.layout, &rc.appliances, genes, rc.slot_h, rc.ce).map_err(|_| SimError)?;
        let mut total = vec![0.0f64; rc.ce];
        for (i, a) in rc.appliances.iter().enumerate() {
            let curve = a.build_load_curve(&starts[i]).map_err(|_| SimError)?;
            for (t, l) in total.iter_mut().zip(curve.iter()) {
                *t += *l;
            }
        }
        self.app_load.copy_from_slice(&total);
        self.app_starts.clone_from(&starts);
        self.has_app_load = true;
        if self.appliance_cache.len() < 4096 {
            self.appliance_cache.insert(key, (genes.to_vec(), starts, total));
        }
        Ok(())
    }

    /// `evaluate_inner(individual)` → Simulation; Gene werden kanonisch zurückgeschrieben.
    pub fn evaluate_inner(&mut self, rc: &RunConst, g: &mut [i64]) -> Result<(), SimError> {
        let ce = rc.ce;
        if let Some(e) = self.ev.as_mut() {
            e.reset();
        }
        if let Some(b) = self.bat.as_mut() {
            b.reset();
        }
        // Appliance-Gene (Ende des Genoms)
        let n_app = rc.layout.len();
        if n_app > 0 || !rc.appliances.is_empty() {
            let off = g.len() - n_app;
            let (_, tail) = g.split_at_mut(off);
            self.apply_appliance_starts(rc, tail)?;
        }
        // Akku-Zustände
        for i in 0..ce {
            let (a, d, s, x) = rc.decode.get(g[i]);
            self.ac[i] = a;
            self.dc[i] = if rc.optimize_dc_charge { d } else { 1.0 };
            self.dis[i] = s;
            self.exp[i] = x;
        }
        // E-Auto
        if rc.optimize_ev {
            if let Some(zero) = rc.ev_zero_index {
                let first = rc.ev_first_charge_slot;
                if first > 0 {
                    for slot in 0..first.min(ce) {
                        g[ce + slot] = zero as i64;
                    }
                }
            }
            let n = rc.ev_rates.len() as i64;
            for i in 0..ce {
                let mut idx = g[ce + i];
                if idx < 0 {
                    idx += n;
                }
                if idx < 0 || idx >= n {
                    return Err(SimError);
                }
                self.ev_charge[i] = rc.ev_rates[idx as usize];
            }
        } else {
            self.ev_charge.iter_mut().for_each(|v| *v = 0.0);
        }
        self.simulate(rc)
    }

    /// `GeneticSimulation.simulate(start_hour=0, prefer_dc_charge_when_neutral=True)`.
    fn simulate(&mut self, rc: &RunConst) -> Result<(), SimError> {
        let ce = rc.ce;
        let end_hour = ce.min(rc.load.len());
        let dm = rc.direct_marketing;
        let inv = rc.inverter.as_ref();
        let mut ac_possible = false;
        if let Some(b) = self.bat.as_mut() {
            ac_possible = match inv {
                Some(i) => i.ac_charging_possible(),
                None => true,
            };
            if !ac_possible {
                self.ac.iter_mut().for_each(|v| *v = 0.0);
            }
            for i in end_hour..ce {
                self.dc[i] = 0.0;
                self.ac[i] = 0.0;
                self.dis[i] = 0.0;
                self.exp[i] = 0.0;
            }
            for i in 0..ce {
                b.charge_array[i] = if self.ac[i] != 0.0 { self.ac[i] } else { self.dc[i] };
                let fi = if i < rc.feed_in.len() { rc.feed_in[i] } else { 0.0 };
                let released = self.dis[i] > 0.0 || (dm && self.exp[i] > 0.0 && fi > 0.0);
                b.discharge_array[i] = if released { 1.0 } else { 0.0 };
            }
        }
        if let Some(e) = self.ev.as_mut() {
            for i in end_hour..ce {
                self.ev_charge[i] = 0.0;
            }
            let cs = rc.ev_charge_start_slot;
            if cs > 0 {
                for i in 0..cs.min(ce) {
                    self.ev_charge[i] = 0.0;
                }
            }
            e.charge_array.copy_from_slice(&self.ev_charge);
        }
        self.ac_read.copy_from_slice(&self.ac);
        self.ev_read.copy_from_slice(&self.ev_charge);
        let max_grid_import = inv.and_then(|i| i.max_grid_import_wh);
        let mut grid_limited: Option<Vec<(usize, f64)>> = max_grid_import.map(|_| Vec::new());
        let mut peak_shaving: Option<Vec<f64>> = max_grid_import.map(|_| {
            let mut v = self.res.peak_shaving.take().unwrap_or_default();
            v.clear();
            v.resize(end_hour, 0.0);
            v
        });
        // C (#1531): mit Grenze und E-Auto wird ein Slot über der Grenze mit der nächstniedrigeren
        // E-Auto-Rate erneut gerechnet, bis er passt oder das Auto nicht lädt.
        let limit_with_ev = max_grid_import.is_some() && self.ev.is_some();
        let ev_limit_wh = match (max_grid_import, limit_with_ev) {
            (Some(m), true) => m + GRID_IMPORT_LIMIT_TOLERANCE_WH,
            _ => 0.0,
        };
        let mut ev_grid_limited: Option<Vec<(usize, f64)>> = if limit_with_ev { Some(Vec::new()) } else { None };
        // A (#1532): ein Lauf mitten in Slot 0 lädt das E-Auto nur im Rest des Slots; Slot 0 wird
        // dann in einen Teil ohne und einen mit E-Auto geteilt (B4: auch ohne Grenze).
        let mut ev_first_slot_share = 1.0;
        let mut ev_first_slot_extra = 0.0;
        if let Some(e) = self.ev.as_ref() {
            ev_first_slot_share = e.s.first_slot_share;
            if 0.0 < ev_first_slot_share && ev_first_slot_share < 1.0 {
                ev_first_slot_extra = 1.0 / ev_first_slot_share - 1.0;
            }
        }
        let has_bat = self.bat.is_some();
        let lcos = self.bat.as_ref().map(|b| (b.s.discharging_efficiency, b.s.levelized_cost_of_storage_kwh));
        // Wird nur gelesen, wenn das E-Auto in diesem Slot lädt (Python behält den Wert sonst stehen).
        let mut consumption_without_ev = 0.0;

        for hour in 0..end_hour {
            let idx = hour;
            let mut consumption = rc.load[hour];
            let mut slot_losses = 0.0;
            if self.has_app_load {
                let ha_load = self.app_load[hour];
                consumption += ha_load;
                self.res.ha[idx] = ha_load;
            } else {
                self.res.ha[idx] = 0.0;
            }
            // E-Auto: Zustand vor dem Laden, nur wo die Grenze das Laden senken kann.
            let mut ev_slot_state: Option<SlotState> = None;
            // Bezug, den das E-Auto zusätzlich hätte, wenn es ganz Slot 0 lüde [Wh].
            let mut ev_import_extra = 0.0;
            let mut ev_charge_factor = 0.0;
            if let Some(e) = self.ev.as_mut() {
                self.res.ev_soc[idx] = (e.soc_wh / e.s.capacity_wh) * 100.0;
                ev_charge_factor = self.ev_read[hour];
                if ev_charge_factor > 0.0 {
                    consumption_without_ev = consumption;
                    if ev_grid_limited.is_some() {
                        ev_slot_state = Some(e.slot_state(hour));
                    }
                    let (s, l) = e.charge_energy(None, hour, ev_charge_factor)?;
                    consumption += s + l;
                    slot_losses += l;
                    if hour == 0 {
                        ev_import_extra = (s + l) * ev_first_slot_extra;
                    }
                    if s + l <= 0.0 {
                        ev_slot_state = None;
                    }
                }
            } else {
                self.res.ev_soc[idx] = 0.0;
            }
            if let Some(b) = self.bat.as_ref() {
                self.res.soc[idx] = (b.soc_wh / b.s.capacity_wh) * 100.0;
            } else {
                self.res.soc[idx] = 0.0;
            }
            let mut feedin = 0.0;
            let mut grid_import = 0.0;
            let mut losses = 0.0;
            let mut acf = 0.0;
            if has_bat && ac_possible {
                acf = self.ac_read[hour];
                if let Some(i) = inv {
                    if acf != 0.0 {
                        acf = i.ac_charge_factor(self.bat.as_ref(), acf);
                    }
                }
                self.ac[hour] = acf;
            }
            let tariff = rc.feed_in[hour];
            // Bezug, gegen den die Grenze geprüft wird (bei geteilter Slot 0: der Teil mit E-Auto,
            // auf den ganzen Slot hochgerechnet).
            let mut limit_import_wh = 0.0;
            if let Some(i) = inv {
                if acf > 0.0 {
                    i.begin_ac_charge_slot(self.bat.as_mut(), hour, acf);
                }
                let produced = rc.pv[hour];
                let export_factor = self.exp[hour];
                let allowed = dm && tariff > 0.0 && export_factor > 0.0;
                let mut battery_slot_state: Option<SlotState> = None;
                let mut battery_charge_permission = 0.0;
                if ev_slot_state.is_some() && consumption + ev_import_extra > ev_limit_wh {
                    if let Some(b) = self.bat.as_ref() {
                        battery_slot_state = Some(b.slot_state(hour));
                        // Ein erneut gerechneter Slot beginnt mit der DC-Erlaubnis des Plans (#1397).
                        battery_charge_permission = b.charge_array[hour];
                    }
                } else {
                    ev_slot_state = None;
                }
                let flows = self.slot_flows(
                    i,
                    hour,
                    produced,
                    consumption,
                    consumption_without_ev,
                    ev_import_extra,
                    ev_first_slot_share,
                    allowed,
                    export_factor,
                )?;
                (feedin, grid_import, losses, limit_import_wh) = (flows.0, flows.1, flows.2, flows.3);
                let mut slot_peak_shaving = flows.4;
                if let Some(ev_state) = ev_slot_state {
                    if limit_import_wh > ev_limit_wh {
                        for &ev_rate in &rc.ev_rates_desc {
                            if ev_rate >= ev_charge_factor {
                                continue;
                            }
                            if let (Some(bs), Some(b)) = (battery_slot_state, self.bat.as_mut()) {
                                b.restore_slot_state(hour, bs);
                                b.charge_array[hour] = battery_charge_permission;
                            }
                            let e = self.ev.as_mut().ok_or(SimError)?;
                            e.restore_slot_state(hour, ev_state);
                            e.charge_array[hour] = ev_rate;
                            consumption = consumption_without_ev;
                            slot_losses = 0.0;
                            ev_import_extra = 0.0;
                            if ev_rate > 0.0 {
                                let (s, l) = e.charge_energy(None, hour, ev_rate)?;
                                consumption += s + l;
                                slot_losses += l;
                                if hour == 0 {
                                    ev_import_extra = (s + l) * ev_first_slot_extra;
                                }
                            }
                            let flows = self.slot_flows(
                                i,
                                hour,
                                produced,
                                consumption,
                                consumption_without_ev,
                                ev_import_extra,
                                ev_first_slot_share,
                                allowed,
                                export_factor,
                            )?;
                            (feedin, grid_import, losses, limit_import_wh) = (flows.0, flows.1, flows.2, flows.3);
                            slot_peak_shaving = flows.4;
                            if limit_import_wh <= ev_limit_wh {
                                break;
                            }
                        }
                        if let (Some(gl), Some(e)) = (ev_grid_limited.as_mut(), self.ev.as_ref()) {
                            gl.push((idx, e.charge_array[hour]));
                        }
                    }
                }
                if let Some(ps) = peak_shaving.as_mut() {
                    ps[idx] = slot_peak_shaving;
                }
                if let Some(b) = self.bat.as_ref() {
                    if b.charge_array[hour] > 0.0 {
                        self.dc[hour] = 1.0;
                    }
                }
            }
            if acf > 0.0 && has_bat {
                let mut grid_limited_slot = false;
                let (ac_energy, ac_losses);
                {
                    let b = self.bat.as_mut().ok_or(SimError)?;
                    if let Some(i) = inv {
                        if max_grid_import.is_none() {
                            let (a, l, _) = i.charge_battery_from_grid_executed(b, hour, acf, None)?;
                            ac_energy = a;
                            ac_losses = l;
                        } else {
                            let (a, l, executed) = i.charge_battery_from_grid_executed(b, hour, acf, Some(limit_import_wh))?;
                            ac_energy = a;
                            ac_losses = l;
                            if executed < acf {
                                grid_limited_slot = true;
                                self.ac[hour] = executed;
                                if executed <= 0.0 && self.dc[hour] == 0.0 {
                                    self.dc[hour] = 1.0;
                                }
                            }
                        }
                    } else {
                        let (stored, l) = b.charge_energy(None, hour, acf)?;
                        ac_energy = stored + l;
                        ac_losses = l;
                    }
                }
                consumption += ac_energy;
                grid_import += ac_energy;
                slot_losses += ac_losses;
                if grid_limited_slot {
                    if let Some(gl) = grid_limited.as_mut() {
                        gl.push((idx, ac_energy));
                    }
                }
                if let Some(b) = self.bat.as_ref() {
                    if ac_energy == 0.0 && b.soc_wh >= b.s.max_soc_wh {
                        self.ac[hour] = 0.0;
                        self.dc[hour] = 1.0;
                    }
                }
            }
            if dm && tariff < 0.0 && feedin > 0.0 {
                slot_losses += feedin;
                feedin = 0.0;
            }
            self.res.feedin[idx] = feedin;
            self.res.import[idx] = grid_import;
            self.res.losses[idx] = slot_losses + losses;
            self.res.load[idx] = consumption;
            let price = rc.price[hour];
            self.res.price[idx] = price;
            self.res.tariff[idx] = tariff;
            let grid_cost = grid_import * price;
            let lcos_cost = match (self.bat.as_ref(), lcos) {
                (Some(b), Some((eff, l))) => b.discharged[hour] * eff * l / 1000.0,
                _ => 0.0,
            };
            self.res.costs[idx] = grid_cost + lcos_cost;
            self.res.revenue[idx] = feedin * tariff;
        }
        let n = end_hour;
        self.res.total_cost = numpy::nansum(&self.res.costs[..n]);
        self.res.total_losses = numpy::nansum(&self.res.losses[..n]);
        self.res.total_revenue = numpy::nansum(&self.res.revenue[..n]);
        self.res.grid_limited = grid_limited;
        self.res.peak_shaving = peak_shaving;
        self.res.ev_grid_limited = ev_grid_limited;
        Ok(())
    }

    /// Energieflüsse eines Slots: `process_energy` oder, wenn das E-Auto nur im Rest von Slot 0
    /// lädt (`ev_import_extra > 0`), `_split_ev_slot_energy`. → (Einspeisung, Bezug, Verluste,
    /// Bezug für die Grenzprüfung, Spitzenkappung).
    #[allow(clippy::too_many_arguments)]
    fn slot_flows(
        &mut self,
        inv: &Inverter,
        hour: usize,
        produced: f64,
        consumption: f64,
        consumption_without_ev: f64,
        ev_import_extra: f64,
        ev_share: f64,
        allowed: bool,
        export_factor: f64,
    ) -> Result<(f64, f64, f64, f64, f64), SimError> {
        if ev_import_extra > 0.0 {
            let ev_wh = consumption - consumption_without_ev;
            return self.split_ev_slot_energy(inv, hour, produced, consumption_without_ev, ev_wh, ev_share, allowed, export_factor);
        }
        let (fi, gi, l, _, ps) =
            inv.process_energy(self.bat.as_mut(), &mut self.sc, produced, consumption, hour, allowed, export_factor, true)?;
        Ok((fi, gi, l, gi, ps))
    }

    /// `_split_ev_slot_energy`: ein Slot, dessen E-Auto-Laden `ev_wh` in seinen letzten Teil
    /// `ev_share` fällt, als zwei Teile nacheinander (erst ohne, dann mit E-Auto). Last und PV
    /// gleichmäßig verteilt; Wechselrichter- und Akku-Budgets sowie die Grenze je Teil skaliert.
    /// Die neutrale DC-Erlaubnis (#1397) bleibt nur, wenn jeder Teil sie neutral fand.
    #[allow(clippy::too_many_arguments)]
    fn split_ev_slot_energy(
        &mut self,
        inv: &Inverter,
        hour: usize,
        produced: f64,
        consumption_without_ev_wh: f64,
        ev_wh: f64,
        ev_share: f64,
        allowed: bool,
        export_factor: f64,
    ) -> Result<(f64, f64, f64, f64, f64), SimError> {
        let part_inv = self.inv_part.as_mut().ok_or(SimError)?;
        let battery_slot_duration_h = self.bat.as_ref().map_or(0.0, |b| b.s.slot_duration_h);
        let charge_limit_wh = self.bat.as_ref().map_or(0.0, |b| b.limit[hour]);
        let mut totals = [0.0f64; 4];
        let mut peak_shaving_ac_wh = 0.0;
        let (mut discharged_wh, mut charged_wh) = (0.0, 0.0);
        if let Some(b) = self.bat.as_ref() {
            let (_, d, c) = b.slot_state(hour);
            discharged_wh = d;
            charged_wh = c;
        }
        let mut part_import_wh = 0.0;
        let charge_permission = self.bat.as_ref().map_or(0.0, |b| b.charge_array[hour]);
        let mut neutral_in_every_part = true;
        let mut outcome: Result<(), SimError> = Ok(());
        for (part, ev_part_wh) in [(1.0 - ev_share, 0.0), (ev_share, ev_wh)] {
            if part <= 0.0 {
                continue;
            }
            part_inv.slot_duration_h = inv.slot_duration_h * part;
            part_inv.max_power_wh = inv.max_power_wh * part;
            part_inv.max_grid_import_wh = inv.max_grid_import_wh.map(|m| m * part);
            if let Some(b) = self.bat.as_mut() {
                b.charge_array[hour] = charge_permission;
                // Jeder Teil hat sein eigenes Leistungsbudget; der Slot behält die Summe.
                b.s.slot_duration_h = battery_slot_duration_h * part;
                b.limit[hour] = charge_limit_wh * part;
                let soc = b.soc_wh;
                b.restore_slot_state(hour, (soc, 0.0, 0.0));
            }
            let flows = match part_inv.process_energy(
                self.bat.as_mut(),
                &mut self.sc,
                produced * part,
                consumption_without_ev_wh * part + ev_part_wh,
                hour,
                allowed,
                export_factor,
                true,
            ) {
                Ok(f) => f,
                Err(e) => {
                    outcome = Err(e);
                    break;
                }
            };
            if let Some(b) = self.bat.as_ref() {
                if b.charge_array[hour] == charge_permission {
                    neutral_in_every_part = false;
                }
            }
            totals[0] += flows.0;
            totals[1] += flows.1;
            totals[2] += flows.2;
            totals[3] += flows.3;
            peak_shaving_ac_wh += flows.4;
            if let Some(b) = self.bat.as_ref() {
                let (_, d, c) = b.slot_state(hour);
                discharged_wh += d;
                charged_wh += c;
            }
            part_import_wh = flows.1 / part;
        }
        // `finally`: Akku auf den ganzen Slot zurück (auch nach einem Fehler, sonst bliebe die
        // geteilte Slotdauer in der Akku-Kenngröße für die nächste Bewertung stehen).
        if let Some(b) = self.bat.as_mut() {
            b.s.slot_duration_h = battery_slot_duration_h;
            b.limit[hour] = charge_limit_wh;
            let soc = b.soc_wh;
            b.restore_slot_state(hour, (soc, discharged_wh, charged_wh));
            b.charge_array[hour] = if neutral_in_every_part && charge_permission == 0.0 { 1.0 } else { charge_permission };
        }
        outcome?;
        Ok((totals[0], totals[1], totals[2], part_import_wh, peak_shaving_ac_wh))
    }

    /// `_repair_ev_charge_at_full_soc`: true, wenn ein Gen geändert wurde.
    fn repair_ev(&self, rc: &RunConst, g: &mut [i64]) -> bool {
        if !rc.optimize_ev || rc.ev_rates.is_empty() {
            return false;
        }
        let Some(zero) = rc.ev_zero_index else {
            return false;
        };
        let ce = rc.ce;
        let result_slots = ce.min(rc.load.len()).min(ce);
        let mut changed = false;
        let n = rc.ev_rates.len() as i64;
        for offset in 0..result_slots {
            if self.res.ev_soc[offset] >= 100.0 - 1e-9 {
                let mut idx = g[ce + offset];
                if idx < 0 {
                    idx += n;
                }
                if idx >= 0 && idx < n && rc.ev_rates[idx as usize] > 0.0 {
                    g[ce + offset] = zero as i64;
                    changed = true;
                }
            }
        }
        changed
    }

    /// `_evaluate_uncached`: Fitness eines Genoms (Gene werden kanonisch gemacht).
    pub fn evaluate(&mut self, rc: &RunConst, g: &mut [i64]) -> Evaluation {
        self.evaluations += 1;
        let ok = (|| -> Result<(), SimError> {
            self.evaluate_inner(rc, g)?;
            if self.repair_ev(rc, g) {
                self.evaluate_inner(rc, g)?;
            }
            Ok(())
        })();
        if ok.is_err() {
            return Evaluation { fitness: FAILED_FITNESS, extra: None };
        }
        let r = &self.res;
        let gesamtbilanz_euro = r.total_cost - r.total_revenue;
        let mut gesamtbilanz = gesamtbilanz_euro * if rc.worst_case { -1.0 } else { 1.0 };
        let ev_term = match (rc.ev_extra_min_soc, self.ev.as_ref()) {
            (Some(min_soc), Some(e)) => min_soc - e.current_soc_percentage(),
            _ => 0.0,
        };
        let extra = (gesamtbilanz_euro, r.total_losses, ev_term);
        if let Some(b) = self.bat.as_ref() {
            gesamtbilanz += -terminal_credit(rc, b);
        }
        if let (Some(be), Some(b), Some(inv)) = (rc.break_even.as_ref(), self.bat.as_ref(), rc.inverter.as_ref()) {
            let upper = self.ac.len().min(be.n);
            for hour in 0..upper {
                let ac_factor = self.ac[hour];
                if ac_factor <= 0.0 {
                    continue;
                }
                let charge_price = rc.price[hour];
                if charge_price <= 0.0 {
                    continue;
                }
                let break_even_price = charge_price / be.rt_eff + be.lcos_per_wh_dc / inv.reference_dc_to_ac_efficiency;
                let best_uncovered_price = be.best_prices[hour];
                if best_uncovered_price < break_even_price {
                    let limited = r.grid_limited.as_ref().and_then(|gl| gl.iter().find(|(s, _)| *s == hour).map(|(_, v)| *v));
                    let ac_wh = match limited {
                        Some(v) => v,
                        None => {
                            let dc_wh = b.s.max_charge_power_w * rc.slot_h * ac_factor;
                            dc_wh / py_max(inv.ac_to_dc_efficiency, 1e-9)
                        }
                    };
                    let excess_cost_per_wh = break_even_price - best_uncovered_price;
                    gesamtbilanz += ac_wh * excess_cost_per_wh * be.factor;
                }
            }
        }
        if let Some(lim) = rc.inverter.as_ref().and_then(|i| i.max_grid_import_wh) {
            let n = rc.ce.min(rc.load.len());
            let mut excess = std::mem::take(&mut self.scratch);
            excess.clear();
            excess.extend(r.import[..n].iter().map(|v| v - lim).filter(|d| *d > GRID_IMPORT_LIMIT_TOLERANCE_WH));
            let excess_wh = numpy::sum(&excess);
            self.scratch = excess;
            if excess_wh > 0.0 {
                gesamtbilanz += excess_wh * rc.grid_penalty_per_wh;
            }
        }
        if let (Some(evp), Some(e)) = (rc.ev_penalty.as_ref(), self.ev.as_ref()) {
            let total = rc.ce.min(rc.load.len()) as i64;
            // `_ev_soc_at_deadline`: SoC zu Beginn des Fristslots plus der Anteil vor der Frist.
            let ev_soc = match evp.deadline_slot {
                None => e.current_soc_percentage(),
                Some(deadline) => {
                    let index = deadline;
                    if index >= total {
                        e.current_soc_percentage()
                    } else {
                        let mut soc = r.ev_soc[index.max(0) as usize];
                        let share = evp.deadline_share;
                        if share > 0.0 && index >= 0 {
                            let soc_after = if index + 1 < total { r.ev_soc[(index + 1) as usize] } else { e.current_soc_percentage() };
                            soc += share * (soc_after - soc);
                        }
                        soc
                    }
                }
            };
            if ev_soc < evp.min_soc {
                gesamtbilanz += (evp.min_soc - ev_soc).abs() * evp.penalty;
            }
            // E (#1532): Energie über dem Ziel ist wert, was die Wertstufen sagen (an der Frist).
            if evp.soc_value_steps.as_ref().is_some_and(|s| !s.is_empty()) {
                gesamtbilanz -= evp.soc_value_credit(&e.s, ev_soc);
            }
        }
        Evaluation { fitness: gesamtbilanz, extra: Some(extra) }
    }
}

/// `_terminal_value_credit`.
pub fn terminal_credit(rc: &RunConst, b: &Battery) -> f64 {
    let mut energy_wh = b.current_energy_content();
    if let Some(inv) = rc.inverter.as_ref() {
        energy_wh *= inv.reference_dc_to_ac_efficiency;
    }
    // Eine leere Kurve wird beim Aufbau zu `Fixed(price_per_wh_battery)` (wie Python).
    match &rc.terminal {
        Terminal::Auto { x, y } => {
            if energy_wh <= 0.0 {
                0.0
            } else {
                numpy::interp(energy_wh, x, y, rc.numeric.interp_fma)
            }
        }
        Terminal::Tail { x, y } => numpy::interp(energy_wh, x, y, rc.numeric.interp_fma),
        Terminal::Fixed(p) => energy_wh * p,
    }
}

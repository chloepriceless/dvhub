//! Optimierender Akku-Planer, Stufe 2 (Node `services/optimizer/milp-battery-optimizer.js` @84694cce, D-03):
//! lineares Programm über bis zu 192 Viertelstunden (48 h), Ziel = Netzkosten minimal.
//!
//! Das Modell entsteht genau wie in Node (gleiche gerundete Beiwerte, gleiche Nebenbedingungen); [`LpModel::lp_text`]
//! gibt es als CPLEX-LP-Text aus, den Node an HiGHS übergibt (die Golden-Fälle vergleichen ihn über SHA-256 Zeichen
//! für Zeichen). Gelöst wird statt mit HiGHS (WebAssembly/C++) mit `microlp` (reines Rust, BAUPLAN A14). Der Zielwert
//! ist gleich; hat das Programm mehrere optimale Lösungen (Gleichstand), kann `microlp` eine andere Ecke wählen als
//! HiGHS. Darum löst Rust zweistufig und fest: erst das Node-Ziel, dann unter „Node-Ziel ≤ Optimum + Toleranz“ (relativ 1e-9, notfalls 1e-8/1e-7) den
//! kleinsten Durchsatz `Σ (charge + discharge + discharge_export)` – kein gleichzeitiges Laden und Entladen, Eigen-
//! verbrauch vor Einspeisung (Abweichung P09b-1, `docs/abweichungen/P09b.md`).
//!
//! **Schutzregel (Abweichung P09b-2):** In Slots mit negativem Spot ist `discharge_export_t = 0` (nur im Löser, nicht
//! im Node-LP-Text). Node kann dort Akku-Energie ohne Erlös „wegeinspeisen“, um bei negativem Bezugspreis mehr zu
//! laden; DVhub speist bei negativem Preis nie aus dem Akku ein (wie der harte Schutz im EOS-Pfad).
//!
//! Variablen je Slot `t`: `charge_t`, `discharge_t`, `discharge_self_t`, `discharge_export_t` (W) und `soc_t` (Wh).
//! Sicherheitsregeln aus dem Modell: ohne `allow_grid_charge` lädt der Akku höchstens den PV-Überschuss
//! (`charge_t ≤ max(0, PV − Last)`); ohne `allow_grid_discharge` entlädt er höchstens die Last
//! (`discharge_t ≤ Last`); Leistungs- und SoC-Grenzen als Schranken. Bei negativem Spot ist der Einspeisepreis 0
//! (Kostenmodell), Einspeisen bringt dort also nichts.

use crate::heuristic_optimizer::{PlanInput, PlanSlot};
use crate::jsv::{max, round};
use dvhub_types::js::number_to_string as js;
use microlp::{ComparisonOp, OptimizationDirection, Problem};

/// Höchstzahl der Slots (48 h × 4).
pub const MAX_SLOTS: usize = 192;
/// Viertelstunde in Stunden.
const DT: f64 = 0.25;

/// Variablenart je Slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Var {
    Charge,
    Discharge,
    DischargeSelf,
    DischargeExport,
    Soc,
}

/// Eine Nebenbedingung `Σ a·x (≤|=) rhs` mit Namen wie im LP-Text.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub name: String,
    /// Nur Rust (Schutzregel), nicht im Node-LP-Text.
    pub rust_only: bool,
    pub terms: Vec<(f64, Var, usize)>,
    pub eq: bool,
    pub rhs: f64,
}

/// Das lineare Programm.
#[derive(Clone, Debug, PartialEq)]
pub struct LpModel {
    pub n: usize,
    /// Zielbeiwerte je Slot: (charge, discharge_self, discharge_export), gerundet auf 4 Stellen.
    pub obj: Vec<(f64, f64, f64)>,
    pub eff_charge: f64,
    pub eff_discharge: f64,
    pub current_soc_wh: f64,
    pub rows: Vec<Row>,
    pub max_charge_w: f64,
    pub max_discharge_w: f64,
    pub min_soc_wh: f64,
    pub max_soc_wh: f64,
}

/// Rundung wie `Math.round(x * 10000) / 10000`.
fn r4(x: f64) -> f64 {
    round(x * 10000.0) / 10000.0
}

fn var_name(v: Var, t: usize) -> String {
    match v {
        Var::Charge => format!("charge_{t}"),
        Var::Discharge => format!("discharge_{t}"),
        Var::DischargeSelf => format!("discharge_self_{t}"),
        Var::DischargeExport => format!("discharge_export_{t}"),
        Var::Soc => format!("soc_{t}"),
    }
}

/// Modell wie Node aufbauen. `None`, wenn es nichts zu planen gibt (keine Preise).
pub fn build_model(p: &PlanInput<'_>) -> Option<LpModel> {
    let prices = p.price_slots;
    let n = prices.len().min(MAX_SLOTS);
    if n == 0 {
        return None;
    }
    let b = &p.battery;
    let eff = 0.92_f64.sqrt();
    let min_soc_wh = (p.gate.min_soc_pct / 100.0) * b.capacity_wh;
    let max_soc_wh = (b.max_soc_pct / 100.0) * b.capacity_wh;
    let current_soc_wh = (b.current_soc_pct / 100.0) * b.capacity_wh;
    let pv_at = |t: usize| {
        let ts = prices[t].ts;
        p.pv_slots.iter().find(|s| s.covers(ts)).map_or(0.0, |s| s.power())
    };
    let load_at = |t: usize| {
        let ts = prices[t].ts;
        p.load_slots
            .iter()
            .find(|s| {
                // `(s.endTs || (s.ts + 3_600_000)) > ts`
                let end = if s.end_ts != 0.0 && !s.end_ts.is_nan() { s.end_ts } else { s.ts + 3_600_000.0 };
                s.ts <= ts && end > ts
            })
            .map_or(0.0, |s| s.power())
    };
    let obj = (0..n)
        .map(|t| {
            let import = prices[t].import_or_ct();
            let feed = prices[t].feed_in_or_ct();
            (r4(import * DT), r4(-import * DT), r4(-feed * DT))
        })
        .collect();
    let eff_charge = r4(eff * DT);
    let eff_discharge = r4(DT / eff);
    let mut rows = Vec::new();
    rows.push(Row {
        rust_only: false,
        name: "soc_init".into(),
        terms: vec![(1.0, Var::Soc, 0), (-eff_charge, Var::Charge, 0), (eff_discharge, Var::Discharge, 0)],
        eq: true,
        rhs: current_soc_wh,
    });
    for t in 1..n {
        rows.push(Row {
            rust_only: false,
            name: format!("soc_dyn_{t}"),
            terms: vec![(1.0, Var::Soc, t), (-1.0, Var::Soc, t - 1), (-eff_charge, Var::Charge, t), (eff_discharge, Var::Discharge, t)],
            eq: true,
            rhs: 0.0,
        });
    }
    for t in 0..n {
        let load = load_at(t);
        rows.push(Row {
            rust_only: false,
            name: format!("split_{t}"),
            terms: vec![(1.0, Var::DischargeSelf, t), (1.0, Var::DischargeExport, t), (-1.0, Var::Discharge, t)],
            eq: true,
            rhs: 0.0,
        });
        rows.push(Row {
            rust_only: false,
            name: format!("self_cap_{t}"),
            terms: vec![(1.0, Var::DischargeSelf, t)],
            eq: false,
            rhs: round(max(0.0, load)),
        });
    }
    if !p.allow_grid_charge {
        for t in 0..n {
            let surplus = max(0.0, pv_at(t) - load_at(t));
            rows.push(Row {
                rust_only: false,
                name: format!("grid_charge_{t}"),
                terms: vec![(1.0, Var::Charge, t)],
                eq: false,
                rhs: round(surplus),
            });
        }
    }
    if !p.allow_grid_discharge {
        for t in 0..n {
            rows.push(Row {
                rust_only: false,
                name: format!("grid_discharge_{t}"),
                terms: vec![(1.0, Var::Discharge, t)],
                eq: false,
                rhs: round(max(0.0, load_at(t))),
            });
        }
    }
    // Schutzregel P09b-2: bei negativem Spot keine Akku-Einspeisung.
    for (t, s) in prices.iter().enumerate().take(n) {
        if s.ct_kwh.is_some_and(|c| c < 0.0) {
            rows.push(Row {
                rust_only: true,
                name: format!("no_export_neg_{t}"),
                terms: vec![(1.0, Var::DischargeExport, t)],
                eq: false,
                rhs: 0.0,
            });
        }
    }
    Some(LpModel {
        n,
        obj,
        eff_charge,
        eff_discharge,
        current_soc_wh,
        rows,
        max_charge_w: b.max_charge_w,
        max_discharge_w: p.gate.max_discharge_w,
        min_soc_wh,
        max_soc_wh,
    })
}

impl LpModel {
    /// Der LP-Text, den Node an HiGHS übergibt (Zeichen für Zeichen gleich).
    pub fn lp_text(&self) -> String {
        let signed = |c: f64| if c >= 0.0 { format!("+{}", js(c)) } else { js(c) };
        let mut terms = Vec::new();
        for (t, &(c, ds, de)) in self.obj.iter().enumerate() {
            if c != 0.0 {
                terms.push(format!("{} charge_{t}", signed(c)));
            }
            if ds != 0.0 {
                terms.push(format!("{} discharge_self_{t}", signed(ds)));
            }
            if de != 0.0 {
                terms.push(format!("{} discharge_export_{t}", signed(de)));
            }
        }
        let mut lp = format!("Minimize\n obj: {}\nSubject To\n", terms.join(" "));
        let (ec, ed) = (js(self.eff_charge), js(self.eff_discharge));
        for row in self.rows.iter().filter(|r| !r.rust_only) {
            let line = match row.name.as_str() {
                "soc_init" => format!(" soc_init: soc_0 - {ec} charge_0 + {ed} discharge_0 = {}\n", js(row.rhs)),
                name if name.starts_with("soc_dyn_") => {
                    let t = row.terms[0].2;
                    format!(" {name}: soc_{t} - soc_{} - {ec} charge_{t} + {ed} discharge_{t} = 0\n", t - 1)
                }
                name if name.starts_with("split_") => {
                    let t = row.terms[0].2;
                    format!(" {name}: discharge_self_{t} + discharge_export_{t} - discharge_{t} = 0\n")
                }
                name => format!(" {name}: {} <= {}\n", var_name(row.terms[0].1, row.terms[0].2), js(row.rhs)),
            };
            lp.push_str(&line);
        }
        lp.push_str("Bounds\n");
        let (mc, md) = (js(self.max_charge_w), js(self.max_discharge_w));
        let (lo, hi) = (js(self.min_soc_wh), js(self.max_soc_wh));
        for t in 0..self.n {
            lp.push_str(&format!(" 0 <= charge_{t} <= {mc}\n"));
            lp.push_str(&format!(" 0 <= discharge_{t} <= {md}\n"));
            lp.push_str(&format!(" 0 <= discharge_self_{t} <= {md}\n"));
            lp.push_str(&format!(" 0 <= discharge_export_{t} <= {md}\n"));
            lp.push_str(&format!(" {lo} <= soc_{t} <= {hi}\n"));
        }
        lp.push_str("End\n");
        lp
    }

    /// Zielwert einer Lösung (`values[t] = [charge, discharge, self, export, soc]`).
    pub fn objective(&self, values: &[[f64; 5]]) -> f64 {
        self.obj.iter().zip(values).fold(0.0, |a, (&(c, ds, de), v)| a + c * v[0] + ds * v[2] + de * v[3])
    }

    fn bounds(&self, v: Var) -> (f64, f64) {
        match v {
            Var::Charge => (0.0, self.max_charge_w),
            Var::Discharge | Var::DischargeSelf | Var::DischargeExport => (0.0, self.max_discharge_w),
            Var::Soc => (self.min_soc_wh, self.max_soc_wh),
        }
    }

    /// Lösen (`microlp`). `None` = keine zulässige Lösung (Node: Status ≠ Optimal → leerer Plan).
    pub fn solve(&self) -> Option<Vec<[f64; 5]>> {
        const VARS: [Var; 5] = [Var::Charge, Var::Discharge, Var::DischargeSelf, Var::DischargeExport, Var::Soc];
        // Schranken wie HiGHS prüfen: untere > obere (oder nicht endlich) → unzulässig.
        for v in VARS {
            let (lo, hi) = self.bounds(v);
            if lo.is_nan() || hi.is_nan() || lo > hi {
                return None;
            }
        }
        if !self.current_soc_wh.is_finite()
            || self.rows.iter().any(|r| r.rhs.is_nan())
            || self.obj.iter().any(|o| o.0.is_nan() || o.2.is_nan())
        {
            return None;
        }
        // Stufe 1: Node-Ziel. Stufe 2: gleiches Ziel (Toleranz), kleinster Durchsatz (fester Gleichstand-Bruch).
        // Ist das Programm nur mit der Schutzregel P09b-2 unzulässig (z. B. SoC über dem Höchstwert, Entladen nur per
        // Einspeisung möglich), gilt Node ohne sie; die Einspeise-Sollwerte fallen dann in P09b-4 weg.
        let Some(first) = self.solve_with(None) else {
            if !self.rows.iter().any(|r| r.rust_only) {
                return None;
            }
            let plain = LpModel { rows: self.rows.iter().filter(|r| !r.rust_only).cloned().collect(), ..self.clone() };
            return plain.solve();
        };
        let best = self.objective(&first);
        // Stufe 2 scheitert numerisch gelegentlich an einer zu engen Schranke: Toleranz stufenweise weiter.
        for rel in [1e-9, 1e-8, 1e-7] {
            if let Some(v) = self.solve_with(Some(best + 1e-6_f64.max(rel * best.abs()))) {
                return Some(v);
            }
        }
        Some(first)
    }

    fn solve_with(&self, primary_cap: Option<f64>) -> Option<Vec<[f64; 5]>> {
        const VARS: [Var; 5] = [Var::Charge, Var::Discharge, Var::DischargeSelf, Var::DischargeExport, Var::Soc];
        let mut pb = Problem::new(OptimizationDirection::Minimize);
        let mut ids = Vec::with_capacity(self.n);
        for t in 0..self.n {
            let (c, ds, de) = self.obj[t];
            let coeff = match primary_cap {
                None => [c, 0.0, ds, de, 0.0],
                Some(_) => [1.0, 1.0, 0.0, 1.0, 0.0],
            };
            let row: Vec<_> = VARS.iter().zip(coeff).map(|(&v, k)| pb.add_var(k, self.bounds(v))).collect();
            ids.push(row);
        }
        let idx = |v: Var| VARS.iter().position(|&x| x == v).unwrap_or(0);
        for row in &self.rows {
            let expr: Vec<_> = row.terms.iter().map(|&(a, v, t)| (ids[t][idx(v)], a)).collect();
            pb.add_constraint(expr, if row.eq { ComparisonOp::Eq } else { ComparisonOp::Le }, row.rhs);
        }
        if let Some(cap) = primary_cap {
            let mut expr = Vec::new();
            for (t, &(c, ds, de)) in self.obj.iter().enumerate() {
                for (k, v) in [(c, Var::Charge), (ds, Var::DischargeSelf), (de, Var::DischargeExport)] {
                    if k != 0.0 {
                        expr.push((ids[t][idx(v)], k));
                    }
                }
            }
            pb.add_constraint(expr, ComparisonOp::Le, cap);
        }
        let sol = pb.solve().ok()?;
        Some(ids.iter().map(|r| [0, 1, 2, 3, 4].map(|k| *sol.var_value(r[k]))).collect())
    }
}

/// `buildMilpSchedule(params)`: Plan-Slots (nur solche mit Leistung ≥ 1 W). Unzulässig → leer.
pub fn build_milp_schedule(p: &PlanInput<'_>) -> Vec<PlanSlot> {
    solve_milp(p).0
}

/// Wie [`build_milp_schedule`], dazu der Zielwert (Node-Ziel) der gewählten Lösung (`None` = unzulässig/leer).
pub fn solve_milp(p: &PlanInput<'_>) -> (Vec<PlanSlot>, Option<f64>) {
    let Some(model) = build_model(p) else { return (Vec::new(), None) };
    let Some(values) = model.solve() else { return (Vec::new(), None) };
    (schedule_from(p, &values), Some(model.objective(&values)))
}

/// Plan aus den Spaltenwerten (Node Schritt 3).
pub fn schedule_from(p: &PlanInput<'_>, values: &[[f64; 5]]) -> Vec<PlanSlot> {
    let mut out = Vec::new();
    for (t, v) in values.iter().enumerate() {
        let [charge, discharge, mut self_w, mut export_w, _] = *v;
        let mut power = 0.0;
        if charge > 1.0 {
            power = round(charge);
        }
        if discharge > 1.0 {
            power = -round(discharge);
        }
        // F-P09b-1 (A-P09b-8): lädt und entlädt das LP zugleich (lohnt nur bei negativem Bezugspreis, Energie über die
        // Verluste), zählt die Netto-Leistung – Node meldete dann „entladen“, obwohl der Akku netto lädt. Die
        // Entlade-Anteile schrumpfen auf den Netto-Rest (laden: keine).
        if charge > 1.0 && discharge > 1.0 {
            let net = charge - discharge;
            power = round(net);
            let keep = if net < 0.0 { -net / discharge } else { 0.0 };
            self_w *= keep;
            export_w *= keep;
        }
        if power.abs() < 1.0 {
            continue;
        }
        let s = &p.price_slots[t];
        out.push(PlanSlot {
            ts: s.ts,
            end_ts: s.end_ts,
            power_w: power,
            discharge_self_w: Some(round(self_w)),
            discharge_export_w: Some(round(export_w)),
            confidence: s.confidence,
        });
    }
    out
}

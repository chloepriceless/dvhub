//! Optimale Block-Platzierung der kleinen Börsenautomatik (Node `milp-optimizer.js` `pickMilpPlanSync` @84694cce).
//!
//! Das Modell (Platzierungen, Zielfunktion, Überlappung, zeitabhängiges Energiebudget, Wiederholungsgrenze) entsteht
//! genau wie in Node; [`MilpModel::lp_text`] gibt es im CPLEX-LP-Text aus, den Node an HiGHS übergibt (Vektoren
//! vergleichen den Text Zeichen für Zeichen). Gelöst wird exakt mit eigener dynamischer Programmierung ([`solve`])
//! statt HiGHS. Haben mehrere Lösungen denselben Zielwert, kann eine andere gewählt werden (Abweichung P18-2).

use crate::small_market_automation::{
    ChainEntry, Plan, build_automation_rule_chain, expand_chain_slots, n, split_into_contiguous_segments, tfn,
};
use dvhub_types::js::math_round;
use serde_json::{Value, json};
use std::collections::HashMap;

/// Budget je Slot-Zeitpunkt (`perSlotBudgets`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotBudget {
    pub ts: f64,
    pub budget_kwh: Option<f64>,
}

struct Block {
    chain: Vec<ChainEntry>,
    expanded: Vec<f64>,
    energy: f64,
    stage: Value,
    idx: usize,
}

/// Eine mögliche Platzierung.
pub struct Placement {
    block: usize,
    pub revenue_ct: f64,
    pub energy_kwh: f64,
    pub timestamps: Vec<f64>,
}

/// Das Modell: Variablen `p0…`, Zielkoeffizienten, Nebenbedingungen (Name, Terme, rechte Seite).
pub struct MilpModel {
    blocks: Vec<Block>,
    pub placements: Vec<Placement>,
    pub objective: Vec<f64>,
    pub constraints: Vec<(String, Vec<(usize, f64)>, f64)>,
    /// Zeitpunkte der geordneten Slots (Index wie in Node `slotIndex`).
    slot_ts: Vec<f64>,
    /// Erster Slot-Index und Länge je Platzierung.
    span: Vec<(usize, usize)>,
    /// Energie-Nebenbedingungen als (Stichzeit, rechte Seite): zählt jede Platzierung, deren letzter Slot ≤ Stichzeit.
    energy_cuts: Vec<(f64, f64)>,
    /// Wiederholungsgrenze je Block-Index.
    maxrep: Vec<(usize, f64)>,
}

/// JS-Zahl als Text (`${x}`) – hier nur ganze Zahlen aus `Math.round`/`Math.ceil` bzw. NaN.
fn js_num(x: f64) -> String {
    dvhub_config::js::number_to_string(x)
}

impl MilpModel {
    /// CPLEX-LP-Text wie Node.
    pub fn lp_text(&self) -> String {
        let id = |i: usize| format!("p{i}");
        let obj: Vec<String> = self.objective.iter().enumerate().map(|(i, c)| format!("{} {}", js_num(*c), id(i))).collect();
        let mut lp = format!("Maximize\n obj: {}\nSubject To\n", obj.join(" + "));
        for (name, terms, rhs) in &self.constraints {
            let t: Vec<String> = terms
                .iter()
                .map(|(i, c)| {
                    if name.starts_with("overlap_") || name.starts_with("maxrep_") { id(*i) } else { format!("{} {}", js_num(*c), id(*i)) }
                })
                .collect();
            lp.push_str(&format!(" {name}: {} <= {}\n", t.join(" + "), js_num(*rhs)));
        }
        let vars: Vec<String> = (0..self.placements.len()).map(id).collect();
        lp.push_str(&format!("Binary\n {}\nEnd", vars.join(" ")));
        lp
    }
}

fn revenue_ct(slot: &Value, power_w: f64) -> f64 {
    let price = tfn(slot.get("ct_kwh"), Some(0.0)).unwrap_or(0.0);
    (power_w.abs() / 1000.0) * crate::small_market_automation::SLOT_DURATION_HOURS * price
}

/// Ein Block je Stufe: Regelkette, auf Slots ausgedehnte Leistungen und deren Energie; Stufen ohne Slots entfallen (eine Stufe mit 0 W bleibt als Block).
fn build_blocks(stage_list: &[Value], max_discharge_w: Option<&Value>, slot_h: f64) -> Vec<Block> {
    stage_list
        .iter()
        .enumerate()
        .map(|(idx, st)| {
            let one = Value::Array(vec![st.clone()]);
            let chain = build_automation_rule_chain(max_discharge_w, Some(&one));
            let expanded = expand_chain_slots(Some(&crate::small_market_automation::chain_raw(&chain)));
            let energy = expanded.iter().fold(0.0, |s, p| s + (p.abs() / 1000.0) * slot_h);
            Block { chain, expanded, energy, stage: st.clone(), idx }
        })
        .filter(|b| !b.expanded.is_empty())
        .collect()
}

/// Alle Fenster je Block und zusammenhängendem Abschnitt, die Erlös bringen; dazu je Fenster die Slot-Indizes.
fn build_placements(blocks: &[Block], segments: &[Vec<Value>], slot_index: &HashMap<u64, usize>) -> (Vec<Placement>, Vec<Vec<usize>>) {
    let mut placements = Vec::new();
    let mut slot_ix: Vec<Vec<usize>> = Vec::new();
    for (bi, b) in blocks.iter().enumerate() {
        let len = b.expanded.len();
        for seg in segments {
            let mut i = 0;
            while i + len <= seg.len() {
                let window = &seg[i..i + len];
                let rev = window.iter().enumerate().fold(0.0, |s, (k, slot)| s + revenue_ct(slot, b.expanded[k]));
                i += 1;
                if rev <= 0.0 {
                    continue;
                }
                let ts: Vec<f64> = window.iter().map(|s| tfn(s.get("ts"), Some(0.0)).unwrap_or(0.0)).collect();
                slot_ix.push(ts.iter().map(|t| slot_index.get(&t.to_bits()).copied().unwrap_or(usize::MAX)).collect());
                placements.push(Placement { block: bi, revenue_ct: rev, energy_kwh: b.energy, timestamps: ts });
            }
        }
    }
    (placements, slot_ix)
}

/// Energiebudget: je Stichtag (Budget je Slot) oder gesamt (`available_kwh`); liefert die Schnitte und die Budget-Tabelle.
fn energy_constraints(
    placements: &[Placement],
    per_slot_budgets: Option<&[SlotBudget]>,
    available_kwh: Option<f64>,
    constraints: &mut Vec<(String, Vec<(usize, f64)>, f64)>,
) -> (Vec<(f64, f64)>, HashMap<u64, Option<f64>>) {
    let mut energy_cuts: Vec<(f64, f64)> = Vec::new();
    let mut budget_keys: Vec<f64> = Vec::new();
    let mut budget_map: HashMap<u64, Option<f64>> = HashMap::new();
    for e in per_slot_budgets.unwrap_or(&[]) {
        if budget_map.insert(e.ts.to_bits(), e.budget_kwh).is_none() {
            budget_keys.push(e.ts);
        }
    }
    let energy_terms =
        |pl: &[usize]| -> Vec<(usize, f64)> { pl.iter().map(|i| (*i, math_round(placements[*i].energy_kwh * 10_000.0))).collect() };
    if !budget_map.is_empty() {
        let mut sorted = budget_keys.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let eligible =
            |cut: f64| -> Vec<usize> { (0..placements.len()).filter(|i| placements[*i].timestamps.iter().all(|t| *t <= cut)).collect() };
        for k in 0..sorted.len() {
            let cut = sorted[k];
            let budget = budget_map[&cut.to_bits()];
            let Some(budget) = budget.filter(|b| b.is_finite() && *b > 0.0) else { continue };
            let el = eligible(cut);
            if el.is_empty() {
                continue;
            }
            if k > 0 {
                let prev_budget = budget_map[&sorted[k - 1].to_bits()].unwrap_or(0.0);
                let prev = eligible(sorted[k - 1]);
                if prev.len() == el.len() && math_round(prev_budget * 10_000.0) == math_round(budget * 10_000.0) {
                    continue;
                }
            }
            constraints.push((format!("energy_t{k}"), energy_terms(&el), math_round(budget * 10_000.0)));
            energy_cuts.push((cut, math_round(budget * 10_000.0)));
        }
    } else if let Some(a) = available_kwh.filter(|a| a.is_finite() && *a > 0.0) {
        let all: Vec<usize> = (0..placements.len()).collect();
        constraints.push(("energy".into(), energy_terms(&all), math_round(a * 10_000.0)));
        energy_cuts.push((f64::INFINITY, math_round(a * 10_000.0)));
    }
    (energy_cuts, budget_map)
}

/// Modell aufbauen; `None` = leeres Ergebnis (keine Slots, Stufen oder lohnenden Platzierungen).
pub fn build_model(
    slots: Option<&Value>,
    stages: Option<&Value>,
    max_discharge_w: Option<&Value>,
    available_kwh: Option<f64>,
    per_slot_budgets: Option<&[SlotBudget]>,
    dur_ms: f64,
    slot_h: f64,
) -> Option<MilpModel> {
    let mut ordered: Vec<Value> = slots
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|s| dvhub_config::js::truthy(Some(s)) && tfn(s.get("ts"), None).is_some())
        .cloned()
        .collect();
    ordered.sort_by(|a, b| {
        let (x, y) = (tfn(a.get("ts"), Some(0.0)).unwrap_or(0.0), tfn(b.get("ts"), Some(0.0)).unwrap_or(0.0));
        x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
    });
    let stage_list = stages.and_then(Value::as_array).filter(|s| !s.is_empty())?;
    if ordered.is_empty() {
        return None;
    }
    let blocks = build_blocks(stage_list, max_discharge_w, slot_h);
    if blocks.is_empty() {
        return None;
    }
    // ts → Index (bei gleichen ts gewinnt der letzte, wie Map#set)
    let mut slot_index: HashMap<u64, usize> = HashMap::new();
    for (i, s) in ordered.iter().enumerate() {
        slot_index.insert(tfn(s.get("ts"), Some(0.0)).unwrap_or(0.0).to_bits(), i);
    }
    let segments = split_into_contiguous_segments(&ordered, dur_ms);
    let (placements, slot_ix) = build_placements(&blocks, &segments, &slot_index);
    if placements.is_empty() {
        return None;
    }
    let objective: Vec<f64> = placements.iter().map(|p| math_round(p.revenue_ct * 100.0)).collect();
    let mut constraints = Vec::new();
    // Überlappung: je Slot (Reihenfolge des ersten Auftretens) alle Platzierungen, wenn mehr als eine
    let mut order: Vec<usize> = Vec::new();
    let mut cover: HashMap<usize, Vec<usize>> = HashMap::new();
    for (pi, six) in slot_ix.iter().enumerate() {
        for si in six {
            let e = cover.entry(*si).or_insert_with(|| {
                order.push(*si);
                Vec::new()
            });
            e.push(pi);
        }
    }
    let mut c_idx = 0;
    for si in &order {
        let ids = &cover[si];
        if ids.len() > 1 {
            constraints.push((format!("overlap_{c_idx}"), ids.iter().map(|i| (*i, 1.0)).collect(), 1.0));
            c_idx += 1;
        }
    }
    let (energy_cuts, budget_map) = energy_constraints(&placements, per_slot_budgets, available_kwh, &mut constraints);
    let mut maxrep: Vec<(usize, f64)> = Vec::new();
    // Wiederholungen je Stufe
    let max_budget = if !budget_map.is_empty() {
        // Math.max(...values): null → 0, NaN gewinnt
        Some(budget_map.values().fold(f64::NEG_INFINITY, |m, v| {
            let x = v.unwrap_or(0.0);
            if m.is_nan() || x.is_nan() { f64::NAN } else { m.max(x) }
        }))
    } else {
        available_kwh.filter(|a| a.is_finite() && *a > 0.0)
    };
    let cap = match max_budget {
        Some(mb) => {
            let e = blocks.iter().map(|b| if b.energy == 0.0 { 1.0 } else { b.energy }).fold(f64::NEG_INFINITY, f64::max);
            let c = (mb / e).ceil();
            if c.is_nan() { f64::NAN } else { c.max(1.0) }
        }
        None => 20.0,
    };
    for (bi, b) in blocks.iter().enumerate() {
        let sp: Vec<usize> = (0..placements.len()).filter(|i| placements[*i].block == bi).collect();
        if sp.len() > 1 {
            constraints.push((format!("maxrep_s{}", b.idx), sp.iter().map(|i| (*i, 1.0)).collect(), cap));
            maxrep.push((bi, cap));
        }
    }
    let slot_ts: Vec<f64> = ordered.iter().map(|s| tfn(s.get("ts"), Some(0.0)).unwrap_or(0.0)).collect();
    let span = slot_ix.iter().map(|ix| (ix.first().copied().unwrap_or(usize::MAX), ix.len())).collect();
    Some(MilpModel { blocks, placements, objective, constraints, slot_ts, span, energy_cuts, maxrep })
}

/// Zustandsbudget des Lösers (Speicher und Rechenzeit; die Planung läuft unter der Kern-Sperre).
const MAX_STATES: usize = 600_000;
/// Zähler über alle Zustände (Stufen × Zustände).
const MAX_STATE_CELLS: usize = 4_000_000;

/// Lösen; `None` = keine optimale Lösung (Node: leeres Ergebnis) oder Zustandsbudget verbraucht – beides führt beim
/// Aufrufer zur Greedy-Planung.
///
/// Exakt über dynamische Programmierung statt HiGHS (P18-2): Platzierungen sind Fenster auf der Zeitachse, die sich
/// nicht überlappen dürfen; der Zustand ist (Slot-Index, Anzahl je Block). Alle Zahlen des Modells sind ganzzahlig
/// (Ziel ×100, Energie ×10000), der Vergleich ist exakt. Bei gleichem Zielwert gewinnt die Wahl ohne Platzierung am
/// früheren Slot (HiGHS kann eine andere gleichwertige Lösung liefern).
pub fn solve(model: &MilpModel) -> Option<Vec<bool>> {
    if model.constraints.iter().any(|(_, _, rhs)| !rhs.is_finite()) {
        return None; // Node: HiGHS verwirft den Text („NaN“)
    }
    let n = model.slot_ts.len();
    if model.span.iter().any(|(s, l)| *s == usize::MAX || s + l > n) {
        return None; // doppelte Zeitpunkte: Node-Index nicht eindeutig
    }
    let nb = model.blocks.len();
    let max_states = MAX_STATES.min(MAX_STATE_CELLS / nb.max(1));
    let energy: Vec<f64> = model.blocks.iter().map(|b| math_round(b.energy * 10_000.0)).collect();
    let cap: Vec<f64> = (0..nb).map(|b| model.maxrep.iter().find(|(x, _)| *x == b).map_or(f64::INFINITY, |(_, c)| *c)).collect();
    let mut starts: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
    for (pi, (s, _)) in model.span.iter().enumerate() {
        starts[*s].push(pi);
    }
    let ts_at = |i: usize| if i < n { model.slot_ts[i] } else { f64::INFINITY };
    // Stichzeiten in [lo, hi) mit Energie e prüfen
    let ok =
        |lo: f64, hi: f64, e: f64| model.energy_cuts.iter().all(|(t, rhs)| !(*t >= lo && (*t < hi || hi == f64::INFINITY)) || e <= *rhs);
    type Key = (usize, Vec<u32>);
    let mut memo: std::collections::HashMap<Key, Option<(f64, Option<usize>)>> = std::collections::HashMap::new();
    fn go(
        i: usize,
        counts: &mut Vec<u32>,
        model: &MilpModel,
        energy: &[f64],
        cap: &[f64],
        starts: &[Vec<usize>],
        ts_at: &dyn Fn(usize) -> f64,
        ok: &dyn Fn(f64, f64, f64) -> bool,
        memo: &mut std::collections::HashMap<Key, Option<(f64, Option<usize>)>>,
        max_states: usize,
    ) -> Option<f64> {
        if i >= model.slot_ts.len() {
            return Some(0.0);
        }
        let key = (i, counts.clone());
        if let Some(v) = memo.get(&key) {
            return v.map(|(o, _)| o);
        }
        if memo.len() >= max_states {
            return None; // Budget verbraucht: `solve` verwirft das Ergebnis
        }
        let e: f64 = counts.iter().zip(energy).map(|(c, e)| f64::from(*c) * e).sum();
        let mut best: Option<(f64, Option<usize>)> = None;
        if ok(ts_at(i), ts_at(i + 1), e)
            && let Some(o) = go(i + 1, counts, model, energy, cap, starts, ts_at, ok, memo, max_states)
        {
            best = Some((o, None));
        }
        for &p in &starts[i] {
            let b = model.placements[p].block;
            let (s, len) = model.span[p];
            let j = s + len - 1;
            if f64::from(counts[b] + 1) > cap[b] || !ok(ts_at(i), ts_at(j), e) || !ok(ts_at(j), ts_at(j + 1), e + energy[b]) {
                continue;
            }
            counts[b] += 1;
            let r = go(j + 1, counts, model, energy, cap, starts, ts_at, ok, memo, max_states);
            counts[b] -= 1;
            if let Some(o) = r {
                let v = o + model.objective[p];
                if best.is_none_or(|(bo, _)| v > bo) {
                    best = Some((v, Some(p)));
                }
            }
        }
        memo.insert(key, best);
        best.map(|(o, _)| o)
    }
    let mut counts = vec![0_u32; nb];
    let best = go(0, &mut counts, model, &energy, &cap, &starts, &ts_at, &ok, &mut memo, max_states);
    if memo.len() >= max_states {
        return None;
    }
    best?;
    // Wahl nachverfolgen
    let mut chosen = vec![false; model.placements.len()];
    let mut i = 0;
    let mut counts = vec![0_u32; nb];
    while i < n {
        let Some(Some((_, pick))) = memo.get(&(i, counts.clone())).copied() else { break };
        match pick {
            None => i += 1,
            Some(p) => {
                chosen[p] = true;
                counts[model.placements[p].block] += 1;
                let (s, len) = model.span[p];
                i = s + len;
            }
        }
    }
    Some(chosen)
}

/// Plan aus der Auswahl (Node: Platzierungen chronologisch, Kette, Spitze, Blöcke).
pub fn plan_from(model: &MilpModel, chosen: &[bool]) -> Plan {
    let mut sel: Vec<&Placement> = model.placements.iter().zip(chosen).filter(|(_, c)| **c).map(|(p, _)| p).collect();
    sel.sort_by(|a, b| a.timestamps[0].partial_cmp(&b.timestamps[0]).unwrap_or(std::cmp::Ordering::Equal));
    let mut selected = Vec::new();
    let mut chain = Vec::new();
    let mut total = 0.0;
    let mut peak = 0.0;
    for p in &sel {
        let b = &model.blocks[p.block];
        selected.extend(p.timestamps.iter().map(|t| n(*t)));
        chain.extend(b.chain.iter().map(|e| ChainEntry { power_w: e.power_w, slots: e.slots.max(0.0) }));
        total += p.revenue_ct;
        let bp = b.expanded.iter().fold(0.0_f64, |m, e| m.max(e.abs()));
        if bp > peak {
            peak = bp;
        }
    }
    let blocks = sel
        .iter()
        .map(|p| json!({"stage": model.blocks[p.block].stage, "startTs": n(p.timestamps[0]), "revenueCt": n(p.revenue_ct), "slots": p.timestamps.len()}))
        .collect();
    Plan { selected, total_revenue_ct: total, chain, peak_discharge_w: peak, blocks: Some(blocks), engine: Some("milp".into()) }
}

/// Leeres MILP-Ergebnis.
pub fn empty_plan() -> Plan {
    Plan {
        selected: Vec::new(),
        total_revenue_ct: 0.0,
        chain: Vec::new(),
        peak_discharge_w: 0.0,
        blocks: Some(Vec::new()),
        engine: Some("milp".into()),
    }
}

/// Node `pickMilpPlanSync(args, highs)` mit geladenem Löser.
pub fn pick_milp_plan(
    slots: Option<&Value>,
    stages: Option<&Value>,
    max_discharge_w: Option<&Value>,
    available_kwh: Option<f64>,
    per_slot_budgets: Option<&[SlotBudget]>,
    dur_ms: f64,
    slot_h: f64,
) -> Plan {
    let Some(model) = build_model(slots, stages, max_discharge_w, available_kwh, per_slot_budgets, dur_ms, slot_h) else {
        return empty_plan();
    };
    match solve(&model) {
        Some(c) => plan_from(&model, &c),
        None => empty_plan(),
    }
}

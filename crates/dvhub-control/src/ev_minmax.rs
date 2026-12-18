//! E-Auto: Mindest-Ladestand bis zur Abfahrt + Max-Ladestand „wenn günstig“ (Christin 07.11.2026: SoC statt km).
//!
//! Port von Node `services/optimizer/ev-minmax.js` @ `feat/vcl-tor` 8c0f34ea (dort aus `eos-bench/ev-minmax/evsim.py`).
//! Reine Rechnung ohne Zustand, alles in Prozent Ladestand:
//!
//! 1. [`propagate_min`] – vorausschauendes Mindestziel rückwärts über die Fahrten der nächsten 8 Tage:
//!    `req_k = max(min_k, req_{k+1} + Fahrt_k − nachladbar(Ankunft_k → Abfahrt_{k+1}))`.
//! 2. [`derive_ev_min_max`] – EOS-Parameter je Lauf: Mindestziel, Max „wenn günstig“ (`max(evMaxSocPct, Mindestziel)`),
//!    Bewertungszeitpunkt E.
//! 3. [`value_steps`] – Wert der Energie über dem Ziel: Rückwärts-DP über die Viertelstunden ([`future_cost_curve`]),
//!    erst PV-Überschuss zum Einspeisepreis, dann Netz; je 5-%-Band die Ersparnis je kWh, minus Abschlag, gedeckelt
//!    beim höchsten Bezugspreis, nicht steigend.
//!
//! Gleitkomma in derselben Reihenfolge wie Node (Ziel: bitgleich, die DP-Kurven der Vektoren sind `Float64Array`).
//! Zeitzone: nur Europe/Berlin ([`crate::tz`], P5-3).

use crate::js::{max, min, or_zero};
use crate::tz::{berlin_offset_ms, civil_from_days, days_from_civil};
use dvhub_types::js::{math_round, round_fixed};

pub const SLOT_MS: f64 = 15.0 * 60_000.0;
/// Vorausschau der Wertbestimmung ab E (Tage).
pub const EV_PLAN_LOOKAHEAD_DAYS: f64 = 7.0;
/// Vorausschau des Mindestziels ab der nächsten Abfahrt (Tage).
pub const PROPAGATE_HORIZON_DAYS: f64 = 8.0;
/// SoC-Raster der DP: 1/16 einer Viertelstunde mit voller Leistung.
pub const DP_STEPS_PER_SLOT: usize = 16;
/// Strafe für ein verfehltes Mindestziel (€ je Prozentpunkt).
pub const MISS_EUR_PER_PCT: f64 = 1.0;
/// Breite der Wertstufen (Prozentpunkte).
pub const VALUE_BIN_PCT: f64 = 5.0;
/// Ladewirkungsgrad des Autos.
pub const EV_CHARGE_EFFICIENCY: f64 = 0.88;
/// Standard-Max-Ladestand „wenn günstig“ (%).
pub const EV_MAX_SOC_DEFAULT: f64 = 80.0;
/// Standard-Sicherheitsabschlag (ct je kWh AC).
pub const EV_VALUE_MARGIN_CT_DEFAULT: f64 = 1.0;

const DAY_MS: i64 = 86_400_000;

/// Eine Fahrt. Felder wie Node (`Number(x)`); Mindest-/Fahrt-% werden bei Gebrauch mit `|| 0` gelesen.
pub trait TripLike {
    fn dep_ms(&self) -> f64;
    fn ret_ms(&self) -> f64;
    /// Verbrauch der Fahrt (%), `Number(x.tripPct)`
    fn trip_pct(&self) -> f64;
    /// Mindest-Ladestand bei dieser Abfahrt (%), `Number(x.minPct)`
    fn min_pct(&self) -> f64;
    /// laufende Fahrt (`src === 'current'`) – kein Ziel, zählt aber für „unterwegs“
    fn is_current(&self) -> bool;
}

/// Einfache Fahrt.
#[derive(Debug, Clone, PartialEq)]
pub struct Trip {
    pub dep_ms: f64,
    pub ret_ms: f64,
    pub trip_pct: f64,
    pub min_pct: f64,
    pub current: bool,
}

impl TripLike for Trip {
    fn dep_ms(&self) -> f64 {
        self.dep_ms
    }
    fn ret_ms(&self) -> f64 {
        self.ret_ms
    }
    fn trip_pct(&self) -> f64 {
        self.trip_pct
    }
    fn min_pct(&self) -> f64 {
        self.min_pct
    }
    fn is_current(&self) -> bool {
        self.current
    }
}

/// Ortszeit-Bestandteile in Europe/Berlin (Jahr, Monat, Tag, Stunde, Minute).
fn local_parts(ms: f64) -> (i64, u32, u32, i64, i64) {
    // `new Date(ms)` schneidet Bruchteile Richtung 0 ab
    let t = ms.trunc() as i64;
    let local = t + berlin_offset_ms(t);
    let (y, m, d) = civil_from_days(local.div_euclid(DAY_MS));
    let r = local.rem_euclid(DAY_MS);
    (y, m, d, r / 3_600_000, (r / 60_000) % 60)
}

/// `Date.UTC(year, month - 1, day, hour, minute)` mit Überlauf wie JS (Tag ganzzahlig abgeschnitten).
fn date_utc(year: i64, month: u32, day: f64, hour: i64, minute: i64) -> f64 {
    let days = days_from_civil(year, month, 1) + day.trunc() as i64 - 1;
    (days * DAY_MS + hour * 3_600_000 + minute * 60_000) as f64
}

/// Lokale Wanduhrzeit → UTC-ms (Node `ev-departure.js` `zonedToUtcMs`, zwei Schritte wegen Umstellungen).
pub fn zoned_to_utc_ms(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> f64 {
    let guess = date_utc(year, month, f64::from(day), hour, minute);
    let off = |t: f64| berlin_offset_ms(t.trunc() as i64) as f64;
    let utc = guess - off(guess);
    guess - off(utc)
}

/// Gleiche Wanduhrzeit `days` Tage später (über eine Zeitumstellung 167 bzw. 169 h). Node `addLocalDays`.
pub fn add_local_days(ms: f64, days: f64) -> f64 {
    let (y, m, d, h, mi) = local_parts(ms);
    let t = date_utc(y, m, f64::from(d) + days, 0, 0) as i64;
    let (ty, tm, td) = civil_from_days(t.div_euclid(DAY_MS));
    let sec = (ms / 1000.0).floor() % 60.0;
    zoned_to_utc_ms(ty, tm, td, h, mi) + sec * 1000.0
}

/// Viertelstunde des Tages in Ortszeit (0..95). Node `todKey`.
pub fn tod_key(ms: f64) -> u32 {
    let (_, _, _, h, mi) = local_parts(ms);
    (h * 4 + mi / 15) as u32
}

/// Gespeicherte % je Viertelstunde mit voller Leistung. Node `slotStoredPct`.
pub fn slot_stored_pct(charge_w: f64, eta: f64, capacity_wh: f64, slot_ms: f64) -> f64 {
    charge_w * (slot_ms / 1000.0) / 3600.0 * eta / capacity_wh * 100.0
}

/// Node `rint` (numpy.round-Ersatz): halbe Werte zur geraden Zahl.
pub fn rint(y: f64) -> f64 {
    let r = math_round(y);
    if (y - y.trunc()).abs() == 0.5 && r % 2.0 != 0.0 { r - 1.0 } else { r }
}

/// `rint(x · 10⁶) / 10⁶`
pub fn round6(x: f64) -> f64 {
    rint(x * 1e6) / 1e6
}

/// numpy.interp für aufsteigende `x` (Zeiger statt Suche), Formel wie numpy. Node `interpSorted`.
fn interp_sorted(x: &[f64], xp: &[f64], fp: &[f64], out: &mut [f64]) {
    let last = xp.len() - 1;
    let mut j = 0usize;
    for (s, &v) in x.iter().enumerate() {
        if v >= xp[last] {
            out[s] = fp[last];
            continue;
        }
        if v < xp[0] {
            out[s] = fp[0];
            continue;
        }
        if j > 0 && xp[j] > v {
            j = 0;
        }
        while j < last && xp[j + 1] <= v {
            j += 1;
        }
        if xp[j] == v {
            out[s] = fp[j];
            continue;
        }
        let slope = (fp[j + 1] - fp[j]) / (xp[j + 1] - xp[j]);
        out[s] = slope * (v - xp[j]) + fp[j];
    }
}

/// numpy.interp für einen Wert (Halbierung). Node `interpOne`.
fn interp_one(v: f64, xp: &[f64], fp: &[f64]) -> f64 {
    let last = xp.len() - 1;
    if v >= xp[last] {
        return fp[last];
    }
    if v < xp[0] {
        return fp[0];
    }
    let (mut lo, mut hi) = (0usize, last);
    while hi - lo > 1 {
        let mid = (lo + hi) >> 1;
        if xp[mid] <= v {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    if xp[lo] == v {
        return fp[lo];
    }
    let slope = (fp[lo + 1] - fp[lo]) / (xp[lo + 1] - xp[lo]);
    slope * (v - xp[lo]) + fp[lo]
}

/// Nach Abfahrt sortiert, stabil (JS `sort((a, b) => a.depMs - b.depMs)`).
fn sorted_by_dep<'a, T: TripLike + 'a>(it: impl IntoIterator<Item = &'a T>) -> Vec<&'a T> {
    let mut v: Vec<&T> = it.into_iter().collect();
    v.sort_by(|a, b| (a.dep_ms() - b.dep_ms()).partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal));
    v
}

/// Mindest-Ladestand bei der ERSTEN Abfahrt, damit jedes spätere Mindestziel der nächsten `horizon_days` Tage
/// erreichbar bleibt. `future` nach Abfahrt sortiert. Node `propagateMin`.
pub fn propagate_min<T: TripLike>(future: &[&T], charge_w: f64, eta: f64, capacity_wh: f64, horizon_days: f64) -> f64 {
    let Some(first) = future.first() else { return 0.0 };
    let lim = add_local_days(first.dep_ms(), horizon_days);
    let chain: Vec<&&T> = future.iter().filter(|x| x.dep_ms() <= lim).collect();
    // Node würfe hier bei leerer Kette (nur bei nicht-numerischer Abfahrt möglich).
    let Some(last) = chain.last() else { return 0.0 };
    let mut req = or_zero(last.min_pct());
    for k in (0..chain.len().saturating_sub(1)).rev() {
        let hours = max(0.0, ((chain[k + 1].dep_ms() - chain[k].ret_ms()) / 1000.0) / 3600.0);
        let chargeable = hours * charge_w * eta / capacity_wh * 100.0;
        req = max(or_zero(chain[k].min_pct()), req + or_zero(chain[k].trip_pct()) - chargeable);
    }
    min(100.0, req)
}

/// Median des PV-Überschusses (Wh je Viertelstunde) je Viertelstunde in Ortszeit; Einträge `(ms, wh)` schon mit
/// `Number()` gelesen, nicht endliche übersprungen. Ergebnis in Reihenfolge des ersten Auftretens. Node
/// `medianSurplusProfile`.
pub fn median_surplus_profile(entries: &[(f64, f64)]) -> Vec<(u32, f64)> {
    let mut by: Vec<(u32, Vec<f64>)> = Vec::new();
    for &(ms, wh) in entries {
        if !ms.is_finite() || !wh.is_finite() {
            continue;
        }
        let key = tod_key(ms);
        match by.iter_mut().find(|(k, _)| *k == key) {
            Some((_, l)) => l.push(wh),
            None => by.push((key, vec![wh])),
        }
    }
    by.into_iter()
        .map(|(key, mut v)| {
            v.sort_by(|a, b| (a - b).partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal));
            let m = v.len() >> 1;
            (key, if v.len() % 2 == 1 { v[m] } else { (v[m - 1] + v[m]) / 2.0 })
        })
        .collect()
}

/// Eingänge von [`future_cost_curve`]. Reihen je Viertelstunde ab `base_ms`; ein Index außerhalb gilt als
/// `undefined` (NaN bzw. 0 beim PV-Überschuss).
pub struct CostInput<'a, T: TripLike> {
    pub base_ms: f64,
    pub slot_ms: f64,
    /// Bezugspreis (ct/kWh), `Number(x)`
    pub import_ct: &'a [f64],
    /// Einspeisepreis (ct/kWh), `Number(x)`
    pub feed_in_ct: &'a [f64],
    /// PV-Überschuss (Wh je Viertelstunde), `Number(x)`
    pub surplus_wh: &'a [f64],
    pub e_ms: f64,
    pub top_pct: f64,
    pub trips: &'a [T],
    pub capacity_wh: f64,
    pub eta: f64,
    pub charge_w: f64,
    pub window_days: f64,
    /// kürzeres Fenster, wenn die Preise nicht so weit reichen (nur endlich zählt)
    pub window_end_ms: Option<f64>,
}

impl<T: TripLike> Clone for CostInput<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: TripLike> Copy for CostInput<'_, T> {}

/// Zusatzangaben der DP (Node `info`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostInfo {
    pub e_ms: f64,
    pub n_trips: usize,
    pub imp_max_ct: f64,
    pub dp_cap: f64,
}

/// Ergebnis der DP: SoC-Raster und erwartete Ladekosten (€) je Rasterpunkt bei E.
#[derive(Debug, Clone, PartialEq)]
pub struct CostCurve {
    pub grid: Vec<f64>,
    pub cost: Vec<f64>,
    pub info: CostInfo,
}

fn at(list: &[f64], i: f64) -> f64 {
    if i >= 0.0 && i.fract() == 0.0 && (i as usize) < list.len() { list[i as usize] } else { f64::NAN }
}

/// Obergrenze für die Rasterpunkte der Kostenkurve. Echte Fälle liegen bei einigen hundert (50 kWh, 11 kW: etwa 330).
pub const MAX_COST_GRID_POINTS: f64 = 20_000.0;

/// Würde die Kostenkurve mehr als [`MAX_COST_GRID_POINTS`] Rasterpunkte brauchen (obere Schranke bei 100 %)? `NaN`
/// zählt nicht (die Schleife läuft dann wie in Node nicht).
pub fn cost_grid_too_large(charge_w: f64, eta: f64, capacity_wh: f64, slot_ms: f64) -> bool {
    let g = slot_stored_pct(charge_w, eta, capacity_wh, slot_ms) / DP_STEPS_PER_SLOT as f64;
    100.0 / g > MAX_COST_GRID_POINTS
}

/// Erwartete Ladekosten C(SoC bei E) für das Fenster ab E (Rückwärts-DP). Energie, die am Ende übrig ist, zählt
/// nichts. Node `futureCostCurve`.
pub fn future_cost_curve<T: TripLike>(p: &CostInput<'_, T>) -> CostCurve {
    let idx = |ms: f64| ((ms - p.base_ms) / p.slot_ms).floor();
    let w_end = p.window_end_ms.filter(|x| x.is_finite()).unwrap_or_else(|| add_local_days(p.e_ms, p.window_days));
    let all = sorted_by_dep(p.trips.iter());
    let in_win: Vec<&T> = all.iter().copied().filter(|x| p.e_ms <= x.dep_ms() && x.dep_ms() < w_end).collect();
    let top = p.top_pct;
    let mut cap = top;
    for x in &in_win {
        cap = max(cap, min(100.0, or_zero(x.min_pct())));
    }
    let g = slot_stored_pct(p.charge_w, p.eta, p.capacity_wh, p.slot_ms) / DP_STEPS_PER_SLOT as f64;
    // Set mit SameValueZero, dann aufsteigend sortiert.
    let mut pts: Vec<f64> = Vec::new();
    let mut add_pt = |v: f64| {
        if !pts.iter().any(|q| *q == v || (q.is_nan() && v.is_nan())) {
            pts.push(v);
        }
    };
    let n_ar = (cap / g).ceil();
    let mut i = 0.0;
    while i < n_ar {
        add_pt(round6(i * g));
        i += 1.0;
    }
    add_pt(0.0);
    add_pt(round6(cap));
    for x in &in_win {
        let (mn, tr) = (or_zero(x.min_pct()), or_zero(x.trip_pct()));
        for q in [mn, tr, mn + tr] {
            if q >= 0.0 && q <= cap {
                add_pt(round6(q));
            }
        }
    }
    pts.sort_by(|a, b| (a - b).partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal));
    let grid = pts;
    let n = grid.len();
    let (i_e, i_w) = (idx(p.e_ms), idx(w_end));
    let wh_per_pct_ac = p.capacity_wh / 100.0 / p.eta;
    // Map Abfahrts-Slot → Fahrt (spätere überschreiben, Reihenfolge des ersten Auftretens).
    let mut dep_at: Vec<(f64, &T)> = Vec::new();
    for &x in &in_win {
        let k = idx(x.dep_ms());
        match dep_at.iter_mut().find(|(s, _)| *s == k) {
            Some(e) => e.1 = x,
            None => dep_at.push((k, x)),
        }
    }
    let span = max(0.0, i_w - i_e);
    let span = if span.is_finite() { span as usize } else { 0 };
    let mut away = vec![false; span];
    for x in &all {
        let a0 = max(idx(x.dep_ms()), i_e);
        let a1 = min(idx(x.ret_ms()), i_w);
        let mut i = a0;
        while i < a1 {
            let k = i - i_e;
            if k >= 0.0 && (k as usize) < span {
                away[k as usize] = true;
            }
            i += 1.0;
        }
    }
    let mut dep_slots: Vec<f64> = dep_at.iter().map(|(k, _)| *k).collect();
    dep_slots.sort_by(|a, b| (a - b).partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal));
    let dep_of = |i: f64| dep_at.iter().find(|(k, _)| *k == i).map(|(_, x)| *x);
    let mut adds_cache: Vec<(f64, Vec<(Vec<f64>, Vec<f64>)>)> = Vec::new();
    let mut v_next = vec![0.0; n];
    let mut tmp = vec![0.0; n];
    let mut after = vec![0.0; n];
    let mut di = dep_slots.len() as isize - 1;
    let mut i = i_w - 1.0;
    while i >= i_e {
        let is_away = {
            let k = i - i_e;
            k >= 0.0 && (k as usize) < span && away[k as usize]
        };
        let mut v_cur = if !is_away {
            let surplus = or_zero(at(p.surplus_wh, i));
            while di >= 0 && dep_slots[di as usize] > i {
                di -= 1;
            }
            let nxt = dep_slots.get((di + 1) as usize).copied();
            let limit = match nxt.and_then(dep_of) {
                Some(x) => max(top, min(100.0, or_zero(x.min_pct()))),
                None => top,
            };
            let (fit, imp) = (at(p.feed_in_ct, i), at(p.import_ct, i));
            let mut best = v_next.clone();
            let pos = match adds_cache.iter().position(|(l, _)| *l == limit || (l.is_nan() && limit.is_nan())) {
                Some(pos) => pos,
                None => {
                    let mut a = Vec::with_capacity(DP_STEPS_PER_SLOT);
                    for k in 1..=DP_STEPS_PER_SLOT {
                        let add: Vec<f64> = grid.iter().map(|gs| max(min(gs + k as f64 * g, limit) - gs, 0.0)).collect();
                        let xs: Vec<f64> = grid.iter().zip(&add).map(|(gs, a)| gs + a).collect();
                        a.push((add, xs));
                    }
                    adds_cache.push((limit, a));
                    adds_cache.len() - 1
                }
            };
            for (add, xs) in &adds_cache[pos].1 {
                interp_sorted(xs, &grid, &v_next, &mut tmp);
                for s in 0..n {
                    let e_ac = add[s] * wh_per_pct_ac;
                    let pv_part = min(e_ac, surplus);
                    let cost = (pv_part * fit + (e_ac - pv_part) * imp) / 1e5;
                    let v = cost + tmp[s];
                    if v < best[s] {
                        best[s] = v;
                    }
                }
            }
            best
        } else {
            v_next.clone()
        };
        if let Some(x) = dep_of(i) {
            let (tr, mn) = (or_zero(x.trip_pct()), or_zero(x.min_pct()));
            for s in 0..n {
                after[s] = max(grid[s] - tr, 0.0);
            }
            interp_sorted(&after, &grid, &v_cur, &mut tmp);
            v_cur = (0..n)
                .map(|s| {
                    let a = grid[s] - tr;
                    let short = max(mn - grid[s], 0.0) + max(-a, 0.0);
                    tmp[s] + MISS_EUR_PER_PCT * short
                })
                .collect();
        }
        v_next = v_cur;
        i -= 1.0;
    }
    let mut imp_max = f64::NEG_INFINITY;
    let mut i = i_e;
    while i < i_w {
        imp_max = max(imp_max, at(p.import_ct, i));
        i += 1.0;
    }
    CostCurve { grid, cost: v_next, info: CostInfo { e_ms: p.e_ms, n_trips: in_win.len(), imp_max_ct: imp_max, dp_cap: cap } }
}

/// Ergebnis von [`value_steps`].
#[derive(Debug, Clone, PartialEq)]
pub enum ValueSteps {
    /// `max ≤ min` – nichts zu werten (`info: {reason: 'max <= min'}`).
    MaxNotAboveMin,
    /// Kein Abfahrtstermin im Fenster (`reason: 'no trip in window'`).
    NoTripInWindow { info: CostInfo, s_e: f64 },
    /// Das Raster der Kostenkurve würde zu groß (riesige Kapazität, Ladeleistung 0): nur Mindestziel, keine Stufen.
    /// Nur in Rust (V-REST1): Node hat keine Obergrenze und rechnet dort praktisch endlos.
    GridTooLarge,
    /// Stufen `[(bis %, € je kWh)]`, `c_se` = Kosten bei sE (3 Stellen).
    Steps { steps: Vec<(f64, f64)>, info: CostInfo, s_e: f64, c_se: f64 },
}

/// Eingänge von [`value_steps`] zusätzlich zur Kostenkurve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueInput {
    /// Ladestand bei E (%), `Number(sEPct)`
    pub s_e_pct: f64,
    /// `Number(maxPct)`
    pub max_pct: f64,
    pub margin_ct: f64,
    pub bin_pct: f64,
}

/// Wertstufen für EOS: € je gespeicherter kWh über sE, in Bändern bis zum Max. `cost.top_pct` wird hier gesetzt.
/// Node `valueSteps(args)`.
pub fn value_steps<T: TripLike>(v: &ValueInput, cost: &CostInput<'_, T>) -> ValueSteps {
    let top = min(v.max_pct, 100.0);
    let s_e = v.s_e_pct;
    // `!(top > sE + 1e-6)`: auch NaN → nichts zu werten
    if top.partial_cmp(&(s_e + 1e-6)) != Some(std::cmp::Ordering::Greater) {
        return ValueSteps::MaxNotAboveMin;
    }
    if cost_grid_too_large(cost.charge_w, cost.eta, cost.capacity_wh, cost.slot_ms) {
        return ValueSteps::GridTooLarge;
    }
    let curve = future_cost_curve(&CostInput { top_pct: top, ..*cost });
    let s_e_r = round_fixed(s_e, 2);
    if curve.info.n_trips == 0 {
        return ValueSteps::NoTripInWindow { info: curve.info, s_e: s_e_r };
    }
    let eta = cost.eta;
    let cap_eur = curve.info.imp_max_ct / eta / 100.0;
    let c = |soc: f64| interp_one(soc, &curve.grid, &curve.cost);
    let mut out: Vec<(f64, f64)> = Vec::new();
    let mut a = s_e;
    while a < top - 1e-6 {
        let b = min(top, a + v.bin_pct);
        let kwh = (b - a) / 100.0 * cost.capacity_wh / 1000.0;
        let mut val = (c(a) - c(b)) / kwh - v.margin_ct / eta / 100.0;
        val = min(max(val, 0.0), cap_eur);
        if let Some(last) = out.last() {
            val = min(val, last.1);
        }
        out.push((round_fixed(b, 3), round_fixed(val, 5)));
        a = b;
    }
    while out.last().is_some_and(|l| l.1 <= 0.0) {
        out.pop();
    }
    ValueSteps::Steps { steps: out, info: curve.info, s_e: s_e_r, c_se: round_fixed(c(s_e), 3) }
}

/// Eingänge von [`derive_ev_min_max`] (Node-Werte schon mit `Number()` gelesen).
pub struct DeriveInput<'a, T: TripLike> {
    pub now_ms: f64,
    /// jetzt (angesteckt) bzw. Ankunft (Vorplanung); nicht endlich → `now_ms`
    pub ref_ms: f64,
    pub trips: &'a [T],
    /// `Number(maxSocPct)`; ≤ 0 oder nicht endlich = aus
    pub max_soc_pct: f64,
    /// `None` = `null`/`undefined`, sonst `Number(socPct)`
    pub soc_pct: Option<f64>,
    /// `Number(ctrlEndMs)`
    pub ctrl_end_ms: f64,
    pub propagate: bool,
    pub charge_w: f64,
    pub eta: f64,
    pub capacity_wh: f64,
}

/// EOS-Parameter des Autos je Lauf. `future` = die Fahrten ab `ref`, nach Abfahrt sortiert (ohne die laufende).
#[derive(Debug, Clone, PartialEq)]
pub struct EvMinMax<'a, T> {
    pub min_soc_pct: f64,
    pub min_week_pct: f64,
    pub propagated_pct: f64,
    pub max_soc_pct: f64,
    pub max_active: bool,
    pub value_active: bool,
    pub initial_soc_pct: Option<f64>,
    pub deadline_ms: f64,
    pub e_ms: f64,
    pub future: Vec<&'a T>,
}

/// Node `deriveEvMinMax`: `None`, wenn keine künftige Fahrt.
pub fn derive_ev_min_max<'a, T: TripLike>(a: &DeriveInput<'a, T>) -> Option<EvMinMax<'a, T>> {
    let r = if a.ref_ms.is_finite() { a.ref_ms } else { a.now_ms };
    let future = sorted_by_dep(a.trips.iter().filter(|x| !x.is_current() && x.dep_ms() >= r && x.dep_ms() > a.now_ms));
    let nxt = *future.first()?;
    let propagated =
        if a.propagate { propagate_min(&future, a.charge_w, a.eta, a.capacity_wh, PROPAGATE_HORIZON_DAYS) } else { or_zero(nxt.min_pct()) };
    let mn = min(100.0, max(0.0, (propagated - 1e-9).ceil()));
    let max_active = a.max_soc_pct.is_finite() && a.max_soc_pct > 0.0;
    let mx = if max_active { max(min(100.0, math_round(a.max_soc_pct)), mn) } else { 100.0 };
    let initial = a.soc_pct.filter(|s| s.is_finite()).map(|s| max(0.0, min(100.0, (s + 1e-9).floor())));
    let end = a.ctrl_end_ms;
    let e_ms = if end.is_finite() && end > a.now_ms && nxt.dep_ms().partial_cmp(&end) != Some(std::cmp::Ordering::Less) {
        end
    } else {
        nxt.dep_ms()
    };
    Some(EvMinMax {
        min_soc_pct: mn,
        min_week_pct: or_zero(nxt.min_pct()),
        propagated_pct: propagated,
        max_soc_pct: mx,
        max_active,
        value_active: max_active && mx > mn,
        initial_soc_pct: initial,
        deadline_ms: nxt.dep_ms(),
        e_ms,
        future,
    })
}

/// PV-Überschuss je Viertelstunde ab `base_ms` für `n` Slots: Prognose, wo sie reicht (`known`), dahinter der Median
/// je Viertelstunde (`profile`). Node `buildSurplusSeries`.
pub fn build_surplus_series(
    base_ms: f64,
    slot_ms: f64,
    n: usize,
    known: impl Fn(f64) -> Option<f64>,
    profile: impl Fn(u32) -> Option<f64>,
) -> Vec<f64> {
    (0..n)
        .map(|i| {
            let ms = base_ms + i as f64 * slot_ms;
            match known(ms).filter(|k| k.is_finite()) {
                Some(k) => max(0.0, k),
                None => profile(tod_key(ms)).unwrap_or(0.0),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trip(dep_h: f64, ret_h: f64, trip_pct: f64, min_pct: f64) -> Trip {
        let base = 1_794_855_600_000.0; // 2026-11-17 22:00 UTC
        Trip { dep_ms: base + dep_h * 3.6e6, ret_ms: base + ret_h * 3.6e6, trip_pct, min_pct, current: false }
    }

    #[test]
    fn mindestziel_vorausschauend() {
        // zwei Fahrten 2 h auseinander: das zweite Ziel muss schon bei der ersten Abfahrt mit drin sein
        let a = trip(10.0, 11.0, 30.0, 40.0);
        let b = trip(13.0, 14.0, 20.0, 60.0);
        let f = vec![&a, &b];
        let r = propagate_min(&f, 11000.0, EV_CHARGE_EFFICIENCY, 75000.0, PROPAGATE_HORIZON_DAYS);
        let nachladbar = 2.0 * 11000.0 * 0.88 / 75000.0 * 100.0;
        assert!((r - (60.0 + 30.0 - nachladbar)).abs() < 1e-9, "{r}");
    }

    #[test]
    fn rint_halbe_zur_geraden() {
        assert_eq!((rint(2.5), rint(3.5), rint(-2.5), rint(-3.5), rint(2.4)), (2.0, 4.0, -2.0, -4.0, 2.0));
    }

    #[test]
    fn ortstage_ueber_umstellung() {
        // 24.10.2026 12:00 Berlin (MESZ) + 7 Tage = 31.10.2026 12:00 Berlin (MEZ): 169 h
        let ms = zoned_to_utc_ms(2026, 10, 24, 12, 0);
        assert_eq!(add_local_days(ms, 7.0) - ms, 169.0 * 3.6e6);
        assert_eq!(tod_key(ms), 48);
    }
}

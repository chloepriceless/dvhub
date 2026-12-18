//! Viertelstunden-Budget für Peak Shaving (P1). Port von Node `services/peak-shaving/budget.js` @84694cce.
//!
//! RLM rechnet den Leistungspreis auf den höchsten 15-Minuten-MITTELWERT des Netzbezugs. Je Viertelstunde (lokal
//! :00/:15/:30/:45) führt DVhub ein Energiebudget:
//!
//! * Budget = Grenze × 15 min
//! * verbraucht = Σ Netzbezug × gemessener Abstand (monotone Uhr), Einspeisung zählt 0
//! * erlaubt = (Budget − Abstand × 15 min − verbraucht) / Restzeit der Viertelstunde
//!
//! Harte Absicherung: ist einer der Punkte in [`decide_budget`] nicht sicher, gilt sofort der Deckel auf den
//! Augenblickswert (Grenze − Abstand). Lücken zählen konservativ als Bezug mindestens an der Grenze. Rein: keine Uhr,
//! kein Zustand außer dem übergebenen.

use super::{BudgetBattery, zone_offset_ms};
use crate::js::{max, min, or_zero};
use dvhub_types::js::math_round;

pub const SLOT_MS: f64 = 15.0 * 60_000.0;
/// Zwei Messwerte, die weiter auseinander liegen, gelten als Lücke (Zähler alle 2 s, Rückfalltakt 5 s).
pub const SAMPLE_MAX_GAP_MS: f64 = 10_000.0;
/// Mehr Lücke je Viertelstunde → Messwerte unsicher → Augenblickswert.
pub const BUDGET_MAX_GAP_MS: f64 = 60_000.0;
/// Kürzerer Rest → Augenblickswert (der Akku braucht Sekunden, bis er einer neuen Vorgabe folgt).
pub const BUDGET_MIN_REMAINING_MS: f64 = 60_000.0;
/// Ladestand muss mindestens so viele Prozentpunkte über dem Boden liegen.
pub const BUDGET_SOC_HEADROOM_PCT: f64 = 5.0;
/// Reserve der Entladeleistung: mindestens 500 W bzw. 10 % der Entladeleistung bleiben ungenutzt.
pub const BUDGET_DISCHARGE_RESERVE_MIN_W: f64 = 500.0;
pub const BUDGET_DISCHARGE_RESERVE_PCT: f64 = 10.0;
/// Wanduhr und monotone Uhr laufen um mehr auseinander → Uhrsprung (NTP, Hand-Einstellung).
pub const CLOCK_JUMP_TOL_MS: f64 = 5_000.0;
const STEP_W: f64 = 100.0;

/// JS `a > b` / `a >= b` (mit NaN falsch); als Funktion, damit `!gt(a, b)` die JS-Verneinung `!(a > b)` bleibt.
fn gt(a: f64, b: f64) -> bool {
    a > b
}

fn ge(a: f64, b: f64) -> bool {
    a >= b
}

/// Eine Viertelstunde `[start_ms, end_ms)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slot {
    pub start_ms: f64,
    pub end_ms: f64,
}

/// Viertelstunde, in der `wall_ms` liegt – ganzzahlig in Ortszeit (nur Europe/Berlin, P5-3). Bei der Zeitumstellung ist
/// jede Viertelstunde trotzdem 15 min lang. `None` bei ungültiger Zeit (Node: `RangeError` aus Intl). Node
/// `quarterHourSlot(wallMs, timeZone)`.
pub fn quarter_hour_slot(wall_ms: f64) -> Option<Slot> {
    let off = zone_offset_ms(wall_ms)?;
    let local = wall_ms + off;
    let start_local = (local / SLOT_MS).floor() * SLOT_MS;
    let start_ms = start_local - off;
    Some(Slot { start_ms, end_ms: start_ms + SLOT_MS })
}

/// Warum die laufende Viertelstunde unsicher ist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uncertain {
    ClockJump,
}

impl Uncertain {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClockJump => "clock_jump",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        (s == "clock_jump").then_some(Self::ClockJump)
    }
}

/// Zustand des Budgets (Node `createBudgetState()`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BudgetState {
    pub slot_start_ms: Option<f64>,
    pub slot_end_ms: Option<f64>,
    /// verbrauchte Energie der Viertelstunde (W·s)
    pub used_ws: f64,
    /// Summe der Lücken (ms)
    pub gap_ms: f64,
    pub last_mono: Option<f64>,
    pub last_wall: Option<f64>,
    pub last_w: Option<f64>,
    pub uncertain: Option<Uncertain>,
    pub samples: f64,
}

/// Node `createBudgetState()`.
pub fn create_budget_state() -> BudgetState {
    BudgetState::default()
}

fn reset_slot(st: &mut BudgetState, slot: Slot) {
    st.slot_start_ms = Some(slot.start_ms);
    st.slot_end_ms = Some(slot.end_ms);
    st.used_ws = 0.0;
    st.gap_ms = 0.0;
    st.uncertain = None;
    st.samples = 0.0;
}

/// Ein Abschnitt `dt_ms` zwischen zwei Beobachtungen. Normal: der größere der beiden Messwerte (konservativ). Lücke (zu
/// lang oder ein Wert fehlt): mindestens die Grenze.
fn integrate(st: &mut BudgetState, dt_ms: f64, prev_w: Option<f64>, now_w: Option<f64>, limit_w: f64) {
    if !gt(dt_ms, 0.0) {
        return;
    }
    let gap = dt_ms > SAMPLE_MAX_GAP_MS || prev_w.is_none() || now_w.is_none();
    let w = match (prev_w, now_w) {
        (Some(p), Some(n)) if !gap => max(p, n),
        _ => max(max(or_zero(limit_w), prev_w.unwrap_or(0.0)), now_w.unwrap_or(0.0)),
    };
    st.used_ws += (w * dt_ms) / 1000.0;
    if gap {
        st.gap_ms += dt_ms;
    }
}

/// Eine Zählerbeobachtung (Node `observeBudget(st, { wallMs, monoMs, importW, limitW })`). `import_w`: frischer
/// Netzbezug (W) oder `None` ohne frischen Wert; `limit_w` = `Number(limitW)`. `None` bei ungültiger Wanduhr.
pub fn observe_budget(st: &mut BudgetState, wall_ms: f64, mono_ms: f64, import_w: Option<f64>, limit_w: f64) -> Option<()> {
    let w = import_w.map(|x| max(0.0, x));
    let slot = quarter_hour_slot(wall_ms)?;
    match (st.last_mono, st.slot_start_ms) {
        (Some(last_mono), Some(slot_start)) => {
            let dt_mono = max(0.0, mono_ms - last_mono);
            let dt_wall = wall_ms - st.last_wall.unwrap_or(0.0);
            let jumped = (dt_wall - dt_mono).abs() > CLOCK_JUMP_TOL_MS;
            if slot.start_ms != slot_start {
                // Neue Viertelstunde: nur der Teil des Abstands NACH der Grenze gehört zu ihr. Nach einem Uhrsprung ist
                // unklar, wo die Grenze lag — dann ist die Viertelstunde unsicher.
                let last_w = st.last_w;
                reset_slot(st, slot);
                if jumped {
                    st.uncertain = Some(Uncertain::ClockJump);
                    integrate(st, wall_ms - slot.start_ms, None, w, limit_w);
                } else {
                    integrate(st, min(dt_mono, wall_ms - slot.start_ms), last_w, w, limit_w);
                }
            } else {
                if jumped {
                    st.uncertain = Some(Uncertain::ClockJump);
                }
                let last_w = st.last_w;
                integrate(st, dt_mono, last_w, w, limit_w);
            }
        }
        _ => {
            // Erste Beobachtung (Start, Einschalten): was vor ihr in dieser Viertelstunde lag, ist unbekannt.
            reset_slot(st, slot);
            integrate(st, wall_ms - slot.start_ms, None, w, limit_w);
        }
    }
    st.last_mono = Some(mono_ms);
    st.last_wall = Some(wall_ms);
    st.last_w = w;
    st.samples += 1.0;
    Some(())
}

/// Budget oder Augenblickswert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetMode {
    Budget,
    Instant,
}

impl BudgetMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Budget => "budget",
            Self::Instant => "instant",
        }
    }
}

/// Eingänge von [`decide_budget`] (JS-Werte schon in Zahlen).
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetInput<'a> {
    /// Einstellung „Abrechnung nach 15-min-Mittelwert“ (`enabled === true`)
    pub enabled: bool,
    pub wall_ms: f64,
    /// wirksame Grenze (W), `Number(limitW)`
    pub limit_w: f64,
    /// Abstand (W), `Number(marginW)`
    pub margin_w: f64,
    /// Augenblickswert-Ziel (Grenze − Abstand)
    pub target_w: f64,
    /// frischer Netzbezug jetzt, sonst `None`
    pub import_w: Option<f64>,
    pub battery: &'a BudgetBattery,
}

/// Entscheidung für den Augenblick (Node-Ergebnis von `decideBudget`).
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetDecision {
    pub budget_wh: f64,
    pub used_wh: f64,
    pub remaining_s: Option<f64>,
    pub gap_s: f64,
    pub slot_start_ms: Option<f64>,
    pub mode: BudgetMode,
    /// Grund des Augenblickswerts (`billing_instant`, `no_data`, …, oder der Ladestand-Grund aus dem Lagebild).
    pub reason: Option<String>,
    pub target_w: f64,
    pub allowed_w: Option<f64>,
    /// Bezug liegt über dem erlaubten Wert → DVhub greift ein.
    pub intervening: bool,
}

/// Node `decideBudget(st, { enabled, wallMs, limitW, marginW, targetW, importW, battery })`.
pub fn decide_budget(st: &BudgetState, p: &BudgetInput<'_>) -> BudgetDecision {
    let budget_wh = (p.limit_w * SLOT_MS) / 3_600_000.0;
    let used_wh = st.used_ws / 3600.0;
    let in_slot = match (st.slot_start_ms, st.slot_end_ms) {
        (Some(s), e) => p.wall_ms >= s && p.wall_ms < e.unwrap_or(0.0),
        (None, _) => false,
    };
    let remaining_ms = in_slot.then(|| st.slot_end_ms.unwrap_or(0.0) - p.wall_ms);
    let base = BudgetDecision {
        budget_wh: math_round(budget_wh),
        used_wh: math_round(used_wh),
        remaining_s: remaining_ms.map(|r| math_round(r / 1000.0)),
        gap_s: math_round(st.gap_ms / 1000.0),
        slot_start_ms: st.slot_start_ms,
        mode: BudgetMode::Instant,
        reason: None,
        target_w: p.target_w,
        allowed_w: None,
        intervening: false,
    };
    let instant = |reason: &str| BudgetDecision { reason: Some(reason.to_string()), ..base.clone() };
    if !p.enabled {
        return instant("billing_instant");
    }
    let Some(remaining_ms) = remaining_ms.filter(|_| st.samples != 0.0) else { return instant("no_data") };
    if let Some(u) = st.uncertain {
        return instant(u.as_str());
    }
    if st.gap_ms > BUDGET_MAX_GAP_MS {
        return instant("measurements_uncertain");
    }
    let Some(import_w) = p.import_w else { return instant("meter_stale") };
    if remaining_ms < BUDGET_MIN_REMAINING_MS {
        return instant("slot_ending");
    }
    let b = p.battery;
    if !b.soc_ok {
        return instant(b.soc_reason.as_deref().filter(|r| !r.is_empty()).unwrap_or("soc_unknown"));
    }
    let soc = b.soc.unwrap_or(0.0);
    let floor = or_zero(b.floor_pct);
    if !ge(soc, floor + BUDGET_SOC_HEADROOM_PCT) {
        return instant("soc_near_floor");
    }
    let max_dis = b.max_discharge_w.unwrap_or(0.0);
    if !gt(max_dis, 0.0) {
        return instant("discharge_unknown");
    }
    let Some(discharge_w) = b.discharge_w else { return instant("battery_power_unknown") };
    let reserve_w = max(BUDGET_DISCHARGE_RESERVE_MIN_W, (max_dis * BUDGET_DISCHARGE_RESERVE_PCT) / 100.0);
    let headroom_w = max_dis - max(0.0, or_zero(discharge_w)) - reserve_w;
    let now_w = max(0.0, import_w);
    // Der Akku muss den Bezug jederzeit auf den Augenblickswert zurückholen können.
    if headroom_w <= 0.0 || now_w - p.target_w > headroom_w {
        return instant("discharge_limited");
    }
    let remaining_s = remaining_ms / 1000.0;
    let allowed_raw = ((p.limit_w - p.margin_w) * SLOT_MS / 1000.0 - st.used_ws) / remaining_s;
    if !gt(allowed_raw, 0.0) {
        return instant("budget_exceeded");
    }
    // Nie weiter über dem Augenblickswert, als der Akku zusätzlich entladen kann (Rückfall bleibt machbar).
    let allowed_w = max(0.0, (min(allowed_raw, p.target_w + headroom_w) / STEP_W).floor() * STEP_W);
    // Energie im Akku: reicht sie, um den Rest der Viertelstunde auf dem kleineren Ziel zu halten?
    let cap_wh = b.capacity_wh.unwrap_or(0.0);
    if cap_wh > 0.0 {
        let avail_wh = max(0.0, ((soc - floor - BUDGET_SOC_HEADROOM_PCT) / 100.0) * cap_wh);
        // GESAMTE Akku-Abgabe bis zum Ende: was er schon entlädt plus was er zusätzlich übernehmen müsste.
        let need_wh = (max(0.0, or_zero(discharge_w)) + max(0.0, now_w - min(allowed_w, p.target_w))) * remaining_s / 3600.0;
        if need_wh > avail_wh {
            return instant("soc_energy");
        }
    }
    BudgetDecision {
        mode: BudgetMode::Budget,
        reason: None,
        target_w: allowed_w,
        allowed_w: Some(allowed_w),
        intervening: now_w > allowed_w,
        ..base
    }
}

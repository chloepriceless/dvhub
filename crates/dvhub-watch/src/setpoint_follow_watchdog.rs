//! Wächter „Speicher folgt dem Sollwert nicht“ (Node `services/setpoint-follow-watchdog.js` @84694cce).
//!
//! Anlass 07.10.2026: DVhub schrieb den Netz-Sollwert korrekt, der Victron las ihn zurück, gab aber nichts aus dem Akku
//! ab. Der Wächter meldet das (Protokoll, Push, Uptime-Kuma), er steuert nichts. Erkennung bewusst eng (Fenster über
//! `holdMs`, ≥ 80 % auffällig in jedem Viertel, Mittelwerte über den Schwellen); Entschuldigungen: Untergrenze (2901 /
//! aktive SoC-Grenze 2903 / `optimizer.hardFloorSocPct`), EOS „Akku halten“, gesetzte Entlade-Sperre (2704/2720, eigene
//! Rücklesung höchstens alle 30 s). Fehlalarme 31.10. und 02.11. sind als Tests festgehalten.
//!
//! Zeit (A23 b / A24): Fenster, Lücke, Verdacht, Erinnerung, Entwarnung und Rücklesetakt monoton (`TickTime::mono`);
//! „seit“ bleibt Wanduhr. Monotone Erzeuger-Stempel (Node `stampMono`/`monoStampOf`, eine WeakMap) trägt der
//! Live-Zustand in Rust sichtbar: `container["$mono"][key]` = monotone ms derselben Uhr ([`crate::js::MonoMs`]).
//! Sie zählen nur bei `TickTime::marks` (Node: `markClock`); sonst Wanduhr wie in Node ohne Marke.
//!
//! Zustand: der Live-Zustand ist JSON wie Node `state` (`victron`, `meter`, `ctrl`, `schedule`); der Wächter schreibt
//! `victron.setpointFollow`. Die eigene Rücklesung ist ein eigener Schritt: [`SetpointFollowWatchdog::tick`] liefert
//! höchstens einen [`CapReadPlan`], der Aufrufer führt ihn aus ([`CapReadPlan::run`]) und meldet das Ergebnis mit
//! [`SetpointFollowWatchdog::cap_read_done`] zurück (Node: Promise nach dem Takt, `capReadPending`).

use crate::js::{self, num, opt_num};
use dvhub_gate::sinks::BoxFut;
use serde_json::{Value as J, json};
use std::sync::Arc;

/// So alt darf das Halte-Signal bzw. DVhubs eigener 2704-Schreibwert höchstens sein (mindestens; 3 × `evaluateMs`).
pub const HOLD_SIGNAL_MAX_AGE_MS: f64 = 120_000.0;
/// Eigene Rücklesung der Entladegrenze höchstens so oft.
pub const CAP_READ_EVERY_MS: f64 = 30_000.0;
/// `/Settings/CGwacs/MaxDischargePower` als int32 in W.
pub const MAX_DISCHARGE_INT32_ADDR: u16 = 2720;

/// Optionen (Node `resolveSetpointFollowOptions`, plus `gapMs` aus dem Takt).
#[derive(Debug, Clone, PartialEq)]
pub struct SetpointOptions {
    pub enabled: bool,
    pub hold_ms: f64,
    pub clear_ms: f64,
    pub min_import_w: f64,
    pub min_shortfall_w: f64,
    pub idle_w: f64,
    pub min_suspect_share: f64,
    pub soc_margin_pct: f64,
    pub fallback_min_soc_pct: f64,
    pub reminder_ms: f64,
    pub max_age_ms: f64,
    /// Lückengrenze; `None` = `max_age_ms`.
    pub gap_ms: Option<f64>,
}

impl Default for SetpointOptions {
    fn default() -> Self {
        resolve_setpoint_follow_options(&J::Null)
    }
}

use crate::js::num_or;

fn plain(v: Option<&J>) -> serde_json::Map<String, J> {
    v.and_then(J::as_object).cloned().unwrap_or_default()
}

/// Fenster aus einer Quelle: Minuten (Einstellungen) vor Millisekunden; `None` wie `undefined`/`null`.
fn hold_ms_from(w: &serde_json::Map<String, J>) -> Option<J> {
    let m = w.get("holdMinutes");
    let usable = m.is_some_and(|x| !x.is_null() && x.as_str() != Some("") && js::number(Some(x)).is_finite());
    if usable {
        return Some(num(js::number(m) * 60000.0));
    }
    w.get("holdMs").filter(|x| !x.is_null()).cloned()
}

pub fn resolve_setpoint_follow_options(cfg: &J) -> SetpointOptions {
    let legacy = plain(js::path(cfg, &["victron", "setpointWatchdog"]));
    let current = plain(js::path(cfg, &["monitoring", "setpointWatchdog"]));
    let mut w = legacy.clone();
    w.extend(current.clone());
    let hold = hold_ms_from(&current).or_else(|| hold_ms_from(&legacy));
    let g = |k: &str| w.get(k);
    SetpointOptions {
        enabled: g("enabled") != Some(&J::Bool(false)),
        hold_ms: num_or(hold.as_ref(), 600_000.0, 60_000.0),
        clear_ms: num_or(g("clearMs"), 120_000.0, 10_000.0),
        min_import_w: num_or(g("minImportW"), 300.0, 0.0),
        min_shortfall_w: num_or(g("minShortfallW"), 500.0, 50.0),
        idle_w: num_or(g("idleW"), 150.0, 0.0),
        min_suspect_share: num_or(g("minSuspectShare"), 0.8, 0.5).min(1.0),
        soc_margin_pct: num_or(g("socMarginPct"), 3.0, 0.0),
        fallback_min_soc_pct: num_or(g("fallbackMinSocPct"), 5.0, 0.0),
        reminder_ms: num_or(g("reminderMs"), 3.0 * 3_600_000.0, 600_000.0),
        max_age_ms: num_or(g("maxAgeMs"), 60_000.0, 5000.0),
        gap_ms: None,
    }
}

/// Ein Messpunkt. `None` = `null`/fehlend; Zahlen wie JavaScript `Number(x)` (nicht numerisch → `NaN`).
#[derive(Debug, Clone, Default)]
pub struct Sample {
    pub now_ms: f64,
    pub mono_ms: Option<f64>,
    pub setpoint_w: Option<f64>,
    pub net_import_w: Option<f64>,
    pub battery_w: Option<f64>,
    pub soc: Option<f64>,
    pub min_soc_pct: Option<f64>,
    pub active_soc_limit_pct: Option<f64>,
    pub configured_floor_pct: Option<f64>,
    pub hold_reason: Option<String>,
    pub max_discharge_w: Option<f64>,
}

/// `J` → `Option<f64>` wie `x == null ? null : Number(x)`.
pub fn jnum(v: Option<&J>) -> Option<f64> {
    js::present(v).map(|x| js::number(Some(x)))
}

fn pct(v: Option<f64>) -> Option<f64> {
    v.filter(|n| n.is_finite() && (0.0..=100.0).contains(n))
}

/// Entlade-Untergrenze in %: die höhere aus Mindestgrenze und aktiver SoC-Grenze; sonst konfigurierter Boden bzw.
/// `fallbackMinSocPct`.
pub fn discharge_floor_pct(s: &Sample, o: &SetpointOptions) -> f64 {
    let known: Vec<f64> = [pct(s.min_soc_pct), pct(s.active_soc_limit_pct)].into_iter().flatten().collect();
    if !known.is_empty() {
        return known.into_iter().fold(f64::NEG_INFINITY, f64::max);
    }
    pct(s.configured_floor_pct).map_or(o.fallback_min_soc_pct, |c| c.max(o.fallback_min_soc_pct))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Excuse {
    SocFloor,
    Hold,
    DischargeBlock,
}

/// Warum der Speicher gerade gewollt nicht entlädt (Node `dischargeExcuse`).
pub fn discharge_excuse(s: &Sample, o: &SetpointOptions) -> Option<Excuse> {
    let soc = s.soc.unwrap_or(f64::NAN);
    if soc.is_finite() && soc < discharge_floor_pct(s, o) + o.soc_margin_pct {
        return Some(Excuse::SocFloor);
    }
    if s.hold_reason.as_deref().is_some_and(|h| !h.is_empty()) {
        return Some(Excuse::Hold);
    }
    let m = s.max_discharge_w.unwrap_or(f64::NAN);
    if m.is_finite() && m >= 0.0 && m < o.min_shortfall_w {
        return Some(Excuse::DischargeBlock);
    }
    None
}

/// Verweigert der Speicher gerade die Entladung? `None` = nicht beurteilbar.
pub fn is_refusing_discharge(s: &Sample, o: &SetpointOptions) -> Option<bool> {
    let (Some(sp), Some(imp), Some(bat), Some(soc)) = (s.setpoint_w, s.net_import_w, s.battery_w, s.soc) else { return None };
    if ![sp, imp, bat, soc].iter().all(|x| x.is_finite()) {
        return None;
    }
    if discharge_excuse(s, o).is_some() {
        return Some(false);
    }
    Some(imp >= o.min_import_w && (imp - sp) >= o.min_shortfall_w && bat > -o.idle_w)
}

fn is_recovery_point(s: &Sample, refusing: bool, o: &SetpointOptions) -> bool {
    if refusing {
        return false;
    }
    let b = s.battery_w.unwrap_or(f64::NAN);
    b <= -o.idle_w || (b >= o.idle_w && s.net_import_w.unwrap_or(f64::NAN) < o.min_import_w)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    /// Monoton (Fenster).
    pub t: f64,
    /// Wanduhr (Anzeige „seit“).
    pub at: f64,
    pub refusing: bool,
    pub recovering: bool,
    pub discharging: bool,
    pub net_import_w: f64,
    pub setpoint_w: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LastPoint {
    pub setpoint_w: f64,
    pub net_import_w: f64,
    pub battery_w: f64,
    pub soc: f64,
    pub floor_pct: f64,
}

/// Zustand (Node `createSetpointFollowState`; `okDischarged`/`clearedWithDischarge` überleben ein Zurücksetzen wie dort
/// `Object.assign`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SetpointState {
    pub suspect_since: Option<f64>,
    pub suspect_since_mono: Option<f64>,
    pub ok_since: Option<f64>,
    pub ok_discharged: bool,
    pub active: bool,
    pub last_alarm_at: Option<f64>,
    pub last: Option<LastPoint>,
    pub window: Vec<Point>,
    pub anchor: Option<Point>,
    pub recovered_since: Option<f64>,
    pub share: Option<f64>,
    pub avg_import_w: Option<f64>,
    pub avg_shortfall_w: Option<f64>,
    pub cleared_with_discharge: Option<bool>,
}

impl SetpointState {
    fn reset_keep(&mut self, cleared_with_discharge: Option<bool>) {
        let keep = (self.last, self.share, self.avg_import_w, self.avg_shortfall_w, self.ok_discharged);
        *self = Self::default();
        (self.last, self.share, self.avg_import_w, self.avg_shortfall_w, self.ok_discharged) = keep;
        self.cleared_with_discharge = cleared_with_discharge;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    Alarm,
    Reminder,
    Clear,
}

struct Verdict {
    share: f64,
    avg_import_w: f64,
    avg_shortfall_w: f64,
    failing: bool,
    recovered: bool,
    first_suspect_at: Option<f64>,
    first_suspect_t: Option<f64>,
}

fn window_verdict(st: &SetpointState, now: f64, o: &SetpointOptions) -> Verdict {
    let pts: Vec<Point> = st.anchor.iter().chain(st.window.iter()).copied().collect();
    if pts.is_empty() {
        return Verdict {
            share: 0.0,
            avg_import_w: 0.0,
            avg_shortfall_w: 0.0,
            failing: false,
            recovered: false,
            first_suspect_at: None,
            first_suspect_t: None,
        };
    }
    let (mut bad, mut good, mut imp, mut short) = (0.0, 0.0, 0.0, 0.0);
    let (mut fa, mut ft) = (None, None);
    for p in &pts {
        if p.refusing {
            bad += 1.0;
            if fa.is_none() {
                fa = Some(p.at);
                ft = Some(p.t);
            }
        }
        if p.recovering {
            good += 1.0;
        }
        imp += p.net_import_w;
        short += p.net_import_w - p.setpoint_w;
    }
    let n = pts.len() as f64;
    let share = bad / n;
    let avg_import_w = imp / n;
    let avg_shortfall_w = short / n;
    let start = pts[0];
    let span = now - start.t;
    let covered = span >= o.hold_ms;
    let current = pts[pts.len() - 1];
    let mut quarters_ok = covered;
    let mut q = 0.0;
    while q < 4.0 && quarters_ok {
        let from = start.t + (span * q) / 4.0;
        let to = if q == 3.0 { f64::INFINITY } else { start.t + (span * (q + 1.0)) / 4.0 };
        let in_q: Vec<&Point> = pts.iter().filter(|p| p.t >= from && p.t < to).collect();
        let q_bad = in_q.iter().filter(|p| p.refusing).count() as f64;
        if in_q.is_empty() || q_bad / (in_q.len() as f64) < o.min_suspect_share {
            quarters_ok = false;
        }
        q += 1.0;
    }
    let failing = quarters_ok
        && start.refusing
        && current.refusing
        && share >= o.min_suspect_share
        && avg_import_w >= o.min_import_w
        && avg_shortfall_w >= o.min_shortfall_w;
    let recovered = covered && share < o.min_suspect_share / 2.0 && good / n >= 0.5;
    Verdict { share, avg_import_w, avg_shortfall_w, failing, recovered, first_suspect_at: fa, first_suspect_t: ft }
}

/// Einen Poll-Zyklus bewerten (Node `evaluateSetpointFollow`). Mutiert `st`.
pub fn evaluate_setpoint_follow(st: &mut SetpointState, s: &Sample, o: &SetpointOptions) -> Option<Transition> {
    let wall_now = s.now_ms;
    let now = s.mono_ms.filter(|m| m.is_finite()).unwrap_or(wall_now);
    let refusing = is_refusing_discharge(s, o)?;
    if !refusing && discharge_excuse(s, o).is_some() && !(st.active && is_recovery_point(s, false, o)) {
        return None;
    }
    let gap_ms = o.gap_ms.filter(|g| *g > 0.0).unwrap_or(o.max_age_ms);
    let prev = st.window.last().copied().or(st.anchor);
    if prev.is_some_and(|p| now - p.t > gap_ms) {
        st.window.clear();
        st.anchor = None;
        if !st.active {
            st.suspect_since = None;
            st.suspect_since_mono = None;
        }
        st.ok_since = None;
        st.recovered_since = None;
    }
    let recovering = is_recovery_point(s, refusing, o);
    let bat = s.battery_w.unwrap_or(f64::NAN);
    let discharging = recovering && bat <= -o.idle_w;
    let (imp, sp) = (s.net_import_w.unwrap_or(f64::NAN), s.setpoint_w.unwrap_or(f64::NAN));
    st.window.push(Point { t: now, at: wall_now, refusing, recovering, discharging, net_import_w: imp, setpoint_w: sp });
    while st.window.first().is_some_and(|p| p.t < now - o.hold_ms) {
        st.anchor = Some(st.window.remove(0));
    }
    if !recovering {
        st.ok_since = None;
        st.ok_discharged = false;
    } else {
        if st.ok_since.is_none() {
            st.ok_since = Some(now);
        }
        if discharging {
            st.ok_discharged = true;
        }
    }
    if refusing {
        st.last = Some(LastPoint {
            setpoint_w: sp,
            net_import_w: imp,
            battery_w: bat,
            soc: s.soc.unwrap_or(f64::NAN),
            floor_pct: discharge_floor_pct(s, o),
        });
    }
    let v = window_verdict(st, now, o);
    st.share = Some(v.share);
    st.avg_import_w = Some(v.avg_import_w);
    st.avg_shortfall_w = Some(v.avg_shortfall_w);

    if !st.active {
        st.suspect_since = v.first_suspect_at;
        st.suspect_since_mono = v.first_suspect_t;
        if v.failing {
            st.active = true;
            st.last_alarm_at = Some(now);
            st.recovered_since = None;
            return Some(Transition::Alarm);
        }
        return None;
    }
    let mut transition = None;
    if v.failing && st.last_alarm_at.is_some_and(|a| now - a >= o.reminder_ms) {
        st.last_alarm_at = Some(now);
        transition = Some(Transition::Reminder);
    }
    if v.recovered {
        if st.recovered_since.is_none() {
            st.recovered_since = Some(now);
        }
    } else {
        st.recovered_since = None;
    }
    let ok_long = st.ok_since.is_some_and(|x| now - x >= o.clear_ms);
    let recovered_long = st.recovered_since.is_some_and(|x| now - x >= o.clear_ms);
    if ok_long || recovered_long {
        transition = Some(Transition::Clear);
        let pts: Vec<Point> = st.anchor.iter().chain(st.window.iter()).copied().collect();
        let last_bad = pts.iter().rposition(|p| p.refusing).map_or(0, |i| i + 1);
        let discharged = if ok_long { st.ok_discharged } else { pts[last_bad..].iter().any(|p| p.discharging) };
        st.reset_keep(Some(discharged));
    }
    transition
}

/// `toLocaleString('de-DE', { minimumFractionDigits: 1, maximumFractionDigits: 1 })` von |w| in kW.
fn kw(w: f64) -> String {
    let x = if w.is_finite() { w.abs() / 1000.0 } else { 0.0 };
    let tenths = (x * 10.0).round() as i64;
    let int = (tenths / 10).to_string();
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i).is_multiple_of(3) {
            grouped.push('.');
        }
        grouped.push(c);
    }
    format!("{grouped},{}", tenths % 10)
}

/// Sollwert in Worten (Node `describeSetpoint`).
pub fn describe_setpoint(setpoint_w: f64) -> String {
    let w = js::round(if setpoint_w.is_finite() { setpoint_w } else { 0.0 });
    if w <= -1000.0 {
        format!("Einspeisung mit {} kW", kw(w))
    } else if w >= 1000.0 {
        format!("höchstens {} kW Netzbezug", kw(w))
    } else {
        "kein Netzbezug".into()
    }
}

// ── Entlade-Sperre, Halte-Signal ──

/// Erzeuger-Marken lesen (Node `monoStampOf` mit `markClock`); `on = false` wie Node ohne Uhr (`NO_MARKS`).
#[derive(Debug, Clone, Copy)]
pub struct Marks {
    pub on: bool,
    pub mono_now: f64,
}

impl Marks {
    pub const OFF: Self = Self { on: false, mono_now: f64::NAN };

    /// Monotone Zeit zum Stempel `container[key]`, nur wenn die Marke da ist.
    pub fn of(&self, container: Option<&J>, key: &str) -> Option<f64> {
        if !self.on {
            return None;
        }
        let c = container?;
        js::present(c.get(key))?;
        c.get("$mono").and_then(|m| m.get(key)).and_then(J::as_f64).filter(|x| x.is_finite())
    }
}

fn is_fresh(at: Option<&J>, now: f64, max: f64) -> bool {
    let t = js::number(at);
    t > 0.0 && (now - t).abs() <= max
}

fn hold_signal_max_age_ms(cfg: &J) -> f64 {
    let e = js::number(js::path(cfg, &["schedule", "evaluateMs"]));
    HOLD_SIGNAL_MAX_AGE_MS.max(if e.is_finite() && e > 0.0 { 3.0 * e } else { 0.0 })
}

fn cap_read_max_age_ms(cfg: &J) -> f64 {
    let p = js::number(cfg.get("meterPollMs"));
    90_000f64.max(if p.is_finite() && p > 0.0 { 3.0 * p } else { 0.0 })
}

/// Hält DVhub den Akku gerade selbst fest (EOS „Akku halten“)? (Node `activeDischargeHold`)
pub fn active_discharge_hold(state: &J, now_ms: f64, cfg: &J, marks: Marks) -> Option<&'static str> {
    let hold = js::path(state, &["ctrl", "eosGridHold"]).filter(|h| js::truthy(Some(h)))?;
    let max = hold_signal_max_age_ms(cfg);
    let fresh = |sig: &J| match marks.of(Some(sig), "at") {
        Some(m) => marks.mono_now - m <= max,
        None => is_fresh(sig.get("at"), now_ms, max),
    };
    if hold.get("known") != Some(&J::Bool(true)) || !fresh(hold) {
        return None;
    }
    for p in [["ctrl", "_peakShaving", "clamp"], ["ctrl", "_gridConnection", "clamp"]] {
        if let Some(c) = js::path(state, &p).filter(|c| js::truthy(Some(c)))
            && c.get("source").and_then(J::as_str) == Some("eos_grid_hold")
            && fresh(c)
            && js::number(c.get("valueW")) < js::number(c.get("requestedW"))
        {
            return None;
        }
    }
    Some("eos_grid_hold")
}

/// Herkunft einer bekannten Entladegrenze (Node `knownMaxDischargeW().from`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapFrom {
    Readback,
    OwnReadback,
    OwnWrite,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KnownCap {
    pub value: f64,
    pub from: CapFrom,
    pub at: f64,
    pub mono: Option<f64>,
    /// `None` wie Node `undefined` (eigener Write) – zählt als mehrdeutig.
    pub ambiguous_zero: Option<bool>,
}

/// Was DVhub über die Entladegrenze weiß (Node `knownMaxDischargeW`, `services/peak-shaving/index.js`; hier für den
/// Wächter nachgebaut, Peak Shaving selbst gehört nicht zu `dvhub-watch`).
pub fn known_max_discharge_w(state: &J, cfg: &J, now: f64, marks: Marks) -> Option<KnownCap> {
    let v = state.get("victron").cloned().unwrap_or(J::Null);
    let max_age = js::number(Some(js::present(js::path(cfg, &["victron", "telemetryMaxAgeMs"])).unwrap_or(&json!(90000))));
    let rb = js::path(state, &["ctrl", "_peakShaving", "readback"]).filter(|r| js::truthy(Some(r)));
    let own = rb.and_then(|rb| {
        let rb_mono = marks.of(Some(rb), "at");
        let age = rb_mono.map_or_else(|| now - js::number(rb.get("at")), |m| marks.mono_now - m);
        let value = js::number(rb.get("value"));
        let at = js::number(rb.get("at"));
        (!js::truthy(rb.get("error")) && value.is_finite() && at > 0.0 && age <= max_age).then_some(KnownCap {
            value,
            from: CapFrom::OwnReadback,
            at,
            mono: rb_mono,
            ambiguous_zero: Some(value == 0.0 && rb.get("ambiguousZero") == Some(&J::Bool(true))),
        })
    });
    let stamps = v.get("fieldUpdatedAt");
    let field_at = js::number(Some(js::present(stamps.and_then(|s| s.get("maxDischargeW"))).unwrap_or(&json!(0))));
    let age = (field_at > 0.0).then(|| marks.of(stamps, "maxDischargeW").map_or(now - field_at, |m| marks.mono_now - m));
    let mv = js::present(v.get("maxDischargeW")).map(|x| js::number(Some(x)));
    if let (Some(value), Some(age)) = (mv, age)
        && value.is_finite()
        && age <= max_age
        && !js::truthy(js::path(&v, &["errors", "maxDischargeW"]))
    {
        let pt = js::path(cfg, &["points", "maxDischargeW"]).cloned().unwrap_or(J::Null);
        let read_type = pt
            .get("readType")
            .filter(|x| js::truthy(Some(x)))
            .map_or(String::new(), |x| x.as_str().map_or_else(|| x.to_string(), str::to_string).to_lowercase());
        let reads_2720 = js::number(pt.get("address")) == f64::from(MAX_DISCHARGE_INT32_ADDR)
            && read_type == "int32"
            && js::number(pt.get("quantity")) >= 2.0;
        let transport_mqtt = js::path(cfg, &["victron", "transport"]).and_then(J::as_str) == Some("mqtt");
        let ambiguous = value == 0.0 && !transport_mqtt && !reads_2720;
        if ambiguous && let Some(o) = own.filter(|o| o.ambiguous_zero != Some(true)) {
            return Some(o);
        }
        return Some(KnownCap {
            value,
            from: CapFrom::Readback,
            at: field_at,
            mono: marks.of(stamps, "maxDischargeW"),
            ambiguous_zero: Some(ambiguous),
        });
    }
    if own.is_some() {
        return own;
    }
    let lw = js::path(state, &["schedule", "lastWrite", "maxDischargeW"]).filter(|l| js::truthy(Some(l)))?;
    let value = jnum(lw.get("value")).filter(|x| x.is_finite())?;
    let at = js::number(lw.get("at"));
    Some(KnownCap {
        value,
        from: CapFrom::OwnWrite,
        at: if at.is_nan() { 0.0 } else { at },
        mono: marks.of(Some(lw), "at"),
        ambiguous_zero: None,
    })
}

fn own_zero_write(state: &J) -> bool {
    js::present(js::path(state, &["schedule", "lastWrite", "maxDischargeW"])).is_some_and(|lw| js::number(lw.get("value")) == 0.0)
}

/// Victron-GX über Modbus (nur dort ist eine 2704-0 mehrdeutig, nur dort gibt es 2720).
pub fn is_victron_modbus(cfg: &J) -> bool {
    let m = cfg
        .get("manufacturer")
        .filter(|x| js::truthy(Some(x)))
        .map_or("victron".to_string(), |x| x.as_str().map_or_else(|| x.to_string(), str::to_string));
    m == "victron" && js::path(cfg, &["victron", "transport"]).and_then(J::as_str) != Some("mqtt")
}

fn zero_is_ambiguous(k: &KnownCap, cfg: &J) -> bool {
    k.value == 0.0 && is_victron_modbus(cfg) && k.ambiguous_zero != Some(false)
}

fn relies_on_ambiguous_zero(state: &J, cfg: &J, now: f64, marks: Marks) -> bool {
    known_max_discharge_w(state, cfg, now, marks)
        .is_some_and(|k| k.from != CapFrom::OwnWrite && zero_is_ambiguous(&k, cfg) && own_zero_write(state))
}

/// Eigene Rücklesung des Wächters.
#[derive(Debug, Clone, PartialEq)]
pub struct CapRead {
    pub value: Option<f64>,
    /// Wanduhr der Lesung.
    pub at: f64,
    /// Monotone Zeit der Lesung (Wächter-Uhr).
    pub mono: Option<f64>,
    pub error: Option<String>,
    pub ambiguous_zero: bool,
}

/// Entlade-Sperre in W, soweit belastbar bekannt (Node `knownDischargeCapW`). `marks` = Node `clock` (Erzeuger-Marken
/// zählen), `mono_ms` = monotone Zeit des Wächters.
pub fn known_discharge_cap_w(state: &J, cfg: &J, now_ms: f64, own: Option<&CapRead>, mono_ms: Option<f64>, marks: Marks) -> Option<f64> {
    let known = known_max_discharge_w(state, cfg, now_ms, marks);
    let known_mono = if marks.on { known.and_then(|k| k.mono) } else { None };
    let cap_max = cap_read_max_age_ms(cfg);
    let own_mono_fresh = mono_ms.is_some_and(f64::is_finite) && own.and_then(|o| o.mono).is_some_and(f64::is_finite);
    let own_mono = if marks.on && own_mono_fresh { own.and_then(|o| o.mono) } else { None };
    let own_ok = own.filter(|o| {
        let fresh = if own_mono_fresh {
            mono_ms.unwrap_or(f64::NAN) - o.mono.unwrap_or(f64::NAN) <= cap_max
        } else {
            is_fresh(Some(&num(o.at)), now_ms, cap_max)
        };
        o.error.is_none() && o.value.unwrap_or(0.0).is_finite() && fresh
    });
    let usable = known.filter(|k| k.from != CapFrom::OwnWrite && (!zero_is_ambiguous(k, cfg) || own_zero_write(state)));
    if let (Some(o), Some(k)) = (own_ok, usable)
        && !zero_is_ambiguous(&k, cfg)
    {
        let after = match (known_mono, own_mono) {
            (Some(a), Some(b)) => a > b,
            _ => k.at > o.at,
        };
        if after {
            return Some(k.value);
        }
    }
    if let Some(o) = own_ok
        && !o.ambiguous_zero
    {
        return Some(o.value.unwrap_or(0.0));
    }
    if let Some(k) = usable {
        return Some(k.value);
    }
    if let Some(o) = own_ok
        && own_zero_write(state)
    {
        return Some(o.value.unwrap_or(0.0));
    }
    let k = known.filter(|k| k.from == CapFrom::OwnWrite)?;
    let max = hold_signal_max_age_ms(cfg);
    let fresh = match (known_mono, mono_ms.filter(|m| m.is_finite())) {
        (Some(km), Some(m)) => m - km <= max,
        _ => is_fresh(Some(&num(k.at)), now_ms, max),
    };
    fresh.then_some(k.value)
}

/// Rohwert von 2704 → Watt (Node `decodeMaxDischargeRaw`).
pub fn decode_max_discharge_raw(raw: f64, conf: &J) -> Option<f64> {
    if !raw.is_finite() {
        return None;
    }
    let r = if raw > 32767.0 { raw - 65536.0 } else { raw };
    if let Some(map) = conf.get("rawSentinelMap").and_then(J::as_object) {
        for (eng, mapped) in map {
            if js::number(Some(mapped)) == r {
                return Some(js::number(Some(&J::String(eng.clone()))));
            }
        }
    }
    if conf.get("rawSentinels").and_then(J::as_array).is_some_and(|a| a.iter().any(|x| js::number(Some(x)) == r)) {
        return Some(r);
    }
    if r == -1.0 {
        return Some(-1.0);
    }
    let scale = js::number(Some(js::present(conf.get("scale")).unwrap_or(&json!(1))));
    let offset = js::number(Some(js::present(conf.get("offset")).unwrap_or(&json!(0))));
    Some(r * scale + offset)
}

// ── Rücklesung über den Transport ──

/// Modbus-Ziel der Rücklesung.
#[derive(Debug, Clone, PartialEq)]
pub struct MbRead {
    pub fc: u8,
    pub host: J,
    pub port: J,
    pub unit_id: J,
    pub timeout_ms: J,
    pub address: u16,
    pub quantity: u16,
}

/// Lesender Zugriff auf die Anlage (Umsetzung: Poller/Transport `dvhub-kern`/`dvhub-read`).
pub trait CapTransport: Send + Sync {
    /// Node `transport.type === 'mqtt'`.
    fn is_mqtt(&self) -> bool;
    /// MQTT: `readPoint` vorhanden; Modbus: `mbRequest` vorhanden.
    fn can_read(&self) -> bool {
        true
    }
    /// MQTT: `readPoint(point).mqttValue`.
    fn read_point<'a>(&'a self, point: &'a str) -> BoxFut<'a, Result<Option<J>, String>>;
    /// Modbus: Registerwörter; Fehlertext wie Node (`modbus exception 2 …`).
    fn mb_request<'a>(&'a self, req: MbRead) -> BoxFut<'a, Result<Vec<f64>, String>>;
}

/// Eine fällige Rücklesung (aus [`SetpointFollowWatchdog::tick`]).
pub struct CapReadPlan {
    transport: Arc<dyn CapTransport>,
    conf: J,
    target: MbRead,
    victron: bool,
    try_2720: bool,
    now_ms: f64,
    mono_ms: f64,
}

/// Ergebnis einer Rücklesung.
#[derive(Debug, Clone, PartialEq)]
pub struct CapReadDone {
    pub read: CapRead,
    /// GX kennt 2720 nicht (Ausnahme 1/2) → künftig 2704.
    pub no_2720: bool,
}

fn modbus_exception_1_2(e: &str) -> bool {
    let rest = e.strip_prefix("modbus exception ");
    rest.is_some_and(|r| {
        let mut c = r.chars();
        matches!(c.next(), Some('1' | '2')) && c.next().is_none_or(|n| !(n.is_alphanumeric() || n == '_'))
    })
}

impl CapReadPlan {
    async fn read(&self) -> (Result<(Option<f64>, bool), String>, bool) {
        let t = &self.transport;
        if t.is_mqtt() {
            return match t.read_point("maxDischargeW").await {
                Ok(v) => (Ok((Some(js::number(v.as_ref())), false)), false),
                Err(e) => (Err(e), false),
            };
        }
        let mut no_2720 = false;
        if self.try_2720 {
            let req = MbRead { address: MAX_DISCHARGE_INT32_ADDR, quantity: 2, ..self.target.clone() };
            let r = t.mb_request(req).await.and_then(|regs| {
                if regs.len() < 2 || !regs[..2].iter().all(|w| w.is_finite()) {
                    return Err("2720: unvollständige Antwort".to_string());
                }
                let hi = (regs[0] as i64 as u32) & 0xffff;
                let lo = (regs[1] as i64 as u32) & 0xffff;
                let raw = ((hi << 16) | lo) as i32;
                Ok(if raw < 0 { -1.0 } else { f64::from(raw) })
            });
            match r {
                Ok(v) => return (Ok((Some(v), false)), false),
                Err(e) if modbus_exception_1_2(&e) => no_2720 = true,
                Err(e) => return (Err(e), false),
            }
        }
        let address = js::number(self.conf.get("address"));
        let req = MbRead { address: address as u16, quantity: 1, ..self.target.clone() };
        let r = match t.mb_request(req).await {
            Ok(regs) if regs.first().is_some_and(|w| w.is_finite()) => {
                let raw = f64::from((regs[0] as i64 as u32) & 0xffff);
                Ok((decode_max_discharge_raw(raw, &self.conf), self.victron && raw == 0.0))
            }
            Ok(_) => Err("2704: unvollständige Antwort".to_string()),
            Err(e) => Err(e),
        };
        (r, no_2720)
    }

    /// Rücklesung ausführen (wirft nie).
    pub async fn run(self) -> CapReadDone {
        let (r, no_2720) = self.read().await;
        let (now_ms, mono) = (self.now_ms, Some(self.mono_ms));
        let read = match r {
            Ok((Some(v), amb)) if v.is_finite() => CapRead { value: Some(v), at: now_ms, mono, error: None, ambiguous_zero: amb },
            Ok(_) => {
                CapRead { value: None, at: now_ms, mono, error: Some("Entladegrenze: kein gültiger Wert".into()), ambiguous_zero: false }
            }
            Err(e) => CapRead { value: None, at: now_ms, mono, error: Some(e), ambiguous_zero: false },
        };
        CapReadDone { read, no_2720 }
    }
}

// ── Dienst ──

/// Seiteneffekte (Protokoll, Push, Uptime-Kuma). Fehler dort stören den Wächter nie.
pub trait SetpointEnv: Send + Sync {
    fn push_log(&self, event: &str, data: J, level: &str);
    fn notify(&self, _msg: J) {}
    fn alert_push(&self, _status: &str, _msg: &str, _opts: Option<J>) {}
}

/// Zeit eines Takts: `wall` (Wanduhr), `mono` (monoton), `marks` (Erzeuger-Marken `$mono` zählen; Node `markClock`).
#[derive(Debug, Clone, Copy)]
pub struct TickTime {
    pub wall: f64,
    pub mono: f64,
    pub marks: bool,
}

impl TickTime {
    /// Betrieb: Wanduhr + monotone Uhr desselben Prozesses, Marken zählen.
    pub fn live(wall: f64, mono: f64) -> Self {
        Self { wall, mono, marks: true }
    }
    /// Node `tick(now)`: eine Uhr, keine Marken.
    pub fn wall_only(wall: f64) -> Self {
        Self { wall, mono: wall, marks: false }
    }
    /// Node `tick(now, mono)` ohne `ctx.monoNow`: zwei Uhren, keine Marken.
    pub fn both(wall: f64, mono: f64) -> Self {
        Self { wall, mono, marks: false }
    }
}

/// Der Wächter (Node `createSetpointFollowWatchdog`).
pub struct SetpointFollowWatchdog {
    st: SetpointState,
    cap_read: Option<CapRead>,
    cap_read_started_at: Option<f64>,
    cap_read_pending: bool,
    no_2720: bool,
    stamp_age: js::StampAge,
    transport: Option<Arc<dyn CapTransport>>,
    read_only: bool,
}

impl SetpointFollowWatchdog {
    pub fn new(transport: Option<Arc<dyn CapTransport>>) -> Self {
        Self {
            st: SetpointState::default(),
            cap_read: None,
            cap_read_started_at: None,
            cap_read_pending: false,
            no_2720: false,
            stamp_age: js::StampAge::default(),
            transport,
            read_only: false,
        }
    }

    /// `DVHUB_READ_ONLY=1`: der Wächter ruht.
    pub fn with_read_only(mut self, ro: bool) -> Self {
        self.read_only = ro;
        self
    }

    pub fn state(&self) -> &SetpointState {
        &self.st
    }

    fn cap_readable(&self, cfg: &J) -> Option<J> {
        let conf = js::path(cfg, &["controlWrite", "maxDischargeW"])?;
        let t = self.transport.as_ref()?;
        if !js::truthy(conf.get("enabled")) || !t.can_read() {
            return None;
        }
        if t.is_mqtt() || js::present(conf.get("address")).is_some() { Some(conf.clone()) } else { None }
    }

    fn cap_read_now(&self, cfg: &J, mono_ms: f64) -> Option<&CapRead> {
        self.cap_read.as_ref().filter(|c| c.mono.is_none_or(|m| mono_ms - m <= cap_read_max_age_ms(cfg)))
    }

    fn maybe_read_cap(&mut self, state: &J, cfg: &J, now_ms: f64, mono_ms: f64, o: &SetpointOptions, marks: Marks) -> Option<CapReadPlan> {
        let conf = self.cap_readable(cfg)?;
        if self.cap_read_pending || self.cap_read_started_at.is_some_and(|s| mono_ms - s < CAP_READ_EVERY_MS) {
            return None;
        }
        let recent = |p: &Point| p.refusing && mono_ms - p.t <= o.hold_ms;
        let suspicious = self.st.active || self.st.window.iter().any(recent) || self.st.anchor.as_ref().is_some_and(recent);
        let cap_block = self.cap_read.as_ref().is_some_and(|c| {
            let v = c.value.unwrap_or(0.0);
            c.error.is_none() && v >= 0.0 && v < o.min_shortfall_w && !(c.ambiguous_zero && !own_zero_write(state))
        });
        let transport = self.transport.clone()?;
        let victron = is_victron_modbus(cfg);
        let cross = victron && !self.no_2720 && !transport.is_mqtt() && relies_on_ambiguous_zero(state, cfg, now_ms, marks);
        if !suspicious && !cap_block && !cross {
            return None;
        }
        self.cap_read_pending = true;
        self.cap_read_started_at = Some(mono_ms);
        let v = cfg.get("victron").cloned().unwrap_or(J::Null);
        let or = |a: Option<&J>, b: Option<&J>| a.filter(|x| js::truthy(Some(x))).or(b).cloned().unwrap_or(J::Null);
        let target = MbRead {
            fc: 3,
            host: or(conf.get("host"), v.get("host")),
            port: or(conf.get("port"), v.get("port")),
            unit_id: js::present(conf.get("unitId")).or(v.get("unitId")).cloned().unwrap_or(J::Null),
            timeout_ms: or(conf.get("timeoutMs"), v.get("timeoutMs")),
            address: 0,
            quantity: 0,
        };
        Some(CapReadPlan { transport, conf, target, victron, try_2720: victron && !self.no_2720, now_ms, mono_ms })
    }

    /// Ergebnis einer Rücklesung übernehmen (Node `.then`/`.finally`).
    pub fn cap_read_done(&mut self, done: CapReadDone) {
        if done.no_2720 {
            self.no_2720 = true;
        }
        self.cap_read = Some(done.read);
        self.cap_read_pending = false;
    }

    /// Ein Poll-Zyklus (Node `tick`). `None` = Wächter ruht. Schreibt `state.victron.setpointFollow`.
    pub fn tick(&mut self, state: &mut J, cfg: &J, t: TickTime, env: &dyn SetpointEnv) -> (Option<bool>, Option<CapReadPlan>) {
        let (now_ms, mono_ms) = (t.wall, t.mono);
        let marks = if t.marks { Marks { on: true, mono_now: mono_ms } } else { Marks::OFF };
        let mut o = resolve_setpoint_follow_options(cfg);
        let poll = js::number(cfg.get("meterPollMs"));
        let poll_ok = poll.is_finite() && poll > 0.0;
        o.gap_ms = Some(o.max_age_ms.max(if poll_ok { 3.0 * poll } else { 0.0 }));
        if poll_ok {
            o.hold_ms = o.hold_ms.max(6.0 * poll);
        }
        let v = state.get("victron").cloned().unwrap_or(J::Null);
        let frozen = js::truthy(js::path(&v, &["freeze", "active"]));
        let meter_down = js::path(state, &["meter", "ok"]) == Some(&J::Bool(false));
        if !o.enabled || self.read_only || frozen || meter_down {
            if !o.enabled {
                self.st = SetpointState::default();
                if let Some(vm) = state.get_mut("victron").and_then(J::as_object_mut) {
                    vm.insert("setpointFollow".into(), J::Null);
                }
            }
            return (None, None);
        }
        let stamps = v.get("fieldUpdatedAt").cloned().unwrap_or(J::Null);
        let mut live = |name: &str| -> Option<f64> {
            let s = js::number(stamps.get(name));
            let producer = marks.of(Some(&stamps), name);
            let fresh = s > 0.0 && self.stamp_age.age_ms(name, Some(s), producer, now_ms, mono_ms) <= o.max_age_ms;
            if fresh { jnum(v.get(name)) } else { None }
        };
        let setpoint_w = live("gridSetpointW");
        let battery_w = live("batteryPowerW");
        let soc = live("soc");
        let active_soc_limit_pct = live("activeSocLimitPct");
        let net_import_w = match (jnum(v.get("gridImportW")), jnum(v.get("gridExportW"))) {
            (Some(i), Some(e)) => Some(i - e),
            _ => None,
        };
        let sample = Sample {
            now_ms,
            mono_ms: Some(mono_ms),
            setpoint_w,
            net_import_w,
            battery_w,
            soc,
            min_soc_pct: jnum(v.get("minSocPct")),
            active_soc_limit_pct,
            configured_floor_pct: jnum(js::path(cfg, &["optimizer", "hardFloorSocPct"])),
            hold_reason: active_discharge_hold(state, now_ms, cfg, marks).map(str::to_string),
            max_discharge_w: known_discharge_cap_w(state, cfg, now_ms, self.cap_read_now(cfg, mono_ms), Some(mono_ms), marks),
        };
        let transition = evaluate_setpoint_follow(&mut self.st, &sample, &o);
        let plan = self.maybe_read_cap(state, cfg, now_ms, mono_ms, &o, marks);

        let w = &self.st;
        let last = w.last;
        let since_ms = match (w.suspect_since_mono, w.suspect_since) {
            (Some(m), _) => mono_ms - m,
            (None, Some(s)) => now_ms - s,
            _ => 0.0,
        };
        let detail = json!({
            "sinceMs": num(since_ms),
            "setpointW": opt_num(last.map(|l| l.setpoint_w)),
            "netImportW": opt_num(last.map(|l| l.net_import_w)),
            "batteryW": opt_num(last.map(|l| l.battery_w)),
            "soc": opt_num(last.map(|l| l.soc)),
            "floorPct": opt_num(last.map(|l| l.floor_pct)),
            "sharePct": opt_num(w.share.map(|s| js::round(s * 100.0))),
            "avgImportW": opt_num(w.avg_import_w.map(js::round)),
            "avgShortfallW": opt_num(w.avg_shortfall_w.map(js::round)),
        });
        let with = |extra: (&str, J)| {
            let mut d = detail.clone();
            d[extra.0] = extra.1;
            d
        };
        match transition {
            Some(tr @ (Transition::Alarm | Transition::Reminder)) => {
                env.push_log("setpoint_not_followed", with(("reminder", J::Bool(tr == Transition::Reminder))), "warn");
                let minutes = js::round(since_ms / 60000.0).max(1.0);
                let l = last.unwrap_or(LastPoint {
                    setpoint_w: f64::NAN,
                    net_import_w: f64::NAN,
                    battery_w: f64::NAN,
                    soc: f64::NAN,
                    floor_pct: f64::NAN,
                });
                let soc = js::round(l.soc);
                let soc_text = if soc.is_finite() { js::num(soc).to_string() } else { "NaN".into() };
                env.notify(json!({
                    "event": "setpoint_not_followed", "level": "warning", "title": "DVhub: Speicher entlädt nicht",
                    "body": format!("Seit {} Minuten bezieht die Anlage {} kW aus dem Netz, obwohl der Akku bei {} % steht und DVhub „{}\" vorgibt. Der Wechselrichter gibt nichts aus dem Akku ab. DVhub kann das nicht selbst beheben — bitte an der Anlage nachsehen.", num(minutes), kw(l.net_import_w), soc_text, describe_setpoint(l.setpoint_w)),
                }));
                env.alert_push("down", "DVhub: Speicher entlädt nicht, Wechselrichter folgt dem Sollwert nicht", None);
            }
            Some(Transition::Clear) => {
                let discharged = w.cleared_with_discharge == Some(true);
                env.push_log("setpoint_followed_again", with(("discharged", J::Bool(discharged))), "info");
                env.notify(if discharged {
                    json!({ "event": "setpoint_followed_again", "level": "info", "title": "DVhub: Speicher entlädt wieder",
                        "body": "Der Wechselrichter folgt dem Sollwert wieder. Die Steuerung arbeitet normal weiter." })
                } else {
                    json!({ "event": "setpoint_followed_again", "level": "info", "title": "DVhub: Speicher wieder unauffällig",
                        "body": "Netzbezug und Sollwert passen wieder zusammen; der Akku musste dabei nicht entladen (er lädt oder steht). Ob er wieder entlädt, zeigt sich, sobald Entladen gefragt ist — bleibt es aus, meldet DVhub erneut." })
                });
                env.alert_push(
                    "up",
                    if discharged { "DVhub: Speicher entlädt wieder" } else { "DVhub: Speicher wieder unauffällig" },
                    Some(json!({ "clears": "setpointFollow" })),
                );
            }
            None => {}
        }
        let active = w.active;
        let status = if active {
            // Reihenfolge wie Node: active, since, …detail.
            let since = w.suspect_since.filter(|s| *s != 0.0).unwrap_or(now_ms);
            let mut m = serde_json::Map::new();
            m.insert("active".into(), J::Bool(true));
            m.insert("since".into(), J::String(crate::feed_in_cap::iso(since)));
            for (k, x) in detail.as_object().into_iter().flatten() {
                m.insert(k.clone(), x.clone());
            }
            J::Object(m)
        } else {
            J::Null
        };
        if let Some(vm) = state.get_mut("victron").and_then(J::as_object_mut) {
            vm.insert("setpointFollow".into(), status);
        }
        (Some(active), plan)
    }
}

/// Uptime-Kuma-Puls: solange ein Wächter-Alarm anliegt `down` mit Alarmtext (Node `setpointFollowHeartbeat`).
pub fn setpoint_follow_heartbeat(state: &J, ok_msg: &str, except: Option<&str>) -> (String, String) {
    let v = state.get("victron").cloned().unwrap_or(J::Null);
    let since = |x: &J| x.get("since").filter(|s| js::truthy(Some(s))).and_then(J::as_str).unwrap_or("?").to_string();
    let mut alarms = Vec::new();
    if let Some(sf) = v.get("setpointFollow").filter(|s| js::truthy(s.get("active")))
        && except != Some("setpointFollow")
    {
        alarms.push(format!("Speicher entlädt nicht (seit {})", since(sf)));
    }
    if let Some(f) = v.get("freeze").filter(|s| js::truthy(s.get("active")))
        && except != Some("freeze")
    {
        let reasons: Vec<String> = f
            .get("reasons")
            .and_then(J::as_array)
            .map(|a| a.iter().map(|r| r.as_str().map_or_else(|| r.to_string(), str::to_string)).collect())
            .unwrap_or_default();
        let why = if reasons.is_empty() { String::new() } else { format!(" ({})", reasons.join("+")) };
        alarms.push(format!("Live-Daten eingefroren{why} (seit {})", since(f)));
    }
    if let Some(m) = v.get("sourceMismatch").filter(|s| js::truthy(s.get("active")))
        && except != Some("sourceMismatch")
    {
        alarms.push(format!("Anlagendaten widersprüchlich, MQTT vs. Modbus (seit {})", since(m)));
    }
    if alarms.is_empty() {
        return ("up".into(), ok_msg.into());
    }
    let soc = js::present(v.get("soc")).map_or("?".to_string(), |s| s.as_str().map_or_else(|| s.to_string(), str::to_string));
    ("down".into(), format!("DVhub: {} | SOC {soc}%", alarms.join(" · ")))
}

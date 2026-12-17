//! Kleine Börsenautomatik – reine Planungsbausteine. Node `small-market-automation.js` @84694cce (alle 14 Exporte).
//!
//! Eingaben sind JSON-Werte in Node-Form (lose Typen wie `toFiniteNumber`), Ausgaben in Node-Form und
//! Schlüssel-Reihenfolge. Belegt durch `tests/sma_vectors.rs` (Vektoren aus `tools/sma-vectors.mjs`).
//! Zeitzone: nur `Europe/Berlin` (Node-Vorgabe; Abweichung P18-1).

use dvhub_config::js::to_number;
use dvhub_types::js::math_round;
use dvhub_types::tz::{berlin_offset_ms, civil_from_days, days_from_civil};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

/// Node `SLOT_DURATION_HOURS` (15 min).
pub const SLOT_DURATION_HOURS: f64 = 0.25;
const DAY_MS: i64 = 86_400_000;
/// Node `SUNRISE_PV_GRACE_MS`.
const SUNRISE_PV_GRACE_MS: f64 = 3_600_000.0;

// --- JS-Helfer -----------------------------------------------------------------------------------------------

/// Node `toFiniteNumber(value, fallback)`: `Number(value)` endlich → Zahl, sonst `fallback` (`undefined` = `None`).
pub fn tfn(v: Option<&Value>, fallback: Option<f64>) -> Option<f64> {
    let x = to_number(v);
    if x.is_finite() { Some(x) } else { fallback }
}

/// Zahl in Node-JSON-Form (`JSON.stringify`: nicht endlich → `null`).
pub fn n(x: f64) -> Value {
    if !x.is_finite() {
        return Value::Null;
    }
    if x == x.trunc() && x.abs() < 9.007_199_254_740_992e15 {
        // -0 → 0 wie JSON.stringify
        return json!(x as i64);
    }
    json!(x)
}

fn on(x: Option<f64>) -> Value {
    x.map_or(Value::Null, n)
}

/// `Number.isFinite(v)` (ohne Umwandlung: nur echte Zahlen).
fn is_finite_number(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// `Math.max(a, b)` wie JS (NaN gewinnt; Werte hier endlich).
fn jmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a >= b {
        a
    } else {
        b
    }
}
fn jmin(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a <= b {
        a
    } else {
        b
    }
}

fn arr(v: Option<&Value>) -> Option<&Vec<Value>> {
    v.and_then(Value::as_array)
}

/// Feld eines Objekts (Optional Chaining: `x?.k`).
fn get<'a>(v: Option<&'a Value>, k: &str) -> Option<&'a Value> {
    v.and_then(|o| o.get(k))
}

/// `Date.parse` für ISO-Texte `YYYY-MM-DDTHH:MM[:SS[.sss]](Z|±HH:MM)`; sonst NaN.
pub fn date_parse(s: &str) -> f64 {
    let b = s.as_bytes();
    let dig = |i: usize, len: usize| -> Option<i64> {
        let part = s.get(i..i + len)?;
        part.bytes().all(|c| c.is_ascii_digit()).then(|| part.parse().ok()).flatten()
    };
    let parse = || -> Option<f64> {
        if b.len() < 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
            return None;
        }
        let (y, mo, d, h, mi) = (dig(0, 4)?, dig(5, 2)?, dig(8, 2)?, dig(11, 2)?, dig(14, 2)?);
        let mut i = 16;
        let mut sec = 0;
        let mut ms = 0;
        if b.get(i) == Some(&b':') {
            sec = dig(i + 1, 2)?;
            i += 3;
            if b.get(i) == Some(&b'.') {
                let start = i + 1;
                let mut end = start;
                while end < b.len() && b[end].is_ascii_digit() {
                    end += 1;
                }
                if end == start {
                    return None;
                }
                let frac = &s[start..end.min(start + 3)];
                ms = frac.parse::<i64>().ok()? * 10_i64.pow(3 - frac.len() as u32);
                i = end;
            }
        }
        if !(1..=12).contains(&mo) || d < 1 || i64::from(dvhub_types::tz::days_in_month(y, mo as u32)) < d || h > 24 || mi > 59 || sec > 59
        {
            return None;
        }
        if h == 24 && (mi != 0 || sec != 0 || ms != 0) {
            return None;
        }
        let off = match &s[i..] {
            "Z" => 0,
            t if t.len() == 6 && (t.starts_with('+') || t.starts_with('-')) && t.as_bytes()[3] == b':' => {
                let oh: i64 = t[1..3].parse().ok()?;
                let om: i64 = t[4..6].parse().ok()?;
                if oh > 23 || om > 59 {
                    return None;
                }
                let o = (oh * 60 + om) * 60_000;
                if t.starts_with('-') { -o } else { o }
            }
            _ => return None,
        };
        let days = days_from_civil(y, mo as u32, d as u32);
        Some((days * DAY_MS + ((h * 60 + mi) * 60 + sec) * 1000 + ms - off) as f64)
    };
    parse().unwrap_or(f64::NAN)
}

/// Lokale Wanduhr Europe/Berlin eines UTC-Zeitpunkts: (Jahr, Monat, Tag, Stunde, Minute).
pub fn berlin_parts(utc_ms: f64) -> Option<(i64, u32, u32, u32, u32)> {
    if !utc_ms.is_finite() || utc_ms.abs() > dvhub_types::tz::JS_TIME_MAX {
        return None;
    }
    let t = utc_ms.floor() as i64;
    let local = t + berlin_offset_ms(t);
    let (y, m, d) = civil_from_days(local.div_euclid(DAY_MS));
    let r = local.rem_euclid(DAY_MS);
    Some((y, m, d, (r / 3_600_000) as u32, ((r / 60_000) % 60) as u32))
}

fn parse_hhmm(v: Option<&Value>) -> Option<u32> {
    dvhub_control::schedule_runtime::parse_hhmm(v)
}

// --- Exporte -------------------------------------------------------------------------------------------------

/// So viele Viertelstunden rollt [`expand_chain_slots`] höchstens aus (gut 100 Tage, weit über jedem Preishorizont).
/// Eine längere Kette passt ohnehin in kein Fenster; Node rollt sie trotzdem ganz aus und kann daran abstürzen.
const MAX_CHAIN_SLOTS: usize = 10_000;

/// Node `expandChainSlots(chain)`.
pub fn expand_chain_slots(chain: Option<&Value>) -> Vec<f64> {
    let mut out = Vec::new();
    for entry in arr(chain).into_iter().flatten() {
        let slots = jmax(0.0, tfn(entry.get("slots"), Some(0.0)).unwrap_or(0.0));
        let power = tfn(entry.get("powerW"), Some(0.0)).unwrap_or(0.0);
        let mut i = 0.0;
        while i < slots && out.len() < MAX_CHAIN_SLOTS {
            out.push(power);
            i += 1.0;
        }
    }
    out
}

fn expanded_value(e: &[f64]) -> Value {
    Value::Array(e.iter().map(|p| json!({"powerW": n(*p)})).collect())
}

/// `estimateSlotRevenueCt(slot, powerW)` (`powerW` fehlt → 0).
fn slot_revenue_ct(slot: &Value, power_w: Option<f64>) -> f64 {
    let price = tfn(slot.get("ct_kwh"), Some(0.0)).unwrap_or(0.0);
    (power_w.filter(|p| p.is_finite()).unwrap_or(0.0).abs() / 1000.0) * SLOT_DURATION_HOURS * price
}

fn n_or_nan(x: f64) -> Value {
    if x.is_finite() { json!(x) } else { Value::Null }
}

/// `ensureNegative(value, fallback)`.
fn ensure_negative(v: Option<&Value>, fallback: f64) -> f64 {
    -tfn(v, Some(fallback)).unwrap_or(fallback).abs()
}

/// Node `computeAvailableEnergyKwh({...})`.
pub fn compute_available_energy_kwh(a: &Value) -> Option<f64> {
    let capacity = tfn(a.get("batteryCapacityKwh"), None)?;
    if capacity <= 0.0 {
        return None;
    }
    let clamp = |v: f64, lo: f64, hi: f64| jmax(lo, jmin(hi, v));
    let cur = clamp(tfn(a.get("currentSocPct"), Some(0.0)).unwrap_or(0.0), 0.0, 100.0);
    let min = clamp(tfn(a.get("minSocPct"), Some(0.0)).unwrap_or(0.0), 0.0, 100.0);
    let eff = clamp(tfn(a.get("inverterEfficiencyPct"), Some(85.0)).unwrap_or(85.0), 1.0, 100.0);
    let safety = clamp(tfn(a.get("safetyMarginPct"), Some(5.0)).unwrap_or(5.0), 0.0, 50.0);
    let usable = capacity * (1.0 - safety / 100.0);
    let delta = jmax(0.0, cur - min);
    let dc = usable * (delta / 100.0);
    let ac = dc * (eff / 100.0);
    Some(math_round(ac * 100.0) / 100.0)
}

/// Node `computeEnergyBasedSlotAllocation({...})` → (fullSlots, partialSlotW, totalSlots).
pub fn compute_energy_based_slot_allocation(
    available_kwh: Option<&Value>,
    max_discharge_w: Option<&Value>,
    slot_h: f64,
) -> (f64, f64, f64) {
    let energy = tfn(available_kwh, Some(0.0)).unwrap_or(0.0);
    let max_w = tfn(max_discharge_w, Some(0.0)).unwrap_or(0.0).abs();
    if energy <= 0.0 || max_w <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    let per = (max_w / 1000.0) * slot_h;
    let full = (energy / per).floor();
    let rem = energy - full * per;
    let partial = math_round((rem / slot_h) * 1000.0);
    let total = if partial > 0.0 { full + 1.0 } else { full };
    (full, if partial > 0.0 { -partial } else { 0.0 }, total)
}

/// Ein Kettenglied `{powerW, slots}`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChainEntry {
    pub power_w: f64,
    pub slots: f64,
}

pub fn chain_value(c: &[ChainEntry]) -> Value {
    Value::Array(c.iter().map(|e| json!({"powerW": n(e.power_w), "slots": n(e.slots)})).collect())
}

/// Kette aus JSON (Node-Form, ungeprüft – Rohwerte wie im Aufrufer).
fn chain_from(v: Option<&Value>) -> Vec<Value> {
    arr(v).cloned().unwrap_or_default()
}

/// Node `buildAutomationRuleChain({maxDischargeW, stages})`.
pub fn build_automation_rule_chain(max_discharge_w: Option<&Value>, stages: Option<&Value>) -> Vec<ChainEntry> {
    let capped = ensure_negative(max_discharge_w, 0.0);
    // `stages = []`: fehlt → leer; kein Array → leer
    let Some(stages) = arr(stages) else { return Vec::new() };
    let mut out = Vec::new();
    for st in stages {
        let st = Some(st);
        let ds = jmax(0.0, tfn(get(st, "dischargeSlots"), Some(0.0)).unwrap_or(0.0));
        let dw = jmax(ensure_negative(get(st, "dischargeW"), capped), capped);
        if ds > 0.0 {
            out.push(ChainEntry { power_w: dw, slots: ds });
        }
        let cs = jmax(0.0, tfn(get(st, "cooldownSlots"), Some(0.0)).unwrap_or(0.0));
        let cw = jmax(ensure_negative(get(st, "cooldownW"), capped), capped);
        if cs > 0.0 {
            out.push(ChainEntry { power_w: cw, slots: cs });
        }
    }
    out
}

fn entries_value(c: &[ChainEntry]) -> Vec<Value> {
    c.iter().map(|e| json!({"powerW": n(e.power_w), "slots": n(e.slots)})).collect()
}

/// Node `buildChainVariants({maxDischargeW, stages, availableKwh, slotDurationH})`.
pub fn build_chain_variants(
    max_discharge_w: Option<&Value>,
    stages: Option<&Value>,
    available_kwh: Option<f64>,
    slot_h: f64,
) -> Vec<Vec<ChainEntry>> {
    let Some(list) = arr(stages).filter(|s| !s.is_empty()) else { return Vec::new() };
    let mut variants = Vec::new();
    for count in 1..=list.len() {
        let prefix = Value::Array(list[..count].to_vec());
        let chain = build_automation_rule_chain(max_discharge_w, Some(&prefix));
        if chain.is_empty() {
            continue;
        }
        match available_kwh {
            Some(a) if a > 0.0 => {
                let t = truncate_chain_to_energy(&chain, a, slot_h);
                if !t.is_empty() {
                    variants.push(t);
                }
            }
            _ => variants.push(chain),
        }
    }
    variants
}

/// `truncateChainToEnergy(chain, availableKwh, slotDurationH)`.
fn truncate_chain_to_energy(chain: &[ChainEntry], available_kwh: f64, slot_h: f64) -> Vec<ChainEntry> {
    if available_kwh <= 0.0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut rem = available_kwh;
    for e in chain {
        let p = e.power_w.abs();
        let slots = jmax(0.0, e.slots);
        if slots == 0.0 || p == 0.0 {
            continue;
        }
        let per = (p / 1000.0) * slot_h;
        let max_slots = (rem / per).floor();
        if max_slots <= 0.0 {
            break;
        }
        let used = jmin(slots, max_slots);
        out.push(ChainEntry { power_w: e.power_w, slots: used });
        rem -= used * per;
        if rem <= 0.0 {
            break;
        }
    }
    out
}

/// Summe einer Prognose (`sumForecastSlotsKwh`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ForecastSum {
    pub total_kwh: f64,
    pub avg_confidence: f64,
    pub slots_counted: f64,
}

impl ForecastSum {
    pub fn value(&self) -> Value {
        json!({"totalKwh": n(self.total_kwh), "avgConfidence": n(self.avg_confidence), "slotsCounted": n(self.slots_counted)})
    }
}

/// Node `sumForecastSlotsKwh({slots, fromTs, toTs, defaultDurationMin})`.
pub fn sum_forecast_slots_kwh(slots: Option<&Value>, from_ts: Option<&Value>, to_ts: Option<&Value>, default_min: f64) -> ForecastSum {
    let (Some(list), Some(from), Some(to)) = (arr(slots), is_finite_number(from_ts), is_finite_number(to_ts)) else {
        return ForecastSum::default();
    };
    if to <= from {
        return ForecastSum::default();
    }
    let (mut wh, mut conf, mut counted) = (0.0, 0.0, 0.0);
    for s in list {
        let start = match s.get("start") {
            Some(v) if dvhub_config::js::truthy(Some(v)) => v.as_str().map_or(f64::NAN, date_parse),
            _ => f64::NAN,
        };
        if !start.is_finite() {
            continue;
        }
        let end = match s.get("end") {
            Some(v) if dvhub_config::js::truthy(Some(v)) => v.as_str().map_or(f64::NAN, date_parse),
            _ => start + default_min * 60_000.0,
        };
        let slot_end = if end.is_finite() { end } else { start + default_min * 60_000.0 };
        let os = jmax(start, from);
        let oe = jmin(slot_end, to);
        if oe <= os {
            continue;
        }
        let h = (oe - os) / 3_600_000.0;
        wh += tfn(s.get("powerW"), Some(0.0)).unwrap_or(0.0) * h;
        conf += tfn(s.get("confidence"), Some(0.0)).unwrap_or(0.0);
        counted += 1.0;
    }
    ForecastSum {
        total_kwh: math_round((wh / 1000.0) * 100.0) / 100.0,
        avg_confidence: if counted > 0.0 { math_round((conf / counted) * 100.0) / 100.0 } else { 0.0 },
        slots_counted: counted,
    }
}

/// Ergebnis von `computeForecastReserveSocPct` in Node-Form.
pub fn compute_forecast_reserve_soc_pct(a: &Value) -> Value {
    let cfg_min = tfn(a.get("configuredMinSocPct"), Some(25.0)).unwrap_or(25.0);
    let mk = |eff: f64, hoard: bool, pv: f64, load: f64, net: f64, conf: f64, reason: &str| {
        json!({"effectiveMinSocPct": n(eff), "hoardingActive": hoard, "pvKwh": n(pv), "loadKwh": n(load), "netKwh": n(net),
            "confidence": n(conf), "reason": reason})
    };
    let fallback = mk(cfg_min, false, 0.0, 0.0, 0.0, 0.0, "no_forecast_data");
    let cap = tfn(a.get("batteryCapacityKwh"), Some(0.0)).unwrap_or(0.0);
    let soc = tfn(a.get("currentSocPct"), None);
    // Vorgaben gelten nur für `undefined`; `null` wird über toFiniteNumber zu 0.
    let global_min = a.get("globalMinSocPct").map_or(Some(5.0), |v| tfn(Some(v), Some(5.0))).unwrap_or(5.0);
    let raw = |k: &str, d: f64| a.get(k).map_or(d, |v| to_number(Some(v)));
    let safety = raw("safetyMarginKwh", 1.5);
    let threshold = raw("confidenceThreshold", 0.4);
    let horizon_h = raw("horizonHours", 24.0);
    let now = is_finite_number(a.get("nowTs"));
    let (Some(soc), Some(now)) = (soc, now) else { return fallback };
    if cap <= 0.0 {
        return fallback;
    }
    let to = json!(now + horizon_h * 3_600_000.0);
    let from = json!(now);
    let empty = json!([]);
    let pv = sum_forecast_slots_kwh(Some(a.get("pvSlots").unwrap_or(&empty)), Some(&from), Some(&to), 15.0);
    let load = sum_forecast_slots_kwh(Some(a.get("loadSlots").unwrap_or(&empty)), Some(&from), Some(&to), 60.0);
    let min_conf = jmin(pv.avg_confidence, load.avg_confidence);
    if min_conf < threshold || pv.slots_counted == 0.0 || load.slots_counted == 0.0 {
        return mk(cfg_min, false, pv.total_kwh, load.total_kwh, 0.0, min_conf, "low_confidence");
    }
    let stored = (cap * jmax(0.0, soc - global_min)) / 100.0;
    let net = stored + pv.total_kwh - load.total_kwh;
    if net < -safety {
        return mk(jmax(soc, cfg_min), true, pv.total_kwh, load.total_kwh, math_round(net * 10.0) / 10.0, min_conf, "hoarding_deficit");
    }
    let deficit = jmax(0.0, load.total_kwh - pv.total_kwh) + safety;
    let reserve = (deficit / cap) * 100.0 + global_min;
    let eff = jmax(global_min, jmin(cfg_min, reserve));
    mk(math_round(eff * 10.0) / 10.0, false, pv.total_kwh, load.total_kwh, math_round(net * 10.0) / 10.0, min_conf, "forecast_relaxed")
}

/// Node `computeDynamicAutomationMinSocPct({...})`.
pub fn compute_dynamic_automation_min_soc_pct(
    automation_min: Option<&Value>,
    global_min: Option<&Value>,
    sunset: Option<&Value>,
    sunrise: Option<&Value>,
    now: Option<&Value>,
) -> f64 {
    let a_min = tfn(automation_min, Some(0.0)).unwrap_or(0.0);
    let g_min = tfn(global_min, Some(a_min)).unwrap_or(a_min);
    let (Some(ss), Some(sr), Some(now)) = (tfn(sunset, None), tfn(sunrise, None), tfn(now, None)) else { return a_min };
    if sr <= ss {
        return a_min;
    }
    let eff_sr = sr + SUNRISE_PV_GRACE_MS;
    if now <= ss {
        return a_min;
    }
    if now >= eff_sr {
        return g_min;
    }
    let progress = (now - ss) / (eff_sr - ss);
    a_min - ((a_min - g_min) * progress)
}

/// Zahl-Variante für Aufrufer mit Zahlen.
pub fn dynamic_min_soc(automation_min: f64, global_min: f64, sunset: Option<f64>, sunrise: Option<f64>, now: f64) -> f64 {
    compute_dynamic_automation_min_soc_pct(
        Some(&n_or_nan(automation_min)),
        Some(&n_or_nan(global_min)),
        sunset.map(n_or_nan).as_ref(),
        sunrise.map(n_or_nan).as_ref(),
        Some(&n_or_nan(now)),
    )
}

/// Node `filterFreeAutomationSlots({slots, occupiedWindows})`.
pub fn filter_free_automation_slots(slots: Option<&Value>, windows: &[Value]) -> Vec<Value> {
    let Some(list) = arr(slots) else { return Vec::new() };
    list.iter()
        .filter(|slot| {
            !windows.iter().any(|w| {
                let (Some(s), Some(e), Some(t)) =
                    (tfn(get(Some(w), "startTs"), None), tfn(get(Some(w), "endTs"), None), tfn(get(Some(*slot), "ts"), None))
                else {
                    return false;
                };
                t >= s && t < e
            })
        })
        .cloned()
        .collect()
}

/// Node `filterSlotsByTimeWindow({slots, searchWindowStart, searchWindowEnd})` (Europe/Berlin).
pub fn filter_slots_by_time_window(slots: Option<&Value>, start: Option<&Value>, end: Option<&Value>) -> Vec<Value> {
    let (Some(s), Some(e)) = (parse_hhmm(start), parse_hhmm(end)) else { return Vec::new() };
    arr(slots)
        .into_iter()
        .flatten()
        .filter(|slot| {
            let ts = to_number(get(Some(*slot), "ts"));
            let Some((_, _, _, h, m)) = berlin_parts(ts) else { return false };
            let min = h * 60 + m;
            if s <= e { min >= s && min < e } else { min >= s || min < e }
        })
        .cloned()
        .collect()
}

/// Grenzen der nächsten Suchperiode (`computeNextPeriodBounds`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeriodBounds {
    pub start_ts: f64,
    pub end_ts: f64,
}

/// `localToTs(y, m, d, minuteOfDay)` in Europe/Berlin.
fn local_to_ts(y: i64, m: u32, d: u32, minute: u32) -> f64 {
    let r = days_from_civil(y, m, d) * DAY_MS + i64::from(minute) * 60_000;
    (r - berlin_offset_ms(r)) as f64
}

fn add_days(y: i64, m: u32, d: u32, count: i64) -> (i64, u32, u32) {
    civil_from_days(days_from_civil(y, m, d) + count)
}

/// Node `computeNextPeriodBounds({now, searchWindowStart, searchWindowEnd})` (Europe/Berlin).
pub fn compute_next_period_bounds(now: Option<&Value>, start: Option<&Value>, end: Option<&Value>) -> Option<PeriodBounds> {
    let (s, e) = (parse_hhmm(start)?, parse_hhmm(end)?);
    let now = is_finite_number(now)?;
    let (y, m, d, h, mi) = berlin_parts(now)?;
    let now_min = h * 60 + mi;
    let b = |a: (i64, u32, u32), sa: u32, z: (i64, u32, u32), ez: u32| PeriodBounds {
        start_ts: local_to_ts(a.0, a.1, a.2, sa),
        end_ts: local_to_ts(z.0, z.1, z.2, ez),
    };
    let today = (y, m, d);
    if s > e {
        if now_min >= s {
            return Some(b(today, s, add_days(y, m, d, 1), e));
        }
        if now_min < e {
            return Some(b(add_days(y, m, d, -1), s, today, e));
        }
        return Some(b(today, s, add_days(y, m, d, 1), e));
    }
    if now_min < e {
        return Some(b(today, s, today, e));
    }
    let next = add_days(y, m, d, 1);
    Some(b(next, s, next, e))
}

/// Node `splitIntoContiguousSegments(sortedSlots, slotDurationMs)`.
pub fn split_into_contiguous_segments(sorted: &[Value], dur_ms: f64) -> Vec<Vec<Value>> {
    let Some(first) = sorted.first() else { return Vec::new() };
    let mut segs = vec![vec![first.clone()]];
    for i in 1..sorted.len() {
        let prev = tfn(sorted[i - 1].get("ts"), Some(0.0)).unwrap_or(0.0);
        let cur = tfn(sorted[i].get("ts"), Some(0.0)).unwrap_or(0.0);
        if cur - prev == dur_ms {
            if let Some(last) = segs.last_mut() {
                last.push(sorted[i].clone());
            }
        } else {
            segs.push(vec![sorted[i].clone()]);
        }
    }
    segs
}

/// Ein Plan (`pickBestAutomationPlan`/`pickMultiBlockPlan`).
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Rohwerte `slot.ts`
    pub selected: Vec<Value>,
    pub total_revenue_ct: f64,
    pub chain: Vec<ChainEntry>,
    pub peak_discharge_w: f64,
    /// nur Mehrblock: `blocks`
    pub blocks: Option<Vec<Value>>,
    /// `engine` (vom Baukasten gesetzt)
    pub engine: Option<String>,
}

impl Plan {
    pub fn value(&self) -> Value {
        let mut m = Map::new();
        m.insert("selectedSlotTimestamps".into(), Value::Array(self.selected.clone()));
        m.insert("totalRevenueCt".into(), n(self.total_revenue_ct));
        m.insert("chain".into(), chain_value(&self.chain));
        m.insert("peakDischargeW".into(), n(self.peak_discharge_w));
        if let Some(b) = &self.blocks {
            m.insert("blocks".into(), Value::Array(b.clone()));
        }
        if let Some(e) = &self.engine {
            m.insert("engine".into(), json!(e));
        }
        Value::Object(m)
    }
}

/// `cloneChain(chain)` aus Rohwerten.
fn clone_chain(chain: &[Value]) -> Vec<ChainEntry> {
    chain
        .iter()
        .map(|e| ChainEntry {
            power_w: tfn(e.get("powerW"), Some(0.0)).unwrap_or(0.0),
            slots: jmax(0.0, tfn(e.get("slots"), Some(0.0)).unwrap_or(0.0)),
        })
        .collect()
}

fn ordered_slots(slots: Option<&Value>) -> Vec<Value> {
    let mut v: Vec<Value> = arr(slots)
        .into_iter()
        .flatten()
        .filter(|s| dvhub_config::js::truthy(Some(s)) && tfn(s.get("ts"), None).is_some())
        .cloned()
        .collect();
    // JS-Sortierung stabil
    v.sort_by(|a, b| {
        let (x, y) = (tfn(a.get("ts"), Some(0.0)).unwrap_or(0.0), tfn(b.get("ts"), Some(0.0)).unwrap_or(0.0));
        x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
    });
    v
}

/// Node `pickBestAutomationPlan({slots, chainOptions, slotDurationMs})`; Ketten als Rohwerte.
pub fn pick_best_automation_plan(slots: Option<&Value>, chain_options: &[Value], dur_ms: f64) -> Plan {
    let ordered = ordered_slots(slots);
    let segments = split_into_contiguous_segments(&ordered, dur_ms);
    let mut best = Plan {
        selected: Vec::new(),
        total_revenue_ct: f64::NEG_INFINITY,
        chain: Vec::new(),
        peak_discharge_w: f64::INFINITY,
        blocks: None,
        engine: None,
    };
    for opt in chain_options {
        let expanded = expand_chain_slots(Some(opt));
        let len = expanded.len();
        if len == 0 {
            continue;
        }
        for seg in &segments {
            let mut i = 0;
            while i + len <= seg.len() {
                let window = &seg[i..i + len];
                let total = window.iter().enumerate().fold(0.0, |s, (k, slot)| s + slot_revenue_ct(slot, expanded.get(k).copied()));
                let peak = expanded.iter().fold(0.0, |p, e| jmax(p, e.abs()));
                if total > best.total_revenue_ct || (total == best.total_revenue_ct && peak < best.peak_discharge_w) {
                    best = Plan {
                        selected: window.iter().filter_map(|s| s.get("ts")).filter(|t| !t.is_null()).cloned().collect(),
                        total_revenue_ct: total,
                        chain: clone_chain(opt.as_array().map_or(&[][..], Vec::as_slice)),
                        peak_discharge_w: peak,
                        blocks: None,
                        engine: None,
                    };
                }
                i += 1;
            }
        }
    }
    best
}

/// Zahl-Kette → Rohwerte (für `pick_best_automation_plan`).
pub fn chain_raw(c: &[ChainEntry]) -> Value {
    Value::Array(entries_value(c))
}

/// Node `pickMultiBlockPlan({slots, stages, maxDischargeW, availableKwh, slotDurationMs, slotDurationH})`.
pub fn pick_multi_block_plan(
    slots: Option<&Value>,
    stages: Option<&Value>,
    max_discharge_w: Option<&Value>,
    available_kwh: Option<f64>,
    dur_ms: f64,
    slot_h: f64,
) -> Plan {
    let empty = Plan {
        selected: Vec::new(),
        total_revenue_ct: 0.0,
        chain: Vec::new(),
        peak_discharge_w: 0.0,
        blocks: Some(Vec::new()),
        engine: None,
    };
    let ordered = ordered_slots(slots);
    let Some(stage_list) = arr(stages).filter(|s| !s.is_empty()) else { return empty };
    if ordered.is_empty() {
        return empty;
    }
    struct Block {
        chain: Vec<ChainEntry>,
        expanded: Vec<f64>,
        energy: f64,
        stage: Value,
    }
    let blocks: Vec<Block> = stage_list
        .iter()
        .map(|st| {
            let one = Value::Array(vec![st.clone()]);
            let chain = build_automation_rule_chain(max_discharge_w, Some(&one));
            let expanded = expand_chain_slots(Some(&chain_raw(&chain)));
            let energy = expanded.iter().fold(0.0, |s, p| s + (p.abs() / 1000.0) * slot_h);
            Block { chain, expanded, energy, stage: st.clone() }
        })
        .filter(|b| !b.expanded.is_empty())
        .collect();
    if blocks.is_empty() {
        return empty;
    }
    struct Placed<'a> {
        block: &'a Block,
        revenue: f64,
        ts: Vec<f64>,
    }
    let mut occupied: HashSet<u64> = HashSet::new();
    let key = |t: f64| t.to_bits();
    let mut remaining = available_kwh.unwrap_or(f64::INFINITY);
    let mut placed: Vec<Placed> = Vec::new();
    for _round in 0..20 {
        if remaining <= 0.0 {
            break;
        }
        let free: Vec<Value> =
            ordered.iter().filter(|s| !occupied.contains(&key(tfn(s.get("ts"), Some(0.0)).unwrap_or(0.0)))).cloned().collect();
        let segments = split_into_contiguous_segments(&free, dur_ms);
        let mut best: Option<Placed> = None;
        let mut best_score = f64::NEG_INFINITY;
        for b in &blocks {
            if b.energy > remaining {
                continue;
            }
            let len = b.expanded.len();
            for seg in &segments {
                let mut i = 0;
                while i + len <= seg.len() {
                    let window = &seg[i..i + len];
                    let revenue = window.iter().enumerate().fold(0.0, |s, (k, slot)| s + slot_revenue_ct(slot, b.expanded.get(k).copied()));
                    if revenue <= 0.0 {
                        i += 1;
                        continue;
                    }
                    let mut bonus = 0.0;
                    if !placed.is_empty() {
                        let ws = tfn(window[0].get("ts"), Some(0.0)).unwrap_or(0.0);
                        let we = tfn(window[len - 1].get("ts"), Some(0.0)).unwrap_or(0.0) + dur_ms;
                        for pb in &placed {
                            let ps = pb.ts[0];
                            let pe = pb.ts[pb.ts.len() - 1] + dur_ms;
                            if ws == pe || we == ps {
                                bonus = revenue * 0.15;
                                break;
                            }
                        }
                    }
                    let score = revenue + bonus;
                    if score > best_score {
                        best_score = score;
                        best = Some(Placed {
                            block: b,
                            revenue,
                            ts: window.iter().map(|s| tfn(s.get("ts"), Some(0.0)).unwrap_or(0.0)).collect(),
                        });
                    }
                    i += 1;
                }
            }
        }
        let Some(p) = best else { break };
        for t in &p.ts {
            occupied.insert(key(*t));
        }
        remaining -= p.block.energy;
        placed.push(p);
    }
    placed.sort_by(|a, b| a.ts[0].partial_cmp(&b.ts[0]).unwrap_or(std::cmp::Ordering::Equal));
    let mut selected = Vec::new();
    let mut chain = Vec::new();
    let mut total = 0.0;
    let mut peak: f64 = 0.0;
    for pb in &placed {
        selected.extend(pb.ts.iter().map(|t| n(*t)));
        chain.extend(clone_chain(&entries_value(&pb.block.chain)));
        total += pb.revenue;
        let bp = pb.block.expanded.iter().fold(0.0, |p, e| jmax(p, e.abs()));
        if bp > peak {
            peak = bp;
        }
    }
    let blocks_out = placed
        .iter()
        .map(|pb| json!({"stage": pb.block.stage, "startTs": n(pb.ts[0]), "revenueCt": n(pb.revenue), "slots": pb.ts.len()}))
        .collect();
    Plan { selected, total_revenue_ct: total, chain, peak_discharge_w: peak, blocks: Some(blocks_out), engine: None }
}

/// Für die Vektoren: Kette aus Rohwerten (Aufrufer-Form) unverändert durchreichen.
pub fn chain_from_raw(v: Option<&Value>) -> Vec<Value> {
    chain_from(v)
}

/// Erweiterte Kette in Node-Form (`[{powerW}]`).
pub fn expanded_json(e: &[f64]) -> Value {
    expanded_value(e)
}

/// Ganze Zahl als `on` (für Aufrufer).
pub fn opt_num(x: Option<f64>) -> Value {
    on(x)
}

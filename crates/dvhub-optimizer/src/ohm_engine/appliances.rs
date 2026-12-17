//! Haushaltsgeräte der Anfrage (OHMRAKEL Release fab6332f): `devices/appliancescheduling.py`,
//! `devices/appliancehistory.py`, `devices/appliancemasks.py` (ohne Zeitfenster), `devices/settings/homeappliancesettings.py`
//! und der Geräteteil von `optimization/request/devices.py` (`_appliance`, `_run_started`, `_run_starts`,
//! `_completed_cycles`). Namen und Rechenreihenfolge wie im Original.
//!
//! Zeitpunkte sind Unix-Sekunden (`f64`) wie `DateTime.timestamp()`; Tage sind örtliche Kalendertage (Text
//! `JJJJ-MM-TT`) in der Zeitzone des Laufs (Fix 795288de: Fristen als Zeitpunkte, auch in der doppelten Herbststunde).
//! Zeitfenster (`time_windows`, `cycle_time_windows`) sind portiert (`configabc.TimeWindow`/`TimeWindowSequence`,
//! `_windows_allow_run`, `appliancemasks.OrderMasks`): Wanduhrzeiten werden in der Zeitzone des Laufs gemappt
//! (`fold=1`: doppelte Herbstzeit = die spätere, Uhrzeit in der März-Lücke = Pendulum/zoneinfo-Normalisierung).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::resolve::Resolve;
use crate::tz;

type R<T> = Result<T, Resolve>;

/// `appliancescheduling.STALE_RUN_FACTOR`
pub const STALE_RUN_FACTOR: f64 = 2.0;

/// `appliancescheduling.START_GRACE_SECONDS` (EOS #1639): Ein Lauf, der höchstens so viele Sekunden nach dem Slotbeginn
/// startet, zählt als Start zum Slotbeginn; Fenster, frühester Start und Frist gelten dann ab dem Slotbeginn.
pub const START_GRACE_SECONDS: f64 = 120.0;
/// `appliancehistory.MAX_EXACT_CYCLES`
pub const MAX_EXACT_CYCLES: i64 = 8;
/// `appliancehistory.MAX_ORDER_SETS`
pub const MAX_ORDER_SETS: i64 = 256;
/// `appliancehistory.MAX_EXACT_APPLIANCES`
pub const MAX_EXACT_APPLIANCES: usize = 10;
/// `request/devices.RUN_STARTED_LOOKBACK_HOURS`
pub const RUN_STARTED_LOOKBACK_HOURS: f64 = 48.0;

pub const APPLIANCE_NOT_PLANNED: &str = "appliance_not_planned";
pub const APPLIANCE_CYCLES_REDUCED: &str = "appliance_cycles_reduced";
pub const APPLIANCE_RULE_STRICT: &str = "appliance_rule_strict";
pub const APPLIANCE_COUNT_INVALID: &str = "appliance_count_invalid";

fn invalid<T>(msg: impl Into<String>) -> R<T> {
    Err(Resolve::Invalid(msg.into()))
}
fn unsupported<T>(msg: impl Into<String>) -> R<T> {
    Err(Resolve::Unsupported(msg.into()))
}

// ── Zeitfenster (`configabc.TimeWindow` / `TimeWindowSequence`) ─────────────────────────────────

/// Ein `TimeWindow`: Wanduhrzeit (Sekunden des Tages), Dauer, optionales Ende (`end_time`) und
/// Tages-/Datums-/Monatsbeschränkung, die zum Öffnungstag gehören.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeWindow {
    /// Uhrzeit des Beginns (Wanduhr, Sekunden des Tages).
    pub start: f64,
    /// `duration.total_seconds()`.
    pub duration: f64,
    /// Uhrzeit des (ausschließenden) Endes, falls gesetzt.
    pub end: Option<f64>,
    /// `0` = Montag … `6` = Sonntag (wie `day_of_week` normalisiert wird).
    pub day_of_week: Option<i64>,
    /// Kalendertag des Beginns (Tage seit 1970).
    pub date: Option<i64>,
    /// Monatsbeschränkung 1..=12 des Beginns.
    pub month: Option<u32>,
}

/// Ein Zyklusfenster: `TimeWindow` mit `value` (Zyklus-Index; `None` = wird ignoriert).
#[derive(Debug, Clone, PartialEq)]
pub struct CycleWindow {
    pub value: Option<f64>,
    pub window: TimeWindow,
}

/// Wanduhrzeit-Text → Sekunden des Tages (`"HH"`, `"HH:MM"`, `"HH:MM:SS[.frac]"`).
fn parse_wall_text(s: &str) -> Option<f64> {
    let mut it = s.split(':');
    let h: f64 = it.next()?.parse().ok()?;
    let m: f64 = it.next().map(|x| x.parse().ok()).unwrap_or(Some(0.0))?;
    let sec: f64 = match it.next() {
        None => 0.0,
        Some(x) => x.parse().ok()?,
    };
    if it.next().is_some() || !(0.0..24.0).contains(&h) || !(0.0..60.0).contains(&m) || !(0.0..60.0).contains(&sec) {
        return None;
    }
    Some(h * 3600.0 + m * 60.0 + sec)
}

/// ISO-8601-Dauer (`"PT1H45M"`, `"P2D"`, `"PT0S"`) → Sekunden, wie `pendulum.parse` für Dauer-Texte.
fn parse_iso_duration_s(s: &str) -> Option<f64> {
    let t = s.trim();
    let (t, sign) = if let Some(r) = t.strip_prefix('-') {
        (r, -1.0)
    } else if let Some(r) = t.strip_prefix('+') {
        (r, 1.0)
    } else {
        (t, 1.0)
    };
    let t = t.strip_prefix(['P', 'p'])?;
    let (date_part, time_part) = match t.find(['T', 't']) {
        Some(i) => (&t[..i], Some(&t[i + 1..])),
        None => (t, None),
    };
    let scales = [86_400.0_f64, 3_600.0, 60.0, 1.0];
    let mut total = 0.0;
    let mut seen = [false; 4];
    let mut part = date_part;
    while !part.is_empty() {
        let e = part.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let (num_s, r) = part.split_at(e);
        if num_s.is_empty() || r.is_empty() {
            return None;
        }
        let unit = r.as_bytes()[0].to_ascii_uppercase() as char;
        let pos = if part == date_part {
            match unit {
                'D' => 0,
                _ => return None,
            }
        } else {
            match unit {
                'H' => 1,
                'M' => 2,
                'S' => 3,
                _ => return None,
            }
        };
        if seen[pos] {
            return None;
        }
        seen[pos] = true;
        total += num_s.parse::<f64>().ok()? * scales[pos];
        part = &r[1..];
    }
    if let Some(t) = time_part {
        part = t;
        while !part.is_empty() {
            let e = part.find(|c: char| !c.is_ascii_digit() && c != '.')?;
            let (num_s, r) = part.split_at(e);
            if num_s.is_empty() || r.is_empty() {
                return None;
            }
            let unit = r.as_bytes()[0].to_ascii_uppercase() as char;
            let pos = match unit {
                'H' => 1,
                'M' => 2,
                'S' => 3,
                _ => return None,
            };
            if seen[pos] {
                return None;
            }
            seen[pos] = true;
            total += num_s.parse::<f64>().ok()? * scales[pos];
            part = &r[1..];
        }
    }
    if date_part.is_empty() && time_part.is_none() {
        return None;
    }
    Some(sign * total)
}

/// `to_duration`-Text wie `"2 hours 30 minutes"` (Pendulum-`re.findall`-Scan über `Zahl Einheit`-Paare).
fn parse_plain_duration_s(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = 0usize;
    let mut total: Option<f64> = None;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i < b.len() && b[i] == b'.' {
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        }
        let num: f64 = s[start..i].parse().ok()?;
        let mut j = i;
        while j < b.len() && (b[j] as char).is_ascii_whitespace() {
            j += 1;
        }
        let rest = s[j..].to_ascii_lowercase();
        let (secs, len) = if rest.starts_with("day") {
            (86_400.0, 3)
        } else if rest.starts_with("hour") {
            (3_600.0, 4)
        } else if rest.starts_with("minute") {
            (60.0, 6)
        } else if rest.starts_with("second") {
            (1.0, 6)
        } else {
            i = start + 1;
            continue;
        };
        total = Some(total.unwrap_or(0.0) + num * secs);
        i = j + len;
    }
    total
}

/// `to_duration` aus einem Konfigurationswert (Zahl = Sekunden, Text = ISO-Dauer oder `"N hours"`-Form).
fn parse_duration_s(v: &Value, what: &str) -> R<f64> {
    match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| Resolve::Invalid(format!("{what}: duration"))),
        Value::String(s) => match parse_iso_duration_s(s).or_else(|| parse_plain_duration_s(s)) {
            Some(x) => Ok(x),
            None => invalid(format!("{what}: duration {s:?}")),
        },
        _ => invalid(format!("{what}: duration")),
    }
}

/// Ein Fenstereintrag lesen: `TimeWindow` plus optionalen `value` (Zyklus-Index).
fn parse_window_entry(v: &Value, what: &str) -> R<(Option<f64>, TimeWindow)> {
    let Some(o) = v.as_object() else {
        return invalid(format!("{what}: Zeitfenster ist kein Objekt"));
    };
    let start = match o.get("start_time") {
        Some(Value::String(s)) => parse_wall_text(s).ok_or_else(|| Resolve::Invalid(format!("{what}: start_time {s:?}")))?,
        Some(x) => match int_field(x) {
            Some(h) if (0.0..24.0).contains(&h) => h * 3600.0,
            _ => return invalid(format!("{what}: start_time")),
        },
        None => return invalid(format!("{what}: start_time fehlt")),
    };
    let duration = match o.get("duration") {
        None => 0.0,
        Some(v) => parse_duration_s(v, what)?,
    };
    let end = match o.get("end_time") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_wall_text(s).ok_or_else(|| Resolve::Invalid(format!("{what}: end_time {s:?}")))?),
        Some(x) => Some(match int_field(x) {
            Some(h) if (0.0..24.0).contains(&h) => h * 3600.0,
            _ => return invalid(format!("{what}: end_time")),
        }),
    };
    let day_of_week = match o.get("day_of_week") {
        None | Some(Value::Null) => None,
        Some(v) => match int_field(v) {
            Some(d) if (0.0..=6.0).contains(&d) => Some(d as i64),
            _ => match v.as_str() {
                Some(s) => {
                    let days = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
                    let low = s.to_lowercase();
                    Some(days.iter().position(|d| *d == low).ok_or_else(|| Resolve::Invalid(format!("{what}: day_of_week {s:?}")))? as i64)
                }
                None => return invalid(format!("{what}: day_of_week")),
            },
        },
    };
    let date = match o.get("date") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(tz::day_number(s).ok_or_else(|| Resolve::Invalid(format!("{what}: date {s:?}")))?),
        _ => return invalid(format!("{what}: date")),
    };
    let month = match o.get("month") {
        None | Some(Value::Null) => None,
        Some(v) => match int_field(v) {
            Some(m) if (1.0..=12.0).contains(&m) => Some(m as u32),
            _ => return invalid(format!("{what}: month")),
        },
    };
    let value = match o.get("value") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_f64().filter(|x| *x >= 0.0).ok_or_else(|| Resolve::Invalid(format!("{what}: value")))?),
    };
    let window = TimeWindow { start, duration, end, day_of_week, date, month };
    Ok((value, window))
}

/// Eine `TimeWindowSequence`-Liste (Objekt `{"windows": […]}` oder direkte Liste) lesen.
fn parse_windows(v: &Value, what: &str) -> R<Vec<(Option<f64>, TimeWindow)>> {
    let list = match v {
        Value::Array(a) => a.as_slice(),
        Value::Object(o) => o.get("windows").and_then(Value::as_array).map_or(&[][..], |a| a.as_slice()),
        _ => return invalid(format!("{what}: Zeitfenster-Liste")),
    };
    list.iter().map(|w| parse_window_entry(w, what)).collect()
}

fn parse_shared_windows(v: &Value, what: &str) -> R<Vec<TimeWindow>> {
    Ok(parse_windows(v, what)?.into_iter().map(|(_, w)| w).collect())
}

fn parse_cycle_windows(v: &Value, what: &str) -> R<Vec<CycleWindow>> {
    Ok(parse_windows(v, what)?.into_iter().map(|(value, w)| CycleWindow { value, window: w }).collect())
}

/// Wanduhrzeit an einem örtlichen Tag → Epoch-ms mit `fold=1`: bei doppelter Uhrzeit (Herbst)
/// die späteren Vorkommen (`local_candidates` aufsteigend, das letzte). Eine Uhrzeit in der
/// Frühjahrs-Lücke existiert nicht; Pendulum normalisiert sie mit dem Default **vorwärts über die
/// Lücke** (Versatz VOR der Umstellung: 02:30 am 29.03. → 03:30 CEST = 01:30 UTC).
fn wall_epoch_ms(tz: &str, day: &str, wall: f64) -> Option<i64> {
    let (y, m, d) = tz::parse_date(day)?;
    let wall_ms = (wall * 1000.0).round() as i64;
    let local = crate::jsdate::date_utc(
        y,
        i64::from(m) - 1,
        i64::from(d),
        wall_ms / 3_600_000,
        wall_ms / 60_000 % 60,
        wall_ms / 1000 % 60,
        wall_ms % 1000,
    );
    let c = tz::local_candidates(local, tz);
    Some(match c.last() {
        Some(ms) => *ms,
        None => local - tz::offset_ms(local - 3 * 3_600_000, tz),
    })
}

/// `TimeWindow._window_start_end`: (Öffnung, ausschließende Schlussung) in ms für ein Anker-Tagesdatum.
/// Das explizite Ende ist die erste Wanduhrzeit STRENG nach dem Beginn; `end_time <= start_time`
/// refers to the following day; wirksam ist das spätere der beiden Enden (Zeitpunkte verglichen).
fn window_start_end(w: &TimeWindow, day: &str, tz: &str) -> Option<(i64, i64)> {
    let open = wall_epoch_ms(tz, day, w.start)?;
    let dur_ms = (w.duration * 1000.0).round() as i64;
    let duration_end = open + dur_ms;
    let Some(end) = w.end else {
        return Some((open, duration_end));
    };
    let end_day = if end <= w.start { tz::add_days(day, 1)? } else { day.to_string() };
    let explicit = wall_epoch_ms(tz, &end_day, end)?;
    Some((open, if explicit - duration_end > 0 { explicit } else { duration_end }))
}

/// Ob das Anker-Tagesdatum den Beschränkungen (`date`, `day_of_week`, `month`) des Fensters
/// entspricht – sie gehören zum Öffnungstag.
fn anchor_matches(w: &TimeWindow, day: &str) -> bool {
    if let Some(d) = w.date
        && tz::day_number(day) != Some(d)
    {
        return false;
    }
    if let Some(dow) = w.day_of_week {
        let Some(n) = tz::day_number(day) else {
            return false;
        };
        if (n + 3).rem_euclid(7) != dow {
            return false;
        }
    }
    if let Some(mo) = w.month
        && tz::parse_date(day).is_none_or(|(_, m, _)| m != mo)
    {
        return false;
    }
    true
}

/// `_windows_allow_run`: volle Abdeckung inkl. Fenster, die an früheren örtlichen Tagen verankert
/// sind (`days_back`-Rückwärts-Suche ab Mittag 12, damit jeder zurückliegende Tag sein richtiges
/// Datum hat; `fold=1`; Merge = Intervall-Überdeckung in Lauf-Offset-Größen, geteilte Fenster
/// brauchen EINE vollständige enthaltene Vorkommnis, Zyklusfenster die Union).
fn windows_allow_run(windows: &[TimeWindow], start: f64, run_seconds: f64, merge: bool, tz: &str) -> bool {
    let mut intervals: Vec<(f64, f64)> = Vec::new();
    let day0 = tz::local_date((start * 1000.0).floor() as i64, tz);
    let mut covered_until = 0.0;
    for w in windows {
        let days_back = (w.duration / 86_400.0).ceil() as i64 + 1;
        for offset in 0..=days_back {
            let Some(day) = tz::add_days(&day0, -offset) else {
                continue;
            };
            if !anchor_matches(w, &day) {
                continue;
            }
            let Some((open_ms, close_ms)) = window_start_end(w, &day, tz) else {
                continue;
            };
            let opening = open_ms as f64 / 1000.0 - start;
            let closing = close_ms as f64 / 1000.0 - start;
            if opening <= 0.0 && run_seconds <= closing {
                return true;
            }
            if merge && opening < run_seconds && closing > 0.0 {
                intervals.push((opening, closing));
            }
        }
    }
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    for (opening, closing) in intervals {
        if opening > covered_until {
            break;
        }
        covered_until = covered_until.max(closing);
        if covered_until >= run_seconds {
            return true;
        }
    }
    false
}

// ── Einstellungen (`HomeApplianceCommonSettings`) ─────────────────────────────────────────────

/// Konfiguration eines Geräts.
#[derive(Debug, Clone, PartialEq)]
pub struct ApplianceSettings {
    pub device_id: String,
    pub consumption_wh: Option<f64>,
    pub duration_h: Option<f64>,
    pub num_cycles: i64,
    /// `time_windows`: gemeinsame Fenster aller Zyklen (`None` = nicht gesetzt).
    pub time_windows: Option<Vec<TimeWindow>>,
    /// `cycle_time_windows`: Fenster je Zyklus (`value` = Zyklus-Index; `None` = nicht gesetzt).
    pub cycle_time_windows: Option<Vec<CycleWindow>>,
    pub min_cycle_gap_h: f64,
    pub cycles_completed_measurement_key: Option<String>,
    pub run_started_measurement_key: Option<String>,
    pub load_profile_power_w: Option<Vec<f64>>,
    pub load_profile_interval_seconds: Option<f64>,
    /// `schedule_mode == DAILY`
    pub daily: bool,
    pub earliest_start: Option<f64>,
    pub deadline: Option<f64>,
    /// `deadline_policy == STRICT`
    pub strict_deadline: bool,
}

const FIELDS: &[&str] = &[
    "device_id",
    "consumption_wh",
    "duration_h",
    "num_cycles",
    "cycle_time_windows",
    "min_cycle_gap_h",
    "cycles_completed_measurement_key",
    "run_started_measurement_key",
    "load_profile_power_w",
    "load_profile_interval_seconds",
    "schedule_mode",
    "time_windows",
    "earliest_start_datetime",
    "deadline_datetime",
    "deadline_policy",
    // berechnete Felder, die ein zurückgelesener Baum mitbringt
    "effective_num_cycles",
    "measurement_keys",
];

fn int_field(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_i64().map(|i| i as f64).or_else(|| n.as_f64().filter(|f| f.fract() == 0.0)),
        _ => None,
    }
}

impl ApplianceSettings {
    /// Liest ein Gerät wie pydantic (Vorgaben, Prüfungen). `date` liest Zeitpunkte.
    pub fn parse(dev: &Value, date: &dyn Fn(Option<&Value>) -> R<Option<f64>>) -> R<Self> {
        let Some(o) = dev.as_object() else { return invalid("home appliance: kein Objekt") };
        let id = o.get("device_id").and_then(Value::as_str).unwrap_or_default().to_string();
        let what = format!("Gerät {id}");
        for (k, v) in o {
            if !FIELDS.contains(&k.as_str()) && !v.is_null() {
                return unsupported(format!("{what}: Feld {k} gehört nicht zur DVhub-Teilmenge"));
            }
        }
        let time_windows = match o.get("time_windows") {
            None | Some(Value::Null) => None,
            Some(v) => Some(parse_shared_windows(v, &what)?),
        };
        let cycle_time_windows = match o.get("cycle_time_windows") {
            None | Some(Value::Null) => None,
            Some(v) => Some(parse_cycle_windows(v, &what)?),
        };
        let get = |k: &str| o.get(k);
        let profile = match get("load_profile_power_w") {
            None | Some(Value::Null) => None,
            Some(Value::Array(a)) => {
                let mut p = Vec::new();
                for x in a {
                    let Some(f) = x.as_f64() else { return invalid(format!("{what}: load_profile_power_w")) };
                    p.push(f);
                }
                Some(p)
            }
            Some(_) => return invalid(format!("{what}: load_profile_power_w")),
        };
        // `_profile_replaces_flat_defaults`: mit Profil entfallen die flachen Vorgaben.
        let flat = |k: &str, default: f64| -> R<Option<f64>> {
            match get(k) {
                None if profile.is_some() => Ok(None),
                None => Ok(Some(default)),
                Some(Value::Null) => Ok(None),
                Some(v) => match int_field(v) {
                    Some(x) if x > 0.0 => Ok(Some(x)),
                    _ => invalid(format!("{what}: {k} muss eine ganze Zahl > 0 sein")),
                },
            }
        };
        let consumption_wh = flat("consumption_wh", 3000.0)?;
        let duration_h = flat("duration_h", 3.0)?;
        // Python `HomeApplianceCommonSettings.duration_h` ist `Field(gt=0, le=24)`: ein expliziter
        // Wert über 24 h scheitert bereits beim Konfigurations-Parse (pydantic-ValidationError;
        // solche Fälle tragen in den Aufnahmen `error` und kein `task`).
        if let Some(d) = duration_h.filter(|d| *d > 24.0) {
            return invalid(format!("{what}: duration_h Input should be less than or equal to 24 (got {d})"));
        }
        let num_cycles = match get("num_cycles") {
            None => 1,
            Some(v) => match int_field(v) {
                Some(x) if x >= 1.0 => x as i64,
                _ => return invalid(format!("{what}: num_cycles")),
            },
        };
        let min_cycle_gap_h = match get("min_cycle_gap_h") {
            None => 0.0,
            Some(v) => match int_field(v) {
                Some(x) if x >= 0.0 => x,
                _ => return invalid(format!("{what}: min_cycle_gap_h")),
            },
        };
        let text = |k: &str| -> R<Option<String>> {
            match get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => invalid(format!("{what}: {k}")),
            }
        };
        let interval = match get("load_profile_interval_seconds") {
            None | Some(Value::Null) => None,
            Some(v) => match int_field(v) {
                Some(x) if x > 0.0 => Some(x),
                _ => return invalid(format!("{what}: load_profile_interval_seconds")),
            },
        };
        let daily = match text("schedule_mode")?.as_deref() {
            None | Some("ONCE") => false,
            Some("DAILY") => true,
            Some(m) => return invalid(format!("{what}: schedule_mode {m}")),
        };
        let strict_deadline = match text("deadline_policy")?.as_deref() {
            None | Some("BEST_EFFORT") => false,
            Some("STRICT") => true,
            Some(m) => return invalid(format!("{what}: deadline_policy {m}")),
        };
        // `validate_home_appliance_load_definition`
        let partial = consumption_wh.is_some() || duration_h.is_some();
        let full = consumption_wh.is_some() && duration_h.is_some();
        if let Some(p) = &profile {
            if partial {
                return invalid(format!("{what}: load_profile_power_w together with consumption_wh/duration_h"));
            }
            if p.is_empty() || p.iter().any(|x| !x.is_finite() || *x < 0.0) {
                return invalid(format!("{what}: load_profile_power_w must contain finite non-negative values"));
            }
        } else if !full {
            return invalid(format!("{what}: consumption_wh and duration_h are required without a load profile"));
        }
        // Python `HomeApplianceCommonSettings.validate_schedule_bounds` (Model-Validator beim
        // Konfigurations-Parse): `deadline_datetime` muss strikt NACH `earliest_start_datetime`
        // liegen (`compare_datetimes(...).le` → ValueError). Ein solcher Fall scheitert als Lauf,
        // also `Resolve::Invalid` wie Python (`ValueError`); Aufnahmen mit diesem Fehler tragen
        // `error` und kein `task`. Die Lauf-Zeitbehandlung (Frist-Relaxing, `appliance_not_planned`
        // bei STRICT) greift erst darunter: Frist NACH frühestem Start, aber ohne nutzbaren Start.
        let earliest_start = date(get("earliest_start_datetime"))?;
        let deadline = date(get("deadline_datetime"))?;
        if let (Some(e), Some(d)) = (earliest_start, deadline)
            && d <= e
        {
            let raw = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            return invalid(format!(
                "{}: deadline_datetime {} must be after earliest_start_datetime {}.",
                what,
                raw("deadline_datetime"),
                raw("earliest_start_datetime")
            ));
        }
        // `effective_num_cycles`: mit Zyklusfenstern zählt die Zahl der verschiedenen Zyklus-Indizes
        // (`int(window.value)`); das Feld `num_cycles` wird dann ignoriert.
        let num_cycles = match &cycle_time_windows {
            Some(ws) => ws.iter().filter_map(|cw| cw.value).map(|v| v.trunc() as i64).collect::<BTreeSet<i64>>().len() as i64,
            None => num_cycles,
        };
        if num_cycles > 120 {
            return unsupported(format!("{what}: mehr als 120 Zyklen"));
        }
        Ok(ApplianceSettings {
            device_id: id,
            consumption_wh,
            duration_h,
            num_cycles,
            time_windows,
            cycle_time_windows,
            min_cycle_gap_h,
            cycles_completed_measurement_key: text("cycles_completed_measurement_key")?,
            run_started_measurement_key: text("run_started_measurement_key")?,
            load_profile_power_w: profile,
            load_profile_interval_seconds: interval,
            daily,
            earliest_start,
            deadline,
            strict_deadline,
        })
    }

    /// `measurement_keys`
    pub fn cycles_key(&self) -> String {
        self.cycles_completed_measurement_key.clone().unwrap_or_else(|| format!("{}.cycles_completed", self.device_id))
    }
    pub fn run_key(&self) -> String {
        self.run_started_measurement_key.clone().unwrap_or_else(|| format!("{}.run_started_at", self.device_id))
    }
}

/// Messwert-Schlüssel eines Gerätes aus dem Konfigurationsbaum (ohne Prüfung).
pub fn measurement_keys_of(dev: &Value) -> Vec<String> {
    let id = dev.get("device_id").and_then(Value::as_str).unwrap_or_default();
    let key = |k: &str, d: String| dev.get(k).and_then(Value::as_str).map_or(d, str::to_string);
    vec![
        key("cycles_completed_measurement_key", format!("{id}.cycles_completed")),
        key("run_started_measurement_key", format!("{id}.run_started_at")),
    ]
}

// ── Zeit ────────────────────────────────────────────────────────────────────────────────────────

/// Örtliche Tage und Mitternächte.
#[derive(Debug, Clone)]
pub struct Clock {
    pub tz: String,
}

impl Clock {
    pub fn date(&self, s: f64) -> String {
        tz::local_date((s * 1000.0).floor() as i64, &self.tz)
    }
    /// `start_of_day`
    pub fn midnight(&self, s: f64) -> f64 {
        let ms = (s * 1000.0).floor() as i64;
        let date = tz::local_date(ms, &self.tz);
        tz::local_midnight(&date, &self.tz).map_or(s - s.rem_euclid(86_400.0), |(m, _)| m as f64 / 1000.0)
    }
}

/// Mikrosekunden wie `appliancemasks._us`.
fn us(s: f64) -> i64 {
    (s * 1e6).round() as i64
}

// ── `appliancehistory.py` ───────────────────────────────────────────────────────────────────────

/// `OpenOrders`
#[derive(Debug, Clone, PartialEq)]
pub struct OpenOrders {
    pub num_orders: i64,
    pub left: i64,
    pub touched: u128,
    pub safe: Option<Vec<bool>>,
}

impl OpenOrders {
    pub fn allows(&self, choice: u128) -> bool {
        if choice.count_ones() as i64 > self.left {
            return false;
        }
        match &self.safe {
            None => choice & self.touched == 0,
            Some(safe) => safe[choice as usize],
        }
    }
    pub fn most(&self) -> i64 {
        match &self.safe {
            None => 0.max(self.left.min(self.num_orders - self.touched.count_ones() as i64)),
            Some(safe) => (0..safe.len() as u128).filter(|c| self.allows(*c)).map(|c| c.count_ones() as i64).max().unwrap_or(0),
        }
    }
}

pub fn exact_rule_applies(num_orders: i64) -> bool {
    num_orders <= MAX_EXACT_CYCLES && (1i64 << num_orders) <= MAX_ORDER_SETS
}

type Masks = BTreeSet<u128>;

// ── `appliancemasks.py` (`OrderMasks`) ────────────────────────────────────────────────────────────

const SECOND_US: i64 = 1_000_000;
const MINUTE_US: i64 = 60_000_000;

/// Python `//` (Abrunden auch bei negativen Werten).
fn floor_div(a: i64, b: i64) -> i64 {
    let q = a.div_euclid(b);
    if (a < 0) != (b < 0) && a % b != 0 { q - 1 } else { q }
}

/// `_allows`: Ob die Öffnungen einen Lauf abdecken – wie `_windows_allow_run` (Enthaltung oder,
/// bei `merge`, Intervall-Überdeckung); die Zeitpunkte sind µs.
fn allows_intervals(intervals: &[(i64, i64)], start: i64, run: i64, merge: bool) -> bool {
    let end = start.wrapping_add(run);
    if intervals.iter().any(|(o, c)| *o <= start && end <= *c) {
        return true;
    }
    if !merge {
        return false;
    }
    let mut covered = start;
    let mut list: Vec<(i64, i64)> = intervals.iter().copied().filter(|(o, c)| *o < end && *c > start).collect();
    list.sort_unstable();
    for (o, c) in list {
        if o > covered {
            return false;
        }
        covered = covered.max(c);
        if covered >= end {
            return true;
        }
    }
    false
}

/// Fenster eines Zyklus nach seiner Stelle (0 = erster Zyklus). Die Indizes benennen die Zyklen der Reihe nach und müssen
/// nicht lückenlos sein: der kleinste Index läuft zuerst (EOS d461b80d `CycleTimeWindowSequence.cycle_windows`).
fn cycle_windows_at(settings: &ApplianceSettings, cycle: i64) -> Vec<TimeWindow> {
    let Some(ws) = &settings.cycle_time_windows else { return Vec::new() };
    let indices: BTreeSet<i64> = ws.iter().filter_map(|cw| cw.value).map(|v| v.trunc() as i64).collect();
    let Some(&index) = usize::try_from(cycle).ok().and_then(|position| indices.iter().nth(position)) else {
        return Vec::new();
    };
    ws.iter().filter_map(|cw| cw.value.filter(|v| v.trunc() as i64 == index).map(|_| cw.window.clone())).collect()
}

/// Die Öffnungen eines Tages (`OrderMasks._day`): (geteilte, je Zyklus) in µs; `None` = keine Beschränkung.
type DayOpenings = (Option<Vec<(i64, i64)>>, Vec<Vec<(i64, i64)>>);

/// `OrderMasks`: Masken der Aufträge (Bit je Zyklus), die ein Lauf bedient haben kann – ohne jeden
/// Schritt zu bewerten: zwischen zwei Schwellen (Fenster geht auf/zu, ein Tag beginnt) ändert
/// sich die Antwort nicht, ein Messpunkt je Spanne genügt.
#[derive(Debug, Clone)]
struct OrderMasks {
    shared: Option<Vec<TimeWindow>>,
    cycles: Vec<Vec<TimeWindow>>,
    run_us: i64,
    samples: i64,
}

impl OrderMasks {
    fn new(settings: &ApplianceSettings, run_seconds: f64) -> Self {
        let shared = settings.time_windows.clone();
        // Python `[self._cycle_windows(cycle) for cycle in range(self.num_cycles)]`: Fenster nach Stelle wie bei den
        // erlaubten Starts (EOS d461b80d); ohne Zyklusfenster je Zyklus eine leere Liste, nicht gar keine.
        let cycles = (0..settings.num_cycles.max(0)).map(|c| cycle_windows_at(settings, c)).collect();
        OrderMasks { shared, cycles, run_us: us(run_seconds), samples: (run_seconds / 60.0).ceil() as i64 }
    }

    /// `_openings`: die Öffnungen der Fenster, die für einen am örtlichen Tag beginnenden Lauf zählen.
    fn openings(&self, windows: &[TimeWindow], day: &str, tz: &str) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        for w in windows {
            let days_back = (w.duration / 86_400.0).ceil() as i64 + 1;
            for offset in 0..=days_back {
                let Some(anchor) = tz::add_days(day, -offset) else {
                    continue;
                };
                if !anchor_matches(w, &anchor) {
                    continue;
                }
                if let Some((open_ms, close_ms)) = window_start_end(w, &anchor, tz) {
                    out.push((open_ms * 1000, close_ms * 1000));
                }
            }
        }
        out
    }

    fn day_openings(&self, day: &str, tz: &str) -> DayOpenings {
        (self.shared.as_ref().map(|ws| self.openings(ws, day, tz)), self.cycles.iter().map(|ws| self.openings(ws, day, tz)).collect())
    }

    fn mask(&self, openings: &DayOpenings, start: i64, run: i64) -> u128 {
        let (shared, cycles) = openings;
        if let Some(shared) = shared
            && !allows_intervals(shared, start, run, false)
        {
            return 0;
        }
        let mut mask = 0u128;
        for (cycle, intervals) in cycles.iter().enumerate() {
            if self.cycles.get(cycle).is_none_or(Vec::is_empty) || allows_intervals(intervals, start, run, true) {
                mask |= 1u128 << cycle;
            }
        }
        mask
    }

    /// `_stretches`: (Index, Maske) jeder Spanne von Messpunkten mit einer Maske.
    fn stretches(&self, origin: i64, step: i64, count: i64, run: i64, tz: &str) -> (Vec<i64>, Vec<u128>) {
        if count <= 0 {
            return (Vec::new(), Vec::new());
        }
        let last = origin + (count - 1) * step;
        let mut midnights: Vec<i64> = Vec::new();
        let mut days: Vec<DayOpenings> = Vec::new();
        // Python: `day = start_of_day(first)`; der erste Tag wird immer genommen, jeder weitere
        // nur, solange sein Mitternachts-Moment `<= last` liegt.
        let first_day = tz::local_date(origin.div_euclid(1000), tz);
        let Some((first_mid_ms, _)) = tz::local_midnight(&first_day, tz) else {
            return (Vec::new(), Vec::new());
        };
        midnights.push(first_mid_ms * 1000);
        days.push(self.day_openings(&first_day, tz));
        let mut day = first_day;
        while let Some(next) = tz::add_days(&day, 1) {
            let Some((next_mid_ms, _)) = tz::local_midnight(&next, tz) else {
                break;
            };
            if next_mid_ms * 1000 > last {
                break;
            }
            midnights.push(next_mid_ms * 1000);
            days.push(self.day_openings(&next, tz));
            day = next;
        }
        let mut thresholds: BTreeSet<i64> = midnights.iter().skip(1).copied().collect();
        for (shared, cycles) in &days {
            for iv in shared.iter().flatten().chain(cycles.iter().flatten()) {
                thresholds.insert(iv.0);
                thresholds.insert(iv.0 - run);
            }
        }
        let mut indexes: BTreeSet<i64> = [0].into_iter().collect();
        for t in thresholds {
            let index = floor_div(t - origin, step);
            if index >= 0 && index < count {
                indexes.insert(index);
            }
            if index + 1 >= 0 && index + 1 < count {
                indexes.insert(index + 1);
            }
        }
        let starts: Vec<i64> = indexes.into_iter().collect();
        let masks = starts
            .iter()
            .map(|&index| {
                let moment = origin + index * step;
                let bucket = midnights.partition_point(|m| *m <= moment) - 1;
                self.mask(&days[bucket], moment, run)
            })
            .collect();
        (starts, masks)
    }

    /// `_whole`: die Maske des ganzen Laufs, der endet wie in `_windows_allow_run`.
    fn whole(&self, start: i64, tz: &str) -> u128 {
        // `start` in µs, `local_date` will ms (nicht Sekunden: sonst Januar 1970, Befund e00a5621b P1).
        let date = tz::local_date(start.div_euclid(1000), tz);
        let openings = self.day_openings(&date, tz);
        self.mask(&openings, start, self.run_us)
    }

    /// `of_run`: die Masken eines Laufs per ganzem Lauf, per Beginn oder per beliebigem Teil.
    fn of_run(&self, start: i64, tz: &str) -> Masks {
        let (_, masks) = self.stretches(start, MINUTE_US, self.samples, SECOND_US, tz);
        let mut out: Masks = [masks.first().copied().unwrap_or(0)].into_iter().collect();
        let mut touched = 0u128;
        for m in &masks {
            touched |= *m;
        }
        out.insert(self.whole(start, tz));
        out.insert(touched);
        out
    }

    /// `of_samples`: die Masken der Läufe, die ab Mitternacht jeden `step` Minuten bis `now`
    /// gestartet sein könnten.
    fn of_samples(&self, midnight: i64, now: i64, step: i64, tz: &str) -> Masks {
        let count = floor_div(now - midnight, step * MINUTE_US) + 1;
        if count <= 0 {
            return Masks::new();
        }
        let total = (count - 1) * step + self.samples;
        let (starts, points) = self.stretches(midnight, MINUTE_US, total, SECOND_US, tz);
        let mut out: Masks = Masks::new();
        let mut minute = 0i64;
        while minute < count * step {
            // Python: `bisect_right(...) - 1`, danach `max(0)`; ohne Unterlauf bei 0.
            let first = starts.partition_point(|v| *v <= minute).saturating_sub(1);
            let last = starts.partition_point(|v| *v < minute + self.samples);
            let mut touched = 0u128;
            for p in points.iter().skip(first).take(last.saturating_sub(first)) {
                touched |= *p;
            }
            out.insert(self.whole(midnight + minute * MINUTE_US, tz));
            out.insert(*points.get(first).unwrap_or(&0));
            out.insert(touched);
            minute += step;
        }
        out
    }

    /// `of_past`: die Masken jedes Laufs, der seit einem Moment und vor `now` gestartet sein
    /// könnte – jeder Beginn zählt (ganzer Lauf und nur der Beginn), nicht nur Messpunkte.
    fn of_past(&self, midnight: i64, now: i64, tz: &str) -> Masks {
        let count = now - midnight;
        if count <= 0 {
            return Masks::new();
        }
        let (_, masks) = self.stretches(midnight, 1, count, self.run_us, tz);
        let mut out: Masks = masks.into_iter().collect();
        for m in self.stretches(midnight, 1, count, SECOND_US, tz).1 {
            out.insert(m);
        }
        out
    }
}

pub fn safe_choices(num_orders: i64, known: &[Masks], unknown: i64, possible: &Masks) -> Vec<bool> {
    let size = 1usize << num_orders;
    let unknown = unknown.min(num_orders);
    let mut spare = vec![0i64; size];
    for (orders, slot) in spare.iter_mut().enumerate() {
        let mut options: Vec<u128> = known.iter().map(|m| union_within(m, orders as u128)).collect();
        for _ in 0..unknown.max(0) {
            options.push(union_within(possible, orders as u128));
        }
        *slot = orders.count_ones() as i64 - matching(&options, num_orders as usize);
    }
    for order in 0..num_orders as usize {
        for orders in 0..size {
            if (orders >> order) & 1 == 0 {
                spare[orders] = spare[orders].min(spare[orders | (1 << order)]);
            }
        }
    }
    (0..size).map(|c| c.count_ones() as i64 <= spare[c]).collect()
}

pub fn touched_orders(known: &[Masks], unknown: i64, possible: &Masks) -> u128 {
    let mut touched = 0;
    for masks in known.iter().chain(if unknown != 0 { Some(possible) } else { None }) {
        for m in masks {
            touched |= m;
        }
    }
    touched
}

fn union_within(masks: &Masks, orders: u128) -> u128 {
    masks.iter().filter(|m| *m & !orders == 0).fold(0, |u, m| u | m)
}

fn matching(options: &[u128], num_orders: usize) -> i64 {
    let mut taken = vec![-1i64; num_orders];
    fn place(run: usize, mut seen: u128, options: &[u128], taken: &mut Vec<i64>) -> (bool, u128) {
        let mut free = options[run] & !seen;
        while free != 0 {
            let order = free.trailing_zeros() as usize;
            seen |= 1 << order;
            let mut placed = taken[order] < 0;
            if !placed {
                let (p, s) = place(taken[order] as usize, seen, options, taken);
                placed = p;
                seen = s;
            }
            if placed {
                taken[order] = run as i64;
                return (true, seen);
            }
            free = options[run] & !seen;
        }
        (false, seen)
    }
    (0..options.len()).filter(|r| options[*r] != 0).map(|r| place(r, 0, options, &mut taken).0 as i64).sum()
}

/// `run_ends`: Ende der gemeldeten Läufe (Zeitstempel je Start), falls bekannt.
pub fn run_ends(reports: &[(f64, f64)], finished: &[f64], duration: f64) -> Vec<(f64, f64)> {
    let report_of = |start: f64| reports.iter().find(|(s, _)| *s == start).map(|(_, r)| *r).unwrap_or(f64::NAN);
    let mut stops: Vec<(f64, f64)> = Vec::new();
    for &(start, report) in reports {
        let later: Vec<f64> = finished.iter().copied().filter(|m| *m > report && *m >= start).collect();
        if !later.is_empty() {
            stops.push((start, later.iter().copied().fold(f64::INFINITY, f64::min)));
        }
    }
    let stop_of = |s: f64| stops.iter().find(|(x, _)| *x == s).map(|(_, v)| *v);
    let overlap = |before: f64, start: f64| -> bool {
        let stop = stop_of(before).unwrap_or(f64::INFINITY);
        stop > start && (before + duration > start || report_of(start) >= stop)
    };
    let mut sorted: Vec<f64> = reports.iter().map(|(s, _)| *s).collect();
    sorted.sort_by(f64::total_cmp);
    let mut groups: Vec<Vec<f64>> = Vec::new();
    for start in sorted {
        if let Some(last) = groups.last_mut()
            && last.iter().any(|b| overlap(*b, start))
        {
            last.push(start);
        } else {
            groups.push(vec![start]);
        }
    }
    let mut ends: Vec<(f64, f64)> = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        let following = groups.get(index + 1).map_or(f64::INFINITY, |g| g[0]);
        let mut end = if group.len() == 1 {
            stop_of(group[0]).unwrap_or(f64::INFINITY)
        } else {
            let unknown = if following < f64::INFINITY { following } else { 0.0 };
            group.iter().map(|s| (s + duration).max(stop_of(*s).unwrap_or(unknown))).fold(f64::NEG_INFINITY, f64::max)
        };
        end = end.min(following);
        if end < f64::INFINITY {
            for s in group {
                ends.push((*s, end));
            }
        }
    }
    ends
}

/// `count_of_day`: (Anzahl, Grund).
pub fn count_of_day(values: &[f64], num_cycles: i64) -> (Option<i64>, Option<&'static str>) {
    let mut reason = None;
    for &count in values.iter().rev() {
        if count.is_finite() && count >= 0.0 && count.trunc() == count {
            if count > num_cycles as f64 {
                return (Some(num_cycles), Some(reason.unwrap_or("above the configured cycles")));
            }
            return (Some(count as i64), reason);
        }
        reason = Some("invalid");
    }
    if values.is_empty() { (Some(0), None) } else { (None, reason) }
}

// ── `appliancescheduling.py` ────────────────────────────────────────────────────────────────────

/// `resample_power_to_slot_energy`
pub fn resample_power_to_slot_energy(power_w: &[f64], input: f64, slot: f64) -> R<Vec<f64>> {
    if !input.is_finite() || input <= 0.0 {
        return invalid("Input interval must be finite and positive.");
    }
    if !slot.is_finite() || slot <= 0.0 {
        return invalid("Slot interval must be finite and positive.");
    }
    if power_w.is_empty() || power_w.iter().any(|p| !p.is_finite() || *p < 0.0) {
        return invalid("Power profile must contain finite non-negative values.");
    }
    let total = power_w.len() as f64 * input;
    let n = (total / slot - 1e-9).ceil() as i64;
    let mut out = vec![0.0; n.max(0) as usize];
    for (i, &power) in power_w.iter().enumerate() {
        if power == 0.0 {
            continue;
        }
        let seg_start = i as f64 * input;
        let seg_end = seg_start + input;
        let first = (seg_start / slot).floor() as i64;
        let last = ((seg_end - 1e-9) / slot).floor() as i64;
        for j in first..=last {
            let slot_start = j as f64 * slot;
            let slot_end = slot_start + slot;
            let overlap = seg_end.min(slot_end) - seg_start.max(slot_start);
            if overlap > 0.0 {
                out[j as usize] += power * overlap / 3600.0;
            }
        }
    }
    Ok(out)
}

/// `ApplianceTimes`
#[derive(Debug, Clone)]
pub struct ApplianceTimes {
    pub settings: ApplianceSettings,
    pub slot_seconds: f64,
    pub slot_duration_h: f64,
    pub total_slots: i64,
    pub daily: bool,
    pub earliest_start: Option<f64>,
    pub deadline: Option<f64>,
    pub strict_deadline: bool,
    pub deadline_relaxed: bool,
    pub num_cycles: i64,
    pub min_cycle_gap_h: f64,
    pub completed_cycles: i64,
    pub run_started: Option<f64>,
    pub run_energy_wh: Vec<f64>,
    pub run_slots: i64,
    pub run_power_w: Vec<f64>,
    pub run_power_interval_seconds: f64,
    pub run_duration_seconds: f64,
    pub pinned_load: Vec<f64>,
    pub pinned_end_slot: i64,
    pub pinned_start: Option<f64>,
    pub pinned_end: Option<f64>,
    pub pinned_run_date: Option<String>,
    pub reported_starts: Vec<f64>,
    pub reported_ends: Vec<(f64, f64)>,
    pub none_completed_until: Option<f64>,
    pub planning_time: Option<f64>,
}

impl ApplianceTimes {
    pub fn new(
        settings: &ApplianceSettings,
        slot_duration_h: f64,
        total_slots: i64,
        completed_cycles: i64,
        run_started: Option<f64>,
        ignore_deadline: bool,
        ignore_gap: bool,
    ) -> R<Self> {
        if !slot_duration_h.is_finite() || slot_duration_h <= 0.0 {
            return invalid("Slot duration must be finite and positive.");
        }
        let num_cycles = settings.num_cycles;
        if completed_cycles > num_cycles {
            return invalid("completed_cycles must not exceed num_cycles.");
        }
        let slot_seconds = slot_duration_h * 3600.0;
        // `_build_run_profile`
        let (power, input) = match &settings.load_profile_power_w {
            Some(p) => (p.clone(), settings.load_profile_interval_seconds.unwrap_or(slot_seconds)),
            None => {
                let (Some(d), Some(c)) = (settings.duration_h, settings.consumption_wh) else {
                    return invalid("Flat appliance load requires duration and consumption.");
                };
                (vec![c / d], d * 3600.0)
            }
        };
        let run_energy_wh = resample_power_to_slot_energy(&power, input, slot_seconds)?;
        Ok(ApplianceTimes {
            settings: settings.clone(),
            slot_seconds,
            slot_duration_h,
            total_slots,
            daily: settings.daily,
            earliest_start: settings.earliest_start,
            deadline: if ignore_deadline { None } else { settings.deadline },
            strict_deadline: settings.strict_deadline,
            deadline_relaxed: false,
            num_cycles,
            min_cycle_gap_h: if ignore_gap { 0.0 } else { settings.min_cycle_gap_h },
            completed_cycles,
            run_started,
            run_slots: run_energy_wh.len() as i64,
            run_energy_wh,
            run_duration_seconds: power.len() as f64 * input,
            run_power_w: power,
            run_power_interval_seconds: input,
            pinned_load: vec![0.0; total_slots.max(0) as usize],
            pinned_end_slot: 0,
            pinned_start: None,
            pinned_end: None,
            pinned_run_date: None,
            reported_starts: Vec::new(),
            reported_ends: Vec::new(),
            none_completed_until: None,
            planning_time: None,
        })
    }

    /// Die Zeitfenster eines Zyklus (Fenster ohne `value` zählen nicht).
    /// `_cycle_windows`: Fenster eines Zyklus nach seiner Stelle, siehe [`cycle_windows_at`].
    fn cycle_windows(&self, cycle: i64) -> Vec<TimeWindow> {
        cycle_windows_at(&self.settings, cycle)
    }

    /// `order_mask`: die Zyklen, deren Fenster den Lauf enthalten (ganzer Lauf) oder nur seinen
    /// Beginn (1 s), als Bitsatz.
    fn order_mask(&self, start: f64, whole_run: bool, clock: &Clock) -> u128 {
        let seconds = if whole_run { self.run_duration_seconds } else { 1.0 };
        if let Some(ws) = &self.settings.time_windows
            && !windows_allow_run(ws, start, seconds, false, &clock.tz)
        {
            return 0;
        }
        let mut mask = 0u128;
        for cycle in 0..self.num_cycles {
            let windows = self.cycle_windows(cycle);
            if windows.is_empty() || windows_allow_run(&windows, start, seconds, true, &clock.tz) {
                mask |= 1u128 << cycle as u32;
            }
        }
        mask
    }

    /// `order_masks`: die Aufträge, die ein Lauf bedient haben kann – per ganzem Lauf, per Beginn
    /// oder per beliebigem Teil (Messungen können um Sekunden versetzt sein).
    fn order_masks(&self, start: f64, clock: &Clock) -> Masks {
        let mut touched = 0u128;
        let mut offset = 0.0;
        while offset < self.run_duration_seconds {
            touched |= self.order_mask(start + offset, false, clock);
            offset += 60.0;
        }
        let mut out: Masks = [self.order_mask(start, true, clock)].into_iter().collect();
        out.insert(self.order_mask(start, false, clock));
        out.insert(touched);
        out
    }

    /// `open_orders` ohne Zeitfenster: jede Maske eines Laufs ist „alle Zyklen“.
    pub fn open_orders(&self, now: f64, clock: &Clock) -> (Vec<Masks>, i64, Masks, i64) {
        let day = clock.date(now);
        let midnight = clock.midnight(now);
        let once = !self.daily;
        let mut starts: Vec<f64> = Vec::new();
        let push = |s: f64, starts: &mut Vec<f64>| {
            if !starts.contains(&s) {
                starts.push(s);
            }
        };
        for &start in &self.reported_starts {
            if clock.date(start) == day || (once && self.reached(start, midnight)) {
                push(start, &mut starts);
            }
        }
        let running = self.run_in_progress() && (once || self.pinned_run_date.as_deref() == Some(day.as_str()));
        if running && let Some(p) = self.pinned_start {
            push(p, &mut starts);
        }
        let mut unknown = 0.max(self.completed_cycles + running as i64 - starts.len() as i64);
        let run_seconds = self.run_duration_seconds;
        let step = self.slot_seconds.min(900.0);
        let mut possible: Masks = [0].into();
        let fast = (0.0 < run_seconds && run_seconds < 86_400.0) || (run_seconds > 0.0 && step % 60.0 == 0.0);
        // `OrderMasks`: die Masken der gemeldeten Starts und der möglichen Starts zwischen zwei Zeitpunkten.
        let om: Option<OrderMasks> = fast.then(|| OrderMasks::new(&self.settings, run_seconds));
        let mut known: Vec<Masks> = match &om {
            Some(om) => starts.iter().map(|s| om.of_run(us(*s), &clock.tz)).collect(),
            None => starts.iter().map(|s| self.order_masks(*s, clock)).collect(),
        };
        let left = self.num_cycles - starts.len() as i64 - unknown;
        // Masken der Starts zwischen `first` und `last` (`_masks_of_starts`, mit Zeitfenstern).
        let masks_of_starts = |first: f64, last: f64| -> Masks {
            match &om {
                Some(om) if run_seconds < 86_400.0 => om.of_past(us(first), us(last), &clock.tz),
                Some(om) => om.of_samples(us(first), us(last), (step / 60.0).round() as i64, &clock.tz),
                None => {
                    let mut m = Masks::new();
                    let mut moment = first;
                    while moment <= last {
                        m.extend(self.order_masks(moment, clock));
                        moment += step;
                    }
                    m
                }
            }
        };
        if unknown != 0 && (left > 0 || (fast && run_seconds < 86_400.0)) {
            possible.extend(masks_of_starts(midnight, now));
            if once && !self.none_before(midnight) {
                let mut back = run_seconds;
                if run_seconds >= 86_400.0 {
                    back = (back / step).floor() * step;
                }
                let before = masks_of_starts(midnight - back, midnight);
                if !before.is_subset(&possible) {
                    known.push(possible.union(&before).copied().collect());
                    unknown -= 1;
                }
            }
        }
        (known, unknown, possible, left)
    }

    fn none_before(&self, midnight: f64) -> bool {
        let latest_end = midnight + STALE_RUN_FACTOR * self.run_duration_seconds;
        self.none_completed_until.is_some_and(|n| n >= latest_end)
    }

    fn reached(&self, start: f64, moment: f64) -> bool {
        let end = self.reported_ends.iter().find(|(s, _)| *s == start).map_or(start + self.run_duration_seconds, |(_, e)| *e);
        end >= moment
    }

    pub fn run_in_progress(&self) -> bool {
        self.pinned_start.is_some()
    }

    /// Abstand der Starts zweier aufeinanderfolgender Läufe (`separation`, EOS d461b80d). Ein Lauf in Slot 0 beginnt
    /// zum Planungszeitpunkt (außerhalb der Anlauf-Toleranz), nicht mit dem Slot, und kann so einen Slot später enden.
    pub fn separation(&self, slot0: f64) -> RunSeparation {
        let slots = self.run_slots + (self.min_cycle_gap_h / self.slot_duration_h).ceil() as i64;
        let mut after_now = slots;
        if self.starts_within_slot(slot0) && !self.within_start_grace(slot0) {
            let end = self.run_end(0, slot0) - slot0;
            let free = end + self.min_cycle_gap_h * 3600.0;
            after_now = slots.max((free / self.slot_seconds - 1e-9).ceil() as i64);
        }
        RunSeparation { slots, after_now }
    }

    /// `_starts_within_slot`: der Planungszeitpunkt, ein möglicher Start, liegt in Slot 0.
    fn starts_within_slot(&self, slot0: f64) -> bool {
        self.planning_time.is_some_and(|n| slot0 < n && n < slot0 + self.slot_seconds)
    }

    /// `pin_run_in_progress`
    pub fn pin_run_in_progress(&mut self, slot0: f64, observation: f64, clock: &Clock) {
        self.planning_time = Some(observation);
        self.pinned_load = vec![0.0; self.total_slots.max(0) as usize];
        self.pinned_end_slot = 0;
        self.pinned_start = None;
        self.pinned_end = None;
        self.pinned_run_date = None;
        let Some(started) = self.run_started else { return };
        if self.total_slots <= 0 {
            return;
        }
        let now = observation;
        let elapsed = now - started;
        if elapsed < 0.0 || elapsed > STALE_RUN_FACTOR * self.run_duration_seconds {
            return;
        }
        let slot_seconds = self.slot_seconds;
        let now_offset = now - slot0;
        let start_offset = started - slot0;
        let end_offset = start_offset + self.run_duration_seconds;
        for (index, &power) in self.run_power_w.iter().enumerate() {
            let mut segment_start = (start_offset + index as f64 * self.run_power_interval_seconds).max(now_offset);
            let segment_end = start_offset + (index + 1) as f64 * self.run_power_interval_seconds;
            while power > 0.0 && segment_start < segment_end {
                let slot = (segment_start / slot_seconds).floor() as i64;
                if slot >= self.total_slots {
                    break;
                }
                let part_end = segment_end.min((slot + 1) as f64 * slot_seconds);
                self.pinned_load[slot as usize] += power * (part_end - segment_start) / 3600.0;
                segment_start = part_end;
            }
        }
        self.pinned_end_slot = self.total_slots.min(1.max((end_offset / slot_seconds - 1e-9).ceil() as i64));
        self.pinned_start = Some(started);
        self.pinned_end = Some((started + self.run_duration_seconds).max(now));
        self.pinned_run_date = Some(clock.date(started));
    }

    pub fn next_cycle_earliest_slot(&self) -> i64 {
        if !self.run_in_progress() {
            return 0;
        }
        self.pinned_end_slot + (self.min_cycle_gap_h / self.slot_duration_h).ceil() as i64
    }

    pub fn completed_cycles_on(&self, first_date: &str) -> i64 {
        let pinned = (self.run_in_progress() && (!self.daily || self.pinned_run_date.as_deref() == Some(first_date))) as i64;
        self.num_cycles.min(self.completed_cycles + pinned)
    }

    fn slot_offset(&self, moment: f64, slot0: f64, round_up: bool) -> i64 {
        let exact = (moment - slot0) / self.slot_seconds;
        if round_up { (exact - 1e-9).ceil() as i64 } else { (exact + 1e-9).floor() as i64 }
    }

    /// `allowed_start_slots`
    #[allow(clippy::too_many_arguments)]
    pub fn allowed_start_slots(
        &mut self,
        slot0: f64,
        earliest_slot: i64,
        horizon_end_slot: i64,
        cycle_index: i64,
        clock: &Clock,
    ) -> Vec<i64> {
        self.deadline_relaxed = false;
        let allowed = self.allowed_inner(slot0, earliest_slot, horizon_end_slot, true, None, cycle_index, clock);
        if !allowed.is_empty() || self.deadline.is_none() || self.strict_deadline {
            return allowed;
        }
        let relaxed = self.allowed_inner(slot0, earliest_slot, horizon_end_slot, false, None, cycle_index, clock);
        if relaxed.is_empty() {
            return relaxed;
        }
        self.deadline_relaxed = true;
        if self.num_cycles == 1 { relaxed[..1].to_vec() } else { relaxed }
    }

    /// `open_start_slots`
    pub fn open_start_slots(&self, slot0: f64, earliest_slot: i64, horizon_end_slot: i64, cycle_index: i64, clock: &Clock) -> Vec<i64> {
        self.allowed_inner(
            slot0,
            earliest_slot,
            horizon_end_slot.min(self.total_slots) - self.run_slots + 1,
            false,
            Some(1),
            cycle_index,
            clock,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn allowed_inner(
        &self,
        slot0: f64,
        earliest_slot: i64,
        horizon_end_slot: i64,
        apply_deadline: bool,
        run_slots: Option<i64>,
        cycle_index: i64,
        clock: &Clock,
    ) -> Vec<i64> {
        let mut duration_seconds = self.run_duration_seconds;
        let run_slots = match run_slots {
            None => self.run_slots,
            Some(r) => {
                duration_seconds = duration_seconds.min(r as f64 * self.slot_seconds);
                r
            }
        };
        if run_slots <= 0 {
            return Vec::new();
        }
        let mut first_start = earliest_slot.max(0);
        let now = self.planning_time;
        if let Some(n) = now.filter(|_| !self.within_start_grace(slot0)) {
            first_start = first_start.max(self.slot_offset(n, slot0, true));
        }
        if let Some(e) = self.earliest_start {
            first_start = first_start.max(self.slot_offset(e, slot0, true));
        }
        let mut last_start = horizon_end_slot.min(self.total_slots) - run_slots;
        if apply_deadline && let Some(d) = self.deadline {
            let latest = d - duration_seconds - slot0;
            last_start = last_start.min((latest / self.slot_seconds + 1e-9).floor() as i64);
        }
        // EOS #1639: Liegt die Planung im Slot 0, darf ein Lauf sofort beginnen; Fenster, frühester Start und
        // Frist gelten ab dem Planungszeitpunkt (die Adapter senden den Plan nur einmal am Ende des Laufs).
        // EOS d461b80d: der Lauf muss ab dem Planungszeitpunkt in den Horizont passen, nicht ab dem Slotbeginn.
        let immediate = now.is_some_and(|n| {
            self.starts_within_slot(slot0)
                && earliest_slot <= 0
                && n - slot0 + duration_seconds <= horizon_end_slot.min(self.total_slots) as f64 * self.slot_seconds + 1e-6
                && self.earliest_start.is_none_or(|e| e <= n)
                && (!apply_deadline || self.deadline.is_none_or(|d| n + self.run_duration_seconds <= d))
        });
        if last_start < first_start && !immediate {
            return Vec::new();
        }
        // `windows_allow`: geteilte Fenster (eine vollständige Enthaltung) UND die Fenster des
        // Zyklus (Union-Merge); auch der sofortige Start muss ins Fenster passen.
        let shared = &self.settings.time_windows;
        let cycle_windows = self.cycle_windows(cycle_index);
        let windows_allow = |start: f64, duration: f64| -> bool {
            (shared.as_ref().is_none_or(|ws| windows_allow_run(ws, start, duration, false, &clock.tz)))
                && (cycle_windows.is_empty() || windows_allow_run(&cycle_windows, start, duration, true, &clock.tz))
        };
        let mut allowed = Vec::new();
        if immediate {
            let n = now.unwrap_or(slot0);
            if windows_allow(n, duration_seconds) {
                allowed.push(0);
            }
        }
        // Slot 0 ist dann schon ab dem Planungszeitpunkt erlaubt (`slot == 0 and allowed`).
        let slot0_done = !allowed.is_empty();
        allowed.extend(
            (first_start..=last_start)
                .filter(|slot| !(*slot == 0 && slot0_done))
                .filter(|slot| windows_allow(slot0 + *slot as f64 * self.slot_seconds, duration_seconds)),
        );
        allowed
    }

    /// `_within_start_grace`: Die Planung liegt in den ersten `START_GRACE_SECONDS` des Slots 0.
    fn within_start_grace(&self, slot0: f64) -> bool {
        self.planning_time.is_some_and(|n| {
            let d = n - slot0;
            (0.0..=START_GRACE_SECONDS.min(self.slot_seconds)).contains(&d)
        })
    }

    /// `run_end_datetime`
    pub fn run_end(&self, start_slot: i64, slot0: f64) -> f64 {
        // Ein Lauf im Slot 0 beginnt zum Planungszeitpunkt, wenn dieser im Slot liegt (EOS #1639).
        if start_slot == 0
            && self.starts_within_slot(slot0)
            && let Some(p) = self.planning_time
        {
            return p + self.run_duration_seconds;
        }
        slot0 + start_slot as f64 * self.slot_seconds + self.run_duration_seconds
    }
}

/// `ApplianceRun`
#[derive(Debug, Clone, PartialEq)]
pub struct ApplianceRun {
    pub cycle: i64,
    pub date: Option<String>,
    pub allowed_starts: Vec<i64>,
    pub deadline_relaxed: bool,
}

/// `RunSeparation` (EOS d461b80d): Slots zwischen den Starts zweier Läufe, der Lauf plus Mindestabstand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunSeparation {
    /// Abstand nach einem Lauf, der mit seinem Slot beginnt.
    pub slots: i64,
    /// Abstand nach einem Lauf in Slot 0, der zum Planungszeitpunkt beginnt und so einen Slot später enden kann.
    pub after_now: i64,
}

impl RunSeparation {
    /// Erster Slot, an dem ein weiterer Lauf nach dem in `start` beginnen darf.
    pub fn next_start(&self, start: i64) -> i64 {
        start + if start == 0 { self.after_now } else { self.slots }
    }
}

/// `AppliancePlanInput`
#[derive(Debug, Clone)]
pub struct AppliancePlanInput {
    pub model: ApplianceTimes,
    pub runs: Vec<ApplianceRun>,
    pub separation: RunSeparation,
    pub missing_runs: i64,
    pub strict_rule: bool,
    pub open_orders: Option<OpenOrders>,
}

fn last_start(run: &ApplianceRun) -> i64 {
    run.allowed_starts.last().copied().unwrap_or(i64::MIN)
}

fn start_order(run: &ApplianceRun) -> (i64, i64, i64) {
    (run.allowed_starts[0], last_start(run), run.cycle)
}

fn sorted_by_start(runs: &[ApplianceRun]) -> Vec<ApplianceRun> {
    let mut v = runs.to_vec();
    v.sort_by_key(start_order);
    v
}

fn fit_in_order(runs: &[ApplianceRun], separation: RunSeparation, mut earliest: i64) -> bool {
    for run in runs {
        let index = run.allowed_starts.partition_point(|s| *s < earliest);
        if index == run.allowed_starts.len() {
            return false;
        }
        earliest = separation.next_start(run.allowed_starts[index]);
    }
    true
}

/// `_fitting_order`
fn fitting_order(runs: &[ApplianceRun], separation: RunSeparation, earliest: i64) -> Vec<ApplianceRun> {
    let ordered = sorted_by_start(runs);
    if fit_in_order(&ordered, separation, earliest) {
        return ordered;
    }
    let alternative: Vec<ApplianceRun> = if ordered.len() == 2 {
        ordered.iter().rev().cloned().collect()
    } else {
        let mut a = ordered.clone();
        a.sort_by_key(last_start);
        a
    };
    if alternative != ordered && fit_in_order(&alternative, separation, earliest) {
        return alternative;
    }
    Vec::new()
}

/// `itertools.combinations` (Reihenfolge wie Python).
fn combinations(n: usize, k: usize) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    if k > n {
        return out;
    }
    let mut idx: Vec<usize> = (0..k).collect();
    loop {
        out.push(idx.clone());
        let mut i = k;
        let mut found = false;
        while i > 0 {
            i -= 1;
            if idx[i] != i + n - k {
                found = true;
                break;
            }
        }
        if !found {
            return out;
        }
        idx[i] += 1;
        for j in i + 1..k {
            idx[j] = idx[j - 1] + 1;
        }
    }
}

fn cycle_bits(runs: &[ApplianceRun]) -> u128 {
    runs.iter().map(|r| 1u128 << r.cycle).sum()
}

/// `_choose_orders`
fn choose_orders(runs: &[ApplianceRun], orders: &OpenOrders, separation: RunSeparation, planned: u128, earliest: i64) -> Vec<ApplianceRun> {
    if orders.safe.is_none() {
        let mut chosen: Vec<ApplianceRun> = Vec::new();
        for run in sorted_by_start(runs) {
            let mut option = chosen.clone();
            option.push(run);
            let choice = planned | cycle_bits(&option);
            if orders.allows(choice) {
                let f = fitting_order(&option, separation, earliest);
                if !f.is_empty() {
                    chosen = f;
                }
            }
        }
        return chosen;
    }
    let top = runs.len().min(orders.left.max(0) as usize);
    for size in (1..=top).rev() {
        let mut best: Option<(Vec<i64>, Vec<ApplianceRun>)> = None;
        for combo in combinations(runs.len(), size) {
            let option: Vec<ApplianceRun> = combo.iter().map(|i| runs[*i].clone()).collect();
            if !orders.allows(planned | cycle_bits(&option)) {
                continue;
            }
            let ordered = fitting_order(&option, separation, earliest);
            if ordered.is_empty() {
                continue;
            }
            let mut key: Vec<i64> = ordered.iter().map(last_start).collect();
            key.sort();
            if best.as_ref().is_none_or(|(k, _)| key < *k) {
                best = Some((key, ordered));
            }
        }
        if let Some((_, o)) = best {
            return o;
        }
    }
    Vec::new()
}

fn may_run_today(planned: &AppliancePlanInput, cycle: i64, first_date: &str) -> bool {
    match &planned.open_orders {
        Some(o) => o.allows(1u128 << cycle),
        None => cycle >= planned.model.completed_cycles_on(first_date),
    }
}

/// `_pin_relaxed_runs`
fn pin_relaxed_runs(runs: &[ApplianceRun], separation: RunSeparation) -> Vec<ApplianceRun> {
    let mut result = Vec::new();
    let mut previous: Option<i64> = None;
    for run in runs {
        let mut starts = run.allowed_starts.clone();
        let usable: Vec<i64> = starts.iter().copied().filter(|s| previous.is_none_or(|p| *s >= separation.next_start(p))).collect();
        if run.deadline_relaxed && !usable.is_empty() {
            starts = vec![usable[0]];
        }
        previous = Some(if usable.is_empty() { starts[0] } else { usable[0] });
        result.push(ApplianceRun {
            cycle: run.cycle,
            date: run.date.clone(),
            allowed_starts: starts,
            deadline_relaxed: run.deadline_relaxed,
        });
    }
    result
}

/// `plan_appliance(..., allow_missing=True)` (der einzige Weg der Anfrage).
pub fn plan_appliance(mut model: ApplianceTimes, slot0: f64, strict: bool, clock: &Clock) -> AppliancePlanInput {
    let earliest_slot = model.next_cycle_earliest_slot();
    let mut allowed_by_cycle = Vec::new();
    let mut relaxed_by_cycle = Vec::new();
    for cycle in 0..model.num_cycles {
        let total = model.total_slots;
        allowed_by_cycle.push(model.allowed_start_slots(slot0, earliest_slot, total, cycle, clock));
        relaxed_by_cycle.push(model.deadline_relaxed);
    }
    // `_plan_open_orders`
    let separation = model.separation(slot0);
    let first_date = clock.date(slot0);
    let once = !model.daily;
    let mut today: Vec<ApplianceRun> = Vec::new();
    let mut by_date: BTreeMap<String, Vec<ApplianceRun>> = BTreeMap::new();
    for (cycle, allowed) in allowed_by_cycle.iter().enumerate() {
        let mut slots: Vec<(String, Vec<i64>)> = Vec::new();
        for &slot in allowed {
            let date = if once { first_date.clone() } else { clock.date(slot0 + slot as f64 * model.slot_seconds) };
            match slots.iter_mut().find(|(d, _)| *d == date) {
                Some((_, v)) => v.push(slot),
                None => slots.push((date, vec![slot])),
            }
        }
        for (date, starts) in slots {
            let run = ApplianceRun {
                cycle: cycle as i64,
                date: if once { None } else { Some(date.clone()) },
                allowed_starts: starts,
                deadline_relaxed: relaxed_by_cycle[cycle],
            };
            if date == first_date { today.push(run) } else { by_date.entry(date).or_default().push(run) }
        }
    }
    let now = model.planning_time.unwrap_or(slot0);
    let (known, unknown, possible, left) = model.open_orders(now, clock);
    let strict = strict || !exact_rule_applies(model.num_cycles);
    let orders = if strict {
        OpenOrders { num_orders: model.num_cycles, left, touched: touched_orders(&known, unknown, &possible), safe: None }
    } else {
        OpenOrders {
            num_orders: model.num_cycles,
            left,
            touched: 0,
            safe: Some(safe_choices(model.num_cycles, &known, unknown, &possible)),
        }
    };
    let chosen = choose_orders(&today, &orders, separation, 0, 0);
    let mut missing = if once || !today.is_empty() { orders.most() - chosen.len() as i64 } else { 0 };
    let mut runs = chosen;
    for later in by_date.values() {
        missing += model.num_cycles - later.len() as i64;
        for run in sorted_by_start(later) {
            let mut option = runs.clone();
            option.push(run);
            let o = fitting_order(&option, separation, 0);
            if o.is_empty() {
                missing += 1;
            } else {
                runs = o;
            }
        }
    }
    let planned = pin_relaxed_runs(&runs, separation);
    model.deadline_relaxed = *relaxed_by_cycle.last().unwrap_or(&false);
    AppliancePlanInput { model, runs: planned, separation, missing_runs: missing, strict_rule: strict, open_orders: Some(orders) }
}

/// `daily_run_has_no_room`
pub fn daily_run_has_no_room(planned: &AppliancePlanInput, slot0: f64, clock: &Clock) -> bool {
    let model = &planned.model;
    if !model.daily {
        return false;
    }
    let first_date = clock.date(slot0);
    // Ein heute geplanter Lauf heißt: die offenen Aufträge sind gewählt, die ausgelassenen zählen als fehlende Läufe.
    let planned_today = planned.runs.iter().any(|r| r.date.as_deref() == Some(first_date.as_str()));
    for cycle in 0..model.num_cycles {
        for slot in model.open_start_slots(slot0, model.next_cycle_earliest_slot(), model.total_slots, cycle, clock) {
            let date = clock.date(slot0 + slot as f64 * model.slot_seconds);
            if date == first_date {
                if !planned_today && may_run_today(planned, cycle, &first_date) {
                    return true;
                }
            } else if planned.runs.is_empty() {
                return true;
            }
        }
    }
    false
}

/// Startslots eines Zyklus an einem Tag.
fn slots_of(cycle_slots: &[(i64, Vec<i64>)], cycle: i64) -> &[i64] {
    cycle_slots.iter().find(|(x, _)| *x == cycle).map_or(&[], |(_, v)| v.as_slice())
}

/// `estimate_daily_load`
pub fn estimate_daily_load(
    inputs: &[AppliancePlanInput],
    slot0: f64,
    start_slot: i64,
    end_slot: i64,
    skip_planned_days: bool,
    clock: &Clock,
) -> R<Vec<f64>> {
    let mut estimate = vec![0.0; (end_slot - start_slot).max(0) as usize];
    if start_slot >= end_slot {
        return Ok(estimate);
    }
    let first_date = clock.date(slot0);
    for item in inputs {
        let appliance = &item.model;
        if !appliance.daily {
            continue;
        }
        let mut probe =
            ApplianceTimes::new(&appliance.settings, appliance.slot_duration_h, end_slot, appliance.completed_cycles, None, true, false)?;
        // Tage in Python-Einfügereihenfolge (Zyklen aufsteigend, Slots aufsteigend).
        let mut by_date: Vec<(String, Vec<(i64, Vec<i64>)>)> = Vec::new();
        for cycle in 0..appliance.num_cycles {
            for slot in probe.allowed_start_slots(slot0, start_slot, end_slot, cycle, clock) {
                let date = clock.date(slot0 + slot as f64 * appliance.slot_seconds);
                if date == first_date && !may_run_today(item, cycle, &first_date) {
                    continue;
                }
                let i = match by_date.iter().position(|(d, _)| *d == date) {
                    Some(i) => i,
                    None => {
                        by_date.push((date, Vec::new()));
                        by_date.len() - 1
                    }
                };
                let day = &mut by_date[i].1;
                match day.iter_mut().find(|(c, _)| *c == cycle) {
                    Some((_, v)) => v.push(slot),
                    None => day.push((cycle, vec![slot])),
                }
            }
        }
        let mut after_planned: Vec<(Option<String>, i64)> = Vec::new();
        if skip_planned_days {
            for (date, cycles) in by_date.iter_mut() {
                cycles.retain(|(c, _)| !item.runs.iter().any(|r| r.date.as_deref() == Some(date.as_str()) && r.cycle == *c));
            }
            let mut earliest = 0;
            for run in &item.runs {
                let start = run.allowed_starts.iter().copied().find(|s| *s >= earliest);
                earliest = item.separation.next_start(start.unwrap_or(run.allowed_starts[0]));
                match after_planned.iter_mut().find(|(d, _)| *d == run.date) {
                    Some((_, v)) => *v = (*v).max(earliest),
                    None => after_planned.push((run.date.clone(), 0.max(earliest))),
                }
            }
        }
        let separation = item.separation;
        let first_start = start_slot.max(appliance.next_cycle_earliest_slot());
        for (date, cycle_slots) in &by_date {
            let after = after_planned.iter().find(|(d, _)| d.as_deref() == Some(date.as_str())).map_or(0, |(_, v)| *v);
            let mut earliest = first_start.max(after);
            let mut order: Vec<i64> = cycle_slots.iter().map(|(c, _)| *c).collect();
            order.sort_by_key(|c| slots_of(cycle_slots, *c).first().copied().unwrap_or(i64::MAX));
            if *date == first_date
                && let Some(open_orders) = &item.open_orders
            {
                let possible: Vec<ApplianceRun> = cycle_slots
                    .iter()
                    .filter_map(|(cycle, slots)| {
                        let free: Vec<i64> = slots.iter().copied().filter(|s| *s >= earliest).collect();
                        (!free.is_empty()).then(|| ApplianceRun {
                            cycle: *cycle,
                            date: Some(date.clone()),
                            allowed_starts: free,
                            deadline_relaxed: false,
                        })
                    })
                    .collect();
                let planned: u128 = item.runs.iter().filter(|r| r.date.as_deref() == Some(date.as_str())).map(|r| 1u128 << r.cycle).sum();
                let chosen = choose_orders(&possible, open_orders, separation, if skip_planned_days { planned } else { 0 }, earliest);
                order = chosen.iter().map(|r| r.cycle).collect();
            } else if cycle_slots.len() > 1 {
                let candidates: Vec<ApplianceRun> = order
                    .iter()
                    .map(|c| ApplianceRun {
                        cycle: *c,
                        date: Some(date.clone()),
                        allowed_starts: slots_of(cycle_slots, *c).to_vec(),
                        deadline_relaxed: false,
                    })
                    .collect();
                let fitting = fitting_order(&candidates, separation, earliest);
                if !fitting.is_empty() {
                    order = fitting.iter().map(|r| r.cycle).collect();
                }
            }
            for cycle in order {
                let slots = slots_of(cycle_slots, cycle);
                let Some(&start) = slots.iter().find(|s| **s >= earliest) else { continue };
                let run_end = (start + appliance.run_slots).min(end_slot);
                for k in start..run_end {
                    estimate[(k - start_slot) as usize] += appliance.run_energy_wh[(k - start) as usize];
                }
                earliest = separation.next_start(start);
            }
        }
    }
    Ok(estimate)
}

// ── Messwerte und `DeviceResolver._appliance` ───────────────────────────────────────────────────

/// Messreihe eines Schlüssels: (Zeitstempel s, Wert), in Einfügereihenfolge der Ablage (nach Zeit sortiert).
pub type Series = Vec<(f64, f64)>;

/// `_run_started`
pub fn run_started(series: &Series, observation: f64) -> Option<f64> {
    let lo = observation - RUN_STARTED_LOOKBACK_HOURS * 3600.0;
    let hi = observation + 1.0;
    let mut reports: Vec<(f64, f64)> = series.iter().copied().filter(|(t, _)| *t >= lo && *t < hi).collect();
    let key = |v: f64| if v.is_nan() { f64::NEG_INFINITY } else { v };
    // `sorted(..., reverse=True)` ist stabil: gleiche Schlüssel behalten ihre Reihenfolge.
    reports.sort_by(|a, b| key(b.1).total_cmp(&key(a.1)));
    let latest = reports.iter().filter(|(t, _)| *t <= observation).fold(None::<(f64, f64)>, |best, r| match best {
        Some(b) if b.0 >= r.0 => Some(b),
        _ => Some(*r),
    })?;
    let mut seconds = latest.1;
    if seconds == 0.0 {
        return None;
    }
    let stopped = reports.iter().filter(|(t, v)| *v == 0.0 && *t <= observation).map(|(t, _)| *t).fold(f64::NEG_INFINITY, f64::max);
    if seconds.is_finite() && 0.0 < seconds && seconds <= observation {
        seconds = reports
            .iter()
            .filter(|(t, s)| stopped <= *t && *t <= observation && 0.0 < *s && *s <= observation)
            .map(|(_, s)| *s)
            .fold(f64::NEG_INFINITY, f64::max);
    }
    if !seconds.is_finite() || seconds < 0.0 || seconds > observation {
        return None;
    }
    Some(seconds)
}

/// `_run_starts`: (Starts in Reihenfolge, letzte Meldung je Start, Meldungen „fertig“).
pub fn run_starts(series: &Series, observation: f64) -> (Vec<f64>, Vec<(f64, f64)>, Vec<f64>) {
    let lo = observation - RUN_STARTED_LOOKBACK_HOURS * 3600.0;
    let hi = observation + 1.0;
    let mut starts: Vec<f64> = Vec::new();
    let mut reports: Vec<(f64, f64)> = Vec::new();
    let mut finished = Vec::new();
    for &(report, seconds) in series.iter().filter(|(t, _)| *t >= lo && *t < hi) {
        if report > observation {
            continue;
        }
        if seconds.is_finite() && 0.0 < seconds && seconds <= observation {
            if !starts.contains(&seconds) {
                starts.push(seconds);
            }
            match reports.iter_mut().find(|(s, _)| *s == seconds) {
                Some((_, r)) => *r = r.max(report),
                None => reports.push((seconds, report)),
            }
        } else if seconds == 0.0 {
            finished.push(report);
        }
    }
    (starts, reports, finished)
}

/// `_completed_cycles`: (Anzahl, Grund, bis wann alle Meldungen 0 waren).
pub fn completed_cycles(
    series: &Series,
    observation: f64,
    num_cycles: i64,
    clock: &Clock,
) -> (Option<i64>, Option<&'static str>, Option<f64>) {
    let lo = clock.midnight(observation);
    let hi = observation + 1.0;
    let mut reports: Vec<(f64, f64)> = series.iter().copied().filter(|(t, _)| *t >= lo && *t < hi && *t <= observation).collect();
    reports.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut none_until = None;
    for (moment, v) in &reports {
        if *v != 0.0 {
            break;
        }
        none_until = Some(*moment);
    }
    let values: Vec<f64> = reports.iter().map(|(_, v)| *v).collect();
    let (count, reason) = count_of_day(&values, num_cycles);
    (count, reason, none_until)
}

/// Ergebnis für ein Gerät.
pub struct Planned {
    pub input: AppliancePlanInput,
}

/// `DeviceResolver._appliance`. `None` = Gerät bleibt draußen.
pub fn resolve_appliance(
    settings: &ApplianceSettings,
    run_series: &Series,
    cycle_series: &Series,
    slot0: f64,
    observation: f64,
    slot_duration_h: f64,
    control_slots: i64,
    many_appliances: bool,
    clock: &Clock,
    warnings: &mut Vec<Value>,
) -> R<Option<AppliancePlanInput>> {
    let started = run_started(run_series, observation);
    let (starts, reports, finished) = run_starts(run_series, observation);
    let num_cycles = settings.num_cycles;
    let (count, invalid_reason, none_until) = completed_cycles(cycle_series, observation, num_cycles, clock);
    let completed = count.unwrap_or(num_cycles);
    let plan = |ignore_deadline: bool, ignore_gap: bool| -> R<AppliancePlanInput> {
        let mut times = ApplianceTimes::new(settings, slot_duration_h, control_slots, completed, started, ignore_deadline, ignore_gap)?;
        times.reported_starts = starts.clone();
        times.reported_ends = run_ends(&reports, &finished, times.run_duration_seconds);
        times.none_completed_until = none_until;
        times.pin_run_in_progress(slot0, observation, clock);
        Ok(plan_appliance(times, slot0, many_appliances, clock))
    };
    let complete = |p: &AppliancePlanInput| p.missing_runs == 0 && !daily_run_has_no_room(p, slot0, clock);
    let planned = plan(false, false)?;
    let name = &settings.device_id;
    let warn = |code: &str, message: String, warnings: &mut Vec<Value>| {
        warnings.push(serde_json::json!({"code": code, "message": message, "devices": [name]}));
    };
    if let Some(reason) = invalid_reason {
        let used = if let Some(c) = count {
            format!("{c} completed cycles are assumed")
        } else if planned.model.run_in_progress() {
            "only its run in progress is planned".to_string()
        } else {
            "it is left out of the plan".to_string()
        };
        warn(
            APPLIANCE_COUNT_INVALID,
            format!(
                "The count of completed cycles of home appliance {name} is {reason}; {used}. See devices/home_appliances/{name}/cycles_completed_measurement_key."
            ),
            warnings,
        );
    }
    if count.is_none() {
        if !planned.model.run_in_progress() {
            return Ok(None);
        }
        return Ok(Some(AppliancePlanInput {
            runs: Vec::new(),
            missing_runs: 0,
            open_orders: Some(OpenOrders { num_orders: num_cycles, left: 0, touched: 0, safe: None }),
            ..planned
        }));
    }
    if planned.strict_rule {
        warn(
            APPLIANCE_RULE_STRICT,
            format!(
                "Home appliance {name} is planned with the strict rule, as it has more than {MAX_EXACT_CYCLES} cycles per day or there are more than {MAX_EXACT_APPLIANCES} appliances: an order that an earlier run may have served is left out. See devices/home_appliances/{name}."
            ),
            warnings,
        );
    }
    if complete(&planned) {
        return Ok(Some(planned));
    }
    let mut causes = Vec::new();
    if settings.deadline.is_some() && complete(&plan(true, false)?) {
        causes.push("/deadline_datetime");
    }
    if settings.min_cycle_gap_h > 0.0 && complete(&plan(false, true)?) {
        causes.push("/min_cycle_gap_h");
    }
    let path = format!("devices/home_appliances/{name}{}", if causes.len() == 1 { causes[0] } else { "" });
    let limits = "its windows, the deadline, the horizon and the minimum gap";
    let runs = planned.runs.len() as i64;
    let mut code = APPLIANCE_CYCLES_REDUCED;
    let mut keep = true;
    let message = if runs > 0 && planned.missing_runs == 0 {
        // Nur die Läufe späterer Tage sind geplant: das Fenster von heute ist offen, aber zu kurz (EOS #1639).
        format!("No run of home appliance {name} is planned today: no run fits {limits}. Its runs on the next days are planned.")
    } else if runs > 0 {
        format!(
            "Only {runs} of {} cycles of home appliance {name} are planned: the others do not fit {limits}.",
            runs + planned.missing_runs
        )
    } else if planned.model.run_in_progress() {
        format!("Only the run in progress of home appliance {name} is planned: no further run fits {limits}.")
    } else if completed != 0 && planned.missing_runs != 0 {
        format!("No further run of home appliance {name} is planned after its completed cycles: no run fits {limits}.")
    } else if planned.missing_runs != 0 {
        code = APPLIANCE_NOT_PLANNED;
        keep = false;
        format!("Home appliance {name} is left out of the plan: no valid start within {limits}.")
    } else {
        code = APPLIANCE_NOT_PLANNED;
        format!("No run of home appliance {name} is planned: no run fits {limits}.")
    };
    warn(code, format!("{message} See {path}."), warnings);
    Ok(if keep { Some(planned) } else { None })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn combinations_like_python() {
        assert_eq!(combinations(4, 2), vec![vec![0, 1], vec![0, 2], vec![0, 3], vec![1, 2], vec![1, 3], vec![2, 3]]);
        assert_eq!(combinations(3, 3), vec![vec![0, 1, 2]]);
        assert_eq!(combinations(3, 1), vec![vec![0], vec![1], vec![2]]);
        assert!(combinations(2, 3).is_empty());
    }

    #[test]
    fn count_of_day_like_python() {
        assert_eq!(count_of_day(&[], 2), (Some(0), None));
        assert_eq!(count_of_day(&[1.0, 2.5], 2), (Some(1), Some("invalid")));
        assert_eq!(count_of_day(&[2.5], 2), (None, Some("invalid")));
        assert_eq!(count_of_day(&[3.0], 2), (Some(2), Some("above the configured cycles")));
        assert_eq!(count_of_day(&[f64::NAN, 1.0], 1), (Some(1), None));
    }

    #[test]
    fn resample_like_python() {
        // 2 h zu 1500 W auf 15-min-Slots: 8 × 187,5 Wh
        assert_eq!(resample_power_to_slot_energy(&[750.0], 7200.0, 900.0), Ok(vec![187.5; 8]));
        assert_eq!(resample_power_to_slot_energy(&[2000.0, 0.0, 100.0], 1800.0, 3600.0), Ok(vec![1000.0, 50.0]));
    }

    // --- EOS #1639 (v0.4.0): Start eines Laufs zum Planungszeitpunkt. Erwartungen aus tests/test_applianceruns.py
    // (`TestStartAtThePlanning`, `TestRunInProgress`) und tests/test_appliancereports.py; die Python-Tests laufen auf
    // v0.4.0 (e4bf422b) grün (27 Fälle, selbst ausgeführt).

    const BERLIN: &str = "Europe/Berlin";

    fn at(text: &str) -> f64 {
        crate::jsdate::date_parse(text).expect("Zeitpunkt") as f64 / 1000.0
    }

    fn model(slots: i64, slot_h: f64, settings: Value) -> ApplianceTimes {
        let mut dev = json!({"device_id": "washer"});
        dev.as_object_mut().unwrap().extend(settings.as_object().unwrap().clone());
        let parsed = ApplianceSettings::parse(&dev, &|v| match v {
            Some(Value::String(t)) => Ok(Some(at(t))),
            _ => Ok(None),
        })
        .expect("Einstellungen");
        ApplianceTimes::new(&parsed, slot_h, slots, 0, None, false, false).expect("Gerät")
    }

    fn cycle_windows(windows: &[(&str, &str, i64)]) -> Value {
        json!({"windows": windows.iter().map(|(s, d, v)| json!({"start_time": s, "duration": d, "value": v})).collect::<Vec<_>>()})
    }

    /// Ein Heizstab: 6000 Wh in 2 h, ein Tageszyklus ab 00:00 für 5 Stunden, 48 Stundenslots ab dem 10.12.2026.
    fn heater(hour: u32, seconds: u32, extra: Value) -> (AppliancePlanInput, f64, Clock) {
        let clock = Clock { tz: BERLIN.into() };
        let mut settings = json!({"consumption_wh": 6000, "duration_h": 2, "schedule_mode": "DAILY",
            "deadline_policy": "BEST_EFFORT", "cycle_time_windows": cycle_windows(&[("00:00", "5 hours", 0)])});
        settings.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let slot0 = at(&format!("2026-12-10T{hour:02}:00:00+01:00"));
        let mut times = model(48, 1.0, settings);
        times.pin_run_in_progress(slot0, slot0 + f64::from(seconds), &clock);
        (plan_appliance(times, slot0, false, &clock), slot0, clock)
    }

    /// `OrderMasks::whole` sucht die Öffnungen am Ortstag des Laufbeginns (Mikrosekunden → Millisekunden), nicht im
    /// Januar 1970 (Befund e00a5621b P1).
    #[test]
    fn auftragsmaske_des_ganzen_laufs_nutzt_den_tag_des_beginns() {
        let dev = json!({"device_id": "washer", "consumption_wh": 1000, "duration_h": 2,
                         "time_windows": {"windows": [{"start_time": "06:00", "duration": "6 hours"}]}});
        let parsed = ApplianceSettings::parse(&dev, &|_| Ok(None)).expect("Einstellungen");
        let masks = OrderMasks::new(&parsed, 7200.0);
        let at_us = |t: &str| (at(t) * 1_000_000.0) as i64;
        assert_eq!(masks.whole(at_us("2026-12-10T08:00:00+01:00"), BERLIN), 1, "im Fenster");
        assert_eq!(masks.whole(at_us("2026-12-10T13:00:00+01:00"), BERLIN), 0, "außerhalb des Fensters");
    }

    fn starts(p: &AppliancePlanInput) -> Vec<(Option<String>, Vec<i64>)> {
        p.runs.iter().map(|r| (r.date.clone(), r.allowed_starts.clone())).collect()
    }

    #[test]
    fn heute_darf_der_lauf_zur_planung_starten() {
        for (hour, today) in [(0, vec![0, 1, 2, 3]), (1, vec![0, 1, 2]), (2, vec![0, 1]), (3, vec![0])] {
            let (p, slot0, clock) = heater(hour, 30, json!({}));
            let runs = starts(&p);
            assert_eq!(runs[0], (Some("2026-12-10".into()), today), "Stunde {hour}");
            assert_eq!(runs[1].0.as_deref(), Some("2026-12-11"));
            assert!(!daily_run_has_no_room(&p, slot0, &clock), "Stunde {hour}");
            assert_eq!(p.model.run_end(0, slot0), slot0 + 7200.0 + 30.0, "Stunde {hour}");
        }
    }

    #[test]
    fn planung_auf_der_slotgrenze_braucht_keine_verschiebung() {
        let (p, slot0, _) = heater(1, 0, json!({}));
        assert_eq!(p.runs[0].allowed_starts, vec![0, 1, 2]);
        assert_eq!(p.model.run_end(0, slot0), slot0 + 7200.0);
    }

    #[test]
    fn nach_der_toleranz_muss_der_start_ab_der_planung_passen() {
        // Ab 03:02:01 endet der Lauf nach dem Fenster um 05:00.
        for (seconds, today) in [(120, true), (121, false), (300, false)] {
            let (p, slot0, clock) = heater(3, seconds, json!({}));
            assert_eq!(p.runs[0].date.as_deref() == Some(clock.date(slot0).as_str()), today, "{seconds} s");
        }
        let (p, slot0, _) = heater(1, 300, json!({}));
        assert_eq!(p.runs[0].allowed_starts, vec![0, 1, 2]);
        assert_eq!(p.model.run_end(0, slot0), slot0 + 7200.0 + 300.0);
    }

    #[test]
    fn kein_platz_heute_wird_trotz_morgigem_lauf_bemerkt() {
        for (hour, extra) in [(3, json!({})), (9, json!({"cycle_time_windows": cycle_windows(&[("09:00", "2 hours", 0)])}))] {
            let (p, slot0, clock) = heater(hour, 300, extra);
            assert_eq!(p.runs[0].date.as_deref(), Some("2026-12-11"), "Stunde {hour}");
            assert_eq!(p.missing_runs, 0);
            assert!(daily_run_has_no_room(&p, slot0, &clock), "Stunde {hour}");
        }
    }

    #[test]
    fn fenster_der_lauflaenge_passt_innerhalb_der_toleranz() {
        let (p, _, _) = heater(9, 30, json!({"cycle_time_windows": cycle_windows(&[("09:00", "2 hours", 0)])}));
        assert_eq!(
            p.runs.iter().map(|r| (r.date.clone().unwrap(), r.allowed_starts[0])).collect::<Vec<_>>(),
            vec![("2026-12-10".to_string(), 0), ("2026-12-11".to_string(), 24)]
        );
    }

    #[test]
    fn ohne_faelligen_lauf_heute_fehlt_nichts() {
        // Fenster geschlossen (06:00) und heute schon gelaufen (03:00, ein abgeschlossener Zyklus).
        let (p, slot0, clock) = heater(6, 300, json!({}));
        assert_eq!(p.runs[0].date.as_deref(), Some("2026-12-11"));
        assert!(!daily_run_has_no_room(&p, slot0, &clock));
        let clock = Clock { tz: BERLIN.into() };
        let slot0 = at("2026-12-10T03:00:00+01:00");
        let mut times = model(
            48,
            1.0,
            json!({"consumption_wh": 6000, "duration_h": 2, "schedule_mode": "DAILY", "deadline_policy": "BEST_EFFORT",
                   "cycle_time_windows": cycle_windows(&[("00:00", "5 hours", 0)])}),
        );
        times.completed_cycles = 1;
        times.pin_run_in_progress(slot0, slot0 + 300.0, &clock);
        let p = plan_appliance(times, slot0, false, &clock);
        assert_eq!(p.runs[0].date.as_deref(), Some("2026-12-11"));
        assert!(!daily_run_has_no_room(&p, slot0, &clock));
    }

    #[test]
    fn strenge_frist_zaehlt_innerhalb_der_toleranz_ab_dem_slot() {
        // Der Lauf muss um 03:00 enden; um 01:05 gestartet endet er um 03:05.
        let extra = json!({"deadline_datetime": "2026-12-10T03:00:00+01:00", "deadline_policy": "STRICT"});
        for (seconds, allowed) in [(30, vec![0]), (300, vec![])] {
            let (p, _, _) = heater(1, seconds, extra.clone());
            let today: Vec<Vec<i64>> =
                p.runs.iter().filter(|r| r.date.as_deref() == Some("2026-12-10")).map(|r| r.allowed_starts.clone()).collect();
            assert_eq!(today, if allowed.is_empty() { vec![] } else { vec![allowed] }, "{seconds} s");
        }
    }

    #[test]
    fn laufender_lauf_ohne_plausiblen_start_darf_sofort_beginnen() {
        // TestRunInProgress: sechs Stundenslots ab 01:00, Beobachtung 01:05; der Zweistundenlauf beginnt jetzt oder später.
        let clock = Clock { tz: BERLIN.into() };
        let slot0 = at("2026-11-14T01:00:00+01:00");
        let now = at("2026-11-14T01:05:00+01:00");
        let mut times = model(6, 1.0, json!({"consumption_wh": 2000, "duration_h": 2}));
        times.run_started = Some(at("2026-11-13T21:04:00+01:00"));
        times.pin_run_in_progress(slot0, now, &clock);
        assert!(!times.run_in_progress());
        let p = plan_appliance(times, slot0, false, &clock);
        assert_eq!(p.runs[0].allowed_starts, vec![0, 1, 2, 3, 4]);
        assert_eq!(p.model.run_end(0, slot0), now + 7200.0);
    }

    #[test]
    fn warnung_nur_spaetere_tage_geplant() {
        // test_appliancereports: 09:05 geplant, das Fenster 09–11 Uhr ist für den Zweistundenlauf zu kurz.
        let clock = Clock { tz: BERLIN.into() };
        let (p, slot0, _) = heater(9, 300, json!({"cycle_time_windows": cycle_windows(&[("09:00", "2 hours", 0)])}));
        assert!(daily_run_has_no_room(&p, slot0, &clock));
        assert_eq!(p.runs.iter().map(|r| r.date.clone().unwrap()).collect::<Vec<_>>(), vec!["2026-12-11".to_string()]);
    }
}

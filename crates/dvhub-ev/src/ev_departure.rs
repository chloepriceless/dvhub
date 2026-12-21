//! E-Auto: Wochenplan (Abfahrten je Wochentag) und Ziel-Ladestand für EOS.
//!
//! Port von Node `services/optimizer/ev-departure.js` @84694cce (Besitz `dvhub-ev`). Jeder Node-Export hat hier eine `pub fn`
//! in snake_case; Node-Objekte sind `serde_json::Value` in Node-Form (gleiche Schlüssel, gleiche Reihenfolge, Zahlen
//! über [`dvhub_config::js::num`]). Zeitzonen über [`dvhub_types::zones`] (alle europäischen Zonen; andere fallen auf
//! Berlin zurück, wie A-P14-1), `Date.parse` über [`dvhub_types::jsdate::date_parse`] (ISO-Formen; andere → NaN).
//!
//! Abweichende Signaturen (Node-Optionsobjekte → eigene Parameter, `Date.now()` → `now_ms`):
//! * `nextWeeklyDeparture({time, days, timeZone, nowMs, leadMs})` → [`next_weekly_departure`] mit `&Value` (Node-Objekt).
//! * `targetSocPct({mode, value, capacityWh, consumptionKwhPer100km})` → [`target_soc_pct`] mit `&Value`.
//! * `departuresFromLegacy(list, opt, {dropHelperArrivals, attachOrphanArrivals})` → zwei `bool`.
//! * `buildEvTrips(cfg, nowMs, {days})` → `days: f64`.
//! * `parseEvDeparturePatch(d, prefix, {opt, nowMs})` → `opt: &Value`, `now_ms: Option<f64>`.
//! * `previewEvDeparture(cfg, departure, {nowMs, capacityWh})` → `now_ms`, `capacity_wh: Option<&Value>` (`None` = undefined).
//! * `summarizeEvPlan(rows, opts)` → `opts: &Value`; fehlt `opts.nowMs`, gilt `now_ms`.
//! * `migrateWeeklyConfig(opt, {nowMs})` → `now_ms`.
//! * `evOnceCleanupPatch`/`evOnceUnplugPatch` liefern wie Node ein Objekt (leer = nichts zu tun), nie `null`.

use dvhub_config::js::{num, number_to_string, string_to_number, to_js_string, to_number, trim, truthy};
use dvhub_control::js::{max, min};
use dvhub_types::js::math_round;
use dvhub_types::jsdate::{date_parse, date_utc, iso};
use dvhub_types::tz::{civil_from_days, days_from_civil};
use dvhub_types::zones::offset_ms;
use serde_json::{Map, Value, json};
use std::borrow::Cow;

/// Eine Abfahrt gilt so lange vorher schon als vorbei (EOS sähe sonst einen vergangenen Termin).
pub const DEPARTURE_LEAD_MS: f64 = 10.0 * 60_000.0;
const WEEK_DAYS: [i64; 7] = [1, 2, 3, 4, 5, 6, 7];
const TARGET_MODES: [&str; 3] = ["percent", "kwh", "km"];
/// Höchstens so viele Zeilen nimmt der Wochenplan an (7 Tage, je bis zu 2 Abfahrten).
pub const MAX_WEEKLY_DEPARTURES: usize = 14;
/// Hilfs-Ankunft: weniger als so viele Minuten nach der Abfahrt.
pub const HELPER_ARRIVAL_MAX_MIN: i64 = 120;
const HELPER_ARRIVAL_BEFORE_MIN: i64 = 12 * 60;
/// Hinweis „welche Nacht?“ für Abfahrten vor dieser Uhrzeit.
pub const EARLY_DEPARTURE_HINT_BEFORE: &str = "06:00";
/// Abstecken so kurz vor einer einmaligen Abfahrt ist die Abfahrt.
pub const ONCE_UNPLUG_WINDOW_MS: f64 = 30.0 * 60_000.0;
const DAY_MS: f64 = 24.0 * 3_600_000.0;
const DAY_NAMES: [&str; 7] = ["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag", "Sonntag"];
const COUNT_WORDS: [&str; 5] = ["", "eine", "zwei", "drei", "vier"];

// ── JS-Hilfen ────────────────────────────────────────────────────────────────

fn g<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k)
}

fn has(v: &Value, k: &str) -> bool {
    v.as_object().is_some_and(|m| m.contains_key(k))
}

fn onum(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

fn ostr(x: Option<String>) -> Value {
    x.map_or(Value::Null, Value::String)
}

/// `Date.parse(v || '')`.
fn parse_ms(v: Option<&Value>) -> f64 {
    if !truthy(v) {
        return f64::NAN;
    }
    date_parse(&to_js_string(v)).map_or(f64::NAN, |x| x as f64)
}

fn parse_str_ms(s: &str) -> f64 {
    if s.is_empty() {
        return f64::NAN;
    }
    date_parse(s).map_or(f64::NAN, |x| x as f64)
}

/// `new Date(ms).toISOString()`.
fn iso_of(ms: f64) -> String {
    iso(ms.trunc() as i64)
}

/// `iso(ms)` mit `Number.isFinite`-Prüfung.
fn iso_opt(ms: f64) -> Value {
    if ms.is_finite() { Value::String(iso_of(ms)) } else { Value::Null }
}

/// `String(v || '')`.
fn str_or_empty(v: Option<&Value>) -> String {
    if truthy(v) { to_js_string(v) } else { String::new() }
}

/// `parseTime(value)`: `HH:MM` (1–2 Ziffern Stunde) nach `String(value || '').trim()`.
fn parse_time(v: Option<&Value>) -> Option<(i64, i64)> {
    parse_time_str(trim(&str_or_empty(v)))
}

fn parse_time_str(s: &str) -> Option<(i64, i64)> {
    let (h, m) = s.split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 || !h.bytes().all(|c| c.is_ascii_digit()) || !m.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let h: i64 = h.parse().ok()?;
    let m: i64 = m.parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some((h, m))
}

fn min_of_day_str(s: &str) -> Option<i64> {
    parse_time_str(trim(s)).map(|(h, m)| h * 60 + m)
}

fn min_of_day(v: Option<&Value>) -> Option<i64> {
    parse_time(v).map(|(h, m)| h * 60 + m)
}

/// `HHMM_RE = /^([01]?\d|2[0-3]):[0-5]\d$/`.
fn hhmm_ok(s: &str) -> bool {
    let Some((h, m)) = s.split_once(':') else { return false };
    let hb = h.as_bytes();
    let mb = m.as_bytes();
    let hour_ok = match hb {
        [d] => d.is_ascii_digit(),
        [a, b] => (matches!(a, b'0' | b'1') && b.is_ascii_digit()) || (*a == b'2' && matches!(b, b'0'..=b'3')),
        _ => false,
    };
    hour_ok && mb.len() == 2 && matches!(mb[0], b'0'..=b'5') && mb[1].is_ascii_digit()
}

/// `String(t).padStart(5, '0')`.
fn pad5(s: &str) -> String {
    let n = s.encode_utf16().count();
    if n >= 5 { s.to_string() } else { format!("{}{}", "0".repeat(5 - n), s) }
}

/// Normalisierte Uhrzeit oder `''` (`parseTime(v) ? pad5(String(v).trim()) : ''`).
fn time_or_empty(v: Option<&Value>) -> String {
    if parse_time(v).is_some() { pad5(trim(&to_js_string(v))) } else { String::new() }
}

/// `numOrNull`: nur echte Zahlen bzw. Zahlen als Text.
fn num_or_null(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()),
        Some(Value::String(s)) => {
            if trim(s).is_empty() {
                return None;
            }
            let n = string_to_number(s);
            n.is_finite().then_some(n)
        }
        _ => None,
    }
}

/// `pctOrNull`: Zahl in [0, 100] oder null.
fn pct_or_null(v: Option<&Value>) -> Option<f64> {
    num_or_null(v).filter(|n| (0.0..=100.0).contains(n))
}

/// `v !== null && v !== undefined && v !== ''`.
fn present(v: Option<&Value>) -> bool {
    !matches!(v, None | Some(Value::Null)) && v != Some(&Value::String(String::new()))
}

fn is_week_day(x: f64) -> Option<i64> {
    WEEK_DAYS.iter().copied().find(|d| *d as f64 == x)
}

fn mode_of(opt: &Value) -> &'static str {
    match g(opt, "evTargetMode").and_then(Value::as_str) {
        Some("kwh") => "kwh",
        Some("km") => "km",
        _ => "percent",
    }
}

/// `Number(x) || d`.
fn num_or(v: Option<&Value>, d: f64) -> f64 {
    let x = to_number(v);
    if x.is_nan() || x == 0.0 { d } else { x }
}

fn next_day_of(d: i64) -> i64 {
    (d % 7) + 1
}

fn prev_day_of(d: i64) -> i64 {
    ((d + 5) % 7) + 1
}

// ── Kalender und Zeitzone ────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
struct ZDate {
    year: i64,
    month: u32,
    day: u32,
    wd: i64,
}

fn zdate_from_days(days: i64) -> ZDate {
    let (year, month, day) = civil_from_days(days);
    ZDate { year, month, day, wd: (days + 3).rem_euclid(7) + 1 }
}

/// Kalenderdatum + ISO-Wochentag eines Zeitpunkts in der Zeitzone (Node `zonedDate`).
fn zoned_date(utc_ms: f64, tz: &str) -> ZDate {
    let t = utc_ms.trunc() as i64;
    let local = t + offset_ms(t, tz);
    zdate_from_days(local.div_euclid(86_400_000))
}

/// Kalendertag + Offset (Node `shiftDay`, ohne Zeitzone).
fn shift_day(d: ZDate, offset: i64) -> ZDate {
    zdate_from_days(days_from_civil(d.year, d.month, d.day) + offset)
}

/// Lokale Wanduhrzeit (Jahr, Monat 1–12, Tag, Stunde, Minute) → UTC-ms (Node `zonedToUtcMs`, zwei Schritte wegen
/// Umstellungen; Argumente wie `Date.UTC` ganzzahlig abgeschnitten).
pub fn zoned_to_utc_ms(year: f64, month: f64, day: f64, hour: f64, minute: f64, tz: &str) -> f64 {
    let parts = [year, month, day, hour, minute];
    if parts.iter().any(|x| !x.is_finite()) {
        return f64::NAN;
    }
    let guess =
        date_utc(year.trunc() as i64, month.trunc() as i64 - 1, day.trunc() as i64, hour.trunc() as i64, minute.trunc() as i64, 0, 0)
            as f64;
    let off = |t: f64| offset_ms(t.floor() as i64, tz) as f64;
    let utc = guess - off(guess);
    guess - off(utc)
}

fn zoned(d: ZDate, h: i64, m: i64, tz: &str) -> f64 {
    zoned_to_utc_ms(d.year as f64, f64::from(d.month), f64::from(d.day), h as f64, m as f64, tz)
}

fn normalize_days(v: Option<&Value>) -> Vec<i64> {
    let nums: Vec<f64> = match v {
        Some(Value::Array(a)) => a.iter().map(|x| to_number(Some(x))).collect(),
        _ => {
            let s = str_or_empty(v);
            s.split(|c: char| c == ',' || dvhub_config::js::is_js_space(c)).map(string_to_number).collect()
        }
    };
    let mut out: Vec<i64> = Vec::new();
    for n in nums {
        if let Some(d) = is_week_day(n)
            && !out.contains(&d)
        {
            out.push(d);
        }
    }
    out.sort_unstable();
    out
}

/// Nächste wöchentliche Abfahrt nach `nowMs + leadMs` (Node `nextWeeklyDeparture`); `args` = Node-Objekt
/// `{time, days, timeZone, nowMs, leadMs?}`. Rückgabe Zahl (UTC-ms) oder `null`.
pub fn next_weekly_departure(args: &Value) -> Value {
    let tz = g(args, "timeZone").and_then(Value::as_str).unwrap_or("Europe/Berlin");
    let lead = match g(args, "leadMs") {
        None => DEPARTURE_LEAD_MS,
        v => to_number(v),
    };
    onum(next_weekly_departure_ms(g(args, "time"), g(args, "days"), tz, to_number(g(args, "nowMs")), lead))
}

fn next_weekly_departure_ms(time: Option<&Value>, days: Option<&Value>, tz: &str, now_ms: f64, lead_ms: f64) -> Option<f64> {
    let (h, m) = parse_time(time)?;
    let wanted = normalize_days(days);
    if wanted.is_empty() {
        return None;
    }
    let today = zoned_date(now_ms, tz);
    for i in 0..=7 {
        let d = shift_day(today, i);
        if !wanted.contains(&d.wd) {
            continue;
        }
        let at = zoned(d, h, m, tz);
        if at - lead_ms > now_ms {
            return Some(at);
        }
    }
    None
}

// ── Ziel in % ────────────────────────────────────────────────────────────────

fn tsp(mode: Option<&str>, v: f64, cap: f64, cons: f64) -> Option<f64> {
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    let pct = match mode {
        Some("percent") => Some(v),
        Some("kwh") => (cap > 0.0).then(|| (v * 1000.0 / cap) * 100.0),
        Some("km") => (cap > 0.0 && cons > 0.0).then(|| ((v * cons / 100.0) * 1000.0 / cap) * 100.0),
        _ => None,
    }?;
    Some(max(0.0, min(100.0, math_round(pct))))
}

/// Ziel in % Ladestand aus %, kWh oder km (Node `targetSocPct({mode, value, capacityWh, consumptionKwhPer100km})`);
/// `null` = nicht berechenbar.
pub fn target_soc_pct(args: &Value) -> Value {
    onum(tsp(
        g(args, "mode").and_then(Value::as_str),
        to_number(g(args, "value")),
        to_number(g(args, "capacityWh")),
        to_number(g(args, "consumptionKwhPer100km")),
    ))
}

// ── Zeilen ───────────────────────────────────────────────────────────────────

/// Eine Abfahrt in fester Form (Zeile = Abfahrtstag).
#[derive(Debug, Clone, PartialEq)]
struct Dep {
    day: i64,
    departure: String,
    min: Option<f64>,
    trip: Option<f64>,
    home_from: String,
    prev: bool,
}

impl Dep {
    fn empty(day: i64) -> Self {
        Self { day, departure: String::new(), min: None, trip: None, home_from: String::new(), prev: false }
    }
    fn to_value(&self) -> Value {
        json!({
            "day": self.day, "departure": self.departure, "minSocPct": onum(self.min), "tripSocPct": onum(self.trip),
            "homeFrom": self.home_from, "homeFromPrevDay": self.prev,
        })
    }
}

fn deps_value(rows: &[Dep]) -> Value {
    Value::Array(rows.iter().map(Dep::to_value).collect())
}

/// Eine Zeile im alten Format (Zeile = Ankunftstag).
#[derive(Debug, Clone, PartialEq)]
struct Legacy {
    day: i64,
    arrival: String,
    departure: String,
    min: Option<f64>,
    trip: Option<f64>,
}

impl Legacy {
    fn to_value(&self) -> Value {
        json!({"day": self.day, "arrival": self.arrival, "departure": self.departure, "minSocPct": onum(self.min), "tripSocPct": onum(self.trip)})
    }
}

/// `emptyDeparture(day)`.
pub fn empty_departure(day: &Value) -> Value {
    json!({"day": day, "departure": "", "minSocPct": null, "tripSocPct": null, "homeFrom": "", "homeFromPrevDay": false})
}

fn legacy_rows(list: &Value, opt: &Value) -> Vec<Legacy> {
    let empty = Vec::new();
    let rows = list.as_array().unwrap_or(&empty);
    let mut by_day: Vec<(i64, &Value)> = Vec::new();
    for e in rows {
        let Some(day) = is_week_day(to_number(g(e, "day"))) else { continue };
        if by_day.iter().any(|(d, _)| *d == day) {
            continue;
        }
        by_day.push((day, e));
    }
    let mode = mode_of(opt);
    let cap = num_or(g(opt, "evCapacityWh"), 50000.0);
    let cons = num_or(g(opt, "evConsumptionKwhPer100km"), 18.0);
    WEEK_DAYS
        .iter()
        .map(|&day| {
            let Some((_, e)) = by_day.iter().find(|(d, _)| *d == day) else {
                return Legacy { day, arrival: String::new(), departure: String::new(), min: None, trip: None };
            };
            let min = if has(e, "minSocPct") {
                pct_or_null(g(e, "minSocPct"))
            } else if num_or_null(g(e, "targetValue")).is_some() {
                tsp(Some(mode), to_number(g(e, "targetValue")), cap, cons)
            } else {
                None
            };
            Legacy {
                day,
                arrival: time_or_empty(g(e, "arrival")),
                departure: time_or_empty(g(e, "departure")),
                min,
                trip: pct_or_null(g(e, "tripSocPct")),
            }
        })
        .collect()
}

/// Ziel einer Zeile aus `targetValue` (Einheit `evTargetMode` von `opt`) in SoC-%, mit denselben Vorgaben wie
/// [`resolve_ev_departure`] (Akku 50 kWh, Verbrauch ohne Vorgabe: km ohne eigenen Verbrauch ist nicht berechenbar);
/// `None` ohne Wert oder nicht berechenbar.
pub fn target_value_soc_pct(opt: &Value, row: &Value) -> Option<f64> {
    num_or_null(g(row, "targetValue"))?;
    let cap = num_or(g(opt, "evCapacityWh"), 50000.0);
    tsp(Some(mode_of(opt)), to_number(g(row, "targetValue")), cap, to_number(g(opt, "evConsumptionKwhPer100km")))
}

/// Tagesziel `minSocPct` einer Abfahrt, wie der Wochenplan es liest (`""`, `null` und Werte außerhalb 0–100 = keins).
pub fn row_min_soc_pct(row: &Value) -> Option<f64> {
    pct_or_null(g(row, "minSocPct"))
}

/// Altes Format (Zeile = Ankunftstag) in SoC-% (Node `migrateWeeklyPlanRows`): immer 7 Zeilen
/// `{day, arrival, departure, minSocPct, tripSocPct}`.
pub fn migrate_weekly_plan_rows(list: &Value, opt: &Value) -> Value {
    Value::Array(legacy_rows(list, opt).iter().map(Legacy::to_value).collect())
}

/// „zuhause ab“ ohne Tagesangabe: am Vortag, wenn die Uhrzeit nicht vor der Abfahrt liegt (Node
/// `defaultHomeFromPrevDay`).
pub fn default_home_from_prev_day(home_from: Option<&Value>, departure: Option<&Value>) -> bool {
    let Some(h) = min_of_day(home_from) else { return false };
    min_of_day(departure).is_none_or(|d| h >= d)
}

fn default_prev_str(home_from: &str, departure: &str) -> bool {
    let Some(h) = min_of_day_str(home_from) else { return false };
    min_of_day_str(departure).is_none_or(|d| h >= d)
}

fn normalize_departure(e: &Value) -> Option<Dep> {
    let day = is_week_day(to_number(g(e, "day")))?;
    let departure = time_or_empty(g(e, "departure"));
    let home_from = time_or_empty(g(e, "homeFrom"));
    let prev = if home_from.is_empty() {
        false
    } else {
        match g(e, "homeFromPrevDay") {
            Some(Value::Bool(b)) => *b,
            _ => default_prev_str(&home_from, &departure),
        }
    };
    Some(Dep { day, departure, min: pct_or_null(g(e, "minSocPct")), trip: pct_or_null(g(e, "tripSocPct")), home_from, prev })
}

/// Je Tag die Abfahrten nach Uhrzeit („zuhause ab Vortag“ zuerst), ein Tag ohne Abfahrt hat eine leere Zeile.
fn order_rows(rows: Vec<Dep>) -> Vec<Dep> {
    let mut out = Vec::new();
    for day in WEEK_DAYS {
        let mut with_dep: Vec<(usize, &Dep)> = rows.iter().filter(|r| r.day == day && !r.departure.is_empty()).enumerate().collect();
        with_dep.sort_by(|(ia, a), (ib, b)| {
            min_of_day_str(&a.departure).cmp(&min_of_day_str(&b.departure)).then((b.prev as i64).cmp(&(a.prev as i64))).then(ia.cmp(ib))
        });
        if with_dep.is_empty() {
            out.push(Dep::empty(day));
        } else {
            out.extend(with_dep.into_iter().map(|(_, r)| r.clone()));
        }
    }
    out
}

fn normalize_rows(list: &Value) -> Vec<Dep> {
    let empty = Vec::new();
    order_rows(list.as_array().unwrap_or(&empty).iter().filter_map(normalize_departure).collect())
}

/// Abfahrten in fester Form (Node `normalizeDepartureRows`).
pub fn normalize_departure_rows(list: &Value) -> Value {
    deps_value(&normalize_rows(list))
}

/// Hilfs-Ankunft im alten Format (Node `isHelperArrival`).
pub fn is_helper_arrival(arrival: Option<&Value>, departure: Option<&Value>) -> bool {
    match (min_of_day(arrival), min_of_day(departure)) {
        (Some(a), Some(d)) => helper(a, d),
        _ => false,
    }
}

fn helper(a: i64, d: i64) -> bool {
    if a < d {
        return false;
    }
    a == d || (a - d < HELPER_ARRIVAL_MAX_MIN && a < HELPER_ARRIVAL_BEFORE_MIN)
}

fn departs_next_day_str(arrival: &str, departure: &str) -> bool {
    match (min_of_day_str(departure), min_of_day_str(arrival)) {
        (Some(d), Some(a)) => d <= a,
        _ => false,
    }
}

/// Altes Format: rutscht die Abfahrt dieser Zeile auf den Folgetag? (Node `departsNextDay`)
pub fn departs_next_day(entry: &Value) -> bool {
    match (min_of_day(g(entry, "departure")), min_of_day(g(entry, "arrival"))) {
        (Some(d), Some(a)) => d <= a,
        _ => false,
    }
}

/// Abfahrt mitten in der Nacht ohne „zuhause ab“ (Node `earlyDepartureWithoutArrival`).
pub fn early_departure_without_arrival(entry: &Value) -> bool {
    let limit = min_of_day_str(EARLY_DEPARTURE_HINT_BEFORE).unwrap_or(0);
    match min_of_day(g(entry, "departure")) {
        Some(d) => parse_time(g(entry, "homeFrom")).is_none() && d < limit,
        None => false,
    }
}

fn note(kind: &str, day: i64, text: String) -> Value {
    json!({"kind": kind, "day": day, "text": text})
}

fn day_name(d: i64) -> &'static str {
    DAY_NAMES[(d - 1) as usize]
}

struct LegRow {
    dep: Dep,
    rank: i64,
}

fn departures_from_legacy_inner(list: &Value, opt: &Value, drop_helper: bool, attach_orphans: bool) -> (Vec<Dep>, Vec<Value>) {
    let legacy = legacy_rows(list, opt);
    let mut rows: Vec<LegRow> = Vec::new();
    let mut notes = Vec::new();
    let mut orphans: Vec<&Legacy> = Vec::new();
    for e in &legacy {
        if e.departure.is_empty() {
            if !e.arrival.is_empty() {
                orphans.push(e);
            }
            continue;
        }
        let mut day = e.day;
        let mut home_from = String::new();
        let mut prev = false;
        let next = departs_next_day_str(&e.arrival, &e.departure);
        let rank = if next { 0 } else { 1 };
        if !e.arrival.is_empty() {
            if next {
                day = next_day_of(e.day);
                prev = true;
            }
            home_from = e.arrival.clone();
            let is_helper = match (min_of_day_str(&e.arrival), min_of_day_str(&e.departure)) {
                (Some(a), Some(d)) => helper(a, d),
                _ => false,
            };
            if drop_helper && prev && is_helper {
                notes.push(note(
                    "helper",
                    day,
                    format!(
                        "{}: Die Ankunft {} war nur dafür da, dass die Abfahrt auf {} {} fällt — entfernt. Die Abfahrt steht jetzt bei {}.",
                        day_name(e.day),
                        e.arrival,
                        day_name(day),
                        e.departure,
                        day_name(day)
                    ),
                ));
                home_from = String::new();
                prev = false;
            }
        }
        rows.push(LegRow { dep: Dep { day, departure: e.departure.clone(), min: e.min, trip: e.trip, home_from, prev }, rank });
    }
    for o in orphans {
        let a = min_of_day_str(&o.arrival).unwrap_or(0);
        let pick = if attach_orphans {
            let mut cand: Vec<usize> = (0..rows.len())
                .filter(|&i| {
                    let r = &rows[i].dep;
                    let m = min_of_day_str(&r.departure).unwrap_or(0);
                    (r.day == o.day && m > a) || (r.day == next_day_of(o.day) && m <= a)
                })
                .collect();
            cand.sort_by(|&x, &y| {
                let (rx, ry) = (&rows[x].dep, &rows[y].dep);
                ((rx.day != o.day) as i64)
                    .cmp(&((ry.day != o.day) as i64))
                    .then(min_of_day_str(&rx.departure).cmp(&min_of_day_str(&ry.departure)))
            });
            cand.first().copied()
        } else {
            None
        };
        match pick {
            Some(i) if rows[i].dep.home_from.is_empty() => {
                let r = &mut rows[i].dep;
                r.home_from = o.arrival.clone();
                r.prev = r.day != o.day;
                notes.push(note(
                    "orphan-attached",
                    r.day,
                    format!(
                        "{}: Ankunft {} ohne Abfahrt — jetzt „zuhause ab“ der Abfahrt {} {}.",
                        day_name(o.day),
                        o.arrival,
                        day_name(r.day),
                        r.departure
                    ),
                ));
            }
            _ => notes.push(note(
                "orphan-dropped",
                o.day,
                format!(
                    "{}: Ankunft {} ohne Abfahrt hat bisher nichts bewirkt und passt zu keiner Abfahrt — entfernt.",
                    day_name(o.day),
                    o.arrival
                ),
            )),
        }
    }
    if drop_helper {
        rows.sort_by_key(|r| r.rank);
        let mut kept: Vec<LegRow> = Vec::new();
        for r in rows {
            if let Some(first) = kept.iter_mut().find(|k| k.dep.day == r.dep.day && k.dep.departure == r.dep.departure) {
                let ziel = match first.dep.min {
                    Some(m) => format!("mindestens {} %", number_to_string(m)),
                    None => "der Standard-Ladestand".to_string(),
                };
                let heim = if first.dep.home_from.is_empty() { String::new() } else { format!(" (zuhause ab {})", first.dep.home_from) };
                notes.push(note(
                    "duplicate",
                    r.dep.day,
                    format!(
                        "{} {} stand zweimal im Plan — es gilt wie bisher {}{}; die zweite ist entfernt.",
                        day_name(r.dep.day),
                        r.dep.departure,
                        ziel,
                        heim
                    ),
                ));
                if first.dep.home_from.is_empty() && !r.dep.home_from.is_empty() {
                    first.dep.home_from = r.dep.home_from.clone();
                    first.dep.prev = r.dep.prev;
                }
                continue;
            }
            kept.push(r);
        }
        rows = kept;
    }
    let normalized = order_rows(rows.into_iter().map(|r| r.dep).collect());
    for day in WEEK_DAYS {
        let same: Vec<&Dep> = normalized.iter().filter(|r| r.day == day && !r.departure.is_empty()).collect();
        if same.len() < 2 {
            continue;
        }
        let count = COUNT_WORDS.get(same.len()).filter(|w| !w.is_empty()).map_or_else(|| same.len().to_string(), |w| (*w).to_string());
        let times: Vec<&str> = same.iter().map(|r| r.departure.as_str()).collect();
        notes.push(note(
            "twice",
            day,
            format!(
                "{}: {} Abfahrten ({}) — sie kamen aus zwei Zeilen des alten Plans. Bitte prüfen, ob alle gemeint sind.",
                day_name(day),
                count,
                times.join(" und ")
            ),
        ));
    }
    (normalized, notes)
}

/// Alter Plan (Zeile = Ankunftstag) → Abfahrten (Node `departuresFromLegacy`): `{rows, notes}`.
pub fn departures_from_legacy(list: &Value, opt: &Value, drop_helper_arrivals: bool, attach_orphan_arrivals: bool) -> Value {
    let (rows, notes) = departures_from_legacy_inner(list, opt, drop_helper_arrivals, attach_orphan_arrivals);
    json!({"rows": deps_value(&rows), "notes": notes})
}

fn legacy_from_deps(list: &[Dep]) -> (Vec<Value>, Vec<Dep>) {
    let items: Vec<Dep> = order_rows(list.to_vec()).into_iter().filter(|r| !r.departure.is_empty()).collect();
    let options: Vec<Vec<(i64, String)>> = items
        .iter()
        .map(|r| {
            let own = r.day;
            let prev = prev_day_of(r.day);
            let h = min_of_day_str(&r.home_from);
            let d = min_of_day_str(&r.departure).unwrap_or(0);
            let synthetic = (prev, r.departure.clone());
            match h {
                Some(h) if r.prev => vec![if h >= d { (prev, r.home_from.clone()) } else { synthetic }, (own, String::new())],
                Some(h) if h < d => vec![(own, r.home_from.clone()), synthetic],
                _ => vec![(own, String::new()), synthetic],
            }
        })
        .collect();
    struct Search<'a> {
        items: &'a [Dep],
        options: &'a [Vec<(i64, String)>],
        best_score: i64,
        best_pick: Vec<i64>,
        used: Vec<i64>,
        pick: Vec<i64>,
    }
    impl Search<'_> {
        fn keeps(&self, i: usize, k: usize) -> bool {
            !self.items[i].home_from.is_empty() && self.options[i][k].1 == self.items[i].home_from
        }
        fn walk(&mut self, i: usize, score: i64) {
            let n = self.items.len();
            if i == n {
                if score > self.best_score {
                    self.best_score = score;
                    self.best_pick = self.pick.clone();
                }
                return;
            }
            if score + (n - i) as i64 * 111 <= self.best_score {
                return;
            }
            let mut placed = false;
            for k in 0..self.options[i].len() {
                let slot = self.options[i][k].0;
                if self.used.contains(&slot) {
                    continue;
                }
                placed = true;
                self.used.push(slot);
                self.pick.push(k as i64);
                let add = 100 + if self.keeps(i, k) { 10 } else { 0 } + if k == 0 { 1 } else { 0 };
                self.walk(i + 1, score + add);
                self.pick.pop();
                self.used.retain(|s| *s != slot);
            }
            if !placed {
                self.pick.push(-1);
                self.walk(i + 1, score);
                self.pick.pop();
            }
        }
    }
    let mut s = Search { items: &items, options: &options, best_score: -1, best_pick: Vec::new(), used: Vec::new(), pick: Vec::new() };
    s.walk(0, 0);
    let best = s.best_pick;
    let lost: Vec<Dep> = items.iter().enumerate().filter(|(i, _)| best.get(*i) == Some(&-1)).map(|(_, r)| r.clone()).collect();
    let mut rows: Vec<Value> = WEEK_DAYS
        .iter()
        .map(|&day| json!({"day": day, "arrival": "", "departure": "", "minSocPct": null, "tripSocPct": null, "targetValue": null, "commuteKm": null}))
        .collect();
    for (i, r) in items.iter().enumerate() {
        let k = best.get(i).copied().unwrap_or(-1);
        if k < 0 {
            continue;
        }
        let (slot, arrival) = &options[i][k as usize];
        rows[(*slot - 1) as usize] = json!({
            "day": slot, "arrival": arrival, "departure": r.departure, "minSocPct": onum(r.min), "tripSocPct": onum(r.trip),
            "targetValue": onum(r.min), "commuteKm": null,
        });
    }
    (rows, lost)
}

/// Abfahrten → altes Format (Node `legacyFromDepartures`): `{rows (7), lost}`.
pub fn legacy_from_departures(list: &Value) -> Value {
    let (rows, lost) = legacy_from_deps(&normalize_rows(list));
    json!({"rows": rows, "lost": deps_value(&lost)})
}

fn same_legacy_plan(a: &Value, b: &Value, opt: &Value, with_trip: bool) -> bool {
    let x = legacy_rows(a, opt);
    let y = legacy_rows(b, opt);
    let pct = |v: Option<f64>| v.map(math_round);
    x.iter()
        .zip(y.iter())
        .all(|(r, s)| r.arrival == s.arrival && r.departure == s.departure && pct(r.min) == pct(s.min) && (!with_trip || r.trip == s.trip))
}

/// Fingerabdruck des mitgeschriebenen alten Formats (Node `legacyPlanKey`, FNV-1a über UTF-16).
pub fn legacy_plan_key(list: &Value, opt: &Value) -> String {
    let s = legacy_rows(list, opt)
        .iter()
        .map(|r| format!("{}|{}|{}|{}", r.day, r.arrival, r.departure, r.min.map_or(String::new(), |m| number_to_string(math_round(m)))))
        .collect::<Vec<_>>()
        .join(";");
    let mut h: u32 = 0x811c_9dc5;
    for cu in s.encode_utf16() {
        h ^= u32::from(cu);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

fn effective_plan(opt: &Value) -> Vec<Dep> {
    if let Some(l @ Value::Array(_)) = g(opt, "evWeeklyDepartures") {
        return normalize_rows(l);
    }
    if let Some(l @ Value::Array(_)) = g(opt, "evWeeklyPlan") {
        return departures_from_legacy_inner(l, opt, false, false).0;
    }
    let raw_time = match g(opt, "evDepartureTime") {
        None | Some(Value::Null) => Value::String("07:00".into()),
        Some(v) => v.clone(),
    };
    let time = time_or_empty(Some(&raw_time));
    let days = match g(opt, "evDepartureDays") {
        None | Some(Value::Null) => normalize_days(Some(&json!([1, 2, 3, 4, 5]))),
        v => normalize_days(v),
    };
    WEEK_DAYS
        .iter()
        .map(|&d| Dep { departure: if !time.is_empty() && days.contains(&d) { time.clone() } else { String::new() }, ..Dep::empty(d) })
        .collect()
}

/// Der gültige Wochenplan (Node `effectiveWeeklyPlan`).
pub fn effective_weekly_plan(opt: &Value) -> Value {
    deps_value(&effective_plan(opt))
}

/// Der gültige Plan im alten Format (Node `effectiveLegacyWeeklyPlan`).
pub fn effective_legacy_weekly_plan(opt: &Value) -> Value {
    Value::Array(legacy_from_deps(&effective_plan(opt)).0)
}

/// Config-Migration des Wochenplans (Node `migrateWeeklyConfig`): Patch für `optimizer.*`.
pub fn migrate_weekly_config(opt: &Value, now_ms: f64) -> Value {
    let has_new = g(opt, "evWeeklyDepartures").is_some_and(Value::is_array);
    let has_old = g(opt, "evWeeklyPlan").is_some_and(Value::is_array);
    let empty = json!({});
    let from_legacy = |reason: &str| -> Value {
        let old = g(opt, "evWeeklyPlan").unwrap_or(&Value::Null);
        let (rows, notes) = departures_from_legacy_inner(old, opt, true, true);
        let mirror = Value::Array(legacy_from_deps(&rows).0);
        let key = legacy_plan_key(&mirror, &empty);
        let mut patch = json!({"evWeeklyDepartures": deps_value(&rows), "evWeeklyPlan": mirror, "evWeeklyPlanKey": key});
        if legacy_rows(old, opt).iter().any(|r| !r.departure.is_empty() || !r.arrival.is_empty()) {
            patch["evWeeklyMigration"] =
                json!({"at": iso_of(now_ms), "reason": reason, "seen": false, "notes": notes, "previous": old.clone()});
        }
        patch
    };
    if has_new && g(opt, "evWeeklyPlan") == Some(&Value::Null) {
        return json!({"evWeeklyDepartures": null, "evWeeklyPlanKey": null});
    }
    if has_new {
        let rows = normalize_rows(g(opt, "evWeeklyDepartures").unwrap_or(&Value::Null));
        let mirror = Value::Array(legacy_from_deps(&rows).0);
        let key = g(opt, "evWeeklyPlanKey").and_then(Value::as_str).filter(|s| !s.is_empty());
        let old = g(opt, "evWeeklyPlan").unwrap_or(&Value::Null);
        let unchanged = !has_old || same_legacy_plan(old, &mirror, opt, false) || key.is_some_and(|k| legacy_plan_key(old, opt) == k);
        if unchanged {
            let k = legacy_plan_key(&mirror, &empty);
            return json!({"evWeeklyDepartures": deps_value(&rows), "evWeeklyPlan": mirror, "evWeeklyPlanKey": k});
        }
        return from_legacy("older-version");
    }
    if has_old {
        return from_legacy("legacy");
    }
    json!({})
}

/// Hinweis „Wochenplan umgestellt — bitte prüfen“ (Node `weeklyMigrationNotice`); `null` = nichts zu zeigen.
pub fn weekly_migration_notice(opt: &Value) -> Value {
    let Some(m) = g(opt, "evWeeklyMigration") else { return Value::Null };
    if !(m.is_object() || m.is_array()) || g(m, "seen") == Some(&Value::Bool(true)) {
        return Value::Null;
    }
    let at = g(m, "at").filter(|v| truthy(Some(*v))).cloned().unwrap_or(Value::Null);
    let reason = g(m, "reason").filter(|v| truthy(Some(*v))).cloned().unwrap_or_else(|| Value::String("legacy".into()));
    let notes = g(m, "notes").filter(|v| v.is_array()).cloned().unwrap_or_else(|| json!([]));
    json!({"at": at, "reason": reason, "notes": notes})
}

// ── Fenster ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
struct Win {
    day: Option<i64>,
    arrival_ms: Option<f64>,
    departure_ms: f64,
    min: Option<f64>,
    trip: Option<f64>,
    source: Option<&'static str>,
    arrival_source: Option<&'static str>,
}

impl Win {
    fn to_value(&self) -> Value {
        json!({
            "day": self.day, "arrivalMs": onum(self.arrival_ms), "departureMs": num(self.departure_ms),
            "minSocPct": onum(self.min), "tripSocPct": onum(self.trip), "source": self.source, "arrivalSource": self.arrival_source,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
struct WinRes {
    window: Option<Win>,
    trip_start_ms: Option<f64>,
    prev_trip: Option<f64>,
}

fn plan_windows(plan: &[Dep], tz: &str, now_ms: f64) -> Vec<Win> {
    let today = zoned_date(now_ms, tz);
    let mut out = Vec::new();
    for i in -8..=9 {
        let d = shift_day(today, i);
        for e in plan {
            if e.day != d.wd {
                continue;
            }
            let Some((dh, dm)) = parse_time_str(&e.departure) else { continue };
            let home = parse_time_str(&e.home_from);
            let prev = home.is_some() && e.prev;
            let arrival_day = if prev { i - 1 } else { i };
            if !(-8..=8).contains(&arrival_day) {
                continue;
            }
            let departure_ms = zoned(d, dh, dm, tz);
            let mut arrival_ms = None;
            if let Some((hh, hm)) = home {
                let ad = if prev { shift_day(d, -1) } else { d };
                let a = zoned(ad, hh, hm, tz);
                if a < departure_ms {
                    arrival_ms = Some(a);
                }
            }
            out.push(Win { day: Some(d.wd), arrival_ms, departure_ms, min: e.min, trip: e.trip, source: None, arrival_source: None });
        }
    }
    out.sort_by(|a, b| a.departure_ms.partial_cmp(&b.departure_ms).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// Wochenplan aus heißt „keine Wochenplan-Abfahrten“ (Node `planningOpt`).
fn planning_opt(opt: &Value) -> Cow<'_, Value> {
    if g(opt, "evDepartureEnabled") == Some(&Value::Bool(true)) {
        return Cow::Borrowed(opt);
    }
    let mut m = opt.as_object().cloned().unwrap_or_default();
    m.insert("evWeeklyPlan".into(), json!([]));
    m.insert("evWeeklyDepartures".into(), json!([]));
    Cow::Owned(Value::Object(m))
}

/// `(onceDep, onceAt)`: eingetragener Termin und tatsächliche Abfahrt (Node `onceTimes`).
fn once_times(opt: &Value) -> (f64, f64) {
    let once_dep = parse_ms(g(opt, "evDepartureOnce"));
    let left = parse_ms(g(opt, "evDepartureOnceLeftAt"));
    let once_at = if once_dep.is_finite() && left.is_finite() && left < once_dep { left } else { once_dep };
    (once_dep, once_at)
}

fn superseded_window(plan: &[Dep], tz: &str, once_dep: f64) -> Option<Win> {
    let ref_now = once_dep - DEPARTURE_LEAD_MS - 1.0;
    let gone_at = |ms: f64| ms - DEPARTURE_LEAD_MS <= ref_now;
    let arrived_before = |w: &Win| w.arrival_ms.is_none_or(|a| a < once_dep);
    let around = plan_windows(plan, tz, ref_now);
    if let Some(next) = around.iter().find(|w| !gone_at(w.departure_ms))
        && next.arrival_ms.is_some_and(|a| a < once_dep)
        && (next.departure_ms - once_dep).abs() < DAY_MS
    {
        return Some(next.clone());
    }
    let mut pick: Option<&Win> = None;
    for w in &around {
        let diff = (w.departure_ms - once_dep).abs();
        if diff >= DAY_MS || !arrived_before(w) {
            continue;
        }
        if pick.is_none_or(|p| diff < (p.departure_ms - once_dep).abs()) {
            pick = Some(w);
        }
    }
    pick.cloned()
}

fn resolve_window(opt: &Value, tz: &str, now_ms: f64) -> WinRes {
    let gone = |ms: f64| ms - DEPARTURE_LEAD_MS <= now_ms;
    let plan = effective_plan(opt);
    let windows = plan_windows(&plan, tz, now_ms);
    let (once_dep, once_at) = once_times(opt);
    let once_arr = parse_ms(g(opt, "evArrivalOnce"));
    let once_active = once_at.is_finite() && !gone(once_at);
    let once_min = pct_or_null(g(opt, "evDepartureOnceMinSocPct"));
    let once_trip = pct_or_null(g(opt, "evDepartureOnceTripSocPct"));
    let mut superseded: Option<usize> = None;
    if once_dep.is_finite()
        && (once_active || now_ms - once_at < 7.0 * DAY_MS)
        && let Some(pick) = superseded_window(&plan, tz, once_dep)
    {
        superseded = windows.iter().position(|w| w.departure_ms == pick.departure_ms);
    }
    let sup = superseded.map(|i| &windows[i]);
    let candidates: Vec<&Win> = windows.iter().enumerate().filter(|(i, _)| Some(*i) != superseded).map(|(_, w)| w).collect();
    let past_windows: Vec<&Win> = candidates.iter().copied().filter(|w| gone(w.departure_ms)).collect();
    let mut past: Vec<f64> = past_windows.iter().map(|w| w.departure_ms).collect();
    if once_at.is_finite() && gone(once_at) {
        past.push(once_at);
    }
    let trip_start = past.iter().copied().reduce(max);
    let prev_trip = trip_start.and_then(|ts| {
        if once_at.is_finite() && ts == once_at {
            once_trip.or(sup.and_then(|s| s.trip))
        } else {
            past_windows.iter().find(|w| w.departure_ms == ts).and_then(|w| w.trip)
        }
    });
    let after = |ms: f64| trip_start.is_none_or(|t| ms > t);
    let next_weekly = candidates.iter().copied().find(|w| !gone(w.departure_ms));
    let once_next = once_active && !next_weekly.is_some_and(|w| w.departure_ms < once_dep);
    let mut win: Option<Win> = None;
    if once_next {
        let mut w = Win {
            day: None,
            arrival_ms: None,
            departure_ms: once_dep,
            min: once_min,
            trip: once_trip,
            source: Some("once"),
            arrival_source: None,
        };
        let in_gap = |x: &Win| x.arrival_ms.is_some_and(|a| after(a) && a < once_dep);
        let base = sup.or(next_weekly.filter(|x| in_gap(x)));
        if let Some(b) = base {
            w.day = b.day;
            w.min = once_min.or(b.min);
            w.trip = once_trip.or(b.trip);
            if let Some(a) = b.arrival_ms
                && after(a)
                && a < once_dep
            {
                w.arrival_ms = Some(a);
                w.arrival_source = Some("weekly");
            }
        }
        win = Some(w);
    } else if let Some(nw) = next_weekly {
        let mut w = nw.clone();
        w.source = Some("weekly");
        w.arrival_source = w.arrival_ms.map(|_| "weekly");
        if w.arrival_ms.is_some_and(|a| !after(a)) {
            w.arrival_ms = None;
            w.arrival_source = None;
        }
        win = Some(w);
    }
    if let Some(w) = win.as_mut()
        && once_arr.is_finite()
        && once_arr < w.departure_ms
        && after(once_arr)
    {
        w.arrival_ms = Some(once_arr);
        w.arrival_source = Some("once");
    }
    WinRes { window: win, trip_start_ms: trip_start, prev_trip }
}

/// Das nächste Fenster (Ankunft → Abfahrt) aus Wochenplan + einmaligen Abweichungen (Node `resolveEvWindow`):
/// `{window, tripStartMs, prevTripSocPct}`.
pub fn resolve_ev_window(opt: &Value, tz: &str, now_ms: f64) -> Value {
    let r = resolve_window(opt, tz, now_ms);
    json!({"window": r.window.as_ref().map_or(Value::Null, Win::to_value), "tripStartMs": onum(r.trip_start_ms), "prevTripSocPct": onum(r.prev_trip)})
}

fn optimizer_of(cfg: &Value) -> Cow<'_, Value> {
    match g(cfg, "optimizer") {
        Some(o) if truthy(Some(o)) => Cow::Borrowed(o),
        _ => Cow::Owned(json!({})),
    }
}

fn timezone_of(cfg: &Value) -> String {
    let tz = g(cfg, "schedule").and_then(|s| g(s, "timezone"));
    if truthy(tz) { to_js_string(tz) } else { "Europe/Berlin".into() }
}

/// `Number.isFinite(Number(opt.evTargetValue)) ? Number(…) : d`.
fn target_value_or(opt: &Value, d: Option<f64>) -> Option<f64> {
    let v = to_number(g(opt, "evTargetValue"));
    if v.is_finite() { Some(v) } else { d }
}

fn fallback_target(opt: &Value) -> Option<f64> {
    tsp(
        Some(mode_of(opt)),
        target_value_or(opt, Some(80.0)).unwrap_or(80.0),
        num_or(g(opt, "evCapacityWh"), 50000.0),
        to_number(g(opt, "evConsumptionKwhPer100km")),
    )
}

/// Fahrten für die Vorausschau (Node `buildEvTrips`): `{trips: [{depMs, retMs, tripPct, minPct, src}], current}`.
pub fn build_ev_trips(cfg: &Value, now_ms: f64, days: f64) -> Value {
    let base = optimizer_of(cfg);
    let opt = planning_opt(&base);
    let tz = timezone_of(cfg);
    let fallback_min = fallback_target(&opt).unwrap_or(80.0);
    let min_of = |w: &Win| w.min.unwrap_or(fallback_min);
    let until_ms = now_ms + days * 24.0 * 3_600_000.0;
    let mut wins: Vec<Win> = Vec::new();
    let mut t = now_ms;
    for _ in 0..64 {
        let Some(w) = resolve_window(&opt, &tz, t).window else { break };
        if wins.last().is_some_and(|l| w.departure_ms <= l.departure_ms) {
            break;
        }
        let dep = w.departure_ms;
        wins.push(w);
        if dep > until_ms {
            break;
        }
        t = dep - DEPARTURE_LEAD_MS + 1.0;
    }
    let mut trips = Vec::new();
    for (k, w) in wins.iter().enumerate() {
        if w.departure_ms > until_ms {
            break;
        }
        let ret = match wins.get(k + 1).and_then(|n| n.arrival_ms) {
            Some(a) if a > w.departure_ms => a,
            _ => w.departure_ms,
        };
        trips.push(json!({"depMs": num(w.departure_ms), "retMs": num(ret), "tripPct": num(w.trip.unwrap_or(0.0)), "minPct": num(min_of(w)), "src": w.source}));
    }
    let r = resolve_window(&opt, &tz, now_ms);
    let mut current = Value::Null;
    if let (Some(ts), Some(first)) = (r.trip_start_ms, wins.first())
        && let Some(a) = first.arrival_ms
        && a > now_ms
        && a > ts
    {
        current = json!({"depMs": num(ts), "retMs": num(a), "tripPct": num(r.prev_trip.unwrap_or(0.0)), "minPct": 0, "src": "current"});
        trips.insert(0, current.clone());
    }
    json!({"trips": trips, "current": current})
}

/// Die gerade gültige Abfahrt (und Ankunft) aus der Config (Node `resolveEvDeparture`).
pub fn resolve_ev_departure(cfg: &Value, now_ms: f64) -> Value {
    let opt = optimizer_of(cfg);
    let tz = timezone_of(cfg);
    let mode = mode_of(&opt);
    let value = target_value_or(&opt, None);
    let weekly_enabled = g(&opt, "evDepartureEnabled") == Some(&Value::Bool(true));
    let (_, once_at) = once_times(&opt);
    let once_coming = once_at.is_finite() && once_at - DEPARTURE_LEAD_MS > now_ms;
    let mut base = Map::new();
    for (k, v) in [
        ("enabled", json!(weekly_enabled || once_coming)),
        ("weeklyEnabled", json!(weekly_enabled)),
        ("departureAt", Value::Null),
        ("source", Value::Null),
        ("arrivalAt", Value::Null),
        ("arrivalSource", Value::Null),
        ("tripStartAt", Value::Null),
        ("day", Value::Null),
        ("tripSocPct", json!(0)),
        ("prevTripSocPct", json!(0)),
        ("targetSocPct", Value::Null),
        ("ownTarget", json!(false)),
        ("mode", json!(mode)),
        ("value", onum(value)),
        ("timeZone", json!(tz)),
    ] {
        base.insert(k.into(), v);
    }
    if !(weekly_enabled || once_coming) {
        base.insert("reason".into(), json!("aus"));
        return Value::Object(base);
    }
    let Some(pct) =
        tsp(Some(mode), value.unwrap_or(0.0), num_or(g(&opt, "evCapacityWh"), 50000.0), to_number(g(&opt, "evConsumptionKwhPer100km")))
    else {
        base.insert("reason".into(), json!("Ziel nicht berechenbar"));
        return Value::Object(base);
    };
    let popt = planning_opt(&opt);
    let r = resolve_window(&popt, &tz, now_ms);
    let trip_start_at = r.trip_start_ms.map(iso_of);
    let prev_trip = max(0.0, r.prev_trip.unwrap_or(0.0));
    let Some(w) = r.window else {
        base.insert("tripStartAt".into(), ostr(trip_start_at));
        base.insert("prevTripSocPct".into(), num(prev_trip));
        base.insert("targetSocPct".into(), num(pct));
        base.insert("reason".into(), json!("keine Abfahrt geplant"));
        return Value::Object(base);
    };
    let own = w.min.map(|m| max(0.0, min(100.0, math_round(m))));
    base.insert("departureAt".into(), json!(iso_of(w.departure_ms)));
    base.insert("source".into(), json!(w.source));
    base.insert("arrivalAt".into(), ostr(w.arrival_ms.map(iso_of)));
    base.insert("arrivalSource".into(), json!(w.arrival_source));
    base.insert("tripStartAt".into(), ostr(trip_start_at));
    base.insert("day".into(), json!(w.day));
    base.insert("tripSocPct".into(), num(max(0.0, w.trip.unwrap_or(0.0))));
    base.insert("prevTripSocPct".into(), num(prev_trip));
    base.insert("ownTarget".into(), json!(own.is_some()));
    base.insert("targetSocPct".into(), num(own.unwrap_or(pct)));
    Value::Object(base)
}

/// Einmalige Abfahrt bzw. Ankunft für die Oberfläche (Node `describeEvOnce`).
pub fn describe_ev_once(cfg: &Value, now_ms: f64) -> Value {
    let opt = optimizer_of(cfg);
    let tz = timezone_of(cfg);
    let weekly_enabled = g(&opt, "evDepartureEnabled") == Some(&Value::Bool(true));
    let popt = planning_opt(&opt);
    let gone = |ms: f64| ms - DEPARTURE_LEAD_MS <= now_ms;
    let mut out = json!({
        "enabled": weekly_enabled, "weeklyEnabled": weekly_enabled, "leadMinutes": num(DEPARTURE_LEAD_MS / 60_000.0),
        "unplugWindowMinutes": num(ONCE_UNPLUG_WINDOW_MS / 60_000.0), "departure": null, "arrival": null,
    });
    let (once_dep, once_at) = once_times(&opt);
    if once_dep.is_finite() {
        let plan = effective_plan(&popt);
        let pick = superseded_window(&plan, &tz, once_dep);
        let active = !gone(once_at);
        let once_min = pct_or_null(g(&opt, "evDepartureOnceMinSocPct"));
        let once_trip = pct_or_null(g(&opt, "evDepartureOnceTripSocPct"));
        let fallback = fallback_target(&opt);
        let mut weekly_before = 0;
        let mut next_weekly_at = Value::Null;
        if active {
            let mut t = now_ms;
            for _ in 0..64 {
                let Some(w) = resolve_window(&popt, &tz, t).window else { break };
                if w.source == Some("once") || w.departure_ms >= once_dep {
                    break;
                }
                if next_weekly_at.is_null() {
                    next_weekly_at = iso_opt(w.departure_ms);
                }
                weekly_before += 1;
                t = w.departure_ms - DEPARTURE_LEAD_MS + 1.0;
            }
        }
        let target = once_min.or(pick.as_ref().and_then(|p| p.min)).or(fallback);
        let target_from = if once_min.is_some() {
            "once"
        } else if pick.as_ref().is_some_and(|p| p.min.is_some()) {
            "weekly"
        } else {
            "default"
        };
        let replaces = pick.as_ref().map_or(
            Value::Null,
            |p| json!({"day": p.day, "departureAt": iso_opt(p.departure_ms), "arrivalAt": iso_opt(p.arrival_ms.unwrap_or(f64::NAN))}),
        );
        out["departure"] = json!({
            "at": iso_opt(once_dep),
            "leftAt": if once_at != once_dep { iso_opt(once_at) } else { Value::Null },
            "state": if active { "active" } else { "ended" },
            "effective": active,
            "minSocPct": onum(once_min),
            "tripSocPct": onum(once_trip),
            "targetSocPct": onum(target),
            "targetFrom": target_from,
            "replaces": replaces,
            "weeklyBefore": weekly_before,
            "nextWeeklyAt": next_weekly_at,
        });
    }
    let once_arr = parse_ms(g(&opt, "evArrivalOnce"));
    if once_arr.is_finite() {
        let w = resolve_window(&popt, &tz, now_ms).window;
        let active = w.is_some_and(|w| w.arrival_source == Some("once") && w.arrival_ms == Some(once_arr));
        let state = if active {
            "active"
        } else if once_arr <= now_ms {
            "ended"
        } else {
            "pending"
        };
        out["arrival"] = json!({"at": iso_opt(once_arr), "state": state, "effective": active});
    }
    out
}

fn with(opt: &Value, patch: &Map<String, Value>) -> Value {
    let mut m = opt.as_object().cloned().unwrap_or_default();
    for (k, v) in patch {
        m.insert(k.clone(), v.clone());
    }
    Value::Object(m)
}

fn clear_dep() -> Map<String, Value> {
    let Value::Object(m) =
        json!({"evDepartureOnce": "", "evDepartureOnceMinSocPct": null, "evDepartureOnceTripSocPct": null, "evDepartureOnceLeftAt": ""})
    else {
        unreachable!()
    };
    m
}

/// Abgelaufene Einmal-Ziele abräumen (Node `evOnceCleanupPatch`): Patch für `optimizer.*`, leer = nichts zu tun.
pub fn ev_once_cleanup_patch(cfg: &Value, now_ms: f64) -> Value {
    let base = optimizer_of(cfg);
    let opt = planning_opt(&base);
    let tz = timezone_of(cfg);
    let gone = |ms: f64| ms - DEPARTURE_LEAD_MS <= now_ms;
    let same = |a: &Value, b: &Value| resolve_window(a, &tz, now_ms) == resolve_window(b, &tz, now_ms);
    let mut patch = Map::new();
    let dep_raw = trim(&str_or_empty(g(&opt, "evDepartureOnce"))).to_string();
    let (once_dep, once_at) = once_times(&opt);
    let extras = pct_or_null(g(&opt, "evDepartureOnceMinSocPct")).is_some()
        || pct_or_null(g(&opt, "evDepartureOnceTripSocPct")).is_some()
        || !trim(&str_or_empty(g(&opt, "evDepartureOnceLeftAt"))).is_empty();
    if !dep_raw.is_empty() && !once_dep.is_finite() {
        patch.extend(clear_dep());
    } else if dep_raw.is_empty() && extras {
        patch.insert("evDepartureOnceMinSocPct".into(), Value::Null);
        patch.insert("evDepartureOnceTripSocPct".into(), Value::Null);
        patch.insert("evDepartureOnceLeftAt".into(), json!(""));
    } else if once_at.is_finite() && gone(once_at) {
        let without = with(&opt, &clear_dep());
        let no_weekly = resolve_window(&without, &tz, now_ms).window.is_none();
        if no_weekly || now_ms - once_at >= 7.0 * DAY_MS || same(&opt, &without) {
            patch.extend(clear_dep());
        }
    }
    let cur = with(&opt, &patch);
    let arr_raw = trim(&str_or_empty(g(&opt, "evArrivalOnce"))).to_string();
    let once_arr = parse_str_ms(&arr_raw);
    if !arr_raw.is_empty() && !once_arr.is_finite() {
        patch.insert("evArrivalOnce".into(), json!(""));
    } else if once_arr.is_finite() && once_arr <= now_ms {
        let mut m = Map::new();
        m.insert("evArrivalOnce".into(), json!(""));
        if same(&cur, &with(&cur, &m)) {
            patch.insert("evArrivalOnce".into(), json!(""));
        }
    }
    Value::Object(patch)
}

/// Abstecken zur Abfahrt (Node `evOnceUnplugPatch`): `{evDepartureOnceLeftAt}` oder `{}`.
pub fn ev_once_unplug_patch(cfg: &Value, now_ms: f64) -> Value {
    let (once_dep, once_at) = once_times(&optimizer_of(cfg));
    if !once_dep.is_finite() || once_at != once_dep || once_dep - DEPARTURE_LEAD_MS <= now_ms || once_dep - now_ms > ONCE_UNPLUG_WINDOW_MS {
        return json!({});
    }
    json!({"evDepartureOnceLeftAt": iso_of((now_ms / 60_000.0).floor() * 60_000.0)})
}

// ── Eingaben prüfen ──────────────────────────────────────────────────────────

/// `parseIsoOrEmpty`: `Ok('')`, `Ok(ISO)` oder `Err`.
fn parse_iso_or_empty(v: Option<&Value>) -> Result<String, ()> {
    let s = str_or_empty(v);
    let s = trim(&s);
    if s.is_empty() {
        return Ok(String::new());
    }
    let ms = parse_str_ms(s);
    if ms.is_finite() { Ok(iso_of(ms)) } else { Err(()) }
}

fn err(msg: String) -> Value {
    json!({"ok": false, "error": msg})
}

fn time_field(e: &Value, k: &str) -> Result<String, ()> {
    let raw = match g(e, k) {
        None | Some(Value::Null) => String::new(),
        v => trim(&to_js_string(v)).to_string(),
    };
    if !raw.is_empty() && !hhmm_ok(&raw) {
        return Err(());
    }
    Ok(if raw.is_empty() { raw } else { pad5(&raw) })
}

fn is_obj(e: &Value) -> bool {
    e.is_object() || e.is_array()
}

fn parse_weekly_plan(list: Option<&Value>, prefix: &str) -> Result<Value, Value> {
    let Some(Value::Array(list)) = list.filter(|l| l.as_array().is_some_and(|a| a.len() <= 7)) else {
        return Err(err(format!("{prefix}.weeklyPlan must be a list of up to 7 days")));
    };
    let mut days: Vec<i64> = Vec::new();
    let mut rows = Vec::new();
    for (i, e) in list.iter().enumerate() {
        let p = format!("{prefix}.weeklyPlan[{i}]");
        if !is_obj(e) {
            return Err(err(format!("{p} must be an object")));
        }
        let day = match is_week_day(to_number(g(e, "day"))) {
            Some(d) if !days.contains(&d) => d,
            _ => return Err(err(format!("{p}.day must be a unique weekday 1..7"))),
        };
        let mut times = Vec::new();
        for k in ["arrival", "departure"] {
            match time_field(e, k) {
                Ok(t) => times.push(t),
                Err(()) => return Err(err(format!("{p}.{k} must be HH:MM or empty"))),
            }
        }
        if !times[0].is_empty() && times[1].is_empty() {
            return Err(err(format!("{p}.departure is required with an arrival")));
        }
        let mut row = Map::new();
        row.insert("day".into(), json!(day));
        row.insert("arrival".into(), json!(times[0]));
        row.insert("departure".into(), json!(times[1]));
        for k in ["minSocPct", "tripSocPct"] {
            if !has(e, k) {
                continue;
            }
            let v = num_or_null(g(e, k));
            if present(g(e, k)) && v.is_none_or(|v| !(0.0..=100.0).contains(&v)) {
                return Err(err(format!("{p}.{k} must be 0..100 or empty")));
            }
            row.insert(k.into(), onum(v));
        }
        let target_value = num_or_null(g(e, "targetValue"));
        if present(g(e, "targetValue")) && target_value.is_none_or(|v| !(0.0..=2000.0).contains(&v)) {
            return Err(err(format!("{p}.targetValue must be 0..2000 or empty")));
        }
        let commute = num_or_null(g(e, "commuteKm"));
        if present(g(e, "commuteKm")) && commute.is_none_or(|v| !(0.0..=1000.0).contains(&v)) {
            return Err(err(format!("{p}.commuteKm must be 0..1000 or empty")));
        }
        if !row.contains_key("minSocPct")
            && let Some(tv) = target_value
        {
            row.insert("targetValue".into(), num(tv));
        }
        if !row.contains_key("minSocPct") && !row.contains_key("targetValue") {
            row.insert("minSocPct".into(), Value::Null);
        }
        if !row.contains_key("tripSocPct") {
            row.insert("tripSocPct".into(), Value::Null);
        }
        days.push(day);
        rows.push(Value::Object(row));
    }
    Ok(Value::Array(rows))
}

fn parse_weekly_departures(list: Option<&Value>, prefix: &str) -> Result<Vec<Dep>, Value> {
    let too_many = || err(format!("{prefix}.weeklyDepartures must be a list of up to {MAX_WEEKLY_DEPARTURES} departures"));
    let Some(Value::Array(list)) = list else { return Err(too_many()) };
    if list.len() > MAX_WEEKLY_DEPARTURES + 7 {
        return Err(too_many());
    }
    let with_dep = list
        .iter()
        .filter(|e| {
            is_obj(e) && {
                let d = match g(e, "departure") {
                    None | Some(Value::Null) => String::new(),
                    v => to_js_string(v),
                };
                !trim(&d).is_empty()
            }
        })
        .count();
    if with_dep > MAX_WEEKLY_DEPARTURES {
        return Err(too_many());
    }
    let mut rows = Vec::new();
    for (i, e) in list.iter().enumerate() {
        let p = format!("{prefix}.weeklyDepartures[{i}]");
        if !is_obj(e) {
            return Err(err(format!("{p} must be an object")));
        }
        let Some(day) = is_week_day(to_number(g(e, "day"))) else {
            return Err(err(format!("{p}.day must be a weekday 1..7")));
        };
        let mut times = Vec::new();
        for k in ["departure", "homeFrom"] {
            match time_field(e, k) {
                Ok(t) => times.push(t),
                Err(()) => return Err(err(format!("{p}.{k} must be HH:MM or empty"))),
            }
        }
        let (departure, home_from) = (times[0].clone(), times[1].clone());
        if !home_from.is_empty() && departure.is_empty() {
            return Err(err(format!("{p}.departure is required with homeFrom")));
        }
        if present(g(e, "homeFromPrevDay")) && !g(e, "homeFromPrevDay").is_some_and(Value::is_boolean) {
            return Err(err(format!("{p}.homeFromPrevDay must be true, false or empty")));
        }
        let prev = if home_from.is_empty() {
            false
        } else {
            match g(e, "homeFromPrevDay") {
                Some(Value::Bool(b)) => *b,
                _ => default_prev_str(&home_from, &departure),
            }
        };
        if !home_from.is_empty() && !prev && min_of_day_str(&home_from) >= min_of_day_str(&departure) {
            return Err(err(format!("{p}.homeFrom must be before the departure on the same day")));
        }
        let mut vals = [None, None];
        for (j, k) in ["minSocPct", "tripSocPct"].into_iter().enumerate() {
            let v = num_or_null(g(e, k));
            if present(g(e, k)) && v.is_none_or(|v| !(0.0..=100.0).contains(&v)) {
                return Err(err(format!("{p}.{k} must be 0..100 or empty")));
            }
            vals[j] = v;
        }
        rows.push(Dep { day, departure, min: vals[0], trip: vals[1], home_from, prev });
    }
    // Erneut normalisieren wie Node (`normalizeDepartureRows(rows)` → `normalizeDeparture` je Zeile).
    let as_value = deps_value(&rows);
    Ok(normalize_rows(&as_value))
}

fn set_weekly(patch: &mut Map<String, Value>, rows: &[Dep]) {
    let mirror = Value::Array(legacy_from_deps(rows).0);
    let key = legacy_plan_key(&mirror, &json!({}));
    patch.insert("evWeeklyDepartures".into(), deps_value(rows));
    patch.insert("evWeeklyPlan".into(), mirror);
    patch.insert("evWeeklyPlanKey".into(), json!(key));
}

/// Eingaben für Wochenplan, Abfahrt + Ziel prüfen (Node `parseEvDeparturePatch`): `{ok: true, patch}` oder
/// `{ok: false, error, code?}`.
pub fn parse_ev_departure_patch(d: &Value, prefix: &str, opt: &Value, now_ms: Option<f64>) -> Value {
    match parse_patch(d, prefix, opt, now_ms) {
        Ok(patch) => json!({"ok": true, "patch": patch}),
        Err(e) => e,
    }
}

fn parse_patch(d: &Value, prefix: &str, opt: &Value, now_ms: Option<f64>) -> Result<Map<String, Value>, Value> {
    if !is_obj(d) {
        return Err(err(format!("{prefix} must be an object")));
    }
    let mut patch = Map::new();
    if has(d, "enabled") {
        patch.insert("evDepartureEnabled".into(), json!(g(d, "enabled") == Some(&Value::Bool(true))));
    }
    if has(d, "time") {
        let t = to_js_string(g(d, "time"));
        if !hhmm_ok(&t) {
            return Err(err(format!("{prefix}.time must be HH:MM")));
        }
        patch.insert("evDepartureTime".into(), json!(pad5(&t)));
    }
    if has(d, "days") {
        let Some(Value::Array(a)) = g(d, "days") else { return Err(err(format!("{prefix}.days must be a list of 1..7"))) };
        let mut seen: Vec<f64> = Vec::new();
        for x in a {
            let n = to_number(Some(x));
            if !seen.iter().any(|s| *s == n || (s.is_nan() && n.is_nan())) {
                seen.push(n);
            }
        }
        let mut days: Vec<i64> = seen.into_iter().filter(|x| x.fract() == 0.0 && (1.0..=7.0).contains(x)).map(|x| x as i64).collect();
        days.sort_unstable();
        patch.insert("evDepartureDays".into(), json!(days));
    }
    parse_weekly_fields(&mut patch, d, prefix, opt)?;
    if g(d, "migrationSeen") == Some(&Value::Bool(true))
        && let Some(m) = g(opt, "evWeeklyMigration").filter(|m| is_obj(m))
    {
        let mut nm = match m {
            Value::Object(o) => o.clone(),
            Value::Array(a) => a.iter().enumerate().map(|(i, v)| (i.to_string(), v.clone())).collect(),
            _ => Map::new(),
        };
        nm.insert("seen".into(), json!(true));
        patch.insert("evWeeklyMigration".into(), Value::Object(nm));
    }
    parse_once_fields(&mut patch, d, prefix, opt, now_ms)?;
    parse_limit_fields(&mut patch, d, prefix)?;
    Ok(patch)
}

/// Wochenplan: neue Abfahrtsliste, alter Wochenplan (wird migriert) oder Zeit/Tage allein (Plan verwerfen).
fn parse_weekly_fields(patch: &mut Map<String, Value>, d: &Value, prefix: &str, opt: &Value) -> Result<(), Value> {
    if has(d, "weeklyDepartures") {
        let rows = parse_weekly_departures(g(d, "weeklyDepartures"), prefix)?;
        set_weekly(patch, &rows);
    } else if has(d, "weeklyPlan") {
        let mut conv = opt.as_object().cloned().unwrap_or_default();
        for (k, key) in
            [("targetMode", "evTargetMode"), ("capacityWh", "evCapacityWh"), ("consumptionKwhPer100km", "evConsumptionKwhPer100km")]
        {
            if let Some(v) = d.as_object().and_then(|m| m.get(k)) {
                conv.insert(key.into(), v.clone());
            }
        }
        let conv = Value::Object(conv);
        let wp = parse_weekly_plan(g(d, "weeklyPlan"), prefix)?;
        let plan = migrate_weekly_plan_rows(&wp, &conv);
        let stored = g(opt, "evWeeklyDepartures").filter(|v| v.is_array()).map(normalize_rows);
        let with_trip = g(d, "weeklyPlan").and_then(Value::as_array).is_some_and(|a| a.iter().any(|e| is_obj(e) && has(e, "tripSocPct")));
        match stored {
            Some(st) if same_legacy_plan(&plan, &Value::Array(legacy_from_deps(&st).0), &conv, with_trip) => set_weekly(patch, &st),
            _ => {
                let rows = departures_from_legacy_inner(&plan, &conv, true, true).0;
                set_weekly(patch, &rows);
            }
        }
    } else if has(d, "time") || has(d, "days") {
        patch.insert("evWeeklyPlan".into(), Value::Null);
        patch.insert("evWeeklyDepartures".into(), Value::Null);
        patch.insert("evWeeklyPlanKey".into(), Value::Null);
    }
    Ok(())
}

/// Einmal-Abfahrt und Einmal-Ankunft: ISO-Zeit oder leer; Zeitpunkte in der Vergangenheit nur bei geänderten Werten abweisen.
fn parse_once_fields(patch: &mut Map<String, Value>, d: &Value, prefix: &str, opt: &Value, now_ms: Option<f64>) -> Result<(), Value> {
    let check_past = now_ms.is_some_and(f64::is_finite);
    let now = now_ms.unwrap_or(f64::NAN);
    let stored = |v: Option<&Value>| parse_iso_or_empty(v).unwrap_or_default();
    if has(d, "once") {
        let Ok(once) = parse_iso_or_empty(g(d, "once")) else {
            return Err(err(format!("{prefix}.once must be an ISO date time or empty")));
        };
        let old = stored(g(opt, "evDepartureOnce"));
        if check_past && !once.is_empty() && once != old && parse_str_ms(&once) - DEPARTURE_LEAD_MS <= now {
            return Err(json!({
                "ok": false,
                "error": format!("{prefix}.once must be more than {} min in the future", number_to_string(DEPARTURE_LEAD_MS / 60_000.0)),
                "code": "once_in_past",
            }));
        }
        patch.insert("evDepartureOnce".into(), json!(once));
        if once != old {
            patch.insert("evDepartureOnceLeftAt".into(), json!(""));
        }
    }
    if has(d, "arrivalOnce") {
        let Ok(once) = parse_iso_or_empty(g(d, "arrivalOnce")) else {
            return Err(err(format!("{prefix}.arrivalOnce must be an ISO date time or empty")));
        };
        if check_past && !once.is_empty() && once != stored(g(opt, "evArrivalOnce")) && parse_str_ms(&once) <= now {
            return Err(
                json!({"ok": false, "error": format!("{prefix}.arrivalOnce must be in the future"), "code": "arrival_once_in_past"}),
            );
        }
        patch.insert("evArrivalOnce".into(), json!(once));
    }
    Ok(())
}

/// Zahlenfelder mit Grenzen: Einmal-Ziele, Max-Ladestand, Wertmarge, Pendelstrecke, Zielmodus/-wert, Verbrauch.
fn parse_limit_fields(patch: &mut Map<String, Value>, d: &Value, prefix: &str) -> Result<(), Value> {
    for (k, key) in [("onceMinSocPct", "evDepartureOnceMinSocPct"), ("onceTripSocPct", "evDepartureOnceTripSocPct")] {
        if !has(d, k) {
            continue;
        }
        let v = num_or_null(g(d, k));
        if present(g(d, k)) && v.is_none_or(|v| !(0.0..=100.0).contains(&v)) {
            return Err(err(format!("{prefix}.{k} must be 0..100 or empty")));
        }
        patch.insert(key.into(), onum(v));
    }
    if has(d, "maxSocPct") {
        let v = num_or_null(g(d, "maxSocPct"));
        if present(g(d, "maxSocPct")) && v.is_none_or(|v| !(10.0..=100.0).contains(&v)) {
            return Err(err(format!("{prefix}.maxSocPct must be 10..100 or empty")));
        }
        patch.insert("evMaxSocPct".into(), onum(v.map(math_round)));
    }
    let blank = |v: Option<&Value>| matches!(v, Some(Value::Null)) || v == Some(&Value::String(String::new()));
    if has(d, "valueMarginCt") {
        let v = to_number(g(d, "valueMarginCt"));
        if blank(g(d, "valueMarginCt")) || !v.is_finite() || !(0.0..=50.0).contains(&v) {
            return Err(err(format!("{prefix}.valueMarginCt must be 0..50")));
        }
        patch.insert("evValueMarginCt".into(), num(v));
    }
    if has(d, "commuteKm") {
        let v = to_number(g(d, "commuteKm"));
        if blank(g(d, "commuteKm")) || !v.is_finite() || !(0.0..=1000.0).contains(&v) {
            return Err(err(format!("{prefix}.commuteKm must be 0..1000")));
        }
        patch.insert("evCommuteKm".into(), num(v));
    }
    if has(d, "targetMode") {
        let Some(m) = g(d, "targetMode").and_then(Value::as_str).filter(|m| TARGET_MODES.contains(m)) else {
            return Err(err(format!("{prefix}.targetMode must be percent|kwh|km")));
        };
        patch.insert("evTargetMode".into(), json!(m));
    }
    if has(d, "targetValue") {
        let v = to_number(g(d, "targetValue"));
        if !v.is_finite() || !(0.0..=2000.0).contains(&v) {
            return Err(err(format!("{prefix}.targetValue must be 0..2000")));
        }
        patch.insert("evTargetValue".into(), num(v));
    }
    if has(d, "consumptionKwhPer100km") {
        let v = to_number(g(d, "consumptionKwhPer100km"));
        if !v.is_finite() || !(5.0..=60.0).contains(&v) {
            return Err(err(format!("{prefix}.consumptionKwhPer100km must be 5..60")));
        }
        patch.insert("evConsumptionKwhPer100km".into(), num(v));
    }
    Ok(())
}

/// Vorschau eines noch nicht gespeicherten Entwurfs (Node `previewEvDeparture`): `{ok, resolved, once, capacityWh}`
/// oder der Fehler aus [`parse_ev_departure_patch`]. `capacity_wh`: `None` = nicht angegeben.
pub fn preview_ev_departure(cfg: &Value, departure: &Value, now_ms: f64, capacity_wh: Option<&Value>) -> Value {
    let opt = optimizer_of(cfg);
    let patch = match parse_patch(departure, "departure", &opt, Some(now_ms)) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let mut optimizer = opt.as_object().cloned().unwrap_or_default();
    optimizer.extend(patch);
    let cap = to_number(capacity_wh);
    if cap.is_finite() && cap > 0.0 {
        optimizer.insert("evCapacityWh".into(), num(cap));
    }
    let capacity = num_or(optimizer.get("evCapacityWh"), 50000.0);
    let mut next = cfg.as_object().cloned().unwrap_or_default();
    next.insert("optimizer".into(), Value::Object(optimizer));
    let next = Value::Object(next);
    json!({"ok": true, "resolved": resolve_ev_departure(&next, now_ms), "once": describe_ev_once(&next, now_ms), "capacityWh": num(capacity)})
}

/// E-Auto-Plan aus den EOS-Slots für die Leitstand-Kachel (Node `summarizeEvPlan`). `opts` = Node-Optionsobjekt
/// `{maxChargeW, slotMinutes?, nowMs?, departureAt?, targetSocPct?, horizonMs?}`; ohne `nowMs` gilt `now_ms`.
pub fn summarize_ev_plan(rows: &Value, opts: &Value, now_ms: f64) -> Value {
    let slot_minutes_raw = g(opts, "slotMinutes").cloned().unwrap_or(json!(15));
    let slot_minutes = to_number(Some(&slot_minutes_raw));
    let now = match g(opts, "nowMs") {
        None => now_ms,
        v => to_number(v),
    };
    let departure_at = g(opts, "departureAt");
    let target = match g(opts, "targetSocPct") {
        None => Some(&Value::Null),
        v => v,
    };
    let horizon = match g(opts, "horizonMs") {
        None => 24.0 * 3_600_000.0,
        v => to_number(v),
    };
    let max_w = {
        let x = to_number(g(opts, "maxChargeW"));
        if x.is_nan() || x == 0.0 { 0.0 } else { x }
    };
    let slot_ms = slot_minutes * 60_000.0;
    let dep_ms = parse_ms(departure_at);
    let end_ms = if dep_ms.is_finite() { max(now + horizon, dep_ms + 3_600_000.0) } else { now + horizon };
    struct S {
        ts: f64,
        power: Option<f64>,
        soc: Option<f64>,
    }
    let empty = Vec::new();
    let mut slots: Vec<S> = rows
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|r| {
            let ts = date_parse(&to_js_string(g(r, "ts_utc"))).map_or(f64::NAN, |x| x as f64);
            let f = match g(r, "evChargeFactor") {
                None | Some(Value::Null) => f64::NAN,
                v => to_number(v),
            };
            let power = f.is_finite().then(|| {
                let p = math_round(f * max_w);
                if p > 0.0 { p } else { 0.0 }
            });
            let soc = match g(r, "evSocPct") {
                None | Some(Value::Null) => None,
                v => Some(to_number(v)).filter(|x| x.is_finite()),
            };
            S { ts, power, soc }
        })
        .filter(|s| s.ts.is_finite() && s.ts + slot_ms > now && s.ts < end_ms)
        .collect();
    slots.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
    let has_ev = slots.iter().any(|s| s.power.is_some() || s.soc.is_some());
    let until_dep: Vec<&S> = slots.iter().filter(|s| !dep_ms.is_finite() || s.ts < dep_ms).collect();
    let energy_wh = until_dep.iter().fold(0.0, |a, s| a + s.power.unwrap_or(0.0) * slot_minutes / 60.0);
    let mut soc_at_departure = None;
    if dep_ms.is_finite() {
        soc_at_departure = slots.iter().find(|s| s.ts <= dep_ms && dep_ms < s.ts + slot_ms).and_then(|s| s.soc);
    }
    let mut target_reached_at = Value::Null;
    let t = to_number(target);
    if t.is_finite()
        && let Some(hit) = until_dep.iter().find(|s| s.soc.is_some_and(|x| x >= t))
    {
        target_reached_at = json!(iso_of(hit.ts));
    }
    struct W {
        start: f64,
        end: f64,
        max_w: f64,
        wh: f64,
    }
    let mut windows: Vec<W> = Vec::new();
    for s in &until_dep {
        let Some(p) = s.power.filter(|p| *p > 0.0) else { continue };
        match windows.last_mut() {
            Some(last) if last.end == s.ts => {
                last.end = s.ts + slot_ms;
                last.max_w = max(last.max_w, p);
                last.wh += p * slot_minutes / 60.0;
            }
            _ => windows.push(W { start: s.ts, end: s.ts + slot_ms, max_w: p, wh: p * slot_minutes / 60.0 }),
        }
    }
    json!({
        "hasEv": has_ev,
        "slotMinutes": slot_minutes_raw,
        "slots": slots.iter().map(|s| json!({"ts": iso_of(s.ts), "powerW": onum(s.power), "socPct": onum(s.soc)})).collect::<Vec<_>>(),
        "energyKwh": num(math_round(energy_wh / 100.0) / 10.0),
        "socAtDeparture": onum(soc_at_departure),
        "targetReachedAt": target_reached_at,
        "windows": windows.iter().map(|w| json!({
            "start": iso_of(w.start), "end": iso_of(w.end), "maxW": num(w.max_w), "kwh": num(math_round(w.wh / 100.0) / 10.0),
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uhrzeit_und_regex() {
        assert_eq!(parse_time_str("7:05"), Some((7, 5)));
        assert_eq!(parse_time_str("24:00"), None);
        assert!(hhmm_ok("07:30") && hhmm_ok("7:30") && hhmm_ok("23:59") && !hhmm_ok("24:00") && !hhmm_ok(" 7:30"));
        assert_eq!(pad5("7:30"), "07:30");
    }

    #[test]
    fn zeitzone_berlin() {
        // 2026-03-29 02:30 gibt es nicht → 03:30 MESZ = 01:30Z (zwei Schritte wie Node).
        let ms = zoned_to_utc_ms(2026.0, 11.0, 12.0, 7.0, 0.0, "Europe/Berlin");
        assert_eq!(iso_of(ms), "2026-11-12T06:00:00.000Z");
    }
}

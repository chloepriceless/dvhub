//! `migrateEvWeeklyPlan(raw)` (config-model.js:6653 @ 8c0f34ea) mit den Bausteinen aus
//! `services/optimizer/ev-departure.js` @ 8c0f34ea: `migrateWeeklyConfig`, `targetSocPct`,
//! `migrateWeeklyPlanRows`, `departuresFromLegacy` (mit Bereinigung), `legacyFromDepartures`,
//! `normalizeDepartureRows`, `legacyPlanKey`.
//!
//! Seit T-0427 ist die Zeile des E-Auto-Wochenplans der Tag der **Abfahrt** (`evWeeklyDepartures`). Ein alter
//! Plan (`evWeeklyPlan`, Zeile = Tag der Ankunft, Ziel `targetValue` in der Einheit von `evTargetMode`) wird
//! beim Laden einmal umgerechnet; der alte Plan bleibt als Sicherung in `evWeeklyMigration.previous`.
//! `evWeeklyPlan` wird danach immer im alten Format mitgeschrieben (Rückweg 1.0.9). Danach das allgemeine
//! Ziel: in kWh/km einmalig in %.
//!
//! Läuft wie in Node beim Laden **und** Speichern (`sanitizeRawConfig`). `now_ms` ersetzt `Date.now()` für
//! `evWeeklyMigration.at`.

use crate::js::{self, num, number_to_string, prop, string_to_number, to_js_string, to_number, truthy};
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};

const TARGET_MODES: &[&str] = &["percent", "kwh", "km"];
const DAY_NAMES: [&str; 7] = ["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag", "Sonntag"];
const COUNT_WORDS: [&str; 5] = ["", "eine", "zwei", "drei", "vier"];
/// `HELPER_ARRIVAL_MAX_MIN` / `HELPER_ARRIVAL_BEFORE_MIN`.
const HELPER_ARRIVAL_MAX_MIN: i64 = 120;
const HELPER_ARRIVAL_BEFORE_MIN: i64 = 12 * 60;

/// `migrateEvWeeklyPlan(raw)`: Wochenplan umrechnen, danach das allgemeine Ziel in kWh/km einmalig in %.
pub(crate) fn migrate_ev_weekly_plan(raw: &mut Map<String, Value>, now_ms: i64) {
    let Some(Value::Object(opt)) = raw.get_mut("optimizer") else { return };
    // Object.assign(opt, patch): vorhandene Schlüssel behalten ihren Platz, neue kommen hinten an.
    for (k, v) in migrate_weekly_config(opt, now_ms) {
        opt.insert(k, v);
    }
    let mode = match opt.get("evTargetMode") {
        Some(Value::String(m)) if m == "kwh" || m == "km" => m.clone(),
        _ => return,
    };
    if js::nullish(opt.get("evTargetValue")) {
        return;
    }
    let pct = target_soc_pct(&mode, opt.get("evTargetValue"), capacity_wh(opt), consumption(opt));
    if let Some(p) = pct {
        opt.insert("evTargetMode".into(), Value::String("percent".into()));
        opt.insert("evTargetValue".into(), num(p));
    }
}

/// `Number(opt.evCapacityWh) || 50000`.
fn capacity_wh(opt: &Map<String, Value>) -> f64 {
    or_default(to_number(opt.get("evCapacityWh")), 50_000.0)
}

/// `Number(opt.evConsumptionKwhPer100km) || 18`.
fn consumption(opt: &Map<String, Value>) -> f64 {
    or_default(to_number(opt.get("evConsumptionKwhPer100km")), 18.0)
}

/// `x || d` für Zahlen (0, -0 und NaN sind falsy).
fn or_default(x: f64, d: f64) -> f64 {
    if x.is_nan() || x == 0.0 { d } else { x }
}

/// `targetSocPct({ mode, value, capacityWh, consumptionKwhPer100km })`: Ziel in % aus %, kWh oder km;
/// `None` = nicht berechenbar.
pub(crate) fn target_soc_pct(mode: &str, value: Option<&Value>, capacity_wh: f64, consumption_kwh_per_100km: f64) -> Option<f64> {
    let v = to_number(value);
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    let pct = match mode {
        "percent" => v,
        "kwh" if capacity_wh > 0.0 => (v * 1000.0 / capacity_wh) * 100.0,
        "km" if capacity_wh > 0.0 && consumption_kwh_per_100km > 0.0 => {
            ((v * consumption_kwh_per_100km / 100.0) * 1000.0 / capacity_wh) * 100.0
        }
        _ => return None,
    };
    // Math.max(0, Math.min(100, Math.round(pct))); pct ist hier nie NaN.
    let r = math_round(pct);
    Some(if r > 100.0 {
        100.0
    } else if r < 0.0 {
        0.0
    } else {
        r + 0.0
    })
}

// ---------------------------------------------------------------------------------------------
// Kleine Helfer (ev-departure.js)

/// `parseTime(value)` für einen schon gelesenen Text: `^(\d{1,2}):(\d{2})$` nach `trim`, Stunde ≤ 23, Minute ≤ 59.
fn parse_time_str(s: &str) -> Option<i64> {
    let t = js::trim(s);
    let (h, m) = t.split_once(':')?;
    let digits = |x: &str, lo: usize, hi: usize| (lo..=hi).contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit());
    if !digits(h, 1, 2) || !digits(m, 2, 2) {
        return None;
    }
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    if h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

/// `parseTime(value)` für einen JSON-Wert: `String(value || '')`.
fn parse_time(v: Option<&Value>) -> Option<i64> {
    parse_time_str(&if truthy(v) { to_js_string(v) } else { String::new() })
}

/// `parseTime(v) ? pad5(String(v).trim()) : ''`.
fn time_str(v: Option<&Value>) -> String {
    if parse_time(v).is_none() {
        return String::new();
    }
    let s = to_js_string(v);
    let t = js::trim(&s);
    // padStart(5, '0'): t ist hier ASCII („H:MM“ oder „HH:MM“).
    format!("{}{t}", "0".repeat(5usize.saturating_sub(t.len())))
}

/// `minOfDay(t)`.
fn min_of_day(t: &str) -> Option<i64> {
    parse_time_str(t)
}

/// `numOrNull(v)`: nur echte Zahlen bzw. Zahlen als Text.
fn num_or_null(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()),
        Some(Value::String(s)) if !js::trim(s).is_empty() => Some(string_to_number(s)).filter(|x| x.is_finite()),
        _ => None,
    }
}

/// `pctOrNull(v)`: Zahl in [0, 100] oder `None`.
fn pct_or_null(v: Option<&Value>) -> Option<f64> {
    num_or_null(v).filter(|n| (0.0..=100.0).contains(n))
}

/// `Number(e?.day)`, nur wenn es ein Wochentag 1…7 ist (`WEEK_DAYS.includes`).
fn week_day(e: &Value) -> Option<u8> {
    let d = to_number(prop(Some(e), "day"));
    (d.fract() == 0.0 && (1.0..=7.0).contains(&d)).then_some(d as u8)
}

fn next_day_of(d: u8) -> u8 {
    d % 7 + 1
}

fn prev_day_of(d: u8) -> u8 {
    (d + 5) % 7 + 1
}

fn day_name(d: u8) -> &'static str {
    DAY_NAMES[usize::from(d - 1)]
}

fn opt_num(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

// ---------------------------------------------------------------------------------------------
// Altes Format (Zeile = Ankunftstag)

/// Eine Zeile von `migrateWeeklyPlanRows`: `{ day, arrival, departure, minSocPct, tripSocPct }`.
#[derive(Debug, Clone)]
struct LegacyRow {
    day: u8,
    arrival: String,
    departure: String,
    min_soc_pct: Option<f64>,
    trip_soc_pct: Option<f64>,
}

/// `migrateWeeklyPlanRows(list, opt)`: immer 7 Zeilen; `targetValue` (Einheit `evTargetMode`) wird
/// `minSocPct`, wenn die Zeile kein eigenes `minSocPct` hat.
fn migrate_weekly_plan_rows(list: Option<&Value>, opt: &Map<String, Value>) -> Vec<LegacyRow> {
    let rows: &[Value] = match list {
        Some(Value::Array(a)) => a,
        _ => &[],
    };
    let mut by_day: [Option<&Map<String, Value>>; 7] = [None; 7];
    for e in rows {
        // Ein gültiger Tag setzt ein Objekt voraus (Arrays und Grundwerte haben kein `day`).
        let (Some(day), Value::Object(m)) = (week_day(e), e) else { continue };
        by_day[usize::from(day - 1)].get_or_insert(m);
    }
    let mode = match opt.get("evTargetMode") {
        Some(Value::String(m)) if TARGET_MODES.contains(&m.as_str()) => m.as_str(),
        _ => "percent",
    };
    let (cap, cons) = (capacity_wh(opt), consumption(opt));
    (1..=7u8)
        .map(|day| {
            let Some(e) = by_day[usize::from(day - 1)] else {
                return LegacyRow { day, arrival: String::new(), departure: String::new(), min_soc_pct: None, trip_soc_pct: None };
            };
            let min_soc_pct = if e.contains_key("minSocPct") {
                pct_or_null(e.get("minSocPct"))
            } else if num_or_null(e.get("targetValue")).is_some() {
                target_soc_pct(mode, e.get("targetValue"), cap, cons)
            } else {
                None
            };
            LegacyRow {
                day,
                arrival: time_str(e.get("arrival")),
                departure: time_str(e.get("departure")),
                min_soc_pct,
                trip_soc_pct: pct_or_null(e.get("tripSocPct")),
            }
        })
        .collect()
}

/// `departsNextDay(entry)`: mit Ankunft und Abfahrt nicht nach ihr (20:00 → 05:00).
fn departs_next_day(e: &LegacyRow) -> bool {
    matches!((min_of_day(&e.departure), min_of_day(&e.arrival)), (Some(d), Some(a)) if d <= a)
}

/// `isHelperArrival(arrival, departure)`.
fn is_helper_arrival(arrival: &str, departure: &str) -> bool {
    let (Some(a), Some(d)) = (min_of_day(arrival), min_of_day(departure)) else { return false };
    if a < d {
        return false;
    }
    a == d || (a - d < HELPER_ARRIVAL_MAX_MIN && a < HELPER_ARRIVAL_BEFORE_MIN)
}

/// `legacyPlanKey(list, opt)`: FNV-1a über Zeiten und gerundetes Ziel je Zeile.
fn legacy_plan_key(list: Option<&Value>, opt: &Map<String, Value>) -> String {
    let s = migrate_weekly_plan_rows(list, opt)
        .iter()
        .map(|r| {
            let pct = r.min_soc_pct.map_or_else(String::new, |p| number_to_string(math_round(p)));
            format!("{}|{}|{}|{pct}", r.day, r.arrival, r.departure)
        })
        .collect::<Vec<_>>()
        .join(";");
    let mut h: u32 = 0x811c_9dc5;
    for c in s.encode_utf16() {
        h ^= u32::from(c);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

/// `sameLegacyPlan(a, b, opt)` (ohne Fahrt-Vergleich): gleiche Zeiten, Ziel gerundet.
fn same_legacy_plan(a: Option<&Value>, b: Option<&Value>, opt: &Map<String, Value>) -> bool {
    let x = migrate_weekly_plan_rows(a, opt);
    let y = migrate_weekly_plan_rows(b, opt);
    let pct = |v: Option<f64>| v.map(math_round);
    x.iter().zip(&y).all(|(r, s)| r.arrival == s.arrival && r.departure == s.departure && pct(r.min_soc_pct) == pct(s.min_soc_pct))
}

// ---------------------------------------------------------------------------------------------
// Neues Format (Zeile = Abfahrtstag)

/// `{ day, departure, minSocPct, tripSocPct, homeFrom, homeFromPrevDay }`.
#[derive(Debug, Clone)]
struct Departure {
    day: u8,
    departure: String,
    min_soc_pct: Option<f64>,
    trip_soc_pct: Option<f64>,
    home_from: String,
    home_from_prev_day: bool,
}

impl Departure {
    fn empty(day: u8) -> Self {
        Departure {
            day,
            departure: String::new(),
            min_soc_pct: None,
            trip_soc_pct: None,
            home_from: String::new(),
            home_from_prev_day: false,
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "day": self.day,
            "departure": self.departure,
            "minSocPct": opt_num(self.min_soc_pct),
            "tripSocPct": opt_num(self.trip_soc_pct),
            "homeFrom": self.home_from,
            "homeFromPrevDay": self.home_from_prev_day,
        })
    }
}

/// `defaultHomeFromPrevDay(homeFrom, departure)`.
fn default_home_from_prev_day(home_from: &str, departure: &str) -> bool {
    let Some(h) = min_of_day(home_from) else { return false };
    min_of_day(departure).is_none_or(|d| h >= d)
}

/// `normalizeDeparture(e)`.
fn normalize_departure(e: &Value) -> Option<Departure> {
    let day = week_day(e)?;
    let departure = time_str(prop(Some(e), "departure"));
    let home_from = time_str(prop(Some(e), "homeFrom"));
    let home_from_prev_day = !home_from.is_empty()
        && match prop(Some(e), "homeFromPrevDay") {
            Some(Value::Bool(b)) => *b,
            _ => default_home_from_prev_day(&home_from, &departure),
        };
    Some(Departure {
        day,
        departure,
        min_soc_pct: pct_or_null(prop(Some(e), "minSocPct")),
        trip_soc_pct: pct_or_null(prop(Some(e), "tripSocPct")),
        home_from,
        home_from_prev_day,
    })
}

/// `normalizeDepartureRows(list)` für JSON-Zeilen.
fn normalize_departure_values(list: Option<&Value>) -> Vec<Departure> {
    let rows = match list {
        Some(Value::Array(a)) => a.iter().filter_map(normalize_departure).collect(),
        _ => Vec::new(),
    };
    normalize_departure_rows(rows)
}

/// `normalizeDepartureRows(list)` für schon normalisierte Zeilen (dort ist `normalizeDeparture` die
/// Identität): Mo…So, je Tag nach Uhrzeit, bei gleicher Uhrzeit „zuhause ab Vortag“ zuerst; ein Tag ohne
/// Abfahrt hat genau eine leere Zeile.
fn normalize_departure_rows(rows: Vec<Departure>) -> Vec<Departure> {
    let mut out = Vec::with_capacity(rows.len().max(7));
    for day in 1..=7u8 {
        let mut with_dep: Vec<&Departure> = rows.iter().filter(|r| r.day == day && !r.departure.is_empty()).collect();
        // Stabil sortiert: bei Gleichstand bleibt die Eingabereihenfolge (Node: Index i).
        with_dep.sort_by_key(|r| (min_of_day(&r.departure), !r.home_from_prev_day));
        if with_dep.is_empty() {
            out.push(Departure::empty(day));
        } else {
            out.extend(with_dep.into_iter().cloned());
        }
    }
    out
}

/// Ein Hinweis in `evWeeklyMigration.notes`.
struct Note {
    kind: &'static str,
    day: u8,
    text: String,
}

/// `departuresFromLegacy(list, opt)` mit Bereinigung (`dropHelperArrivals`, `attachOrphanArrivals`), wie die
/// Config-Migration sie aufruft.
fn departures_from_legacy(list: Option<&Value>, opt: &Map<String, Value>) -> (Vec<Departure>, Vec<Note>) {
    let legacy = migrate_weekly_plan_rows(list, opt);
    let mut rows: Vec<(Departure, u8)> = Vec::new();
    let mut notes = Vec::new();
    let mut orphans: Vec<&LegacyRow> = Vec::new();
    for e in &legacy {
        if e.departure.is_empty() {
            if !e.arrival.is_empty() {
                orphans.push(e);
            }
            continue;
        }
        let mut day = e.day;
        let mut home_from = String::new();
        let mut home_from_prev_day = false;
        // Vorrang bei gleicher Abfahrt: die Zeile vom Vortag (Folgetag-Abfahrt) kam in der alten Auflösung zuerst.
        let rank = if departs_next_day(e) { 0 } else { 1 };
        if !e.arrival.is_empty() {
            if departs_next_day(e) {
                day = next_day_of(e.day);
                home_from_prev_day = true;
            }
            home_from = e.arrival.clone();
            if home_from_prev_day && is_helper_arrival(&e.arrival, &e.departure) {
                notes.push(Note {
                    kind: "helper",
                    day,
                    text: format!(
                        "{}: Die Ankunft {} war nur dafür da, dass die Abfahrt auf {} {} fällt — entfernt. Die Abfahrt steht jetzt bei {}.",
                        day_name(e.day),
                        e.arrival,
                        day_name(day),
                        e.departure,
                        day_name(day)
                    ),
                });
                home_from = String::new();
                home_from_prev_day = false;
            }
        }
        let dep = Departure {
            day,
            departure: e.departure.clone(),
            min_soc_pct: e.min_soc_pct,
            trip_soc_pct: e.trip_soc_pct,
            home_from,
            home_from_prev_day,
        };
        rows.push((dep, rank));
    }
    for o in orphans {
        let a = min_of_day(&o.arrival);
        let mut cand: Vec<usize> = (0..rows.len())
            .filter(|&i| {
                let r = &rows[i].0;
                let d = min_of_day(&r.departure);
                (r.day == o.day && d > a) || (r.day == next_day_of(o.day) && d <= a)
            })
            .collect();
        cand.sort_by_key(|&i| (rows[i].0.day != o.day, min_of_day(&rows[i].0.departure)));
        match cand.first().copied() {
            Some(i) if rows[i].0.home_from.is_empty() => {
                let next = &mut rows[i].0;
                next.home_from = o.arrival.clone();
                next.home_from_prev_day = next.day != o.day;
                notes.push(Note {
                    kind: "orphan-attached",
                    day: next.day,
                    text: format!(
                        "{}: Ankunft {} ohne Abfahrt — jetzt „zuhause ab“ der Abfahrt {} {}.",
                        day_name(o.day),
                        o.arrival,
                        day_name(next.day),
                        next.departure
                    ),
                });
            }
            _ => notes.push(Note {
                kind: "orphan-dropped",
                day: o.day,
                text: format!(
                    "{}: Ankunft {} ohne Abfahrt hat bisher nichts bewirkt und passt zu keiner Abfahrt — entfernt.",
                    day_name(o.day),
                    o.arrival
                ),
            }),
        }
    }
    // Dieselbe Abfahrt zweimal ist eine Abfahrt; es gilt die, die die alte Auflösung zuerst nahm (Vortag zuerst).
    rows.sort_by_key(|(_, rank)| *rank);
    let mut kept: Vec<Departure> = Vec::with_capacity(rows.len());
    for (r, _) in rows {
        let Some(first) = kept.iter_mut().find(|f| f.day == r.day && f.departure == r.departure) else {
            kept.push(r);
            continue;
        };
        let target =
            first.min_soc_pct.map_or_else(|| "der Standard-Ladestand".to_string(), |p| format!("mindestens {} %", number_to_string(p)));
        let home = if first.home_from.is_empty() { String::new() } else { format!(" (zuhause ab {})", first.home_from) };
        notes.push(Note {
            kind: "duplicate",
            day: r.day,
            text: format!(
                "{} {} stand zweimal im Plan — es gilt wie bisher {target}{home}; die zweite ist entfernt.",
                day_name(r.day),
                r.departure
            ),
        });
        if first.home_from.is_empty() && !r.home_from.is_empty() {
            first.home_from = r.home_from;
            first.home_from_prev_day = r.home_from_prev_day;
        }
    }
    let normalized = normalize_departure_rows(kept);
    for day in 1..=7u8 {
        let same: Vec<&str> = normalized.iter().filter(|r| r.day == day && !r.departure.is_empty()).map(|r| r.departure.as_str()).collect();
        if same.len() < 2 {
            continue;
        }
        let count = COUNT_WORDS.get(same.len()).map_or_else(|| same.len().to_string(), |w| (*w).to_string());
        notes.push(Note {
            kind: "twice",
            day,
            text: format!(
                "{}: {count} Abfahrten ({}) — sie kamen aus zwei Zeilen des alten Plans. Bitte prüfen, ob alle gemeint sind.",
                day_name(day),
                same.join(" und ")
            ),
        });
    }
    (normalized, notes)
}

/// `legacyFromDepartures(list).rows`: Abfahrten → altes Format (7 Zeilen
/// `{ day, arrival, departure, minSocPct, tripSocPct, targetValue, commuteKm }`), Verteilung per
/// vollständiger Suche wie in Node (meiste untergebracht, dann meiste „zuhause ab“ behalten, dann erster Platz).
fn legacy_from_departures(rows: Vec<Departure>) -> Vec<Value> {
    let items: Vec<Departure> = normalize_departure_rows(rows).into_iter().filter(|r| !r.departure.is_empty()).collect();
    // Je Abfahrt zwei Plätze (slot, arrival).
    let options: Vec<[(u8, String); 2]> = items
        .iter()
        .map(|r| {
            let own = r.day;
            let prev = prev_day_of(r.day);
            let h = min_of_day(&r.home_from);
            let d = min_of_day(&r.departure);
            let synthetic = (prev, r.departure.clone());
            match h {
                Some(h) if r.home_from_prev_day => {
                    [if Some(h) >= d { (prev, r.home_from.clone()) } else { synthetic }, (own, String::new())]
                }
                Some(h) if Some(h) < d => [(own, r.home_from.clone()), synthetic],
                _ => [(own, String::new()), synthetic],
            }
        })
        .collect();
    let mut search = Search { items: &items, options: &options, best_score: -1, best_pick: Vec::new(), used: [false; 8], pick: Vec::new() };
    search.walk(0, 0);
    let mut out: Vec<Value> = (1..=7u8)
        .map(|day| {
            json!({ "day": day, "arrival": "", "departure": "", "minSocPct": null, "tripSocPct": null, "targetValue": null, "commuteKm": null })
        })
        .collect();
    for (i, r) in items.iter().enumerate() {
        let Some(k) = search.best_pick[i] else { continue };
        let (slot, arrival) = &options[i][k];
        out[usize::from(slot - 1)] = json!({
            "day": slot,
            "arrival": arrival,
            "departure": r.departure,
            "minSocPct": opt_num(r.min_soc_pct),
            "tripSocPct": opt_num(r.trip_soc_pct),
            "targetValue": opt_num(r.min_soc_pct),
            "commuteKm": null,
        });
    }
    out
}

/// Die vollständige Suche aus `legacyFromDepartures` (gleiche Reihenfolge, gleiche Schranke, gleicher
/// Gleichstand-Sieger: der zuerst gefundene).
struct Search<'a> {
    items: &'a [Departure],
    options: &'a [[(u8, String); 2]],
    best_score: i64,
    best_pick: Vec<Option<usize>>,
    used: [bool; 8],
    pick: Vec<Option<usize>>,
}

impl Search<'_> {
    fn keeps(&self, i: usize, k: usize) -> bool {
        !self.items[i].home_from.is_empty() && self.options[i][k].1 == self.items[i].home_from
    }

    fn walk(&mut self, start: usize, score: i64) {
        let n = self.items.len();
        let mut i = start;
        // Abfahrten ohne freien Platz laufen in der Schleife weiter statt in einer tieferen Rekursion (Befund 16: eine riesige
        // Liste ließ den Stack überlaufen); Ergebnis und Reihenfolge der Suche bleiben dieselben.
        let mut skipped = 0;
        loop {
            if i == n {
                if score > self.best_score {
                    self.best_score = score;
                    self.best_pick = self.pick.clone();
                }
                break;
            }
            // obere Schranke: alle restlichen untergebracht, mit Ankunft, am ersten Platz
            if score + (n - i) as i64 * 111 <= self.best_score {
                break;
            }
            let mut placed = false;
            for k in 0..2 {
                let slot = usize::from(self.options[i][k].0);
                if self.used[slot] {
                    continue;
                }
                placed = true;
                self.used[slot] = true;
                self.pick.push(Some(k));
                let gain = 100 + if self.keeps(i, k) { 10 } else { 0 } + i64::from(k == 0);
                self.walk(i + 1, score + gain);
                self.pick.pop();
                self.used[slot] = false;
            }
            if placed {
                break;
            }
            self.pick.push(None);
            skipped += 1;
            i += 1;
        }
        for _ in 0..skipped {
            self.pick.pop();
        }
    }
}

/// `new Date(ms).toISOString()`.
fn iso_string(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, mo, d) = crate::normalize::civil_from_days(days);
    let year = if (0..=9999).contains(&y) { format!("{y:04}") } else { format!("{}{:06}", if y < 0 { '-' } else { '+' }, y.abs()) };
    format!("{year}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3_600_000, rem / 60_000 % 60, rem / 1000 % 60, rem % 1000)
}

fn notes_json(notes: Vec<Note>) -> Value {
    Value::Array(notes.into_iter().map(|n| json!({ "kind": n.kind, "day": n.day, "text": n.text })).collect())
}

/// `migrateWeeklyConfig(opt, { nowMs })`: der Patch für `optimizer.*` (Schlüssel in Node-Reihenfolge).
fn migrate_weekly_config(opt: &Map<String, Value>, now_ms: i64) -> Map<String, Value> {
    let has_new = matches!(opt.get("evWeeklyDepartures"), Some(Value::Array(_)));
    let has_old = matches!(opt.get("evWeeklyPlan"), Some(Value::Array(_)));
    let old = opt.get("evWeeklyPlan");
    // legacyPlanKey(mirror) mit der Vorgabe opt = {} (die Spiegelzeilen tragen minSocPct selbst).
    let empty = Map::new();
    let mut patch = Map::new();
    let rows_json = |rows: &[Departure]| Value::Array(rows.iter().map(Departure::to_json).collect());
    let from_legacy = |reason: &str, patch: &mut Map<String, Value>| {
        let (rows, notes) = departures_from_legacy(old, opt);
        let mirror = Value::Array(legacy_from_departures(rows.clone()));
        let key = legacy_plan_key(Some(&mirror), &empty);
        patch.insert("evWeeklyDepartures".into(), rows_json(&rows));
        patch.insert("evWeeklyPlan".into(), mirror);
        patch.insert("evWeeklyPlanKey".into(), Value::String(key));
        if migrate_weekly_plan_rows(old, opt).iter().any(|r| !r.departure.is_empty() || !r.arrival.is_empty()) {
            patch.insert(
                "evWeeklyMigration".into(),
                json!({
                    "at": iso_string(now_ms),
                    "reason": reason,
                    "seen": false,
                    "notes": notes_json(notes),
                    // JSON.parse(JSON.stringify(opt.evWeeklyPlan))
                    "previous": old.cloned().unwrap_or(Value::Null),
                }),
            );
        }
    };
    if has_new && old == Some(&Value::Null) {
        patch.insert("evWeeklyDepartures".into(), Value::Null);
        patch.insert("evWeeklyPlanKey".into(), Value::Null);
        return patch;
    }
    if has_new {
        let rows = normalize_departure_values(opt.get("evWeeklyDepartures"));
        let mirror = Value::Array(legacy_from_departures(rows.clone()));
        let key = match opt.get("evWeeklyPlanKey") {
            Some(Value::String(k)) if !k.is_empty() => Some(k.as_str()),
            _ => None,
        };
        let unchanged = !has_old || same_legacy_plan(old, Some(&mirror), opt) || key.is_some_and(|k| legacy_plan_key(old, opt) == k);
        if unchanged {
            patch.insert("evWeeklyDepartures".into(), rows_json(&rows));
            let key = legacy_plan_key(Some(&mirror), &empty);
            patch.insert("evWeeklyPlan".into(), mirror);
            patch.insert("evWeeklyPlanKey".into(), Value::String(key));
        } else {
            from_legacy("older-version", &mut patch);
        }
        return patch;
    }
    if has_old {
        from_legacy("legacy", &mut patch);
    }
    patch
}

#[cfg(test)]
mod tests {
    /// Befund 16 P1: sehr viele gültige Abfahrten dürfen den Stack nicht sprengen (Rekursionstiefe wuchs mit der Zeilenzahl).
    #[test]
    fn riesiger_wochenplan_ueberlaeuft_den_stack_nicht() {
        let rows: Vec<Departure> = (0..200_000)
            .map(|i| Departure {
                day: (i % 7) as u8 + 1,
                departure: format!("{:02}:{:02}", (i / 60) % 24, i % 60),
                min_soc_pct: None,
                trip_soc_pct: None,
                home_from: String::new(),
                home_from_prev_day: false,
            })
            .collect();
        let out = std::thread::Builder::new().stack_size(512 * 1024).spawn(move || legacy_from_departures(rows)).expect("Faden").join();
        assert_eq!(out.expect("kein Überlauf").len(), 7);
    }

    use super::*;

    #[test]
    fn ziel_wie_node() {
        // targetSocPct: kWh/km über Kapazität und Verbrauch, gerundet, auf [0, 100] begrenzt.
        assert_eq!(target_soc_pct("km", Some(&json!(120)), 60_000.0, 20.0), Some(40.0));
        assert_eq!(target_soc_pct("kwh", Some(&json!("30")), 50_000.0, 18.0), Some(60.0));
        assert_eq!(target_soc_pct("kwh", Some(&json!(500)), 50_000.0, 18.0), Some(100.0));
        assert_eq!(target_soc_pct("km", Some(&json!(-5)), 50_000.0, 18.0), None);
        assert_eq!(target_soc_pct("km", Some(&json!(10)), 50_000.0, 0.0), None);
        assert_eq!(target_soc_pct("liter", Some(&json!(10)), 50_000.0, 18.0), None);
        assert_eq!(target_soc_pct("percent", Some(&json!(12.5)), 0.0, 0.0), Some(13.0));
    }

    #[test]
    fn zeiten_wie_node() {
        assert_eq!(time_str(Some(&json!(" 7:30 "))), "07:30");
        assert_eq!(time_str(Some(&json!("24:00"))), "");
        assert_eq!(time_str(Some(&json!("7:5"))), "");
        assert_eq!(time_str(Some(&json!(["7:30"]))), "07:30");
        assert_eq!(time_str(Some(&json!(0))), "");
        assert_eq!(iso_string(1_762_776_000_000), "2025-11-10T12:00:00.000Z");
        assert_eq!(iso_string(-1), "1969-12-31T23:59:59.999Z");
    }
}

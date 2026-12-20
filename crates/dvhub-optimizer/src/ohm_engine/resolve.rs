//! EOS-Dokumente → Kern-Eingabe (OHMRAKEL Release fab6332f, `optimization/request/{request,devices,grid}.py`,
//! `devices/settings/{battery,inverter}*.py`, `devices/profile/*`, `optimization/reserve.py`), nur für die Teilmenge,
//! die DVhub schickt.
//!
//! Was außerhalb liegt, ist ein klarer Fehler [`Resolve::Unsupported`] statt einer stillen Abweichung: Haushaltsgeräte
//! und Wärmequellen (A-P09-9/-12 → GENETIC), Laufzeit-Prognosen im Lauf-Aufruf. Kennfelder mit Temperatur-/SoC-Abhängigkeit werden aufgelöst
//! (`batteryprofileruntime.py::reference_limit_lookup`). Der Kern bekommt dieselbe JSON-Form wie `ohmrakel-solve` (Schema 1), Zahlen als
//! Text wie die Brücke; [`crate::ohm_kernel::read_request`] liest sie.

use serde_json::{Map, Value, json};

use crate::tz;

/// Fehler der Auflösung.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolve {
    /// Teilmenge verlassen: der Lauf geht an GENETIC (A-P09-9/-12) bzw. scheitert mit diesem Grund.
    Unsupported(String),
    /// Wie Python `ValueError` (Lauf scheitert, 503 mit diesem Text).
    Invalid(String),
}

type R<T> = Result<T, Resolve>;

fn bad<T>(msg: impl Into<String>) -> R<T> {
    Err(Resolve::Invalid(msg.into()))
}
fn unsupported<T>(msg: impl Into<String>) -> R<T> {
    Err(Resolve::Unsupported(msg.into()))
}

/// Zahl als Text wie die Brücke (`repr`), für [`eos_ohmrakel::io::float`].
pub fn fl(x: f64) -> Value {
    if x.is_nan() {
        json!("NaN")
    } else if x.is_infinite() {
        json!(if x > 0.0 { "Infinity" } else { "-Infinity" })
    } else {
        Value::String(format!("{x:?}"))
    }
}
pub fn fls(xs: &[f64]) -> Value {
    Value::Array(xs.iter().map(|x| fl(*x)).collect())
}
fn opt_fl(x: Option<f64>) -> Value {
    x.map_or(Value::Null, fl)
}

// ── Konfiguration ───────────────────────────────────────────────────────────────────────────────

/// Pfad im zusammengesetzten Konfigurationsbaum.
pub fn at<'a>(tree: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut v = tree;
    for p in path {
        v = v.get(*p)?;
    }
    if v.is_null() { None } else { Some(v) }
}

fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}
fn int(v: Option<&Value>) -> Option<i64> {
    v.and_then(|x| x.as_i64().or_else(|| x.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)))
}
fn flag(v: Option<&Value>, default: bool) -> bool {
    v.and_then(Value::as_bool).unwrap_or(default)
}
fn floats_of(v: Option<&Value>) -> Option<Vec<f64>> {
    v?.as_array()?.iter().map(Value::as_f64).collect()
}

/// Erlaubte Felder je Gerät (was DVhub sendet, dazu die Reserve). Ein anderes Feld verlässt die Teilmenge.
const BATTERY_FIELDS: &[&str] = &[
    "device_id",
    "battery_profile",
    "profile_adjustment",
    // Python `BatteriesCommonSettings` hat dieses Feld nicht auf der Geräteebene (nur in
    // `profile_adjustment`); Pydantic-Default `extra='ignore'` (`core/pydantic.py`) nimmt
    // unbekannte Gerätefelder an und verwirft sie still. DVhub 1.1 sendet
    // `max_discharge_power_w` trotzdem auf der Geräteebene (z. B. `bat1` der
    // `kombi-netzgrenzen-77kwh`-Fälle): wie Python akzeptieren und verwerfen – kein Fehler,
    // keine Wirkung auf die Auflösung (die Grenze kommt aus `profile_adjustment`).
    "max_discharge_power_w",
    "min_charge_power_w",
    "charge_rates",
    "min_soc_percentage",
    "max_soc_percentage",
    "levelized_cost_of_storage_amt_kwh",
    "grid_export_rates",
    "pv_charge_switchable",
    // Früher DVhub (A-P09-39/40, eigenes Strecken und Platz schaffen), seit #1692 ersetzt: wird angenommen und ignoriert, damit ein
    // gespeicherter Abgleich älterer Stände nicht abgelehnt wird.
    "pv_charge_stretch",
    "grid_export_for_pv_room",
    "adapter_supports_discharge_limit",
    "adapter_supports_peak_shaving",
    // v0.4.2 (#1692): der Adapter des Akkus führt `pv_charge_limit_w` der Anweisungen aus.
    "adapter_supports_pv_charge_limit",
    "full_charge_soc_percentage",
    "full_charge_allow_grid",
    // Periodische Vollladung, 0974b4cc (Geräte-Felder von `BatteriesCommonSettings`,
    // `batterysettings.py:1189-1260`; aufgelöst in `full_charge_due`):
    // `full_charge_completion` soc|measurement, der Zähler `full_charge_completed_measurement_key`
    // (Default `<id>-full-charge-completed`, `batterysettings.py:1532-1556`) und die Halterei
    // `full_charge_hold_hours` / `full_charge_max_hold_hours` (Standard 12 h). `enforced_full_charge_deadline`
    // ist in Python kein Feld (nur die Funktion `fullcharge.py::enforced_full_charge_deadline`,
    // Mindestvorlauf): Pydantic verwirft unbekannte Gerätefelder (`extra='ignore'`, siehe
    // `max_discharge_power_w` oben), also auch hier annehmen und verwerfen.
    "full_charge_completion",
    "full_charge_completed_measurement_key",
    "full_charge_hold_hours",
    "full_charge_max_hold_hours",
    "enforced_full_charge_deadline",
    "reserve_soc_percentage",
    "reserve_soc_time_windows",
    // Weiche Reserve (A-P09-46, Feldname wie im Entwurf Akkudoktor-EOS #1689): `planning_floor` oder `window` (Vorgabe).
    "reserve_mode",
    "min_soc_deadline_datetime",
    "charge_start_datetime",
    "soc_value_steps",
    "min_soc_max_duration_h",
];
// `full_charge_interval_days`: `BatteryProfileAdjustment` (batterysettings.py:219-238), wie
// `full_charge_detect_percentage`; aufgelöst in `full_charge_due`.
const ADJUST_FIELDS: &[&str] =
    &["nominal_capacity_wh", "max_charge_power_w", "max_discharge_power_w", "full_charge_detect_percentage", "full_charge_interval_days"];
// Auf Geräte-Ebene hat `InverterCommonSettings` (`devices/settings/invertersettings.py`) nur
// `device_id`, `inverter_profile`, `profile_adjustment`, `dc_to_ac_efficiency_reference_load_fraction`,
// `battery_id`. Die ehemaligen Geräte-Ebene-Felder (vor Device-Profilen) verwirft Python aber
// nicht still: `devices/settings/formersettings.py::convert_former_device` verschiebt sie beim
// Laden der Konfiguration nach `profile_adjustment` (`FORMER_FIELDS["inverters"]`), ein
// widersprüchlicher Wert ist ein Fehler (siehe `FORMER_INVERTER_FIELDS` unten und
// `resolve_inverter`). Unbekannte Nicht-Former-Felder verwirft Pydantic (`extra='ignore'`) weiter;
// Wechselrichter-Geräte werden deshalb ohne Teilmenge-Prüfung aufgelöst.
const INVERTER_ADJUST_FIELDS: &[&str] = &[
    "nominal_power_w",
    "max_power_w",
    "max_ac_charge_power_w",
    "ac_to_dc_efficiency",
    "dc_to_ac_efficiency",
    "dc_to_ac_efficiency_curve",
    "ac_charge_limits_total_charge",
];
/// Ehemalige Geräte-Ebene-Felder von Wechselrichtern (`formersettings.py::FORMER_FIELDS["inverters"]`):
/// (Feld auf der Geräteebene, Feld in `profile_adjustment`, null-Wert ein Fehler). Die dritte
/// Spalte ist `true`, wenn der historische Default nicht None ist
/// (`ac_to_dc_efficiency`/`dc_to_ac_efficiency` = 1.0, `ac_charge_limits_total_charge` = False):
/// dann ist ein explizites `null` bei `convert_former_device` ein Fehler.
const FORMER_INVERTER_FIELDS: &[(&str, &str, bool)] = &[
    ("max_power_w", "nominal_power_w", false),
    ("max_ac_charge_power_w", "max_ac_charge_power_w", false),
    ("ac_to_dc_efficiency", "ac_to_dc_efficiency", true),
    ("dc_to_ac_efficiency", "dc_to_ac_efficiency", true),
    ("dc_to_ac_efficiency_curve", "dc_to_ac_efficiency_curve", false),
    ("ac_charge_limits_total_charge", "ac_charge_limits_total_charge", true),
];

fn only(obj: &Value, allowed: &[&str], what: &str) -> R<()> {
    if let Some(o) = obj.as_object() {
        for k in o.keys() {
            if !allowed.contains(&k.as_str()) && !o[k].is_null() {
                return unsupported(format!("{what}: Feld {k} gehört nicht zur DVhub-Teilmenge"));
            }
        }
    }
    Ok(())
}

// ── Zeitraster (`request/grid.py`) ──────────────────────────────────────────────────────────────

/// Zeitraster eines Laufs (Sekunden seit 1970).
#[derive(Debug, Clone)]
pub struct TimeGrid {
    pub interval: i64,
    pub start_s: i64,
    pub observation_ms: i64,
    pub origin_s: i64,
    pub first: usize,
    pub control: usize,
    pub requested_tail: usize,
    pub prediction_hours: i64,
    pub configured_tail: usize,
    pub tz: String,
}

impl TimeGrid {
    pub fn slot_duration_h(&self) -> f64 {
        self.interval as f64 / 3600.0
    }
    pub fn slots_per_hour(&self) -> i64 {
        3600 / self.interval
    }
    /// `first_slot_fraction`.
    pub fn first_slot_fraction(&self) -> f64 {
        let elapsed = (self.observation_ms - self.start_s * 1000) as f64 / 1000.0;
        if elapsed <= 0.0 || elapsed >= self.interval as f64 {
            return 1.0;
        }
        (self.interval as f64 - elapsed) / self.interval as f64
    }
    pub fn slot_start_s(&self, slot: i64) -> i64 {
        self.start_s + slot * self.interval
    }
    /// `slot_of`: Slot eines Zeitpunkts relativ zu Slot 0.
    pub fn slot_of(&self, moment_s: f64, round_up: bool) -> i64 {
        let exact = (moment_s - self.start_s as f64) / self.interval as f64;
        if round_up { (exact - 1e-9).ceil() as i64 } else { (exact + 1e-9).floor() as i64 }
    }
}

/// Örtliche Mitternacht (Sekunden) des Tages, in dem `utc_s` liegt.
fn local_midnight_s(utc_s: i64, tzname: &str) -> i64 {
    let date = tz::local_date(utc_s * 1000, tzname);
    tz::local_midnight(&date, tzname).map_or(utc_s - utc_s.rem_euclid(86_400), |(ms, _)| ms / 1000)
}

/// `EnergyManagement.set_start_datetime`: Beginn auf den Slot abgerundet (Sekunden ab örtlicher Mitternacht).
pub fn ems_start_s(now_ms: i64, interval: i64, tzname: &str) -> i64 {
    let ts = now_ms.div_euclid(1000);
    let midnight = local_midnight_s(ts, tzname);
    midnight + ((ts - midnight).div_euclid(interval)) * interval
}

pub fn build_time_grid(
    interval: i64,
    horizon_hours: i64,
    tail_hours: i64,
    prediction_hours: Option<i64>,
    start_s: i64,
    observation_ms: i64,
    tzname: &str,
) -> R<TimeGrid> {
    if interval != 900 && interval != 3600 {
        return bad(format!("The optimization interval must be 900 or 3600 s, not {interval}."));
    }
    let Some(prediction_hours) = prediction_hours.filter(|h| *h > 0) else {
        return bad("Configure a positive prediction horizon.");
    };
    let per_hour = 3600 / interval;
    let control = horizon_hours * per_hour;
    if control <= 0 {
        return bad("Forecast does not cover the positive control horizon.");
    }
    let budget = (prediction_hours * per_hour - control).max(0);
    let origin_s = local_midnight_s(start_s, tzname);
    Ok(TimeGrid {
        interval,
        start_s,
        observation_ms,
        origin_s,
        first: ((start_s - origin_s) / interval) as usize,
        control: control as usize,
        requested_tail: (tail_hours * per_hour).min(budget).max(0) as usize,
        prediction_hours,
        configured_tail: (tail_hours * per_hour).max(0) as usize,
        tz: tzname.to_string(),
    })
}

/// Ortszeit mit Versatz wie pendulum `isoformat()` (Mikrosekunden nur, wenn vorhanden).
pub fn local_iso(ms: i64, tzname: &str) -> String {
    let off = tz::offset_ms(ms, tzname);
    let local = crate::jsdate::iso(ms + off); // 2026-12-09T06:00:00.000Z
    let base = &local[..19];
    let frac = (ms + off).rem_euclid(1000);
    let om = off / 60_000;
    let sign = if om >= 0 { '+' } else { '-' };
    let a = om.abs();
    if frac == 0 {
        format!("{base}{sign}{:02}:{:02}", a / 60, a % 60)
    } else {
        format!("{base}.{:06}{sign}{:02}:{:02}", frac * 1000, a / 60, a % 60)
    }
}

/// Prognosereihen auf dem Raster (`Forecasts`).
#[derive(Debug, Clone)]
pub struct Forecasts {
    pub pv_wh: Vec<f64>,
    pub load_wh: Vec<f64>,
    pub price_per_wh: Vec<f64>,
    pub tariff_per_wh: Vec<f64>,
    pub control: usize,
    pub tail_limited_by: Vec<String>,
}

impl Forecasts {
    pub fn tail_slots(&self) -> usize {
        self.pv_wh.len() - self.control
    }
}

fn finite_prefix(values: &[f64], start: usize, limit: usize) -> usize {
    let end = values.len().min(limit);
    if start >= end {
        return end;
    }
    match values[start..end].iter().position(|v| !v.is_finite()) {
        Some(i) => start + i,
        None => end,
    }
}

/// Ende des Tails einer Reihe: vor dem ersten Slot ohne endlichen Wert oder, für PV und Last, mit negativem Wert
/// (EOS d461b80d `grid.py` `tail_end`).
fn tail_end(values: &[f64], nonnegative: bool, start: usize, stop: usize) -> usize {
    if !nonnegative {
        return finite_prefix(values, start, stop);
    }
    let checked: Vec<f64> = values.iter().map(|v| if *v < 0.0 { f64::NAN } else { *v }).collect();
    finite_prefix(&checked, start, stop)
}

/// `slice_forecasts`. Der Tail endet vor dem ersten Slot ohne endlichen Wert oder mit negativer PV oder Last.
pub fn slice_forecasts(grid: &TimeGrid, pv: Vec<f64>, load: Vec<f64>, prices: Vec<f64>, tariffs: Vec<f64>) -> R<Forecasts> {
    let stop = grid.first + grid.control + grid.requested_tail;
    let limiting: Vec<String> =
        [("load", &load, true), ("pv", &pv, true), ("import price", &prices, false), ("feed-in tariff", &tariffs, false)]
            .into_iter()
            .filter(|(_, v, nonnegative)| tail_end(v, *nonnegative, grid.first, stop) < stop)
            .map(|(n, _, _)| n.to_string())
            .collect();
    let length = pv.len().min(load.len()).min(prices.len()).min(tariffs.len());
    if length == 0 {
        return bad("Forecast series must be nonempty.");
    }
    let cut = |v: Vec<f64>| v[..length].to_vec();
    let (pv, load, prices, tariffs) = (cut(pv), cut(load), cut(prices), cut(tariffs));
    let (first, last) = (grid.first, grid.first + grid.control);
    if length < last {
        return bad("Forecast does not cover the positive control horizon.");
    }
    for (name, values) in [("PV", &pv), ("load", &load), ("prices", &prices), ("feed-in tariff", &tariffs)] {
        let missing: Vec<usize> = (first..last).filter(|i| !values[*i].is_finite()).collect();
        if let Some(m) = missing.first() {
            let left = grid.origin_s + *m as i64 * grid.interval;
            let right = left + grid.interval;
            return bad(format!(
                "Missing or invalid {name} within the control horizon. First invalid interval: [{}, {}); {} invalid interval(s).",
                local_iso(left * 1000, &grid.tz),
                local_iso(right * 1000, &grid.tz),
                missing.len()
            ));
        }
    }
    if [&pv, &load].iter().any(|v| v[first..last].iter().any(|x| *x < 0.0)) {
        return bad("PV and load energy must be nonnegative.");
    }
    let requested = grid.control + grid.requested_tail;
    let mut available = requested;
    for (values, nonnegative) in [(&load, true), (&pv, true), (&prices, false), (&tariffs, false)] {
        available = available.min(tail_end(values, nonnegative, first, stop) - first);
    }
    let tail = available.saturating_sub(grid.control);
    let stop = first + grid.control + tail;
    Ok(Forecasts {
        pv_wh: pv[first..stop].to_vec(),
        load_wh: load[first..stop].to_vec(),
        price_per_wh: prices[first..stop].to_vec(),
        tariff_per_wh: tariffs[first..stop].to_vec(),
        control: grid.control,
        tail_limited_by: limiting,
    })
}

// ── Kurven (`devices/profile/profilecurve.py`) ──────────────────────────────────────────────────

/// `PrecomputedCurve` (linear, außen gehalten).
#[derive(Debug, Clone)]
pub struct Curve {
    pub x: Vec<f64>,
    pub y: Vec<f64>,
    slopes: Vec<f64>,
    intercepts: Vec<f64>,
}

impl Curve {
    pub fn from_points(x: Vec<f64>, y: Vec<f64>) -> R<Curve> {
        if x.len() < 2 {
            return bad("a curve needs at least two breakpoints");
        }
        if x.windows(2).any(|w| w[1] <= w[0]) {
            return bad("x breakpoints must be strictly increasing");
        }
        if x.len() != y.len() {
            return bad("x and y must contain the same number of values");
        }
        let slopes: Vec<f64> = (0..x.len() - 1).map(|i| (y[i + 1] - y[i]) / (x[i + 1] - x[i])).collect();
        let intercepts = (0..slopes.len()).map(|i| y[i] - slopes[i] * x[i]).collect();
        Ok(Curve { x, y, slopes, intercepts })
    }
    pub fn lookup(&self, q: f64) -> R<f64> {
        if q < self.x[0] {
            return Ok(self.y[0]);
        }
        let n = self.x.len();
        if q > self.x[n - 1] {
            return Ok(self.y[n - 1]);
        }
        if q == self.x[n - 1] {
            return Ok(self.y[n - 1]);
        }
        // NaN (z. B. 0 W / 0 Wh) vergleicht nie: Python `bisect_right(x, nan)` gibt `len(x)`, der Index zeigt hinter die
        // Steigungen (`IndexError`, der Lauf scheitert); hier unterliefe `partition_point(..) - 1`.
        if q.is_nan() {
            return bad("tuple index out of range");
        }
        // bisect_right(x, q) - 1
        let idx = self.x.partition_point(|v| *v <= q) - 1;
        Ok(self.slopes[idx] * q + self.intercepts[idx])
    }
}

fn profile_curve(doc: Option<&Value>, xkey: &str, what: &str) -> R<Curve> {
    let Some(doc) = doc else { return unsupported(format!("{what}: Kurve fehlt")) };
    let interp = doc.get("interpolation").and_then(Value::as_str).unwrap_or("linear");
    let oor = doc.get("out_of_range_behavior").and_then(Value::as_str).unwrap_or("clamp_to_nearest");
    if interp != "linear" || oor != "clamp_to_nearest" {
        return unsupported(format!("{what}: nur lineare, außen gehaltene Kurven"));
    }
    let (Some(x), Some(y)) = (floats_of(doc.get(xkey)), floats_of(doc.get("efficiency"))) else {
        return unsupported(format!("{what}: Kurve unlesbar"));
    };
    Curve::from_points(x, y)
}

// ── Akku (`batteryresolution.py`, `batterysettings.py`) ─────────────────────────────────────────

struct BatteryProfile {
    limit_unit: String,
    charge_map: LimitMap,
    discharge_map: LimitMap,
    charge_cutoff: (f64, f64),
    discharge_cutoff: (f64, f64),
    max_charge_power_w: Option<f64>,
    max_discharge_power_w: Option<f64>,
    nominal_capacity_wh: Option<f64>,
    technical_min: f64,
    technical_max: f64,
    charge_eff: Curve,
    discharge_eff: Curve,
}

/// 2D-Kennfeld (Temperatur × SoC) eines Profils.
#[derive(Clone, Copy, PartialEq)]
enum LimitMapMode {
    /// Bilinear zwischen den Achsenpunkten (`interpolation: 'bilinear'`).
    Bilinear,
    /// Nächster Rasterpunkt (`interpolation: 'nearest'`).
    Nearest,
    /// Nur exakte Rasterpunkte (`interpolation: 'none'`).
    Exact,
}

struct LimitMap {
    temps: Vec<f64>,
    socs: Vec<f64>,
    values: Vec<Vec<f64>>,
    mode: LimitMapMode,
    /// `out_of_range_behavior: 'reject'`: Abfragen außerhalb der Achsen liefern `None`.
    reject: bool,
}

/// Python `_bracket` (`batteryprofileruntime.py`): (i_low, i_high, Anteil) von `x` auf der Achse.
fn bracket(axis: &[f64], x: f64) -> (usize, usize, f64) {
    if x <= axis[0] {
        return (0, 0, 0.0);
    }
    let last = axis.len() - 1;
    if x >= axis[last] {
        return (last, last, 0.0);
    }
    for i in 0..last {
        if axis[i] <= x && x <= axis[i + 1] {
            let frac = (x - axis[i]) / (axis[i + 1] - axis[i]);
            return (i, i + 1, frac);
        }
    }
    (last, last, 0.0)
}

impl LimitMap {
    /// `reference_limit_lookup` ohne die Hartsperren (prüft sie der Aufrufer, wie die
    /// richtungsspezifischen `reference_max_{charge,discharge}_crate`).
    fn lookup(&self, t: f64, soc: f64) -> Option<f64> {
        if self.reject
            && (!(self.temps[0] <= t && t <= self.temps[self.temps.len() - 1])
                || !(self.socs[0] <= soc && soc <= self.socs[self.socs.len() - 1]))
        {
            return None;
        }
        match self.mode {
            LimitMapMode::Bilinear => {
                let (t0, t1, tf) = bracket(&self.temps, t);
                let (s0, s1, sf) = bracket(&self.socs, soc);
                let v00 = self.values[t0][s0];
                let v01 = self.values[t0][s1];
                let v10 = self.values[t1][s0];
                let v11 = self.values[t1][s1];
                let v0 = v00 + (v01 - v00) * sf;
                let v1 = v10 + (v11 - v10) * sf;
                Some(v0 + (v1 - v0) * tf)
            }
            LimitMapMode::Nearest => {
                let ti = (0..self.temps.len()).min_by(|&a, &b| (self.temps[a] - t).abs().total_cmp(&(self.temps[b] - t).abs()))?;
                let si = (0..self.socs.len()).min_by(|&a, &b| (self.socs[a] - soc).abs().total_cmp(&(self.socs[b] - soc).abs()))?;
                Some(self.values[ti][si])
            }
            LimitMapMode::Exact => {
                let ti = self.temps.iter().position(|x| *x == t)?;
                let si = self.socs.iter().position(|x| *x == soc)?;
                Some(self.values[ti][si])
            }
        }
    }
}

/// Kennfeld des Dokuments lesen (`charge_limit_crate`/`discharge_limit_crate`); Abfrage nach
/// `reference_limit_lookup` (`batteryprofileruntime.py`).
fn limit_map(doc: &Value, key: &str, what: &str) -> R<LimitMap> {
    let temps = floats_of(doc.pointer("/axes/temperature_degC"))
        .filter(|a| a.len() >= 2)
        .ok_or_else(|| Resolve::Unsupported(format!("{what}: Temperaturachse fehlt")))?;
    let socs = floats_of(doc.pointer("/axes/soc_percent"))
        .filter(|a| a.len() >= 2)
        .ok_or_else(|| Resolve::Unsupported(format!("{what}: SoC-Achse fehlt")))?;
    let Some(rows) = doc.get(key).and_then(|m| m.get("values")).and_then(Value::as_array) else {
        return unsupported(format!("{what}: {key} fehlt"));
    };
    if rows.len() != temps.len() {
        return unsupported(format!("{what}: {key}: Zeilen != Temperaturachse"));
    }
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(cells) = row.as_array() else {
            return unsupported(format!("{what}: {key} mit Lücken"));
        };
        if cells.len() != socs.len() {
            return unsupported(format!("{what}: {key}: Spalten != SoC-Achse"));
        }
        let mut line = Vec::with_capacity(cells.len());
        for c in cells {
            let Some(x) = c.as_f64() else { return unsupported(format!("{what}: {key} mit Lücken")) };
            line.push(x);
        }
        values.push(line);
    }
    if values.iter().flatten().any(|x| *x < 0.0) {
        return unsupported(format!("{what}: {key} negativ"));
    }
    let interp = doc.get("interpolation").and_then(Value::as_str).unwrap_or("bilinear");
    let mode = match interp {
        "bilinear" => LimitMapMode::Bilinear,
        "nearest" => LimitMapMode::Nearest,
        "none" => LimitMapMode::Exact,
        other => return unsupported(format!("{what}: Interpolation {other}")),
    };
    let oor = doc.get("out_of_range_behavior").and_then(Value::as_str).unwrap_or("clamp_to_nearest");
    if !matches!(oor, "clamp_to_nearest" | "reject") {
        return unsupported(format!("{what}: out_of_range_behavior {oor}"));
    }
    Ok(LimitMap { temps, socs, values, mode, reject: oor == "reject" })
}

impl BatteryProfile {
    /// `reference_max_charge_crate`: Hartsperre der Richtung an exakter Temperatur, dann die
    /// kombinierte Hartsperre von `reference_limit_lookup`, dann die Kartenabfrage.
    fn max_charge_crate(&self, t: f64, soc: f64) -> Option<f64> {
        if !(self.charge_cutoff.0 <= t && t <= self.charge_cutoff.1) {
            return None;
        }
        let t_lo = self.charge_cutoff.0.min(self.discharge_cutoff.0);
        let t_hi = self.charge_cutoff.1.max(self.discharge_cutoff.1);
        if t < t_lo || t > t_hi {
            return None;
        }
        self.charge_map.lookup(t, soc)
    }

    /// `reference_max_discharge_crate`.
    fn max_discharge_crate(&self, t: f64, soc: f64) -> Option<f64> {
        if !(self.discharge_cutoff.0 <= t && t <= self.discharge_cutoff.1) {
            return None;
        }
        let t_lo = self.charge_cutoff.0.min(self.discharge_cutoff.0);
        let t_hi = self.charge_cutoff.1.max(self.discharge_cutoff.1);
        if t < t_lo || t > t_hi {
            return None;
        }
        self.discharge_map.lookup(t, soc)
    }
}

fn battery_profile(doc: &Value, what: &str) -> R<BatteryProfile> {
    let unit = doc.pointer("/units/limit").and_then(Value::as_str).unwrap_or("C-rate").to_string();
    if unit != "W" && unit != "C-rate" {
        return unsupported(format!("{what}: Einheit {unit}"));
    }
    // `full_charge_interval_days` im Profil ist die Quelle des Intervalls der periodischen
    // Vollladung (`resolve_full_charge`, `full_charge_due`); abgelehnt bleibt nur die Abregelung.
    if doc.get("power_derating").is_some_and(|v| !v.is_null()) {
        return unsupported(format!("{what}: Abregelung im Profil"));
    }
    // Betriebspunkt 25 °C / 50 %: Achsen und Grenzen müssen ihn enthalten, damit das Kennfeld gilt.
    let axis = |p: &str| floats_of(doc.pointer(p));
    let ok_axis = |a: Option<Vec<f64>>, lo: f64, hi: f64| a.is_some_and(|a| !a.is_empty() && a[0] <= lo && a[a.len() - 1] >= hi);
    if !ok_axis(axis("/axes/temperature_degC"), 25.0, 25.0) || !ok_axis(axis("/axes/soc_percent"), 0.0, 100.0) {
        return unsupported(format!("{what}: Achsen decken den Betriebspunkt nicht"));
    }
    for (k, lo) in [
        ("charge_allowed_below_degC", true),
        ("discharge_allowed_below_degC", true),
        ("charge_allowed_above_degC", false),
        ("discharge_allowed_above_degC", false),
    ] {
        if let Some(t) = num(doc.pointer(&format!("/hard_cutoffs/{k}")))
            && ((lo && t > 25.0) || (!lo && t < 25.0))
        {
            return unsupported(format!("{what}: Abschaltgrenze {k} am Betriebspunkt"));
        }
    }
    Ok(BatteryProfile {
        limit_unit: unit,
        charge_map: limit_map(doc, "charge_limit_crate", what)?,
        discharge_map: limit_map(doc, "discharge_limit_crate", what)?,
        charge_cutoff: (
            num(doc.pointer("/hard_cutoffs/charge_allowed_below_degC")).unwrap_or(f64::NEG_INFINITY),
            num(doc.pointer("/hard_cutoffs/charge_allowed_above_degC")).unwrap_or(f64::INFINITY),
        ),
        discharge_cutoff: (
            num(doc.pointer("/hard_cutoffs/discharge_allowed_below_degC")).unwrap_or(f64::NEG_INFINITY),
            num(doc.pointer("/hard_cutoffs/discharge_allowed_above_degC")).unwrap_or(f64::INFINITY),
        ),
        max_charge_power_w: num(doc.get("max_charge_power_w")),
        max_discharge_power_w: num(doc.get("max_discharge_power_w")),
        nominal_capacity_wh: num(doc.get("nominal_capacity_wh")),
        technical_min: num(doc.get("technical_min_soc_percent")).unwrap_or(0.0),
        technical_max: num(doc.get("technical_max_soc_percent")).unwrap_or(100.0),
        charge_eff: profile_curve(doc.get("charge_efficiency"), "c_rate", what)?,
        discharge_eff: profile_curve(doc.get("discharge_efficiency"), "c_rate", what)?,
    })
}

fn limited_power_w(limit: f64, p: &BatteryProfile, capacity: f64, profile_cap: Option<f64>, inst_cap: Option<f64>) -> f64 {
    let mut w = if p.limit_unit == "C-rate" { limit * capacity } else { limit };
    if let Some(c) = profile_cap {
        w = w.min(c);
    }
    if let Some(c) = inst_cap {
        w = w.min(c);
    }
    w
}

fn installation_cap(p: &BatteryProfile, adjusted: Option<f64>, profile_cap: Option<f64>) -> R<Option<f64>> {
    if adjusted.is_some() {
        return Ok(adjusted);
    }
    if p.nominal_capacity_wh.is_none() && profile_cap.is_none() {
        // Python `batteryresolution.py::_installation_cap_w`: ein generisches Profil (keine eigene
        // Nennkapazität) ohne eigene Leistungsgrenze bekommt die generische Vorgabe statt der
        // C-Rate – `BATTERY_GENERIC_MAX_CHARGE_POWER_W`/`BATTERY_GENERIC_MAX_DISCHARGE_POWER_W`
        // = `BATTERY_FALLBACK_MAX_CHARGE_POWER_W` = 5000 W.
        return Ok(Some(5000.0));
    }
    Ok(None)
}

/// Aufgelöster Speicher (`StorageParams`) plus, was der Auftrag sonst braucht.
#[derive(Debug, Clone)]
pub struct Storage {
    pub id: String,
    pub json: Map<String, Value>,
    pub capacity_wh: f64,
    pub initial_soc_pct: f64,
    pub min_soc_pct: f64,
    pub max_soc_pct: f64,
    pub max_charge_power_w: f64,
    pub max_discharge_power_w: f64,
    pub discharging_efficiency: f64,
    /// Bezugspunkt (`effective_*`): Lade-/Entladeleistung und Ladewirkungsgrad wie Python `BatteryOperatingParameters`.
    pub op_charge_w: f64,
    pub op_discharge_w: f64,
    pub charging_efficiency: f64,
    pub charge_rates: Vec<f64>,
    pub is_vehicle: bool,
    /// Min-SoC aus der Auflösung (Ziel eines Fahrzeugs).
    pub resolved_min_soc: f64,
}

fn charge_rates_of(v: Option<&Value>, what: &str) -> R<Vec<f64>> {
    let Some(v) = v else { return Ok(vec![0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0]) };
    let Some(mut r) = floats_of(Some(v)) else { return bad(format!("{what}: charge_rates must be numbers")) };
    if r.is_empty() {
        return bad("charge_rates must contain at least one value.");
    }
    if r.iter().any(|x| *x < 0.0 || *x > 1.0) {
        return bad("charge_rates must be within [0.0, 1.0].");
    }
    r.sort_by(f64::total_cmp);
    r.dedup_by(|a, b| a.to_bits() == b.to_bits());
    Ok(r)
}

/// Begrenzungskarte [W] je SoC 0..100 bei 25 °C, gegrenzt durch Profil- und Installationsgrenze (Lade- oder Entladerichtung).
fn power_limit_table(p: &BatteryProfile, discharge: bool, capacity: f64, inst_c: Option<f64>, inst_d: Option<f64>) -> Vec<f64> {
    (0..=100usize)
        .map(|soc| {
            let limit = if discharge { p.max_discharge_crate(25.0, soc as f64) } else { p.max_charge_crate(25.0, soc as f64) };
            let (cap, inst) = if discharge { (p.max_discharge_power_w, inst_d) } else { (p.max_charge_power_w, inst_c) };
            limit.map_or(0.0, |l| limited_power_w(l, p, capacity, cap, inst).max(0.0))
        })
        .collect()
}

/// Wirkungsgradkurve in 21 Stützstellen (Anteil der Maximalleistung → Wirkungsgrad); `null` ohne Leistung.
fn efficiency_curve(c: &Curve, max_w: f64, capacity: f64) -> R<Value> {
    if max_w <= 0.0 {
        return Ok(Value::Null);
    }
    Ok(Value::Array(
        (0..=20)
            .map(|i| {
                let f = i as f64 / 20.0;
                Ok(json!([fl(f), fl(c.lookup((f * max_w / capacity).abs())?)]))
            })
            .collect::<R<_>>()?,
    ))
}

#[allow(clippy::too_many_arguments)]
fn resolve_storage(
    dev: &Value,
    profiles: &Map<String, Value>,
    is_vehicle: bool,
    initial_soc: f64,
    reserve: Option<&ReserveIn>,
    // Importpreisreihe [EUR/Wh] ab Slot 0 (Python `self.import_price_per_wh`,
    // `request/request.py:141-149`: `forecasts.price_per_wh` aus `elecprice_marketprice_wh`);
    // leer ohne Preisreihe (wie `None` in `reserve_targets`).
    import_prices: &[f64],
) -> R<(Storage, Option<Value>)> {
    let id = dev.get("device_id").and_then(Value::as_str).unwrap_or_default().to_string();
    let what = format!("Gerät {id}");
    only(dev, BATTERY_FIELDS, &what)?;
    let adj = dev.get("profile_adjustment").cloned().unwrap_or(json!({}));
    only(&adj, ADJUST_FIELDS, &what)?;
    let name = dev.get("battery_profile").and_then(Value::as_str).unwrap_or("generic-lfp");
    let Some(doc) = profiles.get(&format!("battery/{name}")) else {
        return unsupported(format!("{what}: Akkuprofil {name} nicht gesendet"));
    };
    let p = battery_profile(doc, &what)?;
    // Kapazität
    let capacity = match num(adj.get("nominal_capacity_wh")) {
        Some(c) => c,
        None => match p.nominal_capacity_wh {
            Some(c) => c.round().max(1.0),
            None => return unsupported(format!("{what}: keine Kapazität")),
        },
    };
    let adj_charge = num(adj.get("max_charge_power_w"));
    let adj_discharge = num(adj.get("max_discharge_power_w"));
    let inst_c = installation_cap(&p, adj_charge, p.max_charge_power_w)?;
    let inst_d = installation_cap(&p, adj_discharge, p.max_discharge_power_w)?;
    // Tabellen: Python `resolve_battery_power_curves`/`_power_limit_table_w` – die Begrenzungskarte
    // bei 25 °C (`BATTERY_DEFAULT_TEMPERATURE_DEGC`; keine Temperaturmessung hier) je SoC 0..100,
    // gegrenzt durch Profil- und Installationsgrenze. `resolve_battery_parameters` wertet den
    // Bezugs-Betriebspunkt 50 % SoC aus – das ist die 50-%-Spalte der Tabelle.
    let limit_table = |discharge: bool| power_limit_table(&p, discharge, capacity, inst_c, inst_d);
    let charge_table = limit_table(false);
    let discharge_table = limit_table(true);
    let op_charge = charge_table[50];
    let op_discharge = discharge_table[50];
    let eff_at = |c: &Curve, power: f64| if power <= 0.0 { Ok(c.y[0]) } else { c.lookup(power / capacity) };
    let charging_eff = eff_at(&p.charge_eff, op_charge)?;
    let discharging_eff = eff_at(&p.discharge_eff, op_discharge)?;
    // SoC-Bereich
    let mut min_soc = int(dev.get("min_soc_percentage")).unwrap_or(0) as f64;
    let mut max_soc = int(dev.get("max_soc_percentage")).unwrap_or(100) as f64;
    if min_soc > max_soc {
        return bad("min_soc_percentage must be <= max_soc_percentage");
    }
    let (mut lo, mut hi) = (min_soc.max(p.technical_min.ceil()), max_soc.min(p.technical_max.floor()));
    if lo > hi {
        if !is_vehicle || p.technical_max > max_soc {
            return bad(format!(
                "Battery '{id}': the SoC range is empty: min_soc_percentage ... max_soc_percentage has nothing in common with the technical SoC bounds of the battery profile."
            ));
        }
        min_soc = 0.0;
        max_soc = 100.0;
        lo = min_soc.max(p.technical_min.ceil());
        hi = max_soc.min(p.technical_max.floor());
    }
    let max_charge = charge_table.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let mut sj = Map::new();
    sj.insert("capacity_wh".into(), fl(capacity));
    sj.insert("initial_soc_pct".into(), fl(initial_soc));
    sj.insert("min_soc_pct".into(), fl(if is_vehicle { 0.0 } else { lo }));
    sj.insert("max_soc_pct".into(), fl(hi));
    sj.insert("charging_efficiency".into(), fl(charging_eff));
    sj.insert("discharging_efficiency".into(), fl(discharging_eff));
    // EOS d461b80d `resolve_battery_power_curves`: auch wenn das Profil bei dieser Temperatur nicht laden lässt, gelten
    // die Tabellen (Laden 0 W ohne Wirkungsgradkurve); die Grenzen der Entladerichtung bleiben (vorher Betriebspunkt).
    let max_discharge = discharge_table.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let charging_curve = efficiency_curve(&p.charge_eff, max_charge, capacity)?;
    let discharging_curve = efficiency_curve(&p.discharge_eff, max_discharge, capacity)?;
    let (max_c, max_d) = (max_charge, max_discharge);
    sj.insert("max_charge_power_w".into(), fl(max_c));
    sj.insert("max_discharge_power_w".into(), fl(max_d));
    let lcos = if is_vehicle { 0.0 } else { num(dev.get("levelized_cost_of_storage_amt_kwh")).unwrap_or(0.0) };
    sj.insert("lcos_per_kwh".into(), fl(lcos));
    let rates = charge_rates_of(dev.get("charge_rates"), &what)?;
    // EOS d461b80d `to_storage_params`: Stufen, die das Gerät bei der höchsten Ladeleistung nicht unter
    // `min_charge_power_w` fahren kann, plant der Planer nicht (0 = nicht laden bleibt).
    let least_w = match dev.get("min_charge_power_w") {
        None => 50.0,
        Some(v) => num(Some(v)).filter(|w| *w != 0.0).unwrap_or(0.0),
    };
    let mut rates: Vec<f64> = rates.into_iter().filter(|r| *r == 0.0 || (max_c > 0.0 && r * max_c >= least_w - 1e-6)).collect();
    if rates.is_empty() {
        rates.push(0.0);
    }
    sj.insert("charge_rates".into(), fls(&rates));
    // Python `batterysettings.py:1393`: `peak_shaving=self.adapter_supports_peak_shaving and not is_vehicle`
    // (Feld-Default `False`, `batterysettings.py:370`).
    sj.insert("peak_shaving".into(), json!(flag(dev.get("adapter_supports_peak_shaving"), false) && !is_vehicle));
    sj.insert("charge_power_step_w".into(), Value::Null);
    sj.insert("charge_power_limit_w_by_soc".into(), fls(&charge_table));
    sj.insert("discharge_power_limit_w_by_soc".into(), fls(&discharge_table));
    sj.insert("charging_efficiency_curve".into(), charging_curve);
    sj.insert("discharging_efficiency_curve".into(), discharging_curve);
    sj.insert("is_vehicle".into(), json!(is_vehicle));
    sj.insert("available".into(), Value::Null);
    sj.insert("discharge_floor_pct".into(), Value::Null);
    // `StorageParams.full_charge_hold_slots: int = 0` (`devices/models/storage.py`:99-124 von 0974b4cc:
    // „a full charge is being held until its completion is reported“). Der Standard; die Auflösung
    // der periodischen Vollladung (`full_charge_due`) setzt die echten Halte-Slots danach.
    sj.insert("full_charge_hold_slots".into(), json!(0));
    // Reserve (nur Akkus), Einzelheiten in `resolve_reserve_floor`.
    let mut reserve_json = None;
    if !is_vehicle && let Some(r) = reserve {
        reserve_json =
            resolve_reserve_floor(dev, r, (min_soc, max_soc, lo, hi), initial_soc, import_prices, charging_eff * discharging_eff, &mut sj)?;
    }
    Ok((
        Storage {
            id,
            json: sj,
            capacity_wh: capacity,
            initial_soc_pct: initial_soc,
            min_soc_pct: if is_vehicle { 0.0 } else { lo },
            max_soc_pct: hi,
            max_charge_power_w: max_c,
            max_discharge_power_w: max_d,
            discharging_efficiency: discharging_eff,
            op_charge_w: op_charge,
            op_discharge_w: op_discharge,
            charging_efficiency: charging_eff,
            charge_rates: rates,
            is_vehicle,
            resolved_min_soc: lo,
        },
        reserve_json,
    ))
}

/// Reserve-Boden eines Akkus je Slot (`discharge_floor_pct` in `sj`) samt Protokoll; `None`, wenn kein Slot ein Fenster
/// oder ein globales Prozent hat. `soc_bounds` = (min_soc, max_soc, lo, hi), `round_trip_eff` = Lade- mal Entladewirkungsgrad.
#[allow(clippy::too_many_arguments)]
fn resolve_reserve_floor(
    dev: &Value,
    r: &ReserveIn,
    soc_bounds: (f64, f64, f64, f64),
    initial_soc: f64,
    import_prices: &[f64],
    round_trip_eff: f64,
    sj: &mut Map<String, Value>,
) -> R<Option<Value>> {
    let (min_soc, max_soc, lo, hi) = soc_bounds;
    let mut reserve_json = None;
    // Reserve (nur Akkus; `request/devices.py::_reserve` + `reserve.py::reserve_window_percent`):
    // je Slot die Reserve des ersten Fensters, das den Slot enthält – dessen `value`, sonst das
    // globale `reserve_soc_percentage`, sonst keine Reserve – und je Slot auf [lo, hi] geklemmt
    // (`devices.py:434-437`). Kein globales Prozent mehr Pflicht: Fenster mit `value` tragen die
    // Reserve selbst.
    // Konfigurationsprüfung `batterysettings.py::_validate_soc_range` (:1460-1470): die
    // Reserve-Werte müssen im konfigurierten SoC-Bereich liegen, sonst scheitert die
    // Konfiguration (vor jeder Planung).
    if let Some(p) = num(dev.get("reserve_soc_percentage"))
        && !(min_soc <= p && p <= max_soc)
    {
        return bad("reserve_soc_percentage must be between min_soc_percentage and max_soc_percentage");
    }
    let ws = ReserveIn::windows(dev.get("reserve_soc_time_windows").filter(|w| !w.is_null()))?;
    for w in &ws {
        if let Some(v) = w.value
            && !(min_soc <= v && v <= max_soc)
        {
            return bad("reserve_soc_time_windows values must be between min_soc_percentage and max_soc_percentage");
        }
    }
    let per = r.slot_percents(&ws, num(dev.get("reserve_soc_percentage")));
    let in_window: Vec<bool> = per.iter().map(|v| v.is_some()).collect();
    if in_window.iter().any(|b| *b) {
        let percent: Vec<f64> = per.iter().zip(&in_window).map(|(v, i)| if *i { v.unwrap_or(0.0).max(lo).min(hi) } else { 0.0 }).collect();
        // `devices.py:439-445`: die Preisreihe des Laufs und die Wirkungsgrade
        // `charging_efficiency * discharging_efficiency` gehen an `reserve_targets`.
        let (floor, required, relaxed) = reserve_targets(&percent, &in_window, initial_soc, import_prices, round_trip_eff);
        sj.insert("discharge_floor_pct".into(), fls(&floor));
        reserve_json = Some(json!({"floor_percent": fls(&floor), "required_percent": fls(&required), "relaxed_slots": relaxed}));
    }
    Ok(reserve_json)
}

/// Wie die Reserve eines Akkus geplant wird (`reserve_mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReserveMode {
    /// `window` (Vorgabe): fester Boden im Fenster (`reserve.py::reserve_targets`).
    Window,
    /// `planning_floor`: weiche Reserve (Entwurf EOS #1689, A-P09-46).
    Soft,
    /// `load_margin`: Aufschlag auf die Lastprognose vor jedem Fenster (EOS #1761, A-P09-52).
    LoadMargin,
}

fn reserve_mode(dev: &Value) -> R<ReserveMode> {
    match dev.get("reserve_mode") {
        None | Some(Value::Null) => Ok(ReserveMode::Window),
        Some(Value::String(mode)) if mode == "window" => Ok(ReserveMode::Window),
        Some(Value::String(mode)) if mode == "planning_floor" => Ok(ReserveMode::Soft),
        Some(Value::String(mode)) if mode == "load_margin" => Ok(ReserveMode::LoadMargin),
        Some(other) => bad(format!("reserve_mode must be window, planning_floor or load_margin, not {other}")),
    }
}

/// Ob der Akku eine weiche Reserve hat (`reserve_mode`, A-P09-46).
fn is_soft_reserve(dev: &Value) -> R<bool> {
    Ok(reserve_mode(dev)? == ReserveMode::Soft)
}

/// Reserve als Aufschlag auf die Lastprognose (`request/devices.py::_load_margin`, EOS #1761): je Steuer-Slot die Last, die für
/// die Reserve des Akkus steht [Wh]; leer ohne Reserve oder ohne ein Fenster, das im Steuerhorizont nach dem Lauf beginnt.
/// `storage` ist der aufgelöste Akku (untere und obere Grenze nach einer fälligen Vollladung, Kapazität).
fn load_margin(dev: &Value, storage: &Storage, reserve_in: &ReserveIn, first_slot_fraction: f64) -> R<Vec<f64>> {
    // Konfigurationsprüfung `batterysettings.py::_validate_soc_range` gilt in jeder Art (wie `resolve_reserve_floor`).
    let (min_soc, max_soc) =
        (int(dev.get("min_soc_percentage")).unwrap_or(0) as f64, int(dev.get("max_soc_percentage")).unwrap_or(100) as f64);
    let global = num(dev.get("reserve_soc_percentage"));
    if global.is_some_and(|p| !(min_soc <= p && p <= max_soc)) {
        return bad("reserve_soc_percentage must be between min_soc_percentage and max_soc_percentage");
    }
    let ws = ReserveIn::windows(dev.get("reserve_soc_time_windows").filter(|w| !w.is_null()))?;
    if ws.iter().filter_map(|w| w.value).any(|v| !(min_soc <= v && v <= max_soc)) {
        return bad("reserve_soc_time_windows values must be between min_soc_percentage and max_soc_percentage");
    }
    // Ohne Prozent und ohne Fenster mit eigenem Wert: keine Reserve (fehlende oder leere Fenster = Standardfenster ohne Wert).
    if global.is_none() && ws.iter().all(|w| w.value.is_none()) {
        return Ok(Vec::new());
    }
    let margin = reserve_in.load_margin_wh(&ws, global, storage.min_soc_pct, storage.max_soc_pct, storage.capacity_wh, first_slot_fraction);
    Ok(if margin.iter().any(|value| *value > 0.0) { margin } else { Vec::new() })
}

/// Weiche Reserve eines Akkus; `None`, wenn kein Slot des Laufs eine hat. `inverter`: Leistung beim Netzladen [W], Referenz-η
/// des Wechselrichters, bester gemeinsam erreichbarer Wirkungsgrad Netz → Akku (Wechselrichter mal Akku, [`charge_best`]) und
/// bester Punkt Akku → Haus.
#[allow(clippy::too_many_arguments)]
fn soft_reserve(
    dev: &Value,
    storage: &Storage,
    inverter: Option<(f64, f64, f64, f64)>,
    soc_known: bool,
    grid: &TimeGrid,
    reserve_in: &ReserveIn,
    fixed_value: Option<f64>,
    fc: &Forecasts,
    inp: &Input<'_>,
) -> R<Option<super::soft_reserve::Resolved>> {
    let (lo, hi) = (int(dev.get("min_soc_percentage")).unwrap_or(0) as f64, int(dev.get("max_soc_percentage")).unwrap_or(100) as f64);
    let global = num(dev.get("reserve_soc_percentage"));
    let windows = ReserveIn::windows(dev.get("reserve_soc_time_windows").filter(|w| !w.is_null()))?;
    if global.iter().chain(windows.iter().filter_map(|w| w.value.as_ref())).any(|p| !(lo..=hi).contains(p)) {
        return bad("reserve_soc_percentage and reserve_soc_time_windows must be between min_soc_percentage and max_soc_percentage");
    }
    let (ac_w, ac_efficiency, ac_charge, dc_efficiency) = match inverter {
        Some((w, eff, charge, dc)) => (w, eff, Some(charge), dc),
        None => (0.0, 1.0, None, 1.0),
    };
    let charge_best_eta = ac_charge.unwrap_or_else(|| charge_best(storage, None));
    // Ob und bis zu welchem Preis sich Nachladen lohnt, hängt vom besten erreichbaren Punkt ab, nicht von der Volllast: bei
    // Kurven fällt η zur Höchstleistung hin, und gleichmäßiges Laden bleibt im guten Bereich.
    let dc_in_w = (ac_w * ac_efficiency).min(storage.max_charge_power_w);
    let (charging_efficiency, discharging_efficiency, refill_efficiency) =
        reserve_efficiencies(storage, charge_best_eta, dc_efficiency, dc_in_w);
    let signature = json!([
        dev.get("reserve_soc_percentage"),
        dev.get("reserve_soc_time_windows"),
        fixed_value,
        storage.capacity_wh,
        storage.min_soc_pct,
        storage.max_soc_pct
    ]);
    let signature = signature.to_string();
    let now = grid.observation_ms as f64 / 1000.0;
    let previous = inp.soft_memory.get(&storage.id).filter(|m| soc_known && m.usable(&signature, now));
    let (mut percent, mut state) = reserve_in.soft_windows(&windows, global, previous.map(|m| &m.windows));
    let enabled = percent.iter().any(Option::is_some);
    if !enabled && state.floors.is_empty() {
        return Ok(None);
    }
    for value in percent.iter_mut().flatten() {
        *value = value.max(storage.resolved_min_soc).min(storage.max_soc_pct);
    }
    let mut linked = reserve_in.linked_slots(&windows, global);
    for (same, pair) in linked.iter_mut().zip(percent.windows(2)) {
        *same &= pair[0] == pair[1];
    }
    let own = state.active.map_or_else(Vec::new, |key| reserve_in.visible_slots(&windows, key));
    let window_last = state.active.map_or(0, |(index, start)| reserve_in.occurrence_slots(&windows[index], start));
    let hidden = own[..window_last.min(own.len())].iter().position(|own| !own);
    state.hidden_from_s = hidden.map(|slot| (reserve_in.start_s + slot as i64 * reserve_in.interval) as f64);
    let battery = super::soft_reserve::Battery {
        signature,
        fixed_value,
        percent: &percent,
        linked: &linked,
        window_last,
        own: &own,
        min_soc_pct: storage.min_soc_pct,
        soc_pct: storage.initial_soc_pct,
        soc_known,
        capacity_wh: storage.capacity_wh,
        refill_w: dc_in_w * refill_efficiency,
        charging_efficiency,
        discharging_efficiency,
    };
    // Nach einer Unterbrechung, auch einer zwischen zwei Läufen, tragen die gemerkten Stufen die Senkung weiter.
    let run_start = reserve_in.start_s as f64;
    let continuing =
        previous.filter(|m| m.windows.active == state.active && state.active.is_none_or(|key| m.windows.uninterrupted(key, run_start)));
    let mut resolved =
        super::soft_reserve::resolve(grid, &battery, &fc.price_per_wh[..grid.control], &fc.tariff_per_wh[..grid.control], continuing)?;
    if !enabled {
        resolved.json = Value::Null;
    }
    let lowered_until_s = resolved.lowered_until_s;
    if let Some(memory) = &mut resolved.memory {
        // Eingestellter Wert des laufenden Fensters, begrenzt wie `percent`.
        let full = state.active.and_then(|(index, _)| windows[index].value.or(global));
        if let (Some(key), Some(full), Some(Some(_))) = (state.active, full, percent.first()) {
            let full = full.max(storage.resolved_min_soc).min(storage.max_soc_pct);
            // Der Ablauf reist mit: wird das Fenster verdeckt, endet die Absenkung trotzdem mit der günstigen Zeit.
            // Eine schon vor einer Unterbrechung laufende Absenkung behält daneben ihren eigenen Ablauf.
            let cap = if previous.is_none() { storage.initial_soc_pct } else { f64::INFINITY };
            state.remember(key, full, memory.drawn_pct, lowered_until_s, storage.min_soc_pct, cap);
        }
        memory.windows = state;
    }
    Ok(Some(resolved))
}

// ── Reserve (`optimization/reserve.py`, `TimeWindow.contains`) ──────────────────────────────────

/// Fenster-Maske der Reserve über die Steuer-Slots.
pub struct ReserveIn {
    pub start_s: i64,
    pub interval: i64,
    pub slots: usize,
    pub tz: String,
}

/// Ein Reserve-Zeitfenster (`TimeWindow`, `config/configabc.py:103-189`) bzw. dessen Wert-Variante
/// (`ValueTimeWindow`, :893-910). Öffentliche Typen, weil `ReserveIn` sie in öffentlichen Signaturen führt.
pub struct Window {
    start_min: i64,
    start_sec: i64,
    duration_s: i64,
    /// `TimeWindow.end_time` (`config/configabc.py:125-136`): exklusives Ende als Tagessekunden.
    /// Das effektive Ende ist das Spätere von `end_time` und `start+duration`; `end_time ≤ start_time`
    /// gilt als Folgetag (`_window_start_end`, :305-352).
    end_s: Option<i64>,
    day_of_week: Option<i64>,
    /// `ValueTimeWindow.value` (`config/configabc.py:893-910`): Reserve [%] dieses Fensters.
    value: Option<f64>,
    /// `TimeWindow.date` (`config/configabc.py:152-162`): Sperre auf einen Kalendertag (ISO),
    /// geprüft am Startdatum des Fensters (`_matches_start_date`).
    date: Option<String>,
    /// `TimeWindow.month` (`config/configabc.py:165-176`): Sperre auf einen Kalendermonat,
    /// geprüft am Startdatum des Fensters (`_matches_start_date`).
    month: Option<i64>,
}

/// Lokale Wochentagsnamen für das `locale`-Feld (`config/configabc.py:232-277`, babel
/// `get_day_names("wide", locale=..)`, Index 0=Montag..6=Sonntag, kleingeschrieben für den
/// case-insensitiven Vergleich). Englische Namen (`configabc.py:250-255`, `calendar.day_name`)
/// werden immer zuerst versucht; die Tabelle deckt nur die lokalisierte Rückfall-Namensauflösung
/// ab, Regionalcodes (`de_DE`, `de-AT`, …) laufen über das Sprachsubtag.
const WEEKDAY_NAMES: &[(&str, [&str; 7])] = &[
    ("de", ["montag", "dienstag", "mittwoch", "donnerstag", "freitag", "samstag", "sonntag"]),
    ("fr", ["lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi", "dimanche"]),
    ("es", ["lunes", "martes", "miércoles", "jueves", "viernes", "sábado", "domingo"]),
    ("it", ["lunedì", "martedì", "mercoledì", "giovedì", "venerdì", "sabato", "domenica"]),
    ("pt", ["segunda-feira", "terça-feira", "quarta-feira", "quinta-feira", "sexta-feira", "sábado", "domingo"]),
    ("nl", ["maandag", "dinsdag", "woensdag", "donderdag", "vrijdag", "zaterdag", "zondag"]),
    ("da", ["mandag", "tirsdag", "onsdag", "torsdag", "fredag", "lørdag", "søndag"]),
    ("sv", ["måndag", "tisdag", "onsdag", "torsdag", "fredag", "lördag", "söndag"]),
    ("no", ["mandag", "tirsdag", "onsdag", "torsdag", "fredag", "lørdag", "søndag"]),
    ("nb", ["mandag", "tirsdag", "onsdag", "torsdag", "fredag", "lørdag", "søndag"]),
    ("nn", ["måndag", "tysdag", "onsdag", "torsdag", "fredag", "laurdag", "sundag"]),
    ("fi", ["maanantai", "tiistai", "keskiviikko", "torstai", "perjantai", "lauantai", "sunnuntai"]),
    ("pl", ["poniedziałek", "wtorek", "środa", "czwartek", "piątek", "sobota", "niedziela"]),
    ("cs", ["pondělí", "úterý", "středa", "čtvrtek", "pátek", "sobota", "neděle"]),
    ("sk", ["pondelok", "utorok", "streda", "štvrtok", "piatok", "sobota", "nedeľa"]),
    ("hu", ["hétfő", "kedd", "szerda", "csütörtök", "péntek", "szombat", "vasárnap"]),
    ("ro", ["luni", "marți", "miercuri", "joi", "vineri", "sâmbătă", "duminică"]),
    ("bg", ["понеделник", "вторник", "сряда", "четвъртък", "петък", "събота", "неделя"]),
    ("hr", ["ponedjeljak", "utorak", "srijeda", "četvrtak", "petak", "subota", "nedjelja"]),
    ("sl", ["ponedeljek", "torek", "sreda", "četrtek", "petek", "sobota", "nedelja"]),
    ("et", ["esmaspäev", "teisipäev", "kolmapäev", "neljapäev", "reede", "laupäev", "pühapäev"]),
    ("lv", ["pirmdiena", "otrdiena", "trešdiena", "ceturtdiena", "piektdiena", "sestdiena", "svētdiena"]),
    ("lt", ["pirmadienis", "antradienis", "trečiadienis", "ketvirtadienis", "penktadienis", "šeštadienis", "sekmadienis"]),
];

/// `configabc.py:257-265`: Wochentagsname über `locale` aufgelöst (lokalisierte Namen, case-insensitiv).
fn localized_weekday(locale: &str, name: &str) -> Option<i64> {
    let lang = locale.split(['_', '-']).next().unwrap_or("");
    let names = WEEKDAY_NAMES.iter().find(|(l, _)| *l == lang).map(|(_, n)| n)?;
    names.iter().position(|d| *d == name).map(|i| i as i64)
}

fn parse_duration_s(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_f64() {
        return Some(n as i64);
    }
    let s = v.as_str()?.trim().to_lowercase();
    let mut parts = s.split_whitespace();
    let n: f64 = parts.next()?.parse().ok()?;
    let unit = parts.next().unwrap_or("seconds");
    let f = match unit.trim_end_matches('s') {
        "second" | "sec" => 1.0,
        "minute" | "min" => 60.0,
        "hour" => 3600.0,
        "day" => 86400.0,
        _ => return None,
    };
    Some((n * f) as i64)
}

impl Window {
    /// So viele Tage vor einem Zeitpunkt kann ein Fenster beginnen, das ihn enthält.
    fn days_back(&self) -> i64 {
        1.max((self.duration_s as f64 / 86400.0).ceil() as i64 + 1)
    }
}

impl ReserveIn {
    pub fn windows(v: Option<&Value>) -> R<Vec<Window>> {
        // `default_reserve_time_windows` (reserve.py): 06:00-22:00 täglich; Python
        // `windows or default_reserve_time_windows()` (devices.py:_reserve): fehlt die Konfiguration
        // oder ist die Liste leer (falsy), gelten die Default-Fenster.
        let default = || {
            vec![Window {
                start_min: 6 * 60,
                start_sec: 0,
                duration_s: 16 * 3600,
                end_s: None,
                day_of_week: None,
                value: None,
                date: None,
                month: None,
            }]
        };
        let Some(v) = v else { return Ok(default()) };
        let list = v.get("windows").and_then(Value::as_array).cloned().unwrap_or_default();
        if list.is_empty() {
            return Ok(default());
        }
        let mut out = Vec::new();
        for w in &list {
            only(
                w,
                &["start_time", "duration", "end_time", "day_of_week", "value", "date", "month", "locale"],
                "reserve_soc_time_windows",
            )?;
            let st = w.get("start_time").and_then(Value::as_str).unwrap_or("");
            let mut it = st.split(':');
            let (Some(h), Some(m)) = (it.next().and_then(|x| x.parse::<i64>().ok()), it.next().and_then(|x| x.parse::<i64>().ok())) else {
                return bad(format!("reserve_soc_time_windows: start_time {st:?}"));
            };
            let sec = it.next().and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
            // Bereichsprüfung (Pydantic `Time`, `configabc.py:125-136`): 0 ≤ h < 24, 0 ≤ m, s < 60;
            // `25:00` o. ä. ist ein Konfigurationsfehler und wird nicht auf den Folgetag verschoben.
            if !(0..24).contains(&h) || !(0..60).contains(&m) || !(0..60).contains(&sec) {
                return bad(format!("reserve_soc_time_windows: start_time {st:?}"));
            }
            let duration_s = w
                .get("duration")
                .map_or(Some(0), parse_duration_s)
                .ok_or_else(|| Resolve::Invalid("reserve_soc_time_windows: duration".into()))?;
            // `TimeWindow.end_time` (`configabc.py:125-136`): exklusives Ende; das effektive Ende ist
            // das Spätere von `end_time` und `start+duration`, `end_time ≤ start_time` → Folgetag
            // (`_window_start_end`, `configabc.py:305-352`; angewandt in `contains`).
            let end_s = match w.get("end_time") {
                None | Some(Value::Null) => None,
                Some(_) => {
                    let es = w.get("end_time").and_then(Value::as_str).unwrap_or("");
                    let mut it = es.split(':');
                    let (Some(eh), Some(em)) =
                        (it.next().and_then(|x| x.parse::<i64>().ok()), it.next().and_then(|x| x.parse::<i64>().ok()))
                    else {
                        return bad(format!("reserve_soc_time_windows: end_time {es:?}"));
                    };
                    let esec = it.next().and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
                    // Bereichsprüfung wie bei `start_time` (Pydantic `Time`).
                    if !(0..24).contains(&eh) || !(0..60).contains(&em) || !(0..60).contains(&esec) {
                        return bad(format!("reserve_soc_time_windows: end_time {es:?}"));
                    }
                    Some(eh * 3600 + em * 60 + esec)
                }
            };
            let locale = w.get("locale").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_lowercase);
            let day_of_week = match w.get("day_of_week") {
                None | Some(Value::Null) => None,
                Some(Value::Number(n)) => n.as_i64().filter(|d| (0..=6).contains(d)),
                Some(Value::String(s)) => {
                    let lower = s.to_lowercase();
                    let eng = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"]
                        .iter()
                        .position(|d| *d == lower)
                        .map(|i| i as i64);
                    // `configabc.py:250-265`: englische Namen zuerst, sonst der Name über `locale`.
                    eng.or_else(|| locale.as_deref().and_then(|loc| localized_weekday(loc, &lower)))
                }
                _ => None,
            };
            if w.get("day_of_week").is_some_and(|d| !d.is_null()) && day_of_week.is_none() {
                return bad("reserve_soc_time_windows: day_of_week");
            }
            let value = match w.get("value") {
                None | Some(Value::Null) => None,
                Some(Value::Number(n)) => n.as_f64().filter(|x| *x >= 0.0),
                Some(Value::String(s)) => s.trim().parse::<f64>().ok().filter(|x| *x >= 0.0),
                Some(_) => None,
            };
            if w.get("value").is_some_and(|v| !v.is_null()) && value.is_none() {
                return bad("reserve_soc_time_windows: value");
            }
            // `TimeWindow.date` (`configabc.py:152-162`): Sperre auf einen Kalendertag (ISO); ein
            // Zeitstempel-String trägt nur den Datumsanteil bei (`_matches_start_date` vergleicht Tage).
            let date = match w.get("date") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    let base = s.split(['T', ' ']).next().unwrap_or("");
                    let canon = tz::parse_date(base).map(|(y, m, d)| format!("{y:04}-{m:02}-{d:02}"));
                    // Kalender-Roundtrip (Pydantic `Date`, `configabc.py:152-162`): das normalisierte Datum
                    // muss dem Parsing-Rohwert entsprechen — `2026-02-30` würde auf 2026-03-02
                    // normalisiert und ist ein Konfigurationsfehler.
                    let norm = canon.as_deref().and_then(|c| tz::add_days(c, 0));
                    match (canon, norm) {
                        (Some(c), Some(x)) if x == c => Some(x),
                        _ => return bad(format!("reserve_soc_time_windows: date {s:?}")),
                    }
                }
                Some(_) => return bad("reserve_soc_time_windows: date"),
            };
            let month = match w.get("month") {
                None | Some(Value::Null) => None,
                Some(Value::Number(_)) => int(w.get("month")).filter(|x| (1..=12).contains(x)),
                // `config/configabc.py:165-176` (`month: Optional[int]`): Pydantic koenziert Zahlentext
                // wie `"12"` → 12.
                Some(Value::String(s)) => s.trim().parse::<i64>().ok().filter(|x| (1..=12).contains(x)),
                Some(_) => None,
            };
            if w.get("month").is_some_and(|v| !v.is_null()) && month.is_none() {
                return bad("reserve_soc_time_windows: month");
            }
            out.push(Window { start_min: h * 60 + m, start_sec: sec, duration_s, end_s, day_of_week, value, date, month });
        }
        Ok(out)
    }

    /// Beginn des Fensters an einem Ortstag (`fold=1`: bei doppelter Zeit die spätere; Lücke: nach vorn).
    fn window_start_s(&self, date: &str, w: &Window) -> Option<i64> {
        self.wall_start_s(date, w.start_min, w.start_sec)
    }

    /// Ortszeit `min_of_day:sec` an einem Tag auf einen UTC-Zeitpunkt (Pendulum `fold=1`: doppelte
    /// Zeit = die spätere, Lücke = um die Lücke nach vorn geschoben).
    fn wall_start_s(&self, date: &str, min_of_day: i64, sec: i64) -> Option<i64> {
        let (y, m, d) = tz::parse_date(date)?;
        let local = crate::jsdate::date_utc(y, i64::from(m) - 1, i64::from(d), min_of_day / 60, min_of_day % 60, sec, 0);
        let c = tz::local_candidates(local, &self.tz);
        Some(match c.last() {
            Some(ms) => *ms / 1000,
            // Lücke: in der eingestellten Zone nach vorn schieben (Codex 20.12.: fest Berlin traf London um eine Stunde daneben).
            None => tz::local_to_utc_first_in(local, &self.tz) / 1000,
        })
    }

    fn occurrence_start(&self, t_s: i64, w: &Window) -> Option<i64> {
        let today = tz::local_date(t_s * 1000, &self.tz);
        (0..=w.days_back())
            .filter_map(|off| self.occurrence(&tz::add_days(&today, -off)?, w))
            .find_map(|(start, end)| (start <= t_s && t_s < end).then_some(start))
    }

    /// Zahl der Slots ab Laufbeginn, die im Vorkommen `start` des Fensters liegen, auch wo ein anderes es verdeckt.
    fn occurrence_slots(&self, w: &Window, start: i64) -> usize {
        (0..self.slots).take_while(|slot| self.occurrence_start(self.start_s + *slot as i64 * self.interval, w) == Some(start)).count()
    }

    /// Je Slot, ob dort das Vorkommen `key` gilt, also kein vorrangiges Fenster es verdeckt.
    pub(super) fn visible_slots(&self, ws: &[Window], key: super::soft_reserve::WindowKey) -> Vec<bool> {
        (0..self.slots)
            .map(|slot| {
                let t = self.start_s + slot as i64 * self.interval;
                ws.iter().enumerate().find_map(|(i, w)| Some((i, self.occurrence_start(t, w)?))) == Some(key)
            })
            .collect()
    }

    fn contains(&self, t_s: i64, w: &Window) -> bool {
        self.occurrence_start(t_s, w).is_some()
    }

    /// Das erste passende Fenster hat Vorrang, auch ohne Ziel. Verdeckte Fenster behalten ihren
    /// eigenen Stand über den Planungshorizont hinaus, bis sie weiterlaufen oder enden (#1689).
    pub(super) fn soft_windows(
        &self,
        ws: &[Window],
        global: Option<f64>,
        previous: Option<&super::soft_reserve::WindowMemory>,
    ) -> (Vec<Option<f64>>, super::soft_reserve::WindowMemory) {
        use super::soft_reserve::{Lowered, WindowMemory, floor_at};
        let mut state = WindowMemory::default();
        let mut percent = Vec::with_capacity(self.slots);
        for slot in 0..self.slots {
            let t = self.start_s + slot as i64 * self.interval;
            let mut matching = ws.iter().enumerate().filter_map(|(i, w)| Some(((i, self.occurrence_start(t, w)?), w.value.or(global))));
            let first = matching.next();
            if slot == 0 {
                state.active = first.map(|(key, _)| key);
                state.resumed = previous
                    .and_then(|m| {
                        let key = state.active?;
                        if m.uninterrupted(key, t as f64) { Some(m.resumed.clone()) } else { m.floors.get(&key).cloned() }
                    })
                    .unwrap_or_default();
                state.resumed.retain(|lowered| (t as f64) < lowered.until_s);
                // Ein nie abgesenktes Fenster trägt nur seinen eingestellten Wert: kein Ablauf, der sich vererbt.
                if let Some((_, Some(full))) = first {
                    state.resumed.retain(|lowered| lowered.floor < full);
                }
                for (key, target) in matching {
                    if let Some(target) = target {
                        let saved = previous.and_then(|m| m.floors.get(&key)).cloned().unwrap_or_default();
                        let saved = saved.into_iter().map(|l| Lowered { floor: l.floor.min(target), ..l }).collect();
                        state.floors.insert(key, saved);
                    }
                }
            }
            percent.push(first.and_then(|(key, target)| {
                let steps = if state.active == Some(key) { Some(&state.resumed) } else { state.floors.get(&key) };
                target.map(|full| steps.map_or(full, |steps| floor_at(steps, t, full)))
            }));
        }
        (percent, state)
    }

    /// Je Slot (bis auf den letzten), ob er mit dem nächsten in demselben Vorkommen liegt (A-P09-46). Überlappende
    /// Fenster sind ein Vorkommen, aneinandergrenzende zwei. Das entscheiden die Zeiten der Fenster, nicht die
    /// Slotanfänge: 06:00–12:00 und 11:30–22:00 überlappen sich auch im Stundenraster.
    pub fn linked_slots(&self, ws: &[Window], global: Option<f64>) -> Vec<bool> {
        let slot_start = |s: usize| self.start_s + s as i64 * self.interval;
        let first_day = tz::local_date(self.start_s * 1000, &self.tz);
        let days = (slot_start(self.slots) - self.start_s) / 86400 + 2;
        let mut spans: Vec<(i64, i64)> = ws
            .iter()
            .filter(|w| w.value.or(global).is_some())
            .flat_map(|w| (-w.days_back()..=days).map(move |off| (w, off)))
            .filter_map(|(w, off)| self.occurrence(&tz::add_days(&first_day, off)?, w))
            .filter(|(start, end)| start < end)
            .collect();
        spans.sort_unstable();
        let mut merged: Vec<(i64, i64)> = Vec::new();
        for (start, end) in spans {
            match merged.last_mut().filter(|last| start < last.1) {
                Some(last) => last.1 = last.1.max(end),
                None => merged.push((start, end)),
            }
        }
        (1..self.slots).map(|s| merged.iter().any(|(start, end)| *start <= slot_start(s - 1) && slot_start(s) < *end)).collect()
    }

    /// Beginn und Ende des Fensters, das an einem Ortstag beginnt; `None`, wenn es an ihm nicht gilt.
    fn occurrence(&self, day: &str, w: &Window) -> Option<(i64, i64)> {
        // `config/configabc.py::_matches_start_date`: `date`, Wochentag und Monat gelten am
        // Startdatum des Fensters (auch bei Fenstern, die in den Folgemonat reichen).
        if w.date.as_ref().is_some_and(|d| d != day) {
            return None;
        }
        if let Some(m) = w.month
            && !tz::parse_date(day).is_some_and(|(_, mm, _)| mm == m as u32)
        {
            return None;
        }
        if let Some(dow) = w.day_of_week
            && (tz::day_number(day)? + 3).rem_euclid(7) != dow
        {
            return None;
        }
        let start = self.window_start_s(day, w)?;
        // `config/configabc.py::_window_start_end`: das effektive Ende ist das Spätere von
        // `start+duration` und `end_time`; `end_time ≤ start_time` liegt auf den Folgetag.
        let duration_end = start + w.duration_s;
        let end = match w.end_s {
            None => duration_end,
            Some(e) => {
                let day_end = if e <= w.start_min * 60 + w.start_sec { tz::add_days(day, 1) } else { Some(day.to_string()) };
                day_end.and_then(|d| self.wall_start_s(&d, e / 60, e % 60)).map_or(duration_end, |x| x.max(duration_end))
            }
        };
        Some((start, end))
    }

    /// `reserve_window_percent` (`optimization/reserve.py:72-108`): je Steuer-Slot das erste
    /// Fenster, das ihn enthält – dessen `value`, sonst `global` (das globale
    /// `reserve_soc_percentage`). Außerhalb der Fenster hat der Slot keine Reserve (`None`):
    /// `reserve_percent` gilt nur in Fenstern ohne `value` (reserve.py:97-104, `value` bleibt
    /// `None`, wenn kein Fenster den Moment enthält).
    pub fn slot_percents(&self, ws: &[Window], global: Option<f64>) -> Vec<Option<f64>> {
        (0..self.slots)
            .map(|s| {
                let t = self.start_s + s as i64 * self.interval;
                ws.iter().find(|w| self.contains(t, w)).and_then(|w| w.value.or(global))
            })
            .collect()
    }

    /// Vorkommen eines Fensters, die den Steuerzeitraum berühren (`reserve.py::_window_occurrences`, EOS #1761): Beginn und
    /// Ende in Sekunden ab Slot 0, in zeitlicher Folge. Ein Vorkommen gehört zu dem Tag, an dem es beginnt, und darf vor dem
    /// Zeitraum begonnen haben. Python zählt die Tage bis zum letzten, der vor dem Ende des Zeitraums beginnt; spätere Tage
    /// beginnen nicht vor dem Ende und fielen ohnehin weg.
    fn window_occurrences(&self, w: &Window) -> Vec<(f64, f64)> {
        let period = (self.slots as i64 * self.interval) as f64;
        let first_day = tz::local_date(self.start_s * 1000, &self.tz);
        let days = self.slots as i64 * self.interval / 86400 + 2;
        (-w.days_back()..=days)
            .filter_map(|off| self.occurrence(&tz::add_days(&first_day, off)?, w))
            .filter_map(|(start, end)| {
                let begin = (start - self.start_s) as f64;
                let end = begin + (end - start) as f64;
                (end > begin.max(0.0) && begin < period).then_some((begin, end))
            })
            .collect()
    }

    /// Last je Steuer-Slot, die für die Reserve eines Akkus steht [Wh] (`reserve.py::reserve_load_margin_wh`, EOS #1761,
    /// `reserve_mode = "load_margin"`): Die Energie zwischen unterer Grenze und Reserve ist Verbrauch, den die Prognose in einem
    /// Fenster verfehlen kann. Jedes Vorkommen, das nach dem Laufzeitpunkt beginnt, trägt sie einmal, gleichmäßig über seine
    /// Dauer verteilt (je Slot der Anteil der überlappenden Zeit). Ein begonnenes Vorkommen trägt nichts, ebenso die Zeit eines
    /// späteren Fensters, die es abdeckt. Wo Fenster sich überlappen, gilt in der gemeinsamen Zeit das erste. Die Rechenschritte
    /// folgen Python Schritt für Schritt (Reihenfolge der Summanden je Slot).
    pub fn load_margin_wh(
        &self,
        ws: &[Window],
        global: Option<f64>,
        min_soc: f64,
        max_soc: f64,
        capacity_wh: f64,
        first_slot_fraction: f64,
    ) -> Vec<f64> {
        let count = self.slots;
        let mut margin = vec![0.0; count];
        if count == 0 {
            return margin;
        }
        let slot = self.interval as f64;
        let now = (1.0 - first_slot_fraction) * slot;
        let mut covered: Vec<(f64, f64)> = Vec::new();
        for w in ws {
            let percent = w.value.or(global);
            let mut reserve_wh = 0.0;
            if let Some(p) = percent {
                // Python `min(max(percent, min_soc_percent), max_soc_percent)`
                let p = if min_soc > p { min_soc } else { p };
                let p = if max_soc < p { max_soc } else { p };
                reserve_wh = (p - min_soc) / 100.0 * capacity_wh;
            }
            let occurrences = self.window_occurrences(w);
            for &(begin, end) in &occurrences {
                if begin <= now + 1e-6 {
                    // Begonnen: davor lässt sich nichts mehr laden.
                    continue;
                }
                let rate = reserve_wh / (end - begin);
                for (part_begin, part_end) in uncovered(begin, end, &covered) {
                    let lowest = ((part_begin / slot).floor() as i64).max(0) as usize;
                    let highest = ((part_end / slot).ceil() as i64).clamp(0, count as i64) as usize;
                    for (index, value) in margin.iter_mut().enumerate().take(highest).skip(lowest) {
                        let upper = ((index + 1) as f64 * slot).min(part_end);
                        let lower = part_begin.max(index as f64 * slot);
                        let overlap = upper - lower;
                        if overlap > 0.0 {
                            *value += rate * overlap;
                        }
                    }
                }
            }
            covered.extend(occurrences);
        }
        margin
    }
}

/// Teile von `begin … end`, die keine der abgedeckten Spannen enthält (`reserve.py::_uncovered`, EOS #1761), in der
/// Reihenfolge von Python.
fn uncovered(begin: f64, end: f64, covered: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut parts = vec![(begin, end)];
    for &(covered_begin, covered_end) in covered {
        let mut remaining = Vec::new();
        for &(part_begin, part_end) in &parts {
            if covered_end <= part_begin || covered_begin >= part_end {
                remaining.push((part_begin, part_end));
                continue;
            }
            if covered_begin > part_begin {
                remaining.push((part_begin, covered_begin));
            }
            if covered_end < part_end {
                remaining.push((covered_end, part_end));
            }
        }
        parts = remaining;
    }
    parts
}

/// `reserve_targets` (`optimization/reserve.py:130-196`): `percent` ist die Reserve je Slot
/// (nur Fensterslots gelesen; `reserve.py:157-158` setzt den Boden eines unterteilten Laufs auf
/// `min(held, percent[slot])`). Relaxed-Slots halten den Start-SoC, brauchen aber die volle
/// Reserve wieder, sobald ein früherer Fenster-Slot um mehr als die Hin-und-Zurück-Verluste
/// billiger war (`reserve.py:161-176`).
pub fn reserve_targets(
    percent: &[f64],
    in_window: &[bool],
    start_soc: f64,
    import_price_per_wh: &[f64],
    round_trip_efficiency: f64,
) -> (Vec<f64>, Vec<f64>, usize) {
    let slots = in_window.len();
    let mut floor: Vec<f64> = percent.iter().zip(in_window).map(|(p, i)| if *i { *p } else { 0.0 }).collect();
    let mut relaxed = 0;
    if slots > 0 && in_window[0] && start_soc < percent[0] {
        while relaxed < slots && in_window[relaxed] {
            relaxed += 1;
        }
        let held = start_soc.max(0.0);
        for (f, p) in floor.iter_mut().zip(percent).take(relaxed) {
            *f = held.min(*p);
        }
        // Nachladen zum günstigsten Preis (`reserve.py:169-176`): ein späterer Slot dieses
        // Fensters braucht die volle Reserve wieder, wenn ein früherer Slot des Fensters um
        // mehr als die Hin-und-Zurück-Verluste billiger war; nicht-finite Preise überspringen.
        // Fehlt die Preisreihe oder ist sie zu kurz (Python `None`), hält der Boden den Start-SoC.
        let efficiency = if round_trip_efficiency > 0.0 && round_trip_efficiency <= 1.0 { round_trip_efficiency } else { 1.0 };
        if import_price_per_wh.len() >= relaxed {
            let mut cheapest = f64::INFINITY;
            for (slot, &price) in import_price_per_wh.iter().take(relaxed).enumerate() {
                if !price.is_finite() {
                    continue;
                }
                if slot > 0 && cheapest / efficiency < price {
                    floor[slot] = percent[slot];
                }
                cheapest = cheapest.min(price);
            }
        }
    }
    let mut required = vec![0.0; slots + 1];
    for b in 1..=slots {
        let mut v = if in_window[b - 1] { floor[b - 1] } else { 0.0 };
        if b < slots && in_window[b] {
            v = v.max(floor[b]);
        }
        required[b] = v;
    }
    (floor, required, relaxed)
}

// ── Periodische Vollladung (`optimization/fullcharge.py`, `request/devices.py::_full_charge`) ───

/// Python `fullcharge.py::FULL_CHARGE_MIN_LEAD_HOURS`: eine fällige Vollladung muss nie in
/// weniger Zeit fertig werden, damit der Optimierer auch bei kurzer oder bereits überzogener
/// Frist einen günstigen Slot wählen kann.
const FULL_CHARGE_MIN_LEAD_HOURS: f64 = 24.0;

/// Python `round` (rundet einen Gleichstand zur geraden Zahl), wie `add(seconds=round(...))`.
fn py_round(x: f64) -> f64 {
    x.round_ties_even()
}

/// `fullcharge.py::full_charge_deadline`: Moment, bis wann die nächste Vollladung fällig ist
/// (auch schon vorbei). Ohne Vollladung unter den Messwerten zählt das Intervall vom ältesten
/// Messwert; kein einziger gültiger Messwert → `None`.
fn full_charge_deadline(samples: &[(f64, f64)], now_s: f64, interval_s: f64, detect_percentage: f64) -> Option<f64> {
    let valid: Vec<(f64, f64)> = samples.iter().copied().filter(|(t, x)| *t <= now_s && x.is_finite()).collect();
    if valid.is_empty() {
        return None;
    }
    let full: Vec<f64> = valid.iter().filter(|(_, x)| x * 100.0 >= detect_percentage - 1e-9).map(|(t, _)| *t).collect();
    let reference = if full.is_empty() {
        valid.iter().map(|(t, _)| *t).fold(f64::INFINITY, f64::min)
    } else {
        full.into_iter().fold(f64::NEG_INFINITY, f64::max)
    };
    Some(reference + interval_s)
}

/// `fullcharge.py::_valid_samples`: endliche Zahlwerte bis `now`, ältester zuerst.
fn valid_samples(samples: &[(f64, f64)], now_s: f64) -> Vec<(f64, f64)> {
    let mut valid: Vec<(f64, f64)> = samples.iter().copied().filter(|(t, x)| *t <= now_s && x.is_finite()).collect();
    valid.sort_by(|a, b| a.0.total_cmp(&b.0));
    valid
}

/// `fullcharge.py::completion_counter_deadline`: nächste Frist aus dem Fertigmelde-Zähler. Die
/// letzte Vollladung ist die erste Messung nach dem letzten Anstieg; ein Sinken (Reset) ist
/// keine Vollladung. Ohne Anstieg zählt das Intervall vom ältesten Messwert.
fn completion_counter_deadline(samples: &[(f64, f64)], now_s: f64, interval_s: f64) -> Option<f64> {
    let valid = valid_samples(samples, now_s);
    let &(mut reference, _) = valid.first()?;
    for w in valid.windows(2) {
        if w[1].1 > w[0].1 {
            reference = w[1].0;
        }
    }
    Some(reference + interval_s)
}

/// `fullcharge.py::full_charge_hold_start`: Zeitpunkt des ältesten Messwerts der ununterbrochenen
/// vollen Periode, die mit dem letzten Messwert endet; `None`, wenn der letzte Messwert nicht voll ist.
fn full_charge_hold_start(samples: &[(f64, f64)], now_s: f64, detect_percentage: f64) -> Option<f64> {
    let valid = valid_samples(samples, now_s);
    let mut start = None;
    for (t, x) in valid.iter().rev() {
        if x * 100.0 < detect_percentage - 1e-9 {
            break;
        }
        start = Some(*t);
    }
    start
}

/// `request/devices.py::_full_charge_hold`: `(hold_until, verbleibende Schätzung [h])`. `hold_until`
/// ist `None`, wenn nicht gehalten wird; `remaining_hold_hours` ist die Rest-Schätzung der Planung.
fn full_charge_hold(
    dev: &Value,
    id: &str,
    detect_percentage: f64,
    soc_percentage: f64,
    observation_s: f64,
    history: &dyn Fn(&str) -> Vec<(f64, f64)>,
) -> (Option<f64>, Option<f64>) {
    let estimate = num(dev.get("full_charge_hold_hours"));
    if soc_percentage < detect_percentage {
        return (None, estimate);
    }
    let max_hold_hours = num(dev.get("full_charge_max_hold_hours")).unwrap_or(12.0);
    // Ein Stunde mehr als die Grenze, damit eine volle Periode, die länger als die Grenze läuft,
    // nicht am Anfang des Fensters abgeschnitten wird.
    let samples: Vec<(f64, f64)> = (history)(&format!("{id}-soc-factor"))
        .into_iter()
        .filter(|(t, _)| *t >= observation_s - py_round((max_hold_hours + 1.0) * 3600.0) && *t <= observation_s + 1.0)
        .collect();
    let started = full_charge_hold_start(&samples, observation_s, detect_percentage).unwrap_or(observation_s);
    let held_hours = (observation_s - started) / 3600.0;
    if held_hours >= max_hold_hours {
        // Python: Fehlerlog („no longer holding it“); ab hier wird nicht mehr gehalten.
        return (None, None);
    }
    let limit = started + py_round(max_hold_hours * 3600.0);
    let mut hold_until = observation_s;
    let mut remaining = None;
    if let Some(e) = estimate {
        let left = (e - held_hours).max(0.0);
        hold_until = observation_s + py_round(left * 3600.0);
        remaining = Some(left);
    }
    if hold_until > limit {
        hold_until = limit;
    }
    (Some(hold_until), remaining)
}

/// `request/devices.py::_full_charge`: die periodische Vollladung eines Akkus, wenn eine innerhalb
/// des Horizonts fällig ist – `(Ziel-SoC-%, erzwungenes Ziel als Kern-JSON, Halte-Slots)`.
/// Ziel/Intervall wie `batteryresolution.py::resolve_full_charge` (Profilanpassung, sonst Profil;
/// Vorgabe-Erkennung 99, `BATTERY_DEFAULT_FULL_CHARGE_DETECT_PERCENTAGE`); Ziel nur erzwungen,
/// wenn Netzladen erlaubt (`full_charge_allow_grid`), sonst nur die Obergrenze angehoben.
fn full_charge_due(
    dev: &Value,
    profile_doc: Option<&Value>,
    soc_percentage: f64,
    grid: &TimeGrid,
    observation_s: f64,
    history: &dyn Fn(&str) -> Vec<(f64, f64)>,
) -> R<Option<(f64, Option<Value>, i64)>> {
    let id = dev.get("device_id").and_then(Value::as_str).unwrap_or_default().to_string();
    let adj = dev.get("profile_adjustment").cloned().unwrap_or(json!({}));
    let interval_days =
        num(adj.get("full_charge_interval_days")).or_else(|| profile_doc.and_then(|d| num(d.get("full_charge_interval_days"))));
    // Ohne Intervall (weder Anpassung noch Profil) ist die periodische Vollladung deaktiviert.
    let Some(interval_days) = interval_days else { return Ok(None) };
    let mut target = num(dev.get("full_charge_soc_percentage")).unwrap_or(100.0);
    if let Some(doc) = profile_doc {
        let tech_max = num(doc.get("technical_max_soc_percent")).unwrap_or(100.0);
        target = target.min(tech_max.floor());
    }
    let mut detect = num(adj.get("full_charge_detect_percentage"));
    if detect.is_none() {
        detect = profile_doc.and_then(|d| num(d.get("full_charge_detect_percentage")));
    }
    let detect = detect.unwrap_or(99.0).min(target);
    let interval_s = interval_days * 86400.0;
    let days = interval_days.ceil() as i64;
    // `request/devices.py::_history`: Messreihe von `from` bis jetzt (Beobachtung + 1 s),
    // unbekannter Schlüssel → leer.
    let hist = |key: &str, from_s: f64| -> Vec<(f64, f64)> {
        (history)(key).into_iter().filter(|(t, _)| *t >= from_s && *t <= observation_s + 1.0).collect()
    };
    let soc_samples = hist(&format!("{id}-soc-factor"), observation_s - days as f64 * 86400.0);
    let counter = dev.get("full_charge_completion").and_then(Value::as_str) == Some("measurement");
    // `batterysettings.py::measurement_key_full_charge_completed`: Feldwert oder `<id>-full-charge-completed`.
    let counter_key = dev
        .get("full_charge_completed_measurement_key")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{id}-full-charge-completed"));
    let deadline = if counter {
        // Ein Tag Vorlauf, damit ein Anstieg gleich am Anfang des Intervalls noch als Anstieg zählt.
        let counter_samples = hist(&counter_key, observation_s - (days as f64 + 1.0) * 86400.0);
        // Ohne Zählerwerte Rückfall auf den ältesten SoC mit Schwelle 101: eine Schwelle über
        // 100 % zählt nie einen Messwert als voll.
        completion_counter_deadline(&counter_samples, observation_s, interval_s)
            .or_else(|| full_charge_deadline(&soc_samples, observation_s, interval_s, 101.0))
    } else {
        full_charge_deadline(&soc_samples, observation_s, interval_s, detect)
    };
    let Some(deadline) = deadline else { return Ok(None) };
    let horizon_end = grid.start_s as f64 + grid.control as f64 * grid.interval as f64;
    if deadline > horizon_end {
        return Ok(None);
    }
    if !flag(dev.get("full_charge_allow_grid"), false) {
        // Nur PV-Überschuss darf füllen: die Obergrenze wird angehoben, das Ziel nicht erzwungen.
        return Ok(Some((target, None, 0)));
    }
    // `fullcharge.py::enforced_full_charge_deadline`: mindestens der Mindestvorlauf ab jetzt.
    let enforced = deadline.max(observation_s + FULL_CHARGE_MIN_LEAD_HOURS * 3600.0);
    let (hold_until, hold_hours) =
        if counter { full_charge_hold(dev, &id, detect, soc_percentage, observation_s, history) } else { (None, None) };
    let slot = grid.slot_of(enforced, false).clamp(0, grid.control as i64);
    let window = match hold_hours {
        Some(h) if h != 0.0 => (((h * 3600.0) / grid.interval as f64 - 1e-9).ceil() as i64).min(grid.control as i64),
        _ => 0,
    };
    let held = match hold_until {
        Some(u) => {
            let seconds = u - grid.start_s as f64;
            (((seconds / grid.interval as f64 - 1e-9).ceil() as i64).max(1)).min(grid.control as i64)
        }
        None => 0,
    };
    // Python `FullChargeTarget(float(target), slot, window)` (`optimization/objective.py`:179-192);
    // das Zieldokument liest `objective_settings.full_charge_targets` der Kern-Eingabe.
    let target_json = json!({"target_soc_pct": fl(target), "deadline_slot": json!(slot), "hold_slots": json!(window)});
    Ok(Some((target, Some(target_json), held)))
}

// ── Wechselrichter (`inverterresolution.py`) ────────────────────────────────────────────────────

/// Wertepaare einer Kurve (`[[x, y], …]`) als Achsen (Python `zip(*curve)`).
fn curve_points(v: &Value) -> Option<(Vec<f64>, Vec<f64>)> {
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for p in v.as_array()? {
        let pair = p.as_array()?;
        xs.push(pair.first()?.as_f64()?);
        ys.push(pair.get(1)?.as_f64()?);
    }
    Some((xs, ys))
}

fn curve_over_max_power(c: &Curve, scale: f64) -> R<Vec<(f64, f64)>> {
    let mut pts: Vec<(f64, f64)> = c.x.iter().zip(&c.y).filter(|(x, _)| *x * scale < 1.0).map(|(x, y)| (x * scale, *y)).collect();
    pts.push((1.0, c.lookup(1.0 / scale)?));
    if pts.len() < 2 {
        pts.insert(0, (0.0, c.y[0]));
    }
    Ok(pts)
}

fn resolve_inverter(
    dev: &Value,
    profiles: &Map<String, Value>,
    battery_index: Option<usize>,
) -> R<(String, Value, f64, f64, f64, f64, f64)> {
    let id = dev.get("device_id").and_then(Value::as_str).unwrap_or_default().to_string();
    let what = format!("Wechselrichter {id}");
    // Kein `only(dev, INVERTER_FIELDS, ..)`: unbekannte Gerätefelder verwirft Pydantic
    // (`extra='ignore'`) still; die ehemaligen Geräte-Ebene-Felder verschiebt Python dagegen
    // nach `profile_adjustment` (`formersettings.py::convert_former_device`, s. dort).
    let mut adj = dev.get("profile_adjustment").cloned().unwrap_or(json!({}));
    // Python `convert_former_device`: vorhandene Geräte-Ebene-Felder werden in das
    // `profile_adjustment` verschoben (`setdefault`: ein vorhandener abweichender Wert ist ein
    // Fehler, nie ein stiller Verlust). So begrenzen die `kombi-netzgrenzen-77kwh`-Fälle mit
    // `max_ac_charge_power_w` auf der Geräteebene das Netzladen auf 24000 W.
    for (former, target, null_is_error) in FORMER_INVERTER_FIELDS {
        let Some(v) = dev.get(*former) else { continue };
        if v.is_null() && *null_is_error {
            return bad(format!("'{former}' must not be empty."));
        }
        match adj.get(*target) {
            Some(existing) if existing != v => {
                return bad(format!("'{former}' contradicts 'profile_adjustment.{target}'."));
            }
            None => {
                if let Some(m) = adj.as_object_mut() {
                    m.insert((*target).to_string(), v.clone());
                }
            }
            Some(_) => {}
        }
    }
    only(&adj, INVERTER_ADJUST_FIELDS, &what)?;
    // Python `invertersettings.py`: `inverter_profile` hat den Default `INVERTER_DEFAULT_PROFILE`
    // ("generic-hybrid"); Aufnahmen ohne das Feld bekommen dasselbe Profil.
    let name = dev.get("inverter_profile").and_then(Value::as_str).unwrap_or("generic-hybrid");
    let Some(doc) = profiles.get(&format!("inverter/{name}")) else {
        return unsupported(format!("{what}: Profil {name} nicht gesendet"));
    };
    let mut dc = profile_curve(doc.get("dc_to_ac_efficiency"), "load_fraction", &what)?;
    let mut ac = profile_curve(doc.get("ac_to_dc_efficiency"), "load_fraction", &what)?;
    // Python `inverterresolution.py::_adjusted_profile_values` (angewandt über
    // `replace(profile, ..)` in `resolve_inverter_parameters`): `profile_adjustment` ersetzt
    // Profilwerte – die eigene DC→AC-Kurve, sonst die Konstante `dc_to_ac_efficiency` und
    // `ac_to_dc_efficiency` (0.0/None lässt die Werte stehen). Daraus wird
    // `ac_to_dc_efficiency` z. B. bei Lastanteil `max_ac_charge_power_w / nominal` aus der
    // (ggf. ersetzten) Kurve gelesen.
    if let Some(pts) = adj.get("dc_to_ac_efficiency_curve").filter(|v| !v.is_null()) {
        let (xs, ys) = curve_points(pts).ok_or_else(|| Resolve::Unsupported(format!("{what}: dc_to_ac_efficiency_curve unlesbar")))?;
        dc = Curve::from_points(xs, ys)?;
    } else if let Some(e) = num(adj.get("dc_to_ac_efficiency")).filter(|x| *x != 0.0) {
        dc = Curve::from_points(vec![0.0, 1.0], vec![e, e])?;
    }
    if let Some(e) = num(adj.get("ac_to_dc_efficiency")).filter(|x| *x != 0.0) {
        ac = Curve::from_points(vec![0.0, 1.0], vec![e, e])?;
    }
    // Python `inverterresolution.py`: die Abregelung gilt bei der Umgebungstemperatur, ohne
    // Messung beim Bezugs-Arbeitspunkt `INVERTER_DEFAULT_TEMPERATURE_DEGC` (45 degC,
    // `InverterOperatingPoint`); hier gibt es keine Messung. Die Kurve wird linear gelesen und
    // außen gehalten (`InverterProfile::power_fraction_at`, `PrecomputedCurve.lookup`).
    const INVERTER_DEFAULT_TEMPERATURE_DEGC: f64 = 45.0;
    let fraction = match doc.get("power_derating") {
        Some(d) if !d.is_null() => {
            let (Some(t), Some(f)) = (floats_of(d.get("temperature_degC")), floats_of(d.get("power_fraction"))) else {
                return unsupported(format!("{what}: Abregelung im Profil unlesbar"));
            };
            Curve::from_points(t, f)?.lookup(INVERTER_DEFAULT_TEMPERATURE_DEGC)?
        }
        _ => 1.0,
    };
    // Python `resolve_nominal_power_w` + `resolve_operating_parameters_or_defaults`: die
    // Nennleistung kommt aus `profile_adjustment`, sonst aus dem Profil; ohne beide nutzt die
    // Optimization den Fallback `INVERTER_FALLBACK_NOMINAL_POWER_W` (10000 W) statt zu scheitern.
    const INVERTER_FALLBACK_NOMINAL_POWER_W: f64 = 10000.0;
    let nominal = match num(adj.get("nominal_power_w")).or_else(|| num(doc.get("nominal_power_w"))) {
        Some(n) => n,
        None => INVERTER_FALLBACK_NOMINAL_POWER_W,
    };
    let mut max_power = nominal * fraction;
    if let Some(cap) = num(adj.get("max_power_w")) {
        max_power = max_power.min(cap);
    }
    if max_power <= 0.0 {
        max_power = 0.0;
    }
    let mut max_ac = max_power;
    if let Some(p) = num(doc.get("max_ac_charge_power_w")) {
        max_ac = max_ac.min(p * fraction);
    }
    if let Some(a) = num(adj.get("max_ac_charge_power_w")) {
        max_ac = max_ac.min(a);
    }
    // Python `resolve_inverter_parameters`: `adjustment.ac_to_dc_efficiency == 0` schaltet das
    // Netzladen aus (die Konstante 0 ersetzt die Kurve und begrenzt auf 0 W).
    if adj.get("ac_to_dc_efficiency").and_then(Value::as_f64) == Some(0.0) {
        max_ac = 0.0;
    }
    let scale = if max_power > 0.0 { nominal / max_power } else { 1.0 };
    // Python `invertersettings.py`: Feld-Default `dc_to_ac_efficiency_reference_load_fraction` = 0.06.
    let reference = num(dev.get("dc_to_ac_efficiency_reference_load_fraction")).unwrap_or(0.06);
    let ref_power = reference * max_power;
    let ac_power = if max_ac > 0.0 { max_ac } else { max_power };
    // Python `InverterProfileAdjustment.ac_charge_limits_total_charge` ersetzt den Profilwert.
    let total = adj
        .get("ac_charge_limits_total_charge")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| flag(doc.get("ac_charge_limits_total_charge"), false));
    let ac_eff = ac.lookup(ac_power / nominal)?;
    let dc_eff = dc.lookup(ref_power / nominal)?;
    let pts = |v: Vec<(f64, f64)>| Value::Array(v.into_iter().map(|(a, b)| json!([fl(a), fl(b)])).collect());
    let j = json!({
        "max_power_w": fl(max_power),
        "battery_index": battery_index,
        "dc_to_ac_efficiency": fl(dc_eff),
        "ac_to_dc_efficiency": fl(ac_eff),
        "dc_to_ac_efficiency_curve": pts(curve_over_max_power(&dc, scale)?),
        "ac_to_dc_efficiency_curve": pts(curve_over_max_power(&ac, scale)?),
        "max_ac_charge_power_w": fl(max_ac),
        "ac_charge_limits_total_charge": total,
        "dc_to_ac_efficiency_reference_load_fraction": fl(reference),
        // v0.4.2 (#1750): Standby-Leistung; DVhub setzt sie nicht, der Kern kennt sie noch nicht (nur 0.0 gilt).
        "standby_power_w": fl(0.0),
    });
    Ok((id, j, max_power, max_ac, ac_eff, nominal, dc_eff))
}

// ── Auftrag ─────────────────────────────────────────────────────────────────────────────────────

/// Messwert eines Speichers: (Zeitstempel ms, Wert).
pub type Measurement = Option<(i64, f64)>;

/// Eingabe der Auflösung.
pub struct Input<'a> {
    pub config: &'a Value,
    pub profiles: &'a Map<String, Value>,
    /// Prognose je Schlüssel: (Unix-Sekunden, Wert), aufsteigend.
    pub series: &'a dyn Fn(&str) -> Option<Vec<(f64, f64)>>,
    pub measurement: &'a dyn Fn(&str) -> Measurement,
    /// Alle Meldungen eines Geräte-Messwerts: (Unix-Sekunden, Wert), nach Zeit.
    pub history: &'a dyn Fn(&str) -> Vec<(f64, f64)>,
    /// `soc` des Lauf-Aufrufs.
    pub soc: &'a Map<String, Value>,
    pub now_ms: i64,
    /// Wie bisher (`/v1/optimize`): Geräte-/Zyklus-Warnungen sind Fehler (503). `false` = nur Warnung
    /// (Geplante-Haushaltsgeräte-Läufe über [`resolve`] direkt, die keine Antwort-Warnungen haben).
    pub strict_compat: bool,
    /// DVhub-Schicht: Ein Gerät, das gar nicht planbar ist (`appliance_not_planned`, z. B. frühester Start nach dem Steuerhorizont),
    /// fällt mit Warnung aus dem Plan, statt den ganzen Lauf scheitern zu lassen (Python `/v1/optimize` bricht ab).
    pub drop_unplannable_appliances: bool,
    /// `vehicle_available` des Lauf-Aufrufs (Python `PlanningRequest.vehicle_available`): je
    /// Fahrzeug-ID die Stecker-Flags je Steuer-Slot. Default (auch bei `/v1/optimize`): leer —
    /// wie bisher; dann bleibt `available` null, solange kein `charge_start_datetime` gesetzt ist.
    pub vehicle_available: &'a Map<String, Value>,
    /// Zeiten, in denen ein Auto nicht da ist (`{Kennung: [[von_ms, bis_ms], …]}`); die Auflösung macht daraus
    /// `vehicle_available` je Slot (ein Slot gilt als weg, wenn seine Mitte in einer Zeit liegt) und verknüpft sie mit
    /// einer gegebenen Liste. Leer: nichts ändert sich.
    pub vehicle_away: &'a Map<String, Value>,
    /// Messwerte, Anwesenheit und Sperren der Wärmeplanung. `None`: der Motor hat sie nicht, eine aktivierte
    /// Wärmequelle ist dann [`Resolve::Unsupported`].
    pub thermal: Option<&'a super::thermal::ThermalWorld<'a>>,
    /// Merkzettel der weichen Reserve aus dem letzten Lauf, je Akku-Kennung (A-P09-46); leer nach einem Neustart.
    pub soft_memory: &'a std::collections::BTreeMap<String, super::soft_reserve::Memory>,
}

/// Ergebnis: Kern-JSON und was Lösung/Plan brauchen.
#[derive(Debug, Clone)]
pub struct Task {
    pub kernel: Value,
    pub grid: TimeGrid,
    pub forecasts: Forecasts,
    pub battery_ids: Vec<String>,
    pub vehicle_ids: Vec<String>,
    pub storages: Vec<Storage>,
    /// (battery_index, max_ac_charge_power_w, ac_to_dc_efficiency) je Wechselrichter.
    pub inverters: Vec<(Option<usize>, f64, f64)>,
    pub vehicle_targets: Vec<Option<(f64, Option<i64>)>>,
    pub warnings: Vec<Value>,
    /// Ein Akku hat eine feste Reserve.
    pub reserve: bool,
    /// Ein Akku hat eine weiche Reserve (A-P09-46).
    pub soft: bool,
    /// Merkzettel der weichen Reserve je Akku für den nächsten Lauf, noch ohne die geplanten Ladestände.
    pub soft_memory: Vec<Option<super::soft_reserve::Memory>>,
    /// Je Akku: der Adapter führt die PV-Ladegrenze des Plans aus (`adapter_supports_pv_charge_limit`, EOS v0.4.2 #1692).
    pub pv_limitable: Vec<bool>,
    pub import_limit_w: Option<f64>,
    /// Geplante Haushaltsgeräte (Reihenfolge wie `appliance_ids`).
    pub appliance_ids: Vec<String>,
    pub appliances: Vec<super::appliances::AppliancePlanInput>,
    /// Quellen-Kennungen der geplanten Wärmegeräte (`task.thermal[i].source_id`, Reihenfolge wie `problem.thermal`).
    pub thermal_ids: Vec<String>,
    /// Geplante Wärmegeräte (`task.thermal`, Reihenfolge wie `problem.thermal`): Bänder, Anwesenheit und
    /// Kennungen für die Ausgabe (`solution.py`) und die Wärmepläne.
    pub thermal: Vec<super::thermal::ThermalDevice>,
}

fn warning(code: &str, message: String, device: &str) -> Value {
    json!({"code": code, "message": message, "devices": [device]})
}

fn date_s(v: Option<&Value>) -> R<Option<f64>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => crate::jsdate::date_parse(s)
            .map(|ms| Some(ms as f64 / 1000.0))
            .ok_or_else(|| Resolve::Invalid(format!("invalid datetime {s:?}"))),
        Some(_) => unsupported("Zeitpunkt ohne Text"),
    }
}

/// Legacy-Normalisierung der Optimization-Sektionen
/// (`~/.worktrees/ohm-voll-py/src/akkudoktoreos/optimization/optimization.py`:
/// `normalize_optimization_settings`, aufgerufen vom Pydantic-Before-Validator
/// `OptimizationCommonSettings.normalize_legacy_settings`, `migration=True` – läuft beim Laden der
/// Konfiguration, also VOR jeder Planung). Sie entscheidet u. a., ob Python überhaupt einen Tail
/// plant und welchen Endwert-Modus es meldet:
///
/// - "classic"-Legacy (ohne `algorithm`/`genetic`/`genetic0`, aber `hours` oder `penalty` im
///   `optimization`-Objekt): `data.setdefault("tail_horizon_hours", 0)` und
///   `data.setdefault("terminal_value_mode", "FIXED")` (plus `interval_sec=3600`). Damit liefert
///   `request/grid.py::build_time_grid` `requested_tail_slots = min(tail_horizon_hours*per_hour,
///   budget) = 0` → `slice_forecasts` schneidet bei `first+control` → leere `tail_*`-Arrays in
///   `request/request.py::_problem`; und `request/request.py::_objective` meldet
///   `terminal_value.mode = "FIXED"` (Stellenwert-Default des Feldes wäre `"AUTO"`).
/// - `genetic`/`genetic0`-Sektionen: `former_planning_values` verschiebt alle vorhandenen Felder
///   aus `FORMER_PLANNING_FIELDS` per `setdefault` in die kanonischen Schlüssel (in genetic0 ohne
///   `horizon_hours`; `penalties` als Text wird als JSON geparst); `algorithm == "GENETIC0"`
///   setzt zusätzlich `interval_sec=3600` und `measurement_max_age_seconds=86400` als Defaults.
///
/// `setdefault`-Semantik: ein bereits vorhandener kanonischer Schlüssel gewinnt.
fn normalize_optimization(value: Option<&Value>) -> Value {
    // Python: `if not isinstance(value, dict): return value` – sonst nichts zu verschieben.
    let Some(obj) = value.and_then(Value::as_object) else {
        return value.cloned().unwrap_or(Value::Null);
    };
    let mut data = obj.clone();
    // Python `or {}`: null/leer gilt als „nicht gesetzt".
    let section = |data: &mut Map<String, Value>, key: &str| -> Option<Value> {
        match data.remove(key) {
            Some(v) if v.as_object().is_some_and(|m| !m.is_empty()) => Some(v),
            _ => None,
        }
    };
    // Python `data.pop("algorithm", None)` liefert None auch bei explizitem null.
    let algorithm = data.remove("algorithm").filter(|v| !v.is_null());
    let genetic = section(&mut data, "genetic");
    let genetic0 = section(&mut data, "genetic0");
    let is_genetic0 = algorithm.as_ref().and_then(Value::as_str) == Some("GENETIC0");
    // `classic`: ohne Algorithmus und ohne Genetic-Sektionen ließ 0.4.0rc3 GENETIC mit
    // `hours`/`penalty` laufen.
    let classic = !is_genetic0
        && algorithm.is_none()
        && genetic.is_none()
        && genetic0.is_none()
        && (data.contains_key("hours") || data.contains_key("penalty"));
    // `former_planning_values` + `setdefault` für alle verschiebbaren Felder.
    let legacy = if is_genetic0 { genetic0.as_ref() } else { genetic.as_ref() };
    for name in [
        "interval_sec",
        "horizon_hours",
        "tail_horizon_hours",
        "measurement_max_age_seconds",
        "terminal_value_mode",
        "terminal_value_euro_per_kwh",
        "terminal_value_window_hours",
        "penalties",
    ] {
        if is_genetic0 && name == "horizon_hours" {
            continue; // GENETIC0: `horizon_hours` war kein Planungshorizont.
        }
        let Some(v) = legacy.and_then(|l| l.get(name)) else { continue };
        let v = if name == "penalties" && v.is_string() {
            serde_json::from_str(v.as_str().unwrap_or_default()).unwrap_or_else(|_| v.clone())
        } else {
            v.clone()
        };
        data.entry(name.to_string()).or_insert(v);
    }
    if let Some(v) = data.remove("interval") {
        data.entry("interval_sec".to_string()).or_insert(v);
    }
    if let Some(v) = data.remove("hours") {
        data.entry("horizon_hours".to_string()).or_insert(v);
    }
    if let Some(v) = data.remove("penalty")
        && let Some(f) = v.as_f64()
    {
        data.entry("penalties".to_string()).or_insert(json!({ "ev_soc_miss": f }));
    }
    if is_genetic0 {
        data.entry("interval_sec".to_string()).or_insert(json!(3600));
        data.entry("measurement_max_age_seconds".to_string()).or_insert(json!(86_400));
    }
    if classic {
        data.entry("interval_sec".to_string()).or_insert(json!(3600));
        data.entry("tail_horizon_hours".to_string()).or_insert(json!(0));
        data.entry("terminal_value_mode".to_string()).or_insert(json!("FIXED"));
    }
    Value::Object(data)
}

pub fn resolve(inp: &Input) -> R<Task> {
    let cfg = inp.config;
    let (opt, grid, tzname) = resolve_grid(inp)?;
    let fixed_value = super::soft_reserve::reserve_value(opt.pointer("/penalties/battery_reserve_value"))?;
    let DeviceGroups { batteries, vehicles, inverters, home_appliances, heat_sources } =
        device_groups(&at(cfg, &["devices"]).cloned().unwrap_or(json!({})))?;
    let clock = super::appliances::Clock { tz: tzname.clone() };
    let mut appliance_settings = Vec::new();
    for a in &home_appliances {
        appliance_settings.push(super::appliances::ApplianceSettings::parse(a, &|v| date_s(v))?);
    }
    check_soc_ids(inp, &batteries, &vehicles)?;
    // Python `PlanningRequest.vehicle_available` (`optimization/request/request.py`): je Fahrzeug-ID
    // der Steckerstatus als bool pro Steuer-Slot ab Slot 0 ("one value per slot from the run on");
    // ein Fahrzeug ohne Eintrag ist durchgehend angesteckt. Die Liste kommt aus dem Lauf-Aufruf
    // (`DeviceResolver(grid, soc, self.vehicle_available, …)` in `request.py::resolve`), hier aus
    // dem Top-Level-Eingabefeld `vehicle_available` des Aufrufs (`Input.vehicle_available`;
    // Default leer, wie bisher); fremde IDs sind ein Fehler
    // (`DeviceResolver.resolve`: "Plug-in times supplied for unconfigured vehicles: …").
    let merged_available: Map<String, Value>;
    let vehicle_available = if inp.vehicle_away.is_empty() {
        inp.vehicle_available
    } else {
        merged_available = merge_vehicle_away(inp, &vehicles, &grid);
        &merged_available
    };
    check_plug_in_ids(vehicle_available, &vehicles)?;
    // Prognosen
    let read = |key: &str, energy: bool| read_forecast(inp, &grid, key, energy);
    let fc = slice_forecasts(
        &grid,
        read("pvforecast_ac_power", true)?,
        read("loadforecast_power_w", true)?,
        read("elecprice_marketprice_wh", false)?,
        read("feed_in_tariff_wh", false)?,
    )?;
    let max_age = int(at(&opt, &["measurement_max_age_seconds"])).unwrap_or(300);
    let mut warnings = Vec::new();
    let reserve_in = ReserveIn { start_s: grid.start_s, interval: grid.interval, slots: grid.control, tz: tzname.clone() };
    let (storages, reserve_targets_json, full_charge_targets_json, load_margin_wh) =
        resolve_batteries(inp, &batteries, &grid, &fc, &reserve_in, max_age, &mut warnings)?;
    let (vehicle_targets, vehicle_targets_json, vehicle_storages) =
        resolve_vehicles(inp, &vehicles, &grid, vehicle_available, max_age, &mut warnings)?;
    // Wechselrichter
    let (attached, inv_json, inv_info) = resolve_inverters(inp, &inverters, &storages, &mut warnings)?;
    // Weiche Reserve (A-P09-46): braucht den Wirkungsgrad des Wechselrichters, daher erst nach den Wechselrichtern.
    let (soft_json, soft_memory) =
        resolve_soft_reserves(inp, &batteries, &storages, &inv_info, &inv_json, &warnings, (&grid, &reserve_in, &fc, fixed_value))?;
    if inv_json.is_empty() {
        return bad("Configure an inverter to model PV and grid energy flows.");
    }
    if let Some(m) = storages.iter().find(|s| !attached.contains(&s.id)) {
        return bad(format!("Battery {} has no inverter: set battery_id of an inverter to it.", m.id));
    }
    // Haushaltsgeräte (`DeviceResolver.resolve`, nach den Wechselrichtern)
    let (appliance_ids, appliance_inputs) = plan_appliances(inp, &appliance_settings, &grid, &clock, &mut warnings)?;
    // Wärmegeräte (`ThermalResolver.resolve_available`, nach den Haushaltsgeräten)
    let thermal_outcome = super::thermal::resolve_available(inp.config, &heat_sources, &grid, inp.series, inp.thermal)?;
    warnings.extend(thermal_outcome.warnings.iter().cloned());
    let thermal_json: Vec<Value> = thermal_outcome.devices.iter().map(|d| d.params.clone()).collect();
    let (thermal_comfort, thermal_protection) = thermal_penalties(&thermal_outcome.devices);
    let thermal_devices = thermal_outcome.devices;
    let (appliance_json, appliance_cycles, appliance_space) = appliance_kernel_inputs(&appliance_inputs);
    let rates = tail_charge_rates(&storages);
    // Problem
    let (import_limit, export_limit) = grid_limits(cfg)?;
    let direct_marketing = flag(at(cfg, &["feedintariff", "direct_marketing_enabled"]), false);
    let problem = build_problem(
        &grid,
        &fc,
        &storages,
        &vehicle_storages,
        (inv_json, appliance_json, appliance_cycles, thermal_json),
        (import_limit, export_limit),
        direct_marketing,
        &load_margin_wh,
    );
    let (search, export_levels, pv_switchable) = search_settings(&opt, &batteries)?;
    // Zielfunktion
    // Python `request/request.py::_objective`: der Modus ist genau das Konfigurationsfeld
    // (`auto = str(settings.terminal_value_mode) == "AUTO"`, Feld-Default "AUTO"); "FIXED" kommt
    // z. B. als Legacy-Default aus `normalize_optimization_settings` (siehe oben).
    let auto = at(&opt, &["terminal_value_mode"]).and_then(Value::as_str).unwrap_or("AUTO") == "AUTO";
    let window_slots = (int(at(&opt, &["terminal_value_window_hours"])).unwrap_or(24) * grid.slots_per_hour()).max(1) as usize;
    let (window_est, tail_est) =
        appliance_load_estimates(&grid, &fc, &appliance_inputs, &clock, auto && !storages.is_empty(), window_slots)?;
    let tail_export = tail_export_levels(&storages, &export_levels, &inv_info, direct_marketing, export_limit);
    let objective = build_objective(
        cfg,
        &opt,
        &grid,
        ObjectiveParts {
            auto,
            window_slots,
            rates: &rates,
            discharge_limit: tail_discharge_limit(&storages, &search)?,
            tail_export: &tail_export,
            window_est,
            tail_est,
            pv_switchable: &pv_switchable,
            vehicle_targets_json: &vehicle_targets_json,
            full_charge_targets_json: &full_charge_targets_json,
            reserve_targets_json: &reserve_targets_json,
            thermal_penalties: (thermal_comfort, thermal_protection),
        },
    );
    let mut objective = objective;
    // Ohne weiche Reserve bleibt die Eingabe des Kerns genau wie bisher.
    let soft = soft_json.iter().any(|r| !r.is_null());
    if soft {
        objective["soft_reserves"] = Value::Array(soft_json);
    }
    let reserve = reserve_targets_json.iter().any(|r| !r.is_null());
    let mut all = storages.clone();
    all.extend(vehicle_storages);
    // `ConfigOptimizationRequest.resolve` (`/v1/optimize`): die Antwort hat keine Warnungen, also ist ein Gerät oder
    // Zyklus, der nicht passt, ein Fehler wie in 0.4.0rc3 – außer bei einem laufenden Programm.
    check_strict_compat(inp, &warnings, &appliance_ids, &appliance_inputs)?;
    Ok(Task {
        kernel: json!({
            "schema": 1, "problem": problem, "objective_settings": objective, "search_settings": search,
            "search_space": {"appliances": appliance_space}, "start": null, "affected": [], "threads": null,
        }),
        battery_ids: batteries.iter().map(device_id_of).collect(),
        vehicle_ids: vehicles.iter().map(device_id_of).collect(),
        storages: all,
        inverters: inv_info.iter().map(|(b, m, e, _)| (*b, *m, *e)).collect(),
        vehicle_targets,
        warnings,
        reserve,
        soft,
        soft_memory,
        pv_limitable: batteries.iter().map(|b| flag(b.get("adapter_supports_pv_charge_limit"), false)).collect(),
        import_limit_w: import_limit,
        appliance_ids,
        appliances: appliance_inputs,
        thermal_ids: thermal_devices.iter().map(|d| d.source_id.clone()).collect(),
        thermal: thermal_devices,
        grid,
        forecasts: fc,
    })
}

struct DeviceGroups {
    batteries: Vec<Value>,
    vehicles: Vec<Value>,
    inverters: Vec<Value>,
    home_appliances: Vec<Value>,
    heat_sources: Vec<Value>,
}

fn device_id_of(d: &Value) -> String {
    d.get("device_id").and_then(Value::as_str).unwrap_or_default().to_string()
}

/// Geräte je Gruppe aus `devices` (Grenzen `max_<gruppe>` geprüft für Akkus, Fahrzeuge, Wechselrichter und Haushaltsgeräte, nicht für Wärmequellen;
/// Kennungen über alle Gruppen eindeutig).
fn device_groups(devices: &Value) -> R<DeviceGroups> {
    // Geräte einer Gruppe: Der Objektschlüssel ist die Geräte-ID (Python keyt die Gruppen),
    // `device_id` nur, wenn es als Text gesetzt ist; fehlt es (oder ist es null), gilt der Schlüssel.
    let keyed = |o: &Map<String, Value>| -> Vec<Value> {
        o.iter()
            .map(|(k, v)| match v.as_object() {
                Some(m) if m.get("device_id").is_none_or(Value::is_null) => {
                    let mut m = m.clone();
                    m.insert("device_id".into(), json!(k));
                    Value::Object(m)
                }
                _ => v.clone(),
            })
            .collect()
    };
    let group = |name: &str| -> R<Vec<Value>> {
        let entries: Vec<Value> = devices.get(name).and_then(Value::as_object).map(keyed).unwrap_or_default();
        if let Some(max) = int(devices.get(format!("max_{name}").as_str()))
            && entries.len() as i64 > max
        {
            return bad(format!("devices.{name} exceeds configured maximum {max}."));
        }
        Ok(entries)
    };
    let batteries = group("batteries")?;
    let vehicles = group("electric_vehicles")?;
    let inverters = group("inverters")?;
    let home_appliances = group("home_appliances")?;
    let heat_sources: Vec<Value> = devices.get("heat_sources").and_then(Value::as_object).map(keyed).unwrap_or_default();
    let mut ids: Vec<String> =
        batteries.iter().chain(&vehicles).chain(&inverters).chain(&home_appliances).chain(&heat_sources).map(device_id_of).collect();
    let n = ids.len();
    ids.sort();
    ids.dedup();
    if ids.len() != n {
        return bad("Configured device IDs must be unique across device groups.");
    }
    Ok(DeviceGroups { batteries, vehicles, inverters, home_appliances, heat_sources })
}

/// `vehicle_available` mit den Abwesenheitszeiten des Aufrufs verknüpft: ein Slot gilt als weg, wenn seine Mitte in einer Zeit
/// liegt; Autos ohne Eintrag unter den Fahrzeugen und leere Zeitlisten bleiben unberührt.
fn merge_vehicle_away(inp: &Input, vehicles: &[Value], grid: &TimeGrid) -> Map<String, Value> {
    let mut m = inp.vehicle_available.clone();
    for (id, windows) in inp.vehicle_away {
        // Ein Auto, das gerade nicht angemeldet ist, braucht keine Zeiten.
        if !vehicles.iter().any(|v| device_id_of(v) == *id) {
            continue;
        }
        let windows: Vec<(f64, f64)> = windows
            .as_array()
            .map(|a| a.iter().filter_map(|w| Some((w.get(0)?.as_f64()?, w.get(1)?.as_f64()?))).collect())
            .unwrap_or_default();
        if windows.is_empty() {
            continue;
        }
        let given = m.get(id).and_then(Value::as_array).cloned();
        let list: Vec<Value> = (0..grid.control)
            .map(|slot| {
                let mid_ms = (grid.slot_start_s(slot as i64) as f64 + grid.interval as f64 / 2.0) * 1000.0;
                let away = windows.iter().any(|(a, b)| mid_ms >= *a && mid_ms < *b);
                let plugged = given.as_ref().and_then(|g| g.get(slot)).and_then(Value::as_bool).unwrap_or(true);
                json!(plugged && !away)
            })
            .collect();
        m.insert(id.clone(), Value::Array(list));
    }
    m
}

/// Ein Fahrzeug: Speicher aus dem Profil, Stecker- und Startfenster (`available`), Ziel-SoC mit Frist und Wertstufen.
/// Gibt Speicher, Fristen-Slot und das Zielprotokoll zurück.
fn resolve_vehicle(
    inp: &Input,
    v: &Value,
    grid: &TimeGrid,
    vehicle_available: &Map<String, Value>,
    max_age: i64,
    warnings: &mut Vec<Value>,
) -> R<(Storage, Option<i64>, Value)> {
    let id = device_id_of(v);
    let soc = soc_or_warn(inp, max_age, &id, true, warnings);
    let (mut s, _) = resolve_storage(v, inp.profiles, true, soc, None, &[])?;
    // Verfügbare Slots (Python `DeviceResolver._vehicle_available`, `request/devices.py`):
    // angesteckt je Slot aus dem Eingabefeld `vehicle_available` (Default: durchgehend,
    // Fahrzeug ohne Eintrag → `available` bleibt null) und ab dem frühesten Ladestart
    // (`charge_start_datetime` einer > Beobachtung): Slot >= erster Slot nach dem Start
    // (aufgerundet) UND im Fenster, wenn eines gesetzt ist. Wrong length ist ein Fehler.
    let obs = inp.now_ms as f64 / 1000.0;
    let charge_start = date_s(v.get("charge_start_datetime"))?.filter(|t| *t > obs);
    if let Some(w) = vehicle_available.get(&id)
        && !w.is_array()
    {
        return bad(format!("Plug-in times of {id} must be a list of booleans."));
    }
    if let Some(w) = vehicle_available.get(&id).and_then(Value::as_array)
        && w.len() != grid.control
    {
        return bad(format!("Plug-in times of {id} need {} values (one per slot), got {}.", grid.control, w.len()));
    }
    if vehicle_available.contains_key(&id) || charge_start.is_some() {
        let plug: Vec<bool> = vehicle_available
            .get(&id)
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|x| x.as_bool().unwrap_or(false)).collect())
            .unwrap_or_default();
        let avail: Vec<Value> = (0..grid.control as i64)
            .map(|slot| {
                json!(charge_start.is_none_or(|cs| slot >= grid.slot_of(cs, true)) && plug.get(slot as usize).copied().unwrap_or(true))
            })
            .collect();
        s.json.insert("available".into(), Value::Array(avail));
    }
    let deadline = vehicle_deadline_slot(v, grid, charge_start, warnings)?;
    let steps = match v.get("soc_value_steps") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return bad("soc_value_steps"),
    };
    let steps_json: Vec<Value> = steps
        .iter()
        .map(|st| {
            let pair = st.as_array().cloned().unwrap_or_default();
            Value::Array(pair.iter().map(|x| fl(x.as_f64().unwrap_or(f64::NAN))).collect())
        })
        .collect();
    if let Some(first) = steps.first().and_then(|s| s.get(1)).and_then(Value::as_f64)
        && !(s.capacity_wh / 1000.0 * first).is_finite()
    {
        {
            return bad(format!(
                "devices.electric_vehicles.{id}.soc_value_steps: the amounts are too large for the capacity of the vehicles. Check them and the capacities (profile_adjustment.nominal_capacity_wh or the battery profile)."
            ));
        }
    }
    let target = json!({"target_soc_pct": fl(s.resolved_min_soc), "deadline_slot": deadline, "value_steps": steps_json});
    Ok((s, deadline, target))
}

/// SoC eines Geräts: der Wert des Lauf-Aufrufs, sonst der frische Messwert `<id>-soc-factor` (in Prozent), sonst 0 % mit Warnung.
fn soc_or_warn(inp: &Input, max_age: i64, id: &str, is_vehicle: bool, warnings: &mut Vec<Value>) -> f64 {
    if let Some(v) = inp.soc.get(id).and_then(Value::as_f64) {
        return v;
    }
    let obs = inp.now_ms as f64 / 1000.0;
    let cause = match (inp.measurement)(&format!("{id}-soc-factor")) {
        Some((ms, v)) if (ms as f64 / 1000.0) <= obs => {
            if obs - ms as f64 / 1000.0 > max_age as f64 || !v.is_finite() || !(0.0..=1.0).contains(&v) {
                "Invalid or stale SoC factor".to_string()
            } else {
                return v * 100.0;
            }
        }
        _ => "No SoC record".to_string(),
    };
    warnings.push(warning(
        if is_vehicle { "vehicle_soc_missing" } else { "battery_soc_missing" },
        format!("No usable fresh state of charge for {id}; it is planned as 0 % (not a measurement): {cause}."),
        id,
    ));
    0.0
}

/// Suchparameter des Kerns (`search_settings`); dazu je Akku die Netzeinspeise-Stufen und ob PV-Laden schaltbar ist.
fn search_settings(opt: &Value, batteries: &[Value]) -> R<(Value, Vec<Vec<f64>>, Vec<bool>)> {
    let mut export_levels = Vec::new();
    let mut pv_switchable = Vec::new();
    let mut pv_limitable = Vec::new();
    for b in batteries {
        let rates = match b.get("grid_export_rates") {
            None => vec![0.25, 0.5, 0.75, 1.0],
            Some(Value::Null) => vec![1.0],
            Some(v) => {
                let mut r = floats_of(Some(v)).ok_or_else(|| Resolve::Invalid("grid_export_rates".into()))?;
                r.sort_by(f64::total_cmp);
                r.dedup_by(|a, b| a.to_bits() == b.to_bits());
                r
            }
        };
        export_levels.push(rates);
        pv_switchable.push(flag(b.get("pv_charge_switchable"), false));
        pv_limitable.push(flag(b.get("adapter_supports_pv_charge_limit"), false));
    }
    let effort = at(opt, &["search", "effort"]).and_then(Value::as_str).unwrap_or("NORMAL");
    let (dp, passes) = match effort {
        "LOW" => (10_000, 4),
        "NORMAL" => (30_000, 8),
        "HIGH" => (100_000, 12),
        other => return bad(format!("search effort {other}")),
    };
    let budget = num(at(opt, &["search", "time_budget_seconds"]));
    let search = json!({
        "discharge_levels": fls(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0]),
        "export_levels": fls(&[0.5, 1.0]),
        "pv_charge_switchable": true,
        // /v1/optimize plant das Entladen nur an/aus (binary_discharge).
        "battery_discharge_levels": batteries.iter().map(|_| fls(&[1.0])).collect::<Vec<_>>(),
        "battery_export_levels": export_levels.iter().map(|r| fls(r)).collect::<Vec<_>>(),
        "battery_pv_switchable": pv_switchable,
        // v0.4.2 (#1692): PV-Ladegrenze je Akku, wo der Adapter sie ausführt (`adapter_supports_pv_charge_limit`).
        "battery_pv_limitable": pv_limitable,
        "soc_nodes": 15, "soc_nodes_max": 301, "dp_transitions": dp, "pair_levels": 2, "pair_cells": 20, "pair_corridor": 1,
        "pair_moves": ["eb"], "thermal_order": "firstlast", "start_orders": ["batteries_first", "vehicles_first"],
        "rule_starts": true, "vehicle_frozen_view": true, "warm_start_compare": true, "warm_start_keep_margin_eur": fl(0.01),
        "secure_targets": true, "refine_factor": 4, "random_starts": 4, "random_start_noise": fl(0.3), "max_passes": passes,
        "time_budget_s": opt_fl(budget), "min_improvement_eur": fl(1e-9), "appliance_joint_limit": 400,
    });
    Ok((search, export_levels, pv_switchable))
}

/// Strenge Verträglichkeit mit `/v1/optimize`: ein Gerät oder Zyklus, der nicht passt, ist ein Fehler (Antwort ohne Warnungen).
/// Ausnahmen: ein laufendes Programm (festes Endslot) und mit `drop_unplannable_appliances` nicht planbare Geräte.
fn check_strict_compat(
    inp: &Input,
    warnings: &[Value],
    appliance_ids: &[String],
    appliance_inputs: &[super::appliances::AppliancePlanInput],
) -> R<()> {
    if inp.strict_compat {
        for w in warnings {
            let code = w["code"].as_str().unwrap_or_default();
            let message = w["message"].as_str().unwrap_or_default().to_string();
            if code == super::appliances::APPLIANCE_COUNT_INVALID {
                return bad(message);
            }
            if code != super::appliances::APPLIANCE_NOT_PLANNED && code != super::appliances::APPLIANCE_CYCLES_REDUCED {
                continue;
            }
            let device = w["devices"][0].as_str().unwrap_or_default();
            match appliance_ids.iter().position(|id| id == device) {
                None if code == super::appliances::APPLIANCE_NOT_PLANNED && inp.drop_unplannable_appliances => {}
                None => return bad(message),
                Some(i) if code == super::appliances::APPLIANCE_CYCLES_REDUCED && appliance_inputs[i].model.pinned_end_slot == 0 => {
                    return bad(message);
                }
                Some(_) => {}
            }
        }
    }
    Ok(())
}

/// Akkus: Speicher mit Reserve-Boden und periodischer Vollladung; dazu die Zielprotokolle für Reserve und Vollladung.
fn resolve_batteries(
    inp: &Input,
    batteries: &[Value],
    grid: &TimeGrid,
    fc: &Forecasts,
    reserve_in: &ReserveIn,
    max_age: i64,
    warnings: &mut Vec<Value>,
) -> R<(Vec<Storage>, Vec<Value>, Vec<Value>, Vec<f64>)> {
    let mut storages = Vec::new();
    let mut reserve_targets_json = Vec::new();
    let mut full_charge_targets_json = Vec::new();
    let mut load_margin_wh: Vec<f64> = Vec::new();
    for b in batteries {
        let id = device_id_of(b);
        let soc = soc_or_warn(inp, max_age, &id, false, warnings);
        let mode = reserve_mode(b)?;
        let floor = (mode == ReserveMode::Window).then_some(reserve_in);
        let (mut s, r) = resolve_storage(b, inp.profiles, false, soc, floor, &fc.price_per_wh)?;
        // Periodische Vollladung (`request/devices.py::resolve`): fällig innerhalb des Horizonts,
        // dann wird die Obergrenze auf das Ziel angehoben, damit der Akku es erreichen kann; das
        // Ziel wird nur erzwungen, wenn Netzladen erlaubt ist. Eine Vollladung, die auf ihren
        // Fertigmelde-Zähler wartet, wird in den ersten Slots gehalten (`full_charge_hold_slots`).
        let name = b.get("battery_profile").and_then(Value::as_str).unwrap_or("generic-lfp");
        let profile_doc = inp.profiles.get(&format!("battery/{name}"));
        let observation_s = inp.now_ms as f64 / 1000.0;
        let due = full_charge_due(b, profile_doc, soc, grid, observation_s, inp.history)?;
        if let Some((target, enforced, held)) = due {
            let hi = target.max(s.max_soc_pct);
            s.json.insert("max_soc_pct".into(), fl(hi));
            s.json.insert("full_charge_hold_slots".into(), json!(held));
            s.max_soc_pct = hi;
            full_charge_targets_json.push(enforced.unwrap_or(Value::Null));
        } else {
            full_charge_targets_json.push(Value::Null);
        }
        if mode == ReserveMode::LoadMargin {
            // Die Reserve ist Verbrauch, den die Prognose verfehlen kann: kein Boden, kein Ziel (`devices.py::resolve`).
            let margin = load_margin(b, &s, reserve_in, grid.first_slot_fraction())?;
            if !margin.is_empty() {
                let held = if load_margin_wh.is_empty() { vec![0.0; margin.len()] } else { load_margin_wh };
                load_margin_wh = held.iter().zip(&margin).map(|(a, b)| a + b).collect();
            }
        }
        storages.push(s);
        reserve_targets_json.push(r.unwrap_or(Value::Null));
    }
    Ok((storages, reserve_targets_json, full_charge_targets_json, load_margin_wh))
}

/// Wechselrichter: je Gerät JSON und (Akku-Index, max. AC-Leistung, AC-Wirkungsgrad, max. Leistung); jeder Akku hängt an höchstens
/// einem Wechselrichter. Gibt außerdem die angehängten Akku-Kennungen zurück.
#[allow(clippy::type_complexity)]
fn resolve_inverters(
    inp: &Input,
    inverters: &[Value],
    storages: &[Storage],
    warnings: &mut Vec<Value>,
) -> R<(Vec<String>, Vec<Value>, Vec<(Option<usize>, f64, f64, f64)>)> {
    let index_of = |bid: &str| storages.iter().position(|s| s.id == bid);
    let mut attached: Vec<String> = Vec::new();
    let mut inv_json = Vec::new();
    let mut inv_info = Vec::new();
    for inv in inverters {
        let bid = inv.get("battery_id").and_then(Value::as_str);
        let idx = match bid {
            Some(b) => match index_of(b) {
                Some(i) => Some(i),
                None => {
                    return bad(format!(
                        "Inverter {} refers to battery '{b}', which is not configured in devices.batteries.",
                        device_id_of(inv)
                    ));
                }
            },
            None => None,
        };
        if let Some(b) = bid {
            if attached.iter().any(|a| a == b) {
                return bad(format!("Battery {b} has more than one inverter."));
            }
            attached.push(b.to_string());
        }
        let (iid, j, max_power, max_ac, ac_eff, _, _) = resolve_inverter(inv, inp.profiles, idx)?;
        if max_power == 0.0 {
            warnings.push(warning("inverter_no_power", format!("The profile of inverter {iid} allows no power at its ambient temperature. It is planned with 0 W AC power: its own battery is planned without discharging and without grid charging. The plan does not lock the battery. Other inverters and their batteries are planned as usual."), &iid));
        }
        inv_info.push((idx, max_ac, ac_eff, max_power));
        inv_json.push(j);
    }
    Ok((attached, inv_json, inv_info))
}

/// Weiche Reserve je Akku (JSON für den Kern und Merkzettel); `ctx` = Zeitraster, Reserve-Eingabe, Prognosen und optionaler Wert.
#[allow(clippy::type_complexity)]
fn resolve_soft_reserves(
    inp: &Input,
    batteries: &[Value],
    storages: &[Storage],
    inv_info: &[(Option<usize>, f64, f64, f64)],
    inv_json: &[Value],
    warnings: &[Value],
    ctx: (&TimeGrid, &ReserveIn, &Forecasts, Option<f64>),
) -> R<(Vec<Value>, Vec<Option<super::soft_reserve::Memory>>)> {
    let (grid, reserve_in, fc, fixed_value) = ctx;
    let mut soft_json = Vec::new();
    let mut soft_memory = Vec::new();
    for (i, b) in batteries.iter().enumerate() {
        let known = !warnings.iter().any(|w| w["code"] == "battery_soc_missing" && w["devices"][0] == storages[i].id.as_str());
        // Erst wenn die weiche Reserve aktiv ist, wird gerechnet (die Suche nach dem Ladepunkt ist nicht billig).
        let resolved = if is_soft_reserve(b)? {
            let inverter = inv_info.iter().zip(inv_json).find(|((bi, ..), _)| *bi == Some(i)).map(|((_, max_ac, eff, power), j)| {
                let best = best_of(Some(&j["dc_to_ac_efficiency_curve"])).unwrap_or(0.0);
                // Netz → Akku: bester Punkt, den Wechselrichter UND Akku zugleich erreichen (AC-Grenze, DC-Ladegrenze des Akkus).
                let side = ChargeSide { curve: j.get("ac_to_dc_efficiency_curve"), eff: *eff, power_w: *power, max_ac_w: *max_ac };
                (max_ac.min(*power), *eff, charge_best(&storages[i], Some(&side)), best)
            });
            soft_reserve(b, &storages[i], inverter, known, grid, reserve_in, fixed_value, fc, inp)?
        } else {
            None
        };
        let (json, memory) = resolved.map_or((Value::Null, None), |r| (r.json, r.memory));
        soft_json.push(json);
        soft_memory.push(memory);
    }
    Ok((soft_json, soft_memory))
}

/// Größte Komfort- und Schutzstrafe [EUR/Kh] über alle Wärmegeräte; ohne Gerät die Vorgaben 100 und 1000.
fn thermal_penalties(devices: &[super::thermal::ThermalDevice]) -> (f64, f64) {
    if devices.is_empty() {
        (100.0, 1000.0)
    } else {
        (
            devices.iter().map(|d| d.comfort_eur_per_kh).fold(f64::NEG_INFINITY, f64::max),
            devices.iter().map(|d| d.protection_eur_per_kh).fold(f64::NEG_INFINITY, f64::max),
        )
    }
}

/// Geräte für den Kern: Laufenergie mit festgehaltener Last, Zyklenzahl und Suchraum (erlaubte Starts, Mindestabstand).
fn appliance_kernel_inputs(appliance_inputs: &[super::appliances::AppliancePlanInput]) -> (Vec<Value>, Vec<usize>, Vec<Value>) {
    let appliance_json: Vec<Value> = appliance_inputs
        .iter()
        .map(|p| {
            json!({
                "run_energy_wh": fls(&p.model.run_energy_wh),
                "pinned_load_wh": if p.model.run_in_progress() { fls(&p.model.pinned_load) } else { Value::Null },
            })
        })
        .collect();
    let appliance_cycles: Vec<usize> = appliance_inputs.iter().map(|p| p.runs.len().max(1)).collect();
    let appliance_space: Vec<Value> = appliance_inputs
        .iter()
        .map(|p| {
            let starts: Vec<Value> =
                if p.runs.is_empty() { vec![json!([])] } else { p.runs.iter().map(|r| json!(r.allowed_starts)).collect() };
            json!({"allowed_starts": starts, "min_gap_slots": p.separation.slots, "first_gap_slots": p.separation.after_now})
        })
        .collect();
    (appliance_json, appliance_cycles, appliance_space)
}

/// Netzanschluss-Grenzen aus der Konfiguration; jede muss größer als 0 sein, wenn gesetzt.
fn grid_limits(cfg: &Value) -> R<(Option<f64>, Option<f64>)> {
    let import_limit = num(at(cfg, &["devices", "grid_connection", "import_limit_w"]));
    let export_limit = num(at(cfg, &["devices", "grid_connection", "export_limit_w"]));
    // Python `GridConnectionSettings` (`devices/settings/gridsettings.py`): beide Grenzen sind
    // `gt=0` (erfasst bei der Konfigurations-Validierung, vor jeder Planung). `kombi-keine-einspeisung`
    // setzt `export_limit_w: 0`; Python scheitert dort (`ValidationError`), die Auflösung muss
    // ebenso scheitern (Aufnahme trägt `error` ohne `task`).
    for (name, l) in [("import_limit_w", import_limit), ("export_limit_w", export_limit)] {
        if let Some(l) = l
            && !(l > 0.0 && l.is_finite())
        {
            return bad(format!("devices.grid_connection.{name} Input should be greater than 0 (got {l})."));
        }
    }
    Ok((import_limit, export_limit))
}

/// Problem des Kerns: Slotdauer, PV und Last (erster Slot anteilig), Preise, Speicher, Wechselrichter, Geräte, Netzgrenzen und der
/// Nachlauf hinter dem Steuerhorizont. `parts` = (Wechselrichter, Haushaltsgeräte, Zyklen, Wärme) als JSON.
fn build_problem(
    grid: &TimeGrid,
    fc: &Forecasts,
    storages: &[Storage],
    vehicle_storages: &[Storage],
    parts: (Vec<Value>, Vec<Value>, Vec<usize>, Vec<Value>),
    limits: (Option<f64>, Option<f64>),
    direct_marketing: bool,
    // Reserve als Aufschlag auf die Last (EOS #1761); leer ohne. Slot 0 ist schon der Teil, der noch kommt.
    load_margin_wh: &[f64],
) -> Value {
    let (inv_json, appliance_json, appliance_cycles, thermal_json) = parts;
    let (import_limit, export_limit) = limits;
    let control = fc.control;
    let fraction = grid.first_slot_fraction();
    let mut pv = fc.pv_wh[..control].to_vec();
    let mut load = fc.load_wh[..control].to_vec();
    if fraction < 1.0 {
        pv[0] *= fraction;
        load[0] *= fraction;
    }
    if !load_margin_wh.is_empty() {
        load = load.iter().zip(load_margin_wh).map(|(load, margin)| load + margin).collect();
    }
    json!({
        "slot_duration_h": fl(grid.slot_duration_h()),
        "pv_wh": fls(&pv), "load_wh": fls(&load),
        "import_price_per_wh": fls(&fc.price_per_wh[..control]),
        "feed_in_tariff_per_wh": fls(&fc.tariff_per_wh[..control]),
        "batteries": storages.iter().map(|s| Value::Object(s.json.clone())).collect::<Vec<_>>(),
        "vehicles": vehicle_storages.iter().map(|s| Value::Object(s.json.clone())).collect::<Vec<_>>(),
        "inverters": inv_json,
        "appliances": appliance_json, "appliance_cycles": appliance_cycles, "thermal": thermal_json,
        "grid": {"import_limit_w": opt_fl(import_limit), "export_limit_w": opt_fl(export_limit)},
        "first_slot_fraction": fl(fraction),
        "direct_marketing": direct_marketing,
        "tail_pv_wh": fls(&fc.pv_wh[control..]), "tail_load_wh": fls(&fc.load_wh[control..]),
        "tail_import_price_per_wh": fls(&fc.price_per_wh[control..]),
        "tail_feed_in_tariff_per_wh": fls(&fc.tariff_per_wh[control..]),
        "load_margin_wh": fls(load_margin_wh),
    })
}

/// Tagesverbrauch der Haushaltsgeräte im Endwert-Fenster und im Nachlauf (nur bei `AUTO`-Endwert mit Speicher), sonst `null`.
fn appliance_load_estimates(
    grid: &TimeGrid,
    fc: &Forecasts,
    appliance_inputs: &[super::appliances::AppliancePlanInput],
    clock: &super::appliances::Clock,
    wanted: bool,
    window_slots: usize,
) -> R<(Value, Value)> {
    let control = fc.control;
    let (mut window_est, mut tail_est) = (Value::Null, Value::Null);
    if wanted {
        let end_slot = control + fc.tail_slots();
        let end = end_slot.min(fc.load_wh.len());
        let start = end.saturating_sub(window_slots);
        let slot0 = grid.start_s as f64;
        window_est = fls(&super::appliances::estimate_daily_load(
            appliance_inputs,
            slot0,
            end_slot as i64 - (end - start) as i64,
            end_slot as i64,
            false,
            clock,
        )?);
        if grid.requested_tail > 0 {
            tail_est = fls(&super::appliances::estimate_daily_load(appliance_inputs, slot0, control as i64, end_slot as i64, true, clock)?);
        }
    }
    Ok((window_est, tail_est))
}

/// Einspeise-Stufen für den Nachlauf: nur Stufen, die jeder Akku kann (Direktvermarktung, Entladeleistung, Wechselrichter), absteigend.
fn tail_export_levels(
    storages: &[Storage],
    export_levels: &[Vec<f64>],
    inv_info: &[(Option<usize>, f64, f64, f64)],
    direct_marketing: bool,
    export_limit: Option<f64>,
) -> Vec<f64> {
    let export_possible = |i: usize| -> bool {
        let s = &storages[i];
        direct_marketing
            && export_limit.is_none_or(|l| l > 0.0)
            && s.max_discharge_power_w > 0.0
            && s.capacity_wh > 0.0
            && inv_info.iter().any(|(bi, _, _, mp)| *bi == Some(i) && *mp > 0.0)
    };
    let mut shared: Option<Vec<f64>> = None;
    for (i, levels) in export_levels.iter().enumerate() {
        let set: Vec<f64> = if export_possible(i) { levels.clone() } else { Vec::new() };
        shared = Some(match shared {
            None => set,
            Some(prev) => prev.into_iter().filter(|x| set.iter().any(|y| y.to_bits() == x.to_bits())).collect(),
        });
    }
    let mut tail_export = shared.unwrap_or_default();
    tail_export.sort_by(|a, b| b.total_cmp(a));
    tail_export.dedup_by(|a, b| a.to_bits() == b.to_bits());
    tail_export
}

/// Bausteine der Zielfunktion, die `resolve` vorher berechnet hat.
struct ObjectiveParts<'a> {
    auto: bool,
    window_slots: usize,
    rates: &'a [f64],
    discharge_limit: f64,
    tail_export: &'a [f64],
    window_est: Value,
    tail_est: Value,
    pv_switchable: &'a [bool],
    vehicle_targets_json: &'a [Value],
    full_charge_targets_json: &'a [Value],
    reserve_targets_json: &'a [Value],
    thermal_penalties: (f64, f64),
}

/// `objective_settings` des Kerns: Endwert, Ziele, Strafen aus `optimization.penalties` und Netzbezugsstrafe.
fn build_objective(cfg: &Value, opt: &Value, grid: &TimeGrid, parts: ObjectiveParts) -> Value {
    let ObjectiveParts {
        auto,
        window_slots,
        rates,
        discharge_limit,
        tail_export,
        window_est,
        tail_est,
        pv_switchable,
        vehicle_targets_json,
        full_charge_targets_json,
        reserve_targets_json,
        thermal_penalties: (thermal_comfort, thermal_protection),
    } = parts;
    let penalties = at(opt, &["penalties"]).cloned().unwrap_or(json!({}));
    let pen = |k: &str, d: f64| penalties.get(k).and_then(Value::as_f64).unwrap_or(d);
    let import_penalty = num(at(cfg, &["devices", "grid_connection", "import_limit_penalty_eur_per_kwh"])).unwrap_or(10.0);
    let fixed = num(at(opt, &["terminal_value_euro_per_kwh"])).unwrap_or(0.0) / 1000.0;
    json!({
        "terminal_value": {
            "mode": if auto { "AUTO" } else { "FIXED" },
            "fixed_price_per_wh": fl(fixed),
            "lookahead": grid.requested_tail > 0,
            "window_slots": window_slots,
            "tail_charge_rates": fls(rates),
            "tail_discharge_limit": fl(discharge_limit),
            "tail_export_rates": fls(tail_export),
            "appliance_estimate_window_wh": window_est,
            "appliance_estimate_tail_wh": tail_est,
            "tail_pv_charge_switchable": pv_switchable.iter().all(|b| *b),
        },
        "vehicle_targets": vehicle_targets_json,
        "full_charge_targets": full_charge_targets_json,
        "reserve_targets": reserve_targets_json,
        "vehicle_miss_eur_per_pct": fl(pen("ev_soc_miss", 10.0)),
        "full_charge_miss_eur_per_pct": fl(pen("battery_full_charge_miss", 10.0)),
        "reserve_miss_eur_per_pct_h": fl(pen("battery_reserve_miss", 10.0)),
        "ac_break_even_factor": fl(pen("ac_charge_break_even", 1.0)),
        "import_limit_eur_per_kwh": fl(import_penalty),
        "thermal": {"comfort_eur_per_kh": fl(thermal_comfort), "protection_eur_per_kh": fl(thermal_protection), "terminal_scale": fl(1.0)},
    })
}

/// Normalisierte Optimierungs-Einstellungen, Zeitraster und Zeitzone des Laufs.
fn resolve_grid(inp: &Input) -> R<(Value, TimeGrid, String)> {
    let cfg = inp.config;
    // Python lädt `optimization` über `OptimizationCommonSettings.normalize_legacy_settings`
    // (`normalize_optimization_settings`, siehe dort) – alle Legacy-Verschiebungen (u. a.
    // `tail_horizon_hours=0` → leere `tail_*`-Arrays, `terminal_value_mode="FIXED"`) laufen vor
    // der Planung; ohne das läsen Rust Default 48/"AUTO" statt der Python-Werte.
    let opt = normalize_optimization(at(cfg, &["optimization"]));
    // Felder des Lauf-Aufrufs: nur `soc` (DVhub); Laufzeit-Prognosen wären neu.
    let tzname = at(cfg, &["general", "timezone"]).and_then(Value::as_str).unwrap_or(tz::BERLIN).to_string();
    let interval = int(at(&opt, &["interval_sec"])).unwrap_or(3600);
    if interval != 900 && interval != 3600 {
        return bad("Optimization slots must be 900 or 3600 seconds.");
    }
    let start_s = ems_start_s(inp.now_ms, interval, &tzname);
    let Some(horizon) = int(at(&opt, &["horizon_hours"])) else {
        return unsupported("optimization.horizon_hours nicht gesetzt");
    };
    // Python `grid.py::build_time_grid`: `requested_tail_slots = min(tail_horizon_hours*per_hour,
    // budget)`; 0 (auch als Legacy-Default, s. `normalize_optimization`) → leere `tail_*`-Arrays.
    let tail_h = int(at(&opt, &["tail_horizon_hours"])).unwrap_or(48);
    let grid = build_time_grid(interval, horizon, tail_h, int(at(cfg, &["prediction", "hours"])), start_s, inp.now_ms, &tzname)?;
    Ok((opt, grid, tzname))
}

/// Python `datetime.max` (9999-12-31T23:59:59 UTC) in Unix-Sekunden.
const DATETIME_MAX_S: i64 = 253_402_300_799;

/// Eine Prognosereihe auf das Zeitraster gelegt; `energy`: Leistung [W] in Energie je Slot [Wh] umgerechnet.
fn read_forecast(inp: &Input, grid: &TimeGrid, key: &str, energy: bool) -> R<Vec<f64>> {
    // Python `grid.start.add(hours=grid.prediction_hours)` (`grid.py::read_series`): pendulum nimmt die Stunden als C-`int`,
    // `datetime` reicht bis zum Jahr 9999; darüber `OverflowError`, der Lauf scheitert. Ohne die Grenze legte
    // `bounded_forecast_array` eine Reihe dieser Länge an (1e12 h: 8 TB) und der Prozess bräche ab.
    if grid.prediction_hours > i64::from(i32::MAX) {
        return bad("Python int too large to convert to C int");
    }
    if grid.start_s + grid.prediction_hours * 3600 > DATETIME_MAX_S {
        return bad("date value out of range");
    }
    let series = (inp.series)(key);
    let end = (grid.start_s + grid.prediction_hours * 3600) as f64;
    let mut v = eos_genetic::request::forecast::bounded_forecast_array(series.as_deref(), grid.origin_s as f64, end, grid.interval)
        .map_err(Resolve::Invalid)?;
    if energy {
        let f = grid.interval as f64 / 3600.0;
        for x in &mut v {
            *x *= f;
        }
    }
    Ok(v)
}

/// Fahrzeuge: Speicher, Ziel (SoC, Frist) und Zielprotokoll je Fahrzeug.
#[allow(clippy::type_complexity)]
fn resolve_vehicles(
    inp: &Input,
    vehicles: &[Value],
    grid: &TimeGrid,
    vehicle_available: &Map<String, Value>,
    max_age: i64,
    warnings: &mut Vec<Value>,
) -> R<(Vec<Option<(f64, Option<i64>)>>, Vec<Value>, Vec<Storage>)> {
    let mut vehicle_targets = Vec::new();
    let mut vehicle_targets_json = Vec::new();
    let mut vehicle_storages = Vec::new();
    for v in vehicles {
        let (s, deadline, target_json) = resolve_vehicle(inp, v, grid, vehicle_available, max_age, warnings)?;
        vehicle_targets.push(Some((s.resolved_min_soc, deadline)));
        vehicle_targets_json.push(target_json);
        vehicle_storages.push(s);
    }
    Ok((vehicle_targets, vehicle_targets_json, vehicle_storages))
}

/// Haushaltsgeräte planen (`resolve_appliance` je Gerät); Geräte, die draußen bleiben, fehlen im Ergebnis. Gibt Kennungen und
/// Planeingaben zurück.
fn plan_appliances(
    inp: &Input,
    appliance_settings: &[super::appliances::ApplianceSettings],
    grid: &TimeGrid,
    clock: &super::appliances::Clock,
    warnings: &mut Vec<Value>,
) -> R<(Vec<String>, Vec<super::appliances::AppliancePlanInput>)> {
    let many_appliances = appliance_settings.len() > super::appliances::MAX_EXACT_APPLIANCES;
    let observation_s = inp.now_ms as f64 / 1000.0;
    let mut appliance_ids = Vec::new();
    let mut appliance_inputs = Vec::new();
    for a in appliance_settings {
        let planned = super::appliances::resolve_appliance(
            a,
            &(inp.history)(&a.run_key()),
            &(inp.history)(&a.cycles_key()),
            grid.start_s as f64,
            observation_s,
            grid.slot_duration_h(),
            grid.control as i64,
            many_appliances,
            clock,
            warnings,
        )?;
        if let Some(p) = planned {
            appliance_ids.push(a.device_id.clone());
            appliance_inputs.push(p);
        }
    }
    Ok((appliance_ids, appliance_inputs))
}

/// SoC darf nur für konfigurierte Akkus und Fahrzeuge geliefert werden.
fn check_soc_ids(inp: &Input, batteries: &[Value], vehicles: &[Value]) -> R<()> {
    let known: Vec<String> = batteries.iter().chain(vehicles).map(device_id_of).collect();
    let unknown: Vec<&String> = inp.soc.keys().filter(|k| !known.contains(k)).collect();
    if !unknown.is_empty() {
        return bad(format!("SoC supplied for unconfigured devices: {unknown:?}."));
    }
    Ok(())
}

/// Steckerzeiten dürfen nur für konfigurierte Fahrzeuge geliefert werden (`DeviceResolver.resolve`).
fn check_plug_in_ids(vehicle_available: &Map<String, Value>, vehicles: &[Value]) -> R<()> {
    let mut plug_unknown: Vec<&String> = vehicle_available.keys().filter(|k| !vehicles.iter().any(|v| device_id_of(v) == **k)).collect();
    if !plug_unknown.is_empty() {
        plug_unknown.sort();
        return bad(format!("Plug-in times supplied for unconfigured vehicles: {plug_unknown:?}."));
    }
    Ok(())
}

/// Sortierte Laderaten > 0 ohne Doppelte (Python `sorted({r for r in rates if r > 0.0})`).
fn positive_rates<'a>(rates: impl Iterator<Item = &'a f64>) -> Vec<f64> {
    let mut out: Vec<f64> = rates.copied().filter(|r| *r > 0.0).collect();
    out.sort_by(f64::total_cmp);
    out.dedup_by(|a, b| a == b);
    out
}

/// `pooled_charge_rates` (EOS d461b80d `request/devices.py`): die positiven Netzladestufen aller Akkus zusammen
/// (Fahrzeuge zählen nicht), aufsteigend. Akkus mit gleichen Stufen geben diese. Sonst nimmt jeder Akku seine höchste
/// Stufe bis zur gemeinsamen, damit die Akkus zusammen nie mit einer Leistung laden, die einer von ihnen nicht darf.
/// Leer, wenn kein Akku aus dem Netz laden darf (vorher `[1.0]`).
fn tail_charge_rates(storages: &[Storage]) -> Vec<f64> {
    let own: Vec<Vec<f64>> = storages.iter().map(|s| positive_rates(s.charge_rates.iter())).collect();
    let common = positive_rates(own.iter().flatten());
    let power_w = eos_ohmrakel::terminalvalue::py_sum(storages.iter().map(|s| s.max_charge_power_w));
    if power_w <= 0.0 || own.iter().all(|rates| *rates == common) {
        return common;
    }
    let pooled: Vec<f64> = common
        .iter()
        .map(|&level| {
            let charge_w = eos_ohmrakel::terminalvalue::py_sum(storages.iter().zip(&own).map(|(unit, rates)| {
                // Python `max((r for r in rates if r <= level), default=0.0)`.
                let highest = rates.iter().copied().filter(|r| *r <= level).fold(None, |m: Option<f64>, r| match m {
                    Some(m) if r.partial_cmp(&m) != Some(std::cmp::Ordering::Greater) => Some(m),
                    _ => Some(r),
                });
                unit.max_charge_power_w * highest.unwrap_or(0.0)
            }));
            charge_w / power_w
        })
        .collect();
    positive_rates(pooled.iter())
}

/// `tail_discharge_limit` (EOS d461b80d `request/request.py`): Entladedecke des Akku-Pools im Lookahead, jeder Akku mit
/// seiner höchsten Entladestufe, als Anteil der Nennleistung; 1 ohne Entladeleistung.
fn tail_discharge_limit(storages: &[Storage], search: &Value) -> R<f64> {
    let settings = eos_ohmrakel::io::search_settings(search, "search_settings").map_err(Resolve::Invalid)?;
    let discharge_w = eos_ohmrakel::terminalvalue::py_sum(storages.iter().map(|s| s.max_discharge_power_w));
    let ceiling_w = eos_ohmrakel::terminalvalue::py_sum(storages.iter().enumerate().map(|(index, unit)| {
        let levels = settings.discharge_levels_of(index);
        let highest = levels.iter().copied().fold(None, |m: Option<f64>, r| match m {
            Some(m) if r.partial_cmp(&m) != Some(std::cmp::Ordering::Greater) => Some(m),
            _ => Some(r),
        });
        unit.max_discharge_power_w * highest.unwrap_or(0.0)
    }));
    Ok(if discharge_w > 0.0 { ceiling_w / discharge_w } else { 1.0 })
}

/// `DeviceResolver._vehicle_deadline_slot`.
fn vehicle_deadline_slot(dev: &Value, grid: &TimeGrid, charge_start: Option<f64>, warnings: &mut Vec<Value>) -> R<Option<i64>> {
    let id = dev.get("device_id").and_then(Value::as_str).unwrap_or_default();
    let now = grid.observation_ms as f64 / 1000.0;
    let deadline = date_s(dev.get("min_soc_deadline_datetime"))?;
    let duration_h = num(dev.get("min_soc_max_duration_h"));
    let adjusted = |w: &mut Vec<Value>, cause: String, effect: &str| {
        w.push(warning("vehicle_deadline_adjusted", format!("The target of {id} {effect}: {cause}."), id));
    };
    let raw = dev.get("min_soc_deadline_datetime").and_then(Value::as_str).unwrap_or_default();
    if let Some(cs) = charge_start {
        let mut cands: Vec<(f64, String)> = Vec::new();
        if let Some(d) = deadline {
            cands.push((d - now, raw.to_string()));
        }
        if let Some(h) = duration_h {
            cands.push((h * 3600.0, format!("{h} h from now")));
        }
        if let Some((secs, label)) = cands.into_iter().min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            && secs <= cs - now + 1e-3
        {
            {
                adjusted(
                    warnings,
                    format!("its deadline ({label}) is not after its charge start ({})", local_iso((cs * 1000.0) as i64, &grid.tz)),
                    "applies at the end of the horizon",
                );
                return Ok(None);
            }
        }
    }
    let mut cands: Vec<i64> = Vec::new();
    if let Some(d) = deadline {
        if d < now {
            adjusted(warnings, format!("its deadline ({raw}) has passed"), "is charged as early as possible");
        }
        cands.push(grid.slot_of(d, false));
    }
    if let Some(h) = duration_h {
        if h * 3600.0 < grid.interval as f64 {
            adjusted(
                warnings,
                format!("its deadline ({h} h) is shorter than one slot ({} s)", grid.interval),
                "is charged as early as possible",
            );
        }
        // Ab jetzt, nicht ab dem Beginn von Slot 0: von dort zählen die Slots (EOS d461b80d `request/devices.py`).
        let elapsed = now - grid.start_s as f64;
        let end = elapsed + h * 3600.0;
        cands.push((end / grid.interval as f64 + 1e-9).floor() as i64);
    }
    let Some(min) = cands.into_iter().min() else { return Ok(None) };
    let slot = min.max(1);
    Ok(if slot >= grid.control as i64 { None } else { Some(slot) })
}

// ── Berechnete Felder der Konfiguration (`effective_*`, Bezugspunkt 25 °C) ──────────────────────

/// Wechselrichterseite des Netzladens: Kurve Netz → Akku-DC (über den Anteil der Wechselrichter-Höchstleistung), Referenz-η,
/// Höchstleistung und AC-Ladegrenze [W].
struct ChargeSide<'a> {
    curve: Option<&'a Value>,
    eff: f64,
    power_w: f64,
    max_ac_w: f64,
}

/// Bester Wirkungsgrad Netz → Akku für die Preisgrenze der weichen Reserve: Wechselrichter mal Akku an einem Betriebspunkt, den
/// beide zugleich erreichen, wie ihn die Simulation rechnet (AC-Last `x` = Anteil der Wechselrichter-Höchstleistung,
/// DC `g(x) = x·P·η_wr(x)` darf die Ladegrenze des Akkus nicht übersteigen, Akku-Kurve über den Anteil seiner Ladegrenze).
/// Getrennte Bestwerte (Wechselrichter-Gipfel bei hoher Last, Akku-Gipfel bei niedriger) wären nie zugleich erreichbar, und
/// ein Gipfel jenseits der Akkugrenze erst recht nicht (Codex Sammel 20.12., P2). `g` muss nicht steigen (η kann schneller
/// fallen als `x` wächst): Jeder Kandidat wird einzeln auf `g(x) ≤ P_Akku` geprüft. Kandidaten: ein feines Raster, die
/// Stützstellen der Wechselrichter-Kurve, die AC-Eingänge, bei denen die Akku-Kurve ihre Stützstellen hat (und die DC-Grenze
/// erreicht wird), je als exakte Lösung der Gleichung `g(x) = Ziel` in jedem Kurvenstück (Runde 2). Ohne Wechselrichter:
/// bester Akku-Punkt bei 0 W.
fn charge_best(storage: &Storage, side: Option<&ChargeSide<'_>>) -> f64 {
    let batt = storage.json.get("charging_efficiency_curve");
    let Some(side) = side else {
        return best_upto(batt, 0.0).unwrap_or(storage.charging_efficiency);
    };
    let p_batt = storage.max_charge_power_w;
    if side.power_w <= 0.0 || side.max_ac_w <= 0.0 || p_batt <= 0.0 {
        return side.eff * best_upto(batt, 0.0).unwrap_or(storage.charging_efficiency);
    }
    // Kurven einmal aufbereiten (nicht je Kandidat neu lesen und sortieren).
    let inv_points = kurven_punkte(side.curve);
    let batt_points = kurven_punkte(batt);
    // Stücke des Wechselrichters als Stützstellen bis 0 und 1 verlängert (außerhalb gilt der nächste Wert).
    let mut pts = inv_points.clone();
    if pts.is_empty() {
        pts = vec![(0.0, side.eff), (1.0, side.eff)];
    } else {
        if pts[0].0 > 0.0 {
            pts.insert(0, (0.0, pts[0].1));
        }
        if pts[pts.len() - 1].0 < 1.0 {
            pts.push((1.0, pts[pts.len() - 1].1));
        }
    }
    let inv_eta = |x: f64| interp(&inv_points, x).unwrap_or(side.eff);
    let batt_eta = |y: f64| interp(&batt_points, y).unwrap_or(storage.charging_efficiency);
    let x_cap = (side.max_ac_w / side.power_w).min(1.0);
    // Obergrenze der DC-Leistung wie im Simulator (`ac_charge_factor`): die Ladegrenze des Akkus, aber auch AC-Grenze · η. Der
    // Nenner der Akku-Kurve bleibt die Ladegrenze des Akkus.
    let ceiling = p_batt.min(side.max_ac_w * side.eff);
    // Alle x in einem Kurvenstück, an denen g(x) = dc [W]: `s·x² + (e0 − s·x0)·x − dc/P = 0`, ohne Auslöschung gelöst.
    let roots = |dc: f64| -> Vec<f64> {
        let t = dc / side.power_w;
        let mut out = Vec::new();
        for w in pts.windows(2) {
            let ((x0, e0), (x1, e1)) = (w[0], w[1]);
            if x1 <= x0 {
                continue;
            }
            let slope = (e1 - e0) / (x1 - x0);
            let b = e0 - slope * x0;
            let mut push = |x: f64| {
                if x >= x0 - 1e-12 && x <= x1 + 1e-12 {
                    out.push(x.clamp(x0, x1));
                }
            };
            if slope.abs() < 1e-15 {
                if b.abs() > 1e-12 {
                    push(t / b);
                }
            } else {
                let disc = b * b + 4.0 * slope * t;
                if disc >= 0.0 {
                    // a·x² + b·x + c = 0 mit a = slope, c = −t: q = −(b + sign(b)·√disc)/2, x₁ = q/a, x₂ = c/q.
                    let q = -0.5 * (b + b.signum() * disc.sqrt());
                    if q != 0.0 {
                        push(q / slope);
                        push(-t / q);
                    } else {
                        push(0.0);
                    }
                }
            }
        }
        out
    };
    let mut xs: Vec<f64> = (0..=1024).map(|i| x_cap * f64::from(i) / 1024.0).collect();
    xs.push(x_cap);
    xs.extend(pts.iter().map(|p| p.0));
    xs.extend(roots(ceiling));
    xs.extend(batt_points.iter().flat_map(|(y, _)| roots(y * p_batt)));
    xs.into_iter()
        .filter(|x| x.is_finite() && *x >= 0.0 && *x <= x_cap + 1e-12)
        .filter_map(|x| {
            let x = x.min(x_cap);
            let eta = inv_eta(x);
            let dc = x * side.power_w * eta;
            (dc <= ceiling * (1.0 + 1e-9)).then(|| eta * batt_eta(dc / p_batt))
        })
        .fold(0.0, f64::max)
}

/// Wirkungsgrade (Netz → Akku, Akku → Haus, Nachladen) für die Preisgrenze der weichen Reserve. `charge_best` ist der beste
/// gemeinsam erreichbare Punkt Netz → Akku ([`charge_best`]). Bei Kurven fällt η zur Höchstleistung hin; mit dem Volllastwert
/// käme die Grenze unter jeden Preis, und die Reserve würde nie nachgeladen, obwohl gleichmäßiges Laden im guten Bereich bleibt.
fn reserve_efficiencies(storage: &Storage, charge_best: f64, dc_best: f64, dc_in_w: f64) -> (f64, f64, f64) {
    // Die Kurven im Speicher-JSON laufen über den Anteil der Akku-Höchstleistung (`efficiency_curve`): laden nur bis zur
    // wirklich ankommenden Leistung, entladen bis zur Höchstleistung.
    let cap_in = if storage.max_charge_power_w > 0.0 { (dc_in_w / storage.max_charge_power_w).min(1.0) } else { 1.0 };
    let discharge = best_upto(storage.json.get("discharging_efficiency_curve"), 1.0).unwrap_or(storage.discharging_efficiency);
    // Die Dauer des Nachladens rechnet mit dem Wert bei der ankommenden Leistung, nicht bei der Akku-Höchstleistung.
    let refill = curve_at(storage.json.get("charging_efficiency_curve"), cap_in).unwrap_or(storage.charging_efficiency);
    (charge_best, discharge * dc_best, refill)
}

/// Stützstellen `[[x, y], …]` einer Kurve (Zahlen als Text wie in [`fl`] oder als Zahl), nach x sortiert.
fn kurven_punkte(points: Option<&Value>) -> Vec<(f64, f64)> {
    let num = |v: &Value| match v {
        Value::String(t) => t.parse::<f64>().ok(),
        v => v.as_f64(),
    };
    let mut out: Vec<(f64, f64)> =
        points.and_then(Value::as_array).into_iter().flatten().filter_map(|p| Some((num(&p[0])?, num(&p[1])?))).collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

/// Wert der Kurve bei `x` (linear, außerhalb der Stützstellen der nächste Wert); `None` ohne Punkte.
fn curve_at(points: Option<&Value>, x: f64) -> Option<f64> {
    interp(&kurven_punkte(points), x)
}

/// [`curve_at`] auf schon aufbereiteten (nach x sortierten) Stützstellen.
fn interp(p: &[(f64, f64)], x: f64) -> Option<f64> {
    let (first, last) = (p.first()?, p.last()?);
    if x <= first.0 {
        return Some(first.1);
    }
    if x >= last.0 {
        return Some(last.1);
    }
    let i = p.partition_point(|q| q.0 < x);
    let (a, b) = (p[i - 1], p[i]);
    Some(a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0))
}

/// Bester Wert der Kurve im erreichbaren Bereich `x <= cap` einschließlich des (interpolierten) Werts an der Grenze.
fn best_upto(points: Option<&Value>, cap: f64) -> Option<f64> {
    let p = kurven_punkte(points);
    let at_cap = curve_at(points, cap)?;
    Some(p.iter().filter(|q| q.0 <= cap).map(|q| q.1).fold(at_cap, f64::max))
}

/// Höchster Wirkungsgrad einer Kurve `[[x, "y"], …]` (Zahlen als Text wie in [`fl`], auch als Zahl); `None` ohne Punkte.
fn best_of(points: Option<&Value>) -> Option<f64> {
    let best = points?
        .as_array()?
        .iter()
        .filter_map(|p| match &p[1] {
            Value::String(t) => t.parse::<f64>().ok(),
            v => v.as_f64(),
        })
        .fold(f64::NEG_INFINITY, f64::max);
    best.is_finite().then_some(best)
}

fn int_or_float(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9.0e15 { json!(x as i64) } else { json!(x) }
}

/// `BatteriesCommonSettings.effective_*` (Python `_reference_resolution`); nicht auflösbar → alle `null`.
pub fn effective_storage_fields(dev: &Value, profiles: &Map<String, Value>, is_vehicle: bool) -> Map<String, Value> {
    let mut m = Map::new();
    let r = resolve_storage(dev, profiles, is_vehicle, 0.0, None, &[]).ok().map(|(s, _)| s);
    let f = |v: Option<f64>| v.map_or(Value::Null, |x| json!(x));
    m.insert("effective_nominal_capacity_wh".into(), r.as_ref().map_or(Value::Null, |s| int_or_float(s.capacity_wh)));
    m.insert("effective_max_charge_power_w".into(), f(r.as_ref().map(|s| s.op_charge_w)));
    m.insert("effective_max_discharge_power_w".into(), f(r.as_ref().map(|s| s.op_discharge_w)));
    m.insert("effective_charging_efficiency".into(), f(r.as_ref().map(|s| s.charging_efficiency)));
    m.insert("effective_discharging_efficiency".into(), f(r.as_ref().map(|s| s.discharging_efficiency)));
    m.insert("effective_min_soc_percentage".into(), r.as_ref().map_or(Value::Null, |s| int_or_float(s.resolved_min_soc)));
    m.insert("effective_max_soc_percentage".into(), r.as_ref().map_or(Value::Null, |s| int_or_float(s.max_soc_pct)));
    m.insert("effective_full_charge_interval_days".into(), Value::Null);
    let name = dev.get("battery_profile").and_then(Value::as_str).unwrap_or("generic-lfp");
    let detect = num(dev.pointer("/profile_adjustment/full_charge_detect_percentage"))
        .or_else(|| profiles.get(&format!("battery/{name}")).and_then(|p| num(p.get("full_charge_detect_percentage"))))
        .unwrap_or(99.0);
    let full = num(dev.get("full_charge_soc_percentage")).unwrap_or(100.0);
    m.insert("effective_full_charge_detect_percentage".into(), int_or_float(detect.min(full)));
    m
}

/// `InverterCommonSettings.effective_*`.
pub fn effective_inverter_fields(dev: &Value, profiles: &Map<String, Value>) -> Map<String, Value> {
    let mut m = Map::new();
    let r = resolve_inverter(dev, profiles, None).ok();
    let f = |v: Option<f64>| v.map_or(Value::Null, |x| json!(x));
    m.insert("effective_nominal_power_w".into(), f(r.as_ref().map(|x| x.5)));
    m.insert("effective_max_power_w".into(), f(r.as_ref().map(|x| x.2)));
    m.insert("effective_max_ac_charge_power_w".into(), f(r.as_ref().map(|x| x.3)));
    m.insert("effective_dc_to_ac_efficiency".into(), f(r.as_ref().map(|x| x.6)));
    m.insert("effective_ac_to_dc_efficiency".into(), f(r.as_ref().map(|x| x.4)));
    m
}

#[cfg(test)]
mod best_of_tests {
    use super::*;

    fn storage(curve_charge: Value, curve_discharge: Value) -> Storage {
        let mut json = Map::new();
        json.insert("charging_efficiency_curve".into(), curve_charge);
        json.insert("discharging_efficiency_curve".into(), curve_discharge);
        Storage {
            id: "b".into(),
            json,
            capacity_wh: 77_000.0,
            initial_soc_pct: 20.0,
            min_soc_pct: 5.0,
            max_soc_pct: 100.0,
            max_charge_power_w: 24_000.0,
            max_discharge_power_w: 24_000.0,
            discharging_efficiency: 0.92,
            op_charge_w: 24_000.0,
            op_discharge_w: 24_000.0,
            charging_efficiency: 0.92,
            charge_rates: vec![0.0, 1.0],
            is_vehicle: false,
            resolved_min_soc: 5.0,
        }
    }

    fn flat_side(eff: f64) -> ChargeSide<'static> {
        ChargeSide { curve: None, eff, power_w: 24_000.0, max_ac_w: 24_000.0 }
    }

    #[test]
    fn reserve_rechnet_mit_dem_besten_punkt_nicht_mit_der_volllast() {
        // Volllast 0,92, bester Punkt 0,95: die Preisgrenze der Reserve rechnet mit 0,95 · Wechselrichter-Bestwert.
        let s = storage(json!([["0.0", "0.95"], ["1.0", "0.92"]]), json!([["0.0", "0.95"], ["1.0", "0.92"]]));
        let charge = charge_best(&s, Some(&flat_side(0.93)));
        let (c2, discharge, _) = reserve_efficiencies(&s, charge, 0.93, 24_000.0);
        assert!((c2 - 0.95 * 0.93).abs() < 1e-12, "{c2}");
        assert!((discharge - 0.95 * 0.93).abs() < 1e-12, "{discharge}");
        // Ohne Kurven bleibt es der Bezugswert.
        let s = storage(Value::Null, Value::Null);
        let charge = charge_best(&s, Some(&flat_side(1.0)));
        assert_eq!(reserve_efficiencies(&s, charge, 1.0, 24_000.0), (0.92, 0.92, 0.92));
    }

    #[test]
    fn nur_erreichbare_punkte_zaehlen() {
        // Kurve über den Anteil der Höchstleistung: 0,05 = 5 % der Akku-Höchstleistung. Bei gedeckelter Ladeleistung zählt nicht der Wert bei 1 C.
        let c = json!([["0.0", "0.85"], ["0.1", "0.97"], ["1.0", "0.90"]]);
        assert!((best_upto(Some(&c), 0.05).expect("Kurve") - 0.91).abs() < 1e-9, "Wert an der Grenze interpoliert");
        assert!((best_upto(Some(&c), 0.5).expect("Kurve") - 0.97).abs() < 1e-9);
        assert!((curve_at(Some(&c), 0.05).expect("Kurve") - 0.91).abs() < 1e-9);
        // Akku 20 kWh, 10 kW, aber nur 1 kW kommt an (10 % der Höchstleistung): Nachladedauer und Preisgrenze rechnen mit 0,97, nicht mit 1 C.
        let mut s = storage(c.clone(), c);
        s.capacity_wh = 20_000.0; // Die Kurven im Speicher-JSON laufen über den Anteil der Höchstleistung, nicht über die C-Rate.
        s.max_charge_power_w = 10_000.0;
        s.max_discharge_power_w = 10_000.0;
        // Wechselrichter 1 kW AC, η 1: es kommen 1 kW an.
        let side = ChargeSide { curve: None, eff: 1.0, power_w: 1_000.0, max_ac_w: 1_000.0 };
        let (charge, _, refill) = reserve_efficiencies(&s, charge_best(&s, Some(&side)), 1.0, 1_000.0);
        assert!((refill - 0.97).abs() < 1e-9, "{refill}");
        assert!((charge - 0.97).abs() < 1e-9, "{charge}");
        // Bei nur 0,5 kW (5 %) ist 0,91 erreichbar, nicht 0,97.
        let side = ChargeSide { curve: None, eff: 1.0, power_w: 500.0, max_ac_w: 500.0 };
        let (charge, _, refill) = reserve_efficiencies(&s, charge_best(&s, Some(&side)), 1.0, 500.0);
        assert!((refill - 0.91).abs() < 1e-9 && (charge - 0.91).abs() < 1e-9, "{charge} {refill}");
    }

    #[test]
    fn wechselrichter_gipfel_jenseits_der_akku_ladegrenze_zaehlt_nicht() {
        // Codex Sammel 20.12.: 10 kW Wechselrichter mit Gipfel 96 % bei 5 kW AC, Akku nimmt höchstens 2 kW an. Der Gipfel liegt
        // bei 5 kW AC, dort kämen 4,8 kW in den Akku: unerreichbar. Erreichbar ist nur bis x ≈ 0,217 (η dort ≈ 0,926).
        let mut s = storage(Value::Null, Value::Null);
        s.charging_efficiency = 1.0;
        s.max_charge_power_w = 2_000.0;
        let curve = json!([["0.0", "0.90"], ["0.5", "0.96"], ["1.0", "0.90"]]);
        let side = ChargeSide { curve: Some(&curve), eff: 0.93, power_w: 10_000.0, max_ac_w: 10_000.0 };
        let best = charge_best(&s, Some(&side));
        assert!(best < 0.93 && best > 0.92, "{best}");
        // Ohne Akkugrenze (hier 10 kW) ist der Gipfel erreichbar.
        s.max_charge_power_w = 10_000.0;
        assert!((charge_best(&s, Some(&side)) - 0.96).abs() < 1e-3);
    }

    #[test]
    fn nicht_steigende_dc_leistung_laesst_keinen_unerreichbaren_gipfel_zu() {
        // Codex Sammel Runde 2: x·η(x) steigt nicht überall. 10 kW Wechselrichter, AC-Grenze 8,6 kW, Akku 7,8 kW. Gipfel 0,97 bei
        // 84 % Last = 8 148 W DC (unerreichbar), bei 86 % mit 0,90 wieder nur 7 740 W. Erreichbar ist 0,97 nur davor: dort,
        // wo die DC-Grenze im ansteigenden Stück erreicht wird (η ≈ 0,966).
        let mut s = storage(Value::Null, Value::Null);
        s.charging_efficiency = 1.0;
        s.max_charge_power_w = 7_800.0;
        let curve = json!([["0.0", "0.88"], ["0.84", "0.97"], ["0.86", "0.90"], ["1.0", "0.90"]]);
        // Referenz-η 0,90: die AC-Grenze liefert höchstens 8,6 kW · 0,90 = 7 740 W (Simulator `ac_charge_factor`), nicht 7 800 W.
        let side = ChargeSide { curve: Some(&curve), eff: 0.90, power_w: 10_000.0, max_ac_w: 8_600.0 };
        let best = charge_best(&s, Some(&side));
        assert!(best > 0.9655 && best < 0.9662, "{best}");
    }

    #[test]
    fn fast_flache_kurvenstuecke_verlieren_die_grenze_nicht() {
        // Codex Sammel Runde 3: 30 kW Wechselrichter, η 0,9 bei 0 und 0,90000001 bei voller Last, Akku 1 kW, dessen η steigt von
        // 0,95 bei 95 % auf 0,99 bei voller Leistung. Die Grenze (1 000 W DC) liegt bei x = 0,0370…; mit der Standardformel
        // verlöre die Wurzel durch Auslöschung ein paar µW und fiele aus der Prüfung (Ergebnis 0,8734 statt 0,891).
        let mut s = storage(json!([["0.0", "0.95"], ["0.95", "0.95"], ["1.0", "0.99"]]), Value::Null);
        s.max_charge_power_w = 1_000.0;
        let curve = json!([["0.0", "0.9"], ["1.0", "0.90000001"]]);
        let side = ChargeSide { curve: Some(&curve), eff: 0.9, power_w: 30_000.0, max_ac_w: 30_000.0 };
        let best = charge_best(&s, Some(&side));
        assert!((best - 0.891).abs() < 1e-5, "{best}");
    }

    #[test]
    fn stuetzstellen_der_akkukurve_werden_gefunden() {
        // Codex Sammel Runde 2: gleiche Grenzen, verlustfreier Wechselrichter, Akku 0,99 bei 10 % Last, 0,90 bei 5 und 15 %.
        // Der Gipfel bei genau 10 % liegt nicht auf einem Raster: das Ergebnis muss 0,99 sein, nicht 0,987.
        let s = storage(json!([["0.05", "0.90"], ["0.10", "0.99"], ["0.15", "0.90"], ["1.0", "0.90"]]), Value::Null);
        let side = ChargeSide { curve: None, eff: 1.0, power_w: 24_000.0, max_ac_w: 24_000.0 };
        assert!((charge_best(&s, Some(&side)) - 0.99).abs() < 1e-9);
    }

    #[test]
    fn bestwerte_von_wechselrichter_und_akku_gelten_nur_gemeinsam() {
        // Akku am besten bei niedriger Last (0,99 bei 0, 0,90 bei voller Ladegrenze), Wechselrichter am besten bei hoher
        // (0,90 bei 0, 0,96 bei 1,0): getrennte Bestwerte gäben 0,99 · 0,96 = 0,9504; gemeinsam erreichbar ist weniger.
        let mut s = storage(json!([["0.0", "0.99"], ["1.0", "0.90"]]), Value::Null);
        s.max_charge_power_w = 10_000.0;
        let curve = json!([["0.0", "0.90"], ["1.0", "0.96"]]);
        let side = ChargeSide { curve: Some(&curve), eff: 0.96, power_w: 10_000.0, max_ac_w: 10_000.0 };
        let best = charge_best(&s, Some(&side));
        assert!(best < 0.9504 - 0.01, "{best}");
    }

    /// Preisgrenze der weichen Reserve durch den echten Weg `resolve_soft_reserves` (nicht nur `charge_best`): Verhältnis
    /// `max_charge_price / value` = Wirkungsgrad Netz → Akku · Wirkungsgrad Akku → Haus.
    fn reserve_price_ratio(s: &Storage, inverter: (f64, f64, f64), inv_json: Value) -> f64 {
        let (cfg, profiles, soc, away, avail) = (json!({}), Map::new(), Map::new(), Map::new(), Map::new());
        let memory = std::collections::BTreeMap::new();
        let series = |_: &str| None;
        let measurement = |_: &str| None;
        let history = |_: &str| Vec::new();
        let inp = Input {
            config: &cfg,
            profiles: &profiles,
            series: &series,
            measurement: &measurement,
            history: &history,
            soc: &soc,
            now_ms: 0,
            strict_compat: false,
            drop_unplannable_appliances: false,
            vehicle_available: &avail,
            vehicle_away: &away,
            thermal: None,
            soft_memory: &memory,
        };
        let grid = TimeGrid {
            interval: 3600,
            start_s: 0,
            observation_ms: 0,
            origin_s: 0,
            first: 0,
            control: 24,
            requested_tail: 0,
            prediction_hours: 24,
            configured_tail: 0,
            tz: "UTC".into(),
        };
        let reserve_in = ReserveIn { start_s: 0, interval: 3600, slots: 24, tz: "UTC".into() };
        let fc = Forecasts {
            pv_wh: vec![0.0; 24],
            load_wh: vec![500.0; 24],
            price_per_wh: vec![0.0003; 24],
            tariff_per_wh: vec![0.00007; 24],
            control: 24,
            tail_limited_by: Vec::new(),
        };
        let battery = json!({"device_id": "b", "reserve_mode": "planning_floor", "min_soc_percentage": 10, "max_soc_percentage": 100,
                             "reserve_soc_percentage": 40});
        let info = [(Some(0), inverter.0, inverter.1, inverter.2)];
        let (soft, _) = resolve_soft_reserves(
            &inp,
            &[battery],
            std::slice::from_ref(s),
            &info,
            &[inv_json],
            &[],
            (&grid, &reserve_in, &fc, Some(0.45)),
        )
        .expect("aufgelöst");
        soft[0]["max_charge_price_eur_per_kwh"]
            .as_str()
            .and_then(|t| t.parse::<f64>().ok())
            .or_else(|| soft[0]["max_charge_price_eur_per_kwh"].as_f64())
            .expect("Preisgrenze")
            / soft[0]["value_eur_per_kwh"]
                .as_str()
                .and_then(|t| t.parse::<f64>().ok())
                .or_else(|| soft[0]["value_eur_per_kwh"].as_f64())
                .expect("Wert")
    }

    #[test]
    fn preisgrenze_der_reserve_rechnet_ohne_unerreichbaren_wechselrichter_gipfel() {
        // Runde 1/2: 10-kW-Wechselrichter mit Gipfel 96 % bei 5 kW AC, Akku nimmt höchstens 2 kW an. Der alte Weg (`best_upto`
        // über die AC-Grenze allein) nahm den Gipfel 0,96; erreichbar sind bei 2 kW DC nur etwa 0,926.
        let mut s = storage(Value::Null, Value::Null);
        s.max_charge_power_w = 2_000.0;
        s.max_discharge_power_w = 2_000.0;
        let inv_json = json!({"ac_to_dc_efficiency_curve": [["0.0", "0.90"], ["0.5", "0.96"], ["1.0", "0.90"]],
                              "dc_to_ac_efficiency_curve": [["0.0", "0.93"], ["1.0", "0.93"]]});
        let ratio = reserve_price_ratio(&s, (10_000.0, 0.90, 10_000.0), inv_json);
        // Netz → Akku: 0,926 · 0,92; Akku → Haus: 0,92 · 0,93.
        let expected = 0.926 * 0.92 * 0.92 * 0.93;
        assert!((ratio - expected).abs() < 0.002, "{ratio} statt {expected}");
    }

    #[test]
    fn bester_punkt_einer_kurve() {
        assert_eq!(best_of(Some(&json!([["0.1", "0.9"], ["0.5", "0.95"], ["1.0", "0.888"]]))), Some(0.95));
        assert_eq!(best_of(Some(&json!([[0.1, 0.9], [1.0, 0.8]]))), Some(0.9));
        assert_eq!(best_of(Some(&Value::Null)), None);
        assert_eq!(best_of(Some(&json!([]))), None);
        assert_eq!(best_of(None), None);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod margin_gap_tests {
    use super::*;

    /// Codex 20.12.: Ein Fenster, das in der fehlenden Stunde beginnt, wird in der eingestellten Zone nach vorn geschoben,
    /// nicht in Berlin. London 29.03.2026 (01:00 GMT → 02:00 BST), Fenster 01:30–03:00 Ortszeit, Lauf 00:45 UTC: Beginn
    /// 02:30 BST = 01:30 UTC, Ende 03:00 BST = 02:00 UTC. Soll aus dem Python-Orakel (eos-1761:48cbfce5, Fall
    /// `lm-dst-london` aus `tools/ohm-orakel/nachzug-1761/gen_margin_cases.py`): `load_margin_wh` = 0, 0, 0, 23100, 23100, 0 …
    /// (60 % von 77 kWh über zwei Slots).
    #[test]
    fn luecke_in_london() {
        let start_s = 1_774_745_100; // 2026-03-29T00:45:00Z
        let reserve_in = ReserveIn { start_s, interval: 900, slots: 16, tz: "Europe/London".into() };
        let ws = ReserveIn::windows(Some(&json!({"windows": [{"start_time": "01:30", "end_time": "03:00", "value": 60}]}))).unwrap();
        let margin = reserve_in.load_margin_wh(&ws, None, 0.0, 100.0, 77_000.0, 1.0);
        let mut want = vec![0.0; 16];
        want[3] = 23_100.0;
        want[4] = 23_100.0;
        assert_eq!(margin, want);
    }
}

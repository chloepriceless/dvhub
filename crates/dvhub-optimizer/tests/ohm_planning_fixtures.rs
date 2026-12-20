//! Geplante-Haushaltsgeräte-Läufe (`PlanningRequest`) gegen die aufgezeichneten Python-Fälle
//! (`testdata/ohm-planning/*.json.gz`, Python OHMRAKEL fab6332f). Geprüft: `resolve::resolve` mit
//! `strict_compat: false` (Geräte-/Zyklus-Warnungen bleiben Warnungen) liefert dieselbe Kern-Aufgabe wie
//! das Python-Ergebnis (`task.problem` & Co. sowie `task.warnings`). Wärme (`devices.heat_sources`) wird mit
//! der aus den Generator-Formeln (`gen_voll.py`) nachgebauten Welt (Messverläufe, Wetter, Anwesenheit, Sperren)
//! aufgelöst. Der Test druckt genau eine Zeile
//! `OHM-PLANNING gleich=<n> abweichend=<m> uebersprungen=<k>` und schlägt fehl, wenn `abweichend > 0`
//! oder `gleich < 160`. Vorbild für Zahlenvergleich: `tests/ohm_engine.rs`.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use dvhub_optimizer::ohm_engine::OhmEngine;
use dvhub_optimizer::ohm_engine::resolve::{self, Resolve};
use dvhub_optimizer::ohm_engine::thermal;
use flate2::read::GzDecoder;
use serde_json::{Map, Value, json};

// Die Prüfdaten stammen von d461b80d. Felder, die erst v0.4.2 liefert (Standardwerte, A-P09-50), kennen sie nicht; ihre Werte prüft
// `ohm_engine.rs` gegen die v0.4.2-Aufnahmen. Ebenso `load_margin_wh` der Kern-Eingabe (EOS #1761, A-P09-52; hier immer leer).
const IGNORE: &[&str] = &[
    "id",
    "generated_at",
    "energy_management_plan_id",
    "optimization_solution_id",
    "seconds",
    "pid",
    "started_at",
    "standby_power_w",
    "battery_pv_limitable",
    "pv_charge_limit_w",
    "load_margin_wh",
];

fn num_eq(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || (a == b) || (a.is_nan() && b.is_nan())
}

/// Zahl aus Text (Kern-JSON) oder Zahl.
fn as_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => match s.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            t => t.parse().ok().filter(|_| t.bytes().all(|c| c.is_ascii_digit() || b"+-.eE".contains(&c))),
        },
        _ => None,
    }
}

fn trim(v: &Value) -> String {
    let s = v.to_string();
    if s.len() > 200 { format!("{}…", &s[..200]) } else { s }
}

/// Unterschied suchen; `a` = Python (Aufnahme), `b` = Rust. Meldungen: (Pfad, Python, Rust).
fn diff(path: &str, a: &Value, b: &Value, out: &mut Vec<(String, String, String)>) {
    // Hohe Grenze: die vollständige Differenzliste (bis 20 je Fall, Rest nur als Anzahl) landet
    // in `target/ohm-plan-diff.log`; nur die Summary-Zeilen auf stdout/eprintln bleiben knapp.
    if out.len() > 5000 {
        return;
    }
    if let (Some(x), Some(y)) = (as_num(a), as_num(b)) {
        if !num_eq(x, y) {
            out.push((path.to_string(), a.to_string(), b.to_string()));
        }
        return;
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                if IGNORE.contains(&k.as_str()) {
                    continue;
                }
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(&format!("{path}/{k}"), p, q, out),
                    (p, q) => out.push((
                        format!("{path}/{k}"),
                        trim(&p.cloned().unwrap_or(Value::Null)),
                        trim(&q.cloned().unwrap_or(Value::Null)),
                    )),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push((format!("{path} (Länge)"), format!("{}", x.len()), format!("{}", y.len())));
                return;
            }
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                diff(&format!("{path}[{i}]"), p, q, out);
            }
        }
        _ if a == b => {}
        _ => out.push((path.to_string(), trim(a), trim(b))),
    }
}

// ── Fixture lesen ───────────────────────────────────────────────────────────────────────────────

fn fixture(path: &Path) -> Value {
    let f = std::fs::File::open(path).unwrap();
    let mut v = Vec::new();
    std::io::Read::read_to_end(&mut GzDecoder::new(std::io::BufReader::new(f)), &mut v).unwrap();
    serde_json::from_slice(&v).unwrap_or_else(|e| panic!("{}: ungültiges JSON: {e}", path.display()))
}

/// Örtliche Mitternacht (UTC-Sekunden) des Tages, in dem `utc_s` liegt – exakt die Berechnung von
/// `resolve.rs::local_midnight_s` (`TimeGrid.origin_s` / Python `grid.origin`), hier nachgenutzt,
/// damit die Simple-Listen-Prognosen an denselben Ursprung koppeln.
fn local_midnight_s(utc_s: i64, tzname: &str) -> i64 {
    let date = dvhub_optimizer::tz::local_date(utc_s * 1000, tzname);
    dvhub_optimizer::tz::local_midnight(&date, tzname).map_or(utc_s - utc_s.rem_euclid(86_400), |(ms, _)| ms / 1000)
}

/// Zahl → ms: Größenordnung unterscheidet s / ms / µs (heute ~1.8e9 / 1.8e12 / 1.8e15).
fn num_to_ms(f: f64) -> Option<i64> {
    if !f.is_finite() {
        return None;
    }
    Some(if f.abs() >= 1e14 {
        (f / 1000.0) as i64
    } else if f.abs() >= 1e11 {
        f as i64
    } else {
        (f * 1000.0) as i64
    })
}

/// Zeitstempel einer Aufnahme → ms. Zahl: s/ms/µs; Text: Zahlentext oder ISO-Datum wie `jsdate`
/// (inkl. Pandas-Leerzeichen vor der Zeit und `+0200`-Versatz ohne Doppelpunkt).
fn ts_to_ms(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => num_to_ms(n.as_f64()?),
        Value::String(s) => ts_text_to_ms(s),
        _ => None,
    }
}

fn ts_text_to_ms(s: &str) -> Option<i64> {
    let t = s.trim();
    if let Ok(f) = t.parse::<f64>() {
        return num_to_ms(f);
    }
    if let Some(i) = t.find(' ') {
        let (date, rest) = (&t[..i], t[i + 1..].trim_start());
        if !rest.is_empty()
            && !date.is_empty()
            && date.bytes().all(|c| c.is_ascii_digit() || c == b'-')
            && let Some(ms) = dvhub_optimizer::jsdate::date_parse(&format!("{date}T{rest}"))
        {
            return Some(ms);
        }
    }
    dvhub_optimizer::jsdate::date_parse(t)
}

/// Wert eines Punkts: Zahl = Wert; `null` = fehlender Wert → NaN (Python `dropna=False` hält
/// fehlende Werte als NaN in der Serie stehen); Text: Zahlentext oder NaN-Marker.
fn val_of(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Null => Some(f64::NAN),
        Value::String(s) => match s.as_str() {
            "NaN" | "nan" | "null" | "None" | "" => Some(f64::NAN),
            t => t.parse::<f64>().ok(),
        },
        _ => None,
    }
}

/// Schlüsselnamen, die einen Zeitstempel tragen können (Punkt-Objekt, Spalten-Dict).
const TS_KEYS: &[&str] = &["timestamp", "datetime", "time", "ts", "date", "zeitpunkt", "moment", "x"];

/// Bevorzugte Wert-Schlüssel in Punkt-Objekten; sonst das erste Zahl-Feld (`null` zählt).
const VAL_KEYS: &[&str] = &[
    "value",
    "y",
    "wert",
    "power",
    "leistung",
    "energy",
    "energie",
    "pv",
    "load",
    "soc",
    "price",
    "preis",
    "tariff",
    "tarif",
    "forecast",
    "prognose",
    "measurement",
    "messwert",
    "mean",
];

/// Ein Mess-/Prognosepunkt der Aufnahme: `[ts, wert]` oder Objekt mit Zeitstempel-Schlüssel
/// und Wert-Schlüssel; `null`-Werte bleiben als NaN-Punkt erhalten (siehe [`val_of`]).
fn point(v: &Value) -> Option<(i64, f64)> {
    let (t, val) = match v {
        Value::Array(p) if p.len() >= 2 => (&p[0], &p[1]),
        Value::Object(o) => {
            let is_ts = |k: &str| TS_KEYS.iter().any(|t| k.eq_ignore_ascii_case(t));
            let mut tk: Option<&str> = None;
            for k in o.keys() {
                if is_ts(k) {
                    tk.get_or_insert(k.as_str());
                }
            }
            let mut vk: Option<&str> = None;
            for k in o.keys() {
                if !is_ts(k) && val_of(o.get(k).unwrap_or(&Value::Null)).is_some() {
                    if VAL_KEYS.iter().any(|x| k.eq_ignore_ascii_case(x)) {
                        vk = Some(k.as_str());
                        break;
                    }
                    vk.get_or_insert(k.as_str());
                }
            }
            (o.get(tk?)?, o.get(vk?)?)
        }
        _ => return None,
    };
    let ms = ts_to_ms(t)?;
    Some((ms, val_of(val)?))
}

/// Serie einer Aufzeichnung → (Unix-Sekunden, Wert), aufsteigend. Formen: Punkt-Array,
/// Spalten-Dict (Zeitstempel-Spalte + Wert-Spalte, `null` → NaN) oder `{Zeitstempel: Wert}`-Dict.
fn series_of(v: &Value) -> Vec<(f64, f64)> {
    let mut xs: Vec<(i64, f64)> = match v {
        Value::Array(a) => a.iter().filter_map(point).collect(),
        Value::Object(o) => {
            let is_ts_key = |k: &str| TS_KEYS.iter().any(|t| k.eq_ignore_ascii_case(t));
            // Spalten-Dict: eine Zeitstempel-Spalte und eine Wert-Spalte.
            let mut ts_col: Option<&Value> = None;
            let mut val_col: Option<&Value> = None;
            for (k, x) in o {
                if !x.is_array() {
                    continue;
                }
                if is_ts_key(k) && ts_col.is_none() {
                    ts_col = Some(x);
                } else if val_col.is_none() {
                    val_col = Some(x);
                }
            }
            if let (Some(ts), Some(val)) = (ts_col, val_col) {
                ts.as_array().unwrap().iter().zip(val.as_array().unwrap()).filter_map(|(t, x)| Some((ts_to_ms(t)?, val_of(x)?))).collect()
            } else if !o.is_empty() && o.values().all(|x| !x.is_array()) && o.keys().all(|k| ts_text_to_ms(k).is_some()) {
                // Dict `{Zeitstempel: Wert}`: Schlüssel sind Zeitstempel.
                let mut kv: Vec<(i64, f64)> = o.iter().filter_map(|(k, x)| Some((ts_text_to_ms(k)?, val_of(x)?))).collect();
                kv.sort_by_key(|p| p.0);
                return kv.into_iter().map(|(ms, x)| (ms as f64 / 1000.0, x)).collect();
            } else {
                // Einzelner Punkt `{"timestamp": …, "value": …}`.
                match point(v) {
                    Some(p) => vec![p],
                    None => Vec::new(),
                }
            }
        }
        _ => Vec::new(),
    };
    xs.sort_by_key(|p| p.0);
    xs.into_iter().map(|(ms, x)| (ms as f64 / 1000.0, x)).collect()
}

// ── Wärme-Welt der Aufnahme (Messspeicher, Wetter, Anwesenheit) ─────────────────────────────────

/// Außentemperatur je Fall (`outdoor` von `gen_voll.py`): (Fall, Mittel, Amplitude, Drift je Tag).
const OUTDOOR: &[(&str, f64, f64, f64)] = &[
    ("heat-abwesend-ganztag", 2.0, 3.0, 0.0),
    ("heat-abwesenheit-nachts", 2.0, 3.0, 0.0),
    ("heat-cop-flat", 1.0, 4.0, 0.0),
    ("heat-cop-flat-kalt", -9.0, 3.0, 0.0),
    ("heat-cop-high", 1.0, 4.0, 0.0),
    ("heat-cop-high-kalt", -9.0, 3.0, 0.0),
    ("heat-cop-poor", 1.0, 4.0, 0.0),
    ("heat-cop-poor-kalt", -9.0, 3.0, 0.0),
    ("heat-cop-steep", 1.0, 4.0, 0.0),
    ("heat-cop-steep-kalt", -9.0, 3.0, 0.0),
    ("heat-elektrisch-begrenzt", 2.0, 3.0, 0.0),
    ("heat-elektrisch-begrenzt-h", 2.0, 3.0, 0.0),
    ("heat-frost-feucht", 1.0, 3.0, 0.0),
    ("heat-frost-ohne-feuchte", 1.0, 3.0, 0.0),
    ("heat-frost-q-kalt", -3.0, 3.0, 0.0),
    ("heat-frost-trocken", 1.0, 3.0, 0.0),
    ("heat-frost-warm", 9.0, 3.0, 0.0),
    ("heat-fruehjahr-umstellung", 5.0, 3.0, 0.0),
    ("heat-geblockt", 2.0, 3.0, 0.0),
    ("heat-geblockt-lang", 2.0, 3.0, 0.0),
    ("heat-gesperrt-erste-slots", 2.0, 3.0, 0.0),
    ("heat-grenzen-eng", 3.0, 3.0, 0.0),
    ("heat-grenzen-hoch", 3.0, 3.0, 0.0),
    ("heat-grenzen-niedrig", 3.0, 3.0, 0.0),
    ("heat-grenzen-weit", 3.0, 3.0, 0.0),
    ("heat-groesse-gross", 2.0, 3.0, 0.0),
    ("heat-groesse-gross-kalt", -9.0, 3.0, 0.0),
    ("heat-groesse-klein", 2.0, 3.0, 0.0),
    ("heat-groesse-klein-kalt", -9.0, 3.0, 0.0),
    ("heat-haus-dicht", 3.0, 3.0, 0.0),
    ("heat-haus-grosser-speicher", 3.0, 3.0, 0.0),
    ("heat-haus-gut-gekoppelt", 3.0, 3.0, 0.0),
    ("heat-haus-leicht", 3.0, 3.0, 0.0),
    ("heat-haus-schlecht-gekoppelt", 3.0, 3.0, 0.0),
    ("heat-haus-traege", 3.0, 3.0, 0.0),
    ("heat-haus-undicht", 3.0, 3.0, 0.0),
    ("heat-herbst-umstellung", 5.0, 3.0, 0.0),
    ("heat-horizont-48", 1.0, 3.0, 1.5),
    ("heat-immer-anwesend", 2.0, 3.0, 0.0),
    ("heat-lauft-h", 2.0, 3.0, 0.0),
    ("heat-luft-kalt-q", -8.0, 3.0, 0.0),
    ("heat-luftverteilung", 3.0, 3.0, 0.0),
    ("heat-luftverteilung-q", 3.0, 3.0, 0.0),
    ("heat-nachtpreis", 0.0, 3.0, 0.0),
    ("heat-ohne-akku", 2.0, 3.0, 0.0),
    ("heat-preis-flach", 2.0, 3.0, 0.0),
    ("heat-preis-negativ", 2.0, 3.0, 0.0),
    ("heat-preis-spitze", 0.0, 3.0, 0.0),
    ("heat-preis-spitze-q", 2.0, 3.0, 0.0),
    ("heat-sommer", 24.0, 4.0, 0.0),
    ("heat-sommer-q", 24.0, 4.0, 0.0),
    ("heat-speicher-leer", 3.0, 3.0, 0.0),
    ("heat-speicher-voll", 3.0, 3.0, 0.0),
    ("heat-speicher-voll-warm", 12.0, 3.0, 0.0),
    ("heat-start-energie", 4.0, 3.0, 0.0),
    ("heat-start-energie-h", 2.0, 3.0, 0.0),
    ("heat-std", 4.0, 3.0, 0.0),
    ("heat-std-lauft", 4.0, 3.0, 0.0),
    ("heat-std-q", 4.0, 3.0, 0.0),
    ("heat-tail-auto", 2.0, 3.0, 0.0),
    ("heat-teilslot", 2.0, 3.0, 0.0),
    ("kombi-wp-ev", 2.0, 3.0, 0.0),
    ("kombi-wp-ev-geraet-reserve", 1.0, 3.0, 0.0),
    ("kombi-wp-geraet-frist", 2.0, 3.0, 0.0),
    ("kombi-wp-geraet-negativ-dst", 6.0, 3.0, 0.0),
    ("kombi-wp-negativ-netzgrenzen", 2.0, 3.0, 0.0),
    ("kombi-wp-netzgrenzen-ev", -2.0, 3.0, 0.0),
    ("kombi-wp-reserve", 2.0, 3.0, 0.0),
    ("n1699-sperre-ende-vor-beginn", 2.0, 3.0, 0.0),
    ("n1699-wp-ohne-mindestmodulation", 2.0, 3.0, 0.0),
];

fn world_num(v: Option<&Value>, default: f64) -> f64 {
    v.and_then(as_plain_num).unwrap_or(default)
}

/// Wetterreihe nach `FakePrediction.key_to_raw_series` (`gen_voll.py`): 96 Stunden ab örtlicher
/// Mitternacht im 1-Stunden-Raster (unabhängig vom Fall-Intervall; auch 15-min-Fälle bekommen die
/// stündliche Reihe, sie wird von beiden Seiten auf das Slot-Raster gehoben): Wert =
/// `mean + amp·sin(2π(Stunde−9)/24) + drift·Tag`.
fn fake_prediction_series(origin_s: f64, tz: &str, params: (f64, f64, f64)) -> Vec<(f64, f64)> {
    let (mean, amp, drift) = params;
    (0..96)
        .map(|h| {
            let t = origin_s + h as f64 * 3600.0;
            let hour = (dvhub_optimizer::tz::local_minute_of_day((t * 1000.0) as i64, tz) / 60) as f64;
            let v = mean + amp * (2.0 * std::f64::consts::PI * (hour - 9.0) / 24.0).sin() + drift * (h / 24) as f64;
            (t, v)
        })
        .collect()
}

/// Feuchtereihe `weather_relative_humidity` (`FakePrediction.key_to_raw_series` in `gen_voll.py`):
/// dieselbe Formel wie die Außentemperatur, aber auf 0..100 geklemmt; je Fall nur bei
/// vorhandenem `thermal_world.humidity` (`run_case` reicht `w.get("humidity")` weiter).
fn humidity_series(origin_s: f64, tz: &str, params: (f64, f64, f64)) -> Vec<(f64, f64)> {
    let (mean, amp, drift) = params;
    (0..96)
        .map(|h| {
            let t = origin_s + h as f64 * 3600.0;
            let hour = (dvhub_optimizer::tz::local_minute_of_day((t * 1000.0) as i64, tz) / 60) as f64;
            let v = mean + amp * (2.0 * std::f64::consts::PI * (hour - 9.0) / 24.0).sin() + drift * (h / 24) as f64;
            (t, v.clamp(0.0, 100.0))
        })
        .collect()
}

/// Wetterreihe `weather_temp_air` der Aufnahme: `outdoor` je Fall aus `gen_voll.py` (Default
/// mean 4, amp 3, drift 0 – wie `run_case`: `spec.get("outdoor") or {"mean": 4.0}`); die Reihe
/// ist fallintervall-unabhängig stündlich – `bounded_forecast_array` hebt sie auf 900-s Fälle.
fn weather_series(case: &str, origin_s: f64, tz: &str) -> Vec<(f64, f64)> {
    let params = OUTDOOR.iter().find(|r| r.0 == case).map_or((4.0, 3.0, 0.0), |r| (r.1, r.2, r.3));
    fake_prediction_series(origin_s, tz, params)
}

/// Messverläufe der Aufnahme (`histories` von `gen_voll.py`): 841 Minutenwerte bis `now`.
fn thermal_samples(world: &Value, now_s: f64, key: &str) -> Option<Vec<(f64, f64)>> {
    let minutes = 14 * 60;
    let run_min = world_num(world.get("running_min"), 0.0);
    let value = |i: i64| -> Option<f64> {
        match key {
            "living-temp" => Some(world_num(world.get("room_c"), 20.8)),
            "outdoor-temp" => Some(world_num(world.get("outdoor_now_c"), 4.0)),
            "hp-power" => Some(if i as f64 > minutes as f64 - run_min { 1200.0 } else { 5.0 }),
            "hp-heat" => Some(if i as f64 > minutes as f64 - run_min { 3200.0 } else { 0.0 }),
            "air-temp" => Some(world_num(world.get("air_c"), 21.0)),
            _ => None,
        }
    };
    value(0)?;
    Some((0..=minutes).map(|i| (now_s - (minutes - i) as f64 * 60.0, value(i).unwrap_or(0.0))).collect())
}

// ── Konfigurations-Normalisierung (Aufnahme → `resolve::Input`) ────────────────────────────────

/// Nur reine Zahlzeichen (Vorzeichen, Punkt, Exponent)? Datums-/Namens-Texte scheiden aus.
fn plain_num_str(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || !t.bytes().all(|c| c.is_ascii_digit() || b"+-.eE".contains(&c)) {
        return None;
    }
    t.parse::<f64>().ok()
}

/// Zahl aus Zahl oder Zahlentext (die Brücke schreibt manche Zahlen als Text).
fn as_plain_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => plain_num_str(s),
        _ => None,
    }
}

/// Konfiguration rekursiv normalisieren: Zahlentexte werden zu Zahlen (Sonstiges bleibt unverändert).
fn normalize_nums(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for (_, x) in m.iter_mut() {
                if let Value::String(s) = x
                    && let Some(f) = plain_num_str(s)
                    && let Some(n) = serde_json::Number::from_f64(f)
                {
                    *x = Value::Number(n);
                    continue;
                }
                normalize_nums(x);
            }
        }
        Value::Array(a) => {
            for x in a {
                normalize_nums(x);
            }
        }
        _ => {}
    }
}

/// Den Horizont in der Aufnahme suchen (Name/Ort kann abweichen): Rang 0 = `horizon_hours`
/// unter `optimization`, dann `horizon` unter `optimization`, weitere `horizon`-Schlüssel;
/// `tail_horizon`/`prediction`/`historic` zählt nicht. Nur Werte als Zahl/Zahlentext.
fn find_horizon(v: &Value) -> Option<Value> {
    fn rank(key: &str, in_opt: bool) -> Option<usize> {
        let lk: String = key.chars().filter(|c| !['_', '-', ' '].contains(c)).flat_map(char::to_lowercase).collect();
        if !lk.contains("horizon") || lk.contains("tail") || lk.contains("prediction") || lk.contains("historic") {
            return None;
        }
        Some(if lk.ends_with("horizonhours") {
            if in_opt { 0 } else { 2 }
        } else if lk.ends_with("horizon") {
            if in_opt { 1 } else { 3 }
        } else {
            4
        })
    }
    let mut hits: Vec<(usize, Value)> = Vec::new();
    fn walk(v: &Value, in_opt: bool, hits: &mut Vec<(usize, Value)>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if let Some(r) = rank(k, in_opt)
                        && let Some(f) = as_plain_num(x)
                        && let Some(n) = serde_json::Number::from_f64(f)
                    {
                        hits.push((r, Value::Number(n)));
                    }
                    walk(x, in_opt || k.eq_ignore_ascii_case("optimization"), hits);
                }
            }
            Value::Array(a) => {
                for x in a {
                    walk(x, in_opt, hits);
                }
            }
            _ => {}
        }
    }
    walk(v, false, &mut hits);
    hits.sort_by_key(|(r, _)| *r);
    hits.first().map(|(_, val)| val.clone())
}

/// `optimization.interval_sec` der Aufnahme ermitteln (Python: nur 900 oder 3600, `resolve.rs`
/// liest es sonst mit Default 3600):
/// 1) explizites Feld, beliebig verschachtelt (Schlüssel enthält „interval“, Wert ∈ {900, 3600};
///    `…interval_sec` vor `…interval`),
/// 2) sonst Plausibilität über Simple-Listen-Länge × Horizon: genau ein Kandidat mit
///    `listen_len * interval == horizon * 3600` (z. B. 120 Werte × 900 s == 30 h, 72 × 3600 == 72 h),
/// 3) sonst Default 3600.
fn find_interval(input: &Value) -> i64 {
    fn walk(v: &Value, hits: &mut Vec<(usize, i64)>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    let lk: String = k.chars().filter(|c| !['_', '-', ' '].contains(c)).flat_map(char::to_lowercase).collect();
                    if lk.contains("interval")
                        && let Some(f) = as_plain_num(x)
                        && (f == 900.0 || f == 3600.0)
                    {
                        let rank = if lk.ends_with("intervalsec") { 0 } else { 1 };
                        hits.push((rank, f as i64));
                    }
                    walk(x, hits);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, hits)),
            _ => {}
        }
    }
    let mut hits: Vec<(usize, i64)> = Vec::new();
    walk(input, &mut hits);
    hits.sort_by_key(|(r, _)| *r);
    if let Some((_, iv)) = hits.first() {
        return *iv;
    }
    let Some(horizon_h) = find_horizon(input).and_then(|v| as_plain_num(&v)) else {
        return 3600;
    };
    let Some(fc) = input.get("forecasts").and_then(Value::as_object) else {
        return 3600;
    };
    let mut cands: Vec<i64> = Vec::new();
    for v in fc.values() {
        let Value::Array(a) = v else { continue };
        if !a.iter().all(|x| matches!(x, Value::Number(_) | Value::Null | Value::String(_))) {
            continue;
        }
        let len = a.len() as f64;
        for iv in [900i64, 3600] {
            if (len * iv as f64 - horizon_h * 3600.0).abs() < 1e-6 && !cands.contains(&iv) {
                cands.push(iv);
            }
        }
    }
    if cands.len() == 1 { cands[0] } else { 3600 }
}

/// `input.config` für [`resolve::resolve`] normalisieren: Zahlentexte zu Zahlen; fehlt der
/// Horizont unter `optimization.horizon_hours`, wird er aus der Aufnahme übernommen
/// (anderer Name/Ort). Ohne jeden Fund: Diagnose auf stderr (stdin/stdout bleibt frei).
fn normalize_config(input: &Value) -> Value {
    let mut cfg = input.get("config").cloned().filter(|c| c.is_object()).unwrap_or_else(|| json!({}));
    normalize_nums(&mut cfg);
    if resolve::at(&cfg, &["optimization", "horizon_hours"]).is_some() {
        return cfg;
    }
    if let Some(h) = find_horizon(input) {
        let opt = cfg.as_object_mut().unwrap().entry("optimization").or_insert_with(|| json!({}));
        if let Some(o) = opt.as_object_mut() {
            o.insert("horizon_hours".to_string(), h);
        }
    } else {
        let keys: Vec<&str> = input.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default();
        eprintln!("HINWEIS: kein Horizont in der Aufnahme; input-Schlüssel: {keys:?}");
    }
    cfg
}

// ── Kanonische Profil-Dokumente (Server-Zustand, keine Fall-Daten) ────────────────────────────

/// Kanonische Profil-Dokumente einmalig laden: alle JSON-Dateien unter
/// `testdata/ohm-planning/profile/<art>/<name>.json` (z. B. `battery/generic-lfp.json`,
/// `inverter/generic-hybrid.json`) landen in `Input.profiles` unter dem Schlüssel
/// `"<art>/<name>"` – genau so liest `resolve.rs` die Profile
/// (`profiles.get("battery/generic-lfp")`, `profiles.get("inverter/{inverter_profile}")`).
/// Profiles sind Server-Zustand, keine Fall-Daten: alle Planungsfälle teilen dieselben Dokumente.
fn recorded_profiles() -> &'static Map<String, Value> {
    static PROFILES: OnceLock<Map<String, Value>> = OnceLock::new();
    PROFILES.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-planning/profile");
        let mut out: Map<String, Value> = Map::new();
        let mut arts: Vec<PathBuf> = match std::fs::read_dir(&dir) {
            Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect(),
            Err(_) => Vec::new(),
        };
        arts.sort();
        for art_path in arts {
            let Some(art_name) = art_path.file_name().map(|s| s.to_string_lossy().to_string()) else { continue };
            let mut files: Vec<PathBuf> = match std::fs::read_dir(&art_path) {
                Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "json")).collect(),
                Err(_) => Vec::new(),
            };
            files.sort();
            for f in files {
                let Some(name) = f.file_stem().map(|s| s.to_string_lossy().to_string()) else { continue };
                let Ok(text) = std::fs::read_to_string(&f) else { continue };
                let Ok(doc) = serde_json::from_str::<Value>(&text) else { continue };
                out.insert(format!("{art_name}/{name}"), doc);
            }
        }
        let keys: Vec<&String> = out.keys().collect();
        eprintln!("PROFIL-DOCS: {} Profil-Datei(en) in {}, Schlüssel: {keys:?}", out.len(), dir.display());
        out
    })
}

// ── Ein Fall ────────────────────────────────────────────────────────────────────────────────────
/// Prognose-Übersetzung: `input.forecasts.<name>` sind einfache Zahl-Listen ohne Zeitstempel.
/// Wert i gehört zum Zeitpunkt `origin_s + i*interval_sec`, wobei `origin_s` die ÖRTLICHE
/// MITTERNACHT des Starttags ist – derselbe Raster-Ursprung (`grid.origin` / `TimeGrid.origin_s`),
/// den `resolve.rs` über `build_time_grid` bildet; gleichmäßiges UTC-Raster auch über die
/// Zeitumstellung. Quelle (Python `optimization/request/grid.py`): `RuntimeForecasts` liefert
/// „External series from local midnight on the optimization grid“, und `read_series` nimmt die
/// gelisteten Werte unverändert als Serie ab `grid.origin` (`np.asarray(supplied)`, Index i =
/// absoluter Slot i ab Mitternacht, ohne Zeitstempel); erst `slice_forecasts` schneidet auf
/// `first` ab (deshalb gehört Liste[i] an Slot origin+i, NICHT an den EMS-Start `ems_start_s`).
/// Sie werden
/// auf die von `resolve.rs` gelesenen Schlüssel und Einheiten abgebildet:
/// `pv_forecast_wh` → `pvforecast_ac_power` und `total_load` → `loadforecast_power_w`
/// (W = Wh ÷ (interval_sec/3600)), `electricity_price_per_wh` → `elecprice_marketprice_wh` und
/// `feed_in_tariff_per_wh` → `feed_in_tariff_wh` (unverändert). Nicht zugeordnete Simple-Listen
/// gehen 1:1 (mit Zeitstempeln) weiter; andere Formen bleiben wie bisher (`series_of`).
fn forecast_series(input: &Value, origin_s: f64, interval: i64) -> BTreeMap<String, Vec<(f64, f64)>> {
    let steps = interval as f64 / 3600.0;
    const RENAME: &[(&str, &str, bool)] = &[
        ("pv_forecast_wh", "pvforecast_ac_power", true),
        ("total_load", "loadforecast_power_w", true),
        ("electricity_price_per_wh", "elecprice_marketprice_wh", false),
        ("feed_in_tariff_per_wh", "feed_in_tariff_wh", false),
    ];
    let mut out: BTreeMap<String, Vec<(f64, f64)>> = BTreeMap::new();
    let Some(obj) = input.get("forecasts").and_then(Value::as_object) else {
        return out;
    };
    for (k, v) in obj {
        if let Value::Array(a) = v
            && a.iter().all(|x| matches!(x, Value::Number(_) | Value::Null | Value::String(_)))
        {
            // Einfache Zahl-Liste → Zeitstempel-Raster `origin_s + i*interval_sec` (Slot i ab
            // örtlicher Mitternacht, wie Python `read_series` die gelisteten Werte verwendet).
            let mut series: Vec<(f64, f64)> = Vec::new();
            for (i, x) in a.iter().enumerate() {
                if let Some(w) = val_of(x) {
                    series.push((origin_s + i as f64 * interval as f64, w));
                }
            }
            let renamed = RENAME.iter().find(|(from, _, _)| *from == k.as_str()).map(|(_, to, is_wh)| (to, *is_wh));
            match renamed {
                Some((to, true)) => out.insert(to.to_string(), series.into_iter().map(|(t, w)| (t, w / steps)).collect()),
                Some((to, false)) => out.insert(to.to_string(), series),
                None => out.insert(k.clone(), series),
            };
            continue;
        }
        out.insert(k.clone(), series_of(v));
    }
    out
}

/// Liefert die Abweichungen (Pfad, Python, Rust) oder den Auflösungsfehler als Meldung.
fn replay(rec: &Value, case: &str) -> Vec<(String, String, String)> {
    replay_mode(rec, case, None)
}

/// Ein Dienst, der wie der Betrieb gefüttert wurde: Konfiguration, Prognosen, Messwerte nur über `handle` (die Wege von DVhub).
type DienstSink = Vec<(OhmEngine, Map<String, Value>, i64)>;

/// Füttert einen `OhmEngine` allein über seine HTTP-Wege (`PUT /v1/profile`, `/v1/config`, `/v1/prediction/import`,
/// `/v1/measurement/value`) mit dem, was `replay_mode` sonst direkt an `resolve::resolve` gibt.
fn dienst_fuettern(
    config: &Value,
    profiles: &Map<String, Value>,
    forecasts: &BTreeMap<String, Vec<(f64, f64)>>,
    measurements: &BTreeMap<String, Vec<(f64, f64)>>,
    input: &Value,
    now_ms: i64,
) -> OhmEngine {
    let engine = OhmEngine::new(now_ms);
    let put = |path: &str, body: Option<Value>| {
        let r = engine.handle("PUT", path, body, now_ms);
        assert_eq!(r.status, 200, "PUT {path}: {:?}", r.body);
    };
    for (k, v) in profiles {
        put(&format!("/v1/profile/{k}"), Some(v.clone()));
    }
    for (group, sub) in config.as_object().into_iter().flatten() {
        match sub.as_object() {
            Some(o) => o.iter().for_each(|(k, v)| put(&format!("/v1/config/{group}/{k}"), Some(v.clone()))),
            None => put(&format!("/v1/config/{group}"), Some(sub.clone())),
        }
    }
    // Horizonte wie DVhub sie schickt (Aufnahme: `horizon_hours`, `tail_hours`, `prediction_hours`).
    for (path, field) in [
        ("optimization/horizon_hours", "horizon_hours"),
        ("optimization/tail_horizon_hours", "tail_hours"),
        ("prediction/hours", "prediction_hours"),
    ] {
        if let Some(v) = input.get(field).filter(|v| v.is_number()) {
            put(&format!("/v1/config/{path}"), Some(v.clone()));
        }
    }
    if let Some(v) = input.get("terminal_value_mode").filter(|v| v.is_string()) {
        put("/v1/config/optimization/terminal_value_mode", Some(v.clone()));
    }
    let mut rows: BTreeMap<i64, Map<String, Value>> = BTreeMap::new();
    for (key, series) in forecasts {
        for (t, v) in series {
            rows.entry((t * 1000.0).round() as i64).or_default().insert(key.clone(), json!(v));
        }
    }
    let data: Map<String, Value> = rows.into_iter().map(|(ms, row)| (dvhub_optimizer::jsdate::iso(ms), Value::Object(row))).collect();
    put("/v1/prediction/import/LoadImport?force_enable=true", Some(json!({"data": data})));
    // Nur Kanäle, die die Konfiguration kennt (die nachgebaute Welt liefert auch Kanäle, die ein Fall nicht nutzt).
    let known: Vec<String> =
        engine.handle("GET", "/v1/measurement/keys", None, now_ms).body.and_then(|b| serde_json::from_value(b).ok()).unwrap_or_default();
    for (key, series) in measurements.iter().filter(|(k, _)| known.contains(*k)) {
        for (t, v) in series {
            let iso = dvhub_optimizer::jsdate::iso((t * 1000.0).round() as i64);
            put(&format!("/v1/measurement/value?key={key}&value={v:?}&datetime={iso}"), None);
        }
    }
    engine
}

/// `via_dienst`: statt `resolve::resolve` mit nachgebauter Welt läuft die Auflösung durch einen gefütterten `OhmEngine`
/// (`strict_compat` des Dienstes, Wärme-Welt aus seinem Messspeicher). Der Dienst wandert in die Senke.
fn resolve_case(rec: &Value, case: &str, via_dienst: Option<&mut DienstSink>) -> Result<resolve::Task, Resolve> {
    let input = &rec["input"];
    let mut config = normalize_config(input);
    let now_ms = input.get("start").and_then(ts_to_ms).unwrap_or_else(|| panic!("input.start fehlt/ungültig"));
    // Intervall ermitteln und sicherstellen, dass `resolve.rs` dasselbe liest
    // (`optimization.interval_sec`; resolve sonst Default 3600 → falsche Slot-Zahl).
    let interval = find_interval(input);
    if resolve::at(&config, &["optimization", "interval_sec"]).is_none() {
        let opt = config.as_object_mut().unwrap().entry("optimization").or_insert_with(|| json!({}));
        if let Some(om) = opt.as_object_mut() {
            om.insert("interval_sec".to_string(), json!(interval));
        }
    }

    // Profile (`<art>/<name>`): kanonische Dokumente aus `testdata/ohm-planning/profile/…`
    // (einmalig gelesen); falls die Aufnahme selbst `profiles` trägt, gewinnen diese Einträge.
    let mut profiles: Map<String, Value> = recorded_profiles().clone();
    if let Some(p) = input.get("profiles").and_then(Value::as_object) {
        for (k, v) in p {
            profiles.insert(k.clone(), v.clone());
        }
    }

    // Prognosen: einfache Zahl-Listen auf `resolve.rs`-Schlüssel/Einheiten abbilden. Simple-Listen
    // koppeln an den Raster-Ursprung `grid.origin` – die ÖRTLICHE MITTERNACHT des Starttags (dieselbe Berechnung wie `TimeGrid.origin_s` in `resolve.rs`, UTC-gleichmäßig auch über die
    // Zeitumstellung): Python (`optimization/request/grid.py::read_series`) verwendet die gelisteten
    // Werte unverändert als Serie ab `grid.origin` (Index i = absoluter Slot i ab Mitternacht) und
    // schneidet erst in `slice_forecasts` auf `first` ab; `bounded_forecast_array` in `resolve.rs`
    // rechnet dieselben Slots ab `origin_s`. Geräte-Messwert-Historien je Schlüssel.
    let tzname = resolve::at(&config, &["general", "timezone"]).and_then(Value::as_str).unwrap_or(dvhub_optimizer::tz::BERLIN).to_string();
    let origin_s = local_midnight_s(resolve::ems_start_s(now_ms, interval, &tzname), &tzname) as f64;
    let forecasts = forecast_series(input, origin_s, interval);
    let histories: BTreeMap<String, Vec<(f64, f64)>> = input
        .get("measurement_histories")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), series_of(v)))
        .collect();

    let soc: Map<String, Value> = input.get("soc").and_then(Value::as_object).cloned().unwrap_or_default();
    // Top-Level-Eingabefeld `vehicle_available` der Aufnahme (Python `PlanningRequest
    // .vehicle_available`); fehlt es, bleibt die Map leer (Verhalten wie bisher).
    let vehicle_available: Map<String, Value> = input.get("vehicle_available").and_then(Value::as_object).cloned().unwrap_or_default();

    let measurement = |key: &str| -> resolve::Measurement {
        let obs = now_ms as f64 / 1000.0;
        histories.get(key)?.iter().rfind(|(ms, _)| *ms <= obs).map(|(ms, x)| ((ms * 1000.0) as i64, *x))
    };
    let history = |key: &str| -> Vec<(f64, f64)> { histories.get(key).cloned().unwrap_or_default() };

    // Wärme-Welt (nur Fälle mit `devices.heat_sources`).
    let heat = resolve::at(&config, &["devices", "heat_sources"]).and_then(Value::as_object).is_some_and(|o| !o.is_empty());
    let world = input.get("thermal_world").cloned().unwrap_or(Value::Null);
    let world = if world.is_null() { json!({}) } else { world };
    let now_s = now_ms as f64 / 1000.0;
    let mut forecasts = forecasts;
    if heat {
        forecasts.insert("weather_temp_air".to_string(), weather_series(case, origin_s, &tzname));
        // Feuchtereihe nur bei vorhandenem `thermal_world.humidity` (Python: ohne den Schlüssel der Anbieter).
        if let Some(h) = world.get("humidity") {
            let params = (world_num(h.get("mean"), 0.0), world_num(h.get("amp"), 3.0), world_num(h.get("drift"), 0.0));
            forecasts.insert("weather_relative_humidity".to_string(), humidity_series(origin_s, &tzname, params));
        }
    }
    let series = |key: &str| -> Option<Vec<(f64, f64)>> { forecasts.get(key).cloned() };
    let away: Option<(i64, i64)> = match world.get("away") {
        None => Some((12, 17)),
        Some(Value::Array(a)) if a.len() == 2 => Some((a[0].as_i64().unwrap_or(0), a[1].as_i64().unwrap_or(0))),
        _ => None,
    };
    let samples = |key: &str| thermal_samples(&world, now_s, key);
    let presence = |_area: &str, _obs: f64, starts: &[f64]| -> Result<Vec<thermal::PresenceEstimate>, String> {
        Ok(starts
            .iter()
            .map(|s| {
                let hour = dvhub_optimizer::tz::local_minute_of_day((*s * 1000.0) as i64, &tzname) / 60;
                let a = away.is_some_and(|(from, to)| from <= hour && hour < to);
                thermal::PresenceEstimate {
                    probability: Some(if a { 0.02 } else { 0.95 }),
                    history_is_provisional: false,
                    source: "history".into(),
                }
            })
            .collect())
    };
    let mut blocks: BTreeMap<String, Vec<(f64, f64)>> = BTreeMap::new();
    let dienst_task = via_dienst.map(|sink| {
        let mut measurements: BTreeMap<String, Vec<(f64, f64)>> = histories.clone();
        if heat {
            for key in ["living-temp", "outdoor-temp", "hp-power", "hp-heat", "air-temp"] {
                if let Some(s) = thermal_samples(&world, now_s, key) {
                    measurements.insert(key.to_string(), s);
                }
            }
        }
        let engine = dienst_fuettern(&config, &profiles, &forecasts, &measurements, input, now_ms);
        let task = engine.task(&soc, now_ms);
        sink.push((engine, soc.clone(), now_ms));
        task
    });
    if let Some(b) = input.get("heat_source_blocks").and_then(Value::as_object) {
        for (id, periods) in b {
            let list = periods
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| {
                    let (s, e) = (p.get(0)?.as_str()?, p.get(1)?.as_str()?);
                    Some((dvhub_optimizer::jsdate::date_parse(s)? as f64 / 1000.0, dvhub_optimizer::jsdate::date_parse(e)? as f64 / 1000.0))
                })
                .collect();
            blocks.insert(id.clone(), list);
        }
    }
    let thermal_world = thermal::ThermalWorld { samples: &samples, presence: Some(&presence), blocks: &blocks };

    match dienst_task {
        Some(task) => task,
        None => resolve::resolve(&resolve::Input {
            config: &config,
            profiles: &profiles,
            series: &series,
            measurement: &measurement,
            history: &history,
            soc: &soc,
            now_ms,
            strict_compat: false,
            drop_unplannable_appliances: false,
            vehicle_available: &vehicle_available,
            vehicle_away: &Map::new(),
            thermal: Some(&thermal_world),
            soft_memory: &std::collections::BTreeMap::new(),
        }),
    }
}

fn replay_mode(rec: &Value, case: &str, via_dienst: Option<&mut DienstSink>) -> Vec<(String, String, String)> {
    let task = &rec["task"];
    let resolved = resolve_case(rec, case, via_dienst);
    let mut out = Vec::new();
    match resolved {
        Ok(t) => {
            let kernel = &t.kernel;
            for k in ["problem", "objective_settings", "search_settings", "search_space"] {
                if let (Some(p), Some(r)) = (task.get(k), kernel.get(k)) {
                    diff(k, p, r, &mut out);
                }
            }
            // Wärme-Warnungen (`thermal_not_planned`: Code, Text, Geräte). Andere Warnungen formatieren Zeitpunkte
            // anders als Python (z. B. `deadline (…+00:00)`) und gehören nicht zu diesem Port.
            let only_thermal = |v: &Value| -> Value {
                Value::Array(v.as_array().into_iter().flatten().filter(|w| w["code"] == thermal::THERMAL_NOT_PLANNED).cloned().collect())
            };
            if let Some(p) = task.get("warnings") {
                diff("warnings", &only_thermal(p), &only_thermal(&Value::Array(t.warnings.clone())), &mut out);
            }
            // Geratelisten (Reihenfolge egal).
            for (want, got) in [("battery_ids", &t.battery_ids), ("vehicle_ids", &t.vehicle_ids), ("appliance_ids", &t.appliance_ids)] {
                let a: Vec<String> =
                    task.get(want).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
                let mut b = got.clone();
                let mut a = a;
                a.sort();
                b.sort();
                if a != b {
                    out.push((want.to_string(), trim(&json!(a)), trim(&json!(b))));
                }
            }
        }
        Err(Resolve::Unsupported(m)) => out.push(("<resolve>".to_string(), "-".to_string(), m)),
        Err(Resolve::Invalid(m)) => out.push(("<resolve>".to_string(), "-".to_string(), m)),
    }
    out
}

// ── Einmalige kompakte Diagnose (stdout) für den ERSTEN abweichenden Fall ──────────────────────

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Einmalige kompakte Diagnose auf stdout für den ersten abweichenden Fall: vollständige
/// Top-Level-Key-Liste von `rec`, vollständige Key-Liste von `rec["input"]` und die bis zu 20
/// ersten Treffer einer rekursiven Suche nach Schlüsseln oder String-Werten, die `profile` oder
/// `generic-lfp` enthalten (je Zeile: Pfad, Typ, <=100-Zeichen-Auszug), damit sie `tail -60`
/// überleben.
fn diagnose_first_case(rec: &Value, name: &str) {
    let top_keys: Vec<&String> = rec.as_object().map(|o| o.keys().collect()).unwrap_or_default();
    println!("DIAG {name}: top-level keys = {top_keys:?}");
    let input = &rec["input"];
    let in_keys: Vec<&String> = input.as_object().map(|o| o.keys().collect()).unwrap_or_default();
    println!("DIAG {name}: input keys = {in_keys:?}");
    let hit = |s: &str| s.to_lowercase().contains("profile") || s.to_lowercase().contains("generic-lfp");
    let mut hits: Vec<String> = Vec::new();
    fn walk(v: &Value, path: &str, hit: &dyn Fn(&str) -> bool, hits: &mut Vec<String>) {
        if hits.len() >= 20 {
            return;
        }
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if hit(k) {
                        let excerpt: String = x.to_string().chars().take(100).collect();
                        hits.push(format!("{}{k}: {} = {}", path, type_name(x), excerpt));
                        if hits.len() >= 20 {
                            return;
                        }
                    }
                    walk(x, &format!("{path}{k}/"), hit, hits);
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    walk(x, &format!("{path}[{i}]"), hit, hits);
                }
            }
            Value::String(s) if hit(s) => {
                let excerpt: String = s.chars().take(100).collect();
                hits.push(format!("{}: string = {}", path.trim_end_matches('/'), excerpt));
            }
            _ => {}
        }
    }
    walk(rec, "", &hit, &mut hits);
    for h in &hits {
        println!("DIAG {name}: {h}");
    }
    // Einmalige Diagnose der erwarteten Kern-Blöcke (Battery-/Wechselrichter-Parameter), die die
    // Python-Seite fuer `generic-lfp`/Wechselrichterprofil (ohne profile_adjustment bzw. mit
    // Teildaten) angewandt hat: daraus lassen sich die Profile-Werte (C-Rates, Kapazitaet,
    // max_discharge_power_w, Wirkungsgrade) fuer den Alias-Ersatz exakt ablesen (je Feld eine
    // Zeile, ohne Kuerzung, da Kern-Zahlen Text sind und der Vergleich bitgenau ist).
    let task = &rec["task"];
    let dump = |path: &[&str]| -> Option<Value> {
        let mut v: &Value = task;
        for k in path {
            v = v.get(*k)?;
        }
        Some(v.clone())
    };
    if let Some(b) = dump(&["problem", "batteries"]).and_then(|v| v.get(0).cloned()) {
        for k in [
            "capacity_wh",
            "initial_soc_pct",
            "min_soc_pct",
            "max_soc_pct",
            "charging_efficiency",
            "discharging_efficiency",
            "max_charge_power_w",
            "max_discharge_power_w",
            "lcos_per_kwh",
            "charge_rates",
            "peak_shaving",
            "charge_power_step_w",
            "is_vehicle",
            "charge_power_limit_w_by_soc",
            "discharge_power_limit_w_by_soc",
            "charging_efficiency_curve",
            "discharging_efficiency_curve",
            "available",
            "discharge_floor_pct",
        ] {
            let s = b.get(k).map(Value::to_string).unwrap_or_else(|| "<fehlt>".to_string());
            println!("DIAG {name}: erwartet battery[0].{k} = {s}");
        }
    }
    if let Some(v) = dump(&["problem", "vehicles"]).filter(|v| v.as_array().is_some_and(|a| !a.is_empty())) {
        println!("DIAG {name}: erwartet vehicles = {}", v);
    }
    if let Some(i) = dump(&["problem", "inverters"]).and_then(|v| v.get(0).cloned()) {
        for k in [
            "max_power_w",
            "battery_index",
            "dc_to_ac_efficiency",
            "ac_to_dc_efficiency",
            "dc_to_ac_efficiency_curve",
            "ac_to_dc_efficiency_curve",
            "max_ac_charge_power_w",
            "ac_charge_limits_total_charge",
            "dc_to_ac_efficiency_reference_load_fraction",
        ] {
            let s = i.get(k).map(Value::to_string).unwrap_or_else(|| "<fehlt>".to_string());
            println!("DIAG {name}: erwartet inverter[0].{k} = {s}");
        }
    }
    if let Some(w) = task.get("warnings") {
        println!("DIAG {name}: erwartet warnings = {}", w);
    }
}

#[test]
fn planung_faelle_gleich() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-planning");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{} nicht lesbar: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "gz"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "keine Aufnahmen in {}", dir.display());

    let mut gleich = 0usize;
    let mut abweichend = 0usize;
    let uebersprungen = 0usize;
    // Ausgabekuerzung: pro abweichendem Fall nur EINE Zeile; am Ende werden max. 3 davon
    // gedruckt, alle uebrigen nur als Sammel-Zeile (`tail -60` des Pruefbefehls). Testlogik unveraendert.
    let mut detail_lines: Vec<String> = Vec::new();
    // Vollständige Differenzliste je abweichendem Fall (bis 20 Unterschiede je Fall, Rest nur als
    // Anzahl) für die Datei `target/ohm-plan-diff.log`. stdout-Zeile `OHM-PLANNING …` und die
    // Testlogik bleiben unverändert; die Log-Datei ist reine Zusatz-Diagnostik.
    let mut diff_log: Vec<String> = Vec::new();
    for f in &files {
        let rec = fixture(f);
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let d = replay(&rec, name.trim_end_matches(".json.gz"));
        // Error-Fixture-Zweignahme: Die Aufnahme trägt `error` und kein `task` (Python scheiterte
        // bei der Konfigurations-Validierung, z. B. `HomeApplianceCommonSettings.validate_schedule_bounds`
        // bzw. `duration_h le=24`). Sie zählt als gleich, wenn `resolve` ein Err liefert; dabei werden
        // der Python-`error` und die Rust-Meldung ausgegeben. Zähllogik (`gleich >= 86`, übersprungen)
        // bleibt unverändert.
        let err_case = rec.get("error").is_some_and(|v| !v.is_null()) && rec.get("task").is_none_or(Value::is_null);
        if err_case {
            if d.len() == 1 && d[0].0 == "<resolve>" {
                gleich += 1;
                eprintln!("── {name}: Error-Fixture gleich: python={} rust={}", trim(&rec["error"]), trim(&Value::String(d[0].2.clone())));
                continue;
            }
            abweichend += 1;
            let detail = if d.is_empty() {
                "Rust hat aufgelöst, Python fehlgeschlagen".to_string()
            } else {
                format!(
                    "{} Abweichungen | {}",
                    d.len(),
                    d.iter()
                        .take(5)
                        .enumerate()
                        .map(|(i, (p, py, rs))| format!("[{}] {p}: python={py} rust={rs}", i + 1))
                        .collect::<Vec<_>>()
                        .join(" | ")
                )
            };
            detail_lines.push(format!("── {name}: {detail}"));
            diff_log.push(format!("── {name}: Python-Fehler = {}", trim(&rec["error"])));
            diff_log.push(format!("   Rust: {detail}"));
            continue;
        }
        if d.is_empty() {
            gleich += 1;
            continue;
        }
        abweichend += 1;
        // Einmalige kompakte Struktur-Diagnose (stdout) für den ersten abweichenden Fall.
        if abweichend == 1 {
            diagnose_first_case(&rec, &name);
        }
        // Ein Fall = EINE Zeile: die ersten 5 Unterschiede (Pfad, Python, Rust) in dieser Zeile.
        detail_lines.push(format!(
            "── {name}: {} Abweichungen | {}",
            d.len(),
            d.iter()
                .take(5)
                .enumerate()
                .map(|(i, (p, py, rs))| format!("[{}] {p}: python={py} rust={rs}", i + 1))
                .collect::<Vec<_>>()
                .join(" | ")
        ));
        // Volle Differenzliste des Falls in die Log-Datei (stdout/eprintln unverändert).
        diff_log.push(format!("── {name}: {} Abweichungen", d.len()));
        for (i, (p, py, rs)) in d.iter().take(20).enumerate() {
            diff_log.push(format!("   [{}] {p}: python={py} rust={rs}", i + 1));
        }
        if d.len() > 20 {
            diff_log.push(format!("   … +{} weitere (nur Anzahl)", d.len() - 20));
        }
    }
    // Differenz-Log schreiben: Pfad ist an das Crate gebunden (`CARGO_MANIFEST_DIR/../../target/…`),
    // nicht am (hier nicht vorhandenen) Arbeitsverzeichnis; Elternverzeichnis wird angelegt.
    // Scheitern ist nicht kritisch.
    let log_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ohm-plan-diff.log");
    let log_text = if diff_log.is_empty() { String::new() } else { format!("{}\n", diff_log.join("\n")) };
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&log_path, &log_text) {
        Ok(()) => eprintln!(
            "DIFF-LOG: {} geschrieben ({} Byte, {} Fälle mit Abweichungen)",
            log_path.display(),
            log_text.len(),
            detail_lines.len()
        ),
        Err(e) => eprintln!("DIFF-LOG: {} nicht geschrieben: {e}", log_path.display()),
    }
    for line in detail_lines.iter().take(3) {
        eprintln!("{line}");
    }
    if detail_lines.len() > 3 {
        eprintln!("weitere {}/faelle", detail_lines.len() - 3);
    }
    println!("OHM-PLANNING gleich={gleich} abweichend={abweichend} uebersprungen={uebersprungen}");
    assert!(abweichend == 0 && gleich >= 160, "OHM-PLANNING: gleich={gleich} abweichend={abweichend}");
}

/// Wärme über den echten Einstieg des Dienstes (`OhmEngine::handle`: Konfiguration, Prognosen und Messwerte nur per PUT,
/// dann `POST /v1/optimize`). Der Dienst hat keinen Anbieter `PresenceHistory` (Python-Vorhersagemodul, nicht portiert):
/// 1. Alle 61 Aufnahmen nutzen ihn → der Dienst muss sie ehrlich mit „nicht unterstützt“ ablehnen (kein stiller Ersatz).
///
/// 2. Ohne Anwesenheitsanbieter (Aufnahme mit abgeschaltetem Anbieter) löst der Dienst dieselbe Kern-Aufgabe auf wie
///    `resolve::resolve` mit der nachgebauten Welt, und der Lauf `POST /v1/optimize` antwortet 200 mit Wärme in der Lösung.
///
/// Vor der Änderung (`thermal: None` im Dienst) ist Teil 2 rot: jeder Fall ist dort „nicht unterstützt“.
#[test]
fn waerme_ueber_den_dienst() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-planning");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "gz"))
        .collect();
    files.sort();
    let (mut abgelehnt, mut gleich, mut gelaufen, mut abweichend) = (0usize, 0usize, 0usize, 0usize);
    let mut lines = Vec::new();
    for f in &files {
        let rec = fixture(f);
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let case = name.trim_end_matches(".json.gz");
        if rec.get("task").is_none_or(|t| !t.is_object()) || rec["task"]["problem"]["thermal"].as_array().is_none_or(Vec::is_empty) {
            continue;
        }
        // 1. mit Anwesenheitsanbieter
        let mut sink: DienstSink = Vec::new();
        match resolve_case(&rec, case, Some(&mut sink)) {
            Err(Resolve::Unsupported(m)) if m.contains("PresenceHistory") => abgelehnt += 1,
            other => {
                abweichend += 1;
                lines.push(format!(
                    "{name}: mit PresenceHistory erwartet „nicht unterstützt“, bekam {}",
                    other.map_or_else(|e| format!("{e:?}"), |_| "Aufgabe".into())
                ));
            }
        }
        // 2. ohne Anwesenheitsanbieter
        let mut ohne = rec.clone();
        ohne["input"]["config"]["presence"]["provider"] = Value::Null;
        // Sperren sind Felder des Lauf-Aufrufs, den der Dienst nicht annimmt.
        ohne["input"]["heat_source_blocks"] = json!({});
        let direct = resolve_case(&ohne, case, None);
        let mut sink: DienstSink = Vec::new();
        let dienst = resolve_case(&ohne, case, Some(&mut sink));
        match (direct, dienst) {
            (Ok(d), Ok(s)) => {
                let mut diffs = Vec::new();
                for k in ["problem", "objective_settings", "search_settings", "search_space"] {
                    diff(k, &d.kernel[k], &s.kernel[k], &mut diffs);
                }
                if d.thermal_ids != s.thermal_ids || s.thermal_ids.is_empty() {
                    diffs.push(("thermal_ids".into(), format!("{:?}", d.thermal_ids), format!("{:?}", s.thermal_ids)));
                }
                if !diffs.is_empty() {
                    abweichend += 1;
                    lines.push(format!(
                        "{name}: Dienst weicht von der Auflösung mit nachgebauter Welt ab: {} {} {}",
                        diffs[0].0, diffs[0].1, diffs[0].2
                    ));
                    continue;
                }
                gleich += 1;
                let (engine, soc, now_ms) = &sink[0];
                let reply = engine.handle("POST", "/v1/optimize", Some(json!({"soc": soc})), *now_ms);
                if reply.status != 200 {
                    abweichend += 1;
                    lines.push(format!("{name}: POST /v1/optimize {} {:?}", reply.status, reply.body));
                    continue;
                }
                let native = engine
                    .handle("GET", "/v1/energy-management/optimization/solution/OHMRAKEL42", None, *now_ms)
                    .body
                    .unwrap_or(Value::Null);
                let ids = native["thermal_ids"].as_array().cloned().unwrap_or_default();
                if ids.is_empty() || !ids.iter().all(|id| native["controls"][format!("{}_heat_w", id.as_str().unwrap_or(""))].is_array()) {
                    abweichend += 1;
                    lines.push(format!("{name}: Lösung ohne Wärme (thermal_ids {ids:?})"));
                    continue;
                }
                gelaufen += 1;
            }
            (d, s) => {
                abweichend += 1;
                let text = |r: Result<resolve::Task, Resolve>| r.map_or_else(|e| format!("{e:?}"), |_| "Aufgabe".into());
                lines.push(format!("{name}: ohne Anbieter direkt {} / Dienst {}", text(d), text(s)));
            }
        }
    }
    for l in lines.iter().take(20) {
        println!("DIENST-DIFF {l}");
    }
    println!("OHM-WAERME-DIENST abgelehnt_mit_anbieter={abgelehnt} gleich={gleich} gelaufen={gelaufen} abweichend={abweichend}");
    assert!(
        abweichend == 0 && abgelehnt >= 61 && gleich >= 61 && gelaufen == gleich,
        "OHM-WAERME-DIENST: abgelehnt={abgelehnt} gleich={gleich} gelaufen={gelaufen} abweichend={abweichend}"
    );
}

// ── Wärme-Ausgabe gegen Python (Orakel `testdata/ohm-ausgabe/<fall>.json.gz`, `tools/ohm-orakel/run_ausgabe.sh`) ──────────
//
// Je Wärmefall vier Aufnahmen der Ausgabe von `run_planning` (Python fab6332f): `mit` (Anwesenheit aus der nachgebauten Welt),
// `ohne` (kein Anwesenheitsanbieter, keine Sperren – das, was der Dienst kann), `verstoss` (die Suche liefert einen Heizplan mit
// Verstoß → `_hold_valid_heat`) und `solver` (die Suche meldet gescheiterte Heizpläne). Verglichen werden die Antworten des Dienstes
// im JSON-Format von FastAPI: Lösung (`/optimization/solution`), Plan (`/plan`), native Lösung (`.../OHMRAKEL42`) und die
// Wärmepläne (`/v1/energy-management/thermal-plan`). Zahlen auf 1e-9 relativ, die Suchstatistik nur auf aarch64 (Referenz).

// Felder erst ab v0.4.2: siehe `IGNORE`.
const AUSGABE_IGNORIERT: &[&str] = &[
    "id",
    "generated_at",
    "energy_management_plan_id",
    "optimization_solution_id",
    "seconds",
    "pid",
    "started_at",
    "standby_power_w",
    "battery_pv_limitable",
    "pv_charge_limit_w",
];

fn ausgabe_zahl(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

fn ausgabe_diff(path: &str, want: &Value, got: &Value, out: &mut Vec<String>) {
    if out.len() >= 12 {
        return;
    }
    match (want, got) {
        (Value::Number(a), Value::Number(b)) => {
            if !ausgabe_zahl(a.as_f64().unwrap(), b.as_f64().unwrap()) {
                out.push(format!("{path}: python {a} rust {b}"));
            }
        }
        (Value::Object(a), Value::Object(b)) => {
            for k in a.keys().chain(b.keys().filter(|k| !a.contains_key(*k))) {
                if AUSGABE_IGNORIERT.contains(&k.as_str()) || (k == "statistics" && !cfg!(target_arch = "aarch64")) {
                    continue;
                }
                match (a.get(k), b.get(k)) {
                    (Some(p), Some(q)) => ausgabe_diff(&format!("{path}/{k}"), p, q, out),
                    (p, q) => out.push(format!("{path}/{k}: python {} rust {}", p.is_some(), q.is_some())),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                out.push(format!("{path}: Länge python {} rust {}", a.len(), b.len()));
                return;
            }
            for (i, (p, q)) in a.iter().zip(b).enumerate() {
                ausgabe_diff(&format!("{path}[{i}]"), p, q, out);
            }
        }
        _ if want == got => {}
        _ => out.push(format!("{path}: python {} rust {}", trim(want), trim(got))),
    }
}

/// Außer auf aarch64 (dort sind die Fixtures aufgenommen; armv7 und x86_64 runden anders, x86_64 seit GitHub-CI 18.12.)
/// (Christin 09.12.: „gleiche Qualität reicht“): Eine Ausgabe mit anderem Plan gilt nur, wenn ihr Zielwert höchstens
/// 1e-6 € neben Python liegt und dieselben Warnungen kommen. Ob der Plan zulässig ist, prüft `waerme_suche_gleichwertig`.
/// Auf aarch64 immer `false`: dort bleibt bitgleich Pflicht.
fn gleichwertig_anders_gerundet(case: &str, want: &Value, got: &Value, diffs: &[String]) -> bool {
    if cfg!(target_arch = "aarch64") {
        return false;
    }
    let total = |v: &Value| v["objective"]["total_eur"].as_f64().unwrap_or(f64::NAN);
    let abstand = (total(want) - total(got)).abs();
    let codes = |v: &Value| {
        v["warnings"].as_array().map(|a| a.iter().map(|w| w.get("code").cloned().unwrap_or_else(|| w.clone())).collect::<Vec<_>>())
    };
    let ok = abstand <= 1e-6 && codes(want) == codes(got);
    println!("GLEICHWERTIG {case}: {ok}, Zielwert-Abstand {abstand:e} €, {} Felder anders", diffs.len());
    ok
}

fn ausgabe_fixture(case: &str) -> Value {
    fixture(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../../testdata/ohm-ausgabe/{case}.json.gz")))
}

/// Alle Wärmefälle der Aufnahmen mit Namen und Inhalt.
fn waerme_faelle() -> Vec<(String, Value)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-planning");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "gz"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|f| (f.file_name().unwrap().to_string_lossy().trim_end_matches(".json.gz").to_string(), fixture(f)))
        .filter(|(_, rec)| {
            rec.get("task").is_some_and(|t| t.is_object()) && rec["task"]["problem"]["thermal"].as_array().is_some_and(|a| !a.is_empty())
        })
        .collect()
}

/// Aufnahme ohne Anwesenheitsanbieter und ohne Sperren (was der Dienst kann).
fn ohne_anbieter(rec: &Value) -> Value {
    let mut ohne = rec.clone();
    ohne["input"]["config"]["presence"]["provider"] = Value::Null;
    ohne["input"]["heat_source_blocks"] = json!({});
    ohne
}

/// Der Dienst antwortet auf `POST /v1/optimize` und liefert Lösung, Plan, native Lösung und Wärmepläne wie Python (`ohne`).
#[test]
fn waerme_ausgabe_ueber_den_dienst_gleich_python() {
    let (mut gleich, mut abweichend) = (0usize, 0usize);
    let mut lines = Vec::new();
    for (case, rec) in waerme_faelle() {
        let want = ausgabe_fixture(&case);
        let want = &want["varianten"]["ohne"];
        let mut sink: DienstSink = Vec::new();
        if let Err(e) = resolve_case(&ohne_anbieter(&rec), &case, Some(&mut sink)) {
            abweichend += 1;
            lines.push(format!("{case}: Auflösung scheitert: {e:?}"));
            continue;
        }
        let (engine, soc, now_ms) = &sink[0];
        let reply = engine.handle("POST", "/v1/optimize", Some(json!({"soc": soc})), *now_ms);
        if reply.status != 200 {
            abweichend += 1;
            lines.push(format!("{case}: POST /v1/optimize {} {:?}", reply.status, reply.body));
            continue;
        }
        let get = |path: &str| engine.handle("GET", path, None, *now_ms).body.unwrap_or(Value::Null);
        let mut diffs = Vec::new();
        ausgabe_diff("solution", &want["solution"], &get("/v1/energy-management/optimization/solution"), &mut diffs);
        ausgabe_diff("plan", &want["plan"], &get("/v1/energy-management/plan"), &mut diffs);
        ausgabe_diff("native", &want["native"], &get("/v1/energy-management/optimization/solution/OHMRAKEL42"), &mut diffs);
        ausgabe_diff("thermal_plans", &want["thermal_plans"], &get("/v1/energy-management/thermal-plan"), &mut diffs);
        let native = get("/v1/energy-management/optimization/solution/OHMRAKEL42");
        if diffs.is_empty() || gleichwertig_anders_gerundet(&case, &want["native"], &native, &diffs) {
            gleich += 1;
        } else {
            abweichend += 1;
            lines.push(format!("{case}: {}", diffs.iter().take(3).cloned().collect::<Vec<_>>().join(" | ")));
        }
    }
    for l in lines.iter().take(20) {
        println!("AUSGABE-DIFF {l}");
    }
    println!("OHM-WAERME-AUSGABE-DIENST gleich={gleich} abweichend={abweichend}");
    assert!(abweichend == 0 && gleich >= 61, "OHM-WAERME-AUSGABE-DIENST: gleich={gleich} abweichend={abweichend}");
}

/// OHMRAKEL-Nachzug (Python Akkudoktor-EOS main 0974b4cc): Fälle OHNE Wärmegerät, für die es eine Ausgabe-Aufnahme gibt
/// (`testdata/ohm-ausgabe/<fall>.json.gz`, Variante `mit`; Vollladung halten, Reserve, #1631). Der Dienst antwortet auf
/// `POST /v1/optimize` mit Lösung, Plan und nativer Lösung wie Python. Gibt es keine Python-Lösung (Planungsfehler), muss die
/// Auflösung oder die Planung scheitern. Druckt `OHM-NACHZUG-AUSGABE gleich=<n> abweichend=<m>`.
/// Umgebung: `OHM_FAELLE=a,b` beschränkt auf Fälle (Teilstring des Namens).
#[test]
fn nachzug_ausgabe_ohne_waerme_ueber_den_dienst_gleich_python() {
    let only: Vec<String> = std::env::var("OHM_FAELLE").map(|v| v.split(',').map(str::to_string).collect()).unwrap_or_default();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-planning");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "gz"))
        .collect();
    files.sort();
    let (mut gleich, mut abweichend) = (0usize, 0usize);
    let mut lines = Vec::new();
    for f in &files {
        let case = f.file_name().unwrap().to_string_lossy().trim_end_matches(".json.gz").to_string();
        if !only.is_empty() && !only.iter().any(|o| case.contains(o.as_str())) {
            continue;
        }
        let aus = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../../testdata/ohm-ausgabe/{case}.json.gz"));
        let rec = fixture(f);
        let has_thermal = rec["task"]["problem"]["thermal"].as_array().is_some_and(|a| !a.is_empty());
        if !aus.exists() || has_thermal {
            continue;
        }
        let want = ausgabe_fixture(&case);
        let want = &want["varianten"]["mit"];
        let mut sink: DienstSink = Vec::new();
        if let Err(e) = resolve_case(&rec, &case, Some(&mut sink)) {
            abweichend += 1;
            lines.push(format!("{case}: Auflösung scheitert: {e:?}"));
            continue;
        }
        let (engine, soc, now_ms) = &sink[0];
        let reply = engine.handle("POST", "/v1/optimize", Some(json!({"soc": soc})), *now_ms);
        if reply.status != 200 {
            abweichend += 1;
            lines.push(format!("{case}: POST /v1/optimize {} {:?}", reply.status, reply.body));
            continue;
        }
        let get = |path: &str| engine.handle("GET", path, None, *now_ms).body.unwrap_or(Value::Null);
        let mut diffs = Vec::new();
        ausgabe_diff("solution", &want["solution"], &get("/v1/energy-management/optimization/solution"), &mut diffs);
        ausgabe_diff("plan", &want["plan"], &get("/v1/energy-management/plan"), &mut diffs);
        ausgabe_diff("native", &want["native"], &get("/v1/energy-management/optimization/solution/OHMRAKEL42"), &mut diffs);
        if diffs.is_empty() {
            gleich += 1;
        } else {
            abweichend += 1;
            lines.push(format!("{case}: {}", diffs.iter().take(3).cloned().collect::<Vec<_>>().join(" | ")));
        }
    }
    for l in lines.iter().take(30) {
        println!("AUSGABE-DIFF {l}");
    }
    println!("OHM-NACHZUG-AUSGABE gleich={gleich} abweichend={abweichend}");
    assert!(abweichend == 0 && (gleich >= 22 || !only.is_empty()), "OHM-NACHZUG-AUSGABE: gleich={gleich} abweichend={abweichend}");
}

/// Ausgabe mit Anwesenheit (`mit`): Anwesenheitsspalten der Vorhersage (`<id>_presence_probability`, `_presence_comfort_weight`),
/// Schutzwarnungen (`thermal_protection_violated`) und Wärmepläne bei Lauf über `outcome::build`.
/// Schnittstelle (neu): `outcome::build(task, problem, objective, found, result, warm_started, now_ms, held)` mit
/// `held: &BTreeMap<usize, usize>` (Gerät → Zahl der Verstöße, leer ohne Ersatz) und `Outputs::thermal_plans: Value`.
#[test]
fn waerme_ausgabe_mit_anwesenheit_gleich_python() {
    use dvhub_optimizer::ohm_engine::outcome;
    use dvhub_optimizer::ohm_kernel::{read_request, solve};
    use eos_ohmrakel::kernel::simulate::simulate;
    use eos_ohmrakel::objective::Objective;
    let (mut gleich, mut abweichend) = (0usize, 0usize);
    let mut lines = Vec::new();
    for (case, rec) in waerme_faelle() {
        let want = ausgabe_fixture(&case);
        let want = &want["varianten"]["mit"];
        let now_ms = rec["input"].get("start").and_then(ts_to_ms).unwrap();
        let task = resolve_case(&rec, &case, None).unwrap_or_else(|e| panic!("{case}: {e:?}"));
        let req = read_request(&task.kernel).unwrap_or_else(|_| panic!("{case}: Kern-Aufgabe"));
        let found = solve(&req).unwrap_or_else(|_| panic!("{case}: Suche"));
        let result = simulate(&req.problem, &found.plan, 0, None, None).unwrap();
        let objective = Objective::new(&req.problem, Some(req.objective_settings.clone())).unwrap();
        let out = outcome::build(&task, &req.problem, &objective, &found, &result, false, now_ms, &BTreeMap::new()).unwrap();
        let mut diffs = Vec::new();
        ausgabe_diff("solution", &want["solution"], &out.solution, &mut diffs);
        ausgabe_diff("plan", &want["plan"], &out.plan, &mut diffs);
        ausgabe_diff("native", &want["native"], &out.native, &mut diffs);
        ausgabe_diff("thermal_plans", &want["thermal_plans"], &out.thermal_plans, &mut diffs);
        if diffs.is_empty() || gleichwertig_anders_gerundet(&case, &want["native"], &out.native, &diffs) {
            gleich += 1;
        } else {
            abweichend += 1;
            lines.push(format!("{case}: {}", diffs.iter().take(3).cloned().collect::<Vec<_>>().join(" | ")));
        }
    }
    for l in lines.iter().take(20) {
        println!("AUSGABE-DIFF {l}");
    }
    println!("OHM-WAERME-AUSGABE-MIT gleich={gleich} abweichend={abweichend}");
    assert!(abweichend == 0 && gleich >= 61, "OHM-WAERME-AUSGABE-MIT: gleich={gleich} abweichend={abweichend}");
}

/// Ersetzen ungültiger Heizpläne (`_hold_valid_heat`) und die Warnung `thermal_heat_plan_failed` (Python `planner.py`), je Fall der
/// Aufnahmen `verstoss` und `solver` (die ersten drei Wärmefälle).
/// Schnittstelle (neu): `dvhub_optimizer::ohm_engine::heat_hold::hold_valid_heat(problem, objective, space, settings, found, start)
/// -> Result<(SearchResult, BTreeMap<usize, usize>), String>` (Gerät → Zahl der Verstöße; Ergebnis mit ersetztem Plan,
/// bewertet und neu geprüft).
#[test]
fn waerme_ersatzplan_und_warnung_gleich_python() {
    use dvhub_optimizer::ohm_engine::heat_hold::hold_valid_heat;
    use dvhub_optimizer::ohm_engine::outcome;
    use dvhub_optimizer::ohm_kernel::read_request;
    use eos_ohmrakel::io::parity::Compare;
    use eos_ohmrakel::io::read_plan;
    use eos_ohmrakel::kernel::simulate::simulate;
    use eos_ohmrakel::objective::Objective;
    use eos_ohmrakel::search::checks::check_plan;
    use eos_ohmrakel::search::search::DeviceSearch;
    use eos_ohmrakel::search::warmstart::shift_plan;
    let (mut gleich, mut abweichend, mut faelle) = (0usize, 0usize, 0usize);
    let mut lines = Vec::new();
    for (case, rec) in waerme_faelle() {
        let want_all = ausgabe_fixture(&case);
        if want_all["varianten"].get("verstoss").is_none() {
            continue;
        }
        faelle += 1;
        let ohne = ohne_anbieter(&rec);
        let task = resolve_case(&ohne, &case, None).unwrap();
        let req = read_request(&task.kernel).unwrap_or_else(|_| panic!("{case}: Kern-Aufgabe"));
        let (problem, space, settings) = (&req.problem, &req.search_space, &req.search_settings);
        let objective = Objective::new(problem, Some(req.objective_settings.clone())).unwrap();
        let now_ms = ohne["input"].get("start").and_then(ts_to_ms).unwrap();
        let mut diffs: Vec<String> = Vec::new();
        // verstoss: Plan der Suche mit Verstoß in Gerät 0, Slot 3 (wie `gen_ausgabe.py`); erst ohne, dann mit gehaltenem Startplan
        let mut run = DeviceSearch::new(problem, &objective, Some(space.clone()), Some(settings.clone())).unwrap();
        let clean = run.solve(None, &[]).unwrap();
        let mut found = clean.clone();
        found.plan.thermal_heat_w[(0, 3)] = problem.thermal[0].heat_limit_w()[3] * 4.0 + 500.0;
        found.violations = check_plan(problem, &found.plan, Some(space), Some(settings)).unwrap();
        let holds = want_all["varianten"]["verstoss"]["hold"].as_array().unwrap();
        let start = shift_plan(problem, &clean.plan, 4, Some(space), Some(settings)).unwrap();
        for (k, start_plan) in [None, Some(&start)].into_iter().enumerate() {
            let want = &holds[k];
            match hold_valid_heat(problem, &objective, space, settings, found.clone(), start_plan) {
                Err(e) => diffs.push(format!("Ersatz {k}: {e}")),
                Ok((replaced, held)) => {
                    let mut cmp = Compare::default();
                    cmp.plan("plan", &read_plan(&want["result_plan"], "plan").unwrap(), &replaced.plan);
                    diffs.extend(
                        cmp.diffs
                            .iter()
                            .filter(|d| d.size > 1e-6)
                            .map(|d| format!("Ersatz {k}: {} [{}] python={} rust={}", d.field, d.index, d.python, d.rust)),
                    );
                    let want_held: BTreeMap<String, i64> =
                        want["held"].as_object().unwrap().iter().map(|(a, b)| (a.clone(), b.as_i64().unwrap())).collect();
                    let got_held: BTreeMap<String, i64> = held.iter().map(|(i, n)| (task.thermal_ids[*i].clone(), *n as i64)).collect();
                    if want_held != got_held {
                        diffs.push(format!("Ersatz {k}: gehalten python={want_held:?} rust={got_held:?}"));
                    }
                    if replaced.violations.len() != want["result_violations"].as_array().unwrap().len() {
                        diffs.push(format!(
                            "Ersatz {k}: Verstöße danach python={} rust={}",
                            want["result_violations"].as_array().unwrap().len(),
                            replaced.violations.len()
                        ));
                    }
                    if k == 0 {
                        // Warnung in der nativen Lösung (Lauf ohne Startplan)
                        let result = simulate(problem, &replaced.plan, 0, None, None).unwrap();
                        let out = outcome::build(&task, problem, &objective, &replaced, &result, false, now_ms, &held).unwrap();
                        ausgabe_diff(
                            "warnings",
                            &json!(want_all["varianten"]["verstoss"]["warnings"]),
                            &out.native["warnings"],
                            &mut diffs,
                        );
                    }
                }
            }
        }
        // solver: gescheiterte Heizpläne der Suche
        let mut failed = clean.clone();
        failed.stats.unchanged.insert("thermal_failed".into(), 2);
        failed.stats.failed_heat_sources.insert(0);
        let result = simulate(problem, &failed.plan, 0, None, None).unwrap();
        let out = outcome::build(&task, problem, &objective, &failed, &result, false, now_ms, &BTreeMap::new()).unwrap();
        ausgabe_diff("warnings(solver)", &json!(want_all["varianten"]["solver"]["warnings"]), &out.native["warnings"], &mut diffs);
        if diffs.is_empty() {
            gleich += 1;
        } else {
            abweichend += 1;
            lines.push(format!("{case}: {}", diffs.iter().take(3).cloned().collect::<Vec<_>>().join(" | ")));
        }
    }
    for l in lines.iter().take(20) {
        println!("ERSATZ-DIFF {l}");
    }
    println!("OHM-WAERME-ERSATZ faelle={faelle} gleich={gleich} abweichend={abweichend}");
    assert!(
        faelle >= 3 && abweichend == 0 && gleich == faelle,
        "OHM-WAERME-ERSATZ: faelle={faelle} gleich={gleich} abweichend={abweichend}"
    );
}

/// EOS d461b80d `check_output_names` (Beginn von `run_planning`): Aufnahmen, deren Planung in Python an zwei gleichen
/// Ergebnisnamen scheitert (`error.stage == "planning"` mit aufgelöster Aufgabe), scheitern in Rust mit derselben Meldung.
/// Die Kennungen kommen aus der Python-Aufgabe; dass Rust dieselben auflöst, prüft `planung_faelle_gleich`.
#[test]
fn planung_namenskollision_gleich_python() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-planning");
    let mut geprueft = 0;
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok().map(|e| e.path())).collect();
    files.sort();
    for f in files.iter().filter(|p| p.extension().is_some_and(|x| x == "gz")) {
        let rec = fixture(f);
        let (Some(task), Some(error)) = (rec.get("task").filter(|t| t.is_object()), rec.get("error").filter(|e| e.is_object())) else {
            continue;
        };
        if error["stage"] != "planning" || !error["message"].as_str().is_some_and(|m| m.contains("would overwrite others")) {
            continue;
        }
        let ids =
            |k: &str| -> Vec<String> { task[k].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect() };
        let thermal: Vec<String> =
            task["thermal"].as_array().into_iter().flatten().filter_map(|t| t["source_id"].as_str().map(str::to_string)).collect();
        let got = dvhub_optimizer::ohm_engine::outcome::check_output_names(
            &ids("battery_ids"),
            &ids("vehicle_ids"),
            &ids("appliance_ids"),
            &thermal,
        );
        assert_eq!(got.err().as_deref(), error["message"].as_str(), "{}", f.display());
        geprueft += 1;
    }
    assert!(geprueft >= 1, "keine Aufnahme mit Namenskollision");
}

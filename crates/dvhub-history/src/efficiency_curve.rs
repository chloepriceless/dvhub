//! `services/inverter-efficiency/curve.js` @84694cce – lastabhängige Wirkungsgradkurve (Akku-DC → AC) aus den
//! Tageszeilen je Lastbereich (`inverter_efficiency_bins_daily`). Deterministisch: dieselben Zeilen ergeben dieselbe
//! Kurve, bitgenau mit Prüfsummen (`inputHash`/`curveHash` = sha256 über `JSON.stringify`, erste 16 Hex-Zeichen).

use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const CURVE_WINDOW_DAYS: i64 = 180;
pub const CURVE_PERIOD_DAYS: i64 = 30;
pub const CURVE_PERIOD_EPOCH: &str = "2026-01-01";
pub const CURVE_MIN_DAYS: usize = 14;
pub const CURVE_MIN_HOURS: f64 = 10.0;
pub const CURVE_MIN_POINTS: usize = 3;
pub const CURVE_MIN_SECONDS_PER_BIN: f64 = 1800.0;
pub const CURVE_LOW_LOAD_FRAC: f64 = 0.10;
const ETA_MIN: f64 = 0.5;
const ETA_MAX: f64 = 0.99;
const NOT_MEASURABLE_ETA: f64 = 0.99;
const DAY: i64 = 86_400_000;

/// `r(v, d)` = `Math.round(v * 10 ** d) / 10 ** d`.
fn r(v: f64, d: i32) -> f64 {
    let f = 10f64.powi(d);
    math_round(v * f) / f
}

/// `num(v)` = `Number.isFinite(Number(v)) ? Number(v) : 0`.
fn num(v: Option<&Value>) -> f64 {
    let n = crate::jsv::number(v);
    if n.is_finite() { n } else { 0.0 }
}

/// Zahl als JSON wie JS (`-0` → `0`, ganze Zahlen ohne Nachkomma).
fn jf(x: f64) -> Value {
    serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number)
}

/// `sha(obj)` = sha256(JSON.stringify(obj)).hex.slice(0, 16).
pub fn sha(obj: &Value) -> String {
    let text = dvhub_core::http::json_text(obj);
    let h = Sha256::digest(text.as_bytes());
    hex::encode(h)[..16].to_string()
}

fn iso_day(ms: i64) -> String {
    crate::jsv::iso(ms)[..10].to_string()
}

/// Fenster `[from, to]` (YYYY-MM-DD): `to` = letzter Tag der zuletzt abgeschlossenen 30-Tage-Periode bis einschließlich
/// `yesterday`, `from` = `to − (days − 1)` (Node `curveWindow`). Ungültiges Datum → `None` (Node wirft).
pub fn curve_window(yesterday: &str) -> Option<(String, String)> {
    let day_ms = |s: &str| crate::jsv::parse_date_only(s).map(|(y, m, d)| crate::jsv::date_utc_ms(y, i64::from(m), i64::from(d)));
    let y = day_ms(yesterday)?;
    let e = day_ms(CURVE_PERIOD_EPOCH)?;
    let completed = ((math_round((y - e) as f64 / DAY as f64) + 1.0) / CURVE_PERIOD_DAYS as f64).floor() as i64;
    let to_ms = e + (completed * CURVE_PERIOD_DAYS - 1) * DAY;
    Some((iso_day(to_ms - (CURVE_WINDOW_DAYS - 1) * DAY), iso_day(to_ms)))
}

#[derive(Default, Clone, Copy)]
struct Bin {
    ac: f64,
    dc: f64,
    s: f64,
}

struct Canon {
    day: String,
    bin: f64,
    ac: f64,
    dc: f64,
    s: f64,
}

/// `String(v)` für das Tagesfeld (fehlend `undefined`).
fn js_string(v: Option<&Value>) -> String {
    dvhub_config::js::to_js_string(v)
}

/// Richtung der Kurve: Entladen (Akku-DC → AC, Node) oder Laden (AC → Akku-DC, nur Rust).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    Discharge,
    Charge,
}

/// `fitInverterCurve(rows, { pnomW, window })`: Entladekurve (Akku-DC → AC), η = `ac_wh / dc_wh`.
pub fn fit_inverter_curve(rows: &[Map<String, Value>], pnom_w: &Value, window: Option<(&str, &str)>) -> Value {
    fit_curve(rows, pnom_w, window, Dir::Discharge)
}

/// Ladekurve (AC → Akku-DC) aus `charger_efficiency_bins_daily`: `ac_wh` ist die AC-Aufnahme, `dc_wh` die Energie in den
/// Akku, η = `dc_wh / ac_wh` über dem AC-Lastanteil. Gleiche Fenster, Klassen, Mindestmengen, Status und Prüfsummen wie
/// die Entladekurve, nur mit den Wörtern „Ladedaten“.
pub fn fit_charger_curve(rows: &[Map<String, Value>], pnom_w: &Value, window: Option<(&str, &str)>) -> Value {
    fit_curve(rows, pnom_w, window, Dir::Charge)
}

fn fit_curve(rows: &[Map<String, Value>], pnom_w: &Value, window: Option<(&str, &str)>, dir: Dir) -> Value {
    let charge = dir == Dir::Charge;
    // Nenner des Wirkungsgrads: Entladen DC (in den Wechselrichter), Laden AC (aus dem Netz).
    let den_of = |ac: f64, dc: f64| if charge { ac } else { dc };
    let pnom = num(Some(pnom_w));
    let mut canon: Vec<Canon> = rows
        .iter()
        .map(|x| Canon {
            day: js_string(x.get("day")).chars().take(10).collect(),
            bin: num(x.get("bin")).trunc(),
            ac: r(num(x.get("ac_wh")), 3),
            dc: r(num(x.get("dc_wh")), 3),
            s: r(num(x.get("seconds")), 1),
        })
        .filter(|x| window.is_none_or(|(from, to)| x.day.as_str() >= from && x.day.as_str() <= to))
        .collect();
    canon.sort_by(|a, b| a.day.cmp(&b.day).then(a.bin.partial_cmp(&b.bin).unwrap_or(std::cmp::Ordering::Equal)));
    let canon_json: Vec<Value> =
        canon.iter().map(|x| json!({ "day": x.day, "bin": jf(x.bin), "ac": jf(x.ac), "dc": jf(x.dc), "s": jf(x.s) })).collect();
    let input_hash = sha(&json!({ "pnom": jf(pnom), "canon": canon_json }));

    // Map in Einfügereihenfolge (die Summe `usedDc` läuft darüber, nicht sortiert).
    let mut bins: Vec<(i64, Bin)> = Vec::new();
    let mut days: Vec<&str> = Vec::new();
    let (mut ac, mut dc, mut seconds) = (0.0, 0.0, 0.0);
    for x in &canon {
        if x.s <= 0.0 || den_of(x.ac, x.dc) <= 0.0 {
            continue;
        }
        if !days.contains(&x.day.as_str()) {
            days.push(&x.day);
        }
        ac += x.ac;
        dc += x.dc;
        seconds += x.s;
        let key = x.bin as i64;
        let b = match bins.iter_mut().find(|(k, _)| *k == key) {
            Some((_, b)) => b,
            None => {
                bins.push((key, Bin::default()));
                &mut bins.last_mut().expect("eben eingefügt").1
            }
        };
        b.ac += x.ac;
        b.dc += x.dc;
        b.s += x.s;
    }

    let mut points: Vec<(f64, f64)> = Vec::new();
    let mut frac_dc = 0.0;
    let mut sorted: Vec<&(i64, Bin)> = bins.iter().collect();
    sorted.sort_by_key(|(k, _)| *k);
    for (_, b) in sorted {
        if b.s < CURVE_MIN_SECONDS_PER_BIN || den_of(b.ac, b.dc) <= 0.0 || pnom <= 0.0 {
            continue;
        }
        let frac = r((b.ac * 3600.0 / b.s) / pnom, 4);
        let ratio = if charge { b.dc / b.ac } else { b.ac / b.dc };
        let eta = r(ETA_MAX.min(ETA_MIN.max(ratio)), 3);
        if points.last().is_some_and(|p| frac <= p.0) {
            continue;
        }
        points.push((frac, eta));
        frac_dc += frac * den_of(b.ac, b.dc);
    }
    let used_dc = if points.is_empty() {
        0.0
    } else {
        bins.iter()
            .filter(|(_, b)| b.s >= CURVE_MIN_SECONDS_PER_BIN && den_of(b.ac, b.dc) > 0.0)
            .fold(0.0, |a, (_, b)| a + den_of(b.ac, b.dc))
    };

    let reference_eta = (den_of(ac, dc) > 0.0).then(|| r(if charge { dc / ac } else { ac / dc }, 3));
    let reference_frac = (used_dc > 0.0).then(|| r(frac_dc / used_dc, 4));
    let hours = r(seconds / 3600.0, 1);
    let points_json = Value::Array(points.iter().map(|(f, e)| json!([jf(*f), jf(*e)])).collect());
    let opt = |x: Option<f64>| x.map_or(Value::Null, jf);
    let js = dvhub_core::http::js_number;

    let (status, reason): (&str, Option<String>) = if pnom <= 0.0 {
        ("insufficient_data", Some("Nennleistung unbekannt".into()))
    } else if days.len() < CURVE_MIN_DAYS {
        (
            "insufficient_data",
            Some(format!("erst {} von {CURVE_MIN_DAYS} Tagen mit {}", days.len(), if charge { "Ladedaten" } else { "Entladedaten" })),
        )
    } else if seconds / 3600.0 < CURVE_MIN_HOURS {
        (
            "insufficient_data",
            Some(format!("erst {} von {} h {}", js(hours), js(CURVE_MIN_HOURS), if charge { "Laden" } else { "Entladung" })),
        )
    } else if reference_eta.unwrap_or(0.0) >= NOT_MEASURABLE_ETA {
        let why = if charge {
            "Laden ohne Wandlerverlust — Wirkungsgrad nicht messbar"
        } else {
            "Last wird aus dem Akku abgeleitet — Wirkungsgrad nicht messbar"
        };
        ("not_measurable", Some(why.into()))
    } else if points.len() < CURVE_MIN_POINTS {
        ("insufficient_data", Some(format!("erst {} von {CURVE_MIN_POINTS} Lastbereichen mit genug Daten", points.len())))
    } else if points[0].0 > CURVE_LOW_LOAD_FRAC {
        ("insufficient_data", Some("keine Daten im Schwachlastbereich".into()))
    } else {
        ("ok", None)
    };

    let curve_hash = if status == "ok" {
        json!(sha(&json!({ "points": points_json, "referenceEta": opt(reference_eta), "referenceFrac": opt(reference_frac) })))
    } else {
        Value::Null
    };
    json!({
        "status": status,
        "reason": reason,
        "pnomW": jf(pnom),
        "window": window.map_or(Value::Null, |(from, to)| json!({ "from": from, "to": to })),
        "days": days.len(),
        "hours": jf(hours),
        "points": points_json,
        "referenceEta": opt(reference_eta),
        "referenceFrac": opt(reference_frac),
        "inputHash": input_hash,
        "curveHash": curve_hash,
    })
}

/// `etaAt(points, frac)`: η bei Lastanteil `frac` (linear interpoliert, an den Enden gehalten).
pub fn eta_at(points: &[(f64, f64)], frac: f64) -> Option<f64> {
    let first = points.first()?;
    if frac <= first.0 {
        return Some(first.1);
    }
    for w in points.windows(2) {
        let ((x0, e0), (x1, e1)) = (w[0], w[1]);
        if frac <= x1 {
            return Some(e0 + ((frac - x0) / (x1 - x0)) * (e1 - e0));
        }
    }
    points.last().map(|p| p.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(day: &str, bin: i64, ac: f64, dc: f64, s: f64) -> Map<String, Value> {
        let v = json!({ "day": day, "bin": bin, "ac_wh": ac, "dc_wh": dc, "seconds": s });
        v.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn fenster_wie_node() {
        // Node: curveWindow('2026-12-07') → { from: '2026-05-31', to: '2026-11-26' }.
        assert_eq!(curve_window("2026-12-07"), Some(("2026-05-31".into(), "2026-11-26".into())));
        assert_eq!(curve_window("2026-01-29"), Some(("2025-07-05".into(), "2025-12-31".into())));
        assert_eq!(curve_window("2026-01-30"), Some(("2025-08-04".into(), "2026-01-30".into())));
        assert_eq!(curve_window("kaputt"), None);
    }

    #[test]
    fn zu_wenig_daten() {
        let c = fit_inverter_curve(&[row("2026-11-01", 0, 10.0, 12.0, 100.0)], &json!(24000), None);
        assert_eq!(c["status"], "insufficient_data");
        assert_eq!(c["reason"], "erst 1 von 14 Tagen mit Entladedaten");
        assert_eq!(c["curveHash"], Value::Null);
        let c = fit_inverter_curve(&[], &json!(0), None);
        assert_eq!(c["reason"], "Nennleistung unbekannt");
    }

    /// 14 Tage Laden aus dem Netz: je Tag drei Lastbereiche mit bekannten η (AC-Aufnahme → Energie in den Akku).
    fn lade_zeilen() -> Vec<Map<String, Value>> {
        let mut rows = Vec::new();
        for d in 1..=14 {
            let day = format!("2026-11-{d:02}");
            rows.push(row(&day, 2, 450.0, 405.0, 3600.0)); // 450 W AC, η 0,90
            rows.push(row(&day, 10, 2200.0, 2090.0, 3600.0)); // 2200 W AC, η 0,95
            rows.push(row(&day, 17, 9000.0, 8100.0, 3600.0)); // 9000 W AC, η 0,90
        }
        rows
    }

    #[test]
    fn ladekurve_aus_telemetrie_zeilen() {
        let c = fit_charger_curve(&lade_zeilen(), &json!(10000), None);
        assert_eq!(c["status"], "ok", "{c}");
        // Lastanteil aus der AC-Aufnahme, η = Akku-DC / AC.
        assert_eq!(c["points"], json!([[0.045, 0.9], [0.22, 0.95], [0.9, 0.9]]));
        assert_eq!(c["days"].as_u64(), Some(14));
        assert_eq!(c["hours"].as_f64(), Some(42.0));
        assert_eq!(c["referenceEta"].as_f64(), Some(0.909)); // (405 + 2090 + 8100) / (450 + 2200 + 9000)
        assert!(c["curveHash"].is_string());
        // Die Entladekurve liest dieselben Zeilen andersherum (ac/dc) und bleibt unverändert.
        let d = fit_inverter_curve(&lade_zeilen(), &json!(10000), None);
        assert_ne!(d["points"], c["points"]);
    }

    #[test]
    fn ladekurve_zu_wenig_daten_sagt_laden() {
        let c = fit_charger_curve(&[row("2026-11-01", 0, 10.0, 9.0, 100.0)], &json!(24000), None);
        assert_eq!(c["status"], "insufficient_data");
        assert_eq!(c["reason"], "erst 1 von 14 Tagen mit Ladedaten");
    }

    #[test]
    fn interpolation() {
        let p = [(0.05, 0.8), (0.2, 0.9), (0.5, 0.95)];
        assert_eq!(eta_at(&p, 0.01), Some(0.8));
        assert_eq!(eta_at(&p, 0.9), Some(0.95));
        assert!((eta_at(&p, 0.125).unwrap_or(0.0) - 0.85).abs() < 1e-12);
        assert_eq!(eta_at(&[], 0.1), None);
    }
}

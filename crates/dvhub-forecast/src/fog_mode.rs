//! Nebelmodus der PV-Prognose, reiner Rechenteil (ohne Ablage, ohne Uhr; der Dienst dazu ist [`crate::fog_guard`]).
//!
//! An Tagen mit Nebel oder Hochnebel sagen alle PV-Dienste zu viel voraus. Gemeldet ist er meist schon am Vortag im
//! Wettercode (WMO 45/48). Im Frühherbst löst er sich fast immer auf, im Winter selten; deshalb hängt der Startwert am
//! mittäglichen Sonnenstand, und die Anlage lernt aus ihren letzten Nebeltagen. Rückrechnung über 107 Tage (01.09.–22.12.2026):
//! an gemeldeten Tagen 13,5 → 7,5 kWh Tagesfehler, über alle Tage 10,8 → 9,4.
//!
//! Nicht verwechseln mit [`crate::fog_correction`] (alter Node-Port nach Sichtweite, unbenutzt).

use crate::tz;
use std::collections::{BTreeMap, HashSet};

pub const HOUR_MS: i64 = 3_600_000;
pub const SLOT_MS: i64 = 900_000;
/// Gezählt werden die Stunden 8 bis 16 Uhr Ortszeit (letzte endet 17 Uhr).
pub const FIRST_HOUR: i64 = 8;
pub const LAST_HOUR: i64 = 16;
/// So viele gemeldete Nebelstunden machen einen Nebeltag.
pub const MIN_FOG_HOURS: u8 = 3;
/// So viele der neun Stunden müssen einen Wettercode haben, sonst gilt der Tag als „kein Wetter bekannt“.
pub const MIN_KNOWN_HOURS: u8 = 5;
/// Sonnenstand am Mittag, bis zu dem der tiefste Startwert gilt, und ab dem nicht mehr gedämpft wird.
const LOW_SUN_DEG: f64 = 22.0;
const HIGH_SUN_DEG: f64 = 33.0;
const LOW_SUN_START: f64 = 0.5;
/// Gewicht des Startwerts gegen die gelernten Tage.
const START_WEIGHT: f64 = 3.0;
pub const LEARN_DAYS: i64 = 30;
const LEARN_MAX: usize = 8;
const Q_MIN: f64 = 0.15;
/// Rücknahme: 6 abgeschlossene Viertelstunden (90 min). Rückrechnung über 2/4/6/8/12: Tagesfehler fast gleich (6,2 bis 6,4 statt
/// 7,5 kWh), Wechsel je Nebeltag 3,3 / 2,2 / 1,7 / 1,7 / 1,1. Kürzer schwankt mehr, länger ist träger, ohne genauer zu sein.
pub const WINDOW_SLOTS: i64 = 6;
const MIN_WINDOW_SLOTS: usize = 3;
/// Nur messen, wenn die Prognose im Fenster im Mittel mindestens diesen Anteil der Tagesspitze hat.
const MIN_SHARE_OF_PEAK: f64 = 0.2;
const STEP: f64 = 0.05;
/// Kleinste Änderung, die am laufenden Tag übernommen wird (gegen Flattern).
const HYSTERESIS: f64 = 0.1;

pub fn is_fog_code(code: i64) -> bool {
    code == 45 || code == 48
}

/// Nebelstunden eines Ortstags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DayCount {
    pub known: u8,
    pub fog: u8,
}

/// Zählt je Ortstag die Nebelstunden zwischen 8 und 16 Uhr. `codes`: Beginn der Stunde (UTC-ms) → Wettercode.
pub fn count_fog_hours(codes: &BTreeMap<i64, i64>, zone: &str) -> BTreeMap<String, DayCount> {
    let mut out: BTreeMap<String, DayCount> = BTreeMap::new();
    for (t, code) in codes {
        let hour = tz::local_minute_of_day(*t, zone).div_euclid(60);
        if !(FIRST_HOUR..=LAST_HOUR).contains(&hour) {
            continue;
        }
        let e = out.entry(tz::local_date(*t, zone)).or_default();
        e.known = e.known.saturating_add(1);
        if is_fog_code(*code) {
            e.fog = e.fog.saturating_add(1);
        }
    }
    out
}

/// Mittäglicher Sonnenstand in Grad: 90 − |Breite − Deklination| (Nord- und Südhalbkugel, Tropen).
pub fn noon_height_deg(lat: f64, day: &str) -> Option<f64> {
    let (year, _, _) = tz::parse_date(day)?;
    let n = tz::day_number(day)? - tz::day_number(&format!("{year:04}-01-01"))? + 1;
    let decl = 23.44 * (360.0 * (284.0 + n as f64) / 365.0).to_radians().sin();
    Some(90.0 - (lat - decl).abs())
}

/// Startwert nach Sonnenstand: ≤ 22° → 0,5; ≥ 33° → 1; dazwischen gerade Linie.
pub fn start_value(height_deg: f64) -> f64 {
    let share = ((height_deg - LOW_SUN_DEG) / (HIGH_SUN_DEG - LOW_SUN_DEG)).clamp(0.0, 1.0);
    LOW_SUN_START + (1.0 - LOW_SUN_START) * share
}

/// Ein ausgewerteter Nebeltag: gemessen / ungedämpfte Prognose.
#[derive(Debug, Clone, PartialEq)]
pub struct Learned {
    pub day: String,
    pub q: f64,
}

pub fn quotient(actual_kwh: f64, raw_kwh: f64) -> Option<f64> {
    (raw_kwh > 0.0 && actual_kwh.is_finite() && raw_kwh.is_finite()).then(|| (actual_kwh / raw_kwh).clamp(Q_MIN, 1.0))
}

/// Faktor eines Nebeltags: Startwert (zählt wie drei Tage) und die höchstens 8 letzten Nebeltage der 30 Tage davor.
pub fn learned_factor(start: f64, day: &str, learned: &[Learned]) -> f64 {
    let Some(n) = tz::day_number(day) else { return start };
    let mut past: Vec<(i64, f64)> = learned
        .iter()
        .filter_map(|l| tz::day_number(&l.day).map(|d| (d, l.q)))
        .filter(|(d, q)| *d < n && n - *d <= LEARN_DAYS && q.is_finite())
        .collect();
    past.sort_by_key(|(d, _)| std::cmp::Reverse(*d));
    past.truncate(LEARN_MAX);
    let sum: f64 = past.iter().map(|(_, q)| q).sum();
    (start * START_WEIGHT + sum) / (START_WEIGHT + past.len() as f64)
}

/// Verhältnis gemessen / ungedämpfte Prognose über die letzten abgeschlossenen Viertelstunden. `None`: zu wenig Werte oder
/// die Prognose ist (morgens, abends) noch zu klein für eine Aussage. `raw` und `actual`: Beginn der Viertelstunde → W.
pub fn recent_ratio(raw: &BTreeMap<i64, f64>, actual: &BTreeMap<i64, f64>, skip: &HashSet<i64>, now_ms: i64, peak_w: f64) -> Option<f64> {
    let end = now_ms.div_euclid(SLOT_MS) * SLOT_MS;
    let (mut p, mut a, mut n) = (0.0, 0.0, 0usize);
    for i in 1..=WINDOW_SLOTS {
        let t = end - i * SLOT_MS;
        if skip.contains(&t) {
            continue;
        }
        let (Some(pw), Some(aw)) = (raw.get(&t), actual.get(&t)) else { continue };
        p += pw;
        a += aw;
        n += 1;
    }
    if n < MIN_WINDOW_SLOTS || peak_w <= 0.0 || p / (n as f64) < MIN_SHARE_OF_PEAK * peak_w {
        return None;
    }
    Some(a / p)
}

/// Wirksamer Faktor am laufenden Tag: nie unter `base`, höchstens 1. Ohne Verhältnis bleibt der Stand.
pub fn effective_factor(base: f64, current: f64, ratio: Option<f64>) -> f64 {
    let current = current.max(base);
    let Some(r) = ratio.filter(|r| r.is_finite()) else { return current };
    let target = ((r.clamp(0.0, 1.0) / STEP).round() * STEP).clamp(base, 1.0);
    if (target - current).abs() + 1e-9 >= HYSTERESIS { target } else { current }
}

/// Gedämpfte Leistung, wie die Mischung auf 0,1 W gerundet. Faktor 1 lässt den Wert unberührt.
pub fn damp(power_w: f64, factor: f64) -> f64 {
    if factor >= 1.0 { power_w } else { dvhub_types::js::math_round(power_w * factor * 10.0) / 10.0 }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // Testfälle
mod tests {
    use super::*;

    fn at(day: &str, zone: &str, hour: i64) -> i64 {
        tz::local_wall_to_utc(tz::day_number(day).unwrap() * 86_400_000 + hour * HOUR_MS, zone)
    }
    fn near(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} statt {b}");
    }

    #[test]
    fn zaehlt_nur_acht_bis_sechzehn_uhr_ortszeit() {
        for zone in ["Europe/Berlin", "Europe/Helsinki", "Europe/Lisbon"] {
            // Rand: 7 und 17 Uhr zählen nicht, 8 und 16 Uhr schon.
            let codes: BTreeMap<i64, i64> =
                [(7, 45), (8, 45), (12, 3), (16, 48), (17, 45)].map(|(h, c)| (at("2026-12-10", zone, h), c)).into();
            let c = count_fog_hours(&codes, zone);
            assert_eq!(c.get("2026-12-10"), Some(&DayCount { known: 3, fog: 2 }), "{zone}");
            assert_eq!(c.len(), 1, "{zone}");
        }
    }

    #[test]
    fn zeitumstellung_hat_neun_stunden() {
        for day in ["2026-10-25", "2027-03-28"] {
            let from = tz::local_midnight(day, "Europe/Berlin").unwrap().0;
            let next = tz::local_midnight(&tz::add_days(day, 1).unwrap(), "Europe/Berlin").unwrap().0;
            assert_ne!(next - from, 86_400_000, "{day} ist ein Umstelltag");
            let codes: BTreeMap<i64, i64> = (0..(next - from) / HOUR_MS).map(|i| (from + i * HOUR_MS, 45)).collect();
            assert_eq!(count_fog_hours(&codes, "Europe/Berlin").get(day), Some(&DayCount { known: 9, fog: 9 }), "{day}");
        }
    }

    #[test]
    fn sonnenstand_nord_und_sued() {
        // Sonnenwende, 50° Nord: 90 − 50 − 23,44; gespiegelt 50° Süd im Juni.
        assert!((noon_height_deg(50.0, "2026-12-21").unwrap() - 16.56).abs() < 0.05);
        assert!((noon_height_deg(-50.0, "2026-06-21").unwrap() - 16.56).abs() < 0.05);
        assert!(noon_height_deg(-50.0, "2026-12-21").unwrap() > 63.0, "Sommer im Süden");
        assert!(noon_height_deg(0.0, "2026-12-21").unwrap() < 67.0, "Tropen: nie über 90°");
        assert_eq!(noon_height_deg(50.0, "quatsch"), None);
    }

    #[test]
    fn startwert_an_den_kanten() {
        for (h, want) in [(-5.0, 0.5), (22.0, 0.5), (27.5, 0.75), (33.0, 1.0), (60.0, 1.0)] {
            near(start_value(h), want);
        }
    }

    #[test]
    fn lernen_nimmt_hoechstens_acht_tage_aus_dreissig() {
        let l = |d: &str, q: f64| Learned { day: d.into(), q };
        near(learned_factor(0.5, "2026-12-20", &[]), 0.5);
        near(learned_factor(0.5, "2026-12-20", &[l("2026-12-19", 0.3)]), 1.8 / 4.0);
        // zu alt (31 Tage), der Tag selbst und die Zukunft zählen nicht
        near(learned_factor(0.5, "2026-12-20", &[l("2026-11-19", 1.0), l("2026-12-20", 1.0), l("2026-12-21", 1.0)]), 0.5);
        near(learned_factor(0.5, "2026-12-20", &[l("2026-11-20", 1.0)]), 2.5 / 4.0);
        let mut v: Vec<Learned> = (1..=10).map(|i| l(&format!("2026-12-{i:02}"), if i <= 2 { 1.0 } else { 0.2 })).collect();
        v.reverse();
        near(learned_factor(0.5, "2026-12-20", &v), (1.5 + 8.0 * 0.2) / 11.0);
    }

    #[test]
    fn quotient_ist_begrenzt() {
        assert_eq!(quotient(1.0, 0.0), None);
        near(quotient(1.0, 100.0).unwrap(), 0.15);
        near(quotient(30.0, 10.0).unwrap(), 1.0);
    }

    #[test]
    fn verhaeltnis_braucht_werte_und_nennenswerte_prognose() {
        let now = 100 * SLOT_MS + 60_000;
        let raw: BTreeMap<i64, f64> = (90..110).map(|i| (i * SLOT_MS, 1000.0)).collect();
        let act: BTreeMap<i64, f64> = (90..100).map(|i| (i * SLOT_MS, 700.0)).collect();
        let none = HashSet::new();
        near(recent_ratio(&raw, &act, &none, now, 1500.0).unwrap(), 0.7);
        assert_eq!(recent_ratio(&raw, &act, &none, now, 5001.0), None, "unter 20 % der Tagesspitze");
        let skip: HashSet<i64> = (94..98).map(|i| i * SLOT_MS).collect();
        assert_eq!(recent_ratio(&raw, &act, &skip, now, 1500.0), None, "nur zwei Werte übrig");
        assert_eq!(recent_ratio(&raw, &BTreeMap::new(), &none, now, 1500.0), None);
    }

    #[test]
    fn ruecknahme_nur_nach_oben_und_ohne_flattern() {
        near(effective_factor(0.5, 0.5, None), 0.5);
        near(effective_factor(0.5, 0.5, Some(0.1)), 0.5); // nie stärker dämpfen
        near(effective_factor(0.5, 0.5, Some(0.57)), 0.5); // zu kleine Änderung
        near(effective_factor(0.5, 0.5, Some(0.81)), 0.8);
        near(effective_factor(0.5, 0.8, Some(0.77)), 0.8);
        near(effective_factor(0.5, 0.8, Some(1.6)), 1.0);
        near(effective_factor(0.5, 0.8, Some(0.2)), 0.5); // Nebel kommt zurück
        near(effective_factor(0.5, 0.8, None), 0.8);
    }

    #[test]
    fn faktor_eins_laesst_den_wert_unberuehrt() {
        assert_eq!(damp(1234.567, 1.0).to_bits(), 1234.567_f64.to_bits());
        near(damp(1000.0, 0.55), 550.0);
    }
}

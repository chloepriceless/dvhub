//! Zeitvariable Festpreis-Tarife: Uhrzeit-Bänder `timeBands` (Octopus Heat, Go, HT/NT-Zweitarife). Rust-eigen, Node
//! kennt sie nicht (Abweichung A-P14-22).
//!
//! Ein Band `{id, label, start, end, priceCtKwh, days?, months?}` ersetzt im Modus `fixed` den Grundpreis
//! (`fixedGrossImportCtKwh`) durch `priceCtKwh` (brutto, Gesamtpreis). Regeln:
//! * `start`/`end` `HH:MM` im Viertelstunden-Raster (Ortszeit des Aufrufers wie bei den Modul-3-Fenstern), `end` darf `24:00` sein; `end < start` = über Mitternacht;
//!   `start == end` trifft nie (ganzer Tag = `00:00`–`24:00`).
//! * `days`: Liste 1 = Montag … 7 = Sonntag, `months`: Liste 1–12; fehlt = jeder Tag/Monat. Es zählt der Tag, an dem
//!   das Band **beginnt** (Freitag 22:00–02:00 gilt auch Samstag 01:00).
//! * Erstes passendes Band in Listenreihenfolge gewinnt; kein Treffer = Grundpreis.
//! * Ungültige Bänder (kein Objekt, Uhrzeit falsch, Preis leer/keine Zahl, leere oder falsche Tag-/Monatsliste) werden
//!   übersprungen, nicht der ganze Tarif.

use crate::js;
use crate::tz;
use crate::user_energy_pricing::parse_hhmm_config;
use serde_json::{Value, json};

/// Ein gültiges Band.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeBand {
    pub id: String,
    pub label: String,
    /// Minute des Tages (0–1439).
    pub start: i64,
    /// Minute des Tages (1–1440), `24:00` = 1440.
    pub end: i64,
    /// Preis brutto (ungerundet; gerundet wird je Aufrufpfad wie die Modul-3-Fenster).
    pub price_ct_kwh: f64,
    /// Bit `d` für ISO-Wochentag `d` (1–7); `None` = jeder Tag.
    pub days: Option<u8>,
    /// Bit `m` für Monat `m` (1–12); `None` = jeder Monat.
    pub months: Option<u16>,
}

/// Bandgrenzen liegen im Viertelstunden-Raster der Slots (Preis je Slot gilt ab Slotbeginn).
pub const SLOT_MINUTES: i64 = 15;

/// Bandpreis: JSON-Zahl oder nicht leere Zahl als Text; `false`, `true`, `[]`, Leerraum (nach JS 0 bzw. 1) gelten nicht.
pub fn band_price(v: Option<&Value>) -> Option<f64> {
    let n = match v? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) if !s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}').is_empty() => js::number(v),
        _ => return None,
    };
    n.is_finite().then_some(n)
}

/// `HH:MM` als Bandende: wie `parse_hhmm_config`, zusätzlich `24:00`.
pub fn parse_band_end(v: Option<&Value>) -> Option<i64> {
    if v.and_then(Value::as_str).map(|s| s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')) == Some("24:00") {
        return Some(1440);
    }
    parse_hhmm_config(v)
}

/// Liste ganzer Zahlen in `lo..=hi` als Bitmaske; fehlt/`null` = `Some(None)` (keine Einschränkung), ungültig = `None`.
fn parse_set(v: Option<&Value>, lo: u32, hi: u32) -> Option<Option<u16>> {
    match v {
        None | Some(Value::Null) => Some(None),
        Some(Value::Array(a)) if !a.is_empty() => {
            let mut mask = 0u16;
            for x in a {
                // Ganze Zahl, auch als 6.0 (wie der Sanitizer).
                let f = x.as_f64().filter(|f| f.fract() == 0.0 && *f >= lo as f64 && *f <= hi as f64)?;
                mask |= 1 << (f as u32);
            }
            Some(Some(mask))
        }
        _ => None,
    }
}

fn parse_band(index: usize, v: &Value) -> Option<TimeBand> {
    if !v.is_object() {
        return None;
    }
    let start = parse_hhmm_config(v.get("start"))?;
    let end = parse_band_end(v.get("end"))?;
    if start == end || start % SLOT_MINUTES != 0 || end % SLOT_MINUTES != 0 {
        return None;
    }
    let price = band_price(v.get("priceCtKwh"))?;
    let days = parse_set(v.get("days"), 1, 7)?.map(|m| m as u8);
    let months = parse_set(v.get("months"), 1, 12)?;
    let id = if js::truthy(v.get("id")) { js::to_js_string(v.get("id")) } else { format!("band-{}", index + 1) };
    let label = if js::truthy(v.get("label")) { js::to_js_string(v.get("label")) } else { id.clone() };
    Some(TimeBand { id, label, start, end, price_ct_kwh: price, days, months })
}

/// Gültige Bänder einer Liste (`timeBands`), Reihenfolge erhalten. Keine Liste = keine Bänder.
pub fn parse_time_bands(v: Option<&Value>) -> Vec<TimeBand> {
    v.and_then(Value::as_array).map_or_else(Vec::new, |a| a.iter().enumerate().filter_map(|(i, b)| parse_band(i, b)).collect())
}

/// ISO-Wochentag (1 = Montag) und Monat eines Ortsdatums `YYYY-MM-DD`.
fn weekday_month(date: &str) -> Option<(u32, u32)> {
    let (_, m, _) = tz::parse_date(date)?;
    let dn = tz::day_number(date)?;
    // 1970-01-01 war ein Donnerstag (4).
    Some(((dn + 3).rem_euclid(7) as u32 + 1, m))
}

impl TimeBand {
    /// Liegt `minute` (Ortszeit) im Uhrzeitfenster? `Some(false)` = ja, am selben Tag begonnen; `Some(true)` = ja,
    /// am Vortag begonnen (über Mitternacht); `None` = nein.
    fn window_hit(&self, minute: i64) -> Option<bool> {
        if self.start < self.end {
            (minute >= self.start && minute < self.end).then_some(false)
        } else if minute >= self.start {
            Some(false)
        } else {
            (minute < self.end).then_some(true)
        }
    }

    /// Trifft das Band den Zeitpunkt `ms` (UTC) mit Ortsminute `minute`?
    pub fn matches(&self, ms: i64, minute: i64, time_zone: &str) -> bool {
        let Some(prev_day) = self.window_hit(minute) else { return false };
        if self.days.is_none() && self.months.is_none() {
            return true;
        }
        let today = tz::local_date(ms, time_zone);
        let start_day = if prev_day { tz::add_days(&today, -1) } else { Some(today) };
        let Some((wd, month)) = start_day.as_deref().and_then(weekday_month) else { return false };
        self.days.is_none_or(|d| d & (1 << wd) != 0) && self.months.is_none_or(|m| m & (1 << month) != 0)
    }

    pub fn to_json(&self) -> Value {
        json!({ "id": self.id, "label": self.label, "start": self.start, "end": self.end, "priceCtKwh": js::jnum(self.price_ct_kwh) })
    }
}

/// Erstes passendes Band.
pub fn find_band<'a>(bands: &'a [TimeBand], ms: i64, minute: i64, time_zone: &str) -> Option<&'a TimeBand> {
    bands.iter().find(|b| b.matches(ms, minute, time_zone))
}

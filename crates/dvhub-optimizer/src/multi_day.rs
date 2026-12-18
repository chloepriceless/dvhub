//! Mehrtages-Blick des internen Planers (Node `services/optimizer/multi-day.js` @84694cce, D-31/D-32): Akku für
//! morgen halten, wenn morgen wenig PV kommt und der vermiedene Bezug mehr bringt als die Einspeisung heute.
//!
//! „Morgen“ = nächster Kalendertag in der Anlagen-Zeitzone (Umstellungstage 23 bzw. 25 h).

use crate::forecast_normalizer::Slot;
use crate::jsv::num;
use dvhub_types::zones;
use serde_json::{Value, json};

/// Ergebnis von [`assess_multi_day_hold`].
#[derive(Clone, Debug, PartialEq)]
pub struct MultiDay {
    pub hold_battery: bool,
    pub reason: &'static str,
    pub tomorrow_pv_kwh: f64,
    pub tomorrow_deficit_kwh: f64,
}

impl MultiDay {
    pub fn to_json(&self) -> Value {
        json!({
            "holdBattery": self.hold_battery, "reason": self.reason,
            "tomorrowPvKwh": num(self.tomorrow_pv_kwh), "tomorrowDeficitKwh": num(self.tomorrow_deficit_kwh),
        })
    }
}

/// Lokale Mitternacht (UTC-ms) des Tages `day_offset` Tage nach dem lokalen Tag von `now_ms` (Node `localMidnightMs`).
pub fn local_midnight_ms(now_ms: f64, tz: &str, day_offset: i64) -> f64 {
    let date = zones::local_date(now_ms as i64, tz);
    let Some(day) = zones::day_number(&date) else { return f64::NAN };
    let wall = (day + day_offset) * 86_400_000;
    // Abstand zweimal bestimmen: an Umstellungstagen kurz vor bzw. nach Mitternacht verschieden.
    let first = wall - zones::offset_ms(wall, tz);
    (wall - zones::offset_ms(first, tz)) as f64
}

fn energy_wh(slots: &[&Slot]) -> f64 {
    slots.iter().fold(0.0, |a, s| a + s.power() * ((s.end_ts - s.ts) / 3_600_000.0))
}

/// `assessMultiDayHold(pvSlots, loadSlots, capacityWh, feedInCtKwh, importCtKwh, roundTripEfficiency,
/// {timeZone, nowMs})`.
#[allow(clippy::too_many_arguments)]
pub fn assess_multi_day_hold(
    pv: &[Slot],
    load: &[Slot],
    capacity_wh: f64,
    feed_in_ct_kwh: f64,
    import_ct_kwh: f64,
    round_trip_efficiency: f64,
    time_zone: &str,
    now_ms: f64,
) -> MultiDay {
    let start = local_midnight_ms(now_ms, time_zone, 1);
    let end = local_midnight_ms(now_ms, time_zone, 2);
    let tomorrow_pv: Vec<&Slot> = pv.iter().filter(|s| s.ts >= start && s.ts < end).collect();
    if tomorrow_pv.is_empty() {
        return MultiDay { hold_battery: false, reason: "no_tomorrow_data", tomorrow_pv_kwh: 0.0, tomorrow_deficit_kwh: 0.0 };
    }
    let conf: f64 = tomorrow_pv.iter().fold(0.0, |a, s| a + s.confidence.unwrap_or(f64::NAN)) / tomorrow_pv.len() as f64;
    let pv_kwh = energy_wh(&tomorrow_pv) / 1000.0;
    if conf < 0.5 {
        return MultiDay { hold_battery: false, reason: "confidence_too_low", tomorrow_pv_kwh: pv_kwh, tomorrow_deficit_kwh: 0.0 };
    }
    let tomorrow_load: Vec<&Slot> = load.iter().filter(|s| s.ts >= start && s.ts < end).collect();
    let load_kwh = energy_wh(&tomorrow_load) / 1000.0;
    let cap_kwh = capacity_wh / 1000.0;
    // `!(pv < 0,3 · Kapazität)` – NaN zählt wie in Node als „genug PV“.
    if pv_kwh.partial_cmp(&(cap_kwh * 0.3)) != Some(std::cmp::Ordering::Less) {
        return MultiDay { hold_battery: false, reason: "tomorrow_has_pv", tomorrow_pv_kwh: pv_kwh, tomorrow_deficit_kwh: 0.0 };
    }
    let deficit = crate::jsv::max(0.0, load_kwh - pv_kwh);
    let p_need = crate::jsv::min(1.0, deficit / cap_kwh);
    let avoided = import_ct_kwh * round_trip_efficiency * p_need;
    let hold = avoided > feed_in_ct_kwh;
    MultiDay {
        hold_battery: hold,
        reason: if hold { "tomorrow_low_pv_hold" } else { "feed_in_more_profitable" },
        tomorrow_pv_kwh: pv_kwh,
        tomorrow_deficit_kwh: deficit,
    }
}

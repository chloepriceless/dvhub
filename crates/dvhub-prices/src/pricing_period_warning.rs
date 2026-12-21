//! Hinweis „Preis-Zeitraum endet bald“ (Node `services/pricing-period-warning.js` @84694cce).
//!
//! Endet der heute gültige Strompreis-Zeitraum in höchstens [`LEAD_DAYS`] Tagen und beginnt am Folgetag kein anderer,
//! rechnet DVhub danach still mit dem Grundtarif. Der Hinweis erscheint als Systemwarnung `pricing_period_ending`.

use crate::js::{self, num_to_string, round_plain};
use crate::tz;
use serde_json::Value;

pub const LEAD_DAYS: f64 = 14.0;
/// Kennung der Systemwarnung.
pub const WARNING_ID: &str = "pricing_period_ending";

fn de(date: &str) -> String {
    format!("{}.{}.{}", &date[8..10], &date[5..7], &date[0..4])
}

fn ct(v: f64) -> String {
    num_to_string(round_plain(v, 2)).replacen('.', ",", 1)
}

fn base_tariff_text(pricing: &Value) -> String {
    match pricing.get("mode").and_then(Value::as_str) {
        Some("dynamic") => "dynamisch".into(),
        Some("provider") => "vom Stromanbieter".into(),
        _ => {
            let v = js::number(pricing.get("fixedGrossImportCtKwh"));
            // Zeitvariable Bänder im Standard-Tarif (A-P14-22): der Festpreis gilt nur außerhalb der Zonen.
            if !crate::time_bands::parse_time_bands(pricing.get("timeBands")).is_empty() {
                return if v.is_finite() { format!("zeitvariabel, außerhalb der Zonen {} ct/kWh", ct(v)) } else { "zeitvariabel".into() };
            }
            if v.is_finite() { format!("fest {} ct/kWh", ct(v)) } else { "fest".into() }
        }
    }
}

fn is_date(v: Option<&Value>) -> Option<&str> {
    let s = v?.as_str()?;
    (s.len() == 10 && s.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() })).then_some(s)
}

/// Kalendertage zwischen zwei Daten (`Date.parse(…T00:00:00Z)`; ungültig → NaN wie JS).
fn days_between(a: &str, b: &str) -> f64 {
    match (js::date_parse(&format!("{a}T00:00:00Z")), js::date_parse(&format!("{b}T00:00:00Z"))) {
        (Some(x), Some(y)) => dvhub_types::js::math_round((y - x) as f64 / 86_400_000.0),
        _ => f64::NAN,
    }
}

struct Period<'a> {
    idx: usize,
    start: &'a str,
    end: &'a str,
    label: Option<&'a Value>,
}

impl Period<'_> {
    fn label_text(&self) -> Option<String> {
        self.label.filter(|l| js::truthy(Some(l))).map(|l| js::to_js_string(Some(l)))
    }
}

/// `pricingPeriodEndWarning(pricing, nowMs, {timeZone, leadDays})` → Hinweistext oder `None`.
pub fn pricing_period_end_warning(pricing: &Value, now_ms: i64, time_zone: Option<&str>, lead_days: Option<f64>) -> Option<String> {
    let time_zone = time_zone.filter(|z| !z.is_empty()).unwrap_or(tz::BERLIN);
    let lead = lead_days.filter(|d| d.is_finite()).unwrap_or(LEAD_DAYS);
    let periods: Vec<Period<'_>> = pricing
        .get("periods")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .enumerate()
                .filter_map(|(idx, p)| {
                    let (start, end) = (is_date(p.get("startDate"))?, is_date(p.get("endDate"))?);
                    (start <= end).then_some(Period { idx, start, end, label: p.get("label") })
                })
                .collect()
        })
        .unwrap_or_default();
    let today = tz::local_date(now_ms, time_zone);
    let active = periods.iter().find(|p| p.start <= today.as_str() && p.end >= today.as_str())?;
    let days = days_between(&today, active.end);
    // NaN > lead ist false → weiter wie JS
    if days > lead {
        return None;
    }
    let following = tz::add_days(active.end, 1)?;
    if periods.iter().any(|p| p.idx != active.idx && p.start <= following.as_str() && p.end >= following.as_str()) {
        return None;
    }
    let subject = match active.label_text() {
        Some(l) => format!("Strompreis-Zeitraum „{l}“"),
        None => "Dein Strompreis-Zeitraum".into(),
    };
    // sort((a, b) => a.startDate < b.startDate ? -1 : 1)[0] = kleinstes startDate (bei Gleichstand der erste
    // nach V8-Sortierung; für gleiche Starts ist das Ergebnis textgleich bis aufs Label – stabil wie V8: der erste).
    let later = periods.iter().filter(|p| p.start > following.as_str()).min_by(|a, b| a.start.cmp(b.start));
    let until = match later {
        Some(l) => {
            let who = match l.label_text() {
                Some(t) => format!("von „{t}“"),
                None => "des nächsten Zeitraums".into(),
            };
            format!(" bis zum Beginn {who} am {}", de(l.start))
        }
        None => String::new(),
    };
    Some(format!(
        "{subject} endet am {}. Danach gilt{until} der Grundtarif ({}). Bitte unter Einstellungen → Strompreis einen neuen Zeitraum ab {} anlegen (z. B. mit neuen Netzentgelten und Umlagen).",
        de(active.end),
        base_tariff_text(pricing),
        de(&following)
    ))
}

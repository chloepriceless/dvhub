//! `eeg-extension.js` @84694cce – §51a EEG 2023 Förderzeitraum-Verlängerung (Volllastviertelstunden).

use dvhub_types::js::math_round;
use serde_json::{Value, json};

/// §51a Abs. 2 Satz 3 EEG 2023 – Volllastviertelstunden je Monat (Jan..Dez).
pub const VLVS_MONTH_TABLE: [f64; 12] = [87.0, 189.0, 340.0, 442.0, 490.0, 508.0, 498.0, 453.0, 371.0, 231.0, 118.0, 73.0];
const VLVS_YEAR_TOTAL: f64 = 3800.0;
const MONTHS_DE: [&str; 12] =
    ["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember"];

fn round2(v: f64) -> f64 {
    math_round(v * 100.0) / 100.0
}

/// `vollastViertelstunden(negQuarterCount)`.
pub fn vollast_viertelstunden(n: f64) -> f64 {
    if !n.is_finite() || n <= 0.0 { 0.0 } else { (n * 0.5).ceil() }
}

/// `legacyExtensionDays(negQuarterCount)`.
pub fn legacy_extension_days(n: f64) -> f64 {
    if !n.is_finite() || n <= 0.0 { 0.0 } else { (n / 96.0).ceil() }
}

/// `extensionFromVollast(vlvs)` → `{fullMonths, accruedMonths, legalMonths, lastMonthName}`.
pub fn extension_from_vollast(vlvs: f64) -> Value {
    let out = |full: f64, accrued: f64, legal: f64, name: Option<&str>| json!({ "fullMonths": crate::jsv::jn(full), "accruedMonths": crate::jsv::jn(accrued), "legalMonths": crate::jsv::jn(legal), "lastMonthName": name });
    let mut remaining = vlvs;
    if !remaining.is_finite() || remaining <= 0.0 {
        return out(0.0, 0.0, 0.0, None);
    }
    let mut full = 0.0;
    if remaining > VLVS_YEAR_TOTAL {
        let years = ((remaining - 1.0) / VLVS_YEAR_TOTAL).floor();
        full += years * 12.0;
        remaining -= years * VLVS_YEAR_TOTAL;
    }
    let mut idx = 0usize;
    while remaining > 0.0 && idx < 12 {
        let cap = VLVS_MONTH_TABLE[idx];
        if remaining >= cap {
            remaining -= cap;
            full += 1.0;
            idx += 1;
            if remaining == 0.0 {
                return out(full, round2(full), full, Some(MONTHS_DE[(idx + 11) % 12]));
            }
        } else {
            let fraction = remaining / cap;
            return out(full, round2(full + fraction), full + 1.0, Some(MONTHS_DE[idx % 12]));
        }
    }
    out(full, round2(full), full, Some(MONTHS_DE[11]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verlaengerung_wie_node() {
        assert_eq!(vollast_viertelstunden(3.0), 2.0);
        assert_eq!(extension_from_vollast(87.0)["lastMonthName"], "Januar");
        assert_eq!(extension_from_vollast(100.0)["accruedMonths"], json!(1.07));
        assert_eq!(extension_from_vollast(100.0)["legalMonths"], json!(2));
        assert_eq!(extension_from_vollast(0.0)["lastMonthName"], Value::Null);
    }
}

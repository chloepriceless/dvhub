//! `services/license/kwp-tier.js` @84694cce: für die Lizenzstufe zählt nur die Zahl vor dem Komma (Christin
//! 29.11.2026) – 24,2 und 24,99 kWp passen in eine 24-kWp-Lizenz, 25 kWp nicht.

/// Node `cleanKwp(kwp)`: binäre Reste vom Addieren weg (0.2 + 20.9 + 3.9 → 25).
pub fn clean_kwp(kwp: f64) -> f64 {
    dvhub_config::pv_plants::clean_kwp(kwp)
}

/// Node `fitsLicensedKwp(systemKwp, maxKwp)`: `Math.floor(cleanKwp(systemKwp)) <= maxKwp`.
pub fn fits_licensed_kwp(system_kwp: f64, max_kwp: f64) -> bool {
    clean_kwp(system_kwp).floor() <= max_kwp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nur_volle_kwp_zaehlen() {
        assert!(fits_licensed_kwp(24.2, 24.0));
        assert!(fits_licensed_kwp(24.99, 24.0));
        assert!(!fits_licensed_kwp(25.0, 24.0));
        // 0.2 + 20.9 + 3.9 = 24.999999999999996 → 25 (zu groß), wie Node
        assert!(!fits_licensed_kwp(0.2 + 20.9 + 3.9, 24.0));
        assert!(!fits_licensed_kwp(f64::NAN, 24.0));
    }
}

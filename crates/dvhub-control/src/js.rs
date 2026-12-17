//! Kleine JS-Zahlensemantik, die die Ports brauchen (ergänzt `dvhub_types::js`).

/// `Math.max(a, b)`: NaN gewinnt, +0 > −0.
pub fn max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_negative() { b } else { a }
    } else if a > b {
        a
    } else {
        b
    }
}

/// `Math.min(a, b)`: NaN gewinnt, −0 < +0.
pub fn min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_negative() { a } else { b }
    } else if a < b {
        a
    } else {
        b
    }
}

/// `x || 0` für eine Zahl: NaN und ±0 → 0 (eine Quelle: [`dvhub_types::js::or_zero`]).
pub use dvhub_types::js::or_zero;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wie_js() {
        assert!(max(f64::NAN, 1.0).is_nan() && min(1.0, f64::NAN).is_nan());
        assert_eq!(max(-0.0, 0.0).to_bits(), 0.0f64.to_bits());
        assert_eq!(min(0.0, -0.0).to_bits(), (-0.0f64).to_bits());
        assert_eq!(or_zero(f64::NAN), 0.0);
        assert_eq!(or_zero(-0.0).to_bits(), 0.0f64.to_bits());
    }
}

//! Nachbau der JavaScript-Zahlensemantik, die in Node-DVhub Steuerwerte prägt.
//!
//! `Number(x.toFixed(d))` rundet in JS auf dem **exakten** Binärwert: es gewinnt das `n` mit
//! kleinstem Abstand `|n/10^d − x|`, bei Gleichstand das größere `n` (ECMA-262
//! Number.prototype.toFixed). Für negative `x` arbeitet JS auf `−x` und setzt das Vorzeichen
//! davor – also „halb weg von null“. Rusts `format!("{:.3}")` rundet bei exaktem Gleichstand
//! dagegen zur geraden Ziffer. Darum hier exakt über die volle Dezimalentwicklung.

/// `Math.sign(x)`: 0 und −0 bleiben, NaN bleibt NaN.
pub fn math_sign(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        x
    }
}

/// `Number(x) || 0` ohne Null-Vereinheitlichung: nur NaN wird 0, `-0` bleibt `-0`.
pub fn nan_to_zero(x: f64) -> f64 {
    if x.is_nan() { 0.0 } else { x }
}

/// `x || 0` für eine Zahl: NaN und ±0 → +0.
pub fn or_zero(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 { 0.0 } else { x }
}

/// `x.toFixed(digits)` wie in JS (für |x| < 1e21, sonst `x.to_string()` wie JS).
pub fn to_fixed(x: f64, digits: usize) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if x.abs() >= 1e21 {
        return format!("{x}");
    }
    let neg = x < 0.0;
    let a = x.abs();
    // Exakte Dezimalentwicklung: jeder endliche f64 hat höchstens 1074 Nachkommastellen.
    let exact = format!("{a:.1100}");
    let (int_part, frac_part) = exact.split_once('.').unwrap_or((exact.as_str(), ""));
    let mut digits_vec: Vec<u8> = int_part.bytes().chain(frac_part.bytes().take(digits)).map(|b| b - b'0').collect();
    // Rest hinter der Rundungsstelle: >= 5 bedeutet aufrunden (Gleichstand → größeres n).
    let rest = &frac_part[digits.min(frac_part.len())..];
    let round_up = rest.as_bytes().first().is_some_and(|&d| d >= b'5');
    if round_up {
        let mut i = digits_vec.len();
        loop {
            if i == 0 {
                digits_vec.insert(0, 1);
                break;
            }
            i -= 1;
            if digits_vec[i] == 9 {
                digits_vec[i] = 0;
            } else {
                digits_vec[i] += 1;
                break;
            }
        }
    }
    let int_len = digits_vec.len() - digits;
    let mut s = String::with_capacity(digits_vec.len() + 2);
    // JS: (-0.0001).toFixed(3) == "-0.000"; Number("-0.000") == -0 → kommt als -0.0 zurück.
    if neg {
        s.push('-');
    }
    for d in &digits_vec[..int_len] {
        s.push(char::from(b'0' + d));
    }
    if digits > 0 {
        s.push('.');
        for d in &digits_vec[int_len..] {
            s.push(char::from(b'0' + d));
        }
    }
    s
}

/// `Number(x.toFixed(digits))`.
pub fn round_fixed(x: f64, digits: usize) -> f64 {
    to_fixed(x, digits).parse::<f64>().unwrap_or(f64::NAN)
}

/// `Math.round(x)` in JS: rundet .5 Richtung +∞ (auch bei negativen Zahlen: -2.5 → -2).
pub fn math_round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let f = x.floor();
    let r = if x - f >= 0.5 { f + 1.0 } else { f };
    // ECMA-262: Ergebnis 0 bei x < 0 (oder x = −0) ist −0 (z. B. Math.round(-0.4) → -0).
    if r == 0.0 && (x < 0.0 || x.is_sign_negative()) { -0.0 } else { r }
}

/// `s16(v)` aus `server-utils.js`: Registerwort als vorzeichenbehaftete 16-Bit-Zahl.
pub fn s16(v: u16) -> i32 {
    i32::from(v as i16)
}

/// `u16(v)`: in 16 Bit falten (JS `v & 0xffff` für ganze Zahlen).
pub fn u16_wrap(v: i64) -> u16 {
    (v & 0xffff) as u16
}

/// `u16(v)` aus `server-utils.js` exakt: `Math.trunc(Number(v) || 0)`, negativ + 0x10000, `& 0xffff`
/// (ToInt32 rechnet modulo 2^32 auf dem exakten Wert – auch für sehr große Zahlen).
pub fn js_u16(v: f64) -> u16 {
    if !v.is_finite() {
        return 0;
    }
    v.trunc().rem_euclid(65536.0) as u16
}

/// Unter gleich kurzen, eindeutig zurückführenden Ziffernfolgen die, deren Wert `x` am nächsten liegt (bei genauer
/// Mitte die gerade; ECMAScript 6.1.6.1.20 Schritt 5). Rusts `{:e}` ist kürzest, aber nicht immer nächstliegend.
fn closest_digits(x: f64, digits: &str, n: i32) -> String {
    let mut best = digits.to_string();
    let Some(last) = digits.bytes().last().map(|b| b - b'0') else { return best };
    let head = &digits[..digits.len() - 1];
    let value = |d: &str| format!("0.{d}e{n}").parse::<f64>().ok();
    for alt in [last.checked_sub(1).filter(|v| *v > 0 || !head.is_empty()), Some(last + 1).filter(|v| *v <= 9)].into_iter().flatten() {
        let cand = format!("{head}{alt}");
        if value(&cand) != Some(x) {
            continue;
        }
        // Mitte zwischen den beiden Kandidaten: kleinere Ziffernfolge + „5“; mit der exakten Entwicklung von x vergleichen.
        let (lo, hi) = if alt < last { (cand.clone(), best.clone()) } else { (best.clone(), cand.clone()) };
        let mid = format!("{lo}5");
        let exact = format!("{x:.800e}");
        let (m, e) = exact.split_once('e').unwrap_or((exact.as_str(), "0"));
        if e.parse::<i32>().ok().map(|e| e + 1) != Some(n) {
            continue; // anderer Größenbereich (Übertrag) – beim kürzesten bleiben
        }
        let xd: String = m.chars().filter(char::is_ascii_digit).collect();
        let midp = format!("{mid:0<width$}", width = xd.len());
        best = match xd.cmp(&midp) {
            std::cmp::Ordering::Greater => hi,
            std::cmp::Ordering::Less => lo,
            std::cmp::Ordering::Equal => {
                if (lo.bytes().last().unwrap_or(b'0') - b'0').is_multiple_of(2) {
                    lo
                } else {
                    hi
                }
            }
        };
    }
    best
}

/// ECMAScript `Number::toString(x)` (6.1.6.1.20, Basis 10) – **eine Quelle** für alle Crates:
/// kürzeste eindeutige Ziffern (Rusts `{:e}`), bei zwei gleich kurzen die nächstliegende, bei genauer Mitte die gerade
/// wie V8 (`f64::from(1.770_088_2_f32)` → `1.7700881958007812`). `NaN`, `Infinity`, `-Infinity` als Text wie
/// `String(x)`; `JSON.stringify` (null) macht `dvhub_core::http::js_number` daraus.
pub fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if x == 0.0 {
        return "0".into();
    }
    if x < 0.0 {
        return format!("-{}", number_to_string(-x));
    }
    let e = format!("{x:e}");
    let (mant, exp) = e.split_once('e').unwrap_or((e.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
    let mut digits: String = format!("{int}{frac}");
    // Wert = 0.digits × 10^n
    let mut n = int.len() as i32 + exp;
    let lead = digits.len() - digits.trim_start_matches('0').len();
    digits.drain(..lead);
    n -= lead as i32;
    let digits = closest_digits(x, digits.trim_end_matches('0'), n);
    let digits = digits.as_str();
    let k = digits.len() as i32;
    if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let sign = if e < 0 { '-' } else { '+' };
        if k == 1 { format!("{digits}e{sign}{}", e.abs()) } else { format!("{}.{}e{sign}{}", &digits[..1], &digits[1..], e.abs()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vorzeichen_randwerte() {
        assert_eq!(math_sign(5.0), 1.0);
        assert_eq!(math_sign(-0.5), -1.0);
        assert_eq!(math_sign(0.0).to_bits(), 0.0f64.to_bits());
        assert_eq!(math_sign(-0.0).to_bits(), (-0.0f64).to_bits());
        assert!(math_sign(f64::NAN).is_nan());
        assert_eq!(math_sign(f64::NEG_INFINITY), -1.0);
        assert_eq!(math_sign(1e308), 1.0);
    }

    #[test]
    fn null_zu_null_randwerte() {
        assert_eq!(nan_to_zero(f64::NAN), 0.0);
        assert_eq!(nan_to_zero(-0.0).to_bits(), (-0.0f64).to_bits(), "-0 bleibt");
        assert_eq!(nan_to_zero(0.5), 0.5);
        assert_eq!(nan_to_zero(-0.5), -0.5);
        assert_eq!(nan_to_zero(f64::NEG_INFINITY), f64::NEG_INFINITY);
        assert_eq!(nan_to_zero(1e308), 1e308);
        assert_eq!(or_zero(f64::NAN).to_bits(), 0.0f64.to_bits());
        assert_eq!(or_zero(-0.0).to_bits(), 0.0f64.to_bits(), "-0 wird +0");
        assert_eq!(or_zero(0.5), 0.5);
        assert_eq!(or_zero(-0.5), -0.5);
        assert_eq!(or_zero(f64::INFINITY), f64::INFINITY);
    }

    #[test]
    fn to_fixed_wie_js() {
        // Werte mit `node -e 'console.log(x.toFixed(3))'` gegengeprüft (Node 26).
        assert_eq!(to_fixed(0.0625, 3), "0.063"); // exakter Gleichstand → größeres n
        assert_eq!(to_fixed(-0.0625, 3), "-0.063");
        assert_eq!(to_fixed(1.0005, 3), "1.000"); // Binärwert liegt knapp unter 1.0005
        assert_eq!(to_fixed(10.5, 3), "10.500");
        assert_eq!(to_fixed(0.1 * 3.0, 3), "0.300");
        assert_eq!(to_fixed(999.9995, 3), "1000.000");
        assert_eq!(to_fixed(-0.0001, 3), "-0.000");
        assert_eq!(to_fixed(123.0, 0), "123");
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(-2.5, 0), "-3");
    }

    #[test]
    fn round_fixed_und_negative_null() {
        assert_eq!(round_fixed(105.0 * 0.1, 3), 10.5);
        let z = round_fixed(-0.0001, 3);
        assert!(z == 0.0 && z.is_sign_negative());
    }

    #[test]
    fn math_round_wie_js() {
        assert_eq!(math_round(2.5), 3.0);
        assert_eq!(math_round(-2.5), -2.0);
        assert_eq!(math_round(-2.6), -3.0);
        // node -e 'console.log(Object.is(Math.round(-0.4), -0), Object.is(Math.round(-0.5), -0), Object.is(Math.round(0.4), 0))'
        for x in [-0.4, -0.5, -0.1, -0.0] {
            let r = math_round(x);
            assert!(r == 0.0 && r.is_sign_negative(), "{x} → {r} muss −0 sein");
        }
        assert!(math_round(0.4).is_sign_positive());
    }

    #[test]
    fn s16_faltung() {
        assert_eq!(s16(0xffff), -1);
        assert_eq!(s16(0x8000), -32768);
        assert_eq!(s16(0x7fff), 32767);
        assert_eq!(u16_wrap(-1), 0xffff);
        // node -e 'const u16=v=>{let x=Math.trunc(Number(v)||0);if(x<0)x+=0x10000;return x&0xffff}'
        assert_eq!(js_u16(-1.0), 0xffff);
        assert_eq!(js_u16(-0.0), 0);
        assert_eq!(js_u16(1e30), 0);
        assert_eq!(js_u16(-1e30), 0);
        assert_eq!(js_u16(70000.7), 4464);
        assert_eq!(js_u16(f64::NAN), 0);
        assert_eq!(js_u16(f64::INFINITY), 0);
    }

    /// Genaue Mitte → gerade Ziffer wie V8; Grenzfälle der Schreibweisen.
    #[test]
    fn number_to_string_wie_v8() {
        assert_eq!(number_to_string(f64::from(1.770_088_2_f32)), "1.7700881958007812");
        for (x, want) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-1.5, "-1.5"),
            (0.1, "0.1"),
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (123_456_789_012_345_680_000.0, "123456789012345680000"),
            (0.000_001, "0.000001"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
            (5e-324, "5e-324"),
            (f64::MAX, "1.7976931348623157e+308"),
        ] {
            assert_eq!(number_to_string(x), want, "{x:e}");
        }
    }
}

//! `services/inverter/actuators/battery-words.js` @84694cce – 32-bit-Werte in zwei Registern.

use crate::js::{JsError, JsResult, math_round};

/// Wortreihenfolge eines 32-bit-Werts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WordOrder {
    Be,
    Le,
}

impl WordOrder {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Be => "be",
            Self::Le => "le",
        }
    }
    /// `order === 'le'` (alles andere gilt als `be`).
    pub fn parse(s: Option<&str>) -> Self {
        if s == Some("le") { Self::Le } else { Self::Be }
    }
}

/// `detectWordOrder(regs, decode, plausible)`: genau eine Lesart plausibel, sonst `None`.
pub fn detect_word_order(
    regs: &[u16],
    decode: impl Fn(&[u16], WordOrder) -> Option<f64>,
    plausible: impl Fn(f64) -> bool,
) -> Option<WordOrder> {
    if regs.len() < 2 {
        return None;
    }
    let ok = |o| decode(regs, o).is_some_and(|v| v.is_finite() && plausible(v));
    let be = ok(WordOrder::Be);
    let le = ok(WordOrder::Le);
    if be == le {
        return None;
    }
    Some(if be { WordOrder::Be } else { WordOrder::Le })
}

/// `decode32(regs, order, signed)`.
pub fn decode32(regs: &[u16], order: WordOrder, signed: bool) -> Option<f64> {
    if regs.len() < 2 {
        return None;
    }
    let (hi, lo) = if order == WordOrder::Le { (regs[1], regs[0]) } else { (regs[0], regs[1]) };
    let mut v = f64::from(hi) * 65536.0 + f64::from(lo);
    if signed && v > 2_147_483_647.0 {
        v -= 4_294_967_296.0;
    }
    Some(v)
}

/// `encode32(value, order)`.
pub fn encode32(value: f64, order: WordOrder) -> JsResult<[u16; 2]> {
    let n = math_round(value);
    if !n.is_finite() {
        return Err(JsError::new("invalid 32-bit write value"));
    }
    let u = if n < 0.0 { n + 4_294_967_296.0 } else { n };
    if !(0.0..=4_294_967_295.0).contains(&u) {
        return Err(JsError::new(format!("32-bit write value out of range: {}", crate::js::number_to_string(value))));
    }
    let u = u as u64;
    let words = [((u / 0x10000) & 0xffff) as u16, (u & 0xffff) as u16];
    Ok(if order == WordOrder::Le { [words[1], words[0]] } else { words })
}

/// `encodeSunspecFloat32(value, wordOrder)` (sunspec.js): IEEE-754 Float32 in zwei Registern.
pub fn encode_float32(value: f64, order: WordOrder) -> JsResult<[u16; 2]> {
    if !value.is_finite() {
        return Err(JsError::new("invalid float32 write value"));
    }
    let bits = (value as f32).to_bits();
    let words = [(bits >> 16) as u16, (bits & 0xffff) as u16];
    Ok(if order == WordOrder::Le { [words[1], words[0]] } else { words })
}

/// `decodeSunspecFloat32(regs, wordOrder)`: nicht endlich → `None`.
pub fn decode_float32(regs: &[u16], order: WordOrder) -> Option<f64> {
    if regs.len() < 2 {
        return None;
    }
    let (hi, lo) = if order == WordOrder::Le { (regs[1], regs[0]) } else { (regs[0], regs[1]) };
    let v = f64::from(f32::from_bits((u32::from(hi) << 16) | u32::from(lo)));
    v.is_finite().then_some(v)
}

/// JS `ToInt32` (`x | 0`).
pub fn to_int32(x: f64) -> i32 {
    if !x.is_finite() {
        return 0;
    }
    (x.trunc().rem_euclid(4_294_967_296.0) as u64 as u32) as i32
}

/// `s32Words(v)` (battery-actuators.js): `Math.trunc(Number(v)) | 0` → [hi, lo].
pub fn s32_words(v: f64) -> [u16; 2] {
    let u = to_int32(v) as u32;
    [(u >> 16) as u16, (u & 0xffff) as u16]
}

/// `wordS16(w)`.
pub fn word_s16(w: u16) -> f64 {
    f64::from(w as i16)
}

/// `wordsS32([hi, lo])`.
pub fn words_s32(hi: u16, lo: u16) -> f64 {
    f64::from(((u32::from(hi) << 16) | u32::from(lo)) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zweiunddreissig_bit_beide_reihenfolgen() {
        assert_eq!(encode32(70000.0, WordOrder::Be).ok(), Some([1, 4464]));
        assert_eq!(encode32(70000.0, WordOrder::Le).ok(), Some([4464, 1]));
        assert_eq!(encode32(-1.0, WordOrder::Be).ok(), Some([0xffff, 0xffff]));
        assert_eq!(decode32(&[0xffff, 0xffff], WordOrder::Be, true), Some(-1.0));
        assert_eq!(decode32(&[4464, 1], WordOrder::Le, false), Some(70000.0));
        assert!(encode32(5e9, WordOrder::Be).is_err());
        assert!(encode32(f64::NAN, WordOrder::Be).is_err());
        assert_eq!(s32_words(-2.7), [0xffff, 0xfffe]);
        assert_eq!(words_s32(0xffff, 0xfffe), -2.0);
        assert_eq!(to_int32(4_294_967_297.0), 1);
    }

    #[test]
    fn wortreihenfolge_nur_wenn_eindeutig() {
        let dec = |r: &[u16], o| decode32(r, o, false);
        assert_eq!(detect_word_order(&[0, 5000], dec, |v| v > 0.0 && v <= 100_000.0), Some(WordOrder::Be));
        assert_eq!(detect_word_order(&[5000, 0], dec, |v| v > 0.0 && v <= 100_000.0), Some(WordOrder::Le));
        assert_eq!(detect_word_order(&[0, 0], dec, |v| v > 0.0), None);
    }

    #[test]
    fn float32_wie_sunspec() {
        assert_eq!(encode_float32(1.5, WordOrder::Be).ok(), Some([0x3fc0, 0]));
        assert_eq!(decode_float32(&[0, 0x3fc0], WordOrder::Le), Some(1.5));
        assert_eq!(decode_float32(&[0x7fc0, 0], WordOrder::Be), None);
    }
}

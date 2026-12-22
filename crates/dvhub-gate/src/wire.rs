//! Ingenieurwert → Registerwörter, bitgleich zu `toRawForWrite` (schedule-eval.js:271ff).

use dvhub_config::profile::WriteConf;
use dvhub_types::js::math_round;

/// Punkte, die eine **obere** Grenze setzen: abwärts runden (`UPPER_LIMIT_POINTS`).
pub const UPPER_LIMIT_POINTS: [&str; 1] = ["dvFeedInLimitW"];

#[derive(Debug, Clone, PartialEq)]
pub struct Encoded {
    pub words: Vec<u16>,
    pub scaled: f64,
}

/// `normWriteType`: Vorgabe nach `signed`, Aliasse `signed|s16` / `unsigned|u16`.
pub fn norm_write_type(conf: &WriteConf) -> String {
    let raw = conf.write_type.clone().unwrap_or_else(|| if conf.signed { "int16".into() } else { "uint16".into() }).to_ascii_lowercase();
    match raw.as_str() {
        "signed" | "s16" => "int16".into(),
        "unsigned" | "u16" => "uint16".into(),
        _ => raw,
    }
}

fn word_order_le(conf: &WriteConf) -> bool {
    matches!(conf.word_order.as_deref().unwrap_or("be").to_ascii_lowercase().as_str(), "le" | "little" | "swapped" | "swap")
}

/// `toRawForWrite(value, conf)`; `floor` = `roundMode: 'floor'` (bei `UPPER_LIMIT_POINTS` gesetzt).
pub fn to_raw_for_write(value: f64, conf: &WriteConf, floor: bool) -> Result<Encoded, String> {
    let scale = conf.scale.unwrap_or(1.0);
    let offset = conf.offset.unwrap_or(0.0);
    if !scale.is_finite() || scale == 0.0 {
        return Err("invalid write scale".into());
    }
    if !value.is_finite() {
        return Err("invalid write value".into());
    }
    // rawSentinelMap: Modus-Wert → gleichwertiger Rohwert (2704: −1 → 32767), unskaliert.
    if let Some(m) = &conf.raw_sentinel_map
        && let Some(raw) = m.get(&js_key(value))
    {
        let mut c = conf.clone();
        c.scale = Some(1.0);
        c.offset = Some(0.0);
        c.raw_sentinels = Some(vec![]);
        c.raw_sentinel_map = None;
        return to_raw_for_write(*raw, &c, floor);
    }
    if conf.raw_sentinels.as_ref().is_some_and(|s| s.contains(&value)) {
        let mut c = conf.clone();
        c.scale = Some(1.0);
        c.offset = Some(0.0);
        c.raw_sentinels = Some(vec![]);
        return to_raw_for_write(value, &c, floor);
    }
    let wt = norm_write_type(conf);
    let le = word_order_le(conf);
    let exact = (value - offset) / scale;
    let scaled = if floor { (exact + 1e-9).floor() } else { math_round(exact) };
    let scaled_out = if scaled == 0.0 { 0.0 } else { scaled };
    match wt.as_str() {
        "int16" => {
            if !(-32768.0..=32767.0).contains(&scaled) {
                return Err(format!("int16 range exceeded: {}", js_num(scaled)));
            }
            Ok(Encoded { words: vec![(scaled as i16) as u16], scaled: scaled_out })
        }
        "uint16" => {
            if !(0.0..=65535.0).contains(&scaled) {
                return Err(format!("uint16 range exceeded: {}", js_num(scaled)));
            }
            Ok(Encoded { words: vec![scaled as u16], scaled: scaled_out })
        }
        "int32" | "uint32" => {
            let ok = if wt == "int32" {
                (-2_147_483_648.0..=2_147_483_647.0).contains(&scaled)
            } else {
                (0.0..=4_294_967_295.0).contains(&scaled)
            };
            if !ok {
                return Err(format!("{wt} range exceeded: {}", js_num(scaled)));
            }
            let bits = if wt == "int32" { (scaled as i32) as u32 } else { scaled as u32 };
            let mut w = vec![(bits >> 16) as u16, (bits & 0xffff) as u16];
            if le {
                w.reverse();
            }
            Ok(Encoded { words: w, scaled: scaled_out })
        }
        "float32" => {
            let f = (value - offset) / scale;
            let bits = (f as f32).to_bits();
            if !(f as f32).is_finite() {
                return Err("invalid float32 write value".into());
            }
            let mut w = vec![(bits >> 16) as u16, (bits & 0xffff) as u16];
            if le {
                w.reverse();
            }
            Ok(Encoded { words: w, scaled: f })
        }
        _ => Err(format!("unsupported writeType: {}", conf.write_type.clone().unwrap_or_default())),
    }
}

/// `String(number)` für ganze Zahlen in Fehlertexten.
fn js_num(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e21 { format!("{}", x as i64) } else { format!("{x}") }
}

/// Schlüssel wie `String(engineeringValue)` in `Object.hasOwn(sentinelMap, String(v))`.
fn js_key(v: f64) -> String {
    if v == 0.0 { "0".into() } else { js_num(v) }
}

/// Registerwörter → Ingenieurwert mit derselben Typ-/Sentinel-Logik wie `fromRawForSave`
/// (schedule-eval.js:237ff): Gegenstück zu [`to_raw_for_write`].
pub fn from_raw(words: &[u16], conf: &WriteConf) -> Option<f64> {
    let wt = norm_write_type(conf);
    let scale = conf.scale.unwrap_or(1.0);
    let offset = conf.offset.unwrap_or(0.0);
    let le = word_order_le(conf);
    if wt == "float32" {
        if words.len() < 2 {
            return None;
        }
        let (hi, lo) = if le { (words[1], words[0]) } else { (words[0], words[1]) };
        let v = f64::from(f32::from_bits((u32::from(hi) << 16) | u32::from(lo)));
        return v.is_finite().then(|| dvhub_types::js::round_fixed(v * scale + offset, 6));
    }
    let raw = if wt == "int32" || wt == "uint32" {
        if words.len() < 2 {
            return None;
        }
        let (hi, lo) = if le { (words[1], words[0]) } else { (words[0], words[1]) };
        let mut r = f64::from(hi) * 65536.0 + f64::from(lo);
        if wt == "int32" && r > 2_147_483_647.0 {
            r -= 4_294_967_296.0;
        }
        r
    } else {
        let w = f64::from(*words.first()?);
        if wt == "int16" && w >= 32768.0 { w - 65536.0 } else { w }
    };
    if conf.raw_sentinels.as_ref().is_some_and(|s| s.contains(&raw)) {
        return Some(raw);
    }
    if let Some(m) = &conf.raw_sentinel_map
        && let Some((k, _)) = m.iter().find(|(_, r)| **r == raw)
    {
        return k.trim().parse::<f64>().ok();
    }
    Some(dvhub_types::js::round_fixed(raw * scale + offset, 6))
}

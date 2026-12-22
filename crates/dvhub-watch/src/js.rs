//! Kleine JavaScript-Semantik für Config-Werte (Node liest `config.json` lose: `Number(x)`, Wahrheitswerte, `??`).

use serde_json::Value as J;

/// JavaScript `Number(v)` für JSON-Werte (`null` → 0, `true` → 1, Text getrimmt, leer → 0, sonst `NaN`).
pub fn number(v: Option<&J>) -> f64 {
    match v {
        None => f64::NAN,
        Some(J::Null) => 0.0,
        Some(J::Bool(b)) => f64::from(u8::from(*b)),
        Some(J::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(J::String(s)) => text_number(s),
        Some(J::Array(a)) if a.is_empty() => 0.0,
        Some(J::Array(a)) if a.len() == 1 => number(a.first()),
        Some(_) => f64::NAN,
    }
}

fn text_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return u64::from_str_radix(h, 16).map_or(f64::NAN, |x| x as f64);
    }
    // Rust nimmt auch „inf“/„nan“ – JavaScript nicht.
    if t.chars().any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E') {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// Node `isNum`: nicht `null`/fehlend/`''` und `Number(v)` endlich.
pub fn is_num(v: Option<&J>) -> bool {
    match v {
        None | Some(J::Null) => false,
        Some(J::String(s)) if s.is_empty() => false,
        _ => number(v).is_finite(),
    }
}

pub use dvhub_types::jsvalue::truthy;

/// `a?.b?.c` als Option.
pub fn path<'a>(v: &'a J, keys: &[&str]) -> Option<&'a J> {
    keys.iter().try_fold(v, |acc, k| acc.get(*k))
}

/// `x ?? y`: fehlend oder `null` → `None`.
pub fn present(v: Option<&J>) -> Option<&J> {
    v.filter(|x| !x.is_null())
}

/// JavaScript `Math.round` (halbe nach oben).
pub fn round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Zahl als JSON wie JavaScript (`6000`, nicht `6000.0`; nicht endlich → `null`).
pub fn num(x: f64) -> J {
    if !x.is_finite() {
        J::Null
    } else if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        J::from(x as i64)
    } else {
        J::from(x)
    }
}

pub fn opt_num(x: Option<f64>) -> J {
    x.map_or(J::Null, num)
}

/// Monotone Millisekunden ab einem festen Ursprung (Node `performance.now()`); darf für Schätzungen negativ werden.
#[derive(Debug, Clone, Copy)]
pub struct MonoMs(std::time::Instant);

impl MonoMs {
    pub fn new(clock: &dyn dvhub_types::Clock) -> Self {
        Self(clock.mono())
    }
    pub fn now(&self, clock: &dyn dvhub_types::Clock) -> f64 {
        self.at(clock.mono())
    }
    pub fn at(&self, i: std::time::Instant) -> f64 {
        match i.checked_duration_since(self.0) {
            Some(d) => d.as_secs_f64() * 1000.0,
            None => -(self.0.duration_since(i).as_secs_f64() * 1000.0),
        }
    }
}

/// Node `createStampAge`: Alter von Wanduhr-Stempeln, die von außen kommen, monoton weitergeführt. Je Schlüssel wird
/// der zuletzt gesehene Stempel gemerkt; ändert er sich, gilt er als empfangen vor `max(0, Wanduhr − Stempel)`. Hat der
/// Erzeuger eine monotone Marke (A24), gilt sie.
#[derive(Debug, Default)]
pub struct StampAge {
    seen: std::collections::BTreeMap<String, (f64, f64)>,
}

impl StampAge {
    pub fn received_mono(
        &mut self,
        key: &str,
        stamp: Option<f64>,
        producer_mono: Option<f64>,
        now_wall: f64,
        now_mono: f64,
    ) -> Option<f64> {
        let s = stamp.filter(|s| s.is_finite())?;
        let e = self.seen.get(key).copied();
        if let Some(pm) = producer_mono.filter(|p| p.is_finite()) {
            if e != Some((s, pm)) {
                self.seen.insert(key.to_string(), (s, pm));
            }
            return Some(pm);
        }
        match e {
            Some((st, m)) if st == s => Some(m),
            _ => {
                let m = now_mono - (now_wall - s).max(0.0);
                self.seen.insert(key.to_string(), (s, m));
                Some(m)
            }
        }
    }

    pub fn age_ms(&mut self, key: &str, stamp: Option<f64>, producer_mono: Option<f64>, now_wall: f64, now_mono: f64) -> f64 {
        self.received_mono(key, stamp, producer_mono, now_wall, now_mono).map_or(f64::INFINITY, |r| now_mono - r)
    }

    pub fn forget(&mut self, key: &str) {
        self.seen.remove(key);
    }
}

/// `Number(v)`, wenn endlich und mindestens `min`, sonst `fallback` (Schwellen aus der Config).
pub fn num_or(v: Option<&J>, fallback: f64, min: f64) -> f64 {
    let n = number(v);
    if n.is_finite() && n >= min { n } else { fallback }
}

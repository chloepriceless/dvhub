//! M37 (Feld 02.12.2026): Plausibilität des Ladestands je Sungrow-WR – `services/inverter/sungrow-soc-guard.js` @84694cce.
//!
//! Ein neuer Wert gilt, wenn er höchstens `TOLERANZ + RATE × Minuten` seit dem letzten geprüften Wert abweicht (höchstens
//! 40 Punkte). Sonst ist er unsicher: der letzte geprüfte Wert wird gehalten (nie eine 0 einrechnen). Bleibt der neue
//! Wert über mehrere Lesungen und 5 min stabil, gilt er (`soc_rebased`, dieser Schritt noch unsicher). Ohne geprüften
//! Wert seit 10 min: `None` statt des Rohwerts. Zeit monoton vom Aufrufer.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const SOC_GUARD_TOLERANCE_PCT: f64 = 3.0;
pub const SOC_GUARD_RATE_PCT_PER_MIN: f64 = 4.0;
pub const SOC_GUARD_CONFIRM_COUNT: u32 = 5;
pub const SOC_GUARD_CONFIRM_MS: f64 = 5.0 * 60_000.0;
pub const SOC_GUARD_HOLD_MAX_MS: f64 = 10.0 * 60_000.0;
pub const SOC_GUARD_MAX_ALLOWED_PCT: f64 = 40.0;

/// Ergebnis einer Prüfung (`{ socPct, uncertain, reason, raw }`).
#[derive(Debug, Clone, PartialEq)]
pub struct SocCheck {
    pub soc_pct: Option<f64>,
    pub uncertain: bool,
    /// `soc_implausible` | `soc_rebased`.
    pub reason: Option<&'static str>,
    pub raw: Option<f64>,
}

#[derive(Debug, Clone)]
struct Pending {
    value: f64,
    since_mono: f64,
    count: u32,
}

#[derive(Debug, Clone)]
struct KeyState {
    trusted: f64,
    trusted_mono: f64,
    pending: Option<Pending>,
}

/// Einstellungen (Node-Vorgaben siehe Konstanten).
#[derive(Debug, Clone)]
pub struct SocGuardOptions {
    pub tolerance_pct: f64,
    pub rate_pct_per_min: f64,
    pub confirm_count: u32,
    pub confirm_ms: f64,
    pub hold_max_ms: f64,
    pub max_allowed_pct: f64,
}

impl Default for SocGuardOptions {
    fn default() -> Self {
        Self {
            tolerance_pct: SOC_GUARD_TOLERANCE_PCT,
            rate_pct_per_min: SOC_GUARD_RATE_PCT_PER_MIN,
            confirm_count: SOC_GUARD_CONFIRM_COUNT,
            confirm_ms: SOC_GUARD_CONFIRM_MS,
            hold_max_ms: SOC_GUARD_HOLD_MAX_MS,
            max_allowed_pct: SOC_GUARD_MAX_ALLOWED_PCT,
        }
    }
}

/// `createSungrowSocGuard()`.
#[derive(Debug, Default)]
pub struct SungrowSocGuard {
    o: SocGuardOptions,
    st: BTreeMap<String, KeyState>,
}

impl SungrowSocGuard {
    pub fn new(o: SocGuardOptions) -> Self {
        Self { o, st: BTreeMap::new() }
    }

    /// `check(key, raw, { monoMs })`.
    pub fn check(&mut self, key: &str, raw: Option<f64>, mono_ms: f64) -> SocCheck {
        let raw = raw.filter(|v| v.is_finite());
        let (Some(v), true) = (raw, mono_ms.is_finite()) else {
            return SocCheck { soc_pct: None, uncertain: false, reason: None, raw };
        };
        let t = mono_ms;
        let o = &self.o;
        let Some(s) = self.st.get_mut(key) else {
            self.st.insert(key.to_string(), KeyState { trusted: v, trusted_mono: t, pending: None });
            return SocCheck { soc_pct: Some(v), uncertain: false, reason: None, raw: Some(v) };
        };
        let minutes = (t - s.trusted_mono).max(0.0) / 60_000.0;
        let allowed = o.max_allowed_pct.min(o.tolerance_pct + o.rate_pct_per_min * minutes);
        if (v - s.trusted).abs() <= allowed {
            s.trusted = v;
            s.trusted_mono = t;
            s.pending = None;
            return SocCheck { soc_pct: Some(v), uncertain: false, reason: None, raw: Some(v) };
        }
        match s.pending.as_mut() {
            Some(p) if (v - p.value).abs() <= o.tolerance_pct => {
                p.count += 1;
                p.value = v;
            }
            _ => s.pending = Some(Pending { value: v, since_mono: t, count: 1 }),
        }
        let p = s.pending.as_ref().map(|p| (p.count, p.since_mono)).unwrap_or((0, t));
        if p.0 >= o.confirm_count && t - p.1 >= o.confirm_ms {
            s.trusted = v;
            s.trusted_mono = t;
            s.pending = None;
            return SocCheck { soc_pct: Some(v), uncertain: true, reason: Some("soc_rebased"), raw: Some(v) };
        }
        if t - s.trusted_mono <= o.hold_max_ms {
            return SocCheck { soc_pct: Some(s.trusted), uncertain: true, reason: Some("soc_implausible"), raw: Some(v) };
        }
        SocCheck { soc_pct: None, uncertain: true, reason: Some("soc_implausible"), raw: Some(v) }
    }

    /// `reset(key?)`.
    pub fn reset(&mut self, key: Option<&str>) {
        match key {
            None => self.st.clear(),
            Some(k) => {
                self.st.remove(k);
            }
        }
    }

    /// `snapshot()`.
    pub fn snapshot(&self) -> Value {
        let mut out = Map::new();
        for (k, s) in &self.st {
            out.insert(
                k.clone(),
                json!({ "trusted": s.trusted, "pending": s.pending.as_ref().map(|p| json!({ "value": p.value, "count": p.count })) }),
            );
        }
        Value::Object(out)
    }
}

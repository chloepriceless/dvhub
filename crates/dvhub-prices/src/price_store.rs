//! Bezugspreise vom Stromanbieter je Slot (Node `services/tariff-provider/price-store.js` @84694cce).
//!
//! Node hält den Speicher als Modulzustand (ein Prozess). Rust: ein [`ProviderStore`] je Prozess, den der
//! Anbieter-Dienst füllt und den der Preisrechner (Port `PriceSource`) liest – gleicher Stand für Live-Kosten, EOS,
//! Preisvergleich und Historie.

use crate::js::{self, jnum};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;

pub const QUARTER_MS: i64 = 15 * 60 * 1000;
pub const HOUR_MS: i64 = 60 * 60 * 1000;
/// Höchstens so lange wartet die Historie auf das Laden aus der Datenbank (`LOAD_WAIT_MS`).
pub const LOAD_WAIT_MS: u64 = 15_000;
/// Mindestzahl Paare für die Schätzgerade.
pub const ESTIMATE_MIN_PAIRS: usize = 16;

/// Ein gespeicherter Anbieterpreis.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSlot {
    pub ct_kwh: f64,
    pub duration_ms: i64,
    pub provider: String,
}

/// Schätzgerade Anbieterpreis ≈ slope × Börsenpreis + intercept (plus weitere Felder wie `n`, `provider`).
#[derive(Debug, Clone, PartialEq)]
pub struct Estimate {
    pub slope: f64,
    pub intercept: f64,
    /// Das ganze Objekt wie übergeben (Node `{ ...model }`).
    pub raw: Value,
}

#[derive(Default)]
struct Inner {
    slots: BTreeMap<i64, StoredSlot>,
    estimate: Option<Estimate>,
}

/// Der Speicher.
pub struct ProviderStore {
    inner: Mutex<Inner>,
    loading: watch::Sender<u64>,
}

impl Default for ProviderStore {
    fn default() -> Self {
        Self::new()
    }
}

fn to_ms(ts: Option<&Value>) -> Option<i64> {
    match ts {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()).map(|x| x as i64),
        other => js::ts_of(other),
    }
}

impl ProviderStore {
    pub fn new() -> Self {
        Self { inner: Mutex::new(Inner::default()), loading: watch::channel(0).0 }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `putProviderSlots(provider, list)`: gleicher Beginn wird überschrieben; liefert die Zahl neuer Slots.
    pub fn put_slots(&self, provider: &str, list: &[Value]) -> usize {
        let mut g = self.lock();
        let mut added = 0;
        for slot in list {
            let start = to_ms(slot.get("ts"));
            let ct = js::number(slot.get("ctKwh"));
            let d = js::number(slot.get("durationMs"));
            let duration_ms = if d > 0.0 { d as i64 } else { QUARTER_MS };
            let Some(start) = start else { continue };
            if !ct.is_finite() {
                continue;
            }
            if g.slots.insert(start, StoredSlot { ct_kwh: ct, duration_ms, provider: provider.to_string() }).is_none() {
                added += 1;
            }
        }
        added
    }

    /// `providerSlotAt(ts)`: Anbieterpreis des Slots, in dem `ts` liegt (15-min- oder Stunden-Slot).
    pub fn slot_at_ms(&self, ms: i64) -> Option<StoredSlot> {
        let g = self.lock();
        let q = ms - (ms % QUARTER_MS);
        if let Some(s) = g.slots.get(&q)
            && ms < q + s.duration_ms
        {
            return Some(s.clone());
        }
        let h = ms - (ms % HOUR_MS);
        if let Some(s) = g.slots.get(&h)
            && ms < h + s.duration_ms
        {
            return Some(s.clone());
        }
        None
    }

    /// `providerSlotAt(ts)` mit JS-Zeitwert.
    pub fn slot_at(&self, ts: Option<&Value>) -> Option<StoredSlot> {
        to_ms(ts).and_then(|ms| self.slot_at_ms(ms))
    }

    /// `providerSlotsBetween(startMs, endMs)`: sortiert.
    pub fn slots_between(&self, start_ms: i64, end_ms: i64) -> Vec<(i64, StoredSlot)> {
        self.lock().slots.range(start_ms..end_ms.max(start_ms)).map(|(k, v)| (*k, v.clone())).collect()
    }

    /// `firstProviderSlotMs()`.
    pub fn first_slot_ms(&self) -> Option<i64> {
        self.lock().slots.keys().next().copied()
    }

    /// `providerSlotCount()`.
    pub fn slot_count(&self) -> usize {
        self.lock().slots.len()
    }

    /// `setProviderEstimate(model)`: nur mit endlicher Steigung und Achsenabschnitt, sonst gelöscht.
    pub fn set_estimate(&self, model: Option<&Value>) {
        let est = model.filter(|m| js::truthy(Some(m))).and_then(|m| {
            let slope = m.get("slope").and_then(Value::as_f64)?;
            let intercept = m.get("intercept").and_then(Value::as_f64)?;
            let raw = if m.is_object() { m.clone() } else { Value::Object(Map::new()) };
            Some(Estimate { slope, intercept, raw })
        });
        self.lock().estimate = est;
    }

    /// `getProviderEstimate()`.
    pub fn estimate(&self) -> Option<Estimate> {
        self.lock().estimate.clone()
    }

    /// `dropProviderSlotsFrom(fromMs)`: Slots ab `from_ms` verwerfen, Schätzung löschen; liefert die Zahl.
    pub fn drop_from(&self, from_ms: i64) -> usize {
        let mut g = self.lock();
        let keep = g.slots.split_off(&from_ms);
        let n = keep.len();
        g.estimate = None;
        n
    }

    /// `clearProviderPrices()`.
    pub fn clear(&self) {
        let mut g = self.lock();
        g.slots.clear();
        g.estimate = None;
    }

    /// `markProviderPricesLoading`: Laden beginnt (die Rückgabe beim Ende an [`Self::loading_done`] geben).
    pub fn loading_started(&self) -> u64 {
        let mut id = 0;
        self.loading.send_modify(|v| {
            *v += 1;
            id = *v;
        });
        id
    }

    /// Laden beendet (nur der jüngste Ladevorgang gibt frei, wie Node `if (loading === tracked)`).
    pub fn loading_done(&self, id: u64) {
        self.loading.send_if_modified(|v| {
            if *v == id {
                *v = 0;
                true
            } else {
                false
            }
        });
    }

    /// `whenProviderPricesLoaded(timeoutMs)`.
    pub async fn when_loaded(&self, timeout: Duration) {
        let mut rx = self.loading.subscribe();
        let _ = tokio::time::timeout(timeout, rx.wait_for(|v| *v == 0)).await;
    }
}

/// `fitProviderEstimate(pairs)`: Ausgleichsgerade; unplausible Steigung (außerhalb 0,8–1,6) → 1 mit Median-Abstand.
pub fn fit_provider_estimate(pairs: &[(f64, f64)]) -> Option<(f64, f64, usize)> {
    let clean: Vec<(f64, f64)> = pairs.iter().copied().filter(|(m, p)| m.is_finite() && p.is_finite()).collect();
    let n = clean.len();
    if n < ESTIMATE_MIN_PAIRS {
        return None;
    }
    let nf = n as f64;
    let mx = clean.iter().fold(0.0, |s, p| s + p.0) / nf;
    let my = clean.iter().fold(0.0, |s, p| s + p.1) / nf;
    let mut sxx = 0.0;
    let mut sxy = 0.0;
    for p in &clean {
        sxx += (p.0 - mx).powi(2);
        sxy += (p.0 - mx) * (p.1 - my);
    }
    let mut slope = if sxx > 1e-6 { sxy / sxx } else { f64::NAN };
    let intercept = if !slope.is_finite() || !(0.8..=1.6).contains(&slope) {
        slope = 1.0;
        let mut diffs: Vec<f64> = clean.iter().map(|p| p.1 - p.0).collect();
        diffs.sort_by(f64::total_cmp);
        if n % 2 == 1 { diffs[(n - 1) / 2] } else { (diffs[n / 2 - 1] + diffs[n / 2]) / 2.0 }
    } else {
        my - slope * mx
    };
    Some((js::round_plain(slope, 4), js::round_plain(intercept, 4), n))
}

/// `fitProviderEstimate` für JSON-Paare `{market, provider}` (Number.isFinite ohne Umwandlung).
pub fn fit_provider_estimate_json(pairs: &Value) -> Value {
    let list: Vec<(f64, f64)> = pairs
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| {
                    let f = |k: &str| p.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN);
                    (f("market"), f("provider"))
                })
                .collect()
        })
        .unwrap_or_default();
    match fit_provider_estimate(&list) {
        Some((slope, intercept, n)) => json!({ "slope": jnum(slope), "intercept": jnum(intercept), "n": n }),
        None => Value::Null,
    }
}

/// Slot als JSON `{ts, ctKwh, durationMs, provider}` (Node `providerSlotsBetween`).
pub fn slot_json(ts: i64, s: &StoredSlot) -> Value {
    json!({ "ts": ts, "ctKwh": jnum(s.ct_kwh), "durationMs": s.duration_ms, "provider": s.provider })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_suche_viertel_und_stunde() {
        let s = ProviderStore::new();
        let base = 1_794_000_000_000 - (1_794_000_000_000 % HOUR_MS);
        assert_eq!(s.put_slots("tibber", &[json!({"ts": base, "ctKwh": 30, "durationMs": HOUR_MS})]), 1);
        assert_eq!(s.slot_at_ms(base + 59 * 60_000).map(|x| x.ct_kwh), Some(30.0));
        assert_eq!(s.slot_at_ms(base + HOUR_MS), None);
        s.put_slots("tibber", &[json!({"ts": base + QUARTER_MS, "ctKwh": 31})]);
        assert_eq!(s.slot_at_ms(base + QUARTER_MS + 1).map(|x| x.ct_kwh), Some(31.0));
        assert_eq!(s.drop_from(base + 1), 1);
        assert_eq!(s.slot_count(), 1);
    }
}

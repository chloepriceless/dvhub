//! Prognose für den internen Planer (Node `services/optimizer/forecast-normalizer.js` @84694cce): ISO-Slots der
//! Prognose (`buildForecastResponse`) → Epoch-ms-Slots mit Konfidenz, Durchschnittskonfidenz, 15 min → 1 h.
//!
//! [`Slot`] ist die gemeinsame Slot-Form des internen Planers (Preis, PV, Last, Plan). Werte, die in Node fehlen
//! (`undefined`), sind `None` und fehlen auch im JSON; nicht endliche Werte werden wie `JSON.stringify` zu `null`.

use crate::jsv::{num, to_number};
use serde_json::{Map, Value};

/// Ein Slot des internen Planers (`{ts, endTs, confidence, ctKwh | powerW, importCtKwh?, feedInCtKwh?}`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slot {
    pub ts: f64,
    pub end_ts: f64,
    pub confidence: Option<f64>,
    pub ct_kwh: Option<f64>,
    pub power_w: Option<f64>,
    pub import_ct_kwh: Option<f64>,
    pub feed_in_ct_kwh: Option<f64>,
}

/// Wertfeld eines Slots (`valueKey` in Node).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKey {
    CtKwh,
    PowerW,
    ImportCtKwh,
}

impl Slot {
    /// Wert eines Feldes wie JS (`undefined` → `NaN` in Rechnungen).
    pub fn get(&self, key: ValueKey) -> Option<f64> {
        match key {
            ValueKey::CtKwh => self.ct_kwh,
            ValueKey::PowerW => self.power_w,
            ValueKey::ImportCtKwh => self.import_ct_kwh,
        }
    }

    fn set(&mut self, key: ValueKey, v: Option<f64>) {
        match key {
            ValueKey::CtKwh => self.ct_kwh = v,
            ValueKey::PowerW => self.power_w = v,
            ValueKey::ImportCtKwh => self.import_ct_kwh = v,
        }
    }

    /// `s.powerW` als Zahl (`undefined` → `NaN`).
    pub fn power(&self) -> f64 {
        self.power_w.unwrap_or(f64::NAN)
    }

    /// `s.importCtKwh ?? s.ctKwh`.
    pub fn import_or_ct(&self) -> f64 {
        self.import_ct_kwh.or(self.ct_kwh).unwrap_or(f64::NAN)
    }

    /// `s.feedInCtKwh ?? s.ctKwh`.
    pub fn feed_in_or_ct(&self) -> f64 {
        self.feed_in_ct_kwh.or(self.ct_kwh).unwrap_or(f64::NAN)
    }

    /// Liegt `ts` in diesem Slot (`s.ts <= ts && s.endTs > ts`)?
    pub fn covers(&self, ts: f64) -> bool {
        self.ts <= ts && self.end_ts > ts
    }

    /// Aus JSON (Node-Form mit `ts`/`endTs` in ms). Fehlende Zahlen → `None`, `null` → 0 wie JS-Rechnung.
    pub fn from_json(v: &Value) -> Slot {
        let opt = |k: &str| v.get(k).map(|x| to_number(Some(x)));
        Slot {
            ts: to_number(v.get("ts")),
            end_ts: to_number(v.get("endTs")),
            confidence: opt("confidence"),
            ct_kwh: opt("ctKwh"),
            power_w: opt("powerW"),
            import_ct_kwh: opt("importCtKwh"),
            feed_in_ct_kwh: opt("feedInCtKwh"),
        }
    }

    /// Als JSON wie `JSON.stringify` des Node-Objekts.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("ts".into(), num(self.ts));
        m.insert("endTs".into(), num(self.end_ts));
        for (k, v) in [
            ("confidence", self.confidence),
            ("ctKwh", self.ct_kwh),
            ("powerW", self.power_w),
            ("importCtKwh", self.import_ct_kwh),
            ("feedInCtKwh", self.feed_in_ct_kwh),
        ] {
            if let Some(x) = v {
                m.insert(k.into(), num(x));
            }
        }
        Value::Object(m)
    }
}

/// Liste aus JSON.
pub fn slots_from_json(v: Option<&Value>) -> Vec<Slot> {
    v.and_then(Value::as_array).map(|a| a.iter().map(Slot::from_json).collect()).unwrap_or_default()
}

/// Liste als JSON.
pub fn slots_to_json(s: &[Slot]) -> Value {
    Value::Array(s.iter().map(Slot::to_json).collect())
}

/// Ein Abschnitt der normalisierten Prognose.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub resolution: Value,
    pub slots: Vec<Slot>,
}

/// Ergebnis von [`normalize_forecast`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Normalized {
    pub price: Section,
    pub pv: Section,
    pub load: Section,
}

impl Normalized {
    pub fn to_json(&self) -> Value {
        let sec = |s: &Section| serde_json::json!({"resolution": s.resolution, "slots": slots_to_json(&s.slots)});
        serde_json::json!({"price": sec(&self.price), "pv": sec(&self.pv), "load": sec(&self.load)})
    }
}

fn date_ms(v: Option<&Value>) -> f64 {
    // new Date(s.start).getTime(): Zahl bleibt Zahl, Text wird geparst, sonst NaN.
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(x) => crate::jsv::date_parse(Some(x)).map_or(f64::NAN, |ms| ms as f64),
        None => f64::NAN,
    }
}

fn normalize_section(sec: Option<&Value>, key: ValueKey) -> Section {
    let name = match key {
        ValueKey::CtKwh => "ctKwh",
        ValueKey::PowerW => "powerW",
        ValueKey::ImportCtKwh => "importCtKwh",
    };
    let slots = sec
        .and_then(|s| s.get("slots"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|s| {
                    let mut out = Slot {
                        ts: date_ms(s.get("start")),
                        end_ts: date_ms(s.get("end")),
                        confidence: s.get("confidence").map(|c| to_number(Some(c))),
                        ..Slot::default()
                    };
                    out.set(key, s.get(name).map(|x| to_number(Some(x))));
                    out
                })
                .collect()
        })
        .unwrap_or_default();
    Section { resolution: sec.and_then(|s| s.get("resolution")).cloned().unwrap_or(Value::Null), slots }
}

/// `normalizeForecast(forecastResponse)`.
pub fn normalize_forecast(fc: &Value) -> Normalized {
    Normalized {
        price: normalize_section(fc.get("price"), ValueKey::CtKwh),
        pv: normalize_section(fc.get("pv"), ValueKey::PowerW),
        load: normalize_section(fc.get("load"), ValueKey::PowerW),
    }
}

/// `averageSlotConfidence(slots)`: Mittel der Konfidenz, leer → 0,3.
pub fn average_slot_confidence<'a>(slots: impl IntoIterator<Item = &'a Slot>) -> f64 {
    let mut sum = 0.0;
    let mut n = 0usize;
    for s in slots {
        sum += s.confidence.unwrap_or(f64::NAN);
        n += 1;
    }
    if n == 0 { 0.3 } else { sum / n as f64 }
}

/// `aggregateTo1h(slots, valueKey)`: Stundenmittel des Werts, Konfidenz = Minimum, nach Zeit sortiert.
pub fn aggregate_to_1h(slots: &[Slot], key: ValueKey) -> Vec<Slot> {
    // Map in Einfügereihenfolge wie JS (Schlüsselgleichheit SameValueZero), danach stabil nach Stunde sortiert.
    let mut buckets: Vec<(f64, Vec<&Slot>)> = Vec::new();
    for s in slots {
        let hour = s.ts - (s.ts % 3_600_000.0);
        match buckets.iter_mut().find(|(h, _)| *h == hour || (h.is_nan() && hour.is_nan())) {
            Some((_, v)) => v.push(s),
            None => buckets.push((hour, vec![s])),
        }
    }
    let mut out: Vec<Slot> = buckets
        .into_iter()
        .map(|(hour, b)| {
            let mut sum = 0.0;
            let mut min_c = f64::INFINITY;
            for s in &b {
                sum += s.get(key).unwrap_or(f64::NAN);
                // `s.confidence < minConfidence` (undefined/NaN → falsch)
                if let Some(c) = s.confidence
                    && c < min_c
                {
                    min_c = c;
                }
            }
            let mut slot = Slot { ts: hour, end_ts: hour + 3_600_000.0, confidence: Some(min_c), ..Slot::default() };
            slot.set(key, Some(sum / b.len() as f64));
            slot
        })
        .collect();
    out.sort_by(|a, b| js_cmp(a.ts - b.ts));
    out
}

/// JS-Vergleicher `(a, b) => x` als Ordnung (NaN zählt wie 0).
pub fn js_cmp(x: f64) -> std::cmp::Ordering {
    if x < 0.0 {
        std::cmp::Ordering::Less
    } else if x > 0.0 {
        std::cmp::Ordering::Greater
    } else {
        std::cmp::Ordering::Equal
    }
}

//! Gemeinsamer Kern aller Bezugs- und Einspeisegrenzen.
//!
//! Port von Node `services/import-limit/core.js` @ `feat/vcl-tor` 8c0f34ea. Netzanschluss, Peak Shaving, §14a und der
//! Einspeise-Begrenzer 2706 nutzen dieselben Bausteine:
//!
//! * [`smallest_limit`] – „kleinste gilt“ über mehrere Quellen,
//! * [`merge_device_caps`] – dasselbe je Gerät (`id → W`, `None` = frei),
//! * [`meter_import`] – Netzbezug gesamt und je Phase mit Frische (Bezug positiv, egal wie der Zähler zählt),
//! * [`cap_positive_setpoint`] – Deckel auf einen **positiven** Netz-Sollwert (senkt nur, nie unter 0, nie Richtung
//!   Einspeisung).
//!
//! Eingaben aus der Config oder dem Laufzeitzustand kommen als JSON; die Umwandlung folgt JS (`Number(v)`, `finite`).

use dvhub_config::js::to_number;
use dvhub_types::js::math_round;
use serde_json::Value;

/// Nennspannung je Phase für A ↔ W (Niederspannung, 230 V).
pub const NOMINAL_PHASE_VOLTAGE_V: f64 = 230.0;

/// Node `finite(v)`: `v !== null && v !== undefined && v !== '' && Number.isFinite(Number(v))`; liefert `Number(v)`.
pub fn finite_value(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(x) => Some(to_number(Some(x))).filter(|n| n.is_finite()),
    }
}

/// Kleinste endliche Grenze; `None`, wenn keine Quelle begrenzt. Nicht endliche Werte (NaN, ±∞) zählen nicht.
pub fn smallest_limit(values: impl IntoIterator<Item = f64>) -> Option<f64> {
    let mut min: Option<f64> = None;
    for n in values.into_iter().filter(|n| n.is_finite()) {
        if min.is_none_or(|m| n < m) {
            min = Some(n);
        }
    }
    min
}

/// [`smallest_limit`] über einen JSON-Wert wie Node `smallestLimit(values)`: Liste → Elemente, Objekt → Werte,
/// Zeichenkette → Zeichen (in JS iterierbar), `null`/fehlend und Zahlen/Wahrheitswerte → keine Quelle.
pub fn smallest_limit_json(values: Option<&Value>) -> Option<f64> {
    let items: Vec<Option<f64>> = match values {
        Some(Value::Array(a)) => a.iter().map(|x| finite_value(Some(x))).collect(),
        Some(Value::Object(m)) => m.values().map(|x| finite_value(Some(x))).collect(),
        Some(Value::String(s)) => s.chars().map(|c| finite_value(Some(&Value::String(c.to_string())))).collect(),
        _ => Vec::new(),
    };
    smallest_limit(items.into_iter().flatten())
}

/// Grenzen je Gerät zusammenführen: je id die kleinste Grenze aller Quellen; `None` = „diese Quelle begrenzt nicht“.
/// Reihenfolge der ids: erstes Auftreten. Node `mergeDeviceCaps(...sources)`; Quellen, die kein Objekt sind
/// (`null`, fehlend), zählen nicht.
pub fn merge_device_caps<'a>(sources: impl IntoIterator<Item = Option<&'a Value>>) -> Vec<(String, Option<f64>)> {
    let mut out: Vec<(String, Option<f64>)> = Vec::new();
    for src in sources.into_iter().flatten() {
        let Value::Object(m) = src else { continue };
        for (id, raw) in dvhub_config::js::js_key_order(m) {
            let w = finite_value(Some(raw));
            match out.iter_mut().find(|(k, _)| k == id) {
                Some((_, prev)) => *prev = smallest_limit(prev.iter().copied().chain(w)),
                None => out.push((id.clone(), w)),
            }
        }
    }
    out
}

/// Zählerwerte, wie [`meter_import`] sie braucht (Node `state.meter`, nach JS umgewandelt).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MeterSample {
    /// `m.ok === true`
    pub ok: bool,
    /// Abfragezeit, `Number(m.updatedAt) || 0` (ms).
    pub updated_at_ms: f64,
    /// Empfang des Werts (MQTT), `Number(m.sourceAt) || 0` (ms).
    pub source_at_ms: f64,
    /// `grid_total_w`, nur wenn endlich.
    pub grid_total_w: Option<f64>,
    /// `grid_l1_w … grid_l3_w`, je nur wenn endlich.
    pub grid_phases_w: [Option<f64>; 3],
}

fn or_zero(x: f64) -> f64 {
    // `Number(x) || 0`: NaN und ±0 → 0.
    if x.is_nan() || x == 0.0 { 0.0 } else { x }
}

impl MeterSample {
    /// Aus `state.meter` (JSON) mit Node-Semantik; fehlend/kein Objekt → leerer Zähler (`ok = false`).
    pub fn from_json(meter: Option<&Value>) -> Self {
        let get = |k: &str| meter.and_then(|m| m.as_object()).and_then(|m| m.get(k));
        MeterSample {
            ok: get("ok") == Some(&Value::Bool(true)),
            updated_at_ms: or_zero(to_number(get("updatedAt"))),
            source_at_ms: or_zero(to_number(get("sourceAt"))),
            grid_total_w: finite_value(get("grid_total_w")),
            grid_phases_w: [finite_value(get("grid_l1_w")), finite_value(get("grid_l2_w")), finite_value(get("grid_l3_w"))],
        }
    }
}

/// Grund, warum der Zähler nicht frisch ist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeterFault {
    /// Zähler meldet nicht ok.
    Error,
    /// Kein Zeitstempel oder älter als `max_age_ms`.
    Stale,
    /// Kein endlicher Gesamtwert.
    NoValue,
}

impl MeterFault {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "meter_error",
            Self::Stale => "meter_stale",
            Self::NoValue => "meter_no_value",
        }
    }
}

/// Ergebnis von [`meter_import`]; Bezug positiv, Einspeisung negativ.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterImport {
    /// `None` = frisch.
    pub fault: Option<MeterFault>,
    pub import_w: Option<f64>,
    /// `[L1, L2, L3]` oder `None`, wenn der Zähler keine Phasenwerte liefert.
    pub phases_w: Option<[f64; 3]>,
    pub age_ms: Option<f64>,
}

impl MeterImport {
    pub fn fresh(&self) -> bool {
        self.fault.is_none()
    }
}

/// Netzbezug am Anschlusspunkt. `grid_positive_is_import`: Node `cfg.gridPositiveMeans === 'grid_import'`.
/// Frisch heißt: Zähler ok und der maßgebliche Zeitstempel höchstens `max_age_ms` alt; maßgeblich ist bei MQTT der
/// ältere aus Abfrage und Empfang (ein gepufferter alter Wert wird nicht durch Abfragen frisch).
pub fn meter_import(m: &MeterSample, grid_positive_is_import: bool, now_ms: f64, max_age_ms: f64) -> MeterImport {
    let polled = m.updated_at_ms;
    let src = m.source_at_ms;
    let at = if src > 0.0 { polled.min(src) } else { polled };
    let age_ms = if at > 0.0 { Some(now_ms - at) } else { None };
    let sign = if grid_positive_is_import { 1.0 } else { -1.0 };
    // `ageMs > maxAgeMs` ist bei NaN falsch – wie in JS.
    let fault = if !m.ok {
        Some(MeterFault::Error)
    } else if age_ms.is_none_or(|a| a > max_age_ms) {
        Some(MeterFault::Stale)
    } else if m.grid_total_w.is_none() {
        Some(MeterFault::NoValue)
    } else {
        None
    };
    if fault.is_some() {
        return MeterImport { fault, import_w: None, phases_w: None, age_ms };
    }
    let phases_w = match m.grid_phases_w {
        [Some(a), Some(b), Some(c)] => Some([a * sign, b * sign, c * sign]),
        _ => None,
    };
    MeterImport { fault: None, import_w: m.grid_total_w.map(|t| t * sign), phases_w, age_ms }
}

/// Deckel auf einen positiven Netz-Sollwert: Werte bis zur Decke, Einspeisung (≤ 0) und ungültige Werte bleiben
/// (`None`); darüber wird auf die Decke gesenkt, nie unter 0 (`Some(neu)`). Node `capPositiveSetpoint` – dort
/// `{ value, clamped }`.
pub fn cap_positive_setpoint(value: Option<&Value>, ceiling_w: Option<&Value>) -> Option<f64> {
    let (v, c) = (finite_value(value)?, finite_value(ceiling_w)?);
    // beide endlich (finite_value), also ist `!(v > x)` hier `v <= x`
    if v <= 0.0 || v <= c {
        return None;
    }
    let r = math_round(c);
    Some(if r > 0.0 { r } else { 0.0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kleinste_gilt() {
        assert_eq!(smallest_limit([5000.0, 3000.0, f64::NAN, f64::INFINITY]), Some(3000.0));
        assert_eq!(smallest_limit([]), None);
        assert_eq!(smallest_limit_json(Some(&json!([null, "", "4000", 4500]))), Some(4000.0));
        assert_eq!(smallest_limit_json(Some(&json!({"a": 7, "b": false}))), Some(0.0), "Number(false) = 0 zählt");
        assert_eq!(smallest_limit_json(None), None);
    }

    #[test]
    fn deckel_nur_positiv() {
        assert_eq!(cap_positive_setpoint(Some(&json!(5000)), Some(&json!(3000.4))), Some(3000.0));
        assert_eq!(cap_positive_setpoint(Some(&json!(2000)), Some(&json!(3000))), None);
        assert_eq!(cap_positive_setpoint(Some(&json!(-2000)), Some(&json!(-3000))), None, "Einspeisung bleibt");
        assert_eq!(cap_positive_setpoint(Some(&json!(500)), Some(&json!(-100))), Some(0.0), "nie unter 0");
        assert_eq!(cap_positive_setpoint(Some(&json!("x")), Some(&json!(1))), None);
    }

    // Node test/grid-connection-merge-review.test.js „Gesamtrunde 1 P1: MQTT — alter Messwert (sourceAt) ist nicht
    // frisch, auch wenn updatedAt neu ist“ (von Hand: kein Vektor mit `sourceAt` in der Auswahl).
    #[test]
    fn mqtt_alter_messwert_nicht_frisch() {
        let now = 1_000_000.0;
        let m = MeterSample::from_json(Some(&json!({"ok": true, "updatedAt": now, "sourceAt": now - 200_000.0, "grid_total_w": 1000})));
        assert!(!meter_import(&m, false, now, 90_000.0).fresh());
    }

    #[test]
    fn zaehler_frische() {
        let m = MeterSample::from_json(Some(&json!({"ok": true, "updatedAt": 1000, "sourceAt": 500, "grid_total_w": 300})));
        let r = meter_import(&m, false, 2000.0, 1000.0);
        assert!(!r.fresh(), "maßgeblich ist der ältere Zeitstempel (500 → 1500 ms alt)");
        assert_eq!(r.fault, Some(MeterFault::Stale));
        let r = meter_import(&m, false, 1400.0, 1000.0);
        assert_eq!((r.import_w, r.phases_w), (Some(-300.0), None));
    }
}

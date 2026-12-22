//! `services/optimizer/eos-capabilities.js` @84694cce (Teil): Fähigkeiten, die nur am Plan zu sehen sind.
//!
//! Die Erkennung der EOS-Fassung entfällt (EOS läuft im Prozess, Fassung fest OHMRAKEL42, A-P09-15).

use serde_json::{Value, json};

/// Schlüssel der Schwelle an einer Akku-Anweisung (Node `EOS_PEAK_SHAVING_THRESHOLD_FIELD`).
pub const EOS_PEAK_SHAVING_THRESHOLD_FIELD: &str = "peak_shaving_threshold_w";

/// Node `isBatteryInstruction`: FRBC-Anweisung ohne Aktor oder mit Aktor `battery…`.
pub fn is_battery_instruction(e: &Value) -> bool {
    e.is_object()
        && e.get("type").and_then(Value::as_str) == Some("FRBCInstruction")
        && match e.get("actuator_id") {
            Some(a) if crate::jsv::truthy(Some(a)) => crate::jsv::to_js_string(Some(a)).starts_with("battery"),
            _ => true,
        }
}

/// Node `detectPlanCapabilities(instructions).peakShavingThreshold`: mindestens eine Akku-Anweisung kennt den
/// Schlüssel (auch mit `null`).
pub fn detect_plan_peak_shaving_threshold(instructions: &[Value]) -> bool {
    instructions.iter().any(|e| is_battery_instruction(e) && e.get(EOS_PEAK_SHAVING_THRESHOLD_FIELD).is_some())
}

const SOC_VALUE_MAX_PER_KWH: f64 = 10_000.0;
const SOC_VALUE_MAX_TOTAL: f64 = 10_000_000.0;

/// Node `validSocValueSteps(steps, {capacityWh})` (eos-capabilities.js): Wertstufen prüfen wie EOS – SoC endlich in
/// ]0, 100], streng steigend; Beträge endlich in [0, 10000], nicht steigend; Kapazität × erster Betrag ≤ 1e7.
/// Ungültig oder leer → `null`.
pub fn valid_soc_value_steps(steps: Option<&Value>, capacity_wh: &Value) -> Value {
    let Some(list) = steps.and_then(Value::as_array).filter(|l| !l.is_empty()) else { return Value::Null };
    let mut out: Vec<(f64, f64)> = Vec::new();
    for st in list {
        let Some(pair) = st.as_array().filter(|p| p.len() == 2) else { return Value::Null };
        let soc = dvhub_config::js::to_number(pair.first());
        let amount = dvhub_config::js::to_number(pair.get(1));
        if !soc.is_finite() || !(soc > 0.0 && soc <= 100.0) {
            return Value::Null;
        }
        if !amount.is_finite() || amount < 0.0 || amount > SOC_VALUE_MAX_PER_KWH {
            return Value::Null;
        }
        if let Some(prev) = out.last()
            && (soc <= prev.0 || amount > prev.1)
        {
            return Value::Null;
        }
        out.push((soc, amount));
    }
    let total = dvhub_config::js::to_number(Some(capacity_wh)) / 1000.0 * out[0].1;
    if !total.is_finite() || total > SOC_VALUE_MAX_TOTAL {
        return Value::Null;
    }
    Value::Array(out.into_iter().map(|(a, b)| json!([crate::jsv::num(a), crate::jsv::num(b)])).collect())
}

/// Node `hasKey(o, k)`: Objekt mit eigenem Schlüssel `k`.
fn has_key(o: Option<&Value>, k: &str) -> bool {
    o.and_then(Value::as_object).is_some_and(|m| m.contains_key(k))
}

/// Fähigkeiten wie Node `probeEosCapabilities` für ein erkanntes OHMRAKEL42 (`publishCaps` → `state.optimizer.eos`),
/// hier aus der wirksamen Konfiguration des Kerns im Prozess: erreichbar, unterstützt, Kurve und Bezugsgrenze immer,
/// kein `fitness_cache_max_entries`; die übrigen Merkmale an den Schlüsseln wie Node.
pub fn ohm_caps(engine_cfg: &Value) -> serde_json::Map<String, Value> {
    let sec = |k: &str| engine_cfg.get(k).filter(|v| v.is_object());
    let mut m = serde_json::Map::new();
    m.insert("version".into(), Value::Null);
    m.insert("reachable".into(), Value::Bool(true));
    m.insert("supported".into(), Value::Bool(true));
    m.insert("reason".into(), Value::Null);
    m.insert("inverterEfficiencyCurve".into(), Value::Bool(true));
    m.insert("gridImportLimit".into(), Value::Bool(true));
    m.insert("fitnessCacheLimit".into(), Value::Bool(false));
    m.insert("timezoneOverride".into(), Value::Bool(has_key(sec("general"), "timezone_override")));
    m.insert("selfConsumptionInterpolator".into(), Value::Bool(has_key(sec("optimization"), "self_consumption_interpolator")));
    m.insert("solutionNotify".into(), Value::Bool(has_key(sec("ems"), "notify_url")));
    m.insert("startOnBoundary".into(), Value::Bool(has_key(sec("ems"), "start_on_interval_boundary")));
    // Der Kern im Prozess kann beides immer (`ohm_engine::resolve`), auch solange kein Auto angemeldet ist.
    m.insert("evChargeStart".into(), Value::Bool(true));
    m.insert("evSocValue".into(), Value::Bool(true));
    m
}

#[cfg(test)]
mod ohm_caps_tests {
    use serde_json::{Value, json};

    /// Ohne angemeldetes Auto steht kein Fahrzeug in der Konfiguration. Ladestart und Wertstufen kann der Kern trotzdem:
    /// sonst gäbe es nie eine Vorplanung, und der erste Plan nach dem Anstecken lüde nur bis zum Mindest-Ladestand.
    #[test]
    fn autofaehigkeiten_ohne_angemeldetes_auto() {
        for cfg in [json!({}), json!({"devices": {"batteries": {"b1": {}}, "electric_vehicles": {}}})] {
            let m = super::ohm_caps(&cfg);
            assert_eq!(m.get("evChargeStart"), Some(&Value::Bool(true)));
            assert_eq!(m.get("evSocValue"), Some(&Value::Bool(true)));
        }
    }
}

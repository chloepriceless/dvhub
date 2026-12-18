//! Steuerbare Last aus der gelernten Lastkurve herausrechnen (Node `managed-load.js` @84694cce).
//!
//! Zwei Regeln: (1) nur bei positiver Bestätigung abziehen – Unbekanntes, Veraltetes, Unlesbares zählt 0;
//! (2) kein stilles Klemmen – würde das Ergebnis negativ, wird gar nicht abgezogen (`implausible_negative`).

use dvhub_config::js::{num, strict_eq, to_number, truthy};
use serde_json::{Value, json};

pub const DEFAULT_FRESHNESS_SECONDS: f64 = 120.0;
pub const DEFAULT_HOME_GEOFENCE: &str = "Zuhause";

/// Node `strictNumber`: `null`, `''`, Wahrheitswerte und Fehlendes → NaN.
fn strict_number(v: Option<&Value>) -> f64 {
    match v {
        None | Some(Value::Null | Value::Bool(_)) => f64::NAN,
        Some(Value::String(s)) if s.is_empty() => f64::NAN,
        x => to_number(x),
    }
}

/// Monotones Alter eines Felds (Node A26 `monoStampAge(box, key, clock)`); `None` = keine Marke → Wanduhr.
pub type MonoAge<'a> = &'a dyn Fn(&str) -> Option<f64>;

fn at_ms(at: &Value) -> f64 {
    match at {
        Value::Number(n) => n.as_f64().map_or(f64::NAN, f64::trunc),
        Value::String(s) => dvhub_types::jsdate::date_parse(s).map_or(f64::NAN, |x| x as f64),
        Value::Bool(b) => f64::from(u8::from(*b)),
        _ => f64::NAN,
    }
}

fn is_fresh(at: Option<&Value>, now_ms: f64, window_s: f64, key: Option<&str>, mono: Option<MonoAge<'_>>) -> bool {
    let Some(at) = at.filter(|a| !a.is_null()) else { return false };
    let ms = at_ms(at);
    if !ms.is_finite() {
        return false;
    }
    let age = match (mono, key) {
        (Some(f), Some(k)) => f(k),
        _ => None,
    }
    .unwrap_or(now_ms - ms);
    age >= -1000.0 && age <= window_s * 1000.0
}

fn ev_share(
    tesla: Option<&Value>,
    updated: Option<&Value>,
    now_ms: f64,
    window: f64,
    home: &Value,
    mono: Option<MonoAge<'_>>,
) -> (f64, &'static str) {
    let Some(t) = tesla.filter(|t| truthy(Some(t))) else { return (0.0, "ev_no_data") };
    let fresh = |k: &str| is_fresh(updated.and_then(|u| u.get(k)), now_ms, window, Some(k), mono);
    if t.get("chargingState") != Some(&json!("Charging")) {
        return (0.0, "ev_not_charging");
    }
    if !fresh("chargingState") {
        return (0.0, "ev_charging_state_stale");
    }
    if !strict_eq(t.get("geofence"), Some(home)) {
        return (0.0, "ev_not_home");
    }
    if !fresh("geofence") {
        return (0.0, "ev_geofence_stale");
    }
    let kw = strict_number(t.get("chargerPower"));
    if !kw.is_finite() || kw <= 0.0 {
        return (0.0, "ev_power_unavailable");
    }
    if !fresh("chargerPower") {
        return (0.0, "ev_power_stale");
    }
    (kw * 1000.0, "ev_applied")
}

fn device_share(devices: Option<&Value>, now_ms: f64, window: f64) -> (f64, Vec<Value>) {
    let mut w = 0.0;
    let mut ids = Vec::new();
    for d in devices.and_then(Value::as_array).into_iter().flatten() {
        if d.get("managed") != Some(&Value::Bool(true)) || d.get("online") != Some(&Value::Bool(true)) {
            continue;
        }
        let p = strict_number(d.get("powerW"));
        if !p.is_finite() || p < 0.0 {
            continue;
        }
        if !is_fresh(d.get("lastSeen"), now_ms, window, None, None) {
            continue;
        }
        w += p;
        ids.push(d.get("id").cloned().unwrap_or(Value::Null));
    }
    (w, ids)
}

/// Node `computeManagedLoad({loadW, tesla, teslaUpdatedAt, devices, nowMs, freshnessSeconds, homeGeofence})`
/// (Eingabe in Node-Form). `mono`: monotones Alter je TeslaMate-Feld (Node `monoNow` + Empfangsmarken).
pub fn compute_managed_load(input: &Value, now_fallback_ms: f64, mono: Option<MonoAge<'_>>) -> Value {
    let raw = strict_number(input.get("loadW"));
    let configured = match input.get("freshnessSeconds") {
        None => DEFAULT_FRESHNESS_SECONDS,
        v => strict_number(v),
    };
    let window = if configured.is_finite() && configured > 0.0 { configured } else { DEFAULT_FRESHNESS_SECONDS };
    let now_ms = match input.get("nowMs") {
        None => now_fallback_ms,
        v => to_number(v),
    };
    let home = input.get("homeGeofence").cloned().unwrap_or_else(|| json!(DEFAULT_HOME_GEOFENCE));
    let tesla = input.get("tesla").filter(|t| !t.is_null());
    let (ev_w, ev_reason) = ev_share(tesla, input.get("teslaUpdatedAt"), now_ms, window, &home, mono);
    let (dev_w, ids) = device_share(input.get("devices"), now_ms, window);
    let managed = ev_w + dev_w;
    let out = |managed: f64, ex: Value, applied: bool, reason: &str, ev: f64, dev: f64, ids: Vec<Value>| json!({"managedW": num(managed), "exManagedW": ex, "applied": applied, "reason": reason, "evW": num(ev), "deviceW": num(dev), "deviceIds": ids});
    if !raw.is_finite() {
        return out(managed, Value::Null, false, "load_unavailable", ev_w, dev_w, ids);
    }
    if managed <= 0.0 {
        return out(0.0, num(raw), false, ev_reason, 0.0, 0.0, Vec::new());
    }
    let candidate = raw - managed;
    if candidate < 0.0 {
        return out(managed, num(raw), false, "implausible_negative", ev_w, dev_w, ids);
    }
    out(managed, num(candidate), true, "applied", ev_w, dev_w, ids)
}

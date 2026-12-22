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

/// Summe der gemessenen Geräte. `plannedAs` nennt das geplante Gerät, zu dem eine Messung gehört: je Gerät zählt nur die erste
/// brauchbare, und jede Messung nur einmal.
fn device_share(devices: Option<&Value>, now_ms: f64, window: f64) -> (f64, Vec<Value>) {
    let mut w = 0.0;
    let mut ids: Vec<Value> = Vec::new();
    let mut measured = Vec::new();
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
        let id = d.get("id").cloned().unwrap_or(Value::Null);
        if let Some(planned) = d.get("plannedAs") {
            if measured.contains(&planned) {
                continue;
            }
            measured.push(planned);
            if ids.contains(&id) {
                continue;
            }
        }
        w += p;
        ids.push(id);
    }
    (w, ids)
}

/// Node `computeManagedLoad({loadW, tesla, teslaUpdatedAt, devices, nowMs, freshnessSeconds, homeGeofence})`
/// (Eingabe in Node-Form). `mono`: monotones Alter je TeslaMate-Feld (Node `monoNow` + Empfangsmarken).
pub fn compute_managed_load(input: &Value, now_fallback_ms: f64, mono: Option<MonoAge<'_>>) -> Value {
    separate_load(input, now_fallback_ms, mono, None)
}

/// Wie [`compute_managed_load`]; `wallbox_w` = frisch gemessene Ladeleistung der Wallbox. Sie gilt statt der ganzen Kilowatt aus
/// TeslaMate, auch mit 0 W: TeslaMate meldet das Ladeende später.
pub fn separate_load(input: &Value, now_fallback_ms: f64, mono: Option<MonoAge<'_>>, wallbox_w: Option<f64>) -> Value {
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
    let (ev_w, ev_reason) = match wallbox_w.filter(|w| w.is_finite() && *w >= 0.0) {
        Some(w) => (w, if w > 0.0 { "ev_applied" } else { "ev_not_charging" }),
        None => ev_share(tesla, input.get("teslaUpdatedAt"), now_ms, window, &home, mono),
    };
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

/// Plant DVhub mit EOS (sonst gibt es keine geplanten Lasten)?
fn eos_plans(cfg: &Value) -> bool {
    cfg.pointer("/optimizer/enabled") == Some(&Value::Bool(true)) && truthy(cfg.pointer("/optimizer/eosProxy/enabled"))
}

/// Plant DVhub das Laden der E-Autos?
pub fn plans_ev(cfg: &Value) -> bool {
    eos_plans(cfg) && cfg.pointer("/optimizer/eosOptimizeEv") == Some(&Value::Bool(true))
}

/// Je von EOS geplantem Gerät die Kennungen, unter denen seine Leistung gemessen wird (die eigene zuerst, dann die der
/// Steckdose, die es schaltet): Haushaltsgeräte mit Laufplan und
/// Heizstäbe, deren Verbrauch auf die Lastprognose kommt (`reserve_heater_load`: nur mit Speichergröße).
pub fn planned_device_ids(cfg: &Value) -> Vec<Vec<String>> {
    if !eos_plans(cfg) {
        return Vec::new();
    }
    let heaters = cfg.pointer("/optimizer/heaterLoadReservation") != Some(&Value::Bool(false));
    let mut ids = Vec::new();
    for d in crate::device_schedulable::load_schedulable_devices(cfg).0 {
        let planned = match d.get("kind").and_then(Value::as_str) {
            Some("deferrable") => true,
            Some("modulating") => {
                heaters && d.pointer("/plan/reserveInForecast") != Some(&Value::Bool(false)) && d.pointer("/plan/capacityWh").is_some()
            }
            _ => false,
        };
        if planned && d.get("enabled") != Some(&Value::Bool(false)) {
            ids.push(
                [d.get("id"), d.pointer("/endpoint/shellyDeviceId")]
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect(),
            );
        }
    }
    ids
}

/// So lange muss das gemessene Laden durchgehend über der Hauslast liegen, bis feststeht: Die Wallbox hängt nicht im
/// gemessenen Hausverbrauch. Länger als jeder Versatz beim Ladeende (evcc-Werte gelten höchstens 90 s).
const OUTSIDE_PROOF_MS: u128 = 180_000;
/// Abstand gegen Messfehler zwischen Wallbox und Hauszähler.
const OUTSIDE_MARGIN_W: f64 = 300.0;
/// So lange gilt der Nachweis (danach wird neu geprüft, z. B. nach einem Umbau).
const OUTSIDE_VALID_MS: i64 = 24 * 3_600_000;
/// Den laufend erneuerten Nachweis so oft in die Datei schreiben (SD-Karten schonen).
const OUTSIDE_SAVE_MS: i64 = 3_600_000;

/// Nachweis, dass die Wallbox nicht im gemessenen Hausverbrauch steckt.
#[derive(Default)]
pub struct OutsideHouse {
    since: Option<std::time::Instant>,
    /// Zeitpunkt des Nachweises und sein Alter damals (nach einem Neustart nicht 0).
    proven: Option<(std::time::Instant, i64)>,
    saved: Option<std::time::Instant>,
    file: Option<std::path::PathBuf>,
}

impl OutsideHouse {
    /// Nachweis aus der Datei des vorigen Laufs. Liegt er in der Zukunft (Uhr verstellt) oder ist er zu alt, gilt er nicht.
    pub fn load(file: std::path::PathBuf, now_ms: i64, mono: std::time::Instant) -> Self {
        let at = dvhub_core::durable::read(&file)
            .ok()
            .and_then(|t| serde_json::from_slice::<Value>(&t).ok())
            .and_then(|v| v["provenAt"].as_i64());
        let age = at.and_then(|t| now_ms.checked_sub(t)).filter(|a| (0..OUTSIDE_VALID_MS).contains(a));
        Self { since: None, proven: age.map(|a| (mono, a)), saved: None, file: Some(file) }
    }

    /// Ohne Datei (nicht schreibbar) gilt der Nachweis eben nur bis zum Neustart.
    fn save(&mut self, now_ms: i64, mono: std::time::Instant) {
        if self.saved.is_some_and(|s| (mono.saturating_duration_since(s).as_millis() as i64) < OUTSIDE_SAVE_MS) {
            return;
        }
        self.saved = Some(mono);
        if let Some(f) = &self.file {
            dvhub_core::durable::later(
                f,
                Some(json!({ "provenAt": now_ms }).to_string().into_bytes()),
                false,
                dvhub_core::durable::Flush::Full,
                |_| (),
            );
        }
    }

    /// Stand nach diesem Messwert; `true` = Laden nicht vom Hausverbrauch abziehen.
    pub fn check(&mut self, load_w: Option<f64>, ev_w: f64, now_ms: i64, mono: std::time::Instant) -> bool {
        match load_w.filter(|l| l.is_finite()) {
            Some(l) if ev_w > l + OUTSIDE_MARGIN_W => {
                let since = *self.since.get_or_insert(mono);
                if mono.saturating_duration_since(since).as_millis() >= OUTSIDE_PROOF_MS {
                    self.proven = Some((mono, 0));
                    self.save(now_ms, mono);
                }
            }
            _ => self.since = None,
        }
        self.proven.is_some_and(|(p, age)| (mono.saturating_duration_since(p).as_millis() as i64).saturating_add(age) < OUTSIDE_VALID_MS)
    }
}

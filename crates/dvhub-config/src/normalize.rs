//! `normalizeConfigInput`, `deepMerge`, `inspectBrokerUrls`, `applyVictronDefaults`,
//! `applyManufacturerProfile` aus config-model.js.

use crate::data;
use crate::js::{self, is_plain, nullish, num, prop, to_js_string, to_number, truthy};
use crate::jspath;
use crate::sanitize::{self, NodeThrow};
use crate::url;
use serde_json::{Map, Value};

/// Ergebnis von `normalizeConfigInput`.
#[derive(Debug, Clone)]
pub struct Normalized {
    pub raw_config: Value,
    pub persisted_config: Value,
    /// `applyVictronDefaults(persistedConfig)` – gilt, wenn kein Herstellerprofil lädt.
    pub effective_config: Value,
    pub warnings: Vec<String>,
    pub violations: Vec<crate::violation::Violation>,
}

/// `deepMerge(base, override)`: Arrays ersetzen, einfache Objekte rekursiv, sonst Ersatz.
/// Ein Schlüssel `__proto__` im Override setzt in JS den Prototyp statt einer Eigenschaft – er
/// taucht im Ergebnis (JSON) nicht auf, darum wird er hier übersprungen.
pub fn deep_merge(base: &Value, over: &Value) -> Value {
    let (Value::Object(b), Value::Object(o)) = (base, over) else {
        return if base.is_object() { base.clone() } else { over.clone() };
    };
    let mut out = b.clone();
    for (k, v) in o {
        if k == "__proto__" {
            continue;
        }
        let merged = match (v, out.get(k)) {
            (Value::Object(_), Some(prev @ Value::Object(_))) => deep_merge(prev, v),
            _ => v.clone(),
        };
        out.insert(k.clone(), merged);
    }
    Value::Object(out)
}

pub fn normalize_config_input(raw_input: &Value, now_ms: i64) -> Result<Normalized, NodeThrow> {
    let defaults = data::defaults();
    let sanitize::Sanitized { raw, mut warnings, violations, derived_public_values } = sanitize::sanitize_raw_config(raw_input, now_ms)?;
    let mut persisted = deep_merge(&defaults, &raw);
    if let Value::Object(p) = &mut persisted {
        // `persistedConfig.referenceData = { ...persistedConfig.referenceData, applicableValueSource: 'public' }`
        if derived_public_values {
            let mut rd = match p.get("referenceData") {
                Some(Value::Object(m)) => m.clone(),
                _ => Map::new(),
            };
            rd.insert("applicableValueSource".into(), Value::String("public".into()));
            p.insert("referenceData".into(), Value::Object(rd));
        }
        match p.get_mut("schedule") {
            Some(Value::Object(s)) => {
                if !matches!(s.get("rules"), Some(Value::Array(_))) {
                    s.insert("rules".into(), Value::Array(vec![]));
                }
            }
            // Array: `schedule.rules = []` wäre für JSON unsichtbar.
            Some(Value::Array(_)) => {}
            // null/Primitiv: Node würfe hier; nach sanitizeRawConfig ist schedule immer ein
            // Objekt oder Array, also unerreichbar.
            _ => {}
        }
        if let Some(Value::Object(e)) = p.get_mut("epex") {
            if truthy(e.get("enabled")) && !truthy(e.get("bzn")) {
                e.insert("bzn".into(), Value::String("DE-LU".into()));
            }
            if !truthy(e.get("priceSource")) {
                e.insert("priceSource".into(), Value::String("dvhub".into()));
            }
            let url_v = e.get("priceApiUrl");
            let url = if truthy(url_v) { to_js_string(url_v) } else { String::new() };
            if is_legacy_price_api(&url) {
                e.insert("priceApiUrl".into(), Value::String("https://dvhub.online".into()));
            }
            if !truthy(e.get("priceApiUrl")) {
                e.insert("priceApiUrl".into(), Value::String("https://dvhub.online".into()));
            }
        }
        warnings.extend(inspect_broker_urls(p));
    }
    let effective = apply_victron_defaults(&persisted, now_ms);
    Ok(Normalized { raw_config: raw, persisted_config: persisted, effective_config: effective, warnings, violations })
}

/// `/^https?:\/\/api\.dvhub\.de\/?$/i`.
pub(crate) fn is_legacy_price_api(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    // Nicht-ASCII kann das Muster ohne u-Flag nicht treffen (to_ascii_lowercase lässt es stehen).
    matches!(l.as_str(), "http://api.dvhub.de" | "http://api.dvhub.de/" | "https://api.dvhub.de" | "https://api.dvhub.de/")
}

const BROKER_URL_PATHS: &[&str] =
    &["victron.mqtt.broker", "victron.mqttCrossCheck.broker", "mqtt.brokerUrl", "forecast.weather.mqtt.brokerUrl"];

/// `inspectBrokerUrls(config)`: warnt, schreibt groß geschriebene Schemata klein zurück.
fn inspect_broker_urls(config: &mut Map<String, Value>) -> Vec<String> {
    let mut warnings = Vec::new();
    for path in BROKER_URL_PATHS {
        let snapshot = Value::Object(std::mem::take(config));
        let value = match jspath::get(&snapshot, path) {
            Some(Value::String(s)) if !js::trim(s).is_empty() => Some(s.clone()),
            _ => None,
        };
        let Value::Object(m) = snapshot else {
            return warnings;
        };
        *config = m;
        let Some(value) = value else { continue };
        let Some(parsed) = url::parse(&value) else {
            let hint = match raw_scheme(&value) {
                Some(s) => format!("Schema „{}://“, {} Zeichen", s.to_ascii_lowercase(), js::utf16_len(&value)),
                None => format!("{} Zeichen, ohne Schema", js::utf16_len(&value)),
            };
            warnings.push(format!("{path}: Broker-URL ist nicht lesbar ({hint}) — erwartet mqtt://host:port"));
            continue;
        };
        let scheme = parsed.scheme;
        // /^([A-Za-z][A-Za-z0-9+.-]*):/ auf dem Rohwert
        if let Some(raw) = leading_scheme(&value)
            && raw != scheme
        {
            let fixed = value.replacen(raw, &scheme, 1);
            jspath::set(config, path, Value::String(fixed));
        }
        if !["mqtt", "mqtts", "ws", "wss"].contains(&scheme.as_str()) {
            warnings.push(format!("{path}: unbekanntes Schema \"{scheme}://\" für Broker-URL — erwartet mqtt(s):// oder ws(s)://"));
            continue;
        }
        let std_port = match scheme.as_str() {
            "mqtt" => Some("1883"),
            "mqtts" => Some("8883"),
            _ => None,
        };
        if let Some(sp) = std_port
            && !parsed.port.is_empty()
            && parsed.port != sp
        {
            warnings.push(format!(
                "{path}: Broker-Port {} ist ungewöhnlich (Standard für {scheme}:// ist {sp}) — Tippfehler möglich?",
                parsed.port
            ));
        }
    }
    warnings
}

/// `/^([A-Za-z][A-Za-z0-9+.-]{0,15}):\/\//`.
fn raw_scheme(v: &str) -> Option<&str> {
    let s = leading_scheme(v)?;
    (s.len() <= 16 && v[s.len()..].starts_with("://")).then_some(s)
}

/// `/^([A-Za-z][A-Za-z0-9+.-]*):/`.
fn leading_scheme(v: &str) -> Option<&str> {
    let b = v.as_bytes();
    if !b.first()?.is_ascii_alphabetic() {
        return None;
    }
    let end = b.iter().position(|c| !(c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.')))?;
    (b[end] == b':').then_some(&v[..end])
}

// ---------------------------------------------------------------------------------------------
// applyVictronDefaults

fn ac_pv_base(v: Option<&Value>) -> Option<i64> {
    // AC_PV_BASE[x]: Eigenschaftsschlüssel ist String(x)
    match to_js_string(v).as_str() {
        _ if v.is_none() => None,
        "output" => Some(808),
        "grid" => Some(811),
        "genset" => Some(814),
        _ => None,
    }
}

/// `applyVictronDefaults(config)` (config-model.js:5479). `now_ms` ersetzt `new Date()` bei den
/// Akku-Ausbaustufen.
pub fn apply_victron_defaults(config: &Value, now_ms: i64) -> Value {
    let mut next = config.clone();
    let Value::Object(n) = &mut next else {
        return next;
    };
    let victron = n.get("victron").filter(|v| truthy(Some(v))).cloned();
    let vic = victron.as_ref();
    let apply = |entry: &mut Value| {
        let Value::Object(e) = entry else { return };
        for key in ["host", "port", "unitId", "timeoutMs"] {
            if !nullish(e.get(key)) {
                continue;
            }
            match prop(vic, key) {
                Some(v) => {
                    e.insert(key.into(), v.clone());
                }
                // `entry.x = undefined`: der Schlüssel verschwindet aus dem JSON.
                None => {
                    e.shift_remove(key);
                }
            }
        }
    };
    if let Some(m) = n.get_mut("meter") {
        apply(m);
    }
    for key in ["points", "controlWrite"] {
        match n.get_mut(key) {
            Some(Value::Object(m)) => m.values_mut().for_each(apply),
            Some(Value::Array(a)) => a.iter_mut().for_each(apply),
            _ => {}
        }
    }
    match n.get_mut("dvControl") {
        Some(Value::Object(m)) => {
            for (k, v) in m.iter_mut() {
                if k != "enabled" && k != "negativePriceProtection" {
                    apply(v);
                }
            }
        }
        Some(Value::Array(a)) => a.iter_mut().for_each(apply),
        _ => {}
    }

    // E14/C11: acPv-Adressen, acPvSource2 und pvCoupling beschreiben das VICTRON-System (GX-Blöcke 808–816).
    // Nur für Profil victron oder einen MQTT-Transport; sonst läse die Zwangsadresse Register 808 am fremden
    // Gerät, und „Nur AC“ schaltete dessen PV-Register ab.
    let is_victron = match n.get("manufacturer") {
        m if truthy(m) => matches!(m, Some(Value::String(s)) if s == "victron"),
        _ => true,
    };
    let is_mqtt = matches!(prop(n.get("victron"), "transport"), Some(Value::String(t)) if t == "mqtt");
    if is_victron || is_mqtt {
        apply_victron_point_model(n);
    }

    if let Some(Value::Object(opt)) = n.get_mut("optimizer")
        && let Some(Value::Array(stages)) = opt.get("batteryStages")
        && !stages.is_empty()
    {
        let derived = resolve_battery_capacity_wh_for_date(stages, &berlin_local_date(now_ms), opt.get("batteryCapacityWh"));
        if let Some(d) = derived
            && d.is_finite()
            && d > 0.0
        {
            opt.insert("batteryCapacityWh".into(), num(d));
        }
    }
    // PV-Anlagen aus userEnergyPricing.pvPlantSet (M34): Größe einer verknüpften Anlage – nur in der wirksamen
    // Konfiguration.
    crate::pv_plants::resolve_pv_plants(&mut next);
    next
}

/// `applyVictronPointModel(next)` (config-model.js:5986 @ 8c0f34ea).
fn apply_victron_point_model(n: &mut Map<String, Value>) {
    let victron_now = n.get("victron").cloned();
    let src1 = prop(victron_now.as_ref(), "acPvSource");
    let base = ac_pv_base(src1).unwrap_or(808);
    let src2 = prop(victron_now.as_ref(), "acPvSource2");
    let base2 = ac_pv_base(src2);
    let active2 = base2.is_some() && !js::strict_eq(src2, src1);
    let coupling = match n.get("pvCoupling") {
        v if truthy(v) => to_js_string(v),
        _ => "ac_dc".into(),
    };
    let coupling = if matches!(n.get("pvCoupling"), Some(Value::String(_))) || !truthy(n.get("pvCoupling")) {
        coupling
    } else {
        // `coupling === 'dc'` vergleicht streng: Nicht-Strings treffen nie.
        String::new()
    };
    if let Some(Value::Object(points)) = n.get_mut("points") {
        let mut set = |name: &str, key: &str, v: Value| {
            if let Some(Value::Object(p)) = points.get_mut(name) {
                p.insert(key.into(), v);
            }
        };
        for (i, name) in ["acPvL1W", "acPvL2W", "acPvL3W"].iter().enumerate() {
            set(name, "address", num((base + i as i64) as f64));
        }
        for (i, name) in ["acPv2L1W", "acPv2L2W", "acPv2L3W"].iter().enumerate() {
            set(name, "enabled", Value::Bool(active2));
            if let (true, Some(b2)) = (active2, base2) {
                set(name, "address", num((b2 + i as i64) as f64));
            }
        }
        if coupling == "dc" {
            for name in ["acPvL1W", "acPvL2W", "acPvL3W", "acPv2L1W", "acPv2L2W", "acPv2L3W"] {
                set(name, "enabled", Value::Bool(false));
            }
        }
        if coupling == "ac" {
            set("pvPowerW", "enabled", Value::Bool(false));
        }
    }
}

/// `resolveBatteryCapacityWhForDate(stages, localDate, fallbackWh)` (battery-stages.js).
pub fn resolve_battery_capacity_wh_for_date(stages: &[Value], local_date: &str, fallback: Option<&Value>) -> Option<f64> {
    let fb = to_number(fallback);
    let fallback = (fb.is_finite() && fb > 0.0).then_some(fb);
    if stages.is_empty() {
        return fallback;
    }
    let start = |s: &Value| prop(Some(s), "startDate").and_then(Value::as_str).map(str::to_string);
    let cap = |s: &Value| to_number(prop(Some(s), "capacityWh"));
    let first = &stages[0];
    if start(first).is_some_and(|d| local_date < d.as_str()) {
        return Some(cap(first));
    }
    let mut matched = first;
    for s in stages {
        if start(s).is_some_and(|d| d.as_str() <= local_date) {
            matched = s;
        } else {
            break;
        }
    }
    Some(cap(matched))
}

/// Kalendertag in Europe/Berlin (EU-Sommerzeit seit 1996: letzter Sonntag im März 01:00 UTC
/// bis letzter Sonntag im Oktober 01:00 UTC).
pub fn berlin_local_date(now_ms: i64) -> String {
    let utc_days = now_ms.div_euclid(86_400_000);
    let (y, _, _) = civil_from_days(utc_days);
    let dst_start = last_sunday_utc_ms(y, 3) + 3_600_000;
    let dst_end = last_sunday_utc_ms(y, 10) + 3_600_000;
    let offset = if now_ms >= dst_start && now_ms < dst_end { 2 } else { 1 } * 3_600_000;
    let (y, m, d) = civil_from_days((now_ms + offset).div_euclid(86_400_000));
    format!("{y:04}-{m:02}-{d:02}")
}

fn last_sunday_utc_ms(y: i64, m: u32) -> i64 {
    let last = days_from_civil(y, m, 31);
    // 1970-01-01 war ein Donnerstag (Wochentag 4, Sonntag = 0)
    let wd = (last + 4).rem_euclid(7);
    (last - wd) * 86_400_000
}

// Kalenderrechnung: eine Quelle in `dvhub_types::tz`.
pub(crate) use dvhub_types::tz::{civil_from_days, days_from_civil};

// ---------------------------------------------------------------------------------------------
// applyManufacturerProfile

/// Register-Ziele der DV-Abregelung unter `dvControl` (die verwalteten `dvControl.*`-Pfade).
pub const DV_CONTROL_TARGET_KEYS: [&str; 3] = ["feedExcessDcPv", "dontFeedExcessAcPv", "zeroFeedIn"];

/// `withoutVictronRegisterMap(config)` (config-model.js:386 @ 8c0f34ea, R-T2.1 / E2): Profil fehlt, ist
/// kaputt oder leer, und der Hersteller ist **nicht** victron → keine Victron-Werkskarte. Lese- und
/// Schreibblöcke leer, keine DV-Ziele, keine Geräteerkennung; Betreiberwerte bleiben stehen.
pub fn without_victron_register_map(config: &Value) -> Value {
    let mut next = config.clone();
    if let Value::Object(n) = &mut next {
        for key in ["meter", "points", "controlWrite"] {
            n.insert(key.into(), Value::Object(Map::new()));
        }
        if let Some(Value::Object(dv)) = n.get_mut("dvControl") {
            for key in DV_CONTROL_TARGET_KEYS {
                dv.shift_remove(key);
            }
        }
        n.shift_remove("identify");
    }
    next
}

/// `applyManufacturerProfile(persistedConfig, manufacturerProfile)` (config-model.js:396 @ 8c0f34ea, peakShavingBuiltin @84694cce).
///
/// E2 (C9): Die Werkskarte aus den Vorgaben ist die **Victron**-Karte. Nur das Victron-Profil erbt sie
/// für Blöcke, die es nicht angibt; für jeden anderen Hersteller gilt ein fehlender Block als leerer
/// Block. Ausnahme `meter` bei `transport = mqtt` (der Zähler kommt dort aus dem MQTT-Cache).
pub fn apply_manufacturer_profile(persisted: &Value, profile: &Value, now_ms: i64) -> Value {
    let mut eff = persisted.clone();
    let empty = Value::Object(Map::new());
    let pv = match persisted.get("victron") {
        Some(v @ Value::Object(_)) => v,
        _ => &empty,
    };
    let prof_v = match profile.get("victron") {
        Some(v @ Value::Object(_)) => v,
        _ => &empty,
    };
    let mut over = Map::new();
    over.insert("host".into(), pv.get("host").filter(|v| !v.is_null()).cloned().unwrap_or(Value::String(String::new())));
    for key in ["alarms", "freezeWatchdog", "mqttCrossCheck"] {
        if is_plain(pv.get(key))
            && let Some(v) = pv.get(key)
        {
            over.insert(key.into(), v.clone());
        }
    }
    for key in ["telemetryMaxAgeMs", "modbusConnectTimeoutMs", "acPvSource", "acPvSource2"] {
        if !nullish(pv.get(key))
            && let Some(v) = pv.get(key)
        {
            over.insert(key.into(), v.clone());
        }
    }
    if let Some(Value::Object(mq)) = pv.get("mqtt") {
        let m: Map<String, Value> =
            mq.iter().filter(|(_, v)| !v.is_null() && v.as_str() != Some("")).map(|(k, v)| (k.clone(), v.clone())).collect();
        if !m.is_empty() {
            over.insert("mqtt".into(), Value::Object(m));
        }
    }
    let Value::Object(e) = &mut eff else {
        return eff;
    };
    let mut victron = deep_merge(prof_v, &Value::Object(over));
    // Rust-eigen: Profile mit langsamer Taktung (SMA, ≥ 10 s je Transfer) geben eine Untergrenze für die Frische der
    // Messwerte vor. Kürzer kann das Gerät nicht liefern; Regeln wie stopSocPct schalteten sonst grundlos ab.
    if let Some(floor) = prof_v.get("telemetryMaxAgeFloorMs").and_then(Value::as_f64).filter(|f| f.is_finite() && *f > 0.0)
        && let Value::Object(v) = &mut victron
    {
        let cur = v.get("telemetryMaxAgeMs").and_then(Value::as_f64).filter(|c| c.is_finite()).unwrap_or(90_000.0);
        if cur < floor {
            v.insert("telemetryMaxAgeMs".into(), prof_v["telemetryMaxAgeFloorMs"].clone());
        }
    }
    e.insert("victron".into(), victron);

    // `(persistedConfig?.manufacturer || 'victron') === 'victron'`
    let inherits_victron_map = match persisted.get("manufacturer") {
        m if truthy(m) => matches!(m, Some(Value::String(s)) if s == "victron"),
        _ => true,
    };
    let block = |key: &str| -> Option<Value> {
        match profile.get(key) {
            Some(v @ Value::Object(_)) => Some(v.clone()),
            _ if inherits_victron_map => None,
            _ => Some(Value::Object(Map::new())),
        }
    };
    let mqtt = matches!(prop(e.get("victron"), "transport"), Some(Value::String(t)) if t == "mqtt");
    let meter = if !profile.get("meter").is_some_and(Value::is_object) && mqtt { None } else { block("meter") };
    for (key, b) in [("meter", meter), ("points", block("points")), ("controlWrite", block("controlWrite"))] {
        if let Some(b) = b {
            e.insert(key.into(), b);
        }
    }
    // FoxESS (Rust-Zusatz): Ohne beide Betreiber-Schalter (echtes `true`) ist der Netz-Sollwert nicht konfiguriert. Sonst hielten
    // Oberfläche, App, Peak Shaving und Netzanschluss-Wächter den Akku für steuerbar, obwohl der Treiber nie schreibt. Der Treiber
    // prüft die Schalter trotzdem vor jedem Write; beim Abschalten im Betrieb gibt der Host den Aktuator frei („deconfigured“).
    let fox_on = ["controlEnabled", "alleinigerSteuerer"].iter().all(|k| prop(persisted.get("foxess"), k) == Some(&Value::Bool(true)));
    if !fox_on
        && let Some(g) = e.get_mut("controlWrite").and_then(|c| c.get_mut("gridSetpointW")).and_then(Value::as_object_mut)
        && g.get("emulate").and_then(Value::as_str) == Some("foxess-h1")
    {
        g.insert("enabled".into(), Value::Bool(false));
    }
    // GoodWe (Rust-Zusatz): dasselbe mit einem Schalter. Der Aktuator bleibt trotzdem angelegt (Rückgabe, Frist je Write).
    let goodwe_on = prop(persisted.get("goodwe"), "controlEnabled") == Some(&Value::Bool(true));
    if !goodwe_on
        && let Some(g) = e.get_mut("controlWrite").and_then(|c| c.get_mut("gridSetpointW")).and_then(Value::as_object_mut)
        && g.get("emulate").and_then(Value::as_str) == Some("goodwe-et")
    {
        g.insert("enabled".into(), Value::Bool(false));
    }
    // identify (Sungrow, T-0422): Geräteerkennung und Schreib-Tor gehören zum Profil – ein Profil ohne den
    // Block hat auch keinen (kein Rest aus config.json).
    match profile.get("identify") {
        Some(v @ Value::Object(_)) => {
            e.insert("identify".into(), v.clone());
        }
        _ => {
            e.shift_remove("identify");
        }
    }
    // peakShavingBuiltin (P5, Christin 24.11.2026): eingebaute Peak-Shaving-Register gehören zum Profil – auch zu
    // Nur-Lese-Profilen (readOnly leert nur controlWrite/dvControl).
    match profile.get("peakShavingBuiltin") {
        Some(v @ Value::Object(_)) => {
            e.insert("peakShavingBuiltin".into(), v.clone());
        }
        _ => {
            e.shift_remove("peakShavingBuiltin");
        }
    }
    if let Some(dv) = block("dvControl") {
        let pdv = persisted.get("dvControl").filter(|v| v.is_object());
        let mut dov = Map::new();
        if let Some(b @ Value::Bool(_)) = prop(pdv, "enabled") {
            dov.insert("enabled".into(), b.clone());
        }
        if let Some(n @ Value::Object(_)) = prop(pdv, "negativePriceProtection") {
            dov.insert("negativePriceProtection".into(), n.clone());
        }
        // Rust-eigen: Ein Profil ohne belegtes Abregel-Register schaltet die Abregelung fest aus (`dvControl.enabled: false`, FoxESS H1,
        // oder `locked`, SMA). Das gilt auch gegen eine gespeicherte Einschaltung (Codex 21.12., P2). Die Negativpreis-Sperre am
        // Netz-Sollwert ist ein eigener Schalter und bleibt unberührt.
        let mut merged = deep_merge(&dv, &Value::Object(dov));
        if (dv.get("enabled") == Some(&Value::Bool(false)) || dv.get("locked") == Some(&Value::Bool(true)))
            && let Value::Object(m) = &mut merged
        {
            m.insert("enabled".into(), Value::Bool(false));
        }
        e.insert("dvControl".into(), merged);
    }
    // C10 Nur-Lese-Profil: keine Schreibziele und keine DV-Abregelung, egal was Profil oder config.json sagen.
    // Sichere Seite: jeder gesetzte Wert außer ausdrücklich `false` (auch "true", 1, 0, "") zählt.
    if !matches!(profile.get("readOnly"), None | Some(Value::Null) | Some(Value::Bool(false))) {
        e.insert("controlWrite".into(), Value::Object(Map::new()));
        e.insert("dvControl".into(), serde_json::json!({ "enabled": false, "negativePriceProtection": { "enabled": false } }));
    }
    apply_victron_defaults(&eff, now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn berlin_datum() {
        // 2026-03-29 01:00 UTC beginnt die Sommerzeit, 2026-10-25 01:00 UTC endet sie.
        assert_eq!(berlin_local_date(1_798_758_000_000 - 1), "2026-12-31"); // 2027-01-01T00:00+01 − 1 ms
        assert_eq!(berlin_local_date(1_798_758_000_000), "2027-01-01");
        assert_eq!(berlin_local_date(1_782_856_800_000), "2026-07-01"); // 2026-06-30T22:00Z
        assert_eq!(berlin_local_date(1_782_856_800_000 - 1), "2026-06-30");
        assert_eq!(berlin_local_date(1_793_487_600_000), "2026-11-01"); // 2026-10-31T23:00Z
    }
}

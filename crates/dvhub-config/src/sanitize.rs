//! `sanitizeRawConfig` (config-model.js) mit allen Schritten in Node-Reihenfolge:
//!
//! 1. Lade-Migrationen: `migrateEosRemoteMode`, `migrateSetpointWatchdog`, `migrateDatenspendeClientType`,
//!    `migrateLegacyPriceApiUrl`, `migrateApplicableValueSource`, `migrateEvWeeklyPlan` ([`crate::ev_weekly`]),
//!    `migratePvTotalKwp`, `migrateSolcastEnabled`
//! 2. `validateConfigSchema`
//! 3. Feld-Pass über `FIELD_DEFINITIONS` (`data/fields.json`)
//! 4. Sondersanierer: `sanitizeScheduleRules`, `sanitizeBatteryStages` (battery-stages.js),
//!    `sanitizeMispelChanges` + `mispel.startDate`, `sanitizeSmallMarketAutomation`,
//!    `sanitizeUserEnergyPricing` (inkl. `sanitizeTariffProvider`), `sanitizeParagraph14aDevices`
//! 5. `resetLegacyPlaceholderRegisters`, `stripManufacturerManagedFields`
//!
//! Wo Node bei einem kaputten Wert eine Ausnahme wirft (z. B. `schedule: 5` → „Cannot create
//! property 'rules' on number '5'“), liefert dies [`NodeThrow`] mit derselben Meldung.

use crate::data;
use crate::js::{self, is_empty_str, is_plain, nullish, num, prop, to_js_string, to_number, truthy};
use crate::jspath;
use crate::violation::{self, Violation};
use serde_json::{Map, Value, json};

/// Node würfe an dieser Stelle (strict mode); die Meldung ist die von V8.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct NodeThrow(pub String);

/// `MANUFACTURER_MANAGED_PATHS` (config-model.js:24 @ 8c0f34ea). Reihenfolge = Reihenfolge der Warnungen.
pub const MANUFACTURER_MANAGED_PATHS: &[&str] = &[
    "meter",
    "points",
    "controlWrite",
    // C5: Geräteerkennung/Schreib-Tor (Sungrow, T-0422) – nur aus dem Profil.
    "identify",
    "dvControl.feedExcessDcPv",
    "dvControl.dontFeedExcessAcPv",
    "dvControl.zeroFeedIn",
    "victron.transport",
    "victron.port",
    "victron.unitId",
    "victron.timeoutMs",
];

const BERLIN: &str = "Europe/Berlin";

fn known_boolean(s: &str) -> Option<bool> {
    let n = js::trim(s).to_lowercase();
    if ["true", "1", "yes", "ja", "on"].contains(&n.as_str()) {
        Some(true)
    } else if ["false", "0", "no", "nein", "off"].contains(&n.as_str()) {
        Some(false)
    } else {
        None
    }
}

/// Grund für unbekannten Text in einem Ja/Nein-Feld.
pub const NOT_A_BOOLEAN: &str = "not a boolean";

/// Grund für einen Steuerschalter (`strictBoolean`), der weder `true` noch `false` ist.
pub const NOT_A_STRICT_BOOLEAN: &str = "not true or false";

/// Ja/Nein-Felder mit Text, den niemand als ja oder nein lesen kann (DA-2), und Steuerschalter mit anderem als `true` oder
/// `false` (D1-5). Nur für das Speichern: beim Laden bliebe
/// sonst eine Box mit so einem Bestandswert nicht mehr beim gewohnten Verhalten.
pub fn boolean_violations(raw: &Value) -> Vec<Violation> {
    let bad = |v: Option<&Value>| matches!(v, Some(Value::String(s)) if !js::trim(s).is_empty() && known_boolean(s).is_none());
    let mut paths: Vec<String> = data::fields().iter().filter(|f| f.kind == "boolean").map(|f| f.path.clone()).collect();
    // Schalter außerhalb der Felddefinition.
    paths.extend(["schedule.smallMarketAutomation.enabled", "userEnergyPricing.usesParagraph14aModule3"].map(String::from));
    for (list, key) in [("schedule.rules", "enabled"), ("userEnergyPricing.periods", "usesParagraph14aModule3")] {
        let n = jspath::get(raw, list).and_then(Value::as_array).map_or(0, Vec::len);
        paths.extend((0..n).map(|i| format!("{list}.{i}.{key}")));
    }
    paths.sort();
    paths.dedup();
    paths.retain(|p| bad(jspath::get(raw, p)));
    let strict = data::fields().iter().filter(|f| f.kind == "strictBoolean").map(|f| f.path.clone());
    let strict = strict.filter(|p| !matches!(jspath::get(raw, p), None | Some(Value::Null | Value::Bool(_))));
    paths
        .into_iter()
        .map(|p| (p, NOT_A_BOOLEAN))
        .chain(strict.map(|p| (p, NOT_A_STRICT_BOOLEAN)))
        .map(|(p, reason)| Violation { value: jspath::get(raw, &p).cloned(), path: p, reason: reason.into(), protected: false })
        .collect()
}

/// `coerceBoolean(value)`.
pub fn coerce_boolean(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => {
            // Unbekannter Text gilt wie in Node als „an“; das Speichern lehnt ihn ab ([`boolean_violations`]).
            known_boolean(s).unwrap_or(!s.is_empty())
        }
        other => truthy(other),
    }
}

fn finite(x: f64) -> bool {
    x.is_finite()
}

fn obj_mut<'a>(m: &'a mut Map<String, Value>, key: &str) -> Option<&'a mut Map<String, Value>> {
    match m.get_mut(key) {
        Some(Value::Object(o)) => Some(o),
        _ => None,
    }
}

/// `scrubStoredPlaceholders(config)` (config-redaction.js:321): „***“ an Geheimnis-Pfaden → ''.
pub fn scrub_stored_placeholders(config: &mut Value) {
    let c = data::constants();
    for path in &c.redacted_paths {
        let parts: Vec<&str> = path.split('.').collect();
        let Some((last, init)) = parts.split_last() else {
            continue;
        };
        if let Some(m) = descend_objects(config, init)
            && m.get(*last).and_then(Value::as_str) == Some(c.redacted.as_str())
        {
            m.insert((*last).to_string(), Value::String(String::new()));
        }
    }
}

fn descend_objects<'a>(v: &'a mut Value, parts: &[&str]) -> Option<&'a mut Map<String, Value>> {
    let Value::Object(m) = v else { return None };
    match parts.split_first() {
        None => Some(m),
        Some((first, rest)) => descend_objects(m.get_mut(*first)?, rest),
    }
}

/// Ergebnis von `sanitizeRawConfig`.
pub struct Sanitized {
    pub raw: Value,
    pub warnings: Vec<String>,
    /// Ungültige Werte, die dabei verloren gingen oder ersetzt wurden (Speichern lehnt sie ab).
    pub violations: Vec<Violation>,
    /// `derivedPublicValues`: `referenceData.applicableValueSource = 'public'` gilt nur in der wirksamen Config.
    pub derived_public_values: bool,
}

/// `sanitizeRawConfig(raw)`; `now_ms` ersetzt `Date.now()` (Zeitstempel der Wochenplan-Umrechnung).
pub fn sanitize_raw_config(input: &Value, now_ms: i64) -> Result<Sanitized, NodeThrow> {
    let mut raw = match input {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    let mut warnings = Vec::new();
    let mut violations = Vec::new();
    // Reihenfolge wie Node (sanitizeRawConfig @84694cce).
    migrate_eos_remote_mode(&mut raw, &mut warnings);
    migrate_setpoint_watchdog(&mut raw);
    migrate_datenspende_client_type(&mut raw);
    migrate_legacy_price_api_url(&mut raw);
    let derived_public_values = derives_public_applicable_values(&mut raw);
    crate::ev_weekly::migrate_ev_weekly_plan(&mut raw, now_ms);
    migrate_pv_total_kwp(&mut raw);
    migrate_solcast_enabled(&mut raw);
    let from = warnings.len();
    validate_config_schema(&mut raw, &mut warnings);
    violations.extend(warnings[from..].iter().filter(|w| violation::is_loss(w)).map(|w| Violation::from_warning(w)));
    guard_protected_sections(&mut raw, &mut warnings, &mut violations);
    field_pass(&mut raw, &mut warnings, &mut violations);
    let from = warnings.len();

    // Paritätsfund aus Rust (Node seit main): `schedule: 5` warf beim Laden. Falscher Typ → Warnung + Vorgabe.
    let s = raw.get("schedule");
    let zero = matches!(s, Some(Value::Number(n)) if n.as_f64() == Some(0.0));
    if !nullish(s) && s != Some(&Value::Bool(false)) && !zero && !is_empty_str(s) && !is_plain(s) {
        let got = if matches!(s, Some(Value::Array(_))) { "array" } else { js::type_of(s) };
        warnings.push(format!("schedule: must be an object (got {got}) — reset to defaults"));
        raw.insert("schedule".into(), Value::Object(Map::new()));
    }
    if !truthy(raw.get("schedule")) {
        raw.insert("schedule".into(), Value::Object(Map::new()));
    }
    if let Some(Value::Object(s)) = raw.get_mut("schedule") {
        let rules = sanitize_schedule_rules(s.get("rules"), &mut warnings);
        s.insert("rules".into(), rules);
    }

    let raw_v = Value::Object(raw);
    let has_stages = jspath::has(&raw_v, "optimizer.batteryStages");
    let has_mispel_changes = jspath::has(&raw_v, "optimizer.mispel.changes");
    let mut raw = match raw_v {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    if has_stages && let Some(opt) = obj_mut(&mut raw, "optimizer") {
        let v = sanitize_battery_stages(opt.get("batteryStages"), &mut warnings);
        opt.insert("batteryStages".into(), v);
    }
    if has_mispel_changes && let Some(m) = jspath::get_obj_mut(&mut raw, "optimizer.mispel") {
        let v = sanitize_mispel_changes(m.get("changes"), &mut warnings);
        m.insert("changes".into(), v);
    }
    if let Some(opt) = obj_mut(&mut raw, "optimizer")
        && opt.contains_key("eosReserveWindows")
    {
        match sanitize_reserve_windows(opt.get("eosReserveWindows"), &mut warnings) {
            Some(v) => opt.insert("eosReserveWindows".into(), v),
            None => opt.shift_remove("eosReserveWindows"),
        };
    }
    if let Some(m) = jspath::get_obj_mut(&mut raw, "optimizer.mispel")
        && m.contains_key("startDate")
    {
        let d = m.get("startDate");
        let ok = matches!(d, Some(Value::Null)) || matches!(d, Some(Value::String(s)) if is_date_parse_ok(s));
        if !ok {
            warnings.push("optimizer.mispel.startDate: must use YYYY-MM-DD — ignored".into());
            m.insert("startDate".into(), Value::Null);
        }
    }
    if let Some(t) = jspath::get_obj_mut(&mut raw, "optimizer.tariff")
        && t.get("feedInValidFrom").is_some_and(|d| !d.as_str().is_some_and(is_calendar_date))
    {
        warnings.push("optimizer.tariff.feedInValidFrom: must use YYYY-MM-DD — ignored".into());
        t.shift_remove("feedInValidFrom");
    }
    if let Some(s) = obj_mut(&mut raw, "schedule")
        && s.contains_key("smallMarketAutomation")
    {
        let v = sanitize_small_market_automation(s.get("smallMarketAutomation"), &mut warnings);
        s.insert("smallMarketAutomation".into(), v);
    }
    if raw.contains_key("userEnergyPricing") {
        let v = sanitize_user_energy_pricing(raw.get("userEnergyPricing"), &mut warnings);
        raw.insert("userEnergyPricing".into(), v);
        crate::pv_plants::sanitize_pv_plant_set(&mut raw, &mut warnings);
    }
    if let Some(p) = obj_mut(&mut raw, "paragraph14a")
        && p.contains_key("devices")
    {
        let v = sanitize_paragraph14a_devices(p.get("devices"), &mut warnings);
        p.insert("devices".into(), v);
    }
    if raw.contains_key("luox") {
        let v = sanitize_luox(raw.get("luox"));
        raw.insert("luox".into(), v);
    }
    violations.extend(warnings[from..].iter().filter(|w| violation::is_loss(w)).map(|w| Violation::from_warning(w)));
    // Ab hier Umstieg alter Stände: kein Eingabefehler.
    reset_legacy_placeholder_registers(&mut raw, &mut warnings);
    strip_manufacturer_managed_fields(&mut raw, &mut warnings);
    Ok(Sanitized { raw: Value::Object(raw), warnings, violations, derived_public_values })
}

// ---------------------------------------------------------------------------------------------
// Migrationen

/// `EOS_REMOTE_MODE_MIGRATION_WARNING` (config-model.js:6670 @ 8c0f34ea).
pub const EOS_REMOTE_MODE_MIGRATION_WARNING: &str = "optimizer.eosProxy.mode: Fernbetrieb im DVhub-Rechendienst gibt es seit 1.0.10 nicht mehr — EOS rechnet wieder auf dieser Box bzw. unter optimizer.eosProxy.url (mit Rust-Kern). Die Umstellung wird mit dem nächsten Speichern der Einstellungen übernommen.";

/// `migrateEosRemoteMode(raw, warnings)` (config-model.js:6671): `remote` (seit 1.0.10 abgeschaltet) und jeder
/// andere unbekannte Modus werden `local`; nur `remote` meldet das.
fn migrate_eos_remote_mode(raw: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let Some(proxy) = jspath::get_obj_mut(raw, "optimizer.eosProxy") else { return };
    // `'mode' in proxy`: auch ein gespeichertes null zählt.
    let Some(mode) = proxy.get("mode").map(|v| v.as_str().map(str::to_string)) else { return };
    if mode.as_deref() == Some("remote") {
        warnings.push(EOS_REMOTE_MODE_MIGRATION_WARNING.into());
    }
    if !matches!(mode.as_deref(), Some("local" | "local-native")) {
        proxy.insert("mode".into(), Value::String("local".into()));
    }
}

/// `migrateLegacyPriceApiUrl(raw)` (config-model.js:6625): vor dem Feld-Pass, sonst verwirft der den alten
/// Wert als „invalid option“.
fn migrate_legacy_price_api_url(raw: &mut Map<String, Value>) {
    let Some(epex) = obj_mut(raw, "epex") else { return };
    let url = epex.get("priceApiUrl");
    let s = if truthy(url) { to_js_string(url) } else { String::new() };
    if crate::normalize::is_legacy_price_api(&s) {
        epex.insert("priceApiUrl".into(), Value::String("https://dvhub.online".into()));
    }
}

/// `derivesPublicApplicableValues(raw)` (config-model.js @84694cce): Wer seine Börsenpreise „Öffentlich“ holt, bekommt
/// ohne eigene Wahl `referenceData.applicableValueSource = 'public'` – aber nur in der wirksamen Config
/// (`normalizeConfigInput`), nie gespeichert: v1.0.11 und älter kennen `referenceData` nicht und lehnten nach einem
/// Rückweg sonst jedes Speichern ab. Ein leer gespeicherter Wert ist keine Wahl und verschwindet aus der Datei.
fn derives_public_applicable_values(raw: &mut Map<String, Value>) -> bool {
    if !matches!(prop(raw.get("epex"), "priceSource"), Some(Value::String(s)) if s == "public") {
        return false;
    }
    let rd = raw.get("referenceData");
    if !nullish(rd) && !is_plain(rd) {
        return false;
    }
    let cur = prop(rd, "applicableValueSource");
    if !nullish(cur) && !is_empty_str(cur) {
        return false;
    }
    if let Some(Value::Object(m)) = raw.get_mut("referenceData") {
        m.shift_remove("applicableValueSource");
    }
    let empty = match raw.get("referenceData") {
        None => false,
        Some(Value::Object(m)) => m.is_empty(),
        Some(_) => true,
    };
    if empty {
        raw.shift_remove("referenceData");
    }
    true
}

/// `migratePvTotalKwp(raw)` (config-model.js:6687): `forecast.pv.totalKwp` = Summe der String-kWp.
fn migrate_pv_total_kwp(raw: &mut Map<String, Value>) {
    let Some(pv) = jspath::get_obj_mut(raw, "forecast.pv") else { return };
    let Some(Value::Array(strings)) = pv.get("strings") else { return };
    if strings.is_empty() {
        return;
    }
    let sum = strings.iter().fold(0.0, |a, s| {
        let k = to_number(prop(Some(s), "kwp"));
        a + if k > 0.0 { k } else { 0.0 }
    });
    let total = to_number(pv.get("totalKwp"));
    let total = if total.is_nan() || total == 0.0 { 0.0 } else { total };
    if sum > 0.0 && (sum - total).abs() > 1e-6 {
        pv.insert("totalKwp".into(), num(dvhub_types::js::math_round(sum * 100.0) / 100.0));
    }
}

/// `migrateSolcastEnabled(raw)` (config-model.js:6719): Key + Site-ID + `false` → `true`, einmal (Marke
/// `enabledHonored`).
fn migrate_solcast_enabled(raw: &mut Map<String, Value>) {
    let Some(sc) = jspath::get_obj_mut(raw, "forecast.solcast") else { return };
    if sc.get("enabledHonored") == Some(&Value::Bool(true)) {
        return;
    }
    let set = |k: &str| matches!(sc.get(k), Some(Value::String(s)) if !js::trim(s).is_empty());
    let off = matches!(sc.get("enabled"), Some(Value::Bool(false))) || sc.get("enabled").and_then(Value::as_str) == Some("false");
    if set("apiKey") && set("siteId") && off {
        sc.insert("enabled".into(), Value::Bool(true));
    }
    sc.insert("enabledHonored".into(), Value::Bool(true));
}

/// `migrateSetpointWatchdog(raw)` (config-model.js:6082).
fn migrate_setpoint_watchdog(raw: &mut Map<String, Value>) {
    let Some(Value::Object(victron)) = raw.get("victron") else {
        return;
    };
    let Some(legacy) = victron.get("setpointWatchdog").cloned() else {
        return;
    };
    if !nullish(raw.get("monitoring")) && !is_plain(raw.get("monitoring")) {
        return;
    }
    if let Some(Value::Object(v)) = raw.get_mut("victron") {
        v.shift_remove("setpointWatchdog");
    }
    let Value::Object(legacy) = legacy else {
        return;
    };
    if nullish(raw.get("monitoring")) {
        raw.insert("monitoring".into(), Value::Object(Map::new()));
    }
    let Some(Value::Object(monitoring)) = raw.get_mut("monitoring") else {
        return;
    };
    let mut target = match monitoring.get("setpointWatchdog") {
        Some(Value::Object(t)) => t.clone(),
        _ => Map::new(),
    };
    for (k, v) in &legacy {
        if k == "holdMs" || k == "holdMinutes" {
            continue;
        }
        if !js::obj_in(&target, k) {
            target.insert(k.clone(), v.clone());
        }
    }
    if !js::obj_in(&target, "holdMinutes") && !js::obj_in(&target, "holdMs") {
        if !nullish(legacy.get("holdMinutes")) {
            target.insert("holdMinutes".into(), legacy.get("holdMinutes").cloned().unwrap_or(Value::Null));
        } else if !nullish(legacy.get("holdMs")) && finite(to_number(legacy.get("holdMs"))) {
            target.insert("holdMinutes".into(), num(to_number(legacy.get("holdMs")) / 60000.0));
        }
    }
    monitoring.insert("setpointWatchdog".into(), Value::Object(target));
}

/// `migrateDatenspendeClientType(raw)`.
fn migrate_datenspende_client_type(raw: &mut Map<String, Value>) {
    if let Some(Value::Object(d)) = raw.get_mut("datenspende")
        && d.get("clientType").and_then(Value::as_str) == Some("dvhub")
    {
        d.insert("clientType".into(), Value::String("victron".into()));
    }
}

// ---------------------------------------------------------------------------------------------
// validateConfigSchema

fn is_finite_int_in_range(v: Option<&Value>, lo: f64, hi: f64) -> bool {
    let n = to_number(v);
    n.is_finite() && n.fract() == 0.0 && n >= lo && n <= hi
}

/// `isValidTimeZone(tz)`: wie `new Intl.DateTimeFormat('en-CA', {timeZone})` in Node 26
/// (Namen aus `data/timezones.json` ohne Groß-/Kleinschreibung, Offsets `±HH[[:]MM]`).
pub fn is_valid_time_zone(tz: Option<&Value>) -> bool {
    let Some(Value::String(s)) = tz else {
        return false;
    };
    if s.is_empty() {
        return false;
    }
    if data::timezones_lower().contains(&s.to_ascii_lowercase()) {
        return true;
    }
    let rest = s.strip_prefix(['+', '-', '\u{2212}']);
    let Some(rest) = rest else { return false };
    let b = rest.as_bytes();
    let two = |i: usize| -> Option<u32> {
        let d = b.get(i..i + 2)?;
        if d.iter().all(u8::is_ascii_digit) { Some(u32::from(d[0] - b'0') * 10 + u32::from(d[1] - b'0')) } else { None }
    };
    let Some(hh) = two(0) else { return false };
    if hh > 23 {
        return false;
    }
    let mm = match b.len() {
        2 => Some(0),
        4 => two(2),
        5 if b[2] == b':' => two(3),
        _ => None,
    };
    mm.is_some_and(|m| m <= 59)
}

fn validate_config_schema(raw: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let defaults = data::defaults();
    let d = |k: &str| defaults.get(k).cloned().unwrap_or(Value::Null);

    if js::obj_in(raw, "httpPort") && !is_finite_int_in_range(raw.get("httpPort"), 1.0, 65535.0) {
        warnings.push(format!(
            "config.httpPort ({}) is not a valid port number — using default {}",
            js::stringify(raw.get("httpPort")),
            to_js_string(Some(&d("httpPort")))
        ));
        raw.insert("httpPort".into(), d("httpPort"));
    }
    if js::obj_in(raw, "httpsPort")
        && !nullish(raw.get("httpsPort"))
        && !is_empty_str(raw.get("httpsPort"))
        && !is_finite_int_in_range(raw.get("httpsPort"), 1.0, 65535.0)
    {
        warnings.push(format!("config.httpsPort ({}) is not a valid port number — HTTPS disabled", js::stringify(raw.get("httpsPort"))));
        raw.shift_remove("httpsPort");
    }
    if js::obj_in(raw, "apiToken") && !nullish(raw.get("apiToken")) && !matches!(raw.get("apiToken"), Some(Value::String(_))) {
        warnings.push(format!(
            "config.apiToken is not a string (got {}) — using empty token (no external auth)",
            js::type_of(raw.get("apiToken"))
        ));
        raw.insert("apiToken".into(), d("apiToken"));
    }
    if js::obj_in(raw, "keepalivePulseSec") {
        let n = to_number(raw.get("keepalivePulseSec"));
        if !(n.is_finite() && n > 0.0) {
            warnings.push(format!(
                "config.keepalivePulseSec ({}) is not a positive number — using default {}",
                js::stringify(raw.get("keepalivePulseSec")),
                to_js_string(Some(&d("keepalivePulseSec")))
            ));
            raw.insert("keepalivePulseSec".into(), d("keepalivePulseSec"));
        }
    }
    for section in ["epex", "optimizer"] {
        if js::obj_in(raw, section) && !nullish(raw.get(section)) && !is_plain(raw.get(section)) {
            warnings.push(format!("config.{section} is not an object (got {}) — section reset to default", js::type_of(raw.get(section))));
            raw.shift_remove(section);
        }
    }
    for section in ["schedule", "epex"] {
        let Some(Value::Object(sec)) = raw.get_mut(section) else {
            continue;
        };
        if js::obj_in(sec, "timezone") && !is_valid_time_zone(sec.get("timezone")) {
            let def = defaults.get(section).and_then(|s| s.get("timezone")).cloned().unwrap_or_else(|| Value::String(BERLIN.into()));
            warnings.push(format!(
                "config.{section}.timezone ({}) is not a valid IANA time zone — using default {}",
                js::stringify(sec.get("timezone")),
                to_js_string(Some(&def))
            ));
            sec.insert("timezone".into(), def);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Feld-Pass

/// Schutzabschnitt mit falschem Typ (`security: "strict"`): Vorgaben mit Warnung statt eines Abschnitts, den niemand
/// lesen kann; das LAN-Vertrauen fällt dabei auf die strengste nutzbare Stufe.
fn guard_protected_sections(raw: &mut Map<String, Value>, warnings: &mut Vec<String>, violations: &mut Vec<Violation>) {
    for section in violation::PROTECTED_SECTIONS {
        let v = raw.get(*section);
        if nullish(v) || is_plain(v) {
            continue;
        }
        let got = if matches!(v, Some(Value::Array(_))) { "array" } else { js::type_of(v) };
        let reason = format!("must be an object (got {got}) — section reset to default");
        warnings.push(format!("{section}: {reason}"));
        violations.push(Violation { path: (*section).into(), value: None, reason, protected: true });
        if *section == "security" {
            let strict = violation::strict_lan_trust(raw);
            raw.insert("security".into(), json!({ "lanTrust": strict }));
        } else {
            raw.shift_remove(*section);
        }
    }
}

fn field_pass(raw: &mut Map<String, Value>, warnings: &mut Vec<String>, violations: &mut Vec<Violation>) {
    for field in data::fields() {
        let path = field.path.as_str();
        let snapshot = Value::Object(std::mem::take(raw));
        let present = jspath::has(&snapshot, path);
        let current = if present { jspath::get(&snapshot, path).cloned() } else { None };
        let Value::Object(m) = snapshot else { return };
        *raw = m;
        if !present {
            continue;
        }
        let cur = current.as_ref();
        let empty_like = nullish(cur) || is_empty_str(cur);
        match field.empty.as_deref() {
            Some("delete") if empty_like => {
                jspath::delete(raw, path);
                continue;
            }
            Some("null") if empty_like => {
                jspath::set(raw, path, Value::Null);
                continue;
            }
            _ => {}
        }
        match field.kind.as_str() {
            "boolean" => jspath::set(raw, path, Value::Bool(coerce_boolean(cur))),
            // Rust-eigen für Beta-Steuerschalter, die Writes freigeben (`foxess.*`, `lgEss.*`, `sma.*`): nur ein
            // echtes JSON-`true` ist an. Ein gesetzter Wert anderen Typs wird `false` mit Warnung (keine Node-Wandlung); ein
            // fehlendes Feld bleibt fehlend.
            "strictBoolean" => {
                if !matches!(cur, Some(Value::Bool(_))) {
                    warnings.push(format!("{path}: only true/false allowed, switched off"));
                }
                jspath::set(raw, path, Value::Bool(cur == Some(&Value::Bool(true))));
            }
            "number" => {
                if nullish(cur) || matches!(cur, Some(Value::String(s)) if js::trim(s).is_empty()) {
                    jspath::delete(raw, path);
                    continue;
                }
                let n = to_number(cur);
                let reason = if !n.is_finite() {
                    "invalid number"
                } else if field.min.is_some_and(|min| n < min) || field.max.is_some_and(|max| n > max) {
                    "out of range"
                } else {
                    jspath::set(raw, path, num(n));
                    continue;
                };
                reject_field(raw, path, cur, reason, violation::number_fallback(field, cur), warnings, violations);
            }
            "select" if path == "manufacturer" => sanitize_manufacturer_id(raw, cur, warnings),
            "select" => {
                let allowed = field.options.as_deref().unwrap_or(&[]);
                let normalized = allowed
                    .iter()
                    .find(|o| js::strict_eq(Some(o), cur))
                    .or_else(|| {
                        let s = to_js_string(cur);
                        allowed.iter().find(|o| to_js_string(Some(o)) == s)
                    })
                    .cloned();
                match normalized {
                    None => {
                        let fallback = violation::select_fallback(raw, field, cur);
                        reject_field(raw, path, cur, "invalid option", fallback, warnings, violations);
                    }
                    Some(v) => jspath::set(raw, path, v),
                }
            }
            "array" => {}
            "stringList" => {
                let list: Vec<Value> = match cur {
                    Some(Value::Array(a)) => a
                        .iter()
                        .map(|v| js::trim(&to_js_string(Some(v))).to_string())
                        .filter(|s| !s.is_empty())
                        .map(Value::String)
                        .collect(),
                    other => {
                        let s = if nullish(other) { String::new() } else { to_js_string(other) };
                        s.split(|c: char| c == ',' || c == ';' || js::is_js_space(c))
                            .filter(|p| !p.is_empty())
                            .map(|p| Value::String(p.to_string()))
                            .collect()
                    }
                };
                jspath::set(raw, path, Value::Array(list));
            }
            _ => {
                let s = if nullish(cur) { String::new() } else { to_js_string(cur) };
                jspath::set(raw, path, Value::String(s));
            }
        }
    }
}

/// Ungültiges Feld: Ersatzwert (nur Schutzgrenzen) oder weg wie in Node, dazu Warnung und Befund. Ein geleertes
/// Auswahlfeld ist kein Eingabefehler, außer es schützt.
fn reject_field(
    raw: &mut Map<String, Value>,
    path: &str,
    cur: Option<&Value>,
    reason: &str,
    fallback: Option<Value>,
    warnings: &mut Vec<String>,
    violations: &mut Vec<Violation>,
) {
    let protected = violation::is_protected(path);
    match fallback {
        Some(v) => {
            warnings.push(format!("{path}: {reason}, protective value {} is used", js::stringify(Some(&v))));
            jspath::set(raw, path, v);
        }
        None => {
            warnings.push(format!("{path}: {reason}, field was reset to default"));
            jspath::delete(raw, path);
        }
    }
    if protected || !(nullish(cur) || is_empty_str(cur)) {
        violations.push(Violation { path: path.into(), value: cur.cloned(), reason: reason.into(), protected });
    }
}

/// `sanitizeManufacturerId(raw, value, warnings)` (config-model.js:6698 @ 8c0f34ea, E1/C8): `manufacturer`
/// wird **nicht** gegen die feste Optionsliste geprüft. Früher setzte der select-Zweig jede unbekannte ID
/// still auf victron zurück – die Victron-Schreibkarte zielte dann auf das fremde Gerät. Jetzt bleibt die
/// ID stehen; ob es das Profil gibt, entscheidet das Laden am hersteller/-Ordner. Nur „leer" heißt Vorgabe.
fn sanitize_manufacturer_id(raw: &mut Map<String, Value>, cur: Option<&Value>, warnings: &mut Vec<String>) {
    let s = if nullish(cur) { String::new() } else { to_js_string(cur) };
    let id = js::trim(&s).to_lowercase();
    if id.is_empty() {
        warnings.push("manufacturer: invalid option, field was reset to default".into());
        jspath::delete(raw, "manufacturer");
        return;
    }
    if !crate::load::is_manufacturer_id(&id) {
        warnings.push(
            "manufacturer: not a valid profile id (a-z, 0-9, - and _) — no manufacturer profile is loaded, device writes stay blocked"
                .into(),
        );
    }
    jspath::set(raw, "manufacturer", Value::String(id));
}

// ---------------------------------------------------------------------------------------------
// Sondersanierer

fn opt_str(v: Option<&Value>) -> Option<Value> {
    (!nullish(v)).then(|| Value::String(to_js_string(v)))
}

/// `sanitizeScheduleRules(value, warnings)`.
fn sanitize_schedule_rules(value: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let Some(Value::Array(items)) = value else {
        return Value::Array(vec![]);
    };
    let mut rules: Vec<Value> = Vec::new();
    for item in items {
        let Value::Object(it) = item else { continue };
        if it.get("source").and_then(Value::as_str) == Some("forecast_optimizer") {
            continue;
        }
        let g = |k: &str| it.get(k);
        let mut next = Map::new();
        let mut value_num = None;
        let mut stop_num = None;
        if let Some(v) = opt_str(g("id")) {
            next.insert("id".into(), v);
        }
        for k in ["target", "start", "end"] {
            if let Some(v) = opt_str(g(k)) {
                next.insert(k.into(), v);
            }
        }
        if !nullish(g("value")) {
            let n = to_number(g("value"));
            value_num = Some(n);
            next.insert("value".into(), num(n));
        }
        if !nullish(g("stopSocPct")) && !is_empty_str(g("stopSocPct")) {
            let n = to_number(g("stopSocPct"));
            stop_num = Some(n);
            next.insert("stopSocPct".into(), num(n));
        }
        // Lade-Vorrang einer DC-Export-Regel (Teileinspeisung); Node verlor ihn beim Speichern und Importieren.
        let reserve = to_number(g("chargeReserveW"));
        if !nullish(g("chargeReserveW")) && !is_empty_str(g("chargeReserveW")) && reserve.is_finite() {
            next.insert("chargeReserveW".into(), num(reserve));
        }
        if !nullish(g("enabled")) {
            next.insert("enabled".into(), Value::Bool(coerce_boolean(g("enabled"))));
        }
        if let Some(v) = opt_str(g("source")) {
            next.insert("source".into(), v);
        }
        if !nullish(g("autoManaged")) {
            next.insert("autoManaged".into(), Value::Bool(coerce_boolean(g("autoManaged"))));
        }
        for k in ["displayTone", "activeDate"] {
            if let Some(v) = opt_str(g(k)) {
                next.insert(k.into(), v);
            }
        }
        for k in ["slotTs", "slotEndTs"] {
            if !nullish(g(k)) {
                next.insert(k.into(), num(to_number(g(k))));
            }
        }
        let label = || {
            let id = next.get("id");
            if truthy(id) { to_js_string(id) } else { rules.len().to_string() }
        };
        if value_num.is_some_and(|n| !n.is_finite()) {
            warnings.push(format!("schedule.rules.{}: value ignored because it is not numeric", label()));
            continue;
        }
        if stop_num.is_some_and(|n| !n.is_finite()) {
            warnings.push(format!("schedule.rules.{}: stopSocPct ignored because it is not numeric", label()));
            next.shift_remove("stopSocPct");
        }
        rules.push(Value::Object(next));
    }
    Value::Array(rules)
}

/// `isIsoDateOnly` aus battery-stages.js: Muster und echtes Kalenderdatum.
fn is_calendar_date(s: &str) -> bool {
    if !is_ymd_pattern(s) {
        return false;
    }
    let (y, m, d) = ymd(s);
    (1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m)
}

fn is_ymd_pattern(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn ymd(s: &str) -> (i64, u32, u32) {
    (s[0..4].parse().unwrap_or(0), s[5..7].parse().unwrap_or(0), s[8..10].parse().unwrap_or(0))
}

use dvhub_types::tz::days_in_month;

/// `/^\d{4}-\d{2}-\d{2}$/.test(d) && !isNaN(Date.parse(`${d}T00:00:00Z`))` – V8 nimmt jeden
/// Tag 01–31 in jedem Monat an (2026-02-30 gilt), Monat 01–12.
fn is_date_parse_ok(s: &str) -> bool {
    if !is_ymd_pattern(s) {
        return false;
    }
    let (_, m, d) = ymd(s);
    (1..=12).contains(&m) && (1..=31).contains(&d)
}

/// Höchstzahl der Reserve-Fenster (Rust-eigen): reicht für zwölf Monate mal Tag/Abend und einzelne Tage.
const MAX_RESERVE_WINDOWS: usize = 64;

/// `HH:MM` wie `eos_ohmrakel::hhmm` (Leerraum außen erlaubt, Stunde 0–23, Minute 0–59).
fn reserve_hhmm(v: Option<&Value>) -> bool {
    let Some((h, m)) = v.and_then(Value::as_str).and_then(|s| s.trim().split_once(':')) else { return false };
    matches!((h.parse::<i64>(), m.parse::<i64>()), (Ok(h), Ok(m)) if (0..24).contains(&h) && (0..60).contains(&m))
}

/// Ganze Zahl in `lo..=hi` aus Zahl oder Zahltext (`"3"`); `Err` = ungültig, `Ok(None)` = fehlt/leer.
fn reserve_int(v: Option<&Value>, lo: i64, hi: i64) -> Result<Option<i64>, ()> {
    let x = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => return Ok(None),
        Some(Value::String(s)) => s.trim().parse::<f64>().map_err(|_| ())?,
        Some(Value::Number(n)) => n.as_f64().ok_or(())?,
        Some(_) => return Err(()),
    };
    if x.fract() != 0.0 || !(lo as f64..=hi as f64).contains(&x) {
        return Err(());
    }
    Ok(Some(x as i64))
}

/// Ein Reserve-Fenster prüfen (`{start, end, dayOfWeek?, month?, date?, value?}`, OHMRAKEL `ValueTimeWindow`): Zahltext
/// wird Zahl, leere Zusatzfelder fallen weg, andere Schlüssel bleiben.
fn sanitize_reserve_window(v: &Value) -> Result<Value, &'static str> {
    let Value::Object(src) = v else { return Err("must be an object") };
    if !reserve_hhmm(src.get("start")) || !reserve_hhmm(src.get("end")) {
        return Err("start and end must use HH:MM");
    }
    let mut out = src.clone();
    const BAD_DAY: &str = "dayOfWeek must be 0 (Monday) to 6 (Sunday)";
    match src.get("dayOfWeek") {
        // OHM nimmt ohne `locale` nur englische Namen (`resolve.rs` `ReserveIn::windows`).
        Some(Value::String(s))
            if ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"].contains(&s.to_lowercase().as_str()) => {}
        d @ (None | Some(Value::Null | Value::Number(_) | Value::String(_))) => match reserve_int(d, 0, 6).map_err(|_| BAD_DAY)? {
            Some(day) => {
                out.insert("dayOfWeek".into(), Value::from(day));
            }
            None => {
                out.shift_remove("dayOfWeek");
            }
        },
        Some(_) => return Err(BAD_DAY),
    }
    match reserve_int(src.get("month"), 1, 12).map_err(|_| "month must be 1 to 12")? {
        Some(m) => out.insert("month".into(), Value::from(m)),
        None => out.shift_remove("month"),
    };
    match src.get("date") {
        None | Some(Value::Null) => {
            out.shift_remove("date");
        }
        Some(Value::String(s)) if s.trim().is_empty() => {
            out.shift_remove("date");
        }
        Some(Value::String(s)) if is_calendar_date(s.trim()) => {
            out.insert("date".into(), Value::String(s.trim().to_string()));
        }
        Some(_) => return Err("date must be a calendar day YYYY-MM-DD"),
    }
    // Der Kern verlangt, dass Datum, Monat und Wochentag am selben Starttag passen; sonst gälte das Fenster nie.
    if let Some(Value::String(d)) = out.get("date") {
        let (y, m, day) = ymd(d);
        if out.get("month").and_then(Value::as_u64).is_some_and(|x| x != u64::from(m)) {
            return Err("month does not match date, window would never apply");
        }
        // 0 = Montag; 1970-01-01 war ein Donnerstag (3).
        let weekday = (dvhub_types::tz::days_from_civil(y, m, day) + 3).rem_euclid(7);
        let names = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
        let want = match out.get("dayOfWeek") {
            Some(Value::Number(n)) => n.as_i64(),
            Some(Value::String(s)) => names.iter().position(|x| *x == s.to_lowercase()).map(|i| i as i64),
            _ => None,
        };
        if want.is_some_and(|w| w != weekday) {
            return Err("dayOfWeek does not match date, window would never apply");
        }
    }
    let value = match src.get("value") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(s.trim().parse::<f64>().map_err(|_| "value must be 0 to 100 %")?),
        Some(Value::Number(n)) => n.as_f64(),
        Some(_) => return Err("value must be 0 to 100 %"),
    };
    match value {
        Some(p) if !(finite(p) && (0.0..=100.0).contains(&p)) => return Err("value must be 0 to 100 %"),
        Some(p) => out.insert("value".into(), num(p)),
        None => out.shift_remove("value"),
    };
    Ok(Value::Object(out))
}

/// `optimizer.eosReserveWindows` (Rust-eigen, A-P09-2): Liste gültiger Fenster in ihrer Reihenfolge (sie ist der
/// Vorrang), höchstens [`MAX_RESERVE_WINDOWS`]; ungültige mit Warnung verworfen. `None` = Feld entfernen.
fn sanitize_reserve_windows(value: Option<&Value>, warnings: &mut Vec<String>) -> Option<Value> {
    const PREFIX: &str = "optimizer.eosReserveWindows";
    let items = match value {
        None | Some(Value::Null) => return None,
        Some(Value::Array(items)) => items,
        Some(_) => {
            warnings.push(format!("{PREFIX}: must be a list, field was removed"));
            return None;
        }
    };
    let mut out = Vec::new();
    for (index, entry) in items.iter().enumerate() {
        if out.len() == MAX_RESERVE_WINDOWS {
            warnings.push(format!("{PREFIX}: at most {MAX_RESERVE_WINDOWS} windows, the rest was ignored"));
            break;
        }
        match sanitize_reserve_window(entry) {
            Ok(w) => out.push(w),
            Err(why) => warnings.push(format!("{PREFIX}.{index}: {why}, window ignored")),
        }
    }
    Some(Value::Array(out))
}

/// `sanitizeBatteryStages(value, warnings)` (battery-stages.js).
pub fn sanitize_battery_stages(value: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let Some(Value::Array(items)) = value else {
        return Value::Array(vec![]);
    };
    let mut normalized: Vec<Map<String, Value>> = Vec::new();
    for (index, entry) in items.iter().enumerate() {
        let Value::Object(e) = entry else {
            warnings.push(format!("optimizer.batteryStages.{index}: invalid entry ignored"));
            continue;
        };
        let id = if nullish(e.get("id")) || is_empty_str(e.get("id")) { format!("stage-{}", index + 1) } else { to_js_string(e.get("id")) };
        let label = if nullish(e.get("label")) { String::new() } else { to_js_string(e.get("label")) };
        let start = if nullish(e.get("startDate")) { String::new() } else { to_js_string(e.get("startDate")) };
        let cap = to_number(e.get("capacityWh"));
        if !is_calendar_date(&start) {
            warnings.push(format!("optimizer.batteryStages.{id}: startDate must use YYYY-MM-DD"));
            continue;
        }
        if !cap.is_finite() || cap <= 0.0 {
            warnings.push(format!("optimizer.batteryStages.{id}: capacityWh must be a positive number"));
            continue;
        }
        let mut next = Map::new();
        next.insert("id".into(), Value::String(id));
        next.insert("label".into(), Value::String(label));
        next.insert("startDate".into(), Value::String(start));
        next.insert("capacityWh".into(), num(cap));
        normalized.push(next);
    }
    // Stabile Sortierung; Daten sind geprüftes ASCII (localeCompare = Bytevergleich).
    normalized.sort_by(|a, b| str_of(a, "startDate").cmp(str_of(b, "startDate")));
    let mut accepted: Vec<Map<String, Value>> = Vec::new();
    for stage in normalized {
        if let Some(prev) = accepted.last()
            && str_of(prev, "startDate") == str_of(&stage, "startDate")
        {
            warnings.push(format!(
                "optimizer.batteryStages.{}: duplicate startDate {} (kept {})",
                str_of(&stage, "id"),
                str_of(&stage, "startDate"),
                str_of(prev, "id")
            ));
            continue;
        }
        accepted.push(stage);
    }
    Value::Array(accepted.into_iter().map(Value::Object).collect())
}

fn str_of<'a>(m: &'a Map<String, Value>, k: &str) -> &'a str {
    m.get(k).and_then(Value::as_str).unwrap_or("")
}

/// `sanitizeMispelChanges(value, warnings)`.
fn sanitize_mispel_changes(value: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let Some(Value::Array(items)) = value else {
        return Value::Array(vec![]);
    };
    let mut by_date: Vec<(String, Value)> = Vec::new();
    for (index, entry) in items.iter().enumerate() {
        let date_v = prop(Some(entry), "date");
        let date = if truthy(date_v) { to_js_string(date_v) } else { String::new() };
        if !is_date_parse_ok(&date) {
            warnings.push(format!("optimizer.mispel.changes.{index}: date must use YYYY-MM-DD — entry ignored"));
            continue;
        }
        // pos(v): leer → null, gültig > 0 → Zahl, sonst undefined (Warnung, dann null)
        let pos = |v: Option<&Value>| -> Option<Option<f64>> {
            if nullish(v) || is_empty_str(v) {
                return Some(None);
            }
            let n = to_number(v);
            if n.is_finite() && n > 0.0 { Some(Some(n)) } else { None }
        };
        let kwp = pos(prop(Some(entry), "kwp"));
        let storage = pos(prop(Some(entry), "storageKwh"));
        if kwp.is_none() || storage.is_none() {
            warnings.push(format!("optimizer.mispel.changes.{index}: kwp/storageKwh must be > 0 — value ignored"));
        }
        let label_v = prop(Some(entry), "label");
        let label = if truthy(label_v) { to_js_string(label_v) } else { String::new() };
        let to_v = |x: Option<Option<f64>>| x.flatten().map_or(Value::Null, num);
        let rec = json!({
            "date": date,
            "label": js::utf16_prefix(&label, 80),
            "kwp": to_v(kwp),
            "storageKwh": to_v(storage),
        });
        if let Some(slot) = by_date.iter_mut().find(|(d, _)| *d == date) {
            slot.1 = rec;
        } else {
            by_date.push((date, rec));
        }
    }
    by_date.sort_by(|a, b| a.0.cmp(&b.0));
    Value::Array(by_date.into_iter().map(|(_, v)| v).collect())
}

fn to_finite_number(v: Option<&Value>, fallback: Option<f64>) -> Option<f64> {
    let n = to_number(v);
    if n.is_finite() { Some(n) } else { fallback }
}

/// `sanitizeSmallMarketAutomation(value, warnings)`.
fn sanitize_small_market_automation(value: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let Some(Value::Object(src)) = value else {
        return Value::Object(Map::new());
    };
    let mut next = src.clone();
    if !nullish(next.get("enabled")) {
        let b = coerce_boolean(next.get("enabled"));
        next.insert("enabled".into(), Value::Bool(b));
    }
    for k in ["searchWindowStart", "searchWindowEnd"] {
        if let Some(v) = opt_str(next.get(k)) {
            next.insert(k.into(), v);
        }
    }
    for key in ["targetSlotCount", "maxDischargeW", "minSocPct", "aggressivePremiumPct"] {
        if nullish(next.get(key)) || is_empty_str(next.get(key)) {
            continue;
        }
        let n = to_number(next.get(key));
        if !n.is_finite() {
            warnings.push(format!("schedule.smallMarketAutomation.{key}: invalid number, field was reset"));
            next.shift_remove(key);
            continue;
        }
        next.insert(key.into(), num(n));
    }
    if !nullish(next.get("batteryCapacityKwh")) && !is_empty_str(next.get("batteryCapacityKwh")) {
        match to_finite_number(next.get("batteryCapacityKwh"), None) {
            Some(n) if n > 0.0 => {
                next.insert("batteryCapacityKwh".into(), num(n));
            }
            _ => {
                warnings.push("schedule.smallMarketAutomation.batteryCapacityKwh: invalid number, field was reset".into());
                next.shift_remove("batteryCapacityKwh");
            }
        }
    }
    if !nullish(next.get("inverterEfficiencyPct")) && !is_empty_str(next.get("inverterEfficiencyPct")) {
        let n = to_number(next.get("inverterEfficiencyPct"));
        if !n.is_finite() {
            warnings.push("schedule.smallMarketAutomation.inverterEfficiencyPct: invalid number, field was reset".into());
            next.shift_remove("inverterEfficiencyPct");
        } else {
            let v = to_finite_number(next.get("inverterEfficiencyPct"), Some(85.0)).unwrap_or(85.0);
            next.insert("inverterEfficiencyPct".into(), num(v.clamp(1.0, 100.0)));
        }
    }
    let mut location = match next.get("location") {
        Some(Value::Object(l)) => l.clone(),
        _ => Map::new(),
    };
    if let Some(v) = opt_str(location.get("label")) {
        location.insert("label".into(), v);
    }
    for key in ["latitude", "longitude"] {
        if nullish(location.get(key)) || is_empty_str(location.get(key)) {
            continue;
        }
        let n = to_number(location.get(key));
        if !n.is_finite() {
            warnings.push(format!("schedule.smallMarketAutomation.location.{key}: invalid number, field was reset"));
            location.shift_remove(key);
            continue;
        }
        location.insert(key.into(), num(n));
    }
    next.insert("location".into(), Value::Object(location));
    let stages = sanitize_sma_stages(next.get("stages"), warnings);
    next.insert("stages".into(), stages);
    Value::Object(next)
}

fn sanitize_sma_stages(value: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let Some(Value::Array(items)) = value else {
        return Value::Array(vec![]);
    };
    let mut out = Vec::new();
    for (index, entry) in items.iter().enumerate() {
        let Value::Object(e) = entry else {
            warnings.push(format!("schedule.smallMarketAutomation.stages.{index}: invalid entry ignored"));
            continue;
        };
        let mut next = Map::new();
        for key in ["dischargeW", "dischargeSlots", "cooldownW", "cooldownSlots"] {
            if nullish(e.get(key)) || is_empty_str(e.get(key)) {
                continue;
            }
            let n = to_number(e.get(key));
            if !n.is_finite() {
                warnings.push(format!("schedule.smallMarketAutomation.stages.{index}.{key}: invalid number, field was reset"));
                continue;
            }
            next.insert(key.into(), num(n));
        }
        out.push(Value::Object(next));
    }
    Value::Array(out)
}

/// `roundCtKwh(value)`: `Math.round((Number(value || 0) + EPSILON) * 100) / 100`.
fn round_ct_kwh(x: f64) -> f64 {
    let base = if x == 0.0 || x.is_nan() { 0.0 } else { x };
    dvhub_types::js::math_round((base + f64::EPSILON) * 100.0) / 100.0
}

fn sanitize_pricing_number_field(target: &mut Map<String, Value>, key: &str, prefix: &str, warnings: &mut Vec<String>) {
    if nullish(target.get(key)) || is_empty_str(target.get(key)) {
        return;
    }
    let n = to_number(target.get(key));
    if n.is_finite() {
        target.insert(key.into(), num(n));
    } else {
        // Node setzt erst NaN und löscht dann – Position bleibt dabei bedeutungslos.
        warnings.push(format!("{prefix}.{key}: invalid number, field was reset"));
        target.shift_remove(key);
    }
}

fn sanitize_dynamic_components(value: Option<&Value>, warnings: &mut Vec<String>, prefix: &str) -> Map<String, Value> {
    let mut next = match value {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    for key in ["energyMarkupCtKwh", "gridChargesCtKwh", "leviesAndFeesCtKwh", "vatPct"] {
        sanitize_pricing_number_field(&mut next, key, prefix, warnings);
    }
    // Rust-eigen: Aufschlag auf den Börsenpreis in Prozent (0–100, fehlt = 0); nie Pflichtfeld.
    sanitize_pricing_number_field(&mut next, "energyMarkupPct", prefix, warnings);
    if next.get("energyMarkupPct").map(|v| to_number(Some(v))).is_some_and(|n| !(0.0..=100.0).contains(&n)) {
        warnings.push(format!("{prefix}.energyMarkupPct: out of range, field was reset"));
        next.shift_remove("energyMarkupPct");
    }
    next
}

fn sanitize_pricing_costs(value: Option<&Value>, warnings: &mut Vec<String>, prefix: &str) -> Map<String, Value> {
    let mut next = match value {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    for key in ["pvCtKwh", "batteryBaseCtKwh", "batteryLossMarkupPct"] {
        sanitize_pricing_number_field(&mut next, key, prefix, warnings);
    }
    next
}

fn sanitize_windows(value: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let mut out = Map::new();
    for id in ["window1", "window2", "window3"] {
        let entry = match prop(value, id) {
            Some(e @ Value::Object(_)) if is_plain(value) => Some(e),
            _ => None,
        };
        let g = |k: &str| prop(entry, k);
        let s_or_empty = |v: Option<&Value>| {
            if nullish(v) { String::new() } else { to_js_string(v) }
        };
        let price = if nullish(g("priceCtKwh")) || is_empty_str(g("priceCtKwh")) {
            Value::Null
        } else {
            let n = to_number(g("priceCtKwh"));
            if n.is_finite() {
                num(n)
            } else {
                warnings.push(format!("userEnergyPricing.module3Windows.{id}.priceCtKwh: invalid number, field was reset"));
                Value::Null
            }
        };
        out.insert(
            id.into(),
            json!({
                "enabled": coerce_boolean(g("enabled")),
                "label": s_or_empty(g("label")),
                "start": s_or_empty(g("start")),
                "end": s_or_empty(g("end")),
                "priceCtKwh": price,
            }),
        );
    }
    Value::Object(out)
}

/// `sanitizeBaseFeeEurMonth(value, path, warnings)`: Grundgebühr je Monat (brutto €); leer/ungültig/negativ = null.
fn sanitize_base_fee_eur_month(value: Option<&Value>, path: &str, warnings: &mut Vec<String>) -> Value {
    if nullish(value) || is_empty_str(value) {
        return Value::Null;
    }
    let n = to_number(value);
    if !n.is_finite() || n < 0.0 {
        warnings.push(format!("{path}: invalid number, field was reset"));
        return Value::Null;
    }
    num(n)
}

fn is_iso_date_regex(v: &str) -> bool {
    is_ymd_pattern(v)
}

/// Höchstzahl zeitvariabler Bänder je Tarif (A-P14-22).
const MAX_TIME_BANDS: usize = 24;
/// Über diesem Bandpreis (ct/kWh brutto) warnt der Sanitizer (Tippfehler), behält den Wert aber.
const TIME_BAND_PRICE_WARN_CT: f64 = 99.0;

/// `HH:MM` (genau zwei Ziffern, Leerraum/BOM außen erlaubt) → normalisierte Zeichenkette; `allow_24` für das Bandende.
fn band_hhmm(v: Option<&Value>, allow_24: bool) -> Option<(String, u32)> {
    let s = v?.as_str()?.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if allow_24 && s == "24:00" {
        return Some((s.to_string(), 1440));
    }
    let (h, m) = s.split_once(':')?;
    if h.len() != 2 || m.len() != 2 || !h.bytes().all(|b| b.is_ascii_digit()) || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (hh, mm): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (hh <= 23 && mm <= 59).then(|| (s.to_string(), hh * 60 + mm))
}

/// Liste ganzer Zahlen in `lo..=hi`, sortiert und ohne Doppelte; leer oder fremd = `None`.
fn band_int_set(v: &Value, lo: u64, hi: u64) -> Option<Vec<Value>> {
    let a = v.as_array().filter(|a| !a.is_empty())?;
    let mut out: Vec<u64> = Vec::with_capacity(a.len());
    for x in a {
        let f = x.as_f64().filter(|f| f.fract() == 0.0)?;
        if f < lo as f64 || f > hi as f64 {
            return None;
        }
        out.push(f as u64);
    }
    out.sort_unstable();
    out.dedup();
    Some(out.into_iter().map(Value::from).collect())
}

/// Ein Band prüfen (`Err` = Grund für die Warnung).
fn sanitize_time_band(index: usize, v: &Value, path: &str, warnings: &mut Vec<String>) -> Result<Value, &'static str> {
    let Value::Object(e) = v else { return Err("invalid entry") };
    let (start, start_min) = band_hhmm(e.get("start"), false).ok_or("start must use HH:MM")?;
    let (end, end_min) = band_hhmm(e.get("end"), true).ok_or("end must use HH:MM or 24:00")?;
    if start_min == end_min {
        return Err("start and end must differ (whole day: 00:00 to 24:00)");
    }
    if start_min % 15 != 0 || end_min % 15 != 0 {
        return Err("start and end must lie on a quarter hour");
    }
    // Nur Zahl oder Zahl als Text: `false`, `[]`, Leerraum wären nach JS 0 (kostenloser Strom), `true` 1.
    let price = match e.get("priceCtKwh") {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(p @ Value::String(t)) if !js::trim(t).is_empty() => to_number(Some(p)),
        _ => f64::NAN,
    };
    if !price.is_finite() {
        return Err("priceCtKwh must be a number");
    }
    let mut out = Map::new();
    let id = if nullish(e.get("id")) || is_empty_str(e.get("id")) { format!("band-{}", index + 1) } else { to_js_string(e.get("id")) };
    out.insert("id".into(), Value::String(id));
    out.insert("label".into(), Value::String(if nullish(e.get("label")) { String::new() } else { to_js_string(e.get("label")) }));
    out.insert("start".into(), Value::String(start));
    out.insert("end".into(), Value::String(end));
    out.insert("priceCtKwh".into(), num(price));
    for (key, lo, hi, msg) in [("days", 1, 7, "days must list 1 (Monday) to 7 (Sunday)"), ("months", 1, 12, "months must list 1 to 12")] {
        if let Some(v) = e.get(key).filter(|v| !v.is_null()) {
            out.insert(key.into(), Value::Array(band_int_set(v, lo, hi).ok_or(msg)?));
        }
    }
    if price > TIME_BAND_PRICE_WARN_CT {
        warnings.push(format!("{path}.priceCtKwh: above {TIME_BAND_PRICE_WARN_CT} ct/kWh, please check"));
    }
    Ok(Value::Object(out))
}

/// `timeBands` (Rust-eigen, A-P14-22): Liste gültiger Bänder, höchstens 24; ungültige mit Warnung verworfen.
/// `None` = Feld entfernen (keine Liste).
fn sanitize_time_bands(value: &Value, prefix: &str, warnings: &mut Vec<String>) -> Option<Value> {
    let Value::Array(items) = value else {
        warnings.push(format!("{prefix}: must be a list, field was removed"));
        return None;
    };
    let mut out = Vec::new();
    for (index, entry) in items.iter().enumerate() {
        if out.len() == MAX_TIME_BANDS {
            warnings.push(format!("{prefix}: at most {MAX_TIME_BANDS} bands, the rest was ignored"));
            break;
        }
        let path = format!("{prefix}.{index}");
        match sanitize_time_band(index, entry, &path, warnings) {
            Ok(b) => out.push(b),
            Err(why) => warnings.push(format!("{path}: {why}, band ignored")),
        }
    }
    Some(Value::Array(out))
}

/// `timeBands` eines Tarifs in `next` übernehmen: nur im Modus `fixed`, sonst mit Warnung entfernt; `null` = weg.
fn apply_time_bands(next: &mut Map<String, Value>, src: Option<&Value>, fixed: bool, prefix: &str, warnings: &mut Vec<String>) {
    let Some(v) = src.filter(|v| !v.is_null()) else {
        next.shift_remove("timeBands");
        return;
    };
    if !fixed {
        warnings.push(format!("{prefix}: time bands only apply to mode fixed, field was removed"));
        next.shift_remove("timeBands");
        return;
    }
    match sanitize_time_bands(v, prefix, warnings) {
        Some(b) => {
            next.insert("timeBands".into(), b);
        }
        None => {
            next.shift_remove("timeBands");
        }
    }
}

fn sanitize_periods(value: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let Some(Value::Array(items)) = value else {
        return Value::Array(vec![]);
    };
    let mut normalized: Vec<Map<String, Value>> = Vec::new();
    for (index, entry) in items.iter().enumerate() {
        let Value::Object(e) = entry else {
            warnings.push(format!("userEnergyPricing.periods.{index}: invalid entry ignored"));
            continue;
        };
        let s_or_empty = |v: Option<&Value>| {
            if nullish(v) { String::new() } else { to_js_string(v) }
        };
        let id =
            if nullish(e.get("id")) || is_empty_str(e.get("id")) { format!("period-{}", index + 1) } else { to_js_string(e.get("id")) };
        let start = s_or_empty(e.get("startDate"));
        let end = s_or_empty(e.get("endDate"));
        let mode = s_or_empty(e.get("mode"));
        let mut next = Map::new();
        next.insert("id".into(), Value::String(id.clone()));
        next.insert("label".into(), Value::String(s_or_empty(e.get("label"))));
        next.insert("startDate".into(), Value::String(start.clone()));
        next.insert("endDate".into(), Value::String(end.clone()));
        next.insert("mode".into(), Value::String(mode.clone()));
        if !is_iso_date_regex(&start) || !is_iso_date_regex(&end) {
            warnings.push(format!("userEnergyPricing.periods.{id}: startDate and endDate must use YYYY-MM-DD"));
            continue;
        }
        if start > end {
            warnings.push(format!("userEnergyPricing.periods.{id}: startDate must be on or before endDate"));
            continue;
        }
        if !["fixed", "dynamic", "provider"].contains(&mode.as_str()) {
            warnings.push(format!("userEnergyPricing.periods.{id}: mode must be fixed, dynamic or provider"));
            continue;
        }
        if mode == "fixed" {
            let v = e.get("fixedGrossImportCtKwh");
            let n = if nullish(v) || is_empty_str(v) { None } else { Some(to_number(v)) };
            match n {
                Some(x) if x.is_finite() => {
                    next.insert("fixedGrossImportCtKwh".into(), num(x));
                }
                _ => {
                    warnings.push(format!("userEnergyPricing.periods.{id}.fixedGrossImportCtKwh: required numeric value for fixed mode"));
                    continue;
                }
            }
        }
        let dc_prefix = format!("userEnergyPricing.periods.{id}.dynamicComponents");
        if mode == "provider" && !nullish(e.get("dynamicComponents")) {
            let dc = sanitize_dynamic_components(e.get("dynamicComponents"), warnings, &dc_prefix);
            next.insert("dynamicComponents".into(), Value::Object(dc));
        }
        if mode == "dynamic" {
            let dc = sanitize_dynamic_components(e.get("dynamicComponents"), warnings, &dc_prefix);
            let complete =
                ["energyMarkupCtKwh", "gridChargesCtKwh", "leviesAndFeesCtKwh", "vatPct"].iter().all(|k| to_number(dc.get(*k)).is_finite());
            next.insert("dynamicComponents".into(), Value::Object(dc));
            if !complete {
                warnings.push(format!("{dc_prefix}: all dynamic fields are required"));
                continue;
            }
        }
        if !nullish(e.get("baseFeeEurMonth")) && !is_empty_str(e.get("baseFeeEurMonth")) {
            let fee =
                sanitize_base_fee_eur_month(e.get("baseFeeEurMonth"), &format!("userEnergyPricing.periods.{id}.baseFeeEurMonth"), warnings);
            if !fee.is_null() {
                next.insert("baseFeeEurMonth".into(), fee);
            }
        }
        if !nullish(e.get("usesParagraph14aModule3")) {
            next.insert("usesParagraph14aModule3".into(), Value::Bool(coerce_boolean(e.get("usesParagraph14aModule3"))));
        }
        if !nullish(e.get("module3Windows")) {
            next.insert("module3Windows".into(), sanitize_windows(e.get("module3Windows"), warnings));
        }
        if e.contains_key("timeBands") {
            let prefix = format!("userEnergyPricing.periods.{id}.timeBands");
            apply_time_bands(&mut next, e.get("timeBands"), mode == "fixed", &prefix, warnings);
        }
        if !nullish(e.get("costs")) {
            let c = sanitize_pricing_costs(e.get("costs"), warnings, &format!("userEnergyPricing.periods.{id}.costs"));
            next.insert("costs".into(), Value::Object(c));
        }
        normalized.push(next);
    }
    normalized
        .sort_by(|a, b| str_of(a, "startDate").cmp(str_of(b, "startDate")).then_with(|| str_of(a, "endDate").cmp(str_of(b, "endDate"))));
    let mut accepted: Vec<Map<String, Value>> = Vec::new();
    for period in normalized {
        if let Some(prev) = accepted.last()
            && str_of(&period, "startDate") <= str_of(prev, "endDate")
        {
            warnings.push(format!("userEnergyPricing.periods.{}: overlap with {}", str_of(&period, "id"), str_of(prev, "id")));
            continue;
        }
        accepted.push(period);
    }
    Value::Array(accepted.into_iter().map(Value::Object).collect())
}

fn sanitize_tariff_provider(value: Option<&Value>) -> Value {
    let src = if is_plain(value) { value } else { None };
    let str_trim = |v: Option<&Value>| {
        if nullish(v) { String::new() } else { js::trim(&to_js_string(v)).to_string() }
    };
    let c = data::constants();
    let name = match prop(src, "name") {
        Some(Value::String(s)) if c.provider_names.contains(s) => s.clone(),
        _ => String::new(),
    };
    let basis = match prop(src, "priceBasis") {
        Some(Value::String(s)) if c.price_bases.contains(s) => s.clone(),
        _ => "gross_total".to_string(),
    };
    let tibber = prop(src, "tibber");
    let lb = prop(src, "lichtblick");
    let contract = to_number(prop(lb, "contractId"));
    let password = prop(lb, "password");
    json!({
        "name": name,
        "priceBasis": basis,
        "tibber": { "token": str_trim(prop(tibber, "token")), "homeId": str_trim(prop(tibber, "homeId")) },
        "lichtblick": {
            "email": str_trim(prop(lb, "email")),
            "password": if nullish(password) { String::new() } else { to_js_string(password) },
            "contractId": if contract.is_finite() && contract.fract() == 0.0 && contract > 0.0 { num(contract) } else { Value::Null },
        }
    })
}

/// `sanitizeUserEnergyPricing(value, warnings)`.
fn sanitize_user_energy_pricing(value: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let Some(Value::Object(src)) = value else {
        return value.cloned().unwrap_or(Value::Null);
    };
    let mut next = src.clone();
    if let Some(v) = opt_str(next.get("mode")) {
        next.insert("mode".into(), v);
    }
    if !nullish(next.get("fixedGrossImportCtKwh")) && !is_empty_str(next.get("fixedGrossImportCtKwh")) {
        let n = to_number(next.get("fixedGrossImportCtKwh"));
        if n.is_finite() {
            next.insert("fixedGrossImportCtKwh".into(), num(n));
        } else {
            warnings.push("userEnergyPricing.fixedGrossImportCtKwh: invalid number, field was reset".into());
            next.shift_remove("fixedGrossImportCtKwh");
        }
    }
    // Vergleichs-Festpreis für die Historie (1.0.11): leer = automatisch.
    let cmp_v = next.get("comparisonFixedCtKwh");
    let cmp = if nullish(cmp_v) || is_empty_str(cmp_v) {
        Value::Null
    } else {
        let cmp = to_number(cmp_v);
        if !cmp.is_finite() || cmp < 0.0 {
            warnings.push("userEnergyPricing.comparisonFixedCtKwh: invalid number, field was reset".into());
            Value::Null
        } else {
            num(cmp)
        }
    };
    next.insert("comparisonFixedCtKwh".into(), cmp);
    // Standard-Tarif gilt ab (T1, Christin 23.11.2026): leer = null.
    let vf_v = next.get("validFrom");
    let vf = if nullish(vf_v) || is_empty_str(vf_v) {
        Value::Null
    } else {
        let s = to_js_string(vf_v);
        if is_iso_date_regex(&s) {
            Value::String(s)
        } else {
            warnings.push("userEnergyPricing.validFrom: must use YYYY-MM-DD, field was reset".into());
            Value::Null
        }
    };
    next.insert("validFrom".into(), vf);
    // Grundgebühren (T5): Zahl ≥ 0 oder null.
    for key in ["baseFeeEurMonth", "comparisonFixedBaseFeeEurMonth"] {
        let v = sanitize_base_fee_eur_month(next.get(key), &format!("userEnergyPricing.{key}"), warnings);
        next.insert(key.into(), v);
    }
    if !nullish(next.get("usesParagraph14aModule3")) {
        let b = coerce_boolean(next.get("usesParagraph14aModule3"));
        next.insert("usesParagraph14aModule3".into(), Value::Bool(b));
    }
    if next.contains_key("timeBands") {
        let fixed = matches!(next.get("mode"), None | Some(Value::Null)) || next.get("mode").and_then(Value::as_str) == Some("fixed");
        let src = next.get("timeBands").cloned();
        apply_time_bands(&mut next, src.as_ref(), fixed, "userEnergyPricing.timeBands", warnings);
    }
    let periods = sanitize_periods(next.get("periods"), warnings);
    next.insert("periods".into(), periods);
    let plants = crate::pv_plants::sanitize_pv_plants(next.get("pvPlants"), warnings);
    next.insert("pvPlants".into(), plants);
    let dv = to_number(next.get("dvCostMonthlyEur"));
    next.insert("dvCostMonthlyEur".into(), num(if dv.is_finite() && dv >= 0.0 { round_ct_kwh(dv) } else { 8.50 }));
    let dc = sanitize_dynamic_components(next.get("dynamicComponents"), warnings, "userEnergyPricing.dynamicComponents");
    next.insert("dynamicComponents".into(), Value::Object(dc));
    let w = sanitize_windows(next.get("module3Windows"), warnings);
    next.insert("module3Windows".into(), w);
    let costs = sanitize_pricing_costs(next.get("costs"), warnings, "userEnergyPricing.costs");
    next.insert("costs".into(), Value::Object(costs));
    let provider = sanitize_tariff_provider(next.get("provider"));
    next.insert("provider".into(), provider);
    Value::Object(next)
}

/// `sanitizeParagraph14aDevices(list, warnings)`.
fn sanitize_paragraph14a_devices(list: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let Some(Value::Array(items)) = list else {
        warnings.push("paragraph14a.devices: keine Liste — verworfen".into());
        return Value::Array(vec![]);
    };
    const KINDS: &[&str] = &["ladepunkt", "waermepumpe", "klima", "speicher"];
    let mut out = Vec::new();
    for (i, d) in items.iter().enumerate() {
        let dv = Some(d);
        let power = dvhub_types::js::math_round(to_number(prop(dv, "powerW")));
        let kind = prop(dv, "kind").and_then(Value::as_str).filter(|k| KINDS.contains(k));
        let ok = truthy(dv) && kind.is_some() && power > 0.0 && power <= 1_000_000.0;
        if !ok {
            warnings.push(format!("paragraph14a.devices[{i}]: ungültiges Gerät — verworfen"));
            continue;
        }
        let fallback = format!("manual-{}", i + 1);
        let id_v = prop(dv, "id");
        let id_src = if truthy(id_v) { to_js_string(id_v) } else { fallback.clone() };
        let cleaned: String = id_src.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').take(40).collect();
        let name_v = prop(dv, "name");
        let name = if truthy(name_v) { to_js_string(name_v) } else { String::new() };
        out.push(json!({
            "id": if cleaned.is_empty() { fallback } else { cleaned },
            "name": js::utf16_prefix(&name, 60),
            "kind": kind.unwrap_or_default(),
            "powerW": num(power),
            "control": if prop(dv, "control").and_then(Value::as_str) == Some("direct") { "direct" } else { "ems" },
        }));
    }
    out.truncate(50);
    Value::Array(out)
}

// ---------------------------------------------------------------------------------------------
// Platzhalter-Register und Herstellerpfade

fn is_legacy_placeholder(entry: Option<&Value>) -> bool {
    let Some(Value::Object(e)) = entry else {
        return false;
    };
    let n0 = |k: &str| {
        if nullish(e.get(k)) || is_empty_str(e.get(k)) { 0.0 } else { to_number(e.get(k)) }
    };
    let signed = coerce_boolean(Some(e.get("signed").filter(|v| !v.is_null()).unwrap_or(&Value::Bool(false))));
    let fc = if nullish(e.get("fc")) || is_empty_str(e.get("fc")) { None } else { Some(to_number(e.get("fc"))) };
    let s_trim = |k: &str| {
        if nullish(e.get(k)) { String::new() } else { js::trim(&to_js_string(e.get(k))).to_string() }
    };
    let allow0 = if nullish(e.get("allowAddressZero")) { false } else { coerce_boolean(e.get("allowAddressZero")) };
    n0("address") == 0.0
        && n0("quantity") == 0.0
        && n0("scale") == 0.0
        && n0("offset") == 0.0
        && !signed
        && fc.is_none_or(|f| f == 0.0)
        && s_trim("writeType").is_empty()
        && s_trim("wordOrder").is_empty()
        && !allow0
}

fn reset_legacy_placeholder_registers(raw: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let mut reset = |raw: &mut Map<String, Value>, path: &str| -> bool {
        let snapshot = Value::Object(std::mem::take(raw));
        let hit = is_legacy_placeholder(jspath::get(&snapshot, path));
        let Value::Object(m) = snapshot else {
            return false;
        };
        *raw = m;
        if !hit {
            return false;
        }
        jspath::delete(raw, path);
        warnings.push(format!("{path}: legacy placeholder register was reset to default"));
        true
    };
    reset(raw, "controlWrite.gridSetpointW");
    reset(raw, "controlWrite.chargeCurrentA");
    reset(raw, "controlWrite.minSocPct");
    reset(raw, "controlWrite.maxDischargeW");
    let feed = reset(raw, "dvControl.feedExcessDcPv");
    let ac = reset(raw, "dvControl.dontFeedExcessAcPv");
    let neg = "dvControl.negativePriceProtection.gridSetpointW";
    if feed || ac {
        let snapshot = Value::Object(std::mem::take(raw));
        let zero = to_number(jspath::get(&snapshot, neg)) == 0.0;
        let Value::Object(m) = snapshot else { return };
        *raw = m;
        if zero {
            jspath::delete(raw, neg);
            warnings.push(format!("{neg}: legacy placeholder register was reset to default"));
        }
    }
}

fn strip_manufacturer_managed_fields(raw: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    for path in MANUFACTURER_MANAGED_PATHS {
        let snapshot = Value::Object(std::mem::take(raw));
        let present = jspath::has(&snapshot, path);
        let Value::Object(m) = snapshot else { return };
        *raw = m;
        if !present {
            continue;
        }
        jspath::delete(raw, path);
        warnings.push(format!("{path}: managed by manufacturer profile and ignored in config.json"));
    }
}

/// `sanitizeLuox(value)` (config-model.js:6493 @ 8c0f34ea): feste Form, Vertragsnummern nur
/// `/^[A-Za-z0-9][A-Za-z0-9-]{0,40}$/` (sonst leer), Partner-Umgebung nur `test`/`prod`.
fn sanitize_luox(value: Option<&Value>) -> Value {
    let empty = Map::new();
    let src = match value {
        Some(Value::Object(m)) => m,
        _ => &empty,
    };
    let s = |v: Option<&Value>| if nullish(v) { String::new() } else { js::trim(&to_js_string(v)).to_string() };
    let raw_s = |v: Option<&Value>| if nullish(v) { String::new() } else { to_js_string(v) };
    let contract = |v: Option<&Value>| {
        let t = s(v);
        let b = t.as_bytes();
        let ok = b.first().is_some_and(u8::is_ascii_alphanumeric)
            && b.len() <= 41
            && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-');
        if ok { t } else { String::new() }
    };
    let flag = |v: Option<&Value>| Value::Bool(prop(v, "enabled") == Some(&Value::Bool(true)));
    let p = match src.get("partner") {
        Some(Value::Object(m)) => m,
        _ => &empty,
    };
    json!({
        "email": s(src.get("email")),
        "password": raw_s(src.get("password")),
        "consumerContractId": contract(src.get("consumerContractId")),
        "producerContractId": contract(src.get("producerContractId")),
        "endCustomerPrice": { "enabled": flag(src.get("endCustomerPrice")) },
        "dvSync": { "enabled": flag(src.get("dvSync")) },
        "partner": {
            "enabled": p.get("enabled") == Some(&Value::Bool(true)),
            "environment": if p.get("environment").and_then(Value::as_str) == Some("test") { "test" } else { "prod" },
            "clientId": s(p.get("clientId")),
            "clientSecret": raw_s(p.get("clientSecret")),
            "userId": s(p.get("userId")),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reserve-Felder des OHMRAKEL-Kerns – fehlen = aus, gültig bleibt, ungültig wird entfernt.
    #[test]
    fn ohm_reserve_felder() {
        let s = |v: Value| sanitize_raw_config(&v, 0).expect("ok");
        let r = s(serde_json::json!({"optimizer": {}}));
        assert!(r.raw["optimizer"].get("eosReserveSocPct").is_none() && r.raw["optimizer"].get("eosReserveWindows").is_none());
        let win = serde_json::json!([{"start": "06:00", "end": "22:00", "dayOfWeek": 0}]);
        let r = s(serde_json::json!({"optimizer": {"eosReserveSocPct": "30", "eosReserveWindows": win}}));
        assert_eq!(r.raw["optimizer"]["eosReserveSocPct"], serde_json::json!(30));
        assert_eq!(r.raw["optimizer"]["eosReserveWindows"], win);
        let r = s(serde_json::json!({"optimizer": {"eosReserveSocPct": 130}}));
        assert!(r.raw["optimizer"].get("eosReserveSocPct").is_none(), "außerhalb 0–100 → Feld weg");
        assert!(r.warnings.iter().any(|w| w.starts_with("optimizer.eosReserveSocPct")));
        let r = s(serde_json::json!({"optimizer": {"eosReserveSocPct": ""}}));
        assert!(r.raw["optimizer"].get("eosReserveSocPct").is_none(), "leer = aus");
        for (price, kept) in [("0", true), ("12.5", true), ("-1", false), ("NaN", false), ("", false)] {
            let r = s(serde_json::json!({"optimizer": {"eosReserveValueCtKwh": price}}));
            assert_eq!(r.raw["optimizer"].get("eosReserveValueCtKwh").is_some(), kept, "{price}");
        }
        // Entferntes Feld (Glätten des Netzladen, 18.12.2026): alte Konfigurationen laden weiter, ohne Warnung.
        let r = s(serde_json::json!({"optimizer": {"eosChargeEqualizeCtKwh": "0.5"}}));
        assert!(!r.warnings.iter().any(|w| w.contains("eosChargeEqualizeCtKwh")), "{:?}", r.warnings);
        for (mode, kept) in [("soft", true), ("window", true), ("load_margin", true), ("fest", false)] {
            let r = s(serde_json::json!({"optimizer": {"eosReserveMode": mode}}));
            assert_eq!(r.raw["optimizer"].get("eosReserveMode").is_some(), kept, "{mode}");
        }
    }

    /// Ein Fenster, dessen Datum nicht zu Monat oder Wochentag passt, gälte nie: mit Warnung verworfen.
    #[test]
    fn ohm_reserve_fenster_widerspruechliches_datum() {
        let r = sanitize_raw_config(
            &serde_json::json!({"optimizer": {"eosReserveWindows": [
                {"start": "00:00", "end": "00:00", "date": "2027-02-25", "month": 2, "dayOfWeek": 3},
                {"start": "00:00", "end": "00:00", "date": "2027-02-25", "month": 3},
                {"start": "00:00", "end": "00:00", "date": "2027-02-25", "dayOfWeek": 4},
                {"start": "00:00", "end": "00:00", "date": "2027-02-25", "dayOfWeek": "thursday"},
                {"start": "00:00", "end": "00:00", "date": "2027-02-25", "dayOfWeek": "friday"},
            ]}}),
            0,
        )
        .expect("ok");
        let kept: Vec<Value> = r.raw["optimizer"]["eosReserveWindows"].as_array().expect("Liste").clone();
        assert_eq!(kept.len(), 2, "{kept:?}");
        for i in [1, 2, 4] {
            let p = format!("optimizer.eosReserveWindows.{i}:");
            assert!(r.warnings.iter().any(|w| w.starts_with(&p)), "{p} {:?}", r.warnings);
        }
    }

    /// Reserve-Fenster mit eigenem Prozentwert, Monat und Datum (OHMRAKEL `ValueTimeWindow`): gültige Fenster bleiben
    /// (Zahltext wird Zahl, leere Felder fallen weg), ungültige fallen mit Warnung weg, die Reihenfolge bleibt.
    #[test]
    fn ohm_reserve_fenster_wert_monat_datum() {
        let s = |v: Value| sanitize_raw_config(&v, 0).expect("ok");
        let r = s(serde_json::json!({"optimizer": {"eosReserveWindows": [
            {"start": "00:00", "end": "00:00", "month": 1, "value": 40},
            {"start": "06:00", "end": "22:00", "month": "3", "value": "10", "dayOfWeek": 6},
            {"start": "00:00", "end": "00:00", "date": "2027-02-25", "value": 20.5},
            {"start": "17:00", "end": "22:00", "value": "", "month": "", "date": ""},
            {"start": "00:00", "end": "00:00", "dayOfWeek": "sunday"},
            {"start": "00:00", "end": "00:00", "dayOfWeek": "6"},
            {"start": "00:00", "end": "00:00", "dayOfWeek": ""},
            {"start": "00:00", "end": "00:00", "dayOfWeek": null},
            {"start": "00:00", "end": "00:00", "month": 13},
            {"start": "00:00", "end": "00:00", "month": 2.5},
            {"start": "00:00", "end": "00:00", "value": 101},
            {"start": "00:00", "end": "00:00", "value": -1},
            {"start": "00:00", "end": "00:00", "value": "viel"},
            {"start": "00:00", "end": "00:00", "date": "2027-02-30"},
            {"start": "00:00", "end": "00:00", "date": "25.02.2027"},
            {"start": "00:00", "end": "00:00", "dayOfWeek": 7},
            {"start": "00:00", "end": "00:00", "dayOfWeek": "Montag"},
            {"start": "25:00", "end": "00:00"},
            {"start": "06:00"},
            "06:00-22:00",
        ]}}));
        assert_eq!(
            r.raw["optimizer"]["eosReserveWindows"],
            serde_json::json!([
                {"start": "00:00", "end": "00:00", "month": 1, "value": 40},
                {"start": "06:00", "end": "22:00", "month": 3, "value": 10, "dayOfWeek": 6},
                {"start": "00:00", "end": "00:00", "date": "2027-02-25", "value": 20.5},
                {"start": "17:00", "end": "22:00"},
                {"start": "00:00", "end": "00:00", "dayOfWeek": "sunday"},
                {"start": "00:00", "end": "00:00", "dayOfWeek": 6},
                {"start": "00:00", "end": "00:00"},
                {"start": "00:00", "end": "00:00"},
            ])
        );
        for i in 8..=19 {
            let p = format!("optimizer.eosReserveWindows.{i}:");
            assert!(r.warnings.iter().any(|w| w.starts_with(&p) && w.ends_with("window ignored")), "{p} {:?}", r.warnings);
        }
        // Noch einmal: nichts ändert sich, keine Warnung.
        let again = s(r.raw.clone());
        assert_eq!(again.raw["optimizer"]["eosReserveWindows"], r.raw["optimizer"]["eosReserveWindows"]);
        assert!(!again.warnings.iter().any(|w| w.starts_with("optimizer.eosReserveWindows")), "{:?}", again.warnings);
        // Keine Liste → Feld weg mit Warnung; null → still weg.
        let r = s(serde_json::json!({"optimizer": {"eosReserveWindows": {"start": "06:00"}}}));
        assert!(r.raw["optimizer"].get("eosReserveWindows").is_none());
        assert!(r.warnings.iter().any(|w| w.starts_with("optimizer.eosReserveWindows:")));
        let r = s(serde_json::json!({"optimizer": {"eosReserveWindows": null}}));
        assert!(r.raw["optimizer"].get("eosReserveWindows").is_none());
        // Höchstens 64 Fenster.
        let many: Vec<Value> = (0..70).map(|_| serde_json::json!({"start": "06:00", "end": "22:00"})).collect();
        let r = s(serde_json::json!({"optimizer": {"eosReserveWindows": many}}));
        assert_eq!(r.raw["optimizer"]["eosReserveWindows"].as_array().map(Vec::len), Some(64));
        assert!(r.warnings.iter().any(|w| w.contains("at most 64")));
    }

    #[test]
    fn zeitzonen_wie_intl() {
        // Werte aus `new Intl.DateTimeFormat('en-CA', {timeZone})` in Node 26 (export-data.mjs offsetProbe).
        for (tz, ok) in [
            ("Europe/Berlin", true),
            ("europe/BERLIN", true),
            ("Europe/Berln", false),
            ("+01", true),
            ("+0100", true),
            ("-05:30", true),
            ("\u{2212}01:00", true),
            ("+23:59", true),
            ("+24:00", false),
            ("+23:60", false),
            ("+1", false),
            ("+010", false),
            ("", false),
            ("UTC", true),
        ] {
            assert_eq!(is_valid_time_zone(Some(&Value::String(tz.into()))), ok, "{tz}");
        }
    }
}

//! Kennungsprobe E10: `services/inverter/identity-probe.js` @ 8c0f34ea, nur lesen und anzeigen.
//!
//! Antwortet an der Anlagen-Verbindung das Gerät, für das die Registerkarte gilt? Je Prüfung eine Lesung mit genau
//! einer Bedingung (`equals`, `range`, `prefix`). „passt nicht“ blendet die Werte aus `hideOnMismatch` aus (leer statt
//! falsch, [`crate::poller`]); keine Wirkung auf Writes oder das Schreibtor. Fehlertexte und Meldungen wörtlich wie Node.

use crate::point_read::{self, Conf, decode_point_regs};
use crate::poller::RegisterSource;
use dvhub_config::js::{is_js_space, number_to_string, stringify, to_js_string, trim, utf16_len};
use serde::Serialize;
use serde_json::{Map, Value};

pub const IDENTITY_PROBE_DEFAULT_EVERY_MS: i64 = 600_000;
pub const IDENTITY_PROBE_RETRY_MS: i64 = 60_000;
const MIN_EVERY_MS: f64 = 60_000.0;
const MAX_EVERY_MS: f64 = 86_400_000.0;
const MAX_CHECKS: usize = 8;
const MAX_STRING_REGISTERS: f64 = 64.0;

/// Meldung für einen ausgeblendeten Wert (`identityHiddenReason`).
pub const HIDDEN_REASON: &str = "Kennungsprobe passt nicht — Wert ausgeblendet statt womöglich falsch (Hinweis im Status)";

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Equals(Vec<f64>),
    Range(f64, f64),
    Prefix(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub label: String,
    pub fc: u8,
    pub address: u16,
    pub unit_id: Option<u8>,
    pub kind: Kind,
    pub quantity: u16,
    /// Dekoder-Config für Zahlen (`{ quantity, scale: 1, offset: 0, readType?, wordOrder?, signed? }`).
    pub decode: Conf,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub checks: Vec<Check>,
    pub hide_on_mismatch: Vec<String>,
    pub every_ms: i64,
}

fn is_finite_number(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// JS `Number.isInteger(v)` für einen JSON-Wert.
fn js_int(v: Option<&Value>) -> Option<f64> {
    is_finite_number(v).filter(|x| x.fract() == 0.0)
}

fn normalize_check(raw: &Value, i: usize) -> Result<Check, String> {
    let w = format!("checks[{i}]");
    let Value::Object(r) = raw else { return Err(format!("{w} muss ein Objekt sein")) };
    let address = r.get("address");
    let Some(addr) = point_read::is_address(address) else {
        return Err(format!("{w}.address {} ist keine Registeradresse", to_js_string(address)));
    };
    let fc = match r.get("fc").and_then(Value::as_f64) {
        Some(x) if x == 3.0 || x == 4.0 => x as u8,
        _ => return Err(format!("{w}.fc muss 3 oder 4 sein (ist {})", stringify(r.get("fc")))),
    };
    let unit_id = match r.get("unitId") {
        None => None,
        Some(v) => match js_int(Some(v)).filter(|x| (0.0..=255.0).contains(x)) {
            Some(x) => Some(x as u8),
            None => return Err(format!("{w}.unitId {} ist keine Unit-ID", to_js_string(Some(v)))),
        },
    };
    let kinds = ["equals", "range", "prefix"].iter().filter(|k| r.contains_key(**k)).count();
    if kinds != 1 {
        return Err(format!("{w} braucht genau eine Bedingung: equals, range oder prefix"));
    }
    let label = match r.get("label") {
        Some(Value::String(s)) if !trim(s).is_empty() => trim(s).to_string(),
        _ => format!("Register {addr}"),
    };
    if let Some(p) = r.get("prefix") {
        let prefix = match p {
            Value::String(s) if !s.is_empty() => s.clone(),
            _ => return Err(format!("{w}.prefix muss ein nicht leerer Text sein")),
        };
        let Some(q) = js_int(r.get("quantity")).filter(|q| (1.0..=MAX_STRING_REGISTERS).contains(q)) else {
            return Err(format!("{w}.quantity (Register des Texts, 1…64) fehlt oder ist ungültig"));
        };
        if utf16_len(&prefix) as f64 > q * 2.0 {
            return Err(format!("{w}.prefix ist länger als {} Register", number_to_string(q)));
        }
        return Ok(Check { label, fc, address: addr, unit_id, kind: Kind::Prefix(prefix), quantity: q as u16, decode: Conf::new() });
    }
    let read_type = match r.get("readType") {
        None => String::new(),
        v => to_js_string(v).to_lowercase(),
    };
    if !read_type.is_empty() && read_type != "uint32" && read_type != "int32" {
        return Err(format!("{w}.readType {}: nur uint32 oder int32 (16 bit ohne readType)", to_js_string(r.get("readType"))));
    }
    let quantity: u16 = if read_type.is_empty() { 1 } else { 2 };
    if let Some(q) = r.get("quantity")
        && q.as_f64() != Some(f64::from(quantity))
    {
        return Err(format!("{w}.quantity {} passt nicht zum Typ ({quantity})", to_js_string(Some(q))));
    }
    let mut decode = Map::new();
    decode.insert("quantity".into(), Value::from(quantity));
    decode.insert("scale".into(), Value::from(1));
    decode.insert("offset".into(), Value::from(0));
    if !read_type.is_empty() {
        decode.insert("readType".into(), Value::String(read_type));
    }
    if let Some(wo) = r.get("wordOrder") {
        decode.insert("wordOrder".into(), wo.clone());
    }
    if r.get("signed") == Some(&Value::Bool(true)) {
        decode.insert("signed".into(), Value::Bool(true));
    }
    if let Some(eq) = r.get("equals") {
        let list: Option<Vec<f64>> =
            eq.as_array().filter(|a| !a.is_empty()).and_then(|a| a.iter().map(|x| is_finite_number(Some(x))).collect());
        let Some(list) = list else { return Err(format!("{w}.equals muss eine nicht leere Liste von Zahlen sein")) };
        return Ok(Check { label, fc, address: addr, unit_id, kind: Kind::Equals(list), quantity, decode });
    }
    let range: Option<(f64, f64)> = r.get("range").and_then(Value::as_array).filter(|a| a.len() == 2).and_then(|a| {
        let (lo, hi) = (is_finite_number(a.first())?, is_finite_number(a.get(1))?);
        (lo <= hi).then_some((lo, hi))
    });
    let Some((lo, hi)) = range else { return Err(format!("{w}.range muss [min, max] mit min ≤ max sein")) };
    Ok(Check { label, fc, address: addr, unit_id, kind: Kind::Range(lo, hi), quantity, decode })
}

/// `normalizeIdentityProbe(raw)`: Profilblock prüfen; `Err` = Profilfehler (Node wirft).
pub fn normalize_identity_probe(raw: Option<&Value>) -> Result<Probe, String> {
    let Some(Value::Object(r)) = raw else { return Err("identityProbe muss ein Objekt sein".into()) };
    let checks = match r.get("checks") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => return Err("identityProbe.checks braucht mindestens eine Prüfung".into()),
    };
    if checks.len() > MAX_CHECKS {
        return Err(format!("identityProbe.checks: höchstens {MAX_CHECKS} Prüfungen"));
    }
    let checks = checks.iter().enumerate().map(|(i, c)| normalize_check(c, i)).collect::<Result<Vec<_>, _>>()?;
    let hide: Vec<String> = match r.get("hideOnMismatch") {
        None => Vec::new(),
        Some(Value::Array(a)) if a.iter().all(|n| n.as_str().is_some_and(|s| !trim(s).is_empty())) => {
            let mut out: Vec<String> = Vec::new();
            for n in a.iter().filter_map(Value::as_str).map(|s| trim(s).to_string()) {
                if !out.contains(&n) {
                    out.push(n);
                }
            }
            out
        }
        Some(_) => return Err("identityProbe.hideOnMismatch muss eine Liste von Punktnamen (oder \"meter\") sein".into()),
    };
    let every_ms = match r.get("everyMs") {
        None => IDENTITY_PROBE_DEFAULT_EVERY_MS,
        Some(v) => match is_finite_number(Some(v)).filter(|x| (MIN_EVERY_MS..=MAX_EVERY_MS).contains(x)) {
            Some(x) => dvhub_types::js::math_round(x) as i64,
            None => return Err("identityProbe.everyMs muss zwischen 60000 und 86400000 liegen".into()),
        },
    };
    Ok(Probe { checks, hide_on_mismatch: hide, every_ms })
}

/// `decodeRegisterString(regs)`: je Register High-, dann Low-Byte (latin1); endet am ersten NUL, Leerraum am Ende fällt.
pub fn decode_register_string(regs: &[u16]) -> String {
    let bytes: Vec<u8> = regs.iter().flat_map(|w| w.to_be_bytes()).collect();
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let s: String = bytes[..end].iter().map(|b| char::from(*b)).collect();
    s.trim_end_matches(is_js_space).to_string()
}

fn hex(v: f64) -> String {
    if v.fract() == 0.0 && v >= 0.0 && v.is_finite() { format!(" (0x{:04X})", v as u64) } else { String::new() }
}

fn show_value(v: &Value) -> String {
    match v {
        Value::String(s) => format!("„{s}“"),
        Value::Number(n) => {
            let x = n.as_f64().unwrap_or(f64::NAN);
            format!("{}{}", number_to_string(x), hex(x))
        }
        other => to_js_string(Some(other)),
    }
}

fn expected_text(c: &Check) -> String {
    match &c.kind {
        Kind::Prefix(p) => format!("beginnt mit „{p}“"),
        Kind::Range(lo, hi) => format!("zwischen {} und {}", number_to_string(*lo), number_to_string(*hi)),
        Kind::Equals(list) => list.iter().map(|v| format!("{}{}", number_to_string(*v), hex(*v))).collect::<Vec<_>>().join(" oder "),
    }
}

fn matches(c: &Check, value: &Value) -> bool {
    match (&c.kind, value) {
        (Kind::Prefix(p), Value::String(s)) => s.starts_with(p.as_str()),
        (Kind::Prefix(_), _) => false,
        (Kind::Range(lo, hi), Value::Number(n)) => n.as_f64().is_some_and(|x| x >= *lo && x <= *hi),
        (Kind::Equals(list), Value::Number(n)) => n.as_f64().is_some_and(|x| list.contains(&x)),
        _ => false,
    }
}

/// Anzeigenamen der ausgeblendeten Werte (Hinweisleiste, Log).
pub fn identity_value_name(name: &str) -> &str {
    match name {
        "meter" => "Netz",
        "pvPowerW" => "PV",
        "batteryPowerW" => "Akku",
        "soc" => "Ladestand",
        "selfConsumptionW" => "Hauslast",
        "deviceMaxChargeW" => "Ladegrenze",
        "deviceMaxDischargeW" => "Entladegrenze",
        "deviceMaxChargeA" => "Ladestromgrenze",
        "deviceMaxDischargeA" => "Entladestromgrenze",
        n => n,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Mismatch,
    Unreadable,
    Invalid,
}

/// Ergebnis einer Prüfung (Node `entry`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckResult {
    pub label: String,
    pub fc: u8,
    pub address: u16,
    pub expected: String,
    /// Zahl, Text oder null (nicht gelesen).
    pub value: Value,
    pub ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProbeResult {
    pub status: Status,
    pub hidden: Vec<String>,
    pub checks: Vec<CheckResult>,
    pub text: String,
}

/// Zahl wie ein JS-Wert (ganze Zahlen ohne „.0“).
fn num_value(x: f64) -> Value {
    dvhub_config::js::num(x)
}

/// `runIdentityProbe(probe, read)`: alle Prüfungen nacheinander lesen (je eine Anfrage über `base` = Anlagen-Verbindung
/// `{host, port, unitId, timeoutMs}`, `unitId` der Prüfung hat Vorrang) und bewerten.
pub async fn run_identity_probe<S: RegisterSource>(probe: &Probe, src: &S, base: &Conf) -> ProbeResult {
    let mut results = Vec::with_capacity(probe.checks.len());
    for c in &probe.checks {
        let mut entry = CheckResult {
            label: c.label.clone(),
            fc: c.fc,
            address: c.address,
            expected: expected_text(c),
            value: Value::Null,
            ok: None,
            error: None,
        };
        let mut conf = base.clone();
        conf.insert("fc".into(), Value::from(c.fc));
        if let Some(u) = c.unit_id {
            conf.insert("unitId".into(), Value::from(u));
        }
        let read: Result<Vec<u16>, String> = match point_read::request(&conf, f64::from(c.address), f64::from(c.quantity)) {
            Ok(req) => src.read(req).await,
            Err(e) => Err(e.msg),
        };
        match read {
            Ok(regs) if regs.len() >= usize::from(c.quantity) => {
                let words = &regs[..usize::from(c.quantity)];
                entry.value = match c.kind {
                    Kind::Prefix(_) => Value::String(decode_register_string(words)),
                    _ => decode_point_regs(words, &c.decode, false, None).map_or(Value::Null, num_value),
                };
                entry.ok = Some(matches(c, &entry.value));
            }
            Ok(regs) => entry.error = Some(format!("unvollständige Antwort ({} von {} Registern)", regs.len(), c.quantity)),
            Err(e) => entry.error = Some(e),
        }
        results.push(entry);
    }
    let failed: Vec<&CheckResult> = results.iter().filter(|r| r.ok == Some(false)).collect();
    if !failed.is_empty() {
        let why = failed
            .iter()
            .map(|r| format!("{}: Register {} = {}, erwartet {}", r.label, r.address, show_value(&r.value), r.expected))
            .collect::<Vec<_>>()
            .join("; ");
        let hidden = probe.hide_on_mismatch.clone();
        let what = if hidden.is_empty() {
            "Werte werden ungeprüft angezeigt".to_string()
        } else {
            format!("nicht angezeigt: {}", hidden.iter().map(|n| identity_value_name(n)).collect::<Vec<_>>().join(", "))
        };
        let text = format!("Kennungsprobe passt nicht ({why}) — antwortet das richtige Gerät in der richtigen Einstellung? {what}.");
        return ProbeResult { status: Status::Mismatch, hidden, checks: results, text };
    }
    let unreadable: Vec<&CheckResult> = results.iter().filter(|r| r.ok.is_none()).collect();
    if !unreadable.is_empty() {
        let why = unreadable.iter().map(|r| format!("{}: {}", r.label, r.error.clone().unwrap_or_default())).collect::<Vec<_>>().join("; ");
        let text = format!("Kennungsprobe nicht lesbar ({why}) — Werte werden ungeprüft angezeigt.");
        return ProbeResult { status: Status::Unreadable, hidden: Vec::new(), checks: results, text };
    }
    let labels = results.iter().map(|r| r.label.as_str()).collect::<Vec<_>>().join(", ");
    ProbeResult { status: Status::Ok, hidden: Vec::new(), checks: results, text: format!("Kennungsprobe bestanden ({labels}).") }
}

/// `state.victron.identityProbe`: Ergebnis mit Prüfzeit; ein nicht lesbarer Nachtest hält ein festgestelltes Ergebnis
/// und vermerkt nur `recheckError`/`recheckFailedAt`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeState {
    #[serde(flatten)]
    pub result: ProbeResult,
    pub checked_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recheck_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recheck_failed_at: Option<i64>,
}

impl ProbeState {
    /// `identityHiddenReason(name)`.
    pub fn hides(&self, name: &str) -> bool {
        self.result.status == Status::Mismatch && self.result.hidden.iter().any(|h| h == name)
    }
}

/// Ergebnis einer ungültigen Probe (`normalizeIdentityProbe` wirft): Werte ungeprüft anzeigen.
pub fn invalid_result(msg: &str) -> ProbeResult {
    ProbeResult {
        status: Status::Invalid,
        hidden: Vec::new(),
        checks: Vec::new(),
        text: format!("Kennungsprobe im Herstellerprofil ungültig: {msg} — Werte werden ungeprüft angezeigt."),
    }
}

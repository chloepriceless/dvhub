//! `config-redaction.js` @84694cce: Geheimnisse der Config vor der Auslieferung durch `***` ersetzen, beim
//! Speichern wieder einsetzen (und verwerfen, wenn das Ziel des Geheimnisses wechselt), Texte und Objekte für
//! Protokolle schwärzen. Liegt liegt in `dvhub-core` (`dvhub-api` und `dvhub-mobile` `family_routes`); `dvhub_api::config_redaction`
//! reicht weiter. Dazu `mqttConfigView` (vorher `dvhub_api::integrations_routes`).

use crate::wurl;
use serde_json::{Map, Value};

/// `REDACTED_PATHS` (Reihenfolge wie Node).
pub const REDACTED_PATHS: &[&str] = &[
    "apiToken",
    "telemetry.historyImport.vrmToken",
    "telemetry.database.password",
    "dbBackup.smb.password",
    "dbBackup.smb.username",
    "forecast.solcast.apiKey",
    "forecast.pvnode.apiKey",
    "mqtt.username",
    "mqtt.password",
    "victron.mqtt.username",
    "victron.mqtt.password",
    "victron.mqttCrossCheck.username",
    "victron.mqttCrossCheck.password",
    "forecast.weather.mqtt.username",
    "forecast.weather.mqtt.password",
    "monitoring.signingKey",
    "notifications.providers.telegram.botToken",
    "notifications.providers.telegram.chatId",
    "notifications.providers.pushover.appToken",
    "notifications.providers.pushover.userKey",
    "notifications.providers.ntfy.token",
    "wallbox.openevse.username",
    "wallbox.openevse.password",
    "wallbox.wattpilot.password",
    "wallbox.nrgkick.username",
    "wallbox.nrgkick.password",
    "vehicleEvcc.params",
    "ocpp.password",
    "optimizer.evHttpToken",
    "optimizer.evHaToken",
    "userEnergyPricing.provider.tibber.token",
    "userEnergyPricing.provider.lichtblick.email",
    "userEnergyPricing.provider.lichtblick.password",
    "luox.email",
    "luox.password",
    "luox.partner.clientId",
    "luox.partner.clientSecret",
    "optimizer.eosProxy.remote.token",
];

pub const REDACTED: &str = "***";

/// URL-/Hostfelder, deren eingebettete Zugangsdaten `redact_config` schwärzt (Wert bleibt sonst sichtbar).
/// Bis zur Eintragung `(Pfad, ist_host)`: Hostfelder schwärzt `redact_host_creds`, URLs `redact_url_creds`.
pub const URL_CRED_PATHS: &[(&str, bool)] = &[
    ("mqtt.brokerUrl", false),
    ("forecast.weather.mqtt.brokerUrl", false),
    ("victron.mqtt.broker", false),
    ("victron.mqttCrossCheck.broker", false),
    ("evcc.url", false),
    ("meterSource.http.url", false),
    ("meterSource.modbus.host", true),
];

/// Adressen, die selbst der Zugang sind (Uptime-Kuma-Adresse, ntfy-Thema): Wer sie kennt, kann Meldungen fälschen bzw.
/// mitlesen. Ausgeliefert wird nur der Server ([`redact_access_url`]), beim Speichern gilt das Original weiter.
pub const ACCESS_URL_PATHS: &[&str] = &["monitoring.pushUrl", "notifications.providers.ntfy.topicUrl"];

/// Geheimnis-Pfade nur in Rust (LG ESS über HTTPS, Beta) – hinter [`REDACTED_PATHS`], damit die Liste aus Node unverändert bleibt.
pub use dvhub_config::data::RUST_REDACTED_PATHS as EXTRA_REDACTED_PATHS;

/// Alle Geheimnis-Pfade: die aus Node, dann die nur in Rust.
pub fn all_redacted_paths() -> impl Iterator<Item = &'static str> {
    REDACTED_PATHS.iter().chain(EXTRA_REDACTED_PATHS).copied()
}

/// `isRedactedPath`.
pub fn is_redacted_path(p: &str) -> bool {
    all_redacted_paths().any(|x| x == p)
}

/// `getPath` (`o && typeof o === 'object' ? o[k] : undefined`; Arrays mit Index-Schlüssel wie JS).
pub fn get_path<'a>(obj: &'a Value, dot: &str) -> Option<&'a Value> {
    let mut o = obj;
    for k in dot.split('.') {
        o = match o {
            Value::Object(m) => m.get(k)?,
            Value::Array(a) => a.get(k.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(o)
}

fn get_path_mut<'a>(obj: &'a mut Value, dot: &str) -> Option<&'a mut Value> {
    let mut o = obj;
    for k in dot.split('.') {
        o = match o {
            Value::Object(m) => m.get_mut(k)?,
            _ => return None,
        };
    }
    Some(o)
}

/// Elternobjekt eines Pfads (nur Objekte, wie die Schleifen in Node mit `obj?.[k]` + `typeof === 'object'`).
fn parent_mut<'a>(obj: &'a mut Value, dot: &str) -> Option<(&'a mut Map<String, Value>, String)> {
    let parts: Vec<&str> = dot.split('.').collect();
    let (last, head) = parts.split_last()?;
    let mut o = obj;
    for k in head {
        o = o.as_object_mut()?.get_mut(*k)?;
    }
    Some((o.as_object_mut()?, (*last).to_string()))
}

use dvhub_config::js::truthy;

/// JS `String(v)`.
fn js_string(v: Option<&Value>) -> String {
    dvhub_config::js::to_js_string(v)
}

/// `a || b` auf JSON-Werten (Rückgabe als Wert).
fn or<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    if truthy(a) { a } else { b }
}

fn str_v(s: String) -> Value {
    Value::String(s)
}

fn victron_broker(c: &Value) -> Option<Value> {
    let vm = get_path(c, "victron.mqtt");
    let vm_broker = vm.and_then(|v| v.get("broker"));
    if truthy(vm_broker) {
        return vm_broker.cloned();
    }
    if vm.and_then(|v| v.get("schema")) == Some(&Value::String("dvhub".into())) {
        return Some(or(get_path(c, "mqtt.brokerUrl"), None).cloned().unwrap_or(str_v(String::new())));
    }
    let host = get_path(c, "victron.host");
    Some(if truthy(host) { str_v(format!("mqtt://{}:1883", js_string(host))) } else { str_v(String::new()) })
}

fn cross_check_broker(c: &Value) -> Option<Value> {
    let cc = get_path(c, "victron.mqttCrossCheck").and_then(|v| v.get("broker"));
    if truthy(cc) {
        return cc.cloned();
    }
    let vb = get_path(c, "victron.mqtt.broker");
    if truthy(vb) {
        return vb.cloned();
    }
    let host = get_path(c, "victron.host");
    Some(if truthy(host) { str_v(format!("mqtts://{}:8883", js_string(host))) } else { str_v(String::new()) })
}

fn host_port(host: Option<&Value>, port: Option<&Value>) -> Value {
    let h = match host {
        None | Some(Value::Null) => String::new(),
        v => js_string(v),
    };
    let h = h.trim_matches(dvhub_config::js::is_js_space).to_string();
    if h.is_empty() {
        return str_v(String::new());
    }
    let hh = if h.contains(':') && !h.starts_with('[') { format!("[{h}]") } else { h };
    str_v(format!("{hh}:{}", js_string(port)))
}

fn weather_broker(c: &Value) -> Option<Value> {
    Some(
        or(or(get_path(c, "forecast.weather.mqtt.brokerUrl"), get_path(c, "mqtt.brokerUrl")), None)
            .cloned()
            .unwrap_or(str_v(String::new())),
    )
}

/// `SECRET_TARGETS[path](cfg)` – die Ziele (Broker, Hosts, URLs), an die ein Geheimnis geht.
fn secret_targets(sp: &str, c: &Value) -> Option<Vec<Option<Value>>> {
    let g = |p: &str| get_path(c, p).cloned();
    Some(match sp {
        "notifications.providers.ntfy.token" => vec![g("notifications.providers.ntfy.topicUrl")],
        "optimizer.evHaToken" => vec![g("optimizer.evHaUrl")],
        "optimizer.evHttpToken" => vec![g("optimizer.evHttpUrl")],
        "optimizer.eosProxy.remote.token" => vec![g("optimizer.eosProxy.remote.endpoint")],
        "dbBackup.smb.username" | "dbBackup.smb.password" => vec![g("dbBackup.smb.host")],
        "telemetry.database.password" => {
            let port = get_path(c, "telemetry.database.port");
            let five = Value::from(5432);
            vec![Some(host_port(get_path(c, "telemetry.database.host"), Some(if truthy(port) { port.unwrap_or(&five) } else { &five })))]
        }
        "wallbox.openevse.username" | "wallbox.openevse.password" => vec![g("wallbox.openevse.url")],
        "wallbox.nrgkick.username" | "wallbox.nrgkick.password" => vec![g("wallbox.nrgkick.host")],
        "wallbox.wattpilot.password" => vec![g("wallbox.wattpilot.host")],
        p if EXTRA_SECRET_TARGET_PATHS.contains(&p) => {
            let port = get_path(c, "lgEss.httpsPort");
            let std = Value::from(443);
            vec![Some(host_port(get_path(c, "victron.host"), Some(if truthy(port) { port.unwrap_or(&std) } else { &std })))]
        }
        _ => {
            let (base, f) = sp.rsplit_once('.')?;
            if f != "username" && f != "password" {
                return None;
            }
            match base {
                "mqtt" => {
                    let mut v = vec![g("mqtt.brokerUrl")];
                    if get_path(c, "forecast.weather.provider") == Some(&Value::String("mqtt".into()))
                        && !truthy(get_path(c, &format!("forecast.weather.mqtt.{f}")))
                    {
                        v.push(weather_broker(c));
                    }
                    v
                }
                "forecast.weather.mqtt" => vec![weather_broker(c)],
                "victron.mqtt" => {
                    let mut v = vec![victron_broker(c)];
                    if !truthy(get_path(c, &format!("victron.mqttCrossCheck.{f}"))) {
                        v.push(cross_check_broker(c));
                    }
                    v
                }
                "victron.mqttCrossCheck" => vec![cross_check_broker(c)],
                _ => return None,
            }
        }
    })
}

/// `SECRET_TARGET_PATHS` (Reihenfolge der Schlüssel von `SECRET_TARGETS` in Node).
pub const SECRET_TARGET_PATHS: &[&str] = &[
    "notifications.providers.ntfy.token",
    "optimizer.evHaToken",
    "optimizer.evHttpToken",
    "optimizer.eosProxy.remote.token",
    "dbBackup.smb.username",
    "dbBackup.smb.password",
    "telemetry.database.password",
    "wallbox.openevse.username",
    "wallbox.openevse.password",
    "wallbox.nrgkick.username",
    "wallbox.nrgkick.password",
    "wallbox.wattpilot.password",
    "mqtt.username",
    "forecast.weather.mqtt.username",
    "victron.mqtt.username",
    "victron.mqttCrossCheck.username",
    "mqtt.password",
    "forecast.weather.mqtt.password",
    "victron.mqtt.password",
    "victron.mqttCrossCheck.password",
];

/// Geheimnis-Pfade nur in Rust, die an ihr Ziel gebunden sind: das LG-Passwort geht nur an `victron.host` (Port
/// `lgEss.httpsPort`, Vorgabe 443). Ändert jemand Adresse oder Port, ohne es neu einzugeben, wird es verworfen.
pub const EXTRA_SECRET_TARGET_PATHS: &[&str] = &["lgEss.password"];

/// Alle zielgebundenen Geheimnisse: Node, dann Rust.
pub fn all_secret_target_paths() -> impl Iterator<Item = &'static str> {
    SECRET_TARGET_PATHS.iter().chain(EXTRA_SECRET_TARGET_PATHS).copied()
}

/// Ziel eines Geheimnisses (Node `normTarget`): Host, TLS ja/nein/unbekannt, Port, Standard-Port, Schema.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub host: String,
    pub secure: Option<bool>,
    pub port: String,
    pub std: bool,
    pub proto: String,
}

fn default_port(proto: &str) -> &'static str {
    match proto {
        "http:" | "ws:" => "80",
        "https:" | "wss:" => "443",
        "mqtt:" | "tcp:" => "1883",
        "mqtts:" | "ssl:" | "tls:" => "8883",
        "smb:" => "445",
        _ => "",
    }
}

/// Node `normTarget(v)`.
pub fn norm_target(v: Option<&Value>) -> Target {
    let raw = match v {
        None | Some(Value::Null) => String::new(),
        x => js_string(x),
    };
    let s = raw.trim_matches(dvhub_config::js::is_js_space).to_lowercase();
    let s = s.trim_end_matches('/').to_string();
    if s.contains("://") {
        return match wurl::parse(&s) {
            Some(u) => {
                let proto = u.protocol();
                let port = if u.port.is_empty() { default_port(&proto).to_string() } else { u.port.clone() };
                let host = u.hostname.trim_start_matches('[').trim_end_matches(']').to_string();
                let secure = matches!(proto.as_str(), "https:" | "mqtts:" | "wss:" | "ssl:" | "tls:");
                let std = !port.is_empty() && port == default_port(&proto);
                Target { host, secure: Some(secure), port, std, proto }
            }
            None => Target { host: s, secure: None, port: String::new(), std: false, proto: String::new() },
        };
    }
    if let Some(inner) = s.strip_prefix('[')
        && let Some(close) = inner.find(']')
    {
        let h = &inner[..close];
        let after = &inner[close + 1..];
        let ok_host = !h.is_empty() && !h.contains(']');
        if ok_host && (after.is_empty() || after.strip_prefix(':').is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
        {
            return Target {
                host: h.to_string(),
                secure: None,
                port: after.trim_start_matches(':').to_string(),
                std: false,
                proto: String::new(),
            };
        }
    }
    if s.split(':').count() == 2
        && let Some((h, p)) = s.rsplit_once(':')
        && !p.is_empty()
        && p.bytes().all(|b| b.is_ascii_digit())
    {
        return Target { host: h.to_string(), secure: None, port: p.to_string(), std: false, proto: String::new() };
    }
    Target { host: s, secure: None, port: String::new(), std: false, proto: String::new() }
}

fn targets_of(cfg: &Value, sp: &str) -> Vec<Target> {
    secret_targets(sp, cfg).unwrap_or_default().iter().map(|v| norm_target(v.as_ref())).collect()
}

fn tls_upgrade(from: &str) -> &'static [&'static str] {
    match from {
        "mqtt:" | "tcp:" => &["mqtts:", "ssl:", "tls:"],
        "http:" => &["https:"],
        "ws:" => &["wss:"],
        _ => &[],
    }
}

/// Node `isNewTarget(t, before)`: neuer Host, TLS abgeschaltet oder anderer Port (außer Standard-Port mit TLS-Aufstieg).
pub fn is_new_target(t: &Target, before: &[Target]) -> bool {
    !before.iter().any(|b| {
        b.host == t.host
            && !(b.secure == Some(true) && t.secure == Some(false))
            && (b.port == t.port || (b.std && t.std && tls_upgrade(&b.proto).contains(&t.proto.as_str())))
    })
}

fn set_path(obj: &mut Value, dot: &str, v: Value) {
    if let Some((m, k)) = parent_mut(obj, dot) {
        m.insert(k, v);
    }
}

/// `dropSecretsForChangedTargets(next, current, keptPaths)`.
pub fn drop_secrets_for_changed_targets(next: &mut Value, current: &Value, kept: &[&str]) -> Vec<String> {
    let mut dropped: Vec<String> = Vec::new();
    let mut changed = true;
    while changed {
        changed = false;
        for sp in kept {
            if !all_secret_target_paths().any(|x| x == *sp) || dropped.iter().any(|d| d == sp) {
                continue;
            }
            match get_path(next, sp) {
                None | Some(Value::Null) => continue,
                Some(Value::String(s)) if s.is_empty() => continue,
                _ => {}
            }
            let before = targets_of(current, sp);
            if targets_of(next, sp).iter().any(|t| is_new_target(t, &before)) {
                set_path(next, sp, str_v(String::new()));
                dropped.push((*sp).to_string());
                changed = true;
            }
        }
    }
    dropped
}

/// `unchangedSecretPaths(next, current)`.
pub fn unchanged_secret_paths(next: &Value, current: &Value) -> Vec<&'static str> {
    all_secret_target_paths()
        .filter(|sp| matches!(get_path(next, sp), Some(Value::String(s)) if !s.is_empty() && get_path(current, sp) == Some(&Value::String(s.clone()))))
        .collect()
}

/// `redactUrlCreds(raw)` (nur für Strings; andere Werte gibt der Aufrufer unverändert weiter).
pub fn redact_url_creds(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    match wurl::parse(raw) {
        Some(mut u) => {
            if u.username.is_empty() && u.password.is_empty() {
                return raw.to_string();
            }
            if !u.username.is_empty() {
                u.set_username("***");
            }
            if !u.password.is_empty() {
                u.set_password("***");
            }
            u.serialize()
        }
        None => {
            if raw.contains('@') {
                "***@redacted".into()
            } else {
                raw.to_string()
            }
        }
    }
}

/// Nur Schema, Name und Port einer Adresse (`https://ntfy.sh/***`), für Protokoll, Fehlertext und Diagnosepaket: Pfad
/// und Suche können selbst der Zugang sein. Nicht für die Einstellungen – dort muss der Wert zurückgespeichert werden.
pub fn url_host_only(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    match wurl::parse(raw) {
        Some(u) if u.has_authority => {
            let port = if u.port.is_empty() { String::new() } else { format!(":{}", u.port) };
            let rest = if matches!(u.rest.as_str(), "" | "/") { "" } else { "/***" };
            format!("{}://{}{port}{rest}", u.scheme, u.hostname)
        }
        _ => REDACTED.into(),
    }
}

/// Anzeigeform einer Zugangs-Adresse in Einstellungen und Export: wie [`url_host_only`], aber immer als geschwärzt
/// erkennbar (`https://ntfy.sh/***`). Eine reine Serveradresse bleibt, wie sie ist.
pub fn redact_access_url(raw: &str) -> String {
    let h = url_host_only(raw);
    if h == raw.trim_end_matches('/') {
        raw.to_string()
    } else if h.is_empty() || h == REDACTED || h.ends_with("/***") {
        h
    } else {
        format!("{h}/***")
    }
}

/// Gegenstück beim Speichern: Der Platzhalter der gespeicherten Adresse (oder `***`) ergibt die gespeicherte, ein
/// Platzhalter ohne passende Adresse `None`, alles andere ist eine neue Adresse.
pub fn restore_access_url(incoming: &str, stored: &str) -> Option<String> {
    let s = dvhub_config::js::trim(incoming);
    if s != REDACTED && !s.ends_with("/***") {
        return Some(incoming.to_string());
    }
    (!stored.is_empty() && (s == REDACTED || s == redact_access_url(stored))).then(|| stored.to_string())
}

/// [`redact_config`] fürs Diagnosepaket: Das Paket geht aus der Hand und wird nie zurückgespeichert, deshalb hier auch
/// Adressen, die selbst der Zugang sind, und die Benutzerkennung beim Vermarkter.
pub fn redact_config_for_bundle(config: &Value) -> Value {
    let mut copy = redact_config(config);
    redact_string_field(&mut copy, "luox.partner.userId", |s| if s.is_empty() { String::new() } else { REDACTED.into() });
    copy
}

/// `redactHostCreds(raw)`.
pub fn redact_host_creds(raw: &str) -> String {
    match raw.rfind('@') {
        Some(at) => format!("***@{}", &raw[at + 1..]),
        None => raw.to_string(),
    }
}

/// JS `\s` als Zeichenklasse für regex-lite (das nur ASCII-Leerraum kennt).
const JS_WS: &str = "\\t\\n\\x0B\\x0C\\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

fn scrub_res() -> &'static [(regex_lite::Regex, &'static str)] {
    static R: std::sync::OnceLock<Vec<(regex_lite::Regex, &'static str)>> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        let mk = |p: String| regex_lite::Regex::new(&p).unwrap_or_else(|e| panic!("scrub-Muster {p}: {e}"));
        vec![
            (mk(format!(r"\b(Bearer[{JS_WS}]+)[A-Za-z0-9._~+/-]{{12,}}=*")), "${1}***"),
            (
                mk(format!(
                    r#"(?i)\b(api[_-]?key|apitoken|access[_-]?token|token|secret|password|passwd|pwd|auth|signingkey|botToken)(["']?[{JS_WS}]*[:=][{JS_WS}]*["']?)[^{JS_WS}"',}}]{{6,}}"#
                )),
                "${1}${2}***",
            ),
            (mk(format!(r#"(?i)(\bauthorization["']?[{JS_WS}]*[:=][{JS_WS}]*["']?Basic[{JS_WS}]+)[A-Za-z0-9+/_-]+=*"#)), "${1}***"),
            (
                mk(format!(
                    r#"(?i)\b((?:x-dvhub-)?push[_-]?key|private[_-]?key|pre-?shared[_-]?key)(["']?[{JS_WS}]*[:=][{JS_WS}]*["']?)[^{JS_WS}"',}}]+"#
                )),
                "${1}${2}***",
            ),
            // ipsec.secrets: Kennwort in Anführungszeichen oder kodiert (0s…/0x…).
            (mk(format!(r#"\b((?:PSK|EAP|XAUTH|NTLM|PIN)[{JS_WS}]+\\?")[^"]*"#)), "${1}***"),
            (mk(format!(r"\b(PSK[{JS_WS}]+0[sx])[^{JS_WS}]+")), "${1}***"),
            (mk(r"\beyJ[A-Za-z0-9._-]{20,}".into()), "***"),
            (mk(r"\b[A-Fa-f0-9]{32,}\b".into()), "***"),
            (mk(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b".into()), "***@***"),
            // Bis zum letzten @: Kennwörter enthalten auch / und @.
            (mk(format!(r#"://[^/{JS_WS}:@]+:[^{JS_WS}"'<>]*@"#)), "://***:***@"),
            // Adressen, die selbst der Zugang sind (auch in Einträgen älterer Versionen).
            (mk(r"(for url \([A-Za-z][A-Za-z0-9+.-]*://[^/?#)]*)[^)]*\)".into()), "${1}/***)"),
            (mk(r"/bot[0-9]+(:|%3A)[A-Za-z0-9_-]+".into()), "/bot***"),
            (mk(format!(r#"/api/push/[^{JS_WS}"'?#)]+"#)), "/api/push/***"),
            (mk(format!(r#"(?i)(\bntfy\.sh/)[^{JS_WS}"')]+"#)), "${1}***"),
            (mk(format!(r#"(?i)\b((?:https?|wss?)://[^{JS_WS}"'?#)]+\?)[^{JS_WS}"')]+"#)), "${1}***"),
        ]
    })
}

fn ip_re() -> &'static regex_lite::Regex {
    static R: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex_lite::Regex::new(r"\b(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\b").unwrap_or_else(|e| panic!("ip-Muster: {e}")))
}

/// `scrubText(input)`.
pub fn scrub_text(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut s = input.to_string();
    for (re, rep) in scrub_res() {
        s = re.replace_all(&s, *rep).into_owned();
    }
    ip_re()
        .replace_all(&s, |c: &regex_lite::Captures<'_>| {
            let o1: u32 = c[1].parse().unwrap_or(999);
            let o2: u32 = c[2].parse().unwrap_or(999);
            if o1 > 255 || o2 > 255 {
                return c[0].to_string();
            }
            let private =
                o1 == 10 || (o1 == 172 && (16..=31).contains(&o2)) || (o1 == 192 && o2 == 168) || o1 == 127 || (o1 == 169 && o2 == 254);
            if private { c[0].to_string() } else { "***.***.***.***".into() }
        })
        .into_owned()
}

/// `scrubDeep(value)`.
pub fn scrub_deep(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(scrub_text(s)),
        Value::Array(a) => Value::Array(a.iter().map(scrub_deep).collect()),
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, x) in m {
                let norm: String = k.to_lowercase().chars().filter(|c| *c != '_' && *c != '-').collect();
                let secret = ["password", "passwd", "secret", "token", "apikey", "signingkey", "privatekey", "accesskey"]
                    .iter()
                    .any(|w| norm.contains(w));
                if secret && matches!(x, Value::String(s) if !s.is_empty()) {
                    out.insert(k.clone(), str_v(REDACTED.into()));
                } else {
                    out.insert(k.clone(), scrub_deep(x));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// `scrubStoredPlaceholders(config)` (in place).
pub fn scrub_stored_placeholders(config: &mut Value) {
    for p in all_redacted_paths() {
        if let Some(v) = get_path_mut(config, p)
            && v.as_str() == Some(REDACTED)
        {
            *v = str_v(String::new());
        }
    }
}

fn redact_string_field(copy: &mut Value, dot: &str, f: fn(&str) -> String) {
    if let Some(Value::String(s)) = get_path_mut(copy, dot) {
        *s = f(s);
    }
}

/// `redactConfig(config)`.
pub fn redact_config(config: &Value) -> Value {
    let mut copy = config.clone();
    for p in all_redacted_paths() {
        if let Some((m, k)) = parent_mut(&mut copy, p)
            && let Some(v) = m.get_mut(&k)
        {
            let empty = matches!(v, Value::Null) || v.as_str().is_some_and(|s| s.is_empty() || s == REDACTED);
            *v = str_v(if empty { String::new() } else { REDACTED.into() });
        }
    }
    redact_string_field(&mut copy, "mqtt.brokerUrl", redact_url_creds);
    for p in ACCESS_URL_PATHS {
        redact_string_field(&mut copy, p, redact_access_url);
    }
    redact_string_field(&mut copy, "forecast.weather.mqtt.brokerUrl", redact_url_creds);
    // Bewusst besser als Node (docs/abweichungen/V-REST1.md): auch die Victron-Broker-URLs.
    redact_string_field(&mut copy, "victron.mqtt.broker", redact_url_creds);
    redact_string_field(&mut copy, "victron.mqttCrossCheck.broker", redact_url_creds);
    redact_string_field(&mut copy, "evcc.url", redact_url_creds);
    redact_string_field(&mut copy, "meterSource.http.url", redact_url_creds);
    redact_string_field(&mut copy, "meterSource.modbus.host", redact_host_creds);
    copy
}

pub fn looks_url_redacted(raw: &str) -> bool {
    raw.contains(":***@") || raw.contains("***@redacted") || raw.contains("://***@") || raw.starts_with("***@")
}

/// `restoreRedacted(incoming, current)`.
pub fn restore_redacted(incoming: &Value, current: &Value) -> Value {
    let mut copy = incoming.clone();
    let kept: Vec<&str> = all_secret_target_paths().filter(|sp| get_path(&copy, sp).and_then(Value::as_str) == Some(REDACTED)).collect();
    for p in all_redacted_paths() {
        let parts: Vec<&str> = p.split('.').collect();
        let (last, head) = parts.split_last().unwrap_or((&"", &[]));
        // `source` läuft wie in Node mit `?.` über current (auch durch Arrays/Strings: dort undefined).
        let mut source = Some(current);
        for k in head {
            source = source.and_then(|s| s.as_object()).and_then(|m| m.get(*k));
        }
        if let Some((m, k)) = parent_mut(&mut copy, p)
            && m.get(&k).and_then(Value::as_str) == Some(REDACTED)
        {
            let original = source.and_then(|s| s.as_object()).and_then(|o| o.get(*last)).cloned();
            let v = match original {
                // `key in source` mit undefined-Wert gibt es in JSON nicht.
                None => str_v(String::new()),
                Some(Value::String(s)) if s == REDACTED => str_v(String::new()),
                Some(x) => x,
            };
            m.insert(k, v);
        }
    }
    for dot in [
        "mqtt.brokerUrl",
        "monitoring.pushUrl",
        "forecast.weather.mqtt.brokerUrl",
        "victron.mqtt.broker",
        "victron.mqttCrossCheck.broker",
        "evcc.url",
        "meterSource.http.url",
        "meterSource.modbus.host",
    ] {
        let cur = get_path(current, dot).and_then(Value::as_str).map(str::to_string);
        if let Some(Value::String(s)) = get_path_mut(&mut copy, dot)
            && looks_url_redacted(s)
            && let Some(c) = cur
        {
            *s = c;
        }
    }
    for dot in ACCESS_URL_PATHS {
        let cur = get_path(current, dot).and_then(Value::as_str).unwrap_or("");
        if let Some(Value::String(s)) = get_path_mut(&mut copy, dot) {
            *s = restore_access_url(s, cur).unwrap_or_default();
        }
    }
    drop_secrets_for_changed_targets(&mut copy, current, &kept);
    if let Some(Value::Object(remote)) = get_path_mut(&mut copy, "optimizer.eosProxy.remote") {
        match get_path(current, "optimizer.eosProxy.remote.tokenEndpoint") {
            None => {
                remote.remove("tokenEndpoint");
            }
            Some(te) => {
                remote.insert("tokenEndpoint".into(), te.clone());
            }
        }
    }
    copy
}

// ── `mqttConfigView(mqttCfg)` (vorher `dvhub_api::integrations_routes`) ──

use dvhub_config::js::{num, to_number};

/// Pfad lesen (`v?.a?.b`).
use dvhub_types::jsvalue::dig as g;

/// `v || d`.
fn or_else(v: Option<&Value>, d: Value) -> Value {
    v.filter(|x| truthy(Some(x))).cloned().unwrap_or(d)
}

/// `redactUrlCreds` für einen Wert (Strings, sonst unverändert).
fn redact_url(v: &Value) -> Value {
    match v {
        Value::String(s) => redact_url_creds(s).into(),
        other => other.clone(),
    }
}

/// Node `mqttConfigView(mqttCfg)`.
pub fn mqtt_config_view(m: &Value) -> Value {
    use serde_json::json;
    let e = json!({});
    let m = if m.is_object() { m } else { &e };
    let finite = |v: Option<&Value>, d: Value| {
        let n = to_number(v);
        if n.is_finite() { num(n) } else { d }
    };
    json!({
        "enabled": m.get("enabled") == Some(&Value::Bool(true)),
        "brokerUrl": m.get("brokerUrl").filter(|v| truthy(Some(v))).map_or(Value::from(""), redact_url),
        "embedded": truthy(m.get("embeddedBroker")) && truthy(g(m, &["embeddedBroker", "enabled"])),
        "embeddedPort": finite(g(m, &["embeddedBroker", "port"]), json!(1883)),
        "username": or_else(m.get("username"), json!("")),
        "passwordSet": truthy(m.get("password")),
        "topicPrefix": or_else(m.get("topicPrefix"), json!("dvhub")),
        "publishIntervalMs": finite(m.get("publishIntervalMs"), json!(5000)),
        "clientId": m.get("clientId").filter(|v| v.is_string()).cloned().unwrap_or(json!("")),
        "keepaliveSec": finite(m.get("keepaliveSec"), Value::Null),
        "reconnectPeriodMs": finite(m.get("reconnectPeriodMs"), json!(5000)),
        "connectTimeoutMs": finite(m.get("connectTimeoutMs"), json!(10000)),
        "rejectUnauthorized": m.get("rejectUnauthorized").filter(|v| v.is_boolean()).cloned().unwrap_or(json!(true)),
        "haDiscovery": truthy(m.get("haDiscovery")) && truthy(g(m, &["haDiscovery", "enabled"]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schwaerzen_und_zurueck() {
        let cur = json!({"apiToken": "geheim-token", "mqtt": {"brokerUrl": "mqtt://user:pass@b.example:1883", "password": "pw"}});
        let red = redact_config(&cur);
        assert_eq!(red, json!({"apiToken": "***", "mqtt": {"brokerUrl": "mqtt://***:***@b.example:1883", "password": "***"}}));
        assert_eq!(restore_redacted(&red, &cur), cur);
        // Neuer Broker: Passwort fällt weg.
        let mut next = red.clone();
        next["mqtt"]["brokerUrl"] = json!("mqtt://anderer:1883");
        assert_eq!(restore_redacted(&next, &cur)["mqtt"]["password"], json!(""));
    }

    /// V-REST1: Zugangsdaten in den Victron-Broker-URLs gehen nie hinaus und kommen beim Speichern zurück.
    #[test]
    fn victron_broker_urls_maskiert_und_wiederhergestellt() {
        let cur = json!({"victron": {
            "mqtt": {"broker": "mqtt://u:p@gx.example:1883", "password": "pw"},
            "mqttCrossCheck": {"broker": "mqtts://x:y@gx.example:8883"}
        }});
        let red = redact_config(&cur);
        assert_eq!(red["victron"]["mqtt"]["broker"], "mqtt://***:***@gx.example:1883");
        assert_eq!(red["victron"]["mqttCrossCheck"]["broker"], "mqtts://***:***@gx.example:8883");
        assert!(!red.to_string().contains("u:p@") && !red.to_string().contains("x:y@"));
        assert_eq!(restore_redacted(&red, &cur), cur);
    }

    /// Sammelreview 14.12.: Adresse nur mit Kennwort oder nur mit Benutzer – `***` darf nie gespeichert werden.
    #[test]
    fn url_nur_mit_kennwort_oder_benutzer_kommt_zurueck() {
        for url in ["http://:geheim@meter.example/", "http://nutzer@meter.example/", "http://u:p@meter.example/"] {
            let cur = json!({"meterSource": {"http": {"url": url}}, "evcc": {"url": url}});
            let red = redact_config(&cur);
            assert!(red["evcc"]["url"].as_str().is_some_and(|u| u.contains("***")), "{red}");
            assert_eq!(restore_redacted(&red, &cur), cur, "{url}");
        }
    }

    #[test]
    fn texte_schwaerzen() {
        assert_eq!(
            scrub_text("Bearer abcdefghijklmnop token=supergeheim 8.8.8.8 192.168.1.2"),
            "Bearer *** token=*** ***.***.***.*** 192.168.1.2"
        );
    }
}

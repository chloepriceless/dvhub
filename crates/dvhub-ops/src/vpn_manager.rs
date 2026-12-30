//! VPN-Tunnel zum Direktvermarkter (Node `vpn-manager.js` @84694cce) und die Routen `/api/vpn/*`
//! (`routes-api.js:9332–9486`).
//!
//! Profilprüfung (OpenVPN, WireGuard, IPsec) als reine Funktionen, Lebenszyklus (Start/Stopp, Watchdog,
//! Neuverbindung, Zertifikatsablauf, Modbus-Umleitung am Tunnel) im [`VpnManager`]. Alles, was ein Programm startet,
//! geht über [`VpnSys`]; der echte Weg nutzt [`crate::exec::runner`] und startet mit `DVHUB_PRUEF_AUSFUEHRER=1`
//! nichts (auch kein `sudo … openvpn up`).
//!
//! Profile enthalten Schlüssel: dieses Modul gibt nie Blockinhalte aus (Protokoll nur Größe und Fingerabdruck,
//! Details nur Direktiven und „inline“, WireGuard-Schlüssel nur die ersten 8 Zeichen wie Node).

use crate::exec::{ExecErr, ExecOut};
use crate::web::{actor_context, json_res, parse_body, push_log, push_log_by};
use dvhub_config::js::{num, to_js_string, to_number, truthy, utf16_prefix};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use dvhub_core::state::{Slice, SliceWriter};
use http::Method;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Node `IPSEC_LINK_HELPER`.
pub const IPSEC_LINK_HELPER: &str = "/usr/local/libexec/dvhub-ipsec-link";
/// Node `MODBUS_REDIRECT_HELPER`.
pub const MODBUS_REDIRECT_HELPER: &str = "/usr/local/libexec/dvhub-modbus-redirect";
/// Node `VPN_HELPER`.
pub const VPN_HELPER: &str = "/usr/local/libexec/dvhub-vpn";
/// Node `OPENVPN_PID_FILE`.
pub const OPENVPN_PID_FILE: &str = "/run/dvhub-vpn/openvpn.pid";
/// Frist für Aufrufe ohne eigene Frist (Node `execFile` ohne `timeout` wartet unbegrenzt).
pub const EXEC_DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// Node `readRawBody(req, 2 MB)` beim Profil-Upload.
pub const UPLOAD_MAX_BYTES: usize = 2 * 1024 * 1024;

fn default_profile_file(proto: &str) -> Option<&'static str> {
    match proto {
        "openvpn" => Some("client.ovpn"),
        "wireguard" => Some("wg0.conf"),
        _ => None,
    }
}

const DANGEROUS_DIRECTIVES: &[&str] = &[
    "up",
    "down",
    "route-up",
    "route-pre-down",
    "ipchange",
    "client-connect",
    "client-disconnect",
    "learn-address",
    "tls-verify",
    "auth-user-pass-verify",
    "management-external-key",
    "plugin",
    "script-security",
    "iproute",
    "tls-crypt-v2-verify",
    "management",
    "management-client-auth",
    "management-client-user",
    "management-client-group",
];
const WG_DANGEROUS: &[&str] = &["postup", "preup", "postdown", "predown"];
const FORCED_DIRECTIVES: &[&str] = &["script-security 0", "persist-tun", "persist-key", "keepalive 10 60", "verb 3"];
const CERT_BLOCK_TAGS: &[&str] = &["ca", "cert", "key", "tls-auth", "tls-crypt", "dh", "extra-certs", "pkcs12"];

// ── kleine Textwerkzeuge (JS-Regex-Nachbau) ──────────────────────────────────────────────────────────────────────────

/// `content.split(/\r?\n/)`.
fn split_lines(s: &str) -> Vec<&str> {
    s.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect()
}

fn js_trim(s: &str) -> &str {
    dvhub_config::js::trim(s)
}

fn is_space(c: char) -> bool {
    dvhub_config::js::is_js_space(c)
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `line.split(/\s+/)`.
fn split_ws(s: &str) -> Vec<&str> {
    s.split(is_space).filter(|x| !x.is_empty()).collect()
}

/// `^<kw>\s+` (Schlüsselwort und danach Leerraum).
fn kw_space(line: &str, kw: &str) -> bool {
    line.strip_prefix(kw).is_some_and(|r| r.starts_with(is_space))
}

/// `^(\w+)\s*=` → Schlüssel.
fn kv_key(line: &str) -> Option<&str> {
    let end = line.find(|c: char| !is_word(c)).unwrap_or(line.len());
    if end == 0 {
        return None;
    }
    let rest = line[end..].trim_start_matches(is_space);
    rest.starts_with('=').then(|| &line[..end])
}

/// `^(\w+)\s*=\s*(.+)` → (Schlüssel, Wert).
fn kv_pair(line: &str) -> Option<(&str, &str)> {
    let key = kv_key(line)?;
    let rest = line[key.len()..].trim_start_matches(is_space);
    let val = rest[1..].trim_start_matches(is_space);
    // `.+` hört am Zeilenende auf; nach `trim()` gibt es dort keinen Zeilenumbruch mehr.
    (!val.is_empty()).then_some((key, val))
}

/// `^\[(\w+)\]$` → Name.
fn section_name(line: &str) -> Option<&str> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    (!inner.is_empty() && inner.chars().all(is_word)).then_some(inner)
}

/// `^<([a-z0-9-]+)>$`i bzw. `^<\/([a-z0-9-]+)>$`i.
fn tag(line: &str, close: bool) -> Option<&str> {
    let inner = line.strip_prefix(if close { "</" } else { "<" })?.strip_suffix('>')?;
    (!inner.is_empty() && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then_some(inner)
}

/// `^<kw>\s+(\S+)` (ohne Zeilenanfangs-Leerraum) → erstes Wort danach.
fn after_keyword<'a>(line: &'a str, kw: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(kw)?;
    if !rest.starts_with(is_space) {
        return None;
    }
    let rest = rest.trim_start_matches(is_space);
    let end = rest.find(is_space).unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

fn matches_class(s: &str, min: usize, max: usize, ok: impl Fn(char) -> bool) -> bool {
    let n = s.chars().count();
    n >= min && n <= max && s.chars().all(ok)
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn conn_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-'
}

fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().map(|s| Value::String(s.clone())).collect())
}

// ── Prüfer ───────────────────────────────────────────────────────────────────────────────────────────────────────────

/// Scheiterte `wg-quick up` am Profil selbst? Pflichtangaben fehlen, oder `wg` nennt eine unbrauchbare Zeile. „Configuration
/// parsing error“ allein sagt nichts: Damit endet auch ein Servername, der ohne Netz nicht aufzulösen ist.
fn wireguard_unusable(profile: Option<&str>, stderr: &str) -> bool {
    profile.is_some_and(|c| validate_wireguard(c)["valid"] != true)
        || ["Key is not the correct length or format", "Line unrecognized"].iter().any(|t| stderr.contains(t))
}

/// Node `validateWireGuardConfig(content)` → `{ valid, errors, sections }`.
pub fn validate_wireguard(content: &str) -> Value {
    let mut errors: Vec<String> = Vec::new();
    let mut sections: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    let mut keys: Vec<(String, Vec<String>)> = Vec::new();
    for raw in split_lines(content) {
        let line = js_trim(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(n) = section_name(line) {
            let sec = format!("[{n}]");
            if !sections.contains(&sec) {
                sections.push(sec.clone());
            }
            if !keys.iter().any(|(s, _)| *s == sec) {
                keys.push((sec.clone(), Vec::new()));
            }
            current = Some(sec);
            continue;
        }
        let k = kv_key(line);
        if let Some(k) = k
            && WG_DANGEROUS.contains(&k.to_lowercase().as_str())
        {
            errors.push(format!("Blocked dangerous WireGuard directive: {k}"));
            continue;
        }
        if let (Some(k), Some(sec)) = (k, current.as_ref())
            && let Some((_, set)) = keys.iter_mut().find(|(s, _)| s == sec)
            && !set.iter().any(|x| x == k)
        {
            set.push(k.to_string());
        }
    }
    for req in ["[Interface]", "[Peer]"] {
        if !sections.iter().any(|s| s == req) {
            errors.push(format!("Missing required section: {req}"));
        }
    }
    let has = |sec: &str, k: &str| keys.iter().any(|(s, set)| s == sec && set.iter().any(|x| x == k));
    for k in ["PrivateKey", "Address"] {
        if !has("[Interface]", k) {
            errors.push(format!("Missing [Interface] key: {k}"));
        }
    }
    for k in ["PublicKey", "Endpoint"] {
        if !has("[Peer]", k) {
            errors.push(format!("Missing [Peer] key: {k}"));
        }
    }
    json!({ "valid": errors.is_empty(), "errors": strs(&errors), "sections": strs(&sections) })
}

/// Node `validateIPSecConfig(content)` → `{ valid, errors, connections }`.
pub fn validate_ipsec(content: &str) -> Value {
    let mut errors: Vec<String> = Vec::new();
    let mut conns: Vec<String> = Vec::new();
    let mut keys: Vec<(String, Vec<String>)> = Vec::new();
    let mut current: Option<String> = None;
    for raw in split_lines(content) {
        let line = js_trim(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(e) = dvhub_config::ipsec_profile::line_error(raw) {
            errors.push(e);
            continue;
        }
        if let Some(name) = after_keyword(line, "conn") {
            let mut c = name.to_string();
            if c != "%default" {
                if !matches_class(&c, 1, usize::MAX, conn_char) {
                    errors.push(format!("Invalid IPSec conn name \"{c}\" (must match [A-Za-z0-9_.-]+)"));
                    current = Some("%default".into());
                    continue;
                }
                conns.push(c.clone());
                keys.retain(|(n, _)| *n != c);
                keys.push((c.clone(), Vec::new()));
            } else {
                c = "%default".into();
            }
            current = Some(c);
            continue;
        }
        if kw_space(line, "config") || kw_space(line, "ca") {
            current = None;
            continue;
        }
        let k = kv_key(line);
        if let (Some(k), Some(c)) = (k, current.as_ref())
            && c != "%default"
            && let Some((_, set)) = keys.iter_mut().find(|(n, _)| n == c)
            && !set.iter().any(|x| x == k)
        {
            set.push(k.to_string());
        }
    }
    if conns.is_empty() {
        errors.push("Missing conn section (at least one named connection required)".into());
    }
    for c in &conns {
        let has = |k: &str| keys.iter().any(|(n, set)| n == c && set.iter().any(|x| x == k));
        if !has("right") && !has("rightid") {
            errors.push(format!("conn {c}: missing \"right\" or \"rightid\" (remote endpoint)"));
        }
    }
    json!({ "valid": errors.is_empty(), "errors": strs(&errors), "connections": strs(&conns) })
}

/// Node `validateOvpnConfig(content)` → `{ valid, errors, directives }`.
pub fn validate_ovpn(content: &str) -> Value {
    let mut errors: Vec<String> = Vec::new();
    let mut directives: Vec<String> = Vec::new();
    let mut in_cert: Option<String> = None;
    for raw in split_lines(content) {
        let line = js_trim(raw);
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let open = tag(line, false).map(str::to_lowercase);
        let close = tag(line, true).map(str::to_lowercase);
        if let Some(o) = &open
            && CERT_BLOCK_TAGS.contains(&o.as_str())
        {
            in_cert = Some(o.clone());
            continue;
        }
        if close.is_some() && in_cert.is_some() && close == in_cert {
            in_cert = None;
            continue;
        }
        if in_cert.is_some() {
            continue;
        }
        if open.as_deref() == Some("connection") || close.as_deref() == Some("connection") {
            continue;
        }
        let d = split_ws(line).first().copied().unwrap_or("").to_lowercase();
        if !directives.contains(&d) {
            directives.push(d.clone());
        }
        if DANGEROUS_DIRECTIVES.contains(&d.as_str()) {
            errors.push(format!("Blocked dangerous directive: {d}"));
        }
    }
    if !directives.iter().any(|d| d == "remote") {
        errors.push("Missing required directive: remote".into());
    }
    if !content.contains("<ca>") && !directives.iter().any(|d| d == "ca") {
        errors.push("Missing CA certificate (inline <ca> or ca directive)".into());
    }
    json!({ "valid": errors.is_empty(), "errors": strs(&errors), "directives": strs(&directives) })
}

/// Node `buildSecureConfig(content)`: gefährliche Direktiven heraus, DVhubs Pflichtzeilen hinten an.
pub fn build_secure_config(content: &str) -> String {
    let mut out: Vec<&str> = split_lines(content)
        .into_iter()
        .filter(|l| {
            let t = js_trim(l);
            if t.is_empty() || t.starts_with('#') || t.starts_with(';') || t.starts_with('<') {
                return true;
            }
            let d = split_ws(t).first().copied().unwrap_or("").to_lowercase();
            !DANGEROUS_DIRECTIVES.contains(&d.as_str())
        })
        .collect();
    out.push("");
    out.push("# -- DVhub forced directives --");
    out.extend(FORCED_DIRECTIVES.iter().copied());
    out.join("\n")
}

/// `^\s*script-security\s+0\s*$`.
fn is_forced_script_security(l: &str) -> bool {
    let t = l.trim_start_matches(is_space);
    let Some(rest) = t.strip_prefix("script-security") else { return false };
    if !rest.starts_with(is_space) {
        return false;
    }
    let rest = rest.trim_start_matches(is_space);
    rest.strip_prefix('0').is_some_and(|r| r.chars().all(is_space))
}

fn only_dangerous(mut r: Value) -> Value {
    let errs: Vec<Value> = r["errors"]
        .as_array()
        .map(|a| a.iter().filter(|e| e.as_str().is_some_and(|s| s.starts_with("Blocked dangerous"))).cloned().collect())
        .unwrap_or_default();
    r["valid"] = Value::Bool(errs.is_empty());
    r["errors"] = Value::Array(errs);
    r
}

/// Node `validateVpnProfileByProtocol(protocol, content, { dangerousOnly })`.
pub fn validate_by_protocol(protocol: &str, content: &str, dangerous_only: bool) -> Value {
    let r = match protocol {
        "wireguard" => validate_wireguard(content),
        "ipsec" => validate_ipsec(content),
        _ => validate_ovpn(&split_lines(content).into_iter().filter(|l| !is_forced_script_security(l)).collect::<Vec<_>>().join("\n")),
    };
    if dangerous_only { only_dangerous(r) } else { r }
}

/// Node `validateVpnProfileFile(fileName, content, opts)` (Upload, Geräte-Tausch-Import, Start).
pub fn validate_profile_file(file_name: &str, content: &str, dangerous_only: bool) -> Value {
    let name = file_name.to_lowercase();
    if name.ends_with(".ovpn") {
        validate_by_protocol("openvpn", content, dangerous_only)
    } else if name == "ipsec.conf" {
        validate_by_protocol("ipsec", content, dangerous_only)
    } else if name == "ipsec.secrets" {
        let errors: Vec<String> = split_lines(content).into_iter().filter_map(dvhub_config::ipsec_profile::secrets_line_error).collect();
        json!({ "valid": errors.is_empty(), "errors": errors })
    } else if name.ends_with(".conf") {
        validate_by_protocol("wireguard", content, dangerous_only)
    } else {
        json!({ "valid": true, "errors": [] })
    }
}

/// Node `sanitizeProfileName(name)`: `String(name || 'direktvermarkter')` ohne `[^a-zA-Z0-9_-]`.
pub fn sanitize_profile_name(name: Option<&Value>) -> String {
    let s = if truthy(name) { to_js_string(name) } else { "direktvermarkter".into() };
    s.chars().filter(|c| name_char(*c)).collect()
}

/// Node `path.resolve(p)` (rein lexikalisch, relativ zum Arbeitsordner).
pub fn resolve_path(p: &str) -> PathBuf {
    let base = if Path::new(p).is_absolute() { PathBuf::from("/") } else { std::env::current_dir().unwrap_or_else(|_| "/".into()) };
    let mut out = PathBuf::new();
    for c in base.join(p).components() {
        match c {
            Component::RootDir | Component::Prefix(_) => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(x) => out.push(x),
        }
    }
    if out.as_os_str().is_empty() { "/".into() } else { out }
}

fn base_name(p: &Path) -> String {
    p.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default()
}

fn dir_name(p: &Path) -> PathBuf {
    p.parent().map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
}

/// Profil und Datei für `dvhub-vpn` (Node `{ profile, file }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileRef {
    pub profile: String,
    pub file: String,
}

/// Node `vpnProfileRef(cfgPath, profilesDir)`: nur `<profiles>/<profil>/<datei>`.
pub fn vpn_profile_ref(cfg_path: &str, profiles_dir: &Path) -> Option<ProfileRef> {
    let resolved = resolve_path(cfg_path);
    let dir = dir_name(&resolved);
    if dir_name(&dir) != resolve_path(&profiles_dir.to_string_lossy()) {
        return None;
    }
    let profile = base_name(&dir);
    let file = base_name(&resolved);
    if !matches_class(&profile, 1, 64, name_char) {
        return None;
    }
    let mut it = file.chars();
    let first_ok = it.next().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    if !first_ok || !matches_class(&file[1..], 0, 63, conn_char) {
        return None;
    }
    Some(ProfileRef { profile, file })
}

/// Node `ipsecSourceProfile(cfgPath, profilesDir)`.
pub fn ipsec_source_profile(cfg_path: &str, profiles_dir: &Path) -> Option<String> {
    let resolved = resolve_path(cfg_path);
    if base_name(&resolved) != "ipsec.conf" {
        return None;
    }
    let dir = dir_name(&resolved);
    if dir_name(&dir) != resolve_path(&profiles_dir.to_string_lossy()) {
        return None;
    }
    let name = base_name(&dir);
    matches_class(&name, 1, 64, name_char).then_some(name)
}

/// Node `vpnHelperArgs(proto, action, ref)`.
pub fn vpn_helper_args(proto: &str, action: &str, r: Option<&ProfileRef>) -> Vec<String> {
    let mut a = vec!["-n".to_string(), VPN_HELPER.into(), proto.into(), action.into()];
    if let Some(r) = r {
        a.push(r.profile.clone());
        if Some(r.file.as_str()) != default_profile_file(proto) {
            a.push(r.file.clone());
        }
    }
    a
}

/// Node `extractIPSecConnName(content)`: `/^conn\s+(?!%default\b)(\S+)/m`, nur `[A-Za-z0-9_.-]+`.
pub fn extract_ipsec_conn_name(content: &str) -> Option<String> {
    for line in content.split('\n') {
        let Some(tok) = after_keyword(line, "conn") else { continue };
        if let Some(r) = tok.strip_prefix("%default")
            && !r.starts_with(is_word)
        {
            continue;
        }
        return matches_class(tok, 1, usize::MAX, conn_char).then(|| tok.to_string());
    }
    None
}

/// `notAfter=Dec 20 12:00:00 2026 GMT` → ms (Node `new Date(text)`; hier das Format von `openssl x509 -enddate`
/// und ISO).
pub fn parse_openssl_date(s: &str) -> Option<i64> {
    if let Some(ms) = crate::jsdate::date_parse(s) {
        return Some(ms);
    }
    let p = split_ws(s);
    if p.len() < 4 {
        return None;
    }
    const MON: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let m = MON.iter().position(|x| p[0].len() >= 3 && p[0][..3].eq_ignore_ascii_case(x))? as u32 + 1;
    let d: u32 = p[1].parse().ok()?;
    let t: Vec<u32> = p[2].split(':').map(|x| x.parse().ok()).collect::<Option<Vec<_>>>()?;
    let y: i64 = p[3].parse().ok()?;
    if t.len() != 3 || !(1..=31).contains(&d) || t[0] > 23 || t[1] > 59 || t[2] > 59 {
        return None;
    }
    if let Some(z) = p.get(4)
        && !(z.eq_ignore_ascii_case("GMT") || z.eq_ignore_ascii_case("UTC") || *z == "Z")
    {
        return None;
    }
    let days = dvhub_types::tz::days_from_civil(y, m, d);
    Some(days * 86_400_000 + i64::from(t[0]) * 3_600_000 + i64::from(t[1]) * 60_000 + i64::from(t[2]) * 1000)
}

/// `parseInt(s.trim(), 10) || null`.
fn parse_pid(s: &str) -> Option<i64> {
    let t = js_trim(s);
    let (neg, digits) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    let n: i64 = digits[..end].parse().ok()?;
    let n = if neg { -n } else { n };
    (n != 0).then_some(n)
}

/// Node `toLocaleDateString('de-DE', { year: 'numeric', month: '2-digit', day: '2-digit' })` (Zeitzone des Geräts,
/// hier Europe/Berlin).
fn de_date(ms: i64) -> String {
    let d = dvhub_types::tz::local_date_berlin(ms as f64).unwrap_or_default();
    let p: Vec<&str> = d.split('-').collect();
    if p.len() == 3 { format!("{}.{}.{}", p[2], p[1], p[0]) } else { d }
}

// ── Details (GET /api/vpn/config) ────────────────────────────────────────────────────────────────────────────────────

fn field(f: &mut Vec<Value>, key: &str, value: impl Into<String>) {
    f.push(json!({ "key": key, "value": value.into() }));
}

/// Node `parseOpenVpnDetails(content, details)`: Blöcke werden übersprungen, nie ausgegeben.
pub fn parse_openvpn_details(content: &str, f: &mut Vec<Value>) {
    let mut d: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut in_block = false;
    for raw in split_lines(content) {
        let line = js_trim(raw);
        if line.starts_with('<') && !line.starts_with("</") {
            in_block = true;
            continue;
        }
        if line.starts_with("</") {
            in_block = false;
            continue;
        }
        if in_block || line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let parts: Vec<&str> = line.split(is_space).collect();
        // JS `split(/\s+/)` fasst Leerraum zusammen; nach `trim()` gibt es keine leeren Ränder.
        let parts: Vec<&str> = parts.into_iter().filter(|x| !x.is_empty()).collect();
        d.insert(parts[0].to_lowercase(), parts[1..].join(" "));
    }
    let g = |k: &str| d.get(k).filter(|v| !v.is_empty()).cloned();
    if let Some(v) = g("remote") {
        field(f, "Remote Server", v);
    }
    if let Some(v) = g("proto") {
        field(f, "Protokoll", v.to_uppercase());
    }
    if let Some(v) = g("dev") {
        field(f, "Device", v);
    }
    if let Some(v) = g("port") {
        field(f, "Port", v);
    }
    if let Some(v) = g("resolv-retry") {
        field(f, "DNS Retry", v);
    }
    if let Some(v) = g("keepalive") {
        field(f, "Keepalive", v);
    }
    if d.contains_key("comp-lzo") {
        field(f, "Kompression", "LZO");
    }
    if let Some(v) = g("remote-cert-tls") {
        field(f, "Remote Cert TLS", v);
    }
    if let Some(v) = g("verb") {
        field(f, "Verbosity", v);
    }
    let inline_or = |tagname: &str, k: &str| {
        if content.contains(tagname) { "inline".to_string() } else { g(k).unwrap_or_else(|| "nicht gesetzt".into()) }
    };
    field(f, "CA Zertifikat", inline_or("<ca>", "ca"));
    field(f, "Client Zertifikat", inline_or("<cert>", "cert"));
    field(f, "Private Key", inline_or("<key>", "key"));
    if content.contains("<tls-auth>") || g("tls-auth").is_some() {
        field(f, "TLS Auth", "gesetzt");
    }
    f.push(json!({ "key": "script-security", "value": g("script-security").unwrap_or_else(|| "0".into()), "forced": true }));
    f.push(json!({ "key": "persist-tun", "value": "ja", "forced": true }));
    f.push(json!({ "key": "persist-key", "value": "ja", "forced": true }));
}

/// Node `parseWireGuardDetails(content, details)` (Schlüssel nur die ersten 8 Zeichen).
pub fn parse_wireguard_details(content: &str, f: &mut Vec<Value>) {
    let mut section: Option<String> = None;
    for raw in split_lines(content) {
        let line = js_trim(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(s) = section_name(line) {
            section = Some(s.to_string());
            continue;
        }
        let Some((k, v)) = kv_pair(line) else { continue };
        match (section.as_deref(), k) {
            (Some("Interface"), "Address") => field(f, "Tunnel-Adresse", v),
            (Some("Interface"), "DNS") => field(f, "DNS", v),
            (Some("Interface"), "PrivateKey") => field(f, "Private Key", format!("{}...", utf16_prefix(v, 8))),
            (Some("Peer"), "PublicKey") => field(f, "Peer Public Key", format!("{}...", utf16_prefix(v, 8))),
            (Some("Peer"), "Endpoint") => field(f, "Endpoint", v),
            (Some("Peer"), "AllowedIPs") => field(f, "Allowed IPs", v),
            (Some("Peer"), "PersistentKeepalive") => field(f, "Keepalive", format!("{v}s")),
            _ => {}
        }
    }
}

/// Node `parseIPSecDetails(content, details)`.
pub fn parse_ipsec_details(content: &str, f: &mut Vec<Value>) {
    let mut in_conn = false;
    let mut conn: Option<String> = None;
    for raw in split_lines(content) {
        let line = js_trim(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(n) = after_keyword(line, "conn") {
            in_conn = true;
            if n != "%default" {
                conn = Some(n.to_string());
            }
            continue;
        }
        if kw_space(line, "config") || kw_space(line, "ca") {
            in_conn = false;
            continue;
        }
        let Some((k, v)) = kv_pair(line) else { continue };
        if !in_conn || conn.is_none() {
            continue;
        }
        let label = match k {
            "right" => "Remote Endpoint",
            "rightsubnet" => "Remote Subnet",
            "left" => "Local Endpoint",
            "leftsubnet" => "Local Subnet",
            "authby" => "Auth",
            "auto" => "Auto",
            "ike" => "IKE",
            "esp" => "ESP",
            _ => continue,
        };
        field(f, label, v);
    }
    if let Some(c) = conn {
        field(f, "Connection Name", c);
    }
}

// ── Systemzugriff ────────────────────────────────────────────────────────────────────────────────────────────────────

/// Ereignis eines gestarteten Prozesses (Node `child.stdout/stderr 'data'`, `'exit'`, `'error'`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildEvent {
    Stdout(String),
    Stderr(String),
    Exit(Option<i32>, Option<String>),
    Error(String),
}

/// Ein gestarteter Prozess: Ereignisse und Signal senden.
pub struct Child {
    pub events: mpsc::UnboundedReceiver<ChildEvent>,
    pub kill: Arc<dyn Fn(&str) + Send + Sync>,
    /// Prozessnummer (Node `child.pid`), im Prüf-Modus `None`.
    pub pid: Option<u32>,
}

/// Alles, was der VPN-Manager am System anfasst (Tests und Prüfstand ersetzen es).
#[async_trait::async_trait]
pub trait VpnSys: Send + Sync {
    /// Node `execFileAsync(cmd, args, { timeout })`.
    async fn exec(&self, cmd: &str, args: &[String], timeout_ms: Option<u64>) -> Result<ExecOut, ExecErr>;
    /// Node `spawn(cmd, args, { stdio: ['ignore','pipe','pipe'] })`; `Err` = Start-Fehler (`'error'`).
    fn spawn(&self, cmd: &str, args: &[String]) -> Result<Child, String>;
    /// Node `interfaceExists(iface)`.
    fn iface_exists(&self, iface: &str) -> bool;
    /// Node `processIsOpenvpn(pid)` (`None` = unbekannt).
    fn process_is_openvpn(&self, pid: i64) -> Option<bool>;
    /// Inhalt von [`OPENVPN_PID_FILE`].
    fn read_pid_file(&self) -> Option<String>;
    /// Node `sleep(ms)`.
    async fn sleep(&self, ms: u64);
}

fn pruef_modus() -> bool {
    std::env::var("DVHUB_PRUEF_AUSFUEHRER").is_ok_and(|v| v == "1")
}

/// Node `spawn(cmd, args)`: Ereignisse über einen Kanal; mit `DVHUB_PRUEF_AUSFUEHRER=1` startet nichts (nur der
/// Prüf-Ausführer sieht den Aufruf), der Prozess „läuft“, bis jemand ihn beendet.
pub fn spawn_process(cmd: &str, args: &[String]) -> Result<Child, String> {
    let (tx, rx) = mpsc::unbounded_channel();
    if pruef_modus() {
        let (c, a) = (cmd.to_string(), args.to_vec());
        tokio::spawn(async move {
            let _ = crate::exec::runner().run(&c, &a, 1).await;
        });
        // Sender lebt im Kill-Griff weiter: kein Exit, bis jemand beendet.
        let tx2 = tx.clone();
        return Ok(Child {
            pid: None,
            events: rx,
            kill: Arc::new(move |sig: &str| {
                let _ = tx2.send(ChildEvent::Exit(None, Some(sig.to_string())));
            }),
        });
    }
    let mut c = tokio::process::Command::new(cmd);
    c.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(false);
    let mut child = c.spawn().map_err(|e| e.to_string())?;
    let pid = child.id();
    let pipe = |r: Option<Box<dyn tokio::io::AsyncRead + Send + Unpin>>, tx: mpsc::UnboundedSender<ChildEvent>, out: bool| {
        if let Some(mut r) = r {
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut buf = vec![0u8; 8192];
                while let Ok(n) = r.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let s = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let _ = tx.send(if out { ChildEvent::Stdout(s) } else { ChildEvent::Stderr(s) });
                }
            });
        }
    };
    pipe(child.stdout.take().map(|x| Box::new(x) as _), tx.clone(), true);
    pipe(child.stderr.take().map(|x| Box::new(x) as _), tx.clone(), false);
    let txe = tx.clone();
    tokio::spawn(async move {
        match child.wait().await {
            Ok(st) => {
                #[cfg(unix)]
                let sig = std::os::unix::process::ExitStatusExt::signal(&st).map(signal_name);
                #[cfg(not(unix))]
                let sig: Option<String> = None;
                let _ = txe.send(ChildEvent::Exit(st.code(), sig));
            }
            Err(e) => {
                let _ = txe.send(ChildEvent::Error(e.to_string()));
            }
        }
    });
    Ok(Child {
        pid,
        events: rx,
        kill: Arc::new(move |sig: &str| {
            if let Some(p) = pid {
                // Node `child.kill(sig)`; ohne libc über `kill -<SIG> <pid>`.
                let s = sig.trim_start_matches("SIG").to_string();
                let _ = std::process::Command::new("kill").args([format!("-{s}"), p.to_string()]).status();
            }
        }),
    })
}

/// Echter Systemzugriff. Programme über [`crate::exec::runner`]; mit `DVHUB_PRUEF_AUSFUEHRER=1` startet `spawn`
/// nichts (der Aufruf wird nur beim Prüf-Ausführer vermerkt) und meldet keine Ereignisse.
pub struct RealSys;

#[async_trait::async_trait]
impl VpnSys for RealSys {
    async fn exec(&self, cmd: &str, args: &[String], timeout_ms: Option<u64>) -> Result<ExecOut, ExecErr> {
        crate::exec::runner().run(cmd, args, timeout_ms.unwrap_or(EXEC_DEFAULT_TIMEOUT_MS)).await
    }

    fn spawn(&self, cmd: &str, args: &[String]) -> Result<Child, String> {
        spawn_process(cmd, args)
    }

    fn iface_exists(&self, iface: &str) -> bool {
        matches_class(iface, 1, 15, |c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
            && Path::new(&format!("/sys/class/net/{iface}")).exists()
    }

    fn process_is_openvpn(&self, pid: i64) -> Option<bool> {
        if pid <= 0 {
            return None;
        }
        Some(std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|s| s.trim() == "openvpn"))
    }

    fn read_pid_file(&self) -> Option<String> {
        std::fs::read_to_string(OPENVPN_PID_FILE).ok()
    }

    async fn sleep(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

#[cfg(unix)]
fn signal_name(n: i32) -> String {
    match n {
        1 => "SIGHUP",
        2 => "SIGINT",
        9 => "SIGKILL",
        15 => "SIGTERM",
        _ => return format!("SIG{n}"),
    }
    .into()
}

/// Node `CONFIG_DIR/vpn`: `dirname(DV_APP_CONFIG)` oder `/etc/dvhub`.
pub fn default_vpn_dir() -> PathBuf {
    let base = std::env::var("DV_APP_CONFIG")
        .ok()
        .filter(|s| !s.is_empty())
        .map_or_else(|| PathBuf::from("/etc/dvhub"), |p| dir_name(Path::new(&p)));
    base.join("vpn")
}

// ── Manager ──────────────────────────────────────────────────────────────────────────────────────────────────────────

/// Mitgegebene Zertifikats-/Schlüsseldateien beim Import (Node `certFiles`).
#[derive(Debug, Clone, Default)]
pub struct CertFiles {
    pub ca: Option<String>,
    pub cert: Option<String>,
    pub key: Option<String>,
    pub ta: Option<String>,
    pub secrets: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Redirect {
    iface: String,
    from: i64,
    to: i64,
}

struct Inner {
    vpn: Map<String, Value>,
    child_kill: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    openvpn_pid: Option<i64>,
    watchdog: Option<JoinHandle<()>>,
    reconnect: Option<JoinHandle<()>>,
    cert_check: Option<JoinHandle<()>>,
    backoff_ms: i64,
    fail_count: i64,
    starting: bool,
    /// Gesetzt, sobald ein Stopp beginnt: ein dabei endender Prozess löst keine Wiederverbindung aus; `start` löscht es.
    manual_stop: bool,
    /// Der Nutzer hat bewusst getrennt (Stopp von außen): WireGuard und IPsec werden nicht weiter versucht.
    user_stop: bool,
    /// Der laufende Start kam bis zum Aufbau (Profil brauchbar): ein Fehlschlag kann am Netz liegen und wird wiederholt.
    tried: bool,
    /// Das WireGuard-Profil ist erkennbar unbrauchbar: weitere Versuche ändern daran nichts.
    broken: bool,
    redirect_wanted: Option<(i64, i64)>,
    redirect_applied: Option<Redirect>,
    redirect_cleared: bool,
    redirect_error: Option<String>,
}

fn initial_vpn() -> Map<String, Value> {
    let v = json!({
        "enabled": false, "status": "disconnected", "protocol": "openvpn", "tunIp": null, "remoteIp": null,
        "upSince": null, "uptimeSeconds": 0, "bytesSent": 0, "bytesReceived": 0, "lastModbusActivity": null,
        "reconnectAttempts": 0, "lastReconnectAt": null, "lastError": null, "certExpiry": null,
        "certDaysRemaining": null, "watchdogOk": false, "profileName": null
    });
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// Node `createVpnManager(ctx)`.
pub struct VpnManager {
    ctx: Ctx,
    sys: Arc<dyn VpnSys>,
    vpn_dir: PathBuf,
    profiles_dir: PathBuf,
    inner: Mutex<Inner>,
    writer: Option<SliceWriter>,
}

fn err_text(e: &ExecErr) -> String {
    if !e.stderr.is_empty() { e.stderr.clone() } else { e.message.clone() }
}

impl VpnManager {
    /// Betrieb: echter Systemzugriff, Profile unter [`default_vpn_dir`].
    pub fn new(ctx: Ctx) -> Arc<Self> {
        Self::with_sys(ctx, Arc::new(RealSys), default_vpn_dir())
    }

    /// Mit eigenem Systemzugriff und Ordner (Tests, Prüfstand).
    pub fn with_sys(ctx: Ctx, sys: Arc<dyn VpnSys>, vpn_dir: PathBuf) -> Arc<Self> {
        let writer = ctx.state.writer(Slice::Vpn).ok();
        let me = Arc::new(Self {
            profiles_dir: vpn_dir.join("profiles"),
            vpn_dir,
            ctx,
            sys,
            inner: Mutex::new(Inner {
                vpn: initial_vpn(),
                child_kill: None,
                openvpn_pid: None,
                watchdog: None,
                reconnect: None,
                cert_check: None,
                backoff_ms: 5000,
                fail_count: 0,
                starting: false,
                manual_stop: false,
                user_stop: false,
                tried: false,
                broken: false,
                redirect_wanted: None,
                redirect_applied: None,
                redirect_cleared: false,
                redirect_error: None,
            }),
            writer,
        });
        me.publish();
        me
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn publish(&self) {
        if let Some(w) = &self.writer {
            w.set(Value::Object(self.lock().vpn.clone()));
        }
    }

    /// `state.vpn[k] = v`.
    fn set(&self, pairs: &[(&str, Value)]) {
        {
            let mut g = self.lock();
            for (k, v) in pairs {
                g.vpn.insert((*k).to_string(), v.clone());
            }
        }
        self.publish();
    }

    fn get(&self, k: &str) -> Value {
        self.lock().vpn.get(k).cloned().unwrap_or(Value::Null)
    }

    fn status_is(&self, s: &str) -> bool {
        self.get("status").as_str() == Some(s)
    }

    fn log(&self, event: &str, details: Value) {
        push_log(&self.ctx, event, details);
    }

    fn now(&self) -> i64 {
        self.ctx.clock.now_ms()
    }

    fn vpn_cfg(&self) -> Value {
        let c = self.ctx.config.effective();
        match c.get("vpn") {
            Some(v) if truthy(Some(v)) => v.clone(),
            _ => json!({}),
        }
    }

    fn cfg_proto(&self) -> String {
        let vc = self.vpn_cfg();
        if truthy(vc.get("protocol")) { to_js_string(vc.get("protocol")) } else { "openvpn".into() }
    }

    fn watchdog_cfg(&self, k: &str, def: i64) -> i64 {
        let v = to_number(self.vpn_cfg().get("watchdog").and_then(|w| w.get(k)));
        if v.is_finite() && v != 0.0 { v as i64 } else { def }
    }

    fn watchdog_enabled(&self) -> bool {
        truthy(self.vpn_cfg().get("watchdog").and_then(|w| w.get("enabled")))
    }

    /// Node `profileDir(name)`.
    pub fn profile_dir(&self, name: Option<&Value>) -> PathBuf {
        self.profiles_dir.join(sanitize_profile_name(name))
    }

    /// Node `configPath(name)` (Protokoll aus der Konfig).
    fn config_path(&self, name: Option<&Value>) -> PathBuf {
        let file = match self.cfg_proto().as_str() {
            "wireguard" => "wg0.conf",
            "ipsec" => "ipsec.conf",
            _ => "client.ovpn",
        };
        self.profile_dir(name).join(file)
    }

    /// `vc.configPath || configPath(vc.profileName)`.
    fn cfg_path(&self) -> String {
        let vc = self.vpn_cfg();
        if truthy(vc.get("configPath")) {
            to_js_string(vc.get("configPath"))
        } else {
            self.config_path(vc.get("profileName")).to_string_lossy().into_owned()
        }
    }

    fn tun_interface(&self) -> &'static str {
        if self.cfg_proto() == "wireguard" { "wg0" } else { "tun0" }
    }

    async fn ipsec_conn_name(&self) -> Option<String> {
        let content = tokio::fs::read_to_string(self.cfg_path()).await.ok()?;
        extract_ipsec_conn_name(&content)
    }

    async fn exec(&self, cmd: &str, args: &[&str], timeout: Option<u64>) -> Result<ExecOut, ExecErr> {
        let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        self.sys.exec(cmd, &a, timeout).await
    }

    async fn write_0600(path: &Path, data: &str) -> std::io::Result<()> {
        dvhub_core::disk::blocking(|| {
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            use std::io::Write;
            o.open(path)?.write_all(data.as_bytes())
        })
    }

    // ── Import ──

    /// Node `importConfig(content, certFiles)`.
    pub async fn import_config(self: &Arc<Self>, content: &str, files: &CertFiles) -> Result<Value, String> {
        let vc = self.vpn_cfg();
        let proto = self.cfg_proto();
        let name = if truthy(vc.get("profileName")) { vc["profileName"].clone() } else { json!("direktvermarkter") };
        let dir = self.profile_dir(vc.get("profileName"));
        let io = |e: std::io::Error| e.to_string();
        if proto == "wireguard" {
            let v = validate_wireguard(content);
            if v["valid"] != true {
                return Ok(json!({ "ok": false, "errors": v["errors"] }));
            }
            dvhub_core::disk::blocking(|| std::fs::create_dir_all(&dir)).map_err(io)?;
            Self::write_0600(&dir.join("wg0.conf"), content).await.map_err(io)?;
            self.log("vpn_config_imported", json!({ "profile": name, "protocol": "wireguard" }));
            return Ok(json!({ "ok": true, "profile": name }));
        }
        if proto == "ipsec" {
            let v = validate_ipsec(content);
            if v["valid"] != true {
                return Ok(json!({ "ok": false, "errors": v["errors"] }));
            }
            let s = validate_profile_file("ipsec.secrets", files.secrets.as_deref().unwrap_or(""), true);
            if s["valid"] != true {
                return Ok(json!({ "ok": false, "errors": s["errors"] }));
            }
            dvhub_core::disk::blocking(|| std::fs::create_dir_all(&dir)).map_err(io)?;
            Self::write_0600(&dir.join("ipsec.conf"), content).await.map_err(io)?;
            if let Some(s) = files.secrets.as_deref().filter(|s| !s.is_empty()) {
                Self::write_0600(&dir.join("ipsec.secrets"), s).await.map_err(io)?;
            }
            for (f, d) in [("ca.crt", &files.ca), ("client.crt", &files.cert), ("client.key", &files.key)] {
                if let Some(d) = d.as_deref().filter(|s| !s.is_empty()) {
                    Self::write_0600(&dir.join(f), d).await.map_err(io)?;
                }
            }
            let conn = v["connections"].get(0).cloned().unwrap_or(Value::Null);
            let mut d = json!({ "profile": name, "protocol": "ipsec" });
            if !conn.is_null() {
                d["connection"] = conn;
            }
            self.log("vpn_config_imported", d);
            if files.cert.as_deref().is_some_and(|s| !s.is_empty()) || files.ca.as_deref().is_some_and(|s| !s.is_empty()) {
                self.check_cert_expiry().await;
            }
            return Ok(json!({ "ok": true, "profile": name }));
        }
        let v = validate_ovpn(content);
        if v["valid"] != true {
            return Ok(json!({ "ok": false, "errors": v["errors"] }));
        }
        dvhub_core::disk::blocking(|| std::fs::create_dir_all(&dir)).map_err(io)?;
        Self::write_0600(&dir.join("client.ovpn"), &build_secure_config(content)).await.map_err(io)?;
        for (f, d) in [("ca.crt", &files.ca), ("client.crt", &files.cert), ("client.key", &files.key), ("ta.key", &files.ta)] {
            if let Some(d) = d.as_deref().filter(|s| !s.is_empty()) {
                Self::write_0600(&dir.join(f), d).await.map_err(io)?;
            }
        }
        self.log("vpn_config_imported", json!({ "profile": name, "protocol": "openvpn" }));
        self.check_cert_expiry().await;
        Ok(json!({ "ok": true, "profile": name }))
    }

    /// Node `validateConfig(content)` (Protokoll aus der Konfig).
    pub fn validate_config(&self, content: &str) -> Value {
        match self.cfg_proto().as_str() {
            "wireguard" => validate_wireguard(content),
            "ipsec" => validate_ipsec(content),
            _ => validate_ovpn(content),
        }
    }

    // ── Zertifikat ──

    fn clear_cert(&self) {
        self.set(&[("certExpiry", Value::Null), ("certDaysRemaining", Value::Null)]);
    }

    /// Node `checkCertExpiry()`.
    pub async fn check_cert_expiry(&self) {
        let dir = self.profile_dir(self.vpn_cfg().get("profileName"));
        let cert = dir.join("client.crt");
        if !cert.exists() {
            return self.extract_inline_cert_expiry(&dir).await;
        }
        match self.exec("openssl", &["x509", "-enddate", "-noout", "-in", &cert.to_string_lossy()], None).await {
            Ok(o) => self.parse_cert_expiry(&o.stdout),
            Err(_) => self.clear_cert(),
        }
    }

    async fn extract_inline_cert_expiry(&self, dir: &Path) {
        let Ok(ovpn) = tokio::fs::read_to_string(dir.join("client.ovpn")).await else {
            return self.clear_cert();
        };
        let Some(start) = ovpn.find("<cert>") else { return };
        let body = &ovpn[start + 6..];
        let Some(end) = body.find("</cert>") else { return };
        let tmp = self.vpn_dir.join(".tmp-cert-check.pem");
        if Self::write_0600(&tmp, js_trim(&body[..end])).await.is_err() {
            return self.clear_cert();
        }
        let r = self.exec("openssl", &["x509", "-enddate", "-noout", "-in", &tmp.to_string_lossy()], None).await;
        let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(&tmp));
        match r {
            Ok(o) => self.parse_cert_expiry(&o.stdout),
            Err(_) => self.clear_cert(),
        }
    }

    fn parse_cert_expiry(&self, out: &str) {
        let Some(i) = out.find("notAfter=") else { return };
        let rest = &out[i + 9..];
        let line = rest.split(['\n', '\r', '\u{2028}', '\u{2029}']).next().unwrap_or("");
        if line.is_empty() {
            return;
        }
        let Some(ms) = parse_openssl_date(js_trim(line)) else { return };
        let days = (ms - self.now()).div_euclid(86_400_000);
        let iso = crate::jsdate::iso(ms);
        self.set(&[("certExpiry", json!(iso)), ("certDaysRemaining", json!(days))]);
        if days <= 30 {
            self.log("vpn_cert_expiry_warning", json!({ "daysRemaining": days, "expiry": iso }));
        }
    }

    // ── Lebenszyklus ──

    fn start_error(&self, msg: String, proto: Option<&str>) {
        self.set(&[("status", json!("error")), ("lastError", json!(msg))]);
        let mut d = json!({ "error": msg });
        if let Some(p) = proto {
            d["protocol"] = json!(p);
        }
        self.log("vpn_start_error", d);
    }

    /// Node `startTunnel()`. `Err` nur, wo Node wirft (IPsec-Profil zwischen Prüfung und Start unlesbar).
    ///
    /// Anders als Node: Scheitert bei WireGuard oder IPsec schon der erste Aufbau (nach einem Stromausfall ist das Netz oft
    /// später da als DVhub), geht es mit wachsendem Abstand weiter, bis der Tunnel steht oder jemand trennt (T10-1).
    /// OpenVPN versucht es in seinem eigenen Prozess weiter.
    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        self.lock().user_stop = false;
        let r = self.start_once().await;
        if self.stopped_meanwhile().await {
            return r;
        }
        let retry = self.get("protocol").as_str() != Some("openvpn") && self.status_is("error") && {
            let g = self.lock();
            g.tried && !g.broken
        };
        if retry && self.watchdog_enabled() && !self.switched_off() {
            self.schedule_reconnect(true);
        }
        r
    }

    /// `vpn.enabled` steht ausdrücklich auf aus (WireGuard, IPsec): keine Wiederholungen mehr. OpenVPN bleibt wie bisher.
    fn switched_off(&self) -> bool {
        self.get("protocol").as_str() != Some("openvpn") && self.vpn_cfg().get("enabled") == Some(&Value::Bool(false))
    }

    /// Kam der bewusste Stopp während eines Aufbaus (WireGuard, IPsec), wird dessen Ergebnis wieder abgebaut.
    async fn stopped_meanwhile(self: &Arc<Self>) -> bool {
        if !self.lock().user_stop || self.get("protocol").as_str() == Some("openvpn") {
            return false;
        }
        let _ = self.stop_once().await;
        true
    }

    async fn start_once(self: &Arc<Self>) -> Result<(), String> {
        {
            let mut g = self.lock();
            if g.starting {
                return Ok(());
            }
            g.starting = true;
            g.manual_stop = false;
            g.tried = false;
            g.broken = false;
        }
        let r = self.start_inner().await;
        self.lock().starting = false;
        r
    }

    async fn start_inner(self: &Arc<Self>) -> Result<(), String> {
        let vc = self.vpn_cfg();
        let proto = self.cfg_proto();
        let cfg_path = self.cfg_path();
        if !Path::new(&cfg_path).exists() {
            self.start_error(format!("VPN config not found: {cfg_path}"), None);
            return Ok(());
        }
        match tokio::fs::read(&cfg_path).await {
            Ok(b) => {
                let check = validate_by_protocol(&proto, &String::from_utf8_lossy(&b), true);
                if check["valid"] != true {
                    let errs: Vec<String> =
                        check["errors"].as_array().map(|a| a.iter().map(|e| to_js_string(Some(e))).collect()).unwrap_or_default();
                    self.start_error(format!("VPN-Profil abgelehnt: {}", errs.join("; ")), Some(&proto));
                    return Ok(());
                }
            }
            Err(e) => {
                self.start_error(format!("VPN-Profil nicht lesbar: {e}"), Some(&proto));
                return Ok(());
            }
        }
        let mut pref = None;
        if proto != "ipsec" {
            pref = vpn_profile_ref(&cfg_path, &self.profiles_dir);
            let ok = pref.as_ref().is_some_and(|r| r.file.ends_with(if proto == "wireguard" { ".conf" } else { ".ovpn" }));
            if !ok {
                let def = default_profile_file(&proto).unwrap_or("undefined");
                self.start_error(
                    format!(
                        "VPN-Profil muss im Profilordner liegen: {}/<Profil>/{def} (ist: {cfg_path})",
                        self.profiles_dir.to_string_lossy()
                    ),
                    Some(&proto),
                );
                return Ok(());
            }
        }
        let profile = sanitize_profile_name(vc.get("profileName"));
        self.set(&[("status", json!("connecting")), ("enabled", json!(true)), ("protocol", json!(proto)), ("profileName", json!(profile))]);
        self.log("vpn_connecting", json!({ "profile": profile, "protocol": proto }));
        self.lock().tried = true;
        match proto.as_str() {
            "wireguard" => self.start_wireguard(pref.as_ref()).await,
            "ipsec" => self.start_ipsec(&cfg_path).await?,
            _ => self.start_openvpn(pref.as_ref()).await,
        }
        Ok(())
    }

    async fn start_openvpn(self: &Arc<Self>, pref: Option<&ProfileRef>) {
        match self.sys.spawn("sudo", &vpn_helper_args("openvpn", "up", pref)) {
            Ok(child) => {
                self.lock().child_kill = Some(Arc::clone(&child.kill));
                let me = Arc::clone(self);
                tokio::spawn(async move { me.child_events(child.events).await });
            }
            Err(e) => self.on_child_error(&e),
        }
        let got = self.wait_for_interface("tun0", 30_000).await;
        if !got && self.status_is("connecting") {
            self.set(&[("status", json!("error")), ("lastError", json!("Timeout waiting for tun interface"))]);
            self.log("vpn_tun_timeout", json!({}));
        }
        if self.status_is("connecting") {
            // Node ruft `onTunnelUp()` hier ohne `await`: der Rest läuft nach dem Start weiter.
            if self.tunnel_up_sync() {
                let me = Arc::clone(self);
                tokio::spawn(async move { me.tunnel_up_rest().await });
            }
        }
        if self.watchdog_enabled() {
            self.start_watchdog();
        }
        self.start_cert_check();
    }

    fn on_child_error(&self, msg: &str) {
        self.set(&[("status", json!("error")), ("lastError", json!(msg))]);
        self.log("vpn_process_error", json!({ "error": msg }));
        let mut g = self.lock();
        g.child_kill = None;
        g.openvpn_pid = None;
    }

    async fn child_events(self: Arc<Self>, mut rx: mpsc::UnboundedReceiver<ChildEvent>) {
        let mut last_stderr = String::new();
        while let Some(ev) = rx.recv().await {
            match ev {
                ChildEvent::Stdout(s) => {
                    if js_trim(&s).contains("Initialization Sequence Completed") && self.tunnel_up_sync() {
                        let me = Arc::clone(&self);
                        tokio::spawn(async move { me.tunnel_up_rest().await });
                    }
                }
                ChildEvent::Stderr(s) => {
                    let line = js_trim(&s);
                    if !line.is_empty() {
                        last_stderr = utf16_prefix(line.split('\n').next_back().unwrap_or(""), 300);
                        self.log("vpn_stderr", json!({ "message": utf16_prefix(line, 200) }));
                    }
                }
                ChildEvent::Error(e) => self.on_child_error(&e),
                ChildEvent::Exit(code, signal) => {
                    let was_connected = self.status_is("connected");
                    if !self.status_is("disconnected") {
                        self.set(&[("status", json!("disconnected"))]);
                    }
                    {
                        let mut g = self.lock();
                        g.child_kill = None;
                        g.openvpn_pid = None;
                    }
                    if !was_connected && code.is_some_and(|c| c != 0) && !last_stderr.is_empty() {
                        self.set(&[("lastError", json!(last_stderr))]);
                    }
                    self.log("vpn_process_exit", json!({ "code": code, "signal": signal }));
                    // Ein bestätigter unerwarteter Prozessabbruch zählt sofort als Wiederverbindungsgrund, ein manueller Stopp nie.
                    if was_connected && self.watchdog_enabled() && !self.lock().manual_stop {
                        self.schedule_reconnect(true);
                    }
                    break;
                }
            }
        }
    }

    async fn start_wireguard(self: &Arc<Self>, pref: Option<&ProfileRef>) {
        if let Err(e) = self.sys.exec("sudo", &vpn_helper_args("wireguard", "up", pref), None).await {
            let profile = pref.map(|r| self.profiles_dir.join(&r.profile).join(&r.file));
            let text = profile.and_then(|p| std::fs::read_to_string(p).ok());
            self.lock().broken = wireguard_unusable(text.as_deref(), &e.stderr);
            let last = js_trim(&e.stderr).split('\n').next_back().unwrap_or("").to_string();
            let msg = if !last.is_empty() {
                last
            } else if !e.message.is_empty() {
                e.message
            } else {
                "wg-quick up failed".into()
            };
            self.start_error(msg, Some("wireguard"));
            return;
        }
        if !self.wait_for_interface("wg0", 15_000).await {
            self.set(&[("status", json!("error")), ("lastError", json!("Timeout waiting for wg0 interface"))]);
            self.log("vpn_tun_timeout", json!({ "interface": "wg0" }));
            return;
        }
        self.on_tunnel_up().await;
        if self.watchdog_enabled() {
            self.start_watchdog();
        }
    }

    async fn start_ipsec(self: &Arc<Self>, cfg_path: &str) -> Result<(), String> {
        let content = tokio::fs::read_to_string(cfg_path).await.map_err(|e| e.to_string())?;
        let Some(conn) = extract_ipsec_conn_name(&content) else {
            self.start_error("No named connection found in ipsec.conf".into(), Some("ipsec"));
            return Ok(());
        };
        let r: Result<(), String> = async {
            let safe = sanitize_profile_name(Some(&self.get("profileName")));
            if !matches_class(&safe, 1, usize::MAX, name_char) {
                return Err("invalid profileName (empty after sanitation)".into());
            }
            let Some(src) = ipsec_source_profile(cfg_path, &self.profiles_dir) else {
                return Err(format!(
                    "IPsec-Profil muss unter {}/<Profil>/ipsec.conf liegen (ist: {cfg_path})",
                    self.profiles_dir.to_string_lossy()
                ));
            };
            let mut args = vec!["-n", IPSEC_LINK_HELPER, "link", &safe];
            if src != safe {
                args.push(&src);
            }
            let m = |e: ExecErr| {
                if !e.message.is_empty() {
                    e.message
                } else if !e.stderr.is_empty() {
                    e.stderr
                } else {
                    "ipsec up failed".into()
                }
            };
            let linked = self.exec("sudo", &args, None).await.map_err(m)?;
            // Weggelassene Einstellungen, alte Fassung bei vollem Datenträger: sonst sähe es niemand.
            if !linked.stderr.trim().is_empty() {
                self.log("vpn_ipsec_profile_warning", json!({ "profile": safe, "detail": linked.stderr.trim() }));
            }
            self.exec("sudo", &["ipsec", "reload"], None).await.map_err(m)?;
            self.sys.sleep(1000).await;
            self.exec("sudo", &["ipsec", "up", &conn], Some(30_000)).await.map_err(m)?;
            Ok(())
        }
        .await;
        if let Err(msg) = r {
            self.set(&[("status", json!("error")), ("lastError", json!(msg))]);
            self.log("vpn_start_error", json!({ "error": msg, "protocol": "ipsec", "connection": conn }));
            return Ok(());
        }
        if !self.check_ipsec_sa(&conn).await {
            self.start_error(format!("IPSec SA not established for {conn}"), Some("ipsec"));
            return Ok(());
        }
        self.on_tunnel_up().await;
        if self.watchdog_enabled() {
            self.start_watchdog();
        }
        self.start_cert_check();
        Ok(())
    }

    async fn check_ipsec_sa(&self, conn: &str) -> bool {
        match self.exec("sudo", &["ipsec", "status", conn], None).await {
            Ok(o) => o.stdout.contains("ESTABLISHED") || o.stdout.contains("INSTALLED"),
            Err(_) => false,
        }
    }

    /// Synchroner Teil von Node `onTunnelUp()`; `false`, wenn schon verbunden.
    fn tunnel_up_sync(&self) -> bool {
        if self.status_is("connected") {
            return false;
        }
        let now = crate::jsdate::iso(self.now());
        self.set(&[
            ("status", json!("connected")),
            ("upSince", json!(now)),
            ("reconnectAttempts", json!(0)),
            ("lastError", Value::Null),
            ("watchdogOk", json!(true)),
        ]);
        let mut g = self.lock();
        g.backoff_ms = 5000;
        g.fail_count = 0;
        true
    }

    async fn tunnel_up_rest(self: &Arc<Self>) {
        let iface = self.tun_interface();
        if let Ok(o) = self.exec("ip", &["addr", "show", iface], None).await
            && let Some(ip) = first_inet(&o.stdout)
        {
            self.set(&[("tunIp", json!(ip))]);
        }
        if self.get("protocol").as_str() == Some("openvpn")
            && let Some(s) = self.sys.read_pid_file()
        {
            self.lock().openvpn_pid = parse_pid(&s);
        }
        self.log(
            "vpn_connected",
            json!({ "tunIp": self.get("tunIp"), "profile": self.get("profileName"), "protocol": self.get("protocol") }),
        );
        if self.get("protocol").as_str() != Some("wireguard") {
            self.check_cert_expiry().await;
        }
        self.apply_modbus_redirect().await;
    }

    /// Node `onTunnelUp()`.
    async fn on_tunnel_up(self: &Arc<Self>) {
        if self.tunnel_up_sync() {
            self.tunnel_up_rest().await;
        }
    }

    async fn wait_for_interface(&self, iface: &str, timeout_ms: i64) -> bool {
        let start = self.now();
        while self.now() - start < timeout_ms {
            if self.sys.iface_exists(iface) {
                return true;
            }
            self.sys.sleep(1000).await;
        }
        false
    }

    // ── Modbus-Umleitung ──

    /// `false`, wenn eine bekannte Regel nicht entfernt werden konnte: Zustand bleibt
    /// stehen, der Fehler wird angezeigt und die Löschung beim nächsten Abgleich wiederholt.
    async fn remove_modbus_redirect(&self) -> bool {
        if let Err(e) = self.exec("sudo", &["-n", MODBUS_REDIRECT_HELPER, "del"], None).await {
            let msg = utf16_prefix(&err_text(&e), 200);
            self.log("vpn_modbus_redirect_del_failed", json!({ "error": msg }));
            let mut g = self.lock();
            if g.redirect_applied.is_some() {
                g.redirect_cleared = false;
                g.redirect_error = Some(format!("Umleitung nicht entfernt: {msg}"));
                return false;
            }
        }
        let applied = self.lock().redirect_applied.take();
        if let Some(a) = applied {
            self.log("vpn_modbus_redirect_removed", json!({ "iface": a.iface, "fromPort": a.from, "toPort": a.to }));
        }
        self.lock().redirect_cleared = true;
        true
    }

    async fn apply_modbus_redirect(&self) {
        let (want, applied, cleared) = {
            let g = self.lock();
            (g.redirect_wanted, g.redirect_applied.clone(), g.redirect_cleared)
        };
        let Some((from, to)) = want else {
            if (applied.is_some() || !cleared) && !self.remove_modbus_redirect().await {
                return;
            }
            self.lock().redirect_error = None;
            return;
        };
        if !self.status_is("connected") {
            return;
        }
        let proto = if truthy(Some(&self.get("protocol"))) { to_js_string(Some(&self.get("protocol"))) } else { self.cfg_proto() };
        if proto == "ipsec" {
            self.lock().redirect_error = Some("IPsec: kein Tunnel-Interface für die Umleitung".into());
            return;
        }
        let iface = self.tun_interface();
        if applied.as_ref().is_some_and(|a| a.iface == iface && a.from == from && a.to == to) {
            return;
        }
        let (fs, ts) = (from.to_string(), to.to_string());
        match self.exec("sudo", &["-n", MODBUS_REDIRECT_HELPER, "add", iface, &fs, &ts], None).await {
            Ok(_) => {
                {
                    let mut g = self.lock();
                    g.redirect_applied = Some(Redirect { iface: iface.into(), from, to });
                    g.redirect_cleared = false;
                    g.redirect_error = None;
                }
                self.log("vpn_modbus_redirect_set", json!({ "iface": iface, "fromPort": from, "toPort": to }));
            }
            Err(e) => {
                let msg = utf16_prefix(js_trim(&err_text(&e)), 200);
                {
                    let mut g = self.lock();
                    g.redirect_applied = None;
                    g.redirect_error = Some(msg.clone());
                }
                self.log("vpn_modbus_redirect_failed", json!({ "iface": iface, "fromPort": from, "toPort": to, "error": msg }));
            }
        }
    }

    /// Node `setModbusRedirect(want)`: `{ fromPort, toPort }` oder `None` (Modbus-Server auf dem eigentlichen Port).
    pub async fn set_modbus_redirect(&self, want: Option<&Value>) {
        let port =
            |v: Option<&Value>| v.and_then(Value::as_f64).filter(|x| x.fract() == 0.0 && (1.0..=65535.0).contains(x)).map(|x| x as i64);
        let next = want.filter(|w| truthy(Some(w))).and_then(|w| {
            let (f, t) = (port(w.get("fromPort")), port(w.get("toPort")));
            match (f, t) {
                (Some(f), Some(t)) if f != t => Some((f, t)),
                _ => None,
            }
        });
        if let Some(w) = want.filter(|w| truthy(Some(w)))
            && next.is_none()
        {
            let s = |k: &str| match w.get(k) {
                None => "undefined".to_string(),
                v => to_js_string(v),
            };
            self.log("vpn_modbus_redirect_invalid", json!({ "fromPort": s("fromPort"), "toPort": s("toPort") }));
        }
        self.lock().redirect_wanted = next;
        self.apply_modbus_redirect().await;
    }

    fn modbus_redirect_status(&self) -> Value {
        let g = self.lock();
        let a = g.redirect_applied.as_ref();
        let w = g.redirect_wanted;
        json!({
            "active": a.is_some(),
            "iface": a.map(|x| x.iface.clone()),
            "fromPort": a.map(|x| x.from).or(w.map(|x| x.0)),
            "toPort": a.map(|x| x.to).or(w.map(|x| x.1)),
            "error": g.redirect_error,
        })
    }

    // ── Stopp ──

    /// Node `stopTunnel()`, von außen: danach versucht DVhub nicht mehr zu verbinden.
    pub async fn stop(self: &Arc<Self>) -> Result<(), String> {
        self.lock().user_stop = true;
        let r = self.stop_once().await;
        if r.is_err() {
            self.lock().user_stop = false;
        }
        r
    }

    async fn stop_once(self: &Arc<Self>) -> Result<(), String> {
        self.take_down(false).await
    }

    /// Abbauen. `retrying`: gleich folgt der nächste Aufbau desselben Profils. Dann bleibt die geprüfte IPsec-Fassung in
    /// `/etc/ipsec.d` liegen; bei vollem Datenträger gilt sie weiter, eine neue ließe sich nicht schreiben.
    async fn take_down(self: &Arc<Self>, retrying: bool) -> Result<(), String> {
        self.lock().manual_stop = true;
        self.stop_watchdog();
        self.stop_cert_check();
        let sp = self.get("protocol");
        let proto = if truthy(Some(&sp)) { to_js_string(Some(&sp)) } else { self.cfg_proto() };
        let down = match proto.as_str() {
            "wireguard" => self.stop_wireguard().await,
            "ipsec" => self.stop_ipsec(retrying).await,
            _ => {
                self.stop_openvpn().await;
                Ok(())
            }
        };
        if let Err(e) = down {
            // Tunnel steht noch: nicht als getrennt melden, Überwachung wieder an.
            self.set(&[("lastError", json!(e))]);
            self.log("vpn_stop_failed", json!({ "protocol": proto, "error": e }));
            self.lock().manual_stop = false;
            if self.watchdog_enabled() && self.status_is("connected") {
                self.start_watchdog();
            }
            return Err(e);
        }
        self.set(&[("status", json!("disconnected")), ("tunIp", Value::Null), ("upSince", Value::Null), ("watchdogOk", json!(false))]);
        if self.lock().redirect_applied.is_some() {
            self.remove_modbus_redirect().await;
        }
        self.log("vpn_stopped", json!({ "protocol": proto }));
        Ok(())
    }

    async fn stop_openvpn(&self) {
        let (pid, kill) = {
            let g = self.lock();
            (g.openvpn_pid, g.child_kill.clone())
        };
        if pid.is_some() || kill.is_some() {
            let _ = self.sys.exec("sudo", &vpn_helper_args("openvpn", "down", None), None).await;
        }
        if let Some(k) = kill {
            k("SIGTERM");
            self.sys.sleep(2000).await;
            if let Some(k) = self.lock().child_kill.clone() {
                k("SIGKILL");
            }
        }
        let mut g = self.lock();
        g.child_kill = None;
        g.openvpn_pid = None;
    }

    async fn stop_wireguard(&self) -> Result<(), String> {
        let vc = self.vpn_cfg();
        let r = vpn_profile_ref(&self.cfg_path(), &self.profiles_dir).unwrap_or_else(|| {
            let sp = self.get("profileName");
            let name = if truthy(Some(&sp)) { sanitize_profile_name(Some(&sp)) } else { sanitize_profile_name(vc.get("profileName")) };
            ProfileRef { profile: name, file: "wg0.conf".into() }
        });
        match self.sys.exec("sudo", &vpn_helper_args("wireguard", "down", Some(&r)), None).await {
            Ok(_) => Ok(()),
            // Befehl scheitert: nur ein Fehler, wenn das Interface noch da ist.
            Err(e) if self.sys.iface_exists(self.tun_interface()) => {
                let last = js_trim(&e.stderr).split('\n').next_back().unwrap_or("").to_string();
                Err(if !last.is_empty() {
                    last
                } else if !e.message.is_empty() {
                    e.message
                } else {
                    "wg-quick down failed".into()
                })
            }
            Err(_) => Ok(()),
        }
    }

    async fn stop_ipsec(&self, retrying: bool) -> Result<(), String> {
        let mut result = Ok(());
        if let Some(c) = self.ipsec_conn_name().await
            && let Err(e) = self.exec("sudo", &["ipsec", "down", &c], None).await
            && self.check_ipsec_sa(&c).await
        {
            let last = js_trim(&e.stderr).split('\n').next_back().unwrap_or("").to_string();
            result = Err(if !last.is_empty() {
                last
            } else if !e.message.is_empty() {
                e.message
            } else {
                "ipsec down failed".into()
            });
        }
        let sp = self.get("profileName");
        let safe =
            if truthy(Some(&sp)) { sanitize_profile_name(Some(&sp)) } else { sanitize_profile_name(self.vpn_cfg().get("profileName")) };
        if !(retrying && safe == sanitize_profile_name(self.vpn_cfg().get("profileName"))) {
            let _ = self.exec("sudo", &["-n", IPSEC_LINK_HELPER, "unlink", &safe], None).await;
            let _ = self.exec("sudo", &["ipsec", "reload"], None).await;
        }
        result
    }

    /// Node `restartTunnel()`.
    pub async fn restart(self: &Arc<Self>) -> Result<(), String> {
        self.stop().await?;
        self.sys.sleep(1000).await;
        self.start().await
    }

    // ── Watchdog ──

    fn start_watchdog(self: &Arc<Self>) {
        self.stop_watchdog();
        let interval = self.watchdog_cfg("intervalMs", 10_000).max(1) as u64;
        let me = Arc::clone(self);
        let h = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(interval)).await;
                me.health_check().await;
            }
        });
        self.lock().watchdog = Some(h);
    }

    fn stop_watchdog(&self) {
        let mut g = self.lock();
        if let Some(h) = g.watchdog.take() {
            h.abort();
        }
        if let Some(h) = g.reconnect.take() {
            h.abort();
        }
    }

    fn uptime(&self) {
        let up = self.get("upSince");
        if let Some(ms) = up.as_str().and_then(crate::jsdate::date_parse) {
            self.set(&[("uptimeSeconds", json!((self.now() - ms).div_euclid(1000)))]);
        }
    }

    /// Node `healthCheck()` (Watchdog-Takt).
    pub async fn health_check(self: &Arc<Self>) {
        if !self.status_is("connected") {
            return;
        }
        let iface = self.tun_interface();
        let threshold = self.watchdog_cfg("failThreshold", 3);
        if self.get("protocol").as_str() == Some("ipsec") {
            if let Some(c) = self.ipsec_conn_name().await
                && !self.check_ipsec_sa(&c).await
            {
                self.log("vpn_watchdog_sa_down", json!({ "connection": c }));
                let n = {
                    let mut g = self.lock();
                    g.fail_count += 1;
                    g.fail_count
                };
                // Fehler zählen weiter, der Zähler wird nur bei gesunder Prüfung gelöscht.
                if n >= threshold {
                    self.schedule_reconnect(false);
                } else {
                    self.set(&[("watchdogOk", json!(false))]);
                }
                return;
            }
            self.uptime();
            self.lock().fail_count = 0;
            self.set(&[("watchdogOk", json!(true))]);
            return;
        }
        let pid = self.lock().openvpn_pid;
        if self.get("protocol").as_str() == Some("openvpn")
            && let Some(pid) = pid
        {
            let alive = match self.sys.process_is_openvpn(pid) {
                Some(a) => a,
                None => self.sys.exec("sudo", &vpn_helper_args("openvpn", "status", None), None).await.is_ok(),
            };
            if !alive {
                self.log("vpn_watchdog_pid_dead", json!({}));
                self.schedule_reconnect(false);
                return;
            }
        }
        if !self.sys.iface_exists(iface) {
            self.log("vpn_watchdog_tun_missing", json!({ "interface": iface }));
            self.schedule_reconnect(false);
            return;
        }
        if self.get("protocol").as_str() == Some("wireguard")
            && let Ok(o) = self.sys.exec("sudo", &vpn_helper_args("wireguard", "status", None), None).await
            && let Some(last) = first_tab_number(&o.stdout)
        {
            let age = self.now().div_euclid(1000) - last;
            if last > 0 && age > 180 {
                self.log("vpn_watchdog_handshake_stale", json!({ "ageSec": age }));
                let n = {
                    let mut g = self.lock();
                    g.fail_count += 1;
                    g.fail_count
                };
                if n >= threshold {
                    self.schedule_reconnect(false);
                } else {
                    self.set(&[("watchdogOk", json!(false))]);
                }
                return;
            }
        }
        self.uptime();
        self.lock().fail_count = 0;
        self.set(&[("watchdogOk", json!(true))]);
    }

    /// Node `scheduleReconnect()`.
    fn schedule_reconnect(self: &Arc<Self>, force: bool) {
        if self.lock().reconnect.is_some() {
            return;
        }
        let max_backoff = self.watchdog_cfg("maxBackoffMs", 120_000);
        let threshold = self.watchdog_cfg("failThreshold", 3);
        let n = {
            let mut g = self.lock();
            if force {
                g.fail_count = g.fail_count.max(threshold - 1);
            }
            g.fail_count += 1;
            g.fail_count
        };
        self.set(&[("watchdogOk", json!(false))]);
        if n < threshold {
            self.log("vpn_watchdog_fail", json!({ "failCount": n, "threshold": threshold }));
            return;
        }
        let attempts = to_number(Some(&self.get("reconnectAttempts"))) + 1.0;
        self.set(&[("reconnectAttempts", num(attempts)), ("lastReconnectAt", json!(crate::jsdate::iso(self.now())))]);
        let backoff = self.lock().backoff_ms;
        self.log("vpn_reconnect", json!({ "attempt": num(attempts), "backoffMs": backoff }));
        let me = Arc::clone(self);
        // Griff unter der Sperre ablegen, bevor der Zeitgeber ihn wieder freigeben kann.
        let mut g = self.lock();
        let h = tokio::spawn(async move {
            me.sys.sleep(backoff.max(0) as u64).await;
            me.lock().reconnect = None;
            let retrying = !me.switched_off();
            let _ = me.take_down(retrying).await;
            if me.stopped_meanwhile().await {
                return;
            }
            if me.switched_off() {
                if retrying {
                    let _ = me.stop_once().await;
                }
                return;
            }
            let r = me.start_once().await;
            if me.stopped_meanwhile().await {
                return;
            }
            if me.switched_off() {
                let _ = me.stop_once().await;
                return;
            }
            if me.lock().broken {
                return;
            }
            match r {
                Ok(()) => {
                    if me.status_is("connected") {
                        me.lock().backoff_ms = 5000;
                    } else {
                        {
                            let mut g = me.lock();
                            g.backoff_ms = (g.backoff_ms * 2).min(max_backoff);
                        }
                        me.schedule_reconnect(false);
                    }
                }
                Err(e) => {
                    me.set(&[("lastError", json!(e))]);
                    me.log("vpn_reconnect_error", json!({ "error": e }));
                    {
                        let mut g = me.lock();
                        g.backoff_ms = (g.backoff_ms * 2).min(max_backoff);
                    }
                    me.schedule_reconnect(false);
                }
            }
        });
        g.reconnect = Some(h);
    }

    fn start_cert_check(self: &Arc<Self>) {
        self.stop_cert_check();
        let me = Arc::clone(self);
        let h = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(24 * 60 * 60 * 1000)).await;
                me.check_cert_expiry().await;
            }
        });
        self.lock().cert_check = Some(h);
    }

    fn stop_cert_check(&self) {
        if let Some(h) = self.lock().cert_check.take() {
            h.abort();
        }
    }

    // ── Details und Status ──

    /// Node `getConfigDetails()`.
    pub async fn config_details(&self) -> Value {
        let vc = self.vpn_cfg();
        let proto = self.cfg_proto();
        let name = if truthy(vc.get("profileName")) { vc["profileName"].clone() } else { json!("direktvermarkter") };
        let cfg_path = if truthy(vc.get("configPath")) {
            to_js_string(vc.get("configPath"))
        } else {
            self.config_path(Some(&name)).to_string_lossy().into_owned()
        };
        let mut fields: Vec<Value> = Vec::new();
        let exists = Path::new(&cfg_path).exists();
        if exists && let Ok(b) = tokio::fs::read(&cfg_path).await {
            let content = String::from_utf8_lossy(&b);
            match proto.as_str() {
                "openvpn" => parse_openvpn_details(&content, &mut fields),
                "wireguard" => parse_wireguard_details(&content, &mut fields),
                "ipsec" => parse_ipsec_details(&content, &mut fields),
                _ => {}
            }
        }
        let details = |fields: Vec<Value>| json!({ "profileName": name, "protocol": proto, "configPath": cfg_path, "configExists": exists, "fields": fields });
        if !exists {
            return details(fields);
        }
        let exp = self.get("certExpiry");
        if truthy(Some(&exp)) {
            let ms = exp.as_str().and_then(crate::jsdate::date_parse).unwrap_or(0);
            let days = self.get("certDaysRemaining");
            fields.push(json!({ "key": "Zertifikat gültig bis", "value": de_date(ms) }));
            fields.push(json!({
                "key": "Zertifikat Tage verbleibend",
                "value": to_js_string(Some(&days)),
                "warn": to_number(Some(&days)) <= 30.0,
            }));
        }
        details(fields)
    }

    /// Node `getStatus()`.
    pub fn status(&self) -> Value {
        let mut m = self.lock().vpn.clone();
        let ka = self.ctx.state.get(Slice::Keepalive);
        let q = ka.get("modbusLastQuery").filter(|q| truthy(Some(q)));
        m.insert(
            "lastModbusActivity".into(),
            q.map_or(Value::Null, |q| {
                let mut o = Map::new();
                for k in ["ts", "remote", "fc", "addr", "qty"] {
                    if let Some(v) = q.get(k) {
                        o.insert(k.into(), v.clone());
                    }
                }
                Value::Object(o)
            }),
        );
        let p = to_number(self.ctx.config.effective().get("modbusListenPort"));
        m.insert("modbusListenPort".into(), if p.is_nan() || p == 0.0 { Value::Null } else { num(p) });
        m.insert("modbusRedirect".into(), self.modbus_redirect_status());
        Value::Object(m)
    }

    /// Node `close()`.
    pub async fn close(self: &Arc<Self>) {
        self.stop_watchdog();
        self.stop_cert_check();
        let _ = self.stop().await;
    }

    /// Profilordner (Node `PROFILES_DIR`).
    pub fn profiles_dir(&self) -> &Path {
        &self.profiles_dir
    }
}

/// `/inet\s+(\d+\.\d+\.\d+\.\d+)/` → erste Adresse.
fn first_inet(s: &str) -> Option<String> {
    let mut rest = s;
    while let Some(i) = rest.find("inet") {
        let after = &rest[i + 4..];
        let t = after.trim_start_matches(is_space);
        if t.len() < after.len() {
            let mut parts = Vec::new();
            let mut cur = t;
            for k in 0..4 {
                let end = cur.find(|c: char| !c.is_ascii_digit()).unwrap_or(cur.len());
                if end == 0 {
                    break;
                }
                parts.push(&cur[..end]);
                cur = &cur[end..];
                if k < 3 {
                    match cur.strip_prefix('.') {
                        Some(r) => cur = r,
                        None => break,
                    }
                }
            }
            if parts.len() == 4 {
                return Some(parts.join("."));
            }
        }
        rest = &rest[i + 4..];
    }
    None
}

/// `/\t(\d+)/` → Zahl.
fn first_tab_number(s: &str) -> Option<i64> {
    for (i, _) in s.match_indices('\t') {
        let r = &s[i + 1..];
        let end = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
        if end > 0 {
            return r[..end].parse().ok();
        }
    }
    None
}

// ── global und Dienst ────────────────────────────────────────────────────────────────────────────────────────────────

fn global_slot() -> &'static RwLock<Option<Arc<VpnManager>>> {
    static S: std::sync::OnceLock<RwLock<Option<Arc<VpnManager>>>> = std::sync::OnceLock::new();
    S.get_or_init(|| RwLock::new(None))
}

/// Den Manager für die Routen setzen (Dienst, Tests).
pub fn install_global(m: Option<Arc<VpnManager>>) {
    *global_slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = m;
}

/// Node `ctx.vpnManager`.
pub fn global() -> Option<Arc<VpnManager>> {
    global_slot().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Dienst `vpn`: legt den Manager an und meldet den Modbus-Hörer an (Node `server.js:1610`, `:3249`).
#[derive(Default)]
pub struct VpnDienst(Mutex<Option<Arc<VpnManager>>>);

/// Node `server.js:1613` `ctx.onModbusListen`: `dvhub-iface` meldet hierher, wenn der Modbus-Server
/// lauscht (`fallback = true` heißt Ersatzport). Der Manager setzt dann `set_modbus_redirect({ fromPort, toPort })`
/// bzw. hebt die Umleitung auf; Helper-Fehler protokolliert er selbst (`vpn_modbus_redirect_failed`).
struct VpnModbusListen {
    m: Arc<VpnManager>,
}

impl dvhub_core::ports::ModbusListen for VpnModbusListen {
    fn on_listen(&self, requested_port: u16, port: u16, fallback: bool) {
        let m = Arc::clone(&self.m);
        tokio::spawn(async move {
            let want = fallback.then(|| json!({ "fromPort": requested_port, "toPort": port }));
            m.set_modbus_redirect(want.as_ref()).await;
        });
    }
}

#[async_trait::async_trait]
impl dvhub_core::Service for VpnDienst {
    fn name(&self) -> &'static str {
        "vpn"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let m = VpnManager::new(ctx.clone());
        install_global(Some(Arc::clone(&m)));
        // (Node `server.js:1613`): `dvhub-iface` meldet hierher, wenn der Modbus-Server lauscht.
        ctx.ports.modbus_listen.add("vpn", Arc::new(VpnModbusListen { m: Arc::clone(&m) }));
        let vc = ctx.config.effective().get("vpn").cloned().unwrap_or(Value::Null);
        if truthy(vc.get("enabled")) && truthy(vc.get("autoConnect")) {
            let mm = Arc::clone(&m);
            tokio::spawn(async move {
                if let Err(e) = mm.start().await {
                    mm.ctx.events.push("vpn_start_error", json!({ "error": e }), dvhub_core::Severity::Error);
                }
            });
        }
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(m);
        Ok(())
    }
    async fn stop(&self) {
        let m = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(m) = m {
            m.close().await;
        }
    }
}

// ── Routen ───────────────────────────────────────────────────────────────────────────────────────────────────────────

fn unavailable() -> Response {
    json_res(503, &json!({ "ok": false, "error": "vpn module not available" }))
}

/// `/api/vpn/*` (Pro-Funktion `vpn-manager`, geprüft vom Router).
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, a: AuthClass, h| RouteDef::new(crate::PACKAGE, m, PathMatch::Exact(p), a, h).pro("vpn-manager");
    vec![
        r(
            Method::GET,
            "/api/vpn/status",
            AuthClass::LanOrToken,
            handler(|_q: Request, _c: Ctx| async move {
                match global() {
                    Some(m) => json_res(200, &m.status()),
                    None => unavailable(),
                }
            }),
        )
        .lan_group("integrations"),
        r(
            Method::GET,
            "/api/vpn/config",
            AuthClass::LanOrToken,
            handler(|_q: Request, _c: Ctx| async move {
                match global() {
                    Some(m) => json_res(200, &m.config_details().await),
                    None => unavailable(),
                }
            }),
        ),
        r(
            Method::POST,
            "/api/vpn/start",
            AuthClass::LanOrToken,
            handler(|q: Request, c: Ctx| async move { lifecycle(q, c, "start").await }),
        ),
        // Der Stopp braucht keine Pro-Lizenz: ein Tunnel, der ohne Lizenz noch steht (Autostart, Lizenzverlust),
        // muss sich über die Oberfläche beenden lassen (Node sperrt ihn mit 403).
        RouteDef::new(
            crate::PACKAGE,
            Method::POST,
            PathMatch::Exact("/api/vpn/stop"),
            AuthClass::LanOrToken,
            handler(|q: Request, c: Ctx| async move { lifecycle(q, c, "stop").await }),
        ),
        r(
            Method::POST,
            "/api/vpn/restart",
            AuthClass::LanOrToken,
            handler(|q: Request, c: Ctx| async move { lifecycle(q, c, "restart").await }),
        ),
        r(Method::GET, "/api/vpn/history", AuthClass::LanOrToken, handler(|_q: Request, c: Ctx| async move { history(&c) }))
            .lan_group("integrations"),
        r(Method::POST, "/api/vpn/config/upload", AuthClass::TokenOnly, handler(|q: Request, c: Ctx| async move { upload(q, c).await })),
    ]
}

/// Als eigener Auftrag: Schließt der Kunde die Seite, verwirft der Webserver die Anfrage. Der Aufbau muss trotzdem zu Ende
/// laufen, sonst bliebe `starting` gesetzt und bis zum Neustart käme kein Tunnel mehr zustande.
async fn lifecycle(q: Request, c: Ctx, op: &'static str) -> Response {
    tokio::spawn(lifecycle_run(q, c, op)).await.unwrap_or_else(|e| json_res(500, &json!({ "ok": false, "error": e.to_string() })))
}

async fn lifecycle_run(q: Request, c: Ctx, op: &str) -> Response {
    let Some(m) = global() else { return unavailable() };
    let (parts, _) = q.into_parts();
    let actor = actor_context(&parts);
    let profile = |s: &Value| {
        let p = s.get("profileName").cloned().unwrap_or(Value::Null);
        if p.is_null() { c.state.get(Slice::Vpn).get("profileName").cloned().unwrap_or(Value::Null) } else { p }
    };
    let r = match op {
        "start" => m.start().await,
        "restart" => m.restart().await,
        _ => m.stop().await,
    };
    match r {
        Ok(()) => {
            let s = m.status();
            if op == "stop" {
                push_log_by(&c, "vpn_stopped", json!({ "profile": profile(&s) }), &actor);
                return json_res(200, &json!({ "ok": true }));
            }
            let st = s.get("status").cloned().unwrap_or(Value::Null);
            push_log_by(
                &c,
                if op == "start" { "vpn_started" } else { "vpn_restarted" },
                json!({ "profile": profile(&s), "status": st }),
                &actor,
            );
            json_res(200, &json!({ "ok": true, "status": st }))
        }
        Err(e) => {
            push_log_by(&c, &format!("vpn_{op}_error"), json!({ "error": e }), &actor);
            json_res(500, &json!({ "ok": false, "error": e }))
        }
    }
}

fn history(c: &Ctx) -> Response {
    let rows: Vec<Value> = c.events.recent(1000).iter().filter(|e| e.event.starts_with("vpn_")).map(crate::web::log_row).collect();
    let n = rows.len();
    json_res(200, &Value::Array(rows.into_iter().skip(n.saturating_sub(50)).collect()))
}

/// Ein Teil eines `multipart/form-data`-Körpers (Node `parseMultipartBody`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub name: Option<String>,
    pub filename: Option<String>,
    pub data: String,
}

fn header_attr(headers: &str, attr: &str) -> Option<String> {
    let pat = format!("{attr}=\"");
    let mut from = 0;
    while let Some(i) = headers[from..].find(&pat) {
        let start = from + i;
        // `name="` darf nicht der Schluss von `filename="` sein? Node `/name="([^"]+)"/` trifft das erste Vorkommen –
        // auch innerhalb von `filename="`. Genau so nachgebaut.
        let v = &headers[start + pat.len()..];
        if let Some(end) = v.find('"')
            && end > 0
        {
            return Some(v[..end].to_string());
        }
        from = start + pat.len();
    }
    None
}

/// Node `parseMultipartBody(body, boundary)`.
pub fn parse_multipart(body: &str, boundary: &str) -> Vec<Part> {
    let delim = format!("--{boundary}");
    let mut out = Vec::new();
    for section in body.split(&delim).skip(1) {
        if section.starts_with("--") {
            break;
        }
        let Some(he) = section.find("\r\n\r\n") else { continue };
        let headers = &section[..he];
        let data = &section[he + 4..];
        let data = data.strip_suffix("\r\n").unwrap_or(data);
        out.push(Part { name: header_attr(headers, "name"), filename: header_attr(headers, "filename"), data: data.to_string() });
    }
    out
}

fn fingerprint(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))[..16].to_string()
}

/// Node `deriveClientIp(req, cfg)` (Gegenstück in `dvhub_api::auth`, hier ohne Fach-Crate-Abhängigkeit).
fn derive_client_ip(raw: &str, h: &http::HeaderMap, cfg: &Value) -> String {
    if cfg.get("trustProxy") != Some(&Value::Bool(true)) {
        return raw.to_string();
    }
    let trusted: Vec<String> =
        cfg.get("trustedProxyIps").and_then(Value::as_array).map(|a| a.iter().map(|v| to_js_string(Some(v))).collect()).unwrap_or_default();
    if trusted.is_empty() || !trusted.iter().any(|t| t == raw) {
        return raw.to_string();
    }
    let xff = h.get("x-forwarded-for").and_then(|v| v.to_str().ok()).unwrap_or("").trim();
    if xff.is_empty() {
        return raw.to_string();
    }
    let hops: Vec<String> = xff.split(',').map(|x| x.trim().trim_start_matches("::ffff:").to_string()).filter(|x| !x.is_empty()).collect();
    for hop in hops.iter().rev() {
        if !trusted.contains(hop) {
            return hop.clone();
        }
    }
    hops.first().cloned().unwrap_or_else(|| raw.to_string())
}

fn upload_log(c: &Ctx, parts: &http::request::Parts, content: &str, protocol: Value) {
    let cfg = c.config.effective();
    let actor = actor_context(parts);
    let x_actor = parts.headers.get("x-actor").and_then(|v| v.to_str().ok()).filter(|s| !s.is_empty()).unwrap_or("admin");
    let raw_ip = actor.get("actor_ip").and_then(Value::as_str).unwrap_or("");
    push_log_by(
        c,
        "vpn_config_uploaded",
        json!({
            "actor": x_actor,
            "actorIp": derive_client_ip(raw_ip, &parts.headers, &cfg),
            "sizeBytes": content.len(),
            "fingerprint": fingerprint(content),
            "protocol": protocol,
        }),
        &actor,
    );
}

fn cfg_protocol(c: &Ctx) -> Value {
    let p = c.config.effective().get("vpn").and_then(|v| v.get("protocol")).cloned().unwrap_or(Value::Null);
    if truthy(Some(&p)) { p } else { Value::Null }
}

async fn upload(q: Request, c: Ctx) -> Response {
    let Some(m) = global() else { return unavailable() };
    let ct = q.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if ct.contains("multipart/form-data") {
        let Some(b) = ct.find("boundary=").map(|i| &ct[i + 9..]) else {
            return json_res(400, &json!({ "ok": false, "error": "missing boundary" }));
        };
        let boundary: String = b.chars().take_while(|ch| !is_space(*ch) && *ch != ';').collect();
        if boundary.is_empty() {
            return json_res(400, &json!({ "ok": false, "error": "missing boundary" }));
        }
        let (parts, body) = q.into_parts();
        let Ok(bytes) = axum::body::to_bytes(body, UPLOAD_MAX_BYTES).await else {
            return json_res(500, &json!({ "ok": false, "error": "body too large" }));
        };
        let raw = String::from_utf8_lossy(&bytes);
        let ps = parse_multipart(&raw, &boundary);
        let ends = |p: &Part, s: &str| p.filename.as_deref().is_some_and(|f| f.ends_with(s));
        let Some(cfgp) = ps.iter().find(|p| matches!(p.name.as_deref(), Some("ovpn" | "config")) || ends(p, ".ovpn") || ends(p, ".conf"))
        else {
            return json_res(400, &json!({ "ok": false, "error": "missing config file part (.ovpn or .conf)" }));
        };
        let mut files = CertFiles::default();
        for p in &ps {
            let is = |n: &str, f: &str| p.name.as_deref() == Some(n) || p.filename.as_deref() == Some(f);
            if is("ca", "ca.crt") {
                files.ca = Some(p.data.clone());
            }
            if is("cert", "client.crt") {
                files.cert = Some(p.data.clone());
            }
            if is("key", "client.key") {
                files.key = Some(p.data.clone());
            }
            if is("ta", "ta.key") {
                files.ta = Some(p.data.clone());
            }
            if is("secrets", "ipsec.secrets") {
                files.secrets = Some(p.data.clone());
            }
        }
        upload_log(&c, &parts, &cfgp.data, cfg_protocol(&c));
        return import_response(m.import_config(&cfgp.data, &files).await);
    }
    let (parts, body) = match parse_body(q).await {
        Ok(x) => x,
        Err(e) => return crate::web::body_error(&e),
    };
    let content = if truthy(body.get("ovpn")) { body.get("ovpn") } else { body.get("config") };
    if !truthy(content) {
        return json_res(400, &json!({ "ok": false, "error": "missing ovpn/config field" }));
    }
    let content = to_js_string(content);
    let proto = if truthy(body.get("protocol")) { body["protocol"].clone() } else { cfg_protocol(&c) };
    upload_log(&c, &parts, &content, proto);
    let f = |k: &str| truthy(body.get(k)).then(|| to_js_string(body.get(k)));
    let files = CertFiles { ca: f("ca"), cert: f("cert"), key: f("key"), ta: f("ta"), secrets: f("secrets") };
    import_response(m.import_config(&content, &files).await)
}

fn import_response(r: Result<Value, String>) -> Response {
    match r {
        Ok(v) => json_res(if v["ok"] == true { 200 } else { 400 }, &v),
        Err(e) => json_res(500, &json!({ "ok": false, "error": e })),
    }
}

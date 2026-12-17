//! Feste Codes des Support-Tunnels (Node `services/support-tunnel-codes.js` @84694cce): was ans Portal geht, ist
//! immer ein bekannter Code, nie ein Pfad oder freier Text.

use serde_json::{Map, Value};

pub const TUNNEL_DETAIL_CODES: &[&str] = &[
    "disk_full",
    "quota_full",
    "read_only",
    "permission_denied",
    "io_error",
    "runtime_full",
    "relay_unreadable",
    "relay_changed",
    "lock_busy",
    "lock_unavailable",
    "local_web_unreachable",
    "local_shell_unreachable",
    "host_key_failed",
    "key_rejected",
    "relay_unreachable",
    "port_rejected",
    "unknown",
];

pub const TUNNEL_ERROR_CODES: &[&str] = &[
    "license_required",
    "tunnel_not_permitted",
    "invalid_ports",
    "ports_not_saved",
    "write_failed",
    "relay_unreadable",
    "relay_changed",
    "lock_busy",
    "lock_unavailable",
    "helper_failed",
    "not_provisioned",
    "misconfigured",
    "spawn_failed",
    "tunnel_failed",
    "close_failed",
    "support_web_port_conflict",
    "support_tunnel_unavailable",
    "ui_token_required",
    "unauthorized",
    "unknown",
];

fn is_detail(v: &str) -> bool {
    TUNNEL_DETAIL_CODES.contains(&v)
}

/// Node `tunnelErrorCode(v)`.
pub fn tunnel_error_code(v: Option<&Value>) -> &'static str {
    let s = v.and_then(Value::as_str).unwrap_or("");
    TUNNEL_ERROR_CODES.iter().find(|c| **c == s).copied().unwrap_or("unknown")
}

/// Node `tunnelDetailCode(v)`: bekannter Detail-Code, sonst `unknown`.
pub fn tunnel_detail_code(v: Option<&Value>) -> &'static str {
    let s = v.and_then(Value::as_str).unwrap_or("");
    TUNNEL_DETAIL_CODES.iter().find(|c| **c == s).copied().unwrap_or("unknown")
}

fn ci_contains(hay: &str, needle: &str) -> bool {
    hay.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())
}

/// `\b<word>\b` (ASCII-Wortgrenzen wie JS ohne `u`).
fn has_word(s: &str, w: &str) -> bool {
    let b = s.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut from = 0;
    while let Some(i) = s[from..].find(w).map(|i| i + from) {
        let before = i == 0 || !word(b[i - 1]);
        let after = i + w.len() >= b.len() || !word(b[i + w.len()]);
        if before && after {
            return true;
        }
        from = i + 1;
    }
    false
}

/// `/ssh: connect to host \S+ port \d+:/i`.
fn connect_to_host(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = low[from..].find("ssh: connect to host ").map(|i| i + from) {
        let rest = &low[i + "ssh: connect to host ".len()..];
        let host_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
        if host_len > 0 {
            let after = &rest[host_len..];
            if let Some(p) = after.strip_prefix(" port ") {
                let d = p.bytes().take_while(u8::is_ascii_digit).count();
                if d > 0 && p[d..].starts_with(':') {
                    return true;
                }
            }
        }
        from = i + 1;
    }
    false
}

fn pattern_codes(s: &str) -> Vec<&'static str> {
    let mut v = Vec::new();
    // ENOSPC als Wort (Groß/klein egal) oder der Text.
    let low = s.to_ascii_lowercase();
    if has_word(&low, "enospc") || ci_contains(s, "No space left on device") {
        v.push("disk_full");
    }
    if ci_contains(s, "Host key verification failed")
        || ci_contains(s, "REMOTE HOST IDENTIFICATION HAS CHANGED")
        || ci_contains(s, "host key is known for")
    {
        v.push("host_key_failed");
    }
    if ci_contains(s, "Permission denied (publickey") {
        v.push("key_rejected");
    }
    if ci_contains(s, "remote port forwarding failed") {
        v.push("port_rejected");
    }
    if ci_contains(s, "Could not resolve hostname") || connect_to_host(s) || ci_contains(s, "kex_exchange_identification") {
        v.push("relay_unreachable");
    }
    v
}

/// Node `classifyTunnelError(text, { webPort, shellPorts })`: `None` = kein Fehler; genau ein Treffer, sonst `unknown`.
pub fn classify_tunnel_error(text: &str, web_port: u16, shell_ports: &[u16]) -> Option<&'static str> {
    let s = dvhub_config::js::trim(text);
    if s.is_empty() {
        return None;
    }
    if let Some(c) = TUNNEL_DETAIL_CODES.iter().find(|c| **c == s) {
        return Some(c);
    }
    let mut found: Vec<&'static str> = pattern_codes(s);
    // `/:\s*([a-z_]+)$/`
    if let Some(i) = s.rfind(':') {
        let tail = s[i + 1..].trim_start_matches([' ', '\t', '\n', '\r', '\u{b}', '\u{c}']);
        if !tail.is_empty()
            && tail.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            && tail != "unknown"
            && let Some(c) = TUNNEL_DETAIL_CODES.iter().find(|c| **c == tail)
        {
            found.push(c);
        }
    }
    // `/connect_to \S+ port (\d{1,5}): failed/g`
    let mut from = 0;
    while let Some(i) = s[from..].find("connect_to ").map(|i| i + from) {
        from = i + 1;
        let rest = &s[i + "connect_to ".len()..];
        let hl = rest.find(char::is_whitespace).unwrap_or(rest.len());
        if hl == 0 {
            continue;
        }
        let Some(p) = rest[hl..].strip_prefix(" port ") else { continue };
        let d = p.bytes().take_while(u8::is_ascii_digit).count();
        if !(1..=5).contains(&d) || !p[d..].starts_with(": failed") {
            continue;
        }
        let port: u32 = p[..d].parse().unwrap_or(0);
        if port == u32::from(web_port) {
            found.push("local_web_unreachable");
        } else if shell_ports.iter().any(|x| u32::from(*x) == port) {
            found.push("local_shell_unreachable");
        } else {
            found.push("unknown");
        }
    }
    found.sort_unstable();
    found.dedup();
    Some(if found.len() == 1 { found[0] } else { "unknown" })
}

fn classify_default(text: &str) -> Option<&'static str> {
    classify_tunnel_error(text, 47822, &[22, 2222])
}

fn detail_code(d: &Value) -> Value {
    let s = dvhub_config::js::to_js_string(Some(d));
    if is_detail(&s) && d.is_string() {
        return Value::String(s);
    }
    Value::String(classify_default(&s).unwrap_or("unknown").to_string())
}

/// Node `portalTunnelResult(value)`: nur erlaubte Felder und Codes.
pub fn portal_tunnel_result(value: &Value) -> Value {
    let empty = Map::new();
    let r = value.as_object().unwrap_or(&empty);
    let ok = r.get("ok") == Some(&Value::Bool(true));
    let mut out = Map::new();
    out.insert("ok".into(), Value::Bool(ok));
    let detail = r.get("detail").filter(|d| !d.is_null());
    if !ok {
        out.insert("error".into(), tunnel_error_code(r.get("error")).into());
        if let Some(d) = detail {
            out.insert("detail".into(), detail_code(d));
        }
    }
    for k in ["alreadyOpen", "alreadyClosed", "refreshed"] {
        if r.get(k) == Some(&Value::Bool(true)) {
            out.insert(k.into(), Value::Bool(true));
        }
    }
    if ok && r.get("portsSaved") == Some(&Value::Bool(false)) {
        out.insert("portsSaved".into(), Value::Bool(false));
        if let Some(d) = detail {
            out.insert("detail".into(), detail_code(d));
        }
    }
    if let Some(Value::Object(st)) = r.get("status") {
        let open = st.get("open") == Some(&Value::Bool(true));
        out.insert("open".into(), Value::Bool(open));
        let exp = dvhub_config::js::to_number(st.get("expiresAt"));
        if open && exp.is_finite() && exp > 0.0 {
            out.insert("expiresAt".into(), dvhub_config::js::num(exp));
        }
    }
    Value::Object(out)
}

/// Node `tunnelLogCode(payload)`: Code für einen Tunnel-Eintrag im Fehlerprotokoll.
pub fn tunnel_log_code(payload: &Value) -> &'static str {
    let text = match payload.get("error") {
        None | Some(Value::Null) => String::new(),
        Some(v) => dvhub_config::js::to_js_string(Some(v)),
    };
    let text = dvhub_config::js::trim(&text);
    let head = dvhub_config::js::trim(text.split(':').next().unwrap_or(""));
    if let Some(c) = TUNNEL_ERROR_CODES.iter().find(|c| **c == head)
        && *c != "unknown"
    {
        return c;
    }
    classify_default(text).unwrap_or("unknown")
}

/// Node `tunnelLastErrorText(code, at)`: fester Text je Code fürs ältere Portal (nur `lastError`), mit dem Beginn des
/// Versuchs (UTC), wenn er bekannt ist.
pub fn tunnel_last_error_text(code: Option<&str>, at: Option<f64>) -> Option<String> {
    let code = code.filter(|c| !c.is_empty())?;
    let text = match code {
        "disk_full" => "Speicher der Box voll",
        "runtime_full" => "Arbeitsspeicher-Bereich der Box voll",
        "local_web_unreachable" => "Web-Zugang von DVhub war auf der Box nicht erreichbar",
        "local_shell_unreachable" => "SSH war auf der Box nicht erreichbar",
        "host_key_failed" => "Schlüssel des Relays passt nicht",
        "key_rejected" => "Relay hat den Schlüssel der Box abgelehnt",
        "relay_unreachable" => "Relay nicht erreichbar",
        "port_rejected" => "Relay hat die Ports abgelehnt",
        _ => "Grund unbekannt",
    };
    let when = match at.filter(|t| t.is_finite() && *t > 0.0) {
        Some(t) => format!("Versuch vom {} UTC", crate::jsdate::iso(t as i64)[..16].replace('T', " ")),
        None => "Zeitpunkt unbekannt".to_string(),
    };
    Some(format!("{text} ({when})"))
}

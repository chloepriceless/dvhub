//! Teilmenge des WHATWG-URL-Parsers (`new URL(value)`), so weit `inspectBrokerUrls` sie braucht:
//! gelingt das Parsen, welches Schema (`url.protocol`), welcher Port (`url.port`).
//!
//! Abgedeckt: Schema-Regeln, Leerraum-/Tab-Behandlung, besondere Schemata (http/https/ws/wss/ftp)
//! mit Standard-Port, Benutzerinfo, Port-Prüfung (nur Ziffern, ≤ 65535, führende Nullen),
//! IPv6 in Klammern, IPv4-Zahlenformen, verbotene Zeichen in Host-Namen.
//! **Nicht** abgedeckt (Annahme: in Broker-URLs ohne Bedeutung): IDNA für Nicht-ASCII-Namen
//! (gilt hier als gültig), `file:`-URLs (gelten als gültig, Port leer), Prozent-Dekodierung
//! im Host besonderer Schemata.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParts {
    /// Schema klein, ohne `:`.
    pub scheme: String,
    /// `url.port`: leer, wenn keiner angegeben ist oder er dem Standard des Schemas entspricht.
    pub port: String,
}

/// WHATWG „special scheme“: `Some(Some(port))` mit Standardport, `Some(None)` für `file`, `None` für alles andere.
pub fn special_default_port(scheme: &str) -> Option<Option<u16>> {
    match scheme {
        "http" | "ws" => Some(Some(80)),
        "https" | "wss" => Some(Some(443)),
        "ftp" => Some(Some(21)),
        "file" => Some(None),
        _ => None,
    }
}

/// Zeichen, die in einem Hostnamen nicht vorkommen dürfen (WHATWG „forbidden host code point“).
pub const FORBIDDEN_HOST: &[char] = &['\0', '\t', '\n', '\r', ' ', '#', '/', ':', '<', '>', '?', '@', '[', '\\', ']', '^', '|'];

pub fn parse(input: &str) -> Option<UrlParts> {
    let trimmed = input.trim_matches(|c: char| (c as u32) <= 0x20);
    let s: String = trimmed.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    // Schema
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut colon = None;
    for (i, c) in chars {
        if c == ':' {
            colon = Some(i);
            break;
        }
        if !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
            return None;
        }
    }
    let colon = colon?;
    let scheme = s[..colon].to_ascii_lowercase();
    let rest = &s[colon + 1..];
    match special_default_port(&scheme) {
        Some(None) => Some(UrlParts { scheme, port: String::new() }),
        Some(Some(default)) => {
            let after = rest.trim_start_matches(['/', '\\']);
            let end = after.find(['/', '\\', '?', '#']).unwrap_or(after.len());
            let port = authority(&after[..end], true, Some(default))?;
            Some(UrlParts { scheme, port })
        }
        None => {
            let Some(after) = rest.strip_prefix("//") else {
                return Some(UrlParts { scheme, port: String::new() });
            };
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            let port = authority(&after[..end], false, None)?;
            Some(UrlParts { scheme, port })
        }
    }
}

/// Wertet `[userinfo@]host[:port]` aus; `None` = Parser-Fehler. Ergebnis ist `url.port`.
fn authority(auth: &str, special: bool, default: Option<u16>) -> Option<String> {
    let (has_userinfo, hostport) = match auth.rfind('@') {
        Some(i) => (true, &auth[i + 1..]),
        None => (false, auth),
    };
    // host / port trennen: ':' außerhalb von [...]
    let mut in_brackets = false;
    let mut split = None;
    for (i, c) in hostport.char_indices() {
        match c {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            ':' if !in_brackets => {
                split = Some(i);
                break;
            }
            _ => {}
        }
    }
    let (host, port_str) = match split {
        Some(i) => (&hostport[..i], Some(&hostport[i + 1..])),
        None => (hostport, None),
    };
    let mut port = String::new();
    if let Some(p) = port_str {
        if !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if !p.is_empty() {
            let n: u32 = p.trim_start_matches('0').parse().unwrap_or(0);
            if p.len() > 5 && p.trim_start_matches('0').len() > 5 || n > 65535 {
                return None;
            }
            if Some(n as u16) != default {
                port = n.to_string();
            }
        }
    }
    if host.is_empty() {
        if special {
            return None;
        }
        if has_userinfo || port_str.is_some() {
            return None;
        }
        return Some(port);
    }
    if let Some(inner) = host.strip_prefix('[') {
        let inner = inner.strip_suffix(']')?;
        inner.parse::<std::net::Ipv6Addr>().ok()?;
        return Some(port);
    }
    if special {
        if host.chars().any(|c| FORBIDDEN_HOST.contains(&c) || (c as u32) < 0x20 || c == '%' || c == '\u{7f}') {
            return None;
        }
        let lower = host.to_ascii_lowercase();
        if ends_in_number(&lower) && !valid_ipv4(&lower) {
            return None;
        }
    } else if host.chars().any(|c| FORBIDDEN_HOST.contains(&c)) {
        return None;
    }
    Some(port)
}

pub fn ends_in_number(host: &str) -> bool {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") {
        if parts.len() == 1 {
            return false;
        }
        parts.pop();
    }
    let last = parts.last().copied().unwrap_or("");
    if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    last.strip_prefix("0x").is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn ipv4_number(part: &str) -> Option<u64> {
    if part.is_empty() {
        return None;
    }
    let (digits, radix) = if let Some(h) = part.strip_prefix("0x") {
        (h, 16)
    } else if part.len() > 1 && part.starts_with('0') {
        (&part[1..], 8)
    } else {
        (part, 10)
    };
    if digits.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(digits, radix).ok().or_else(|| {
        // Sehr lange Zahl: gültige Ziffern, aber zu groß → gilt als Überlauf.
        digits.chars().all(|c| c.is_digit(radix)).then_some(u64::MAX)
    })
}

fn valid_ipv4(host: &str) -> bool {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") && parts.len() > 1 {
        parts.pop();
    }
    if parts.len() > 4 {
        return false;
    }
    let mut nums = Vec::new();
    for p in &parts {
        match ipv4_number(p) {
            Some(n) => nums.push(n),
            None => return false,
        }
    }
    let n = nums.len();
    for x in &nums[..n - 1] {
        if *x > 255 {
            return false;
        }
    }
    let limit = 256u64.pow((5 - n) as u32);
    nums[n - 1] < limit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Option<(String, String)> {
        parse(s).map(|u| (u.scheme, u.port))
    }

    #[test]
    fn wie_whatwg() {
        // Gegen `new URL(...)` in Node 26 geprüft.
        assert_eq!(p("mqtt://gx.local:1833"), Some(("mqtt".into(), "1833".into())));
        assert_eq!(p("MQTT://gx:01883"), Some(("mqtt".into(), "1883".into())));
        assert_eq!(p("ws://h:80"), Some(("ws".into(), String::new())));
        assert_eq!(p("localhost:1883"), Some(("localhost".into(), String::new())));
        assert_eq!(p("kein url"), None);
        assert_eq!(p("mqtt://h:99999"), None);
        assert_eq!(p("mqtt://gx local:1883"), None);
        assert_eq!(p("http://999.1.1.1/"), None);
        assert_eq!(p("mqtt://[fe80::1]:1883"), Some(("mqtt".into(), "1883".into())));
        assert_eq!(p("mqtt://:1883"), None);
        assert_eq!(p("mqtt://"), Some(("mqtt".into(), String::new())));
    }
}

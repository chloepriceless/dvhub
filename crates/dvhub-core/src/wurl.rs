//! Teilmenge des WHATWG-URL-Parsers (`new URL(s)` in Node), so weit `config-redaction.js` und die Prüfungen der
//! Konfig-Routen sie brauchen: Schema, Benutzer/Passwort, Host (`hostname`), `port` (leer bei Standard-Port eines
//! besonderen Schemas), Rest (Pfad, Suche, Anker) und die Serialisierung (`toString()`).
//!
//! Abgedeckt: Leerraum-/Tab-Regeln, besondere Schemata (http/https/ws/wss/ftp, `file:` nur grob), Benutzerinfo,
//! Port-Prüfung, IPv6 in Klammern (komprimiert wie WHATWG), IPv4-Zahlformen bei besonderen Schemata (werden zur
//! Punktschreibweise), verbotene Host-Zeichen, Kleinschreibung des Hosts bei besonderen Schemata, `\` als `/`,
//! leerer Pfad → `/`, Prozent-Kodierung in Benutzerinfo/Pfad/Suche/Anker.
//! **Nicht** abgedeckt (Abweichung, `docs/abweichungen/P15.md`): IDNA/Punycode für Nicht-ASCII-Hosts (gelten als
//! gültig und bleiben, wie sie sind), Prozent-Dekodierung im Host, `.`/`..`-Segmente im Pfad.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WUrl {
    /// Klein, ohne `:`.
    pub scheme: String,
    pub username: String,
    pub password: String,
    /// `url.hostname` (IPv6 mit Klammern, wie Node).
    pub hostname: String,
    /// `url.port`.
    pub port: String,
    /// Hat die URL einen Host-Teil (`//…`)?
    pub has_authority: bool,
    /// Pfad + Suche + Anker, schon kodiert.
    pub rest: String,
}

pub use dvhub_config::special_default_port;

use dvhub_config::FORBIDDEN_HOST;

fn pct(out: &mut String, c: char, set: fn(char) -> bool) {
    if set(c) {
        let mut b = [0u8; 4];
        for x in c.encode_utf8(&mut b).bytes() {
            out.push_str(&format!("%{x:02X}"));
        }
    } else {
        out.push(c);
    }
}

fn c0(c: char) -> bool {
    (c as u32) < 0x20 || (c as u32) > 0x7e
}
fn fragment_set(c: char) -> bool {
    c0(c) || matches!(c, ' ' | '"' | '<' | '>' | '`')
}
fn query_set(c: char) -> bool {
    c0(c) || matches!(c, ' ' | '"' | '#' | '<' | '>')
}
fn special_query_set(c: char) -> bool {
    query_set(c) || c == '\''
}
fn path_set(c: char) -> bool {
    query_set(c) || matches!(c, '?' | '^' | '`' | '{' | '}')
}
fn userinfo_set(c: char) -> bool {
    path_set(c) || matches!(c, '/' | ':' | ';' | '=' | '@' | '[' | '\\' | ']' | '|')
}

impl WUrl {
    pub fn is_special(&self) -> bool {
        special_default_port(&self.scheme).is_some()
    }

    /// `url.protocol`.
    pub fn protocol(&self) -> String {
        format!("{}:", self.scheme)
    }

    /// `url.toString()`.
    pub fn serialize(&self) -> String {
        let mut s = format!("{}:", self.scheme);
        if self.has_authority {
            s.push_str("//");
            if !self.username.is_empty() || !self.password.is_empty() {
                s.push_str(&self.username);
                if !self.password.is_empty() {
                    s.push(':');
                    s.push_str(&self.password);
                }
                s.push('@');
            }
            s.push_str(&self.hostname);
            if !self.port.is_empty() {
                s.push(':');
                s.push_str(&self.port);
            }
        }
        s.push_str(&self.rest);
        s
    }

    /// Benutzer setzen (`url.username = v`, kodiert).
    pub fn set_username(&mut self, v: &str) {
        let mut o = String::new();
        for c in v.chars() {
            pct(&mut o, c, userinfo_set);
        }
        self.username = o;
    }
    pub fn set_password(&mut self, v: &str) {
        let mut o = String::new();
        for c in v.chars() {
            pct(&mut o, c, userinfo_set);
        }
        self.password = o;
    }
}

/// `new URL(input)`; `None` = Node würfe.
pub fn parse(input: &str) -> Option<WUrl> {
    let trimmed = input.trim_matches(|c: char| (c as u32) <= 0x20);
    let s: String = trimmed.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let mut it = s.char_indices();
    let (_, first) = it.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut colon = None;
    for (i, c) in it {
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
    let special = special_default_port(&scheme);
    let mut url = WUrl {
        scheme: scheme.clone(),
        username: String::new(),
        password: String::new(),
        hostname: String::new(),
        port: String::new(),
        has_authority: false,
        rest: String::new(),
    };
    let (auth, tail) = match special {
        Some(_) => {
            let after = rest.trim_start_matches(['/', '\\']);
            if scheme == "file" {
                url.has_authority = true;
                url.rest = encode_tail(&format!("/{after}"), true);
                return Some(url);
            }
            let end = after.find(['/', '\\', '?', '#']).unwrap_or(after.len());
            (Some(&after[..end]), &after[end..])
        }
        None => match rest.strip_prefix("//") {
            Some(after) => {
                let end = after.find(['/', '?', '#']).unwrap_or(after.len());
                (Some(&after[..end]), &after[end..])
            }
            None => (None, rest),
        },
    };
    if let Some(auth) = auth {
        url.has_authority = true;
        authority(&mut url, auth, special.flatten(), special.is_some())?;
    }
    let mut tail = encode_tail(tail, special.is_some());
    if special.is_some() && !tail.starts_with('/') {
        tail.insert(0, '/');
    }
    url.rest = tail;
    Some(url)
}

fn encode_tail(tail: &str, special: bool) -> String {
    let mut out = String::new();
    let (before_frag, frag) = match tail.find('#') {
        Some(i) => (&tail[..i], Some(&tail[i + 1..])),
        None => (tail, None),
    };
    let (path, query) = match before_frag.find('?') {
        Some(i) => (&before_frag[..i], Some(&before_frag[i + 1..])),
        None => (before_frag, None),
    };
    for c in path.chars() {
        if special && c == '\\' {
            out.push('/');
        } else {
            pct(&mut out, c, path_set);
        }
    }
    if let Some(q) = query {
        out.push('?');
        for c in q.chars() {
            pct(&mut out, c, if special { special_query_set } else { query_set });
        }
    }
    if let Some(f) = frag {
        out.push('#');
        for c in f.chars() {
            pct(&mut out, c, fragment_set);
        }
    }
    out
}

fn authority(url: &mut WUrl, auth: &str, default: Option<u16>, special: bool) -> Option<()> {
    let hostport = match auth.rfind('@') {
        Some(i) => {
            let info = &auth[..i];
            let (u, p) = match info.find(':') {
                Some(j) => (&info[..j], &info[j + 1..]),
                None => (info, ""),
            };
            // Bereits kodierte `%XX` bleiben; alles aus der Menge wird kodiert.
            let mut o = String::new();
            for c in u.chars() {
                pct(&mut o, c, userinfo_set);
            }
            url.username = o;
            let mut o = String::new();
            for c in p.chars() {
                pct(&mut o, c, userinfo_set);
            }
            url.password = o;
            &auth[i + 1..]
        }
        None => auth,
    };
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
    if let Some(p) = port_str {
        if !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if !p.is_empty() {
            let digits = p.trim_start_matches('0');
            if digits.len() > 5 {
                return None;
            }
            let n: u32 = digits.parse().unwrap_or(0);
            if n > 65535 {
                return None;
            }
            if Some(n as u16) != default {
                url.port = n.to_string();
            }
        }
    }
    if host.is_empty() {
        if special || !url.username.is_empty() || !url.password.is_empty() || port_str.is_some() {
            return None;
        }
        return Some(());
    }
    if let Some(inner) = host.strip_prefix('[') {
        let inner = inner.strip_suffix(']')?;
        let a: std::net::Ipv6Addr = inner.parse().ok()?;
        url.hostname = format!("[{}]", ipv6_whatwg(&a));
        return Some(());
    }
    if special {
        if host.chars().any(|c| FORBIDDEN_HOST.contains(&c) || (c as u32) < 0x20 || c == '%' || c == '\u{7f}') {
            return None;
        }
        let lower = host.to_ascii_lowercase();
        if ends_in_number(&lower) {
            url.hostname = ipv4_dotted(&lower)?;
        } else {
            url.hostname = lower;
        }
    } else {
        if host.chars().any(|c| FORBIDDEN_HOST.contains(&c)) {
            return None;
        }
        let mut o = String::new();
        for c in host.chars() {
            pct(&mut o, c, c0);
        }
        url.hostname = o;
    }
    Some(())
}

/// WHATWG-IPv6-Serialisierung: längste Null-Folge (≥ 2) wird `::`, keine IPv4-Schreibweise.
pub fn ipv6_whatwg(a: &std::net::Ipv6Addr) -> String {
    let seg = a.segments();
    let (mut best, mut best_len, mut i) = (None, 0usize, 0usize);
    while i < 8 {
        if seg[i] == 0 {
            let start = i;
            while i < 8 && seg[i] == 0 {
                i += 1;
            }
            if i - start > best_len && i - start >= 2 {
                best = Some(start);
                best_len = i - start;
            }
        } else {
            i += 1;
        }
    }
    let mut out = String::new();
    let mut i = 0;
    while i < 8 {
        if Some(i) == best {
            out.push_str(if i == 0 { "::" } else { ":" });
            i += best_len;
            continue;
        }
        out.push_str(&format!("{:x}", seg[i]));
        if i < 7 {
            out.push(':');
        }
        i += 1;
    }
    out
}

use dvhub_config::ends_in_number;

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
    u64::from_str_radix(digits, radix).ok().or_else(|| digits.chars().all(|c| c.is_digit(radix)).then_some(u64::MAX))
}

fn ipv4_dotted(host: &str) -> Option<String> {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") && parts.len() > 1 {
        parts.pop();
    }
    if parts.len() > 4 {
        return None;
    }
    let mut nums = Vec::new();
    for p in &parts {
        nums.push(ipv4_number(p)?);
    }
    let n = nums.len();
    if nums[..n - 1].iter().any(|x| *x > 255) {
        return None;
    }
    let limit = 256u64.pow((5 - n) as u32);
    if nums[n - 1] >= limit {
        return None;
    }
    let mut v: u64 = nums[n - 1];
    for (i, x) in nums[..n - 1].iter().enumerate() {
        v += x * 256u64.pow((3 - i) as u32);
    }
    Some(format!("{}.{}.{}.{}", (v >> 24) & 255, (v >> 16) & 255, (v >> 8) & 255, v & 255))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grundformen() {
        let u = parse("mqtt://User:Pw@Broker.example:1883/x").expect("url");
        assert_eq!((u.scheme.as_str(), u.hostname.as_str(), u.port.as_str()), ("mqtt", "Broker.example", "1883"));
        assert_eq!(u.serialize(), "mqtt://User:Pw@Broker.example:1883/x");
        let u = parse("HTTP://A.B:80").expect("url");
        assert_eq!(u.serialize(), "http://a.b/");
        assert_eq!(parse("http://0x7f.1").expect("url").hostname, "127.0.0.1");
        assert_eq!(parse("http://[0:0::1]:8080/").expect("url").hostname, "[::1]");
        // Einzelne Null wird nicht verkürzt (WHATWG), längste Folge gewinnt, bei Gleichstand die erste.
        assert_eq!(parse("http://[1:0:2:3:4:5:6:7]/").expect("url").hostname, "[1:0:2:3:4:5:6:7]");
        assert_eq!(parse("http://[1:0:0:2:0:0:3:4]/").expect("url").hostname, "[1::2:0:0:3:4]");
        assert!(parse("http://a b").is_none());
        assert!(parse("http://h:99999").is_none());
        assert!(parse("nourl").is_none());
    }
}

//! `services/host-address.js` @84694cce: Adressen einordnen (Schleife, privat, Link-Local, öffentlich, Name) und
//! ausgehende Ziele prüfen. (DNS-Prüfung beim Verbinden `outboundLookup` liegt in [`crate::outbound`].) Eine Quelle
//! für alle Pakete; `dvhub_api::host_address` re-exportiert.

use crate::wurl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    Loopback,
    Unspecified,
    LinkLocal,
    Private,
    Public,
    Name,
    Invalid,
}

fn ipv4_parts(s: &str) -> Option<[u32; 4]> {
    let p: Vec<&str> = s.split('.').collect();
    if p.len() != 4 || !p.iter().all(|x| (1..=3).contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let n: Vec<u32> = p.iter().map(|x| x.parse().unwrap_or(999)).collect();
    if n.iter().all(|x| *x <= 255) { Some([n[0], n[1], n[2], n[3]]) } else { None }
}

fn classify_v4(a: u32, b: u32) -> HostKind {
    if a == 127 {
        HostKind::Loopback
    } else if a == 0 {
        HostKind::Unspecified
    } else if a == 169 && b == 254 {
        HostKind::LinkLocal
    } else if a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) {
        HostKind::Private
    } else {
        HostKind::Public
    }
}

fn ipv6_hextets(s: &str) -> Option<[u32; 8]> {
    let mut st = s.to_string();
    let mut tail4 = None;
    if st.contains('.') {
        let cut = st.rfind(':')?;
        let v4 = ipv4_parts(&st[cut + 1..])?;
        tail4 = Some([(v4[0] << 8) | v4[1], (v4[2] << 8) | v4[3]]);
        st = format!("{}0:0", &st[..=cut]);
    }
    let halves: Vec<&str> = st.split("::").collect();
    if halves.len() > 2 {
        return None;
    }
    let head: Vec<&str> = if halves[0].is_empty() { vec![] } else { halves[0].split(':').collect() };
    let tail: Vec<&str> = if halves.len() == 2 && !halves[1].is_empty() { halves[1].split(':').collect() } else { vec![] };
    let missing = 8i64 - head.len() as i64 - tail.len() as i64;
    if if halves.len() == 1 { missing != 0 } else { missing < 1 } {
        return None;
    }
    let mut all: Vec<&str> = head;
    if halves.len() == 2 {
        all.extend(std::iter::repeat_n("0", missing as usize));
    }
    all.extend(tail);
    if all.len() != 8 {
        return None;
    }
    let mut out = [0u32; 8];
    for (i, x) in all.iter().enumerate() {
        if x.is_empty() || x.len() > 4 || !x.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return None;
        }
        out[i] = u32::from_str_radix(x, 16).ok()?;
    }
    if let Some(t) = tail4 {
        out[6] = t[0];
        out[7] = t[1];
    }
    Some(out)
}

/// `classifyHost(host)`.
pub fn classify_host(host: &str) -> HostKind {
    let mut h = dvhub_config::js::trim(host).to_lowercase();
    if h.starts_with('[') && h.ends_with(']') && h.len() >= 2 {
        h = h[1..h.len() - 1].to_string();
    }
    // `/%(25)?[^%]*$/`: ab dem letzten `%` (Zone) weg.
    if let Some(i) = h.rfind('%') {
        h.truncate(i);
    }
    if h.ends_with('.') {
        h.pop();
    }
    if h.is_empty() {
        return HostKind::Invalid;
    }
    if h == "localhost" || h.ends_with(".localhost") {
        return HostKind::Loopback;
    }
    if h.contains(':') {
        let Some(x) = ipv6_hextets(&h) else { return HostKind::Invalid };
        if x.iter().all(|v| *v == 0) {
            return HostKind::Unspecified;
        }
        if x[..7].iter().all(|v| *v == 0) && x[7] == 1 {
            return HostKind::Loopback;
        }
        if x[..5].iter().all(|v| *v == 0) && x[5] == 0xffff {
            return classify_v4(x[6] >> 8, x[6] & 0xff);
        }
        if (x[0] & 0xffc0) == 0xfe80 {
            return HostKind::LinkLocal;
        }
        if (x[0] & 0xfe00) == 0xfc00 {
            return HostKind::Private;
        }
        return HostKind::Public;
    }
    if h.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return match ipv4_parts(&h) {
            Some(v) => classify_v4(v[0], v[1]),
            None => HostKind::Invalid,
        };
    }
    HostKind::Name
}

/// `isInternalHost(host)`.
pub fn is_internal_host(host: &str) -> bool {
    !matches!(classify_host(host), HostKind::Public | HostKind::Name)
}

/// `isPrivateOrLoopbackHost(host)`.
pub fn is_private_or_loopback_host(host: &str) -> bool {
    matches!(classify_host(host), HostKind::Loopback | HostKind::Private)
}

/// `isAllowedOutboundUrl(raw)`.
pub fn is_allowed_outbound_url(raw: &str) -> bool {
    let Some(u) = wurl::parse(raw) else { return false };
    if u.scheme != "http" && u.scheme != "https" {
        return false;
    }
    matches!(classify_host(&u.hostname), HostKind::Private | HostKind::Public | HostKind::Name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn einordnen() {
        assert_eq!(classify_host("[::ffff:192.168.1.1]"), HostKind::Private);
        assert_eq!(classify_host("fe80::1%eth0"), HostKind::LinkLocal);
        assert_eq!(classify_host("127.1"), HostKind::Invalid);
        assert_eq!(classify_host("Box.Local."), HostKind::Name);
        assert!(!is_allowed_outbound_url("http://169.254.169.254/"));
        assert!(is_allowed_outbound_url("https://ntfy.sh/x"));
    }
}

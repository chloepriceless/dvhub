//! Adress-Prüfung des Zugriffsschutzes, wie Node sie in `routes-api.js` macht: `ipMatchesCidr`, `ipv6ToHextets`,
//! `isDefaultPrivateAddr` und der Rate-Limit-Schlüssel `getRateLimitKey`. Eine Quelle für `dvhub-api` (Schutzkette) und
//! `dvhub-ops` (Installateur-Rate-Limit); vorher wortgleiche Kopien in beiden Crates.

/// `getRateLimitKey(req)`: IPv6 auf /64 zusammengefasst, leer → `unknown`.
pub fn rate_limit_key(ip: &str) -> String {
    if ip.is_empty() {
        return "unknown".into();
    }
    if ip.contains(':') {
        let mut g: Vec<&str> = ip.split(':').take(4).map(|x| if x.is_empty() { "0" } else { x }).collect();
        while g.len() < 4 {
            g.push("0");
        }
        return format!("v6:{}::/64", g.join(":"));
    }
    format!("v4:{ip}")
}

/// `ipv6ToHextets(ip)`.
pub fn ipv6_to_hextets(ip: &str) -> Option<[u16; 8]> {
    let s = ip.to_lowercase();
    let s = s.split('%').next().unwrap_or("");
    if !s.contains(':') || s.contains('.') {
        return None;
    }
    let halves: Vec<&str> = s.split("::").collect();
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
    let mut out = [0u16; 8];
    for (i, x) in all.iter().enumerate() {
        if x.is_empty() || x.len() > 4 || !x.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        out[i] = u16::from_str_radix(x, 16).ok()?;
    }
    Some(out)
}

/// `ipv6PrefixEqual(a, b, bits)`.
pub fn ipv6_prefix_equal(a: &[u16; 8], b: &[u16; 8], bits: u32) -> bool {
    let mut left = bits as i64;
    let mut i = 0;
    while left > 0 && i < 8 {
        let mask: u16 = if left >= 16 { 0xffff } else { (0xffffu32 << (16 - left)) as u16 };
        if a[i] & mask != b[i] & mask {
            return false;
        }
        i += 1;
        left -= 16;
    }
    true
}

fn ipv4_to_int(ip: &str) -> Option<u32> {
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut n: u32 = 0;
    for p in parts {
        let o = crate::js::string_to_number(p);
        if !(o.fract() == 0.0 && (0.0..=255.0).contains(&o)) {
            return None;
        }
        n = n.wrapping_mul(256).wrapping_add(o as u32);
    }
    Some(n)
}

/// `ipMatchesCidr(ip, cidr)`.
pub fn ip_matches_cidr(ip: &str, cidr: &str) -> bool {
    let raw = ip.strip_prefix("::ffff:").unwrap_or(ip);
    let s = cidr.trim();
    if raw.is_empty() || s.is_empty() {
        return false;
    }
    let (net, bits_raw) = match s.split_once('/') {
        Some((n, b)) => (n, Some(crate::js::string_to_number(b))),
        None => (s, None),
    };
    if !raw.contains(':') && !net.contains(':') {
        let (Some(a), Some(b)) = (ipv4_to_int(raw), ipv4_to_int(net)) else { return false };
        let bits = bits_raw.unwrap_or(32.0);
        if !(bits.fract() == 0.0 && (0.0..=32.0).contains(&bits)) {
            return false;
        }
        if bits == 0.0 {
            return true;
        }
        let mask: u32 = if bits == 32.0 { u32::MAX } else { !((1u32 << (32 - bits as u32)) - 1) };
        return a & mask == b & mask;
    }
    let norm = |x: &str| {
        let l = x.to_lowercase();
        l.strip_prefix("::ffff:").map(str::to_string).unwrap_or(l)
    };
    let (a, b) = (norm(raw), norm(net));
    let Some(bits) = bits_raw else { return a == b };
    if !(bits.fract() == 0.0 && (0.0..=128.0).contains(&bits)) {
        return false;
    }
    if !(bits as u32).is_multiple_of(16) {
        return a == b;
    }
    let n = bits as usize / 16;
    let ap = a.split(':').take(n).collect::<Vec<_>>().join(":");
    let bp = b.split(':').take(n).collect::<Vec<_>>().join(":");
    !ap.is_empty() && ap == bp
}

/// Eigene IPv6-Adressen mit Präfixlänge (Node `os.networkInterfaces()`, nur `IPv6`, nicht intern). Linux:
/// `/proc/net/if_inet6`; anderswo leer (keine Aussage, wie Node ohne brauchbare Präfixlänge).
pub fn own_ipv6_prefixes() -> Vec<([u16; 8], u32)> {
    let Ok(text) = std::fs::read_to_string("/proc/net/if_inet6") else { return Vec::new() };
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 6 || f[0].len() != 32 || f[5] == "lo" {
                return None;
            }
            let mut h = [0u16; 8];
            for (i, x) in h.iter_mut().enumerate() {
                *x = u16::from_str_radix(&f[0][i * 4..i * 4 + 4], 16).ok()?;
            }
            let bits = u32::from_str_radix(f[2], 16).ok()?;
            Some((h, bits))
        })
        .collect()
}

/// `isDefaultPrivateAddr(addr)`.
pub fn is_default_private_addr(addr: &str, own_v6: &[([u16; 8], u32)]) -> bool {
    if addr == "127.0.0.1" || addr == "::1" {
        return true;
    }
    let parts: Vec<&str> = addr.split('.').collect();
    if parts.len() == 4 {
        let nums: Vec<f64> = parts.iter().map(|p| crate::js::string_to_number(p)).collect();
        if nums.iter().all(|n| n.fract() == 0.0 && (0.0..=255.0).contains(n)) {
            return nums[0] == 10.0 || (nums[0] == 172.0 && (16.0..=31.0).contains(&nums[1])) || (nums[0] == 192.0 && nums[1] == 168.0);
        }
    }
    let Some(h) = ipv6_to_hextets(addr) else { return false };
    if h[0] & 0xffc0 == 0xfe80 || h[0] & 0xfe00 == 0xfc00 {
        return true;
    }
    own_v6.iter().any(|(own, bits)| (16..=64).contains(bits) && own[0] & 0xffc0 != 0xfe80 && ipv6_prefix_equal(&h, own, *bits))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_randwerte() {
        assert!(ip_matches_cidr("10.1.2.3", "10.0.0.0/8"));
        assert!(ip_matches_cidr("192.168.1.5", "192.168.1.0/24"));
        assert!(!ip_matches_cidr("192.168.2.5", "192.168.1.0/24"));
        assert!(ip_matches_cidr("::ffff:10.0.0.1", "10.0.0.0/8"));
        assert!(!ip_matches_cidr("", "10.0.0.0/8"));
        assert!(!ip_matches_cidr("10.0.0.1", ""));
        assert!(!ip_matches_cidr("10.0.0.1", "  "));
        assert!(ip_matches_cidr("10.0.0.1", "10.0.0.1"));
        assert!(!ip_matches_cidr("10.0.0.2", "10.0.0.1"));
        assert!(ip_matches_cidr("1.2.3.4", "0.0.0.0/0"));
        assert!(!ip_matches_cidr("10.0.0.1", "10.0.0.0/33"));
        assert!(!ip_matches_cidr("10.0.0.1", "10.0.0.0/-1"));
        assert!(!ip_matches_cidr("10.0.0.1", "10.0.0.0/0.5"));
        assert!(!ip_matches_cidr("10.0.0.1", "10.0.0.0/abc"));
        // Wie Node: `Number('')` ist 0, also passt „/“ ohne Länge auf alles.
        assert!(ip_matches_cidr("10.0.0.1", "10.0.0.0/"));
        assert!(!ip_matches_cidr("10.0.0.256", "10.0.0.0/8"));
        assert!(ip_matches_cidr("fe80::1", "fe80::/16"));
        assert!(!ip_matches_cidr("fe80::1", "fe80::/10"), "keine ganzen 16 Bit: nur Gleichheit");
        assert!(!ip_matches_cidr("fe80::1", "fe80::/129"));
        assert!(ip_matches_cidr("FE80::1", "fe80::1"));
    }

    #[test]
    fn hextets_randwerte() {
        assert_eq!(ipv6_to_hextets("::1"), Some([0, 0, 0, 0, 0, 0, 0, 1]));
        assert_eq!(ipv6_to_hextets("1::"), Some([1, 0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(ipv6_to_hextets("fe80::1%eth0"), Some([0xfe80, 0, 0, 0, 0, 0, 0, 1]));
        assert_eq!(ipv6_to_hextets("1:2:3:4:5:6:7:8"), Some([1, 2, 3, 4, 5, 6, 7, 8]));
        assert_eq!(ipv6_to_hextets(":::"), None);
        assert_eq!(ipv6_to_hextets("1:2:3:4:5:6:7:8:9"), None);
        assert_eq!(ipv6_to_hextets("::ffff:1.2.3.4"), None);
        assert_eq!(ipv6_to_hextets("10.0.0.1"), None);
        assert_eq!(ipv6_to_hextets(""), None);
        assert_eq!(ipv6_to_hextets("12345::"), None);
        assert_eq!(ipv6_to_hextets("g::"), None);
    }

    #[test]
    fn private_adressen_randwerte() {
        for a in ["127.0.0.1", "::1", "10.0.0.1", "172.16.0.1", "172.31.255.255", "192.168.0.1", "fe80::1", "fd00::1"] {
            assert!(is_default_private_addr(a, &[]), "{a}");
        }
        for a in ["8.8.8.8", "172.15.0.1", "172.32.0.1", "192.169.0.1", "2001:db8::1", "", "10.0.0", "10.0.0.256"] {
            assert!(!is_default_private_addr(a, &[]), "{a}");
        }
        let own = [([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1], 64u32)];
        assert!(is_default_private_addr("2001:db8::5", &own));
        assert!(!is_default_private_addr("2001:db9::5", &own));
        assert!(!is_default_private_addr("2001:db8::5", &[([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1], 8)]));
    }

    #[test]
    fn schluessel_randwerte() {
        assert_eq!(rate_limit_key(""), "unknown");
        assert_eq!(rate_limit_key("1.2.3.4"), "v4:1.2.3.4");
        assert_eq!(rate_limit_key("2001:db8:1:2:3:4:5:6"), "v6:2001:db8:1:2::/64");
        assert_eq!(rate_limit_key("::1"), "v6:0:0:1:0::/64");
    }
}

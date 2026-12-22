//! Kommt ein Absender über eine VPN-Schnittstelle? (Gesamtreview SI-3)
//!
//! Der Zugriffsschutz zählt private Adressen als Heimnetz. Auch die Gegenstellen eines Tunnels (Direktvermarkter) haben
//! private Adressen, sind aber nicht im Heimnetz. Entschieden wird nach der Schnittstelle, nicht nach einem Adressbereich:
//! Der Kernel sagt, über welche Schnittstelle die Antwort an den Absender geht (dieselbe Auskunft wie `ip route get`). Bei
//! TCP ist das verlässlich – mit einer gefälschten Absenderadresse kommt keine Verbindung zustande.
//!
//! Als VPN gelten TUN/TAP (OpenVPN, Tailscale), WireGuard, PPP, IP-Tunnel (VTI, XFRM, GRE) und Routen aus Tabelle 220, in
//! die strongSwan seine IPsec-Netze einträgt (dort gibt es keine eigene Schnittstelle). Endet ein VPN auf dem Router, kommen
//! seine Teilnehmer über die normale Netzwerkkarte und gelten weiter als Heimnetz.
//!
//! Ohne Auskunft (kein Linux, keine Route) bleibt es bei der Prüfung der Adresse. Kann der Kernel gar nicht gefragt werden,
//! steht das einmal im Protokoll ([`take_failure`]).

use std::net::IpAddr;
use std::path::Path;

/// Tabelle, in die strongSwan Routen zu seinen Tunnelnetzen einträgt (`charon.routing_table`, Vorgabe 220).
const STRONGSWAN_TABLE: u32 = 220;

/// `true`, wenn Antworten an `ip` über eine VPN-Schnittstelle gehen. `scope` ist die Schnittstelle bei `fe80::`-Adressen
/// (0 = unbekannt).
pub fn is_vpn_peer(ip: IpAddr, scope: u32) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    };
    if ip.is_loopback() {
        return false;
    }
    let net = Path::new("/sys/class/net");
    if let IpAddr::V6(v6) = ip
        && v6.segments()[0] & 0xffc0 == 0xfe80
    {
        // Ohne Schnittstelle ist die Route zu einer Link-local-Adresse nicht eindeutig.
        return scope != 0 && is_vpn_index(net, scope);
    }
    route_to(ip).is_some_and(|r| r.table == STRONGSWAN_TABLE || is_vpn_index(net, r.oif))
}

static FAILURE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Merkt den ersten Ausfall seit dem Start.
fn note_failure(what: &str) {
    if !FAILED.swap(true, std::sync::atomic::Ordering::Relaxed)
        && let Ok(mut f) = FAILURE.lock()
    {
        *f = Some(what.to_string());
    }
}

/// Grund, warum VPN-Absender nicht erkannt werden; genau einmal je Start.
pub fn take_failure() -> Option<String> {
    if !FAILED.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    FAILURE.lock().ok()?.take()
}

/// Wie [`is_vpn_peer`] für eine Adresse als Text.
pub fn is_vpn_peer_text(ip: &str, scope: u32) -> bool {
    ip.split('%').next().unwrap_or("").parse().is_ok_and(|a| is_vpn_peer(a, scope))
}

/// Antwort des Kernels auf eine Routen-Abfrage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Route {
    oif: u32,
    table: u32,
}

/// Schnittstelle `index` unter `net` (`/sys/class/net`) ein VPN?
fn is_vpn_index(net: &Path, index: u32) -> bool {
    let dir = match std::fs::read_dir(net) {
        Ok(d) => d,
        Err(e) => {
            note_failure(&format!("{}: {e}", net.display()));
            return false;
        }
    };
    let want = index.to_string();
    dir.flatten()
        .map(|e| e.path())
        .find(|p| std::fs::read_to_string(p.join("ifindex")).is_ok_and(|s| s.trim() == want))
        .is_some_and(|p| is_vpn_device(&p))
}

fn is_vpn_device(dev: &Path) -> bool {
    // TUN/TAP: nur solche Geräte haben `tun_flags`.
    if dev.join("tun_flags").exists() {
        return true;
    }
    if std::fs::read_to_string(dev.join("uevent")).is_ok_and(|u| u.lines().any(|l| l == "DEVTYPE=wireguard")) {
        return true;
    }
    // ARPHRD_*: 512 PPP, 768 IPIP/VTI, 769 IP6-Tunnel/VTI6, 776 SIT, 778 GRE, 823 IP6GRE, 65534 NONE (TUN, WireGuard, XFRM).
    let kind = std::fs::read_to_string(dev.join("type")).ok().and_then(|t| t.trim().parse::<u32>().ok());
    matches!(kind, Some(512 | 768 | 769 | 776 | 778 | 823 | 65534))
}

// ── Netlink (RTM_GETROUTE) ──────────────────────────────────────────────────────────────────────────────────────────

const RTM_NEWROUTE: u16 = 24;
const RTM_GETROUTE: u16 = 26;
const NLM_F_REQUEST: u16 = 1;
const RTA_DST: u16 = 1;
const RTA_OIF: u16 = 4;
const RTA_TABLE: u16 = 15;
/// Tabelle der gefundenen Route melden (sonst steht dort immer `main`).
const RTM_F_LOOKUP_TABLE: u32 = 0x1000;
const NLMSG_HDR: usize = 16;
const RTMSG: usize = 12;

fn request(ip: IpAddr) -> Vec<u8> {
    let (family, addr) = match ip {
        IpAddr::V4(a) => (2u8, a.octets().to_vec()),
        IpAddr::V6(a) => (10u8, a.octets().to_vec()),
    };
    let rta_len = 4 + addr.len();
    let total = NLMSG_HDR + RTMSG + rta_len;
    let mut m = Vec::with_capacity(total);
    m.extend((total as u32).to_ne_bytes());
    m.extend(RTM_GETROUTE.to_ne_bytes());
    m.extend(NLM_F_REQUEST.to_ne_bytes());
    m.extend(1u32.to_ne_bytes());
    m.extend(0u32.to_ne_bytes());
    m.extend([family, (addr.len() * 8) as u8, 0, 0, 0, 0, 0, 0]);
    m.extend(RTM_F_LOOKUP_TABLE.to_ne_bytes());
    m.extend((rta_len as u16).to_ne_bytes());
    m.extend(RTA_DST.to_ne_bytes());
    m.extend(addr);
    m
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// Erste Nachricht der Antwort; Fehlermeldungen (keine Route) → `None`.
fn parse(b: &[u8]) -> Option<Route> {
    let len = (u32_at(b, 0)? as usize).min(b.len());
    if u16_at(b, 4)? != RTM_NEWROUTE || len < NLMSG_HDR + RTMSG {
        return None;
    }
    let mut r = Route { oif: 0, table: u32::from(b[NLMSG_HDR + 4]) };
    let mut i = NLMSG_HDR + RTMSG;
    while i + 4 <= len {
        let alen = u16_at(b, i)? as usize;
        if alen < 4 || i + alen > len {
            break;
        }
        match u16_at(b, i + 2)? {
            RTA_OIF if alen >= 8 => r.oif = u32_at(b, i + 4)?,
            RTA_TABLE if alen >= 8 => r.table = u32_at(b, i + 4)?,
            _ => {}
        }
        i += alen.next_multiple_of(4);
    }
    (r.oif != 0).then_some(r)
}

#[cfg(target_os = "linux")]
fn route_to(ip: IpAddr) -> Option<Route> {
    use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType, recv, send, socket_with};
    let ask = || -> rustix::io::Result<Option<Route>> {
        let s = socket_with(AddressFamily::NETLINK, SocketType::RAW, SocketFlags::CLOEXEC, None)?;
        send(&s, &request(ip), SendFlags::empty())?;
        let mut buf = [0u8; 4096];
        // Der Kernel antwortet noch im `send`; nie warten.
        let (_, n) = recv(&s, &mut buf[..], RecvFlags::DONTWAIT)?;
        Ok(parse(&buf[..n.min(4096)]))
    };
    ask().unwrap_or_else(|e| {
        note_failure(&format!("netlink: {e}"));
        None
    })
}

#[cfg(not(target_os = "linux"))]
fn route_to(ip: IpAddr) -> Option<Route> {
    // Abfrage und Auswertung bleiben auch hier übersetzt (Tests auf dem Mac).
    let _ = (request(ip), parse(&[]));
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(kind: u16, table: u8, attrs: &[(u16, u32)]) -> Vec<u8> {
        let mut b = vec![0u8; NLMSG_HDR + RTMSG];
        b[4..6].copy_from_slice(&kind.to_ne_bytes());
        b[NLMSG_HDR + 4] = table;
        for (k, v) in attrs {
            b.extend(8u16.to_ne_bytes());
            b.extend(k.to_ne_bytes());
            b.extend(v.to_ne_bytes());
        }
        let n = b.len() as u32;
        b[0..4].copy_from_slice(&n.to_ne_bytes());
        b
    }

    #[test]
    fn antwort_des_kernels() {
        assert_eq!(parse(&answer(RTM_NEWROUTE, 254, &[(RTA_OIF, 3)])), Some(Route { oif: 3, table: 254 }));
        assert_eq!(parse(&answer(RTM_NEWROUTE, 0, &[(RTA_TABLE, 220), (RTA_OIF, 2)])), Some(Route { oif: 2, table: 220 }));
        assert_eq!(parse(&answer(2, 0, &[(RTA_OIF, 3)])), None, "Fehlermeldung");
        assert_eq!(parse(&answer(RTM_NEWROUTE, 254, &[])), None, "ohne Schnittstelle");
        assert_eq!(parse(&[]), None);
        let voll = answer(RTM_NEWROUTE, 254, &[(RTA_OIF, 3)]);
        for n in 0..voll.len() {
            let _ = parse(&voll[..n]);
        }
    }

    #[test]
    fn geraetearten() {
        let net = std::env::temp_dir().join(format!("dvhub-vpn-iface-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&net);
        let dev = |name: &str, index: u32, kind: &str, uevent: &str, tun: bool| {
            let d = net.join(name);
            std::fs::create_dir_all(&d).expect("ordner");
            std::fs::write(d.join("ifindex"), format!("{index}\n")).expect("ifindex");
            std::fs::write(d.join("type"), format!("{kind}\n")).expect("type");
            std::fs::write(d.join("uevent"), uevent).expect("uevent");
            if tun {
                std::fs::write(d.join("tun_flags"), "0x1001\n").expect("tun");
            }
        };
        dev("eth0", 2, "1", "INTERFACE=eth0\nIFINDEX=2\n", false);
        dev("wlan0", 3, "1", "DEVTYPE=wlan\nINTERFACE=wlan0\n", false);
        dev("br0", 4, "1", "DEVTYPE=bridge\n", false);
        dev("lo", 1, "772", "INTERFACE=lo\n", false);
        dev("tun0", 5, "65534", "INTERFACE=tun0\n", true);
        dev("tap0", 6, "1", "INTERFACE=tap0\n", true);
        dev("wg0", 7, "65534", "DEVTYPE=wireguard\nINTERFACE=wg0\n", false);
        dev("ppp0", 8, "512", "DEVTYPE=ppp\n", false);
        dev("vti0", 9, "768", "INTERFACE=vti0\n", false);
        dev("ipsec0", 12, "65534", "INTERFACE=ipsec0\n", false);
        for i in 1..=4 {
            assert!(!is_vpn_index(&net, i), "{i} ist kein VPN");
        }
        for i in [5, 6, 7, 8, 9, 12] {
            assert!(is_vpn_index(&net, i), "{i} ist ein VPN");
        }
        assert!(!is_vpn_index(&net, 99));
        let _ = std::fs::remove_dir_all(&net);
    }

    #[test]
    fn ausfall_wird_einmal_gemeldet() {
        assert!(!is_vpn_index(Path::new("/gibt-es-nicht/net"), 3));
        assert!(take_failure().is_some_and(|f| f.contains("/gibt-es-nicht/net")));
        assert!(!is_vpn_index(Path::new("/gibt-es-nicht/net"), 3));
        assert_eq!(take_failure(), None);
    }

    #[test]
    fn eigene_adressen_sind_kein_vpn() {
        for a in ["127.0.0.1", "::1", "::ffff:127.0.0.1", "", "kein-host", "fe80::1"] {
            assert!(!is_vpn_peer_text(a, 0), "{a}");
        }
    }

    /// Echte Schnittstellen, von Hand in einer Netzumgebung mit Tunneln (sonst ohne Adressen, also ohne Aussage):
    /// `DVHUB_TEST_VPN_PEERS`/`DVHUB_TEST_LAN_PEERS` = Adressen mit Leerzeichen getrennt.
    #[test]
    fn echte_schnittstellen() {
        let list = |k: &str| std::env::var(k).unwrap_or_default().split_whitespace().map(str::to_string).collect::<Vec<_>>();
        for a in list("DVHUB_TEST_VPN_PEERS") {
            assert!(is_vpn_peer_text(&a, 0), "{a} kommt über ein VPN");
        }
        for a in list("DVHUB_TEST_LAN_PEERS") {
            assert!(!is_vpn_peer_text(&a, 0), "{a} kommt nicht über ein VPN");
        }
    }
}

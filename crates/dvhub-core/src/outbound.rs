//! Ausgehende HTTP-Anfragen (Node `services/outbound-fetch.js` + `host-address.js`).
//!
//! Zwei Wege:
//!
//! * [`OutboundHttp::internet`] – Ziele aus der Config, die im Internet liegen sollen (Preise, Prognosen, Portal,
//!   Lizenz, Benachrichtigungen …). Jeder Name wird beim Verbinden aufgelöst und **jede** Adresse geprüft (nichts auf
//!   der Box selbst, kein link-local, keine 0-Adresse, kein Multicast) – verbunden wird nur zu geprüften Adressen,
//!   kein zweites Auflösen (DNS-Rebinding). Adressen in Ziffern in der URL müssen öffentlich sein (Node
//!   `IP_LITERAL_KINDS = ['public']`). Keine Umleitungen (3xx kommt als Antwort zurück), keine wiederverwendeten
//!   Verbindungen, Frist 60 s (Node `DEFAULT_TIMEOUT_MS`).
//! * [`OutboundHttp::lan`] – Geräte im Heimnetz (Wallboxen, Shelly, my-PV …): ohne Adressfilter, kurze Frist.
//!
//! Erstfassung; die genaue Parität zu `host-address.js` (`classifyHost`, eigener Hostname) prüft das
//! Paket, das den ersten Internet-Abruf portiert (`dvhub-prices`), und meldet Lücken als Wunsch.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

/// Vorgaben.
#[derive(Debug, Clone)]
pub struct OutboundOptions {
    pub internet_timeout: Duration,
    pub lan_timeout: Duration,
    pub user_agent: String,
}

impl Default for OutboundOptions {
    fn default() -> Self {
        Self {
            internet_timeout: Duration::from_secs(60),
            lan_timeout: Duration::from_secs(10),
            user_agent: format!("dvhub/{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

/// Art einer Adresse (Node `classifyHost`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddrKind {
    Public,
    Private,
    Loopback,
    LinkLocal,
    Unspecified,
    Multicast,
}

/// Adresse einordnen (IPv4-gemappte IPv6 wie IPv4).
pub fn classify(ip: IpAddr) -> AddrKind {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => classify_v4(v4),
            None => classify_v6(v6),
        },
    }
}

fn classify_v4(ip: Ipv4Addr) -> AddrKind {
    let o = ip.octets();
    if ip.is_unspecified() || o[0] == 0 {
        AddrKind::Unspecified
    } else if ip.is_loopback() {
        AddrKind::Loopback
    } else if ip.is_link_local() {
        AddrKind::LinkLocal
    } else if ip.is_multicast() || ip.is_broadcast() || o[0] >= 240 {
        AddrKind::Multicast
    } else if ip.is_private() || (o[0] == 100 && (64..128).contains(&o[1])) {
        AddrKind::Private
    } else {
        AddrKind::Public
    }
}

fn classify_v6(ip: Ipv6Addr) -> AddrKind {
    let s = ip.segments();
    if ip.is_unspecified() {
        AddrKind::Unspecified
    } else if ip.is_loopback() {
        AddrKind::Loopback
    } else if (s[0] & 0xffc0) == 0xfe80 {
        AddrKind::LinkLocal
    } else if ip.is_multicast() {
        AddrKind::Multicast
    } else if (s[0] & 0xfe00) == 0xfc00 {
        AddrKind::Private
    } else {
        AddrKind::Public
    }
}

/// Für einen aufgelösten Namen zulässig (Internet-Weg)?
pub fn resolved_allowed(ip: IpAddr) -> bool {
    !matches!(classify(ip), AddrKind::Loopback | AddrKind::LinkLocal | AddrKind::Unspecified | AddrKind::Multicast)
}

/// Fehler des Internet-Wegs vor dem Senden.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OutboundError {
    #[error("ungültige URL")]
    BadUrl,
    #[error("nur http/https")]
    Scheme,
    #[error("Adresse {0} ist nicht öffentlich")]
    NotPublic(String),
}

/// Text eines Netzfehlers ohne Geheimnisse: Manche Dienste tragen ihren Zugang in der Adresse (Telegram-Token, Schlüssel
/// von Uptime Kuma, ntfy-Thema, `?token=`), und `reqwest` schreibt die volle Adresse in den Fehlertext. Es bleiben nur
/// Schema, Name und Port.
pub fn error_text(e: &reqwest::Error) -> String {
    let text = e.to_string();
    match e.url() {
        Some(u) => text.replace(u.as_str(), &crate::config_redaction::url_host_only(u.as_str())),
        None => text,
    }
}

/// Prüfresolver: löst auf und lässt nur zulässige Adressen durch.
struct CheckedResolver;

impl reqwest::dns::Resolve for CheckedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.filter(|a| resolved_allowed(a.ip())).collect();
            if addrs.is_empty() {
                return Err(format!("{host}: keine zulässige Adresse (Box selbst, link-local, 0 oder Multicast)").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

#[derive(Clone)]
pub struct OutboundHttp {
    internet: reqwest::Client,
    lan: reqwest::Client,
}

impl OutboundHttp {
    pub fn new(o: OutboundOptions) -> Self {
        // Ein Bau-Fehler hier hieße: rustls/ring fehlt im Binary – dann gibt es auch keinen sinnvollen Rückfall.
        let internet = reqwest::Client::builder()
            .dns_resolver(Arc::new(CheckedResolver))
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(0)
            .timeout(o.internet_timeout)
            .user_agent(o.user_agent.clone())
            .build()
            .unwrap_or_default();
        let lan = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(o.lan_timeout)
            .user_agent(o.user_agent)
            .build()
            .unwrap_or_default();
        Self { internet, lan }
    }

    /// Anfrage ins Internet (geprüft, siehe Modul-Doku).
    pub fn internet(&self, method: reqwest::Method, url: &str) -> Result<reqwest::RequestBuilder, OutboundError> {
        let u = reqwest::Url::parse(url).map_err(|_| OutboundError::BadUrl)?;
        if u.scheme() != "http" && u.scheme() != "https" {
            return Err(OutboundError::Scheme);
        }
        let host = u.host_str().ok_or(OutboundError::BadUrl)?;
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = bare.parse::<IpAddr>()
            && classify(ip) != AddrKind::Public
        {
            return Err(OutboundError::NotPublic(ip.to_string()));
        }
        Ok(self.internet.request(method, u))
    }

    /// Anfrage an ein Gerät im Heimnetz (ohne Adressfilter).
    pub fn lan(&self, method: reqwest::Method, url: &str) -> Result<reqwest::RequestBuilder, OutboundError> {
        let u = reqwest::Url::parse(url).map_err(|_| OutboundError::BadUrl)?;
        if u.scheme() != "http" && u.scheme() != "https" {
            return Err(OutboundError::Scheme);
        }
        Ok(self.lan.request(method, u))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adressen_einordnen() {
        let k = |s: &str| classify(s.parse().expect("ip"));
        assert_eq!(k("127.0.0.1"), AddrKind::Loopback);
        assert_eq!(k("::1"), AddrKind::Loopback);
        assert_eq!(k("::ffff:127.0.0.1"), AddrKind::Loopback);
        assert_eq!(k("169.254.1.1"), AddrKind::LinkLocal);
        assert_eq!(k("fe80::1"), AddrKind::LinkLocal);
        assert_eq!(k("0.0.0.0"), AddrKind::Unspecified);
        assert_eq!(k("0.1.2.3"), AddrKind::Unspecified);
        assert_eq!(k("192.168.1.60"), AddrKind::Private);
        assert_eq!(k("100.64.0.1"), AddrKind::Private);
        assert_eq!(k("fd00::1"), AddrKind::Private);
        assert_eq!(k("224.0.0.251"), AddrKind::Multicast);
        assert_eq!(k("1.1.1.1"), AddrKind::Public);
        assert!(resolved_allowed("192.168.1.2".parse().expect("ip")), "Namen dürfen auf Heimnetz-Adressen zeigen");
        assert!(!resolved_allowed("127.0.0.1".parse().expect("ip")));
    }

    #[test]
    fn internet_weg_prueft_ziffern_adressen() {
        let h = OutboundHttp::new(OutboundOptions::default());
        assert!(h.internet(reqwest::Method::GET, "https://dvhub.online/v1/x").is_ok());
        assert_eq!(h.internet(reqwest::Method::GET, "http://127.0.0.1:8080/").err(), Some(OutboundError::NotPublic("127.0.0.1".into())));
        assert_eq!(h.internet(reqwest::Method::GET, "http://[::1]/").err(), Some(OutboundError::NotPublic("::1".into())));
        assert_eq!(h.internet(reqwest::Method::GET, "http://192.168.1.5/").err(), Some(OutboundError::NotPublic("192.168.1.5".into())));
        assert_eq!(h.internet(reqwest::Method::GET, "ftp://x/").err(), Some(OutboundError::Scheme));
        assert!(h.lan(reqwest::Method::GET, "http://192.168.1.5/status").is_ok());
    }
}

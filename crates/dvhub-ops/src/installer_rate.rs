//! Versuchsbegrenzung der Installateur-Routen (Node `checkRateLimit`, routes-api.js:1947 @84694cce, aufgerufen am
//! Anfang von `handleInstallerRequest` :3123 – vor jedem Tor, also auch für Anmeldung und Delegierungen).
//!
//! Gleitendes Fenster (60 s) je Absender: 120 Aufrufe von außen, 600 aus dem Heimnetz. IPv6 zählt je /64, IPv4 je
//! Adresse. Der Speicher ist begrenzt: höchstens 5000 Absender (der älteste fliegt zuerst), Einträge ohne Aufruf seit
//! zwei Fenstern werden abgeräumt. Der Absender kommt wie in Node aus `deriveClientIp` (vertrauter Proxy), die
//! Heimnetz-Entscheidung wie `isLocalNetworkRequest` (`security.lanCidrs`, `security.trustedClientIps`, Support-Tunnel
//! ist nicht „die Box“).
//!
//! Die Heimnetz-Helfer liegen hier nochmals, weil Fach-Crates einander nicht kennen (Gegenstück
//! `dvhub_api::auth`); Änderungen dort bitte hier nachziehen.

use dvhub_core::Ctx;
use dvhub_core::http::{Request, Response, SupportTunnel, derive_client_ip};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_millis(60_000);
const MAX_EXTERNAL: u32 = 120;
const MAX_LAN: u32 = 600;
const MAX_KEYS: usize = 5000;

struct Bucket {
    window_start: Instant,
    count: u32,
    prev_count: u32,
}

#[derive(Default)]
struct Inner {
    buckets: HashMap<String, Bucket>,
    /// Einfügereihenfolge (Node: Map-Reihenfolge) – vorne der älteste.
    order: VecDeque<String>,
    last_sweep: Option<Instant>,
}

/// Rate-Limit je Absender.
#[derive(Default)]
pub struct RateLimiter {
    inner: Mutex<Inner>,
}

impl RateLimiter {
    /// Node `getRateLimitKey(req)`: IPv6 auf /64 zusammengefasst, leer → `unknown`.
    pub fn key_for(ip: &str) -> String {
        rate_limit_key(ip)
    }

    /// `true` = durch, `false` = 429.
    pub fn check(&self, key: &str, is_lan: bool, now: Instant) -> bool {
        let limit = if is_lan { MAX_LAN } else { MAX_EXTERNAL };
        let mut g = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *g;
        // Node räumt alle 5 min ALLE Einträge ab, die zwei Fenster lang ruhten (nicht nur den ältesten): sonst bliebe
        // ein ruhender Absender hinter einem dauernd aktiven vorne in der Reihe liegen und bekäme nach langer Ruhe
        // noch sein altes Vorfenster angerechnet (falsches 429). Hier einmal je Fenster, billig bei höchstens 5000.
        let due = inner.last_sweep.is_none_or(|t| now.saturating_duration_since(t) >= WINDOW);
        if due {
            inner.last_sweep = Some(now);
            let buckets = &mut inner.buckets;
            buckets.retain(|_, b| now.saturating_duration_since(b.window_start) <= WINDOW * 2);
            inner.order.retain(|k| buckets.contains_key(k));
        }
        if !inner.buckets.contains_key(key) {
            // Die Obergrenze hält den Speicher klein, auch wenn jemand den Absender laufend wechselt.
            while inner.buckets.len() >= MAX_KEYS {
                match inner.order.pop_front() {
                    Some(k) => {
                        inner.buckets.remove(&k);
                    }
                    None => break,
                }
            }
            inner.order.push_back(key.to_string());
            inner.buckets.insert(key.to_string(), Bucket { window_start: now, count: 0, prev_count: 0 });
        }
        let Some(b) = inner.buckets.get_mut(key) else { return true };
        if now.saturating_duration_since(b.window_start) > WINDOW {
            b.prev_count = b.count;
            b.window_start = now;
            b.count = 0;
        }
        b.count = b.count.saturating_add(1);
        let elapsed = now.saturating_duration_since(b.window_start).as_secs_f64();
        let prev_weight = 1.0 - elapsed / WINDOW.as_secs_f64();
        let approx = f64::from(b.count) + (f64::from(b.prev_count) * prev_weight).floor();
        approx <= f64::from(limit)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).buckets.len()
    }
}

fn limiter() -> &'static RateLimiter {
    static R: OnceLock<RateLimiter> = OnceLock::new();
    R.get_or_init(RateLimiter::default)
}

/// Node `checkRateLimit(req, res)` für die Installateur-Routen: `Some(Antwort)` = 429, sonst weiter.
pub fn gate(req: &Request, ctx: &Ctx) -> Option<Response> {
    let cfg = ctx.config.effective();
    let raw = socket_ip(req);
    let ip = derive_client_ip(&raw, req.headers(), &cfg);
    let support = req.extensions().get::<SupportTunnel>().is_some();
    // Gegenstellen eines VPN-Tunnels zählen nicht als Heimnetz (SI-3), wie in `dvhub_api::auth`.
    let lan = is_local_network(&ip, support, &cfg) && !is_vpn_peer_text(&raw, 0) && !is_vpn_peer_text(&ip, 0);
    if limiter().check(&RateLimiter::key_for(&ip), lan, Instant::now()) {
        return None;
    }
    // Node: `writeHead(429, { ...SECURITY_HEADERS, 'Retry-After': '60', 'content-type': 'application/json' })`.
    let mut r = dvhub_core::http::json(http::StatusCode::TOO_MANY_REQUESTS, &json!({ "error": "Too many requests" }));
    r.headers_mut().insert(http::header::CONTENT_TYPE, http::HeaderValue::from_static("application/json"));
    r.headers_mut().insert("retry-after", http::HeaderValue::from_static("60"));
    Some(r)
}

/// Socket-Adresse wie Node `remoteAddress` ohne `::ffff:`-Vorsatz.
fn socket_ip(req: &Request) -> String {
    req.extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| match c.0.ip() {
            std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(|| v6.to_string(), |v4| v4.to_string()),
            std::net::IpAddr::V4(v4) => v4.to_string(),
        })
        .unwrap_or_default()
}

use dvhub_config::ip_access::{ip_matches_cidr, is_default_private_addr, own_ipv6_prefixes, rate_limit_key};
use dvhub_config::vpn_iface::is_vpn_peer_text;

// ── Heimnetz-Entscheidung (Node `isLocalNetworkRequest`, routes-api.js:1496) ─────────────────────────────────────

use dvhub_config::js::js_string;

fn is_local_network(addr: &str, support: bool, cfg: &Value) -> bool {
    if (addr == "127.0.0.1" || addr == "::1") && !support {
        return true;
    }
    let sec = cfg.get("security");
    let list = |k: &str| -> Vec<String> {
        sec.and_then(|x| x.get(k))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter(|v| dvhub_config::js::truthy(Some(v))).map(js_string).collect())
            .unwrap_or_default()
    };
    let cidrs = list("lanCidrs");
    let in_range =
        if cidrs.is_empty() { is_default_private_addr(addr, &own_ipv6_prefixes()) } else { cidrs.iter().any(|c| ip_matches_cidr(addr, c)) };
    if !in_range {
        return false;
    }
    let trusted = list("trustedClientIps");
    if !trusted.is_empty() {
        let norm = addr.strip_prefix("::ffff:").unwrap_or(addr);
        if !trusted.iter().any(|t| t.strip_prefix("::ffff:").unwrap_or(t) == norm) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speicher_bleibt_begrenzt() {
        let r = RateLimiter::default();
        let t0 = Instant::now();
        for i in 0..(MAX_KEYS + 1000) {
            assert!(r.check(&format!("v4:10.0.{}.{}", i / 250, i % 250), false, t0));
        }
        assert_eq!(r.len(), MAX_KEYS, "höchstens 5000 Absender");
    }

    #[test]
    fn ruhende_eintraege_werden_abgeraeumt() {
        let r = RateLimiter::default();
        let t0 = Instant::now();
        for i in 0..100 {
            r.check(&format!("k{i}"), false, t0);
        }
        assert_eq!(r.len(), 100);
        r.check("neu", false, t0 + WINDOW * 3);
        assert_eq!(r.len(), 1, "nach drei Fenstern ohne Aufruf sind die alten weg");
    }

    #[test]
    fn ruhender_absender_hinter_aktivem_wird_abgeraeumt() {
        let r = RateLimiter::default();
        let t0 = Instant::now();
        r.check("v4:192.168.0.2", true, t0); // vorne in der Reihe, bleibt aktiv
        for _ in 0..121 {
            r.check("v4:8.8.8.8", false, t0);
        }
        for i in 1..=60 {
            r.check("v4:192.168.0.2", true, t0 + Duration::from_secs(60 * i));
        }
        assert!(r.check("v4:8.8.8.8", false, t0 + Duration::from_secs(3600)), "nach einer Stunde Ruhe nicht mehr gedrosselt");
    }

    #[test]
    fn gleitendes_fenster_und_grenzen() {
        let r = RateLimiter::default();
        let t0 = Instant::now();
        for _ in 0..120 {
            assert!(r.check("v4:1.2.3.4", false, t0));
        }
        assert!(!r.check("v4:1.2.3.4", false, t0), "121. von außen");
        assert!(!r.check("v4:1.2.3.4", false, t0 + WINDOW + Duration::from_millis(1)), "Vorfenster wiegt noch fast voll");
        assert!(r.check("v4:1.2.3.4", false, t0 + WINDOW * 4), "lange Ruhe: wieder frei");
        for _ in 0..600 {
            assert!(r.check("v4:192.168.0.1", true, t0));
        }
        assert!(!r.check("v4:192.168.0.1", true, t0), "601. im Heimnetz");
    }

    #[test]
    fn schluessel_wie_node() {
        assert_eq!(RateLimiter::key_for(""), "unknown");
        assert_eq!(RateLimiter::key_for("1.2.3.4"), "v4:1.2.3.4");
        assert_eq!(RateLimiter::key_for("2001:db8:1:2:ffff::7"), "v6:2001:db8:1:2::/64");
        assert_eq!(RateLimiter::key_for("::1"), "v6:0:0:1:0::/64");
    }

    #[test]
    fn heimnetz_wie_node() {
        let none = json!({});
        assert!(is_local_network("127.0.0.1", false, &none));
        assert!(
            !is_local_network("127.0.0.1", true, &json!({ "security": { "lanCidrs": ["10.0.0.0/8"] } })),
            "Support-Tunnel ist nicht die Box"
        );
        assert!(is_local_network("192.168.1.9", false, &none));
        assert!(!is_local_network("8.8.8.8", false, &none));
        assert!(is_local_network("fe80::1", false, &none));
        assert!(!is_local_network("192.168.1.9", false, &json!({ "security": { "lanCidrs": ["10.0.0.0/8"] } })));
        assert!(is_local_network("10.1.2.3", false, &json!({ "security": { "lanCidrs": ["10.0.0.0/8"] } })));
        assert!(!is_local_network("192.168.1.9", false, &json!({ "security": { "trustedClientIps": ["192.168.1.10"] } })));
    }
}

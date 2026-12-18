//! Anlagen im Heimnetz per mDNS finden (Victron GX, Shelly): `system-discovery.js` @ 84694cce. Die Auswertung der
//! Antwort-Datensätze (PTR, SRV, A, AAAA mit Hersteller-Hinweisen) und das Normalisieren/Entdoppeln sind rein und gegen
//! Node-Vektoren geprüft; das Lauschen steckt hinter [`MdnsBrowser`]. [`UdpMdns`] fragt per „legacy unicast“ (eigener
//! Quellport, RFC 6762 §6.7) – kein Port 5353 belegt, Antworten kommen direkt zurück. Die Route
//! `/api/discovery/systems` gehört `dvhub-api` und ruft [`discover_systems`].

use async_trait::async_trait;
use dvhub_config::js::{to_js_string, trim, truthy};
use serde_json::{Map, Value, json};
use std::time::Duration;

pub const DEFAULT_DISCOVERY_TIMEOUT_MS: u64 = 1500;
const VICTRON_HINTS: [&str; 4] = ["victron", "venus", "cerbo", "gx"];
const SHELLY_HINTS: [&str; 1] = ["shelly"];

/// `String(value || '')`.
fn s_or_empty(v: Option<&Value>) -> String {
    if truthy(v) { to_js_string(v) } else { String::new() }
}

/// `normalizeHost`: trim, ein Punkt am Ende weg, klein.
fn normalize_host(v: Option<&Value>) -> String {
    let t = s_or_empty(v);
    let t = trim(&t);
    t.strip_suffix('.').unwrap_or(t).to_lowercase()
}
fn normalize_host_str(s: &str) -> String {
    normalize_host(Some(&Value::String(s.into())))
}

fn normalize_ip(v: Option<&Value>) -> String {
    trim(&s_or_empty(v)).to_string()
}

fn is_ipv4(v: Option<&Value>) -> bool {
    let t = normalize_ip(v);
    let parts: Vec<&str> = t.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_digit()))
}

fn is_ipv6(v: Option<&Value>) -> bool {
    normalize_ip(v).contains(':')
}

fn prefer_ip(ip: &str, ipv4: &str, ipv6: &str) -> String {
    [ipv4, ip, ipv6].iter().map(|x| trim(x)).find(|x| !x.is_empty()).unwrap_or("").to_string()
}

fn has_hint(v: &str, hints: &[&str]) -> bool {
    let t = trim(v).to_lowercase();
    hints.iter().any(|h| t.contains(h))
}

/// `extractServiceLabel`: `._<dienst>._tcp.local` am Ende weg.
pub fn extract_service_label(v: &str) -> String {
    let t = trim(v);
    let t = t.strip_suffix('.').unwrap_or(t);
    let lower = t.to_ascii_lowercase();
    if lower.ends_with("._tcp.local") && t.len() >= 11 {
        let pre = &t[..t.len() - 11];
        if let Some(i) = pre.rfind('.') {
            let seg = &pre[i + 1..];
            if let Some(rest) = seg.strip_prefix('_')
                && !rest.is_empty()
                && rest.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            {
                let out = &pre[..i];
                return if out.is_empty() { t.to_string() } else { out.to_string() };
            }
        }
    }
    t.to_string()
}

/// Ein Kandidat (Node-Objekt in `candidates`).
#[derive(Debug, Clone, Default)]
pub struct Candidate {
    pub manufacturer: String,
    pub label: String,
    pub host: String,
    pub ip: String,
    pub ipv4: String,
    pub ipv6: String,
    pub meta: Map<String, Value>,
}

impl Candidate {
    fn to_value(&self) -> Value {
        json!({ "manufacturer": self.manufacturer, "label": self.label, "host": self.host, "ip": self.ip,
            "ipv4": self.ipv4, "ipv6": self.ipv6, "meta": self.meta })
    }
}

#[derive(Default)]
struct Patch {
    label: String,
    host: String,
    ipv4: String,
    ipv6: String,
    service_name: String,
}

/// Kandidaten in Einfügereihenfolge (JS-`Map`).
pub type Candidates = Vec<(String, Candidate)>;

fn upsert(c: &mut Candidates, key: String, p: Patch, manufacturer: &str) {
    let idx = c.iter().position(|(k, _)| *k == key);
    let mut cand = idx.map(|i| c[i].1.clone()).unwrap_or_else(|| Candidate { manufacturer: manufacturer.into(), ..Default::default() });
    if !p.label.is_empty() {
        cand.label = p.label;
    }
    if !p.host.is_empty() {
        cand.host = normalize_host_str(&p.host);
    }
    if !p.ipv4.is_empty() {
        cand.ipv4 = trim(&p.ipv4).into();
    }
    if !p.ipv6.is_empty() {
        cand.ipv6 = trim(&p.ipv6).into();
    }
    cand.meta.insert("serviceName".into(), Value::String(p.service_name));
    cand.ip = prefer_ip(&cand.ip, &cand.ipv4, &cand.ipv6);
    match idx {
        Some(i) => c[i].1 = cand,
        None => c.push((key, cand)),
    }
}

/// `collectMdnsRecords(packet)`: `answers` und `additionals`, nur Objekte.
pub fn collect_mdns_records(packet: &Value) -> Vec<Value> {
    let list = |k: &str| packet.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    list("answers").into_iter().chain(list("additionals")).filter(|r| r.is_object() || r.is_array()).collect()
}

/// `updateCandidates(candidates, records, manufacturer, hints)`.
pub fn update_candidates(c: &mut Candidates, records: &[Value], manufacturer: &str, hints: &[&str]) {
    let ty = |r: &Value| r.get("type").and_then(Value::as_str).unwrap_or("").to_string();
    let mut ips: Vec<(String, (String, String))> = Vec::new();
    for r in records {
        let t = ty(r);
        if t != "A" && t != "AAAA" {
            continue;
        }
        let host = normalize_host(r.get("name"));
        let ip = normalize_ip(r.get("data"));
        if host.is_empty() || ip.is_empty() {
            continue;
        }
        let i = ips.iter().position(|(h, _)| *h == host).unwrap_or_else(|| {
            ips.push((host.clone(), (String::new(), String::new())));
            ips.len() - 1
        });
        if t == "A" {
            ips[i].1.0 = ip;
        } else {
            ips[i].1.1 = ip;
        }
    }
    let ips_of = |h: &str| ips.iter().find(|(k, _)| k == h).map(|(_, v)| v.clone());
    for r in records {
        if ty(r) != "PTR" {
            continue;
        }
        let sn = trim(&s_or_empty(r.get("data"))).to_string();
        if !has_hint(&sn, hints) {
            continue;
        }
        upsert(c, sn.clone(), Patch { label: extract_service_label(&sn), service_name: sn, ..Default::default() }, manufacturer);
    }
    for r in records {
        if ty(r) != "SRV" || !r.get("data").is_some_and(Value::is_object) {
            continue;
        }
        let sn = trim(&s_or_empty(r.get("name"))).to_string();
        let target = normalize_host(r.get("data").and_then(|d| d.get("target")));
        let label = extract_service_label(&sn);
        if !has_hint(&sn, hints) && !has_hint(&target, hints) && !has_hint(&label, hints) {
            continue;
        }
        let (v4, v6) = ips_of(&target).unwrap_or_default();
        let key = if target.is_empty() { sn.clone() } else { target.clone() };
        upsert(
            c,
            key,
            Patch { label: if label.is_empty() { target.clone() } else { label }, host: target, ipv4: v4, ipv6: v6, service_name: sn },
            manufacturer,
        );
    }
    for r in records {
        let t = ty(r);
        if t != "A" && t != "AAAA" {
            continue;
        }
        let host = normalize_host(r.get("name"));
        let ip = normalize_ip(r.get("data"));
        if !has_hint(&host, hints) || ip.is_empty() {
            continue;
        }
        let (v4, v6) = if t == "A" { (ip, String::new()) } else { (String::new(), ip) };
        upsert(
            c,
            host.clone(),
            Patch { label: extract_service_label(&host), host: host.clone(), ipv4: v4, ipv6: v6, service_name: host },
            manufacturer,
        );
    }
    for (_, cand) in c.iter_mut() {
        if !cand.host.is_empty()
            && let Some((v4, v6)) = ips_of(&cand.host)
        {
            if cand.ipv4.is_empty() {
                cand.ipv4 = v4;
            }
            if cand.ipv6.is_empty() {
                cand.ipv6 = v6;
            }
            cand.ip = prefer_ip(&cand.ip, &cand.ipv4, &cand.ipv6);
        }
    }
}

/// `buildDiscoveryId`.
fn discovery_id(manufacturer: &str, label: Option<&Value>, host: &str, ip: &str, ipv4: &str, ipv6: &str) -> String {
    let ph = {
        let p = prefer_ip(ip, ipv4, ipv6);
        if !p.is_empty() {
            p
        } else if !normalize_host_str(host).is_empty() {
            normalize_host_str(host)
        } else {
            "unknown".into()
        }
    };
    let raw = if truthy(label) { to_js_string(label) } else { "system".into() };
    let lower = trim(&raw).to_lowercase();
    let mut slug = String::new();
    let mut dash = false;
    for ch in lower.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            slug.push(ch);
            dash = false;
        } else if !dash {
            slug.push('-');
            dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "system" } else { slug };
    let m = trim(manufacturer).to_lowercase();
    let m = if m.is_empty() { "system".to_string() } else { m };
    format!("{m}-{slug}-{ph}")
}

/// `normalizeAndDedupe(systems, { manufacturer })`.
pub fn normalize_and_dedupe(systems: &[Value], manufacturer: &str) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for e in systems {
        if !e.is_object() {
            continue;
        }
        let host = normalize_host(e.get("host"));
        let ipv4 = if truthy(e.get("ipv4")) {
            normalize_ip(e.get("ipv4"))
        } else if is_ipv4(e.get("ip")) {
            normalize_ip(e.get("ip"))
        } else {
            String::new()
        };
        let ipv6 = if truthy(e.get("ipv6")) {
            normalize_ip(e.get("ipv6"))
        } else if is_ipv6(e.get("ip")) {
            normalize_ip(e.get("ip"))
        } else {
            String::new()
        };
        let ip = prefer_ip(&normalize_ip(e.get("ip")), &ipv4, &ipv6);
        if host.is_empty() && ip.is_empty() && ipv4.is_empty() && ipv6.is_empty() {
            continue;
        }
        let id = if truthy(e.get("id")) {
            e["id"].clone()
        } else {
            Value::String(discovery_id(manufacturer, e.get("label"), &host, &ip, &ipv4, &ipv6))
        };
        let label = if truthy(e.get("label")) {
            to_js_string(e.get("label"))
        } else if !host.is_empty() {
            host.clone()
        } else if !ip.is_empty() {
            ip.clone()
        } else {
            "System".into()
        };
        let label = trim(&label).to_string();
        let mut sys = Map::new();
        sys.insert("id".into(), id);
        sys.insert("label".into(), Value::String(label.clone()));
        sys.insert("host".into(), Value::String(host.clone()));
        sys.insert("ip".into(), Value::String(ip.clone()));
        sys.insert("ipv4".into(), Value::String(ipv4.clone()));
        sys.insert("ipv6".into(), Value::String(ipv6.clone()));
        if let Some(Value::Object(m)) = e.get("meta")
            && !m.is_empty()
        {
            sys.insert("meta".into(), Value::Object(m.clone()));
        }
        let key = [trim(manufacturer).to_lowercase(), normalize_host_str(&host), ipv4, ipv6, ip, trim(&label).to_lowercase()].join("|");
        if !seen.insert(key) {
            continue;
        }
        out.push(Value::Object(sys));
    }
    out
}

/// Eine mDNS-Anfrage (Name, Typ).
pub type Question = (&'static str, &'static str);

/// Lauscht `timeout` lang nach Antworten auf `queries` und liefert die Pakete (`{ answers, additionals }` in
/// multicast-dns-Gestalt). Fehler = Socket-Fehler (Node: `error`-Ereignis).
#[async_trait]
pub trait MdnsBrowser: Send + Sync {
    async fn browse(&self, queries: &[Vec<Question>], timeout: Duration) -> Result<Vec<Value>, String>;
}

fn provider(manufacturer: &str) -> Option<(&'static [&'static str], Vec<Vec<Question>>)> {
    match manufacturer {
        "victron" => {
            Some((&VICTRON_HINTS, vec![vec![("_http._tcp.local", "PTR")], vec![("venus.local", "A")], vec![("venus.local", "AAAA")]]))
        }
        "shelly" => Some((&SHELLY_HINTS, vec![vec![("_shelly._tcp.local", "PTR")], vec![("_http._tcp.local", "PTR")]])),
        _ => None,
    }
}

/// `discoverSystems({ manufacturer, timeoutMs })`: unbekannter Hersteller → Fehler; nichts gefunden → leere Liste.
pub async fn discover_systems(manufacturer: &str, timeout: Duration, browser: &dyn MdnsBrowser) -> Result<Vec<Value>, String> {
    let Some((hints, queries)) = provider(manufacturer) else {
        return Err(format!("discovery not supported for manufacturer: {manufacturer}"));
    };
    let packets = browser.browse(&queries, timeout).await?;
    let mut c = Candidates::new();
    for p in &packets {
        update_candidates(&mut c, &collect_mdns_records(p), manufacturer, hints);
    }
    let first = normalize_and_dedupe(&c.iter().map(|(_, x)| x.to_value()).collect::<Vec<_>>(), manufacturer);
    if first.is_empty() {
        return Ok(Vec::new());
    }
    Ok(normalize_and_dedupe(&first, manufacturer))
}

// --- DNS über UDP (nur die Teile, die die Auswertung braucht) ---

fn qtype(t: &str) -> u16 {
    match t {
        "A" => 1,
        "PTR" => 12,
        "TXT" => 16,
        "AAAA" => 28,
        "SRV" => 33,
        _ => 255,
    }
}

/// Anfrage-Paket (ID 0, keine Flags, Klasse IN).
pub fn encode_query(qs: &[Question]) -> Vec<u8> {
    let mut b = vec![0, 0, 0, 0];
    b.extend_from_slice(&(qs.len() as u16).to_be_bytes());
    b.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    for (name, t) in qs {
        for label in name.split('.').filter(|l| !l.is_empty()) {
            b.push(label.len().min(63) as u8);
            b.extend_from_slice(&label.as_bytes()[..label.len().min(63)]);
        }
        b.push(0);
        b.extend_from_slice(&qtype(t).to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
    }
    b
}

fn read_name(p: &[u8], mut off: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut end = None;
    let mut jumps = 0;
    loop {
        let len = *p.get(off)? as usize;
        if len == 0 {
            off += 1;
            break;
        }
        if len & 0xc0 == 0xc0 {
            let ptr = ((len & 0x3f) << 8) | *p.get(off + 1)? as usize;
            if end.is_none() {
                end = Some(off + 2);
            }
            jumps += 1;
            if jumps > 32 {
                return None;
            }
            off = ptr;
            continue;
        }
        let l = p.get(off + 1..off + 1 + len)?;
        labels.push(String::from_utf8_lossy(l).into_owned());
        off += 1 + len;
    }
    Some((labels.join("."), end.unwrap_or(off)))
}

/// Antwort-Paket → `{ answers, additionals }` (A, AAAA, PTR, SRV mit Daten; andere Typen nur mit `type`/`name`).
pub fn decode_packet(p: &[u8]) -> Option<Value> {
    let u16at = |o: usize| -> Option<u16> { Some(u16::from_be_bytes([*p.get(o)?, *p.get(o + 1)?])) };
    let (qd, an, ns, ar) = (u16at(4)?, u16at(6)?, u16at(8)?, u16at(10)?);
    let mut off = 12;
    for _ in 0..qd {
        let (_, o) = read_name(p, off)?;
        off = o + 4;
    }
    let mut sections = [Vec::new(), Vec::new(), Vec::new()];
    for (si, n) in [an, ns, ar].into_iter().enumerate() {
        for _ in 0..n {
            let (name, o) = read_name(p, off)?;
            let t = u16at(o)?;
            let rdlen = usize::from(u16at(o + 8)?);
            let rd = o + 10;
            let data = p.get(rd..rd + rdlen)?;
            let (ty, val) = match t {
                1 if rdlen == 4 => ("A", Value::String(std::net::Ipv4Addr::new(data[0], data[1], data[2], data[3]).to_string())),
                28 if rdlen == 16 => {
                    let mut a = [0u8; 16];
                    a.copy_from_slice(data);
                    ("AAAA", Value::String(std::net::Ipv6Addr::from(a).to_string()))
                }
                12 => ("PTR", read_name(p, rd).map_or(Value::Null, |(n, _)| Value::String(n))),
                33 if rdlen >= 6 => {
                    let target = read_name(p, rd + 6).map_or(String::new(), |(n, _)| n);
                    ("SRV", json!({ "priority": u16at(rd)?, "weight": u16at(rd + 2)?, "port": u16at(rd + 4)?, "target": target }))
                }
                16 => ("TXT", Value::Array(Vec::new())),
                _ => ("UNKNOWN", Value::Null),
            };
            sections[si].push(json!({ "type": ty, "name": name, "data": val }));
            off = rd + rdlen;
        }
    }
    let [answers, _, additionals] = sections;
    Some(json!({ "answers": answers, "additionals": additionals }))
}

/// mDNS über UDP (Multicast 224.0.0.251:5353, Antworten per Unicast an den eigenen Port).
pub struct UdpMdns;

#[async_trait]
impl MdnsBrowser for UdpMdns {
    async fn browse(&self, queries: &[Vec<Question>], timeout: Duration) -> Result<Vec<Value>, String> {
        let sock = tokio::net::UdpSocket::bind(("0.0.0.0", 0)).await.map_err(|e| e.to_string())?;
        for q in queries {
            sock.send_to(&encode_query(q), ("224.0.0.251", 5353)).await.map_err(|e| e.to_string())?;
        }
        let mut out = Vec::new();
        let deadline = tokio::time::Instant::now() + timeout;
        let mut buf = vec![0u8; 9000];
        loop {
            match tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
                Err(_) => break,
                Ok(Err(e)) => return Err(e.to_string()),
                Ok(Ok((n, _))) => {
                    if let Some(p) = decode_packet(&buf[..n]) {
                        out.push(p);
                    }
                }
            }
        }
        Ok(out)
    }
}

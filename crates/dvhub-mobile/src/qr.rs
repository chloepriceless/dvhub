//! Inhalt und Bild des Kopplungs-QR-Codes – `services/mobile-link/qr.js` @84694cce.
//!
//! `dvhub://pair?v=1&b=<Box-Schlüssel>&s=<Geheimnis>&e=<Ablauf Unix-s>&n=<Name>&l=<host:port,…>&r=<Relay-URL>`;
//! `l` und `r` können fehlen. Kodierung wie `URLSearchParams` (application/x-www-form-urlencoded).

use crate::crypto::{CResult, CryptoError, PROTOCOL_VERSION, b64u, from_b64u, js_slice};

pub const QR_PREFIX: &str = "dvhub://pair?";
pub const LAN_PATH: &str = "/api/mobile-link/ws";

fn host_ok(h: &str) -> bool {
    (1..=255).contains(&h.len()) && h.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'[' | b']' | b':'))
}

/// `lanUrl(host)`.
pub fn lan_url(host: &str) -> String {
    format!("ws://{host}{LAN_PATH}")
}

/// `URLSearchParams`-Serialisierung eines Werts.
pub fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b' ' => out.push('+'),
            b'*' | b'-' | b'.' | b'_' => out.push(char::from(b)),
            _ if b.is_ascii_alphanumeric() => out.push(char::from(b)),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `URLSearchParams`-Lesen eines Werts (`+` = Leerzeichen, `%xx`, kaputte Folgen bleiben stehen).
pub fn form_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (char::from(b[i + 1]).to_digit(16), char::from(b[i + 2]).to_digit(16)) {
                (Some(h), Some(l)) => {
                    out.push(u8::try_from(h * 16 + l).unwrap_or(0));
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `new URLSearchParams(text)` → Paare.
pub fn form_parse(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (form_decode(k), form_decode(v)),
            None => (form_decode(p), String::new()),
        })
        .collect()
}

/// Eingaben für [`build_pair_payload`].
pub struct PairPayload<'a> {
    pub box_public_raw: &'a [u8],
    pub secret: &'a [u8],
    pub name: &'a str,
    pub lan: &'a [String],
    pub relay: Option<&'a str>,
    pub exp_sec: i64,
}

/// `buildPairPayload(...)`.
pub fn build_pair_payload(p: &PairPayload<'_>) -> String {
    let name = if p.name.is_empty() { "DVhub" } else { p.name };
    let mut q = vec![
        ("v", PROTOCOL_VERSION.to_string()),
        ("b", b64u(p.box_public_raw)),
        ("s", b64u(p.secret)),
        ("e", p.exp_sec.to_string()),
        ("n", js_slice(name, 40)),
    ];
    let hosts: Vec<&str> = p.lan.iter().map(String::as_str).filter(|h| host_ok(h)).take(2).collect();
    if !hosts.is_empty() {
        q.push(("l", hosts.join(",")));
    }
    if let Some(r) = p.relay.filter(|r| !r.is_empty()) {
        q.push(("r", r.to_string()));
    }
    let body: Vec<String> = q.iter().map(|(k, v)| format!("{k}={}", form_encode(v))).collect();
    format!("{QR_PREFIX}{}", body.join("&"))
}

/// Gelesener Kopplungs-Code (`parsePairPayload`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPair {
    pub box_public_raw: Vec<u8>,
    pub secret: Vec<u8>,
    pub name: String,
    pub lan: Vec<String>,
    pub relay: Option<String>,
    pub exp_sec: i64,
}

/// `parsePairPayload(text)`.
pub fn parse_pair_payload(text: &str) -> CResult<ParsedPair> {
    let Some(rest) = text.strip_prefix(QR_PREFIX) else { return Err(CryptoError("not_a_pairing_code")) };
    let q = form_parse(rest);
    let get = |k: &str| q.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
    if get("v") != Some(&PROTOCOL_VERSION.to_string()) {
        return Err(CryptoError("version_unsupported"));
    }
    let relay = get("r").filter(|r| r.starts_with("ws://") || r.starts_with("wss://")).map(str::to_string);
    let exp = get("e").and_then(|e| e.trim().parse::<f64>().ok()).filter(|x| x.is_finite()).unwrap_or(0.0);
    Ok(ParsedPair {
        box_public_raw: from_b64u(get("b").unwrap_or(""), Some(65))?,
        secret: from_b64u(get("s").unwrap_or(""), Some(32))?,
        name: get("n").unwrap_or("").to_string(),
        lan: get("l").unwrap_or("").split(',').filter(|h| host_ok(h)).map(lan_url).collect(),
        relay,
        exp_sec: exp as i64,
    })
}

/// QR-Matrix (Bytemodus, Fehlerkorrektur M, kleinste Version) – `qrcode(0, 'M').addData(text, 'Byte')`.
pub fn qr_matrix(text: &str) -> Option<(usize, Vec<bool>)> {
    for v in 1..=40 {
        let mut bits = qrcode::bits::Bits::new(qrcode::Version::Normal(v));
        if bits.push_byte_data(text.as_bytes()).is_err() || bits.push_terminator(qrcode::EcLevel::M).is_err() {
            continue;
        }
        let code = qrcode::QrCode::with_bits(bits, qrcode::EcLevel::M).ok()?;
        return Some((code.width(), code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect()));
    }
    None
}

/// `qrSvg(text)` – SVG ohne Skript, waagrechte Läufe statt Teilpfad je Modul.
pub fn qr_svg(text: &str) -> String {
    let Some((n, dark)) = qr_matrix(text) else { return String::new() };
    let margin = 4;
    let mut d = String::new();
    for y in 0..n {
        let mut x = 0;
        while x < n {
            if !dark[y * n + x] {
                x += 1;
                continue;
            }
            let mut run = 1;
            while x + run < n && dark[y * n + x + run] {
                run += 1;
            }
            d.push_str(&format!("M{} {}h{run}v1h-{run}z", x + margin, y + margin));
            x += run;
        }
    }
    let size = n + margin * 2;
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {size} {size}\" shape-rendering=\"crispEdges\"><rect width=\"{size}\" height=\"{size}\" fill=\"#fff\"/><path fill=\"#000\" d=\"{d}\"/></svg>"
    )
}

//! `services/license/keygen-verify.js` @84694cce: Offline-Prüfung von Keygen-Schlüsseln (`key/{payload}.{sig}`) und
//! Machine-Files (`-----BEGIN MACHINE FILE-----`, `base64+ed25519`) gegen den Ed25519-Kontoschlüssel, Lesen der
//! `appliance-id`.
//!
//! Base64 wie Node `Buffer.from(s, 'base64')`: Zeichen außerhalb des Alphabets werden übersprungen, `=` beendet,
//! ein einzelnes Restzeichen fällt weg. Ed25519-Prüfung wie OpenSSL (RFC 8032 ohne Kofaktor, `S` kanonisch).

use dvhub_config::js::{is_js_space, strict_eq, to_number};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde_json::Value;
use std::path::Path;

/// Node `MACHINE_FILE_ALG`.
pub const MACHINE_FILE_ALG: &str = "base64+ed25519";

fn unbase64(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// `Buffer.from(s, 'base64')` (auch base64url).
pub fn node_base64(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in s.as_bytes() {
        if c == b'=' {
            break;
        }
        let Some(v) = unbase64(c) else { continue };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// Node `toEd25519PublicKey(raw)`: 64 Hex-Zeichen oder base64/base64url mit genau 32 Byte.
pub fn to_ed25519_public_key(raw: &str) -> Option<VerifyingKey> {
    let s = dvhub_config::js::trim(raw);
    let bytes = if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) { hex::decode(s).ok()? } else { node_base64(s) };
    let arr: [u8; 32] = bytes.try_into().ok()?;
    VerifyingKey::from_bytes(&arr).ok()
}

/// Ergebnis einer Prüfung (`{ valid, reason? }`).
#[derive(Debug, Clone, PartialEq)]
pub struct KeyVerify {
    pub valid: bool,
    pub reason: Option<&'static str>,
}

impl KeyVerify {
    fn bad(reason: &'static str) -> Self {
        Self { valid: false, reason: Some(reason) }
    }
}

fn verify_raw(signing_data: &str, sig: &[u8], public_key: &str) -> Result<bool, &'static str> {
    let sig: [u8; 64] = sig.try_into().map_err(|_| "signature_length")?;
    let pk = to_ed25519_public_key(public_key).ok_or("public_key")?;
    Ok(pk.verify(signing_data.as_bytes(), &Signature::from_bytes(&sig)).is_ok())
}

/// Node `verifyKeygenSignedKey(signedKey, publicKeyRaw)`.
pub fn verify_signed_key(signed_key: &str, public_key: &str) -> KeyVerify {
    if !signed_key.starts_with("key/") {
        return KeyVerify::bad("format_prefix");
    }
    // `lastIndexOf('.')` in UTF-16-Einheiten; vor Position 5 (`key/` + mind. ein Zeichen) zählt nicht.
    let dot = match signed_key.rfind('.') {
        Some(d) if dvhub_config::js::utf16_len(&signed_key[..d]) > 4 => d,
        _ => return KeyVerify::bad("format_no_signature"),
    };
    let signing_data = &signed_key[..dot];
    let sig = node_base64(&signed_key[dot + 1..]);
    if sig.len() != 64 {
        return KeyVerify::bad("signature_length");
    }
    match verify_raw(signing_data, &sig, public_key) {
        Ok(ok) => KeyVerify { valid: ok, reason: None },
        Err(r) => KeyVerify::bad(r),
    }
}

fn parse_utf8_json(bytes: &[u8]) -> Option<Value> {
    dvhub_config::load::parse_json_text(&String::from_utf8_lossy(bytes)).ok()
}

/// Node `decodeKeygenPayload(signedKey)`: JSON des (geprüften) Schlüssels oder `None`.
pub fn decode_payload(signed_key: &str) -> Option<Value> {
    let rest = signed_key.strip_prefix("key/")?;
    let payload = match signed_key.rfind('.') {
        Some(d) if d > 4 => &signed_key[4..d],
        _ => rest,
    };
    parse_utf8_json(&node_base64(payload))
}

/// Ergebnis von [`verify_machine_file`]. Die Felder sind JSON-Werte wie in Node (Keygen-Daten sind nicht typisiert).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MachineFile {
    pub valid: bool,
    pub reason: Option<&'static str>,
    pub fingerprint: Value,
    pub expiry: Value,
    pub license_id: Value,
    pub max_kwp: Option<f64>,
    pub kind: Option<String>,
    pub dataset: Value,
}

impl MachineFile {
    fn bad(reason: &'static str) -> Self {
        Self { reason: Some(reason), ..Self::default() }
    }
}

fn get<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |cur, k| cur.get(*k))
}

/// `a ?? b` für JSON-Felder: fehlend oder `null` → nächster.
fn coalesce<'a>(vals: impl IntoIterator<Item = Option<&'a Value>>) -> Value {
    vals.into_iter().flatten().find(|v| !v.is_null()).cloned().unwrap_or(Value::Null)
}

fn strip_armor(s: &str) -> String {
    // `/-----BEGIN[A-Z ]*-----/g` und `/-----END[A-Z ]*-----/g`, danach `\s+` weg.
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    'outer: while !rest.is_empty() {
        for tag in ["-----BEGIN", "-----END"] {
            if let Some(after) = rest.strip_prefix(tag) {
                let n = after.bytes().take_while(|b| b.is_ascii_uppercase() || *b == b' ').count();
                if let Some(tail) = after[n..].strip_prefix("-----") {
                    rest = tail;
                    continue 'outer;
                }
            }
        }
        let c = rest.chars().next().unwrap_or(' ');
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out.chars().filter(|c| !is_js_space(*c)).collect()
}

/// Node `verifyKeygenMachineFile(fileContent, publicKeyRaw, { prefix })` (`prefix` `machine` oder `license`).
pub fn verify_machine_file(file_content: &str, public_key: &str, prefix: &str) -> MachineFile {
    let stripped = strip_armor(file_content);
    if stripped.is_empty() {
        return MachineFile::bad("format_empty");
    }
    let Some(cert) = parse_utf8_json(&node_base64(&stripped)) else { return MachineFile::bad("envelope_decode") };
    if cert.is_null() || !(cert.is_object() || cert.is_array()) {
        return MachineFile::bad("envelope_shape");
    }
    if cert.get("alg").and_then(Value::as_str) != Some(MACHINE_FILE_ALG) {
        return MachineFile::bad("alg_unsupported");
    }
    let (Some(enc), Some(sig)) = (cert.get("enc").and_then(Value::as_str), cert.get("sig").and_then(Value::as_str)) else {
        return MachineFile::bad("envelope_fields");
    };
    let sig = node_base64(sig);
    if sig.len() != 64 {
        return MachineFile::bad("signature_length");
    }
    match verify_raw(&format!("{prefix}/{enc}"), &sig, public_key) {
        Err(r) => return MachineFile::bad(r),
        Ok(false) => return MachineFile::bad("signature_mismatch"),
        Ok(true) => {}
    }
    let Some(dataset) = parse_utf8_json(&node_base64(enc)) else { return MachineFile::bad("dataset_decode") };
    let fingerprint = coalesce([get(&dataset, &["data", "attributes", "fingerprint"])]);
    let expiry = coalesce([get(&dataset, &["meta", "expiry"]), get(&dataset, &["data", "attributes", "expiry"])]);
    let included = dataset.get("included").and_then(Value::as_array);
    let find_included = |ty: &str| included.and_then(|a| a.iter().find(|x| strict_eq(x.get("type"), Some(&Value::from(ty)))));
    let license_id = coalesce([
        included.map(|_| find_included("licenses").and_then(|x| x.get("id")).unwrap_or(&Value::Null)),
        get(&dataset, &["data", "relationships", "license", "data", "id"]),
    ]);
    let included_meta = |ty: &str| find_included(ty).and_then(|x| get(x, &["attributes", "metadata"])).filter(|v| !v.is_null());
    let mut metadata = included_meta("licenses").or_else(|| included_meta("policies"));
    if metadata.is_none() && strict_eq(get(&dataset, &["data", "type"]), Some(&Value::from("licenses"))) {
        metadata = get(&dataset, &["data", "attributes", "metadata"]).filter(|v| !v.is_null());
    }
    let raw = metadata.and_then(|m| m.get("maxKwp"));
    let max_kwp = match raw {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(v) => Some(to_number(Some(v))).filter(|x| x.is_finite()),
    };
    let kind = metadata.and_then(|m| m.get("kind")).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    MachineFile { valid: true, reason: None, fingerprint, expiry, license_id, max_kwp, kind, dataset }
}

/// Node `readApplianceId(dataDir)`: `appliance-id` klein geschrieben, nur `[a-z0-9-]{1,36}`, sonst `None`.
pub fn read_appliance_id(data_dir: &Path) -> Option<String> {
    let raw = std::fs::read(data_dir.join("appliance-id")).ok()?;
    let s = dvhub_config::js::trim(&String::from_utf8_lossy(&raw)).to_lowercase();
    (!s.is_empty() && s.len() <= 36 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_wie_node() {
        assert_eq!(node_base64("aGFsbG8="), b"hallo");
        assert_eq!(node_base64("aGFsbG8"), b"hallo");
        assert_eq!(node_base64("aGFs\nbG8"), b"hallo");
        assert_eq!(node_base64("_-8"), vec![0xff, 0xef]);
        assert_eq!(node_base64("a"), Vec::<u8>::new());
        assert_eq!(node_base64("aGFs=bG8"), b"hal");
    }

    #[test]
    fn armor_weg() {
        assert_eq!(strip_armor("-----BEGIN MACHINE FILE-----\nYWJj\nZA==\n-----END MACHINE FILE-----\n"), "YWJjZA==");
        assert_eq!(strip_armor("-----BEGIN x-----abc"), "-----BEGINx-----abc");
    }
}

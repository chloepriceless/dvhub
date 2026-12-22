//! Token-Zwischenspeicher der Anbieter-Abrufe (Node `services/tariff-provider/token-cache.js` @84694cce).
//!
//! Datei im Datenverzeichnis (0600), gebunden an E-Mail (gekürzter SHA-256) und Passwort (PBKDF2-HMAC-SHA256,
//! 200 000 Runden, 32 Byte, eigenes Salz). Atomar geschrieben (Temp-Datei 0600 + rename), weil LUOX und LichtBlick
//! den Refresh-Token bei jeder Erneuerung rotieren.

use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::Path;

pub const PBKDF2_ROUNDS: u32 = 200_000;

/// `emailKey(email)`: SHA-256 der kleingeschriebenen E-Mail, 16 Hex-Zeichen.
pub fn email_key(email: &str) -> String {
    let h = Sha256::digest(email.to_lowercase().as_bytes());
    hex::encode(h)[..16].to_string()
}

/// PBKDF2-HMAC-SHA256 (RFC 8018) mit 32 Byte Ausgabe (ein Block).
pub fn pbkdf2_sha256_32(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    let Ok(mac) = Hmac::<Sha256>::new_from_slice(password) else { return [0; 32] };
    let mut m = mac.clone();
    m.update(salt);
    m.update(&1u32.to_be_bytes());
    let mut u: [u8; 32] = m.finalize().into_bytes().into();
    let mut out = u;
    for _ in 1..rounds {
        let mut m = mac.clone();
        m.update(&u);
        u = m.finalize().into_bytes().into();
        for (o, x) in out.iter_mut().zip(u.iter()) {
            *o ^= x;
        }
    }
    out
}

/// `passwordHash(password, saltHex)` (Hex); ein ungültiges Salz zählt wie Node (`Buffer.from(hex)` bricht am ersten
/// Nicht-Hex-Paar ab).
pub fn password_hash(password: &str, salt_hex: &str) -> String {
    hex::encode(pbkdf2_sha256_32(password.as_bytes(), &hex_prefix(salt_hex), PBKDF2_ROUNDS))
}

/// `Buffer.from(s, 'hex')`: liest Paare bis zum ersten ungültigen.
pub fn hex_prefix(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        match u8::from_str_radix(std::str::from_utf8(&b[i..i + 2]).unwrap_or("zz"), 16) {
            Ok(x) => out.push(x),
            Err(_) => break,
        }
        i += 2;
    }
    out
}

/// `readCache(file)`.
pub fn read_cache(file: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    if getrandom::fill(&mut b).is_err() {
        // Ohne Zufall: Zeit als Ersatz (nur Name der Temp-Datei)
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        return format!("{:0width$x}", t & 0xffff_ffff, width = n * 2);
    }
    hex::encode(b)
}

/// `writeCache(file, payload)`: Ordner 0700, Temp-Datei 0600 (`wx`), dann rename.
pub fn write_cache(file: &Path, payload: &Value) -> std::io::Result<()> {
    dvhub_core::disk::blocking(|| {
        if let Some(dir) = file.parent() {
            let mut b = std::fs::DirBuilder::new();
            b.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            b.create(dir)?;
        }
        let tmp = std::path::PathBuf::from(format!("{}.{}.tmp", file.display(), random_hex(4)));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(&tmp)?;
        if let Err(e) = f.write_all(crate::js::stringify(payload).as_bytes()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        drop(f);
        std::fs::rename(&tmp, file)
    })
}

/// `loadBoundCache(file, email, password)`: nur, wenn E-Mail und Passwort passen.
pub async fn load_bound_cache(file: &Path, email: &str, password: &str) -> Option<Value> {
    let raw = read_cache(file)?;
    if !crate::js::truthy(Some(&raw)) || raw.get("emailKey").and_then(Value::as_str) != Some(email_key(email).as_str()) {
        return None;
    }
    let salt = raw.get("salt").and_then(Value::as_str)?.to_string();
    let pw = raw.get("pwHash").and_then(Value::as_str)?.to_string();
    let password = password.to_string();
    let hash = tokio::task::spawn_blocking(move || password_hash(&password, &salt)).await.ok()?;
    let a = hex_prefix(&hash);
    let b = hex_prefix(&pw);
    (a.len() == b.len() && constant_eq(&a, &b)).then_some(raw)
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `bindingFor(email, password, cached)`: `{emailKey, salt, pwHash}`; eine vorhandene Bindung wird übernommen.
pub async fn binding_for(email: &str, password: &str, cached: Option<&Value>) -> Value {
    let salt = cached
        .and_then(|c| c.get("salt"))
        .filter(|s| crate::js::truthy(Some(s)))
        .map_or_else(|| random_hex(16), |s| crate::js::to_js_string(Some(s)));
    let pw_hash = match cached.and_then(|c| c.get("pwHash")).filter(|s| crate::js::truthy(Some(s))) {
        Some(h) => crate::js::to_js_string(Some(h)),
        None => {
            let (p, s) = (password.to_string(), salt.clone());
            tokio::task::spawn_blocking(move || password_hash(&p, &s)).await.unwrap_or_default()
        }
    };
    json!({ "emailKey": email_key(email), "salt": salt, "pwHash": pw_hash })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_rfc7914_vektor() {
        // RFC 7914 §11: PBKDF2-HMAC-SHA256("passwd", "salt", 1, 64) – die ersten 32 Byte
        let k = pbkdf2_sha256_32(b"passwd", b"salt", 1);
        assert_eq!(hex::encode(k), "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc");
        // RFC 7914: ("Password", "NaCl", 80000) – erste 32 Byte
        let k = pbkdf2_sha256_32(b"Password", b"NaCl", 80_000);
        assert_eq!(hex::encode(k), "4ddcd8f60b98be21830cee5ef22701f9641a4418d04c0414aeff08876b34ab56");
    }

    #[test]
    fn email_schluessel() {
        assert_eq!(email_key("A@B.de"), email_key("a@b.de"));
        assert_eq!(email_key("a@b.de").len(), 16);
    }
}

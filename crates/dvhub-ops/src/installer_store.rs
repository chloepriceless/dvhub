//! Dauerhafter Speicher und Sitzungen des Installateur-Portals (Node `services/installer-portal.js` @84694cce:
//! `load`/`save`, `register`, `confirm`, `revoke`, `list`, `issueChallenge`, `verifyLogin`, Sitzungs-Token).
//!
//! * **Datei** `${DATA_DIR}/installer-portal.json`, Format wie Node (`{ "installers": [...] }`, 2 Leerzeichen
//!   eingerückt, Felder `id name company certPem fingerprint cn keyType notBefore notAfter status pairingCode
//!   pairingIssuedAt createdAt confirmedAt revokedAt lastSeenAt sessionGen`). Ein Bestand aus 1.0.x wird gelesen und
//!   unbekannte Felder bleiben beim Schreiben erhalten (Rückweg). Geschrieben wird atomar (`.tmp` + Umbenennen) mit
//!   Rechten 0600 (Node setzt hier keine; strenger ist erlaubt).
//! * **Signierschlüssel** der Sitzungen `${DATA_DIR}/installer-portal-secret` (64 Hex-Zeichen, 0600), einmal erzeugt,
//!   übersteht den Neustart; nur im Speicher, wenn das Verzeichnis nicht beschreibbar ist.
//! * **Sitzungs-Token** `base64url(payload).base64url(HMAC-SHA256)`, Nutzlast `{iid, fp, exp, g}`; Prüfung in
//!   konstanter Zeit, danach gegen den Speicher (Widerruf zählt `sessionGen` hoch, Zertifikatsablauf, Status).
//!
//! Fehler sind die Node-Codes (`installer_not_found` …), Zuordnung zum HTTP-Status in [`status_of`].

use crate::installer_portal::{ParsedCert, SIGNATURE_CONTEXT};
use crate::jsdate::{date_parse, iso};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use dvhub_config::js::{stringify_pretty, to_js_string, trim, truthy, utf16_prefix};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::path::{Path, PathBuf};

/// Node `PENDING_TTL_MS`: offene Kopplungsanfragen verfallen nach 30 min.
pub const PENDING_TTL_MS: i64 = 30 * 60_000;
/// Node `MAX_PENDING`.
pub const MAX_PENDING: usize = 5;
/// Node `MAX_ACTIVE`.
pub const MAX_ACTIVE: usize = 20;
/// Node `SESSION_TTL_MS_DEFAULT`.
pub const SESSION_TTL_MS_DEFAULT: i64 = 60 * 60_000;
/// Node `SECRET_FILE_NAME`.
pub const SECRET_FILE_NAME: &str = "installer-portal-secret";
/// Node `STORE`-Dateiname.
pub const STORE_FILE_NAME: &str = "installer-portal.json";

/// Node `INSTALLER_ERR_STATUS`; unbekannte Codes → 500.
pub fn status_of(code: &str) -> u16 {
    match code {
        "name_required" | "invalid_certificate" | "certificate_expired" | "certificate_not_yet_valid" | "unsupported_key" => 400,
        "installer_limit_reached" | "installer_not_pending" => 409,
        "installer_pending_limit" => 429,
        "pairing_code_expired" => 410,
        "installer_not_found" => 404,
        "pairing_code_invalid" | "installer_not_active" => 403,
        "challenge_unknown" | "challenge_mismatch" | "signature_invalid" => 401,
        _ => 500,
    }
}

/// Node `INSTALLER_ID_RE` (`/^[a-f0-9]{8,32}$/`).
pub fn is_installer_id(s: &str) -> bool {
    (8..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn store_path(dir: &Path) -> PathBuf {
    dir.join(STORE_FILE_NAME)
}

/// Node `load()`: fehlt die Datei oder ist sie kaputt, ist der Speicher leer.
pub fn load(dir: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(store_path(dir)) else { return Vec::new() };
    match dvhub_config::load::parse_json_text(&text) {
        Ok(v) => v.get("installers").and_then(Value::as_array).cloned().unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

pub(crate) fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    dvhub_core::disk::blocking(|| {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        f.write_all(text.as_bytes())
    })
}

/// Node ist einfädig: Laden, Ändern und Speichern kann dort nie von einem zweiten Aufruf unterbrochen werden. Rust
/// läuft mit mehreren Arbeitern, darum läuft jede Änderung des Speichers unter dieser Sperre (sonst machte ein
/// `touch` mit altem Stand einen Widerruf oder eine Freigabe rückgängig).
static STORE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn guard() -> std::sync::MutexGuard<'static, ()> {
    dvhub_core::disk::lock(&STORE_LOCK)
}

/// Node `save(store)`: atomar über eine eigene Zwischendatei je Aufruf (nie eine geteilte `.tmp`).
pub fn save(dir: &Path, installers: &[Value]) -> Result<(), String> {
    dvhub_core::disk::blocking(|| {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let p = store_path(dir);
        let tmp =
            PathBuf::from(format!("{}.{}.{}.tmp", p.display(), std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let text = stringify_pretty(&json!({ "installers": installers }));
        let r = write_private(&tmp, &text).and_then(|()| {
            // Eine schon vorhandene Datei behält ihre Rechte beim Überschreiben nicht zwingend: nachziehen.
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            std::fs::rename(&tmp, &p)
        });
        r.map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            io_code(&e)
        })
    })
}

/// Node `String(e.message).split(':')[0]` bei Dateifehlern: der Fehlername (`ENOSPC` …), sonst `internal_error`.
pub(crate) fn io_code(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(28) => "ENOSPC",
        Some(13) => "EACCES",
        Some(30) => "EROFS",
        Some(1) => "EPERM",
        Some(5) => "EIO",
        Some(122) => "EDQUOT",
        Some(2) => "ENOENT",
        _ => "internal_error",
    }
    .to_string()
}

fn text<'a>(i: &'a Value, k: &str) -> Option<&'a str> {
    i.get(k).and_then(Value::as_str)
}
fn or_empty(i: &Value, k: &str) -> Value {
    json!(text(i, k).unwrap_or(""))
}
fn or_null(i: &Value, k: &str) -> Value {
    match text(i, k) {
        Some(s) if !s.is_empty() => json!(s),
        _ => Value::Null,
    }
}

/// Node `publicView(inst)`.
pub fn public_view(i: &Value) -> Value {
    json!({
        "id": i.get("id").cloned().unwrap_or(Value::Null),
        "name": i.get("name").cloned().unwrap_or(Value::Null),
        "company": or_empty(i, "company"),
        "cn": or_empty(i, "cn"),
        "fingerprint": i.get("fingerprint").cloned().unwrap_or(Value::Null),
        "keyType": or_empty(i, "keyType"),
        "status": i.get("status").cloned().unwrap_or(Value::Null),
        "createdAt": i.get("createdAt").cloned().unwrap_or(Value::Null),
        "confirmedAt": or_null(i, "confirmedAt"),
        "revokedAt": or_null(i, "revokedAt"),
        "lastSeenAt": or_null(i, "lastSeenAt"),
        "certExpiresAt": or_null(i, "notAfter"),
    })
}

/// Node `isPendingExpired(inst, t)`.
pub fn is_pending_expired(i: &Value, t: i64) -> bool {
    if text(i, "status") != Some("pending") {
        return false;
    }
    let src =
        text(i, "pairingIssuedAt").filter(|s| !s.is_empty()).or_else(|| text(i, "createdAt").filter(|s| !s.is_empty())).unwrap_or("0");
    match date_parse(src) {
        Some(issued) => t - issued > PENDING_TTL_MS,
        None => true,
    }
}

fn prune_expired_pending(list: &mut Vec<Value>, t: i64) {
    list.retain(|i| !is_pending_expired(i, t));
}

/// Node `get(installerId)`.
pub fn get(dir: &Path, installer_id: &str) -> Option<Value> {
    if !is_installer_id(installer_id) {
        return None;
    }
    load(dir).into_iter().find(|i| text(i, "id") == Some(installer_id))
}

/// Node `list()`: ohne abgelaufene wartende Einträge.
pub fn list(dir: &Path, t: i64) -> Vec<Value> {
    load(dir).iter().filter(|i| !is_pending_expired(i, t)).map(public_view).collect()
}

fn count(list: &[Value], status: &str) -> usize {
    list.iter().filter(|i| text(i, "status") == Some(status)).count()
}

/// Node `register({ name, company, certPem })` nach dem Parsen des Zertifikats. Ergebnis:
/// `(Sicht, Kopplungscode oder None, schon registriert)`.
#[allow(clippy::too_many_arguments)]
pub fn register(
    dir: &Path,
    t: i64,
    cert: &ParsedCert,
    name: &Value,
    company: &Value,
    cert_pem: &Value,
    new_id: &str,
    new_code: &str,
) -> Result<(Value, Option<String>, bool), String> {
    let _g = guard();
    let mut store = load(dir);
    prune_expired_pending(&mut store, t);
    let js = |v: &Value, n: usize| utf16_prefix(trim(&if truthy(Some(v)) { to_js_string(Some(v)) } else { String::new() }), n);
    let clean_name = js(name, 80);
    if clean_name.is_empty() {
        return Err("name_required".into());
    }
    let clean_company = js(company, 120);
    let pem_s = to_js_string(Some(cert_pem));
    let now_iso = iso(t);
    if let Some(pos) = store.iter().position(|i| text(i, "fingerprint") == Some(cert.fingerprint.as_str())) {
        let status = text(&store[pos], "status").unwrap_or("").to_string();
        let others_pending = count(&store, "pending");
        let Some(e) = store[pos].as_object_mut() else { return Err("internal_error".into()) };
        // Das Zertifikat ist öffentlich — wer es kennt, darf einen AKTIVEN Eintrag nicht umbenennen.
        if status != "active" {
            e.insert("name".into(), json!(clean_name));
            if !clean_company.is_empty() {
                e.insert("company".into(), json!(clean_company));
            }
        }
        e.insert("certPem".into(), cert_pem.clone());
        e.insert("notAfter".into(), json!(iso(cert.not_after_ms)));
        e.insert("keyType".into(), json!(cert.key_type));
        let mut status = status;
        // Ein widerrufener Installateur darf erneut fragen: er geht zurück auf `pending`.
        if status == "revoked" {
            if others_pending >= MAX_PENDING {
                return Err("installer_pending_limit".into());
            }
            status = "pending".into();
            e.insert("status".into(), json!("pending"));
        }
        let pending = status == "pending";
        e.insert("pairingCode".into(), if pending { json!(new_code) } else { Value::Null });
        if pending {
            e.insert("pairingIssuedAt".into(), json!(now_iso));
        }
        let view = public_view(&store[pos]);
        save(dir, &store)?;
        return Ok((view, pending.then(|| new_code.to_string()), true));
    }
    if count(&store, "active") >= MAX_ACTIVE {
        return Err("installer_limit_reached".into());
    }
    if count(&store, "pending") >= MAX_PENDING {
        return Err("installer_pending_limit".into());
    }
    let inst = json!({
        "id": new_id,
        "name": clean_name,
        "company": clean_company,
        "certPem": pem_s,
        "fingerprint": cert.fingerprint,
        "cn": cert.cn,
        "keyType": cert.key_type,
        "notBefore": iso(cert.not_before_ms),
        "notAfter": iso(cert.not_after_ms),
        "status": "pending",
        "pairingCode": new_code,
        "pairingIssuedAt": now_iso,
        "createdAt": now_iso,
        "confirmedAt": Value::Null,
        "revokedAt": Value::Null,
        "lastSeenAt": Value::Null,
    });
    let view = public_view(&inst);
    store.push(inst);
    save(dir, &store)?;
    Ok((view, Some(new_code.to_string()), false))
}

/// Gleichheit in konstanter Zeit (Node `timingSafeEqual` nach Längenvergleich).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Node `confirm({ installerId, pairingCode })` → `(Sicht, schon aktiv)`.
pub fn confirm(dir: &Path, t: i64, installer_id: &Value, pairing_code: &Value) -> Result<(Value, bool), String> {
    let _g = guard();
    let mut store = load(dir);
    let id = if truthy(Some(installer_id)) { to_js_string(Some(installer_id)) } else { String::new() };
    let Some(pos) = store.iter().position(|i| text(i, "id") == Some(id.as_str())) else { return Err("installer_not_found".into()) };
    match text(&store[pos], "status") {
        Some("active") => return Ok((public_view(&store[pos]), true)),
        Some("pending") => {}
        _ => return Err("installer_not_pending".into()),
    }
    if is_pending_expired(&store[pos], t) {
        return Err("pairing_code_expired".into());
    }
    let code = pairing_code.as_str().unwrap_or("");
    let stored = text(&store[pos], "pairingCode").unwrap_or("");
    if !crate::installer_portal_client::is_pairing_code(code) || !ct_eq(code.as_bytes(), stored.as_bytes()) {
        return Err("pairing_code_invalid".into());
    }
    if let Some(e) = store[pos].as_object_mut() {
        e.insert("status".into(), json!("active"));
        e.insert("confirmedAt".into(), json!(iso(t)));
        e.insert("pairingCode".into(), Value::Null);
    }
    save(dir, &store)?;
    Ok((public_view(&store[pos]), false))
}

/// Node `revoke({ installerId })`: Widerruf zählt `sessionGen` hoch, alle alten Sitzungen sind damit tot.
pub fn revoke(dir: &Path, t: i64, installer_id: &Value) -> Result<Value, String> {
    let _g = guard();
    let mut store = load(dir);
    let id = if truthy(Some(installer_id)) { to_js_string(Some(installer_id)) } else { String::new() };
    let Some(pos) = store.iter().position(|i| text(i, "id") == Some(id.as_str())) else { return Err("installer_not_found".into()) };
    let gen_ = store[pos].get("sessionGen").and_then(Value::as_i64).unwrap_or(0);
    if let Some(e) = store[pos].as_object_mut() {
        e.insert("status".into(), json!("revoked"));
        e.insert("revokedAt".into(), json!(iso(t)));
        e.insert("sessionGen".into(), json!(gen_ + 1));
        e.insert("pairingCode".into(), Value::Null);
    }
    save(dir, &store)?;
    Ok(public_view(&store[pos]))
}

/// Node `certExpired(inst)`.
pub fn cert_expired(i: &Value, t: i64) -> bool {
    match text(i, "notAfter").and_then(date_parse) {
        Some(na) => na <= t,
        None => true,
    }
}

/// Node `touchSession(installerId)` / `lastSeenAt` beim Login: best effort.
pub fn touch(dir: &Path, t: i64, installer_id: &str) {
    let _g = guard();
    let mut store = load(dir);
    if let Some(e) = store.iter_mut().find(|i| text(i, "id") == Some(installer_id)).and_then(Value::as_object_mut) {
        e.insert("lastSeenAt".into(), json!(iso(t)));
        let _ = save(dir, &store);
    }
}

/// Node `sessionTtlMs()`: 60 min vorgabe, sonst auf 5 min bis 24 h begrenzt.
pub fn session_ttl_ms(raw: Option<&Value>) -> i64 {
    let n = dvhub_config::js::to_number(raw);
    if !n.is_finite() || n <= 0.0 {
        return SESSION_TTL_MS_DEFAULT;
    }
    let min = (n + 0.5).floor().clamp(5.0, 24.0 * 60.0);
    (min as i64) * 60_000
}

/// Node `signingKey()`: gespeicherter Schlüssel, sonst neu erzeugt und (best effort) mit 0600 abgelegt.
pub fn signing_key(dir: &Path, cache: &mut Option<Vec<u8>>, random: impl FnOnce() -> Vec<u8>) -> Vec<u8> {
    if let Some(k) = cache {
        return k.clone();
    }
    let p = dir.join(SECRET_FILE_NAME);
    if let Ok(t) = std::fs::read_to_string(&p) {
        let hex_s = trim(&t);
        if hex_s.len() == 64
            && hex_s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && let Ok(k) = hex::decode(hex_s)
        {
            *cache = Some(k.clone());
            return k;
        }
    }
    let fresh = random();
    // Schreibfehler (nur lesbares Verzeichnis): der Schlüssel bleibt im Speicher, Sitzungen sterben mit dem Neustart.
    let _ = write_private(&p, &hex::encode(&fresh));
    *cache = Some(fresh.clone());
    fresh
}

fn mac_b64(key: &[u8], body: &str) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("HMAC nimmt jede Schlüssellänge");
    m.update(body.as_bytes());
    B64URL.encode(m.finalize().into_bytes())
}

/// Node `signSessionToken`.
pub fn sign_session_token(key: &[u8], installer_id: &str, fingerprint: &str, ttl_ms: i64, now: i64, gen_: i64) -> String {
    let fp: String = fingerprint.chars().take(16).collect();
    let payload = format!("{{\"iid\":\"{installer_id}\",\"fp\":\"{fp}\",\"exp\":{},\"g\":{gen_}}}", now + ttl_ms);
    let body = B64URL.encode(payload.as_bytes());
    let mac = mac_b64(key, &body);
    format!("{body}.{mac}")
}

/// Node `verifySessionToken`: `(installerId, gen)` oder `None`; HMAC in konstanter Zeit verglichen.
pub fn verify_session_token(key: &[u8], token: &str, now: i64) -> Option<(String, i64)> {
    let dot = token.rfind('.')?;
    if dot == 0 || dot == token.len() - 1 {
        return None;
    }
    let (body, mac) = (&token[..dot], &token[dot + 1..]);
    if !ct_eq(mac.as_bytes(), mac_b64(key, body).as_bytes()) {
        return None;
    }
    let raw = B64URL.decode(body.as_bytes()).ok()?;
    let payload: Value = serde_json::from_slice(&raw).ok()?;
    let iid = payload.get("iid")?.as_str()?;
    if !is_installer_id(iid) {
        return None;
    }
    let exp = payload.get("exp").and_then(Value::as_f64).filter(|e| e.is_finite())?;
    if exp <= now as f64 {
        return None;
    }
    let g = payload.get("g").and_then(Value::as_i64).unwrap_or(0);
    Some((iid.to_string(), g))
}

/// Node `verifySession(token)` nach dem HMAC: Eintrag aktiv, Zertifikat gültig, `sessionGen` passt.
pub fn session_installer(dir: &Path, key: &[u8], token: &str, now: i64) -> Option<Value> {
    let (iid, gen_) = verify_session_token(key, token, now)?;
    let inst = get(dir, &iid)?;
    if text(&inst, "status") != Some("active") || cert_expired(&inst, now) {
        return None;
    }
    if gen_ != inst.get("sessionGen").and_then(Value::as_i64).unwrap_or(0) {
        return None; // vor einem Widerruf ausgestellt
    }
    Some(inst)
}

/// Die Bytes, die der Installateur signieren muss (Node `buildSignaturePayload`).
pub fn signature_payload(appliance_id: &str, installer_id: &str, challenge: &str) -> String {
    format!("{SIGNATURE_CONTEXT}\n{appliance_id}\n{installer_id}\n{challenge}")
}

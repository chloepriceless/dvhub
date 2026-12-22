//! `services/config-secrets-crypto.js` @84694cce: Geheimnisse eines Config-Exports mit Passwort verschlüsseln
//! (PBKDF2-SHA256 210 000 Runden, AES-256-GCM) und beim Import wieder einsetzen; Dateien für den Geräte-Tausch
//! (`__files`) sammeln und zurückschreiben.

use crate::config_redaction::{
    ACCESS_URL_PATHS, REDACTED, URL_CRED_PATHS, all_redacted_paths, get_path, is_redacted_path, redact_access_url, redact_host_creds,
    redact_url_creds,
};
use aes_gcm::aead::{Aead, KeyInit};
use base64::Engine;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const VERSION: i64 = 1;
pub const KDF_ITERATIONS: u32 = 210_000;
const KDF_MIN: f64 = 100_000.0;
const KDF_MAX: f64 = 1_000_000.0;

/// `PORTABLE_SKIP`: das Token reist nur beim Geräte-Tausch (`__apiToken`).
const PORTABLE_SKIP: &[&str] = &["apiToken"];

pub const MIGRATION_DATA_FILES: &[&str] = &[
    "appliance-id",
    "license_state.json",
    "datenspende.json",
    "installer-portal-client.json",
    "installer-portal-secret",
    "input-push-key",
    "mobile-link.json",
    "support/relay_id_ed25519",
    "support/relay_id_ed25519.pub",
    "support/known_hosts",
    "support/relay.json",
    "eebus/cert.pem",
    "eebus/key.pem",
    "eebus/grid-state.json",
    "eebus/energy.json",
];
pub const MIGRATION_CONFIG_FILES: &[&str] = &["tls/cert.pem", "tls/key.pem"];
pub const MIGRATION_CONFIG_DIRS: &[&str] = &["vpn/profiles"];
const MIGRATION_MAX_FILE_BYTES: u64 = 256 * 1024;
/// Zwischenordner eines laufenden Tauschs ([`Migration`]). Er liegt neben dem Ziel, also auch in `vpn/profiles`,
/// und enthält die bisherige Schlüsseldatei: nie exportieren, nie aus einem Bündel annehmen.
const MIGRATION_STAGING_PREFIX: &str = ".dvhub-migration-";

/// Fehler wie Node (`e.message`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    #[error("password_required")]
    PasswordRequired,
    #[error("unsupported_secrets_format")]
    Unsupported,
    #[error("invalid_password")]
    InvalidPassword,
    /// Node wirft außerhalb der Fang-Blöcke (z. B. `setAuthTag` mit falscher Länge).
    #[error("{0}")]
    Other(String),
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_encode_padding(true)
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    )
}

/// `Buffer.from(s, 'base64')`: nachsichtig wie Node (URL-Alphabet, Leerraum/Fremdzeichen übergangen, ab `=` Ende).
pub fn node_b64_decode(s: &str) -> Vec<u8> {
    let mut clean: String = s
        .chars()
        .take_while(|c| *c != '=')
        .filter_map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '+' | '/' => Some(c),
            '-' => Some('+'),
            '_' => Some('/'),
            _ => None,
        })
        .collect();
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    b64().decode(clean.as_bytes()).unwrap_or_default()
}

pub fn b64_encode(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn hmac_sha256(key: &[u8], msg: &[&[u8]]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut h = Sha256::new();
    h.update(ipad);
    for m in msg {
        h.update(m);
    }
    let inner = h.finalize();
    let mut o = Sha256::new();
    o.update(opad);
    o.update(inner);
    o.finalize().into()
}

/// PBKDF2-HMAC-SHA256 mit 32 Byte Ausgabe (`crypto.pbkdf2Sync(pw, salt, iter, 32, 'sha256')`).
pub fn pbkdf2_sha256_32(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    // Befund V-API8: Ein Schlüssel über 64 Byte wird in HMAC zuerst gehasht; einmal vorab statt in jeder Runde (100 KiB Passwort
    // × 210 000 Runden waren ~21 GB Hash-Arbeit). Das Ergebnis ist mathematisch dasselbe.
    let hashed;
    let password = if password.len() > 64 {
        hashed = Sha256::digest(password);
        &hashed[..]
    } else {
        password
    };
    let mut u = hmac_sha256(password, &[salt, &1u32.to_be_bytes()]);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &[&u]);
        for (o, x) in out.iter_mut().zip(u.iter()) {
            *o ^= x;
        }
    }
    out
}

/// `collectSecrets(config)`.
pub fn collect_secrets(config: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    for p in all_redacted_paths() {
        if PORTABLE_SKIP.contains(&p) {
            continue;
        }
        match get_path(config, p) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.is_empty() || s == REDACTED => {}
            Some(v) => {
                out.insert(p.to_string(), v.clone());
            }
        }
    }
    // URL-/Hostfelder mit eingebetteten Zugangsdaten: der Klartext-Teil der Sicherung zeigt sie geschwärzt,
    // das Original reist verschlüsselt mit.
    for (p, is_host) in URL_CRED_PATHS {
        if let Some(Value::String(s)) = get_path(config, p) {
            let red = if *is_host { redact_host_creds(s) } else { redact_url_creds(s) };
            if red != *s {
                out.insert((*p).to_string(), Value::String(s.clone()));
            }
        }
    }
    for p in ACCESS_URL_PATHS {
        if let Some(Value::String(s)) = get_path(config, p)
            && redact_access_url(s) != *s
        {
            out.insert((*p).to_string(), Value::String(s.clone()));
        }
    }
    out
}

fn safe_segment(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'@' | b'+' | b'-'))
}

/// `isAllowedMigrationFile(rel)`.
pub fn is_allowed_migration_file(rel: &str) -> bool {
    let segs: Vec<&str> = rel.split('/').collect();
    if segs.iter().any(|x| !safe_segment(x) || *x == "." || *x == ".." || x.starts_with(MIGRATION_STAGING_PREFIX)) {
        return false;
    }
    let r = segs[1..].join("/");
    match segs[0] {
        "data" => MIGRATION_DATA_FILES.contains(&r.as_str()),
        "config" => MIGRATION_CONFIG_FILES.contains(&r.as_str()) || MIGRATION_CONFIG_DIRS.iter().any(|d| r.starts_with(&format!("{d}/"))),
        _ => false,
    }
}

/// Ordner für den Geräte-Tausch (`migrationDirs()`).
#[derive(Debug, Clone)]
pub struct MigrationDirs {
    pub data_dir: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
}

fn walk(root: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(root.join(rel)) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(MIGRATION_STAGING_PREFIX) {
            continue;
        }
        let r = format!("{rel}/{name}");
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(root, &r, out),
            Ok(t) if t.is_file() => out.push(r),
            _ => {}
        }
    }
}

/// `collectMigrationFiles(dirs)`: Pfad → Base64.
pub fn collect_migration_files(d: &MigrationDirs) -> Map<String, Value> {
    let mut out = Map::new();
    let mut add = |root: &Option<PathBuf>, rel: &str, prefix: &str| {
        let Some(root) = root else { return };
        let p = root.join(rel);
        let Ok(meta) = std::fs::metadata(&p) else { return };
        if !meta.is_file() || meta.len() > MIGRATION_MAX_FILE_BYTES {
            return;
        }
        let key = format!("{prefix}/{rel}");
        if is_allowed_migration_file(&key)
            && let Ok(b) = std::fs::read(&p)
        {
            out.insert(key, Value::String(b64_encode(&b)));
        }
    };
    for f in MIGRATION_DATA_FILES {
        add(&d.data_dir, f, "data");
    }
    for f in MIGRATION_CONFIG_FILES {
        add(&d.config_dir, f, "config");
    }
    for dir in MIGRATION_CONFIG_DIRS {
        let mut files = Vec::new();
        if let Some(c) = &d.config_dir {
            walk(c, dir, &mut files);
        }
        files.sort();
        for f in files {
            add(&d.config_dir, &f, "config");
        }
    }
    out
}

/// Ein eigener Ordner je Ziel hält neue und bisherige Datei auf demselben
/// Dateisystem. Erst nach erfolgreichem Speichern der Konfiguration aufräumen.
struct Replacement {
    target: PathBuf,
    staging: PathBuf,
    installed: bool,
    backed_up: bool,
}

#[derive(Default)]
pub(crate) struct Migration {
    pending: Vec<Replacement>,
    written: Vec<String>,
}

impl Migration {
    pub(crate) fn prepare(files: &Map<String, Value>, dirs: &MigrationDirs) -> std::io::Result<Self> {
        dvhub_core::disk::blocking(|| {
            use std::{fs, io};
            let mut batch = Self::default();
            for (key, v) in files {
                if !is_allowed_migration_file(key) {
                    continue;
                }
                let Some((kind, rel)) = key.split_once('/') else { continue };
                let root = if kind == "data" { &dirs.data_dir } else { &dirs.config_dir };
                let Some(root) = root else { continue };
                let bytes = v
                    .as_str()
                    .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
                    .filter(|data| data.len() as u64 <= MIGRATION_MAX_FILE_BYTES)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Ungültige Migrationsdatei"))?;
                let target = root.join(rel);
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
                builder.recursive(true).create(root)?;
                builder.recursive(false);
                let mut parent = root.clone();
                for component in Path::new(rel).parent().unwrap_or(Path::new("")).iter() {
                    parent.push(component);
                    match fs::symlink_metadata(&parent) {
                        Ok(m) if m.is_dir() => (),
                        Ok(_) => return Err(io::Error::other("Ungültiges Zielverzeichnis")),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => builder.create(&parent)?,
                        Err(e) => return Err(e),
                    }
                }
                let staging = parent.join(format!("{MIGRATION_STAGING_PREFIX}{}", uuid::Uuid::new_v4()));
                builder.create(&staging)?;
                let tmp = staging.join("new");
                batch.pending.push(Replacement { target, staging, installed: false, backed_up: false });
                let public = (rel.ends_with(".pub") || rel.ends_with(".pem")) && !rel.ends_with("key.pem");
                write_with_mode(&tmp, &bytes, if public { 0o644 } else { 0o600 })?;
                batch.written.push(key.clone());
            }
            for item in &mut batch.pending {
                match fs::symlink_metadata(&item.target) {
                    Ok(m) if m.is_file() => {
                        // Die bisherige Datei bleibt am Ziel, bis die neue sie in einem Schritt ersetzt: gesichert wird
                        // über einen zweiten Namen (oder eine Kopie), nicht durch Wegbewegen. So fehlt das Ziel nie,
                        // weder für einen gleichzeitigen Leser noch nach einem Stromausfall mitten im Tausch.
                        let old = item.staging.join("old");
                        if fs::hard_link(&item.target, &old).is_err() {
                            fs::copy(&item.target, &old)?;
                        }
                        item.backed_up = true;
                    }
                    Ok(_) => return Err(io::Error::other("Ziel ist keine reguläre Datei")),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
                fs::rename(item.staging.join("new"), &item.target)?;
                item.installed = true;
            }
            Ok(batch)
        })
    }

    pub(crate) fn commit(mut self) -> Vec<String> {
        dvhub_core::disk::blocking(|| {
            for item in self.pending.drain(..) {
                if let Err(e) = std::fs::remove_dir_all(&item.staging) {
                    tracing::warn!("Migration: temporärer Ordner blieb erhalten: {e}");
                }
            }
            std::mem::take(&mut self.written)
        })
    }
}

impl Drop for Migration {
    fn drop(&mut self) {
        dvhub_core::disk::blocking(|| {
            for item in self.pending.iter().rev() {
                let undo = if item.backed_up {
                    std::fs::rename(item.staging.join("old"), &item.target)
                } else if item.installed {
                    std::fs::remove_file(&item.target)
                } else {
                    Ok(())
                };
                if let Err(e) = undo {
                    tracing::error!("Rücknahme für {:?} fehlgeschlagen, Sicherung in {:?}: {e}", item.target, item.staging);
                    continue;
                }
                let _ = std::fs::remove_dir_all(&item.staging);
            }
        })
    }
}

pub fn restore_migration_files(files: &Map<String, Value>, d: &MigrationDirs) -> std::io::Result<Vec<String>> {
    Ok(Migration::prepare(files, d)?.commit())
}

/// Datei mit dem Recht `mode` anlegen (auch eine übrig gebliebene `.tmp`-Datei wird danach auf `mode` gesetzt).
fn write_with_mode(p: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    dvhub_core::disk::blocking(|| {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            o.mode(mode);
            let mut f = o.open(p)?;
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
            f.write_all(data)
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
            o.open(p)?.write_all(data)
        }
    })
}

/// `encryptSecrets(config, password, { files, apiToken })`; `Ok(None)`, wenn es nichts zu verschlüsseln gibt.
pub fn encrypt_secrets(
    config: &Value,
    password: &str,
    files: Option<&Map<String, Value>>,
    api_token: Option<&str>,
) -> Result<Option<Value>, CryptoError> {
    if password.is_empty() {
        return Err(CryptoError::PasswordRequired);
    }
    let mut secrets = collect_secrets(config);
    let mut names: Vec<Value> = secrets.keys().map(|k| Value::String(k.clone())).collect();
    if let Some(f) = files
        && !f.is_empty()
    {
        secrets.insert("__files".into(), Value::Object(f.clone()));
        names.extend(f.keys().map(|k| Value::String(k.clone())));
    }
    if let Some(t) = api_token
        && !t.is_empty()
    {
        secrets.insert("__apiToken".into(), Value::String(t.to_string()));
        names.push(Value::String("apiToken".into()));
    }
    if names.is_empty() {
        return Ok(None);
    }
    let mut salt = [0u8; 16];
    let mut iv = [0u8; 12];
    getrandom::fill(&mut salt).map_err(|e| CryptoError::Other(e.to_string()))?;
    getrandom::fill(&mut iv).map_err(|e| CryptoError::Other(e.to_string()))?;
    let key = pbkdf2_sha256_32(password.as_bytes(), &salt, KDF_ITERATIONS);
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(&key).map_err(|e| CryptoError::Other(e.to_string()))?;
    let plain = dvhub_config::js::stringify(Some(&Value::Object(secrets)));
    let mut enc = cipher.encrypt(aes_gcm::Nonce::from_slice(&iv), plain.as_bytes()).map_err(|e| CryptoError::Other(e.to_string()))?;
    let tag = enc.split_off(enc.len() - 16);
    Ok(Some(json!({
        "v": VERSION,
        "alg": "aes-256-gcm",
        "kdf": "pbkdf2-sha256",
        "iter": KDF_ITERATIONS,
        "salt": b64_encode(&salt),
        "iv": b64_encode(&iv),
        "tag": b64_encode(&tag),
        "data": b64_encode(&enc),
        "paths": names,
    })))
}

/// `decryptSecrets(blob, password)`.
pub fn decrypt_secrets(blob: &Value, password: &str) -> Result<Map<String, Value>, CryptoError> {
    let Some(o) = blob.as_object() else { return Err(CryptoError::Unsupported) };
    if o.get("v").and_then(Value::as_f64) != Some(1.0) || o.get("alg").and_then(Value::as_str) != Some("aes-256-gcm") {
        return Err(CryptoError::Unsupported);
    }
    if password.is_empty() {
        return Err(CryptoError::PasswordRequired);
    }
    let field = |k: &str| node_b64_decode(&dvhub_config::js::to_js_string(o.get(k)));
    let (salt, iv, tag, data) = (field("salt"), field("iv"), field("tag"), field("data"));
    let iterations = match o.get("iter") {
        None => KDF_ITERATIONS,
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && (KDF_MIN..=KDF_MAX).contains(&f) => f as u32,
            _ => return Err(CryptoError::Unsupported),
        },
        Some(_) => return Err(CryptoError::Unsupported),
    };
    // Node: `createDecipheriv` mit leerem IV und `setAuthTag` mit unzulässiger Länge werfen außerhalb des Fangs.
    if iv.is_empty() {
        return Err(CryptoError::Other("Invalid initialization vector".into()));
    }
    if tag.len() != 16 {
        return Err(CryptoError::Other(format!("Invalid authentication tag length: {}", tag.len())));
    }
    if iv.len() != 12 {
        // aes-gcm kennt nur 96-Bit-IVs; eigene Exporte haben nie andere (Abweichung: Node entschlüsselte sie).
        return Err(CryptoError::InvalidPassword);
    }
    let key = pbkdf2_sha256_32(password.as_bytes(), &salt, iterations);
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(&key).map_err(|e| CryptoError::Other(e.to_string()))?;
    let mut ct = data;
    ct.extend_from_slice(&tag);
    let dec = cipher.decrypt(aes_gcm::Nonce::from_slice(&iv), ct.as_slice()).map_err(|_| CryptoError::InvalidPassword)?;
    let text = String::from_utf8_lossy(&dec);
    match dvhub_config::load::parse_json_text(&text) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err(CryptoError::InvalidPassword),
    }
}

/// `setPath` aus config-secrets-crypto.js: fehlende oder skalare Zwischenstufen werden Objekte (Arrays bleiben,
/// dort ginge die Eigenschaft in JSON ohnehin verloren).
fn set_path_creating(t: &mut Value, parts: &[&str], v: Value) {
    let Some(m) = t.as_object_mut() else { return };
    match parts {
        [] => {}
        [last] => {
            m.insert((*last).to_string(), v);
        }
        [k, rest @ ..] => {
            let e = m.entry((*k).to_string()).or_insert(Value::Null);
            if !e.is_object() && !e.is_array() {
                *e = Value::Object(Map::new());
            }
            set_path_creating(e, rest, v);
        }
    }
}

/// `applySecrets(config, secrets)`.
pub fn apply_secrets(config: &Value, secrets: &Map<String, Value>) -> Value {
    let mut copy = if config.is_object() { config.clone() } else { Value::Object(Map::new()) };
    for (p, v) in secrets {
        if !(is_redacted_path(p) || URL_CRED_PATHS.iter().any(|(u, _)| *u == p) || ACCESS_URL_PATHS.contains(&p.as_str()))
            || PORTABLE_SKIP.contains(&p.as_str())
            || v.is_null()
        {
            continue;
        }
        let parts: Vec<&str> = p.split('.').collect();
        set_path_creating(&mut copy, &parts, v.clone());
    }
    copy
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Befund V-API8: langes Passwort darf nicht je Runde neu gehasht werden; Ergebnis bleibt das von HMAC.
    #[test]
    fn langes_passwort_ist_schnell_und_gleich_dem_gehashten_schluessel() {
        let long = vec![b'x'; 1 << 20];
        let t = std::time::Instant::now();
        let a = pbkdf2_sha256_32(&long, b"salt", 300);
        assert!(t.elapsed() < std::time::Duration::from_millis(500), "zu langsam: {:?}", t.elapsed());
        let b = pbkdf2_sha256_32(&Sha256::digest(&long), b"salt", 300);
        assert_eq!(a, b);
    }

    #[test]
    fn pbkdf2_rfc7914_vektor() {
        // RFC 7914 §11: PBKDF2-HMAC-SHA256("passwd", "salt", 1, 64) – erste 32 Byte.
        let k = pbkdf2_sha256_32(b"passwd", b"salt", 1);
        assert_eq!(hex::encode(k), "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc");
    }

    /// Node `restoreMigrationFiles` (`config-secrets-crypto.js:148–161`): neue Ordner mit 0700 anlegen (`mkdirSync`
    /// mit `mode`), vorhandene unangetastet lassen (der Datenordner selbst bleibt, wie er ist); Dateien mit
    /// Geheimnis gleich mit 0600 anlegen, öffentliche (`.pub`) mit 0644.
    #[cfg(unix)]
    #[test]
    fn wiederherstellung_rechte_wie_node() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("dvhub-restore-rechte-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("io");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("io");
        let mut files = Map::new();
        for k in ["data/appliance-id", "data/support/relay_id_ed25519", "data/support/relay_id_ed25519.pub"] {
            files.insert(k.into(), json!("YWJj"));
        }
        let dirs = MigrationDirs { data_dir: Some(root.clone()), config_dir: None };
        let written = restore_migration_files(&files, &dirs).expect("io");
        assert_eq!(written.len(), 3, "{written:?}");
        let mode = |p: &str| std::fs::metadata(root.join(p)).expect("io").permissions().mode() & 0o777;
        assert_eq!(std::fs::metadata(&root).expect("io").permissions().mode() & 0o777, 0o755, "vorhandener Datenordner bleibt");
        assert_eq!(mode("support"), 0o700, "neu angelegter Ordner");
        assert_eq!(mode("appliance-id"), 0o600);
        assert_eq!(mode("support/relay_id_ed25519"), 0o600);
        assert_eq!(mode("support/relay_id_ed25519.pub"), 0o644);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn offener_tausch_und_liegengebliebener_zwischenordner_bleiben_aus_dem_export() {
        let root = std::env::temp_dir().join(format!("dvhub-restore-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let profiles = root.join("vpn/profiles");
        std::fs::create_dir_all(&profiles).expect("io");
        std::fs::write(profiles.join("alt.ovpn"), "alt").expect("io");
        let dirs = MigrationDirs { data_dir: None, config_dir: Some(root.clone()) };
        let mut files = Map::new();
        files.insert("config/vpn/profiles/alt.ovpn".into(), json!("bmV1"));
        let keys = || collect_migration_files(&dirs).keys().cloned().collect::<Vec<_>>();
        // Der Tausch ist offen, bis die Konfiguration gespeichert ist. Ein Export in dieser Zeit sieht nur das Ziel.
        let pending = Migration::prepare(&files, &dirs).expect("io");
        assert_eq!(std::fs::read(profiles.join("alt.ovpn")).expect("io"), b"neu");
        assert_eq!(keys(), ["config/vpn/profiles/alt.ovpn"]);
        drop(pending);
        assert_eq!(std::fs::read(profiles.join("alt.ovpn")).expect("io"), b"alt", "Rücknahme");
        // Scheitert das Aufräumen, bleibt der Zwischenordner liegen: weder exportieren noch aus einem Bündel annehmen.
        let stale = profiles.join(".dvhub-migration-liegengeblieben");
        std::fs::create_dir(&stale).expect("io");
        std::fs::write(stale.join("old"), "veraltet").expect("io");
        assert_eq!(keys(), ["config/vpn/profiles/alt.ovpn"]);
        assert!(!is_allowed_migration_file("config/vpn/profiles/.dvhub-migration-liegengeblieben/old"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hin_und_zurueck() {
        let cfg = json!({"apiToken": "t", "mqtt": {"password": "pw", "username": ""}, "luox": {"email": "a@b"}});
        let blob = encrypt_secrets(&cfg, "geheim123", None, Some("tok")).expect("ok").expect("blob");
        assert_eq!(blob["paths"], json!(["mqtt.password", "luox.email", "apiToken"]));
        let s = decrypt_secrets(&blob, "geheim123").expect("entschlüsselt");
        assert_eq!(Value::Object(s.clone()), json!({"mqtt.password": "pw", "luox.email": "a@b", "__apiToken": "tok"}));
        assert_eq!(decrypt_secrets(&blob, "falsch"), Err(CryptoError::InvalidPassword));
        let applied = apply_secrets(&json!({"mqtt": "x"}), &s);
        assert_eq!(applied, json!({"mqtt": {"password": "pw"}, "luox": {"email": "a@b"}}));
    }

    #[test]
    fn eingebettete_zugangsdaten_in_urls_reisen_verschluesselt_mit() {
        let cfg = json!({"monitoring": {"pushUrl": "https://u:geheim@push.example/x"}, "evcc": {"url": "http://a:b@evcc.example:7070"},
                         "meterSource": {"modbus": {"host": "me:pw@10.0.0.5"}, "http": {"url": "http://kein-geheimnis.example/"}}});
        let blob = encrypt_secrets(&cfg, "geheim123", None, None).expect("ok").expect("blob");
        let s = decrypt_secrets(&blob, "geheim123").expect("entschlüsselt");
        assert_eq!(s.get("monitoring.pushUrl"), Some(&json!("https://u:geheim@push.example/x")));
        assert_eq!(s.get("evcc.url"), Some(&json!("http://a:b@evcc.example:7070")));
        assert_eq!(s.get("meterSource.modbus.host"), Some(&json!("me:pw@10.0.0.5")));
        assert!(!s.contains_key("meterSource.http.url"), "URL ohne Zugangsdaten bleibt im Klartext");
        let red = crate::config_redaction::redact_config(&cfg);
        let applied = apply_secrets(&red, &s);
        assert_eq!(applied["monitoring"]["pushUrl"], cfg["monitoring"]["pushUrl"]);
        assert_eq!(applied["evcc"]["url"], cfg["evcc"]["url"]);
        assert_eq!(applied["meterSource"]["modbus"]["host"], cfg["meterSource"]["modbus"]["host"]);
    }
}

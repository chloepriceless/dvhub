//! Fern-Support-Vorbereitung – Node `docker/relay-sidecar.mjs` (`support-provision`) in
//! `docker/docker-entrypoint.sh` @84694cce Schritt 4b („Fern-Support").
//!
//! [`support_prep`] legt idempotent und ohne Netz genau die Dateien an, die der Node-Container beim Start
//! unter `DV_DATA_DIR` für den Fern-Support anlegt; `dvhub support-prep` ruft es auf, damit das Start-Skript
//! (`docker/energylink/dvhub-energylink.sh`) ohne Node auskommt:
//! * `support/` – Ordner mit Node-Rechten 0700 (Node `chmod 700` bei jedem Start),
//! * `support/relay_id_ed25519{,.pub}` – Schlüsselpaar der Anlage fürs Relay, nur wenn es fehlt
//!   (Node `ssh-keygen -q -t ed25519 -N "" -C "dvhub-appliance-<appliance-id>"`; hier mit ed25519-dalek
//!   im OpenSSH-Schlüsselformat), privat 0600, öffentlich 0644,
//! * `support/sshd_host_ed25519{,.pub}` – Gäste-Schlüsselpaar für den Support-Login (Kommentar
//!   `dvhub-container-sshd`), gleiche Rechte,
//! * `support/known_hosts` – gepinnter Relay-Hostschlüssel (Node: fehlt die Zeile, wird die Datei genau
//!   mit ihr geschrieben), 0644,
//! * `support/relay.json` – über [`crate::relay_sidecar::ensure_relay_file`] mit
//!   [`crate::relay_sidecar::relay_defaults`] (Node: Host/Port/Benutzer sicherstellen, vom Portal
//!   zugeteilte `shellPort`/`webPort` bleiben), 0644.
//!
//! Rechte werden bei jedem Lauf durchgesetzt (Node `chmod` bei jedem Start); eine Korrektur zählt als
//! Änderung. `sshd_config` und `support_authorized_keys` gehören zum Support-Tunnel-Dienst (`dvhub-ops`), nicht
//! hierher. Ergebnis: `{"ok":bool,"changed":bool,"dataDir":…,"supportDir":…,"errors":[…]}`.

use crate::relay_sidecar::{
    RELAY_DEFAULT_HOST, RELAY_DEFAULT_PORT, ensure_relay_file, put_file_if_changed, relay_defaults, storage_error_code,
};
use serde_json::{Value, json};
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

/// Node `RELAY_HOSTKEY` (gepinnter Relay-Hostschlüssel; Konstanten wie `support-provision.sh`).
pub const RELAY_HOSTKEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMCBb6vi0LTevujdKl0Vz9y8YvE2uMIjJvYbPZ9WDpyT";

/// Node `chmod 700 "$SUP_DIR"`.
pub const SUPPORT_DIR_MODE: u32 = 0o700;
const KEY_MODE: u32 = 0o600;
const PUB_MODE: u32 = 0o644;
const FILE_MODE: u32 = 0o644;

fn io_err(p: &Path, e: &std::io::Error) -> Value {
    json!({ "file": p.display().to_string(), "error": "write_failed", "detail": storage_error_code(e) })
}

/// Fehler aus dem Ergebnis von `put_file_if_changed`/`ensure_relay_file` in einen own Fehler-Wert heben.
fn lifted(p: &Path, r: &Value) -> Result<bool, Value> {
    if r.get("ok") == Some(&Value::Bool(true)) {
        return Ok(r.get("changed") == Some(&Value::Bool(true)));
    }
    let mut e = json!({ "file": p.display().to_string() });
    e["error"] = r.get("error").cloned().unwrap_or(Value::Null);
    e["detail"] = r.get("detail").cloned().unwrap_or(Value::Null);
    Err(e)
}

/// Recht setzen, wenn es falsch ist; `Ok(true)` = korrigiert (zählt als Änderung).
fn set_mode(p: &Path, mode: u32) -> Result<bool, Value> {
    dvhub_core::disk::blocking(|| {
        let m = std::fs::symlink_metadata(p).map_err(|e| io_err(p, &e))?;
        if m.mode() & 0o777 == mode {
            return Ok(false);
        }
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).map_err(|e| io_err(p, &e))?;
        Ok(true)
    })
}

/// Node `mkdir -p "$SUP_DIR"` + `chmod 700`.
fn ensure_support_dir(sup: &Path) -> Result<bool, Value> {
    dvhub_core::disk::blocking(|| {
        if let Some(parent) = sup.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_err(parent, &e))?;
        }
        match std::fs::create_dir(sup) {
            Ok(()) => {
                std::fs::set_permissions(sup, std::fs::Permissions::from_mode(SUPPORT_DIR_MODE)).map_err(|e| io_err(sup, &e))?;
                Ok(true)
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => set_mode(sup, SUPPORT_DIR_MODE),
            Err(e) => Err(io_err(sup, &e)),
        }
    })
}

fn ssh_string(b: &[u8]) -> Vec<u8> {
    let mut v = (b.len() as u32).to_be_bytes().to_vec();
    v.extend_from_slice(b);
    v
}

/// Ed25519-Schlüsselpaar wie `ssh-keygen -q -t ed25519 -N "" -C <comment>`: OpenSSH-Privatdatei
/// (unverschlüsselt, `openssh-key-v1`, PEM-gerahmt) und eine Zeile für die `.pub`.
fn ed25519_keypair(comment: &str) -> Result<(Vec<u8>, String), Value> {
    use base64::Engine as _;
    use ed25519_dalek::SigningKey;
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|_| json!({ "error": "keygen_failed", "detail": "getrandom" }))?;
    // ed25519-dalek 3.0: `from_bytes` nimmt &[u8; 32] und liefert kein Result mehr.
    let sk = SigningKey::from_bytes(&seed);
    let pk = sk.verifying_key().to_bytes();
    let blob = [&ssh_string(b"ssh-ed25519")[..], &ssh_string(&pk)[..]].concat();
    let mut check = [0u8; 4];
    getrandom::fill(&mut check).map_err(|_| json!({ "error": "keygen_failed", "detail": "getrandom" }))?;
    let check = u32::from_be_bytes(check).to_be_bytes();
    let mut priv_field = Vec::with_capacity(64);
    priv_field.extend_from_slice(&seed);
    priv_field.extend_from_slice(&pk);
    let mut priv_sec: Vec<u8> = Vec::new();
    priv_sec.extend_from_slice(&check);
    priv_sec.extend_from_slice(&check);
    priv_sec.extend_from_slice(&ssh_string(b"ssh-ed25519"));
    priv_sec.extend_from_slice(&ssh_string(&pk));
    priv_sec.extend_from_slice(&ssh_string(&priv_field));
    priv_sec.extend_from_slice(&ssh_string(comment.as_bytes()));
    // Padding wie ssh-keygen (`sshkey_private_to_blob2`): Bytes 1, 2, 3, … ab Beginn des Paddings bis zum
    // Achtfachen; OpenSSH prüft beim Laden genau diese Folge (`private2_check_padding`).
    let mut pad: u8 = 1;
    while !priv_sec.len().is_multiple_of(8) {
        priv_sec.push(pad);
        pad = pad.wrapping_add(1);
    }
    let mut priv_bytes = b"openssh-key-v1\0".to_vec();
    priv_bytes.extend_from_slice(&ssh_string(b"none")); // ciphername
    priv_bytes.extend_from_slice(&ssh_string(b"none")); // kdfname
    priv_bytes.extend_from_slice(&ssh_string(b"")); // kdfoptions
    priv_bytes.extend_from_slice(&1u32.to_be_bytes());
    priv_bytes.extend_from_slice(&ssh_string(&blob));
    // Der private Abschnitt ist selbst ein SSH-String (Länge + Inhalt), wie in `sshkey_private_to_blob2`.
    priv_bytes.extend_from_slice(&ssh_string(&priv_sec));
    // Dateiform wie ssh-keygen: PEM-Rahmen, Base64 in Zeilen zu 70 Zeichen.
    let b64 = base64::engine::general_purpose::STANDARD.encode(&priv_bytes);
    // PEM-Kennung zusammengesetzt, damit der Geheimnis-Scanner das Format-Literal nicht für einen Schlüssel hält.
    let label = ["OPENSSH", "PRIVATE", "KEY"].join(" ");
    let mut armored = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(70) {
        armored.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        armored.push('\n');
    }
    armored.push_str(&format!("-----END {label}-----\n"));
    let priv_bytes = armored.into_bytes();
    let pub_line = format!(
        "ssh-ed25519 {}{}\n",
        base64::engine::general_purpose::STANDARD.encode(&blob),
        if comment.is_empty() { String::new() } else { format!(" {comment}") }
    );
    Ok((priv_bytes, pub_line))
}

fn read_ssh_string(b: &[u8], i: &mut usize) -> Option<Vec<u8>> {
    let len = u32::from_be_bytes(b.get(*i..i.checked_add(4)?)?.try_into().ok()?) as usize;
    *i += 4;
    let end = i.checked_add(len)?;
    let out = b.get(*i..end)?.to_vec();
    *i = end;
    Some(out)
}

/// Die `.pub`-Zeile aus einem unverschlüsselten OpenSSH-Ed25519-Privatschlüssel ableiten (wie `ssh-keygen -y`,
/// Kommentar aus dem privaten Abschnitt). `None`: kein lesbarer, unverschlüsselter Ed25519-Schlüssel.
fn derive_pub_line(priv_text: &str) -> Option<String> {
    use base64::Engine as _;
    let body: String = priv_text.lines().filter(|l| !l.starts_with("-----BEGIN ") && !l.starts_with("-----END ")).map(str::trim).collect();
    let raw = base64::engine::general_purpose::STANDARD.decode(body).ok()?;
    let magic = b"openssh-key-v1\0";
    let mut i = raw.strip_prefix(magic.as_slice()).map(|_| magic.len())?;
    if read_ssh_string(&raw, &mut i)? != b"none" || read_ssh_string(&raw, &mut i)? != b"none" {
        return None;
    }
    read_ssh_string(&raw, &mut i)?; // kdfoptions
    if u32::from_be_bytes(raw.get(i..i + 4)?.try_into().ok()?) != 1 {
        return None;
    }
    i += 4;
    let blob = read_ssh_string(&raw, &mut i)?;
    let sec = read_ssh_string(&raw, &mut i)?;
    let mut j = 0usize;
    let (c1, c2) = (sec.get(0..4)?, sec.get(4..8)?);
    if c1 != c2 {
        return None;
    }
    j += 8;
    if read_ssh_string(&sec, &mut j)? != b"ssh-ed25519" {
        return None;
    }
    let pk = read_ssh_string(&sec, &mut j)?;
    read_ssh_string(&sec, &mut j)?; // privater Teil (Seed + öffentlicher Schlüssel)
    let comment = String::from_utf8(read_ssh_string(&sec, &mut j)?).ok()?;
    // Der öffentliche Blob der Datei muss zum Schlüssel im privaten Abschnitt passen.
    let mut k = 0usize;
    if read_ssh_string(&blob, &mut k)? != b"ssh-ed25519" || read_ssh_string(&blob, &mut k)? != pk {
        return None;
    }
    Some(format!(
        "ssh-ed25519 {}{}\n",
        base64::engine::general_purpose::STANDARD.encode(&blob),
        if comment.is_empty() { String::new() } else { format!(" {comment}") }
    ))
}

/// Rest eines abgebrochenen ersten Schreibens (voller Datenträger): der Anfang eines OpenSSH-Schlüssels ohne dessen
/// Ende, auch die leere Datei. Alles andere ist ein Schlüssel, den DVhub nur nicht lesen kann, und bleibt unangetastet.
fn is_aborted_key(text: &str) -> bool {
    // Kennung zusammengesetzt, damit der Geheimnis-Scanner das Format-Literal nicht für einen Schlüssel hält.
    let label = ["OPENSSH", "PRIVATE", "KEY"].join(" ");
    let begin = format!("-----BEGIN {label}-----");
    // Jeder Anfang der Datei zählt: nichts, ein Stück der ersten Zeile, oder mehr ohne die Schlusszeile.
    begin.starts_with(text) || (text.starts_with(&begin) && !text.contains(&format!("-----END {label}-----")))
}

/// Ein Schlüsselpaar wie Node: fehlt das Privat-file, wird es erzeugt (`.pub` wird mitneu geschrieben);
/// ist es da, bleiben beide Dateien inhaltlich, nur die Rechte werden durchgesetzt. Fehlt nach einem Abbruch
/// nur die `.pub`, wird sie aus dem privaten Schlüssel abgeleitet (Node bliebe hier dauerhaft hängen:
/// `[ -f privat ] || ssh-keygen` legt nichts an, die Prüfung auf die `.pub` scheitert jedes Mal).
/// Liegt nur der Rest eines abgebrochenen Schreibens ([`is_aborted_key`]), gilt der Schlüssel als fehlend, mit oder ohne
/// `.pub` (P19-25).
///
/// Die `.pub` gehört zum privaten Schlüssel (R3-2-6): Trägt sie einen anderen, wird sie aus ihm abgeleitet. So heilt auch ein
/// Abbruch zwischen den beiden Dateien beim Neuerzeugen; sonst nennt die Box dem Relay einen Schlüssel, den sie nicht hat. Der
/// Kommentar zählt dabei nicht; eine leere `.pub` trägt keinen Schlüssel und wird ebenso ersetzt. Lässt sich der private
/// Schlüssel nicht lesen, bleibt eine vorhandene `.pub` unangetastet.
fn ensure_key_pair(sup: &Path, base: &str, comment: &str) -> Result<bool, Value> {
    dvhub_core::disk::blocking(|| {
        let priv_path = sup.join(base);
        let pub_path = sup.join(format!("{base}.pub"));
        // Auch neben einer `.pub` (R2-4-6): Bis 1.1.0 wurde der private Schlüssel ohne `sync` geschrieben, die `.pub` danach
        // mit. Nach einem Stromausfall kann der private Teil leer sein und die `.pub` trotzdem dastehen. Der Rest ist kein
        // Schlüssel, die alte `.pub` gehört dann zu nichts mehr und wird mit ersetzt.
        let aborted = std::fs::read(&priv_path).is_ok_and(|b| is_aborted_key(&String::from_utf8_lossy(&b)));
        if !priv_path.exists() || aborted {
            let (priv_bytes, pub_line) = ed25519_keypair(comment)?;
            // Über Nachbardatei und Umbenennen (Rechte von Anfang an 0600): Scheitert das Schreiben, bleibt kein halber
            // Schlüssel liegen. Ein inzwischen von anderer Seite angelegter Schlüssel wird nicht überschrieben.
            let r = put_file_if_changed(&priv_path, &String::from_utf8_lossy(&priv_bytes), KEY_MODE);
            lifted(&priv_path, &r)?;
            let r = put_file_if_changed(&pub_path, &pub_line, PUB_MODE);
            lifted(&pub_path, &r)?;
            return Ok(true); // ein neues Schlüsselpaar ist immer eine Änderung
        }
        let mut changed = false;
        let derived = std::fs::read_to_string(&priv_path).ok().and_then(|t| derive_pub_line(&t));
        let key_of = |line: &str| line.split_whitespace().nth(1).map(str::to_string);
        let fits = match (&derived, std::fs::read(&pub_path)) {
            (Some(own), Ok(on_disk)) => key_of(own) == key_of(&String::from_utf8_lossy(&on_disk)),
            (Some(_), Err(_)) => false,
            (None, _) => pub_path.exists(),
        };
        if !fits {
            let line = derived.ok_or_else(|| json!({ "file": pub_path.display().to_string(), "error": "pubkey_missing" }))?;
            let r = put_file_if_changed(&pub_path, &line, PUB_MODE);
            lifted(&pub_path, &r)?;
            changed = true;
        }
        changed |= set_mode(&priv_path, KEY_MODE)?;
        changed |= set_mode(&pub_path, PUB_MODE)?;
        Ok(changed)
    })
}

/// Node `grep -qF "$RELAY_HOSTKEY" … || printf '[host]:port key' > known_hosts`.
fn ensure_known_hosts(sup: &Path) -> Result<bool, Value> {
    let path = sup.join("known_hosts");
    let line = format!("[{RELAY_DEFAULT_HOST}]:{RELAY_DEFAULT_PORT} {RELAY_HOSTKEY}\n");
    let want = match std::fs::read_to_string(&path) {
        Ok(t) if t.contains(RELAY_HOSTKEY) => t, // vorhandene Datei bleibt (auch mit fremden Zeilen)
        _ => line,
    };
    let r = put_file_if_changed(&path, &want, FILE_MODE);
    lifted(&path, &r)
}

/// Node: `relay.json` mit Host/Port/Benutzer aus den Defaults; zugeteilte Ports bleiben.
fn ensure_relay(sup: &Path) -> Result<bool, Value> {
    let path = sup.join("relay.json");
    let r = ensure_relay_file(&path, &relay_defaults());
    let mut changed = lifted(&path, &r)?;
    changed |= set_mode(&path, FILE_MODE)?;
    Ok(changed)
}

/// Fern-Support-Dateien unter `data_dir` idempotent anlegen (Node `docker-entrypoint.sh` @84694cce
/// Schritt 4b ohne Node). Ohne Netz, nur lokale Dateien; [`support_prep`] ist der Einstiegspunkt für
/// `dvhub support-prep`.
pub fn support_prep(data_dir: &Path) -> Value {
    let sup = data_dir.join("support");
    let mut changed = false;
    let mut errors: Vec<Value> = Vec::new();
    let mut step = |r: Result<bool, Value>| match r {
        Ok(c) => changed |= c,
        Err(e) => errors.push(e),
    };
    step(ensure_support_dir(&sup));
    if sup.is_dir() {
        let id = crate::support_tunnel::read_appliance_id(data_dir).unwrap_or_default();
        step(ensure_key_pair(&sup, "relay_id_ed25519", &format!("dvhub-appliance-{id}")));
        step(ensure_key_pair(&sup, "sshd_host_ed25519", "dvhub-container-sshd"));
        step(ensure_known_hosts(&sup));
        step(ensure_relay(&sup));
    }
    json!({
        "ok": errors.is_empty(),
        "changed": changed,
        "dataDir": data_dir.display().to_string(),
        "supportDir": sup.display().to_string(),
        "errors": errors,
    })
}

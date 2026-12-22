//! `support/relay.json` lesen und sicher schreiben (Node `services/relay-sidecar.js` @84694cce): ohne Verweisen zu
//! folgen, ohne an einer FIFO zu hängen, atomar über eine Zwischendatei, und nur, wenn die Datei seit dem Lesen
//! unverändert ist (sonst `relay_changed`, bis zu fünf Versuche). Gebraucht vom Support-Tunnel (Ports vom Portal),
//! vom Installateur-Portal-Client (`storageErrorCode`) und von `dvhub support-prep` (die Auslieferung: `ensure`, `putFileIfChanged`).

use dvhub_config::js::{num, to_number};
use serde_json::{Map, Value, json};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Node `RELAY_DEFAULTS`.
pub const RELAY_DEFAULT_HOST: &str = "support.dvhub.de";
pub const RELAY_DEFAULT_PORT: i64 = 47821;
pub const RELAY_DEFAULT_USER: &str = "dvhub-support";
const MAX_BYTES: u64 = 64 * 1024;
const STALE_TMP_MS: u128 = 10 * 60_000;
const CHANGED_TRIES: usize = 5;

/// `RELAY_DEFAULTS` als Objekt (Reihenfolge host, port, user).
pub fn relay_defaults() -> Value {
    json!({ "host": RELAY_DEFAULT_HOST, "port": RELAY_DEFAULT_PORT, "user": RELAY_DEFAULT_USER })
}

/// Node `storageErrorCode(err)` über den Fehlernamen (`ENOSPC` …).
pub fn storage_error_code_name(code: Option<&str>) -> &'static str {
    match code {
        Some("ENOSPC") => "disk_full",
        Some("EDQUOT") => "quota_full",
        Some("EROFS") => "read_only",
        Some("EACCES" | "EPERM") => "permission_denied",
        Some("EIO") => "io_error",
        _ => "unknown",
    }
}

/// Fehlername eines Systemfehlers (nur die, die Node unterscheidet).
fn errno_name(e: &std::io::Error) -> Option<&'static str> {
    use rustix::io::Errno;
    let n = Errno::from_io_error(e)?;
    Some(match n {
        Errno::NOSPC => "ENOSPC",
        Errno::DQUOT => "EDQUOT",
        Errno::ROFS => "EROFS",
        Errno::ACCESS => "EACCES",
        Errno::PERM => "EPERM",
        Errno::IO => "EIO",
        Errno::NOENT => "ENOENT",
        Errno::EXIST => "EEXIST",
        Errno::NOTSUP => "ENOTSUP",
        Errno::NOSYS => "ENOSYS",
        Errno::MLINK => "EMLINK",
        _ => return None,
    })
}

/// Node `storageErrorCode(err)`.
pub fn storage_error_code(e: &std::io::Error) -> &'static str {
    storage_error_code_name(errno_name(e))
}

/// `isPort(v, { zero })`: Zahl oder Ziffern-Text (1–5 Stellen), ganzzahlig, ≤ 65535, ≥ 1 (bzw. ≥ 0).
fn is_port(v: Option<&Value>, zero: bool) -> bool {
    let n = match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) if (1..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) => {
            s.parse::<f64>().unwrap_or(f64::NAN)
        }
        _ => return false,
    };
    n.fract() == 0.0 && n <= 65535.0 && if zero { n >= 0.0 } else { n >= 1.0 }
}

fn absent(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null)) || v == Some(&Value::String(String::new()))
}

fn host_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 253
        && b[0].is_ascii_alphanumeric()
        && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || *c == b'.' || *c == b'-')
}

fn user_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

fn fields_valid(o: &Map<String, Value>) -> bool {
    let s = |k: &str, f: fn(&str) -> bool| absent(o.get(k)) || o.get(k).and_then(Value::as_str).is_some_and(f);
    s("host", host_ok)
        && s("user", user_ok)
        && (absent(o.get("port")) || is_port(o.get("port"), false))
        && (absent(o.get("shellPort")) || is_port(o.get("shellPort"), true))
        && (absent(o.get("webPort")) || is_port(o.get("webPort"), true))
}

enum Regular {
    Missing,
    Unreadable,
    Content { text: String, id: String },
}

fn file_id(m: &std::fs::Metadata) -> String {
    let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
    format!("{}:{}:{}:{}:{}", m.dev(), m.ino(), m.size(), ns(m.mtime(), m.mtime_nsec()), ns(m.ctime(), m.ctime_nsec()))
}

/// Node `readRegular`: `O_NOFOLLOW | O_NONBLOCK`, nur reguläre Dateien bis 64 KB.
fn read_regular(file: &Path) -> Regular {
    use rustix::fs::{Mode, OFlags};
    let fd = match rustix::fs::open(file, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Regular::Missing,
        Err(_) => return Regular::Unreadable,
    };
    let mut f = File::from(fd);
    let Ok(m) = f.metadata() else { return Regular::Unreadable };
    if !m.is_file() || m.size() > MAX_BYTES {
        return Regular::Unreadable;
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return Regular::Unreadable;
    }
    Regular::Content { text: String::from_utf8_lossy(&buf).into_owned(), id: file_id(&m) }
}

/// Zustand von `relay.json` (Node `readRelayState`).
#[derive(Debug, Clone, PartialEq)]
pub struct RelayState {
    /// `ok` | `missing` | `empty` | `broken` | `unreadable`.
    pub state: &'static str,
    /// Nur bei `ok` gefüllt.
    pub data: Map<String, Value>,
    /// Gelesener Inhalt (Vergleich vor dem Umbenennen), sonst `None`.
    pub text: Option<String>,
}

/// Node `readRelayState(file)`.
pub fn read_relay_state(file: &Path) -> RelayState {
    let text = match read_regular(file) {
        Regular::Missing => return RelayState { state: "missing", data: Map::new(), text: None },
        Regular::Unreadable => return RelayState { state: "unreadable", data: Map::new(), text: None },
        Regular::Content { text, .. } => text,
    };
    if dvhub_config::js::trim(&text).is_empty() {
        return RelayState { state: "empty", data: Map::new(), text: Some(text) };
    }
    match dvhub_config::load::parse_json_text(&text) {
        Ok(Value::Object(o)) if fields_valid(&o) => RelayState { state: "ok", data: o, text: Some(text) },
        _ => RelayState { state: "broken", data: Map::new(), text: Some(text) },
    }
}

enum WErr {
    Changed,
    Io(std::io::Error),
}
impl From<std::io::Error> for WErr {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

fn tmp_name(file: &Path) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let salt = format!("{t}:{}", N.fetch_add(1, Ordering::Relaxed));
    let h = sha2::Digest::finalize(<sha2::Sha256 as sha2::Digest>::new_with_prefix(salt.as_bytes()));
    let base = file.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    file.with_file_name(format!("{base}.tmp-{}-{}", std::process::id(), hex::encode(&h[..6])))
}

/// Node `replaceFileAtomic(file, text, { mode, expected })`: `Ok(durable)`.
fn replace_file_atomic(file: &Path, text: &str, mode: u32, expected: Option<&str>) -> Result<bool, WErr> {
    dvhub_core::disk::blocking(|| {
        let dir = file.parent().unwrap_or(Path::new("."));
        let tmp = tmp_name(file);
        let mut made = false;
        let res = (|| -> Result<(), WErr> {
            let mut f = OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
            made = true;
            f.write_all(text.as_bytes())?;
            f.set_permissions(std::fs::Permissions::from_mode(mode))?; // unabhängig von umask
            f.sync_all()?;
            drop(f);
            let now = read_regular(file);
            match expected {
                None => {
                    if !matches!(now, Regular::Missing) {
                        return Err(WErr::Changed);
                    }
                    match std::fs::hard_link(&tmp, file) {
                        Ok(()) => std::fs::remove_file(&tmp)?,
                        Err(e) => match errno_name(&e) {
                            Some("EEXIST") => return Err(WErr::Changed),
                            Some("EPERM" | "ENOTSUP" | "ENOSYS" | "EMLINK") => std::fs::rename(&tmp, file)?,
                            _ => return Err(e.into()),
                        },
                    }
                }
                Some(exp) => {
                    let Regular::Content { text: now_text, id } = now else { return Err(WErr::Changed) };
                    if now_text != exp {
                        return Err(WErr::Changed);
                    }
                    let last = std::fs::symlink_metadata(file).map_err(|_| WErr::Changed)?;
                    if file_id(&last) != id {
                        return Err(WErr::Changed);
                    }
                    std::fs::rename(&tmp, file)?;
                }
            }
            made = false;
            Ok(())
        })();
        if made {
            let _ = std::fs::remove_file(&tmp);
        }
        res?;
        Ok(File::open(dir).and_then(|d| d.sync_all()).is_ok())
    })
}

/// Zwischendateien aus einem Absturz entfernen (älter als 10 min).
fn remove_stale_tmp(file: &Path) {
    dvhub_core::disk::blocking(|| {
        let dir = file.parent().unwrap_or(Path::new("."));
        let prefix = format!("{}.tmp-", file.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            if !e.file_name().to_string_lossy().starts_with(&prefix) {
                continue;
            }
            let p = e.path();
            if let Ok(m) = std::fs::symlink_metadata(&p) {
                let old = m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_millis() > STALE_TMP_MS);
                if m.is_file() && old {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    })
}

fn serialize(o: &Value) -> String {
    format!("{}\n", serde_json::to_string_pretty(o).unwrap_or_default())
}

fn store(file: &Path, cur: &RelayState, next: Map<String, Value>) -> Value {
    let next = Value::Object(next);
    if cur.state == "ok" && serde_json::to_string(&cur.data).ok() == serde_json::to_string(&next).ok() {
        return json!({ "ok": true, "changed": false, "state": cur.state });
    }
    remove_stale_tmp(file);
    match replace_file_atomic(file, &serialize(&next), 0o644, cur.text.as_deref()) {
        Ok(true) => json!({ "ok": true, "changed": true, "state": cur.state }),
        Ok(false) => json!({ "ok": true, "changed": true, "state": cur.state, "durable": false }),
        Err(WErr::Changed) => json!({ "ok": false, "error": "relay_changed", "detail": "relay_changed", "state": cur.state }),
        Err(WErr::Io(e)) => json!({ "ok": false, "error": "write_failed", "detail": storage_error_code(&e), "state": cur.state }),
    }
}

fn unreadable() -> Value {
    json!({ "ok": false, "error": "relay_unreadable", "detail": "relay_unreadable", "state": "unreadable" })
}

fn with_retry(mut step: impl FnMut() -> Value) -> Value {
    let mut r = step();
    for _ in 1..CHANGED_TRIES {
        if r.get("error").and_then(Value::as_str) != Some("relay_changed") {
            break;
        }
        r = step();
    }
    r
}

/// Node `ensureRelayFile(file, relay)`: Host, Port, Benutzer sicherstellen; zugeteilte Ports und fremde Felder
/// einer gültigen Datei bleiben.
pub fn ensure_relay_file(file: &Path, relay: &Value) -> Value {
    let mut want = Map::new();
    want.insert("host".into(), relay.get("host").cloned().unwrap_or(Value::Null));
    want.insert("port".into(), num(to_number(relay.get("port"))));
    want.insert("user".into(), relay.get("user").cloned().unwrap_or(Value::Null));
    let port_truthy = want["port"].as_f64().is_some_and(|p| p != 0.0 && !p.is_nan());
    if absent(want.get("host")) || absent(want.get("user")) || !port_truthy || !fields_valid(&want) {
        return json!({ "ok": false, "error": "invalid_relay", "detail": "invalid_relay" });
    }
    with_retry(|| {
        let cur = read_relay_state(file);
        if cur.state == "unreadable" {
            return unreadable();
        }
        let mut next = cur.data.clone();
        for (k, v) in &want {
            next.insert(k.clone(), v.clone());
        }
        for k in ["shellPort", "webPort"] {
            if next.get(k).is_none_or(Value::is_null) {
                next.insert(k.into(), json!(0));
            }
        }
        store(file, &cur, next)
    })
}

/// Node `assignRelayFilePorts(file, { shellPort, webPort })`: vom Portal zugeteilte Ports übernehmen; fehlende
/// Relay-Angaben aus den Standards, nie aus einer kaputten Datei.
pub fn assign_relay_file_ports(file: &Path, ports: &Value) -> Value {
    let (sp, wp) = (ports.get("shellPort"), ports.get("webPort"));
    if !is_port(sp, false) || !is_port(wp, false) || to_number(sp) == to_number(wp) {
        return json!({ "ok": false, "error": "invalid_ports" });
    }
    let (s, w) = (to_number(sp), to_number(wp));
    with_retry(|| {
        let cur = read_relay_state(file);
        if cur.state == "unreadable" {
            return unreadable();
        }
        if cur.state == "ok" && to_number(cur.data.get("shellPort")) == s && to_number(cur.data.get("webPort")) == w {
            return json!({ "ok": true, "changed": false, "state": cur.state });
        }
        let mut next = cur.data.clone();
        if let Value::Object(d) = relay_defaults() {
            for (k, v) in d {
                if absent(next.get(&k)) {
                    next.insert(k, v);
                }
            }
        }
        next.insert("shellPort".into(), num(s));
        next.insert("webPort".into(), num(w));
        store(file, &cur, next)
    })
}

/// Node `putFileIfChanged(file, text, mode)`: andere Dateien in `support/` nur bei Änderung atomar schreiben.
pub fn put_file_if_changed(file: &Path, text: &str, mode: u32) -> Value {
    let r = read_regular(file);
    let expected = match &r {
        Regular::Unreadable => return json!({ "ok": false, "error": "file_unreadable", "detail": "unknown" }),
        Regular::Missing => None,
        Regular::Content { text: t, .. } => Some(t.clone()),
    };
    if expected.as_deref() == Some(text) {
        match std::fs::symlink_metadata(file) {
            Ok(m) if m.mode() & 0o777 == mode => return json!({ "ok": true, "changed": false }),
            Ok(_) => {}
            Err(e) => return json!({ "ok": false, "error": "write_failed", "detail": storage_error_code(&e) }),
        }
    }
    remove_stale_tmp(file);
    match replace_file_atomic(file, text, mode, expected.as_deref()) {
        Ok(_) => json!({ "ok": true, "changed": true }),
        Err(WErr::Changed) => json!({ "ok": false, "error": "write_failed", "detail": "unknown" }),
        Err(WErr::Io(e)) => json!({ "ok": false, "error": "write_failed", "detail": storage_error_code(&e) }),
    }
}

//! Zweite Ablage des Tages-Schreibzählers in `/run` (Node `createWriteDayMirror`,
//! `services/inverter/sungrow-forced-guard.js` @84694cce, Abschnitt „Zweite Ablage des Tages-Schreibzählers in /run
//! (E4 b)“, Zeilen 168–213). Passt der Zähler nicht auf die Platte, begann ein neu gestartetes DVhub mit einem alten
//! Stand und durfte bei External EMS an einem Tag zu oft den Modus wechseln. `/run` übersteht einen Dienst-Neustart,
//! aber keinen Neustart der Box (bekannte Grenze, wie Node). Gilt nur für denselben Systemstart, dieselbe Verbindung
//! und denselben Tag. Gelöscht wird nichts; was nicht passt, zählt nicht. Wirft nie (hier: panicked nie).
//!
//! Boot-Kennung wie Node `readBootClock` (`services/mono-clock.js`, `readBootClock`): nur `bootId` = Inhalt von
//! `/proc/sys/kernel/random/boot_id`, getrimmt; fehlt sie oder ist sie leer, gilt „kein Boot“ (save `false`, load leer).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::sungrow::ems::WriteDayMirror;

/// Größere Datei, die `load` noch annimmt (Node `MAX_FILE_BYTES = 64 * 1024`).
const MAX_FILE_BYTES: u64 = 64 * 1024;
/// Obergrenze für Registerwerte (Node `Number.isSafeInteger(n)`): 2^53 − 1.
const MAX_SAFE_VALUE: u64 = 9_007_199_254_740_991;
/// Start-Kennung des Systems (Node `BOOT_ID_PATH` in `services/mono-clock.js`).
const BOOT_ID_PATH: &str = "/proc/sys/kernel/random/boot_id";
/// Ordner in `/run` für DVhub; gehört dem Dienstnutzer (Node `RUN_DIR`).
const RUN_DIR_DEFAULT: &str = "/run/dvhub-sungrow";

/// Start-Kennung aus `/proc/sys/kernel/random/boot_id`, getrimmt; `None` fehlt sie oder ist sie leer
/// (Node `readBootClock`: `if (!bootId) return null`).
fn proc_boot_id() -> Option<String> {
    std::fs::read_to_string(BOOT_ID_PATH).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Kennung einer Instanz aus dem aufgelösten Datenordner; `None`, solange er nicht existiert
/// (Node `instanceId`: sha256(`fs.realpathSync(dataDir)`), erste 12 Hex-Zeichen).
fn instance_id(data_dir: &Path) -> Option<String> {
    let real = std::fs::canonicalize(data_dir).ok()?;
    let mut hasher = Sha256::new();
    // Wie Node: die Bytes des aufgelösten Pfad-Strings (nicht des Inhalts).
    hasher.update(real.as_os_str().as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    // sha256 ist 64 Hex-Zeichen lang; Slice steht damit immer fest.
    Some(hex[..12].to_string())
}

/// Pfad der Mirror-Datei `writeday-<id>.json` im `/run`-Ordner; `None`, solange der Datenordner nicht existiert
/// (Node `fileOf` in `createWriteDayMirror`).
fn mirror_file(data_dir: &Path, run_dir: &Path) -> Option<PathBuf> {
    let id = instance_id(data_dir)?;
    Some(run_dir.join(format!("writeday-{id}.json")))
}

/// `true`, wenn Ordner bzw. Datei der eigenen UID gehören und für Gruppe/Andere nicht beschreibbar sind
/// (Node `dir.uid !== self || (dir.mode & 0o022) !== 0`).
fn own_and_not_writeable_for_others(md: &std::fs::Metadata) -> bool {
    md.uid() == rustix::process::getuid().as_raw() && md.mode() & 0o022 == 0
}

/// Registerwert-Schlüssel wie Node `/^\d{1,5}$/`: ein bis fünf Ziffern.
fn is_reg_key(key: &str) -> bool {
    (1..=5).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_digit())
}

/// Zweite Ablage des Tages-Schreibzählers in `/run` (Node `createWriteDayMirror({ dataDir, runDir, boot })`).
pub struct FileWriteDayMirror {
    data_dir: PathBuf,
    run_dir: PathBuf,
    boot_id: Arc<dyn Fn() -> Option<String> + Send + Sync>,
}

impl FileWriteDayMirror {
    /// Produktiv: `run_dir` aus `DVHUB_SUNGROW_RUN_DIR` (nur für Tests, wie Node `forcedRunDir`) oder
    /// `/run/dvhub-sungrow`; Boot-Kennung aus `/proc/sys/kernel/random/boot_id`.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let run_dir = std::env::var_os("DVHUB_SUNGROW_RUN_DIR")
            .filter(|s| !s.is_empty())
            .map_or_else(|| PathBuf::from(RUN_DIR_DEFAULT), PathBuf::from);
        Self { data_dir: data_dir.into(), run_dir, boot_id: Arc::new(proc_boot_id) }
    }

    /// Mit vorgegebenem `/run`-Ordner und Boot-Kennung (Tests, Node `runDir`/`boot`-Optionen).
    pub fn with(data_dir: impl Into<PathBuf>, run_dir: impl Into<PathBuf>, boot_id: Arc<dyn Fn() -> Option<String> + Send + Sync>) -> Self {
        Self { data_dir: data_dir.into(), run_dir: run_dir.into(), boot_id }
    }

    fn file(&self) -> Option<PathBuf> {
        mirror_file(&self.data_dir, &self.run_dir)
    }
}

impl WriteDayMirror for FileWriteDayMirror {
    /// Zählerstand für Tag und Verbindung, sonst leer. Nur aus einem Ordner und einer Datei, die allein DVhub
    /// beschreiben darf (Node `load`).
    fn load(&self, endpoint_key: &str, key: &str) -> BTreeMap<String, u64> {
        let loaded = load_checked(&self.run_dir, self.file().as_deref(), (self.boot_id)(), endpoint_key, key);
        loaded.unwrap_or_default()
    }

    fn save(&self, endpoint_key: &str, key: &str, regs: &BTreeMap<String, u64>) -> bool {
        let Some(file) = self.file() else { return false };
        let Some(boot_id) = (self.boot_id)() else { return false };
        // Wie der Doc-Kommentar oben („fehlt sie oder ist sie leer, gilt 'kein Boot'"): leer zählt wie fehlend.
        if boot_id.is_empty() || endpoint_key.is_empty() {
            return false;
        }
        // Nicht auf die umask verlassen: load() lehnt eine für andere beschreibbare Datei ab (Node).
        let mut tmp = OsString::from(file.as_os_str());
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let payload = json!({ "bootId": boot_id, "endpointKey": endpoint_key, "key": key, "regs": regs });
        // Reihenfolge wie Node: schreiben, Modus setzen (auch wenn von einem Abbruch eine .tmp-Datei liegt), rename.
        let result = dvhub_core::disk::blocking(|| -> std::io::Result<()> {
            let mut f = create_private(&tmp)?;
            f.write_all(payload.to_string().as_bytes())?;
            f.write_all(b"\n")?;
            f.flush()?;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            std::fs::rename(&tmp, &file)?;
            Ok(())
        });
        result.is_ok()
    }
}

/// Legt die Datei gleich mit 0600 an (Node `writeFileSync(..., { mode: 0o600 })`), damit sie nie kurz mit den
/// Rechten der umask sichtbar ist. Eine schon vorhandene Datei behält ihren Modus; dafür setzt `save` danach chmod.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    dvhub_core::disk::blocking(|| {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)
    })
}

/// Node `load` im Kern: `None` für jeden Fehlerfall (der Aufruf liefert dann die leere Map).
fn load_checked(
    run_dir: &Path,
    file: Option<&Path>,
    boot_id: Option<String>,
    endpoint_key: &str,
    key: &str,
) -> Option<BTreeMap<String, u64>> {
    let file = file?;
    let boot_id = boot_id?;
    // `symlink_metadata` wie Node `lstatSync`: kein Verweis zählt (weder der Ordner noch die Datei).
    let dir = std::fs::symlink_metadata(run_dir).ok()?;
    if !dir.is_dir() || !own_and_not_writeable_for_others(&dir) {
        return None;
    }
    let st = std::fs::symlink_metadata(file).ok()?;
    if !st.is_file() || !own_and_not_writeable_for_others(&st) || st.len() > MAX_FILE_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(file).ok()?;
    let w: Value = serde_json::from_str(&text).ok()?;
    let regs = w.get("regs")?;
    if w.get("bootId").and_then(Value::as_str) != Some(boot_id.as_str())
        || w.get("endpointKey").and_then(Value::as_str) != Some(endpoint_key)
        || w.get("key").and_then(Value::as_str) != Some(key)
        || !regs.is_object()
    {
        return None;
    }
    let mut out = BTreeMap::new();
    for (k, v) in regs.as_object()? {
        if !is_reg_key(k) {
            continue;
        }
        // Node: `Number.isSafeInteger(n) && n >= 0` (sungrow-forced-guard.js:219); negative, gebrochene
        // und zu große Werte fallen raus. Ganzzahlige Werte mit Dezimalpunkt zählen wie in Node
        // (`Number.isSafeInteger(2.0) === true`), deshalb nur bei `fract() == 0.0` und im Bereich akzeptieren.
        let n = if let Some(n) = v.as_u64() {
            n
        } else {
            let Some(f) = v.as_f64() else { continue };
            if f.fract() != 0.0 || f < 0.0 || f > MAX_SAFE_VALUE as f64 {
                continue;
            }
            f as u64
        };
        if n > MAX_SAFE_VALUE {
            continue;
        }
        out.insert(k.clone(), n);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Node `writeFileSync(tmp, …, { mode: 0o600 })`: die Datei entsteht gleich mit 0600, nicht erst nach chmod.
    #[test]
    fn create_private_legt_mit_0600_an() {
        let dir = std::env::temp_dir().join(format!("dvhub-wdm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let p = dir.join("neu.tmp");
        let _ = std::fs::remove_file(&p);
        drop(create_private(&p).expect("create"));
        let mode = std::fs::metadata(&p).expect("md").mode() & 0o777;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(mode, 0o600, "Modus {mode:o}");
    }
}

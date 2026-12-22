//! Config-Migrationen beim Start (`migration-runner.js` `runMigrations` + `migrations/001-vpn-and-https-defaults.js`
//! @84694cce, aufgerufen in `server.js:266` vor dem Laden der Config).
//!
//! * Nur wenn `configSchemaVersion` (JS-Wahrheitswert, sonst 0) kleiner als 1 ist (`1 > ToNumber(version)`; NaN = nichts).
//! * Vorher Sicherung `config.backup-<Zeit>.json` (Modus 600), nur die 5 neuesten bleiben (Node `maxBackups = 5`).
//! * 001: `vpn` fehlt/falsch → Standardblock; `vpn.watchdog` fehlt/falsch → Standard; `vpn.profileName` leer →
//!   `direktvermarkter`; `httpsPort` fehlt → 0 (null bleibt null, wie `=== undefined`).
//! * Danach `configSchemaVersion = 1`, Schreiben atomar über `<pfad>.tmp` + Umbenennen (Modus 600).
//! * Eine Migration, die wirft (JS: Eigenschaft auf eine Zeichenfolge/Zahl/`true` setzen im strengen Modus), bricht ab:
//!   Sicherung bleibt, die Datei wird nicht verändert.

use crate::js;
use crate::load::{backup_timestamp, parse_json_text};
use serde_json::{Map, Value, json};
use std::io;
use std::path::Path;

const MAX_BACKUPS: usize = 5;
const LATEST: f64 = 1.0;

/// Ergebnis wie Node (`applied` = Beschreibungen der angewendeten Migrationen).
#[derive(Debug, Clone, PartialEq)]
pub struct MigrationResult {
    pub applied: Vec<String>,
    pub from_version: Value,
    pub to_version: Value,
    pub error: Option<String>,
}

impl MigrationResult {
    fn none(version: Value) -> Self {
        Self { applied: vec![], from_version: version.clone(), to_version: version, error: None }
    }
}

fn vpn_default() -> Value {
    json!({
        "enabled": false,
        "protocol": "openvpn",
        "autoConnect": true,
        "profileName": "direktvermarkter",
        "watchdog": { "enabled": true, "intervalMs": 10000, "failThreshold": 3, "maxBackoffMs": 120000 }
    })
}

fn watchdog_default() -> Value {
    vpn_default()["watchdog"].clone()
}

/// `001-vpn-and-https-defaults.js` `up(config)`. `Err` = die JS-Funktion würde werfen.
fn up_001(config: &mut Map<String, Value>) -> Result<(), String> {
    if !js::truthy(config.get("vpn")) {
        config.insert("vpn".into(), vpn_default());
    }
    if js::truthy(config.get("vpn")) {
        match config.get_mut("vpn") {
            Some(Value::Object(vpn)) => {
                if !js::truthy(vpn.get("watchdog")) {
                    vpn.insert("watchdog".into(), watchdog_default());
                }
                if !js::truthy(vpn.get("profileName")) {
                    vpn.insert("profileName".into(), json!("direktvermarkter"));
                }
            }
            // Feld auf einer Array-Instanz: geht in JS, geht in JSON verloren.
            Some(Value::Array(_)) => {}
            // Zeichenfolge/Zahl/true: Zuweisung an eine Eigenschaft wirft im strengen Modus (ES-Module).
            _ => return Err("Cannot create property 'watchdog' on a primitive value".into()),
        }
    }
    if !config.contains_key("httpsPort") {
        config.insert("httpsPort".into(), json!(0));
    }
    Ok(())
}

/// `runMigrations(configPath)` mit `maxBackups = 5`. Fehlende Datei, unlesbarer Inhalt oder Wurzel ohne Objekt:
/// nichts tun (Node meldet es nur im Log).
pub fn run_config_migrations(path: impl AsRef<Path>) -> MigrationResult {
    run_config_migrations_at(path, crate::load::now_ms())
}

pub fn run_config_migrations_at(path: impl AsRef<Path>, now_ms: i64) -> MigrationResult {
    let path = path.as_ref();
    if !path.exists() {
        return MigrationResult::none(json!(0));
    }
    let text = match std::fs::read(path) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => return MigrationResult { error: Some(e.to_string()), ..MigrationResult::none(json!(0)) },
    };
    let mut config = match parse_json_text(&text) {
        Ok(Value::Object(m)) => m,
        Ok(_) => return MigrationResult { error: Some("config root must be an object".into()), ..MigrationResult::none(json!(0)) },
        Err(e) => return MigrationResult { error: Some(e.to_string()), ..MigrationResult::none(json!(0)) },
    };
    let current = if js::truthy(config.get("configSchemaVersion")) {
        config.get("configSchemaVersion").cloned().unwrap_or(json!(0))
    } else {
        json!(0)
    };
    // `1 > Number(v)`; NaN → false (nichts zu tun)
    let pending = LATEST > js::to_number(Some(&current));
    if !pending {
        return MigrationResult::none(current);
    }
    if let Err(e) = backup_and_prune(path, now_ms) {
        // Node: copyFileSync wirft → Start bricht ab. Hier: nichts verändern, Fehler melden.
        return MigrationResult { error: Some(e.to_string()), ..MigrationResult::none(current) };
    }
    if let Err(e) = up_001(&mut config) {
        return MigrationResult { error: Some(e), ..MigrationResult::none(current) };
    }
    config.insert("configSchemaVersion".into(), json!(1));
    let out = js::stringify_pretty(&Value::Object(config)) + "\n";
    let tmp = format!("{}.tmp", path.display());
    if let Err(e) = write_atomic_600(path, Path::new(&tmp), &out) {
        return MigrationResult { error: Some(e.to_string()), ..MigrationResult::none(current) };
    }
    MigrationResult {
        applied: vec!["VPN-Sektion und HTTPS-Defaults hinzufuegen".into()],
        from_version: current,
        to_version: json!(1),
        error: None,
    }
}

fn backup_and_prune(path: &Path, now_ms: i64) -> io::Result<()> {
    dvhub_types::disk::blocking(|| {
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let backup = dir.join(format!("config.backup-{}.json", backup_timestamp(now_ms)));
        std::fs::copy(path, &backup)?;
        set_mode_600(&backup);
        let mut names: Vec<String> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with("config.backup-") && n.ends_with(".json"))
            .collect();
        names.sort();
        names.reverse();
        for old in names.iter().skip(MAX_BACKUPS) {
            let _ = std::fs::remove_file(dir.join(old));
        }
        Ok(())
    })
}

fn write_atomic_600(path: &Path, tmp: &Path, text: &str) -> io::Result<()> {
    dvhub_types::disk::blocking(|| {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        set_mode_600(tmp);
        std::fs::rename(tmp, path)
    })
}

#[cfg(unix)]
fn set_mode_600(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = dvhub_types::disk::blocking(|| std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600)));
}

#[cfg(not(unix))]
fn set_mode_600(_p: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("dvhub-migr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("dir");
        d
    }
    fn backups(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .expect("rd")
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with("config.backup-"))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn frische_config_bekommt_vpn_https_und_version() {
        let d = dir("frisch");
        let p = d.join("config.json");
        std::fs::write(&p, r#"{"httpPort":80}"#).expect("w");
        let r = run_config_migrations_at(&p, 1_797_000_000_000);
        assert_eq!(
            (r.applied.len(), r.from_version.clone(), r.to_version.clone(), r.error.clone()),
            (1, json!(0), json!(1), None),
            "{r:?}"
        );
        let got: Value = serde_json::from_str(&std::fs::read_to_string(&p).expect("r")).expect("json");
        assert_eq!(got["configSchemaVersion"], 1);
        assert_eq!(got["httpsPort"], 0);
        assert_eq!(got["vpn"]["profileName"], "direktvermarkter");
        assert_eq!(got["vpn"]["watchdog"]["failThreshold"], 3);
        assert_eq!(got["httpPort"], 80);
        // Schlüsselreihenfolge wie Node: vorhandene zuerst, dann vpn, httpsPort, configSchemaVersion.
        let keys: Vec<&String> = got.as_object().expect("o").keys().collect();
        assert_eq!(keys, ["httpPort", "vpn", "httpsPort", "configSchemaVersion"]);
        assert!(std::fs::read_to_string(&p).expect("r").ends_with("}\n"));
        assert_eq!(backups(&d).len(), 1);
        assert!(!d.join("config.json.tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).expect("m").permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(d.join(&backups(&d)[0])).expect("m").permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn vorhandene_vpn_werte_bleiben_nur_leeres_wird_ergaenzt() {
        let d = dir("vpn");
        let p = d.join("config.json");
        std::fs::write(&p, r#"{"vpn":{"enabled":true,"profileName":"","watchdog":null},"httpsPort":null}"#).expect("w");
        run_config_migrations_at(&p, 1_797_000_000_000);
        let got: Value = serde_json::from_str(&std::fs::read_to_string(&p).expect("r")).expect("json");
        assert_eq!(got["vpn"]["enabled"], true);
        assert_eq!(got["vpn"]["profileName"], "direktvermarkter");
        assert_eq!(got["vpn"]["watchdog"]["intervalMs"], 10000);
        assert_eq!(got["httpsPort"], Value::Null);
    }

    #[test]
    fn schon_migriert_oder_hoehere_version_aendert_nichts() {
        let d = dir("neu");
        let p = d.join("config.json");
        for text in [r#"{"configSchemaVersion":1}"#, r#"{"configSchemaVersion":7,"vpn":0}"#, r#"{"configSchemaVersion":"abc"}"#] {
            std::fs::write(&p, text).expect("w");
            let r = run_config_migrations_at(&p, 1_797_000_000_000);
            assert!(r.applied.is_empty() && r.error.is_none(), "{text}: {r:?}");
            assert_eq!(std::fs::read_to_string(&p).expect("r"), text);
        }
        assert!(backups(&d).is_empty());
    }

    #[test]
    fn falsche_wurzel_kaputt_oder_fehlend_bleibt_unberuehrt() {
        let d = dir("kaputt");
        let p = d.join("config.json");
        assert!(run_config_migrations_at(&p, 1).applied.is_empty());
        for text in ["[]", "null", "{kaputt", ""] {
            std::fs::write(&p, text).expect("w");
            let r = run_config_migrations_at(&p, 1);
            assert!(r.applied.is_empty() && r.error.is_some(), "{text}: {r:?}");
            assert_eq!(std::fs::read_to_string(&p).expect("r"), text);
        }
        assert!(backups(&d).is_empty());
    }

    #[test]
    fn vpn_als_zeichenfolge_wirft_wie_node_datei_bleibt_sicherung_besteht() {
        let d = dir("prim");
        let p = d.join("config.json");
        std::fs::write(&p, r#"{"vpn":"an"}"#).expect("w");
        let r = run_config_migrations_at(&p, 1_797_000_000_000);
        assert!(r.applied.is_empty() && r.error.is_some(), "{r:?}");
        assert_eq!(std::fs::read_to_string(&p).expect("r"), r#"{"vpn":"an"}"#);
        assert_eq!(backups(&d).len(), 1);
    }

    #[test]
    fn nur_fuenf_neueste_sicherungen_bleiben() {
        let d = dir("alt");
        let p = d.join("config.json");
        for i in 0..7 {
            std::fs::write(d.join(format!("config.backup-2026-01-0{}T00-00-00.json", i + 1)), "{}").expect("w");
        }
        std::fs::write(&p, "{}").expect("w");
        run_config_migrations_at(&p, 1_797_000_000_000); // 2026-12-12 → neueste
        let b = backups(&d);
        assert_eq!(b.len(), 5, "{b:?}");
        assert!(b[0].starts_with("config.backup-2026-01-04") && b[4].starts_with("config.backup-2026-12-"), "{b:?}");
    }
}

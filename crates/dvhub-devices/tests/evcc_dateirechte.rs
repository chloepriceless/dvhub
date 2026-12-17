//! Nachprüfung s13/audit3: `evcc.yaml` trägt die Fahrzeug-Zugangsdaten (`vehicleEvcc.params`). Node
//! (`services/vehicle-evcc/index.js:275–278`) legt das Verzeichnis mit 0700 an und schreibt die Datei gleich mit 0600;
//! sie darf nie, auch nicht kurz, für andere lesbar sein, und das Verzeichnis nicht für andere zugänglich.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(unix)]

use dvhub_devices::vehicle_evcc::{EvccRunner, ProcessRunner};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

#[tokio::test]
async fn evcc_yaml_und_verzeichnis_nur_fuer_den_besitzer() {
    let dir = std::env::temp_dir().join(format!("dvhub-evcc-rechte-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = serde_json::json!({});
    lc.effective_config = serde_json::json!({});
    let ctx =
        dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::FakeClock::new(1_700_000_000_000)), dvhub_core::Paths::for_tests(dir.clone()));
    let runner = ProcessRunner::new(ctx, &dir, Some("/usr/bin/true".into()));
    let _ = runner.run("vehicle:\n  password: geheim\n").await.unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir.join("evcc")), 0o700, "Verzeichnis evcc");
    assert_eq!(mode(&dir.join("evcc/evcc.yaml")), 0o600, "evcc.yaml");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ausgabe über der Grenze wird beim Lesen verworfen; Ergebnis bleibt auf 256 KiB gekürzt, Exit-Code echt.
#[tokio::test]
async fn evcc_ausgabe_wird_beim_lesen_begrenzt() {
    let dir = std::env::temp_dir().join(format!("dvhub-evcc-ausgabe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let skript = dir.join("evcc-fake.sh");
    std::fs::write(&skript, "#!/bin/sh\nhead -c 3000000 /dev/zero | tr '\\0' x\nhead -c 3000000 /dev/zero | tr '\\0' y >&2\nexit 3\n")
        .unwrap();
    std::fs::set_permissions(&skript, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = serde_json::json!({});
    lc.effective_config = serde_json::json!({});
    let ctx =
        dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::FakeClock::new(1_700_000_000_000)), dvhub_core::Paths::for_tests(dir.clone()));
    let runner = ProcessRunner::new(ctx, &dir, Some(skript));
    let r = runner.run("vehicle: {}\n").await.unwrap();
    assert_eq!((r.code, r.out.len(), r.err.len()), (3, 256 * 1024, 256 * 1024));
    let _ = std::fs::remove_dir_all(&dir);
}

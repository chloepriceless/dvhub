//! Node `server.js:317–318`: `bootstrap.token` (Einmal-Token fürs Erst-Setup) wird mit
//! `writeFileSync(path, token + '\n', { mode: 0o600 })` angelegt, also nie für andere lesbar.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

#[test]
fn bootstrap_token_nur_fuer_den_besitzer() {
    let dir = std::env::temp_dir().join(format!("dvhub-bootstrap-rechte-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = serde_json::json!({});
    lc.effective_config = serde_json::json!({});
    let ctx =
        dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::FakeClock::new(1_700_000_000_000)), dvhub_core::Paths::for_tests(dir.clone()));
    if std::env::var_os("DV_DATA_DIR").is_some() {
        return; // der Pfad käme aus der Umgebung, nicht aus dem Testordner
    }
    let p = dvhub_api::setup::ensure_bootstrap_token(&ctx).expect("Token angelegt");
    assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    let t = std::fs::read_to_string(&p).unwrap();
    assert_eq!(t.len(), 49, "24 Byte hex + Zeilenende: {t:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

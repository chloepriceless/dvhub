//! Lässt sich die Kopplungsdatei beim Trennen nicht löschen, meldet die API einen Fehler und die
//! Kopplung ist im Speicher trotzdem gesperrt (kein Poll, keine Kommandos mehr).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use dvhub_ops::installer_client;
use dvhub_ops::installer_poller::InstallerPoller;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn trennen_ohne_loeschen_sperrt_im_speicher_und_meldet_fehler() {
    let dir = std::env::temp_dir().join(format!("dvhub-betrieb-trennung-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("appliance-id"), "appliance-x").unwrap();
    let cfg = json!({ "apiToken": "t", "installerPortal": { "enabled": true } });
    let mut l = empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(1_735_689_600_000)), Paths::for_tests(&dir));
    let sc = json!({ "portalUrl": "http://127.0.0.1:9/portal", "applianceToken": "tok-1", "approved": true });
    std::fs::write(dir.join("installer-portal-client.json"), sc.to_string()).unwrap();
    // Löschen scheitert (wie auf vollem/schreibgeschütztem Datenträger; im Container läuft der Test als root).
    let r = installer_client::disconnect_with(&ctx, |_| false);
    assert_eq!(r, json!({ "ok": false, "error": "disconnect_not_persisted" }));
    assert!(dir.join("installer-portal-client.json").exists(), "Datei blieb liegen");
    let poll = InstallerPoller::default().poll_once(&ctx).await;
    assert_eq!(poll, json!({ "skipped": true, "reason": "revoked" }), "gekappte Kopplung darf nicht mehr pollen");
    let _ = std::fs::remove_dir_all(&dir);
}

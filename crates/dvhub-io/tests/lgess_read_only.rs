//! Nur-Lesen-Modus: der LG-Schreibbefehl geht nie hinaus (eigene Testdatei, weil der Schalter für den Prozess gilt).
#![allow(clippy::unwrap_used)]

use dvhub_io::lgess::client::{BattSettings, ErrorKind, LgEssClient, LgEssConfig, Secret};
use dvhub_io::lgess::sim::{self, SimState};
use std::time::Duration;

#[tokio::test]
async fn lese_modus_sperrt_den_http_write() {
    dvhub_io::guard::force_read_only();
    let s = sim::start(SimState::default()).await.unwrap();
    let c = LgEssClient::new(LgEssConfig {
        host: "127.0.0.1".into(),
        port: s.addr.port(),
        password: Secret::new("example-lg-pw-0a1b"),
        timeout: Duration::from_millis(1500),
        pin: None,
        pin_store: None,
    });
    let e = c.set_batt(&BattSettings { backup_mode: true, backup_soc: 95, auto_charge: true }).await.unwrap_err();
    assert_eq!((e.kind, e.maybe_sent), (ErrorKind::ReadOnly, false));
    assert_eq!(s.lock().connections, 0, "nicht einmal verbunden");
    assert!(dvhub_io::guard::blocked_write_count() >= 1);
    // Lesen (mit Anmeldung) bleibt möglich.
    assert_eq!(c.read_batt().await.unwrap().backup_soc, 20);
    assert!(s.lock().sets.is_empty());
}

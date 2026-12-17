//! Abmelden gegen laufende Speicherversuche (Poll, Kopplung): nach `disconnect` darf die Kopplungsdatei nie wieder
//! auftauchen. Node ist einfädig (Prüfung und Schreiben nicht trennbar); Rust läuft mit mehreren Arbeitern.

use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use dvhub_ops::installer_client;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abmelden_wird_nicht_zurueckgeschrieben() {
    for round in 0..40 {
        let d = std::env::temp_dir().join(format!("dvhub-client-race-{}-{round}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("dir");
        let ctx = Ctx::for_tests(
            empty_config(d.join("config.json").to_str().expect("p")),
            Arc::new(FakeClock::new(1_735_689_600_000)),
            Paths::for_tests(&d),
        );
        let mut sc = Map::new();
        sc.insert("portalUrl".into(), json!("http://127.0.0.1:1/portal"));
        sc.insert("applianceToken".into(), json!("tok"));
        installer_client::save_sidecar(&d, &sc).expect("save");
        let g = installer_client::generation();
        let stop = Arc::new(AtomicBool::new(false));
        let threads: Vec<_> = (0..3)
            .map(|_| {
                let (ctx, sc, stop) = (ctx.clone(), sc.clone(), stop.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        installer_client::try_save_sidecar_if(&ctx, &sc, &|| installer_client::generation() == g);
                    }
                })
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let r = installer_client::disconnect(&ctx);
        assert_eq!(r["ok"], Value::Bool(true));
        stop.store(true, Ordering::Relaxed);
        for t in threads {
            t.join().expect("join");
        }
        assert!(installer_client::load_sidecar(&d).is_none(), "Runde {round}: Kopplungsdatei nach dem Abmelden wieder da");
        let _ = std::fs::remove_dir_all(&d);
    }
}

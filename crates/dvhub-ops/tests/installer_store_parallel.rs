//! Gleichzeitige Zugriffe auf den Installateurs-Speicher (Node ist einfädig, Rust läuft mit mehreren Arbeitern):
//! ein Sitzungs-`touch` darf einen Widerruf nie rückgängig machen, und paralleles Speichern darf die Datei nie
//! leer oder halb zurücklassen.

use dvhub_ops::installer_store as st;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-inst-par-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("dir");
    d
}

fn active(id: &str) -> Value {
    json!({ "id": id, "status": "active", "sessionGen": 0, "name": id, "certPem": "x", "createdAt": "2026-01-01T00:00:00.000Z" })
}

#[test]
fn touch_hebt_widerruf_nicht_auf() {
    for round in 0..30 {
        let d = dir(&format!("t{round}"));
        let ids: Vec<String> = (0..4).map(|i| format!("{:016x}", 0xabc0_0000_0000_0000u64 + i)).collect();
        st::save(&d, &ids.iter().map(|i| active(i)).collect::<Vec<_>>()).expect("save");
        let stop = Arc::new(AtomicBool::new(false));
        let toucher: Vec<_> = (0..3)
            .map(|_| {
                let (d, ids, stop) = (d.clone(), ids.clone(), stop.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        for i in &ids {
                            st::touch(&d, 1_000, i);
                        }
                    }
                })
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(3));
        for i in &ids {
            st::revoke(&d, 2_000, &json!(i)).expect("revoke");
        }
        stop.store(true, Ordering::Relaxed);
        for t in toucher {
            t.join().expect("join");
        }
        let all = st::load(&d);
        assert_eq!(all.len(), 4, "Runde {round}: Speicher unvollständig");
        for i in &all {
            assert_eq!(i["status"], "revoked", "Runde {round}: Widerruf überschrieben: {i}");
            assert_eq!(i["sessionGen"], 1, "Runde {round}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

//! Befund P1 18-lesen-sungrow: der SoC-Schutz des Masters überlebt eine Konfig-Speicherung (neuer Poller) samt Zeitbasis.
//! Ein Sprung bleibt fünf Messungen **und** fünf Minuten unsicher und gilt dann, egal wie lange der Prozess schon läuft.

use dvhub_config::EffectiveConfig;
use dvhub_drivers::plan::build_plan;
use dvhub_drivers::poller::{Poller, RegisterSource};
use dvhub_drivers::sungrow::{SocGuard, wire};
use dvhub_io::modbus::ReadRequest;
use dvhub_types::{Clock, FakeClock};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

/// Liefert am SoC-Register (13023) den eingestellten Wert in 0,1 %, sonst 0.
#[derive(Clone)]
struct Wr(Arc<AtomicU16>);

impl RegisterSource for Wr {
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let (soc, von) = (self.0.load(Ordering::SeqCst), req.address);
        let r = (0..req.quantity).map(|i| if von + i == wire(13023) { soc } else { 0 }).collect();
        async move { Ok(r) }
    }
}

fn cfg() -> EffectiveConfig {
    let mut p: Value = serde_json::from_str(include_str!("../../../testdata/hersteller/sungrow.json")).expect("Profil");
    p["manufacturer"] = json!("sungrow");
    p["victron"]["host"] = json!("192.0.2.1");
    p["sungrow"] = json!({"secondInverter": {"host": "192.0.2.2", "aggregateTelemetry": true}});
    let conn = json!({"host": "192.0.2.1", "port": 502, "unitId": 1, "timeoutMs": 1000});
    let setzen = |v: &mut Value| v.as_object_mut().expect("Objekt").extend(conn.as_object().expect("o").clone());
    p["points"].as_object_mut().expect("Punkte").values_mut().for_each(setzen);
    setzen(&mut p["meter"]);
    EffectiveConfig::new(p)
}

#[tokio::test]
async fn sprung_bleibt_ueber_den_neuaufbau_unsicher_und_wird_bestaetigt() {
    let clock = FakeClock::new(1_000_000);
    let soc = Arc::new(AtomicU16::new(100));
    let (guard, base): (Arc<Mutex<SocGuard>>, _) = (Arc::default(), clock.mono());
    let bauen = || {
        let mut p = Poller::new(build_plan(&cfg()).expect("plan"), Wr(soc.clone()), clock.clone());
        p.share_soc_guard(guard.clone(), base);
        p
    };
    let mut alt = bauen();
    clock.advance(10 * 3_600_000);
    alt.poll_once().await;
    assert_eq!(alt.victron.values["soc"], Some(10.0));
    soc.store(900, Ordering::SeqCst);
    clock.advance(2_000);
    alt.poll_once().await;
    assert_eq!(alt.victron.values["soc"], Some(10.0), "Sprung 10 → 90 % wird gehalten");

    // Konfig gespeichert: neuer Poller, derselbe Zustand.
    let mut neu = bauen();
    for _ in 0..4 {
        clock.advance(60_000);
        neu.poll_once().await;
        assert_eq!(neu.victron.values["soc"], Some(10.0), "noch nicht fünf Minuten bestätigt");
    }
    clock.advance(62_000);
    neu.poll_once().await;
    assert_eq!(neu.victron.values["soc"], Some(90.0), "nach fünf Minuten bestätigt");
}

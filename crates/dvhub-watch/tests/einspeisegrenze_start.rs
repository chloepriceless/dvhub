//! Feste Einspeisegrenze beim Start: Der Dienst läuft in der Sicherungsphase und taktet sofort, der Schreibweg des
//! Regeltakts (Port `dv_feed_in_limit`) kommt erst später. Ein Takt ohne Schreibweg darf die Grenze nicht als
//! „geschrieben“ vormerken – sonst sähe der Begrenzer später „unverändert“ und schriebe sie nie.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::ports::{DvFeedInLimit, PortResult};
use dvhub_core::service::Service;
use dvhub_core::{Ctx, FakeClock};
use dvhub_watch::betrieb::FeedInCapService;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Aufnahme(Mutex<Vec<Option<f64>>>);

#[async_trait::async_trait]
impl DvFeedInLimit for Aufnahme {
    async fn apply(&self, limit_w: Option<f64>, _v: dvhub_core::ports::StillValid) -> PortResult<()> {
        self.0.lock().unwrap().push(limit_w);
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn grenze_wird_nach_dem_einsetzen_des_schreibwegs_geschrieben() {
    let dir = std::env::temp_dir().join(format!("dvhub-watch-start-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let cfg = json!({
        "feedInCap": {"mode": "watts", "watts": 6000},
        "victron": {"transport": "modbus"},
        "controlWrite": {"dvFeedInLimitW": {"enabled": true}}
    });
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg;
    let ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(1_794_996_000_000)), dvhub_core::paths::Paths::for_tests(&dir));
    Arc::new(FeedInCapService).start(ctx.clone()).await.expect("Start");
    // Erster Takt sofort: noch kein Schreibweg (Regeltakt startet später).
    tokio::time::sleep(Duration::from_millis(100)).await;
    let rec = Arc::new(Aufnahme::default());
    ctx.ports.dv_feed_in_limit.install(rec.clone());
    // Nächste Takte (alle 5 s).
    tokio::time::sleep(Duration::from_secs(12)).await;
    let w = rec.0.lock().unwrap().clone();
    assert!(w.contains(&Some(6000.0)), "Grenze wurde nie geschrieben: {w:?}");
}

/// GX mit einem Register 2706 (Skala 100), das ein anderer verstellt hat.
struct Gx(Mutex<(u16, Vec<dvhub_core::ports::RegisterReadRequest>)>);

#[async_trait::async_trait]
impl dvhub_core::ports::RegisterRead for Gx {
    async fn read(&self, req: dvhub_core::ports::RegisterReadRequest) -> PortResult<Vec<u16>> {
        let mut g = self.0.lock().unwrap();
        g.1.push(req);
        Ok(vec![g.0])
    }
}

fn anlage(name: &str) -> (Ctx, FakeClock) {
    let dir = std::env::temp_dir().join(format!("dvhub-watch-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let cfg = json!({
        "feedInCap": {"mode": "watts", "watts": 6000},
        "victron": {"transport": "modbus", "host": "127.0.0.1", "port": 502, "unitId": 100},
        "controlWrite": {"dvFeedInLimitW": {"enabled": true, "host": "127.0.0.1", "port": 502, "unitId": 100, "address": 2706, "scale": 100}}
    });
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg;
    let clock = FakeClock::new(1_794_996_000_000);
    (Ctx::for_tests(lc, Arc::new(clock.clone()), dvhub_core::paths::Paths::for_tests(&dir)), clock)
}

async fn vor(clock: &FakeClock, s: u64) {
    for _ in 0..s / 5 {
        clock.advance(5000);
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Grenze am GX verstellt oder GX getauscht → Rücklesung beim ersten Takt und alle zehn Minuten, bei
/// Abweichung neu schreiben (Node `readbackNative`).
#[tokio::test(start_paused = true)]
async fn verstellte_geraetegrenze_wird_erkannt_und_neu_geschrieben() {
    let (ctx, clock) = anlage("ruecklesen");
    let rec = Arc::new(Aufnahme::default());
    ctx.ports.dv_feed_in_limit.install(rec.clone());
    let gx = Arc::new(Gx(Mutex::new((60, vec![]))));
    Arc::new(FeedInCapService).start(ctx.clone()).await.expect("Start");
    // Wie im Betrieb: der erste Takt läuft, bevor der Poller seinen Lese-Port einsetzt; er verbraucht die Frist nicht.
    tokio::time::sleep(Duration::from_millis(100)).await;
    ctx.ports.register_read.install(gx.clone());
    vor(&clock, 20).await;
    assert_eq!(gx.0.lock().unwrap().1.len(), 1, "Rücklesung, sobald der Lese-Port da ist");
    {
        let g = gx.0.lock().unwrap();
        assert_eq!((g.1[0].fc, g.1[0].address, g.1[0].quantity, g.1[0].unit_id), (3, 2706, 1, Some(100)));
    }
    assert_eq!(*rec.0.lock().unwrap(), vec![Some(6000.0)], "Gerät passt: kein zweiter Write");
    gx.0.lock().unwrap().0 = 1000; // am GX auf 100 kW gestellt
    vor(&clock, 610).await;
    assert_eq!(*rec.0.lock().unwrap(), vec![Some(6000.0), Some(6000.0)]);
    assert!(ctx.events.recent(100).iter().any(|e| e.event == "feed_in_cap_readback_mismatch"));
}

/// Länger als 60 s über der Grenze → Warnung mit dem gemessenen Export aus `state.victron.gridExportW`.
#[tokio::test(start_paused = true)]
async fn ueberschreitung_wird_mit_dem_gemessenen_export_gemeldet() {
    use dvhub_core::state::Slice;
    let (ctx, clock) = anlage("ueberschreitung");
    ctx.ports.dv_feed_in_limit.install(Arc::new(Aufnahme::default()));
    let meter = ctx.state.writer(Slice::Meter).expect("Zähler");
    let victron = ctx.state.writer(Slice::Victron).expect("Victron");
    victron.set(json!({"gridExportW": 7000, "gridImportW": 0}));
    meter.set(json!({"ok": true, "updatedAt": dvhub_types::Clock::now_ms(&clock)}));
    Arc::new(FeedInCapService).start(ctx.clone()).await.expect("Start");
    for _ in 0..16 {
        vor(&clock, 5).await;
        meter.set(json!({"ok": true, "updatedAt": dvhub_types::Clock::now_ms(&clock)}));
    }
    let e: Vec<_> = ctx.events.recent(200).into_iter().filter(|e| e.event == "feed_in_cap_exceeded").collect();
    assert_eq!(e.len(), 1, "eine Meldung");
    assert_eq!(e[0].details["lastW"], 7000);
}

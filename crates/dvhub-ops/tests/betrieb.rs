//! Uhrprüfung und Speicher-Beobachtung wie Node (`test/clock-check.test.js`, `test/memory-watch.test.js`).

use async_trait::async_trait;
use dvhub_core::state::Slice;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::clock_check::{ClockCheck, SntpQuery};
use dvhub_ops::memory_watch::{MemoryWatch, track_request};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct Q(Mutex<VecDeque<Result<(f64, f64), String>>>, Mutex<Vec<String>>);
#[async_trait]
impl SntpQuery for Q {
    async fn query(&self, server: &str) -> Result<(f64, f64), String> {
        self.1.lock().expect("l").push(server.into());
        self.0.lock().expect("l").pop_front().unwrap_or_else(|| Err("timeout".into()))
    }
}

fn mk(cfg: Value) -> (Ctx, Arc<FakeClock>) {
    let mut l = dvhub_core::empty_config("/x/config.json");
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let c = Arc::new(FakeClock::new(1_796_724_000_000));
    (Ctx::for_tests(l, c.clone(), Paths::for_tests("/x")), c)
}

#[tokio::test]
async fn uhrpruefung_wie_node() {
    let (ctx, _) = mk(json!({ "clockCheck": { "server": " ntp.example ", "warnOffsetMs": 3000 } }));
    let q = Arc::new(Q(
        Mutex::new(VecDeque::from(vec![Ok((3200.4, 12.6)), Ok((3500.0, 1.0)), Err("timeout".into()), Ok((2500.0, 3.0))])),
        Mutex::new(vec![]),
    ));
    let cc = ClockCheck::new(ctx.clone(), q.clone());
    let v = cc.check().await;
    assert_eq!(
        v,
        json!({ "enabled": true, "ok": false, "offsetMs": 3200, "delayMs": 13, "server": "ntp.example", "checkedAt": 1_796_724_000_000_i64, "error": null })
    );
    assert_eq!(*ctx.state.get(Slice::Clock), v);
    cc.check().await;
    let warns = ctx.events.recent(50).iter().filter(|e| e.event == "clock_offset_warning").count();
    assert_eq!(warns, 1, "Warnung nur einmal je Abweichung");
    let e = cc.check().await;
    assert_eq!(
        (e["ok"].clone(), e["offsetMs"].clone(), e["error"].clone()),
        (json!(false), json!(3500), json!("timeout")),
        "Fehler behält den letzten Stand"
    );
    let ok = cc.check().await;
    assert_eq!(ok["ok"], true, "2,5 s liegt unter der eingestellten Grenze 3 s");
    let ev: Vec<String> = ctx.events.recent(50).iter().map(|e| e.event.clone()).collect();
    assert_eq!(ev, ["clock_check", "clock_offset_warning", "clock_check", "clock_check", "clock_offset_ok"]);
    let first = ctx.events.recent(50)[0].details.clone();
    assert_eq!(first, json!({ "offsetMs": 3200, "offsetSec": 3.2, "delayMs": 13, "server": "ntp.example", "ok": false }));
    assert_eq!(q.1.lock().expect("l")[0], "ntp.example");

    // Ausgeschaltet; ohne Server die Vorgabe; erster Fehler mit ok: null.
    let (ctx2, _) = mk(json!({ "clockCheck": { "enabled": false } }));
    assert_eq!(ClockCheck::new(ctx2, q.clone()).check().await, json!({ "enabled": false }));
    let (ctx3, _) = mk(json!({}));
    let v = ClockCheck::new(ctx3, q.clone()).check().await;
    assert_eq!((v["server"].clone(), v["ok"].clone(), v["error"].clone()), (json!("pool.ntp.org"), Value::Null, json!("timeout")));
}

#[tokio::test]
async fn speicher_spitzen_wie_node() {
    let (ctx, clock) = mk(json!({}));
    let seq = Arc::new(Mutex::new(VecDeque::from(vec![100u64, 190, 185, 500, 520, 450])));
    let s2 = seq.clone();
    let mw = MemoryWatch::new(ctx.clone(), Box::new(move || s2.lock().expect("l").pop_front().map(|mb| mb * 1_048_576)));
    let _t = track_request("POST", "/api/history/export", 1_796_724_000_000);
    assert!(mw.sample().is_none(), "Grundwert");
    clock.advance(5000);
    let e = mw.sample().expect("Sprung 90 MB");
    assert_eq!((e["rssMb"].clone(), e["jumpMb"].clone()), (json!(190), json!(90)));
    assert_eq!(e["requests"][0]["path"], "/api/history/export");
    clock.advance(5000);
    assert!(mw.sample().is_none(), "kein Sprung");
    clock.advance(5000);
    assert!(mw.sample().is_some(), "über 400 MB");
    clock.advance(5000);
    assert!(mw.sample().is_some(), "binnen einer Minute, aber mehr");
    clock.advance(5000);
    assert!(mw.sample().is_none(), "binnen einer Minute und nicht mehr");
    assert_eq!(mw.peak()["rssMb"], 520);
    assert_eq!(ctx.events.recent(10).iter().filter(|e| e.event == "memory_spike").count(), 3);
}

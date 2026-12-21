//! `apply_ev_config_patch` (Node `control-commands.js#applyEvConfigPatch` @84694cce) gegen die Node-Ausgabe in
//! `fixtures/apply-ev-config-patch.json` (erzeugt mit `fixtures/apply-ev-config-patch.mjs`, Node 22, 08.12.).
//! Die Pro-Routen lassen sich in der Bank ohne Lizenz nicht treiben; das hier prüft die Kernlogik dahinter.

use async_trait::async_trait;
use dvhub_core::ports::{ConfigWriter, EosReplan};
use dvhub_core::{Ctx, Paths, empty_config};
use dvhub_ev::routes::apply_ev_config_patch;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

struct Writer {
    fail: bool,
    saved: Mutex<Vec<Value>>,
}

#[async_trait]
impl ConfigWriter for Writer {
    async fn save_and_apply(&self, _ctx: &Ctx, next: Value) -> Result<Value, String> {
        if self.fail {
            return Err("kaputt".into());
        }
        self.saved.lock().expect("lock").push(next.clone());
        Ok(next)
    }
}

#[derive(Default)]
struct Replan(Mutex<Vec<String>>);
impl EosReplan for Replan {
    fn request_replan(&self, reason: &str) {
        self.0.lock().expect("lock").push(reason.into());
    }
}

fn raw() -> Value {
    json!({ "optimizer": { "evDepartureEnabled": true, "evCapacityWh": 60000, "evWeeklyDepartures": [
        { "day": 1, "departure": "07:00", "minSocPct": 70, "tripSocPct": 15, "homeFrom": "", "homeFromPrevDay": false }] }, "other": 1 })
}

#[tokio::test]
async fn apply_ev_config_patch_wie_node() {
    let want: Value = serde_json::from_str(include_str!("fixtures/apply-ev-config-patch.json")).expect("fixture");
    let cases = [
        ("leer", json!({}), false),
        ("optimizeEv", json!({ "optimizeEv": "yes", "onlyWhenPlugged": true }), false),
        ("zeit_falsch", json!({ "departure": { "time": "25:00" } }), false),
        ("abfahrt", json!({ "departure": { "enabled": true, "time": "06:45", "days": [1, 3] } }), false),
        (
            "woche",
            json!({ "departure": { "weeklyDepartures": [{ "day": 2, "departure": "06:00", "minSocPct": 50, "tripSocPct": 20 }] } }),
            false,
        ),
        ("nurStecker", json!({ "onlyWhenPlugged": false }), false),
        ("fehler", json!({ "optimizeEv": true }), true),
    ];
    let dir = std::env::temp_dir().join(format!("dvhub-ev-routes-{}", std::process::id()));
    for (name, body, fail) in cases {
        let mut cfg = empty_config(dir.join("config.json"));
        cfg.raw_config = raw();
        // 08.12.2026 12:00 UTC (Node lief mit Date.now() am selben Tag; nur Einmal-Ziele hängen an der Uhr).
        let ctx = Ctx::for_tests(cfg, Arc::new(FakeClock::new(1_796_731_200_000)), Paths::for_tests(&dir));
        let writer = Arc::new(Writer { fail, saved: Mutex::new(Vec::new()) });
        let replan = Arc::new(Replan::default());
        ctx.ports.config_writer.install(writer.clone());
        ctx.ports.eos_replan.install(replan.clone());
        let (status, payload) = apply_ev_config_patch(&ctx, &body, None).await;
        let w = &want[name];
        // Node `{ok, status, …}` → Rust (Status, Rest).
        let mut r = w["r"].clone();
        let st = r.as_object_mut().and_then(|o| o.remove("status")).and_then(|s| s.as_u64()).expect("status");
        assert_eq!(u64::from(status.as_u16()), st, "{name}");
        assert_eq!(payload, r, "{name}");
        assert_eq!(json!(*writer.saved.lock().expect("lock")), w["saved"], "{name}: gespeichert");
        let log: Vec<Value> = ctx.events.recent(10).into_iter().map(|e| json!([e.event, e.details])).collect();
        assert_eq!(json!(log), w["log"], "{name}: Protokoll");
        let replans = replan.0.lock().expect("lock").clone();
        assert_eq!(json!(replans), w["replan"], "{name}: Neuplan");
    }
}

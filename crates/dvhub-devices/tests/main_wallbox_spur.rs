//! Nachweis H: Hauptwallbox (Zustand, Ladepunkte, Moduswechsel durch die Brücke) gegen die Aufnahme aus Node @84694cce
//! (`tools/main-wallbox-referenz.mjs`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use async_trait::async_trait;
use common::{FakeIo, norm};
use dvhub_devices::evcc_integration::EvccApi;
use dvhub_devices::wallbox_charger_status::ChargerStatusView;
use dvhub_devices::wallbox_io::{Charger, ChargerRef, Io};
use dvhub_devices::wallbox_main_wallbox::{EvccBridgePort, EvccModeCommand, MainWallbox, MainWallboxDeps};
use dvhub_devices::wallbox_steps::StepOpts;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<Value>>>;

struct Evcc(Vec<Value>, Calls);
#[async_trait]
impl EvccApi for Evcc {
    fn status(&self) -> Value {
        Value::Null
    }
    fn loadpoints(&self) -> Vec<Value> {
        self.0.clone()
    }
    async fn set_mode(&self, lp: i64, mode: &str) -> Value {
        self.1.lock().unwrap().push(json!(["evcc", lp, mode]));
        json!({"ok": true, "lp": lp, "m": mode})
    }
    async fn set_max_current(&self, _: i64, _: f64) -> Value {
        unreachable!()
    }
    async fn set_phases(&self, _: i64, _: f64) -> Value {
        unreachable!()
    }
    async fn refresh(&self) -> bool {
        false
    }
}

struct Status(Option<Value>, Value);
impl ChargerStatusView for Status {
    fn fresh(&self) -> Option<Value> {
        self.0.clone()
    }
    fn raw(&self) -> Value {
        self.1.clone()
    }
}

struct Bridge(Calls);
#[async_trait]
impl EvccBridgePort for Bridge {
    async fn manual_mode(&self, mode: &str, loadpoint: Option<i64>, command: EvccModeCommand) -> Value {
        self.0.lock().unwrap().push(json!(["bridge", mode, loadpoint]));
        command(StepOpts { limited: true, ..StepOpts::default() }).await
    }
}

struct Box1(bool, Calls);
#[async_trait]
impl Charger for Box1 {
    fn kind(&self) -> &'static str {
        "test"
    }
    fn is_configured(&self) -> bool {
        self.0
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        let o = if o.limited { json!({"limited": true}) } else { Value::Null };
        self.1.lock().unwrap().push(json!(["charge", a, o]));
        json!({"ok": true, "a": a})
    }
    async fn stop(&self, _: &StepOpts) -> Value {
        self.1.lock().unwrap().push(json!(["stop"]));
        json!({"ok": true})
    }
    async fn release(&self) -> Value {
        self.1.lock().unwrap().push(json!(["release"]));
        json!({"ok": true})
    }
    async fn status(&self, _: bool) -> Value {
        Value::Null
    }
}

#[tokio::test]
async fn hauptwallbox_wie_node() {
    let mut fails = Vec::new();
    for line in include_str!("data/main-wallbox-84694cce.jsonl").lines() {
        let s: Value = serde_json::from_str(line).unwrap();
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let cfg = s["cfg"].clone();
        let lps = s["lps"].as_array().cloned().unwrap_or_default();
        let adapter: ChargerRef = Arc::new(Box1(s["unconfigured"] != json!(true), Arc::clone(&calls)));
        let io: Io = Arc::new(FakeIo::new(&json!({})));
        let mw = MainWallbox::new(MainWallboxDeps {
            cfg: Arc::new(move || cfg.clone()),
            evcc: Some(Arc::new(Evcc(lps, Arc::clone(&calls)))),
            charger_status: Some(Arc::new(Status(s.get("fresh").cloned(), s.get("raw").cloned().unwrap_or(Value::Null)))),
            get_adapter: Arc::new(move |_| Some(Arc::clone(&adapter))),
            get_bridge: {
                let c = Arc::clone(&calls);
                Arc::new(move || Some(Arc::new(Bridge(Arc::clone(&c))) as Arc<dyn EvccBridgePort>))
            },
            io,
            unsupported_profiles: Arc::new(|| None),
        });
        let mut modes = Vec::new();
        for m in s["modes"].as_array().unwrap() {
            calls.lock().unwrap().clear();
            let lp = m.get(1).and_then(Value::as_f64);
            let r = mw.set_mode(m[0].as_str().unwrap(), lp).await;
            modes.push(json!({"m": m[0], "lp": m.get(1).cloned().unwrap_or(Value::Null), "r": r, "calls": calls.lock().unwrap().clone()}));
        }
        let got = json!({"name": s["name"], "state": mw.state(), "loadpoints": mw.loadpoints(), "modes": modes});
        for k in ["state", "loadpoints", "modes"] {
            if norm(&got[k]) != norm(&s["out"][k]) {
                fails.push(format!("{} {k}:\n  rust {}\n  node {}", s["name"], got[k], s["out"][k]));
            }
        }
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

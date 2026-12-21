//! §14a im Prozess mit allen Nachbarn über die Ports (`CtrlView`, `EebusPort`, `WallboxPort`,
//! `MqttHubPort`). Soll aus Node `createParagraph14aService` @84694cce mit denselben Nachbarn
//! (`tools/p14a-ports-probe.mjs` → `tests/data/p14a/ports.json`): `update()`, Relais meldet „1“, Brücken-Takt und
//! `limitsChanged` (wirft „Box weg“) abwarten; danach Übersicht, Protokoll, Aufrufe der Nachbarn und die
//! Regeltakt-Werte (`p14aBatteryGridW`, `p14aWallboxCapW`) gleich. Die Akku-Hilfe ist in der Sonde ein Victron, der die
//! Deckung annimmt – wie der Netzanschluss-Wächter der Rust-Schale bei dieser Konfig.

use async_trait::async_trait;
use dvhub_core::ports::{
    AppliedLimit, CtrlView, EebusDevice, EebusLimits, EebusPort, MqttHandler, MqttHubPort, PortError, PortResult, WallboxPort,
    WallboxStatus,
};
use dvhub_core::{Ctx, Paths, Slice};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn soll() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/p14a/ports.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("ports.json")).expect("JSON")
}

type Calls = Arc<Mutex<Vec<Value>>>;

struct Eebus(Value, Calls);
#[async_trait]
impl EebusPort for Eebus {
    fn limits(&self) -> EebusLimits {
        EebusLimits::default()
    }
    fn devices(&self) -> Vec<EebusDevice> {
        Vec::new()
    }
    async fn set_device_limit(&self, _ski: &str, _w: Option<f64>) -> PortResult<()> {
        Ok(())
    }
    fn consumption_devices(&self) -> Vec<Value> {
        self.0["devices"].as_array().cloned().unwrap_or_default()
    }
    fn lost_consumption_devices(&self) -> Vec<Value> {
        self.0["lost"].as_array().cloned().unwrap_or_default()
    }
    fn apply_consumption_shares(&self, shares: &Value, until_ms: Option<i64>, until_by_id: &Value) {
        self.1.lock().expect("calls").push(json!(["apply", shares, until_ms, until_by_id]));
    }
    fn control_issues(&self) -> Vec<Value> {
        self.0["issues"].as_array().cloned().unwrap_or_default()
    }
}

struct Box_(Value, Calls);
#[async_trait]
impl WallboxPort for Box_ {
    fn list(&self) -> Vec<WallboxStatus> {
        Vec::new()
    }
    async fn set_limit(&self, _id: &str, _w: Option<f64>, _r: &str) -> PortResult<AppliedLimit> {
        Err(PortError::NotYet("x"))
    }
    fn has_evcc_bridge(&self) -> bool {
        true
    }
    fn grid_cap_bound_w(&self) -> Option<f64> {
        Some(4200.0)
    }
    fn charger_steerable(&self) -> Option<bool> {
        Some(true)
    }
    async fn tick(&self) {
        self.1.lock().expect("calls").push(json!(["tick"]));
    }
    async fn limits_changed(&self) -> PortResult<()> {
        self.1.lock().expect("calls").push(json!(["limits"]));
        Err(PortError::Other("Box weg".into()))
    }
    /// Form wie der echte Port (`dvhub-devices/src/wallbox_port.rs`): beide Quellen nebeneinander.
    fn status_json(&self) -> Value {
        json!({"evcc": self.0["evcc"], "charger": null})
    }
}

struct Hub(Calls, Arc<Mutex<Option<MqttHandler>>>);
#[async_trait]
impl MqttHubPort for Hub {
    fn subscribe(&self, pattern: &str, handler: MqttHandler) -> u64 {
        self.0.lock().expect("calls").push(json!(["subscribe", pattern]));
        *self.1.lock().expect("h") = Some(handler);
        1
    }
}

struct Ctrl(Value);
impl CtrlView for Ctrl {
    fn get(&self, key: &str) -> Option<Value> {
        self.0.get(key).cloned()
    }
}

async fn ruhe() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn alle_nachbarn_wie_node() {
    let w = soll();
    let t = w["T"].as_i64().expect("T");
    let dir = std::env::temp_dir().join(format!("p04-p14a-ports-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = w["cfg"].clone();
    c.effective_config = w["cfg"].clone();
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(t)), Paths::for_tests(&dir));
    ctx.state.writer(Slice::Victron).expect("victron").set(json!({"batteryPowerW": -1500}));
    ctx.state.writer(Slice::Meter).expect("meter").set(json!({"ok": true, "updatedAt": t - 1000, "grid_total_w": 2500}));
    let calls: Calls = Arc::default();
    let handler = Arc::new(Mutex::new(None));
    ctx.ports.eebus.install(Arc::new(Eebus(w.clone(), Arc::clone(&calls))));
    ctx.ports.wallbox.install(Arc::new(Box_(w.clone(), Arc::clone(&calls))));
    ctx.ports.mqtt_hub.install(Arc::new(Hub(Arc::clone(&calls), Arc::clone(&handler))));
    ctx.ports.ctrl_view.install(Arc::new(Ctrl(w["ctrl"].clone())));
    let _ = dvhub_grid::services(&ctx);
    let rt = Arc::clone(&dvhub_grid::netz::lookup(&ctx).expect("Dienst").p14a);
    rt.update(&ctx);
    ruhe().await;
    let h = handler.lock().expect("h").clone().expect("abonniert");
    h("box/relay", b"1", false);
    ruhe().await;
    ruhe().await;

    assert_eq!(rt.summary(&ctx), w["summary"], "Übersicht");
    // Die Akku-Hilfe geht in Rust an den echten Netzanschluss-Wächter (Ergebnis steht in der Übersicht).
    let want_calls: Vec<Value> = w["calls"].as_array().expect("calls").iter().filter(|c| c[0] != json!("assist")).cloned().collect();
    assert_eq!(Value::Array(calls.lock().expect("calls").clone()), Value::Array(want_calls), "Aufrufe der Nachbarn");
    let logs: Vec<Value> = ctx
        .events
        .recent(100)
        .into_iter()
        .filter(|e| e.event.starts_with("paragraph14a_"))
        .map(|e| {
            let lvl = match e.severity {
                dvhub_core::Severity::Warn => json!("warn"),
                dvhub_core::Severity::Error => json!("error"),
                _ => Value::Null,
            };
            json!([e.event, e.details, lvl])
        })
        .collect();
    assert_eq!(Value::Array(logs), w["logs"], "Protokoll");
    assert_eq!(rt.battery_grid_w(), w["out"]["p14aBatteryGridW"].as_f64());
    assert_eq!(rt.wallbox_cap_w(), w["out"]["p14aWallboxCapW"].as_f64());
}

/// Das Relais meldet kurz hintereinander „frei“ und „Dimmung“: es gilt die zuletzt empfangene Nachricht, auch im
/// Speicher (Node verarbeitet jede synchron, `services/paragraph14a/index.js:353–371`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relais_nachrichten_in_empfangsreihenfolge() {
    let w = soll();
    let dir = std::env::temp_dir().join(format!("p04-p14a-relais-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = w["cfg"].clone();
    c.effective_config = w["cfg"].clone();
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(w["T"].as_i64().expect("T"))), Paths::for_tests(&dir));
    let calls: Calls = Arc::default();
    let handler = Arc::new(Mutex::new(None));
    ctx.ports.mqtt_hub.install(Arc::new(Hub(Arc::clone(&calls), Arc::clone(&handler))));
    let _ = dvhub_grid::services(&ctx);
    let rt = Arc::clone(&dvhub_grid::netz::lookup(&ctx).expect("Dienst").p14a);
    rt.update(&ctx);
    let h = handler.lock().expect("h").clone().expect("abonniert");
    for i in 0..300 {
        h("box/relay", b"0", false);
        h("box/relay", b"1", false);
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        for _ in 0..200 {
            if rt.summary(&ctx)["relay"]["level"] == json!("high") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert_eq!(rt.summary(&ctx)["relay"]["level"], json!("high"), "Runde {i}: ältere Freigabe hat die Dimmung überschrieben");
    }
}

/// Zwei Autos an evcc; `Box_`-Attrappe mit einstellbarem Nachweis.
struct ZweiAutos {
    bound: Option<f64>,
    evcc: Value,
}
#[async_trait]
impl WallboxPort for ZweiAutos {
    fn list(&self) -> Vec<WallboxStatus> {
        Vec::new()
    }
    async fn set_limit(&self, _id: &str, _w: Option<f64>, _r: &str) -> PortResult<AppliedLimit> {
        Err(PortError::NotYet("x"))
    }
    fn has_evcc_bridge(&self) -> bool {
        true
    }
    fn grid_cap_bound_w(&self) -> Option<f64> {
        self.bound
    }
    fn extra_cars(&self) -> Vec<dvhub_core::ports::ExtraCarRange> {
        vec![dvhub_core::ports::ExtraCarRange { loadpoint: 2.0, max_w: 11_000.0, start_w: 4_140.0 }]
    }
    fn status_json(&self) -> Value {
        json!({"evcc": self.evcc, "charger": null})
    }
}

/// `(Akku-Anteil, Übersicht)` bei §14a-Grenze 30 kW für Wallbox (zwei Autos je 11 kW) und Akku (20 kW).
fn zwei_autos(name: &str, bound: Option<f64>, w1: f64, w2: Value) -> (f64, Value) {
    let t = 1_796_727_600_000_i64;
    let dir = std::env::temp_dir().join(format!("p04-p14a-zwei-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = json!({
        "paragraph14a": {"enabled": true, "source": "eebus", "autoDevices": true, "demandFirst": false, "usePvSurplus": false, "batteryAssist": false},
        "wallbox": {"type": "evcc"},
        "optimizer": {"eosOptimizeEv": true, "evEvccControl": true, "evEvccLoadpoint": 1, "evMaxChargeW": 11_000, "evPhases": 3,
            "maxChargeW": 20_000, "evCars": [{"loadpoint": 2}]}});
    c.effective_config = c.raw_config.clone();
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(t)), Paths::for_tests(&dir));
    ctx.state.writer(Slice::Victron).expect("victron").set(json!({"batteryPowerW": 0}));
    ctx.ports.ctrl_view.install(Arc::new(Ctrl(json!({"eebusLimitActive": true, "eebusConsumptionLimitW": 30_000}))));
    let evcc = json!({"lastPolledAt": t, "lastError": null, "loadpoints": [
        {"id": 1, "chargePowerW": w1, "connected": true}, {"id": 2, "chargePowerW": w2, "connected": true}]});
    ctx.ports.wallbox.install(Arc::new(ZweiAutos { bound, evcc }));
    let _ = dvhub_grid::services(&ctx);
    let rt = Arc::clone(&dvhub_grid::netz::lookup(&ctx).expect("Dienst").p14a);
    rt.update(&ctx);
    (rt.battery_grid_w().expect("Akku-Anteil"), rt.summary(&ctx))
}

/// „Erst senken, dann anheben“ gilt für alle Autos zusammen: Der Akku bekommt erst frei, was kein Auto mehr ziehen kann.
#[tokio::test(flavor = "current_thread")]
async fn akku_wartet_auf_alle_autos() {
    let (akku, s) = zwei_autos("unbekannt", None, 11_000.0, json!(11_000));
    assert!(akku <= 8_000.0, "Nachweis fehlt: beide Autos können 22 kW ziehen, Akku bekam {akku}: {s}");
    let (akku, s) = zwei_autos("quittiert", Some(22_000.0), 11_000.0, json!(11_000));
    assert!(akku <= 8_000.0, "Quittiert sind 22 kW, Akku bekam {akku}: {s}");
    // Grenze quittiert (6 kW), aber das zweite Auto zieht noch 11 kW: gemessen zählt die Summe.
    let (akku, s) = zwei_autos("gemessen", Some(6_000.0), 6_000.0, json!(11_000));
    assert!(akku <= 13_000.0, "Gemessen 17 kW, Akku bekam {akku}: {s}");
    // Zweites Auto ohne Messwert: es gilt die quittierte Grenze, nicht der Wert des ersten Autos.
    let (akku, _) = zwei_autos("ohne-wert", Some(22_000.0), 0.0, Value::Null);
    assert!(akku <= 8_000.0, "ohne Messwert zählt der Nachweis, Akku bekam {akku}");
}

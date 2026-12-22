//! §14a und Wallboxen an evcc ohne EOS-Steuerung (T15-1): sie zählen mit und bekommen eine Grenze; was DVhub nicht begrenzen
//! kann, steht in `issues`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use async_trait::async_trait;
use dvhub_core::ports::{AppliedLimit, CtrlView, MqttHandler, MqttHubPort, PortError, PortResult, WallboxPort, WallboxStatus};
use dvhub_core::{Ctx, Paths, Slice};
use dvhub_grid::p14a_dienst::P14aRuntime;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const T: i64 = 1_796_727_600_000;

struct Wb(Arc<Mutex<Value>>);
#[async_trait]
impl WallboxPort for Wb {
    fn list(&self) -> Vec<WallboxStatus> {
        Vec::new()
    }
    async fn set_limit(&self, _i: &str, _w: Option<f64>, _r: &str) -> PortResult<AppliedLimit> {
        Err(PortError::NotYet("x"))
    }
    fn has_evcc_bridge(&self) -> bool {
        true
    }
    fn grid_cap_bound_w(&self) -> Option<f64> {
        None
    }
    fn status_json(&self) -> Value {
        json!({"evcc": *self.0.lock().unwrap(), "charger": null})
    }
}
struct Ctrl(Value);
impl CtrlView for Ctrl {
    fn get(&self, k: &str) -> Option<Value> {
        self.0.get(k).cloned()
    }
}
struct Hub(Mutex<bool>);
#[async_trait]
impl MqttHubPort for Hub {
    fn connected(&self) -> bool {
        *self.0.lock().unwrap()
    }
    fn subscribe(&self, _p: &str, _h: MqttHandler) -> u64 {
        1
    }
}

struct Rig {
    ctx: Ctx,
    clock: FakeClock,
    evcc: Arc<Mutex<Value>>,
    rt: Arc<P14aRuntime>,
}

fn lp(id: i64, w: f64) -> Value {
    json!({"id": id, "title": format!("Box {id}"), "chargePowerW": w, "charging": w > 0.0, "connected": true, "phasesConfigured": 3, "maxCurrentA": 16})
}

/// EOS-Steuerung aus; `limit` = Grenze der Steuerbox.
fn rig(name: &str, limit: Option<f64>, p14a: Value, wallbox: Value, lps: Vec<Value>) -> Rig {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("p14a-evcc-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    let mut p = json!({"enabled": true, "source": "eebus", "autoDevices": true, "usePvSurplus": false, "batteryAssist": false});
    p.as_object_mut().unwrap().extend(p14a.as_object().unwrap().clone());
    c.raw_config = json!({"gridPositiveMeans": "grid_import", "paragraph14a": p, "wallbox": wallbox,
        "evcc": {"url": "http://127.0.0.1:7070"},
        "optimizer": {"eosOptimizeEv": false, "evEvccControl": false, "evEvccLoadpoint": 1, "evMaxChargeW": 11000, "evPhases": 3}});
    c.effective_config = c.raw_config.clone();
    let clock = FakeClock::new(T);
    let ctx = Ctx::for_tests(c, Arc::new(clock.clone()), Paths::for_tests(&dir));
    ctx.state.writer(Slice::Victron).unwrap().set(json!({"batteryPowerW": 0}));
    ctx.ports.ctrl_view.install(Arc::new(Ctrl(json!({"eebusConsumptionLimitW": limit}))));
    let evcc = Arc::new(Mutex::new(json!({"url": "http://127.0.0.1:7070", "lastPolledAt": T, "lastError": null, "loadpoints": lps})));
    ctx.ports.wallbox.install(Arc::new(Wb(evcc.clone())));
    let _ = dvhub_grid::services(&ctx);
    let rt = Arc::clone(&dvhub_grid::netz::lookup(&ctx).unwrap().p14a);
    rt.update(&ctx);
    Rig { ctx, clock, evcc, rt }
}

fn codes(s: &Value) -> Vec<&str> {
    s["issues"].as_array().unwrap().iter().filter_map(|i| i["code"].as_str()).collect()
}

#[tokio::test]
async fn evcc_wallbox_ohne_eos_steuerung_zaehlt_und_bekommt_eine_grenze() {
    let r = rig("eine", Some(4200.0), json!({}), json!({"type": "evcc"}), vec![lp(1, 11_000.0)]);
    let s = r.rt.summary(&r.ctx);
    assert_eq!((&s["active"], &s["n"], &s["pminW"]), (&json!(true), &json!(1), &json!(4200)), "{s}");
    assert_eq!(r.rt.wallbox_cap_w(), Some(4200.0));
    assert!(codes(&s).is_empty(), "{s}");
}

#[tokio::test]
async fn ohne_evcc_adresse_bleibt_es_ohne_wallbox() {
    let r = rig("keine", Some(4200.0), json!({}), json!({"type": "evcc"}), vec![]);
    r.evcc.lock().unwrap()["url"] = Value::Null;
    r.rt.update(&r.ctx);
    let s = r.rt.summary(&r.ctx);
    assert_eq!(s["n"], json!(0));
    assert_eq!(r.rt.wallbox_cap_w(), None);
}

/// Zwei Ladepunkte teilen sich das Budget; der zweite bekommt seine Grenze über die Kennung `wallbox:evcc:2`.
#[tokio::test]
async fn alle_ladepunkte_teilen_sich_das_budget() {
    let r = rig("zwei", Some(7560.0), json!({}), json!({"type": "evcc"}), vec![lp(1, 11_000.0), lp(2, 11_000.0)]);
    let s = r.rt.summary(&r.ctx);
    assert_eq!((&s["n"], &s["pminW"]), (&json!(2), &json!(7560)), "{s}");
    let view = r.ctx.ports.p14a_view.get();
    let (a, b) = (r.rt.wallbox_cap_w().unwrap(), view.evcc_cap_w("wallbox:evcc:2").unwrap());
    assert!(a + b <= 7560.0, "{a} + {b}: {s}");
    // Dimmung vorbei: keine Grenze mehr.
    r.ctx.ports.ctrl_view.install(Arc::new(Ctrl(json!({}))));
    r.rt.update(&r.ctx);
    assert_eq!((r.rt.wallbox_cap_w(), view.evcc_cap_w("wallbox:evcc:2")), (None, None));
}

#[tokio::test]
async fn evcc_ohne_antwort_wird_gemeldet() {
    let r = rig("stumm", None, json!({}), json!({"type": "evcc"}), vec![lp(1, 0.0)]);
    r.evcc.lock().unwrap()["lastError"] = json!("connect ECONNREFUSED");
    r.rt.update(&r.ctx);
    assert!(codes(&r.rt.summary(&r.ctx)).is_empty(), "ein einzelner Fehler ist noch keine Störung");
    r.clock.advance(61_000);
    r.rt.update(&r.ctx);
    let s = r.rt.summary(&r.ctx);
    assert_eq!(codes(&s), ["evcc_unreachable"], "{s}");
    let warned = || r.ctx.events.recent(50).iter().filter(|e| e.event == "paragraph14a_issue").count();
    r.rt.update(&r.ctx);
    assert_eq!(warned(), 1, "einmal gemeldet");
    let now = T + 61_000;
    *r.evcc.lock().unwrap() = json!({"url": "http://127.0.0.1:7070", "lastPolledAt": now, "lastError": null, "loadpoints": [lp(1, 0.0)]});
    r.rt.update(&r.ctx);
    assert!(codes(&r.rt.summary(&r.ctx)).is_empty());
}

/// T15-3, eindeutiger Teil: Broker des Relais weg → Hinweis, aber keine Dimmung von selbst.
#[tokio::test]
async fn getrennter_broker_des_relais_wird_gemeldet() {
    let relay = json!({"relay": {"enabled": true, "topic": "box/relay"}});
    let r = rig("relais", None, relay, json!({"type": "evcc"}), vec![]);
    let hub = Arc::new(Hub(Mutex::new(false)));
    r.ctx.ports.mqtt_hub.install(hub.clone());
    r.rt.update(&r.ctx);
    r.clock.advance(61_000);
    *r.evcc.lock().unwrap() = json!({"url": null});
    r.rt.update(&r.ctx);
    let s = r.rt.summary(&r.ctx);
    assert_eq!(codes(&s), ["relay_broker"], "{s}");
    assert_eq!(s["active"], json!(false));
    *hub.0.lock().unwrap() = true;
    r.rt.update(&r.ctx);
    assert!(codes(&r.rt.summary(&r.ctx)).is_empty());
}

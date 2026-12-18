//! Szenarien der Geräte-/Fahrzeug-Dienste mit Zustand gegen Node 84694cce (`tools/geraete-szenarien.mjs` →
//! `tests/data/geraete-szenarien-84694cce.jsonl`): gleiche Schritte mit Attrappen, gleiche Anfragen, Protokolle und
//! Zustände.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::ports::{MqttHandler, MqttHubPort};
use dvhub_devices::device_mypv::MypvClient;
use dvhub_devices::device_mypv_regulator::{MypvEnv, MypvRegulator};
use dvhub_devices::devices::{DeviceDeps, DeviceService, ShellyHttp};
use dvhub_devices::vehicle_evcc::{EvccRunner, RunOutput, VehicleEvcc};
use dvhub_devices::vehicle_mqtt::VehicleMqtt;
use dvhub_devices::vehicle_pull::{FetchError, PullFetch, VehiclePull};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

fn scen(module: &str) -> Vec<Value> {
    include_str!("data/geraete-szenarien-84694cce.jsonl")
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["mod"] == json!(module))
        .collect()
}

fn norm(mut v: Value) -> Value {
    dvhub_config::js::normalize_numbers(&mut v);
    v
}

fn same(what: &str, node: &Value, rust: &Value, bad: &mut Vec<String>) {
    let (a, b) = (norm(node.clone()), norm(rust.clone()));
    if a != b {
        bad.push(format!("{what}\n  node={a}\n  rust={b}"));
    }
}

fn check(bad: Vec<String>) {
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

#[derive(Default)]
struct Clock(AtomicU64);
impl Clock {
    fn set(&self, t: f64) {
        self.0.store(t as u64, Ordering::SeqCst);
    }
    fn get(&self) -> f64 {
        self.0.load(Ordering::SeqCst) as f64
    }
}

type Logs = Arc<Mutex<Vec<Value>>>;

// ── vehicle-pull ──

struct PullFake {
    queue: Mutex<VecDeque<Value>>,
    calls: Mutex<Vec<Value>>,
}

#[async_trait]
impl PullFetch for PullFake {
    async fn get(&self, url: &str, token: Option<&str>, _t: u64) -> Result<(u16, String), FetchError> {
        let mut h = serde_json::Map::new();
        h.insert("Accept".into(), json!("application/json"));
        if let Some(t) = token {
            h.insert("Authorization".into(), json!(format!("Bearer {t}")));
        }
        self.calls.lock().unwrap().push(json!([url, h, "manual"]));
        let Some(r) = self.queue.lock().unwrap().pop_front() else { return Err(FetchError::Unreachable("keine Antwort".into())) };
        if let Some(c) = r.get("code") {
            return Err(FetchError::Unreachable(c.as_str().unwrap().into()));
        }
        if r.get("len").and_then(Value::as_u64).is_some_and(|l| l > 256 * 1024) {
            return Err(FetchError::TooLarge);
        }
        let status = r.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
        let body = match r.get("body") {
            Some(Value::String(s)) => s.clone(),
            Some(b) => b.to_string(),
            None => "null".into(),
        };
        Ok((status, if (200..300).contains(&status) { body } else { String::new() }))
    }
}

#[tokio::test]
async fn fahrzeug_abruf_wie_node() {
    let mut bad = Vec::new();
    for s in scen("vehicle_pull") {
        let cfg = Arc::new(Mutex::new(s["cfg"].clone()));
        let clock = Arc::new(Clock::default());
        let fake = Arc::new(PullFake { queue: Mutex::default(), calls: Mutex::default() });
        let logs: Logs = Arc::default();
        let (c2, k2, l2) = (Arc::clone(&cfg), Arc::clone(&clock), Arc::clone(&logs));
        let p = VehiclePull::new(
            Arc::new(move || c2.lock().unwrap().clone()),
            fake.clone(),
            Arc::new(move || k2.get()),
            Arc::new(move |e: &str, d: Value| l2.lock().unwrap().push(json!([e, d]))),
        );
        let base = s["base"].as_f64().unwrap();
        for (i, o) in s["out"].as_array().unwrap().iter().enumerate() {
            let st = &o["step"];
            clock.set(base + st["t"].as_f64().unwrap());
            fake.calls.lock().unwrap().clear();
            logs.lock().unwrap().clear();
            *fake.queue.lock().unwrap() = match &st["r"] {
                Value::Array(a) => a.iter().cloned().collect(),
                Value::Null => VecDeque::new(),
                r => VecDeque::from([r.clone()]),
            };
            match st["op"].as_str().unwrap() {
                "cfg" => *cfg.lock().unwrap() = st["cfg"].clone(),
                "refresh" => p.refresh(st["kind"].as_str().unwrap()).await,
                "tick" => p.tick().await,
                _ => {}
            }
            let w = format!("{} #{i} {}", s["name"], st);
            same(&format!("{w} calls"), &o["calls"], &json!(*fake.calls.lock().unwrap()), &mut bad);
            same(&format!("{w} logs"), &o["logs"], &json!(*logs.lock().unwrap()), &mut bad);
            same(&format!("{w} http"), &o["http"], &p.state("http"), &mut bad);
            same(&format!("{w} ha"), &o["ha"], &p.state("homeassistant"), &mut bad);
        }
    }
    check(bad);
}

// ── MQTT-Hub-Attrappe ──

#[derive(Default)]
struct Hub {
    subs: Mutex<Vec<(String, MqttHandler)>>,
}
impl MqttHubPort for Hub {
    fn subscribe(&self, pattern: &str, handler: MqttHandler) -> u64 {
        let mut s = self.subs.lock().unwrap();
        s.push((pattern.to_string(), handler));
        s.len() as u64
    }
    fn connected(&self) -> bool {
        true
    }
}
impl Hub {
    fn send(&self, topic: &str, payload: &str) {
        let hs: Vec<MqttHandler> = self.subs.lock().unwrap().iter().filter(|(t, _)| t == topic).map(|(_, h)| Arc::clone(h)).collect();
        for h in hs {
            h(topic, payload.as_bytes(), false);
        }
    }
    fn topics(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (t, _) in self.subs.lock().unwrap().iter() {
            if !out.contains(t) {
                out.push(t.clone());
            }
        }
        out
    }
}

#[tokio::test]
async fn fahrzeug_mqtt_wie_node() {
    let mut bad = Vec::new();
    let s = &scen("vehicle_mqtt")[0];
    let cfg = Arc::new(Mutex::new(
        json!({"optimizer": {"evMqttSocTopic": " car/soc ", "evMqttPluggedTopic": "car/plug", "evMqttPluggedField": "v", "evMqttMaxAgeH": 2}}),
    ));
    let hub = Arc::new(Hub::default());
    let clock = Arc::new(Clock::default());
    let (c2, h2, k2) = (Arc::clone(&cfg), Arc::clone(&hub), Arc::clone(&clock));
    let v = VehicleMqtt::new(
        Arc::new(move || c2.lock().unwrap().clone()),
        Arc::new(move || h2.clone() as Arc<dyn MqttHubPort>),
        Arc::new(move || k2.get()),
    );
    let base = s["base"].as_f64().unwrap();
    for o in s["out"].as_array().unwrap() {
        let st = &o["step"];
        clock.set(base + st["t"].as_f64().unwrap());
        match st["op"].as_str().unwrap() {
            "start" => v.start(),
            "cfg" => *cfg.lock().unwrap() = st["cfg"].clone(),
            "msg" => hub.send(st["topic"].as_str().unwrap(), st["payload"].as_str().unwrap()),
            _ => {}
        }
        let state = v.state();
        same(&format!("{st} subscribed"), &o["subscribed"], &json!(hub.topics()), &mut bad);
        same(&format!("{st} state"), &o["state"], &state, &mut bad);
    }
    check(bad);
}

// ── vehicle-evcc ──

struct EvccFake {
    run: Mutex<Option<Value>>,
    calls: Mutex<usize>,
}

#[async_trait]
impl EvccRunner for EvccFake {
    async fn install(&self, _p: &(dyn Fn(&str) + Send + Sync)) -> Result<(), String> {
        Ok(())
    }
    async fn run(&self, yaml: &str) -> Result<RunOutput, String> {
        assert!(yaml.starts_with("vehicles:\n  - name: dvhub\n"));
        *self.calls.lock().unwrap() += 1;
        let r = self.run.lock().unwrap().clone().unwrap_or(json!({"code": 0, "out": ""}));
        Ok(RunOutput {
            code: r["code"].as_i64().unwrap() as i32,
            out: r["out"].as_str().unwrap_or("").into(),
            err: r["err"].as_str().unwrap_or("").into(),
        })
    }
}

#[tokio::test]
async fn fahrzeug_evcc_wie_node() {
    let mut bad = Vec::new();
    for s in scen("vehicle_evcc") {
        let cfg = s["cfg"].clone();
        let clock = Arc::new(Clock::default());
        let plugged = Arc::new(Mutex::new(None::<bool>));
        let fake = Arc::new(EvccFake { run: Mutex::default(), calls: Mutex::default() });
        let logs: Logs = Arc::default();
        let (k2, p2, l2) = (Arc::clone(&clock), Arc::clone(&plugged), Arc::clone(&logs));
        let e = VehicleEvcc::new(
            Arc::new(move || cfg.clone()),
            fake.clone(),
            Arc::new(move || k2.get()),
            Arc::new(move || *p2.lock().unwrap()),
            Arc::new(move |ev: &str, d: Value, _w: bool| l2.lock().unwrap().push(json!([ev, d]))),
        );
        let base = s["base"].as_f64().unwrap();
        for (i, o) in s["out"].as_array().unwrap().iter().enumerate() {
            let st = &o["step"];
            clock.set(base + st["t"].as_f64().unwrap());
            *fake.run.lock().unwrap() = st.get("run").cloned();
            *plugged.lock().unwrap() = st.get("plugged").and_then(Value::as_bool);
            *fake.calls.lock().unwrap() = 0;
            logs.lock().unwrap().clear();
            let mut r = Value::Null;
            match st["op"].as_str().unwrap() {
                "refresh" => r = e.refresh("manual").await,
                "tick" if e.due() => {
                    e.refresh("interval").await;
                }
                _ => {}
            }
            let w = format!("{} #{i}", s["name"]);
            same(&format!("{w} r"), &o["r"], &r, &mut bad);
            same(&format!("{w} runs"), &json!(o["calls"].as_array().unwrap().len()), &json!(*fake.calls.lock().unwrap()), &mut bad);
            same(&format!("{w} logs"), &o["logs"], &json!(*logs.lock().unwrap()), &mut bad);
            same(&format!("{w} state"), &o["state"], &e.state(), &mut bad);
        }
    }
    check(bad);
}

// ── TeslaMate ──

#[tokio::test]
async fn teslamate_wie_node() {
    let mut bad = Vec::new();
    for s in scen("teslamate") {
        let cfg = s["cfg"].clone();
        let rows: Arc<Mutex<Vec<Value>>> = Arc::default();
        let r2 = Arc::clone(&rows);
        let t = dvhub_devices::teslamate::TeslaMate::new(
            Arc::new(move || cfg.clone()),
            Arc::new(|| 1_780_000_000_000.0),
            Arc::new(|| 0.0),
            Some(Arc::new(move |r: Vec<Value>| r2.lock().unwrap().extend(r))),
        );
        let n = t.seed(s["seed"].as_array().unwrap());
        let name = s["name"].clone();
        same(&format!("{name} topic"), &s["sub"], &json!(t.subscription_topic()), &mut bad);
        same(&format!("{name} seededState"), &s["seededState"], &t.state(), &mut bad);
        same(&format!("{name} seededAt"), &s["seededAt"], &t.field_updated_at(), &mut bad);
        let seeded_log = s["logs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l[0] == json!("teslamate_cache_seeded"))
            .map_or(json!(0), |l| l[1]["fields"].clone());
        same(&format!("{name} seeded"), &seeded_log, &json!(n), &mut bad);
        for st in s["steps"].as_array().unwrap() {
            rows.lock().unwrap().clear();
            t.handle_message(st["topic"].as_str().unwrap(), st["payload"].as_str().unwrap().as_bytes());
            let got_rows: Vec<Value> = rows
                .lock()
                .unwrap()
                .iter()
                .map(|r| {
                    let mut r = r.clone();
                    r.as_object_mut().unwrap().remove("ts");
                    r
                })
                .collect();
            let keys: Vec<String> = t.field_updated_at().as_object().unwrap().keys().cloned().collect();
            let w = format!("{name} {} {:?}", st["topic"], st["payload"]);
            same(&format!("{w} state"), &st["state"], &t.state(), &mut bad);
            same(&format!("{w} keys"), &st["keys"], &json!(keys), &mut bad);
            same(&format!("{w} rows"), &st["rows"], &json!(got_rows), &mut bad);
        }
    }
    check(bad);
}

// ── Geräte-Dienst ──

#[derive(Default)]
struct ShellyFake {
    queue: Mutex<BTreeMap<String, VecDeque<Value>>>,
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl ShellyHttp for ShellyFake {
    async fn get(&self, url: &str, _t: u64, _write: bool) -> Result<(u16, String), String> {
        self.calls.lock().unwrap().push(url.into());
        let host = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
        let r = {
            let mut q = self.queue.lock().unwrap();
            let q = q.entry(host).or_default();
            if q.len() > 1 { q.pop_front() } else { q.front().cloned() }
        };
        let Some(r) = r else { return Err("fetch failed".into()) };
        if let Some(t) = r.get("throw") {
            return Err(t.as_str().unwrap().into());
        }
        let body = match r.get("body") {
            Some(Value::String(s)) => s.clone(),
            Some(b) => b.to_string(),
            None => "null".into(),
        };
        Ok((r.get("status").and_then(Value::as_u64).unwrap_or(200) as u16, body))
    }
}

#[tokio::test]
async fn geraete_dienst_wie_node() {
    let mut bad = Vec::new();
    let s = &scen("devices")[0];
    let cfg = s["cfg"].clone();
    let clock = Arc::new(Clock::default());
    let base = s["base"].as_f64().unwrap();
    clock.set(base);
    let http = Arc::new(ShellyFake::default());
    let hub = Arc::new(Hub::default());
    let logs: Logs = Arc::default();
    http.queue
        .lock()
        .unwrap()
        .insert("192.168.1.20".into(), VecDeque::from([json!({"body": {"apower": 123.4, "aenergy": {"total": 5000}, "output": true}})]));
    http.queue.lock().unwrap().insert("10.0.0.4:8080".into(), VecDeque::from([json!({"throw": "ECONNREFUSED"})]));
    let (k2, l2, c2) = (Arc::clone(&clock), Arc::clone(&logs), cfg.clone());
    let deps = DeviceDeps {
        cfg: Arc::new(move || c2.clone()),
        log: Arc::new(move |e: &str, d: Value, _w: bool| l2.lock().unwrap().push(json!([e, d]))),
        now: Arc::new(move || k2.get()),
        http: http.clone(),
        hub: Some(hub.clone()),
        read_only: Arc::new(|| false),
        halted: Arc::new(|| false),
        db: None,
    };
    let svc = DeviceService::new(deps.clone());
    let out = s["out"].as_array().unwrap();
    let snap = |label: &str, svc: &DeviceService, r: Option<Value>, bad: &mut Vec<String>| {
        let o = out.iter().find(|o| o["label"] == json!(label)).unwrap();
        same(&format!("{label} devices"), &o["devices"], &json!(svc.devices()), bad);
        same(&format!("{label} logs"), &o["logs"], &json!(*logs.lock().unwrap()), bad);
        same(&format!("{label} fetch"), &o["fetch"], &json!(*http.calls.lock().unwrap()), bad);
        if let Some(r) = r {
            same(&format!("{label} r"), &o["r"], &r, bad);
        }
    };
    svc.start().await;
    snap("start", &svc, None, &mut bad);
    logs.lock().unwrap().clear();
    http.calls.lock().unwrap().clear();
    hub.send("z2m/plug", r#"{"power":"55.5","energy":null}"#);
    hub.send("tasmota/power", " 77W");
    snap("mqtt", &svc, None, &mut bad);
    clock.set(base + 299_999.0);
    snap("fast-alt", &svc, None, &mut bad);
    clock.set(base + 300_001.0);
    snap("alt", &svc, None, &mut bad);
    hub.send("tasmota/power", "\"12\"");
    hub.send("z2m/plug", "[1,2]");
    snap("mqtt2", &svc, None, &mut bad);
    // Shelly-Folge mit eigenem Dienst (Node: Adapter allein)
    {
        let folge = out.iter().find(|o| o["label"] == json!("shelly-folge")).unwrap();
        let c3 = json!({"devices": [{"id": "p", "name": "P", "adapter": "shelly-http", "shelly": {"host": "192.168.1.30"}}]});
        let mut d2 = deps.clone();
        d2.cfg = Arc::new(move || c3.clone());
        d2.log = Arc::new(|_: &str, _: Value, _: bool| {});
        let solo = DeviceService::new(d2);
        http.queue.lock().unwrap().insert("192.168.1.30".into(), VecDeque::from([json!({"throw": "erst"})]));
        solo.start().await;
        for p in folge["polls"].as_array().unwrap() {
            http.queue.lock().unwrap().insert("192.168.1.30".into(), VecDeque::from([p["r"].clone()]));
            clock.set(clock.get() + 1000.0);
            solo.poll_shelly("p").await;
            let mut got = solo.devices();
            for d in &mut got {
                d.as_object_mut().unwrap().remove("managed");
            }
            same(&format!("shelly-folge {}", p["r"]), &p["devices"], &json!(got), &mut bad);
        }
    }
    // Node lief die Folge mit eigener Uhr weiter; die Zeit des Dienstes geht ab hier wie in Node.
    clock.set(base + 300_001.0 + 5000.0);
    http.queue
        .lock()
        .unwrap()
        .insert("192.168.1.20".into(), VecDeque::from([json!({"body": {}}), json!({"body": {"apower": 1, "output": false}})]));
    logs.lock().unwrap().clear();
    http.calls.lock().unwrap().clear();
    let r1 = svc.set_device_output("plug1", false).await;
    snap("set-ok", &svc, Some(r1), &mut bad);
    logs.lock().unwrap().clear();
    http.calls.lock().unwrap().clear();
    http.queue.lock().unwrap().insert("192.168.1.20".into(), VecDeque::from([json!({"status": 403})]));
    let r2 = svc.set_device_output("plug1", true).await;
    snap("set-403", &svc, Some(r2), &mut bad);
    logs.lock().unwrap().clear();
    http.calls.lock().unwrap().clear();
    let r3 = svc.set_device_output("z1", true).await;
    snap("set-mqtt", &svc, Some(r3), &mut bad);
    let r4 = svc.set_device_output("nix", true).await;
    snap("set-unbekannt", &svc, Some(r4), &mut bad);
    check(bad);
}

#[tokio::test]
async fn schalten_im_lese_modus_und_not_halt_gesperrt() {
    let base = DeviceDeps {
        cfg: Arc::new(|| json!({"devices": [{"id": "p", "name": "P", "adapter": "shelly-http", "shelly": {"host": "192.168.1.30"}}]})),
        log: Arc::new(|_: &str, _: Value, _: bool| {}),
        now: Arc::new(|| 0.0),
        http: Arc::new(ShellyFake::default()),
        hub: None,
        read_only: Arc::new(|| true),
        halted: Arc::new(|| true),
        db: None,
    };
    let s = DeviceService::new(base.clone());
    assert_eq!(s.set_device_output("p", true).await, json!({"ok": false, "error": "read_only"}));
    let mut d = base;
    d.read_only = Arc::new(|| false);
    let s = DeviceService::new(d);
    assert_eq!(s.set_device_output("p", true).await, json!({"ok": false, "error": "emergency_stop_active"}));
}

// ── my-PV-Regler ──

struct MypvFake {
    host: String,
    st: Arc<RegState>,
}

#[derive(Default)]
struct RegState {
    calls: Mutex<Vec<Value>>,
    read_q: Mutex<VecDeque<Value>>,
    fail_write: Mutex<bool>,
    cfg: Mutex<Value>,
    victron: Mutex<Value>,
    meter_at: Mutex<f64>,
    paused: Mutex<bool>,
    charger: Mutex<Option<Value>>,
    cap: Mutex<Option<f64>>,
    t: Mutex<f64>,
    mono: Mutex<f64>,
    logs: Mutex<Vec<Value>>,
}

#[async_trait]
impl MypvClient for MypvFake {
    async fn read(&self) -> Result<Value, String> {
        self.st.calls.lock().unwrap().push(json!(["read", self.host]));
        let r = {
            let mut q = self.st.read_q.lock().unwrap();
            if q.len() > 1 { q.pop_front() } else { q.front().cloned() }
        };
        match r {
            Some(r) if r.get("throw").is_none() => Ok(r),
            r => Err(r.and_then(|r| r["throw"].as_str().map(String::from)).unwrap_or_else(|| "keine Antwort".into())),
        }
    }
    async fn write_power(&self, w: f64) -> Result<f64, String> {
        self.st.calls.lock().unwrap().push(json!(["write", self.host, w]));
        if *self.st.fail_write.lock().unwrap() { Err("Zeitüberschreitung".into()) } else { Ok(w) }
    }
    fn close(&self) {
        self.st.calls.lock().unwrap().push(json!(["close", self.host]));
    }
}

struct Env(Arc<RegState>);

impl MypvEnv for Env {
    fn cfg(&self) -> Value {
        self.0.cfg.lock().unwrap().clone()
    }
    fn live(&self) -> Value {
        let v = self.0.victron.lock().unwrap().clone();
        let n = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let bp = n("batteryPowerW");
        let at = *self.0.meter_at.lock().unwrap();
        json!({"exportW": n("gridExportW"), "importW": n("gridImportW"), "dischargeW": if bp < 0.0 { -bp } else { 0.0 },
            "socPct": v.get("soc"), "dataAgeMs": if at > 0.0 { json!(*self.0.t.lock().unwrap() - at) } else { Value::Null }})
    }
    fn paused(&self) -> bool {
        *self.0.paused.lock().unwrap()
    }
    fn read_only(&self) -> bool {
        false
    }
    fn charger(&self) -> Option<Value> {
        self.0.charger.lock().unwrap().clone()
    }
    fn cap_w(&self, _id: &str) -> Option<f64> {
        *self.0.cap.lock().unwrap()
    }
    fn now_ms(&self) -> f64 {
        *self.0.t.lock().unwrap()
    }
    fn mono_ms(&self) -> f64 {
        *self.0.mono.lock().unwrap()
    }
    fn log(&self, e: &str, d: Value, _w: bool) {
        self.0.logs.lock().unwrap().push(json!([e, d]));
    }
    fn client(&self, _id: &str, ep: &Value) -> Arc<dyn MypvClient> {
        Arc::new(MypvFake { host: ep["host"].as_str().unwrap().into(), st: Arc::clone(&self.0) })
    }
}

#[tokio::test]
async fn mypv_regler_wie_node() {
    let mut bad = Vec::new();
    let s = &scen("mypv_regulator")[0];
    let h = json!({"id": "h1", "name": "Heizstab", "schedulable": true, "kind": "modulating", "plan": {"maxPowerW": 3000, "minPowerW": 300, "pauseWhileEvCharging": true, "carSettleS": 30, "intervalS": 5}, "endpoint": {"type": "mypv", "host": "192.168.1.50", "port": 502, "unit": 1}});
    let mut h2 = h.clone();
    h2["id"] = json!("h2");
    h2["enabled"] = json!(false);
    let mut h3 = h.clone();
    h3["id"] = json!("h3");
    h3["kind"] = json!("deferrable");
    let st = Arc::new(RegState::default());
    let base = s["base"].as_f64().unwrap();
    *st.cfg.lock().unwrap() = json!({"devices": [h, h2, h3]});
    *st.victron.lock().unwrap() = json!({"gridExportW": 4000, "gridImportW": 0, "batteryPowerW": 0, "soc": 50});
    *st.t.lock().unwrap() = base;
    *st.meter_at.lock().unwrap() = base;
    *st.mono.lock().unwrap() = 1000.0;
    let r = MypvRegulator::new(Arc::new(Env(Arc::clone(&st))));
    let m = |p: f64, on: bool| json!({"powerW": p, "tempC": 50.5, "status": 9, "statusText": "Betrieb", "ctrlMode": 1, "deviceOn": on});
    let adv = |ms: f64| {
        *st.t.lock().unwrap() += ms;
        *st.mono.lock().unwrap() += ms;
        let t = *st.t.lock().unwrap();
        *st.meter_at.lock().unwrap() = t;
    };
    let out = s["out"].as_array().unwrap();
    let mut i = 0;
    macro_rules! step {
        ($label:expr, $body:expr) => {{
            st.calls.lock().unwrap().clear();
            st.logs.lock().unwrap().clear();
            $body;
            let o = &out[i];
            assert_eq!(o["label"], json!($label));
            same(&format!("{} calls", $label), &o["calls"], &json!(*st.calls.lock().unwrap()), &mut bad);
            same(&format!("{} logs", $label), &o["logs"], &json!(*st.logs.lock().unwrap()), &mut bad);
            same(&format!("{} status", $label), &o["status"], &r.status(), &mut bad);
            i += 1;
        }};
    }
    let q = |v: Vec<Value>| *st.read_q.lock().unwrap() = v.into();
    q(vec![m(0.0, true)]);
    step!("erster", r.tick().await);
    adv(1000.0);
    step!("zu-frueh", r.tick().await);
    adv(4000.0);
    q(vec![m(900.0, true)]);
    step!("rampe", r.tick().await);
    adv(5000.0);
    q(vec![json!({"throw": "Zeitüberschreitung"})]);
    step!("lesefehler", r.tick().await);
    adv(5000.0);
    q(vec![m(1500.0, true)]);
    *st.fail_write.lock().unwrap() = true;
    step!("schreibfehler", r.tick().await);
    adv(5000.0);
    *st.fail_write.lock().unwrap() = false;
    *st.charger.lock().unwrap() = Some(json!({"connected": true, "charging": true}));
    step!("auto-laedt", r.tick().await);
    adv(5000.0);
    step!("auto-laedt-2", r.tick().await);
    adv(30000.0);
    *st.cap.lock().unwrap() = Some(500.0);
    step!("cap", r.tick().await);
    adv(5000.0);
    *st.cap.lock().unwrap() = None;
    *st.charger.lock().unwrap() = None;
    q(vec![m(500.0, false)]);
    step!("am-geraet-aus", r.tick().await);
    adv(5000.0);
    q(vec![m(0.0, true)]);
    let t = *st.t.lock().unwrap();
    *st.meter_at.lock().unwrap() = t - 20_000.0;
    step!("alte-werte", r.tick().await);
    adv(5000.0);
    st.victron.lock().unwrap()["gridExportW"] = json!(6000);
    q(vec![m(0.0, true)]);
    step!("wieder", r.tick().await);
    adv(5000.0);
    *st.paused.lock().unwrap() = true;
    step!("nothalt-lesen", r.tick().await);
    adv(1000.0);
    step!("nothalt-zu-frueh", r.tick().await);
    step!("nothalt-stopp", r.emergency_stop().await);
    adv(5000.0);
    *st.paused.lock().unwrap() = false;
    step!("weiter", r.tick().await);
    adv(5000.0);
    *st.cfg.lock().unwrap() = json!({"devices": []});
    step!("entfernt", r.tick().await);
    let hh = json!({"id": "h1", "name": "Heizstab", "schedulable": true, "kind": "modulating", "plan": {"maxPowerW": 3000, "minPowerW": 300, "pauseWhileEvCharging": true, "carSettleS": 30, "intervalS": 5}, "endpoint": {"type": "mypv", "host": "192.168.1.50", "port": 502, "unit": 1}});
    *st.cfg.lock().unwrap() = json!({"devices": [hh]});
    adv(5000.0);
    q(vec![m(0.0, true)]);
    st.victron.lock().unwrap()["gridExportW"] = json!(9000);
    step!("neu", r.tick().await);
    adv(5000.0);
    step!("neu2", r.tick().await);
    step!("stopp", r.stop().await);
    assert_eq!(i, out.len(), "nicht alle Node-Schritte nachgespielt");
    // Tagesenergie: Node hält eine Referenz, die Aufnahme zeigt den Endstand.
    same("energy", &out.last().unwrap()["energy"], &r.heater_energy_today(), &mut bad);
    check(bad);
}

/// Der Tageszähler des my-PV-Reglers rechnet in `optimizer.timezone`, nicht fest in Berlin.
#[tokio::test]
async fn mypv_tagesenergie_in_der_konfigurierten_zone() {
    let s = &scen("mypv_regulator")[0];
    let h = json!({"id": "h1", "name": "Heizstab", "schedulable": true, "kind": "modulating", "plan": {"maxPowerW": 3000, "minPowerW": 300, "pauseWhileEvCharging": true, "carSettleS": 30, "intervalS": 5}, "endpoint": {"type": "mypv", "host": "192.168.1.50", "port": 502, "unit": 1}});
    let st = Arc::new(RegState::default());
    // 2026-06-01 23:30 UTC: in Berlin schon der 2., in Reykjavik (UTC) noch der 1.
    let base = 1_780_356_600_000.0_f64;
    let _ = s;
    *st.cfg.lock().unwrap() = json!({"devices": [h], "optimizer": {"timezone": "Atlantic/Reykjavik"}});
    *st.victron.lock().unwrap() = json!({"gridExportW": 4000, "gridImportW": 0, "batteryPowerW": 0, "soc": 50});
    *st.t.lock().unwrap() = base;
    *st.meter_at.lock().unwrap() = base;
    *st.mono.lock().unwrap() = 1000.0;
    let r = MypvRegulator::new(Arc::new(Env(Arc::clone(&st))));
    *st.read_q.lock().unwrap() =
        vec![json!({"powerW": 900.0, "tempC": 50.5, "status": 9, "statusText": "Betrieb", "ctrlMode": 1, "deviceOn": true})].into();
    r.tick().await;
    let e = r.heater_energy_today();
    assert_eq!(e["h1"]["date"], json!(dvhub_types::zones::local_date(base as i64, "Atlantic/Reykjavik")), "{e}");
    assert_ne!(e["h1"]["date"], json!(dvhub_types::zones::local_date(base as i64, "Europe/Berlin")), "{e}");
}

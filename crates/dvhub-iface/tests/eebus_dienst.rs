//! EEBUS-Dienst gegen Node `services/eebus/index.js` @84694cce: Szenarien aus `tools/eebus-service-scenarios.mjs`
//! (160 Läufe mit Ersatz-Hilfsprozess, Not-Halt, Neustarts, Konfig-Wechseln, Zeitgebern). Nach jedem Schritt gleich:
//! Rückgabe, Befehle an den Hilfsprozess, Protokoll, Aufrufe an Begrenzer/§14a/Benachrichtigung/Telemetrie, neue
//! Zeitgeber, Prozessstart, `status()`, `summary()`, Geräte- und Störungslisten, `state.ctrl` und die Dateien.

use dvhub_iface::eebus::{BoxFut, ChildEvent, ChildIo, ChildSink, EebusEnv, EebusService};
use dvhub_iface::eebus_limit_state::Now;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const DATA: &str = include_str!("data/eebus_service.jsonl");
const SKI_HP: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SKI_WB: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

type Queue = Arc<Mutex<VecDeque<(ChildSink, ChildEvent)>>>;

#[derive(Default)]
struct Ctl {
    cmds: Vec<Value>,
    hold: u64,
    fail: HashMap<String, u64>,
    unknown: HashMap<String, u64>,
}

struct Child {
    ctl: Arc<Mutex<Ctl>>,
    queue: Queue,
    spaet: Queue,
    sink: ChildSink,
    writable: Arc<AtomicBool>,
}

impl ChildIo for Child {
    fn writable(&self) -> bool {
        self.writable.load(Ordering::SeqCst)
    }
    fn write_line(&mut self, line: &str) -> Result<(), String> {
        let cmd: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        let mut c = self.ctl.lock().expect("Sperre");
        c.cmds.push(cmd.clone());
        let Some(id) = cmd.get("id").filter(|v| !v.is_null()) else { return Ok(()) };
        if c.hold > 0 {
            c.hold -= 1;
            return Ok(());
        }
        let name = cmd["cmd"].as_str().unwrap_or_default().to_owned();
        let fail = c.fail.get(&name).copied().unwrap_or(0) > 0;
        if fail {
            *c.fail.get_mut(&name).expect("da") -= 1;
        }
        let unknown = c.unknown.get(&name).copied().unwrap_or(0) > 0;
        if unknown {
            *c.unknown.get_mut(&name).expect("da") -= 1;
        }
        let err = if unknown {
            Some("unknown command")
        } else if fail {
            Some("write failed")
        } else {
            None
        };
        let mut ev = json!({"ev": "reply", "id": id, "cmd": name, "ok": err.is_none()});
        if let Some(e) = err {
            ev["error"] = json!(e);
        }
        self.queue.lock().expect("Sperre").push_back((self.sink.clone(), ChildEvent::Stdout(format!("{ev}\n"))));
        Ok(())
    }
    fn end_stdin(&mut self) {
        self.writable.store(false, Ordering::SeqCst);
    }
    fn kill(&mut self, _signal: &str) {
        // Node-Fake: `setImmediate(() => emit('exit'))` – nach allen Antworten, die schon unterwegs sind.
        self.spaet.lock().expect("Sperre").push_back((self.sink.clone(), ChildEvent::Exit(Some(0), None)));
    }
}

/// Nur für `stopp_wartet_auf_die_deckel_ruecknahme` (Läufe mit `feedInLangsam`): laufende Schreibaufträge des
/// Einspeisedeckels, Stopps mit aktivem Deckel und dabei nach `stop()` noch offene Aufträge.
static LAUFEND: AtomicUsize = AtomicUsize::new(0);
static STOPPS: AtomicUsize = AtomicUsize::new(0);
static OFFEN: AtomicUsize = AtomicUsize::new(0);
/// Schritte mit `"ohneNode"`: Antwort und Befehle hier ablegen statt mit Node vergleichen.
static OHNE_NODE: Mutex<Vec<(usize, Value, Value)>> = Mutex::new(Vec::new());

type Timer = (f64, Option<Box<dyn FnOnce() + Send>>, bool);

struct Fake {
    dir: PathBuf,
    opts: Value,
    t: Mutex<f64>,
    cfg: Mutex<Value>,
    ctrl: Mutex<Map<String, Value>>,
    meter: Mutex<Value>,
    energy: Mutex<Value>,
    epex: Mutex<Value>,
    logs: Mutex<Vec<Value>>,
    feed_in: Mutex<Vec<Value>>,
    p14a: Mutex<u64>,
    notify: Mutex<Vec<Value>>,
    telemetry: Mutex<Vec<Value>>,
    timers: Mutex<Vec<Timer>>,
    intervals: Mutex<Vec<(u64, f64, Arc<dyn Fn() + Send + Sync>)>>,
    next_iv: Mutex<u64>,
    ctl: Arc<Mutex<Ctl>>,
    queue: Queue,
    spaet: Queue,
    sink: Mutex<Option<ChildSink>>,
    spawn: Mutex<Option<Value>>,
}

impl EebusEnv for Fake {
    fn now(&self) -> Now {
        let t = *self.t.lock().expect("Sperre");
        Now { wall: t, mono: t }
    }
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.cfg.lock().expect("Sperre").clone().into()
    }
    fn ctrl_get(&self, key: &str) -> Option<Value> {
        self.ctrl.lock().expect("Sperre").get(key).cloned()
    }
    fn ctrl_set(&self, key: &str, v: Value) {
        self.ctrl.lock().expect("Sperre").insert(key.into(), v);
    }
    fn meter(&self) -> Value {
        self.meter.lock().expect("Sperre").clone()
    }
    fn energy(&self) -> Value {
        self.energy.lock().expect("Sperre").clone()
    }
    fn epex_data(&self) -> Value {
        self.epex.lock().expect("Sperre").clone()
    }
    fn log(&self, event: &str, data: Value, level: Option<&str>) {
        self.logs.lock().expect("Sperre").push(json!([event, data, level]));
    }
    fn notify(&self, n: Value) {
        self.notify.lock().expect("Sperre").push(n);
    }
    fn telemetry_control_event(&self, e: Value) {
        self.telemetry.lock().expect("Sperre").push(e);
    }
    fn has_feed_in_limit(&self) -> bool {
        self.opts["feedIn"] != json!("none")
    }
    fn feed_in_limit_set(&self, source: &str, w: Option<f64>) -> BoxFut<Result<(), String>> {
        self.feed_in.lock().expect("Sperre").push(json!([source, w]));
        let fail = self.opts["feedIn"] == json!("fail");
        if self.opts["feedInLangsam"] == json!(true) {
            LAUFEND.fetch_add(1, Ordering::SeqCst);
            return Box::pin(async move {
                for _ in 0..30 {
                    tokio::task::yield_now().await;
                }
                LAUFEND.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            });
        }
        Box::pin(async move { if fail { Err("Begrenzer nicht schreibbar".into()) } else { Ok(()) } })
    }
    fn p14a_update(&self) -> bool {
        if self.opts["p14a"] == json!(true) {
            *self.p14a.lock().expect("Sperre") += 1;
            true
        } else {
            false
        }
    }
    fn p14a_pmin_w(&self) -> f64 {
        if self.opts["p14a"] == json!(true) { self.opts["pminW"].as_f64().unwrap_or(0.0) } else { f64::NAN }
    }
    fn grid_connection_cap_w(&self, kind: &str) -> Option<f64> {
        if kind == "wallbox" { self.opts["capW"].as_f64() } else { None }
    }
    fn watch_helper(&self) -> bool {
        self.opts["wache"] == json!(true)
    }
    fn read_only(&self) -> bool {
        self.opts["readOnly"] == json!(true)
    }
    fn set_timeout(&self, ms: f64, f: Box<dyn FnOnce() + Send>) -> u64 {
        let mut t = self.timers.lock().expect("Sperre");
        t.push((ms, Some(f), false));
        t.len() as u64
    }
    fn clear_timeout(&self, id: u64) {
        if let Some(x) = self.timers.lock().expect("Sperre").get_mut(id as usize - 1) {
            x.2 = true;
        }
    }
    fn set_interval(&self, ms: f64, f: Arc<dyn Fn() + Send + Sync>) -> u64 {
        let mut n = self.next_iv.lock().expect("Sperre");
        *n += 1;
        self.intervals.lock().expect("Sperre").push((*n, ms, f));
        *n
    }
    fn clear_interval(&self, id: u64) {
        self.intervals.lock().expect("Sperre").retain(|(i, ..)| *i != id);
    }
    fn spawn(&self, bin: &str, args: &[String], sink: ChildSink) -> Result<Box<dyn ChildIo>, String> {
        let d = self.dir.to_string_lossy().into_owned();
        let base = Path::new(bin).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let args: Vec<String> = args.iter().map(|a| a.replace(&d, "<data>")).collect();
        *self.spawn.lock().expect("Sperre") = Some(json!([base, args]));
        *self.sink.lock().expect("Sperre") = Some(sink.clone());
        Ok(Box::new(Child {
            ctl: self.ctl.clone(),
            queue: self.queue.clone(),
            spaet: self.spaet.clone(),
            sink,
            writable: Arc::new(AtomicBool::new(true)),
        }))
    }
    fn executable(&self, path: &str) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    fn hostname(&self) -> String {
        "testhost".into()
    }
    fn gen_cert(&self, _bin: &str, _args: Vec<String>) -> BoxFut<Result<(), String>> {
        Box::pin(async { Err("im Test nicht vorgesehen".into()) })
    }
}

const SKI_BOX: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SKI_BOX2: &str = "ffffffffffffffffffffffffffffffffffffffff";

/// Grundkonfig wie `baseCfg(o)` im Generator.
fn base_cfg(o: &Value, dir: &Path) -> Value {
    let mut trusted =
        vec![json!({"ski": SKI_BOX, "name": "Steuerbox", "role": "grid"}), json!({"ski": SKI_HP, "name": "Wärmepumpe", "role": "device"})];
    if o["wb"] == json!(true) {
        trusted.push(json!({"ski": SKI_WB, "name": "Wallbox", "role": "device"}));
    }
    if o["noBox"] == json!(true) {
        trusted.remove(0);
    }
    let mut e = json!({"enabled": true, "port": 4799, "trusted": trusted});
    e["binaryPath"] = json!(if o["noBinary"] == json!(true) {
        dir.join("missing").to_string_lossy().into_owned()
    } else {
        dir.join("dvhub-eebus").to_string_lossy().into_owned()
    });
    if !o["grid"].is_null() {
        e["grid"] = o["grid"].clone();
    }
    if !o["ohpcf"].is_null() {
        e["ohpcf"] = json!({"mode": o["ohpcf"]});
    }
    let mut c = json!({"gridPositiveMeans": if o["gridImport"] == json!(true) { "grid_import" } else { "feed_in" }, "eebus": e});
    if o["mainWallbox"] == json!(true) {
        c["wallbox"] = json!({"type": "eebus", "eebus": {"ski": SKI_WB.to_uppercase()}});
    }
    if o["feedInWritable"] == json!(true) {
        c["controlWrite"] = json!({"dvFeedInLimitW": {"enabled": true}});
    }
    if !o["pvKwp"].is_null() {
        c["userEnergyPricing"] = json!({"pvPlants": [{"kwp": o["pvKwp"]}]});
    }
    if o["relay"] == json!(true) {
        c["paragraph14a"] = json!({"relay": {"enabled": true}});
    }
    let _ = SKI_BOX2;
    c
}

/// Zahlen wie JS (ganze Doubles = Ganzzahl), damit `7000` und `7000.0` gleich sind.
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => n.as_f64().map_or(v.clone(), dvhub_config::js::num),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), norm(x))).collect()),
        x => x.clone(),
    }
}

enum Ret {
    None,
    Now(Value),
    Task(tokio::task::JoinHandle<Value>),
}

async fn settle(f: &Fake, svc: &Arc<EebusService>) {
    for _ in 0..400 {
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        // Antworten laufen in Node über Streams (nextTick), das Prozessende per setImmediate danach.
        let item = f.queue.lock().expect("Sperre").pop_front().or_else(|| f.spaet.lock().expect("Sperre").pop_front());
        if let Some((sink, ev)) = item {
            sink(ev);
        }
    }
    let _ = svc;
}

fn files(dir: &Path) -> Value {
    // Der Dienst merkt nur vor, geschrieben wird im Hintergrund.
    assert!(dvhub_core::durable::settle(std::time::Duration::from_secs(10)), "Dateien geschrieben");
    let mut o = Map::new();
    for n in ["grid-state.json", "controlled.json", "energy.json"] {
        let v = std::fs::read_to_string(dir.join("eebus").join(n)).ok().and_then(|s| serde_json::from_str(&s).ok());
        o.insert(n.into(), v.unwrap_or(Value::Null));
    }
    Value::Object(o)
}

fn view(svc: &EebusService, f: &Fake) -> Vec<(&'static str, Value)> {
    let ctrl = f.ctrl.lock().expect("Sperre").clone();
    let c = |k: &str| ctrl.get(k).cloned().unwrap_or(json!("__undefined__"));
    vec![
        ("status", svc.status()),
        ("summary", svc.summary()),
        ("consumption", Value::Array(svc.consumption_devices())),
        ("lost", Value::Array(svc.lost_consumption_devices())),
        ("issues", Value::Array(svc.control_issues())),
        ("known", json!(svc.grid_limit_known())),
        ("info", json!({"hp": svc.device_info(SKI_HP), "wb": svc.device_info(SKI_WB)})),
        ("evMinA", json!(svc.ev_min_current_a(SKI_WB))),
        (
            "ctrl",
            json!({"eebusConsumptionLimitW": c("eebusConsumptionLimitW"), "eebusConsumptionLimitUntil": c("eebusConsumptionLimitUntil"),
                   "eebusProductionBlock": c("eebusProductionBlock"), "eebusWallboxCapW": c("eebusWallboxCapW")}),
        ),
        ("files", files(&f.dir)),
    ]
}

fn take<T: Clone>(m: &Mutex<Vec<T>>, from: usize) -> Vec<T> {
    m.lock().expect("Sperre")[from..].to_vec()
}

/// Ein Szenario; erste Abweichung oder `None`.
async fn lauf(n: usize, case: &Value) -> Option<String> {
    let opts = case["opts"].clone();
    let dir = std::env::temp_dir().join(format!("dvhub-eebus-sz-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("eebus")).expect("Ordner");
    if opts["noBinary"] != json!(true) {
        use std::os::unix::fs::PermissionsExt;
        let b = dir.join("dvhub-eebus");
        std::fs::write(&b, "#!/bin/sh\n").expect("Datei");
        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o755)).expect("Rechte");
    }
    std::fs::write(dir.join("appliance-id"), "dvhub-test-01\n").expect("Datei");
    std::fs::write(dir.join("eebus/cert.pem"), "x").expect("Datei");
    std::fs::write(dir.join("eebus/key.pem"), "x").expect("Datei");
    if let Some(fs) = opts["files"].as_object() {
        for (name, v) in fs {
            std::fs::write(dir.join("eebus").join(name), v.to_string()).expect("Datei");
        }
    }
    let f = Arc::new(Fake {
        dir: dir.clone(),
        cfg: Mutex::new(base_cfg(&opts, &dir)),
        opts,
        t: Mutex::new(1_796_000_000_000.0),
        ctrl: Mutex::new(Map::new()),
        meter: Mutex::new(json!({"ok": true, "grid_total_w": -2500, "updatedAt": 0})),
        energy: Mutex::new(json!({"importWh": 0, "exportWh": 0})),
        epex: Mutex::new(json!([])),
        logs: Mutex::default(),
        feed_in: Mutex::default(),
        p14a: Mutex::new(0),
        notify: Mutex::default(),
        telemetry: Mutex::default(),
        timers: Mutex::default(),
        intervals: Mutex::default(),
        next_iv: Mutex::new(0),
        ctl: Arc::default(),
        queue: Arc::default(),
        spaet: Arc::default(),
        sink: Mutex::new(None),
        spawn: Mutex::new(None),
    });
    let langsam = f.opts["feedInLangsam"] == json!(true);
    let svc = EebusService::new(f.clone(), &dir);
    let mut prev: HashMap<&'static str, Value> = HashMap::new();
    let steps = case["steps"].as_array().expect("steps");
    let outs = case["out"].as_array().expect("out");
    let mut fehler = None;
    let mut offen: Vec<tokio::task::JoinHandle<Value>> = Vec::new();
    for (k, (step, want)) in steps.iter().zip(outs).enumerate() {
        let mark = (
            f.ctl.lock().expect("Sperre").cmds.len(),
            f.logs.lock().expect("Sperre").len(),
            f.feed_in.lock().expect("Sperre").len(),
            *f.p14a.lock().expect("Sperre"),
            f.notify.lock().expect("Sperre").len(),
            f.telemetry.lock().expect("Sperre").len(),
            f.timers.lock().expect("Sperre").len(),
        );
        *f.spawn.lock().expect("Sperre") = None;
        let sink = f.sink.lock().expect("Sperre").clone();
        let s2 = svc.clone();
        let task = |fut: std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>>| Ret::Task(tokio::spawn(fut));
        let undef = json!("__undefined__");
        let ret = match step["do"].as_str().expect("do") {
            "start" => task(Box::pin(async move {
                s2.start().await;
                json!("__undefined__")
            })),
            "stop" => task(Box::pin(async move {
                let deckel = !s2.status()["applied"]["productionLimitW"].is_null();
                s2.stop().await;
                if langsam && deckel {
                    STOPPS.fetch_add(1, Ordering::SeqCst);
                    OFFEN.fetch_add(LAUFEND.load(Ordering::SeqCst), Ordering::SeqCst);
                }
                json!("__undefined__")
            })),
            "reload" => task(Box::pin(async move {
                s2.reload().await;
                json!("__undefined__")
            })),
            "ev" => {
                if let Some(s) = &sink {
                    f.queue.lock().expect("Sperre").push_back((s.clone(), ChildEvent::Stdout(format!("{}\n", step["ev"]))));
                }
                Ret::None
            }
            "stderr" => {
                if let Some(s) = &sink {
                    let t = step["text"].as_str().unwrap_or_default().to_owned();
                    f.queue.lock().expect("Sperre").push_back((s.clone(), ChildEvent::Stderr(t)));
                }
                Ret::None
            }
            "advance" => {
                *f.t.lock().expect("Sperre") += step["ms"].as_f64().expect("ms");
                Ret::None
            }
            "tick" | "gcp" => {
                let ms = if step["do"] == "tick" { 1000.0 } else { 5000.0 };
                let ivs: Vec<_> =
                    f.intervals.lock().expect("Sperre").iter().filter(|(_, m, _)| *m == ms).map(|(.., g)| g.clone()).collect();
                for g in ivs {
                    g();
                }
                Ret::None
            }
            "timer" => {
                let g = {
                    let mut t = f.timers.lock().expect("Sperre");
                    t.iter_mut().rev().find(|x| !x.2 && x.0 != 10_000.0).map(|x| {
                        x.2 = true;
                        x.1.take()
                    })
                };
                match g {
                    Some(g) => {
                        if let Some(g) = g {
                            g();
                        }
                        Ret::Now(undef.clone())
                    }
                    None => Ret::None,
                }
            }
            "timeouts" => {
                let gs: Vec<_> = {
                    let mut t = f.timers.lock().expect("Sperre");
                    t.iter_mut()
                        .filter(|x| !x.2 && x.0 == 10_000.0)
                        .map(|x| {
                            x.2 = true;
                            x.1.take()
                        })
                        .collect()
                };
                for g in gs.into_iter().flatten() {
                    g();
                }
                Ret::None
            }
            "exit" => {
                if let Some(s) = &sink {
                    s(ChildEvent::Exit(step["code"].as_i64().or(Some(1)), None));
                }
                Ret::None
            }
            "hold" => {
                f.ctl.lock().expect("Sperre").hold = step["n"].as_u64().expect("n");
                Ret::None
            }
            "fail" => {
                f.ctl.lock().expect("Sperre").fail.insert(step["cmd"].as_str().expect("cmd").into(), step["n"].as_u64().expect("n"));
                Ret::None
            }
            "unknown" => {
                f.ctl.lock().expect("Sperre").unknown.insert(step["cmd"].as_str().expect("cmd").into(), step["n"].as_u64().expect("n"));
                Ret::None
            }
            "ctrl" => {
                let mut c = f.ctrl.lock().expect("Sperre");
                for (k, v) in step["set"].as_object().expect("set") {
                    c.insert(k.clone(), v.clone());
                }
                Ret::None
            }
            "meter" => {
                let t = *f.t.lock().expect("Sperre");
                let mut m = step["meter"].clone();
                m["updatedAt"] = json!(t - step["ageMs"].as_f64().unwrap_or(0.0));
                *f.meter.lock().expect("Sperre") = m;
                Ret::None
            }
            "energy" => {
                *f.energy.lock().expect("Sperre") = step["energy"].clone();
                Ret::None
            }
            "epex" => {
                *f.epex.lock().expect("Sperre") = step["data"].clone();
                Ret::None
            }
            "cfg" => {
                let mut c = f.cfg.lock().expect("Sperre");
                for (k, v) in step["eebus"].as_object().expect("eebus") {
                    c["eebus"][k] = v.clone();
                }
                Ret::None
            }
            "call" => {
                let a = step["args"].as_array().expect("args").clone();
                let s = |i: usize| a.get(i).and_then(Value::as_str).unwrap_or_default().to_owned();
                match step["fn"].as_str().expect("fn") {
                    "applyConsumptionShares" => {
                        let until = a.get(1).and_then(Value::as_f64);
                        svc.apply_consumption_shares(&a[0], until, a.get(2).unwrap_or(&Value::Null));
                        Ret::Now(undef.clone())
                    }
                    "resumeAfterEmergencyStop" => Ret::Now(svc.resume_after_emergency_stop()),
                    "setEmsLimit" => {
                        let (ski, w) = (s(0), a.get(1).cloned());
                        task(Box::pin(async move { s2.set_ems_limit(&ski, w.as_ref()).await }))
                    }
                    "setDeviceLimit" => {
                        let (ski, w, d) = (s(0), a.get(1).cloned(), a.get(2).cloned());
                        task(Box::pin(async move { s2.set_device_limit(&ski, w.as_ref(), d.as_ref()).await }))
                    }
                    "setEvCurrentLimits" => {
                        let (ski, amps, uc) = (s(0), a.get(1).cloned(), a.get(2).and_then(|o| o.get("uc")).cloned());
                        task(Box::pin(async move { s2.set_ev_current_limits(&ski, amps.as_ref(), uc.as_ref()).await }))
                    }
                    "setPairing" => {
                        let on = a[0] == json!(true);
                        task(Box::pin(async move { s2.set_pairing(on).await }))
                    }
                    "emergencyStop" => task(Box::pin(async move { s2.emergency_stop().await })),
                    "haltUnreached" => Ret::Now(json!(svc.halt_unreached())),
                    "emergencyStopRetry" => task(Box::pin(async move { s2.emergency_stop_retry().await })),
                    other => panic!("unbekannt {other}"),
                }
            }
            other => panic!("unbekannt {other}"),
        };
        settle(&f, &svc).await;
        let ret = match ret {
            Ret::None => json!("__none__"),
            Ret::Now(v) => v,
            Ret::Task(h) => {
                if h.is_finished() {
                    h.await.expect("Task")
                } else {
                    // Wie ein offenes Promise in Node: läuft weiter, das Ergebnis verfällt.
                    offen.push(h);
                    json!("__pending__")
                }
            }
        };
        if step["ohneNode"] == json!(true) {
            let cmds = Value::Array(f.ctl.lock().expect("Sperre").cmds[mark.0..].to_vec());
            OHNE_NODE.lock().expect("Sperre").push((n, ret, cmds));
            continue;
        }
        let mut got = Map::new();
        got.insert("ret".into(), ret);
        got.insert("cmds".into(), Value::Array(f.ctl.lock().expect("Sperre").cmds[mark.0..].to_vec()));
        got.insert("logs".into(), Value::Array(take(&f.logs, mark.1)));
        got.insert("feedIn".into(), Value::Array(take(&f.feed_in, mark.2)));
        got.insert("p14a".into(), json!(*f.p14a.lock().expect("Sperre") - mark.3));
        got.insert("notify".into(), Value::Array(take(&f.notify, mark.4)));
        got.insert("telemetry".into(), Value::Array(take(&f.telemetry, mark.5)));
        let tms: Vec<Value> = f.timers.lock().expect("Sperre")[mark.6..].iter().map(|x| json!(x.0)).collect();
        got.insert("timers".into(), Value::Array(tms));
        got.insert("spawn".into(), f.spawn.lock().expect("Sperre").clone().unwrap_or(Value::Null));
        let mut exp = Map::new();
        for k in ["ret", "cmds", "logs", "feedIn", "p14a", "notify", "telemetry", "timers", "spawn"] {
            exp.insert(k.into(), want[k].clone());
        }
        for (k, v) in view(&svc, &f) {
            if let Some(w) = want.get(k) {
                prev.insert(k, w.clone());
            }
            exp.insert(k.into(), prev.get(k).cloned().unwrap_or(Value::Null));
            got.insert(k.into(), v);
        }
        let (g, e) = (norm(&Value::Object(got)), norm(&Value::Object(exp)));
        if g != e {
            let mut diff = Vec::new();
            for (k, ev) in e.as_object().expect("obj") {
                let gv = &g[k];
                if gv != ev {
                    diff.push(format!("  {k}:\n    Rust {gv}\n    Node {ev}"));
                }
            }
            fehler = Some(format!("Szenario {n} Schritt {k} {}:\n{}", step, diff.join("\n")));
            break;
        }
    }
    for h in offen {
        h.abort();
    }
    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);
    fehler
}

#[tokio::test(flavor = "current_thread")]
async fn dienst_wie_node() {
    let cases: Vec<Value> = DATA.lines().map(|l| serde_json::from_str(l).expect("Zeile")).collect();
    let schritte: usize = cases.iter().map(|c| c["steps"].as_array().map_or(0, Vec::len)).sum();
    assert!(cases.len() >= 150 && schritte >= 5000, "Vektoren fehlen ({} Läufe, {schritte} Schritte)", cases.len());
    let nur: Option<usize> = std::env::var("EEBUS_SZENARIO").ok().and_then(|s| s.parse().ok());
    let mut fehler = Vec::new();
    for (n, c) in cases.iter().enumerate() {
        if nur.is_some_and(|x| x != n) {
            continue;
        }
        if let Some(e) = lauf(n, c).await {
            fehler.push(e);
        }
    }
    assert!(
        fehler.is_empty(),
        "{} von {} Szenarien weichen ab, erste:\n{}",
        fehler.len(),
        cases.len(),
        fehler.iter().take(2).cloned().collect::<Vec<_>>().join("\n\n")
    );
}

/// Beim Beenden ist die Rücknahme des LPP-Einspeisedeckels geschrieben, wenn `stop()` zurückkehrt; sonst endet der Prozess
/// womöglich vorher und der Wechselrichter bleibt gedrosselt.
#[tokio::test(flavor = "current_thread")]
async fn stopp_wartet_auf_die_deckel_ruecknahme() {
    for (n, l) in DATA.lines().enumerate() {
        let mut c: Value = serde_json::from_str(l).expect("Zeile");
        let feed_in = &c["opts"]["feedIn"];
        if feed_in == "none" || feed_in == "fail" {
            continue;
        }
        // Die Vektoren beenden nie mit aktivem Deckel: gleich nach dem Schritt anhalten, der ihn schreibt.
        let gesetzt = |o: &Value| o["feedIn"].as_array().and_then(|w| w.last()).is_some_and(|w| !w[1].is_null());
        let Some(k) = c["out"].as_array().expect("out").iter().position(gesetzt) else { continue };
        for feld in ["steps", "out"] {
            c[feld].as_array_mut().expect("Liste").truncate(k + 2);
        }
        if c["steps"].as_array().map_or(0, Vec::len) < k + 2 {
            continue;
        }
        c["steps"][k + 1] = json!({"do": "stop"});
        c["opts"]["feedInLangsam"] = json!(true);
        // Der Abgleich mit Node ist hier ohne Belang (andere Reihenfolge durch die langsamen Aufträge).
        let _ = lauf(10_000 + n, &c).await;
    }
    assert!(STOPPS.load(Ordering::SeqCst) >= 1, "kein Lauf beendet mit aktivem Deckel");
    assert_eq!(OFFEN.load(Ordering::SeqCst), 0, "stop() kehrt vor der Rücknahme zurück");
}

fn ohne_node(n: usize) -> Vec<(Value, Value)> {
    OHNE_NODE.lock().expect("Sperre").iter().filter(|x| x.0 == n).map(|x| (x.1.clone(), x.2.clone())).collect()
}

/// Gerät beim Druck getrennt: nicht zurückgesetzt, und zwar sichtbar; wieder da, geht die Freigabe genau einmal hinaus.
#[tokio::test(flavor = "current_thread")]
async fn not_halt_meldet_ein_getrenntes_geraet() {
    let mut c: Value = serde_json::from_str(DATA.lines().nth(52).expect("Lauf 52")).expect("Zeile");
    let k = c["steps"].as_array().expect("steps").iter().position(|s| s["fn"] == "emergencyStop").expect("Halt");
    c["steps"].as_array_mut().expect("steps").truncate(k);
    c["out"].as_array_mut().expect("out").truncate(k);
    let ev = |e: Value| json!({"do": "ev", "ev": e, "ohneNode": true});
    let call = |f: &str| json!({"do": "call", "fn": f, "args": [], "ohneNode": true});
    for s in [
        ev(json!({"ev": "disconnected", "ski": SKI_HP})),
        call("emergencyStop"),
        call("haltUnreached"),
        call("emergencyStopRetry"),
        ev(json!({"ev": "connected", "ski": SKI_HP})),
        ev(json!({"ev": "device_added", "uc": "lpc", "ski": SKI_HP, "entity": "d:_n:HP/1"})),
        call("emergencyStopRetry"),
        call("haltUnreached"),
        call("emergencyStopRetry"),
    ] {
        c["steps"].as_array_mut().expect("steps").push(s);
        c["out"].as_array_mut().expect("out").push(Value::Null);
    }
    assert_eq!(lauf(20_001, &c).await, None);
    let r = ohne_node(20_001);
    let limits = |n: usize| r[n].1.as_array().expect("Liste").iter().filter(|c| c["cmd"] == "device_limit").count();
    assert_eq!((r[1].0["released"].clone(), limits(1)), (json!(0), 0), "{r:?}");
    assert_eq!(r[2].0, json!(format!("{SKI_HP}: nicht zurückgesetzt, Gerät getrennt")));
    assert_eq!((limits(3), limits(4), limits(5)), (0, 0, 0), "getrennt geht nichts hinaus, beim Verbinden nichts von selbst: {r:?}");
    assert_eq!((r[6].0.clone(), limits(6)), (json!({"ok": true, "released": 1}), 1), "{r:?}");
    assert_eq!((r[7].0.clone(), limits(8)), (Value::Null, 0), "{r:?}");
}

/// F1-5: Hat die Wallbox-Steuerung eine eigene Grenze gesetzt, stellt auch die Wiederholung diese wieder her, statt ganz freizugeben.
#[tokio::test(flavor = "current_thread")]
async fn not_halt_wiederholung_stellt_die_grenze_der_wallbox_steuerung_her() {
    let mut c: Value = serde_json::from_str(DATA.lines().nth(52).expect("Lauf 52")).expect("Zeile");
    let k = c["steps"].as_array().expect("steps").iter().position(|s| s["fn"] == "applyConsumptionShares").expect("Anteil") + 1;
    c["steps"].as_array_mut().expect("steps").truncate(k);
    c["out"].as_array_mut().expect("out").truncate(k);
    let ev = |e: Value| json!({"do": "ev", "ev": e, "ohneNode": true});
    let call = |f: &str| json!({"do": "call", "fn": f, "args": [], "ohneNode": true});
    for s in [
        json!({"do": "call", "fn": "setEmsLimit", "args": [SKI_HP, 8000], "ohneNode": true}),
        json!({"do": "ctrl", "set": {"discretionaryWritesPaused": true, "_notHaltNeutralizing": true}, "ohneNode": true}),
        ev(json!({"ev": "disconnected", "ski": SKI_HP})),
        call("emergencyStop"),
        ev(json!({"ev": "connected", "ski": SKI_HP})),
        ev(json!({"ev": "device_added", "uc": "lpc", "ski": SKI_HP, "entity": "d:_n:HP/1"})),
        json!({"do": "fail", "cmd": "device_limit", "n": 1, "ohneNode": true}),
        call("emergencyStopRetry"),
        call("emergencyStopRetry"),
        call("haltUnreached"),
        call("emergencyStopRetry"),
    ] {
        c["steps"].as_array_mut().expect("steps").push(s);
        c["out"].as_array_mut().expect("out").push(Value::Null);
    }
    assert_eq!(lauf(20_003, &c).await, None);
    let r = ohne_node(20_003);
    let limits = |n: usize| {
        let l = r[n].1.as_array().expect("Liste").iter().filter(|c| c["cmd"] == "device_limit");
        l.map(|c| (c["active"].clone(), c["w"].clone())).collect::<Vec<_>>()
    };
    let ems = vec![(json!(true), json!(8000))];
    assert_eq!((r[7].0["ok"].clone(), limits(7)), (json!(false), ems.clone()), "{r:?}");
    assert_eq!((r[8].0.clone(), limits(8)), (json!({"ok": true, "released": 1}), ems), "{r:?}");
    assert_eq!((r[9].0.clone(), limits(10)), (Value::Null, vec![]), "{r:?}");
}

/// Der Dienst startet beim Druck gerade neu: Eine geltende eigene Vorgabe ist offen, bis das Gerät wieder da ist und die Freigabe genau
/// einmal bekommt. Ohne eigene Vorgabe bleibt es still.
#[tokio::test(flavor = "current_thread")]
async fn not_halt_waehrend_eebus_neu_startet() {
    let mut c: Value = serde_json::from_str(DATA.lines().nth(52).expect("Lauf 52")).expect("Zeile");
    let k = c["steps"].as_array().expect("steps").iter().position(|s| s["fn"] == "emergencyStop").expect("Halt");
    c["steps"].as_array_mut().expect("steps").truncate(k);
    c["out"].as_array_mut().expect("out").truncate(k);
    let ev = |e: Value| json!({"do": "ev", "ev": e, "ohneNode": true});
    let call = |f: &str| json!({"do": "call", "fn": f, "args": [], "ohneNode": true});
    let exit = || json!({"do": "exit", "ohneNode": true});
    for s in [
        exit(),
        call("emergencyStop"),
        call("haltUnreached"),
        call("emergencyStopRetry"),
        json!({"do": "timer", "ohneNode": true}),
        ev(json!({"ev": "ready", "ski": "dddddddddddddddddddddddddddddddddddddddd", "ship_id": "x", "qr": "x", "port": 4799})),
        ev(json!({"ev": "connected", "ski": SKI_HP})),
        ev(json!({"ev": "device_added", "uc": "lpc", "ski": SKI_HP, "entity": "d:_n:HP/1"})),
        call("emergencyStopRetry"),
        call("haltUnreached"),
        exit(),
        call("haltUnreached"),
        call("emergencyStopRetry"),
    ] {
        c["steps"].as_array_mut().expect("steps").push(s);
        c["out"].as_array_mut().expect("out").push(Value::Null);
    }
    assert_eq!(lauf(20_002, &c).await, None);
    let r = ohne_node(20_002);
    let limits = |n: usize| r[n].1.as_array().expect("Liste").iter().filter(|c| c["cmd"] == "device_limit").count();
    assert_eq!(r[2].0, json!(format!("{SKI_HP}: EEBUS startet neu, noch nicht zurückgesetzt")), "{r:?}");
    assert_eq!((0..8).map(limits).sum::<usize>(), 0, "beim Neustart geht nichts von selbst hinaus: {r:?}");
    assert_eq!((r[8].0.clone(), limits(8)), (json!({"ok": true, "released": 1}), 1), "{r:?}");
    assert_eq!((r[9].0.clone(), r[11].0.clone()), (Value::Null, Value::Null), "freigegeben: still, auch beim nächsten Neustart: {r:?}");
    assert_eq!((r[12].0["ok"].clone(), limits(12)), (json!(true), 0), "{r:?}");
}

/// Not-Halt-Wiederholung: nur die Freigabe, die das Gerät nicht angenommen hat, geht noch einmal hinaus – nach Erfolg nichts mehr.
#[tokio::test(flavor = "current_thread")]
async fn not_halt_wiederholt_nur_die_gescheiterte_freigabe() {
    let mut c: Value = DATA
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("Zeile"))
        .find(|c| {
            let last = |k: usize| c["out"][k]["ret"]["error"].as_str().is_some_and(|e| e.ends_with("write failed"));
            c["steps"].as_array().expect("steps").iter().enumerate().any(|(k, s)| s["fn"] == "emergencyStop" && last(k))
        })
        .expect("Lauf mit gescheiterter Freigabe");
    let k = c["steps"].as_array().expect("steps").iter().position(|s| s["fn"] == "emergencyStop").expect("Halt");
    c["steps"].as_array_mut().expect("steps").truncate(k + 1);
    c["out"].as_array_mut().expect("out").truncate(k + 1);
    let retry = json!({"do": "call", "fn": "emergencyStopRetry", "args": [], "ohneNode": true});
    for s in [json!({"do": "fail", "cmd": "device_limit", "n": 1, "ohneNode": true}), retry.clone(), retry.clone(), retry] {
        c["steps"].as_array_mut().expect("steps").push(s);
        c["out"].as_array_mut().expect("out").push(Value::Null);
    }
    assert_eq!(lauf(20_000, &c).await, None);
    let r = ohne_node(20_000);
    let cmds = |n: usize| r[n].1.as_array().expect("Liste").iter().map(|c| (c["cmd"].clone(), c["active"].clone())).collect::<Vec<_>>();
    assert_eq!((r[1].0["ok"].clone(), cmds(1)), (json!(false), vec![(json!("device_limit"), json!(false))]), "{r:?}");
    assert_eq!((r[2].0.clone(), cmds(2)), (json!({"ok": true, "released": 1}), vec![(json!("device_limit"), json!(false))]), "{r:?}");
    assert_eq!((r[3].0.clone(), cmds(3)), (json!({"ok": true, "skipped": "nothing_open"}), vec![]), "{r:?}");
}

// ── Ausfall des Hilfsprozesses (T11-4, T11-5) ─────────────────────────────────────────────────────────────────────

fn neu(name: &str, opts: Value) -> (Arc<Fake>, Arc<EebusService>) {
    let dir = std::env::temp_dir().join(format!("eebus-ausfall-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("eebus")).expect("Ordner");
    {
        use std::os::unix::fs::PermissionsExt;
        let b = dir.join("dvhub-eebus");
        std::fs::write(&b, "#!/bin/sh\n").expect("Datei");
        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o755)).expect("Rechte");
    }
    std::fs::write(dir.join("appliance-id"), "dvhub-test-01\n").expect("Datei");
    std::fs::write(dir.join("eebus/cert.pem"), "x").expect("Datei");
    std::fs::write(dir.join("eebus/key.pem"), "x").expect("Datei");
    let f = Arc::new(Fake {
        dir: dir.clone(),
        cfg: Mutex::new(base_cfg(&opts, &dir)),
        opts,
        t: Mutex::new(1_796_000_000_000.0),
        ctrl: Mutex::new(Map::new()),
        meter: Mutex::new(json!({"ok": true, "grid_total_w": -2500, "updatedAt": 0})),
        energy: Mutex::new(json!({"importWh": 0, "exportWh": 0})),
        epex: Mutex::new(json!([])),
        logs: Mutex::default(),
        feed_in: Mutex::default(),
        p14a: Mutex::new(0),
        notify: Mutex::default(),
        telemetry: Mutex::default(),
        timers: Mutex::default(),
        intervals: Mutex::default(),
        next_iv: Mutex::new(0),
        ctl: Arc::default(),
        queue: Arc::default(),
        spaet: Arc::default(),
        sink: Mutex::new(None),
        spawn: Mutex::new(None),
    });
    let svc = EebusService::new(f.clone(), &dir);
    (f, svc)
}

async fn zeile(f: &Fake, svc: &Arc<EebusService>, e: Value) {
    let s = f.sink.lock().expect("Sperre").clone().expect("Hilfsprozess");
    s(ChildEvent::Stdout(format!("{e}\n")));
    settle(f, svc).await;
}

/// Eine Sekunde: Uhr und die 1-s-Takte.
fn sekunde(f: &Fake) {
    *f.t.lock().expect("Sperre") += 1000.0;
    let ivs: Vec<_> = f.intervals.lock().expect("Sperre").iter().filter(|(_, m, _)| *m == 1000.0).map(|(.., g)| g.clone()).collect();
    for g in ivs {
        g();
    }
}

/// Fälligen Neustart des Hilfsprozesses ausführen; Wartezeit in s.
async fn neustart(f: &Fake, svc: &Arc<EebusService>, mut je_sekunde: impl FnMut()) -> u32 {
    let (ms, g) = {
        let mut t = f.timers.lock().expect("Sperre");
        let x = t.iter_mut().rev().find(|x| !x.2 && x.1.is_some()).expect("Neustart geplant");
        x.2 = true;
        (x.0, x.1.take().expect("Aufruf"))
    };
    let s = (ms / 1000.0) as u32;
    for _ in 0..s {
        sekunde(f);
        je_sekunde();
    }
    g();
    settle(f, svc).await;
    s
}

fn lpc(svc: &EebusService) -> String {
    svc.status()["grid"]["lpc"]["state"].as_str().unwrap_or_default().to_owned()
}
fn grenze(f: &Fake) -> Value {
    f.ctrl.lock().expect("Sperre").get("eebusConsumptionLimitW").cloned().unwrap_or(Value::Null)
}

async fn verbunden(name: &str) -> (Arc<Fake>, Arc<EebusService>) {
    let (f, svc) = neu(name, json!({"feedInWritable": true, "pvKwp": 10, "wache": true}));
    svc.start().await;
    settle(&f, &svc).await;
    zeile(&f, &svc, json!({"ev":"ready","ski":"dddddddddddddddddddddddddddddddddddddddd","ship_id":"x","qr":"x","port":4799})).await;
    zeile(&f, &svc, json!({"ev":"connected","ski":SKI_BOX})).await;
    zeile(&f, &svc, json!({"ev":"grid_heartbeat_state","lpc_ok":true,"lpp_ok":true})).await;
    assert_eq!(lpc(&svc), "unlimited_controlled");
    (f, svc)
}

/// T11-4: Der Hilfsprozess läuft, antwortet aber nicht mehr → beenden und neu starten; ohne neuen Herzschlag Failsafe.
#[tokio::test(flavor = "current_thread")]
async fn haengender_hilfsprozess_wird_beendet() {
    let (f, svc) = verbunden("haenger").await;
    f.ctl.lock().expect("Sperre").hold = u64::MAX;
    let mut s = 0;
    while svc.status()["status"] == "running" && s < 600 {
        sekunde(&f);
        settle(&f, &svc).await;
        s += 1;
    }
    assert_eq!(svc.status()["status"], "restarting");
    assert!((30..=90).contains(&s), "nach {s} s erkannt");
    assert!(f.logs.lock().expect("Sperre").iter().any(|l| l[0] == "eebus_hang"));
    neustart(&f, &svc, || ()).await;
    for _ in 0..121 {
        sekunde(&f);
    }
    assert_eq!((lpc(&svc).as_str(), grenze(&f)), ("failsafe", json!(4200)));
}

/// F1-6: Der Hilfsprozess hängt schon beim Start und meldet nie `ready` → ebenso beenden und neu starten.
#[tokio::test(flavor = "current_thread")]
async fn beim_start_haengender_hilfsprozess_wird_beendet() {
    let (f, svc) = neu("starthaenger", json!({"feedInWritable": true, "pvKwp": 10, "wache": true}));
    svc.start().await;
    settle(&f, &svc).await;
    f.ctl.lock().expect("Sperre").hold = u64::MAX;
    for runde in 0..3 {
        assert_eq!(svc.status()["status"], "starting", "Runde {runde}");
        let mut s = 0;
        while svc.status()["status"] == "starting" && s < 600 {
            sekunde(&f);
            settle(&f, &svc).await;
            s += 1;
        }
        assert_eq!(svc.status()["status"], "restarting", "Runde {runde}");
        assert!((30..=90).contains(&s), "nach {s} s erkannt");
        neustart(&f, &svc, || ()).await;
    }
    // Danach startet er normal.
    f.ctl.lock().expect("Sperre").hold = 0;
    zeile(&f, &svc, json!({"ev":"ready","ski":"dddddddddddddddddddddddddddddddddddddddd","ship_id":"x","qr":"x","port":4799})).await;
    assert_eq!(svc.status()["status"], "running");
}

/// Gegenprobe: Er meldet von sich aus nichts, beantwortet aber die Nachfrage → bleibt stehen.
#[tokio::test(flavor = "current_thread")]
async fn stiller_hilfsprozess_bleibt() {
    let (f, svc) = verbunden("still").await;
    let mut gesehen = 0;
    for _ in 0..1800 {
        sekunde(&f);
        let n = f.ctl.lock().expect("Sperre").cmds.iter().filter(|c| c["cmd"] == "status").count();
        if n > gesehen {
            gesehen = n;
            settle(&f, &svc).await; // die Attrappe antwortet
        }
    }
    assert_eq!((svc.status()["status"].clone(), lpc(&svc).as_str()), (json!("running"), "unlimited_controlled"));
    assert!((20..=120).contains(&gesehen), "{gesehen} Nachfragen in 30 min");
}

/// T11-5: Der Hilfsprozess stürzt immer wieder ab → Failsafe nach 120 s, nicht nie; danach wie bei jedem Ausfall frei.
#[tokio::test(flavor = "current_thread")]
async fn absturzschleife_erreicht_den_failsafe() {
    let (f, svc) = neu("schleife", json!({"feedInWritable": true, "pvKwp": 10, "wache": true}));
    svc.start().await;
    settle(&f, &svc).await;
    let (mut s, mut zustaende) = (0_u32, Vec::<(String, u32)>::new());
    while s < 4 * 3600 {
        let sink = f.sink.lock().expect("Sperre").clone().expect("Hilfsprozess");
        sink(ChildEvent::Exit(Some(1), None));
        settle(&f, &svc).await;
        s += neustart(&f, &svc, || {
            let z = lpc(&svc);
            match zustaende.last_mut() {
                Some((l, n)) if *l == z => *n += 1,
                _ => zustaende.push((z, 1)),
            }
        })
        .await;
    }
    let folge: Vec<&str> = zustaende.iter().map(|(z, _)| z.as_str()).collect();
    assert_eq!(folge, ["init", "failsafe", "unlimited_autonomous"], "{zustaende:?}");
    assert!((115..=125).contains(&zustaende[0].1) && (7190..=7265).contains(&zustaende[1].1), "{zustaende:?}");
    // Kommt der Hilfsprozess wieder hoch und die Steuerbox meldet sich, gilt sie sofort.
    zeile(&f, &svc, json!({"ev":"grid_heartbeat_state","lpc_ok":true,"lpp_ok":true})).await;
    assert_eq!(lpc(&svc), "unlimited_controlled");
}

/// Aus- und wieder eingeschaltet ist kein Absturz: Die Startphase beginnt neu, auch nach einem abgelaufenen Failsafe.
#[tokio::test(flavor = "current_thread")]
async fn aus_und_einschalten_beginnt_die_startphase_neu() {
    let (f, svc) = neu("aus-ein", json!({"feedInWritable": true, "pvKwp": 10, "wache": true}));
    svc.start().await;
    settle(&f, &svc).await;
    for _ in 0..100 {
        sekunde(&f);
    }
    assert_eq!(lpc(&svc), "init");
    let aus_ein = async || {
        let s2 = svc.clone();
        let stopp = tokio::spawn(async move { s2.stop().await });
        settle(&f, &svc).await;
        let sink = f.sink.lock().expect("Sperre").clone().expect("Hilfsprozess");
        sink(ChildEvent::Exit(Some(0), None));
        stopp.await.expect("Stopp");
        svc.start().await;
        settle(&f, &svc).await;
    };
    aus_ein().await;
    for _ in 0..100 {
        sekunde(&f);
    }
    assert_eq!(lpc(&svc), "init", "volle 120 s ab dem Einschalten");
    // Abgestürzt, vor dem Neustart aus- und wieder eingeschaltet: ebenso.
    let sink = f.sink.lock().expect("Sperre").clone().expect("Hilfsprozess");
    sink(ChildEvent::Exit(Some(1), None));
    settle(&f, &svc).await;
    svc.stop().await;
    svc.start().await;
    settle(&f, &svc).await;
    for _ in 0..100 {
        sekunde(&f);
    }
    assert_eq!(lpc(&svc), "init");
}

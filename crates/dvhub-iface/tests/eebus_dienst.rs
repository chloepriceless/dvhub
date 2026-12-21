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
    fn cfg(&self) -> Value {
        self.cfg.lock().expect("Sperre").clone()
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

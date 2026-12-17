//! Lauf-Auslöser wie Node (`eos-run-trigger.js` @84694cce) gegen Golden-Fälle aus `testdata/gen-run-trigger.mjs`:
//! reine Bausteine (`isRecoverableDataGap`, `planControlFor`, `nextBoundaryMs`, `alignStartSolution`) und Abläufe mit
//! eingespielter Uhr, Zeitgebern und vorbereiteten Antworten. Verglichen wird die ganze Spur (Aufrufe samt Lauf-Körper,
//! Protokolle, Antworten, Zeitgeber je Schritt, `eosRun`, laufend, Warmstart-Merker). Voller Satz über
//! `DVHUB_TRIGGER_GOLDEN`.

#![allow(clippy::unwrap_used)]

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use dvhub_optimizer::eos_run_trigger::{
    Fired, RunDeps, RunTrigger, align_start_solution, dvhub_triggers_eos_runs, is_recoverable_data_gap, next_boundary_ms, plan_control_for,
};
use serde_json::{Map, Value, json};

fn diff(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    if out.len() > 10 {
        return;
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.as_f64() != y.as_f64() {
                out.push(format!("{path}: rust {x} node {y}"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(&format!("{path}/{k}"), p, q, out),
                    (p, q) => out.push(format!("{path}/{k}: rust {p:?} node {q:?}")),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                diff(&format!("{path}[{i}]"), p, q, out);
            }
            if x.len() != y.len() {
                out.push(format!("{path}: Länge rust {} node {}", x.len(), y.len()));
            }
        }
        _ => {
            if a != b {
                out.push(format!("{path}: rust {a} node {b}"));
            }
        }
    }
}

/// `{"$num": "NaN"}` → NaN, sonst JS `Number(x)`.
fn num(v: &Value) -> f64 {
    match v.get("$num").and_then(Value::as_str) {
        Some("Infinity") => f64::INFINITY,
        Some("-Infinity") => f64::NEG_INFINITY,
        Some(_) => f64::NAN,
        None => dvhub_config::js::to_number(Some(v)),
    }
}

struct D {
    now: Mutex<f64>,
    active: Mutex<bool>,
    cfg: Value,
    queues: Mutex<HashMap<String, VecDeque<Value>>>,
    trace: Mutex<Vec<Value>>,
    tm: Mutex<Vec<Value>>,
    eos_run: Mutex<Option<Map<String, Value>>>,
    follow: Mutex<VecDeque<Value>>,
    trig: OnceLock<Arc<RunTrigger>>,
}

impl D {
    fn t(&self, v: Value) {
        self.trace.lock().unwrap().push(v);
    }
    fn take(&self, name: &str) -> Option<Value> {
        self.queues.lock().unwrap().get_mut(name).and_then(VecDeque::pop_front)
    }
    fn deliver(o: Option<Value>, def: Value) -> Result<Value, String> {
        let o = o.unwrap_or(def);
        if let Some(e) = o.get("throw") {
            return Err(e.as_str().unwrap_or_default().to_string());
        }
        Ok(o.get("ret").cloned().unwrap_or(Value::Null))
    }
    fn has(&self, k: &str) -> bool {
        self.cfg[k] == json!(true)
    }
}

#[async_trait]
impl RunDeps for D {
    fn now(&self) -> f64 {
        *self.now.lock().unwrap()
    }
    fn is_active(&self) -> bool {
        *self.active.lock().unwrap()
    }
    fn interval_sec(&self) -> Value {
        self.cfg["intervalSec"].clone()
    }
    fn slot_sec(&self) -> Value {
        self.cfg["slotSec"].clone()
    }
    fn horizon_hours(&self) -> Value {
        self.cfg["horizon"].clone()
    }
    fn control_info(&self) -> Result<Value, String> {
        if self.cfg["control"] == json!("throw") { Err("x".into()) } else { Ok(self.cfg["control"].clone()) }
    }
    fn has_prepare(&self) -> bool {
        self.has("hasPrepare")
    }
    async fn prepare_run(&self) -> Result<Value, String> {
        self.t(json!({"call": "prepare"}));
        Self::deliver(self.take("prepare"), json!({"ret": {"ok": true}}))
    }
    fn has_verify_before(&self) -> bool {
        self.has("hasVerifyBefore")
    }
    async fn verify_before_run(&self) -> Result<Value, String> {
        self.t(json!({"call": "verifyBefore"}));
        Self::deliver(self.take("verifyBefore"), json!({"ret": {"ok": true, "applies": false}}))
    }
    async fn collect_soc(&self) -> Result<Value, String> {
        self.t(json!({"call": "soc"}));
        Self::deliver(self.take("soc"), json!({"ret": {"soc": {"battery1": 50}}}))
    }
    async fn post_optimize(&self, body: Value, timeout_ms: f64) -> Result<Value, String> {
        self.t(json!({"call": "post", "body": body, "timeoutMs": timeout_ms}));
        let o = self.take("post").unwrap_or_else(|| json!({"ret": {"ok": true, "data": {}}}));
        *self.now.lock().unwrap() += o.get("advanceMs").and_then(Value::as_f64).unwrap_or(0.0);
        for n in o.get("nested").and_then(Value::as_array).cloned().unwrap_or_default() {
            let trig = self.trig.get().unwrap().clone();
            let reason = n["reason"].as_str().unwrap_or_default().to_string();
            let res = if n["op"] == "kick" { trig.kick(&reason, self).await } else { trig.trigger(&reason, self).await };
            self.t(json!({"nested": n, "res": res}));
        }
        Self::deliver(Some(o), Value::Null)
    }
    fn has_verify_after(&self) -> bool {
        self.has("hasVerifyAfter")
    }
    async fn verify_after_run(&self, run: Value) -> Result<Value, String> {
        self.t(json!({"call": "verifyAfter", "run": run}));
        Self::deliver(self.take("verifyAfter"), json!({"ret": {"ok": true}}))
    }
    async fn on_solution(&self) -> Result<(), String> {
        self.t(json!({"call": "onSolution"}));
        Self::deliver(self.take("onSolution"), json!({"ret": null})).map(|_| ())
    }
    fn eos_status(&self) -> Value {
        let o = self.take("eosStatus");
        self.t(json!({"call": "eosStatus"}));
        o.and_then(|o| o.get("ret").cloned()).unwrap_or(Value::Null)
    }
    fn has_recover(&self) -> bool {
        self.has("hasRecover")
    }
    fn recover(&self, reason: &str) {
        self.t(json!({"call": "recover", "reason": reason}));
        if self.has("recoverTriggers") {
            self.follow.lock().unwrap().push_back(json!({"op": "trigger", "reason": "recover:data_gap"}));
        }
    }
    fn publish(&self, patch: Map<String, Value>) {
        let mut g = self.eos_run.lock().unwrap();
        let m = g.get_or_insert_with(Map::new);
        for (k, v) in patch {
            m.insert(k, v);
        }
    }
    fn log(&self, kind: &str, data: Value) {
        self.t(json!({"log": kind, "data": data}));
    }
    fn timer_set(&self, id: u64, ms: f64) {
        self.tm.lock().unwrap().push(json!({"set": id, "ms": ms}));
    }
    fn timer_clear(&self, id: u64) {
        self.tm.lock().unwrap().push(json!({"clear": id}));
    }
}

async fn run_op(trig: &Arc<RunTrigger>, d: &D, o: &Value) {
    let reason = o["reason"].as_str().unwrap_or_default();
    match o["op"].as_str().unwrap() {
        "start" => trig.start(d),
        "stop" => trig.stop(d),
        "setActive" => *d.active.lock().unwrap() = o["v"] == json!(true),
        "advance" => *d.now.lock().unwrap() += o["ms"].as_f64().unwrap(),
        "trigger" => {
            let r = trig.trigger(reason, d).await;
            d.t(json!({"res": r}));
        }
        "kick" => {
            let r = trig.kick(reason, d).await;
            d.t(json!({"res": r}));
        }
        "fire" => {
            let mut ts = trig.timers();
            ts.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
            let Some(&(id, at, _)) = ts.first() else {
                d.t(json!({"fire": null}));
                return;
            };
            {
                let mut n = d.now.lock().unwrap();
                if at > *n {
                    *n = at;
                }
            }
            d.t(json!({"fire": id, "now": d.now()}));
            match trig.fire(id, d) {
                Fired::Run { carried } => {
                    trig.run_boundary(carried, d).await;
                }
                Fired::Kick(r) => {
                    let res = trig.kick(&r, d).await;
                    d.t(json!({"res": res}));
                }
                Fired::Nothing => {}
            }
        }
        x => panic!("Schritt {x}"),
    }
}

async fn play(c: &Value) -> Vec<String> {
    let mut queues = HashMap::new();
    for (k, v) in c["queues"].as_object().unwrap() {
        queues.insert(k.clone(), v.as_array().unwrap().iter().cloned().collect::<VecDeque<_>>());
    }
    let d = Arc::new(D {
        now: Mutex::new(c["start"].as_f64().unwrap()),
        active: Mutex::new(c["cfg"]["active"] == json!(true)),
        cfg: c["cfg"].clone(),
        queues: Mutex::new(queues),
        trace: Mutex::default(),
        tm: Mutex::default(),
        eos_run: Mutex::default(),
        follow: Mutex::default(),
        trig: OnceLock::new(),
    });
    let trig = Arc::new(RunTrigger::new(d.now()));
    d.trig.set(trig.clone()).ok().unwrap();
    for o in c["ops"].as_array().unwrap() {
        d.t(json!({"op": o}));
        run_op(&trig, &d, o).await;
        loop {
            let f = d.follow.lock().unwrap().pop_front();
            let Some(f) = f else { break };
            d.t(json!({"op": f, "follow": true}));
            run_op(&trig, &d, &f).await;
        }
        let tm = std::mem::take(&mut *d.tm.lock().unwrap());
        d.t(json!({"timers": tm}));
        let er = d.eos_run.lock().unwrap().clone().map_or(Value::Null, Value::Object);
        d.t(json!({"eosRun": er, "running": trig.is_running(), "last": trig.last_start_solution()}));
    }
    let got = Value::Array(d.trace.lock().unwrap().clone());
    let mut out = Vec::new();
    diff("", &got, &c["trace"], &mut out);
    out
}

fn pure(fname: &str, args: &[Value]) -> Value {
    match fname {
        "isRecoverableDataGap" => json!(is_recoverable_data_gap(args.first())),
        // Abweichung S13-P1h: im Prozess stößt DVhub immer an; die Node-Regel (Option `eosStartAfterPreviousRun`) wird hier
        // aus der Eingabe abgeleitet, die Gleichheit prüft nur die übrigen Fälle.
        "dvhubTriggersEosRuns" => {
            json!(dvhub_triggers_eos_runs(&args[0]) && args[0].pointer("/optimizer/eosStartAfterPreviousRun") != Some(&json!(true)))
        }
        "planControlFor" => plan_control_for(Some(&args[0]), if args[1].is_null() { f64::NAN } else { num(&args[1]) }),
        "nextBoundaryMs" => json!(next_boundary_ms(num(&args[0]), num(&args[1]))),
        "alignStartSolution" => {
            let a = &args[0];
            align_start_solution(
                a.get("genes"),
                num(&a["geneStartMs"]),
                a.get("previousSlots"),
                a.get("currentSlots"),
                num(&a["slotMs"]),
                num(&a["runStartMs"]),
            )
            .map_or(Value::Null, |x| x.to_json())
        }
        f => panic!("{f}"),
    }
}

async fn run_file(p: &Path) -> (usize, usize) {
    let text = std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let (mut fns, mut cases) = (0, 0);
    let mut fails = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).unwrap();
        if let Some(c) = v.get("case") {
            cases += 1;
            let out = play(c).await;
            if !out.is_empty() {
                fails.push(format!("{}: {}", c["id"], out.join(" | ")));
            }
        } else {
            fns += 1;
            let got = pure(v["fn"].as_str().unwrap(), v["args"].as_array().unwrap());
            let mut out = Vec::new();
            diff("", &got, &v["result"], &mut out);
            if !out.is_empty() {
                fails.push(format!("{} {}: {}", v["fn"], v["args"], out.join(" | ")));
            }
        }
    }
    if let Ok(f) = std::env::var("DVHUB_TRIGGER_FAILS") {
        std::fs::write(f, fails.join("\n")).unwrap();
    }
    assert!(fails.is_empty(), "{} Abweichungen:\n{}", fails.len(), fails.iter().take(8).cloned().collect::<Vec<_>>().join("\n"));
    (fns, cases)
}

#[tokio::test]
async fn golden_repo() {
    let (f, c) = run_file(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/vectors/eos-run-trigger.jsonl")).await;
    assert!(f >= 300 && c >= 40, "{f} Bausteine, {c} Abläufe");
}

#[tokio::test]
async fn golden_voll() {
    let Ok(p) = std::env::var("DVHUB_TRIGGER_GOLDEN") else {
        eprintln!("DVHUB_TRIGGER_GOLDEN nicht gesetzt – voller Satz übersprungen");
        return;
    };
    let (f, c) = run_file(Path::new(&p)).await;
    eprintln!("{f} Bausteine, {c} Abläufe gleich");
}

/// S13-Planer P1: die übernommene Node-Einstellung `eosStartAfterPreviousRun=true` darf den DVhub-Auslöser des Kerns im
/// Prozess nicht abschalten (er rechnet nur auf Anstoß). Vorher rot: `false`, `is_active` blieb aus.
#[test]
fn alte_eigentakt_einstellung_schaltet_den_ausloeser_nicht_ab() {
    assert!(dvhub_triggers_eos_runs(&json!({"optimizer": {"eosStartAfterPreviousRun": true}})));
}

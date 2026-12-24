//! Spur-Abspieltest des Peak-Shaving-Dienstes (`dvhub_grid::peak_shaving_peak_shaving`) gegen Node `createPeakShaving`
//! @84694cce. Die Spur (`tests/data/ps-service.jsonl.gz`, Werkzeug `tools/ps-trace.mjs`) kommt aus den sechs
//! Node-Testdateien `peak-shaving-*.test.js`: je Ereignis Konfig/Zustand beim Eintritt, jeder Aufruf an ctx/deps in
//! Reihenfolge (Wanduhr, monotone Uhr, Datenbank, Akku-Hilfe, EOS-Abgleich, Protokoll), danach
//! `state.ctrl._peakShaving` und das Viertelstunden-Budget. Rust muss dieselben Aufrufe in derselben Reihenfolge mit
//! denselben Argumenten machen und dasselbe Ergebnis liefern.

use async_trait::async_trait;
use dvhub_config::js::normalize_numbers;
use dvhub_grid::peak_shaving_peak_shaving::{PeakStore, PsCap, PsEnv, PsService};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;

const SPUR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/ps-service.jsonl.gz");

fn spur_text() -> String {
    let path = std::env::var("DVHUB_PS_SPUR").unwrap_or_else(|_| SPUR.to_string());
    if !path.ends_with(".gz") {
        return std::fs::read_to_string(&path).expect("Spur");
    }
    let out = std::process::Command::new("gzip").args(["-dc", &path]).output().expect("gzip fehlt");
    assert!(out.status.success(), "gzip -dc {path}");
    String::from_utf8(out.stdout).expect("UTF-8")
}

/// `$undefined` in Objekten fällt weg (in Listen `null`), `$num` (NaN/Infinity) wird `null` wie bei `JSON.stringify`.
fn dec(v: &Value) -> Value {
    let mut out = match v {
        Value::Object(m) if m.contains_key("$undefined") || m.contains_key("$num") => Value::Null,
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(_, x)| !matches!(x, Value::Object(o) if o.contains_key("$undefined")))
                .map(|(k, x)| (k.clone(), dec(x)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(dec).collect()),
        x => x.clone(),
    };
    normalize_numbers(&mut out);
    out
}

fn diff(a: &Value, b: &Value, path: &str) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys()) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => {
                        if let Some(d) = diff(p, q, &format!("{path}.{k}")) {
                            return Some(d);
                        }
                    }
                    (p, q) => return Some(format!("{path}.{k}: rust={p:?} node={q:?}")),
                }
            }
            None
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            x.iter().zip(y).enumerate().find_map(|(i, (p, q))| diff(p, q, &format!("{path}[{i}]")))
        }
        (Value::Number(x), Value::Number(y)) if x.as_f64() == y.as_f64() => None,
        _ if a == b => None,
        _ => Some(format!("{path}: rust={a} node={b}")),
    }
}

fn cap_of(s: &str) -> Vec<PsCap> {
    match s {
        "telemetryStore.getGridImportPeak" => vec![PsCap::GridImportPeak],
        "telemetryStore.getPeakBillingMonths" => vec![PsCap::PeakBillingMonths],
        "batteryAssist.request" | "gridConnection.batteryAssist" => vec![PsCap::AssistRequest],
        "batteryAssist.release" => vec![PsCap::AssistRelease],
        "batteryAssist.status" => vec![PsCap::AssistStatus],
        "eosConfigSync.sync" => vec![PsCap::EosConfigSync],
        _ => vec![],
    }
}

struct Inner {
    ext: Vec<Value>,
    i: usize,
    err: Option<String>,
    cfg: Value,
    state: Value,
    has: HashSet<PsCap>,
    /// `state.ctrl._peakShaving` (Rust-Sicht nach den Schreibzugriffen des Dienstes)
    ps: Value,
    /// Der Test-Stub von `eosConfigSync.sync` ruft synchron `ctx.peakShaving.eosTargetW()` (Ereignis `nested`): dessen
    /// Uhrzugriff gehört zum Stub, nicht zum Dienst.
    nested_eos: bool,
}

impl Inner {
    fn fail(&mut self, msg: String) {
        if self.err.is_none() {
            self.err = Some(format!("ext[{}]: {msg}", self.i));
        }
    }
    fn next(&mut self, label: &str) -> Option<Value> {
        let Some(e) = self.ext.get(self.i).cloned() else {
            self.fail(format!("Rust ruft {label}, Node nichts mehr"));
            return None;
        };
        let got = e.get("cb").or_else(|| e.get("clock")).and_then(Value::as_str).unwrap_or("?");
        if got != label {
            self.fail(format!("Rust ruft {label}, Node {got}"));
            return None;
        }
        self.i += 1;
        Some(e)
    }
    fn args_eq(&mut self, e: &Value, mut want: Value) {
        let got = dec(e.get("args").unwrap_or(&Value::Null));
        normalize_numbers(&mut want);
        if let Some(d) = diff(&want, &got, "args") {
            let cb = e.get("cb").and_then(Value::as_str).unwrap_or("?").to_string();
            self.fail(format!("{cb} {d}"));
        }
    }
    fn clock(&mut self, label: &str) -> f64 {
        self.next(label).and_then(|e| e.get("result").and_then(Value::as_f64)).unwrap_or(f64::NAN)
    }
    fn settled(&mut self, label: &str, args: Value) -> Result<Value, String> {
        let Some(e) = self.next(label) else { return Err("–".into()) };
        self.args_eq(&e, args);
        if let Some(r) = e.get("rejected") {
            return Err(r.as_str().unwrap_or("").into());
        }
        Ok(e.get("resolved").map_or(Value::Null, dec))
    }
}

struct Replay(Mutex<Inner>);

impl Replay {
    fn with<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> T {
        f(&mut self.0.lock().expect("lock"))
    }
}

impl PsEnv for Replay {
    fn now(&mut self) -> f64 {
        self.with(|r| r.clock("now"))
    }
    fn mono(&mut self) -> f64 {
        self.with(|r| r.clock("mono"))
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.with(|r| r.cfg.clone()).into()
    }
    fn state(&mut self) -> Value {
        self.with(|r| {
            let mut s = r.state.clone();
            if s.is_object() {
                if s.get("ctrl").is_none_or(|c| !c.is_object()) && !r.ps.is_null() {
                    s["ctrl"] = json!({});
                }
                if let Some(c) = s.get_mut("ctrl").and_then(Value::as_object_mut) {
                    if r.ps.is_null() {
                        c.remove("_peakShaving");
                    } else {
                        c.insert("_peakShaving".into(), r.ps.clone());
                    }
                }
            }
            s
        })
    }
    fn has(&self, cap: PsCap) -> bool {
        self.with(|r| r.has.contains(&cap))
    }
    fn assist_request(&mut self, req: Value) -> Value {
        self.with(|r| {
            let Some(e) = r.next("batteryAssist.request") else { return Value::Null };
            r.args_eq(&e, json!([req]));
            e.get("result").map_or(Value::Null, dec)
        })
    }
    fn assist_release(&mut self, source: &str) {
        self.with(|r| {
            if let Some(e) = r.next("batteryAssist.release") {
                r.args_eq(&e, json!([source]));
            }
        });
    }
    fn assist_status(&mut self, source: &str) -> Result<Value, String> {
        self.with(|r| {
            let Some(e) = r.next("batteryAssist.status") else { return Err("–".into()) };
            r.args_eq(&e, json!([source]));
            match e.get("throws") {
                Some(t) => Err(t.as_str().unwrap_or("").into()),
                None => Ok(e.get("result").map_or(Value::Null, dec)),
            }
        })
    }
    fn eos_sync(&mut self) -> Result<(), String> {
        self.with(|r| {
            let e = r.next("eosConfigSync.sync");
            if r.nested_eos && r.ext.get(r.i).and_then(|x| x.get("clock")).and_then(Value::as_str) == Some("now") {
                r.i += 1;
            }
            match e {
                Some(e) if e.get("throws").is_some() => Err(e["throws"].as_str().unwrap_or("").into()),
                _ => Ok(()),
            }
        })
    }
    fn log(&mut self, event: &str, details: Value, level: Option<&str>) {
        self.with(|r| {
            let Some(e) = r.next("pushLog") else { return };
            let mut want = vec![json!(event), details];
            if let Some(l) = level {
                want.push(json!(l));
            }
            r.args_eq(&e, Value::Array(want));
        });
    }
    fn set_assist(&mut self, v: Value) {
        self.with(|r| {
            if !r.ps.is_object() {
                r.ps = json!({});
            }
            r.ps["assist"] = v;
        });
    }
}

#[async_trait]
impl PeakStore for Replay {
    async fn grid_import_peak(&self, period: Value) -> Result<Value, String> {
        self.with(|r| r.settled("telemetryStore.getGridImportPeak", json!([period])))
    }
    async fn peak_billing_months(&self, q: Value) -> Result<Value, String> {
        self.with(|r| r.settled("telemetryStore.getPeakBillingMonths", json!([q])))
    }
}

fn arg(e: &Value, i: usize) -> Option<Value> {
    e.get("args").and_then(|a| a.get(i)).filter(|x| !matches!(x, Value::Object(o) if o.contains_key("$undefined"))).map(dec)
}

/// Ein Ereignis abspielen; `Err` = erste Abweichung.
async fn play(svc: &mut Option<PsService>, rep: &mut Replay, e: &Value) -> Result<(), String> {
    let m = e["m"].as_str().unwrap_or("?");
    let mut got: Option<Value> = None;
    match m {
        "create" => *svc = Some(PsService::new()),
        _ => {
            let s = svc.as_mut().ok_or("Ereignis ohne Dienst")?;
            match m {
                "pollTick" => got = Some(s.poll_tick(rep).map_or(Value::Null, |c| c.to_json())),
                "control" => {
                    let (c, t) = (arg(e, 0), arg(e, 1).and_then(|v| v.as_f64()));
                    got = Some(s.control(rep, c.map(Into::into), t).to_json());
                }
                "eosTargetW" => got = Some(s.eos_target_w(rep, arg(e, 0).map(Into::into)).map_or(Value::Null, |x| json!(x))),
                "summary" => got = Some(s.summary(rep)),
                "refreshPeaks" => {
                    if let Some(job) = s.refresh_begin(rep, arg(e, 0).and_then(|v| v.as_f64())) {
                        let res = job.run(rep).await;
                        s.refresh_end(res);
                    }
                    got = Some(Value::Null);
                }
                "eos_sync_done" => s.eos_sync_done(&arg(e, 0).unwrap_or(Value::Null)),
                "eos_sync_fail" => s.eos_sync_fail(),
                "eos_sync_end" => s.eos_sync_end(),
                "start" => {
                    s.start();
                }
                "stop" => s.stop(rep),
                x => return Err(format!("unbekanntes Ereignis {x}")),
            }
        }
    }
    let inner = rep.0.lock().expect("lock");
    if let Some(err) = &inner.err {
        return Err(err.clone());
    }
    if inner.i != inner.ext.len() {
        return Err(format!("Node ruft mehr: {}", inner.ext[inner.i]));
    }
    if let Some(mut g) = got {
        normalize_numbers(&mut g);
        let want = e.get("result").map_or(Value::Null, dec);
        if let Some(d) = diff(&g, &want, "result") {
            return Err(d);
        }
    }
    if m != "create" {
        let want = e.get("ctrlAfter").map_or(Value::Null, dec);
        let mut ps = inner.ps.clone();
        normalize_numbers(&mut ps);
        if let Some(d) = diff(&ps, &want, "ctrl._peakShaving") {
            return Err(d);
        }
        if let (Some(b), Some(s)) = (e.get("budget").filter(|b| !b.is_null()), svc.as_ref()) {
            let mut mine = s.budget_json();
            normalize_numbers(&mut mine);
            if let Some(d) = diff(&mine, &dec(b), "_budget") {
                return Err(d);
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn peak_shaving_dienst_wie_node() {
    let text = spur_text();
    let (mut sessions, mut events, mut bad) = (0, 0, Vec::new());
    let mut per: BTreeMap<String, usize> = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let s: Value = serde_json::from_str(line).expect("JSON");
        sessions += 1;
        let src = s["src"].as_str().unwrap_or("?").to_string();
        let mut svc: Option<PsService> = None;
        let (mut cfg, mut state, mut has) = (Value::Null, Value::Null, HashSet::new());
        for (k, e) in s["events"].as_array().expect("events").iter().enumerate() {
            if let Some(c) = e.get("cfg") {
                cfg = dec(c);
            }
            if let Some(st) = e.get("state") {
                state = dec(st);
            }
            if let Some(h) = e.get("has").and_then(Value::as_array) {
                has = h.iter().filter_map(Value::as_str).flat_map(cap_of).collect();
            }
            let ps = state.get("ctrl").and_then(|c| c.get("_peakShaving")).cloned().unwrap_or(Value::Null);
            let mut rep = Replay(Mutex::new(Inner {
                ext: e.get("ext").and_then(Value::as_array).cloned().unwrap_or_default(),
                i: 0,
                err: None,
                cfg: cfg.clone(),
                state: state.clone(),
                has: has.clone(),
                ps,
                nested_eos: e.get("nested").and_then(Value::as_array).is_some_and(|n| n.iter().any(|x| x == "eosTargetW")),
            }));
            events += 1;
            *per.entry(src.clone()).or_default() += 1;
            if let Err(d) = play(&mut svc, &mut rep, e).await {
                bad.push(format!("{src} #{k} {}: {d}", e["m"]));
            }
        }
    }
    eprintln!("Peak-Shaving-Spur: {sessions} Sitzungen, {events} Ereignisse; je Datei {per:?}");
    assert!(events > 1500, "Spur zu klein: {events}");
    assert!(bad.is_empty(), "{} Abweichungen, erste:\n{}", bad.len(), bad.iter().take(8).cloned().collect::<Vec<_>>().join("\n"));
}

//! H-Nachweis der evcc-Brücke: Node `createEosEvccBridge` @84694cce wurde mit Attrappen (evcc-API hinter dem echten
//! `createEvccAdapter`, direkte Boxen) durch Szenarien getrieben und an jeder Adapter-Grenze aufgezeichnet
//! (`testdata/p10/evcc-bridge-h/*.json`, Treiber in der `dvhub-ev`-Notiz). Hier läuft dieselbe Szenario-Folge gegen
//! `EosEvccBridge`; die Adapter spielen die aufgezeichneten Antworten zurück und prüfen Reihenfolge, Argumente und
//! Rückfragen (`proceed`, `beforeSetMode`). Verglichen werden je Schritt: Ergebnis, die ganze Spur (Adapter-Aufrufe,
//! pushLog, saveOwned/saveOverride in Reihenfolge) und `getStatus()`.

use dvhub_ev::eos_evcc_bridge::{
    AdapterCaps, BridgeConfig, BridgeDeps, ChargeOpts, ChargerAdapter, EosEvccBridge, LimitOpts, ModeCommand, ModeHook, Proceed, StopOpts,
};
use dvhub_vectors::{diff, same};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const ORDNER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/p10/evcc-bridge-h");

#[derive(Default)]
struct H {
    w: Map<String, Value>,
    expected: VecDeque<Value>,
    trace: Vec<Value>,
    /// Je Adapter-Aufruf: Methode und ob er im Not-Halt-Rücknahme-Lauf (`halt_release::current("wallbox")`) lief.
    scope: Vec<(String, bool)>,
}
type Sh = Arc<Mutex<H>>;

fn lk(h: &Sh) -> std::sync::MutexGuard<'_, H> {
    h.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
fn num(x: f64) -> Value {
    dvhub_config::js::num(x)
}
fn wget(h: &Sh, k: &str) -> Value {
    lk(h).w.get(k).cloned().unwrap_or(Value::Null)
}
fn fnum(v: &Value) -> Option<f64> {
    if v.is_null() { None } else { dvhub_vectors::as_f64(v) }
}

/// Nimmt den nächsten erwarteten Adapter-Eintrag, trägt den eigenen in die Spur ein und spielt die Rückfragen ab.
fn replay(h: &Sh, t: &str, m: &str, args: Value, proceed: Option<&Proceed>, hook: Option<ModeHook>) -> Result<Value, String> {
    let (exp, idx) = {
        let mut g = lk(h);
        let exp = g.expected.pop_front();
        g.trace.push(json!({"t": t, "m": m, "args": args, "hooks": []}));
        g.scope.push((m.to_string(), dvhub_core::halt_release::current("wallbox").is_some()));
        (exp, g.trace.len() - 1)
    };
    let matches = exp.as_ref().is_some_and(|e| e["t"] == json!(t) && e["m"] == json!(m));
    let mut hooks = Vec::new();
    let (result, lps, throws) = match exp.filter(|_| matches) {
        Some(e) => {
            for hk in e["hooks"].as_array().cloned().unwrap_or_default() {
                match hk[0].as_str() {
                    Some("proceed") => {
                        let v = proceed.map_or(Value::Null, |p| json!(p()));
                        hooks.push(json!(["proceed", v]));
                    }
                    Some("beforeSetMode") => {
                        let mode = hk[1].as_str().unwrap_or("").to_string();
                        hooks.push(json!(["beforeSetMode", mode]));
                        if let Some(f) = hook.as_ref() {
                            f(&mode);
                        }
                    }
                    _ => {}
                }
            }
            (e.get("result").cloned().unwrap_or(Value::Null), e.get("lps").cloned(), e.get("throws").cloned())
        }
        None => (json!({"ok": false, "error": "h: unerwarteter Aufruf"}), None, None),
    };
    let mut g = lk(h);
    if let Some(l) = lps.clone() {
        g.w.insert("loadpoints".into(), l);
    }
    let cur_lps = g.w.get("loadpoints").cloned().unwrap_or(json!([]));
    let entry = g.trace[idx].as_object_mut().expect("Eintrag");
    entry.insert("hooks".into(), Value::Array(hooks));
    if let Some(th) = throws {
        entry.insert("throws".into(), th.clone());
        entry.insert("lps".into(), cur_lps);
        return Err(th.as_str().unwrap_or("").to_string());
    }
    entry.insert("result".into(), result.clone());
    entry.insert("lps".into(), cur_lps);
    Ok(result)
}

struct HAdapter {
    h: Sh,
    label: String,
    kind: String,
    caps: AdapterCaps,
    hook: Mutex<Option<ModeHook>>,
}

impl HAdapter {
    fn hk(&self) -> Option<ModeHook> {
        if self.kind == "evcc" { self.hook.lock().ok().and_then(|g| g.clone()) } else { None }
    }
    fn call(&self, m: &str, args: Value, proceed: Option<&Proceed>) -> Result<Value, String> {
        replay(&self.h, &self.label, m, args, proceed, self.hk())
    }
}

#[async_trait::async_trait]
impl ChargerAdapter for HAdapter {
    fn kind(&self) -> String {
        self.kind.clone()
    }
    fn caps(&self) -> AdapterCaps {
        self.caps
    }
    fn is_configured(&self) -> bool {
        let cfg = wget(&self.h, "cfg");
        if self.kind == "evcc" {
            dvhub_config::js::truthy(cfg.pointer("/evcc/url"))
        } else {
            dvhub_config::js::truthy(cfg.pointer(&format!("/wallbox/{}/host", self.kind)))
        }
    }
    fn mode_hook(&self) -> bool {
        self.kind == "evcc"
    }
    fn set_before_set_mode(&self, hook: Option<ModeHook>) {
        if let Ok(mut g) = self.hook.lock() {
            *g = hook;
        }
    }
    async fn status(&self, fresh: bool) -> Result<Value, String> {
        self.call("status", if fresh { json!([{"fresh": true}]) } else { json!([]) }, None)
    }
    async fn charge(&self, amps: f64, o: ChargeOpts) -> Result<Value, String> {
        let mut opts = json!({"limited": o.limited, "resend": o.resend});
        if o.proceed.is_some() {
            opts["proceed"] = json!("$fn");
        }
        self.call("charge", json!([num(amps), opts]), o.proceed.as_ref())
    }
    async fn stop(&self, o: StopOpts) -> Result<Value, String> {
        self.call("stop", json!([{"limited": o.limited, "resend": o.resend}]), None)
    }
    async fn release(&self) -> Result<Value, String> {
        self.call("release", json!([]), None)
    }
    async fn limit(&self, amps: f64, o: Option<LimitOpts>) -> Result<Value, String> {
        match o {
            None => self.call("limit", json!([num(amps)]), None),
            Some(o) => {
                let mut opts = json!({"resume": o.resume, "stepwise": o.stepwise});
                if o.proceed.is_some() {
                    opts["proceed"] = json!("$fn");
                }
                self.call("limit", json!([num(amps), opts]), o.proceed.as_ref())
            }
        }
    }
    async fn unlimit(&self, orig: Option<f64>) -> Result<Value, String> {
        self.call("unlimit", json!([{"origCurrentA": orig.map_or(Value::Null, num)}]), None)
    }
    async fn limit_state(&self, a: f64) -> Result<Value, String> {
        self.call("limitState", json!([{"limitA": num(a)}]), None)
    }
    async fn dvhub_state(&self, r: &Value) -> Result<Value, String> {
        self.call("dvhubState", json!([r]), None)
    }
    async fn set_phases(&self, n: f64) -> Result<Value, String> {
        self.call("setPhases", json!([num(n)]), None)
    }
    async fn restore_current(&self, a: f64) -> Result<Value, String> {
        self.call("restoreCurrent", json!([num(a)]), None)
    }
}

fn caps_for(h: &Sh, kind: &str) -> AdapterCaps {
    let mut c = AdapterCaps::BASIC;
    if kind == "evcc" {
        c.limit = true;
        c.set_phases = true;
        return c;
    }
    let list = lk(h).w.get("boxes").and_then(|b| b.get(kind)).and_then(|b| b.get("caps")).cloned().unwrap_or(json!([]));
    let has = |n: &str| list.as_array().is_some_and(|l| l.iter().any(|x| x == n));
    c.limit = has("limit");
    c.unlimit = has("unlimit");
    c.limit_state = has("limitState");
    c.dvhub_state = has("dvhubState");
    c.set_phases = has("setPhases");
    c.restore_current = has("restoreCurrent");
    c
}

fn deps(h: &Sh) -> BridgeDeps {
    let (a, b, c) = (h.clone(), h.clone(), h.clone());
    let mut d = BridgeDeps::new(
        Arc::new(move || wget(&a, "cfg").into()),
        Arc::new(move |_n| {
            let s = wget(&b, "solution");
            Box::pin(async move { Ok(if s.is_null() { None } else { Some(s) }) })
        }),
        Arc::new(move |_cfg: &Value, bc: &BridgeConfig| -> Option<Arc<dyn ChargerAdapter>> {
            let label = format!("{}:{}:{}", bc.charger, dvhub_config::js::number_to_string(bc.loadpoint), bc.stop_mode);
            let kind = bc.charger.clone();
            Some(Arc::new(HAdapter { caps: caps_for(&c, &kind), h: c.clone(), label, kind, hook: Mutex::new(None) }))
        }),
    );
    let x = h.clone();
    d.get_grid_cap_w = Arc::new(move || fnum(&wget(&x, "gridCapW")));
    let x = h.clone();
    d.get_device_cap_w = Arc::new(move |id| fnum(&wget(&x, "deviceCaps").get(id).cloned().unwrap_or(Value::Null)));
    let x = h.clone();
    d.get_evcc_loadpoints = Arc::new(move || Ok(wget(&x, "loadpoints").as_array().cloned().unwrap_or_default()));
    let x = h.clone();
    d.get_evcc_polled_at = Arc::new(move || fnum(&wget(&x, "polledAt")));
    let x = h.clone();
    d.is_pro_active = Arc::new(move || wget(&x, "pro") == json!(true));
    let x = h.clone();
    d.is_paused = Arc::new(move || wget(&x, "paused") == json!(true));
    let x = h.clone();
    d.get_limits_known = Arc::new(move || wget(&x, "limitsKnown") != json!(false));
    let x = h.clone();
    d.get_ev_max_stop = Arc::new(move || Some(wget(&x, "maxStop")).filter(|v| !v.is_null()));
    let x = h.clone();
    d.push_log = Arc::new(move |ev, data, level| {
        let mut e = json!({"log": ev, "data": data});
        if let Some(l) = level {
            e["level"] = json!(l);
        }
        lk(&x).trace.push(e);
    });
    let x = h.clone();
    d.now = Arc::new(move || fnum(&wget(&x, "clock")).unwrap_or(0.0));
    let x = h.clone();
    d.load_override = Arc::new(move || Some(wget(&x, "override")).filter(|v| !v.is_null()));
    let x = h.clone();
    d.save_override = Arc::new(move |v| {
        lk(&x).trace.push(json!({"save": "override", "value": v.cloned().unwrap_or(Value::Null)}));
        Ok(())
    });
    let x = h.clone();
    d.load_owned = Arc::new(move || Some(wget(&x, "owned")).filter(|v| !v.is_null()));
    let x = h.clone();
    d.save_owned = Arc::new(move |v| {
        lk(&x).trace.push(json!({"save": "owned", "value": v.cloned().unwrap_or(Value::Null)}));
        Ok(())
    });
    d
}

fn command_for(h: &Sh, mode: &str) -> ModeCommand {
    let (h, mode) = (h.clone(), mode.to_string());
    Box::new(move |opts| {
        Box::pin(async move {
            let (exp, idx) = {
                let mut g = lk(&h);
                let e = g.expected.pop_front();
                g.trace.push(json!({"t": "command", "m": mode, "args": [], "hooks": []}));
                (e, g.trace.len() - 1)
            };
            let mut hooks = Vec::new();
            if let Some(p) = opts.proceed.as_ref() {
                hooks.push(json!(["proceed", p()]));
            }
            let ok = exp.as_ref().is_some_and(|e| e["t"] == json!("command"));
            let mut g = lk(&h);
            let (result, lps) = match exp.filter(|_| ok) {
                Some(e) => (e["result"].clone(), e["lps"].clone()),
                None => (json!({"ok": false, "error": "h: unerwarteter Befehl"}), g.w.get("loadpoints").cloned().unwrap_or(json!([]))),
            };
            g.w.insert("loadpoints".into(), lps.clone());
            let entry = g.trace[idx].as_object_mut().expect("Eintrag");
            entry.insert("hooks".into(), Value::Array(hooks));
            entry.insert("result".into(), result.clone());
            entry.insert("lps".into(), lps);
            result
        })
    })
}

fn apply_step(h: &Sh, st: &Value) {
    let mut g = lk(h);
    if let Some(set) = st.get("set").and_then(Value::as_object) {
        for (k, v) in set {
            g.w.insert(k.clone(), v.clone());
        }
    }
    if let Some(a) = st.get("advance").and_then(Value::as_f64) {
        let c = g.w.get("clock").and_then(Value::as_f64).unwrap_or(0.0);
        g.w.insert("clock".into(), json!(c + a));
    }
    if let Some(lp) = st.get("lp").and_then(Value::as_object)
        && let Some(Value::Array(lps)) = g.w.get_mut("loadpoints")
    {
        for (id, patch) in lp {
            let id: f64 = id.parse().unwrap_or(f64::NAN);
            if let Some(Value::Object(l)) = lps.iter_mut().find(|l| l.get("id").and_then(Value::as_f64) == Some(id)) {
                for (k, v) in patch.as_object().into_iter().flatten() {
                    l.insert(k.clone(), v.clone());
                }
            }
        }
    }
}

async fn call(b: &EosEvccBridge, h: &Sh, st: &Value) -> Value {
    let Some(c) = st.get("call").and_then(Value::as_str) else { return Value::Null };
    let thrown = |r: Result<Value, String>| r.unwrap_or_else(|e| json!({"$throws": e}));
    match c {
        "tick" => b.tick(st.get("force") == Some(&json!(true))).await,
        "apply" => b.apply().await,
        "limitsChanged" => thrown(b.limits_changed().await),
        "setOverride" => b.set_override_value(st.get("args").unwrap_or(&json!({}))).await,
        "clearOverride" => b.clear_override().await,
        "emergencyStop" => b.emergency_stop().await,
        "gridCapBoundW" => b.grid_cap_bound_w().map_or(Value::Null, num),
        "chargerSteerable" => json!(b.charger_steerable()),
        "hasPendingRestore" => json!(b.has_pending_restore()),
        "getOverride" => b.get_override(),
        "manualMode" => {
            let mode = st["mode"].as_str().unwrap_or("");
            thrown(b.manual_mode(mode, st.get("loadpoint").and_then(Value::as_f64), command_for(h, mode)).await)
        }
        other => panic!("unbekannter Aufruf {other}"),
    }
}

/// Spielt ein Szenario ab; `Err` = erste Abweichung. `port`: `emergencyStop` geht wie im Betrieb über
/// `ctx.ports.evcc_bridge` (`CtxEvccBridge` → `halt_release::run_once`) mit einem Tor im Not-Halt.
async fn run_file(path: &std::path::Path, port: bool) -> Result<usize, String> {
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let sc = &rec["scenario"];
    let mut w = json!({"clock": 0, "cfg": {}, "solution": null, "gridCapW": null, "deviceCaps": {}, "loadpoints": [], "polledAt": null,
        "paused": false, "limitsKnown": true, "pro": true, "maxStop": null, "fail": {}, "boxes": {}, "commandResult": {"ok": true}});
    for (k, v) in sc["init"].as_object().into_iter().flatten() {
        w[k] = v.clone();
    }
    let h: Sh = Arc::new(Mutex::new(H { w: w.as_object().cloned().unwrap_or_default(), ..H::default() }));
    let b = EosEvccBridge::new(deps(&h));
    let ctx = port.then(|| {
        let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("h-port-{}", sc["name"].as_str().unwrap_or("x")));
        let ctx = dvhub_core::Ctx::for_tests(
            dvhub_core::empty_config(dir.join("config.json")),
            Arc::new(dvhub_core::SystemClock),
            dvhub_core::Paths::for_tests(dir),
        );
        ctx.ports.evcc_bridge.install(Arc::new(dvhub_ev::service::CtxEvccBridge {
            ctx: ctx.clone(),
            bridge: b.clone(),
            extras: dvhub_ev::service::ExtraBridges::new(ctx.clone(), dvhub_ev::service::runtime_for(&ctx)),
        }));
        ctx
    });
    let mut stops_in_halt = 0;
    let steps = sc["steps"].as_array().cloned().unwrap_or_default();
    let recs = rec["steps"].as_array().cloned().unwrap_or_default();
    for (i, st) in steps.iter().enumerate() {
        let want = &recs[i];
        {
            let mut g = lk(&h);
            g.trace.clear();
            g.expected = want["trace"].as_array().into_iter().flatten().filter(|e| e.get("m").is_some()).cloned().collect();
        }
        apply_step(&h, st);
        let is_stop = st.get("call").and_then(Value::as_str) == Some("emergencyStop");
        lk(&h).scope.clear();
        let result = match ctx.as_ref() {
            Some(ctx) => {
                // Not-Halt-Eintritt wie `dvhub-kern`: erst das Tor, dann die Rücknahme (Node: Flag, dann `emergencyStop()`).
                let paused = st.get("set").and_then(|x| x.get("paused")).cloned();
                if (paused == Some(json!(true)) || is_stop) && !ctx.gate.is_halted() {
                    ctx.gate.enter_halt("h", dvhub_record::write::Tick { loop_: dvhub_record::write::Loop::Event, seq: 0 }).await;
                    stops_in_halt = 0;
                } else if paused == Some(json!(false)) {
                    ctx.gate.resume("h").await;
                }
                if is_stop {
                    let mut r = ctx.ports.evcc_bridge.get().emergency_stop().await;
                    // Eigenes Feld von 1.1 (A-P10-9), Node kennt es nicht. Nur die gesperrte Victron-Box fasst auch eine
                    // Wiederholung nicht an.
                    let retry = r.as_object_mut().and_then(|m| m.shift_remove("retry"));
                    if retry != (sc["name"] == json!("victron_gesperrt")).then_some(json!(false)) {
                        return Err(format!("Schritt {i} ({st}): retry {retry:?} bei {r}"));
                    }
                    r
                } else {
                    call(&b, &h, st).await
                }
            }
            None => call(&b, &h, st).await,
        };
        let scope = std::mem::take(&mut lk(&h).scope);
        if ctx.is_some() {
            // Jeder Adapter-Aufruf der Rücknahme läuft im Rücknahme-Lauf, keiner sonst (kein Lauf außerhalb, kein Spawn).
            if let Some((m, inside)) = scope.iter().find(|(_, inside)| *inside != is_stop) {
                return Err(format!("Schritt {i} ({st}): Adapter-Aufruf {m} im Rücknahme-Lauf = {inside}, soll {is_stop}"));
            }
        }
        if ctx.is_some() && is_stop {
            stops_in_halt += 1;
            if stops_in_halt > 1 {
                // A-P10-7: im selben Not-Halt nur eine Rücknahme; Node liefe die Prüfung erneut durch (ohne Write).
                let soll = dvhub_core::halt_release::already_released();
                if result != soll || !scope.is_empty() {
                    return Err(format!("Schritt {i}: zweiter Not-Halt-Stopp soll {soll} ohne Aufruf, ist {result} / {scope:?}"));
                }
                continue;
            }
        }
        let trace = Value::Array(lk(&h).trace.clone());
        let status = b.get_status();
        for (what, got, soll) in
            [("Ergebnis", &result, &want["result"]), ("Spur", &trace, &want["trace"]), ("Status", &status, &want["status"])]
        {
            if !same(got, soll) {
                return Err(format!(
                    "Schritt {i} ({}): {what} weicht ab bei {:?}\n  soll {}\n  ist  {}",
                    st,
                    diff(got, soll),
                    serde_json::to_string(soll).unwrap_or_default().chars().take(1500).collect::<String>(),
                    serde_json::to_string(got).unwrap_or_default().chars().take(1500).collect::<String>()
                ));
            }
        }
    }
    Ok(steps.len())
}

#[tokio::test]
async fn bruecke_wie_node_aufnahmen() {
    let mut files: Vec<_> = std::fs::read_dir(ORDNER).expect("Ordner").filter_map(Result::ok).map(|e| e.path()).collect();
    files.retain(|p| p.extension().is_some_and(|x| x == "json"));
    files.sort();
    let only = std::env::var("H_NUR").ok();
    let mut fails = Vec::new();
    let mut green = 0;
    for f in &files {
        let name = f.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        if only.as_ref().is_some_and(|o| !name.contains(o.as_str())) {
            continue;
        }
        match run_file(f, false).await {
            Ok(_) => green += 1,
            Err(e) => fails.push(format!("── {name}: {e}")),
        }
    }
    assert!(fails.is_empty(), "{green} grün, {} rot:\n{}", fails.len(), fails.join("\n"));
    assert!(only.is_some() || green >= 25, "nur {green} Szenarien");
}

/// Not-Halt-Stopp über den Port wie im Betrieb (`dvhub-kern` → `ctx.ports.evcc_bridge.emergency_stop()`): dieselben
/// Node-Aufnahmen (alle mit `emergencyStop`), Tor im Not-Halt, Rücknahme nur in `halt_release::run_once`.
/// Gleich wie Node: Ergebnis, Spur, Status; dazu: jeder Write der Rücknahme im Rücknahme-Lauf, sonst keiner.
#[tokio::test]
async fn not_halt_ueber_port_wie_node() {
    let mut files: Vec<_> = std::fs::read_dir(ORDNER).expect("Ordner").filter_map(Result::ok).map(|e| e.path()).collect();
    files.retain(|p| p.extension().is_some_and(|x| x == "json"));
    files.sort();
    let mut fails = Vec::new();
    let mut green = 0;
    for f in &files {
        if !std::fs::read_to_string(f).is_ok_and(|t| t.contains("\"emergencyStop\"")) {
            continue;
        }
        let name = f.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        match run_file(f, true).await {
            Ok(_) => green += 1,
            Err(e) => fails.push(format!("── {name}: {e}")),
        }
    }
    assert!(fails.is_empty(), "{green} grün, {} rot:\n{}", fails.len(), fails.join("\n"));
    assert!(green >= 12, "nur {green} Not-Halt-Szenarien");
}

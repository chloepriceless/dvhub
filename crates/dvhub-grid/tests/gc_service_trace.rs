//! Spur-Abspieltest des Netzanschluss-Wächters (`dvhub_grid::grid_connection::GcService`) gegen Node
//! `createGridConnectionGuard` @84694cce. Die Spur (`tests/data/gc-service.jsonl.gz`, Werkzeug `tools/gc-trace.mjs`)
//! kommt aus allen Node-Testdateien, die den Wächter bauen: je Ereignis Konfig/Zustand beim Eintritt, jeder Aufruf an
//! ctx/deps in Reihenfolge (Wanduhr, monotone Uhr, Erzeuger-Marken A24/A26, evcc, Wallbox-Brücke, Lizenz, EEBUS,
//! Steuerpfad, Merker-Datei, Protokoll), Ergebnis und danach `_state`. Rust muss dieselben Aufrufe in derselben
//! Reihenfolge mit denselben Argumenten machen und dasselbe liefern.
//!
//! Nicht nachgespielt: Aufrufe, die ein Test-Stub verschachtelt aus einem Rückruf heraus an den Dienst richtet
//! (`nested`, z. B. `capW` aus dem `applyControlTarget`-Stub) – in Rust laufen Rückrufe nie im selben Aufruf. Marken
//! aus `gridConnectionFromState` (Reg. 2714, Netzspannung) liest der Rust-Kern ohne A26-Marken; sie müssen in der Spur
//! leer sein.

use dvhub_config::js::normalize_numbers;
use dvhub_grid::grid_connection::{Cont, GcCap, GcEnv, GcService};
use serde_json::{Value, json};
use std::collections::HashSet;

const SPUR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/gc-service.jsonl.gz");

fn spur_text() -> String {
    let path = std::env::var("DVHUB_GC_SPUR").unwrap_or_else(|_| SPUR.to_string());
    if !path.ends_with(".gz") {
        return std::fs::read_to_string(&path).expect("Spur");
    }
    let out = std::process::Command::new("gzip").args(["-dc", &path]).output().expect("gzip fehlt");
    assert!(out.status.success(), "gzip -dc {path}");
    String::from_utf8(out.stdout).expect("UTF-8")
}

/// `$undefined` in Objekten fällt weg (in Listen `null`), `$num` wird `null` wie bei `JSON.stringify`.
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

fn cap_of(s: &str) -> Vec<GcCap> {
    match s {
        "evccIntegration.getStatus" => vec![GcCap::EvccStatus],
        "chargerStatus.fresh" => vec![GcCap::ChargerFresh],
        "eosEvccBridge" => vec![GcCap::Bridge],
        "eosEvccBridge.getOverride" => vec![GcCap::BridgeOverride],
        "eosEvccBridge.apply" => vec![GcCap::BridgeApply],
        "licenseService.isProActive" => vec![GcCap::LicensePro],
        "mypvRegulator" => vec![GcCap::Mypv, GcCap::MypvStatus],
        "eebus.consumptionDevices" => vec![GcCap::EebusDevices],
        "p14a.update" => vec![GcCap::P14aUpdate],
        "eosConfigSync.sync" => vec![GcCap::EosSync],
        "applyControlTarget" => vec![GcCap::ApplyControlTarget],
        "telemetrySafeWrite" => vec![GcCap::TelemetrySafeWrite],
        "gridConnectionAssistPath" => vec![GcCap::AssistPath],
        _ => vec![],
    }
}

struct Replay {
    ext: Vec<Value>,
    i: usize,
    err: Option<String>,
    cfg: Value,
    state: Value,
    has: HashSet<GcCap>,
    push_log: bool,
    /// Übersprungene verschachtelte Aufrufe (Statistik).
    nested: usize,
}

/// Marken, die Node in `gridConnectionFromState` liest (Rust: ohne A26-Marken).
fn resolve_stamp(e: &Value) -> bool {
    let at = e.get("at").and_then(Value::as_str).unwrap_or("");
    e.get("stamp").is_some() && (at.ends_with(".acInputLimitA") || at == "?.updatedAt" || at.starts_with("victron.gridVoltage"))
}

fn stamp_match(rec: &str, want: &str) -> bool {
    rec == want || (rec.starts_with("?.") && rec.rsplit('.').next() == want.rsplit('.').next())
}

impl Replay {
    fn fail(&mut self, msg: String) {
        if self.err.is_none() {
            self.err = Some(format!("ext[{}]: {msg}", self.i));
        }
    }
    /// Überspringbares (verschachtelte Aufrufe, Marken der Auflösung) bis zum nächsten echten Eintrag.
    fn skip(&mut self) {
        while let Some(e) = self.ext.get(self.i) {
            if e.get("nested").is_some() {
                self.nested += 1;
                self.i += 1;
            } else if resolve_stamp(e) {
                if !e.get("result").is_none_or(Value::is_null) {
                    let m = format!("A26-Marke in der Auflösung: {e}");
                    self.fail(m);
                }
                self.i += 1;
            } else {
                break;
            }
        }
    }
    fn next(&mut self, label: &str) -> Option<Value> {
        self.skip();
        let Some(e) = self.ext.get(self.i).cloned() else {
            self.fail(format!("Rust ruft {label}, Node nichts mehr"));
            return None;
        };
        let got = e.get("cb").or_else(|| e.get("clock")).or_else(|| e.get("stamp")).and_then(Value::as_str).unwrap_or("?");
        if got != label {
            self.fail(format!("Rust ruft {label}, Node {got} ({e})"));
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
    fn stamp(&mut self, op: &str, at: &str) -> Option<f64> {
        let e = self.next(op)?;
        let rec = e.get("at").and_then(Value::as_str).unwrap_or("");
        if !stamp_match(rec, at) {
            self.fail(format!("Marke {op}: Rust {at}, Node {rec}"));
        }
        e.get("result").and_then(Value::as_f64)
    }
    fn call(&mut self, label: &str, args: Value) -> Value {
        let Some(e) = self.next(label) else { return Value::Null };
        self.args_eq(&e, args);
        e.get("result").map_or(Value::Null, dec)
    }
}

impl GcEnv for Replay {
    fn now(&mut self) -> f64 {
        self.clock("now")
    }
    fn mono(&mut self) -> f64 {
        self.clock("mono")
    }
    fn wall(&mut self) -> f64 {
        self.clock("wall")
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.cfg.clone().into()
    }
    fn state(&mut self) -> Value {
        self.state.clone()
    }
    fn has(&self, cap: GcCap) -> bool {
        self.has.contains(&cap)
    }
    fn stamp_age(&mut self, at: &str) -> Option<f64> {
        self.stamp("age", at)
    }
    fn stamp_of(&mut self, at: &str) -> Option<f64> {
        self.stamp("of", at)
    }
    fn evcc_status(&mut self) -> Value {
        self.call("evccIntegration.getStatus", json!([]))
    }
    fn charger_fresh(&mut self) -> Value {
        self.call("chargerStatus.fresh", json!([]))
    }
    fn bridge_override(&mut self) -> Value {
        self.call("eosEvccBridge.getOverride", json!([]))
    }
    fn bridge_apply(&mut self) {
        self.call("eosEvccBridge.apply", json!([]));
    }
    fn license_pro_active(&mut self) -> Value {
        self.call("licenseService.isProActive", json!([]))
    }
    fn mypv_status(&mut self) -> Value {
        self.skip();
        if self.ext.get(self.i).and_then(|e| e.get("cb")).and_then(Value::as_str) == Some("mypvRegulator.getStatus") {
            return self.call("mypvRegulator.getStatus", json!([]));
        }
        Value::Null
    }
    fn eebus_devices(&mut self) -> Value {
        self.call("eebus.consumptionDevices", json!([]))
    }
    fn p14a_update(&mut self) -> Result<(), String> {
        let Some(e) = self.next("p14a.update") else { return Ok(()) };
        match e.get("throws") {
            Some(t) => Err(t.as_str().unwrap_or("").into()),
            None => Ok(()),
        }
    }
    fn eos_sync(&mut self) {
        self.call("eosConfigSync.sync", json!([]));
    }
    fn apply_control_target(&mut self, target: &str, value: Value, source: Value, opts: Option<Value>, _cont: Cont) {
        let args = match opts {
            Some(o) => json!([target, value, source, o]),
            None => json!([target, value, source]),
        };
        self.call("applyControlTarget", args);
    }
    fn protocol(&mut self, event: Value) {
        let _ = self.call("telemetrySafeWrite", json!([{"$fn": true}]));
        self.skip();
        if self.ext.get(self.i).and_then(|e| e.get("cb")).and_then(Value::as_str) == Some("telemetryStore.writeControlEvent") {
            self.call("telemetryStore.writeControlEvent", json!([event]));
        }
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>) {
        if self.push_log {
            self.call("pushLog", json!([event, data, level]));
        }
    }
    fn assist_read(&mut self) -> Option<String> {
        let e = self.next("fs.read")?;
        if e.get("throws").is_some() {
            return None;
        }
        e.get("result").and_then(Value::as_str).map(str::to_string)
    }
    fn assist_write(&mut self, data: &Value) -> Result<(), String> {
        let Some(e) = self.next("fs.write") else { return Ok(()) };
        self.args_eq(&e, json!([data]));
        e.get("throws").map_or(Ok(()), |t| Err(t.as_str().unwrap_or("").into()))
    }
    fn assist_rm(&mut self) -> Result<(), String> {
        let Some(e) = self.next("fs.rm") else { return Ok(()) };
        e.get("throws").map_or(Ok(()), |t| Err(t.as_str().unwrap_or("").into()))
    }
}

fn opt(x: Option<f64>) -> Value {
    x.map_or(Value::Null, dvhub_config::js::num)
}

/// Ein Ereignis abspielen; `Some(Ergebnis)` zum Vergleich (`None` = Node-Ergebnis nicht vergleichen).
fn run(svc: &mut Option<GcService>, env: &mut Replay, m: &str, args: &[Value]) -> Result<Option<Value>, String> {
    if m == "create" {
        *svc = Some(GcService::new(env));
        return Ok(None);
    }
    let s = svc.as_mut().ok_or("Ereignis vor create")?;
    let a0 = args.first().map(dec).unwrap_or(Value::Null);
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    Ok(match m {
        "pollTick" | "tick" => Some(s.tick(env)),
        "interval" => {
            s.interval(env);
            None
        }
        "start" => {
            s.start();
            None
        }
        "stop" => {
            s.stop();
            None
        }
        "batteryCeilingW" => Some(opt(s.battery_ceiling_w(env))),
        "dischargeFloorW" => Some(opt(s.discharge_floor_w(env))),
        "persistedRestoreW" => Some(opt(s.persisted_restore_w())),
        "capW" => Some(opt(s.cap_w(env, a0.as_str().unwrap_or("")))),
        "eebusCaps" => Some(s.eebus_caps(env)),
        "summary" => Some(s.summary(env)),
        "batteryAssist.request" => Some(s.assist_request(env, &a0)),
        "batteryAssist.release" => Some(s.assist_release(&a0)),
        "batteryAssist.status" => Some(s.assist_status(env, &a0)),
        "assist_done" => {
            s.assist_done(env, &a0);
            None
        }
        "assist_fail" => {
            s.assist_fail(env, &text(&a0));
            None
        }
        "assist_end" => {
            s.assist_end(env);
            None
        }
        "wallbox_done" => {
            s.wallbox_done(env, &a0);
            None
        }
        "wallbox_fail" => {
            s.wallbox_fail(env, &text(&a0));
            None
        }
        "reassert_fail" => {
            s.reassert_fail(env, &text(&a0));
            None
        }
        x => return Err(format!("unbekanntes Ereignis {x}")),
    })
}

#[test]
fn waechter_wie_node() {
    let text = spur_text();
    let (mut ok, mut total, mut sessions, mut nested, mut outside) = (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut fails: Vec<String> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let s: Value = serde_json::from_str(line).expect("JSON");
        let Some(events) = s.get("events").and_then(Value::as_array) else { continue };
        sessions += 1;
        let src = s.get("src").and_then(Value::as_str).unwrap_or("?").to_string();
        let mut env =
            Replay { ext: vec![], i: 0, err: None, cfg: json!({}), state: json!({}), has: HashSet::new(), push_log: false, nested: 0 };
        let mut svc: Option<GcService> = None;
        for (k, e) in events.iter().enumerate() {
            if e.get("stOutside") == Some(&Value::Bool(true)) {
                // Der Node-Test hat `_state` von außen gesetzt – ab hier nicht nachspielbar.
                outside += events.len() - k;
                break;
            }
            total += 1;
            if let Some(c) = e.get("cfg") {
                env.cfg = dec(c);
                if !dvhub_config::js::truthy(Some(&env.cfg)) {
                    env.cfg = json!({});
                }
            }
            if let Some(st) = e.get("state") {
                env.state = dec(st);
            }
            if let Some(h) = e.get("has").and_then(Value::as_array) {
                let names: Vec<&str> = h.iter().filter_map(Value::as_str).collect();
                env.has = names.iter().flat_map(|n| cap_of(n)).collect();
                env.push_log = names.contains(&"pushLog");
            }
            env.ext = e.get("ext").and_then(Value::as_array).cloned().unwrap_or_default();
            env.i = 0;
            env.err = None;
            let m = e.get("m").and_then(Value::as_str).unwrap_or("?");
            let args = e.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
            let res = run(&mut svc, &mut env, m, &args);
            env.skip();
            let mut err = match res {
                Err(x) => Some(x),
                Ok(_) if env.err.is_some() => env.err.clone(),
                Ok(_) if env.i < env.ext.len() => Some(format!("Node macht mehr: {}", env.ext[env.i])),
                Ok(Some(got)) => {
                    let want = e.get("result").map_or(Value::Null, dec);
                    let mut got = got;
                    normalize_numbers(&mut got);
                    diff(&got, &want, "result")
                }
                Ok(None) => None,
            };
            if err.is_none()
                && m != "create"
                && let Some(s) = svc.as_mut()
            {
                env.ext.clear();
                env.i = 0;
                let got = json!([opt(s.persisted_restore_w()), opt(s.discharge_floor_w(&mut env))]);
                let want = json!([e.get("pr").map_or(Value::Null, dec), e.get("floor").map_or(Value::Null, dec)]);
                err = diff(&got, &want, "[persistedRestoreW, dischargeFloorW]");
            }
            if err.is_none()
                && m != "create"
                && let (Some(want), Some(s)) = (e.get("st"), svc.as_ref())
            {
                let mut got = s.state_json();
                normalize_numbers(&mut got);
                err = diff(&got, &dec(want), "_state");
            }
            match err {
                None => ok += 1,
                Some(d) => {
                    if fails.len() < 25 {
                        let d: String = d.chars().take(700).collect();
                        fails.push(format!("{src} #{k} {m}: {d}"));
                    }
                    // Folgefehler vermeiden: Sitzung abbrechen.
                    total += events.len() - k - 1;
                    break;
                }
            }
        }
        nested += env.nested;
    }
    println!(
        "{sessions} Sitzungen, {ok}/{total} Ereignisse gleich, {nested} verschachtelte Aufrufe übersprungen, {outside} Ereignisse nach `_state` von außen nicht nachgespielt"
    );
    assert!(ok > 8000, "zu wenig nachgespielt: {ok}");
    assert!(sessions > 0, "keine Spur");
    assert!(fails.is_empty(), "{} Abweichungen:\n{}", fails.len(), fails.join("\n"));
}

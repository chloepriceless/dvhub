//! Spur-Abspieltest des §14a-Dienstes (`dvhub_grid::p14a_paragraph14a`) gegen Node `createParagraph14aService`
//! @84694cce. Die Spur (`tests/data/p14a-service.jsonl.gz`, Werkzeug `tools/p14a-trace.mjs`) kommt aus 49 Node-
//! Testdateien: je Ereignis Konfig/Zustand beim Eintritt, jeder Aufruf an ctx/deps in Reihenfolge (Uhr, Geräte, Brücke,
//! Akku-Hilfe, EEBUS, Protokoll, Relais-Datei) und danach `state.p14a`, `state.ctrl.p14a*` und der Relais-Zustand.
//! Rust muss dieselben Aufrufe in derselben Reihenfolge mit denselben Argumenten machen und dasselbe Ergebnis liefern.

use dvhub_config::js::normalize_numbers;
use dvhub_grid::p14a_paragraph14a::{AssistCall, Cap, P14aEnv, P14aService, P14aState, RelayState};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};

const SPUR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/p14a-service.jsonl.gz");

fn spur_text() -> String {
    let path = std::env::var("DVHUB_P14A_SPUR").unwrap_or_else(|_| SPUR.to_string());
    if !path.ends_with(".gz") {
        return std::fs::read_to_string(&path).expect("Spur");
    }
    let out = std::process::Command::new("gzip").args(["-dc", &path]).output().expect("gzip fehlt");
    assert!(out.status.success(), "gzip -dc {path}");
    String::from_utf8(out.stdout).expect("UTF-8")
}

/// Markierungen der Aufzeichnung in JSON übersetzen: `$undefined` in Objekten fällt weg (in Listen `null`), Zahlen
/// außerhalb von JSON (`NaN`, `Infinity`) werden `null` wie bei `JSON.stringify`.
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

fn is_undef(v: Option<&Value>) -> bool {
    match v {
        None => true,
        Some(Value::Object(m)) => m.contains_key("$undefined"),
        _ => false,
    }
}

fn norm(v: &Value) -> Value {
    let mut v = dec(v);
    normalize_numbers(&mut v);
    v
}

/// Erste Abweichung (Pfad).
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

fn cap_of(s: &str) -> Option<Cap> {
    Some(match s {
        "evccIntegration.getStatus" => Cap::EvccStatus,
        "chargerStatus.fresh" => Cap::ChargerStatus,
        "eebus.consumptionDevices" => Cap::EebusDevices,
        "eebus.lostConsumptionDevices" => Cap::EebusLost,
        "eebus.applyConsumptionShares" => Cap::EebusApply,
        "eebus.controlIssues" => Cap::EebusIssues,
        "eebus.gridLimitKnown" => Cap::EebusGridLimitKnown,
        "eosEvccBridge.gridCapBoundW" => Cap::BridgeGridCapBound,
        "eosEvccBridge.chargerSteerable" => Cap::BridgeSteerable,
        "eosEvccBridge.tick" => Cap::BridgeTick,
        "eosEvccBridge.limitsChanged" => Cap::BridgeLimitsChanged,
        "batteryAssist.request" => Cap::BatteryAssist,
        "gridConnection.eebusCaps" => Cap::GridConnectionCaps,
        "mqttHub.subscribe" => Cap::MqttSubscribe,
        _ => return None,
    })
}

fn state_of(v: &Value) -> P14aState {
    let g = |a: &str, b: &str| v.get(a).and_then(|x| x.get(b)).filter(|x| !is_undef(Some(x))).map(dec);
    let mono = v.get("meterMono").map(|m| (m.get("updatedAt").and_then(Value::as_f64), m.get("sourceAt").and_then(Value::as_f64)));
    P14aState {
        battery_power_w: g("victron", "batteryPowerW"),
        battery_want: g("ctrl", "p14aBatteryWantW"),
        eebus_limit_w: g("ctrl", "eebusConsumptionLimitW"),
        eebus_limit_until: g("ctrl", "eebusConsumptionLimitUntil"),
        writes_paused: v.get("ctrl").and_then(|c| c.get("discretionaryWritesPaused")) == Some(&Value::Bool(true)),
        meter: v.get("meter").filter(|x| !is_undef(Some(x))).map(dec),
        meter_mono: mono,
    }
}

/// Abspiel-Umgebung eines Ereignisses.
struct Replay<'a> {
    ext: &'a [Value],
    i: usize,
    err: Option<String>,
    cfg: Value,
    state: P14aState,
    has: HashSet<Cap>,
    data_dir: bool,
    victron_blocked: bool,
    ctrl: Option<(Value, Value)>,
}

impl Replay<'_> {
    fn fail(&mut self, msg: String) {
        if self.err.is_none() {
            self.err = Some(format!("ext[{}]: {msg}", self.i));
        }
    }
    fn next(&mut self, label: &str) -> Option<Value> {
        let Some(e) = self.ext.get(self.i) else {
            self.fail(format!("Rust ruft {label}, Node nichts mehr"));
            return None;
        };
        let got = e.get("cb").or_else(|| e.get("clock")).and_then(Value::as_str).unwrap_or("?");
        if got != label {
            self.fail(format!("Rust ruft {label}, Node {got}"));
            return None;
        }
        self.i += 1;
        Some(e.clone())
    }
    fn args_eq(&mut self, e: &Value, want: Value) {
        let got = norm(e.get("args").unwrap_or(&Value::Null));
        let mut want = want;
        normalize_numbers(&mut want);
        if let Some(d) = diff(&want, &got, "args") {
            let cb = e.get("cb").and_then(Value::as_str).unwrap_or("?").to_string();
            self.fail(format!("{cb} {d}"));
        }
    }
    fn result(e: &Value) -> Option<Value> {
        let r = e.get("result");
        if is_undef(r) { None } else { r.map(dec) }
    }
}

impl P14aEnv for Replay<'_> {
    fn now(&mut self) -> f64 {
        self.next("now").and_then(|e| e.get("result").and_then(Value::as_f64)).unwrap_or(f64::NAN)
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.cfg.clone().into()
    }
    fn state(&mut self) -> P14aState {
        self.state.clone()
    }
    fn has(&self, cap: Cap) -> bool {
        self.has.contains(&cap)
    }
    fn victron_wallbox_blocked(&mut self, _cfg: &Value) -> bool {
        self.victron_blocked
    }
    fn data_dir(&self) -> bool {
        self.data_dir
    }
    fn evcc_status(&mut self) -> (Option<Value>, Option<f64>) {
        match self.next("evccIntegration.getStatus") {
            Some(e) => (Self::result(&e), e.get("mono").and_then(Value::as_f64)),
            None => (None, None),
        }
    }
    fn charger_status(&mut self) -> Option<Value> {
        self.next("chargerStatus.fresh").and_then(|e| Self::result(&e))
    }
    fn eebus_devices(&mut self) -> Option<Value> {
        self.next("eebus.consumptionDevices").and_then(|e| Self::result(&e))
    }
    fn eebus_lost(&mut self) -> Option<Value> {
        self.next("eebus.lostConsumptionDevices").and_then(|e| Self::result(&e))
    }
    fn eebus_apply(&mut self, shares: &Map<String, Value>, until: &Value, until_by_id: &Map<String, Value>) {
        if let Some(e) = self.next("eebus.applyConsumptionShares") {
            self.args_eq(&e, json!([shares, until, until_by_id]));
        }
    }
    fn eebus_issues(&mut self) -> Option<Value> {
        self.next("eebus.controlIssues").and_then(|e| Self::result(&e))
    }
    fn eebus_grid_limit_known(&mut self) -> Option<Value> {
        self.next("eebus.gridLimitKnown").and_then(|e| Self::result(&e))
    }
    fn bridge_grid_cap_bound(&mut self) -> Option<Value> {
        self.next("eosEvccBridge.gridCapBoundW").and_then(|e| Self::result(&e))
    }
    fn bridge_steerable(&mut self) -> Result<Option<Value>, String> {
        match self.next("eosEvccBridge.chargerSteerable") {
            Some(e) if e.get("throws").is_some() => Err(e["throws"].as_str().unwrap_or("").into()),
            Some(e) => Ok(Self::result(&e)),
            None => Ok(None),
        }
    }
    fn bridge_tick(&mut self) {
        self.next("eosEvccBridge.tick");
    }
    fn bridge_limits_changed(&mut self) {
        self.next("eosEvccBridge.limitsChanged");
    }
    fn assist_request(&mut self, cover_w: f64, until: &Value) -> AssistCall {
        let Some(e) = self.next("batteryAssist.request") else { return AssistCall::Pending };
        self.args_eq(&e, json!([{"source": "p14a", "coverW": cover_w, "untilMs": until}]));
        if let Some(t) = e.get("throws") {
            return AssistCall::Threw(t.as_str().unwrap_or("").into());
        }
        if e.get("result").and_then(|r| r.get("$promise")).is_some() {
            return AssistCall::Pending;
        }
        AssistCall::Sync(Self::result(&e))
    }
    fn grid_connection_caps(&mut self) -> Option<Value> {
        self.next("gridConnection.eebusCaps").and_then(|e| Self::result(&e))
    }
    fn mqtt_subscribe(&mut self, topic: &str) {
        if let Some(e) = self.next("mqttHub.subscribe") {
            let got = e.get("args").and_then(|a| a.get(0)).cloned().unwrap_or(Value::Null);
            if got != json!(topic) {
                self.fail(format!("subscribe {topic} ≠ {got}"));
            }
        }
    }
    fn relay_read(&mut self) -> Result<String, String> {
        let Some(e) = self.next("fs.readFileSync") else { return Err("–".into()) };
        self.args_eq(&e, json!(["p14a_relay.json"]));
        match e.get("throws") {
            Some(t) => Err(t.as_str().unwrap_or("").into()),
            None => Ok(e.get("result").and_then(Value::as_str).unwrap_or("").into()),
        }
    }
    fn relay_write(&mut self, text: &str) -> Result<(), String> {
        for (label, args) in [
            ("fs.mkdirSync", json!([])),
            ("fs.writeFileSync", json!(["p14a_relay.json.tmp", text])),
            ("fs.renameSync", json!(["p14a_relay.json.tmp", "p14a_relay.json"])),
        ] {
            let Some(e) = self.next(label) else { return Err("–".into()) };
            self.args_eq(&e, args);
            if let Some(t) = e.get("throws") {
                return Err(t.as_str().unwrap_or("").into());
            }
        }
        Ok(())
    }
    fn set_interval(&mut self, ms: f64) -> Value {
        let Some(e) = self.next("setInterval") else { return Value::Null };
        self.args_eq(&e, json!([ms]));
        match e.get("result") {
            Some(r) if r.get("$timer").is_some() => json!({"timer": true}),
            r => r.map(dec).unwrap_or(Value::Null),
        }
    }
    fn clear_interval(&mut self, _h: &Value) {
        self.next("clearInterval");
    }
    fn log(&mut self, event: &str, details: Value, level: Option<&str>) {
        if let Some(e) = self.next("pushLog") {
            let want = match level {
                Some(l) => json!([event, details, l]),
                None => json!([event, details]),
            };
            self.args_eq(&e, want);
        }
    }
    fn set_ctrl(&mut self, battery_grid_w: Value, wallbox_cap_w: Value) {
        self.ctrl = Some((battery_grid_w, wallbox_cap_w));
    }
}

#[derive(Default)]
struct Stand {
    ok: usize,
    bad: usize,
    first: Vec<String>,
}

#[test]
fn p14a_dienst_wie_node() {
    let text = spur_text();
    let mut je_datei: BTreeMap<String, Stand> = BTreeMap::new();
    let mut je_m: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut sitzungen = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let s: Value = serde_json::from_str(line).expect("JSON");
        let Some(events) = s.get("events").and_then(Value::as_array) else { continue };
        sitzungen += 1;
        let src = s["src"].as_str().unwrap_or("?").to_string();
        let stand = je_datei.entry(src.clone()).or_default();
        let mut cfg = Value::Null;
        let mut state = P14aState::default();
        let mut has: HashSet<Cap> = HashSet::new();
        let mut victron_blocked = false;
        let mut svc: Option<P14aService> = None;
        let mut kaputt = false;
        for (k, e) in events.iter().enumerate() {
            if let Some(c) = e.get("cfg") {
                cfg = dec(c);
            }
            if let Some(st) = e.get("state") {
                state = state_of(st);
            }
            if let Some(h) = e.get("has").and_then(Value::as_array) {
                has = h.iter().filter_map(|x| x.as_str().and_then(cap_of)).collect();
            }
            if let Some(b) = e.get("victronBlocked").and_then(Value::as_bool) {
                victron_blocked = b;
            }
            let m = e["m"].as_str().unwrap_or("?").to_string();
            let ext = e.get("ext").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
            let mut env = Replay {
                ext,
                i: 0,
                err: None,
                cfg: cfg.clone(),
                state: state.clone(),
                has: has.clone(),
                data_dir: e.get("dataDir") == Some(&Value::Bool(true)),
                victron_blocked,
                ctrl: None,
            };
            if kaputt || e.get("throws").is_some() {
                kaputt = true;
                continue;
            }
            if let (Some(rb), Some(sv)) = (e.get("relayBefore").filter(|v| !v.is_null()), svc.as_mut()) {
                let r = RelayState::from_json(rb);
                if *sv.relay_state() != r {
                    sv.set_relay_state(r);
                }
            }
            let mut result: Option<Value> = None;
            let args = e.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
            if m == "create" {
                svc = Some(P14aService::new());
            } else if let Some(sv) = svc.as_mut() {
                match m.as_str() {
                    "update" | "interval" => sv.update(&mut env),
                    "start" => sv.start(&mut env),
                    "stop" => sv.stop(&mut env),
                    "pminW" => result = Some(json!(sv.pmin_w(&mut env))),
                    "summary" => result = Some(sv.summary(&mut env)),
                    "limitsKnown" => result = Some(json!(sv.limits_known(&mut env))),
                    "relay" => {
                        let t = dec(args.first().unwrap_or(&Value::Null));
                        // Buffer aus MQTT: `String(buffer)` ist UTF-8-Text (die Rust-Schale reicht die Bytes als Text).
                        let p = match args.get(1) {
                            Some(b) if b.get("type") == Some(&json!("Buffer")) => {
                                let bytes: Vec<u8> =
                                    b["data"].as_array().map_or(vec![], |a| a.iter().filter_map(|x| x.as_u64().map(|v| v as u8)).collect());
                                Value::String(String::from_utf8_lossy(&bytes).into_owned())
                            }
                            x => dec(x.unwrap_or(&Value::Null)),
                        };
                        sv.relay_message(&mut env, t.as_str().unwrap_or(""), &t, &p);
                    }
                    "tick" => {
                        if sv.pending_ticks() == 0 {
                            env.fail("Node-Takt ohne fälligen Rust-Takt".into());
                        }
                        sv.bridge_tick(&mut env);
                    }
                    "after_tick" => sv.after_tick(&mut env),
                    "assist_done" => {
                        let r = args.first();
                        sv.assist_done(&mut env, if is_undef(r) { None } else { r.map(dec) });
                    }
                    "limits_error" => sv.limits_error(&mut env, args.first().and_then(Value::as_str).unwrap_or("")),
                    other => env.fail(format!("unbekanntes Ereignis {other}")),
                }
            }
            if env.err.is_none() && env.i < ext.len() {
                let rest = &ext[env.i];
                env.fail(format!("Node ruft noch {}", rest.get("cb").or_else(|| rest.get("clock")).unwrap_or(&Value::Null)));
            }
            let Some(sv) = svc.as_ref() else { continue };
            let mut fehler = env.err.clone();
            if fehler.is_none()
                && let Some(r) = result
            {
                let mut r = r;
                normalize_numbers(&mut r);
                fehler = diff(&r, &norm(e.get("result").unwrap_or(&Value::Null)), "result");
            }
            if fehler.is_none() {
                fehler = diff(&norm(&sv.ui()), &norm(e.get("ui").unwrap_or(&Value::Null)), "ui");
            }
            if fehler.is_none()
                && let Some((b, w)) = &env.ctrl
            {
                let mut got = json!({"p14aBatteryGridW": b, "p14aWallboxCapW": w});
                normalize_numbers(&mut got);
                fehler = diff(&got, &norm(e.get("ctrl").unwrap_or(&Value::Null)), "ctrl");
            }
            if fehler.is_none() && m != "create" {
                fehler = diff(&norm(&sv.relay_state().to_json()), &norm(e.get("relay").unwrap_or(&Value::Null)), "relay");
            }
            let mm = je_m.entry(m.clone()).or_default();
            match fehler {
                None => {
                    stand.ok += 1;
                    mm.0 += 1;
                }
                Some(f) => {
                    stand.bad += 1;
                    mm.1 += 1;
                    if stand.first.len() < 3 {
                        stand.first.push(format!("#{k} {m}: {f}"));
                    }
                    kaputt = true; // Folgefehler nicht zählen
                }
            }
        }
    }
    let mut bad = 0;
    for (src, s) in &je_datei {
        println!("DATEI\t{src}\t{}\t{}", s.ok, s.bad);
        for f in &s.first {
            println!("  {f}");
        }
        bad += s.bad;
    }
    for (m, (o, b)) in &je_m {
        println!("EREIGNIS\t{m}\t{o}\t{b}");
    }
    println!("Sitzungen {sitzungen}");
    assert!(sitzungen > 400, "Spur zu klein");
    assert_eq!(bad, 0, "Abweichungen vom Node-Dienst");
}

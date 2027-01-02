#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Host-Spur aus der Node-Suite @84694cce abspielen (Koordinator 08.12.).
//!
//! Aufgenommen mit dem Hook `tools/node-vectors/hook` über `createBatteryActuatorHost` in
//! `test/battery-actuators-vendors.test.js`, `test/solis-battery-actuator.test.js` und
//! `test/battery-actuator-orphan.test.js` (44/44 grün mit und ohne Hook), gekürzt mit
//! `tools/host-spur-kuerzen.py` (nur doppelte Config und Uhr-Werte fallen weg).
//!
//! Je Sitzung bekommt der Rust-Host dieselbe Config, denselben Poller-Zustand (`state`: Messwerte über
//! [`battery_telemetry`], Not-Halt, Sperren), dieselben Register-Antworten und dieselben Tor-Antworten. Verglichen wird
//! jede Rückgabe (`acceptSeq`, `supports`, `applySetpoint`, `revoke`, `tick`) und jeder Aufruf nach außen in seiner
//! Reihenfolge: Register lesen (`transport.mbRequest`), `gate.setDevicePolicies`, `gate.setRelease`, `gate.submit`
//! (die ganze Absicht samt Lauf) und `pushLog`.
//!
//! Nicht abgespielt: die Sitzungen mit `goodwe-et` (Rust weicht bewusst ab: eigener Schalter, 47505 vor der Übernahme,
//! Auffrischen alle 10 s – geprüft in `goodwe_frist.rs`, `host_sitzungen.rs`, `profil_simulator.rs`) und die Sitzungen aus `battery-actuator-orphan.test.js` – sie legen Sicherungsdateien vor dem
//! Host-Start selbst an (`fs.writeFileSync`, nicht im Hook); die verwaisten Sicherungen prüft `host_sitzungen.rs`.

use async_trait::async_trait;
use dvhub_actuators::battery_actuators::battery_telemetry;
use dvhub_actuators::battery_core::Lv;
use dvhub_actuators::host::{BatteryActuatorHost, HostEnv};
use dvhub_actuators::js::{JsError, JsResult};
use dvhub_core::ports::actuators::BatteryActuator;
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const SPUR: &str = include_str!("data/host-spur-84694cce.jsonl");

/// `{"$undefined": true}` → weg (wie `JSON.stringify`), `{"$promise": {"resolved": x}}` → x.
fn plain(v: &Value) -> Option<Value> {
    match v {
        Value::Object(m) if m.get("$undefined") == Some(&Value::Bool(true)) => None,
        Value::Object(m) if m.len() == 1 && m.contains_key("$promise") => m["$promise"].get("resolved").and_then(plain),
        Value::Object(m) => Some(Value::Object(m.iter().filter_map(|(k, x)| plain(x).map(|x| (k.clone(), x))).collect())),
        Value::Array(a) => Some(Value::Array(a.iter().map(|x| plain(x).unwrap_or(Value::Null)).collect())),
        x => Some(x.clone()),
    }
}

/// Zahlen vergleichbar machen (`1.0` und `1` sind in JS dasselbe).
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.fract() == 0.0 && f.abs() < 9e15 { json!(f as i64) } else { json!(f) }
        }
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), norm(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        x => x.clone(),
    }
}

fn level(l: Lv) -> Option<Value> {
    match l {
        Lv::Omit => None,
        Lv::Undef => Some(Value::Null),
        Lv::Warn => Some("warn".into()),
        Lv::Error => Some("error".into()),
        Lv::Info => Some("info".into()),
    }
}

/// Aufruf nach außen in Node-Form `{cb, args}`.
fn call(cb: &str, args: Vec<Value>) -> Value {
    json!({"cb": cb, "args": args})
}

const OBSERVED: [&str; 5] = ["0.transport.mbRequest", "0.gate.setDevicePolicies", "0.gate.setRelease", "0.gate.submit", "0.pushLog"];

struct Replay {
    cfg: Value,
    state: Value,
    now: Mutex<f64>,
    mono: Mutex<f64>,
    /// Aufgezeichnete Antworten des laufenden Ereignisses (Register, Tor, deviceGate).
    ext: Mutex<Vec<Value>>,
    /// Was Rust nach außen tat (Node-Form).
    seen: Mutex<Vec<Value>>,
    device_gate: Mutex<VecDeque<Value>>,
}

impl Replay {
    fn take_answer(&self, cb: &str, args: &[Value]) -> Option<Value> {
        let mut ext = self.ext.lock().unwrap();
        let want = norm(&Value::Array(args.to_vec()));
        let i = ext.iter().position(|x| x["cb"] == cb && norm(&plain(&x["args"]).unwrap_or(Value::Null)) == want)?;
        let x = ext.remove(i);
        Some(x)
    }
}

#[async_trait]
impl HostEnv for Replay {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.cfg.clone().into()
    }
    fn now(&self) -> f64 {
        *self.now.lock().unwrap()
    }
    fn mono_now(&self) -> f64 {
        *self.mono.lock().unwrap()
    }
    fn halted(&self) -> bool {
        self.state["ctrl"]["discretionaryWritesPaused"] == Value::Bool(true)
    }
    fn paused_at(&self) -> f64 {
        self.state["ctrl"]["pausedAt"].as_f64().unwrap_or(0.0)
    }
    fn telemetry(&self, max_age_ms: Option<f64>) -> Value {
        battery_telemetry(&self.state["victron"], &self.state["meter"], &self.cfg, self.now(), max_age_ms.unwrap_or(20_000.0))
    }
    fn feed_in_blocked(&self) -> bool {
        let c = &self.state["ctrl"];
        c["_lastDvFeedIn"] == Value::Bool(false)
            || c["_dvPartialBlock"] == Value::Bool(true)
            || c["forcedOff"] == Value::Bool(true)
            || c["negativePriceActive"] == Value::Bool(true)
    }
    fn charge_blocked(&self) -> bool {
        assert!(self.state["ctrl"].get("curtailmentTest").is_none(), "Abregel-Feldtest in der Spur nicht vorgesehen");
        false
    }
    fn push_log(&self, event: &str, data: Value, l: Lv) {
        let mut args = vec![Value::String(event.into()), data];
        if let Some(x) = level(l) {
            args.push(x);
        }
        self.seen.lock().unwrap().push(call("0.pushLog", args));
    }
    fn device_gate(&self) -> Option<String> {
        let mut q = self.device_gate.lock().unwrap();
        let v = if q.len() > 1 { q.pop_front() } else { q.front().cloned() };
        v.and_then(|v| v.as_str().map(str::to_string))
    }
    async fn read(&self, fc: u8, address: u32, count: u32, unit_id: Option<u16>) -> JsResult<Vec<u16>> {
        // Node `deps.read`: `{fc, ...endpoint(cfg), unitId?, address, quantity}`.
        let v = &self.cfg["victron"];
        let mut a = Map::new();
        a.insert("fc".into(), json!(fc));
        for k in ["host", "port", "unitId", "timeoutMs"] {
            if let Some(x) = v.get(k).filter(|x| !x.is_null()) {
                a.insert(k.into(), x.clone());
            }
        }
        if let Some(u) = unit_id {
            a.insert("unitId".into(), json!(u));
        }
        a.insert("address".into(), json!(address));
        a.insert("quantity".into(), json!(count));
        let args = vec![Value::Object(a)];
        self.seen.lock().unwrap().push(call("0.transport.mbRequest", args.clone()));
        let x =
            self.take_answer("0.transport.mbRequest", &args).ok_or_else(|| JsError::new(format!("Spur: Lesen ohne Aufnahme {args:?}")))?;
        if let Some(t) = x.get("throws").or_else(|| x["result"].pointer("/$promise/rejected")) {
            let msg = t.pointer("/$error/message").and_then(Value::as_str).unwrap_or("modbus error");
            return Err(JsError::new(msg));
        }
        let r = plain(&x["result"]).unwrap_or(Value::Null);
        Ok(r.as_array().map(|a| a.iter().map(|w| w.as_u64().unwrap_or(0) as u16).collect()).unwrap_or_default())
    }
    async fn gate_submit(&self, op: Value, run_in_halt: bool) -> JsResult<Value> {
        let mut op = op.as_object().cloned().unwrap();
        let device = op["device"].clone();
        if let Some(pol) = op.remove("x-devicePolicies") {
            let args = vec![device.clone(), pol];
            self.seen.lock().unwrap().push(call("0.gate.setDevicePolicies", args.clone()));
            self.take_answer("0.gate.setDevicePolicies", &args);
        }
        if let Some(rel) = op.remove("x-release") {
            let args = vec![device.clone(), rel];
            self.seen.lock().unwrap().push(call("0.gate.setRelease", args.clone()));
            self.take_answer("0.gate.setRelease", &args);
        }
        let mut args = vec![Value::Object(op)];
        if run_in_halt {
            args.push(json!({"run": "<lauf>"}));
        }
        self.seen.lock().unwrap().push(call("0.gate.submit", args.clone()));
        // Antwort: die nächste aufgezeichnete Tor-Antwort (die Absicht selbst vergleicht die Reihenfolge unten).
        let mut ext = self.ext.lock().unwrap();
        let i = ext.iter().position(|x| x["cb"] == "0.gate.submit").ok_or_else(|| JsError::new("Spur: gate.submit ohne Aufnahme"))?;
        let x = ext.remove(i);
        if let Some(t) = x.get("throws").or_else(|| x["result"].pointer("/$promise/rejected")) {
            return Err(JsError::new(t.pointer("/$error/message").and_then(Value::as_str).unwrap_or("gate error")));
        }
        let mut r = plain(&x["result"]).unwrap_or(Value::Null);
        // `result: undefined` steht in Node als Schlüssel (`'result' in res`); `plain` hat ihn entfernt.
        if x["result"].pointer("/$promise/resolved/result").is_some()
            && let Value::Object(m) = &mut r
        {
            m.entry("result").or_insert(Value::Null);
        }
        Ok(r)
    }
}

fn recorded_calls(ev: &Value) -> Vec<Value> {
    ev["ext"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["cb"].as_str().is_some_and(|c| OBSERVED.contains(&c)))
        .map(|x| {
            let mut args = plain(&x["args"]).unwrap_or(json!([]));
            // Der Lauf ist ein Objekt des Tors; verglichen wird nur, ob einer mitreist.
            if x["cb"] == "0.gate.submit"
                && let Some(a) = args.as_array_mut()
            {
                match a.get(1) {
                    Some(r) if r.get("run").is_some_and(|r| !r.is_null()) => a[1] = json!({"run": "<lauf>"}),
                    _ => a.truncate(1),
                }
            }
            norm(&call(x["cb"].as_str().unwrap(), args.as_array().cloned().unwrap_or_default()))
        })
        .collect()
}

async fn play(spur: &Value) -> Result<usize, String> {
    let dg: VecDeque<Value> = spur["events"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| e["ext"].as_array().unwrap().iter())
        .filter(|x| x["cb"] == "0.deviceGate")
        .map(|x| plain(&x["result"]).unwrap_or(Value::Null))
        .collect();
    let env = Arc::new(Replay {
        cfg: spur["cfg"].clone(),
        state: spur["state"].clone(),
        now: Mutex::new(0.0),
        mono: Mutex::new(0.0),
        ext: Mutex::new(Vec::new()),
        seen: Mutex::new(Vec::new()),
        device_gate: Mutex::new(dg),
    });
    let host = BatteryActuatorHost::new(Arc::clone(&env) as Arc<dyn HostEnv>);
    let mut checked = 0;
    for ev in spur["events"].as_array().unwrap() {
        if let Some(n) = ev["now"].as_f64() {
            *env.now.lock().unwrap() = n;
        }
        if let Some(m) = ev["mono"].as_f64() {
            *env.mono.lock().unwrap() = m;
        }
        *env.ext.lock().unwrap() = ev["ext"].as_array().unwrap().clone();
        env.seen.lock().unwrap().clear();
        let a = ev["args"].as_array().cloned().unwrap_or_default();
        let s = |i: usize| a.get(i).and_then(Value::as_str).unwrap_or_default().to_string();
        let m = ev["m"].as_str().unwrap();
        let got: Option<Value> = match m {
            "acceptSeq" => Some(json!(host.accept_seq_of(&s(0)))),
            "supports" => Some(json!(BatteryActuator::supports(&host, &s(0)))),
            "applySetpoint" => {
                let v = a.get(2).and_then(Value::as_f64).unwrap_or(f64::NAN);
                Some(host.apply_setpoint_raw(&s(0), &s(1), v, &s(3), a.get(4).unwrap_or(&Value::Null)).await)
            }
            "revoke" => {
                let after = a.get(2).and_then(|o| o.get("unlessAcceptedAfter")).and_then(Value::as_u64);
                Some(host.revoke_raw(&s(0), &s(1), after).await)
            }
            "tick" => {
                host.tick_all().await;
                None
            }
            other => return Err(format!("Ereignis {other} nicht abgespielt")),
        };
        let want = ev.get("result").and_then(plain);
        if let Some(t) = ev.get("throws") {
            return Err(format!("#{} {m}: Node warf {t}", ev["i"]));
        }
        if norm(&got.clone().unwrap_or(Value::Null)) != norm(&want.clone().unwrap_or(Value::Null)) {
            return Err(format!("#{} {m}: Rückgabe\n  rust {}\n  node {}", ev["i"], got.unwrap_or_default(), want.unwrap_or_default()));
        }
        let seen: Vec<Value> = env.seen.lock().unwrap().iter().map(norm).collect();
        let rec = recorded_calls(ev);
        if seen != rec {
            let n = seen.iter().zip(&rec).take_while(|(a, b)| a == b).count();
            return Err(format!(
                "#{} {m}: Aufrufe nach außen weichen ab ab Nr. {n} (rust {}, node {})\n  rust {}\n  node {}",
                ev["i"],
                seen.len(),
                rec.len(),
                seen.get(n).map(Value::to_string).unwrap_or_default(),
                rec.get(n).map(Value::to_string).unwrap_or_default()
            ));
        }
        checked += 1 + seen.len();
    }
    Ok(checked)
}

#[tokio::test]
async fn host_spur_wie_node() {
    dvhub_actuators::battery_core::node_parity();
    let mut played = 0;
    let mut checks = 0;
    let mut errors = Vec::new();
    for line in SPUR.lines().filter(|l| !l.trim().is_empty()) {
        let spur: Value = serde_json::from_str(line).unwrap();
        let src = spur["src"].as_str().unwrap().to_string();
        let goodwe = spur["cfg"]["controlWrite"]["gridSetpointW"]["emulate"] == "goodwe-et";
        if goodwe || src.contains("battery-actuator-orphan") {
            continue;
        }
        match play(&spur).await {
            Ok(n) => {
                played += 1;
                checks += n;
            }
            Err(e) => errors.push(format!("{src}: {e}")),
        }
    }
    assert!(errors.is_empty(), "{} Sitzungen abweichend:\n{}", errors.len(), errors.join("\n"));
    assert_eq!(played, 21, "alle Sitzungen aus vendors + solis ohne GoodWe");
    assert!(checks > 150, "zu wenig verglichen: {checks}");
    eprintln!("Host-Spur: {played} Sitzungen, {checks} Vergleiche");
}

//! Sungrow lesend gegen Node `sungrow.js`/`sungrow-second.js` @ 8c0f34ea (`tools/node-vectors/point-read/sungrow.mjs`):
//! Geräteerkennung (Anfragen und Ergebnis), Info-Block, Texte, Betriebszustand, echter SoC, zweiter WR (Auflösung,
//! Telemetrie, System-Summen, Anzeige) und Takte des Slave-Lesers gegen dasselbe Fake-Gerät.

use dvhub_drivers::point_read::Conf;
use dvhub_drivers::poller::RegisterSource;
use dvhub_drivers::sungrow::{self, MasterValues, SecondState, SungrowSecond};
use dvhub_io::modbus::ReadRequest;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// JSON-Gleichheit mit Zahlen nach Wert (Rust schreibt 502.0, Node 502) und fehlendem Schlüssel = null.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => {
            x.iter().all(|(k, v)| same(v, y.get(k).unwrap_or(&Value::Null))) && y.iter().all(|(k, v)| x.contains_key(k) || v.is_null())
        }
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) if !s.trim().is_empty() => s.trim().parse().ok(),
        _ => None,
    }
}

/// Fake-Gerät wie `device()` in sungrow.mjs.
#[derive(Clone)]
struct Dev {
    spec: Value,
    log: Arc<Mutex<Vec<ReadRequest>>>,
}

impl RegisterSource for Dev {
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.log.lock().expect("lock").push(req.clone());
        let a = req.address.to_string();
        let res = match self.spec["fail"][&a].as_str() {
            Some(e) => Err(e.to_string()),
            None => {
                let base = &self.spec["regs"][&a];
                Ok((0..usize::from(req.quantity))
                    .map(|i| match base {
                        Value::Array(l) => l.get(i).and_then(Value::as_u64).unwrap_or(0) as u16,
                        v if i == 0 => v.as_u64().unwrap_or(0) as u16,
                        _ => 0,
                    })
                    .collect())
            }
        };
        async move { res }
    }
}

fn data() -> Value {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/sungrow.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    d
}

#[tokio::test]
async fn erkennung_wie_node() {
    let d = data();
    let mut bad = Vec::new();
    for x in d["identify"].as_array().expect("identify") {
        let id = x["id"].as_str().unwrap_or("?");
        let dev = Dev { spec: x["device"].clone(), log: Arc::default() };
        let got = match sungrow::identify_sungrow(&dev, &Conf::new()).await {
            Ok(i) => json!({"ok": serde_json::to_value(&i).expect("json")}),
            Err(e) => json!({"error": e}),
        };
        if !same(&x["result"], &got) {
            bad.push(format!("{id}: node {} / rust {got}", x["result"]));
        }
        let want: Vec<(u64, u64, u64)> = x["requests"]
            .as_array()
            .expect("req")
            .iter()
            .map(|r| (r["fc"].as_u64().unwrap_or(0), r["address"].as_u64().unwrap_or(0), r["quantity"].as_u64().unwrap_or(0)))
            .collect();
        let log: Vec<(u64, u64, u64)> =
            dev.log.lock().expect("lock").iter().map(|r| (u64::from(r.fc), u64::from(r.address), u64::from(r.quantity))).collect();
        if want != log {
            bad.push(format!("{id}: Anfragen node {want:?} / rust {log:?}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn reine_funktionen_wie_node() {
    let d = data();
    let mut bad = Vec::new();
    for x in d["info"].as_array().expect("info") {
        let regs: Vec<u16> = serde_json::from_value(x["regs"].clone()).expect("regs");
        let got = serde_json::to_value(sungrow::decode_sungrow_info_block(&regs)).expect("json");
        if !same(&x["out"], &got) {
            bad.push(format!("Info {regs:?}: node {} / rust {got}", x["out"]));
        }
    }
    for x in d["strings"].as_array().expect("strings") {
        let regs: Vec<u16> = serde_json::from_value(x["regs"].clone()).expect("regs");
        let got = sungrow::decode_sungrow_string(&regs);
        if x["out"].as_str() != got.as_deref() {
            bad.push(format!("Text {regs:?}: node {} / rust {got:?}", x["out"]));
        }
    }
    for x in d["running"].as_array().expect("running") {
        let code = x["code"].as_u64().map(|c| c as u16);
        if x["text"].as_str() != sungrow::running_state_text(code).as_deref()
            || x["emergency"].as_bool() != Some(sungrow::is_sungrow_emergency_charge(code))
        {
            bad.push(format!("Zustand {}: node {} {}", x["code"], x["text"], x["emergency"]));
        }
    }
    for x in d["realSoc"].as_array().expect("realSoc") {
        let a = x["args"].as_array().expect("args");
        let got = sungrow::sungrow_real_soc_pct(num(&a[0]), num(&a[1]), num(&a[2]));
        if !same(&x["out"], &json!(got)) {
            bad.push(format!("SoC {a:?}: node {} / rust {got:?}", x["out"]));
        }
    }
    for x in d["resolve"].as_array().expect("resolve") {
        let got = serde_json::to_value(sungrow::resolve_second_inverter(&x["cfg"])).expect("json");
        if !same(&x["out"], &got) {
            bad.push(format!("Auflösung {}: node {} / rust {got}", x["cfg"], x["out"]));
        }
    }
    let now = 1_763_600_000_000i64;
    for x in d["telemetry"].as_array().expect("telemetry") {
        let st = second_state(&x["state"]["sungrowSecond"]);
        let got = serde_json::to_value(sungrow::second_inverter_telemetry(st.as_ref(), &x["cfg"], now, sungrow::SECOND_MAX_AGE_MS))
            .expect("json");
        if !same(&x["out"], &got) {
            bad.push(format!("Telemetrie {}: node {} / rust {got}", x["id"], x["out"]));
        }
    }
    for x in d["system"].as_array().expect("system") {
        let v = &x["victron"];
        let m = MasterValues {
            battery_power_w: num(&v["batteryPowerW"]),
            pv_power_w: num(&v["pvPowerW"]),
            pv_total_w: num(&v["pvTotalW"]),
            soc: num(&v["soc"]),
        };
        let sec = (!x["second"].is_null()).then(|| sungrow::SecondTelemetry {
            battery_power_w: num(&x["second"]["batteryPowerW"]),
            pv_power_w: num(&x["second"]["pvPowerW"]),
            soc_pct: num(&x["second"]["socPct"]),
            bdc_rated_w: None,
            max_charge_w_device: None,
            max_discharge_w_device: None,
            min_soc_pct_device: None,
            max_soc_pct_device: None,
            emergency_charge: false,
            soc_uncertain: false,
            soc_raw_pct: None,
        });
        let o = &x["opts"];
        let got = serde_json::to_value(sungrow::sungrow_system_telemetry(
            m,
            sec.as_ref(),
            num(&o["masterCapacityWh"]).unwrap_or(0.0),
            num(&o["secondCapacityWh"]).unwrap_or(0.0),
        ))
        .expect("json");
        if !same(&x["out"], &got) {
            bad.push(format!("System {v}: node {} / rust {got}", x["out"]));
        }
    }
    for x in d["socs"].as_array().expect("socs") {
        let a = x["args"].as_array().expect("args");
        let o = &a[2];
        let soc = sungrow::sungrow_system_soc(
            num(&a[0]),
            num(&a[1]),
            num(&o["masterCapacityWh"]).unwrap_or(0.0),
            num(&o["secondCapacityWh"]).unwrap_or(0.0),
        );
        let floor = sungrow::sungrow_soc_floor(num(&a[0]), num(&a[1]));
        if !same(&x["soc"], &json!(soc)) || !same(&x["floor"], &json!(floor)) {
            bad.push(format!("System-SoC {a:?}: node {} {} / rust {soc:?} {floor:?}", x["soc"], x["floor"]));
        }
    }
    for x in d["views"].as_array().expect("views") {
        let st = second_state(&x["state"]["sungrowSecond"]);
        let mut want = x["out"].clone();
        if let Some(o) = want.as_object_mut() {
            o.remove("health"); // Modbus-Gesundheit des Slave-Lesepfads: in Rust nicht nachgebaut
        }
        let got = serde_json::to_value(sungrow::sungrow_second_view(st.as_ref(), &x["cfg"])).expect("json");
        if !same(&want, &got) {
            bad.push(format!("Anzeige {}: node {want} / rust {got}", x["id"]));
        }
    }
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

/// `state.sungrowSecond` aus Node-JSON (Zahlen nur, wenn endlich).
fn second_state(v: &Value) -> Option<SecondState> {
    if !v.is_object() {
        return None;
    }
    Some(SecondState {
        enabled: v["enabled"].as_bool().unwrap_or(false),
        online: v["online"].as_bool(),
        host: v["host"].as_str().map(String::from),
        battery_power_w: num(&v["batteryPowerW"]),
        pv_power_w: num(&v["pvPowerW"]).filter(|_| v["pvPowerW"].is_number()),
        soc_pct: num(&v["socPct"]),
        soc_uncertain: v["socUncertain"].as_bool(),
        soc_uncertain_reason: v.get("socUncertainReason").map(|r| r.as_str().map(String::from)),
        soc_raw_pct: v.get("socRawPct").map(num),
        bdc_rated_w: num(&v["bdcRatedW"]),
        battery_capacity_suggestion_wh: num(&v["batteryCapacitySuggestionWh"]),
        max_charge_w_device: num(&v["maxChargeWDevice"]),
        max_discharge_w_device: num(&v["maxDischargeWDevice"]),
        battery_capacity_limit_wh: num(&v["batteryCapacityLimitWh"]),
        max_soc_pct_device: num(&v["maxSocPctDevice"]),
        min_soc_pct_device: num(&v["minSocPctDevice"]),
        running_state: v["runningState"].as_u64().map(|x| x as u16),
        running_state_text: v["runningStateText"].as_str().map(String::from),
        emergency_charge: v["emergencyCharge"].as_bool().unwrap_or(false),
        aggregate: v["aggregate"].as_bool().unwrap_or(false),
        tick_ms: v["tickMs"].as_u64(),
        errors: v["errors"].as_u64().unwrap_or(0) as u32,
        updated_at: v["updatedAt"].as_i64().unwrap_or(0),
        updated_mono: None,
        reason: v["reason"].as_str().map(String::from),
    })
}

/// Slave-Fake: spielt Nodes Antworten (Wörter bzw. Fehler) in Reihenfolge ab und merkt sich die Anfragen.
#[derive(Clone, Default)]
struct Replay {
    want: Arc<Mutex<VecDeque<Value>>>,
    bad: Arc<Mutex<Vec<String>>>,
}

impl RegisterSource for Replay {
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let next = self.want.lock().expect("lock").pop_front();
        let got = (
            req.host.clone(),
            u64::from(req.port),
            u64::from(req.unit_id),
            u64::from(req.fc),
            u64::from(req.address),
            u64::from(req.quantity),
        );
        let res = match next {
            None => {
                self.bad.lock().expect("lock").push(format!("zusätzliche Anfrage {got:?}"));
                Err("Fake: keine Antwort".to_string())
            }
            Some(w) => {
                let want = (
                    w["host"].as_str().unwrap_or("").to_string(),
                    w["port"].as_u64().unwrap_or(0),
                    w["unitId"].as_u64().unwrap_or(0),
                    w["fc"].as_u64().unwrap_or(0),
                    w["address"].as_u64().unwrap_or(0),
                    w["quantity"].as_u64().unwrap_or(0),
                );
                if want != got {
                    self.bad.lock().expect("lock").push(format!("Anfrage node {want:?} / rust {got:?}"));
                }
                match w["error"].as_str() {
                    Some(e) => Err(e.to_string()),
                    None => Ok(serde_json::from_value(w["words"].clone()).expect("words")),
                }
            }
        };
        async move { res }
    }
}

#[tokio::test]
async fn zweiter_wr_takte_wie_node() {
    let d = data();
    let mut bad = Vec::new();
    let mut ticks = 0usize;
    for sc in d["secondTicks"].as_array().expect("secondTicks") {
        let id = sc["id"].as_str().unwrap_or("?");
        let mut reader = SungrowSecond::new();
        let src = Replay::default();
        let (t0, step) = (sc["t0"].as_i64().expect("t0"), sc["step"].as_i64().expect("step"));
        for (i, t) in sc["ticks"].as_array().expect("ticks").iter().enumerate() {
            *src.want.lock().expect("lock") =
                sc["requests"].as_array().expect("req").iter().filter(|r| r["tick"].as_u64() == Some(i as u64)).cloned().collect();
            let now = t0 + step * i as i64;
            reader.tick(&sc["cfg"], &src, || now).await;
            ticks += 1;
            let left = src.want.lock().expect("lock").len();
            if left > 0 {
                bad.push(format!("{id} Takt {i}: {left} Node-Anfragen fehlen in Rust"));
            }
            for e in src.bad.lock().expect("lock").drain(..) {
                bad.push(format!("{id} Takt {i}: {e}"));
            }
            let got = serde_json::to_value(&reader.state).expect("json");
            if !same(&t["state"], &got) {
                bad.push(format!("{id} Takt {i}:\n    node {}\n    rust {got}", t["state"]));
            }
        }
    }
    assert!(ticks >= 30, "zu wenige Takte");
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

/// JS `Number(v)` für die Wächter-Eingaben (`null` → 0, `''` → 0, Text → Zahl oder NaN).
fn js_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) if s == "NaN" => f64::NAN,
        Value::String(s) if s.trim().is_empty() => 0.0,
        Value::String(s) => s.trim().parse().unwrap_or(f64::NAN),
        Value::Bool(b) => f64::from(u8::from(*b)),
        _ => f64::NAN,
    }
}

/// `fin(raw)` in sungrow-soc-guard.js: nicht null, nicht `''`, `Number(raw)` endlich.
fn guard_raw(v: &Value) -> Option<f64> {
    match v {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        other => Some(js_number(other)).filter(|x| x.is_finite()),
    }
}

#[test]
fn ladestand_waechter_wie_node() {
    let d = data();
    let mut bad = Vec::new();
    let mut steps = 0usize;
    for sc in d["socGuard"].as_array().expect("socGuard") {
        let id = sc["id"].as_str().unwrap_or("?");
        let mut g = sungrow::SocGuard::default();
        for (i, st) in sc["steps"].as_array().expect("steps").iter().enumerate() {
            match st["reset"].as_str() {
                Some("alle") => g.reset(None),
                Some(k) => g.reset(Some(k)),
                None => {}
            }
            let key = st["key"].as_str().expect("key");
            let got = serde_json::to_value(g.check(key, guard_raw(&st["raw"]), js_number(&st["monoMs"]))).expect("json");
            steps += 1;
            if !same(&st["out"], &got) {
                bad.push(format!("{id} Schritt {i} ({key}, {}): node {} / rust {got}", st["raw"], st["out"]));
            }
        }
    }
    assert!(steps >= 150, "zu wenige Schritte: {steps}");
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

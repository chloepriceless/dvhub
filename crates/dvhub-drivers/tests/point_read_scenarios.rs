//! Lese-Szenarien aus Node `readPointValue` (point-read.js @ 8c0f34ea, `tools/node-vectors/point-read/read.mjs`):
//! je Szenario Lesungen mit gemeinsamem Takt-Zustand gegen ein Fake-Gerät. Rust muss dieselben Anfragen in derselben
//! Reihenfolge stellen (Unit, FC, Adresse, Menge, atomar E7) und dasselbe Ergebnis liefern (Wert bitgenau bzw.
//! Fehlertext und `valueUnknown`). Die Antworten spielt der Fake genau so ab, wie Node sie bekommen hat – auch die
//! Ablehnung einer atomaren Lesung über dem Registerdeckel (`MODBUS_ATOMIC_OVER_CAP`, Text des echten Transports).

use dvhub_drivers::point_read::{Conf, ReadCtx, read_point_value};
use dvhub_drivers::poller::RegisterSource;
use dvhub_io::modbus::ReadRequest;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Replay {
    expected: Arc<Mutex<VecDeque<Value>>>,
    mismatch: Arc<Mutex<Vec<String>>>,
}

impl RegisterSource for Replay {
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.replay(req, false)
    }

    fn read_atomic(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.replay(req, true)
    }
}

impl Replay {
    fn replay(&self, req: ReadRequest, atomic: bool) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let next = self.expected.lock().expect("lock").pop_front();
        let got = (u64::from(req.unit_id), u64::from(req.fc), u64::from(req.address), u64::from(req.quantity), atomic);
        let res = match next {
            None => {
                self.mismatch.lock().expect("lock").push(format!("zusätzliche Anfrage {got:?}"));
                Err("Fake: keine Antwort".to_string())
            }
            Some(e) => {
                let want = (
                    e["unitId"].as_u64().unwrap_or(0),
                    e["fc"].as_u64().unwrap_or(0),
                    e["address"].as_u64().unwrap_or(0),
                    e["quantity"].as_u64().unwrap_or(0),
                    e["atomic"].as_bool().unwrap_or(false),
                );
                if want != got {
                    self.mismatch.lock().expect("lock").push(format!("Anfrage Node {want:?} / Rust {got:?}"));
                }
                match &e["error"] {
                    Value::String(s) => Err(s.clone()),
                    _ => Ok(serde_json::from_value(e["words"].clone()).expect("words")),
                }
            }
        };
        async move { res }
    }
}

fn same_value(want: &Value, got: Option<f64>) -> bool {
    match want {
        Value::Null => got.is_none(),
        Value::String(s) if s == "-0" => got.is_some_and(|g| g == 0.0 && g.is_sign_negative()),
        Value::String(s) if s == "NaN" => got.is_some_and(f64::is_nan),
        Value::Number(n) => got.is_some_and(|g| {
            let w = n.as_f64().expect("f64");
            g.to_bits() == w.to_bits() || (g == 0.0 && w == 0.0 && !g.is_sign_negative())
        }),
        _ => false,
    }
}

#[tokio::test]
async fn read_point_value_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/read.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let scenarios = d["scenarios"].as_array().expect("scenarios");
    assert!(scenarios.len() > 300, "zu wenige Szenarien");
    let (mut steps, mut requests, mut bad) = (0usize, 0usize, Vec::new());
    for sc in scenarios {
        let id = sc["id"].as_str().unwrap_or("?");
        let src = Replay::default();
        let ctx = ReadCtx::new();
        for (i, st) in sc["steps"].as_array().expect("steps").iter().enumerate() {
            steps += 1;
            if st["newCycle"].as_bool() == Some(true) {
                ctx.new_cycle();
            }
            let reqs = st["requests"].as_array().expect("requests");
            requests += reqs.len();
            *src.expected.lock().expect("lock") = reqs.iter().cloned().collect();
            src.mismatch.lock().expect("lock").clear();
            let conf: Conf = serde_json::from_value(st["conf"].clone()).expect("conf");
            let res = read_point_value(&conf, &src, &ctx).await;
            let tag = format!("{id} Schritt {i}");
            let mut m = src.mismatch.lock().expect("lock").clone();
            let left = src.expected.lock().expect("lock").len();
            if left > 0 {
                m.push(format!("{left} Node-Anfragen fehlen in Rust"));
            }
            let want = &st["result"];
            let ok = match (&res, want.get("error")) {
                (Ok(v), None) => same_value(&want["value"], *v),
                (Err(e), Some(Value::String(msg))) => e.msg == *msg && e.value_unknown == (want["valueUnknown"].as_bool() == Some(true)),
                _ => false,
            };
            if !ok {
                m.push(format!("Ergebnis Node {want} / Rust {res:?}"));
            }
            if !m.is_empty() {
                bad.push(format!("{tag}: {}", m.join("; ")));
            }
        }
    }
    eprintln!("point-read Szenarien: {} Szenarien, {steps} Lesungen, {requests} Anfragen", scenarios.len());
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
}

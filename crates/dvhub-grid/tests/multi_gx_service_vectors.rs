//! Dienst der zweiten GX (`dvhub_grid::multi_gx_multi_gx::MultiGx`) gegen Node `createMultiGx` @84694cce: 120 Folgen
//! à 30 Takte mit nachgebildetem Transport und Tor (`tests/data/multi-gx-service.json.gz`, Werkzeug
//! `tools/mgx-service-vectors.mjs`, fester Samen). Je Takt dieselben Aufrufe (Lesen, Freigabe, Schreiben samt
//! Registerwörtern, Verfügbarkeit, Log) in derselben Reihenfolge und derselbe `state.multiGx` danach.

use dvhub_config::js::normalize_numbers;
use dvhub_grid::multi_gx_multi_gx::{MgConf, MgEnv, MultiGx, release_state};
use serde_json::{Value, json};
use std::collections::VecDeque;

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/multi-gx-service.json.gz");

struct Env {
    t: Value,
    want: VecDeque<Value>,
    calls: Vec<Value>,
    published: Option<Value>,
}

impl Env {
    fn next(&mut self, kind: &str) -> Value {
        match self.want.pop_front() {
            Some(c) if c[0] == json!(kind) => c,
            other => panic!("erwartet {other:?}, Rust ruft {kind}"),
        }
    }
}

#[async_trait::async_trait]
impl MgEnv for Env {
    fn now(&mut self) -> f64 {
        self.t["now"].as_f64().expect("now")
    }
    fn mono(&mut self) -> f64 {
        self.t["mono"].as_f64().expect("mono")
    }
    fn cfg(&mut self) -> Value {
        self.t["cfg"].clone()
    }
    fn state(&mut self) -> Value {
        self.t["state"].clone()
    }
    fn battery_power_stamp(&mut self) -> Option<f64> {
        self.t["bpStamp"].as_f64()
    }
    async fn read(&mut self, c: &MgConf, fc: u8, address: u16, quantity: u16) -> Result<Value, String> {
        let args = json!({"host": c.host, "port": c.port, "unitId": c.unit_id, "fc": fc, "address": address, "quantity": quantity, "timeoutMs": 1500});
        let w = self.next("read");
        let r = w.get(2).cloned().unwrap_or(Value::Null);
        self.calls.push(json!(["read", args, r]));
        if r == json!("throw") { Err("Zeitüberschreitung".into()) } else { Ok(r) }
    }
    fn sync_release(&mut self, cfg: &Value) {
        let _ = self.next("release");
        self.calls.push(json!(["release", "gx2", release_state(cfg)]));
    }
    async fn submit(&mut self, op: Value) -> Result<(), String> {
        let w = self.next("submit");
        self.calls.push(json!(["submit", op, w[2]]));
        match w[2].as_str() {
            Some(e) => Err(e.to_string()),
            None => Ok(()),
        }
    }
    fn on_availability(&mut self, included: bool) {
        let _ = self.next("avail");
        self.calls.push(json!(["avail", included]));
    }
    fn publish(&mut self, v: Value) {
        self.published = Some(v);
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>) {
        let _ = self.next("log");
        self.calls.push(json!(["log", event, data, level]));
    }
}

#[tokio::test]
async fn zweite_gx_wie_node() {
    let out = std::process::Command::new("gzip").args(["-dc", DATA]).output().expect("gzip fehlt");
    assert!(out.status.success());
    let sessions: Vec<Value> = serde_json::from_slice(&out.stdout).expect("JSON");
    let (mut n, mut writes, mut fails) = (0usize, 0usize, Vec::<String>::new());
    'folge: for (si, s) in sessions.iter().enumerate() {
        let mut mg = MultiGx::new();
        let mut last: Option<Value> = None;
        for (k, t) in s["ticks"].as_array().expect("Takte").iter().enumerate() {
            n += 1;
            let mut env = Env {
                t: t.clone(),
                want: t["calls"].as_array().expect("Aufrufe").iter().cloned().collect(),
                calls: vec![],
                published: None,
            };
            let res = futures_like(mg.tick(&mut env)).await;
            if let Some(p) = env.published.take() {
                last = Some(p);
            }
            writes += env.calls.iter().filter(|c| c[0] == json!("submit")).count();
            let mut got = json!({"calls": env.calls, "threw": res.err(), "after": last});
            let mut want = json!({"calls": t["calls"], "threw": t["threw"], "after": t["after"]});
            normalize_numbers(&mut got);
            normalize_numbers(&mut want);
            if got != want {
                fails.push(format!("Folge {si} Takt {k}:\n rust {got}\n node {want}"));
                continue 'folge;
            }
        }
    }
    println!("{n} Takte, {writes} Schreibvorgänge");
    assert!(fails.is_empty(), "{} Folgen weichen ab:\n{}", fails.len(), fails.iter().take(3).cloned().collect::<Vec<_>>().join("\n"));
    assert!(n >= 3600 && writes >= 800);
}

async fn futures_like<F: std::future::Future>(f: F) -> F::Output {
    f.await
}

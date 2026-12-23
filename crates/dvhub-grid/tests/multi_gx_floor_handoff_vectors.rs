//! Boden-Übergabe der zweiten GX (`dvhub_grid::multi_gx_floor_handoff`) gegen Node `createFloorHandoff` @84694cce:
//! zufällige Folgen mit nachgebildeter Haupt-GX (`tests/data/multi-gx-floor-handoff.json.gz`, Werkzeug
//! `tools/fh-vectors.mjs`, fester Samen). Je Schritt (Anlegen, `onFloorHold`, `maintain`): dieselben Aufrufe (Speicher,
//! 2720-Lesen, Schreiben mit Not-Halt-Tor, Log) in derselben Reihenfolge, dasselbe Ergebnis, `status()`,
//! `state.multiGxHandoff` und `schedule.lastWrite` danach. `DVHUB_FH_SPUR` = andere Datei.

use dvhub_config::js::normalize_numbers;
use dvhub_grid::multi_gx_floor_handoff::{FhEnv, FloorHandoff};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/multi-gx-floor-handoff.json.gz");

struct Env {
    t: Value,
    state: Value,
    marks: BTreeMap<(String, String), f64>,
    want: VecDeque<Value>,
    calls: Vec<Value>,
}

fn at<'a>(v: &'a Value, p: &str) -> Option<&'a Value> {
    p.split('.').try_fold(v, |o, k| o.get(k))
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
impl FhEnv for Env {
    fn now(&mut self) -> f64 {
        self.t["now"].as_f64().expect("now")
    }
    fn mono(&mut self) -> f64 {
        self.t["mono"].as_f64().expect("mono")
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.t["cfg"].clone().into()
    }
    fn state(&mut self) -> &mut Value {
        &mut self.state
    }
    fn stamp_of(&mut self, container: &str, key: &str) -> Option<f64> {
        let m = *self.marks.get(&(container.to_string(), key.to_string()))?;
        // Node validMark: Behälter da und Stempel unverändert (der Treiber setzt Marken nur auf frische Objekte)
        at(&self.state, container).and_then(|c| c.get(key)).filter(|v| v.is_number()).map(|_| m)
    }
    fn mono_age_multigx(&mut self) -> Option<f64> {
        self.t["mgAge"].as_f64()
    }
    fn has_store(&mut self) -> bool {
        self.t["hasStore"] == json!(true)
    }
    fn store_load(&mut self) -> Result<Value, String> {
        self.calls.push(json!(["store_load"]));
        let c = self.next("store_load");
        match c.get(1) {
            None => Err("Datei kaputt".into()),
            Some(v) => {
                self.calls.last_mut().expect("Aufruf").as_array_mut().expect("Liste").push(v.clone());
                Ok(v.clone())
            }
        }
    }
    fn store_save(&mut self, v: &Value) -> Result<(), String> {
        self.calls.push(json!(["store_save", v]));
        let c = self.next("store_save");
        if c.get(2) == Some(&json!("throw")) {
            self.calls.last_mut().expect("Aufruf").as_array_mut().expect("Liste").push(json!("throw"));
            return Err("voll".into());
        }
        Ok(())
    }
    fn store_clear(&mut self) -> Result<(), String> {
        self.calls.push(json!(["store_clear"]));
        let c = self.next("store_clear");
        if c.get(1) == Some(&json!("throw")) {
            self.calls.last_mut().expect("Aufruf").as_array_mut().expect("Liste").push(json!("throw"));
            return Err("weg".into());
        }
        Ok(())
    }
    fn transport_type(&mut self) -> String {
        self.t["transport"].as_str().unwrap_or("modbus").to_string()
    }
    fn battery_needed(&mut self) -> Result<Value, String> {
        match &self.t["needs"] {
            Value::String(s) if s == "throw" => Err("x".into()),
            v => Ok(v.clone()),
        }
    }
    fn has_read_exact(&mut self) -> bool {
        self.t["hasExact"] == json!(true)
    }
    async fn read_exact(&mut self) -> Result<Value, String> {
        self.calls.push(json!(["read_exact"]));
        let c = self.next("read_exact");
        let r = c.get(1).cloned().unwrap_or(Value::Null);
        self.calls.last_mut().expect("Aufruf").as_array_mut().expect("Liste").push(r.clone());
        if r == json!("throw") { Err("2720 Zeitüberschreitung".into()) } else { Ok(r) }
    }
    async fn apply(&mut self, target: &str, value: f64, source: &str, stop_restore: bool) -> Value {
        let c = self.next("apply");
        let (res, lw, mark) = (c[5].clone(), c[6].clone(), c[7].clone());
        self.calls.push(json!(["apply", target, value, source, stop_restore, res, lw, mark]));
        let key = ("schedule.lastWrite.maxDischargeW".to_string(), "at".to_string());
        if !lw.is_null() {
            let s = self.state.as_object_mut().expect("state");
            let sch = s.entry("schedule").or_insert(json!({}));
            if !sch.is_object() {
                *sch = json!({});
            }
            let lwo = sch.as_object_mut().expect("schedule").entry("lastWrite").or_insert(json!({}));
            if !lwo.is_object() {
                *lwo = json!({});
            }
            lwo["maxDischargeW"] = lw;
            match mark.as_f64() {
                Some(m) => self.marks.insert(key, m),
                None => self.marks.remove(&key),
            };
        }
        res
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>) {
        self.calls.push(json!(["log", event, data, level]));
        if self.want.front().is_some_and(|c| c[0] == json!("log")) {
            self.want.pop_front();
        }
    }
}

fn spur() -> Vec<Value> {
    let path = std::env::var("DVHUB_FH_SPUR").unwrap_or_else(|_| DATA.to_string());
    let out = std::process::Command::new("gzip").args(["-dc", &path]).output().expect("gzip fehlt");
    assert!(out.status.success(), "gzip -dc {path}");
    serde_json::from_slice(&out.stdout).expect("JSON")
}

#[test]
fn boden_uebergabe_wie_node() {
    let sessions = spur();
    let (mut n, mut fails, mut phases) = (0usize, Vec::<String>::new(), BTreeMap::<String, usize>::new());
    'folge: for (si, s) in sessions.iter().enumerate() {
        let rt = tokio::runtime::Builder::new_current_thread().build().expect("Laufzeit");
        let mut fh: Option<FloorHandoff> = None;
        for (k, t) in s["steps"].as_array().expect("Schritte").iter().enumerate() {
            n += 1;
            let marks = t["marks"]
                .as_array()
                .expect("Marken")
                .iter()
                .map(|m| ((m[0].as_str().expect("p").to_string(), m[1].as_str().expect("k").to_string()), m[2].as_f64().expect("m")))
                .collect();
            let mut env = Env {
                t: t.clone(),
                state: t["state"].clone(),
                marks,
                want: t["calls"].as_array().expect("Aufrufe").iter().cloned().collect(),
                calls: vec![],
            };
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut r = Value::Null;
                match t["kind"].as_str() {
                    Some("create") => fh = Some(FloorHandoff::new(&mut env)),
                    Some("hold") => r = fh.as_mut().expect("fh").on_floor_hold(&mut env, &t["req"]).map_or(Value::Null, |x| json!(x)),
                    _ => rt.block_on(fh.as_mut().expect("fh").maintain(&mut env)),
                }
                r
            }));
            let r = match run {
                Ok(r) => r,
                Err(e) => {
                    let msg = e.downcast_ref::<String>().cloned().unwrap_or_default();
                    fails.push(format!("Folge {si} Schritt {k} ({}): {msg}\n rust-Aufrufe {}", t["kind"], json!(env.calls)));
                    continue 'folge;
                }
            };
            let f = fh.as_ref().expect("fh");
            *phases.entry(f.status()["phase"].as_str().unwrap_or("").to_string()).or_default() += 1;
            let mut got = json!({"calls": env.calls, "result": r, "status": f.status(), "handoff": env.state.get("multiGxHandoff"),
                "lastWrite": at(&env.state, "schedule.lastWrite")});
            let mut want = json!({"calls": t["calls"], "result": t["result"], "status": t["status"], "handoff": t["handoff"], "lastWrite": t["lastWrite"]});
            normalize_numbers(&mut got);
            normalize_numbers(&mut want);
            if got != want {
                fails.push(format!("Folge {si} Schritt {k} ({}):\n rust {got}\n node {want}", t["kind"]));
                continue 'folge;
            }
        }
    }
    println!("{n} Schritte, Phasen {phases:?}");
    assert!(fails.is_empty(), "{} Folgen weichen ab:\n{}", fails.len(), fails.iter().take(3).cloned().collect::<Vec<_>>().join("\n"));
    assert!(n >= 5000 && phases.get("active").copied().unwrap_or(0) >= 300);
}

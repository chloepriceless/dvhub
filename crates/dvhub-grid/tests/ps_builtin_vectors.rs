//! Eingebaute Peak-Shaving-Funktion (`dvhub_grid::peak_shaving_builtin::BuiltinPs`) gegen Node
//! `createBuiltinPeakShaving` @84694cce: 150 Folgen × 25 Takte aus `tools/ps-builtin-vectors.mjs`
//! (`tests/data/ps-builtin.json.gz`). Je Takt Aufrufe (Lesen, Freigabe, Schreiben) in Reihenfolge, Protokoll,
//! `state.ctrl._peakShaving.builtin` und die Sicherungsdatei gleich.

use dvhub_config::js::{normalize_numbers, stringify};
use dvhub_grid::peak_shaving_builtin::{BiEnv, BuiltinPs};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/ps-builtin.json.gz");

struct Env {
    now: f64,
    mono: f64,
    cfg: Value,
    paused: bool,
    blocked: Option<String>,
    target: Value,
    has_path: bool,
    file: Option<String>,
    save_fail: bool,
    calls: VecDeque<Value>,
    logs: Vec<Value>,
    at: String,
}

fn norm(mut v: Value) -> Value {
    normalize_numbers(&mut v);
    v
}

impl Env {
    fn next(&mut self, kind: &str) -> Value {
        let c = self.calls.pop_front().unwrap_or_else(|| panic!("{}: kein Aufruf mehr, erwartet {kind}", self.at));
        assert_eq!(c[0], json!(kind), "{}: Aufruf {c}", self.at);
        c
    }
}

#[async_trait::async_trait]
impl BiEnv for Env {
    fn now(&mut self) -> f64 {
        self.now
    }
    fn mono(&mut self) -> f64 {
        self.mono
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.cfg.clone().into()
    }
    fn paused(&mut self) -> bool {
        self.paused
    }
    fn device_write_gate(&mut self, _cfg: &Value) -> Option<String> {
        self.blocked.clone()
    }
    fn target_w(&mut self, _cfg: &Value) -> Option<Value> {
        (self.target != json!("__undefined")).then(|| self.target.clone())
    }
    async fn read(&mut self, cfg: &Value, fc: u8, address: u16, quantity: u16) -> Result<Value, String> {
        let c = self.next("read");
        let v = &cfg["victron"];
        let mut args = Map::new();
        args.insert("fc".into(), json!(fc));
        for k in ["host", "port", "unitId", "timeoutMs"] {
            if let Some(x) = v.get(k).filter(|x| !x.is_null()) {
                args.insert(k.into(), x.clone());
            }
        }
        args.insert("address".into(), json!(address));
        args.insert("quantity".into(), json!(quantity));
        assert_eq!(norm(Value::Object(args)), norm(c[1].clone()), "{}: Lesen", self.at);
        if c[2] == json!("throw") { Err("Zeitüberschreitung".into()) } else { Ok(c[2].clone()) }
    }
    fn sync_release(&mut self, cfg: &Value) {
        let c = self.next("release");
        let ws = &cfg["writeSafety"];
        let st = if ws.get("ok") != Some(&json!(false)) {
            "open"
        } else if ws["reason"] == json!("manufacturer_profile_error") {
            "profileInvalid"
        } else {
            "setupIncomplete"
        };
        assert_eq!((c[1].clone(), c[2].clone()), (json!("ps-builtin"), json!(st)), "{}: Freigabe", self.at);
    }
    async fn submit(&mut self, op: Value) -> Result<(), String> {
        let c = self.next("submit");
        assert_eq!(norm(op), norm(c[1].clone()), "{}: Schreiben", self.at);
        match c[2].as_str() {
            Some(e) => Err(e.to_string()),
            None => Ok(()),
        }
    }
    fn state_load(&mut self) -> Option<String> {
        self.file.clone()
    }
    fn state_save(&mut self, saved: Option<&Value>) -> Result<(), String> {
        match saved {
            Some(v) => {
                if self.save_fail {
                    return Err("EROFS: read-only file system".into());
                }
                self.file = Some(format!("{}\n", stringify(Some(v))));
            }
            None => self.file = None,
        }
        Ok(())
    }
    fn has_state_path(&mut self) -> bool {
        self.has_path
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>) {
        self.logs.push(json!([event, data, level]));
    }
}

#[tokio::test]
async fn wie_node() {
    let out = std::process::Command::new("gzip").args(["-dc", DATA]).output().expect("gzip fehlt");
    let sessions: Vec<Value> = serde_json::from_slice(&out.stdout).expect("JSON");
    let mut n = 0;
    for (si, s) in sessions.iter().enumerate() {
        let init = &s["init"];
        let mut env = Env {
            now: init["now"].as_f64().expect("now"),
            mono: init["mono"].as_f64().expect("mono"),
            cfg: Value::Null,
            paused: false,
            blocked: None,
            target: Value::Null,
            has_path: s["statePath"] == json!(true),
            file: init["file"].as_str().map(str::to_string),
            save_fail: false,
            calls: VecDeque::new(),
            logs: Vec::new(),
            at: format!("Folge {si} Anlage"),
        };
        let mut bi = BuiltinPs::new(&mut env);
        for (ti, t) in s["ticks"].as_array().expect("Takte").iter().enumerate() {
            env.at = format!("Folge {si} Takt {ti}");
            env.now = t["now"].as_f64().expect("now");
            env.mono = t["mono"].as_f64().expect("mono");
            env.cfg = t["cfg"].clone();
            env.paused = t["paused"] == json!(true);
            env.blocked = t["blocked"].as_str().map(str::to_string);
            env.target = t["target"].clone();
            env.save_fail = t["saveFail"] == json!(true);
            assert_eq!(env.file.as_deref(), t["file"].as_str(), "{}: Datei vorher", env.at);
            env.calls = t["calls"].as_array().expect("Aufrufe").iter().cloned().collect();
            env.logs.clear();
            bi.tick(&mut env).await;
            assert!(env.calls.is_empty(), "{}: nicht abgerufen {:?}", env.at, env.calls);
            assert_eq!(norm(Value::Array(env.logs.clone())), norm(t["logs"].clone()), "{}: Protokoll", env.at);
            assert_eq!(norm(bi.info().clone()), norm(t["after"].clone()), "{}: Zustand", env.at);
            assert_eq!(bi.has_entry(), t["hasPs"] == json!(true), "{}: Schlüssel angelegt", env.at);
            if !t["saveFail"].as_bool().unwrap_or(false) {
                assert_eq!(env.file.as_deref(), t["fileAfter"].as_str(), "{}: Datei danach", env.at);
            }
            env.file = t["fileAfter"].as_str().map(str::to_string);
            n += 1;
        }
    }
    assert_eq!(n, 150 * 25);
}

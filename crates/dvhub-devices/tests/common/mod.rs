//! Aufzeichnender Draht für die Wallbox-Treiber (Gegenstück zu `tools/wallbox-referenz.mjs`).
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use async_trait::async_trait;
use dvhub_devices::wallbox_io::{HttpCall, HttpReply, MbCaps, MbConn, WallboxIo};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub struct FakeIo {
    pub trace: Mutex<Vec<Value>>,
    /// Rumpf-Texte der HTTP-Anfragen in ihrer Reihenfolge (`null` ohne Rumpf) – Zahlen wie `JSON.stringify`.
    pub raw_bodies: Mutex<Vec<Value>>,
    pub http: Value,
    pub mb: Value,
    pub caps: Option<MbCaps>,
    pub read_only: AtomicBool,
    pub halted: AtomicBool,
    pub now: AtomicU64,
    /// Ab dem n-ten Aufruf (1-basiert) weist `permit_write` ab; 0 = nie.
    pub permit_fail_from: AtomicU64,
    permit_calls: AtomicU64,
    cursor: Mutex<HashMap<String, usize>>,
}

impl FakeIo {
    pub fn new(sc: &Value) -> Self {
        let caps = if sc.get("noModbus") == Some(&json!(true)) {
            None
        } else {
            let c = sc.get("caps").cloned().unwrap_or(json!({"single": true, "multiple": true, "coil": true}));
            Some(MbCaps { single: c["single"] == json!(true), multiple: c["multiple"] == json!(true), coil: c["coil"] == json!(true) })
        };
        Self {
            trace: Mutex::new(Vec::new()),
            raw_bodies: Mutex::new(Vec::new()),
            http: sc.get("http").cloned().unwrap_or(json!({})),
            mb: sc.get("mb").cloned().unwrap_or(json!({})),
            caps,
            read_only: AtomicBool::new(sc.get("readOnly") == Some(&json!(true))),
            halted: AtomicBool::new(false),
            permit_fail_from: AtomicU64::new(0),
            permit_calls: AtomicU64::new(0),
            now: AtomicU64::new(1_700_000_000_000),
            cursor: Mutex::new(HashMap::new()),
        }
    }
    pub fn push(&self, v: Value) {
        self.trace.lock().unwrap().push(v);
    }
    fn next(&self, key: &str, list: &Value) -> Option<Value> {
        let list = list.as_array()?;
        let mut c = self.cursor.lock().unwrap();
        let i = c.entry(key.to_string()).or_insert(0);
        let r = list.get((*i).min(list.len().saturating_sub(1))).cloned();
        *i += 1;
        r
    }
    fn conn(c: &MbConn) -> serde_json::Map<String, Value> {
        let mut m = serde_json::Map::new();
        m.insert("host".into(), json!(c.host));
        m.insert("port".into(), json!(c.port));
        m.insert("unitId".into(), json!(c.unit_id));
        m.insert("timeoutMs".into(), json!(c.timeout_ms));
        m
    }
    fn write_outcome(&self, address: u16) -> Result<(), String> {
        let key = format!("w:{address}");
        let Some(list) = self.mb.get(&key).and_then(Value::as_array) else { return Ok(()) };
        let mut c = self.cursor.lock().unwrap();
        let i = c.entry(key).or_insert(0);
        let r = list.get(*i).cloned();
        *i += 1;
        match r.and_then(|r| r.get("throw").cloned()) {
            Some(Value::String(e)) => Err(e),
            _ => Ok(()),
        }
    }
    fn mb_event(&self, op: &str, c: &MbConn, extra: Vec<(&str, Value)>) {
        let mut m = serde_json::Map::new();
        m.insert("t".into(), json!("mb"));
        m.insert("op".into(), json!(op));
        m.extend(Self::conn(c));
        for (k, v) in extra {
            m.insert(k.into(), v);
        }
        self.push(Value::Object(m));
    }
}

fn num(x: f64) -> Value {
    dvhub_config::js::num(x)
}

#[async_trait]
impl WallboxIo for FakeIo {
    async fn permit_write(&self, _device: &str, _detail: &str) -> Result<(), String> {
        let n = self.permit_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let from = self.permit_fail_from.load(Ordering::SeqCst);
        if from != 0 && n >= from { Err("Not-Halt".into()) } else { Ok(()) }
    }
    fn read_only(&self) -> bool {
        self.read_only.load(Ordering::SeqCst)
    }
    fn halted(&self) -> bool {
        self.halted.load(Ordering::SeqCst)
    }
    fn now_ms(&self) -> f64 {
        self.now.load(Ordering::SeqCst) as f64
    }
    async fn http(&self, call: HttpCall) -> Result<HttpReply, String> {
        let rest = call.url.split_once("://").map(|(_, r)| r).unwrap_or("");
        let path = rest.find('/').map_or("/".to_string(), |i| rest[i..].to_string());
        let body = call.body.as_ref().map(|b| serde_json::from_str::<Value>(b).unwrap_or(Value::String(b.clone()))).unwrap_or(Value::Null);
        let auth = call.headers.iter().find(|(k, _)| k == "authorization").map(|(_, v)| json!(v)).unwrap_or(Value::Null);
        self.raw_bodies.lock().unwrap().push(json!(call.body.clone().filter(|b| !b.is_empty())));
        self.push(json!({"t": "http", "method": call.method, "path": path, "body": body, "auth": auth}));
        let key = format!("{} {}", call.method, path);
        let Some(list) = self.http.get(&key).cloned() else {
            return Ok(HttpReply { status: 404, body: "{}".into() });
        };
        let r = self.next(&key, &list).unwrap();
        if r.get("destroy").is_some() {
            return Err("socket hang up".into());
        }
        let body = match r.get("json") {
            Some(j) => serde_json::to_string(j).unwrap(),
            None => r.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
        };
        Ok(HttpReply { status: r["status"].as_u64().unwrap() as u16, body })
    }
    fn modbus(&self) -> Option<MbCaps> {
        self.caps
    }
    async fn mb_read(&self, c: &MbConn, fc: u8, address: u16, quantity: u16) -> Result<Vec<f64>, String> {
        self.mb_event("read", c, vec![("fc", json!(fc)), ("address", json!(address)), ("quantity", json!(quantity))]);
        match self.mb.get(format!("{fc}:{address}:{quantity}")) {
            None => Err("keine Antwort".into()),
            Some(Value::Object(o)) => Err(o.get("throw").and_then(Value::as_str).unwrap_or("?").to_string()),
            Some(Value::Array(a)) => Ok(a.iter().map(|x| x.as_f64().unwrap()).collect()),
            Some(_) => Err("?".into()),
        }
    }
    async fn mb_write_single(&self, c: &MbConn, address: u16, value: f64) -> Result<(), String> {
        self.mb_event("single", c, vec![("address", json!(address)), ("value", num(value))]);
        self.write_outcome(address)
    }
    async fn mb_write_multiple(&self, c: &MbConn, address: u16, values: &[f64]) -> Result<(), String> {
        self.mb_event("multiple", c, vec![("address", json!(address)), ("values", Value::Array(values.iter().map(|v| num(*v)).collect()))]);
        self.write_outcome(address)
    }
    async fn mb_write_coil(&self, c: &MbConn, address: u16, on: bool) -> Result<(), String> {
        self.mb_event("coil", c, vec![("address", json!(address)), ("value", json!(on))]);
        self.write_outcome(address)
    }
}

/// Zahlen wie JS vergleichen (1.0 == 1).
pub fn norm(v: &Value) -> Value {
    let mut v = v.clone();
    dvhub_config::js::normalize_numbers(&mut v);
    v
}

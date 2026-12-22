//! Familien-Routen gegen den ECHTEN Node-Handler @84694cce (`testdata/mobile/familie-routen.json`, erzeugt von
//! `tools/p17/vektoren-familie-routen.mjs`): Status, Antwort, gespeicherte Konfig, Protokoll und Dienst-Aufrufe je
//! Anfrage. Die Pro-Sperre prüft die Kette (`dvhub`), hier nur die Routen-Merkmale gegen `schema/routes.json`.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::ports::{ConfigWriter, MqttHandler, MqttHubPort, PortError, PortResult, TelemetryQuery};
use dvhub_core::{Ctx, FakeClock, Paths, Severity};
use dvhub_mobile::app_services::{AppServices, set_app_services};
use http::Method;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<Value>>>;

fn vectors() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/mobile/familie-routen.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("Prüfwerte")).expect("JSON")
}

struct Writer {
    saved: Mutex<Vec<Value>>,
    fail: bool,
    restart: bool,
}
#[async_trait]
impl ConfigWriter for Writer {
    async fn save_and_apply(&self, ctx: &Ctx, next: Value) -> Result<Value, String> {
        if self.fail {
            return Err("disk full".into());
        }
        self.saved.lock().unwrap().push(next.clone());
        let mut l = dvhub_core::empty_config("/x/config.json");
        l.raw_config = next.clone();
        l.effective_config = next;
        ctx.config.publish(l);
        Ok(json!({ "ok": true, "restartRequired": self.restart }))
    }
}

struct Store {
    calls: Calls,
    rows: Value,
    fail: bool,
}
#[async_trait]
impl TelemetryQuery for Store {
    async fn query_series(&self, k: &[String], s: &str, e: &str, m: Option<i64>, _b: Option<i64>) -> PortResult<Vec<Value>> {
        self.calls.lock().unwrap().push(json!(["query", { "seriesKeys": k, "start": s, "end": e, "maxResolution": m }]));
        if self.fail {
            return Err(PortError::Other("db down".into()));
        }
        Ok(self.rows.as_array().cloned().unwrap_or_default())
    }
    fn available(&self) -> bool {
        true
    }
}

struct Hub {
    calls: Calls,
    fail: bool,
}
#[async_trait]
impl MqttHubPort for Hub {
    async fn action(&self, a: &str) -> Value {
        assert_eq!(a, "restart");
        self.calls.lock().unwrap().push(json!(["hubRestart"]));
        if self.fail { json!({ "ok": false, "error": "no broker" }) } else { json!({ "ok": true }) }
    }
    fn subscribe(&self, pattern: &str, _h: MqttHandler) -> u64 {
        if pattern.ends_with("/cmd/#") {
            self.calls.lock().unwrap().push(json!(["resubscribe"]));
        }
        1
    }
}

/// Fremde Dienste wie die Node-Attrappen im Vektor-Werkzeug.
struct Fake {
    o: Value,
    calls: Calls,
}
impl Fake {
    fn on(&self, k: &str) -> bool {
        self.o.get(k) == Some(&json!(true))
    }
}
#[async_trait]
impl AppServices for Fake {
    fn ev_bridge(&self) -> bool {
        self.on("bridge")
    }
    fn ev_override(&self) -> Option<Value> {
        self.o.get("override").filter(|_| self.on("bridge")).map(|k| json!({ "kind": k }))
    }
    async fn ev_set_stop(&self) -> Value {
        self.calls.lock().unwrap().push(json!(["setOverride", { "kind": "stop" }]));
        if self.on("stopFails") {
            json!({ "ok": false, "error": "emergency_stop_active" })
        } else if self.on("stopSoft") {
            json!({ "ok": true, "error": "wallbox_unreachable", "override": { "kind": "stop" } })
        } else {
            json!({ "ok": true, "override": { "kind": "stop" }, "result": { "ok": true } })
        }
    }
    async fn ev_clear_override(&self) -> Value {
        self.calls.lock().unwrap().push(json!(["clearOverride"]));
        if self.on("clearFails") { json!({ "ok": false, "error": "emergency_stop_active" }) } else { json!({ "ok": true }) }
    }
    async fn wallbox_set_mode(&self, mode: &str, lp: Value) -> Option<Value> {
        if !self.on("main") {
            return None;
        }
        self.calls.lock().unwrap().push(json!(["mode", mode, if lp.is_null() { json!("NaN") } else { lp }]));
        Some(match self.o.get("modeError") {
            Some(e) => json!({ "ok": false, "error": e }),
            None => json!({ "ok": true, "mode": mode }),
        })
    }
    fn devices(&self) -> Option<Vec<Value>> {
        self.on("devices").then(Vec::new)
    }
    async fn device_output(&self, id: &str, on: bool) -> Option<Value> {
        if !self.on("devices") {
            return None;
        }
        self.calls.lock().unwrap().push(json!(["device", id, on]));
        Some(if id == "sh1" {
            json!({ "ok": true, "output": on })
        } else if self.on("deviceEstop") {
            json!({ "ok": false, "error": "emergency_stop_active" })
        } else {
            json!({ "ok": false, "error": "unknown_device" })
        })
    }
}

#[tokio::test]
async fn familien_routen_wie_node_handler() {
    let v = vectors();
    let now = v["now"].as_i64().unwrap();
    let mut fails = Vec::new();
    for c in v["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let o = &c["opts"];
        let on = |k: &str| o.get(k) == Some(&json!(true));
        let mut cfg = dvhub_core::empty_config("/x/config.json");
        cfg.raw_config = c["raw"].clone();
        cfg.effective_config = c["raw"].clone();
        let ctx = Ctx::for_tests(cfg, Arc::new(FakeClock::new(now)), Paths::for_tests("/x/p17-routen"));
        let calls: Calls = Arc::default();
        let writer = Arc::new(Writer { saved: Mutex::default(), fail: on("saveFails"), restart: on("restartRequired") });
        ctx.ports.config_writer.install(writer.clone());
        if on("store") {
            ctx.ports.telemetry_query.install(Arc::new(Store { calls: calls.clone(), rows: o["rows"].clone(), fail: on("storeFails") }));
        }
        if on("hub") {
            ctx.ports.mqtt_hub.install(Arc::new(Hub { calls: calls.clone(), fail: on("hubFails") }));
        }
        set_app_services(Some(Arc::new(Fake { o: o.clone(), calls: calls.clone() })));
        dvhub_mobile::mqtt_output::stop();

        let t = RouteTable::new(dvhub_mobile::routes(&ctx)).expect("Tabelle");
        let m: Method = c["method"].as_str().unwrap().parse().unwrap();
        let path = c["path"].as_str().unwrap();
        let (def, _) = t.find(&m, path.split('?').next().unwrap()).expect("Route");
        let body = match &c["body"] {
            Value::Null => String::new(),
            Value::String(s) => s.clone(),
            b => b.to_string(),
        };
        let mut req = http::Request::builder().method(m).uri(path).body(Body::from(body)).unwrap();
        req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:5000".parse().unwrap()));
        let r = def.handler.call(req, ctx.clone()).await;
        let status = r.status().as_u16();
        let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        let resp: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);

        let mut logs: Vec<Value> = Vec::new();
        for e in ctx.events.recent(100).into_iter().filter(|e| !e.event.starts_with("mqtt_command_subscriber")) {
            let x = if e.actor.is_some() {
                json!("actor")
            } else if e.severity == Severity::Warn && e.event == "mqtt_config_apply_error" {
                json!("warn")
            } else {
                Value::Null
            };
            logs.push(json!({ "ev": e.event, "d": e.details, "x": x }));
        }
        // Node startet den Publisher-Takt neu; Rust nur, wenn er läuft (hier nicht) – Aufruf nicht beobachtbar.
        let exp_calls: Vec<Value> = c["calls"].as_array().unwrap().iter().filter(|x| x[0] != json!("publisherRestart")).cloned().collect();
        let got = json!({ "status": status, "response": resp, "saved": *writer.saved.lock().unwrap(), "logs": logs, "calls": *calls.lock().unwrap() });
        let exp = json!({ "status": c["status"], "response": c["response"], "saved": c["saved"], "logs": c["logs"], "calls": exp_calls });
        if got != exp {
            fails.push(format!("{name}:\n  rust {got}\n  node {exp}"));
        }
    }
    set_app_services(None);
    assert!(fails.is_empty(), "{} Abweichungen:\n{}", fails.len(), fails.join("\n"));
}

#[test]
fn routen_merkmale_wie_schema() {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/routes.json");
    let s: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    let want: Vec<Value> = s["routes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["package"] == json!("P17") && r["path"].as_str().is_some_and(|p| p.contains("family")))
        .map(|r| json!([r["method"], r["path"], r["auth"], r["lanGroup"], r["pro"]]))
        .collect();
    let mut got: Vec<Value> = dvhub_mobile::family_routes::family_routes()
        .iter()
        .map(|d| {
            let m = &d.meta;
            let p: &str = match &m.path {
                dvhub_core::http::PathMatch::Exact(p) => p,
                _ => "",
            };
            json!([m.method.as_str(), p, format!("{:?}", m.auth), m.lan_group, m.pro])
        })
        .collect();
    let key = |v: &Value| format!("{}{}", v[1], v[0]);
    got.sort_by_key(key);
    let mut want = want;
    want.sort_by_key(key);
    assert_eq!(got, want);
}

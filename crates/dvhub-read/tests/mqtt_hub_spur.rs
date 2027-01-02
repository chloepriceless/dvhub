//! Ablauf-Spur des MQTT-Hubs gegen Node (`tools/node-vectors/mqtt-hub.mjs`: services/mqtt/index.js + topic-observer.js
//! @84694cce mit echtem aedes auf 127.0.0.1). Gleiche Schritte gegen [`MqttHub`] mit dem eingebetteten
//! [`MiniBroker`](dvhub_read::mqtt_broker::MiniBroker) auf eigenem Port (30542/30543; Node nahm 30540/30541):
//! Status je Schritt (Zeitstempel → gesetzt/leer, Port → `<PORT>`), Zustellung an die Handler samt Retain-Flag,
//! gehaltene Nachrichten bei neuem Abo und nach Wiederverbinden, Abmelden, Trennen/Verbinden/Neustart mit
//! Rückgabewerten, Beobachter-Liste, Ring-Log, pushLog (mit Entprellung), Beobachter-Ereignisse.
//!
//! Abweichung A-P05-25: Node/aedes 1.2.0 verwirft eine gehaltene QoS-0-Nachricht live, wenn eine spätere sie überholt;
//! die Spur trennt sie darum zeitlich (beide Seiten gleich), der Fall selbst steht in `mqtt_broker.rs`.

use dvhub_read::mqtt_hub::{CfgFn, Handler, LogFn, MqttHub, NowFn};
use dvhub_read::topic_observer::TopicObserver;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TS: [&str; 4] = ["startedAt", "connectedAt", "disconnectedAt", "lastErrorAt"];

fn portless(v: &Value, port: u16) -> Value {
    match v {
        Value::Number(n) if n.as_f64() == Some(f64::from(port)) => json!("<PORT>"),
        Value::String(s) => json!(s.replace(&port.to_string(), "<PORT>")),
        Value::Array(a) => Value::Array(a.iter().map(|x| portless(x, port)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), portless(x, port))).collect()),
        x => x.clone(),
    }
}

fn norm_status(mut s: Value, port: u16) -> Value {
    for k in TS {
        if !s[k].is_null() {
            s[k] = json!("gesetzt");
        }
    }
    portless(&s, port)
}

fn norm_msg(m: &str, port: u16) -> String {
    let m = m.replace(&port.to_string(), "<PORT>");
    match (m.find("close() done in "), m.find("ms")) {
        (Some(a), Some(_)) => {
            let rest = &m[a + 16..];
            let end = rest.find("ms").expect("ms");
            format!("{}close() done in <MS>ms{}", &m[..a], &rest[end + 2..])
        }
        _ => m,
    }
}

/// Obergrenze für Ereignisse, die kommen müssen: großzügig, ein überlasteter Rechner ist kein Fehler.
const GEDULD: Duration = Duration::from_secs(30);

/// Wartet auf das Ereignis. Bleibt es aus, geht es weiter: Dann zeigt der Spurvergleich, was fehlt.
async fn until(f: impl Fn() -> bool) -> bool {
    let end = Instant::now() + GEDULD;
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

type Got = Arc<Mutex<Vec<Value>>>;

struct Run {
    hub: MqttHub,
    obs: TopicObserver,
    port: u16,
    trace: Vec<Value>,
    got: Got,
    pushed: Arc<Mutex<Vec<Value>>>,
    obs_log: Arc<Mutex<Vec<Value>>>,
}

impl Run {
    fn new(cfg: Value, port: u16) -> Self {
        let get_cfg: CfgFn = Arc::new(move || cfg.clone());
        let pushed: Arc<Mutex<Vec<Value>>> = Arc::default();
        let p2 = pushed.clone();
        let push_log: LogFn = Arc::new(move |e, _d, l| p2.lock().expect("l").push(json!({"event": norm_msg(e, port), "level": l})));
        let now: NowFn = Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("t").as_millis() as i64);
        let hub = MqttHub::new(get_cfg, push_log, now);
        let fake = Arc::new(AtomicI64::new(1000));
        let obs_now: NowFn = Arc::new(move || fake.fetch_add(1, Ordering::SeqCst) + 1);
        let obs_log: Arc<Mutex<Vec<Value>>> = Arc::default();
        let o2 = obs_log.clone();
        let obs_push: LogFn = Arc::new(move |e, _d, _l| o2.lock().expect("l").push(json!(e)));
        let obs = TopicObserver::new(hub.clone(), obs_push, obs_now, None);
        Self { hub, obs, port, trace: Vec::new(), got: Arc::default(), pushed, obs_log }
    }

    fn status(&self) -> Value {
        norm_status(self.hub.status(), self.port)
    }

    fn rec(&mut self, step: &str, mut v: Value) {
        v["step"] = json!(step);
        self.trace.push(v);
    }

    fn handler(&self, name: &'static str) -> Handler {
        let g = self.got.clone();
        Arc::new(move |t: &str, p: &[u8], retain: bool| {
            g.lock().expect("l").push(json!({"h": name, "topic": t, "payload": String::from_utf8_lossy(p), "retain": retain}));
        })
    }

    fn take_got(&self) -> Value {
        Value::Array(std::mem::take(&mut *self.got.lock().expect("l")))
    }

    fn got_len(&self) -> usize {
        self.got.lock().expect("l").len()
    }

    /// So oft hat der Beobachter das Topic gesehen.
    fn gesehen(&self, topic: &str) -> u64 {
        self.obs.topics().iter().find(|t| t["topic"] == topic).and_then(|t| t["count"].as_u64()).unwrap_or(0)
    }

    async fn finish(mut self, id: &str, cfg: Value) -> Value {
        self.hub.close().await;
        self.obs.close();
        let s = self.status();
        self.rec("ende", json!({"status": s}));
        let log: Vec<Value> = self
            .hub
            .log(Some(&json!(200)))
            .as_array()
            .expect("log")
            .iter()
            .rev()
            .map(|e| json!({"level": e["level"], "msg": norm_msg(e["msg"].as_str().expect("msg"), self.port)}))
            .collect();
        let pushed = self.pushed.lock().expect("l").clone();
        let obs_log = self.obs_log.lock().expect("l").clone();
        json!({"id": id, "cfg": portless(&cfg, self.port), "trace": self.trace, "log": log, "pushed": pushed, "obsLog": obs_log})
    }
}

fn topics_without_last_at(v: Vec<Value>) -> Value {
    Value::Array(
        v.into_iter()
            .map(|mut t| {
                t.as_object_mut().expect("o").remove("lastAt");
                t
            })
            .collect(),
    )
}

async fn eingebettet(port: u16) -> Value {
    let cfg = json!({"mqtt": {"enabled": true, "embeddedBroker": {"port": port}, "reconnectPeriodMs": 400}});
    let mut r = Run::new(cfg.clone(), port);
    let s = r.status();
    let c = r.hub.connected();
    r.rec("vor-start", json!({"status": s, "connected": c}));
    r.hub.start().await;
    until(|| r.hub.connected()).await;
    let s = r.status();
    r.rec("verbunden", json!({"status": s}));
    r.obs.start();
    let t = r.obs.topics();
    let o = r.obs.observing();
    r.rec("beobachter-leer", json!({"topics": t, "observing": o}));
    sleep(150).await;
    let ha = r.handler("a");
    let ida = r.hub.subscribe("a/+/c", ha);
    r.hub.subscribe("r/#", r.handler("r"));
    sleep(150).await;
    r.hub.publish("r/1", b"gehalten".to_vec(), 0, true);
    sleep(150).await;
    r.hub.publish("a/b/c", br#"{"x":1}"#.to_vec(), 0, false);
    r.hub.publish("a/b/d", b"nein".to_vec(), 0, false);
    r.hub.publish("q/1", b"eins".to_vec(), 1, false);
    // Zuletzt gesendet ist q/1; danach der Nachlauf, in dem nichts Weiteres kommen darf.
    until(|| r.got_len() >= 2 && r.gesehen("q/1") >= 1).await;
    sleep(300).await;
    let (g, s) = (r.take_got(), r.status());
    r.rec("zustellung", json!({"got": g, "status": s}));
    r.hub.subscribe("r/+", r.handler("r+"));
    until(|| r.got_len() >= 2 && r.gesehen("r/1") >= 2).await;
    sleep(300).await;
    let g = r.take_got();
    r.rec("gehalten-nachgeliefert", json!({"got": g}));
    r.hub.unsubscribe("a/+/c", ida);
    sleep(150).await;
    r.hub.publish("a/b/c", b"weg".to_vec(), 0, false);
    r.hub.publish("r/2", b"zwei".to_vec(), 0, false);
    until(|| r.got_len() >= 2 && r.gesehen("r/2") >= 1 && r.gesehen("a/b/c") >= 2).await;
    sleep(300).await;
    let (g, s) = (r.take_got(), r.status());
    r.rec("nach-abmelden", json!({"got": g, "status": s}));
    let (t, o) = (topics_without_last_at(r.obs.topics()), r.obs.observing());
    r.rec("beobachter", json!({"topics": t, "observing": o}));
    let res = r.hub.disconnect().await;
    let (s, c) = (r.status(), r.hub.connected());
    r.rec("trennen", json!({"result": res, "status": s, "connected": c}));
    let res = r.hub.disconnect().await;
    r.rec("trennen-doppelt", json!({"result": res}));
    r.hub.publish("r/3", b"verworfen".to_vec(), 0, false);
    let res = r.hub.connect().await;
    r.rec("verbinden", json!({"result": res}));
    until(|| r.hub.connected()).await;
    let s = r.status();
    r.rec("wieder-verbunden", json!({"status": s}));
    let res = r.hub.connect().await;
    r.rec("verbinden-doppelt", json!({"result": res}));
    // Die nachgelieferten gehaltenen Nachrichten nach dem Wiederverbinden (je Abo an jeden passenden Handler).
    until(|| r.got_len() >= 6).await;
    sleep(300).await;
    let res = r.hub.restart().await;
    r.rec("neustart", json!({"result": res}));
    until(|| r.hub.connected()).await;
    // Der neu gestartete Broker hält nichts mehr: Es darf nichts dazukommen.
    sleep(300).await;
    let (s, g) = (r.status(), r.take_got());
    r.rec("nach-neustart", json!({"status": s, "got": g}));
    let len = |v: Value| v.as_array().map_or(0, Vec::len);
    let lg = json!({"l0": len(r.hub.log(Some(&json!(0)))), "l1": len(r.hub.log(Some(&json!(1)))),
        "lx": len(r.hub.log(Some(&json!("x")))), "l999": len(r.hub.log(Some(&json!(999))))});
    r.rec("log-grenzen", lg);
    r.finish("eingebettet", cfg).await
}

async fn aus(port: u16) -> Value {
    let cfg = json!({"mqtt": {"enabled": false, "embeddedBroker": {"port": port}}});
    let mut r = Run::new(cfg.clone(), port);
    r.hub.start().await;
    let s = r.status();
    r.rec("gestartet", json!({"status": s}));
    let res = r.hub.connect().await;
    let s = r.status();
    r.rec("verbinden", json!({"result": res, "status": s}));
    let res = r.hub.disconnect().await;
    let s = r.status();
    r.rec("trennen", json!({"result": res, "status": s}));
    r.finish("aus", cfg).await
}

async fn ohne_abschnitt(port: u16) -> Value {
    let mut r = Run::new(json!({}), port);
    r.hub.start().await;
    let s = r.status();
    r.rec("gestartet", json!({"status": s}));
    r.finish("ohne-abschnitt", json!({})).await
}

async fn port_belegt(port: u16) -> Value {
    let busy = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.expect("bind");
    let acc = tokio::spawn(async move {
        while let Ok((mut s, _)) = busy.accept().await {
            // Mit RST schließen wie Nodes `s.destroy()` (Node meldet `read ECONNRESET`) – erst nach dem CONNECT des
            // Clients: unter Last kam das RST sonst an, bevor der nicht blockierende Verbindungsaufbau beim Client
            // abgeschlossen war (SO_ERROR → `connect ECONNRESET h:p`, bei libuv/Node in derselben Lage genauso).
            // Im Node-Lauf ist der Client beim `destroy()` schon verbunden; so ist es hier immer.
            tokio::spawn(async move {
                let mut b = [0u8; 1];
                let _ = tokio::time::timeout(Duration::from_secs(2), tokio::io::AsyncReadExt::read(&mut s, &mut b)).await;
                #[allow(deprecated)]
                let _ = s.set_linger(Some(Duration::ZERO));
                drop(s);
            });
        }
    });
    let cfg =
        json!({"mqtt": {"enabled": true, "embeddedBroker": {"port": port}, "reconnectPeriodMs": 60000, "clientId": "  dvhub-test  "}});
    let mut r = Run::new(cfg.clone(), port);
    r.hub.start().await;
    // Bis der gescheiterte Versuch gemeldet ist; Nachlauf, in dem kein zweiter kommt (reconnectPeriod 60 s).
    until(|| !r.status()["lastError"].is_null()).await;
    sleep(300).await;
    let s = r.status();
    let keys = ["embedded", "embeddedListening", "embeddedPort", "clientId", "brokerUrl", "connected", "reconnectPeriodMs"];
    let pick: serde_json::Map<String, Value> = keys.iter().map(|k| (k.to_string(), s[*k].clone())).collect();
    r.rec("gestartet", json!({"status": pick}));
    let out = r.finish("port-belegt", cfg).await;
    acc.abort();
    out
}

fn diff(path: &str, want: &Value, got: &Value, out: &mut Vec<String>) {
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => {
            for k in a.keys().chain(b.keys().filter(|k| !a.contains_key(*k))) {
                diff(&format!("{path}.{k}"), a.get(k).unwrap_or(&Value::Null), b.get(k).unwrap_or(&Value::Null), out);
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                diff(&format!("{path}[{i}]"), x, y, out);
            }
        }
        (a, b) if a == b => {}
        (Value::Number(a), Value::Number(b)) if a.as_f64() == b.as_f64() => {}
        (a, b) => out.push(format!("{path}\n    Node {a}\n    Rust {b}")),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_spur_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/mqtt_hub.json")).expect("json");
    assert!(d["refCommit"].as_str().expect("ref").starts_with("84694cce"));
    let rust = vec![eingebettet(30542).await, aus(30542).await, ohne_abschnitt(30542).await, port_belegt(30543).await];
    let node = d["scenarios"].as_array().expect("sc");
    assert_eq!(node.len(), rust.len());
    let mut bad = Vec::new();
    for (n, r) in node.iter().zip(&rust) {
        let id = n["id"].as_str().expect("id");
        let mut out = Vec::new();
        diff(id, n, r, &mut out);
        bad.extend(out);
    }
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
    // Port belegt: übersprungener Broker wird gemeldet (warn) und der Client verbindet sich nicht.
    let pb = &rust[3];
    assert_eq!(pb["log"][0]["level"], "warn", "{}", pb["log"]);
    assert!(pb["log"][0]["msg"].as_str().expect("m").starts_with("Embedded broker port <PORT> in use, skipping: "), "{}", pb["log"]);
    assert_eq!(pb["trace"][0]["status"]["connected"], false);
}

/// Eine verbundene, stille Sitzung bleibt verbunden: `connectTimeoutMs` gilt nur dem Aufbau (Befund 29792f6e2 P1).
#[tokio::test]
async fn stille_sitzung_bleibt_ueber_die_verbindungsfrist_hinaus_verbunden() {
    let port = 30544;
    let cfg = json!({"mqtt": {"enabled": true, "embeddedBroker": {"port": port}, "reconnectPeriodMs": 400, "connectTimeoutMs": 300}});
    let r = Run::new(cfg, port);
    r.hub.start().await;
    assert!(until(|| r.hub.connected()).await, "verbunden");
    sleep(1500).await;
    assert!(r.hub.connected(), "nach 5 Fristen ohne Verkehr noch verbunden");
}

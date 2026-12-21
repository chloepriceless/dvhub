//! Verdrahtung der MQTT-Dienste: Standard-Broker des Transports wie `server.js` (Ausdruck Z. 489–496 @84694cce,
//! Erwartungen mit Node aus dem wörtlich kopierten Ausdruck erzeugt), Transport-Lebenslauf am eingebetteten Broker
//! (gleiche Config → derselbe Transport, geänderte → neu, kein MQTT → keiner), HTTP-Push, Hub-Dienst Start/Stopp.

use dvhub_core::{Ctx, Service};
use dvhub_read::mqtt_broker::MiniBroker;
use dvhub_read::transport::{MqttHubService, MqttShared, default_broker};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

fn ctx(cfg: Value) -> Ctx {
    let mut c = dvhub_core::empty_config("/nicht/da/config.json");
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(1_765_000_000_000)), dvhub_core::paths::Paths::for_tests("/tmp/p05-mqtt-dienste"))
}

#[test]
fn standard_broker_wie_server_js() {
    // (cfg, defaultBroker, defaultBrokerAuth) – Node 22 über den Ausdruck aus server.js.
    let faelle: [(Value, Option<&str>, Option<Value>); 13] = [
        (json!({}), None, None),
        (json!({"mqtt": {}}), None, None),
        (json!({"mqtt": {"enabled": true}}), Some("mqtt://127.0.0.1:1883"), None),
        (json!({"mqtt": {"enabled": true, "embeddedBroker": {"port": 30555}}}), Some("mqtt://127.0.0.1:30555"), None),
        (json!({"mqtt": {"enabled": true, "embeddedBroker": {"enabled": false, "port": 30555}}}), None, None),
        (json!({"mqtt": {"enabled": false, "embeddedBroker": {"port": 1}}}), None, None),
        (json!({"mqtt": {"enabled": 1, "embeddedBroker": {"port": "1884"}}}), Some("mqtt://127.0.0.1:1884"), None),
        (json!({"mqtt": {"enabled": true, "embeddedBroker": {"port": 0}}}), Some("mqtt://127.0.0.1:1883"), None),
        (json!({"mqtt": {"enabled": true, "embeddedBroker": {"port": [1, 2]}}}), Some("mqtt://127.0.0.1:1,2"), None),
        (json!({"mqtt": {"enabled": "ja", "embeddedBroker": {"enabled": null, "port": 1885.5}}}), Some("mqtt://127.0.0.1:1885.5"), None),
        (
            json!({"mqtt": {"brokerUrl": "mqtt://user:pass@h:1", "username": "u", "password": "p", "rejectUnauthorized": false}}),
            Some("mqtt://user:pass@h:1"),
            Some(json!({"username": "u", "password": "p", "rejectUnauthorized": false})),
        ),
        (json!({"mqtt": {"brokerUrl": "mqtt://h", "enabled": true}}), Some("mqtt://h"), Some(json!({}))),
        (json!({"mqtt": {"brokerUrl": "", "enabled": true}}), Some("mqtt://127.0.0.1:1883"), None),
    ];
    for (cfg, broker, auth) in faelle {
        let (b, a) = default_broker(&cfg);
        assert_eq!(b.as_deref(), broker, "{cfg}");
        let a = a.map(|a| {
            let mut o = serde_json::Map::new();
            if let Some(u) = a.username {
                o.insert("username".into(), json!(u));
            }
            if let Some(p) = a.password {
                o.insert("password".into(), json!(p));
            }
            if let Some(r) = a.reject_unauthorized {
                o.insert("rejectUnauthorized".into(), json!(r));
            }
            Value::Object(o)
        });
        assert_eq!(a, auth, "{cfg}");
    }
}

async fn until(f: impl Fn() -> bool) -> bool {
    for _ in 0..150 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

fn count(ctx: &Ctx, event: &str) -> usize {
    ctx.events.recent(500).iter().filter(|e| e.event == event).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_lebenslauf_und_push() {
    let b = MiniBroker::start(0).await.expect("broker");
    let port = b.local_addr().port();
    let venus = |portal: &str| {
        json!({"victron": {"transport": "mqtt", "host": "127.0.0.1",
            "mqtt": {"broker": format!("mqtt://127.0.0.1:{port}"), "portalId": portal, "keepaliveIntervalMs": 30000}}})
    };
    let cfg = venus("p1");
    let ctx = ctx(cfg.clone());
    let shared = MqttShared::default();
    let clock = ctx.clock.clone();
    let time: dvhub_io::mqtt::TimeSource = Arc::new(move || (clock.now_ms(), clock.mono()));
    let t1 = shared.ensure_transport(&ctx, &cfg, time.clone()).expect("mqtt");
    assert!(until(|| t1.connected()).await, "verbindet sich mit dem Broker");
    assert!(until(|| count(&ctx, "mqtt_connected") == 1).await, "{:?}", ctx.events.recent(20));
    // Gleiche Einstellungen: derselbe Transport, keine zweite Verbindung.
    let t1b = shared.ensure_transport(&ctx, &cfg, time.clone()).expect("mqtt");
    assert!(t1b.connected());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(count(&ctx, "mqtt_connected"), 1);
    assert_eq!(b.client_count(), 1);
    // Geänderte Einstellungen: alter zu, neuer verbunden.
    let cfg2 = venus("p2");
    let t2 = shared.ensure_transport(&ctx, &cfg2, time.clone()).expect("mqtt");
    assert!(until(|| t2.connected() && !t1.connected()).await);
    assert_eq!(t2.config().portal_id, "p2");
    assert!(until(|| b.client_count() == 1).await, "alter Client getrennt");
    // Kein MQTT mehr: Transport weg.
    assert!(shared.ensure_transport(&ctx, &json!({"victron": {"transport": "modbus"}}), time.clone()).is_none());
    assert!(until(|| !t2.connected() && b.client_count() == 0).await);
    assert!(shared.transport().is_none());
    // DVhub-Schema ohne Broker: reiner HTTP-Push, ingest landet im Zwischenspeicher.
    let push = json!({"victron": {"transport": "mqtt", "mqtt": {"schema": "dvhub", "topicPrefix": "dvhub"}}});
    let shared = Arc::new(shared);
    let port = dvhub_read::transport::TransportPort(shared.clone());
    use dvhub_core::ports::MqttTransportPort;
    assert_eq!((port.input_status(), port.schema(), port.connected()), (Value::Null, None, false), "ohne Transport");
    assert!(matches!(port.publish("dvhub/control/x", b"1".to_vec(), 0).await, Err((true, _))));
    let t3 = shared.ensure_transport(&ctx, &push, time).expect("mqtt");
    assert!(t3.config().push_only(), "{:?}", t3.config());
    assert_eq!((port.schema().as_deref(), port.prefix().as_deref(), port.push_only()), (Some("dvhub"), Some("dvhub"), true));
    assert!(port.ingest("grid_l1", &json!(-400), None), "Push über den Port");
    assert_eq!(port.input_status()["grid_l1"]["value"], json!(-400.0));
    assert_eq!(port.input_status()["grid_l1"]["topic"], json!("dvhub/input/grid/l1_w"));
    assert_eq!(port.stale_max_age_ms(), Some(t3.config().stale_max_age_ms));
    // Nur-Push: Schreiben geht ins Leere wie Node (kein Broker) – solange der Prozess nicht im Lese-Modus ist.
    if !dvhub_io::guard::is_read_only() {
        assert_eq!(port.publish("dvhub/control/x", b"1".to_vec(), 0).await, Ok(()));
    }
    assert!(until(|| count(&ctx, "mqtt_push_only") == 1).await);
    assert!(shared.ingest("grid_total", &json!(-1234), None));
    assert!(!shared.ingest("gibtsnicht", &json!(1), None));
    let (w, m) = t3.now();
    let g = t3.with_cache(|c| c.read_grid(w, m)).flatten().expect("Netzwerte aus Push");
    assert_eq!(g.total, -1234.0);
    shared.close_transport();
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_dienst_startet_und_stoppt() {
    // Eigener Port (Bereich 30500–30599); Node lauscht wie hier nur auf 127.0.0.1.
    let port = 30547;
    let ctx = ctx(json!({"mqtt": {"enabled": true, "embeddedBroker": {"port": port}}}));
    let shared = Arc::new(MqttShared::default());
    let svc = Arc::new(MqttHubService::new(shared.clone()));
    assert_eq!(svc.name(), "mqttHub");
    assert_eq!(svc.phase(), dvhub_core::service::Phase::Transport);
    svc.clone().start(ctx.clone()).await.expect("start");
    let hub = shared.hub.lock().expect("l").clone().expect("hub");
    assert!(until(|| hub.connected()).await, "{}", hub.status());
    // Port für andere Pakete: derselbe Hub, Abo und Veröffentlichen laufen über den eingebetteten Broker.
    let p = ctx.ports.mqtt_hub.get();
    assert!(p.connected());
    assert_eq!(p.status(), hub.status());
    let got: Arc<std::sync::Mutex<Vec<(String, Vec<u8>, bool)>>> = Arc::default();
    let g2 = got.clone();
    let id = p.subscribe("p05/port/#", Arc::new(move |t, pl, r| g2.lock().expect("l").push((t.to_string(), pl.to_vec(), r))));
    assert!(id > 0);
    tokio::time::sleep(Duration::from_millis(200)).await;
    p.publish("p05/port/a", b"1".to_vec(), 0, false);
    assert!(until(|| got.lock().expect("l").len() == 1).await);
    assert_eq!(got.lock().expect("l")[0], ("p05/port/a".to_string(), b"1".to_vec(), false));
    p.unsubscribe("p05/port/#", id);
    assert_eq!(p.action("gibtsnicht").await["error"], "unknown_action");
    // Beobachter abonniert erst beim ersten Lesen der Liste (Node `getTopics`).
    assert!(until(|| count(&ctx, "mqtt_topic_observer_started") == 1).await);
    assert!(!p.observing());
    let _ = p.topics();
    assert!(p.observing() && p.observed_since().is_some());
    assert_eq!(hub.embedded_addr().map(|a| (a.ip().is_loopback(), a.port())), Some((true, port)));
    assert!(until(|| count(&ctx, "mqtt_topic_observer_started") == 1).await);
    assert!(ctx.events.recent(50).iter().any(|e| e.event == "[MQTT] Connected to mqtt://127.0.0.1:30547"));
    svc.stop().await;
    assert!(!hub.connected());
    assert_eq!(hub.status()["state"], "stopped");
    assert!(shared.hub.lock().expect("l").is_none());
    // Port wieder frei.
    let again = MiniBroker::start(port).await.expect("Port nach Stopp frei");
    again.shutdown().await;
}

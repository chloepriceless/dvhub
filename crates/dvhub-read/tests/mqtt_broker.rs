//! Eingebetteter Broker (aedes-Ersatz) und MQTT-Transport gegen ihn – nur 127.0.0.1, freier Port.

use dvhub_io::mqtt::{MessageOutcome, MqttTransport, TransportConfig, system_time_source};
use dvhub_read::mqtt_broker::{MiniBroker, topic_matches, valid_filter};
use rumqttc::{AsyncClient, Event, EventLoop, MqttOptions, Packet, QoS};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn client(id: &str, port: u16) -> (AsyncClient, EventLoop) {
    let mut o = MqttOptions::new(id, "127.0.0.1", port);
    o.set_keep_alive(Duration::from_secs(5));
    AsyncClient::new(o, 64)
}

type Seen = Arc<Mutex<Vec<(String, Vec<u8>, bool)>>>;

/// Ereignisschleife im Hintergrund; empfangene PUBLISH landen in `seen`.
fn drive(mut ev: EventLoop) -> (Seen, tokio::task::JoinHandle<()>) {
    let seen: Seen = Arc::default();
    let s2 = seen.clone();
    let h = tokio::spawn(async move {
        loop {
            match ev.poll().await {
                Ok(Event::Incoming(Packet::Publish(p))) => s2.lock().expect("seen").push((p.topic.clone(), p.payload.to_vec(), p.retain)),
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    });
    (seen, h)
}

async fn wait_for(seen: &Seen, pred: impl Fn(&[(String, Vec<u8>, bool)]) -> bool) -> bool {
    for _ in 0..100 {
        if pred(&seen.lock().expect("seen")) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[test]
fn filter_und_treffer_wie_mqtt_3_1_1() {
    assert!(topic_matches("sport/tennis/player1", "sport/tennis/player1/#"));
    assert!(topic_matches("sport", "sport/#"));
    assert!(topic_matches("a/b/c", "a/+/c"));
    assert!(!topic_matches("a/b/c", "a/+"));
    assert!(topic_matches("a/b", "#"));
    assert!(!topic_matches("$SYS/x", "#"));
    assert!(!topic_matches("$SYS/x", "+/x"));
    assert!(topic_matches("$SYS/x", "$SYS/#"));
    assert!(topic_matches("/a", "+/a"));
    assert!(!topic_matches("a", "a/b"));
    assert!(valid_filter("a/+/#"));
    assert!(!valid_filter("a/#/b"));
    assert!(!valid_filter("a/b#"));
    assert!(!valid_filter("a+/b"));
    assert!(!valid_filter(""));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn broker_lauscht_nur_auf_loopback_und_stellt_zu() {
    let b = MiniBroker::start(0).await.expect("start");
    assert!(b.local_addr().ip().is_loopback(), "nur 127.0.0.1");
    let port = b.local_addr().port();
    let (sub, ev) = client("sub", port);
    let (seen, h1) = drive(ev);
    sub.subscribe("a/#", QoS::AtLeastOnce).await.expect("sub");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let (pubc, ev2) = client("pub", port);
    let (_s2, h2) = drive(ev2);
    pubc.publish("a/b", QoS::AtLeastOnce, true, "42").await.expect("pub");
    pubc.publish("x/y", QoS::AtMostOnce, false, "nein").await.expect("pub");
    pubc.publish("a/q2", QoS::ExactlyOnce, false, "zwei").await.expect("pub");
    assert!(wait_for(&seen, |s| s.iter().any(|(t, p, r)| t == "a/b" && p == b"42" && !r)).await, "live ohne retain-Flag");
    assert!(wait_for(&seen, |s| s.iter().any(|(t, p, _)| t == "a/q2" && p == b"zwei")).await, "QoS 2");
    assert!(!seen.lock().expect("s").iter().any(|(t, _, _)| t == "x/y"), "fremdes Topic");
    // Später Abonnent bekommt den retained Wert mit retain-Flag.
    let (late, ev3) = client("late", port);
    let (seen3, h3) = drive(ev3);
    late.subscribe("a/+", QoS::AtMostOnce).await.expect("sub");
    assert!(wait_for(&seen3, |s| s.iter().any(|(t, p, r)| t == "a/b" && p == b"42" && *r)).await, "retained nachgeliefert");
    // Leere Nutzlast löscht den retained Wert.
    pubc.publish("a/b", QoS::AtMostOnce, true, "").await.expect("pub");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let (late2, ev4) = client("late2", port);
    let (seen4, h4) = drive(ev4);
    late2.subscribe("a/#", QoS::AtMostOnce).await.expect("sub");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(seen4.lock().expect("s").iter().all(|(t, _, r)| !(t == "a/b" && *r)), "retained gelöscht");
    // Abmelden: nichts mehr.
    sub.unsubscribe("a/#").await.expect("unsub");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let n = seen.lock().expect("s").len();
    pubc.publish("a/c", QoS::AtMostOnce, false, "1").await.expect("pub");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(seen.lock().expect("s").len(), n, "nach UNSUBSCRIBE nichts mehr");
    for h in [h1, h2, h3, h4] {
        h.abort();
    }
}

/// A-P05-25: aedes 1.2.0 verwirft eine gehaltene QoS-0-Nachricht live, wenn eine direkt folgende sie überholt
/// (storeRetained asynchron, `dedupe` nach brokerCounter; nachgestellt in `tools/node-vectors/mqtt-hub.mjs`).
/// Der eingebettete Broker stellt alle zu, in Sende-Reihenfolge; `shutdown` gibt den Port sofort wieder frei.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gehaltene_qos0_wird_live_zugestellt_und_port_sofort_frei() {
    let b = MiniBroker::start(0).await.expect("start");
    let port = b.local_addr().port();
    let (sub, ev) = client("sub", port);
    let (seen, h1) = drive(ev);
    sub.subscribe("r/#", QoS::AtLeastOnce).await.expect("sub");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let (pubc, ev2) = client("pub", port);
    let (_s2, h2) = drive(ev2);
    pubc.publish("r/0", QoS::AtMostOnce, false, "erst").await.expect("pub");
    pubc.publish("r/1", QoS::AtMostOnce, true, "v0").await.expect("pub");
    pubc.publish("r/5", QoS::AtMostOnce, true, "v5").await.expect("pub");
    pubc.publish("r/3", QoS::AtMostOnce, false, "w").await.expect("pub");
    assert!(wait_for(&seen, |s| s.len() >= 4).await, "{:?}", seen.lock().expect("s"));
    let topics: Vec<String> = seen.lock().expect("s").iter().map(|(t, _, _)| t.clone()).collect();
    assert_eq!(topics, ["r/0", "r/1", "r/5", "r/3"]);
    for h in [h1, h2] {
        h.abort();
    }
    b.shutdown().await;
    let again = MiniBroker::start(port).await.expect("Port nach shutdown sofort frei");
    again.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn testament_bei_abbruch_und_abloesung_gleicher_id() {
    let b = MiniBroker::start(0).await.expect("start");
    let port = b.local_addr().port();
    let (watch, ev) = client("watch", port);
    let (seen, h1) = drive(ev);
    watch.subscribe("lw/#", QoS::AtMostOnce).await.expect("sub");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut o = MqttOptions::new("dying", "127.0.0.1", port);
    o.set_last_will(rumqttc::LastWill::new("lw/dying", "weg", QoS::AtMostOnce, false));
    let (_c, ev2) = AsyncClient::new(o, 8);
    let (_s, h2) = drive(ev2);
    tokio::time::sleep(Duration::from_millis(200)).await;
    h2.abort(); // Verbindung bricht ohne DISCONNECT ab
    drop(_c);
    assert!(wait_for(&seen, |s| s.iter().any(|(t, p, _)| t == "lw/dying" && p == b"weg")).await, "Testament");
    // Gleiche ID: der zweite löst den ersten ab.
    let (_a, eva) = client("same", port);
    let (_sa, ha) = drive(eva);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let before = b.client_count();
    let (_b2, evb) = client("same", port);
    let (_sb, hb) = drive(evb);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(b.client_count() <= before, "Ablösung statt zweiter Sitzung");
    for h in [h1, ha, hb] {
        h.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_venus_am_eingebetteten_broker() {
    let b = MiniBroker::start(0).await.expect("start");
    let port = b.local_addr().port();
    let victron = json!({"host": "127.0.0.1", "transport": "mqtt", "mqtt": {"portalId": "c0619ab1", "broker": format!("mqtt://127.0.0.1:{port}"), "keepaliveIntervalMs": 200}});
    let cfg = TransportConfig::from_victron(&victron, None, None);
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let e2 = events.clone();
    let t = MqttTransport::with_read_wait(
        cfg,
        system_time_source(),
        Some(Arc::new(move |e, _d, _l| e2.lock().expect("ev").push(e.to_string()))),
        Duration::from_millis(300),
    );
    // Beobachter: Keepalive und Schreibvorgänge
    let (obs, ev) = client("obs", port);
    let (seen, h1) = drive(ev);
    obs.subscribe("R/#", QoS::AtMostOnce).await.expect("sub");
    obs.subscribe("W/#", QoS::AtMostOnce).await.expect("sub");
    tokio::time::sleep(Duration::from_millis(100)).await;
    t.init().await.expect("init");
    assert!(t.connected());
    assert_eq!(events.lock().expect("ev").as_slice(), ["mqtt_connected"]);
    assert!(
        wait_for(&seen, |s| s.iter().filter(|(t, _, _)| t == "R/c0619ab1/keepalive").count() >= 2).await,
        "Keepalive sofort und im Takt"
    );
    // Lieferant (GX-Ersatz)
    let (gx, ev2) = client("gx", port);
    let (_s2, h2) = drive(ev2);
    gx.publish("N/c0619ab1/system/0/Dc/Battery/Soc", QoS::AtMostOnce, true, r#"{"value":55.5}"#).await.expect("pub");
    gx.publish("N/c0619ab1/grid/31/Ac/L1/Voltage", QoS::AtMostOnce, false, r#"{"value":231.4}"#).await.expect("pub");
    gx.publish("N/c0619ab1/vebus/276/Alarms/HighTemperature", QoS::AtMostOnce, false, r#"{"value":1}"#).await.expect("pub");
    for _ in 0..100 {
        let (w, m) = t.now();
        if t.with_cache(|c| c.get_cached("soc", w, m)).flatten().is_some()
            && t.with_cache(|c| c.read_grid_voltage(w, m)).flatten().is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (v, _, mono) = t.read_point("soc").await.expect("soc");
    assert_eq!(v, Some(55.5));
    assert!(mono.is_some(), "monotone Empfangsmarke");
    let (w, m) = t.now();
    assert_eq!(t.with_cache(|c| c.read_grid_voltage(w, m)).flatten().and_then(|g| g.l1), Some(231.4));
    assert!(t.with_cache(|c| c.alarm_values(None, w, m)).flatten().is_some());
    // Fehlender Wert: R/-Nachforderung, dann Fehler wie Node.
    let e = t.read_point("minSocPct").await.expect_err("fehlt");
    assert_eq!(e.to_string(), "MQTT-Wert nicht verfügbar oder veraltet für: minSocPct");
    assert!(wait_for(&seen, |s| s.iter().any(|(t, _, _)| t == "R/c0619ab1/settings/0/Settings/CGwacs/BatteryLife/MinimumSocLimit")).await);
    assert_eq!(t.read_point("gibtsnicht").await.expect_err("x").to_string(), "Kein MQTT-Topic-Mapping für: gibtsnicht");
    // Retained-Replay nach erneutem Abo: verworfen (T-MQTT-RETAIN).
    assert_eq!(t.on_message("N/c0619ab1/system/0/Dc/Battery/Soc", br#"{"value":1}"#, true), MessageOutcome::Retained);
    // Schreiben über den Schreibgriff.
    let wr = t.writer();
    let topic = wr.write_topic("gridSetpointW").expect("topic");
    wr.publish(&topic, br#"{"value":-40}"#.to_vec(), wr.qos()).expect("publish");
    assert!(
        wait_for(&seen, |s| s
            .iter()
            .any(|(t, p, _)| t == "W/c0619ab1/settings/0/Settings/CGwacs/AcPowerSetPoint" && p == br#"{"value":-40}"#))
        .await
    );
    // Nur eine neue Rückmeldung darf den Schreibauftrag bestätigen.
    let (wall, mono) = t.now();
    assert!(t.read_point_since("gridSetpointW", wall, Some(mono)).await.is_err());
    gx.publish("N/c0619ab1/settings/0/Settings/CGwacs/AcPowerSetPoint", QoS::AtMostOnce, false, r#"{"value":-40}"#).await.expect("Antwort");
    let (fresh, _, received) = t.read_point_since("gridSetpointW", wall, Some(mono)).await.expect("Rücklesung");
    assert_eq!(fresh, Some(-40.0));
    assert!(received.is_some_and(|r| r >= mono));
    assert!(t.read_point_since("gridSetpointW", wall, Some(t.now().1 + 1.0)).await.is_err());
    // Broker weg → mqtt_disconnected; wieder da → mqtt_connected, Abos neu.
    b.close();
    drop(b);
    for _ in 0..100 {
        if events.lock().expect("ev").iter().any(|e| e == "mqtt_disconnected") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(events.lock().expect("ev").iter().any(|e| e == "mqtt_disconnected"), "{:?}", events.lock().expect("ev"));
    let b2 = MiniBroker::start(port).await.expect("neu");
    for _ in 0..200 {
        if events.lock().expect("ev").iter().filter(|e| *e == "mqtt_connected").count() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(events.lock().expect("ev").iter().filter(|e| *e == "mqtt_connected").count(), 2, "{:?}", events.lock().expect("ev"));
    let (gx2, ev3) = client("gx2", port);
    let (_s3, h3) = drive(ev3);
    tokio::time::sleep(Duration::from_millis(200)).await;
    gx2.publish("N/c0619ab1/system/0/Dc/Battery/Soc", QoS::AtMostOnce, false, "61").await.expect("pub");
    let mut ok = false;
    for _ in 0..100 {
        let (w, m) = t.now();
        if t.with_cache(|c| c.get_cached("soc", w, m)).flatten() == Some(61.0) {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ok, "nach Neuverbinden wieder abonniert");
    t.destroy();
    drop(b2);
    for h in [h1, h2, h3] {
        h.abort();
    }
}

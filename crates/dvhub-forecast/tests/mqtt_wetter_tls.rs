//! MQTT-Wetter (`mqtts://`) gegen einen lokalen TLS-Broker: Selbst-Zertifikat aus `testdata/fixtures/certs`
//! (Aufbau wie `crates/dvhub-read/tests/mqtt_tls_ws.rs`), dahinter der eingebettete `MiniBroker` (Node: aedes
//! hinter `tls.createServer`). Kein Datenbank- oder Hardware-Zugriff: die Ablage ist eine Gedächtnis-Attrappe,
//! alle Ports vom System.
//!
//! Fall 1 (`mqtts_verbindet_und_ingestet`): `MqttWeather` mit `mqtts://127.0.0.1:<port>` liefert
//! `mqtt_weather_connected` (`services/forecast/mqtt-weather.js`, `client.on('connect', …)` →
//! `pushLog('mqtt_weather_connected', …)`) und ingestete Werte (`weather4lox/cur_sr`). Das Test-Zertifikat ist
//! selbst-signiert, daher nur über den Test-Port `AcceptAnyCert` (keine Konfiguration schaltet die Prüfung ab, Fall 5);
//! ohne ihn gilt wie Node die Prüfvorgabe `true` (`mqtt-weather.js:342-346`:
//! die Option geht nie an `mqtt.connect` weiter).
//!
//! Fall 2 (`mqtts_broker_nicht_erreichbar_meldet_zweimal`): nicht erreichbarer TLS-Broker → der Fehler des
//! echten Wegs wie Node: `mqtt_weather_client_error` (`services/forecast/mqtt-weather.js`,
//! `client.on('error', (err) => pushLog('mqtt_weather_client_error', …))`; mqtt.js `handleTLSerrors` gibt
//! TLS-Fehler bei `rejectUnauthorized` zweimal aus → `Fail.twice`), nie `mqtt_weather_start_error` – der war
//! der Ist-Stand vor dem Tunnel-Anschluss (A-P13-12: `mqtts://` lief ins Fehlerprotokoll).
//!
//! Rot-Beleg: Vor dem Umbau lief `mqtts://` über das alte `parse_broker_url` (nur `mqtt:`/`tcp://`,
//! `mqtt_weather.rs:427-429` Ausgangsstand) allein in `mqtt_weather_start_error` – dieser Run muss gegen den
//! Ist-Baum (Tunnel-Anschluss) grün sein; der Prüfbefehl erzwingt so einen frischen Lauf des aktuellen Baums.
//!
//! Fall 3 (`mqtts_selbst_signiert_ohne_angabe_wird_abgelehnt`) und Fall 4
//! (`mqtts_top_level_reject_false_schaltet_nicht_ab`): Sicherheits-Nacharbeit 10.12. – `rejectUnauthorized` wird
//! nirgends gelesen (Fall 5: auch nicht in `forecast.weather.mqtt`). Ohne jede Angabe (Fall 3) und mit `mqtt.rejectUnauthorized: false` nur auf
//! Top-Level (Fall 4, vorher rot: der Hub-Wert schaltete die Prüfung ab) lehnt der Dienst das selbst-signierte
//! Zertifikat ab – wie Node, das die Option nie an `mqtt.connect` weiterleitet (`mqtt-weather.js:342-346`).
#![allow(clippy::unwrap_used)] // Testfälle (geteilter Test-Hilfscode in `support`, wie `vektoren_mqtt_wetter.rs`)
mod support;

use dvhub_forecast::env::{SharedState, initial_forecast_state};
use dvhub_forecast::mqtt_weather::{MqttWeather, WeatherSink};
use dvhub_read::mqtt_broker::MiniBroker;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::{TcpListener, TcpStream};

fn cert(name: &str) -> Vec<u8> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/fixtures/certs").join(name);
    std::fs::read(p).expect("zertifikat")
}

/// TLS-Abschluss mit dem Selbst-Zertifikat `ss` (gleicher Aufbau wie `crates/dvhub-read/tests/mqtt_tls_ws.rs`).
fn tls_acceptor() -> tokio_rustls::TlsAcceptor {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert("ss.key.der")));
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versionen")
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert("ss.crt.der"))], key)
        .expect("server-config");
    tokio_rustls::TlsAcceptor::from(Arc::new(cfg))
}

/// TLS-Broker: rustls-Abschluss vor dem `MiniBroker`. Gibt den TLS-Port und den Broker zurück (der muss bis zum
/// Ende lebendig bleiben).
async fn tls_broker() -> (u16, MiniBroker) {
    let b = MiniBroker::start(0).await.expect("broker");
    let backend = b.local_addr().port();
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            tokio::spawn(async move {
                let Ok(mut t) = tls_acceptor().accept(s).await else { return };
                let Ok(mut up) = TcpStream::connect(("127.0.0.1", backend)).await else { return };
                let _ = tokio::io::copy_bidirectional(&mut t, &mut up).await;
            });
        }
    });
    (port, b)
}

/// Ablage-Attrappe: merkt die Zeilen (keine Datenbank nötig).
#[derive(Default)]
struct RecSink(Mutex<Vec<Value>>);

#[async_trait::async_trait]
impl WeatherSink for RecSink {
    async fn insert_weather(&self, row: &Value) -> Result<(), String> {
        self.0.lock().expect("l").push(row.clone());
        Ok(())
    }
    async fn insert_observed_weather_batch(&self, _rows: &[Value]) -> Option<Result<(), String>> {
        Some(Ok(()))
    }
}

/// Test-Seam: ein Tunnel-Port, der für das selbst-signierte Test-Zertifikat die Prüfung abschaltet – die
/// Produktion hat keinen solchen Weg (Node leitet `rejectUnauthorized` nie weiter).
struct AcceptAnyCert;

#[async_trait::async_trait]
impl dvhub_core::ports::MqttTunnelPort for AcceptAnyCert {
    async fn open(&self, url: &str, _r: Option<bool>) -> dvhub_core::ports::PortResult<dvhub_core::ports::MqttTunnelEndpoint> {
        dvhub_iface::mqtt_tunnel_port::IoMqttTunnel.open(url, Some(false)).await
    }
}

/// Dienst mit fester Konfig starten; das Protokoll wird mitgeschrieben.
fn start_service(cfg: Value) -> (Arc<MqttWeather>, SharedState, Arc<Mutex<Vec<(String, Value)>>>) {
    start_service_with(cfg, false)
}

fn start_service_with(cfg: Value, accept_any: bool) -> (Arc<MqttWeather>, SharedState, Arc<Mutex<Vec<(String, Value)>>>) {
    let (mut env, logs) = support::test_env(cfg, 1_796_749_876_629);
    if accept_any {
        env.mqtt_tunnel = Arc::new(|| -> Arc<dyn dvhub_core::ports::MqttTunnelPort> { Arc::new(AcceptAnyCert) });
    }
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let bump: dvhub_forecast::env::Bump = Arc::new(|| {});
    let w = MqttWeather::new(env, Arc::new(RecSink::default()), Arc::clone(&state), bump);
    w.start();
    (w, state, logs)
}

/// Bis `p` wahr wird oder `secs` Sekunden um sind.
async fn wait_for(p: impl Fn() -> bool, secs: u64) -> bool {
    let end = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
    while tokio::time::Instant::now() < end {
        if p() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    p()
}

fn named<'a>(logs: &'a [(String, Value)], name: &str) -> Vec<&'a Value> {
    logs.iter().filter(|(e, _)| e == name).map(|(_, d)| d).collect()
}

/// Zeugengeber (Node: Weather4Lox publiziert seine Werte) nach dem bewährten `listener`-Muster aus
/// `crates/dvhub-read/tests/mqtt_tls_ws.rs`: eigenes CONNACK + SubAck auf `weather4lox/#` abwarten (erst dann
/// trägt der Broker das Abo), dann mit QoS 1 publizieren und den PubAck bestätigen. Die zweite Rückgabe zählt
/// eingegangene PubAcks.
async fn zeuge(bport: u16) -> (rumqttc::AsyncClient, Arc<Mutex<usize>>) {
    let mut mo = rumqttc::MqttOptions::new("zeuge", "127.0.0.1", bport);
    mo.set_keep_alive(std::time::Duration::from_secs(30));
    let (c, mut el) = rumqttc::AsyncClient::new(mo, 8);
    let conn = Arc::new(tokio::sync::Notify::new());
    let sub = Arc::new(tokio::sync::Notify::new());
    let acks: Arc<Mutex<usize>> = Arc::default();
    let (k2, s2, a2) = (conn.clone(), sub.clone(), Arc::clone(&acks));
    tokio::spawn(async move {
        let mut subs = 0usize;
        while let Ok(ev) = el.poll().await {
            match ev {
                rumqttc::Event::Incoming(rumqttc::Packet::ConnAck(_)) => k2.notify_one(),
                rumqttc::Event::Incoming(rumqttc::Packet::SubAck(_)) => {
                    subs += 1;
                    if subs == 1 {
                        s2.notify_one();
                    }
                }
                rumqttc::Event::Incoming(rumqttc::Packet::PubAck(_)) => *a2.lock().expect("l") += 1,
                _ => {}
            }
        }
    });
    conn.notified().await;
    c.subscribe("weather4lox/#", rumqttc::QoS::AtMostOnce).await.expect("sub");
    sub.notified().await;
    (c, acks)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtts_verbindet_und_ingestet() {
    let (tls_port, broker) = tls_broker().await;
    let cfg = json!({
        "forecast": { "weather": { "provider": "mqtt", "mqtt": {
            "brokerUrl": format!("mqtts://127.0.0.1:{tls_port}")
        } } }
    });
    let (w, _state, logs) = start_service_with(cfg, true);
    // Zeugengeber: CONNACK + SubAck abgewartet, bevor die ersten Werte geschickt werden.
    let (zeuge, pubacks) = zeuge(broker.local_addr().port()).await;
    let connected = wait_for(|| !named(&logs.lock().expect("l"), "mqtt_weather_connected").is_empty(), 20).await;
    // Werte zustellen, bis sie ankommen: QoS 1 je Publish, PubAck des Brokers abgewartet. Publish-Fehler und
    // fehlende PubAcks landen in der Failure-Meldung und zeigen, ob es am Test-Client oder am Dienst scheitert.
    let delivery = async {
        let mut pub_err: Option<String> = None;
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        while tokio::time::Instant::now() < end {
            if w.raw_snapshot().get("cur_sr").and_then(Value::as_f64) == Some(67.0) {
                return (true, pub_err);
            }
            let before = *pubacks.lock().expect("l");
            let a2 = Arc::clone(&pubacks);
            match zeuge.publish("weather4lox/cur_sr", rumqttc::QoS::AtLeastOnce, false, b"67".to_vec()).await {
                Ok(()) => {
                    if !wait_for(move || *a2.lock().expect("l") > before, 5).await {
                        pub_err = Some(format!("PubAck für QoS-1-Publish fehlt (Zähler {before})"));
                    }
                }
                Err(e) => pub_err = Some(e.to_string()),
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        (false, pub_err)
    }
    .await;
    let ev = logs.lock().expect("l").clone();
    let snap = w.raw_snapshot();
    let clients = broker.client_count();
    w.close();
    broker.shutdown().await;
    assert!(connected, "mqtt_weather_connected fehlt, Protokoll: {ev:?}");
    assert!(named(&ev, "mqtt_weather_start_error").is_empty(), "mqtt_weather_start_error: {ev:?}");
    assert!(
        delivery.0,
        "cur_sr wurde nicht ingestet: {snap:?}, Publish-Fehler: {:?}, broker.client_count(): {clients}, Protokoll {ev:?}",
        delivery.1
    );
}

/// Gemeinsame Prüfung der Sicherheitsfälle 3 und 4: der Dienst gegen den selbst-signierten TLS-Broker ohne
/// (Fall 3) oder mit Top-Level-`mqtt.rejectUnauthorized: false` (Fall 4) muss das Zertifikat ablehnen: kein
/// `mqtt_weather_connected`, der TLS-Fehler des echten Wegs steht doppelt (mqtt.js `handleTLSerrors`) als
/// `mqtt_weather_client_error` im Protokoll, nie `mqtt_weather_start_error`.
async fn selbst_signiert_wird_abgelehnt(cfg: Value) {
    selbst_signiert_wird_abgelehnt_mit(cfg, json!({})).await;
}

/// Wie [`selbst_signiert_wird_abgelehnt`], `wx` kommt zusätzlich in `forecast.weather.mqtt`.
async fn selbst_signiert_wird_abgelehnt_mit(cfg: Value, wx: Value) {
    let (tls_port, broker) = tls_broker().await;
    let cfg = match cfg {
        Value::Object(mut m) => {
            let mut mq = json!({ "brokerUrl": format!("mqtts://127.0.0.1:{tls_port}") });
            if let (Some(a), Some(b)) = (mq.as_object_mut(), wx.as_object()) {
                a.extend(b.clone());
            }
            m.insert("forecast".into(), json!({ "weather": { "provider": "mqtt", "mqtt": mq } }));
            Value::Object(m)
        }
        other => other,
    };
    let (w, _state, logs) = start_service(cfg);
    let zweimal = wait_for(|| named(&logs.lock().expect("l"), "mqtt_weather_client_error").len() >= 2, 20).await;
    // Etwas warten, damit eine späte (falsche) Verbindung noch auffiele.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let ev = logs.lock().expect("l").clone();
    w.close();
    broker.shutdown().await;
    assert!(zweimal, "mqtt_weather_client_error doppelt fehlt, Protokoll: {ev:?}");
    assert!(named(&ev, "mqtt_weather_connected").is_empty(), "mqtt_weather_connected darf nicht kommen: {ev:?}");
    assert!(named(&ev, "mqtt_weather_start_error").is_empty(), "mqtt_weather_start_error: {ev:?}");
    let texts: Vec<String> = named(&ev, "mqtt_weather_client_error")
        .iter()
        .map(|d| d.get("error").and_then(Value::as_str).unwrap_or_default().to_string())
        .collect();
    assert!(
        texts.iter().take(2).all(|t| t == "self-signed certificate"),
        "TLS-Fehler wie Node erwartet (`self-signed certificate`): {texts:?}"
    );
}

/// Fall 3: selbst-signierter Broker ohne jede Angabe zur Zertifikatsprüfung → wird abgelehnt (mqtt.js-Vorgabe
/// `true`, da `mqtt-weather.js:342-346` die Option nie an `mqtt.connect` weiterleitet).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtts_selbst_signiert_ohne_angabe_wird_abgelehnt() {
    selbst_signiert_wird_abgelehnt(json!({})).await;
}

/// Fall 4: `mqtt.rejectUnauthorized: false` nur auf Top-Level (Hub-Konfig) schaltet die Prüfung für den
/// Wetter-Dienst NICHT ab (Node liest dort die Option nicht): das selbst-signierte Zertifikat wird trotzdem
/// abgelehnt. War rot, solange `resolve_mqtt_weather_config` auch `mqtt` auf Top-Level las.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtts_top_level_reject_false_schaltet_nicht_ab() {
    selbst_signiert_wird_abgelehnt(json!({ "mqtt": { "rejectUnauthorized": false } })).await;
}

/// Fall 5: `forecast.weather.mqtt.rejectUnauthorized: false` ist eine Einstellung, die Node nicht kennt
/// (`resolve_mqtt_weather_config` liest sie nie, `mqtt-weather.js:342-346` leitet sie nicht an `mqtt.connect`):
/// die Prüfung bleibt an, das selbst-signierte Zertifikat wird abgelehnt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtts_wetter_reject_false_schaltet_nicht_ab() {
    selbst_signiert_wird_abgelehnt_mit(json!({}), json!({ "rejectUnauthorized": false })).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtts_broker_nicht_erreichbar_meldet_zweimal() {
    // Port, auf dem nichts lauscht (wie der Fall `kind: null` im Vektor `mqtt_tls_ws.json`).
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let dead = l.local_addr().expect("addr").port();
    drop(l);
    // Ohne `rejectUnauthorized` gilt die mqtt.js-Vorgabe `true` → der Fehler des TLS-Wegs geht doppelt hinaus.
    let cfg = json!({
        "forecast": { "weather": { "provider": "mqtt", "mqtt": {
            "brokerUrl": format!("mqtts://127.0.0.1:{dead}")
        } } }
    });
    let (w, _state, logs) = start_service(cfg);
    let zweimal = wait_for(|| named(&logs.lock().expect("l"), "mqtt_weather_client_error").len() >= 2, 20).await;
    let ev = logs.lock().expect("l").clone();
    w.close();
    assert!(zweimal, "mqtt_weather_client_error doppelt fehlt, Protokoll: {ev:?}");
    assert!(named(&ev, "mqtt_weather_start_error").is_empty(), "mqtt_weather_start_error: {ev:?}");
    let want = format!("connect ECONNREFUSED 127.0.0.1:{dead}");
    let texts: Vec<String> = named(&ev, "mqtt_weather_client_error")
        .iter()
        .map(|d| d.get("error").and_then(Value::as_str).unwrap_or_default().to_string())
        .collect();
    // Die erste Fehlermeldung des Dienst geht doppelt hinaus (mqtt.js `handleTLSerrors`); spätere Einträge
    // (Neuversuche nach 5 s) bleiben außerhalb der Prüfaussage.
    assert!(texts.iter().take(2).all(|t| *t == want), "erste Fehlermeldungen nicht wie Node (`{want}`): {texts:?}");
}

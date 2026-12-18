//! MQTT-Wetter über den Port (BAUPLAN §3.1): der Wetter-Dienst (`dvhub-forecast` `mqtt_weather`) bekommt seinen lokalen
//! Endpunkt über [`MqttTunnelPort`] (`ctx.ports.mqtt_tunnel`), nicht mehr direkt über `dvhub-io`.
//!
//! Fall 1 (`fake_port_wird_geoeffnet_und_endpunkt_genutzt`): mit installiertem Fake-Port ruft der Dienst `open`
//! genau einmal mit der Broker-URL (ohne `rejectUnauthorized`, Node leitet die Option nie weiter) und nutzt den gelieferten
//! Endpunkt: `mqtts://iratgebend.invalid:8883` (ohne Port nie erreichbar – `.invalid`, RFC 6761) verbindet sich
//! über den Endpunkt (127.0.0.1 + MiniBroker-Port) bis zu `mqtt_weather_connected`.
//!
//! Fall 2 (`ohne_port_meldet_kein_mqtt_tunnel_statt_zu_paniken`): mit leerem Slot (Leer-Umsetzung
//! [`dvhub_core::ports::NoMqttTunnel`], Default von [`dvhub_core::ports::Ports`]) meldet der Dienst den Fehler
//! „kein MQTT-Tunnel“ über `mqtt_weather_start_error` sauber – ohne Panik (`start()` und `close()` laufen durch).
//!
//! Rot-Beleg: im Ausgangsstand umgeht `mqtt_weather` den Port und nutzt `dvhub-io` direkt
//! (`crates/dvhub-forecast/src/mqtt_weather.rs`, `dvhub_io::mqtt::parse_broker_url` /
//! `dvhub_io::mqtt_tunnel::{Endpoint, Tunnel}`): Fall 1 sieht keinen `open`-Aufruf und keine Verbindung, Fall 2
//! den Fehler „kein MQTT-Tunnel“ nie. Beide Assertions werden erst grün, wenn `mqtt_weather`
//! `ctx.ports.mqtt_tunnel.get()` nutzt.
//!
//! Kein Datenbank- oder Hardware-Zugriff: die Ablage ist eine Gedächtnis-Attrappe, der Broker der eingebettete
//! `MiniBroker` aus `dvhub-read` (Dev-Abhängigkeit, wie `mqtt_wetter_tls.rs`).
use async_trait::async_trait;
use dvhub_core::ports::{MqttTunnelEndpoint, MqttTunnelHandle, MqttTunnelPort, PortResult};
use dvhub_core::{Ctx, empty_config, paths::Paths};
use dvhub_forecast::env::Env;
use dvhub_forecast::mqtt_weather::{MqttWeather, WeatherSink};
use dvhub_read::mqtt_broker::MiniBroker;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

/// Fake-Port ([`MqttTunnelPort`]): zählt die `open`-Aufrufe (inkl. Argumente) und liefert immer denselben
/// 127.0.0.1-Endpunkt (der gewählte Port) mit einem Handle, dessen `close`/`Drop` den (hier: Schein-)Tunnel
/// beendet – der Dienst hält das Handle in der Verbindungsschleife lebendig.
struct FakeTunnel {
    calls: Arc<Mutex<Vec<(String, Option<bool>)>>>,
    port: u16,
}

#[async_trait]
impl MqttTunnelPort for FakeTunnel {
    async fn open(&self, broker_url: &str, reject_unauthorized: Option<bool>) -> PortResult<MqttTunnelEndpoint> {
        self.calls.lock().expect("l").push((broker_url.to_string(), reject_unauthorized));
        Ok(MqttTunnelEndpoint { host: "127.0.0.1".to_string(), port: self.port, tunnel: Some(MqttTunnelHandle::new(|| None, || {})) })
    }
}

/// Ablage-Attrappe: nimmt die Zeilen an (keine Datenbank nötig).
#[derive(Default)]
struct RecSink;

#[async_trait]
impl WeatherSink for RecSink {
    async fn insert_weather(&self, _row: &Value) -> Result<(), String> {
        Ok(())
    }
    async fn insert_observed_weather_batch(&self, _rows: &[Value]) -> Option<Result<(), String>> {
        Some(Ok(()))
    }
}

/// Kontext mit fester Konfig (wie `serve`: der Dienst holt seine Umgebung über `Env::from_ctx`, die Ports
/// liegen an `ctx.ports`).
fn ctx_mit(cfg: Value) -> Ctx {
    let mut geladen = empty_config(std::env::temp_dir().join("dvhub-forecast-mqtt-weather-port.json"));
    geladen.effective_config = cfg;
    Ctx::for_tests(geladen, Arc::new(FakeClock::new(1_796_749_876_629)), Paths::for_tests(std::env::temp_dir()))
}

/// Wetter-Dienst mit der Umgebung des Kontexts starten; eine Panik in `start()` fällt hier sofort auf.
fn dienst_starten(ctx: &Ctx) -> Arc<MqttWeather> {
    let env = Env::from_ctx(ctx);
    let state = Arc::new(Mutex::new(dvhub_forecast::env::initial_forecast_state(0)));
    let bump: dvhub_forecast::env::Bump = Arc::new(|| {});
    let w = MqttWeather::new(env, Arc::new(RecSink), Arc::clone(&state), bump);
    w.start();
    w
}

/// Nur die Details der Ereignisse mit dem Namen `name` (älteste zuerst).
fn protokoll(ctx: &Ctx, name: &str) -> Vec<Value> {
    ctx.events.recent(500).into_iter().filter(|e| e.event == name).map(|e| e.details).collect()
}

/// Gesamtes Protokoll für die Failure-Meldung.
fn alles(ctx: &Ctx) -> Vec<(String, Value)> {
    ctx.events.recent(500).into_iter().map(|e| (e.event, e.details)).collect()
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

/// `open` wurde mindestens einmal aufgerufen UND der Dienst kam über den Endpunkt zum `mqtt_weather_connected`.
fn nutzt_endpunkt(ctx: &Ctx, calls: &Arc<Mutex<Vec<(String, Option<bool>)>>>) -> bool {
    !calls.lock().expect("l").is_empty() && !protokoll(ctx, "mqtt_weather_connected").is_empty()
}

/// Der Dienst meldet den Fehler „kein MQTT-Tunnel“ über `mqtt_weather_start_error`.
fn meldet_kein_tunnel(ctx: &Ctx) -> bool {
    let ist_fehler = |d: &Value| d.get("error").and_then(Value::as_str).is_some_and(|t| t.contains("kein MQTT-Tunnel"));
    protokoll(ctx, "mqtt_weather_start_error").iter().any(ist_fehler)
}

/// Fall 1: mit installiertem Fake-Port nutzt der Wetter-Dienst den Port – `open` genau einmal mit der
/// Broker-URL (ohne `rejectUnauthorized`), und der Dienst verbindet sich über den
/// gelieferten Endpunkt (127.0.0.1 + MiniBroker-Port) bis `mqtt_weather_connected`. Ohne Port-Nutzung ist die
/// URL (`.invalid`, ohne Tunnel nie erreichbar) erfolglos: dann bleibt hier beides aus (rot).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fake_port_wird_geoeffnet_und_endpunkt_genutzt() {
    let broker = MiniBroker::start(0).await.expect("broker");
    let bport = broker.local_addr().port();
    let url = "mqtts://iratgebend.invalid:8883";
    let ctx = ctx_mit(json!({
        "forecast": { "weather": { "provider": "mqtt", "mqtt": { "brokerUrl": url } } }
    }));
    let calls: Arc<Mutex<Vec<(String, Option<bool>)>>> = Arc::new(Mutex::new(Vec::new()));
    // Als Trait-Objekt coercieren (`Slot<dyn MqttTunnelPort>`); die Zählung liegt separat in `calls`.
    let port: Arc<dyn MqttTunnelPort> = Arc::new(FakeTunnel { calls: Arc::clone(&calls), port: bport });
    ctx.ports.mqtt_tunnel.install(port);
    let w = dienst_starten(&ctx);
    let erreicht = wait_for(|| nutzt_endpunkt(&ctx, &calls), 20).await;
    let gem = calls.lock().expect("l").clone();
    let ev = alles(&ctx);
    w.close();
    broker.shutdown().await;
    assert!(erreicht, "Port nicht genutzt (open-Aufrufe: {gem:?}, connected fehlt), Protokoll: {ev:?}");
    assert_eq!(
        gem,
        vec![(url.to_string(), None)],
        "open genau einmal mit Broker-URL, ohne rejectUnauthorized (Node leitet die Option nie weiter)"
    );
}

/// Fall 2: ohne Port (leerer Slot = [`dvhub_core::ports::NoMqttTunnel`]) meldet der Dienst den Fehler
/// „kein MQTT-Tunnel“ über `mqtt_weather_start_error` sauber – ohne Panik (`start()`/`close()` laufen durch).
/// Im Ausgangsstand (direkter `dvhub-io`-Weg, ignoriert den Slot) kommt diese Meldung nie (rot).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ohne_port_meldet_kein_mqtt_tunnel_statt_zu_paniken() {
    // Port, auf dem nichts lauscht: auch die alte (`dvhub-io`) Verbindung läuft ins Leere.
    let lauscher = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let tot = lauscher.local_addr().expect("addr").port();
    drop(lauscher);
    let ctx = ctx_mit(json!({
        "forecast": { "weather": { "provider": "mqtt", "mqtt": { "brokerUrl": format!("mqtt://127.0.0.1:{tot}") } } }
    }));
    // Der Slot bleibt leer (Default `NoMqttTunnel`), bis `dvhub-iface` die Umsetzung installiert.
    let w = dienst_starten(&ctx); // Eine Panik hier wäre der Fehler FALL 2.
    let gemeldet = wait_for(|| meldet_kein_tunnel(&ctx), 10).await;
    let ev = alles(&ctx);
    w.close();
    assert!(gemeldet, "ohne Port muss der Fehler „kein MQTT-Tunnel“ sauber gemeldet werden, Protokoll: {ev:?}");
}

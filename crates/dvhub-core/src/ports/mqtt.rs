//! MQTT-Ports: `dvhub-read` (`MqttShared`/`MqttHub`) setzt beide im eigenen
//! Dienst-Start ein; Nutzer `dvhub-api` (`/api/integrations/mqtt/*`, `/api/input/*`), `dvhub-mobile` (Publisher, HA-Discovery,
//! Befehle, Familienkacheln), `dvhub-devices` (TeslaMate, Fahrzeug-MQTT), `dvhub-grid` (Relais der FNN-Steuerbox), `dvhub-gate` (Schreib-Senke).
//!
//! Werte in Node-Form (`serde_json::Value`). Leer-Umsetzungen: nicht verbunden, nichts abonniert, `NotYet`.

use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{PortError, PortResult};

/// Rückruf einer Abo-Nachricht: (Topic, Nutzlast, retain) – Node `handler(topic, payload, packet)`.
pub type MqttHandler = Arc<dyn Fn(&str, &[u8], bool) + Send + Sync>;

/// Der gemeinsame MQTT-Client (Node `ctx.mqttHub`) samt Topic-Beobachter.
#[async_trait]
pub trait MqttHubPort: Send + Sync {
    /// Node `getStatus()`.
    fn status(&self) -> Value {
        Value::Null
    }
    /// Node `getLog(limit)`.
    fn log(&self, _limit: Option<&Value>) -> Value {
        Value::Array(Vec::new())
    }
    /// Node `hub.connected`.
    fn connected(&self) -> bool {
        false
    }
    /// Node `publish(topic, payload, {qos, retain})`.
    fn publish(&self, _topic: &str, _payload: Vec<u8>, _qos: u8, _retain: bool) {}
    /// Wie [`Self::publish`], meldet aber, ob der Client den Auftrag lokal angenommen hat (`false` = verworfen:
    /// getrennt oder Sendewarteschlange voll). Vorgabe: angenommen.
    fn try_publish(&self, topic: &str, payload: Vec<u8>, qos: u8, retain: bool) -> bool {
        self.publish(topic, payload, qos, retain);
        true
    }
    /// Node `subscribe(pattern, handler)` → Kennung für [`Self::unsubscribe`]; `0` = nicht abonniert (kein Hub).
    fn subscribe(&self, _pattern: &str, _handler: MqttHandler) -> u64 {
        0
    }
    /// Node `unsubscribe(pattern, handler)`.
    fn unsubscribe(&self, _pattern: &str, _id: u64) {}
    /// Node `connect()`/`disconnect()`/`restart()` je nach `action` (`"connect" | "disconnect" | "restart"`).
    async fn action(&self, _action: &str) -> Value {
        serde_json::json!({ "ok": false, "error": "mqtt_hub_unavailable" })
    }
    /// Topic-Beobachter: gesehene Topics (Node `topicObserver.topics()`).
    fn topics(&self) -> Vec<Value> {
        Vec::new()
    }
    /// Topic-Beobachter: seit wann (ms) beobachtet wird.
    fn observed_since(&self) -> Option<i64> {
        None
    }
    /// Topic-Beobachter läuft.
    fn observing(&self) -> bool {
        false
    }
}

/// Leer: kein MQTT-Hub.
pub struct NoMqttHub;
impl MqttHubPort for NoMqttHub {}

/// Der Lese-Transport im MQTT-Fall (Node `transport` mit `type === 'mqtt'`).
#[async_trait]
pub trait MqttTransportPort: Send + Sync {
    /// Push-Eingang (Node `transport.ingest(input, value, nowMs)`, `/api/input/push`); `false` = nicht angenommen.
    fn ingest(&self, _input: &str, _value: &Value, _now_ms: Option<i64>) -> bool {
        false
    }
    /// Node `transport.inputStatus()` (`/api/input/status`); `Value::Null` = kein MQTT-Transport.
    fn input_status(&self) -> Value {
        Value::Null
    }
    /// Eingebetteter Broker (127.0.0.1) statt externem.
    fn broker_mode(&self) -> bool {
        false
    }
    /// Topic-Schema (Node `schema`, z. B. `dvhub`/`victron`); `None` = kein MQTT-Transport.
    fn schema(&self) -> Option<String> {
        None
    }
    /// Topic-Präfix.
    fn prefix(&self) -> Option<String> {
        None
    }
    /// Nur Push, kein Abo.
    fn push_only(&self) -> bool {
        false
    }
    fn connected(&self) -> bool {
        false
    }
    /// Läuft der Transport mit genau dieser wirksamen Konfig (Broker, Schema, Präfix/Portal)? Nach einem Konfig-Wechsel
    /// erst wieder, wenn er erneuert ist. Vorgabe (Test-Doubles): ja.
    fn serves(&self, _cfg: &Value) -> bool {
        true
    }
    /// Höchstalter eines Werts (ms), danach gilt er als veraltet.
    fn stale_max_age_ms(&self) -> Option<f64> {
        None
    }
    /// Einen Punkt lesen (Node `transport.readPoint(name)`), Antwort in Node-Form.
    async fn read_point(&self, _name: &str) -> PortResult<Value> {
        Err(PortError::NotYet("MqttTransportPort (P05)"))
    }
    /// Schreib-Senke für das Tor (`dvhub-gate`: `W/<portal>/…` bzw. `<prefix>/control/…`). `Err((lese_modus, text))`:
    /// `lese_modus = true` = vom Lese-Modus abgelehnt (`Schreibzugriff im Lese-Modus abgelehnt (MQTT topic)`).
    async fn publish(&self, _topic: &str, _payload: Vec<u8>, _qos: u8) -> Result<(), (bool, String)> {
        Err((false, "MqttTransportPort (P05): noch nicht portiert".into()))
    }
}

/// Leer: kein MQTT-Transport.
pub struct NoMqttTransport;
impl MqttTransportPort for NoMqttTransport {}

/// Meldung des echten Wegs eines [`MqttTunnelPort`]-Tunnels (einmalig; analog `dvhub-io` `mqtt_tunnel::Fail`):
/// `text: None` = mqtt.js meldet keinen Fehler, nur `close`; `twice` = mqtt.js meldet TLS-Fehler bei
/// `rejectUnauthorized` zweimal (`handleTLSerrors`, nur TLS, nicht WebSocket).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqttTunnelFail {
    /// Meldung des echten Wegs (`None`: mqtt.js meldet nur `close`).
    pub text: Option<String>,
    /// mqtt.js meldet die Meldung zweimal.
    pub twice: bool,
}

/// Handle auf einen offenen Tunnel: [`Self::close`] (und `Drop`) beendet den Tunnel (Lauscher und Verbindungen),
/// [`Self::take_fail`] holt die Meldung des echten Wegs ab (einmalig). Klartext (`mqtt://`/`tcp://`) hat keinen
/// Tunnel und damit auch kein Handle (Rumqttc spricht die Broker-Adresse direkt).
pub struct MqttTunnelHandle {
    take: Arc<dyn Fn() -> Option<MqttTunnelFail> + Send + Sync>,
    close: Arc<dyn Fn() + Send + Sync>,
    closed: AtomicBool,
}

impl MqttTunnelHandle {
    /// Neues Handle (für die Anbieter-Umsetzung, z. B. `dvhub-iface`): `take` holt die Meldung des echten Wegs
    /// (einmalig, danach `None`), `close` beendet den Tunnel.
    pub fn new(take: impl Fn() -> Option<MqttTunnelFail> + Send + Sync + 'static, close: impl Fn() + Send + Sync + 'static) -> Self {
        Self { take: Arc::new(take), close: Arc::new(close), closed: AtomicBool::new(false) }
    }

    /// Meldung des echten Wegs abholen (einmalig; `None`: nichts gemeldet).
    pub fn take_fail(&self) -> Option<MqttTunnelFail> {
        (self.take)()
    }

    /// Tunnel beenden; wiederholtes Aufrufen (und das anschließende `Drop`) ist harmlos.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            (self.close)();
        }
    }
}

impl Drop for MqttTunnelHandle {
    fn drop(&mut self) {
        self.close();
    }
}

impl std::fmt::Debug for MqttTunnelHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MqttTunnelHandle").field("closed", &self.closed.load(Ordering::SeqCst)).finish()
    }
}

/// Ergebnis aus [`MqttTunnelPort::open`]: die Adresse, die der `rumqttc`-Client anspricht (im Tunnel-Fall
/// `127.0.0.1` mit dem lokalen Lauscher-Port), plus das Handle des Tunnels (`None` = Klartext, direkte Adresse).
pub struct MqttTunnelEndpoint {
    /// Adresse für `rumqttc` (`127.0.0.1` bei `mqtts:`/`ssl:`/`tls:`/`ws:`/`wss:`).
    pub host: String,
    /// Port für `rumqttc`.
    pub port: u16,
    /// Offener Tunnel (`Drop` beendet ihn); `None` = Klartext ohne Tunnel.
    pub tunnel: Option<MqttTunnelHandle>,
}

/// Der MQTT-Tunnel für Wetter- u. gleichartige Broker-Verbindungen (Nutzer `dvhub-forecast` `mqtt_weather`): Broker-URL und
/// `rejectUnauthorized` rein, lokaler Endpunkt raus (Anbieter `dvhub-iface`, der `dvhub-io` nutzt). Leer:
/// [`NoMqttTunnel`] meldet `kein MQTT-Tunnel`.
#[async_trait]
pub trait MqttTunnelPort: Send + Sync {
    /// Lokalen Endpunkt für `broker_url` öffnen. Klartext (`mqtt://`/`tcp://`, unbekannte Schemas wie mqtt.js
    /// fallen zurück) liefert die Broker-Adresse direkt (`tunnel: None`); `mqtts:`/`ssl:`/`tls:`/`ws:`/`wss:`
    /// öffnen den Tunnel nach 127.0.0.1 (TLS/WebSocket macht der Tunnel, `rumqttc` spricht ihn ohne TLS-Feature).
    /// `reject_unauthorized: None` = nicht gesetzt → prüfen wie die mqtt.js-Vorgabe (`true`).
    /// Fehler: unbekannte URL (`Missing protocol or unsupported URL: …`) oder Tunnel nicht startbar.
    async fn open(&self, broker_url: &str, reject_unauthorized: Option<bool>) -> PortResult<MqttTunnelEndpoint> {
        let _ = (broker_url, reject_unauthorized);
        Err(PortError::Other("kein MQTT-Tunnel".into()))
    }
}

/// Leer: kein MQTT-Tunnel.
pub struct NoMqttTunnel;
impl MqttTunnelPort for NoMqttTunnel {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn leer_umsetzung_meldet_kein_mqtt_tunnel() {
        let err = match NoMqttTunnel.open("mqtts://broker:8883", None).await {
            Ok(ep) => panic!("erwartet: Fehler, bekommen: {:?}", (ep.host, ep.port)),
            Err(e) => e,
        };
        assert_eq!(err.to_string(), "kein MQTT-Tunnel");
        assert!(matches!(err, PortError::Other(_)));
    }

    #[test]
    fn handle_endet_den_tunnel_und_meldet_nichts_aus_drin() {
        let n = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&n);
        let h = MqttTunnelHandle::new(
            move || None,
            move || {
                c.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert_eq!(h.take_fail(), None);
        h.close();
        h.close();
        drop(h);
        assert_eq!(n.load(Ordering::SeqCst), 1, "close + Drop beenden den Tunnel genau einmal");
    }
}

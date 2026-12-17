//! Port [`CrossCheckWire`] (09.12.2026): Anschluss der MQTT-Kreuzprobe
//! (`services/mqtt-crosscheck.js` @84694cce) an ihren Client.
//!
//! Die Kreuzprobe (Vergleich der Modbus-Werte mit den MQTT-Werten des GX, sicherheitsrelevant) liegt bei `dvhub-watch`
//! (`dvhub-watch`, `poll_takt::CrossCheckHandle`), der rein lesende MQTT-Client bei `dvhub-read`
//! (`crosscheck_client::MqttCrossCheckService`). Fach-Crates hängen nicht aneinander (CI-Regel), deshalb treffen sich
//! beide hier: der Anschluss-Anbieter setzt `ctx.ports.crosscheck_wire`, der Client-Dienst liest ihn.
//!
//! Traits 1:1 aus `dvhub-read/src/crosscheck_client.rs` (`dvhub-read`), dazu [`CrossCheckWire::available`]: die Leer-Umsetzung
//! meldet „noch kein Anschluss“, damit der Client-Dienst wartet, bis der Wächter eingetragen ist (Startreihenfolge).

use std::sync::Arc;

/// Verbindungsdaten der Kreuzprobe (`dvhub-watch` `resolve_crosscheck_options`, nur wenn eingeschaltet und vollständig).
#[derive(Debug, Clone, PartialEq)]
pub struct CrossCheckConn {
    pub broker: String,
    pub username: String,
    pub password: String,
    pub reject_unauthorized: bool,
    /// `keepaliveMs` der Kreuzprobe (R/-Keepalive, nicht der MQTT-Keepalive).
    pub keepalive_ms: f64,
}

/// Der verbundene Client, wie die Kreuzprobe ihn sieht (`dvhub-watch` `CrossCheckClient`).
pub trait CrossCheckPeer: Send + Sync {
    fn connected(&self) -> bool;
    fn subscribe(&self, topics: &[String]);
    fn publish(&self, topic: &str, payload: &[u8]);
}

/// Anschluss der Kreuzprobe (`dvhub-watch` `CrossCheckHandle`): Verbindungsdaten und Ereignisse.
pub trait CrossCheckWire: Send + Sync {
    /// Ist der Anschluss da (Wächter eingetragen)? Vorgabe `true`; nur die Leer-Umsetzung sagt `false`.
    fn available(&self) -> bool {
        true
    }
    /// `None`: aus, Beta-Sperre oder ohne Portal/Broker – kein Client.
    fn conn(&self, cfg: &serde_json::Value) -> Option<CrossCheckConn>;
    fn on_connect(&self, client: Arc<dyn CrossCheckPeer>);
    fn on_message(&self, topic: &str, payload: &[u8], retain: bool);
    fn on_error(&self, text: &str);
    fn keepalive(&self);
}

/// Leer: kein Anschluss – der Client verbindet nicht (`dvhub-watch` meldet dann `mqtt_crosscheck_unwired`).
pub struct NoCrossCheckWire;

impl CrossCheckWire for NoCrossCheckWire {
    fn available(&self) -> bool {
        false
    }
    fn conn(&self, _cfg: &serde_json::Value) -> Option<CrossCheckConn> {
        None
    }
    fn on_connect(&self, _client: Arc<dyn CrossCheckPeer>) {}
    fn on_message(&self, _topic: &str, _payload: &[u8], _retain: bool) {}
    fn on_error(&self, _text: &str) {}
    fn keepalive(&self) {}
}

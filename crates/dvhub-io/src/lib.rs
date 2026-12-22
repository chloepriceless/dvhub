//! Feldbus-Zugriff für dvhub-rs (M1: **nur lesen**).
//!
//! * [`modbus`] – Modbus-TCP-Client, Verhalten wie `transport-modbus.js`: eine Verbindung je
//!   `host:port`, Anfragen strikt nacheinander (Warteschlange), Transaktions-ID-Prüfung, gleiche
//!   Fehlertexte, Zeitüberschreitung schließt die Verbindung, 30 s Leerlauf schließt sie auch.
//! * [`guard`] – Nur-Lesen-Sperre auf **Rahmenebene** (wie `read-only-guard.js`): FC 5/6/15/16/22/23
//!   gehen bei `DVHUB_READ_ONLY=1` nie auf den Draht, egal welche Schicht sie baut.
//! * [`mqtt`] – Venus-/DVhub-Schema lesen (Cache mit Frische), Veröffentlichen nur `R/…`
//!   (Lese-Anforderung/Keepalive); `W/…` ist in diesem Client gar nicht vorhanden.
//! * [`lgess`] – LG ESS Home über die lokale HTTPS-Schnittstelle (Akku-Einstellungen, Zertifikat gemerkt).
//! * [`mqtt_tunnel`], [`mqtt_tls`] – TLS-/WebSocket-Weg für die MQTT-Clients (mqtt.js-Verhalten, Node-Fehlertexte).

pub mod guard;
pub mod lgess;
pub mod modbus;
pub mod mqtt;
pub mod mqtt_tls;
pub mod mqtt_tunnel;

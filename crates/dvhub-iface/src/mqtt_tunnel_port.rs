//! MQTT-Tunnel-Port ([`MqttTunnelPort`], `dvhub-iface` → `dvhub-forecast` `mqtt_weather`): Broker-URL und `rejectUnauthorized` rein,
//! lokaler Endpunkt für `rumqttc` raus – auf `dvhub-io`-Basis (`mqtt::parse_broker_url` +
//! `mqtt_tunnel::{Endpoint, Tunnel}`), also genau der Weg, den der Wetter-Dienst vor dem Port-Anschluss direkt
//! nutzte (BAUPLAN §3.1: Fachlogik ohne direkte `dvhub-io`-Abhängigkeit, `dvhub-iface` darf `dvhub-io` nutzen).

use async_trait::async_trait;
use dvhub_core::ports::{MqttTunnelEndpoint, MqttTunnelFail, MqttTunnelHandle, MqttTunnelPort, PortError, PortResult};
use std::sync::Arc;

/// Umsetzung des MQTT-Tunnel-Ports auf `dvhub-io`-Basis: Klartext (`mqtt:`/`tcp:`, unbekannte Schemas) liefert
/// die Broker-Adresse direkt; `mqtts:`/`ssl:`/`tls:`/`ws:`/`wss:` öffnen den lokalen Tunnel nach 127.0.0.1.
pub struct IoMqttTunnel;

#[async_trait]
impl MqttTunnelPort for IoMqttTunnel {
    async fn open(&self, broker_url: &str, reject_unauthorized: Option<bool>) -> PortResult<MqttTunnelEndpoint> {
        let broker = dvhub_io::mqtt::parse_broker_url(broker_url)
            .ok_or_else(|| PortError::Other(format!("Missing protocol or unsupported URL: {broker_url}")))?;
        let endpoint = dvhub_io::mqtt_tunnel::Endpoint::of(&broker, reject_unauthorized);
        Ok(match endpoint {
            dvhub_io::mqtt_tunnel::Endpoint::Tcp { host, port } => MqttTunnelEndpoint { host, port, tunnel: None },
            dvhub_io::mqtt_tunnel::Endpoint::Tunnel(up) => {
                let t = Arc::new(dvhub_io::mqtt_tunnel::Tunnel::start(up).map_err(|e| PortError::Other(e.to_string()))?);
                let port = t.port();
                let t2 = Arc::clone(&t);
                let handle = MqttTunnelHandle::new(
                    move || t2.take_fail().map(|f| MqttTunnelFail { text: f.text, twice: f.twice }),
                    // Fallenlassen des Handles verwirft die Rückrufe → der `Tunnel`-Arc fällt → `Tunnel::drop`
                    // beendet Lauscher und Verbindungen.
                    || {},
                );
                MqttTunnelEndpoint { host: "127.0.0.1".to_string(), port, tunnel: Some(handle) }
            }
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn klartext_liefert_die_broker_adresse_direkt() {
        let ep = IoMqttTunnel.open("mqtt://broker.local:1884", None).await.unwrap();
        assert_eq!(ep.host, "broker.local");
        assert_eq!(ep.port, 1884);
        assert!(ep.tunnel.is_none(), "Klartext ohne Tunnel");
    }

    #[tokio::test]
    async fn unbekannte_url_wird_mit_node_text_abgelehnt() {
        let Err(err) = IoMqttTunnel.open("irgendwas", None).await else {
            panic!("unbekannte URL muss abgelehnt werden");
        };
        assert!(matches!(err, PortError::Other(_)));
        assert_eq!(err.to_string(), "Missing protocol or unsupported URL: irgendwas");
    }
}

//! Port [`RegisterRead`] von `dvhub-read`: rohes Lesen (FC 3/4) für Pakete ohne `dvhub-io` (Tor-Wächter `dvhub-watch`, Akku-Aktoren `dvhub-actuators`,
//! `dvhub-grid`). Node: `deps.read({fc, address, quantity, unitId})` über den Transport des Pollers bzw.
//! `scanTransport.mbRequest` für ein fremdes Ziel.
//!
//! * `target: None` → derselbe Lese-Griff wie der Poller (Taktung/RTU des Geräts), Ziel `victron.host/port`, Unit
//!   `victron.unitId` der wirksamen Config, sofern die Anfrage keine eigene nennt.
//! * `target: Some` → eigener Nur-Lesen-Client (wie Node `scanTransport`); nur Heimnetz/Loopback
//!   (`isPrivateOrLoopbackHost`).
//!
//! Nur FC 3/4 und 1–125 Register; alles andere wird vor dem Transport abgelehnt.

use crate::meter_scan::{HostKind, classify_host, is_private_or_loopback};
use crate::victron_gx_devices::SharedReader;
use async_trait::async_trait;
use dvhub_config::js::to_number;
use dvhub_core::ConfigHandle;
use dvhub_core::ports::{PortError, PortResult, RegisterRead, RegisterReadRequest};
use dvhub_io::modbus::{ClientOptions, LinkRulesSource, ModbusClient, ModbusError, ModbusReader, ReadRequest, SharedBus};
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Anbieter des Ports (setzt der Poll-Dienst beim Start).
pub struct RegisterReadPort {
    poller: SharedReader,
    config: ConfigHandle,
    foreign: OnceLock<ModbusReader>,
    /// MQTT-Transport (Node `transport.readPointSince`); ohne ihn gibt es keine Punktlesung.
    mqtt: Option<Arc<crate::transport::MqttShared>>,
}

impl RegisterReadPort {
    pub fn new(poller: SharedReader, config: ConfigHandle) -> Self {
        Self { poller, config, foreign: OnceLock::new(), mqtt: None }
    }

    /// Mit MQTT-Transport: Schreibprüfung und Entladewächter lesen den Punkt über ihn zurück (Befund P2 03-aktoren).
    #[must_use]
    pub fn with_mqtt(mut self, mqtt: Arc<crate::transport::MqttShared>) -> Self {
        self.mqtt = Some(mqtt);
        self
    }

    fn foreign_reader(&self, cfg: &Value) -> ModbusReader {
        self.foreign
            .get_or_init(|| {
                let ms = to_number(cfg.pointer("/victron/modbusConnectTimeoutMs"));
                let config = self.config.clone();
                ModbusClient::read_only(ClientOptions {
                    read_only: true,
                    connect_timeout: Duration::from_millis(if ms > 0.0 { ms as u64 } else { 5000 }),
                    rules: Some(LinkRulesSource::new(move || dvhub_drivers::plan::link_rules(&config.effective()))),
                    bus: Some(SharedBus::plant()),
                    // Lesen und Schreiben am selben Gerät (AC THOR: ein Modbus-Teilnehmer) teilen die Verbindung.
                    device_bus: Some(SharedBus::devices()),
                    ..Default::default()
                })
            })
            .clone()
    }
}

/// Mindestens eine aufgelöste Adresse liegt im Heimnetz oder auf Loopback. Nicht „alle“: Router wie die Fritzbox geben zu
/// einem Gerätenamen neben der Heimnetz-Adresse auch die öffentliche IPv6-Adresse desselben Geräts heraus.
fn any_home(ips: &[std::net::IpAddr]) -> bool {
    ips.iter().any(|a| is_private_or_loopback(&a.to_string()))
}

fn rejected(code: &str, message: Option<String>) -> PortError {
    PortError::Rejected { code: code.into(), message }
}

/// Prüfung der Anfrage (vor jedem Transport).
pub fn check(req: &RegisterReadRequest) -> PortResult<()> {
    check_target(req, false)
}

fn check_target(req: &RegisterReadRequest, trusted: bool) -> PortResult<()> {
    if req.fc != 3 && req.fc != 4 {
        return Err(rejected("invalid_fc", Some(format!("fc {} ist keine Register-Lese-Funktion", req.fc))));
    }
    if !(1..=125).contains(&req.quantity) {
        return Err(rejected("invalid_quantity", Some(format!("{} Register (1–125)", req.quantity))));
    }
    if let Some(t) = &req.target {
        // Hostnamen prüft `read` nach der Namensauflösung (Node liest über denselben Namen wie das Schreiben).
        if !trusted && !is_private_or_loopback(&t.host) && classify_host(&t.host) != HostKind::Name {
            return Err(rejected("host_not_in_rfc1918", Some(t.host.clone())));
        }
        if t.port == 0 {
            return Err(rejected("port_out_of_range", None));
        }
    }
    Ok(())
}

fn map_err(e: ModbusError) -> PortError {
    match e {
        ModbusError::Timeout | ModbusError::ConnectTimeout => PortError::Timeout,
        ModbusError::Exception(c) => rejected("modbus_exception", Some(format!("modbus exception {c}"))),
        e @ (ModbusError::ReadOnly(_) | ModbusError::NotARead(_)) => rejected("invalid_fc", Some(e.to_string())),
        e => PortError::Unavailable(e.to_string()),
    }
}

#[async_trait]
impl RegisterRead for RegisterReadPort {
    async fn read(&self, req: RegisterReadRequest) -> PortResult<Vec<u16>> {
        let cfg = self.config.effective();
        let num = |p: &str| to_number(cfg.pointer(p));
        // Die Schreibpunkte tragen `victron.host/port` der Config (apply_victron_defaults): ein Lesen am eigenen Gerät
        // geht über den Poller-Griff, auch wenn der Host ein Name ist (Befund dd74c4d1b P1: sonst `host_not_in_rfc1918`).
        let own = |t: &dvhub_core::ports::RegisterTarget| {
            let p = num("/victron/port");
            let port = if p.is_finite() && (1.0..=65535.0).contains(&p) { p as u16 } else { 502 };
            matches!(cfg.pointer("/victron/host"), Some(Value::String(h)) if !h.is_empty() && h.eq_ignore_ascii_case(&t.host))
                && t.port == port
        };
        let mut req = req;
        if req.target.as_ref().is_some_and(own) {
            req.target = None;
        }
        // Der konfigurierte zweite Sungrow-WR gilt wie in Node ohne weitere Prüfung; freie Ziele bleiben auf das
        // Heimnetz beschränkt.
        let second = dvhub_drivers::sungrow::resolve_second_inverter(&cfg);
        let trusted = |t: &dvhub_core::ports::RegisterTarget| {
            second.enabled && second.host.eq_ignore_ascii_case(&t.host) && second.port == f64::from(t.port)
        };
        check_target(&req, req.target.as_ref().is_some_and(trusted))?;
        if let Some(t) = req.target.as_ref().filter(|t| !trusted(t) && classify_host(&t.host) == HostKind::Name) {
            // Ein Hostname gilt, wenn er auf eine Heimnetz-/Loopback-Adresse zeigt; gelesen wird unter dem
            // Namen, denselben nutzt der Schreibweg (und damit dieselbe Verbindung).
            let ok = match tokio::time::timeout(Duration::from_secs(3), tokio::net::lookup_host((t.host.as_str(), t.port))).await {
                Ok(Ok(addrs)) => any_home(&addrs.map(|a| a.ip()).collect::<Vec<_>>()),
                _ => false,
            };
            if !ok {
                return Err(rejected("host_not_in_rfc1918", Some(t.host.clone())));
            }
        }
        let dev_unit = num("/victron/unitId");
        let unit_id = req.unit_id.unwrap_or(if dev_unit.is_finite() && (0.0..=255.0).contains(&dev_unit) { dev_unit as u8 } else { 0 });
        let timeout_ms = req.timeout_ms.or_else(|| {
            let t = num("/victron/timeoutMs");
            (t.is_finite() && t > 0.0).then_some(t as u64)
        });
        let (reader, host, port) = match &req.target {
            Some(t) => (self.foreign_reader(&cfg), t.host.clone(), t.port),
            None => {
                let Some(r) = self.poller.0.read().ok().and_then(|g| g.clone()) else {
                    return Err(PortError::Unavailable("kein Modbus-Transport (Poller nicht gestartet oder MQTT)".into()));
                };
                let host = match cfg.pointer("/victron/host") {
                    Some(Value::String(h)) if !h.is_empty() => h.clone(),
                    _ => return Err(PortError::Unavailable("victron.host fehlt".into())),
                };
                let p = num("/victron/port");
                (r, host, if p.is_finite() && (1.0..=65535.0).contains(&p) { p as u16 } else { 502 })
            }
        };
        let rr = ReadRequest { host, port, unit_id, fc: req.fc, address: req.address, quantity: req.quantity, timeout_ms };
        reader.read(&rr).await.map_err(map_err)
    }
    /// Node `typeof transport.readPointSince === 'function'`: nur der MQTT-Transport kann einen Punkt zurücklesen.
    fn supports_point_read(&self) -> bool {
        self.mqtt.as_ref().is_some_and(|m| m.transport().is_some())
    }
    /// Node `transport.readPointSince(point, sinceMs)`: Wert, der frühestens nach `since_ms` empfangen wurde (sonst
    /// R/-Nachforderung und kurzes Warten, dann Fehler). Abweichung A-P05-MQTT-1: ohne monotone Marke des Schreibens
    /// (Node A24 `sinceMono`), es zählt die Wanduhr.
    async fn read_point_since(&self, point: &str, since_ms: i64) -> PortResult<f64> {
        let Some(t) = self.mqtt.as_ref().and_then(|m| m.transport()) else {
            return Err(PortError::Unavailable("kein MQTT-Transport".into()));
        };
        match t.read_point_since(point, since_ms, None).await {
            Ok((Some(v), _, _)) => Ok(v),
            Ok((None, _, _)) => Err(PortError::Other(format!("Kein Nach-Write-Wert empfangen für: {point}"))),
            Err(e) => Err(PortError::Other(e.to_string())),
        }
    }
    /// Node `transport.dropConnections()` (T-FREEZE, Einfrier-Wächter `dvhub-watch`): alle gepoolten Modbus-Sitzungen des
    /// Poll-Transports verwerfen, der nächste Takt baut neu auf. `Some(n)` = verworfene Sitzungen; `None`, wenn der
    /// Transport das nicht kann (MQTT – Node hat dort keine `dropConnections` – oder Poller nicht gestartet).
    /// Der fremde Lese-Client (`target: Some`) und der Schreib-Client des Tors bleiben unberührt (A-P05-29).
    /// Methode des Kern-Ports.
    fn drop_connections(&self) -> Option<usize> {
        let r = self.poller.0.read().ok().and_then(|g| g.clone())?;
        Some(r.drop_connections())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn hostnamen_gelten_nur_bei_heimnetz_adressen() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert!(any_home(&[ip("192.168.1.20"), ip("127.0.0.1")]));
        assert!(any_home(&[ip("2003:e1::20"), ip("192.168.178.20")]), "Fritzbox: öffentliche IPv6 neben der Heimnetz-Adresse");
        assert!(!any_home(&[ip("8.8.8.8")]));
        assert!(!any_home(&[]));
        let mut req = RegisterReadRequest { target: None, fc: 3, address: 0, quantity: 1, unit_id: None, timeout_ms: None };
        req.target = Some(dvhub_core::ports::RegisterTarget { host: "garage.local".into(), port: 502 });
        assert!(check(&req).is_ok(), "Hostnamen prüft erst die Auflösung");
        req.target = Some(dvhub_core::ports::RegisterTarget { host: "8.8.8.8".into(), port: 502 });
        assert!(check(&req).is_err());
    }
}

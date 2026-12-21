//! Modbus-Senke des Schreibtors: besitzt den einzigen [`ModbusWriter`] (Typgarantie, Fable R4 H2)
//! und liest für die Besitzprüfung über einen [`ModbusReader`] zurück.

use crate::{ReadBack, Sink, SinkError, WireOp};
use dvhub_config::profile::PointConf;
use dvhub_io::modbus::{ModbusError, ModbusReader, ModbusWriter};
use dvhub_record::write::EngValue;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Gerät des Transports (Node `modbusLegacySink(transport)`: der Transport kennt `endpoint(cfg)`), je Aufruf gelesen,
/// damit eine geänderte Konfig gilt. `None` = kein Gerät konfiguriert.
pub type Endpoint = std::sync::Arc<dyn Fn() -> Option<dvhub_config::profile::Conn> + Send + Sync>;

pub struct ModbusSink {
    writer: ModbusWriter,
    reader: ModbusReader,
    /// Rücklese-Punkte je (Gerät, Punkt), z. B. `inverter/gridSetpointW` → `points.gridSetpointW`.
    readback: BTreeMap<(String, String), PointConf>,
    endpoint: Option<Endpoint>,
}

impl ModbusSink {
    pub fn new(writer: ModbusWriter, reader: ModbusReader, readback: BTreeMap<(String, String), PointConf>) -> Self {
        Self { writer, reader, readback, endpoint: None }
    }

    /// Senke für den Roh-Register-Weg: eigener Client aus `opts`, ohne Rücklese-Punkte.
    pub fn legacy(endpoint: Endpoint, opts: &dvhub_io::modbus::ClientOptions) -> Self {
        let (reader, writer) = dvhub_io::modbus::ModbusClient::new(opts.clone()).split();
        Self::new(writer, reader, BTreeMap::new()).with_endpoint(endpoint)
    }

    /// Ziel für Writes ohne eigene Verbindung (WUNSCH-P06-8 Nr. 1: Akku-Aktuatoren schicken `LegacyWire` ohne Host an
    /// das Gerät des Pollers, `victron.host/port/unitId`). Host, Port, Unit und Zeitlimit des Writes gehen vor.
    #[must_use]
    pub fn with_endpoint(mut self, f: Endpoint) -> Self {
        self.endpoint = Some(f);
        self
    }
}

/// Roh-Register-Senken (WUNSCH-P03-5 Nr. 7, WUNSCH-P06-8 Nr. 1): je Name aus `devices` (z. B. Akku-Aktuatoren
/// `battery-<name>`) eine [`ModbusSink`] mit eigenem Client (eigene Sperrmarke: eine Änderung an einem Gerät entwertet
/// nur dessen Befehle) und dem [`Endpunkt`](Endpoint) für Writes ohne eigenes Ziel. `opts` bringt Rahmen (RTU über TCP),
/// Takt und den gemeinsamen Bus der Anlagen-Verbindung mit. Node `battery-actuator-host.js:99` hängt `modbusLegacySink(transport)` je Gerätename
/// genau einmal an; hier geschieht das beim Aufbau des Verteilers für alle bekannten Aktuatoren (gleiche Wirkung: ein
/// Gerät ohne Aktuator schreibt nie). Ein schon angeschlossener Name ist ein Verdrahtungsfehler.
pub fn attach_legacy_modbus<I, D>(
    router: &crate::sinks::SinkRouter,
    devices: I,
    endpoint: Endpoint,
    opts: &dvhub_io::modbus::ClientOptions,
) -> Result<usize, crate::sinks::AttachError>
where
    I: IntoIterator<Item = D>,
    D: AsRef<str>,
{
    let mut n = 0;
    for d in devices {
        router.attach(d.as_ref(), std::sync::Arc::new(ModbusSink::legacy(endpoint.clone(), opts)))?;
        n += 1;
    }
    Ok(n)
}

/// Transportfehler → Zustellung (H-6): nachweislich nicht gesendet → `notSent`; Modbus-Ausnahme nach
/// Code (01/02/03 `rejected`, sonst `unknown`, siehe [`crate::modbus_exception_delivery`]); alles nach
/// dem Senden (Zeitüberschreitung, Verbindung weg, falsche Quittung) → `unknown`.
pub fn classify(e: &ModbusError) -> SinkError {
    match e {
        _ if e.not_sent() => SinkError::NotSent(e.to_string()),
        ModbusError::Exception(code) => SinkError::ModbusException(*code),
        _ => SinkError::Unknown(e.to_string()),
    }
}

impl Sink for ModbusSink {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        let w = &op.wire;
        let ep = if w.host.is_none() { self.endpoint.as_ref().and_then(|f| f()) } else { None };
        let host = w.host.clone().or_else(|| ep.as_ref().and_then(|c| c.host.clone())).filter(|h| !h.is_empty());
        let (Some(host), Some(addr), Some(words)) = (host.as_deref(), w.address, w.values.as_ref()) else {
            return Err(SinkError::NotSent("Modbus-Ziel unvollständig".into()));
        };
        let deadline = op.remaining_ms.map(|ms| Instant::now() + Duration::from_millis(ms.max(0) as u64));
        let port = w.port.or(ep.as_ref().and_then(|c| c.port)).unwrap_or(502);
        let unit = w.unit_id.or(ep.as_ref().and_then(|c| c.unit_id)).unwrap_or(0);
        let timeout_ms = op.timeout_ms.or(ep.as_ref().and_then(|c| c.timeout_ms));
        // Ohne Wort nichts zu senden (Node: `modbus write multiple: empty values`, nachweislich nicht gesendet).
        let Some(&first) = words.first() else { return Err(SinkError::NotSent("modbus write multiple: empty values".into())) };
        let r = if w.fc == Some(5) {
            // FC 5 (Spule): ein Wort, 0 = aus (Node `mbWriteCoil({ value })`).
            self.writer.write_coil(host, port, unit, addr, first != 0, timeout_ms, deadline, op.generation).await
        } else if w.fc == Some(16) || words.len() > 1 {
            self.writer.write_multiple(host, port, unit, addr, words, timeout_ms, deadline, op.generation).await
        } else {
            self.writer.write_single(host, port, unit, addr, first, timeout_ms, deadline, op.generation).await
        };
        r.map_err(|e| classify(&e))
    }

    async fn read_back(&self, device: &str, point: &str) -> ReadBack {
        let Some(conf) = self.readback.get(&(device.to_string(), point.to_string())) else { return ReadBack::Unsupported };
        let Some(req) = dvhub_drivers::plan::point_request(conf) else { return ReadBack::Unsupported };
        match self.reader.read(&req).await {
            Ok(regs) => match dvhub_drivers::decode::point_from_regs(&regs, conf) {
                Some(v) => ReadBack::Value(EngValue::Number(v)),
                None => ReadBack::Failed("Rücklesung ohne Wert".into()),
            },
            Err(e) => ReadBack::Failed(e.to_string()),
        }
    }

    fn fence(&self) {
        self.writer.fence();
    }

    fn generation(&self) -> Option<u64> {
        Some(self.writer.generation())
    }

    /// Roh-Register-Weg (D.2): beide Modbus-Funktionen, der Aufruf kommt schon kodiert; `mqttWrite` nicht.
    fn legacy_offered(&self, _sink: &str, func: crate::LegacyFn) -> bool {
        func.is_modbus()
    }

    fn legacy_kind(&self, _sink: &str) -> Option<dvhub_record::write::TargetKind> {
        Some(dvhub_record::write::TargetKind::Modbus)
    }
}

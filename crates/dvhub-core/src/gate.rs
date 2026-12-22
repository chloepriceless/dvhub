//! Schreibtor als Objekt für alle Dienste (A12: geschrieben wird nur durchs Tor).
//!
//! `dvhub_gate::Gate<S, C>` ist generisch über Senke und Uhr. Die Dienste sehen es über den Trait [`GatePort`]
//! (objekt-sicher, `Arc<dyn GatePort>` = [`GateHandle`]). `dvhub-gate` baut die Senken (Modbus, MQTT, HTTP, EEBUS, OCPP)
//! und setzt das echte Tor beim Verdrahten ein; bis dahin – und in jedem Test ohne Tor – gilt [`ReadOnlyGate`]:
//! jede Schreibabsicht wird als `blocked_readonly` abgewiesen, nichts verlässt den Prozess (F2: 1.1-dev startet nur
//! lesend).

use async_trait::async_trait;
use dvhub_gate::{GateOp, HaltInfo, HaltReport, PointPolicy, PolicyError, ReleaseChange, ReleaseState, Sink, SubmitResult};
use dvhub_record::write::{Outcome, Tick};
use dvhub_types::Clock;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Lauf-Zulassung für Roh-Register-Pfade (Node `gate.admitLegacyRun(device, {inHalt})`).
///
/// Hält den Not-Halt-Stand am Laufeingang. `serial` vergibt das Tor; eine Zulassung, die das Tor nicht ausgegeben
/// hat, übergeht es (Node `issuedRuns`: „ein nachgebautes Objekt gilt nicht“).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyRun {
    pub device: String,
    pub halted: bool,
    /// Not-Halt-Zustand unlesbar → als Not-Halt behandelt.
    pub unknown: bool,
    /// Regel, nach der der Pfad im Not-Halt weiterläuft (`battery_actuator_release`, …); `None` = keine.
    pub in_halt: Option<String>,
    pub serial: u64,
}

/// Funktion eines Roh-Writes (Node `legacy.fn`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyFn {
    /// FC 16 (`writeRegisters`).
    WriteRegisters,
    /// FC 6 (`writeSingle`).
    WriteSingle,
    /// FC 5 (`mbWriteCoil`, Spule): `words` genau ein Wort, `0` = aus, sonst ein.
    WriteCoil,
    /// Node `mqttWrite(name, value)`: Name und Wert sind Punkt und Wert der Operation, die
    /// MQTT-Senke des Geräts kodiert Topic und Nutzlast. `address`/`words`/`unit` ohne Bedeutung ([`LegacyWire::mqtt`]).
    MqttWrite,
}

/// Draht-Teil einer Roh-Register-Absicht (Node `op.legacy = {fn, args: {address, words|value, unit}}` bzw.
/// `{fn: 'mqttWrite', args: [name, value]}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyWire {
    pub func: LegacyFn,
    /// Registeradresse wie Node (jede ganze Zahl): außerhalb 0…65535 kommt die Absicht am Tor an
    /// und scheitert dort wie Node im Transport (`ERR_OUT_OF_RANGE`, `unknown`).
    pub address: i64,
    /// Bei [`LegacyFn::WriteSingle`] genau ein Wort.
    pub words: Vec<u16>,
    pub unit: Option<u8>,
    /// Ziel des Pfads (Node `args: [{host, port, timeoutMs, …}]`), aus demselben Konfig-Stand wie Adresse und Wert. `None`
    /// = Verbindung aus der Richtlinie des Punkts, sonst Endpunkt der Senke.
    pub target: Option<LegacyTarget>,
}

/// Gegenstelle eines Roh-Register-Writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTarget {
    pub host: String,
    /// `None` = 502.
    pub port: Option<u16>,
    pub timeout_ms: Option<u64>,
}

impl LegacyTarget {
    /// Aus einem Block mit `host`, `port`, `timeoutMs` (Register-Konfig, `args` eines Pfads); ohne Host `None`.
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        use dvhub_config::js::{to_js_string, to_number, truthy};
        let host = v.get("host").filter(|h| truthy(Some(h))).map(|h| to_js_string(Some(h)))?;
        let int = |k: &str| v.get(k).filter(|x| !x.is_null()).map(|x| to_number(Some(x))).filter(|x| x.is_finite() && *x > 0.0);
        Some(Self {
            host,
            port: int("port").filter(|p| p.fract() == 0.0 && *p <= 65535.0).map(|p| p as u16),
            timeout_ms: int("timeoutMs").map(|t| t as u64),
        })
    }
}

impl LegacyWire {
    /// MQTT-Roh-Write (Node `legacy = { sink, fn: 'mqttWrite', args: [op.point, op.value] }`).
    pub fn mqtt() -> Self {
        Self { func: LegacyFn::MqttWrite, address: 0, words: Vec::new(), unit: None, target: None }
    }
}

/// Der MQTT-Transport von `dvhub-read` (`ctx.ports.mqtt_transport`) als Publisher der MQTT-Senke des Tors (`dvhub`:
/// „MQTT-Schreiben über `MqttTransportPort::publish`“). Liest den Platz je Aufruf, damit eine später eingesetzte
/// Umsetzung gilt. Ausgang wie Node `transport-mqtt.js` `mqttWrite`: übergeben ohne Quittung (`no_ack`); Lese-Modus
/// des Transports (`Err((true, …))`) → nicht gesendet; sonst `unknown`.
pub struct MqttPortPublisher {
    port: crate::Slot<dyn crate::ports::MqttTransportPort>,
}

impl MqttPortPublisher {
    pub fn new(port: crate::Slot<dyn crate::ports::MqttTransportPort>) -> Self {
        Self { port }
    }
}

impl dvhub_gate::sinks::mqtt::MqttPublisher for MqttPortPublisher {
    fn push_only(&self) -> bool {
        self.port.get().push_only()
    }
    fn connected(&self) -> bool {
        self.port.get().connected()
    }
    fn publish<'a>(
        &'a self,
        topic: &'a str,
        payload: Vec<u8>,
        qos: u8,
    ) -> dvhub_gate::sinks::BoxFut<'a, Result<dvhub_gate::sinks::mqtt::PublishAck, dvhub_gate::sinks::mqtt::PublishError>> {
        use dvhub_gate::sinks::mqtt::{PublishAck, PublishError};
        let port = self.port.get();
        Box::pin(async move {
            match port.publish(topic, payload, qos).await {
                Ok(()) => Ok(PublishAck { acked: false }),
                Err((true, text)) => Err(PublishError::ReadOnly(text)),
                Err((false, text)) => Err(PublishError::Other(text)),
            }
        })
    }
}

/// Ergebnis „Roh-Register-Weg noch nicht im Rust-Tor“ (Nachzug `dvhub-gate`, Node `services/gate/legacy.js` +
/// `admitLegacyRun`/`submit(op, {run})` in `services/gate/index.js`).
fn legacy_not_ported(op: &GateOp) -> SubmitResult {
    SubmitResult {
        op_id: format!("legacy-{}-{}-{}", op.device, op.point, op.step),
        outcome: Outcome::BlockedGate,
        delivery: None,
        detail: Some("legacy_not_ported".into()),
        blocked_by: Some("legacy"),
        reason: Some("Roh-Register-Weg im Rust-Tor noch nicht portiert (P03)".into()),
        exception_code: None,
        error: None,
    }
}

/// Was Dienste vom Tor brauchen.
#[async_trait]
pub trait GatePort: Send + Sync {
    /// Eine Schreibabsicht einreichen (Vorprüfungen, Besitz, Senke, Ereignis `dvhub.write/2`).
    async fn submit(&self, op: GateOp) -> SubmitResult;
    /// Not-Halt aktiv („als ob die Kiste aus ist“).
    fn is_halted(&self) -> bool;
    /// Nur-Lesen erzwungen.
    fn is_read_only(&self) -> bool;
    /// Nur-Lesen nachträglich erzwingen (kann nur verschärfen).
    fn force_read_only(&self);
    async fn halt_info(&self) -> Option<HaltInfo>;
    async fn alarms(&self) -> Vec<String>;
    /// Sofort sperren, ohne zu warten (vor Datei- und Protokollarbeit des Not-Halts); danach folgt [`Self::enter_halt`].
    /// Vorgabe (Test-Doubles): nichts, der Eintritt folgt ohnehin.
    fn engage_halt(&self) {}
    /// Jemand drückt Not-Halt: sofort sperren und den Druck zählen ([`Self::halt_presses`]), auch wenn schon gesperrt ist.
    /// Wartet auf nichts. Vorgabe (Test-Doubles): nur sperren.
    fn request_halt(&self) {
        self.engage_halt();
    }
    /// Zahl der Not-Halt-Drücke in diesem Prozess. Ein Befehl mit kleinerer Zahl ist älter als der letzte Druck.
    fn halt_presses(&self) -> u64 {
        0
    }
    /// Aufheben, außer es kam seit dem Stand `presses` ein weiterer Druck (dann `false`, das Tor bleibt zu). Vorgabe
    /// (Test-Doubles): wie [`Self::resume`].
    async fn resume_if(&self, by: &str, _presses: u64) -> bool {
        self.resume(by).await
    }
    /// Kennung des laufenden Not-Halts: je Eintritt eine andere, auch bei zurückgestellter Uhr. Vorgabe (Test-Doubles):
    /// sein Beginn.
    async fn halt_generation(&self) -> u64 {
        self.halt_info().await.map_or(0, |h| h.at_ms.unsigned_abs())
    }
    /// Not-Halt eintreten: DVhub-eigene Vorgaben einmal zurück, dann keine Writes.
    async fn enter_halt(&self, by: &str, tick: Tick) -> HaltReport;
    /// Not-Halt aufheben; `false`, wenn nicht aktiv.
    async fn resume(&self, by: &str) -> bool;
    /// Richtlinien eines Geräts ersetzen (Node `gate.setDevicePolicies`; Treiber, die ihre Punkte selbst liefern).
    /// Vorgabe (Test-Doubles): nichts gemerkt, nur ein leerer Gerätename wird abgelehnt.
    async fn set_device_policies(&self, device: &str, _points: BTreeMap<String, PointPolicy>) -> Result<(), PolicyError> {
        if device.is_empty() { Err(PolicyError::EmptyDevice) } else { Ok(()) }
    }
    /// Schreibfreigabe eines Geräts melden (Node `gate.setRelease`). Vorgabe: nichts geändert.
    fn set_release(&self, _device: &str, _state: ReleaseState) -> ReleaseChange {
        ReleaseChange { changed: false, generation: 0 }
    }
    /// Lauf-Zulassung für einen Roh-Register-Pfad (Node `admitLegacyRun`). Vorgabe: Not-Halt-Stand von jetzt,
    /// `serial` 0 (vom Tor nicht ausgegeben).
    fn admit_legacy_run(&self, device: &str, in_halt: Option<&str>) -> LegacyRun {
        LegacyRun {
            device: device.to_string(),
            halted: self.is_halted(),
            unknown: false,
            in_halt: in_halt.filter(|s| !s.is_empty()).map(str::to_string),
            serial: 0,
        }
    }
    /// Roh-Register-Absicht einreichen (Node `submit({...op, legacy}, {run})`). Das echte Tor leitet weiter
    /// (`dvhub_gate::Gate::submit_legacy`); Vorgabe für Test-Doubles: abgewiesen (`blocked_gate`, `legacy_not_ported`) –
    /// nichts geht auf den Draht.
    async fn submit_legacy(&self, op: GateOp, _wire: LegacyWire, _run: Option<&LegacyRun>) -> SubmitResult {
        legacy_not_ported(&op)
    }
    /// Freier Schreibweg (Wallbox über HTTP/Spule/WebSocket/OCPP/EEBUS): das Tor prüft wie beim
    /// Roh-Register-Weg und ruft danach `call.send` des Pfads ([`dvhub_gate::Gate::submit_raw`]). Vorgabe wie
    /// [`Self::submit_legacy`]: nicht gesendet.
    async fn submit_raw(&self, op: GateOp, _call: dvhub_gate::RawCall, _run: Option<&LegacyRun>) -> SubmitResult {
        legacy_not_ported(&op)
    }
}

/// Das Tor, wie Dienste es halten.
pub type GateHandle = Arc<dyn GatePort>;

#[async_trait]
impl<S: Sink, C: Clock + 'static> GatePort for dvhub_gate::Gate<S, C> {
    async fn submit(&self, op: GateOp) -> SubmitResult {
        dvhub_gate::Gate::submit(self, op).await
    }
    fn is_halted(&self) -> bool {
        dvhub_gate::Gate::is_halted(self)
    }
    fn is_read_only(&self) -> bool {
        dvhub_gate::Gate::is_read_only(self)
    }
    fn force_read_only(&self) {
        dvhub_gate::Gate::force_read_only(self);
    }
    async fn halt_info(&self) -> Option<HaltInfo> {
        dvhub_gate::Gate::halt_info(self).await
    }
    async fn alarms(&self) -> Vec<String> {
        dvhub_gate::Gate::alarms(self).await
    }
    fn engage_halt(&self) {
        dvhub_gate::Gate::engage_halt(self);
    }
    fn request_halt(&self) {
        dvhub_gate::Gate::request_halt(self);
    }
    fn halt_presses(&self) -> u64 {
        dvhub_gate::Gate::halt_presses(self)
    }
    async fn resume_if(&self, by: &str, presses: u64) -> bool {
        dvhub_gate::Gate::resume_if(self, by, Some(presses)).await
    }
    async fn halt_generation(&self) -> u64 {
        dvhub_gate::Gate::halt_generation(self)
    }
    async fn enter_halt(&self, by: &str, tick: Tick) -> HaltReport {
        dvhub_gate::Gate::enter_halt(self, by, tick).await
    }
    async fn resume(&self, by: &str) -> bool {
        dvhub_gate::Gate::resume(self, by).await
    }
    async fn set_device_policies(&self, device: &str, points: BTreeMap<String, PointPolicy>) -> Result<(), PolicyError> {
        dvhub_gate::Gate::set_device_policies(self, device, points).await
    }
    fn set_release(&self, device: &str, state: ReleaseState) -> ReleaseChange {
        dvhub_gate::Gate::set_release(self, device, state)
    }
    /// Roh-Register-Weg (`dvhub-gate`-Nachzug): Zulassung vom Tor. Ein leerer Gerätename (Node `TypeError`) ergibt eine
    /// Zulassung, die das Tor nie ausgegeben hat (`serial` 0) – sie wird übergangen.
    fn admit_legacy_run(&self, device: &str, in_halt: Option<&str>) -> LegacyRun {
        match dvhub_gate::Gate::admit_legacy_run(self, device, in_halt) {
            Ok(r) => LegacyRun { device: r.device, halted: r.halted, unknown: r.unknown, in_halt: r.in_halt, serial: r.serial },
            Err(_) => LegacyRun { device: String::new(), halted: self.is_halted(), unknown: false, in_halt: None, serial: 0 },
        }
    }
    /// Roh-Register-Weg (`dvhub-gate`-Nachzug, Node `submit({...op, legacy}, {run})`): Senke = Gerät der Operation; Host, Port
    /// und Zeitlimit nennt der Pfad ([`LegacyWire::target`]), sonst die Richtlinie des Punkts (`write.conn`).
    async fn submit_legacy(&self, op: GateOp, wire: LegacyWire, run: Option<&LegacyRun>) -> SubmitResult {
        let call = dvhub_gate::LegacyCall {
            sink: op.device.clone(),
            func: match wire.func {
                LegacyFn::WriteSingle => dvhub_gate::LegacyFn::WriteSingle,
                LegacyFn::WriteRegisters => dvhub_gate::LegacyFn::WriteRegisters,
                LegacyFn::WriteCoil => dvhub_gate::LegacyFn::WriteCoil,
                LegacyFn::MqttWrite => dvhub_gate::LegacyFn::MqttWrite,
            },
            host: wire.target.as_ref().map(|t| t.host.clone()),
            port: wire.target.as_ref().and_then(|t| t.port),
            unit_id: wire.unit,
            address: wire.address,
            words: wire.words,
            timeout_ms: wire.target.as_ref().and_then(|t| t.timeout_ms),
        };
        let run = run.map(|r| dvhub_gate::LegacyRun {
            device: r.device.clone(),
            halted: r.halted,
            unknown: r.unknown,
            in_halt: r.in_halt.clone(),
            serial: r.serial,
        });
        dvhub_gate::Gate::submit_legacy(self, op, call, run.as_ref()).await
    }
    async fn submit_raw(&self, op: GateOp, call: dvhub_gate::RawCall, run: Option<&LegacyRun>) -> SubmitResult {
        let run = run.map(|r| dvhub_gate::LegacyRun {
            device: r.device.clone(),
            halted: r.halted,
            unknown: r.unknown,
            in_halt: r.in_halt.clone(),
            serial: r.serial,
        });
        dvhub_gate::Gate::submit_raw(self, op, call, run.as_ref()).await
    }
}

/// Tor ohne Senken: weist jede Schreibabsicht als `blocked_readonly` ab. Not-Halt wird nur vermerkt.
pub struct ReadOnlyGate {
    why: String,
    halted: std::sync::atomic::AtomicBool,
    halt_seq: std::sync::atomic::AtomicU64,
    /// Not-Halt-Drücke; die Sperre macht Vergleich und Aufheben unteilbar.
    presses: std::sync::Mutex<u64>,
}

impl ReadOnlyGate {
    pub fn new(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            halted: std::sync::atomic::AtomicBool::new(false),
            halt_seq: std::sync::atomic::AtomicU64::new(0),
            presses: std::sync::Mutex::new(0),
        }
    }
    fn presses(&self) -> std::sync::MutexGuard<'_, u64> {
        self.presses.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// `true` = Übergang.
    fn engage(&self) -> bool {
        let entered = !self.halted.swap(true, std::sync::atomic::Ordering::SeqCst);
        if entered {
            self.halt_seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        entered
    }
}

#[async_trait]
impl GatePort for ReadOnlyGate {
    async fn submit(&self, op: GateOp) -> SubmitResult {
        SubmitResult {
            op_id: format!("ro-{}-{}-{}", op.device, op.point, op.step),
            outcome: Outcome::BlockedReadonly,
            delivery: None,
            detail: Some("read_only".into()),
            blocked_by: Some("readonly"),
            reason: Some(self.why.clone()),
            exception_code: None,
            error: None,
        }
    }
    fn is_halted(&self) -> bool {
        self.halted.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn force_read_only(&self) {}
    async fn halt_info(&self) -> Option<HaltInfo> {
        None
    }
    async fn alarms(&self) -> Vec<String> {
        Vec::new()
    }
    async fn halt_generation(&self) -> u64 {
        self.halt_seq.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn engage_halt(&self) {
        self.engage();
    }
    fn request_halt(&self) {
        let mut p = self.presses();
        *p += 1;
        self.engage();
    }
    fn halt_presses(&self) -> u64 {
        *self.presses()
    }
    async fn resume_if(&self, _by: &str, presses: u64) -> bool {
        let p = self.presses();
        *p == presses && self.halted.swap(false, std::sync::atomic::Ordering::SeqCst)
    }
    async fn enter_halt(&self, _by: &str, _tick: Tick) -> HaltReport {
        HaltReport { already_halted: !self.engage(), results: Vec::new() }
    }
    async fn resume(&self, _by: &str) -> bool {
        self.halted.swap(false, std::sync::atomic::Ordering::SeqCst)
    }
    async fn submit_legacy(&self, op: GateOp, _wire: LegacyWire, _run: Option<&LegacyRun>) -> SubmitResult {
        GatePort::submit(self, op).await
    }
    async fn submit_raw(&self, op: GateOp, _call: dvhub_gate::RawCall, _run: Option<&LegacyRun>) -> SubmitResult {
        GatePort::submit(self, op).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvhub_record::write::{EngValue, Kind, Loop};

    fn op() -> GateOp {
        GateOp {
            device: "victron".into(),
            point: "gridSetpointW".into(),
            value: EngValue::Number(100.0),
            requested: None,
            source: "test".into(),
            kind: Kind::Write,
            action: dvhub_gate::Action::Command,
            lease: None,
            constraints: dvhub_gate::ConstraintSet::default(),
            valid_until_ms: None,
            tick: Tick { loop_: Loop::Event, seq: 1 },
            step: 0,
            rule_id: None,
            confirmed_by: None,
        }
    }

    #[tokio::test]
    async fn nur_lese_tor_weist_ab() {
        let g: GateHandle = Arc::new(ReadOnlyGate::new("1.1-dev nur lesend"));
        let r = g.submit(op()).await;
        assert_eq!(r.outcome, Outcome::BlockedReadonly);
        assert!(!r.possibly_effective());
        assert!(g.is_read_only());
        assert!(!g.enter_halt("test", Tick { loop_: Loop::Event, seq: 1 }).await.already_halted);
        assert!(g.is_halted());
        assert!(g.resume("test").await);
        assert!(!g.is_halted());
    }

    #[tokio::test]
    async fn roh_register_weg_bleibt_zu() {
        let wire = LegacyWire { func: LegacyFn::WriteRegisters, address: 40_000, words: vec![1, 2], unit: Some(1), target: None };
        // Nur-Lesen-Tor: wie jede Absicht `blocked_readonly`.
        let g: GateHandle = Arc::new(ReadOnlyGate::new("1.1-dev nur lesend"));
        let run = g.admit_legacy_run("battery-goodwe", Some(""));
        assert_eq!((run.halted, run.in_halt.as_deref(), run.serial), (false, None, 0));
        let r = g.submit_legacy(op(), wire.clone(), Some(&run)).await;
        assert_eq!(r.outcome, Outcome::BlockedReadonly);
        assert_eq!(g.set_device_policies("", BTreeMap::new()).await, Err(PolicyError::EmptyDevice));
        assert!(!g.set_release("battery-goodwe", ReleaseState::Open).changed);
        // Vorgabe des Traits (Test-Doubles): `blocked_gate`, nichts auf dem Draht.
        let r = legacy_not_ported(&op());
        assert_eq!((r.outcome, r.detail.as_deref(), r.delivery.is_none()), (Outcome::BlockedGate, Some("legacy_not_ported"), true));
    }

    /// Echtes Tor hinter `GatePort`: Zulassung und Roh-Write kommen an (`dvhub-gate`-Nachzug), Host aus der Richtlinie.
    #[tokio::test]
    async fn echtes_tor_leitet_roh_register_weg_weiter() {
        use dvhub_gate::{EventOut, ReadBack, Settings, SinkError, WireOp};
        #[derive(Default)]
        struct Rec(std::sync::Mutex<Vec<WireOp>>);
        impl Sink for Rec {
            async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
                self.0.lock().expect("lock").push(op.clone());
                Ok(())
            }
            async fn read_back(&self, _: &str, _: &str) -> ReadBack {
                ReadBack::Unsupported
            }
            fn legacy_offered(&self, _: &str, _: dvhub_gate::LegacyFn) -> bool {
                true
            }
        }
        struct Leer;
        impl EventOut for Leer {
            fn emit(&self, _: &dvhub_record::write::WriteEvent) {}
        }
        let mut pol = dvhub_gate::sungrow_policies();
        let mut p = pol.get(dvhub_gate::SUNGROW_MASTER, "emsCmd").cloned().expect("pol");
        p.write = Some(serde_json::from_value(serde_json::json!({ "host": "192.0.2.9", "port": 502, "unitId": 1 })).expect("conf"));
        pol.insert(dvhub_gate::SUNGROW_MASTER, "emsCmd", p);
        let rec = Arc::new(Rec::default());
        let settings = Settings {
            implementation: dvhub_record::write::Impl::Rust,
            mode: dvhub_record::write::Mode::Live,
            read_only: false,
            released: [dvhub_gate::TargetClass::BatteryGrid].into_iter().collect(),
            state_path: None,
            config_rev: None,
            license_pro: false,
        };
        let gate = dvhub_gate::Gate::new(rec.clone(), dvhub_types::FakeClock::new(1), Arc::new(Leer), settings, pol);
        let g: GateHandle = Arc::new(gate);
        g.set_release(dvhub_gate::SUNGROW_MASTER, ReleaseState::Open);
        let run = g.admit_legacy_run(dvhub_gate::SUNGROW_MASTER, None);
        assert!(run.serial > 0 && !run.halted);
        assert_eq!(g.admit_legacy_run("", None).serial, 0);
        let o = GateOp { device: dvhub_gate::SUNGROW_MASTER.into(), point: "emsCmd".into(), value: EngValue::Number(204.0), ..op() };
        let wire = LegacyWire { func: LegacyFn::WriteSingle, address: 13050, words: vec![204], unit: None, target: None };
        let r = g.submit_legacy(o, wire, Some(&run)).await;
        assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
        let w = rec.0.lock().expect("lock").clone();
        assert_eq!(w.len(), 1);
        assert_eq!(
            (w[0].wire.host.as_deref(), w[0].wire.address, w[0].wire.values.clone(), w[0].wire.fc),
            (Some("192.0.2.9"), Some(13050), Some(vec![204]), Some(6))
        );
    }

    /// Roh-Weg über MQTT durch den Port des Transports
    /// (`MqttTransportPort::publish`), ohne Lease; Adresse über 16 Bit wird eine Absicht am Tor und scheitert wie Node.
    #[tokio::test]
    async fn mqtt_roh_weg_ueber_den_transport_port_und_adresse_ueber_16_bit() {
        use crate::ports::MqttTransportPort;
        use dvhub_gate::sinks::SinkRouter;
        use dvhub_gate::sinks::mqtt::{MqttSchema, MqttSink};
        use dvhub_gate::{EventOut, NeutralPolicy, PointPolicy, Policies, Settings, TargetClass};
        use dvhub_record::write::TargetKind;
        #[derive(Default)]
        struct Port {
            log: std::sync::Mutex<Vec<String>>,
            lese_modus: std::sync::atomic::AtomicBool,
        }
        #[async_trait]
        impl MqttTransportPort for Port {
            fn connected(&self) -> bool {
                true
            }
            async fn publish(&self, topic: &str, payload: Vec<u8>, qos: u8) -> Result<(), (bool, String)> {
                if self.lese_modus.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err((true, "Schreibzugriff im Lese-Modus abgelehnt (MQTT W/x)".into()));
                }
                self.log.lock().expect("lock").push(format!("{topic} {} q{qos}", String::from_utf8_lossy(&payload)));
                Ok(())
            }
        }
        struct Leer;
        impl EventOut for Leer {
            fn emit(&self, _: &dvhub_record::write::WriteEvent) {}
        }
        #[derive(Default)]
        struct ModbusFake(std::sync::Mutex<usize>);
        impl Sink for ModbusFake {
            async fn write(&self, _: &dvhub_gate::WireOp) -> Result<(), dvhub_gate::SinkError> {
                *self.0.lock().expect("lock") += 1;
                Ok(())
            }
            async fn read_back(&self, _: &str, _: &str) -> dvhub_gate::ReadBack {
                dvhub_gate::ReadBack::Unsupported
            }
            fn legacy_offered(&self, _: &str, f: dvhub_gate::LegacyFn) -> bool {
                f.is_modbus()
            }
        }
        let port = Arc::new(Port::default());
        let slot: crate::Slot<dyn MqttTransportPort> = crate::Slot::new(Arc::new(crate::ports::NoMqttTransport));
        let router = Arc::new(SinkRouter::new());
        let publisher = Arc::new(MqttPortPublisher::new(slot.clone()));
        router.attach("inverter", Arc::new(MqttSink::new(MqttSchema::Venus { portal_id: "c0ffee".into() }, 0, publisher))).expect("attach");
        let modbus = Arc::new(ModbusFake::default());
        router.attach("modbus", modbus.clone()).expect("attach");
        let mut pol = Policies::default();
        let p = |kind| PointPolicy {
            class: TargetClass::BatteryGrid,
            resource: "batteryControl".into(),
            order: dvhub_gate::DEFAULT_ORDER,
            neutral: NeutralPolicy::Never,
            tolerance: 0.5,
            unit: None,
            target_kind: kind,
            write: None,
            floor: false,
        };
        pol.insert("inverter", "gridSetpointW", p(TargetKind::Mqtt));
        pol.insert("modbus", "minSocPct", p(TargetKind::Modbus));
        let settings = Settings {
            implementation: dvhub_record::write::Impl::Rust,
            mode: dvhub_record::write::Mode::Live,
            read_only: false,
            released: [TargetClass::BatteryGrid].into_iter().collect(),
            state_path: None,
            config_rev: None,
            license_pro: false,
        };
        let g: GateHandle = Arc::new(dvhub_gate::Gate::new(router.clone(), dvhub_types::FakeClock::new(1), Arc::new(Leer), settings, pol));
        g.set_release("inverter", ReleaseState::Open);
        g.set_release("modbus", ReleaseState::Open);
        let o = GateOp { device: "inverter".into(), value: EngValue::Number(-700.0), ..op() };
        // Port noch nicht eingesetzt: Leer-Umsetzung „nicht verbunden“ → unknown wie Node `MQTT nicht verbunden`.
        let r = g.submit_legacy(o.clone(), LegacyWire::mqtt(), None).await;
        assert_eq!((r.outcome, r.delivery), (Outcome::Error, Some(dvhub_gate::Delivery::Unknown)), "{r:?}");
        slot.install(port.clone());
        let run = g.admit_legacy_run("inverter", None);
        let r = g.submit_legacy(o.clone(), LegacyWire::mqtt(), Some(&run)).await;
        assert_eq!(
            (r.outcome, r.delivery, r.detail.as_deref()),
            (Outcome::Ok, Some(dvhub_gate::Delivery::Unknown), Some("no_ack")),
            "{r:?}"
        );
        assert_eq!(
            port.log.lock().expect("lock").clone(),
            vec![r#"W/c0ffee/settings/0/Settings/CGwacs/AcPowerSetPoint {"value":-700} q0"#.to_string()]
        );
        // Lese-Modus des Transports: nicht gesendet.
        port.lese_modus.store(true, std::sync::atomic::Ordering::SeqCst);
        let r = g.submit_legacy(o, LegacyWire::mqtt(), Some(&run)).await;
        assert_eq!((r.outcome, r.delivery), (Outcome::Error, Some(dvhub_gate::Delivery::NotSent)), "{r:?}");
        // Adresse 70000: Absicht am Tor, Fehler wie Node im Transport.
        let o2 = GateOp { device: "modbus".into(), point: "minSocPct".into(), value: EngValue::Number(25.0), ..op() };
        let wire = LegacyWire { func: LegacyFn::WriteSingle, address: 70_000, words: vec![250], unit: Some(100), target: None };
        let r = g.submit_legacy(o2, wire, None).await;
        assert_eq!((r.outcome, r.delivery), (Outcome::Error, Some(dvhub_gate::Delivery::Unknown)), "{r:?}");
        assert_eq!(r.error.as_deref(), Some("The value of \"value\" is out of range. It must be >= 0 and <= 65535. Received 70000"));
        assert_eq!(*modbus.0.lock().expect("lock"), 0, "nichts auf dem Draht");
    }

    /// Freier Schreibweg hinter `GatePort` – Nur-Lese-Tor ruft den Treiber nie, das echte Tor danach.
    #[tokio::test]
    async fn freier_schreibweg_hinter_gateport() {
        use dvhub_gate::{
            EventOut, NeutralPolicy, PointPolicy, Policies, RawCall, ReadBack, Settings, SinkAck, SinkError, TargetClass, WireOp,
        };
        use dvhub_record::write::{TargetKind, Wire};
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Leer;
        impl EventOut for Leer {
            fn emit(&self, _: &dvhub_record::write::WriteEvent) {}
        }
        struct KeineSenke;
        impl Sink for KeineSenke {
            async fn write(&self, _: &WireOp) -> Result<(), SinkError> {
                Err(SinkError::NotSent("keine".into()))
            }
            async fn read_back(&self, _: &str, _: &str) -> ReadBack {
                ReadBack::Unsupported
            }
        }
        let n = Arc::new(AtomicUsize::new(0));
        let call = |n: &Arc<AtomicUsize>| {
            let n = n.clone();
            RawCall {
                kind: TargetKind::Http,
                wire: Wire { url: Some("http://192.0.2.30/set".into()), ..Wire::default() },
                send: Box::new(move || -> dvhub_gate::sinks::BoxFut<'static, Result<SinkAck, SinkError>> {
                    Box::pin(async move {
                        n.fetch_add(1, Ordering::SeqCst);
                        Ok(SinkAck::acked())
                    })
                }),
            }
        };
        let o = GateOp { device: "wallbox".into(), point: "currentA".into(), value: EngValue::Number(16.0), ..op() };
        let ro: GateHandle = Arc::new(ReadOnlyGate::new("test"));
        assert_eq!(ro.submit_raw(o.clone(), call(&n), None).await.outcome, Outcome::BlockedReadonly);
        assert_eq!(n.load(Ordering::SeqCst), 0);
        let mut pol = Policies::default();
        pol.insert(
            "wallbox",
            "currentA",
            PointPolicy {
                class: TargetClass::Wallbox,
                resource: "wallboxCurrent".into(),
                order: dvhub_gate::DEFAULT_ORDER,
                neutral: NeutralPolicy::Never,
                tolerance: 0.5,
                unit: None,
                target_kind: TargetKind::Http,
                write: None,
                floor: false,
            },
        );
        let settings = Settings {
            implementation: dvhub_record::write::Impl::Rust,
            mode: dvhub_record::write::Mode::Live,
            read_only: false,
            released: [TargetClass::Wallbox].into_iter().collect(),
            state_path: None,
            config_rev: None,
            license_pro: false,
        };
        let g: GateHandle = Arc::new(dvhub_gate::Gate::new(KeineSenke, dvhub_types::FakeClock::new(1), Arc::new(Leer), settings, pol));
        g.set_release("wallbox", ReleaseState::Open);
        let r = g.submit_raw(o.clone(), call(&n), None).await;
        assert_eq!((r.outcome, r.delivery), (Outcome::Ok, Some(dvhub_gate::Delivery::Acked)), "{r:?}");
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert!(!g.enter_halt("test", Tick { loop_: Loop::Event, seq: 2 }).await.already_halted);
        assert_eq!(g.submit_raw(o, call(&n), None).await.outcome, Outcome::BlockedNothalt);
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }
}

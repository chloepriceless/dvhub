//! Roh-Register-Weg (Legacy-Modus, VCL-Vertrag v6 D.2): Node `services/gate/legacy.js` und die Legacy-Zweige von
//! `services/gate/index.js` (`admitLegacyRun`, `submit(op, { run })`) @84694cce.
//!
//! Ein Bestandspfad (Sungrow-EMS, Akku-Aktoren, Spitzenkappung …) hat seinen Modbus-Aufruf schon kodiert und reicht
//! ihn als [`LegacyCall`] ein. Das Tor prüft die Vorprüfungen in derselben Reihenfolge wie für Vertragsoperationen,
//! mit den Legacy-Regeln von Node:
//!
//! * **1 halt** – mit Lauf-Zulassung ([`Gate::admit_legacy_run`]) urteilt das Tor mit dem Not-Halt-Stand am
//!   Laufeingang. Im Not-Halt zugelassener Lauf mit Regel (`in_halt`): alles außer `command` und `keepalive` geht
//!   durch (H-8: `never`-Punkte nie als Rücknahme). `haltNeutralize` ist im Legacy-Modus auch außerhalb des
//!   Not-Halts erlaubt (der Pfad entscheidet wie heute, wann er zurücknimmt), aber nur als Literal Richtung
//!   Grundzustand. Ein außerhalb des Not-Halts zugelassener Lauf schreibt zu Ende (keine Sperrmarke im Tor).
//! * **6 lease** – keine Lease-Pflicht, kein Eigentumsbeleg für `haltNeutralize`.
//! * **8 unchanged** – entfällt: der Pfad behält Schreib-Cache und Rücklesung (D.2).
//!
//! Danach geht der Aufruf unverändert an die Senke `call.sink` (Node `sinks[legacy.sink].legacy[legacy.fn]`); bietet
//! sie die Funktion nicht an, `blocked_gate`/`no_sink`. Legacy-Operationen werden nicht eingereiht (Node: „der Pfad
//! ruft heute direkt, die Reihenfolge auf dem Draht soll gleich bleiben“) und nicht ins Besitz-Register eingetragen
//! (Abweichung P03-12: das Rust-Tor fährt im Not-Halt einen eigenen Durchgang über das Register – den gibt es in Node
//! nicht; im Legacy-Modus nimmt der Pfad selbst zurück).

use crate::{
    Action, Delivery, Gate, GateOp, NeutralPolicy, PointPolicy, PolicyError, ReleaseState, Sink, SubmitResult, Verdict, WireOp, verdict,
};
use crate::{EvCtx, Outcome};
use dvhub_record::write::{Layer, Mode, Target, TargetKind, Trust, Wire};
use dvhub_types::Clock;
use std::sync::atomic::Ordering;

/// Höchstzahl gemerkter Lauf-Zulassungen. Node merkt sie in einer `WeakSet` (bis der Pfad sie fallen lässt); Rust
/// kennt das Ende einer Zulassung nicht und vergisst die ältesten. Eine vergessene Zulassung wird übergangen – das
/// Tor urteilt dann wie ohne Zulassung, also strenger (Abweichung P03-13).
pub const LEGACY_RUNS_KEPT: usize = 4096;

/// Funktion eines Roh-Writes (Node `legacy.fn`): Modbus FC 6/16 oder `mqttWrite` (WUNSCH-P02-4 Nr. 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LegacyFn {
    /// FC 6, Node `mbWriteSingle`.
    WriteSingle,
    /// FC 16, Node `mbWriteMultiple`.
    WriteRegisters,
    /// FC 5, Node `mbWriteCoil` (Phoenix EV Charge Control, WUNSCH-P08-1): ein Wort, `0` = aus, sonst ein.
    WriteCoil,
    /// Node `mqttWrite(name, value)` des WR-Transports (`inverterLegacySink`): Name = Punkt der Operation, Wert = ihr
    /// Wert (Node reicht an allen drei Aufrufstellen genau diese beiden durch). Die Senke kodiert Topic und Nutzlast.
    MqttWrite,
}

impl LegacyFn {
    /// Modbus-Funktionscode; `None` für MQTT.
    pub fn fc(self) -> Option<u8> {
        match self {
            Self::WriteSingle => Some(6),
            Self::WriteRegisters => Some(16),
            Self::WriteCoil => Some(5),
            Self::MqttWrite => None,
        }
    }

    /// Name der Senken-Funktion in Node.
    pub fn node_name(self) -> &'static str {
        match self {
            Self::WriteSingle => "mbWriteSingle",
            Self::WriteRegisters => "mbWriteMultiple",
            Self::WriteCoil => "mbWriteCoil",
            Self::MqttWrite => "mqttWrite",
        }
    }

    pub fn from_node_name(s: &str) -> Option<Self> {
        match s {
            "mbWriteSingle" => Some(Self::WriteSingle),
            "mbWriteMultiple" => Some(Self::WriteRegisters),
            "mbWriteCoil" => Some(Self::WriteCoil),
            "mqttWrite" => Some(Self::MqttWrite),
            _ => None,
        }
    }

    pub fn is_modbus(self) -> bool {
        self.fc().is_some()
    }
}

/// Ein schon kodierter Modbus-Aufruf (Node `op.legacy = { sink, fn, args: [{ host, port, unitId, address, value|values }] }`).
///
/// Ohne `host`/`port`/`unit_id` nimmt das Tor die Verbindung aus der Richtlinie des Punkts (`write.conn`), falls dort
/// eine steht – die Rust-Pfade melden ihre Verbindung als Richtlinie an (`set_device_policies`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyCall {
    /// Name der Senke (Node `legacy.sink`; im Rust-Verteiler der Gerätename der Route).
    pub sink: String,
    pub func: LegacyFn,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub unit_id: Option<u8>,
    /// Registeradresse wie Node (jede ganze Zahl, WUNSCH-P02-4 Nr. 1): außerhalb 0…65535 scheitert der Aufruf nach dem
    /// Tor wie Node im Transport ([`modbus_address_error`]). Bei [`LegacyFn::MqttWrite`] ohne Bedeutung.
    pub address: i64,
    /// Rohwörter; bei [`LegacyFn::WriteSingle`] genau eins; bei MQTT leer.
    pub words: Vec<u16>,
    pub timeout_ms: Option<u64>,
}

impl LegacyCall {
    /// Zeile für die Lese-Modus-Meldung wie `transport-modbus.js` (Node `legacyModbusReadOnlyWhat`).
    pub fn read_only_what(&self) -> String {
        let h = self.host.as_deref().unwrap_or("undefined");
        let p = self.port.map_or_else(|| "undefined".to_string(), |p| p.to_string());
        format!("Modbus fc={} an {h}:{p}", self.func.fc().unwrap_or(0))
    }
}

/// Fehlermeldung, die der Modbus-Transport im Lese-Modus für diesen Aufruf wirft (Node `legacyReadOnlyError`).
pub fn legacy_read_only_message(func: LegacyFn) -> String {
    let fc = match func {
        LegacyFn::WriteRegisters => 16,
        LegacyFn::WriteCoil => 5,
        _ => 6,
    };
    format!("Schreibzugriff im Lese-Modus abgelehnt (Modbus fc={fc})")
}

/// Wie [`legacy_read_only_message`], mit MQTT: `… (MQTT <Name>)` (Node `legacyReadOnlyError`, Name = `args[0]`).
pub fn legacy_read_only_message_for(func: LegacyFn, name: &str) -> String {
    match func {
        LegacyFn::MqttWrite => format!("Schreibzugriff im Lese-Modus abgelehnt (MQTT {name})"),
        f => legacy_read_only_message(f),
    }
}

/// Node `Buffer.writeUInt16BE(address)` im Modbus-Transport für eine Adresse außerhalb 0…65535: RangeError
/// `ERR_OUT_OF_RANGE` (ganze Zahl über 2³² mit `_` als Tausendertrenner, wie Node `addNumericalSeparator`).
pub fn modbus_address_error(address: i64) -> Option<String> {
    if (0..=65_535).contains(&address) {
        return None;
    }
    let digits = address.unsigned_abs().to_string();
    let shown = if address.unsigned_abs() > 1u64 << 32 {
        let mut out = String::new();
        for (i, ch) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push('_');
            }
            out.push(ch);
        }
        out
    } else {
        digits
    };
    let sign = if address < 0 { "-" } else { "" };
    Some(format!("The value of \"value\" is out of range. It must be >= 0 and <= 65535. Received {sign}{shown}"))
}

/// Sendeaufruf eines freien Writes ([`Gate::submit_raw`]): sendet genau einmal und meldet den Ausgang wie eine Senke.
pub type RawSend = Box<dyn FnOnce() -> crate::sinks::BoxFut<'static, Result<crate::SinkAck, crate::SinkError>> + Send>;

/// Ein freier Write (WUNSCH-P08-1): Zielart und Draht-Angaben fürs Ereignis (`url`/`method`, `topic`, `cmd`, Modbus
/// `fc`/`address`), dazu der Sendeaufruf des Pfads.
pub struct RawCall {
    pub kind: TargetKind,
    pub wire: Wire,
    pub send: RawSend,
}

impl std::fmt::Debug for RawCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawCall").field("kind", &self.kind).field("wire", &self.wire).finish_non_exhaustive()
    }
}

/// Zeile der Lese-Modus-Meldung eines freien Writes aus seinen Draht-Angaben.
fn raw_read_only_what(op: &GateOp, w: &Wire) -> String {
    if let Some(u) = &w.url {
        return format!("HTTP {} {u}", w.method.as_deref().unwrap_or("GET"));
    }
    if let Some(t) = &w.topic {
        return format!("MQTT {t}");
    }
    if let Some(c) = &w.cmd {
        return c.clone();
    }
    if let (Some(fc), Some(_)) = (w.fc, w.address) {
        return format!(
            "Modbus fc={fc} an {}:{}",
            w.host.as_deref().unwrap_or("undefined"),
            w.port.map_or_else(|| "undefined".into(), |p| p.to_string())
        );
    }
    format!("Tor {}/{}", op.device, op.point)
}

/// Lauf-Zulassung (Node `admitLegacyRun` → eingefrorenes Objekt). Gilt nur, wenn dieses Tor sie ausgegeben hat
/// (`serial` samt Inhalt gemerkt) und nur für Operationen an `device`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyRun {
    pub device: String,
    pub halted: bool,
    /// Not-Halt-Zustand unlesbar (in Rust ist er immer lesbar: `false`).
    pub unknown: bool,
    /// Regel, nach der der Pfad im Not-Halt weiterläuft; `None` = keine.
    pub in_halt: Option<String>,
    /// Vom Tor vergeben, ab 1. `0` gibt das Tor nie aus.
    pub serial: u64,
}

impl LegacyRun {
    /// Node-Form (`{ device, halted, unknown, inHalt }`).
    pub fn node_json(&self) -> serde_json::Value {
        serde_json::json!({ "device": self.device, "halted": self.halted, "unknown": self.unknown, "inHalt": self.in_halt })
    }
}

impl<S: Sink, C: Clock> Gate<S, C> {
    /// Lauf-Zulassung für einen Roh-Register-Pfad: hält den Not-Halt-Stand am Laufeingang fest. Ein leerer Gerätename
    /// ist ein Verdrahtungsfehler (Node `TypeError('device')`); ein leerer `in_halt` gilt als keiner.
    pub fn admit_legacy_run(&self, device: &str, in_halt: Option<&str>) -> Result<LegacyRun, PolicyError> {
        if device.is_empty() {
            return Err(PolicyError::EmptyDevice);
        }
        let halted = self.is_halted();
        let mut c = self.ctl();
        c.run_serial += 1;
        let run = LegacyRun {
            device: device.to_string(),
            halted,
            unknown: false,
            in_halt: in_halt.filter(|s| !s.is_empty()).map(str::to_string),
            serial: c.run_serial,
        };
        c.runs.insert(run.serial, run.clone());
        while c.runs.len() > LEGACY_RUNS_KEPT {
            c.runs.pop_first();
        }
        Ok(run)
    }

    /// Roh-Register-Absicht prüfen und ggf. zustellen (Node `submit({ ...op, legacy }, { run })`).
    pub async fn submit_legacy(&self, op: GateOp, call: LegacyCall, run: Option<&LegacyRun>) -> SubmitResult {
        // Formprüfung wie Node `validateOp`: erst die Operation, zuletzt `legacy` (Senke nicht leer; Funktion und
        // Argumente sind in Rust getypt).
        if let Err(reason) = op.validate().and_then(|()| if call.sink.is_empty() { Err("legacy".to_string()) } else { Ok(()) }) {
            let op_id = self.ctl().ids.invalid();
            tracing::warn!("Schreibtor: ungültige Legacy-Operation {op_id} ({reason}): {}/{} von {}", op.device, op.point, op.source);
            return SubmitResult {
                op_id,
                outcome: Outcome::BlockedGate,
                delivery: None,
                detail: Some("invalid_op".into()),
                blocked_by: Some("shape"),
                reason: Some(reason),
                exception_code: None,
                error: None,
            };
        }
        // Transport-Sperrmarke VOR den Prüfungen festhalten: Node prüft und reiht in einem Zug ein, hier kann der
        // Not-Halt auf einem anderen Thread dazwischen eintreten – dann verwirft sie den Befehl vor dem Draht. Ein
        // Lauf, der nach dem Eintritt noch zu Ende schreibt, hält die neue Marke (Node: `mbGen` beim Einreihen).
        let generation = self.sink.generation_for(&call.sink);
        let (op_id, adm, run, pol) = {
            let mut c = self.ctl();
            let op_id = c.ids.next(&crate::loop_name(op.tick.loop_), op.tick.seq, &op.device, &op.point, op.step);
            let deadline = op.valid_until_ms.map(|t| (self.clock.mono(), t.saturating_sub(self.clock.now_ms())));
            let adm = crate::Admission {
                generation: c.generation(&op.device),
                fence: self.fence.load(Ordering::SeqCst),
                halted: self.is_halted(),
                deadline,
            };
            // Nur eine Zulassung, die dieses Tor ausgegeben hat, und nur für genau dieses Gerät (Node `issuedRuns`).
            let run = run.filter(|r| r.device == op.device && c.runs.get(&r.serial) == Some(*r)).cloned();
            let pol = c.policies.get(&op.device, &op.point).cloned();
            (op_id, adm, run, pol)
        };
        let unit = pol.as_ref().and_then(|p| p.unit.as_deref()).filter(|u| !u.is_empty());
        // Zielart wie Node `EVENT_TARGET_KIND[sinks[legacy.sink].kind] ?? pol.targetKind`.
        let kind = self.sink.legacy_kind(&call.sink).or(pol.as_ref().map(|p| p.target_kind));
        let ctx = EvCtx { op: &op, op_id: &op_id, kind, unit, trust: Trust::Legacy };
        let result = |outcome: Outcome, delivery: Option<Delivery>, detail: Option<String>, blocked_by: Option<&'static str>| {
            SubmitResult { op_id: op_id.clone(), outcome, delivery, detail, blocked_by, reason: None, exception_code: None, error: None }
        };
        if let Some(v) = self.legacy_pre_checks(&op, pol.as_ref(), adm, run.as_ref(), &|| self.legacy_read_only_what(&op, &call)) {
            let detail = v.detail.map(str::to_string);
            let ev = self.event(&ctx, Layer::Semantic, v.outcome, None, None, detail.clone(), None);
            self.out.emit(&ev);
            return SubmitResult { reason: v.reason, ..result(v.outcome, None, detail, Some(v.blocked_by)) };
        }
        // Zustellung: Senke und Funktion müssen da sein (Node `own(sinks, legacy.sink)`, `own(spec.legacy, fn)`).
        if !self.sink.legacy_offered(&call.sink, call.func) {
            let ev = self.event(&ctx, Layer::Semantic, Outcome::BlockedGate, None, None, Some("no_sink".into()), None);
            self.out.emit(&ev);
            return result(Outcome::BlockedGate, None, Some("no_sink".into()), Some("dispatch"));
        }
        // Auch ein Abbruch verbraucht die eine Rücknahme bei ungültigem Profil (R-T2.3).
        if op.action == Action::SafetyRelease
            && let Some(d) = self.ctl().devices.get_mut(&op.device)
            && d.state == ReleaseState::ProfileInvalid
        {
            d.pass_done.insert(op.point.clone());
        }
        if self.settings.mode == Mode::Shadow {
            let ev = self.event(&ctx, Layer::Semantic, Outcome::ShadowSuppressed, None, None, None, None);
            self.out.emit(&ev);
            return result(Outcome::ShadowSuppressed, None, None, None);
        }
        // Nennt der Pfad sein Ziel selbst, ergänzt die Richtlinie nur, wenn sie dasselbe Gerät meint (sonst stammt sie aus
        // einem anderen Konfig-Stand).
        let conn = pol
            .as_ref()
            .and_then(|p| p.write.as_ref())
            .map(|w| &w.conn)
            .filter(|c| call.host.is_none() || (c.host == call.host && (call.port.is_none() || c.port == call.port)));
        let mqtt = call.func == LegacyFn::MqttWrite;
        // Modbus: Adresse außerhalb 16 Bit scheitert wie Node im Transport (RangeError → `unknown`), nichts auf dem Draht.
        let address = match u16::try_from(call.address) {
            Ok(a) => Some(a),
            Err(_) if mqtt => None,
            Err(_) => {
                let error = modbus_address_error(call.address);
                let ev = self.event(&ctx, Layer::Semantic, Outcome::Error, Some(Delivery::Unknown), error.clone(), None, None);
                self.out.emit(&ev);
                return SubmitResult { error, ..result(Outcome::Error, Some(Delivery::Unknown), None, None) };
            }
        };
        let wire = if mqtt {
            Wire::default()
        } else {
            Wire {
                // Ein ausdrücklich leeres Ziel bleibt leer (die Senke lehnt ab) – nie das Gerät eines anderen Stands.
                host: call.host.clone().or_else(|| conn.and_then(|c| c.host.clone()).filter(|h| !h.is_empty())),
                port: call.port.or(conn.and_then(|c| c.port)),
                unit_id: call.unit_id.or(conn.and_then(|c| c.unit_id)),
                fc: call.func.fc(),
                address,
                values: Some(call.words.clone()),
                ..Wire::default()
            }
        };
        let mut wire_op = WireOp {
            op_id: op_id.clone(),
            action: op.action,
            // Der Verteiler wählt die Senke nach `device`: im Legacy-Modus die genannte Senke.
            device: call.sink.clone(),
            point: op.point.clone(),
            value: op.value.clone(),
            target: Target { kind: Some(if mqtt { TargetKind::Mqtt } else { TargetKind::Modbus }), device: op.device.clone() },
            wire,
            timeout_ms: call.timeout_ms.or(conn.and_then(|c| c.timeout_ms)),
            remaining_ms: adm.remaining_ms(self.clock.mono()),
            generation,
        };
        if mqtt {
            // Topic fürs Draht-Ereignis. Ohne Topic scheitert erst die Senke wie Node `mqttWrite` („Kein
            // MQTT-Write-Mapping“ → `unknown`), nicht die Kodierung (anders als Vertragsoperationen, P03-2).
            let _ = self.sink.encode(&mut wire_op);
        }
        let wire = wire_op.wire.clone();
        let res = self.sink.write_ack(&wire_op).await;
        let (outcome, error, delivery, exception_code, detail) = match res {
            Ok(a) => (Outcome::Ok, None, a.delivery, None, a.detail),
            Err(e) => (Outcome::Error, Some(e.message()), e.delivery(), e.exception_code(), None),
        };
        let ev = self.event(&ctx, Layer::Semantic, outcome, Some(delivery), error.clone(), detail.clone(), None);
        self.out.emit(&ev);
        if delivery.on_wire() {
            let ev = self.event(&ctx, Layer::Wire, outcome, Some(delivery), error.clone(), detail.clone(), Some(wire));
            self.out.emit(&ev);
        }
        SubmitResult { exception_code, error, ..result(outcome, Some(delivery), detail, None) }
    }

    /// Freier Schreibweg (WUNSCH-P08-1): eine Absicht, die der Pfad selbst kodiert und sendet (Wallbox über HTTP, Spule
    /// FC5, WebSocket, OCPP, EEBUS). Vorprüfungen wie der Roh-Register-Weg (Not-Halt mit Lauf-Zulassung, Frist,
    /// Lese-Modus, Freigabe, Ziel/Stufe, keine Lease-Pflicht, Bedingungen); erst danach ruft das Tor `call.send` und
    /// ordnet den Ausgang wie eine Senke ein (Ereignis semantisch und – wenn womöglich angekommen – Draht mit
    /// `call.wire`). Kein Besitz-Register (wie P03-12), keine Sperrmarke für den laufenden Sendeaufruf: der Pfad sendet
    /// unmittelbar (wie Node, wo diese Adapter nur Lese-Modus und Not-Halt selbst prüfen).
    pub async fn submit_raw(&self, op: GateOp, call: RawCall, run: Option<&LegacyRun>) -> SubmitResult {
        if let Err(reason) = op.validate() {
            let op_id = self.ctl().ids.invalid();
            tracing::warn!("Schreibtor: ungültige freie Operation {op_id} ({reason}): {}/{} von {}", op.device, op.point, op.source);
            return SubmitResult {
                op_id,
                outcome: Outcome::BlockedGate,
                delivery: None,
                detail: Some("invalid_op".into()),
                blocked_by: Some("shape"),
                reason: Some(reason),
                exception_code: None,
                error: None,
            };
        }
        let (op_id, adm, run, pol) = {
            let mut c = self.ctl();
            let op_id = c.ids.next(&crate::loop_name(op.tick.loop_), op.tick.seq, &op.device, &op.point, op.step);
            let deadline = op.valid_until_ms.map(|t| (self.clock.mono(), t.saturating_sub(self.clock.now_ms())));
            let adm = crate::Admission {
                generation: c.generation(&op.device),
                fence: self.fence.load(Ordering::SeqCst),
                halted: self.is_halted(),
                deadline,
            };
            let run = run.filter(|r| r.device == op.device && c.runs.get(&r.serial) == Some(*r)).cloned();
            let pol = c.policies.get(&op.device, &op.point).cloned();
            (op_id, adm, run, pol)
        };
        let unit = pol.as_ref().and_then(|p| p.unit.as_deref()).filter(|u| !u.is_empty());
        let ctx = EvCtx { op: &op, op_id: &op_id, kind: Some(call.kind), unit, trust: Trust::Legacy };
        let result = |outcome: Outcome, delivery: Option<Delivery>, detail: Option<String>, blocked_by: Option<&'static str>| {
            SubmitResult { op_id: op_id.clone(), outcome, delivery, detail, blocked_by, reason: None, exception_code: None, error: None }
        };
        let what = || raw_read_only_what(&op, &call.wire);
        if let Some(v) = self.legacy_pre_checks(&op, pol.as_ref(), adm, run.as_ref(), &what) {
            let detail = v.detail.map(str::to_string);
            let ev = self.event(&ctx, Layer::Semantic, v.outcome, None, None, detail.clone(), None);
            self.out.emit(&ev);
            return SubmitResult { reason: v.reason, ..result(v.outcome, None, detail, Some(v.blocked_by)) };
        }
        if self.settings.mode == Mode::Shadow {
            let ev = self.event(&ctx, Layer::Semantic, Outcome::ShadowSuppressed, None, None, None, None);
            self.out.emit(&ev);
            return result(Outcome::ShadowSuppressed, None, None, None);
        }
        let res = (call.send)().await;
        let (outcome, error, delivery, exception_code, detail) = match res {
            Ok(a) => (Outcome::Ok, None, a.delivery, None, a.detail),
            Err(e) => (Outcome::Error, Some(e.message()), e.delivery(), e.exception_code(), None),
        };
        let ev = self.event(&ctx, Layer::Semantic, outcome, Some(delivery), error.clone(), detail.clone(), None);
        self.out.emit(&ev);
        if delivery.on_wire() {
            let ev = self.event(&ctx, Layer::Wire, outcome, Some(delivery), error.clone(), detail.clone(), Some(call.wire));
            self.out.emit(&ev);
        }
        SubmitResult { exception_code, error, ..result(outcome, Some(delivery), detail, None) }
    }

    /// Zeile der Lese-Modus-Meldung wie der Transport: Modbus `Modbus fc=… an host:port` (Verbindung wie beim Senden),
    /// MQTT `MQTT <W/-Topic>` der Senke (Node `readOnlyWhat`), ohne Topic `Tor <Gerät>/<Punkt>`.
    pub fn legacy_read_only_what(&self, op: &GateOp, call: &LegacyCall) -> String {
        if call.func == LegacyFn::MqttWrite {
            return match self.sink.legacy_topic(&call.sink, &op.point) {
                Some(t) if !t.is_empty() => format!("MQTT {t}"),
                _ => format!("Tor {}/{}", op.device, op.point),
            };
        }
        let pol = self.ctl().policies.get(&op.device, &op.point).cloned();
        let conn = pol.as_ref().and_then(|p| p.write.as_ref()).map(|w| w.conn.clone());
        let c = LegacyCall {
            host: call.host.clone().or_else(|| conn.as_ref().and_then(|c| c.host.clone())),
            port: call.port.or(conn.as_ref().and_then(|c| c.port)),
            ..call.clone()
        };
        c.read_only_what()
    }

    /// Vorprüfungen 1–7 im Legacy-Modus (Node `checkHalt` … `checkConstraint` mit `op.legacy`; 8 entfällt).
    fn legacy_pre_checks(
        &self,
        op: &GateOp,
        pol: Option<&PointPolicy>,
        adm: crate::Admission,
        run: Option<&LegacyRun>,
        what: &dyn Fn() -> String,
    ) -> Option<Verdict> {
        use Outcome::*;
        let shadow = self.settings.mode == Mode::Shadow;
        // 1 halt – mit Zulassung der Stand am Laufeingang.
        let (halted, unknown) = run.map_or((self.is_halted(), false), |r| (r.halted, r.unknown));
        let stopped = if halted { BlockedNothalt } else { BlockedGate };
        let never = pol.is_some_and(|p| p.neutral == NeutralPolicy::Never);
        let literal = |p: Option<&PointPolicy>| p.is_some_and(|p| p.neutral.is_literal(&op.value));
        let halt = if run.is_some_and(|r| halted && !unknown && r.in_halt.is_some()) && op.action != Action::ManualForceRelease {
            // Im Not-Halt zugelassener Lauf: der Pfad hat nach seiner Not-Halt-Regel entschieden.
            match op.action {
                Action::Command | Action::Keepalive => verdict(BlockedNothalt, "not_halt", "halt"),
                Action::HaltNeutralize if never => verdict(SkippedNotOwned, "never_neutralized", "halt"),
                _ => None,
            }
        } else {
            match op.action {
                Action::ManualForceRelease if op.confirmed_by.is_none() => verdict(stopped, "force_release_unconfirmed", "halt"),
                Action::ManualForceRelease if !literal(pol) => verdict(stopped, "force_release_not_neutral", "halt"),
                Action::ManualForceRelease => None,
                // Legacy: auch außerhalb des Not-Halts (der Pfad entscheidet, wann er zurücknimmt).
                Action::HaltNeutralize if never => verdict(SkippedNotOwned, "never_neutralized", "halt"),
                Action::HaltNeutralize if pol.is_some() && !literal(pol) => verdict(stopped, "neutralize_not_neutral", "halt"),
                Action::HaltNeutralize => None,
                _ if halted => verdict(BlockedNothalt, if unknown { "halt_state_unknown" } else { "not_halt" }, "halt"),
                // Außerhalb des Not-Halts zugelassener Lauf: schreibt zu Ende wie heute.
                _ if run.is_some() => None,
                _ if adm.halted || adm.fence != self.fence.load(Ordering::SeqCst) => verdict(BlockedNothalt, "fenced", "halt"),
                _ => None,
            }
        };
        if halt.is_some() {
            return halt;
        }
        // 2 deadline
        if adm.expired(self.clock.mono()) {
            return verdict(BlockedGate, "expired", "deadline");
        }
        // 3 readOnly – Meldung wie der Transport.
        if !shadow && self.is_read_only() {
            tracing::warn!("[READ-ONLY] Schreibabsicht blockiert: {} ({}/{} = {:?}, {})", what(), op.device, op.point, op.value, op.source);
            return verdict(BlockedReadonly, "read_only", "readOnly");
        }
        let c = self.ctl();
        // 4 release – wie für Vertragsoperationen.
        let dev = c.devices.get(&op.device);
        match dev.map(|d| d.state).unwrap_or_default() {
            ReleaseState::Open => {}
            ReleaseState::ProfileInvalid => {
                if op.action.blocked_when_profile_invalid() || (op.action.halt_exempt() && !literal(pol)) {
                    return verdict(BlockedGate, "profile_invalid", "release");
                }
                if op.action == Action::SafetyRelease && dev.is_some_and(|d| d.pass_done.contains(&op.point)) {
                    return verdict(BlockedGate, "release_pass_done", "release");
                }
            }
            other => return verdict(BlockedGate, other.detail().unwrap_or("setup_incomplete"), "release"),
        }
        // 5 target
        let Some(pol) = pol else { return verdict(BlockedGate, "unknown_target", "target") };
        if !shadow && !c.released.contains(&pol.class) {
            return verdict(BlockedGate, "stage_not_released", "target");
        }
        // 6 lease – keine Pflicht; eine mitgegebene muss stimmen; Freigabewechsel seit der Zulassung verfällt.
        if op.action != Action::ManualForceRelease {
            match &op.lease {
                Some(l) if pol.resource.is_empty() || l.resource != pol.resource => {
                    return verdict(BlockedGate, "lease_resource_mismatch", "lease");
                }
                Some(l) if l.epoch != c.epoch(&op.device, &l.resource) => return verdict(BlockedGate, "lease_epoch_stale", "lease"),
                _ => {}
            }
        }
        if c.generation(&op.device) != adm.generation {
            return verdict(BlockedGate, "epoch_stale", "lease");
        }
        // 7 constraint
        if !op.action.halt_exempt() {
            let checker = c.checker.clone();
            drop(c);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| checker.check(op, pol)));
            let reason = match r {
                Result::Ok(Result::Ok(())) => None,
                Result::Ok(Err(r)) => Some(r),
                Err(_) => Some("checker_error".to_string()),
            };
            if let Some(reason) = reason {
                return Some(Verdict { outcome: BlockedGate, detail: Some("constraint"), blocked_by: "constraint", reason: Some(reason) });
            }
        }
        None
    }
}

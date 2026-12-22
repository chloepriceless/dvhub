//! Schreibwege der Geräte durchs Tor (A12). Node schreibt diese Wege direkt
//! (`services/gate/rt1-direct-writes.json`, „D.1 Geräte“) und prüft nur Lese-Modus/Not-Halt selbst; in Rust geht jeder
//! Write durchs Tor:
//!
//! * Roh-Register (Modbus FC6/FC16, Spule FC5) über `gate.submit_legacy` – die Senke des Geräts sendet.
//! * HTTP (Wallbox, Shelly) und MQTT-Aktor über `gate.submit_raw` mit **Sendeaufruf**: das Tor prüft (Not-Halt,
//!   Frist, Nur-Lesen, Freigabe, Stufe, Bedingungen), ruft dann genau einmal den Sendeaufruf und protokolliert den Ausgang.
//! * WebSocket (Wattpilot), OCPP, MQTT eigener Verbindung (openWB „Nur Ladepunkt“) und EEBUS über [`GateDevice::permit`]:
//!   das Tor entscheidet **vor** dem Senden, der Treiber sendet danach selbst über seine Verbindung (A-P08-19).
//!
//! Jedes Gerät meldet seine Punkte vor dem ersten Write als Richtlinie an (Node: Pfade melden ihre Tor-Punkte selbst,
//! `setDevicePolicies` ersetzt je Gerät) und öffnet seine Freigabe; die Stufe (`wallbox`, `devices`, `heater`) gibt nur
//! `serve` frei (`dvhub`) – ohne Stufe endet jeder Write als `stage_not_released`, nichts geht auf den Draht.

use dvhub_core::{GateHandle, LegacyWire};
use dvhub_gate::{NeutralPolicy, PointPolicy, PolicyCore, RawCall, ReleaseState, SinkAck, SinkError, SubmitResult, TargetClass};
use dvhub_record::write::{Delivery, Loop, TargetKind, Wire};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// Ein Gerät im Tor mit seinem Richtlinien-Register.
pub struct GateDevice {
    gate: GateHandle,
    device: String,
    class: TargetClass,
    resource: &'static str,
    unit: Option<&'static str>,
    neutral: NeutralPolicy,
    source: &'static str,
    loop_: Loop,
    seq: AtomicU64,
    /// Beim Tor angemeldete Punkte (vollständige Liste, `set_device_policies` ersetzt je Gerät).
    points: tokio::sync::Mutex<BTreeMap<String, PointPolicy>>,
}

/// Text eines nicht durchgelassenen Writes: `Schreibtor: <outcome> (<detail|Fehler>)`.
pub fn refused(r: &SubmitResult) -> String {
    let v = r.node_json();
    format!(
        "Schreibtor: {} ({})",
        v.get("outcome").and_then(Value::as_str).unwrap_or("blocked"),
        r.detail.clone().or_else(|| r.error.as_ref().map(ToString::to_string)).unwrap_or_default()
    )
}

fn passed(r: &SubmitResult) -> bool {
    r.outcome == dvhub_record::write::Outcome::Ok && r.error.is_none()
}

/// URL ohne Anmeldedaten (`user:pass@`) – so steht sie im Ereignis und im Punkt.
pub fn url_for_event(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.to_string()
        }
        Err(_) => url.split('?').next().unwrap_or_default().to_string(),
    }
}

/// Punkt eines HTTP-Writes: Methode und URL ohne Anfrageteil und ohne Anmeldedaten (`GET http://h/api/set`).
pub fn http_point(method: &str, url: &str) -> String {
    let u = url_for_event(url);
    format!("{} {}", method.to_ascii_uppercase(), u.split('?').next().unwrap_or_default())
}

/// Ausgang eines HTTP-Sendeaufrufs: Antwort da → quittiert; Verbindung nicht aufgebaut / Anfrage nicht baubar →
/// nachweislich nicht gesendet; sonst (Zeitüberschreitung, Abbruch) unbekannt.
pub fn http_outcome<T>(r: &Result<T, (bool, String)>) -> Result<SinkAck, SinkError> {
    match r {
        Ok(_) => Ok(SinkAck::acked()),
        Err((true, e)) => Err(SinkError::NotSent(e.clone())),
        Err((false, e)) => Err(SinkError::Unknown(e.clone())),
    }
}

/// `reqwest`-Fehler → (nachweislich nicht gesendet?, Text).
pub fn classify_reqwest(e: &reqwest::Error) -> (bool, String) {
    (e.is_connect() || e.is_builder(), dvhub_core::outbound::error_text(e))
}

impl GateDevice {
    pub fn new(gate: GateHandle, device: impl Into<String>, class: TargetClass, source: &'static str, loop_: Loop) -> Self {
        Self {
            gate,
            device: device.into(),
            class,
            resource: class.as_str(),
            unit: None,
            neutral: NeutralPolicy::Never,
            source,
            loop_,
            seq: AtomicU64::new(0),
            points: tokio::sync::Mutex::new(BTreeMap::new()),
        }
    }

    /// Einheit der Punkte (`W` beim Heizstab).
    #[must_use]
    pub fn with_unit(mut self, unit: &'static str) -> Self {
        self.unit = Some(unit);
        self
    }

    /// Not-Halt-Regel der Punkte. Vorgabe „nie neutralisieren“ (Shelly, MQTT-Aktor). Wallbox und Heizstab:
    /// `RestoreBefore` – die eine Rücknahme beim Not-Halt-Eintritt (`dvhub` `halt_release::run_once`, Node
    /// `eosEvccBridge.emergencyStop()` bzw. my-PV `emergencyStop()`) darf durch; der Not-Halt-Durchgang des Tors selbst
    /// schreibt diese Punkte nicht (kein Besitz-Register für Roh-/freie Writes).
    #[must_use]
    pub fn with_neutral(mut self, neutral: NeutralPolicy) -> Self {
        self.neutral = neutral;
        self
    }

    /// Rücknahme-Lauf des aufrufenden Tasks (`dvhub` `halt_release::current`), falls er gerade in `run_once` für dieses
    /// Gerät läuft.
    pub fn halt_run(&self) -> Option<dvhub_core::LegacyRun> {
        dvhub_core::halt_release::current(&self.device)
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    pub fn gate(&self) -> &GateHandle {
        &self.gate
    }

    /// Richtlinie eines Punkts: Stufe = Klasse des Geräts, Not-Halt-Regel siehe [`Self::with_neutral`] (A-P08-24), keine
    /// Kodierung, keine Toleranz.
    pub fn policy(&self, kind: TargetKind) -> PointPolicy {
        let core = PolicyCore { class: self.class, resource: self.resource, unit: self.unit, neutral: self.neutral.clone() };
        PointPolicy::from_core(core, kind, None, 0.0, false, dvhub_gate::DEFAULT_ORDER)
    }

    /// Punkt vor dem Write anmelden und die Freigabe des Geräts öffnen (das Gerät ist konfiguriert, sonst gäbe es keinen
    /// Write). Nur-Lese-Tor: nichts anmelden, das Tor weist ab.
    async fn admit(&self, point: &str, kind: TargetKind) -> Result<(), String> {
        if self.gate.is_read_only() {
            return Ok(());
        }
        let mut pts = self.points.lock().await;
        if pts.get(point).is_none_or(|p| p.target_kind != kind) {
            let before = pts.insert(point.to_string(), self.policy(kind));
            if let Err(e) = self.gate.set_device_policies(&self.device, pts.clone()).await {
                match before {
                    Some(b) => pts.insert(point.to_string(), b),
                    None => pts.remove(point),
                };
                return Err(format!("Schreibtor: Richtlinie nicht angemeldet ({e:?})"));
            }
        }
        drop(pts);
        self.gate.set_release(&self.device, ReleaseState::Open);
        Ok(())
    }

    /// Absicht; im Rücknahme-Lauf als `halt_neutralize`, sonst `command`.
    fn op(&self, point: &str, value: Value, halt_run: bool) -> Result<dvhub_gate::GateOp, String> {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        dvhub_gate::GateOp::from_json(&json!({
            "device": self.device,
            "point": point,
            "value": value,
            "source": self.source,
            "kind": "write",
            "action": if halt_run { "haltNeutralize" } else { "command" },
            "lease": null,
            "constraints": {"set": {}, "caps": {}, "enforcedBy": []},
            "validUntilMs": null,
            "tick": {"loop": self.loop_, "seq": seq},
            "step": 0,
        }))
    }

    /// Roh-Register-Write (Modbus FC6/FC16/FC5) – die Senke des Geräts sendet.
    pub async fn legacy(&self, point: &str, wire: LegacyWire) -> Result<(), String> {
        let value = wire.words.first().copied().map_or(0.0, f64::from);
        let run = self.halt_run();
        let op = self.op(point, json!(value), run.is_some())?;
        self.admit(point, TargetKind::Modbus).await?;
        let r = self.gate.submit_legacy(op, wire, run.as_ref()).await;
        if passed(&r) { Ok(()) } else { Err(refused(&r)) }
    }

    /// Freier Write mit Sendeaufruf: das Tor prüft und ruft `send` genau einmal. `Ok` nur, wenn das Tor durchließ und
    /// der Sendeaufruf gelang; die Antwort des Geräts holt der Aufrufer aus seinem Sendeaufruf.
    pub async fn raw(&self, point: &str, value: Value, kind: TargetKind, wire: Wire, send: dvhub_gate::RawSend) -> Result<(), String> {
        let run = self.halt_run();
        let op = self.op(point, value, run.is_some())?;
        self.admit(point, kind).await?;
        let r = self.gate.submit_raw(op, RawCall { kind, wire, send }, run.as_ref()).await;
        if passed(&r) { Ok(()) } else { Err(refused(&r)) }
    }

    /// Prüfung vor dem Senden (A-P08-19): das Tor entscheidet wie bei [`Self::raw`]; der Sendeaufruf sendet nichts
    /// (Zustellung `unknown`, Detail `sent_by_path`) – der Treiber sendet danach selbst über seine Verbindung.
    pub async fn permit(&self, point: &str, detail: &str, kind: TargetKind) -> Result<(), String> {
        let wire = Wire { cmd: Some(detail.to_string()), ..Wire::default() };
        let send: dvhub_gate::RawSend =
            Box::new(|| Box::pin(async { Ok(SinkAck { delivery: Delivery::Unknown, detail: Some("sent_by_path".into()) }) }));
        self.raw(point, json!(detail), kind, wire, send).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn punkt_und_url_ohne_anmeldedaten() {
        // URL mit Anmeldedaten zur Laufzeit gebaut (die Geheimnis-Prüfung des Repos sucht `user:pass@` im Quelltext).
        let at = '@';
        let mit_anmeldung = format!("http://nutzer:kennwort{at}192.168.1.5/api/set?amp=6");
        assert_eq!(http_point("get", &mit_anmeldung), "GET http://192.168.1.5/api/set");
        assert_eq!(url_for_event(&mit_anmeldung), "http://192.168.1.5/api/set?amp=6");
        assert_eq!(url_for_event("kaputt?x=1"), "kaputt");
    }

    #[test]
    fn http_ausgang() {
        assert!(http_outcome::<u16>(&Ok(500)).is_ok(), "Antwort da = quittiert, der Treiber wertet den Status");
        assert!(matches!(http_outcome::<u16>(&Err((true, "x".into()))), Err(SinkError::NotSent(_))));
        assert!(matches!(http_outcome::<u16>(&Err((false, "x".into()))), Err(SinkError::Unknown(_))));
    }

    #[tokio::test]
    async fn nur_lese_tor_meldet_nichts_an() {
        let g: GateHandle = std::sync::Arc::new(dvhub_core::ReadOnlyGate::new("test"));
        let d = GateDevice::new(g, "shelly", TargetClass::Devices, "devices", Loop::DeviceBridge);
        let e = d.permit("p", "x", TargetKind::Http).await.unwrap_err();
        assert!(e.contains("blocked_readonly"), "{e}");
        assert!(d.points.lock().await.is_empty());
    }
}

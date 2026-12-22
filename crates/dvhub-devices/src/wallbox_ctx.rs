//! Der echte Draht der Wallbox-Treiber am `Ctx` (Node: `node:http` und `wallboxModbus`/`transport` direkt in den
//! Treibern; in Rust A12: geschrieben wird nur durchs Tor, [`crate::gate_raw`]).
//!
//! * HTTP lesen: `ctx.http.lan` (Heimnetz). HTTP **schreiben** (`write: true`): `gate.submit_raw` mit Sendeaufruf über
//!   `ctx.http.lan` (Punkt `<METHODE> <URL ohne Anfrageteil>`, Ziel-Art HTTP).
//! * Modbus lesen: `ctx.ports.register_read` mit Ziel (Host/Port der Box, `dvhub-read`).
//! * Modbus schreiben (FC6/FC16, Spule FC5 der Phoenix): `gate.submit_legacy` für das Gerät `wallbox` (Roh-Register-
//!   Weg; Host und Port der Box nennt der Aufruf).
//! * WebSocket/OCPP/MQTT eigener Verbindung/EEBUS ([`WallboxIo::permit_write`]): Prüfung am Tor vor dem Senden, der
//!   Treiber sendet danach selbst (A-P08-19).

use async_trait::async_trait;
use dvhub_core::ports::{RegisterReadRequest, RegisterTarget};
use dvhub_core::{Ctx, LegacyFn, LegacyTarget, LegacyWire};
use dvhub_gate::TargetClass;
use dvhub_record::write::{Loop, TargetKind, Wire};
use serde_json::json;
use std::sync::Arc;

use crate::gate_raw::{GateDevice, classify_reqwest, http_outcome, http_point, url_for_event};
use crate::wallbox_io::{HttpCall, HttpReply, MbCaps, MbConn, WallboxIo};

/// Gerätename der Wallbox im Tor.
pub const GATE_DEVICE: &str = "wallbox";

pub struct CtxIo {
    ctx: Ctx,
    /// Gerät `wallbox` im Tor (Klasse `Wallbox`, in `serve` freigegeben) mit seinem Richtlinien-Register – ein Register
    /// für alle Wege, weil `set_device_policies` je Gerät ersetzt.
    dev: GateDevice,
}

/// Gerät `wallbox` im Tor. Richtlinie je Punkt ([`GateDevice::policy`]): Klasse `Wallbox`, Ressource `wallbox`, **nie
/// neutralisieren** – Node führt Wallbox-Writes nicht durchs Tor, sein Not-Halt-Durchgang schreibt also nie an die Box;
/// der Rust-Durchgang soll es auch nicht (A-P08-24).
fn wallbox_device(gate: dvhub_core::GateHandle) -> GateDevice {
    GateDevice::new(gate, GATE_DEVICE, TargetClass::Wallbox, "wallbox", Loop::EvBridge)
        .with_neutral(dvhub_gate::NeutralPolicy::RestoreBefore { fallback: None })
}

/// Ziel-Art eines Wegs mit eigener Verbindung (Kennung des Treibers in [`WallboxIo::permit_write`]).
pub fn permit_kind(device: &str) -> TargetKind {
    if device.contains("ocpp") {
        TargetKind::Ocpp
    } else if device.contains("eebus") {
        TargetKind::Eebus
    } else if device.contains("openwb") {
        TargetKind::Mqtt
    } else {
        TargetKind::Ws
    }
}

/// Obergrenze je HTTP-Antwort einer Gegenstelle (evcc-Status bis 5 Mio. Zeichen in Node; echte Anlagen liegen weit darunter).
pub const MAX_ANTWORT_BYTES: usize = 5 * 1024 * 1024;

/// HTTP-Anfrage über `ctx.http.lan`; Fehler als (nachweislich nicht gesendet?, Text wie bisher).
pub async fn lan_request(ctx: &Ctx, call: HttpCall) -> Result<HttpReply, (bool, String)> {
    let method = reqwest::Method::from_bytes(call.method.as_bytes()).map_err(|e| (true, e.to_string()))?;
    let mut rb = ctx.http.lan(method, &call.url).map_err(|e| (true, e.to_string()))?;
    for (k, v) in &call.headers {
        if k != "content-length" {
            rb = rb.header(k, v);
        }
    }
    if let Some(b) = call.body {
        rb = rb.body(b);
    }
    let res = rb.timeout(std::time::Duration::from_millis(call.timeout_ms)).send().await.map_err(|e| classify_reqwest(&e))?;
    let status = res.status().as_u16();
    // Schrittweise lesen und bei der Obergrenze sofort abbrechen (Node: 1 bis 5 Mio. Zeichen je Antwort).
    if res.content_length().is_some_and(|n| n > MAX_ANTWORT_BYTES as u64) {
        return Err((false, "Antwort zu groß".into()));
    }
    let mut res = res;
    let mut raw: Vec<u8> = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| (false, dvhub_core::outbound::error_text(&e)))? {
        if raw.len() + chunk.len() > MAX_ANTWORT_BYTES {
            return Err((false, "Antwort zu groß".into()));
        }
        raw.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&raw).into_owned();
    Ok(HttpReply { status, body })
}

impl CtxIo {
    pub fn new(ctx: Ctx) -> Self {
        let dev = wallbox_device(ctx.gate.clone());
        Self { ctx, dev }
    }

    /// Not-Halt „als ob die Kiste aus ist“ (A-P08-24): vor jedem Write, gleich welcher Weg. Node fragt an jedem
    /// DVhub-Schreibweg zur Wallbox `notHaltActive()` (Moduswechsel `main-wallbox.js`, Brücke `isPaused`,
    /// Lebenszeichen openWB/NexBlue/Salia/Schneider, §14a); hier zentral am Draht, damit kein Weg es vergisst.
    /// Ausnahme: die eine Rücknahme beim Eintritt (Node `eosEvccBridge.emergencyStop()`), die `dvhub-ev` im Bereich von
    /// `halt_release::run_once(ctx, "wallbox", …)` sendet – sie geht als `halt_neutralize` mit dem Lauf durchs Tor.
    fn halt_guard(&self) -> Result<(), String> {
        if self.ctx.gate.is_halted() && self.dev.halt_run().is_none() {
            return Err("emergency_stop_active (Not-Halt: DVhub schreibt nicht an die Wallbox)".into());
        }
        Ok(())
    }

    async fn submit(&self, c: &MbConn, func: LegacyFn, address: u16, words: Vec<u16>) -> Result<(), String> {
        self.halt_guard()?;
        let prefix = if func == LegacyFn::WriteCoil { "coil" } else { "reg" };
        let point = format!("{prefix}{address}@{}:{}", c.host, c.port);
        // Die Verbindung des aufgerufenen Adapters (Node `keba.js` `conn()`), nie die der gerade gewählten Box: beim
        // Wechsel gibt der alte Adapter seine Box noch frei.
        let target = Some(LegacyTarget { host: c.host.clone(), port: Some(c.port), timeout_ms: Some(c.timeout_ms) });
        self.dev.legacy(&point, LegacyWire { func, address: address.into(), words, unit: Some(c.unit_id), target }).await
    }

    /// HTTP-Write mit Sendeaufruf durchs Tor; die Antwort der Box (oder ihr Transportfehler) kommt aus dem Sendeaufruf.
    async fn http_write(&self, call: HttpCall) -> Result<HttpReply, String> {
        self.halt_guard()?;
        let point = http_point(&call.method, &call.url);
        let query = call.url.split_once('?').map(|(_, q)| q.to_string());
        let value = json!(query.or_else(|| call.body.clone()).unwrap_or_else(|| call.method.to_ascii_uppercase()));
        let wire = Wire { url: Some(url_for_event(&call.url)), method: Some(call.method.to_ascii_uppercase()), ..Wire::default() };
        let slot: Arc<std::sync::Mutex<Option<Result<HttpReply, String>>>> = Arc::default();
        let (ctx, out) = (self.ctx.clone(), Arc::clone(&slot));
        let send: dvhub_gate::RawSend = Box::new(move || {
            Box::pin(async move {
                let r = lan_request(&ctx, call).await;
                let ack = http_outcome(&r);
                if let Ok(mut g) = out.lock() {
                    *g = Some(r.map_err(|(_, e)| e));
                }
                ack
            })
        });
        let gate = self.dev.raw(&point, value, TargetKind::Http, wire, send).await;
        let sent = slot.lock().ok().and_then(|mut g| g.take());
        match (sent, gate) {
            (Some(r), _) => r,
            (None, Err(e)) => Err(e),
            (None, Ok(())) => Err("Schreibtor: ok ohne Sendeaufruf".into()),
        }
    }
}

fn words(values: &[f64]) -> Result<Vec<u16>, String> {
    values
        .iter()
        .map(|v| {
            if v.is_finite() && *v >= 0.0 && *v <= 65535.0 && v.fract() == 0.0 {
                Ok(*v as u16)
            } else {
                Err(format!("ungültiger Registerwert {v}"))
            }
        })
        .collect()
}

#[async_trait]
impl WallboxIo for CtxIo {
    fn read_only(&self) -> bool {
        self.ctx.gate.is_read_only()
    }
    fn halted(&self) -> bool {
        self.ctx.gate.is_halted()
    }
    fn now_ms(&self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    async fn http(&self, call: HttpCall) -> Result<HttpReply, String> {
        if call.write {
            return self.http_write(call).await;
        }
        lan_request(&self.ctx, call).await.map_err(|(_, e)| e)
    }
    fn modbus(&self) -> Option<MbCaps> {
        Some(MbCaps { single: true, multiple: true, coil: true })
    }
    async fn mb_read(&self, c: &MbConn, fc: u8, address: u16, quantity: u16) -> Result<Vec<f64>, String> {
        let req = RegisterReadRequest {
            target: Some(RegisterTarget { host: c.host.clone(), port: c.port }),
            fc,
            address,
            quantity,
            unit_id: Some(c.unit_id),
            timeout_ms: Some(c.timeout_ms),
        };
        self.ctx.ports.register_read.get().read(req).await.map(|w| w.into_iter().map(f64::from).collect()).map_err(|e| e.node_text())
    }
    async fn mb_write_single(&self, c: &MbConn, address: u16, value: f64) -> Result<(), String> {
        let w = words(&[value])?;
        self.submit(c, LegacyFn::WriteSingle, address, w).await
    }
    async fn mb_write_multiple(&self, c: &MbConn, address: u16, values: &[f64]) -> Result<(), String> {
        let w = words(values)?;
        self.submit(c, LegacyFn::WriteRegisters, address, w).await
    }
    /// Spule (FC 5, Phoenix EV Charge Control Coil 400): ein Wort, 1 = ein, 0 = aus.
    async fn mb_write_coil(&self, c: &MbConn, address: u16, on: bool) -> Result<(), String> {
        self.submit(c, LegacyFn::WriteCoil, address, vec![u16::from(on)]).await
    }
    async fn permit_write(&self, device: &str, detail: &str) -> Result<(), String> {
        self.halt_guard()?;
        if self.read_only() {
            return Err("read_only".into());
        }
        self.dev.permit(device, detail, permit_kind(device)).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::wallbox_io::HttpCall;
    use dvhub_types::FakeClock;
    use std::sync::Arc;

    fn ctx() -> Ctx {
        Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(FakeClock::new(1_700_000_000_000)),
            dvhub_core::Paths::for_tests(std::env::temp_dir()),
        )
    }

    /// Ohne echtes Tor (Test-Ctx = Nur-Lese-Tor) geht nichts hinaus: HTTP-, Modbus-, Spulen- und Roh-Writes abgewiesen
    /// (die Attrappe auf Port 1 wird nie angefragt: das Tor ruft den Sendeaufruf nicht).
    #[tokio::test]
    async fn schreiben_nur_durchs_tor() {
        let io = CtxIo::new(ctx());
        let c = MbConn { host: "127.0.0.1".into(), port: 1, unit_id: 1, timeout_ms: 10 };
        assert!(io.read_only());
        let call = HttpCall {
            method: "GET".into(),
            url: "http://127.0.0.1:1/api/set?frc=1".into(),
            headers: vec![],
            body: None,
            timeout_ms: 10,
            write: true,
        };
        let e = io.http(call).await.unwrap_err();
        assert!(e.contains("blocked_readonly"), "{e}");
        let e = io.mb_write_single(&c, 5004, 6000.0).await.unwrap_err();
        assert!(e.starts_with("Schreibtor: blocked"), "{e}");
        assert!(io.mb_write_multiple(&c, 1000, &[1.0, 70000.0]).await.unwrap_err().contains("ungültiger Registerwert"));
        assert!(io.mb_write_coil(&c, 400, true).await.is_err());
        assert_eq!(io.permit_write("wallbox:ocpp", "SetChargingProfile").await.unwrap_err(), "read_only");
    }

    #[derive(Default)]
    struct Rec(std::sync::Mutex<Vec<dvhub_gate::WireOp>>);
    impl dvhub_gate::Sink for Rec {
        async fn write(&self, op: &dvhub_gate::WireOp) -> Result<(), dvhub_gate::SinkError> {
            self.0.lock().unwrap().push(op.clone());
            Ok(())
        }
        async fn read_back(&self, _: &str, _: &str) -> dvhub_gate::ReadBack {
            dvhub_gate::ReadBack::Unsupported
        }
        fn legacy_offered(&self, d: &str, _: dvhub_gate::LegacyFn) -> bool {
            d == GATE_DEVICE
        }
    }

    /// Echtes Tor (Klasse `Wallbox` freigegeben wie in `serve`, aufzeichnende Senke statt Draht).
    fn echtes_tor() -> (Arc<dvhub_gate::Gate<Arc<Rec>, FakeClock>>, Arc<Rec>, CtxIo) {
        use dvhub_gate::{EventOut, Settings};
        struct Leer;
        impl EventOut for Leer {
            fn emit(&self, _: &dvhub_record::write::WriteEvent) {}
        }
        let rec = Arc::new(Rec::default());
        let settings = Settings {
            implementation: dvhub_record::write::Impl::Rust,
            mode: dvhub_record::write::Mode::Live,
            read_only: false,
            released: [dvhub_gate::TargetClass::BatteryGrid, dvhub_gate::TargetClass::DvCurtail, dvhub_gate::TargetClass::Wallbox]
                .into_iter()
                .collect(),
            state_path: None,
            config_rev: None,
            license_pro: false,
        };
        let gate = dvhub_gate::Gate::new(rec.clone(), FakeClock::new(1), Arc::new(Leer), settings, dvhub_gate::Policies::default());
        let gate = Arc::new(gate);
        let mut c = ctx();
        c.gate = gate.clone();
        (gate, rec, CtxIo::new(c))
    }

    /// Der Modbus-Write der Box kommt durchs echte Tor an – CtxIo meldet den Punkt als Richtlinie (Klasse `Wallbox`)
    /// an und öffnet die Freigabe der Senke `wallbox`. Ohne beides endet jeder Write als unbekanntes Ziel bzw. `release`.
    #[tokio::test]
    async fn modbus_write_kommt_durchs_echte_tor() {
        let (gate, rec, io) = echtes_tor();
        let mb = MbConn { host: "127.0.0.1".into(), port: 30899, unit_id: 2, timeout_ms: 10 };
        io.mb_write_single(&mb, 5004, 6000.0).await.expect("Write 1");
        io.mb_write_multiple(&mb, 1000, &[1.0, 2.0]).await.expect("Write 2");
        io.mb_write_single(&mb, 5004, 0.0).await.expect("Write 3 (Punkt schon angemeldet)");
        let w = rec.0.lock().unwrap().clone();
        assert_eq!(w.len(), 3, "{w:?}");
        assert_eq!((w[0].wire.address, w[0].wire.values.clone(), w[0].wire.fc), (Some(5004), Some(vec![6000]), Some(6)));
        assert_eq!((w[1].wire.address, w[1].wire.values.clone(), w[1].wire.fc), (Some(1000), Some(vec![1, 2]), Some(16)));
        let pol = gate.policy(GATE_DEVICE, "reg5004@127.0.0.1:30899").expect("Richtlinie angemeldet");
        assert_eq!(
            (pol.class, pol.resource.as_str(), &pol.neutral),
            (dvhub_gate::TargetClass::Wallbox, "wallbox", &dvhub_gate::NeutralPolicy::RestoreBefore { fallback: None })
        );
        assert_eq!(gate.release_state(GATE_DEVICE), dvhub_gate::ReleaseState::Open);
        assert_eq!(gate.policies().device_points(GATE_DEVICE).len(), 2);
    }

    /// Not-Halt „als ob die Kiste aus ist“ (A-P08-24, Node: jeder DVhub-Schreibweg an die Wallbox fragt vorher
    /// `notHaltActive()`/`discretionaryWritesPaused` – Moduswechsel, Brücke, Lebenszeichen, §14a): im Not-Halt geht
    /// über den Wallbox-Draht **kein** Write mehr, gleich welcher Weg (Modbus, Spule, HTTP, WebSocket/OCPP/EEBUS/MQTT),
    /// und alle melden einheitlich `emergency_stop_active`. Der Not-Halt-Durchgang des Tors setzt die Wallbox-Punkte
    /// nicht zurück (Richtlinie „nie neutralisieren“). Nach dem Aufheben schreibt die Box wieder.
    #[tokio::test]
    async fn im_not_halt_kein_wallbox_write() {
        use dvhub_record::write::{Loop, Tick};
        let (gate, rec, io) = echtes_tor();
        let mb = MbConn { host: "127.0.0.1".into(), port: 30899, unit_id: 2, timeout_ms: 10 };
        io.mb_write_single(&mb, 5004, 6000.0).await.expect("vor dem Not-Halt");
        let rep = gate.enter_halt("api", Tick { loop_: Loop::Event, seq: 1 }).await;
        assert!(rep.results.iter().all(|r| r.device != GATE_DEVICE || r.outcome != dvhub_record::write::Outcome::Ok), "{:?}", rep.results);
        assert_eq!(rec.0.lock().unwrap().len(), 1, "der Not-Halt-Durchgang setzt die Wallbox nicht zurück");
        let call = HttpCall {
            method: "POST".into(),
            url: "http://127.0.0.1:30899/api/set?amp=6".into(),
            headers: vec![],
            body: None,
            timeout_ms: 10,
            write: true,
        };
        let fehler = [
            io.mb_write_single(&mb, 5004, 0.0).await.unwrap_err(),
            io.mb_write_multiple(&mb, 1000, &[1.0, 2.0]).await.unwrap_err(),
            io.mb_write_coil(&mb, 400, true).await.unwrap_err(),
            io.http(call).await.unwrap_err(),
            io.permit_write("wallbox:ocpp", "SetChargingProfile").await.unwrap_err(),
            io.permit_write("wallbox:openwb", "set_current").await.unwrap_err(),
        ];
        for e in &fehler {
            assert!(e.contains("emergency_stop_active"), "{e}");
        }
        assert_eq!(rec.0.lock().unwrap().len(), 1, "im Not-Halt nichts auf dem Draht");
        assert!(gate.resume("api").await);
        io.mb_write_single(&mb, 5004, 6000.0).await.expect("nach dem Aufheben");
        assert_eq!(rec.0.lock().unwrap().len(), 2);
    }
}

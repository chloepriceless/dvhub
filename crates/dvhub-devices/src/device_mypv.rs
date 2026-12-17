//! my-PV AC THOR / ELWA 2 per Modbus TCP (Node `services/devices/mypv.js` @84694cce).
//!
//! Register: 1000 Leistung (W, Schreiben = Vorgabe), 1001 Temperatur (0,1 °C), 1003 Status (9 = Betrieb, ab 200
//! Fehler), 1070 Steuerungsart, 1081 Gerätestatus (Bit 0 = an).
//!
//! Abweichung (A12, A-P08-18): gelesen wird über `ctx.ports.register_read` mit Ziel, geschrieben **nur durchs Tor**
//! (`gate.submit_legacy`, Gerät [`gate_device`] = `mypv-<id>`, Klasse `heater`, FC 6 auf 1000). Die Roh-Register-Senke
//! je Heizstab hängt die Verdrahtung mit [`endpoint`] an.
//!
//! Stufe `heater` (in `serve` freigegeben, nur mit Richtlinie je Punkt); den Netzanschluss-Deckel
//! (`GridConstraints::cap_w('heater:<id>')`, Node `ctx.gridConnection.capW`) wendet der Regler an. Not-Halt: Richtlinie
//! `RestoreBefore` – nur die eine Rücknahme im Bereich von `halt_release::run_once(ctx, "mypv-<id>", …)` (Node
//! `mypvRegulator.emergencyStop()`) geht durch, sonst nichts (A-P08-20).

use async_trait::async_trait;
use dvhub_config::js::{num, number_to_string, to_number};
use dvhub_core::ports::{RegisterReadRequest, RegisterTarget};
use dvhub_core::{Ctx, LegacyFn, LegacyTarget, LegacyWire};
use serde_json::{Value, json};

pub const MYPV_REG_POWER: u16 = 1000;
pub const MYPV_REG_CTRL: u16 = 1070;
pub const MYPV_REG_DEVICE_STATE: u16 = 1081;
const TIMEOUT_MS: u64 = 2000;

/// Node `parseMypvRegisters(regs)` (Register 1000..1003) → `{powerW, tempC, status, statusText}`.
pub fn parse_mypv_registers(regs: &Value) -> Value {
    let at = |i: usize| -> f64 {
        match regs.get(i) {
            None => f64::NAN,
            v => to_number(v),
        }
    };
    let status = at(3);
    let power = at(0);
    let temp = at(1);
    let text = if status == 9.0 {
        json!("Betrieb")
    } else if status >= 200.0 {
        json!("Fehler")
    } else if status.is_finite() {
        json!(format!("Status {}", number_to_string(status)))
    } else {
        Value::Null
    };
    json!({
        "powerW": if power.is_nan() || power == 0.0 { json!(0) } else { num(power) },
        "tempC": if temp.is_finite() { num(temp / 10.0) } else { Value::Null },
        "status": if status.is_finite() { num(status) } else { Value::Null },
        "statusText": text,
    })
}

/// Ein Heizstab-Anschluss (Node `createMypvClient(endpoint)`).
#[async_trait]
pub trait MypvClient: Send + Sync {
    /// Messwerte `{powerW, tempC, status, statusText, ctrlMode, deviceOn}`.
    async fn read(&self) -> Result<Value, String>;
    /// Leistungsvorgabe (0..65535 W, gerundet) → geschriebener Wert.
    async fn write_power(&self, watts: f64) -> Result<f64, String>;
    fn close(&self) {}
}

/// Node `{...parseMypvRegisters(regs), ctrlMode: Number(setup[0]), deviceOn: Boolean(Number(setup.at(-1)) & 1)}`.
pub fn measured_from(regs: &[f64], setup: &[f64]) -> Value {
    let mut v = parse_mypv_registers(&json!(regs));
    let ctrl = setup.first().copied().unwrap_or(f64::NAN);
    let last = setup.last().copied().unwrap_or(f64::NAN);
    let on = last.is_finite() && (last as i64) & 1 == 1;
    if let Value::Object(m) = &mut v {
        m.insert("ctrlMode".into(), num(ctrl));
        m.insert("deviceOn".into(), Value::Bool(on));
    }
    v
}

/// Node `Math.max(0, Math.min(0xffff, Math.round(Number(watts) || 0)))`.
pub fn clamp_power(watts: f64) -> f64 {
    let w = if watts.is_nan() { 0.0 } else { watts };
    crate::device_heater_load_reservation::js_round(w).clamp(0.0, 65535.0)
}

/// Gerätename des Heizstabs im Tor.
pub fn gate_device(id: &str) -> String {
    format!("mypv-{id}")
}

/// Ziel der Roh-Register-Senke für `mypv-<id>` aus der Konfig (planbares Gerät mit Endpunkt `mypv`).
pub fn endpoint(cfg: &Value, id: &str) -> Option<dvhub_config::profile::Conn> {
    let (devices, _) = crate::device_schedulable::load_schedulable_devices(cfg);
    let d = devices.into_iter().find(|d| d["id"] == json!(id) && d["endpoint"]["type"] == json!("mypv"))?;
    let ep = &d["endpoint"];
    serde_json::from_value(json!({"host": ep["host"], "port": ep["port"], "unitId": ep["unit"], "timeoutMs": TIMEOUT_MS})).ok()
}

/// Der echte Anschluss am `Ctx`: lesen über `register_read`, schreiben durchs Tor.
pub struct CtxMypvClient {
    ctx: Ctx,
    host: String,
    port: u16,
    unit: u8,
    dev: crate::gate_raw::GateDevice,
}

impl CtxMypvClient {
    pub fn new(ctx: Ctx, id: &str, ep: &Value) -> Self {
        let port = to_number(ep.get("port"));
        let unit = to_number(ep.get("unit"));
        let dev = crate::gate_raw::GateDevice::new(
            ctx.gate.clone(),
            gate_device(id),
            dvhub_gate::TargetClass::Heater,
            "mypv",
            dvhub_record::write::Loop::Mypv,
        )
        .with_unit("W")
        .with_neutral(dvhub_gate::NeutralPolicy::RestoreBefore { fallback: None });
        Self {
            ctx,
            host: ep.get("host").and_then(Value::as_str).unwrap_or_default().to_string(),
            port: if port.is_finite() && port > 0.0 && port < 65536.0 { port as u16 } else { 502 },
            unit: if unit.is_finite() && (0.0..=247.0).contains(&unit) { unit as u8 } else { 1 },
            dev,
        }
    }

    async fn regs(&self, address: u16, quantity: u16) -> Result<Vec<f64>, String> {
        let req = RegisterReadRequest {
            target: Some(RegisterTarget { host: self.host.clone(), port: self.port }),
            fc: 3,
            address,
            quantity,
            unit_id: Some(self.unit),
            timeout_ms: Some(TIMEOUT_MS),
        };
        self.ctx.ports.register_read.get().read(req).await.map(|w| w.into_iter().map(f64::from).collect()).map_err(|e| e.node_text())
    }
}

#[async_trait]
impl MypvClient for CtxMypvClient {
    async fn read(&self) -> Result<Value, String> {
        let regs = self.regs(MYPV_REG_POWER, 4).await?;
        let setup = self.regs(MYPV_REG_CTRL, MYPV_REG_DEVICE_STATE - MYPV_REG_CTRL + 1).await?;
        Ok(measured_from(&regs, &setup))
    }
    async fn write_power(&self, watts: f64) -> Result<f64, String> {
        let value = clamp_power(watts);
        let point = format!("reg{MYPV_REG_POWER}@{}:{}", self.host, self.port);
        let target = Some(LegacyTarget { host: self.host.clone(), port: Some(self.port), timeout_ms: Some(TIMEOUT_MS) });
        let wire = LegacyWire {
            func: LegacyFn::WriteSingle,
            address: MYPV_REG_POWER.into(),
            words: vec![value as u16],
            unit: Some(self.unit),
            target,
        };
        self.dev.legacy(&point, wire).await.map(|()| value)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn messwerte_und_klemme() {
        let m = measured_from(&[1500.0, 523.0, 0.0, 9.0], &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 3.0]);
        assert_eq!(m, json!({"powerW": 1500, "tempC": 52.3, "status": 9, "statusText": "Betrieb", "ctrlMode": 1, "deviceOn": true}));
        assert_eq!(clamp_power(-4.0), 0.0);
        assert_eq!(clamp_power(70_000.0), 65535.0);
        assert_eq!(clamp_power(f64::NAN), 0.0);
        assert_eq!(clamp_power(1234.5), 1235.0);
    }

    #[test]
    fn senken_ziel_aus_der_konfig() {
        let cfg = json!({"devices": [{"schedulable": true, "id": "h1", "name": "H", "kind": "modulating", "plan": {"maxPowerW": 3000},
            "endpoint": {"type": "mypv", "host": "192.168.1.50", "port": 1502, "unit": 3}}]});
        let e = endpoint(&cfg, "h1").unwrap();
        assert_eq!((e.host.as_deref(), e.port, e.unit_id), (Some("192.168.1.50"), Some(1502), Some(3)));
        assert!(endpoint(&cfg, "h2").is_none());
        assert_eq!(gate_device("h1"), "mypv-h1");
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
        fn legacy_offered(&self, d: &str, f: dvhub_gate::LegacyFn) -> bool {
            d == "mypv-h1" && f.is_modbus()
        }
    }

    /// Gerät `mypv-h1`, Klasse `heater`, FC 6 auf Register 1000, Takt `mypv`; im Not-Halt nur die eine Rücknahme
    /// (`halt_release::run_once`, Node `emergencyStop()`).
    #[tokio::test]
    async fn weg_durchs_tor_und_ruecknahme() {
        struct Leer;
        impl dvhub_gate::EventOut for Leer {
            fn emit(&self, _: &dvhub_record::write::WriteEvent) {}
        }
        let rec = std::sync::Arc::new(Rec::default());
        let settings = dvhub_gate::Settings {
            implementation: dvhub_record::write::Impl::Rust,
            mode: dvhub_record::write::Mode::Live,
            read_only: false,
            released: [dvhub_gate::TargetClass::Heater].into_iter().collect(),
            state_path: None,
            config_rev: None,
            license_pro: false,
        };
        let gate = dvhub_gate::Gate::new(
            rec.clone(),
            dvhub_types::FakeClock::new(1),
            std::sync::Arc::new(Leer),
            settings,
            dvhub_gate::Policies::default(),
        );
        let gate = std::sync::Arc::new(gate);
        let mut ctx = Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            std::sync::Arc::new(dvhub_types::FakeClock::new(1)),
            dvhub_core::Paths::for_tests(std::env::temp_dir()),
        );
        ctx.gate = gate.clone();
        let c = std::sync::Arc::new(CtxMypvClient::new(ctx.clone(), "h1", &json!({"host": "127.0.0.1", "port": 30867, "unit": 2})));
        assert_eq!(c.write_power(1234.4).await, Ok(1234.0));
        let w = rec.0.lock().unwrap().clone();
        assert_eq!(
            (w[0].wire.fc, w[0].wire.address, w[0].wire.values.clone(), w[0].wire.unit_id),
            (Some(6), Some(1000), Some(vec![1234]), Some(2))
        );
        let p = gate.policy("mypv-h1", "reg1000@127.0.0.1:30867").unwrap();
        assert_eq!((p.class, p.unit.as_deref()), (dvhub_gate::TargetClass::Heater, Some("W")));
        assert!(matches!(p.neutral, dvhub_gate::NeutralPolicy::RestoreBefore { .. }));
        gate.enter_halt("api", dvhub_record::write::Tick { loop_: dvhub_record::write::Loop::Event, seq: 1 }).await;
        assert_eq!(rec.0.lock().unwrap().len(), 1, "der Not-Halt-Durchgang des Tors schreibt den Heizstab nicht");
        assert!(c.write_power(500.0).await.unwrap_err().contains("blocked_nothalt"));
        let c2 = std::sync::Arc::clone(&c);
        let r = dvhub_core::halt_release::run_once(&ctx, "mypv-h1", "mypv_emergency_stop", async move { json!(c2.write_power(0.0).await) })
            .await;
        assert_eq!(r, json!({"Ok": 0.0}));
        assert_eq!(rec.0.lock().unwrap().len(), 2, "Rücknahme 0 W auf dem Draht");
    }
}

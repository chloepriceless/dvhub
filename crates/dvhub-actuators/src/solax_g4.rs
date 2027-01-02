//! `services/inverter/actuators/solax-g4.js` @84694cce — SolaX X1/X3-Hybrid G4, VPP-Modus 4 „Push Power“.
//!
//! 15-Wort-Block ab 0x7C (FC 16), Rücklesen über 0x01A0 (FC 03) bzw. FC 04 0x0100 (V3.21), Freischaltung 0x0000 mit dem
//! Advance Password aus 0x00E1 (sonst Werks-Passwort 2014). Lebenszeichen = derselbe Block (setzt WaitTimeout neu).

use crate::a_util::{coded, exception_12, f, modbus_exception};
use crate::battery_core::{AMethod, DriverA, Io, IoWrite, Lv};
use crate::battery_words::to_int32;
use crate::js::{JsError, JsResult, js_truthy, math_round, num, obj};
use crate::p_util::n2s;
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Mutex;

pub const UNLOCK: u32 = 0x0000;
pub const ADVANCE_PW: u32 = 0x00e1;
pub const TYPE: u32 = 0x0015;
pub const VPP_OLD: u32 = 0x007c;
pub const VPP_READBACK: u32 = 0x01a0;
pub const VPP_READBACK_V321: u32 = 0x0100;
pub const G4_TYPES: [u16; 2] = [0x0e, 0x0f];
const DEFAULT_PASSWORD: u16 = 2014;
const MODE_DISABLE: u16 = 0;
const MODE_PUSH_POWER: u16 = 4;
const EXEC_INTERRUPT: u16 = 1;

/// `solaxBatWTarget(batteryW)`: SolaX + = Entladen.
pub fn bat_w_target(battery_w: f64) -> f64 {
    math_round(-battery_w)
}

fn clamp_t(t: f64) -> u16 {
    math_round(t).clamp(4.0, 65535.0) as u16
}

/// `solaxPushPowerBlock(batteryW, waitTimeoutS)`.
pub fn push_power_block(battery_w: f64, wait_s: f64) -> Vec<u16> {
    let bat = to_int32(bat_w_target(battery_w)) as u32;
    let t = clamp_t(wait_s);
    vec![MODE_PUSH_POWER, EXEC_INTERRUPT, 0, 0, 0, 0, t, 0, 0, 0, 0, 0, t, (bat & 0xffff) as u16, (bat >> 16) as u16]
}

/// `solaxDisableBlock(waitTimeoutS)`.
pub fn disable_block(wait_s: f64) -> Vec<u16> {
    let t = clamp_t(wait_s);
    vec![MODE_DISABLE, EXEC_INTERRUPT, 0, 0, 0, 0, t, 0, 0, 0, 0, 0, t, 0, 0]
}

fn wait(opts: &Value) -> f64 {
    let w = f(opts, "waitTimeoutS");
    math_round(if w.is_nan() || w == 0.0 { 30.0 } else { w }).clamp(4.0, 600.0)
}

#[derive(Clone, Copy, PartialEq)]
enum Readback {
    New,
    V321,
}

/// `createSolaxG4Driver()` (je Instanz: Rücklese-Weg je Verbindung).
pub struct SolaxG4 {
    readback: Mutex<Option<Readback>>,
}

impl Default for SolaxG4 {
    fn default() -> Self {
        Self::new()
    }
}

struct Vpp {
    mode: u16,
    bat_w: Option<f64>,
}

impl SolaxG4 {
    pub fn new() -> Self {
        Self { readback: Mutex::new(None) }
    }
    fn rb(&self) -> Option<Readback> {
        *self.readback.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn set_rb(&self, r: Option<Readback>) {
        *self.readback.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = r;
    }
    async fn read_vpp(&self, io: &Io) -> JsResult<Vpp> {
        if self.rb() != Some(Readback::V321) {
            match io.read(3, VPP_READBACK, 3).await {
                Ok(r) => {
                    self.set_rb(Some(Readback::New));
                    let bat = (r[0] == MODE_PUSH_POWER).then(|| f64::from(((u32::from(r[2]) << 16) | u32::from(r[1])) as i32));
                    return Ok(Vpp { mode: r[0], bat_w: bat });
                }
                Err(e) => {
                    if !exception_12(&e.message) {
                        return Err(e);
                    }
                    self.set_rb(Some(Readback::V321));
                }
            }
        }
        let mode = io.read(4, VPP_READBACK_V321, 1).await?[0];
        Ok(Vpp { mode, bat_w: None })
    }
    async fn unlock(&self, io: &Io) -> JsResult<()> {
        let pw = match io.read(3, ADVANCE_PW, 1).await {
            Ok(r) => r[0],
            Err(e) => {
                if !modbus_exception(&e.message) {
                    return Err(e);
                }
                io.log("battery_actuator_solax_default_password", obj([("reason", "advance_password_unreadable".into())]), Lv::Info);
                DEFAULT_PASSWORD
            }
        };
        io.write("solaxUnlock", IoWrite { fc: Some(6), address: UNLOCK, words: vec![pw], value: Some(0.0), ..IoWrite::default() }).await?;
        Ok(())
    }
    async fn send_block(&self, io: &Io, cmd: &Value, opts: &Value, keepalive: bool) -> JsResult<()> {
        let bw = f(cmd, "batteryW");
        let w = IoWrite {
            fc: Some(16),
            address: VPP_OLD,
            words: push_power_block(bw, wait(opts)),
            value: Some(bat_w_target(bw)),
            kind: keepalive.then(|| "keepalive".into()),
            action: keepalive.then(|| "keepalive".into()),
            ..IoWrite::default()
        };
        io.write("solaxVppBlock", w).await.map(|_| ())
    }
    async fn send_block_unlocked(&self, io: &Io, cmd: &Value, opts: &Value, keepalive: bool) -> JsResult<()> {
        if let Err(e) = self.send_block(io, cmd, opts, keepalive).await {
            if !modbus_exception(&e.message) {
                return Err(e);
            }
            self.unlock(io).await?;
            self.send_block(io, cmd, opts, keepalive).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl DriverA for SolaxG4 {
    fn label(&self) -> String {
        "SolaX G4".into()
    }
    fn defaults(&self) -> Value {
        serde_json::json!({"waitTimeoutS": 30, "keepaliveMs": 10000})
    }
    fn has(&self, m: AMethod) -> bool {
        matches!(m, AMethod::ReadInfo | AMethod::Keepalive | AMethod::KeepaliveEveryMs | AMethod::Verify)
    }
    fn update_refreshes_watchdog(&self) -> bool {
        true
    }
    fn keepalive_every_ms(&self, opts: &Value) -> JsResult<Value> {
        let k = f(opts, "keepaliveMs");
        let k = if k.is_nan() || k == 0.0 { 10000.0 } else { k };
        Ok(num(2000f64.max(k.min(wait(opts) * 1000.0 / 3.0))))
    }
    async fn read_info(&self, io: &Io, _ctx: Value) -> JsResult<Value> {
        self.set_rb(None);
        let ty = io.read(3, TYPE, 1).await?[0];
        if ty != 0 && !G4_TYPES.contains(&ty) {
            return Err(coded(
                "device_not_supported",
                format!("SolaX: Gerätetyp 0x{ty:x} (FC03 0x0015) ist kein X1/X3-Hybrid G4 — DVhub schreibt nichts."),
            ));
        }
        Ok(obj([("type", ty.into()), ("ratedW", Value::Null)]))
    }
    async fn probe(&self, io: &Io, _ctx: Value) -> JsResult<Value> {
        let v = match self.read_vpp(io).await {
            Ok(v) => v,
            Err(e) => {
                return Ok(obj([("ok", false.into()), ("readError", true.into()), ("error", format!("read_vpp: {}", e.message).into())]));
            }
        };
        if v.mode != MODE_DISABLE {
            return Ok(obj([
                ("ok", false.into()),
                ("error", "foreign_control".into()),
                (
                    "text",
                    format!(
                        "SolaX: VPP-Fernsteuerung ist schon aktiv (Modus {}) — eine andere Steuerung führt den Wechselrichter.",
                        v.mode
                    )
                    .into(),
                ),
            ]));
        }
        Ok(obj([("ok", true.into()), ("info", obj([("type", Value::Null), ("ratedW", Value::Null)])), ("saved", Value::Null)]))
    }
    async fn enter(&self, io: &Io, decision: &mut Value, ctx: Value) -> JsResult<Value> {
        self.unlock(io).await?;
        self.send_block(io, decision, &ctx["opts"], false).await?;
        Ok(Value::Null)
    }
    async fn update(&self, io: &Io, decision: &mut Value, _prev: Value, ctx: Value) -> JsResult<Value> {
        self.send_block_unlocked(io, decision, &ctx["opts"], false).await?;
        Ok(obj([("written", true.into())]))
    }
    async fn keepalive(&self, io: &Io, ctx: Value) -> JsResult<Value> {
        let cmd = io.last_command();
        if !js_truthy(Some(&cmd)) {
            return Ok(Value::Null);
        }
        self.send_block_unlocked(io, &cmd, &ctx["opts"], true).await?;
        Ok(Value::Null)
    }
    async fn exit(&self, io: &Io, ctx: Value) -> JsResult<Value> {
        let off = || {
            io.write(
                "solaxVppMode",
                IoWrite {
                    fc: Some(16),
                    address: VPP_OLD,
                    words: disable_block(wait(&ctx["opts"])),
                    kind: Some("neutralize".into()),
                    action: Some("haltNeutralize".into()),
                    readback: Some(false),
                    ..IoWrite::default()
                },
            )
        };
        if let Err(e) = off().await {
            if !modbus_exception(&e.message) {
                return Err(e);
            }
            self.unlock(io).await?;
            off().await?;
        }
        let mut v = self.read_vpp(io).await?;
        for ms in crate::battery_core::READBACK_AGAIN_MS {
            if v.mode == MODE_DISABLE {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            v = self.read_vpp(io).await?;
        }
        if v.mode != MODE_DISABLE {
            return Err(JsError::coded("readback_mismatch", format!("SolaX: VPP-Modus nach dem Abschalten {} statt 0.", v.mode)));
        }
        Ok(obj([]))
    }
    async fn verify(&self, io: &Io, expected: Value, _ctx: Value) -> JsResult<Value> {
        let v = self.read_vpp(io).await?;
        if v.mode == MODE_DISABLE {
            return Ok(obj([("state", "idle".into()), ("text", "SolaX: VPP-Modus aus — WaitTimeout abgelaufen oder Neustart.".into())]));
        }
        if v.mode != MODE_PUSH_POWER {
            return Ok(obj([
                ("state", "foreign".into()),
                ("text", format!("SolaX: VPP-Modus {} statt {MODE_PUSH_POWER}.", v.mode).into()),
            ]));
        }
        if let Some(b) = v.bat_w
            && js_truthy(Some(&expected))
        {
            let want = bat_w_target(f(&expected, "batteryW"));
            if b != want {
                return Ok(obj([
                    ("state", "mismatch".into()),
                    ("got", num(b)),
                    ("text", format!("SolaX: BatWTarget {} W statt {} W.", n2s(b), n2s(want)).into()),
                ]));
            }
        }
        Ok(obj([("state", "ours".into())]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bloecke() {
        let b = push_power_block(-2000.0, 30.0);
        assert_eq!(b.len(), 15);
        assert_eq!((b[0], b[6], b[12], b[13], b[14]), (4, 30, 30, 2000, 0));
        let b = push_power_block(1000.0, 1.0);
        assert_eq!((b[6], b[13], b[14]), (4, 0xfc18, 0xffff));
        assert_eq!(disable_block(30.0)[0], 0);
    }
}

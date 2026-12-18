//! `services/inverter/actuators/kostal-plenticore.js` @84694cce — KOSTAL PLENTICORE plus (Treibervertrag P).
//!
//! 0x40A DC-Leistungssollwert (Float32, Wortreihenfolge CDAB = „le“; − = Laden, + = Entladen), nur wenn 0x05 = 0
//! (CDAB) und 0x438 = 2 („extern über Modbus“). Kein Eigenverbrauch auf Abruf: Freigabe = 0 W schreiben.

use crate::battery_core::{DriverP, PCtx, WriteSpec};
use crate::battery_words::{WordOrder, decode_float32, encode_float32};
use crate::js::{JsResult, get, js_num};
use crate::p_util::{n2s, ok, read1, refuse};
use async_trait::async_trait;
use serde_json::Value;

pub const BYTE_ORDER: u32 = 0x05;
pub const BATTERY_MANAGEMENT_MODE: u32 = 0x438;
pub const DC_POWER_SETPOINT: u32 = 0x40a;
pub const MODBUS_MANAGEMENT: u16 = 0x02;

/// `kostalManagementMode(raw)`: U8 im 16-bit-Register, beide Bytelagen.
pub fn kostal_management_mode(raw: u16) -> Option<u16> {
    if raw & 0xff00 == 0 {
        return Some(raw & 0xff);
    }
    if raw & 0x00ff == 0 {
        return Some(raw >> 8);
    }
    None
}

async fn write_setpoint(ctx: &PCtx, watts: f64) -> JsResult<()> {
    let words = encode_float32(watts, WordOrder::Le)?;
    let spec = WriteSpec::new("kostalDcPowerSetpointW", DC_POWER_SETPOINT, words.to_vec())
        .value(watts)
        .verify(move |regs| decode_float32(regs, WordOrder::Le).is_some_and(|v| (v - watts).abs() <= 0.5));
    ctx.write(spec).await.map(|_| ())
}

/// Der Treiber (`kostalPlenticoreDriver`).
pub struct KostalPlenticore;

pub const NAME: &str = "kostal-plenticore";

#[async_trait]
impl DriverP for KostalPlenticore {
    fn name(&self) -> String {
        NAME.into()
    }
    fn defaults(&self) -> Value {
        serde_json::json!({"bandW": 0, "regulateEveryMs": 5000, "renewEveryMs": 5000, "stepW": 50})
    }
    fn self_native(&self) -> bool {
        false
    }
    fn has_cleanup(&self) -> bool {
        false
    }
    fn has_limits(&self) -> bool {
        false
    }

    async fn prepare(&self, ctx: &PCtx) -> JsResult<Value> {
        let order = read1(ctx, BYTE_ORDER).await?;
        if order != 0.0 {
            return Ok(refuse(format!("kostal_byte_order_not_cdab (Register 0x05 = {})", n2s(order))));
        }
        let raw = ctx.read(BATTERY_MANAGEMENT_MODE, 1, 3).await?.first().copied().unwrap_or(0);
        if kostal_management_mode(raw) != Some(MODBUS_MANAGEMENT) {
            return Ok(refuse(format!("kostal_battery_management_not_modbus (Register 0x438 = 0x{raw:x})")));
        }
        let cur = decode_float32(&ctx.read(DC_POWER_SETPOINT, 2, 3).await?, WordOrder::Le);
        if let Some(c) = cur.filter(|c| c.abs() >= 1.0) {
            return Ok(refuse(format!("kostal_foreign_control (Register 0x40A = {} W)", n2s(crate::js::math_round(c)))));
        }
        Ok(ok())
    }

    async fn apply(&self, cmd: &Value, ctx: &PCtx, _prev: &Value, _renew: bool) -> JsResult<()> {
        let p = js_num(get(cmd, "powerW"));
        let p = if p.is_nan() { 0.0 } else { p };
        let w = match get(cmd, "kind").and_then(Value::as_str) {
            Some("charge") => -p.abs(),
            Some("discharge") => p.abs(),
            _ => 0.0,
        };
        write_setpoint(ctx, w).await
    }

    async fn inspect(&self, ctx: &PCtx, _cmd: &Value) -> JsResult<String> {
        let raw = ctx.read(BATTERY_MANAGEMENT_MODE, 1, 3).await?.first().copied().unwrap_or(0);
        Ok(if kostal_management_mode(raw) == Some(MODBUS_MANAGEMENT) { "ours" } else { "neutral" }.into())
    }

    async fn release(&self, ctx: &PCtx, _reason: &str, _halt: bool) -> JsResult<()> {
        write_setpoint(ctx, 0.0).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verwaltungsmodus_beide_bytelagen() {
        assert_eq!(kostal_management_mode(0x0002), Some(2));
        assert_eq!(kostal_management_mode(0x0200), Some(2));
        assert_eq!(kostal_management_mode(0x0201), None);
    }
}

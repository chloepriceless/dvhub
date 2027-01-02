//! `services/inverter/actuators/solis.js` @84694cce — Solis-Fernsteuerung V0000: 43135 Modus (0 aus, 1 Laden,
//! 2 Entladen), 43136 Ladeleistung / 43129 Entladeleistung in 10 W, 43132 Netzregelung (≠ 0 → fremd). Nur die
//! Gerätetypen aus Register 35000, die Solis für V0000 freigibt.

use crate::battery_actuators::{ApplyCtx, Class, RegIo, Vendor, readback_mismatch};
use crate::js::{JsResult, get, js_num, math_round, obj};
use async_trait::async_trait;
use serde_json::{Value, json};

pub const DISCHARGE_POWER: u32 = 43129;
pub const GRID_REGULATION: u32 = 43132;
pub const BATTERY_MODE: u32 = 43135;
pub const CHARGE_POWER: u32 = 43136;
pub const MODE_OFF: u16 = 0;
pub const MODE_CHARGE: u16 = 1;
pub const MODE_DISCHARGE: u16 = 2;
pub const TYPE_REG: u32 = 35000;
pub const V0000_TYPES: [u16; 7] = [0x2060, 0x2070, 0x2071, 0x2171, 0x2073, 0x2173, 0x2273];
const UNIT_W: f64 = 10.0;
const MAX_W: f64 = 300_000.0;

/// `solisCommand(cmd)` → (Modus, Leistungsregister, Leistungswort).
pub fn solis_command(cmd: &Value) -> (u16, u32, u16) {
    let pw = js_num(get(cmd, "powerW"));
    let p = math_round(if pw.is_nan() { 0.0 } else { pw }).clamp(0.0, MAX_W);
    match get(cmd, "command").and_then(Value::as_str) {
        Some("discharge") => (MODE_DISCHARGE, DISCHARGE_POWER, math_round(p / UNIT_W).max(1.0) as u16),
        Some("charge") => (MODE_CHARGE, CHARGE_POWER, math_round(p / UNIT_W) as u16),
        _ => (MODE_CHARGE, CHARGE_POWER, 0),
    }
}

async fn read_device(io: &RegIo) -> JsResult<Value> {
    let a = io.read(3, DISCHARGE_POWER, 4).await?;
    let b = io.read(3, BATTERY_MODE, 2).await?;
    Ok(obj([("dischargeWord", a[0].into()), ("gridRegulation", a[3].into()), ("mode", b[0].into()), ("chargeWord", b[1].into())]))
}

async fn write_one(io: &RegIo, address: u32, word: u16, point: &str) -> JsResult<()> {
    io.submit(point, f64::from(word), address, &[word], false).await?;
    io.note_applied();
    let back = io.read_back(address, &[word]).await?[0];
    if back != word {
        io.note_not_applied();
        return Err(readback_mismatch("solis", &address.to_string(), &word.into(), &back.into()));
    }
    Ok(())
}

fn w(v: &Value, k: &str) -> u16 {
    (js_num(get(v, k)) as i64 & 0xffff) as u16
}

/// `restorePower(io, saved, cur, strict)`.
async fn restore_power(io: &RegIo, saved: &Value, cur: &Value, strict: Option<&[Value]>) -> JsResult<()> {
    let charge = w(saved, "chargeWord");
    let discharge = w(saved, "dischargeWord");
    let ours = |reg: u32, word: u16| {
        strict.is_none_or(|recent| {
            recent.iter().any(|c| {
                let (_, r, x) = solis_command(c);
                r == reg && x == word
            })
        })
    };
    let (cc, cd) = (w(cur, "chargeWord"), w(cur, "dischargeWord"));
    if cc != charge && ours(CHARGE_POWER, cc) {
        write_one(io, CHARGE_POWER, charge, "solisChargePower").await?;
    }
    if cd != discharge && ours(DISCHARGE_POWER, cd) {
        write_one(io, DISCHARGE_POWER, discharge, "solisDischargePower").await?;
    }
    Ok(())
}

pub struct Solis;

#[async_trait]
impl Vendor for Solis {
    fn name(&self) -> &'static str {
        "solis"
    }
    fn defaults(&self) -> Value {
        json!({"keepaliveMs": 60000, "deviceRecheckMs": 30000, "maxPowerW": MAX_W})
    }
    async fn read_device(&self, io: &RegIo) -> JsResult<Value> {
        read_device(io).await
    }
    async fn check_device(&self, io: &RegIo) -> JsResult<Option<Value>> {
        let ty = io.read(4, TYPE_REG, 1).await?[0];
        if V0000_TYPES.contains(&ty) {
            return Ok(Some(obj([("ok", true.into())])));
        }
        Ok(Some(obj([
            ("ok", false.into()),
            ("error", "device_not_supported".into()),
            (
                "text",
                format!("Solis: Gerätetyp 0x{ty:04x} (Register 35000) ist für die Fernsteuerung V0000 nicht freigegeben (nur RHI-3P-HVES-5G und S6-EH3P) — DVhub steuert den Akku nicht, Anzeige und Abregelung bleiben.").into(),
            ),
        ])))
    }
    fn classify(&self, dev: &Value, owned: bool) -> Class {
        if w(dev, "gridRegulation") != 0 {
            return Class::Foreign;
        }
        let m = w(dev, "mode");
        if owned && (m == MODE_CHARGE || m == MODE_DISCHARGE) {
            return Class::Ours;
        }
        if m == MODE_OFF { Class::Neutral } else { Class::Foreign }
    }
    async fn capture(&self, _io: &RegIo, dev: &Value) -> JsResult<Value> {
        let g = |k| get(dev, k).cloned().unwrap_or(Value::Null);
        Ok(obj([("mode", g("mode")), ("chargeWord", g("chargeWord")), ("dischargeWord", g("dischargeWord"))]))
    }
    async fn apply(&self, io: &RegIo, cmd: &Value, ctx: ApplyCtx<'_>) -> JsResult<Option<Value>> {
        let (mode, reg, word) = solis_command(cmd);
        if !ctx.keepalive {
            write_one(io, reg, word, if reg == CHARGE_POWER { "solisChargePower" } else { "solisDischargePower" }).await?;
        }
        write_one(io, BATTERY_MODE, mode, "solisBatteryMode").await?;
        Ok(None)
    }
    async fn restore(&self, io: &RegIo, saved: &Value) -> JsResult<()> {
        write_one(io, BATTERY_MODE, w(saved, "mode"), "solisBatteryMode").await?;
        let cur = read_device(io).await?;
        restore_power(io, saved, &cur, None).await
    }
    /// Teilfehler bei der Übernahme (Leistungswort steht, der Modus noch nicht — oder unklar, ob er ankam): Modus und
    /// Leistungsworte des Kunden zurück.
    async fn rollback_entry(&self, io: &RegIo, saved: &Value) -> JsResult<bool> {
        self.restore(io, saved).await?;
        Ok(true)
    }
    fn has_cleanup(&self) -> bool {
        true
    }
    async fn cleanup(&self, io: &RegIo, saved: &Value, dev: &Value, recent: &[Value], _opts: &Value) -> JsResult<()> {
        restore_power(io, saved, dev, Some(recent)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn befehle() {
        assert_eq!(solis_command(&json!({"command": "charge", "powerW": 2104})), (1, 43136, 210));
        assert_eq!(solis_command(&json!({"command": "discharge", "powerW": 3})), (2, 43129, 1));
        assert_eq!(solis_command(&json!({"command": "stop"})), (1, 43136, 0));
    }
}

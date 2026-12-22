//! `services/inverter/actuators/solaredge-storedge.js` @84694cce — SolarEdge StorEdge (Treibervertrag P).
//!
//! Remote Control: 0xE004 Steuermodus 4, 0xE00A Rückfallmodus, 0xE00B Zeitlimit (U32 s), 0xE00D Befehl, 0xE00E/0xE010
//! Lade-/Entladegrenze (Float32). Vorbedingungen: 0xF142 = 1 und 0xF104 = 4 (erweiterte Leistungssteuerung), 0xE000 = 0
//! (keine Einspeisebegrenzung). Wortreihenfolge über 0xE144. Freigabe: Befehl Eigenverbrauch, dann nur DVhubs eigene
//! Werte zurück (H-8).

use crate::battery_core::{DriverP, Lv, PCtx, WriteSpec};
use crate::battery_words::{WordOrder, decode_float32, decode32, detect_word_order, encode_float32, encode32};
use crate::js::{JsResult, get, js_truthy, num, obj};
use crate::p_util::{blocked, n2s, ok, power_of, read1, refuse, saved_int, saved_num, saved_true, write_u16};
use async_trait::async_trait;
use serde_json::Value;

pub const ADVANCED_PWR_CONTROL_EN: u32 = 0xf142;
pub const REACTIVE_PWR_CONFIG: u32 = 0xf104;
pub const EXPORT_CONTROL_MODE: u32 = 0xe000;
pub const STORAGE_CONTROL_MODE: u32 = 0xe004;
pub const AC_CHARGE_POLICY: u32 = 0xe005;
pub const DEFAULT_MODE: u32 = 0xe00a;
pub const COMMAND_TIMEOUT: u32 = 0xe00b;
pub const COMMAND_MODE: u32 = 0xe00d;
pub const CHARGE_LIMIT: u32 = 0xe00e;
pub const DISCHARGE_LIMIT: u32 = 0xe010;
pub const BATTERY1_MAX_CHARGE: u32 = 0xe144;

pub const CTRL_MSC: f64 = 1.0;
pub const CTRL_REMOTE: f64 = 4.0;
pub const CMD_OFF: f64 = 0.0;
pub const CMD_PV_EXCESS: f64 = 1.0;
pub const CMD_PV_FIRST: f64 = 2.0;
pub const CMD_PV_AC: f64 = 3.0;
pub const CMD_MAX_EXPORT: f64 = 4.0;
pub const CMD_LOAD: f64 = 5.0;
pub const CMD_MSC: f64 = 7.0;

fn plausible_battery_w(v: f64) -> bool {
    (100.0..=100_000.0).contains(&v)
}

fn near(a: Option<f64>, b: f64, tol: f64) -> bool {
    a.is_some_and(|a| (a - b).abs() <= tol)
}

/// `solaredgeCommand(cmd, { acChargeAllowed })`.
#[derive(Debug, Clone, PartialEq)]
pub struct SeCommand {
    pub mode: f64,
    pub limit_reg: Option<u32>,
    pub limit_point: Option<&'static str>,
    pub limit_w: Option<f64>,
}

pub fn solaredge_command(cmd: &Value, ac_charge_allowed: bool) -> SeCommand {
    let kind = get(cmd, "kind").and_then(Value::as_str);
    let none = |mode| SeCommand { mode, limit_reg: None, limit_point: None, limit_w: None };
    if kind == Some("self") {
        return none(CMD_MSC);
    }
    if kind == Some("idle") {
        return none(CMD_OFF);
    }
    let p = power_of(cmd);
    if kind == Some("charge") {
        return SeCommand {
            mode: if js_truthy(get(cmd, "gridCharge")) && ac_charge_allowed { CMD_PV_AC } else { CMD_PV_FIRST },
            limit_reg: Some(CHARGE_LIMIT),
            limit_point: Some("solaredgeChargeLimitW"),
            limit_w: Some(p),
        };
    }
    SeCommand {
        mode: if js_truthy(get(cmd, "toGrid")) { CMD_MAX_EXPORT } else { CMD_LOAD },
        limit_reg: Some(DISCHARGE_LIMIT),
        limit_point: Some("solaredgeDischargeLimitW"),
        limit_w: Some(p),
    }
}

async fn word_order(ctx: &PCtx) -> JsResult<Option<WordOrder>> {
    if let Some(Value::String(o)) = ctx.saved_get("wordOrder")
        && (o == "be" || o == "le")
    {
        return Ok(Some(WordOrder::parse(Some(&o))));
    }
    let regs = ctx.read(BATTERY1_MAX_CHARGE, 2, 3).await?;
    let order = detect_word_order(&regs, decode_float32, plausible_battery_w);
    if let Some(o) = order {
        ctx.saved_set("wordOrder", o.as_str().into());
        ctx.persist();
    }
    Ok(order)
}

async fn read_u32(ctx: &PCtx, address: u32, order: WordOrder) -> JsResult<Option<f64>> {
    Ok(decode32(&ctx.read(address, 2, 3).await?, order, false))
}

fn ac_allowed(ctx: &PCtx) -> bool {
    saved_num(ctx, "acChargePolicy") == 1.0 && matches!(ctx.saved_get("acChargePolicy"), Some(Value::Number(_)))
}

async fn restore_default_mode(ctx: &PCtx) -> JsResult<()> {
    let Some(dm) = saved_int(ctx, "defaultMode").filter(|_| saved_true(ctx, "defaultModeWritten")) else { return Ok(()) };
    let cur = read1(ctx, DEFAULT_MODE).await?;
    if cur == saved_num(ctx, "defaultModeSet") {
        ctx.count_config_write();
        write_u16(ctx, "solaredgeDefaultMode", DEFAULT_MODE, dm, false).await?;
    } else if cur != dm {
        ctx.log("default_mode_changed_by_customer", obj([("value", num(cur))]), Lv::Warn);
    }
    ctx.saved_set("defaultModeWritten", false.into());
    ctx.persist();
    Ok(())
}

/// Der Treiber (`solaredgeStoredgeDriver`).
pub struct SolaredgeStoredge;

pub const NAME: &str = "solaredge-storedge";

#[async_trait]
impl DriverP for SolaredgeStoredge {
    fn name(&self) -> String {
        NAME.into()
    }
    fn defaults(&self) -> Value {
        serde_json::json!({"commandTimeoutS": 60, "renewEveryMs": 20000, "regulateEveryMs": 10000, "configWritesPerDay": 20})
    }
    fn self_native(&self) -> bool {
        true
    }

    async fn limits(&self, ctx: &PCtx) -> JsResult<Value> {
        let Some(order) = word_order(ctx).await? else {
            return Err(blocked("solaredge_word_order_unknown (0xE144 nicht plausibel)"));
        };
        let regs = ctx.read(BATTERY1_MAX_CHARGE, 4, 3).await?;
        Ok(obj([
            ("maxChargeW", decode_float32(regs.get(..2).unwrap_or(&[]), order).map_or(Value::Null, num)),
            ("maxDischargeW", decode_float32(regs.get(2..4).unwrap_or(&[]), order).map_or(Value::Null, num)),
        ]))
    }

    async fn prepare(&self, ctx: &PCtx) -> JsResult<Value> {
        let Some(order) = word_order(ctx).await? else {
            return Ok(refuse("solaredge_word_order_unknown (0xE144 nicht plausibel)".into()));
        };
        let adv = read_u32(ctx, ADVANCED_PWR_CONTROL_EN, order).await?;
        let react = read_u32(ctx, REACTIVE_PWR_CONFIG, order).await?;
        if adv != Some(1.0) || react != Some(4.0) {
            let s = |x: Option<f64>| x.map_or("null".into(), n2s);
            return Ok(refuse(format!("solaredge_power_control_not_enabled (F142 = {}, F104 = {})", s(adv), s(react))));
        }
        let export_mode = read1(ctx, EXPORT_CONTROL_MODE).await?;
        if export_mode != 0.0 {
            return Ok(refuse(format!("solaredge_export_control_active (E000 = {})", n2s(export_mode))));
        }
        let ctrl_mode = read1(ctx, STORAGE_CONTROL_MODE).await?;
        if ctrl_mode == CTRL_REMOTE {
            return Ok(refuse("solaredge_foreign_control (E004 = 4)".into()));
        }
        let default_mode = read1(ctx, DEFAULT_MODE).await?;
        let ac_policy = read1(ctx, AC_CHARGE_POLICY).await?;
        let budget = ctx.opt("configWritesPerDay");
        if ctx.config_writes_left(budget) < 2.0 {
            return Ok(refuse(format!("solaredge_config_write_budget ({}/Tag)", n2s(budget))));
        }
        ctx.saved_set("storageControlMode", num(ctrl_mode));
        ctx.saved_set("defaultMode", num(default_mode));
        ctx.saved_set("acChargePolicy", num(ac_policy));
        let fallback = if ctrl_mode == CTRL_MSC { CMD_MSC } else { CMD_PV_EXCESS };
        ctx.saved_set("defaultModeSet", num(fallback));
        ctx.claim()?;
        if default_mode != fallback {
            ctx.intend("defaultModeWritten")?;
            ctx.count_config_write();
            write_u16(ctx, "solaredgeDefaultMode", DEFAULT_MODE, fallback, false).await?;
        }
        ctx.intend("storageControlModeWritten")?;
        ctx.count_config_write();
        write_u16(ctx, "solaredgeStorageControlMode", STORAGE_CONTROL_MODE, CTRL_REMOTE, false).await?;
        if ac_policy != 1.0 {
            ctx.log("ac_charge_policy_off", obj([("acChargePolicy", num(ac_policy))]), Lv::Warn);
        }
        Ok(ok())
    }

    async fn apply(&self, cmd: &Value, ctx: &PCtx, prev: &Value, renew: bool) -> JsResult<()> {
        let Some(order) = word_order(ctx).await? else { return Err(blocked("solaredge_word_order_unknown")) };
        let ac = ac_allowed(ctx);
        let want = solaredge_command(cmd, ac);
        let had = js_truthy(Some(prev)).then(|| solaredge_command(prev, ac));
        let mode_changed = had.as_ref().is_none_or(|h| h.mode != want.mode);
        let t = ctx.opt("commandTimeoutS");
        let timeout_s = crate::js::math_round(if t.is_nan() || t == 0.0 { 60.0 } else { t }).clamp(10.0, 86400.0);
        if renew || mode_changed {
            let mut spec = WriteSpec::new("solaredgeCommandTimeoutS", COMMAND_TIMEOUT, encode32(timeout_s, order)?.to_vec())
                .value(timeout_s)
                .verify(move |regs| decode32(regs, order, false).is_some_and(|v| v > 0.0 && v <= timeout_s));
            if !mode_changed {
                spec = spec.keepalive();
            }
            ctx.write(spec).await?;
        }
        if let (Some(reg), Some(lw)) = (want.limit_reg, want.limit_w)
            && (mode_changed || had.as_ref().and_then(|h| h.limit_w) != want.limit_w)
        {
            let spec = WriteSpec::new(want.limit_point.unwrap_or_default(), reg, encode_float32(lw, order)?.to_vec())
                .value(lw)
                .verify(move |regs| near(decode_float32(regs, order), lw, 0.5));
            ctx.write(spec).await?;
        }
        if renew || mode_changed {
            write_u16(ctx, "solaredgeCommandMode", COMMAND_MODE, want.mode, !mode_changed).await?;
        }
        Ok(())
    }

    async fn inspect(&self, ctx: &PCtx, _cmd: &Value) -> JsResult<String> {
        let ctrl_mode = read1(ctx, STORAGE_CONTROL_MODE).await?;
        if ctrl_mode == CTRL_REMOTE {
            return Ok("ours".into());
        }
        Ok(if saved_true(ctx, "storageControlModeWritten") { "foreign" } else { "neutral" }.into())
    }

    async fn cleanup(&self, ctx: &PCtx, _state: &str) -> JsResult<()> {
        restore_default_mode(ctx).await
    }

    async fn release(&self, ctx: &PCtx, _reason: &str, _halt: bool) -> JsResult<()> {
        if saved_true(ctx, "storageControlModeWritten") {
            let ctrl_mode = read1(ctx, STORAGE_CONTROL_MODE).await?;
            if ctrl_mode == CTRL_REMOTE {
                write_u16(ctx, "solaredgeCommandMode", COMMAND_MODE, CMD_MSC, false).await?;
            }
            if let Some(scm) = saved_int(ctx, "storageControlMode").filter(|s| ctrl_mode == CTRL_REMOTE && *s != CTRL_REMOTE) {
                ctx.count_config_write();
                write_u16(ctx, "solaredgeStorageControlMode", STORAGE_CONTROL_MODE, scm, false).await?;
            }
            ctx.saved_set("storageControlModeWritten", false.into());
            ctx.persist();
        }
        restore_default_mode(ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn befehle() {
        assert_eq!(solaredge_command(&json!({"kind": "self"}), true).mode, CMD_MSC);
        assert_eq!(solaredge_command(&json!({"kind": "idle"}), true).mode, CMD_OFF);
        assert_eq!(solaredge_command(&json!({"kind": "charge", "powerW": 100, "gridCharge": true}), true).mode, CMD_PV_AC);
        assert_eq!(solaredge_command(&json!({"kind": "charge", "powerW": 100, "gridCharge": true}), false).mode, CMD_PV_FIRST);
        let d = solaredge_command(&json!({"kind": "discharge", "powerW": 100.6, "toGrid": false}), true);
        assert_eq!((d.mode, d.limit_w), (CMD_LOAD, Some(101.0)));
    }
}

//! `services/inverter/actuators/huawei-sun2000.js` @84694cce — Huawei SUN2000 mit LUNA2000 (Treibervertrag P).
//!
//! Zwangsladen/-entladen: 47247/47249 Leistung (U32, W), 47083 Dauer (min), 47100 Befehl 1 Laden / 2 Entladen /
//! 0 Stop; 47246 Einstellmodus „Dauer“ (0) einmal je Eintritt, 47087 „Laden aus dem Netz“ nur mit Freigabe
//! (`optimizer.allowGridCharge`). Wortreihenfolge der U32 am Gerät über 47075 ermittelt. Freigabe: Stop, dann nur von
//! DVhub geänderte Konfig-Register zurück (H-8).

use crate::battery_core::{DriverP, Lv, PCtx, WriteSpec};
use crate::battery_words::{WordOrder, decode32, detect_word_order, encode32};
use crate::js::{JsResult, get, is_true, js_num, num, obj, path};
use crate::p_util::{blocked, n2s, ok, power_of, read1, refuse, saved_int, saved_num, saved_true, write_u16};
use async_trait::async_trait;
use serde_json::Value;

pub const MAX_CHARGING_POWER: u32 = 47075;
pub const FORCED_PERIOD_MIN: u32 = 47083;
pub const CHARGE_FROM_GRID: u32 = 47087;
pub const FORCIBLE_CMD: u32 = 47100;
pub const FORCIBLE_SETTING_MODE: u32 = 47246;
pub const FORCIBLE_CHARGE_W: u32 = 47247;
pub const FORCIBLE_DISCHARGE_W: u32 = 47249;
pub const FORCIBLE_STOP: f64 = 0.0;
pub const FORCIBLE_CHARGE: f64 = 1.0;
pub const FORCIBLE_DISCHARGE: f64 = 2.0;
pub const SETTING_DURATION: f64 = 0.0;

fn plausible_battery_w(v: f64) -> bool {
    (100.0..=100_000.0).contains(&v)
}

/// `huaweiCommand(cmd)`: Zwangsbefehl und Leistungsregister.
#[derive(Debug, Clone, PartialEq)]
pub struct HuaweiCommand {
    pub forcible: f64,
    pub power_reg: Option<u32>,
    pub power_point: Option<&'static str>,
    pub power_w: Option<f64>,
}

pub fn huawei_command(cmd: &Value) -> HuaweiCommand {
    let kind = get(cmd, "kind").and_then(Value::as_str);
    if kind == Some("self") {
        return HuaweiCommand { forcible: FORCIBLE_STOP, power_reg: None, power_point: None, power_w: None };
    }
    let p = power_of(cmd);
    if kind == Some("discharge") {
        return HuaweiCommand {
            forcible: FORCIBLE_DISCHARGE,
            power_reg: Some(FORCIBLE_DISCHARGE_W),
            power_point: Some("huaweiForcibleDischargeW"),
            power_w: Some(p),
        };
    }
    HuaweiCommand {
        forcible: FORCIBLE_CHARGE,
        power_reg: Some(FORCIBLE_CHARGE_W),
        power_point: Some("huaweiForcibleChargeW"),
        power_w: Some(if kind == Some("idle") { 0.0 } else { p }),
    }
}

async fn word_order(ctx: &PCtx) -> JsResult<Option<WordOrder>> {
    if let Some(Value::String(o)) = ctx.saved_get("wordOrder")
        && (o == "be" || o == "le")
    {
        return Ok(Some(WordOrder::parse(Some(&o))));
    }
    let regs = ctx.read(MAX_CHARGING_POWER, 2, 3).await?;
    let order = detect_word_order(&regs, |r, o| decode32(r, o, false), plausible_battery_w);
    if let Some(o) = order {
        ctx.saved_set("wordOrder", o.as_str().into());
        ctx.persist();
    }
    Ok(order)
}

async fn ensure_charge_from_grid(ctx: &PCtx) -> JsResult<()> {
    if !is_true(path(&ctx.cfg, "optimizer.allowGridCharge")) || saved_true(ctx, "chargeFromGridWritten") {
        return Ok(());
    }
    let cur = read1(ctx, CHARGE_FROM_GRID).await?;
    if cur != 0.0 {
        return Ok(());
    }
    let budget = ctx.opt("configWritesPerDay");
    if ctx.config_writes_left(budget) < 2.0 {
        ctx.log("charge_from_grid_budget", obj([("budget", num(budget))]), Lv::Warn);
        return Ok(());
    }
    ctx.saved_set("chargeFromGrid", num(cur));
    ctx.intend("chargeFromGridWritten")?;
    ctx.count_config_write();
    write_u16(ctx, "huaweiChargeFromGrid", CHARGE_FROM_GRID, 1.0, false).await
}

async fn restore_charge_from_grid(ctx: &PCtx) -> JsResult<()> {
    if !saved_true(ctx, "chargeFromGridWritten") {
        return Ok(());
    }
    let cur = read1(ctx, CHARGE_FROM_GRID).await?;
    if cur == 1.0 {
        ctx.count_config_write();
        let v = saved_num(ctx, "chargeFromGrid");
        write_u16(ctx, "huaweiChargeFromGrid", CHARGE_FROM_GRID, if v.is_nan() { 0.0 } else { v }, false).await?;
    } else {
        ctx.log("charge_from_grid_changed_by_customer", obj([("value", num(cur))]), Lv::Warn);
    }
    ctx.saved_set("chargeFromGridWritten", false.into());
    ctx.persist();
    Ok(())
}

async fn restore_setting_mode(ctx: &PCtx) -> JsResult<()> {
    let Some(sm) = saved_int(ctx, "settingMode").filter(|_| saved_true(ctx, "settingModeWritten")) else { return Ok(()) };
    let cur = read1(ctx, FORCIBLE_SETTING_MODE).await?;
    if cur == SETTING_DURATION {
        ctx.count_config_write();
        write_u16(ctx, "huaweiForcibleSettingMode", FORCIBLE_SETTING_MODE, sm, false).await?;
    } else if cur != sm {
        ctx.log("setting_mode_changed_by_customer", obj([("value", num(cur))]), Lv::Warn);
    }
    ctx.saved_set("settingModeWritten", false.into());
    ctx.persist();
    Ok(())
}

/// Dauer eines Zwangsladens/-entladens in Minuten (Vorgabe 5).
fn forcible_minutes(opts: &Value) -> f64 {
    let m = js_num(get(opts, "forcibleMinutes"));
    crate::js::math_round(if m.is_nan() || m == 0.0 { 5.0 } else { m }).clamp(1.0, 1440.0)
}

/// Der Treiber (`huaweiSun2000Driver`).
pub struct HuaweiSun2000;

pub const NAME: &str = "huawei-sun2000";

#[async_trait]
impl DriverP for HuaweiSun2000 {
    fn name(&self) -> String {
        NAME.into()
    }
    fn defaults(&self) -> Value {
        serde_json::json!({"forcibleMinutes": 5, "renewEveryMs": 180000, "regulateEveryMs": 10000, "configWritesPerDay": 20})
    }
    fn self_native(&self) -> bool {
        true
    }

    async fn limits(&self, ctx: &PCtx) -> JsResult<Value> {
        let Some(order) = word_order(ctx).await? else {
            return Err(blocked("huawei_word_order_unknown (47075 nicht plausibel)"));
        };
        let regs = ctx.read(MAX_CHARGING_POWER, 4, 3).await?;
        Ok(obj([
            ("maxChargeW", decode32(&regs[..2.min(regs.len())], order, false).map_or(Value::Null, num)),
            ("maxDischargeW", decode32(regs.get(2..4).unwrap_or(&[]), order, false).map_or(Value::Null, num)),
        ]))
    }

    async fn prepare(&self, ctx: &PCtx) -> JsResult<Value> {
        if word_order(ctx).await?.is_none() {
            return Ok(refuse("huawei_word_order_unknown (47075 nicht plausibel)".into()));
        }
        let forcible = read1(ctx, FORCIBLE_CMD).await?;
        if forcible != FORCIBLE_STOP {
            return Ok(refuse(format!("huawei_foreign_control (47100 = {})", n2s(forcible))));
        }
        let setting_mode = read1(ctx, FORCIBLE_SETTING_MODE).await?;
        if setting_mode != SETTING_DURATION {
            let budget = ctx.opt("configWritesPerDay");
            if ctx.config_writes_left(budget) < 2.0 {
                return Ok(refuse(format!("huawei_config_write_budget ({}/Tag)", n2s(budget))));
            }
            ctx.saved_set("settingMode", num(setting_mode));
            ctx.claim()?;
            ctx.intend("settingModeWritten")?;
            ctx.count_config_write();
            write_u16(ctx, "huaweiForcibleSettingMode", FORCIBLE_SETTING_MODE, SETTING_DURATION, false).await?;
        }
        Ok(ok())
    }

    /// Erneuert wird erst 2 min vor Ablauf der Dauer (jeder Write über den SDongle zählt), und nie später – auch nicht mit einem
    /// größeren `renewEveryMs` oder einer kürzeren `forcibleMinutes` im Profil. Bei sehr kurzer Dauer nach der halben Zeit.
    fn renew_every_ms(&self, opts: &Value) -> f64 {
        let min = forcible_minutes(opts);
        let latest = (min * 60.0 - 120.0).max(min * 30.0) * 1000.0;
        let set = js_num(get(opts, "renewEveryMs"));
        if set > 0.0 { set.min(latest) } else { latest }
    }

    async fn apply(&self, cmd: &Value, ctx: &PCtx, prev: &Value, renew: bool) -> JsResult<()> {
        let Some(order) = word_order(ctx).await? else { return Err(blocked("huawei_word_order_unknown")) };
        let want = huawei_command(cmd);
        let had = crate::js::js_truthy(Some(prev)).then(|| huawei_command(prev));
        if want.forcible == FORCIBLE_STOP {
            if had.as_ref().is_some_and(|h| h.forcible == FORCIBLE_STOP) {
                return Ok(());
            }
            return write_u16(ctx, "huaweiForcibleCmd", FORCIBLE_CMD, FORCIBLE_STOP, false).await;
        }
        let cmd_changed = had.as_ref().is_none_or(|h| h.forcible != want.forcible);
        let pw = want.power_w.unwrap_or(0.0);
        if want.forcible == FORCIBLE_CHARGE && pw > 0.0 {
            ensure_charge_from_grid(ctx).await?;
        }
        if cmd_changed || had.as_ref().and_then(|h| h.power_w) != want.power_w {
            let words = encode32(pw, order)?;
            let spec = WriteSpec::new(want.power_point.unwrap_or_default(), want.power_reg.unwrap_or_default(), words.to_vec()).value(pw);
            ctx.write(spec).await?;
        }
        let minutes = forcible_minutes(&ctx.opts);
        if cmd_changed || renew {
            let mut spec = WriteSpec::new("huaweiForcedPeriodMin", FORCED_PERIOD_MIN, vec![minutes as u16])
                .value(minutes)
                .verify(move |regs| regs.first().is_some_and(|r| f64::from(*r) > 0.0 && f64::from(*r) <= minutes));
            if !cmd_changed {
                spec = spec.keepalive();
            }
            ctx.write(spec).await?;
        }
        write_u16(ctx, "huaweiForcibleCmd", FORCIBLE_CMD, want.forcible, !cmd_changed).await
    }

    async fn inspect(&self, ctx: &PCtx, cmd: &Value) -> JsResult<String> {
        let forcible = read1(ctx, FORCIBLE_CMD).await?;
        if forcible != FORCIBLE_STOP {
            return Ok("ours".into());
        }
        Ok(if get(cmd, "kind").and_then(Value::as_str) == Some("self") { "ours" } else { "neutral" }.into())
    }

    async fn cleanup(&self, ctx: &PCtx, _state: &str) -> JsResult<()> {
        restore_setting_mode(ctx).await?;
        restore_charge_from_grid(ctx).await
    }

    async fn release(&self, ctx: &PCtx, _reason: &str, _halt: bool) -> JsResult<()> {
        write_u16(ctx, "huaweiForcibleCmd", FORCIBLE_CMD, FORCIBLE_STOP, false).await?;
        restore_setting_mode(ctx).await?;
        restore_charge_from_grid(ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn befehle() {
        assert_eq!(huawei_command(&json!({"kind": "self"})).forcible, FORCIBLE_STOP);
        let c = huawei_command(&json!({"kind": "discharge", "powerW": 1234.4}));
        assert_eq!((c.forcible, c.power_reg, c.power_w), (FORCIBLE_DISCHARGE, Some(FORCIBLE_DISCHARGE_W), Some(1234.0)));
        let c = huawei_command(&json!({"kind": "idle", "powerW": 0}));
        assert_eq!((c.forcible, c.power_reg, c.power_w), (FORCIBLE_CHARGE, Some(FORCIBLE_CHARGE_W), Some(0.0)));
    }
}

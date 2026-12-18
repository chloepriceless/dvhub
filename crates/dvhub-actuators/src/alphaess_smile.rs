//! `services/inverter/actuators/alphaess-smile.js` @84694cce — AlphaESS SMILE über den Dispatch-Block 0x0880 ff.
//! (Start, Leistung U32 mit Offset 32000, Modus 2 = SoC-Regelung, Ziel-SoC in 0,4 %, Dauer U32 in s).

use crate::battery_actuators::{ApplyCtx, Class, RegIo, Vendor};
use crate::js::{JsResult, get, js_num, math_round, num, obj};
use async_trait::async_trait;
use serde_json::{Value, json};

pub const START: u32 = 0x0880;
pub const POWER: u32 = 0x0881;
pub const MODE: u32 = 0x0885;
pub const SOC: u32 = 0x0886;
pub const TIME: u32 = 0x0887;
pub const SOC_CONTROL: u16 = 2;
const OFFSET: f64 = 32000.0;
const POWER_MAX_W: f64 = 30000.0;
const SOC_STEP: f64 = 0.4;

fn hi(v: f64) -> u16 {
    ((v as u32) >> 16) as u16
}
fn lo(v: f64) -> u16 {
    ((v as u32) & 0xffff) as u16
}
fn u32w(h: u16, l: u16) -> f64 {
    f64::from(h) * 65536.0 + f64::from(l)
}

/// `alphaDispatch(cmd, { dischargeSocPct })` → (Leistung roh, SoC-Wort).
pub fn alpha_dispatch(cmd: &Value, discharge_soc_pct: f64) -> (f64, f64) {
    let pw = js_num(get(cmd, "powerW"));
    let p = math_round(if pw.is_nan() { 0.0 } else { pw }).clamp(0.0, POWER_MAX_W);
    let soc_word = |pct: f64| math_round(pct.clamp(0.0, 100.0) / SOC_STEP);
    match get(cmd, "command").and_then(Value::as_str) {
        Some("discharge") => (OFFSET + p, soc_word(discharge_soc_pct)),
        Some("charge") => (OFFSET - p, soc_word(100.0)),
        _ => (OFFSET, soc_word(100.0)),
    }
}

fn dis_soc(opts: &Value) -> f64 {
    let v = js_num(get(opts, "dispatchDischargeSocPct"));
    if v.is_nan() || v == 0.0 { 10.0 } else { v }
}

fn time_s(opts: &Value) -> f64 {
    let v = js_num(get(opts, "dispatchTimeS"));
    math_round(if v.is_nan() || v == 0.0 { 300.0 } else { v }).clamp(60.0, 3600.0)
}

async fn read_device(io: &RegIo) -> JsResult<Value> {
    let r = io.read(3, START, 9).await?;
    Ok(obj([
        ("start", r[0].into()),
        ("power", num(u32w(r[1], r[2]))),
        ("mode", r[5].into()),
        ("soc", r[6].into()),
        ("time", num(u32w(r[7], r[8]))),
    ]))
}

async fn wc(io: &RegIo, point: &str, address: u32, words: &[u16]) -> JsResult<()> {
    let value = if words.len() == 2 { u32w(words[0], words[1]) } else { f64::from(words[0]) };
    io.write_checked(point, address, words, value, &format!("0x{address:x}")).await.map(|_| ())
}

fn n(v: Option<&Value>) -> f64 {
    let x = js_num(v);
    if x.is_finite() { f64::from(x as i64 as u32) } else { 0.0 }
}

/// `restoreParams(io, saved, cur, strict)`; `strict = Some((recent, opts))` nur nach geräteeigenem Ende.
async fn restore_params(io: &RegIo, saved: &Value, cur: &Value, strict: Option<(&[Value], &Value)>) -> JsResult<()> {
    if saved.is_null() {
        return Ok(());
    }
    let ds: Vec<(f64, f64)> =
        strict.map(|(recent, opts)| recent.iter().map(|c| alpha_dispatch(c, dis_soc(opts))).collect()).unwrap_or_default();
    let c = |k| js_num(get(cur, k));
    let ours_power = strict.is_none() || ds.iter().any(|d| d.0 == c("power"));
    let ours_time = strict.is_none_or(|(_, o)| c("time") == time_s(o));
    let ours_soc = strict.is_none() || ds.iter().any(|d| d.1 == c("soc"));
    let ours_mode = strict.is_none() || c("mode") == f64::from(SOC_CONTROL);
    let sp = n(get(saved, "power"));
    let st = n(get(saved, "time"));
    let ss = f64::from((n(get(saved, "soc")) as u32) & 0xffff);
    let sm = f64::from((n(get(saved, "mode")) as u32) & 0xffff);
    if ours_power && c("power") != sp {
        wc(io, "alphaDispatchPower", POWER, &[hi(sp), lo(sp)]).await?;
    }
    if ours_time && c("time") != st {
        wc(io, "alphaDispatchTime", TIME, &[hi(st), lo(st)]).await?;
    }
    if ours_soc && c("soc") != ss {
        wc(io, "alphaDispatchSoc", SOC, &[ss as u16]).await?;
    }
    if ours_mode && c("mode") != sm {
        wc(io, "alphaDispatchMode", MODE, &[sm as u16]).await?;
    }
    Ok(())
}

pub struct AlphaessSmile;

#[async_trait]
impl Vendor for AlphaessSmile {
    fn name(&self) -> &'static str {
        "alphaess-smile"
    }
    fn defaults(&self) -> Value {
        json!({"maxPowerW": POWER_MAX_W, "deviceRecheckMs": 30000, "keepaliveMs": 60000, "dispatchTimeS": 300, "dispatchDischargeSocPct": 10})
    }
    async fn read_device(&self, io: &RegIo) -> JsResult<Value> {
        read_device(io).await
    }
    fn classify(&self, dev: &Value, owned: bool) -> Class {
        let start = js_num(get(dev, "start"));
        if start == 0.0 {
            return Class::Neutral;
        }
        if owned && start == 1.0 && js_num(get(dev, "mode")) == f64::from(SOC_CONTROL) {
            return Class::Ours;
        }
        Class::Foreign
    }
    async fn capture(&self, _io: &RegIo, dev: &Value) -> JsResult<Value> {
        let g = |k| get(dev, k).cloned().unwrap_or(Value::Null);
        Ok(obj([("start", g("start")), ("power", g("power")), ("mode", g("mode")), ("soc", g("soc")), ("time", g("time"))]))
    }
    async fn apply(&self, io: &RegIo, cmd: &Value, ctx: ApplyCtx<'_>) -> JsResult<Option<Value>> {
        let (p, soc) = alpha_dispatch(cmd, dis_soc(ctx.opts));
        let t = time_s(ctx.opts);
        if ctx.entering {
            wc(io, "alphaDispatchStart", START, &[1]).await?;
            wc(io, "alphaDispatchPower", POWER, &[hi(p), lo(p)]).await?;
            wc(io, "alphaDispatchTime", TIME, &[hi(t), lo(t)]).await?;
            wc(io, "alphaDispatchSoc", SOC, &[soc as u16]).await?;
            wc(io, "alphaDispatchMode", MODE, &[SOC_CONTROL]).await?;
        } else {
            wc(io, "alphaDispatchPower", POWER, &[hi(p), lo(p)]).await?;
            wc(io, "alphaDispatchSoc", SOC, &[soc as u16]).await?;
            if ctx.keepalive {
                wc(io, "alphaDispatchTime", TIME, &[hi(t), lo(t)]).await?;
            }
        }
        Ok(None)
    }
    async fn restore(&self, io: &RegIo, saved: &Value) -> JsResult<()> {
        wc(io, "alphaDispatchStart", START, &[0]).await?;
        let cur = read_device(io).await?;
        restore_params(io, saved, &cur, None).await
    }
    /// Teilfehler bei der Übernahme (START=1 steht, MODE noch nicht): Startbefehl und schon geschriebene Werte zurück.
    async fn rollback_entry(&self, io: &RegIo, saved: &Value) -> JsResult<bool> {
        self.restore(io, saved).await?;
        Ok(true)
    }
    fn has_cleanup(&self) -> bool {
        true
    }
    async fn cleanup(&self, io: &RegIo, saved: &Value, dev: &Value, recent: &[Value], opts: &Value) -> JsResult<()> {
        restore_params(io, saved, dev, Some((recent, opts))).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch() {
        assert_eq!(alpha_dispatch(&json!({"command": "charge", "powerW": 2000}), 10.0), (30000.0, 250.0));
        assert_eq!(alpha_dispatch(&json!({"command": "discharge", "powerW": 1500}), 10.0), (33500.0, 25.0));
        assert_eq!(alpha_dispatch(&json!({"command": "stop", "powerW": 0}), 10.0), (32000.0, 250.0));
    }
}

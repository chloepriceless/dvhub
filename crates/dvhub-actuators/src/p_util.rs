//! Gemeinsames der Vertrag-P-Treiber (Hilfen, die in Node je Treiberdatei als lokale Funktionen stehen).

use crate::battery_core::{PCtx, WriteSpec};
use crate::js::{JsError, JsResult, get, js_num};
use serde_json::Value;

/// `writeU16(ctx, point, address, value, { keepalive })`.
pub async fn write_u16(ctx: &PCtx, point: &str, address: u32, value: f64, keepalive: bool) -> JsResult<()> {
    let w = (value as i64 & 0xffff) as u16;
    let mut spec = WriteSpec::new(point, address, vec![w]).value(value);
    if keepalive {
        spec = spec.keepalive();
    }
    ctx.write(spec).await.map(|_| ())
}

/// Erstes Register (`const [x] = await ctx.read(address, 1)`).
pub async fn read1(ctx: &PCtx, address: u32) -> JsResult<f64> {
    let r = ctx.read(address, 1, 3).await?;
    Ok(r.first().map_or(f64::NAN, |w| f64::from(*w)))
}

/// Gespeicherter Zahlenwert, nur wenn ganzzahlig (`Number.isInteger(saved.x)`).
pub fn saved_int(ctx: &PCtx, k: &str) -> Option<f64> {
    match ctx.saved_get(k) {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.fract() == 0.0),
        _ => None,
    }
}

/// `saved.x === true`.
pub fn saved_true(ctx: &PCtx, k: &str) -> bool {
    ctx.saved_get(k) == Some(Value::Bool(true))
}

/// Zahl aus dem Gespeicherten (`saved.x`, sonst NaN).
pub fn saved_num(ctx: &PCtx, k: &str) -> f64 {
    js_num(ctx.saved_get(k).as_ref())
}

/// Fehler mit `code: 'blocked'`.
pub fn blocked(msg: &str) -> JsError {
    JsError::coded("blocked", msg)
}

/// `cmd.powerW` als `Math.max(0, Math.round(Number(cmd.powerW) || 0))`.
pub fn power_of(cmd: &Value) -> f64 {
    let p = js_num(get(cmd, "powerW"));
    crate::js::math_round(if p.is_nan() { 0.0 } else { p }).max(0.0)
}

/// `{ ok: false, blocked: true, error }`.
pub fn refuse(error: String) -> Value {
    serde_json::json!({"ok": false, "blocked": true, "error": error})
}

/// `{ ok: true }`.
pub fn ok() -> Value {
    serde_json::json!({"ok": true})
}

/// JS-Zahl als Text (Meldungen).
pub fn n2s(x: f64) -> String {
    crate::js::number_to_string(x)
}

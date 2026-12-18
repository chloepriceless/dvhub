//! `services/inverter/actuators/sofar.js` @84694cce — Sofar HYD über den Passiv-Modus: 0x1110 Modus (0 Self-use,
//! 3 Passiv), 0x1184/0x1185 Frist 120 s und Rückfall „vorheriger Modus“, 0x1187 ff. Gdes/Blo/Bup (I32, + = Laden).

use crate::battery_actuators::{ApplyCtx, Class, RegIo, Vendor};
use crate::battery_words::{s32_words, words_s32};
use crate::js::{JsResult, get, js_num, math_round, num, obj, words_json, words_of};
use async_trait::async_trait;
use serde_json::{Value, json};

pub const MODE: u32 = 0x1110;
pub const TIMEOUT: u32 = 0x1184;
pub const PASSIVE: u32 = 0x1187;
pub const MODE_SELF_USE: u16 = 0;
pub const MODE_PASSIVE: u16 = 3;
pub const TIMEOUT_S: u16 = 120;
const TIMEOUT_ACTION_PREVIOUS: u16 = 1;

/// `sofarPassiveWords(cmd)`.
pub fn passive_words(cmd: &Value) -> Vec<u16> {
    let pw = js_num(get(cmd, "powerW"));
    let p = math_round(if pw.is_nan() { 0.0 } else { pw });
    let batt = match get(cmd, "command").and_then(Value::as_str) {
        Some("charge") => p,
        Some("discharge") => -p,
        _ => 0.0,
    };
    let sp = js_num(get(cmd, "setpointW"));
    let gdes = if sp.is_finite() { math_round(sp) } else { 0.0 };
    let mut v = s32_words(gdes).to_vec();
    v.extend(s32_words(batt));
    v.extend(s32_words(batt));
    v
}

async fn read_all(io: &RegIo) -> JsResult<Value> {
    let mode = io.read(3, MODE, 1).await?[0];
    let t = io.read(3, TIMEOUT, 2).await?;
    let pw = io.read(3, PASSIVE, 6).await?;
    Ok(obj([
        ("mode", mode.into()),
        ("timeoutS", t[0].into()),
        ("timeoutAction", t[1].into()),
        ("passive", words_json(&pw)),
        ("gdesW", num(words_s32(pw[0], pw[1]))),
        ("bloW", num(words_s32(pw[2], pw[3]))),
        ("bupW", num(words_s32(pw[4], pw[5]))),
    ]))
}

async fn write_block(io: &RegIo, address: u32, words: &[u16], point: &str) -> JsResult<()> {
    io.write_checked(point, address, words, f64::from(words[0]), &format!("0x{address:x}")).await.map(|_| ())
}

fn w(v: &Value, k: &str) -> u16 {
    (js_num(get(v, k)) as i64 & 0xffff) as u16
}

pub struct Sofar;

#[async_trait]
impl Vendor for Sofar {
    fn name(&self) -> &'static str {
        "sofar"
    }
    fn defaults(&self) -> Value {
        json!({"keepaliveMs": 45000, "deviceRecheckMs": 30000})
    }
    async fn read_device(&self, io: &RegIo) -> JsResult<Value> {
        read_all(io).await
    }
    fn classify(&self, dev: &Value, owned: bool) -> Class {
        let m = w(dev, "mode");
        if owned && m == MODE_PASSIVE {
            return Class::Ours;
        }
        if m == MODE_SELF_USE { Class::Neutral } else { Class::Foreign }
    }
    async fn capture(&self, _io: &RegIo, dev: &Value) -> JsResult<Value> {
        let g = |k| get(dev, k).cloned().unwrap_or(Value::Null);
        Ok(obj([("mode", g("mode")), ("timeoutS", g("timeoutS")), ("timeoutAction", g("timeoutAction")), ("passive", g("passive"))]))
    }
    async fn apply(&self, io: &RegIo, cmd: &Value, ctx: ApplyCtx<'_>) -> JsResult<Option<Value>> {
        if ctx.entering {
            write_block(io, TIMEOUT, &[TIMEOUT_S, TIMEOUT_ACTION_PREVIOUS], "sofarPassiveTimeout").await?;
        }
        write_block(io, PASSIVE, &passive_words(cmd), "sofarPassiveBlock").await?;
        if ctx.entering {
            write_block(io, MODE, &[MODE_PASSIVE], "sofarMode").await?;
        }
        Ok(None)
    }
    /// Teilfehler bei der Übernahme (Frist und/oder Passiv-Block stehen, der Modus noch nicht — oder unklar, ob er
    /// ankam): Modus, Frist und Block des Kunden zurück.
    async fn rollback_entry(&self, io: &RegIo, saved: &Value) -> JsResult<bool> {
        self.restore(io, saved).await?;
        Ok(true)
    }
    fn has_cleanup(&self) -> bool {
        true
    }
    /// Streng (H-8): nur zurück, was noch genau DVhubs Werte trägt.
    async fn cleanup(&self, io: &RegIo, saved: &Value, dev: &Value, recent: &[Value], _opts: &Value) -> JsResult<()> {
        let to = [w(saved, "timeoutS"), w(saved, "timeoutAction")];
        let (dt, da) = (w(dev, "timeoutS"), w(dev, "timeoutAction"));
        if dt == TIMEOUT_S && da == TIMEOUT_ACTION_PREVIOUS && (dt != to[0] || da != to[1]) {
            write_block(io, TIMEOUT, &to, "sofarPassiveTimeout").await?;
        }
        let pb = words_of(get(saved, "passive").unwrap_or(&Value::Null));
        let cur = words_of(get(dev, "passive").unwrap_or(&Value::Null));
        let ours = recent.iter().any(|c| passive_words(c) == cur);
        if ours && cur != pb {
            write_block(io, PASSIVE, &pb, "sofarPassiveBlock").await?;
        }
        Ok(())
    }
    async fn restore(&self, io: &RegIo, saved: &Value) -> JsResult<()> {
        write_block(io, MODE, &[w(saved, "mode")], "sofarMode").await?;
        write_block(io, TIMEOUT, &[w(saved, "timeoutS"), w(saved, "timeoutAction")], "sofarPassiveTimeout").await?;
        write_block(io, PASSIVE, &words_of(get(saved, "passive").unwrap_or(&Value::Null)), "sofarPassiveBlock").await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passiv_block() {
        assert_eq!(passive_words(&json!({"command": "charge", "powerW": 2000, "setpointW": 3000})), vec![0, 3000, 0, 2000, 0, 2000]);
        assert_eq!(
            passive_words(&json!({"command": "discharge", "powerW": 1000, "setpointW": -2000})),
            vec![0xffff, 0xf830, 0xffff, 0xfc18, 0xffff, 0xfc18]
        );
    }
}

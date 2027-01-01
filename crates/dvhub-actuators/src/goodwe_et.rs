//! `services/inverter/actuators/goodwe-et.js` @84694cce — GoodWe ET über den EMS-Modus: 47511 EMS Power Mode,
//! 47512 EMS Power Set [0, 10000] W (Modbus Protocol Hybrid V1.2 S. 133, Tabelle 8-16).
//!
//! Frist (Rust-Zusatz, <https://github.com/evcc-io/evcc/issues/36664>): Manche ET-Firmware setzt 47511 rund 40 s nach JEDEM
//! Write auf 255 („Stopped“, dann Wait Mode: Akku und PV stehen) – auch nach „Auto“. Ein ESA behält den Wert. Darum frischt
//! DVhub seinen Befehl alle 10 s auf, liest nach der Rückgabe alle 5 s weiter und frischt auch „Auto“ auf, sobald das Gerät
//! einmal auf 255 stand. Ohne laufendes DVhub hilft nichts: Darum der Schalter `goodwe.controlEnabled`, ab Werk aus.

use crate::battery_actuators::{ApplyCtx, Class, RegIo, Vendor, Watchdog};
use crate::js::{JsError, JsResult, get, js_num, math_round, obj, path};
use async_trait::async_trait;
use serde_json::{Value, json};

pub const EMS_MODE: u32 = 47511;
pub const EMS_SET: u32 = 47512;
pub const MODE_AUTO: u16 = 0x0001;
pub const MODE_STANDBY: u16 = 0x0008;
pub const MODE_CHARGE_BAT: u16 = 0x000b;
pub const MODE_DISCHARGE_BAT: u16 = 0x000c;
/// „EMS Fallback Mode“ (Flash, nur gelesen): was 30 s nach dem letzten Befehl an 47511 passiert.
pub const FALLBACK_MODE: u32 = 47505;
const FALLBACK_SHUTDOWN: u16 = 2;
const FALLBACK_SELF_USE: u16 = 3;
const FALLBACK_KEEP: u16 = 10;
/// „Stopped“ (Tabelle 8-16): der Rückfall nach abgelaufener Frist.
pub const MODE_STOPPED: u16 = 0x00ff;
const SET_MAX_W: f64 = 10000.0;
/// Der Betreiber-Schalter (ab Werk aus).
pub const SWITCH: &str = "goodwe.controlEnabled";

/// `goodweWords(cmd)`.
pub fn goodwe_words(cmd: &Value) -> [u16; 2] {
    let p = || math_round(js_num(get(cmd, "powerW"))).clamp(0.0, SET_MAX_W) as u16;
    match get(cmd, "command").and_then(Value::as_str) {
        Some("charge") => [MODE_CHARGE_BAT, p()],
        Some("discharge") => [MODE_DISCHARGE_BAT, p()],
        _ => [MODE_STANDBY, 0],
    }
}

pub struct GoodweEt;

async fn read_block(io: &RegIo) -> JsResult<Value> {
    let r = io.read(3, EMS_MODE, 2).await?;
    Ok(obj([("mode", r[0].into()), ("set", r[1].into())]))
}

async fn write_checked(io: &RegIo, words: [u16; 2]) -> JsResult<Value> {
    // Node: submit, dann einmal readBlock vergleichen und den gelesenen Stand zurückgeben.
    let back = io.write_checked("goodweEmsMode", EMS_MODE, &words, f64::from(words[0]), "47511/47512").await?;
    Ok(obj([("mode", back[0].into()), ("set", back[1].into())]))
}

fn mode_of(dev: &Value) -> u16 {
    (js_num(get(dev, "mode")) as i64 & 0xffff) as u16
}

#[async_trait]
impl Vendor for GoodweEt {
    fn name(&self) -> &'static str {
        "goodwe-et"
    }
    fn defaults(&self) -> Value {
        json!({"maxPowerW": SET_MAX_W, "regulateEveryMs": 10000, "deviceRecheckMs": 30000})
    }
    async fn read_device(&self, io: &RegIo) -> JsResult<Value> {
        read_block(io).await
    }
    fn classify(&self, dev: &Value, owned: bool) -> Class {
        let m = mode_of(dev);
        if owned && matches!(m, MODE_STANDBY | MODE_CHARGE_BAT | MODE_DISCHARGE_BAT | MODE_STOPPED) {
            return Class::Ours;
        }
        if m == MODE_AUTO { Class::Neutral } else { Class::Foreign }
    }
    /// Vor jeder Übernahme und bei jeder Kontrolle: nur mit 47505 = 3 oder 10 steuern (GoodWe „Third-Party EMS Protocol“
    /// V0.1.13: 2 = Wechselrichter schaltet ab, 3 = Eigenverbrauch, 10 = letzter Zustand bleibt, Vorgabe 10).
    async fn check_device(&self, io: &RegIo) -> JsResult<Option<Value>> {
        let v = io.read(3, FALLBACK_MODE, 1).await?[0];
        let (ok, error, text) = match v {
            FALLBACK_SELF_USE => (true, "", "GoodWe 47505 = 3: ohne Befehl zurück in den Eigenverbrauch.".to_string()),
            FALLBACK_KEEP => (true, "", "GoodWe 47505 = 10: ohne Befehl bleibt der letzte Befehl stehen.".to_string()),
            FALLBACK_SHUTDOWN => (
                false,
                "fallback_shutdown",
                "GoodWe 47505 = 2: Der Wechselrichter schaltet 30 s nach dem letzten Befehl ab, auch die PV. DVhub steuert den Akku nicht."
                    .to_string(),
            ),
            _ => (false, "fallback_unknown", format!("GoodWe 47505 = {v}: Wirkung unbekannt. DVhub steuert den Akku nicht.")),
        };
        Ok(Some(json!({"ok": ok, "error": error, "text": text, "fallbackMode": v})))
    }
    async fn capture(&self, _io: &RegIo, dev: &Value) -> JsResult<Value> {
        Ok(obj([("mode", get(dev, "mode").cloned().unwrap_or(Value::Null)), ("set", get(dev, "set").cloned().unwrap_or(Value::Null))]))
    }
    fn watchdog(&self) -> Option<Watchdog> {
        Some(Watchdog { refresh_ms: 10_000.0, poll_ms: 5_000.0 })
    }
    fn lapsed(&self, dev: &Value) -> bool {
        mode_of(dev) == MODE_STOPPED
    }
    async fn write_idle(&self, io: &RegIo) -> JsResult<()> {
        write_checked(io, [MODE_AUTO, 0]).await.map(|_| ())
    }
    fn enable_switches(&self) -> &'static [&'static str] {
        &[SWITCH]
    }
    async fn apply(&self, io: &RegIo, cmd: &Value, _ctx: ApplyCtx<'_>) -> JsResult<Option<Value>> {
        if path(&io.cfg(), SWITCH) != Some(&Value::Bool(true)) {
            return Err(JsError::coded("control_disabled", "goodwe-et: Schalter goodwe.controlEnabled ist aus — kein Write"));
        }
        write_checked(io, goodwe_words(cmd)).await.map(Some)
    }
    async fn restore(&self, io: &RegIo, saved: &Value) -> JsResult<()> {
        let w = |k| (js_num(get(saved, k)) as i64 & 0xffff) as u16;
        write_checked(io, [w("mode"), w("set")]).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn woerter() {
        assert_eq!(goodwe_words(&json!({"command": "charge", "powerW": 2100.4})), [0x0b, 2100]);
        assert_eq!(goodwe_words(&json!({"command": "discharge", "powerW": 20000})), [0x0c, 10000]);
        assert_eq!(goodwe_words(&json!({"command": "stop", "powerW": 0})), [0x08, 0]);
    }
}

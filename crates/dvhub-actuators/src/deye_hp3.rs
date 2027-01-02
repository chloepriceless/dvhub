//! `services/inverter/actuators/deye-hp3.js` @84694cce — Deye Remote mode (V105): Treiber für HP3 (und LP3 über
//! [`crate::deye_lv`]). 1100 Remote mode, 1101 Watchdog (s), 1104/1105 Akku-Seite/Leistungsmodus, 1109 Akku-Leistung
//! (0,1 % der Nennleistung, + = Entladen). Nennleistung aus 20/21, Gerätetyp aus Register 0.

use crate::a_util::{coded, exception_12, f, fc16};
use crate::battery_core::{AMethod, DriverA, Io};
use crate::js::{JsError, JsResult, get, js_num, js_truthy, math_round, num, obj};
use async_trait::async_trait;
use serde_json::Value;

pub const TYPE: u32 = 0;
pub const RATED_LO: u32 = 20;
pub const REMOTE: u32 = 1100;
pub const WATCHDOG: u32 = 1101;
pub const OUTPUT_MODE: u32 = 1104;
pub const BATT_MODE: u32 = 1105;
pub const BATT_POWER: u32 = 1109;
pub const HP3_TYPES: [u16; 4] = [0x0600, 0x0601, 0x0006, 0x0106];
pub const RATED_W_RANGE: (f64, f64) = (1000.0, 60000.0);
const REMOTE_ON: u16 = 1;
const OUTPUT_BATTERY_SIDE: u16 = 1;
const BATT_MODE_POWER: u16 = 2;

/// `deyeBatteryPowerWord(batteryW, ratedW, sign)`: Akku-Leistung (+ = Laden) → 1109 in 0,1 % (± 1000).
pub fn deye_battery_power_word(battery_w: f64, rated_w: f64, sign: f64) -> JsResult<f64> {
    if rated_w.is_nan() || rated_w <= 0.0 {
        return Err(JsError::new("deye_rated_power_unknown"));
    }
    let pct10 = math_round((-battery_w / rated_w) * 1000.0) * if sign < 0.0 { -1.0 } else { 1.0 };
    Ok(pct10.clamp(-1000.0, 1000.0))
}

fn sign(opts: &Value) -> f64 {
    if f(opts, "batteryPowerSign") < 0.0 { -1.0 } else { 1.0 }
}

fn wd(opts: &Value) -> f64 {
    let w = f(opts, "watchdogS");
    math_round(if w.is_nan() || w == 0.0 { 60.0 } else { w }).clamp(10.0, 18000.0)
}

fn word(x: f64) -> u16 {
    (x as i64 & 0xffff) as u16
}

/// `createDeyeRemoteDriver({ acceptTypes, label })`.
pub struct DeyeRemote {
    pub accept_types: Vec<u16>,
    pub label: String,
}

impl DeyeRemote {
    pub fn hp3() -> Self {
        Self { accept_types: HP3_TYPES.to_vec(), label: "Deye HP3".into() }
    }

    async fn read_info_impl(&self, io: &Io) -> JsResult<Value> {
        let ty = io.read(3, TYPE, 1).await?.first().copied().unwrap_or(0);
        if !self.accept_types.contains(&ty) {
            return Err(coded(
                "device_not_supported",
                format!("{0}: Gerätetyp 0x{ty:04x} (Register 0) ist kein {0} — DVhub schreibt nichts.", self.label),
            ));
        }
        let r = io.read(3, RATED_LO, 2).await?;
        let rated = math_round((f64::from(r[0]) + f64::from(r[1]) * 65536.0) / 10.0);
        let plausible = rated >= RATED_W_RANGE.0 && rated <= RATED_W_RANGE.1;
        Ok(obj([("type", ty.into()), ("ratedW", if plausible { num(rated) } else { Value::Null }), ("ratedRawW", num(rated))]))
    }

    /// Nur zurück, was noch genau DVhubs Stand trägt; 0xFFFF („nie gesetzt“) schreibt DVhub nicht zurück.
    async fn restore_saved(&self, io: &Io, saved: &Value) -> JsResult<()> {
        if !js_truthy(Some(saved)) {
            return Ok(());
        }
        let w = io.read(3, WATCHDOG, 1).await?[0];
        let r = io.read(3, OUTPUT_MODE, 6).await?;
        let n = |k: &str| word(js_num(get(saved, k)));
        let real = |k: &str| get(saved, k).is_some_and(|v| !v.is_null()) && n(k) != 0xffff;
        if real("watchdog") && w == n("dvhubWatchdog") && w != n("watchdog") {
            fc16(io, "deyeWatchdog", WATCHDOG, vec![n("watchdog")], Some("restore"), Some("autoRestore")).await?;
        }
        if real("outputMode")
            && real("battMode")
            && r[0] == OUTPUT_BATTERY_SIDE
            && r[1] == BATT_MODE_POWER
            && (r[0] != n("outputMode") || r[1] != n("battMode"))
        {
            fc16(io, "deyeControlMode", OUTPUT_MODE, vec![n("outputMode"), n("battMode")], Some("restore"), Some("autoRestore")).await?;
        }
        let remote = io.read(3, REMOTE, 1).await?[0];
        if real("power") && remote == 0 && r[5] != n("power") {
            fc16(io, "deyeBatteryPower", BATT_POWER, vec![n("power")], Some("restore"), Some("autoRestore")).await?;
        }
        Ok(())
    }

    fn power_word(cmd: &Value, ctx: &Value) -> JsResult<u16> {
        let rated = js_num(get(&ctx["info"], "ratedW"));
        Ok(word(deye_battery_power_word(f(cmd, "batteryW"), rated, sign(&ctx["opts"]))?))
    }
}

#[async_trait]
impl DriverA for DeyeRemote {
    fn label(&self) -> String {
        self.label.clone()
    }
    fn defaults(&self) -> Value {
        serde_json::json!({"watchdogS": 60, "keepaliveMs": 20000, "batteryPowerSign": 1})
    }
    fn has(&self, m: AMethod) -> bool {
        matches!(m, AMethod::ReadInfo | AMethod::Keepalive | AMethod::KeepaliveEveryMs | AMethod::Verify | AMethod::Cleanup)
    }
    fn keepalive_every_ms(&self, opts: &Value) -> JsResult<Value> {
        let k = f(opts, "keepaliveMs");
        let k = if k.is_nan() || k == 0.0 { 20000.0 } else { k };
        Ok(num(5000f64.max(k.min(wd(opts) * 1000.0 / 3.0))))
    }
    async fn read_info(&self, io: &Io, _ctx: Value) -> JsResult<Value> {
        self.read_info_impl(io).await
    }
    async fn probe(&self, io: &Io, ctx: Value) -> JsResult<Value> {
        let regs = match io.read(3, REMOTE, 2).await {
            Ok(r) => r,
            Err(e) => {
                if exception_12(&e.message) {
                    return Ok(obj([
                        ("ok", false.into()),
                        ("error", "remote_mode_unsupported".into()),
                        ("text", format!("{}: Register 1100/1101 fehlen — Firmware ohne Remote mode (V105).", self.label).into()),
                    ]));
                }
                return Ok(obj([("ok", false.into()), ("readError", true.into()), ("error", format!("read_1100: {}", e.message).into())]));
            }
        };
        let mode = regs[0];
        if mode == 0xffff {
            return Ok(obj([
                ("ok", false.into()),
                ("error", "remote_mode_unavailable".into()),
                ("text", format!("{}: Fernsteuerung nicht verfügbar (Register 1100 = 0xFFFF) — DVhub schreibt nichts.", self.label).into()),
            ]));
        }
        if (1..=3).contains(&mode) {
            return Ok(obj([
                ("ok", false.into()),
                ("error", "foreign_control".into()),
                (
                    "text",
                    format!(
                        "{}: Remote mode ist schon aktiv (1100 = {mode}) — eine andere Steuerung führt den Wechselrichter.",
                        self.label
                    )
                    .into(),
                ),
            ]));
        }
        let info = self.read_info_impl(io).await?;
        if !js_truthy(get(&info, "ratedW")) {
            return Ok(obj([
                ("ok", false.into()),
                ("error", "rated_power_unknown".into()),
                (
                    "text",
                    format!(
                        "{}: Nennleistung (Register 20/21) fehlt oder ist unplausibel ({} W).",
                        self.label,
                        crate::js::to_js_string(get(&info, "ratedRawW"))
                    )
                    .into(),
                ),
            ]));
        }
        let w = io.read(3, WATCHDOG, 1).await?[0];
        let r = io.read(3, OUTPUT_MODE, 6).await?;
        let saved = obj([
            ("watchdog", w.into()),
            ("outputMode", r[0].into()),
            ("battMode", r[1].into()),
            ("power", r[5].into()),
            ("dvhubWatchdog", num(wd(&ctx["opts"]))),
        ]);
        Ok(obj([("ok", true.into()), ("info", info), ("saved", saved)]))
    }
    async fn enter(&self, io: &Io, decision: &mut Value, ctx: Value) -> JsResult<Value> {
        fc16(io, "deyeWatchdog", WATCHDOG, vec![word(wd(&ctx["opts"]))], None, None).await?;
        fc16(io, "deyeControlMode", OUTPUT_MODE, vec![OUTPUT_BATTERY_SIDE, BATT_MODE_POWER], None, None).await?;
        fc16(io, "deyeBatteryPower", BATT_POWER, vec![Self::power_word(decision, &ctx)?], None, None).await?;
        fc16(io, "deyeRemoteMode", REMOTE, vec![REMOTE_ON], None, None).await?;
        Ok(Value::Null)
    }
    async fn update(&self, io: &Io, decision: &mut Value, _prev: Value, ctx: Value) -> JsResult<Value> {
        fc16(io, "deyeBatteryPower", BATT_POWER, vec![Self::power_word(decision, &ctx)?], None, None).await?;
        Ok(obj([("written", true.into())]))
    }
    async fn keepalive(&self, io: &Io, ctx: Value) -> JsResult<Value> {
        fc16(io, "deyeWatchdog", WATCHDOG, vec![word(wd(&ctx["opts"]))], Some("heartbeat"), Some("keepalive")).await?;
        Ok(Value::Null)
    }
    async fn exit(&self, io: &Io, ctx: Value) -> JsResult<Value> {
        fc16(io, "deyeRemoteMode", REMOTE, vec![0], Some("neutralize"), Some("haltNeutralize")).await?;
        let saved = get(&ctx, "saved").cloned().unwrap_or(Value::Null);
        if !js_truthy(Some(&saved)) {
            return Ok(obj([]));
        }
        if js_truthy(get(&ctx, "halt")) {
            return Ok(obj([("pendingRestore", obj([("cleanup", true.into()), ("saved", saved), ("cmd", Value::Null)]))]));
        }
        self.restore_saved(io, &saved).await?;
        Ok(obj([]))
    }
    async fn cleanup(&self, io: &Io, saved: Value, _cmd: Value) -> JsResult<Value> {
        self.restore_saved(io, &saved).await?;
        Ok(Value::Null)
    }
    async fn verify(&self, io: &Io, expected: Value, ctx: Value) -> JsResult<Value> {
        let l = &self.label;
        let mode = io.read(3, REMOTE, 1).await?[0];
        if mode == 0 || mode == 0xffff {
            return Ok(obj([
                ("state", "idle".into()),
                ("text", format!("{l}: Remote mode aus (1100 = {mode}) — Watchdog abgelaufen oder Neustart.").into()),
            ]));
        }
        if mode != REMOTE_ON {
            return Ok(obj([("state", "foreign".into()), ("text", format!("{l}: Remote mode {mode} statt {REMOTE_ON}.").into())]));
        }
        let r = io.read(3, OUTPUT_MODE, 6).await?;
        if r[0] != OUTPUT_BATTERY_SIDE || r[1] != BATT_MODE_POWER {
            return Ok(obj([("state", "foreign".into()), ("text", format!("{l}: Betriebsart 1104/1105 = {}/{}.", r[0], r[1]).into())]));
        }
        if js_truthy(Some(&expected)) {
            let want = deye_battery_power_word(f(&expected, "batteryW"), js_num(get(&ctx["info"], "ratedW")), sign(&ctx["opts"]))?;
            let got = f64::from(r[5] as i16);
            if got != want {
                return Ok(obj([
                    ("state", "mismatch".into()),
                    ("got", num(got)),
                    ("text", format!("{l}: 1109 = {} statt {}.", crate::p_util::n2s(got), crate::p_util::n2s(want)).into()),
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
    fn leistungswort() {
        assert_eq!(deye_battery_power_word(-2900.0, 8000.0, 1.0).ok(), Some(363.0));
        // JS: Math.round(-362.5) = -362, mal Vorzeichen −1 → 362.
        assert_eq!(deye_battery_power_word(2900.0, 8000.0, -1.0).ok(), Some(362.0));
        assert_eq!(deye_battery_power_word(-20000.0, 8000.0, 1.0).ok(), Some(1000.0));
        assert!(deye_battery_power_word(1.0, 0.0, 1.0).is_err());
    }
}

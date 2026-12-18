//! Modbus-Registerbelegung LUOX/Lumenaza (Stand 02.06.2026) – Node `dv-interface-luox.js` @84694cce, reine Teile.
//!
//! Input-Register (FC4, nur lesen), 32-Bit-Werte mit niederwertigem Wort zuerst:
//! * 0–1 `i32` W Einspeiseleistung am Netzübergabepunkt (+ Einspeisung, − Bezug)
//! * 2–3 `u32` W Produktionsleistung
//! * 4 `u16` % Wirkleistungsvorgabe Netzbetreiber (DVhub kennt keine → 100)
//! * 5–6 `u32` W Referenzleistung
//!
//! Holding-Register (FC3 lesen, FC6/FC16 schreiben): 2 = Vorgabe Direktvermarkter 0–100 %, 3–4 = Watchdog.
//!
//! Der zustandsbehaftete Teil (`createDvLimitController`: Vorgabe in Prozent umsetzen, Watchdog-Frist) greift auf
//! `state.ctrl` und den Abregel-Weg des Kerns zu und kommt mit dem Kern-Anschluss des DV-Servers.

use dvhub_config::effective_pv::control_plants_kwp;
use dvhub_config::js::{prop, to_number};
use dvhub_types::js::{js_u16, math_round};
use serde_json::Value;

pub const DV_INTERFACE_PROFILES: [&str; 2] = ["plexlog", "luox"];
pub const LUOX_WATCHDOG_MS: f64 = 15.0 * 60.0 * 1000.0;
pub const LUOX_HOLDING_SETPOINT: u32 = 2;
pub const LUOX_HOLDING_WATCHDOG: u32 = 3;

fn path<'a>(v: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().fold(v, |acc, k| prop(acc, k))
}

/// `Number(x) || 0`.
use dvhub_config::js::to_number_or_zero as num_or0;

/// Node `dvInterfaceProfile(cfg)`: `plexlog` (Standard) oder `luox`.
pub fn dv_interface_profile(cfg: &Value) -> &'static str {
    match path(Some(cfg), &["dvInterface", "profile"]).and_then(Value::as_str) {
        Some("luox") => "luox",
        _ => "plexlog",
    }
}

fn i32_words(value: f64) -> [u16; 2] {
    let n = math_round(value);
    let x = n.clamp(-2_147_483_648.0, 2_147_483_647.0) as i32 as u32;
    [(x & 0xffff) as u16, (x >> 16) as u16]
}

fn u32_words(value: f64) -> [u16; 2] {
    let n = math_round(value).clamp(0.0, 4_294_967_295.0);
    let n = if n.is_nan() { 0.0 } else { n };
    [(n % 65536.0) as u16, (n / 65536.0).floor() as u16]
}

/// Node `wordsToU32(lo, hi)`.
pub fn words_to_u32(lo: f64, hi: f64) -> f64 {
    f64::from(js_u16(hi)) * 65536.0 + f64::from(js_u16(lo))
}

/// Node `luoxFeedInW(state, cfg)`: Einspeisung positiv, Bezug negativ (unabhängig von `gridPositiveMeans`).
pub fn luox_feed_in_w(state: &Value, cfg: &Value) -> f64 {
    let total = to_number(path(Some(state), &["meter", "grid_total_w"]));
    if !total.is_finite() {
        return 0.0;
    }
    if prop(Some(cfg), "gridPositiveMeans").and_then(Value::as_str) == Some("grid_import") { -total } else { total }
}

/// Node `luoxReferencePowerW(cfg)`: fest eingestellt, sonst Summe der PV-Anlagen (kWp × 1000).
pub fn luox_reference_power_w(cfg: &Value) -> f64 {
    let fixed = to_number(path(Some(cfg), &["dvInterface", "luox", "referencePowerW"]));
    if fixed.is_finite() && fixed > 0.0 {
        return math_round(fixed);
    }
    math_round(control_plants_kwp(path(Some(cfg), &["userEnergyPricing", "pvPlants"])) * 1000.0)
}

/// Node `luoxInputRegisters(state, cfg)` (Register 0–6).
pub fn luox_input_registers(state: &Value, cfg: &Value) -> Vec<u16> {
    let pv_w = num_or0(path(Some(state), &["victron", "pvTotalW"])).max(0.0);
    let mut out = Vec::with_capacity(7);
    out.extend(i32_words(luox_feed_in_w(state, cfg)));
    out.extend(u32_words(pv_w));
    out.push(100);
    out.extend(u32_words(luox_reference_power_w(cfg)));
    out
}

/// Node `luoxHoldingRegisters(luox)` (Register 0–4).
pub fn luox_holding_registers(luox: &Value) -> Vec<u16> {
    let sp = prop(Some(luox), "setpointPct").and_then(Value::as_f64).filter(|x| x.is_finite());
    let setpoint = js_u16(sp.unwrap_or(100.0));
    let wd = match prop(Some(luox), "watchdog") {
        Some(Value::Array(a)) => [js_u16(to_number(a.first())), js_u16(to_number(a.get(1)))],
        _ => [0, 0],
    };
    vec![0, 0, setpoint, wd[0], wd[1]]
}

/// Node `readWindow(registers, addr, qty)`: fehlende Register gelten als 0.
pub fn read_window(registers: &[Value], addr: usize, qty: usize) -> Vec<u16> {
    (0..qty).map(|i| registers.get(addr + i).filter(|v| !v.is_null()).map_or(0, |v| js_u16(to_number(Some(v))))).collect()
}

/// Ergebnis von [`luox_apply_write`] (Node `{error?, setpointPct?, watchdog?}`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LuoxWrite {
    /// Modbus-Ausnahme (3 = unzulässiger Wert).
    pub error: Option<u8>,
    pub setpoint_pct: Option<u16>,
    pub watchdog: Option<[u16; 2]>,
}

/// Node `luoxApplyWrite(luox, addr, values)`: Schreibzugriff auf die Holding-Register auswerten, ohne Seiteneffekte.
pub fn luox_apply_write(luox: &Value, addr: u16, values: &[u16]) -> LuoxWrite {
    let mut wd = match prop(Some(luox), "watchdog") {
        Some(Value::Array(a)) => [js_u16(to_number(a.first())), js_u16(to_number(a.get(1)))],
        _ => [0, 0],
    };
    let mut out = LuoxWrite::default();
    let mut touched = false;
    for (i, &v) in values.iter().enumerate() {
        let a = u32::from(addr) + i as u32;
        if a == LUOX_HOLDING_SETPOINT {
            if v > 100 {
                return LuoxWrite { error: Some(3), ..LuoxWrite::default() };
            }
            out.setpoint_pct = Some(v);
        } else if a == LUOX_HOLDING_WATCHDOG || a == LUOX_HOLDING_WATCHDOG + 1 {
            wd[(a - LUOX_HOLDING_WATCHDOG) as usize] = v;
            touched = true;
        }
        // Andere Adressen sind nicht vorgesehen: angenommen, ohne Wirkung.
    }
    if touched {
        out.watchdog = Some(wd);
    }
    out
}

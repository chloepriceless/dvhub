//! Sungrow-Hybrid **Schreib- und Regelseite**: `services/inverter/sungrow.js` @84694cce, Zeilen 58–860 (reine Teile)
//! und `createSungrowEms` (Zeilen 861–3650, Modul [`ems`]).
//!
//! Lesen (Erkennung, Info-Block, echter SoC, zweiter WR lesend) liegt in `dvhub_drivers::sungrow`; hier stehen
//! die Regelfunktionen (Steuermodus, Regler, Aufteilung auf zwei WR, Grenzen) und der Aktuator, der jeden Write über
//! das Schreibtor schickt (SG-1 a: kein Schreibweg außerhalb des Tors).

pub mod ems;
pub mod util;

use crate::sungrow::util::{fin, fin_loose, num};
use dvhub_config::js::{prop, to_number};
use serde_json::Value;

pub use dvhub_drivers::sungrow::{
    SOC_BALANCE_DEADBAND_PCT, SPLIT_STRATEGIES, SecondInverter, is_sungrow_emergency_charge, resolve_second_inverter, sungrow_real_soc_pct,
    wire,
};

/// `endpointKeyOf(v)` für einen beliebigen JSON-Wert (kein Objekt → `"::"` wie Node mit `undefined`).
pub fn endpoint_key_of(v: &Value) -> String {
    match v.as_object() {
        Some(m) => dvhub_drivers::sungrow::endpoint_key_of(m),
        None => "::".into(),
    }
}

/// EMS-Modus (Doku 13050).
pub mod ems_mode {
    pub const SELF: u16 = 0;
    pub const FORCED: u16 = 2;
    pub const EXTERNAL: u16 = 3;
    pub const VPP: u16 = 4;
}
/// EMS-Befehl (Doku 13051).
pub mod ems_cmd {
    pub const CHARGE: u16 = 0xaa;
    pub const DISCHARGE: u16 = 0xbb;
    pub const STOP: u16 = 0xcc;
}

/// Draht-Adressen der Energieverwaltung (Doku − 1).
pub const EMS_BLOCK_ADDRESS: u16 = wire(13050);
pub const EMS_MODE_ADDR: u16 = wire(13050);
pub const EMS_CMD_ADDR: u16 = wire(13051);
pub const EMS_POWER_ADDR: u16 = wire(13052);
/// Doku 13080 „External EMS heartbeat“.
pub const HEARTBEAT_ADDR: u16 = wire(13080);

/// Draht-Adresse → Punkt im Schreibtor (VCL v6 C.2 `writes`); nur diese vier Register schreibt DVhub am Sungrow.
pub fn gate_point(address: u16) -> Option<&'static str> {
    match address {
        EMS_MODE_ADDR => Some("emsMode"),
        EMS_CMD_ADDR => Some("emsCmd"),
        EMS_POWER_ADDR => Some("emsPower"),
        HEARTBEAT_ADDR => Some("heartbeat"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Steuermodus (cfg.sungrow)

/// `resolveSungrowControl(cfg)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Control {
    /// `forced` | `external`.
    pub mode: &'static str,
    pub mode_value: u16,
    pub heartbeat_timeout_s: u16,
    pub heartbeat_after_mode: bool,
    /// 6 / 16 / `None` = Auto.
    pub heartbeat_write_fc: Option<u8>,
    pub accept_device_heartbeat_s: u16,
    /// `13080` | `13052` | `both`.
    pub keepalive_register: &'static str,
}

fn sungrow_obj(cfg: &Value) -> Option<&Value> {
    prop(Some(cfg), "sungrow").filter(|v| v.is_object())
}

pub fn resolve_sungrow_control(cfg: &Value) -> Control {
    let o = sungrow_obj(cfg);
    let g = |k: &str| prop(o, k);
    let two_wr = prop(g("secondInverter"), "host").and_then(Value::as_str).is_some_and(|h| !h.trim().is_empty());
    let mode = match g("controlMode").and_then(Value::as_str) {
        Some("forced") => "forced",
        Some("external") => "external",
        _ if two_wr => "forced",
        _ => "external",
    };
    let t = dvhub_types::js::math_round(to_number(g("heartbeatTimeoutS")));
    let heartbeat_timeout_s = if t.is_finite() { t.clamp(20.0, 300.0) as u16 } else { 30 };
    let heartbeat_after_mode = g("heartbeatAfterMode") != Some(&Value::Bool(false));
    let fc = to_number(g("heartbeatWriteFc"));
    let heartbeat_write_fc = if fc == 6.0 {
        Some(6)
    } else if fc == 16.0 {
        Some(16)
    } else {
        None
    };
    let a = dvhub_types::js::math_round(to_number(g("acceptDeviceHeartbeatS")));
    let accept_device_heartbeat_s = if a.is_finite() && a > 0.0 { a.min(600.0) as u16 } else { 0 };
    let kr = match g("keepaliveRegister") {
        None | Some(Value::Null) => String::new(),
        Some(v) => dvhub_config::js::to_js_string(Some(v)).trim().to_string(),
    };
    let keepalive_register = match kr.as_str() {
        "13052" => "13052",
        "both" => "both",
        _ => "13080",
    };
    Control {
        mode,
        mode_value: if mode == "forced" { ems_mode::FORCED } else { ems_mode::EXTERNAL },
        heartbeat_timeout_s,
        heartbeat_after_mode,
        heartbeat_write_fc,
        accept_device_heartbeat_s,
        keepalive_register,
    }
}

/// M1/M24: Notladungs-Puffer über der Geräte-Untergrenze, Standard 0, geklemmt auf [0, 50].
pub const SUNGROW_DEFAULT_SOC_FLOOR_BUFFER_PCT: f64 = 0.0;
pub fn sungrow_soc_floor_buffer_pct(cfg: &Value) -> f64 {
    let v = to_number(prop(sungrow_obj(cfg), "socFloorBufferPct"));
    if v.is_finite() && v >= 0.0 { v.min(50.0) } else { SUNGROW_DEFAULT_SOC_FLOOR_BUFFER_PCT }
}

/// A7: Frist „Master allein“ in Minuten (Standard 30, 0 = sofort, höchstens 1440; leer ≠ 0).
pub const SUNGROW_DEFAULT_MASTER_ALONE_AFTER_MIN: f64 = 30.0;
pub const SUNGROW_MAX_MASTER_ALONE_AFTER_MIN: f64 = 1440.0;
pub fn sungrow_master_alone_after_ms(cfg: &Value) -> f64 {
    let raw = prop(prop(prop(Some(cfg), "sungrow"), "secondInverter"), "slaveUnconfirmedMasterAloneAfterMin");
    let given = match raw {
        Some(Value::Number(_)) => true,
        Some(Value::String(s)) => !s.trim().is_empty(),
        _ => false,
    };
    let v = if given { to_number(raw) } else { f64::NAN };
    let min = if v.is_finite() && v >= 0.0 { v.min(SUNGROW_MAX_MASTER_ALONE_AFTER_MIN) } else { SUNGROW_DEFAULT_MASTER_ALONE_AFTER_MIN };
    dvhub_types::js::math_round(min * 60000.0)
}

/// Wirksame Entlade-Grenze eines WR (Aufgabe 1 + M1): max(harter Boden, Gerätemin + Puffer).
pub fn sungrow_discharge_floor_pct(hard_floor: Option<f64>, device_min: Option<f64>, buffer: Option<f64>) -> f64 {
    let buf = buffer.map_or(0.0, |b| b.max(0.0));
    let dev_floor = device_min.map(|d| d + buf);
    [hard_floor, dev_floor].into_iter().flatten().fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a| a.max(x)))).unwrap_or(0.0)
}

/// Wirksame Lade-Grenze eines WR: min(Max-SoC, Geräte-Max).
pub fn sungrow_charge_ceil_pct(max_soc: Option<f64>, device_max: Option<f64>) -> f64 {
    [max_soc, device_max].into_iter().flatten().fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a| a.min(x)))).unwrap_or(100.0)
}

/// Wirksame Lade-/Entladeleistung eines WR: die kleinste positive aus Feld, Gerät, BDC; ohne Angabe 0.
pub fn sungrow_effective_power_w(field: Option<f64>, device: Option<f64>, bdc: Option<f64>) -> f64 {
    [field, device, bdc]
        .into_iter()
        .flatten()
        .filter(|x| *x > 0.0)
        .fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a| a.min(x))))
        .unwrap_or(0.0)
}

// ---------------------------------------------------------------------------------------------------------------------
// Regler

/// Entscheidung des Reglers (`{ mode, command?, powerW?, reason }`).
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// `self` | `forced` | `adopt_wait` (nur Status).
    pub mode: &'static str,
    /// `charge` | `discharge` | `stop`.
    pub command: Option<&'static str>,
    pub power_w: Option<f64>,
    pub reason: String,
}

impl Decision {
    pub fn self_(reason: &str) -> Self {
        Self { mode: "self", command: None, power_w: None, reason: reason.to_string() }
    }
    pub fn forced(command: &'static str, power_w: f64, reason: &str) -> Self {
        Self { mode: "forced", command: Some(command), power_w: Some(power_w), reason: reason.to_string() }
    }
    pub fn stop(reason: &str) -> Self {
        Self::forced("stop", 0.0, reason)
    }
    /// JSON wie Node (`{ mode, command?, powerW?, reason }`).
    pub fn to_json(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("mode".into(), Value::from(self.mode));
        if let Some(c) = self.command {
            m.insert("command".into(), Value::from(c));
        }
        if let Some(p) = self.power_w {
            m.insert("powerW".into(), num(p));
        }
        m.insert("reason".into(), Value::from(self.reason.clone()));
        Value::Object(m)
    }
}

/// Eingaben von `decideEmsCommand` (Node-Vorgaben: band 300, gain 0,7, minPower 50).
#[derive(Debug, Clone)]
pub struct DecideIn {
    pub setpoint_w: Option<f64>,
    pub grid_import_w: Option<f64>,
    pub battery_w: Option<f64>,
    pub pv_w: Option<f64>,
    pub load_w: Option<f64>,
    pub max_charge_w: Option<f64>,
    pub max_discharge_w: Option<f64>,
    pub band_w: f64,
    pub gain: f64,
    pub min_power_w: f64,
    pub no_grid_charge: bool,
    pub forced: bool,
    pub soc_pct: Option<f64>,
    pub floor_soc_pct: Option<f64>,
    pub no_charge: bool,
    pub discharge_load_only: bool,
}

impl Default for DecideIn {
    fn default() -> Self {
        Self {
            setpoint_w: None,
            grid_import_w: None,
            battery_w: None,
            pv_w: None,
            load_w: None,
            max_charge_w: None,
            max_discharge_w: None,
            band_w: 300.0,
            gain: 0.7,
            min_power_w: 50.0,
            no_grid_charge: false,
            forced: false,
            soc_pct: None,
            floor_soc_pct: None,
            no_charge: false,
            discharge_load_only: false,
        }
    }
}

/// `decideEmsCommand`: Regler P = Akku_Ist + gain · (Sollwert − Netz_Ist) mit allen Begrenzungen (I-SafeQuant/VÄ-12).
pub fn decide_ems_command(i: &DecideIn) -> Decision {
    let Some(s) = i.setpoint_w.filter(|x| x.is_finite()) else { return Decision::self_("no_setpoint") };
    let band = if i.band_w.is_finite() { i.band_w.max(0.0) } else { 0.0 };
    if !i.forced && s.abs() <= band {
        return Decision::self_("band");
    }
    let (Some(grid), Some(batt)) = (i.grid_import_w.filter(|x| x.is_finite()), i.battery_w.filter(|x| x.is_finite())) else {
        return Decision::self_("telemetry_missing");
    };
    let max_c = i.max_charge_w.unwrap_or(f64::NAN);
    let max_d = i.max_discharge_w.unwrap_or(f64::NAN);
    if !(max_c > 0.0) || !(max_d > 0.0) {
        return Decision::self_("power_limit_unknown");
    }
    let g = if i.gain.is_finite() && i.gain != 0.0 { i.gain } else { 0.7 };
    let k = g.clamp(0.1, 1.0);
    let mut p = batt + k * (s - grid);
    let mut reason = "regulate";
    let below_floor =
        i.forced && matches!((i.soc_pct, i.floor_soc_pct), (Some(soc), Some(f)) if soc.is_finite() && f.is_finite() && soc < f);
    let pv_load = match (i.pv_w.filter(|x| x.is_finite()), i.load_w.filter(|x| x.is_finite())) {
        (Some(pv), Some(load)) => Some((pv, load)),
        _ => None,
    };
    let mut bound: Option<f64> = None;
    if p > 0.0 && i.no_charge {
        p = 0.0;
        reason = "charge_blocked";
    } else if p > 0.0 {
        let mut b = max_c;
        if s <= 0.0 || i.no_grid_charge {
            let surplus = pv_load.map_or(0.0, |(pv, load)| (pv - load).max(0.0));
            b = b.min(surplus);
            if p.min(max_c) > surplus {
                reason = "charge_pv_only";
            }
        }
        bound = Some(b);
        p = p.min(b);
    } else if p < 0.0 {
        if below_floor {
            p = 0.0;
            reason = "discharge_floor";
        } else {
            let mut b = max_d;
            if s >= 0.0 || i.discharge_load_only {
                let net_load = pv_load.map_or(0.0, |(pv, load)| (load - pv).max(0.0));
                b = b.min(net_load);
                if (-p).min(max_d) > net_load {
                    reason = "discharge_load_only";
                }
            }
            bound = Some(b);
            p = p.max(-b);
        }
    }
    let q = p.abs() / 10.0;
    let mut power_w = dvhub_types::js::math_round(q) * 10.0;
    if let Some(b) = bound
        && power_w > b
    {
        power_w = q.floor() * 10.0;
    }
    let min_power = if i.min_power_w.is_finite() { i.min_power_w.max(0.0) } else { 0.0 };
    if power_w < min_power {
        return Decision::forced("stop", 0.0, reason);
    }
    Decision::forced(if p > 0.0 { "charge" } else { "discharge" }, power_w, reason)
}

/// Gerätezustand der EMS-Register 13050–13052.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dev {
    pub mode: u16,
    pub cmd: u16,
    pub power_w: u16,
    /// Wanduhr der Lesung (nur Anzeige).
    pub at: i64,
}

pub fn cmd_by_name(name: &str) -> Option<u16> {
    match name {
        "charge" => Some(ems_cmd::CHARGE),
        "discharge" => Some(ems_cmd::DISCHARGE),
        "stop" => Some(ems_cmd::STOP),
        _ => None,
    }
}

/// `emsMatches`: steht am Gerät schon das Gewünschte? `ignore_mode` am Slave (folgt dem Master-Modus, Feld #5).
pub fn ems_matches(dev: Option<&Dev>, d: &Decision, tolerance_w: f64, mode_value: u16, ignore_mode: bool) -> bool {
    let Some(dev) = dev else { return false };
    if d.mode == "self" {
        return (ignore_mode || dev.mode == ems_mode::SELF) && dev.cmd == ems_cmd::STOP;
    }
    if (!ignore_mode && dev.mode != mode_value) || Some(dev.cmd) != d.command.and_then(cmd_by_name) {
        return false;
    }
    if d.command == Some("stop") {
        return true;
    }
    (f64::from(dev.power_w) - d.power_w.unwrap_or(f64::NAN)).abs() <= tolerance_w
}

/// Regler-Einstellungen (`controlWrite.gridSetpointW.sungrowEms`).
#[derive(Debug, Clone, PartialEq)]
pub struct EmsOptions {
    pub band_w: f64,
    pub gain: f64,
    pub min_power_w: f64,
    pub step_w: f64,
    pub regulate_every_ms: f64,
    pub telemetry_max_age_ms: f64,
    pub target_max_age_ms: f64,
    pub device_recheck_ms: f64,
    pub max_power_w: Option<f64>,
}

pub fn resolve_sungrow_ems_options(conf: Option<&Value>) -> EmsOptions {
    let o = prop(conf, "sungrowEms").filter(|v| v.is_object());
    let n = |k: &str, d: f64, min: f64| {
        let v = to_number(prop(o, k));
        if v.is_finite() && v >= min { v } else { d }
    };
    let mp = to_number(prop(o, "maxPowerW"));
    EmsOptions {
        band_w: n("bandW", 300.0, 0.0),
        gain: n("gain", 0.7, 0.1),
        min_power_w: n("minPowerW", 50.0, 0.0),
        step_w: n("stepW", 100.0, 0.0),
        regulate_every_ms: n("regulateEveryMs", 10000.0, 2000.0),
        telemetry_max_age_ms: n("telemetryMaxAgeMs", 20000.0, 1000.0),
        target_max_age_ms: n("targetMaxAgeMs", 120_000.0, 10000.0),
        device_recheck_ms: n("deviceRecheckMs", 60000.0, 10000.0),
        max_power_w: (mp > 0.0).then_some(mp),
    }
}

/// `sungrowEmsConf(cfg)`: das Profil bildet den Netz-Sollwert über den Sungrow-EMS nach?
pub fn sungrow_ems_conf(cfg: &Value) -> Option<&Value> {
    let c = prop(prop(Some(cfg), "controlWrite"), "gridSetpointW")?;
    (c.get("enabled") == Some(&Value::Bool(true)) && c.get("emulate").and_then(Value::as_str) == Some("sungrow-ems")).then_some(c)
}

/// N5: gewählter fester Regeltakt (0 = Auto); der Slave erbt den Master-Takt, wenn er keinen eigenen hat.
pub fn sungrow_configured_regulate_ms(cfg: &Value, is_slave: bool) -> f64 {
    let sg = prop(Some(cfg), "sungrow");
    let slave = to_number(prop(prop(sg, "secondInverter"), "regulateEveryMs"));
    if is_slave && slave.is_finite() && slave > 0.0 {
        return slave;
    }
    let master = to_number(prop(sg, "regulateEveryMs"));
    if master.is_finite() && master > 0.0 { master } else { 0.0 }
}

// ---------------------------------------------------------------------------------------------------------------------
// Zwei WR: Grenzen und Aufteilung

/// M28: Entlade-Marge im Split (Prozentpunkte über der Grenze).
pub const SUNGROW_SPLIT_DISCHARGE_MARGIN_PCT: f64 = 1.0;
const SOC_BALANCE_MARGIN_PCT: f64 = 5.0;

/// `sungrowWrAtLimit`: steht ein WR in dieser Richtung an seiner SoC-Grenze?
pub fn sungrow_wr_at_limit(charge: bool, soc: Option<f64>, floor: Option<f64>, ceil: Option<f64>, discharge_margin_pct: f64) -> bool {
    let Some(soc) = soc else { return false };
    if charge {
        return ceil.is_some_and(|c| soc >= c);
    }
    let Some(floor) = floor else { return false };
    let margin = if discharge_margin_pct.is_finite() { discharge_margin_pct.max(0.0) } else { 0.0 };
    if margin > 0.0 { soc < floor + margin } else { soc <= floor }
}

/// `socBalanceWeights` (Aufgabe 6).
#[allow(clippy::too_many_arguments)]
pub fn soc_balance_weights(
    charge: bool,
    master_max: f64,
    slave_max: f64,
    master_soc: Option<f64>,
    slave_soc: Option<f64>,
    master_cap_wh: Option<f64>,
    slave_cap_wh: Option<f64>,
    margin_pct: f64,
) -> (f64, f64) {
    let or0 = |v: Option<f64>| v.filter(|x| x.is_finite() && *x != 0.0).unwrap_or(0.0).max(0.0);
    let cap_m = Some(or0(master_cap_wh)).filter(|x| *x != 0.0).unwrap_or_else(|| or0(Some(master_max)));
    let cap_s = Some(or0(slave_cap_wh)).filter(|x| *x != 0.0).unwrap_or_else(|| or0(Some(slave_max)));
    let (Some(soc_m), Some(soc_s)) = (master_soc, slave_soc) else { return (cap_m, cap_s) };
    let margin = if margin_pct.is_finite() { margin_pct.max(0.0) } else { 0.0 };
    let r = if charge { soc_m.max(soc_s) + margin } else { soc_m.min(soc_s) - margin };
    let span_m = if charge { (r - soc_m).max(0.0) } else { (soc_m - r).max(0.0) };
    let span_s = if charge { (r - soc_s).max(0.0) } else { (soc_s - r).max(0.0) };
    let (mw, sw) = (span_m * cap_m, span_s * cap_s);
    if mw + sw <= 0.0 { (cap_m, cap_s) } else { (mw, sw) }
}

fn clamp_ratio_pct(v: f64) -> f64 {
    if v.is_finite() { dvhub_types::js::math_round(v).clamp(0.0, 100.0) } else { 50.0 }
}

/// `splitSungrowPower`: Reglerleistung nach Gewicht auf zwei WR, an die Grenzen geklemmt, Überlauf an den anderen.
pub fn split_sungrow_power(power_w: f64, master: (f64, f64), slave: Option<(f64, f64)>) -> (f64, f64) {
    let p = dvhub_types::js::math_round(if power_w.is_finite() { power_w } else { 0.0 }).max(0.0);
    let m_max = if master.0.is_finite() { master.0.max(0.0) } else { 0.0 };
    let s_max = slave.map_or(0.0, |s| if s.0.is_finite() { s.0.max(0.0) } else { 0.0 });
    if p <= 0.0 || m_max + s_max <= 0.0 {
        return (0.0, 0.0);
    }
    let Some(slave) = slave.filter(|_| s_max > 0.0) else { return (p.min(m_max), 0.0) };
    let mw = if master.1.is_finite() { master.1.max(0.0) } else { 0.0 };
    let sw = if slave.1.is_finite() { slave.1.max(0.0) } else { 0.0 };
    let total = mw + sw;
    let master_share = if total > 0.0 { p * (mw / total) } else { p * (m_max / (m_max + s_max)) };
    let mut master_w = dvhub_types::js::math_round(master_share).min(m_max);
    let mut slave_w = (p - master_w).min(s_max);
    let rest = p - (master_w + slave_w);
    if rest > 0.0 {
        if master_w < m_max {
            master_w = m_max.min(master_w + rest);
        } else {
            slave_w = s_max.min(slave_w + rest);
        }
    }
    (master_w, slave_w)
}

/// Eingaben von `splitStrategyShares`.
#[derive(Debug, Clone, Default)]
pub struct ShareArgs {
    pub power_w: f64,
    pub charge: bool,
    pub master_max: f64,
    pub slave_max: f64,
    pub master_soc: Option<f64>,
    pub slave_soc: Option<f64>,
    pub master_capacity_wh: Option<f64>,
    pub slave_capacity_wh: Option<f64>,
    pub ratio_master_pct: f64,
    pub min_power_w: f64,
    pub master_floor_pct: Option<f64>,
    pub slave_floor_pct: Option<f64>,
    pub master_ceil_pct: Option<f64>,
    pub slave_ceil_pct: Option<f64>,
    pub discharge_margin_pct: f64,
    pub master_stalled: bool,
    pub slave_stalled: bool,
}

/// Ergebnis von `splitStrategyShares`.
#[derive(Debug, Clone, PartialEq)]
pub struct Shares {
    pub master_w: f64,
    pub slave_w: f64,
    pub slave_uncommanded: bool,
    /// `soc` | `stalled`.
    pub master_out: Option<&'static str>,
    pub slave_out: Option<&'static str>,
}

/// `splitStrategyShares`: Reglerleistung nach der Strategie auf zwei WR aufteilen (Punkt 1, Aufgabe 1/6, M28).
pub fn split_strategy_shares(strategy: &str, a: &ShareArgs) -> Shares {
    let p = dvhub_types::js::math_round(if a.power_w.is_finite() { a.power_w } else { 0.0 }).max(0.0);
    let mut m_max = if a.master_max.is_finite() { a.master_max.max(0.0) } else { 0.0 };
    let mut s_max = if a.slave_max.is_finite() { a.slave_max.max(0.0) } else { 0.0 };
    let at_limit = |soc, floor, ceil| sungrow_wr_at_limit(a.charge, soc, floor, ceil, a.discharge_margin_pct);
    let mut master_out = None;
    let mut slave_out = None;
    if at_limit(a.master_soc, a.master_floor_pct, a.master_ceil_pct) && m_max > 0.0 {
        m_max = 0.0;
        master_out = Some("soc");
    }
    if at_limit(a.slave_soc, a.slave_floor_pct, a.slave_ceil_pct) && s_max > 0.0 {
        s_max = 0.0;
        slave_out = Some("soc");
    }
    let strat = if SPLIT_STRATEGIES.contains(&strategy) { strategy } else { "soc-balance" };
    if p <= 0.0 {
        return Shares { master_w: 0.0, slave_w: 0.0, slave_uncommanded: strat == "master-only", master_out, slave_out };
    }
    if strat == "master-only" {
        return Shares { master_w: p.min(m_max), slave_w: 0.0, slave_uncommanded: true, master_out, slave_out: None };
    }
    if a.master_stalled && !a.slave_stalled && s_max > 0.0 && m_max > 0.0 {
        m_max = 0.0;
        master_out = Some("stalled");
    } else if a.slave_stalled && !a.master_stalled && m_max > 0.0 && s_max > 0.0 {
        s_max = 0.0;
        slave_out = Some("stalled");
    }
    if s_max <= 0.0 {
        return Shares { master_w: p.min(m_max), slave_w: 0.0, slave_uncommanded: false, master_out, slave_out };
    }
    if m_max <= 0.0 {
        return Shares { master_w: 0.0, slave_w: p.min(s_max), slave_uncommanded: false, master_out, slave_out };
    }
    let cap = |v: Option<f64>| v.filter(|x| x.is_finite()).unwrap_or(0.0).max(0.0);
    let (mw, sw) = match strat {
        "ratio" => {
            let m = clamp_ratio_pct(a.ratio_master_pct);
            (m, 100.0 - m)
        }
        "by-capacity" => (cap(a.master_capacity_wh), cap(a.slave_capacity_wh)),
        "by-power" => (m_max, s_max),
        "priority-master" => (1.0, 0.0),
        "priority-slave" => (0.0, 1.0),
        _ => soc_balance_weights(
            a.charge,
            m_max,
            s_max,
            a.master_soc,
            a.slave_soc,
            a.master_capacity_wh,
            a.slave_capacity_wh,
            SOC_BALANCE_MARGIN_PCT,
        ),
    };
    let (mut master_w, mut slave_w) = split_sungrow_power(p, (m_max, mw), Some((s_max, sw)));
    let min = if a.min_power_w.is_finite() { a.min_power_w.max(0.0) } else { 0.0 };
    if master_w > 0.0 && master_w < min && slave_w + master_w <= s_max {
        slave_w += master_w;
        master_w = 0.0;
    } else if slave_w > 0.0 && slave_w < min && master_w + slave_w <= m_max {
        master_w += slave_w;
        slave_w = 0.0;
    }
    Shares { master_w, slave_w, slave_uncommanded: false, master_out, slave_out }
}

/// `sungrowReserveWh`: nutzbare Reserve über dem Mindest-SoC (Wh, ≥ 0).
pub fn sungrow_reserve_wh(soc: Option<f64>, capacity_wh: f64, min_soc: f64) -> Option<f64> {
    let soc = soc.filter(|x| x.is_finite())?;
    if !(capacity_wh > 0.0) {
        return None;
    }
    let floor = if min_soc.is_finite() { min_soc } else { 0.0 };
    Some(dvhub_types::js::math_round((((soc - floor) / 100.0) * capacity_wh).max(0.0)))
}

/// `sungrowHeadroomWh`: freier Platz bis zum Max-SoC (Wh, ≥ 0).
pub fn sungrow_headroom_wh(soc: Option<f64>, capacity_wh: f64, max_soc: Option<f64>) -> Option<f64> {
    let soc = soc.filter(|x| x.is_finite())?;
    if !(capacity_wh > 0.0) {
        return None;
    }
    let ceil = max_soc.filter(|x| x.is_finite()).unwrap_or(100.0);
    Some(dvhub_types::js::math_round((((ceil - soc) / 100.0) * capacity_wh).max(0.0)))
}

/// Text einer Entscheidung (Node `describe`).
pub fn describe(d: &Decision, mode_value: u16) -> String {
    if d.mode == "self" {
        return "Self-consumption".into();
    }
    let name = if mode_value == ems_mode::EXTERNAL { "External EMS" } else { "Zwangsbetrieb" };
    match d.command {
        Some("stop") => format!("{name} Stopp"),
        Some(c) => {
            let p = d.power_w.map_or_else(|| "undefined".to_string(), crate::sungrow::util::js_num_text);
            format!("{name} {} {p} W", if c == "charge" { "Laden" } else { "Entladen" })
        }
        None => format!("{name} undefined undefined W"),
    }
}

/// Wert einer JSON-Zahl, wie Node `fin(v) ? Number(v) : null` (`''` zählt nicht).
pub fn opt_num(v: Option<&Value>) -> Option<f64> {
    fin(v).then(|| to_number(v))
}

/// Wie [`opt_num`], aber `''` → 0 (Node `v != null && Number.isFinite(Number(v))`).
pub fn opt_num_loose(v: Option<&Value>) -> Option<f64> {
    fin_loose(v).then(|| to_number(v))
}

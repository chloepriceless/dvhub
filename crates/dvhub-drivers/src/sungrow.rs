//! Sungrow-Hybrid **lesend**: `services/inverter/sungrow.js`, `sungrow-second.js` und `sungrow-soc-guard.js` @ 84694cce.
//!
//! * Geräteerkennung [`identify_sungrow`] (Typcode, Seriennummer, BDC-Nennleistung, Kapazitätsvorschlag), Tageswerte und
//!   Zustand aus dem Info-Block 13000–13045 ([`decode_sungrow_info_block`]), Betriebszustand ([`running_state_text`],
//!   Notladung [`is_sungrow_emergency_charge`]), fensterrelativer SoC → echter SoC ([`sungrow_real_soc_pct`]).
//! * Zweiter WR im Master/Slave-Parallelbetrieb **nur lesend** ([`SungrowSecond`], eigener Modbus-Client je WR) und die
//!   System-Telemetrie beider WR ([`second_inverter_telemetry`], [`sungrow_system_telemetry`], [`sungrow_second_view`]).
//! * M37 (Feld 02.12.): Plausibilität des Ladestands je WR ([`SocGuard`]); ein Sprung (z. B. 0 % beim Wiederverbinden)
//!   hält den letzten geprüften Wert und gilt als unsicher. Frische des zweiten WR monoton (A24).
//!
//! Nichts hier schreibt. Register 13058/13059 und 33047/33048 werden nur gelesen (FC 3); Schreiben (EMS, Herzschlag,
//! Grenzen) ist M3 und geht nur über das Schreibtor.

use crate::point_read::{self, Conf};
use crate::poller::RegisterSource;
use dvhub_config::js::{prop, to_js_string, to_number, trim, truthy};
use dvhub_types::js::round_fixed as round_to;
use serde::Serialize;
use serde_json::Value;

/// Doku-Adresse → Draht-Adresse.
pub const fn wire(doc: u16) -> u16 {
    doc - 1
}

/// Appendix 1 „Adaptive Inverter Models“ (V1.1.9): Typcode → (Modell, Serie, Phasen).
const MODELS: &[(u16, &str, &str, u8)] = &[
    (0xd17, "SH3.0RS", "SH3.0-6.0RS", 1),
    (0xd0d, "SH3.6RS", "SH3.0-6.0RS", 1),
    (0xd18, "SH4.0RS", "SH3.0-6.0RS", 1),
    (0xd0f, "SH5.0RS", "SH3.0-6.0RS", 1),
    (0xd10, "SH6.0RS", "SH3.0-6.0RS", 1),
    (0xd1a, "SH8.0RS", "SH8.0-10RS", 1),
    (0xd1b, "SH10RS", "SH8.0-10RS", 1),
    (0xe00, "SH5.0RT", "SH5.0-10RT", 3),
    (0xe01, "SH6.0RT", "SH5.0-10RT", 3),
    (0xe02, "SH8.0RT", "SH5.0-10RT", 3),
    (0xe03, "SH10RT", "SH5.0-10RT", 3),
    (0xe10, "SH5.0RT-20", "SH5.0-10RT", 3),
    (0xe11, "SH6.0RT-20", "SH5.0-10RT", 3),
    (0xe12, "SH8.0RT-20", "SH5.0-10RT", 3),
    (0xe13, "SH10RT-20", "SH5.0-10RT", 3),
    (0xe0c, "SH5.0RT-V112", "SH5.0-10RT", 3),
    (0xe0d, "SH6.0RT-V112", "SH5.0-10RT", 3),
    (0xe0e, "SH8.0RT-V112", "SH5.0-10RT", 3),
    (0xe0f, "SH10RT-V112", "SH5.0-10RT", 3),
    (0xe08, "SH5.0RT-V122", "SH5.0-10RT", 3),
    (0xe09, "SH6.0RT-V122", "SH5.0-10RT", 3),
    (0xe0a, "SH8.0RT-V122", "SH5.0-10RT", 3),
    (0xe0b, "SH10RT-V122", "SH5.0-10RT", 3),
    (0xe20, "SH5T", "SH5-25T", 3),
    (0xe21, "SH6T", "SH5-25T", 3),
    (0xe22, "SH8T", "SH5-25T", 3),
    (0xe23, "SH10T", "SH5-25T", 3),
    (0xe24, "SH12T", "SH5-25T", 3),
    (0xe25, "SH15T", "SH5-25T", 3),
    (0xe26, "SH20T", "SH5-25T", 3),
    (0xe28, "SH25T", "SH5-25T", 3),
    (0xd27, "MG5RL", "MG5-6RL", 1),
    (0xd28, "MG6RL", "MG5-6RL", 1),
];

const U16_NA: u16 = 0xffff;
const S16_NA: u16 = 0x7fff;

fn u16_na(w: u16) -> Option<u16> {
    (w != U16_NA).then_some(w)
}

fn s16_na(w: u16) -> Option<i32> {
    (w != S16_NA).then(|| i32::from(w as i16))
}

/// `decodeSungrowString(regs)`: UTF-8 (High-Byte zuerst) bis zum ersten NUL, JS-`trim`, leer → `None`.
pub fn decode_sungrow_string(regs: &[u16]) -> Option<String> {
    let bytes: Vec<u8> = regs.iter().flat_map(|w| w.to_be_bytes()).collect();
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..end]);
    let t = trim(&text);
    (!t.is_empty()).then(|| t.to_string())
}

/// `tenth(v)`: `Math.round(v) / 10` (ganze Rohwerte).
fn tenth(v: Option<i32>) -> Option<f64> {
    v.map(|x| f64::from(x) / 10.0)
}

/// Tageswerte und Zustand aus dem Block Doku 13000–13045 (46 Register, FC 4).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoBlock {
    pub running_state: Option<u16>,
    pub running_state_text: Option<String>,
    pub power_flow: Option<u16>,
    pub daily_pv_kwh: Option<f64>,
    pub daily_direct_consumption_kwh: Option<f64>,
    pub soh_pct: Option<f64>,
    pub battery_temp_c: Option<f64>,
    pub daily_discharge_kwh: Option<f64>,
    pub daily_import_kwh: Option<f64>,
    pub daily_charge_kwh: Option<f64>,
    pub daily_export_kwh: Option<f64>,
}

/// `decodeSungrowInfoBlock(regs)`.
pub fn decode_sungrow_info_block(regs: &[u16]) -> Option<InfoBlock> {
    if regs.len() < 46 {
        return None;
    }
    let at = |doc: usize| regs[doc - 13000];
    let u = |doc: usize| u16_na(at(doc)).map(i32::from);
    let running_state = u16_na(at(13000));
    Some(InfoBlock {
        running_state,
        running_state_text: running_state_text(running_state),
        power_flow: u16_na(at(13001)),
        daily_pv_kwh: tenth(u(13002)),
        daily_direct_consumption_kwh: tenth(u(13017)),
        soh_pct: tenth(u(13024)),
        battery_temp_c: tenth(s16_na(at(13025))),
        daily_discharge_kwh: tenth(u(13026)),
        daily_import_kwh: tenth(u(13036)),
        daily_charge_kwh: tenth(u(13040)),
        daily_export_kwh: tenth(u(13045)),
    })
}

/// Appendix 2 — Running State.
pub fn running_state_text(code: Option<u16>) -> Option<String> {
    let code = code?;
    let t = match code {
        0x0000 | 0x0040 => "Betrieb (Netz)",
        0x0400 => "Wartungsbetrieb Akku",
        0x0800 => "Zwangsbetrieb (Compulsory)",
        0x1000 => "Inselbetrieb",
        0x4000 => "Externes EMS",
        0x4001 => "Notladung Akku",
        0x8000 | 0x0001 => "Stopp",
        0x1300 | 0x0002 => "Stopp (Taste/App)",
        0x1500 | 0x0004 => "Not-Aus",
        0x1400 | 0x0008 => "Standby",
        0x1200 | 0x0010 => "Start-Standby",
        0x1600 | 0x0020 => "Startet",
        0x9100 => "Betrieb mit Warnung",
        0x8100 | 0x0080 => "Leistung reduziert",
        0x8200 => "Fernvorgabe (Dispatch)",
        0x5500 | 0x0100 => "Fehler",
        c => return Some(format!("Zustand 0x{c:04x}")),
    };
    Some(t.to_string())
}

pub const RUNNING_STATE_EMERGENCY_CHARGE: u16 = 0x4001;

/// Notladung (runningState 0x4001): der WR lädt unter seinem Min-SoC eigenmächtig aus dem Netz – nicht steuerbar.
pub fn is_sungrow_emergency_charge(running_state: Option<u16>) -> bool {
    running_state == Some(RUNNING_STATE_EMERGENCY_CHARGE)
}

/// Fensterrelativer SoC → echter SoC: `min + gemeldet × (max − min)/100`, ohne gültiges Fenster der gemeldete Wert;
/// Ergebnis auf 0…100 begrenzt.
pub fn sungrow_real_soc_pct(reported: Option<f64>, min: Option<f64>, max: Option<f64>) -> Option<f64> {
    let fin = |v: Option<f64>| v.filter(|x| x.is_finite());
    let r = fin(reported)?;
    let clamp = |x: f64| x.clamp(0.0, 100.0);
    match (fin(min), fin(max)) {
        (Some(mn), Some(mx)) if mx > mn => Some(clamp(mn + (r * (mx - mn)) / 100.0)),
        _ => Some(clamp(r)),
    }
}

// ---------------------------------------------------------------------------------------------
// Geräteerkennung

/// Ergebnis von `identifySungrow`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub vendor: &'static str,
    pub type_code: Option<u16>,
    pub type_code_hex: Option<String>,
    pub model: Option<&'static str>,
    pub series: Option<&'static str>,
    pub phases: Option<u8>,
    pub supported: bool,
    pub serial: Option<String>,
    pub nominal_w: Option<f64>,
    pub bdc_rated_w: Option<f64>,
    pub battery_capacity_suggestion_wh: Option<f64>,
}

/// Eine FC-4/FC-3-Lesung über die Verbindung `base` (`{host, port, unitId, timeoutMs}`), ohne `atomic` wie Node.
pub(crate) async fn read_conn<S: RegisterSource>(src: &S, base: &Conf, fc: u8, address: u16, quantity: u16) -> Result<Vec<u16>, String> {
    let mut c = base.clone();
    c.insert("fc".into(), Value::from(fc));
    let req = point_read::request(&c, f64::from(address), f64::from(quantity)).map_err(|e| e.msg)?;
    src.read(req).await
}

/// `identifySungrow(read)`: Typcode/Nennleistung (Pflicht), Seriennummer, BDC-Nennleistung, Kapazität (Zusatz).
pub async fn identify_sungrow<S: RegisterSource>(src: &S, base: &Conf) -> Result<Identity, String> {
    let head = read_conn(src, base, 4, wire(5000), 2).await?;
    let type_code = head.first().copied().and_then(u16_na);
    let nominal = head.get(1).copied().and_then(u16_na);
    let known = type_code.and_then(|t| MODELS.iter().find(|m| m.0 == t));
    let serial = read_conn(src, base, 4, wire(4990), 10).await.ok().and_then(|r| decode_sungrow_string(&r));
    let bdc_rated_w = match read_conn(src, base, 4, wire(5628), 1).await {
        Ok(r) => r.first().copied().and_then(u16_na).filter(|b| *b != 0).map(|b| f64::from(b) * 100.0),
        Err(_) => None,
    };
    let battery_capacity_suggestion_wh = match read_conn(src, base, 4, wire(5639), 1).await {
        Ok(r) => r.first().copied().and_then(u16_na).filter(|c| *c != 0).map(|c| f64::from(c) * 10.0),
        Err(_) => None,
    };
    Ok(Identity {
        vendor: "sungrow",
        type_code,
        type_code_hex: type_code.map(|t| format!("0x{t:X}")),
        model: known.map(|m| m.1),
        series: known.map(|m| m.2),
        phases: known.map(|m| m.3),
        supported: known.is_some(),
        serial,
        nominal_w: nominal.map(|n| f64::from(n) * 100.0),
        bdc_rated_w,
        battery_capacity_suggestion_wh,
    })
}

/// Gelesene Gerätegrenzen des Masters (Info-Takt): 33047/33048 (×10 W), 33049 (×10 Wh), 13058/13059 (0,1 %).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLimits {
    pub max_charge_w_device: Option<f64>,
    pub max_discharge_w_device: Option<f64>,
    pub battery_capacity_limit_wh: Option<f64>,
    pub max_soc_pct_device: Option<f64>,
    pub min_soc_pct_device: Option<f64>,
    pub limits_at: i64,
}

/// `state.victron.device` (Geräteerkennung Sungrow): Erkennung, Verbindung, Info-Block, Gerätegrenzen.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SungrowDevice {
    #[serde(flatten)]
    pub identity: Identity,
    pub endpoint_key: String,
    pub identified_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info: Option<InfoBlock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info_at: Option<i64>,
    #[serde(flatten)]
    pub limits: Option<DeviceLimits>,
}

/// `endpointKeyOf(v)`: `${host ?? ''}:${port ?? ''}:${unitId ?? ''}`.
pub fn endpoint_key_of(v: &Conf) -> String {
    let p = |k: &str| match v.get(k) {
        None | Some(Value::Null) => String::new(),
        x => to_js_string(x),
    };
    format!("{}:{}:{}", p("host"), p("port"), p("unitId"))
}

// ---------------------------------------------------------------------------------------------
// Zweiter WR (Master/Slave), nur lesend

pub const SPLIT_STRATEGIES: [&str; 7] =
    ["master-only", "ratio", "by-capacity", "by-power", "soc-balance", "priority-master", "priority-slave"];
pub const SOC_BALANCE_DEADBAND_PCT: f64 = 10.0;

/// `resolveSecondInverter(cfg)`: Verbindung und Schalter des zweiten WR (`cfg.sungrow.secondInverter`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecondInverter {
    pub host: String,
    pub port: f64,
    pub unit_id: f64,
    pub timeout_ms: f64,
    pub aggregate_telemetry: bool,
    pub strategy_charge: String,
    pub strategy_discharge: String,
    pub ratio_master_pct: f64,
    pub soc_balance_deadband_pct: f64,
    pub max_charge_w: f64,
    pub max_discharge_w: f64,
    pub battery_capacity_wh: f64,
    pub enabled: bool,
}

/// `Number(v) || d` (NaN und 0 → d).
fn num_or(v: Option<&Value>, d: f64) -> f64 {
    let n = to_number(v);
    if n == 0.0 || n.is_nan() { d } else { n }
}

pub fn resolve_second_inverter(cfg: &Value) -> SecondInverter {
    let o = prop(prop(Some(cfg), "sungrow"), "secondInverter");
    let c = o.filter(|v| v.is_object());
    let g = |k: &str| c.and_then(|c| c.get(k));
    let host = if truthy(g("host")) { trim(&to_js_string(g("host"))).to_string() } else { String::new() };
    let t = to_number(g("timeoutMs"));
    let unit = to_number(g("unitId"));
    let legacy = if g("control").and_then(Value::as_str) == Some("self-only") { "master-only" } else { "soc-balance" };
    let pick = |k: &str| {
        let v = if truthy(g(k)) { to_js_string(g(k)) } else { String::new() };
        SPLIT_STRATEGIES.contains(&v.as_str()).then_some(v)
    };
    let strategy_charge = pick("strategyCharge").unwrap_or_else(|| legacy.to_string());
    let strategy_discharge = pick("strategyDischarge").unwrap_or_else(|| strategy_charge.clone());
    let ratio = to_number(g("ratioMasterPct"));
    let dead = to_number(g("socBalanceDeadbandPct"));
    SecondInverter {
        enabled: !host.is_empty(),
        host,
        port: num_or(g("port"), 502.0),
        unit_id: if unit.is_finite() { unit } else { 1.0 },
        timeout_ms: if t.is_finite() && t > 0.0 { t } else { 1500.0 },
        aggregate_telemetry: g("aggregateTelemetry") == Some(&Value::Bool(true)),
        strategy_charge,
        strategy_discharge,
        ratio_master_pct: if ratio.is_finite() { dvhub_types::js::math_round(ratio).clamp(0.0, 100.0) } else { 50.0 },
        soc_balance_deadband_pct: if dead.is_finite() { dead.clamp(0.0, 50.0) } else { SOC_BALANCE_DEADBAND_PCT },
        max_charge_w: num_or(g("maxChargeW"), 0.0),
        max_discharge_w: num_or(g("maxDischargeW"), 0.0),
        battery_capacity_wh: num_or(g("batteryCapacityWh"), 0.0),
    }
}

/// Veröffentlichter Zustand des zweiten WR (`state.sungrowSecond`, ohne `health`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecondState {
    pub enabled: bool,
    pub online: Option<bool>,
    pub host: Option<String>,
    pub battery_power_w: Option<f64>,
    pub pv_power_w: Option<f64>,
    pub soc_pct: Option<f64>,
    /// M37: Ladestand unsicher (Sprung) – der Netzstrom-Zähler kappt dann nicht; `soc_raw_pct` = gelesener Wert.
    /// `None` (fehlt im JSON) bei „nicht konfiguriert“/„kein Modbus“ wie Node (dort setzt nur der Lesetakt die Felder).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soc_uncertain: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soc_uncertain_reason: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soc_raw_pct: Option<Option<f64>>,
    pub bdc_rated_w: Option<f64>,
    pub battery_capacity_suggestion_wh: Option<f64>,
    pub max_charge_w_device: Option<f64>,
    pub max_discharge_w_device: Option<f64>,
    pub battery_capacity_limit_wh: Option<f64>,
    pub max_soc_pct_device: Option<f64>,
    pub min_soc_pct_device: Option<f64>,
    pub running_state: Option<u16>,
    pub running_state_text: Option<String>,
    pub emergency_charge: bool,
    pub aggregate: bool,
    pub tick_ms: Option<u64>,
    pub errors: u32,
    pub updated_at: i64,
    /// A24: monotone Marke zu `updated_at` (Node `stampMono(state.sungrowSecond, 'updatedAt')`), nie im JSON.
    #[serde(skip)]
    pub updated_mono: Option<std::time::Instant>,
    pub reason: Option<String>,
}

/// `secondInverterTelemetry(state, cfg, { nowMs, maxAgeMs })`: aggregierbare Slave-Messung oder `None`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecondTelemetry {
    pub battery_power_w: Option<f64>,
    pub pv_power_w: Option<f64>,
    pub soc_pct: Option<f64>,
    pub bdc_rated_w: Option<f64>,
    pub max_charge_w_device: Option<f64>,
    pub max_discharge_w_device: Option<f64>,
    pub min_soc_pct_device: Option<f64>,
    pub max_soc_pct_device: Option<f64>,
    pub emergency_charge: bool,
    /// M37: Ladestand des Slave unsicher (Plausibilität im Begleitdienst).
    pub soc_uncertain: bool,
    pub soc_raw_pct: Option<f64>,
}

pub const SECOND_MAX_AGE_MS: i64 = 20_000;

/// Alter des Slave-Stands: monoton, wenn der Begleitdienst seinen Stempel monoton markiert hat (A24, gleiche Uhr),
/// sonst Wanduhr wie bisher.
pub fn second_age_ms(s: &SecondState, now_ms: i64, now_mono: Option<std::time::Instant>) -> i64 {
    match (s.updated_mono, now_mono) {
        (Some(at), Some(now)) => i64::try_from(now.saturating_duration_since(at).as_millis()).unwrap_or(i64::MAX),
        _ => now_ms - s.updated_at,
    }
}

/// `secondInverterTelemetry(state, cfg, { nowMs, maxAgeMs, monoNow })` (84694cce: Alter monoton, M37-Felder).
pub fn second_inverter_telemetry(s: Option<&SecondState>, cfg: &Value, now_ms: i64, max_age_ms: i64) -> Option<SecondTelemetry> {
    second_inverter_telemetry_at(s, cfg, now_ms, None, max_age_ms)
}

pub fn second_inverter_telemetry_at(
    s: Option<&SecondState>,
    cfg: &Value,
    now_ms: i64,
    now_mono: Option<std::time::Instant>,
    max_age_ms: i64,
) -> Option<SecondTelemetry> {
    if !resolve_second_inverter(cfg).aggregate_telemetry {
        return None;
    }
    let s = s.filter(|s| s.online == Some(true))?;
    if second_age_ms(s, now_ms, now_mono) > max_age_ms {
        return None;
    }
    let emergency = s.emergency_charge || is_sungrow_emergency_charge(s.running_state);
    let pos = |v: Option<f64>| v.filter(|x| *x > 0.0);
    Some(SecondTelemetry {
        battery_power_w: if emergency { None } else { s.battery_power_w },
        pv_power_w: s.pv_power_w,
        soc_pct: s.soc_pct,
        bdc_rated_w: pos(s.bdc_rated_w),
        max_charge_w_device: pos(s.max_charge_w_device),
        max_discharge_w_device: pos(s.max_discharge_w_device),
        min_soc_pct_device: s.min_soc_pct_device,
        max_soc_pct_device: s.max_soc_pct_device,
        emergency_charge: emergency,
        soc_uncertain: s.soc_uncertain == Some(true),
        soc_raw_pct: if s.soc_uncertain == Some(true) { s.soc_raw_pct.flatten().filter(|x| x.is_finite()) } else { None },
    })
}

// --- M37: Plausibilität des Ladestands (sungrow-soc-guard.js) --------------------------------------------------------

pub const SOC_GUARD_TOLERANCE_PCT: f64 = 3.0;
pub const SOC_GUARD_RATE_PCT_PER_MIN: f64 = 4.0;
pub const SOC_GUARD_CONFIRM_COUNT: u32 = 5;
pub const SOC_GUARD_CONFIRM_MS: f64 = 5.0 * 60_000.0;
pub const SOC_GUARD_HOLD_MAX_MS: f64 = 10.0 * 60_000.0;
pub const SOC_GUARD_MAX_ALLOWED_PCT: f64 = 40.0;

/// Ergebnis einer Prüfung (`{ socPct, uncertain, reason, raw }`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SocCheck {
    pub soc_pct: Option<f64>,
    pub uncertain: bool,
    pub reason: Option<&'static str>,
    pub raw: Option<f64>,
}

#[derive(Debug, Clone)]
struct SocGuardState {
    trusted: f64,
    trusted_mono: f64,
    pending: Option<(f64, f64, u32)>, // Wert, seit (monoton), Anzahl
}

/// `createSungrowSocGuard()`: je Schlüssel (`master`/`slave`) der letzte geprüfte Wert. Ein neuer Wert gilt, wenn er
/// höchstens `3 + 4 × Minuten` (höchstens 40) Punkte abweicht; sonst hält der Wächter den geprüften Wert (bis 10 min,
/// danach `None`) und meldet „unsicher“. Fünf zueinander passende Lesungen über mindestens 5 min gelten als echt
/// (`soc_rebased`, auch dieser Schritt noch unsicher). Zeit monoton vom Aufrufer (ms).
#[derive(Debug, Clone, Default)]
pub struct SocGuard {
    st: std::collections::BTreeMap<String, SocGuardState>,
}

impl SocGuard {
    pub fn check(&mut self, key: &str, raw: Option<f64>, mono_ms: f64) -> SocCheck {
        let fin = raw.filter(|v| v.is_finite());
        let (Some(v), true) = (fin, mono_ms.is_finite()) else {
            return SocCheck { soc_pct: None, uncertain: false, reason: None, raw: fin };
        };
        let t = mono_ms;
        let Some(s) = self.st.get_mut(key) else {
            self.st.insert(key.into(), SocGuardState { trusted: v, trusted_mono: t, pending: None });
            return SocCheck { soc_pct: Some(v), uncertain: false, reason: None, raw: Some(v) };
        };
        let minutes = (t - s.trusted_mono).max(0.0) / 60_000.0;
        let allowed = SOC_GUARD_MAX_ALLOWED_PCT.min(SOC_GUARD_TOLERANCE_PCT + SOC_GUARD_RATE_PCT_PER_MIN * minutes);
        if (v - s.trusted).abs() <= allowed {
            *s = SocGuardState { trusted: v, trusted_mono: t, pending: None };
            return SocCheck { soc_pct: Some(v), uncertain: false, reason: None, raw: Some(v) };
        }
        match s.pending.as_mut() {
            Some(p) if (v - p.0).abs() <= SOC_GUARD_TOLERANCE_PCT => {
                p.2 += 1;
                p.0 = v;
            }
            _ => s.pending = Some((v, t, 1)),
        }
        if let Some((_, since, count)) = s.pending
            && count >= SOC_GUARD_CONFIRM_COUNT
            && t - since >= SOC_GUARD_CONFIRM_MS
        {
            *s = SocGuardState { trusted: v, trusted_mono: t, pending: None };
            return SocCheck { soc_pct: Some(v), uncertain: true, reason: Some("soc_rebased"), raw: Some(v) };
        }
        if t - s.trusted_mono <= SOC_GUARD_HOLD_MAX_MS {
            return SocCheck { soc_pct: Some(s.trusted), uncertain: true, reason: Some("soc_implausible"), raw: Some(v) };
        }
        SocCheck { soc_pct: None, uncertain: true, reason: Some("soc_implausible"), raw: Some(v) }
    }

    /// `reset(key?)`: ohne Schlüssel alles vergessen.
    pub fn reset(&mut self, key: Option<&str>) {
        match key {
            Some(k) => {
                self.st.remove(k);
            }
            None => self.st.clear(),
        }
    }
}

/// `sungrowSystemSoc`: kapazitätsgewichtet (ohne beide Kapazitäten: Mittel), `toFixed(2)`.
pub fn sungrow_system_soc(master: Option<f64>, second: Option<f64>, master_cap_wh: f64, second_cap_wh: f64) -> Option<f64> {
    match (master, second) {
        (None, None) => None,
        (None, s) => s,
        (m, None) => m,
        (Some(m), Some(s)) => {
            let cm = if master_cap_wh > 0.0 { master_cap_wh } else { 0.0 };
            let cs = if second_cap_wh > 0.0 { second_cap_wh } else { 0.0 };
            if cm > 0.0 && cs > 0.0 { Some(round_to((m * cm + s * cs) / (cm + cs), 2)) } else { Some(round_to((m + s) / 2.0, 2)) }
        }
    }
}

/// `sungrowSocFloor`: der niedrigere der beiden SoC.
pub fn sungrow_soc_floor(master: Option<f64>, second: Option<f64>) -> Option<f64> {
    match (master, second) {
        (Some(m), Some(s)) => Some(m.min(s)),
        (m, s) => m.or(s),
    }
}

/// Ergebnis von `sungrowSystemTelemetry` (nur gesetzte Felder).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemTelemetry {
    pub soc_floor_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_master_battery_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_power_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_master_pv_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pv_power_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pv_total_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_master_soc_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soc: Option<f64>,
}

/// Master-Werte für [`sungrow_system_telemetry`].
#[derive(Debug, Clone, Copy, Default)]
pub struct MasterValues {
    pub battery_power_w: Option<f64>,
    pub pv_power_w: Option<f64>,
    pub pv_total_w: Option<f64>,
    pub soc: Option<f64>,
}

pub fn sungrow_system_telemetry(
    m: MasterValues,
    second: Option<&SecondTelemetry>,
    master_cap_wh: f64,
    second_cap_wh: f64,
) -> Option<SystemTelemetry> {
    let second = second?;
    let fin = |v: Option<f64>| v.filter(|x| x.is_finite());
    let (m_bat, m_pv, m_pv_tot, m_soc) = (fin(m.battery_power_w), fin(m.pv_power_w), fin(m.pv_total_w), fin(m.soc));
    let mut out = SystemTelemetry { soc_floor_pct: sungrow_soc_floor(m_soc, second.soc_pct), ..Default::default() };
    if let (Some(mb), Some(sb)) = (m_bat, second.battery_power_w) {
        out.sungrow_master_battery_w = Some(mb);
        out.battery_power_w = Some(round_to(mb + sb, 3));
    }
    if let (Some(mp), Some(sp)) = (m_pv, second.pv_power_w) {
        out.sungrow_master_pv_w = Some(mp);
        let pv = round_to(mp + sp, 3);
        out.pv_power_w = Some(pv);
        out.pv_total_w = Some(m_pv_tot.map_or(pv, |t| round_to(t + sp, 3)));
    }
    if let (Some(sys), Some(ms)) = (sungrow_system_soc(m_soc, second.soc_pct, master_cap_wh, second_cap_wh), m_soc) {
        out.sungrow_master_soc_pct = Some(ms);
        out.soc = Some(sys);
    }
    Some(out)
}

/// `sungrowSecondView(state, cfg)`: Zusammenfassung des zweiten WR für die Anzeige (ohne Host).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecondView {
    pub online: Option<bool>,
    pub reason: Option<String>,
    pub aggregate: bool,
    pub strategy_charge: String,
    pub strategy_discharge: String,
    pub soc_pct: Option<f64>,
    pub battery_power_w: Option<f64>,
    pub pv_power_w: Option<f64>,
    pub bdc_rated_w: Option<f64>,
    pub battery_capacity_suggestion_wh: Option<f64>,
    pub max_charge_w_device: Option<f64>,
    pub max_discharge_w_device: Option<f64>,
    pub battery_capacity_limit_wh: Option<f64>,
    pub min_soc_pct_device: Option<f64>,
    pub max_soc_pct_device: Option<f64>,
    pub running_state: Option<u16>,
    pub running_state_text: Option<String>,
    pub emergency_charge: bool,
    pub tick_ms: Option<u64>,
}

pub fn sungrow_second_view(s: Option<&SecondState>, cfg: &Value) -> Option<SecondView> {
    let c = resolve_second_inverter(cfg);
    if !c.enabled {
        return None;
    }
    let online = s.and_then(|s| s.online);
    let live = online == Some(true);
    let pick = |v: Option<f64>| if live { v.filter(|x| x.is_finite()) } else { None };
    let s0 = SecondState::default();
    let st = s.unwrap_or(&s0);
    Some(SecondView {
        online,
        reason: s.and_then(|s| s.reason.clone()),
        aggregate: c.aggregate_telemetry,
        strategy_charge: c.strategy_charge,
        strategy_discharge: c.strategy_discharge,
        soc_pct: pick(st.soc_pct),
        battery_power_w: pick(st.battery_power_w),
        pv_power_w: pick(st.pv_power_w),
        bdc_rated_w: pick(st.bdc_rated_w),
        battery_capacity_suggestion_wh: pick(st.battery_capacity_suggestion_wh),
        max_charge_w_device: pick(st.max_charge_w_device),
        max_discharge_w_device: pick(st.max_discharge_w_device),
        battery_capacity_limit_wh: pick(st.battery_capacity_limit_wh),
        min_soc_pct_device: pick(st.min_soc_pct_device),
        max_soc_pct_device: pick(st.max_soc_pct_device),
        running_state: if live { st.running_state } else { None },
        running_state_text: if live { st.running_state_text.clone() } else { None },
        emergency_charge: live && st.emergency_charge,
        tick_ms: s.and_then(|s| s.tick_ms),
    })
}

pub const SUNGROW_SECOND_TICK_MS: u64 = 5000;
const OFFLINE_AFTER_ERRORS: u32 = 3;
pub const SUNGROW_SECOND_CONFIG_EVERY_MS: i64 = 15_000;

/// `/modbus exception \d/i`.
pub(crate) fn is_modbus_exception(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.match_indices("modbus exception ").any(|(i, m)| lower[i + m.len()..].chars().next().is_some_and(|c| c.is_ascii_digit()))
}

/// FC-3-Block `[start_doc, start_doc + qty)` lesen; bei Modbus-Ausnahme dauerhaft (`ok = false`) auf Einzellesen der
/// benötigten Doku-Adressen zurückfallen, transient (Zeitüberschreitung) → dieser Takt `None`.
pub(crate) async fn read_fc3_block_or_single<S: RegisterSource>(
    src: &S,
    base: &Conf,
    start_doc: u16,
    qty: u16,
    ok: &mut bool,
    doc_by_offset: &[Option<u16>],
    single_is_doc: bool,
) -> Vec<Option<u16>> {
    let mut res = vec![None; usize::from(qty)];
    if *ok {
        match read_conn(src, base, 3, wire(start_doc), qty).await {
            Ok(b) if b.len() >= usize::from(qty) => {
                for (i, r) in res.iter_mut().enumerate() {
                    *r = Some(b[i]);
                }
                return res;
            }
            Ok(_) => return res, // „short block“ ist kein Modbus-Fehler: transient
            Err(e) if is_modbus_exception(&e) => *ok = false,
            Err(_) => return res,
        }
    }
    for (i, doc) in doc_by_offset.iter().enumerate() {
        let Some(doc) = doc else { continue };
        // Master (polling.js) liest `wire(doc)`, der Slave (sungrow-second.js) die schon umgerechnete Adresse.
        let addr = if single_is_doc { wire(*doc) } else { *doc };
        if let Ok(r) = read_conn(src, base, 3, addr, 1).await {
            res[i] = r.first().copied();
        }
    }
    res
}

/// Zuletzt gelesene Geräte-/Grenzwerte des zweiten WR (langsamer Takt).
#[derive(Debug, Clone, Default, PartialEq)]
struct SecondConfig {
    bdc_rated_w: Option<f64>,
    battery_capacity_suggestion_wh: Option<f64>,
    max_charge_w_device: Option<f64>,
    max_discharge_w_device: Option<f64>,
    battery_capacity_limit_wh: Option<f64>,
    max_soc_pct_device: Option<f64>,
    min_soc_pct_device: Option<f64>,
}

/// `createSungrowSecond`: liest den zweiten WR (eigener Client, eigener Takt), schreibt nie.
#[derive(Debug, Default)]
pub struct SungrowSecond {
    online: Option<bool>,
    errors: u32,
    cap_key: Option<String>,
    limits_block_ok: bool,
    soc_block_ok: bool,
    config: Option<SecondConfig>,
    /// Wann zuletzt gelesen (monoton, ms); `None` = beim nächsten erfolgreichen Takt lesen (84694cce).
    config_at: Option<i64>,
    /// M37: Plausibilität des Slave-Ladestands (neues Gerät: Vorgeschichte vergessen).
    soc_guard: SocGuard,
    /// Zuletzt veröffentlichter Zustand (`state.sungrowSecond`).
    pub state: Option<SecondState>,
}

/// S32 (niederwertiges Wort zuerst). Abweichung A-P06-NA-1: `0x7FFFFFFF` ist bei Sungrow „kein Messwert“ (Doku V1.1.9
/// Kap. 1.2, wie das Erstgerät mit `notAvailableRaw`); Node `sungrow-second.js` liest es als 2 147 483 647 W. Wie Node
/// bleibt auch `0xFFFFFFFF` ungültig.
fn s32le(r: &[u16]) -> Option<f64> {
    let u = (u32::from(*r.get(1)?) << 16) | u32::from(*r.first()?);
    (u != 0xffff_ffff && u != 0x7fff_ffff).then_some(f64::from(u as i32))
}

fn u32le(r: &[u16]) -> Option<f64> {
    let u = (u32::from(*r.get(1)?) << 16) | u32::from(*r.first()?);
    (u != 0xffff_ffff).then_some(f64::from(u))
}

impl SungrowSecond {
    pub fn new() -> Self {
        Self { limits_block_ok: true, soc_block_ok: true, ..Default::default() }
    }

    fn publish(&mut self, now: i64, mono: Option<std::time::Instant>, s: SecondState) {
        self.state =
            Some(SecondState { tick_ms: Some(SUNGROW_SECOND_TICK_MS), errors: self.errors, updated_at: now, updated_mono: mono, ..s });
    }

    async fn read_config<S: RegisterSource>(&mut self, src: &S, base: &Conf) -> SecondConfig {
        let mut out = SecondConfig::default();
        if let Ok(r) = read_conn(src, base, 4, wire(5628), 1).await {
            out.bdc_rated_w = r.first().copied().and_then(u16_na).filter(|b| *b != 0).map(|b| f64::from(b) * 100.0);
        }
        if let Ok(r) = read_conn(src, base, 4, wire(5639), 1).await {
            out.battery_capacity_suggestion_wh = r.first().copied().and_then(u16_na).filter(|c| *c != 0).map(|c| f64::from(c) * 10.0);
        }
        let ten10 = |v: Option<u16>| v.and_then(u16_na).filter(|x| *x != 0).map(|x| f64::from(x) * 10.0);
        let soc = |v: Option<u16>| v.and_then(u16_na).map(|x| (f64::from(x) / 10.0).clamp(0.0, 100.0));
        let mut ok = self.limits_block_ok;
        let limits =
            read_fc3_block_or_single(src, base, 33047, 3, &mut ok, &[Some(wire(33047)), Some(wire(33048)), Some(wire(33049))], false).await;
        self.limits_block_ok = ok;
        out.max_charge_w_device = ten10(limits[0]);
        out.max_discharge_w_device = ten10(limits[1]);
        out.battery_capacity_limit_wh = ten10(limits[2]);
        let mut ok = self.soc_block_ok;
        let socs = read_fc3_block_or_single(src, base, 13057, 4, &mut ok, &[None, Some(wire(13058)), Some(wire(13059)), None], false).await;
        self.soc_block_ok = ok;
        out.max_soc_pct_device = soc(socs[1]);
        out.min_soc_pct_device = soc(socs[2]);
        out
    }

    /// Ein Takt (`runTick`). `src` ist der eigene Lese-Griff des zweiten WR. Ohne eigene monotone Uhr misst die Wanduhr
    /// auch die Abstände (Node `pickMonoNow(deps.monoNow, deps.now)` mit eingespielter Uhr).
    pub async fn tick<S: RegisterSource>(&mut self, cfg: &Value, src: &S, now: impl Fn() -> i64) {
        self.tick_with_mono(cfg, src, &now, &now, None::<fn() -> std::time::Instant>).await;
    }

    /// Ein Takt mit monotoner Uhr (`mono_ms` für Abstände, `mark` liefert die monotone Marke für `updated_mono`).
    pub async fn tick_with_mono<S: RegisterSource>(
        &mut self,
        cfg: &Value,
        src: &S,
        now: &impl Fn() -> i64,
        mono_ms: &impl Fn() -> i64,
        mark: Option<impl Fn() -> std::time::Instant>,
    ) {
        let mark = || mark.as_ref().map(|m| m());
        let c = resolve_second_inverter(cfg);
        if !c.enabled {
            self.online = None;
            self.errors = 0;
            self.publish(now(), mark(), SecondState { reason: Some("not_configured".into()), ..Default::default() });
            return;
        }
        let key = format!("{}:{}:{}", c.host, dvhub_config::js::number_to_string(c.port), dvhub_config::js::number_to_string(c.unit_id));
        if self.cap_key.as_deref() != Some(key.as_str()) {
            self.cap_key = Some(key);
            self.limits_block_ok = true;
            self.soc_block_ok = true;
            self.config = None;
            self.config_at = None;
            self.soc_guard.reset(None);
        }
        let mut base = Conf::new();
        base.insert("host".into(), Value::String(c.host.clone()));
        base.insert("port".into(), dvhub_config::js::num(c.port));
        base.insert("unitId".into(), dvhub_config::js::num(c.unit_id));
        base.insert("timeoutMs".into(), dvhub_config::js::num(c.timeout_ms));
        let mut out = (None, None, None, None); // Akku, PV, SoC, Zustand
        let read: Result<(), String> = async {
            let bat = read_conn(src, &base, 4, wire(5214), 2).await?;
            out.0 = s32le(&bat).map(|v| if v == 0.0 { 0.0 } else { -v });
            let pv = read_conn(src, &base, 4, wire(5017), 2).await?;
            out.1 = u32le(&pv);
            let st = read_conn(src, &base, 4, wire(13000), 46).await?;
            if st.len() < 46 {
                return Err("short state block".into());
            }
            out.3 = u16_na(st[0]);
            out.2 = u16_na(st[23]).map(|v| f64::from(v) / 10.0);
            Ok(())
        }
        .await;
        let read_ok = read.is_ok();
        if read_ok {
            self.errors = 0;
        } else {
            self.errors += 1;
        }
        if read_ok && (self.config.is_none() || self.config_at.is_none_or(|at| mono_ms() - at >= SUNGROW_SECOND_CONFIG_EVERY_MS)) {
            let cfg_vals = self.read_config(src, &base).await;
            self.config = Some(cfg_vals);
            self.config_at = Some(mono_ms());
        }
        if self.errors >= OFFLINE_AFTER_ERRORS {
            self.online = Some(false);
            self.config_at = None;
        }
        if read_ok {
            self.online = Some(true);
        }
        let ok = self.online == Some(true);
        let cc = if ok { self.config.clone().unwrap_or_default() } else { SecondConfig::default() };
        let soc = if ok && read_ok {
            self.soc_guard.check("slave", out.2, mono_ms() as f64)
        } else {
            SocCheck { soc_pct: None, uncertain: false, reason: None, raw: None }
        };
        let state = SecondState {
            enabled: true,
            online: Some(ok),
            host: Some(c.host.clone()),
            aggregate: c.aggregate_telemetry,
            battery_power_w: if ok { out.0 } else { None },
            pv_power_w: if ok { out.1 } else { None },
            soc_pct: if ok { soc.soc_pct } else { None },
            soc_uncertain: Some(ok && soc.uncertain),
            soc_uncertain_reason: Some(if ok && soc.uncertain { soc.reason.map(String::from) } else { None }),
            soc_raw_pct: Some(if ok { soc.raw } else { None }),
            bdc_rated_w: cc.bdc_rated_w,
            battery_capacity_suggestion_wh: cc.battery_capacity_suggestion_wh,
            max_charge_w_device: cc.max_charge_w_device,
            max_discharge_w_device: cc.max_discharge_w_device,
            battery_capacity_limit_wh: cc.battery_capacity_limit_wh,
            max_soc_pct_device: cc.max_soc_pct_device,
            min_soc_pct_device: cc.min_soc_pct_device,
            running_state: if ok { out.3 } else { None },
            running_state_text: if ok { running_state_text(out.3) } else { None },
            emergency_charge: ok && is_sungrow_emergency_charge(out.3),
            reason: if ok || read_ok { None } else { Some("read_failed".into()) },
            ..Default::default()
        };
        self.publish(now(), mark(), state);
    }
}

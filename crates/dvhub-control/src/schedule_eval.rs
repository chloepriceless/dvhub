//! Reine Teile der Ausführung (`schedule-eval.js`) – erster Schritt der Zerlegung (P5b, Plan in
//! `.planning/pakete/P5B-CONTROL.md`).
//!
//! Port der reinen Exporte von Node `schedule-eval.js` @ `feat/vcl-tor` 8c0f34ea: [`export_buffer_floor_w`]
//! (`exportBufferFloorW`), [`resolve_control_write_verify`] (`resolveControlWriteVerify`),
//! [`is_mandatory_control_source`] (`isMandatoryControlSource`), [`control_target_action`] (`controlTargetAction`),
//! [`is_eos_grid_hold_rule`] (`isEosGridHoldRule`) und die modulinterne Entlade-Boden-Einordnung
//! [`discharge_floor_hold`] (`dischargeFloorHold`). Aus dem Auswerter (`createScheduleEvaluator`) die ersten reinen
//! Teile mit Zustand und Uhr als Eingabe: [`grid_share_live_cap_w`] + [`grid_share_cap_stage`] (Netzstrom-Stufe der
//! Gate-Kette), [`live_net_load_hold_w`], [`rule_slot_open`]. Der Rest liest Modbus, Uhr und Dateien mitten in der
//! Auswertung (Zerlegungsplan im Stand-Dokument).

use dvhub_config::js::to_number;
use dvhub_types::js::math_round;
use serde_json::Value;

/// Pflicht-Quellen (T-0099): Schutz-/Rechtswerte, die Einspeise-Puffer, EEG-Tor und Netzstrom-Deckel unangetastet
/// lassen. **Im Not-Halt schreiben auch sie nicht** (Christin 10.11.2026, „als ob die Kiste aus ist“; Tabelle in
/// [`crate::not_halt`]).
pub const MANDATORY_CONTROL_SOURCES: [&str; 3] = ["negative_price_protection", "manual_override_soc_floor", "emergency_stop"];

/// Quellen einer Schutz-Begrenzung (VCL-Vertrag v6 A.5): Pflicht-Quellen, §14a-Bezugsgrenze, Akku-Hilfe des
/// Netzanschlusses.
pub const CONTROL_PROTECTIVE_SOURCES: [&str; 5] =
    ["negative_price_protection", "manual_override_soc_floor", "emergency_stop", "paragraph14a_limit", "grid_connection_assist"];

/// Rücknahmen einer eigenen Vorgabe auf den Wert davor.
pub const CONTROL_RESTORE_SOURCES: [&str; 4] =
    ["peak_shaving_restore", "grid_connection_restore", "multi_gx_handoff_stop", "multi_gx_handoff_restore"];

const VERIFY_DEFAULT_DELAY_MS: f64 = 4000.0;
const VERIFY_DEFAULT_MIN_INTERVAL_MS: f64 = 30_000.0;

/// Einspeise-Puffer: `schedule.defaultGridSetpointW` wirkt überall als Untergrenze. `None` = kein Puffer (Wert
/// fehlt, ist 0, positiv oder keine Zahl). Node `exportBufferFloorW`.
pub fn export_buffer_floor_w(cfg: &Value) -> Option<f64> {
    let v = to_number(cfg.get("schedule").and_then(|s| s.get("defaultGridSetpointW")));
    (v.is_finite() && v < 0.0).then(|| math_round(v))
}

/// Schreib-Verifikation (T-VERIFY), seit 1.0.10 in jedem Kanal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlWriteVerify {
    pub enabled: bool,
    pub delay_ms: f64,
    pub min_interval_ms: f64,
    pub tolerance_abs: f64,
}

/// `schedule.controlWriteVerify` mit Vorgaben 4 s / 30 s / Toleranz 0. Node `resolveControlWriteVerify`.
pub fn resolve_control_write_verify(cfg: &Value) -> ControlWriteVerify {
    let vc = cfg.get("schedule").and_then(|s| s.get("controlWriteVerify")).filter(|v| dvhub_config::js::truthy(Some(v)));
    let n = |k: &str| to_number(vc.and_then(|v| v.get(k)));
    let (delay, min_interval) = (n("delayMs"), n("minIntervalMs"));
    ControlWriteVerify {
        enabled: vc.and_then(|v| v.get("enabled")) == Some(&Value::Bool(true)),
        delay_ms: if delay > 0.0 { delay } else { VERIFY_DEFAULT_DELAY_MS },
        min_interval_ms: if min_interval > 0.0 { min_interval } else { VERIFY_DEFAULT_MIN_INTERVAL_MS },
        tolerance_abs: crate::js::or_zero(n("toleranceAbs")),
    }
}

/// Ist die Quelle (als `String(source)`) eine Pflicht-Quelle? Node `isMandatoryControlSource`.
pub fn is_mandatory_control_source(source: &str) -> bool {
    MANDATORY_CONTROL_SOURCES.contains(&source)
}

/// Aktionsklasse eines Chokepoint-Writes (VCL-Vertrag v6 A.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAction {
    /// die eine Rücknahme im Not-Halt
    HaltNeutralize,
    ProtectiveLimit,
    AutoRestore,
    Keepalive,
    Command,
}

/// Art des Writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind {
    Neutralize,
    Write,
    Keepalive,
    Restore,
}

impl ControlAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HaltNeutralize => "haltNeutralize",
            Self::ProtectiveLimit => "protectiveLimit",
            Self::AutoRestore => "autoRestore",
            Self::Keepalive => "keepalive",
            Self::Command => "command",
        }
    }
}

impl ControlKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Neutralize => "neutralize",
            Self::Write => "write",
            Self::Keepalive => "keepalive",
            Self::Restore => "restore",
        }
    }
}

/// Aktionsklasse und Art eines Writes der Quelle `source` (als `String(source)`). Im Not-Halt (`paused`) ist nur die
/// eine Rücknahme (`one_shot`) `haltNeutralize`. Node `controlTargetAction`.
pub fn control_target_action(source: &str, paused: bool, one_shot: bool, keepalive: bool) -> (ControlAction, ControlKind) {
    let kind = |k| if keepalive { ControlKind::Keepalive } else { k };
    if paused && one_shot {
        (ControlAction::HaltNeutralize, ControlKind::Neutralize)
    } else if CONTROL_PROTECTIVE_SOURCES.contains(&source) {
        (ControlAction::ProtectiveLimit, kind(ControlKind::Write))
    } else if CONTROL_RESTORE_SOURCES.contains(&source) {
        (ControlAction::AutoRestore, kind(ControlKind::Restore))
    } else if keepalive {
        (ControlAction::Keepalive, ControlKind::Keepalive)
    } else {
        (ControlAction::Command, ControlKind::Write)
    }
}

/// EOS „Akku halten“ (closedLoopHold): positiver Sollwert ohne Netzladen – vom Netzlade-Verbot ausgenommen.
/// Node `isEosGridHoldRule`.
pub fn is_eos_grid_hold_rule(rule: &Value) -> bool {
    rule.get("source").and_then(Value::as_str) == Some("forecast_optimizer")
        && rule.get("optimizer").and_then(Value::as_str) == Some("eos")
        && rule.get("closedLoopHold") == Some(&Value::Bool(true))
}

/// Entlade-Boden (T-0075): sicherer Haltewert (0), wenn `value` für `target` den Akku entladen würde, sonst `None`.
/// `gridSetpointW`/`chargeCurrentA`: negativ entlädt; `maxDischargeW`: jeder Wert ≠ 0 gibt Entladung frei.
/// Node `dischargeFloorHold` (modulintern, ohne Vektor – Hand-Tests).
pub fn discharge_floor_hold(target: &str, value: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    match target {
        "gridSetpointW" | "chargeCurrentA" => (value < 0.0).then_some(0.0),
        "maxDischargeW" => (value != 0.0).then_some(0.0),
        _ => None,
    }
}

/// `victronFieldStale(state, field, maxAgeMs, nowMs)` (`server-utils.js`): Abfrage-Stempel älter als die Frist; fehlender
/// Stempel = nie gelesen → nicht alt; ungültige Frist → nie alt.
pub fn victron_field_stale(victron: &Value, field: &str, max_age_ms: f64, now_ms: f64) -> bool {
    let at = match victron.get("fieldUpdatedAt").and_then(|s| s.get(field)) {
        None | Some(Value::Null) => 0.0,
        Some(x) => to_number(Some(x)),
    };
    at > 0.0 && max_age_ms.is_finite() && now_ms - at > max_age_ms
}

/// `Number(cfg.victron?.telemetryMaxAgeMs ?? 90000)`
fn telemetry_max_age_ms(cfg: &Value) -> f64 {
    match cfg.get("victron").and_then(|v| v.get("telemetryMaxAgeMs")) {
        None | Some(Value::Null) => 90_000.0,
        Some(x) => to_number(Some(x)),
    }
}

/// `x != null && Number.isFinite(Number(x))`
fn fin(x: Option<&Value>) -> Option<f64> {
    match x {
        None | Some(Value::Null) => None,
        Some(v) => Some(to_number(Some(v))).filter(|n| n.is_finite()),
    }
}

/// Felder, aus denen polling.js die PV rechnet (pvTotalW wird nie gestempelt – geprüft werden die gelesenen).
const GRID_SHARE_PV_FIELDS: [&str; 9] =
    ["pvTotalW", "pvPowerW", "pvAcW", "acPvL1W", "acPvL2W", "acPvL3W", "acPv2L1W", "acPv2L2W", "acPv2L3W"];

/// Über MQTT empfangener Wert älter als die Frist (die Abfrage selbst kann frisch sein).
fn source_stale(victron: &Value, field: &str, now_ms: f64) -> bool {
    let at = to_number(victron.get("fieldSourceAt").and_then(|s| s.get(field)));
    at > 0.0 && now_ms - at > crate::grid_share::FIELD_MAX_AGE_MS
}

/// Höchste Einspeisung bei gesperrtem Akku (Netzstrom-Zähler): Live-PV-Überschuss, mindestens der Standard-Puffer.
/// Alte Werte (Abfrage-Stempel über der Frist **oder** MQTT-Empfang über 90 s), Einfrier-Wächter, -Verdacht und
/// Kreuzprobe → PV bzw. Last unbekannt → nur der Puffer. `victron` = `state.victron`; `now_ms` = Schnappschuss der Uhr
/// (Node liest `Date.now()` hier selbst). Node `gridShareLiveCapW` (in `createScheduleEvaluator`).
pub fn grid_share_live_cap_w(cfg: &Value, victron: &Value, now_ms: f64) -> f64 {
    use crate::grid_share::{EXPORT_MARGIN_W, export_cap_w};
    let max_age = telemetry_max_age_ms(cfg);
    let v = |k: &str| victron.get(k);
    let stale = |f: &str| victron_field_stale(victron, f, max_age, now_ms) || source_stale(victron, f, now_ms);
    let active = |k: &str| v(k).and_then(|x| x.get("active")) == Some(&Value::Bool(true));
    let untrusted = active("freeze") || active("freezeSuspect") || active("sourceMismatch");
    let total_raw = match v("pvTotalW") {
        None | Some(Value::Null) => v("pvPowerW"),
        x => x,
    };
    let pv_fresh = GRID_SHARE_PV_FIELDS.iter().all(|f| !stale(f));
    let total = fin(total_raw).filter(|_| !untrusted && pv_fresh).map(|t| crate::js::max(0.0, t));
    let dc = fin(v("pvPowerW")).map_or(0.0, |x| crate::js::max(0.0, x));
    let load = fin(v("selfConsumptionW")).filter(|_| !untrusted && !stale("selfConsumptionW"));
    export_cap_w(
        total.map(|t| crate::js::max(0.0, t - dc)),
        total.map(|t| crate::js::min(dc, t)),
        load,
        export_buffer_floor_w(cfg).unwrap_or(0.0),
        EXPORT_MARGIN_W,
    )
}

/// Ergebnis der Netzstrom-Stufe in `applyControlTargetCore`.
#[derive(Debug, Clone, PartialEq)]
pub struct GridShareCap {
    /// zu schreibender Wert (unverändert oder gedeckelt)
    pub value: f64,
    /// Merker „schon gemeldet“ (`state.ctrl._gridShareCapKey`) nach dem Schritt
    pub cap_key: Option<String>,
    /// `grid_share_export_capped` `{requested, cappedTo, source}` – einmal je Quelle
    pub log: Option<(f64, f64)>,
}

/// Netzstrom-Stufe der Gate-Kette (`applyControlTargetCore`, „Netzstrom im Akku“): bei gesperrtem Akku wird jeder
/// **diskretionäre negative** `gridSetpointW` auf den Live-PV-Überschuss (`cap_w`, siehe [`grid_share_live_cap_w`])
/// gedeckelt. Netzladen (positiv), „Halten“ und die Pflicht-Quellen bleiben unberührt (Christin 20.11.2026: Netzladen
/// und Halten nie aussetzen). `cap_w` wird nur gefragt, wenn ein negativer Wert ansteht (wie Node).
pub fn grid_share_cap_stage(
    target: &str,
    value: f64,
    source: &str,
    locked: bool,
    cap_key: Option<&str>,
    cap_w: impl FnOnce() -> f64,
) -> GridShareCap {
    let mut out = GridShareCap { value, cap_key: cap_key.map(str::to_owned), log: None };
    if target != "gridSetpointW" || is_mandatory_control_source(source) || !locked {
        return out;
    }
    if value.is_finite() && value < 0.0 {
        let cap = cap_w();
        if value < -cap {
            out.value = if cap > 0.0 { -cap } else { 0.0 };
            if cap_key != Some(source) {
                out.cap_key = Some(source.to_owned());
                out.log = Some((value, out.value));
            }
        } else if cap_key == Some(source) {
            out.cap_key = None;
        }
    }
    out
}

/// Live-Netto-Last (Last − PV) und der Bezug, der nur die Hauslast deckt (nie den Akku) – Grundlage für „EOS Akku
/// halten“ und das Netzlade-Tor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NetLoadHold {
    pub known: bool,
    pub load_w: Option<f64>,
    pub pv_w: Option<f64>,
    pub net_load_w: f64,
    pub hold_w: f64,
}

/// Node `liveNetLoadHoldW(cfg, marginW)` (in `createScheduleEvaluator`). `known = false`, wenn die Last fehlt bzw. alt
/// ist oder bei nennenswertem Netzbezug 0 ist (Umschalten des Master-Akkus). Ist nur die PV alt, zählt sie 0 W. `margin_w` wie
/// `Number(marginW) || 0`; `now_ms` = Schnappschuss (Node liest die Uhr je Feldprüfung).
pub fn live_net_load_hold_w(cfg: &Value, victron: &Value, meter: &Value, margin_w: f64, now_ms: f64) -> NetLoadHold {
    let max_age = telemetry_max_age_ms(cfg);
    let load_raw = victron.get("selfConsumptionW");
    let pv_raw = match victron.get("pvTotalW") {
        None | Some(Value::Null) => victron.get("pvPowerW"),
        x => x,
    };
    let gi = victron.get("gridImportW");
    let grid_import = crate::js::max(0.0, if dvhub_config::js::truthy(gi) { to_number(gi) } else { 0.0 });
    let load_n = load_raw.map_or(f64::NAN, |x| to_number(Some(x)));
    let implausible_zero = load_n <= 0.0 && grid_import > 100.0;
    let stale = |f: &str| victron_field_stale(victron, f, max_age, now_ms) || source_stale(victron, f, now_ms);
    let known = fin(load_raw).is_some() && !implausible_zero && !stale("selfConsumptionW");
    // `pvTotalW` trägt nie einen Stempel: Geprüft werden die gelesenen Felder, auch auf ihren Empfang über MQTT. Ein alter PV-Wert zählt
    // 0 W (nur er, die frischen Teile rechnen weiter), das Netz deckt dann den Rest. Sonst versorgte der Akku beim „Halten“ das Haus.
    let pv_stale = GRID_SHARE_PV_FIELDS.iter().any(|f| stale(f));
    let total = crate::js::or_zero(pv_raw.map_or(f64::NAN, |x| to_number(Some(x))));
    let pv_n = if pv_stale { fresh_pv_w(victron, total, &stale) } else { total };
    // Aus PV + Netz − Akku gerechnete Last: In „Last − PV“ kürzt sich die PV heraus. Ist Last oder PV alt, reichen Zähler und Akku.
    let balance = (!known || pv_stale).then(|| balance_net_load_w(cfg, victron, meter, max_age, now_ms)).flatten();
    let known = known || balance.is_some();
    let net_load_w = match balance {
        Some(w) => w,
        None if known => crate::js::max(0.0, load_n) - crate::js::max(0.0, pv_n),
        None => 0.0,
    };
    let from_load = balance.is_none() && known;
    let m = crate::js::max(0.0, crate::js::or_zero(margin_w));
    NetLoadHold {
        known,
        load_w: from_load.then(|| math_round(load_n)),
        pv_w: from_load.then(|| math_round(pv_n)),
        net_load_w,
        hold_w: if known { crate::js::max(0.0, math_round(net_load_w - m)) } else { 0.0 },
    }
}

/// PV ohne die veralteten Teile. `pvTotalW` = `pvPowerW` (DC) + `pvAcW` (Summe der `acPv…`); ist die Summe selbst alt, zählt nichts.
fn fresh_pv_w(victron: &Value, total: f64, stale: &dyn Fn(&str) -> bool) -> f64 {
    let value = |f: &str| crate::js::max(0.0, fin(victron.get(f)).unwrap_or(0.0));
    let [sum, dc, ac, parts @ ..] = GRID_SHARE_PV_FIELDS;
    // Ohne `pvTotalW` ist die PV allein der DC-Wert.
    if stale(sum) || (victron.get(sum).is_none_or(Value::is_null) && stale(dc)) {
        return 0.0;
    }
    let old_dc = if stale(dc) { value(dc) } else { 0.0 };
    let old_ac = if stale(ac) { value(ac) } else { parts.iter().filter(|f| stale(f)).map(|f| value(f)).sum() };
    crate::js::max(0.0, total - old_dc - old_ac)
}

/// Netto-Last einer gerechneten Hauslast: Netzbezug − Einspeisung − Akkuleistung (+ = Laden, in allen Profilen so gelesen, dieselben
/// Werte wie in der Energiebilanz). `None`, wenn die Last gemessen wird oder Zähler bzw. Akku nicht frisch sind.
fn balance_net_load_w(cfg: &Value, victron: &Value, meter: &Value, max_age: f64, now_ms: f64) -> Option<f64> {
    let derived = victron.get("selfConsumptionDerived") == Some(&Value::Bool(true))
        || cfg.pointer("/points/selfConsumptionW/derive").and_then(Value::as_str) == Some("energy_balance");
    let stale = |f: &str| victron_field_stale(victron, f, max_age, now_ms) || source_stale(victron, f, now_ms);
    let at = |k: &str| to_number(meter.get(k));
    let meter_fresh = meter.get("ok") == Some(&Value::Bool(true))
        && now_ms - at("updatedAt") <= max_age
        && !(at("sourceAt") > 0.0 && now_ms - at("sourceAt") > crate::grid_share::FIELD_MAX_AGE_MS);
    let read_error = victron.get("errors").and_then(|e| e.get("batteryPowerW")).is_some();
    if !derived || !meter_fresh || read_error || stale("batteryPowerW") {
        return None;
    }
    let net = fin(victron.get("gridImportW"))? - fin(victron.get("gridExportW"))? - fin(victron.get("batteryPowerW"))?;
    Some(crate::js::max(0.0, net))
}

/// Slot-Länge der Börsenautomatik und des Optimierers.
pub const SLOT_DURATION_MS: f64 = 15.0 * 60.0 * 1000.0;

/// Regel der kleinen Börsenautomatik? (`market-automation-builder.js` `isSmallMarketAutomationRule`)
pub fn is_small_market_automation_rule(rule: &Value) -> bool {
    rule.is_object()
        && (rule.get("source").and_then(Value::as_str) == Some("small_market_automation")
            || rule.get("id").and_then(Value::as_str).is_some_and(|id| id.starts_with("sma-")))
}

/// Börsenautomatik- und Optimierer-Regeln tragen absolute Slot-Zeitstempel: außerhalb `[slotTs, slotEndTs)` ist die
/// Regel zu (eine Regel für „morgen 03:00“ feuert nicht heute um 03:00). Node `ruleSlotOpen(r, now)`.
pub fn rule_slot_open(rule: &Value, now_ms: f64) -> bool {
    let slotted = is_small_market_automation_rule(rule) || rule.get("source").and_then(Value::as_str) == Some("forecast_optimizer");
    match rule.get("slotTs") {
        Some(ts) if slotted && !ts.is_null() => {
            let slot_ts = to_number(Some(ts));
            let end = crate::js::or_zero(to_number(rule.get("slotEndTs")));
            let slot_end = if end != 0.0 { end } else { slot_ts + SLOT_DURATION_MS };
            !(slot_ts.is_finite() && (now_ms < slot_ts || now_ms >= slot_end))
        }
        _ => true,
    }
}

/// Merker „hat gegriffen“ (Zeitpunkt in ms, ältere Stände `true`) und das Ende des Fensters, in dem er gesetzt wurde.
pub const RAN: &str = "_wasActive";
pub const RAN_UNTIL: &str = "_wasActiveUntil";
/// Vor 2020 geht die Uhr offensichtlich falsch (keine Echtzeituhr): Dann wird nichts gemerkt.
pub const CLOCK_VALID_FROM_MS: f64 = 1_577_836_800_000.0;
/// Zeitumstellung und Spiel der Uhr: Liegt ein gemerktes Ende weiter voraus als die Fensterlänge und dies, ging die Uhr beim Merken falsch.
const RUN_SLACK_MIN: u32 = 65;

/// Ende des Fensters, das zu `from_ms` läuft: die erste volle Minute danach, die nach Ortszeit nicht mehr im Fenster liegt. So gilt in
/// den Umstellungsnächten dieselbe Uhr wie beim Greifen.
pub fn window_end_ms(rule: &Value, from_ms: f64) -> Option<f64> {
    use crate::schedule_runtime::parse_hhmm;
    let (start, end) = (parse_hhmm(rule.get("start"))?, parse_hhmm(rule.get("end"))?);
    if start == end {
        return None;
    }
    let inside = |ms: f64| {
        let local = ms + dvhub_types::tz::berlin_offset_ms(ms as i64) as f64;
        let min = (local.rem_euclid(86_400_000.0) / 60_000.0) as u32;
        if start < end { min >= start && min < end } else { min >= start || min < end }
    };
    let first = (from_ms / 60_000.0).floor() + 1.0;
    (0..26 * 60).map(|i| (first + f64::from(i)) * 60_000.0).find(|&t| !inside(t))
}

/// Ist der Lauf vorbei, in dem die Regel gegriffen hat? `None`: kein brauchbarer Zeitpunkt gemerkt (nie gelaufen, Ablage ohne
/// Zeitpunkt, Uhr falsch) oder eine Regel mit Slot-Zeitstempeln, die ihr Slot regelt.
pub fn run_over(rule: &Value, now_ms: f64) -> Option<bool> {
    if rule.get("slotTs").is_some_and(|x| !x.is_null()) {
        return None;
    }
    // Nur der Zeitpunkt des Greifens gemerkt (früherer Stand): Das Ende folgt daraus.
    let until = rule.get(RAN_UNTIL).and_then(Value::as_f64).or_else(|| {
        let at = rule.get(RAN).and_then(Value::as_f64).filter(|at| *at >= CLOCK_VALID_FROM_MS)?;
        window_end_ms(rule, at)
    })?;
    let len = match (crate::schedule_runtime::parse_hhmm(rule.get("start")), crate::schedule_runtime::parse_hhmm(rule.get("end"))) {
        (Some(s), Some(e)) => (e + 24 * 60 - s) % (24 * 60),
        _ => 24 * 60,
    };
    (until - now_ms <= f64::from(len + RUN_SLACK_MIN) * 60_000.0).then_some(now_ms >= until)
}

/// Gilt die Regel jetzt? Uhrzeit-Fenster und, bei Regeln mit Slot-Zeitstempeln, der Slot. Ein Slot von einer Stunde über das Ende der
/// Sommerzeit beginnt und endet zur gleichen Uhrzeit (02:00 bis 02:00); dort zählen nur die Zeitstempel.
pub fn rule_window_open(rule: &Value, now_min: u32, now_ms: f64) -> bool {
    use crate::schedule_runtime::{parse_hhmm, schedule_match};
    let slotted = |k: &str| fin(rule.get(k)).is_some_and(|x| x > 0.0);
    let same = parse_hhmm(rule.get("start")).is_some_and(|s| Some(s) == parse_hhmm(rule.get("end")));
    let by_slot = same && rule.get("enabled") != Some(&Value::Bool(false)) && slotted("slotTs") && slotted("slotEndTs");
    (by_slot || schedule_match(rule, now_min)) && rule_slot_open(rule, now_ms) && run_over(rule, now_ms) != Some(true)
}

/// Merker des PV-Sperr-Pfads je Not-Halt (`state.ctrl._notHaltDv`): an `pausedAt` erkannt, bei neuem Not-Halt frisch.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NotHaltDvState {
    /// `pausedAt` des Not-Halts, zu dem der Merker gehört
    pub at: f64,
    /// die eine Freigabe einer eigenen Sperre ist verbraucht
    pub release_tried: bool,
    /// im Not-Halt hat eine weiterlaufende Pflicht-Abregelung gesperrt – ihr Ende gibt die PV wieder frei
    pub mandatory_block: bool,
    pub blocked_logged: bool,
}

impl NotHaltDvState {
    /// Node `notHaltDvState()`: zum aktuellen `pausedAt` (`Number(x) || 0`) gehörig oder frisch.
    pub fn current(prev: Option<&Self>, paused_at: f64) -> Self {
        let at = crate::js::or_zero(paused_at);
        match prev {
            Some(p) if p.at == at => *p,
            _ => NotHaltDvState { at, ..Default::default() },
        }
    }
}

/// Was `state.ctrl` über die PV-Sperre weiß (Schnappschuss für [`not_halt_dv_decision`] und
/// [`feed_in_mandatory_block_reason`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DvCtrl {
    /// `state.ctrl.forcedOff` (Wahrheitswert): Direktvermarkter regelt ab
    pub forced_off: bool,
    /// `state.ctrl.eebusProductionBlock === true`: §14a-Produktionssperre
    pub eebus_production_block: bool,
    /// `state.ctrl.negativePriceActive === true`: §51 negativer Preis
    pub negative_price_active: bool,
    /// `state.ctrl._lastDvFeedIn`: zuletzt geschriebener Zustand; `None` = unbekannt (nach Neustart)
    pub last_dv_feed_in: Option<bool>,
    /// `state.ctrl._dvPartialBlock === true`: eine Sperr-Folge ist teilweise gescheitert
    pub dv_partial_block: bool,
    /// Schlüssel von `state.ctrl._dvSeqSaved` (Sicherungen einer Sperr-Sequenz)
    pub dv_seq_saved: Vec<String>,
}

impl DvCtrl {
    /// Steht eine Sperre, die DVhub selbst geschrieben hat? Nach einem Neustart beweist das nur die Sicherung einer
    /// Sperr-Sequenz (außer der Einspeisegrenze 2706). Node `dvOwnBlockStanding()`.
    pub fn own_block_standing(&self) -> bool {
        if self.last_dv_feed_in == Some(false) || self.dv_partial_block {
            return true;
        }
        if self.last_dv_feed_in.is_some() {
            return false;
        }
        self.dv_seq_saved.iter().any(|k| k != "dvFeedInLimitW")
    }

    /// Ist der Einspeise-Zustand unverändert (Write überspringen)? Nicht bei Freigabe nach einer Teil-Sperre.
    /// Node `dvFeedInUnchanged(feedIn)`.
    pub fn feed_in_unchanged(&self, feed_in: bool) -> bool {
        self.last_dv_feed_in == Some(feed_in) && !(feed_in && self.dv_partial_block)
    }
}

/// Aktive Pflicht-Sperre der Einspeisung (DV-Abregelung, §14a-Produktionssperre, §51) – eine Handvorgabe darf sie
/// nicht aufheben. Node `feedInMandatoryBlockReason()`.
pub fn feed_in_mandatory_block_reason(c: &DvCtrl) -> Option<&'static str> {
    if c.forced_off {
        Some("dv_forced_off")
    } else if c.eebus_production_block {
        Some("paragraph14a_production_block")
    } else if c.negative_price_active {
        Some("negative_price_protection")
    } else {
        None
    }
}

/// Entscheidung des PV-Sperr-Pfads im Not-Halt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotHaltDvDecision {
    pub write: bool,
    /// `Some(true)` = freigeben, `Some(false)` = sperren, `None` = nichts schreiben
    pub feed_in: Option<bool>,
    pub source: &'static str,
}

/// Not-Halt im PV-Sperr-Pfad (Christin 10.11.2026, „als ob die Kiste aus ist“): eine Pflicht-Abregelung, deren Klasse
/// im Not-Halt weiterläuft (`policy`; ab Werk keine), sperrt weiter; sonst wird eine **von DVhub gesetzte** Sperre genau
/// **einmal** freigegeben – scheitert das, kein zweiter Versuch; ohne eigene Sperre nichts. `nh` ist der Merker zum
/// aktuellen Not-Halt (siehe [`NotHaltDvState::current`]) und wird fortgeschrieben. Node `notHaltDvDecision`.
pub fn not_halt_dv_decision(
    c: &DvCtrl,
    price_negative: bool,
    nh: &mut NotHaltDvState,
    policy: &crate::not_halt::NotHaltPolicy,
) -> NotHaltDvDecision {
    let reasons = [
        c.forced_off.then_some("dv_forced_off"),
        c.eebus_production_block.then_some("paragraph14a_production_block"),
        price_negative.then_some("negative_price_protection"),
    ];
    if let Some(r) = reasons.into_iter().flatten().find(|r| crate::not_halt::allows_dv_reason(r, policy)) {
        return NotHaltDvDecision { write: true, feed_in: Some(false), source: r };
    }
    if !c.own_block_standing() {
        return NotHaltDvDecision { write: false, feed_in: None, source: "emergency_stop_idle" };
    }
    if nh.mandatory_block {
        return NotHaltDvDecision { write: true, feed_in: Some(true), source: "emergency_stop_release" };
    }
    if nh.release_tried {
        return NotHaltDvDecision { write: false, feed_in: None, source: "emergency_stop_release_used" };
    }
    nh.release_tried = true;
    NotHaltDvDecision { write: true, feed_in: Some(true), source: "emergency_stop_release" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Ohne Vektor (keine direkten Testaufrufe in Node): controlTargetAction, isEosGridHoldRule, dischargeFloorHold.
    #[test]
    fn aktionsklassen_wie_a5() {
        use ControlAction as A;
        use ControlKind as K;
        assert_eq!(control_target_action("rule:1", true, true, false), (A::HaltNeutralize, K::Neutralize), "Not-Halt-Rücknahme");
        assert_eq!(control_target_action("negative_price_protection", true, false, true), (A::ProtectiveLimit, K::Keepalive));
        assert_eq!(control_target_action("paragraph14a_limit", false, false, false), (A::ProtectiveLimit, K::Write));
        assert_eq!(control_target_action("grid_connection_restore", false, false, false), (A::AutoRestore, K::Restore));
        assert_eq!(control_target_action("peak_shaving_restore", false, true, true), (A::AutoRestore, K::Keepalive));
        assert_eq!(control_target_action("eos_optimization", false, false, true), (A::Keepalive, K::Keepalive));
        assert_eq!(control_target_action("eos_optimization", false, true, false), (A::Command, K::Write), "one_shot zählt nur im Not-Halt");
        assert_eq!(control_target_action("undefined", false, false, false), (A::Command, K::Write));
    }

    #[test]
    fn eos_halten_nur_mit_allen_drei_merkmalen() {
        let r = json!({ "source": "forecast_optimizer", "optimizer": "eos", "closedLoopHold": true });
        assert!(is_eos_grid_hold_rule(&r));
        for (k, v) in [("source", json!("eos")), ("optimizer", json!("emhass")), ("closedLoopHold", json!(1))] {
            let mut x = r.clone();
            x[k] = v;
            assert!(!is_eos_grid_hold_rule(&x), "{k}");
        }
        assert!(!is_eos_grid_hold_rule(&Value::Null));
    }

    const NOW: f64 = 1_795_000_000_000.0;

    // „Akku halten“: Steht nur der PV-Wert, zählt die PV 0 W.
    #[test]
    fn halten_erkennt_einen_stehen_gebliebenen_pv_wert() {
        let cfg = json!({});
        let frisch = json!({"pvTotalW": 4000, "pvAcW": 4000, "selfConsumptionW": 1500,
            "fieldUpdatedAt": {"pvAcW": NOW, "selfConsumptionW": NOW}});
        assert!(live_net_load_hold_w(&cfg, &frisch, &Value::Null, 300.0, NOW).known);
        let mut abfrage_alt = frisch.clone();
        abfrage_alt["fieldUpdatedAt"]["pvAcW"] = json!(NOW - 600_000.0);
        let r = live_net_load_hold_w(&cfg, &abfrage_alt, &Value::Null, 300.0, NOW);
        assert_eq!((r.known, r.pv_w, r.hold_w), (true, Some(0.0), 1200.0), "Abfrage-Stempel");
        let mut empfang_alt = frisch.clone();
        empfang_alt["fieldSourceAt"] = json!({"pvAcW": NOW - 100_000.0});
        let r = live_net_load_hold_w(&cfg, &empfang_alt, &Value::Null, 300.0, NOW);
        assert_eq!((r.known, r.pv_w, r.hold_w), (true, Some(0.0), 1200.0), "MQTT-Empfang");
    }

    /// Node test/grid-share-lock.test.js `makeCtx`: Puffer −100 W, alle Stempel frisch.
    fn lock_ctx(pv: f64, load: f64) -> (Value, Value) {
        let cfg = json!({ "schedule": { "timezone": "Europe/Berlin", "defaultGridSetpointW": -100 } });
        let victron = json!({
            "soc": 60, "pvTotalW": pv, "pvPowerW": 0, "selfConsumptionW": load,
            "fieldUpdatedAt": { "soc": NOW, "pvTotalW": NOW, "pvPowerW": NOW, "selfConsumptionW": NOW },
        });
        (cfg, victron)
    }

    fn capped(cfg: &Value, victron: &Value, value: f64, source: &str) -> f64 {
        grid_share_cap_stage("gridSetpointW", value, source, true, None, || grid_share_live_cap_w(cfg, victron, NOW)).value
    }

    // test/grid-share-lock.test.js – der Deckel selbst (dort über applyControlTarget geprüft).
    #[test]
    fn netzstrom_deckel_wie_grid_share_lock() {
        let (cfg, v) = lock_ctx(0.0, 800.0);
        assert_eq!(capped(&cfg, &v, -8000.0, "eos_optimization"), -100.0, "ohne PV nur der Puffer");
        let (cfg, v) = lock_ctx(6000.0, 1000.0);
        assert_eq!(capped(&cfg, &v, -9000.0, "rule:sma-1"), -4900.0, "nur der PV-Überschuss");
        assert_eq!(capped(&cfg, &v, -2000.0, "dc_export_mode"), -2000.0, "kleinere Einspeisung bleibt");
        assert_eq!(capped(&cfg, &v, 9000.0, "rule:eos-grid-charge"), 9000.0, "Netzladen läuft unverändert");
        assert_eq!(capped(&cfg, &v, -9000.0, "negative_price_protection"), -9000.0, "Pflicht-Quelle unberührt");
        let free = grid_share_cap_stage("gridSetpointW", -8000.0, "eos_optimization", false, None, || 0.0);
        assert_eq!(free.value, -8000.0, "ohne Sperre wie bisher");

        // veraltete AC-PV-Messung → nur der Puffer
        let mut stale = v.clone();
        stale["fieldUpdatedAt"].as_object_mut().expect("Objekt").remove("pvTotalW");
        stale["fieldUpdatedAt"]["acPvL1W"] = json!(NOW - 600_000.0);
        assert_eq!(capped(&cfg, &stale, -5000.0, "eos_optimization"), -100.0);
        // großer Standard-Puffer wird auf 100 W begrenzt
        let (mut big, v0) = lock_ctx(0.0, 800.0);
        big["schedule"]["defaultGridSetpointW"] = json!(-2000);
        assert_eq!(capped(&big, &v0, -2000.0, "default"), -100.0);
        // MQTT aus dem Cache mit altem Empfang → nur der Puffer, je Feld
        for field in ["pvTotalW", "acPvL1W", "pvPowerW", "selfConsumptionW"] {
            let mut m = v.clone();
            m["acPvL1W"] = json!(6000);
            m["fieldUpdatedAt"]["acPvL1W"] = json!(NOW);
            m["fieldSourceAt"] = json!({ field: NOW - 600_000.0 });
            assert_eq!(capped(&cfg, &m, -5000.0, "eos_optimization"), -100.0, "{field}");
        }
        // frischer MQTT-Empfang (< 90 s) trotz kurzer Abfrage-Frist
        let mut fresh_cfg = cfg.clone();
        fresh_cfg["victron"] = json!({ "telemetryMaxAgeMs": 30_000 });
        let mut m = v.clone();
        m["fieldSourceAt"] = json!({ "pvTotalW": NOW - 60_000.0, "selfConsumptionW": NOW - 60_000.0 });
        assert_eq!(capped(&fresh_cfg, &m, -9000.0, "eos_optimization"), -4900.0);
        // Einfrier-Signale: eingefrorene PV öffnet den Deckel nicht
        for flag in ["freezeSuspect", "freeze", "sourceMismatch"] {
            let mut m = v.clone();
            m[flag] = json!({ "active": true });
            assert_eq!(capped(&cfg, &m, -5000.0, "eos_optimization"), -100.0, "{flag}");
        }
        // „abgeschalteter PV-Punkt“, nur der Deckel-Teil (das Abschalten selbst ist polling.js): 4 kW − 1 kW → −2 900 W
        let (cfg, v4) = lock_ctx(4000.0, 1000.0);
        assert_eq!(capped(&cfg, &v4, -9000.0, "eos_optimization"), -2900.0);
    }

    #[test]
    fn netzstrom_deckel_meldet_einmal_je_quelle() {
        let (cfg, mut v) = lock_ctx(6000.0, 1000.0);
        let mut key: Option<String> = None;
        let mut logs = 0;
        for pv in [6000.0, 5900.0, 5800.0, 5700.0] {
            v["pvTotalW"] = json!(pv);
            let r =
                grid_share_cap_stage("gridSetpointW", -9000.0, "rule:sma-1", true, key.as_deref(), || grid_share_live_cap_w(&cfg, &v, NOW));
            logs += usize::from(r.log.is_some());
            key = r.cap_key;
        }
        assert_eq!(logs, 1, "einmal je Quelle, nicht in jedem Takt");
        // unter dem Deckel: Merker fällt, die nächste Kappung meldet wieder
        let r = grid_share_cap_stage("gridSetpointW", -100.0, "rule:sma-1", true, key.as_deref(), || 4600.0);
        assert_eq!((r.cap_key, r.log), (None, None));
        let mut asked = false;
        let r = grid_share_cap_stage("gridSetpointW", 500.0, "x", true, None, || {
            asked = true;
            0.0
        });
        assert!(!asked && r.value == 500.0, "Deckel nur bei negativem Wert gefragt");
    }

    #[test]
    fn netto_last_fuer_halten() {
        let v = json!({ "selfConsumptionW": 1200.4, "pvTotalW": 300, "fieldUpdatedAt": { "selfConsumptionW": NOW, "pvTotalW": NOW } });
        let r = live_net_load_hold_w(&json!({}), &v, &Value::Null, 100.0, NOW);
        assert_eq!((r.known, r.load_w, r.pv_w, r.hold_w), (true, Some(1200.0), Some(300.0), 800.0));
        // Last 0 bei 500 W Netzbezug ist unplausibel → unbekannt (nicht auf 0 deckeln)
        let z = json!({ "selfConsumptionW": 0, "gridImportW": 500, "pvTotalW": 0 });
        assert!(!live_net_load_hold_w(&json!({}), &z, &Value::Null, 0.0, NOW).known);
        let z = json!({ "selfConsumptionW": 0, "gridImportW": 100, "pvTotalW": 0 });
        assert!(live_net_load_hold_w(&json!({}), &z, &Value::Null, 0.0, NOW).known, "bis 100 W Bezug plausibel");
        // alte Last → unbekannt, Halten-Wert 0
        let old = json!({ "selfConsumptionW": 900, "fieldUpdatedAt": { "selfConsumptionW": NOW - 91_000.0 } });
        let r = live_net_load_hold_w(&json!({}), &old, &Value::Null, 0.0, NOW);
        assert_eq!((r.known, r.hold_w, r.load_w), (false, 0.0, None));
        // PV größer als Last → Halten 0, Netto-Last negativ
        let pv = json!({ "selfConsumptionW": 500, "pvPowerW": 2000 });
        let r = live_net_load_hold_w(&json!({}), &pv, &Value::Null, 0.0, NOW);
        assert_eq!((r.net_load_w, r.hold_w), (-1500.0, 0.0));
    }

    #[test]
    fn slot_offen_nur_im_eigenen_viertel() {
        let t0 = 1_700_000_000_000.0;
        let sma = json!({ "id": "sma-3", "slotTs": t0 });
        assert!(!rule_slot_open(&sma, t0 - 1.0));
        assert!(rule_slot_open(&sma, t0));
        assert!(!rule_slot_open(&sma, t0 + SLOT_DURATION_MS), "Ende gehört nicht mehr dazu");
        let eos = json!({ "source": "forecast_optimizer", "slotTs": t0, "slotEndTs": t0 + 3_600_000.0 });
        assert!(rule_slot_open(&eos, t0 + 1_800_000.0), "eigenes Slot-Ende");
        assert!(rule_slot_open(&json!({ "source": "manual", "slotTs": t0 }), t0 - 1.0), "andere Regeln ohne Slot");
        assert!(rule_slot_open(&json!({ "id": "sma-1", "slotTs": null }), 0.0));
        assert!(rule_slot_open(&json!({ "id": "sma-1", "slotTs": "kaputt" }), 0.0), "ungültiger Zeitstempel sperrt nicht");
    }

    // Christin 10.11.2026 und test/nothalt-als-ob-aus.test.js (PV-Sperr-Pfad): eigene Sperre genau einmal freigeben,
    // fremde/keine Sperre nie anfassen, eine weiterlaufende Pflicht-Klasse sperrt weiter.
    #[test]
    fn not_halt_pv_sperre_einmal_freigeben() {
        use crate::not_halt::{NotHaltClass, NotHaltPolicy};
        let aus = NotHaltPolicy::AS_IF_OFF;
        let own = DvCtrl { last_dv_feed_in: Some(false), ..Default::default() };
        let mut nh = NotHaltDvState::current(None, 1000.0);
        let d = not_halt_dv_decision(&own, true, &mut nh, &aus);
        assert_eq!((d.write, d.feed_in, d.source), (true, Some(true), "emergency_stop_release"), "auch §51 wird aufgehoben");
        let d = not_halt_dv_decision(&own, true, &mut nh, &aus);
        assert_eq!((d.write, d.source), (false, "emergency_stop_release_used"), "kein zweiter Versuch");
        // neuer Not-Halt (anderes pausedAt) → wieder genau einmal
        let mut nh2 = NotHaltDvState::current(Some(&nh), 2000.0);
        assert!(!nh2.release_tried);
        assert!(not_halt_dv_decision(&own, false, &mut nh2, &aus).write);
        assert_eq!(NotHaltDvState::current(Some(&nh2), 2000.0), nh2, "gleicher Not-Halt behält den Merker");
        // keine eigene Sperre (geschrieben war Freigabe, oder unbekannt ohne Sicherung) → still
        for c in [
            DvCtrl { last_dv_feed_in: Some(true), ..Default::default() },
            DvCtrl { dv_seq_saved: vec!["dvFeedInLimitW".into()], ..Default::default() },
        ] {
            let mut nh = NotHaltDvState::current(None, 1.0);
            assert_eq!(not_halt_dv_decision(&c, true, &mut nh, &aus).source, "emergency_stop_idle");
        }
        // nach Neustart beweist die Sicherung einer Sperr-Sequenz die eigene Sperre; Teil-Sperre ebenso
        let saved = DvCtrl { dv_seq_saved: vec!["feedExcessDcPv".into()], ..Default::default() };
        assert!(saved.own_block_standing());
        assert!(DvCtrl { last_dv_feed_in: Some(true), dv_partial_block: true, ..Default::default() }.own_block_standing());
        // Pflicht-Abregelung im Not-Halt bereits gesperrt → ihr Ende gibt frei (auch nach verbrauchtem Versuch)
        let mut nh = NotHaltDvState { at: 5.0, release_tried: true, mandatory_block: true, blocked_logged: false };
        assert_eq!(not_halt_dv_decision(&own, false, &mut nh, &aus).feed_in, Some(true));
        // weiterlaufende Klasse (nicht ab Werk): §51 sperrt weiter
        let weiter = aus.with(NotHaltClass::from_name("negativePrice").expect("Klasse"), true);
        let mut nh = NotHaltDvState::current(None, 1.0);
        let d = not_halt_dv_decision(&own, true, &mut nh, &weiter);
        assert_eq!((d.feed_in, d.source), (Some(false), "negative_price_protection"));
        assert!(!nh.release_tried);
    }

    #[test]
    fn pflicht_sperre_und_unveraendert() {
        let c = DvCtrl { forced_off: true, negative_price_active: true, ..Default::default() };
        assert_eq!(feed_in_mandatory_block_reason(&c), Some("dv_forced_off"), "Reihenfolge DV, §14a, §51");
        let c = DvCtrl { eebus_production_block: true, negative_price_active: true, ..Default::default() };
        assert_eq!(feed_in_mandatory_block_reason(&c), Some("paragraph14a_production_block"));
        assert_eq!(feed_in_mandatory_block_reason(&DvCtrl::default()), None);
        let teil = DvCtrl { last_dv_feed_in: Some(true), dv_partial_block: true, ..Default::default() };
        assert!(!teil.feed_in_unchanged(true), "Freigabe nach Teil-Sperre muss durch");
        assert!(DvCtrl { last_dv_feed_in: Some(false), dv_partial_block: true, ..Default::default() }.feed_in_unchanged(false));
        assert!(!DvCtrl::default().feed_in_unchanged(false), "unbekannt ist nie unverändert");
    }

    #[test]
    fn entlade_boden_je_ziel() {
        assert_eq!(discharge_floor_hold("gridSetpointW", -1.0), Some(0.0));
        assert_eq!(discharge_floor_hold("gridSetpointW", 0.0), None);
        assert_eq!(discharge_floor_hold("chargeCurrentA", -0.5), Some(0.0));
        assert_eq!(discharge_floor_hold("chargeCurrentA", 10.0), None, "Laden ist nie ein Entlade-Risiko");
        assert_eq!(discharge_floor_hold("maxDischargeW", -1.0), Some(0.0), "−1 = unbegrenzt");
        assert_eq!(discharge_floor_hold("maxDischargeW", 0.0), None);
        assert_eq!(discharge_floor_hold("minSocPct", -5.0), None);
        assert_eq!(discharge_floor_hold("gridSetpointW", f64::NAN), None);
    }
}

#[cfg(test)]
mod merker_tests {
    use super::*;
    use serde_json::json;

    /// 08.12.2026 00:00 Berlin
    const TAG0: f64 = 1_796_684_400_000.0;
    const H: f64 = 3_600_000.0;

    #[test]
    fn fenster_ueber_mitternacht_ist_ein_fenster() {
        let r = json!({"start": "22:00", "end": "02:00", "_wasActive": TAG0 + 23.0 * H});
        assert!(rule_window_open(&r, 60, TAG0 + 25.0 * H), "01:00 gehört zum selben Fenster");
        assert!(!rule_window_open(&r, 22 * 60 + 30, TAG0 + 46.5 * H), "nächster Abend");
        let alt = json!({"start": "22:00", "end": "02:00", "_wasActive": true});
        assert!(rule_window_open(&alt, 22 * 60 + 30, TAG0 + 46.5 * H), "Merker ohne Zeitpunkt wie bisher");
    }
}

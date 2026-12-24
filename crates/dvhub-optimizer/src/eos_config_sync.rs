//! EOS-Konfig-Abgleich (Node `services/optimizer/eos-config-sync.js` @84694cce), Pfad OHMRAKEL42 im Prozess.
//!
//! In 1.1 steht hinter „EOS“ die In-Prozess-Fassung [`crate::ohm_engine::OhmEngine`]; die Fassung ist deshalb bekannt
//! (OHMRAKEL42, `caps` wie Node sie für OHM erkennt: Kurve, Bezugsgrenze, Ladestart, Wertstufen). Der Abgleich baut
//! dieselben Aufgaben wie Node (`buildEosBatteries`, `buildEosInverters`, `buildOhmDeviceTasks`,
//! `buildOhmOptimizationTasks` + feste Schlüssel), schickt nur Geändertes (Merker mit 30 min Lebensdauer), liest die
//! Konfiguration zurück und prüft sie (`verifyOhmConfig`). Ergebnis in Node-Form `{ok, applied, unchanged, errors}`.
//!
//! Peak Shaving: Das Ziel für EOS kommt vom Netz-Dienst (`GridHooks::peak_shaving_eos_target_w`, Node
//! `ctx.peakShaving.eosTargetW(cfg)` – die an die erreichte Spitze angepasste, kleinere Grenze); ohne Dienst wie Node
//! `eosPeakShavingTargetW(cfg)` aus der Konfiguration ([`peak_shaving_eos_target`]).
//!
//! E-Auto (A-P09-15): Anmeldung (`EvPlanInput::registration`, `decideEvRegistration`), Ziele/Wertstufen
//! (`EvPlanInput::targets`), Fahrzeugliste ([`build_eos_electric_vehicles`]) im vollen Abgleich, `syncEv` vor jedem
//! Lauf ([`OhmConfigSync::sync_ev`]); Akku-Boden über `SocHooks::planning_min_soc_pct` (Mehr-GX).
//!
//! Die gemessene WR-Kurve kommt über den Port `InverterCurveView` (`ctx.ports.inverter_curve`,
//! `crates/dvhub-core/src/ports/mod.rs:243`, gesetzt durch `install_ports` in `dvhub-history`) und wird in
//! `effective_inverter_curve` angewendet (Node `services/optimizer/eos-config-sync.js:749`, `ctx.inverterCurve?.get?.()`).
//! Nicht in diesem Abgleich (offene Punkte P09.md): planbare Haushaltsgeräte (→ GENETIC, A-P09-12).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use dvhub_control::grid_connection::{VictronHeld, VictronView, eos_grid_import_limit_w, victron_limit_extra};
use dvhub_core::Ctx;
use dvhub_core::state::Slice;
use serde_json::{Map, Value, json};

use crate::eos_horizon_hint::{EOS_PREDICTION_HOURS_MAX, eos_remote_active, resolve_eos_prediction_hours};
use crate::eos_ohmrakel::{
    OhmDeviceInput, build_ohm_device_tasks, build_ohm_expectation, ohm_home_appliances, ohm_reserve_fields,
    optimization_tasks_with_reserve, verify_ohm_config,
};
use crate::genetic_engine::GeneticEngine;
use crate::ohm_engine::OhmEngine;
use crate::optimizer::{eos_optimization_interval_sec, pick_ems_interval_sec};

pub const BATTERY_DEVICE_ID: &str = "battery1";
pub const INVERTER_DEVICE_ID: &str = "inverter1";
pub const DEFAULT_CHARGE_RATES: [f64; 11] = [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0];
pub const EOS_MEASUREMENT_HISTORIC_HOURS: i64 = 48;
pub const EOS_DEFAULT_TAIL_HOURS: f64 = 48.0;
/// Merker „zuletzt gesendet“ gilt so lange (Node `SENT_CONFIG_TTL_MS`).
pub const SENT_CONFIG_TTL_MS: i64 = 30 * 60_000;

fn at<'a>(cfg: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(cfg, |v, k| v.get(*k))
}
fn number(v: Option<&Value>) -> f64 {
    dvhub_config::js::to_number(v)
}
use dvhub_types::jsvalue::truthy;
/// JS `Number(x) || d`.
fn or(v: f64, d: f64) -> f64 {
    if v.is_nan() || v == 0.0 { d } else { v }
}
/// Ganze Zahl als JSON-Ganzzahl (wie `JSON.stringify` in Node), sonst Fließkomma.
fn jnum(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9.0e15 { json!(x as i64) } else { json!(x) }
}

/// Node `isGridChargeLicensed(cfg)` (`grid-storage.js`; dieselbe Regel steht in `dvhub-kern` `regeltakt`, Fach-Crates hängen
/// nicht voneinander ab).
pub fn is_grid_charge_licensed(cfg: &Value) -> bool {
    if at(cfg, &["optimizer", "allowGridCharge"]) != Some(&Value::Bool(true)) {
        return false;
    }
    if at(cfg, &["optimizer", "gridStorageOnly"]) == Some(&Value::Bool(true))
        || at(cfg, &["optimizer", "gridChargeWithoutMispel"]) == Some(&Value::Bool(true))
    {
        return true;
    }
    matches!(at(cfg, &["optimizer", "mispel", "mode"]).and_then(Value::as_str), Some("pauschal" | "abgrenzung"))
}

/// JS `Number(x.toFixed(6))` (exakte Dezimalrundung; ein exakter Gleichstand ist bei Binärzahlen praktisch nie).
fn to_fixed6(x: f64) -> f64 {
    format!("{x:.6}").parse().unwrap_or(x)
}

/// Node `splitRoundTripEff`.
fn split_round_trip_eff(rt: f64) -> f64 {
    if !rt.is_finite() || rt <= 0.0 || rt > 1.0 { 0.94 } else { rt.sqrt() }
}

/// Node `resolveEosMinSocPct(live, hardFloor)`: der höhere vorhandene Wert, sonst 5.
pub fn resolve_eos_min_soc_pct(live: Option<&Value>, hard_floor: Option<&Value>) -> f64 {
    let present: Vec<f64> = [live, hard_floor]
        .into_iter()
        .flatten()
        .filter(|v| !v.is_null() && v.as_str() != Some(""))
        .map(|v| number(Some(v)))
        .filter(|x| x.is_finite())
        .collect();
    present.into_iter().reduce(f64::max).unwrap_or(5.0)
}

/// Form des Akku-Wirkungsgrads über die Leistung (C-Rate, Zellen und BMS), Vorlage upstream-Profil `generic-lfp`.
const LFP_CHARGE_SHAPE: [(f64, f64); 6] = [(0.05, 0.975), (0.1, 0.975), (0.25, 0.97), (0.5, 0.96), (0.75, 0.95), (1.0, 0.94)];
const LFP_DISCHARGE_SHAPE: [(f64, f64); 4] = [(0.05, 0.975), (0.1, 0.975), (0.25, 0.97), (0.5, 0.96)];
/// Höchster Wert beider Formen.
const LFP_PEAK_ETA: f64 = 0.975;

/// Akku-Kurve `[[C-Rate, η], …]`: die Form von `generic-lfp`, so skaliert, dass ihr höchster Wert die feste Zahl `eff`
/// (Wurzel der Rundlauf-Zahl) ist. Der Wandler-Anteil steckt nicht darin, er liegt in der Wechselrichterkurve.
fn battery_efficiency_curve(shape: &[(f64, f64)], eff: f64) -> Value {
    Value::Array(shape.iter().map(|(c, e)| json!([c, ((e / LFP_PEAK_ETA) * eff * 1e6).round() / 1e6])).collect())
}

/// Akku-Leistung [W] als Betrag, `None` = nicht eingetragen (0, leer, keine Zahl).
fn battery_power_w(cfg: &Value, key: &str) -> Option<f64> {
    Some(number(at(cfg, &["optimizer", key])).abs()).filter(|w| w.is_finite() && *w > 0.0)
}

/// Lade- und Entladeleistung des Akkus [W] für Rechenkern und Zeitplan (A-P09-56). Fehlt eine der beiden Zahlen, gilt die andere,
/// ohne beide 5 kW.
pub fn battery_powers_w(cfg: &Value) -> (f64, f64) {
    let (charge, discharge) = (battery_power_w(cfg, "maxChargeW"), battery_power_w(cfg, "maxDischargeW"));
    (charge.or(discharge).unwrap_or(5000.0), discharge.or(charge).unwrap_or(5000.0))
}

/// Node `buildEosBatteries(cfg, {minSocPct})`. Laden und Entladen getrennt (A-P09-56): Node gab für beides die
/// Entladeleistung.
pub fn build_eos_batteries(cfg: &Value, min_soc_pct: Option<f64>) -> Vec<Value> {
    let opt = |k: &str| at(cfg, &["optimizer", k]);
    let eff = split_round_trip_eff(number(opt("roundTripEfficiency")));
    let base_ct = or(number(at(cfg, &["userEnergyPricing", "costs", "batteryBaseCtKwh"])), 0.0);
    let levelised = to_fixed6(base_ct / 100.0);
    let rates: Vec<f64> = if is_grid_charge_licensed(cfg) { DEFAULT_CHARGE_RATES.to_vec() } else { vec![1.0] };
    let min_soc = match min_soc_pct.filter(|x| x.is_finite()) {
        Some(m) => m,
        None => or(number(opt("hardFloorSocPct")), 5.0),
    };
    let (charge_w, discharge_w) = battery_powers_w(cfg);
    vec![json!({
        "device_id": BATTERY_DEVICE_ID,
        "capacity_wh": jnum(or(number(opt("batteryCapacityWh")), 8000.0)),
        "charging_efficiency": eff,
        "discharging_efficiency": eff,
        "levelized_cost_of_storage_kwh": jnum(levelised),
        "max_charge_power_w": jnum(charge_w),
        "max_discharge_power_w": jnum(discharge_w),
        "min_charge_power_w": 50,
        "charge_rates": rates.iter().map(|r| jnum(*r)).collect::<Vec<_>>(),
        "min_soc_percentage": jnum(min_soc),
        "max_soc_percentage": jnum(or(number(opt("maxSocPct")), 100.0)),
    })]
}

/// Node `eosEfficiencyCurveFields(curve, maxPowerW)`.
/// Node `effectiveInverterCurve(cfg, curve)` (`inverter-efficiency/calibrator.js`; Kopie, A-P09-11): nur mit
/// `inverterEfficiencyAuto` ≠ false und einer fertigen Kurve (`status: ok`, mindestens zwei Punkte).
pub fn effective_inverter_curve<'a>(cfg: &Value, curve: Option<&'a Value>) -> Option<&'a Value> {
    if cfg.pointer("/optimizer/inverterEfficiencyAuto") == Some(&Value::Bool(false)) {
        return None;
    }
    let c = curve?;
    let ok =
        c.get("status").and_then(Value::as_str) == Some("ok") && c.get("points").and_then(Value::as_array).is_some_and(|p| p.len() >= 2);
    ok.then_some(c)
}

/// Ladekurve für OHMRAKEL (AC → Akku-DC): nur mit `inverterEfficiencyAuto` ≠ false; eine fertige gemessene Ladekurve
/// (`status: ok`, mindestens zwei Punkte) gilt, sonst springt die fertige Entladekurve gespiegelt ein, ohne beide
/// gilt das bisherige Verhalten (feste Zahl).
pub fn effective_charge_curve(cfg: &Value, discharge: Option<&Value>, charge: Option<&Value>) -> Option<Value> {
    if cfg.pointer("/optimizer/inverterEfficiencyAuto") == Some(&Value::Bool(false)) {
        return None;
    }
    // Brauchbar heißt auch: bei der Planungsleistung des Wechselrichters bleiben mindestens zwei Punkte übrig.
    let max_power_w = dvhub_control::power_limits::get_power_limits(Some(cfg)).inverter_max_power_w.value;
    let usable = |c: &&Value| {
        let sane = c["points"]
            .as_array()
            .is_some_and(|ps| ps.iter().all(|p| p.get(1).and_then(Value::as_f64).is_some_and(|e| e > 0.0 && e <= 1.0)));
        // Ein vorhandenes `referenceEta` muss eine Zahl in (0, 1] sein: der Abgleich gibt es als feste Zahl weiter, und eine
        // beschädigte Datei (null, Text, 7) ließe den ganzen Planungsauftrag an der strengen Konfigurationsprüfung scheitern.
        let eta_ok = c.get("referenceEta").is_none_or(|v| valid_eta(v).is_some());
        sane && eta_ok && scaled_curve_points(c, max_power_w).is_some()
    };
    effective_inverter_curve(cfg, charge).filter(usable).or(discharge.filter(usable)).cloned()
}

/// Wirkungsgrad als feste Zahl: nur eine Zahl in (0, 1] (Codex Sammel 20.12., P3).
fn valid_eta(v: &Value) -> Option<&Value> {
    v.as_f64().is_some_and(|e| e > 0.0 && e <= 1.0).then_some(v)
}

/// Stützstellen einer Kurve auf die Nennleistung des Wechselrichters umgerechnet (`pnomW` der Messung → `max_power_w`
/// des Geräts), sortiert, ohne Wiederholungen; weniger als zwei brauchbare Punkte → `None`. Zweiter Wert: Faktor.
fn scaled_curve_points(c: &Value, max_power_w: f64) -> Option<(Vec<(f64, Value)>, f64)> {
    let pnom = number(c.get("pnomW"));
    let points = c.get("points").and_then(Value::as_array)?;
    if max_power_w.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) || pnom.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return None;
    }
    let k = pnom / max_power_w;
    let round4 = |v: f64| crate::jsv::round(v * 1e4) / 1e4;
    let mut out: Vec<(f64, Value)> = Vec::new();
    for p in points {
        let x = number(p.get(0));
        let fx = round4(x * k);
        if fx < 0.0 || fx > 1.0 || fx.is_nan() {
            continue;
        }
        if out.last().is_some_and(|(l, _)| fx <= *l) {
            continue;
        }
        out.push((fx, p.get(1).cloned().unwrap_or(Value::Null)));
    }
    (out.len() >= 2).then_some((out, k))
}

pub fn eos_efficiency_curve_fields(curve: Option<&Value>, max_power_w: f64) -> Map<String, Value> {
    let mut none = Map::new();
    none.insert("dc_to_ac_efficiency_curve".into(), Value::Null);
    let Some(c) = curve else { return none };
    let Some((out, k)) = scaled_curve_points(c, max_power_w) else { return none };
    let round4 = |v: f64| crate::jsv::round(v * 1e4) / 1e4;
    let mut m = Map::new();
    m.insert("dc_to_ac_efficiency_curve".into(), Value::Array(out.into_iter().map(|(x, y)| json!([jnum(x), y])).collect()));
    let rf = number(c.get("referenceFrac"));
    if rf.is_finite() {
        m.insert("dc_to_ac_efficiency_reference_load_fraction".into(), jnum(round4(rf * k).clamp(0.0, 1.0)));
    }
    m
}

/// Ladeseite (AC → Akku-DC): `ac_to_dc_efficiency_curve` im Lastanteil der AC-Aufnahme, auf `max_power_w` umgerechnet.
/// Ohne brauchbare Kurve bleibt die Karte leer (das Feld fehlt wie bisher). Der Akku-Anteil (`charging_efficiency`) steht
/// getrennt am Akku: gemessen wird die Energie an den Akku-Klemmen, der Wandler-Anteil liegt also nur in dieser Kurve.
pub fn eos_charge_curve_fields(curve: Option<&Value>, max_power_w: f64) -> Map<String, Value> {
    let mut m = Map::new();
    if let Some((out, _)) = curve.and_then(|c| scaled_curve_points(c, max_power_w)) {
        m.insert("ac_to_dc_efficiency_curve".into(), Value::Array(out.into_iter().map(|(x, y)| json!([jnum(x), y])).collect()));
    }
    m
}

/// Node `maxAcChargeW(cfg)`.
fn max_ac_charge_w(cfg: &Value) -> f64 {
    let w = number(at(cfg, &["optimizer", "maxChargeW"]));
    if w > 0.0 {
        return w;
    }
    or(number(at(cfg, &["optimizer", "maxDischargeW"])), 5000.0)
}

/// Node `buildEosInverters(cfg, {curve, curveSupported: true, gridImportLimitSupported: true, gridConnectionExtra})` –
/// so wie OHMRAKEL42 erkannt wird (Kurve und Bezugsgrenze immer).
pub fn build_eos_inverters(
    cfg: &Value,
    curve: Option<&Value>,
    charge: Option<&Value>,
    extra: &dvhub_control::grid_connection::VictronInput,
) -> Vec<Value> {
    let max_power_w = dvhub_control::power_limits::get_power_limits(Some(cfg)).inverter_max_power_w.value;
    let grid_charge = is_grid_charge_licensed(cfg);
    let mut inv = Map::new();
    inv.insert("device_id".into(), json!(INVERTER_DEVICE_ID));
    inv.insert("max_power_w".into(), jnum(max_power_w));
    inv.insert("battery_id".into(), json!(BATTERY_DEVICE_ID));
    let charge_fields = eos_charge_curve_fields(charge, max_power_w);
    // Feste Zahl als Bezug (wie bei `dc_to_ac_efficiency`); ohne Ladekurve unverändert 1,0.
    let charge_ref = if charge_fields.is_empty() { None } else { charge.and_then(|c| c.get("referenceEta")).and_then(valid_eta).cloned() };
    inv.insert("ac_to_dc_efficiency".into(), charge_ref.unwrap_or(json!(1.0)));
    inv.insert("dc_to_ac_efficiency".into(), curve.and_then(|c| c.get("referenceEta")).and_then(valid_eta).cloned().unwrap_or(json!(1.0)));
    for (k, v) in eos_efficiency_curve_fields(curve, max_power_w).into_iter().chain(charge_fields) {
        inv.insert(k, v);
    }
    inv.insert("max_ac_charge_power_w".into(), jnum(if grid_charge { max_ac_charge_w(cfg) } else { 0.0 }));
    let limit = eos_grid_import_limit_w(Some(cfg), extra);
    inv.insert("max_grid_import_power_w".into(), if limit.is_finite() { jnum(limit) } else { Value::Null });
    vec![Value::Object(inv)]
}

/// Node `buildEosElectricVehicles(cfg, {supportsDeadline: true, supportsChargeStart: true, supportsSocValue: true,
/// chargeStartAt, targets, onePhaseCharging, nowMs})` – mit den Fähigkeiten von OHMRAKEL42. Die E-Auto-Bausteine
/// (Abfahrt, Ladeleistung, Ladestufen, evcc-Brücke) kommen über den Port `EvPlanInput` (`dvhub-ev`).
pub fn build_eos_electric_vehicles(
    cfg: &Value,
    ev: &dyn dvhub_core::ports::EvPlanInput,
    charge_start_at: Option<&Value>,
    targets: Option<&Value>,
    one_phase_charging: bool,
    now_ms: f64,
) -> Vec<Value> {
    build_eos_electric_vehicle(cfg, ev, "ev11", charge_start_at, targets, one_phase_charging, now_ms)
}

/// Ein Auto mit Kennung (`ev11` = erstes Auto; weitere Autos mit der Config-Sicht aus `EvPlanInput::car_cfg`).
pub fn build_eos_electric_vehicle(
    cfg: &Value,
    ev: &dyn dvhub_core::ports::EvPlanInput,
    device_id: &str,
    charge_start_at: Option<&Value>,
    targets: Option<&Value>,
    one_phase_charging: bool,
    now_ms: f64,
) -> Vec<Value> {
    let empty = json!({});
    let opt = cfg.get("optimizer").filter(|o| truthy(Some(o))).unwrap_or(&empty);
    let targets = targets.filter(|t| truthy(Some(t)));
    let departure = ev.departure(cfg, now_ms);
    let fallback_min = {
        let v = number(opt.get("evMinSocPct"));
        if v.is_finite() { v } else { 70.0 }
    };
    let capacity = or(number(opt.get("evCapacityWh")), 50000.0);
    let bc = ev.bridge_config(cfg);
    let rates = ev.charge_rates(&json!({
        "maxChargeW": bc.get("maxChargeW").cloned().unwrap_or(Value::Null),
        "minCurrentA": bc.get("minCurrentA").cloned().unwrap_or(Value::Null),
        "maxCurrentA": bc.get("maxCurrentA").cloned().unwrap_or(Value::Null),
        "phases": bc.get("phases").cloned().unwrap_or(Value::Null),
        "onePhase": one_phase_charging,
        "onePhaseMaxA": bc.get("onePhaseMaxA").cloned().unwrap_or(Value::Null),
    }));
    let dep_on = truthy(departure.get("enabled"));
    // `targets.minSocPct` fehlt → Schlüssel fehlt (JSON ohne `undefined`).
    let min_soc = match targets {
        Some(t) => t.get("minSocPct").cloned(),
        None => Some(match departure.get("targetSocPct").filter(|v| dep_on && !v.is_null()) {
            Some(v) => v.clone(),
            None => jnum(fallback_min),
        }),
    };
    let max_soc = targets.map(|t| number(t.get("maxSocPct"))).filter(|x| x.is_finite()).unwrap_or(100.0);
    let mut d = Map::new();
    d.insert("device_id".into(), json!(device_id));
    d.insert("capacity_wh".into(), jnum(capacity));
    d.insert("charging_efficiency".into(), json!(0.88));
    d.insert("discharging_efficiency".into(), json!(0.88));
    d.insert("max_charge_power_w".into(), ev.effective_max_charge_w(cfg).map_or(Value::Null, jnum));
    d.insert("min_charge_power_w".into(), json!(50));
    d.insert("charge_rates".into(), Value::Array(rates.into_iter().map(jnum).collect()));
    if let Some(v) = min_soc {
        d.insert("min_soc_percentage".into(), v);
    }
    d.insert("max_soc_percentage".into(), jnum(max_soc));
    d.insert(
        "min_soc_deadline_datetime".into(),
        if dep_on { departure.get("departureAt").cloned().unwrap_or(Value::Null) } else { Value::Null },
    );
    d.insert(
        crate::eos_ohmrakel::EOS_EV_CHARGE_START_FIELD.into(),
        charge_start_at.filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null),
    );
    d.insert(
        crate::eos_ohmrakel::EOS_EV_SOC_VALUE_FIELD.into(),
        crate::eos_capabilities::valid_soc_value_steps(targets.and_then(|t| t.get("steps")), &jnum(capacity)),
    );
    vec![Value::Object(d)]
}

/// Ziel des Peak Shaving für EOS: vom Netz-Dienst (Node `ctx.peakShaving.eosTargetW(cfg)`, die kleinere, an die
/// erreichte Spitze angepasste Grenze), ohne Dienst aus der Konfiguration (Node `eosPeakShavingTargetW(cfg)`).
pub fn peak_shaving_eos_target(ctx: &Ctx, cfg: &Value) -> Option<f64> {
    ctx.ports.grid_hooks.get().peak_shaving_eos_target_w(cfg).or_else(|| dvhub_control::peak_shaving::eos_peak_shaving_target_w(Some(cfg)))
}

/// Node `planningCfg(ctx, cfg)`: Sungrow-Zweig (SocHooks) vor Mehr-GX (GridHooks).
pub fn planning_cfg(ctx: &Ctx, cfg: &Value) -> Value {
    let c = ctx.ports.soc_hooks.get().planning_cfg(cfg).unwrap_or_else(|| cfg.clone());
    ctx.ports.grid_hooks.get().planning_cfg(&c)
}

/// Node `resolveEosTailHours(cfg) ?? EOS_DEFAULT_TAIL_HOURS`.
pub fn eos_tail_hours(cfg: &Value) -> f64 {
    if eos_remote_active(Some(cfg)) {
        return EOS_DEFAULT_TAIL_HOURS;
    }
    let p = resolve_eos_prediction_hours(Some(cfg));
    if p > EOS_PREDICTION_HOURS_MAX { p } else { EOS_DEFAULT_TAIL_HOURS }
}

/// Was der Abgleich aus der Umgebung braucht (Node: `ctx`, `state`).
pub struct SyncInput<'a> {
    pub cfg: &'a Value,
    /// `planningCfg(ctx, cfg)`.
    pub plan_cfg: &'a Value,
    /// Laufzeitzustand in Node-Form (`{victron: …}`) für die Victron-Grenze.
    pub state: &'a Value,
    pub now_ms: f64,
    pub peak_shaving_target_w: Option<f64>,
    pub grid_share_locked: bool,
    /// Gemessene WR-Kurve (`effectiveInverterCurve`); `None` = keine.
    pub inverter_curve: Option<&'a Value>,
    /// Gemessene oder gespiegelte Ladekurve (AC → Akku-DC, [`effective_charge_curve`]); `None` = keine.
    pub charge_curve: Option<&'a Value>,
    /// Angemeldetes Fahrzeug (`buildEosElectricVehicles`), `None` = abgemeldet.
    pub vehicles: Option<&'a [Value]>,
    /// `planningMinSocPct(ctx, minSoc)` (Mehr-GX, Port `SocHooks`); `None` = unverändert.
    pub planning_min_soc: Option<&'a dyn Fn(f64) -> f64>,
    /// Planbare Haushaltsgeräte (`buildEosHomeAppliances(...).appliances` als Node-Objekte); leer = keine.
    pub home_appliances: &'a [Value],
}

/// `devices/max_home_appliances` und `devices/home_appliances` (Node `homeApplianceTasks`): mit Geräten Anzahl und
/// Liste (OHMRAKEL42 nimmt nur ganze Wh, `ohmHomeAppliances`), ohne Geräte `0` und `{}` (die Abbildung muss mit
/// geleert werden, sonst bricht EOS 0.4 jeden Lauf mit „exceeds configured maximum 0“ ab).
fn home_appliance_tasks(list: &[Value], ohm: bool) -> [Value; 2] {
    if list.is_empty() {
        return [json!({"section": "devices/max_home_appliances", "body": 0}), json!({"section": "devices/home_appliances", "body": {}})];
    }
    let map = devices_as_map(list);
    [
        json!({"section": "devices/max_home_appliances", "body": list.len()}),
        json!({"section": "devices/home_appliances", "body": if ohm { ohm_home_appliances(&map) } else { map }}),
    ]
}

/// Akkus, Wechselrichter und Direktvermarktungs-Schalter eines Abgleichs (Node `sync()` Z. 732–760, 862), für beide
/// Fassungen gleich.
fn sync_devices(inp: &SyncInput<'_>, held: &mut Option<VictronHeld>) -> (Vec<Value>, Vec<Value>, Value) {
    let cfg = inp.cfg;
    let min_soc = resolve_eos_min_soc_pct(at(inp.state, &["victron", "minSocPct"]), at(cfg, &["optimizer", "hardFloorSocPct"]));
    let min_soc = inp.planning_min_soc.map_or(min_soc, |f| f(min_soc));
    let batteries = build_eos_batteries(inp.plan_cfg, Some(min_soc));
    let mut extra = victron_limit_extra(&VictronView::from_json(Some(inp.state)), inp.now_ms, Some(cfg), held).input();
    extra.peak_shaving_target_w = inp.peak_shaving_target_w.filter(|w| w.is_finite() && *w > 0.0);
    let inverters = build_eos_inverters(inp.plan_cfg, inp.inverter_curve, inp.charge_curve, &extra);
    let direct_marketing = at(cfg, &["optimizer", "tariff", "feedInMode"])
        .map_or("fixed".to_string(), |v| dvhub_config::js::to_js_string(Some(v)))
        .to_lowercase()
        == "spot";
    (batteries, inverters, json!(direct_marketing && !inp.grid_share_locked))
}

/// Node `devicesAsMap(list)`: Abbildung nach `device_id`, `levelized_cost_of_storage_kwh` →
/// `levelized_cost_of_storage_amt_kwh`; Geräte ohne `device_id` fallen weg.
pub fn devices_as_map(list: &[Value]) -> Value {
    let mut out = Map::new();
    for dev in list {
        let Some(id) = dev.get("device_id").filter(|v| truthy(Some(v))) else { continue };
        let mut entry = dev.as_object().cloned().unwrap_or_default();
        if let Some(v) = entry.remove("levelized_cost_of_storage_kwh") {
            entry.insert("levelized_cost_of_storage_amt_kwh".into(), v);
        }
        out.insert(dvhub_config::js::to_js_string(Some(id)), Value::Object(entry));
    }
    Value::Object(out)
}

/// Node `EOS_FITNESS_CACHE_MAX_ENTRIES` / `eosFitnessCacheMaxEntries(cfg)`.
pub fn eos_fitness_cache_max_entries(cfg: &Value) -> f64 {
    let n = number(at(cfg, &["optimizer", "eosFitnessCacheMaxEntries"])).floor();
    if n.is_finite() && n > 0.0 { n } else { 0.0 }
}

/// Node `EOS_SELF_CONSUMPTION_INTERPOLATOR`.
pub const EOS_SELF_CONSUMPTION_INTERPOLATOR: &str = "numpy";

/// Die Aufgaben eines Abgleichs gegen GENETIC (Node `sync()`, Zweig `!isOhm`, Fähigkeiten der Fassade
/// `dvhub-optimize`: Kurve, Bezugsgrenze, Ladestart, Wertstufen, Fitness-Cache-Grenze, feste Zeitzone,
/// Eigenverbrauchstabelle; keine Meldung nach dem Lauf, kein Start auf der Taktgrenze), in Node-Reihenfolge.
/// Haushaltsgeräte wie Node (`homeApplianceTasks`).
pub fn build_genetic_sync_tasks(inp: &SyncInput<'_>, held: &mut Option<VictronHeld>) -> Vec<Value> {
    let cfg = inp.cfg;
    let (mut batteries, inverters, dm) = sync_devices(inp, held);
    // GENETIC kennt nur eine Akku-Leistung und bekommt wie bisher die Entladeleistung.
    for b in batteries.iter_mut().filter_map(Value::as_object_mut) {
        if let Some(w) = b.remove("max_discharge_power_w") {
            b.insert("max_charge_power_w".into(), w);
        }
    }
    let mut tasks = vec![
        json!({"section": "devices/max_batteries", "body": batteries.len()}),
        json!({"section": "devices/max_inverters", "body": inverters.len()}),
        json!({"section": "devices/batteries", "body": devices_as_map(&batteries)}),
        json!({"section": "devices/inverters", "body": devices_as_map(&inverters)}),
    ];
    match inp.vehicles {
        Some(list) => {
            tasks.push(json!({"section": "devices/max_electric_vehicles", "body": list.len(), "evRegister": true}));
            tasks.push(json!({"section": "devices/electric_vehicles", "body": devices_as_map(list), "evRegister": true}));
        }
        None => {
            tasks.push(json!({"section": "devices/max_electric_vehicles", "body": 0}));
            tasks.push(json!({"section": "devices/electric_vehicles", "body": {}}));
        }
    }
    tasks.extend(home_appliance_tasks(inp.home_appliances, false));
    let interval = eos_optimization_interval_sec(cfg);
    let (generations, individuals) = crate::eos_run_hint::pick_genetic_sizing(at(cfg, &["optimizer", "eosGeneticGenerations"]));
    let ems = pick_ems_interval_sec(interval, at(cfg, &["optimizer", "eosEmsIntervalSec"]));
    let mode = if crate::eos_run_trigger::dvhub_triggers_eos_runs(cfg) { "DISABLED" } else { "OPTIMIZATION" };
    for (section, body) in [
        ("optimization/algorithm", json!("GENETIC")),
        ("optimization/genetic/interval_sec", jnum(interval)),
        ("optimization/genetic/generations", jnum(generations)),
        ("optimization/genetic/individuals", jnum(individuals)),
        ("ems/interval", jnum(ems)),
        ("pvforecast/provider", json!("PVForecastImport")),
        ("load/provider", json!("LoadImport")),
        ("elecprice/provider", json!("ElecPriceImport")),
        ("measurement/historic_hours", json!(EOS_MEASUREMENT_HISTORIC_HOURS)),
        ("database/autosave_interval_sec", Value::Null),
        ("ems/mode", json!(mode)),
        ("optimization/genetic/fitness_cache_max_entries", jnum(eos_fitness_cache_max_entries(cfg))),
        (
            "general/timezone_override",
            json!(at(cfg, &["timeZone"]).and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("Europe/Berlin")),
        ),
        ("optimization/self_consumption_interpolator", json!(EOS_SELF_CONSUMPTION_INTERPOLATOR)),
        ("feedintariff/provider", json!("FeedInTariffImport")),
        ("feedintariff/direct_marketing_enabled", dm),
    ] {
        tasks.push(json!({"section": section, "body": body}));
    }
    tasks
}

/// Darf der Plan das PV-Laden unter der Einspeisegrenze begrenzen (`adapter_supports_pv_charge_limit`, #1692; ersetzt seit 20.12.2026
/// das eigene Strecken A-P09-39 und Platz schaffen A-P09-40)? Nur mit einer Grenze, fester Vergütung und
/// einer Anlage, deren Netz-Sollwert DVhub schreibt und deren Regelung den Überschuss darüber selbst in den Akku lädt:
/// bisher nur Victron. Sonst lädt der Akku normal.
pub fn pv_charge_limit_supported(cfg: &Value, export_limit_w: Option<f64>, batteries: usize) -> bool {
    let spot = at(cfg, &["optimizer", "tariff", "feedInMode"])
        .is_some_and(|v| dvhub_config::js::to_js_string(Some(v)).eq_ignore_ascii_case("spot"));
    // Harte Grenze: Nur mit genau einem Akku an EOS. Mit mehreren wäre die Reserve-Erreichbarkeit mit PV-Grenze nicht abgesichert
    // (docs/abweichungen/P09.md A-P09-51); DVhub schickt ohnehin einen.
    batteries == 1
        && export_limit_w.is_some_and(|w| w > 1.0)
        && !spot
        && dvhub_control::grid_connection::manufacturer_of(Some(cfg)) == "victron"
        && at(cfg, &["controlWrite", "gridSetpointW", "enabled"]) == Some(&Value::Bool(true))
}

/// Die Aufgaben eines Abgleichs (Node `sync()`, Zweig `isOhm`), in Node-Reihenfolge. `held` = Hysterese der
/// Victron-Grenze.
pub fn build_ohm_sync_tasks(inp: &SyncInput<'_>, held: &mut Option<VictronHeld>) -> Vec<Value> {
    let cfg = inp.cfg;
    let (mut batteries, inverters, dm) = sync_devices(inp, held);
    // Nur OHMRAKEL kennt Akku-Kurven über die Leistung (Profil `charge_efficiency`/`discharge_efficiency`).
    if let Some(b) = batteries.first_mut().and_then(Value::as_object_mut) {
        let charge = number(b.get("charging_efficiency"));
        let discharge = number(b.get("discharging_efficiency"));
        b.insert("charging_efficiency_curve".into(), battery_efficiency_curve(&LFP_CHARGE_SHAPE, charge));
        b.insert("discharging_efficiency_curve".into(), battery_efficiency_curve(&LFP_DISCHARGE_SHAPE, discharge));
    }
    let mut reserve = ohm_reserve_fields(Some(cfg), &batteries[0]);
    // Nulleinspeisung: EOS nimmt nur Werte über 0, also 1 W.
    let export_limit_w = dvhub_control::feed_in_cap::export_limit_w(cfg).map(|w| w.max(1.0));
    if pv_charge_limit_supported(cfg, export_limit_w, batteries.len()) {
        let extra = reserve.get_or_insert_default();
        // Der Planer rechnet die PV-Ladegrenze selbst (EOS v0.4.2, #1692). Ausgeführt wird sie über den Netz-Sollwert (Schreibtor,
        // `pvStretch` in der Regel).
        extra.insert("adapter_supports_pv_charge_limit".into(), json!(true));
    }
    // Ohne Erlaubnis verwirft der Regeltakt jeden Verkauf aus dem Akku, also plant EOS keinen (A-P09-59): keine Einspeise-Stufe für
    // den Akku. `direct_marketing_enabled` bleibt an, daran hängt auch die PV (Abregeln bei negativem Preis, Verkauf statt Laden).
    if dm == json!(true) && at(cfg, &["optimizer", "allowGridDischarge"]) != Some(&Value::Bool(true)) {
        reserve.get_or_insert_default().insert("grid_export_rates".into(), json!([]));
    }
    let devices = build_ohm_device_tasks(&OhmDeviceInput {
        batteries: &batteries,
        inverters: &inverters,
        vehicles: inp.vehicles,
        direct_marketing: Some(&dm),
        export_limit_w: export_limit_w.unwrap_or(0.0),
        reserve,
    });
    let mut tasks: Vec<Value> = devices["tasks"].as_array().cloned().unwrap_or_default();
    tasks.extend(home_appliance_tasks(inp.home_appliances, true));
    let interval = eos_optimization_interval_sec(cfg);
    // Der Kern (wie Python `ems.py:178`) rechnet nur auf 900- oder 3600-s-Raster; die angebotene Auswahl 1800 geht als
    // das nächstfeinere Raster 900 hinein (jede Halbstunde ist eine Viertelstundengrenze), sonst scheitert jeder Lauf.
    let slot = if interval == 1800.0 { 900.0 } else { interval };
    let value_ct = at(cfg, &["optimizer", "eosReserveValueCtKwh"]).and_then(Value::as_f64);
    tasks.extend(optimization_tasks_with_reserve(&jnum(slot), &jnum(eos_tail_hours(cfg)), value_ct));
    let ems = pick_ems_interval_sec(interval, at(cfg, &["optimizer", "eosEmsIntervalSec"]));
    for (section, body) in [
        ("ems/interval", jnum(ems)),
        ("pvforecast/provider", json!("PVForecastImport")),
        ("load/provider", json!("LoadImport")),
        ("elecprice/provider", json!("ElecPriceImport")),
        ("measurement/historic_hours", json!(EOS_MEASUREMENT_HISTORIC_HOURS)),
        ("database/autosave_interval_sec", Value::Null),
        ("ems/mode", json!("DISABLED")),
        ("general/timezone_override", json!(at(cfg, &["timeZone"]).and_then(Value::as_str).unwrap_or("Europe/Berlin"))),
        ("feedintariff/provider", json!("FeedInTariffImport")),
        ("feedintariff/direct_marketing_enabled", dm.clone()),
    ] {
        tasks.push(json!({"section": section, "body": body}));
    }
    tasks
}

/// Merker „zuletzt gesendet“ (Node `sentConfig`).
#[derive(Default)]
struct Sent {
    at_ms: i64,
    values: BTreeMap<String, String>,
}

/// Der Abgleich gegen die In-Prozess-Fassung; steckt im Port `ctx.ports.eos_config_sync`.
pub struct OhmConfigSync {
    pub ctx: Ctx,
    pub engine: Arc<OhmEngine>,
    sent: Mutex<Sent>,
    /// Merker der GENETIC-Fassung (eigene Ablage, eigener Stand).
    sent_genetic: Mutex<Sent>,
    held: Mutex<Option<VictronHeld>>,
    /// Letztes Soll fürs Rücklesen (`ohm.expectation`).
    expectation: Mutex<Option<Value>>,
    /// Aufgaben des letzten Abgleichs (`ohm.tasks`).
    tasks: Mutex<Vec<Value>>,
    /// Laufendes Ergebnis für Status/Routen (`state.optimizer.eosOhm` in Node).
    pub last: Mutex<Option<Value>>,
    /// Node `ohm.profiles`/`ohm.key`/`ohm.rev`: Profil-Aufgaben fürs Rücklesen; `rev` zählt jede Änderung des Solls.
    profiles: Mutex<Vec<Value>>,
    key: Mutex<Option<String>>,
    rev: std::sync::atomic::AtomicU64,
    /// Node `evRegistered`: `None` = in diesem Lauf noch kein voller Abgleich.
    ev_registered: Mutex<Option<bool>>,
    /// Node `state.optimizer.eosEv` / `state.optimizer.evTargets` (der Dienst spiegelt sie, [`Self::ev_state`]).
    eos_ev: Mutex<Option<Value>>,
    /// Ende der echten Preise für das Glätten des Netzladens ([`Self::set_real_price_end`]).
    real_price_end: Mutex<Option<Value>>,
    ev_targets: Mutex<Option<Value>>,
    /// Anmeldung und Ziele der weiteren Autos: `{<Kennung>: {decision, targets}}` (`state.optimizer.eosEvCars`).
    ev_cars: Mutex<Map<String, Value>>,
    /// Node `state.optimizer.eosApplianceIdMap` (eosId → DVhub-ID), gesetzt je Abgleich, [`Self::appliance_id_map`].
    appliance_map: Mutex<Option<Value>>,
}

impl OhmConfigSync {
    pub fn new(ctx: Ctx, engine: Arc<OhmEngine>) -> Self {
        Self {
            ctx,
            engine,
            sent: Mutex::default(),
            sent_genetic: Mutex::default(),
            held: Mutex::default(),
            expectation: Mutex::default(),
            tasks: Mutex::default(),
            last: Mutex::default(),
            profiles: Mutex::default(),
            key: Mutex::default(),
            rev: std::sync::atomic::AtomicU64::new(0),
            ev_registered: Mutex::default(),
            eos_ev: Mutex::default(),
            real_price_end: Mutex::default(),
            ev_targets: Mutex::default(),
            ev_cars: Mutex::default(),
            appliance_map: Mutex::default(),
        }
    }

    /// Zuordnung eosId → DVhub-Geräte-ID des letzten Abgleichs (`state.optimizer.eosApplianceIdMap`); `{}` ohne Geräte,
    /// `None` vor dem ersten Abgleich.
    pub fn appliance_id_map(&self) -> Option<Value> {
        self.appliance_map.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Planbare Geräte (`kind=deferrable`, nicht abgeschaltet) als EOS-Haushaltsgeräte samt Zuordnung (Node `sync()`:
    /// `loadSchedulableDevices(cfg).devices.filter(...)`, `buildEosHomeAppliances(sched, {timeZone: cfg.timeZone ||
    /// 'Europe/Berlin'})`). Die Geräteliste kommt über den Port `device_bridge_io` (`dvhub-devices`).
    fn home_appliances(&self, cfg: &Value, now_ms: f64) -> (Vec<Value>, Value) {
        let sched: Vec<Value> = self
            .ctx
            .ports
            .device_bridge_io
            .get()
            .schedulable_devices(cfg)
            .0
            .into_iter()
            .filter(|d| d.get("kind").and_then(Value::as_str) == Some("deferrable") && d.get("enabled") != Some(&Value::Bool(false)))
            .collect();
        if sched.is_empty() {
            return (Vec::new(), json!({}));
        }
        let tz = at(cfg, &["timeZone"])
            .filter(|v| truthy(Some(v)))
            .map_or_else(|| "Europe/Berlin".to_string(), |v| dvhub_config::js::to_js_string(Some(v)));
        let (built, id_map) = crate::eos_devices::build_eos_home_appliances(&sched, &tz, now_ms);
        (built.iter().map(crate::eos_devices::HomeAppliance::to_value).collect(), Value::Object(id_map.into_iter().collect()))
    }

    /// Letzte Anmelde-Entscheidung und Ziele des Autos (`state.optimizer.eosEv`, `state.optimizer.evTargets`).
    pub fn ev_state(&self) -> (Option<Value>, Option<Value>) {
        (
            self.eos_ev.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            self.ev_targets.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        )
    }

    fn log(&self, kind: &str, data: Value) {
        self.ctx.events.push(kind, data, dvhub_core::Severity::Info);
    }

    /// Node `decideEvRegistration(cfg, caps)`; OHMRAKEL42 kennt den Ladestart.
    fn decide_ev_registration(&self, cfg: &Value, now: f64) -> Value {
        let decision = self.ctx.ports.ev_plan.get().registration(cfg, true, None, now);
        let prev = self.eos_ev.lock().unwrap_or_else(PoisonError::into_inner).replace(decision.clone());
        let d = |k: &str| decision.get(k).cloned().unwrap_or(Value::Null);
        if truthy(decision.get("wanted"))
            && !truthy(decision.get("register"))
            && prev.as_ref().is_none_or(|p| p.get("register") != Some(&Value::Bool(false)))
        {
            let kind = if decision.get("plugged") == Some(&Value::Bool(true)) || !truthy(decision.get("onlyWhenPlugged")) {
                "eos_ev_no_soc"
            } else {
                "eos_ev_not_plugged"
            };
            self.log(kind, json!({"reason": d("reason"), "preplanBlocked": d("preplanBlocked")}));
        }
        if decision.get("mode") == Some(&json!("preplan")) && prev.as_ref().and_then(|p| p.get("mode")) != Some(&json!("preplan")) {
            self.log(
                "eos_ev_preplan",
                json!({"arrivalAt": d("arrivalAt"), "chargeStartAt": d("chargeStartAt"), "socPct": d("socPct"), "socSource": d("socSource")}),
            );
        }
        decision
    }

    /// Node `evTargets(cfg, caps, decision)` + `evDevices(...)`: Ziele (Wertstufen erlaubt) und die Fahrzeugliste.
    fn ev_devices(&self, cfg: &Value, decision: &Value, now: f64) -> Vec<Value> {
        let ev = self.ctx.ports.ev_plan.get();
        let targets = ev.targets(cfg, Some(decision), true, now);
        let shown = match &targets {
            Value::Object(m) => {
                let mut m = m.clone();
                m.insert("at".into(), json!(crate::jsv::iso(self.ctx.clock.now_ms())));
                Value::Object(m)
            }
            _ => Value::Null,
        };
        *self.ev_targets.lock().unwrap_or_else(PoisonError::into_inner) = Some(shown);
        let loadpoints = self.ctx.ports.vehicle_view.get().evcc_loadpoints().and_then(|l| l.as_array().cloned()).unwrap_or_default();
        let one_phase = ev.one_phase_charging_available(cfg, &loadpoints);
        let targets = Some(&targets).filter(|t| truthy(Some(t)));
        build_eos_electric_vehicles(cfg, ev.as_ref(), decision.get("chargeStartAt"), targets, one_phase, now)
    }

    /// Die weiteren Autos (`optimizer.evCars`): je Auto Anmeldung, Ziele und Gerät, mit der Config-Sicht des Autos
    /// (Plan MEHRERE-AUTOS.md). Nur angemeldete Autos kommen in die Liste; ihr Zustand steht in `eosEvCars`.
    fn extra_car_devices(&self, cfg: &Value, now: f64) -> Vec<Value> {
        self.update_vehicle_away(cfg, now);
        let ev = self.ctx.ports.ev_plan.get();
        let ids = ev.extra_car_ids(cfg);
        let mut state = Map::new();
        let mut out = Vec::new();
        let loadpoints = if ids.is_empty() {
            Vec::new()
        } else {
            self.ctx.ports.vehicle_view.get().evcc_loadpoints().and_then(|l| l.as_array().cloned()).unwrap_or_default()
        };
        for id in ids {
            let Some(car_cfg) = ev.car_cfg(&id, cfg) else { continue };
            let Some(view) = ev.car_view(&id, &car_cfg) else { continue };
            let decision = view.registration(&car_cfg, true, None, now);
            let targets = view.targets(&car_cfg, Some(&decision), true, now);
            let mut shown = targets.clone();
            if let Value::Object(m) = &mut shown {
                m.insert("at".into(), json!(crate::jsv::iso(self.ctx.clock.now_ms())));
            }
            state.insert(id.clone(), json!({"decision": decision, "targets": if shown.is_object() { shown } else { Value::Null }}));
            if truthy(decision.get("register")) {
                let one_phase = view.one_phase_charging_available(&car_cfg, &loadpoints);
                let targets = Some(&targets).filter(|t| truthy(Some(t)));
                out.extend(build_eos_electric_vehicle(
                    &car_cfg,
                    view.as_ref(),
                    &id,
                    decision.get("chargeStartAt"),
                    targets,
                    one_phase,
                    now,
                ));
            }
        }
        *self.ev_cars.lock().unwrap_or_else(PoisonError::into_inner) = state;
        out
    }

    /// Zeiten, in denen ein Auto unterwegs ist (Abfahrt bis Rückkehr aus dem Wochenplan bzw. der Einmal-Fahrt), als
    /// `vehicle_available` an EOS (Plan MEHRERE-AUTOS.md). Nur mit weiteren Autos; ein Auto rechnet wie bisher.
    fn update_vehicle_away(&self, cfg: &Value, now: f64) {
        let ev = self.ctx.ports.ev_plan.get();
        let mut away = Map::new();
        let ids = ev.extra_car_ids(cfg);
        if !ids.is_empty() {
            let mut cars = vec![("ev11".to_string(), ev.trips(cfg, now))];
            for id in ids {
                let trips = ev.car_cfg(&id, cfg).and_then(|c| ev.car_view(&id, &c).map(|v| v.trips(&c, now))).unwrap_or_default();
                cars.push((id, trips));
            }
            for (id, trips) in cars {
                if !trips.is_empty() {
                    away.insert(id, Value::Array(trips.into_iter().map(|(a, b)| json!([a, b])).collect()));
                }
            }
        }
        self.engine.set_vehicle_away(away);
    }

    /// Anmeldung und Ziele der weiteren Autos (`state.optimizer.eosEvCars`); leer bei einem Auto.
    pub fn ev_cars_state(&self) -> Map<String, Value> {
        self.ev_cars.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Node `syncEv()`: nur das Fahrzeug nachschreiben (Wertstufen/Ziele frisch), wenn es angemeldet ist.
    pub fn sync_ev(&self) -> Value {
        let cfg = self.ctx.config.effective();
        if !truthy(at(&cfg, &["optimizer", "eosProxy", "enabled"])) {
            return json!({"ok": true, "skipped": "eosProxy.enabled=false"});
        }
        if at(&cfg, &["optimizer", "eosOptimizeEv"]) != Some(&Value::Bool(true)) {
            return json!({"ok": true, "skipped": "eosOptimizeEv=false"});
        }
        let now = self.ctx.clock.now_ms() as f64;
        let decision = self.decide_ev_registration(&cfg, now);
        let mut list = if truthy(decision.get("register")) { self.ev_devices(&cfg, &decision, now) } else { Vec::new() };
        list.extend(self.extra_car_devices(&cfg, now));
        if list.is_empty() {
            return json!({"ok": true, "skipped": "no ev soc"});
        }
        if *self.ev_registered.lock().unwrap_or_else(PoisonError::into_inner) == Some(false) {
            return json!({"ok": false, "skipped": "ev_not_registered"});
        }
        let mut bodies = Map::new();
        for v in &list {
            if let Value::Object(b) = crate::eos_ohmrakel::ohm_vehicle_body(v) {
                bodies.extend(b);
            }
        }
        let body = Value::Object(bodies);
        let tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner).clone();
        // Hat sich die Zahl der angemeldeten Autos geändert, braucht EOS auch `max_electric_vehicles`: voller Abgleich.
        let known: Option<Vec<String>> = tasks
            .iter()
            .find(|t| t.get("section") == Some(&json!("devices/electric_vehicles")))
            .and_then(|t| t.get("body").and_then(Value::as_object).map(|m| m.keys().cloned().collect()));
        if let (Some(known), Some(now_ids)) = (known, body.as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()))
            && known != now_ids
            && known.iter().chain(now_ids.iter()).any(|i| i != "ev11")
        {
            return self.run();
        }
        if !tasks.is_empty() {
            let tasks: Vec<Value> = tasks
                .into_iter()
                .map(|mut t| {
                    if t.get("section") == Some(&json!("devices/electric_vehicles")) {
                        t["body"] = body.clone();
                    }
                    t
                })
                .collect();
            self.set_ohm_tasks(&tasks);
            *self.tasks.lock().unwrap_or_else(PoisonError::into_inner) = tasks;
        }
        let r = self.engine.handle("PUT", "/v1/config/devices/electric_vehicles", Some(body), self.ctx.clock.now_ms());
        let ok = (200..300).contains(&r.status);
        let error = if ok {
            Value::Null
        } else {
            r.body.as_ref().and_then(|b| b.get("detail")).cloned().unwrap_or(json!(format!("http_{}", r.status)))
        };
        let ev = &list[0];
        let f = |k: &str| ev.get(k).cloned().unwrap_or(Value::Null);
        self.log(
            "eos_ev_sync",
            json!({"ok": ok, "error": error, "minSocPct": f("min_soc_percentage"), "maxSocPct": f("max_soc_percentage"),
                   "valueSteps": f(crate::eos_ohmrakel::EOS_EV_SOC_VALUE_FIELD), "deadline": f("min_soc_deadline_datetime"),
                   "deadlineSupported": true, "chargeStart": f(crate::eos_ohmrakel::EOS_EV_CHARGE_START_FIELD),
                   "mode": decision.get("mode").cloned().unwrap_or(Value::Null)}),
        );
        json!({"ok": ok, "error": error, "ev": ev})
    }

    /// Node `ohm.rev`.
    pub fn rev(&self) -> u64 {
        self.rev.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Node `ohm.expectation` (letztes Soll; `None` vor dem ersten Abgleich).
    pub fn expectation(&self) -> Option<Value> {
        self.expectation.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Node `setOhmTasks(tasks)`: Soll, Profile und Schlüssel; `rev` + 1 bei neuem Schlüssel.
    fn set_ohm_tasks(&self, tasks: &[Value]) {
        let expectation = Value::Array(build_ohm_expectation(tasks));
        let profiles = crate::eos_ohmrakel::ohm_profile_tasks(tasks);
        let key = crate::eos_ohmrakel::ohm_revision_key(tasks);
        let mut k = self.key.lock().unwrap_or_else(PoisonError::into_inner);
        if k.as_deref() != Some(key.as_str()) {
            self.rev.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        *k = Some(key);
        drop(k);
        *self.expectation.lock().unwrap_or_else(PoisonError::into_inner) = Some(expectation);
        *self.profiles.lock().unwrap_or_else(PoisonError::into_inner) = profiles;
    }

    /// Node `readBack(horizonHours)`: Konfig und jedes gesendete Profil zurücklesen und mit dem Soll vergleichen.
    pub fn read_back(&self, horizon_hours: Option<&Value>) -> Vec<Value> {
        let mut out = self.verify(horizon_hours);
        let profiles = self.profiles.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let now = self.ctx.clock.now_ms();
        for profile in &profiles {
            let path = profile.get("path").and_then(Value::as_str).unwrap_or_default();
            let got = self.engine.handle("GET", path, None, now);
            match got.body.filter(|b| (200..300).contains(&got.status) && crate::jsv::truthy(Some(b))) {
                Some(b) => out.extend(crate::eos_ohmrakel::verify_ohm_profile(profile, Some(&b))),
                None => out.push(json!({"field": profile.get("section").cloned().unwrap_or(Value::Null), "want": "lesbar", "got": format!("http_{}", got.status)})),
            }
        }
        out
    }

    /// Node `invalidateSentConfig()`.
    pub fn invalidate_sent_config(&self) {
        let mut s = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        s.values.clear();
        s.at_ms = 0;
    }

    /// Node-Zustand für die Victron-Grenze.
    fn node_state(&self) -> Value {
        let real_end = self.real_price_end.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or(Value::Null);
        json!({"victron": (*self.ctx.state.get(Slice::Victron)).clone(), "optimizer": {"eosRealPriceEnd": real_end}})
    }

    /// Ende der echten Preise (`state.optimizer.eosRealPriceEnd`, setzt der Dienst vor jedem Abgleich).
    pub fn set_real_price_end(&self, end: Option<Value>) {
        *self.real_price_end.lock().unwrap_or_else(PoisonError::into_inner) = end;
    }

    /// Ein Abgleich (Node `sync()`) gegen OHMRAKEL42.
    pub fn run(&self) -> Value {
        self.run_on(None)
    }

    /// Ein Abgleich gegen die GENETIC-Fassung (Node `sync()`, Zweig `!isOhm`; A-P09-12). Eigener Merker „zuletzt
    /// gesendet“; ohne `eosOhm`-Soll (Node löscht `state.optimizer.eosOhm`, kein Rücklesen vor dem Lauf).
    pub fn run_genetic(&self, genetic: &GeneticEngine) -> Value {
        self.run_on(Some(genetic))
    }

    fn run_on(&self, genetic: Option<&GeneticEngine>) -> Value {
        let cfg = self.ctx.config.effective();
        if !truthy(at(&cfg, &["optimizer", "eosProxy", "enabled"])) {
            return json!({"ok": true, "applied": [], "errors": {}, "skipped": "eosProxy.enabled=false"});
        }
        let now = self.ctx.clock.now_ms();
        let plan_cfg = planning_cfg(&self.ctx, &cfg);
        let state = self.node_state();
        // Anmeldung des E-Autos zuerst (Node: vor Akku und Wechselrichter).
        let decision = self.decide_ev_registration(&cfg, now as f64);
        let mut vehicles = truthy(decision.get("register")).then(|| self.ev_devices(&cfg, &decision, now as f64));
        if at(&cfg, &["optimizer", "eosOptimizeEv"]) == Some(&Value::Bool(true)) {
            let extra = self.extra_car_devices(&cfg, now as f64);
            if !extra.is_empty() {
                vehicles.get_or_insert_with(Vec::new).extend(extra);
            }
        }
        let soc_hooks = self.ctx.ports.soc_hooks.get();
        let planning_min_soc = |p: f64| soc_hooks.planning_min_soc_pct(p);
        // Node `effectiveInverterCurve(cfg, ctx.inverterCurve?.get?.())` (Port `inverter_curve`, gesetzt von `dvhub-history`).
        let curve_raw = self.ctx.ports.inverter_curve.get().get();
        let curve = effective_inverter_curve(&cfg, curve_raw.as_ref());
        let charge = effective_charge_curve(&plan_cfg, curve, self.ctx.ports.inverter_curve.get().charge_curve().as_ref());
        let (home_appliances, appliance_map) = self.home_appliances(&cfg, now as f64);
        *self.appliance_map.lock().unwrap_or_else(PoisonError::into_inner) = Some(appliance_map);
        let tasks = {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            let inp = SyncInput {
                cfg: &cfg,
                plan_cfg: &plan_cfg,
                state: &state,
                now_ms: now as f64,
                peak_shaving_target_w: peak_shaving_eos_target(&self.ctx, &cfg),
                grid_share_locked: self.ctx.ports.grid_hooks.get().grid_share_locked(),
                inverter_curve: curve,
                charge_curve: charge.as_ref(),
                vehicles: vehicles.as_deref(),
                planning_min_soc: Some(&planning_min_soc),
                home_appliances: &home_appliances,
            };
            if genetic.is_some() { build_genetic_sync_tasks(&inp, &mut held) } else { build_ohm_sync_tasks(&inp, &mut held) }
        };
        // S13-Planer P2: Hinweise auf nicht abbildbare Einstellungen (Node `publishOhm({limitations: ohmLimitations(…)})`
        // beim Abgleich, `eos-config-sync.js:986–998`); der Dienst veröffentlicht sie in `eosOhm.limitations`.
        let mut limitations = None;
        if genetic.is_none() {
            self.set_ohm_tasks(&tasks);
            self.tasks.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&tasks);
            let body_of = |section: &str| tasks.iter().find(|t| t["section"] == json!(section)).and_then(|t| t.get("body"));
            let inverter =
                body_of("devices/inverters").and_then(Value::as_object).and_then(|m| m.values().next()).cloned().unwrap_or(Value::Null);
            let caps = crate::eos_capabilities::ohm_caps(&self.engine.effective_config());
            let peak = peak_shaving_eos_target(&self.ctx, &cfg).map(|w| json!(w));
            let ev_first = vehicles.as_deref().and_then(<[Value]>::first);
            let configured_max =
                ev_first.and_then(|_| self.ctx.ports.ev_plan.get().configured_max_soc_pct(cfg.get("optimizer").unwrap_or(&Value::Null)));
            let ev = ev_first.zip(configured_max).map(|(e, max)| {
                let min = crate::jsv::to_number(e.get("min_soc_percentage"));
                json!({"minSocPct": min, "socPct": decision.get("socPct").cloned().unwrap_or(Value::Null), "maxSocPct": max.max(min)})
            });
            limitations = Some(crate::eos_ohmrakel::ohm_limitations(
                Some(&cfg),
                &crate::eos_ohmrakel::LimitationInput {
                    inverter: &inverter,
                    peak_shaving_target_w: peak.as_ref(),
                    triggers_runs: crate::eos_run_trigger::dvhub_triggers_eos_runs(&cfg),
                    ev: ev.as_ref(),
                    charge_start: caps.get("evChargeStart") == Some(&Value::Bool(true)),
                    soc_value: caps.get("evSocValue") == Some(&Value::Bool(true)),
                },
            ));
        }
        let mut applied = Vec::new();
        let mut errors = Map::new();
        let mut unchanged = 0;
        let sent_lock = if genetic.is_some() { &self.sent_genetic } else { &self.sent };
        let mut sent = sent_lock.lock().unwrap_or_else(PoisonError::into_inner);
        if now - sent.at_ms > SENT_CONFIG_TTL_MS {
            sent.values.clear();
            sent.at_ms = now;
        }
        let mut ev_registered = self.ev_registered.lock().unwrap_or_else(PoisonError::into_inner);
        for t in &tasks {
            let section = t["section"].as_str().unwrap_or_default().to_string();
            let body = t.get("body").cloned().unwrap_or(Value::Null);
            let text = body.to_string();
            // Auto erst anmelden, wenn der Wechselrichter in EOS steht (Node-Fix 0190570d).
            let ev_max = section == "devices/max_electric_vehicles";
            if t.get("evRegister") == Some(&Value::Bool(true)) && errors.contains_key("devices/inverters") {
                errors.insert(section, json!("inverter_cap_not_applied"));
                if ev_max {
                    *ev_registered = Some(false);
                }
                continue;
            }
            if ev_max {
                *ev_registered = Some(false); // erst die Quittung meldet an
            }
            let ev_on = ev_max && body.as_f64().is_some_and(|n| n >= 1.0);
            if sent.values.get(&section) == Some(&text) {
                applied.push(json!(section));
                unchanged += 1;
                if ev_on {
                    *ev_registered = Some(true);
                }
                continue;
            }
            let path = t.get("path").and_then(Value::as_str).map_or_else(|| format!("/v1/config/{section}"), str::to_string);
            let r = match genetic {
                Some(g) => g.handle("PUT", &path, Some(body), now),
                None => self.engine.handle("PUT", &path, Some(body), now),
            };
            if (200..300).contains(&r.status) {
                sent.values.insert(section.clone(), text);
                applied.push(json!(section));
                if ev_on {
                    *ev_registered = Some(true);
                }
            } else {
                sent.values.remove(&section);
                let detail = r.body.as_ref().and_then(|b| b.get("detail")).cloned().unwrap_or(json!(format!("http_{}", r.status)));
                errors.insert(section, detail);
            }
        }
        drop(sent);
        drop(ev_registered);
        let ok = errors.is_empty();
        if !ok {
            let mut s = sent_lock.lock().unwrap_or_else(PoisonError::into_inner);
            s.values.clear();
            s.at_ms = 0;
        }
        let mut out = json!({"ok": ok, "applied": applied, "unchanged": unchanged, "errors": errors});
        if let Some(l) = limitations {
            out["limitations"] = json!(l);
        }
        if genetic.is_none() {
            *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(out.clone());
        }
        if !ok {
            self.ctx.events.push("eos_config_sync_failed", out.clone(), dvhub_core::Severity::Warn);
        }
        out["flavor"] = json!(if genetic.is_some() {
            crate::genetic_engine::EOS_FLAVOR_UPSTREAM_GENETIC
        } else {
            crate::eos_ohmrakel::EOS_FLAVOR_OHMRAKEL42
        });
        out
    }

    /// Node `verifyBeforeRun()` (Teil Konfiguration): Rücklesen und mit dem Soll vergleichen; leer = passt.
    pub fn verify(&self, horizon_hours: Option<&Value>) -> Vec<Value> {
        let config = self.engine.effective_config();
        let exp = self.expectation.lock().unwrap_or_else(PoisonError::into_inner).clone();
        verify_ohm_config(Some(&config), exp.as_ref(), horizon_hours)
    }
}

#[async_trait]
impl dvhub_core::ports::EosConfigSync for OhmConfigSync {
    async fn sync(&self) -> Value {
        self.run()
    }
}

/// Aufgaben des letzten Abgleichs (Soll für `verifyOhmSolution`).
pub fn last_tasks(sync: &OhmConfigSync) -> Vec<Value> {
    sync.tasks.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

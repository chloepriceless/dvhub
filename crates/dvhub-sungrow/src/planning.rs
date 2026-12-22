//! Sungrow-Teil der Planungssicht: `services/multi-gx/planning.js` (Zweig `isSungrow`) und
//! `services/energy-balance-battery.js` @84694cce.
//!
//! Für zwei parallele Sungrow-WR addiert die Planung die Lade-/Entladeleistung und die Kapazität beider WR
//! (`sungrowSystemLimits`). Die Werte kommen aus den gelesenen Gerätewerten. EOS bekommt den echten Ladestand,
//! gewichtet nach Kapazität. Der Entlade-Boden nimmt den niedrigeren realen Ladestand und als Untergrenze den höheren
//! Geräte-Min-SoC plus Puffer. Der zweite GX (Mehr-GX) gehört `dvhub-grid`; ohne Sungrow liefert dieses Modul nichts bzw. die
//! Vorgabe.
//!
//! Anschluss: [`SungrowPlanning`] setzt `SocHooks` (`ctx.ports.soc_hooks`) und
//! `PlanningBatteryView` (`ctx.ports.planning_battery`, mit dem Mehr-GX-Anschluss von `dvhub-grid` als Rückfall) um.

use crate::sungrow::ems::{SecondTel, second_telemetry};
use crate::sungrow::util::{fin, num};
use crate::sungrow::{opt_num, sungrow_effective_power_w, sungrow_soc_floor_buffer_pct};
use dvhub_config::js::to_number;
use dvhub_core::ports::control::SystemCapacity;
use dvhub_core::ports::{PlanningBattery, PlanningBatteryView, SocHooks};
use dvhub_drivers::sungrow::{resolve_second_inverter, sungrow_real_soc_pct, sungrow_soc_floor, sungrow_system_soc};
use serde_json::{Map, Value};
use std::sync::Arc;

/// Höchstalter der Slave-Messung für die Planung (Node `secondInverterTelemetry` Vorgabe `maxAgeMs = 20000`).
pub const SECOND_MAX_AGE_MS: f64 = 20_000.0;

/// Zeitpunkt einer Abfrage: Wanduhr und monotone Zeit (gleicher Ursprung wie die `$mono`-Marken des Pollers).
#[derive(Debug, Clone, Copy)]
pub struct Now {
    pub wall_ms: i64,
    pub mono_ms: f64,
}

fn get<'a>(v: Option<&'a Value>, k: &str) -> Option<&'a Value> {
    v.and_then(|v| v.get(k))
}

/// Node `isSungrow(ctx, cfg)`.
pub fn is_sungrow(state: &Value, cfg: &Value) -> bool {
    cfg.get("manufacturer").and_then(Value::as_str) == Some("sungrow")
        || get(cfg.get("identify"), "kind").and_then(Value::as_str) == Some("sungrow")
        || get(get(state.get("victron"), "device"), "vendor").and_then(Value::as_str) == Some("sungrow")
}

/// Slave-Messung für die Planung (nur aggregiert, online, frisch; Node `secondInverterTelemetry(state, cfg, {})`).
fn slave_tel(state: &Value, cfg: &Value, now: Now) -> Option<SecondTel> {
    second_telemetry(state, cfg, now.wall_ms, SECOND_MAX_AGE_MS, now.mono_ms)
}

use dvhub_types::jsvalue::truthy;

/// `Number(v) || null` (0, NaN, fehlend → `None`).
fn or_none(v: Option<&Value>) -> Option<f64> {
    let n = to_number(v);
    (n != 0.0 && !n.is_nan()).then_some(n)
}

/// Ergebnis von `sungrowSystemLimits`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SystemLimits {
    pub has_slave: bool,
    pub max_charge_w: f64,
    pub max_discharge_w: f64,
    pub inverter_max_power_w: f64,
    pub capacity_wh: f64,
}

/// Node `sungrowSystemLimits(ctx, cfg)`: `None` ohne Sungrow oder ohne Gerätewerte und ohne Slave.
pub fn sungrow_system_limits(state: &Value, cfg: &Value, now: Now) -> Option<SystemLimits> {
    if !is_sungrow(state, cfg) {
        return None;
    }
    let opt = cfg.get("optimizer");
    let dev = get(state.get("victron"), "device");
    let master_bdc = or_none(get(dev, "bdcRatedW"));
    let master_charge = sungrow_effective_power_w(opt_num(get(opt, "maxChargeW")), opt_num(get(dev, "maxChargeWDevice")), master_bdc);
    let master_discharge =
        sungrow_effective_power_w(opt_num(get(opt, "maxDischargeW")), opt_num(get(dev, "maxDischargeWDevice")), master_bdc);
    let master_has_device = fin(get(dev, "maxChargeWDevice")) || fin(get(dev, "maxDischargeWDevice"));
    let tel = slave_tel(state, cfg, now);
    let si = get(cfg.get("sungrow"), "secondInverter");
    let s = state.get("sungrowSecond");
    let (mut slave_charge, mut slave_discharge, mut slave_cap) = (0.0, 0.0, 0.0);
    if let Some(t) = &tel {
        let bdc = t.bdc_rated_w.filter(|x| *x != 0.0);
        slave_charge = sungrow_effective_power_w(opt_num(get(si, "maxChargeW")), t.max_charge_w_device, bdc);
        slave_discharge = sungrow_effective_power_w(opt_num(get(si, "maxDischargeW")), t.max_discharge_w_device, bdc);
        slave_cap = or_none(get(si, "batteryCapacityWh")).or_else(|| or_none(get(s, "batteryCapacityLimitWh"))).unwrap_or(0.0);
    }
    if tel.is_none() && !master_has_device {
        return None;
    }
    let master_cap = or_none(get(opt, "batteryCapacityWh")).or_else(|| or_none(get(dev, "batteryCapacityLimitWh"))).unwrap_or(0.0);
    Some(SystemLimits {
        has_slave: tel.is_some(),
        max_charge_w: master_charge + slave_charge,
        max_discharge_w: master_discharge + slave_discharge,
        inverter_max_power_w: master_discharge + slave_discharge,
        capacity_wh: master_cap + slave_cap,
    })
}

fn obj(v: Option<&Value>) -> Map<String, Value> {
    v.and_then(Value::as_object).cloned().unwrap_or_default()
}

/// Sungrow-Zweig von Node `planningCfg(ctx, cfg)`; `None` = kein Sungrow-Zweig (Konfig unverändert, Mehr-GX weiter).
pub fn planning_cfg(state: &Value, cfg: &Value, now: Now) -> Option<Value> {
    let sg = sungrow_system_limits(state, cfg, now)?;
    let mut opt = obj(cfg.get("optimizer"));
    let mut system = obj(cfg.get("system"));
    let mut power = obj(system.get("power"));
    power.insert("inverterMaxPowerW".into(), num(sg.inverter_max_power_w));
    if sg.capacity_wh > 0.0 {
        power.insert("batteryCapacityWh".into(), num(sg.capacity_wh));
        opt.insert("batteryCapacityWh".into(), num(sg.capacity_wh));
    }
    power.insert("batteryMaxChargeW".into(), num(sg.max_charge_w));
    power.insert("batteryMaxDischargeDcW".into(), num(sg.max_discharge_w));
    opt.insert("maxChargeW".into(), num(sg.max_charge_w));
    opt.insert("maxDischargeW".into(), num(sg.max_discharge_w));
    system.insert("power".into(), Value::Object(power));
    let mut out = cfg.as_object().cloned().unwrap_or_default();
    out.insert("optimizer".into(), Value::Object(opt));
    out.insert("system".into(), Value::Object(system));
    Some(Value::Object(out))
}

fn fin_f(v: Option<&Value>) -> Option<f64> {
    fin(v).then(|| to_number(v))
}

/// Sungrow-Zweig von Node `planningSocPct(ctx)`: echter SoC beider WR, nach Kapazität gewichtet. `None` ohne Sungrow.
pub fn planning_soc_pct(state: &Value, cfg: &Value, now: Now) -> Option<Value> {
    if !is_sungrow(state, cfg) {
        return None;
    }
    let victron = state.get("victron");
    let primary = get(victron, "soc").cloned().unwrap_or(Value::Null);
    let dev = get(victron, "device");
    let opt = cfg.get("optimizer");
    let master_reported = fin_f(get(victron, "sungrowMasterSocPct")).or_else(|| fin_f(Some(&primary)));
    let master_real = sungrow_real_soc_pct(master_reported, fin_f(get(dev, "minSocPctDevice")), fin_f(get(dev, "maxSocPctDevice")));
    let tel = slave_tel(state, cfg, now);
    let slave_real = tel.as_ref().and_then(|t| sungrow_real_soc_pct(t.soc_pct, t.min_soc_pct_device, t.max_soc_pct_device));
    let s = state.get("sungrowSecond");
    let master_cap = or_none(get(opt, "batteryCapacityWh")).or_else(|| or_none(get(dev, "batteryCapacityLimitWh"))).unwrap_or(0.0);
    let slave_cap = if tel.is_some() {
        or_none(get(get(cfg.get("sungrow"), "secondInverter"), "batteryCapacityWh"))
            .or_else(|| or_none(get(s, "batteryCapacityLimitWh")))
            .unwrap_or(0.0)
    } else {
        0.0
    };
    // Node: `sungrowSystemSoc(...) ?? masterReal ?? primary` – der gemeldete Wert bleibt, wenn nichts zu rechnen ist.
    Some(match sungrow_system_soc(master_real, slave_real, master_cap, slave_cap).or(master_real) {
        Some(x) => num(x),
        None => primary,
    })
}

/// Node `floorSocPct(ctx)` (beide Zweige): Sungrow = niedrigerer der beiden realen SoC (bei unsicherem Ladestand der
/// niedrigere aus gehaltenem und gelesenem Wert, M37), sonst `victron.socFloorPct ?? victron.soc`.
pub fn floor_soc_pct(state: &Value, cfg: &Value, now: Now) -> Option<f64> {
    let victron = state.get("victron");
    if is_sungrow(state, cfg) {
        let dev = get(victron, "device");
        let lower = |held: Option<f64>, raw: Option<f64>| match (held, raw) {
            (Some(h), Some(r)) => Some(h.min(r)),
            (h, None) => h,
            (_, r) => r,
        };
        let master_held = fin_f(get(victron, "sungrowMasterSocPct")).or_else(|| fin_f(get(victron, "soc")));
        let master_unc = truthy(get(get(victron, "sungrowSocUncertain"), "master"));
        let master_reported = if master_unc { lower(master_held, fin_f(get(victron, "sungrowMasterSocRawPct"))) } else { master_held };
        let master_real = sungrow_real_soc_pct(master_reported, fin_f(get(dev, "minSocPctDevice")), fin_f(get(dev, "maxSocPctDevice")));
        let tel = slave_tel(state, cfg, now);
        let slave_real = tel.as_ref().and_then(|t| {
            let reported = if t.soc_uncertain { lower(t.soc_pct, t.soc_raw_pct) } else { t.soc_pct };
            sungrow_real_soc_pct(reported, t.min_soc_pct_device, t.max_soc_pct_device)
        });
        return sungrow_soc_floor(master_real, slave_real);
    }
    let raw = match get(victron, "socFloorPct") {
        None | Some(Value::Null) => get(victron, "soc"),
        x => x,
    };
    fin_f(raw)
}

/// Node `planningSocFloorParts(ctx)`: (höherer Geräte-Min-SoC, Puffer); `None` ohne Sungrow.
pub fn planning_soc_floor_parts(state: &Value, cfg: &Value, now: Now) -> Option<(Option<f64>, f64)> {
    if !is_sungrow(state, cfg) {
        return None;
    }
    let dev = get(state.get("victron"), "device");
    let tel = slave_tel(state, cfg, now);
    let mins = [fin_f(get(dev, "minSocPctDevice")), tel.and_then(|t| t.min_soc_pct_device)];
    let device_min = mins.into_iter().flatten().reduce(f64::max);
    Some((device_min, sungrow_soc_floor_buffer_pct(cfg)))
}

/// Sungrow-Zweig von Node `planningMinSocPct(ctx, primary)`: max(primär, Geräte-Min-SoC je WR + Puffer).
pub fn planning_min_soc_pct(state: &Value, cfg: &Value, now: Now, primary: f64) -> Option<f64> {
    if !is_sungrow(state, cfg) {
        return None;
    }
    let dev = get(state.get("victron"), "device");
    let tel = slave_tel(state, cfg, now);
    let buffer = sungrow_soc_floor_buffer_pct(cfg);
    let cands =
        [Some(primary), fin_f(get(dev, "minSocPctDevice")).map(|v| v + buffer), tel.and_then(|t| t.min_soc_pct_device).map(|v| v + buffer)];
    Some(cands.into_iter().flatten().filter(|x| x.is_finite()).reduce(f64::max).unwrap_or(primary))
}

/// Node `resolveEosMinSocPct(live, hardFloor)`: höchster gültiger Wert, sonst 5.
pub fn resolve_eos_min_soc_pct(live: Option<&Value>, hard_floor: Option<&Value>) -> f64 {
    [live, hard_floor].into_iter().filter_map(fin_f).reduce(f64::max).unwrap_or(5.0)
}

/// Node `energyBalanceBattery(ctx)` für eine Sungrow-Anlage; `None` ohne Sungrow.
pub fn energy_balance_battery(state: &Value, cfg: &Value, now: Now) -> Option<PlanningBattery> {
    if !is_sungrow(state, cfg) {
        return None;
    }
    let victron = state.get("victron");
    let opt = cfg.get("optimizer");
    let main = fin_f(get(opt, "batteryCapacityWh"));
    let primary_min = resolve_eos_min_soc_pct(get(victron, "minSocPct"), get(opt, "hardFloorSocPct"));
    let (device_min_soc_pct, floor_buffer_pct) = match planning_soc_floor_parts(state, cfg, now) {
        Some((d, b)) => (d, Some(b).filter(|x| x.is_finite())),
        None => (None, None),
    };
    if main.is_none_or(|m| m <= 0.0) {
        return Some(PlanningBattery {
            capacity_wh: None,
            soc_pct: fin_f(get(victron, "soc")),
            min_soc_pct: Some(primary_min),
            device_min_soc_pct,
            floor_buffer_pct,
        });
    }
    let cap = planning_cfg(state, cfg, now).map_or(main, |c| fin_f(get(c.get("optimizer"), "batteryCapacityWh")));
    Some(PlanningBattery {
        capacity_wh: cap.filter(|c| *c > 0.0),
        soc_pct: planning_soc_pct(state, cfg, now).and_then(|v| fin_f(Some(&v))),
        min_soc_pct: planning_min_soc_pct(state, cfg, now, primary_min).filter(|x| x.is_finite()),
        device_min_soc_pct,
        floor_buffer_pct,
    })
}

/// Live-Zustand (`victron`, `meter`, `sungrowSecond` …) und wirksame Konfig, je Aufruf frisch gelesen.
pub type ValueFn = Arc<dyn Fn() -> Value + Send + Sync>;
/// Jetzt (Wanduhr + monotone Zeit mit dem Ursprung der `$mono`-Marken).
pub type NowFn = Arc<dyn Fn() -> Now + Send + Sync>;

/// `SocHooks` + `PlanningBatteryView` für Sungrow. Ohne Sungrow: Vorgaben bzw. der Rückfall (Mehr-GX, `dvhub-grid`).
pub struct SungrowPlanning {
    pub state: ValueFn,
    pub cfg: ValueFn,
    pub now: NowFn,
    /// Planungs-Akku ohne Sungrow (Mehr-GX, `dvhub-grid`); `None` = keine eigene Sicht.
    pub fallback: Option<Arc<dyn PlanningBatteryView>>,
}

impl SocHooks for SungrowPlanning {
    fn planning_soc_pct(&self, victron: &Value) -> Option<Value> {
        planning_soc_pct(&(self.state)(), &(self.cfg)(), (self.now)()).or_else(|| victron.get("soc").cloned())
    }
    fn floor_soc_pct(&self, victron: &Value) -> Option<Value> {
        let state = (self.state)();
        let cfg = (self.cfg)();
        if is_sungrow(&state, &cfg) {
            return Some(floor_soc_pct(&state, &cfg, (self.now)()).map_or(Value::Null, num));
        }
        // Node ohne Sungrow: `victron.socFloorPct ?? victron.soc`, nicht endlich → null.
        let s = serde_json::json!({ "victron": victron });
        Some(floor_soc_pct(&s, &Value::Null, (self.now)()).map_or(Value::Null, num))
    }
    fn planning_min_soc_pct(&self, primary: f64) -> f64 {
        planning_min_soc_pct(&(self.state)(), &(self.cfg)(), (self.now)(), primary).unwrap_or(primary)
    }
    fn planning_cfg(&self, cfg: &Value) -> Option<Value> {
        planning_cfg(&(self.state)(), cfg, (self.now)())
    }
    /// Node `sungrowSystemCapacityInput(ctx, cfg, mainCapWh)` (grid-share-poll.js Z. 47–68): nur bei
    /// `resolveSecondInverter(cfg).aggregateTelemetry`; `None` = wird gerade NICHT aggregiert.
    fn system_capacity_input(&self, cfg: &Value, main_cap_wh: f64) -> Option<SystemCapacity> {
        // Z. 48: `if (!resolveSecondInverter(cfg).aggregateTelemetry) return null;`
        if !resolve_second_inverter(cfg).aggregate_telemetry {
            return None;
        }
        // Z. 49: `const secondCap = Number(cfg?.sungrow?.secondInverter?.batteryCapacityWh);` — gültig nur
        // endlich und > 0 (Z. 54, Z. 63: `Number.isFinite(secondCap) && secondCap > 0`).
        let second_cap_raw = get(cfg.get("sungrow"), "secondInverter").and_then(|s| s.get("batteryCapacityWh"));
        let second_cap = fin_f(second_cap_raw).filter(|v| v.is_finite() && *v > 0.0);
        let state = (self.state)();
        let now = (self.now)();
        // Z. 51–58 (M37, Feld 02.12.): `secondInverterTelemetry(ctx?.state, cfg, {}) == null` — Slave eingebunden,
        // aber gerade ohne frische Werte: Systemkapazität bleibt (secondCap > 0 ? main + secondCap : null), der
        // Ladestand ist unbekannt (socPct null; der Zähler markiert es als second_inverter_missing).
        if slave_tel(&state, cfg, now).is_none() {
            return Some(SystemCapacity { capacity_wh: second_cap.map(|v| main_cap_wh + v), soc_pct: None, capacity_missing: false });
        }
        // Z. 62 (M10, Feld 16.11.): der ECHTE System-SoC (beide gemeldeten Fenster-SoCs real umgerechnet),
        // NICHT der gemeldete Fenster-Mittel — `finiteOrNullGs(planningSocPct(ctx))` (Z. 31: nicht endlich → null).
        // Ohne Sungrow-Erkennung (aggregateTelemetry an, aber kein Sungrow) fällt Node auf den Primär-SoC zurück
        // (`planningSocPct` → `victron.soc`); die Mehr-GX-Gewichtung entfällt hier (Randfall, siehe P04-33).
        let soc_pct = planning_soc_pct(&state, cfg, now)
            .or_else(|| state.get("victron").and_then(|v| v.get("soc")).cloned())
            .and_then(|v| opt_num(Some(&v)));
        // Z. 63–65: Zweit-Kapazität ungültig → Summe unbekannt, wie eine fehlende Kapazität behandeln.
        let Some(second_cap) = second_cap else {
            return Some(SystemCapacity { capacity_wh: None, soc_pct, capacity_missing: true });
        };
        // Z. 66: beide gültig → Summe beider Akkus + echter System-SoC.
        Some(SystemCapacity { capacity_wh: Some(main_cap_wh + second_cap), soc_pct, capacity_missing: false })
    }
    /// Node `sungrowSlaveMissing(ctx, cfg)` (grid-share-poll.js Z. 41–45, M37 Feld 02.12.): zweiter WR eingebunden,
    /// aber gerade ohne frische Werte (nicht erreichbar).
    fn second_inverter_missing(&self) -> bool {
        // Z. 42: `if (!resolveSecondInverter(cfg).aggregateTelemetry) return false;`
        let cfg = (self.cfg)();
        if !resolve_second_inverter(&cfg).aggregate_telemetry {
            return false;
        }
        // Z. 43: `return secondInverterTelemetry(ctx?.state, cfg, {}) == null;`
        slave_tel(&(self.state)(), &cfg, (self.now)()).is_none()
    }
}

impl PlanningBatteryView for SungrowPlanning {
    fn planning_battery(&self) -> Option<PlanningBattery> {
        energy_balance_battery(&(self.state)(), &(self.cfg)(), (self.now)())
            .or_else(|| self.fallback.as_ref().and_then(|f| f.planning_battery()))
    }
}

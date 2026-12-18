//! Mehr-GX-Planung: Port des Folge-GX-Teils von Node `services/multi-gx/planning.js` @84694cce.
//!
//! Mit einer zweiten GX am selben Anschluss (`multiGx.enabled`, Beta-Kanal `dev`) plant DVhub mit beiden Akkus:
//! Kapazität und Lade-/Entladeleistung addiert ([`planning_cfg`]), Ladestand und Mindest-Ladestand nach Kapazität
//! gewichtet ([`planning_soc_pct`], [`planning_min_soc_pct`]), Akku-Leistung der Folge-GX für den Energiefluss
//! ([`follower_battery_for_flow`]).
//!
//! Der Sungrow-Zweig (Master + zweiter WR, `sungrowSystemLimits`, `sungrowSystemSoc`) braucht die Sungrow-Bausteine
//! aus dvhub-drivers, die dvhub-grid nicht einbinden darf: [`is_sungrow`] erkennt ihn, die Planung bleibt dann
//! unverändert (P04-24).

use dvhub_config::js::{num, prop, to_number, truthy};
use dvhub_control::peak_shaving::update_channel_of;
use dvhub_control::power_limits::get_power_limits;
use dvhub_types::js::to_fixed;
use serde_json::{Map, Value, json};

/// Node `finite` in planning.js (`v != null && v !== '' && Number.isFinite(Number(v))`).
pub(crate) fn finite(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) if s.is_empty() => false,
        x => to_number(x).is_finite(),
    }
}
use dvhub_config::js::to_number_or_zero as num0;
fn path<'a>(v: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().try_fold(v?, |acc, k| prop(Some(acc), k))
}

/// `betaGateOpen(cfg, 'multiGx')`: Laufzeit-Beta nur im Kanal `dev`.
pub fn multi_gx_gate_open(cfg: Option<&Value>) -> bool {
    update_channel_of(cfg) == "dev"
}

/// Sungrow-Anlage (Node `isSungrow`).
pub fn is_sungrow(state: &Value, cfg: Option<&Value>) -> bool {
    prop(cfg, "manufacturer") == Some(&json!("sungrow"))
        || path(cfg, &["identify", "kind"]) == Some(&json!("sungrow"))
        || path(Some(state), &["victron", "device", "vendor"]) == Some(&json!("sungrow"))
}

/// Folge-GX (Node `follower(ctx, cfg)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Follower {
    pub capacity_wh: f64,
    pub max_charge_w: f64,
    pub max_discharge_w: f64,
    pub soc_pct: f64,
    pub min_soc_pct: f64,
}

pub fn follower(state: &Value, cfg: Option<&Value>) -> Option<Follower> {
    let c = prop(cfg, "multiGx");
    let s = prop(Some(state), "multiGx");
    let capacity_wh = num0(prop(c, "batteryCapacityWh"));
    if prop(c, "enabled") != Some(&Value::Bool(true))
        || !multi_gx_gate_open(cfg)
        || !truthy(s)
        || prop(s, "online") != Some(&Value::Bool(true))
        || !finite(prop(s, "socPct"))
        || capacity_wh.is_nan()
        || capacity_wh <= 0.0
    {
        return None;
    }
    let min_soc_pct = if finite(prop(s, "minSocPct")) {
        to_number(prop(s, "minSocPct"))
    } else if finite(prop(c, "minSocPct")) {
        to_number(prop(c, "minSocPct"))
    } else {
        10.0
    };
    Some(Follower {
        capacity_wh,
        max_charge_w: num0(prop(c, "maxChargeW")),
        max_discharge_w: num0(prop(c, "maxDischargeW")),
        soc_pct: to_number(prop(s, "socPct")),
        min_soc_pct,
    })
}

fn primary_capacity_wh(cfg: Option<&Value>) -> f64 {
    let x = to_number(path(cfg, &["optimizer", "batteryCapacityWh"]));
    if x.is_nan() || x == 0.0 { 8000.0 } else { x }
}

/// Zweite GX eingetragen, aber nicht erreichbar (Node `secondGxMissing`).
pub fn second_gx_missing(state: &Value, cfg: Option<&Value>) -> bool {
    let c = prop(cfg, "multiGx");
    let host = prop(c, "host");
    let host = if truthy(host) { dvhub_config::js::to_js_string(host) } else { String::new() };
    if prop(c, "enabled") != Some(&Value::Bool(true)) || !multi_gx_gate_open(cfg) || host.trim().is_empty() {
        return false;
    }
    if to_number(prop(c, "batteryCapacityWh")).partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return false;
    }
    follower(state, cfg).is_none()
}

fn weighted(a: f64, cap_a: f64, b: f64, cap_b: f64) -> f64 {
    to_fixed((a * cap_a + b * cap_b) / (cap_a + cap_b), 1).parse().unwrap_or(f64::NAN)
}

fn obj(v: Option<&Value>) -> Map<String, Value> {
    v.and_then(Value::as_object).cloned().unwrap_or_default()
}

/// Planungs-Konfiguration mit beiden Akkus (Node `planningCfg`, Folge-GX-Zweig). Sungrow: unverändert (P04-24).
pub fn planning_cfg(state: &Value, cfg: &Value) -> Value {
    if is_sungrow(state, Some(cfg)) {
        return cfg.clone();
    }
    let Some(f) = follower(state, Some(cfg)) else { return cfg.clone() };
    let opt = obj(prop(Some(cfg), "optimizer"));
    let sp_v = path(Some(cfg), &["system", "power"]).filter(|v| truthy(Some(v)));
    let mut power = obj(sp_v);
    let inverter_w = get_power_limits(Some(cfg)).inverter_max_power_w.value;
    power.insert("inverterMaxPowerW".into(), num(inverter_w + f.max_charge_w.max(f.max_discharge_w)));
    for (k, add) in
        [("batteryCapacityWh", f.capacity_wh), ("batteryMaxChargeW", f.max_charge_w), ("batteryMaxDischargeDcW", f.max_discharge_w)]
    {
        if finite(prop(sp_v, k)) {
            power.insert(k.into(), num(to_number(prop(sp_v, k)) + add));
        }
    }
    let mut o = opt.clone();
    let or5000 = |k: &str| {
        let x = to_number(opt.get(k));
        if x.is_nan() || x == 0.0 { 5000.0 } else { x }
    };
    o.insert("batteryCapacityWh".into(), num(primary_capacity_wh(Some(cfg)) + f.capacity_wh));
    o.insert("maxChargeW".into(), num(or5000("maxChargeW") + f.max_charge_w));
    o.insert("maxDischargeW".into(), num(or5000("maxDischargeW") + f.max_discharge_w));
    let mut system = obj(prop(Some(cfg), "system"));
    system.insert("power".into(), Value::Object(power));
    let mut out = obj(Some(cfg));
    out.insert("optimizer".into(), Value::Object(o));
    out.insert("system".into(), Value::Object(system));
    Value::Object(out)
}

/// Ladestand beider Akkus nach Kapazität gewichtet (Node `planningSocPct`, Folge-GX-Zweig); `None` = Sungrow
/// (`SocHooks` aus `dvhub-sungrow`).
pub fn planning_soc_pct(state: &Value, cfg: Option<&Value>) -> Option<Value> {
    if is_sungrow(state, cfg) {
        return None;
    }
    let primary = path(Some(state), &["victron", "soc"]).cloned().unwrap_or(Value::Null);
    match follower(state, cfg) {
        Some(f) if finite(Some(&primary)) => {
            Some(num(weighted(to_number(Some(&primary)), primary_capacity_wh(cfg), f.soc_pct, f.capacity_wh)))
        }
        _ => Some(primary),
    }
}

/// Mindest-Ladestand beider Akkus (Node `planningMinSocPct`, Folge-GX-Zweig); `None` = Sungrow.
pub fn planning_min_soc_pct(state: &Value, cfg: Option<&Value>, primary_min_soc_pct: &Value) -> Option<Value> {
    if is_sungrow(state, cfg) {
        return None;
    }
    match follower(state, cfg) {
        Some(f) if finite(Some(primary_min_soc_pct)) => {
            Some(num(weighted(to_number(Some(primary_min_soc_pct)), primary_capacity_wh(cfg), f.min_soc_pct, f.capacity_wh)))
        }
        _ => Some(primary_min_soc_pct.clone()),
    }
}

/// Akku der Folge-GX für den Energiefluss (Node `followerBatteryForFlow`): `(batteryPowerW, socPct)` oder `None`
/// (keine Folge-GX, Wert fehlt oder älter als 20 s). `mono_age_ms` = Alter aus der Erzeuger-Marke, sonst Wanduhr.
pub fn follower_battery_for_flow(state: &Value, cfg: Option<&Value>, now_ms: f64, mono_age_ms: Option<f64>) -> Option<(f64, f64)> {
    let f = follower(state, cfg)?;
    let s = prop(Some(state), "multiGx");
    if !finite(prop(s, "batteryPowerW")) {
        return None;
    }
    let old = match mono_age_ms {
        Some(a) => a > 20_000.0,
        None => finite(prop(s, "updatedAt")) && now_ms - to_number(prop(s, "updatedAt")) > 20_000.0,
    };
    if old {
        return None;
    }
    Some((to_number(prop(s, "batteryPowerW")), f.soc_pct))
}

/// Node `finiteOrNull(v)` (energy-balance-battery.js).
fn finite_or_null(v: Option<&Value>) -> Option<f64> {
    finite(v).then(|| to_number(v))
}

/// Node `resolveEosMinSocPct(live, hardFloor)`: höchster gültiger Wert, sonst 5.
fn resolve_eos_min_soc_pct(live: Option<&Value>, hard_floor: Option<&Value>) -> f64 {
    [live, hard_floor].into_iter().filter_map(finite_or_null).reduce(f64::max).unwrap_or(5.0)
}

/// Planungs-Akku für die Leitstand-Kachel (Node `services/energy-balance-battery.js` `energyBalanceBattery(ctx)`) mit
/// der Folge-GX. `None` für Sungrow (Bodenteile und echter SoC kommen von `dvhub-sungrow`).
pub fn energy_balance_battery(state: &Value, cfg: &Value) -> Option<dvhub_core::ports::PlanningBattery> {
    if is_sungrow(state, Some(cfg)) {
        return None;
    }
    let victron = prop(Some(state), "victron");
    let main = finite_or_null(path(Some(cfg), &["optimizer", "batteryCapacityWh"]));
    let primary_min = resolve_eos_min_soc_pct(prop(victron, "minSocPct"), path(Some(cfg), &["optimizer", "hardFloorSocPct"]));
    let mut b = dvhub_core::ports::PlanningBattery::default();
    match main {
        Some(m) if m > 0.0 => {
            let pc = planning_cfg(state, cfg);
            b.capacity_wh = finite_or_null(path(Some(&pc), &["optimizer", "batteryCapacityWh"])).filter(|c| *c > 0.0);
            b.soc_pct = planning_soc_pct(state, Some(cfg)).and_then(|v| finite_or_null(Some(&v)));
            b.min_soc_pct = planning_min_soc_pct(state, Some(cfg), &num(primary_min)).and_then(|v| finite_or_null(Some(&v)));
        }
        _ => {
            b.soc_pct = finite_or_null(prop(victron, "soc"));
            b.min_soc_pct = Some(primary_min).filter(|x| x.is_finite());
        }
    }
    Some(b)
}

/// Lesesicht `ctx.ports.planning_battery` (`energyBalance.battery`): Zustand aus den Scheiben, Konfig wirksam.
pub struct PlanningView(pub dvhub_core::Ctx);

impl dvhub_core::ports::PlanningBatteryView for PlanningView {
    fn planning_battery(&self) -> Option<dvhub_core::ports::PlanningBattery> {
        let cfg = self.0.config.current().effective_config.clone();
        energy_balance_battery(&crate::netz::node_state(&self.0), &cfg)
    }
}

//! Kleine Börsenautomatik – Regeln erzeugen und anwenden (Node `market-automation-builder.js` @84694cce).
//!
//! Reine Funktionen über Node-förmige Werte: `cfg` (wirksame Konfig), `state` (`victron`, `epex.data`,
//! `forecast.{pv,load}`, `optimizer.eosWaiting`, `schedule.rules`, `schedule.smallMarketAutomation`) und die
//! freigegebene Wechselrichter-Kennlinie. [`replan_now`] ändert `state.schedule` wie Node und meldet, ob gespeichert
//! werden muss (`persistConfig`) und was ins Protokoll gehört. Belegt durch `tests/builder_vectors.rs`.
//!
//! Unterschiede zu Node (P18-2/-3/-4): MILP exakt per dynamischer Programmierung statt HiGHS (bei gleichem Zielwert ggf. andere Wahl),
//! Sonnenzeiten gerechnet statt aus der Datei, kein Warten auf das Laden des Lösers (darum kein `pendingForce`).

use crate::milp::{self, SlotBudget};
use crate::small_market_automation::{
    self as sma, ChainEntry, Plan, SLOT_DURATION_HOURS, berlin_parts, build_automation_rule_chain, build_chain_variants, chain_raw,
    compute_energy_based_slot_allocation, date_parse, expand_chain_slots, n,
};
use crate::sun_times::SunTimesCache;
use dvhub_config::js::{to_number, truthy};
use dvhub_types::js::math_round;
use dvhub_types::tz::{berlin_offset_ms, iso_string, local_date_berlin};
use serde_json::{Map, Value, json};

pub const SMALL_MARKET_AUTOMATION_SOURCE: &str = "small_market_automation";
pub const SMALL_MARKET_AUTOMATION_DISPLAY_TONE: &str = "yellow";
pub const SMA_ID_PREFIX: &str = "sma-";
pub const SLOT_DURATION_MS: f64 = 900_000.0;
pub const VICTRON_MIN_SOC_FALLBACK_PCT: f64 = 5.0;
pub const FORECAST_SAFETY_MARGIN_DEFAULT_KWH: f64 = 1.5;

/// Ein Protokolleintrag (`pushLog(event, details)`).
pub type Log = (String, Value);

fn get<'a>(v: Option<&'a Value>, k: &str) -> Option<&'a Value> {
    v.and_then(|o| o.get(k))
}

fn path<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().try_fold(v, |cur, k| cur.get(*k))
}

/// `x ?? y` (null/undefined → y).
fn nn<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    a.filter(|v| !v.is_null()).or(b)
}

/// `v != null`.
fn present(v: Option<&Value>) -> bool {
    v.is_some_and(|x| !x.is_null())
}

/// JS `a > 0` mit ToNumber.
fn gt0(v: Option<&Value>) -> bool {
    to_number(v) > 0.0
}

fn jmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}

/// Objekt aus Paaren; `None` = Schlüssel fehlt (`undefined`).
fn obj(pairs: &[(&str, Option<Value>)]) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        if let Some(v) = v {
            m.insert((*k).into(), v.clone());
        }
    }
    Value::Object(m)
}

/// JS strikte Gleichheit für JSON-Werte (Zahlen numerisch).
fn strict_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        (Some(x), Some(y)) if !x.is_object() && !x.is_array() => x == y,
        _ => false,
    }
}

// --- Exporte (Hilfen) -----------------------------------------------------------------------------------------

/// Node `measuredDischargeEfficiencyPct(cfg, curve)`.
pub fn measured_discharge_efficiency_pct(cfg: &Value, curve: Option<&Value>) -> Option<f64> {
    let eta = to_number(get(curve, "referenceEta"));
    if !eta.is_finite() || eta <= 0.0 || eta > 1.0 {
        return None;
    }
    let rt = to_number(path(cfg, &["optimizer", "roundTripEfficiency"]));
    let battery = if rt.is_finite() && rt > 0.0 && rt <= 1.0 { rt.sqrt() } else { 0.94 };
    Some(math_round(battery * eta * 1000.0) / 10.0)
}

/// Node `resolvePlantBattery(cfg, curve)` → (capacityKwh, maxDischargeW, efficiencyPct).
pub fn resolve_plant_battery(cfg: &Value, curve: Option<&Value>) -> (Option<f64>, Option<f64>, Option<f64>) {
    let opt = cfg.get("optimizer").filter(|o| truthy(Some(o)));
    let cap = to_number(get(opt, "batteryCapacityWh"));
    let powers: Vec<f64> = [get(opt, "maxDischargeW"), get(opt, "inverterMaxPowerW")]
        .iter()
        .map(|v| to_number(*v).abs())
        .filter(|w| w.is_finite() && *w > 0.0)
        .collect();
    (
        (cap.is_finite() && cap > 0.0).then(|| math_round(cap / 10.0) / 100.0),
        powers.iter().copied().reduce(f64::min),
        measured_discharge_efficiency_pct(cfg, curve),
    )
}

/// `resolvePlantBattery` in Node-Form.
pub fn plant_battery_value(cfg: &Value, curve: Option<&Value>) -> Value {
    let (c, m, e) = resolve_plant_battery(cfg, curve);
    json!({"capacityKwh": c.map_or(Value::Null, n), "maxDischargeW": m.map_or(Value::Null, n), "efficiencyPct": e.map_or(Value::Null, n)})
}

/// Node `withPlantBattery(automationConfig, cfg, curve)`.
pub fn with_plant_battery(ac: Option<&Value>, cfg: &Value, curve: Option<&Value>) -> Option<Value> {
    let ac = ac?;
    if !truthy(Some(ac)) {
        return Some(ac.clone());
    }
    let (c, m, e) = resolve_plant_battery(cfg, curve);
    let mut out = match ac {
        Value::Object(o) => o.clone(),
        _ => Map::new(),
    };
    if let Some(c) = c {
        out.insert("batteryCapacityKwh".into(), n(c));
    }
    if let Some(m) = m {
        out.insert("maxDischargeW".into(), n(-m));
    }
    if let Some(e) = e {
        out.insert("inverterEfficiencyPct".into(), n(e));
    }
    Some(Value::Object(out))
}

/// Node `isEosFallbackActive(cfg, state)`.
pub fn is_eos_fallback_active(cfg: &Value, state: &Value) -> bool {
    path(cfg, &["optimizer", "enabled"]) == Some(&Value::Bool(true))
        && path(cfg, &["optimizer", "eosFallbackSma"]) != Some(&Value::Bool(false))
        && path(state, &["optimizer", "eosWaiting"]) == Some(&Value::Bool(true))
}

/// Node `resolveForecastSafetyMarginKwh(automationConfig)`.
pub fn resolve_forecast_safety_margin_kwh(ac: Option<&Value>) -> f64 {
    let raw = get(ac, "forecastSafetyMarginKwh");
    let v = to_number(raw);
    if matches!(raw, None | Some(Value::Null)) || raw == Some(&json!("")) || !v.is_finite() || v < 0.0 {
        return FORECAST_SAFETY_MARGIN_DEFAULT_KWH;
    }
    v.min(100.0)
}

/// Node `isSmallMarketAutomationRule(rule)`.
pub fn is_small_market_automation_rule(rule: &Value) -> bool {
    if !rule.is_object() && !rule.is_array() {
        return false;
    }
    rule.get("source").and_then(Value::as_str) == Some(SMALL_MARKET_AUTOMATION_SOURCE)
        || rule.get("id").and_then(Value::as_str).is_some_and(|id| id.starts_with(SMA_ID_PREFIX))
}

/// `pvAdjustedKwh(kwh, maxDischargeW, pvFeedInW)`.
fn pv_adjusted_kwh(kwh: Option<f64>, max_discharge_w: Option<&Value>, pv: f64) -> Option<f64> {
    let k = kwh?;
    if pv == 0.0 || pv.is_nan() || pv <= 0.0 || k <= 0.0 || !truthy(max_discharge_w) {
        return Some(k);
    }
    let max_abs = to_number(max_discharge_w).abs();
    let drain = jmax(1.0, max_abs - pv);
    if drain >= max_abs {
        return Some(k);
    }
    Some(math_round(k * (max_abs / drain) * 100.0) / 100.0)
}

/// Node `buildNeedsRegeneration({...})`.
pub fn build_needs_regeneration(
    run_date: &str,
    last_state: Option<&Value>,
    price_slot_count: usize,
    current_soc_pct: Option<&Value>,
    previous_rule_count: usize,
    battery_capacity_kwh: Option<&Value>,
    plan_is_locked: bool,
) -> bool {
    let last_count = get(last_state, "lastPriceSlotCount").filter(|v| truthy(Some(v)));
    let price_changed = !strict_eq(Some(&json!(price_slot_count)), Some(last_count.unwrap_or(&json!(0))));
    let last_soc = get(last_state, "lastSocPct");
    let soc_changed = !plan_is_locked
        && gt0(battery_capacity_kwh)
        && present(current_soc_pct)
        && present(last_soc)
        && (to_number(current_soc_pct) - to_number(last_soc)).abs() >= 5.0;
    let last_run = get(last_state, "lastRunDate");
    let never = !truthy(last_run) || last_run.and_then(Value::as_str) != Some(run_date);
    let missing = previous_rule_count == 0 && get(last_state, "lastOutcome").and_then(Value::as_str) != Some("no_slots");
    never || missing || price_changed || soc_changed
}

/// `effectiveInverterCurve(cfg, curve)` (calibrator.js).
pub fn effective_inverter_curve<'a>(cfg: &Value, curve: Option<&'a Value>) -> Option<&'a Value> {
    if path(cfg, &["optimizer", "inverterEfficiencyAuto"]) == Some(&Value::Bool(false)) {
        return None;
    }
    let c = curve.filter(|c| truthy(Some(c)))?;
    if c.get("status").and_then(Value::as_str) != Some("ok") || c.get("points").and_then(Value::as_array).is_none_or(|p| p.len() < 2) {
        return None;
    }
    Some(c)
}

/// `new Date(x).getTime()`.
fn date_value(v: &Value) -> f64 {
    let t = match v {
        Value::String(s) => date_parse(s),
        other => to_number(Some(other)),
    };
    if t.is_finite() && t.abs() <= dvhub_types::tz::JS_TIME_MAX { t.trunc() } else { f64::NAN }
}

/// `normalizeForecastRows(rows, baselineConfidence, slotMin)`.
pub fn normalize_forecast_rows(rows: Option<&Value>, baseline: Option<&Value>, slot_min: f64) -> Value {
    let Some(rows) = rows.and_then(Value::as_array) else { return json!([]) };
    let slot_ms = slot_min * 60_000.0;
    let out: Vec<Value> = rows
        .iter()
        .filter_map(|row| {
            let start = if truthy(row.get("ts")) {
                date_value(&row["ts"])
            } else if truthy(row.get("ts_utc")) {
                date_value(&row["ts_utc"])
            } else {
                f64::NAN
            };
            if !start.is_finite() {
                return None;
            }
            let p = nn(nn(row.get("powerW"), row.get("power_w")), row.get("expected_w"));
            let c = nn(row.get("confidence"), baseline);
            Some(json!({
                "start": iso_string(start),
                "end": iso_string(start + slot_ms),
                "powerW": n(to_number(Some(p.unwrap_or(&json!(0))))),
                "confidence": n(to_number(Some(c.unwrap_or(&json!(0.3))))),
            }))
        })
        .collect();
    Value::Array(out)
}

/// `formatLocalHHMM(date, 'Europe/Berlin')`.
pub fn format_local_hhmm(ms: f64) -> String {
    berlin_parts(ms).map_or_else(|| "00:00".into(), |(_, _, _, h, m)| format!("{h:02}:{m:02}"))
}

// --- Regeln bauen ---------------------------------------------------------------------------------------------

/// Umgebung eines Laufs.
pub struct Env<'a> {
    pub cfg: &'a Value,
    pub state: &'a Value,
    /// Rohe Kennlinie (`ctx.inverterCurve.get()`), `effectiveInverterCurve` wird hier angewandt.
    pub curve: Option<&'a Value>,
}

impl Env<'_> {
    fn curve(&self) -> Option<&Value> {
        effective_inverter_curve(self.cfg, self.curve)
    }
    fn victron(&self, k: &str) -> Option<&Value> {
        path(self.state, &["victron", k])
    }
    fn global_min(&self) -> Value {
        nn(self.victron("minSocPct"), None).cloned().unwrap_or(json!(VICTRON_MIN_SOC_FALLBACK_PCT))
    }
}

/// Ergebnis von `buildRulesSync`: Regeln + `_planMeta` (fehlt bei frühem Ende).
pub struct Built {
    pub rules: Vec<Value>,
    pub meta: Option<Value>,
}

fn available_energy(cap: Option<&Value>, soc: Option<&Value>, min: Option<Value>, eff: Option<&Value>) -> Option<f64> {
    sma::compute_available_energy_kwh(&obj(&[
        ("batteryCapacityKwh", cap.cloned()),
        ("currentSocPct", soc.cloned()),
        ("minSocPct", min),
        ("inverterEfficiencyPct", eff.cloned()),
    ]))
}

fn dyn_min(automation_min: Option<&Value>, global: &Value, sunset: f64, sunrise: f64, now: f64) -> f64 {
    sma::compute_dynamic_automation_min_soc_pct(automation_min, Some(global), Some(&n(sunset)), Some(&n(sunrise)), Some(&json!(now)))
}

/// `computeDefaultDischargeSlots(automationConfig, availableEnergyKwh)`.
fn default_discharge_slots(ac: &Value, kwh: Option<f64>) -> Value {
    let max_w = ac.get("maxDischargeW");
    if let Some(k) = kwh.filter(|k| *k > 0.0)
        && truthy(max_w)
    {
        let (_, _, total) = compute_energy_based_slot_allocation(Some(&n(k)), max_w, SLOT_DURATION_HOURS);
        let cap = ac.get("targetSlotCount");
        return if present(cap) && gt0(cap) {
            let c = to_number(cap);
            n(if c.is_nan() { f64::NAN } else { total.min(c) })
        } else {
            n(total)
        };
    }
    match ac.get("targetSlotCount") {
        Some(v) if truthy(Some(v)) => v.clone(),
        _ => json!(4),
    }
}

fn default_stage(ac: &Value, slots: Value) -> Value {
    obj(&[("dischargeW", ac.get("maxDischargeW").cloned()), ("dischargeSlots", Some(slots)), ("cooldownSlots", Some(json!(0)))])
}

fn has_stages(ac: &Value) -> bool {
    ac.get("stages").and_then(Value::as_array).is_some_and(|s| !s.is_empty())
}

/// Node `buildRulesSync({now, automationConfig, priceSlots, occupiedRules, sunTimesCache})` mit geladenem Löser.
pub fn build_rules_sync(
    env: &Env,
    now: f64,
    automation_config: Option<&Value>,
    price_slots: Option<&Value>,
    occupied_rules: &[Value],
    sun: Option<&SunTimesCache>,
    logs: &mut Vec<Log>,
) -> Built {
    let empty = Built { rules: Vec::new(), meta: None };
    let ac = with_plant_battery(automation_config, env.cfg, env.curve()).unwrap_or(Value::Null);
    let Some(sun) = sun else { return empty };
    if !truthy(ac.get("enabled")) {
        return empty;
    }
    let (bounds, date_str, free) = collect_free_slots(now, &ac, price_slots, occupied_rules);
    let free_v = Value::Array(free.clone());

    let cap = ac.get("batteryCapacityKwh");
    let soc = env.victron("soc");
    let raw_pv = jmax(0.0, to_number(Some(nn(nn(env.victron("pvTotalW"), env.victron("pvPowerW")), None).unwrap_or(&json!(0)))));
    let global_min = env.global_min();

    let forecast_reserve = forecast_reserve_for(env, &ac, now, soc, cap, &global_min);
    let base_min: Value = nn(get(forecast_reserve.as_ref(), "effectiveMinSocPct"), ac.get("minSocPct"))
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or(json!(30));

    if get(forecast_reserve.as_ref(), "hoardingActive") == Some(&Value::Bool(true)) {
        return Built {
            rules: Vec::new(),
            meta: Some(
                json!({"availableEnergyKwh": 0, "effectiveMinSocPct": base_min, "pvFeedInW": 0, "sunriseTs": null, "sunsetTs": null,
                "forecastReserve": forecast_reserve}),
            ),
        };
    }

    let (budgets, sunset, sunrise) = sun_budgets(sun, &ac, &free, now, bounds, cap, soc, &base_min, &global_min);
    let (mut available, mut effective_min) = available_and_min(&ac, cap, soc, &budgets, &base_min, &global_min, sunset, sunrise);
    if available.is_some_and(|a| a <= 0.0) {
        return empty;
    }
    let pv_feed_in = match sunset {
        Some(s) if s != 0.0 && now < s - 3_600_000.0 => raw_pv,
        _ => 0.0,
    };
    let max_w = ac.get("maxDischargeW");
    let for_planning = pv_adjusted_kwh(available, max_w, pv_feed_in);
    let mut plan = pick_plan(&ac, max_w, &free_v, available, for_planning, &budgets);

    // Restenergie in einem Teil-Slot
    let max_abs = to_number(Some(nn(max_w, None).unwrap_or(&json!(0)))).abs();
    add_partial_slot(&mut plan, &free, available, max_abs);
    let mut rules = plan_rules(&plan, &free, &ac, &global_min, sunset, sunrise, max_w, &date_str);
    trim_to_budget(
        env,
        &mut rules,
        &ac,
        BatteryWindow { cap, soc, base_min: &base_min, global_min: &global_min, sunset, sunrise },
        max_abs,
        &mut effective_min,
        &mut available,
        logs,
    );
    Built {
        rules,
        meta: Some(json!({
            "availableEnergyKwh": available.map_or(Value::Null, n),
            "effectiveMinSocPct": effective_min,
            "pvFeedInW": n(pv_feed_in),
            "sunriseTs": sunrise.map_or(Value::Null, n),
            "sunsetTs": sunset.map_or(Value::Null, n),
            "forecastReserve": forecast_reserve.unwrap_or(Value::Null),
        })),
    }
}

/// Preisslots der Suchperiode ohne belegte Zeiten (Teil von `build_rules_sync`): Grenzen, Tagesdatum, freie Slots.
fn collect_free_slots(
    now: f64,
    ac: &Value,
    price_slots: Option<&Value>,
    occupied_rules: &[Value],
) -> (Option<sma::PeriodBounds>, String, Vec<Value>) {
    let (sws, swe) = (ac.get("searchWindowStart"), ac.get("searchWindowEnd"));
    let bounds = sma::compute_next_period_bounds(Some(&json!(now)), sws, swe);
    let filtered: Vec<Value> = sma::filter_slots_by_time_window(price_slots, sws, swe)
        .into_iter()
        .filter(|slot| {
            let ts = to_number(slot.get("ts"));
            if ts < now {
                return false;
            }
            match bounds {
                Some(b) => ts >= b.start_ts && ts < b.end_ts,
                None => true,
            }
        })
        .collect();
    let date_str = local_date_berlin(now).unwrap_or_default();
    let noon = date_parse(&format!("{date_str}T12:00:00Z"));
    let off = if noon.is_finite() { berlin_offset_ms(noon as i64) } else { 0 };
    let tz_suffix = format!("{}{:02}:{:02}", if off >= 0 { '+' } else { '-' }, off.abs() / 3_600_000, (off.abs() % 3_600_000) / 60_000);
    let hhmm = |v: Option<&Value>| match v {
        Some(x) if truthy(Some(x)) => dvhub_config::js::to_js_string(Some(x)),
        _ => "00:00".into(),
    };
    let windows: Vec<Value> = occupied_rules
        .iter()
        .filter(|r| !is_small_market_automation_rule(r) && r.get("enabled") != Some(&Value::Bool(false)))
        .map(|r| {
            let s = date_parse(&format!("{date_str}T{}:00{tz_suffix}", hhmm(r.get("start"))));
            let e = date_parse(&format!("{date_str}T{}:00{tz_suffix}", hhmm(r.get("end"))));
            (s, e)
        })
        .filter(|(s, e)| s.is_finite() && e.is_finite())
        .map(|(s, e)| json!({"startTs": n(s), "endTs": n(e)}))
        .collect();
    let free = sma::filter_free_automation_slots(Some(&Value::Array(filtered)), &windows);
    (bounds, date_str, free)
}

/// Prognose-Reserve (`computeForecastReserveSocPct`), nur bei `forecastAware`.
fn forecast_reserve_for(env: &Env, ac: &Value, now: f64, soc: Option<&Value>, cap: Option<&Value>, global_min: &Value) -> Option<Value> {
    if truthy(ac.get("forecastAware")) {
        let fc = |k: &str| path(env.state, &["forecast", k]);
        let a = obj(&[
            ("pvSlots", Some(normalize_forecast_rows(get(fc("pv"), "data"), get(fc("pv"), "confidence"), 15.0))),
            ("loadSlots", Some(normalize_forecast_rows(get(fc("load"), "data"), get(fc("load"), "confidence"), 60.0))),
            ("nowTs", Some(json!(now))),
            ("horizonHours", Some(json!(24))),
            ("currentSocPct", soc.cloned()),
            ("batteryCapacityKwh", cap.cloned()),
            ("configuredMinSocPct", ac.get("minSocPct").cloned()),
            ("globalMinSocPct", Some(global_min.clone())),
            ("safetyMarginKwh", Some(n(resolve_forecast_safety_margin_kwh(Some(ac))))),
            ("confidenceThreshold", Some(json!(0.25))),
        ]);
        Some(sma::compute_forecast_reserve_soc_pct(&a))
    } else {
        None
    }
}

/// Sonnenauf-/-untergang und Energiebudget je freiem Slot.
fn sun_budgets(
    sun: &SunTimesCache,
    ac: &Value,
    free: &[Value],
    now: f64,
    bounds: Option<sma::PeriodBounds>,
    cap: Option<&Value>,
    soc: Option<&Value>,
    base_min: &Value,
    global_min: &Value,
) -> (Option<Vec<SlotBudget>>, Option<f64>, Option<f64>) {
    let mut budgets: Option<Vec<SlotBudget>> = None;
    let mut sunset: Option<f64> = None;
    let mut sunrise: Option<f64> = None;
    if !free.is_empty() {
        let day = |t: f64| local_date_berlin(t).and_then(|d| sun.read(&d));
        let ms = |s: &Option<String>| s.as_deref().map(date_parse);
        let today = day(now);
        let prev = day(now - 86_400_000.0);
        let next = day(now + 86_400_000.0);
        let today_rise = today.as_ref().and_then(|d| ms(&d.sunrise));
        let today_set = today.as_ref().and_then(|d| ms(&d.sunset));
        let prev_set = prev.as_ref().and_then(|d| ms(&d.sunset));
        let tomorrow_rise = next.as_ref().and_then(|d| ms(&d.sunrise));
        let tail = bounds.is_some() && today_rise.is_some_and(|r| bounds.is_some_and(|b| b.end_ts <= r + 3.0 * 3_600_000.0));
        if let Some(r) = today_rise.filter(|r| now < *r || tail) {
            sunrise = Some(r);
            sunset = Some(prev_set.unwrap_or(r - 12.0 * 3_600_000.0));
        } else if let (Some(s), Some(r)) = (today_set, tomorrow_rise) {
            sunset = Some(s);
            sunrise = Some(r);
        }
        if gt0(cap)
            && present(soc)
            && let (Some(ss), Some(sr)) = (sunset, sunrise)
        {
            let mut ts: Vec<f64> = free
                .iter()
                .map(|s| {
                    let t = to_number(s.get("ts"));
                    if t.is_nan() || t == 0.0 { 0.0 } else { t }
                })
                .collect();
            ts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            budgets = Some(
                ts.into_iter()
                    .map(|t| {
                        let dm = dyn_min(Some(base_min), global_min, ss, sr, t);
                        SlotBudget { ts: t, budget_kwh: available_energy(cap, soc, Some(n(dm)), ac.get("inverterEfficiencyPct")) }
                    })
                    .collect(),
            );
        }
    }
    (budgets, sunset, sunrise)
}

/// Verfügbare Energie und wirksamer Mindest-SoC.
fn available_and_min(
    ac: &Value,
    cap: Option<&Value>,
    soc: Option<&Value>,
    budgets: &Option<Vec<SlotBudget>>,
    base_min: &Value,
    global_min: &Value,
    sunset: Option<f64>,
    sunrise: Option<f64>,
) -> (Option<f64>, Value) {
    let mut available: Option<f64> = None;
    let mut effective_min: Value = base_min.clone();
    if gt0(cap) && present(soc) {
        match budgets.as_ref().filter(|b| !b.is_empty()) {
            Some(b) => {
                available = b[b.len() - 1].budget_kwh;
                let last = b.iter().map(|x| x.ts).fold(f64::NEG_INFINITY, f64::max);
                let (ss, sr) = (sunset.unwrap_or(f64::NAN), sunrise.unwrap_or(f64::NAN));
                effective_min = n(math_round(dyn_min(Some(base_min), global_min, ss, sr, last) * 10.0) / 10.0);
            }
            None => available = available_energy(cap, soc, Some(base_min.clone()), ac.get("inverterEfficiencyPct")),
        }
    }
    (available, effective_min)
}

/// Plan wählen: MILP oder gierig (Ketten-Varianten, Mehrblock).
fn pick_plan(
    ac: &Value,
    max_w: Option<&Value>,
    free_v: &Value,
    available: Option<f64>,
    for_planning: Option<f64>,
    budgets: &Option<Vec<SlotBudget>>,
) -> Plan {
    let empty_arr = json!([]);
    let stages_v: Value = if has_stages(ac) {
        ac["stages"].clone()
    } else {
        Value::Array(vec![default_stage(ac, default_discharge_slots(ac, for_planning))])
    };
    let mut variants: Vec<Vec<ChainEntry>> = build_chain_variants(max_w, Some(&stages_v), for_planning, SLOT_DURATION_HOURS);
    if variants.is_empty() && !available.is_some_and(|a| a > 0.0) {
        let st = if has_stages(ac) {
            ac["stages"].clone()
        } else {
            Value::Array(vec![default_stage(ac, default_discharge_slots(ac, available))])
        };
        let fb = build_automation_rule_chain(max_w, Some(&st));
        if !fb.is_empty() {
            variants.push(fb);
        }
    }

    let engine = match ac.get("engine") {
        Some(v) if truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
        _ => "greedy".into(),
    };
    let mut plan: Option<Plan> = None;
    if engine == "milp" {
        let milp_stages = if has_stages(ac) { ac["stages"].clone() } else { Value::Array(vec![default_stage(ac, json!(1))]) };
        let p = milp::pick_milp_plan(
            Some(free_v),
            Some(&milp_stages),
            max_w,
            available,
            budgets.as_deref(),
            SLOT_DURATION_MS,
            SLOT_DURATION_HOURS,
        );
        if p.total_revenue_ct > 0.0 && !p.selected.is_empty() {
            plan = Some(p);
        }
    }
    plan.unwrap_or_else(|| {
        let opts: Vec<Value> = variants.iter().map(|c| chain_raw(c)).collect();
        let single = sma::pick_best_automation_plan(Some(free_v), &opts, SLOT_DURATION_MS);
        let st = ac.get("stages").filter(|s| s.is_array()).unwrap_or(&empty_arr);
        let multi = sma::pick_multi_block_plan(Some(free_v), Some(st), max_w, for_planning, SLOT_DURATION_MS, SLOT_DURATION_HOURS);
        let mut p = if multi.total_revenue_ct > single.total_revenue_ct { multi } else { single };
        p.engine = Some("greedy".into());
        p
    })
}

/// Restenergie in einem Teil-Slot unterbringen (Node-Zweig „Restenergie“).
fn add_partial_slot(plan: &mut Plan, free: &[Value], available: Option<f64>, max_abs: f64) {
    if max_abs > 0.0
        && let Some(avail) = available.filter(|a| *a > 0.0)
        && !plan.selected.is_empty()
    {
        let exp = expand_chain_slots(Some(&chain_raw(&plan.chain)));
        let used = plan.selected.iter().enumerate().fold(0.0, |s, (i, _)| {
            let pw = exp.get(i).copied().filter(|p| p.is_finite()).unwrap_or(max_abs).abs();
            s + (pw / 1000.0) * SLOT_DURATION_HOURS
        });
        let rem = jmax(0.0, avail - used);
        let partial = if rem > 0.0 { math_round((rem / SLOT_DURATION_HOURS) * 1000.0) } else { 0.0 };
        if partial >= 500.0 {
            let sel: Vec<f64> = plan.selected.iter().map(|t| to_number(Some(t))).collect();
            let last = sel.iter().copied().fold(f64::NEG_INFINITY, |m, x| if m.is_nan() || x.is_nan() { f64::NAN } else { m.max(x) });
            let mut best: Option<&Value> = None;
            let mut best_ct = f64::NEG_INFINITY;
            for s in free {
                let ts = to_number(s.get("ts"));
                if sel.iter().any(|x| *x == ts || (x.is_nan() && ts.is_nan())) || ts <= last {
                    continue;
                }
                let ct = match nn(s.get("ct_kwh"), None) {
                    Some(v) => to_number(Some(v)),
                    None => f64::NEG_INFINITY,
                };
                if ct > best_ct {
                    best_ct = ct;
                    best = Some(s);
                }
            }
            if let Some(b) = best
                && (partial / 1000.0) * SLOT_DURATION_HOURS * best_ct > 0.0
            {
                plan.selected.push(n(to_number(b.get("ts"))));
                plan.chain.push(ChainEntry { power_w: -partial, slots: 1.0 });
            }
        }
    }
}

/// Regeln (`gridSetpointW`) aus den gewählten Slots des Plans.
fn plan_rules(
    plan: &Plan,
    free: &[Value],
    ac: &Value,
    global_min: &Value,
    sunset: Option<f64>,
    sunrise: Option<f64>,
    max_w: Option<&Value>,
    date_str: &str,
) -> Vec<Value> {
    let expanded = expand_chain_slots(Some(&chain_raw(&plan.chain)));
    plan.selected
        .iter()
        .enumerate()
        .filter_map(|(index, slot_ts)| {
            let want = to_number(Some(slot_ts));
            let slot = free.iter().find(|e| to_number(e.get("ts")) == want)?;
            let ts = to_number(slot.get("ts"));
            let floor = match (sunset, sunrise) {
                (Some(ss), Some(sr)) => {
                    let am = nn(ac.get("minSocPct"), None).cloned().unwrap_or(json!(30));
                    Some(n(math_round(dyn_min(Some(&am), global_min, ss, sr, ts) * 10.0) / 10.0))
                }
                _ => None,
            };
            let value = match expanded.get(index) {
                Some(p) => *p,
                None => to_number(Some(nn(max_w, None).unwrap_or(&json!(-40)))),
            };
            Some(obj(&[
                ("id", Some(json!(format!("sma-{}-{}", dvhub_config::js::to_js_string(Some(slot_ts)), index + 1)))),
                ("enabled", Some(json!(true))),
                ("target", Some(json!("gridSetpointW"))),
                ("start", Some(json!(format_local_hhmm(ts)))),
                ("end", Some(json!(format_local_hhmm(ts + SLOT_DURATION_MS)))),
                ("value", Some(n(value))),
                ("activeDate", Some(json!(date_str))),
                ("slotTs", Some(n(ts))),
                ("slotEndTs", Some(n(ts + SLOT_DURATION_MS))),
                ("source", Some(json!(SMALL_MARKET_AUTOMATION_SOURCE))),
                ("autoManaged", Some(json!(true))),
                ("displayTone", Some(json!(SMALL_MARKET_AUTOMATION_DISPLAY_TONE))),
                ("stopSocPct", floor),
            ]))
        })
        .collect()
}

/// Batteriegrößen und Sonnenfenster, die `build_rules_sync` an `trim_to_budget` weitergibt (Parameter gebündelt).
#[derive(Clone, Copy)]
struct BatteryWindow<'a> {
    cap: Option<&'a Value>,
    soc: Option<&'a Value>,
    base_min: &'a Value,
    global_min: &'a Value,
    sunset: Option<f64>,
    sunrise: Option<f64>,
}

/// Nachrechnung am letzten gewählten Slot; zu viel geplante Slots kürzen (Protokoll `sma_plan_trimmed_to_budget`).
fn trim_to_budget(
    env: &Env,
    rules: &mut Vec<Value>,
    ac: &Value,
    bat: BatteryWindow,
    max_abs: f64,
    effective_min: &mut Value,
    available: &mut Option<f64>,
    logs: &mut Vec<Log>,
) {
    let BatteryWindow { cap, soc, base_min, global_min, sunset, sunrise } = bat;
    if !rules.is_empty()
        && gt0(cap)
        && present(soc)
        && let (Some(ss), Some(sr)) = (sunset, sunrise)
    {
        let last = rules.iter().map(|r| {
            let t = to_number(r.get("slotTs"));
            if t.is_nan() { 0.0 } else { t }
        });
        let last = last.fold(f64::NEG_INFINITY, f64::max);
        let dm = dyn_min(Some(base_min), global_min, ss, sr, last);
        *effective_min = n(math_round(dm * 10.0) / 10.0);
        let budget = available_energy(cap, soc, Some(n(dm)), ac.get("inverterEfficiencyPct"));
        *available = budget;
        let b = budget.unwrap_or(0.0);
        let slot_energy = (max_abs / 1000.0) * SLOT_DURATION_HOURS;
        let e_of = |r: &Value| {
            let w = to_number(r.get("value"));
            (if w.is_nan() { 0.0 } else { w.abs() } / 1000.0) * SLOT_DURATION_HOURS
        };
        let mut total = rules.iter().fold(0.0, |s, r| s + e_of(r));
        if total > b + 0.001 && slot_energy > 0.0 {
            let epex = path(env.state, &["epex", "data"]).and_then(Value::as_array).cloned().unwrap_or_default();
            let price = |r: &Value| {
                let want = to_number(r.get("slotTs"));
                let slot = epex.iter().find(|s| to_number(s.get("ts")) == want);
                to_number(Some(nn(get(slot, "ct_kwh"), None).unwrap_or(&json!(0))))
            };
            let mut sorted: Vec<&Value> = rules.iter().collect();
            sorted.sort_by(|a, b| {
                let d = price(a) - price(b);
                if d < 0.0 {
                    std::cmp::Ordering::Less
                } else if d > 0.0 {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            });
            let mut drop: Vec<Value> = Vec::new();
            for r in sorted {
                if total <= b + 0.001 {
                    break;
                }
                drop.push(r["id"].clone());
                total -= e_of(r);
            }
            let before = rules.len();
            rules.retain(|r| !drop.contains(&r["id"]));
            logs.push((
                "sma_plan_trimmed_to_budget".into(),
                json!({"droppedCount": before - rules.len(), "budgetKwh": n(math_round(b * 100.0) / 100.0),
                    "finalEnergyKwh": n(math_round(total * 100.0) / 100.0), "effectiveMinSocPct": *effective_min}),
            ));
        }
    }
}

// --- Neu planen und anwenden ----------------------------------------------------------------------------------

/// Ergebnis von [`replan_now`].
#[derive(Debug, Default, PartialEq)]
pub struct Replanned {
    /// `ctx.persistConfig()` aufgerufen (Regeln geändert bzw. Plan angewandt).
    pub persist: bool,
    /// `state.schedule.rules` neu gesetzt.
    pub rules_changed: bool,
    pub logs: Vec<Log>,
}

fn sched_mut(state: &mut Value) -> &mut Map<String, Value> {
    if !state.is_object() {
        *state = json!({});
    }
    let m = state.as_object_mut().expect("Objekt");
    let s = m.entry("schedule").or_insert_with(|| json!({}));
    if !s.is_object() {
        *s = json!({});
    }
    s.as_object_mut().expect("Objekt")
}

/// Node `replanNow({now, force}, solver)`: Sperre prüfen, rechnen, eigene Regeln tauschen – auf `state.schedule`.
pub fn replan_now(cfg: &Value, state: &mut Value, curve: Option<&Value>, now: f64, force: bool) -> Replanned {
    let mut out = Replanned::default();
    let eff_curve = effective_inverter_curve(cfg, curve);
    let mut ac = with_plant_battery(path(cfg, &["schedule", "smallMarketAutomation"]), cfg, eff_curve);
    let eos_fallback = is_eos_fallback_active(cfg, state);
    if eos_fallback && let Some(a) = ac.as_mut().filter(|a| truthy(Some(a)) && !truthy(a.get("enabled"))) {
        let mut m = a.as_object().cloned().unwrap_or_default();
        m.insert("enabled".into(), json!(true));
        *a = Value::Object(m);
    }
    let run_date = local_date_berlin(now).unwrap_or_default();
    let rules: Vec<Value> = path(state, &["schedule", "rules"]).and_then(Value::as_array).cloned().unwrap_or_default();
    let manual: Vec<Value> = rules.iter().filter(|r| !is_small_market_automation_rule(r)).cloned().collect();
    let previous: Vec<Value> = rules.iter().filter(|r| is_small_market_automation_rule(r)).cloned().collect();
    let acr = ac.as_ref();
    let cap = get(acr, "batteryCapacityKwh").cloned();
    let soc = path(state, &["victron", "soc"]).cloned();
    let available = if gt0(cap.as_ref()) && present(soc.as_ref()) {
        available_energy(cap.as_ref(), soc.as_ref(), get(acr, "minSocPct").cloned(), get(acr, "inverterEfficiencyPct"))
    } else {
        None
    };
    let avail_v = available.map_or(Value::Null, n);

    if !truthy(get(acr, "enabled")) {
        let st = obj(&[
            ("lastRunDate", Some(json!(run_date))),
            ("lastOutcome", Some(json!("disabled"))),
            ("generatedRuleCount", Some(json!(0))),
            ("availableEnergyKwh", Some(avail_v)),
            ("lastSocPct", soc.clone()),
        ]);
        sched_mut(state).insert("smallMarketAutomation".into(), st);
        if !previous.is_empty() {
            sched_mut(state).insert("rules".into(), Value::Array(manual));
            out.persist = true;
            out.rules_changed = true;
        }
        return out;
    }

    let last_state = path(state, &["schedule", "smallMarketAutomation"]).cloned();
    let epex: Option<Vec<Value>> = path(state, &["epex", "data"]).and_then(Value::as_array).cloned();
    let price_count = epex.as_ref().map_or(0, Vec::len);
    let last_count = get(last_state.as_ref(), "lastPriceSlotCount").filter(|v| truthy(Some(v)));
    let price_changed = !strict_eq(Some(&json!(price_count)), Some(last_count.unwrap_or(&json!(0))));
    let num = |r: &Value, k: &str| Some(to_number(r.get(k))).filter(|x| x.is_finite());
    let executing = previous.iter().any(|r| match (num(r, "slotTs"), num(r, "slotEndTs")) {
        (Some(s), Some(e)) => now >= s && now < e,
        _ => false,
    });
    let future = previous.iter().any(|r| num(r, "slotTs").is_some_and(|s| s > now));
    let locked = executing
        || (!force && future && previous.iter().any(|r| num(r, "slotEndTs").is_some_and(|e| now >= e && (now - e) < 30.0 * 60_000.0)));
    let needs =
        force || build_needs_regeneration(&run_date, last_state.as_ref(), price_count, soc.as_ref(), previous.len(), cap.as_ref(), locked);
    if locked && needs && !price_changed {
        return out;
    }
    if !needs {
        return out;
    }
    let sun = SunTimesCache::for_planning(cfg, now);
    let Some(sun) = sun else {
        let st = obj(&[
            ("lastRunDate", Some(json!(run_date))),
            ("lastOutcome", Some(json!("missing_sun_times_cache"))),
            ("generatedRuleCount", Some(json!(0))),
            ("lastPriceSlotCount", Some(json!(price_count))),
            ("availableEnergyKwh", Some(avail_v)),
            ("lastSocPct", soc.clone()),
            ("plan", Some(Value::Null)),
        ]);
        sched_mut(state).insert("smallMarketAutomation".into(), st);
        if !previous.is_empty() {
            sched_mut(state).insert("rules".into(), Value::Array(manual));
            out.persist = true;
            out.rules_changed = true;
        }
        return out;
    };

    let env = Env { cfg, state, curve };
    let price_slots = path(state, &["epex", "data"]).cloned();
    let built = build_rules_sync(&env, now, acr, price_slots.as_ref(), &manual, Some(&sun), &mut out.logs);
    let generated = built.rules;
    let meta = built.meta.unwrap_or(json!({}));
    let eff_avail = nn(meta.get("availableEnergyKwh"), None).cloned().unwrap_or(avail_v);
    let sel_ts: Vec<f64> = generated
        .iter()
        .filter_map(|r| {
            let id = r.get("id")?.as_str()?;
            let rest = id.strip_prefix("sma-")?;
            let (digits, _) = rest.split_once('-')?;
            (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| to_number(Some(&json!(digits))))
        })
        .collect();
    let (plan, revenue) = plan_summary(now, price_count, &generated, &sel_ts, &epex, &meta, acr, &soc, &eff_avail);
    let mut all = manual;
    all.extend(generated.iter().cloned());
    let sel_v: Vec<Value> = sel_ts.iter().map(|t| n(*t)).collect();
    let status = obj(&[
        ("lastRunDate", Some(json!(run_date))),
        ("lastOutcome", Some(json!(if generated.is_empty() { "no_slots" } else { "generated" }))),
        ("fallbackForEos", Some(json!(eos_fallback))),
        ("generatedRuleCount", Some(json!(generated.len()))),
        ("lastPriceSlotCount", Some(json!(price_count))),
        ("availableEnergyKwh", Some(eff_avail)),
        ("lastSocPct", soc.clone()),
        ("selectedSlotTimestamps", Some(Value::Array(sel_v.clone()))),
        ("plan", Some(plan)),
    ]);
    let s = sched_mut(state);
    s.insert("rules".into(), Value::Array(all));
    s.insert("smallMarketAutomation".into(), status);
    out.persist = true;
    out.rules_changed = true;
    let prev_slots: Vec<Value> = get(last_state.as_ref(), "selectedSlotTimestamps")
        .filter(|v| truthy(Some(v)))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let changed = sel_v.len() != prev_slots.len() || sel_v.iter().zip(&prev_slots).any(|(a, b)| !strict_eq(Some(a), Some(b)));
    if changed {
        out.logs.push((
            "sma_plan_applied".into(),
            obj(&[
                ("slots", Some(json!(if generated.is_empty() { 0 } else { sel_ts.len() }))),
                ("energyKwh", Some(available.map_or(Value::Null, n))),
                ("estimatedRevenueEur", Some(n(math_round(revenue * 100.0) / 100.0))),
            ]),
        ));
    }
    out
}

/// Planübersicht (`schedule.smallMarketAutomation.plan`) und geschätzter Erlös aus den erzeugten Regeln (in Euro, ct/kWh mal kWh durch 100; das Feld
/// heißt trotzdem `estimatedRevenueCt`).
#[allow(clippy::too_many_arguments)]
fn plan_summary(
    now: f64,
    price_count: usize,
    generated: &[Value],
    sel_ts: &[f64],
    epex: &Option<Vec<Value>>,
    meta: &Value,
    acr: Option<&Value>,
    soc: &Option<Value>,
    eff_avail: &Value,
) -> (Value, f64) {
    let find_slot = |ts: f64| epex.as_ref().and_then(|d| d.iter().find(|s| to_number(s.get("ts")) == ts));
    let min_soc = get(acr, "minSocPct").cloned();
    let min_or_30 = nn(min_soc.as_ref(), None).cloned().unwrap_or(json!(30));
    let eff_min = nn(meta.get("effectiveMinSocPct"), None).cloned().unwrap_or_else(|| min_or_30.clone());
    let iso_or_null = |k: &str| match meta.get(k) {
        Some(v) if truthy(Some(v)) => iso_string(to_number(Some(v))).map_or(Value::Null, Value::String),
        _ => Value::Null,
    };
    let revenue = generated.iter().fold(0.0, |sum, r| {
        let id_ts = r.get("id").and_then(Value::as_str).and_then(|id| {
            let rest = id.strip_prefix("sma-")?;
            let (d, _) = rest.split_once('-')?;
            (!d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())).then(|| to_number(Some(&json!(d))))
        });
        let Some(slot) = id_ts.and_then(find_slot) else { return sum };
        let ct = match slot.get("ct_kwh") {
            Some(v) if truthy(Some(v)) => to_number(Some(v)),
            _ => 0.0,
        };
        sum + (to_number(r.get("value")).abs() / 1000.0) * SLOT_DURATION_HOURS * ct / 100.0
    });
    let plan = obj(&[
        ("computedAt", Some(iso_string(now).map_or(Value::Null, Value::String))),
        ("slotsConsidered", Some(json!(price_count))),
        ("futureSlots", Some(json!(if generated.is_empty() { 0 } else { sel_ts.len() }))),
        (
            "selectedSlots",
            Some(Value::Array(
                sel_ts
                    .iter()
                    .enumerate()
                    .map(|(i, ts)| {
                        json!({"ts": n(*ts), "time": format_local_hhmm(*ts),
                            "priceCtKwh": find_slot(*ts).and_then(|s| nn(s.get("ct_kwh"), None)).cloned().unwrap_or(Value::Null),
                            "powerW": generated.get(i).and_then(|r| nn(r.get("value"), None)).cloned().unwrap_or(Value::Null)})
                    })
                    .collect(),
            )),
        ),
        ("availableEnergyKwh", Some(eff_avail.clone())),
        ("currentSocPct", soc.clone()),
        ("minSocPct", min_soc.clone()),
        ("effectiveMinSocPct", Some(eff_min.clone())),
        ("dynamicSocFloor", Some(json!(!strict_eq(Some(&eff_min), Some(&min_or_30))))),
        ("pvFeedInW", Some(nn(meta.get("pvFeedInW"), None).cloned().unwrap_or(json!(0)))),
        ("sunriseTs", Some(iso_or_null("sunriseTs"))),
        ("sunsetTs", Some(iso_or_null("sunsetTs"))),
        ("maxDischargeW", get(acr, "maxDischargeW").cloned()),
        ("forecastAware", Some(json!(truthy(get(acr, "forecastAware"))))),
        ("forecastReserve", Some(nn(meta.get("forecastReserve"), None).cloned().unwrap_or(Value::Null))),
        ("estimatedRevenueCt", Some(n(revenue))),
    ]);
    (plan, revenue)
}

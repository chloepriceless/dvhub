//! Der eingebaute Planer im Optimierer-Lauf (Node `services/optimizer/index.js` @84694cce: `runOptimization`
//! Schritte 2–7, `estimateNetCost`, `applyDvForecastLogic`; dazu `mispel-tracker.js`).
//!
//! [`plan_internal`] rechnet aus Prognose und Config den internen Akku-Plan (MILP, bei `strategy: heuristic` der
//! Regel-Planer) mit Konfidenz-Anpassung, Netzlade-/Einspeise-Freigaben, Mehrtages-Blick, Netzstrom-Sperre und
//! MiSpeL-Preis. Node rechnet ihn in **jedem** Lauf (auch bei `primarySource: eos`), die Protokolleinträge entstehen
//! dabei; der Dienst nimmt ihn bei `internal` und vergleicht ihn bei `best` per [`estimate_net_cost`] mit EOS.
//! [`internal_grid_slots`] macht daraus die Netz-Sollwert-Slots (Leistungsbilanz) plus die DV-Eigenverbrauchsregeln.
//!
//! Sicherheitsregeln wie Node: Netzladen nur mit `allowGridCharge`; Netzladen **und** Akku-Einspeisung zugleich nur
//! mit MiSpeL-Freigabe (sonst gewinnt die Einspeisung, Eintrag `optimizer_grid_guard`); keine Akku-Einspeisung bei
//! Mehrtages-Halten oder Netzstrom im Akku; Einspeisepreis bei negativem Spot 0. Dazu (Abweichungen P09b-2…4): bei
//! negativem Spot keine Akku-Einspeisung im MILP, keine Netz-Einspeisung im Regel-Planer und keine Einspeise-Sollwerte
//! aus dem internen Plan.

use crate::confidence_gate::{BaseParams, apply_confidence_gating};
use crate::cost_model::{ImportPriceFn, enrich_price_slots_with_costs};
use crate::forecast_normalizer::{Normalized, Slot, average_slot_confidence, normalize_forecast, slots_to_json};
use crate::heuristic_optimizer::{BatteryModel, PlanInput, PlanSlot, build_heuristic_schedule, plan_to_json};
use crate::jsv::{num, to_number, truthy};
use crate::milp_battery_optimizer::solve_milp;
use crate::multi_day::assess_multi_day_hold;
use serde_json::{Value, json};

/// Node `MISPEL_MAX_GAP_MS` (index.js).
pub const MISPEL_MAX_GAP_MS: f64 = 30.0 * 60_000.0;

/// Node `mispelIntervalWh(gridPowerW, nowMs, lastMs)`: Energie seit der letzten Erfassung aus der momentanen
/// Netzleistung (+ Bezug, − Einspeisung), höchstens `MISPEL_MAX_GAP_MS`; ohne vorige Erfassung 0 → `(feedInWh,
/// gridWithdrawalWh)`.
pub fn mispel_interval_wh(grid_power_w: Option<&Value>, now_ms: f64, last_ms: Option<f64>) -> (f64, f64) {
    let p = to_number(grid_power_w);
    let power = if p.is_finite() { p } else { 0.0 };
    let Some(last) = last_ms.filter(|l| l.is_finite()) else { return (0.0, 0.0) };
    if !now_ms.is_finite() || now_ms <= last {
        return (0.0, 0.0);
    }
    let dt_h = (now_ms - last).min(MISPEL_MAX_GAP_MS) / 3_600_000.0;
    (if power < 0.0 { power.abs() * dt_h } else { 0.0 }, if power > 0.0 { power * dt_h } else { 0.0 })
}

impl MispelState {
    /// `state.optimizer.mispel` in Node-Form.
    pub fn to_json(&self, mode: &Value, last_update_at: Option<&str>) -> Value {
        json!({
            "mode": mode,
            "yearlyFeedInKwh": crate::jsv::num(self.yearly_feed_in_kwh),
            "yearlyGridWithdrawalKwh": crate::jsv::num(self.yearly_grid_withdrawal_kwh),
            "gruenstromKwh": crate::jsv::num(self.gruenstrom_kwh),
            "graustromKwh": crate::jsv::num(self.graustrom_kwh),
            "saldierungsfaehigKwh": crate::jsv::num(self.saldierungsfaehig_kwh),
            "lastResetYear": self.last_reset_year,
            "lastUpdateAt": last_update_at,
        })
    }
}

/// Erstattbare Umlagen bei MiSpeL-Saldierung (ct/kWh).
pub const REFUNDABLE_UMLAGEN_CT_KWH: f64 = 4.996;

/// Jahresstand des MiSpeL-Zählers (`state.optimizer.mispel`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MispelState {
    pub yearly_feed_in_kwh: f64,
    pub yearly_grid_withdrawal_kwh: f64,
    pub gruenstrom_kwh: f64,
    pub graustrom_kwh: f64,
    pub saldierungsfaehig_kwh: f64,
    pub last_reset_year: i32,
}

impl MispelState {
    /// `update(feedInWh, gridWithdrawalWh)` im Jahr `year`; `pv_kwp` = `optimizer.mispel.pvKwp ??
    /// forecast.pv.totalKwp ?? 10`.
    pub fn update(&mut self, feed_in_wh: f64, grid_withdrawal_wh: f64, year: i32, pv_kwp: f64) {
        if year != self.last_reset_year {
            *self = MispelState { last_reset_year: year, ..MispelState::default() };
        }
        self.yearly_feed_in_kwh += feed_in_wh / 1000.0;
        self.yearly_grid_withdrawal_kwh += grid_withdrawal_wh / 1000.0;
        let limit = 500.0 * pv_kwp;
        self.gruenstrom_kwh = crate::jsv::min(self.yearly_feed_in_kwh, limit);
        self.graustrom_kwh = crate::jsv::max(0.0, self.yearly_feed_in_kwh - limit);
        self.saldierungsfaehig_kwh = self.graustrom_kwh;
    }

    /// `isGridChargeProfitable(importCtKwh)` bei Modus `mode` → `(profitable, reason, adjustedImportCtKwh)`.
    pub fn is_grid_charge_profitable(&self, mode: &str, import_ct_kwh: f64) -> (bool, &'static str, f64) {
        if mode != "pauschal" && mode != "abgrenzung" {
            return (false, "mispel_disabled", import_ct_kwh);
        }
        let already = crate::jsv::min(self.saldierungsfaehig_kwh, self.yearly_grid_withdrawal_kwh);
        if self.saldierungsfaehig_kwh - already > 0.0 {
            return (true, "saldierung_available", import_ct_kwh - REFUNDABLE_UMLAGEN_CT_KWH);
        }
        (false, "saldierung_exhausted", import_ct_kwh)
    }
}

/// `pvKwp` des MiSpeL-Zählers aus der Config.
pub fn mispel_pv_kwp(cfg: &Value) -> f64 {
    for p in ["/optimizer/mispel/pvKwp", "/forecast/pv/totalKwp"] {
        if let Some(v) = cfg.pointer(p).filter(|v| !v.is_null()) {
            return to_number(Some(v));
        }
    }
    10.0
}

/// Node `isMispelReleased(cfg)` (grid-storage.js): Option, Netzspeicher oder bewusst ohne.
pub fn is_mispel_released(cfg: &Value) -> bool {
    if cfg.pointer("/optimizer/gridStorageOnly") == Some(&Value::Bool(true))
        || cfg.pointer("/optimizer/gridChargeWithoutMispel") == Some(&Value::Bool(true))
    {
        return true;
    }
    matches!(cfg.pointer("/optimizer/mispel/mode").and_then(Value::as_str), Some("pauschal" | "abgrenzung"))
}

/// Umgebung eines Laufs (Ports, Uhr) – im Dienst aus `Ctx`, im Test fest.
pub struct PlanEnv<'a> {
    /// `planningCfg(ctx, cfg)` (Mehr-GX/Sungrow: Akku beider Anlagen).
    pub plan_cfg: &'a Value,
    /// `planningMinSocPct(ctx, primary)`.
    pub planning_min_soc_pct: &'a dyn Fn(f64) -> f64,
    /// `planningSocPct(ctx)` (`None` = unbekannt → 50 %).
    pub soc_pct: Option<f64>,
    /// `ctx.gridShare?.isLocked?.() === true`.
    pub grid_share_locked: bool,
    /// Bezugspreis-Quelle (`dvhub-prices` `TariffModel`).
    pub import_price: &'a ImportPriceFn<'a>,
    /// MiSpeL-Zähler.
    pub mispel: &'a MispelState,
    /// `Date.now()`.
    pub now_ms: f64,
}

/// Ergebnis von [`plan_internal`].
#[derive(Clone, Debug, Default)]
pub struct InternalPlan {
    pub normalized: Normalized,
    /// Preis-Slots mit Bezugs-/Einspeisepreis (MiSpeL-angepasst), Grundlage des Kostenvergleichs.
    pub price_slots: Vec<Slot>,
    pub confidence: f64,
    pub schedule: Vec<PlanSlot>,
    /// Zielwert des MILP (Node-Ziel) bzw. `None` (Regel-Planer, unzulässig).
    pub milp_objective: Option<f64>,
    /// Protokolleinträge in Node-Reihenfolge (`pushLog(kind, data)`).
    pub logs: Vec<(String, Value)>,
}

fn opt_num(cfg: &Value, path: &str) -> Option<f64> {
    cfg.pointer(path).filter(|v| !v.is_null()).map(|v| to_number(Some(v)))
}

/// `runOptimization` Schritte 2–7. `Err("No price data available")` ohne Preise.
pub fn plan_internal(cfg: &Value, forecast: &Value, env: &PlanEnv<'_>) -> Result<InternalPlan, String> {
    let normalized = normalize_forecast(forecast);
    if normalized.price.slots.is_empty() {
        return Err("No price data available".into());
    }
    let mut logs = Vec::new();
    let applicable = opt_num(cfg, "/userEnergyPricing/applicableValueOverrideCtKwh");
    let enriched = enrich_price_slots_with_costs(&normalized.price.slots, cfg, applicable, env.import_price);
    let confidence = average_slot_confidence(normalized.pv.slots.iter().chain(&enriched));

    let primary_min = ["/optimizer/minSocPct", "/optimizer/hardFloorSocPct"].iter().find_map(|p| opt_num(cfg, p)).unwrap_or(5.0);
    let base = BaseParams {
        min_soc_pct: (env.planning_min_soc_pct)(primary_min),
        max_soc_pct: opt_num(cfg, "/optimizer/maxSocPct").unwrap_or(100.0),
        max_charge_w: opt_num(env.plan_cfg, "/optimizer/maxChargeW").unwrap_or(3000.0),
        max_discharge_w: opt_num(env.plan_cfg, "/optimizer/maxDischargeW").unwrap_or(3000.0),
    };
    let gate = apply_confidence_gating(&base, confidence);
    let capacity_wh = opt_num(env.plan_cfg, "/optimizer/batteryCapacityWh").unwrap_or(10000.0);
    let battery = BatteryModel {
        capacity_wh,
        max_soc_pct: base.max_soc_pct,
        max_charge_w: base.max_charge_w,
        max_discharge_w: base.max_discharge_w,
        current_soc_pct: env.soc_pct.unwrap_or(50.0),
    };

    let raw_charge = truthy(cfg.pointer("/optimizer/allowGridCharge"));
    let raw_discharge = truthy(cfg.pointer("/optimizer/allowGridDischarge"));
    let mut allow_charge = raw_charge;
    if raw_charge && raw_discharge && !is_mispel_released(cfg) {
        allow_charge = false;
        logs.push((
            "optimizer_grid_guard".to_string(),
            json!({
                "reason": "allowGridCharge + allowGridDischarge ohne Pauschaloption/Abgrenzung nicht erlaubt. Netzladen deaktiviert. Bewusst freigeben: „Netzladen auch ohne Pauschal-/Abgrenzungsoption“.",
                "mispelMode": cfg.pointer("/optimizer/mispel/mode").filter(|v| !v.is_null()).cloned().unwrap_or(json!("none")),
            }),
        ));
    }

    let n = enriched.len() as f64;
    let avg_feed = if enriched.is_empty() { 0.0 } else { enriched.iter().fold(0.0, |a, s| a + s.feed_in_ct_kwh.unwrap_or(0.0)) / n };
    let avg_import = if enriched.is_empty() { 0.0 } else { enriched.iter().fold(0.0, |a, s| a + s.import_ct_kwh.unwrap_or(0.0)) / n };
    let rt_eff = opt_num(cfg, "/optimizer/roundTripEfficiency").unwrap_or(0.92);
    let tz = cfg
        .pointer("/schedule/timezone")
        .filter(|v| truthy(Some(v)))
        .map_or_else(|| "Europe/Berlin".to_string(), |v| crate::jsv::to_js_string(Some(v)));
    let md =
        assess_multi_day_hold(&normalized.pv.slots, &normalized.load.slots, capacity_wh, avg_feed, avg_import, rt_eff, &tz, env.now_ms);
    let mut allow_discharge = raw_discharge;
    if md.hold_battery {
        allow_discharge = false;
        logs.push((
            "optimizer_multi_day_hold".to_string(),
            json!({"reason": md.reason, "tomorrowPvKwh": num(md.tomorrow_pv_kwh), "tomorrowDeficitKwh": num(md.tomorrow_deficit_kwh)}),
        ));
    }
    if allow_discharge && env.grid_share_locked {
        allow_discharge = false;
        logs.push(("optimizer_grid_share_lock".to_string(), json!({"reason": "Netzstrom im Akku — keine Akku-Einspeisung geplant"})));
    }

    let mode = cfg.pointer("/optimizer/mispel/mode").filter(|v| !v.is_null());
    let mode_s = mode.map_or_else(|| "none".to_string(), |v| crate::jsv::to_js_string(Some(v)));
    let price_slots: Vec<Slot> = if mode_s == "none" {
        enriched
    } else {
        enriched
            .into_iter()
            .map(|s| {
                let (_, _, adjusted) = env.mispel.is_grid_charge_profitable(&mode_s, s.import_ct_kwh.unwrap_or(f64::NAN));
                Slot { import_ct_kwh: Some(adjusted), ..s }
            })
            .collect()
    };

    let input = PlanInput {
        price_slots: &price_slots,
        pv_slots: &normalized.pv.slots,
        load_slots: &normalized.load.slots,
        battery,
        gate,
        allow_grid_charge: allow_charge,
        allow_grid_discharge: allow_discharge,
    };
    let heuristic = cfg.pointer("/optimizer/strategy").and_then(Value::as_str) == Some("heuristic");
    let (schedule, milp_objective) = if heuristic { (build_heuristic_schedule(&input), None) } else { solve_milp(&input) };
    Ok(InternalPlan { normalized, price_slots, confidence, schedule, milp_objective, logs })
}

/// Netz-Sollwert-Slots des internen Plans (Node Schritt 10, Zweig `internal`): Akku-Plan über die Leistungsbilanz
/// (`optimizerSlotsToGridSetpoints`, Eigenverbrauch fällt weg), danach die DV-Eigenverbrauchsregeln.
pub fn internal_grid_slots(plan: &InternalPlan, schedule: &Value, now_ms: f64) -> Vec<Value> {
    let pv = slots_to_json(&plan.normalized.pv.slots);
    let load = slots_to_json(&plan.normalized.load.slots);
    let mut out = crate::schedule_builder::optimizer_slots_to_grid_setpoints(Some(schedule), Some(&pv), Some(&load), 300.0);
    // Schutzregel P09b-4: keine Einspeise-Sollwerte in Slots mit negativem Spot (wie der EOS-Adapter).
    out.retain(|s| !negative_price_export(s, &plan.normalized.price.slots));
    out.extend(apply_dv_forecast_logic(&plan.normalized, now_ms).iter().map(Slot::to_json));
    out
}

/// Einspeise-Sollwert (`powerW < 0`) in einem Slot mit negativem Spot?
pub fn negative_price_export(slot: &Value, prices: &[Slot]) -> bool {
    let ts = val(slot.get("ts"));
    val(slot.get("powerW")) < 0.0 && prices.iter().find(|p| p.covers(ts)).is_some_and(|p| p.ct_kwh.is_some_and(|c| c < 0.0))
}

/// Der interne Plan als JSON (`state.optimizer.lastSchedule`).
pub fn schedule_json(plan: &InternalPlan) -> Value {
    plan_to_json(&plan.schedule)
}

fn val(v: Option<&Value>) -> f64 {
    v.map_or(f64::NAN, |x| to_number(Some(x)))
}

/// `estimateNetCost(schedule, priceSlots, pvSlots, loadSlots)`: Netzkosten in ct über den Horizont (kleiner =
/// besser). EOS-Slots mit `gridSetpointW` werden direkt über den Netzwert bewertet.
pub fn estimate_net_cost(schedule: &[Value], price: &[Slot], pv: &[Slot], load: &[Slot]) -> f64 {
    let mut total = 0.0;
    for slot in schedule {
        let ts = val(slot.get("ts"));
        let dt = (val(slot.get("endTs")) - ts) / 3_600_000.0;
        // `if (dtHours <= 0) continue` (NaN läuft weiter)
        if dt <= 0.0 {
            continue;
        }
        let Some(p) = price.iter().find(|p| p.covers(ts)) else { continue };
        let pv_w = pv.iter().find(|s| s.covers(ts)).map_or(0.0, Slot::power);
        let load_w = load.iter().find(|s| s.covers(ts)).map_or(0.0, Slot::power);
        let import = p.import_or_ct();
        let feed = p.feed_in_ct_kwh.unwrap_or_else(|| p.ct_kwh.unwrap_or(f64::NAN) * 0.8);
        if let Some(g) = slot.get("gridSetpointW").and_then(Value::as_f64) {
            if g > 0.0 {
                total += g * import * dt / 1000.0;
            } else if g < 0.0 {
                total -= g.abs() * feed * dt / 1000.0;
            }
            continue;
        }
        let power = val(slot.get("powerW"));
        if power > 0.0 {
            let grid = crate::jsv::max(0.0, load_w - pv_w + power);
            total += grid * import * dt / 1000.0;
        } else {
            let net = load_w - pv_w - power.abs();
            if net > 0.0 {
                total += net * import * dt / 1000.0;
            } else {
                total -= net.abs() * feed * dt / 1000.0;
            }
        }
    }
    total
}

/// `applyDvForecastLogic(normalized)`: in den nächsten 4 h mehr PV als Last → Eigenverbrauchsregeln (Netz-Sollwert
/// 0) für die Slots mit PV über Last.
pub fn apply_dv_forecast_logic(n: &Normalized, now_ms: f64) -> Vec<Slot> {
    if n.pv.slots.is_empty() || n.load.slots.is_empty() {
        return Vec::new();
    }
    let horizon = 4.0 * 3_600_000.0;
    let in_window = |s: &&Slot| s.ts >= now_ms && s.ts < now_ms + horizon;
    let pv: Vec<&Slot> = n.pv.slots.iter().filter(in_window).collect();
    let load: Vec<&Slot> = n.load.slots.iter().filter(in_window).collect();
    if pv.is_empty() {
        return Vec::new();
    }
    let wh = |v: &[&Slot]| v.iter().fold(0.0, |a, s| a + s.power() * ((s.end_ts - s.ts) / 3_600_000.0));
    // `!(pv > load)`: NaN zählt wie in Node als „kein Überschuss“.
    if wh(&pv).partial_cmp(&wh(&load)) != Some(std::cmp::Ordering::Greater) {
        return Vec::new();
    }
    pv.iter()
        .filter(|s| s.power() > load.iter().find(|l| l.covers(s.ts)).map_or(0.0, |l| l.power()))
        .map(|s| Slot { ts: s.ts, end_ts: s.end_ts, power_w: Some(0.0), confidence: s.confidence, ..Slot::default() })
        .collect()
}

/// `best`: EOS gewinnt nur mit **kleineren** geschätzten Netzkosten als der interne Plan (Gleichstand → intern).
/// `true` = EOS.
pub fn eos_wins(internal: &[Value], eos: &[Value], plan: &InternalPlan) -> bool {
    let (pv, load) = (&plan.normalized.pv.slots, &plan.normalized.load.slots);
    estimate_net_cost(eos, &plan.price_slots, pv, load) < estimate_net_cost(internal, &plan.price_slots, pv, load)
}

/// [`plan_internal`] mit den Ports des Dienstes: `planningCfg`/`planningMinSocPct`/`planningSocPct`,
/// Netzstrom-Sperre (`dvhub-grid` `GridHooks::grid_share_locked`), Bezugspreis (`dvhub-prices` `TariffModel`, Zeit als ISO-Text).
/// Der MiSpeL-Jahreszähler ist noch nicht verdrahtet (Stand 0 wie nach einem Node-Neustart → Bezugspreis
/// unverändert, in diesem Crate noch offen).
pub fn plan_for_ctx(ctx: &dvhub_core::Ctx, cfg: &Value, forecast: &Value, now_ms: f64) -> Result<InternalPlan, String> {
    plan_for_ctx_with(ctx, cfg, forecast, now_ms, &MispelState::default())
}

/// Wie [`plan_for_ctx`] mit dem Jahresstand des MiSpeL-Zählers aus dem Dienst (Node `mispelTracker`).
pub fn plan_for_ctx_with(
    ctx: &dvhub_core::Ctx,
    cfg: &Value,
    forecast: &Value,
    now_ms: f64,
    mispel: &MispelState,
) -> Result<InternalPlan, String> {
    let plan_cfg = crate::eos_config_sync::planning_cfg(ctx, cfg);
    let soc_hooks = ctx.ports.soc_hooks.get();
    let victron = (*ctx.state.get(dvhub_core::Slice::Victron)).clone();
    let soc = soc_hooks.planning_soc_pct(&victron).filter(|v| !v.is_null()).map(|v| to_number(Some(&v)));
    let min_soc = |p: f64| soc_hooks.planning_min_soc_pct(p);
    let tariff = ctx.ports.tariff_model.get();
    // Node `cost-model.js:122` (`enrichPriceSlotsWithCosts`): `const timeZone = cfg?.optimizer?.timezone ||
    // 'Europe/Berlin'` – die Zone rechnet `enrich_price_slots_with_costs` schon aus (`cfg.optimizer.timezone`,
    // Fallback Berlin) und hängt sie an den Rückruf (Node `:132` gibt sie als `{ timeZone }` weiter); sie geht hier
    // an den Port `TariffModel` (interner Pfad dieses Crates, wie Node).
    let import_price = |ts: f64, ct: Option<f64>, pricing: &Value, tz: &str| {
        if !ts.is_finite() {
            return None;
        }
        let iso_ts = crate::jsv::iso(ts as i64);
        tariff.resolve_user_import_price_ct_kwh_for_slot_with_tz(&iso_ts, ct, tz, pricing)
    };
    let env = PlanEnv {
        plan_cfg: &plan_cfg,
        planning_min_soc_pct: &min_soc,
        soc_pct: soc,
        grid_share_locked: ctx.ports.grid_hooks.get().grid_share_locked(),
        import_price: &import_price,
        mispel,
        now_ms,
    };
    plan_internal(cfg, forecast, &env)
}

//! Ein EOS-Lauf im Prozess, Ende zu Ende (Teil 2): Abgleich → Prognosen → SoC → `POST /v1/optimize` → Prüfung
//! der nativen Lösung (`verifyOhmSolution`) → Lösung (`getOptimizationSolution`) → Plan (`pullSchedule`) →
//! Regelwerte (`pullGridSetpoints` + `releasedEosGridSlots`) → Regeln an den Regeltakt.
//!
//! Node-Vorlagen: `eos-run-trigger.js` (Lauf-Aufruf `{soc}`), `eos-forecast-bridge.js` (Import-Rahmen je Anbieter),
//! `eos-config-sync.js` `verifyAfterRun`, `eos-adapter.js` (A-P09-14 erledigt: Regelwerte wie Node, Golden-Fälle in
//! `tests/eos_adapter.rs`), `index.js` Schritt 7b/10.
//! Die Prognose-Brücke (Quellen, Auffüllen, Horizont) ist noch offen: [`ForecastInput`] bringt fertige Reihen.

use serde_json::{Map, Value, json};

use crate::eos_config_sync::OhmConfigSync;
use crate::eos_ohmrakel::{SolutionCheck, verify_ohm_solution};
use crate::ohm_engine::NATIVE_PATH;

pub const EOS_DEFAULT_CONFIDENCE: f64 = 0.7;
pub const QUARTER_HOUR_MS: i64 = 15 * 60_000;
pub const PEAK_SHAVING_THRESHOLD_MAX_W: f64 = 2_000_000.0;
const MAX_SLOTS: usize = 8 * 24 * 4;

/// Prognosen wie die Brücke sie an EOS gibt: (ms, Wert) je Reihe. PV/Last in W, Preise in €/Wh.
#[derive(Debug, Clone, Default)]
pub struct ForecastInput {
    pub pv_w: Vec<(i64, f64)>,
    pub load_w: Vec<(i64, f64)>,
    pub price_eur_per_wh: Vec<(i64, f64)>,
    pub feed_in_eur_per_wh: Vec<(i64, f64)>,
    pub prediction_hours: i64,
    pub horizon_hours: i64,
}

/// Import-Rahmen eines Anbieters (Node `eos-forecast-bridge.js`).
pub fn import_frame(col: &str, pts: &[(i64, f64)]) -> Value {
    let mut data = Map::new();
    for (ms, v) in pts {
        data.insert(crate::jsdate::iso(*ms), json!({ col: v }));
    }
    json!({"data": data, "dtypes": {col: "float64"}, "tz": "Europe/Berlin", "datetime_columns": []})
}

/// Node `peakShavingThresholdW(instruction)`.
pub fn peak_shaving_threshold_w(inst: &Value) -> Option<f64> {
    let raw = inst.get("peak_shaving_threshold_w")?;
    if raw.is_null() || raw.is_boolean() || raw.as_str() == Some("") {
        return None;
    }
    let w = dvhub_config::js::to_number(Some(raw));
    (w.is_finite() && (0.0..=PEAK_SHAVING_THRESHOLD_MAX_W).contains(&w)).then(|| crate::jsv::round(w))
}

/// Node `planActionToPowerW`.
pub fn plan_action_to_power_w(mode: &str, factor: Option<&Value>, max_charge_w: f64, max_discharge_w: f64) -> f64 {
    let f = dvhub_config::js::to_number(factor);
    if !f.is_finite() {
        return 0.0;
    }
    match mode {
        "FORCED_CHARGE" | "GRID_SUPPORT_IMPORT" => f * max_charge_w,
        "FORCED_DISCHARGE" | "GRID_SUPPORT_EXPORT" | "PEAK_SHAVING" => -f * max_discharge_w,
        _ => 0.0,
    }
}

/// JS `x || d` für Konfig-Zahlen.
fn or_num(v: Option<&Value>, d: f64) -> f64 {
    let x = dvhub_config::js::to_number(v);
    if x.is_nan() || x == 0.0 || v.is_none_or(Value::is_null) { d } else { x }
}

/// Node `convertEosPlanToSlots(entries, cfg, planEndTs, {maxGridChargeW})`.
pub fn convert_eos_plan_to_slots(entries: &[Value], cfg: &Value, plan_end_ts: Option<f64>, max_grid_charge_w: Option<f64>) -> Vec<Value> {
    let max_c = or_num(cfg.pointer("/optimizer/maxChargeW"), 5000.0);
    let max_d = or_num(cfg.pointer("/optimizer/maxDischargeW"), 5000.0);
    let mut list: Vec<(i64, f64, String, Option<f64>)> = Vec::new();
    for e in entries {
        if e.get("type").and_then(Value::as_str) != Some("FRBCInstruction") {
            continue;
        }
        if let Some(a) = e.get("actuator_id").filter(|a| crate::jsv::truthy(Some(a)))
            && !dvhub_config::js::to_js_string(Some(a)).starts_with("battery")
        {
            continue;
        }
        let Some(base) = e.get("execution_time").and_then(Value::as_str).and_then(crate::jsdate::date_parse) else { continue };
        let mode = e.get("operation_mode_id").and_then(Value::as_str).unwrap_or("");
        let mut w = plan_action_to_power_w(mode, e.get("operation_mode_factor"), max_c, max_d);
        if let Some(m) = max_grid_charge_w
            && w > m
        {
            w = m;
        }
        let action = if mode.is_empty() { "IDLE" } else { mode };
        list.push((base, w, action.to_string(), peak_shaving_threshold_w(e)));
    }
    list.sort_by_key(|x| x.0);
    let mut slots = Vec::new();
    for i in 0..list.len() {
        let cur = &list[i];
        let end = if i + 1 < list.len() {
            list[i + 1].0
        } else if let Some(pe) = plan_end_ts.filter(|p| p.is_finite() && *p > cur.0 as f64) {
            pe as i64
        } else {
            let gap = if list.len() >= 2 { cur.0 - list[list.len() - 2].0 } else { QUARTER_HOUR_MS * 4 };
            cur.0 + if gap > 0 { gap } else { QUARTER_HOUR_MS * 4 }
        };
        let mut t = cur.0;
        while t < end && slots.len() < MAX_SLOTS {
            let mut s =
                json!({"ts": t, "endTs": t + QUARTER_HOUR_MS, "powerW": cur.1, "planAction": cur.2, "confidence": EOS_DEFAULT_CONFIDENCE});
            if let Some(th) = cur.3 {
                s["peakShavingThresholdW"] = json!(th);
            }
            slots.push(s);
            t += QUARTER_HOUR_MS;
        }
    }
    slots
}

/// Merker eines Optimierers über Läufe hinweg (Node: Closure von `createEosAdapter`, `state.optimizer`, Victron-Merker).
#[derive(Debug, Default)]
pub struct EosRunState {
    pub adapter: crate::eos_adapter::EosAdapter,
    pub held: Option<dvhub_control::grid_connection::VictronHeld>,
    /// Node `state.optimizer` (eos, eosOhm, eosPlan, eosRealPriceEnd, eosRun, eosUnknownPlanCutoffs …).
    pub optimizer: Value,
}

/// Ergebnis eines Laufs.
#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub sync: Value,
    pub native: Value,
    pub verification: Value,
    /// `getOptimizationSolution(8 * 24 * 4)` (Node `eosSolution`).
    pub solution: Option<Value>,
    /// `pullSchedule({solution})` (Node `eosSchedule`, Anzeige/Vergleich).
    pub schedule: Vec<Value>,
    /// Regel-Slots: `releasedEosGridSlots(pullGridSetpoints(…))` (Node `gridSlots`).
    pub slots: Vec<Value>,
    pub plan_at_ms: i64,
    /// `pushLog`-Einträge des Adapters.
    pub logs: Vec<(String, Value)>,
}

/// Abgleich, Prognosen, Lauf, Prüfung, Lösung, Plan, Regelwerte. Fehler: Text wie Node `pushLog`-Grund.
pub fn run_ohm(sync: &OhmConfigSync, fc: &ForecastInput, soc_pct: f64, st: &mut EosRunState) -> Result<RunOutcome, String> {
    let ctx = &sync.ctx;
    let engine = &sync.engine;
    let started = ctx.clock.now_ms();
    let synced = sync.run();
    if synced.get("ok") != Some(&Value::Bool(true)) {
        return Err(format!("eos_config_sync_failed: {synced}"));
    }
    let put = |path: &str, body: Value| -> Result<(), String> {
        let r = engine.handle("PUT", path, Some(body), ctx.clock.now_ms());
        if (200..300).contains(&r.status) { Ok(()) } else { Err(format!("{path}: HTTP {} {:?}", r.status, r.body)) }
    };
    // Horizont und Prognosezeitraum setzt in Node die Prognose-Brücke.
    put("/v1/config/prediction/hours", json!(fc.prediction_hours))?;
    put("/v1/config/optimization/horizon_hours", json!(fc.horizon_hours))?;
    for (provider, col, pts) in [
        ("PVForecastImport", "pvforecast_ac_power", &fc.pv_w),
        ("LoadImport", "loadforecast_power_w", &fc.load_w),
        ("ElecPriceImport", "elecprice_marketprice_wh", &fc.price_eur_per_wh),
        ("FeedInTariffImport", "feed_in_tariff_wh", &fc.feed_in_eur_per_wh),
    ] {
        put(&format!("/v1/prediction/import/{provider}?force_enable=true"), import_frame(col, pts))?;
    }
    let soc = json!({ crate::eos_config_sync::BATTERY_DEVICE_ID: soc_pct });
    let r = engine.handle("POST", "/v1/optimize", Some(json!({"soc": soc})), ctx.clock.now_ms());
    if r.status != 200 {
        return Err(format!("eos_run_failed: HTTP {} {:?}", r.status, r.body));
    }
    let done = ctx.clock.now_ms();
    let native = engine.handle("GET", NATIVE_PATH, None, done).body.unwrap_or(Value::Null);
    let expectation = crate::eos_ohmrakel::build_ohm_expectation(&crate::eos_config_sync::last_tasks(sync));
    let verification = verify_ohm_solution(
        Some(&native),
        &SolutionCheck { expectation: &expectation, soc: Some(&soc), started_at: started as f64, done_at: done as f64, slack_ms: 60_000.0 },
    );
    // Node `verifyAfterRun` → `publishOhm({approved})`; die Fassung kennt der Abgleich (im Prozess fest OHMRAKEL42).
    if !st.optimizer.is_object() {
        st.optimizer = json!({});
    }
    st.optimizer["eos"] = json!({"flavor": crate::eos_ohmrakel::EOS_FLAVOR_OHMRAKEL42, "supported": true});
    let mut ohm = st.optimizer.get("eosOhm").and_then(Value::as_object).cloned().unwrap_or_default();
    ohm.insert("approved".into(), verification.get("approved").cloned().unwrap_or(Value::Null));
    if verification.get("approved").is_some_and(Value::is_object) {
        ohm.insert("rejected".into(), Value::Null);
    }
    st.optimizer["eosOhm"] = Value::Object(ohm);
    if !verification.get("approved").is_some_and(Value::is_object) {
        return Err(format!("eos_ohm_plan_rejected: {}", verification["mismatches"]));
    }
    let cfg = ctx.config.effective();
    let plan_cfg = crate::eos_config_sync::planning_cfg(ctx, &cfg);
    let sol_doc = engine.handle("GET", "/v1/energy-management/optimization/solution", None, done);
    let plan_doc = engine.handle("GET", "/v1/energy-management/plan", None, done);
    let ok_body = |r: &crate::ohm_engine::Reply| (200..300).contains(&r.status).then(|| r.body.clone().unwrap_or(Value::Null));
    let (sol_body, plan_body) = (ok_body(&sol_doc), ok_body(&plan_doc));
    let mut state = json!({
        "optimizer": std::mem::take(&mut st.optimizer),
        "victron": (*ctx.state.get(dvhub_core::Slice::Victron)).clone(),
    });
    let mut logs = Vec::new();
    let peak = crate::eos_config_sync::peak_shaving_eos_target(ctx, &plan_cfg);
    let ev_plan = ctx.ports.ev_plan.get();
    let (solution, schedule) = {
        let mut io = crate::eos_adapter::AdapterIo {
            state: &mut state,
            cfg: &cfg,
            plan_cfg: &plan_cfg,
            now_ms: done as f64,
            locked: ctx.ports.grid_hooks.get().grid_share_locked(),
            peak_target: Some(Ok(peak)),
            held: &mut st.held,
            ev: &*ev_plan,
            logs: &mut logs,
        };
        let solution = st.adapter.get_optimization_solution(&mut io, sol_body.as_ref(), 8 * 24 * 4);
        let schedule = st.adapter.pull_schedule(&mut io, plan_body.as_ref(), solution.as_ref());
        (solution, schedule)
    };
    let mut opt = state.get_mut("optimizer").map(std::mem::take).unwrap_or_else(|| json!({}));
    let setpoints = crate::eos_adapter::pull_grid_setpoints(
        solution.as_ref(),
        schedule.as_deref(),
        crate::eos_adapter::DEFAULT_BAND_W,
        &cfg,
        &mut opt,
        done as f64,
    );
    st.optimizer = opt;
    let slots = crate::eos_adapter::released_eos_grid_slots(setpoints.as_deref().unwrap_or(&[]), &cfg);
    Ok(RunOutcome { sync: synced, native, verification, solution, schedule: schedule.unwrap_or_default(), slots, plan_at_ms: done, logs })
}

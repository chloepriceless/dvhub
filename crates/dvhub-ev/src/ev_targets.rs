//! Ziele des E-Autos für EOS – Port von Node `services/optimizer/ev-targets.js` @84694cce.
//!
//! Gedächtnis „E-Auto-Planung in SoC“ (Christin 07.11.): **Mindestziel bis zur Abfahrt** (vorausschauend über die
//! Fahrten der nächsten Tage, [`dvhub_control::ev_minmax::derive_ev_min_max`]), **Max-Ladestand „wenn günstig“**
//! (`optimizer.evMaxSocPct`) mit **Wertstufen** (€ je kWh über dem Ziel) und das **Einmal-Ziel** (über
//! `resolveEvDeparture`). Die DP der Wertstufen wird je Eingabe-Schlüssel gemerkt (Node `memo`).

use crate::eos_evcc_bridge::effective_ev_max_charge_w;
use crate::ev_departure::{build_ev_trips, resolve_ev_departure};
use crate::ev_registration::EOS_FLAVOR_OHMRAKEL42;
use crate::jsx::{assign, date_parse, get, is_true, iso, jnum, number_undef_marke, obj, ostr, truthy_undef_marke};
use crate::sources::EvSources;
use dvhub_control::ev_minmax::{
    CostInput, DeriveInput, EV_CHARGE_EFFICIENCY, EV_PLAN_LOOKAHEAD_DAYS, EV_VALUE_MARGIN_CT_DEFAULT, SLOT_MS, TripLike, VALUE_BIN_PCT,
    ValueInput, ValueSteps, add_local_days, build_surplus_series, derive_ev_min_max, median_surplus_profile, value_steps,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;

/// Wert-Eingänge (Preise/PV) gelten höchstens so lange.
pub const EV_VALUE_INPUTS_MAX_AGE_MS: f64 = 3.0 * 3_600_000.0;
/// Preise für die Wertgrundlage höchstens so weit (Tage).
pub const EV_VALUE_PRICES_MAX_DAYS: f64 = 12.5;
/// Fahrten-Vorausschau (Tage).
pub const TRIP_LOOKAHEAD_DAYS: f64 = 16.0;
/// Wertfenster mindestens einen Tag über E.
pub const MIN_VALUE_WINDOW_MS: f64 = 24.0 * 3_600_000.0;

/// Fahrt aus `buildEvTrips` (JSON, Felder `depMs`, `retMs`, `tripPct`, `minPct`, `src`).
#[derive(Debug, Clone)]
pub struct JsonTrip(pub Value);

impl TripLike for JsonTrip {
    fn dep_ms(&self) -> f64 {
        number_undef_marke(self.0.get("depMs"))
    }
    fn ret_ms(&self) -> f64 {
        number_undef_marke(self.0.get("retMs"))
    }
    fn trip_pct(&self) -> f64 {
        number_undef_marke(self.0.get("tripPct"))
    }
    fn min_pct(&self) -> f64 {
        number_undef_marke(self.0.get("minPct"))
    }
    fn is_current(&self) -> bool {
        self.0.get("src").and_then(Value::as_str) == Some("current")
    }
}

/// `num(v, d)`: positive endliche Zahl, sonst `d`.
fn pos_num(v: Option<&Value>, d: f64) -> f64 {
    let n = number_undef_marke(v);
    if n.is_finite() && n > 0.0 { n } else { d }
}

/// Max-Ladestand aus der Config (10…100, gerundet), sonst `None` (Node `configuredMaxSocPct`).
pub fn configured_max_soc_pct(opt: &Value) -> Option<f64> {
    match get(Some(opt), "evMaxSocPct") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        v => {
            let n = number_undef_marke(v);
            (n.is_finite() && (10.0..=100.0).contains(&n)).then(|| crate::jsx::round(n))
        }
    }
}

static MEMO: Mutex<Option<(String, (Value, Value))>> = Mutex::new(None);

/// Merker leeren (Node `_test.resetMemo`).
pub fn reset_memo() {
    *MEMO.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

fn arr_f64(v: Option<&Value>) -> Vec<f64> {
    v.and_then(Value::as_array).map(|a| a.iter().map(|x| number_undef_marke(Some(x))).collect()).unwrap_or_default()
}

/// Node `resolveEvTargets(ctx, cfg, {decision, valueSupported, nowMs})`.
pub fn resolve_ev_targets(ctx: &dyn EvSources, cfg: &Value, decision: Option<&Value>, value_supported: bool, now_ms: f64) -> Value {
    let empty = json!({});
    let opt = get(Some(cfg), "optimizer").filter(|o| truthy_undef_marke(Some(o))).unwrap_or(&empty);
    let departure = resolve_ev_departure(cfg, now_ms);
    let fallback_min = {
        let n = number_undef_marke(get(Some(opt), "evMinSocPct"));
        if n.is_finite() { n } else { 70.0 }
    };
    let max_cfg = configured_max_soc_pct(opt);
    let dep_enabled = truthy_undef_marke(get(Some(&departure), "enabled"));
    let target = get(Some(&departure), "targetSocPct");
    let base = obj(vec![
        (
            "minSocPct",
            if dep_enabled && target != Some(&Value::Null) { target.cloned().unwrap_or(Value::Null) } else { jnum(fallback_min) },
        ),
        ("maxSocPct", jnum(100.0)),
        ("steps", Value::Null),
        ("valueSupported", Value::Bool(value_supported)),
        ("maxActive", Value::Bool(false)),
        ("propagatedPct", Value::Null),
        ("minWeekPct", Value::Null),
        ("deadlineAt", if dep_enabled { get(Some(&departure), "departureAt").cloned().unwrap_or(Value::Null) } else { Value::Null }),
        ("valueAt", Value::Null),
        ("valueWindowDays", Value::Null),
        ("initialSocPct", Value::Null),
        ("reason", Value::Null),
        ("source", json!("fallback")),
    ]);
    if !dep_enabled {
        return assign(&base, vec![("reason", json!("Wochenplan aus"))]);
    }
    let capacity_wh = pos_num(get(Some(opt), "evCapacityWh"), 50_000.0);
    let charge_w = effective_ev_max_charge_w(cfg);
    let trips_v = build_ev_trips(cfg, now_ms, TRIP_LOOKAHEAD_DAYS);
    let trips: Vec<JsonTrip> =
        trips_v.get("trips").and_then(Value::as_array).map(|a| a.iter().cloned().map(JsonTrip).collect()).unwrap_or_default();
    let arrival_src = decision
        .and_then(|d| get(Some(d), "arrivalAt"))
        .filter(|v| truthy_undef_marke(Some(v)))
        .or_else(|| get(Some(&departure), "arrivalAt").filter(|v| truthy_undef_marke(Some(v))));
    let arrival_ms = arrival_src.and_then(|v| date_parse(Some(&Value::String(dvhub_config::js::to_js_string(Some(v))))));
    let preplan = decision.and_then(|d| get(Some(d), "mode")).and_then(Value::as_str) == Some("preplan") && arrival_ms.is_some();
    let st = ctx.optimizer_state();
    let horizon_h = number_undef_marke(get(Some(&st), "eosControlHorizonH"));
    let run_start = (now_ms / SLOT_MS).ceil() * SLOT_MS;
    let ctrl_end = (horizon_h.is_finite() && horizon_h > 0.0).then_some(run_start + horizon_h * 3_600_000.0);
    let flavor = st.get("eos").and_then(|e| e.get("flavor")).and_then(Value::as_str).map(str::to_string);
    let max_supported = value_supported || flavor.as_deref() == Some(EOS_FLAVOR_OHMRAKEL42);
    let soc = decision.and_then(|d| get(Some(d), "socPct")).filter(|v| !v.is_null()).map(|v| number_undef_marke(Some(v)));
    let d = derive_ev_min_max(&DeriveInput {
        now_ms,
        ref_ms: if preplan { arrival_ms.unwrap_or(f64::NAN) } else { now_ms },
        trips: &trips,
        max_soc_pct: if max_supported { max_cfg.unwrap_or(0.0) } else { 0.0 },
        soc_pct: soc,
        ctrl_end_ms: ctrl_end.unwrap_or(0.0),
        propagate: true,
        charge_w,
        eta: EV_CHARGE_EFFICIENCY,
        capacity_wh,
    });
    let Some(d) = d else {
        return assign(&base, vec![("reason", json!("keine Abfahrt in der Vorausschau"))]);
    };
    let mut out = assign(
        &base,
        vec![
            ("source", json!("plan")),
            ("minSocPct", jnum(d.min_soc_pct)),
            ("maxSocPct", jnum(d.max_soc_pct)),
            ("maxActive", Value::Bool(d.max_active)),
            ("propagatedPct", jnum(crate::jsx::round(d.propagated_pct * 100.0) / 100.0)),
            ("minWeekPct", jnum(d.min_week_pct)),
            ("deadlineAt", ostr(iso(d.deadline_ms))),
            ("valueAt", ostr(iso(d.e_ms))),
            ("initialSocPct", d.initial_soc_pct.map_or(Value::Null, jnum)),
        ],
    );
    if !value_supported {
        let r = if max_cfg.is_none() { "Max-Ladestand aus" } else { "EOS kennt keine Wertstufen — nur Mindestziel" };
        return assign(&out, vec![("reason", json!(r))]);
    }
    if !d.max_active {
        return assign(&out, vec![("reason", json!("Max-Ladestand aus"))]);
    }
    if !d.value_active {
        return assign(&out, vec![("steps", json!([])), ("reason", json!("Mindestziel erreicht den Max-Ladestand"))]);
    }
    let inputs = st.get("evValueInputs").filter(|v| truthy_undef_marke(Some(v)));
    let w_end = add_local_days(d.e_ms, EV_PLAN_LOOKAHEAD_DAYS);
    let fresh = inputs.is_some_and(|i| {
        i.get("importCt").is_some_and(Value::is_array)
            && (now_ms - number_undef_marke(i.get("builtAt"))).partial_cmp(&EV_VALUE_INPUTS_MAX_AGE_MS) != Some(std::cmp::Ordering::Greater)
    });
    let Some(inputs) = inputs.filter(|_| fresh) else {
        return assign(&out, vec![("steps", json!([])), ("reason", json!("noch keine Preise/PV für die Wertbestimmung"))]);
    };
    let slot_ms = {
        let n = number_undef_marke(inputs.get("slotMs"));
        if n.is_nan() || n == 0.0 { SLOT_MS } else { n }
    };
    let import_ct = arr_f64(inputs.get("importCt"));
    let base_ms = number_undef_marke(inputs.get("baseMs"));
    let cover_end = base_ms + import_ct.len() as f64 * slot_ms;
    let window_end = w_end.min((cover_end / slot_ms).floor() * slot_ms);
    if base_ms > (d.e_ms / slot_ms).floor() * slot_ms || window_end - d.e_ms < MIN_VALUE_WINDOW_MS {
        return assign(
            &out,
            vec![("steps", json!([])), ("reason", json!("Preise reichen nicht einen Tag über die Abfahrt hinaus — nur Mindestziel"))],
        );
    }
    out["valueWindowDays"] = jnum(crate::jsx::round((window_end - d.e_ms) / 864_000.0) / 100.0);
    let margin_ct = {
        let n = number_undef_marke(get(Some(opt), "evValueMarginCt"));
        if n.is_finite() && n >= 0.0 { n } else { EV_VALUE_MARGIN_CT_DEFAULT }
    };
    let (steps, reason) =
        memoized_value_steps(inputs, &d, &trips, capacity_wh, charge_w, margin_ct, &import_ct, base_ms, slot_ms, w_end, window_end);
    let has = steps.as_array().is_some_and(|a| !a.is_empty());
    let reason = if has {
        Value::Null
    } else if truthy_undef_marke(Some(&reason)) {
        reason
    } else {
        json!("zusätzliche Ladung lohnt sich nicht")
    };
    assign(&out, vec![("steps", steps), ("reason", reason)])
}

/// Wertstufen für das Ziel-SoC-Fenster; das Ergebnis wird je Eingangsschlüssel gemerkt (Node-Merker `memo`), die Sperre
/// bleibt bis zum Ende der Berechnung gehalten.
#[allow(clippy::too_many_arguments)]
fn memoized_value_steps(
    inputs: &Value,
    d: &dvhub_control::ev_minmax::EvMinMax<'_, JsonTrip>,
    trips: &[JsonTrip],
    capacity_wh: f64,
    charge_w: f64,
    margin_ct: f64,
    import_ct: &[f64],
    base_ms: f64,
    slot_ms: f64,
    w_end: f64,
    window_end: f64,
) -> (Value, Value) {
    let (e_ms, min_soc_pct, max_soc_pct) = (d.e_ms, d.min_soc_pct, d.max_soc_pct);
    let trips_json: Vec<&Value> = trips.iter().map(|t| &t.0).collect();
    let key = dvhub_config::js::stringify(Some(&json!([
        inputs.get("builtAt").cloned().unwrap_or(Value::Null),
        inputs.get("baseMs").cloned().unwrap_or(Value::Null),
        jnum(e_ms),
        jnum(window_end),
        jnum(min_soc_pct),
        jnum(max_soc_pct),
        jnum(capacity_wh),
        jnum(charge_w),
        jnum(margin_ct),
        trips_json
    ])));
    let mut memo = MEMO.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if memo.as_ref().is_none_or(|(k, _)| *k != key) {
        let feed_in_ct = arr_f64(inputs.get("feedInCt"));
        let surplus_wh = arr_f64(inputs.get("surplusWh"));
        let r = value_steps(
            &ValueInput { s_e_pct: min_soc_pct, max_pct: max_soc_pct, margin_ct, bin_pct: VALUE_BIN_PCT },
            &CostInput {
                base_ms,
                slot_ms,
                import_ct,
                feed_in_ct: &feed_in_ct,
                surplus_wh: &surplus_wh,
                e_ms,
                top_pct: 0.0,
                trips,
                capacity_wh,
                eta: EV_CHARGE_EFFICIENCY,
                charge_w,
                window_days: EV_PLAN_LOOKAHEAD_DAYS,
                window_end_ms: (window_end < w_end).then_some(window_end),
            },
        );
        let (steps, reason) = match r {
            ValueSteps::MaxNotAboveMin => (json!([]), json!("max <= min")),
            ValueSteps::NoTripInWindow { .. } => (json!([]), json!("no trip in window")),
            ValueSteps::GridTooLarge => (json!([]), json!("grid too large")),
            ValueSteps::Steps { steps, .. } => {
                (Value::Array(steps.iter().map(|(b, v)| json!([jnum(*b), jnum(*v)])).collect()), Value::Null)
            }
        };
        *memo = Some((key, (steps, reason)));
    }
    memo.as_ref().map(|(_, v)| v.clone()).unwrap_or((json!([]), Value::Null))
}

/// Node `buildEvValueInputs({priceSlots, importCtOf, feedInCtOf, pvSlots, loadSlots, nowMs})`: Preise und
/// PV-Überschuss je Viertelstunde ab jetzt; `Null`, wenn kein Preis für die laufende Viertelstunde.
pub fn build_ev_value_inputs(
    price_slots: &Value,
    import_ct_of: &dyn Fn(&Value) -> f64,
    feed_in_ct_of: &dyn Fn(&Value) -> f64,
    pv_slots: &Value,
    load_slots: &Value,
    now_ms: f64,
) -> Value {
    let base_ms = (now_ms / SLOT_MS).floor() * SLOT_MS;
    let mut by_ms: HashMap<i64, &Value> = HashMap::new();
    for s in price_slots.as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let Some(ms) = date_parse(get(Some(s), "start")) else { continue };
        let step = date_parse(get(Some(s), "end")).map_or(f64::NAN, |e| e - ms);
        let n = if step.is_finite() && step > SLOT_MS { crate::jsx::round(step / SLOT_MS) as i64 } else { 1 };
        for k in 0..n {
            by_ms.insert((ms + k as f64 * SLOT_MS) as i64, s);
        }
    }
    let mut import_ct = Vec::new();
    let mut feed_in_ct = Vec::new();
    let mut ms = base_ms;
    while let Some(s) = by_ms.get(&(ms as i64)) {
        let imp = import_ct_of(s);
        let fit = feed_in_ct_of(s);
        if !imp.is_finite() || !fit.is_finite() {
            break;
        }
        import_ct.push(imp);
        feed_in_ct.push(fit);
        ms += SLOT_MS;
    }
    if import_ct.is_empty() {
        return Value::Null;
    }
    let mut load_at: HashMap<i64, f64> = HashMap::new();
    for s in load_slots.as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let p = number_undef_marke(get(Some(s), "powerW"));
        if let Some(ms) = date_parse(get(Some(s), "start"))
            && p.is_finite()
        {
            for k in 0..4 {
                load_at.insert((ms + f64::from(k) * SLOT_MS) as i64, p);
            }
        }
    }
    let mut known: HashMap<i64, f64> = HashMap::new();
    let mut entries: Vec<(f64, f64)> = Vec::new();
    for s in pv_slots.as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let Some(ms) = date_parse(get(Some(s), "start")) else { continue };
        let pv = number_undef_marke(get(Some(s), "powerW"));
        let Some(load) = load_at.get(&(ms as i64)) else { continue };
        if !pv.is_finite() || ms < base_ms {
            continue;
        }
        let wh = (pv - load).max(0.0) * (SLOT_MS / 3_600_000.0);
        known.insert(ms as i64, wh);
        entries.push((ms, wh));
    }
    let profile: HashMap<u32, f64> = median_surplus_profile(&entries).into_iter().collect();
    let surplus =
        build_surplus_series(base_ms, SLOT_MS, import_ct.len(), |ms| known.get(&(ms as i64)).copied(), |k| profile.get(&k).copied());
    let n = import_ct.len() as f64;
    let known_until = entries.iter().map(|e| e.0).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x))));
    obj(vec![
        ("baseMs", jnum(base_ms)),
        ("slotMs", jnum(SLOT_MS)),
        ("importCt", Value::Array(import_ct.into_iter().map(jnum).collect())),
        ("feedInCt", Value::Array(feed_in_ct.into_iter().map(jnum).collect())),
        ("surplusWh", Value::Array(surplus.into_iter().map(jnum).collect())),
        ("builtAt", jnum(now_ms)),
        ("untilMs", jnum(base_ms + n * SLOT_MS)),
        ("knownPvUntilMs", known_until.map_or(Value::Null, |m| jnum(m + SLOT_MS))),
    ])
}

/// Max-Ladestand, an dem DVhub das Laden beendet (Node `evMaxStopSocPct(state)`): nur wenn er gilt.
pub fn ev_max_stop_soc_pct(optimizer_state: &Value) -> Option<f64> {
    let t = optimizer_state.get("evTargets").filter(|t| truthy_undef_marke(Some(t)))?;
    let n = number_undef_marke(t.get("maxSocPct"));
    (is_true(t.get("maxActive")) && n.is_finite() && n < 100.0 + 1e-9).then_some(n)
}

//! Prognose-Push der EOS-Brücke (Node 84694cce `eos-forecast-bridge.js` `pushOnce`, Z. 1449–2050, mit `pushSoc`,
//! `syncControlHorizon`, `syncTailHours`, `recordPush`, `rememberFeedInBasis`, `priceSlotsForEos`,
//! `loadStoredRealPriceSlots`, `clearStaleEstimates`, `resolveFeedInMarketPremiumCtKwh`, `collectPlanningDeadlines`).
//!
//! Alles, was Node asynchron holt (Prognose, gespeicherte Preise, Preisausblick, Markt-/anzulegende Werte), holt der
//! Aufrufer vorher und gibt es in [`PushInput`] mit; Bausteine anderer Crates kommen über [`PushDeps`] (Ports).
//! EOS ist ein Rückruf mit Node-HTTP-Semantik (Status + Antworttext), im Dienst der OHMRAKEL-Kern im
//! Prozess. Die Wache (`guardedPush`, `gone()`) entfällt: Aufrufe im Prozess hängen nicht (A-P09-17).

use serde_json::{Map, Value, json};

use crate::eos_forecast_bridge as b;
use crate::jsv::{at, num, to_js_string, to_number, truthy};

/// Node `PRICE_SLOT_MS` (price-outlook.js).
const PRICE_SLOT_MS: f64 = 900_000.0;
const H: f64 = 3_600_000.0;
/// Node `RUN_START_MARGIN_MS`.
pub const RUN_START_MARGIN_MS: f64 = 60_000.0;
/// Node `EOS_DEFAULT_TAIL_HOURS`.
pub const EOS_DEFAULT_TAIL_HOURS: f64 = 48.0;
/// Node `EV_VALUE_PRICES_MAX_DAYS` (ev-targets.js).
pub const EV_VALUE_PRICES_MAX_DAYS: f64 = 12.5;
const PRICE_KEYS: [&str; 2] = ["elecprice_marketprice_wh", "feed_in_tariff_wh"];

/// Bausteine anderer Crates. Vorgaben = Node ohne den Baustein.
pub trait PushDeps {
    /// `resolveUserImportPriceCtKwhForSlot({ts, ct_kwh}, pricing, {timeZone})` (TariffModel, `dvhub-prices`).
    fn import_price_ct(&self, _ts: &Value, _ct_kwh: &Value, _pricing: &Value, _tz: &str) -> Option<f64> {
        None
    }
    /// `fillPriceSlotsFromOutlook(real, {outlook, untilMs, nowMs})` → `{slots, estimate, reason}` (`dvhub-prices`).
    fn fill_price_slots(&self, real: &[Value], _outlook: &Value, _until_ms: f64, _now_ms: f64) -> Value {
        json!({"slots": real, "estimate": null, "reason": "no_outlook"})
    }
    /// Anzulegender Wert ohne Betreiber-Vorgabe (`getApplicableValueSummary` + `summarizeWeightedApplicableValue`).
    fn applicable_value_ct(&self, _cfg: &Value) -> Option<f64> {
        None
    }
    /// Jahresmarktwert Solar des Vorjahres (`getSolarMarketValueSummary`).
    fn annual_market_value_ct(&self, _year: i32) -> Option<f64> {
        None
    }
    /// Heizstab-Reservierung (`reserveHeaterLoad` samt Geräteauswahl): `{slots, reservedWh, byDay}` oder `None`.
    fn reserve_heater_load(&self, _cfg: &Value, _input: &Value) -> Option<Value> {
        None
    }
    /// Nur Netzspeicher (`resolveStandbyW` + `buildGridStorageSeries`): `{pvSlots, loadSlots, gridStorage}` (`dvhub-grid`).
    fn grid_storage_series(&self, _cfg: &Value, _price_slots: &[Value], _now_ms: f64) -> Option<Value> {
        None
    }
    /// `configuredMaxSocPct(cfg.optimizer)` (`dvhub-ev`, `EvPlanInput`).
    fn configured_max_soc_pct(&self, _opt: &Value) -> Option<f64> {
        None
    }
    /// `buildEvValueInputs({priceSlots, importCtOf, feedInCtOf, pvSlots, loadSlots, nowMs})` (`dvhub-ev`, `EvPlanInput`);
    /// die Preisfunktionen geben NaN für Node-`null`.
    fn ev_value_inputs(
        &self,
        _price_slots: &Value,
        _import_ct_of: &dyn Fn(&Value) -> f64,
        _feed_in_ct_of: &dyn Fn(&Value) -> f64,
        _pv: &Value,
        _load: &Value,
        _now_ms: f64,
    ) -> Value {
        Value::Null
    }
    /// `resolveEvDeparture(cfg, nowMs)` in Node-Form (`dvhub-ev`, `EvPlanInput::departure`).
    fn ev_departure(&self, _cfg: &Value, _now_ms: f64) -> Value {
        Value::Null
    }
    /// Geräte-Teil von `collectPlanningDeadlines`.
    fn appliance_deadlines(&self, _cfg: &Value, _cycles_today: &Value, _now_ms: f64) -> Vec<(String, f64)> {
        Vec::new()
    }
    /// `planningSocPct(ctx)` (`SocHooks` aus `dvhub-core`), Rohwert.
    fn planning_soc_pct(&self) -> Value {
        Value::Null
    }
    /// `evSocForEos(ctx)` in Node-Form `{pct, source}`; `None` = kein Wert (`dvhub-ev`, `EvPlanInput::soc_for_eos`).
    fn ev_soc_for_eos(&self, _now_ms: f64) -> Option<Value> {
        None
    }
    /// Ladestand eines weiteren Autos (`ev22` …) für EOS, wie [`Self::ev_soc_for_eos`]; `None` = kein Wert.
    fn ev_car_soc_for_eos(&self, _car: &str, _now_ms: f64) -> Option<Value> {
        None
    }
    /// Kennungen der weiteren Autos (leer bei einem Auto).
    fn ev_extra_car_ids(&self, _cfg: &Value) -> Vec<String> {
        Vec::new()
    }
    /// `resolveEvDeparture` eines weiteren Autos in Node-Form (`dvhub-ev`, `EvPlanInput::departure` der Auto-Sicht).
    fn ev_car_departure(&self, _car: &str, _cfg: &Value, _now_ms: f64) -> Value {
        Value::Null
    }
    /// Eingestellter Höchst-Ladestand eines weiteren Autos (Config-Sicht des Autos, `configuredMaxSocPct`); `None` = keiner.
    fn ev_car_max_soc_pct(&self, _car: &str, _cfg: &Value) -> Option<f64> {
        None
    }
}

/// Leer: alle Bausteine fehlen.
pub struct NoPushDeps;
impl PushDeps for NoPushDeps {}

/// Vorab geholte Eingänge eines Pushs.
#[derive(Debug, Clone)]
pub struct PushInput {
    /// `Date.now()`.
    pub now_ms: f64,
    /// `false` = kein Prognose-Dienst (`forecastService.buildForecastResponse` fehlt).
    pub forecast_service: bool,
    /// `buildForecastResponse()`: `Ok(Antwort)` oder `Err(Fehlertext)`.
    pub forecast: Result<Value, String>,
    /// `telemetryStore.querySeries(price_ct_kwh …)`: Zeilen `{key, ts, value}` oder Fehlertext; `None` = kein Speicher.
    pub stored_rows: Option<Result<Vec<Value>, String>>,
    /// `priceOutlook.current(now)`; `None` = kein Dienst.
    pub outlook_current: Option<Value>,
}

/// Merker der Brücke über Pushes (Node: Closure von `createEosForecastBridge`).
#[derive(Debug, Clone)]
pub struct BridgeMem {
    pub started_at_ms: f64,
    pub last_horizon_hours: Option<f64>,
    pub last_prediction_hours: Option<f64>,
    pub logged_horizon_hours: Option<f64>,
    pub logged_prediction_hours: Option<f64>,
    pub last_tail_hours: Option<f64>,
    pub logged_tail_error: Option<String>,
}

impl BridgeMem {
    pub fn new(started_at_ms: f64) -> Self {
        Self {
            started_at_ms,
            last_horizon_hours: None,
            last_prediction_hours: None,
            logged_horizon_hours: None,
            logged_prediction_hours: None,
            last_tail_hours: None,
            logged_tail_error: None,
        }
    }
}

/// EOS-Aufruf: `(Methode, Pfad, Körper)` → `(Status, Antworttext)`.
pub type EosCall<'a> = dyn FnMut(&str, &str, Option<Value>) -> (u16, String) + 'a;

/// Node `sendEosRequest`-Ergebnis.
struct Res {
    ok: bool,
    data: Value,
    error: String,
}

fn iso(ms: f64) -> String {
    crate::jsv::iso(ms as i64)
}

fn iso_or_null(ms: f64) -> Value {
    if ms.is_finite() { json!(iso(ms)) } else { Value::Null }
}

fn parse(v: Option<&Value>) -> f64 {
    crate::jsv::date_parse(v).map_or(f64::NAN, |x| x as f64)
}

/// `encodeURIComponent`.
fn enc(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || "-_.!~*'()".contains(c) {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for byte in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

/// `realPriceCoverage(slots)` → `(end, stepMs)` (price-outlook.js).
pub fn real_price_coverage(slots: &[Value]) -> (f64, f64) {
    let mut starts: Vec<f64> = slots
        .iter()
        .filter(|s| truthy(Some(s)) && to_number(s.get("ctKwh")).is_finite())
        .map(|s| parse(s.get("start")))
        .filter(|t| t.is_finite())
        .collect();
    starts.sort_by(f64::total_cmp);
    starts.dedup();
    let Some(last) = starts.last().copied() else { return (f64::NEG_INFINITY, PRICE_SLOT_MS) };
    let mut step = f64::INFINITY;
    for w in starts.windows(2) {
        step = step.min(w[1] - w[0]);
    }
    if !step.is_finite() || step <= 0.0 {
        step = PRICE_SLOT_MS;
    }
    (last + step, step)
}

/// `obj?.key ?? null`.
fn or_null(v: Option<&Value>, key: &str) -> Value {
    v.and_then(|o| o.get(key)).filter(|x| !x.is_null()).cloned().unwrap_or(Value::Null)
}

fn opt_mut(state: &mut Value) -> &mut Map<String, Value> {
    if !state.is_object() {
        *state = json!({});
    }
    if !state.get("optimizer").is_some_and(Value::is_object) {
        state["optimizer"] = json!({});
    }
    state["optimizer"].as_object_mut().expect("optimizer ist ein Objekt")
}

/// Ein Push. Rückgabe wie Node `pushOnce` (mit `runReady`/`runBlockedBy`, wenn er bis zum Ende kam).
pub fn push_once(
    mem: &mut BridgeMem,
    cfg: &Value,
    state: &mut Value,
    inp: &PushInput,
    deps: &dyn PushDeps,
    eos: &mut EosCall<'_>,
    logs: &mut Vec<(String, Value)>,
) -> Value {
    push_once_as(None, mem, cfg, state, inp, deps, eos, logs)
}

/// Wie `push_once`, mit dem Planer, an den `eos` die Anfragen schickt (`upstream-genetic`/`ohmrakel42`): seine Ablage
/// meint der Merker der Viertelstunden-Aufteilung, auch bevor `optimizer.eos.flavor` erkannt ist (A-P14-23).
/// `None` = Planer aus `optimizer.eos.flavor`.
#[allow(clippy::too_many_arguments)]
pub fn push_once_as(
    engine: Option<&str>,
    mem: &mut BridgeMem,
    cfg: &Value,
    state: &mut Value,
    inp: &PushInput,
    deps: &dyn PushDeps,
    eos: &mut EosCall<'_>,
    logs: &mut Vec<(String, Value)>,
) -> Value {
    let now = inp.now_ms;
    let mut log = |t: &str, d: Value| logs.push((t.to_string(), d));
    if at(Some(cfg), &["optimizer", "eosProxy", "enabled"]) == Some(&Value::Bool(false)) {
        return json!({"ok": true, "pushed": [], "errors": {}, "skipped": "eosProxy.enabled=false"});
    }
    let blocked = |state: &Value| {
        at(Some(state), &["optimizer", "eos", "flavor"]).and_then(Value::as_str) == Some(crate::eos_ohmrakel::EOS_FLAVOR_OHMRAKEL42_UNCLEAR)
    };
    if blocked(state) {
        return record_push(state, now, json!({"ok": false, "pushed": [], "errors": {"eos": "eos_ohmrakel42_unclear"}}));
    }
    // Node `eosHttpRequest` (Schreibsperre bei unklarer Fassung; im Prozess immer OHMRAKEL42, A-P09-17).
    let mut req = |state: &Value, method: &str, path: &str, body: Option<Value>| -> Res {
        if method != "GET" && blocked(state) {
            return Res { ok: false, data: Value::Null, error: "eos_ohmrakel42_unclear".into() };
        }
        let (status, text) = eos(method, path, body);
        if !(200..300).contains(&status) {
            let cut: String = text.chars().take(300).collect();
            return Res { ok: false, data: Value::Null, error: format!("EOS HTTP {status}: {cut}") };
        }
        let data = if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::Null) };
        Res { ok: true, data, error: String::new() }
    };
    if !inp.forecast_service {
        let err = "forecastService.buildForecastResponse unavailable — bridge inactive";
        log("eos_forecast_bridge_skip", json!({"reason": err}));
        return record_push(state, now, json!({"ok": false, "pushed": [], "errors": {"bootstrap": err}}));
    }
    let forecast = match &inp.forecast {
        Ok(f) => f.clone(),
        Err(e) => {
            let err = format!("forecastService.buildForecastResponse failed: {e}");
            log("eos_forecast_bridge_error", json!({"reason": err}));
            return record_push(state, now, json!({"ok": false, "pushed": [], "errors": {"build": err}}));
        }
    };

    let PushSeries { real, pv, load_eos, price_ct, fill, estimate, heater, tz, elecprice, feed_in, basis_now, quarter_split } =
        prepare_push_series(cfg, state, inp, deps, &forecast, &mut log);
    let quarter_clear_err = clear_quarter_split_prices(state, engine, quarter_split, &elecprice, now, &mut req, &mut log);

    let data_ends = series_data_ends(&pv, &load_eos, &price_ct);

    let load_q = b::expand_hourly_to_quarter_hourly(&load_eos).unwrap_or_default();
    let mut tasks = vec![
        ("PVForecastImport", b::build_data_frame_body("pvforecast_ac_power", &pv, &tz), pv.len()),
        ("LoadImport", b::build_data_frame_body("loadforecast_power_w", &load_q, &tz), load_eos.len() * 4),
        ("ElecPriceImport", b::build_data_frame_body("elecprice_marketprice_wh", &elecprice, &tz), elecprice.len()),
    ];
    if !feed_in.is_empty() {
        tasks.push(("FeedInTariffImport", b::build_data_frame_body("feed_in_tariff_wh", &feed_in, &tz), feed_in.len()));
    }
    let (mut pushed, mut errors) = send_imports(state, &tasks, &basis_now, mem.started_at_ms, now, &mut req);
    if let Some(e) = quarter_clear_err {
        errors.insert(QUARTER_CLEAR_ERROR_KEY.into(), json!(e));
    }

    let real_only = |list: &[Value]| -> Vec<Value> { list.iter().filter(|s| !truthy(s.get("estimated"))).cloned().collect() };
    let (real_end, _) = real_price_coverage(&real);
    record_real_price_end(state, real_end, now);
    if let Some(e) = clear_price_estimates(state, cfg, estimate.as_ref(), real_end, now, &mut req, &mut log) {
        errors.insert("priceEstimateClear".into(), json!(e));
    }

    let horizon_lists: Vec<(&str, Option<Vec<Value>>)> = vec![
        ("Bezugspreis", Some(real_only(&elecprice))),
        ("Einspeisewert", (!feed_in.is_empty()).then(|| real_only(&feed_in))),
        ("PV", Some(b::pad_series_back_to_now(&pv, now))),
        ("Last", Some(load_q.clone())),
    ];
    let interval_sec = to_number(at(Some(cfg), &["optimizer", "eosOptimizationIntervalSec"]));
    let interval_ms = if [900.0, 1800.0, 3600.0].contains(&interval_sec) { interval_sec * 1000.0 } else { 3_600_000.0 };
    let known = interval_ms == 900_000.0 || interval_ms == 3_600_000.0;
    let earliest = if known { interval_ms } else { 3_600_000.0 };
    let latest = if known { interval_ms } else { 900_000.0 };
    let run_window = |t: f64| ((t / earliest).floor() * earliest, ((t + RUN_START_MARGIN_MS) / latest).floor() * latest);

    let (decision_window, _) = run_window(now);
    let decision = decide_push_horizon(
        cfg,
        state,
        now,
        deps,
        &HorizonSeries {
            lists: &horizon_lists,
            estimate: estimate.as_ref(),
            real: &real,
            elecprice: &elecprice,
            feed_in: &feed_in,
            pv: &pv,
            load_q: &load_q,
            decision_window,
        },
    );
    let horizon = sync_control_horizon(mem, cfg, state, &decision, now, &mut req, &mut log);
    if let Some(e) = horizon.get("error") {
        errors.insert("horizon".into(), e.clone());
    }
    let horizon_hours = horizon.get("hours").and_then(Value::as_f64);
    if at(Some(state), &["optimizer", "eosPriceTail"]).is_some_and(|x| truthy(Some(x))) {
        let (start, _) = run_window(now);
        let ctrl = horizon_hours.or_else(|| decision.get("hours").and_then(Value::as_f64)).filter(|h| h.is_finite());
        record_lookahead(state, cfg, start, ctrl, &data_ends);
    }

    // Darf ein Lauf auf diesem Stand rechnen?
    let blocked_by = run_blocked_by(&RunGate {
        real_end,
        errors: &errors,
        feed_in: &feed_in,
        horizon: &horizon,
        horizon_hours,
        horizon_lists: &horizon_lists,
        now,
        real: &real,
        price_ct: &price_ct,
        decision: &decision,
        run_window: &run_window,
    });

    let soc = push_soc(cfg, state, now, deps, &mut req);
    let soc_pushed = soc.pushed.len();
    pushed.extend(soc.pushed);
    let soc_err_n = soc.errors.len();
    for (k, v) in soc.errors {
        errors.insert(k, v);
    }
    let ok_all = pushed.len() == tasks.len() + soc_pushed
        && soc_err_n == 0
        && !errors.contains_key("priceEstimateClear")
        && !errors.contains_key(QUARTER_CLEAR_ERROR_KEY);
    let entry = forecast_bridge_entry(ok_all, &pushed, &errors, soc.skipped, &heater, estimate.as_ref(), &fill.tail);
    log("eos_forecast_bridge", entry);
    let mut res = record_push(
        state,
        now,
        json!({"ok": ok_all, "pushed": pushed, "errors": errors, "priceEstimate": estimate.clone().unwrap_or(Value::Null)}),
    );
    res["runReady"] = json!(blocked_by.is_none());
    res["runBlockedBy"] = blocked_by.map_or(Value::Null, Value::from);
    res
}

/// Ergänzt die Preise aus dem Speicher um die gespeicherten aus der Datenbank, wenn diese weiter reichen (Node `pushOnce`).
fn merge_stored_prices(mut real: Vec<Value>, inp: &PushInput, now: f64, log: &mut impl FnMut(&str, Value)) -> Vec<Value> {
    let mem_end = b::contiguous_price_end_ms(&real, now);
    let stored = load_stored_real_price_slots(inp.stored_rows.as_ref(), now, log);
    let stored_end = b::contiguous_price_end_ms(&stored, now);
    if stored_end.is_finite() && (!mem_end.is_finite() || stored_end > mem_end) {
        let mut merged = stored.clone();
        let mut mode = if mem_end.is_finite() { "extend" } else { "replace" };
        if mem_end.is_finite() && real_price_coverage(&real).1 == real_price_coverage(&stored).1 {
            let in_memory: Vec<f64> = real.iter().map(|x| parse(x.get("start"))).collect();
            let has = |t: f64| in_memory.iter().any(|m| m == &t || (m.is_nan() && t.is_nan()));
            merged = real.clone();
            merged.extend(
                stored
                    .iter()
                    .filter(|x| {
                        let t = parse(x.get("start"));
                        t >= mem_end && !has(t)
                    })
                    .cloned(),
            );
            mode = "append";
        }
        log(
            "eos_prices_from_store",
            json!({"mode": mode, "slots": stored.len(), "from": stored[0]["start"], "until": iso(stored_end),
                   "memoryUntil": iso_or_null(mem_end)}),
        );
        real = merged;
    }
    real
}

/// Merkt Preisschätzung und Preisschwanz dieses Pushs im Zustand (`optimizer.eosPriceEstimate`, `eosPriceTail`).
fn record_price_estimate(state: &mut Value, real: &[Value], fill: &PriceFill, estimate: Option<&Value>, now: f64) {
    let (real_end, _) = real_price_coverage(real);
    let o = opt_mut(state);
    o.insert("eosPriceEstimate".into(), estimate.cloned().unwrap_or(Value::Null));
    let mut tail = fill.tail.as_object().cloned().unwrap_or_default();
    let e = estimate;
    tail.insert("from".into(), or_null(e, "from"));
    tail.insert("until".into(), or_null(e, "until"));
    tail.insert("slots".into(), e.and_then(|x| x.get("estimatedSlots")).filter(|x| !x.is_null()).cloned().unwrap_or(json!(0)));
    tail.insert("leadDaysMax".into(), or_null(e, "leadDaysMax"));
    tail.insert("realUntil".into(), iso_or_null(real_end));
    tail.insert("at".into(), num(now));
    o.insert("eosPriceTail".into(), Value::Object(tail));
    if estimate.is_some() {
        o.insert("eosEstimatesClearedAt".into(), Value::Null);
    }
}

/// Heizstab: erwarteter Verbrauch als Last (Port); merkt die Reservierung in `optimizer.heaterReservation`.
fn reserve_heater_load(
    cfg: &Value,
    state: &mut Value,
    deps: &dyn PushDeps,
    load: &[Value],
    pv: &[Value],
    feed_in: &[Value],
    now: f64,
) -> (Vec<Value>, Value) {
    let mut load_eos = load.to_vec();
    let mut heater = Value::Null;
    if at(Some(cfg), &["optimizer", "heaterLoadReservation"]) != Some(&Value::Bool(false)) {
        let input = json!({"loadSlots": load, "pvSlots": pv, "feedInSlots": feed_in, "nowMs": num(now),
                           "deliveredToday": or_obj(at(Some(state), &["optimizer", "heaterEnergyToday"]))});
        if let Some(r) = deps.reserve_heater_load(cfg, &input)
            && to_number(r.get("reservedWh")) > 0.0
        {
            load_eos = b::slots_of(r.get("slots")).to_vec();
            heater = json!({"reservedWh": r["reservedWh"], "byDay": r["byDay"]});
        }
    }
    opt_mut(state).insert("heaterReservation".into(), heater.clone());
    (load_eos, heater)
}

/// Eingaben der E-Auto-Wertgrundlage aus dem Stand dieses Pushs.
struct EvValueCtx<'a> {
    outlook: Option<&'a Value>,
    real: &'a [Value],
    pv: &'a [Value],
    load_eos: &'a [Value],
    grid_storage: &'a Value,
    now: f64,
}

/// E-Auto-Wertgrundlage (Port, `dvhub-ev`): `optimizer.evValueInputs` bei SoC-Wert-Planung, sonst null.
fn record_ev_value_inputs(
    state: &mut Value,
    cfg: &Value,
    deps: &dyn PushDeps,
    c: &EvValueCtx<'_>,
    import_ct_of: &impl Fn(&Value) -> Option<f64>,
    feed_in_ct_of: &impl Fn(&Value) -> Option<f64>,
) {
    let opt_cfg = cfg.get("optimizer").cloned().unwrap_or(json!({}));
    let mut ev_value = Value::Null;
    // Wertstufen braucht jedes Auto mit Höchst-Ladestand, auch nur ein weiteres (dvhub#34); ohne weitere Autos wie Node.
    let any_max = || {
        deps.configured_max_soc_pct(&opt_cfg).is_some()
            || deps.ev_extra_car_ids(cfg).iter().any(|c| deps.ev_car_max_soc_pct(c, cfg).is_some())
    };
    if opt_cfg.get("eosOptimizeEv") == Some(&Value::Bool(true))
        && any_max()
        && at(Some(state), &["optimizer", "eos", "evSocValue"]) == Some(&Value::Bool(true))
        && c.grid_storage.is_null()
    {
        let long = match c.outlook {
            Some(o) => {
                b::slots_of(deps.fill_price_slots(c.real, o, c.now + EV_VALUE_PRICES_MAX_DAYS * 86_400_000.0, c.now).get("slots")).to_vec()
            }
            None => c.real.to_vec(),
        };
        // Mit Bändern dieselben Viertelstunden-Preise wie die Reihe an den Planer (A-P14-23).
        let empty = json!({});
        let pricing = cfg.get("userEnergyPricing").filter(|x| truthy(Some(x))).unwrap_or(&empty);
        let long = quarter_hour_price_slots(&long, pricing).into_owned();
        let imp = |s: &Value| import_ct_of(s).unwrap_or(f64::NAN);
        let feed = |s: &Value| feed_in_ct_of(s).unwrap_or(f64::NAN);
        ev_value = deps.ev_value_inputs(&json!(long), &imp, &feed, &json!(c.pv), &json!(c.load_eos), c.now);
    }
    opt_mut(state).insert("evValueInputs".into(), ev_value);
}

/// Schickt die Datenrahmen an EOS (PV, Last, Bezugspreis, Einspeisewert) und sammelt Erfolge und Fehler je Anbieter.
fn send_imports(
    state: &mut Value,
    tasks: &[(&str, Option<Value>, usize)],
    basis_now: &Value,
    started_at: f64,
    now: f64,
    req: &mut impl FnMut(&Value, &str, &str, Option<Value>) -> Res,
) -> (Vec<Value>, Map<String, Value>) {
    let mut pushed: Vec<Value> = Vec::new();
    let mut errors = Map::new();
    for (provider, body, rows) in tasks {
        if *rows == 0 {
            errors.insert((*provider).into(), json!("no slots available — skipping"));
            continue;
        }
        let path = format!("/v1/prediction/import/{provider}?force_enable=true");
        let res = req(state, "PUT", &path, Some(body.clone().unwrap_or(Value::Null)));
        if res.ok {
            pushed.push(json!(format!("{provider}({rows})")));
        } else {
            errors.insert((*provider).into(), json!(res.error));
        }
        if res.ok && *provider == "FeedInTariffImport" {
            remember_feed_in_basis(state, basis_now, started_at, now);
        }
    }
    (pushed, errors)
}

/// Merkt das Ende der echten Preise und die letzten 16 Enden (`eosRealPriceEnd`, `eosRealPriceEnds`).
fn record_real_price_end(state: &mut Value, real_end: f64, now: f64) {
    if real_end.is_finite() {
        let end_iso = iso(real_end);
        let o = opt_mut(state);
        o.insert("eosRealPriceEnd".into(), json!(end_iso));
        let mut hist: Vec<Value> = o.get("eosRealPriceEnds").and_then(Value::as_array).cloned().unwrap_or_default();
        if hist.last().is_none_or(|l| l.get("end") != Some(&json!(end_iso))) {
            hist.push(json!({"at": num(now), "end": end_iso}));
            let skip = hist.len().saturating_sub(16);
            hist.drain(..skip);
            o.insert("eosRealPriceEnds".into(), Value::Array(hist));
        }
    }
}

/// Bis wohin der Plan reicht und was ihn begrenzt (`eosPriceTail.lookahead`).
fn record_lookahead(state: &mut Value, cfg: &Value, start: f64, ctrl: Option<f64>, data_ends: &[(&str, f64)]) {
    let mut ends: Vec<(&str, f64)> = vec![("prediction", start + b::resolve_eos_prediction_hours(cfg) * H)];
    let tail_end = ctrl.map(|c| start + (c + b::resolve_eos_tail_hours(cfg).unwrap_or(EOS_DEFAULT_TAIL_HOURS)) * H);
    if let Some(t) = tail_end {
        ends.push(("tail", t));
    }
    ends.extend(data_ends.iter().copied());
    let get = |k: &str| ends.iter().find(|(n, _)| *n == k).map(|(_, v)| *v);
    let mut limited = "prediction";
    for k in ["tail", "prices", "pv", "load"] {
        let Some(v) = get(k) else { continue };
        if k == "tail" && !v.is_finite() {
            continue;
        }
        if v < get(limited).unwrap_or(f64::NAN) {
            limited = k;
        }
    }
    let iso_k = |k: &str| get(k).map_or(Value::Null, iso_or_null);
    let look = json!({"until": iso_k(limited), "limitedBy": limited, "predictionUntil": iso_k("prediction"),
                  "tailUntil": iso_k("tail"), "pvUntil": iso_k("pv"), "loadUntil": iso_k("load"), "pricesUntil": iso_k("prices")});
    if let Some(t) = opt_mut(state).get_mut("eosPriceTail").and_then(Value::as_object_mut) {
        t.insert("lookahead".into(), look);
    }
}

/// Protokolleintrag `eos_forecast_bridge` eines Pushs.
fn forecast_bridge_entry(
    ok_all: bool,
    pushed: &[Value],
    errors: &Map<String, Value>,
    soc_skipped: Option<&str>,
    heater: &Value,
    estimate: Option<&Value>,
    fill_tail: &Value,
) -> Value {
    let mut entry = Map::new();
    entry.insert("ok".into(), json!(ok_all));
    entry.insert("pushed".into(), json!(pushed));
    entry.insert("errors".into(), Value::Object(errors.clone()));
    if let Some(s) = soc_skipped {
        entry.insert("socSkipped".into(), json!(s));
    }
    if !heater.is_null() {
        entry.insert("heaterReservedWh".into(), heater["byDay"].clone());
    }
    if let Some(e) = estimate {
        for (k, src) in [("estimatedPriceSlots", "estimatedSlots"), ("estimatedPriceFrom", "from"), ("estimatedPriceMethod", "method")] {
            if let Some(v) = e.get(src) {
                entry.insert(k.into(), v.clone());
            }
        }
        entry.insert("estimatedPriceIssuedAt".into(), or_null(Some(e), "issuedAt"));
    } else if truthy(Some(fill_tail)) {
        entry.insert("priceTailMissing".into(), fill_tail.get("why").cloned().unwrap_or(Value::Null));
        if let Some(s) = fill_tail.get("status") {
            entry.insert("priceOutlookStatus".into(), s.clone());
        }
    }
    Value::Object(entry)
}

/// Stand dieses Pushs, nach dem sich entscheidet, ob ein Lauf rechnen darf.
struct RunGate<'a> {
    real_end: f64,
    errors: &'a Map<String, Value>,
    feed_in: &'a [Value],
    horizon: &'a Value,
    horizon_hours: Option<f64>,
    horizon_lists: &'a [(&'a str, Option<Vec<Value>>)],
    now: f64,
    real: &'a [Value],
    price_ct: &'a [Value],
    decision: &'a Value,
    run_window: &'a dyn Fn(f64) -> (f64, f64),
}

/// Grund, warum auf diesem Stand kein Lauf rechnen darf (`None` = Lauf bereit).
fn run_blocked_by(g: &RunGate<'_>) -> Option<String> {
    let RunGate { real_end, errors, feed_in, horizon, horizon_hours, horizon_lists, now, real, price_ct, decision, run_window } = *g;
    let dash = |ms: f64| if ms.is_finite() { iso(ms) } else { "—".to_string() };
    let hours_txt = |h: f64| to_js_string(Some(&num(h)));
    let mut blocked_by: Option<String> = None;
    if !real_end.is_finite() {
        blocked_by = Some("keine echten Preise".into());
    } else if errors.contains_key("ElecPriceImport") || (!feed_in.is_empty() && errors.contains_key("FeedInTariffImport")) {
        let parts: Vec<String> = ["ElecPriceImport", "FeedInTariffImport"]
            .iter()
            .filter_map(|k| errors.get(*k).map(|v| format!("{k}: {}", to_js_string(Some(v)))))
            .collect();
        blocked_by = Some(parts.join("; "));
    } else if let Some(e) = errors.get(QUARTER_CLEAR_ERROR_KEY) {
        // Alte Viertelstunden-Bandpreise stehen noch in der Ablage (A-P14-23): kein Lauf mit gemischten Tarifen.
        blocked_by = Some(format!("{QUARTER_CLEAR_ERROR_KEY}: {}", to_js_string(Some(e))));
    } else if horizon_hours.is_none() {
        let skipped = horizon.get("skipped").and_then(Value::as_str);
        let gaps: Vec<&str> = if skipped == Some("no prices") {
            horizon_lists
                .iter()
                .filter(|(_, l)| {
                    l.as_ref().is_some_and(|l| {
                        l.iter().any(|x| to_number(x.get("powerW")).is_finite())
                            && b::compute_control_horizon_hours(&[l.as_slice()], now, PRICE_SLOT_MS, b::CONTROL_HORIZON_ABS_MAX_H).is_none()
                    })
                })
                .map(|(n, _)| *n)
                .collect()
        } else {
            Vec::new()
        };
        blocked_by = Some(if gaps.is_empty() {
            let why = horizon.get("error").and_then(Value::as_str).filter(|e| !e.is_empty()).or(skipped).unwrap_or("undefined");
            format!("Steuerzeitraum nicht gesetzt ({why})")
        } else {
            format!("Steuerzeitraum nicht gesetzt ({} deckt jetzt nicht ab)", gaps.join(", "))
        });
    } else if let Some(h) = horizon_hours {
        let (ws, latest_start) = run_window(now);
        let covered = b::contiguous_price_end_ms(real, ws);
        if decision.get("estimatedFrom").is_some_and(|x| truthy(Some(x))) {
            let sent_end = b::contiguous_price_end_ms(price_ct, ws);
            if latest_start + h * H > sent_end {
                let why =
                    if decision.get("reason") == Some(&json!("price_forecast")) { "bis in die Preisprognose" } else { "E-Auto-Frist" };
                blocked_by = Some(format!(
                    "Steuerzeitraum ({} h, {why}) reicht über die gesendeten Preise hinaus (lückenlos bis {})",
                    hours_txt(h),
                    dash(sent_end)
                ));
            } else if latest_start + H > covered {
                blocked_by = Some(format!("echte Preise decken den Laufbeginn nicht (lückenlos bis {})", dash(covered)));
            }
        } else if latest_start + h * H > covered {
            blocked_by =
                Some(format!("Steuerzeitraum ({} h) reicht über die echten Preise hinaus (lückenlos bis {})", hours_txt(h), dash(covered)));
        }
    }
    blocked_by
}

/// Eingaben der Steuerzeitraum-Entscheidung dieses Pushs.
struct HorizonSeries<'a> {
    lists: &'a [(&'a str, Option<Vec<Value>>)],
    estimate: Option<&'a Value>,
    real: &'a [Value],
    elecprice: &'a [Value],
    feed_in: &'a [Value],
    pv: &'a [Value],
    load_q: &'a [Value],
    decision_window: f64,
}

/// Steuerzeitraum aus den echten Reihen entscheiden, mit Schätzung bis zur E-Auto-Frist/in die Prognose verlängern.
fn decide_push_horizon(cfg: &Value, state: &Value, now: f64, deps: &dyn PushDeps, h: &HorizonSeries<'_>) -> Value {
    let max_hours = b::resolve_control_horizon_max_hours(cfg);
    let lists: Vec<&[Value]> = h.lists.iter().filter_map(|(_, l)| l.as_deref()).collect();
    let real_hours = b::compute_control_horizon_hours(&lists, now, PRICE_SLOT_MS, max_hours);
    let deadlines = collect_planning_deadlines(cfg, state, now, deps);
    let mut decision = b::decide_control_horizon(real_hours, b::control_horizon_mode(cfg), &deadlines, h.decision_window);
    if let Some(est) = h.estimate {
        let pv_pad = b::pad_series_back_to_now(h.pv, now);
        let mut full_lists: Vec<&[Value]> = vec![h.elecprice];
        if !h.feed_in.is_empty() {
            full_lists.push(h.feed_in);
        }
        full_lists.push(&pv_pad);
        full_lists.push(h.load_q);
        let full_hours = b::compute_control_horizon_hours(&full_lists, now, PRICE_SLOT_MS, max_hours);
        let est_from = est.get("from");
        decision = b::extend_for_ev_deadline(
            &decision,
            &b::EvDeadlineInput {
                ev_at_ms: deadlines.iter().filter(|d| d.kind == "ev").map(|d| d.at_ms).reduce(f64::max),
                full_hours,
                window_start_ms: h.decision_window,
                real_covered_end_ms: Some(b::contiguous_price_end_ms(h.real, h.decision_window)),
                estimated_from: est_from,
            },
        );
        decision = b::extend_into_forecast(&decision, full_hours, est_from);
    }
    decision
}

/// Reihen, die ein Push an EOS schickt, samt dem, was daraus im Zustand und im Protokoll landet.
struct PushSeries {
    real: Vec<Value>,
    pv: Vec<Value>,
    load_eos: Vec<Value>,
    price_ct: Vec<Value>,
    fill: PriceFill,
    estimate: Option<Value>,
    heater: Value,
    tz: String,
    elecprice: Vec<Value>,
    feed_in: Vec<Value>,
    basis_now: Value,
    /// Bezugspreis-Reihe aus stündlichen Zeilen in Viertelstunden geteilt (Bänder, A-P14-23).
    quarter_split: bool,
}

/// Zustandsmerker je Planer (`optimizer.eos.flavor`, getrennte Ablagen): der letzte Push an diesen Planer hat stündliche
/// Zeilen mit Bändern in Viertelstunden geteilt (A-P14-23).
const QUARTER_SPLIT_KEY: &str = "eosPriceQuarterSplit";

/// Fehler-Schlüssel, wenn das Löschen alter Viertelstunden-Bandpreise scheitert (sperrt den Lauf).
const QUARTER_CLEAR_ERROR_KEY: &str = "priceQuarterClear";

/// Ältester Zeitpunkt, den die Ablage des Planers noch hält (`PRED_KEEP_MS` = 2 Tage), mit einem Tag Reserve.
const QUARTER_CLEAR_BACK_MS: f64 = 3.0 * 86_400_000.0;

/// Die Prognose-Ablage des Planers mischt Importe (gleiche Zeitpunkte werden ersetzt, andere bleiben, Vergangenes zwei
/// Tage lang). Teilt dieser Push nicht mehr in Viertelstunden, der letzte an denselben Planer aber schon, stünden alte
/// Bandpreise zu :15/:30/:45 weiter dort (und der Planer läse die ganze Spalte im 15-min-Raster): vor dem Import die
/// Bezugspreise samt behaltener Vergangenheit löschen. Der Merker steht nur, solange geteilt wird (ohne Bänder nie).
fn clear_quarter_split_prices(
    state: &mut Value,
    engine: Option<&str>,
    split: bool,
    elecprice: &[Value],
    now: f64,
    req: &mut impl FnMut(&Value, &str, &str, Option<Value>) -> Res,
    log: &mut impl FnMut(&str, Value),
) -> Option<String> {
    // Der Planer, den der Dienst anspricht, ist schon vor der Erkennung (`optimizer.eos.flavor`) bekannt; nur ohne ihn
    // (Aufruf über `push_once`) gilt die erkannte Fassung.
    let engine = engine
        .map(str::to_string)
        .or_else(|| at(Some(state), &["optimizer", "eos", "flavor"]).and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    let marked = |state: &Value, e: &str| at(Some(state), &["optimizer", QUARTER_SPLIT_KEY, e]) == Some(&Value::Bool(true));
    // Ohne bekannten Planer steht der Merker unter "" – er gilt dann für den Planer, der jetzt antwortet.
    let was = marked(state, &engine) || marked(state, "");
    if split {
        if !marked(state, &engine) {
            let o = opt_mut(state);
            if !o.get(QUARTER_SPLIT_KEY).is_some_and(Value::is_object) {
                o.insert(QUARTER_SPLIT_KEY.into(), json!({}));
            }
            o[QUARTER_SPLIT_KEY].as_object_mut().expect("Objekt").insert(engine, json!(true));
        }
        return None;
    }
    if !was {
        return None;
    }
    let first = elecprice.iter().map(|s| parse(s.get("start"))).filter(|t| t.is_finite()).fold(now, f64::min);
    let start = first.min(now - QUARTER_CLEAR_BACK_MS);
    let end = now + b::PRICE_FILL_MAX_MS + H;
    let path = format!("/v1/prediction/range?key={}&start_datetime={}&end_datetime={}", PRICE_KEYS[0], enc(&iso(start)), enc(&iso(end)));
    let res = req(state, "DELETE", &path, None);
    if res.ok || res.error.contains("HTTP 404") {
        let o = opt_mut(state);
        let empty = o.get_mut(QUARTER_SPLIT_KEY).and_then(Value::as_object_mut).is_none_or(|m| {
            m.remove(&engine);
            m.remove("");
            m.is_empty()
        });
        if empty {
            o.remove(QUARTER_SPLIT_KEY);
        }
        None
    } else {
        log("eos_price_quarter_clear_error", json!({"from": iso(start), "until": iso(end), "error": res.error}));
        Some(res.error)
    }
}

/// Preis-, PV-, Last- und Einspeisereihen eines Pushs aufbauen (Speicher + gespeicherte Preise, Schätzung, Netzspeicher,
/// Heizstab, E-Auto-Wert).
fn prepare_push_series(
    cfg: &Value,
    state: &mut Value,
    inp: &PushInput,
    deps: &dyn PushDeps,
    forecast: &Value,
    log: &mut impl FnMut(&str, Value),
) -> PushSeries {
    let now = inp.now_ms;
    // Echte Preise: Speicher, dahinter (oder statt) die gespeicherten aus der Datenbank.
    let slots_at = |path: &[&str]| -> Vec<Value> {
        let v = at(Some(forecast), path);
        if v.is_some_and(|x| truthy(Some(x))) { b::slots_of(v).to_vec() } else { Vec::new() }
    };
    let real = merge_stored_prices(slots_at(&["price", "slots"]), inp, now, log);
    let mut pv = b::keep_on_grid_slots(&slots_at(&["pv", "slots"]), 15 * 60_000);
    let mut load = b::pad_slots_back_to_now(&slots_at(&["load", "slots"]), now, 2.0);
    let triggers = crate::eos_horizon_hint::dvhub_triggers_eos_runs(Some(cfg));
    let supported = at(Some(state), &["optimizer", "eos", "supported"]) == Some(&Value::Bool(true));
    let fill = price_slots_for_eos(
        &real,
        &pv,
        &load,
        now,
        triggers && supported,
        b::resolve_eos_prediction_hours(cfg) * H,
        inp.outlook_current.as_ref(),
        deps,
    );
    let price_ct = fill.slots.clone();
    let estimate = fill.estimate.clone().filter(|e| truthy(Some(e)));
    record_price_estimate(state, &real, &fill, estimate.as_ref(), now);
    // Nur Netzspeicher: PV = 0, Verbrauch = Ruhebedarf (Port, `dvhub-grid`).
    let mut grid_storage = Value::Null;
    if at(Some(cfg), &["optimizer", "gridStorageOnly"]) == Some(&Value::Bool(true))
        && let Some(gs) = deps.grid_storage_series(cfg, &price_ct, now)
    {
        pv = b::slots_of(gs.get("pvSlots")).to_vec();
        load = b::slots_of(gs.get("loadSlots")).to_vec();
        grid_storage = gs.get("gridStorage").cloned().unwrap_or(Value::Null);
    }
    opt_mut(state).insert("gridStorage".into(), grid_storage.clone());
    // Node `eos-forecast-bridge.js:1569` (`const tz = cfg?.optimizer?.timezone || 'Europe/Berlin'`; JS-`||` = Fallback
    // bei falsy-Wert): diese Zone rechnet den Bezugspreis je Slot (`:1595–1598` `{ timeZone: tz }`, P09b-5) und steht
    // auch im Datenrahmen-Kopf (`build_data_frame_body`).
    let tz_v = at(Some(cfg), &["optimizer", "timezone"]).filter(|x| truthy(Some(x)));
    let tz = tz_v.map_or_else(|| "Europe/Berlin".to_string(), |v| to_js_string(Some(v)));

    let empty = json!({});
    let pricing = cfg.get("userEnergyPricing").filter(|x| truthy(Some(x))).unwrap_or(&empty);
    let import_ct_of = |s: &Value| -> Option<f64> {
        let ct = deps.import_price_ct(s.get("start").unwrap_or(&Value::Null), s.get("ctKwh").unwrap_or(&Value::Null), pricing, &tz);
        let ct = ct.filter(|c| c.is_finite()).unwrap_or_else(|| to_number(s.get("ctKwh")));
        ct.is_finite().then_some(ct)
    };
    let quarters = quarter_hour_price_slots(&price_ct, pricing);
    let quarter_split = matches!(quarters, std::borrow::Cow::Owned(_));
    let elecprice: Vec<Value> = quarters
        .iter()
        .filter(|s| truthy(Some(s)) && s.get("start").is_some_and(|x| truthy(Some(x))))
        .filter_map(|s| import_ct_of(s).map(|ct| with_est(s, ct / 100.0 / 1000.0)))
        .collect();

    let FeedInSeries { tariff, feed_in_spot, factor, premium, slots: feed_in, basis_now, fixed_from } =
        build_feed_in_series(cfg, &price_ct, now, deps, log);
    let feed_in_ct_of = |s: &Value| match to_number(s.get("ctKwh")) {
        spot if before_fixed(s, fixed_from) && spot.is_finite() => Some(spot),
        _ => feed_in_ct(s, &tariff, feed_in_spot, factor, premium),
    };

    let (load_eos, heater) = reserve_heater_load(cfg, state, deps, &load, &pv, &feed_in, now);

    // E-Auto-Wertgrundlage (Port, `dvhub-ev`).
    record_ev_value_inputs(
        state,
        cfg,
        deps,
        &EvValueCtx { outlook: fill.outlook.as_ref(), real: &real, pv: &pv, load_eos: &load_eos, grid_storage: &grid_storage, now },
        &import_ct_of,
        &feed_in_ct_of,
    );
    PushSeries { real, pv, load_eos, price_ct, fill, estimate, heater, tz, elecprice, feed_in, basis_now, quarter_split }
}

/// Hat die Preis-Einstellung zeitvariable Bänder (`timeBands` im Standard-Tarif oder in einem Zeitraum, A-P14-22)?
fn has_time_bands(pricing: &Value) -> bool {
    let non_empty = |v: &Value| v.get("timeBands").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    non_empty(pricing) || pricing.get("periods").and_then(Value::as_array).is_some_and(|ps| ps.iter().any(non_empty))
}

/// Rust-eigen (A-P14-23): Mit Bändern geht eine Marktzeile, die länger als 15 min gilt (stündliche Zeilen), als
/// Viertelstunden in die Bezugspreis-Reihe – jede mit ihrem eigenen Bandpreis, sonst ginge ein Band wie 10:15–10:45
/// verloren (der Planer liest die Reihe im 15-min-Raster genau, im Stundenraster als Mittel). Die Dauer einer Zeile wie
/// beim Lesen im Planer (`bounded_forecast_array`): Raster = kleinster Abstand, höchstens 1 h, bis zur nächsten Zeile.
/// Ohne Bänder oder bei viertelstündlicher Reihe unverändert; der Horizont bleibt gleich.
fn quarter_hour_price_slots<'a>(price_ct: &'a [Value], pricing: &Value) -> std::borrow::Cow<'a, [Value]> {
    const Q: f64 = 900_000.0;
    if !has_time_bands(pricing) {
        return std::borrow::Cow::Borrowed(price_ct);
    }
    let start_of = |s: &Value| -> f64 {
        if truthy(Some(s)) && s.get("start").is_some_and(|x| truthy(Some(x))) { parse(s.get("start")) } else { f64::NAN }
    };
    let mut starts: Vec<f64> = price_ct.iter().map(start_of).filter(|t| t.is_finite()).collect();
    starts.sort_by(f64::total_cmp);
    starts.dedup();
    let cadence = starts.windows(2).map(|w| w[1] - w[0]).fold(H, f64::min);
    if cadence <= Q {
        return std::borrow::Cow::Borrowed(price_ct);
    }
    let mut out = Vec::with_capacity(price_ct.len() * 4);
    for s in price_ct {
        let t = start_of(s);
        if !t.is_finite() {
            out.push(s.clone());
            continue;
        }
        let next = starts.get(starts.partition_point(|x| *x <= t)).copied().unwrap_or(f64::INFINITY);
        let end = (t + cadence).min(next);
        let mut q = t;
        while q < end {
            let mut m = s.as_object().cloned().unwrap_or_default();
            m.insert("start".into(), json!(iso(q)));
            if m.contains_key("end") {
                m.insert("end".into(), json!(iso(q + Q)));
            }
            out.push(Value::Object(m));
            q += Q;
        }
    }
    std::borrow::Cow::Owned(out)
}

/// Ergebnis von `build_feed_in_series`.
struct FeedInSeries {
    tariff: Value,
    feed_in_spot: bool,
    factor: f64,
    premium: f64,
    slots: Vec<Value>,
    basis_now: Value,
    /// Beginn einer eingetragenen festen Vergütung („gilt ab“, Issue #49): Davor zählt der Börsenpreis.
    fixed_from: Option<i64>,
}

/// Gilt die feste Vergütung am Slot `s` noch nicht?
fn before_fixed(s: &Value, fixed_from: Option<i64>) -> bool {
    fixed_from.is_some_and(|from| parse(s.get("start")) < from as f64)
}

/// Einspeisewert-Reihe nach Tarifart (fest oder Spot mit Faktor und Marktprämie) samt Grundlage für `eosFeedInBasis`.
fn build_feed_in_series(cfg: &Value, price_ct: &[Value], now: f64, deps: &dyn PushDeps, log: &mut impl FnMut(&str, Value)) -> FeedInSeries {
    let tariff = at(Some(cfg), &["optimizer", "tariff"]).filter(|x| truthy(Some(x))).cloned().unwrap_or(json!({}));
    let mode = tariff.get("feedInMode").filter(|x| truthy(Some(x))).map_or_else(|| "fixed".into(), |m| to_js_string(Some(m)));
    let feed_in_spot = mode.to_lowercase() == "spot";
    let factor = {
        let f = to_number(tariff.get("feedInSpotFactor"));
        if f.is_finite() { f } else { 1.0 }
    };
    let premium = resolve_feed_in_market_premium(cfg, &tariff, now, deps, log);
    let fixed_from = dvhub_config::fixed_feed_in::FixedFeedIn::from_config(cfg).and_then(|f| f.from_ms);
    let feed_in: Vec<Value> = if feed_in_spot {
        price_ct
            .iter()
            .filter(|s| truthy(Some(s)) && s.get("start").is_some_and(|x| truthy(Some(x))) && to_number(s.get("ctKwh")).is_finite())
            .map(|s| {
                let spot = to_number(s.get("ctKwh"));
                let p = if premium > 0.0 && spot >= 0.0 {
                    (spot * factor + premium) / 100.0 / 1000.0
                } else {
                    (spot / 100.0 / 1000.0) * factor
                };
                with_est(s, p)
            })
            .collect()
    } else {
        let mut slots = b::fixed_feed_in_slots(price_ct, Some(&tariff));
        if fixed_from.is_some() {
            let spot: std::collections::HashMap<&str, f64> =
                price_ct.iter().filter_map(|s| Some((s.get("start")?.as_str()?, to_number(s.get("ctKwh"))))).collect();
            for s in slots.iter_mut().filter(|s| before_fixed(s, fixed_from)) {
                let ct = s["start"].as_str().and_then(|t| spot.get(t)).copied().filter(|c| c.is_finite());
                if let Some(ct) = ct {
                    s["powerW"] = num(ct / 100.0 / 1000.0);
                }
            }
        }
        slots
    };
    let basis_now = if !feed_in_spot && fixed_from.is_some_and(|from| now < from as f64) {
        // Beginnt der feste Satz mitten in der Prognose, gibt es keine Grundlage für den ganzen Plan.
        if feed_in.iter().all(|s| before_fixed(s, fixed_from)) { json!({"feedIn": "spot"}) } else { json!({}) }
    } else if feed_in_spot {
        json!({"feedIn": if premium > 0.0 { "spot_premium" } else { "spot" }})
    } else {
        let c = to_number(tariff.get("feedInCtKwh"));
        json!({"feedIn": "fixed", "fixedCtKwh": num(if c.is_finite() { c } else { 7.78 })})
    };
    FeedInSeries { tariff, feed_in_spot, factor, premium, slots: feed_in, basis_now, fixed_from }
}

/// Einspeisewert eines Slots in ct/kWh (Node `feedInCtOf`); bei Spotbezug `None`, wenn der Preis fehlt, bei Festvergütung immer ein Wert.
fn feed_in_ct(s: &Value, tariff: &Value, feed_in_spot: bool, factor: f64, premium: f64) -> Option<f64> {
    if !feed_in_spot {
        let v = b::fixed_feed_in_slots(std::slice::from_ref(s), Some(tariff))
            .first()
            .map_or(f64::NAN, |x| to_number(x.get("powerW")) * 100.0 * 1000.0);
        return Some(v);
    }
    let spot = to_number(s.get("ctKwh"));
    if !spot.is_finite() {
        return None;
    }
    Some(if premium > 0.0 && spot >= 0.0 { spot * factor + premium } else { spot * factor })
}

/// Slot mit Leistung im Datenrahmen: Start, `powerW` und ggf. das Kennzeichen „geschätzt“.
fn with_est(s: &Value, power: f64) -> Value {
    let mut m = Map::new();
    m.insert("start".into(), s["start"].clone());
    m.insert("powerW".into(), num(power));
    if truthy(s.get("estimated")) {
        m.insert("estimated".into(), json!(true));
    }
    Value::Object(m)
}

/// Bis wohin PV, Last und Preise Werte tragen (für `lookahead`).
fn series_data_ends(pv: &[Value], load_eos: &[Value], price_ct: &[Value]) -> [(&'static str, f64); 3] {
    let end_of = |list: &[Value], step: f64| {
        let mut end = f64::NEG_INFINITY;
        for x in list {
            let ms = parse(x.get("start"));
            let v = x.get("powerW").filter(|p| !p.is_null()).or_else(|| x.get("ctKwh"));
            if ms.is_finite() && to_number(v).is_finite() {
                end = end.max(ms + step);
            }
        }
        end
    };
    [("pv", end_of(pv, PRICE_SLOT_MS)), ("load", end_of(load_eos, H)), ("prices", real_price_coverage(price_ct).0)]
}

/// Alte Preisschätzungen in EOS löschen und im Zustand merken, wann zuletzt aufgeräumt wurde; liefert den Fehlertext
/// (`priceEstimateClear`), wenn das Löschen scheiterte.
fn clear_price_estimates(
    state: &mut Value,
    cfg: &Value,
    estimate: Option<&Value>,
    real_end: f64,
    now: f64,
    req: &mut impl FnMut(&Value, &str, &str, Option<Value>) -> Res,
    log: &mut impl FnMut(&str, Value),
) -> Option<String> {
    let sent_end = match estimate {
        Some(e) => parse(e.get("until")),
        None => real_end,
    };
    let (cleared, clear_errors) = clear_stale_estimates(state, sent_end, now, req, log);
    let target = crate::eos_adapter::eos_target_key(cfg);
    let o = opt_mut(state);
    if o.get("eosEstimatesClearedTarget") != Some(&json!(target)) {
        o.insert("eosEstimatesClearedAt".into(), Value::Null);
        o.insert("eosEstimatesClearedTarget".into(), json!(target));
    }
    if estimate.is_some() {
        o.insert("eosEstimatesClearedAt".into(), Value::Null);
    } else if cleared && clear_errors.is_empty() && !o.get("eosEstimatesClearedAt").and_then(Value::as_f64).is_some_and(f64::is_finite) {
        o.insert("eosEstimatesClearedAt".into(), num(now));
    }
    (!clear_errors.is_empty()).then(|| clear_errors.join("; "))
}

fn or_obj(v: Option<&Value>) -> Value {
    v.filter(|x| truthy(Some(x))).cloned().unwrap_or(json!({}))
}

/// Node `recordPush(res)`.
fn record_push(state: &mut Value, now: f64, res: Value) -> Value {
    let errors = res.get("errors").and_then(Value::as_object).cloned().unwrap_or_default();
    let text: Vec<String> = errors.iter().map(|(k, v)| format!("{k}: {}", to_js_string(Some(v)))).collect();
    let text = text.join("; ");
    let ok = res.get("ok") == Some(&Value::Bool(true)) && !errors.get("horizon").is_some_and(|x| truthy(Some(x)));
    let pe = res.get("priceEstimate").filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null);
    opt_mut(state).insert(
        "lastEosPush".into(),
        json!({"ok": ok, "error": if text.is_empty() { Value::Null } else { json!(text) }, "at": num(now), "priceEstimate": pe}),
    );
    res
}

/// Node `rememberFeedInBasis(next)`.
fn remember_feed_in_basis(state: &mut Value, next: &Value, started_at: f64, now: f64) {
    let o = opt_mut(state);
    let cur = o.get("eosFeedInBasis").filter(|x| truthy(Some(x))).cloned();
    let with_since = |since: f64| {
        let mut m = next.as_object().cloned().unwrap_or_default();
        m.insert("since".into(), num(since));
        Value::Object(m)
    };
    let Some(cur) = cur else {
        o.insert("eosFeedInBasis".into(), with_since(started_at));
        return;
    };
    if cur.get("feedIn") == next.get("feedIn") && cur.get("fixedCtKwh") == next.get("fixedCtKwh") {
        return;
    }
    o.insert("eosFeedInBasisPrev".into(), cur);
    o.insert("eosFeedInBasis".into(), with_since(now));
}

/// Node `loadStoredRealPriceSlots(nowMs)`.
fn load_stored_real_price_slots(rows: Option<&Result<Vec<Value>, String>>, now: f64, log: &mut impl FnMut(&str, Value)) -> Vec<Value> {
    let Some(rows) = rows else { return Vec::new() };
    let rows = match rows {
        Ok(r) => r,
        Err(e) => {
            log("eos_prices_from_store_error", json!({"error": e}));
            return Vec::new();
        }
    };
    let from = now - 3.0 * H;
    let mut by_start: Vec<(f64, f64)> = Vec::new();
    for r in rows {
        if r.get("key").and_then(Value::as_str) != Some("price_ct_kwh") {
            continue;
        }
        let ms = match r.get("ts") {
            Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
            v => parse(v),
        };
        let ct = to_number(r.get("value"));
        if !ms.is_finite() || !ct.is_finite() || ms < from || by_start.iter().any(|(t, _)| *t == ms) {
            continue;
        }
        by_start.push((ms, ct));
    }
    let mut starts: Vec<f64> = by_start.iter().map(|(t, _)| *t).collect();
    starts.sort_by(f64::total_cmp);
    let mut step = f64::INFINITY;
    for w in starts.windows(2) {
        step = step.min(w[1] - w[0]);
    }
    if !step.is_finite() || step <= 0.0 {
        step = PRICE_SLOT_MS;
    }
    starts
        .iter()
        .map(|t| {
            let ct = by_start.iter().find(|(s, _)| s == t).map_or(f64::NAN, |(_, c)| *c);
            json!({"start": iso(*t), "end": iso(t + step), "ctKwh": num(ct)})
        })
        .collect()
}

/// Ergebnis von `priceSlotsForEos`.
struct PriceFill {
    slots: Vec<Value>,
    estimate: Option<Value>,
    tail: Value,
    outlook: Option<Value>,
}

/// Node `priceSlotsForEos(real, pv, load, nowMs, {estimate, maxMs})`.
#[allow(clippy::too_many_arguments)]
fn price_slots_for_eos(
    real: &[Value],
    pv: &[Value],
    load: &[Value],
    now: f64,
    estimate: bool,
    max_ms: f64,
    cur: Option<&Value>,
    deps: &dyn PushDeps,
) -> PriceFill {
    let outlook = cur.and_then(|c| c.get("outlook")).filter(|o| truthy(Some(o))).cloned();
    let mut info = Map::new();
    match cur {
        Some(c) => {
            if let Some(s) = c.get("status") {
                info.insert("status".into(), s.clone());
            }
            for k in ["reason", "issuedAt", "fetchedAt", "unavailableSince"] {
                info.insert(k.into(), or_null(Some(c), k));
            }
        }
        None => {
            info.insert("status".into(), json!("unavailable"));
            info.insert("reason".into(), json!("no_service"));
            for k in ["issuedAt", "fetchedAt", "unavailableSince"] {
                info.insert(k.into(), Value::Null);
            }
        }
    }
    let none = |why: Value, outlook: Option<Value>| {
        let mut t = info.clone();
        t.insert("used".into(), json!(false));
        t.insert("why".into(), why);
        PriceFill { slots: real.to_vec(), estimate: None, tail: Value::Object(t), outlook }
    };
    if !estimate {
        return none(json!("eos_not_triggered"), outlook);
    }
    let until = b::price_fill_until_ms(pv, load, now, max_ms);
    let Some(o) = outlook else {
        let why = info.get("reason").filter(|r| truthy(Some(r))).cloned().unwrap_or(json!("no_outlook"));
        return none(why, None);
    };
    let res = deps.fill_price_slots(real, &o, until, now);
    let est = res.get("estimate").filter(|e| truthy(Some(e))).cloned();
    let Some(est) = est else {
        return none(res.get("reason").cloned().unwrap_or(Value::Null), Some(o));
    };
    let mut t = info.clone();
    t.insert("used".into(), json!(true));
    t.insert("why".into(), Value::Null);
    PriceFill { slots: b::slots_of(res.get("slots")).to_vec(), estimate: Some(est), tail: Value::Object(t), outlook: Some(o) }
}

/// Node `resolveFeedInMarketPremiumCtKwh(cfg)`.
fn resolve_feed_in_market_premium(cfg: &Value, tariff: &Value, now: f64, deps: &dyn PushDeps, log: &mut impl FnMut(&str, Value)) -> f64 {
    if tariff.get("feedInIncludeMarketPremium") != Some(&Value::Bool(true)) {
        return 0.0;
    }
    let ov = to_number(at(Some(cfg), &["userEnergyPricing", "applicableValueOverrideCtKwh"]));
    let aw = if ov.is_finite() && ov > 0.0 { Some(ov) } else { deps.applicable_value_ct(cfg) }.filter(|x| x.is_finite());
    let year = crate::jsdate::iso(now as i64).get(..4).and_then(|y| y.parse::<i32>().ok()).unwrap_or(1970) - 1;
    let mw = deps.annual_market_value_ct(year).filter(|x| x.is_finite());
    match (aw, mw) {
        (Some(a), Some(m)) => (a - m).max(0.0),
        _ => {
            let n = |x: Option<f64>| x.map_or(Value::Null, num);
            log("eos_feedin_premium_skip", json!({"reason": "AW or MW unavailable", "aw": n(aw), "mw": n(mw)}));
            0.0
        }
    }
}

/// Node `collectPlanningDeadlines(cfg, state, nowMs)` über die Ports (E-Auto `dvhub-ev`).
pub fn collect_planning_deadlines(cfg: &Value, state: &Value, now: f64, deps: &dyn PushDeps) -> Vec<b::Deadline> {
    let mut out = Vec::new();
    if at(Some(cfg), &["optimizer", "eosOptimizeEv"]) == Some(&Value::Bool(true))
        && at(Some(state), &["optimizer", "eosEv", "register"]) == Some(&Value::Bool(true))
    {
        let dep = deps.ev_departure(cfg, now);
        let t = dep.get("departureAt").filter(|x| truthy(Some(x))).map_or(f64::NAN, |x| parse(Some(x)));
        if truthy(dep.get("enabled")) && t.is_finite() && t > now {
            out.push(b::Deadline { kind: "ev".into(), id: None, at_ms: t });
        }
    }
    // S13-Planer P2: auch die Abfahrten der angemeldeten weiteren Autos (`optimizer.evCars`) zählen für die Horizontwahl —
    // sonst liegt die Abfahrt des zweiten Autos außerhalb des gewählten Steuerhorizonts. Node kennt nur ein Fahrzeug.
    if at(Some(cfg), &["optimizer", "eosOptimizeEv"]) == Some(&Value::Bool(true)) {
        for car in deps.ev_extra_car_ids(cfg) {
            if at(Some(state), &["optimizer", "eosEvCars", &car, "decision", "register"]) != Some(&Value::Bool(true)) {
                continue;
            }
            let dep = deps.ev_car_departure(&car, cfg, now);
            let t = dep.get("departureAt").filter(|x| truthy(Some(x))).map_or(f64::NAN, |x| parse(Some(x)));
            if truthy(dep.get("enabled")) && t.is_finite() && t > now {
                out.push(b::Deadline { kind: "ev".into(), id: Some(car), at_ms: t });
            }
        }
    }
    let cycles = or_obj(at(Some(state), &["optimizer", "applianceCyclesToday"]));
    for (id, t) in deps.appliance_deadlines(cfg, &cycles, now) {
        out.push(b::Deadline { kind: "appliance".into(), id: Some(id), at_ms: t });
    }
    out
}

/// Node `clearStaleEstimates(baseUrl, {sentEndMs, nowMs})` → `(cleared, errors)`.
fn clear_stale_estimates(
    state: &Value,
    start: f64,
    now: f64,
    req: &mut impl FnMut(&Value, &str, &str, Option<Value>) -> Res,
    log: &mut impl FnMut(&str, Value),
) -> (bool, Vec<String>) {
    let end = now + b::PRICE_FILL_MAX_MS + H;
    if !start.is_finite() || end.partial_cmp(&start) != Some(std::cmp::Ordering::Greater) {
        return (false, Vec::new());
    }
    let mut errors = Vec::new();
    for key in PRICE_KEYS {
        let path = format!("/v1/prediction/range?key={key}&start_datetime={}&end_datetime={}", enc(&iso(start)), enc(&iso(end)));
        let res = req(state, "DELETE", &path, None);
        if !res.ok && !res.error.contains("HTTP 404") {
            errors.push(format!("{key}: {}", res.error));
        }
    }
    if !errors.is_empty() {
        log("eos_price_estimate_clear_error", json!({"from": iso(start), "until": iso(end), "errors": errors}));
    }
    (errors.is_empty(), errors)
}

/// Node `syncControlHorizon(baseUrl, decision)` (+ `syncTailHours`).
fn sync_control_horizon(
    mem: &mut BridgeMem,
    cfg: &Value,
    state: &mut Value,
    decision: &Value,
    now: f64,
    req: &mut impl FnMut(&Value, &str, &str, Option<Value>) -> Res,
    log: &mut impl FnMut(&str, Value),
) -> Value {
    if at(Some(state), &["optimizer", "eos", "supported"]) != Some(&Value::Bool(true)) {
        return json!({"skipped": "eos not supported"});
    }
    let prediction = b::resolve_eos_prediction_hours(cfg);
    let Some(hours) = decision.get("hours").and_then(Value::as_f64) else { return json!({"skipped": "no prices"}) };
    let previous = (mem.logged_horizon_hours, mem.logged_prediction_hours);
    let wide = b::EOS_PREDICTION_HOURS_MAX.max(prediction);
    #[derive(Clone, Copy)]
    enum Put {
        Horizon,
        Prediction,
        Widen,
    }
    let order: Vec<Put> = match mem.last_prediction_hours {
        None if prediction < wide => vec![Put::Widen, Put::Horizon, Put::Prediction],
        None => vec![Put::Prediction, Put::Horizon],
        Some(lp) if prediction < lp => vec![Put::Horizon, Put::Prediction],
        Some(_) => vec![Put::Prediction, Put::Horizon],
    };
    let log_change = |mem: &mut BridgeMem, log: &mut dyn FnMut(&str, Value)| {
        let (h, p) = (mem.last_horizon_hours, mem.last_prediction_hours);
        if let Some(hv) = h
            && (Some(hv) != previous.0 || p.is_some_and(|pv| Some(pv) != previous.1))
        {
            {
                let mut d = Map::new();
                d.insert("hours".into(), num(hv));
                d.insert("previous".into(), previous.0.map_or(Value::Null, num));
                d.insert("predictionHours".into(), p.map_or(Value::Null, num));
                d.insert("mode".into(), decision.get("mode").filter(|x| truthy(Some(x))).cloned().unwrap_or(json!("full")));
                d.insert("reason".into(), decision.get("reason").filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null));
                for k in ["deadline", "estimatedFrom"] {
                    if let Some(v) = decision.get(k).filter(|x| truthy(Some(x))) {
                        d.insert(k.into(), v.clone());
                    }
                }
                log("eos_control_horizon", Value::Object(d));
            }
        }
        if h.is_some() {
            mem.logged_horizon_hours = h;
        }
        if p.is_some() {
            mem.logged_prediction_hours = p;
        }
    };
    for put in order {
        let res = match put {
            Put::Horizon => {
                let path = crate::eos_ohmrakel::eos_horizon_path(Some(state), "horizon_hours");
                let res = req(state, "PUT", &path, Some(num(hours)));
                if res.ok {
                    mem.last_horizon_hours = Some(hours);
                    let pick = |k: &str| decision.get(k).filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null);
                    let o = opt_mut(state);
                    o.insert("eosControlHorizonH".into(), num(hours));
                    o.insert(
                        "eosControl".into(),
                        json!({"hours": num(hours), "realHours": or_null(Some(decision), "realHours"),
                               "mode": decision.get("mode").filter(|x| truthy(Some(x))).cloned().unwrap_or(json!("full")),
                               "reason": pick("reason"), "deadline": pick("deadline"), "estimatedFrom": pick("estimatedFrom"),
                               "deadlineCovered": or_null(Some(decision), "deadlineCovered"), "at": num(now)}),
                    );
                }
                res
            }
            Put::Prediction | Put::Widen => {
                let v = if matches!(put, Put::Widen) { wide } else { prediction };
                let res = req(state, "PUT", "/v1/config/prediction/hours", Some(num(v)));
                if res.ok {
                    mem.last_prediction_hours = Some(v);
                    opt_mut(state).insert("eosPredictionHours".into(), num(v));
                }
                res
            }
        };
        if !res.ok {
            mem.last_prediction_hours = None;
            log_change(mem, log);
            return json!({"error": res.error});
        }
    }
    log_change(mem, log);
    sync_tail_hours(mem, cfg, state, req, log);
    json!({"hours": num(hours), "predictionHours": num(prediction)})
}

/// Node `syncTailHours(baseUrl, cfg)`.
fn sync_tail_hours(
    mem: &mut BridgeMem,
    cfg: &Value,
    state: &mut Value,
    req: &mut impl FnMut(&Value, &str, &str, Option<Value>) -> Res,
    log: &mut impl FnMut(&str, Value),
) {
    let want = b::resolve_eos_tail_hours(cfg);
    let value = want.unwrap_or(EOS_DEFAULT_TAIL_HOURS);
    if want.is_none() && mem.last_tail_hours == Some(EOS_DEFAULT_TAIL_HOURS) {
        return;
    }
    let path = crate::eos_ohmrakel::eos_horizon_path(Some(state), "tail_horizon_hours");
    let res = req(state, "PUT", &path, Some(num(value)));
    if res.ok {
        if mem.last_tail_hours != Some(value) {
            log("eos_tail_horizon", json!({"hours": num(value), "previous": mem.last_tail_hours.map_or(Value::Null, num)}));
        }
        mem.last_tail_hours = Some(value);
        mem.logged_tail_error = None;
        opt_mut(state).insert("eosTailHours".into(), num(value));
    } else {
        if want.is_none() {
            mem.last_tail_hours = Some(EOS_DEFAULT_TAIL_HOURS);
        }
        if mem.logged_tail_error.as_deref() != Some(res.error.as_str()) {
            mem.logged_tail_error = Some(res.error.clone());
            log("eos_tail_horizon_error", json!({"hours": num(value), "error": res.error}));
        }
    }
}

struct SocPush {
    pushed: Vec<Value>,
    errors: Map<String, Value>,
    skipped: Option<&'static str>,
}

/// Node `pushSoc(baseUrl)`.
fn push_soc(
    cfg: &Value,
    state: &mut Value,
    now: f64,
    deps: &dyn PushDeps,
    req: &mut impl FnMut(&Value, &str, &str, Option<Value>) -> Res,
) -> SocPush {
    let mut out = SocPush { pushed: Vec::new(), errors: Map::new(), skipped: None };
    let soc = to_number(Some(&deps.planning_soc_pct()));
    if !soc.is_finite() {
        out.skipped = Some("no live battery soc in state");
        return out;
    }
    let batt = (soc / 100.0).clamp(0.0, 1.0);
    let ev_pct = match deps.ev_soc_for_eos(now).filter(|x| truthy(Some(x))) {
        Some(e) => e.get("pct").and_then(Value::as_f64).unwrap_or(f64::NAN),
        None => to_number(at(Some(state), &["victron", "evSocPct"])),
    };
    let ev_factor = ev_pct.is_finite().then(|| ((ev_pct + 1e-9).floor() / 100.0).clamp(0.0, 1.0));
    let keys = req(state, "GET", "/v1/measurement/keys", None);
    let Some(list) = keys.data.as_array().filter(|_| keys.ok) else {
        let why = if keys.error.is_empty() { "unexpected shape".to_string() } else { keys.error };
        out.errors.insert("soc".into(), json!(format!("could not read measurement keys: {why}")));
        return out;
    };
    let names: Vec<String> = list.iter().map(|k| to_js_string(Some(k))).collect();
    let fresh = iso(now);
    let extra_cars = deps.ev_extra_car_ids(cfg);
    let triggers = crate::eos_horizon_hint::dvhub_triggers_eos_runs(Some(cfg));
    for key in names.iter().filter(|k| !triggers && k.ends_with("-soc-factor")) {
        let value = if is_ev_soc_key(key) {
            let device = key.strip_suffix("-soc-factor").unwrap_or(key);
            if extra_cars.iter().any(|c| c == device) {
                deps.ev_car_soc_for_eos(device, now)
                    .and_then(|e| e.get("pct").and_then(Value::as_f64))
                    .filter(|p| p.is_finite())
                    .map(|p| ((p + 1e-9).floor() / 100.0).clamp(0.0, 1.0))
            } else {
                ev_factor
            }
        } else {
            Some(batt)
        };
        let Some(value) = value else { continue };
        let v = to_js_string(Some(&num(value)));
        let path = format!("/v1/measurement/value?datetime={}&key={}&value={v}", enc(&fresh), enc(key));
        let res = req(state, "PUT", &path, None);
        if res.ok {
            out.pushed.push(json!(format!("{key}={v}")));
        } else {
            out.errors.insert(key.clone(), json!(res.error));
        }
    }
    let cycles = or_obj(at(Some(state), &["optimizer", "applianceCyclesToday"]));
    for key in names.iter().filter(|k| k.ends_with(".cycles_completed")) {
        let id = &key[..key.len() - ".cycles_completed".len()];
        let raw = to_number(cycles.get(id));
        let raw = if raw.is_nan() || raw == 0.0 { 0.0 } else { raw };
        let n = raw.trunc().clamp(0.0, 1.0);
        let path = format!("/v1/measurement/value?datetime={}&key={}&value={}", enc(&fresh), enc(key), to_js_string(Some(&num(n))));
        let res = req(state, "PUT", &path, None);
        if res.ok {
            out.pushed.push(json!(format!("{key}={}", to_js_string(Some(&num(n))))));
        } else {
            out.errors.insert(key.clone(), json!(res.error));
        }
    }
    // Beginn des laufenden Geräte-Laufs (EOS `_run_started`: UNIX-Sekunden, 0 = beendet). Node meldet ihn nicht
    // (A-P09-37). Nur senden, wenn EOS den Schlüssel nennt und die Brücke den Lauf kennt; sonst bleibt EOS ohne Angabe.
    let runs = or_obj(at(Some(state), &["optimizer", "applianceRunStartedAt"]));
    for key in names.iter().filter(|k| k.ends_with(".run_started_at")) {
        let id = &key[..key.len() - ".run_started_at".len()];
        let secs = to_number(runs.get(id));
        if !secs.is_finite() || secs < 0.0 {
            continue;
        }
        let value = to_js_string(Some(&num(secs.trunc())));
        let path = format!("/v1/measurement/value?datetime={}&key={}&value={value}", enc(&fresh), enc(key));
        let res = req(state, "PUT", &path, None);
        if res.ok {
            out.pushed.push(json!(format!("{key}={value}")));
        } else {
            out.errors.insert(key.clone(), json!(res.error));
        }
    }
    out
}

/// Node `EV_SOC_KEY_RE = /(^|[^a-z])ev\d*-soc-factor$/`.
use crate::eos_service::is_ev_soc_key;

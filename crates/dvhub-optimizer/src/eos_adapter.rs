//! `services/optimizer/eos-adapter.js` @84694cce: EOS-Lösung → Zeilen mit Netz-Sollwert (`getOptimizationSolution`),
//! Plan → Slots für Anzeige und Vergleich (`pullSchedule`), Regelwerte aus der Lösung (`pullGridSetpoints`),
//! Freigabe gemerkter Netzlade-Slots (`releasedEosGridSlots`, index.js), Grenze der geschätzten Preise
//! (`estimatedPriceCutoffMs`) und Schwellen-Suche (`planThresholdLookup`).
//!
//! In Node holt der Adapter Lösung und Plan per HTTP beim EOS; hier gibt der Aufrufer die Antwortrümpfe (EOS läuft im
//! Prozess, `ohm_engine`). Was Node über `ctx` liest oder schreibt, steckt in [`AdapterIo`]: der Zustand (`state`,
//! wie Node `ctx.state` mit `optimizer` und `victron`), die Konfig (`getCfg()`) und ihre Planungsfassung
//! (`planningCfg`), die Uhr, die Netzstrom-Sperre, das Peak-Shaving-Ziel und die Protokoll-Einträge (`pushLog`).
//! Die Merker der Node-Closure (letzte Ablehnung, letzte Schwellen-Fähigkeit) hält [`EosAdapter`].

// `!(a > b)` ist hier gewollt: wie in Node zählt NaN als „nicht größer“.
#![allow(clippy::neg_cmp_op_on_partial_ord)]

use serde_json::{Map, Value, json};

use crate::eos_ohmrakel::{
    CarSlot, SlotEv, limit_ohm_slot, limit_ohm_slot_cars, needs_ohm_approval, ohm_import_limit_w, ohm_plan_rejection,
    summarize_ohm_import_limit,
};
use crate::eos_run::{EOS_DEFAULT_CONFIDENCE, QUARTER_HOUR_MS, convert_eos_plan_to_slots};
use crate::jsv::{at, fin, num, round, to_js_string, to_number, truthy};

/// Node `PLAN_MATCH_SLACK_MS` (eos-run-trigger.js).
pub const PLAN_MATCH_SLACK_MS: f64 = 120_000.0;
/// Node `EOS_RUN_TIMEOUT_MS` (eos-run-trigger.js).
pub const EOS_RUN_TIMEOUT_MS: f64 = 3.0 * 3_600_000.0;
/// Node `EOS_UNKNOWN_RUN_LOOKBACK_MS`.
pub const EOS_UNKNOWN_RUN_LOOKBACK_MS: f64 = EOS_RUN_TIMEOUT_MS + PLAN_MATCH_SLACK_MS;
const UNKNOWN_PLAN_MEMO_MAX: usize = 8;
/// Standard-Band von `pullGridSetpoints` (W).
pub const DEFAULT_BAND_W: f64 = 300.0;

/// Was Node über `ctx` liest und schreibt.
pub struct AdapterIo<'a> {
    /// Node `ctx.state` (mindestens `optimizer`; `victron` für die Victron-Grenze).
    pub state: &'a mut Value,
    /// Node `getCfg()`.
    pub cfg: &'a Value,
    /// Node `planningCfg(ctx, getCfg())`.
    pub plan_cfg: &'a Value,
    pub now_ms: f64,
    /// Node `ctx.gridShare?.isLocked?.() === true` (wirft → `true`).
    pub locked: bool,
    /// Ziel des Peak-Shaving-Dienstes (siehe [`ohm_import_limit_w`]).
    pub peak_target: Option<Result<Option<f64>, ()>>,
    /// Hysterese-Merker der Victron-Grenze (Node `WeakMap` je Zustand).
    pub held: &'a mut Option<dvhub_control::grid_connection::VictronHeld>,
    /// E-Auto-Bausteine von `dvhub-ev` (`resolveEvccBridgeConfig`, `powerToCurrentA`; Port `ctx.ports.ev_plan`).
    pub ev: &'a dyn dvhub_core::ports::EvPlanInput,
    /// Node `ctx.pushLog(type, data)`.
    pub logs: &'a mut Vec<(String, Value)>,
}

/// Merker der Node-Closure `createEosAdapter`.
#[derive(Debug, Default, Clone)]
pub struct EosAdapter {
    last_ohm_rejection: Option<String>,
    last_plan_threshold_cap: Option<bool>,
}

fn optimizer_mut(state: &mut Value) -> &mut Map<String, Value> {
    if !state.is_object() {
        *state = json!({});
    }
    let st = state.as_object_mut().expect("Objekt");
    if !st.get("optimizer").is_some_and(truthy_ref) {
        st.insert("optimizer".into(), json!({}));
    }
    if !st["optimizer"].is_object() {
        // JS: Eigenschaften auf einer Zahl/Zeichenkette gehen verloren; hier ersetzen wir sie (nie in DVhub).
        st.insert("optimizer".into(), json!({}));
    }
    st.get_mut("optimizer").and_then(Value::as_object_mut).expect("Objekt")
}

fn truthy_ref(v: &Value) -> bool {
    truthy(Some(v))
}

/// `{...(x || {})}` als Objekt.
fn spread(v: Option<&Value>) -> Map<String, Value> {
    match v {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    }
}

/// JS-Vorlage `${x}` für `doc?.id`.
fn template(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(v) => to_js_string(Some(v)),
    }
}

/// `typeof v === 'number' && isFinite(v) ? v : null`.
fn num_or_null(v: Option<&Value>) -> Option<f64> {
    fin(v)
}

fn opt_num(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

use dvhub_config::js::to_number_or_zero as or0;

/// `Number(v) > 0`.
fn gt0(v: Option<&Value>) -> bool {
    to_number(v) > 0.0
}

fn date_ms(v: Option<&Value>) -> Option<f64> {
    crate::jsv::date_parse(v).map(|x| x as f64)
}

/// Node `zoneOffsetMs` für Berlin.
fn berlin_offset(ms: f64) -> f64 {
    crate::tz::offset_ms(ms as i64, crate::tz::BERLIN) as f64
}

fn berlin_day_end_ms(ts: f64) -> f64 {
    const DAY: f64 = 86_400_000.0;
    let off = berlin_offset(ts);
    let next = ((ts + off) / DAY).floor() * DAY + DAY;
    let guess = next - off;
    next - berlin_offset(guess)
}

/// Node `realPriceEndAt(history, atMs)`.
fn real_price_end_at(history: Option<&Value>, at_ms: f64) -> Option<f64> {
    let list = history?.as_array()?;
    let mut best: Option<(f64, f64)> = None;
    for h in list {
        let at = to_number(h.get("at"));
        let end = h.get("end").filter(|e| truthy(Some(e))).and_then(|e| date_ms(Some(e)));
        let Some(end) = end else { continue };
        if !at.is_finite() || at > at_ms {
            continue;
        }
        if best.is_none_or(|b| at > b.0) {
            best = Some((at, end));
        }
    }
    best.map(|b| b.1)
}

fn unknown_run_cutoff_ms(opt: &Value, ref_ms: f64, fallback: f64) -> f64 {
    real_price_end_at(opt.get("eosRealPriceEnds"), ref_ms - EOS_UNKNOWN_RUN_LOOKBACK_MS).unwrap_or(fallback)
}

/// `Date.parse(x || '')`.
fn parse_or_nan(v: Option<&Value>) -> f64 {
    v.filter(|x| truthy(Some(x))).and_then(|x| date_ms(Some(x))).unwrap_or(f64::NAN)
}

/// Node `planControlFor(lastPlanControl, generatedAtMs)` – hier nur `estimatedFrom` des passenden Laufs.
fn plan_control_estimated_from(c: Option<&Value>, generated: f64) -> Option<Option<Value>> {
    let c = c.filter(|c| truthy(Some(c)))?;
    if !generated.is_finite() {
        return None;
    }
    let start = to_number(c.get("runStartedAt"));
    let done = to_number(c.get("runDoneAt"));
    if !(generated >= start - PLAN_MATCH_SLACK_MS && generated <= done + PLAN_MATCH_SLACK_MS) {
        return None;
    }
    Some(c.get("estimatedFrom").cloned())
}

/// Node `planIdentity(sol)`: SHA-1 über `JSON.stringify([validFrom, kpis, [[ts, sollwert, halten, netzladen]…]])`.
fn plan_identity(sol: &Value) -> String {
    let rows: Vec<Value> = sol
        .get("rows")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|r| {
                    let g = |k: &str| r.get(k).cloned().unwrap_or(Value::Null);
                    json!([g("ts_utc"), g("dvhubSetpointW"), g("batteryHold"), g("gridCharge")])
                })
                .collect()
        })
        .unwrap_or_default();
    let g = |k: &str| sol.get(k).cloned().unwrap_or(Value::Null);
    let body = dvhub_config::js::stringify(Some(&json!([g("validFrom"), g("kpis"), rows])));
    sha1_hex(body.as_bytes())
}

/// Erster Zeitpunkt (ms), ab dem die Slots dieses Plans mit geschätzten Preisen gerechnet sind, sonst NaN (Node
/// `estimatedPriceCutoffMs`). `opt` = Scheibe `optimizer` (Merker `eosUnknownPlanCutoffs` wird hier fortgeschrieben).
pub fn estimated_price_cutoff_ms(sol: &Value, opt: &mut Value, now_ms: f64, target: Option<&str>) -> f64 {
    let price_end = parse_or_nan(opt.get("eosRealPriceEnd"));
    let mut cutoffs = vec![price_end];
    let run = opt.get("eosRun").filter(|r| truthy(Some(r))).cloned().unwrap_or_else(|| json!({}));
    let generated = parse_or_nan(sol.get("generatedAt"));
    let matched = plan_control_estimated_from(run.get("lastPlanControl"), generated);
    let started = to_number(run.get("startedAt"));
    if let Some(est) = matched {
        cutoffs.push(parse_or_nan(est.as_ref()));
    } else if generated.is_finite() {
        let cleared = to_number(opt.get("eosEstimatesClearedAt"));
        let no_estimates = target.is_some()
            && opt.get("eosEstimatesClearedTarget").and_then(Value::as_str) == target
            && opt.get("eosEstimatesClearedAt").is_some_and(|v| !v.is_null())
            && cleared.is_finite()
            && cleared <= generated - EOS_UNKNOWN_RUN_LOOKBACK_MS;
        if !no_estimates {
            cutoffs.push(unknown_run_cutoff_ms(opt, generated, berlin_day_end_ms(generated)));
        }
        if run.get("inFlight") == Some(&Value::Bool(true)) && started.is_finite() && generated >= started - PLAN_MATCH_SLACK_MS {
            cutoffs.push(parse_or_nan(at(Some(&run), &["runControl", "estimatedFrom"])));
        }
    } else {
        let key = plan_identity(sol);
        let mut memo: Vec<Value> = opt.get("eosUnknownPlanCutoffs").and_then(Value::as_array).cloned().unwrap_or_default();
        let hit = memo.iter().find(|m| m.get("key").and_then(Value::as_str) == Some(key.as_str())).cloned();
        let cutoff = match hit {
            // Node hält NaN im Speicher; als JSON steht dafür null (nur hier geschrieben).
            Some(h) => fin(h.get("cutoffMs")).unwrap_or(f64::NAN),
            None => {
                let first: Vec<f64> =
                    [unknown_run_cutoff_ms(opt, now_ms, berlin_day_end_ms(now_ms - EOS_UNKNOWN_RUN_LOOKBACK_MS)), price_end]
                        .into_iter()
                        .filter(|x| x.is_finite())
                        .collect();
                let c = if first.is_empty() { f64::NAN } else { first.iter().copied().fold(f64::INFINITY, f64::min) };
                if let Some(o) = opt.as_object_mut() {
                    memo.push(json!({"key": key, "cutoffMs": num(c)}));
                    let n = memo.len();
                    let keep: Vec<Value> = memo.split_off(n.saturating_sub(UNKNOWN_PLAN_MEMO_MAX));
                    o.insert("eosUnknownPlanCutoffs".into(), Value::Array(keep));
                }
                c
            }
        };
        cutoffs.push(cutoff);
    }
    let finite: Vec<f64> = cutoffs.into_iter().filter(|x| x.is_finite()).collect();
    if finite.is_empty() { f64::NAN } else { finite.into_iter().fold(f64::INFINITY, f64::min) }
}

/// Node `planThresholdLookup(planSlots)`: Schwelle (W) des Slots, der `t` enthält, sonst `None`.
pub fn plan_threshold_lookup(plan_slots: Option<&[Value]>) -> impl Fn(f64) -> Option<f64> {
    let list: Vec<(f64, f64, f64)> = plan_slots
        .unwrap_or(&[])
        .iter()
        .filter(|s| truthy(Some(s)))
        .filter_map(|s| {
            let w = fin(s.get("peakShavingThresholdW"))?;
            let ts = fin(s.get("ts"))?;
            let end = fin(s.get("endTs")).unwrap_or(ts + QUARTER_HOUR_MS as f64);
            Some((ts, end, w))
        })
        .collect();
    move |t: f64| {
        // Map: der letzte Eintrag je Zeitpunkt gewinnt.
        if let Some(hit) = list.iter().rev().find(|s| s.0 == t) {
            return Some(hit.2);
        }
        list.iter().find(|s| s.0 <= t && t < s.1).map(|s| s.2)
    }
}

/// Node `eosTargetKey(cfg)`.
pub fn eos_target_key(cfg: &Value) -> String {
    let p = at(Some(cfg), &["optimizer", "eosProxy"]);
    let mode = if p.and_then(|p| p.get("mode")).and_then(Value::as_str) == Some("local-native") { "local-native" } else { "local" };
    let url = p.and_then(|p| p.get("url")).filter(|u| truthy(Some(u))).cloned().unwrap_or_else(|| json!("http://127.0.0.1:8503"));
    // S13-Planer P2: der Zielschlüssel landet im Status (`eosEstimatesClearedTarget`); Zugangsdaten in der Adresse gehören
    // nicht dorthin. Abweichung S13-P2f (Node schreibt die ganze Adresse).
    let url = url.as_str().map_or(url.clone(), |u| json!(strip_userinfo(u)));
    dvhub_config::js::stringify(Some(&json!([mode, url, ""])))
}

/// Adresse ohne `benutzer:passwort@` (nur der Teil vor dem ersten `/` nach `://` wird angesehen).
pub fn strip_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string() };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_string(),
    }
}

/// Alter Slot „Akku speist für PV-Platz ein“ (`closedLoopExport` mit `minSocPct`, Platz schaffen A-P09-40): Das Feature ist seit 20.12.2026
/// weg (#1692 ersetzt es). Aus einem gemerkten Plan (`eos-last-plan.json`) oder gespeicherten Regeln darf ein solcher Slot nie mehr laufen,
/// denn ohne Direktvermarktung verkauft DVhub keinen Akkustrom.
pub fn is_legacy_room_export(slot: &Value) -> bool {
    truthy(slot.get("closedLoopExport")) && crate::jsv::fin(slot.get("minSocPct")).is_some()
}

/// Node `releasedEosGridSlots(slots, cfg)` (index.js): ohne Netzlade-Freigabe fallen Slots mit positivem Sollwert weg
/// (außer `dcExportMode` und „Akku halten“).
pub fn released_eos_grid_slots(slots: &[Value], cfg: &Value) -> Vec<Value> {
    let slots: Vec<&Value> = slots.iter().filter(|s| !is_legacy_room_export(s)).collect();
    if crate::eos_config_sync::is_grid_charge_licensed(cfg) {
        return slots.into_iter().cloned().collect();
    }
    slots
        .into_iter()
        .filter(|s| {
            !(s.get("lever").and_then(Value::as_str) != Some("dcExportMode")
                && to_number(s.get("powerW")) > 0.0
                && s.get("closedLoopHold") != Some(&Value::Bool(true)))
        })
        .cloned()
        .collect()
}

/// Einspeise-Grenze des Netzanschlusses an den EOS-Regelwerten (A-P09-28, seit A-P09-39 auch `feedInCap`): ein
/// Netz-Sollwert unter der Grenze wird auf die Grenze gekürzt, ein Akku-Anteil höchstens bis zur Grenze. OHMRAKEL42
/// hält die Grenze schon im Plan (`grid_connection.export_limit_w`), GENETIC kennt sie nicht (Node übernahm den
/// GENETIC-Sollwert ungekürzt).
pub fn clamp_eos_export(slots: Vec<Value>, cfg: &Value) -> Vec<Value> {
    let Some(limit) = dvhub_control::feed_in_cap::export_limit_w(cfg) else { return slots };
    slots
        .into_iter()
        .map(|mut s| {
            let p = to_number(s.get("powerW"));
            if s.get("lever").and_then(Value::as_str) != Some("dcExportMode") && p < -limit {
                s["powerW"] = crate::jsv::num(-limit);
                if to_number(s.get("batteryShareW")) > limit {
                    s["batteryShareW"] = crate::jsv::num(limit);
                }
                s["exportLimitedW"] = crate::jsv::num(limit);
            }
            s
        })
        .collect()
}

/// Was die Wallbox bei Anteil `rate` wirklich zieht (Node `eos-adapter.js`:
/// `powerToCurrentA(rate * bc.maxChargeW, bc) * bc.voltageV * bc.phases`), `bc` = `resolveEvccBridgeConfig(cfg)` von `dvhub-ev`.
pub fn ev_exec_w(ev: &dyn dvhub_core::ports::EvPlanInput, bc: &Value, rate: f64) -> f64 {
    let n = |k: &str| to_number(bc.get(k));
    ev.power_to_current_a(rate * n("maxChargeW"), bc).unwrap_or(f64::NAN) * n("voltageV") * n("phases")
}

// ── Adapter ──────────────────────────────────────────────────────────────────────────────────────────────────────

/// Eine Lösungszeile während der Umrechnung (Node: dieselben Felder am Objekt, `_…` werden am Ende gelöscht).
struct Row {
    out: Map<String, Value>,
    known: bool,
    parts: Option<(f64, f64)>,
    discharge_allowed: Option<f64>,
    dc_charge: Option<f64>,
    ac_charge: Option<f64>,
}

impl Row {
    fn f(&self, k: &str) -> Option<f64> {
        fin(self.out.get(k))
    }
    fn set(&mut self, k: &str, v: Value) {
        self.out.insert(k.into(), v);
    }
    fn limited(&self) -> Option<&Map<String, Value>> {
        self.out.get("limited").and_then(Value::as_object)
    }
}

impl EosAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Node `ohmRejection(doc, kind)`: `true` = nicht übernehmen.
    fn ohm_rejection(&mut self, io: &mut AdapterIo<'_>, doc: Option<&Value>, kind: &str) -> bool {
        if !needs_ohm_approval(doc, Some(io.state)) {
            return false;
        }
        let rejection = ohm_plan_rejection(doc, kind, Some(io.state), io.locked);
        let Some(rejection) = rejection else {
            if at(Some(io.state), &["optimizer", "eosOhm", "rejected"]).is_some_and(truthy_ref) {
                let opt = optimizer_mut(io.state);
                let mut ohm = spread(opt.get("eosOhm"));
                ohm.insert("rejected".into(), Value::Null);
                opt.insert("eosOhm".into(), Value::Object(ohm));
            }
            self.last_ohm_rejection = None;
            return false;
        };
        let id = doc.and_then(|d| d.get("id"));
        let key = format!("{kind}|{}|{}", template(id), template(rejection.get("reason")));
        if self.last_ohm_rejection.as_deref() != Some(key.as_str()) {
            self.last_ohm_rejection = Some(key);
            let id_v = id.filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
            let mut rec = spread(Some(&rejection));
            rec.insert("kind".into(), json!(kind));
            rec.insert("id".into(), id_v.clone());
            let mut log = rec.clone();
            rec.insert("at".into(), num(io.now_ms));
            let opt = optimizer_mut(io.state);
            let mut ohm = spread(opt.get("eosOhm"));
            ohm.insert("rejected".into(), Value::Object(rec));
            opt.insert("eosOhm".into(), Value::Object(ohm));
            log.insert("id".into(), id_v);
            io.logs.push(("eos_ohm_plan_rejected".into(), Value::Object(log)));
        }
        true
    }

    /// Node `publishOhmImportLimit(summary)`.
    fn publish_ohm_import_limit(io: &mut AdapterIo<'_>, summary: Value) {
        if !at(Some(io.state), &["optimizer"]).is_some_and(truthy_ref) {
            return;
        }
        let before = at(Some(io.state), &["optimizer", "eosOhm", "importLimit"]).cloned().unwrap_or(Value::Null);
        if truthy(Some(&summary)) || truthy(Some(&before)) {
            let opt = optimizer_mut(io.state);
            let mut ohm = spread(opt.get("eosOhm"));
            ohm.insert("importLimit".into(), summary.clone());
            opt.insert("eosOhm".into(), Value::Object(ohm));
        }
        let key = |x: &Value| -> Option<String> {
            if !truthy(Some(x)) {
                return None;
            }
            let g = |k: &str| x.get(k).cloned().unwrap_or(Value::Null);
            Some(dvhub_config::js::stringify(Some(&json!([
                g("solutionId"),
                g("limitW"),
                g("evSlots"),
                g("gridChargeSlots"),
                g("unresolvedSlots"),
                g("exportSlots"),
                g("unknown")
            ]))))
        };
        if key(&summary) != key(&before) {
            if truthy(Some(&summary)) {
                io.logs.push(("eos_ohm_import_limit".into(), summary));
            } else {
                io.logs.push(("eos_ohm_import_limit_clear".into(), json!({})));
            }
        }
    }

    /// Node `publishPlanCaps(caps)`.
    fn publish_plan_caps(&mut self, io: &mut AdapterIo<'_>, threshold: bool) {
        let now = io.now_ms;
        optimizer_mut(io.state).insert("eosPlan".into(), json!({"peakShavingThreshold": threshold, "detectedAt": num(now)}));
        if self.last_plan_threshold_cap != Some(threshold) {
            if self.last_plan_threshold_cap.is_some() || threshold {
                io.logs.push(("eos_peak_shaving_threshold_capability".into(), json!({"supported": threshold})));
            }
            self.last_plan_threshold_cap = Some(threshold);
        }
    }

    /// Netzbezugsgrenze des OHMRAKEL-Plans: ab dem ersten Slot mit gekürztem E-Auto-Laden den Ladestand der Autos
    /// entfernen, die Grenze zusammenfassen und veröffentlichen.
    fn publish_ohm_plan(
        io: &mut AdapterIo<'_>,
        all: &mut [Value],
        o: &Value,
        ohm_limit_w: Option<f64>,
        slot_minutes: Option<f64>,
        has_vehicles: bool,
    ) {
        let first_cut =
            all.iter().position(|r| r.get("limited").filter(|l| truthy(Some(l))).is_some_and(|l| l.get("evCutWh") != Some(&json!(0))));
        if let Some(i) = first_cut {
            for r in &mut all[i..] {
                r["evSocPct"] = Value::Null;
                if let Some(cars) = r.get_mut("evCars").and_then(Value::as_object_mut) {
                    for c in cars.values_mut() {
                        c["socPct"] = Value::Null;
                    }
                }
            }
        }
        let summary = summarize_ohm_import_limit(
            all,
            Some(&opt_num(ohm_limit_w)),
            slot_minutes.unwrap_or(0.0) * 60_000.0,
            Some(&Value::Bool(has_vehicles)),
            o.get("solutionId"),
            io.now_ms,
        );
        Self::publish_ohm_import_limit(io, summary);
    }

    /// Node `getOptimizationSolution(previewLimit)`; `doc` = Rumpf der 2xx-Antwort von
    /// `GET /v1/energy-management/optimization/solution` (`None` = kein 2xx).
    pub fn get_optimization_solution(&mut self, io: &mut AdapterIo<'_>, doc: Option<&Value>, preview_limit: usize) -> Option<Value> {
        let sol = doc.filter(|d| truthy(Some(d)))?;
        if self.ohm_rejection(io, Some(sol), "solution") {
            return None;
        }
        let ohm: Option<Value> = if needs_ohm_approval(Some(sol), Some(io.state)) {
            at(Some(io.state), &["optimizer", "eosOhm", "approved"]).cloned()
        } else {
            None
        };
        let ohm = ohm.as_ref();
        let data = at(Some(sol), &["solution", "data"]).filter(|d| truthy(Some(d))).and_then(Value::as_object)?;
        let empty = Map::new();
        let pred = at(Some(sol), &["prediction", "data"]).and_then(Value::as_object).unwrap_or(&empty);
        let ts_keys = sorted_ts_keys(data)?;
        let cols = SolutionCols::of(data, &ts_keys, ohm, io.state);
        let mut rows: Vec<Row> = ts_keys.iter().map(|(k, t)| solution_row(&cols, ohm, data, pred, k, *t)).collect();

        // Slotlänge aus den ersten beiden Schlüsseln (Node `slotMinutesForSetpoint`), sonst null → 0 h.
        let slot_minutes: Option<f64> = if ts_keys.len() >= 2 {
            let d = (ts_keys[1].1 - ts_keys[0].1) as f64;
            (d > 0.0).then(|| round(d / 60_000.0))
        } else {
            None
        };
        let slot_hours = slot_minutes.unwrap_or(0.0) / 60.0;

        let cfg = io.plan_cfg;
        let buffer_w = {
            let b = to_number(at(Some(cfg), &["dcExportMode", "bufferW"]));
            if b.is_nan() || b == 0.0 { 100.0 } else { b }
        };
        let connection_limit_w = dvhub_control::power_limits::get_power_limits(Some(cfg)).inverter_max_power_w.value;
        let akku_ac_limit_w = ["akkuAcLimitW", "maxDischargeW", "maxChargeW"]
            .iter()
            .map(|k| to_number(at(Some(cfg), &["optimizer", k])))
            .find(|x| !x.is_nan() && *x != 0.0)
            .unwrap_or(connection_limit_w);
        let ohm_limit_w: Option<f64> = match ohm {
            Some(o) => ohm_import_limit_w(Some(io.state), Some(cfg), Some(o), io.now_ms, io.peak_target, io.held),
            None => None,
        };
        // evcc-Brücke von `dvhub-ev` (Node `resolveEvccBridgeConfig(cfg)`, `powerToCurrentA`): ausgeführte Leistung je Stufe.
        let ev_port = io.ev;
        // Das erste Auto (`ev11`): bei einem Auto der Eintrag `vehicle`, bei mehreren aus der Liste `vehicles`.
        let car1 = ohm.and_then(|o| {
            o.get("vehicle").filter(|v| truthy(Some(v))).or_else(|| {
                o.get("vehicles").and_then(Value::as_array).and_then(|a| a.iter().find(|v| v.get("id") == Some(&json!("ev11"))))
            })
        });
        let bridge = car1.map(|_| ev_port.bridge_config(cfg));
        let exec = bridge.as_ref().map(|bc| move |rate: f64| ev_exec_w(ev_port, bc, rate));
        let ev_max = car1.and_then(|v| v.get("maxW"));
        let ev_rates = car1.and_then(|v| v.get("rates"));
        let exec_ref: Option<&dyn Fn(f64) -> f64> = exec.as_ref().map(|f| f as &dyn Fn(f64) -> f64);
        let slot_ev = bridge.as_ref().map(|_| SlotEv { max_w: ev_max, exec_w: exec_ref, rates: ev_rates });
        // Weitere Autos: Höchstleistung, Stufen und tatsächlich gezogene Leistung je Auto (eigene Brückeneinstellung).
        let extra_bridges: Vec<(String, Value)> = cols
            .extra_ids
            .iter()
            .filter_map(|id| {
                let car_cfg = ev_port.car_cfg(id, cfg)?;
                Some((id.clone(), ev_port.bridge_config(&car_cfg)))
            })
            .collect();
        let extra_exec: Vec<Box<dyn Fn(f64) -> f64 + '_>> = extra_bridges
            .iter()
            .map(|(_, bc)| Box::new(move |rate: f64| ev_exec_w(ev_port, bc, rate)) as Box<dyn Fn(f64) -> f64>)
            .collect();
        let extra_cuts: Vec<ExtraCut<'_>> = if limit_for_cars(ohm_limit_w) {
            extra_bridges
                .iter()
                .zip(&extra_exec)
                .map(|((id, _), exec)| {
                    let info = ohm
                        .and_then(|o| o.get("vehicles"))
                        .and_then(Value::as_array)
                        .and_then(|a| a.iter().find(|v| v.get("id") == Some(&json!(id))));
                    ExtraCut {
                        id: id.as_str(),
                        slot_ev: Some(SlotEv {
                            max_w: info.and_then(|v| v.get("maxW")),
                            exec_w: Some(exec.as_ref() as &dyn Fn(f64) -> f64),
                            rates: info.and_then(|v| v.get("rates")),
                        }),
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let flow = FlowCtx {
            ohm,
            first_ts: ts_keys.first().map(|k| k.1 as f64),
            start_ms: ohm.and_then(|o| fin(o.get("startMs"))),
            first_fraction: ohm.and_then(|o| fin(o.get("firstSlotFraction"))),
            slot_hours,
            ohm_limit_w,
            slot_ev: slot_ev.as_ref(),
            extra_cuts: &extra_cuts,
            buffer_w,
            akku_ac_limit_w,
            connection_limit_w,
        };
        let mut battery_short = false;
        for (index, row) in rows.iter_mut().enumerate() {
            plan_flow_row(row, index, &mut battery_short, &flow);
        }

        let mut all: Vec<Value> = rows.into_iter().map(|r| Value::Object(r.out)).collect();
        if let Some(o) = ohm {
            Self::publish_ohm_plan(io, &mut all, o, ohm_limit_w, slot_minutes, !cols.vehicle_ids.is_empty());
        }

        Some(solution_doc(sol, ohm, slot_minutes, all, preview_limit))
    }

    /// Node `pullSchedule({solution})`; `doc` = Rumpf der 2xx-Antwort von `GET /v1/energy-management/plan`
    /// (`Some(Value::Null)` = leerer Rumpf, `None` = kein 2xx).
    pub fn pull_schedule(&mut self, io: &mut AdapterIo<'_>, doc: Option<&Value>, solution: Option<&Value>) -> Option<Vec<Value>> {
        let plan = doc?;
        if self.ohm_rejection(io, Some(plan), "plan") {
            return None;
        }
        let ohm_plan: Option<Value> = if needs_ohm_approval(Some(plan), Some(io.state)) {
            at(Some(io.state), &["optimizer", "eosOhm", "approved"]).cloned()
        } else {
            None
        };
        let instructions = plan.get("instructions").and_then(Value::as_array);
        if ohm_plan.as_ref().is_some_and(|p| truthy(Some(p)))
            && instructions.into_iter().flatten().any(|e| {
                e.get("type").and_then(Value::as_str) == Some("FRBCInstruction")
                    && match e.get("actuator_id") {
                        Some(a) if truthy(Some(a)) => to_js_string(Some(a)).starts_with("battery"),
                        _ => true,
                    }
                    && !(e.get("operation_mode_id").and_then(Value::as_str).is_some_and(|m| !m.is_empty())
                        && fin(e.get("operation_mode_factor")).is_some()
                        && e.get("execution_time").and_then(Value::as_str).and_then(crate::jsdate::date_parse).is_some())
            })
        {
            io.logs.push(("eos_ohm_plan_incomplete".into(), json!({"id": plan.get("id").cloned().unwrap_or(Value::Null)})));
            return None;
        }
        let entries = instructions.or_else(|| plan.get("result").and_then(Value::as_array))?;
        self.publish_plan_caps(io, crate::eos_capabilities::detect_plan_peak_shaving_threshold(entries));
        let plan_end = plan.get("valid_until").filter(|v| truthy(Some(v))).map(|v| date_ms(Some(v)).unwrap_or(f64::NAN));
        let max_gc = ohm_plan.as_ref().and_then(|p| p.get("maxGridChargeDcW")).and_then(Value::as_f64);
        let mut slots = convert_eos_plan_to_slots(entries, io.plan_cfg, plan_end, max_gc);
        let Some(sol) = solution.filter(|s| truthy(Some(s))) else { return Some(slots) };
        let Some(rows) = sol.get("rows").and_then(Value::as_array).filter(|r| !r.is_empty()) else { return Some(slots) };
        let mut net: std::collections::HashMap<i64, Value> = std::collections::HashMap::new();
        let mut limited: std::collections::HashMap<i64, &Value> = std::collections::HashMap::new();
        for r in rows {
            let Some(t) = crate::jsv::date_parse(r.get("ts_utc")) else { continue };
            if let Some(sp) = r.get("dvhubSetpointW").filter(|v| v.is_number()) {
                net.insert(t, sp.clone());
            }
            if r.get("limited").is_some_and(truthy_ref) {
                limited.insert(t, r);
            }
        }
        let slot_minutes = to_number(sol.get("slotMinutes"));
        for s in &mut slots {
            let ts = s.get("ts").and_then(Value::as_i64).unwrap_or(i64::MIN);
            if let Some(sp) = net.get(&ts) {
                s["gridSetpointW"] = sp.clone();
            }
            let Some(cut) = limited.get(&ts) else { continue };
            let frac = cut.get("slotFraction").filter(|v| !v.is_null()).map_or(1.0, |v| to_number(Some(v)));
            let cut_h = (slot_minutes / 60.0) * frac;
            let lim = cut.get("limited");
            let power = to_number(s.get("powerW"));
            let gc_cut = lim.and_then(|l| l.get("gridChargeCutWh"));
            if gc_cut != Some(&json!(0)) && power > 0.0 && cut_h > 0.0 {
                let w = if truthy(cut.get("gridCharge")) { crate::jsv::max(0.0, round(power - to_number(gc_cut) / cut_h)) } else { 0.0 };
                s["powerW"] = num(w);
            }
            if to_number(lim.and_then(|l| l.get("exportCutWh"))) > 0.0 && to_number(s.get("powerW")) < 0.0 {
                s["powerW"] = json!(0);
            }
        }
        Some(slots)
    }
}

/// `/(^|_)ev\d*_soc_factor$/`.
fn is_ev_soc_key(k: &str) -> bool {
    let Some(head) = k.strip_suffix("_soc_factor") else { return false };
    // Ende muss `ev\d*` sein, davor Anfang oder `_`.
    let digits = head.trim_end_matches(|c: char| c.is_ascii_digit());
    digits.strip_suffix("ev").is_some_and(|before| before.is_empty() || before.ends_with('_'))
}

/// `/(^|_)ev\d*_/` irgendwo im Schlüssel.
fn has_ev_part(k: &str) -> bool {
    let b = k.as_bytes();
    let mut i = 0;
    while i + 2 < b.len() + 1 {
        if (i == 0 || b[i - 1] == b'_') && b[i..].starts_with(b"ev") {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j < b.len() && b[j] == b'_' {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Zeitschlüssel der Lösung nach Epoche geordnet; ein ungültiger Schlüssel lässt die ganze Abfrage scheitern (`None`).
fn sorted_ts_keys(data: &Map<String, Value>) -> Option<Vec<(&String, i64)>> {
    // Nach Epoche, bei Gleichstand lexikografisch (Node: `(a − b) || (a < b ? −1 : …)`).
    let mut ts_keys: Vec<(&String, f64)> =
        data.keys().map(|k| (k, crate::jsdate::date_parse(k).map_or(f64::INFINITY, |x| x as f64))).collect();
    ts_keys.sort_by(|a, b| {
        let d = a.1 - b.1;
        if d.is_nan() || d == 0.0 { a.0.cmp(b.0) } else { d.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal) }
    });
    // `new Date(ts).toISOString()` wirft bei einem ungültigen Schlüssel → Node: ganze Abfrage scheitert (null).
    if ts_keys.iter().any(|k| !k.1.is_finite()) {
        return None;
    }
    let ts_keys: Vec<(&String, i64)> = ts_keys.into_iter().map(|(k, t)| (k, t as i64)).collect();
    Some(ts_keys)
}

/// Antwort von `getOptimizationSolution`: Kopfwerte, Kennzahlen, Endwert und die ersten `preview_limit` Zeilen.
fn solution_doc(sol: &Value, ohm: Option<&Value>, slot_minutes: Option<f64>, mut all: Vec<Value>, preview_limit: usize) -> Value {
    let falsy_null = |k: &str| sol.get(k).filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
    let mut out = Map::new();
    out.insert("generatedAt".into(), falsy_null("generated_at"));
    out.insert("validFrom".into(), falsy_null("valid_from"));
    out.insert("validUntil".into(), falsy_null("valid_until"));
    out.insert("slotMinutes".into(), opt_num(slot_minutes));
    out.insert(
        "kpis".into(),
        json!({
            "totalCostsAmt": opt_num(num_or_null(sol.get("total_costs_amt"))),
            "totalRevenuesAmt": opt_num(num_or_null(sol.get("total_revenues_amt"))),
            "totalLossesWh": opt_num(num_or_null(sol.get("total_losses_energy_wh"))),
        }),
    );
    match ohm {
        Some(o) => {
            if let Some(tv) = o.get("terminalValue") {
                out.insert("terminalValue".into(), tv.clone());
            }
            out.insert("planner".into(), json!("ohmrakel42"));
            out.insert("solutionId".into(), o.get("solutionId").cloned().unwrap_or(Value::Null));
        }
        None => {
            out.insert("terminalValue".into(), crate::terminal_value::derive_terminal_value(sol.get("terminal_value")));
        }
    }
    let total = all.len();
    all.truncate(preview_limit);
    out.insert("rows".into(), Value::Array(all));
    out.insert("truncated".into(), Value::Bool(total > preview_limit));
    out.insert("totalCount".into(), json!(total));
    Value::Object(out)
}

/// Spalten und Kennungen, nach denen die Zeilen der Lösung gelesen werden.
struct SolutionCols {
    sample: Map<String, Value>,
    soc_key: Option<String>,
    ev_soc_key: Option<String>,
    vehicle_ids: Vec<String>,
    appliance_ids: Vec<String>,
    extra_ids: Vec<String>,
    multi: bool,
    ohm_no_vehicle: bool,
    appliance_cols: Vec<String>,
}

fn solution_row_of<'a>(data: &'a Map<String, Value>, k: &str) -> Option<&'a Map<String, Value>> {
    data.get(k).filter(|r| truthy(Some(r))).and_then(Value::as_object)
}

impl SolutionCols {
    fn of(data: &Map<String, Value>, ts_keys: &[(&String, i64)], ohm: Option<&Value>, state: &Value) -> Self {
        let mut sample = Map::new();
        if let Some(first) = ts_keys.first() {
            if ohm.is_some() {
                for (k, _) in ts_keys {
                    if let Some(r) = solution_row_of(data, k) {
                        for (kk, v) in r {
                            sample.insert(kk.clone(), v.clone());
                        }
                    }
                }
            } else if let Some(r) = solution_row_of(data, first.0) {
                sample = r.clone();
            }
        }
        let is_ev_soc = |k: &str| is_ev_soc_key(k);
        let soc_key: Option<String> = sample.keys().find(|k| k.ends_with("_soc_factor") && !has_ev_part(k)).cloned();
        let ev_soc_key: Option<String> = sample.keys().find(|k| is_ev_soc(k)).cloned();
        let vehicle_ids: Vec<String> = ohm
            .and_then(|o| o.get("vehicleIds"))
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|x| to_js_string(Some(x))).collect())
            .unwrap_or_default();
        let appliance_ids: Vec<String> = ohm
            .and_then(|o| o.get("applianceIds"))
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|x| to_js_string(Some(x))).collect())
            .unwrap_or_default();
        // Mehrere Autos (oder nur ein weiteres): das erste Auto ist `ev11`, weitere haben eigene Spalten (Plan MEHRERE-AUTOS.md).
        let extra_ids: Vec<String> = vehicle_ids.iter().filter(|v| crate::eos_ohmrakel::is_extra_car_id(v)).cloned().collect();
        let multi = !extra_ids.is_empty();
        let ev_soc_key: Option<String> =
            if multi { Some("ev11_soc_factor".to_string()).filter(|k| sample.contains_key(k)) } else { ev_soc_key };
        let ohm_no_vehicle = ohm.is_some()
            && if multi {
                !vehicle_ids.iter().any(|v| v == "ev11")
            } else {
                vehicle_ids.is_empty() || at(Some(state), &["optimizer", "eosEv", "register"]) == Some(&Value::Bool(false))
            };
        let appliance_cols: Vec<String> = ts_keys
            .first()
            .and_then(|k| solution_row_of(data, k.0))
            .map(|r| {
                r.keys()
                    .filter(|k| {
                        let l = k.to_lowercase();
                        l.starts_with("appl_") || l.contains("appliance")
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        Self { sample, soc_key, ev_soc_key, vehicle_ids, appliance_ids, extra_ids, multi, ohm_no_vehicle, appliance_cols }
    }
}

/// Eine Zeile der Lösung (Zeitschlüssel `k`) mit Vorhersage und Kennzahlen als Planzeile lesen.
fn solution_row(c: &SolutionCols, ohm: Option<&Value>, data: &Map<String, Value>, pred: &Map<String, Value>, k: &str, t: i64) -> Row {
    let SolutionCols { sample, soc_key, ev_soc_key, vehicle_ids, appliance_ids, extra_ids, multi, ohm_no_vehicle, appliance_cols } = c;
    let (multi, ohm_no_vehicle) = (*multi, *ohm_no_vehicle);
    let null_row = Map::new();
    let r = solution_row_of(data, k).unwrap_or(&null_row);
    let pr = pred.get(k).filter(|p| truthy(Some(p))).and_then(Value::as_object).unwrap_or(&null_row);
    let soc_factor = soc_key.as_ref().and_then(|s| r.get(s));
    let known = ohm.is_none()
        || [
            r.get("grid_consumption_energy_wh"),
            r.get("grid_feedin_energy_wh"),
            if soc_key.is_none() { None } else { soc_factor },
            r.get("genetic_discharge_allowed_factor"),
            r.get("genetic_ac_charge_factor"),
            r.get("genetic_dc_charge_factor"),
            pr.get("pvforecast_ac_energy_wh"),
            pr.get("loadforecast_energy_wh"),
            pr.get("elec_price_amt_kwh"),
            pr.get("feed_in_tariff_amt_kwh"),
        ]
        .iter()
        .all(|v| num_or_null(*v).is_some());
    let ev_known = ohm.is_none() || (known && ev_soc_key.as_ref().is_some_and(|e| num_or_null(r.get(e)).is_some()));
    let mut appliances = Map::new();
    for c in appliance_cols {
        if let Some(v) = num_or_null(r.get(c)) {
            appliances.insert(c.clone(), num(v));
        }
    }
    let mut out = Map::new();
    out.insert("ts_utc".into(), json!(crate::jsv::iso(t)));
    out.insert("appliances".into(), if appliances.is_empty() { Value::Null } else { Value::Object(appliances) });
    // OHM: Einschalt-Zeile je Gerät ausschließlich aus `<eosId>_run_op_mode` (wie Python `solution.py:646`). Die
    // gemischte Spaltenliste oben ist mehrdeutig (`pumpe_off_op_mode` heißt auch die AUS-Spalte von `pumpe`).
    if ohm.is_some() && !appliance_ids.is_empty() {
        let run: Map<String, Value> =
            appliance_ids.iter().filter_map(|id| num_or_null(r.get(&format!("{id}_run_op_mode"))).map(|v| (id.clone(), num(v)))).collect();
        out.insert("applianceRun".into(), Value::Object(run));
    }
    out.insert("socPct".into(), opt_num(num_or_null(soc_factor).map(|f| round(f * 100.0))));
    // PV-Ladegrenze des Planers (#1692, Ausführungsspalten `_pv_stretch_*`): nur in Slots, in denen der Plan sie vorsieht.
    let stretch = |end: &str| r.iter().find(|(k, _)| k.ends_with(end)).and_then(|(_, v)| fin(Some(v)));
    if let (Some(charge), Some(soc), Some(pv)) =
        (stretch("_pv_stretch_min_charge_w"), stretch("_pv_stretch_min_soc_pct"), stretch("_pv_stretch_min_pv_w"))
    {
        out.insert("pvStretch".into(), json!({"minChargeW": num(round(charge)), "minSocPct": num(soc), "minPvW": num(round(pv))}));
    }
    // Slot an der Reserve (A-P09-43, weich A-P09-46): der geplante Netzbezug wird eingehalten.
    if num_or_null(r.get("genetic_battery_reserve_hold_factor")).is_some_and(|x| x > 0.0) {
        out.insert("reserveHold".into(), json!(true));
    }
    let pv = num_or_null(pr.get("pvforecast_ac_energy_wh"));
    let load = num_or_null(pr.get("loadforecast_energy_wh"));
    out.insert("pvWh".into(), opt_num(pv));
    out.insert("loadWh".into(), opt_num(load));
    out.insert("priceCtKwh".into(), opt_num(num_or_null(pr.get("elec_price_amt_kwh")).map(|p| p * 100.0)));
    out.insert("feedInCtKwh".into(), opt_num(num_or_null(pr.get("feed_in_tariff_amt_kwh")).map(|p| p * 100.0)));
    out.insert("gridConsumptionWh".into(), opt_num(num_or_null(r.get("grid_consumption_energy_wh"))));
    out.insert("gridFeedinWh".into(), opt_num(num_or_null(r.get("grid_feedin_energy_wh"))));
    out.insert("costsAmt".into(), opt_num(num_or_null(r.get("costs_amt"))));
    out.insert("revenueAmt".into(), opt_num(num_or_null(r.get("revenue_amt"))));
    out.insert(
        "evChargeFactor".into(),
        if ohm_no_vehicle || !ev_known {
            Value::Null
        } else if multi {
            opt_num(num_or_null(r.get("ev11_grid_support_import_op_factor")))
        } else {
            opt_num(num_or_null(r.get("genetic_ev_charge_factor")))
        },
    );
    if multi {
        let mut cars = Map::new();
        for id in extra_ids {
            let factor = num_or_null(r.get(&format!("{id}_grid_support_import_op_factor")));
            let soc = num_or_null(r.get(&format!("{id}_soc_factor"))).map(|s| round(s * 100.0));
            cars.insert(id.clone(), json!({"chargeFactor": opt_num(factor), "socPct": opt_num(soc)}));
        }
        out.insert("evCars".into(), Value::Object(cars));
    }
    let ev_soc = ev_soc_key.as_ref().and_then(|e| num_or_null(r.get(e)));
    out.insert("evSocPct".into(), if !ohm_no_vehicle { opt_num(ev_soc.map(|s| round(s * 100.0))) } else { Value::Null });
    let parts = if ohm.is_some() {
        // Node `ohmLoadParts(r)`.
        let total = num_or_null(r.get("load_energy_wh"));
        let mut keys: Vec<String> = Vec::new();
        for id in vehicle_ids.iter().chain(appliance_ids) {
            let k = format!("{id}_energy_wh");
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        for k in sample.keys() {
            if k.starts_with("appl_") && k.ends_with("_energy_wh") && !keys.contains(k) {
                keys.push(k.clone());
            }
        }
        let others: Vec<Option<f64>> = keys.iter().map(|k| num_or_null(r.get(k))).collect();
        match total {
            Some(t) if others.iter().all(Option::is_some) => Some((t, others.iter().map(|x| x.unwrap_or(0.0)).sum())),
            _ => None,
        }
    } else {
        None
    };
    Row {
        out,
        known,
        parts,
        discharge_allowed: if known { num_or_null(r.get("genetic_discharge_allowed_factor")) } else { None },
        dc_charge: num_or_null(r.get("genetic_dc_charge_factor")),
        ac_charge: if known { num_or_null(r.get("genetic_ac_charge_factor")) } else { None },
    }
}

/// Eingaben für die Fluss- und Zeitplan-Berechnung je Zeile.
struct FlowCtx<'a> {
    ohm: Option<&'a Value>,
    first_ts: Option<f64>,
    start_ms: Option<f64>,
    first_fraction: Option<f64>,
    slot_hours: f64,
    ohm_limit_w: Option<f64>,
    slot_ev: Option<&'a SlotEv<'a>>,
    extra_cuts: &'a [ExtraCut<'a>],
    buffer_w: f64,
    akku_ac_limit_w: f64,
    connection_limit_w: f64,
}

/// Anteil des Slots, Netzbegrenzung, Sollwert und Zeitplan-Aktion einer Zeile (Node `flowShare`, `classifySlot`).
fn plan_flow_row(row: &mut Row, index: usize, battery_short: &mut bool, f: &FlowCtx<'_>) {
    let FlowCtx {
        ohm,
        first_ts,
        start_ms,
        first_fraction,
        slot_hours,
        ohm_limit_w,
        slot_ev,
        extra_cuts,
        buffer_w,
        akku_ac_limit_w,
        connection_limit_w,
    } = *f;
    // Node `flowShare(index)`.
    let share: Option<f64> = if ohm.is_none() || index > 0 {
        Some(1.0)
    } else if start_ms.is_some() && start_ms == first_ts {
        first_fraction
    } else {
        None
    };
    if share != Some(1.0) {
        row.set("slotFraction", opt_num(share));
    }
    if ohm.is_some() {
        if *battery_short {
            drop_battery_sale(row, share, slot_hours);
        }
        apply_ohm_limit(row, share, slot_hours, ohm_limit_w, slot_ev, extra_cuts);
        if row.limited().is_some_and(|l| l.get("gridChargeCutWh") != Some(&json!(0))) {
            *battery_short = true;
        }
    }
    let imp = row.out.get("gridConsumptionWh").cloned();
    let exp = row.out.get("gridFeedinWh").cloned();
    let flows_known = if ohm.is_some() {
        row.known && share.is_some()
    } else {
        !imp.as_ref().is_none_or(Value::is_null) || !exp.as_ref().is_none_or(Value::is_null)
    };
    let sh = share.unwrap_or(1.0);
    let setpoint =
        if flows_known && slot_hours > 0.0 { num(round((or0(imp.as_ref()) - or0(exp.as_ref())) / (slot_hours * sh))) } else { Value::Null };
    row.set("dvhubSetpointW", setpoint.clone());
    let hold = row.discharge_allowed.map(|d| d == 0.0 && !(row.ac_charge.unwrap_or(0.0) > 0.0));
    row.set("batteryHold", hold.map_or(Value::Null, Value::Bool));
    let h = if slot_hours > 0.0 { slot_hours } else { 0.25 };
    let plan = dvhub_control::eos_zeitplan::classify_slot(&dvhub_control::eos_zeitplan::SlotInput {
        pv_w: Some(or0(row.out.get("pvWh")) / h),
        feedin_w: Some(or0(exp.as_ref()) / (h * sh)),
        load_w: Some(or0(row.out.get("loadWh")) / h),
        band_w: None,
        import_w: Some(or0(imp.as_ref()) / (h * sh)),
        discharge_allowed: row.discharge_allowed.unwrap_or(0.0) > 0.0,
        dc_charge_factor: Some(row.dc_charge.unwrap_or(0.0)),
        soc_pct: row.f("socPct"),
        stop_soc_pct: None,
        buffer_w: Some(buffer_w),
        akku_ac_limit_w: Some(akku_ac_limit_w),
        connection_limit_w: Some(connection_limit_w),
        battery_hold: hold == Some(true),
    });
    row.set("zeitplanAction", json!(plan.action.as_str()));
    row.set("zeitplanLabel", json!(plan.label));
    row.set("zeitplanTarget", json!(plan.action.target()));
    row.set("zeitplanBatteryExportW", num(plan.battery_export_w));
    row.set("zeitplanGridSetpointW", num(plan.grid_setpoint_w));
    let grid_charge = row.ac_charge.unwrap_or(0.0) > 0.0;
    row.set("gridCharge", Value::Bool(grid_charge));
    if grid_charge && to_number(Some(&setpoint)) > 300.0 {
        row.set("zeitplanAction", json!("grid_charge"));
        row.set("zeitplanLabel", json!("Akku lädt aus dem Netz"));
        row.set("zeitplanTarget", json!("gridSetpointW"));
        row.set("zeitplanBatteryExportW", json!(0));
        row.set("zeitplanGridSetpointW", num(round(to_number(Some(&setpoint)))));
    }
    if !grid_charge && row.out.get("reserveHold") == Some(&Value::Bool(true)) && to_number(Some(&setpoint)) > 0.0 {
        row.set("zeitplanAction", json!("battery_hold"));
        row.set("zeitplanLabel", json!("Reserve halten (Netz deckt Last)"));
    }
    if row.out.get("noExport") == Some(&Value::Bool(true)) && hold != Some(true) && to_number(exp.as_ref()) > 0.0 {
        row.set("zeitplanAction", json!("hold"));
        row.set("zeitplanLabel", json!("Eigenverbrauch (Verkauf ausgesetzt)"));
        row.set("zeitplanBatteryExportW", json!(0));
    }
    if ohm.is_some() && !(row.known && share.is_some()) {
        row.set("zeitplanAction", json!("unknown"));
        row.set("zeitplanLabel", json!("Unbekannt (Wert fehlt in EOS)"));
        row.set("zeitplanTarget", Value::Null);
        row.set("zeitplanBatteryExportW", Value::Null);
        row.set("zeitplanGridSetpointW", Value::Null);
    }
}

/// Node `dropBatterySale(row, share)`.
fn drop_battery_sale(row: &mut Row, share: Option<f64>, slot_hours: f64) {
    let soc = row.out.get("socPct").cloned().unwrap_or(Value::Null);
    row.set("eosSocPct", soc);
    row.set("socPct", Value::Null);
    row.set("noExport", Value::Bool(true));
    let Some(share) = share else { return };
    if !row.known || !(slot_hours > 0.0) {
        return;
    }
    let pv_surplus = crate::jsv::max(0.0, row.f("pvWh").unwrap_or(0.0) - row.f("loadWh").unwrap_or(0.0)) * share;
    let cut = row.f("gridFeedinWh").unwrap_or(0.0) - pv_surplus;
    if !(cut > slot_hours * share) {
        return;
    }
    row.set("gridFeedinWh", num(pv_surplus));
    row.set("limited", json!({"evCutWh": 0, "gridChargeCutWh": 0, "unresolvedWh": 0, "exportCutWh": num(cut)}));
}

/// Node `applyOhmLimit(row, share)`.
fn limit_for_cars(limit_w: Option<f64>) -> bool {
    limit_w.is_some()
}

/// Ein weiteres Auto für die Kürzung auf die Netzbezugsgrenze (Summe aller Ladepunkte).
struct ExtraCut<'a> {
    id: &'a str,
    slot_ev: Option<SlotEv<'a>>,
}

fn apply_ohm_limit(
    row: &mut Row,
    share: Option<f64>,
    slot_hours: f64,
    limit_w: Option<f64>,
    ev: Option<&SlotEv<'_>>,
    extras: &[ExtraCut<'_>],
) {
    let Some(share) = share.filter(|_| slot_hours > 0.0) else {
        row.set("evChargeFactor", Value::Null);
        row.set("evLimitW", json!(0));
        return;
    };
    let Some(limit_w) = limit_w else {
        let charging = row.ac_charge.unwrap_or(0.0) > 0.0;
        if charging {
            row.ac_charge = Some(0.0);
        }
        row.set("evChargeFactor", Value::Null);
        row.set("evLimitW", json!(0));
        let mut l = Map::new();
        l.insert("exportCutWh".into(), json!(0));
        if let Some(old) = row.limited() {
            for (k, v) in old {
                l.insert(k.clone(), v.clone());
            }
        }
        l.insert("limitW".into(), Value::Null);
        l.insert("evCutWh".into(), Value::Null);
        l.insert("gridChargeCutWh".into(), if charging { Value::Null } else { json!(0) });
        l.insert("unresolvedWh".into(), json!(0));
        row.set("limited", Value::Object(l));
        return;
    };
    if !row.known {
        return;
    }
    let hours = slot_hours * share;
    let charging = row.ac_charge.unwrap_or(0.0) > 0.0;
    let grid_charge_wh = match row.parts {
        Some((total, others)) if charging => crate::jsv::max(0.0, total - others - row.f("loadWh").unwrap_or(0.0) * share),
        _ => 0.0,
    };
    let import_wh = row.f("gridConsumptionWh").unwrap_or(f64::NAN);
    let ev_factor = row.f("evChargeFactor");
    let cut = if extras.is_empty() {
        limit_ohm_slot(import_wh, grid_charge_wh, ev_factor, ev, hours, limit_w)
    } else {
        let car_factor =
            |id: &str| row.out.get("evCars").and_then(|c| c.get(id)).and_then(|c| c.get("chargeFactor")).and_then(Value::as_f64);
        let slots: Vec<CarSlot<'_>> = extras.iter().map(|e| CarSlot { factor: car_factor(e.id), ev: e.slot_ev }).collect();
        limit_ohm_slot_cars(import_wh, grid_charge_wh, &slots, ev_factor, ev, hours, limit_w).map(|(cut, factors)| {
            for (e, f) in extras.iter().zip(factors) {
                if let Some(c) = row.out.get_mut("evCars").and_then(|c| c.get_mut(e.id)) {
                    c["chargeFactor"] = opt_num(f);
                }
            }
            cut
        })
    };
    let Some(cut) = cut else { return };
    let unresolved = to_number(cut.get("unresolvedWh"));
    let charge_unknown = charging && row.parts.is_none() && unresolved > 0.0;
    row.set("evLimitW", cut.get("evLimitW").cloned().unwrap_or(Value::Null));
    let mut l = Map::new();
    if let Some(old) = row.limited() {
        for (k, v) in old {
            l.insert(k.clone(), v.clone());
        }
    }
    l.insert("limitW".into(), num(limit_w));
    l.insert("plannedImportWh".into(), row.out.get("gridConsumptionWh").cloned().unwrap_or(Value::Null));
    l.insert("plannedEvFactor".into(), row.out.get("evChargeFactor").cloned().unwrap_or(Value::Null));
    l.insert("evCutWh".into(), cut.get("evCutWh").cloned().unwrap_or(Value::Null));
    l.insert(
        "gridChargeCutWh".into(),
        if charge_unknown { Value::Null } else { cut.get("gridChargeCutWh").cloned().unwrap_or(Value::Null) },
    );
    l.insert("unresolvedWh".into(), cut.get("unresolvedWh").cloned().unwrap_or(Value::Null));
    row.set("limited", Value::Object(l));
    row.set("gridConsumptionWh", cut.get("importWh").cloned().unwrap_or(Value::Null));
    row.set("evChargeFactor", cut.get("evFactor").cloned().unwrap_or(Value::Null));
    if charge_unknown || (grid_charge_wh > 0.0 && !(to_number(cut.get("gridChargeLeftWh")) > 0.0)) {
        row.ac_charge = Some(0.0);
    }
}

/// Node `pullGridSetpoints(bandW, {solution, planSlots})`. `cfg` = `getCfg()`, `opt` = Scheibe `optimizer`.
pub fn pull_grid_setpoints(
    sol: Option<&Value>,
    plan_slots: Option<&[Value]>,
    band_w: f64,
    cfg: &Value,
    opt: &mut Value,
    now_ms: f64,
) -> Option<Vec<Value>> {
    let sol = sol.filter(|s| truthy(Some(s)))?;
    let rows = sol.get("rows").and_then(Value::as_array).filter(|r| !r.is_empty())?;
    let sm = to_number(sol.get("slotMinutes"));
    let slot_min = if sm > 0.0 { sm } else { 15.0 };
    let slot_ms = slot_min * 60_000.0;
    let slot_h = slot_min / 60.0;
    let hh = to_number(at(Some(cfg), &["optimizer", "ruleHorizonHours"]));
    let horizon_h = if hh > 0.0 { hh } else { 12.0 };
    let horizon_cutoff = now_ms + horizon_h * 3_600_000.0;
    let estimated_from = estimated_price_cutoff_ms(sol, opt, now_ms, Some(&eos_target_key(cfg)));
    let threshold_at = plan_threshold_lookup(plan_slots);
    let with_threshold = |mut slot: Value, ts: f64| {
        if let Some(w) = threshold_at(ts) {
            slot["peakShavingThresholdW"] = num(w);
        }
        slot
    };
    let ohm = sol.get("planner").and_then(Value::as_str) == Some("ohmrakel42");
    let mut out = Vec::new();
    for (ri, r) in rows.iter().enumerate() {
        let Some(ts) = crate::jsv::date_parse(r.get("ts_utc")).map(|t| t as f64) else { continue };
        if ts > horizon_cutoff {
            continue;
        }
        if estimated_from.is_finite() && ts >= estimated_from {
            continue;
        }
        let Some(grid_w) = r.get("dvhubSetpointW").and_then(Value::as_f64) else { continue };
        let pv_limit_rule = r.get("pvStretch").is_some_and(Value::is_object);
        let base = |lever: &str| {
            let mut m = Map::new();
            m.insert("ts".into(), num(ts));
            m.insert("endTs".into(), num(ts + slot_ms));
            m.insert("lever".into(), json!(lever));
            m
        };
        // An der Reserve (A-P09-43) gilt der geplante Bezug als Obergrenze, auch unter dem Band und ohne
        // `eosGridHoldEnabled`: sonst zehrt der geplante Verbrauch die Reserve auf. Was darüber liegt, deckt der Akku.
        let reserve_hold = r.get("reserveHold") == Some(&Value::Bool(true)) && r.get("gridCharge") != Some(&Value::Bool(true));
        if reserve_hold && grid_w > 0.0 {
            let mut m = base("gridSetpointW");
            m.insert("powerW".into(), num(round(grid_w)));
            m.insert("closedLoopHold".into(), json!(true));
            m.insert("reserveHold".into(), json!(true));
            m.insert("planAction".into(), json!("eos_reserve_hold"));
            m.insert("confidence".into(), json!(EOS_DEFAULT_CONFIDENCE));
            out.push(with_threshold(Value::Object(m), ts));
            continue;
        }
        if grid_w > band_w {
            if r.get("gridCharge") == Some(&Value::Bool(true)) && crate::eos_config_sync::is_grid_charge_licensed(cfg) {
                let mut m = base("gridSetpointW");
                m.insert("powerW".into(), num(round(grid_w)));
                m.insert("planAction".into(), json!("eos_grid_charge"));
                m.insert("confidence".into(), json!(EOS_DEFAULT_CONFIDENCE));
                out.push(with_threshold(Value::Object(m), ts));
                continue;
            }
            if at(Some(cfg), &["optimizer", "eosGridHoldEnabled"]) == Some(&Value::Bool(true))
                && r.get("batteryHold") == Some(&Value::Bool(true))
            {
                let mut m = base("gridSetpointW");
                m.insert("powerW".into(), num(grid_w));
                m.insert("closedLoopHold".into(), json!(true));
                // Summe aller Ladepunkte: lädt irgendein Auto, gilt das Auto als geplant (Plan MEHRERE-AUTOS.md).
                let any_extra = r.get("evCars").and_then(Value::as_object).is_some_and(|c| c.values().any(|v| gt0(v.get("chargeFactor"))));
                m.insert("evPlanned".into(), json!(gt0(r.get("evChargeFactor")) || any_extra));
                m.insert("planAction".into(), json!("eos_grid_hold"));
                m.insert("confidence".into(), json!(EOS_DEFAULT_CONFIDENCE));
                out.push(with_threshold(Value::Object(m), ts));
                continue;
            }
            // Netzladen und Halten behalten ihren Vorrang; sonst entscheidet allein die PV-Grenze (siehe unten).
            if !pv_limit_rule {
                continue;
            }
        }
        // Eine ausdrückliche Plan-Regel der PV-Ladegrenze (`pvStretch`) ist kein Rauschwert und hängt nicht am Vorzeichen des Netto-Sollwerts
        // (Bezug und Einspeisung rechnet der Kern getrennt, ein Netto von +164 W kann eine Grenze tragen): Das Band gilt nur für Slots ohne
        // sie (Codex 0.4.2 gesamt, Runde 3 und 6). Wie viel eingespeist wird, rechnet der Ausführer aus Grenze und Live-Werten.
        if grid_w >= -band_w && !pv_limit_rule {
            continue;
        }
        if r.get("feedInCtKwh").and_then(Value::as_f64).is_some_and(|c| c < 0.0) {
            continue;
        }
        // Vor `noExport` (kein Akku-Verkauf) und dem Akku-Anteil: gestreckt gespeist wird nur, was die PV live übrig hat.
        if let Some(st) = r.get("pvStretch").filter(|s| s.is_object()) {
            let mut m = base("dcExportMode");
            m.insert("planAction".into(), json!("eos_pv_stretch"));
            m.insert("confidence".into(), json!(EOS_DEFAULT_CONFIDENCE));
            m.insert("pvStretch".into(), st.clone());
            out.push(Value::Object(m));
            continue;
        }
        if r.get("noExport") == Some(&Value::Bool(true)) {
            continue;
        }
        let pv_w = if slot_h > 0.0 { or0(r.get("pvWh")) / slot_h } else { 0.0 };
        let load_w = if slot_h > 0.0 { or0(r.get("loadWh")) / slot_h } else { 0.0 };
        let pv_surplus = crate::jsv::max(0.0, pv_w - load_w);
        let battery_share = crate::jsv::max(0.0, -grid_w - pv_surplus);
        if battery_share <= 0.0 {
            let planned_charge = pv_surplus + grid_w;
            let reserve = if planned_charge > band_w { round(planned_charge) } else { 0.0 };
            let next = rows.get(ri + 1);
            let next_soc = next.and_then(|n| fin(n.get("socPct")));
            if ohm && next.is_some_and(|n| truthy(Some(n))) && next_soc.is_none() {
                continue;
            }
            let target = next_soc.or_else(|| fin(r.get("socPct")));
            let mut m = base("dcExportMode");
            m.insert("planAction".into(), json!("eos_pv_export"));
            m.insert("confidence".into(), json!(EOS_DEFAULT_CONFIDENCE));
            if reserve > 0.0 {
                m.insert("chargeReserveW".into(), num(reserve));
            }
            if let Some(t) = target {
                m.insert("targetSocPct".into(), num(t));
            }
            out.push(Value::Object(m));
            continue;
        }
        let mut m = base("gridSetpointW");
        m.insert("powerW".into(), num(grid_w));
        m.insert("batteryShareW".into(), num(battery_share));
        m.insert("closedLoopExport".into(), json!(true));
        m.insert("planAction".into(), json!("eos_grid_export"));
        m.insert("confidence".into(), json!(EOS_DEFAULT_CONFIDENCE));
        out.push(Value::Object(m));
    }
    Some(out)
}

/// SHA-1 (RFC 3174) als Hex – nur für Node `planIdentity` (createHash('sha1')); kein neues Crate.
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_bekannte_werte() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn ev_schluessel_wie_regex() {
        assert!(is_ev_soc_key("ev1_soc_factor"));
        assert!(is_ev_soc_key("ev_soc_factor"));
        assert!(is_ev_soc_key("car_ev12_soc_factor"));
        assert!(!is_ev_soc_key("battery1_soc_factor"));
        assert!(!is_ev_soc_key("xev1_soc_factor"));
        assert!(has_ev_part("ev1_soc_factor"));
        assert!(has_ev_part("x_ev_soc_factor"));
        assert!(!has_ev_part("battery1_soc_factor"));
        assert!(!has_ev_part("level1_soc_factor"));
    }
}

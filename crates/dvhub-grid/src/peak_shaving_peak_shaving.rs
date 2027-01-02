//! Peak-Shaving-Dienst – Node `createPeakShaving(ctx, deps)` (services/peak-shaving/index.js:559–946 @84694cce).
//!
//! Hält die Spitzen des Abrechnungszeitraums (Datenbank, alle 5 min), das Viertelstunden-Budget (je Zählerabfrage),
//! die Akku-Hilfe beim Netzanschluss-Wächter (Hebel „nativ“) und den Abgleich des EOS-Ziels. Die Rechenbausteine
//! (`resolvePeakShaving`, Lagebild, Budget, Abrechnung) liegen in `dvhub_control::peak_shaving`; hier steht nur der
//! Dienst. Alles, was Node über `ctx`/`deps` holt, geht über [`PsEnv`] – in derselben Reihenfolge wie Node (Beleg:
//! `tests/ps_service_trace.rs` gegen die Spur der Node-Testsuite).
//!
//! Async: `refreshPeaks` wartet in Node auf die Datenbank. Hier ist es dreigeteilt: [`PsService::refresh_begin`] (alle
//! Uhr- und Konfig-Zugriffe wie Node vor dem ersten `await`), [`RefreshJob::run`] (die Abfragen in Node-Reihenfolge
//! über [`PeakStore`], ohne den Dienst zu sperren) und [`PsService::refresh_end`]. Der EOS-Abgleich ebenso:
//! [`PsEnv::eos_sync`] stößt an, der Aufrufer meldet [`PsService::eos_sync_done`]/[`PsService::eos_sync_fail`] und
//! danach [`PsService::eos_sync_end`] (Node `.then`/`.catch`/`.finally`).

use dvhub_config::js::{prop, to_number, truthy};
use dvhub_control::import_limit::{MeterSample, finite_value, meter_import};
use dvhub_control::peak_shaving::billing::{compute_year_billing, resolve_tariff};
use dvhub_control::peak_shaving::budget::{
    BudgetDecision, BudgetInput, BudgetMode, BudgetState, create_budget_state, decide_budget, observe_budget, quarter_hour_slot,
};
use dvhub_control::peak_shaving::{
    BudgetBattery, Lever, MaxDischargeView, PeakShaving, Telemetry, TelemetryInputs, budget_battery_input, budget_reason_text,
    known_max_discharge_w, peak_periods, peak_shaving_status_text, peak_shaving_telemetry, resolve_peak_shaving,
};
use dvhub_types::js::math_round;
use dvhub_types::tz::{berlin_offset_ms, civil_from_days, days_from_civil, iso_string};
use serde_json::{Map, Value, json};

/// Node `METER_MAX_AGE_MS` (Zähler für Budget und Anzeige).
const METER_MAX_AGE_MS: f64 = 15_000.0;
/// Node `CLAMP_FRESH_MS`.
const CLAMP_FRESH_MS: f64 = 30_000.0;
/// Node `MAX_LIMIT_W`.
const MAX_LIMIT_W: f64 = 10_000_000.0;
/// Quelle der Akku-Hilfe (Node `ASSIST_SOURCE`).
pub const ASSIST_SOURCE: &str = "peak-shaving";
/// Abstand der Spitzen-Abfrage (Node `PEAK_REFRESH_MS`).
pub const PEAK_REFRESH_MS: u64 = 300_000;
/// Gültigkeit einer Anforderung der Akku-Hilfe.
const ASSIST_HOLD_MS: f64 = 30_000.0;
/// Node `secondInverterTelemetry` Standard `maxAgeMs`.
const SECOND_MAX_AGE_MS: f64 = 20_000.0;

/// Was `ctx` mitbringt (Node: `typeof … === 'function'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PsCap {
    /// `ctx.telemetryStore.getGridImportPeak`
    GridImportPeak,
    /// `ctx.telemetryStore.getPeakBillingMonths`
    PeakBillingMonths,
    /// `(ctx.batteryAssist || ctx.gridConnection?.batteryAssist).request`
    AssistRequest,
    /// `….release`
    AssistRelease,
    /// `….status`
    AssistStatus,
    /// `ctx.eosConfigSync.sync`
    EosConfigSync,
}

/// Umgebung des Dienstes (Node `ctx` + `deps`).
pub trait PsEnv {
    /// `deps.now()` (Wanduhr, ms).
    fn now(&mut self) -> f64;
    /// `deps.monoNow()` (monotone Uhr, ms).
    fn mono(&mut self) -> f64;
    /// `ctx.getCfg()`.
    fn cfg(&mut self) -> dvhub_core::SharedConfig;
    /// `ctx.state` in Node-Form (`victron`, `meter`, `ctrl`, `schedule`, `sungrowSecond`).
    fn state(&mut self) -> Value;
    fn has(&self, cap: PsCap) -> bool;
    /// `assist.request(req)`; Ergebnis wie Node (auch `null`).
    fn assist_request(&mut self, req: Value) -> Value;
    fn assist_release(&mut self, source: &str);
    /// `assist.status(source)`; `Err` = wirft.
    fn assist_status(&mut self, source: &str) -> Result<Value, String>;
    /// `ctx.eosConfigSync.sync()` anstoßen; `Err` = wirft synchron.
    fn eos_sync(&mut self) -> Result<(), String>;
    /// `ctx.pushLog(event, details, level)`.
    fn log(&mut self, event: &str, details: Value, level: Option<&str>);
    /// `ctx.state.ctrl._peakShaving.assist = v` (legt `ctrl`/`_peakShaving` an wie `??=`).
    fn set_assist(&mut self, v: Value);
}

/// Datenbank-Abfragen (Node `ctx.telemetryStore`): Port aus `dvhub-core`.
pub use dvhub_core::ports::PeakStore;

/// Wirksame Regelwerte (Node: Ergebnis von `resolvePeakShaving`, `adapted` bzw. `control`).
#[derive(Debug, Clone, PartialEq)]
pub struct Ctl {
    pub r: PeakShaving,
    /// Schlüssel von `adapted` (fehlen bei inaktivem Peak Shaving in `control`).
    pub info: Option<AdaptInfo>,
    pub budget: Option<BudgetDecision>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AdaptInfo {
    pub configured_limit_w: Option<f64>,
    pub configured_target_w: Option<f64>,
    pub adapt_scope: &'static str,
    pub reached_peak_w: Option<f64>,
    pub adapted_from: Option<&'static str>,
}

fn n(x: f64) -> Value {
    dvhub_config::js::num(x)
}
fn on(x: Option<f64>) -> Value {
    x.map_or(Value::Null, n)
}

/// Node-Form von `resolvePeakShaving` (ohne `extraFloorPct`, das nur intern mitläuft).
pub fn ps_json(p: &PeakShaving) -> Value {
    json!({
        "enabled": p.enabled, "configured": p.configured, "supported": p.supported, "active": p.active,
        "manufacturer": p.manufacturer, "lever": p.lever.as_str(), "leverText": p.lever_text,
        "builtinAvailable": p.builtin_available, "limitW": on(p.limit_w), "marginW": n(p.margin_w),
        "targetW": on(p.target_w), "releaseHysteresisW": n(p.release_hysteresis_w),
        "minSocPct": on(p.min_soc_pct), "billing15min": p.billing_15min, "adaptToReachedPeak": p.adapt_to_reached_peak,
        "reason": p.reason.map(|r| r.as_str()),
    })
}

/// Node-Form von `decideBudget`.
pub fn budget_json(d: &BudgetDecision) -> Value {
    json!({
        "budgetWh": n(d.budget_wh), "usedWh": n(d.used_wh), "remainingS": on(d.remaining_s), "gapS": n(d.gap_s),
        "slotStartMs": on(d.slot_start_ms), "mode": d.mode.as_str(), "reason": d.reason, "targetW": n(d.target_w),
        "allowedW": on(d.allowed_w), "intervening": d.intervening,
    })
}

/// Node-Form des Budget-Zustands (`_budget`).
pub fn budget_state_json(b: &BudgetState) -> Value {
    json!({
        "slotStartMs": on(b.slot_start_ms), "slotEndMs": on(b.slot_end_ms), "usedWs": n(b.used_ws), "gapMs": n(b.gap_ms),
        "lastMono": on(b.last_mono), "lastWall": on(b.last_wall), "lastW": on(b.last_w),
        "uncertain": b.uncertain.map(|u| u.as_str()), "samples": n(b.samples),
    })
}

impl Ctl {
    pub fn to_json(&self) -> Value {
        let mut v = ps_json(&self.r);
        let o = v.as_object_mut().expect("Objekt");
        if let Some(i) = &self.info {
            o.insert("configuredLimitW".into(), on(i.configured_limit_w));
            o.insert("configuredTargetW".into(), on(i.configured_target_w));
            o.insert("adaptScope".into(), json!(i.adapt_scope));
            o.insert("reachedPeakW".into(), on(i.reached_peak_w));
            o.insert("adaptedFrom".into(), json!(i.adapted_from));
        }
        if let Some(b) = &self.budget {
            o.insert("budget".into(), budget_json(b));
        }
        v
    }
}

/// `Date.parse` für die eigenen ISO-Zeitpunkte (`YYYY-MM-DDTHH:MM:SS.mmmZ`); sonst `NaN`.
fn parse_iso(s: &str) -> f64 {
    let b = s.as_bytes();
    if b.len() != 24 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'.' || b[23] != b'Z' {
        return f64::NAN;
    }
    let num = |a: usize, e: usize| s.get(a..e).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(se), Some(ms)) =
        (num(0, 4), num(5, 7), num(8, 10), num(11, 13), num(14, 16), num(17, 19), num(20, 23))
    else {
        return f64::NAN;
    };
    let days = days_from_civil(y, mo as u32, d as u32);
    (days * 86_400_000 + h * 3_600_000 + mi * 60_000 + se * 1000 + ms) as f64
}

/// tz-fast `localParts(ms)` (Europe/Berlin): Jahr und Monat.
fn local_year_month(ms: f64) -> Option<(i64, u32)> {
    if !ms.is_finite() {
        return None;
    }
    let local = ms as i64 + berlin_offset_ms(((ms / 3_600_000.0).floor() * 3_600_000.0) as i64);
    let (y, m, _) = civil_from_days(local.div_euclid(86_400_000));
    Some((y, m))
}

fn periods_json(now_ms: f64) -> Option<Value> {
    let p = peak_periods(now_ms)?;
    Some(json!({"month": {"start": p.month.start, "end": p.month.end}, "year": {"start": p.year.start, "end": p.year.end}}))
}

fn s_finite(v: Option<&Value>) -> bool {
    finite_value(v).is_some()
}

/// Node `sungrowRealSocPct`.
fn sungrow_real_soc_pct(reported: Option<&Value>, min: Option<&Value>, max: Option<&Value>) -> Option<f64> {
    let r = finite_value(reported)?;
    let clamp = |x: f64| x.clamp(0.0, 100.0);
    let (Some(lo), Some(hi)) = (finite_value(min), finite_value(max)) else { return Some(clamp(r)) };
    if hi <= lo {
        return Some(clamp(r));
    }
    Some(clamp(lo + (r * (hi - lo)) / 100.0))
}

/// Node `sungrowDischargeFloorPct(hard, devMin, buf)`.
fn sungrow_discharge_floor_pct(hard: f64, dev_min: Option<&Value>, buf: f64) -> f64 {
    let buf = if buf.is_finite() { buf.max(0.0) } else { 0.0 };
    let dev = finite_value(dev_min).map(|m| m + buf);
    [Some(hard).filter(|h| h.is_finite()), dev]
        .into_iter()
        .flatten()
        .fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a| a.max(x))))
        .unwrap_or(0.0)
}

/// Node `sungrowSocFloorBufferPct(cfg)`.
fn sungrow_soc_floor_buffer_pct(cfg: &Value) -> f64 {
    let v = to_number(prop(prop(Some(cfg), "sungrow"), "socFloorBufferPct"));
    if v.is_finite() && v >= 0.0 { v.min(50.0) } else { 0.0 }
}

#[derive(Debug, Clone, Copy)]
struct SocView {
    soc: f64,
    floor: f64,
}

/// Node `createPeakShaving` – Zustand des Dienstes.
#[derive(Debug, Clone)]
pub struct PsService {
    /// `peaks` in Node-Form (`month`, `year`, `periods`, `months`, `adapt`, `updatedAt`, `error`).
    peaks: Value,
    timer: bool,
    busy: bool,
    budget: BudgetState,
    budget_log_key: Option<String>,
    assist_held: bool,
    assist_log_key: Option<String>,
    /// `eosKey` (`None` = `undefined`).
    eos_key: Option<String>,
    /// `eosSyncedKey` (`Some(None)` = `null`).
    eos_synced_key: Option<Option<String>>,
    eos_sync_busy: bool,
    last_eos_sync_at: f64,
    /// gesendeter Wert des laufenden Abgleichs (Node `sent`).
    eos_sent: Option<String>,
}

impl Default for PsService {
    fn default() -> Self {
        Self::new()
    }
}

/// Auftrag einer Spitzen-Abfrage (zwischen [`PsService::refresh_begin`] und [`PsService::refresh_end`]).
#[derive(Debug, Clone)]
pub struct RefreshJob {
    pub cfg: dvhub_core::SharedConfig,
    pub now_ms: f64,
    billing: bool,
}

impl RefreshJob {
    /// Die Abfragen in Node-Reihenfolge; `Err` = Fehlertext (Node `e.message`).
    pub async fn run(&self, store: &dyn PeakStore) -> Result<Value, String> {
        let c = &self.cfg;
        let p = periods_json(self.now_ms).ok_or_else(|| "Invalid time value".to_string())?;
        let month = store.grid_import_peak(p["month"].clone()).await?;
        let year = store.grid_import_peak(p["year"].clone()).await?;
        let open_start =
            quarter_hour_slot(self.now_ms).and_then(|s| iso_string(s.start_ms)).ok_or_else(|| "Invalid time value".to_string())?;
        let closed_end = |per: &Value| {
            let end = per["end"].as_str().unwrap_or("");
            if parse_iso(end) > parse_iso(&open_start) { open_start.clone() } else { end.to_string() }
        };
        let adapt_on = resolve_peak_shaving(Some(c)).adapt_to_reached_peak;
        let adapt_month = if adapt_on {
            Some(store.grid_import_peak(json!({"start": p["month"]["start"], "end": closed_end(&p["month"])})).await?)
        } else {
            None
        };
        let adapt_year = if adapt_on {
            Some(store.grid_import_peak(json!({"start": p["year"]["start"], "end": closed_end(&p["year"])})).await?)
        } else {
            None
        };
        let strip = |x: Option<&Value>| match x {
            Some(v) if truthy(Some(v)) => {
                let mut o = Map::new();
                for k in ["slotStart", "powerW"] {
                    if let Some(f) = v.get(k) {
                        o.insert(k.into(), f.clone());
                    }
                }
                Value::Object(o)
            }
            _ => Value::Null,
        };
        let months = if self.billing {
            let mut q = p["year"].clone();
            q["timeZone"] = json!("Europe/Berlin");
            store.peak_billing_months(q).await?
        } else {
            Value::Null
        };
        Ok(json!({
            "month": strip(Some(&month)), "year": strip(Some(&year)), "periods": p, "months": months,
            "adapt": {"month": strip(adapt_month.as_ref()), "year": strip(adapt_year.as_ref())},
            "updatedAt": iso_string(self.now_ms), "error": null,
        }))
    }
}

impl PsService {
    pub fn new() -> Self {
        Self {
            peaks: json!({"month": null, "year": null, "updatedAt": null, "error": null}),
            timer: false,
            busy: false,
            budget: create_budget_state(),
            budget_log_key: None,
            assist_held: false,
            assist_log_key: None,
            eos_key: None,
            eos_synced_key: None,
            eos_sync_busy: false,
            last_eos_sync_at: f64::NEG_INFINITY,
            eos_sent: None,
        }
    }

    /// `_budget` (Node-Form).
    pub fn budget_json(&self) -> Value {
        budget_state_json(&self.budget)
    }

    /// Spitzen (Node `peaks`).
    pub fn peaks(&self) -> &Value {
        &self.peaks
    }

    // --- refreshPeaks -----------------------------------------------------------------------------------------------

    /// Erster Teil von `refreshPeaks(nowMs = now())`: `None` = nichts abzufragen (aus, läuft schon, keine Datenbank).
    pub fn refresh_begin(&mut self, env: &mut dyn PsEnv, now_ms: Option<f64>) -> Option<RefreshJob> {
        let now_ms = now_ms.unwrap_or_else(|| env.now());
        let c = env.cfg();
        if !resolve_peak_shaving(Some(&c)).enabled || self.busy {
            return None;
        }
        if !env.has(PsCap::GridImportPeak) {
            self.peaks["error"] = json!("no_database");
            return None;
        }
        self.busy = true;
        Some(RefreshJob { billing: env.has(PsCap::PeakBillingMonths), cfg: c, now_ms })
    }

    /// Letzter Teil von `refreshPeaks`.
    pub fn refresh_end(&mut self, res: Result<Value, String>) {
        match res {
            Ok(p) => self.peaks = p,
            Err(e) => self.peaks["error"] = json!(e),
        }
        self.busy = false;
    }

    // --- Lagebild ---------------------------------------------------------------------------------------------------

    /// Node `liveDischargeLimitW(c, t)`.
    fn live_discharge_limit_w(state: &Value, c: &Value, t: f64) -> Option<f64> {
        let k = known_max_discharge_w(&MaxDischargeView::from_json(Some(state), Some(c)), t)?;
        if !k.value.is_finite() || k.value <= 0.0 {
            return None;
        }
        let ps = prop(prop(Some(state), "ctrl"), "_peakShaving");
        if prop(prop(ps, "discharge"), "phase") == Some(&json!("lifted")) {
            return None;
        }
        let lw = prop(prop(prop(Some(state), "schedule"), "lastWrite"), "maxDischargeW");
        if truthy(lw) {
            let src = match prop(lw, "source") {
                s if truthy(s) => dvhub_config::js::to_js_string(s),
                _ => String::new(),
            };
            if (src.starts_with("peak_shaving") || src.starts_with("grid_connection")) && to_number(prop(lw, "value")) == k.value {
                return None;
            }
        }
        Some(k.value)
    }

    /// Node `sungrowSocView(c)`; `t` = Wanduhr für den zweiten WR (Node dort `Date.now()`).
    fn sungrow_soc_view(state: &Value, c: &Value, t: f64) -> Option<SocView> {
        if prop(Some(c), "manufacturer").and_then(Value::as_str) != Some("sungrow") {
            return None;
        }
        let v = prop(Some(state), "victron");
        let hard_raw = prop(prop(Some(c), "optimizer"), "hardFloorSocPct");
        let hard = if dvhub_config::js::nullish(hard_raw) { 5.0 } else { to_number(hard_raw) };
        let buf = sungrow_soc_floor_buffer_pct(c);
        let dev = prop(v, "device");
        let master = prop(v, "sungrowMasterSocPct");
        let master_reported = if s_finite(master) { master.cloned() } else { prop(v, "soc").cloned() };
        let ps_min_raw = prop(prop(Some(c), "peakShaving"), "minSocPct");
        let ps_min = to_number(ps_min_raw);
        let ps_floor =
            if ps_min.is_finite() && !dvhub_config::js::nullish(ps_min_raw) && ps_min_raw != Some(&json!("")) { ps_min } else { 0.0 };
        let mut cands: Vec<SocView> = Vec::new();
        let mut add = |reported: Option<&Value>, dmin: Option<&Value>, dmax: Option<&Value>| {
            let Some(real) = sungrow_real_soc_pct(reported, dmin, dmax) else { return };
            let floor = sungrow_discharge_floor_pct(hard, dmin, buf).max(ps_floor);
            cands.push(SocView { soc: real, floor });
        };
        add(master_reported.as_ref(), prop(dev, "minSocPctDevice"), prop(dev, "maxSocPctDevice"));
        let second = prop(prop(Some(c), "sungrow"), "secondInverter");
        if prop(second, "aggregateTelemetry") == Some(&Value::Bool(true)) {
            let s = prop(Some(state), "sungrowSecond");
            let fin = |x: Option<&Value>| !dvhub_config::js::nullish(x) && to_number(x).is_finite();
            if prop(s, "online") == Some(&Value::Bool(true))
                && fin(prop(s, "updatedAt"))
                && t - to_number(prop(s, "updatedAt")) <= SECOND_MAX_AGE_MS
            {
                let g = |k: &str| prop(s, k).filter(|x| fin(Some(x))).map(|x| n(to_number(Some(x))));
                let (soc, mn, mx) = (g("socPct"), g("minSocPctDevice"), g("maxSocPctDevice"));
                add(soc.as_ref(), mn.as_ref(), mx.as_ref());
            }
        }
        cands.into_iter().reduce(|a, b| if b.soc - b.floor < a.soc - a.floor { b } else { a })
    }

    /// Node `realSocState(c)`.
    fn real_soc_state(state: &Value, c: &Value, t: f64) -> Value {
        match Self::sungrow_soc_view(state, c, t) {
            None => state.clone(),
            Some(v) => {
                let mut s = if state.is_object() { state.clone() } else { json!({}) };
                let mut vic = match s.get("victron") {
                    Some(Value::Object(o)) => Value::Object(o.clone()),
                    _ => json!({}),
                };
                vic["soc"] = n(v.soc);
                s["victron"] = vic;
                s
            }
        }
    }

    /// Node `withDeviceFloor(c, r)`.
    fn with_device_floor(state: &Value, c: &Value, r: &PeakShaving, t: f64) -> PeakShaving {
        let mut r = r.clone();
        if let Some(v) = Self::sungrow_soc_view(state, c, t) {
            r.extra_floor_pct = Some(v.floor);
        }
        r
    }

    /// Lagebild wie Node `peakShavingTelemetry(realSocState(c), c, withDeviceFloor(c, r), t)`.
    fn tel(state: &Value, c: &Value, r: &PeakShaving, t: f64) -> Telemetry {
        let real = Self::real_soc_state(state, c, t);
        let rr = Self::with_device_floor(state, c, r, t);
        peak_shaving_telemetry(&TelemetryInputs::from_json(Some(&real), Some(c)), Some(&rr), t)
    }

    /// Node `budgetBattery(c, r, t).battery`.
    fn budget_battery(state: &Value, c: &Value, r: &PeakShaving, t: f64) -> BudgetBattery {
        let tel = Self::tel(state, c, r, t);
        budget_battery_input(Some(c), Some(&tel), Self::live_discharge_limit_w(state, c, t))
    }

    fn meter_import_w(state: &Value, c: &Value, t: f64) -> Option<f64> {
        let m = MeterSample::from_json(prop(Some(state), "meter"));
        let pos = prop(Some(c), "gridPositiveMeans") == Some(&json!("grid_import"));
        let r = meter_import(&m, pos, t, METER_MAX_AGE_MS);
        if r.fresh() { r.import_w } else { None }
    }

    /// Node `adapted(c, r, t)`.
    fn adapted(&self, c: &Value, r: &PeakShaving, t: f64) -> Ctl {
        let scope = if prop(prop(prop(Some(c), "peakShaving"), "tariff"), "model") == Some(&json!("month")) { "month" } else { "year" };
        let pk = if r.adapt_to_reached_peak { prop(self.peaks.get("adapt"), scope) } else { self.peaks.get(scope) };
        let per = prop(self.peaks.get("periods"), scope);
        let cur = if truthy(per) { periods_json(t).map(|p| p[scope].clone()) } else { None };
        let current = truthy(pk)
            && truthy(per)
            && cur.as_ref().is_some_and(|c| truthy(Some(c)) && prop(per, "start") == c.get("start"))
            && s_finite(prop(pk, "powerW"));
        let reached = current.then(|| math_round(to_number(prop(pk, "powerW"))));
        let info = AdaptInfo {
            configured_limit_w: r.limit_w,
            configured_target_w: r.target_w,
            adapt_scope: scope,
            reached_peak_w: reached,
            adapted_from: None,
        };
        let plain = Ctl { r: r.clone(), info: Some(info.clone()), budget: None };
        let Some(reached) = reached.filter(|_| r.active && r.adapt_to_reached_peak) else { return plain };
        let w = MAX_LIMIT_W.min((reached / 100.0).floor() * 100.0);
        if !r.limit_w.is_some_and(|l| w > l) {
            return plain;
        }
        let mut rr = r.clone();
        rr.limit_w = Some(w);
        rr.target_w = Some(w - r.margin_w);
        Ctl { r: rr, info: Some(AdaptInfo { adapted_from: Some(scope), ..info }), budget: None }
    }

    /// Node `control(c, t)` mit Zustand `state`.
    fn control_at(&self, state: &Value, c: &Value, t: f64) -> Ctl {
        let r0 = resolve_peak_shaving(Some(c));
        if !r0.active {
            return Ctl { r: r0, info: None, budget: None };
        }
        let mut ctl = self.adapted(c, &r0, t);
        let battery = Self::budget_battery(state, c, &ctl.r, t);
        let import_w = Self::meter_import_w(state, c, t);
        let dec = decide_budget(
            &self.budget,
            &BudgetInput {
                enabled: ctl.r.billing_15min,
                wall_ms: t,
                limit_w: ctl.r.limit_w.unwrap_or(f64::NAN),
                margin_w: ctl.r.margin_w,
                target_w: ctl.r.target_w.unwrap_or(f64::NAN),
                import_w,
                battery: &battery,
            },
        );
        if dec.mode == BudgetMode::Budget {
            ctl.r.limit_w = Some(dec.target_w);
            ctl.r.target_w = Some(dec.target_w);
        }
        ctl.budget = Some(dec);
        ctl
    }

    /// Node `control(c = cfg(), t = now())`.
    pub fn control(&mut self, env: &mut dyn PsEnv, c: Option<dvhub_core::SharedConfig>, t: Option<f64>) -> Ctl {
        let c = c.unwrap_or_else(|| env.cfg());
        let t = t.unwrap_or_else(|| env.now());
        let state = env.state();
        self.control_at(&state, &c, t)
    }

    /// Node `eosTargetW(c = cfg())`.
    pub fn eos_target_w(&mut self, env: &mut dyn PsEnv, c: Option<dvhub_core::SharedConfig>) -> Option<f64> {
        let c = c.unwrap_or_else(|| env.cfg());
        let r = resolve_peak_shaving(Some(&c));
        if !r.active {
            return None;
        }
        let t = env.now();
        self.adapted(&c, &r, t).r.target_w
    }

    // --- Akku-Hilfe -------------------------------------------------------------------------------------------------

    /// Node `nativeAssist(ctl, t, c)`.
    fn native_assist(&mut self, env: &mut dyn PsEnv, ctl: Option<&Ctl>, t: f64, c: Option<&Value>) {
        let want = ctl.filter(|k| k.r.active && k.r.lever == Lever::Native && k.r.target_w.is_some_and(f64::is_finite));
        let has_request = env.has(PsCap::AssistRequest);
        let Some(ctl) = want.filter(|_| has_request) else {
            if self.assist_held && env.has(PsCap::AssistRelease) {
                env.assist_release(ASSIST_SOURCE);
            }
            self.assist_held = false;
            let st = env.state();
            if truthy(prop(prop(prop(Some(&st), "ctrl"), "_peakShaving"), "assist")) {
                env.set_assist(Value::Null);
            }
            self.assist_log_key = None;
            return;
        };
        let own = c.is_none().then(|| env.cfg());
        let c = c.or(own.as_deref()).unwrap_or(&Value::Null);
        let state = env.state();
        let tel = Self::tel(&state, c, &ctl.r, t);
        let target = ctl.r.target_w.unwrap_or(0.0);
        let res = if tel.soc_ok {
            let v = env.assist_request(
                json!({"source": ASSIST_SOURCE, "maxImportW": n(math_round(target).max(0.0)), "untilMs": n(t + ASSIST_HOLD_MS)}),
            );
            if truthy(Some(&v)) { v } else { json!({}) }
        } else {
            json!({"ok": false, "reason": tel.soc_reason.map_or("soc_unknown", |r| r.as_str())})
        };
        let ok = res.get("ok") == Some(&Value::Bool(true));
        if !ok && env.has(PsCap::AssistRelease) {
            env.assist_release(ASSIST_SOURCE);
        }
        self.assist_held = ok;
        let reason = res.get("reason").filter(|r| truthy(Some(r))).cloned();
        env.set_assist(json!({
            "requested": ok, "maxImportW": n(math_round(target)),
            "reason": if ok { Value::Null } else { reason.clone().unwrap_or_else(|| json!("rejected")) }, "at": n(t),
        }));
        let reason_text = reason.as_ref().map_or(String::new(), |r| dvhub_config::js::to_js_string(Some(r)));
        let key = format!("{ok}|{reason_text}");
        if self.assist_log_key.as_deref() != Some(key.as_str()) {
            self.assist_log_key = Some(key);
            let text = if ok {
                format!("Peak Shaving: Akku-Hilfe angefordert ({})", ctl.r.lever_text)
            } else {
                format!("Peak Shaving: Akku-Hilfe nicht möglich ({})", if reason.is_some() { reason_text.as_str() } else { "abgelehnt" })
            };
            env.log(
                "peak_shaving_assist",
                json!({"requested": ok, "maxImportW": n(math_round(target)), "reason": reason, "lever": ctl.r.lever_text, "text": text}),
                Some(if ok { "info" } else { "warn" }),
            );
        }
    }

    /// Node `nativeHelpW()`.
    fn native_help_w(env: &mut dyn PsEnv) -> f64 {
        if !env.has(PsCap::AssistRequest) || !env.has(PsCap::AssistStatus) {
            return 0.0;
        }
        match env.assist_status(ASSIST_SOURCE) {
            Ok(st) => {
                let h = to_number(prop(Some(&st), "helpW"));
                if h.is_nan() || h == 0.0 { 0.0 } else { h.max(0.0) }
            }
            Err(_) => 0.0,
        }
    }

    // --- Takt -------------------------------------------------------------------------------------------------------

    /// Node `syncEosOnChange()`.
    fn sync_eos_on_change(&mut self, env: &mut dyn PsEnv) -> Result<(), String> {
        let key = self.eos_target_w(env, None).map_or_else(|| "null".to_string(), dvhub_config::js::number_to_string);
        if self.eos_key.is_none() {
            self.eos_key = Some(key.clone());
            self.eos_synced_key = Some(Some(key));
            return Ok(());
        }
        self.eos_key = Some(key.clone());
        if self.eos_synced_key.as_ref() == Some(&Some(key.clone())) || self.eos_sync_busy {
            return Ok(());
        }
        if env.mono() - self.last_eos_sync_at < 60_000.0 {
            return Ok(());
        }
        if !env.has(PsCap::EosConfigSync) {
            return Ok(());
        }
        self.last_eos_sync_at = env.mono();
        self.eos_sent = Some(key);
        self.eos_sync_busy = true;
        env.eos_sync()
    }

    /// `.then(res)` des EOS-Abgleichs.
    pub fn eos_sync_done(&mut self, res: &Value) {
        let inv = "devices/inverters";
        let listed = |k: &str| res.get(k).and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| x.as_str() == Some(inv)));
        let delivered = truthy(Some(res)) && !truthy(prop(prop(Some(res), "errors"), inv)) && (listed("applied") || listed("unchanged"));
        self.eos_synced_key = Some(if delivered { self.eos_sent.clone() } else { None });
    }

    /// `.catch` des EOS-Abgleichs.
    pub fn eos_sync_fail(&mut self) {
        self.eos_synced_key = Some(None);
    }

    /// `.finally` des EOS-Abgleichs.
    pub fn eos_sync_end(&mut self) {
        self.eos_sync_busy = false;
    }

    /// Node `pollTick()` – je Zählerabfrage. `None` = Peak Shaving aus.
    pub fn poll_tick(&mut self, env: &mut dyn PsEnv) -> Option<Ctl> {
        let _ = self.sync_eos_on_change(env);
        let c = env.cfg();
        let r = resolve_peak_shaving(Some(&c));
        if !r.active {
            if self.budget.last_mono.is_some() {
                self.budget = create_budget_state();
            }
            self.budget_log_key = None;
            let t = env.now();
            self.native_assist(env, None, t, None);
            return None;
        }
        let t = env.now();
        let state = env.state();
        let import_w = Self::meter_import_w(&state, &c, t);
        let mono = env.mono();
        let limit = self.adapted(&c, &r, t).r.limit_w.unwrap_or(f64::NAN);
        let _ = observe_budget(&mut self.budget, t, mono, import_w, limit);
        let ctl = self.control_at(&state, &c, t);
        self.native_assist(env, Some(&ctl), t, Some(&c));
        let dec = ctl.budget.clone();
        let key = dec.as_ref().map(|d| format!("{}|{}", d.mode.as_str(), d.reason.as_deref().unwrap_or("null")));
        if key != self.budget_log_key {
            self.budget_log_key = key;
            if let Some(d) = dec {
                let reason = d.reason.clone().unwrap_or_else(|| "null".into());
                let text = if d.mode == BudgetMode::Budget {
                    "Peak Shaving: regelt nach Viertelstunden-Budget (15-min-Mittelwert)".to_string()
                } else {
                    format!("Peak Shaving: Deckel auf den Augenblickswert ({})", budget_reason_text(&reason).unwrap_or(&reason))
                };
                env.log(
                    "peak_shaving_budget",
                    json!({
                        "mode": d.mode.as_str(), "reason": d.reason, "targetW": on(ctl.r.target_w), "limitW": on(r.limit_w),
                        "usedWh": n(d.used_wh), "budgetWh": n(d.budget_wh), "remainingS": on(d.remaining_s), "text": text,
                    }),
                    None,
                );
            }
        }
        Some(ctl)
    }

    // --- Anzeige ----------------------------------------------------------------------------------------------------

    /// Node `billingSummary(c, t)`.
    fn billing_summary(&self, c: &Value, t: f64) -> Value {
        let per = prop(self.peaks.get("periods"), "year");
        let Some(months) = self.peaks.get("months").and_then(Value::as_array) else { return Value::Null };
        if !truthy(per) {
            return Value::Null;
        }
        let Some(cur) = periods_json(t) else { return Value::Null };
        if cur["year"].get("start") != prop(per, "start") {
            return Value::Null;
        }
        let tariff = resolve_tariff(Some(c));
        let start = parse_iso(prop(per, "start").and_then(Value::as_str).unwrap_or(""));
        let end = parse_iso(prop(per, "end").and_then(Value::as_str).unwrap_or(""));
        let y = compute_year_billing(months, &tariff, start, end, t);
        let mstart = prop(prop(self.peaks.get("periods"), "month"), "start");
        let ym_key = if truthy(mstart) {
            local_year_month(parse_iso(mstart.and_then(Value::as_str).unwrap_or(""))).map(|(y, m)| format!("{y}-{m:02}"))
        } else {
            None
        };
        let month = ym_key
            .and_then(|k| {
                y.get("months")
                    .and_then(Value::as_array)
                    .and_then(|a| a.iter().find(|m| m.get("ym").and_then(Value::as_str) == Some(k.as_str())).cloned())
            })
            .unwrap_or(Value::Null);
        let mut year = y;
        if let Some(o) = year.as_object_mut() {
            o.remove("months");
        }
        json!({
            "year": year, "month": month, "tariffComplete": tariff.complete, "tariffMissing": tariff.missing,
            "model": tariff.model.as_str(),
        })
    }

    /// Node `summary()` (`null` = Peak Shaving aus).
    pub fn summary(&mut self, env: &mut dyn PsEnv) -> Value {
        let c = env.cfg();
        let r = resolve_peak_shaving(Some(&c));
        if !r.enabled {
            return Value::Null;
        }
        let s = env.state();
        let t = env.now();
        let ctl = prop(prop(Some(&s), "ctrl"), "_peakShaving").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!({}));
        let cl = ctl.get("clamp").filter(|v| truthy(Some(v)));
        let clamp_at = cl.and_then(|c| c.get("at")).filter(|v| truthy(Some(v))).map_or(0.0, |v| to_number(Some(v)));
        let clamp = match cl {
            Some(c) if t - clamp_at <= CLAMP_FRESH_MS => {
                let mut o = Map::new();
                for k in ["requestedW", "valueW", "mode"] {
                    if let Some(v) = c.get(k) {
                        o.insert(k.into(), v.clone());
                    }
                }
                o.insert("reason".into(), c.get("reason").cloned().unwrap_or(Value::Null));
                if let Some(v) = c.get("source") {
                    o.insert("source".into(), v.clone());
                }
                Value::Object(o)
            }
            _ => Value::Null,
        };
        let dis = ctl.get("discharge");
        let lift = if prop(dis, "phase") == Some(&json!("lifted")) {
            let mut o = Map::new();
            for k in ["liftedW", "since"] {
                if let Some(v) = prop(dis, k) {
                    o.insert(k.into(), v.clone());
                }
            }
            o.insert("waiting".into(), prop(dis, "waiting").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null));
            Value::Object(o)
        } else {
            Value::Null
        };
        let meter = prop(Some(&s), "meter");
        let gi = prop(prop(Some(&s), "victron"), "gridImportW");
        let upd = prop(meter, "updatedAt").filter(|v| truthy(Some(v))).map_or(0.0, |v| to_number(Some(v)));
        let source_at = to_number(prop(meter, "sourceAt"));
        let upd = if source_at > 0.0 { upd.min(source_at) } else { upd };
        let gi_num = gi.map_or(f64::NAN, |v| to_number(Some(v)));
        let meter_fresh = prop(meter, "ok") == Some(&Value::Bool(true)) && (t - upd) < METER_MAX_AGE_MS && gi_num.is_finite();
        let ctl_now = r.active.then(|| self.control_at(&s, &c, t));
        let b = ctl_now.as_ref().and_then(|k| k.budget.clone());
        let ad = self.adapted(&c, &r, t);
        let ai = ad.info.clone().expect("adapted");
        let adapt = json!({
            "on": r.adapt_to_reached_peak, "scope": ai.adapt_scope, "reachedPeakW": on(ai.reached_peak_w),
            "active": ai.adapted_from.is_some(), "effectiveLimitW": on(ad.r.limit_w), "effectiveTargetW": on(ad.r.target_w),
            "suggest": !r.adapt_to_reached_peak && r.limit_w.is_some() && ai.reached_peak_w.is_some_and(|p| r.limit_w.is_some_and(|l| p > l)),
        });
        let ctl_assist = ctl.get("assist").filter(|v| truthy(Some(v))).cloned();
        let assist = match &ctl_assist {
            Some(a) if r.lever == Lever::Native => {
                let mut o = a.as_object().cloned().unwrap_or_default();
                o.insert("helpW".into(), n(Self::native_help_w(env)));
                Value::Object(o)
            }
            _ => Value::Null,
        };
        let builtin = if matches!(r.lever, Lever::Builtin | Lever::BuiltinOff) {
            let mut o = Map::new();
            o.insert("status".into(), json!("ungetestet"));
            if let Some(Value::Object(b)) = ctl.get("builtin").filter(|v| truthy(Some(v))) {
                for (k, v) in b {
                    o.insert(k.clone(), v.clone());
                }
            }
            Value::Object(o)
        } else {
            Value::Null
        };
        let budget = match (&b, &ctl_now) {
            (Some(b), Some(k)) => json!({
                "mode": b.mode.as_str(), "reason": b.reason,
                "reasonText": b.reason.as_ref().map(|r| budget_reason_text(r).map_or_else(|| r.clone(), str::to_string)),
                "controlTargetW": on(k.r.target_w), "allowedW": on(b.allowed_w), "usedWh": n(b.used_wh), "budgetWh": n(b.budget_wh),
                "remainingS": on(b.remaining_s), "gapS": n(b.gap_s), "intervening": b.intervening,
                "slotStart": b.slot_start_ms.and_then(iso_string),
            }),
            _ => Value::Null,
        };
        let tz =
            prop(prop(Some(&c), "schedule"), "timezone").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!("Europe/Berlin"));
        let clamp_acting = clamp.get("mode").is_some_and(|m| m == "target" || m == "net_load");
        let acting = clamp_acting
            || truthy(Some(&lift))
            || (r.lever == Lever::Native
                && truthy(ctl_assist.as_ref().and_then(|a| a.get("requested")))
                && Self::native_help_w(env) > 0.0
                && meter_fresh
                && gi_num >= ctl_now.as_ref().and_then(|k| k.r.target_w).unwrap_or(f64::NAN) - 500.0);
        let pk = &self.peaks;
        json!({
            "enabled": true, "active": r.active, "supported": r.supported, "reason": r.reason.map(|x| x.as_str()),
            "message": peak_shaving_status_text(Some(&r)), "limitW": on(r.limit_w), "targetW": on(r.target_w),
            "marginW": n(r.margin_w), "billing15min": r.billing_15min, "lever": r.lever.as_str(), "leverText": r.lever_text,
            "assist": assist, "builtin": builtin, "adapt": adapt, "budget": budget, "billing": self.billing_summary(&c, t),
            "timezone": tz,
            "importW": if meter_fresh { n(math_round(gi_num).max(0.0)) } else { Value::Null },
            "acting": acting, "clamp": clamp, "lift": lift,
            "peaks": {"month": pk.get("month").cloned().unwrap_or(Value::Null), "year": pk.get("year").cloned().unwrap_or(Value::Null),
                      "updatedAt": pk.get("updatedAt").cloned().unwrap_or(Value::Null), "error": pk.get("error").cloned().unwrap_or(Value::Null)},
        })
    }

    // --- start/stop -------------------------------------------------------------------------------------------------

    /// Node `start()`: `true` = Takt neu angelegt (der Aufrufer fragt dann sofort und alle 5 min die Spitzen ab).
    pub fn start(&mut self) -> bool {
        if self.timer {
            return false;
        }
        self.timer = true;
        true
    }

    /// Node `stop()` (= `stopAll`): Takt weg, Akku-Hilfe zurück.
    pub fn stop(&mut self, env: &mut dyn PsEnv) {
        self.timer = false;
        let t = env.now();
        self.native_assist(env, None, t, None);
    }
}

/// Hilfen für die Schale (`ps_dienst`) und Tests.
pub mod hilfen {
    /// `Date.parse` der eigenen ISO-Zeitpunkte.
    pub fn parse_iso(s: &str) -> f64 {
        super::parse_iso(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Umgebung ohne Rückrufe (alles fehlt), feste Uhr.
    struct Fake {
        t: f64,
        cfg: Value,
        state: Value,
    }

    impl PsEnv for Fake {
        fn now(&mut self) -> f64 {
            self.t
        }
        fn mono(&mut self) -> f64 {
            0.0
        }
        fn cfg(&mut self) -> dvhub_core::SharedConfig {
            self.cfg.clone().into()
        }
        fn state(&mut self) -> Value {
            self.state.clone()
        }
        fn has(&self, _cap: PsCap) -> bool {
            false
        }
        fn assist_request(&mut self, _req: Value) -> Value {
            Value::Null
        }
        fn assist_release(&mut self, _source: &str) {}
        fn assist_status(&mut self, _source: &str) -> Result<Value, String> {
            Ok(Value::Null)
        }
        fn eos_sync(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn log(&mut self, _event: &str, _details: Value, _level: Option<&str>) {}
        fn set_assist(&mut self, _v: Value) {}
    }

    struct Spitze;
    #[async_trait::async_trait]
    impl PeakStore for Spitze {
        async fn grid_import_peak(&self, _p: Value) -> Result<Value, String> {
            Ok(json!({"slotStart": "2026-03-10T08:00:00.000Z", "powerW": 12399}))
        }
        async fn peak_billing_months(&self, _q: Value) -> Result<Value, String> {
            Ok(Value::Null)
        }
    }

    /// Soll aus Node `createPeakShaving` mit denselben Eingaben (Sonde im Scratch, 08.12.): Zähler 14,999 s alt →
    /// Bezug sichtbar, 20 s → `null`; Deckel 25 s alt → sichtbar, 31 s → `null`; Spitze 12 399 W → Grenze 12 300 W
    /// (abgerundet auf 100 W). Deckt die drei Schwellen, die die Testsuite-Spur nicht berührt.
    #[tokio::test]
    async fn schwellen_wie_node() {
        const T: f64 = 1_795_511_100_000.0;
        let mut env = Fake {
            t: T,
            cfg: json!({"updateChannel": "dev", "manufacturer": "victron", "gridPositiveMeans": "grid_import",
                "peakShaving": {"enabled": true, "gridImportLimitW": 10000, "marginW": 300, "billing15min": false, "adaptToReachedPeak": true}}),
            state: json!({"victron": {"gridImportW": 9000}, "meter": {"ok": true, "updatedAt": T - 14_999.0, "grid_total_w": 9000},
                "ctrl": {"_peakShaving": {"clamp": {"requestedW": 12000, "valueW": 9700, "mode": "target", "reason": "x", "source": "eos", "at": T - 25_000.0}}}}),
        };
        let mut svc = PsService::new();
        // ohne Datenbank: Fehler wie Node; mit Spitzen-Abfrage direkt über den Auftrag
        assert!(svc.refresh_begin(&mut env, None).is_none());
        let job = RefreshJob { cfg: env.cfg.clone().into(), now_ms: T, billing: false };
        let res = job.run(&Spitze).await;
        svc.refresh_end(res);
        let a = svc.summary(&mut env);
        assert_eq!(a["importW"], json!(9000));
        assert_eq!(a["clamp"], json!({"requestedW": 12000, "valueW": 9700, "mode": "target", "reason": "x", "source": "eos"}));
        assert_eq!(a["adapt"]["effectiveLimitW"], json!(12300));
        env.state["meter"]["updatedAt"] = json!(T - 20_000.0);
        env.state["ctrl"]["_peakShaving"]["clamp"]["at"] = json!(T - 31_000.0);
        let b = svc.summary(&mut env);
        assert_eq!(b["importW"], Value::Null);
        assert_eq!(b["clamp"], Value::Null);
    }

    #[test]
    fn iso_hin_und_zurueck() {
        for ms in [0.0, 1_795_511_100_000.0, 1_735_686_000_000.0] {
            assert_eq!(parse_iso(&iso_string(ms).expect("iso")), ms);
        }
        assert!(parse_iso("2026-01-01").is_nan());
    }

    #[test]
    fn sungrow_boden() {
        assert_eq!(sungrow_discharge_floor_pct(5.0, Some(&json!(10)), 2.0), 12.0);
        assert_eq!(sungrow_discharge_floor_pct(5.0, Some(&json!("")), 2.0), 5.0);
        assert_eq!(sungrow_real_soc_pct(Some(&json!(50)), Some(&json!(10)), Some(&json!(90))), Some(50.0));
        assert_eq!(sungrow_real_soc_pct(Some(&json!("")), None, None), None);
    }
}

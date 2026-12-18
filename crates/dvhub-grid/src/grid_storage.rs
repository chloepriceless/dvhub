//! Betriebsart „Nur Netzspeicher“ (Graustrom-Arbitrage), Node `services/optimizer/grid-storage.js` @84694cce.
//!
//! Ein Speicher ohne PV-Anlage und ohne Hausverbrauch hinter einem Zähler: PV ist eine Reihe aus Nullen, Verbrauch
//! nur der Ruhebedarf der Anlage (Median des Netzbezugs, wenn der Akku ruht). Den Ruhebedarf misst ein Schätzer, den
//! Node in der EOS-Brücke einmal je Minute füttert (`sampleStandby`, eos-forecast-bridge.js 772–781/2074); hier
//! übernimmt das der Dienst [`StandbyTakt`], die Reihen gibt der Port [`GridStorageView`]
//! (`ctx.ports.grid_storage`) an `dvhub-optimizer`.

use dvhub_config::js::{num, to_number, truthy};
use dvhub_core::ports::GridStorageSeries;
use dvhub_core::{Ctx, Service};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Ruhebedarf, wenn weder Einstellung noch Messung vorliegt.
pub const STANDBY_FALLBACK_W: f64 = 100.0;
/// Darüber ist es kein Ruhebedarf mehr.
const STANDBY_MAX_W: f64 = 2000.0;
/// Akku gilt als ruhend.
const IDLE_BATTERY_W: f64 = 100.0;
const MIN_SAMPLES: usize = 20;
/// 12 h bei einem Wert je Minute.
const MAX_SAMPLES: usize = 720;
/// Node `setInterval(sampleStandby, 60_000)`.
pub const SAMPLE_INTERVAL_MS: u64 = 60_000;

fn opt_flag(cfg: &Value, key: &str) -> bool {
    cfg.get("optimizer").and_then(|o| o.get(key)) == Some(&Value::Bool(true))
}

/// Node `isGridStorageOnly(cfg)`: nur echtes `true`.
pub fn is_grid_storage_only(cfg: &Value) -> bool {
    opt_flag(cfg, "gridStorageOnly")
}

/// Node `isGridChargeWithoutMispel(cfg)`: Netzladen trotz PV ohne MiSpeL-Option, nur echtes `true`.
pub fn is_grid_charge_without_mispel(cfg: &Value) -> bool {
    opt_flag(cfg, "gridChargeWithoutMispel")
}

/// Node `isMispelReleased(cfg)`.
pub fn is_mispel_released(cfg: &Value) -> bool {
    if is_grid_storage_only(cfg) || is_grid_charge_without_mispel(cfg) {
        return true;
    }
    let mode = cfg.get("optimizer").and_then(|o| o.get("mispel")).and_then(|m| m.get("mode")).and_then(Value::as_str);
    matches!(mode, Some("pauschal" | "abgrenzung"))
}

/// Node `isGridChargeLicensed(cfg)`.
pub fn is_grid_charge_licensed(cfg: &Value) -> bool {
    opt_flag(cfg, "allowGridCharge") && is_mispel_released(cfg)
}

/// Node `isEosGridChargeRule(rule)`.
pub fn is_eos_grid_charge_rule(rule: &Value) -> bool {
    let s = |k: &str| rule.get(k).and_then(Value::as_str);
    s("source") == Some("forecast_optimizer")
        && s("optimizer") != Some("internal")
        && s("target") == Some("gridSetpointW")
        && to_number(rule.get("value")) > 0.0
        && !(s("optimizer") == Some("eos") && rule.get("closedLoopHold") == Some(&Value::Bool(true)))
}

/// Node `mayExecuteGridCharge(cfg, {eos})`.
pub fn may_execute_grid_charge(cfg: &Value, eos: bool) -> bool {
    if eos { is_grid_charge_licensed(cfg) } else { truthy(cfg.get("optimizer").and_then(|o| o.get("allowGridCharge"))) }
}

/// Node `gridImportW(meterTotalW, gridPositiveMeans)`: Netzbezug (positiv = Bezug), `None` = nicht endlich.
pub fn grid_import_w(meter_total_w: Option<&Value>, grid_positive_means: Option<&Value>) -> Option<f64> {
    let v = to_number(meter_total_w);
    if !v.is_finite() {
        return None;
    }
    Some(if grid_positive_means.and_then(Value::as_str) == Some("grid_import") { v } else { -v })
}

/// Node `createStandbyEstimator()`: Median des Netzbezugs in den Momenten, in denen der Akku ruht.
#[derive(Debug, Default, Clone)]
pub struct StandbyEstimator {
    samples: VecDeque<f64>,
}

impl StandbyEstimator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Node `sample({importW, batteryPowerW})`: `true`, wenn der Wert übernommen wurde. `None` = `null`/fehlt.
    pub fn sample(&mut self, import_w: Option<&Value>, battery_power_w: Option<&Value>) -> bool {
        let absent = |v: Option<&Value>| v.is_none_or(Value::is_null);
        if absent(import_w) || absent(battery_power_w) {
            return false;
        }
        let (imp, bat) = (to_number(import_w), to_number(battery_power_w));
        if !imp.is_finite() || !bat.is_finite() || bat.abs() > IDLE_BATTERY_W || imp < 0.0 || imp > STANDBY_MAX_W {
            return false;
        }
        self.samples.push_back(imp);
        if self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }
        true
    }

    /// Node `estimateW()`: Watt (JS `Math.round`), `None` solange zu wenige Werte da sind.
    pub fn estimate_w(&self) -> Option<f64> {
        if self.samples.len() < MIN_SAMPLES {
            return None;
        }
        let mut s: Vec<f64> = self.samples.iter().copied().collect();
        s.sort_by(f64::total_cmp);
        let mid = s.len() >> 1;
        let m = if s.len() % 2 == 1 { s[mid] } else { (s[mid - 1] + s[mid]) / 2.0 };
        Some((m + 0.5).floor())
    }

    /// Node `count()`.
    pub fn count(&self) -> usize {
        self.samples.len()
    }
}

/// Node `resolveStandbyW(cfg, estimator)`: `(watts, source)` mit `source` ∈ `config`/`measured`/`fallback`.
pub fn resolve_standby_w(cfg: &Value, estimator: Option<&StandbyEstimator>) -> (f64, &'static str) {
    let fixed = to_number(cfg.get("optimizer").and_then(|o| o.get("gridStorageStandbyW")));
    if fixed.is_finite() && fixed > 0.0 {
        return (fixed.min(STANDBY_MAX_W), "config");
    }
    match estimator.and_then(StandbyEstimator::estimate_w) {
        Some(w) => (w, "measured"),
        None => (STANDBY_FALLBACK_W, "fallback"),
    }
}

/// Zeitpunkt eines Preis-Slots wie Node: `sl.start ?? sl.ts`, Zahl direkt, sonst `Date.parse`.
fn slot_time(sl: &Value) -> Option<f64> {
    let v = sl.get("start").filter(|v| !v.is_null()).or_else(|| sl.get("ts"))?;
    let t = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => dvhub_types::jsdate::date_parse(s)? as f64,
        _ => return None,
    };
    t.is_finite().then_some(t)
}

/// Node `buildGridStorageSeries(priceSlots, standbyW, nowMs)`: PV-Reihe (Viertelstunden, 0 W) und Verbrauchsreihe
/// (Stunden, Ruhebedarf) von zwei Stunden vor jetzt bis zum Ende des letzten Preis-Slots.
pub fn build_grid_storage_series(price_slots: &[Value], standby_w: f64, now_ms: f64) -> (Vec<Value>, Vec<Value>) {
    const HOUR: f64 = 3_600_000.0;
    const QUARTER: f64 = 900_000.0;
    let mut last: Option<f64> = None;
    for t in price_slots.iter().filter_map(slot_time) {
        if last.is_none_or(|l| t > l) {
            last = Some(t);
        }
    }
    let Some(last) = last else { return (Vec::new(), Vec::new()) };
    let from = (now_ms / HOUR).floor() * HOUR - 2.0 * HOUR;
    let until = (last / HOUR).floor() * HOUR + HOUR;
    let iso = |t: f64| dvhub_types::tz::iso_string(t).map_or(Value::Null, Value::String);
    let (mut pv, mut load) = (Vec::new(), Vec::new());
    let mut t = from;
    while t < until {
        load.push(json!({"start": iso(t), "powerW": num(standby_w)}));
        for q in 0..4 {
            pv.push(json!({"start": iso(t + f64::from(q) * QUARTER), "powerW": 0}));
        }
        t += HOUR;
    }
    (pv, load)
}

/// Port `ctx.ports.grid_storage`: Node eos-forecast-bridge.js 1564–1566. Ob die Betriebsart
/// gilt (`isGridStorageOnly`), prüft der Aufrufer wie Node an der Aufrufstelle.
pub struct GridStorageView {
    pub estimator: Arc<Mutex<StandbyEstimator>>,
}

impl GridStorageSeries for GridStorageView {
    fn grid_storage_series(&self, cfg: &Value, price_slots: &[Value], now_ms: f64) -> Option<Value> {
        let est = self.estimator.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (watts, source) = resolve_standby_w(cfg, Some(&est));
        let (pv, load) = build_grid_storage_series(price_slots, watts, now_ms);
        let mut gs = Map::new();
        gs.insert("standbyW".into(), num(watts));
        gs.insert("standbySource".into(), json!(source));
        gs.insert("samples".into(), json!(est.count()));
        Some(json!({"pvSlots": pv, "loadSlots": load, "gridStorage": gs}))
    }
}

/// Node `sampleStandby()` auf einem Node-Zustand (`meter`, `victron`): nur bei „Nur Netzspeicher“ und `meter.ok`.
pub fn sample_standby(est: &mut StandbyEstimator, cfg: &Value, state: &Value) {
    if !is_grid_storage_only(cfg) || !truthy(state.get("meter").and_then(|m| m.get("ok"))) {
        return;
    }
    let imp = grid_import_w(state.get("meter").and_then(|m| m.get("grid_total_w")), cfg.get("gridPositiveMeans")).map(num);
    est.sample(imp.as_ref(), state.get("victron").and_then(|v| v.get("batteryPowerW")));
}

/// Dienst: einmal je Minute ein Wert für den Schätzer (Node `setInterval(sampleStandby, 60_000)`, erster Wert nach
/// einer Minute).
pub struct StandbyTakt {
    pub estimator: Arc<Mutex<StandbyEstimator>>,
}

#[async_trait::async_trait]
impl Service for StandbyTakt {
    fn name(&self) -> &'static str {
        "grid_storage_standby"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let stop = ctx.shutdown.clone();
        let est = Arc::clone(&self.estimator);
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_millis(SAMPLE_INTERVAL_MS));
            iv.tick().await;
            loop {
                tokio::select! {
                    _ = iv.tick() => {
                        let cfg = ctx.config.current().effective_config.clone();
                        let state = crate::netz::node_state(&ctx);
                        sample_standby(&mut est.lock().unwrap_or_else(std::sync::PoisonError::into_inner), &cfg, &state);
                    }
                    () = stop.wait() => break,
                }
            }
        });
        Ok(())
    }
    async fn stop(&self) {}
}

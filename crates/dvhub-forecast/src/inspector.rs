//! Prognose-Inspektor (Node `services/forecast/inspector.js` @84694cce), Teil `dvhub-forecast`: PV-Dienste (`getPvProviders`,
//! `pvProviderStatus`) und Last (`getLoad`). `getEos` und `getOptimizerCold` gehören `dvhub-optimizer` (routes.json-Streitfall).

use crate::env::{Env, SharedState, lock};
use crate::js;
use crate::pv_learning::{Learned, PvLearning};
use crate::pv_provider_setup::{PV_PROVIDERS, plan_pv_providers, provider_label};
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::sync::Arc;

const QUARTER_MS: i64 = 15 * 60 * 1000;

/// `pvProviderStatus({plan, ensembleWeights, providers, activeModel})` → `{members, status}`.
pub fn pv_provider_status(plan: Option<&Value>, weights: Option<&Value>, providers: Option<&Value>, active_model: Option<&Value>) -> Value {
    let weights = weights.filter(|w| w.is_object() || w.is_array());
    let members: Vec<String> = weights
        .and_then(Value::as_object)
        .map(|w| {
            w.iter()
                .filter(|(k, v)| {
                    let n = js::number(Some(v));
                    *k != "combined" && n.is_finite() && n > 0.0
                })
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default();
    let mut out = Map::new();
    for k in PV_PROVIDERS {
        let p = plan.and_then(|p| p.pointer(&format!("/providers/{k}"))).filter(|p| js::truthy(Some(p)));
        let in_ens = members.iter().any(|m| m == k);
        let has_rows = providers.and_then(|p| p.get(k)).and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        let eligible = p.map(|p| p.get("eligible") == Some(&Value::Bool(true)));
        let field = |n: &str| p.map_or(Value::Null, |p| p.get(n).cloned().unwrap_or(Value::Null));
        let mut reason = field("reason");
        let mut hint = field("hint");
        let status;
        if in_ens && eligible != Some(false) {
            status = "member";
            reason = Value::Null;
            hint = Value::Null;
        } else if in_ens {
            status = "leaving";
            let extra = if js::truthy(Some(&hint)) { format!(" — {}", js::to_js_string(Some(&hint))) } else { String::new() };
            hint = json!(format!("noch im Ensemble des letzten Laufs, fällt beim nächsten Lauf heraus{extra}"));
        } else if p.is_some_and(|p| !js::truthy(p.get("configured"))) {
            status = "not_configured";
        } else if p.is_some_and(|p| !js::truthy(p.get("eligible"))) {
            status = "not_applicable";
        } else if p.is_some_and(|p| !js::truthy(p.get("selected"))) {
            status = "excluded_by_mode";
        } else if weights.is_none() && active_model.and_then(Value::as_str) == Some(k) && has_rows {
            status = "single";
            reason = Value::Null;
            hint = json!("einzige Quelle — kein Ensemble");
        } else if !has_rows {
            status = "no_data";
            reason = json!("no_data");
            hint = json!("liefert gerade keine Daten");
        } else {
            status = "waiting";
            reason = json!("not_in_last_run");
            hint = json!("war im letzten Prognose-Lauf nicht dabei");
        }
        out.insert(
            k.into(),
            json!({
                "label": provider_label(k).unwrap_or(k),
                "status": status,
                "inEnsemble": in_ens,
                "weight": if in_ens { js::jnum(js::number(weights.and_then(|w| w.get(k)))) } else { Value::Null },
                "configured": field("configured"),
                "eligible": eligible,
                "selected": field("selected"),
                "hasRows": has_rows,
                "reason": reason,
                "hint": hint,
            }),
        );
    }
    json!({ "members": members, "status": out })
}

/// Ablage-Lesezugriffe des Inspektors (`None` = keine Ablage bzw. Methode fehlt).
#[async_trait]
pub trait InspectorStore: Send + Sync {
    async fn get_latest_pv_forecast(&self, from: &Value, to: &Value) -> Option<Result<Vec<Value>, String>>;
    async fn get_latest_load_forecast(&self, from: &Value, to: &Value) -> Option<Result<Vec<Value>, String>>;
}

#[async_trait]
impl InspectorStore for crate::forecast_store::ForecastStore {
    async fn get_latest_pv_forecast(&self, from: &Value, to: &Value) -> Option<Result<Vec<Value>, String>> {
        Some(crate::forecast_store::ForecastStore::get_latest_pv_forecast(self, from, to).await.map_err(|e| e.message))
    }
    async fn get_latest_load_forecast(&self, from: &Value, to: &Value) -> Option<Result<Vec<Value>, String>> {
        Some(crate::forecast_store::ForecastStore::get_latest_load_forecast(self, from, to).await.map_err(|e| e.message))
    }
}

/// `telemetryStore.listLoadActualSlots({start, end})` (`dvhub-store`) → `{start, powerW}`.
#[async_trait]
pub trait LoadActuals: Send + Sync {
    async fn list_load_actual_slots(&self, from: &Value, to: &Value) -> Result<Vec<Value>, String>;
}

/// Plan-Quelle (Node `forecastService.pvProviderPlan()`).
pub type PlanFn = Arc<dyn Fn() -> Value + Send + Sync>;

/// `r.ts_utc instanceof Date ? toISOString() : String(r.ts_utc)` (Datum aus der Ablage ist hier ISO-Text).
fn ts_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::Object(o)) if o.contains_key("$date") => js::ts_of(v).map_or_else(String::new, js::iso),
        other => js::to_js_string(other),
    }
}

/// Je Dienst mit gezählten Ständen: Faktor (ab genug Tagen), genutztes Gewicht, Beginn.
fn correction_rows(l: &Learned, usual: &Value) -> Vec<Value> {
    PV_PROVIDERS
        .iter()
        .filter_map(|p| {
            let since = l.since.get(*p)?;
            let days = l.days.get(*p).copied().unwrap_or(0);
            let weight = match &l.weights {
                Some(w) => w.get(*p).cloned().unwrap_or_else(|| json!(0)),
                None => usual.get(*p).cloned().unwrap_or(Value::Null),
            };
            let factor = l.factor.get(*p).filter(|_| days >= crate::pv_learning::BIAS_MIN_DAYS);
            Some(json!({ "provider": p, "label": provider_label(p), "factor": factor, "days": days, "weight": weight, "since": since }))
        })
        .collect()
}

pub struct Inspector {
    env: Env,
    state: Option<SharedState>,
    store: Option<Arc<dyn InspectorStore>>,
    actuals: Option<Arc<dyn LoadActuals>>,
    plan: Option<PlanFn>,
    learning: Option<Arc<PvLearning>>,
}

impl Inspector {
    /// Mit lernender Korrektur nennt der PV-Teil je Dienst Faktor, Gewicht und Beginn (`correction`).
    pub fn with_learning(mut self, learning: Arc<PvLearning>) -> Self {
        self.learning = Some(learning);
        self
    }

    pub fn new(
        env: Env,
        state: Option<SharedState>,
        store: Option<Arc<dyn InspectorStore>>,
        actuals: Option<Arc<dyn LoadActuals>>,
        plan: Option<PlanFn>,
    ) -> Self {
        env.log("inspector_init", json!({ "hasStore": store.is_some(), "hasTelemetry": actuals.is_some() }));
        Self { env, state, store, actuals, plan, learning: None }
    }

    /// `{from, to}` (fehlend = `undefined`, in JSON weggelassen).
    fn window(from: Option<&Value>, to: Option<&Value>) -> Value {
        let mut m = Map::new();
        if let Some(f) = from {
            m.insert("from".into(), f.clone());
        }
        if let Some(t) = to {
            m.insert("to".into(), t.clone());
        }
        Value::Object(m)
    }

    /// `getPvProviders({from, to})`.
    pub async fn get_pv_providers(&self, from: Option<&Value>, to: Option<&Value>) -> Value {
        let window = Self::window(from, to);
        let (from, to) = (from.unwrap_or(&Value::Null), to.unwrap_or(&Value::Null));
        let rows = match &self.store {
            None => None,
            Some(s) => s.get_latest_pv_forecast(from, to).await,
        };
        let rows = match rows {
            None => return json!({ "ok": false, "error": "store_unavailable", "window": window }),
            Some(Err(e)) => {
                self.env.log("inspector_pv_providers_query_error", json!({ "error": e }));
                return json!({ "ok": false, "error": "query_failed", "window": window });
            }
            Some(Ok(r)) => r,
        };
        let mut providers: Map<String, Value> = Map::new();
        let mut fetched: Map<String, Value> = Map::new();
        let mut fetched_ms: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
        for r in &rows {
            if !r.is_object() {
                continue;
            }
            let model = r.get("model").filter(|v| js::truthy(Some(v))).map_or_else(|| "unknown".into(), |v| js::to_js_string(Some(v)));
            let p = js::number(r.get("power_w"));
            let conf = r.get("confidence").filter(|v| !v.is_null()).map(|v| js::number(Some(v))).filter(|c| c.is_finite());
            let e = providers.entry(model.clone()).or_insert_with(|| json!([]));
            e.as_array_mut().expect("Liste").push(json!({
                "ts_utc": ts_text(r.get("ts_utc")),
                "power_w": js::jnum(if p.is_finite() { p } else { 0.0 }),
                "confidence": js::jopt(conf),
            }));
            let f = r.get("fetched_at").filter(|v| js::truthy(Some(v))).and_then(|v| js::ts_of(Some(v)));
            if let Some(f) = f
                && fetched_ms.get(&model).is_none_or(|old| f > *old)
            {
                fetched_ms.insert(model.clone(), f);
                fetched.insert(model, json!(js::iso(f)));
            }
        }
        let mut res_by: Map<String, Value> = Map::new();
        for (m, list) in &mut providers {
            let slots = list.as_array_mut().expect("Liste");
            slots.sort_by(|a, b| a["ts_utc"].as_str().unwrap_or("").cmp(b["ts_utc"].as_str().unwrap_or("")));
            if slots.len() < 2 {
                continue;
            }
            let t = |s: &Value| s["ts_utc"].as_str().and_then(js::date_parse_tag_ueberlauf);
            let mut gaps: Vec<i64> =
                slots.windows(2).filter_map(|w| Some((t(&w[0])?, t(&w[1])?))).filter(|(a, b)| b > a).map(|(a, b)| b - a).collect();
            if gaps.is_empty() {
                continue;
            }
            gaps.sort_unstable();
            let median = gaps[gaps.len() / 2];
            let minutes = dvhub_types::js::math_round(median as f64 / 60000.0);
            if median > 0 {
                res_by.insert(m.clone(), js::jnum(minutes));
            }
            if median <= QUARTER_MS {
                continue;
            }
            let sub = dvhub_types::js::math_round(median as f64 / QUARTER_MS as f64).clamp(1.0, 4.0) as i64;
            let mut filled = Vec::new();
            for (i, s) in slots.iter().enumerate() {
                let Some(base) = t(s) else {
                    filled.push(s.clone());
                    continue;
                };
                let mut this = sub;
                if let Some(next) = slots.get(i + 1).and_then(t)
                    && next > base
                {
                    this = sub.min((dvhub_types::js::math_round((next - base) as f64 / QUARTER_MS as f64) as i64).max(1));
                }
                for q in 0..this {
                    filled
                        .push(json!({ "ts_utc": js::iso(base + q * QUARTER_MS), "power_w": s["power_w"], "confidence": s["confidence"] }));
                }
            }
            *slots = filled;
        }
        let pv_state = self.state.as_ref().map(|s| lock(s).get("pv").cloned().unwrap_or(Value::Null));
        let weights =
            pv_state.as_ref().and_then(|p| p.get("ensembleWeights")).filter(|w| js::truthy(Some(w))).cloned().unwrap_or(Value::Null);
        let plan = match &self.plan {
            Some(f) => f(),
            None => {
                let py = self.state.as_ref().is_some_and(|s| js::truthy(lock(s).get("pythonAvailable")));
                let cfg = self.env.cfg();
                let cfg = if js::truthy(Some(&cfg)) { cfg } else { json!({}) };
                plan_pv_providers(&cfg, py).to_json()
            }
        };
        let active = pv_state.as_ref().and_then(|p| p.get("model")).filter(|v| js::truthy(Some(v))).cloned().unwrap_or(Value::Null);
        let providers = Value::Object(providers);
        let st = pv_provider_status(Some(&plan), Some(&weights).filter(|w| !w.is_null()), Some(&providers), Some(&active));
        let members = st["members"].clone();
        let n_members = members.as_array().map_or(0, Vec::len);
        let model_count = providers.as_object().map_or(0, Map::len);
        let correction = match &self.learning {
            Some(l) => Some(correction_rows(&l.current().await, &weights)),
            None => None,
        };
        let mut out = json!({
            "window": window,
            "providers": providers,
            "ensembleWeights": weights,
            "ensembleActive": js::truthy(Some(&weights)),
            "ensembleMembers": members,
            "providerStatus": st["status"],
            "activeModel": active,
            "pvModel": plan.get("requestedModel").cloned().unwrap_or(Value::Null),
            "modelFallback": plan.get("fallback").cloned().unwrap_or(Value::Null),
            "oldestFetchedAt": fetched,
            "resolutionMinByProvider": res_by,
            "meta": { "rowCount": rows.len(), "modelCount": model_count, "ensembleMemberCount": n_members },
        });
        if let Some(c) = correction.filter(|c| !c.is_empty()) {
            out["correction"] = Value::Array(c);
        }
        out
    }

    /// `getLoad({from, to})`: Lastprognose je Modell und gemessene Last.
    pub async fn get_load(&self, from: Option<&Value>, to: Option<&Value>) -> Value {
        let window = Self::window(from, to);
        let (from, to) = (from.unwrap_or(&Value::Null), to.unwrap_or(&Value::Null));
        let Some(store) = &self.store else { return json!({ "ok": false, "error": "store_unavailable", "window": window }) };
        let actuals = async {
            match &self.actuals {
                Some(a) => a.list_load_actual_slots(from, to).await,
                None => Ok(Vec::new()),
            }
        };
        let (fr, ar) = tokio::join!(store.get_latest_load_forecast(from, to), actuals);
        let fr = match fr {
            None => return json!({ "ok": false, "error": "store_unavailable", "window": window }),
            Some(r) => r,
        };
        let (forecast, actual) = match (fr, ar) {
            (Ok(f), Ok(a)) => (f, a),
            (Err(e), _) | (_, Err(e)) => {
                self.env.log("inspector_load_query_error", json!({ "error": e }));
                return json!({ "ok": false, "error": "query_failed", "window": window });
            }
        };
        let mut models: Map<String, Value> = Map::new();
        for r in &forecast {
            if !r.is_object() {
                continue;
            }
            let m = r.get("model").filter(|v| js::truthy(Some(v))).map_or_else(|| "unknown".into(), |v| js::to_js_string(Some(v)));
            let p = js::number(r.get("power_w"));
            models
                .entry(m)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .expect("Liste")
                .push(json!({ "ts_utc": ts_text(r.get("ts_utc")), "power_w": js::jnum(if p.is_finite() { p } else { 0.0 }) }));
        }
        for list in models.values_mut() {
            list.as_array_mut().expect("Liste").sort_by(|a, b| a["ts_utc"].as_str().unwrap_or("").cmp(b["ts_utc"].as_str().unwrap_or("")));
        }
        let mut act: Vec<Value> = actual
            .iter()
            .map(|r| {
                let ts = match r.get("start") {
                    Some(Value::String(s)) => s.clone(),
                    other => js::ts_of(other).map_or_else(String::new, js::iso),
                };
                let p = js::number(r.get("powerW"));
                json!({ "ts_utc": ts, "power_w": js::jnum(if p.is_nan() || p == 0.0 { 0.0 } else { p }) })
            })
            .collect();
        act.sort_by(|a, b| a["ts_utc"].as_str().unwrap_or("").cmp(b["ts_utc"].as_str().unwrap_or("")));
        let fallback = models.get("sql_weekday_fallback").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        json!({
            "window": window,
            "models": models,
            "actual": act,
            "meta": { "sqlWeekdayFallbackActive": fallback, "rowCount": forecast.len(), "actualCount": actual.len() },
        })
    }
}

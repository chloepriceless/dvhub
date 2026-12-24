//! EOS-Schwelle: Port von Node `services/optimizer/eos-threshold-assist.js` @84694cce.
//!
//! Plant EOS einen Slot, in dem der Akku hält oder aus dem Netz lädt, und gibt dazu eine Schwelle mit
//! (`peakShavingThresholdW`), soll der Akku Last über dieser Schwelle decken. Der Steuertakt ruft je Takt [`tick`]
//! mit der wirksamen `gridSetpointW`-Regel; die Schwelle geht als Akku-Hilfe (`maxImportW`) an den
//! Netzanschluss-Wächter, außer Peak Shaving oder der Wächter decken sie schon. Ergebnis = `state.ctrl.eosThreshold`.
//!
//! [`tick`]: EosThresholdAssist::tick

use dvhub_config::js::{num, prop, to_js_string, to_number, truthy};
use dvhub_control::grid_connection::resolve_battery_lever;
use dvhub_types::js::{math_round, to_fixed};
use serde_json::{Map, Value, json};

/// Quelle der Anforderung beim Wächter.
pub const EOS_THRESHOLD_SOURCE: &str = "eos-threshold";

/// Schwelle (W) einer EOS-Regel, die den Akku hält oder aus dem Netz lädt – sonst `None` (Node `eosThresholdForRule`).
pub fn eos_threshold_for_rule(rule: Option<&Value>) -> Option<f64> {
    let r = rule.filter(|r| r.is_object() || r.is_array())?;
    let g = |k: &str| prop(Some(r), k);
    if g("source") != Some(&json!("forecast_optimizer")) || g("optimizer") != Some(&json!("eos")) {
        return None;
    }
    if g("target").is_some_and(|t| !t.is_null()) && g("target") != Some(&json!("gridSetpointW")) {
        return None;
    }
    if g("closedLoopExport") == Some(&Value::Bool(true)) {
        return None;
    }
    let holds = g("closedLoopHold") == Some(&Value::Bool(true)) || to_number(g("value")) > 0.0;
    if !holds {
        return None;
    }
    match g("peakShavingThresholdW") {
        None | Some(Value::Null | Value::Bool(_)) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        raw => Some(to_number(raw)).filter(|w| w.is_finite() && *w >= 0.0).map(math_round),
    }
}

/// Was `ctx.batteryAssist` gerade anbietet (Node prüft je Takt `typeof … === 'function'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AssistShape {
    pub request: bool,
    pub release: bool,
    pub status: bool,
}

/// Umgebung (Node `deps`).
pub trait EtEnv {
    fn now(&mut self) -> f64;
    fn cfg(&mut self) -> dvhub_core::SharedConfig;
    /// `state.ctrl?.discretionaryWritesPaused === true`
    fn paused(&mut self) -> bool;
    /// `getAssist()`; `None` = keine Akku-Hilfe.
    fn assist(&mut self) -> Option<AssistShape>;
    fn assist_request(&mut self, q: &Value) -> Value;
    fn assist_release(&mut self, source: &str);
    /// `Err` = wirft (dann wirft auch `tick`).
    fn assist_status(&mut self, source: &str) -> Result<Value, String>;
    /// `getPeakShavingTargetW()`; `Err` = wirft (gilt als `null`).
    fn ps_target_w(&mut self) -> Result<Value, String>;
    fn log(&mut self, event: &str, data: Value);
}

/// Zustand (Node-Closure von `createEosThresholdAssist`).
#[derive(Debug, Default, Clone)]
pub struct EosThresholdAssist {
    held: bool,
    log_key: Option<String>,
    /// `state.ctrl.eosThreshold`
    pub info: Value,
}

impl EosThresholdAssist {
    pub fn new() -> Self {
        Self::default()
    }

    fn publish(&mut self, env: &mut dyn EtEnv, info: Value) {
        self.info = info.clone();
        let key = (!info.is_null()).then(|| {
            let s = |k: &str| match info.get(k) {
                None | Some(Value::Null) => String::new(),
                v => to_js_string(v),
            };
            format!("{}|{}|{}|{}", to_js_string(info.get("thresholdW")), to_js_string(info.get("requested")), s("reason"), s("coveredBy"))
        });
        if key == self.log_key {
            return;
        }
        self.log_key = key;
        if info.is_null() {
            env.log("eos_threshold_released", json!({}));
            return;
        }
        let kw = to_fixed(to_number(info.get("thresholdW")) / 1000.0, 1).replace('.', ",");
        let covered = info.get("coveredBy").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
        let reason = info.get("reason").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
        let text = if truthy(info.get("requested")) || truthy(Some(&covered)) {
            let via = match covered.as_str() {
                Some("peak-shaving") => " (über Peak Shaving)",
                _ if truthy(Some(&covered)) => " (über den Netzanschluss-Wächter)",
                _ => "",
            };
            format!("EOS: Akku deckt über {kw} kW{via}")
        } else {
            format!("EOS-Schwelle {kw} kW nicht wirksam ({})", to_js_string(info.get("reason").or(Some(&Value::Null))))
        };
        env.log(
            "eos_threshold",
            json!({"thresholdW": info.get("thresholdW").cloned().unwrap_or(Value::Null), "requested": info.get("requested").cloned().unwrap_or(Value::Null),
                "reason": reason, "coveredBy": covered, "text": text}),
        );
    }

    fn drop_req(&mut self, env: &mut dyn EtEnv, assist: Option<AssistShape>) {
        if self.held && assist.is_some_and(|a| a.release) {
            env.assist_release(EOS_THRESHOLD_SOURCE);
        }
        self.held = false;
    }

    /// Je Steuertakt mit der wirksamen `gridSetpointW`-Regel (`None` = keine). Ergebnis wie Node (`null` oder
    /// `state.ctrl.eosThreshold`); der neue Stand steht danach in [`Self::info`]. `Err` = `assist.status` warf.
    pub fn tick(&mut self, env: &mut dyn EtEnv, rule: Option<&Value>) -> Result<Value, String> {
        let assist = env.assist();
        let threshold = eos_threshold_for_rule(rule);
        let Some(threshold) = threshold.filter(|_| assist.is_some_and(|a| a.request)) else {
            self.drop_req(env, assist);
            if !self.info.is_null() || self.log_key.is_some() {
                self.publish(env, Value::Null);
            }
            return Ok(Value::Null);
        };
        let rule = rule.unwrap_or(&Value::Null);
        let mut base = Map::new();
        base.insert("thresholdW".into(), num(threshold));
        base.insert("ruleId".into(), prop(Some(rule), "id").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null));
        base.insert("at".into(), num(env.now()));
        let with = |extra: Value| {
            let mut m = base.clone();
            if let Value::Object(x) = extra {
                m.extend(x);
            }
            Value::Object(m)
        };
        if env.paused() {
            self.drop_req(env, assist);
            self.publish(env, with(json!({"requested": false, "reason": "emergency_stop"})));
            return Ok(self.info.clone());
        }
        let cfg = env.cfg();
        let cfg = if truthy(Some(&cfg)) { cfg } else { json!({}).into() };
        if !resolve_battery_lever(Some(&cfg)).setpoint {
            self.drop_req(env, assist);
            self.publish(env, with(json!({"requested": false, "reason": "battery_not_steerable"})));
            return Ok(self.info.clone());
        }
        let ps = env.ps_target_w().unwrap_or(Value::Null);
        let ps_n = to_number(Some(&ps));
        if !ps.is_null() && ps_n.is_finite() {
            self.drop_req(env, assist);
            self.publish(
                env,
                with(json!({"requested": false, "reason": null, "coveredBy": "peak-shaving", "peakShavingTargetW": num(ps_n)})),
            );
            return Ok(self.info.clone());
        }
        let st = if assist.is_some_and(|a| a.status) { env.assist_status(EOS_THRESHOLD_SOURCE)? } else { Value::Null };
        // `Number.isFinite(st?.gridTargetW)` – ohne Umwandlung: nur echte Zahlen
        let grid_target = prop(Some(&st), "gridTargetW").and_then(Value::as_f64).filter(|x| x.is_finite());
        if let Some(g) = grid_target.filter(|g| *g <= threshold) {
            self.drop_req(env, assist);
            self.publish(env, with(json!({"requested": false, "reason": null, "coveredBy": "grid-connection", "gridTargetW": num(g)})));
            return Ok(self.info.clone());
        }
        let end = to_number(prop(Some(rule), "slotEndTs"));
        let until = (end.is_finite() && end > env.now()).then_some(end).filter(|u| *u != 0.0);
        let mut q = json!({"source": EOS_THRESHOLD_SOURCE, "maxImportW": num(threshold)});
        if let Some(u) = until {
            q["untilMs"] = num(u);
        }
        let res = env.assist_request(&q);
        let res = if truthy(Some(&res)) { res } else { json!({}) };
        self.held = res.get("ok") == Some(&Value::Bool(true));
        let reason =
            if self.held { Value::Null } else { res.get("reason").filter(|r| truthy(Some(r))).cloned().unwrap_or(json!("rejected")) };
        let held = self.held;
        self.publish(env, with(json!({"requested": held, "reason": reason, "untilMs": until.map_or(Value::Null, num)})));
        Ok(self.info.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schwelle_nur_fuer_eos_halten_oder_laden() {
        let r = json!({"source": "forecast_optimizer", "optimizer": "eos", "closedLoopHold": true, "peakShavingThresholdW": 9049.6});
        assert_eq!(eos_threshold_for_rule(Some(&r)), Some(9050.0));
        let mut x = r.clone();
        x["peakShavingThresholdW"] = json!(true);
        assert_eq!(eos_threshold_for_rule(Some(&x)), None, "Wahrheitswert zählt nicht");
        let mut x = r.clone();
        x["closedLoopHold"] = json!(false);
        x["value"] = json!("1500");
        assert_eq!(eos_threshold_for_rule(Some(&x)), Some(9050.0), "Netzladen (Text-Zahl > 0)");
        assert_eq!(eos_threshold_for_rule(None), None);
    }
}

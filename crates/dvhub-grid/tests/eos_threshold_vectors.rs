//! EOS-Schwelle (`dvhub_grid::eos_threshold_assist`) gegen Node `createEosThresholdAssist` @84694cce: 100 Folgen à 6 (plus 5 feste)
//! Steuertakte mit zufälligen Regeln und Umgebungen (`tests/data/eos-threshold.json`, Werkzeug
//! `tools/et-vectors.mjs`, fester Samen). Je Takt: dieselben Aufrufe an die Akku-Hilfe und dasselbe Log in derselben
//! Reihenfolge, dasselbe Ergebnis und derselbe `state.ctrl.eosThreshold` danach.

use dvhub_config::js::normalize_numbers;
use dvhub_grid::eos_threshold_assist::{AssistShape, EosThresholdAssist, EtEnv};
use serde_json::{Value, json};

const DATA: &str = include_str!("data/eos-threshold.json");

struct Env {
    now: f64,
    e: Value,
    calls: Vec<Value>,
}

impl EtEnv for Env {
    fn now(&mut self) -> f64 {
        self.now
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        match self.e.get("manufacturer") {
            Some(m) if !m.is_null() => json!({"manufacturer": m}).into(),
            _ => json!({}).into(),
        }
    }
    fn paused(&mut self) -> bool {
        self.e["pausedEff"] == json!(true)
    }
    fn assist(&mut self) -> Option<AssistShape> {
        match self.e["assist"].as_str() {
            Some("none") => None,
            Some("norequest") => Some(AssistShape { request: false, release: true, status: true }),
            Some("nostatus") => Some(AssistShape { request: true, release: true, status: false }),
            _ => Some(AssistShape { request: true, release: true, status: true }),
        }
    }
    fn assist_request(&mut self, q: &Value) -> Value {
        self.calls.push(json!(["request", q]));
        self.e.get("reply").cloned().unwrap_or(Value::Null)
    }
    fn assist_release(&mut self, source: &str) {
        self.calls.push(json!(["release", source]));
    }
    fn assist_status(&mut self, source: &str) -> Result<Value, String> {
        self.calls.push(json!(["status", source]));
        match self.e.get("status") {
            Some(Value::String(s)) if s == "throw" => Err("status kaputt".into()),
            Some(v) => Ok(v.clone()),
            None => Ok(Value::Null),
        }
    }
    fn ps_target_w(&mut self) -> Result<Value, String> {
        match self.e.get("ps") {
            Some(Value::String(s)) if s == "throw" => Err("ps".into()),
            Some(v) => Ok(v.clone()),
            None => Ok(Value::Null),
        }
    }
    fn log(&mut self, event: &str, data: Value) {
        self.calls.push(json!(["log", event, data, null]));
    }
}

#[test]
fn eos_schwelle_wie_node() {
    let sessions: Vec<Value> = serde_json::from_str(DATA).expect("JSON");
    let (mut n, mut fails) = (0usize, Vec::new());
    for (si, s) in sessions.iter().enumerate() {
        let mut svc = EosThresholdAssist::new();
        for (k, t) in s["ticks"].as_array().expect("Takte").iter().enumerate() {
            n += 1;
            let mut env = Env { now: t["now"].as_f64().expect("now"), e: t["env"].clone(), calls: vec![] };
            let rule = Some(&t["rule"]).filter(|r| !r.is_null());
            let res = svc.tick(&mut env, rule);
            let (mut got, want) = match res {
                Ok(v) => (json!({"result": v, "threw": null, "after": svc.info, "calls": env.calls}), t.clone()),
                Err(e) => (json!({"result": null, "threw": e, "after": svc.info, "calls": env.calls}), t.clone()),
            };
            let mut want = json!({"result": want["result"], "threw": want["threw"], "after": want["after"], "calls": want["calls"]});
            normalize_numbers(&mut got);
            normalize_numbers(&mut want);
            if got != want {
                fails.push(format!("Folge {si} Takt {k}:\n rust {got}\n node {want}"));
            }
        }
    }
    println!("{n} Takte");
    assert!(n >= 600);
    assert!(fails.is_empty(), "{} Abweichungen:\n{}", fails.len(), fails.iter().take(5).cloned().collect::<Vec<_>>().join("\n"));
}

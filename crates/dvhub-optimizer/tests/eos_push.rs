//! Prognose-Push wie Node (`eos-forecast-bridge.js` `pushOnce`, Node 84694cce) gegen Golden-Fälle aus
//! `testdata/gen-push.mjs`: je Fall 1–3 Pushes hintereinander mit Merkern der Brücke. Die Antworten des Mock-EOS
//! spielt der Test in derselben Reihenfolge zurück; verglichen werden jede EOS-Anfrage (Methode, Pfad, Körper),
//! die Rückgabe, das Protokoll und `state.optimizer` danach. Bausteine anderer Crates laufen echt an der Port-Grenze
//! (`dvhub-prices` Bezugspreis + Preisausblick, `dvhub-ev` Abfahrt + Max-SoC + Wertgrundlage); Ladestände und Geräte-Fristen kommen
//! aus der Aufnahme. Voller Satz über `DVHUB_PUSH_GOLDEN`.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use dvhub_optimizer::eos_push::{BridgeMem, PushDeps, PushInput, push_once};
use dvhub_prices::price_outlook::{Outlook, fill_price_slots_from_outlook};
use dvhub_prices::price_store::ProviderStore;
use serde_json::{Value, json};

fn diff(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    if out.len() > 20 {
        return;
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            if x != y {
                out.push(format!("{path}: rust {x:?} node {y:?}"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(&format!("{path}/{k}"), p, q, out),
                    (p, q) => out.push(format!("{path}/{k}: rust {:?} node {:?}", p.map(|v| v.to_string()), q)),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{path}: Länge rust {} node {}", x.len(), y.len()));
                return;
            }
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                diff(&format!("{path}[{i}]"), p, q, out);
            }
        }
        _ => {
            if a != b {
                out.push(format!("{path}: rust {a} node {b}"));
            }
        }
    }
}

struct Deps<'a> {
    rec: &'a Value,
    store: ProviderStore,
}

impl PushDeps for Deps<'_> {
    fn import_price_ct(&self, ts: &Value, ct: &Value, pricing: &Value, tz: &str) -> Option<f64> {
        let row = json!({"ts": ts, "ct_kwh": ct});
        dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(&self.store, Some(&row), pricing, tz)
    }
    fn fill_price_slots(&self, real: &[Value], outlook: &Value, until_ms: f64, now_ms: f64) -> Value {
        let o = Outlook::from_json(outlook);
        fill_price_slots_from_outlook(real, o.as_ref(), until_ms, now_ms).to_json()
    }
    fn applicable_value_ct(&self, _cfg: &Value) -> Option<f64> {
        self.rec["applicableValueCtKwh"].as_f64()
    }
    fn annual_market_value_ct(&self, _year: i32) -> Option<f64> {
        self.rec["annualMarketValueCtKwh"].as_f64()
    }
    fn configured_max_soc_pct(&self, opt: &Value) -> Option<f64> {
        dvhub_ev::ev_targets::configured_max_soc_pct(opt)
    }
    fn ev_value_inputs(
        &self,
        price_slots: &Value,
        import_ct_of: &dyn Fn(&Value) -> f64,
        feed_in_ct_of: &dyn Fn(&Value) -> f64,
        pv: &Value,
        load: &Value,
        now_ms: f64,
    ) -> Value {
        dvhub_ev::ev_targets::build_ev_value_inputs(price_slots, import_ct_of, feed_in_ct_of, pv, load, now_ms)
    }
    fn ev_departure(&self, cfg: &Value, now_ms: f64) -> Value {
        dvhub_ev::ev_departure::resolve_ev_departure(cfg, now_ms)
    }
    fn appliance_deadlines(&self, _cfg: &Value, _cycles: &Value, _now_ms: f64) -> Vec<(String, f64)> {
        self.rec["applianceDeadlines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| (d[0].as_str().unwrap().to_string(), d[1].as_f64().unwrap()))
            .collect()
    }
    fn planning_soc_pct(&self) -> Value {
        self.rec["planningSocPct"].clone()
    }
    fn ev_soc_for_eos(&self, _now_ms: f64) -> Option<Value> {
        Some(self.rec["evSoc"].clone()).filter(|v| !v.is_null())
    }
}

fn play(case: &Value) -> Vec<String> {
    let cfg = &case["cfg"];
    let mut state = case["stateBefore"].clone();
    let pushes = case["pushes"].as_array().unwrap();
    let mut mem = BridgeMem::new(pushes[0]["now"].as_f64().unwrap());
    let mut out = Vec::new();
    for (i, p) in pushes.iter().enumerate() {
        let name = format!("fall{}/push{i}", case["case"]);
        let input = &p["input"];
        let fc = &input["forecast"];
        let inp = PushInput {
            now_ms: p["now"].as_f64().unwrap(),
            forecast_service: input["forecastMissing"] != json!(true),
            forecast: match fc.get("$throw") {
                Some(e) => Err(e.as_str().unwrap().to_string()),
                None => Ok(fc.clone()),
            },
            stored_rows: Some(match input["storedErr"].as_str() {
                Some(e) => Err(e.to_string()),
                None => Ok(input["storedRows"].as_array().cloned().unwrap_or_default()),
            }),
            outlook_current: Some(input["outlook"].clone()).filter(|v| !v.is_null()),
        };
        let deps = Deps { rec: &input["deps"], store: ProviderStore::default() };
        let want = p["requests"].as_array().unwrap();
        let mut got: Vec<Value> = Vec::new();
        let mut eos = |method: &str, path: &str, body: Option<Value>| -> (u16, String) {
            let n = got.len();
            got.push(json!({"method": method, "url": path, "body": body}));
            match want.get(n) {
                Some(w) => (w["status"].as_u64().unwrap() as u16, w["text"].as_str().unwrap().to_string()),
                None => (599, String::new()),
            }
        };
        let mut logs = Vec::new();
        let res = push_once(&mut mem, cfg, &mut state, &inp, &deps, &mut eos, &mut logs);
        let want_req: Vec<Value> = want.iter().map(|w| json!({"method": w["method"], "url": w["url"], "body": w["body"]})).collect();
        diff(&format!("{name}/requests"), &json!(got), &json!(want_req), &mut out);
        diff(&format!("{name}/result"), &res, &p["result"], &mut out);
        let logs: Vec<Value> = logs.into_iter().map(|(t, d)| json!([t, d])).collect();
        diff(&format!("{name}/logs"), &json!(logs), &p["logs"], &mut out);
        diff(&format!("{name}/optimizer"), &state["optimizer"], &p["optimizer"], &mut out);
    }
    out
}

fn run_file(path: &std::path::Path) -> usize {
    let text = std::fs::read_to_string(path).unwrap();
    let mut bad = Vec::new();
    let mut bad_idx = Vec::new();
    let mut n = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let case: Value = serde_json::from_str(line).unwrap();
        n += 1;
        let d = play(&case);
        if !d.is_empty() {
            bad.push(d.join("\n"));
            bad_idx.push((n - 1).to_string());
        }
    }
    // Ausdünnen des Repo-Satzes: welche Fälle eine Hand-Mutation erkennen (Zeilennummern ab 0).
    if let Ok(out) = std::env::var("DVHUB_PUSH_FAILS") {
        std::fs::write(out, bad_idx.join("\n")).unwrap();
    }
    assert!(
        bad.is_empty(),
        "{} von {n} Fällen weichen ab:\n{}",
        bad.len(),
        bad.iter().take(3).cloned().collect::<Vec<_>>().join("\n---\n")
    );
    n
}

#[test]
fn prognose_push_wie_node() {
    let n = run_file(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/vectors/eos-push.jsonl"));
    assert!(n >= 19, "{n} Fälle");
}

#[test]
fn prognose_push_wie_node_voller_satz() {
    let Ok(p) = std::env::var("DVHUB_PUSH_GOLDEN") else {
        eprintln!("DVHUB_PUSH_GOLDEN nicht gesetzt – voller Satz übersprungen");
        return;
    };
    eprintln!("{} Fälle gleich", run_file(std::path::Path::new(&p)));
}

//! Inspektor (PV-Dienste, Last) gegen die Node-Vektoren; EOS/Optimierer gehören `dvhub-optimizer`.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::inspector as ins;
use dvhub_vectors::Outcome;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use support::*;

fn err_msg(e: &Value) -> String {
    e.pointer("/$error/message").and_then(Value::as_str).unwrap_or("").to_string()
}
fn q(from: &Value, to: &Value) -> Vec<Value> {
    let mut m = serde_json::Map::new();
    if !from.is_null() {
        m.insert("start".into(), from.clone());
    }
    if !to.is_null() {
        m.insert("end".into(), to.clone());
    }
    vec![Value::Object(m)]
}

struct FeedStore(Arc<Feed>, Value);
#[async_trait::async_trait]
impl ins::InspectorStore for FeedStore {
    async fn get_latest_pv_forecast(&self, from: &Value, to: &Value) -> Option<Result<Vec<Value>, String>> {
        self.1.get("getLatestPvForecast")?;
        Some(match self.0.next_cb("store.getLatestPvForecast", &q(from, to))? {
            Ok(Value::Array(a)) => Ok(a),
            Ok(_) => Ok(Vec::new()),
            Err(e) => Err(err_msg(&e)),
        })
    }
    async fn get_latest_load_forecast(&self, from: &Value, to: &Value) -> Option<Result<Vec<Value>, String>> {
        self.1.get("getLatestLoadForecast")?;
        Some(match self.0.next_cb("store.getLatestLoadForecast", &q(from, to))? {
            Ok(Value::Array(a)) => Ok(a),
            Ok(_) => Ok(Vec::new()),
            Err(e) => Err(err_msg(&e)),
        })
    }
}
struct FeedActuals(Arc<Feed>);
#[async_trait::async_trait]
impl ins::LoadActuals for FeedActuals {
    async fn list_load_actual_slots(&self, from: &Value, to: &Value) -> Result<Vec<Value>, String> {
        match self.0.next_cb("telemetryStore.listLoadActualSlots", &q(from, to)) {
            Some(Ok(Value::Array(a))) => Ok(a),
            Some(Err(e)) => Err(err_msg(&e)),
            _ => Ok(Vec::new()),
        }
    }
}

#[tokio::test]
async fn pv_und_last_wie_node() {
    let mut n = 0;
    for v in load("services/forecast/inspector.js", "createInspector").iter().filter(|v| v.replayable()) {
        let evs = v.events.as_ref().unwrap();
        if !evs.iter().all(|e| e.method == "getPvProviders" || e.method == "getLoad") || evs.is_empty() {
            continue;
        }
        let mut all = v.ext.clone();
        all.extend(evs.iter().flat_map(|e| e.ext.clone()));
        let feed = Feed::of(&all);
        let ctx = arg(v, 0).unwrap();
        let deps = arg(v, 1).unwrap();
        let store = deps
            .get("store")
            .filter(|s| s.is_object())
            .map(|s| Arc::new(FeedStore(Arc::clone(&feed), s.clone())) as Arc<dyn ins::InspectorStore>);
        let act = deps
            .get("telemetryStore")
            .filter(|s| s.get("listLoadActualSlots").is_some())
            .map(|_| Arc::new(FeedActuals(Arc::clone(&feed))) as Arc<dyn ins::LoadActuals>);
        let state = ctx.pointer("/state/forecast").cloned().map(|s| Arc::new(Mutex::new(s)));
        let i = ins::Inspector::new(feed_env(&feed), state, store, act, None);
        for e in evs {
            let a = e.args.first().cloned().unwrap_or(json!({}));
            let (f, t) = (a.get("from"), a.get("to"));
            let got = if e.method == "getLoad" { i.get_load(f, t).await } else { i.get_pv_providers(f, t).await };
            if let Outcome::Returns(w) = &e.outcome {
                let w = settle(w).unwrap();
                assert!(dvhub_vectors::same(&strip_undefined(&w), &got), "{} {}: soll {w}\nist {got}", v.src, e.method);
            }
            n += 1;
        }
        assert!(feed.mismatches.lock().unwrap().is_empty(), "{}: {:#?}", v.src, feed.mismatches.lock().unwrap());
        assert!(
            feed.callbacks.lock().unwrap().is_empty(),
            "{}: übrig {:?}",
            v.src,
            feed.callbacks.lock().unwrap().iter().map(|x| &x.0).collect::<Vec<_>>()
        );
    }
    assert!(n >= 10, "{n}");
}

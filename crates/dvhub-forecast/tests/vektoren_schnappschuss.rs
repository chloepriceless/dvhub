//! Prognose-Schnappschüsse gegen die Node-Sitzungen.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::forecast_snapshots as fs;
use dvhub_forecast::sql::Rows;
use dvhub_vectors::Outcome;
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;

struct FeedStore(Arc<Feed>, Value);
#[async_trait::async_trait]
impl fs::SnapshotStore for FeedStore {
    fn is_ready(&self) -> Option<bool> {
        self.1.get("isReady")?;
        Some(matches!(self.0.next_cb("store.isReady", &[]), Some(Ok(Value::Bool(true)))))
    }
    async fn query(&self, sql: &str, params: &[Value]) -> Result<Rows, String> {
        match self.0.next_cb("store.query", &[json!(sql), Value::Array(params.to_vec())]) {
            Some(Ok(v)) => Ok(Rows {
                rows: v
                    .get("rows")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|x| x.as_object().cloned()).collect())
                    .unwrap_or_default(),
                row_count: v.get("rowCount").and_then(Value::as_u64).unwrap_or(0),
            }),
            Some(Err(e)) => Err(e.pointer("/$error/message").and_then(Value::as_str).unwrap_or("").into()),
            None => Err("kein Rückruf".into()),
        }
    }
    async fn insert_snapshot(&self, row: &Value) -> Result<(), String> {
        match self.0.next_cb("store.insertSnapshot", std::slice::from_ref(row)) {
            Some(Err(e)) => Err(e.pointer("/$error/message").and_then(Value::as_str).unwrap_or("").into()),
            _ => Ok(()),
        }
    }
}

#[tokio::test]
async fn sitzungen_wie_node() {
    let mut n = 0;
    for v in load("services/forecast/forecast-snapshots.js", "createForecastSnapshots").iter().filter(|v| v.replayable()) {
        let all: Vec<_> = v.events.as_ref().unwrap().iter().flat_map(|e| e.ext.clone()).collect();
        let feed = Feed::of(&all);
        let store = arg(v, 1).and_then(|a| a.get("store")).cloned().unwrap_or(json!({}));
        let s = fs::ForecastSnapshots::new(feed_env(&feed), Arc::new(FeedStore(Arc::clone(&feed), store)));
        for e in v.events.as_ref().unwrap() {
            let got = match e.method.as_str() {
                "writeSnapshot" => s.write_snapshot(e.args.first().unwrap_or(&json!({}))).await,
                "getLastSnapshotForecastDate" => json!(s.last_snapshot_forecast_date()),
                "close" => {
                    s.close();
                    json!({ "$undefined": true })
                }
                m => panic!("{m}"),
            };
            if let Outcome::Returns(w) = &e.outcome {
                let w = settle(w).unwrap();
                assert!(dvhub_vectors::same(&strip_undefined(&w), &strip_undefined(&got)), "{} {}: soll {w} ist {got}", v.src, e.method);
            }
            n += 1;
        }
        assert!(feed.mismatches.lock().unwrap().is_empty(), "{}: {:#?}", v.src, feed.mismatches.lock().unwrap());
        assert!(feed.callbacks.lock().unwrap().is_empty(), "{}: übrig", v.src);
    }
    assert!(n >= 7, "{n}");
}

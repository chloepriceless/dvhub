//! Genauigkeit: reine Funktionen gegen Golden-Vektoren, Tagesauswertung gegen eine Attrappen-Ablage.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::accuracy_tracker as at;
use serde_json::{Value, json};
use std::collections::HashSet;
use support::*;

const M: &str = "services/forecast/accuracy-tracker.js";

fn nums(v: Option<&Value>) -> Vec<f64> {
    v.and_then(Value::as_array).map(|a| a.iter().map(|x| dvhub_vectors::as_f64(x).unwrap_or(f64::NAN)).collect()).unwrap_or_default()
}

/// `Number.isFinite` ohne Umwandlung: nur echte Zahlen.
fn finite(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(_)) | Some(Value::Object(_)) => v.and_then(dvhub_vectors::as_f64),
        _ => None,
    }
}

fn set(v: Option<&Value>) -> Option<HashSet<String>> {
    v.and_then(|s| s.get("$set")).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
}

#[test]
fn reine_funktionen_wie_node() {
    replay(M, "computeMAE", 4, |v| ok(js_opt(at::compute_mae(&nums(arg(v, 0)), &nums(arg(v, 1))))));
    replay(M, "computeRMSE", 4, |v| ok(js_opt(at::compute_rmse(&nums(arg(v, 0)), &nums(arg(v, 1))))));
    replay(M, "computeNowcastComparison", 5, |v| {
        ok(at::compute_nowcast_comparison(&nums(arg(v, 0)), &nums(arg(v, 1)), &nums(arg(v, 2))).to_json())
    });
    replay(M, "computeConfidenceFromMAE", 9, |v| ok(json!(at::compute_confidence_from_mae(finite(arg(v, 0)), finite(arg(v, 1))))));
    replay(M, "matchForecastToActuals", 2, |v| {
        ok(Value::Array(
            at::match_forecast_to_actuals(arg(v, 0).unwrap().as_array().unwrap(), arg(v, 1).unwrap().as_array().unwrap()).unwrap(),
        ))
    });
    replay(M, "filterNegativePriceSlots", 6, |v| {
        let m = arg(v, 0).and_then(Value::as_array).cloned().unwrap_or_default();
        ok(Value::Array(at::filter_negative_price_slots(&m, set(arg(v, 1)).as_ref()).unwrap()))
    });
}

fn js_opt(x: Option<f64>) -> Value {
    dvhub_forecast::js::jopt(x)
}

fn pair(i: usize, actual: f64, fc: f64) -> Value {
    json!({ "ts_utc": format!("2026-07-01T{:02}:{:02}:00.000Z", 6 + i / 4, (i % 4) * 15), "forecasted": fc, "actual": actual })
}

/// Offline-Lücken: Läufe ab 4 Slots (Ist 0, Prognose > 100) fallen weg, kürzere bleiben (Node-Quelltext, keine
/// Vektoren vorhanden; Grenzen per Hand gegen Node 22 geprüft, siehe Bericht).
#[test]
fn offline_luecken() {
    let mk = |pattern: &[(f64, f64)]| pattern.iter().enumerate().map(|(i, (a, f))| pair(i, *a, *f)).collect::<Vec<_>>();
    let three = mk(&[(500.0, 600.0), (0.0, 700.0), (0.0, 700.0), (0.0, 700.0), (400.0, 500.0)]);
    assert_eq!(at::filter_offline_gaps(&three).len(), 5, "3er-Lauf bleibt");
    let four = mk(&[(500.0, 600.0), (0.0, 700.0), (0.0, 700.0), (0.0, 700.0), (0.0, 700.0), (400.0, 500.0)]);
    let kept = at::filter_offline_gaps(&four);
    assert_eq!(kept.len(), 2, "4er-Lauf fällt weg");
    assert_eq!(kept[1]["actual"], json!(400.0));
    let tail = mk(&[(500.0, 600.0), (0.0, 700.0), (0.0, 700.0), (0.0, 700.0), (0.0, 700.0)]);
    assert_eq!(at::filter_offline_gaps(&tail).len(), 1, "Lauf am Ende");
    let low = mk(&[(0.0, 100.0), (0.0, 100.0), (0.0, 100.0), (0.0, 100.0)]);
    assert_eq!(at::filter_offline_gaps(&low).len(), 4, "Prognose genau 100 W zählt nicht als offline");
    let tail3 = mk(&[(0.0, 700.0), (0.0, 700.0), (0.0, 700.0)]);
    assert_eq!(at::filter_offline_gaps(&tail3).len(), 3);
    assert!(at::filter_offline_gaps(&[]).is_empty());
}

// ── Tagesauswertung gegen eine Attrappen-Ablage ──────────────────────────────────────────────────────────────────

use async_trait::async_trait;
use dvhub_forecast::env::Env;
use dvhub_forecast::forecast_store::ForecastStore;
use dvhub_forecast::sql::{DbResult, Rows, Sql};
use std::sync::{Arc, Mutex};

/// Antwortet je nach SQL-Teiltext; merkt sich alle Aufrufe.
#[derive(Default)]
struct ScriptSql {
    answers: Vec<(&'static str, Option<&'static str>, Vec<Value>)>,
    calls: Mutex<Vec<(String, Vec<Value>)>>,
}

#[async_trait]
impl Sql for ScriptSql {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        self.calls.lock().unwrap().push((squash(sql), params.to_vec()));
        for (needle, p2, rows) in &self.answers {
            if sql.contains(needle) && p2.is_none_or(|p| params.get(1).and_then(Value::as_str) == Some(p)) {
                return Ok(Rows { rows: rows.iter().map(|r| r.as_object().unwrap().clone()).collect(), row_count: rows.len() as u64 });
            }
        }
        Ok(Rows::default())
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Ok(())
    }
}

fn slot(h: u32, q: u32) -> String {
    format!("2026-07-01T{h:02}:{:02}:00.000Z", q * 15)
}

async fn tracker(sql: Arc<ScriptSql>, now: i64) -> (Arc<at::AccuracyTracker>, Arc<Mutex<Vec<(String, Value)>>>) {
    let logs = Arc::new(Mutex::new(Vec::new()));
    let l2 = Arc::clone(&logs);
    let env = Env {
        get_cfg: Arc::new(|| json!({})),
        now: Arc::new(move || now),
        log: Arc::new(move |e, d, _| l2.lock().unwrap().push((e.to_string(), d))),
        mqtt_tunnel: Arc::new(|| -> Arc<dyn dvhub_core::ports::MqttTunnelPort> { Arc::new(dvhub_core::ports::NoMqttTunnel) }),
    };
    let store = Arc::new(ForecastStore::new(env.clone()));
    store.ensure_schema(sql).await.unwrap();
    let mut t = at::AccuracyTracker::new(env, store, Arc::new(|| true), Arc::new(|_, _| {}));
    t.tz = dvhub_forecast::tz::BERLIN.into();
    (Arc::new(t), logs)
}

#[tokio::test]
async fn tagesauswertung_je_anbieter() {
    // Ist: 6 Slots 10:00–11:15 UTC; Slot 10:30 negativer Preis; pvnode 4er-Offline-Lauf? nein – solcast mit Offline-Lauf.
    let actual: Vec<Value> =
        (0..6).map(|i| json!({ "ts_utc": slot(10 + i / 4, i % 4), "value_num": if (1..5).contains(&i) { 0 } else { 1000 } })).collect();
    let pvnode: Vec<Value> = (0..6).map(|i| json!({ "ts_utc": slot(10 + i / 4, i % 4), "power_w": 1100 })).collect();
    let sql = Arc::new(ScriptSql {
        answers: vec![
            ("FROM energy_slots_15m", None, actual),
            ("FROM timeseries_samples", None, vec![json!({ "ts_utc": slot(11, 1) })]),
            ("WHERE target_date = $1 AND layer = $2", Some("pvnode"), pvnode),
        ],
        ..Default::default()
    });
    let (t, logs) = tracker(Arc::clone(&sql), 1_782_950_400_000).await;
    let daily = t.evaluate_and_write("2026-07-01").await.unwrap();
    // Slots 1–4 sind ein 4er-Offline-Lauf (Ist 0, Prognose 1100) → weg; Slot 5 (11:15) hat Negativpreis → weg;
    // bleibt Slot 0: |1100 − 1000| = 100.
    assert_eq!(daily["mae_daily_pvnode"], json!(100));
    assert_eq!(daily["mae_daily_solcast"], Value::Null);
    let calls = sql.calls.lock().unwrap();
    let up = calls.iter().find(|(s, _)| s.contains("'ensemble_daily'")).unwrap();
    assert_eq!(up.1[0], json!("2026-07-01"));
    assert_eq!(up.1[1], json!(100));
    assert!(calls.iter().any(|(s, p)| s.starts_with("UPDATE forecast_accuracy SET mae_7d_pvnode") && p == &vec![json!("2026-07-01")]));
    let ev: Vec<String> = logs.lock().unwrap().iter().map(|(e, _)| e.clone()).collect();
    assert!(ev.contains(&"accuracy_negprice_excluded".to_string()));
    assert_eq!(ev.last().unwrap(), "accuracy_evaluated_per_provider");
}

/// Gestern/02:00 in Ortszeit Berlin wie Node 22 mit `TZ=Europe/Berlin` (Werte per Hand erzeugt, siehe Bericht).
#[tokio::test]
async fn ortszeit_gestern_und_zwei_uhr() {
    let cases: [(i64, &str, &str, &str); 7] = [
        (1_796_749_875_595, "2026-12-06T23:00:00.000Z", "2026-12-07T23:00:00.000Z", "2026-12-09T01:00:00.000Z"),
        (1_774_740_600_000, "2026-03-27T23:00:00.000Z", "2026-03-28T23:00:00.000Z", "2026-03-29T01:00:00.000Z"),
        (1_792_888_200_000, "2026-10-23T22:00:00.000Z", "2026-10-24T22:00:00.000Z", "2026-10-26T01:00:00.000Z"),
        (1_792_891_800_000, "2026-10-23T22:00:00.000Z", "2026-10-24T22:00:00.000Z", "2026-10-26T01:00:00.000Z"),
        (1_792_972_800_000, "2026-10-24T22:00:00.000Z", "2026-10-25T23:00:00.000Z", "2026-10-26T01:00:00.000Z"),
        (1_774_830_600_000, "2026-03-28T23:00:00.000Z", "2026-03-29T22:00:00.000Z", "2026-03-31T00:00:00.000Z"),
        (1_767_225_600_000, "2025-12-30T23:00:00.000Z", "2025-12-31T23:00:00.000Z", "2026-01-01T01:00:00.000Z"),
    ];
    for (now, s, e, n2) in cases {
        let (t, _) = tracker(Arc::new(ScriptSql::default()), now).await;
        let (a, b, d) = t.yesterday_range();
        assert_eq!((a.as_str(), b.as_str(), d.as_str()), (s, e, &s[..10]), "{now}");
        assert_eq!(dvhub_forecast::js::iso(t.next_0200()), n2, "{now}");
    }
}

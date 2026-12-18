//! pvnode: Tarife, Nachholer-Teilung, Kontingent (Golden-Vektoren und Node-Verhalten).
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::pvnode_backfill as bf;
use dvhub_forecast::pvnode_plans as pl;
use serde_json::{Value, json};
use support::*;

#[test]
fn tarife_wie_node() {
    const M: &str = "services/forecast/pvnode-plans.js";
    replay(M, "pvnodePlanFor", 8, |v| ok(pl::pvnode_plan_for_json(arg(v, 0))));
    replay(M, "resolvePvnodePlan", 23, |v| ok(pl::resolve_pvnode_plan(arg(v, 0).unwrap_or(&Value::Null)).to_json()));
}

#[test]
fn nachholer_teilung_wie_node() {
    const M: &str = "services/forecast/pvnode-backfill.js";
    replay(M, "splitDateRange", 3, |v| {
        let a = |i| arg(v, i).cloned().unwrap_or(Value::Null);
        ok(Value::Array(bf::split_date_range(&a(0), &a(1), &a(2)).unwrap().iter().map(bf::Chunk::to_json).collect()))
    });
    replay(M, "expandChunkDays", 2, |v| {
        let c = arg(v, 0).unwrap();
        ok(json!(bf::expand_chunk_days(c["startDate"].as_str().unwrap(), c["endDate"].as_str().unwrap())))
    });
}

/// Fehlertexte und Grenzfälle (Node 22 per Hand: `splitDateRange('2026-4-1', …)` usw.).
#[test]
fn nachholer_teilung_grenzen() {
    assert_eq!(
        bf::split_date_range(&json!("2026-4-1"), &json!("2026-04-02"), &json!(30)).unwrap_err(),
        "splitDateRange: fromInclusive must be YYYY-MM-DD, got 2026-4-1"
    );
    assert_eq!(
        bf::split_date_range(&json!("2026-04-01"), &json!(null), &json!(30)).unwrap_err(),
        "splitDateRange: toInclusive must be YYYY-MM-DD, got null"
    );
    assert_eq!(
        bf::split_date_range(&json!("2026-04-01"), &json!("2026-04-02"), &json!(1.5)).unwrap_err(),
        "splitDateRange: chunkDays must be a positive integer, got 1.5"
    );
    assert!(bf::split_date_range(&json!("2026-05-01"), &json!("2026-04-01"), &json!(7)).unwrap().is_empty());
    // V8 rollt 2026-02-30 auf den 2. März
    let c = bf::split_date_range(&json!("2026-02-27"), &json!("2026-02-30"), &json!(2)).unwrap();
    assert_eq!(
        c.iter().map(bf::Chunk::to_json).collect::<Vec<_>>(),
        vec![json!({"startDate": "2026-02-27", "endDate": "2026-02-28"}), json!({"startDate": "2026-03-01", "endDate": "2026-03-02"}),]
    );
}

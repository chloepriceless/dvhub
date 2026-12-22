//! Abspieltest: Node `small-market-automation.js` @84694cce gegen `dvhub_iface::small_market_automation`.
//! Vektoren: `tools/sma-vectors.mjs` (deterministisch, 1850 Fälle, alle 14 Exporte). Vergleich mit
//! Schlüssel-Reihenfolge.

use dvhub_iface::small_market_automation as sma;
use serde_json::{Value, json};

const DATA: &str = include_str!("data/sma.jsonl");

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().zip(y).all(|((ka, va), (kb, vb))| ka == kb && same(va, vb)),
        _ => a == b,
    }
}

fn num_or(a: &Value, k: &str, d: f64) -> f64 {
    a.get(k).and_then(Value::as_f64).unwrap_or(d)
}

/// `availableKwh = null`-Vorgabe: fehlt oder `null` → None, sonst Zahl.
fn opt(a: &Value, k: &str) -> Option<f64> {
    a.get(k).and_then(Value::as_f64)
}

fn rust(f: &str, args: &[Value]) -> Value {
    let a = &args[0];
    match f {
        "expandChainSlots" => sma::expanded_json(&sma::expand_chain_slots(Some(a))),
        "computeAvailableEnergyKwh" => sma::opt_num(sma::compute_available_energy_kwh(a)),
        "computeEnergyBasedSlotAllocation" => {
            let (f, p, t) =
                sma::compute_energy_based_slot_allocation(a.get("availableKwh"), a.get("maxDischargeW"), num_or(a, "slotDurationH", 0.25));
            json!({"fullSlots": sma::n(f), "partialSlotW": sma::n(p), "totalSlots": sma::n(t)})
        }
        "buildAutomationRuleChain" => {
            let stages = if a.get("stages").is_none() { Some(json!([])) } else { a.get("stages").cloned() };
            sma::chain_raw(&sma::build_automation_rule_chain(a.get("maxDischargeW"), stages.as_ref()))
        }
        "buildChainVariants" => {
            let v = sma::build_chain_variants(
                a.get("maxDischargeW"),
                a.get("stages"),
                opt(a, "availableKwh"),
                num_or(a, "slotDurationH", 0.25),
            );
            Value::Array(v.iter().map(|c| sma::chain_raw(c)).collect())
        }
        "sumForecastSlotsKwh" => {
            let empty = json!([]);
            let slots = if a.get("slots").is_none() { Some(&empty) } else { a.get("slots") };
            sma::sum_forecast_slots_kwh(slots, a.get("fromTs"), a.get("toTs"), num_or(a, "defaultDurationMin", 60.0)).value()
        }
        "computeForecastReserveSocPct" => sma::compute_forecast_reserve_soc_pct(a),
        "computeDynamicAutomationMinSocPct" => sma::n(sma::compute_dynamic_automation_min_soc_pct(
            a.get("automationMinSocPct"),
            a.get("globalMinSocPct"),
            a.get("sunsetTs"),
            a.get("sunriseTs"),
            a.get("nowTs"),
        )),
        "filterFreeAutomationSlots" => {
            let w = a.get("occupiedWindows").and_then(Value::as_array).cloned().unwrap_or_default();
            let empty = json!([]);
            let slots = if a.get("slots").is_none() { Some(&empty) } else { a.get("slots") };
            Value::Array(sma::filter_free_automation_slots(slots, &w))
        }
        "filterSlotsByTimeWindow" => {
            Value::Array(sma::filter_slots_by_time_window(a.get("slots"), a.get("searchWindowStart"), a.get("searchWindowEnd")))
        }
        "computeNextPeriodBounds" => {
            match sma::compute_next_period_bounds(a.get("now"), a.get("searchWindowStart"), a.get("searchWindowEnd")) {
                Some(b) => json!({"startTs": sma::n(b.start_ts), "endTs": sma::n(b.end_ts)}),
                None => Value::Null,
            }
        }
        "splitIntoContiguousSegments" => {
            let s = a.as_array().cloned().unwrap_or_default();
            Value::Array(
                sma::split_into_contiguous_segments(&s, args[1].as_f64().unwrap_or(900_000.0)).into_iter().map(Value::Array).collect(),
            )
        }
        "pickBestAutomationPlan" => {
            let opts = a.get("chainOptions").and_then(Value::as_array).cloned().unwrap_or_default();
            sma::pick_best_automation_plan(a.get("slots"), &opts, 900_000.0).value()
        }
        "pickMultiBlockPlan" => {
            sma::pick_multi_block_plan(a.get("slots"), a.get("stages"), a.get("maxDischargeW"), opt(a, "availableKwh"), 900_000.0, 0.25)
                .value()
        }
        other => panic!("unbekannt {other}"),
    }
}

#[test]
fn sma_wie_node() {
    let mut per: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    let mut fehler = Vec::new();
    for l in DATA.lines() {
        let v: Value = serde_json::from_str(l).expect("Zeile");
        let f = v["fn"].as_str().expect("fn").to_owned();
        let args = v["args"].as_array().cloned().unwrap_or_default();
        let got = rust(&f, &args);
        let e = per.entry(f.clone()).or_default();
        e.0 += 1;
        if same(&got, &v["result"]) {
            e.1 += 1;
        } else if fehler.len() < 8 {
            fehler.push(format!("{f} {}\n  Rust {}\n  Node {}", serde_json::to_string(&args).unwrap_or_default(), got, v["result"]));
        }
    }
    for (f, (t, g)) in &per {
        println!("{f:36} {g}/{t}");
    }
    assert_eq!(per.len(), 14, "alle 14 Exporte");
    assert!(fehler.is_empty(), "{}", fehler.join("\n"));
}

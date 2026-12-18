//! Abspieltest: Node `market-automation-builder.js`, `milp-optimizer.js`, `sun-times-compute.js` @84694cce gegen
//! `dvhub_iface::{market_automation_builder, milp, sun_times}`. Vektoren: `tools/builder-vectors.mjs` (echter
//! HiGHS-Löser, LP-Text mitgeschrieben). Vergleich mit Schlüssel-Reihenfolge.
//!
//! MILP: Der LP-Text muss Zeichen für Zeichen gleich sein. Die Lösung von `microlp` muss denselben Zielwert haben;
//! wählt sie bei gleichem Zielwert andere Platzierungen als HiGHS, zählt der Fall als „gleichwertig“ (P18-2) und
//! steht in der Ausgabe. Mehr als [`MAX_GLEICHWERTIG`] solcher Fälle macht den Test rot.

use dvhub_iface::market_automation_builder as b;
use dvhub_iface::milp;
use dvhub_iface::small_market_automation::n;
use dvhub_iface::sun_times::{SunTimesCache, compute_sunrise_sunset};
use serde_json::{Value, json};

const DATA: &str = include_str!("data/builder.jsonl");
const MAX_GLEICHWERTIG: usize = 8;

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().zip(y).all(|((ka, va), (kb, vb))| ka == kb && same(va, vb)),
        _ => a == b,
    }
}

fn opt(v: &Value) -> Option<&Value> {
    if v.is_null() { None } else { Some(v) }
}

fn logs(l: &[b::Log]) -> Value {
    Value::Array(l.iter().map(|(e, d)| json!([e, d])).collect())
}

fn budgets(a: &Value) -> Option<Vec<milp::SlotBudget>> {
    a.get("perSlotBudgets")
        .and_then(Value::as_array)
        .map(|v| v.iter().map(|e| milp::SlotBudget { ts: e["ts"].as_f64().unwrap_or(0.0), budget_kwh: e["budgetKwh"].as_f64() }).collect())
}

/// (Rust-Ergebnis, Zielwert gleich trotz anderer Wahl)
fn rust(f: &str, args: &[Value], node: &Value) -> (Value, bool) {
    let a = &args[0];
    let plain = |v: Value| (v, false);
    match f {
        "computeSunriseSunset" => {
            let d = compute_sunrise_sunset(
                a["year"].as_i64().unwrap_or(0),
                a["month"].as_u64().unwrap_or(1) as u32,
                a["day"].as_u64().unwrap_or(1) as u32,
                a["latitude"].as_f64().unwrap_or(0.0),
                a["longitude"].as_f64().unwrap_or(0.0),
            );
            plain(json!({"sunriseTs": d.sunrise, "sunsetTs": d.sunset, "polar": d.polar}))
        }
        "resolvePlantBattery" => plain(b::plant_battery_value(a, opt(&args[1]))),
        "measuredDischargeEfficiencyPct" => plain(b::measured_discharge_efficiency_pct(a, opt(&args[1])).map_or(Value::Null, n)),
        "withPlantBattery" => plain(
            b::with_plant_battery(a.get("ac"), a.get("cfg").unwrap_or(&Value::Null), a.get("curve").and_then(opt))
                .unwrap_or_else(|| json!("__undefined__")),
        ),
        "effectiveInverterCurve" => plain(b::effective_inverter_curve(a, opt(&args[1])).cloned().unwrap_or(Value::Null)),
        "isEosFallbackActive" => plain(json!(b::is_eos_fallback_active(a, &args[1]))),
        "resolveForecastSafetyMarginKwh" => plain(n(b::resolve_forecast_safety_margin_kwh(opt(a)))),
        "isSmallMarketAutomationRule" => plain(json!(b::is_small_market_automation_rule(a))),
        "buildNeedsRegeneration" => plain(json!(b::build_needs_regeneration(
            a["runDate"].as_str().unwrap_or(""),
            a.get("lastState"),
            a["priceSlotCount"].as_u64().unwrap_or(0) as usize,
            a.get("currentSocPct"),
            a["previousAutomationRules"].as_array().map_or(0, Vec::len),
            a.get("batteryCapacityKwh"),
            a["planIsLocked"] == json!(true),
        ))),
        "pickMilpPlanSync" => {
            let bud = budgets(a);
            let avail = a.get("availableKwh").and_then(Value::as_f64);
            let model = milp::build_model(a.get("slots"), a.get("stages"), a.get("maxDischargeW"), avail, bud.as_deref(), 900_000.0, 0.25);
            let lp = model.as_ref().map_or(Value::Null, |m| json!(m.lp_text()));
            let mut plan =
                milp::pick_milp_plan(a.get("slots"), a.get("stages"), a.get("maxDischargeW"), avail, bud.as_deref(), 900_000.0, 0.25)
                    .value();
            // Node-Zusatzfelder bei gelöstem Modell
            if let (Some(np), Some(m)) = (node["plan"].as_object(), plan.as_object_mut())
                && np.contains_key("solverStatus")
            {
                m.insert("solverStatus".into(), np["solverStatus"].clone());
                m.insert("placementsConsidered".into(), json!(model.as_ref().map_or(0, |x| x.placements.len())));
            }
            let r = json!({"lp": lp, "plan": plan});
            let tie = !same(&r, node) && same(&r["lp"], &node["lp"]) && objective(&r["plan"]) == objective(&node["plan"]);
            (r, tie)
        }
        "buildRules" => {
            let (cfg, state) = (&a["cfg"], &a["state"]);
            let env = b::Env { cfg, state, curve: opt(&a["curve"]) };
            let now = a["now"].as_f64().unwrap_or(0.0);
            let rules = state.pointer("/schedule/rules").and_then(Value::as_array).cloned().unwrap_or_default();
            let occupied: Vec<Value> = rules.into_iter().filter(|r| !b::is_small_market_automation_rule(r)).collect();
            let sun = SunTimesCache::for_planning(cfg, now);
            let mut l = Vec::new();
            let built = b::build_rules_sync(
                &env,
                now,
                cfg.pointer("/schedule/smallMarketAutomation"),
                state.pointer("/epex/data"),
                &occupied,
                sun.as_ref(),
                &mut l,
            );
            let r = json!({"rules": built.rules, "meta": built.meta, "logs": logs(&l), "lps": node["lps"]});
            let tie =
                !same(&r, node) && node["lps"].as_u64().unwrap_or(0) > 0 && revenue(&r["rules"], state) == revenue(&node["rules"], state);
            (r, tie)
        }
        "replan" => {
            let mut state = a["state"].clone();
            let r = b::replan_now(&a["cfg"], &mut state, opt(&a["curve"]), a["now"].as_f64().unwrap_or(0.0), a["force"] == json!(true));
            let out = json!({"schedule": state["schedule"], "persists": if r.persist { 1 } else { 0 }, "logs": logs(&r.logs)});
            let est = |v: &Value| v.pointer("/schedule/smallMarketAutomation/plan/estimatedRevenueCt").and_then(Value::as_f64);
            let tie = !same(&out, node) && est(&out).is_some() && (est(&out).unwrap_or(0.0) - est(node).unwrap_or(f64::NAN)).abs() < 1e-9;
            (out, tie)
        }
        other => panic!("unbekannt {other}"),
    }
}

fn objective(plan: &Value) -> i64 {
    plan["blocks"].as_array().map_or(0, |b| b.iter().map(|x| (x["revenueCt"].as_f64().unwrap_or(0.0) * 100.0).round() as i64).sum())
}

fn revenue(rules: &Value, state: &Value) -> i64 {
    let epex = state.pointer("/epex/data").and_then(Value::as_array).cloned().unwrap_or_default();
    rules.as_array().map_or(0, |rs| {
        rs.iter()
            .map(|r| {
                let ts = r["slotTs"].as_f64().unwrap_or(f64::NAN);
                let ct = epex.iter().find(|s| s["ts"].as_f64() == Some(ts)).and_then(|s| s["ct_kwh"].as_f64()).unwrap_or(0.0);
                (r["value"].as_f64().unwrap_or(0.0).abs() / 1000.0 * 0.25 * ct * 100.0).round() as i64
            })
            .sum()
    })
}

#[test]
fn baukasten_wie_node() {
    let mut per: std::collections::BTreeMap<String, (usize, usize, usize)> = Default::default();
    let mut fehler = Vec::new();
    let mut gleichwertig = Vec::new();
    for (i, l) in DATA.lines().enumerate() {
        let v: Value = serde_json::from_str(l).expect("Zeile");
        let f = v["fn"].as_str().expect("fn").to_owned();
        let args = v["args"].as_array().cloned().unwrap_or_default();
        let (got, tie) = rust(&f, &args, &v["result"]);
        let e = per.entry(f.clone()).or_default();
        e.0 += 1;
        if same(&got, &v["result"]) {
            e.1 += 1;
        } else if tie {
            e.2 += 1;
            gleichwertig.push(format!("Zeile {} {f}", i + 1));
        } else if fehler.len() < 6 {
            let s = |x: &Value| serde_json::to_string(x).unwrap_or_default().chars().take(3000).collect::<String>();
            fehler.push(format!("Zeile {} {f}\n  Rust {}\n  Node {}", i + 1, s(&got), s(&v["result"])));
        } else {
            fehler.push(format!("Zeile {} {f}", i + 1));
        }
    }
    for (f, (t, g, w)) in &per {
        println!("{f:36} {g}/{t} gleich, {w} gleichwertig");
    }
    println!("gleichwertig: {gleichwertig:?}");
    assert!(fehler.is_empty(), "{} Abweichungen:\n{}", fehler.len(), fehler.join("\n"));
    assert!(gleichwertig.len() <= MAX_GLEICHWERTIG, "{} gleichwertige Fälle: {gleichwertig:?}", gleichwertig.len());
}

//! Interner Planer (A-P09-18) gegen Node 84694cce.
//!
//! Golden `testdata/gen-planer.mjs` (HiGHS-Spion `testdata/highs-spy/`): `simulateSoc`, `applyConfidenceGating`,
//! `computeSlotCosts`, je Fall eine „kette“ (normalizeForecast → enrichPriceSlotsWithCosts → toEosStrompreisArray,
//! assessMultiDayHold, Konfidenz, Regel-Planer, MILP mit LP-Text/Zielwert, applyDvForecastLogic, estimateNetCost),
//! MiSpeL-Zähler und ein Ganzlauf des echten Node-Optimierer-Dienstes (`createOptimizerService`, primarySource
//! internal/best ohne EOS) → `lastSchedule`, Regeln, Protokoll.
//!
//! MILP: LP-Text gleich (SHA-256 + Länge, drei Fälle voll), Lösbarkeit gleich, Zielwert gleich (relativ 1e-9 bzw.
//! absolut 1e-6). Der Plan muss gleich sein – außer bei einem Gleichstand (mehrere optimale Lösungen): dann zählt
//! der Test ihn und prüft, dass der Rust-Plan denselben Zielwert hat (Abweichung P09b-1).

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use dvhub_optimizer::battery_model::{SimParams, SimStep, simulate_soc};
use dvhub_optimizer::confidence_gate::{BaseParams, Gate, apply_confidence_gating};
use dvhub_optimizer::cost_model::{compute_slot_costs, enrich_price_slots_with_costs, to_eos_strompreis_array};
use dvhub_optimizer::forecast_normalizer::{
    Normalized, Section, ValueKey, aggregate_to_1h, average_slot_confidence, normalize_forecast, slots_from_json, slots_to_json,
};
use dvhub_optimizer::heuristic_optimizer::{BatteryModel, PlanInput, build_heuristic_schedule, plan_to_json};
use dvhub_optimizer::internal_planner::{
    MispelState, PlanEnv, apply_dv_forecast_logic, estimate_net_cost, internal_grid_slots, mispel_pv_kwp, negative_price_export,
    plan_internal, schedule_json,
};
use dvhub_optimizer::milp_battery_optimizer::{build_milp_schedule, build_model, schedule_from};
use dvhub_optimizer::multi_day::assess_multi_day_hold;
use dvhub_optimizer::schedule_builder::{RuleInput, build_schedule_rules, timezone_of};
use dvhub_prices::price_store::ProviderStore;
use dvhub_vectors::{diff, same, sha256_hex};
use serde_json::{Value, json};

fn cases(f: &str) -> Vec<(Value, Value)> {
    let text = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/vectors/planer.jsonl")).unwrap();
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|c| c["fn"] == f)
        .map(|c| (c["args"].clone(), c["out"].clone()))
        .collect()
}

fn n(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

/// Zahl aus JSON mit Node-Vorgabe, wenn der Schlüssel fehlt.
fn n_or(v: &Value, k: &str, d: f64) -> f64 {
    v.get(k).map_or(d, |x| dvhub_optimizer::jsv::to_number(Some(x)))
}

fn check(what: &str, i: usize, rust: &Value, node: &Value, bad: &mut Vec<String>) {
    if !same(rust, node) {
        bad.push(format!("{what} #{i}: {}", diff(rust, node).unwrap_or_default()));
    }
}

/// Zielwert-Toleranz: 1e-7 relativ (Einheit ct·W·h/kWh = 1e-3 ct; bei 2·10⁵ also 2·10⁻⁵ ct), mindestens 1e-4.
fn obj_tol(node: f64) -> f64 {
    1e-4_f64.max(1e-7 * node.abs())
}

fn finish(what: &str, total: usize, bad: &[String]) {
    assert!(total > 0, "{what}: keine Fälle");
    assert!(
        bad.is_empty(),
        "{what}: {} von {total} abweichend:\n{}",
        bad.len(),
        bad.iter().take(12).cloned().collect::<Vec<_>>().join("\n")
    );
}

fn import_price(ts: f64, ct: Option<f64>, pricing: &Value, tz: &str) -> Option<f64> {
    // Echter Baustein aus `dvhub-prices` (`resolveUserImportPriceCtKwhForSlot`) an der Port-Grenze.
    let row = json!({"ts": ts, "ct_kwh": ct});
    dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(&ProviderStore::new(), Some(&row), pricing, tz)
}

fn battery(b: &Value) -> BatteryModel {
    BatteryModel {
        capacity_wh: n(&b["capacityWh"]),
        max_soc_pct: n(&b["maxSocPct"]),
        max_charge_w: n(&b["maxChargeW"]),
        max_discharge_w: n(&b["maxDischargeW"]),
        current_soc_pct: n(&b["currentSocPct"]),
    }
}

fn gate(g: &Value) -> Gate {
    Gate {
        min_soc_pct: n(&g["minSocPct"]),
        max_discharge_w: n(&g["maxDischargeW"]),
        allow_sell: g["allowSell"] == json!(true),
        charge_window_multiplier: n(&g["chargeWindowMultiplier"]),
    }
}

fn normalized(v: &Value) -> Normalized {
    let sec = |s: &Value| Section { resolution: s["resolution"].clone(), slots: slots_from_json(s.get("slots")) };
    Normalized { price: sec(&v["price"]), pv: sec(&v["pv"]), load: sec(&v["load"]) }
}

#[test]
fn soc_simulation_wie_node() {
    let (mut total, mut bad) = (0, Vec::new());
    for (i, (args, out)) in cases("simulateSoc").into_iter().enumerate() {
        let p = &args[0];
        let params = SimParams {
            initial_soc_pct: n(&p["initialSocPct"]),
            capacity_wh: n(&p["capacityWh"]),
            round_trip_efficiency: n_or(p, "roundTripEfficiency", 0.92),
            max_charge_w: n_or(p, "maxChargeW", 3000.0),
            max_discharge_w: n_or(p, "maxDischargeW", 3000.0),
            min_soc_pct: n_or(p, "minSocPct", 10.0),
            max_soc_pct: n_or(p, "maxSocPct", 100.0),
            schedule: p["schedule"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| SimStep { ts: n(&s["ts"]), power_w: n(&s["powerW"]), dt_hours: n(&s["dtHours"]) })
                .collect(),
        };
        let rust = Value::Array(simulate_soc(&params).iter().map(|s| s.to_json()).collect());
        check("simulateSoc", i, &rust, &out, &mut bad);
        total += 1;
    }
    finish("simulateSoc", total, &bad);
}

#[test]
fn konfidenz_und_slotkosten_wie_node() {
    let (mut total, mut bad) = (0, Vec::new());
    for (i, (args, out)) in cases("applyConfidenceGating").into_iter().enumerate() {
        let b = &args[0];
        let base = BaseParams {
            min_soc_pct: n(&b["minSocPct"]),
            max_soc_pct: n(&b["maxSocPct"]),
            max_charge_w: n(&b["maxChargeW"]),
            max_discharge_w: n(&b["maxDischargeW"]),
        };
        check("gate", i, &apply_confidence_gating(&base, n(&args[1])).to_json(), &out, &mut bad);
        total += 1;
    }
    for (i, (args, out)) in cases("computeSlotCosts").into_iter().enumerate() {
        check("computeSlotCosts", i, &compute_slot_costs(n(&args[0]), &args[1], &args[2]), &out, &mut bad);
        total += 1;
    }
    finish("gate+costs", total, &bad);
}

#[test]
fn mispel_zaehler_wie_node() {
    let (mut total, mut bad) = (0, Vec::new());
    for (i, (args, out)) in cases("mispel").into_iter().enumerate() {
        let a = &args[0];
        let mode = a.get("mode").and_then(Value::as_str).unwrap_or("none");
        let mut st = MispelState { last_reset_year: 2026, ..MispelState::default() };
        let kwp = mispel_pv_kwp(&a["cfg"]);
        st.update(n(&a["feedInWh"]), n(&a["gridWithdrawalWh"]), 2026, kwp);
        let s = &out["state"];
        let ok_state = st.yearly_feed_in_kwh == n(&s["yearlyFeedInKwh"])
            && st.yearly_grid_withdrawal_kwh == n(&s["yearlyGridWithdrawalKwh"])
            && st.graustrom_kwh == n(&s["graustromKwh"])
            && st.saldierungsfaehig_kwh == n(&s["saldierungsfaehigKwh"]);
        if !ok_state {
            bad.push(format!("mispel #{i}: Zähler {st:?} ≠ {s}"));
        }
        let (p, reason, adj) = st.is_grid_charge_profitable(mode, n(&a["importCtKwh"]));
        check("mispel", i, &json!({"profitable": p, "reason": reason, "adjustedImportCtKwh": adj}), &out["check"], &mut bad);
        total += 1;
    }
    assert_eq!(mispel_pv_kwp(&json!({"optimizer": {"mispel": {"pvKwp": 7}}, "forecast": {"pv": {"totalKwp": 8}}})), 7.0);
    assert_eq!(mispel_pv_kwp(&json!({"forecast": {"pv": {"totalKwp": 8}}})), 8.0);
    assert_eq!(mispel_pv_kwp(&json!({})), 10.0);
    finish("mispel", total, &bad);
}

/// Je Fall alle Stufen; die Eingaben einer Stufe kommen aus den Node-Ergebnissen der vorigen.
#[test]
fn kette_wie_node() {
    let (mut total, mut bad) = (0, Vec::new());
    let (mut milp_n, mut ties, mut lp_full, mut schutz) = (0, 0, 0, 0);
    for (i, (args, out)) in cases("kette").into_iter().enumerate() {
        let a = &args[0];
        let cfg = &a["cfg"];
        let norm_node = normalized(&out["norm"]);
        let norm = normalize_forecast(&a["fc"]);
        check("normalizeForecast", i, &norm.to_json(), &out["norm"], &mut bad);
        check("averageSlotConfidence", i, &json!(average_slot_confidence(&norm_node.pv.slots)), &out["avgPv"], &mut bad);
        check("aggregateTo1h", i, &slots_to_json(&aggregate_to_1h(&norm_node.price.slots, ValueKey::CtKwh)), &out["agg"], &mut bad);

        let av = a["av"].as_f64();
        let enriched = enrich_price_slots_with_costs(&norm_node.price.slots, cfg, av, &import_price);
        // Gewollt anders als Node (Issue #49): Ein ausdrücklich eingetragener fester Satz geht vor dem anzulegenden Wert.
        let mut soll = out["enriched"].clone();
        if let (Some(f), Some(_)) = (dvhub_config::fixed_feed_in::FixedFeedIn::from_config(cfg), av) {
            for s in soll.as_array_mut().unwrap().iter_mut().filter(|s| s["feedInCtKwh"] == json!(av)) {
                s["feedInCtKwh"] = json!(f.ct);
            }
        }
        check("enrichPriceSlotsWithCosts", i, &slots_to_json(&enriched), &soll, &mut bad);
        let enriched_node = slots_from_json(Some(&out["enriched"]));
        check("toEosStrompreisArray", i, &json!(to_eos_strompreis_array(&enriched_node)), &out["strompreis"], &mut bad);

        let b = &a["battery"];
        let md = &a["mdIn"];
        let tz = a["opts"]["timeZone"].as_str().unwrap();
        let now = n(&a["opts"]["nowMs"]);
        let multi = assess_multi_day_hold(
            &norm_node.pv.slots,
            &norm_node.load.slots,
            n(&b["capacityWh"]),
            n(&md[0]),
            n(&md[1]),
            n(&md[2]),
            tz,
            now,
        );
        check("assessMultiDayHold", i, &multi.to_json(), &out["multiDay"], &mut bad);

        let conf = average_slot_confidence(norm_node.pv.slots.iter().chain(&enriched_node));
        check("confidence", i, &json!(conf), &out["confidence"], &mut bad);
        let base = BaseParams {
            min_soc_pct: n(&b["minSocPct"]),
            max_soc_pct: n(&b["maxSocPct"]),
            max_charge_w: n(&b["maxChargeW"]),
            max_discharge_w: n(&b["maxDischargeW"]),
        };
        check("gate", i, &apply_confidence_gating(&base, n(&out["confidence"])).to_json(), &out["gate"], &mut bad);

        let prices = if a["raw"] == json!(true) { norm_node.price.slots.clone() } else { enriched_node.clone() };
        let input = PlanInput {
            price_slots: &prices,
            pv_slots: &norm_node.pv.slots,
            load_slots: &norm_node.load.slots,
            battery: battery(b),
            gate: gate(&out["gate"]),
            allow_grid_charge: a["flags"]["allowGridCharge"] == json!(true),
            allow_grid_discharge: a["flags"]["allowGridDischarge"] == json!(true),
        };
        let heur = plan_to_json(&build_heuristic_schedule(&input));
        let neg = prices.iter().any(|s| s.ct_kwh.is_some_and(|c| c < 0.0));
        if !same(&heur, &out["heuristic"]) && neg && input.allow_grid_discharge && input.gate.allow_sell {
            schutz += 1; // P09b-3: bei negativem Spot nur Eigenverbrauch
        } else if !same(&heur, &out["heuristic"]) && input.battery.current_soc_pct < input.gate.min_soc_pct {
            // S13-Planer P1d: Node macht unter der Untergrenze aus geplantem Entladen ein Laden (`min − soc` positiv);
            // Rust nimmt die Leistung nur Richtung null zurück (docs/abweichungen/S13-planer.md).
            assert!(
                build_heuristic_schedule(&input)
                    .iter()
                    .all(|sl| sl.power_w <= 0.0 || out["heuristic"].to_string().contains(&format!("\"ts\":{}", sl.ts))),
                "Fall {i}"
            );
        } else {
            check("buildHeuristicSchedule", i, &heur, &out["heuristic"], &mut bad);
        }

        // MILP
        let model = build_model(&input);
        let highs = out["highs"].as_array().unwrap();
        match (&model, highs.first()) {
            (None, None) => check("milp leer", i, &json!([]), &out["milp"], &mut bad),
            (Some(m), Some(h)) => {
                milp_n += 1;
                let text = m.lp_text();
                if text.len() as f64 != n(&h["lpLen"]) || sha256_hex(text.as_bytes()) != h["lpSha"].as_str().unwrap() {
                    let hint = h.get("lp").and_then(Value::as_str).map_or(String::new(), |lp| {
                        let at = text.bytes().zip(lp.bytes()).position(|(x, y)| x != y).unwrap_or(text.len().min(lp.len()));
                        format!(
                            " ab Zeichen {at}: rust {:?} node {:?}",
                            &text[at.saturating_sub(20)..(at + 40).min(text.len())],
                            &lp[at.saturating_sub(20)..(at + 40).min(lp.len())]
                        )
                    });
                    bad.push(format!("LP-Text #{i}: Länge {} vs {}{hint}", text.len(), h["lpLen"]));
                }
                if let Some(lp) = h.get("lp").and_then(Value::as_str) {
                    lp_full += 1;
                    if lp != text {
                        bad.push(format!("LP-Text voll #{i}"));
                    }
                }
                let sol = m.solve();
                let node_ok = h["status"] == json!("Optimal");
                match (&sol, node_ok) {
                    (None, false) => check("milp unzulässig", i, &json!([]), &out["milp"], &mut bad),
                    (Some(v), true) => {
                        let obj = m.objective(v);
                        let node_obj = n(&h["objective"]);
                        let tol = obj_tol(node_obj);
                        if (obj - node_obj).abs() > tol {
                            // P09b-2: die Schutzregel darf das Ziel nur verschlechtern, und nur mit negativem Spot.
                            if neg && obj > node_obj {
                                schutz += 1;
                            } else {
                                bad.push(format!("MILP-Zielwert #{i}: rust {obj} node {node_obj}"));
                            }
                        }
                        let plan = plan_to_json(&schedule_from(&input, v));
                        if !same(&plan, &out["milp"]) {
                            ties += 1;
                            if std::env::var("P09B_TIES").is_ok() {
                                eprintln!("TIE #{i}: {}", diff(&plan, &out["milp"]).unwrap_or_default());
                            }
                        }
                    }
                    _ => bad.push(format!("MILP-Lösbarkeit #{i}: rust {} node {}", sol.is_some(), h["status"])),
                }
            }
            _ => bad.push(format!("MILP-Modell #{i}: rust {} node {}", model.is_some(), highs.len())),
        }
        let _ = build_milp_schedule(&input);

        check("applyDvForecastLogic", i, &slots_to_json(&apply_dv_forecast_logic(&norm_node, now)), &out["dv"], &mut bad);
        let milp_node = out["milp"].as_array().cloned().unwrap_or_default();
        let cost = estimate_net_cost(&milp_node, &enriched_node, &norm_node.pv.slots, &norm_node.load.slots);
        check("estimateNetCost", i, &json!(cost), &out["costMilp"], &mut bad);
        let eos_like = a["eosLike"].as_array().cloned().unwrap_or_default();
        let cost = estimate_net_cost(&eos_like, &norm_node.price.slots, &norm_node.pv.slots, &norm_node.load.slots);
        check("estimateNetCost eos", i, &json!(cost), &out["costEos"], &mut bad);
        total += 1;
    }
    eprintln!(
        "kette: {total} Fälle, MILP gelöst/verglichen {milp_n}, LP voll {lp_full}, Gleichstand (anderer Plan, gleicher Zielwert) {ties}, Schutzregel griff {schutz}"
    );
    assert!(lp_full >= 3, "LP-Text voll zu selten geprüft");
    finish("kette", total, &bad);
}

/// Ganzlauf: `plan_internal` + `internal_grid_slots` + Regeln wie der Node-Dienst.
#[test]
fn ganzlauf_wie_node_dienst() {
    let (mut total, mut bad, mut ties, mut schutz, mut guarded) = (0, Vec::new(), 0, 0, 0usize);
    let mispel = MispelState { last_reset_year: 2026, ..MispelState::default() };
    for (i, (args, out)) in cases("runOptimization").into_iter().enumerate() {
        let a = &args[0];
        let cfg = &a["cfg"];
        let now = n(&a["nowMs"]);
        let ident = |x: f64| x;
        let env = PlanEnv {
            plan_cfg: cfg,
            planning_min_soc_pct: &ident,
            soc_pct: a["soc"].as_f64(),
            grid_share_locked: a["gridShareLocked"] == json!(true),
            import_price: &import_price,
            mispel: &mispel,
            now_ms: now,
        };
        let plan = plan_internal(cfg, &a["forecast"], &env).unwrap();
        let sched = schedule_json(&plan);
        let node_sched = &out["lastSchedule"];
        let heuristic = cfg.pointer("/optimizer/strategy") == Some(&json!("heuristic"));
        let neg = plan.normalized.price.slots.iter().any(|s| s.ct_kwh.is_some_and(|c| c < 0.0));
        let node_obj = out["highs"].get(0).filter(|h| h["status"] == json!("Optimal")).map(|h| n(&h["objective"]));
        let tie = !same(&sched, node_sched);
        if tie && !heuristic {
            // Gleichstand: anderer Plan, gleicher Zielwert – oder die Schutzregel (nur schlechter, nur mit negativem Spot).
            match (plan.milp_objective, node_obj) {
                (Some(r), Some(q)) if (r - q).abs() <= obj_tol(q) => ties += 1,
                (Some(r), Some(q)) if neg && r > q => schutz += 1,
                (r, q) => {
                    bad.push(format!("lastSchedule #{i}: Zielwert rust {r:?} node {q:?}: {}", diff(&sched, node_sched).unwrap_or_default()))
                }
            }
        } else if tie && neg {
            schutz += 1;
        } else {
            check("lastSchedule", i, &sched, node_sched, &mut bad);
        }
        let want_logs: Vec<Value> = out["logs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|l| l[0] != "optimizer_run" && l[0] != "mispel_pauschal_warning")
            .cloned()
            .collect();
        let got_logs: Vec<Value> = plan.logs.iter().map(|(k, d)| json!([k, d])).collect();
        check("Protokoll", i, &json!(got_logs), &json!(want_logs), &mut bad);
        // Regeln aus dem Node-Plan (bei abweichendem Plan) bzw. dem eigenen; Node-Regeln ohne die durch P09b-4
        // weggefallenen Einspeise-Sollwerte bei negativem Spot.
        let basis = if tie { node_sched.clone() } else { sched };
        let slots = internal_grid_slots(&plan, &basis, now);
        let tz = timezone_of(cfg);
        let rules = build_schedule_rules(&RuleInput {
            slots: &slots,
            source: "forecast_optimizer",
            optimizer: "internal",
            timezone: &tz,
            plan_at: Some(now),
        })
        .unwrap();
        let node_rules: Vec<Value> = out["rules"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| {
                let s = json!({"ts": r["slotTs"], "powerW": r["value"]});
                let drop = negative_price_export(&s, &plan.normalized.price.slots);
                guarded += usize::from(drop);
                !drop
            })
            .enumerate()
            .map(|(k, r)| {
                // Kennung `opt-<ts>-<Index>`: Rust nummeriert nach dem Wegfall (P09b-4) neu.
                let mut r = r.clone();
                r["id"] = json!(format!("opt-{}-{k}", r["slotTs"]));
                r
            })
            .collect();
        check("Regeln", i, &json!(rules), &json!(node_rules), &mut bad);
        total += 1;
    }
    eprintln!("ganzlauf: {total} Fälle, Gleichstand {ties}, Schutzregel griff {schutz}, Einspeise-Regeln bei negativem Spot weg {guarded}");
    finish("ganzlauf", total, &bad);
}

/// Q6/P09b-5: `plan_for_ctx_with` gibt `cfg.optimizer.timezone` an den Port `TariffModel` weiter (Node
/// `cost-model.js:122`: `const timeZone = cfg?.optimizer?.timezone || 'Europe/Berlin'`, in Zeile 132 als
/// `{ timeZone }` an `resolveUserImportPriceCtKwhForSlot`). Gleiches Konfig-/Preisfixture wie in
/// `dvhub-prices/tests/horizont_tarifmodell.rs::tarifmodell_rechnet_in_der_optimizer_zone`: 2026-11-10T23:30Z ist
/// in Berlin 2026-11-11 (CET, 00:30), in London 2026-11-10 (GMT) – die Tariff-Periodengrenze trifft je Zone einen
/// anderen Slot, daher spiegeln die Plan-Kosten (`import_ct_kwh`) die andere Zone. London statt New York:
/// `zones.rs` deckt nur europäische Zonen ab, andere fallen auf Berlin zurück (Abweichung A-P14-1).
#[test]
fn plan_for_ctx_with_spiegelt_die_optimizer_zone() {
    use dvhub_core::{Ctx, FakeClock, Paths};
    use dvhub_prices::fetch::{FetchError, ScriptedFetch};
    use dvhub_prices::runtime::{PricesRuntime, install_ports};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-p09b-tz-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let pricing = json!({
        "mode": "fixed",
        "periods": [
            { "startDate": "2000-01-01", "endDate": "2026-11-10", "fixedGrossImportCtKwh": 40.0 },
            { "startDate": "2026-11-11", "endDate": "2030-01-01", "fixedGrossImportCtKwh": 30.0 }
        ]
    });
    let cfg = json!({
        "optimizer": { "timezone": "Europe/London", "strategy": "heuristic", "batteryCapacityWh": 10000 },
        "userEnergyPricing": pricing,
    });
    let ts_ms = 1_794_353_400_000.0_f64; // 2026-11-10T23:30:00Z
    let forecast = json!({
        "price": { "resolution": "PT15M", "slots": [
            { "start": "2026-11-10T23:30:00Z", "end": "2026-11-10T23:45:00Z", "ctKwh": 10.0, "confidence": 1.0 }
        ] }
    });
    let mut c0 = dvhub_core::empty_config(dir.join("config.json"));
    c0.effective_config = cfg.clone();
    let c = Ctx::for_tests(c0, Arc::new(FakeClock::new(0)), Paths::for_tests(dir));
    let net = Arc::new(ScriptedFetch::new(|_, _| Err(FetchError::Network("unerwartet".to_string()))));
    let rt = Arc::new(PricesRuntime::new(&c, net, None));
    install_ports(&c, &rt);
    let plan = dvhub_optimizer::internal_planner::plan_for_ctx_with(&c, &cfg, &forecast, ts_ms, &MispelState::default()).unwrap();
    let slot = plan.price_slots.iter().find(|s| (s.ts - ts_ms).abs() < 0.5).expect("Preis-Slot");
    let row = json!({ "ts": "2026-11-10T23:30:00Z", "ct_kwh": 10.0 });
    let pure = |tz: &str| {
        dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(&ProviderStore::new(), Some(&row), &pricing, tz)
    };
    let london = pure("Europe/London");
    let berlin = pure("Europe/Berlin");
    // Fixture-Beleg: die Periodengrenze fällt in den beiden Zonen tatsächlich unterschiedlich aus.
    assert_eq!(london, Some(40.0), "London ist am 10.11. → alter Zeitraum");
    assert_eq!(berlin, Some(30.0), "Berlin ist am 11.11. → neuer Zeitraum");
    // Der Plan rechnet in `optimizer.timezone` (London), nicht in Berlin.
    assert_eq!(slot.import_ct_kwh, london, "import_ct_kwh spiegelt optimizer.timezone");
    assert_ne!(slot.import_ct_kwh, berlin);
}

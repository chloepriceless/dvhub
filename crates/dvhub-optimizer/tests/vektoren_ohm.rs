//! Golden-Vektoren aus Node 84694cce für die OHMRAKEL42-Übersetzung, Plan → Regeln, Horizont-Hinweis,
//! Neuplan-Anlässe und Planende-Wert (`testdata/vectors`, Format `dvhub.vector/1`).
//!
//! Dokumentierte Abweichung (A-P09-1, `docs/abweichungen/P09.md`): Strafe der Netzbezugsgrenze 100 statt 10 €/kWh.
//! Das Node-Soll wird dafür an genau diesen Stellen umgeformt ([`support::replay_mapped`]).

mod support;

use dvhub_optimizer::eos_ohmrakel as ohm;
use dvhub_optimizer::jsv::truthy;
use dvhub_optimizer::{eos_horizon_hint as hint, eos_replan_triggers as trig, schedule_builder as sb, terminal_value as tv};
use serde_json::{Value, json};
use support::{Got, arg, ok, opt, replay, replay_mapped};

const OHM: &str = "services/optimizer/eos-ohmrakel.js";
const SB: &str = "services/optimizer/schedule-builder.js";
const HINT: &str = "services/optimizer/eos-horizon-hint.js";
const TRIG: &str = "services/optimizer/eos-replan-triggers.js";
const TV: &str = "services/optimizer/terminal-value.js";

fn f(v: Option<&Value>) -> f64 {
    dvhub_optimizer::jsv::to_number(v)
}

fn list(v: Option<&Value>) -> Vec<Value> {
    v.and_then(Value::as_array).cloned().unwrap_or_default()
}

/// A-P09-1 im Soll: Aufgabe `import_limit_penalty_eur_per_kwh` 10 → 100.
fn penalty_task(want: &mut Value) {
    if let Some(tasks) = want.get_mut("tasks").and_then(Value::as_array_mut) {
        for t in tasks {
            if t.get("section").and_then(Value::as_str) == Some("devices/grid_connection/import_limit_penalty_eur_per_kwh") {
                assert_eq!(t.get("body"), Some(&json!(ohm::NODE_OHM_IMPORT_LIMIT_PENALTY as i64)), "Node-Wert unerwartet");
                t["body"] = json!(ohm::OHM_IMPORT_LIMIT_PENALTY);
            }
        }
    }
}

/// A-P09-1 im Text von `ohmLimitations`/`ohmNotice`.
fn penalty_text(want: &mut Value) {
    support::replace_text(want, "(10 €/kWh)", "(100 €/kWh)");
}

#[test]
fn abweichung_strafe_ist_hundert() {
    assert_eq!(ohm::OHM_IMPORT_LIMIT_PENALTY, 100.0);
    assert_eq!(ohm::NODE_OHM_IMPORT_LIMIT_PENALTY, 10.0);
}

#[test]
fn build_ohm_device_tasks() {
    let n = replay_mapped(OHM, "buildOhmDeviceTasks", 25, penalty_task, |v| {
        let p = arg(v, 0)?;
        let batteries = list(opt(Some(p), "batteries"));
        let inverters = list(opt(Some(p), "inverters"));
        let vehicles = opt(Some(p), "vehicles").and_then(Value::as_array).cloned();
        let export = opt(Some(p), "exportLimitW").map_or(0.0, |x| f(Some(x)));
        ok(ohm::build_ohm_device_tasks(&ohm::OhmDeviceInput {
            batteries: &batteries,
            inverters: &inverters,
            vehicles: vehicles.as_deref(),
            direct_marketing: opt(Some(p), "directMarketing"),
            export_limit_w: export,
            reserve: None,
        }))
    });
    assert!(n >= 25);
}

#[test]
fn build_ohm_optimization_tasks() {
    replay(OHM, "buildOhmOptimizationTasks", 1, |v| {
        let p = arg(v, 0);
        let none = Value::Null;
        ok(Value::Array(ohm::build_ohm_optimization_tasks(opt(p, "intervalSec").unwrap_or(&none), opt(p, "tailHours").unwrap_or(&none))))
    });
}

#[test]
fn curve_value_at() {
    replay(OHM, "curveValueAt", 3, |v| ok(dvhub_config::js::num(ohm::curve_value_at(arg(v, 0)?, f(arg(v, 1))))));
}

#[test]
fn eos_horizon_path() {
    replay(OHM, "eosHorizonPath", 5, |v| ok(json!(ohm::eos_horizon_path(arg(v, 0), &dvhub_optimizer::jsv::to_js_string(arg(v, 1))))));
}

#[test]
fn is_ohm_state_und_aehnlich() {
    replay(OHM, "isOhmState", 100, |v| ok(json!(ohm::is_ohm_state(arg(v, 0)))));
    replay(OHM, "isOhmLikeState", 10, |v| ok(json!(ohm::is_ohm_like_state(arg(v, 0)))));
    replay(OHM, "needsOhmApproval", 100, |v| ok(json!(ohm::needs_ohm_approval(arg(v, 0), arg(v, 1)))));
}

#[test]
fn limit_ohm_slot() {
    replay(OHM, "limitOhmSlot", 50, |v| {
        let p = arg(v, 0);
        let ev_v = opt(p, "ev").filter(|e| !e.is_null());
        let exec = |r: f64| -> f64 {
            let want =
                support::callback_for(v, "0.ev.execW", &[json!(r)]).unwrap_or_else(|| panic!("{}: execW({r}) nicht aufgezeichnet", v.src));
            f(Some(want))
        };
        let has_exec = ev_v.is_some_and(|e| e.get("execW").is_some());
        let ev = ev_v.map(|e| ohm::SlotEv {
            max_w: e.get("maxW"),
            exec_w: if has_exec { Some(&exec as &dyn Fn(f64) -> f64) } else { None },
            rates: e.get("rates"),
        });
        let ev_factor = opt(p, "evFactor").filter(|x| !x.is_null()).map(|x| f(Some(x)));
        let r = ohm::limit_ohm_slot(
            f(opt(p, "importWh")),
            f(opt(p, "gridChargeWh")),
            ev_factor,
            ev.as_ref(),
            f(opt(p, "hours")),
            f(opt(p, "limitW")),
        );
        ok(r.unwrap_or(Value::Null))
    });
}

#[test]
fn ohm_home_appliances_und_fahrzeug() {
    replay(OHM, "ohmHomeAppliances", 1, |v| ok(ohm::ohm_home_appliances(arg(v, 0)?)));
    replay(OHM, "ohmVehicleBody", 3, |v| ok(ohm::ohm_vehicle_body(arg(v, 0)?)));
    replay(OHM, "ohmProfileTasks", 20, |v| ok(Value::Array(ohm::ohm_profile_tasks(&list(arg(v, 0))))));
}

#[test]
fn ohm_import_limit_w() {
    replay(OHM, "ohmImportLimitW", 150, |v| {
        let ctx = arg(v, 0);
        let now = arg(v, 3).map_or_else(|| support::clock_value(v, "Date.now").expect("Uhr"), |x| f(Some(x)));
        let mut held = None;
        // `ctx.peakShaving.eosTargetW` als Rückruf aufgezeichnet: dessen Ergebnis bzw. Wurf.
        let peak = v.ext.iter().find_map(|e| match e {
            dvhub_vectors::Ext::Callback { label, outcome, .. } if label == "0.peakShaving.eosTargetW" => Some(match outcome {
                dvhub_vectors::Outcome::Returns(r) => Ok(dvhub_optimizer::jsv::fin(Some(r))),
                _ => Err(()),
            }),
            _ => None,
        });
        let r = ohm::ohm_import_limit_w(opt(ctx, "state"), arg(v, 1), arg(v, 2), now, peak, &mut held);
        ok(r.map_or(Value::Null, dvhub_config::js::num))
    });
}

#[test]
fn ohm_limitations() {
    replay_mapped(OHM, "ohmLimitations", 150, penalty_text, |v| {
        let p = arg(v, 1);
        let null = Value::Null;
        ok(Value::Array(ohm::ohm_limitations(
            arg(v, 0),
            &ohm::LimitationInput {
                inverter: opt(p, "inverter").unwrap_or(&null),
                peak_shaving_target_w: opt(p, "peakShavingTargetW"),
                triggers_runs: opt(p, "triggersRuns").is_none_or(|x| truthy(Some(x))),
                ev: opt(p, "ev"),
                charge_start: truthy(opt(p, "chargeStart")),
                soc_value: truthy(opt(p, "socValue")),
            },
        )))
    });
}

#[test]
fn ohm_notice() {
    // Texte der Einschränkungen kommen fertig aus dem Zustand (`state.optimizer.eosOhm.limitations`): keine Umformung.
    replay(OHM, "ohmNotice", 40, |v| ok(ohm::ohm_notice(arg(v, 0))));
}

#[test]
fn ohm_plan_rejection() {
    replay(OHM, "ohmPlanRejection", 150, |v| {
        let kind = dvhub_optimizer::jsv::to_js_string(arg(v, 1));
        let locked = truthy(opt(arg(v, 3), "locked"));
        ok(ohm::ohm_plan_rejection(arg(v, 0), &kind, arg(v, 2), locked).unwrap_or(Value::Null))
    });
}

#[test]
fn summarize_ohm_import_limit() {
    replay(OHM, "summarizeOhmImportLimit", 150, |v| {
        let p = arg(v, 1);
        let now = opt(p, "nowMs").map_or_else(|| support::clock_value(v, "Date.now").expect("Uhr"), |x| f(Some(x)));
        // `limitW` fehlt (undefined) ≠ null: Node prüft `limitW === null`.
        let limit = opt(p, "limitW");
        ok(ohm::summarize_ohm_import_limit(&list(arg(v, 0)), limit, f(opt(p, "slotMs")), opt(p, "vehicle"), opt(p, "solutionId"), now))
    });
}

#[test]
fn verify_ohm_config() {
    replay(OHM, "verifyOhmConfig", 100, |v| ok(Value::Array(ohm::verify_ohm_config(arg(v, 0), arg(v, 1), opt(arg(v, 2), "horizonHours")))));
}

#[test]
fn verify_ohm_profile() {
    replay(OHM, "verifyOhmProfile", 9, |v| ok(Value::Array(ohm::verify_ohm_profile(arg(v, 0)?, arg(v, 1)))));
}

#[test]
fn verify_ohm_solution() {
    replay(OHM, "verifyOhmSolution", 150, |v| {
        let p = arg(v, 1);
        let expectation = list(opt(p, "expectation"));
        let empty = json!({});
        ok(ohm::verify_ohm_solution(
            arg(v, 0),
            &ohm::SolutionCheck {
                expectation: &expectation,
                soc: Some(opt(p, "soc").unwrap_or(&empty)),
                started_at: f(opt(p, "startedAt")),
                done_at: f(opt(p, "doneAt")),
                slack_ms: opt(p, "slackMs").map_or(120_000.0, |x| f(Some(x))),
            },
        ))
    });
}

// ── schedule-builder ─────────────────────────────────────────────────────────

#[test]
fn build_schedule_rules() {
    replay(SB, "buildScheduleRules", 150, |v| {
        let p = arg(v, 0);
        let cfg = support::callback_result(v, "0.getCfg").cloned().unwrap_or(Value::Null);
        let tz = sb::timezone_of(&cfg);
        // A-P09-3 (wie A-P14-1): Zonen außerhalb Europas rechnet Rust als Berlin.
        if !dvhub_optimizer::tz::is_known_zone(&tz) {
            return None;
        }
        let slots = list(opt(p, "slots"));
        let source = opt(p, "source").and_then(Value::as_str).unwrap_or(sb::OPTIMIZER_RULE_SOURCE).to_string();
        let optimizer = opt(p, "optimizer").and_then(Value::as_str).unwrap_or("internal").to_string();
        let plan_at = opt(p, "planAt").filter(|x| !x.is_null()).map(|x| f(Some(x)));
        Some(
            match sb::build_schedule_rules(&sb::RuleInput { slots: &slots, source: &source, optimizer: &optimizer, timezone: &tz, plan_at })
            {
                Ok(r) => Got::Ok(Value::Array(r)),
                Err(e) => Got::Throws(e),
            },
        )
    });
}

#[test]
fn insert_optimizer_rules() {
    replay(SB, "insertOptimizerRules", 11, |v| {
        let source = dvhub_optimizer::jsv::to_js_string(arg(v, 2));
        ok(Value::Array(sb::insert_optimizer_rules(&list(arg(v, 0)), &list(arg(v, 1)), &source)))
    });
}

#[test]
fn is_forecast_optimizer_rule() {
    replay(SB, "isForecastOptimizerRule", 5, |v| ok(json!(sb::is_forecast_optimizer_rule(arg(v, 0)))));
}

#[test]
fn optimizer_slots_to_grid_setpoints() {
    replay(SB, "optimizerSlotsToGridSetpoints", 6, |v| {
        let band = arg(v, 3).map_or(300.0, |x| f(Some(x)));
        let empty = json!([]);
        ok(Value::Array(sb::optimizer_slots_to_grid_setpoints(
            arg(v, 0),
            Some(arg(v, 1).unwrap_or(&empty)),
            Some(arg(v, 2).unwrap_or(&empty)),
            band,
        )))
    });
}

// ── Horizont-Hinweis, Neuplan, Planende-Wert ───────────────────────────────

#[test]
fn eos_horizon_hint() {
    replay(HINT, "eosHorizonHint", 20, |v| {
        let p = arg(v, 0);
        let num_opt = |k: &str| opt(p, k).filter(|x| !x.is_null()).map(|x| f(Some(x)));
        let now = num_opt("nowMs").or_else(|| support::clock_value(v, "Date.now")).expect("nowMs");
        let mode = opt(p, "controlMode").and_then(Value::as_str).map(str::to_string);
        ok(hint::eos_horizon_hint(&hint::HintInput {
            cfg: opt(p, "cfg"),
            run: opt(p, "run").filter(|x| !x.is_null()),
            outlook_end_ms: num_opt("outlookEndMs"),
            pv_until_ms: num_opt("pvUntilMs"),
            control_mode: mode.as_deref(),
            control_hours: opt(p, "controlHours").filter(|x| !x.is_null()),
            now_ms: now,
        }))
    });
}

#[test]
fn replan_triggers() {
    replay(TRIG, "sparseEosCadence", 4, |v| ok(json!(trig::sparse_eos_cadence(arg(v, 0)))));
    replay(TRIG, "expectedSocPctAt", 6, |v| {
        ok(trig::expected_soc_pct_at(arg(v, 0), f(arg(v, 1))).map_or(Value::Null, dvhub_config::js::num))
    });
    replay(TRIG, "socDriftReplan", 18, |v| {
        let p = arg(v, 0);
        ok(trig::soc_drift_replan(
            opt(p, "solution"),
            opt(p, "liveSocPct"),
            f(opt(p, "nowMs")),
            opt(p, "intervalSec"),
            opt(p, "thresholdPct").map_or(trig::SOC_DRIFT_THRESHOLD_PCT, |x| f(Some(x))),
            opt(p, "minPlanAgeMs").map_or(trig::SOC_DRIFT_MIN_PLAN_AGE_MS, |x| f(Some(x))),
        ))
    });
}

#[test]
fn terminal_value() {
    replay(TV, "deriveTerminalValue", 8, |v| ok(tv::derive_terminal_value(arg(v, 0))));
    replay(TV, "marginalEurPerKwhAt", 9, |v| {
        ok(tv::marginal_eur_per_kwh_at(arg(v, 0), arg(v, 1)).map_or(Value::Null, dvhub_config::js::num))
    });
}

/// `buildOhmExpectation`: eigene Node-Fälle (`testdata/gen-expectation.mjs`, Node 84694cce), weil der Hook die
/// Aufzeichnungen verwarf. Fehlende Werte stehen als `{"$undefined": true}` wie in Rust.
#[test]
fn build_ohm_expectation() {
    let p = support::dir().join("ohm-expectation.jsonl");
    let text = std::fs::read_to_string(&p).expect("ohm-expectation.jsonl");
    let mut n = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let case: Value = serde_json::from_str(line).expect("JSON");
        let tasks = list(case.get("tasks"));
        let want = case.get("expectation").expect("expectation");
        let have = Value::Array(ohm::build_ohm_expectation(&tasks));
        assert!(dvhub_vectors::same(want, &have), "Fall {}: {}", case["case"], dvhub_vectors::diff(want, &have).unwrap_or_default());
        n += 1;
    }
    assert_eq!(n, 25);
}

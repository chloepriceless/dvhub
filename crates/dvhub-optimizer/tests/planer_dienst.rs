//! Interner Planer im Dienst-Takt: `EosService::run_optimization` mit `primarySource` internal/best ohne EOS
//! gegen den Ganzlauf des Node-Dienstes (Golden `runOptimization` aus `testdata/gen-planer.mjs`). Geprüft: Quelle,
//! Plan, Protokoll und die Regeln, die beim Regeltakt ankommen (bei gleichem Plan gleich Node, ohne die
//! Einspeise-Sollwerte bei negativem Spot, P09b-4), dazu „best“ mit EOS-Plan über den Kostenvergleich.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::bus::Envelope;
use dvhub_core::ports::{ForecastKind, ForecastSlot, ForecastSource, LicenseStatus, LicenseView, TariffModel};
use dvhub_core::{Ctx, FakeClock, Paths, Service, Slice};
use dvhub_optimizer::forecast_normalizer::normalize_forecast;
use dvhub_optimizer::internal_planner::{InternalPlan, eos_wins, negative_price_export, plan_for_ctx, schedule_json};
use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService};
use dvhub_prices::price_store::ProviderStore;
use dvhub_vectors::{diff, same};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct Pro;
impl LicenseView for Pro {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: true, ..LicenseStatus::default() }
    }
}

struct Fc(Value);
#[async_trait]
impl ForecastSource for Fc {
    fn slots(&self, _k: ForecastKind, _f: i64, _t: i64) -> Vec<ForecastSlot> {
        Vec::new()
    }
    async fn forecast_response(&self) -> Option<Value> {
        Some(self.0.clone())
    }
    fn version(&self) -> u64 {
        7
    }
}

/// Bezugspreis wie `dvhub-prices` `RuntimeTariffModel` (Zeile `{ts: <Text>, ct_kwh}`, Berlin), echter Baustein aus `dvhub-prices`.
struct Tariff;
#[async_trait]
impl TariffModel for Tariff {
    fn resolve_user_import_price_ct_kwh_for_slot(&self, ts: &str, ct: Option<f64>, pricing: &Value) -> Option<f64> {
        let row = json!({"ts": ts, "ct_kwh": ct});
        dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(
            &ProviderStore::new(),
            Some(&row),
            pricing,
            "Europe/Berlin",
        )
    }
}

struct GridLock(bool);
impl dvhub_core::ports::GridHooks for GridLock {
    fn grid_share_locked(&self) -> bool {
        self.0
    }
}

fn cases() -> Vec<(Value, Value)> {
    let text = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/vectors/planer.jsonl")).unwrap();
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|c| c["fn"] == "runOptimization")
        .map(|c| (c["args"][0].clone(), c["out"].clone()))
        .collect()
}

static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Rig {
    ctx: Ctx,
    svc: Arc<OptimizerService>,
    rules: Arc<Mutex<Option<Vec<Value>>>>,
}

async fn rig(cfg: Value, now: i64, soc: Value, forecast: Value, locked: bool) -> Rig {
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("dvhub-p09b-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    let mut ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(now)), Paths::for_tests(dir));
    ctx.license = Arc::new(Pro);
    ctx.ports.forecast.install(Arc::new(Fc(forecast)));
    ctx.ports.tariff_model.install(Arc::new(Tariff));
    ctx.ports.grid_hooks.install(Arc::new(GridLock(locked)));
    ctx.state.writer(Slice::Victron).unwrap().set(json!({"soc": soc}));
    let rules = Arc::new(Mutex::new(None));
    let mut inbox = ctx.bus.register("scheduler", 8).unwrap();
    let g = rules.clone();
    tokio::spawn(async move {
        while let Some(Envelope { cmd, reply, .. }) = inbox.recv().await {
            let r = cmd.payload["body"]["rules"].as_array().cloned().unwrap_or_default();
            let n = r.len();
            *g.lock().unwrap() = Some(r);
            if let Some(tx) = reply {
                let _ = tx.send(Ok(json!({"body": {"ok": true, "count": n}})));
            }
        }
    });
    let svc = Arc::new(OptimizerService::new());
    svc.timer_loop.store(false, std::sync::atomic::Ordering::SeqCst);
    Arc::new(OptimizerHandle(svc.clone())).start(ctx.clone()).await.unwrap();
    Rig { ctx, svc, rules }
}

impl Rig {
    fn events(&self, kind: &str) -> Vec<Value> {
        self.ctx.events.recent(100_000).into_iter().filter(|e| e.event == kind).map(|e| e.details).collect()
    }
}

/// Node-Regeln ohne die Einspeise-Sollwerte bei negativem Spot (P09b-4), Kennungen neu nummeriert.
fn node_rules_guarded(out: &Value, plan: &InternalPlan) -> Vec<Value> {
    out["rules"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| !negative_price_export(&json!({"ts": r["slotTs"], "powerW": r["value"]}), &plan.normalized.price.slots))
        .enumerate()
        .map(|(k, r)| {
            let mut r = r.clone();
            r["id"] = json!(format!("opt-{}-{k}", r["slotTs"]));
            r
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interner_lauf_im_dienst_wie_node() {
    let (mut total, mut equal_plans, mut bad) = (0, 0, Vec::new());
    for (i, (a, out)) in cases().into_iter().enumerate() {
        let now = a["nowMs"].as_f64().unwrap() as i64;
        let r = rig(a["cfg"].clone(), now, a["soc"].clone(), a["forecast"].clone(), a["gridShareLocked"] == json!(true)).await;
        let eos = r.svc.eos_service().unwrap();
        eos.run_optimization().await;
        let st = eos.optimizer_state();
        if st["source"] != json!("internal") || !st["error"].is_null() {
            bad.push(format!("#{i}: Quelle {} Fehler {}", st["source"], st["error"]));
            continue;
        }
        // Gleicher Plan wie Node → gleiche Regeln; sonst (Gleichstand/Schutzregel) nur die Regeln des eigenen Plans.
        let plan = plan_for_ctx(&r.ctx, &a["cfg"], &a["forecast"], now as f64).unwrap();
        if !same(&st["lastSchedule"], &schedule_json(&plan)) {
            bad.push(format!("#{i}: lastSchedule ≠ plan_for_ctx"));
        }
        let got = r.rules.lock().unwrap().clone().unwrap_or_default();
        if same(&st["lastSchedule"], &out["lastSchedule"]) {
            equal_plans += 1;
            let want = node_rules_guarded(&out, &plan);
            if !same(&json!(got), &json!(want)) {
                bad.push(format!("#{i}: Regeln {}", diff(&json!(got), &json!(want)).unwrap_or_default()));
            }
        }
        // Protokoll wie Node (ohne den Lauf-Eintrag, dessen Zähler/Version der Dienst anders führt).
        for kind in ["optimizer_grid_guard", "optimizer_multi_day_hold", "optimizer_grid_share_lock"] {
            let want: Vec<Value> = out["logs"].as_array().unwrap().iter().filter(|l| l[0] == kind).map(|l| l[1].clone()).collect();
            if !same(&json!(r.events(kind)), &json!(want)) {
                bad.push(format!("#{i}: Protokoll {kind}"));
            }
        }
        let run = r.events("optimizer_run");
        let conf = out["logs"].as_array().unwrap().iter().find(|l| l[0] == "optimizer_run").map(|l| l[1]["confidence"].clone());
        if run.len() != 1 || Some(&run[0]["confidence"]) != conf.as_ref() || run[0]["source"] != json!("internal") {
            bad.push(format!("#{i}: optimizer_run {run:?} vs Konfidenz {conf:?}"));
        }
        total += 1;
    }
    eprintln!("Dienst: {total} Läufe, davon {equal_plans} mit gleichem Plan und gleichen Regeln wie Node");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    assert!(equal_plans >= 20, "zu wenig gleiche Pläne: {equal_plans}");
}

/// „best“: EOS gewinnt nur mit kleineren geschätzten Netzkosten (Node `estimateNetCost`), Gleichstand → intern.
#[test]
fn best_vergleicht_netzkosten_wie_node() {
    let (a, _) = cases()
        .into_iter()
        .find(|(a, out)| !out["lastSchedule"].as_array().unwrap().is_empty() && a["cfg"]["userEnergyPricing"].is_object())
        .unwrap();
    let norm = normalize_forecast(&a["forecast"]);
    let plan = InternalPlan {
        price_slots: norm
            .price
            .slots
            .iter()
            .map(|s| dvhub_optimizer::forecast_normalizer::Slot { import_ct_kwh: Some(30.0), feed_in_ct_kwh: Some(8.0), ..s.clone() })
            .collect(),
        normalized: norm,
        ..InternalPlan::default()
    };
    let s0 = &plan.price_slots[0];
    let slot = |w: f64| json!({"ts": s0.ts, "endTs": s0.end_ts, "powerW": w});
    let grid = |g: f64| json!({"ts": s0.ts, "endTs": s0.end_ts, "powerW": 0, "gridSetpointW": g});
    // EOS speist 4 kW ein (Erlös), intern lädt der Akku → EOS billiger.
    assert!(eos_wins(&[slot(3000.0)], &[grid(-4000.0)], &plan));
    // EOS bezieht 4 kW, intern nichts geplant → intern billiger.
    assert!(!eos_wins(&[], &[grid(4000.0)], &plan));
    // Gleichstand → intern.
    assert!(!eos_wins(&[], &[], &plan));
}

//! Weiche Reserve (A-P09-46) auf dem ganzen Weg: Einstellung → Planer → Lösung → Adapter → Regel → Regeltakt.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Lauf, NOON, lauf};
use dvhub_core::{Ctx, FakeClock, Paths, Service};
use dvhub_optimizer::eos_run::{EosRunState, ForecastInput, run_ohm};
use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService};
use dvhub_optimizer::schedule_builder::{OPTIMIZER_RULE_SOURCE, RuleInput, build_schedule_rules};
use dvhub_types::Clock;
use serde_json::json;
use std::sync::Arc;

const QUARTER: i64 = 900_000;

/// Ortszeit; `NOON` ist 12:00 in Berlin.
fn local_hour(ms: i64) -> f64 {
    ((ms - NOON) as f64 / 3_600_000.0 + 12.0).rem_euclid(24.0)
}

/// Planer mit 29,4 kWh, 1 kW Last, Reserve 50 % von 6 bis 24 Uhr, 15-min-Raster.
struct Planner {
    clock: Arc<FakeClock>,
    svc: Arc<OptimizerService>,
    state: EosRunState,
    forecasts: ForecastInput,
}

impl Planner {
    async fn start(tariff: fn(f64) -> f64) -> Self {
        let dir = std::env::temp_dir().join(format!("dvhub-kern-weich-{}-{}", std::process::id(), tariff(18.0)));
        let mut c = dvhub_core::empty_config(dir.join("config.json"));
        c.effective_config = json!({
            "updateChannel": "dev", "timeZone": "Europe/Berlin", "manufacturer": "victron",
            "optimizer": {
                "eosProxy": {"enabled": true}, "primarySource": "eos",
                "batteryCapacityWh": 29400, "maxChargeW": 6000, "maxDischargeW": 6000, "roundTripEfficiency": 0.9,
                "hardFloorSocPct": 10, "maxSocPct": 100, "allowGridCharge": true, "mispel": {"mode": "pauschal"},
                "eosOptimizationIntervalSec": 900, "inverterMaxPowerW": 10000,
                "eosReserveSocPct": 50, "eosReserveWindows": [{"start": "06:00", "end": "00:00"}],
            },
            "userEnergyPricing": {"costs": {"batteryBaseCtKwh": 0}},
        });
        let clock = Arc::new(FakeClock::new(NOON));
        let svc = Arc::new(OptimizerService::new());
        Arc::new(OptimizerHandle(svc.clone())).start(Ctx::for_tests(c, clock.clone(), Paths::for_tests(dir))).await.unwrap();
        let mut f = ForecastInput { prediction_hours: 48, horizon_hours: 24, ..Default::default() };
        for t in (-96..4 * 96).map(|q| NOON + q * QUARTER) {
            f.pv_w.push((t, 0.0));
            f.load_w.push((t, 1000.0));
            f.price_eur_per_wh.push((t, tariff(local_hour(t)) / 100_000.0));
            f.feed_in_eur_per_wh.push((t, 7.0 / 100_000.0));
        }
        Planner { clock, svc, state: EosRunState::default(), forecasts: f }
    }

    /// Plant und legt die Regeln in den Regeltakt.
    async fn plan_into(&mut self, l: &Lauf, soc: f64) {
        let now = l.clock.now_ms();
        self.clock.set(now);
        let sync = self.svc.config_sync.lock().unwrap().clone().unwrap();
        let out = run_ohm(&sync, &self.forecasts, soc, &mut self.state).unwrap();
        let rules = build_schedule_rules(&RuleInput {
            slots: &out.slots,
            timezone: "Europe/Berlin",
            source: OPTIMIZER_RULE_SOURCE,
            optimizer: "eos",
            plan_at: Some(now as f64),
        })
        .unwrap();
        l.kern.st.lock().await.set_rules(rules);
    }
}

async fn control() -> Lauf {
    lauf(
        "weiche-reserve",
        json!({
            "victron": {"transport": "modbus"},
            "controlWrite": {"gridSetpointW": {"enabled": true, "address": 2700, "fc": 6, "signed": true, "keepaliveMs": 30000}},
            "schedule": {"rules": [], "defaultGridSetpointW": -50},
            "optimizer": {"enabled": true},
            "dvControl": {"enabled": false}
        }),
    )
    .await
}

/// Ein Regeltakt mit frischen Messwerten; liefert den zuletzt geschriebenen Netz-Sollwert.
async fn setpoint(l: &Lauf, soc: f64, load: f64) -> Option<f64> {
    l.clock.advance(15_000);
    let now = l.clock.now_ms();
    let at = json!({"soc": now, "pvTotalW": now, "selfConsumptionW": now});
    l.victron.set(json!({"soc": soc, "pvTotalW": 0, "selfConsumptionW": load, "fieldUpdatedAt": at}));
    l.kern.evaluate_schedule().await;
    let ops: Vec<_> = l.spur.ops.lock().unwrap().drain(..).filter(|o| o.point == "gridSetpointW").collect();
    ops.last().map(|o| match o.value {
        dvhub_record::write::EngValue::Number(x) => x,
        _ => f64::NAN,
    })
}

/// An der Reserve kommt der geplante Verbrauch (1 kW) aus dem Netz, alles darüber aus dem Akku.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn geplanter_bezug_ist_die_obergrenze() {
    let l = control().await;
    let mut planner = Planner::start(|h| if h < 5.0 { 16.5 } else { 26.5 }).await;
    planner.plan_into(&l, 50.0).await;
    assert_eq!(setpoint(&l, 50.0, 1000.0).await, Some(950.0), "wie geplant: 50 W Abstand");
    assert_eq!(setpoint(&l, 49.0, 3000.0).await, Some(1000.0), "2 kW ungeplant aus dem Akku");
    assert_eq!(setpoint(&l, 49.0, 400.0).await, Some(350.0), "nie mehr als die Last");
}

/// Nach dem Trockner ist die Reserve gesenkt: In der teuren Zeit hält nichts mehr.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nach_ungeplantem_verbrauch_haelt_in_der_teuren_zeit_nichts() {
    let l = control().await;
    // Um 18 Uhr beginnt die teuerste Zeit.
    let mut planner = Planner::start(|h| match h {
        2.0..6.0 | 12.0..16.0 => 25.91,
        18.0..21.0 => 37.91,
        _ => 32.92,
    })
    .await;
    l.clock.advance(6 * 3_600_000 - QUARTER);
    planner.plan_into(&l, 61.0).await;
    l.clock.advance(QUARTER);
    planner.plan_into(&l, 48.0).await;
    let got = setpoint(&l, 48.0, 1000.0).await.unwrap();
    assert!(got <= 0.0, "Netzbezug {got} W, obwohl der Akku die teure Zeit decken soll");
}

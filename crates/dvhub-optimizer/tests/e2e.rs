//! Ende zu Ende im Prozess: synthetische Konfiguration wie die Prod-Anlage (.60, ohne Geheimnisse) → Abgleich →
//! Prognosen → OHMRAKEL42 (Rust-Kern) → Prüfung → Plan → Regeln über `plan_rules_replace` an den Regeltakt.
//! Geprüft werden die Regeln am Kern: SoC-Grenzen, Bezugsgrenze (Netzanschluss bzw. Peak Shaving), kein Netzladen ohne
//! Freigabe, Reserve im Fenster, Regeln vollständig und in Node-Form.
#![allow(clippy::unwrap_used)]

use dvhub_core::bus::Envelope;
use dvhub_core::{Ctx, FakeClock, Paths, Service};
use dvhub_optimizer::eos_run::{EosRunState, ForecastInput, RunOutcome, run_ohm};
use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService, publish_plan_rules};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

// 09.12.2026 05:07:13 UTC = 06:07:13 Berlin
const NOW: i64 = 1_796_792_833_000;
const DAY0: i64 = 1_796_770_800_000; // 09.12.2026 00:00 Berlin

/// Wie .60 (Gedächtnis „Anlage: Leistungsgrenzen“): 77 kWh, Netzladen 24 kW, 28 kW Bezug mit Peak Shaving,
/// 27 kW Einspeisung, 15-min-Raster, Direktvermarktung. Keine Zugangsdaten.
fn prod_like(grid_charge: bool, reserve: Option<f64>) -> Value {
    let mut c = json!({
        "updateChannel": "dev",
        "timeZone": "Europe/Berlin",
        "manufacturer": "victron",
        "optimizer": {
            "eosProxy": {"enabled": true},
            "primarySource": "eos",
            "batteryCapacityWh": 77000,
            "maxChargeW": 24000,
            "maxDischargeW": 24000,
            "roundTripEfficiency": 0.9,
            "hardFloorSocPct": 5,
            "maxSocPct": 100,
            "allowGridCharge": grid_charge,
            "allowGridDischarge": true,
            "mispel": {"mode": "pauschal"},
            "eosOptimizationIntervalSec": 900,
            "inverterMaxPowerW": 27000,
            "gridExportLimitW": 27000,
            "tariff": {"feedInMode": "spot"},
        },
        "userEnergyPricing": {"costs": {"batteryBaseCtKwh": 3}},
        "gridConnection": {"limitKw": 28},
        "peakShaving": {"enabled": true, "gridImportLimitW": 28000},
    });
    if let Some(r) = reserve {
        c["optimizer"]["eosReserveSocPct"] = json!(r);
        c["optimizer"]["eosReserveMode"] = json!("window");
        c["optimizer"]["eosReserveWindows"] = json!([{"start": "17:00", "end": "22:00"}]);
    }
    c
}

fn ctx(cfg: Value) -> Ctx {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-p09e-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(NOW)), Paths::for_tests(dir))
}

/// Winter-Tag: wenig PV, Abendspitze, Preise mit Nachttal und Abendspitze (€/Wh).
fn forecasts() -> ForecastInput {
    let mut f = ForecastInput { prediction_hours: 48, horizon_hours: 24, ..Default::default() };
    let mut t = DAY0 - 2 * 3_600_000;
    while t < NOW + 50 * 3_600_000 {
        let h = ((t - DAY0) as f64 / 3_600_000.0).rem_euclid(24.0);
        let sun = ((h - 8.0) / 8.0 * std::f64::consts::PI).sin().max(0.0);
        f.pv_w.push((t, (29_700.0 * 0.35 * sun).round()));
        let load = 900.0 + if (17.0..21.0).contains(&h) { 2600.0 } else { 0.0 } + if (7.0..8.0).contains(&h) { 1200.0 } else { 0.0 };
        f.load_w.push((t, load));
        let ct = 22.0 + 14.0 * ((h - 18.0) / 24.0 * 2.0 * std::f64::consts::PI).cos() - if (1.0..5.0).contains(&h) { 6.0 } else { 0.0 };
        f.price_eur_per_wh.push((t, ct / 100.0 / 1000.0));
        f.feed_in_eur_per_wh.push((t, (ct - 3.0).max(0.0) / 100.0 / 1000.0));
        t += 900_000;
    }
    f
}

/// Startet den Dienst und einen Regeltakt-Ersatz, der `plan_rules_replace` annimmt und die Regeln merkt.
async fn started(cfg: Value) -> (Ctx, Arc<OptimizerService>, Arc<Mutex<Vec<Value>>>) {
    let c = ctx(cfg);
    let svc = Arc::new(OptimizerService::new());
    Arc::new(OptimizerHandle(svc.clone())).start(c.clone()).await.unwrap();
    let got = Arc::new(Mutex::new(Vec::new()));
    let mut inbox = c.bus.register("scheduler", 8).unwrap();
    let g = got.clone();
    tokio::spawn(async move {
        while let Some(Envelope { cmd, reply, .. }) = inbox.recv().await {
            assert_eq!(cmd.name, "plan_rules_replace");
            let rules = cmd.payload["body"]["rules"].as_array().cloned().unwrap_or_default();
            let n = rules.len();
            *g.lock().unwrap() = rules;
            if let Some(tx) = reply {
                let _ = tx.send(Ok(json!({"body": {"ok": true, "count": n}})));
            }
        }
    });
    (c, svc, got)
}

fn solution(svc: &OptimizerService) -> Value {
    let e = svc.engine.lock().unwrap().clone().unwrap();
    e.handle("GET", "/v1/energy-management/optimization/solution", None, NOW).body.unwrap()
}

fn rows(sol: &Value) -> Vec<Value> {
    sol["solution"]["data"].as_object().unwrap().values().cloned().collect()
}

async fn run(cfg: Value, soc: f64) -> (Value, Vec<Value>, Value, Arc<OptimizerService>, RunOutcome) {
    let (c, svc, got) = started(cfg).await;
    let sync = svc.config_sync.lock().unwrap().clone().unwrap();
    let out = run_ohm(&sync, &forecasts(), soc, &mut EosRunState::default()).unwrap_or_else(|e| panic!("Lauf: {e}"));
    let r = publish_plan_rules(&c, &out.slots, "eos", Some(out.plan_at_ms as f64)).await.unwrap();
    assert_eq!(r["count"], json!(out.slots.len()));
    let rules = got.lock().unwrap().clone();
    (out.native.clone(), rules, solution(&svc), svc, out)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prod_wie_60_plan_und_regeln() {
    let (native, rules, sol, svc, out) = run(prod_like(true, None), 40.0).await;
    let plan = svc.engine.lock().unwrap().clone().unwrap().handle("GET", "/v1/energy-management/plan", None, NOW).body.unwrap();
    // SoC-Grenzen 5 … 100 %.
    let rs = rows(&sol);
    for row in &rs {
        let s = row["battery1_soc_factor"].as_f64().unwrap();
        assert!((0.05 - 1e-9..=1.0 + 1e-9).contains(&s), "SoC {s}");
    }
    // Bezugsgrenze 28 kW je Slot (Wh je Viertelstunde, Startslot anteilig).
    for row in &rs {
        assert!(row["grid_consumption_energy_wh"].as_f64().unwrap() <= 28_000.0 * 0.25 + 1.0, "{row}");
    }
    // Der Kern sieht die Grenze und den Abgleich.
    assert_eq!(native["algorithm"], json!("OHMRAKEL42"));
    assert_eq!(native["interval_seconds"], json!(900));
    assert_eq!(native["storage_limits"]["battery1"]["capacity_wh"], json!(77000.0));
    assert!(native["storage_limits"]["battery1"]["max_grid_charge_power_dc_w"].as_f64().unwrap() > 0.0);
    // Lösung und Plan wie Node: geprüfter OHM-Lauf, eine Zeile je Slot, Plan-Slots aus den Anweisungen.
    let s = out.solution.as_ref().expect("Lösung");
    assert_eq!(s["planner"], json!("ohmrakel42"));
    assert_eq!(s["rows"].as_array().unwrap().len(), rs.len());
    assert!(!out.schedule.is_empty());
    assert!(plan["instructions"].as_array().unwrap().iter().any(|i| i["resource_id"] == "battery1"));
    // Regeln = Netz-Sollwerte aus der Lösung (Node `pullGridSetpoints`, A-P09-14), nicht die Akku-Leistung des Plans.
    assert!(!rules.is_empty(), "keine Regel – Szenario prüft nichts");
    let horizon = NOW + 12 * 3_600_000;
    let by_ts: std::collections::HashMap<i64, &Value> = s["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (dvhub_optimizer::jsdate::date_parse(r["ts_utc"].as_str().unwrap()).unwrap(), r))
        .collect();
    let mut kinds = std::collections::BTreeSet::new();
    for r in &rules {
        assert_eq!(r["source"], json!("forecast_optimizer"));
        assert_eq!(r["optimizer"], json!("eos"));
        let ts = r["slotTs"].as_i64().unwrap();
        assert!(ts <= horizon, "Regel hinter dem 12-h-Horizont: {r}");
        let row = by_ts[&ts];
        let sp = row["dvhubSetpointW"].as_f64().unwrap();
        match r["target"].as_str().unwrap() {
            "dcExportMode" => {
                assert!(sp < -300.0, "PV-Einspeisung ohne geplante Einspeisung: {r} {row}");
                kinds.insert("pv_export");
            }
            "gridSetpointW" => {
                let v = r["value"].as_f64().unwrap();
                if v > 0.0 {
                    // Netzladen: geplanter Bezug, höchstens die Bezugsgrenze.
                    assert_eq!(row["gridCharge"], json!(true), "{r}");
                    assert!(v <= 28_000.0 + 1.0, "{r}");
                    kinds.insert("grid_charge");
                } else {
                    assert!(r["closedLoopExport"] == json!(true) && v < -300.0, "{r}");
                    assert!(row["feedInCtKwh"].as_f64().unwrap_or(0.0) >= 0.0, "Verkauf bei negativem Preis: {r}");
                    kinds.insert("export");
                }
                assert_eq!(v, sp.round(), "{r} {row}");
            }
            t => panic!("Hebel {t}"),
        }
    }
    eprintln!("Regelarten: {kinds:?}, {} Regeln", rules.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ohne_netzladen_freigabe_kein_netzladen() {
    let (native, rules, _, svc, _) = run(prod_like(false, None), 20.0).await;
    let e = svc.engine.lock().unwrap().clone().unwrap();
    let plan = e.handle("GET", "/v1/energy-management/plan", None, NOW).body.unwrap();
    assert!(plan["instructions"].as_array().unwrap().iter().all(|i| i["operation_mode_id"] != "FORCED_CHARGE"), "{plan}");
    assert!(native["controls"]["battery1_grid_charge"].as_array().unwrap().iter().all(|x| x.as_f64() == Some(0.0)));
    assert!(
        rules.iter().filter(|r| r["target"] == "gridSetpointW").all(|r| r["value"].as_f64().unwrap() <= 0.0),
        "Netzladen ohne Freigabe"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peak_shaving_grenze_des_netz_dienstes_bindet_den_plan() {
    struct Peak;
    impl dvhub_core::ports::GridHooks for Peak {
        fn peak_shaving_eos_target_w(&self, _cfg: &Value) -> Option<f64> {
            Some(9_000.0)
        }
    }
    let (c, svc, _) = started(prod_like(true, None)).await;
    c.ports.grid_hooks.install(Arc::new(Peak));
    let sync = svc.config_sync.lock().unwrap().clone().unwrap();
    run_ohm(&sync, &forecasts(), 10.0, &mut EosRunState::default()).unwrap();
    let e = svc.engine.lock().unwrap().clone().unwrap();
    assert_eq!(e.effective_config()["devices"]["grid_connection"]["import_limit_w"], json!(9000));
    let sol = solution(&svc);
    for row in rows(&sol) {
        assert!(row["grid_consumption_energy_wh"].as_f64().unwrap() <= 9_000.0 * 0.25 + 1.0, "{row}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reserve_im_fenster_gehalten() {
    let (native, _, sol, svc, _) = run(prod_like(true, Some(30.0)), 10.0).await;
    let e = svc.engine.lock().unwrap().clone().unwrap();
    let b = &e.effective_config()["devices"]["batteries"]["battery1"];
    assert_eq!(b["reserve_soc_percentage"], json!(30), "{b}");
    assert!(native["objective"].get("reserve_penalty_eur").is_some(), "{}", native["objective"]);
    // 17:00–22:00 Ortszeit am 09.12. (UTC+1): SoC am Slotende ≥ 30 %.
    let mut checked = 0;
    for row in rows(&sol) {
        let t = dvhub_optimizer::jsdate::date_parse(row["date_time"].as_str().unwrap()).unwrap();
        let local_h = ((t - DAY0) as f64 / 3_600_000.0).rem_euclid(24.0);
        if (t - DAY0) < 86_400_000 && (17.0..22.0).contains(&local_h) {
            assert!(row["battery1_soc_factor"].as_f64().unwrap() >= 0.30 - 1e-6, "{row}");
            checked += 1;
        }
    }
    assert_eq!(checked, 20);
}

/// Reserve je Jahreszeit: ein Monatsfenster mit eigenem Prozentwert wirkt im Plan, ein Fenster für einen anderen Monat
/// nicht. Das erste passende Fenster hat Vorrang; der globale Wert (30 %) gilt nur in Fenstern ohne eigenen Wert.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reserve_monatsfenster_mit_eigenem_wert() {
    let seasonal = |windows: Value| {
        let mut cfg = prod_like(true, Some(30.0));
        cfg["optimizer"]["eosReserveWindows"] = windows;
        cfg
    };
    let lowest_17_22 = |sol: &Value| {
        rows(sol)
            .iter()
            .filter_map(|row| {
                let t = dvhub_optimizer::jsdate::date_parse(row["date_time"].as_str().unwrap()).unwrap();
                let local_h = ((t - DAY0) as f64 / 3_600_000.0).rem_euclid(24.0);
                ((t - DAY0) < 86_400_000 && (17.0..22.0).contains(&local_h)).then(|| row["battery1_soc_factor"].as_f64().unwrap())
            })
            .fold(f64::INFINITY, f64::min)
    };
    // November 70 % (gilt am 09.12. nicht), Dezember 55 %, danach ein Fenster ohne eigenen Wert (gilt nur, wo die
    // Monatsfenster nicht greifen).
    let (_, _, sol, svc, _) = run(
        seasonal(json!([
            {"start": "17:00", "end": "22:00", "month": 11, "value": 70},
            {"start": "17:00", "end": "22:00", "month": 12, "value": 55},
            {"start": "17:00", "end": "22:00"},
        ])),
        10.0,
    )
    .await;
    let e = svc.engine.lock().unwrap().clone().unwrap();
    let w = &e.effective_config()["devices"]["batteries"]["battery1"]["reserve_soc_time_windows"]["windows"];
    assert_eq!(w[1], json!({"start_time": "17:00", "end_time": "22:00", "month": 12, "value": 55}), "{w}");
    let low = lowest_17_22(&sol);
    assert!(low >= 0.55 - 1e-6, "Dezember-Fenster hält 55 %: {low}");
    assert!(low < 0.70 - 1e-6, "November-Fenster gilt im Dezember nicht: {low}");

    // Nur der November hat einen Wert: im Dezember greift das Fenster ohne Wert mit dem globalen Wert 30 %.
    let (_, _, sol, _, _) = run(
        seasonal(json!([
            {"start": "17:00", "end": "22:00", "month": 11, "value": 70},
            {"start": "17:00", "end": "22:00"},
        ])),
        10.0,
    )
    .await;
    let low = lowest_17_22(&sol);
    assert!((0.30 - 1e-6..0.55 - 1e-6).contains(&low), "globaler Wert im Dezember: {low}");
}

/// A-P09-43: An der Reserve wird der geplante Netzbezug zur Regel; ohne Reserve gibt es weder Spalte noch Regel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reserve_haelt_den_geplanten_bezug() {
    let mut cfg = prod_like(false, Some(50.0));
    cfg["optimizer"]["ruleHorizonHours"] = json!(24);
    let (_, rules, sol, _, out) = run(cfg, 50.0).await;
    let held: Vec<&Value> = rules.iter().filter(|r| r["reserveHold"] == json!(true)).collect();
    assert!(held.len() >= 4, "{} Regeln an der Reserve: {rules:?}", held.len());
    let data = out.solution.as_ref().unwrap()["rows"].as_array().unwrap().clone();
    for r in &held {
        let ts = r["slotTs"].as_i64().unwrap();
        let i = data.iter().position(|d| dvhub_optimizer::jsdate::date_parse(d["ts_utc"].as_str().unwrap()) == Some(ts)).unwrap();
        assert_eq!((&r["closedLoopHold"], &r["target"]), (&json!(true), &json!("gridSetpointW")));
        assert!(r["value"].as_f64().unwrap() > 0.0 && data[i]["dvhubSetpointW"] == r["value"], "{r}");
        assert!(data[i + 1]["socPct"].as_f64().unwrap() <= 50.0, "Slot nicht an der Reserve: {r}");
    }
    assert!(sol.to_string().contains("genetic_battery_reserve_hold_factor"));

    let (_, rules, sol, _, out) = run(prod_like(false, None), 50.0).await;
    assert!(!sol.to_string().contains("reserve_hold") && !out.solution.unwrap().to_string().contains("reserveHold"));
    assert!(rules.iter().all(|r| r.get("reserveHold").is_none() && r.get("closedLoopHold").is_none()), "{rules:?}");
}

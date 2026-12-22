//! Reserve als Aufschlag auf die Lastprognose (EOS #1761, `reserve_mode = "load_margin"`, A-P09-52) über den DVhub-Weg:
//! Einstellung → Abgleich → Planer → Lösung → Adapter → Regelwerte. Bitgleichheit mit Python prüfen die Aufnahmen
//! (`tests/ohm_engine.rs`, `testdata/ohm-engine-1761`); hier geht es um die Wirkung in DVhub: kein Boden, keine Halteregel
//! an der Reserve, mehr günstige Ladung vor dem Fenster. 300 W Last: ohne Reserve lädt der Plan nachts nur für den Tag.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::ports::devices::DeviceBridgeIo;
use dvhub_core::{Ctx, FakeClock, Paths, Service};
use dvhub_optimizer::eos_run::{EosRunState, ForecastInput, RunOutcome, run_ohm};
use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService};
use serde_json::{Value, json};
use std::sync::Arc;

const DAY0: i64 = 1_796_770_800_000; // 09.12.2026 00:00 Berlin
const HOUR: i64 = 3_600_000;

/// Nachts günstig, sonst teuer [ct].
fn night(h: f64) -> f64 {
    if (0.0..5.0).contains(&h) { 16.5 } else { 26.5 }
}

fn config(reserve: Value) -> Value {
    let mut c = json!({
        "updateChannel": "dev",
        "timeZone": "Europe/Berlin",
        "manufacturer": "victron",
        "optimizer": {
            "eosProxy": {"enabled": true}, "primarySource": "eos",
            "batteryCapacityWh": 29400, "maxChargeW": 6000, "maxDischargeW": 6000, "roundTripEfficiency": 0.9,
            "hardFloorSocPct": 10, "maxSocPct": 100, "allowGridCharge": true, "mispel": {"mode": "pauschal"},
            "eosOptimizationIntervalSec": 900, "inverterMaxPowerW": 10000, "ruleHorizonHours": 24,
        },
        "userEnergyPricing": {"costs": {"batteryBaseCtKwh": 0}},
    });
    for (k, v) in reserve.as_object().unwrap() {
        c["optimizer"][k] = v.clone();
    }
    c
}

/// Planbare Geräte aus `devices` der Einstellung, sonst nichts (wie die echte Brücke `load_schedulable_devices`).
struct Devices;

#[async_trait]
impl DeviceBridgeIo for Devices {
    fn available(&self) -> bool {
        true
    }
    fn schedulable_devices(&self, cfg: &Value) -> (Vec<Value>, Vec<Value>) {
        dvhub_devices::device_schedulable::load_schedulable_devices(cfg)
    }
}

/// Ohne PV.
fn dark(_: f64) -> f64 {
    0.0
}

/// 10 kW PV von 8 bis 16 Uhr.
fn sunny(h: f64) -> f64 {
    if (8.0..16.0).contains(&h) { 10000.0 } else { 0.0 }
}

fn forecasts() -> ForecastInput {
    forecasts_with(dark)
}

fn forecasts_with(pv: fn(f64) -> f64) -> ForecastInput {
    let mut f = ForecastInput { prediction_hours: 48, horizon_hours: 24, ..Default::default() };
    for quarter in -96..5 * 96 {
        let t = DAY0 + quarter * HOUR / 4;
        let h = (quarter as f64 / 4.0).rem_euclid(24.0);
        f.pv_w.push((t, pv(h)));
        f.load_w.push((t, 300.0));
        f.price_eur_per_wh.push((t, night(h) / 100_000.0));
        f.feed_in_eur_per_wh.push((t, 7.0 / 100_000.0));
    }
    f
}

/// Ein Lauf um `now` mit Ladestand `soc`; liefert das Ergebnis, die Zeilen der Lösung und die Kern-Eingabe.
async fn plan(reserve: Value, now: i64, soc: f64) -> (RunOutcome, Vec<Value>, Value) {
    plan_with(reserve, now, soc, forecasts(), json!(null)).await
}

/// Wie [`plan`] mit eigener Prognose und Geräteliste (`devices`, `null` = keine).
async fn plan_with(reserve: Value, now: i64, soc: f64, fc: ForecastInput, devices: Value) -> (RunOutcome, Vec<Value>, Value) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-lastaufschlag-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = config(reserve);
    if !devices.is_null() {
        c.effective_config["devices"] = devices;
    }
    let clock = Arc::new(FakeClock::new(DAY0));
    let ctx = Ctx::for_tests(c, clock.clone(), Paths::for_tests(dir));
    ctx.ports.device_bridge_io.install(Arc::new(Devices) as Arc<dyn DeviceBridgeIo>);
    let svc = Arc::new(OptimizerService::new());
    Arc::new(OptimizerHandle(svc.clone())).start(ctx).await.unwrap();
    clock.set(now);
    let sync = svc.config_sync.lock().unwrap().clone().unwrap();
    let mut state = EosRunState::default();
    let out = run_ohm(&sync, &fc, soc, &mut state).unwrap();
    let engine = svc.engine.lock().unwrap().clone().unwrap();
    let sol = engine.handle("GET", "/v1/energy-management/optimization/solution", None, now).body.unwrap();
    // Zeilen nach Zeit geordnet (Schlüssel = ISO-Zeit, die Map ordnet sie als Text).
    let rows = sol["solution"]["data"].as_object().unwrap().values().cloned().collect();
    let soc_map = serde_json::Map::from_iter([("battery1".to_string(), json!(soc))]);
    let kernel = engine.task(&soc_map, now).unwrap().kernel;
    (out, rows, kernel)
}

fn floats(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.parse().ok())).unwrap()).collect()
}

/// Lastaufschlag vor dem Abendfenster (17–22 Uhr, 50 % von 29,4 kWh über 10 % = 11,76 kWh): Die Kern-Last trägt ihn
/// gleichmäßig in den Fensterslots, der Plan lädt nachts mehr als ohne Reserve, und es gibt weder Boden noch Strafe noch
/// Halteregel an der Reserve. Im laufenden Fenster trägt das begonnene Vorkommen nichts mehr.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lastaufschlag_vor_dem_fenster() {
    let margin =
        json!({"eosReserveSocPct": 50, "eosReserveMode": "load_margin", "eosReserveWindows": [{"start": "17:00", "end": "22:00"}]});
    let (out, rows, kernel) = plan(margin.clone(), DAY0, 20.0).await;
    let added = floats(&kernel["problem"]["load_margin_wh"]);
    assert_eq!(added.len(), 96);
    let expected = (50.0 - 10.0) / 100.0 * 29400.0 / 20.0;
    for (slot, value) in added.iter().enumerate() {
        let want = if (68..88).contains(&slot) { expected } else { 0.0 };
        assert!((value - want).abs() < 1e-9, "Slot {slot}: {value} statt {want}");
    }
    assert!(kernel["objective_settings"]["reserve_targets"].as_array().unwrap().iter().all(Value::is_null));
    assert!(kernel["problem"]["batteries"][0]["discharge_floor_pct"].is_null());
    assert!(out.native["objective"].get("reserve_penalty_eur").is_none());
    assert!(rows.iter().all(|r| r.get("genetic_battery_reserve_hold_factor").is_none()));
    assert!(!out.slots.iter().any(|s| s.get("reserveHold") == Some(&json!(true))), "keine Halteregel der Reserve");
    // Ohne Reserve lädt der Plan nachts weniger: der Aufschlag wird günstig vorher gekauft.
    let (_, plain_rows, plain_kernel) = plan(json!({}), DAY0, 20.0).await;
    assert_eq!(plain_kernel["problem"]["load_margin_wh"], json!([]));
    let soc_at = |rows: &[Value], slot: usize| rows[slot]["battery1_soc_factor"].as_f64().unwrap();
    assert!(soc_at(&rows, 20) > soc_at(&plain_rows, 20) + 0.2, "um 5 Uhr: {} gegen {}", soc_at(&rows, 20), soc_at(&plain_rows, 20));
    // Im Fenster (18 Uhr) hat das Vorkommen begonnen: kein Aufschlag, die Kern-Last folgt der Prognose.
    let (_, _, inside) = plan(margin, DAY0 + 18 * HOUR, 60.0).await;
    let inside_margin = floats(&inside["problem"]["load_margin_wh"]);
    assert!(inside_margin.iter().take(16).all(|v| *v == 0.0), "{inside_margin:?}");
}

/// Der Aufschlag ist kein echter Verbrauch: Liegt ein Fenster in der günstigen Nacht (02–04 Uhr) und lädt der Plan dort aus
/// dem Netz, darf der Netz-Sollwert der Laderegel den Aufschlag nicht enthalten (Codex 20.12., P2). Der Dienst rechnet die
/// Steuerung mit der echten Last nach; der Sollwert folgt dem nachgerechneten Bezug, und der liegt um den Aufschlag unter
/// dem, was die Suche mit Aufschlag gekauft hätte (Kern-Last − echte Last).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aufschlag_nicht_im_netz_sollwert() {
    let margin =
        json!({"eosReserveSocPct": 50, "eosReserveMode": "load_margin", "eosReserveWindows": [{"start": "02:00", "end": "04:00"}]});
    let (out, rows, kernel) = plan(margin, DAY0, 20.0).await;
    let added = floats(&kernel["problem"]["load_margin_wh"]);
    let load = floats(&kernel["problem"]["load_wh"]);
    let mut checked = 0;
    for rule in out.slots.iter().filter(|s| s["lever"] == json!("gridSetpointW")) {
        let slot = ((rule["ts"].as_f64().unwrap() as i64 - DAY0) / (HOUR / 4)) as usize;
        let row = &rows[slot];
        let get = |k: &str| row[k].as_f64().unwrap_or(0.0);
        let want = ((get("grid_consumption_energy_wh") - get("grid_feedin_energy_wh")) / 0.25).round();
        assert_eq!(rule["powerW"].as_f64().unwrap(), want, "Slot {slot}: Aufschlag {} Wh, Regel {rule}, Zeile {row}", added[slot]);
        if added[slot] > 0.0 && rule["planAction"] == json!("eos_grid_charge") {
            // Kern-Last mit Aufschlag, die Zeile ohne: der Unterschied ist genau der Aufschlag.
            assert!((load[slot] - added[slot] - 75.0).abs() < 1e-9, "Slot {slot}: {} − {}", load[slot], added[slot]);
            assert!(get("grid_consumption_energy_wh") <= 75.0 + 6000.0 * 0.25 + 1e-9, "Slot {slot}: Bezug über Last + Ladeleistung: {row}");
            checked += 1;
        }
    }
    assert!(checked > 0, "kein Netzladen im Fenster: {:?}", out.slots);
}

/// Ladestand der Lösung in Wh am Beginn von `slot`.
fn soc_wh(rows: &[Value], slot: usize) -> f64 {
    rows[slot]["battery1_soc_factor"].as_f64().unwrap() * 29400.0
}

/// Codex 20.12. R2 (P2): Liegt das Fenster in der PV-Zeit, rechnet der Plan den Aufschlag als Verbrauch. Die Ladereserve
/// der PV-Einspeiseregel (`chargeReserveW`) muss der Ladung entsprechen, die der Akku laut Plan wirklich aufnimmt, nicht um
/// den Aufschlag höher sein. Die Zeilen der Lösung zeigen die echte Last (300 W) ohne Aufschlag.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pv_ladereserve_ohne_aufschlag() {
    let margin =
        json!({"eosReserveSocPct": 80, "eosReserveMode": "load_margin", "eosReserveWindows": [{"start": "12:00", "end": "15:00"}]});
    let (out, rows, kernel) = plan_with(margin, DAY0, 20.0, forecasts_with(sunny), json!(null)).await;
    let added = floats(&kernel["problem"]["load_margin_wh"]);
    assert!(added[48..60].iter().all(|m| *m > 0.0), "{added:?}");
    let mut checked = 0;
    for rule in out.slots.iter().filter(|s| s["planAction"] == json!("eos_pv_export")) {
        let slot = ((rule["ts"].as_f64().unwrap() as i64 - DAY0) / (HOUR / 4)) as usize;
        let Some(reserve) = rule["chargeReserveW"].as_f64() else { continue };
        // Ladung laut Plan am Akku [W]: Zuwachs des Ladestands, durch den Ladewirkungsgrad (≤ 1) höchstens kleiner.
        let charged_w = (soc_wh(&rows, slot + 1) - soc_wh(&rows, slot)) / 0.25;
        assert!(charged_w <= reserve + 1.0 && charged_w >= 0.85 * reserve, "Slot {slot}: Reserve {reserve} W, Akku {charged_w} W");
        if added[slot] > 0.0 {
            checked += 1;
        }
    }
    assert!(checked > 0, "keine PV-Ladung im Fenster: {:?}", out.slots);
    for (slot, row) in rows.iter().enumerate() {
        assert!((row["load_energy_wh"].as_f64().unwrap() - 75.0).abs() < 1e-9, "Slot {slot}: Last {row}");
    }
}

/// Codex 20.12. R2 (P2): Die Kosten des Plans (`/api/eos/plan`) enthalten den Aufschlag nicht. Im Netzlade-Fenster
/// (02–04 Uhr) kauft der Plan Strom; je Zeile gilt Kosten = angezeigter Bezug × Preis.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plankosten_ohne_aufschlag() {
    let margin =
        json!({"eosReserveSocPct": 50, "eosReserveMode": "load_margin", "eosReserveWindows": [{"start": "02:00", "end": "04:00"}]});
    let (out, rows, kernel) = plan(margin, DAY0, 20.0).await;
    let added = floats(&kernel["problem"]["load_margin_wh"]);
    let shown = out.solution.as_ref().unwrap()["rows"].as_array().unwrap().clone();
    assert_eq!(shown.len(), rows.len());
    let mut bought = 0;
    for (slot, row) in shown.iter().enumerate() {
        let import = row["gridConsumptionWh"].as_f64().unwrap();
        let cost = row["costsAmt"].as_f64().unwrap();
        let price = row["priceCtKwh"].as_f64().unwrap() / 100.0 / 1000.0;
        assert!((cost - import * price).abs() < 1e-9, "Slot {slot}: Kosten {cost} € für {import} Wh zu {price} €/Wh");
        if added[slot] > 0.0 && import > 0.0 {
            bought += 1;
        }
    }
    assert!(bought > 0, "kein Bezug im Fenster");
    // Die Lösung zählt den Aufschlag nirgends: Bezug = echte Last + Netzladung − Akku, Kosten aus diesem Bezug.
    let total: f64 = rows.iter().map(|r| r["costs_amt"].as_f64().unwrap()).sum();
    let paid: f64 = shown.iter().map(|r| r["costsAmt"].as_f64().unwrap()).sum();
    assert!((total - paid).abs() < 1e-9, "{total} gegen {paid}");
}

/// Codex 20.12. R2 (P3): Ein planbares Gerät namens `dvhub-load-margin` verfälscht weder Bezug noch Netz-Sollwert. Die
/// Lösung hat keine Zusatzspalte `dvhub_load_margin_energy_wh` mehr, die mit `<Gerät>_energy_wh` zusammenfallen könnte
/// (DVhub stellt den Geräten `appl_` voran; über die Dienst-Schnittstelle direkt wäre der Name frei). Die Spalte des
/// Geräts trägt genau seinen Verbrauch, und der angezeigte Bezug ist der der Lösung.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn geraet_namens_dvhub_load_margin() {
    let margin =
        json!({"eosReserveSocPct": 50, "eosReserveMode": "load_margin", "eosReserveWindows": [{"start": "17:00", "end": "22:00"}]});
    let devices = json!([{"id": "dvhub-load-margin", "name": "Spüler", "schedulable": true, "kind": "deferrable",
                          "plan": {"energyWh": 900, "durationH": 2}, "endpoint": {"type": "mqtt_expose"}}]);
    let (out, rows, _) = plan_with(margin, DAY0, 20.0, forecasts(), devices).await;
    assert_eq!(out.native["appliance_ids"], json!(["appl_dvhub_load_margin"]));
    assert!(rows.iter().all(|r| r.get("dvhub_load_margin_energy_wh").is_none()), "Zusatzspalte: {}", rows[0]);
    let device: f64 = rows.iter().map(|r| r["appl_dvhub_load_margin_energy_wh"].as_f64().unwrap()).sum();
    assert!((device - 900.0).abs() < 1e-6, "Gerätespalte {device} Wh statt 900");
    let shown = out.solution.as_ref().unwrap()["rows"].as_array().unwrap().clone();
    for (slot, (row, shown)) in rows.iter().zip(&shown).enumerate() {
        let raw = row["grid_consumption_energy_wh"].as_f64().unwrap();
        assert_eq!(shown["gridConsumptionWh"].as_f64().unwrap(), raw, "Slot {slot}: {shown}");
    }
}

/// Codex 20.12. R3 (P2): Ohne Ausblick (keine Prognose über den Steuerhorizont) bewertet das Ziel das Netzladen gegen die
/// teuersten künftigen Stunden, die der Akku nicht deckt (`break_even_best` aus der Last). Die angezeigten Zielwert-Teile,
/// `total_eur` und `fitness_score` müssen aus einem Ziel über die echte Last kommen, nicht aus dem der Suche mit Aufschlag.
/// Vergleich: das Ziel neu gebaut aus der Kern-Eingabe ohne Aufschlag, bewertet am gefundenen Plan (aus `controls`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zielwert_ohne_aufschlag_ohne_ausblick() {
    use eos_ohmrakel::kernel::simulate::simulate;
    use eos_ohmrakel::objective::Objective;
    let margin =
        json!({"eosReserveSocPct": 50, "eosReserveMode": "load_margin", "eosReserveWindows": [{"start": "17:00", "end": "22:00"}]});
    let mut fc = forecasts();
    fc.prediction_hours = 24;
    let end = DAY0 + 24 * HOUR;
    fc.pv_w.retain(|(t, _)| *t < end);
    fc.load_w.retain(|(t, _)| *t < end);
    fc.price_eur_per_wh.retain(|(t, _)| *t < end);
    fc.feed_in_eur_per_wh.retain(|(t, _)| *t < end);
    let (out, _, kernel) = plan_with(margin, DAY0, 60.0, fc, json!(null)).await;
    let req = dvhub_optimizer::ohm_kernel::read_request(&kernel).map_err(|e| format!("{e:?}")).unwrap();
    assert!(req.problem.load_margin_wh.iter().any(|m| *m > 0.0));
    let mut plan = eos_ohmrakel::kernel::problem::Plan::idle(&req.problem);
    let controls = &out.native["controls"];
    plan.battery_grid_charge.data = floats(&controls["battery1_grid_charge"]);
    plan.battery_discharge_limit.data = floats(&controls["battery1_discharge_limit"]);
    plan.battery_pv_charge.data = floats(&controls["battery1_pv_charge"]);
    plan.battery_export.data = floats(&controls["battery1_export"]);
    let mut real = req.problem.clone();
    for (load, margin) in real.load_wh.iter_mut().zip(&req.problem.load_margin_wh) {
        *load -= margin;
    }
    real.load_margin_wh.clear();
    let objective = Objective::new(&real, Some(req.objective_settings.clone())).unwrap();
    let curve = objective.curve();
    assert!(curve.empty() || curve.clamp_at_zero, "ohne Ausblick: Nachlauf {}", kernel["problem"]["tail_load_wh"]);
    let want = objective.evaluate(&plan, &simulate(&real, &plan, 0, None, None).unwrap(), None);
    let search = Objective::new(&req.problem, Some(req.objective_settings.clone())).unwrap();
    let with_margin = search.evaluate(&plan, &simulate(&real, &plan, 0, None, None).unwrap(), None);
    assert!(
        (with_margin.ac_break_even_penalty_eur - want.ac_break_even_penalty_eur).abs() > 1e-6,
        "Fall trennt nicht: {} gegen {}",
        with_margin.ac_break_even_penalty_eur,
        want.ac_break_even_penalty_eur
    );
    let parts = &out.native["objective"];
    let got = |k: &str| parts[k].as_f64().unwrap();
    assert!((got("ac_break_even_penalty_eur") - want.ac_break_even_penalty_eur).abs() < 1e-9, "{parts} gegen {want:?}");
    assert!((got("total_eur") - want.total_eur).abs() < 1e-9, "{parts} gegen {want:?}");
}

//! OHM-Konfig-Abgleich: Aufgaben wie Node 84694cce (`testdata/vectors/ohm-sync-tasks.jsonl`, erzeugt mit
//! `testdata/gen-sync-tasks.mjs`), Peak-Shaving-Ziel vom Netz-Dienst (`GridHooks::peak_shaving_eos_target_w`),
//! Abgleich gegen die In-Prozess-Fassung und Port `EosConfigSync`.
#![allow(clippy::unwrap_used)]

use dvhub_core::{Ctx, FakeClock, Paths, Service};
use dvhub_optimizer::eos_config_sync::{OhmConfigSync, SyncInput, build_ohm_sync_tasks, last_tasks, peak_shaving_eos_target};
use dvhub_optimizer::eos_ohmrakel::{NODE_OHM_IMPORT_LIMIT_PENALTY, OHM_IMPORT_LIMIT_PENALTY};
use dvhub_optimizer::ohm_engine::OhmEngine;
use serde_json::{Value, json};
use std::sync::Arc;

const T0: i64 = 1_796_792_833_000; // 2026-12-09T05:07:13Z

fn ctx(cfg: Value) -> Ctx {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-p09s-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(T0)), Paths::for_tests(dir))
}

/// Zahlen wie JSON (8000 == 8000.0), sonst gleich.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64().unwrap().to_bits() == y.as_f64().unwrap().to_bits() || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        _ => a == b,
    }
}

fn vectors() -> Vec<Value> {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/vectors/ohm-sync-tasks.jsonl");
    std::fs::read_to_string(p).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn aufgaben_wie_node() {
    let vs = vectors();
    assert!(vs.len() >= 60);
    for (i, v) in vs.iter().enumerate() {
        let mut want = v["tasks"].clone();
        // A-P09-56: Laden und Entladen getrennt, Node gab für beides die Entladeleistung (hier nur positive Zahlen im Bestand).
        let w = |k: &str| v["cfg"]["optimizer"][k].as_f64().filter(|w| *w > 0.0);
        let charge = w("maxChargeW").or(w("maxDischargeW")).unwrap_or(5000.0);
        // A-P09-1: Strafe 100 statt 10 €/kWh.
        for t in want.as_array_mut().unwrap() {
            if t["section"] == "devices/grid_connection/import_limit_penalty_eur_per_kwh" {
                assert_eq!(t["body"], json!(NODE_OHM_IMPORT_LIMIT_PENALTY as i64));
                t["body"] = json!(OHM_IMPORT_LIMIT_PENALTY);
            }
            // Zusatz DVhub (18.12.2026): Akku-Profil mit Wirkungsgrad-Kurven über die Leistung (Form wie upstream generic-lfp,
            // höchster Wert = feste Zahl).
            if t["section"] == json!(format!("profile/battery/{}", dvhub_optimizer::eos_ohmrakel::OHM_BATTERY_PROFILE)) {
                for (key, shape) in [
                    ("charge_efficiency", &[(0.05, 0.975), (0.1, 0.975), (0.25, 0.97), (0.5, 0.96), (0.75, 0.95), (1.0, 0.94)][..]),
                    ("discharge_efficiency", &[(0.05, 0.975), (0.1, 0.975), (0.25, 0.97), (0.5, 0.96)][..]),
                ] {
                    let flat = t["body"][key]["efficiency"][0].as_f64().unwrap();
                    t["body"][key]["c_rate"] = json!(shape.iter().map(|p| p.0).collect::<Vec<f64>>());
                    t["body"][key]["efficiency"] =
                        json!(shape.iter().map(|p| (p.1 / 0.975 * flat * 1e6).round() / 1e6).collect::<Vec<f64>>());
                }
            }
            if t["section"] == json!(format!("profile/battery/{}", dvhub_optimizer::eos_ohmrakel::OHM_BATTERY_PROFILE)) {
                t["body"]["charge_limit_crate"]["values"] = json!([[charge, charge], [charge, charge]]);
            }
            if t["section"] == "devices/batteries" {
                t["body"]["battery1"]["profile_adjustment"]["max_charge_power_w"] = json!(charge);
            }
            // Abweichung (06-ohm-dienst P1-6): der Kern rechnet nur 900/3600 s, 1800 geht als 900 hinein.
            if t["section"] == "optimization/interval_sec" && t["body"] == json!(1800) {
                t["body"] = json!(900);
            }
        }
        // A-P09-59: Node verkaufte aus dem Akku auch ohne Erlaubnis; verglichen wird mit ihr.
        let mut cfg = v["cfg"].clone();
        cfg["optimizer"]["allowGridDischarge"] = json!(true);
        let cfg = &cfg;
        let target = v["peakTargetW"].as_f64().or_else(|| dvhub_control::peak_shaving::eos_peak_shaving_target_w(Some(cfg)));
        let mut held = None;
        let got = build_ohm_sync_tasks(
            &SyncInput {
                cfg,
                plan_cfg: cfg,
                state: &v["state"],
                now_ms: v["now"].as_f64().unwrap(),
                peak_shaving_target_w: target,
                grid_share_locked: v["gridShareLocked"].as_bool().unwrap(),
                inverter_curve: None,
                charge_curve: None,
                vehicles: v["vehicles"].as_array().map(Vec::as_slice),
                planning_min_soc: None,
                home_appliances: &[],
            },
            &mut held,
        );
        let got = Value::Array(got);
        if !same(&got, &want) {
            let (g, w) = (got.as_array().unwrap(), want.as_array().unwrap());
            let first = (0..g.len().max(w.len())).find(|k| g.get(*k).zip(w.get(*k)).is_none_or(|(a, b)| !same(a, b)));
            panic!(
                "Fall {i}: erste Abweichung {first:?}\nrust {}\nnode {}",
                first.and_then(|k| g.get(k)).unwrap_or(&Value::Null),
                first.and_then(|k| w.get(k)).unwrap_or(&Value::Null)
            );
        }
    }
}

/// PV-Ladegrenze (EOS v0.4.2, #1692): unter dem Schalter des gestreckten Ladens meldet der Abgleich dem Planer, dass der Akku eine Grenze
/// ausführen kann; der Nachschritt `pv_charge_stretch` geht nicht mehr mit. Ohne den Schalter bleibt alles wie in Node.
#[test]
fn pv_ladegrenze_unter_dem_schalter_des_streckens() {
    let v = &vectors()[0];
    let battery_of = |cfg: &Value| {
        let mut held = None;
        let tasks = build_ohm_sync_tasks(
            &SyncInput {
                cfg,
                plan_cfg: cfg,
                state: &v["state"],
                now_ms: v["now"].as_f64().unwrap(),
                peak_shaving_target_w: None,
                grid_share_locked: false,
                inverter_curve: None,
                charge_curve: None,
                vehicles: None,
                planning_min_soc: None,
                home_appliances: &[],
            },
            &mut held,
        );
        tasks.into_iter().find(|t| t["section"] == "devices/batteries").unwrap()["body"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .clone()
    };
    let mut cfg = v["cfg"].clone();
    cfg["manufacturer"] = json!("victron");
    cfg["feedInCap"] = json!({"mode": "watts", "watts": 6000});
    cfg["controlWrite"] = json!({"gridSetpointW": {"enabled": true}});
    cfg["optimizer"]["tariff"] = json!({"feedInMode": "fixed"});
    let with = battery_of(&cfg);
    assert_eq!(with["adapter_supports_pv_charge_limit"], json!(true), "{with}");
    assert!(with.get("pv_charge_stretch").is_none());
    cfg["controlWrite"] = json!({});
    assert!(battery_of(&cfg).get("adapter_supports_pv_charge_limit").is_none(), "ohne Netz-Sollwert keine Grenze");
}

/// Netz-Dienst mit angepasstem Peak-Shaving-Ziel (Node `ctx.peakShaving.eosTargetW`).
struct Peak(Option<f64>);
impl dvhub_core::ports::GridHooks for Peak {
    fn peak_shaving_eos_target_w(&self, _cfg: &Value) -> Option<f64> {
        self.0
    }
}

fn peak_cfg() -> Value {
    json!({
        "updateChannel": "dev",
        "optimizer": {"eosProxy": {"enabled": true}},
        "gridConnection": {"limitKw": 43.5},
        "peakShaving": {"enabled": true, "gridImportLimitW": 20000},
    })
}

#[test]
fn peak_shaving_ziel_kommt_vom_netz_dienst() {
    let cfg = peak_cfg();
    // Ohne Dienst: eingestelltes Ziel (Node `eosPeakShavingTargetW(cfg)`).
    let c = ctx(cfg.clone());
    let own = peak_shaving_eos_target(&c, &cfg);
    assert_eq!(own, dvhub_control::peak_shaving::eos_peak_shaving_target_w(Some(&cfg)));
    assert!(own.is_some_and(|w| w > 15_000.0), "{own:?}");
    // Mit Dienst: die angepasste, kleinere Grenze gewinnt (Node `ctx.peakShaving.eosTargetW(cfg)`).
    c.ports.grid_hooks.install(Arc::new(Peak(Some(12_000.0))));
    assert_eq!(peak_shaving_eos_target(&c, &cfg), Some(12_000.0));
    // Dienst ohne Ziel (`None`): wie ohne Dienst.
    c.ports.grid_hooks.install(Arc::new(Peak(None)));
    assert_eq!(peak_shaving_eos_target(&c, &cfg), own);
}

#[test]
fn abgleich_gibt_eos_die_grenze_des_netz_dienstes() {
    let cfg = peak_cfg();
    let c = ctx(cfg.clone());
    c.ports.grid_hooks.install(Arc::new(Peak(Some(12_000.0))));
    let engine = Arc::new(OhmEngine::new(T0));
    let s = OhmConfigSync::new(c.clone(), engine.clone());
    let r = s.run();
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(engine.effective_config()["devices"]["grid_connection"]["import_limit_w"], json!(12_000));
    // Zweiter Abgleich: nichts geändert, nichts geschrieben.
    let r2 = s.run();
    assert_eq!(r2["unchanged"], json!(r2["applied"].as_array().unwrap().len()));
    // Ziel ändert sich → neu geschrieben.
    c.ports.grid_hooks.install(Arc::new(Peak(Some(11_000.0))));
    let r3 = s.run();
    assert_eq!(r3["unchanged"].as_u64().unwrap() + 1, r3["applied"].as_array().unwrap().len() as u64);
    assert_eq!(engine.effective_config()["devices"]["grid_connection"]["import_limit_w"], json!(11_000));
    // Rücklesen passt zum Soll.
    assert_eq!(s.verify(None), Vec::<Value>::new());
}

#[test]
fn abgleich_ohne_eos_schreibt_nichts() {
    let c = ctx(json!({}));
    let engine = Arc::new(OhmEngine::new(T0));
    let r = OhmConfigSync::new(c, engine.clone()).run();
    assert_eq!(r["skipped"], json!("eosProxy.enabled=false"));
    assert!(engine.effective_config()["devices"]["batteries"].is_null());
}

#[tokio::test]
async fn port_eos_config_sync_steckt_nach_dem_start() {
    let c = ctx(peak_cfg());
    let svc = Arc::new(dvhub_optimizer::optimizer::OptimizerService::new());
    Arc::new(dvhub_optimizer::optimizer::OptimizerHandle(svc)).start(c.clone()).await.unwrap();
    let port = c.ports.eos_config_sync.get();
    assert!(port.available());
    let r = port.sync().await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert!(r["applied"].as_array().unwrap().iter().any(|s| s == "devices/grid_connection/import_limit_w"));
}

/// Port `inverter_curve` (`dvhub-history`, Node `ctx.inverterCurve.get()`): gesetzte Kurve.
struct Kurve(Value);
impl dvhub_core::ports::InverterCurveView for Kurve {
    fn get(&self) -> Option<Value> {
        Some(self.0.clone())
    }
}

/// Mit Wechselrichter-Nennleistung (ohne sie verwirft `eosEfficiencyCurveFields` jede Kurve).
fn kurven_cfg() -> Value {
    let mut c = peak_cfg();
    c["optimizer"]["inverterMaxPowerW"] = json!(10_000);
    c
}

fn kurve() -> Value {
    json!({"status": "ok", "pnomW": 10000, "referenceFrac": 0.15, "referenceEta": 0.95, "points": [[0.05, 0.9], [0.1, 0.95], [0.2, 0.96]]})
}

/// OHMRAKEL42 bekommt aus der Kurve den Bezugspunkt (`dc_to_ac_efficiency_reference_load_fraction`), ohne Kurve die
/// Vorgabe.
fn wr_kurve(engine: &OhmEngine) -> Value {
    let f = engine.effective_config()["devices"]["inverters"]["inverter1"]["dc_to_ac_efficiency_reference_load_fraction"].clone();
    if f == json!(dvhub_optimizer::eos_ohmrakel::DEFAULT_REFERENCE_FRACTION) { Value::Null } else { f }
}

#[test]
fn abgleich_schickt_die_gemessene_wr_kurve() {
    // Node `buildEosInverters(planCfg, {curve: effectiveInverterCurve(cfg, ctx.inverterCurve?.get?.())})`.
    let c = ctx(kurven_cfg());
    c.ports.inverter_curve.install(Arc::new(Kurve(kurve())));
    let engine = Arc::new(OhmEngine::new(T0));
    let r = OhmConfigSync::new(c, engine.clone()).run();
    assert_eq!(r["ok"], json!(true), "{r}");
    let k = wr_kurve(&engine);
    assert!(k.as_f64().is_some_and(|f| f > 0.0 && f <= 1.0), "Kurve fehlt: {k}");
}

#[test]
fn wr_kurve_nur_wenn_wirksam() {
    // `inverterEfficiencyAuto: false` oder Kurve nicht `ok` → keine Kurve (Node `effectiveInverterCurve` → null).
    let mut cfg = kurven_cfg();
    cfg["optimizer"]["inverterEfficiencyAuto"] = json!(false);
    let c = ctx(cfg);
    c.ports.inverter_curve.install(Arc::new(Kurve(kurve())));
    let engine = Arc::new(OhmEngine::new(T0));
    OhmConfigSync::new(c, engine.clone()).run();
    assert!(wr_kurve(&engine).is_null(), "{}", wr_kurve(&engine));
    let c = ctx(kurven_cfg());
    let mut k = kurve();
    k["status"] = json!("calibrating");
    c.ports.inverter_curve.install(Arc::new(Kurve(k)));
    let engine = Arc::new(OhmEngine::new(T0));
    OhmConfigSync::new(c, engine.clone()).run();
    assert!(wr_kurve(&engine).is_null());
}

/// Port mit beiden Kurven: Entladekurve (`get`) und gemessene Ladekurve (`charge_curve`).
struct Kurven(Option<Value>, Option<Value>);
impl dvhub_core::ports::InverterCurveView for Kurven {
    fn get(&self) -> Option<Value> {
        self.0.clone()
    }
    fn charge_curve(&self) -> Option<Value> {
        self.1.clone()
    }
}

fn lade_kurve() -> Value {
    json!({"status": "ok", "pnomW": 10000, "referenceFrac": 0.2, "referenceEta": 0.91, "points": [[0.05, 0.88], [0.2, 0.93], [0.9, 0.89]]})
}

/// Wechselrichter-Profil, das der Abgleich an OHMRAKEL schickt, und die Rückprüfung (leer = Soll und Ist passen).
fn abgleich_mit(cfg: Value, curves: Kurven) -> (Value, Value, Vec<Value>) {
    let c = ctx(cfg);
    c.ports.inverter_curve.install(Arc::new(curves));
    let engine = Arc::new(OhmEngine::new(T0));
    let sync = OhmConfigSync::new(c, engine);
    let r = sync.run();
    assert_eq!(r["ok"], json!(true), "{r}");
    let tasks = last_tasks(&sync);
    let body = |section: &str| tasks.iter().find(|t| t["section"] == json!(section)).map(|t| t["body"].clone()).unwrap_or(Value::Null);
    let profile = body("profile/inverter/dvhub-inverter");
    let device = body("devices/inverters");
    (profile, device, sync.verify(None))
}

#[test]
fn abgleich_schickt_die_gemessene_ladekurve() {
    let (profile, _, mismatches) = abgleich_mit(kurven_cfg(), Kurven(Some(kurve()), Some(lade_kurve())));
    assert_eq!(profile["ac_to_dc_efficiency"], json!({"load_fraction": [0.05, 0.2, 0.9], "efficiency": [0.88, 0.93, 0.89]}), "{profile}");
    // Die Entladeseite bleibt die gemessene Entladekurve.
    assert_eq!(profile["dc_to_ac_efficiency"]["efficiency"], json!([0.9, 0.95, 0.96]));
    assert!(mismatches.is_empty(), "Soll/Ist-Prüfung kennt das neue Feld: {mismatches:?}");
}

#[test]
fn ohne_fertige_ladekurve_spiegelt_die_entladekurve() {
    // Ladekurve noch nicht fertig (zu wenig Daten) → die fertige Entladekurve gilt auch fürs Laden.
    let mut unfertig = lade_kurve();
    unfertig["status"] = json!("insufficient_data");
    let (profile, device, mismatches) = abgleich_mit(kurven_cfg(), Kurven(Some(kurve()), Some(unfertig)));
    assert_eq!(profile["ac_to_dc_efficiency"], json!({"load_fraction": [0.05, 0.1, 0.2], "efficiency": [0.9, 0.95, 0.96]}), "{profile}");
    assert!(mismatches.is_empty(), "{mismatches:?}");
    let _ = device;
    // Ganz ohne Ladedatei (alte Installation) genauso.
    let (profile, _, _) = abgleich_mit(kurven_cfg(), Kurven(Some(kurve()), None));
    assert_eq!(profile["ac_to_dc_efficiency"]["efficiency"], json!([0.9, 0.95, 0.96]));
}

#[test]
fn ohne_jede_kurve_bleibt_das_laden_wie_bisher() {
    let (profile, _, mismatches) = abgleich_mit(kurven_cfg(), Kurven(None, None));
    assert_eq!(profile["ac_to_dc_efficiency"], json!({"load_fraction": [0, 1], "efficiency": [1.0, 1.0]}), "{profile}");
    assert!(mismatches.is_empty(), "{mismatches:?}");
    // Eine fertige Ladekurve gilt auch ohne Entladekurve.
    let (profile, _, _) = abgleich_mit(kurven_cfg(), Kurven(None, Some(lade_kurve())));
    assert_eq!(profile["ac_to_dc_efficiency"]["efficiency"], json!([0.88, 0.93, 0.89]));
}

/// Codex Sammel 20.12., P3: Eine beschädigte Ladekurven-Datei (gültige Punkte, aber `referenceEta` null, Text oder > 1) darf
/// nicht als feste Zahl an OHMRAKEL gehen (strenge Konfigurationsprüfung dort); es gilt die brauchbare Entladekurve.
#[test]
fn beschaedigte_bezugs_effizienz_der_ladekurve_faellt_zurueck() {
    for kaputt in [json!(null), json!("0,91"), json!(1.5), json!(0)] {
        let mut lade = lade_kurve();
        lade["referenceEta"] = kaputt.clone();
        let (profile, _, mismatches) = abgleich_mit(kurven_cfg(), Kurven(Some(kurve()), Some(lade)));
        assert_eq!(profile["ac_to_dc_efficiency"]["efficiency"], json!([0.9, 0.95, 0.96]), "{kaputt}: {profile}");
        assert!(mismatches.is_empty(), "{kaputt}: {mismatches:?}");
    }
}

/// Codex P2: Bleibt von der gemessenen Ladekurve bei der Planungsleistung des Wechselrichters nur ein Punkt, gilt die
/// gespiegelte Entladekurve statt der festen Zahl.
#[test]
fn unbrauchbare_ladekurve_faellt_auf_die_entladekurve_zurueck() {
    let mut cfg = kurven_cfg();
    cfg["optimizer"]["inverterMaxPowerW"] = json!(5_000); // Messung bei 10 kW: Lastanteile × 2
    let mut lade = lade_kurve();
    lade["points"] = json!([[0.05, 0.9], [0.6, 0.9], [0.9, 0.9]]); // 0,1 · 1,2 · 1,8 → nur ein Punkt bleibt
    let (profile, _, _) = abgleich_mit(cfg, Kurven(Some(kurve()), Some(lade)));
    assert_eq!(profile["ac_to_dc_efficiency"], json!({"load_fraction": [0.1, 0.2, 0.4], "efficiency": [0.9, 0.95, 0.96]}), "{profile}");
}

/// Codex P3: Eine beschädigte Ladekurve (Wirkungsgrad fehlt/ungültig) verdrängt die brauchbare Entladekurve nicht.
#[test]
fn beschaedigte_ladekurve_faellt_auf_die_entladekurve_zurueck() {
    let mut lade = lade_kurve();
    lade["points"] = json!([[0.05, null], [0.3, "x"], [0.9, 0.9]]);
    let (profile, _, _) = abgleich_mit(kurven_cfg(), Kurven(Some(kurve()), Some(lade)));
    assert_eq!(profile["ac_to_dc_efficiency"], json!({"load_fraction": [0.05, 0.1, 0.2], "efficiency": [0.9, 0.95, 0.96]}), "{profile}");
}

#[test]
fn wirkungsgrad_automatik_aus_schaltet_beide_kurven_ab() {
    let mut cfg = kurven_cfg();
    cfg["optimizer"]["inverterEfficiencyAuto"] = json!(false);
    let (profile, _, mismatches) = abgleich_mit(cfg, Kurven(Some(kurve()), Some(lade_kurve())));
    assert_eq!(profile["ac_to_dc_efficiency"], json!({"load_fraction": [0, 1], "efficiency": [1.0, 1.0]}), "{profile}");
    assert_eq!(profile["dc_to_ac_efficiency"]["efficiency"], json!([1.0, 1.0]));
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

/// Akku-Profil und Rückprüfung eines Abgleichs.
fn akku_profil(cfg: Value) -> (Value, Vec<Value>) {
    let c = ctx(cfg);
    let engine = Arc::new(OhmEngine::new(T0));
    let sync = OhmConfigSync::new(c, engine);
    let r = sync.run();
    assert_eq!(r["ok"], json!(true), "{r}");
    let tasks = last_tasks(&sync);
    let profile = tasks
        .iter()
        .find(|t| t["section"] == json!(format!("profile/battery/{}", dvhub_optimizer::eos_ohmrakel::OHM_BATTERY_PROFILE)))
        .map(|t| t["body"].clone())
        .unwrap();
    (profile, sync.verify(None))
}

fn nahe(a: &Value, want: &[f64]) {
    let got: Vec<f64> = a.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
    assert_eq!(got.len(), want.len(), "{got:?}");
    for (g, w) in got.iter().zip(want) {
        assert!((g - w).abs() < 1e-6, "{got:?} != {want:?}");
    }
}

#[test]
fn akku_bekommt_lade_und_entladekurve_ueber_die_leistung() {
    // Vorlage upstream `generic-lfp` (Wirkungsgrad je C-Rate); die feste Rundlauf-Zahl skaliert sie, ihr Wurzelwert
    // (0,9 → 0,9487) ist der höchste Wert beider Kurven. Der Wandleranteil steht nur in der Wechselrichterkurve.
    let mut cfg = kurven_cfg();
    cfg["optimizer"]["roundTripEfficiency"] = json!(0.9);
    cfg["optimizer"]["batteryCapacityWh"] = json!(77_000);
    cfg["optimizer"]["maxChargeW"] = json!(24_000);
    let (profile, mismatches) = akku_profil(cfg);
    let eff = 0.9_f64.sqrt();
    let k = eff / 0.975;
    nahe(&profile["charge_efficiency"]["c_rate"], &[0.05, 0.1, 0.25, 0.5, 0.75, 1.0]);
    nahe(&profile["charge_efficiency"]["efficiency"], &[0.975 * k, 0.975 * k, 0.97 * k, 0.96 * k, 0.95 * k, 0.94 * k]);
    nahe(&profile["discharge_efficiency"]["c_rate"], &[0.05, 0.1, 0.25, 0.5]);
    nahe(&profile["discharge_efficiency"]["efficiency"], &[0.975 * k, 0.975 * k, 0.97 * k, 0.96 * k]);
    assert!(mismatches.is_empty(), "Soll/Ist kennt die Akku-Kurven: {mismatches:?}");
}

#[test]
fn akku_ohne_gueltige_rundlauf_zahl_nimmt_die_vorgabe_als_hoechsten_wert() {
    let mut cfg = kurven_cfg();
    cfg["optimizer"]["roundTripEfficiency"] = json!(5);
    let (profile, mismatches) = akku_profil(cfg);
    let top = profile["charge_efficiency"]["efficiency"][0].as_f64().unwrap();
    assert!((top - 0.94).abs() < 1e-9, "{profile}");
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

/// S13-8 (Node `sync()` Z. 798–836, `testdata/gen-sync-appliances.mjs`): planbare Geräte gehen als `home_appliances`
/// an OHMRAKEL42 (nur ganze Wh), ohne Geräte `0` und `{}`; die Zuordnung eosId → Geräte-ID steht im Optimierer-Zustand.
/// Die Geräteliste kommt über den echten Port `device_bridge_io` (`dvhub-devices`). Rot davor: immer `0` und `{}`.
#[test]
fn haushaltsgeraete_wie_node() {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/vectors/ohm-sync-appliances.jsonl");
    let rows: Vec<Value> = std::fs::read_to_string(p).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert!(rows.len() >= 60);
    let mut with_devices = 0;
    for (i, v) in rows.iter().enumerate() {
        let mut cfg = v["cfg"].clone();
        cfg["optimizer"] = json!({"eosProxy": {"enabled": true}});
        let ctx = ctx(cfg);
        ctx.ports.device_bridge_io.install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())));
        let sync = OhmConfigSync::new(ctx.clone(), Arc::new(OhmEngine::new(T0)));
        sync.run();
        let tasks = dvhub_optimizer::eos_config_sync::last_tasks(&sync);
        let got: Vec<&Value> = tasks.iter().filter(|t| t["section"].as_str().is_some_and(|s| s.ends_with("home_appliances"))).collect();
        let want = v["ohm"].as_array().unwrap();
        assert_eq!(got.len(), 2, "Fall {i}");
        for (g, w) in got.iter().zip(want) {
            assert!(same(g, w), "Fall {i}\nrust {g}\nnode {w}");
        }
        assert!(same(&sync.appliance_id_map().unwrap(), &v["idMap"]), "Fall {i}: Zuordnung");
        with_devices += usize::from(v["idMap"].as_object().is_some_and(|m| !m.is_empty()));
    }
    assert!(with_devices >= 20, "{with_devices}");
}

/// dvhub#34 (Codex P2): ein Abgleich über den Port (Wache beim Anstecken von Auto 2) legt Anmeldung und Ziele der weiteren Autos
/// gleich in die Scheibe `optimizer` – der danach angestoßene Lauf wählt seinen Horizont schon mit dem angemeldeten Auto.
/// Vorher erst beim nächsten Lauf (`mirror_ev` in `prepare`). Ohne `evCars` bleibt der Schlüssel weg.
#[tokio::test]
async fn port_abgleich_spiegelt_die_weiteren_autos_sofort() {
    let mut cfg = peak_cfg();
    cfg["optimizer"]["eosOptimizeEv"] = json!(true);
    cfg["optimizer"]["evCars"] = json!([{"loadpoint": 2}]);
    let c = ctx(cfg);
    let _ev = dvhub_ev::services(&c);
    let svc = Arc::new(dvhub_optimizer::optimizer::OptimizerService::new());
    Arc::new(dvhub_optimizer::optimizer::OptimizerHandle(svc)).start(c.clone()).await.unwrap();
    let st = c.state.get(dvhub_core::Slice::Optimizer);
    assert!(st.get("eosEvCars").is_none(), "vor dem Abgleich noch nichts: {st}");
    let r = c.ports.eos_config_sync.get().sync().await;
    assert_eq!(r["ok"], json!(true), "{r}");
    let st = c.state.get(dvhub_core::Slice::Optimizer);
    assert!(st["eosEvCars"]["ev22"]["decision"].is_object(), "Anmeldung von Auto 2 gleich nach dem Abgleich: {st}");

    let c = ctx(peak_cfg());
    let svc = Arc::new(dvhub_optimizer::optimizer::OptimizerService::new());
    Arc::new(dvhub_optimizer::optimizer::OptimizerHandle(svc)).start(c.clone()).await.unwrap();
    let _ = c.ports.eos_config_sync.get().sync().await;
    assert!(c.state.get(dvhub_core::Slice::Optimizer).get("eosEvCars").is_none(), "ein Auto: kein Schlüssel");
}

/// Das Glätten des Netzladens ist entfernt (die Kurven machen es überflüssig): Eine alte Konfiguration mit
/// `eosChargeEqualizeCtKwh` lädt weiter, das Feld wird ignoriert und geht nicht mehr an OHMRAKEL.
#[test]
fn altes_glaetten_feld_wird_ignoriert() {
    let mut cfg = kurven_cfg();
    cfg["optimizer"]["eosChargeEqualizeCtKwh"] = json!(0.5);
    cfg["optimizer"]["allowGridCharge"] = json!(true);
    let c = ctx(cfg);
    let engine = Arc::new(OhmEngine::new(T0));
    let sync = OhmConfigSync::new(c, engine);
    let r = sync.run();
    assert_eq!(r["ok"], json!(true), "{r}");
    let text = serde_json::to_string(&last_tasks(&sync)).unwrap();
    assert!(!text.contains("equalize"), "{text}");
}

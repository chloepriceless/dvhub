//! H-9 (Christin 17./20.11.2026): ein gefundener Modus 2 ohne Besitz wird mit DVhubs eigenem Befehl übernommen
//! (nur 13052/13051, nie 13050). Port der Ein-WR- und Not-Halt-Fälle aus Node
//! `test/sungrow-h9-modus2-uebernehmen.test.js` @84694cce, Writes durch das echte Tor.

mod common;
use common::*;
use dvhub_sungrow::log::Level;
use serde_json::{Value, json};

const FORCED: u16 = 2;
const SELF: u16 = 0;
const STOP: u16 = 0xcc;
const DISCHARGE: u16 = 0xbb;
const CHARGE: u16 = 0xaa;

/// Node `rig({ holding, statePath })`: ein WR, Forced, kein zweiter WR.
fn rig_h9(holding: &[(u16, u16)], state_path: Option<std::path::PathBuf>) -> Rig {
    let cfg =
        load_sungrow_config(json!({ "gridPositiveMeans": "grid_import", "sungrow": { "controlMode": "forced", "heartbeatTimeoutS": 30 } }));
    let state = json!({
        "victron": { "errors": {}, "fieldUpdatedAt": { "batteryPowerW": T0, "pvPowerW": T0, "selfConsumptionW": T0 }, "device": sungrow_device(json!({})), "batteryPowerW": -500, "pvPowerW": 0, "selfConsumptionW": 500 },
        "meter": { "ok": true, "updatedAt": T0, "grid_total_w": 0 }, "ctrl": {},
    });
    let mut img = sungrow_image();
    for (a, v) in holding {
        img.holding.insert(*a, *v);
    }
    build_with(cfg, state, None, img, false, move |d| d.state_path = state_path.clone())
}

fn telemetry(r: &Rig, grid: f64, batt: f64, pv: f64, load: f64) {
    tel(r, grid, batt, load, pv, None, None);
}

fn found3000() -> [(u16, u16); 3] {
    [(MODE, FORCED), (CMD, DISCHARGE), (POWER, 3000)]
}

fn adoption_only(r: &Rig) {
    for w in r.bus.log() {
        assert!(
            w.starts_with(&format!("M:{CMD}=")) || w.starts_with(&format!("M:{POWER}=")),
            "Übernahme schreibt nur 13051/13052, nicht {w}"
        );
    }
}

fn owns(r: &Rig) -> Value {
    r.ems.last_status()["owns"].clone()
}

#[tokio::test]
async fn master_fremder_modus2_uebernahme_mit_eigenem_befehl() {
    let dir = std::env::temp_dir().join(format!("dvhub-p07-h9-{}", uniq()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let sp = dir.join("sungrow_ems_state.json");
    let r = rig_h9(&found3000(), Some(sp.clone()));
    let res = setpoint(&r, -5000.0, "rule:abend").await;
    assert_eq!(res["ok"], true, "{res}");
    assert_ne!(res["error"], "sungrow_foreign_ems_mode");
    assert_eq!(r.bus.log(), vec![format!("M:{POWER}=4000"), format!("M:{CMD}={DISCHARGE}")]);
    adoption_only(&r);
    assert_eq!(dev_regs(&r, MASTER_HOST), (FORCED, DISCHARGE, 4000));
    assert_eq!(owns(&r), true);
    assert_eq!(r.ems.last_status()["ownMode"], FORCED);
    let m: Value = serde_json::from_str(&std::fs::read_to_string(&sp).expect("Merker")).expect("JSON");
    assert_eq!(m["ownMode"], FORCED);
    let lmw = r.ems.debug_state().await["lastMasterWrite"].clone();
    assert_eq!(lmw, json!({ "mode": FORCED, "cmd": DISCHARGE, "powerW": 4000 }));
    let adopted = log_data(&r, "sungrow_ems_forced_adopted");
    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0].1, Level::Warn);
    assert_eq!(adopted[0].0["found"], json!({ "mode": FORCED, "cmd": DISCHARGE, "powerW": 3000 }));
    assert_eq!(adopted[0].0["written"], json!({ "command": "discharge", "powerW": 4000 }));
    assert_eq!(adopted[0].0["side"], "master");
    assert!(log_data(&r, "sungrow_ems_foreign_mode").is_empty());

    let n = r.bus.log().len();
    r.clock.advance(6000);
    telemetry(&r, -2000.0, -4000.0, 0.0, 500.0);
    let next = setpoint(&r, -3000.0, "rule:abend").await;
    assert_eq!(next["ok"], true, "{next}");
    assert!(r.bus.log().len() > n, "regelt weiter");
    assert!(!wire_since(&r, n).iter().any(|w| w.starts_with(&format!("M:{MODE}="))), "kein Moduswechsel");
    assert_eq!(dev_regs(&r, MASTER_HOST).0, FORCED);
    assert_eq!(log_data(&r, "sungrow_ems_forced_adopted").len(), 1, "nur einmal übernommen");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn kein_blindes_fortfuehren_auch_nahe_oder_gleich_ein_write() {
    let near = rig_h9(&[(MODE, FORCED), (CMD, DISCHARGE), (POWER, 3950)], None);
    assert_eq!(setpoint(&near, -5000.0, "rule:abend").await["ok"], true);
    assert_eq!(near.bus.log(), vec![format!("M:{POWER}=4000"), format!("M:{CMD}={DISCHARGE}")]);
    assert_eq!(dev_regs(&near, MASTER_HOST).2, 4000);
    assert_eq!(owns(&near), true);

    let same = rig_h9(&[(MODE, FORCED), (CMD, DISCHARGE), (POWER, 4000)], None);
    assert_eq!(setpoint(&same, -5000.0, "rule:abend").await["ok"], true);
    assert_eq!(same.bus.log(), vec![format!("M:{POWER}=4000"), format!("M:{CMD}={DISCHARGE}")]);
    assert_eq!(owns(&same), true);

    let stop = rig_h9(&[(MODE, FORCED), (CMD, STOP), (POWER, 1234)], None);
    telemetry(&stop, 0.0, 0.0, 0.0, 0.0);
    assert_eq!(setpoint(&stop, 0.0, "rule:test").await["ok"], true);
    assert_eq!(stop.bus.log(), vec![format!("M:{CMD}={STOP}")]);
    assert_eq!(owns(&stop), true);
    for r in [&near, &same, &stop] {
        adoption_only(r);
    }
}

#[tokio::test]
async fn nach_uebernahme_nimmt_not_halt_einmal_zurueck_h7_bleibt() {
    let r = rig_h9(&found3000(), None);
    assert_eq!(setpoint(&r, -5000.0, "rule:abend").await["ok"], true);
    assert_eq!(owns(&r), true);
    let n = r.bus.log().len();
    r.env.set_state(&["ctrl", "discretionaryWritesPaused"], json!(true));
    r.env.set_state(&["ctrl", "pausedAt"], json!(31));
    assert_eq!(r.ems.emergency_stop().await["ok"], true);
    assert_eq!(wire_since(&r, n), vec![format!("M:{CMD}={STOP}"), format!("M:{MODE}={SELF}")]);
    assert_eq!(owns(&r), false);
    r.bus.with(MASTER_HOST, |d| {
        d.image.holding.insert(MODE, FORCED);
        d.image.holding.insert(CMD, CHARGE);
    });
    let n = r.bus.log().len();
    r.clock.advance(10_000);
    r.ems.tick().await;
    assert_eq!(setpoint(&r, -5000.0, "rule:abend").await["blocked"], true);
    assert_eq!(r.ems.emergency_stop().await["reason"], "already_done");
    assert!(wire_since(&r, n).is_empty(), "im Not-Halt keine Übernahme");
    let rel = r.ems.force_release("manual_release", None).await;
    assert_eq!(rel["ok"], true, "{rel}");
    assert_eq!(wire_since(&r, n), vec![format!("M:{CMD}={STOP}"), format!("M:{MODE}={SELF}")]);
}

#[tokio::test]
async fn im_not_halt_kein_uebernehmen_nur_h7() {
    let r = rig_h9(&found3000(), None);
    r.env.set_state(&["ctrl", "discretionaryWritesPaused"], json!(true));
    r.env.set_state(&["ctrl", "pausedAt"], json!(41));
    assert_eq!(setpoint(&r, -5000.0, "rule:abend").await["blocked"], true);
    r.ems.tick().await;
    assert_eq!(r.ems.emergency_stop().await["reason"], "not_owned");
    assert!(r.bus.log().is_empty());
    assert_ne!(owns(&r), true);
    let rel = r.ems.force_release("manual_release", None).await;
    assert_eq!(rel["ok"], true, "{rel}");
    assert_eq!(r.bus.log(), vec![format!("M:{CMD}={STOP}"), format!("M:{MODE}={SELF}")]);
}

#[tokio::test]
async fn not_halt_waehrend_des_lesens_kein_write_kein_besitz() {
    let r = rig_h9(&found3000(), None);
    let env = r.env.clone();
    r.bus.with(MASTER_HOST, move |d| {
        d.on_read = Some(Box::new(move |fc, _| {
            if fc == 3 {
                env.set_state(&["ctrl", "discretionaryWritesPaused"], json!(true));
            }
            None
        }))
    });
    setpoint(&r, -5000.0, "rule:abend").await;
    assert!(r.bus.log().is_empty());
    assert_ne!(owns(&r), true);
    r.env.set_state(&["ctrl", "pausedAt"], json!(51));
    assert_eq!(r.ems.emergency_stop().await["reason"], "not_owned");
    assert!(r.bus.log().is_empty());
}

#[tokio::test]
async fn lese_modus_gesperrter_write_beansprucht_keinen_besitz() {
    let cfg =
        load_sungrow_config(json!({ "gridPositiveMeans": "grid_import", "sungrow": { "controlMode": "forced", "heartbeatTimeoutS": 30 } }));
    for holding in [found3000().to_vec(), Vec::new()] {
        let dir = std::env::temp_dir().join(format!("dvhub-p07-h9ro-{}", uniq()));
        std::fs::create_dir_all(&dir).expect("Ordner");
        let sp = dir.join("sungrow_ems_state.json");
        let state = json!({
            "victron": { "errors": {}, "fieldUpdatedAt": { "batteryPowerW": T0, "pvPowerW": T0, "selfConsumptionW": T0 }, "device": sungrow_device(json!({})), "batteryPowerW": -500, "pvPowerW": 0, "selfConsumptionW": 500 },
            "meter": { "ok": true, "updatedAt": T0, "grid_total_w": 0 }, "ctrl": {},
        });
        let mut img = sungrow_image();
        for (a, v) in &holding {
            img.holding.insert(*a, *v);
        }
        let p = sp.clone();
        let r = build_with(cfg.clone(), state, None, img, true, move |d| d.state_path = Some(p.clone()));
        let res = setpoint(&r, -5000.0, "rule:abend").await;
        assert_eq!(res["ok"], false, "{res}");
        assert!(r.bus.log().is_empty(), "nichts am Draht");
        assert_eq!(owns(&r), false, "kein Besitz ohne Write");
        assert!(!sp.exists(), "kein Merker auf der Platte");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

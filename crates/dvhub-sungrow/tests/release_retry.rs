//! „Sungrow freigeben“ mit Wiederholung (H-7, Option A, M14-Backoff) – Port von Node
//! `test/sungrow-release-retry.test.js` @84694cce. Writes laufen durch das echte Rust-Tor (Roh-Register-Weg).

mod common;
use common::*;
use dvhub_gate::SinkError;
use dvhub_sungrow::log::Level;
use serde_json::{Value, json};
use std::time::Duration;

const FIVE_MIN: i64 = 5 * 60_000;
const SELF: u16 = 0;
const FORCED: u16 = 2;
const EXTERNAL: u16 = 3;
const VPP: u16 = 4;
const STOP: u16 = 0xcc;
const DISCHARGE: u16 = 0xbb;
const CHARGE: u16 = 0xaa;

fn rel() -> Vec<String> {
    vec![format!("M:{CMD}={STOP}"), format!("M:{MODE}={SELF}")]
}

struct R {
    r: Rig,
    master_path: std::path::PathBuf,
}

impl std::ops::Deref for R {
    type Target = Rig;
    fn deref(&self) -> &Rig {
        &self.r
    }
}

/// Node `rig({ split, controlMode, masterHolding })` aus sungrow-release-retry.test.js.
fn rig_r(split: bool, control_mode: &str, master_holding: &[(u16, u16)]) -> R {
    let mut sungrow = json!({ "controlMode": control_mode, "heartbeatTimeoutS": 30 });
    if split {
        sungrow["secondInverter"] = json!({ "host": SLAVE_HOST, "aggregateTelemetry": true, "control": "split", "maxChargeW": 5000, "maxDischargeW": 5000, "batteryCapacityWh": 5000 });
    }
    let mut persisted = json!({ "gridPositiveMeans": "grid_import", "sungrow": sungrow });
    if split {
        persisted["optimizer"] =
            json!({ "maxChargeW": 5000, "maxDischargeW": 5000, "batteryCapacityWh": 10000, "hardFloorSocPct": 10, "maxSocPct": 100 });
    }
    let cfg = load_sungrow_config(persisted);
    let bdc = if split || control_mode == "external" { 10000 } else { 3000 };
    let mut victron = json!({
        "errors": {}, "fieldUpdatedAt": { "batteryPowerW": T0, "pvPowerW": T0, "selfConsumptionW": T0 },
        "device": sungrow_device(json!({ "bdcRatedW": bdc })),
        "batteryPowerW": if split { -3000 } else { -500 }, "pvPowerW": 0, "selfConsumptionW": 500,
    });
    if split {
        victron["soc"] = json!(50);
        victron["sungrowMasterSocPct"] = json!(80);
    }
    let mut state =
        json!({ "victron": victron, "meter": { "ok": true, "updatedAt": T0, "grid_total_w": if split { -3000 } else { 0 } }, "ctrl": {} });
    if split {
        state["sungrowSecond"] =
            json!({ "online": true, "updatedAt": T0, "socPct": 20, "batteryPowerW": 0, "pvPowerW": 0, "bdcRatedW": 10000 });
    }
    let mut img = sungrow_image();
    for (a, v) in master_holding {
        img.holding.insert(*a, *v);
    }
    let dir = std::env::temp_dir().join(format!("dvhub-p07-retry-{}", uniq()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let master_path = dir.join("sungrow_ems_state.json");
    let slave_path = dir.join("sungrow_ems_slave_state.json");
    let mp = master_path.clone();
    let r = build_with(cfg, state, split.then(sungrow_image), img, false, move |d| {
        d.mono_origin = d.mono_origin.checked_sub(Duration::from_millis(T0 as u64)).unwrap_or(d.mono_origin);
        d.state_path = Some(if d.is_slave { slave_path.clone() } else { mp.clone() });
    });
    R { r, master_path }
}

fn rig_single() -> R {
    rig_r(false, "forced", &[])
}

/// Node `advance(ms)`: Uhr weiter, Messwerte frisch.
fn advance(r: &Rig, ms: i64) {
    r.clock.advance(ms);
    let t = dvhub_core::Clock::now_ms(&r.clock);
    for f in ["batteryPowerW", "pvPowerW", "selfConsumptionW"] {
        r.env.set_state(&["victron", "fieldUpdatedAt", f], json!(t));
    }
    r.env.set_state(&["meter", "updatedAt"], json!(t));
    if r.env.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get("sungrowSecond").is_some() {
        r.env.set_state(&["sungrowSecond", "updatedAt"], json!(t));
    }
}

fn fail_w(r: &Rig, host: &str, addr: u16, e: SinkError) {
    r.bus.with(host, |d| {
        d.fail_write.insert(addr, e);
    });
}

fn timeout() -> SinkError {
    SinkError::Unknown("modbus timeout".into())
}

fn clear(r: &Rig) {
    for h in [MASTER_HOST, SLAVE_HOST] {
        if r.bus.has(h) {
            r.bus.with(h, |d| {
                d.fail_write.clear();
                d.exception_then_apply_at = None;
                d.on_read = None;
            });
        }
    }
}

fn set_reg(r: &Rig, host: &str, addr: u16, v: u16) {
    r.bus.with(host, |d| {
        d.image.holding.insert(addr, v);
    });
}

fn owned_marker(p: &std::path::Path) -> bool {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["ownMode"].as_f64())
        .is_some_and(|m| m == 2.0)
}

fn logs_of(r: &Rig, event: &str) -> Vec<(Value, Level)> {
    log_data(r, event)
}

fn abandoned(r: &Rig, side: &str) -> Vec<Value> {
    logs_of(r, "sungrow_ems_release_abandoned").into_iter().map(|(d, _)| d).filter(|d| d["side"] == side).collect()
}

/// H-8: nur EMS-Register (Modus, Befehl, Leistung, Herzschlag) werden geschrieben.
fn assert_only_ems_registers(r: &Rig) {
    for w in r.bus.log() {
        let addr: u16 = w.split(':').nth(1).and_then(|x| x.split('=').next()).and_then(|x| x.parse().ok()).unwrap_or(0);
        assert!([MODE, CMD, POWER, HB].contains(&addr), "H-8: unerwarteter Write {w}");
    }
}

async fn owns(r: &Rig) -> bool {
    r.ems.debug_state().await["owns"] == true
}
async fn slave_owns(r: &Rig) -> bool {
    r.slave.as_ref().expect("Slave").debug_state().await["owns"] == true
}
async fn release(r: &Rig) -> Value {
    r.ems.status().await["release"].clone()
}

#[tokio::test]
async fn gescheiterte_freigabe_bleibt_stehen_naechster_takt_wiederholt() {
    let r = rig_single();
    assert_eq!(setpoint(&r, -6000.0, "rule:abend").await["ok"], true);
    assert_eq!(dev_regs(&r, MASTER_HOST), (FORCED, DISCHARGE, 3000));
    fail_w(&r, MASTER_HOST, CMD, timeout());
    let out = r.ems.force_release("manual_release", None).await;
    clear(&r);
    assert_eq!(out["ok"], false);
    assert_eq!(out["pending"], true);
    assert!(out["error"].as_str().unwrap_or("").contains("modbus timeout"), "{out}");
    let l = logs_of(&r, "sungrow_ems_manual_release");
    assert_eq!(l[0].1, Level::Warn);
    assert!(l[0].0["text"].as_str().unwrap_or("").contains("Freigabe gescheitert, wird wiederholt"));
    assert!(owns(&r).await);
    assert_eq!(r.ems.debug_state().await["ownMode"], 2);
    assert!(owned_marker(&r.master_path));
    let st = release(&r).await;
    assert_eq!(st["pending"], true);
    assert_eq!(st["attempts"], 1);

    let n = r.bus.log().len();
    let sp = setpoint(&r, -1000.0, "rule:abend").await;
    assert_eq!(sp["ok"], false);
    assert_eq!(sp["error"], "sungrow_release_pending");
    assert_eq!(r.bus.log().len(), n, "keine Regel-Writes während die Freigabe aussteht");
    assert!(logs_of(&r, "sungrow_ems_foreign_mode").is_empty());

    advance(&r, 5000);
    r.ems.tick().await;
    assert_eq!(wire_since(&r, n), rel());
    assert_eq!(dev_regs(&r, MASTER_HOST), (SELF, STOP, 3000));
    assert!(!owns(&r).await);
    assert_eq!(r.ems.debug_state().await["target"], Value::Null);
    assert!(!owned_marker(&r.master_path));
    let done = logs_of(&r, "sungrow_ems_release_done");
    assert_eq!(done[0].0["attempts"], 2);
    assert_eq!(release(&r).await["pending"], false);
    let ev = r.events.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let ok: Vec<&String> = ev.iter().filter(|e| e.ends_with(":ok")).collect();
    assert!(ok[ok.len() - 2..].iter().all(|e| e.contains(":manualForceRelease:")), "{ok:?}");
    assert_only_ems_registers(&r);
}

#[tokio::test]
async fn backoff_nach_drei_fehlschlaegen_fuenf_minuten_knopf_umgeht() {
    let r = rig_single();
    setpoint(&r, -6000.0, "rule:abend").await;
    fail_w(&r, MASTER_HOST, CMD, timeout());
    r.ems.force_release("manual_release", None).await;
    advance(&r, 5000);
    r.ems.tick().await;
    advance(&r, 5000);
    r.ems.tick().await;
    assert_eq!(release(&r).await["attempts"], 3);
    assert_eq!(release(&r).await["retryAt"], json!(dvhub_core::Clock::now_ms(&r.clock) + FIVE_MIN));
    let n = r.bus.log().len();
    advance(&r, 5000);
    r.ems.tick().await;
    advance(&r, FIVE_MIN - 10000);
    r.ems.tick().await;
    assert_eq!(r.bus.log().len(), n, "im Backoff-Fenster kein Write");
    advance(&r, 5000);
    r.ems.tick().await;
    assert_eq!(wire_since(&r, n), vec![format!("M:{CMD}={STOP}")]);
    for _ in 0..6 {
        advance(&r, FIVE_MIN);
        r.ems.tick().await;
    }
    assert_eq!(release(&r).await["attempts"], 10);
    assert_eq!(release(&r).await["pending"], true);
    assert!(wire_since(&r, n).iter().all(|w| w.starts_with(&format!("M:{CMD}="))), "nur die Freigabe-Abfolge");
    clear(&r);
    let k = r.bus.log().len();
    assert_eq!(r.ems.force_release("manual_release", None).await["ok"], true);
    assert_eq!(wire_since(&r, k), rel());
    assert_eq!(release(&r).await["pending"], false);
    assert_eq!(logs_of(&r, "sungrow_ems_release_done").last().map(|x| x.0["attempts"].clone()), Some(json!(11)));
    assert_only_ems_registers(&r);
}

#[tokio::test]
async fn halb_angekommene_freigabe_wird_vollendet() {
    let r = rig_single();
    setpoint(&r, -6000.0, "rule:abend").await;
    fail_w(&r, MASTER_HOST, MODE, timeout());
    assert_eq!(r.ems.force_release("manual_release", None).await["ok"], false);
    clear(&r);
    assert_eq!(dev_regs(&r, MASTER_HOST), (FORCED, STOP, 3000));
    let n = r.bus.log().len();
    advance(&r, 5000);
    r.ems.tick().await;
    assert_eq!(wire_since(&r, n), rel());
    assert_eq!(dev_regs(&r, MASTER_HOST).0, SELF);
    assert!(!owns(&r).await);
}

#[tokio::test]
async fn m14_ausnahme_aber_uebernommen_gilt_als_erledigt() {
    let r = rig_single();
    setpoint(&r, -6000.0, "rule:abend").await;
    r.bus.with(MASTER_HOST, |d| d.exception_then_apply_at = Some(MODE));
    let out = r.ems.force_release("manual_release", None).await;
    clear(&r);
    assert_eq!(out["ok"], true, "{out}");
    assert_ne!(release(&r).await["pending"], true);
    assert!(!owns(&r).await);
    assert!(!logs_of(&r, "sungrow_ems_release_already_set").is_empty());

    let r2 = rig_single();
    setpoint(&r2, -6000.0, "rule:abend").await;
    fail_w(&r2, MASTER_HOST, MODE, SinkError::ModbusException(4));
    let out2 = r2.ems.force_release("manual_release", None).await;
    assert_eq!(out2["ok"], false);
    assert_eq!(out2["pending"], true);
}

#[tokio::test]
async fn not_halt_wiederholung_nur_als_freigabe() {
    let r = rig_single();
    setpoint(&r, -6000.0, "rule:abend").await;
    fail_w(&r, MASTER_HOST, CMD, timeout());
    assert_eq!(r.ems.force_release("manual_release", None).await["pending"], true);
    let w0 = r.bus.log().len();
    let e0 = r.events.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len();
    halt(&r).await;
    advance(&r, 5000);
    r.ems.tick().await;
    advance(&r, 5000);
    assert_eq!(setpoint(&r, -3000.0, "rule:abend").await["ok"], false);
    clear(&r);
    advance(&r, 5000);
    r.ems.tick().await;
    let ev: Vec<String> = r.events.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)[e0..].to_vec();
    assert!(!ev.is_empty());
    assert!(ev.iter().all(|e| e.contains(":haltNeutralize:") || e.contains(":manualForceRelease:")), "{ev:?}");
    assert!(ev.iter().any(|e| e.contains(":manualForceRelease:ok")), "Wiederholung im Not-Halt zugestellt: {ev:?}");
    assert!(wire_since(&r, w0).iter().all(|w| w.starts_with(&format!("M:{CMD}=")) || *w == format!("M:{MODE}={SELF}")));
    assert_eq!(dev_regs(&r, MASTER_HOST).0, SELF);
    assert!(!logs_of(&r, "sungrow_ems_release_done").is_empty());
    let n = r.bus.log().len();
    advance(&r, 5000);
    r.ems.tick().await;
    setpoint(&r, -3000.0, "rule:abend").await;
    assert_eq!(r.bus.log().len(), n);
    assert_only_ems_registers(&r);
}

#[tokio::test]
async fn not_halt_ruecknahme_erledigt_ausstehende_freigabe_master_und_slave() {
    let r = rig_r(true, "forced", &[]);
    setpoint(&r, -3000.0, "rule:abend").await;
    fail_w(&r, SLAVE_HOST, CMD, timeout());
    fail_w(&r, MASTER_HOST, MODE, timeout());
    assert_eq!(r.ems.force_release("manual_release", None).await["pending"], true);
    clear(&r);
    let n = r.bus.log().len();
    halt(&r).await;
    assert_eq!(wire_since(&r, n), vec![format!("S:{CMD}={STOP}"), format!("M:{MODE}={SELF}")]);
    let mut done: Vec<String> = logs_of(&r, "sungrow_ems_release_done")
        .iter()
        .map(|(d, _)| format!("{}:{}", d["side"].as_str().unwrap_or(""), d["via"].as_str().unwrap_or("")))
        .collect();
    done.sort();
    assert_eq!(done, vec!["master:emergency_stop", "slave:emergency_stop"]);
    assert_eq!(release(&r).await["pending"], false);
    let k = r.bus.log().len();
    advance(&r, 5000);
    r.ems.tick().await;
    setpoint(&r, -2000.0, "rule:abend").await;
    assert_eq!(r.bus.log().len(), k);
    assert_only_ems_registers(&r);
}

#[tokio::test]
async fn master_slave_beide_scheitern_slave_zuerst_wiederholt() {
    let r = rig_r(true, "forced", &[]);
    assert_eq!(setpoint(&r, -3000.0, "rule:abend").await["ok"], true);
    assert_eq!(dev_regs(&r, SLAVE_HOST).1, DISCHARGE);
    fail_w(&r, SLAVE_HOST, CMD, timeout());
    fail_w(&r, MASTER_HOST, CMD, timeout());
    let out = r.ems.force_release("manual_release", None).await;
    clear(&r);
    assert_eq!(out["pending"], true);
    assert!(owns(&r).await);
    assert!(slave_owns(&r).await);
    let l = logs_of(&r, "sungrow_ems_manual_release");
    assert_eq!(l[0].0["slave"], json!({ "ok": false, "pending": true, "error": "modbus timeout" }));
    let n = r.bus.log().len();
    assert_eq!(setpoint(&r, -2000.0, "rule:abend").await["error"], "sungrow_release_pending");
    assert_eq!(r.bus.log().len(), n);
    advance(&r, 5000);
    r.ems.tick().await;
    let mut want = vec![format!("S:{CMD}={STOP}")];
    want.extend(rel());
    assert_eq!(wire_since(&r, n), want);
    assert_eq!(dev_regs(&r, SLAVE_HOST).1, STOP);
    assert_eq!(dev_regs(&r, MASTER_HOST).0, SELF);
    assert!(!owns(&r).await);
    assert!(!slave_owns(&r).await);
    let mut done: Vec<String> =
        logs_of(&r, "sungrow_ems_release_done").iter().map(|(d, _)| d["side"].as_str().unwrap_or("").to_string()).collect();
    done.sort();
    assert_eq!(done, vec!["master", "slave"]);
    assert_only_ems_registers(&r);
}

#[tokio::test]
async fn master_bestaetigt_slave_scheitert_nur_slave_wiederholt() {
    let r = rig_r(true, "forced", &[]);
    setpoint(&r, -3000.0, "rule:abend").await;
    fail_w(&r, SLAVE_HOST, CMD, timeout());
    let out = r.ems.force_release("manual_release", None).await;
    clear(&r);
    assert_eq!(out["ok"], true);
    assert_eq!(out["pending"], true);
    assert!(slave_owns(&r).await);
    assert_eq!(logs_of(&r, "sungrow_ems_manual_release")[0].1, Level::Warn);
    let n = r.bus.log().len();
    advance(&r, 10000);
    assert_eq!(setpoint(&r, -3000.0, "rule:abend").await["error"], "sungrow_release_pending");
    assert_eq!(r.bus.log().len(), n);
    r.ems.tick().await;
    assert_eq!(wire_since(&r, n), vec![format!("S:{CMD}={STOP}")]);
    assert!(!slave_owns(&r).await);
    assert!(logs_of(&r, "sungrow_ems_release_done").iter().any(|(d, _)| d["side"] == "slave"));
    advance(&r, 5000);
    assert_eq!(setpoint(&r, -2000.0, "rule:abend").await["ok"], true);
}

#[tokio::test]
async fn external_kein_herzschlag_zwischen_versuchen() {
    let r = rig_r(false, "external", &[]);
    assert_eq!(setpoint(&r, -3000.0, "rule:abend").await["ok"], true);
    assert_eq!(dev_regs(&r, MASTER_HOST).0, EXTERNAL);
    fail_w(&r, MASTER_HOST, CMD, timeout());
    assert_eq!(r.ems.force_release("manual_release", None).await["pending"], true);
    let n = r.bus.log().len();
    advance(&r, 5000);
    r.ems.tick().await;
    assert!(!wire_since(&r, n).iter().any(|w| w.starts_with(&format!("M:{HB}=")) || w.starts_with(&format!("M:{POWER}="))));
    clear(&r);
    advance(&r, 5000);
    r.ems.tick().await;
    assert_eq!(dev_regs(&r, MASTER_HOST).0, SELF);
    assert!(!owns(&r).await);
    assert_only_ems_registers(&r);
}

#[tokio::test]
async fn fremder_modus_2_nicht_wiederholt_neuer_sollwert_uebernimmt_h9() {
    let r = rig_r(false, "forced", &[(MODE, FORCED), (CMD, CHARGE), (POWER, 1234)]);
    fail_w(&r, MASTER_HOST, CMD, timeout());
    let out = r.ems.force_release("manual_release", None).await;
    clear(&r);
    assert_eq!(out["ok"], false);
    assert_ne!(out["pending"], true);
    assert!(!owns(&r).await);
    let n = r.bus.log().len();
    advance(&r, 5000);
    r.ems.tick().await;
    advance(&r, FIVE_MIN);
    r.ems.tick().await;
    assert_eq!(r.bus.log().len(), n);
    let res = setpoint(&r, -4000.0, "rule:abend").await;
    assert_eq!(res["ok"], true, "{res}");
    assert_eq!(wire_since(&r, n), vec![format!("M:{POWER}=3000"), format!("M:{CMD}={DISCHARGE}")]);
    assert_eq!(dev_regs(&r, MASTER_HOST), (FORCED, DISCHARGE, 3000));
    assert!(owns(&r).await);
    assert_only_ems_registers(&r);
}

#[tokio::test]
async fn feldtest_bleibt_unberuehrt() {
    let r = rig_single();
    let t0 = json!({ "active": true, "mode": "negativePrice", "minutes": 10, "blockCharge": true, "until": dvhub_core::Clock::now_ms(&r.clock) + 600_000 });
    r.env.set_state(&["ctrl", "curtailmentTest"], t0.clone());
    setpoint(&r, -6000.0, "rule:abend").await;
    advance(&r, 5000);
    r.ems.tick().await;
    assert_eq!(dev_regs(&r, MASTER_HOST).0, FORCED);
    assert_ne!(dev_regs(&r, MASTER_HOST).1, CHARGE);
    fail_w(&r, MASTER_HOST, MODE, timeout());
    assert_eq!(r.ems.force_release("manual_release", None).await["pending"], true);
    clear(&r);
    advance(&r, 5000);
    r.ems.tick().await;
    assert_eq!(dev_regs(&r, MASTER_HOST).0, SELF);
    assert_eq!(r.env.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)["ctrl"]["curtailmentTest"], t0);
}

#[tokio::test]
async fn bestaetigt_beim_ersten_versuch_kein_status() {
    let r = rig_r(true, "forced", &[]);
    setpoint(&r, -3000.0, "rule:abend").await;
    let out = r.ems.force_release("manual_release", None).await;
    assert_eq!(out["ok"], true);
    assert_ne!(out["pending"], true);
    assert!(!owns(&r).await);
    assert!(!slave_owns(&r).await);
    let d = r.ems.debug_state().await;
    assert_eq!(d["target"], Value::Null);
    assert_eq!(d["lastMasterWrite"], Value::Null);
    assert_eq!(release(&r).await, Value::Null);
    assert!(logs_of(&r, "sungrow_ems_release_done").is_empty());
    assert_eq!(logs_of(&r, "sungrow_ems_manual_release")[0].1, Level::Info);
}

#[tokio::test]
async fn not_halt_fremder_modus_besitz_abgegeben_keine_wiederholung() {
    let r = rig_single();
    setpoint(&r, -6000.0, "rule:abend").await;
    fail_w(&r, MASTER_HOST, CMD, timeout());
    assert_eq!(r.ems.force_release("manual_release", None).await["pending"], true);
    clear(&r);
    set_reg(&r, MASTER_HOST, MODE, VPP);
    let n = r.bus.log().len();
    r.env.set_state(&["ctrl", "discretionaryWritesPaused"], json!(true));
    let res = r.ems.emergency_stop().await;
    assert_eq!(res["reason"], "foreign_ems_mode", "{res}");
    assert!(!owns(&r).await);
    assert_eq!(release(&r).await["abandoned"], true);
    assert_eq!(abandoned(&r, "master").len(), 1);
    for _ in 0..4 {
        advance(&r, 5000);
        r.ems.tick().await;
    }
    advance(&r, FIVE_MIN);
    r.ems.tick().await;
    assert!(wire_since(&r, n).is_empty());
    assert_eq!(dev_regs(&r, MASTER_HOST).0, VPP);
}

#[tokio::test]
async fn slave_ploetzlich_vpp_wiederholung_verworfen() {
    let r = rig_r(true, "forced", &[]);
    setpoint(&r, -3000.0, "rule:abend").await;
    fail_w(&r, SLAVE_HOST, CMD, timeout());
    let out = r.ems.force_release("manual_release", None).await;
    clear(&r);
    assert_eq!(out["ok"], true);
    assert_eq!(out["pending"], true);
    set_reg(&r, SLAVE_HOST, MODE, VPP);
    let n = r.bus.log().len();
    advance(&r, 10000);
    r.ems.tick().await;
    assert!(wire_since(&r, n).is_empty());
    let s = r.slave.as_ref().expect("Slave");
    assert!(!slave_owns(&r).await);
    assert_eq!(s.status().await["release"]["abandoned"], true);
    assert_eq!(s.status().await["release"]["reason"], "foreign_mode");
    assert_eq!(abandoned(&r, "slave").len(), 1);
    advance(&r, FIVE_MIN);
    r.ems.tick().await;
    assert!(wire_since(&r, n).is_empty());
}

#[tokio::test]
async fn master_fremd_slave_wiederholung_verworfen() {
    let r = rig_r(true, "forced", &[]);
    setpoint(&r, -3000.0, "rule:abend").await;
    fail_w(&r, SLAVE_HOST, CMD, timeout());
    assert_eq!(r.ems.force_release("manual_release", None).await["pending"], true);
    clear(&r);
    assert_eq!(dev_regs(&r, MASTER_HOST).0, SELF);
    set_reg(&r, MASTER_HOST, MODE, VPP);
    let n = r.bus.log().len();
    advance(&r, 10000);
    r.ems.tick().await;
    assert!(wire_since(&r, n).is_empty());
    let a = abandoned(&r, "slave");
    assert_eq!(a.len(), 1);
    assert_eq!(a[0]["reason"], "master_foreign_mode");
    assert_eq!(r.slave.as_ref().expect("Slave").status().await["release"]["abandoned"], true);
    assert!(!slave_owns(&r).await);
    advance(&r, FIVE_MIN);
    r.ems.tick().await;
    assert!(wire_since(&r, n).is_empty());
}

#[tokio::test]
async fn zustand_nicht_lesbar_kein_write_zaehlt_als_fehlschlag() {
    let r = rig_single();
    setpoint(&r, -6000.0, "rule:abend").await;
    fail_w(&r, MASTER_HOST, CMD, timeout());
    r.ems.force_release("manual_release", None).await;
    clear(&r);
    r.bus.with(MASTER_HOST, |d| d.on_read = Some(Box::new(|fc, a| (fc == 3 && a == MODE).then(|| "modbus timeout".to_string()))));
    let n = r.bus.log().len();
    advance(&r, 5000);
    r.ems.tick().await;
    assert!(wire_since(&r, n).is_empty());
    let rl = release(&r).await;
    assert_eq!(rl["pending"], true);
    assert_eq!(rl["attempts"], 2);
    assert!(rl["lastError"].as_str().unwrap_or("").contains("lesen fehlgeschlagen"), "{rl}");
    assert!(owns(&r).await);
    clear(&r);
    advance(&r, 5000);
    r.ems.tick().await;
    assert_eq!(wire_since(&r, n), rel());
    assert!(!owns(&r).await);
    assert_eq!(release(&r).await["done"], true);
}

#[tokio::test]
async fn wr_schon_frei_kein_erneuter_write() {
    let r = rig_single();
    setpoint(&r, -6000.0, "rule:abend").await;
    fail_w(&r, MASTER_HOST, MODE, timeout());
    r.ems.force_release("manual_release", None).await;
    clear(&r);
    assert_eq!(dev_regs(&r, MASTER_HOST), (FORCED, STOP, 3000));
    set_reg(&r, MASTER_HOST, MODE, SELF);
    let n = r.bus.log().len();
    advance(&r, 5000);
    r.ems.tick().await;
    assert!(wire_since(&r, n).is_empty());
    assert!(!owns(&r).await);
    assert!(!owned_marker(&r.master_path));
    assert_eq!(logs_of(&r, "sungrow_ems_release_done").last().map(|x| x.0["via"].clone()), Some(json!("device")));
    assert_eq!(release(&r).await["done"], true);
    advance(&r, 5000);
    r.ems.tick().await;
    assert!(wire_since(&r, n).is_empty());
}

#[tokio::test]
async fn neue_anfrage_loescht_alten_erledigt_hinweis() {
    let r = rig_single();
    setpoint(&r, -6000.0, "rule:abend").await;
    fail_w(&r, MASTER_HOST, CMD, timeout());
    let first = r.ems.force_release("manual_release", None).await;
    clear(&r);
    assert!(first["requestedAt"].is_number());
    advance(&r, 5000);
    r.ems.tick().await;
    assert_eq!(release(&r).await["done"], true);
    assert_eq!(release(&r).await["requestedAt"], first["requestedAt"]);
    set_reg(&r, MASTER_HOST, MODE, VPP);
    advance(&r, 60_000);
    fail_w(&r, MASTER_HOST, CMD, timeout());
    let second = r.ems.force_release("manual_release", None).await;
    clear(&r);
    assert_eq!(second["ok"], false);
    assert_ne!(second["pending"], true);
    assert!(second["requestedAt"].as_f64() > first["requestedAt"].as_f64());
    let rl = release(&r).await;
    assert_ne!(rl["done"], true);
    assert_eq!(rl["pending"], false);
    assert_eq!(rl["failed"], true);
    assert_eq!(rl["requestedAt"], second["requestedAt"]);
    assert!(rl["error"].as_str().unwrap_or("").contains("modbus timeout"));
    advance(&r, 60_000);
    assert_eq!(r.ems.force_release("manual_release", None).await["ok"], true);
    assert_eq!(release(&r).await, Value::Null);
}

#[tokio::test]
async fn ausstehend_profil_ungueltig_nicht_gesendet_steht_aus() {
    let r = rig_single();
    setpoint(&r, -6000.0, "rule:abend").await;
    fail_w(&r, MASTER_HOST, CMD, timeout());
    assert_eq!(r.ems.force_release("manual_release", None).await["pending"], true);
    clear(&r);
    let saved = r.env.cfg.lock().unwrap_or_else(std::sync::PoisonError::into_inner)["controlWrite"].clone();
    set_cfg(&r, &["controlWrite"], json!({}));
    set_cfg(&r, &["writeSafety"], json!({ "ok": false, "reason": "manufacturer_profile_error", "manufacturer": "sungrow" }));
    let n = r.bus.log().len();
    advance(&r, 5000);
    r.ems.tick().await;
    let rl = r.ems.last_status()["release"].clone();
    assert_eq!(rl["pending"], true);
    assert_eq!(rl["sent"], false);
    assert_eq!(rl["error"], "config_unsafe_manufacturer_profile_error");
    let out = r.ems.force_release("manual_release", None).await;
    assert_eq!(out["ok"], false);
    assert_eq!(out["sent"], false);
    assert_eq!(out["pending"], true);
    assert!(wire_since(&r, n).is_empty());
    set_cfg(&r, &["controlWrite"], saved);
    set_cfg(&r, &["writeSafety"], json!({ "ok": true }));
    advance(&r, 5000);
    r.ems.tick().await;
    assert_eq!(wire_since(&r, n), rel());
    assert_eq!(release(&r).await["done"], true);
}

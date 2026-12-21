//! Parität mit Node (`test/gate-sungrow-parity.test.js` @84694cce, Seite „Tor/Legacy“): je Szenario derselbe Ablauf
//! wie in Node, verglichen werden Draht-Folge, Protokoll (`ereignis[:stufe]`), Rückgaben und Tor-Ereignisse mit dem
//! Node-Abzug `tests/fixtures/sungrow-parity-84694cce.json`. Die Not-Halt-Meldungen `emergency_stop_*` und die
//! Rückgaben von `setEmergencyStop` gehören nicht zum Umfang dieses Crates (Kern) und werden ausgelassen.

mod common;
use common::*;
use dvhub_gate::SinkError;
use dvhub_sungrow::log::Level;
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/sungrow-parity-84694cce.json")).expect("Abzug")
}

async fn tick(r: &Rig, ms: u64) -> Value {
    r.clock.advance(ms as i64);
    r.ems.tick().await
}

/// Ein Szenario ausführen (Node `SCENARIOS[name].run`).
async fn run(name: &str) -> (Rig, Vec<Value>) {
    let sp = |r: &Rig, w: f64, src: &'static str| {
        let ems = r.ems.clone();
        async move { ems.apply_setpoint(w, src, false, false, false).await }
    };
    match name {
        "golden_single_discharge_limit" => {
            let r = rig(Opt::single());
            let o = vec![sp(&r, -6000.0, "rule:abend").await];
            (r, o)
        }
        "golden_single_charge_gridcharge" => {
            let r = rig(Opt {
                device: Some(sungrow_device(json!({ "bdcRatedW": 10000 }))),
                optimizer: Some(json!({ "allowGridCharge": true, "maxChargeW": 10000 })),
                ..Opt::single()
            });
            let o = vec![sp(&r, 4000.0, "rule:netzladen").await];
            (r, o)
        }
        "golden_single_setpoint_zero" => {
            let r = rig(Opt::single());
            let o = vec![sp(&r, 0.0, "rule:halten").await];
            (r, o)
        }
        "golden_split_discharge_balanced" => {
            let r = rig(Opt::split());
            let o = vec![sp(&r, -3000.0, "rule:abend").await];
            (r, o)
        }
        "golden_split_master_floor" => {
            let r = rig(Opt { master_soc: 9.0, slave_soc: 15.0, ..Opt::split() });
            let o = vec![sp(&r, -3000.0, "rule:abend").await];
            (r, o)
        }
        "golden_split_slave_fallback" => {
            let r = rig(Opt::split());
            r.bus.with(SLAVE_HOST, |d| d.fail_read_at = Some(MODE));
            let o = vec![sp(&r, -3000.0, "rule:abend").await];
            (r, o)
        }
        "golden_split_slave_fallback_running" => {
            let r = rig(Opt::split());
            let mut o = vec![sp(&r, -3000.0, "rule:abend").await];
            r.bus
                .with(SLAVE_HOST, |d| d.on_read = Some(Box::new(|fc, a| (fc == 3 && a == MODE).then(|| "modbus exception 4".to_string()))));
            o.push(sp(&r, -3200.0, "rule:abend").await);
            (r, o)
        }
        "forced_ticks_and_expiry" => {
            let r = rig(Opt::single());
            let mut o = vec![sp(&r, -6000.0, "rule:abend").await];
            r.env.set_state(&["victron", "batteryPowerW"], json!(-2000));
            o.push(tick(&r, 11000).await);
            o.push(tick(&r, 130_000).await);
            o.push(r.ems.revoke("gate_rejected", None).await);
            (r, o)
        }
        "external_entry_keepalive" => {
            let r = rig(Opt {
                control_mode: "external",
                keepalive_register: Some("both"),
                device: Some(sungrow_device(json!({ "bdcRatedW": 10000 }))),
                ..Opt::single()
            });
            let mut o = vec![sp(&r, -3000.0, "rule:abend").await];
            for _ in 0..3 {
                o.push(tick(&r, 5000).await);
            }
            (r, o)
        }
        "external_heartbeat_mismatch" => {
            let r = rig(Opt { control_mode: "external", device: Some(sungrow_device(json!({ "bdcRatedW": 10000 }))), ..Opt::single() });
            r.bus.with(MASTER_HOST, |d| d.ignore_write_at = Some(HB));
            let o = vec![sp(&r, -3000.0, "rule:abend").await, sp(&r, -2500.0, "rule:abend").await];
            (r, o)
        }
        "emergency_stop_single" => {
            let r = rig(Opt::single());
            let mut o = vec![sp(&r, -6000.0, "rule:abend").await];
            o.push(halt(&r).await);
            o.push(sp(&r, -3000.0, "rule:abend").await);
            o.push(r.ems.tick().await);
            o.push(r.ems.force_release("manual_release", None).await);
            o.push(r.ems.release_control("shutdown").await);
            o.push(resume(&r).await);
            o.push(sp(&r, -6000.0, "rule:abend").await);
            (r, o)
        }
        "emergency_stop_split" => {
            let r = rig(Opt::split());
            let mut o = vec![sp(&r, -3000.0, "rule:abend").await];
            o.push(halt(&r).await);
            o.push(sp(&r, -2000.0, "rule:abend").await);
            o.push(r.ems.force_release("manual_release", None).await);
            (r, o)
        }
        "emergency_stop_mid_sequence" => {
            let r = rig(Opt::single());
            let env = r.env.clone();
            *r.bus.on_write.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(move |e: &str| {
                if e == "M:13050=187" {
                    env.set_state(&["ctrl", "discretionaryWritesPaused"], json!(true));
                    env.set_state(&["ctrl", "pausedAt"], json!(123));
                }
            }));
            let mut o = vec![sp(&r, -6000.0, "rule:abend").await];
            o.push(r.ems.emergency_stop().await);
            o.push(r.ems.emergency_stop().await);
            (r, o)
        }
        "read_only" => {
            let r = rig(Opt { read_only: true, ..Opt::split() });
            let o = vec![
                sp(&r, -3000.0, "rule:abend").await,
                r.ems.force_release("manual_release", None).await,
                r.ems.release_control("shutdown").await,
            ];
            (r, o)
        }
        "config_unsafe" => {
            let r = rig(Opt::single());
            let mut o = vec![sp(&r, -6000.0, "rule:abend").await];
            let unsafe_ = json!({ "ok": false, "reason": "manufacturer_profile_error", "manufacturer": "sungrow" });
            set_cfg(&r, &["writeSafety"], unsafe_.clone());
            o.push(sp(&r, -3000.0, "rule:abend").await);
            o.push(r.ems.release_control("shutdown").await);
            set_cfg(&r, &["writeSafety"], json!({ "ok": true }));
            o.push(sp(&r, -2000.0, "rule:abend").await);
            set_cfg(&r, &["writeSafety"], unsafe_);
            o.push(r.ems.force_release("manual_release", None).await);
            (r, o)
        }
        "device_not_identified" => {
            let r = rig(Opt { device: None, merker: true, master_holding: vec![(MODE, 2), (CMD, 0xbb), (POWER, 3000)], ..Opt::single() });
            let mut o = vec![sp(&r, -6000.0, "rule:abend").await];
            r.env.set_state(&["victron", "device"], sungrow_device(json!({ "supported": false })));
            o.push(sp(&r, -6000.0, "rule:abend").await);
            o.push(halt(&r).await);
            o.push(r.ems.force_release("manual_release", None).await);
            (r, o)
        }
        "modbus_exception_2_cmd" => {
            let r = rig(Opt::single());
            fail(&r, MASTER_HOST, CMD, SinkError::ModbusException(2));
            let o = vec![sp(&r, -6000.0, "rule:abend").await, r.ems.release_control("shutdown").await];
            (r, o)
        }
        "modbus_exception_4_mode" => {
            let r = rig(Opt::single());
            fail(&r, MASTER_HOST, MODE, SinkError::ModbusException(4));
            let o = vec![sp(&r, -6000.0, "rule:abend").await, r.ems.force_release("manual_release", None).await];
            (r, o)
        }
        "modbus_timeout_split_slave" => {
            let r = rig(Opt::split());
            fail(&r, SLAVE_HOST, POWER, SinkError::Unknown("modbus timeout".into()));
            let o = vec![sp(&r, -3000.0, "rule:abend").await];
            (r, o)
        }
        "shutdown_release_forced_split" => {
            let r = rig(Opt::split());
            let o =
                vec![sp(&r, -3000.0, "rule:abend").await, r.ems.release_control("shutdown").await, r.ems.release_control("shutdown").await];
            (r, o)
        }
        "startup_reset_with_merker" => {
            let r = rig(Opt { merker: true, master_holding: vec![(MODE, 2), (CMD, 0xbb), (POWER, 3000)], ..Opt::single() });
            let o = vec![sp(&r, -6000.0, "rule:abend").await, sp(&r, -5000.0, "rule:abend").await];
            (r, o)
        }
        "m27_block_slave_keeps_share" => {
            let r = rig(Opt { master_soc: 50.0, slave_soc: 50.0, ..Opt::split() });
            r.env.set_state(&["ctrl", "_lastDvFeedIn"], json!(false));
            tel(&r, 1000.0, -500.0, 1500.0, 0.0, None, None);
            let o = vec![sp(&r, -40.0, "negative_price_protection").await];
            (r, o)
        }
        "m25_charge_blocked_split" => {
            let r = rig(Opt { master_soc: 50.0, slave_soc: 50.0, ..Opt::split() });
            tel(&r, 0.0, -1000.0, 1000.0, 0.0, None, None);
            let mut o = vec![sp(&r, -40.0, "default").await];
            charge_hold_test(&r);
            r.clock.advance(6000);
            tel(&r, -2000.0, 0.0, 1000.0, 3000.0, None, None);
            o.push(sp(&r, -40.0, "negative_price_protection").await);
            (r, o)
        }
        "m25_charge_hold_confirmed_slave_stop" => {
            let r = rig(Opt { master_soc: 50.0, slave_soc: 50.0, ..Opt::split() });
            tel(&r, 0.0, -1000.0, 1000.0, 0.0, None, None);
            let mut o = vec![sp(&r, -40.0, "default").await];
            charge_hold_test(&r);
            r.clock.advance(6000);
            tel(&r, 1000.0, -500.0, 1500.0, 0.0, None, None);
            o.push(sp(&r, -40.0, "negative_price_protection").await);
            r.clock.advance(30000);
            o.push(sp(&r, -40.0, "negative_price_protection").await);
            (r, o)
        }
        "m25_discharge_load_only_single" => {
            let r = rig(Opt::single());
            r.env.set_state(&["ctrl", "forcedOff"], json!(true));
            tel(&r, 0.0, -500.0, 800.0, 0.0, None, None);
            let o = vec![sp(&r, -6000.0, "rule:abend").await];
            (r, o)
        }
        "m28_master_stalled_slave_takes_over" => {
            let r = rig(Opt { master_soc: 30.0, slave_soc: 40.0, ..Opt::split() });
            set_cfg(&r, &["sungrow", "regulateEveryMs"], json!(1000));
            tel(&r, 552.0, -790.0, 1342.0, 0.0, Some(0.0), Some(-790.0));
            let mut o = vec![sp(&r, -40.0, "default").await];
            for _ in 0..12 {
                r.clock.advance(1000);
                tel(&r, 552.0, -790.0, 1342.0, 0.0, Some(0.0), Some(-790.0));
                o.push(r.ems.tick().await);
            }
            (r, o)
        }
        "m22_master_rejects_power_split" => {
            let r = rig(Opt::split());
            fail(&r, MASTER_HOST, POWER, SinkError::ModbusException(4));
            let o = vec![sp(&r, -6000.0, "rule:abend").await];
            (r, o)
        }
        other => panic!("unbekanntes Szenario {other}"),
    }
}

fn log_lines(r: &Rig) -> Vec<String> {
    r.env
        .logs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|(e, _, l)| match l {
            Level::Info => e.clone(),
            Level::Warn => format!("{e}:warn"),
            Level::Error => format!("{e}:error"),
        })
        .collect()
}

/// Kanonisch (Schlüssel sortiert), damit die Reihenfolge der Felder keine Rolle spielt.
fn canon(v: &Value) -> String {
    fn sort(v: &Value) -> Value {
        match v {
            Value::Object(m) => Value::Object(
                m.iter().map(|(k, x)| (k.clone(), sort(x))).collect::<std::collections::BTreeMap<_, _>>().into_iter().collect(),
            ),
            Value::Array(a) => Value::Array(a.iter().map(sort).collect()),
            Value::Number(n) if n.as_f64().is_some_and(|f| f.fract() == 0.0 && f.abs() < 1e15) => json!(n.as_f64().unwrap_or(0.0) as i64),
            x => x.clone(),
        }
    }
    sort(v).to_string()
}

async fn check(name: &str) -> Vec<String> {
    let fx = fixture();
    let want = &fx[name];
    let (r, results) = run(name).await;
    let mut diffs = Vec::new();
    let wire: Vec<String> = r.bus.log();
    let want_wire: Vec<String> = serde_json::from_value(want["wire"].clone()).unwrap_or_default();
    if wire != want_wire {
        diffs.push(format!("{name} Draht:\n  rust {wire:?}\n  node {want_wire:?}"));
    }
    let logs = log_lines(&r);
    let want_logs: Vec<String> = serde_json::from_value::<Vec<String>>(want["logs"].clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|l| !l.starts_with("emergency_stop_"))
        .collect();
    if logs != want_logs {
        diffs.push(format!("{name} Protokoll:\n  rust {logs:?}\n  node {want_logs:?}"));
    }
    let want_res = want["results"].as_array().cloned().unwrap_or_default();
    for (i, (g, w)) in results.iter().zip(want_res.iter()).enumerate() {
        if w.get("paused").is_some() || w.get("resumed").is_some() {
            continue;
        }
        if canon(g) != canon(w) {
            diffs.push(format!("{name} Rückgabe {i}:\n  rust {}\n  node {}", canon(g), canon(w)));
        }
    }
    if results.len() != want_res.len() {
        diffs.push(format!("{name}: {} Rückgaben statt {}", results.len(), want_res.len()));
    }
    let ev = r.events.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let want_ev: Vec<String> = serde_json::from_value(want["events"].clone()).unwrap_or_default();
    if ev != want_ev {
        diffs.push(format!("{name} Tor-Ereignisse:\n  rust {ev:?}\n  node {want_ev:?}"));
    }
    diffs
}

const SCENARIOS: [&str; 27] = [
    "golden_single_discharge_limit",
    "golden_single_charge_gridcharge",
    "golden_single_setpoint_zero",
    "golden_split_discharge_balanced",
    "golden_split_master_floor",
    "golden_split_slave_fallback",
    "golden_split_slave_fallback_running",
    "forced_ticks_and_expiry",
    "external_entry_keepalive",
    "external_heartbeat_mismatch",
    "emergency_stop_single",
    "emergency_stop_split",
    "emergency_stop_mid_sequence",
    "read_only",
    "config_unsafe",
    "device_not_identified",
    "modbus_exception_2_cmd",
    "modbus_exception_4_mode",
    "modbus_timeout_split_slave",
    "shutdown_release_forced_split",
    "startup_reset_with_merker",
    "m27_block_slave_keeps_share",
    "m25_charge_blocked_split",
    "m25_charge_hold_confirmed_slave_stop",
    "m25_discharge_load_only_single",
    "m28_master_stalled_slave_takes_over",
    "m22_master_rejects_power_split",
];

#[tokio::test(flavor = "current_thread")]
async fn paritaet_mit_node_alle_szenarien() {
    let fx = fixture();
    let names: std::collections::BTreeSet<&str> = SCENARIOS.iter().copied().collect();
    let node: std::collections::BTreeSet<&str> =
        fx.as_object().map(|m| m.keys().map(String::as_str).filter(|k| !k.starts_with('_')).collect()).unwrap_or_default();
    assert_eq!(names, node, "jedes Node-Szenario ist abgedeckt");
    let mut all = Vec::new();
    for n in names {
        all.extend(check(n).await);
    }
    assert!(all.is_empty(), "{} Abweichungen:\n{}", all.len(), all.join("\n"));
}

/// Wie im Rust-Betrieb tritt auch das Tor in den Not-Halt (sein Durchgang findet keine Sungrow-Punkte im Besitz, weil
/// Roh-Writes nicht ins Besitzregister gehen, P03-12): Draht-Folge, Protokoll und Rückgaben bleiben wie in Node; das
/// Tor meldet zusätzlich je Sungrow-Punkt `skipped_not_owned` (Abweichung P07-2).
#[tokio::test(flavor = "current_thread")]
async fn not_halt_mit_tor_durchgang_gleicher_draht() {
    TOR_HALT.with(|c| c.set(true));
    for n in ["emergency_stop_single", "emergency_stop_split", "device_not_identified"] {
        let d: Vec<String> = check(n).await.into_iter().filter(|x| !x.contains("Tor-Ereignisse")).collect();
        assert!(d.is_empty(), "{}", d.join("\n"));
    }
    let (r, _) = run("emergency_stop_split").await;
    let ev = r.events.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let skipped = ev.iter().filter(|e| e.ends_with(":haltNeutralize:skipped_not_owned")).count();
    assert_eq!(skipped, 8, "{ev:?}");
    TOR_HALT.with(|c| c.set(false));
}

/// Not-Halt mit zwei WR: die Rücknahme des Sungrow-Aktuators schreibt genau die Folge aus
/// `testdata/gate/sungrow-halt-pass.json` (VCL v6 Anhang I.2 c): Slave emsCmd 204, Master emsCmd 204, Master emsMode 0.
#[tokio::test(flavor = "current_thread")]
async fn not_halt_zwei_wr_folge_wie_vertrag() {
    let doc: Value = serde_json::from_str(include_str!("../../../testdata/gate/sungrow-halt-pass.json")).expect("Vertrag");
    let want: Vec<String> = doc["erwartet"]["writes"]
        .as_array()
        .expect("writes")
        .iter()
        .map(|w| {
            let dev = if w["device"] == "sungrow-slave" { "S" } else { "M" };
            let reg = match w["point"].as_str() {
                Some("emsMode") => 13049,
                Some("emsCmd") => 13050,
                Some("emsPower") => 13051,
                other => panic!("Punkt {other:?}"),
            };
            format!("{dev}:{reg}={}", w["value"])
        })
        .collect();
    let r = rig(Opt::split());
    assert_eq!(r.ems.apply_setpoint(-3000.0, "rule:abend", false, false, false).await["ok"], true);
    let n = r.bus.log().len();
    halt(&r).await;
    assert_eq!(r.bus.log()[n..].to_vec(), want);
}

//! H-1 Golden-Master (Node `test/gate-golden-sungrow.test.js` @84694cce, D.4(2) des VCL-Vertrags): gleiche Eingänge →
//! gleiche geordnete Folge von Draht-Operationen. Hier laufen die Writes durch das ECHTE Rust-Tor (Roh-Register-Weg,
//! `submit_legacy`) in eine Fake-Senke; die Folge muss die in Node eingefrorene sein (wörtliche Draht-Adressen).

mod common;
use common::*;
use serde_json::json;

async fn capture() -> Vec<(&'static str, Vec<String>)> {
    let mut out = Vec::new();

    let r = ems_rig(sungrow_device(json!({ "bdcRatedW": 3000 })), -500.0, None);
    setpoint(&r, -6000.0, "rule:abend").await;
    out.push(("single_discharge_limit", r.bus.log()));

    let r = ems_rig(sungrow_device(json!({ "bdcRatedW": 10000 })), -500.0, Some(json!({ "allowGridCharge": true, "maxChargeW": 10000 })));
    setpoint(&r, 4000.0, "rule:netzladen").await;
    out.push(("single_charge_gridcharge", r.bus.log()));

    let r = ems_rig(sungrow_device(json!({ "bdcRatedW": 3000 })), -500.0, None);
    setpoint(&r, 0.0, "rule:halten").await;
    out.push(("single_setpoint_zero", r.bus.log()));

    let r = split_rig(80.0, 20.0, -3000.0, -3000.0, json!({}));
    setpoint(&r, -3000.0, "rule:abend").await;
    out.push(("split_discharge_balanced", r.bus.log()));

    let r = split_rig(9.0, 15.0, -3000.0, -3000.0, json!({}));
    setpoint(&r, -3000.0, "rule:abend").await;
    out.push(("split_master_floor", r.bus.log()));

    let r = split_rig(80.0, 20.0, -3000.0, -3000.0, json!({}));
    r.bus.with(SLAVE_HOST, |d| d.fail_read_at = Some(wire(13050)));
    setpoint(&r, -3000.0, "rule:abend").await;
    out.push(("split_slave_fallback", r.bus.log()));

    let r = split_rig(80.0, 20.0, -3000.0, -3000.0, json!({}));
    setpoint(&r, -3000.0, "rule:abend").await;
    r.bus.with(SLAVE_HOST, |d| d.on_read = Some(Box::new(|fc, a| (fc == 3 && a == wire(13050)).then(|| "modbus exception 4".to_string()))));
    setpoint(&r, -3200.0, "rule:abend").await;
    out.push(("split_slave_fallback_running", r.bus.log()));
    out
}

fn golden() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![
        ("single_discharge_limit", vec!["M:13051=3000", "M:13050=187", "M:13049=2"]),
        ("single_charge_gridcharge", vec!["M:13051=2300", "M:13050=170", "M:13049=2"]),
        ("single_setpoint_zero", vec!["M:13051=500", "M:13050=187", "M:13049=2"]),
        ("split_discharge_balanced", vec!["S:13051=111", "S:13050=187", "M:13051=2889", "M:13050=187", "M:13049=2"]),
        ("split_master_floor", vec!["S:13051=3000", "S:13050=187", "M:13049=2"]),
        ("split_slave_fallback", vec![]),
        ("split_slave_fallback_running", vec!["S:13051=111", "S:13050=187", "M:13051=2889", "M:13050=187", "M:13049=2", "M:13051=3140"]),
    ]
}

#[tokio::test]
async fn h1_golden_master_sungrow_draht_folge_unveraendert() {
    let got = capture().await;
    let want = golden();
    for ((name, g), (wn, w)) in got.iter().zip(want.iter()) {
        assert_eq!(name, wn);
        assert_eq!(g, w, "Szenario {name}: Draht-Folge weicht vom eingefrorenen Node-Stand ab");
    }
    assert_eq!(got.len(), want.len());
}

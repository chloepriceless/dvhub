//! Tor-Richtlinien gegen das Node-Golden (P1 T1): `testdata/gate/legacy-policies.json`, erzeugt mit
//! `tools/node-gate-oracle/policies.mjs` aus `services/gate/legacy.js@8c0f34ea` (Pin in `PIN.txt`).
//! Verglichen wird alles außer `sink` (Node-Senkenname; in Rust steckt das Ziel in der `WriteConf`).

mod common;
use dvhub_gate::{PointPolicy, inverter_point, multi_gx_policy, sungrow_policies};
use dvhub_record::write::TargetKind;
use serde_json::Value;

fn golden() -> Value {
    serde_json::from_str(include_str!("../../../testdata/gate/legacy-policies.json")).expect("golden")
}

fn without_sink(v: &Value) -> Value {
    let mut v = v.clone();
    v.as_object_mut().expect("objekt").remove("sink");
    v
}

#[test]
fn pin_ist_feat_vcl_tor_8c0f34ea() {
    let pin = include_str!("../../../testdata/gate/PIN.txt");
    assert!(pin.contains("feat/vcl-tor 8c0f34ea"), "{pin}");
    assert!(golden()["source"].as_str().unwrap_or_default().contains("8c0f34ea"));
}

#[test]
fn inverter_richtlinien_wie_node_inverter_legacy_policy() {
    let g = golden();
    for (kind, tk) in [("modbus", TargetKind::Modbus), ("mqtt", TargetKind::Mqtt)] {
        let pts = g["inverter"][kind].as_object().expect("punkte");
        assert!(pts.len() >= 20, "Punktliste aus allen 21 Profilen: {}", pts.len());
        for (point, node) in pts {
            let rust = PointPolicy::from_core(inverter_point(point), tk, None, 1.0, false, dvhub_gate::DEFAULT_ORDER).node_json();
            assert_eq!(rust, without_sink(node), "{kind}/{point}");
        }
    }
}

#[test]
fn sungrow_richtlinien_wie_node() {
    let g = golden();
    let rust = sungrow_policies();
    let mut n = 0;
    for (device, points) in g["sungrow"].as_object().expect("geräte") {
        for (point, node) in points.as_object().expect("punkte") {
            let p = rust.get(device, point).unwrap_or_else(|| panic!("{device}/{point} fehlt in Rust"));
            assert_eq!(p.node_json(), without_sink(node), "{device}/{point}");
            n += 1;
        }
    }
    assert_eq!(rust.keys().len(), n, "Rust hat keine Punkte, die Node nicht hat (H-8: kein Min-SoC-Punkt)");
    assert!(rust.get("sungrow-master", "minSocPct").is_none());
}

#[test]
fn zweite_gx_wie_node() {
    let g = golden();
    let node = &g["multiGx"]["gridSetpointW"];
    assert_eq!(multi_gx_policy(None).node_json(), without_sink(node));
    assert_eq!(g["multiGxDevice"], dvhub_gate::MULTI_GX_DEVICE);
    assert_eq!(g["sungrowDevices"]["master"], dvhub_gate::SUNGROW_MASTER);
    assert_eq!(g["sungrowDevices"]["slave"], dvhub_gate::SUNGROW_SLAVE);
    assert_eq!(g["inverterDevice"], "inverter");
}

#[test]
fn victron_aus_der_config_nimmt_dieselben_richtlinien() {
    // Policies::from_config muss inverter_point benutzen – nicht eine eigene Tabelle.
    let g = golden();
    let pol = common::victron_policies();
    let mut seen = 0;
    for (device, point) in pol.keys() {
        if device != "inverter" {
            continue;
        }
        let node = g["inverter"]["modbus"].get(&point).unwrap_or_else(|| panic!("{point} fehlt im Golden"));
        assert_eq!(pol.get(&device, &point).expect("pol").node_json(), without_sink(node), "{point}");
        seen += 1;
    }
    assert_eq!(seen, 7, "Victron: 5 controlWrite + 2 DV-Flaggen");
}

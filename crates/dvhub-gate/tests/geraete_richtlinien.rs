//! `Gate::set_device_policies` (Node `setDevicePolicies`, `services/gate/index.js:337-344@8c0f34ea`): Richtlinien EINES
//! Geräts ersetzen, die übrigen bleiben; Epochen nur für das geänderte Gerät. Ein leerer Gerätename ist ein
//! Verdrahtungsfehler – abgelehnt, nichts geändert (Node `TypeError('device')`, gefunden im Kreuztest P1-T5b).

mod common;
use common::rig::{DEV, RES, SLAVE, rig_policies};
use common::*;
use dvhub_gate::PolicyError;
use std::collections::BTreeMap;

fn punkte_von(p: &dvhub_gate::Policies, device: &str) -> BTreeMap<String, dvhub_gate::PointPolicy> {
    p.device_points(device).into_iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

#[tokio::test]
async fn leeres_geraet_wird_abgelehnt_und_nichts_aendert_sich() {
    let h = Harness::rig();
    let (gen0, ep0) = (h.gate.release_generation(DEV), h.gate.lease_epoch(DEV, RES));
    let r = h.gate.set_device_policies("", BTreeMap::new()).await;
    assert_eq!(r, Err(PolicyError::EmptyDevice));
    assert_eq!((h.gate.release_generation(DEV), h.gate.lease_epoch(DEV, RES)), (gen0, ep0));
    assert!(h.gate.policy(DEV, "emsCmd").is_some(), "übrige Richtlinien unverändert");
}

#[tokio::test]
async fn nur_das_eine_geraet_wird_ersetzt() {
    let h = Harness::rig();
    let ep_slave = h.gate.lease_epoch(SLAVE, RES);
    let ep_dev = h.gate.lease_epoch(DEV, RES);
    let mut neu = punkte_von(&rig_policies(), DEV);
    neu.remove("emsPower");
    assert_eq!(h.gate.set_device_policies(DEV, neu).await, Ok(()));
    assert!(h.gate.policy(DEV, "emsPower").is_none(), "weggefallener Punkt fehlt");
    assert!(h.gate.policy(DEV, "emsCmd").is_some());
    assert!(h.gate.policy(SLAVE, "emsCmd").is_some(), "anderes Gerät bleibt");
    assert_eq!(h.gate.lease_epoch(SLAVE, RES), ep_slave, "unverändertes Gerät behält seine Epoche");
    assert!(h.gate.lease_epoch(DEV, RES) > ep_dev, "geändertes Gerät: Epoche +1");
    // Inhaltsgleich ersetzen ändert nichts.
    let ep = h.gate.lease_epoch(DEV, RES);
    assert_eq!(h.gate.set_device_policies(DEV, punkte_von(&h.gate.policies(), DEV)).await, Ok(()));
    assert_eq!(h.gate.lease_epoch(DEV, RES), ep);
}

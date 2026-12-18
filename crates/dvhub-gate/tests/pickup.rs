//! Abholpfad (R-T3) – Port von `describe('gate.pickupVerdict (R-T3)')` aus `test/gate-pickup.test.js@8c0f34ea`.

mod common;
use common::*;
use dvhub_gate::{PickupVerdict, ReleaseState, pickup_verdict};
use serde_json::json;

#[tokio::test]
async fn urteilt_mit_den_vorpruefungen_1_not_halt_3_lese_modus_4_schreibfreigabe_in_dieser_reihenfolge() {
    let h = Harness::new();
    assert_eq!(
        h.gate.pickup_verdict("dev").expect("Gerät").node_json(),
        json!({ "open": false, "outcome": "blocked_gate", "detail": "setup_incomplete", "blockedBy": "release" }),
        "nie gemeldet = Einrichtung unvollständig (fail-closed wie submit)"
    );
    h.gate.set_release("dev", ReleaseState::Open);
    assert_eq!(h.gate.pickup_verdict("dev").expect("Gerät").node_json(), json!({ "open": true }));
    h.gate.set_release("dev", ReleaseState::ProfileInvalid);
    assert_eq!(
        h.gate.pickup_verdict("dev").expect("Gerät").node_json(),
        json!({ "open": false, "outcome": "blocked_gate", "detail": "profile_invalid", "blockedBy": "release" })
    );
    h.gate.force_read_only();
    assert_eq!(
        h.gate.pickup_verdict("dev").expect("Gerät").node_json(),
        json!({ "open": false, "outcome": "blocked_readonly", "detail": "read_only", "blockedBy": "readOnly" })
    );
    h.gate.enter_halt("api", tick(1)).await;
    assert_eq!(
        h.gate.pickup_verdict("dev").expect("Gerät").node_json(),
        json!({ "open": false, "outcome": "blocked_nothalt", "detail": "not_halt", "blockedBy": "halt" })
    );
}

#[test]
fn unlesbarer_not_halt_bzw_lese_modus_zustand_sperrt() {
    let d = |v: PickupVerdict| v.node_json()["detail"].clone();
    assert_eq!(d(pickup_verdict(None, Some(false), ReleaseState::Open)), "halt_state_unknown");
    assert_eq!(d(pickup_verdict(Some(false), None, ReleaseState::Open)), "read_only_state_unknown");
    assert!(pickup_verdict(Some(false), Some(false), ReleaseState::Open).is_open());
    for s in [ReleaseState::ProfileInvalid, ReleaseState::SetupIncomplete, ReleaseState::NotIdentified, ReleaseState::IdentityMismatch] {
        assert!(!pickup_verdict(Some(false), Some(false), s).is_open(), "{s:?}");
    }
}

#[tokio::test]
async fn kein_ereignis_keine_op_id_abholen_ist_kein_schreibversuch() {
    let h = Harness::new();
    h.gate.force_read_only();
    for _ in 0..5 {
        assert!(matches!(h.gate.pickup_verdict("heater").expect("Gerät"), PickupVerdict::Closed { blocked_by: "readOnly", .. }));
    }
    assert!(h.events().is_empty());
    let r = send(&h.gate, intent("heater", "powerW", 1.0, "t")).await;
    assert_eq!(r.op_id, "eval-1-heater-powerW-0", "opId-Folge unberührt");
}

/// Node `suspensionOf` (`services/gate/pickup.js:62`): `release` + Detail `profile_invalid` (Wert von `DETAIL.profileInvalid`)
/// → `config_unsafe`, jede andere Freigabe-Sperre → `not_released`. Vorher verglich Rust mit „profileInvalid“.
#[test]
fn suspension_of_profil_ungueltig_heisst_config_unsafe() {
    use dvhub_gate::sinks::pickup::suspension_of;
    for (rel, want) in [
        (ReleaseState::ProfileInvalid, "config_unsafe"),
        (ReleaseState::SetupIncomplete, "not_released"),
        (ReleaseState::NotIdentified, "not_released"),
        (ReleaseState::IdentityMismatch, "not_released"),
    ] {
        assert_eq!(suspension_of(Some(pickup_verdict(Some(false), Some(false), rel))), Some(want), "{rel:?}");
    }
    assert_eq!(suspension_of(Some(pickup_verdict(Some(true), Some(false), ReleaseState::ProfileInvalid))), Some("not_halt"));
    assert_eq!(suspension_of(Some(pickup_verdict(Some(false), Some(true), ReleaseState::ProfileInvalid))), Some("read_only"));
    assert_eq!(suspension_of(None), Some("gate_error"));
}

//! Codex-Review zu f5ef6ff (P1 T1) als Tests – gegen f5ef6ff/23280a0 rot.

mod common;
use common::*;
use dvhub_gate::{ReadBack, sungrow_policies};
use dvhub_record::write::Outcome;

fn with_sungrow() -> Harness {
    Harness::with_extra(|p| {
        let s = sungrow_policies();
        for (d, pt) in s.keys() {
            p.insert(&d, &pt, s.get(&d, &pt).cloned().expect("pol"));
        }
    })
}

#[test]
fn p1_sungrow_modus_und_befehl_nur_exakt_gleich() {
    // Toleranz 1.0 machte External (3) und VPP (4) „gleich“: der Durchgang hätte einen fremden Modus 4 als
    // eigenen genommen und mit 0 überschrieben.
    let s = sungrow_policies();
    for d in ["sungrow-master", "sungrow-slave"] {
        let mode = s.get(d, "emsMode").expect("mode");
        assert!(!mode.same(&num(3.0), &num(4.0)), "{d} Modus 3 ≠ 4");
        assert!(!mode.same(&num(2.0), &num(3.0)), "{d} Modus 2 ≠ 3");
        let cmd = s.get(d, "emsCmd").expect("cmd");
        assert!(!cmd.same(&num(204.0), &num(205.0)), "{d} Befehl exakt");
        let hb = s.get(d, "heartbeat").expect("hb");
        assert!(!hb.same(&num(30.0), &num(31.0)), "{d} Herzschlag exakt");
    }
}

#[tokio::test]
async fn p1_fremder_modus_wird_im_durchgang_nicht_ueberschrieben() {
    let h = with_sungrow();
    assert_eq!(send(&h.gate, intent("sungrow-master", "emsMode", 3.0, "eos")).await.outcome, Outcome::Ok);
    h.sink.set_readback("sungrow-master", "emsMode", ReadBack::Value(num(4.0))); // VPP hat übernommen
    let n = h.sink.writes().len();
    let r = h.gate.enter_halt("api", tick(1)).await;
    assert_eq!(h.sink.writes().len(), n, "kein Write an einen fremden Modus: {:?}", &h.sink.writes()[n..]);
    let x = r.results.iter().find(|x| x.device == "sungrow-master" && x.point == "emsMode").expect("mode");
    assert_eq!(x.detail.as_deref(), Some("not_dvhub_state"));
}

#[tokio::test]
async fn p2_durchgang_folgt_order_folgegeraet_vor_fuehrungsgeraet_befehl_vor_modus() {
    // Vorher lief der Durchgang in Schlüsselreihenfolge: Master-Befehl, Master-Modus, Slave-Befehl, Slave-Modus
    // – das Führungsgerät ging in Self-consumption, bevor das Folgegerät gestoppt war.
    let h = with_sungrow();
    for d in ["sungrow-master", "sungrow-slave"] {
        assert_eq!(send(&h.gate, intent(d, "emsCmd", 170.0, "eos")).await.outcome, Outcome::Ok);
        assert_eq!(send(&h.gate, intent(d, "emsMode", 2.0, "eos")).await.outcome, Outcome::Ok);
    }
    let n = h.sink.writes().len();
    h.gate.enter_halt("api", tick(1)).await;
    let seq: Vec<_> = h.sink.writes()[n..].iter().map(|w| (w.device.clone(), w.point.clone(), w.value.clone())).collect();
    let e = |d: &str, p: &str, v: f64| (d.to_string(), p.to_string(), num(v));
    assert_eq!(
        seq,
        vec![
            e("sungrow-slave", "emsCmd", 204.0),
            e("sungrow-master", "emsCmd", 204.0),
            e("sungrow-slave", "emsMode", 0.0),
            e("sungrow-master", "emsMode", 0.0)
        ]
    );
}

#[tokio::test]
async fn p2_nach_dem_aufheben_wird_ein_nie_neutralisierter_wert_neu_geschrieben() {
    // minSocPct = 60 (Besitz, bestätigt), Not-Halt (H-8: kein Write), von Hand auf 30, Aufheben: dieselbe Vorgabe
    // 60 darf nicht als „unverändert“ verschluckt werden – der Cache ist seit dem Not-Halt nicht mehr belegt.
    let h = Harness::new();
    assert_eq!(send(&h.gate, intent("inverter", "minSocPct", 60.0, "eos_optimization")).await.outcome, Outcome::Ok);
    h.gate.enter_halt("api", tick(1)).await;
    assert!(h.gate.resume("api").await);
    let r = send(&h.gate, intent("inverter", "minSocPct", 60.0, "eos_optimization")).await;
    assert_eq!(r.outcome, Outcome::Ok, "nach dem Not-Halt erneut schreiben: {r:?}");
    // Danach gilt der Cache wieder.
    assert_eq!(send(&h.gate, intent("inverter", "minSocPct", 60.0, "eos_optimization")).await.outcome, Outcome::SkippedUnchanged);
}

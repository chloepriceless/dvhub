//! Review 5293002 [P3]: Was das Tor schreibt, muss Rust wieder lesen können. Ein leerer Host ist kein Host (sonst
//! `wire.host: ""`, das `check_form` ablehnt); ein Funktionscode außerhalb 1–127 ist nicht kodierbar.

mod common;
use common::*;
use dvhub_record::write::{Layer, Outcome, WriteEvent};

fn mit(f: impl FnOnce(&mut dvhub_config::profile::WriteConf)) -> Harness {
    Harness::with_extra(|p| {
        let mut x = p.get("inverter", "gridSetpointW").cloned().expect("pol");
        if let Some(w) = x.write.as_mut() {
            f(w);
        }
        p.insert("inverter", "gridSetpointW", x);
    })
}

#[test]
fn leerer_host_ist_kein_host() {
    let h = mit(|w| w.conn.host = Some(String::new()));
    let pol = h.gate.policy("inverter", "gridSetpointW").expect("pol");
    let w = pol.wire_op("inverter", "gridSetpointW", &num(-40.0)).expect("kodierbar");
    assert_eq!(w.wire.host, None);
}

#[tokio::test]
async fn funktionscode_ausserhalb_ist_nicht_kodierbar() {
    for fc in [0u8, 128] {
        // Ladestrom ist int16 (Einzel-Write): dort gilt der Funktionscode aus dem Profil.
        let h = Harness::with_extra(|p| {
            let mut x = p.get("inverter", "chargeCurrentA").cloned().expect("pol");
            if let Some(w) = x.write.as_mut() {
                w.fc = Some(fc);
            }
            p.insert("inverter", "chargeCurrentA", x);
        });
        let r = send(&h.gate, intent("inverter", "chargeCurrentA", 10.0, "rule:x")).await;
        assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedGate, Some("encode")), "fc {fc}");
        assert_eq!(h.sink.attempts(), 0);
    }
}

#[tokio::test]
async fn jede_geschriebene_zeile_ist_lesbar() {
    // Draht-Ereignisse aus dem echten Victron-Profil: Zeile schreiben, mit allen Formregeln zurücklesen.
    let h = Harness::new();
    send(&h.gate, intent("inverter", "gridSetpointW", -40.0, "rule:x")).await;
    send(&h.gate, intent("inverter", "chargeCurrentA", 10.0, "rule:x")).await;
    let ev = h.events();
    assert!(ev.iter().any(|e| e.layer == Layer::Wire));
    for e in ev {
        let line = dvhub_record::to_line(&e).expect("ser");
        let back: WriteEvent = dvhub_record::write::parse_event(&line).expect("lesbar");
        assert_eq!(back, e);
    }
}

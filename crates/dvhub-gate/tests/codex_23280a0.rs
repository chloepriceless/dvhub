//! Codex-Review zu 23280a0 (T2) und 703066a als Tests – Besitzregister mit Obergrenze.

mod common;
use common::*;
use dvhub_gate::owner::{MAX_UNCERTAIN, Register};
use dvhub_gate::{Delivery, ReadBack, SinkError};
use dvhub_record::write::Outcome;

#[tokio::test]
async fn p1_gekuerzte_kandidaten_widerlegen_den_besitz_im_durchgang_nicht() {
    // 2704: Vorher-Wert 24 000 W, dann 40 verschiedene Writes ohne Quittung. Die Rücklesung zeigt einen der
    // gekürzten (ältesten) Werte – das ist womöglich DVhubs Wert: nicht senden, Besitz und Vorher-Wert halten.
    let h = Harness::new();
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    for i in 0..40 {
        h.sink.fail_next(SinkError::Unknown("modbus timeout".into()));
        send(&h.gate, intent("inverter", "maxDischargeW", 1000.0 + 100.0 * f64::from(i), "peak_shaving")).await;
    }
    let o = h.gate.owned("inverter", "maxDischargeW").await.expect("besitz");
    assert!(o.truncated && o.uncertain.len() == MAX_UNCERTAIN);
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(1000.0))); // erster, gekürzter Wert
    let n = h.sink.writes().len();
    let r = h.gate.enter_halt("api", tick(1)).await;
    let x = r.results.iter().find(|x| x.point == "maxDischargeW").expect("2704");
    assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::SkippedNotOwned, Some("ownership_unknown")));
    assert_eq!(h.sink.writes().len(), n);
    let o = h.gate.owned("inverter", "maxDischargeW").await.expect("Besitz bleibt");
    assert_eq!(o.before, Some(num(24000.0)), "Vorher-Wert bleibt");
}

#[test]
fn p2_kandidaten_bleiben_bis_der_ausgang_feststeht() {
    let mut reg = Register::default();
    for i in 0..MAX_UNCERTAIN {
        reg.note("d", "p", num(i as f64), Delivery::Unknown, "s", 0, None);
    }
    let full = reg.get("d", "p").map(|o| o.uncertain.clone()).expect("besitz");
    assert_eq!(full.len(), MAX_UNCERTAIN);
    // Ein abgelehnter neuer Versuch verdrängt keinen alten Kandidaten.
    reg.begin("d", "p", num(999.0), "s", 0, None);
    reg.finish("d", "p", &num(999.0), Delivery::Rejected);
    let o = reg.get("d", "p").expect("besitz");
    assert_eq!((o.uncertain.clone(), o.truncated), (full.clone(), false), "nachweislich nicht angekommen ändert nichts");
    // Die Wiederholung eines vorhandenen Werts ohne Quittung kürzt nicht.
    reg.note("d", "p", num(5.0), Delivery::Unknown, "s", 0, None);
    let o = reg.get("d", "p").expect("besitz");
    assert_eq!((o.uncertain.len(), o.truncated), (MAX_UNCERTAIN, false));
    assert_eq!(o.uncertain.last(), Some(&num(5.0)), "der jüngste Versuch zählt");
}

#[test]
fn p2_703066a_bestaetigter_wert_bleibt_kandidat_nach_dem_not_halt() {
    let mut reg = Register::default();
    reg.note("d", "p", num(3000.0), Delivery::Acked, "s", 0, None);
    for i in 0..MAX_UNCERTAIN {
        reg.note("d", "p", num(10_000.0 + i as f64), Delivery::Unknown, "s", 0, None);
    }
    reg.unsettle_all();
    let o = reg.get("d", "p").expect("besitz");
    assert!(o.candidates().any(|c| *c == num(3000.0)), "bestätigter Wert bleibt Eigentumsbeleg");
    assert_eq!(o.settled(), None, "aber nicht mehr „unverändert“");
    reg.note("d", "p", num(3000.0), Delivery::Acked, "s", 0, None);
    assert_eq!(reg.get("d", "p").and_then(|o| o.settled().cloned()), Some(num(3000.0)), "quittiert: wieder belegt");
}

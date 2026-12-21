//! Codex 7f4cfe5 [P1] (4. Runde, offen seit 10.11.): Besitz geht bei einer Config-Änderung verloren,
//! die nur Zeitlimit, Lebenszeichen-Takt oder Kommentar betrifft. Physisches Ziel und Kodierung bleiben
//! gleich → Besitz und Rücksetzwert müssen bleiben (wie Node `setPolicies`: nur Senke/Ressource zählen,
//! `services/gate/index.js:317-323@8c0f34ea`).

mod common;
use common::*;
use dvhub_gate::ReadBack;
use dvhub_record::write::Outcome;

fn reload(h: &Harness, f: impl FnOnce(&mut dvhub_config::profile::WriteConf)) -> impl std::future::Future<Output = ()> + '_ {
    let mut p = victron_policies();
    let mut x = p.get("inverter", "maxDischargeW").cloned().expect("pol");
    if let Some(w) = x.write.as_mut() {
        f(w);
    }
    p.insert("inverter", "maxDischargeW", x);
    h.gate.set_policies(p)
}

#[tokio::test]
async fn nur_zeitlimit_geaendert_besitz_und_ruecksetzwert_bleiben() {
    let h = Harness::new();
    // 2704: vor DVhubs erstem Befehl stand 24 000 W.
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    assert_eq!(send(&h.gate, intent("inverter", "maxDischargeW", 0.0, "peak_shaving")).await.outcome, Outcome::Ok);
    reload(&h, |w| {
        w.conn.timeout_ms = Some(2500);
        w.keepalive_ms = Some(9000.0);
        w.extra.insert("_comment".into(), "neuer Kommentar".into());
    })
    .await;
    let o = h.gate.owned("inverter", "maxDischargeW").await.expect("Besitz bleibt bei reiner Zeitlimit-Änderung");
    assert_eq!(o.before, Some(num(24000.0)), "Rücksetzwert bleibt");
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(0.0)));
    let r = h.gate.enter_halt("api", tick(1)).await;
    let x = r.results.iter().find(|x| x.point == "maxDischargeW").expect("2704");
    assert_eq!((x.outcome, x.detail.as_deref()), (Outcome::Ok, None), "neutralisiert statt not_controlled");
    let last = h.sink.writes().last().cloned().expect("write");
    assert_eq!((last.point.as_str(), last.value.clone()), ("maxDischargeW", num(24000.0)));
    assert_eq!(last.timeout_ms, Some(2500), "der Write nimmt schon das neue Zeitlimit");
}

#[tokio::test]
async fn neue_kodierung_verwirft_den_besitz_weiter() {
    // Gegenprobe: ändert sich die Kodierung (Skala), gehört der gemerkte Wert zu einem anderen Ziel.
    let h = Harness::new();
    h.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    assert_eq!(send(&h.gate, intent("inverter", "maxDischargeW", 0.0, "peak_shaving")).await.outcome, Outcome::Ok);
    reload(&h, |w| w.scale = Some(1.0)).await;
    assert!(h.gate.owned("inverter", "maxDischargeW").await.is_none(), "andere Skala = anderes Ziel");
    // Ebenso Adresse und Unit-ID.
    let h2 = Harness::new();
    h2.sink.set_readback("inverter", "maxDischargeW", ReadBack::Value(num(24000.0)));
    assert_eq!(send(&h2.gate, intent("inverter", "maxDischargeW", 0.0, "peak_shaving")).await.outcome, Outcome::Ok);
    reload(&h2, |w| w.conn.unit_id = Some(239)).await;
    assert!(h2.gate.owned("inverter", "maxDischargeW").await.is_none(), "andere Unit-ID = anderes Gerät");
}

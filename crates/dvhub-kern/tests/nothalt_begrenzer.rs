//! Not-Halt gegen wartende Aufträge des Einspeise-Begrenzers: echter Kern, echter Begrenzer, am Not-Halt-Haken über
//! `CapHooks` wie im Betrieb (Befund „wartende DV-Begrenzung“).

mod common;

use common::{Lauf, lauf};
use dvhub_kern::emergency_stop::Actor;
use dvhub_watch::feed_in_cap::{FeedInCap, FeedInCapEnv, MeterView};
use dvhub_watch::feed_in_limit_arbiter::{ApplyLimit, FeedInLimitArbiter};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

struct KeinCapEnv;
impl FeedInCapEnv for KeinCapEnv {
    fn config(&self) -> Value {
        json!({})
    }
    fn transport_type(&self) -> Option<String> {
        Some("modbus".into())
    }
    fn grid_export_w(&self) -> Option<f64> {
        None
    }
    fn meter(&self) -> MeterView {
        MeterView::default()
    }
    fn set_warning(&self, _id: &str, _msg: Option<String>) {}
    fn push_log(&self, _event: &str, _data: Value, _level: Option<&str>) {}
    fn time_de(&self, _wall_ms: f64) -> String {
        String::new()
    }
}

/// `nachlauf`: Zeit zwischen dem Ende des Writes im Kern und dem Vermerk im Begrenzer (im Betrieb: anderer Thread).
async fn anlage(name: &str, nachlauf: Duration) -> (Lauf, Arc<FeedInLimitArbiter>) {
    let cfg = json!({
        "victron": {"transport": "modbus"},
        "controlWrite": {
            "dvFeedInLimitW": {"enabled": true, "address": 2706, "scale": 100},
            "gridSetpointW": {"enabled": true, "address": 2700, "fc": 6, "signed": true}
        },
        "schedule": {"rules": []}
    });
    let l = lauf(name, cfg).await;
    l.leser.set(2706, &[90]);
    let k = l.kern.clone();
    let apply: ApplyLimit = Arc::new(move |w, valid| {
        let k = k.clone();
        Box::pin(async move {
            let r = k.apply_dv_feed_in_limit_if(w, valid).await.map_err(|e| e.message);
            tokio::time::sleep(nachlauf).await;
            r
        })
    });
    let arb = Arc::new(FeedInLimitArbiter::new(apply, None, None));
    let cap = Arc::new(FeedInCap::new(Arc::new(KeinCapEnv), Some(arb.clone()), Arc::new(l.clock.clone())));
    l.kern.ctx.ports.feed_in_limit.install(Arc::new(dvhub_watch::betrieb::CapHooks { cap, arbiter: arb.clone() }));
    (l, arb)
}

fn grenzen(l: &Lauf) -> Vec<f64> {
    l.spur.take().into_iter().filter(|w| w.0 == "dvFeedInLimitW").map(|w| w.1).collect()
}

/// Der Auftrag (3.000 W) wartet auf die Kern-Sperre, der Not-Halt steht vor ihm in der Schlange: danach gilt 6.000 W und
/// es geht nichts mehr raus.
#[tokio::test]
async fn wartender_auftrag_schreibt_nach_dem_not_halt_nicht() {
    let (l, arb) = anlage("begrenzer-wartet", Duration::ZERO).await;
    arb.set("fixed", Some(6000.0)).await.expect("feste Grenze");
    assert_eq!(grenzen(&l), vec![6000.0]);

    let takt = l.kern.st.lock().await; // ein laufender Regeltakt
    let k = l.kern.clone();
    let halt = tokio::spawn(async move { k.set_emergency_stop(true, &Actor::default()).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let auftrag = arb.set("dv", Some(3000.0));
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(takt);
    assert_eq!(halt.await.expect("Not-Halt").0, 200);
    tokio::time::timeout(Duration::from_secs(5), auftrag).await.expect("hängt nicht").expect("kein Fehler");
    let w = grenzen(&l);
    assert!(!w.contains(&3000.0), "DV-Vorgabe nach dem Not-Halt geschrieben: {w:?}");

    // Aufgehoben: die weiter geltende Vorgabe kommt mit dem nächsten Aufruf wieder.
    l.kern.set_emergency_stop(false, &Actor::default()).await;
    arb.set("dv", Some(3000.0)).await.expect("wieder");
    assert_eq!(grenzen(&l).last(), Some(&3000.0));
}

/// Wie oben, dazu ein eigener Netz-Sollwert, dessen Rücknahme zuerst kommt: auch solange die läuft, rutscht der Auftrag nicht durch.
#[tokio::test]
async fn wartender_auftrag_schreibt_auch_nach_eigenem_netz_sollwert_nicht() {
    let (l, arb) = anlage("begrenzer-sollwert", Duration::ZERO).await;
    arb.set("fixed", Some(6000.0)).await.expect("feste Grenze");
    let mut takt = l.kern.st.lock().await;
    let r = l.kern.apply_control_target(&mut takt, "gridSetpointW", -500.0, "test", &dvhub_kern::regeltakt::Origin::default()).await;
    assert_eq!(r["ok"], true, "{r}");
    l.leser.set(2700, &[(-500i16) as u16]);
    l.spur.take();
    let k = l.kern.clone();
    let halt = tokio::spawn(async move { k.set_emergency_stop(true, &Actor::default()).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let auftrag = arb.set("dv", Some(3000.0));
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(takt);
    assert_eq!(halt.await.expect("Not-Halt").0, 200);
    tokio::time::timeout(Duration::from_secs(5), auftrag).await.expect("hängt nicht").expect("kein Fehler");
    let w = l.spur.take();
    assert!(w.iter().any(|w| w.0 == "gridSetpointW"), "eigener Sollwert zurückgenommen: {w:?}");
    assert!(!w.iter().any(|w| w.0 == "dvFeedInLimitW" && w.1 == 3000.0), "DV-Vorgabe nach dem Not-Halt geschrieben: {w:?}");
}

/// Der Auftrag kommt knapp vor dem Not-Halt dran: geschrieben, aber noch nicht als „angewandt“ vermerkt. Die Rücknahme
/// darf dann nicht als „unverändert“ entfallen.
#[tokio::test]
async fn auftrag_knapp_vor_dem_not_halt_wird_zurueckgenommen() {
    let (l, arb) = anlage("begrenzer-knapp", Duration::from_millis(100)).await;
    arb.set("fixed", Some(6000.0)).await.expect("feste Grenze");
    grenzen(&l);
    let takt = l.kern.st.lock().await;
    let auftrag = arb.set("dv", Some(3000.0));
    tokio::time::sleep(Duration::from_millis(20)).await;
    let k = l.kern.clone();
    let halt = tokio::spawn(async move { k.set_emergency_stop(true, &Actor::default()).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(takt);
    halt.await.expect("Not-Halt");
    auftrag.await.expect("ok");
    assert_eq!(grenzen(&l).last(), Some(&6000.0), "am Ende gilt die feste Grenze");
    // Vermerk stimmt: dieselbe Grenze nach dem Aufheben ist wirklich ein Write.
    l.kern.set_emergency_stop(false, &Actor::default()).await;
    arb.set("dv", Some(3000.0)).await.expect("wieder");
    assert_eq!(grenzen(&l), vec![3000.0]);
}

/// Streng → locker → streng, während der lockere Auftrag noch auf den Kern wartet. `applied` steht da noch
/// auf streng; die erneute Anforderung darf trotzdem nicht als „unverändert“ entfallen.
#[tokio::test]
async fn strengere_grenze_bleibt_bei_laufendem_auftrag_erhalten() {
    let (l, arb) = anlage("begrenzer-streng", Duration::ZERO).await;
    arb.set("fixed", Some(6000.0)).await.expect("feste Grenze");
    arb.set("dv", Some(3000.0)).await.expect("streng");
    grenzen(&l);
    let takt = l.kern.st.lock().await;
    let locker = arb.set("dv", None);
    let streng = arb.set("dv", Some(3000.0));
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(takt);
    locker.await.expect("locker");
    streng.await.expect("streng");
    assert_eq!(grenzen(&l), vec![6000.0, 3000.0], "am Ende steht die strenge Grenze im Gerät");
    // Ruhezustand: dieselbe Vorgabe schreibt nicht mehr.
    for _ in 0..3 {
        arb.set("dv", Some(3000.0)).await.expect("ok");
    }
    assert_eq!(grenzen(&l), Vec::<f64>::new());
}

/// Dieselbe Folge, aber der Not-Halt steht vor ihr: nur seine eigene Rücknahme geht raus.
#[tokio::test]
async fn erneut_angeforderte_strenge_grenze_schreibt_im_not_halt_nicht() {
    let (l, arb) = anlage("begrenzer-streng-halt", Duration::ZERO).await;
    arb.set("fixed", Some(6000.0)).await.expect("feste Grenze");
    arb.set("dv", Some(3000.0)).await.expect("streng");
    grenzen(&l);
    let takt = l.kern.st.lock().await;
    let k = l.kern.clone();
    let halt = tokio::spawn(async move { k.set_emergency_stop(true, &Actor::default()).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let locker = arb.set("dv", None);
    let streng = arb.set("dv", Some(3000.0));
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(takt);
    assert_eq!(halt.await.expect("Not-Halt").0, 200);
    locker.await.expect("locker");
    streng.await.expect("streng");
    assert_eq!(grenzen(&l), vec![6000.0], "nur die Rücknahme des Not-Halts");
}

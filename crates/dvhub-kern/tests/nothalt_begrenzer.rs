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
            let r = k.apply_dv_feed_in_limit_if(w, valid).await.map_err(|e| dvhub_core::PortError::from(e).into());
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

fn unklar(l: &Lauf, an: bool) {
    let mut f = l.spur.fail.lock().expect("Sperre");
    f.clear();
    if an {
        f.insert("dvFeedInLimitW".into(), ("modbus timeout".into(), None));
    }
}

/// C-2: Das Gerät übernimmt 3000 W, die Antwort kommt nicht. Der Not-Halt nimmt die Grenze trotzdem zurück.
#[tokio::test]
async fn grenze_ohne_antwort_wird_im_not_halt_zurueckgenommen() {
    let (l, arb) = anlage("begrenzer-unklar", Duration::ZERO).await;
    unklar(&l, true);
    arb.set("dv", Some(3000.0)).await.expect_err("Zeitüberschreitung");
    l.leser.set(2706, &[30]);
    unklar(&l, false);
    assert_eq!(grenzen(&l), vec![3000.0]);
    let (_, r) = l.kern.set_emergency_stop(true, &Actor::default()).await;
    assert_eq!(grenzen(&l), vec![9000.0], "Kundenwert nicht zurückgestellt: {r}");
    assert_eq!(r["release"]["open"], false, "{r}");
}

/// Gegenstück: Scheitert schon das Sichern des Kundenwerts, ging nichts hinaus; der Not-Halt schreibt nichts.
#[tokio::test]
async fn nie_gesendete_grenze_loest_im_not_halt_keinen_write_aus() {
    let (l, arb) = anlage("begrenzer-ungesendet", Duration::ZERO).await;
    arb.set("fixed", Some(6000.0)).await.expect("feste Grenze");
    grenzen(&l);
    let cfg = l.kern.st.lock().await.ctrl["_dvSeqSaved"].take();
    assert_eq!(cfg["dvFeedInLimitW"], 9000);
    l.leser.fail.lock().expect("Sperre").insert(2706, "timeout".into());
    arb.set("dv", Some(3000.0)).await.expect_err("nicht lesbar");
    let (_, r) = l.kern.set_emergency_stop(true, &Actor::default()).await;
    assert_eq!(grenzen(&l), Vec::<f64>::new(), "{r}");
    assert_eq!(r["devices"]["feedInLimit"]["skipped"], "unchanged", "{r}");
}

/// C-2, ohne Not-Halt: Teilgrenze ohne Antwort, DVhub regelt ersatzweise ganz ab. Gibt der Vermarkter dann 100 % frei, darf keine Grenze
/// stehen bleiben.
#[tokio::test]
async fn teilgrenze_ohne_antwort_wird_bei_100_prozent_zurueckgestellt() {
    let (l, arb) = anlage("begrenzer-frei", Duration::ZERO).await;
    unklar(&l, true);
    let dv = |pct: i64| json!({"pct": pct, "reason": "luox", "refW": 10_000});
    let r = l.kern.dv_command("dv_limit_pct", &dv(30)).await.expect("Befehl");
    assert_eq!(r["mode"], "limit", "{r}");
    for _ in 0..500 {
        if l.kern.st.lock().await.ctrl["forcedOff"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(l.kern.st.lock().await.ctrl["forcedOff"], true, "Ersatz: ganz abregeln");
    l.leser.set(2706, &[30]);
    unklar(&l, false);
    let r = l.kern.dv_command("dv_limit_pct", &dv(100)).await.expect("Befehl");
    assert_eq!((r["mode"].clone(), r["forcedOff"].clone()), (json!("full"), json!(false)));
    // Takt der festen Einspeisegrenze (alle 5 s, hier ohne feste Grenze).
    arb.set("fixed", None).await.expect("Takt");
    assert_eq!(arb.sources(), json!({}), "Vorgabe des Vermarkters gilt noch");
    assert_eq!(grenzen(&l).last(), Some(&9000.0), "Kundenwert zurückgestellt");
}

//! Begrenzer-Schiedsrichter: Fälle, die die Node-Vektoren nicht abdecken.

use dvhub_watch::feed_in_limit_arbiter::{FeedInLimitArbiter, IsPaused, PushLog};
use serde_json::Value as J;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type Geteilt<T> = Arc<Mutex<Vec<T>>>;

fn rig() -> (FeedInLimitArbiter, Arc<AtomicBool>, Geteilt<String>, Geteilt<Option<f64>>) {
    let paused = Arc::new(AtomicBool::new(false));
    let logs = Arc::new(Mutex::new(Vec::new()));
    let writes = Arc::new(Mutex::new(Vec::new()));
    let w = writes.clone();
    let l = logs.clone();
    let p = paused.clone();
    let log: PushLog = Arc::new(move |ev: &str, _d: J, _s: Option<&str>| l.lock().expect("l").push(ev.to_string()));
    let is_paused: IsPaused = Arc::new(move || p.load(Ordering::SeqCst));
    let a = FeedInLimitArbiter::new(
        Arc::new(move |x, _| {
            w.lock().expect("l").push(x);
            Box::pin(async { Ok(()) })
        }),
        Some(log),
        Some(is_paused),
    );
    (a, paused, logs, writes)
}

#[tokio::test(flavor = "current_thread")]
async fn sperrmeldung_je_quelle_einmal_je_not_halt() {
    let (a, paused, logs, writes) = rig();
    paused.store(true, Ordering::SeqCst);
    a.set("dv", Some(3000.0)).await.expect("ok");
    a.set("dv", Some(2000.0)).await.expect("ok");
    let gesperrt = |l: &Arc<Mutex<Vec<String>>>| l.lock().expect("l").iter().filter(|e| *e == "feed_in_limit_blocked_nothalt").count();
    assert_eq!(gesperrt(&logs), 1, "einmal je Quelle");
    assert!(writes.lock().expect("l").is_empty(), "im Not-Halt kein Write");
    // Aufheben: der nächste Aufruf ohne Not-Halt schreibt und vergisst die Meldungen.
    paused.store(false, Ordering::SeqCst);
    a.set("dv", Some(2500.0)).await.expect("ok");
    assert_eq!(*writes.lock().expect("l"), vec![Some(2500.0)]);
    paused.store(true, Ordering::SeqCst);
    a.set("dv", Some(1000.0)).await.expect("ok");
    assert_eq!(gesperrt(&logs), 2, "neuer Not-Halt meldet wieder");
}

#[tokio::test(flavor = "current_thread")]
async fn reapply_schreibt_ohne_aenderung_ohne_grenze_nichts() {
    let (a, _p, _l, writes) = rig();
    a.reapply().await.expect("ok");
    assert!(writes.lock().expect("l").is_empty());
    a.set("fixed", Some(6000.4)).await.expect("ok");
    a.reapply().await.expect("ok");
    assert_eq!(*writes.lock().expect("l"), vec![Some(6000.0), Some(6000.0)]);
    // Ungültige Zahl zählt nicht als Grenze (JS Math.max(0, NaN) = NaN, smallestLimit überspringt).
    a.set("dv", Some(f64::NAN)).await.expect("ok");
    assert_eq!(a.effective(), Some(6000.0));
    // Negative Grenze → 0.
    a.set("dv", Some(-5.0)).await.expect("ok");
    assert_eq!(a.effective(), Some(0.0));
}

/// Läuft noch ein Auftrag, der am Ende nichts ändert, schreibt die Wiederholung nicht und meldet dessen Ergebnis.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn wiederholung_bei_laufendem_auftrag_schreibt_nur_bei_abweichung() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let fehler = Arc::new(AtomicBool::new(false));
    let (w, f) = (writes.clone(), fehler.clone());
    let a = FeedInLimitArbiter::new(
        Arc::new(move |x, _| {
            let (w, f) = (w.clone(), f.clone());
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                w.lock().expect("l").push(x);
                if f.load(Ordering::SeqCst) { Err("Gerät weg".to_string().into()) } else { Ok(()) }
            })
        }),
        None,
        None,
    );
    a.set("dv", Some(3000.0)).await.expect("ok");
    let r = a.reapply();
    let s = a.set("dv", Some(3000.0));
    r.await.expect("ok");
    s.await.expect("ok");
    assert_eq!(*writes.lock().expect("l"), vec![Some(3000.0); 2], "Wiederholung ohne eigenen Write");
    fehler.store(true, Ordering::SeqCst);
    let r = a.reapply();
    let s = a.set("dv", Some(3000.0));
    assert!(r.await.is_err());
    assert_eq!(s.await, Err("Gerät weg".to_string()), "Fehler bleibt sichtbar");
    // Nach dem Fehler ist unbekannt, was am Gerät gilt (C-2): der wartende Auftrag versucht es selbst.
    assert_eq!(writes.lock().expect("l").len(), 4);
}

/// Begrenzer, dessen Writes am Gerät ankommen, solange `stumm` gesetzt ist aber keine Antwort liefern.
fn ohne_antwort() -> (FeedInLimitArbiter, Arc<AtomicBool>, Geteilt<Option<f64>>) {
    let (writes, stumm) = (Geteilt::default(), Arc::new(AtomicBool::new(false)));
    let (w, s) = (writes.clone(), stumm.clone());
    let a = FeedInLimitArbiter::new(
        Arc::new(move |x, _| {
            w.lock().expect("l").push(x);
            let r = if s.load(Ordering::SeqCst) { Err("modbus timeout".to_string().into()) } else { Ok(()) };
            Box::pin(async move { r })
        }),
        None,
        None,
    );
    (a, stumm, writes)
}

/// Nach einem Write ohne Antwort ist unbekannt, was gilt: auch die Grenze von vorher wird wieder geschrieben.
#[tokio::test(flavor = "current_thread")]
async fn nach_write_ohne_antwort_gilt_der_alte_stand_nicht_mehr() {
    let (a, stumm, writes) = ohne_antwort();
    a.set("fixed", Some(6000.0)).await.expect("ok");
    stumm.store(true, Ordering::SeqCst);
    a.set("dv", Some(3000.0)).await.expect_err("keine Antwort");
    stumm.store(false, Ordering::SeqCst);
    a.set("dv", None).await.expect("ok");
    assert_eq!(*writes.lock().expect("l"), vec![Some(6000.0), Some(3000.0), Some(6000.0)]);
    a.set("dv", None).await.expect("ok");
    assert_eq!(writes.lock().expect("l").len(), 3, "bestätigt: kein weiterer Write");
}

/// Dasselbe für die Rücknahme im Not-Halt: Kam sie ohne Antwort an, wird dieselbe Vorgabe nach dem Aufheben neu geschrieben.
#[tokio::test(flavor = "current_thread")]
async fn ruecknahme_ohne_antwort_laesst_den_stand_offen() {
    let (a, _stumm, writes) = ohne_antwort();
    a.set("dv", Some(3000.0)).await.expect("ok");
    assert_eq!(a.emergency_stop_limit(), Some(None));
    assert_eq!(a.emergency_stop_written(Err("modbus timeout".into())).expect("Ergebnis")["ok"], false);
    a.set("dv", Some(3000.0)).await.expect("ok");
    assert_eq!(*writes.lock().expect("l"), vec![Some(3000.0); 2]);
}

/// Hat das Tor nachweislich nichts gesendet, gilt der alte Stand weiter: kein zusätzlicher Write.
#[tokio::test(flavor = "current_thread")]
async fn nie_gesendeter_write_laesst_den_alten_stand_gelten() {
    let writes = Geteilt::default();
    let w = writes.clone();
    let a = FeedInLimitArbiter::new(
        Arc::new(move |x, _| {
            w.lock().expect("l").push(x);
            let nie = || dvhub_core::PortError::Rejected { code: "not_applied".into(), message: Some("nur lesend".into()) };
            let r = if x == Some(3000.0) { Err(nie().into()) } else { Ok(()) };
            Box::pin(async move { r })
        }),
        None,
        None,
    );
    a.set("fixed", Some(6000.0)).await.expect("ok");
    a.set("dv", Some(3000.0)).await.expect_err("nicht gesendet");
    assert_eq!(a.emergency_stop_limit(), None, "es gilt noch die feste Grenze");
    let _ = a.set("dv", None).await; // ohne eigenen Write: Ergebnis des Vorgängers
    assert_eq!(*writes.lock().expect("l"), vec![Some(6000.0), Some(3000.0)]);
}

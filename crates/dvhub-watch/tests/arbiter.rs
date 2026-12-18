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
                if f.load(Ordering::SeqCst) { Err("Gerät weg".into()) } else { Ok(()) }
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
    assert_eq!(s.await, Err("Gerät weg".to_string()), "Fehler des Vorgängers bleibt sichtbar");
    assert_eq!(writes.lock().expect("l").len(), 3);
}

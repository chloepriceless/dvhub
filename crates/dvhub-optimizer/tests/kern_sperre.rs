//! PL-1 (Review 21.12.2026): Während der Kern rechnet, warten andere Zugriffe auf den Motor nicht. Davor hielt der Lauf die
//! Sperre des ganzen Zustands; zwei async-Aufrufer legten beide Worker der Laufzeit still (`serve.rs`), Regeltakt inklusive.
#![allow(clippy::unwrap_used)]

use dvhub_optimizer::jsdate::date_parse;
use dvhub_optimizer::ohm_engine::OhmEngine;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};

const PLAN: &str = "/v1/energy-management/optimization/solution";

/// Aufnahme einer echten Anlage, auf Viertelstunden gestellt (längerer Lauf).
fn load() -> (Arc<OhmEngine>, i64, Value) {
    let f = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine/r005.json");
    let r: Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
    let now = date_parse(r["now"].as_str().unwrap()).unwrap();
    let e = OhmEngine::new(now);
    let mut soc = json!({});
    for ex in r["exchange"].as_array().unwrap() {
        let p = ex["path"].as_str().unwrap();
        if p == "/v1/optimize" {
            soc = ex["body"].clone();
        }
        if ex["method"] == "PUT" {
            let body = if p.ends_with("optimization/interval_sec") { Some(json!(900)) } else { ex.get("body").cloned() };
            assert_eq!(e.handle("PUT", p, body, now).status, 200, "{p}");
        }
    }
    (Arc::new(e), now, soc)
}

/// Dieselbe Laufzeit wie im Betrieb: zwei Worker. Während zehn Läufen fragen vier Tasks ununterbrochen Status und Lösung ab
/// oder stellen eine Einstellung. Hält ein Lauf die Sperre, kommt jeder Task höchstens einmal je Lauf durch.
#[test]
fn abfragen_warten_nicht_auf_den_lauf() {
    const RUNS: u64 = 10;
    const TASKS: u64 = 4;
    let (e, now, soc) = load();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let asked = Arc::new(AtomicU64::new(0));
    let longest = Arc::new(AtomicU64::new(0));
    let run = rt.block_on(async {
        let callers: Vec<_> = (0..TASKS)
            .map(|i| {
                let (e, n, w) = (e.clone(), asked.clone(), longest.clone());
                tokio::spawn(async move {
                    loop {
                        let t = Instant::now();
                        let r = match i {
                            0 => e.handle("PUT", "/v1/config/optimization/interval_sec", Some(json!(900)), now).status,
                            1 => e.handle("GET", PLAN, None, now).status,
                            2 => e.last_unsupported().map_or(200, |_| 501),
                            _ => e.effective_config().is_object().then_some(200).unwrap(),
                        };
                        assert!(r == 200 || (i == 1 && r == 404), "Task {i}: {r}");
                        w.fetch_max(t.elapsed().as_millis() as u64, SeqCst);
                        n.fetch_add(1, SeqCst);
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
            })
            .collect();
        let start = Instant::now();
        let job = tokio::task::spawn_blocking(move || {
            (0..RUNS).for_each(|_| assert_eq!(e.handle("POST", "/v1/optimize", Some(soc.clone()), now).status, 200));
        });
        job.await.unwrap();
        callers.iter().for_each(|t| assert!(!t.is_finished()));
        callers.iter().for_each(|t| t.abort());
        start.elapsed().as_millis()
    });
    let asked = asked.load(SeqCst);
    println!("{RUNS} Läufe in {run} ms, {asked} Abfragen, längste {} ms", longest.load(SeqCst));
    assert!(asked > 2 * RUNS * TASKS, "nur {asked} Abfragen während {RUNS} Läufen in {run} ms");
}

/// Zwei Läufe zugleich: einer nach dem anderen, der zweite beginnt mit dem Plan des ersten, wie nacheinander aufgerufen.
#[test]
fn gleichzeitige_laeufe_laufen_nacheinander() {
    let (one, now, soc) = load();
    let run = |e: &OhmEngine| assert_eq!(e.handle("POST", "/v1/optimize", Some(soc.clone()), now).status, 200);
    run(&one);
    run(&one);
    let (both, ..) = load();
    std::thread::scope(|s| {
        s.spawn(|| run(&both));
        s.spawn(|| run(&both));
    });
    let plan = |e: &OhmEngine| e.handle("GET", PLAN, None, now).body.unwrap()["solution"].clone();
    assert_eq!(plan(&both), plan(&one));
}

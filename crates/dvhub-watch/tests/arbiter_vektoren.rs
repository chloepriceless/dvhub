//! Kreuztest Begrenzer-Schiedsrichter gegen Node 84694cce (`testdata/vectors/services.feed-in-limit-arbiter.jsonl`,
//! aufgezeichnet aus den Node-Tests feed-in-cap, monotone-uhr-feed-in-cap, eebus-application, c2-nothalt-release,
//! nothalt-als-ob-aus, gate-dv-parity).
//!
//! Abspielen auf einer Zeitachse wie aufgezeichnet: Aufrufe in `start`-Reihenfolge, jeder `applyLimit`-Aufruf
//! erledigt sich erst, wenn die Zeitachse seinen `settled`-Punkt erreicht. Verglichen werden: Ergebnis jedes Aufrufs
//! (`$undefined` = geschrieben, `$ref` = dasselbe Ergebnis wie ein anderer Aufruf), die Folge der `applyLimit`-Werte,
//! die Protokollzeilen (als Menge) und die Anzahl der `isPaused`-Abfragen.

use dvhub_gate::sinks::BoxFut;
use dvhub_watch::feed_in_limit_arbiter::{ApplyError, FeedInLimitArbiter, RunResult};
use serde_json::{Value as J, json};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

const DATEI: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/vectors/services.feed-in-limit-arbiter.jsonl");

/// Text mit sortierten Schlüsseln. Die Vektordateien speichern Objekte mit sortierten Schlüsseln
/// (`tools/node-vectors/hook/serialize.mjs` `canonical`; z. B.
/// `{"limitW","source","sources"}`, obwohl `services/feed-in-limit-arbiter.js` `{ source, limitW, sources }` baut);
/// die Reihenfolge in Node ist also nicht aufgezeichnet und wird nicht verglichen (im Neuzug: `sources` `{dv, fixed}`).
fn kanonisch(v: &J) -> String {
    fn sortiert(v: &J) -> J {
        match v {
            J::Object(m) => {
                let b: std::collections::BTreeMap<&String, J> = m.iter().map(|(k, x)| (k, sortiert(x))).collect();
                J::Object(b.into_iter().map(|(k, x)| (k.clone(), x)).collect())
            }
            J::Array(a) => J::Array(a.iter().map(sortiert).collect()),
            x => x.clone(),
        }
    }
    sortiert(v).to_string()
}

fn undef(v: &J) -> bool {
    v.get("$undefined") == Some(&J::Bool(true))
}

fn fehler(v: &J) -> String {
    v.pointer("/$error/message").and_then(J::as_str).unwrap_or("?").to_string()
}

/// Ergebnis eines Aufrufs als Node-Wert.
#[derive(Debug, Clone, PartialEq)]
enum Aus {
    Wert(J),
    Wirft(String),
}

fn node_aus(e: &J, alle: &[J]) -> Aus {
    if let Some(t) = e.get("throws") {
        return Aus::Wirft(fehler(t));
    }
    let r = &e["result"];
    if let Some(n) = r.get("$ref").and_then(J::as_u64) {
        let ziel = alle.iter().find(|x| x["i"].as_u64() == Some(n)).expect("$ref-Ziel");
        return node_aus(ziel, alle);
    }
    if undef(r) { Aus::Wert(J::Null) } else { Aus::Wert(r.clone()) }
}

fn rust_aus(r: RunResult) -> Aus {
    match r {
        Ok(v) => Aus::Wert(v),
        Err(e) => Aus::Wirft(e),
    }
}

#[derive(Default)]
struct Spur {
    apply: Vec<J>,
    logs: Vec<J>,
    paused_calls: usize,
}

struct Sitzung {
    nr: usize,
    src: String,
}

/// Spielt eine Sitzung ab; `Err` = Abweichung.
async fn abspielen(v: &J, nr: usize) -> Result<(usize, usize), String> {
    let s = Sitzung { nr, src: v["src"].as_str().unwrap_or("?").to_string() };
    let events: Vec<J> = v["events"].as_array().cloned().unwrap_or_default();
    // Antworten von applyLimit in Aufruf-Reihenfolge (= settled-Reihenfolge), isPaused in Reihenfolge der Aufrufe.
    let mut applies: Vec<(u64, J, Result<(), String>)> = Vec::new();
    let mut paused: Vec<bool> = Vec::new();
    let mut logs_node: Vec<String> = Vec::new();
    let mut evs = events.clone();
    evs.sort_by_key(|e| e["start"].as_u64().unwrap_or(0));
    for e in &evs {
        for x in e["ext"].as_array().into_iter().flatten() {
            match x["cb"].as_str() {
                Some("0.applyLimit") => {
                    let r = if let Some(t) = x.get("throws") {
                        Err(fehler(t))
                    } else if let Some(rej) = x.pointer("/result/$promise/rejected") {
                        Err(fehler(rej))
                    } else {
                        Ok(())
                    };
                    applies.push((x["settled"].as_u64().unwrap_or(0), x["args"][0].clone(), r));
                }
                Some("0.isPaused") => paused.push(x["result"] == J::Bool(true)),
                Some("0.pushLog") => logs_node.push(kanonisch(&x["args"])),
                _ => {}
            }
        }
    }
    applies.sort_by_key(|a| a.0);
    let opts = &v["args"][0];
    let spur = Arc::new(Mutex::new(Spur::default()));
    let (uhr_tx, uhr_rx) = watch::channel(0u64);
    let antworten = Arc::new(Mutex::new(applies.clone()));
    let sp = spur.clone();
    let apply: dvhub_watch::feed_in_limit_arbiter::ApplyLimit =
        Arc::new(move |w: Option<f64>, _| -> BoxFut<'static, Result<(), ApplyError>> {
            sp.lock().expect("l").apply.push(w.map_or(J::Null, dvhub_watch::feed_in_limit_arbiter::js_num));
            let mut a = antworten.lock().expect("l");
            let (bei, _, r) = if a.is_empty() { (0, J::Null, Err("unerwarteter applyLimit".into())) } else { a.remove(0) };
            let mut rx = uhr_rx.clone();
            Box::pin(async move {
                let _ = rx.wait_for(|t| *t >= bei).await;
                r.map_err(ApplyError::from)
            })
        });
    let sp = spur.clone();
    let log = opts.get("pushLog").map(|_| -> dvhub_watch::feed_in_limit_arbiter::PushLog {
        Arc::new(move |ev: &str, data: J, stufe: Option<&str>| {
            let mut a = vec![json!(ev), data];
            if let Some(st) = stufe {
                a.push(json!(st));
            }
            sp.lock().expect("l").logs.push(J::Array(a));
        })
    });
    let sp = spur.clone();
    let paused_q = Arc::new(Mutex::new(paused.clone()));
    let is_paused = opts.get("isPaused").map(|_| -> dvhub_watch::feed_in_limit_arbiter::IsPaused {
        Arc::new(move || {
            sp.lock().expect("l").paused_calls += 1;
            let mut q = paused_q.lock().expect("l");
            if q.len() > 1 { q.remove(0) } else { q.first().copied().unwrap_or(false) }
        })
    });
    let arb = FeedInLimitArbiter::new(apply, log, is_paused);

    // Zeitachse: Aufruf-Starts und applyLimit-Erledigungen.
    let mut punkte: Vec<(u64, Option<usize>)> = evs.iter().enumerate().map(|(k, e)| (e["start"].as_u64().unwrap_or(0), Some(k))).collect();
    punkte.extend(applies.iter().map(|a| (a.0, None)));
    punkte.sort_by_key(|p| p.0);
    let mut offen: Vec<(usize, BoxFut<'static, Aus>)> = Vec::new();
    let mut sofort: Vec<(usize, Aus)> = Vec::new();
    async fn ruhe() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }
    for (t, k) in punkte {
        match k {
            None => {
                let _ = uhr_tx.send(t);
            }
            Some(k) => {
                let e = &evs[k];
                let a = &e["args"];
                let num = |x: &J| if x.is_null() { None } else { x.as_f64() };
                match e["m"].as_str().unwrap_or("") {
                    "set" => {
                        let f = arb.set(a[0].as_str().unwrap_or(""), num(&a[1]));
                        offen.push((k, Box::pin(async move { rust_aus(f.await) })));
                    }
                    "reapply" => {
                        let f = arb.reapply();
                        offen.push((k, Box::pin(async move { rust_aus(f.await) })));
                    }
                    "emergencyStop" => {
                        let f = arb.emergency_stop();
                        offen.push((k, Box::pin(async move { Aus::Wert(f.await) })));
                    }
                    "effective" => sofort.push((k, Aus::Wert(arb.effective().map_or(J::Null, dvhub_watch::feed_in_limit_arbiter::js_num)))),
                    "sources" => sofort.push((k, Aus::Wert(arb.sources()))),
                    m => return Err(format!("Sitzung {} ({}): Methode {m} unbekannt", s.nr, s.src)),
                }
            }
        }
        ruhe().await;
    }
    let _ = uhr_tx.send(u64::MAX);
    let mut ist: Vec<(usize, Aus)> = sofort;
    for (k, f) in offen {
        let r = tokio::time::timeout(std::time::Duration::from_secs(5), f).await.map_err(|_| format!("Sitzung {}: hängt", s.nr))?;
        ist.push((k, r));
    }
    let mut n = 0;
    for (k, r) in &ist {
        let soll = node_aus(&evs[*k], &events);
        if &soll != r {
            return Err(format!("Sitzung {} ({}) #{} {}: Node {soll:?}, Rust {r:?}", s.nr, s.src, evs[*k]["i"], evs[*k]["m"]));
        }
        n += 1;
    }
    let sp = spur.lock().expect("l");
    let soll_apply: Vec<J> = applies.iter().map(|a| a.1.clone()).collect();
    if sp.apply != soll_apply {
        return Err(format!("Sitzung {} ({}): applyLimit Node {soll_apply:?}, Rust {:?}", s.nr, s.src, sp.apply));
    }
    let mut a: Vec<String> = sp.logs.iter().map(kanonisch).collect();
    a.sort();
    logs_node.sort();
    if opts.get("pushLog").is_some() && a != logs_node {
        return Err(format!("Sitzung {} ({}): Protokoll Node {logs_node:?}, Rust {a:?}", s.nr, s.src));
    }
    if opts.get("isPaused").is_some() && sp.paused_calls != paused.len() {
        return Err(format!("Sitzung {} ({}): isPaused Node {}×, Rust {}×", s.nr, s.src, paused.len(), sp.paused_calls));
    }
    Ok((n, soll_apply.len()))
}

fn sitzungen() -> Vec<J> {
    std::fs::read_to_string(DATEI)
        .expect("Vektordatei")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn begrenzer_wie_node_84694cce() {
    let mut fehler = Vec::new();
    let (mut rein, mut unrein, mut aufrufe, mut writes) = (0, 0, 0, 0);
    for (nr, v) in sitzungen().iter().enumerate() {
        if v.get("impure").is_some_and(|x| !x.is_null()) {
            unrein += 1;
            continue;
        }
        rein += 1;
        match abspielen(v, nr + 1).await {
            Ok((n, w)) => {
                aufrufe += n;
                writes += w;
            }
            Err(e) => fehler.push(e),
        }
    }
    eprintln!("Begrenzer: {rein} Sitzungen rein ({aufrufe} Aufrufe, {writes} applyLimit), {unrein} unrein");
    assert!(fehler.is_empty(), "{} Abweichungen:\n{}", fehler.len(), fehler.join("\n"));
    // Stand @84694cce (Neuzug mit aufgezeichnetem performance.now): 21 Sitzungen, alle rein.
    assert_eq!((rein, unrein), (21, 0));
    assert_eq!((aufrufe, writes), (178, 39), "Aufrufe, applyLimit-Writes");
}

/// Gegenprobe: eine verfälschte Node-Antwort muss auffallen.
#[tokio::test(flavor = "current_thread")]
async fn gegenprobe_verfaelscht_wird_rot() {
    let s = sitzungen();
    let v = s
        .iter()
        .find(|v| v["src"] == "test/nothalt-als-ob-aus.test.js" && v["events"].as_array().is_some_and(|a| a.len() == 4))
        .expect("Sitzung");
    assert!(abspielen(v, 0).await.is_ok());
    let mut w = v.clone();
    // Ergebnis des Not-Halt-Eintritts: andere Grenze.
    for e in w["events"].as_array_mut().expect("e") {
        if e["result"].get("limitW").is_some() {
            e["result"]["limitW"] = json!(5000);
        }
    }
    assert!(abspielen(&w, 0).await.is_err(), "verfälschtes Ergebnis nicht bemerkt");
    let mut w = v.clone();
    for e in w["events"].as_array_mut().expect("e") {
        for x in e["ext"].as_array_mut().into_iter().flatten() {
            if x["cb"] == "0.applyLimit" && x["args"][0] == json!(6000) {
                x["args"][0] = json!(6001);
            }
        }
    }
    assert!(abspielen(&w, 0).await.is_err(), "verfälschter applyLimit-Wert nicht bemerkt");
}

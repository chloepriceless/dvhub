//! Poll-Takte der Herstellerprofile gegen den echten Node-Poller (`tools/node-vectors/point-read/poll-cycles.mjs`,
//! polling.js @ 8c0f34ea): je Profil zwei Szenarien × 24 Takte, gleiche effektive Config, gleiche Antworten in
//! derselben Reihenfolge. Der Fake beantwortet wie ein Modbus-Transport eine Anfrage zur Zeit (FIFO), dazwischen
//! laufen alle Punkte weiter – so ist die Reihenfolge auf dem Draht in Node und Rust eindeutig.
//!
//! Verglichen je Takt: Anfragen in Reihenfolge, Zähler (ok, Phasen, gesamt, raw, Fehler, Fehlerzähler, Quelle), dvRegs,
//! alle gelesenen Werte bitgenau, Frische-Stempel, Lesefehler (Text), `unknownFields`, abgeleitete Größen, Backoff.
//!
//! Für jedes Profil, dessen Lesen Rust freigibt (Positivliste `profile_keys.rs`), muss es Szenarien geben, und sie
//! müssen gleich sein. Gesperrte Profile liefern keinen Plan und werden übersprungen (Liste `GESPERRT` unten).

#[path = "common/state.rs"]
mod state;

use dvhub_config::EffectiveConfig;
use dvhub_drivers::plan::build_plan;
use dvhub_drivers::poller::{Poller, RegisterSource};
use dvhub_drivers::sungrow::SungrowSecond;
use dvhub_io::modbus::ReadRequest;
use dvhub_types::FakeClock;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

/// Profile, deren Lesen noch gesperrt ist (Grund in `dvhub-config` `profile_keys.rs`).
const GESPERRT: &[&str] = &[];

type Pending = (ReadRequest, oneshot::Sender<Result<Vec<u16>, String>>);

#[derive(Clone, Default)]
struct Fifo(Arc<Mutex<FifoState>>);

#[derive(Default)]
struct FifoState {
    queue: VecDeque<Pending>,
    answers: Vec<Value>,
    next: usize,
    seen: Vec<Req>,
}

/// Anfrage wie aufgezeichnet: Unit, FC, Adresse, Menge, atomar (E7), Frist (ms).
type Req = (u64, u64, u64, u64, bool, Option<u64>);

impl RegisterSource for Fifo {
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.push(req, false)
    }

    fn read_atomic(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.push(req, true)
    }
}

impl Fifo {
    fn push(&self, req: ReadRequest, atomic: bool) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let (tx, rx) = oneshot::channel();
        {
            let mut s = self.0.lock().expect("lock");
            s.seen.push((
                u64::from(req.unit_id),
                u64::from(req.fc),
                u64::from(req.address),
                u64::from(req.quantity),
                atomic,
                req.timeout_ms,
            ));
            s.queue.push_back((req, tx));
        }
        async move { rx.await.unwrap_or_else(|_| Err("Fake: abgebrochen".into())) }
    }
}

impl Fifo {
    /// Die vorderste Anfrage mit der Node-Antwort derselben Position beantworten.
    fn answer_one(&self) -> bool {
        let mut s = self.0.lock().expect("lock");
        let Some((_, tx)) = s.queue.pop_front() else { return false };
        let a = s.answers.get(s.next).cloned();
        s.next += 1;
        let res = match a {
            Some(a) if a["error"].is_string() => Err(a["error"].as_str().unwrap_or_default().to_string()),
            Some(a) => Ok(serde_json::from_value(a["words"].clone()).expect("words")),
            None => Err("Fake: keine Antwort".into()),
        };
        let _ = tx.send(res);
        true
    }
}

/// Einen Future treiben und dabei die Warteschlange abarbeiten: zwischen zwei Antworten laufen alle wartenden Punkte
/// weiter (acht Runden). Hängt etwas, scheitert der Test statt zu blockieren.
async fn drive<F: std::future::Future>(fut: F, fifo: &Fifo, id: &str) -> F::Output {
    tokio::pin!(fut);
    for _ in 0..100_000 {
        tokio::select! {
            biased;
            out = &mut fut => return out,
            _ = async { for _ in 0..8 { tokio::task::yield_now().await; } } => { fifo.answer_one(); }
        }
    }
    panic!("{id}: Durchlauf hängt");
}

/// Victron: die eigene 2720-Rücklesung des Sollwert-Folge-Wächters und die Netzspannung (2616/2644, Hintergrund,
/// mit Suche nach der Unit des Netzzählers – M3) bleiben hier außen vor; die Netzspannung prüft
/// `node_poll_cycles.rs`. Beide stehen am Ende des Takts.
fn is_m3(r: &Value) -> bool {
    matches!(r["address"].as_u64(), Some(2720 | 2616 | 2644))
}

fn is_m3_req(t: &Req) -> bool {
    matches!(t.2, 2720 | 2616 | 2644)
}

#[tokio::test]
async fn profile_poll_takte_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/poll_cycles.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let mut diffs = Vec::new();
    let mut compared: BTreeMap<String, usize> = BTreeMap::new();
    let mut skipped = Vec::new();
    for sc in d["scenarios"].as_array().expect("scenarios") {
        let id = sc["id"].as_str().unwrap_or("?");
        let man = sc["manufacturer"].as_str().unwrap_or("?");
        let cfg = EffectiveConfig::new(sc["effectiveConfig"].clone());
        let plan = match build_plan(&cfg) {
            Ok(p) => p,
            Err(e) if e.msg.starts_with("lesen nicht unterstützt") => {
                assert!(GESPERRT.contains(&man), "{id}: {man} ist gesperrt ({e}), steht aber nicht in GESPERRT");
                skipped.push(id.to_string());
                continue;
            }
            Err(e) => panic!("plan {id}: {e:?}"),
        };
        assert!(!GESPERRT.contains(&man), "{id}: {man} liefert einen Plan, steht aber in GESPERRT");
        let cycles = sc["cycles"].as_array().expect("cycles");
        let clock = FakeClock::new(cycles[0]["now"].as_i64().expect("now"));
        let fifo = Fifo::default();
        let mut p = Poller::new(plan, fifo.clone(), clock.clone());
        // Zweiter Sungrow-WR: eigener Leser mit eigenem (Fake-)Client, je Takt einmal vor dem Poll (wie der Generator).
        let mut second = SungrowSecond::new();
        let second_src = Fifo::default();
        // A24/A26: die monotone Uhr läuft wie im Generator (`performance.now`), die Wanduhr darf springen.
        let mut mono_prev = cycles[0]["mono"].as_i64();
        for (i, c) in cycles.iter().enumerate() {
            clock.set(c["now"].as_i64().expect("now"));
            if let (Some(prev), Some(m)) = (mono_prev, c["mono"].as_i64()) {
                clock.advance_mono(u64::try_from(m - prev).expect("monoton"));
                mono_prev = Some(m);
            }
            if let Some(reqs2) = c["secondRequests"].as_array() {
                {
                    let mut s = second_src.0.lock().expect("lock");
                    s.answers = reqs2.clone();
                    s.next = 0;
                    s.seen.clear();
                }
                let now = c["now"].as_i64().expect("now");
                drive(second.tick(&sc["effectiveConfig"], &second_src, || now), &second_src, id).await;
                let want2: Vec<Req> = reqs2
                    .iter()
                    .map(|r| {
                        (
                            r["unitId"].as_u64().unwrap_or(0),
                            r["fc"].as_u64().unwrap_or(0),
                            r["address"].as_u64().unwrap_or(0),
                            r["quantity"].as_u64().unwrap_or(0),
                            false,
                            r["timeoutMs"].as_u64(),
                        )
                    })
                    .collect();
                let got2 = second_src.0.lock().expect("lock").seen.clone();
                if got2 != want2 {
                    diffs.push(format!("{id} Takt {i}: Anfragen zweiter WR\n  node {want2:?}\n  rust {got2:?}"));
                }
                *p.sungrow_second_handle().lock().expect("lock") = second.state.clone();
            }
            {
                let mut s = fifo.0.lock().expect("lock");
                s.answers = c["requests"].as_array().expect("req").iter().filter(|r| !is_m3(r)).cloned().collect();
                s.next = 0;
                s.seen.clear();
            }
            drive(p.poll_once(), &fifo, id).await;
            drive(p.settle(), &fifo, id).await;
            *compared.entry(man.to_string()).or_default() += 1;
            let tag = format!("{id} Takt {i}");
            let want: Vec<Req> = c["requests"]
                .as_array()
                .expect("req")
                .iter()
                .filter(|r| !is_m3(r))
                .map(|r| {
                    (
                        r["unitId"].as_u64().unwrap_or(0),
                        r["fc"].as_u64().unwrap_or(0),
                        r["address"].as_u64().unwrap_or(0),
                        r["quantity"].as_u64().unwrap_or(0),
                        r["atomic"].as_bool().unwrap_or(false),
                        r["timeoutMs"].as_u64(),
                    )
                })
                .collect();
            let got: Vec<_> = fifo.0.lock().expect("lock").seen.iter().filter(|t| !is_m3_req(t)).copied().collect();
            if got != want {
                diffs.push(format!("{tag}: Anfragen\n  node {want:?}\n  rust {got:?}"));
            }
            diffs.extend(state::compare_state(&tag, c, &p));
            // requestPoll() plant in Node keinen nächsten Takt (nextRetryAt bleibt null); dann gibt es nichts zu vergleichen.
            if !c["nextDelayMs"].is_null() && c["nextDelayMs"].as_u64() != Some(p.next_delay_ms()) {
                diffs.push(format!("{tag}: nextDelayMs {} / {}", c["nextDelayMs"], p.next_delay_ms()));
            }
        }
    }
    eprintln!("Profil-Takte: verglichen {compared:?}, gesperrt übersprungen {}", skipped.len());
    assert!(diffs.is_empty(), "{} Abweichungen:\n{}", diffs.len(), diffs.iter().take(30).cloned().collect::<Vec<_>>().join("\n"));
}

/// `requests_per_cycle` zählt SunSpec-Punkte vor dem Scan und den M160-Block mit – gegen einen
/// ruhigen Node-Takt (ohne pollEveryMs-Punkte, Scan, Kennungsprobe).
#[test]
fn anfragen_je_takt_wie_ruhiger_node_takt() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/poll_cycles.json")).expect("json");
    for (id, want) in [("fronius-einspeisung", 4usize), ("solaredge-storedge-einspeisung", 5), ("foxess-h1-einspeisung", 6)] {
        let sc = d["scenarios"].as_array().expect("sc").iter().find(|s| s["id"] == id).expect("Szenario");
        let plan = build_plan(&EffectiveConfig::new(sc["effectiveConfig"].clone())).expect("plan");
        let node = sc["cycles"][1]["requests"].as_array().expect("req").len();
        assert_eq!((plan.requests_per_cycle(), node), (want, want), "{id}");
    }
}

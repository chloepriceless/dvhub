//! Kein Anlass für einen Lauf der PV-Prognose geht verloren, keiner läuft doppelt, und nach Abbruch oder Absturz geht es weiter
//! (Gegenprüfung 23.12.2026, E-1 und E-6). Die Dienst-Attrappe hält einen Lauf an, bis der Test ihn freigibt.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use async_trait::async_trait;
use dvhub_forecast::env::initial_forecast_state;
use dvhub_forecast::pv_forecast as pf;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use support::*;
use tokio::sync::Semaphore;

const NOW: i64 = 1_796_749_200_000; // 2026-12-08 17:00:00 UTC
const H: u64 = 3600;

/// Liest seine Werte beim Beginn des Abrufs und antwortet erst nach der Freigabe.
struct Gate {
    watts: AtomicUsize,
    calls: AtomicUsize,
    active: AtomicUsize,
    overlap: AtomicBool,
    panics: AtomicBool,
    begun: Semaphore,
    release: Semaphore,
}

/// Zählt auch bei Abbruch und Absturz zurück.
struct Active<'a>(&'a AtomicUsize);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl pf::PvProvider for Gate {
    async fn fetch(&self) -> Result<Option<Vec<Value>>, String> {
        let watts = self.watts.load(Ordering::SeqCst);
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.active.fetch_add(1, Ordering::SeqCst) > 0 {
            self.overlap.store(true, Ordering::SeqCst);
        }
        let _active = Active(&self.active);
        self.begun.add_permits(1);
        self.release.acquire().await.unwrap().forget();
        assert!(!self.panics.swap(false, Ordering::SeqCst), "Absturz im Dienst");
        // Nur eine Stunde: Der Lauf nach dem Wetter hat damit immer etwas zu tun.
        let row = |i: i64| json!({ "ts_utc": dvhub_forecast::js::iso(NOW + i * 900_000), "power_w": watts });
        Ok(Some((0..4).map(row).collect()))
    }
}

impl Gate {
    async fn wait_begun(&self) {
        self.begun.acquire().await.unwrap().forget();
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

struct NoStore;
#[async_trait]
impl pf::PvStore for NoStore {
    async fn get_forecast_accuracy_row(&self, _d: &str) -> Option<Result<Option<Value>, String>> {
        None
    }
    async fn get_latest_accuracy_row(&self) -> Option<Result<Option<Value>, String>> {
        None
    }
    async fn insert_pv_forecast_batch(&self, _r: &[Value]) -> Result<(), String> {
        Ok(())
    }
    async fn get_latest_weather(&self, _s: &str, _e: &str) -> Result<Vec<Value>, String> {
        Ok(Vec::new())
    }
}

struct Rig {
    pv: Arc<pf::PvForecast>,
    gate: Arc<Gate>,
    state: Arc<Mutex<Value>>,
}

impl Rig {
    /// Ein Dienst: `vrm`, `pvnode` oder `open_meteo`.
    fn new(service: &str) -> Self {
        let cfg = match service {
            "vrm" => json!({ "telemetry": { "historyImport": { "enabled": true, "vrmPortalId": "1", "vrmToken": "t" } } }),
            "pvnode" => json!({ "forecast": { "pvnode": { "apiKey": "k", "siteId": "s" } } }),
            _ => json!({ "forecast": { "location": { "latitude": 52.5, "longitude": 13.4 }, "pv": { "totalKwp": 10 } } }),
        };
        let gate = Arc::new(Gate {
            watts: AtomicUsize::new(1000),
            calls: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            overlap: AtomicBool::new(false),
            panics: AtomicBool::new(false),
            begun: Semaphore::new(0),
            release: Semaphore::new(0),
        });
        let mut p = pf::PvProviders::default();
        *(match service {
            "vrm" => &mut p.vrm,
            "pvnode" => &mut p.pvnode,
            _ => &mut p.open_meteo,
        }) = Some(gate.clone());
        let state = Arc::new(Mutex::new(initial_forecast_state(0)));
        let (env, _logs) = test_env(cfg, NOW);
        Self { pv: pf::PvForecast::new(env, state.clone(), None, Arc::new(NoStore), p), gate, state }
    }
    fn watts(&self) -> Value {
        self.state.lock().unwrap().pointer("/pv/data/0/power_w").cloned().unwrap_or(Value::Null)
    }
    fn vrm_imported(&self) -> tokio::task::JoinHandle<()> {
        let pv = self.pv.clone();
        tokio::spawn(async move { pv.rerun_after_vrm_import().await })
    }
}

/// Alle bereiten Aufgaben bis zu ihrem nächsten Warten laufen lassen (ein Thread, keine Zeit vergeht).
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn sechs_stunden_lauf_faellt_nicht_aus() {
    let r = Rig::new("open_meteo");
    r.gate.release.add_permits(1);
    r.pv.start().await;
    r.gate.wait_begun().await;
    tokio::time::sleep(Duration::from_secs(6 * H - 1)).await;
    // Kurz vor dem 6-h-Takt beginnt der Lauf nach dem Wetterabruf, noch mit den alten Werten.
    let pv = r.pv.clone();
    let weather = tokio::spawn(async move { pv.rerun_after_weather().await });
    r.gate.wait_begun().await;
    r.gate.watts.store(3000, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(r.gate.calls(), 2, "der volle Lauf wartet");
    r.gate.release.add_permits(10);
    weather.await.unwrap();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!((r.watts(), r.gate.calls()), (json!(3000), 3), "der volle Lauf kommt gleich danach");
    assert!(!r.gate.overlap.load(Ordering::SeqCst));
    // Der Takt bleibt: nächster Lauf nach weiteren 6 h.
    tokio::time::sleep(Duration::from_secs(6 * H)).await;
    assert_eq!(r.gate.calls(), 4);
    r.pv.close();
}

/// Fünf Anlässe während eines Laufs: genau ein weiterer Lauf, und der rechnet mit den neuesten Werten.
#[tokio::test(start_paused = true)]
async fn mehrere_anlaesse_ergeben_einen_weiteren_lauf() {
    let r = Rig::new("vrm");
    let first = r.vrm_imported();
    r.gate.wait_begun().await;
    let waiting: Vec<_> = (0..5).map(|_| r.vrm_imported()).collect();
    settle().await;
    r.gate.watts.store(3000, Ordering::SeqCst);
    r.gate.release.add_permits(10);
    first.await.unwrap();
    for w in waiting {
        w.await.unwrap();
    }
    assert_eq!((r.watts(), r.gate.calls()), (json!(3000), 2));
    assert!(!r.gate.overlap.load(Ordering::SeqCst));
    // Ein neuer Anlass danach rechnet wieder.
    r.vrm_imported().await.unwrap();
    assert_eq!(r.gate.calls(), 3);
}

#[tokio::test(start_paused = true)]
async fn nach_abbruch_oder_absturz_geht_es_weiter() {
    for crash in [false, true] {
        let r = Rig::new("vrm");
        r.gate.panics.store(crash, Ordering::SeqCst);
        let first = r.vrm_imported();
        r.gate.wait_begun().await;
        let waiting = r.vrm_imported();
        settle().await;
        if crash {
            r.gate.release.add_permits(1);
        } else {
            first.abort();
        }
        assert!(first.await.is_err(), "Absturz {crash}");
        r.gate.release.add_permits(10);
        waiting.await.unwrap();
        assert_eq!((r.watts(), r.gate.calls()), (json!(1000), 2), "Absturz {crash}: der wartende Anlass rechnet");
        tokio::time::timeout(Duration::from_secs(60), r.vrm_imported()).await.unwrap().unwrap();
        assert_eq!(r.gate.calls(), 3, "Absturz {crash}: auch der nächste");
    }
}

/// Der Wetterdienst startet vor der PV-Prognose: Deren erster Lauf wartet, statt daneben zu rechnen.
#[tokio::test(start_paused = true)]
async fn erster_lauf_rechnet_nicht_neben_dem_lauf_nach_dem_wetter() {
    let r = Rig::new("open_meteo");
    let pv = r.pv.clone();
    let weather = tokio::spawn(async move { pv.rerun_after_weather().await });
    r.gate.wait_begun().await;
    let pv = r.pv.clone();
    let start = tokio::spawn(async move { pv.start().await });
    settle().await;
    r.gate.release.add_permits(10);
    weather.await.unwrap();
    start.await.unwrap();
    assert!(!r.gate.overlap.load(Ordering::SeqCst), "zwei Läufe zugleich");
    assert_eq!(r.gate.calls(), 2);
    r.pv.close();
}

/// Der pvnode-Nachzug wartet auch; hat inzwischen ein voller Lauf pvnode gefragt, fragt er nicht noch einmal.
#[tokio::test(start_paused = true)]
async fn pvnode_nachzug_wartet_und_fragt_nicht_doppelt() {
    let r = Rig::new("pvnode");
    let refresh = || {
        let pv = r.pv.clone();
        tokio::spawn(async move { pv.refresh_pvnode_only().await })
    };
    r.gate.release.add_permits(1);
    r.pv.start().await;
    r.gate.wait_begun().await;
    // Ein Nachzug läuft, der nächste wartet und holt die neueren Werte.
    let first = refresh();
    r.gate.wait_begun().await;
    let second = refresh();
    settle().await;
    r.gate.watts.store(3000, Ordering::SeqCst);
    r.gate.release.add_permits(2);
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    assert_eq!((r.watts(), r.gate.calls()), (json!(3000), 3));
    // Um 6 h läuft der volle Lauf; ein Nachzug währenddessen ist damit erledigt.
    r.pv.close();
    let r = Rig::new("pvnode");
    r.gate.release.add_permits(24);
    r.pv.start().await;
    tokio::time::sleep(Duration::from_secs(6 * H - 1)).await;
    let before = r.gate.calls();
    assert_eq!(before, 24, "erster Lauf und 23 Nachzüge");
    tokio::time::sleep(Duration::from_secs(2)).await;
    r.gate.release.add_permits(10);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(!r.gate.overlap.load(Ordering::SeqCst));
    assert!((before + 1..=before + 2).contains(&r.gate.calls()), "{}", r.gate.calls());
    r.pv.close();
}

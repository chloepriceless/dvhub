//! Alarm-Takt (`pollVictronAlarms`, polling.js @ 84694cce) mit Fake-GX und gestellter Monotonuhr.

use dvhub_drivers::poller::RegisterSource;
use dvhub_io::modbus::ReadRequest;
use dvhub_read::victron_alarms::{AlarmPoller, AlarmTick};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

/// (Unit, FC, Adresse, Anzahl, Frist).
type Req = (u8, u8, u16, u16, Option<u64>);

#[derive(Clone, Default)]
struct Gx {
    log: Arc<Mutex<Vec<Req>>>,
    fail: Arc<Mutex<bool>>,
    /// Laufzeit je Lesung (ms auf der Monotonuhr).
    cost_ms: Arc<AtomicI64>,
    mono: Arc<AtomicI64>,
}

impl RegisterSource for Gx {
    fn read(&self, r: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.log.lock().expect("l").push((r.unit_id, r.fc, r.address, r.quantity, r.timeout_ms));
        self.mono.fetch_add(self.cost_ms.load(Ordering::SeqCst), Ordering::SeqCst);
        let fail = *self.fail.lock().expect("l");
        let mut regs = vec![0u16; usize::from(r.quantity)];
        if r.address == 31 {
            regs[1] = 26; // 32: VE.Bus-Fehler
            regs[3] = 1; // 34: Übertemperatur (Warnung)
        }
        async move { if fail { Err("modbus timeout".into()) } else { Ok(regs) } }
    }
}

struct Rig {
    gx: Gx,
    poller: AlarmPoller,
    logs: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Rig {
    fn new() -> Self {
        Self { gx: Gx::default(), poller: AlarmPoller::default(), logs: Arc::default() }
    }
    fn advance(&self, ms: i64) {
        self.gx.mono.fetch_add(ms, Ordering::SeqCst);
    }
    async fn tick(&mut self, cfg: &Value, errors: f64) -> usize {
        let before = self.gx.log.lock().expect("l").len();
        let mono = self.gx.mono.clone();
        let logs = self.logs.clone();
        let wall = 1_765_000_000_000 + self.gx.mono.load(Ordering::SeqCst);
        self.poller
            .tick(
                AlarmTick { cfg, transport_mqtt: false, dbus_values: None, meter_consecutive_errors: errors, wall_ms: wall },
                &self.gx,
                &move || mono.load(Ordering::SeqCst) as f64,
                &move |e: &str, d: Value| logs.lock().expect("l").push((e.into(), d)),
            )
            .await;
        self.gx.log.lock().expect("l").len() - before
    }
}

fn cfg(alarms: Value) -> Value {
    json!({ "victron": { "host": "127.0.0.1", "port": 502, "alarms": alarms } })
}

#[tokio::test]
async fn ohne_einstellung_und_ohne_units() {
    let mut r = Rig::new();
    assert_eq!(r.tick(&json!({ "victron": {} }), 0.0).await, 0);
    assert!(r.poller.state.is_none());
    assert_eq!(r.tick(&cfg(json!({ "enabled": false, "vebusUnitId": 242 })), 0.0).await, 0);
    assert!(r.poller.state.is_none());
    assert_eq!(r.tick(&cfg(json!({ "vebusUnitId": "", "batteryUnitId": 256 })), 0.0).await, 0);
    assert_eq!(r.poller.state, Some(json!({ "configured": false, "active": [], "updatedAt": null })));
}

#[tokio::test]
async fn takt_drossel_und_gesundheitssperre() {
    let mut r = Rig::new();
    let c = cfg(json!({ "vebusUnitId": 242, "batteryUnitId": "225", "timeoutMs": 900 }));
    assert_eq!(r.tick(&c, 0.0).await, 2);
    assert_eq!(*r.gx.log.lock().expect("l"), vec![(242, 4, 31, 64, Some(900)), (225, 4, 267, 63, Some(900))]);
    let st = r.poller.state.clone().expect("state");
    assert_eq!(st["configured"], true);
    let keys: Vec<&str> = st["active"].as_array().expect("a").iter().map(|a| a["key"].as_str().expect("k")).collect();
    assert_eq!(keys, ["vebus.error", "vebus.highTemp"]);
    assert_eq!(st["active"][0]["text"], "Interner Fehler");
    let since = st["active"][0]["since"].clone();
    // Grundtakt 120 s (Vorgabe).
    r.advance(119_999);
    assert_eq!(r.tick(&c, 0.0).await, 0);
    r.advance(1);
    assert_eq!(r.tick(&c, 0.0).await, 2);
    assert_eq!(r.poller.state.as_ref().expect("s")["active"][0]["since"], since, "since bleibt");
    // Zählerfehler: keine Lesung, Fenster verbraucht.
    r.advance(120_000);
    assert_eq!(r.tick(&c, 1.0).await, 0);
    r.advance(60_000);
    assert_eq!(r.tick(&c, 0.0).await, 0);
    r.advance(60_000);
    assert_eq!(r.tick(&c, 0.0).await, 2);
    // Grundtakt mindestens 60 s.
    let c30 = cfg(json!({ "vebusUnitId": 242, "pollIntervalMs": 30_000 }));
    r.advance(59_999);
    assert_eq!(r.tick(&c30, 0.0).await, 0);
    r.advance(1);
    assert_eq!(r.tick(&c30, 0.0).await, 1);
}

#[tokio::test]
async fn rueckstau_bei_fehlern_und_langsamen_laeufen() {
    let mut r = Rig::new();
    let c = cfg(json!({ "vebusUnitId": 242, "pollIntervalMs": 60_000 }));
    assert_eq!(r.tick(&c, 0.0).await, 1);
    *r.gx.fail.lock().expect("l") = true;
    r.advance(60_000);
    assert_eq!(r.tick(&c, 0.0).await, 1);
    assert_eq!(r.poller.dyn_ms(), 300_000.0);
    assert_eq!(r.poller.state.as_ref().expect("s")["configured"], true);
    assert_eq!(r.poller.state.as_ref().expect("s")["active"].as_array().expect("a").len(), 2, "letzte Liste bleibt");
    r.advance(359_999);
    assert_eq!(r.tick(&c, 0.0).await, 0);
    r.advance(1);
    assert_eq!(r.tick(&c, 0.0).await, 1);
    assert_eq!(r.poller.dyn_ms(), 600_000.0);
    for _ in 0..5 {
        r.advance(3_700_000);
        r.tick(&c, 0.0).await;
    }
    assert_eq!(r.poller.dyn_ms(), 3_600_000.0);
    let logs = r.logs.lock().expect("l").clone();
    assert_eq!(logs.len(), 5, "je Stufe eine Zeile (300 k, 600 k, 1,2 M, 2,4 M, 3,6 M): {logs:?}");
    assert_eq!(logs[0], ("victron_alarm_poll_backoff".to_string(), json!({ "cycleMs": 0, "nextIntervalMs": 360_000 })));
    // Erholung: schnelle Läufe bauen 25 % ab.
    *r.gx.fail.lock().expect("l") = false;
    r.advance(3_700_000);
    assert_eq!(r.tick(&c, 0.0).await, 1);
    assert_eq!(r.poller.dyn_ms(), 2_700_000.0);
    // Langsamer Lauf (> 1,5 s) verdoppelt, Deckel 15 min.
    r.gx.cost_ms.store(1_600, Ordering::SeqCst);
    r.advance(2_800_000);
    assert_eq!(r.tick(&c, 0.0).await, 1);
    assert_eq!(r.poller.dyn_ms(), 900_000.0);
    let mut fresh = Rig::new();
    fresh.gx.cost_ms.store(1_501, Ordering::SeqCst);
    fresh.tick(&c, 0.0).await;
    assert_eq!(fresh.poller.dyn_ms(), 60_000.0);
}

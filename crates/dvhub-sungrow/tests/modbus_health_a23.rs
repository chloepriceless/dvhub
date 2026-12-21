//! A23 b (Christin 23.11.2026): Modbus-Gesundheit misst Abstände monoton, die Wanduhr bleibt nur für die Anzeige
//! (`lastError.at`). Port der `modbus-health`-Fälle aus Node `test/monotone-uhr-modbus.test.js` @84694cce.
//! Jeder Fall lässt die Wanduhr springen, während die monotone Uhr normal weiterläuft.
//!
//! Nicht übernommen: „Antwortzeit einer Anfrage, während der die Wanduhr springt“ – Node misst sie im
//! Transport-Wrapper, Rust beim Aufrufer (`ems/mod.rs` `submit_reg`/`bus_read`: `self.mono() - start`), und die
//! Wiedergabe der Node-Spuren (`tests/node_trace.rs`) prüft die Gesundheitswerte je Aufruf. „Ohne eigene monotone
//! Uhr“ entfällt: `HealthClock` hat immer beide Uhren (P07-13).

use dvhub_sungrow::log::{Level, PushLog};
use dvhub_sungrow::modbus_health::{HealthClock, ModbusHealth};
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// Wanduhr und monotone Uhr getrennt (Node `clocks(wall0, mono0)`).
struct Clocks(Mutex<(i64, f64)>);
impl Clocks {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new((5_000_000_000, 1000.0))))
    }
    fn g(&self) -> std::sync::MutexGuard<'_, (i64, f64)> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// Beide Uhren laufen `ms` weiter.
    fn tick(&self, ms: i64) {
        let mut g = self.g();
        g.0 += ms;
        g.1 += ms as f64;
    }
    /// Nur die Wanduhr springt.
    fn jump(&self, ms: i64) {
        self.g().0 += ms;
    }
    fn wall(&self) -> i64 {
        self.g().0
    }
}
impl HealthClock for Clocks {
    fn wall_ms(&self) -> i64 {
        self.g().0
    }
    fn mono_ms(&self) -> f64 {
        self.g().1
    }
}

type Logs = Arc<Mutex<Vec<String>>>;

fn health(c: &Arc<Clocks>, with_log: bool) -> (ModbusHealth, Logs) {
    let logs: Logs = Arc::default();
    let l = logs.clone();
    let push: Option<PushLog> = with_log.then(|| {
        let f: PushLog = Arc::new(move |e: &str, _d: Value, _lv: Level| {
            l.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(e.to_string());
        });
        f
    });
    (ModbusHealth::new(c.clone(), push, Some("master"), None), logs)
}

#[test]
fn ruecksprung_startphase_endet_nach_60s_laufzeit() {
    let c = Clocks::new();
    let (h, _) = health(&c, false);
    h.record(true, 9000.0, "", None); // Startphase
    c.jump(-3_600_000);
    c.tick(61_000);
    h.record(true, 40.0, "", None);
    assert_eq!(h.response_ms(), Some(40.0));
}

#[test]
fn sprung_vorwaerts_fehler_und_anfragen_bleiben_last_error_at_wanduhr() {
    let c = Clocks::new();
    let (h, _) = health(&c, false);
    for _ in 0..10 {
        h.record(true, 10.0, "", None);
        c.tick(100);
    }
    h.record(false, 5.0, "modbus timeout", None);
    let err_at_wall = c.wall();
    c.jump(25 * 3_600_000);
    c.tick(500);
    let s = h.snapshot();
    assert_eq!(s["errors24h"], 1, "Fehler vor 0,5 s zählt");
    assert!(s["requestsPerSec"].as_f64().unwrap_or(0.0) > 5.0, "Anfragen/s {}", s["requestsPerSec"]);
    assert_eq!(s["lastError"]["at"], err_at_wall, "Anzeige: Wanduhrzeit des Fehlers");
}

#[test]
fn ruecksprung_fehler_sammelfenster_schliesst_nach_60s_laufzeit() {
    let c = Clocks::new();
    let (h, logs) = health(&c, true);
    h.record(false, 1.0, "modbus timeout", None);
    h.record(false, 1.0, "modbus timeout", None);
    c.jump(-3_600_000);
    c.tick(61_000);
    h.snapshot();
    let l = logs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert!(l.iter().any(|e| e == "sungrow_modbus_error_summary"), "Zusammenfassung nach 60 s: {l:?}");
}

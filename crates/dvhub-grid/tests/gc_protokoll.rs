//! Netzanschluss-Wächter schreibt sein Protokoll in die Steuerereignisse (P04-19): Node
//! `services/grid-connection/index.js:1101–1107` – `protocol(eventType, meta, valueNum)` schreibt über
//! `ctx.telemetrySafeWrite(() => telemetryStore.writeControlEvent({eventType, target:'grid_connection', valueNum,
//! reason: eventType, source:'runtime', meta}))`. Der Wächter in [`dvhub_grid::gc_dienst`] meldet dafür
//! `GcCap::TelemetrySafeWrite` und schickt das Ereignis über `ctx.ports.telemetry_sink` (Vorbild
//! `grid_share.rs` `lock_change`). Ausgelöst wird hier der Fail-safe („Zähler gestört“): ohne frische Zählerrunde
//! meldet der Wächter nach zwei Takten `grid_connection_failsafe` – das muss als Steuerereignis im Sink landen.
//! Ohne installierten Sink (Leer-Umsetzung verwirft) darf nichts panicken.

use dvhub_core::ports::telemetry::LiveSample;
use dvhub_core::ports::{ControlEvent, TelemetrySink};
use dvhub_core::{Ctx, Paths, SystemClock};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Fake-Sink: schreibt die Steuerereignisse mit (Node `telemetryStore.writeControlEvent`).
#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<ControlEvent>>,
}

impl TelemetrySink for Recorder {
    fn push(&self, _samples: &[LiveSample]) {}
    fn push_event(&self, ev: ControlEvent) {
        self.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(ev);
    }
}

/// Umgebung wie in `gc_regeltakt.rs` (gleicher Aufbau): Victron-Anlage mit Netzanschluss-Grenze 29 kW, aber ohne
/// Zählerrunde – der Zähler gilt damit als gestört und treibt den Wächter in den Fail-safe.
fn ctx(name: &str, cfg: &Value) -> Ctx {
    let dir = std::env::temp_dir().join(format!("p04-gc-protokoll-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg.clone();
    Ctx::for_tests(c, Arc::new(SystemClock), Paths::for_tests(&dir))
}

fn cfg() -> Value {
    json!({"manufacturer": "victron", "gridPositiveMeans": "grid_import", "gridConnection": {"limitKw": 29}})
}

/// Zwei Takte ohne Zähler: der zweite ist der Fail-safe-Takt und meldet `grid_connection_failsafe` als
/// Steuerereignis an den Telemetrie-Sink.
#[test]
fn failsafe_landet_als_steuerereignis_im_sink() {
    let x = ctx("sink", &cfg());
    let rec = Arc::new(Recorder::default());
    x.ports.telemetry_sink.install(Arc::clone(&rec) as Arc<dyn TelemetrySink>);
    let _ = dvhub_grid::services(&x);
    let n = dvhub_grid::netz::lookup(&x).expect("Dienst");
    let r1 = n.gc.poll_tick(&x);
    assert!(r1.is_object(), "erster Takt (Zähler gestört) ohne Ereignis");
    let r2 = n.gc.poll_tick(&x);
    assert!(r2.is_object(), "zweiter Takt");

    let events = rec.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ev = events
        .iter()
        .find(|e| e.event_type == "grid_connection_failsafe")
        .unwrap_or_else(|| panic!("kein Protokoll-Ereignis, gefunden: {:?}", events.iter().map(|e| &e.event_type).collect::<Vec<_>>()));
    assert_eq!(ev.target.as_deref(), Some("grid_connection"), "Ziel wie Node `target: 'grid_connection'`");
    assert_eq!(ev.source.as_deref(), Some("runtime"), "Quelle wie Node `source: 'runtime'`");
    assert_eq!(ev.reason.as_deref(), Some("grid_connection_failsafe"), "Node `reason: eventType`");
    assert_eq!(ev.value_num, None, "Fail-safe hat keinen Zahlenwert");
    assert_eq!(ev.value_text, None);
    assert!(ev.actor.is_none());
    assert!(ev.meta.is_object() && !ev.meta.is_null(), "meta wie Node wortgleich");
    assert_eq!(ev.meta["reason"], json!("meter_error"), "Node `meta.reason` = Zählergrund");
    assert!(ev.ts_ms > 0, "Zeit von `ctx.clock.now_ms()`");
}

/// Ohne installierten Sink (Leer-Umsetzung `NoTelemetrySink`, verwirft wie Node ohne Telemetrie) darf der
/// Fail-safe-Takt nicht panicken – Protokoll darf nie stören (Node: `catch { /* … */ }`).
#[test]
fn ohne_sink_wird_nicht_gestort() {
    let x = ctx("kein-sink", &cfg());
    let _ = dvhub_grid::services(&x);
    let n = dvhub_grid::netz::lookup(&x).expect("Dienst");
    let _ = n.gc.poll_tick(&x);
    let _ = n.gc.poll_tick(&x);
}

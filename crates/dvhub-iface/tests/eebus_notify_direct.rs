//! EEBUS-Hinweise als Benachrichtigung (P18-15): `CtxEebusEnv::notify` (`ctx.notifyDirect`,
//! Node `services/eebus/index.js:1047`) schickt den Hinweis an `ctx.notify` (Port [`Notifier`], umgesetzt von
//! `NotificationService::send_direct`), feuer-und-vergiss.

use async_trait::async_trait;
use dvhub_core::ports::{Notification, Notifier};
use dvhub_core::{Ctx, Severity};
use dvhub_iface::eebus::EebusEnv;
use dvhub_iface::eebus_anschluss::{CtxEebusEnv, notification_from_value};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const NOW: i64 = 1_796_738_820_000;

/// Merkt jede gesendete Benachrichtigung (zählt und merkt die letzte).
#[derive(Default)]
struct Zaehler(Mutex<Vec<Notification>>);

impl Zaehler {
    fn alle(&self) -> Vec<Notification> {
        self.0.lock().expect("Sperre").clone()
    }
}

#[async_trait]
impl Notifier for Zaehler {
    async fn notify(&self, n: Notification) {
        self.0.lock().expect("Sperre").push(n);
    }
}

/// Ctx mit Fake-Notifier als `ctx.notify` (wie `dvhub serve` den `NotificationService` einsetzt).
fn env_mit(z: Arc<Zaehler>) -> CtxEebusEnv {
    let dir = std::env::temp_dir().join(format!("dvhub-p18-eebus-notify-direct-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    std::fs::write(dir.join("config.json"), b"{}").expect("schreiben");
    let lc = dvhub_config::load_config_file_at(dir.join("config.json"), NOW).expect("Konfig");
    let mut ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(NOW)), dvhub_core::paths::Paths::for_tests(&dir));
    ctx.notify = z;
    CtxEebusEnv::new(ctx)
}

/// Wartet (höchstens 2 s), bis etwas angekommen ist – der Versand läuft in einem eigenen Task.
async fn warte_bis(z: &Zaehler, mindestens: usize) -> Vec<Notification> {
    for _ in 0..200 {
        let alle = z.alle();
        if alle.len() >= mindestens {
            return alle;
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
    }
    let gesehen = z.alle().len();
    panic!("keine Benachrichtigung an ctx.notify (erwartet: {mindestens}, gesehen: {gesehen}");
}

fn hinweis() -> Value {
    json!({
        "event": "paragraph14a_device_issue",
        "level": "warning",
        "title": "DVhub: §14a-Steuerung gestört",
        "body": "Box: x"
    })
}

/// Der Hinweis der §14a-Prüfung (`eebus.rs`: `paragraph14a_device_issue`, Stufe `warning`) kommt genau einmal an.
#[tokio::test]
async fn hinweis_geht_an_ctx_notify() {
    let z = Arc::new(Zaehler::default());
    let env = env_mit(z.clone());
    let n = hinweis();
    env.notify(n.clone());
    let alle = warte_bis(&z, 1).await;
    assert_eq!(alle.len(), 1, "genau ein Aufruf");
    assert_eq!(
        alle[0],
        Notification {
            trigger: "paragraph14a_device_issue".to_owned(),
            title: "DVhub: §14a-Steuerung gestört".to_owned(),
            message: "Box: x".to_owned(),
            severity: Severity::Warn,
            detail: Value::Null,
        }
    );
    // Dieselbe Zuordnung wie die ausgelagerte Wandlung – `notify` benutzt sie.
    assert_eq!(alle[0], notification_from_value(&n));
}

/// Kein `level` und ein unbekanntes ⇒ Info; jede Node-Stufe behält ihre Severity; fehlende Felder werden leer.
#[test]
fn level_wird_auf_severity_gesetzt() {
    let warn = notification_from_value(&hinweis());
    assert_eq!(warn.severity, Severity::Warn);
    for (level, sev) in [
        ("warning", Severity::Warn),
        ("error", Severity::Error),
        ("warn", Severity::Warn),
        ("critical", Severity::Critical),
        ("debug", Severity::Debug),
        ("info", Severity::Info),
        ("irgendwas", Severity::Info),
    ] {
        let n = notification_from_value(&json!({"event": "e", "level": level, "title": "t", "body": "b"}));
        assert_eq!(n.severity, sev, "{level}");
    }
    assert_eq!(
        notification_from_value(&json!({})),
        Notification {
            trigger: String::new(),
            title: String::new(),
            message: String::new(),
            severity: Severity::Info,
            detail: Value::Null
        }
    );
}

/// Mehrere Hinweise: jeder kommt einzeln an, in Reihenfolge (je ein Task, keine Drosselung).
#[tokio::test]
async fn mehrere_hinweise_kommen_an() {
    let z = Arc::new(Zaehler::default());
    let env = env_mit(z.clone());
    env.notify(json!({"event": "a", "level": "warning", "title": "A", "body": "a"}));
    env.notify(json!({"event": "b", "level": "error", "title": "B", "body": "b"}));
    let alle = warte_bis(&z, 2).await;
    assert_eq!(alle.len(), 2);
    assert_eq!((alle[0].trigger.as_str(), alle[0].severity), ("a", Severity::Warn));
    assert_eq!((alle[1].trigger.as_str(), alle[1].severity), ("b", Severity::Error));
}

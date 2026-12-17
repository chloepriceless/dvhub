//! Anhalten des Regeltakts (`Scheduler::stop`): ein hängender Takt wird nach kurzer Frist abgebrochen, damit die
//! Rücknahme der Akku-Aktuatoren (Stufe `Release`) an deren Sperren kommt und danach kein Takt mehr schreibt.

use dvhub_core::ports::actuators::{ActuatorApply, ActuatorStatus, ApplyOptions, BatteryActuator, BatteryTarget, Revoke};
use dvhub_core::{Ctx, FakeClock};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Default)]
struct Haengt {
    laeuft: Arc<AtomicBool>,
}

struct Wache(Arc<AtomicBool>);
impl Drop for Wache {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl BatteryActuator for Haengt {
    fn supports(&self, _name: &str) -> bool {
        false
    }
    fn accept_seq(&self, _name: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(&self, _n: &str, _t: BatteryTarget, _v: f64, _s: &str, _o: ApplyOptions) -> ActuatorApply {
        ActuatorApply::default()
    }
    async fn revoke(&self, _n: &str, _r: &str, _u: Option<u64>) -> Revoke {
        Revoke { revoked: false, idle: true }
    }
    async fn tick(&self) {
        self.laeuft.store(true, Ordering::SeqCst);
        let _w = Wache(self.laeuft.clone());
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
    async fn release_all(&self, _reason: &str) {}
    fn status(&self) -> Vec<ActuatorStatus> {
        Vec::new()
    }
    async fn emergency_stop(&self) -> Vec<(String, serde_json::Value)> {
        Vec::new()
    }
}

#[tokio::test(start_paused = true)]
async fn haengender_takt_endet_mit_dem_anhalten() {
    let dir = std::env::temp_dir().join(format!("dvhub-kern-anhalten-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config(dir.join("config.json")),
        Arc::new(FakeClock::new(1_796_731_200_000)),
        dvhub_core::Paths::for_tests(&dir),
    );
    let akku = Arc::new(Haengt::default());
    ctx.ports.battery.install(akku.clone());
    let svcs = dvhub_kern::services(&ctx);
    for s in &svcs {
        s.clone().start(ctx.clone()).await.expect("Start");
    }
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(akku.laeuft.load(Ordering::SeqCst), "1-s-Takt läuft");
    let t0 = tokio::time::Instant::now();
    for s in svcs.iter().rev() {
        s.stop().await;
    }
    assert!(t0.elapsed() <= Duration::from_secs(2), "{:?}", t0.elapsed());
    tokio::task::yield_now().await;
    assert!(!akku.laeuft.load(Ordering::SeqCst), "der hängende Takt liefe nach der Rücknahme weiter");
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Default)]
struct Langsam {
    fertig: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl BatteryActuator for Langsam {
    fn supports(&self, _name: &str) -> bool {
        false
    }
    fn accept_seq(&self, _name: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(&self, _n: &str, _t: BatteryTarget, _v: f64, _s: &str, _o: ApplyOptions) -> ActuatorApply {
        ActuatorApply::default()
    }
    async fn revoke(&self, _n: &str, _r: &str, _u: Option<u64>) -> Revoke {
        Revoke { revoked: false, idle: true }
    }
    async fn tick(&self) {}
    async fn release_all(&self, _reason: &str) {}
    fn status(&self) -> Vec<ActuatorStatus> {
        Vec::new()
    }
    async fn emergency_stop(&self) -> Vec<(String, serde_json::Value)> {
        tokio::time::sleep(Duration::from_secs(7)).await;
        self.fertig.store(true, Ordering::SeqCst);
        Vec::new()
    }
}

/// Das Beenden bricht eine laufende Not-Halt-Rücknahme nicht nach 1,5 s ab (Node lässt den Handler zu
/// Ende laufen); sonst bliebe der Halt gespeichert, die Rücknahme der Geräte aber halb.
#[tokio::test(start_paused = true)]
async fn beenden_laesst_die_not_halt_ruecknahme_zu_ende_laufen() {
    use dvhub_core::bus::{Command, CommandOrigin};
    let dir = std::env::temp_dir().join(format!("dvhub-kern-anhalten-halt-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config(dir.join("config.json")),
        Arc::new(FakeClock::new(1_796_731_200_000)),
        dvhub_core::Paths::for_tests(&dir),
    );
    let akku = Arc::new(Langsam::default());
    ctx.ports.battery.install(akku.clone());
    let svcs = dvhub_kern::services(&ctx);
    // Über den echten Ablauf: dessen Schrittfrist (5 s) ist kürzer als diese Rücknahme (7 s).
    let mut sup = dvhub_core::service::Supervisor::new();
    for s in svcs {
        sup.add(s);
    }
    sup.start_all(&ctx).await;
    let c2 = ctx.clone();
    let antwort = tokio::spawn(async move {
        c2.bus
            .call(
                "scheduler",
                Command::new("emergency_stop", serde_json::json!({}), CommandOrigin::Internal("test")),
                Duration::from_secs(60),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!akku.fertig.load(Ordering::SeqCst), "Rücknahme läuft noch");
    sup.shutdown(&ctx).await;
    assert!(akku.fertig.load(Ordering::SeqCst), "Rücknahme beim Beenden abgebrochen");
    let r = antwort.await.expect("Aufgabe").expect("Antwort");
    assert_eq!(r["body"]["ok"], serde_json::json!(true), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

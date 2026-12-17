//! Port `OpsControl`: Dienst-Neustart (Node `server.js` `scheduleServiceRestart`) und die vom
//! Installateur-Portal quittierten Fehler (Node `installerPortalClient.errorAckId()`).
//!
//! Neustart wie Node: `sudo -n systemctl restart <DV_SERVICE_NAME>` (ohne sudo bei `DV_SERVICE_USE_SUDO=0`) 1,2 s
//! nach der Anfrage, damit die laufende Antwort noch hinausgeht. Ausgeführt über [`crate::exec::runner`] – im
//! Prüfstand/Test der Prüf-Ausführer, der nichts startet.

use dvhub_core::Ctx;
use dvhub_core::ports::OpsControl;
use serde_json::json;
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// Node `SERVICE_NAME`/`SERVICE_USE_SUDO` aus der Umgebung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSettings {
    pub service_name: String,
    pub use_sudo: bool,
}

impl ServiceSettings {
    pub fn from_env() -> Self {
        Self {
            service_name: std::env::var("DV_SERVICE_NAME").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "dvhub.service".into()),
            use_sudo: std::env::var("DV_SERVICE_USE_SUDO").map_or(true, |v| v != "0"),
        }
    }

    /// Node `serviceCommandParts(args)`.
    pub fn command_parts(&self, args: &[&str]) -> (String, Vec<String>) {
        let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        if self.use_sudo {
            let mut v = vec!["-n".to_string(), "systemctl".to_string()];
            v.extend(a);
            ("sudo".into(), v)
        } else {
            ("systemctl".into(), a)
        }
    }
}

type AckFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Umsetzung des Ports.
pub struct Ops {
    ctx: Ctx,
    settings: ServiceSettings,
    delay: Duration,
    ack: RwLock<Option<AckFn>>,
}

impl Ops {
    pub fn new(ctx: Ctx, settings: ServiceSettings, delay: Duration) -> Arc<Self> {
        Arc::new(Self { ctx, settings, delay, ack: RwLock::new(None) })
    }

    /// Quelle für [`OpsControl::error_ack_id`] (Installateur-Portal-Client).
    pub fn set_error_ack(&self, f: AckFn) {
        *self.ack.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(f);
    }
}

impl OpsControl for Ops {
    fn request_service_restart(&self, reason: &str) {
        crate::web::push_log(&self.ctx, "service_restart_requested", json!({ "reason": reason }));
        let (cmd, args) = self.settings.command_parts(&["restart", &self.settings.service_name]);
        let delay = self.delay;
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = crate::exec::runner().run(&cmd, &args, 30_000).await;
        });
    }

    fn error_ack_id(&self) -> Option<String> {
        self.ack.read().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(|f| f())
    }
}

/// Dienst `ops`: setzt [`Ops`] in `ctx.ports.ops_control`, startet Uhrprüfung und Speicher-Beobachtung
/// (Node `server.js`: `createClockCheck(ctx).start()`, `createMemoryWatch({ pushLog }).start()`).
#[derive(Default)]
pub struct OpsDienst {
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    ops: std::sync::Mutex<Option<Arc<Ops>>>,
}

impl OpsDienst {
    /// Der gesetzte Port (für das Portal: `set_error_ack`).
    pub fn ops(&self) -> Option<Arc<Ops>> {
        self.ops.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

#[async_trait::async_trait]
impl dvhub_core::Service for OpsDienst {
    fn name(&self) -> &'static str {
        "ops"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let ops = Ops::new(ctx.clone(), ServiceSettings::from_env(), Duration::from_millis(1200));
        // Quittungs-Cursor des Installateur-Portals für die Log-Aufbewahrung (Node `installerPortalClient.errorAckId()`).
        let ack_ctx = ctx.clone();
        ops.set_error_ack(Arc::new(move || crate::installer_client::error_ack_id(&ack_ctx, crate::installer_portal::enabled(&ack_ctx))));
        ctx.ports.ops_control.install(ops.clone());
        // Laufende Anfragen für den Speicher-Wächter (Node `trackRequest`).
        ctx.ports.request_tracker.install(Arc::new(crate::memory_watch::Tracker));
        *self.ops.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ops);
        let clock = crate::clock_check::ClockCheck::new(ctx.clone(), Arc::new(crate::clock_check::UdpSntp(ctx.clock.clone())));
        let mem = crate::memory_watch::MemoryWatch::new(ctx.clone(), Box::new(crate::memory_watch::rss_bytes));
        let mut t = self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        t.push(clock.start());
        t.push(mem.start());
        Ok(())
    }
    async fn stop(&self) {
        for h in self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..) {
            h.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{PruefAusfuehrer, set_runner};
    use dvhub_core::{FakeClock, Paths};

    #[tokio::test]
    async fn neustart_ueber_pruef_ausfuehrer() {
        let p = Arc::new(PruefAusfuehrer::default());
        set_runner(p.clone());
        let ctx = Ctx::for_tests(dvhub_core::empty_config("/x/c.json"), Arc::new(FakeClock::new(0)), Paths::for_tests("/x"));
        let ops = Ops::new(ctx.clone(), ServiceSettings { service_name: "dvhub.service".into(), use_sudo: true }, Duration::from_millis(1));
        assert!(ops.error_ack_id().is_none());
        ops.request_service_restart("timescale_upgrade");
        assert!(p.calls().is_empty(), "erst nach der Wartezeit");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(p.calls(), vec![("sudo".into(), vec!["-n".into(), "systemctl".into(), "restart".into(), "dvhub.service".into()])]);
        assert!(ctx.events.recent(5).iter().any(|e| e.event == "service_restart_requested" && e.details["reason"] == "timescale_upgrade"));
        ops.set_error_ack(Arc::new(|| Some("42".into())));
        assert_eq!(ops.error_ack_id().as_deref(), Some("42"));
        let s = ServiceSettings { service_name: "x.service".into(), use_sudo: false };
        assert_eq!(s.command_parts(&["restart", "x.service"]), ("systemctl".into(), vec!["restart".into(), "x.service".into()]));
    }
}

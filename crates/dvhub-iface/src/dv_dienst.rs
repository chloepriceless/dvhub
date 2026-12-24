//! DV-Modbus-Server am Kern (Node `server.js:1486–1610`, `3165–3186`): Umgebung aus `ctx` ([`CtxDvEnv`]), Dienst
//! ([`DvDienst`]) mit Pro-Freigabe wie Node und Scheiben `dvRegs`, `keepalive`, `dvControlValue`.
//!
//! Lease und LUOX-Vorgabe gehören dem Kern (`state.ctrl`). Ein Schreibrahmen geht als **ein** Befehl `dv_frame` über den
//! Bus (`scheduler`); der Server bestätigt erst die Übernahme. Lesen fragt den Kern nicht, sondern seinen Schnappschuss
//! (`ctrl_view`), in dem abgelaufene Vorgaben schon als 100 % stehen.

use crate::dv_interface_luox::luox_reference_power_w;
use crate::modbus_server::{DvEnv, DvReject, DvServer, DvStep};
use async_trait::async_trait;
use dvhub_core::bus::{Command, CommandOrigin};
use dvhub_core::service::{Phase, Service, StopStage};
use dvhub_core::{Ctx, Severity, Slice};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Bus-Name des Regeltakts (`dvhub-kern`).
pub const SCHEDULER: &str = "scheduler";
/// Scheiben so oft neu.
const PUBLISH_EVERY: Duration = Duration::from_secs(1);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Umgebung des DV-Servers aus dem Kern-Kontext.
pub struct CtxDvEnv {
    ctx: Ctx,
}

impl CtxDvEnv {
    pub fn new(ctx: Ctx) -> Arc<Self> {
        Arc::new(Self { ctx })
    }
}

/// Auftrag als Schritt von `dv_frame`.
fn step_json(s: &DvStep, cfg: &Value) -> Value {
    match s {
        DvStep::ForcedOff(reason) => json!({"cmd": "dv_forced_off", "reason": reason}),
        DvStep::ForcedOn(reason) => json!({"cmd": "dv_forced_on", "reason": reason}),
        DvStep::WatchdogRefresh => json!({"cmd": "dv_watchdog_refresh"}),
        DvStep::LimitPct { pct, reason } => {
            json!({"cmd": "dv_limit_pct", "pct": pct, "reason": reason, "refW": dvhub_config::js::num(luox_reference_power_w(cfg))})
        }
    }
}

#[async_trait]
impl DvEnv for CtxDvEnv {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.ctx.config.effective()
    }
    fn now_ms(&self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn state_view(&self) -> Value {
        json!({"meter": *self.ctx.state.get(Slice::Meter), "victron": *self.ctx.state.get(Slice::Victron)})
    }
    fn writes_paused(&self) -> bool {
        self.ctx.ports.ctrl_view.get().get("discretionaryWritesPaused") == Some(Value::Bool(true))
    }
    fn forced_off(&self) -> Value {
        json!(self.ctx.ports.ctrl_view.get().get("forcedOff") == Some(Value::Bool(true)))
    }
    fn luox(&self) -> Option<Value> {
        self.ctx.ports.ctrl_view.get().get("dvLuox").filter(Value::is_object)
    }
    async fn commit(&self, steps: &[DvStep], until: Instant) -> Result<Value, DvReject> {
        let cfg = self.cfg();
        let steps: Vec<Value> = steps.iter().map(|s| step_json(s, &cfg)).collect();
        let names = steps.iter().filter_map(|s| s["cmd"].as_str()).collect::<Vec<_>>().join(",");
        let cmd = Command::new("dv_frame", json!({"steps": steps}), CommandOrigin::Internal("dv-modbus"));
        let error = match self.ctx.bus.call(SCHEDULER, cmd, until.saturating_duration_since(Instant::now())).await {
            Ok(v) if v["body"]["ok"] == json!(true) => return Ok(v["body"]["forcedOff"].clone()),
            Ok(v) if v["body"]["error"] == json!("nothalt") => return Err(DvReject::Nothalt),
            Ok(v) => v["body"]["error"].as_str().unwrap_or("unbekannte Antwort").to_owned(),
            Err(e) => e.to_string(),
        };
        self.ctx.events.push("dv_kern_unavailable", json!({"command": names, "error": error}), Severity::Warn);
        Err(DvReject::Kern)
    }
    /// Node `ctx.onModbusListen({requestedPort, port, fallback})` (`server.js:1615`): an alle Hörer am Port
    /// `modbus_listen` (`dvhub-ops` setzt die Tunnel-Umleitung).
    fn on_listen(&self, requested_port: u16, port: u16, fallback: bool) {
        for l in self.ctx.ports.modbus_listen.all() {
            l.on_listen(requested_port, port, fallback);
        }
    }
    fn log(&self, event: &str, data: Value, level: Option<&str>) {
        self.ctx.events.push(event, data, dvhub_core::events::severity_error_warn(level));
    }
    fn set_warning(&self, id: &str, message: Option<String>) {
        match message {
            Some(m) => self.ctx.state.warn(id, &m, false),
            None => self.ctx.state.clear_warning(id),
        }
    }
}

/// Node `state.dvRegs` (Startwerte `{0:0, 1:0, 3:0, 4:0}`) mit den Werten des Servers.
pub fn dv_regs_slice(server: &DvServer) -> Value {
    let mut m = serde_json::Map::new();
    for k in ["0", "1", "3", "4"] {
        m.insert(k.into(), json!(0));
    }
    if let Value::Object(o) = server.shared().dv_regs_json() {
        m.extend(o);
    }
    Value::Object(m)
}

/// Node `state.keepalive`: `{modbusLastQuery, appPulse: {periodSec: cfg.keepalivePulseSec}}`.
pub fn keepalive_slice(server: &DvServer, cfg: &Value) -> Value {
    let mut pulse = serde_json::Map::new();
    if let Some(p) = cfg.get("keepalivePulseSec") {
        pulse.insert("periodSec".into(), p.clone());
    }
    json!({"modbusLastQuery": server.shared().last_query, "appPulse": pulse})
}

/// Was der Dienst tut, wenn sich „Pro aktiv“ ändert (Node `server.js:3172–3186`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wechsel {
    Start,
    Open,
    Close,
}

/// DV-Modbus-Server als Dienst. Pro-Funktion wie Node: ohne aktive Lizenz lauscht er nicht
/// (`dv_interface_gated`); ein Lizenzwechsel öffnet (`dv_interface_opened`) bzw. schließt ihn
/// (`dv_interface_closed`) ohne Neustart.
#[derive(Default)]
pub struct DvDienst {
    server: OnceLock<Arc<DvServer>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl DvDienst {
    /// Der Server (für Status-Felder wie `modbusListen`).
    pub fn server(&self) -> Option<Arc<DvServer>> {
        self.server.get().cloned()
    }
}

/// Poll-Takt → DV-Register (Node `polling.js:1259–1262`: `state.dvRegs[0,1,3,4]` nach jedem Zählerlesen).
struct DvPollRegs(std::sync::Weak<DvServer>);
#[async_trait]
impl dvhub_core::ports::PollCycleListener for DvPollRegs {
    async fn after_poll(&self, cycle: &dvhub_core::ports::PollCycle) {
        // Node setzt `state.dvRegs` nur im erfolgreichen Zählerzweig (polling.js:1259): ein fehlgeschlagener Takt lässt
        // die Register stehen (sonst überschreibt er einen Schreibzugriff des Direktvermarkters auf Register 3 und
        // veröffentlicht nach einem Neuaufbau des Pollers 0 W; Befund ca65d07a1 P2).
        if cycle.meter.get("ok") != Some(&Value::Bool(true)) {
            return;
        }
        if let Some(s) = self.0.upgrade() {
            s.set_poll_regs(cycle.dv_regs);
        }
    }
}

/// Lesesicht `state.modbusListen` (Port `ModbusListenView`).
struct DvListenSicht(std::sync::Weak<DvServer>);
impl dvhub_core::ports::ModbusListenView for DvListenSicht {
    fn listen(&self) -> Value {
        self.0.upgrade().and_then(|s| s.shared().listen).unwrap_or(Value::Null)
    }
}

async fn wechsel(ctx: &Ctx, s: &DvServer, w: Wechsel) {
    match w {
        Wechsel::Start => s.start().await,
        Wechsel::Open => {
            s.start().await;
            ctx.events.push("dv_interface_opened", json!({"reason": "license_active"}), Severity::Info);
        }
        Wechsel::Close => {
            s.close();
            ctx.events.push("dv_interface_closed", json!({"reason": "license_inactive"}), Severity::Info);
        }
    }
}

#[async_trait]
impl Service for DvDienst {
    fn name(&self) -> &'static str {
        "dv-modbus"
    }

    /// Erst mit den Listenern (Node `modbus.start()` nach `web.listen`): eine Quittung an den Direktvermarkter gibt es nur,
    /// wenn Steuerzustand, Postfach `scheduler` und Begrenzer bereitstehen.
    fn phase(&self) -> Phase {
        Phase::Listeners
    }

    fn stop_stage(&self) -> StopStage {
        StopStage::Close
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let server = DvServer::new(CtxDvEnv::new(ctx.clone()));
        let _ = self.server.set(server.clone());
        // (Merge-Nachzug `dvhub`): `state.modbusListen` für `/api/integrations`.
        ctx.ports.poll_cycle.add("P18-dv-regs", Arc::new(DvPollRegs(Arc::downgrade(&server))));
        ctx.ports.modbus_listen_view.install(Arc::new(DvListenSicht(Arc::downgrade(&server))));
        let mut tasks = lock(&self.tasks);
        // Wechsel der Reihe nach abarbeiten (Start/Schließen nie überkreuz).
        let (tx, mut rx) = mpsc::unbounded_channel::<Wechsel>();
        if ctx.license.status().pro {
            let _ = tx.send(Wechsel::Start);
        } else {
            ctx.events.push("dv_interface_gated", json!({"reason": "license_inactive"}), Severity::Info);
        }
        let ltx = tx.clone();
        ctx.license.on_pro_active_change(Arc::new(move |active| {
            let _ = ltx.send(if active { Wechsel::Open } else { Wechsel::Close });
        }));
        let (c, s) = (ctx.clone(), server.clone());
        tasks.push(tokio::spawn(async move {
            while let Some(w) = rx.recv().await {
                wechsel(&c, &s, w).await;
            }
        }));
        let writers =
            (ctx.state.writer(Slice::DvRegs).ok(), ctx.state.writer(Slice::Keepalive).ok(), ctx.state.writer(Slice::DvControlValue).ok());
        let (c, s, stop) = (ctx.clone(), server, ctx.shutdown.clone());
        tasks.push(tokio::spawn(async move {
            loop {
                // Systemhinweis des DV-Servers läuft auch ohne weitere Abfrage ab.
                s.expire_warning();
                if let Some(w) = &writers.0 {
                    w.set(dv_regs_slice(&s));
                }
                if let Some(w) = &writers.1 {
                    w.set(keepalive_slice(&s, &c.config.effective()));
                }
                if let Some(w) = &writers.2 {
                    w.set(json!(crate::eebus_routes::control_value(&c).await));
                }
                tokio::select! {
                    () = tokio::time::sleep(PUBLISH_EVERY) => {}
                    () = stop.wait() => return,
                }
            }
        }));
        drop(tx);
        Ok(())
    }

    async fn stop(&self) {
        if let Some(s) = self.server() {
            s.close();
        }
        for t in lock(&self.tasks).drain(..) {
            t.abort();
        }
    }
}

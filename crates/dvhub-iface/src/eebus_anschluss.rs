//! EEBUS-Dienst am Kern: Umgebung aus `ctx` ([`CtxEebusEnv`]), Port `ctx.ports.eebus`
//! ([`EebusAnschluss`]) und Dienst-Anmeldung ([`EebusDienst`], Node `server.js:2199/3254/3593`).
//!
//! `state.ctrl` gehört dem Kern. Die vier EEBUS-Felder hält der Anschluss selbst; der Kern legt sie über
//! [`EebusPort::ctrl_values`] auf `state.ctrl`. Gelesen wird über `ports.ctrl_view`. Während der Not-Halt-Rücknahme
//! (`emergency_stop`) und der Wiederaufnahme hat der Kern seinen neuen Stand noch nicht veröffentlicht; der Anschluss
//! hält dann `discretionaryWritesPaused` und `_notHaltNeutralizing` selbst, bis der Kern-Schnappschuss nachzieht.

use crate::eebus::{BoxFut, ChildIo, ChildSink, EebusEnv, EebusService};
use crate::eebus_limit_state::Now;
use crate::eebus_prozess::EebusProzess;
use async_trait::async_trait;
use dvhub_core::bus::{CommandError, Envelope};
use dvhub_core::ports::{EebusDevice, EebusLimit, EebusLimits, EebusPort, Notification, PortError, PortResult};
use dvhub_core::service::{Phase, Service, StopStage};
use dvhub_core::{Ctx, Severity, Slice};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Felder, die Node-EEBUS direkt in `state.ctrl` schreibt.
pub const EEBUS_CTRL_KEYS: [&str; 4] = ["eebusConsumptionLimitW", "eebusConsumptionLimitUntil", "eebusProductionBlock", "eebusWallboxCapW"];

/// Postfach des Dienstes (Routen `/api/eebus/*`).
pub const BUS_TARGET: &str = "eebus";

/// Zusammenfassung für `/api/status` (Scheibe `eebus`) so oft neu.
const SUMMARY_EVERY: Duration = Duration::from_secs(2);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Umgebung des EEBUS-Dienstes aus dem Kern-Kontext.
pub struct CtxEebusEnv {
    ctx: Ctx,
    p: EebusProzess,
    ctrl: Mutex<Map<String, Value>>,
    /// Eigener Stand von `discretionaryWritesPaused`, bis der Kern-Schnappschuss gleich ist.
    paused: Mutex<Option<bool>>,
    /// Node `state.ctrl._notHaltNeutralizing` (nur während [`EebusAnschluss::emergency_stop`]).
    fenster: Mutex<bool>,
}

impl CtxEebusEnv {
    /// Muss innerhalb einer tokio-Laufzeit angelegt werden (Zeitgeber, Prozesse).
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx, p: EebusProzess::new(), ctrl: Mutex::default(), paused: Mutex::default(), fenster: Mutex::default() }
    }

    fn kern_paused(&self) -> bool {
        self.ctx.ports.ctrl_view.get().get("discretionaryWritesPaused") == Some(Value::Bool(true))
    }

    fn paused(&self) -> bool {
        let mut o = lock(&self.paused);
        let kern = self.kern_paused();
        match *o {
            Some(v) if v != kern => v,
            Some(_) => {
                *o = None;
                kern
            }
            None => kern,
        }
    }

    /// Felder für den Kern (`ctrl_values`).
    pub fn ctrl_values(&self) -> Map<String, Value> {
        lock(&self.ctrl).clone()
    }
}

impl EebusEnv for CtxEebusEnv {
    fn now(&self) -> Now {
        Now { wall: self.ctx.clock.now_ms() as f64, mono: self.p.now().mono }
    }
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.ctx.config.effective()
    }
    fn ctrl_get(&self, key: &str) -> Option<Value> {
        match key {
            "discretionaryWritesPaused" => Some(Value::Bool(self.paused())),
            "_notHaltNeutralizing" => Some(Value::Bool(*lock(&self.fenster))),
            k if EEBUS_CTRL_KEYS.contains(&k) => lock(&self.ctrl).get(k).cloned(),
            // Direkt beim §14a-Dienst: der Kern-Schnappschuss zieht erst mit dem nächsten Takt nach.
            "p14aWallboxCapW" => self.ctx.ports.grid_hooks.get().p14a_wallbox_cap_w().map(dvhub_config::js::num),
            k => self.ctx.ports.ctrl_view.get().get(k),
        }
    }
    fn ctrl_set(&self, key: &str, v: Value) {
        // Nur die eigenen Felder; alles andere in `state.ctrl` gehört dem Kern.
        if EEBUS_CTRL_KEYS.contains(&key) {
            lock(&self.ctrl).insert(key.to_owned(), v);
        }
    }
    fn meter(&self) -> Value {
        (*self.ctx.state.get(Slice::Meter)).clone()
    }
    /// Node `state.energy` (Tageszähler) – in Rust die Scheibe `costs` (`dvhub-history`, `costSummary` mit denselben Feldern).
    fn energy(&self) -> Value {
        (*self.ctx.state.get(Slice::Costs)).clone()
    }
    fn epex_data(&self) -> Value {
        self.ctx.state.get(Slice::Epex).get("data").cloned().unwrap_or(Value::Null)
    }
    fn log(&self, event: &str, data: Value, level: Option<&str>) {
        self.ctx.events.push(event, data, dvhub_core::events::severity_error_warn(level));
    }
    fn telemetry_control_event(&self, e: Value) {
        let s = |k: &str| e.get(k).and_then(Value::as_str).map(str::to_owned);
        self.ctx.ports.telemetry_sink.get().push_event(dvhub_core::ports::ControlEvent {
            ts_ms: self.ctx.clock.now_ms(),
            event_type: s("eventType").unwrap_or_default(),
            target: s("target"),
            value_num: e.get("valueNum").and_then(Value::as_f64),
            value_text: s("valueText"),
            reason: s("reason"),
            source: s("source"),
            actor: None,
            meta: e.get("meta").cloned().unwrap_or(Value::Null),
        });
    }
    /// `!!ctx.feedInLimit`.
    fn has_feed_in_limit(&self) -> bool {
        self.ctx.ports.feed_in_limit.get().has_source_limit()
    }
    /// `ctx.feedInLimit.set(source, w)` über den Schiedsrichter (`dvhub-watch`).
    fn feed_in_limit_set(&self, source: &str, w: Option<f64>) -> BoxFut<Result<(), String>> {
        self.ctx.ports.feed_in_limit.get().set_source_limit(source, w)
    }
    /// `ctx.p14a.update()`.
    fn p14a_update(&self) -> bool {
        self.ctx.ports.grid_hooks.get().p14a_update()
    }
    /// `Number(ctx.p14a?.pminW?.())`.
    fn p14a_pmin_w(&self) -> f64 {
        self.ctx.ports.grid_hooks.get().p14a_pmin_w()
    }
    /// Node `ctx.notifyDirect(n)` (`services/eebus/index.js:1047` → Benachrichtigungsdienst `sendDirect`):
    /// Feuer-und-Vergiss wie Node (`Promise.resolve(...).catch(() => {})`) – nie blockieren, nie panikieren. Ohne
    /// Tokio-Laufzeit lässt sich nichts schicken; dann verwirft es still.
    fn notify(&self, n: Value) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let meldung = notification_from_value(&n);
        let notifier = self.ctx.notify.clone();
        tokio::spawn(async move { notifier.notify(meldung).await });
    }
    fn grid_connection_cap_w(&self, kind: &str) -> Option<f64> {
        self.ctx.ports.grid.get().cap_w(kind).filter(|w| w.is_finite())
    }
    fn watch_helper(&self) -> bool {
        true
    }
    fn read_only(&self) -> bool {
        self.ctx.gate.is_read_only()
    }
    fn set_timeout(&self, ms: f64, f: Box<dyn FnOnce() + Send>) -> u64 {
        self.p.set_timeout(ms, f)
    }
    fn clear_timeout(&self, id: u64) {
        self.p.clear_timeout(id);
    }
    fn set_interval(&self, ms: f64, f: Arc<dyn Fn() + Send + Sync>) -> u64 {
        self.p.set_interval(ms, f)
    }
    fn clear_interval(&self, id: u64) {
        self.p.clear_interval(id);
    }
    fn spawn(&self, bin: &str, args: &[String], sink: ChildSink) -> Result<Box<dyn ChildIo>, String> {
        self.p.spawn(bin, args, sink)
    }
    fn executable(&self, path: &str) -> bool {
        self.p.executable(path)
    }
    fn extra_binary_candidates(&self) -> Vec<String> {
        std::env::current_exe().map(|p| crate::eebus_prozess::mitgelieferte_helfer(&p)).unwrap_or_default()
    }
    fn hostname(&self) -> String {
        self.p.hostname()
    }
    fn gen_cert(&self, bin: &str, args: Vec<String>) -> BoxFut<Result<(), String>> {
        self.p.gen_cert(bin, args)
    }
}

/// Ein EEBUS-Hinweis (`{event, level, title, body}`) wird zur Benachrichtigung (`Notification`): `event`→`trigger`,
/// `title`→`title`, `body`→`message`, `level`→`severity` (`"warning"`→Warn, `"error"`/`"critical"`→Error, sonst Info),
/// `detail` bleibt leer – Node `sendDirect` schickt dieselben vier Felder an alle Anbieter.
pub fn notification_from_value(v: &Value) -> Notification {
    let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    let level = text("level");
    let severity = match level.as_str() {
        // Node `NOTIFY_DIRECT_LEVELS`; jede Stufe kommt über `severity_level` unverändert zurück.
        "warning" | "warn" => Severity::Warn,
        "error" => Severity::Error,
        "critical" => Severity::Critical,
        "debug" => Severity::Debug,
        _ => Severity::Info,
    };
    let trigger = text("event");
    let title = text("title");
    let message = text("body");
    Notification { trigger, title, message, severity, detail: Value::Null }
}

/// Port `ctx.ports.eebus` über den laufenden Dienst.
pub struct EebusAnschluss {
    pub svc: Arc<EebusService>,
    pub env: Arc<CtxEebusEnv>,
}

/// Grenze aus dem Zustand der LPC/LPP-Maschine (`status().grid.lpc|lpp`, Node `snapshot()`); kein Node-Gegenstück –
/// Node kennt `limits()` nicht, der Port ist eine Rust-Zusammenfassung.
pub fn limit_of(v: Option<&Value>) -> Option<EebusLimit> {
    let v = v.filter(|v| v.is_object())?;
    let num = |x: Option<&Value>| x.and_then(Value::as_f64).filter(|x| x.is_finite());
    let limit_w = num(v.get("limitW"));
    Some(EebusLimit {
        active: limit_w.is_some(),
        limit_w,
        duration_s: num(v.get("limit").and_then(|l| l.get("durationS"))).map(|x| x.max(0.0) as u64),
        failsafe_w: num(v.get("failsafeW")),
        ts_ms: num(v.get("since")).map_or(0, |x| x as i64),
    })
}

impl EebusAnschluss {
    /// Ein getrenntes Gerät mit eigener Vorgabe ist nicht zurückgesetzt (Node übergeht es still).
    fn with_unreached(&self, mut r: Value) -> Value {
        if let Some(lost) = self.svc.halt_unreached() {
            let e = r.get("error").and_then(Value::as_str).map_or_else(|| lost.clone(), |e| format!("{e}; {lost}"));
            (r["ok"], r["error"]) = (json!(false), json!(e));
        }
        r
    }
}

#[async_trait]
impl EebusPort for EebusAnschluss {
    fn limits(&self) -> EebusLimits {
        let st = self.svc.status();
        let g = st.get("grid");
        EebusLimits { lpc: limit_of(g.and_then(|g| g.get("lpc"))), lpp: limit_of(g.and_then(|g| g.get("lpp"))) }
    }
    fn devices(&self) -> Vec<EebusDevice> {
        let st = self.svc.status();
        let Some(trusted) = st.get("trusted").and_then(Value::as_array) else { return Vec::new() };
        trusted
            .iter()
            .map(|t| EebusDevice {
                ski: t.get("ski").and_then(Value::as_str).unwrap_or_default().to_owned(),
                name: t.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).map(str::to_owned),
                trusted: true,
                connected: t.get("connected") == Some(&Value::Bool(true)),
            })
            .collect()
    }
    async fn set_device_limit(&self, ski: &str, w: Option<f64>) -> PortResult<()> {
        let w = w.map(dvhub_config::js::num);
        let r = self.svc.set_device_limit(ski, w.as_ref(), None).await;
        if r.get("ok") == Some(&Value::Bool(true)) {
            Ok(())
        } else {
            let e = r.get("error").and_then(Value::as_str).unwrap_or("write failed").to_owned();
            Err(PortError::Other(e))
        }
    }
    fn consumption_devices(&self) -> Vec<Value> {
        self.svc.consumption_devices()
    }
    fn lost_consumption_devices(&self) -> Vec<Value> {
        self.svc.lost_consumption_devices()
    }
    fn apply_consumption_shares(&self, shares: &Value, until_ms: Option<i64>, until_by_id: &Value) {
        self.svc.apply_consumption_shares(shares, until_ms.map(|x| x as f64), until_by_id);
    }
    fn control_issues(&self) -> Vec<Value> {
        self.svc.control_issues()
    }
    fn grid_limit_known(&self) -> bool {
        self.svc.grid_limit_known()
    }
    fn device_info(&self, ski: &str) -> Option<Value> {
        self.svc.device_info(ski)
    }
    async fn set_ems_limit(&self, ski: &str, w: Option<f64>) -> Value {
        let w = w.map(dvhub_config::js::num);
        self.svc.set_ems_limit(ski, w.as_ref()).await
    }
    async fn set_ev_current_limits(&self, ski: &str, amps: Option<Vec<f64>>) -> Value {
        let a = amps.map(|a| Value::Array(a.into_iter().map(dvhub_config::js::num).collect()));
        self.svc.set_ev_current_limits(ski, a.as_ref(), None).await
    }
    fn has_ev_limits(&self) -> bool {
        self.svc.has_ev_limits()
    }
    fn ev_min_current_a(&self, ski: &str) -> Option<f64> {
        self.svc.ev_min_current_a(ski)
    }
    /// Node `control-commands.js:226–248`: im Fenster `_notHaltNeutralizing`, nach dem Tor-Halt.
    async fn emergency_stop(&self) -> Value {
        *lock(&self.env.paused) = Some(true);
        *lock(&self.env.fenster) = true;
        let r = self.with_unreached(self.svc.emergency_stop().await);
        *lock(&self.env.fenster) = false;
        r
    }
    async fn emergency_stop_retry(&self) -> Value {
        *lock(&self.env.fenster) = true;
        let r = self.with_unreached(self.svc.emergency_stop_retry().await);
        *lock(&self.env.fenster) = false;
        r
    }
    fn resume_after_emergency_stop(&self) -> Value {
        *lock(&self.env.paused) = Some(false);
        self.svc.resume_after_emergency_stop()
    }
    fn ctrl_values(&self) -> Map<String, Value> {
        self.env.ctrl_values()
    }
    fn writes_paused(&self) -> Option<bool> {
        Some(self.env.paused())
    }
    fn status(&self) -> Value {
        self.svc.status()
    }
    fn summary(&self) -> Value {
        self.svc.summary()
    }
}

/// Dienst `eebus` (Node `eebusService.start()` / `.stop()`).
#[derive(Default)]
pub struct EebusDienst {
    anschluss: OnceLock<Arc<EebusAnschluss>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl EebusDienst {
    pub fn anschluss(&self) -> Option<Arc<EebusAnschluss>> {
        self.anschluss.get().cloned()
    }
}

/// Befehle der Routen (Node: Aufrufe `ctx.eebus.*` in `routes-api.js`).
async fn befehl(s: &Arc<EebusService>, name: &str, p: &Value) -> Result<Value, CommandError> {
    Ok(match name {
        "status" => s.status(),
        "pairing" => {
            let mut r = s.set_pairing(p.get("on") == Some(&Value::Bool(true))).await;
            if let Some(o) = r.as_object_mut() {
                o.insert("pairing".into(), s.status()["pairing"].clone());
            }
            r
        }
        "device_limit" => {
            let ski = p.get("ski").and_then(Value::as_str).unwrap_or_default();
            // `null` bleibt `null` (Node `Number(null)` = 0 W); weggefiltert hieße es „Grenze aufheben“.
            s.set_device_limit(ski, Some(p.get("w").unwrap_or(&Value::Null)), p.get("durationS")).await
        }
        "reload" => {
            s.reload().await;
            json!({"ok": true})
        }
        other => return Err(CommandError::UnknownCommand(other.into())),
    })
}

#[async_trait]
impl Service for EebusDienst {
    fn name(&self) -> &'static str {
        "eebus"
    }

    fn phase(&self) -> Phase {
        Phase::Services
    }

    fn stop_stage(&self) -> StopStage {
        StopStage::Close
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let env = Arc::new(CtxEebusEnv::new(ctx.clone()));
        let svc = EebusService::new(env.clone(), &ctx.paths.data_dir);
        let a = Arc::new(EebusAnschluss { svc: svc.clone(), env });
        let _ = self.anschluss.set(a.clone());
        ctx.ports.eebus.install(a.clone());
        // Node: `start().catch(err => pushLog('eebus_start_error', …))` – Start läuft im Hintergrund.
        let s = svc.clone();
        let mut inbox = ctx.bus.register(BUS_TARGET, 16).map_err(|e| anyhow::anyhow!("{e}"))?;
        let mut tasks = lock(&self.tasks);
        tasks.push(tokio::spawn(async move { s.start().await }));
        let s = svc.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(env) = inbox.recv().await {
                let Envelope { cmd, reply, .. } = env;
                let r = befehl(&s, &cmd.name, &cmd.payload).await;
                if let Some(tx) = reply {
                    let _ = tx.send(r);
                }
            }
        }));
        if let Ok(w) = ctx.state.writer(Slice::Eebus) {
            let stop = ctx.shutdown.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    w.set(svc.summary());
                    tokio::select! {
                        () = tokio::time::sleep(SUMMARY_EVERY) => {}
                        () = stop.wait() => return,
                    }
                }
            }));
        }
        Ok(())
    }

    async fn stop(&self) {
        if let Some(a) = self.anschluss() {
            a.svc.stop().await;
        }
        for t in lock(&self.tasks).drain(..) {
            t.abort();
        }
    }
}

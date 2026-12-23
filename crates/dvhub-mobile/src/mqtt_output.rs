//! Dienst `mqttOutput`: Publisher-Takt, HA-Discovery beim Start (nach 6 s), Befehls-Abo, Familien-Kacheln – die
//! Verdrahtung aus `server.js` @84694cce (`mqttHub.start().then(…)`, 3187–3239).
//!
//! Der Hub (`dvhub-read`) kommt je Aufruf aus `ctx.ports.mqtt_hub`; solange keiner eingesetzt ist (`subscribe` → 0), versucht
//! der Takt das Abo bei jedem Lauf erneut. Nichts verlässt den Prozess außer über den Hub (Broker per Konfig, im
//! Test nur 127.0.0.1).

use crate::app_services::app_services;
use crate::family_tiles::sink_getter;
use dvhub_core::Ctx;
use dvhub_core::events::Severity;
use dvhub_core::ports::{MqttHandler, MqttHubPort};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Waker};
use std::time::Instant;

fn started() -> Instant {
    static T: OnceLock<Instant> = OnceLock::new();
    *T.get_or_init(Instant::now)
}

struct Running {
    task: tokio::task::JoinHandle<()>,
}

static RUN: Mutex<Option<Running>> = Mutex::new(None);
/// Das laufende Befehls-Abo samt dem Hub, bei dem es angemeldet ist.
struct CmdSub {
    pattern: String,
    id: u64,
    hub: Arc<dyn MqttHubPort>,
    control: ControlQueue,
}

/// Bus-Name des Reglers (`dvhub-kern`).
const REGLER: &str = "scheduler";

type ControlQueue = tokio::sync::mpsc::UnboundedSender<Pin<Box<dyn Future<Output = ()> + Send>>>;

/// Befehle an den Regler (Sollwerte, Freigabe) einzeln nacheinander in Empfangsreihenfolge. Der Not-Halt selbst wartet hier
/// nicht ([`crate::command_subscriber::is_stop_command`]); jeder Befehl der Reihe trägt die Marke seines Empfangs, damit er
/// einen inzwischen eingetroffenen Not-Halt weder aufhebt noch umgeht.
fn control_queue(rt: &tokio::runtime::Handle) -> ControlQueue {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Pin<Box<dyn Future<Output = ()> + Send>>>();
    rt.spawn(async move {
        while let Some(command) = rx.recv().await {
            command.await;
        }
    });
    tx
}

impl CmdSub {
    fn end(&self) {
        if self.id != 0 {
            self.hub.unsubscribe(&self.pattern, self.id);
        }
    }
}

static CMD_SUB: Mutex<Option<CmdSub>> = Mutex::new(None);

/// Not-Halt und übrige Befehle (Geräte, E-Auto): sofort beim Empfang bis zur ersten Wartestelle ausführen, der Rest läuft als
/// Aufgabe. So beginnen sie in Empfangsreihenfolge wie in Node (`handleMessage` läuft synchron bis zum ersten `await`),
/// ein langsames Gerät hält aber keinen anderen Befehl auf.
fn run_in_order(rt: &tokio::runtime::Handle, command: impl Future<Output = ()> + Send + 'static) {
    let mut f = Box::pin(tokio::task::unconstrained(command));
    let _in_runtime = rt.enter();
    if f.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending() {
        rt.spawn(f);
    }
}

fn log_with(ctx: &Ctx, ev: &str, d: Value, x: Value) {
    match x {
        Value::String(s) => {
            let sev = match s.as_str() {
                "warn" => Severity::Warn,
                "error" => Severity::Error,
                _ => Severity::Info,
            };
            ctx.events.push(ev, d, sev);
        }
        actor => crate::routes::push_log(ctx, ev, d, &actor),
    }
}

/// Befehls-Abo `<prefix>/cmd/#` (Node `start()`/`resubscribe()`); neu nur bei geändertem Muster. Das alte Abo wird
/// abgemeldet: der Hub führt je Anmeldung einen eigenen Handler (Node: dieselbe Funktion in einem `Set`), nach einem
/// Wechsel hin und zurück liefe ein Befehl sonst doppelt.
pub fn ensure_command_subscription(ctx: &Ctx) {
    let cfg = ctx.config.effective();
    let pattern = crate::command_subscriber::pattern(&cfg);
    let mut g = CMD_SUB.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if g.as_ref().is_some_and(|s| s.pattern == pattern && s.id != 0) {
        return;
    }
    if let Some(old) = g.as_ref() {
        old.end();
    }
    let hub = ctx.ports.mqtt_hub.get();
    let c = ctx.clone();
    let rt = tokio::runtime::Handle::current();
    let control = g.as_ref().map_or_else(|| control_queue(&rt), |s| s.control.clone());
    let queue = control.clone();
    let h: MqttHandler = Arc::new(move |topic: &str, payload: &[u8], retain: bool| {
        let (c, topic, payload) = (c.clone(), topic.to_string(), payload.to_vec());
        let stop = crate::command_subscriber::is_stop_command(&topic, &payload);
        let to_control = !stop && crate::command_subscriber::is_control_command(&topic);
        let stamp = c.bus.stamp(REGLER);
        let command = async move {
            let svc = app_services(&c);
            let cfg = c.config.effective();
            let lc = c.clone();
            let log = move |ev: &str, d: Value, x: Value| log_with(&lc, ev, d, x);
            crate::command_subscriber::handle_message(
                &topic,
                &payload,
                retain,
                crate::command_subscriber::read_only_mode(),
                &cfg,
                svc.as_ref(),
                &log,
            )
            .await;
        };
        if to_control {
            let _ = queue.send(Box::pin(dvhub_core::bus::with_stamp(stamp, command)));
        } else {
            run_in_order(&rt, command);
        }
    });
    let id = hub.subscribe(&pattern, h);
    if id != 0 {
        let ev = if g.is_some() { "mqtt_command_subscriber_resubscribed" } else { "mqtt_command_subscriber_started" };
        ctx.events.push(ev, serde_json::json!({ "pattern": pattern }), Severity::Info);
    }
    *g = Some(CmdSub { pattern, id, hub, control });
}

/// Ein Publisher-Lauf (Node `publishOnce`).
pub fn publish_once(ctx: &Ctx) -> usize {
    let hub = ctx.ports.mqtt_hub.get();
    let cfg = ctx.config.effective();
    let svc = app_services(ctx);
    let ex = crate::mqtt_publisher::Extras {
        pickup: svc.pickup(ctx.clock.now_ms()),
        halted: ctx.gate.is_halted(),
        read_only: ctx.gate.is_read_only(),
        uptime_sec: started().elapsed().as_secs_f64(),
    };
    let state = crate::mqtt_publisher::node_state(ctx);
    let msgs = crate::mqtt_publisher::publish_once_messages(&state, &cfg, ctx.clock.now_ms(), svc.as_ref(), &ex);
    for (t, p) in control_first(&msgs, &crate::mqtt_publisher::prefix(&cfg)) {
        hub.publish(t, p.clone().into_bytes(), 0, true);
    }
    LAST_TOPIC_COUNT.store(msgs.len(), std::sync::atomic::Ordering::Relaxed);
    msgs.len()
}

/// Sendereihenfolge: `control/*` (Sollwerte, Not-Halt-Kennzeichen, Netzgrenzen) zuerst, der Rest wie in Node. So kommen sie
/// auch dann an, wenn die Verbindung mitten in einer Runde abbricht (T3-1).
pub fn control_first<'a>(msgs: &'a [(String, String)], prefix: &str) -> impl Iterator<Item = &'a (String, String)> {
    let pre = format!("{prefix}/control/");
    let (first, rest): (Vec<_>, Vec<_>) = msgs.iter().partition(|(t, _)| t.starts_with(&pre));
    first.into_iter().chain(rest)
}

/// Zahl der Topics des letzten Laufs (Node `mqttPublisher.topicCount` = `lastTopicCount`; 0 vor dem ersten Lauf).
static LAST_TOPIC_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `ctx.mqttPublisher.topicCount`.
pub fn topic_count() -> usize {
    LAST_TOPIC_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

/// HA-Discovery veröffentlichen (Node `ctx.republishHaDiscovery()`).
pub fn republish_ha_discovery(ctx: &Ctx) -> usize {
    let svc = app_services(ctx);
    let devices = svc.devices().unwrap_or_default();
    crate::ha_discovery::publish(
        ctx.ports.mqtt_hub.get().as_ref(),
        &ctx.config.effective(),
        svc.app_version().as_deref(),
        &devices,
        &svc.scheduled_devices(),
    )
}

/// HA-Discovery räumen (Node `ctx.clearHaDiscovery(prefixOverride)`).
pub fn clear_ha_discovery(ctx: &Ctx, prefix_override: Option<&str>) -> usize {
    let svc = app_services(ctx);
    let devices = svc.devices().unwrap_or_default();
    crate::ha_discovery::clear(
        ctx.ports.mqtt_hub.get().as_ref(),
        &ctx.config.effective(),
        prefix_override,
        &devices,
        &svc.scheduled_devices(),
    )
}

fn interval_ms(ctx: &Ctx) -> u64 {
    let v = ctx.config.effective().get("mqtt").and_then(|m| m.get("publishIntervalMs")).cloned().unwrap_or(Value::Null);
    let n = dvhub_config::js::to_number(Some(&v));
    if dvhub_config::js::truthy(Some(&v)) && n.is_finite() && n > 0.0 { n as u64 } else { 5000 }
}

/// Start (Node `mqttPublisher.start()` + Befehls-Abo + Kacheln + Discovery nach 6 s).
pub fn start(ctx: &Ctx, discovery_delay_ms: u64) {
    let _ = started();
    let c = ctx.clone();
    let task = tokio::spawn(async move {
        let every = interval_ms(&c);
        c.events.push(&format!("[MQTT Publisher] Starting with {every}ms interval"), Value::Null, Severity::Info);
        let boot = tokio::time::Instant::now() + std::time::Duration::from_millis(discovery_delay_ms);
        let mut discovery_done = false;
        loop {
            publish_once(&c);
            ensure_command_subscription(&c);
            let sh = crate::family_routes::shared(&c);
            sh.tiles.subscribe_all(&c.ports.mqtt_hub.get(), Some(sink_getter(&c)));
            if !discovery_done && tokio::time::Instant::now() >= boot {
                discovery_done = true;
                let n = republish_ha_discovery(&c);
                if n > 0 {
                    c.events.push("ha_discovery_published", serde_json::json!({ "count": n }), Severity::Info);
                }
            }
            let wait = if discovery_done { every } else { every.min(discovery_delay_ms.max(1)) };
            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
        }
    });
    if let Some(old) = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(Running { task }) {
        old.task.abort();
    }
}

/// Node `mqttPublisher.restart()` + `mqttCommandSubscriber.resubscribe()` (nach `applyNow`).
pub fn restart(ctx: &Ctx) {
    if RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some() {
        start(ctx, 0);
    }
    if tokio::runtime::Handle::try_current().is_ok() {
        ensure_command_subscription(ctx);
    }
}

/// Stopp (Node `close()` der drei Teile).
pub fn stop() {
    if let Some(r) = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
        r.task.abort();
    }
    if let Some(s) = CMD_SUB.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
        s.end();
    }
}

/// Dienst `mqttOutput` (Publisher, Discovery, Befehle, Kacheln).
pub struct MqttOutputService;

#[async_trait::async_trait]
impl dvhub_core::Service for MqttOutputService {
    fn name(&self) -> &'static str {
        "mqttOutput"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        start(&ctx, 6000);
        Ok(())
    }
    async fn stop(&self) {
        stop();
    }
}

/// Dienst `familyService`: Kennzahlen alle 60 s, solange jemand zuschaut.
pub struct FamilyServiceRunner;

static FAM_TASK: Mutex<Option<tokio::task::JoinHandle<()>>> = Mutex::new(None);

#[async_trait::async_trait]
impl dvhub_core::Service for FamilyServiceRunner {
    fn name(&self) -> &'static str {
        "familyService"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        ctx.events.push("family_service_started", serde_json::json!({}), Severity::Info);
        let c = ctx.clone();
        let t = tokio::spawn(async move {
            let mut iv = tokio::time::interval(std::time::Duration::from_millis(crate::family::TODAY_KPIS_REFRESH_MS));
            iv.tick().await;
            loop {
                iv.tick().await;
                let sh = crate::family_routes::shared(&c);
                if sh.family.in_demand(c.clock.now_ms()) {
                    let svc = app_services(&c);
                    sh.family.refresh_today_kpis(svc.as_ref(), &|| c.config.effective().to_value(), c.clock.now_ms()).await;
                }
            }
        });
        if let Some(old) = FAM_TASK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(t) {
            old.abort();
        }
        Ok(())
    }
    async fn stop(&self) {
        if let Some(t) = FAM_TASK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            t.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn steuer_themen_gehen_vor_dem_plan_hinaus() {
        let m = |t: &str| (t.to_string(), String::new());
        let msgs =
            [m("haus/energy/x"), m("haus/optimizer/plan"), m("haus/control/paused"), m("haus/ev/mode"), m("haus/control/grid_limit/w")];
        let order: Vec<&str> = super::control_first(&msgs, "haus").map(|(t, _)| t.as_str()).collect();
        assert_eq!(order, ["haus/control/paused", "haus/control/grid_limit/w", "haus/energy/x", "haus/optimizer/plan", "haus/ev/mode"]);
    }
}

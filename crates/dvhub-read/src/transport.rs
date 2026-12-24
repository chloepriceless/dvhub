//! Transport-Anlage wie `server.js` @84694cce: MQTT-Transport (`createMqttTransport(cfg.victron, { defaultBroker,
//! defaultBrokerAuth, onEvent })`) mit `initTransport()` (Wiederholung 5 s, verdoppelt bis 60 s) und der MQTT-Hub
//! (`createMqttHub`, Phase Transport) samt Topic-Beobachter.
//!
//! Gemeinsame Griffe ([`MqttShared`]) für Poller (Lesen, Alarme, Netzspannung), HTTP-Push (`ingest`) und – sobald
//! die Kern-Ports da sind – Tor-Senke (`dvhub-gate`), Publisher/Befehle (`dvhub-mobile`), TeslaMate (`dvhub-devices`), Routen (`dvhub-api`).

use crate::mqtt_hub::{CfgFn, LogFn, MqttHub, NowFn};
use crate::topic_observer::TopicObserver;
use async_trait::async_trait;
use dvhub_core::Ctx;
use dvhub_core::events::Severity;
use dvhub_core::service::{Phase, Service, StopStage};
use dvhub_io::mqtt::{BrokerAuth, EventFn, MqttTransport, TimeSource, TransportConfig};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Erste Wartezeit nach gescheitertem `init()`, danach × 2 bis 60 s.
pub const TRANSPORT_RETRY_FIRST_MS: u64 = 5000;
pub const TRANSPORT_RETRY_MAX_MS: u64 = 60_000;

use dvhub_types::jsvalue::truthy;

/// `defaultBroker` / `defaultBrokerAuth` (server.js): Broker der MQTT-Integration – externe `mqtt.brokerUrl` oder
/// der eingebaute, den es nur mit `mqtt.enabled` gibt.
pub fn default_broker(cfg: &Value) -> (Option<String>, Option<BrokerAuth>) {
    let m = cfg.get("mqtt").cloned().unwrap_or(Value::Null);
    if truthy(m.get("brokerUrl")) {
        let s = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string);
        let auth = BrokerAuth {
            username: s("username"),
            password: s("password"),
            reject_unauthorized: m.get("rejectUnauthorized").and_then(Value::as_bool),
        };
        return (m.get("brokerUrl").and_then(Value::as_str).map(str::to_string), Some(auth));
    }
    let embedded_on = m.get("embeddedBroker").and_then(|e| e.get("enabled")) != Some(&Value::Bool(false));
    if truthy(m.get("enabled")) && embedded_on {
        // `${port || 1883}`: Wert wie JS in den Text (Zahl, Text, true …), sonst 1883.
        let p = m.get("embeddedBroker").and_then(|e| e.get("port")).filter(|v| truthy(Some(v)));
        let p = match p {
            Some(Value::Number(n)) => dvhub_config::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
            Some(Value::String(s)) => s.clone(),
            Some(Value::Bool(_)) => "true".into(),
            Some(Value::Object(_)) => "[object Object]".into(),
            Some(Value::Array(a)) => a
                .iter()
                .map(|x| match x {
                    Value::Null => String::new(),
                    Value::String(s) => s.clone(),
                    Value::Number(n) => dvhub_config::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join(","),
            _ => "1883".into(),
        };
        return (Some(format!("mqtt://127.0.0.1:{p}")), None);
    }
    (None, None)
}

/// Wirksame Transport-Einstellungen aus der Konfig.
pub fn transport_config(cfg: &Value) -> TransportConfig {
    let (broker, auth) = default_broker(cfg);
    TransportConfig::from_victron(cfg.get("victron").unwrap_or(&Value::Null), broker.as_deref(), auth.as_ref())
}

fn severity(level: &str) -> Severity {
    dvhub_core::events::severity_error_warn(Some(level))
}

/// Gemeinsame MQTT-Griffe des Pakets.
#[derive(Default)]
pub struct MqttShared {
    pub hub: Mutex<Option<MqttHub>>,
    pub observer: Mutex<Option<TopicObserver>>,
    /// Laufender Transport mit seinen Einstellungen (neu bei geänderter `victron`/`mqtt`-Konfig).
    pub transport: Mutex<Option<(TransportConfig, MqttTransport, tokio::task::JoinHandle<()>)>>,
}

impl MqttShared {
    pub fn transport(&self) -> Option<MqttTransport> {
        self.transport.lock().ok().and_then(|g| g.as_ref().map(|(_, t, _)| t.clone()))
    }

    /// HTTP-Push (`transport.ingest`, nur DVhub-Schema).
    pub fn ingest(&self, input: &str, value: &Value, now_ms: Option<i64>) -> bool {
        let Some(t) = self.transport() else { return false };
        let (w, m) = t.now();
        t.with_cache(|c| c.ingest(input, value, now_ms, w, m)).unwrap_or(false)
    }

    /// Transport zur Konfig sicherstellen: gleiche Einstellungen → derselbe; sonst alten schließen, neuen anlegen und
    /// `initTransport()` mit Wiederholung starten. `None`, wenn der Transport nicht MQTT ist.
    pub fn ensure_transport(&self, ctx: &Ctx, cfg: &Value, time: TimeSource) -> Option<MqttTransport> {
        let is_mqtt = cfg.get("victron").and_then(|v| v.get("transport")).and_then(Value::as_str) == Some("mqtt");
        let mut g = self.transport.lock().ok()?;
        if !is_mqtt {
            if let Some((_, t, h)) = g.take() {
                h.abort();
                t.destroy();
            }
            return None;
        }
        let tc = transport_config(cfg);
        if let Some((old, t, _)) = g.as_ref()
            && *old == tc
        {
            return Some(t.clone());
        }
        if let Some((_, t, h)) = g.take() {
            h.abort();
            t.destroy();
        }
        let events = ctx.events.clone();
        let on_event: EventFn = Arc::new(move |e, d, l| events.push(e, d, severity(l)));
        let t = MqttTransport::new(tc.clone(), time, Some(on_event));
        let t2 = t.clone();
        let task = tokio::spawn(async move {
            let mut delay = TRANSPORT_RETRY_FIRST_MS;
            loop {
                match t2.init().await {
                    Ok(()) => {
                        tracing::info!("Transport initialisiert: mqtt");
                        return;
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "Transport init fehlgeschlagen");
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                        delay = (delay * 2).min(TRANSPORT_RETRY_MAX_MS);
                    }
                }
            }
        });
        *g = Some((tc, t.clone(), task));
        Some(t)
    }

    pub fn close_transport(&self) {
        if let Some((_, t, h)) = self.transport.lock().ok().and_then(|mut g| g.take()) {
            h.abort();
            t.destroy();
        }
    }
}

/// Dienst „mqttHub“ (Phase Transport): Hub starten (eingebetteter Broker nur 127.0.0.1), danach Topic-Beobachter.
pub struct MqttHubService {
    pub shared: Arc<MqttShared>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl MqttHubService {
    pub fn new(shared: Arc<MqttShared>) -> Self {
        Self { shared, tasks: Mutex::new(Vec::new()) }
    }
}

/// Hub und Beobachter zu einem Kontext bauen (auch für Tests).
pub fn build_hub(ctx: &Ctx) -> (MqttHub, TopicObserver) {
    let cfg_handle = ctx.config.clone();
    let get_cfg: CfgFn = Arc::new(move || cfg_handle.effective().to_value());
    let events = ctx.events.clone();
    let push_log: LogFn = Arc::new(move |e, d, l| events.push(e, d, severity(l)));
    let clock = ctx.clock.clone();
    let now: NowFn = Arc::new(move || clock.now_ms());
    let hub = MqttHub::new(get_cfg, push_log.clone(), now.clone());
    let obs = TopicObserver::new(hub.clone(), push_log, now, None);
    (hub, obs)
}

#[async_trait]
impl Service for MqttHubService {
    fn name(&self) -> &'static str {
        "mqttHub"
    }
    fn phase(&self) -> Phase {
        Phase::Transport
    }
    fn stop_stage(&self) -> StopStage {
        StopStage::Close
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        // Ports für andere Pakete: lesen die gemeinsamen Griffe je Aufruf (Transport wechselt mit
        // der Konfig, Hub erst nach dem Start da).
        ctx.ports.mqtt_hub.install(Arc::new(HubPort(self.shared.clone())));
        ctx.ports.mqtt_transport.install(Arc::new(TransportPort(self.shared.clone())));
        // VRM-Anlage auflösen: früh, damit `dvhub-forecast`/`dvhub-history`/`dvhub-prices` ihn beim eigenen Start schon finden.
        ctx.ports.vrm_site.install(Arc::new(crate::vrm_site::VrmSitePort::new(Arc::new(crate::vrm_site::HttpVrmFetch(ctx.http.clone())))));
        let (hub, obs) = build_hub(&ctx);
        if let Ok(mut g) = self.shared.hub.lock() {
            *g = Some(hub.clone());
        }
        if let Ok(mut g) = self.shared.observer.lock() {
            *g = Some(obs.clone());
        }
        let started = tokio::spawn(async move {
            // Node: mqttHub.start().then(() => mqttTopicObserver.start()) – der Beobachter prüft je Minute auf Leerlauf.
            hub.start().await;
            obs.start();
            let mut iv = tokio::time::interval(Duration::from_secs(60));
            iv.tick().await;
            loop {
                iv.tick().await;
                obs.check_idle();
            }
        });
        self.tasks.lock().map_err(|_| anyhow::anyhow!("lock"))?.push(started);
        Ok(())
    }

    async fn stop(&self) {
        if let Ok(mut t) = self.tasks.lock() {
            for h in t.drain(..) {
                h.abort();
            }
        }
        if let Some(o) = self.shared.observer.lock().ok().and_then(|mut g| g.take()) {
            o.close();
        }
        let hub = self.shared.hub.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = hub {
            h.close().await;
        }
        self.shared.close_transport();
    }
}

/// Port [`dvhub_core::ports::MqttHubPort`] über [`MqttShared`] (Node `ctx.mqttHub` + `topicObserver`).
pub struct HubPort(pub Arc<MqttShared>);

impl HubPort {
    fn hub(&self) -> Option<MqttHub> {
        self.0.hub.lock().ok().and_then(|g| g.clone())
    }
    fn observer(&self) -> Option<TopicObserver> {
        self.0.observer.lock().ok().and_then(|g| g.clone())
    }
}

#[async_trait]
impl dvhub_core::ports::MqttHubPort for HubPort {
    fn status(&self) -> Value {
        self.hub().map_or(Value::Null, |h| h.status())
    }
    fn log(&self, limit: Option<&Value>) -> Value {
        self.hub().map_or_else(|| Value::Array(Vec::new()), |h| h.log(limit))
    }
    fn connected(&self) -> bool {
        self.hub().is_some_and(|h| h.connected())
    }
    fn publish(&self, topic: &str, payload: Vec<u8>, qos: u8, retain: bool) {
        if let Some(h) = self.hub() {
            h.publish(topic, payload, qos, retain);
        }
    }
    fn try_publish(&self, topic: &str, payload: Vec<u8>, qos: u8, retain: bool) -> bool {
        self.hub().is_some_and(|h| h.try_publish(topic, payload, qos, retain))
    }
    fn subscribe(&self, pattern: &str, handler: dvhub_core::ports::MqttHandler) -> u64 {
        self.hub().map_or(0, |h| h.subscribe(pattern, handler))
    }
    fn unsubscribe(&self, pattern: &str, id: u64) {
        if let Some(h) = self.hub() {
            h.unsubscribe(pattern, id);
        }
    }
    async fn action(&self, action: &str) -> Value {
        let Some(h) = self.hub() else { return serde_json::json!({ "ok": false, "error": "mqtt_hub_unavailable" }) };
        match action {
            "connect" => h.connect().await,
            "disconnect" => h.disconnect().await,
            "restart" => h.restart().await,
            _ => serde_json::json!({ "ok": false, "error": "unknown_action" }),
        }
    }
    fn topics(&self) -> Vec<Value> {
        self.observer().map(|o| o.topics()).unwrap_or_default()
    }
    fn observed_since(&self) -> Option<i64> {
        self.observer().and_then(|o| o.observed_since())
    }
    fn observing(&self) -> bool {
        self.observer().is_some_and(|o| o.observing())
    }
}

/// Port [`dvhub_core::ports::MqttTransportPort`] über den laufenden MQTT-Transport (Node `transport`, `type === 'mqtt'`).
pub struct TransportPort(pub Arc<MqttShared>);

#[async_trait]
impl dvhub_core::ports::MqttTransportPort for TransportPort {
    fn ingest(&self, input: &str, value: &Value, now_ms: Option<i64>) -> bool {
        self.0.ingest(input, value, now_ms)
    }
    fn input_status(&self) -> Value {
        let Some(t) = self.0.transport() else { return Value::Null };
        let (w, m) = t.now();
        t.with_cache(|c| c.input_status(None, w, m)).flatten().map_or(Value::Null, Value::Object)
    }
    /// `brokerMode === 'hub'` (Transport hängt am eingebetteten Broker des Hubs).
    fn broker_mode(&self) -> bool {
        self.0.transport().is_some_and(|t| t.config().broker_mode == dvhub_io::mqtt::BrokerMode::Hub)
    }
    fn schema(&self) -> Option<String> {
        self.0.transport().map(|t| {
            match t.config().schema {
                dvhub_io::mqtt::Schema::Dvhub => "dvhub",
                dvhub_io::mqtt::Schema::Venus => "venus",
            }
            .to_string()
        })
    }
    fn prefix(&self) -> Option<String> {
        self.0.transport().map(|t| dvhub_io::mqtt::dvhub_prefix(t.config().topic_prefix.as_deref()))
    }
    fn push_only(&self) -> bool {
        self.0.transport().is_some_and(|t| t.config().push_only())
    }
    fn connected(&self) -> bool {
        self.0.transport().is_some_and(|t| t.connected())
    }
    fn serves(&self, cfg: &Value) -> bool {
        self.0.transport().is_some_and(|t| *t.config() == transport_config(cfg))
    }
    fn stale_max_age_ms(&self) -> Option<f64> {
        self.0.transport().map(|t| t.config().stale_max_age_ms)
    }
    /// `{ mqttValue, ts }` (die monotone Marke ist in Node nicht aufzählbar und fehlt deshalb auch hier).
    async fn read_point(&self, name: &str) -> dvhub_core::ports::PortResult<Value> {
        let Some(t) = self.0.transport() else { return Err(dvhub_core::ports::PortError::Unavailable("kein MQTT-Transport".into())) };
        match t.read_point(name).await {
            Ok((v, ts, _)) => Ok(serde_json::json!({ "mqttValue": v, "ts": ts })),
            Err(e) => Err(dvhub_core::ports::PortError::Other(e.to_string())),
        }
    }
    async fn publish(&self, topic: &str, payload: Vec<u8>, qos: u8) -> Result<(), (bool, String)> {
        if dvhub_io::guard::is_read_only() {
            return Err((true, format!("Schreibzugriff im Lese-Modus abgelehnt (MQTT {topic})")));
        }
        match self.0.transport() {
            Some(t) => t.writer().publish(topic, payload, qos),
            None => Err((true, "kein MQTT-Transport".into())),
        }
    }
}

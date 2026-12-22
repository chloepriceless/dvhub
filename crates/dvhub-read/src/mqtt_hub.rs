//! MQTT-Hub wie `services/mqtt/index.js` @84694cce: eine Client-Verbindung für Integrationen (Publisher, HA-Discovery,
//! Befehle, Familienkacheln, TeslaMate, Topic-Beobachter), externer Broker (`mqtt.brokerUrl`) oder der eingebettete
//! ([`crate::mqtt_broker::MiniBroker`], nur 127.0.0.1). Abos mit Wildcards je Muster (Handler-Mengen, Treffer-Merkliste
//! bis 5000 Topics), Zustandsmaschine (`getStatus`), Ereignis-Ring (200, `getLog`), gleiche Meldungen höchstens alle
//! 5 min ins Systemprotokoll, Steuerung ohne Neustart (`connect`/`disconnect`/`restart`).
//!
//! Ganz aus, wenn `mqtt.enabled` nicht gesetzt ist (Node: Hauptschalter). Abweichung A-P05-24: Zustandswechsel der
//! Verbindung aus der `rumqttc`-Ereignisschleife abgeleitet (mqtt.js-Ereignisse `offline`/`close`/`reconnect` in
//! derselben Reihenfolge nachgestellt), Fehlertexte für Socket-Fehler wie Node (`connect ECONNREFUSED h:p`), sonst
//! der `rumqttc`-Text. TLS (`mqtts:`/`ssl:`/`tls:`) und WebSocket (`ws:`/`wss:`) über den lokalen Tunnel
//! [`dvhub_io::mqtt_tunnel`] mit den Node-Fehlertexten; auch `mqtt:` läuft durch ihn, weil er zu große fremde Nachrichten
//! aussortiert (T3-2: `rumqttc` trennt sonst die Verbindung); `rejectUnauthorized` nur wenn boolesch gesetzt, sonst Prüfung an.

use crate::mqtt_broker::MiniBroker;
use dvhub_io::mqtt::{js_number, parse_broker_url};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const LOG_RING_MAX: usize = 200;
pub const PUSHLOG_DEDUPE_MS: i64 = 5 * 60 * 1000;
pub const DEFAULT_RECONNECT_MS: f64 = 5000.0;
pub const DEFAULT_CONNECT_TIMEOUT_MS: f64 = 10000.0;
const MATCH_CACHE_MAX: usize = 5000;
/// Gemerkte Themen für die Meldung „zu groß“ (je Thema höchstens alle [`PUSHLOG_DEDUPE_MS`]).
const OVERSIZE_TOPICS_MAX: usize = 256;

/// Empfänger einer Nachricht: (Topic, Nutzlast, retain).
pub type Handler = Arc<dyn Fn(&str, &[u8], bool) + Send + Sync>;
/// Konfig lesen (`getCfg()`).
pub type CfgFn = Arc<dyn Fn() -> Value + Send + Sync>;
/// Systemprotokoll (`pushLog(event, details, level)`).
pub type LogFn = Arc<dyn Fn(&str, Value, &str) + Send + Sync>;
/// Wanduhr in ms.
pub type NowFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// `mqttTopicMatch(pattern, topic)` (Hub-eigener Vergleich, ohne `$`-Sonderregel).
pub fn hub_topic_match(pattern: &str, topic: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let top: Vec<&str> = topic.split('/').collect();
    for (i, p) in pat.iter().enumerate() {
        if *p == "#" {
            return true;
        }
        if i >= top.len() {
            return false;
        }
        if *p != "+" && *p != top[i] {
            return false;
        }
    }
    pat.len() == top.len()
}

/// `finitePositive(value, fallback)`.
pub fn finite_positive(v: Option<&Value>, fallback: f64) -> f64 {
    let n = js_number(v);
    if n.is_finite() && n > 0.0 { n } else { fallback }
}

/// `redactUrlCreds` für Broker-Adressen: Benutzer/Passwort → `***`.
pub fn redact_url_creds(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    match parse_broker_url(raw) {
        Some(u) if u.username.as_deref().is_some_and(|s| !s.is_empty()) || u.password.as_deref().is_some_and(|s| !s.is_empty()) => {
            let Some(i) = raw.find("//") else { return raw.to_string() };
            let rest = &raw[i + 2..];
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let Some(at) = rest[..end].rfind('@') else { return raw.to_string() };
            let user = if u.username.as_deref().is_some_and(|s| !s.is_empty()) { "***" } else { "" };
            let pass = if u.password.as_deref().is_some_and(|s| !s.is_empty()) { ":***" } else { "" };
            format!("{}//{user}{pass}@{}", &raw[..i], &rest[at + 1..])
        }
        Some(_) => raw.to_string(),
        None => {
            if raw.contains('@') {
                "***@redacted".into()
            } else {
                raw.to_string()
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct HubStatus {
    enabled: bool,
    state: &'static str,
    broker_url: Option<String>,
    embedded: bool,
    embedded_listening: bool,
    embedded_port: Option<f64>,
    client_id: Option<String>,
    started_at: Option<i64>,
    connected_at: Option<i64>,
    disconnected_at: Option<i64>,
    last_error: Option<String>,
    last_error_at: Option<i64>,
    reconnects: u64,
    connect_attempts: u64,
    manual_stop: bool,
}

struct Client {
    client: rumqttc::AsyncClient,
    task: tokio::task::JoinHandle<()>,
    generation: u64,
}

struct Inner {
    get_cfg: CfgFn,
    push_log: LogFn,
    now: NowFn,
    status: Mutex<HubStatus>,
    log_ring: Mutex<VecDeque<Value>>,
    last_pushed: Mutex<(Option<String>, i64, u64)>,
    reconnect_ms: Mutex<f64>,
    handlers: Mutex<BTreeMap<String, Vec<(u64, Handler)>>>,
    match_cache: Mutex<HashMap<String, Vec<String>>>,
    next_handler: AtomicU64,
    client: Mutex<Option<Client>>,
    connected: AtomicBool,
    generation: AtomicU64,
    broker: Mutex<Option<MiniBroker>>,
    /// Zu große Nachrichten: Richtung + Thema → zuletzt gemeldet.
    oversize_at: Mutex<HashMap<String, i64>>,
}

/// Der Hub (`createMqttHub(ctx)`).
#[derive(Clone)]
pub struct MqttHub {
    inner: Arc<Inner>,
}

fn mqtt_cfg(cfg: &Value) -> Value {
    cfg.get("mqtt").filter(|m| m.is_object()).cloned().unwrap_or_else(|| json!({}))
}

use dvhub_types::jsvalue::truthy;

impl MqttHub {
    pub fn new(get_cfg: CfgFn, push_log: LogFn, now: NowFn) -> Self {
        Self {
            inner: Arc::new(Inner {
                get_cfg,
                push_log,
                now,
                status: Mutex::new(HubStatus { state: "idle", ..Default::default() }),
                log_ring: Mutex::new(VecDeque::new()),
                last_pushed: Mutex::new((None, 0, 0)),
                reconnect_ms: Mutex::new(DEFAULT_RECONNECT_MS),
                handlers: Mutex::new(BTreeMap::new()),
                match_cache: Mutex::new(HashMap::new()),
                next_handler: AtomicU64::new(1),
                client: Mutex::new(None),
                connected: AtomicBool::new(false),
                generation: AtomicU64::new(0),
                broker: Mutex::new(None),
                oversize_at: Mutex::new(HashMap::new()),
            }),
        }
    }

    fn cfg(&self) -> Value {
        mqtt_cfg(&(self.inner.get_cfg)())
    }

    fn now(&self) -> i64 {
        (self.inner.now)()
    }

    fn st<R>(&self, f: impl FnOnce(&mut HubStatus) -> R) -> R {
        let mut g = self.inner.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut g)
    }

    /// `logEvent(level, msg, { audit })`.
    fn log_event(&self, level: &str, msg: &str, audit: bool) {
        let now = self.now();
        if let Ok(mut r) = self.inner.log_ring.lock() {
            r.push_back(json!({"ts": now, "level": level, "msg": msg}));
            if r.len() > LOG_RING_MAX {
                r.pop_front();
            }
        }
        if !audit {
            return;
        }
        let suffix = {
            let Ok(mut lp) = self.inner.last_pushed.lock() else { return };
            if lp.0.as_deref() == Some(msg) && now - lp.1 < PUSHLOG_DEDUPE_MS {
                lp.2 += 1;
                return;
            }
            let s = if lp.2 > 0 { format!(" ({}× gleiche Meldung unterdrückt)", lp.2) } else { String::new() };
            *lp = (Some(msg.to_string()), now, 0);
            s
        };
        let lvl = match level {
            "error" => "error",
            "warn" => "warn",
            _ => "info",
        };
        (self.inner.push_log)(&format!("[MQTT] {msg}{suffix}"), json!({}), lvl);
    }

    /// Zu große Nachricht verworfen: je Thema höchstens alle 5 min melden, die Verbindung bleibt.
    fn note_oversize(&self, what: &str, topic: &str, bytes: u64) {
        let now = self.now();
        {
            let Ok(mut m) = self.inner.oversize_at.lock() else { return };
            let key = format!("{what} {topic}");
            if m.get(&key).is_some_and(|at| now - at < PUSHLOG_DEDUPE_MS) {
                return;
            }
            if m.len() >= OVERSIZE_TOPICS_MAX {
                m.retain(|_, at| now - *at < PUSHLOG_DEDUPE_MS);
                if m.len() >= OVERSIZE_TOPICS_MAX {
                    return;
                }
            }
            m.insert(key, now);
        }
        let max = dvhub_io::mqtt_tunnel::MAX_PACKET;
        self.log_event("warn", &format!("{what} message too large, dropped: {topic} ({bytes} bytes, limit {max})"), true);
    }

    fn should_use_embedded(m: &Value) -> bool {
        !truthy(m.get("brokerUrl")) && m.get("embeddedBroker").and_then(|e| e.get("enabled")) != Some(&Value::Bool(false))
    }

    fn embedded_port(m: &Value) -> f64 {
        let p = js_number(m.get("embeddedBroker").and_then(|e| e.get("port")));
        if p == 0.0 || p.is_nan() { 1883.0 } else { p }
    }

    fn broker_url(m: &Value) -> String {
        if truthy(m.get("brokerUrl")) {
            return m.get("brokerUrl").and_then(Value::as_str).unwrap_or_default().to_string();
        }
        format!("mqtt://127.0.0.1:{}", dvhub_config::js::number_to_string(Self::embedded_port(m)))
    }

    async fn start_embedded(&self, m: &Value) {
        if self.inner.broker.lock().map(|b| b.is_some()).unwrap_or(false) {
            self.st(|s| s.embedded_listening = true);
            return;
        }
        let port = Self::embedded_port(m);
        self.st(|s| s.embedded_port = Some(port));
        let p16 = if port.fract() == 0.0 && (0.0..=65535.0).contains(&port) { Some(port as u16) } else { None };
        let res = match p16 {
            Some(p) => MiniBroker::start(p).await.map_err(|e| e.to_string()),
            None => Err(format!("options.port should be >= 0 and < 65536. Received {}.", dvhub_config::js::number_to_string(port))),
        };
        match res {
            Ok(b) => {
                if let Ok(mut g) = self.inner.broker.lock() {
                    *g = Some(b);
                }
                self.st(|s| s.embedded_listening = true);
                self.log_event(
                    "info",
                    &format!("Embedded broker listening on 127.0.0.1:{}", dvhub_config::js::number_to_string(port)),
                    true,
                );
            }
            Err(e) => {
                let msg = if e.contains("in use") || e.contains("Address in use") || e.contains("os error 98") || e.contains("os error 48")
                {
                    format!("listen EADDRINUSE: address already in use 127.0.0.1:{}", dvhub_config::js::number_to_string(port))
                } else {
                    e
                };
                self.log_event(
                    "warn",
                    &format!("Embedded broker port {} in use, skipping: {msg}", dvhub_config::js::number_to_string(port)),
                    true,
                );
                self.st(|s| s.embedded_listening = false);
            }
        }
    }

    fn open_client(&self, m: &Value) -> &'static str {
        let url = Self::broker_url(m);
        let reconnect = finite_positive(m.get("reconnectPeriodMs"), DEFAULT_RECONNECT_MS);
        let connect_timeout = finite_positive(m.get("connectTimeoutMs"), DEFAULT_CONNECT_TIMEOUT_MS);
        if let Ok(mut r) = self.inner.reconnect_ms.lock() {
            *r = reconnect;
        }
        let client_id = m.get("clientId").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let redacted = redact_url_creds(&url);
        self.st(|s| {
            s.broker_url = Some(redacted.clone());
            s.client_id = client_id.clone();
            s.state = "connecting";
            s.connect_attempts += 1;
            s.manual_stop = false;
        });
        self.log_event("info", &format!("Connecting to {redacted}"), false);
        let generation = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // Node: `rejectUnauthorized` nur, wenn boolesch gesetzt; sonst mqtt.js-/`ws`-Vorgabe (Prüfung an).
        let reject = m.get("rejectUnauthorized").and_then(Value::as_bool);
        let endpoint = match parse_broker_url(&url) {
            Some(u) => dvhub_io::mqtt_tunnel::Endpoint::of(&u, reject),
            None => {
                let e = format!("Missing protocol: {redacted}");
                self.st(|s| {
                    s.state = "offline";
                    s.last_error = Some(e.clone());
                    s.last_error_at = Some(self.now());
                });
                self.log_event("error", &format!("Client error: {e}"), true);
                return "offline";
            }
        };
        let (host, port) = (endpoint.host().to_string(), endpoint.port());
        // rumqttc spricht mit dem lokalen Tunnel, der den echten Weg öffnet und zu große Nachrichten aussortiert.
        let tunnel = match dvhub_io::mqtt_tunnel::Tunnel::start(endpoint.into_upstream()) {
            Ok(t) => t,
            Err(e) => {
                let e = e.to_string();
                self.st(|s| {
                    s.state = "offline";
                    s.last_error = Some(e.clone());
                    s.last_error_at = Some(self.now());
                });
                self.log_event("error", &format!("Client error: {e}"), true);
                return "offline";
            }
        };
        let id = client_id.unwrap_or_else(|| format!("mqttjs_{:08x}", (self.now() as u64 ^ u64::from(std::process::id())) as u32));
        let mut opts = rumqttc::MqttOptions::new(id, "127.0.0.1", tunnel.port());
        opts.set_max_packet_size(dvhub_io::mqtt_tunnel::MAX_PACKET, dvhub_io::mqtt_tunnel::MAX_PACKET);
        opts.set_clean_session(true);
        let ka = js_number(m.get("keepaliveSec"));
        opts.set_keep_alive(Duration::from_secs(if ka.is_finite() && ka > 0.0 { ka as u64 } else { 60 }));
        let text = |k: &str| m.get(k).filter(|v| truthy(Some(v))).and_then(Value::as_str).map(str::to_string);
        let (user, pass) = dvhub_types::mqtt_auth::credentials(&url, text("username"), text("password"));
        if user.is_some() || pass.is_some() {
            opts.set_credentials(user.unwrap_or_default(), pass.unwrap_or_default());
        }
        let (client, mut ev) = rumqttc::AsyncClient::new(opts, 1024);
        let me = self.clone();
        let cl = client.clone();
        let task = tokio::spawn(async move {
            let mine = |me: &MqttHub| me.inner.generation.load(Ordering::SeqCst) == generation;
            // mqtt.js: `offline` einmal je Ausfall (auch ohne je verbunden gewesen zu sein), danach `reconnecting`
            // bis zum nächsten CONNACK.
            let mut reconnecting = false;
            loop {
                // `connectTimeoutMs` gilt nur dem Verbindungsaufbau (mqtt.js): eine stille, aber verbundene Sitzung
                // (Keep-Alive 60 s) ist kein Ausfall (Befund 29792f6e2 P1).
                let polled = if me.inner.connected.load(Ordering::SeqCst) {
                    Ok(ev.poll().await)
                } else {
                    tokio::time::timeout(Duration::from_millis(connect_timeout as u64), ev.poll()).await
                };
                if !mine(&me) {
                    return;
                }
                match polled {
                    Ok(Ok(rumqttc::Event::Incoming(rumqttc::Packet::ConnAck(ack)))) if ack.code == rumqttc::ConnectReturnCode::Success => {
                        reconnecting = false;
                        me.inner.connected.store(true, Ordering::SeqCst);
                        let at = me.now();
                        let url = me.st(|s| {
                            s.state = "connected";
                            s.connected_at = Some(at);
                            s.broker_url.clone().unwrap_or_default()
                        });
                        me.log_event("info", &format!("Connected to {url}"), true);
                        // Alle registrierten Muster neu abonnieren (nie in der Schleife warten).
                        let pats: Vec<String> = me.inner.handlers.lock().map(|h| h.keys().cloned().collect()).unwrap_or_default();
                        for p in pats {
                            let _ = cl.try_subscribe(p, rumqttc::QoS::AtMostOnce);
                        }
                    }
                    Ok(Ok(rumqttc::Event::Incoming(rumqttc::Packet::Publish(p)))) => {
                        match dvhub_io::mqtt_tunnel::oversize_report(&p.topic, &p.payload) {
                            Some((topic, bytes)) => me.note_oversize("Incoming", &topic, bytes),
                            None => me.dispatch(&p.topic, &p.payload, p.retain),
                        }
                    }
                    Ok(Ok(rumqttc::Event::Incoming(rumqttc::Packet::Disconnect))) => {
                        me.log_event("warn", "Broker sent DISCONNECT", true);
                    }
                    Ok(Ok(_)) => {}
                    other => {
                        if !me.on_connection_lost(&other, &tunnel, &host, port, &mut reconnecting, reconnect, generation).await {
                            return;
                        }
                    }
                }
            }
        });
        if let Ok(mut c) = self.inner.client.lock() {
            *c = Some(Client { client, task, generation });
        }
        // Node: `mqtt.connect()` ist synchron, `connect()`/`restart()` melden den Zustand davor (`connecting`) – nie einen,
        // den der Client-Task inzwischen gesetzt hat.
        "connecting"
    }

    /// Verbindung verloren oder Aufbau gescheitert: Fehler melden (einmal je Ausfall `offline`), `reconnect` warten, neu starten.
    /// `false`, wenn dieser Client inzwischen von einem neueren abgelöst wurde (Task beenden).
    #[allow(clippy::too_many_arguments)]
    async fn on_connection_lost(
        &self,
        other: &Result<Result<rumqttc::Event, rumqttc::ConnectionError>, tokio::time::error::Elapsed>,
        tunnel: &dvhub_io::mqtt_tunnel::Tunnel,
        host: &str,
        port: u16,
        reconnecting: &mut bool,
        reconnect: f64,
        generation: u64,
    ) -> bool {
        let me = self;
        // Meldung des Tunnels (echter Weg) vor der eigenen; `text: None` = mqtt.js meldet nur `close`.
        let fail = tunnel.take_fail();
        let (msg, plain, times) = match (other, fail) {
            (_, Some(f)) => (f.text.clone().unwrap_or_default(), f.text.is_none(), if f.twice { 2 } else { 1 }),
            (Ok(Err(e)), None) => (hub_error_text(e, host, port), is_plain_close(e), 1),
            _ => ("connack timeout".to_string(), false, 1),
        };
        me.inner.connected.store(false, Ordering::SeqCst);
        if !plain {
            // mqtt.js `handleTLSerrors`: TLS-Fehler vor `secureConnect` kommen zweimal als `error`.
            for _ in 0..times {
                let at = me.now();
                me.st(|s| {
                    s.last_error = Some(msg.clone());
                    s.last_error_at = Some(at);
                });
                me.log_event("error", &format!("Client error: {msg}"), true);
            }
        }
        if !*reconnecting {
            *reconnecting = true;
            let at = me.now();
            me.st(|s| {
                s.state = "offline";
                s.disconnected_at = Some(at);
            });
            me.log_event("warn", "Client offline", true);
        }
        let at = me.now();
        me.st(|s| {
            if matches!(s.state, "connected" | "connecting" | "reconnecting") {
                s.disconnected_at = Some(at);
            }
            s.state = if s.manual_stop { "stopped" } else { "offline" };
        });
        me.log_event("warn", "Connection closed", false);
        tokio::time::sleep(Duration::from_millis(reconnect as u64)).await;
        if me.inner.generation.load(Ordering::SeqCst) != generation {
            return false;
        }
        let (n, url) = me.st(|s| {
            s.state = "reconnecting";
            s.reconnects += 1;
            s.connect_attempts += 1;
            (s.reconnects, s.broker_url.clone().unwrap_or_default())
        });
        me.log_event("info", &format!("Reconnecting to {url} (attempt {n})"), false);
        true
    }

    fn dispatch(&self, topic: &str, payload: &[u8], retain: bool) {
        let pats = {
            let Ok(mut mc) = self.inner.match_cache.lock() else { return };
            if let Some(p) = mc.get(topic) {
                p.clone()
            } else {
                let p: Vec<String> = self
                    .inner
                    .handlers
                    .lock()
                    .map(|h| h.keys().filter(|k| hub_topic_match(k, topic)).cloned().collect())
                    .unwrap_or_default();
                if mc.len() >= MATCH_CACHE_MAX {
                    mc.clear();
                }
                mc.insert(topic.to_string(), p.clone());
                p
            }
        };
        let hs: Vec<Handler> = self
            .inner
            .handlers
            .lock()
            .map(|h| pats.iter().filter_map(|p| h.get(p)).flat_map(|v| v.iter().map(|(_, f)| f.clone())).collect())
            .unwrap_or_default();
        for f in hs {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(topic, payload, retain))).is_err() {
                (self.inner.push_log)(&format!("[MQTT] Handler error for {topic}: panic"), json!({}), "error");
            }
        }
    }

    /// `start()`. Rückgabe: Zustand direkt nach dem Öffnen des Clients (Node liest `status.state` nach `await start()`,
    /// bevor ein E/A-Ereignis laufen kann).
    pub async fn start(&self) -> &'static str {
        let m = self.cfg();
        let enabled = truthy(m.get("enabled"));
        let now = self.now();
        self.st(|s| {
            s.enabled = enabled;
            s.started_at = Some(now);
        });
        if !enabled {
            self.st(|s| s.state = "disabled");
            self.log_event("info", "MQTT disabled in config (mqtt.enabled=false)", false);
            return "disabled";
        }
        let embedded = Self::should_use_embedded(&m);
        self.st(|s| s.embedded = embedded);
        if embedded {
            self.start_embedded(&m).await;
        }
        self.open_client(&m)
    }

    /// Muster abonnieren; Rückgabe = Kennung für [`Self::unsubscribe`].
    pub fn subscribe(&self, pattern: &str, handler: Handler) -> u64 {
        let id = self.inner.next_handler.fetch_add(1, Ordering::SeqCst);
        let new = {
            let Ok(mut h) = self.inner.handlers.lock() else { return id };
            let e = h.entry(pattern.to_string()).or_default();
            e.push((id, handler));
            e.len() == 1
        };
        if new && let Ok(mut mc) = self.inner.match_cache.lock() {
            mc.clear();
        }
        if self.connected()
            && let Some(c) = self.inner.client.lock().ok().and_then(|g| g.as_ref().map(|c| c.client.clone()))
        {
            let _ = c.try_subscribe(pattern, rumqttc::QoS::AtMostOnce);
        }
        id
    }

    /// Handler abmelden; der letzte eines Musters beendet auch das Abo beim Broker.
    pub fn unsubscribe(&self, pattern: &str, id: u64) {
        let gone = {
            let Ok(mut h) = self.inner.handlers.lock() else { return };
            let Some(v) = h.get_mut(pattern) else { return };
            v.retain(|(i, _)| *i != id);
            if !v.is_empty() {
                return;
            }
            h.remove(pattern);
            true
        };
        if gone {
            if let Ok(mut mc) = self.inner.match_cache.lock() {
                mc.clear();
            }
            if self.connected()
                && let Some(c) = self.inner.client.lock().ok().and_then(|g| g.as_ref().map(|c| c.client.clone()))
            {
                let _ = c.try_unsubscribe(pattern);
            }
        }
    }

    /// `publish(topic, payload, { qos, retain })`; ohne Verbindung still verworfen.
    pub fn publish(&self, topic: &str, payload: Vec<u8>, qos: u8, retain: bool) {
        let _ = self.try_publish(topic, payload, qos, retain);
    }

    /// Wie [`Self::publish`]; `true` nur, wenn der Client den Auftrag lokal angenommen hat.
    pub fn try_publish(&self, topic: &str, payload: Vec<u8>, qos: u8, retain: bool) -> bool {
        if !self.connected() {
            return false;
        }
        let Some(c) = self.inner.client.lock().ok().and_then(|g| g.as_ref().map(|c| c.client.clone())) else { return false };
        let bytes = dvhub_io::mqtt_tunnel::publish_size(topic, payload.len(), qos);
        if bytes > dvhub_io::mqtt_tunnel::MAX_PACKET {
            self.note_oversize("Outgoing", topic, bytes as u64);
            return false;
        }
        let q = match qos {
            0 => rumqttc::QoS::AtMostOnce,
            1 => rumqttc::QoS::AtLeastOnce,
            _ => rumqttc::QoS::ExactlyOnce,
        };
        c.try_publish(topic, q, retain, payload).is_ok()
    }

    pub fn connected(&self) -> bool {
        self.inner.connected.load(Ordering::SeqCst)
    }

    async fn end_client(&self) -> bool {
        let c = self.inner.client.lock().ok().and_then(|mut g| g.take());
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        self.inner.connected.store(false, Ordering::SeqCst);
        let Some(c) = c else { return false };
        let _ = c.generation;
        let _ = tokio::time::timeout(Duration::from_millis(200), c.client.disconnect()).await;
        c.task.abort();
        true
    }

    async fn close_embedded(&self) {
        let b = self.inner.broker.lock().ok().and_then(|mut g| g.take());
        if let Some(b) = b {
            b.shutdown().await;
        }
        self.st(|s| s.embedded_listening = false);
    }

    /// `close()`.
    pub async fn close(&self) {
        let t0 = self.now();
        self.st(|s| s.manual_stop = true);
        self.end_client().await;
        self.close_embedded().await;
        self.st(|s| s.state = if s.enabled { "stopped" } else { "disabled" });
        let ms = self.now() - t0;
        self.log_event("info", &format!("close() done in {ms}ms"), true);
    }

    /// `disconnect()`: trennen, Handler bleiben.
    pub async fn disconnect(&self) -> Value {
        self.st(|s| s.manual_stop = true);
        let had = self.end_client().await;
        let now = self.now();
        let state = self.st(|s| {
            s.state = if s.enabled { "stopped" } else { "disabled" };
            if had {
                s.disconnected_at = Some(now);
            }
            s.state
        });
        self.log_event("info", "Disconnected by operator", true);
        json!({"ok": true, "state": state})
    }

    /// `connect()`: mit der aktuellen Konfig (wieder) verbinden.
    pub async fn connect(&self) -> Value {
        let m = self.cfg();
        if !truthy(m.get("enabled")) {
            self.st(|s| {
                s.enabled = false;
                s.state = "disabled";
            });
            return json!({"ok": false, "reason": "disabled", "state": "disabled"});
        }
        if self.connected() {
            let state = self.st(|s| s.state);
            return json!({"ok": true, "state": state, "alreadyConnected": true});
        }
        self.end_client().await;
        self.log_event("info", "Connect requested by operator", true);
        let state = self.start().await;
        json!({"ok": true, "state": state})
    }

    /// `restart()`: Client und eingebetteten Broker zu, Konfig neu lesen, wieder hoch.
    pub async fn restart(&self) -> Value {
        self.log_event("info", "Restart requested (re-reading config)", true);
        self.end_client().await;
        self.close_embedded().await;
        let state = self.start().await;
        json!({"ok": true, "state": state})
    }

    /// `getStatus()`.
    pub fn status(&self) -> Value {
        let handlers = self.inner.handlers.lock().map(|h| h.len()).unwrap_or(0);
        let rp = self.inner.reconnect_ms.lock().map(|r| *r).unwrap_or(DEFAULT_RECONNECT_MS);
        let connected = self.connected();
        self.st(|s| {
            json!({
                "enabled": s.enabled,
                "state": s.state,
                "brokerUrl": s.broker_url,
                "embedded": s.embedded,
                "embeddedListening": s.embedded_listening,
                "embeddedPort": s.embedded_port,
                "clientId": s.client_id,
                "startedAt": s.started_at,
                "connectedAt": s.connected_at,
                "disconnectedAt": s.disconnected_at,
                "lastError": s.last_error,
                "lastErrorAt": s.last_error_at,
                "reconnects": s.reconnects,
                "connectAttempts": s.connect_attempts,
                "manualStop": s.manual_stop,
                "connected": connected,
                "handlers": handlers,
                "reconnectPeriodMs": rp,
            })
        })
    }

    /// `getLog(limit)`: neueste zuerst, 1 … 200 (Standard 100).
    pub fn log(&self, limit: Option<&Value>) -> Value {
        let l = js_number(limit);
        let l = if l == 0.0 || l.is_nan() { 100.0 } else { l };
        let n = l.clamp(1.0, LOG_RING_MAX as f64) as usize;
        let r = self.inner.log_ring.lock().map(|r| r.iter().rev().take(n).cloned().collect::<Vec<_>>()).unwrap_or_default();
        Value::Array(r)
    }

    /// Lauscht der eingebettete Broker? (Status und Tests)
    pub fn embedded_addr(&self) -> Option<std::net::SocketAddr> {
        self.inner.broker.lock().ok().and_then(|b| b.as_ref().map(MiniBroker::local_addr))
    }
}

fn hub_error_text(e: &rumqttc::ConnectionError, host: &str, port: u16) -> String {
    dvhub_io::mqtt::node_like_error(e, host, port)
}

fn is_plain_close(e: &rumqttc::ConnectionError) -> bool {
    dvhub_io::mqtt::is_plain_close(e)
}

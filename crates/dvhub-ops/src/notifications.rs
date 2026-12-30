//! Benachrichtigungen (Node `services/notifications/index.js` + `providers/{ntfy,pushover,telegram}.js` @84694cce).
//!
//! Anbieter ntfy, Pushover, Telegram; Auslöser (Negativpreis, SoC niedrig/hoch mit 5-%-Hysterese, Fahrplanwechsel,
//! Gerät offline), Drosselung je Ereignis, Ruhezeiten (kritisch geht durch), direkte Meldungen (`sendDirect`, ohne
//! Drosselung). Das Senden läuft über [`Poster`] (echt: `ctx.http`; Tests: Attrappe). [`NotificationService`] ist
//! zugleich der Port [`dvhub_core::ports::Notifier`] und ein [`dvhub_core::ports::PollCycleListener`].

use crate::web::{is_allowed_outbound_url, js_str, push_log, truthy};
use async_trait::async_trait;
use dvhub_core::Ctx;
use dvhub_core::ports::{Notification, Notifier, PollCycle, PollCycleListener};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Node `TIMEOUT_MS` der Anbieter.
pub const PROVIDER_TIMEOUT: Duration = Duration::from_millis(10_000);
pub const PUSHOVER_API: &str = "https://api.pushover.net";
pub const TELEGRAM_API: &str = "https://api.telegram.org";
/// Node `HYSTERESIS_BAND` (SoC-Prozentpunkte).
pub const HYSTERESIS_BAND: f64 = 5.0;
/// Bekannte Anbieter in Node-Reihenfolge (`PROVIDER_FACTORIES`).
pub const PROVIDERS: [&str; 3] = ["telegram", "pushover", "ntfy"];

/// Eine ausgehende POST-Anfrage.
#[derive(Debug, Clone, PartialEq)]
pub struct OutPost {
    /// `POST` (Anbieter) oder `GET` (Uptime-Kuma-Puls).
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// `true`: Ziel ist ein vom Nutzer betriebener Dienst (ntfy) – Heimnetz erlaubt (Node `outboundLookup`).
    pub user_service: bool,
}

/// Sendeweg. Antwort `(Status, Körper)` oder Fehlertext (Node `err.message`).
#[async_trait]
pub trait Poster: Send + Sync {
    async fn post(&self, p: OutPost) -> Result<(u16, String), String>;
}

/// Echter Weg über `ctx.http`: Internet geprüft; ntfy mit IP-Adresse im Heimnetz über den LAN-Weg (die Adresse ist
/// schon geprüft), mit Namen über den Internet-Weg (Prüfresolver lässt Heimnetz zu, die Box selbst nicht).
pub struct HttpPoster(pub dvhub_core::OutboundHttp);

#[async_trait]
impl Poster for HttpPoster {
    async fn post(&self, p: OutPost) -> Result<(u16, String), String> {
        let ip_literal = reqwest::Url::parse(&p.url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.starts_with('[') || h.parse::<std::net::Ipv4Addr>().is_ok()))
            .unwrap_or(false);
        let method = if p.method == "GET" { reqwest::Method::GET } else { reqwest::Method::POST };
        let rb = if p.user_service && ip_literal {
            if !is_allowed_outbound_url(&p.url) {
                return Err("topic_url_not_allowed".into());
            }
            self.0.lan(method, &p.url)
        } else {
            self.0.internet(method, &p.url)
        }
        .map_err(|e| e.to_string())?;
        let mut rb = rb.timeout(PROVIDER_TIMEOUT);
        if p.method != "GET" {
            rb = rb.body(p.body);
        }
        for (k, v) in &p.headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        let res = rb.send().await.map_err(|e| if e.is_timeout() { "timeout".to_string() } else { dvhub_core::outbound::error_text(&e) })?;
        let status = res.status().as_u16();
        let text = res.text().await.map_err(|e| dvhub_core::outbound::error_text(&e))?;
        Ok((status, text))
    }
}

/// Meldung an einen Anbieter (Node `{ level, title, body }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Msg {
    pub level: String,
    pub title: String,
    pub body: String,
}

/// Node `{ ok: true }` / `{ ok: false, error }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendResult {
    pub ok: bool,
    pub error: Option<String>,
}

impl SendResult {
    fn ok() -> Self {
        Self { ok: true, error: None }
    }
    fn err(e: impl Into<String>) -> Self {
        Self { ok: false, error: Some(e.into()) }
    }
    pub fn to_json(&self) -> Value {
        match &self.error {
            None if self.ok => json!({ "ok": true }),
            e => json!({ "ok": self.ok, "error": e }),
        }
    }
}

/// Ein Anbieter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provider {
    Ntfy { topic_url: String, token: Option<String> },
    Pushover { app_token: Value, user_key: Value, base: String },
    Telegram { bot_token: String, chat_id: Value, base: String },
}

/// Node `escapeMarkdown` (Telegram).
pub fn escape_markdown(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "_*[]()~`>#+-=|{}.!".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Node `hasNotificationProvider(name)`.
pub fn has_provider(name: &str) -> bool {
    PROVIDERS.contains(&name)
}

fn opt_str(v: Option<&Value>) -> Option<String> {
    truthy(v).then(|| js_str(v))
}

impl Provider {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Ntfy { .. } => "ntfy",
            Self::Pushover { .. } => "pushover",
            Self::Telegram { .. } => "telegram",
        }
    }

    /// Node `createNtfyProvider(cfg)`.
    pub fn ntfy(cfg: &Value) -> Result<Self, String> {
        let Some(Value::String(topic)) = cfg.get("topicUrl") else { return Err("ntfy provider requires topicUrl".into()) };
        if dvhub_config::js::trim(topic).is_empty() {
            return Err("ntfy provider requires topicUrl".into());
        }
        Ok(Self::Ntfy { topic_url: topic.clone(), token: opt_str(cfg.get("token")) })
    }

    /// Node `createPushoverProvider(cfg)`.
    pub fn pushover(cfg: &Value) -> Result<Self, String> {
        let (a, u) = (cfg.get("appToken"), cfg.get("userKey"));
        if !truthy(a) || !truthy(u) {
            return Err("Pushover provider requires appToken and userKey".into());
        }
        let base = opt_str(cfg.get("baseUrl")).unwrap_or_else(|| PUSHOVER_API.into());
        Ok(Self::Pushover { app_token: a.cloned().unwrap_or_default(), user_key: u.cloned().unwrap_or_default(), base })
    }

    /// Node `createTelegramProvider(cfg)`.
    pub fn telegram(cfg: &Value) -> Result<Self, String> {
        let (b, c) = (cfg.get("botToken"), cfg.get("chatId"));
        if !truthy(b) || !truthy(c) {
            return Err("Telegram provider requires botToken and chatId".into());
        }
        let base = opt_str(cfg.get("baseUrl")).unwrap_or_else(|| TELEGRAM_API.into());
        Ok(Self::Telegram { bot_token: js_str(b), chat_id: c.cloned().unwrap_or_default(), base })
    }

    /// Node `createProviderFromConfig(name, pCfg)`: unbekannt → `Ok(None)`; ntfy nie an interne Adressen.
    pub fn from_config(name: &str, cfg: &Value) -> Result<Option<Self>, String> {
        match name {
            "ntfy" => {
                let t = cfg.get("topicUrl").map(|v| js_str(Some(v))).unwrap_or_default();
                let t = if cfg.get("topicUrl").is_none_or(Value::is_null) { String::new() } else { t };
                if !dvhub_config::js::trim(&t).is_empty() && !is_allowed_outbound_url(&t) {
                    return Err("topic_url_not_allowed".into());
                }
                Self::ntfy(cfg).map(Some)
            }
            "pushover" => Self::pushover(cfg).map(Some),
            "telegram" => Self::telegram(cfg).map(Some),
            _ => Ok(None),
        }
    }

    /// Die Anfrage, die `notify(msg)` schickt.
    pub fn request(&self, m: &Msg) -> OutPost {
        match self {
            Self::Ntfy { topic_url, token } => {
                let crit = m.level == "critical";
                let mut headers = vec![
                    ("Title".to_string(), if m.title.is_empty() { "DVhub".to_string() } else { m.title.clone() }),
                    ("Priority".to_string(), if crit { "5" } else { "3" }.to_string()),
                    ("Tags".to_string(), if crit { "warning" } else { "information_source" }.to_string()),
                ];
                if let Some(t) = token {
                    headers.push(("Authorization".into(), format!("Bearer {t}")));
                }
                OutPost { method: "POST", url: topic_url.clone(), headers, body: m.body.clone().into_bytes(), user_service: true }
            }
            Self::Pushover { app_token, user_key, base } => {
                let body = json!({
                    "token": app_token, "user": user_key, "title": m.title, "message": m.body,
                    "priority": if m.level == "critical" { 1 } else { 0 }
                });
                OutPost {
                    method: "POST",
                    url: format!("{base}/1/messages.json"),
                    headers: vec![("Content-Type".into(), "application/json".into())],
                    body: body.to_string().into_bytes(),
                    user_service: false,
                }
            }
            Self::Telegram { bot_token, chat_id, base } => {
                let text = format!("*{}*\n{}", escape_markdown(&m.title), escape_markdown(&m.body));
                let body = json!({ "chat_id": chat_id, "text": text, "parse_mode": "Markdown" });
                OutPost {
                    method: "POST",
                    url: format!("{base}/bot{bot_token}/sendMessage"),
                    headers: vec![("Content-Type".into(), "application/json".into())],
                    body: body.to_string().into_bytes(),
                    user_service: false,
                }
            }
        }
    }

    /// Node `provider.notify(msg)` – wirft nie, Fehler im Ergebnis.
    pub async fn notify(&self, poster: &dyn Poster, m: &Msg) -> SendResult {
        let (status, body) = match poster.post(self.request(m)).await {
            Ok(r) => r,
            Err(e) => return SendResult::err(if e.is_empty() { "Unknown error".to_string() } else { e }),
        };
        match self {
            Self::Ntfy { .. } => {
                if (200..300).contains(&status) {
                    SendResult::ok()
                } else {
                    SendResult::err(format!("HTTP {status}"))
                }
            }
            Self::Pushover { .. } => {
                // Node `await res.json()`: kein JSON → Wurf (A-P16-4: Text weicht ab).
                let Ok(j) = serde_json::from_str::<Value>(&body) else { return SendResult::err("invalid json response") };
                if j.get("status") == Some(&json!(1)) {
                    return SendResult::ok();
                }
                let errs =
                    j.get("errors").and_then(Value::as_array).map(|a| a.iter().map(|x| js_str(Some(x))).collect::<Vec<_>>().join(", "));
                SendResult::err(errs.filter(|s| !s.is_empty()).unwrap_or_else(|| format!("HTTP {status}")))
            }
            Self::Telegram { .. } => {
                let Ok(j) = serde_json::from_str::<Value>(&body) else { return SendResult::err("invalid json response") };
                if truthy(j.get("ok")) {
                    return SendResult::ok();
                }
                SendResult::err(opt_str(j.get("description")).unwrap_or_else(|| format!("HTTP {status}")))
            }
        }
    }
}

/// Node `evaluateTrigger(trigger, state, prevState, ctx)`; `devices` = `ctx.deviceService.getDevices()`.
pub fn evaluate_trigger(trigger: &Value, state: &Value, prev: Option<&Value>, devices: &[Value], now_ms: i64) -> bool {
    let num = |v: Option<&Value>| dvhub_config::js::to_number(v);
    let threshold = trigger.get("threshold");
    match trigger.get("event").and_then(Value::as_str) {
        Some("negative_price") => {
            let th = if dvhub_config::js::nullish(threshold) { 0.0 } else { num(threshold) };
            state.pointer("/epex/data").and_then(Value::as_array).is_some_and(|a| a.iter().any(|s| num(s.get("ct_kwh")) < th))
        }
        Some(e @ ("soc_low" | "soc_high")) => {
            let soc = state.pointer("/victron/soc");
            if dvhub_config::js::nullish(soc) {
                return false;
            }
            if e == "soc_low" { num(soc) < num(threshold) } else { num(soc) > num(threshold) }
        }
        Some("schedule_change") => {
            let a = dvhub_config::js::stringify(state.pointer("/schedule/active"));
            let b = dvhub_config::js::stringify(prev.and_then(|p| p.pointer("/schedule/active")));
            a != b
        }
        Some("device_offline") => {
            let th = if truthy(threshold) { num(threshold) } else { 300.0 };
            devices.iter().any(|d| {
                let last = if truthy(d.get("lastSeen")) { num(d.get("lastSeen")) } else { 0.0 };
                !truthy(d.get("online")) && (now_ms as f64 - last) > th * 1000.0
            })
        }
        _ => false,
    }
}

/// Node `isThrottled(eventType, nowMs, minIntervalSec, lastFired)`.
pub fn is_throttled(event: &str, now_ms: i64, min_interval_sec: f64, last: &HashMap<String, i64>) -> bool {
    last.get(event).is_some_and(|l| ((now_ms - l) as f64) < min_interval_sec * 1000.0)
}

/// Node `isInQuietHours(nowHHMM, start, end)` (`HH:MM`; gleich = aus; über Mitternacht möglich).
pub fn is_in_quiet_hours(now: &str, start: &str, end: &str) -> bool {
    if start == end {
        return false;
    }
    let to_min = |s: &str| {
        let mut it = s.split(':').map(dvhub_config::js::string_to_number);
        let h = it.next().unwrap_or(f64::NAN);
        let m = it.next().unwrap_or(f64::NAN);
        h * 60.0 + m
    };
    let (n, s, e) = (to_min(now), to_min(start), to_min(end));
    if s < e { n >= s && n < e } else { n >= s || n < e }
}

/// Node `buildMessage(trigger, state)`.
pub fn build_message(trigger: &Value, state: &Value) -> Msg {
    let level = opt_str(trigger.get("level")).unwrap_or_else(|| "info".into());
    let event = js_str(trigger.get("event"));
    let th = trigger.get("threshold");
    let th_or0 = if dvhub_config::js::nullish(th) { "0".to_string() } else { js_str(th) };
    let th_s = js_str(th);
    let soc = js_str(state.pointer("/victron/soc"));
    let (title, body) = match event.as_str() {
        "negative_price" => {
            let t = if dvhub_config::js::nullish(th) { 0.0 } else { dvhub_config::js::to_number(th) };
            let n = state
                .pointer("/epex/data")
                .and_then(Value::as_array)
                .map_or(0, |a| a.iter().filter(|s| dvhub_config::js::to_number(s.get("ct_kwh")) < t).count());
            ("Negativpreis erkannt".to_string(), format!("{n} Slot(s) mit Preis unter {th_or0} ct/kWh"))
        }
        "soc_low" => ("SOC Niedrig".into(), format!("Batterie bei {soc}% (Schwelle: {th_s}%)")),
        "soc_high" => ("SOC Hoch".into(), format!("Batterie bei {soc}% (Schwelle: {th_s}%)")),
        "schedule_change" => (
            "Fahrplan geaendert".into(),
            format!("Neuer aktiver Fahrplan: {}", dvhub_config::js::stringify(state.pointer("/schedule/active"))),
        ),
        "device_offline" => ("Geraet offline".into(), "Ein oder mehrere Geraete sind offline.".into()),
        _ => (event, String::new()),
    };
    Msg { level, title, body }
}

#[derive(Default)]
struct Inner {
    providers: Vec<(String, Provider)>,
    last_fired: HashMap<String, i64>,
    active: HashSet<String>,
    prev_state: Option<Value>,
}

/// Der Hauptschalter hat keine Bedienung: Fehlt er, zählt der Schalter je Anbieter. Nur ein ausdrückliches `false` schaltet alles ab.
fn switched_on(notifications: &Value) -> bool {
    notifications.get("enabled") != Some(&Value::Bool(false))
}

/// Node `createNotificationService(ctx)`.
pub struct NotificationService {
    ctx: Ctx,
    poster: Arc<dyn Poster>,
    inner: Mutex<Inner>,
    /// Node `ctx.deviceService?.getDevices?.()` (`dvhub-devices`); ohne → keine Geräte.
    devices: Mutex<Option<Arc<dyn Fn() -> Vec<Value> + Send + Sync>>>,
    /// Für den Poll-Hook: die Auswertung läuft in eigener Aufgabe (Node wartet nicht darauf).
    me: std::sync::Weak<NotificationService>,
}

impl NotificationService {
    pub fn new(ctx: Ctx, poster: Arc<dyn Poster>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self { ctx, poster, inner: Mutex::new(Inner::default()), devices: Mutex::new(None), me: me.clone() })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Node `ctx.deviceService.getDevices()` zur Auswertung von `device_offline`; ohne Lieferant leer.
    pub fn device_list(&self) -> Vec<Value> {
        self.devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone().map(|f| f()).unwrap_or_default()
    }

    pub fn set_devices(&self, f: Arc<dyn Fn() -> Vec<Value> + Send + Sync>) {
        *self.devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(f);
    }

    /// Node `start()`: Anbieter aus `notifications.providers`.
    pub fn start(&self) {
        let cfg = self.ctx.config.effective();
        let Some(n) = cfg.get("notifications").filter(|n| switched_on(n)) else { return };
        let mut list = Vec::new();
        if let Some(Value::Object(ps)) = n.get("providers") {
            for (name, p) in dvhub_config::js::js_key_order(ps) {
                if !truthy(p.get("enabled")) || !has_provider(name) {
                    continue;
                }
                match Provider::from_config(name, p) {
                    Ok(Some(pr)) => list.push((name.clone(), pr)),
                    Ok(None) => {}
                    Err(e) => push_log(&self.ctx, "notification_provider_error", json!({ "provider": name, "error": e })),
                }
            }
        }
        let mut g = self.lock();
        // Was ohne Anbieter ausgelöst hat, hat niemand gesehen: Der erste Anbieter bekommt es noch.
        if g.providers.is_empty() && !list.is_empty() {
            g.active.clear();
            g.last_fired.clear();
        }
        g.providers = list;
    }

    /// Node `close()`.
    pub fn close(&self) {
        *self.lock() = Inner::default();
    }

    /// Test-Hilfe `_setProviders`.
    pub fn set_providers(&self, p: Vec<(String, Provider)>) {
        self.lock().providers = p;
    }

    /// Node `evaluate(state, nowMs)` – wirft nie.
    pub async fn evaluate(&self, state: &Value, now_ms: i64) {
        let cfg = self.ctx.config.effective();
        let Some(n) = cfg.get("notifications").filter(|n| switched_on(n)).cloned() else { return };
        let triggers = n.get("triggers").and_then(Value::as_array).cloned().unwrap_or_default();
        let th = n.get("throttle").cloned().unwrap_or(Value::Null);
        let min_interval = match th.get("minIntervalSec") {
            v if dvhub_config::js::nullish(v) => 300.0,
            v => dvhub_config::js::to_number(v),
        };
        let qs = opt_str(th.get("quietHoursStart")).unwrap_or_else(|| "22:00".into());
        let qe = opt_str(th.get("quietHoursEnd")).unwrap_or_else(|| "07:00".into());
        let zone = dvhub_core::time::LocalZone::from_name(cfg.pointer("/schedule/timezone").and_then(Value::as_str));
        let now_hhmm = dvhub_core::time::local_hms(now_ms, zone)[..5].to_string();
        let devices = self.device_list();
        let prev = self.lock().prev_state.clone();
        for trigger in &triggers {
            let event = js_str(trigger.get("event"));
            let level = opt_str(trigger.get("level")).unwrap_or_else(|| "info".into());
            let fired = evaluate_trigger(trigger, state, prev.as_ref(), &devices, now_ms);
            {
                let mut g = self.lock();
                if event == "soc_low" || event == "soc_high" {
                    if !fired {
                        let soc = state.pointer("/victron/soc");
                        if !dvhub_config::js::nullish(soc) && g.active.contains(&event) {
                            let s = dvhub_config::js::to_number(soc);
                            let t = dvhub_config::js::to_number(trigger.get("threshold"));
                            if (event == "soc_low" && s >= t + HYSTERESIS_BAND) || (event == "soc_high" && s <= t - HYSTERESIS_BAND) {
                                g.active.remove(&event);
                            }
                        }
                        continue;
                    }
                    if g.active.contains(&event) {
                        continue;
                    }
                    g.active.insert(event.clone());
                } else if !fired {
                    continue;
                }
                if is_throttled(&event, now_ms, min_interval, &g.last_fired) {
                    continue;
                }
            }
            if level != "critical" && is_in_quiet_hours(&now_hhmm, &qs, &qe) {
                continue;
            }
            let msg = build_message(trigger, state);
            let providers = self.lock().providers.clone();
            for ch in trigger.get("channels").and_then(Value::as_array).into_iter().flatten() {
                let ch = js_str(Some(ch));
                let Some((_, p)) = providers.iter().find(|(n, _)| *n == ch) else { continue };
                let r = p.notify(self.poster.as_ref(), &msg).await;
                push_log(&self.ctx, "notification_sent", json!({ "event": event, "channel": ch, "ok": r.ok, "error": r.error }));
            }
            // Node `ctx.monitoringAlertPush(status, msg)` – Port `alert_push` (Uptime-Kuma-Puls, Dienst `monitoring`).
            {
                let status = if msg.level == "critical" { "down" } else { "up" };
                let text: String = format!("{}: {}", if msg.title.is_empty() { "DVhub" } else { &msg.title }, msg.body);
                self.ctx.ports.alert_push.get().alert_push(status, &dvhub_config::js::utf16_prefix(&text, 200), None);
            }
            self.lock().last_fired.insert(event, now_ms);
        }
        self.lock().prev_state = Some(state.clone());
    }

    /// Node `sendDirect(msg)`: an alle Anbieter, ohne Drosselung/Ruhezeit; `{ sent }`.
    pub async fn send_direct(&self, event: &str, level: &str, title: &str, body: &str) -> usize {
        let cfg = self.ctx.config.effective();
        if !cfg.get("notifications").is_some_and(switched_on) {
            return 0;
        }
        let msg = Msg {
            level: if level.is_empty() { "info".into() } else { level.into() },
            title: if title.is_empty() { "DVhub".into() } else { title.into() },
            body: body.into(),
        };
        let providers = self.lock().providers.clone();
        let mut sent = 0;
        for (name, p) in &providers {
            let r = p.notify(self.poster.as_ref(), &msg).await;
            if r.ok {
                sent += 1;
            }
            push_log(
                &self.ctx,
                "notification_sent",
                json!({ "event": if event.is_empty() { "direct" } else { event }, "channel": name, "ok": r.ok, "error": r.error }),
            );
        }
        sent
    }
}

/// Port: `dvhub-ops` → alle. `Notification.trigger` = Node `event`, `severity` = `level`, `message` = `body`.
#[async_trait]
impl Notifier for NotificationService {
    async fn notify(&self, n: Notification) {
        let p = crate::notification_direct_relay::direct_message_payload(&json!({
            "event": n.trigger, "level": crate::notification_direct_relay::severity_level(n.severity),
            "title": n.title, "body": n.message
        }));
        self.send_direct(&p.event, &p.level, &p.title, &p.body).await;
    }
}

/// Node `server.js`: nach jedem Poll-Durchlauf `notificationService.evaluate(state, Date.now())`.
#[async_trait]
impl PollCycleListener for NotificationService {
    async fn after_poll(&self, cycle: &PollCycle) {
        // Node `server.js:2813`: `notificationService.evaluate(...)` starten, nicht abwarten. Ein Anbieter kann bis zu
        // 10 s je Kanal brauchen; der Poller wartet auf jeden Listener, bevor er veröffentlicht.
        let state = Value::Object(self.ctx.state.status_map());
        let wall_ms = cycle.wall_ms;
        if let Some(me) = self.me.upgrade() {
            tokio::spawn(async move { me.evaluate(&state, wall_ms).await });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruhezeit_und_drossel_wie_node() {
        // test/notification-throttle.test.js
        assert!(is_in_quiet_hours("23:00", "22:00", "07:00"));
        assert!(is_in_quiet_hours("06:59", "22:00", "07:00"));
        assert!(!is_in_quiet_hours("07:00", "22:00", "07:00"));
        assert!(is_in_quiet_hours("14:30", "14:00", "16:00"));
        assert!(!is_in_quiet_hours("16:00", "14:00", "16:00"));
        assert!(!is_in_quiet_hours("12:00", "08:00", "08:00"));
        let mut last = HashMap::new();
        assert!(!is_throttled("soc_low", 1_000_000, 300.0, &last));
        last.insert("soc_low".to_string(), 1_000_000);
        assert!(is_throttled("soc_low", 1_299_999, 300.0, &last));
        assert!(!is_throttled("soc_low", 1_300_000, 300.0, &last));
    }

    #[test]
    fn ausloeser_wie_node() {
        let st = json!({ "epex": { "data": [{ "ct_kwh": 3 }, { "ct_kwh": -1 }] }, "victron": { "soc": 15 }, "schedule": { "active": { "a": 1 } } });
        assert!(evaluate_trigger(&json!({ "event": "negative_price" }), &st, None, &[], 0));
        assert!(!evaluate_trigger(&json!({ "event": "negative_price", "threshold": -2 }), &st, None, &[], 0));
        assert!(evaluate_trigger(&json!({ "event": "soc_low", "threshold": 20 }), &st, None, &[], 0));
        assert!(!evaluate_trigger(&json!({ "event": "soc_high", "threshold": 20 }), &st, None, &[], 0));
        assert!(!evaluate_trigger(&json!({ "event": "soc_low", "threshold": 20 }), &json!({}), None, &[], 0));
        assert!(evaluate_trigger(&json!({ "event": "schedule_change" }), &st, None, &[], 0));
        assert!(!evaluate_trigger(&json!({ "event": "schedule_change" }), &st, Some(&st), &[], 0));
        let devs = [json!({ "online": false, "lastSeen": 0 })];
        assert!(evaluate_trigger(&json!({ "event": "device_offline" }), &st, None, &devs, 301_000));
        assert!(!evaluate_trigger(&json!({ "event": "device_offline" }), &st, None, &devs, 300_000));
        assert!(!evaluate_trigger(&json!({ "event": "nix" }), &st, None, &devs, 0));
        let m = build_message(&json!({ "event": "negative_price" }), &st);
        assert_eq!(
            (m.level.as_str(), m.title.as_str(), m.body.as_str()),
            ("info", "Negativpreis erkannt", "1 Slot(s) mit Preis unter 0 ct/kWh")
        );
        let m = build_message(&json!({ "event": "soc_low", "threshold": 20, "level": "critical" }), &st);
        assert_eq!(m.body, "Batterie bei 15% (Schwelle: 20%)");
    }

    #[test]
    fn anbieter_wie_node() {
        assert_eq!(Provider::from_config("ntfy", &json!({ "topicUrl": "http://127.0.0.1/x" })), Err("topic_url_not_allowed".into()));
        assert_eq!(Provider::from_config("ntfy", &json!({ "topicUrl": " " })), Err("ntfy provider requires topicUrl".into()));
        assert_eq!(Provider::from_config("constructor", &json!({})), Ok(None));
        assert!(Provider::from_config("pushover", &json!({ "appToken": "a" })).is_err());
        let t = Provider::from_config("telegram", &json!({ "botToken": "b", "chatId": 5 })).expect("ok").expect("da");
        let r = t.request(&Msg { level: "info".into(), title: "A.b".into(), body: "x-y".into() });
        assert_eq!(r.url, "https://api.telegram.org/botb/sendMessage");
        assert_eq!(String::from_utf8(r.body).expect("utf8"), r#"{"chat_id":5,"text":"*A\\.b*\nx\\-y","parse_mode":"Markdown"}"#);
        let n = Provider::from_config("ntfy", &json!({ "topicUrl": "https://ntfy.sh/t", "token": "tk" })).expect("ok").expect("da");
        let r = n.request(&Msg { level: "critical".into(), title: String::new(), body: "b".into() });
        assert_eq!(r.headers[0], ("Title".into(), "DVhub".into()));
        assert_eq!(r.headers[1].1, "5");
        assert_eq!(r.headers[3], ("Authorization".into(), "Bearer tk".into()));
    }

    #[derive(Default)]
    struct Rec(Mutex<Vec<OutPost>>);
    #[async_trait]
    impl Poster for Rec {
        async fn post(&self, p: OutPost) -> Result<(u16, String), String> {
            self.0.lock().expect("l").push(p);
            Ok((200, String::new()))
        }
    }

    struct Haengt;
    #[async_trait]
    impl Poster for Haengt {
        async fn post(&self, _p: OutPost) -> Result<(u16, String), String> {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            Ok((200, String::new()))
        }
    }

    /// Node startet `evaluate(...)` nach dem Poll und wartet nicht (`server.js:2813`): ein hängender Anbieter darf den
    /// Poll-Durchlauf nicht anhalten (der Poller wartet auf jeden Listener, bevor er veröffentlicht).
    #[tokio::test]
    async fn haengender_anbieter_haelt_den_poll_nicht_auf() {
        use dvhub_core::ports::PollCycleListener;
        let cfg = json!({ "notifications": { "enabled": true,
            "providers": { "ntfy": { "enabled": true, "topicUrl": "https://ntfy.sh/t" } },
            "triggers": [ { "event": "soc_low", "threshold": 20, "channels": ["ntfy"] } ],
            "throttle": { "minIntervalSec": 60 } } });
        let mut c = dvhub_core::empty_config("/x/config.json");
        c.effective_config = cfg;
        let t0 = 1_796_731_200_000_i64;
        let ctx = Ctx::for_tests(c, Arc::new(dvhub_core::FakeClock::new(t0)), dvhub_core::Paths::for_tests("/x"));
        let svc = NotificationService::new(ctx.clone(), Arc::new(Haengt));
        svc.start();
        let cycle =
            PollCycle { wall_ms: t0, mono: std::time::Instant::now(), meter: json!({}), victron: json!({ "soc": 10 }), dv_regs: [0; 5] };
        ctx.state.writer(dvhub_core::Slice::Victron).expect("w").set(json!({ "soc": 10 }));
        let r = tokio::time::timeout(std::time::Duration::from_secs(2), svc.after_poll(&cycle)).await;
        assert!(r.is_ok(), "after_poll wartet auf den hängenden Anbieter");
    }

    /// Die Oberfläche speichert nur den Schalter je Anbieter. Ein eingeschalteter Anbieter reicht, damit Meldungen hinausgehen.
    #[tokio::test]
    async fn eingeschalteter_anbieter_reicht_fuer_meldungen() {
        let ntfy = |on: bool| json!({ "ntfy": { "enabled": on, "topicUrl": "https://ntfy.sh/t" } });
        for (cfg, soll) in [
            (json!({ "notifications": { "providers": ntfy(true) } }), 1),
            (json!({ "notifications": { "providers": ntfy(false) } }), 0),
            (json!({ "notifications": { "enabled": false, "providers": ntfy(true) } }), 0),
            (json!({}), 0),
        ] {
            let mut c = dvhub_core::empty_config("/x/config.json");
            c.effective_config = cfg.clone();
            let ctx = Ctx::for_tests(c, Arc::new(dvhub_core::FakeClock::new(1_796_731_200_000)), dvhub_core::Paths::for_tests("/x"));
            let rec = Arc::new(Rec::default());
            let svc = NotificationService::new(ctx, rec.clone());
            svc.start();
            assert_eq!(svc.send_direct("support_tunnel", "info", "Fern-Support", "offen").await, soll, "{cfg}");
            assert_eq!(rec.0.lock().expect("l").len(), soll, "{cfg}");
        }
    }

    #[tokio::test]
    async fn alarm_ohne_anbieter_kommt_nach_dem_einschalten() {
        let mut c = dvhub_core::empty_config("/x/config.json");
        c.effective_config = json!({ "notifications": {
            "providers": { "ntfy": { "enabled": true, "topicUrl": "https://ntfy.sh/t" } },
            "triggers": [ { "event": "soc_low", "threshold": 20, "channels": ["ntfy"], "level": "critical" } ] } });
        let t0 = 1_796_731_200_000_i64;
        let ctx = Ctx::for_tests(c, Arc::new(dvhub_core::FakeClock::new(t0)), dvhub_core::Paths::for_tests("/x"));
        let rec = Arc::new(Rec::default());
        let svc = NotificationService::new(ctx, rec.clone());
        let low = json!({ "victron": { "soc": 10 } });
        svc.evaluate(&low, t0).await;
        assert_eq!(rec.0.lock().expect("l").len(), 0, "noch kein Anbieter");
        svc.start();
        svc.evaluate(&low, t0 + 1000).await;
        assert_eq!(rec.0.lock().expect("l").len(), 1, "erster Anbieter: der Alarm kommt");
        svc.start();
        svc.evaluate(&low, t0 + 2000).await;
        assert_eq!(rec.0.lock().expect("l").len(), 1, "erneutes Speichern wiederholt ihn nicht");
    }

    #[tokio::test]
    async fn dienst_hysterese_drossel_ruhezeit_direkt() {
        // test/notification-triggers.test.js: SoC-Hysterese, Drossel je Ereignis, kritisch durch die Ruhezeit.
        let cfg = json!({ "notifications": { "enabled": true,
            "providers": { "ntfy": { "enabled": true, "topicUrl": "https://ntfy.sh/t" }, "telegram": { "enabled": true } },
            "triggers": [ { "event": "soc_low", "threshold": 20, "channels": ["ntfy"] },
                          { "event": "negative_price", "channels": ["ntfy"], "level": "critical" } ],
            "throttle": { "minIntervalSec": 60, "quietHoursStart": "22:00", "quietHoursEnd": "07:00" } } });
        let mut c = dvhub_core::empty_config("/x/config.json");
        c.effective_config = cfg;
        // 2026-12-08 12:00 UTC = 13:00 MEZ (außerhalb der Ruhezeit).
        let t0 = 1_796_731_200_000_i64;
        let ctx = Ctx::for_tests(c, Arc::new(dvhub_core::FakeClock::new(t0)), dvhub_core::Paths::for_tests("/x"));
        let rec = Arc::new(Rec::default());
        let svc = NotificationService::new(ctx.clone(), rec.clone());
        svc.start();
        // Telegram ohne Zugangsdaten → Fehler im Protokoll, ntfy aktiv.
        assert!(ctx.events.recent(10).iter().any(|e| e.event == "notification_provider_error"));
        let n = || rec.0.lock().expect("l").len();
        let low = json!({ "victron": { "soc": 10 } });
        svc.evaluate(&low, t0).await;
        assert_eq!(n(), 1);
        // noch aktiv (Hysterese) → nichts, auch nach der Drossel-Zeit.
        svc.evaluate(&low, t0 + 120_000).await;
        assert_eq!(n(), 1);
        // 24 % < 20 + 5 → bleibt aktiv; 25 % löst die Hysterese, danach wieder unter 20 → neue Meldung.
        svc.evaluate(&json!({ "victron": { "soc": 24 } }), t0 + 130_000).await;
        svc.evaluate(&low, t0 + 140_000).await;
        assert_eq!(n(), 1);
        svc.evaluate(&json!({ "victron": { "soc": 25 } }), t0 + 150_000).await;
        svc.evaluate(&low, t0 + 260_000).await;
        assert_eq!(n(), 2);
        // Ruhezeit (23:30 MEZ): Info still, kritisch geht durch.
        let night = t0 + 10 * 3_600_000 + 1_800_000;
        let neg = json!({ "epex": { "data": [{ "ct_kwh": -1 }] }, "victron": { "soc": 50 } });
        svc.evaluate(&neg, night).await;
        assert_eq!(n(), 3);
        assert_eq!(rec.0.lock().expect("l")[2].headers[1].1, "5");
        // Direkt: an alle Anbieter, ohne Drossel.
        assert_eq!(svc.send_direct("support_tunnel", "info", "Fern-Support", "offen").await, 1);
        Notifier::notify(
            svc.as_ref(),
            Notification {
                trigger: "x".into(),
                title: String::new(),
                message: "m".into(),
                severity: dvhub_core::Severity::Warn,
                detail: Value::Null,
            },
        )
        .await;
        assert_eq!(n(), 5);
        assert_eq!(rec.0.lock().expect("l")[4].headers[0].1, "DVhub");
    }
}

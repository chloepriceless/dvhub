//! Uptime Kuma (Node `server.js` `startMonitoringHeartbeat`/`ctx.monitoringAlertPush`, `routes-api.js`
//! `isAllowedHeartbeatUrl`/`kumaPushOnce` + `/api/integrations/uptime-kuma*`, `services/setpoint-follow-watchdog.js`
//! `setpointFollowHeartbeat` @84694cce).
//!
//! Ein signierter Puls (HMAC-SHA256 über `msg|ts|host|version`) an `monitoring.pushUrl` (nur https, nur extern):
//! nach 5 s „DVhub started“, dann alle `pushIntervalSec` „DVhub OK | SOC x%“ – solange ein Wächter-Alarm anliegt
//! „down“ mit Alarmtext. Benachrichtigungen schicken zusätzlich je einen Alarm-Puls ([`AlertPush`]).

use crate::notifications::{OutPost, Poster};
use crate::web::{
    actor_context, clip, config_writer, ensure_obj, js_str, json_res, parse_body, provider_rate_limit, push_log, push_log_by, raw_config,
    truthy,
};
use dvhub_core::Ctx;
use dvhub_core::config_redaction::{redact_access_url, restore_access_url, url_host_only};
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use dvhub_core::ports::AlertPush;
use hmac::{Hmac, Mac};
use http::Method;
use serde_json::{Value, json};
use sha2::Sha256;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Node `isAllowedHeartbeatUrl(raw)`: nur https und kein internes Ziel (`isInternalHost`).
pub fn is_allowed_heartbeat_url(raw: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(raw) else { return false };
    u.scheme() == "https" && matches!(crate::web::classify_url_host(&u), crate::web::HostKind::Public | crate::web::HostKind::Name)
}

/// `encodeURIComponent`.
pub fn encode_uri_component(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Signatur-Kopf (`sha256=<hex>` bzw. `unsigned`).
pub fn signature(signing_key: &str, msg: &str, ts: i64, host: &str, version: &str) -> String {
    if signing_key.is_empty() {
        return "unsigned".into();
    }
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(signing_key.as_bytes()).expect("HMAC nimmt jede Schlüssellänge");
    m.update(format!("{msg}|{ts}|{host}|{version}").as_bytes());
    format!("sha256={}", hex::encode(m.finalize().into_bytes()))
}

/// Die Puls-Anfrage (Node `pushUrl + sep + 'status=' + s + '&msg=' + encodeURIComponent(msg) + '&ping='`).
pub fn push_request(push_url: &str, msg: &str, status: &str, signing_key: &str, ts: i64, host: &str, version: &str) -> OutPost {
    let sep = if push_url.contains('?') { '&' } else { '?' };
    let st = if status == "down" { "down" } else { "up" };
    OutPost {
        method: "GET",
        url: format!("{push_url}{sep}status={st}&msg={}&ping=", encode_uri_component(msg)),
        headers: vec![
            ("x-dvhub-signature".into(), signature(signing_key, msg, ts, host, version)),
            ("x-dvhub-ts".into(), ts.to_string()),
            ("x-dvhub-host".into(), host.into()),
            ("x-dvhub-version".into(), version.into()),
        ],
        body: Vec::new(),
        user_service: false,
    }
}

/// Node `kumaPushOnce(...)` – `{ ok }` oder `{ ok: false, error }`, wirft nie.
#[allow(clippy::too_many_arguments)]
pub async fn kuma_push_once(
    poster: &dyn Poster,
    push_url: &str,
    msg: &str,
    signing_key: &str,
    host: &str,
    version: &str,
    status: &str,
    ts: i64,
) -> Value {
    if !is_allowed_heartbeat_url(push_url) {
        return json!({ "ok": false, "error": "invalid_url" });
    }
    match poster.post(push_request(push_url, msg, status, signing_key, ts, host, version)).await {
        Ok((s, _)) if (200..300).contains(&s) => json!({ "ok": true }),
        Ok((s, _)) => json!({ "ok": false, "error": format!("kuma_http_{s}") }),
        Err(e) => json!({ "ok": false, "error": if e.is_empty() { "fetch_failed".to_string() } else { e } }),
    }
}

/// Node `setpointFollowHeartbeat(state, okMsg, { except })` → `(status, msg)`.
pub fn setpoint_follow_heartbeat(state: &Value, ok_msg: &str, except: Option<&str>) -> (String, String) {
    let v = state.get("victron").cloned().unwrap_or(json!({}));
    let since = |x: &Value| if truthy(x.get("since")) { js_str(x.get("since")) } else { "?".into() };
    let mut alarms = Vec::new();
    if let Some(sf) = v.get("setpointFollow").filter(|x| truthy(x.get("active")))
        && except != Some("setpointFollow")
    {
        alarms.push(format!("Speicher entlädt nicht (seit {})", since(sf)));
    }
    if let Some(fr) = v.get("freeze").filter(|x| truthy(x.get("active")))
        && except != Some("freeze")
    {
        {
            let why = fr
                .get("reasons")
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
                .map(|a| format!(" ({})", a.iter().map(|r| js_str(Some(r))).collect::<Vec<_>>().join("+")))
                .unwrap_or_default();
            alarms.push(format!("Live-Daten eingefroren{why} (seit {})", since(fr)));
        }
    }
    if let Some(sm) = v.get("sourceMismatch").filter(|x| truthy(x.get("active")))
        && except != Some("sourceMismatch")
    {
        alarms.push(format!("Anlagendaten widersprüchlich, MQTT vs. Modbus (seit {})", since(sm)));
    }
    if alarms.is_empty() {
        return ("up".into(), ok_msg.into());
    }
    let soc = if dvhub_config::js::nullish(v.get("soc")) { "?".into() } else { js_str(v.get("soc")) };
    ("down".into(), format!("DVhub: {} | SOC {soc}%", alarms.join(" · ")))
}

/// Node `os.hostname()`.
pub fn host_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "dvhub".into())
}

/// Puls-Dienst: hält die aktuelle Sende-Einstellung (Node `monitoringHeartbeatSend`).
pub struct Heartbeat {
    ctx: Ctx,
    poster: Arc<dyn Poster>,
    version: String,
    host: String,
    /// `(pushUrl, signingKey)` der laufenden Einstellung; `None` = aus/gesperrt.
    send: Mutex<Option<(String, String)>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Heartbeat {
    pub fn new(ctx: Ctx, poster: Arc<dyn Poster>, version: String) -> Arc<Self> {
        Arc::new(Self { ctx, poster, version, host: host_name(), send: Mutex::new(None), task: Mutex::new(None) })
    }

    fn state(&self) -> Value {
        Value::Object(self.ctx.state.status_map())
    }

    /// Ein Puls (Fehler nur ins Protokoll, Node `heartbeat_send_error`).
    pub async fn send(&self, msg: &str, status: &str) {
        let Some((url, key)) = self.send.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() else { return };
        let ts = self.ctx.clock.now_ms();
        match self.poster.post(push_request(&url, msg, status, &key, ts, &self.host, &self.version)).await {
            Ok(_) => {}
            Err(e) => push_log(&self.ctx, "heartbeat_send_error", json!({ "error": e })),
        }
    }

    /// Node `startMonitoringHeartbeat()` – neu aufsetzen nach Start und jedem Konfig-Wechsel.
    pub fn restart(self: &Arc<Self>) {
        if let Some(t) = self.task.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            t.abort();
        }
        *self.send.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let cfg = self.ctx.config.effective();
        let push_url = if truthy(cfg.pointer("/monitoring/pushUrl")) { js_str(cfg.pointer("/monitoring/pushUrl")) } else { String::new() };
        let iv = dvhub_config::js::to_number(cfg.pointer("/monitoring/pushIntervalSec"));
        let interval_ms = if iv.is_nan() || iv == 0.0 { 240_000.0 } else { iv * 1000.0 };
        if push_url.is_empty() {
            return;
        }
        if !is_allowed_heartbeat_url(&push_url) {
            push_log(&self.ctx, "monitoring_heartbeat_blocked", json!({ "reason": "host_not_allowed", "url": url_host_only(&push_url) }));
            return;
        }
        let key = if truthy(cfg.pointer("/monitoring/signingKey")) { js_str(cfg.pointer("/monitoring/signingKey")) } else { String::new() };
        *self.send.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((push_url, key));
        let me = Arc::clone(self);
        let every = Duration::from_millis(interval_ms.max(1.0) as u64);
        let h = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let (s, m) = setpoint_follow_heartbeat(&me.state(), "DVhub started", None);
            me.send(&m, &s).await;
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + every.saturating_sub(Duration::from_secs(5)), every);
            loop {
                tick.tick().await;
                let st = me.state();
                let soc = st.pointer("/victron/soc").filter(|v| !v.is_null()).map_or_else(|| "?".to_string(), |v| js_str(Some(v)));
                let (s, m) = setpoint_follow_heartbeat(&st, &format!("DVhub OK | SOC {soc}%"), None);
                me.send(&m, &s).await;
            }
        });
        *self.task.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(h);
    }

    pub fn stop(&self) {
        if let Some(t) = self.task.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            t.abort();
        }
    }
}

/// Node `ctx.monitoringAlertPush(status, msg, { clears })` – „up“ nur ohne anderen laufenden Alarm.
/// `opts.clears` = der Wächter, der gerade aufhebt (zählt bei „up“ nicht als laufender Alarm).
impl AlertPush for Heartbeat {
    fn alert_push(&self, status: &str, msg: &str, opts: Option<Value>) {
        let clears = opts.as_ref().and_then(|o| o.get("clears")).filter(|c| !c.is_null()).map(|c| js_str(Some(c)));
        let (s, m) = if status == "up" {
            setpoint_follow_heartbeat(&self.state(), msg, clears.as_deref())
        } else {
            (status.to_string(), msg.to_string())
        };
        let Some((url, key)) = self.send.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() else { return };
        let (poster, ctx, host, version) = (self.poster.clone(), self.ctx.clone(), self.host.clone(), self.version.clone());
        tokio::spawn(async move {
            let ts = ctx.clock.now_ms();
            if let Err(e) = poster.post(push_request(&url, &m, &s, &key, ts, &host, &version)).await {
                push_log(&ctx, "heartbeat_send_error", json!({ "error": e }));
            }
        });
    }
}

/// Dienst `monitoring`: Uptime-Kuma-Puls (Node `startMonitoringHeartbeat()` beim Start und nach jedem Speichern,
/// `server.js:657`/`:3525`), setzt den Port `alert_push` (Node `ctx.monitoringAlertPush`).
#[derive(Default)]
pub struct HeartbeatDienst(Mutex<Option<Arc<Heartbeat>>>);

/// Nach jedem Konfig-Speichern neu aufsetzen.
struct HeartbeatRestart(Arc<Heartbeat>);
impl dvhub_core::ports::ConfigSaved for HeartbeatRestart {
    fn after_save(&self, _changed: &[String], _effective: &Value) {
        self.0.restart();
    }
}

#[async_trait::async_trait]
impl dvhub_core::Service for HeartbeatDienst {
    fn name(&self) -> &'static str {
        "monitoring"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let hb =
            Heartbeat::new(ctx.clone(), Arc::new(crate::notifications::HttpPoster(ctx.http.clone())), crate::app_version::version(&ctx));
        hb.restart();
        ctx.ports.alert_push.install(hb.clone());
        ctx.ports.config_saved.add("monitoring", Arc::new(HeartbeatRestart(hb.clone())));
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hb);
        Ok(())
    }
    async fn stop(&self) {
        if let Some(hb) = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            hb.stop();
        }
    }
}

// ---------------------------------------------------------------- Routen

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, h| RouteDef::new(crate::PACKAGE, m, PathMatch::Exact(p), AuthClass::LanOrToken, h);
    vec![
        r(Method::GET, "/api/integrations/uptime-kuma", handler(|q: Request, c: Ctx| async move { get_kuma(&c, show_access_url(&q, &c)) })),
        r(Method::POST, "/api/integrations/uptime-kuma", handler(save_kuma)),
        r(Method::POST, "/api/integrations/uptime-kuma/test", handler(test_kuma)),
    ]
}

/// Zugangs-Adressen (Uptime Kuma, ntfy) im Klartext nur für Aufrufe mit API-Token.
pub(crate) fn show_access_url(req: &Request, ctx: &Ctx) -> bool {
    dvhub_core::http::has_valid_bearer(req.headers(), &ctx.config.effective())
}

pub(crate) fn access_url_view(v: Option<&Value>, klar: bool) -> Value {
    match v {
        Some(Value::String(s)) if !klar => redact_access_url(s).into(),
        v if truthy(v) => v.cloned().unwrap_or(Value::Null),
        _ => json!(""),
    }
}

/// Eingabe eines Formulars: Der unveränderte Platzhalter ist die gespeicherte Adresse, ein fremder Platzhalter keine.
pub(crate) fn typed_access_url(typed: String, stored: Option<&Value>) -> Option<String> {
    restore_access_url(&typed, stored.and_then(Value::as_str).unwrap_or(""))
}

fn get_kuma(ctx: &Ctx, klar: bool) -> Response {
    let raw = ctx.config.current().raw_config.clone();
    let mon = raw.get("monitoring").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    json_res(
        200,
        &json!({
            "ok": true,
            "enabled": truthy(mon.get("enabled")),
            "pushUrl": access_url_view(mon.get("pushUrl"), klar),
            "pushIntervalSec": if mon.get("pushIntervalSec").is_some_and(Value::is_number) { mon["pushIntervalSec"].clone() } else { json!(240) }
        }),
    )
}

async fn save_kuma(req: Request, ctx: Ctx) -> Response {
    let Ok((parts, body)) = parse_body(req).await else { return json_res(400, &json!({ "ok": false, "error": "invalid json" })) };
    if !body.is_object() && !body.is_array() {
        return json_res(400, &json!({ "ok": false, "error": "object required" }));
    }
    let push_url = match typed_access_url(clip(body.get("pushUrl"), 512), ctx.config.current().raw_config.pointer("/monitoring/pushUrl")) {
        Some(u) => u,
        None => return json_res(400, &json!({ "ok": false, "error": "invalid_url" })),
    };
    let enabled = truthy(body.get("enabled"));
    if enabled && !push_url.is_empty() && !is_allowed_heartbeat_url(&push_url) {
        return json_res(400, &json!({ "ok": false, "error": "invalid_url" }));
    }
    let interval = crate::notification_routes::clamp_interval(body.get("pushIntervalSec"));
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config
        .clone()
        .with_edit_lock(async {
            let mut next = raw_config(&ctx);
            let mon = ensure_obj(next.as_object_mut().expect("Objekt"), "monitoring");
            mon.insert("enabled".into(), enabled.into());
            mon.insert("pushUrl".into(), push_url.clone().into());
            mon.insert("pushIntervalSec".into(), interval.clone());
            if let Err(e) = config_writer().save_and_apply(&ctx, next).await {
                push_log(&ctx, "uptime_kuma_save_error", json!({ "error": e }));
                return json_res(500, &json!({ "ok": false, "error": "save failed" }));
            }
            push_log_by(
                &ctx,
                "uptime_kuma_saved",
                json!({ "enabled": enabled, "pushUrlSet": !push_url.is_empty(), "interval": interval }),
                &actor_context(&parts),
            );
            json_res(200, &json!({ "ok": true }))
        })
        .await
}

async fn test_kuma(req: Request, ctx: Ctx) -> Response {
    let Ok((parts, body)) = parse_body(req).await else { return json_res(400, &json!({ "ok": false, "error": "invalid json" })) };
    let raw = ctx.config.current().raw_config.clone();
    let typed = if truthy(body.get("pushUrl")) { dvhub_config::js::trim(&js_str(body.get("pushUrl"))).to_string() } else { String::new() };
    let stored = if truthy(raw.pointer("/monitoring/pushUrl")) { js_str(raw.pointer("/monitoring/pushUrl")) } else { String::new() };
    let push_url = if typed.is_empty() {
        stored
    } else {
        match restore_access_url(&typed, &stored) {
            Some(u) => u,
            None => return json_res(400, &json!({ "ok": false, "error": "invalid_url" })),
        }
    };
    if push_url.is_empty() {
        return json_res(400, &json!({ "ok": false, "error": "kuma_no_push_url" }));
    }
    let now = ctx.clock.now_ms();
    if let Err(retry) = provider_rate_limit().check("uptime-kuma", &push_url, now) {
        return json_res(429, &json!({ "ok": false, "error": "rate_limited", "retry_after_s": retry }));
    }
    let key = if truthy(raw.pointer("/monitoring/signingKey")) { js_str(raw.pointer("/monitoring/signingKey")) } else { String::new() };
    let host = [raw.get("hostname"), raw.pointer("/identity/hostname")]
        .into_iter()
        .find(|v| truthy(*v))
        .map_or_else(|| "dvhub".to_string(), |v| js_str(v));
    let version = crate::app_version::version(&ctx);
    let iso = dvhub_types::tz::iso_string(now as f64).unwrap_or_default();
    let poster = crate::notification_routes::poster(&ctx);
    let r = kuma_push_once(poster.as_ref(), &push_url, &format!("DVhub Test — {iso}"), &key, &host, &version, "up", now).await;
    push_log_by(&ctx, "kuma_test_push", json!({ "ok": r["ok"], "error": r.get("error") }), &actor_context(&parts));
    let st = if r["ok"] == json!(true) {
        200
    } else if r["error"] == json!("invalid_url") {
        400
    } else {
        502
    };
    json_res(st, &r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puls_wie_node() {
        assert!(is_allowed_heartbeat_url("https://kuma.example/api/push/x"));
        assert!(!is_allowed_heartbeat_url("http://kuma.example/api/push/x"));
        assert!(!is_allowed_heartbeat_url("https://192.168.1.4/api/push/x"));
        assert!(!is_allowed_heartbeat_url("https://localhost/x"));
        assert_eq!(encode_uri_component("DVhub OK | SOC 5%"), "DVhub%20OK%20%7C%20SOC%205%25");
        assert_eq!(encode_uri_component("ä!*'()~"), "%C3%A4!*'()~");
        let r = push_request("https://k.example/p?x=1", "a b", "down", "", 5, "h", "1.0.13");
        assert_eq!(r.url, "https://k.example/p?x=1&status=down&msg=a%20b&ping=");
        assert_eq!(r.headers[0].1, "unsigned");
        // HMAC-SHA256("k", "m|1|h|v") – Wert aus Node `crypto.createHmac`.
        assert_eq!(signature("k", "m", 1, "h", "v"), "sha256=2c17505e8ac56ed4739f81734c7eeebefb00d63b5fe80f1417aceab78f69f4d7");
    }

    #[test]
    fn alarm_puls_wie_node() {
        let st = json!({ "victron": { "soc": 40, "freeze": { "active": true, "since": "10:00", "reasons": ["soc", "power"] },
                                       "setpointFollow": { "active": true } } });
        assert_eq!(
            setpoint_follow_heartbeat(&st, "ok", None),
            ("down".into(), "DVhub: Speicher entlädt nicht (seit ?) · Live-Daten eingefroren (soc+power) (seit 10:00) | SOC 40%".into())
        );
        assert_eq!(setpoint_follow_heartbeat(&json!({}), "ok", None), ("up".into(), "ok".into()));
        let only = json!({ "victron": { "setpointFollow": { "active": true } } });
        assert_eq!(setpoint_follow_heartbeat(&only, "ok", Some("setpointFollow")), ("up".into(), "ok".into()));
    }
}

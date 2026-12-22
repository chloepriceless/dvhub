//! Routen der Benachrichtigungs-Anbieter (Node `routes/notification-routes.js` und `/api/integrations/
//! notification-providers` aus `routes-api.js` @84694cce).
//!
//! GET liefert Geheimnisse nur als `***`; POST verschmilzt serverseitig in eine Kopie der rohen Konfig (`***` =
//! gespeicherten Wert behalten, bei ntfy nur für denselben Server) und speichert über [`crate::web::config_writer`];
//! `…/test` schickt eine Test-Nachricht (5 je Minute je Anbieter + Token).

use crate::monitoring::{access_url_view, show_access_url, typed_access_url};
use crate::notifications::{HttpPoster, Msg, Poster, Provider};
use crate::web::{
    actor_context, clip, config_writer, ensure_obj, is_allowed_outbound_url, js_str, json_res, parse_body, provider_rate_limit, push_log,
    push_log_by, raw_config, same_origin, truthy,
};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::Method;
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock, RwLock};

/// Sendeweg der Test-Knöpfe (Tests setzen eine Attrappe).
fn poster_slot() -> &'static RwLock<Option<Arc<dyn Poster>>> {
    static P: OnceLock<RwLock<Option<Arc<dyn Poster>>>> = OnceLock::new();
    P.get_or_init(|| RwLock::new(None))
}

pub fn set_test_poster(p: Option<Arc<dyn Poster>>) {
    *poster_slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = p;
}

pub fn poster(ctx: &Ctx) -> Arc<dyn Poster> {
    poster_slot()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| Arc::new(HttpPoster(ctx.http.clone())))
}

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, h| RouteDef::new(crate::PACKAGE, m, PathMatch::Exact(p), AuthClass::LanOrToken, h);
    vec![
        r(
            Method::GET,
            "/api/notifications/providers/ntfy",
            handler(|q: Request, c: Ctx| async move { get_provider(&c, "ntfy", show_access_url(&q, &c)) }),
        ),
        r(Method::POST, "/api/notifications/providers/ntfy", handler(|q: Request, c: Ctx| save_provider(q, c, "ntfy"))),
        r(Method::POST, "/api/notifications/providers/ntfy/test", handler(|q: Request, c: Ctx| test_provider(q, c, "ntfy"))),
        r(
            Method::GET,
            "/api/notifications/providers/telegram",
            handler(|_q: Request, c: Ctx| async move { get_provider(&c, "telegram", false) }),
        ),
        r(Method::POST, "/api/notifications/providers/telegram", handler(|q: Request, c: Ctx| save_provider(q, c, "telegram"))),
        r(Method::POST, "/api/notifications/providers/telegram/test", handler(|q: Request, c: Ctx| test_provider(q, c, "telegram"))),
        r(
            Method::GET,
            "/api/notifications/providers/pushover",
            handler(|_q: Request, c: Ctx| async move { get_provider(&c, "pushover", false) }),
        ),
        r(Method::POST, "/api/notifications/providers/pushover", handler(|q: Request, c: Ctx| save_provider(q, c, "pushover"))),
        r(Method::POST, "/api/notifications/providers/pushover/test", handler(|q: Request, c: Ctx| test_provider(q, c, "pushover"))),
        r(
            Method::GET,
            "/api/integrations/notification-providers",
            handler(|q: Request, c: Ctx| async move { get_combined(&c, show_access_url(&q, &c)) }),
        ),
        r(Method::POST, "/api/integrations/notification-providers", handler(save_combined)),
    ]
}

fn stored(ctx: &Ctx, name: &str) -> Value {
    ctx.config
        .current()
        .raw_config
        .pointer(&format!("/notifications/providers/{name}"))
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or(json!({}))
}

fn s_or_empty(v: Option<&Value>) -> Value {
    if truthy(v) { v.cloned().unwrap_or(Value::Null) } else { json!("") }
}

fn star(v: Option<&Value>) -> &'static str {
    if truthy(v) { "***" } else { "" }
}

fn get_provider(ctx: &Ctx, name: &str, klar: bool) -> Response {
    let p = stored(ctx, name);
    let body = match name {
        "ntfy" => {
            json!({ "ok": true, "enabled": truthy(p.get("enabled")), "topicUrl": access_url_view(p.get("topicUrl"), klar), "token": star(p.get("token")) })
        }
        "telegram" => {
            json!({ "ok": true, "enabled": truthy(p.get("enabled")), "botToken": star(p.get("botToken")), "chatId": star(p.get("chatId")) })
        }
        _ => {
            json!({ "ok": true, "enabled": truthy(p.get("enabled")), "appToken": star(p.get("appToken")), "userKey": star(p.get("userKey")) })
        }
    };
    json_res(200, &body)
}

/// Gespeichertes Feld (`prev.x || ''`).
fn prev_or_empty(prev: &Value, k: &str) -> String {
    if truthy(prev.get(k)) { js_str(prev.get(k)) } else { String::new() }
}

/// `body.x === '***' ? (prev.x || '') : clip(body.x, n)`.
fn keep_or_clip(body: &Value, prev: &Value, k: &str, n: usize) -> String {
    if body.get(k) == Some(&json!("***")) { prev_or_empty(prev, k) } else { clip(body.get(k), n) }
}

async fn save_provider(req: Request, ctx: Ctx, name: &'static str) -> Response {
    let Ok((parts, body)) = parse_body(req).await else { return json_res(400, &json!({ "ok": false, "error": "invalid json" })) };
    if !body.is_object() && !body.is_array() {
        return json_res(400, &json!({ "ok": false, "error": "object required" }));
    }
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config
        .clone()
        .with_edit_lock(async {
            let mut next = raw_config(&ctx);
            let root = next.as_object_mut().expect("Objekt");
            let providers = ensure_obj(ensure_obj(root, "notifications"), "providers");
            let prev = providers.get(name).filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
            let enabled = truthy(body.get("enabled"));
            let mut entry = Map::new();
            entry.insert("enabled".into(), enabled.into());
            let details = match name {
                "ntfy" => {
                    let Some(topic) = typed_access_url(clip(body.get("topicUrl"), 512), prev.get("topicUrl")) else {
                        return json_res(400, &json!({ "ok": false, "error": "invalid_topicurl" }));
                    };
                    if !topic.is_empty() && !is_allowed_outbound_url(&topic) {
                        return json_res(400, &json!({ "ok": false, "error": "invalid_topicurl" }));
                    }
                    let token = if body.get("token") == Some(&json!("***")) {
                        if same_origin(&topic, &js_str(prev.get("topicUrl"))) { prev_or_empty(&prev, "token") } else { String::new() }
                    } else {
                        clip(body.get("token"), 256)
                    };
                    entry.insert("topicUrl".into(), topic.into());
                    if !token.is_empty() {
                        entry.insert("token".into(), token.clone().into());
                    }
                    json!({ "enabled": enabled, "topicUrlSet": truthy(body.get("topicUrl")), "tokenSet": !token.is_empty() })
                }
                "telegram" => {
                    let bot = keep_or_clip(&body, &prev, "botToken", 256);
                    let chat = keep_or_clip(&body, &prev, "chatId", 64);
                    if !bot.is_empty() {
                        entry.insert("botToken".into(), bot.clone().into());
                    }
                    if !chat.is_empty() {
                        entry.insert("chatId".into(), chat.clone().into());
                    }
                    json!({ "enabled": enabled, "botTokenSet": !bot.is_empty(), "chatIdSet": !chat.is_empty() })
                }
                _ => {
                    let app = keep_or_clip(&body, &prev, "appToken", 64);
                    let user = keep_or_clip(&body, &prev, "userKey", 64);
                    if !app.is_empty() {
                        entry.insert("appToken".into(), app.clone().into());
                    }
                    if !user.is_empty() {
                        entry.insert("userKey".into(), user.clone().into());
                    }
                    json!({ "enabled": enabled, "appTokenSet": !app.is_empty(), "userKeySet": !user.is_empty() })
                }
            };
            providers.insert(name.into(), Value::Object(entry));
            if let Err(e) = config_writer().save_and_apply(&ctx, next).await {
                push_log(&ctx, &format!("{name}_provider_save_error"), json!({ "error": e }));
                return json_res(500, &json!({ "ok": false, "error": "save failed" }));
            }
            push_log_by(&ctx, &format!("{name}_provider_saved"), details, &actor_context(&parts));
            json_res(200, &json!({ "ok": true }))
        })
        .await
}

/// `(body?.x && body.x !== '***') ? body.x : (stored.x || '')`.
fn typed_or_stored(body: &Value, st: &Value, k: &str) -> Value {
    match body.get(k) {
        Some(v) if truthy(Some(v)) && v != &json!("***") => v.clone(),
        _ => s_or_empty(st.get(k)),
    }
}

async fn test_provider(req: Request, ctx: Ctx, name: &'static str) -> Response {
    let Ok((parts, body)) = parse_body(req).await else { return json_res(400, &json!({ "ok": false, "error": "invalid json" })) };
    let st = stored(&ctx, name);
    let now = ctx.clock.now_ms();
    let (provider_cfg, rate_key) = match name {
        "ntfy" => {
            let topic = match typed_or_stored(&body, &st, "topicUrl") {
                Value::String(t) => typed_access_url(t, st.get("topicUrl")).map_or(Value::Null, Value::from),
                v => v,
            };
            if !truthy(Some(&topic)) {
                return json_res(400, &json!({ "ok": false, "error": "missing_topicurl" }));
            }
            if !is_allowed_outbound_url(&js_str(Some(&topic))) {
                return json_res(400, &json!({ "ok": false, "error": "invalid_topicurl" }));
            }
            let token = match body.get("token") {
                Some(v) if truthy(Some(v)) && v != &json!("***") => v.clone(),
                _ if same_origin(&js_str(Some(&topic)), &js_str(st.get("topicUrl"))) => s_or_empty(st.get("token")),
                _ => json!(""),
            };
            let key = if truthy(Some(&token)) { js_str(Some(&token)) } else { js_str(Some(&topic)) };
            (json!({ "topicUrl": topic, "token": token }), key)
        }
        "telegram" => {
            let (b, c) = (typed_or_stored(&body, &st, "botToken"), typed_or_stored(&body, &st, "chatId"));
            if !truthy(Some(&b)) || !truthy(Some(&c)) {
                return json_res(400, &json!({ "ok": false, "error": "missing_credentials" }));
            }
            let key = js_str(Some(&b));
            (json!({ "botToken": b, "chatId": c }), key)
        }
        _ => {
            let (a, u) = (typed_or_stored(&body, &st, "appToken"), typed_or_stored(&body, &st, "userKey"));
            if !truthy(Some(&a)) || !truthy(Some(&u)) {
                return json_res(400, &json!({ "ok": false, "error": "missing_credentials" }));
            }
            let key = js_str(Some(&a));
            (json!({ "appToken": a, "userKey": u }), key)
        }
    };
    if let Err(retry) = provider_rate_limit().check(name, &rate_key, now) {
        return json_res(429, &json!({ "ok": false, "error": "rate_limited", "retry_after_s": retry }));
    }
    let provider = match name {
        "ntfy" => Provider::ntfy(&provider_cfg),
        "telegram" => Provider::telegram(&provider_cfg),
        _ => Provider::pushover(&provider_cfg),
    };
    let provider = match provider {
        Ok(p) => p,
        Err(e) => {
            push_log(&ctx, "notification_test_send_error", json!({ "provider": name, "error": e }));
            return json_res(500, &json!({ "ok": false, "error": e }));
        }
    };
    let iso = dvhub_types::tz::iso_string(now as f64).unwrap_or_default();
    let msg = Msg { level: "info".into(), title: "DVhub Test".into(), body: format!("Test-Nachricht von DVhub — {iso}") };
    let r = provider.notify(poster(&ctx).as_ref(), &msg).await;
    push_log_by(&ctx, "notification_test_send", json!({ "provider": name, "ok": r.ok, "error": r.error }), &actor_context(&parts));
    json_res(if r.ok { 200 } else { 502 }, &r.to_json())
}

fn get_combined(ctx: &Ctx, klar: bool) -> Response {
    let raw = ctx.config.current().raw_config.clone();
    let ntfy = raw.pointer("/notifications/providers/ntfy").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    let mon = raw.get("monitoring").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    let iv = dvhub_config::js::to_number(mon.get("pushIntervalSec"));
    json_res(
        200,
        &json!({
            "ok": true,
            "ntfy": { "enabled": truthy(ntfy.get("enabled")), "topicUrl": access_url_view(ntfy.get("topicUrl"), klar), "token": star(ntfy.get("token")) },
            "uptime-kuma": {
                "enabled": truthy(mon.get("pushUrl")),
                "pushUrl": access_url_view(mon.get("pushUrl"), klar),
                "pushIntervalSec": if iv.is_finite() && iv != 0.0 { dvhub_config::js::num(iv) } else { json!(240) }
            }
        }),
    )
}

/// Node `Math.max(30, Math.min(600, Number(x) || 240))`.
pub fn clamp_interval(v: Option<&Value>) -> Value {
    let n = dvhub_config::js::to_number(v);
    let n = if n.is_nan() || n == 0.0 { 240.0 } else { n };
    dvhub_config::js::num(n.clamp(30.0, 600.0))
}

async fn save_combined(req: Request, ctx: Ctx) -> Response {
    let Ok((parts, body)) = parse_body(req).await else { return json_res(400, &json!({ "ok": false, "error": "invalid json" })) };
    if !body.is_object() && !body.is_array() {
        return json_res(400, &json!({ "ok": false, "error": "object required" }));
    }
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config
        .clone()
        .with_edit_lock(async {
            let mut next = raw_config(&ctx);
            let root = next.as_object_mut().expect("Objekt");
            let providers = ensure_obj(ensure_obj(root, "notifications"), "providers");
            let prev_ntfy = providers.get("ntfy").cloned().unwrap_or(Value::Null);
            let in_ntfy = body.get("ntfy").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
            let Some(topic) = typed_access_url(clip(in_ntfy.get("topicUrl"), 512), prev_ntfy.get("topicUrl")) else {
                return json_res(400, &json!({ "ok": false, "error": "invalid_topicurl" }));
            };
            if !topic.is_empty() && !is_allowed_outbound_url(&topic) {
                return json_res(400, &json!({ "ok": false, "error": "invalid_topicurl" }));
            }
            let token = if in_ntfy.get("token") == Some(&json!("***")) {
                if same_origin(&topic, &js_str(prev_ntfy.get("topicUrl"))) { prev_or_empty(&prev_ntfy, "token") } else { String::new() }
            } else {
                clip(in_ntfy.get("token"), 256)
            };
            let ntfy_enabled = truthy(in_ntfy.get("enabled"));
            let mut e = Map::new();
            e.insert("enabled".into(), ntfy_enabled.into());
            e.insert("topicUrl".into(), topic.into());
            if !token.is_empty() {
                e.insert("token".into(), token.into());
            }
            providers.insert("ntfy".into(), Value::Object(e));
            if truthy(providers.get("uptime-kuma")) {
                providers.remove("uptime-kuma");
            }
            let mon = ensure_obj(root, "monitoring");
            let in_kuma = body.get("uptime-kuma").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
            let kuma_url = if !truthy(in_kuma.get("enabled")) {
                String::new()
            } else {
                match typed_access_url(clip(in_kuma.get("pushUrl"), 512), mon.get("pushUrl")) {
                    Some(u) => u,
                    None => return json_res(400, &json!({ "ok": false, "error": "invalid_url" })),
                }
            };
            let kuma_enabled = !kuma_url.is_empty();
            mon.insert("pushUrl".into(), kuma_url.into());
            mon.insert("pushIntervalSec".into(), clamp_interval(in_kuma.get("pushIntervalSec")));
            if let Err(e) = config_writer().save_and_apply(&ctx, next).await {
                push_log(&ctx, "notification_providers_save_error", json!({ "error": e }));
                return json_res(500, &json!({ "ok": false, "error": "save failed" }));
            }
            push_log_by(
                &ctx,
                "notification_providers_saved",
                json!({ "ntfyEnabled": ntfy_enabled, "kumaEnabled": kuma_enabled }),
                &actor_context(&parts),
            );
            json_res(200, &json!({ "ok": true }))
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervall_wie_node() {
        assert_eq!(clamp_interval(None), json!(240));
        assert_eq!(clamp_interval(Some(&json!("5"))), json!(30));
        assert_eq!(clamp_interval(Some(&json!(9999))), json!(600));
        assert_eq!(clamp_interval(Some(&json!(0))), json!(240));
        assert_eq!(clamp_interval(Some(&json!(45.5))), json!(45.5));
    }
}

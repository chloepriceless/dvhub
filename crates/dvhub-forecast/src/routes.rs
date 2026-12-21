//! HTTP-Routen von `dvhub-forecast` (`routes-api.js` @84694cce): `/api/forecast` (Prognose), Inspektor (PV-Dienste, Last),
//! Nowcast-Vergleich, GHI-Abdeckung/-Nachholen, VRM-Abruf, Zugangsdaten und Probe für Solcast/pvnode, EOS-Probe,
//! pvnode-Kontingent und `/api/admin/accuracy-backfill`. Pfad, Methode, Auth und LAN-Gruppe wie `schema/routes.json`.

use crate::PACKAGE;
use crate::fetch::Request as FetchRequest;
use crate::forecast::{ForecastRuntime, runtime};
use crate::js;
use dvhub_core::http::{Request, Response, handler, json};
use dvhub_core::{AuthClass, Ctx, PathMatch, RouteDef, Severity};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Node `MAX_BODY_BYTES` (`parseBody`).
const MAX_BODY_BYTES: usize = 256 * 1024;
/// Node `PROVIDER_RATE_WINDOW_MS` / `_MAX_CALLS` / `_MAX_KEYS`.
const PROVIDER_RATE_WINDOW_MS: i64 = 60_000;
const PROVIDER_RATE_MAX_CALLS: u32 = 5;
const PROVIDER_RATE_MAX_KEYS: usize = 1_000;

fn route<F, Fut>(m: Method, path: &'static str, f: F) -> RouteDef
where
    F: Fn(Request, Ctx, Arc<ForecastRuntime>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    let f = Arc::new(f);
    RouteDef::new(
        PACKAGE,
        m,
        PathMatch::Exact(path),
        AuthClass::LanOrToken,
        handler(move |req: Request, ctx: Ctx| {
            let f = Arc::clone(&f);
            async move {
                let rt = runtime(&ctx);
                f(req, ctx, rt).await
            }
        }),
    )
}

/// Alle Routen von `dvhub-forecast`.
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    vec![
        route(Method::GET, "/api/forecast", |_r, _c, rt| async move { get_forecast(&rt).await }).lan_group("forecast"),
        route(Method::GET, "/api/forecast/inspector/pv-providers", |r, _c, rt| {
            let q = qs(&r);
            async move { inspector(q, &rt, false).await }
        })
        .lan_group("forecast"),
        route(Method::GET, "/api/forecast/inspector/load", |r, _c, rt| {
            let q = qs(&r);
            async move { inspector(q, &rt, true).await }
        })
        .lan_group("forecast"),
        route(Method::GET, "/api/forecast/nowcast-track", |r, _c, rt| {
            let q = qs(&r);
            async move { nowcast_track(q, &rt).await }
        })
        .lan_group("forecast"),
        route(Method::GET, "/api/forecast/ghi-coverage", |_r, _c, rt| async move { ghi_coverage(&rt).await }).lan_group("forecast"),
        route(Method::POST, "/api/forecast/ghi-backfill", |_r, _c, rt| async move {
            let result = rt.run_opportunistic_ghi_backfill().await;
            ok(&json!({ "ok": true, "result": result }))
        }),
        route(Method::POST, "/api/forecast/refresh", |_r, _c, rt| async move {
            let vrm = Arc::clone(&rt.vrm);
            tokio::spawn(async move { vrm.fetch_vrm_forecast().await });
            json(StatusCode::ACCEPTED, &json!({ "ok": true, "message": "Forecast refresh started" }))
        }),
        route(Method::GET, "/api/forecast/providers/solcast", |_r, c, _rt| async move { get_solcast(&c) }),
        route(Method::POST, "/api/forecast/providers/solcast", |r, c, rt| async move { post_solcast(r, &c, &rt).await }),
        route(Method::POST, "/api/forecast/providers/solcast/probe", |r, c, rt| async move { probe_solcast(r, &c, &rt).await }),
        route(Method::GET, "/api/forecast/providers/pvnode", |_r, c, _rt| async move { get_pvnode(&c) }),
        route(Method::POST, "/api/forecast/providers/pvnode", |r, c, rt| async move { post_pvnode(r, &c, &rt).await }),
        route(Method::POST, "/api/forecast/providers/pvnode/probe", |r, c, rt| async move { probe_pvnode(r, &c, &rt).await }),
        route(Method::POST, "/api/forecast/providers/eos-akkudoktor/probe", |_r, _c, rt| async move { probe_eos(&rt).await }),
        route(Method::GET, "/api/forecast/pvnode/quota", |_r, _c, rt| async move {
            match rt.quota.get_used().await {
                Ok(q) => ok(&q.to_json()),
                Err(e) => json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "error": e.message })),
            }
        }),
        route(Method::POST, "/api/admin/accuracy-backfill", |r, c, rt| async move { accuracy_backfill(r, &c, &rt).await }),
    ]
}

fn ok(v: &Value) -> Response {
    json(StatusCode::OK, v)
}

/// Suchteil der Adresse (ohne `?`).
fn qs(req: &Request) -> Option<String> {
    req.uri().query().map(str::to_string)
}

/// `URLSearchParams.get(k)`.
fn query(q: Option<&str>, k: &str) -> Option<String> {
    js::form_get(q?, k)
}

/// `{ ok: true, ...payload }` (Schlüssel `ok` vorn; ein `ok` im Inhalt überschreibt den Wert an dieser Stelle).
fn ok_spread(payload: &Value) -> Value {
    let mut m = Map::new();
    m.insert("ok".into(), Value::Bool(true));
    if let Value::Object(p) = payload {
        for (k, v) in p {
            m.insert(k.clone(), v.clone());
        }
    }
    Value::Object(m)
}

/// `parseBody(req)` mit dem Fangzweig der Routen: zu groß oder kein JSON → 400 `invalid json`; leer = `{}`.
async fn parse_body(req: Request) -> Result<Value, Response> {
    let bad = || json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid json" }));
    let bytes = axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES).await.map_err(|_| bad())?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|_| bad())
}

/// `actorContext(req)` (ohne Support-Tunnel-Kennzeichen; das kennt nur `dvhub-api`).
fn actor_context(req: &Request) -> Value {
    let h = |k: &str| req.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let ip = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| match c.0.ip() {
            std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(|| v6.to_string(), |v4| v4.to_string()),
            std::net::IpAddr::V4(v4) => v4.to_string(),
        })
        .unwrap_or_default();
    let session: String = h("x-session-id").chars().take(64).collect();
    json!({
        "actor_ip": ip,
        "actor_ua": h("user-agent").chars().take(256).collect::<String>(),
        "actor_session": if session.is_empty() { Value::Null } else { Value::String(session) },
    })
}

/// `pushLog(event, details, actorContext(req))`: Akteur flach in die Details.
fn push_actor(ctx: &Ctx, event: &str, mut details: Value, actor: &Value, sev: Severity) {
    if let (Value::Object(m), Value::Object(a)) = (&mut details, actor) {
        for (k, v) in a {
            m.insert(k.clone(), v.clone());
        }
    }
    ctx.events.push(event, details, sev);
}

async fn get_forecast(rt: &ForecastRuntime) -> Response {
    let payload = rt.build_forecast_response().await;
    ok(&ok_spread(&payload))
}

/// `from`/`to` prüfen: beide da, gültig, `0 ≤ to − from ≤ 7 Tage`.
fn window(q: Option<&str>) -> Result<(String, String), Response> {
    let bad = || json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_window" }));
    let (Some(from), Some(to)) = (query(q, "from").filter(|s| !s.is_empty()), query(q, "to").filter(|s| !s.is_empty())) else {
        return Err(bad());
    };
    let (Some(f), Some(t)) = (js::date_parse_tag_ueberlauf(&from), js::date_parse_tag_ueberlauf(&to)) else { return Err(bad()) };
    let span = t - f;
    if !(0..=7 * 86_400_000).contains(&span) {
        return Err(bad());
    }
    Ok((from, to))
}

async fn inspector(q: Option<String>, rt: &ForecastRuntime, load: bool) -> Response {
    let (from, to) = match window(q.as_deref()) {
        Ok(w) => w,
        Err(r) => return r,
    };
    let (f, t) = (json!(from), json!(to));
    let payload =
        if load { rt.inspector.get_load(Some(&f), Some(&t)).await } else { rt.inspector.get_pv_providers(Some(&f), Some(&t)).await };
    if payload.get("ok") == Some(&Value::Bool(false)) && payload.get("error").and_then(Value::as_str) == Some("not_implemented") {
        return json(StatusCode::NOT_IMPLEMENTED, &payload);
    }
    ok(&ok_spread(&payload))
}

/// `parseInt(s, 10)`: führende Leerzeichen, Vorzeichen, Ziffern; sonst `None` (NaN).
pub fn parse_int(s: &str) -> Option<f64> {
    let t = s.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let (neg, rest) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let v: f64 = digits.parse().ok()?;
    Some(if neg { -v } else { v })
}

/// `Math.max(1, Math.min(30, parseInt(days, 10) || 7))`.
pub fn nowcast_days(raw: Option<&str>) -> i64 {
    let n = raw.and_then(parse_int).filter(|v| *v != 0.0).unwrap_or(7.0);
    n.clamp(1.0, 30.0) as i64
}

async fn nowcast_track(q: Option<String>, rt: &ForecastRuntime) -> Response {
    let days = nowcast_days(query(q.as_deref(), "days").as_deref());
    let avg = |xs: Vec<f64>| -> Value {
        let f: Vec<f64> = xs.into_iter().filter(|x| x.is_finite()).collect();
        if f.is_empty() { Value::Null } else { js::jnum(f.iter().sum::<f64>() / f.len() as f64) }
    };
    let base = rt.env.now().div_euclid(86_400_000) * 86_400_000;
    let mut daily = Vec::new();
    for i in 1..=days {
        let d = js::iso(base - i * 86_400_000)[..10].to_string();
        daily.push(rt.accuracy.evaluate_pvnode_nowcast(&d).await);
    }
    let wd: Vec<&Value> = daily.iter().filter(|r| js::number(r.get("sampleCount")) > 0.0).collect();
    let field = |k: &str| -> Vec<f64> { wd.iter().map(|r| r.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN)).collect() };
    let aggregate = if wd.is_empty() {
        Value::Null
    } else {
        json!({
            "days": wd.len(),
            "maeDayahead": avg(field("maeDayahead")),
            "maeNowcast": avg(field("maeNowcast")),
            "meanRevision": avg(field("meanRevision")),
            "absRevision": avg(field("absRevision")),
            "improvementPct": avg(field("improvementPct")),
            "meanHorizonMin": avg(field("meanHorizonMin")),
        })
    };
    match rt.store.get_nowcast_accuracy_history(Some(&json!(days))).await {
        Ok(persisted) => {
            ok(&json!({ "ok": true, "provider": "pvnode", "days": days, "daily": daily, "aggregate": aggregate, "persisted": persisted }))
        }
        Err(e) => {
            rt.env.log("nowcast_track_endpoint_error", json!({ "error": e.message }));
            json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": "nowcast_track_failed" }))
        }
    }
}

async fn ghi_coverage(rt: &ForecastRuntime) -> Response {
    match rt.store.get_observed_ghi_coverage().await {
        Ok(coverage) => ok(&json!({ "ok": true, "coverage": coverage })),
        Err(e) => {
            rt.env.log("ghi_coverage_error", json!({ "error": e.message }));
            json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": "ghi_coverage_failed" }))
        }
    }
}

fn raw_cfg(ctx: &Ctx) -> Value {
    ctx.config.current().raw_config.clone()
}

fn section(raw: &Value, key: &str) -> Value {
    raw.get("forecast").and_then(|f| f.get(key)).filter(|v| js::truthy(Some(v))).cloned().unwrap_or_else(|| json!({}))
}

fn get_solcast(ctx: &Ctx) -> Response {
    let s = section(&raw_cfg(ctx), "solcast");
    ok(&json!({
        "ok": true,
        "enabled": js::truthy(s.get("enabled")),
        "apiKey": if js::truthy(s.get("apiKey")) { "***" } else { "" },
        "siteId": s.get("siteId").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(json!("")),
    }))
}

fn get_pvnode(ctx: &Ctx) -> Response {
    let p = section(&raw_cfg(ctx), "pvnode");
    let fd = p.get("forecastDays").filter(|v| !v.is_null()).cloned().unwrap_or(json!(""));
    ok(&json!({
        "ok": true,
        "enabled": js::truthy(p.get("apiKey")),
        "apiKey": if js::truthy(p.get("apiKey")) { "***" } else { "" },
        "plan": p.get("plan").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(json!("free")),
        "siteId": p.get("siteId").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(json!("")),
        "forecastDays": fd,
        "nowcastEnabled": crate::pvnode_plans::pvnode_plan_for(p.get("plan")).nowcast,
    }))
}

/// `String(v == null ? '' : v).slice(0, n)` (UTF-16-Einheiten).
fn clip(v: Option<&Value>, n: usize) -> String {
    let s = match v {
        None | Some(Value::Null) => String::new(),
        Some(x) => js::to_js_string(Some(x)),
    };
    let units: Vec<u16> = s.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}

/// `next.forecast.<key>` als Objekt (vorher gesetzt, falls kein Objekt).
fn forecast_obj<'a>(next: &'a mut Value, key: &str) -> &'a mut Map<String, Value> {
    if !next.is_object() {
        *next = json!({});
    }
    let m = next.as_object_mut().expect("object");
    let f = m.entry("forecast").or_insert_with(|| json!({}));
    if !f.is_object() {
        *f = json!({});
    }
    let s = f.as_object_mut().expect("object").entry(key).or_insert_with(|| json!({}));
    if !s.is_object() {
        *s = json!({});
    }
    s.as_object_mut().expect("object")
}

/// `ctx.saveAndApplyConfig(next)` über den Port `ConfigWriter` (`dvhub-api` setzt ein: Anlagengröße, Platzhalter, Zeitzone,
/// `config_saved`, geänderte Pfade). Ohne Einsatz Fehler „config writer not wired (`dvhub-api`)“ → `save failed` wie ein
/// Speicherfehler in Node.
async fn save_and_apply(ctx: &Ctx, next: Value) -> Result<(), String> {
    ctx.ports.config_writer.get().save_and_apply(ctx, next).await.map(|_| ())
}

async fn post_solcast(req: Request, ctx: &Ctx, rt: &ForecastRuntime) -> Response {
    let actor = actor_context(&req);
    let body = match parse_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    if !body.is_object() && !body.is_array() {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "object required" }));
    }
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config.with_edit_lock(post_solcast_locked(ctx, rt, actor, body)).await
}

async fn post_solcast_locked(ctx: &Ctx, rt: &ForecastRuntime, actor: Value, body: Value) -> Response {
    let mut next = raw_cfg(ctx);
    let s = forecast_obj(&mut next, "solcast");
    let api_key = if body.get("apiKey").and_then(Value::as_str) == Some("***") {
        s.get("apiKey").filter(|v| js::truthy(Some(v))).map_or_else(String::new, |v| js::to_js_string(Some(v)))
    } else {
        clip(body.get("apiKey"), 256)
    };
    let enabled = match body.get("enabled") {
        None => s.get("enabled") != Some(&Value::Bool(false)),
        Some(v) => js::truthy(Some(v)),
    };
    s.insert("enabled".into(), Value::Bool(enabled));
    let site = clip(body.get("siteId"), 64);
    let site_set = !site.is_empty();
    s.insert("siteId".into(), Value::String(site));
    if api_key.is_empty() {
        s.remove("apiKey");
    } else {
        s.insert("apiKey".into(), Value::String(api_key.clone()));
    }
    if let Err(e) = save_and_apply(ctx, next).await {
        rt.env.log("solcast_save_error", json!({ "error": e }));
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": "save failed" }));
    }
    push_actor(
        ctx,
        "solcast_saved",
        json!({ "enabled": enabled, "apiKeySet": !api_key.is_empty(), "siteIdSet": site_set }),
        &actor,
        Severity::Info,
    );
    ok(&json!({ "ok": true }))
}

const PVNODE_PLAN_IDS: [&str; 4] = ["free", "light", "plus", "enterprise"];

async fn post_pvnode(req: Request, ctx: &Ctx, rt: &ForecastRuntime) -> Response {
    let actor = actor_context(&req);
    let body = match parse_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    if !body.is_object() && !body.is_array() {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "object required" }));
    }
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config.with_edit_lock(post_pvnode_locked(ctx, rt, actor, body)).await
}

async fn post_pvnode_locked(ctx: &Ctx, rt: &ForecastRuntime, actor: Value, body: Value) -> Response {
    let mut next = raw_cfg(ctx);
    let p = forecast_obj(&mut next, "pvnode");
    let api_key = if body.get("apiKey").and_then(Value::as_str) == Some("***") {
        p.get("apiKey").filter(|v| js::truthy(Some(v))).map_or_else(String::new, |v| js::to_js_string(Some(v)))
    } else {
        clip(body.get("apiKey"), 256)
    };
    let site_id = js::trim(&clip(body.get("siteId"), 128));
    let plan_raw = body.get("plan").filter(|v| js::truthy(Some(v))).map_or_else(String::new, |v| js::to_js_string(Some(v))).to_lowercase();
    let plan = if PVNODE_PLAN_IDS.contains(&plan_raw.as_str()) { plan_raw } else { "free".to_string() };
    let forecast_days = match body.get("forecastDays") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(v) => {
            let n = js::number(Some(v)).floor();
            n.is_finite().then(|| n.clamp(1.0, 7.0))
        }
    };
    p.remove("nowcastEnabled");
    p.insert("plan".into(), Value::String(plan.clone()));
    if api_key.is_empty() {
        p.remove("apiKey");
    } else {
        p.insert("apiKey".into(), Value::String(api_key.clone()));
    }
    if site_id.is_empty() {
        p.remove("siteId");
    } else {
        p.insert("siteId".into(), Value::String(site_id.clone()));
    }
    match forecast_days {
        Some(n) => p.insert("forecastDays".into(), js::jnum(n)),
        None => p.remove("forecastDays"),
    };
    if let Err(e) = save_and_apply(ctx, next).await {
        rt.env.log("pvnode_save_error", json!({ "error": e }));
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": "save failed" }));
    }
    let nowcast = crate::pvnode_plans::pvnode_plan_for(Some(&json!(plan))).nowcast;
    push_actor(
        ctx,
        "pvnode_saved",
        json!({
            "apiKeySet": !api_key.is_empty(),
            "siteIdSet": !site_id.is_empty(),
            "plan": plan,
            "forecastDays": forecast_days.map_or(json!("default"), js::jnum),
            "nowcastIncluded": nowcast,
        }),
        &actor,
        Severity::Info,
    );
    ok(&json!({ "ok": true }))
}

/// `checkProviderRateLimit(provider, token)`: 5 Aufrufe je Minute und Anbieter/Schlüssel.
#[derive(Default)]
pub struct ProviderRateLimit {
    buckets: Vec<(String, i64, u32)>,
}

impl ProviderRateLimit {
    /// `Ok(())` oder `Err(retry_after_s)`.
    pub fn check(&mut self, provider: &str, token: &str, now: i64) -> Result<(), i64> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        token.hash(&mut h);
        let key = format!("{provider}:{:016x}", h.finish());
        let i = match self.buckets.iter().position(|b| b.0 == key) {
            Some(i) => i,
            None => {
                if self.buckets.len() >= PROVIDER_RATE_MAX_KEYS {
                    self.buckets.remove(0);
                }
                self.buckets.push((key, now, 0));
                self.buckets.len() - 1
            }
        };
        let b = &mut self.buckets[i];
        if now - b.1 > PROVIDER_RATE_WINDOW_MS {
            b.1 = now;
            b.2 = 0;
        }
        b.2 += 1;
        if b.2 > PROVIDER_RATE_MAX_CALLS {
            let ms = b.1 + PROVIDER_RATE_WINDOW_MS - now;
            return Err((ms as f64 / 1000.0).ceil() as i64);
        }
        Ok(())
    }
}

fn rate_limit(provider: &str, token: &Value, now: i64) -> Result<(), Response> {
    static RL: OnceLock<Mutex<ProviderRateLimit>> = OnceLock::new();
    let t = if js::truthy(Some(token)) { js::to_js_string(Some(token)) } else { String::new() };
    RL.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .check(provider, &t, now)
        .map_err(|s| json(StatusCode::TOO_MANY_REQUESTS, &json!({ "ok": false, "error": "rate_limited", "retry_after_s": s })))
}

/// `body.apiKey && body.apiKey !== '***' ? body.apiKey : (stored.apiKey || '')`.
fn key_or_stored(body: &Value, stored: &Value) -> Value {
    match body.get("apiKey") {
        Some(k) if js::truthy(Some(k)) && k.as_str() != Some("***") => k.clone(),
        _ => stored.get("apiKey").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(json!("")),
    }
}

async fn probe_solcast(req: Request, ctx: &Ctx, rt: &ForecastRuntime) -> Response {
    let actor = actor_context(&req);
    let body = match parse_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let stored = section(&raw_cfg(ctx), "solcast");
    let api_key = key_or_stored(&body, &stored);
    let site_id = body
        .get("siteId")
        .filter(|v| js::truthy(Some(v)))
        .or_else(|| stored.get("siteId").filter(|v| js::truthy(Some(v))))
        .cloned()
        .unwrap_or(json!(""));
    if !js::truthy(Some(&api_key)) || !js::truthy(Some(&site_id)) {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "missing_credentials" }));
    }
    if let Err(r) = rate_limit("solcast", &api_key, rt.env.now()) {
        return r;
    }
    let result = crate::solcast_client::probe_solcast(rt.fetch.as_ref(), Some(&api_key), Some(&site_id)).await;
    push_actor(
        ctx,
        "forecast_provider_probe",
        json!({ "provider": "solcast", "ok": result.get("ok"), "error": result.get("error") }),
        &actor,
        Severity::Info,
    );
    let ok_ = js::truthy(result.get("ok"));
    json(if ok_ { StatusCode::OK } else { StatusCode::BAD_GATEWAY }, &result)
}

async fn probe_pvnode(req: Request, ctx: &Ctx, rt: &ForecastRuntime) -> Response {
    let actor = actor_context(&req);
    let body = match parse_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let cfg = raw_cfg(ctx);
    let stored = section(&cfg, "pvnode");
    let api_key = key_or_stored(&body, &stored);
    if !js::truthy(Some(&api_key)) {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "missing_apikey" }));
    }
    let nn = |p: &str| cfg.pointer(p).filter(|v| !v.is_null());
    let lat = js::number(
        nn("/forecast/location/latitude").or_else(|| nn("/schedule/smallMarketAutomation/location/latitude")).or(Some(&json!(48.5))),
    );
    let lon = js::number(
        nn("/forecast/location/longitude").or_else(|| nn("/schedule/smallMarketAutomation/location/longitude")).or(Some(&json!(9.5))),
    );
    let (mut slope, mut orientation, mut kwp) = (30.0, 180.0, 1.0);
    let plants = crate::effective_pv::forecast_plants(&rt.env.cfg());
    let num = |p: &Value, k: &str| js::number(p.get(k));
    let mut best: Option<&Value> = None;
    for p in plants.iter().filter(|p| num(p, "kwp") > 0.0 && num(p, "tiltDeg").is_finite() && num(p, "azimuthDeg").is_finite()) {
        if best.is_none_or(|b| num(p, "kwp") > num(b, "kwp")) {
            best = Some(p);
        }
    }
    if let Some(b) = best {
        slope = num(b, "tiltDeg");
        orientation = num(b, "azimuthDeg");
        kwp = num(b, "kwp");
    }
    let site_id = match body.get("siteId").and_then(Value::as_str).map(js::trim).filter(|s| !s.is_empty()) {
        Some(s) => json!(s),
        None => stored.get("siteId").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(json!("")),
    };
    if let Err(r) = rate_limit("pvnode", &api_key, rt.env.now()) {
        return r;
    }
    let p = json!({
        "apiKey": api_key, "siteId": site_id, "lat": js::jnum(lat), "lon": js::jnum(lon),
        "slope": js::jnum(slope), "orientation": js::jnum(orientation), "kwp": js::jnum(kwp),
    });
    let result = crate::pvnode_client::probe_pvnode(rt.fetch.as_ref(), &p).await;
    push_actor(
        ctx,
        "forecast_provider_probe",
        json!({ "provider": "pvnode", "ok": result.get("ok"), "error": result.get("error") }),
        &actor,
        Severity::Info,
    );
    let ok_ = js::truthy(result.get("ok"));
    json(if ok_ { StatusCode::OK } else { StatusCode::BAD_GATEWAY }, &result)
}

/// `POST /api/forecast/providers/eos-akkudoktor/probe`: PV-Reihe des lokalen EOS lesen, erster künftiger Wert.
async fn probe_eos(rt: &ForecastRuntime) -> Response {
    let cfg = rt.env.cfg();
    let eos_url = cfg
        .pointer("/optimizer/eosProxy/url")
        .filter(|v| js::truthy(Some(v)))
        .map_or_else(|| "http://127.0.0.1:8503".to_string(), |v| js::to_js_string(Some(v)));
    let fail = |e: String| {
        rt.env.log("forecast_provider_probe_error", json!({ "provider": "eos-akkudoktor", "error": e }));
        json(StatusCode::BAD_GATEWAY, &json!({ "ok": false, "error": if e.is_empty() { "eos_unreachable".to_string() } else { e } }))
    };
    let url = match reqwest::Url::parse(&eos_url).and_then(|b| b.join("/v1/prediction/series?key=pvforecast_ac_power")) {
        Ok(u) => u,
        Err(_) => return fail("Invalid URL".into()),
    };
    // Die EOS-Adresse ist die des Betreibers (meist 127.0.0.1): ohne den Adressfilter des Internet-Zugriffs.
    let fetch = rt.lan_fetch.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone().unwrap_or_else(|| Arc::clone(&rt.fetch));
    let res = match fetch.fetch(FetchRequest::get(url.to_string(), 8_000).follow()).await {
        Ok(r) => r,
        Err(e) => return fail(crate::fetch::node_fetch_message(&e)),
    };
    if !res.ok() {
        return json(StatusCode::BAD_GATEWAY, &json!({ "ok": false, "error": format!("eos_http_{}", res.status) }));
    }
    let data = match js::json_parse(&res.text()) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    let series = data.get("data").filter(|v| v.is_object() || v.is_array()).cloned().unwrap_or_else(|| json!({}));
    let now = rt.env.now();
    let entries: Vec<(String, i64, f64)> = js::object_entries(&series)
        .into_iter()
        .filter_map(|(ts, w)| {
            let ms = js::date_parse_tag_ueberlauf(&ts)?;
            let watts = js::number(Some(&w));
            watts.is_finite().then_some((ts, ms, watts))
        })
        .collect();
    let sample = entries.iter().find(|e| e.1 >= now).or_else(|| entries.first());
    ok(&json!({
        "ok": true,
        "provider": "eos-akkudoktor",
        "slotCount": entries.len(),
        "sample": sample.map_or(Value::Null, |s| json!({ "ts": s.0, "watts": js::jnum(dvhub_types::js::math_round(s.2)) })),
    }))
}

/// `d = heute 00:00 UTC; d.setUTCDate(d.getUTCDate() - i)` als `YYYY-MM-DD` (`setUTCDate` schneidet Kommazahlen
/// zur Null hin ab, Tage ≤ 0 laufen in den Vormonat).
pub fn backfill_date(now_ms: i64, i: f64) -> String {
    use dvhub_types::tz::{civil_from_days, days_from_civil};
    let (y, m, d) = civil_from_days(now_ms.div_euclid(86_400_000));
    let day = (f64::from(d) - i).trunc() as i64;
    let z = days_from_civil(y, m, 1) + day - 1;
    js::iso(z * 86_400_000)[..10].to_string()
}

async fn accuracy_backfill(req: Request, ctx: &Ctx, rt: &ForecastRuntime) -> Response {
    let actor = actor_context(&req);
    let who = req.headers().get("x-actor").and_then(|v| v.to_str().ok()).filter(|s| !s.is_empty()).unwrap_or("admin").to_string();
    let ip = actor.get("actor_ip").cloned().unwrap_or(json!(""));
    // `readRawBody(req, 4096)` + `JSON.parse`: zu groß oder kein JSON → 400 `invalid_json_body`.
    let bytes = match axum::body::to_bytes(req.into_body(), 4096).await {
        Ok(b) => b,
        Err(_) => return json(StatusCode::BAD_REQUEST, &json!({ "error": "invalid_json_body" })),
    };
    let body: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => return json(StatusCode::BAD_REQUEST, &json!({ "error": "invalid_json_body" })),
        }
    };
    if body.is_null() {
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "error": "Cannot read properties of null (reading 'days')" }));
    }
    let n = js::number(body.get("days"));
    let days = (if n.is_nan() || n == 0.0 { 14.0 } else { n }).clamp(1.0, 30.0);
    let mut results = Vec::new();
    // Node zählt `for (let i = days; i >= 1; i--)` mit einer Kommazahl weiter (z. B. 2.5 → 2.5, 1.5).
    let mut i = days;
    while i >= 1.0 {
        let date = backfill_date(rt.env.now(), i);
        match rt.accuracy.evaluate_and_write(&date).await {
            Ok(daily) => results.push(json!({ "date": date, "ok": true, "daily": daily })),
            Err(e) => results.push(json!({ "date": date, "ok": false, "error": e })),
        }
        i -= 1.0;
    }
    let ok_count = results.iter().filter(|r| r["ok"] == Value::Bool(true)).count();
    push_actor(
        ctx,
        "accuracy_backfill_done",
        json!({ "actor": who, "actorIp": ip, "days": js::jnum(days), "okCount": ok_count }),
        &actor,
        Severity::Info,
    );
    ok(&json!({ "days": js::jnum(days), "results": results }))
}

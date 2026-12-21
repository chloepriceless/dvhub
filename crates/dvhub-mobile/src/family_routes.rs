//! Familien-Routen – `routes-api.js` @84694cce (`/api/family/*` 3751–4553, `/family`, `/family.html` 4633/4646).
//!
//! Pro-Sperre (`family-dashboard`) prüft die Kette über `RouteDef::pro` (Node `requirePro` vor allem anderen);
//! `tesla-config`, `shelly-devices` und `mqtt-config` hängen nur an `checkAuth` (Schema). Schreibende Routen mischen
//! **nur** ihren Teil in die rohe Konfig (`getRawCfg`) und speichern sie ganz über `ConfigWriter` (`dvhub-api`). Wallbox-Modus
//! und Geräte-Schalter gehen an die Besitzer (`dvhub-devices`/`dvhub-ev`, Tor), nie direkt an eine Anlage.

use crate::app_services::app_services;
use crate::family::{FamilyService, local_midnight, local_parts};
use crate::family_tiles::sink_getter;
use dvhub_config::js::{num, to_js_string, to_number, truthy, utf16_len, utf16_prefix};
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler, json};
use dvhub_core::{Ctx, Slice};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, Weak};

const PRO: &str = "family-dashboard";

/// Routen der Familien-Ansicht (Pfad/Methode/Auth/LAN-Gruppe/Pro wie `schema/routes.json`).
pub fn family_routes() -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, a: AuthClass, h| RouteDef::new(crate::PACKAGE, m, PathMatch::Exact(p), a, h);
    let lot = AuthClass::LanOrToken;
    vec![
        r(Method::GET, "/api/family/status", lot, handler(status)).lan_group("dashboard").pro(PRO),
        r(Method::GET, "/api/family/presence", lot, handler(presence_get)).lan_group("dashboard").pro(PRO),
        r(Method::POST, "/api/family/presence", lot, handler(presence_post)).pro(PRO),
        r(Method::POST, "/api/family/settings", lot, handler(settings)).pro(PRO),
        r(Method::POST, "/api/family/evcc/mode", lot, handler(evcc_mode)).pro(PRO),
        r(Method::POST, "/api/family/device-output", lot, handler(device_output)).pro(PRO),
        r(Method::GET, "/api/family/mqtt-tiles", lot, handler(tiles_get)).pro(PRO),
        r(Method::POST, "/api/family/mqtt-tiles", lot, handler(tiles_post)).pro(PRO),
        r(Method::GET, "/api/family/tile-history", lot, handler(tile_history)).lan_group("dashboard").pro(PRO),
        r(Method::GET, "/api/family/tesla-history", lot, handler(tesla_history)).lan_group("dashboard").pro(PRO),
        r(Method::GET, "/api/family/tesla-sessions", lot, handler(tesla_sessions)).pro(PRO),
        r(Method::POST, "/api/family/tesla-config", lot, handler(tesla_config)),
        r(Method::GET, "/api/family/shelly-devices", lot, handler(shelly_get)),
        r(Method::POST, "/api/family/shelly-devices", lot, handler(shelly_post)),
        r(Method::POST, "/api/family/mqtt-config", lot, handler(mqtt_config)),
        r(Method::GET, "/family", AuthClass::Public, handler(page)).pro(PRO),
        r(Method::GET, "/family.html", AuthClass::Public, handler(page)).pro(PRO),
    ]
}

// ── geteilte Dienste je Datenordner ───────────────────────────────────────────────────────────────────────────

/// Familien-Dienst + Kacheln eines Datenordners (Routen und Dienst teilen sie).
pub struct Shared {
    pub family: Arc<FamilyService>,
    pub tiles: Arc<crate::family_tiles::FamilyTiles>,
}

/// Ein [`Shared`] je `data_dir` (wie [`crate::shared_link`]).
pub fn shared(ctx: &Ctx) -> Arc<Shared> {
    static ALL: Mutex<Vec<(std::path::PathBuf, Weak<Shared>)>> = Mutex::new(Vec::new());
    static HOLD: Mutex<Vec<Arc<Shared>>> = Mutex::new(Vec::new());
    let mut all = ALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(_, w)| w.strong_count() > 0);
    if let Some(s) = all.iter().find(|(p, _)| *p == ctx.paths.data_dir).and_then(|(_, w)| w.upgrade()) {
        return s;
    }
    let lc = ctx.clone();
    let log: crate::family::LogFn = Arc::new(move |ev: &str, d: Value| crate::routes::push_log(&lc, ev, d, &Value::Null));
    let cc = ctx.clone();
    let clk = ctx.clone();
    let tiles = crate::family_tiles::FamilyTiles::new(Arc::new(move || cc.config.effective()), Arc::new(move || clk.clock.now_ms()));
    let s = Arc::new(Shared { family: FamilyService::new(log), tiles });
    all.push((ctx.paths.data_dir.clone(), Arc::downgrade(&s)));
    HOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(Arc::clone(&s));
    s
}

/// Kacheln mit Abo über den Hub (Node `familyMqttTiles.getTiles()` abonniert vorher Neues).
pub fn current_tiles(ctx: &Ctx, sh: &Shared) -> Vec<Value> {
    sh.tiles.subscribe_all(&ctx.ports.mqtt_hub.get(), Some(sink_getter(ctx)));
    sh.tiles.tiles()
}

/// `buildFamilyStatus()` samt Nachfrage-Anstoß der Kennzahlen.
pub async fn family_status(ctx: &Ctx, sh: &Arc<Shared>) -> Value {
    let now = ctx.clock.now_ms();
    // Prognose-Port ist asynchron: nur bei kaltem Zwischenspeicher holen (Merge-Nachzug `dvhub`).
    let forecast = if sh.family.cached(now).is_none() { ctx.ports.forecast.get().forecast_response().await } else { None };
    if sh.family.note_demand(now) {
        let (c, s) = (ctx.clone(), Arc::clone(sh));
        tokio::spawn(async move {
            let svc = app_services(&c);
            s.family.refresh_today_kpis(svc.as_ref(), &|| c.config.effective(), c.clock.now_ms()).await;
        });
    }
    sh.family.build_family_status(now, || {
        let svc = app_services(ctx);
        crate::family::gather_inputs(ctx, svc.as_ref(), Some(current_tiles(ctx, sh)), forecast, now)
    })
}

// ── Hilfen ────────────────────────────────────────────────────────────────────────────────────────────────────

fn ok_json(v: Value) -> Response {
    json(StatusCode::OK, &v)
}

fn err(status: u16, e: &str) -> Response {
    json(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST), &json!({ "ok": false, "error": e }))
}

/// `parseBody(req)` (leer → `{}`, kaputt oder > 256 KiB → Fehler).
async fn parse_body(req: Request) -> Result<(Value, Value), ()> {
    let actor = dvhub_core::http::actor_context(&req);
    let (_, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, crate::routes::MAX_BODY_BYTES).await.map_err(|_| ())?;
    if bytes.is_empty() {
        return Ok((json!({}), actor));
    }
    let v = dvhub_config::load::parse_json_text(&String::from_utf8_lossy(&bytes)).map_err(|_| ())?;
    Ok((v, actor))
}

macro_rules! body {
    ($req:expr, $e:expr) => {
        match parse_body($req).await {
            Ok(x) => x,
            Err(()) => return err(400, $e),
        }
    };
}

fn raw_cfg(ctx: &Ctx) -> Value {
    let r = ctx.config.current().raw_config.clone();
    if r.is_object() { r } else { json!({}) }
}

/// `next.<key> = (next.<key> && typeof next.<key> === 'object') ? next.<key> : {}`.
fn obj_at<'a>(m: &'a mut Value, k: &str) -> &'a mut Map<String, Value> {
    let o = m.as_object_mut().expect("Konfig ist ein Objekt");
    let keep = o.get(k).is_some_and(|v| truthy(Some(v)) && (v.is_object() || v.is_array()));
    if !keep {
        o.insert(k.into(), json!({}));
    }
    match o.get_mut(k) {
        Some(Value::Object(x)) => x,
        Some(other) => {
            *other = json!({});
            other.as_object_mut().expect("eben gesetzt")
        }
        None => unreachable!(),
    }
}

async fn save(ctx: &Ctx, next: Value, err_event: &str) -> Result<Value, Response> {
    match ctx.ports.config_writer.get().save_and_apply(ctx, next).await {
        Ok(v) => Ok(v),
        Err(e) => {
            crate::routes::push_log(ctx, err_event, json!({ "error": e }), &Value::Null);
            Err(err(500, "save failed"))
        }
    }
}

fn log(ctx: &Ctx, ev: &str, d: Value, actor: &Value) {
    crate::routes::push_log(ctx, ev, d, actor);
}

/// `String(v == null ? '' : v).slice(0, n)`.
fn clip(v: Option<&Value>, n: usize) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        x => utf16_prefix(&to_js_string(x), n),
    }
}

fn js_trim(s: &str) -> String {
    dvhub_config::js::trim(s).to_string()
}

/// `.replace(/[^a-zA-Z0-9_-]/g, '')`.
fn id_chars(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect()
}

/// `Date.now().toString(36)`.
fn base36(mut n: i64) -> String {
    if n <= 0 {
        return "0".into();
    }
    let mut d = Vec::new();
    while n > 0 {
        d.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize]);
        n /= 36;
    }
    d.reverse();
    String::from_utf8(d).unwrap_or_default()
}

fn query(req: &Request, k: &str) -> Option<String> {
    let q = req.uri().query()?;
    url_query_get(q, k)
}

/// `url.searchParams.get(k)` (erster Treffer, `+` = Leerzeichen, Prozent-Dekodierung).
fn url_query_get(q: &str, k: &str) -> Option<String> {
    for part in q.split('&') {
        let (a, b) = part.split_once('=').unwrap_or((part, ""));
        let dec = |s: &str| {
            let s = s.replace('+', " ");
            dvhub_core::statik::decode_uri_component(&s).unwrap_or(s)
        };
        if dec(a) == k {
            return Some(dec(b));
        }
    }
    None
}

/// `parseInt(x, 10)` → `Some(n)` oder `None` (NaN).
fn parse_int(s: Option<&str>) -> Option<i64> {
    let t = dvhub_config::js::trim(s?);
    let (neg, rest) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let n: i64 = digits.parse().unwrap_or(i64::MAX);
    Some(if neg { -n } else { n })
}

// ── Status / Anwesenheit ──────────────────────────────────────────────────────────────────────────────────────

async fn status(_req: Request, ctx: Ctx) -> Response {
    let sh = shared(&ctx);
    let mut o = Map::new();
    o.insert("ok".into(), json!(true));
    if let Value::Object(m) = family_status(&ctx, &sh).await {
        o.extend(m);
    }
    let is_day = ctx.state.get(Slice::IsDay);
    o.insert("isDay".into(), (*is_day).clone());
    ok_json(Value::Object(o))
}

async fn presence_get(_req: Request, ctx: Ctx) -> Response {
    let mut o = Map::new();
    o.insert("ok".into(), json!(true));
    if let Value::Object(m) = shared(&ctx).family.presence() {
        o.extend(m);
    }
    ok_json(Value::Object(o))
}

async fn presence_post(req: Request, ctx: Ctx) -> Response {
    let (b, _) = body!(req, "invalid json");
    let detected = b.get("detected") == Some(&Value::Bool(true));
    let source = b.get("source").and_then(Value::as_str);
    shared(&ctx).family.set_presence(detected, Some(source.unwrap_or("unknown")), ctx.clock.now_ms());
    ok_json(json!({ "ok": true }))
}

// ── Einstellungen ─────────────────────────────────────────────────────────────────────────────────────────────

async fn settings(req: Request, ctx: Ctx) -> Response {
    let (b, actor) = body!(req, "invalid json");
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(settings_locked(ctx, b, actor)).await
}

async fn settings_locked(ctx: Ctx, b: Value, actor: Value) -> Response {
    let saver = b.get("screensaver").filter(|v| truthy(Some(v)) && (v.is_object() || v.is_array())).cloned();
    let wx = b.get("weather").filter(|v| truthy(Some(v)) && (v.is_object() || v.is_array())).cloned();
    if saver.is_none() && wx.is_none() {
        return err(400, "screensaver or weather object required");
    }
    let mut next = raw_cfg(&ctx);
    let fam = obj_at(&mut next, "family");
    if let Some(s) = &saver {
        let t = to_number(s.get("defaultTimeoutSec"));
        if !t.is_finite() || !(30.0..=7200.0).contains(&t) {
            return err(400, "defaultTimeoutSec must be 30..7200");
        }
        let mut ss = fam.get("screensaver").filter(|v| truthy(Some(v))).and_then(Value::as_object).cloned().unwrap_or_default();
        ss.insert("enabled".into(), json!(s.get("enabled") != Some(&Value::Bool(false))));
        ss.insert("defaultTimeoutSec".into(), num(crate::family::js_round(t)));
        fam.insert("screensaver".into(), Value::Object(ss));
    }
    if let Some(w) = &wx {
        let pick =
            |k: &str, allowed: &[&str], d: &str| w.get(k).and_then(Value::as_str).filter(|x| allowed.contains(x)).unwrap_or(d).to_string();
        let detail = pick("detail", &["compact", "normal", "detailed"], "normal");
        let size = pick("size", &["sm", "md", "lg"], "md");
        let mut ww = fam.get("weather").filter(|v| truthy(Some(v))).and_then(Value::as_object).cloned().unwrap_or_default();
        ww.insert("detail".into(), json!(detail));
        ww.insert("size".into(), json!(size));
        fam.insert("weather".into(), Value::Object(ww));
    }
    let fam_v = Value::Object(fam.clone());
    if let Err(r) = save(&ctx, next, "family_settings_save_error").await {
        return r;
    }
    let mut d = Map::new();
    if saver.is_some() {
        d.insert("enabled".into(), fam_v["screensaver"]["enabled"].clone());
        d.insert("defaultTimeoutSec".into(), fam_v["screensaver"]["defaultTimeoutSec"].clone());
    }
    if wx.is_some() {
        d.insert("weatherDetail".into(), fam_v["weather"]["detail"].clone());
        d.insert("weatherSize".into(), fam_v["weather"]["size"].clone());
    }
    log(&ctx, "family_settings_saved", Value::Object(d), &actor);
    let or_null = |k: &str| fam_v.get(k).filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
    ok_json(json!({ "ok": true, "screensaver": or_null("screensaver"), "weather": or_null("weather") }))
}

// ── Wallbox / Geräte ──────────────────────────────────────────────────────────────────────────────────────────

fn with_ok_false(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.insert("ok".into(), json!(false));
    }
    v
}

async fn evcc_mode(req: Request, ctx: Ctx) -> Response {
    let (b, actor) = body!(req, "invalid json");
    let svc = app_services(&ctx);
    let loadpoint = num(to_number(b.get("loadpoint")));
    let mode = if truthy(b.get("mode")) { to_js_string(b.get("mode")) } else { String::new() };
    // Ladepunkt eines weiteren Autos (nur 1.1): Stopp und Aufheben gehen an dessen Brücke, nie an das erste Auto.
    let bridge = ctx.ports.evcc_bridge.get();
    let other = Some(to_number(b.get("loadpoint"))).filter(|l| l.fract() == 0.0 && *l >= 1.0).map(|l| l as i64);
    let other = other.filter(|l| bridge.has_extra_car(*l));
    if mode == "off" && svc.ev_bridge() {
        let out = match other {
            Some(lp) => bridge.set_stop_at(lp).await,
            None => svc.ev_set_stop().await,
        };
        if !truthy(out.get("ok")) {
            return json(StatusCode::BAD_REQUEST, &out);
        }
        if truthy(out.get("error")) {
            return json(StatusCode::BAD_REQUEST, &with_ok_false(out));
        }
        log(&ctx, "family_evcc_mode", json!({ "loadpoint": loadpoint, "mode": mode, "via": "ev_stop" }), &actor);
        let pick = |k: &str| out.get(k).filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
        return ok_json(json!({ "ok": true, "mode": "off", "stop": true, "override": pick("override"), "result": pick("result") }));
    }
    let stopped = match other {
        Some(lp) => Some(bridge.get_override_at(lp)),
        None => svc.ev_override(),
    };
    if stopped.is_some_and(|o| o.get("kind") == Some(&json!("stop"))) {
        let ended = match other {
            Some(lp) => bridge.clear_override_at(lp).await,
            None => svc.ev_clear_override().await,
        };
        if !truthy(ended.get("ok")) {
            return json(StatusCode::CONFLICT, &ended);
        }
    }
    let Some(result) = svc.wallbox_set_mode(&mode, loadpoint.clone()).await else { return err(503, "wallbox not available") };
    if result.get("ok") != Some(&Value::Bool(true)) {
        let conflict =
            matches!(result.get("error").and_then(Value::as_str), Some("emergency_stop_active" | "power_limit_active" | "limits_unknown"));
        let body = if truthy(Some(&result)) { result } else { json!({ "ok": false, "error": "mode set failed" }) };
        return json(if conflict { StatusCode::CONFLICT } else { StatusCode::BAD_REQUEST }, &body);
    }
    log(&ctx, "family_evcc_mode", json!({ "loadpoint": loadpoint, "mode": mode }), &actor);
    ok_json(result)
}

async fn device_output(req: Request, ctx: Ctx) -> Response {
    let (b, actor) = body!(req, "invalid json");
    let svc = app_services(&ctx);
    let id = utf16_prefix(&if truthy(b.get("id")) { to_js_string(b.get("id")) } else { String::new() }, 64);
    let on = matches!(b.get("on"), Some(Value::Bool(true))) || b.get("on") == Some(&json!("true"));
    // Node: erst Dienst (503), dann Kennung (400).
    if svc.devices().is_none() {
        return err(503, "device_service_unavailable");
    }
    if id.is_empty() {
        return err(400, "device_id_required");
    }
    let Some(result) = svc.device_output(&id, on).await else { return err(503, "device_service_unavailable") };
    if result.get("ok") != Some(&Value::Bool(true)) {
        let st = if result.get("error") == Some(&json!("emergency_stop_active")) { StatusCode::CONFLICT } else { StatusCode::BAD_REQUEST };
        let body = if truthy(Some(&result)) { result } else { json!({ "ok": false, "error": "toggle_failed" }) };
        return json(st, &body);
    }
    log(
        &ctx,
        "family_device_output",
        json!({ "id": id, "on": on, "output": result.get("output").cloned().unwrap_or(Value::Null) }),
        &actor,
    );
    ok_json(result)
}

// ── MQTT-Kacheln ──────────────────────────────────────────────────────────────────────────────────────────────

/// `FAMILY_TILE_ICON_ALLOWLIST` (wortgleich `MTE_EMOJIS` in `public/integrations.js`).
pub const TILE_ICONS: [&str; 48] = [
    "⚡", "🔋", "☀️", "🔌", "💡", "🏠", "🌡️", "🪫", "💧", "🔥", "❄️", "💨", "🌬️", "☁️", "🌧️", "🌀", "🪭", "🔆", "🕯️", "🌫️", "🌪️", "🫧",
    "♻️", "🧯", "🛋️", "🛏️", "🚪", "🚿", "🍳", "🧺", "🪟", "🛁", "🚰", "🚽", "☕", "🍽️", "🧊", "🧴", "🔔", "🪥", "🚗", "📡", "🖥️", "📺",
    "🔊", "🌿", "🐾", "💻",
];
/// `FAMILY_TILE_COLOR_ALLOWLIST` (Groß-/Kleinschreibung genau).
pub const TILE_COLORS: [&str; 8] = ["#F7B731", "#26de81", "#4b7bec", "#22d3ee", "#a55eea", "#fd9644", "#ff6b6b", "#78909c"];

/// Kachel-Liste normalisieren (Node `POST /api/family/mqtt-tiles`); `now` für erzeugte Kennungen.
pub fn normalize_tiles(raw: &[Value], now: i64) -> Vec<Value> {
    let mut tiles: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for r in raw {
        if !truthy(Some(r)) || !(r.is_object() || r.is_array()) {
            continue;
        }
        let topic = js_trim(&clip(r.get("topic"), 256));
        if topic.is_empty() {
            continue;
        }
        let mut id = id_chars(&js_trim(&clip(r.get("id"), 64)));
        if id.is_empty() || seen.contains(&id) {
            id = format!("t{}{}", base36(now), tiles.len());
        }
        seen.push(id.clone());
        let label = js_trim(&clip(r.get("label"), 80));
        let mut t = Map::new();
        t.insert("id".into(), json!(id));
        t.insert("label".into(), json!(if label.is_empty() { topic.clone() } else { label }));
        t.insert("topic".into(), json!(topic));
        let field = js_trim(&clip(r.get("field"), 80));
        let unit = js_trim(&clip(r.get("unit"), 16));
        if !field.is_empty() {
            t.insert("field".into(), json!(field));
        }
        if !unit.is_empty() {
            t.insert("unit".into(), json!(unit));
        }
        let icon = js_trim(&clip(r.get("icon"), 16));
        let color = js_trim(&clip(r.get("color"), 9));
        if !icon.is_empty() && TILE_ICONS.contains(&icon.as_str()) {
            t.insert("icon".into(), json!(icon));
        }
        if !color.is_empty() && TILE_COLORS.contains(&color.as_str()) {
            t.insert("color".into(), json!(color));
        }
        if r.get("enabled") == Some(&Value::Bool(false)) {
            t.insert("enabled".into(), json!(false));
        }
        tiles.push(Value::Object(t));
    }
    tiles
}

async fn tiles_get(_req: Request, ctx: Ctx) -> Response {
    let raw = raw_cfg(&ctx);
    let tiles = raw.get("family").and_then(|f| f.get("mqttTiles")).filter(|t| t.is_array()).cloned().unwrap_or(json!([]));
    ok_json(json!({ "ok": true, "tiles": tiles }))
}

async fn tiles_post(req: Request, ctx: Ctx) -> Response {
    let (b, actor) = body!(req, "invalid json");
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(tiles_post_locked(ctx, b, actor)).await
}

async fn tiles_post_locked(ctx: Ctx, b: Value, actor: Value) -> Response {
    let Some(arr) = b.get("tiles").and_then(Value::as_array) else { return err(400, "tiles array required") };
    if arr.len() > 50 {
        return err(400, "too_many_tiles");
    }
    let tiles = normalize_tiles(arr, ctx.clock.now_ms());
    let mut next = raw_cfg(&ctx);
    obj_at(&mut next, "family").insert("mqttTiles".into(), Value::Array(tiles.clone()));
    if let Err(r) = save(&ctx, next, "family_mqtt_tiles_save_error").await {
        return r;
    }
    log(&ctx, "family_mqtt_tiles_saved", json!({ "count": tiles.len() }), &actor);
    let sh = shared(&ctx);
    sh.tiles.subscribe_all(&ctx.ports.mqtt_hub.get(), Some(sink_getter(&ctx)));
    ok_json(json!({ "ok": true, "tiles": tiles }))
}

// ── Verläufe ──────────────────────────────────────────────────────────────────────────────────────────────────

fn store_missing(ctx: &Ctx) -> Option<Response> {
    (!ctx.ports.telemetry_query.get().available()).then(|| err(503, "telemetry store not available"))
}

async fn query_series(ctx: &Ctx, keys: &[&str], start: i64, end: i64) -> Result<Vec<Value>, String> {
    let keys: Vec<String> = keys.iter().map(|k| (*k).to_string()).collect();
    ctx.ports
        .telemetry_query
        .get()
        .query_series(&keys, &crate::jsdate::iso(start), &crate::jsdate::iso(end), Some(900), None)
        .await
        .map_err(|e| e.to_string())
}

async fn tile_history(req: Request, ctx: Ctx) -> Response {
    if let Some(r) = store_missing(&ctx) {
        return r;
    }
    let id = id_chars(&utf16_prefix(&query(&req, "id").unwrap_or_default(), 64));
    if id.is_empty() {
        return err(400, "missing id");
    }
    let raw = raw_cfg(&ctx);
    let known = raw
        .get("family")
        .and_then(|f| f.get("mqttTiles"))
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|t| t.get("id").and_then(Value::as_str) == Some(id.as_str())));
    if !known {
        return err(404, "unknown tile");
    }
    let (y, m, d, ..) = local_parts(ctx.clock.now_ms());
    let start = local_midnight(y, m, d);
    let end = start + 86_400_000;
    match query_series(&ctx, &[&format!("mqtt_tile_{id}")], start, end).await {
        Ok(rows) => {
            ok_json(json!({ "ok": true, "id": id, "start": crate::jsdate::iso(start), "end": crate::jsdate::iso(end), "data": rows }))
        }
        Err(e) => {
            log(&ctx, "family_tile_history_error", json!({ "id": id, "error": e }), &Value::Null);
            json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e }))
        }
    }
}

fn days_param(req: &Request) -> i64 {
    parse_int(query(req, "days").as_deref()).map_or(7, |d| d.clamp(1, 31))
}

/// Fenster `[ende − tage, Ortsmitternacht morgen)` (Node `new Date(y, m, d + 1)`).
fn day_window(now: i64, days: i64) -> (i64, i64) {
    let (y, m, d, ..) = local_parts(now);
    let today = dvhub_types::tz::days_from_civil(y, m, d) + 1;
    let (y2, m2, d2) = dvhub_types::tz::civil_from_days(today);
    let end = local_midnight(y2, m2, d2);
    (end - days * 86_400_000, end)
}

async fn tesla_history(req: Request, ctx: Ctx) -> Response {
    if let Some(r) = store_missing(&ctx) {
        return r;
    }
    let days = days_param(&req);
    let (start, end) = day_window(ctx.clock.now_ms(), days);
    match query_series(&ctx, &["tesla_charger_power", "tesla_battery_level"], start, end).await {
        Ok(rows) => {
            ok_json(json!({ "ok": true, "days": days, "start": crate::jsdate::iso(start), "end": crate::jsdate::iso(end), "data": rows }))
        }
        Err(e) => {
            log(&ctx, "family_tesla_history_error", json!({ "error": e }), &Value::Null);
            json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e }))
        }
    }
}

/// Ladevorgänge aus `tesla_charger_power` (kW) und `tesla_battery_level` (Node `GET /api/family/tesla-sessions`).
pub fn tesla_sessions_from_rows(rows: &[Value]) -> Vec<Value> {
    const GAP: i64 = 30 * 60 * 1000;
    let fin = |r: &Value| r.get("value").and_then(Value::as_f64).filter(|v| v.is_finite());
    let power: Vec<(Option<i64>, f64)> = rows
        .iter()
        .filter(|r| r.get("key") == Some(&json!("tesla_charger_power")))
        .filter_map(|r| fin(r).map(|v| (crate::family::date_ms(r.get("ts")), v * 1000.0)))
        .collect();
    let soc: Vec<(Option<i64>, f64)> = rows
        .iter()
        .filter(|r| r.get("key") == Some(&json!("tesla_battery_level")))
        .filter_map(|r| fin(r).map(|v| (crate::family::date_ms(r.get("ts")), v)))
        .collect();
    struct S {
        start: i64,
        last: i64,
        samples: Vec<(i64, f64)>,
        peak: f64,
    }
    let mut sessions: Vec<S> = Vec::new();
    let mut cur: Option<S> = None;
    for (ts, w) in power {
        let Some(ts) = ts else { continue };
        if w >= 100.0 {
            match &mut cur {
                Some(c) if ts - c.last <= GAP => {
                    c.samples.push((ts, w));
                    c.last = ts;
                    if w > c.peak {
                        c.peak = w;
                    }
                }
                _ => {
                    if let Some(c) = cur.take() {
                        sessions.push(c);
                    }
                    cur = Some(S { start: ts, last: ts, samples: vec![(ts, w)], peak: w });
                }
            }
        } else if cur.as_ref().is_some_and(|c| ts - c.last > GAP) {
            sessions.extend(cur.take());
        }
    }
    sessions.extend(cur);
    let soc_at = |t: i64, before: bool| -> Value {
        if soc.is_empty() {
            return Value::Null;
        }
        if before {
            let mut last = Value::Null;
            for (st, v) in &soc {
                // NaN-Zeit: `st <= t` falsch → Abbruch wie Node.
                match st {
                    Some(st) if *st <= t => last = num(*v),
                    _ => break,
                }
            }
            return last;
        }
        soc.iter().find(|(st, _)| st.is_some_and(|s| s >= t)).map_or(Value::Null, |(_, v)| num(*v))
    };
    let r = crate::family::js_round;
    sessions
        .iter()
        .rev()
        .map(|s| {
            let mut wh = 0.0;
            for i in 1..s.samples.len() {
                let dt = (s.samples[i].0 - s.samples[i - 1].0) as f64 / 3_600_000.0;
                wh += (s.samples[i].1 + s.samples[i - 1].1) / 2.0 * dt;
            }
            let avg = s.samples.iter().map(|x| x.1).sum::<f64>() / s.samples.len() as f64;
            let kwh: f64 = crate::family::to_fixed(wh / 1000.0, 2).parse().unwrap_or(0.0);
            json!({
                "startTs": crate::jsdate::iso(s.start), "endTs": crate::jsdate::iso(s.last),
                "durationMin": num(r((s.last - s.start) as f64 / 60000.0)), "energyKwh": num(kwh),
                "peakPowerW": num(r(s.peak)), "avgPowerW": num(r(avg)),
                "socStartPct": soc_at(s.start, true), "socEndPct": soc_at(s.last, false), "sampleCount": s.samples.len(),
            })
        })
        .collect()
}

async fn tesla_sessions(req: Request, ctx: Ctx) -> Response {
    if let Some(r) = store_missing(&ctx) {
        return r;
    }
    let days = days_param(&req);
    let (start, end) = day_window(ctx.clock.now_ms(), days);
    match query_series(&ctx, &["tesla_charger_power", "tesla_battery_level"], start, end).await {
        Ok(rows) => ok_json(json!({ "ok": true, "days": days, "sessions": tesla_sessions_from_rows(&rows) })),
        Err(e) => {
            log(&ctx, "family_tesla_sessions_error", json!({ "error": e }), &Value::Null);
            json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e }))
        }
    }
}

// ── Tesla / Shelly / MQTT-Broker (Integrationsseite) ──────────────────────────────────────────────────────────

fn finite_num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// Tesla-Teil zusammenführen (Node `POST /api/family/tesla-config`).
pub fn merge_tesla(cur: &Value, body: &Value) -> Value {
    let mut p = cur.as_object().filter(|_| truthy(Some(cur))).cloned().unwrap_or_default();
    if let Some(b) = body.get("enabled").filter(|v| v.is_boolean()) {
        p.insert("enabled".into(), b.clone());
    }
    if let Some(c) = finite_num(body.get("teslamateCarId")) {
        p.insert("teslamateCarId".into(), num(c.floor().clamp(1.0, 99.0)));
    }
    if let Some(s) = finite_num(body.get("snapshotIntervalSec")) {
        p.insert("snapshotIntervalSec".into(), num(s.floor().clamp(30.0, 3600.0)));
    }
    if let Some(n) = body.get("name").and_then(Value::as_str) {
        let t = js_trim(&utf16_prefix(n, 64));
        p.insert("name".into(), json!(if t.is_empty() { "Tesla".to_string() } else { t }));
    }
    if let Some(tp) = body.get("topicPrefix").and_then(Value::as_str) {
        let t: String = js_trim(tp).trim_start_matches('/').trim_end_matches('/').chars().filter(|c| *c != '+' && *c != '#').collect();
        if t.is_empty() {
            p.remove("topicPrefix");
        } else {
            p.insert("topicPrefix".into(), json!(utf16_prefix(&t, 128)));
        }
    }
    Value::Object(p)
}

async fn tesla_config(req: Request, ctx: Ctx) -> Response {
    let (b, actor) = body!(req, "invalid_json");
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(tesla_config_locked(ctx, b, actor)).await
}

async fn tesla_config_locked(ctx: Ctx, b: Value, actor: Value) -> Response {
    if !b.is_object() && !b.is_array() || b.is_null() {
        return err(400, "object_required");
    }
    let mut next = raw_cfg(&ctx);
    let integ = obj_at(&mut next, "integrations");
    let cur = integ.get("tesla").filter(|t| t.is_object()).cloned().unwrap_or(json!({}));
    let patch = merge_tesla(&cur, &b);
    integ.insert("tesla".into(), patch.clone());
    if let Err(r) = save(&ctx, next, "family_tesla_config_save_error").await {
        return r;
    }
    let mut d = Map::new();
    for (k, src) in [("enabled", "enabled"), ("carId", "teslamateCarId"), ("intervalSec", "snapshotIntervalSec")] {
        if let Some(v) = patch.get(src) {
            d.insert(k.into(), v.clone());
        }
    }
    log(&ctx, "family_tesla_config_saved", Value::Object(d), &actor);
    ok_json(json!({ "ok": true, "tesla": patch }))
}

async fn shelly_get(_req: Request, ctx: Ctx) -> Response {
    let cfg = ctx.config.effective();
    let list: Vec<Value> = cfg
        .get("devices")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|d| truthy(Some(d)) && d.get("adapter") == Some(&json!("shelly-http"))).cloned().collect())
        .unwrap_or_default();
    ok_json(json!({ "ok": true, "devices": list }))
}

/// `PRIVATE_IP_RE` aus `services/devices/adapters/shelly-http.js`.
pub fn private_host(h: &str) -> bool {
    if h == "localhost" || h == "127.0.0.1" {
        return true;
    }
    let parts: Vec<&str> = h.split('.').collect();
    if parts.len() != 4 || !parts.iter().all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    match (parts[0], parts[1]) {
        ("192", "168") | ("10", _) => true,
        ("172", b) => matches!(b.parse::<u32>(), Ok(16..=31)) && b.len() == 2,
        _ => false,
    }
}

/// Shelly-Liste prüfen und normalisieren → `Ok(cleaned)` oder `Err(details)`.
pub fn normalize_shelly(devices: &[Value], now: i64) -> Result<Vec<Value>, Vec<String>> {
    let mut cleaned: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut errors = Vec::new();
    for (i, raw) in devices.iter().enumerate() {
        if !truthy(Some(raw)) || !(raw.is_object() || raw.is_array()) {
            continue;
        }
        let or_ = |a: Option<&Value>, b: Option<&Value>| {
            if truthy(a) {
                to_js_string(a)
            } else if truthy(b) {
                to_js_string(b)
            } else {
                String::new()
            }
        };
        let name = utf16_prefix(&js_trim(&or_(raw.get("name"), None)), 80);
        let host = utf16_prefix(&js_trim(&or_(raw.get("shelly").and_then(|s| s.get("host")), raw.get("host"))), 128);
        let host_only = match host.rfind(':') {
            Some(p) if p + 1 < host.len() && host[p + 1..].bytes().all(|b| b.is_ascii_digit()) => host[..p].to_string(),
            _ => host.clone(),
        };
        let pv = raw.get("shelly").and_then(|s| s.get("pollIntervalSec")).filter(|v| truthy(Some(v))).or(raw.get("pollIntervalSec"));
        let poll = to_number(pv);
        if name.is_empty() {
            errors.push(format!("Zeile {}: Name fehlt", i + 1));
            continue;
        }
        if host.is_empty() {
            errors.push(format!("Zeile {}: Host fehlt", i + 1));
            continue;
        }
        if !private_host(&host_only) {
            errors.push(format!("Zeile {}: {host} ist keine private IP (SSRF-Schutz)", i + 1));
            continue;
        }
        let mut id = id_chars(&utf16_prefix(&js_trim(&or_(raw.get("id"), None)), 64));
        if id.is_empty() || seen.contains(&id) {
            id = format!("shelly_{}{}", base36(now), cleaned.len());
        }
        seen.push(id.clone());
        cleaned.push(json!({
            "id": id, "name": name, "adapter": "shelly-http", "enabled": raw.get("enabled") != Some(&Value::Bool(false)),
            "shelly": { "host": host, "pollIntervalSec": if poll.is_finite() { num(poll.floor().clamp(2.0, 3600.0)) } else { json!(10) } },
        }));
    }
    if errors.is_empty() { Ok(cleaned) } else { Err(errors) }
}

async fn shelly_post(req: Request, ctx: Ctx) -> Response {
    let (b, actor) = body!(req, "invalid_json");
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(shelly_post_locked(ctx, b, actor)).await
}

async fn shelly_post_locked(ctx: Ctx, b: Value, actor: Value) -> Response {
    let Some(arr) = b.get("devices").and_then(Value::as_array) else { return err(400, "devices_array_required") };
    if arr.len() > 50 {
        return err(400, "too_many_devices");
    }
    let cleaned = match normalize_shelly(arr, ctx.clock.now_ms()) {
        Ok(c) => c,
        Err(details) => {
            return json(StatusCode::UNPROCESSABLE_ENTITY, &json!({ "ok": false, "error": "validation_failed", "details": details }));
        }
    };
    let mut next = raw_cfg(&ctx);
    let existing: Vec<Value> = next.get("devices").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut devs: Vec<Value> =
        existing.into_iter().filter(|d| truthy(Some(d)) && d.get("adapter") != Some(&json!("shelly-http"))).collect();
    devs.extend(cleaned.iter().cloned());
    next["devices"] = Value::Array(devs);
    let result = match save(&ctx, next, "family_shelly_save_error").await {
        Ok(r) => r,
        Err(r) => return r,
    };
    let restart = truthy(result.get("restartRequired"));
    log(&ctx, "family_shelly_saved", json!({ "count": cleaned.len(), "restartRequired": restart }), &actor);
    ok_json(json!({ "ok": true, "devices": cleaned, "restartRequired": restart }))
}

// ── MQTT-Broker ───────────────────────────────────────────────────────────────────────────────────────────────

fn is_js_ws(c: char) -> bool {
    dvhub_config::js::is_js_space(c)
}

/// `mqtt`-Teil zusammenführen (Node `POST /api/family/mqtt-config`) → `Ok(patch)` oder `Err(fehlercode)`.
pub fn merge_mqtt(cur: &Value, b: &Value) -> Result<Value, &'static str> {
    let mut p = cur.as_object().filter(|_| truthy(Some(cur))).cloned().unwrap_or_default();
    if let Some(u) = b.get("brokerUrl").and_then(Value::as_str) {
        let t = dvhub_config::js::trim(u);
        if t.chars().any(|c| c == '\\' || is_js_ws(c) || (c as u32) < 0x20 || c as u32 == 0x7f) || utf16_len(t) > 256 {
            return Err("invalid_broker_url");
        }
        if !t.is_empty() && dvhub_core::wurl::parse(t).is_none() {
            return Err("invalid_broker_url");
        }
        if t.is_empty() {
            p.remove("brokerUrl");
        } else if !["mqtt://", "mqtts://"].iter().any(|p| t.get(..p.len()).is_some_and(|x| x.eq_ignore_ascii_case(p))) {
            return Err("invalid_broker_url_scheme");
        } else {
            p.insert("brokerUrl".into(), json!(utf16_prefix(t, 256)));
        }
    }
    if let Some(u) = b.get("username").and_then(Value::as_str) {
        let u = utf16_prefix(dvhub_config::js::trim(u), 128);
        if u.is_empty() {
            p.remove("username");
        } else {
            p.insert("username".into(), json!(u));
        }
    }
    if let Some(pw) = b.get("password").and_then(Value::as_str) {
        if pw.is_empty() {
            p.remove("password");
        } else if pw != "***" {
            p.insert("password".into(), json!(utf16_prefix(pw, 256)));
        }
    }
    let ensure_eb = |p: &mut Map<String, Value>, default: Value| {
        let ok = p.get("embeddedBroker").is_some_and(|v| truthy(Some(v)) && (v.is_object() || v.is_array()));
        if !ok {
            p.insert("embeddedBroker".into(), default);
        }
    };
    if let Some(e) = b.get("embedded").and_then(Value::as_bool) {
        ensure_eb(&mut p, json!({}));
        let eb = p.get_mut("embeddedBroker").and_then(Value::as_object_mut).expect("gesetzt");
        eb.insert("enabled".into(), json!(e));
        if !eb.get("port").and_then(Value::as_f64).is_some_and(f64::is_finite) {
            eb.insert("port".into(), json!(1883));
        }
    }
    if let Some(tp) = b.get("topicPrefix").and_then(Value::as_str) {
        let t: String = dvhub_config::js::trim(tp).chars().filter(|c| *c != '+' && *c != '#' && !is_js_ws(*c)).collect();
        let t = utf16_prefix(&t, 64);
        if t.is_empty() {
            p.remove("topicPrefix");
        } else {
            p.insert("topicPrefix".into(), json!(t));
        }
    }
    if let Some(e) = b.get("enabled").filter(|v| v.is_boolean()) {
        p.insert("enabled".into(), e.clone());
    }
    for (key, min, max, error) in [
        ("publishIntervalMs", 1000.0, 3_600_000.0, "invalid_publish_interval"),
        ("keepaliveSec", 5.0, 3600.0, "invalid_keepalive"),
        ("reconnectPeriodMs", 1000.0, 600_000.0, "invalid_reconnect_period"),
        ("connectTimeoutMs", 1000.0, 120_000.0, "invalid_connect_timeout"),
    ] {
        match b.get(key) {
            None | Some(Value::Null) => continue,
            Some(Value::String(s)) if s.is_empty() => continue,
            v => {
                let n = to_number(v);
                if !(n.is_finite() && n.fract() == 0.0) || n < min || n > max {
                    return Err(error);
                }
                p.insert(key.into(), num(n));
            }
        }
    }
    match b.get("embeddedPort") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.is_empty() => {}
        v => {
            let n = to_number(v);
            if !(n.is_finite() && n.fract() == 0.0) || !(1024.0..=65535.0).contains(&n) {
                return Err("invalid_embedded_port");
            }
            ensure_eb(&mut p, json!({ "enabled": false }));
            if let Some(eb) = p.get_mut("embeddedBroker").and_then(Value::as_object_mut) {
                eb.insert("port".into(), num(n));
            }
        }
    }
    if let Some(c) = b.get("clientId").and_then(Value::as_str) {
        let c = dvhub_config::js::trim(c);
        let valid = (1..=64).contains(&c.len()) && c.bytes().all(|x| x.is_ascii_alphanumeric() || b"_.:-".contains(&x));
        if !c.is_empty() && !valid {
            return Err("invalid_client_id");
        }
        if c.is_empty() {
            p.remove("clientId");
        } else {
            p.insert("clientId".into(), json!(c));
        }
    }
    if let Some(r) = b.get("rejectUnauthorized").filter(|v| v.is_boolean()) {
        p.insert("rejectUnauthorized".into(), r.clone());
    }
    Ok(Value::Object(p))
}

async fn mqtt_config(req: Request, ctx: Ctx) -> Response {
    let (b, actor) = body!(req, "invalid_json");
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(mqtt_config_locked(ctx, b, actor)).await
}

async fn mqtt_config_locked(ctx: Ctx, b: Value, actor: Value) -> Response {
    if !b.is_object() && !b.is_array() {
        return err(400, "object_required");
    }
    let current = raw_cfg(&ctx);
    let mut next = current.clone();
    let cur = next.get("mqtt").filter(|m| m.is_object()).cloned().unwrap_or(json!({}));
    let patch = match merge_mqtt(&cur, &b) {
        Ok(p) => p,
        Err(e) => return err(400, e),
    };
    next["mqtt"] = patch;
    let mut kept = Vec::new();
    if !b.get("username").is_some_and(Value::is_string) {
        kept.push("mqtt.username");
    }
    if !b.get("password").is_some_and(Value::is_string) || b.get("password") == Some(&json!("***")) {
        kept.push("mqtt.password");
    }
    let dropped = dvhub_core::config_redaction::drop_secrets_for_changed_targets(&mut next, &current, &kept);
    if !dropped.is_empty() {
        log(&ctx, "config_secret_dropped_target_changed", json!({ "paths": dropped }), &actor);
    }
    let patch = next["mqtt"].clone();
    let result = match save(&ctx, next, "family_mqtt_config_save_error").await {
        Ok(r) => r,
        Err(r) => return r,
    };
    let mut applied = false;
    let mut restart = truthy(result.get("restartRequired"));
    if b.get("applyNow") == Some(&Value::Bool(true)) {
        let hub = ctx.ports.mqtt_hub.get();
        let r = hub.action("restart").await;
        // Kein Hub eingesetzt = Node ohne `ctx.mqttHub.restart`: nichts anwenden, nichts melden.
        if r.get("error") == Some(&json!("mqtt_hub_unavailable")) {
        } else if r.get("ok") == Some(&Value::Bool(false)) {
            ctx.events.push(
                "mqtt_config_apply_error",
                json!({ "error": r.get("error").cloned().unwrap_or(Value::Null) }),
                dvhub_core::Severity::Warn,
            );
        } else {
            crate::mqtt_output::restart(&ctx);
            applied = true;
            restart = false;
        }
    }
    let bu = patch
        .get("brokerUrl")
        .filter(|v| truthy(Some(v)))
        .and_then(Value::as_str)
        .map_or(Value::Null, |s| json!(dvhub_core::config_redaction::redact_url_creds(s)));
    log(
        &ctx,
        "family_mqtt_config_saved",
        json!({ "enabled": patch.get("enabled") != Some(&Value::Bool(false)), "brokerUrl": bu,
            "embedded": patch.get("embeddedBroker").is_some_and(|e| truthy(e.get("enabled"))),
            "usernameSet": truthy(patch.get("username")), "passwordSet": truthy(patch.get("password")), "applied": applied, "restartRequired": restart }),
        &actor,
    );
    ok_json(
        json!({ "ok": true, "restartRequired": restart, "applied": applied, "mqtt": dvhub_core::config_redaction::mqtt_config_view(&patch) }),
    )
}

// ── Seite ─────────────────────────────────────────────────────────────────────────────────────────────────────

async fn page(_req: Request, ctx: Ctx) -> Response {
    dvhub_core::statik::serve(&ctx.paths.public_dir, "/family.html").await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hilfen() {
        assert_eq!(base36(1_796_738_400_000), "mxerni80");
        assert_eq!(parse_int(Some(" 12abc")), Some(12));
        assert_eq!(parse_int(Some("x")), None);
        assert_eq!(url_query_get("id=a%2Fb&x=1", "id").as_deref(), Some("a/b"));
        assert!(private_host("172.16.0.1") && private_host("10.1.2.3") && !private_host("172.32.0.1") && !private_host("8.8.8.8"));
        assert!(!private_host("192.168.1"));
    }
}

//! `/api/integrations/*` und `/api/integration/*` (Node `routes-api.js` @84694cce: `integrationState`, `loxoneLines`,
//! Kachel-Routen der Integrationsseite, Datenfluss) – Besitz `dvhub-api`.
//!
//! Konfig-Lesen/-Schreiben und alle Antwortformen sind hier. Lebende Zustände fremder Dienste (MQTT-Hub, TeslaMate,
//! Wallbox, EV-Planung, §14a, EEBUS, Geräte, PV-Strings, Tor-Abholung) kommen über [`crate::hooks::ServiceHooks`];
//! fehlt ein Dienst, antwortet die Route wie Node mit dessen `?.`-Rückfall.

use crate::config_routes::{list_manufacturer_profiles, save_and_apply};
use crate::dataflow::{DataflowInput, build_dataflow};
use crate::hooks::services;
use crate::integrations_health::tracker;
use crate::server_utils::{json, parse_body, push_log, query_param};
use crate::status::grid_direction;
use dvhub_config::js::{num, stringify, to_js_string, to_number, trim, truthy, utf16_prefix};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler, text};
use dvhub_core::state::Slice;
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};
use std::sync::Mutex;

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, h| RouteDef::new("P15", m, PathMatch::Exact(p), AuthClass::LanOrToken, h);
    vec![
        r(Method::GET, "/api/integration/evcc", handler(integration_evcc)).lan_group("integrations"),
        r(Method::GET, "/api/integration/home-assistant", handler(integration_home_assistant)).lan_group("integrations"),
        r(Method::GET, "/api/integration/loxone", handler(integration_loxone)).lan_group("integrations"),
        r(Method::GET, "/api/integrations/status", handler(status)),
        r(Method::GET, "/api/integrations/health", handler(health)).lan_group("integrations"),
        r(Method::GET, "/api/integrations/mqtt/topics", handler(mqtt_topics)).lan_group("integrations"),
        r(Method::GET, "/api/integrations/mqtt/status", handler(mqtt_status)).lan_group("integrations"),
        r(Method::POST, "/api/integrations/mqtt/action", handler(mqtt_action)),
        r(Method::GET, "/api/integrations/vrm", handler(vrm_get)),
        r(Method::POST, "/api/integrations/vrm", handler(vrm_post)),
        r(Method::GET, "/api/integrations/mid", handler(mid_get)),
        r(Method::POST, "/api/integrations/mid", handler(mid_post)),
        r(Method::GET, "/api/integrations/dataflow", handler(dataflow)).lan_group("integrations"),
        r(Method::GET, "/api/integrations/victron", handler(victron_get)),
        r(Method::POST, "/api/integrations/victron", handler(victron_post)),
        r(Method::GET, "/api/integrations/homeassistant", handler(ha_get)),
        r(Method::POST, "/api/integrations/homeassistant", handler(ha_post)),
        r(Method::GET, "/api/integrations/evcc", handler(evcc_get)),
        r(Method::POST, "/api/integrations/evcc", handler(evcc_post)),
    ]
}

// ── Hilfen ──────────────────────────────────────────────────────────────────────────────────────────────────────

use dvhub_types::jsvalue::dig as g;

/// `a || d`.
fn or(v: Option<&Value>, d: Value) -> Value {
    v.filter(|x| truthy(Some(x))).cloned().unwrap_or(d)
}

/// `a ?? d`.
fn nn(v: Option<&Value>, d: Value) -> Value {
    v.filter(|x| !x.is_null()).cloned().unwrap_or(d)
}

fn raw_cfg(ctx: &Ctx) -> Value {
    let v = ctx.config.current().raw_config.clone();
    if v.is_object() { v } else { json!({}) }
}

fn obj_mut<'a>(v: &'a mut Value, key: &str) -> &'a mut Map<String, Value> {
    if !v.get(key).is_some_and(Value::is_object) {
        v[key] = json!({});
    }
    v[key].as_object_mut().expect("eben gesetzt")
}

fn ok_true() -> Response {
    json(StatusCode::OK, &json!({ "ok": true }))
}

/// `parseBody` + `!body || typeof body !== 'object'` wie die Kachel-Routen (400 `invalid json` / `object required`).
async fn object_body(req: Request) -> Result<Value, Response> {
    match parse_body(req).await {
        Err(_) => Err(json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid json" }))),
        Ok(b) if b.is_object() || b.is_array() => Ok(b),
        Ok(_) => Err(json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "object required" }))),
    }
}

async fn save(ctx: &Ctx, next: Value, err_event: &str) -> Result<(), Response> {
    match save_and_apply(ctx, next, false).await {
        Ok(_) => Ok(()),
        Err(e) => {
            push_log(ctx, err_event, json!({ "error": e.message() }), None, None);
            if let crate::config_routes::SaveFailure::Invalid(body) = e {
                return Err(json(StatusCode::BAD_REQUEST, &body));
            }
            Err(json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": "save failed" })))
        }
    }
}

/// Node `String(v == null ? '' : v).trim().slice(0, n)`.
fn clip_trim(v: Option<&Value>, n: usize) -> String {
    let s = if dvhub_config::js::nullish(v) { String::new() } else { to_js_string(v) };
    utf16_prefix(trim(&s), n)
}

/// Node `String(v == null ? '' : v).slice(0, n)`.
fn clip(v: Option<&Value>, n: usize) -> String {
    let s = if dvhub_config::js::nullish(v) { String::new() } else { to_js_string(v) };
    utf16_prefix(&s, n)
}

/// `Number.isFinite(Number(v)) ? Number(v) : d`.
fn fin(v: Option<&Value>, d: f64) -> f64 {
    let n = to_number(v);
    if n.is_finite() { n } else { d }
}

fn heartbeat_sec(snap: Option<&Value>, now: i64) -> Value {
    let Some(at) = snap.and_then(|s| s.get("lastSampleAt")).and_then(Value::as_str).and_then(crate::server_utils::parse_iso_ms) else {
        return Value::Null;
    };
    let age = now - at;
    if age >= 0 { num(((age as f64 / 1000.0) + 0.5).floor()) } else { Value::Null }
}

fn manufacturer_choice(ctx: &Ctx, body: &Value) -> Option<String> {
    let m = body.get("manufacturer").and_then(Value::as_str).filter(|s| !trim(s).is_empty())?;
    let wanted: String =
        trim(m).to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-').collect();
    if wanted.is_empty() {
        return None;
    }
    let known = list_manufacturer_profiles(ctx).iter().any(|x| x.get("value").and_then(Value::as_str) == Some(wanted.as_str()));
    (known || wanted == "victron").then_some(wanted)
}

// ── integrationState / Loxone ───────────────────────────────────────────────────────────────────────────────────

/// Rückfall ohne Abholsenke: nichts geht hinaus (`gate_error`, wie Node, wenn das Tor nicht befragbar ist).
fn pickup_fallback(state: &Map<String, Value>) -> Value {
    let active = g(&Value::Object(state.clone()), &["schedule", "active"]).cloned().unwrap_or(Value::Null);
    let nulled = match active {
        Value::Object(m) => Value::Object(m.into_iter().map(|(k, _)| (k, Value::Null)).collect()),
        other => other,
    };
    json!({
        "suspended": "gate_error", "gridLimitSuspended": "gate_error", "dvSignalSuspended": "gate_error",
        "control": { "suspended": "gate_error" }, "gridLimit": null,
        "flat": { "dvhub_control_suspended": "gate_error" },
        "scheduleActive": nulled,
        "dv": { "dvControlValue": null, "forcedOff": null, "suspended": "gate_error" }
    })
}

fn hand_out(ctx: &Ctx, state: &Map<String, Value>) -> Value {
    services().pickup(ctx.clock.now_ms()).unwrap_or_else(|| pickup_fallback(state))
}

fn put_defined(m: &mut Map<String, Value>, k: &str, v: Option<&Value>) {
    // JSON.stringify lässt `undefined` weg.
    if let Some(v) = v {
        m.insert(k.into(), v.clone());
    }
}

/// Node `integrationState()`.
pub async fn integration_state(ctx: &Ctx) -> Map<String, Value> {
    let mut section_errors = Vec::new();
    let forecast = match services().forecast_response().await {
        Ok(v) => v,
        Err(e) => {
            section_errors.push(json!({ "section": "forecast", "error": e }));
            push_log(ctx, "integration_state_forecast_error", json!({ "error": e }), None, None);
            Value::Null
        }
    };
    let cfg = ctx.config.effective();
    let state = ctx.state.status_map();
    let h = hand_out(ctx, &state);
    let dv = h.get("dv").cloned().unwrap_or(json!({}));
    let meter = state.get("meter").cloned().unwrap_or(json!({}));
    let victron = state.get("victron").cloned().unwrap_or(json!({}));
    let mut base = Map::new();
    base.insert("timestamp".into(), ctx.clock.now_ms().into());
    put_defined(&mut base, "dvControlValue", dv.get("dvControlValue"));
    put_defined(&mut base, "forcedOff", dv.get("forcedOff"));
    put_defined(&mut base, "gridTotalW", meter.get("grid_total_w"));
    base.insert("gridDirection".into(), grid_direction(meter.get("grid_total_w"), cfg.get("gridPositiveMeans"))["mode"].clone());
    for k in ["gridSetpointW", "minSocPct", "soc", "batteryPowerW", "pvTotalW"] {
        put_defined(&mut base, k, victron.get(k));
    }
    put_defined(&mut base, "scheduleActive", h.get("scheduleActive"));
    base.insert("costs".into(), state.get(Slice::Costs.key()).cloned().unwrap_or(Value::Null));
    base.insert("userEnergyPricing".into(), state.get(Slice::UserEnergyPricing.key()).cloned().unwrap_or(Value::Null));
    if let Some(Value::Object(flat)) = h.get("flat") {
        for (k, v) in flat {
            base.insert(k.clone(), v.clone());
        }
    }
    if truthy(Some(&forecast)) {
        let sum = |slots: Option<&Value>, dur: f64| -> f64 {
            slots
                .and_then(Value::as_array)
                .map_or(0.0, |a| a.iter().map(|s| (or(s.get("powerW"), json!(0)).as_f64().unwrap_or(0.0) * dur) / 1000.0).sum())
        };
        let pv_dur = if g(&forecast, &["pv", "resolution"]).and_then(Value::as_str) == Some("15min") { 0.25 } else { 1.0 };
        let load_dur = if g(&forecast, &["load", "resolution"]).and_then(Value::as_str) == Some("1h") { 1.0 } else { 0.25 };
        let r2 = |x: f64| num(((x * 100.0) + 0.5).floor() / 100.0);
        base.insert(
            "dvhub_forecast".into(),
            json!({
                "pvTodayKwh": r2(sum(g(&forecast, &["pv", "slots"]), pv_dur)),
                "loadTodayKwh": r2(sum(g(&forecast, &["load", "slots"]), load_dur)),
                "pvModel": or(g(&forecast, &["meta", "pvModel"]), Value::Null),
                "generatedAt": or(g(&forecast, &["meta", "generatedAt"]), Value::Null)
            }),
        );
    }
    if let Some(o) = services().optimizer_status().filter(|v| truthy(Some(v))) {
        base.insert(
            "dvhub_optimizer".into(),
            json!({
                "enabled": nn(o.get("enabled"), json!(false)),
                "source": or(o.get("source"), Value::Null),
                "lastRunAt": or(o.get("lastRunAt"), Value::Null),
                "rulesCount": nn(o.get("rulesCount"), json!(0)),
                "error": or(o.get("error"), Value::Null)
            }),
        );
    }
    if let Some(Value::Object(t)) = services().teslamate().and_then(|t| t.get("state").cloned())
        && t.values().any(|v| !v.is_null())
    {
        base.insert("dvhub_tesla".into(), Value::Object(t));
    }
    if !section_errors.is_empty() {
        base.insert("dvhub_errors".into(), section_errors.into());
    }
    base
}

/// Node `loxoneLines(s)`: Zeitstempel, `dvhub_control_*`, einfache Werte, JSON-Blöcke.
pub fn loxone_lines(s: &Map<String, Value>) -> Vec<String> {
    let is_block = |v: &Value| v.is_object() || v.is_array();
    let is_control = |k: &str| k.starts_with("dvhub_control_");
    let mut ordered: Vec<(&String, &Value)> = Vec::new();
    ordered.extend(s.iter().filter(|(k, _)| *k == "timestamp"));
    ordered.extend(s.iter().filter(|(k, _)| is_control(k)));
    ordered.extend(s.iter().filter(|(k, v)| *k != "timestamp" && !is_control(k) && !is_block(v)));
    ordered.extend(s.iter().filter(|(k, v)| !is_control(k) && is_block(v)));
    ordered.into_iter().map(|(k, v)| format!("{k}={}", if is_block(v) { stringify(Some(v)) } else { to_js_string(Some(v)) })).collect()
}

async fn integration_evcc(_req: Request, _ctx: Ctx) -> Response {
    let st = services()
        .evcc_status()
        .filter(|v| truthy(Some(v)))
        .unwrap_or_else(|| json!({ "enabled": false, "error": "evcc integration not initialised" }));
    json(StatusCode::OK, &st)
}

async fn integration_home_assistant(_req: Request, ctx: Ctx) -> Response {
    json(StatusCode::OK, &Value::Object(integration_state(&ctx).await))
}

async fn integration_loxone(_req: Request, ctx: Ctx) -> Response {
    text(StatusCode::OK, loxone_lines(&integration_state(&ctx).await).join("\n"))
}

/// Liegt in `dvhub_core::config_redaction`.
pub use dvhub_core::config_redaction::mqtt_config_view;

/// `redactUrlCreds` für einen Wert (Strings, sonst unverändert).
fn redact_url(v: &Value) -> Value {
    match v {
        Value::String(s) => crate::config_redaction::redact_url_creds(s).into(),
        other => other.clone(),
    }
}

/// `redactHostCreds` für einen Wert (Strings, sonst unverändert).
fn redact_host(v: &Value) -> Value {
    match v {
        Value::String(s) => crate::config_redaction::redact_host_creds(s).into(),
        other => other.clone(),
    }
}

/// Kommt ein geschwärzter Wert unverändert zurück (Oberfläche), gilt der gespeicherte.
fn keep_if_redacted(incoming: String, current: Option<&Value>) -> String {
    match current.and_then(Value::as_str) {
        Some(c) if crate::config_redaction::looks_url_redacted(&incoming) => c.to_string(),
        _ => incoming,
    }
}

// ── Status der Integrationsseite ────────────────────────────────────────────────────────────────────────────────

fn broker_of(mqtt: &Value) -> Value {
    mqtt.get("brokerUrl").filter(|v| truthy(Some(v))).map_or(Value::from("embedded"), redact_url)
}

/// Node `pvnodePlanFor(plan).nowcast`.
fn pvnode_nowcast(plan: Option<&Value>) -> bool {
    matches!(plan.and_then(Value::as_str).map(str::to_lowercase).as_deref(), Some("plus" | "enterprise"))
}

fn eebus_view(st: Option<Value>) -> Value {
    let st = st.filter(|v| truthy(Some(v))).unwrap_or_else(|| json!({ "enabled": false }));
    let trusted = st.get("trusted").and_then(Value::as_array).cloned().unwrap_or_default();
    let grid = trusted.iter().find(|t| t.get("role").and_then(Value::as_str) == Some("grid"));
    let status = st.get("status").and_then(Value::as_str);
    let status_label = match status {
        Some("disabled") => Some("aus"),
        Some("not_installed") => Some("nicht installiert"),
        Some("starting") => Some("startet"),
        Some("running") => Some("läuft"),
        Some("restarting") => Some("Neustart"),
        Some("error") => Some("Fehler"),
        Some("stopped") => Some("gestoppt"),
        _ => None,
    };
    let state_label = match g(&st, &["grid", "lpc", "state"]).and_then(Value::as_str) {
        Some("disabled") => Some("—"),
        Some("init") => Some("Start"),
        Some("unlimited_controlled") => Some("frei"),
        Some("limited") => Some("begrenzt"),
        Some("failsafe") => Some("Failsafe"),
        Some("unlimited_autonomous") => Some("frei (autonom)"),
        _ => None,
    };
    json!({
        "enabled": st.get("enabled") == Some(&Value::Bool(true)),
        "status": or(st.get("status"), json!("disabled")),
        "statusLabel": status_label.map_or_else(|| or(st.get("status"), json!("—")), Value::from),
        "gridPeer": grid.is_some(),
        "gridConnected": grid.and_then(|x| x.get("connected")) == Some(&Value::Bool(true)),
        "gridStateLabel": state_label,
        "devices": trusted.iter().filter(|t| t.get("role").and_then(Value::as_str) == Some("device")).count()
    })
}

/// Node-Nutzlast von `GET /api/integrations/status`.
pub fn integrations_status_payload(ctx: &Ctx) -> Value {
    let cfg = ctx.config.effective();
    let plant = crate::config_routes::plant(ctx);
    let hooks = services();
    let mqtt = cfg.get("mqtt").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    let health = tracker().snapshot(ctx.clock.now_ms());
    let fw = |k: &str| health.get(k).and_then(|s| s.get("firmware")).filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
    let topic_count = num(hooks.mqtt_topic_count());
    let tesla = hooks.teslamate();
    let tc = g(&cfg, &["integrations", "tesla"]).cloned().unwrap_or(json!({}));
    let opt = cfg.get("optimizer").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    let primary = or(opt.get("primarySource"), json!("internal"));
    let eos_enabled = g(&opt, &["eosProxy", "enabled"]) == Some(&Value::Bool(true));
    let price_outlook = hooks.price_outlook_current().filter(|v| truthy(Some(v))).map_or(Value::Null, |c| {
        json!({ "status": c.get("status").cloned().unwrap_or(Value::Null), "reason": nn(c.get("reason"), Value::Null), "issuedAt": nn(c.get("issuedAt"), Value::Null), "unavailableSince": nn(c.get("unavailableSince"), Value::Null) })
    });
    let devices: Vec<Value> = hooks.lookup("devices").and_then(|v| v.as_array().cloned()).unwrap_or_default();
    let es = hooks.evcc_status().filter(|v| truthy(Some(v))).unwrap_or(json!({}));
    let lps = es.get("loadpoints").and_then(Value::as_array).map_or(0, Vec::len);
    let charger = hooks.lookup("charger").filter(|c| truthy(c.get("raw"))).map_or(Value::Null, |c| {
        let fresh = c.get("fresh").filter(|v| truthy(Some(v)));
        json!({
            "reachable": fresh.is_some(),
            "connected": fresh.map_or(Value::Null, |f| f.get("connected").cloned().unwrap_or(Value::Null)),
            "charging": fresh.map_or(Value::Null, |f| f.get("charging").cloned().unwrap_or(Value::Null)),
            "powerW": fresh.map_or(Value::Null, |f| f.get("powerW").cloned().unwrap_or(Value::Null)),
            "mode": or(hooks.lookup("wallbox.mode").as_ref(), Value::Null),
            "lastError": or(g(&c, &["raw", "error"]), Value::Null)
        })
    });
    let p14a = hooks.lookup("p14a.summary").filter(|v| truthy(Some(v))).map_or(json!({ "available": false }), |p| {
        json!({
            "available": true, "active": p.get("active") == Some(&Value::Bool(true)), "source": or(p.get("source"), Value::Null),
            "limitW": nn(p.get("limitW"), Value::Null), "pminW": nn(p.get("pminW"), json!(0)), "n": nn(p.get("n"), json!(0)),
            "devices": p.get("devices").and_then(Value::as_array).map_or(0, Vec::len),
            "relayEnabled": g(&p, &["relay", "enabled"]) == Some(&Value::Bool(true))
        })
    });
    let sched: Vec<Value> = hooks.lookup("schedulable.devices").and_then(|v| v.as_array().cloned()).unwrap_or_default();
    let active: Vec<&Value> = sched.iter().filter(|d| d.get("enabled") != Some(&Value::Bool(false))).collect();
    let kind = |k: &str| active.iter().filter(|d| d.get("kind").and_then(Value::as_str) == Some(k)).count();
    let pvs = hooks.lookup("pvStrings.status").filter(|v| truthy(Some(v))).unwrap_or(json!({}));
    let hi = g(&cfg, &["telemetry", "historyImport"]).cloned().unwrap_or(json!({}));
    let fc = cfg.get("forecast").cloned().unwrap_or(json!({}));
    let meter = cfg.get("meter").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    let providers: Vec<Value> = g(&cfg, &["notifications", "providers"])
        .and_then(Value::as_object)
        .map(|m| {
            m.iter().filter(|(k, _)| *k != "uptime-kuma").map(|(k, v)| json!({ "name": k, "enabled": truthy(v.get("enabled")) })).collect()
        })
        .unwrap_or_default();
    json!({
        "timestamp": ctx.clock.now_ms(),
        "mqtt": {
            "enabled": truthy(mqtt.get("enabled")),
            "connected": hooks.mqtt_connected(),
            "broker": broker_of(&mqtt),
            "embedded": !truthy(mqtt.get("brokerUrl")),
            "topicCount": topic_count,
            "config": mqtt_config_view(&mqtt)
        },
        "tesla": {
            "enabled": nn(tc.get("enabled"), json!(false)),
            "state": or(tesla.as_ref().and_then(|t| t.get("state")), Value::Null),
            "lastUpdate": or(tesla.as_ref().and_then(|t| t.get("lastUpdateAt")), Value::Null),
            "broker": broker_of(&mqtt),
            "subscriptionTopic": or(tesla.as_ref().and_then(|t| t.get("subscriptionTopic")), Value::Null),
            "config": { "name": or(tc.get("name"), json!("Tesla")), "teslamateCarId": nn(tc.get("teslamateCarId"), json!(1)), "snapshotIntervalSec": nn(tc.get("snapshotIntervalSec"), json!(300)), "topicPrefix": or(tc.get("topicPrefix"), json!("teslamate/cars")) }
        },
        "homeAssistant": { "haDiscovery": nn(g(&mqtt, &["haDiscovery", "enabled"]), json!(false)), "topicsPublished": topic_count },
        "victron": { "host": or(g(&cfg, &["victron", "host"]), Value::Null), "modelId": or(g(&cfg, &["victron", "modelId"]), Value::Null), "firmware": fw("victron"),
            "manufacturer": plant["manufacturer"], "label": plant["label"], "transport": or(g(&cfg, &["victron", "transport"]), json!("modbus")) },
        "mid": {
            "serial": or(g(&cfg, &["mid", "serial"]), or(g(&cfg, &["mid", "serialNumber"]), Value::Null)),
            "host": or(meter.get("host"), Value::Null), "port": nn(meter.get("port"), Value::Null), "unitId": nn(meter.get("unitId"), Value::Null),
            "address": nn(meter.get("address"), Value::Null), "configured": truthy(meter.get("host")), "firmware": fw("mid")
        },
        "dveos": {
            "enabled": eos_enabled, "primarySource": primary,
            "active": eos_enabled && matches!(primary.as_str(), Some("eos" | "best")),
            "url": if truthy(opt.get("eosProxy")) { or(g(&opt, &["eosProxy", "url"]), json!("")) } else { json!("") },
            "priceOutlook": price_outlook
        },
        "luox": { "identifier": or(g(&cfg, &["luox", "identifier"]), or(g(&cfg, &["luox", "host"]), Value::Null)), "firmware": fw("luox") },
        "loxone": { "configured": truthy(cfg.get("loxone")) },
        "devices": {
            "total": devices.len(),
            "online": devices.iter().filter(|d| truthy(d.get("online"))).count(),
            "list": devices
        },
        "notifications": {
            "enabled": nn(g(&cfg, &["notifications", "enabled"]), json!(providers.iter().any(|p| truthy(p.get("enabled"))))),
            "providers": providers
        },
        "vrm": { "enabled": truthy(hi.get("enabled")), "vrmPortalId": or(hi.get("vrmPortalId"), Value::Null), "vrmTokenSet": truthy(hi.get("vrmToken")) },
        "forecast-providers": {
            "solcast": { "enabled": truthy(g(&fc, &["solcast", "enabled"])), "apiKeySet": truthy(g(&fc, &["solcast", "apiKey"])), "siteIdSet": truthy(g(&fc, &["solcast", "siteId"])) },
            "pvnode": { "enabled": truthy(g(&fc, &["pvnode", "apiKey"])), "apiKeySet": truthy(g(&fc, &["pvnode", "apiKey"])), "siteIdSet": truthy(g(&fc, &["pvnode", "siteId"])), "nowcastEnabled": pvnode_nowcast(g(&fc, &["pvnode", "plan"])) }
        },
        "evcc": {
            "url": redact_url(&or(g(&cfg, &["evcc", "url"]), Value::Null)),
            "reachable": lps > 0, "loadpointCount": lps,
            "dashboardLoadpoint": nn(g(&cfg, &["evcc", "dashboardLoadpoint"]), Value::Null),
            "lastError": or(es.get("lastError"), Value::Null),
            "wallboxType": or(g(&cfg, &["wallbox", "type"]), json!("evcc")),
            "charger": charger
        },
        "p14a": p14a,
        "eebus": eebus_view(hooks.lookup("eebus.status")),
        "schedulable": { "total": active.len(), "deferrable": kind("deferrable"), "modulating": kind("modulating"), "eosActive": g(&cfg, &["optimizer", "enabled"]) == Some(&Value::Bool(true)) },
        "pvstrings": {
            "enabled": g(&cfg, &["pvStrings", "enabled"]) == Some(&Value::Bool(true)),
            "sourceCount": g(&cfg, &["pvStrings", "sources"]).and_then(Value::as_array).map_or(0, Vec::len),
            "groupCount": g(&cfg, &["pvStrings", "groups"]).and_then(Value::as_array).map_or(0, Vec::len),
            "lastSyncAt": or(pvs.get("lastSyncAt"), Value::Null),
            "lastError": or(pvs.get("lastError"), Value::Null),
            "backfillRunning": truthy(g(&pvs, &["backfill", "running"]))
        }
    })
}

async fn status(_req: Request, ctx: Ctx) -> Response {
    json(StatusCode::OK, &integrations_status_payload(&ctx))
}

const HEALTH_CACHE_TTL_MS: i64 = 5000;
static HEALTH_CACHE: Mutex<Option<(i64, Value)>> = Mutex::new(None);

/// Zwischenspeicher leeren (Tests).
pub fn clear_health_cache() {
    *HEALTH_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

async fn health(_req: Request, ctx: Ctx) -> Response {
    let now = ctx.clock.now_ms();
    if let Some((exp, p)) = &*HEALTH_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        && *exp > now
    {
        return json(StatusCode::OK, p);
    }
    let mut payload = tracker().snapshot(now);
    let meter = ctx.state.get(Slice::Meter);
    let ess = nn(meter.get("essMode"), Value::Null);
    payload.insert("featured".into(), json!({ "victronHeartbeatSec": heartbeat_sec(payload.get("victron"), now), "victronEssMode": ess }));
    if truthy(g(&ctx.config.effective(), &["mqtt", "enabled"])) {
        let h = services();
        let since = h.mqtt_status(0).and_then(|s| s.pointer("/status/connectedAt").and_then(Value::as_i64));
        payload.insert("mqtt".into(), crate::integrations_health::mqtt_entry(h.mqtt_connected(), since, now));
    } else {
        payload.remove("mqtt");
    }
    let p = Value::Object(payload);
    *HEALTH_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((now + HEALTH_CACHE_TTL_MS, p.clone()));
    json(StatusCode::OK, &p)
}

async fn mqtt_topics(_req: Request, _ctx: Ctx) -> Response {
    let h = services();
    let t = h.mqtt_topics().unwrap_or(Value::Null);
    let topics = t.get("topics").filter(|v| v.is_array()).cloned().unwrap_or(json!([]));
    json(
        StatusCode::OK,
        &json!({ "connected": h.mqtt_connected(), "observedSince": nn(t.get("observedSince"), Value::Null), "total": topics.as_array().map_or(0, Vec::len), "topics": topics }),
    )
}

async fn mqtt_status(req: Request, ctx: Ctx) -> Response {
    let h = services();
    let q = query_param(&req, "limit");
    let n = to_number(q.map(Value::from).as_ref());
    let limit = if truthy(Some(&json!(n))) { n } else { 100.0 };
    let st = h.mqtt_status(if limit.is_finite() && limit > 0.0 { limit as usize } else { 0 });
    let status = st
        .as_ref()
        .and_then(|s| s.get("status"))
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or_else(|| json!({ "enabled": false, "state": "idle", "connected": h.mqtt_connected() }));
    let log = st.as_ref().and_then(|s| s.get("log")).filter(|v| truthy(Some(v))).cloned().unwrap_or(json!([]));
    let mqtt = ctx.config.effective().get("mqtt").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    json(StatusCode::OK, &json!({ "ok": true, "status": status, "log": log, "config": mqtt_config_view(&mqtt) }))
}

async fn mqtt_action(req: Request, ctx: Ctx) -> Response {
    let actor = crate::auth::actor_context(&req);
    let Ok(body) = parse_body(req).await else {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_json" }));
    };
    let action = body.get("action").and_then(Value::as_str).unwrap_or("").to_string();
    let Some(func) = (match action.as_str() {
        "connect" => Some("connect"),
        "disconnect" => Some("disconnect"),
        "reconnect" => Some("restart"),
        _ => None,
    }) else {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "invalid_action" }));
    };
    match services().mqtt_action(func, &body).await {
        Err(e) if e == crate::hooks::MQTT_HUB_UNAVAILABLE => {
            json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "ok": false, "error": "mqtt_hub_unavailable" }))
        }
        Err(e) => {
            push_log(&ctx, "mqtt_action_error", json!({ "action": action, "error": e }), None, Some(dvhub_core::Severity::Warn));
            json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e }))
        }
        Ok(r) => {
            let ok = truthy(r.get("ok"));
            let reason = or(r.get("reason"), Value::Null);
            push_log(&ctx, "mqtt_action", json!({ "action": action, "ok": ok, "reason": reason }), Some(&actor), None);
            let status =
                services().mqtt_status(0).and_then(|s| s.get("status").cloned()).filter(|v| truthy(Some(v))).unwrap_or(Value::Null);
            json(StatusCode::OK, &json!({ "ok": ok, "reason": reason, "status": status }))
        }
    }
}

// ── VRM ─────────────────────────────────────────────────────────────────────────────────────────────────────────

async fn vrm_get(_req: Request, ctx: Ctx) -> Response {
    let raw = raw_cfg(&ctx);
    let h = g(&raw, &["telemetry", "historyImport"]).cloned().unwrap_or(json!({}));
    json(
        StatusCode::OK,
        &json!({ "ok": true, "enabled": truthy(h.get("enabled")), "vrmPortalId": or(h.get("vrmPortalId"), json!("")), "vrmToken": if truthy(h.get("vrmToken")) { "***" } else { "" } }),
    )
}

async fn vrm_post(req: Request, ctx: Ctx) -> Response {
    let actor = crate::auth::actor_context(&req);
    let body = match object_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    // Lesen, Zusammenführen, Prüfen, Speichern und Veröffentlichen unter der gemeinsamen Sperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(vrm_post_locked(ctx, actor, body)).await
}

async fn vrm_post_locked(ctx: Ctx, actor: Value, body: Value) -> Response {
    let mut next = raw_cfg(&ctx);
    obj_mut(&mut next, "telemetry");
    obj_mut(&mut next["telemetry"], "historyImport");
    let prev_token = next["telemetry"]["historyImport"].get("vrmToken").cloned();
    let token = if body.get("vrmToken").and_then(Value::as_str) == Some("***") {
        prev_token.filter(|v| truthy(Some(v))).map_or(String::new(), |v| to_js_string(Some(&v)))
    } else {
        clip(body.get("vrmToken"), 512)
    };
    let enabled = truthy(body.get("enabled"));
    let h = next["telemetry"]["historyImport"].as_object_mut().expect("objekt");
    h.insert("enabled".into(), enabled.into());
    if enabled {
        h.insert("provider".into(), "vrm".into());
    }
    h.insert("vrmPortalId".into(), clip(body.get("vrmPortalId"), 64).into());
    if token.is_empty() {
        h.remove("vrmToken");
    } else {
        h.insert("vrmToken".into(), token.clone().into());
    }
    if let Err(r) = save(&ctx, next, "vrm_credentials_save_error").await {
        return r;
    }
    push_log(
        &ctx,
        "vrm_credentials_saved",
        json!({ "enabled": enabled, "portalIdSet": truthy(body.get("vrmPortalId")), "tokenSet": !token.is_empty() }),
        Some(&actor),
        None,
    );
    ok_true()
}

// ── MID-Zähler ──────────────────────────────────────────────────────────────────────────────────────────────────

const METER_MODES: [&str; 4] = ["profile", "modbus", "mqtt", "http"];

async fn mid_get(_req: Request, ctx: Ctx) -> Response {
    let cfg = ctx.config.effective();
    let raw = raw_cfg(&ctx);
    let m = or(cfg.get("meter"), json!({}));
    let ms = or(raw.get("meterSource"), json!({}));
    let mb = or(ms.get("modbus"), json!({}));
    let mq = or(ms.get("mqtt"), json!({}));
    let ht = or(ms.get("http"), json!({}));
    let mode = ms.get("mode").and_then(Value::as_str).filter(|x| METER_MODES.contains(x)).unwrap_or("profile");
    let meter_ok = truthy(ctx.state.get(Slice::Meter).get("ok"));
    json(
        StatusCode::OK,
        &json!({
            "ok": true,
            "manufacturer": or(raw.get("manufacturer"), json!("victron")),
            "manufacturers": list_manufacturer_profiles(&ctx),
            "mode": mode,
            "name": or(ms.get("label"), json!("")),
            "gridPositiveMeans": or(cfg.get("gridPositiveMeans"), json!("feed_in")),
            "profileMeter": {
                "host": or(m.get("host"), json!("")), "port": nn(m.get("port"), json!(502)), "unitId": nn(m.get("unitId"), json!(1)),
                "address": nn(m.get("address"), json!(0)), "quantity": nn(m.get("quantity"), json!(3)), "fc": nn(m.get("fc"), json!(3))
            },
            "profileManaged": truthy(m.get("host")),
            "meterOk": meter_ok,
            "modbus": {
                "host": redact_host(&or(mb.get("host"), json!(""))), "port": nn(mb.get("port"), json!(502)), "unitId": nn(mb.get("unitId"), json!(1)),
                "address": nn(mb.get("address"), json!(0)), "quantity": nn(mb.get("quantity"), json!(3)), "fc": nn(mb.get("fc"), json!(3))
            },
            "mqtt": { "topicL1": or(mq.get("topicL1"), json!("")), "topicL2": or(mq.get("topicL2"), json!("")), "topicL3": or(mq.get("topicL3"), json!("")), "topicTotal": or(mq.get("topicTotal"), json!("")) },
            "http": { "url": redact_url(&or(ht.get("url"), json!(""))), "jsonPath": or(ht.get("jsonPath"), json!("")) }
        }),
    )
}

async fn mid_post(req: Request, ctx: Ctx) -> Response {
    let actor = crate::auth::actor_context(&req);
    let body = match object_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    // Lesen, Zusammenführen, Prüfen, Speichern und Veröffentlichen unter der gemeinsamen Sperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(mid_post_locked(ctx, actor, body)).await
}

async fn mid_post_locked(ctx: Ctx, actor: Value, body: Value) -> Response {
    let mut next = raw_cfg(&ctx);
    if let Some(m) = manufacturer_choice(&ctx, &body) {
        next["manufacturer"] = m.into();
    }
    let mode = body.get("mode").and_then(Value::as_str).filter(|x| METER_MODES.contains(x)).unwrap_or("profile");
    let mut ms = next.get("meterSource").filter(|v| v.is_object()).cloned().unwrap_or(json!({}));
    ms["mode"] = mode.into();
    if body.get("name").is_some_and(Value::is_string) {
        ms["label"] = clip_trim(body.get("name"), 64).into();
    }
    let sub = |k: &str| body.get(k).filter(|v| v.is_object() || v.is_array()).cloned().unwrap_or(json!({}));
    let (im, iq, ih) = (sub("modbus"), sub("mqtt"), sub("http"));
    let fc = if fin(im.get("fc"), 3.0) == 4.0 { 4.0 } else { 3.0 };
    ms["modbus"] = json!({
        "host": clip_trim(im.get("host"), 128),
        "port": num(fin(im.get("port"), 502.0).clamp(1.0, 65535.0)),
        "unitId": num(fin(im.get("unitId"), 1.0).clamp(0.0, 255.0)),
        "address": num(fin(im.get("address"), 0.0).max(0.0)),
        "quantity": num(fin(im.get("quantity"), 3.0).clamp(1.0, 125.0)),
        "fc": num(fc),
        "timeoutMs": num(fin(im.get("timeoutMs"), 1200.0).clamp(100.0, 10000.0))
    });
    ms["mqtt"] = json!({
        "topicL1": clip_trim(iq.get("topicL1"), 256), "topicL2": clip_trim(iq.get("topicL2"), 256),
        "topicL3": clip_trim(iq.get("topicL3"), 256), "topicTotal": clip_trim(iq.get("topicTotal"), 256)
    });
    let cur_ms = raw_cfg(&ctx);
    let keep_r = |v: Value, cur: Option<&Value>| match v {
        Value::String(s) => Value::String(keep_if_redacted(s, cur)),
        o => o,
    };
    ms["modbus"]["host"] = keep_r(ms["modbus"]["host"].take(), g(&cur_ms, &["meterSource", "modbus", "host"]));
    ms["http"] = json!({ "url": keep_r(clip_trim(ih.get("url"), 512).into(), g(&cur_ms, &["meterSource", "http", "url"])), "jsonPath": clip_trim(ih.get("jsonPath"), 128) });
    next["meterSource"] = ms;
    if let Some(gpm @ ("grid_import" | "feed_in")) = body.get("gridPositiveMeans").and_then(Value::as_str) {
        next["gridPositiveMeans"] = gpm.into();
    }
    let log = json!({ "mode": mode, "manufacturer": next.get("manufacturer").cloned(), "gridPositiveMeans": next.get("gridPositiveMeans").cloned() });
    if let Err(r) = save(&ctx, next, "mid_config_save_error").await {
        return r;
    }
    push_log(&ctx, "mid_config_saved", strip_undefined(log), Some(&actor), None);
    ok_true()
}

/// `JSON.stringify` lässt `undefined` weg: `Option`-Werte `None` (hier als `null` aus `.cloned()`) fallen heraus.
fn strip_undefined(v: Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(m.into_iter().filter(|(_, x)| !x.is_null()).collect()),
        o => o,
    }
}

// ── Datenfluss ──────────────────────────────────────────────────────────────────────────────────────────────────

async fn dataflow(_req: Request, ctx: Ctx) -> Response {
    let cfg = ctx.config.effective();
    let lox = loxone_lines(&integration_state(&ctx).await);
    let first_control = lox.iter().position(|l| l.starts_with("dvhub_control_"));
    let hooks = services();
    let hub = hooks.mqtt_status(0).and_then(|s| s.get("status").cloned()).unwrap_or(Value::Null);
    let prefix = to_js_string(Some(&or(g(&cfg, &["mqtt", "topicPrefix"]), json!("dvhub"))));
    let hub_enabled = hub.get("enabled") == Some(&Value::Bool(true));
    let state_map = ctx.state.status_map();
    let state = Value::Object(state_map.clone());
    let joined = lox.join("\n");
    let channels = vec![
        json!({
            "kind": "loxone_http", "label": "Loxone (Virtueller HTTP Eingang)", "url": "/api/integration/loxone", "method": "GET",
            "lines": lox.len(),
            "bytes": joined.len(),
            "controlByteOffset": first_control.map_or(Value::Null, |i| (lox[..i].join("\n").len() + usize::from(i > 0)).into())
        }),
        json!({ "kind": "home_assistant", "label": "Home Assistant (REST, JSON)", "url": "/api/integration/home-assistant", "method": "GET" }),
        json!({
            "kind": "mqtt", "label": "MQTT", "enabled": hub_enabled, "connected": hub.get("connected") == Some(&Value::Bool(true)),
            "topics": if truthy(hub.get("enabled")) {
                json!([format!("{prefix}/control/grid_setpoint_w"), format!("{prefix}/control/charge_current_a"), format!("{prefix}/control/min_soc_pct"), format!("{prefix}/control/max_discharge_w"), format!("{prefix}/control/source")])
            } else { json!([]) }
        }),
        json!({
            "kind": "dv_modbus",
            "label": format!("Direktvermarkter (Modbus, {})", to_js_string(Some(&or(g(&cfg, &["dvInterface", "profile"]), json!("plexlog"))))),
            "port": nn(cfg.get("modbusListenPort"), Value::Null),
            "lastQuery": or(g(&state, &["keepalive", "modbusLastQuery"]), Value::Null),
            "listen": or(hooks.lookup("modbusListen").as_ref(), Value::Null),
            "redirect": or(hooks.lookup("vpn.modbusRedirect").as_ref(), Value::Null)
        }),
    ];
    let h = hand_out(&ctx, &state_map);
    let dv = h.get("dv").cloned().unwrap_or(json!({}));
    let transport = hooks.transport().unwrap_or_else(|| json!({ "type": crate::admin_routes::transport_type(&cfg) }));
    let out = build_dataflow(DataflowInput {
        cfg: &cfg,
        state: &state,
        transport: &transport,
        control_snapshot: h.get("control").unwrap_or(&Value::Null),
        grid_limit: h.get("gridLimit").unwrap_or(&Value::Null),
        channels,
        dv_control_value: nn(dv.get("dvControlValue"), Value::Null),
        dv_signal_suspended: dv.get("suspended").and_then(Value::as_str).map(str::to_string),
        now: ctx.clock.now_ms() as f64,
    });
    json(StatusCode::OK, &out)
}

// ── Victron / Anlage ────────────────────────────────────────────────────────────────────────────────────────────

fn reg_summary(obj: Option<&Value>) -> Vec<Value> {
    obj.and_then(Value::as_object).map_or_else(Vec::new, |m| {
        m.iter()
            .filter(|(k, v)| *k != "enabled" && *k != "negativePriceProtection" && truthy(Some(v)) && (v.is_object() || v.is_array()))
            .map(|(k, v)| json!({ "name": k, "address": nn(v.get("address"), Value::Null) }))
            .collect()
    })
}

async fn victron_get(_req: Request, ctx: Ctx) -> Response {
    let cfg = ctx.config.effective();
    let raw = raw_cfg(&ctx);
    let v = or(cfg.get("victron"), json!({}));
    let now = ctx.clock.now_ms();
    let snap = tracker().snapshot(now).get("victron").cloned().unwrap_or(json!({}));
    let meter = or(cfg.get("meter"), json!({}));
    json(
        StatusCode::OK,
        &json!({
            "ok": true,
            "manufacturer": or(raw.get("manufacturer"), json!("victron")),
            "manufacturers": list_manufacturer_profiles(&ctx),
            "host": or(v.get("host"), json!("")),
            "pvCoupling": or(cfg.get("pvCoupling"), json!("ac_dc")),
            "transport": or(v.get("transport"), json!("modbus")),
            "port": nn(v.get("port"), json!(502)),
            "unitId": nn(v.get("unitId"), json!(100)),
            "mqttBroker": redact_url(&or(g(&v, &["mqtt", "broker"]), json!(""))),
            "mqttPortalId": or(g(&v, &["mqtt", "portalId"]), json!("")),
            "modelId": or(v.get("modelId"), Value::Null),
            "firmware": or(snap.get("firmware"), Value::Null),
            "meterOk": truthy(ctx.state.get(Slice::Meter).get("ok")),
            "heartbeatSec": heartbeat_sec(Some(&snap), now),
            "registers": {
                "meter": { "fc": nn(meter.get("fc"), Value::Null), "address": nn(meter.get("address"), Value::Null), "quantity": nn(meter.get("quantity"), Value::Null) },
                "read": reg_summary(cfg.get("points")),
                "write": reg_summary(cfg.get("controlWrite"))
            }
        }),
    )
}

async fn victron_post(req: Request, ctx: Ctx) -> Response {
    let actor = crate::auth::actor_context(&req);
    let body = match object_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    // Lesen, Zusammenführen, Prüfen, Speichern und Veröffentlichen unter der gemeinsamen Sperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(victron_post_locked(ctx, actor, body)).await
}

async fn victron_post_locked(ctx: Ctx, actor: Value, body: Value) -> Response {
    let current = raw_cfg(&ctx);
    let mut next = current.clone();
    if let Some(m) = manufacturer_choice(&ctx, &body) {
        next["manufacturer"] = m.into();
    }
    if let Some(h) = body.get("host").and_then(Value::as_str) {
        obj_mut(&mut next, "victron").insert("host".into(), utf16_prefix(trim(h), 128).into());
    }
    if let Some(pc @ ("ac_dc" | "ac" | "dc")) = body.get("pvCoupling").and_then(Value::as_str) {
        next["pvCoupling"] = pc.into();
    }
    let kept = crate::config_redaction::unchanged_secret_paths(&next, &current);
    let dropped = crate::config_redaction::drop_secrets_for_changed_targets(&mut next, &current, &kept);
    if !dropped.is_empty() {
        push_log(&ctx, "config_secret_dropped_target_changed", json!({ "paths": dropped }), Some(&actor), None);
    }
    let log = json!({ "manufacturer": next.get("manufacturer").cloned(), "hostSet": truthy(g(&next, &["victron", "host"])), "pvCoupling": next.get("pvCoupling").cloned() });
    if let Err(r) = save(&ctx, next, "victron_config_save_error").await {
        return r;
    }
    push_log(&ctx, "victron_config_saved", strip_undefined(log), Some(&actor), None);
    ok_true()
}

// ── Home Assistant (MQTT-Discovery) ─────────────────────────────────────────────────────────────────────────────

async fn ha_get(_req: Request, ctx: Ctx) -> Response {
    let raw = raw_cfg(&ctx);
    let ha = or(g(&raw, &["mqtt", "haDiscovery"]), json!({}));
    let mqtt = or(ctx.config.effective().get("mqtt"), json!({}));
    let hooks = services();
    json(
        StatusCode::OK,
        &json!({
            "ok": true,
            "enabled": truthy(ha.get("enabled")),
            "prefix": or(ha.get("prefix"), json!("homeassistant")),
            "topicPrefix": or(g(&raw, &["mqtt", "topicPrefix"]), json!("dvhub")),
            "entityCount": nn(hooks.lookup("mqtt.haDiscoveryEntityCount").as_ref(), json!(0)),
            "deviceName": "DVhub",
            "mqttConnected": hooks.mqtt_connected(),
            "broker": broker_of(&mqtt),
            "canResync": truthy(hooks.lookup("mqtt.canResync").as_ref())
        }),
    )
}

/// `s.trim().replace(/[^a-zA-Z0-9_\-/]/g, '').slice(0, 64) || d`.
fn clean_prefix(s: &str, d: &str) -> String {
    let c: String = trim(s).chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/')).take(64).collect();
    if c.is_empty() { d.into() } else { c }
}

async fn ha_post(req: Request, ctx: Ctx) -> Response {
    let actor = crate::auth::actor_context(&req);
    let body = match object_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    // Lesen, Zusammenführen, Prüfen, Speichern und Veröffentlichen unter der gemeinsamen Sperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(ha_post_locked(ctx, actor, body)).await
}

async fn ha_post_locked(ctx: Ctx, actor: Value, body: Value) -> Response {
    let mut next = raw_cfg(&ctx);
    obj_mut(&mut next, "mqtt");
    obj_mut(&mut next["mqtt"], "haDiscovery");
    let prev_prefix = to_js_string(Some(&or(g(&next, &["mqtt", "haDiscovery", "prefix"]), json!("homeassistant"))));
    let was_enabled = truthy(g(&next, &["mqtt", "haDiscovery", "enabled"]));
    if let Some(b) = body.get("enabled").and_then(Value::as_bool) {
        next["mqtt"]["haDiscovery"]["enabled"] = b.into();
    }
    if let Some(p) = body.get("prefix").and_then(Value::as_str).filter(|p| !trim(p).is_empty()) {
        next["mqtt"]["haDiscovery"]["prefix"] = clean_prefix(p, "homeassistant").into();
    }
    if let Some(p) = body.get("topicPrefix").and_then(Value::as_str).filter(|p| !trim(p).is_empty()) {
        next["mqtt"]["topicPrefix"] = clean_prefix(p, "dvhub").into();
    }
    let now_enabled = truthy(g(&next, &["mqtt", "haDiscovery", "enabled"]));
    let now_prefix = to_js_string(Some(&or(g(&next, &["mqtt", "haDiscovery", "prefix"]), json!("homeassistant"))));
    let prefix_log = g(&next, &["mqtt", "haDiscovery", "prefix"]).cloned();
    if let Err(r) = save(&ctx, next, "ha_discovery_save_error").await {
        return r;
    }
    let hooks = services();
    let mut published = json!(0);
    let mut apply_err = None;
    if was_enabled
        && (!now_enabled || now_prefix != prev_prefix)
        && let Err(e) = hooks.action("mqtt.clearHaDiscovery", &json!({ "prefix": prev_prefix })).await
        && e != crate::hooks::NOT_AVAILABLE
    {
        apply_err = Some(e);
    }
    if apply_err.is_none() && now_enabled {
        match hooks.action("mqtt.republishHaDiscovery", &json!({})).await {
            Ok(n) => published = if truthy(Some(&n)) { n } else { json!(0) },
            Err(e) if e == crate::hooks::NOT_AVAILABLE => {}
            Err(e) => apply_err = Some(e),
        }
    }
    if let Some(e) = apply_err {
        push_log(&ctx, "ha_discovery_apply_error", json!({ "error": e }), None, None);
    }
    let mut log = Map::new();
    log.insert("enabled".into(), now_enabled.into());
    put_defined(&mut log, "prefix", prefix_log.as_ref());
    log.insert("published".into(), published.clone());
    push_log(&ctx, "ha_discovery_saved", Value::Object(log), Some(&actor), None);
    json(StatusCode::OK, &json!({ "ok": true, "enabled": now_enabled, "published": published }))
}

// ── evcc / Wallbox ──────────────────────────────────────────────────────────────────────────────────────────────

/// Node `DIRECT_WALLBOX_TYPES` / `WALLBOX_TYPES` (`services/wallbox/types.js`).
pub const DIRECT_WALLBOX_TYPES: [&str; 23] = [
    "openevse",
    "goe",
    "wattpilot",
    "victron",
    "openwb",
    "eebus",
    "charx",
    "warp",
    "ocpp",
    "keba",
    "heidelberg",
    "bender",
    "salia",
    "peblar",
    "nrgkick",
    "abl",
    "smartwb",
    "nexblue",
    "smartevse",
    "em2go",
    "daheimladen",
    "schneider",
    "phoenix",
];

pub fn is_wallbox_type(t: &str) -> bool {
    t == "evcc" || DIRECT_WALLBOX_TYPES.contains(&t)
}

pub const VICTRON_WALLBOX_BLOCKED_TEXT: &str = "Die Victron-Wallbox lässt sich mit diesem Wechselrichter nicht steuern – dafür muss als Hersteller Victron eingestellt sein. DVhub gibt ihr nichts vor, auch keine Leistungsgrenze. Die letzte Vorgabe kann dort noch gelten: Die Box lädt dann vielleicht weiter oder bleibt gedrosselt oder gestoppt. Bitte direkt an der Wallbox prüfen und umstellen.";

/// Node `unsupportedProfileIds()`: mitgelieferte Profile ohne Victron-Wallbox-Steuerung (`None` = Liste fehlt).
fn unsupported_profile_ids(dir: &std::path::Path) -> Option<Vec<String>> {
    let hashes: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(".shipped-hashes.json")).ok()?).ok()?;
    let files: Vec<String> = hashes.get("profiles")?.as_object()?.keys().filter(|f| f.ends_with(".json")).cloned().collect();
    if files.is_empty() {
        return None;
    }
    let mut ids = Vec::new();
    for f in files {
        if f == "victron.json" {
            continue;
        }
        let v = std::fs::read_to_string(dir.join(&f))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|p| p.get("victron").cloned());
        let blocked = match &v {
            Some(v) => {
                v.get("transport").and_then(Value::as_str) != Some("mqtt")
                    || g(v, &["mqtt", "schema"]).and_then(Value::as_str) == Some("dvhub")
            }
            None => true,
        };
        if blocked {
            ids.push(f[..f.len() - 5].to_string());
        }
    }
    Some(ids)
}

/// Node `victronWallboxBlocked(cfg)` (Profile aus dem App-Ordner `hersteller/`).
pub fn victron_wallbox_blocked(ctx: &Ctx, cfg: &Value) -> bool {
    let id = trim(&to_js_string(Some(&nn(cfg.get("manufacturer"), json!(""))))).to_lowercase();
    if id.is_empty() || id == "victron" {
        return false;
    }
    let dir = crate::app_version::app_dir(&ctx.paths.public_dir).join("hersteller");
    unsupported_profile_ids(&dir).is_none_or(|u| u.contains(&id))
}

fn host_only(v: Option<&Value>) -> String {
    let s = trim(&to_js_string(v)).to_string();
    let s = s.strip_prefix("http://").or_else(|| s.strip_prefix("https://")).unwrap_or(&s).to_string();
    s.trim_end_matches('/').to_string()
}

/// `/^[A-Za-z0-9.-]+(?::\d{1,5})?$/`.
fn is_host(s: &str) -> bool {
    let (h, p) = match s.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(p)),
        _ => (s, None),
    };
    let _ = p;
    !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

fn bad(e: impl Into<String>) -> Response {
    json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": e.into() }))
}

fn clamp_num(v: Option<&Value>, d: f64, lo: f64, hi: f64) -> Value {
    let n = to_number(v);
    let n = if truthy(Some(&json!(n))) { n } else { d };
    num(n.min(hi).max(lo))
}

async fn evcc_get(_req: Request, ctx: Ctx) -> Response {
    let raw = raw_cfg(&ctx);
    let e = or(raw.get("evcc"), json!({}));
    let hooks = services();
    let st = hooks.evcc_status().filter(|v| truthy(Some(v))).unwrap_or(json!({}));
    let lps = st.get("loadpoints").filter(|v| v.is_array()).cloned().unwrap_or(json!([]));
    let n_lps = lps.as_array().map_or(0, Vec::len);
    let opt = or(raw.get("optimizer"), json!({}));
    // EV-Planung (`dvhub-ev`), Brücke (`dvhub-optimizer`), Fahrzeug-Abruf, Wallbox-Livezustand (`dvhub-devices`): ein Aufruf, Felder einzeln.
    let x = hooks.action("integrations.evcc_extras", &json!({ "raw": raw })).await.unwrap_or(Value::Null);
    let xv = |k: &str, d: Value| x.get(k).cloned().unwrap_or(d);
    let mut dep = Map::new();
    dep.insert("enabled".into(), (opt.get("evDepartureEnabled") == Some(&Value::Bool(true))).into());
    dep.insert("time".into(), or(opt.get("evDepartureTime"), json!("07:00")));
    dep.insert("days".into(), opt.get("evDepartureDays").filter(|v| v.is_array()).cloned().unwrap_or(json!([1, 2, 3, 4, 5])));
    dep.insert("once".into(), or(opt.get("evDepartureOnce"), json!("")));
    dep.insert("weeklyDepartures".into(), xv("weeklyDepartures", Value::Null));
    dep.insert("weeklyPlan".into(), xv("weeklyPlan", Value::Null));
    dep.insert("weeklyMigration".into(), xv("weeklyMigration", Value::Null));
    dep.insert("arrivalOnce".into(), or(opt.get("evArrivalOnce"), json!("")));
    if let Some(Value::Object(ps)) = x.get("planStatus") {
        for (k, v) in ps {
            dep.insert(k.clone(), v.clone());
        }
    }
    let commute = to_number(opt.get("evCommuteKm"));
    dep.insert("commuteKm".into(), if truthy(Some(&json!(commute))) { num(commute) } else { json!(0) });
    dep.insert("targetMode".into(), or(opt.get("evTargetMode"), json!("percent")));
    dep.insert("targetValue".into(), nn(opt.get("evTargetValue"), json!(80)));
    dep.insert("consumptionKwhPer100km".into(), nn(opt.get("evConsumptionKwhPer100km"), json!(18)));
    dep.insert("resolved".into(), xv("resolved", Value::Null));
    dep.insert("arrival".into(), xv("arrival", Value::Null));
    let vs_default =
        json!({ "configured": false, "socPct": null, "socAt": null, "socStale": false, "plugged": null, "error": null, "warning": null });
    dep.insert("vehicleSources".into(), xv("vehicleSources", json!({ "http": vs_default, "homeassistant": vs_default })));
    dep.insert("deadlineSupported".into(), xv("deadlineSupported", json!(false)));
    dep.insert("chargeStartSupported".into(), xv("chargeStartSupported", json!(false)));
    dep.insert("eosFlavor".into(), xv("eosFlavor", Value::Null));

    let w = or(raw.get("wallbox"), json!({}));
    let wtype = w.get("type").and_then(Value::as_str).filter(|t| is_wallbox_type(t)).unwrap_or("evcc");
    let wh = |k: &str| or(g(&w, &[k, "host"]), json!(""));
    let uid = |k: &str, d: f64| {
        let n = to_number(g(&w, &[k, "unitId"]));
        num(if truthy(Some(&json!(n))) { n } else { d })
    };
    let ocpp = or(raw.get("ocpp"), json!({}));
    let ocpp_port = to_number(ocpp.get("port"));
    let or_num = |v: Option<&Value>, d: f64| {
        let n = to_number(v);
        num(if truthy(Some(&json!(n))) { n } else { d })
    };
    let charx_cp = or_num(g(&w, &["charx", "chargePoint"]), 1.0);
    let ocpp_conn = or_num(g(&w, &["ocpp", "connectorId"]), 1.0);
    let wallbox = json!({
        "type": wtype,
        "openevse": { "url": or(g(&w, &["openevse", "url"]), json!("")), "usernameSet": truthy(g(&w, &["openevse", "username"])), "passwordSet": truthy(g(&w, &["openevse", "password"])) },
        "goe": { "url": or(g(&w, &["goe", "url"]), json!("")) },
        "wattpilot": { "host": wh("wattpilot"), "passwordSet": truthy(g(&w, &["wattpilot", "password"])) },
        "victron": {
            "unitId": uid("victron", 0.0), "gxHost": or(g(&raw, &["victron", "host"]), json!("")),
            "foundUnitId": xv("victronFoundUnitId", Value::Null),
            "blocked": if victron_wallbox_blocked(&ctx, &raw) { json!(VICTRON_WALLBOX_BLOCKED_TEXT) } else { Value::Null }
        },
        "openwb": { "mode": if g(&w, &["openwb", "mode"]).and_then(Value::as_str) == Some("secondary") { "secondary" } else { "pro" }, "host": wh("openwb"), "chargepoint": if to_number(g(&w, &["openwb", "chargepoint"])) == 1.0 { 1 } else { 0 } },
        "eebus": { "ski": or(g(&w, &["eebus", "ski"]), json!("")), "phases": if to_number(g(&w, &["eebus", "phases"])) == 1.0 { 1 } else { 3 } },
        "charx": { "host": wh("charx"), "chargePoint": charx_cp },
        "warp": { "host": wh("warp") },
        "keba": { "host": wh("keba"), "model": if g(&w, &["keba", "model"]).and_then(Value::as_str) == Some("p40") { "p40" } else { "p30" } },
        "heidelberg": { "host": wh("heidelberg"), "unitId": uid("heidelberg", 1.0) },
        "bender": { "host": wh("bender"), "unitId": uid("bender", 1.0), "variant": if g(&w, &["bender", "variant"]).and_then(Value::as_str) == Some("4you") { "4you" } else { "omcci" } },
        "salia": { "host": wh("salia") },
        "peblar": { "host": wh("peblar") },
        "abl": { "host": wh("abl"), "outlet": if to_number(g(&w, &["abl", "outlet"])) == 2.0 { 2 } else { 1 } },
        "smartwb": { "host": wh("smartwb") },
        "nexblue": { "host": wh("nexblue"), "unitId": uid("nexblue", 200.0) },
        "smartevse": { "host": wh("smartevse") },
        "em2go": { "host": wh("em2go"), "unitId": uid("em2go", 1.0) },
        "daheimladen": { "host": wh("daheimladen"), "unitId": uid("daheimladen", 255.0) },
        "schneider": { "host": wh("schneider"), "unitId": uid("schneider", 255.0) },
        "phoenix": { "host": wh("phoenix") },
        "nrgkick": { "host": wh("nrgkick"), "usernameSet": truthy(g(&w, &["nrgkick", "username"])), "passwordSet": truthy(g(&w, &["nrgkick", "password"])) },
        "ocpp": {
            "chargePointId": or(g(&w, &["ocpp", "chargePointId"]), json!("")),
            "connectorId": ocpp_conn,
            "server": { "enabled": ocpp.get("enabled") == Some(&Value::Bool(true)), "port": num(if truthy(Some(&json!(ocpp_port))) { ocpp_port } else { 8889.0 }), "passwordSet": truthy(ocpp.get("password")), "error": xv("ocppError", Value::Null) },
            "chargePoints": xv("ocppChargePoints", json!([]))
        },
        "live": xv("wallboxLive", Value::Null)
    });
    let polled = to_number(st.get("lastPolledAt"));
    json(
        StatusCode::OK,
        &json!({
            "ok": true,
            "enabled": truthy(e.get("enabled")),
            "url": or(e.get("url"), json!("")),
            "dashboardLoadpoint": nn(e.get("dashboardLoadpoint"), Value::Null),
            "reachable": n_lps > 0,
            "responding": !truthy(st.get("lastError")) && polled > 0.0,
            "loadpointCount": n_lps,
            "fatal": st.get("fatal").filter(|v| v.is_array()).cloned().unwrap_or(json!([])),
            "lastError": or(st.get("lastError"), Value::Null),
            "lastPolledAt": or(st.get("lastPolledAt"), Value::Null),
            "loadpoints": lps,
            "eos": {
                "optimizeEv": opt.get("eosOptimizeEv") == Some(&Value::Bool(true)),
                "control": opt.get("evEvccControl") == Some(&Value::Bool(true)),
                "loadpoint": nn(opt.get("evEvccLoadpoint"), json!(1)),
                "phases": nn(opt.get("evPhases"), json!(3)),
                "minCurrentA": nn(opt.get("evMinCurrentA"), json!(6)),
                "stopMode": or(opt.get("evStopMode"), json!("off")),
                "maxChargeW": nn(opt.get("evMaxChargeW"), json!(5000)),
                "capacityWh": nn(opt.get("evCapacityWh"), json!(50000)),
                "bridge": xv("bridge", Value::Null),
                "registration": xv("registration", Value::Null),
                "departure": Value::Object(dep)
            },
            "wallbox": wallbox
        }),
    )
}

fn is_int(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0
}

fn has(o: &Value, k: &str) -> bool {
    o.as_object().is_some_and(|m| m.contains_key(k))
}

fn is_http_url(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.starts_with("http://") || l.starts_with("https://")
}

/// Leer, fehlend oder `***` = unverändert.
fn keep(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty() || s == "***",
        _ => false,
    }
}

async fn evcc_post(req: Request, ctx: Ctx) -> Response {
    let actor = crate::auth::actor_context(&req);
    let body = match object_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    // Lesen, Zusammenführen, Prüfen, Speichern und Veröffentlichen unter der gemeinsamen Sperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(evcc_post_locked(ctx, actor, body)).await
}

async fn evcc_post_locked(ctx: Ctx, actor: Value, body: Value) -> Response {
    if let Some(u) = body.get("url").and_then(Value::as_str)
        && !trim(u).is_empty()
        && !is_http_url(trim(u))
    {
        return bad("url must be http(s)://…");
    }
    let mut lp = Value::Null;
    if let Some(v) = body.get("dashboardLoadpoint").filter(|v| !v.is_null() && v.as_str() != Some("")) {
        let n = to_number(Some(v));
        if !is_int(n) || !(1.0..=64.0).contains(&n) {
            return bad("dashboardLoadpoint must be 1..64");
        }
        lp = num(n);
    }
    let mut eos_patch: Option<Map<String, Value>> = None;
    if let Some(e) = body.get("eos").filter(|v| !v.is_null()) {
        if !(e.is_object() || e.is_array()) {
            return bad("eos must be an object");
        }
        eos_patch = Some(match parse_eos_patch(&ctx, e).await {
            Ok(p) => p,
            Err(r) => return r,
        });
    }
    let current = raw_cfg(&ctx);
    let mut next = current.clone();
    let mut kept_wb: Vec<&str> = Vec::new();
    if let Some(w) = body.get("wallbox").filter(|v| !v.is_null()) {
        match apply_wallbox(w, &current, &mut next) {
            Ok(k) => kept_wb = k,
            Err(r) => return r,
        }
    }
    if let Some(p) = &eos_patch {
        let o = obj_mut(&mut next, "optimizer");
        for (k, v) in p {
            o.insert(k.clone(), v.clone());
        }
    }
    let ev = obj_mut(&mut next, "evcc");
    ev.remove("enabled");
    ev.remove("holdValueW");
    ev.remove("releaseValueW");
    let url_val = match body.get("url") {
        None | Some(Value::Null) => or(ev.get("url"), json!("")),
        Some(v) => v.clone(),
    };
    let url_s = utf16_prefix(trim(&to_js_string(Some(&url_val))), 256);
    let url_s = keep_if_redacted(url_s, g(&current, &["evcc", "url"]));
    ev.insert("url".into(), url_s.clone().into());
    ev.insert("dashboardLoadpoint".into(), lp.clone());
    let dropped = crate::config_redaction::drop_secrets_for_changed_targets(&mut next, &current, &kept_wb);
    if !dropped.is_empty() {
        push_log(&ctx, "config_secret_dropped_target_changed", json!({ "paths": dropped }), Some(&actor), None);
    }
    let wallbox_type = or(g(&next, &["wallbox", "type"]), Value::Null);
    // Der neue Ladepunkt des ersten Autos darf nicht zu einem weiteren Auto gehören (sonst ließe sich später nichts mehr speichern).
    if let Some((code, detail)) = crate::config_model::ev_cars_save_error(&next) {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": code, "detail": detail }));
    }
    if let Err(r) = save(&ctx, next, "evcc_config_save_error").await {
        return r;
    }
    push_log(
        &ctx,
        "evcc_config_saved",
        json!({ "urlSet": !url_s.is_empty(), "dashboardLoadpoint": lp, "eos": eos_patch.map_or(Value::Null, Value::Object), "wallboxType": wallbox_type }),
        Some(&actor),
        None,
    );
    json(StatusCode::OK, &json!({ "ok": true, "url": url_s, "dashboardLoadpoint": lp }))
}

/// Node `parseEvDeparturePatch`-Teil von POST /api/evcc/config: prüft den `eos`-Block und baut den Optimizer-Patch.
async fn parse_eos_patch(ctx: &Ctx, e: &Value) -> Result<Map<String, Value>, Response> {
    let mut p = Map::new();
    if has(e, "optimizeEv") {
        p.insert("eosOptimizeEv".into(), (e["optimizeEv"] == true).into());
    }
    if has(e, "control") {
        p.insert("evEvccControl".into(), (e["control"] == true).into());
    }
    if has(e, "loadpoint") {
        let v = to_number(e.get("loadpoint"));
        if !is_int(v) || !(1.0..=64.0).contains(&v) {
            return Err(bad("eos.loadpoint must be 1..64"));
        }
        p.insert("evEvccLoadpoint".into(), num(v));
    }
    if has(e, "phases") {
        let v = to_number(e.get("phases"));
        if v != 1.0 && v != 3.0 {
            return Err(bad("eos.phases must be 1 or 3"));
        }
        p.insert("evPhases".into(), num(v));
    }
    if has(e, "minCurrentA") {
        let v = to_number(e.get("minCurrentA"));
        if !v.is_finite() || !(6.0..=32.0).contains(&v) {
            return Err(bad("eos.minCurrentA must be 6..32"));
        }
        p.insert("evMinCurrentA".into(), num(v));
    }
    if has(e, "stopMode") {
        match e["stopMode"].as_str() {
            Some(m @ ("off" | "pv" | "minpv")) => {
                p.insert("evStopMode".into(), m.into());
            }
            _ => return Err(bad("eos.stopMode must be off|pv|minpv")),
        }
    }
    if let Some(d) = e.get("departure").filter(|v| !v.is_null()) {
        let mut opt = raw_cfg(ctx).get("optimizer").filter(|v| v.is_object()).cloned().unwrap_or(json!({}));
        for (k, v) in &p {
            opt[k] = v.clone();
        }
        // Node `parseEvDeparturePatch` (`dvhub-ev` `services/optimizer/ev-departure.js`).
        match services()
            .action("ev.parseDeparturePatch", &json!({ "departure": d, "label": "eos.departure", "opt": opt, "nowMs": ctx.clock.now_ms() }))
            .await
        {
            Ok(r) if r.get("ok") == Some(&Value::Bool(true)) => {
                if let Some(Value::Object(pp)) = r.get("patch") {
                    for (k, v) in pp {
                        p.insert(k.clone(), v.clone());
                    }
                }
            }
            Ok(r) => return Err(bad(to_js_string(Some(&or(r.get("error"), json!("eos.departure ungültig")))))),
            Err(_) => return Err(json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "ok": false, "error": "ev_departure_unavailable" }))),
        }
    }
    if has(e, "capacityWh") {
        let v = to_number(e.get("capacityWh"));
        if !v.is_finite() || !(1000.0..=250_000.0).contains(&v) {
            return Err(bad("eos.capacityWh must be 1000..250000"));
        }
        p.insert("evCapacityWh".into(), num((v + 0.5).floor()));
    }
    if has(e, "maxChargeW") {
        let v = to_number(e.get("maxChargeW"));
        if !v.is_finite() || !(1000.0..=50_000.0).contains(&v) {
            return Err(bad("eos.maxChargeW must be 1000..50000"));
        }
        p.insert("evMaxChargeW".into(), num((v + 0.5).floor()));
    }
    Ok(p)
}

fn sub_obj<'a>(w: &'a Value, k: &str) -> Option<&'a Value> {
    w.get(k).filter(|v| v.is_object() || v.is_array())
}

/// Host-Einstellungen der Direkt-Wallboxen (Reihenfolge der Prüfungen wie in Node).
fn wallbox_host_patch(w: &Value, current: &Value) -> Result<Map<String, Value>, Response> {
    let sub = |k: &str| sub_obj(w, k);
    let mut host_patch = Map::new();
    for k in [
        "charx",
        "warp",
        "keba",
        "heidelberg",
        "bender",
        "salia",
        "peblar",
        "nrgkick",
        "abl",
        "smartwb",
        "nexblue",
        "smartevse",
        "em2go",
        "daheimladen",
        "schneider",
        "phoenix",
    ] {
        let Some(o) = sub(k) else { continue };
        let h = if dvhub_config::js::nullish(o.get("host")) { String::new() } else { host_only(o.get("host")) };
        if !h.is_empty() && !is_host(&h) {
            return Err(bad(format!("wallbox.{k}.host must be an address or hostname")));
        }
        let u = |d: f64, hi: f64| clamp_num(o.get("unitId"), d, 1.0, hi);
        let v = match k {
            "charx" => json!({ "host": h, "chargePoint": clamp_num(o.get("chargePoint"), 1.0, 1.0, 99.0) }),
            "keba" => json!({ "host": h, "model": if o.get("model").and_then(Value::as_str) == Some("p40") { "p40" } else { "p30" } }),
            "bender" => {
                json!({ "host": h, "unitId": u(1.0, 255.0), "variant": if o.get("variant").and_then(Value::as_str) == Some("4you") { "4you" } else { "omcci" } })
            }
            "heidelberg" | "em2go" => json!({ "host": h, "unitId": u(1.0, 255.0) }),
            "nrgkick" => {
                let old = g(current, &["wallbox", "nrgkick"]).filter(|v| v.is_object()).cloned().unwrap_or(json!({}));
                let cred = |f: &str, max: usize| if keep(o.get(f)) { or(old.get(f), json!("")) } else { Value::from(clip(o.get(f), max)) };
                json!({ "host": h, "username": cred("username", 128), "password": cred("password", 256) })
            }
            "abl" => json!({ "host": h, "outlet": if to_number(o.get("outlet")) == 2.0 { 2 } else { 1 } }),
            "nexblue" => json!({ "host": h, "unitId": u(200.0, 247.0) }),
            "daheimladen" | "schneider" => json!({ "host": h, "unitId": u(255.0, 255.0) }),
            _ => json!({ "host": h }),
        };
        host_patch.insert(k.into(), v);
    }
    Ok(host_patch)
}

/// Prüft den `wallbox`-Block und wendet ihn auf `next` an; liefert die Pfade, deren Geheimnis unverändert bleibt.
fn apply_wallbox(w: &Value, current: &Value, next: &mut Value) -> Result<Vec<&'static str>, Response> {
    let mut kept_wb: Vec<&'static str> = Vec::new();
    if !(w.is_object() || w.is_array()) {
        return Err(bad("wallbox must be an object"));
    }
    if has(w, "type") && !w["type"].as_str().is_some_and(is_wallbox_type) {
        let all: Vec<&str> = std::iter::once("evcc").chain(DIRECT_WALLBOX_TYPES).collect();
        return Err(bad(format!("wallbox.type must be {}", all.join("|"))));
    }
    let sub = |k: &str| w.get(k).filter(|v| v.is_object() || v.is_array());
    let owb = sub("openwb");
    let owb_host = owb.filter(|o| !dvhub_config::js::nullish(o.get("host"))).map(|o| host_only(o.get("host")));
    if owb_host.as_deref().is_some_and(|h| !h.is_empty() && !is_host(h)) {
        return Err(bad("wallbox.openwb.host must be an address or hostname"));
    }
    let ewb = sub("eebus");
    let ewb_ski = ewb
        .filter(|o| !dvhub_config::js::nullish(o.get("ski")))
        .map(|o| trim(&to_js_string(o.get("ski"))).to_lowercase().chars().filter(|c| !c.is_whitespace() && *c != ':').collect::<String>());
    if ewb_ski
        .as_deref()
        .is_some_and(|s| !s.is_empty() && !(s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())))
    {
        return Err(bad("wallbox.eebus.ski must be 40 hex characters"));
    }
    let oc = sub("ocpp");
    let oc_id =
        oc.filter(|o| !dvhub_config::js::nullish(o.get("chargePointId"))).map(|o| trim(&to_js_string(o.get("chargePointId"))).to_string());
    if oc_id.as_deref().is_some_and(|s| {
        !s.is_empty() && !(s.chars().count() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b".:_-".contains(&b)))
    }) {
        return Err(bad("wallbox.ocpp.chargePointId: Buchstaben, Ziffern, . _ : - (max. 64)"));
    }
    let oc_srv = oc.and_then(|o| o.get("server")).filter(|v| v.is_object() || v.is_array());
    let oc_port = oc_srv.and_then(|s| s.get("port")).filter(|p| !p.is_null() && p.as_str() != Some("")).map(|p| to_number(Some(p)));
    if oc_port.is_some_and(|p| !(is_int(p) && (1024.0..=65535.0).contains(&p))) {
        return Err(bad("ocpp.port must be 1024..65535"));
    }
    let host_patch = wallbox_host_patch(w, current)?;
    let v_unit_raw = g(w, &["victron", "unitId"]).filter(|v| !v.is_null() && v.as_str() != Some(""));
    if let Some(v) = v_unit_raw {
        let n = to_number(Some(v));
        if !(is_int(n) && (0.0..=247.0).contains(&n)) {
            return Err(bad("wallbox.victron.unitId must be 0..247"));
        }
    }
    let url_of = |k: &str| g(w, &[k, "url"]).filter(|v| !v.is_null()).map(|v| utf16_prefix(trim(&to_js_string(Some(v))), 256));
    let (oe_url, goe_url) = (url_of("openevse"), url_of("goe"));
    let url_ok = |u: &Option<String>| u.as_deref().is_none_or(|u| u.is_empty() || is_http_url(u));
    if !url_ok(&oe_url) || !url_ok(&goe_url) {
        return Err(bad("wallbox url must be http(s)://…"));
    }
    let wp_host = g(w, &["wattpilot", "host"]).filter(|v| !v.is_null()).map(|v| {
        let s = trim(&to_js_string(Some(v))).to_string();
        let low = s.to_ascii_lowercase();
        let s =
            ["wss://", "ws://", "https://", "http://"].iter().find(|p| low.starts_with(*p)).map_or(s.clone(), |p| s[p.len()..].to_string());
        let s = s.split('/').next().unwrap_or("").to_string();
        utf16_prefix(&s, 128)
    });
    if wp_host.as_deref().is_some_and(|h| !h.is_empty() && !is_host(h)) {
        return Err(bad("wallbox.wattpilot.host must be an address or hostname"));
    }
    // Anwenden (Node: wallboxPatch auf next.wallbox).
    let mut wb = next.get("wallbox").filter(|v| v.is_object()).cloned().unwrap_or(json!({}));
    for k in ["openevse", "goe", "wattpilot", "victron"] {
        obj_mut(&mut wb, k);
    }
    if let Some(t) = w.get("type").filter(|v| truthy(Some(v))) {
        wb["type"] = t.clone();
    }
    if let Some(v) = v_unit_raw {
        wb["victron"]["unitId"] = num(to_number(Some(v)));
    }
    if let Some(o) = owb {
        wb["openwb"] = json!({ "host": owb_host.clone().unwrap_or_default(), "mode": if o.get("mode").and_then(Value::as_str) == Some("secondary") { "secondary" } else { "pro" }, "chargepoint": if to_number(o.get("chargepoint")) == 1.0 { 1 } else { 0 } });
    }
    if let Some(o) = ewb {
        wb["eebus"] =
            json!({ "ski": ewb_ski.clone().unwrap_or_default(), "phases": if to_number(o.get("phases")) == 1.0 { 1 } else { 3 } });
    }
    for (k, v) in host_patch {
        wb[k.as_str()] = v;
    }
    if let Some(o) = oc {
        wb["ocpp"] =
            json!({ "chargePointId": oc_id.clone().unwrap_or_default(), "connectorId": clamp_num(o.get("connectorId"), 1.0, 1.0, 9.0) });
    }
    if let Some(s) = oc_srv {
        let mut o =
            next.get("ocpp").filter(|v| v.is_object()).cloned().unwrap_or(json!({ "enabled": false, "port": 8889, "password": "" }));
        o["enabled"] = (s.get("enabled") == Some(&Value::Bool(true))).into();
        if let Some(p) = oc_port {
            o["port"] = num(p);
        }
        if !keep(s.get("password")) {
            o["password"] = utf16_prefix(&to_js_string(s.get("password")), 128).into();
        }
        next["ocpp"] = o;
    }
    if let Some(h) = wp_host {
        wb["wattpilot"]["host"] = h.into();
    }
    if let Some(u) = oe_url {
        wb["openevse"]["url"] = u.into();
    }
    if let Some(u) = goe_url {
        wb["goe"]["url"] = u.into();
    }
    if !keep(g(w, &["openevse", "username"])) {
        wb["openevse"]["username"] = clip(g(w, &["openevse", "username"]), 128).into();
    }
    if !keep(g(w, &["openevse", "password"])) {
        wb["openevse"]["password"] = clip(g(w, &["openevse", "password"]), 256).into();
    }
    if !keep(g(w, &["wattpilot", "password"])) {
        wb["wattpilot"]["password"] = clip(g(w, &["wattpilot", "password"]), 256).into();
    }
    next["wallbox"] = wb;
    for (path, v) in [
        ("wallbox.openevse.username", g(w, &["openevse", "username"])),
        ("wallbox.openevse.password", g(w, &["openevse", "password"])),
        ("wallbox.wattpilot.password", g(w, &["wattpilot", "password"])),
        ("wallbox.nrgkick.username", g(w, &["nrgkick", "username"])),
        ("wallbox.nrgkick.password", g(w, &["nrgkick", "password"])),
    ] {
        if keep(v) {
            kept_wb.push(path);
        }
    }
    Ok(kept_wb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loxone_reihenfolge_wie_node() {
        let s = json!({ "dvControlValue": 1, "costs": { "a": 1 }, "timestamp": 5, "dvhub_control_source": "eos", "soc": null, "forcedOff": false, "dvhub_tesla": [1] });
        assert_eq!(
            loxone_lines(s.as_object().expect("o")),
            [
                "timestamp=5",
                "dvhub_control_source=eos",
                "dvControlValue=1",
                "soc=null",
                "forcedOff=false",
                "costs={\"a\":1}",
                "dvhub_tesla=[1]"
            ]
        );
    }

    #[test]
    fn hilfen() {
        assert!(is_host("192.168.1.5") && is_host("box.local:8080") && !is_host("a b") && !is_host("x:123456") && !is_host(""));
        assert_eq!(host_only(Some(&json!(" http://openwb.local/ "))), "openwb.local");
        assert_eq!(clean_prefix(" home assistant!/x ", "d"), "homeassistant/x");
        assert_eq!(clean_prefix("!!", "dvhub"), "dvhub");
        assert!(pvnode_nowcast(Some(&json!("Plus"))) && !pvnode_nowcast(Some(&json!("constructor"))));
        assert_eq!(
            mqtt_config_view(&json!({ "brokerUrl": "mqtt://user:pass@h.example:1883", "password": "x", "keepaliveSec": "30" }))["brokerUrl"],
            "mqtt://***:***@h.example:1883"
        );
        assert_eq!(mqtt_config_view(&json!({ "keepaliveSec": "30" }))["keepaliveSec"], 30);
        assert_eq!(mqtt_config_view(&Value::Null)["keepaliveSec"], Value::Null);
    }
}

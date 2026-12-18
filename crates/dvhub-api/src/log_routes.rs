//! `/api/log` (GET, POST) und `/api/log/dv-signals` (Node `routes-api.js` @84694cce) – Besitz `dvhub-api`.
//!
//! Zeilen wie Node `pushLog`: `{ ts, event, level, ...details }` (Details können die ersten drei überschreiben),
//! danach `level || 'info'`. Den Ringpuffer hält `dvhub_core::EventLog`.

use crate::hooks::services;
use crate::server_utils::{json, push_log, read_json_body, resolve_log_limit, severity_of};
use dvhub_config::js::{to_js_string, utf16_prefix};
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use dvhub_core::{Ctx, LogEntry, Severity};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    vec![
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/log"), AuthClass::LanOrToken, handler(get_log)),
        RouteDef::new("P15", Method::POST, PathMatch::Exact("/api/log"), AuthClass::LanOrToken, handler(post_log)),
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/log/dv-signals"), AuthClass::LanOrToken, handler(dv_signals))
            .lan_group("integrations"),
    ]
}

fn level_str(s: Severity) -> &'static str {
    match s {
        Severity::Debug => "debug",
        Severity::Info => "info",
        Severity::Warn => "warn",
        Severity::Error => "error",
        Severity::Critical => "critical",
    }
}

/// Eine Zeile wie Node `state.log` + `/api/log`-Abbildung.
pub fn log_row(e: &LogEntry) -> Value {
    let mut m = Map::new();
    m.insert("ts".into(), crate::server_utils::iso(e.ts_ms as f64).into());
    m.insert("event".into(), e.event.clone().into());
    m.insert("level".into(), level_str(e.severity).into());
    if let Value::Object(d) = &e.details {
        for (k, v) in d {
            m.insert(k.clone(), v.clone());
        }
    }
    if !dvhub_config::js::truthy(m.get("level")) {
        m.insert("level".into(), "info".into());
    }
    Value::Object(m)
}

fn query(req: &Request, key: &str) -> Option<String> {
    crate::auth::query_get(req.uri().query().unwrap_or(""), key)
}

async fn get_log(req: Request, ctx: Ctx) -> Response {
    let limit = resolve_log_limit(query(&req, "limit").as_deref(), 20, 200) as usize;
    let rows: Vec<Value> = ctx.events.recent(limit).iter().map(log_row).collect();
    json(StatusCode::OK, &json!({ "rows": rows }))
}

fn str_slice(v: Option<&Value>, n: usize) -> Value {
    match v {
        Some(Value::String(s)) => utf16_prefix(s, n).into(),
        _ => Value::Null,
    }
}

fn finite_num(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Number(n)) => Value::Number(n.clone()),
        _ => Value::Null,
    }
}

/// Node POST `/api/log` (Fehler der Oberfläche ins Protokoll).
async fn post_log(req: Request, ctx: Ctx) -> Response {
    let (_parts, body) = match read_json_body(req).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    if !body.is_object() {
        return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "json_body_required" }));
    }
    let or = |k: &str, d: &str| {
        let v = body.get(k);
        if dvhub_config::js::truthy(v) { to_js_string(v) } else { d.to_string() }
    };
    let level = utf16_prefix(&or("level", "error"), 16);
    let source = utf16_prefix(&or("source", "frontend"), 32);
    let push_level = if ["debug", "info", "warn", "error"].contains(&level.as_str()) { level.as_str() } else { "error" };
    let details = json!({
        "source": source,
        "page": str_slice(body.get("page"), 200),
        "type": str_slice(body.get("type"), 64),
        "widget": str_slice(body.get("widget"), 64),
        "message": str_slice(body.get("message"), 500),
        "reason": str_slice(body.get("reason"), 500),
        "filename": str_slice(body.get("filename"), 200),
        "lineno": finite_num(body.get("lineno")),
        "colno": finite_num(body.get("colno")),
        "stack": str_slice(body.get("stack"), 4000),
    });
    push_log(&ctx, &format!("frontend_{push_level}"), details, None, Some(severity_of(push_level)));
    json(StatusCode::OK, &json!({ "ok": true }))
}

/// Node `Math.min(2000, Math.max(1, Number(limit) || 200))`: nur `NaN` und `0` fallen auf 200 zurück, `Infinity`
/// (truthy) wird auf 2000, `-Infinity` auf 1 begrenzt.
fn signals_limit(raw: Option<&str>) -> usize {
    let n = dvhub_config::js::string_to_number(raw.unwrap_or(""));
    let n = if n.is_nan() || n == 0.0 { 200.0 } else { n };
    n.clamp(1.0, 2000.0) as usize
}

/// Node `/api/log/dv-signals`: Steuerereignisse aus der Datenbank (`dvhub-store`).
async fn dv_signals(req: Request, ctx: Ctx) -> Response {
    let _ = &ctx;
    let limit = signals_limit(query(&req, "limit").as_deref());
    let event_type = query(&req, "type").filter(|s| !s.is_empty());
    match services().list_control_events(limit, event_type.as_deref()).await {
        None => json(StatusCode::SERVICE_UNAVAILABLE, &json!({ "ok": false, "error": "telemetry store not available" })),
        Some(Ok(rows)) => {
            let total = rows.len();
            json(StatusCode::OK, &json!({ "ok": true, "rows": rows, "total": total }))
        }
        Some(Err(e)) => json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_limit_wie_node() {
        for (raw, soll) in [
            (None, 200),
            (Some("abc"), 200),
            (Some("0"), 200),
            (Some("-5"), 1),
            (Some("5000"), 2000),
            (Some("Infinity"), 2000),
            (Some("-Infinity"), 1),
            (Some("7"), 7),
        ] {
            assert_eq!(signals_limit(raw), soll, "{raw:?}");
        }
    }

    #[test]
    fn zeile_wie_node() {
        let e = LogEntry { ts_ms: 0, event: "x".into(), details: json!({"level": "", "a": 1}), severity: Severity::Warn, actor: None };
        assert_eq!(log_row(&e), json!({"ts": "1970-01-01T00:00:00.000Z", "event": "x", "level": "info", "a": 1}));
        let e = LogEntry { ts_ms: 0, event: "y".into(), details: Value::Null, severity: Severity::Critical, actor: None };
        assert_eq!(log_row(&e)["level"], "critical");
    }
}

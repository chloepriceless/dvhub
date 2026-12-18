//! `routes-api.js:8508` `POST /api/curtailment/recalibrate` und `:8536` `GET /api/curtailment/preview` @84694cce.
//! Die Routen sprechen den Dienst über den Bus (Ziel `curtailment`); ohne Dienst wie Node ohne
//! `ctx.curtailmentService`: 503 `curtailment service not available`.

use crate::curtailment_service::{BUS_TARGET, iso, js_date_parse};
use crate::js::{js_num, path};
use dvhub_core::bus::{Command, CommandError, CommandOrigin};
use dvhub_core::events::Severity;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, handler, json};
use dvhub_core::{Ctx, RouteDef};
use http::{Method, StatusCode};
use serde_json::{Value, json as j};
use std::time::Duration;

/// Antwortfrist am Bus: die Route wartet höchstens 9 s auf den Lauf (danach 202), die Vorschau rechnet ohne Frist in
/// Node – hier großzügig 10 min.
const RECAL_TIMEOUT: Duration = Duration::from_secs(60);
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(600);

/// `url.searchParams.get(key)` (Prozent- und `+`-Dekodierung).
pub fn query_get(query: &str, key: &str) -> Option<String> {
    query.split('&').filter(|s| !s.is_empty()).find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (decode(k) == key).then(|| decode(v))
    })
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                Ok(x) => {
                    out.push(x);
                    i += 2;
                }
                Err(_) => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unavailable() -> Response {
    json(StatusCode::SERVICE_UNAVAILABLE, &j!({"ok": false, "error": "curtailment service not available"}))
}

async fn recalibrate(req: Request, ctx: Ctx) -> Response {
    let q = req.uri().query().unwrap_or("").to_string();
    let cfg = ctx.config.effective();
    let lb = path(&cfg, "forecast.ghiCalibrationLookbackDays").map_or(f64::NAN, |v| js_num(Some(v)));
    let lookback = if lb.is_finite() && lb != 0.0 { lb } else { 270.0 };
    let now = ctx.clock.now_ms() as f64;
    let from_q = query_get(&q, "from");
    let to_q = query_get(&q, "to");
    let cal_from = from_q.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| iso(now - lookback * 86_400_000.0)[..10].to_string());
    let cal_to = to_q.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| iso(now + 86_400_000.0)[..10].to_string());
    if js_date_parse(&cal_from).is_none() || js_date_parse(&cal_to).is_none() {
        return json(StatusCode::BAD_REQUEST, &j!({"ok": false, "error": "invalid_window"}));
    }
    let strict = from_q.is_some() || to_q.is_some();
    let cmd = Command::new(
        "curtailment_request",
        j!({"calFrom": cal_from, "calTo": cal_to, "strict": strict}),
        CommandOrigin::Internal("routes"),
    );
    match ctx.bus.call(BUS_TARGET, cmd, RECAL_TIMEOUT).await {
        Ok(r) => {
            if r.get("running") == Some(&Value::Bool(true)) {
                return json(StatusCode::ACCEPTED, &r);
            }
            if r.get("error").and_then(Value::as_str) == Some("recalibration_busy") {
                return json(StatusCode::CONFLICT, &r);
            }
            let ok = r.get("ok") == Some(&Value::Bool(true));
            json(if ok { StatusCode::OK } else { StatusCode::UNPROCESSABLE_ENTITY }, &r)
        }
        Err(CommandError::NoTarget(_) | CommandError::Closed(_)) => unavailable(),
        Err(e) => {
            ctx.events.push("curtail_recalibrate_error", j!({"error": error_text(&e)}), Severity::Error);
            json(StatusCode::INTERNAL_SERVER_ERROR, &j!({"ok": false, "error": "recalibrate_failed"}))
        }
    }
}

fn error_text(e: &CommandError) -> String {
    match e {
        CommandError::Rejected { error, .. } => error.clone(),
        other => other.to_string(),
    }
}

async fn preview(req: Request, ctx: Ctx) -> Response {
    let q = req.uri().query().unwrap_or("").to_string();
    let (Some(from), Some(to)) = (query_get(&q, "from").filter(|s| !s.is_empty()), query_get(&q, "to").filter(|s| !s.is_empty())) else {
        return json(StatusCode::BAD_REQUEST, &j!({"ok": false, "error": "invalid_window"}));
    };
    if js_date_parse(&from).is_none() || js_date_parse(&to).is_none() {
        return json(StatusCode::BAD_REQUEST, &j!({"ok": false, "error": "invalid_window"}));
    }
    let cmd = Command::new("curtailment_compute", j!({"from": from, "to": to}), CommandOrigin::Internal("routes"));
    match ctx.bus.call(BUS_TARGET, cmd, PREVIEW_TIMEOUT).await {
        Ok(r) => {
            let ok = r.get("ok") == Some(&Value::Bool(true));
            json(if ok { StatusCode::OK } else { StatusCode::UNPROCESSABLE_ENTITY }, &r)
        }
        Err(CommandError::NoTarget(_) | CommandError::Closed(_)) => unavailable(),
        Err(e) => {
            ctx.events.push("curtail_preview_error", j!({"error": error_text(&e)}), Severity::Error);
            json(StatusCode::INTERNAL_SERVER_ERROR, &j!({"ok": false, "error": "preview_failed"}))
        }
    }
}

/// Die beiden Routen (Auth/LAN-Gruppe wie `schema/routes.json`).
pub fn routes() -> Vec<RouteDef> {
    vec![
        RouteDef::new(crate::PACKAGE, Method::GET, PathMatch::Exact("/api/curtailment/preview"), AuthClass::LanOrToken, handler(preview))
            .lan_group("history"),
        RouteDef::new(
            crate::PACKAGE,
            Method::POST,
            PathMatch::Exact("/api/curtailment/recalibrate"),
            AuthClass::LanOrToken,
            handler(recalibrate),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suchparameter_wie_urlsearchparams() {
        assert_eq!(query_get("from=2026-01-01&to=2026-02-01", "to").as_deref(), Some("2026-02-01"));
        assert_eq!(query_get("from=2026-01-01T00%3A00%3A00%2B01%3A00", "from").as_deref(), Some("2026-01-01T00:00:00+01:00"));
        assert_eq!(query_get("a=b+c", "a").as_deref(), Some("b c"));
        assert_eq!(query_get("from", "from").as_deref(), Some(""));
        assert_eq!(query_get("x=1", "from"), None);
        assert_eq!(query_get("a=%zz", "a").as_deref(), Some("%zz"));
    }
}

//! `server-utils.js` @84694cce (Teile, die die Routen dieses Pakets brauchen) und die Antwort-Helfer von
//! `routes-api.js` (`json`, `downloadJson`, `readJsonBody`).

use axum::body::Body;
use dvhub_core::http::{Request, Response, SECURITY_HEADERS};
use http::{HeaderValue, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::Value;

/// `MAX_BODY_BYTES` (256 KB); liegt in `dvhub_core::http`.
pub use dvhub_core::http::{MAX_BODY_BYTES, actor_from_json, read_json_body};

fn with_security(mut r: Response) -> Response {
    for (k, v) in SECURITY_HEADERS {
        if let (Ok(n), Ok(v)) = (header::HeaderName::try_from(*k), HeaderValue::from_str(v)) {
            r.headers_mut().insert(n, v);
        }
    }
    r
}

/// Node `json(res, code, payload)`: `JSON.stringify` (JS-Zahlen, Schlüsselfolge) + Sicherheits-Kopfzeilen.
pub fn json(status: StatusCode, v: &Value) -> Response {
    let mut r = Response::new(Body::from(dvhub_config::js::stringify(Some(v))));
    *r.status_mut() = status;
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    with_security(r)
}

/// Node `downloadJson(res, filename, payload)`: `JSON.stringify(payload, null, 2)` als Anhang.
pub fn download_json(filename: &str, v: &Value) -> Response {
    let body = dvhub_config::js::stringify_pretty(v);
    let len = body.len();
    let mut r = Response::new(Body::from(body));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    with_security(r)
}

/// `resolveLogLimit(raw, default, max)`.
pub fn resolve_log_limit(raw: Option<&str>, default: u64, max: u64) -> u64 {
    let n = raw.map_or(0.0, dvhub_config::js::string_to_number);
    if !n.is_finite() || n <= 0.0 {
        return default;
    }
    (n.floor() as u64).min(max)
}

/// Prozess-Start (Node `process.uptime()`); [`crate::routes`] setzt ihn beim Einhängen.
static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Startzeitpunkt festhalten (erster Aufruf gewinnt).
pub fn mark_started() {
    let _ = STARTED.get_or_init(std::time::Instant::now);
}

/// Node `process.uptime()` in Sekunden.
pub fn uptime_s() -> f64 {
    STARTED.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}

pub use dvhub_types::jsdate::iso_f64 as iso;

/// Node `fmtTs(ts)`: ISO-Zeit oder `-`.
pub fn fmt_ts(ts: Option<&Value>) -> String {
    match ts {
        Some(v) if dvhub_config::js::truthy(Some(v)) => {
            let n = dvhub_config::js::to_number(Some(v));
            dvhub_types::tz::iso_string(n).unwrap_or_else(|| "-".into())
        }
        _ => "-".into(),
    }
}

/// Node `pushLog(event, details, { ...actorContext(req), severity })` ([`dvhub_core::http::push_log`]) und der
/// Protokoll-Zähler (`dvhub-api`).
pub fn push_log(ctx: &dvhub_core::Ctx, event: &str, details: Value, actor: Option<&Value>, severity: Option<dvhub_core::Severity>) {
    dvhub_core::http::push_log(ctx, event, details, actor, severity);
    crate::metrics::audit_log_entry(event);
}

/// Schwere aus dem Node-Level-Text (`debug|info|warn|error|critical`, sonst info).
pub fn severity_of(level: &str) -> dvhub_core::Severity {
    dvhub_core::events::severity_all_levels(Some(level))
}

/// `url.searchParams.get(key)`.
pub fn query_param(req: &Request, key: &str) -> Option<String> {
    crate::auth::query_get(req.uri().query().unwrap_or(""), key)
}

/// `Object.fromEntries(url.searchParams)` (letzter Wert je Schlüssel gewinnt, Stelle des ersten Auftretens).
pub fn query_object(req: &Request) -> Value {
    let mut m = serde_json::Map::new();
    for kv in req.uri().query().unwrap_or("").split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        m.insert(crate::auth::decode_form(k).into_owned(), Value::String(crate::auth::decode_form(v).into_owned()));
    }
    Value::Object(m)
}

/// Node `parseBody(req)`: leer → `{}`, kaputt → Fehler `invalid JSON body`, zu groß → `body too large`.
pub async fn parse_body(req: Request) -> Result<Value, String> {
    let (_p, body) = req.into_parts();
    let bytes = match http_body_util::Limited::new(body, MAX_BODY_BYTES).collect().await {
        Ok(b) => b.to_bytes(),
        Err(_) => return Err("body too large".into()),
    };
    if bytes.is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    match dvhub_config::load::parse_json_text(&String::from_utf8_lossy(&bytes)) {
        Ok(v) => {
            crate::support_audit::record_body_keys(&v);
            Ok(v)
        }
        Err(_) => Err("invalid JSON body".into()),
    }
}

/// `Date.parse` für die ISO-Formen, die DVhub selbst schreibt (`YYYY-MM-DD`, `YYYY-MM-DDTHH:MM[:SS[.sss]][Z|±HH:MM]`;
/// ohne Zone wie V8 als Ortszeit – hier UTC, die Box läuft auf der eingestellten Zone und schreibt immer `Z`).
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let x = b.get(r)?;
        if x.iter().all(u8::is_ascii_digit) { std::str::from_utf8(x).ok()?.parse().ok() } else { None }
    };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let days = dvhub_types::tz::days_from_civil(y, mo as u32, d as u32);
    if b.len() == 10 {
        return Some(days * 86_400_000);
    }
    if b.get(10) != Some(&b'T') || b.get(13) != Some(&b':') {
        return None;
    }
    let (h, mi) = (num(11..13)?, num(14..16)?);
    let mut i = 16;
    let mut sec = 0;
    let mut ms = 0;
    if b.get(i) == Some(&b':') {
        sec = num(17..19)?;
        i = 19;
        if b.get(i) == Some(&b'.') {
            let start = i + 1;
            let mut j = start;
            while b.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
            if j == start {
                return None;
            }
            let frac = std::str::from_utf8(&b[start..j.min(start + 3)]).ok()?;
            ms = format!("{frac:0<3}").parse().ok()?;
            i = j;
        }
    }
    if h > 24 || mi > 59 || sec > 59 {
        return None;
    }
    let mut off = 0;
    match b.get(i) {
        None | Some(b'Z') if b.len() <= i + 1 => {}
        Some(c @ (b'+' | b'-')) if b.len() == i + 6 && b[i + 3] == b':' => {
            let o = num(i + 1..i + 3)? * 60 + num(i + 4..i + 6)?;
            off = if *c == b'+' { o } else { -o };
        }
        _ => return None,
    }
    Some(days * 86_400_000 + h * 3_600_000 + mi * 60_000 + sec * 1000 + ms - off * 60_000)
}

/// Node `installerHasValidBearer(req)` (`/^Bearer\s+(.+)$/i`, zeitkonstant).
pub fn installer_has_valid_bearer(h: &http::HeaderMap, cfg: &Value) -> bool {
    let Some(want) = cfg.get("apiToken").and_then(Value::as_str).filter(|s| !s.is_empty()) else { return false };
    let a = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
    if a.len() < 7 || !a[..6].eq_ignore_ascii_case("bearer") {
        return false;
    }
    let rest = &a[6..];
    let got = rest.trim_start_matches(|c: char| c.is_whitespace());
    if got.len() == rest.len() || got.is_empty() {
        return false;
    }
    crate::auth::ct_eq(got.as_bytes(), want.as_bytes())
}

/// Node-Fehlerweg in `server.js` (geworfener Fehler ohne `statusCode`): Ereignis `route_dispatch_error`, 500
/// `{ error: 'internal server error' }`.
pub fn dispatch_error(ctx: &dvhub_core::Ctx, method: &str, path: &str, err: &str) -> Response {
    push_log(
        ctx,
        "route_dispatch_error",
        serde_json::json!({ "path": path, "method": method, "error": err, "statusCode": 500 }),
        None,
        None,
    );
    json(http::StatusCode::INTERNAL_SERVER_ERROR, &serde_json::json!({ "error": "internal server error" }))
}

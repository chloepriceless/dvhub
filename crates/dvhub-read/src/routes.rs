//! Routen von `dvhub-read` (`routes-api.js` @ 84694cce): `GET /api/telemetry/series`, `GET /api/victron/devices`,
//! `POST /api/victron/devices/scan`.
//!
//! * `/api/telemetry/series` fragt den Telemetrie-Speicher über den Port [`dvhub_core::ports::TelemetryQuery`] (`dvhub-store`
//!   setzt ein, Node `ctx.telemetryStore.querySeries`). Ohne Speicher (Port meldet `NotYet`) 503 `telemetry store
//!   not available`. Abweichung A-P05-26: Node prüft den Speicher vor den Parametern; der Port kennt (noch) keine
//!   Verfügbarkeitsabfrage, darum kommen 400er hier zuerst. Den gestreamten Weg (`iterateSeriesBuckets`, feine
//!   Fenster bis 1,5 Mio. Felder) bietet der Port nicht – hier immer der ungestreamte mit 100 000 Zeilen.
//! * `/api/victron/devices*` sprechen den GX-Dienst über den Befehlsbus ([`crate::victron_gx_devices::BUS_TARGET`]);
//!   ohne Dienst 503 `victron_gx_unavailable`. GET gibt den gemeinsamen UI-Nonce aus (`uiToken`,
//!   `ctx.ports.ui_nonce`), der Scan prüft ihn wie Node im Handler (oder Bearer = `apiToken`) → 403
//!   `ui_token_required`.

use crate::victron_gx_devices::BUS_TARGET;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, error_json, handler, json};
use dvhub_core::{Command, CommandError, CommandOrigin, Ctx};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

/// `MAX_TELEMETRY_SCAN_SLOTS` (gestreamter Weg).
pub const MAX_TELEMETRY_SCAN_SLOTS: f64 = 1_500_000.0;
/// `MAX_TELEMETRY_SERIES_ROWS` (nicht gestreamter Weg).
pub const MAX_TELEMETRY_SERIES_ROWS: f64 = 100_000.0;
/// `MAX_BODY_BYTES` (server-utils.js).
pub const MAX_BODY_BYTES: usize = 256 * 1024;

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    vec![
        RouteDef::new("P05", Method::GET, PathMatch::Exact("/api/telemetry/series"), AuthClass::LanOrToken, handler(telemetry_series))
            .lan_group("history"),
        RouteDef::new("P05", Method::GET, PathMatch::Exact("/api/victron/devices"), AuthClass::LanOrToken, handler(gx_devices))
            .lan_group("integrations"),
        RouteDef::new("P05", Method::POST, PathMatch::Exact("/api/victron/devices/scan"), AuthClass::UiToken, handler(gx_scan)),
    ]
}

/// Ergebnis der Parameterprüfung von `/api/telemetry/series`.
#[derive(Debug, Clone, PartialEq)]
pub enum SeriesQuery {
    /// Abfrage zulässig: Reihen, Fenster in s, gestreamt.
    Ok { keys: Vec<String>, max_res: f64, bucket_sec: f64, streamed: bool },
    /// 400 mit Node-Körper.
    Reject(Value),
}

/// Parameterprüfung wie Node (Schlüsselzahl, Zeitstempel, Scan-Grenze). `start_ms`/`end_ms`: bereits aufgelöste
/// Grenzen (`None` = nicht parsebar), `bad_ts`: ein übergebener Zeitstempel war ungültig; `stream_buckets`: die
/// Fenster, die der Speicher streamen kann (`STREAM_BUCKET_SECONDS`, leer ohne `iterateSeriesBuckets`).
pub fn validate_series_query(
    keys_param: Option<&str>,
    bad_ts: bool,
    start_ms: Option<f64>,
    end_ms: Option<f64>,
    max_resolution: Option<&str>,
    stream_buckets: &[f64],
) -> SeriesQuery {
    let keys: Vec<String> = keys_param
        .filter(|k| !k.is_empty())
        .unwrap_or("battery_soc_pct")
        .split(',')
        .map(|k| dvhub_config::js::trim(k).to_string())
        .filter(|k| !k.is_empty())
        .collect();
    if keys.len() > 50 {
        return SeriesQuery::Reject(json!({ "ok": false, "error": "too_many_keys" }));
    }
    if bad_ts {
        return SeriesQuery::Reject(json!({ "ok": false, "error": "invalid_timestamp" }));
    }
    let mr = dvhub_config::js::string_to_number(max_resolution.unwrap_or(""));
    let max_res = if mr == 0.0 || mr.is_nan() { 900.0 } else { mr };
    let streamed = stream_buckets.contains(&max_res);
    let bucket_sec = if streamed { max_res } else { 900f64.min(1f64.max(dvhub_types::js::math_round(max_res))) };
    let step_ms = 1f64.max(bucket_sec) * 1000.0;
    let limit = if streamed { MAX_TELEMETRY_SCAN_SLOTS } else { MAX_TELEMETRY_SERIES_ROWS };
    let span = end_ms.filter(|x| x.is_finite()).unwrap_or(0.0) - start_ms.filter(|x| x.is_finite()).unwrap_or(0.0);
    let total = (span / step_ms).ceil() * (keys.len().max(1) as f64);
    if !total.is_finite() || total < 0.0 || total > limit {
        return SeriesQuery::Reject(json!({
            "ok": false, "error": "scan_too_large", "limit": dvhub_config::js::num(limit),
            "requested": if total.is_finite() { dvhub_config::js::num(total) } else { Value::Null },
        }));
    }
    SeriesQuery::Ok { keys, max_res, bucket_sec, streamed }
}

pub use dvhub_core::http::search_get;

/// `parseIsoOrNull(s)`: leer → `Ok(None)`, ungültig → `Err(())`, sonst ISO-Zeit (`toISOString`).
fn parse_iso_or_null(s: Option<&str>) -> Result<Option<String>, ()> {
    match s.filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => dvhub_types::jsdate::date_parse(s).map(|ms| Some(dvhub_types::jsdate::iso(ms))).ok_or(()),
    }
}

/// `new Date(y, m, d + plus).toISOString()` zum heutigen Ortstag in der Zone der Anlage (`schedule.timezone`, Node
/// `process.env.TZ`); eine Zone ohne bekannte Regel rechnet wie Berlin.
fn local_day_start_iso(now_ms: i64, plus_days: i64) -> String {
    use dvhub_types::zones;
    let tz = dvhub_config::system_timezone::process_time_zone().lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let tz = tz.filter(|z| zones::is_known_zone(z)).unwrap_or_else(|| zones::BERLIN.into());
    let today = zones::local_date(now_ms, &tz);
    zones::add_days(&today, plus_days)
        .and_then(|d| zones::local_midnight(&d, &tz))
        .map(|(ms, _)| dvhub_types::jsdate::iso(ms))
        .unwrap_or_default()
}

async fn telemetry_series(req: Request, ctx: Ctx) -> Response {
    let store = ctx.ports.telemetry_query.get();
    // Node: `if (!ctx.telemetryStore?.querySeries) return 503` – vor allen Parametern.
    if !store.available() {
        return error_json(StatusCode::SERVICE_UNAVAILABLE, "telemetry store not available", None);
    }
    let q = req.uri().query().unwrap_or("").to_string();
    let get = |k: &str| search_get(&q, k);
    let start_raw = parse_iso_or_null(get("start").as_deref());
    let end_raw = parse_iso_or_null(get("end").as_deref());
    let bad_ts = start_raw.is_err() || end_raw.is_err();
    let now = ctx.clock.now_ms();
    let start = start_raw.ok().flatten().unwrap_or_else(|| local_day_start_iso(now, 0));
    let end = end_raw.ok().flatten().unwrap_or_else(|| local_day_start_iso(now, 1));
    let ms = |s: &str| dvhub_types::jsdate::date_parse(s).map(|x| x as f64);
    let validate = |buckets: &[f64]| {
        validate_series_query(get("keys").as_deref(), bad_ts, ms(&start), ms(&end), get("maxResolution").as_deref(), buckets)
    };
    let stream_buckets: Vec<f64> = dvhub_core::ports::STREAM_BUCKET_SECONDS.iter().map(|b| *b as f64).collect();
    let (keys, max_res, bucket_sec) = match validate(&stream_buckets) {
        SeriesQuery::Reject(body) => return json(StatusCode::BAD_REQUEST, &body),
        SeriesQuery::Ok { keys, max_res, streamed: true, .. } => {
            // Node `streamed = !!iterateSeriesBuckets && STREAM_BUCKET_SECONDS.has(maxRes)`.
            match store.iterate_series_buckets(&keys, &start, &end, max_res as i64) {
                Some(rx) => return stream_series(rx, keys, start, end, max_res).await,
                // Ablage ohne gestreamten Weg: Prüfung wie Node ohne `iterateSeriesBuckets`.
                None => match validate(&[]) {
                    SeriesQuery::Reject(body) => return json(StatusCode::BAD_REQUEST, &body),
                    SeriesQuery::Ok { keys, max_res, bucket_sec, .. } => (keys, max_res, bucket_sec),
                },
            }
        }
        SeriesQuery::Ok { keys, max_res, bucket_sec, .. } => (keys, max_res, bucket_sec),
    };
    match store.query_series(&keys, &start, &end, Some(max_res as i64), Some(bucket_sec as i64)).await {
        Ok(rows) => {
            json(StatusCode::OK, &json!({ "ok": true, "keys": keys, "start": start, "end": end, "total": rows.len(), "data": rows }))
        }
        Err(dvhub_core::ports::PortError::NotYet(_)) => error_json(StatusCode::SERVICE_UNAVAILABLE, "telemetry store not available", None),
        Err(e) => error_json(StatusCode::INTERNAL_SERVER_ERROR, &port_text(&e), None),
    }
}

/// Antwort-Körper aus einem Kanal (gestreamte Telemetrie-Reihen).
struct ChanBody(tokio::sync::mpsc::Receiver<bytes::Bytes>);

impl http_body::Body for ChanBody {
    type Data = bytes::Bytes;
    type Error = std::convert::Infallible;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        self.0.poll_recv(cx).map(|o| o.map(|b| Ok(http_body::Frame::data(b))))
    }
}

/// Node `streamTelemetrySeries`: Kopf erst mit dem ersten Paket; ohne Paket die kleine JSON-Antwort, Fehler vor dem
/// ersten Paket → 500, danach sauber abschließen mit `"ok":false,"error"`. Trennt der Client, endet die Abfrage
/// (der Kanal zur Ablage wird fallen gelassen). Ohne gzip (A-P05-30).
async fn stream_series(
    mut rx: tokio::sync::mpsc::Receiver<dvhub_core::ports::PortResult<Vec<Value>>>,
    keys: Vec<String>,
    start: String,
    end: String,
    bucket: f64,
) -> Response {
    let resolution = dvhub_config::js::num(bucket);
    let first = match rx.recv().await {
        None => {
            return json(
                StatusCode::OK,
                &json!({ "ok": true, "keys": keys, "start": start, "end": end, "resolution": resolution, "total": 0, "data": [] }),
            );
        }
        Some(Err(e)) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, &port_text(&e), None),
        Some(Ok(rows)) => rows,
    };
    let (tx, body_rx) = tokio::sync::mpsc::channel::<bytes::Bytes>(4);
    let head = format!(
        "{{\"ok\":true,\"keys\":{},\"start\":{},\"end\":{},\"resolution\":{},\"data\":[",
        Value::from(keys),
        Value::from(start),
        Value::from(end),
        resolution
    );
    tokio::spawn(async move {
        let mut total = 0usize;
        let chunk = |rows: &[Value], total: &mut usize| {
            let mut c = String::new();
            for r in rows {
                if *total > 0 {
                    c.push(',');
                }
                c.push_str(&r.to_string());
                *total += 1;
            }
            c
        };
        let mut out = head;
        out.push_str(&chunk(&first, &mut total));
        if tx.send(bytes::Bytes::from(out)).await.is_err() {
            return;
        }
        let tail = loop {
            match rx.recv().await {
                None => break format!("],\"total\":{total}}}"),
                Some(Ok(rows)) => {
                    let c = chunk(&rows, &mut total);
                    if !c.is_empty() && tx.send(bytes::Bytes::from(c)).await.is_err() {
                        return; // Client weg: `rx` fällt, die Ablage bricht ab.
                    }
                }
                Some(Err(e)) => break format!("],\"total\":{total},\"ok\":false,\"error\":{}}}", Value::from(port_text(&e))),
            }
        };
        let _ = tx.send(bytes::Bytes::from(tail)).await;
    });
    let mut r = json(StatusCode::OK, &Value::Null);
    *r.body_mut() = axum::body::Body::new(ChanBody(body_rx));
    r
}

/// `e.message` eines Port-Fehlers.
fn port_text(e: &dvhub_core::ports::PortError) -> String {
    match e {
        dvhub_core::ports::PortError::Other(m) => m.clone(),
        e => e.to_string(),
    }
}

/// `installerHasValidBearer(req)`: `Authorization: Bearer <apiToken>` (zeitkonstant), ohne `apiToken` nie.
fn has_valid_bearer(req: &Request, cfg: &Value) -> bool {
    let Some(want) = cfg.get("apiToken").and_then(Value::as_str).filter(|t| !t.is_empty()) else { return false };
    let Some(h) = req.headers().get(http::header::AUTHORIZATION).and_then(|v| v.to_str().ok()) else { return false };
    if h.len() < 7 || !h[..6].eq_ignore_ascii_case("bearer") {
        return false;
    }
    let rest = &h[6..];
    let got = rest.trim_start_matches(|c: char| c.is_whitespace());
    if got.len() == rest.len() || got.is_empty() || got.contains(['\n', '\r']) {
        return false;
    }
    got.len() == want.len() && got.bytes().zip(want.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
}

fn merge(mut base: serde_json::Map<String, Value>, extra: &Value) -> Value {
    if let Value::Object(o) = extra {
        for (k, v) in o {
            base.insert(k.clone(), v.clone());
        }
    }
    Value::Object(base)
}

fn unavailable(e: &CommandError) -> Option<Response> {
    matches!(e, CommandError::NoTarget(_) | CommandError::Closed(_))
        .then(|| error_json(StatusCode::SERVICE_UNAVAILABLE, "victron_gx_unavailable", None))
}

async fn gx_devices(_req: Request, ctx: Ctx) -> Response {
    let cmd = Command::new("status", Value::Null, CommandOrigin::Api { actor: "http".into() });
    match ctx.bus.call(BUS_TARGET, cmd, Duration::from_secs(10)).await {
        Ok(st) => {
            let mut base = serde_json::Map::new();
            base.insert("ok".into(), Value::Bool(true));
            let mut out = merge(base, &st);
            out["uiToken"] = Value::String(ctx.ports.ui_nonce.issue());
            json(StatusCode::OK, &out)
        }
        Err(e) => unavailable(&e).unwrap_or_else(|| error_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string(), None)),
    }
}

async fn gx_scan(req: Request, ctx: Ctx) -> Response {
    // Reihenfolge wie Node: Dienst da? → Körper → uiToken/Bearer → Scan.
    let probe = Command::new("status", Value::Null, CommandOrigin::Api { actor: "http".into() });
    if let Err(e) = ctx.bus.call(BUS_TARGET, probe, Duration::from_secs(10)).await
        && let Some(r) = unavailable(&e)
    {
        return r;
    }
    let bearer = has_valid_bearer(&req, &ctx.config.effective());
    // Körper wie Node `readJsonBody`: zu groß → 413 `body_too_large`, kein JSON → 400 `invalid_json_body`.
    let bytes = match axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => return error_json(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large", None),
    };
    let body = if bytes.is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(v) => v,
            Err(_) => return error_json(StatusCode::BAD_REQUEST, "invalid_json_body", None),
        }
    };
    if !(bearer || ctx.ports.ui_nonce.check(body.get("uiToken").and_then(Value::as_str))) {
        return error_json(StatusCode::FORBIDDEN, "ui_token_required", None);
    }
    let cmd = Command::new("scan", Value::Null, CommandOrigin::Api { actor: "http".into() });
    match ctx.bus.call(BUS_TARGET, cmd, Duration::from_secs(600)).await {
        Ok(r) => {
            let mut base = serde_json::Map::new();
            base.insert("ok".into(), Value::Bool(true));
            base.insert("result".into(), r.get("result").cloned().unwrap_or(Value::Null));
            json(StatusCode::OK, &merge(base, r.get("status").unwrap_or(&Value::Null)))
        }
        Err(e) => unavailable(&e).unwrap_or_else(|| error_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string(), None)),
    }
}

//! Routen von `dvhub-read` am Handler: 503-Zweige wie Node ohne Speicher/Dienst, GX-Status über den Bus, Parameterprüfung
//! von `/api/telemetry/series` (Zahlen aus `routes-api.js` @ 84694cce nachgerechnet).

use dvhub_core::http::Request;
use dvhub_core::{Ctx, Service};
use dvhub_read::routes::{SeriesQuery, validate_series_query};
use dvhub_read::victron_gx_devices::{GxService, SharedReader};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;

fn ctx(cfg: Value) -> Ctx {
    let mut c = dvhub_core::empty_config("/nicht/da/config.json");
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(1_765_000_000_000)), dvhub_core::paths::Paths::for_tests("/tmp/p05-routes"))
}

async fn call(ctx: &Ctx, method: &str, path: &str, body: &str) -> (u16, Value) {
    call_with(ctx, method, path, body, None).await
}

async fn call_with(ctx: &Ctx, method: &str, uri: &str, body: &str, auth: Option<&str>) -> (u16, Value) {
    let path = uri.split('?').next().expect("p");
    let routes = dvhub_read::routes(ctx);
    let r = routes
        .iter()
        .find(|r| r.meta.method.as_str() == method && matches!(r.meta.path, dvhub_core::http::PathMatch::Exact(p) if p == path))
        .expect("Route");
    let mut b = http::Request::builder().method(method).uri(uri);
    if let Some(a) = auth {
        b = b.header("authorization", a);
    }
    let req: Request = b.body(axum::body::Body::from(body.to_string())).expect("t");
    let res = r.handler.call(req, ctx.clone()).await;
    let status = res.status().as_u16();
    let b = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("t");
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn ohne_speicher_und_dienst_503() {
    let c = ctx(json!({}));
    assert_eq!(call(&c, "GET", "/api/telemetry/series", "").await, (503, json!({ "ok": false, "error": "telemetry store not available" })));
    // Node prüft die Ablage vor allen Parametern (`!ctx.telemetryStore?.querySeries` → 503).
    assert_eq!(
        call(&c, "GET", "/api/telemetry/series?start=gestern&maxResolution=1", "").await,
        (503, json!({ "ok": false, "error": "telemetry store not available" }))
    );
    assert_eq!(call(&c, "GET", "/api/victron/devices", "").await, (503, json!({ "ok": false, "error": "victron_gx_unavailable" })));
    assert_eq!(call(&c, "POST", "/api/victron/devices/scan", "{}").await, (503, json!({ "ok": false, "error": "victron_gx_unavailable" })));
}

#[tokio::test]
async fn gx_status_und_scan_ohne_quelle() {
    let c = ctx(json!({ "manufacturer": "victron", "victron": { "host": "127.0.0.1" } }));
    let svc = Arc::new(GxService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("t");
    // Kein Modbus-Griff gesetzt → nicht unterstützt (Node: kein Transport).
    let (s, mut b) = call(&c, "GET", "/api/victron/devices", "").await;
    // Node: `{ ok, ...status(), uiToken: uiNonce.issue() }` – ein Nonce für alle (ctx.ports.ui_nonce), 32 Hex-Zeichen.
    let token = b["uiToken"].as_str().expect("uiToken").to_string();
    assert!(token.len() == 32 && token.bytes().all(|c| c.is_ascii_hexdigit()), "{token}");
    assert_eq!(c.ports.ui_nonce.issue(), token, "derselbe Nonce wie im Kern");
    b.as_object_mut().expect("o").remove("uiToken");
    assert_eq!(
        (s, &b),
        (200, &json!({ "ok": true, "supported": false, "scannedAt": null, "scanning": false, "scanError": null, "devices": [] }))
    );
    // Scan: falscher, fehlender oder leerer Nonce → 403 (routes-api.js:5769), kaputtes JSON zuerst 400.
    let forbidden = (403, json!({ "ok": false, "error": "ui_token_required" }));
    assert_eq!(call(&c, "POST", "/api/victron/devices/scan", "{\"uiToken\":\"x\"}").await, forbidden);
    assert_eq!(call(&c, "POST", "/api/victron/devices/scan", "").await, forbidden);
    assert_eq!(call(&c, "POST", "/api/victron/devices/scan", "null").await, forbidden);
    assert_eq!(call(&c, "POST", "/api/victron/devices/scan", "{kaputt").await, (400, json!({ "ok": false, "error": "invalid_json_body" })));
    let (s, b) = call(&c, "POST", "/api/victron/devices/scan", &format!("{{\"uiToken\":\"{token}\"}}")).await;
    assert_eq!(s, 200);
    assert_eq!(b["result"], json!({ "skipped": "source_unsupported" }));
    // `findUnit(kind)` über den Bus (Node `ctx.victronGx.findUnit`); ohne Geräte null.
    let cmd = dvhub_core::Command::new("findUnit", json!({ "kind": "evcharger" }), dvhub_core::CommandOrigin::Internal("p08"));
    let r = c.bus.call(dvhub_read::victron_gx_devices::BUS_TARGET, cmd, std::time::Duration::from_secs(5)).await;
    assert_eq!(r.expect("antwort"), Value::Null);
    assert_eq!(b["devices"], json!([]));
    assert!(b.get("uiToken").is_none(), "Scan gibt keinen Nonce aus");
    svc.stop().await;

    // Bearer = apiToken ersetzt den Nonce (installerHasValidBearer); ohne apiToken zählt kein Bearer.
    let c = ctx(json!({ "manufacturer": "victron", "victron": { "host": "127.0.0.1" }, "apiToken": "geheim-123" }));
    let svc = Arc::new(GxService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("t");
    let scan = |auth: Option<&'static str>| {
        let c = c.clone();
        async move { call_with(&c, "POST", "/api/victron/devices/scan", "{}", auth).await.0 }
    };
    assert_eq!(scan(Some("Bearer geheim-123")).await, 200);
    assert_eq!(scan(Some("bearer   geheim-123")).await, 200);
    assert_eq!(scan(Some("Bearer geheim-12")).await, 403);
    assert_eq!(scan(Some("Bearergeheim-123")).await, 403);
    assert_eq!(scan(Some("Basic geheim-123")).await, 403);
    assert_eq!(scan(None).await, 403);
    svc.stop().await;
    let c = ctx(json!({ "manufacturer": "victron", "victron": { "host": "127.0.0.1" }, "apiToken": "" }));
    let svc = Arc::new(GxService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("t");
    assert_eq!(call_with(&c, "POST", "/api/victron/devices/scan", "{}", Some("Bearer ")).await.0, 403);
    svc.stop().await;
}

#[test]
fn serien_parameter_wie_node() {
    let day = 86_400_000.0;
    // Vorgabe: battery_soc_pct, 900 s, ein Tag → 96 Fenster.
    assert_eq!(
        validate_series_query(None, false, Some(0.0), Some(day), None, &[]),
        SeriesQuery::Ok { keys: vec!["battery_soc_pct".into()], max_res: 900.0, bucket_sec: 900.0, streamed: false }
    );
    let many = (0..51).map(|i| format!("k{i}")).collect::<Vec<_>>().join(",");
    assert_eq!(
        validate_series_query(Some(&many), false, None, None, None, &[]),
        SeriesQuery::Reject(json!({ "ok": false, "error": "too_many_keys" }))
    );
    assert_eq!(
        validate_series_query(Some("a"), true, None, None, None, &[]),
        SeriesQuery::Reject(json!({ "ok": false, "error": "invalid_timestamp" }))
    );
    // Nicht gestreamt: min(maxRes, 900) → 5 s × 2 Tage × 3 Reihen = 103 680 > 100 000.
    assert_eq!(
        validate_series_query(Some("a, b,,c"), false, Some(0.0), Some(2.0 * day), Some("5"), &[]),
        SeriesQuery::Reject(json!({ "ok": false, "error": "scan_too_large", "limit": 100000, "requested": 103680 }))
    );
    // Gestreamt (5 s im Speicher erlaubt): Grenze 1,5 Mio.
    assert!(matches!(
        validate_series_query(Some("a,b,c"), false, Some(0.0), Some(2.0 * day), Some("5"), &[5.0]),
        SeriesQuery::Ok { streamed: true, .. }
    ));
    // Ende vor Anfang → negativ → abgelehnt; maxResolution=abc → 900.
    assert!(matches!(validate_series_query(None, false, Some(day), Some(0.0), None, &[]), SeriesQuery::Reject(_)));
    assert!(matches!(validate_series_query(None, false, Some(0.0), Some(day), Some("abc"), &[]), SeriesQuery::Ok { max_res: 900.0, .. }));
}

/// Abfrage-Port-Attrappe: merkt sich die Aufrufe, liefert feste Zeilen oder einen Fehler.
#[derive(Default)]
struct FakeQuery {
    calls: std::sync::Mutex<Vec<Value>>,
    fail: Option<String>,
}

#[async_trait::async_trait]
impl dvhub_core::ports::TelemetryQuery for FakeQuery {
    async fn query_series(
        &self,
        keys: &[String],
        start: &str,
        end: &str,
        max_res: Option<i64>,
        bucket: Option<i64>,
    ) -> dvhub_core::ports::PortResult<Vec<Value>> {
        self.calls.lock().expect("l").push(json!({"keys": keys, "start": start, "end": end, "maxRes": max_res, "bucket": bucket}));
        if let Some(e) = &self.fail {
            return Err(dvhub_core::ports::PortError::Other(e.clone()));
        }
        Ok(vec![
            json!({"series_key": "battery_soc_pct", "ts_utc": "2025-12-06T00:00:00.000Z", "resolution_seconds": 60, "value_num": 55.5, "unit": "%"}),
            json!({"series_key": "battery_soc_pct", "ts_utc": "2025-12-06T00:01:00.000Z", "resolution_seconds": 60, "value_num": 55.6, "unit": "%"}),
        ])
    }
}

/// `/api/telemetry/series` über den Port (routes-api.js:7690–7745): Vorgabe-Zeitraum = heutiger Ortstag
/// (FakeClock 2025-12-06 06:46 Berlin → 2025-12-05T23:00Z … 2025-12-06T23:00Z), Zeitstempel als `toISOString`,
/// Schlüssel getrimmt, Fenster min(maxRes, 900), Antwort `{ok, keys, start, end, total, data}`, Fehler → 500.
#[tokio::test]
async fn serien_ueber_den_abfrage_port() {
    let c = ctx(json!({}));
    let q = Arc::new(FakeQuery::default());
    c.ports.telemetry_query.install(q.clone());
    let (s, b) = call(&c, "GET", "/api/telemetry/series", "").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["keys"], json!(["battery_soc_pct"]));
    assert_eq!((b["start"].as_str(), b["end"].as_str()), (Some("2025-12-05T23:00:00.000Z"), Some("2025-12-06T23:00:00.000Z")));
    assert_eq!(b["total"], 2);
    assert_eq!(b["data"][1]["value_num"], 55.6);
    assert_eq!(
        q.calls.lock().expect("l")[0],
        json!({"keys": ["battery_soc_pct"], "start": "2025-12-05T23:00:00.000Z", "end": "2025-12-06T23:00:00.000Z", "maxRes": 900, "bucket": 900})
    );
    let (s, b) = call(
        &c,
        "GET",
        "/api/telemetry/series?keys=pv_total_w,%20grid_total_w,,&start=2025-12-01T10:00:00%2B01:00&end=2025-12-02&maxResolution=60",
        "",
    )
    .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["keys"], json!(["pv_total_w", "grid_total_w"]));
    // Versatz umgerechnet, reines Datum = UTC-Mitternacht (Date.parse).
    assert_eq!(b["start"], "2025-12-01T09:00:00.000Z");
    assert_eq!(b["end"], "2025-12-02T00:00:00.000Z");
    assert_eq!(q.calls.lock().expect("l")[1]["bucket"], 60);
    // maxResolution über 900: an den Speicher geht maxRes, das Fenster bleibt 900 (bucketSec = min(900, …)).
    assert_eq!(call(&c, "GET", "/api/telemetry/series?maxResolution=1800", "").await.0, 200);
    // Erst kopieren, dann vergleichen (zwei Sperren in einem Ausdruck verklemmen sich).
    let third = q.calls.lock().expect("l")[2].clone();
    assert_eq!((&third["maxRes"], &third["bucket"]), (&json!(1800), &json!(900)));
    // Ende vor Anfang: (0 − 9 h) / 60 s = −540 Fenster × 2 Reihen → negativ → abgelehnt. 60 s ist ein Stream-Fenster:
    // abgelehnt wird vor der Frage, ob die Ablage streamen kann (Grenze des gestreamten Wegs, A-P05-26).
    assert_eq!(
        call(&c, "GET", "/api/telemetry/series?keys=a,b&start=2025-12-01T10:00:00%2B01:00&end=2025-12-01&maxResolution=60", "").await,
        (400, json!({ "ok": false, "error": "scan_too_large", "limit": 1500000, "requested": -1080 }))
    );
    assert_eq!(
        call(&c, "GET", "/api/telemetry/series?keys=a,b&start=2025-12-01T10:00:00%2B01:00&end=2025-12-01&maxResolution=120", "").await,
        (400, json!({ "ok": false, "error": "scan_too_large", "limit": 100000, "requested": -540 }))
    );
    assert_eq!(
        call(&c, "GET", "/api/telemetry/series?start=gestern", "").await,
        (400, json!({ "ok": false, "error": "invalid_timestamp" }))
    );
    assert_eq!(
        call(&c, "GET", "/api/telemetry/series?start=2025-12-01T00:00:00Z&end=2025-12-03T00:00:00Z&maxResolution=5&keys=a,b,c", "").await,
        (400, json!({ "ok": false, "error": "scan_too_large", "limit": 100000, "requested": 103680 }))
    );
    let c2 = ctx(json!({}));
    c2.ports.telemetry_query.install(Arc::new(FakeQuery { fail: Some("connection refused".into()), ..FakeQuery::default() }));
    assert_eq!(call(&c2, "GET", "/api/telemetry/series", "").await, (500, json!({ "ok": false, "error": "connection refused" })));
}

/// Ablage mit gestreamtem Weg (`iterateSeriesBuckets`): Pakete fest vorgegeben, letzter Aufruf gemerkt.
struct FakeStream {
    packets: Vec<Result<Vec<Value>, String>>,
    calls: std::sync::Mutex<Vec<Value>>,
}

#[async_trait::async_trait]
impl dvhub_core::ports::TelemetryQuery for FakeStream {
    async fn query_series(
        &self,
        _k: &[String],
        _s: &str,
        _e: &str,
        _m: Option<i64>,
        _b: Option<i64>,
    ) -> dvhub_core::ports::PortResult<Vec<Value>> {
        Ok(vec![json!({"flach": true})])
    }
    fn iterate_series_buckets(
        &self,
        keys: &[String],
        start: &str,
        end: &str,
        bucket_s: i64,
    ) -> Option<tokio::sync::mpsc::Receiver<dvhub_core::ports::PortResult<Vec<Value>>>> {
        self.calls.lock().expect("l").push(json!({"keys": keys, "start": start, "end": end, "bucket": bucket_s}));
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let packets = self.packets.clone();
        tokio::spawn(async move {
            for p in packets {
                let _ = tx.send(p.map_err(dvhub_core::ports::PortError::Other)).await;
            }
        });
        Some(rx)
    }
}

async fn raw(ctx: &Ctx, uri: &str) -> (u16, String) {
    let routes = dvhub_read::routes(ctx);
    let r = routes
        .iter()
        .find(|r| matches!(r.meta.path, dvhub_core::http::PathMatch::Exact(p) if p == "/api/telemetry/series"))
        .expect("Route");
    let req: Request = http::Request::builder().uri(uri).body(axum::body::Body::empty()).expect("t");
    let res = r.handler.call(req, ctx.clone()).await;
    assert_eq!(res.headers()["content-type"], "application/json; charset=utf-8");
    let status = res.status().as_u16();
    let b = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("t");
    (status, String::from_utf8(b.to_vec()).expect("utf8"))
}

/// Gestreamter Weg (`streamTelemetrySeries`, routes-api.js:1001): Text wörtlich wie Node, Fenster = maxRes aus
/// `STREAM_BUCKET_SECONDS`, Grenze 1,5 Mio. Fenster; ohne Paket kleine Antwort, Fehler vorher 500, danach im Schwanz.
#[tokio::test]
async fn serien_gestreamt_wie_node() {
    let row = |ts: &str, v: f64| json!({"key": "soc", "ts": ts, "value": v, "unit": "%", "resolution": 5});
    let c = ctx(json!({}));
    let q = Arc::new(FakeStream {
        packets: vec![
            Ok(vec![row("2025-12-01T00:00:00.000Z", 1.5), row("2025-12-01T00:00:05.000Z", 2.0)]),
            Ok(vec![]),
            Ok(vec![row("2025-12-01T06:00:00.000Z", 3.0)]),
        ],
        calls: Default::default(),
    });
    c.ports.telemetry_query.install(q.clone());
    let (s, body) = raw(&c, "/api/telemetry/series?keys=soc,a,b&start=2025-12-01T00:00:00Z&end=2025-12-03T00:00:00Z&maxResolution=5").await;
    assert_eq!(s, 200);
    assert_eq!(
        body,
        concat!(
            r#"{"ok":true,"keys":["soc","a","b"],"start":"2025-12-01T00:00:00.000Z","end":"2025-12-03T00:00:00.000Z","resolution":5,"data":["#,
            r#"{"key":"soc","ts":"2025-12-01T00:00:00.000Z","value":1.5,"unit":"%","resolution":5},"#,
            r#"{"key":"soc","ts":"2025-12-01T00:00:05.000Z","value":2.0,"unit":"%","resolution":5},"#,
            r#"{"key":"soc","ts":"2025-12-01T06:00:00.000Z","value":3.0,"unit":"%","resolution":5}],"total":3}"#
        )
    );
    assert_eq!(q.calls.lock().expect("l")[0]["bucket"], 5);
    // Über 1,5 Mio. Fenster: 31 Tage × 17280 × 3 = 1 607 040.
    assert_eq!(
        raw(&c, "/api/telemetry/series?keys=soc,a,b&start=2025-12-01T00:00:00Z&end=2026-01-01T00:00:00Z&maxResolution=5").await,
        (400, r#"{"ok":false,"error":"scan_too_large","limit":1500000,"requested":1607040}"#.to_string())
    );
    // Nicht in STREAM_BUCKET_SECONDS → flacher Weg.
    let (s, b) = raw(&c, "/api/telemetry/series?maxResolution=120").await;
    assert_eq!((s, b.contains(r#""flach":true"#)), (200, true));
    let leer = ctx(json!({}));
    leer.ports.telemetry_query.install(Arc::new(FakeStream { packets: vec![], calls: Default::default() }));
    let (s, b) = raw(&leer, "/api/telemetry/series?start=2025-12-01T00:00:00Z&end=2025-12-01T01:00:00Z&maxResolution=60").await;
    assert_eq!(s, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&b).expect("json"),
        json!({"ok": true, "keys": ["battery_soc_pct"], "start": "2025-12-01T00:00:00.000Z", "end": "2025-12-01T01:00:00.000Z", "resolution": 60, "total": 0, "data": []})
    );
    let vorher = ctx(json!({}));
    vorher.ports.telemetry_query.install(Arc::new(FakeStream { packets: vec![Err("db weg".into())], calls: Default::default() }));
    assert_eq!(raw(&vorher, "/api/telemetry/series?maxResolution=60").await, (500, r#"{"ok":false,"error":"db weg"}"#.to_string()));
    let danach = ctx(json!({}));
    danach.ports.telemetry_query.install(Arc::new(FakeStream {
        packets: vec![Ok(vec![row("2025-12-01T00:00:00.000Z", 1.0)]), Err("abgebrochen".into())],
        calls: Default::default(),
    }));
    let (s, b) = raw(&danach, "/api/telemetry/series?maxResolution=60").await;
    assert_eq!(s, 200);
    assert!(b.ends_with(r#""resolution":5}],"total":1,"ok":false,"error":"abgebrochen"}"#), "{b}");
}

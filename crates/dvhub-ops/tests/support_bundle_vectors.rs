//! Fern-Support-Paket gegen Node @84694cce (`tools/node-vectors/support-bundle.mjs`): `buildSupportBundle` und
//! `supportBundleFilename` wortgleich mit der direkten Schwärzung aus `dvhub_core::config_redaction` (Aufräumung
//! Kein Schwärzer-Slot mehr, das Modul schwärzt immer). Route: 200 ohne Geheimnisse.
//! Nur Attrappen-Geheimnisse.

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::support_bundle::{self as sb, AuditSource};
use http::Method;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

fn vectors() -> Value {
    let t = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/support-bundle-vectors.json")).expect("vektoren");
    serde_json::from_str(&t).expect("json")
}

const NOW: i64 = 1_796_726_400_000; // 2026-12-08T10:40:00.000Z

#[test]
fn bundle_wie_node() {
    let v = vectors();
    let cases = v["bundleCases"].as_array().expect("fälle");
    assert_eq!(cases.len(), 14);
    for c in cases {
        let got = sb::build_support_bundle(&c["sources"], &c["options"], NOW);
        assert_eq!(got, c["out"], "Fall {}", c["name"]);
        let text = serde_json::to_string(&got).expect("text");
        for secret in [
            "example-pw",
            "example-tok",
            "example-db-pw",
            "example-smb",
            "example-luox",
            "example-bot",
            "kunde@example.com",
            "93.184.216.34",
        ] {
            assert!(!text.contains(secret), "Fall {}: {secret} im Paket", c["name"]);
        }
    }
}

#[test]
fn dateiname_wie_node() {
    let v = vectors();
    let cases = v["fileCases"].as_array().expect("fälle");
    assert_eq!(cases.len(), 16);
    for c in cases {
        assert_eq!(sb::support_bundle_filename(&c["nowIso"], &c["version"], NOW), c["out"].as_str().expect("s"), "{c}");
    }
}

struct Audit;
#[async_trait::async_trait]
impl AuditSource for Audit {
    async fn list_control_events(&self, limit: usize) -> Result<Vec<Value>, String> {
        Ok(vec![
            json!({ "event": "control_write", "limit": limit, "meta": { "token": "example-audit-token" }, "ts": "2026-12-08T10:00:00.000Z" }),
        ])
    }
}

async fn get(t: &RouteTable, ctx: &Ctx, path: &str) -> (u16, http::HeaderMap, String) {
    let (def, _) = t.find(&Method::GET, path.split('?').next().unwrap_or(path)).expect("Route");
    let mut req = http::Request::builder().method(Method::GET).uri(path).header("user-agent", "UA").body(Body::empty()).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:5000".parse().expect("a")));
    let r = def.handler.call(req, ctx.clone()).await;
    let s = r.status().as_u16();
    let h = r.headers().clone();
    let b = axum::body::to_bytes(r.into_body(), 1 << 22).await.expect("body");
    (s, h, String::from_utf8_lossy(&b).into_owned())
}

/// Einziger Test, der den globalen Audit-Slot setzt; die Schwärzung ruft das Modul immer direkt
/// (Aufräumung), daher gibt es keinen Lauf „ohne Schwärzer“ mehr.
#[tokio::test]
async fn route_nie_ungeschwaerzt() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-sb-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let mut l = dvhub_core::empty_config(dir.join("config.json"));
    let cfg = json!({
        "apiToken": "example-tok-0123456789", "configSchemaVersion": 7,
        "mqtt": { "password": "example-pw" }, "victron": { "transport": "mqtt" }, "telemetry": { "enabled": true },
        "luox": { "email": "kunde@example.com" }
    });
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    l.exists = true;
    l.needs_setup = false;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(NOW)), Paths::for_tests(&dir));
    ctx.events.push("login", json!({ "user": "kunde@example.com", "note": "password=example-pw-123" }), dvhub_core::Severity::Info);
    let t = RouteTable::new(dvhub_ops::routes(&ctx)).expect("tabelle");

    sb::set_audit_source(Arc::new(Audit));
    let (s, h, body) = get(&t, &ctx, "/api/support/bundle?sinceHours=2&maxEntries=5").await;
    assert_eq!(s, 200, "{body}");
    assert_eq!(h["content-type"], "application/json; charset=utf-8");
    assert_eq!(h["cache-control"], "no-store");
    let cd = h["content-disposition"].to_str().expect("cd");
    assert!(cd.starts_with("attachment; filename=\"dvhub-support_2026-12-08_10-40-00-000"), "{cd}");
    for secret in ["example-pw", "example-tok", "example-audit-token", "kunde@example.com"] {
        assert!(!body.contains(secret), "{secret} im Paket");
    }
    assert!(body.starts_with("{\n  \"meta\": {\n    \"bundleVersion\": 1,"), "JSON.stringify(…, null, 2)");
    let b: Value = serde_json::from_str(&body).expect("j");
    assert_eq!(b["meta"]["window"], json!({ "sinceMs": 7_200_000 }));
    assert_eq!(b["meta"]["caps"], json!({ "maxLogEntries": 5, "maxAuditEntries": 5 }));
    assert_eq!(b["audit"][0]["limit"], 5, "limit: maxAuditEntries");
    assert_eq!(b["audit"][0]["meta"]["token"], "***");
    assert_eq!(b["config"]["apiToken"], "***");
    assert_eq!(b["config"]["luox"]["email"], "***");
    assert_eq!(b["migrations"], json!({ "configSchemaVersion": 7 }));
    assert_eq!(b["system"]["transport"], "mqtt");
    assert_eq!(b["system"]["serviceActive"], Value::Null);
    assert_eq!(b["health"], json!({ "configValid": true, "needsSetup": false, "telemetryEnabled": true, "telemetryOk": false }));
    // Ohne Fenster (Ereignis-Zeit ist Wanduhr, nicht die gestellte Uhr): Protokoll-Ring geschwärzt.
    let (_, _, body) = get(&t, &ctx, "/api/support/bundle").await;
    let b: Value = serde_json::from_str(&body).expect("j");
    let login = b["logs"].as_array().expect("logs").iter().find(|r| r["event"] == "login").expect("login");
    assert_eq!(login["user"], "***@***");
    assert_eq!(login["note"], "password=***");
    assert!(ctx.events.recent(5).iter().any(|e| e.event == "support_bundle_generated" && e.details["window"] == 7_200_000));
    let _ = std::fs::remove_dir_all(&dir);
}

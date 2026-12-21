//! Routen `/api/pv-strings*` (Node `routes-api.js` 4922–5092) und `/api/admin/backfill*` (9504–9565) ohne Datenbank:
//! Prüfungen und Meldungen, Speichern über den Konfig-Port, CSV-Köpfe, Live-MPPT, Nachimport über den Port `dvhub-forecast`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::http::AuthClass;
use dvhub_core::ports::{ConfigWriter, PvnodeBackfillPort};
use dvhub_core::{Ctx, FakeClock, Paths, Slice};
use dvhub_history::routes::{HistoryPackage, routes_of};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn ctx_with(cfg: Value) -> Ctx {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-p12-pv-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg.clone();
    c.raw_config = cfg;
    let ms = dvhub_history::pg::parse_iso_ms("2026-06-15T10:07:31Z").unwrap();
    Ctx::for_tests(c, Arc::new(FakeClock::new(ms)), Paths::for_tests(dir))
}

struct Resp {
    status: u16,
    headers: http::HeaderMap,
    text: String,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }
}

async fn call(pkg: &Arc<HistoryPackage>, method: http::Method, uri: &str, body: &str) -> Resp {
    let path = uri.split('?').next().unwrap();
    let defs = routes_of(pkg);
    let def = defs.iter().find(|d| d.meta.path.as_str() == path && d.meta.method == method).expect("Route");
    let req = http::Request::builder().method(method).uri(uri).body(axum::body::Body::from(body.to_string())).unwrap();
    let r = def.handler.call(req, pkg.ctx.clone()).await;
    let status = r.status().as_u16();
    let headers = r.headers().clone();
    let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    Resp { status, headers, text: String::from_utf8(bytes.to_vec()).unwrap() }
}

async fn post(pkg: &Arc<HistoryPackage>, uri: &str, body: &str) -> Resp {
    call(pkg, http::Method::POST, uri, body).await
}

async fn get(pkg: &Arc<HistoryPackage>, uri: &str) -> Resp {
    call(pkg, http::Method::GET, uri, "").await
}

#[derive(Default)]
struct Writer(Mutex<Vec<Value>>);

#[async_trait]
impl ConfigWriter for Writer {
    async fn save_and_apply(&self, _ctx: &Ctx, next: Value) -> Result<Value, String> {
        self.0.lock().unwrap().push(next.clone());
        Ok(next)
    }
}

#[test]
fn routen_wie_schema() {
    let ctx = ctx_with(json!({}));
    let pkg = HistoryPackage::new(&ctx);
    let defs = routes_of(&pkg);
    let mut n = 0;
    for d in &defs {
        let p = d.meta.path.as_str();
        if p.starts_with("/api/pv-strings") || p.starts_with("/api/admin/backfill") {
            n += 1;
            let want = if p == "/api/pv-strings/mppt-export.csv" { AuthClass::TokenOnly } else { AuthClass::LanOrToken };
            assert_eq!(d.meta.auth, want, "{p}");
        }
    }
    assert_eq!(n, 10);
}

#[tokio::test]
async fn speichern_prueft_wie_node() {
    let raw = json!({ "schedule": { "timezone": "Europe/Berlin" }, "pvStrings": { "backfillDays": 30, "alt": 1 } });
    let ctx = ctx_with(raw.clone());
    let w = Arc::new(Writer::default());
    ctx.ports.config_writer.install(w.clone());
    let pkg = HistoryPackage::new(&ctx);
    let e = |s: u16, m: &str| (s, json!({ "ok": false, "error": m }));
    let cases: Vec<(&str, (u16, Value))> = vec![
        ("{kaputt", e(400, "invalid json")),
        ("5", e(400, "object required")),
        ("null", e(400, "object required")),
        (r#"{"backfillDays":0}"#, e(400, "backfillDays must be 1..730")),
        (r#"{"backfillDays":1.5}"#, e(400, "backfillDays must be 1..730")),
        (r#"{"backfillDays":731}"#, e(400, "backfillDays must be 1..730")),
        (r#"{"sources":{}}"#, e(400, "sources must be a list (max 32)")),
        (
            &*Box::leak(format!(r#"{{"sources":[{}]}}"#, vec!["{}"; 33].join(",")).into_boxed_str()),
            e(400, "sources must be a list (max 32)"),
        ),
        (
            r#"{"sources":[{"id":"a","kind":"fronius_mppt","host":"8.8.8.8","mppt":1}]}"#,
            e(400, "invalid source (id a-z0-9_-, ids unique; victron_vrm_tracker: instance/tracker >= 0; fronius_mppt: host + mppt 1..4)"),
        ),
        (r#"{"groups":"x"}"#, e(400, "groups must be a list (max 16)")),
        (r#"{"groups":[{"id":"g","members":["a","b"]}]}"#, e(400, "invalid group (id a-z0-9_-, not a string id, >= 2 existing members)")),
    ];
    for (body, want) in cases {
        let r = post(&pkg, "/api/pv-strings", body).await;
        assert_eq!((r.status, r.json()), want, "{body}");
    }
    assert!(w.0.lock().unwrap().is_empty(), "nichts gespeichert");
    let body = json!({
        "enabled": "ja",
        "backfillDays": "12",
        "sources": [
            { "id": "Sued-A", "label": "Süd", "kind": "victron_vrm_tracker", "instance": "288", "tracker": 1, "kwp": 4.5, "extra": 1 },
            { "id": "nord", "kind": "fronius_mppt", "host": " Symo.Local ", "mppt": 2, "kwp": 0 },
        ],
        "groups": [{ "id": "g", "label": "G", "members": ["SUED-A", "nord", "nord"] }],
        "mppt": { "labels": { "10": " Zehn ", "2": "Zwei", "02": "Zwei neu", "0": "null", "x": "y", "3": "  " }, "kwp": { "3": "4,5", "4": "4.5", "1000": 1 } },
    });
    let r = post(&pkg, "/api/pv-strings", &body.to_string()).await;
    assert_eq!(r.status, 200, "{}", r.text);
    let ps = json!({
        "backfillDays": 12, "alt": 1, "enabled": false,
        "sources": [
            { "id": "sued-a", "label": "Süd", "kind": "victron_vrm_tracker", "instance": 288, "tracker": 1, "kwp": 4.5 },
            { "id": "nord", "label": "nord", "kind": "fronius_mppt", "host": "symo.local", "mppt": 2 },
        ],
        "groups": [{ "id": "g", "label": "G", "members": ["sued-a", "nord"] }],
        "mppt": { "labels": { "2": "Zwei neu", "10": "Zehn" }, "kwp": { "4": 4.5 } },
    });
    // Schlüssel-Reihenfolge wie JSON.stringify (Ganzzahl-Schlüssel aufsteigend, sonst Einfügereihenfolge).
    assert_eq!(r.text, dvhub_core::http::json_text(&json!({ "ok": true, "pvStrings": ps })));
    let saved = w.0.lock().unwrap().last().cloned().unwrap();
    assert_eq!(saved["schedule"], raw["schedule"], "Rest der Konfig bleibt");
    assert_eq!(dvhub_core::http::json_text(&saved["pvStrings"]), dvhub_core::http::json_text(&ps));
    let log = ctx.events.recent(10);
    let l = log.iter().find(|e| e.event == "pv_strings_config_saved").expect("Protokoll");
    assert_eq!(l.details, json!({ "enabled": false, "sources": 2, "groups": 1 }));
    // `enabled` nur bei `true`; leerer Körper ändert nichts außer dem Speichern.
    let r = post(&pkg, "/api/pv-strings", r#"{"enabled":true}"#).await;
    assert_eq!(r.json()["pvStrings"], json!({ "backfillDays": 30, "alt": 1, "enabled": true }));
    let r = post(&pkg, "/api/pv-strings", "").await;
    assert_eq!(r.json(), json!({ "ok": true, "pvStrings": { "backfillDays": 30, "alt": 1 } }));
    let r = post(&pkg, "/api/pv-strings", "[]").await;
    assert_eq!(r.status, 200, "Array ist ein Objekt (typeof)");
    // Ohne Konfig-Port: 500 wie ein Speicherfehler.
    let pkg2 = HistoryPackage::new(&ctx_with(json!({})));
    let r = post(&pkg2, "/api/pv-strings", "{}").await;
    assert_eq!((r.status, r.json()), (500, json!({ "ok": false, "error": "save failed" })));
}

#[tokio::test]
async fn nachladen_erkennen_und_exporte() {
    let cfg = json!({ "pvStrings": { "sources": [{ "id": "s", "kind": "victron_vrm_tracker", "instance": 1, "tracker": 0 }],
                                    "groups": [] } });
    let ctx = ctx_with(cfg);
    let pkg = HistoryPackage::new(&ctx);
    // Läuft schon → 409, Körper egal.
    let total = pkg.pv_strings.begin_backfill(None).unwrap();
    assert_eq!(total, 730.0);
    let r = post(&pkg, "/api/pv-strings/backfill", r#"{"days":3}"#).await;
    assert_eq!((r.status, r.json()), (409, json!({ "ok": false, "error": "laeuft bereits" })));
    let ctx2 = ctx_with(json!({}));
    let pkg2 = HistoryPackage::new(&ctx2);
    let r = post(&pkg2, "/api/pv-strings/backfill", "kaputt").await;
    assert_eq!((r.status, r.json()), (202, json!({ "ok": true, "started": true })));
    let r = get(&pkg2, "/api/pv-strings/discover-fronius?host=example.com").await;
    assert_eq!(
        (r.status, r.json()),
        (400, json!({ "ok": false, "error": "host: IP oder Hostname im Heimnetz (z.B. 192.168.x.x, symo.local), ohne http:// und Pfad" }))
    );
    let r = get(&pkg2, "/api/pv-strings/discover").await;
    assert_eq!((r.status, r.json()), (502, json!({ "ok": false, "error": "VRM-Zugang fehlt (Integrationen → VRM Cloud)" })));
    let r = get(&pkg, "/api/pv-strings/export.csv?id=s&start=gestern").await;
    assert_eq!((r.status, r.json()), (400, json!({ "ok": false, "error": "invalid_timestamp" })));
    let r = get(&pkg, "/api/pv-strings/export.csv?id=x").await;
    assert_eq!((r.status, r.json()), (404, json!({ "ok": false, "error": "unknown string id" })));
    let r = get(&pkg, "/api/pv-strings/export.csv?id=s&end=2026-06-01T00:00:00Z").await;
    assert_eq!((r.status, r.text.as_str()), (200, "timestamp;pv_power\n"));
    assert_eq!(r.headers["content-type"], "text/csv; charset=utf-8");
    assert_eq!(r.headers["content-disposition"], "attachment; filename=\"pvnode-s.csv\"");
    assert_eq!(r.headers["cache-control"], "no-store");
    for q in ["", "?n=0", "?n=abc", "?n=1000", "?n=1.5"] {
        let r = get(&pkg, &format!("/api/pv-strings/mppt-export.csv{q}")).await;
        assert_eq!((r.status, r.json()), (400, json!({ "ok": false, "error": "n: MPPT-Modulnummer 1..999" })), "{q}");
    }
    let r = get(&pkg, "/api/pv-strings/mppt-export.csv?n=%203%20&start=x").await;
    assert_eq!(r.status, 400, "Zeit nach der Nummer geprüft");
    let r = get(&pkg, "/api/pv-strings/mppt-export.csv?n=0x3").await;
    assert_eq!((r.status, r.headers["content-disposition"].to_str().unwrap()), (200, "attachment; filename=\"pvnode-mppt-3.csv\""));
    // Übersicht: ohne Ablage sofort, Abdeckung 0.
    let r = get(&pkg, "/api/pv-strings").await;
    let b = r.json();
    assert_eq!((r.status, b["ok"].clone(), b["sources"][0]["slots"].clone()), (200, json!(true), json!(0)));
    assert_eq!(b["status"]["backfill"]["running"], json!(true));
}

#[tokio::test]
async fn mppt_mit_live_werten() {
    let ctx = ctx_with(json!({ "pvStrings": { "mppt": { "labels": { "7": "Sieben" }, "kwp": { "2": 3.3 } } } }));
    let w = ctx.state.writer(Slice::Victron).unwrap();
    w.set(json!({ "mppt": [{ "n": 2, "w": 1500.5, "v": null }, { "n": "3", "w": "x", "v": "410" }, { "n": 0, "w": 1 }, { "n": 2, "w": 1600, "v": 400 }] }));
    let pkg = HistoryPackage::new(&ctx);
    let r = get(&pkg, "/api/pv-strings/mppt").await;
    let b = r.json();
    assert_eq!((r.status, b["ok"].clone(), b["enabled"].clone()), (200, json!(true), json!(true)));
    let pick: Vec<Value> = b["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| json!([s["n"], s["label"], s["kwp"], s["liveW"], s["liveV"], s["windowDays"]]))
        .collect();
    assert_eq!(
        pick,
        vec![
            json!([2, "MPPT 2", 3.3, 1600, 400, 90]),
            json!([3, "MPPT 3", null, null, 410, 90]),
            json!([7, "Sieben", null, null, null, 90]),
        ]
    );
    let ctx2 = ctx_with(json!({}));
    let r = get(&HistoryPackage::new(&ctx2), "/api/pv-strings/mppt").await;
    assert_eq!(r.json(), json!({ "ok": true, "enabled": false, "sources": [] }));
}

#[derive(Default)]
struct Nachimport {
    state: Mutex<Value>,
    runs: Mutex<Vec<(Value, Value)>>,
}

#[async_trait]
impl PvnodeBackfillPort for Nachimport {
    fn available(&self) -> bool {
        true
    }
    async fn run(&self, from: &Value, to: &Value) -> Value {
        self.runs.lock().unwrap().push((from.clone(), to.clone()));
        json!({ "ok": true })
    }
    fn get_status(&self) -> Value {
        self.state.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn admin_nachimport_wie_node() {
    let ctx = ctx_with(json!({}));
    let pkg = HistoryPackage::new(&ctx);
    let r = post(&pkg, "/api/admin/backfill", "{}").await;
    assert_eq!((r.status, r.json()), (503, json!({ "error": "pvnode_backfill_service_unavailable" })));
    let r = get(&pkg, "/api/admin/backfill/status").await;
    assert_eq!((r.status, r.json()), (200, json!({ "state": "unavailable" })));
    let port = Arc::new(Nachimport::default());
    ctx.ports.pvnode_backfill.install(port.clone());
    let e = |s: u16, m: &str| (s, json!({ "error": m }));
    let big = format!(r#"{{"from":"2026-01-01","to":"2026-01-02","x":"{}"}}"#, "a".repeat(4100));
    for (body, want) in [
        ("{kaputt", e(400, "invalid_json_body")),
        (big.as_str(), e(400, "invalid_json_body")),
        ("", e(400, "from and to must be YYYY-MM-DD")),
        ("null", e(400, "from and to must be YYYY-MM-DD")),
        (r#"{"from":"2026-1-01","to":"2026-01-02"}"#, e(400, "from and to must be YYYY-MM-DD")),
        (r#"{"from":"2026-01-01","to":"2026-01-02\n"}"#, e(400, "from and to must be YYYY-MM-DD")),
        (r#"{"from":"2026-02-01","to":"2026-01-02"}"#, e(400, "from must be <= to")),
    ] {
        let r = post(&pkg, "/api/admin/backfill", body).await;
        assert_eq!((r.status, r.json()), want, "{body}");
    }
    *port.state.lock().unwrap() = json!({ "state": "running", "done": 3 });
    let r = post(&pkg, "/api/admin/backfill", r#"{"from":"2026-01-01","to":"2026-01-01"}"#).await;
    assert_eq!((r.status, r.json()), (409, json!({ "error": "backfill_already_running", "status": { "state": "running", "done": 3 } })));
    *port.state.lock().unwrap() = json!({ "state": "idle" });
    let r = post(&pkg, "/api/admin/backfill", r#"{"from":"2026-01-01","to":"2026-01-01"}"#).await;
    assert_eq!((r.status, r.json()), (202, json!({ "status": "started", "from": "2026-01-01", "to": "2026-01-01" })));
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(*port.runs.lock().unwrap(), vec![(json!("2026-01-01"), json!("2026-01-01"))]);
    let l = ctx.events.recent(5).into_iter().find(|x| x.event == "backfill_started").expect("Protokoll");
    assert_eq!(
        l.details,
        json!({ "kind": "pvnode", "actor": "admin", "actorIp": "", "range": { "from": "2026-01-01", "to": "2026-01-01" } })
    );
    let r = get(&pkg, "/api/admin/backfill/status").await;
    assert_eq!(r.json(), json!({ "state": "idle" }));
}

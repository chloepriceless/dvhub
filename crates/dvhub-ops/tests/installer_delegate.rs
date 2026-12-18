//! Beleg-Tests A-P16-30…35 (Ledger „routen-installateur“): die `/api/installer/*`-Delegierungen aus
//! `routes-api.js:2994–3001` gegen die ECHTEN Routen (`dvhub_ops::routes`) und einen Upstream-Stub
//! (lokaler `TcpListener` – Ziel der Delegierung ist cfg `httpPort`, routes-api.js:3060–3100).
//!
//! Abgedeckt (vor der Implementierung: alle Calls 404, weil kein Route-Eintrag existiert → rot):
//!
//! * A-P16-30 `GET /api/installer/status`: 503 `installer_portal_disabled` (Portal aus, @3107),
//!   401 `installer_session_invalid` (@3113), 403 `license_required` (Lizenz-Gate @3326–3331),
//!   200 + Body-Throughput mit `authorization: Bearer <apiToken>` + `x-dvhub-installer: 1` am
//!   Upstream (3067–3069) und 502 `installer_delegate_failed` (@3090), wenn der Upstream stirbt;
//! * A-P16-31 `GET /api/installer/history/summary`: 403 `pro_required` des Upstreams unverändert
//!   durchgereicht (3079–3085), Query `?view=week` landet am Upstream (3344–3346);
//! * A-P16-32 `GET /api/installer/history/raw`: Body der Ziel-Route identisch, `?limit=5` durchgereicht;
//! * A-P16-33 `GET /api/installer/updates/check` (`INSTALLER_SUPPORT_ROUTES`, 3017–3023): Lizenz „nur
//!   kWp-cap“ (`isSupportEligible` ja, `isProActive` nein) → NICHT 403, sondern Delegierung; Lizenz
//!   ganz aus → 403 `license_required`;
//! * A-P16-34 `GET /api/installer/support-tunnel/status`: Status-Readthrough (identischer Body);
//! * A-P16-35 `POST /api/installer/support-tunnel/close`: ohne Freigabe-Gate (`allowTunnel: false`
//!   blockt nicht), Body `{}` als JSON am Upstream (3343–3348), keine Query bei POST,
//!   Upstream-Fehler → 502 `installer_delegate_failed`.
//!
//! Der Upstream-Stub liest Roh-HTTP vom `TcpListener` (Request-Line, Header, Body nach
//! `content-length`) und antwortet mit einer Warteschlange festgelegter Antworten; `Reply::Close`
//! beendet die Verbindung ohne Antwort (Der „Upstream stirbt“-Vektor, Node `fetch` wirft → 502).
//!
//! Ohne Datenbank/Hardware: alles läuft über Loopback-Sockets.

use base64::Engine;
use dvhub_core::http::{AuthClass, LoopbackOnly, RouteTable};
use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use dvhub_ops::license::{LicenseOptions, LicenseService, NoLicenseHttp, install_global};
use dvhub_ops::notifications::HttpPoster;
use http::Method;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// Festgelegte Uhr (2025-01-01T00:00:00Z); das Test-Zertifikat gilt 2024–2034.
const NOW_MS: i64 = 1_735_689_600_000;
const APPLIANCE_ID: &str = "appliance-delegate-01";
const API_TOKEN: &str = "secret-token";
/// Node `SIGNATURE_CONTEXT` (services/installer-portal.js).
const SIGNATURE_CONTEXT: &str = "dvhub-installer-v1";

/// Die sechs Delegations-Routen aus A-P16-30…35 (routes-api.js:2994–3001), AuthClass::Installer wie
/// die eigenen Portalrouten.
const DELEGATE_ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/installer/status"),
    ("GET", "/api/installer/history/summary"),
    ("GET", "/api/installer/history/raw"),
    ("GET", "/api/installer/updates/check"),
    ("GET", "/api/installer/support-tunnel/status"),
    ("POST", "/api/installer/support-tunnel/close"),
];

// ── Minimal-X.509 (Ed25519, DER/PEM) – identische Helfer wie in tests/installer_portal.rs ───────────────────────

fn der(tag: u8, body: &[u8]) -> Vec<u8> {
    let n = body.len();
    let mut v = Vec::with_capacity(n + 4);
    v.push(tag);
    if n < 0x80 {
        v.push(n as u8);
    } else {
        let mut bytes = Vec::new();
        let mut x = n;
        while x > 0 {
            bytes.push((x & 0xff) as u8);
            x >>= 8;
        }
        v.push(0x80 | bytes.len() as u8);
        bytes.reverse();
        v.append(&mut bytes);
    }
    v.extend_from_slice(body);
    v
}

fn der_oid(b: &[u8]) -> Vec<u8> {
    let mut v = vec![0x06u8, b.len() as u8];
    v.extend_from_slice(b);
    v
}

const ED25519_OID: [u8; 3] = [0x2b, 0x65, 0x70];
const CN_OID: [u8; 3] = [0x55, 0x04, 0x03];

/// Selbstsigniertes Zertifikat (wie `self_signed_cert` in tests/installer_portal.rs): `(pem, secret)`.
fn self_signed_cert(seed: [u8; 32], cn: &str) -> (String, ed25519_dalek::SigningKey) {
    use ed25519_dalek::{Signer, SigningKey};
    let sk = SigningKey::from_bytes(&seed);
    let vk = sk.verifying_key();
    let algid = der(0x30, &der_oid(&ED25519_OID));
    let name = |s: &str| {
        let atv = der(0x30, &[der_oid(&CN_OID), der(0x0c, s.as_bytes())].concat());
        der(0x30, &der(0x31, &atv))
    };
    let gtime = |s: &str| der(0x1b, s.as_bytes());
    let spki = der(0x30, &[algid.clone(), der(0x03, &[vec![0u8], vk.as_bytes().to_vec()].concat())].concat());
    let tbs = der(
        0x30,
        &[
            der(0xa0, &der(0x02, &[0x02])), // [0] version: v3
            der(0x02, &[0x01]),             // Seriennummer 1
            algid.clone(),
            name(cn),
            der(0x30, &[gtime("20240101000000Z"), gtime("20340101000000Z")].concat()),
            name(cn),
            spki,
        ]
        .concat(),
    );
    let sig = sk.sign(&tbs).to_bytes();
    let cert = der(0x30, &[tbs, algid, der(0x03, &[vec![0u8], sig.to_vec()].concat())].concat());
    let b64 = base64::engine::general_purpose::STANDARD.encode(&cert);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 ist ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    (pem, sk)
}

/// Node `buildSignaturePayload` + signieren (Base64), Ed25519.
fn login_signature(sk: &ed25519_dalek::SigningKey, installer_id: &str, challenge: &str) -> String {
    use ed25519_dalek::Signer as _;
    let payload = format!("{SIGNATURE_CONTEXT}\n{APPLIANCE_ID}\n{installer_id}\n{challenge}");
    base64::engine::general_purpose::STANDARD.encode(sk.sign(payload.as_bytes()).to_bytes())
}

// ── Upstream-Stub über TcpListener (Ziel der Loopback-Delegierung, cfg `httpPort`) ───────────────────────────────

/// Eine Antwort des Stubs: JSON mit Status, oder `Close` = Verbindung ohne Antwort beenden
/// (Der-Vektor „Upstream stirbt“, Node `fetch` wirft → 502 @3090).
#[derive(Clone)]
enum Reply {
    Close,
    Json(u16, Value),
}

/// Ein am Upstream ankommender Call (Zweck: Header-/Query-/Body-Forwarding prüfen, 3067–3069, 3343–3348).
#[derive(Clone)]
struct Captured {
    method: String,
    target: String,
    /// Headernamen kleingeschrieben (die Draht-Schreibweise von Hyper ist kanonisch).
    headers: Vec<(String, String)>,
    body: String,
}

#[derive(Default)]
struct StubState {
    /// Antwort-Warteschlange (wird je Anfrage aufgebraucht; leer → Standard-200).
    replies: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<Captured>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl StubState {
    fn push(&self, r: Reply) {
        lock(&self.replies).push_back(r);
    }
    fn last(&self) -> Captured {
        lock(&self.seen).last().cloned().expect("mindestens ein ankommender Call")
    }
    fn count(&self) -> usize {
        lock(&self.seen).len()
    }
}

fn header_of(c: &Captured, name: &str) -> Option<String> {
    c.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

/// Roh-HTTP-Dienst:Request lesen, mitnehmen, die nächste Antwort schreiben (oder `Close`).
async fn stub_serve(listener: tokio::net::TcpListener, st: Arc<StubState>) {
    while let Ok((sock, _)) = listener.accept().await {
        let st = Arc::clone(&st);
        tokio::spawn(async move {
            let (r, mut w) = sock.into_split();
            let mut br = BufReader::new(r);
            let mut req_line = String::new();
            if br.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                return;
            }
            let mut headers = Vec::new();
            loop {
                let mut l = String::new();
                if br.read_line(&mut l).await.unwrap_or(0) == 0 {
                    break;
                }
                let t = l.trim_end_matches(['\r', '\n']);
                if t.is_empty() {
                    break;
                }
                if let Some((k, v)) = t.split_once(':') {
                    headers.push((k.trim().to_lowercase(), v.trim().to_string()));
                }
            }
            let clen: usize = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
            let mut body = vec![0u8; clen];
            if clen > 0 {
                let _ = br.read_exact(&mut body).await;
            }
            let mut parts = req_line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let target = parts.next().unwrap_or("").to_string();
            lock(&st.seen).push(Captured { method, target, headers, body: String::from_utf8_lossy(&body).into_owned() });
            let reply = lock(&st.replies).pop_front().unwrap_or(Reply::Json(200, json!({ "ok": true, "defaultUpstream": true })));
            match reply {
                Reply::Close => {
                    let _ = w.shutdown().await;
                }
                Reply::Json(status, v) => {
                    let text = serde_json::to_vec(&v).unwrap_or_default();
                    let head = format!(
                        "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        text.len()
                    );
                    let _ = w.write_all(head.as_bytes()).await;
                    let _ = w.write_all(&text).await;
                    let _ = w.shutdown().await;
                }
            }
        });
    }
}

// ── Prüfstand ────────────────────────────────────────────────────────────────────────────────────────────────────

fn test_ctx(dir: &std::path::Path, stub_port: u16) -> Ctx {
    let cfg = json!({
        "apiToken": API_TOKEN,
        "httpPort": stub_port,
        "installerPortal": { "enabled": false, "sessionTtlMin": 60 },
        // Für den „nur kWp-cap“-Zustand: 10 kWp Anlage gegen 1-kWp-Lizenz (isProActive aus, isSupportEligible an).
        "forecast": { "pv": { "totalKwp": 10.0 } },
    });
    let mut l = empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    Ctx::for_tests(l, Arc::new(FakeClock::new(NOW_MS)), Paths::for_tests(dir))
}

struct Rig {
    base: String,
    http: reqwest::Client,
}

async fn call(rig: &Rig, m: Method, path: &str, bearer: Option<&str>, session: Option<&str>, body: Option<&Value>) -> (u16, Value) {
    let mut r = rig.http.request(m.clone(), format!("{}{}", rig.base, path));
    if let Some(b) = bearer {
        r = r.bearer_auth(b);
    }
    if let Some(s) = session {
        r = r.header("x-installer-session", s);
    }
    if let Some(b) = body {
        r = r.json(b);
    }
    let resp = r.send().await.unwrap_or_else(|e| panic!("{} {path}: {e}", m.as_str()));
    let st = resp.status().as_u16();
    let v = resp.json::<Value>().await.unwrap_or(Value::Null);
    (st, v)
}

/// Node `installerErr`: `want_err(status, body, code)` prüft `{ ok:false, error }` + Statuszeeile.
fn want_err(st: u16, v: &Value, status: u16, code: &str) {
    assert_eq!(st, status, "Fehler {code} (Antwort: {v})");
    assert_eq!(v["ok"], json!(false), "{code}");
    assert_eq!(v["error"], json!(code), "{code}");
}

/// Vollständigen Portal-Login (Zertifikat registrieren → Kopplung bestätigen → Challenge/Response):
/// liefert das Sitzungs-Token für `x-installer-session`.
async fn installer_session(rig: &Rig) -> String {
    let (cert, sk) = self_signed_cert([7u8; 32], "Delegierungs-Installateur GmbH");
    let (st, v) = call(
        rig,
        Method::POST,
        "/api/installer/register",
        None,
        None,
        Some(&json!({ "name": "Delegierungs-Installateur GmbH", "cert": cert })),
    )
    .await;
    assert_eq!(st, 201, "register: {v}");
    let id = v["installerId"].as_str().expect("installerId").to_string();
    let code = v["pairingCode"].as_str().expect("pairingCode").to_string();
    let (st, v) =
        call(rig, Method::POST, "/api/installer/confirm", Some(API_TOKEN), None, Some(&json!({ "installerId": id, "pairingCode": code })))
            .await;
    assert_eq!(st, 200, "confirm: {v}");
    let (st, v) = call(rig, Method::POST, "/api/installer/login/challenge", None, None, Some(&json!({ "installerId": id }))).await;
    assert_eq!(st, 200, "challenge: {v}");
    let challenge = v["challenge"].as_str().expect("challenge").to_string();
    let signature = login_signature(&sk, &id, &challenge);
    let (st, v) = call(
        rig,
        Method::POST,
        "/api/installer/login",
        None,
        None,
        Some(&json!({ "installerId": id, "challenge": challenge, "signature": signature })),
    )
    .await;
    assert_eq!(st, 200, "login: {v}");
    v["sessionToken"].as_str().expect("sessionToken").to_string()
}

/// Routen-Inventar (rot vor der Änderung: die sechs Einträge fehlen in `routes()` → 404/kein Treffer).
#[test]
fn delegierte_installer_routen_sind_gemeldet() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instdelegate-inv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp");
    let ctx = test_ctx(&dir, 8099);
    let t = RouteTable::new(dvhub_ops::routes(&ctx)).expect("Routen sind eindeutig");
    for (m, p) in DELEGATE_ROUTES {
        let method = Method::from_bytes(m.as_bytes()).expect("Methode");
        let Some((def, _)) = t.find(&method, p) else {
            panic!("Route fehlt: {m} {p}");
        };
        assert_eq!(def.meta.auth, AuthClass::Installer, "{m} {p}: Auth-Klasse wie die eigenen Portalrouten");
        assert_eq!(def.meta.package, "P16", "{m} {p}: Besitz");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installer_delegierung_gegen_tcp_upstream_stub() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instdelegate-flow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    std::fs::write(dir.join("appliance-id"), APPLIANCE_ID).expect("appliance-id");

    // Upstream-Stub (Delegations-Ziel): Port kommt in die Konfig (`httpPort`, routes-api.js:3060–3100).
    let stub_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("stub listener");
    let stub_port = stub_listener.local_addr().expect("stub addr").port();
    let stub = Arc::new(StubState::default());
    tokio::spawn(stub_serve(stub_listener, Arc::clone(&stub)));

    let ctx = test_ctx(&dir, stub_port);

    // Lizenzdienste-Zustände über den echten Dienst (isProActive / isSupportEligible, routes-api.js:3326–3331).
    let lic = LicenseService::new(
        ctx.clone(),
        Arc::new(NoLicenseHttp),
        Arc::new(HttpPoster(ctx.http.clone())),
        LicenseOptions {
            account_public_key: None,
            activation_proxy_url: String::new(),
            keygen_base: String::new(),
            retry_delay: Duration::ZERO,
            base_dir: dir.clone(),
        },
    );
    install_global(Arc::clone(&lic));

    // Die Anlage: echte Routen auf 127.0.0.1.
    let table = RouteTable::new(dvhub_ops::routes(&ctx)).expect("Routen sind eindeutig");
    let app = table.into_router(Arc::new(LoopbackOnly), ctx.clone(), axum::Router::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
    });
    let rig = Rig { base: format!("http://{addr}"), http: reqwest::Client::new() };

    // ── A-P16-30 (1): Portal aus → 503 installer_portal_disabled (@3107) ────────────────────────────────────────
    let (st, v) = call(&rig, Method::GET, "/api/installer/status", None, None, None).await;
    want_err(st, &v, 503, "installer_portal_disabled");

    // Portal einschalten (echte Einstell-Route, Bearer übernimmt das CSRF-Gate).
    let (st, v) = call(&rig, Method::POST, "/api/installer/settings", Some(API_TOKEN), None, Some(&json!({ "enabled": true }))).await;
    assert_eq!(st, 200, "einschalten: {v}");
    assert_eq!(v["enabled"], json!(true));
    // Zugleich die Voraussetzung für A-P16-35: `allowTunnel` ist aus.
    let (st, v) = call(&rig, Method::GET, "/api/installer/settings", None, None, None).await;
    assert_eq!(st, 200, "settings: {v}");
    assert_eq!(v["allowTunnel"], json!(false));

    // ── A-P16-30 (2) + A-P16-35 (1): ohne Sitzung → 401 installer_session_invalid (@3113) ───────────────────────
    let (st, v) = call(&rig, Method::GET, "/api/installer/status", None, None, None).await;
    want_err(st, &v, 401, "installer_session_invalid");
    let (st, v) = call(&rig, Method::POST, "/api/installer/support-tunnel/close", None, None, Some(&json!({}))).await;
    want_err(st, &v, 401, "installer_session_invalid");

    // Sitzung holen (Zertifikat → Bestätigung → Challenge/Response).
    let session = installer_session(&rig).await;

    // ── A-P16-30 (3): Lizenz inaktiv → 403 license_required (@3326–3331) ────────────────────────────────────────
    let (st, v) = call(&rig, Method::GET, "/api/installer/status", None, Some(&session), None).await;
    want_err(st, &v, 403, "license_required");

    // ── A-P16-30 (4): alles ok → 200 + Header-/Query-Forwarding am Upstream (3067–3069) ─────────────────────────
    lic.set_field_for_test("status", json!("active")); // Pro aktiv (kein kWp-Cap).
    let seen_before = stub.count();
    stub.push(Reply::Json(200, json!({ "ok": true, "payload": 1 })));
    let (st, v) = call(&rig, Method::GET, "/api/installer/status?probe=1", None, Some(&session), None).await;
    assert_eq!(st, 200, "Delegierung: {v}");
    assert_eq!(v, json!({ "ok": true, "payload": 1 }), "Body unverändert durchgereicht (3079–3085)");
    assert_eq!(stub.count(), seen_before + 1, "genau ein Upstream-Call");
    let cap = stub.last();
    assert_eq!(cap.method, "GET");
    assert_eq!(cap.target, "/api/status?probe=1", "Query geht bei GET mit (3344–3346)");
    assert_eq!(header_of(&cap, "authorization"), Some(format!("Bearer {API_TOKEN}")), "3067");
    assert_eq!(header_of(&cap, "x-dvhub-installer").as_deref(), Some("1"), "3068–3069");

    // ── A-P16-30 (5): Upstream stirbt → 502 installer_delegate_failed (@3090) ───────────────────────────────────
    stub.push(Reply::Close);
    let (st, v) = call(&rig, Method::GET, "/api/installer/status", None, Some(&session), None).await;
    want_err(st, &v, 502, "installer_delegate_failed");

    // ── A-P16-31: history/summary – Upstream-403 unverändert durchgereicht, Query durch ─────────────────────────
    stub.push(Reply::Json(403, json!({ "ok": false, "error": "pro_required", "feature": "history-multiperiod" })));
    let (st, v) = call(&rig, Method::GET, "/api/installer/history/summary?view=week", None, Some(&session), None).await;
    assert_eq!(st, 403, "Upstream-403 bleibt 403 (3079–3085): {v}");
    assert_eq!(v["error"], json!("pro_required"));
    stub.push(Reply::Json(200, json!({ "ok": true, "rows": [] })));
    let (st, v) = call(&rig, Method::GET, "/api/installer/history/summary?view=week", None, Some(&session), None).await;
    assert_eq!(st, 200, "history/summary: {v}");
    assert_eq!(v, json!({ "ok": true, "rows": [] }));
    assert_eq!(stub.last().target, "/api/history/summary?view=week");

    // ── A-P16-32: history/raw – Body der Ziel-Route identisch, ?limit=5 landet am Upstream ──────────────────────
    let raw_body = json!({ "ok": true, "rows": [], "next_cursor": Value::Null });
    stub.push(Reply::Json(200, raw_body.clone()));
    let (st, v) = call(&rig, Method::GET, "/api/installer/history/raw?limit=5", None, Some(&session), None).await;
    assert_eq!(st, 200, "history/raw: {v}");
    assert_eq!(v, raw_body, "identischer Body (3079–3085)");
    assert_eq!(stub.last().target, "/api/history/raw?limit=5");

    // ── A-P16-33: updates/check – INSTALLER_SUPPORT_ROUTES → isSupportEligible (3017–3023) ──────────────────────
    // Lizenz „nur kWp-cap“: 10 kWp Anlage, 1-kWp-Lizenz → isProActive aus, isSupportEligible an.
    lic.set_field_for_test("max_kwp", json!(1.0));
    // Gegenprobe: das Pro-Gate von /api/status gilt unverändert (isProActive aus → 403).
    let (st, v) = call(&rig, Method::GET, "/api/installer/status", None, Some(&session), None).await;
    want_err(st, &v, 403, "license_required");
    // updates/check ist Support-Route: NICHT 403, sondern Delegierung.
    stub.push(Reply::Json(200, json!({ "ok": true, "updateAvailable": false })));
    let (st, v) = call(&rig, Method::GET, "/api/installer/updates/check", None, Some(&session), None).await;
    assert_eq!(st, 200, "updates/check über Support-Route: {v}");
    assert_eq!(v, json!({ "ok": true, "updateAvailable": false }));
    assert_eq!(stub.last().target, "/api/admin/update/check");
    // Lizenz ganz aus → 403 license_required.
    lic.set_field_for_test("status", json!("none"));
    let (st, v) = call(&rig, Method::GET, "/api/installer/updates/check", None, Some(&session), None).await;
    want_err(st, &v, 403, "license_required");

    // ── A-P16-34: support-tunnel/status – Readthrough (identischer Body) ────────────────────────────────────────
    lic.set_field_for_test("status", json!("active"));
    let tunnel_body = json!({ "ok": true, "open": false, "ttlMin": Value::Null });
    stub.push(Reply::Json(200, tunnel_body.clone()));
    let (st, v) = call(&rig, Method::GET, "/api/installer/support-tunnel/status", None, Some(&session), None).await;
    assert_eq!(st, 200, "support-tunnel/status: {v}");
    assert_eq!(v, tunnel_body, "identischer Body");
    assert_eq!(stub.last().target, "/api/support/tunnel/status");

    // ── A-P16-35: support-tunnel/close – kein Freigabe-Gate, Body-Forwarding, 502 bei Upstream-Fehler ───────────
    stub.push(Reply::Json(200, json!({ "ok": true })));
    let (st, v) = call(&rig, Method::POST, "/api/installer/support-tunnel/close", None, Some(&session), Some(&json!({}))).await;
    assert_eq!(st, 200, "close bei allowTunnel:false delegiert (Kill-Switch, 3343–3348): {v}");
    assert_eq!(v, json!({ "ok": true }));
    let cap = stub.last();
    assert_eq!(cap.method, "POST");
    assert_eq!(cap.target, "/api/support/tunnel/close", "bei POST keine Query (3344–3348)");
    assert_eq!(header_of(&cap, "content-type").as_deref(), Some("application/json"), "JSON-Forwarding (3347)");
    assert_eq!(cap.body, "{}", "Body geht als JSON durch");
    stub.push(Reply::Close);
    let (st, v) = call(&rig, Method::POST, "/api/installer/support-tunnel/close", None, Some(&session), Some(&json!({}))).await;
    want_err(st, &v, 502, "installer_delegate_failed");
}

// ── Prüfer-1-Nachbesserung (Mittel 1 / Niedrig 3): Host-Header-Spiegelung + content-type-Default ─────────────────
//
// Beide Tests rufen [`dvhub_ops::installer_delegate::delegate_to_internal`] direkt gegen einen
// eigenen TcpListener-Upstream auf (keine Lizenz-/Sitzungs-Gates, keine gemeinsame Prozess-Globals
// mit dem Flow-Test oben). Vor der Nachbesserung sind sie rot: ohne Host-Parameter sendet reqwest
// standardmäßig `127.0.0.1:<httpPort>` statt des Hosts der Eingangsanfrage, und eine
// Upstream-Antwort ohne `content-type` ging ohne Header durch.

/// Node ~3034–3036: `host: req.headers.host || \`127.0.0.1:${port}\`` – der Host-Header der
/// Eingangsanfrage wird gespiegelt (Host-Allowlist des Servers); der Fallback gilt, wenn die
/// Anfrage keinen Host-Header trägt. Verdrahtet über [`dvhub_ops::installer_delegate::host_of`]
/// in `installer_portal::delegate_route`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delegierter_call_spiegelt_host_header_zum_upstream() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instdelegate-host-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");

    let stub_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("stub listener");
    let stub_port = stub_listener.local_addr().expect("stub addr").port();
    let stub = Arc::new(StubState::default());
    tokio::spawn(stub_serve(stub_listener, Arc::clone(&stub)));

    let ctx = test_ctx(&dir, stub_port);

    // Eigenen Host-Header der Eingangsanfrage spiegeln: landet so am TcpListener-Upstream.
    let resp =
        dvhub_ops::installer_delegate::delegate_to_internal(&ctx, &Method::GET, "install.example.test:8443", "/api/status", "", None).await;
    assert_eq!(resp.status(), 200, "Upstream-Stub antwortet 200");
    let cap = stub.last();
    assert_eq!(cap.target, "/api/status");
    assert_eq!(
        header_of(&cap, "host").as_deref(),
        Some("install.example.test:8443"),
        "Node ~3034: host: req.headers.host || '127.0.0.1:<port>'"
    );
    // Die übrigen Delegations-Header bleiben wie 3067–3069 gesetzt.
    assert_eq!(header_of(&cap, "authorization").as_deref(), Some("Bearer secret-token"), "3067");
    assert_eq!(header_of(&cap, "x-dvhub-installer").as_deref(), Some("1"), "3068–3069");

    // Die Verdrahtungsregel von [`dvhub_ops::installer_delegate::host_of`]: ohne Host-Header →
    // Fallback `127.0.0.1:<httpPort>`, mit Host-Header → Spiegelung.
    let mut hdr = http::HeaderMap::new();
    assert_eq!(
        dvhub_ops::installer_delegate::host_of(&hdr, &ctx),
        format!("127.0.0.1:{stub_port}"),
        "Fallback wie Node `req.headers.host || 127.0.0.1:<port>`"
    );
    hdr.insert("host", http::HeaderValue::from_static("wanderer.example"));
    assert_eq!(dvhub_ops::installer_delegate::host_of(&hdr, &ctx), "wanderer.example");
}

/// Node ~3055: `'content-type': up.headers['content-type'] || 'application/json'` – eine
/// Upstream-Antwort ohne `content-type` wird mit `application/json` weitergereicht (Body und
/// Status bleiben unverändert, 3079–3085).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upstream_ohne_content_type_wird_als_json_durchgereicht() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instdelegate-ctdefault-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");

    // Upstream-Stub mit Roh-HTTP-Antwort OHNE `content-type`-Header (bewusst kein `Reply::Json`,
    // das immer `content-type: application/json` mitschreibt).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let stub_port = listener.local_addr().expect("addr").port();
    let body_text = "{\"ok\":true,\"quelle\":\"stub-ohne-content-type\"}";
    tokio::spawn(async move {
        let Ok((sock, _)) = listener.accept().await else { return };
        let (r, mut w) = sock.into_split();
        let mut br = BufReader::new(r);
        // Bis zum Header-Ende lesen: eine leere Zeile (GET ohne Körper).
        loop {
            let mut l = String::new();
            if br.read_line(&mut l).await.unwrap_or(0) == 0 {
                break;
            }
            if l.trim_end_matches(['\r', '\n']).is_empty() {
                break;
            }
        }
        let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body_text.len());
        let _ = w.write_all(head.as_bytes()).await;
        let _ = w.write_all(body_text.as_bytes()).await;
        let _ = w.shutdown().await;
    });

    let ctx = test_ctx(&dir, stub_port);
    let host = format!("127.0.0.1:{stub_port}");
    let resp = dvhub_ops::installer_delegate::delegate_to_internal(&ctx, &Method::GET, &host, "/api/status", "", None).await;
    assert_eq!(resp.status(), 200, "Status des Upstreams unverändert (3079–3085)");
    assert_eq!(
        resp.headers().get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/json"),
        "Node ~3055: 'content-type': up.headers['content-type'] || 'application/json'"
    );
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024).await.expect("Body lesbar");
    assert_eq!(&bytes[..], body_text.as_bytes(), "Body unverändert durchgereicht");
}

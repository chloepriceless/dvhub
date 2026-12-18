//! Integrationstest (ROT bis zur `dvhub-ops`-Implementierung): die 12 `/api/installer*`-Routen aus
//! `routes-api.js:2964–3360` (T-INSTALLER-PORTAL) + `services/installer-portal{,-client}.js`, gegen Attrappen auf
//! 127.0.0.1:
//!
//! * die Anlage selbst lauscht als echter axum-Server auf 127.0.0.1 (Routen aus [`dvhub_ops::routes`]);
//! * das externe Installateur-Portal ist eine Attrappe (axum auf 127.0.0.1) für `client/pair` → `POST /api/pair/claim`,
//!   `disconnect` → `POST /api/pair/release` und künftige Polls (`/api/poll`, `/api/command-result`);
//! * die Kopplung läuft wie in Node komplett über HTTP: Zertifikat registrieren, Kopplungscode bestätigen,
//!   Challenge/Response (Ed25519, Kontext `dvhub-installer-v1\n<applianceId>\n<installerId>\n<challenge>`),
//!   Session-Token über `X-Installer-Session`, CSRF-`uiToken` aus `GET /api/installer/settings`.
//!
//! Abgedeckt sind die Status-Vektoren aus `INSTALLER_ERR_STATUS` (routes-api.js:2969–2976) und die `hints`-Tabelle
//! des Kopplungspfads (routes-api.js:3171–3177), dazu zwei Verdrahtungspunkte:
//!
//! * **Error-Ack über `Ops::set_error_ack`**: der Quittungs-Cursor des Portal-Clients
//!   (Node `installerPortalClient.errorAckId()`) kommt aus dem `OpsControl`-Port.
//! * **`storageErrorCode` aus `relay_sidecar`**: scheitert das Speichern der Einstellungen (`config_save_failed`),
//!   trägt die Antwort den stabilen Speichercode (`ENOSPC` → `disk_full`) im `detail` – siehe
//!   `docs/abweichungen/q-p16-installateur-red-test.md`.
//!
//! Das Test-X.509 ist ein selbst signiertes Ed25519-Zertifikat, hier in minimaler DER/PEM-Encoding erzeugt (keine
//! Fremd-Abhängigkeit); `register`/`login` müssen es parsen wie Node `crypto.X509Certificate`.

use async_trait::async_trait;
use axum::extract::{Json, State};
use axum::response::Response;
use base64::Engine;
use dvhub_core::http::{AuthClass, LoopbackOnly, RouteTable, json as http_json};
use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use dvhub_ops::ops_control::{Ops, ServiceSettings};
use dvhub_ops::web::{ConfigWriter, DirectConfigWriter, set_config_writer};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

/// Festgelegte Uhr (2025-01-01T00:00:00Z); das Test-Zertifikat gilt 2024–2034.
const NOW_MS: i64 = 1_735_689_600_000;
const APPLIANCE_ID: &str = "appliance-test-01";
const API_TOKEN: &str = "secret-token";
/// Node `publicView`-Hinweis bei `pending` (routes-api.js `hint`).
const HINT_PENDING: &str = "kopplungscode_bestaetigt_den_kunden_in_seiner_dvhub_oberflaeche";
/// Node `SIGNATURE_CONTEXT` (services/installer-portal.js).
const SIGNATURE_CONTEXT: &str = "dvhub-installer-v1";

// ── Minimal-X.509 (Ed25519, DER/PEM) – wie Node `crypto.generateKeyPairSync` + `new X509Certificate` ────────────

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

/// Selbstsigniertes v3-Zertifikat mit Ed25519-Schlüssel: `(pem, secret)`.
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
fn login_signature(sk: &ed25519_dalek::SigningKey, appliance_id: &str, installer_id: &str, challenge: &str) -> String {
    use ed25519_dalek::Signer as _;
    let payload = format!("{SIGNATURE_CONTEXT}\n{appliance_id}\n{installer_id}\n{challenge}");
    base64::engine::general_purpose::STANDARD.encode(sk.sign(payload.as_bytes()).to_bytes())
}

// ── Attrappe des externen Installateur-Portals (services/installer-portal-client.js spricht es an) ───────────────

#[derive(Default)]
struct PortalStub {
    /// Empfangene `POST /api/pair/claim`-Körper.
    claims: Mutex<Vec<Value>>,
    /// Wartende `(status, body)`-Antworten für `claim` (aufgebraucht; leer = Standard-Erfolg).
    claim_replies: Mutex<VecDeque<(u16, Value)>>,
    /// Empfangene `POST /api/pair/release`-Aufrufe.
    releases: Mutex<Vec<Value>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn stub_claim(State(st): State<Arc<PortalStub>>, body: Option<Json<Value>>) -> Response {
    if let Some(Json(b)) = &body {
        lock(&st.claims).push(b.clone());
    }
    match lock(&st.claim_replies).pop_front() {
        Some((s, v)) => http_json(StatusCode::from_u16(s).expect("Status"), &v),
        None => http_json(StatusCode::OK, &json!({ "ok": true, "applianceToken": "appliance-tok-1", "status": "approved" })),
    }
}

async fn stub_release(State(st): State<Arc<PortalStub>>, body: Option<Json<Value>>) -> Response {
    lock(&st.releases).push(body.map(|Json(b)| b).unwrap_or(Value::Null));
    http_json(StatusCode::OK, &json!({ "ok": true }))
}

async fn stub_poll(State(_st): State<Arc<PortalStub>>, _body: Option<Json<Value>>) -> Response {
    // Noch nie per HTTP ausgelöst (Poll-Takt 30 s); antwortet „freigegeben/leer“, damit ein früh pollender
    // Client nicht hängt.
    http_json(StatusCode::OK, &json!({ "ok": true, "approved": true, "commands": [], "errorsAck": 0 }))
}

async fn stub_result(State(_st): State<Arc<PortalStub>>, _body: Option<Json<Value>>) -> Response {
    http_json(StatusCode::OK, &json!({ "ok": true }))
}

// ── Speicher-Weg, der mit ENOSPC scheitert (storageErrorCode-Vektor) ─────────────────────────────────────────────

struct EnospcWriter;

#[async_trait]
impl ConfigWriter for EnospcWriter {
    async fn save_and_apply(&self, _ctx: &Ctx, _next: Value) -> Result<Value, String> {
        Err("ENOSPC: no space left on device".into())
    }
}

// ── Prüfstand ────────────────────────────────────────────────────────────────────────────────────────────────────

fn test_ctx(dir: &std::path::Path) -> Ctx {
    let cfg = json!({
        "apiToken": API_TOKEN,
        "httpPort": 8099,
        "installerPortal": { "enabled": true, "sessionTtlMin": 60 },
    });
    let mut l = empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    Ctx::for_tests(l, Arc::new(FakeClock::new(NOW_MS)), Paths::for_tests(dir))
}

/// Die 12 selbst bedienten `/api/installer*`-Routen (routes-api.js:2964–3360; die `INSTALLER_DELEGATE`-Ziele sind
/// keine eigenen Routen, sondern Loopback-Delegierungen).
const INSTALLER_ROUTES: &[(&str, &str)] = &[
    ("POST", "/api/installer/register"),
    ("POST", "/api/installer/login/challenge"),
    ("POST", "/api/installer/login"),
    ("GET", "/api/installer/list"),
    ("POST", "/api/installer/confirm"),
    ("POST", "/api/installer/revoke"),
    ("GET", "/api/installer/settings"),
    ("POST", "/api/installer/settings"),
    ("POST", "/api/installer/client/pair"),
    ("GET", "/api/installer/client/status"),
    ("POST", "/api/installer/client/disconnect"),
    ("GET", "/api/installer/info"),
];

/// Routen-Inventar: alle 12 im Paket `dvhub-ops`, Zugriffsklassen wie `schema/routes.json` (Registrierung, Anmeldung und
/// Info prüfen selbst; Liste, Freigabe, Widerruf, Einstellungen und Kopplung sind Kundenrouten).
#[test]
fn zwölf_installer_routen_sind_gemeldet() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instportal-inv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp");
    let ctx = test_ctx(&dir);
    let t = RouteTable::new(dvhub_ops::routes(&ctx)).expect("Routen sind eindeutig");
    for (m, p) in INSTALLER_ROUTES {
        let method = Method::from_bytes(m.as_bytes()).expect("Methode");
        let Some((def, _)) = t.find(&method, p) else {
            panic!("Route fehlt: {m} {p}");
        };
        let own =
            matches!(*p, "/api/installer/register" | "/api/installer/login/challenge" | "/api/installer/login" | "/api/installer/info");
        let want = if own { AuthClass::Installer } else { AuthClass::LanOrToken };
        assert_eq!(def.meta.auth, want, "{m} {p}: Auth-Klasse");
        assert_eq!(def.meta.package, "P16", "{m} {p}: Besitz");
        assert_eq!(def.meta.path.as_str(), *p);
    }
}

struct Rig {
    base: String,
    http: reqwest::Client,
    stub: Arc<PortalStub>,
}

impl Rig {
    async fn req(&self, m: Method, path: &str, body: Option<&Value>, bearer: Option<&str>, session: Option<&str>) -> (u16, Value) {
        let mut r = self.http.request(m.clone(), format!("{}{}", self.base, path));
        if let Some(b) = bearer {
            r = r.bearer_auth(b);
        }
        if let Some(s) = session {
            r = r.header("x-installer-session", s);
        }
        if let Some(b) = body {
            r = r.json(b);
        }
        let resp = r.send().await.unwrap_or_else(|e| panic!("{m} {path}: {e}"));
        let st = resp.status().as_u16();
        let v = resp.json::<Value>().await.unwrap_or(Value::Null);
        (st, v)
    }
    async fn get(&self, p: &str) -> (u16, Value) {
        self.req(Method::GET, p, None, None, None).await
    }
    async fn post(&self, p: &str, b: Value) -> (u16, Value) {
        self.req(Method::POST, p, Some(&b), None, None).await
    }
    async fn post_bearer(&self, p: &str, b: Value) -> (u16, Value) {
        self.req(Method::POST, p, Some(&b), Some(API_TOKEN), None).await
    }
}

/// Node `installerErr`: `expect_err(status, body, code)` prüft `{ ok:false, error }` + Statuszeeile.
fn want_err(st: u16, v: &Value, status: u16, code: &str) {
    assert_eq!(st, status, "Fehler {code} (Antwort: {v})");
    assert_eq!(v["ok"], json!(false), "{code}");
    assert_eq!(v["error"], json!(code), "{code}");
}

fn is_installer_id(s: &str) -> bool {
    (8..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_pairing_code(s: &str) -> bool {
    s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installer_portal_fluss_gegen_attrappen_auf_127_0_0_1() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instportal-flow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    // Node `readApplianceId(dataDir)`: der Kunde braucht die ID fürs Portal.
    std::fs::write(dir.join("appliance-id"), APPLIANCE_ID).expect("appliance-id");

    let ctx = test_ctx(&dir);

    // Anlage: echte Routen (`dvhub-ops` + Gerüst) auf 127.0.0.1, Auth der Installer-Routen prüfen themselves.
    let table = RouteTable::new(dvhub_ops::routes(&ctx)).expect("Routen sind eindeutig");
    let app = table.into_router(Arc::new(LoopbackOnly), ctx.clone(), axum::Router::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
    });

    // Attrappe des externen Portals auf 127.0.0.1.
    let stub = Arc::new(PortalStub::default());
    // Unter `/portal`: Node hängt `/api/...` an die volle Portal-URL (der Pfad bleibt erhalten).
    let stub_app = axum::Router::new().nest(
        "/portal",
        axum::Router::new()
            .route("/api/pair/claim", axum::routing::post(stub_claim))
            .route("/api/pair/release", axum::routing::post(stub_release))
            .route("/api/poll", axum::routing::post(stub_poll))
            .route("/api/command-result", axum::routing::post(stub_result))
            .with_state(stub.clone()),
    );
    let slistener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("stub listener");
    let saddr = slistener.local_addr().expect("stub addr");
    tokio::spawn(async move {
        let _ = axum::serve(slistener, stub_app).await;
    });
    let portal_url = format!("http://{saddr}/portal");

    let rig = Rig { base: format!("http://{addr}"), http: reqwest::Client::new(), stub: Arc::clone(&stub) };

    // ── 1. register (routes-api.js:3086–3107; installer-portal.js `register`) ───────────────────────────────────
    let (st, v) = rig.post("/api/installer/register", json!({})).await;
    want_err(st, &v, 400, "invalid_certificate");

    let (cert1, _sk1) = self_signed_cert([1u8; 32], "Solar Installateure GmbH");
    let body1 = json!({ "name": "Solar Installateure GmbH", "company": "Solar GmbH", "cert": cert1 });
    let (st, v) = rig.post("/api/installer/register", body1.clone()).await;
    assert_eq!(st, 201, "neue Registrierung: 201 (Antwort: {v})");
    assert_eq!(v["ok"], json!(true));
    let id1 = v["installerId"].as_str().expect("installerId").to_string();
    assert!(is_installer_id(&id1), "installerId wie INSTALLER_ID_RE: {id1}");
    assert_eq!(v["status"], json!("pending"));
    let code1 = v["pairingCode"].as_str().expect("pairingCode").to_string();
    assert!(is_pairing_code(&code1), "pairingCode wie PAIRING_CODE_RE: {code1}");
    assert_eq!(v["hint"], json!(HINT_PENDING));
    assert_eq!(v["installer"]["id"], json!(id1));
    assert_eq!(v["installer"]["company"], json!("Solar GmbH"));
    // Node `publicView`: der Kopplungs-Code steht nie in der Installateur-Sicht (nur im Feld `pairingCode` der Antwort).
    assert!(v["installer"].get("pairingCode").is_none(), "Sicht ohne pairingCode: {v}");

    // Gleiches Zertifikat erneut: 200, neuer Kopplungs-Code, bleibt pending.
    let (st, v) = rig.post("/api/installer/register", body1.clone()).await;
    assert_eq!(st, 200, "erneute Registrierung: 200 (Antwort: {v})");
    assert_eq!(v["status"], json!("pending"));
    let code_active = v["pairingCode"].as_str().expect("neuer pairingCode").to_string();
    assert!(is_pairing_code(&code_active));

    // Neues Zertifikat ohne Namen: 400 name_required.
    let (cert2, _sk2) = self_signed_cert([2u8; 32], "Zwei GmbH");
    let (st, v) = rig.post("/api/installer/register", json!({ "cert": cert2, "company": "Zwei" })).await;
    want_err(st, &v, 400, "name_required");

    // ── 2. settings + CSRF-uiToken (routes-api.js:3157–3196; issueUiToken aus t.status-Pfad) ────────────────────
    let (st, v) = rig.get("/api/installer/settings").await;
    assert_eq!(st, 200, "settings: {v}");
    assert_eq!(v["ok"], json!(true));
    assert_eq!(v["enabled"], json!(true));
    assert_eq!(v["allowTunnel"], json!(false));
    assert_eq!(v["allowUpdates"], json!(false));
    assert_eq!(v["sessionTtlMin"], json!(60));
    let ui = v["uiToken"].as_str().expect("uiToken").to_string();
    assert_eq!(ui.len(), 32, "uiToken wie crypto.randomBytes(16).toString('hex')");

    let (st, v) = rig.post("/api/installer/settings", json!({ "enabled": "ja", "uiToken": ui })).await;
    want_err(st, &v, 400, "enabled_must_be_boolean");
    let (st, v) = rig.post("/api/installer/settings", json!({ "uiToken": ui })).await;
    want_err(st, &v, 400, "enabled_must_be_boolean");
    let (st, v) = rig.post("/api/installer/settings", json!({ "allowTunnel": true })).await;
    want_err(st, &v, 403, "ui_token_required");
    let (st, v) = rig.post("/api/installer/settings", json!({ "allowTunnel": true, "uiToken": ui })).await;
    assert_eq!(st, 200, "einschalten mit uiToken: {v}");
    assert_eq!(v["allowTunnel"], json!(true));
    let (_st, v) = rig.get("/api/installer/settings").await;
    assert_eq!(v["allowTunnel"], json!(true), "Freigabe gilt");

    // ── 3. client/pair gegen die Portal-Attrappe (NAT-Modell, installer-portal-client.js `claim`) ───────────────
    let (st, v) = rig.get("/api/installer/client/status").await;
    assert_eq!(st, 200, "client/status: {v}");
    assert_eq!(v["ok"], json!(true));
    assert_eq!(v["paired"], json!(false));
    assert_eq!(v["applianceId"], json!(APPLIANCE_ID));

    // Codes/URLs vor dem Netz geprüft: 400 (hints-Tabelle routes-api.js:3171–3177).
    let (st, v) = rig
        .post("/api/installer/client/pair", json!({ "portalUrl": "http://127.0.0.1:1/x", "pairingCode": "12ab45", "uiToken": ui }))
        .await;
    want_err(st, &v, 400, "pairing_code_invalid");
    let (st, v) = rig.post("/api/installer/client/pair", json!({ "portalUrl": "notaurl", "pairingCode": "123456", "uiToken": ui })).await;
    want_err(st, &v, 400, "portal_url_not_allowed");

    // Portal lehnt ab (pairing_not_found → 404), danach Erfolg.
    lock(&rig.stub.claim_replies).push_back((404, json!({ "ok": false, "error": "pairing_not_found" })));
    let (st, v) = rig.post("/api/installer/client/pair", json!({ "portalUrl": portal_url, "pairingCode": "654321", "uiToken": ui })).await;
    want_err(st, &v, 404, "pairing_not_found");
    let claim = lock(&rig.stub.claims).last().cloned().expect("claim eingegangen");
    assert_eq!(claim["applianceId"], json!(APPLIANCE_ID), "claim trägt die Anlagen-ID");
    assert_eq!(claim["code"], json!("654321"));

    let (st, v) = rig.post("/api/installer/client/pair", json!({ "portalUrl": portal_url, "pairingCode": "654321", "uiToken": ui })).await;
    assert_eq!(st, 200, "pair: {v}");
    assert_eq!(v["ok"], json!(true));
    assert_eq!(v["status"], json!("approved"));
    assert_eq!(v["portalUrl"], json!(portal_url));

    let (st, v) = rig.get("/api/installer/client/status").await;
    assert_eq!(st, 200);
    assert_eq!(v["paired"], json!(true));
    assert_eq!(v["approved"], json!(true));
    assert_eq!(v["portalUrl"], json!(portal_url));

    // ── 4. confirm/revoke/list (Kundeneite, routes-api.js:3110–3268) ─────────────────────────────────────────────
    let (st, v) = rig.post("/api/installer/confirm", json!({ "installerId": id1, "pairingCode": "000000", "uiToken": ui })).await;
    want_err(st, &v, 403, "pairing_code_invalid");
    let (st, v) = rig.post("/api/installer/confirm", json!({ "installerId": "deadbeef", "pairingCode": "123456", "uiToken": ui })).await;
    want_err(st, &v, 404, "installer_not_found");
    // Ohne uiToken/Bearer: CSRF-Gate.
    let (st, v) = rig.post("/api/installer/confirm", json!({ "installerId": id1, "pairingCode": code_active })).await;
    want_err(st, &v, 403, "ui_token_required");
    let (st, v) = rig.post("/api/installer/confirm", json!({ "installerId": id1, "pairingCode": code_active, "uiToken": ui })).await;
    assert_eq!(st, 200, "confirm: {v}");
    assert_eq!(v["installer"]["status"], json!("active"));
    assert!(v["installer"]["confirmedAt"].is_string(), "confirmedAt gesetzt");
    let (st, v) = rig.post("/api/installer/confirm", json!({ "installerId": id1, "pairingCode": code_active, "uiToken": ui })).await;
    assert_eq!(st, 200);
    assert_eq!(v["alreadyActive"], json!(true));

    let (st, v) = rig.get("/api/installer/list").await;
    assert_eq!(st, 200, "list: {v}");
    assert_eq!(v["enabled"], json!(true));
    assert_eq!(v["applianceId"], json!(APPLIANCE_ID));
    let listed = v["installers"].as_array().expect("installers[]").iter().find(|i| i["id"] == json!(id1)).expect("id1 gelistet");
    assert_eq!(listed["status"], json!("active"));
    // Node `publicView`/`list()`: kein Kopplungs-Code in der Liste (sonst könnte jedes LAN-Gerät ihn lesen und bestätigen).
    assert!(listed.get("pairingCode").is_none(), "Liste ohne pairingCode: {listed}");
    // Node `register`: ein aktiver Installateur mit demselben Zertifikat bekommt keinen neuen Code (`pairingCode: null`).
    let (st, v) = rig.post("/api/installer/register", body1).await;
    assert_eq!(st, 200, "erneute Registrierung eines aktiven: {v}");
    assert_eq!(v["status"], json!("active"));
    assert_eq!(v["pairingCode"], Value::Null, "aktiv: kein neuer Code: {v}");

    // ── 5. Challenge/Response-Login (routes-api.js:3108–3129; installer-portal.js) ───────────────────────────────
    let (cert3, sk3) = self_signed_cert([3u8; 32], "Drei Solar");
    let (st, v) = rig.post("/api/installer/register", json!({ "name": "Drei Solar", "cert": cert3 })).await;
    assert_eq!(st, 201, "dritter Installateur: {v}");
    let id3 = v["installerId"].as_str().expect("installerId").to_string();
    let code3 = v["pairingCode"].as_str().expect("pairingCode").to_string();

    let (st, v) = rig.post("/api/installer/login/challenge", json!({ "installerId": id3 })).await;
    want_err(st, &v, 403, "installer_not_active");
    let (st, v) = rig.post("/api/installer/login/challenge", json!({ "installerId": "aabbccdd" })).await;
    want_err(st, &v, 404, "installer_not_found");

    let (st, v) = rig.post("/api/installer/confirm", json!({ "installerId": id3, "pairingCode": code3, "uiToken": ui })).await;
    assert_eq!(st, 200, "confirm id3: {v}");

    let (st, v) = rig.post("/api/installer/login/challenge", json!({ "installerId": id3 })).await;
    assert_eq!(st, 200, "challenge: {v}");
    let challenge = v["challenge"].as_str().expect("challenge").to_string();
    assert!(!challenge.is_empty());
    assert_eq!(v["applianceId"], json!(APPLIANCE_ID));
    assert_eq!(v["expiresInMs"], json!(60_000), "CHALLENGE_TTL_MS");
    assert_eq!(
        v["signaturePayloadHint"],
        json!(format!("{SIGNATURE_CONTEXT}\\n<applianceId>\\n{id3}\\n<challenge>")),
        "Hinweis wie Node (wortwörtliche \\n)"
    );

    // Signatur falsch (64Bytes, dekodierbar): 401; Challenge ist one-shot → danach challenge_unknown.
    let bogus = base64::engine::general_purpose::STANDARD.encode([0xabu8; 64]);
    let (st, v) = rig.post("/api/installer/login", json!({ "installerId": id3, "challenge": challenge, "signature": bogus })).await;
    want_err(st, &v, 401, "signature_invalid");
    let (st, v) = rig.post("/api/installer/login", json!({ "installerId": id3, "challenge": challenge, "signature": bogus })).await;
    want_err(st, &v, 401, "challenge_unknown");

    // Fremde Challenge → 401 challenge_mismatch.
    let (_st, v) = rig.post("/api/installer/login/challenge", json!({ "installerId": id3 })).await;
    let challenge2 = v["challenge"].as_str().expect("challenge").to_string();
    let sig3 = login_signature(&sk3, APPLIANCE_ID, &id3, &challenge2);
    let (st, v) = rig.post("/api/installer/login", json!({ "installerId": id3, "challenge": "deadbeef", "signature": sig3 })).await;
    want_err(st, &v, 401, "challenge_mismatch");

    // Richtige Signatur über den Kontext → Session-Token.
    let (_st, v) = rig.post("/api/installer/login/challenge", json!({ "installerId": id3 })).await;
    let challenge3 = v["challenge"].as_str().expect("challenge").to_string();
    let sig_ok = login_signature(&sk3, APPLIANCE_ID, &id3, &challenge3);
    let (st, v) = rig.post("/api/installer/login", json!({ "installerId": id3, "challenge": challenge3, "signature": sig_ok })).await;
    assert_eq!(st, 200, "login: {v}");
    assert_eq!(v["ok"], json!(true));
    let session = v["sessionToken"].as_str().expect("sessionToken").to_string();
    assert!(v["expiresAt"].is_string(), "expiresAt gesetzt");
    assert_eq!(v["installer"]["id"], json!(id3));

    // ── 6. Session-Gate + info (routes-api.js:3067–3083, 3270–3283) ──────────────────────────────────────────────
    let (st, v) = rig.get("/api/installer/info").await;
    want_err(st, &v, 401, "installer_session_invalid");
    let (st, v) = rig.req(Method::GET, "/api/installer/info", None, None, Some(&session)).await;
    assert_eq!(st, 200, "info: {v}");
    assert_eq!(v["ok"], json!(true));
    assert_eq!(v["applianceId"], json!(APPLIANCE_ID));
    assert_eq!(v["installer"]["id"], json!(id3));
    assert_eq!(v["updateChannel"], json!("stable"));

    // Ausschalten ist privilegien-reduzierend →geht ohne uiToken, aber mit Bearer; alle Gate-Routen 503.
    let (st, v) = rig.post_bearer("/api/installer/settings", json!({ "enabled": false })).await;
    assert_eq!(st, 200, "ausschalten: {v}");
    assert_eq!(v["enabled"], json!(false));
    let (st, v) = rig.req(Method::GET, "/api/installer/info", None, None, Some(&session)).await;
    want_err(st, &v, 503, "installer_portal_disabled");
    let (cert4, _sk4) = self_signed_cert([4u8; 32], "Solar Installateure GmbH");
    let (st, v) = rig.post("/api/installer/register", json!({ "name": "Solar", "cert": cert4 })).await;
    want_err(st, &v, 503, "installer_portal_disabled");
    let (st, v) = rig.post("/api/installer/login/challenge", json!({ "installerId": id3 })).await;
    want_err(st, &v, 503, "installer_portal_disabled");

    // list bleibt auch bei ausgeschaltetem Portal lesbar (routes-api.js:3130–3137).
    let (st, v) = rig.get("/api/installer/list").await;
    assert_eq!(st, 200, "list bei aus: {v}");
    assert_eq!(v["enabled"], json!(false));

    // Wider einschalten (erweiternd → uiToken nötig).
    let (st, v) = rig.post("/api/installer/settings", json!({ "enabled": true, "uiToken": ui })).await;
    assert_eq!(st, 200, "einschalten: {v}");
    let (st, v) = rig.req(Method::GET, "/api/installer/info", None, None, Some(&session)).await;
    assert_eq!(st, 200, "info nach einschalten: {v}");

    // ── 7. revoke + disconnect ───────────────────────────────────────────────────────────────────────────────────
    let (st, v) = rig.post("/api/installer/revoke", json!({ "installerId": "deadbeef" })).await;
    want_err(st, &v, 404, "installer_not_found");
    let (st, v) = rig.post_bearer("/api/installer/revoke", json!({ "installerId": id1 })).await;
    assert_eq!(st, 200, "revoke: {v}");
    assert_eq!(v["installer"]["status"], json!("revoked"));
    assert!(v["installer"]["revokedAt"].is_string());

    let (st, v) = rig.post("/api/installer/client/disconnect", json!({})).await;
    assert_eq!(st, 200, "disconnect: {v}");
    assert_eq!(v["ok"], json!(true));
    // Node: `retryPendingRelease()` läuft nebenher (fire-and-forget).
    for _ in 0..100 {
        if !lock(&rig.stub.releases).is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!lock(&rig.stub.releases).is_empty(), "disconnect meldet das Portal frei (retryPendingRelease)");
    let (st, v) = rig.get("/api/installer/client/status").await;
    assert_eq!(st, 200);
    assert_eq!(v["paired"], json!(false), "nach disconnect nicht mehr gekoppelt");

    // ── 8. Verdrahtungspunkte ─────────────────────────────────────────────────────────────────────
    // Error-Ack über Ops::set_error_ack (Quittungs-Cursor für die Log-Aufbewahrung, Node errorAckId()).
    let ops =
        Ops::new(ctx.clone(), ServiceSettings { service_name: "dvhub.service".into(), use_sudo: true }, std::time::Duration::from_secs(30));
    ops.set_error_ack(Arc::new(|| Some("77".to_string())));
    ctx.ports.ops_control.install(ops);
    assert_eq!(ctx.ports.ops_control.get().error_ack_id().as_deref(), Some("77"), "Error-Ack über den OpsControl-Port");

    // storageErrorCode aus relay_sidecar: scheiterndes Speichern nennt den stabilen Code im detail.
    set_config_writer(Arc::new(EnospcWriter));
    let (st, v) = rig.post("/api/installer/settings", json!({ "allowUpdates": true, "uiToken": ui })).await;
    assert_eq!(st, 500, "config_save_failed: {v}");
    assert_eq!(v["ok"], json!(false));
    assert_eq!(v["error"], json!("config_save_failed"));
    assert!(
        v["detail"].as_str().is_some_and(|d| d.contains("disk_full")),
        "detail trägt storageErrorCode (ENOSPC → disk_full), ist aber: {v}"
    );
    set_config_writer(Arc::new(DirectConfigWriter));
    let (_st, v) = rig.get("/api/installer/settings").await;
    assert_eq!(v["allowUpdates"], json!(false), "gescheitertes Speichern ändert nichts");

    // ── 9. Protokoll-Ereignisse wie Node ─────────────────────────────────────────────────────────────────────────
    let ev: Vec<String> = ctx.events.recent(200).iter().map(|e| e.event.clone()).collect();
    for want in ["installer_registered", "installer_pairing_confirmed", "installer_login", "installer_revoked", "installer_auth_failed"] {
        assert!(ev.iter().any(|e| e == want), "Ereignis {want} protokolliert (aktuell: {ev:?})");
    }
}

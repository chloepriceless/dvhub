//! Installateur-Portal auf Node-Stand (Node `services/installer-portal.js` + `routes-api.js:2964–3375` @84694cce):
//! dauerhafter Speicher (Datei, Format, 0600, Grenzen, Ablauf wartender Einträge, Rückkehr widerrufener Einträge auf
//! `pending`), Sitzungen (HMAC, `sessionGen`, Zertifikatsablauf, `lastSeenAt`, Neustart), die drei zusätzlichen
//! Delegierungen mit ihren Freigaben und `GET /api/installer/info`. Alles gegen Attrappen auf 127.0.0.1.

use base64::Engine;
use dvhub_core::http::{LoopbackOnly, RouteTable};
use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use dvhub_ops::installer_store;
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
const APPLIANCE_ID: &str = "appliance-node-01";
const API_TOKEN: &str = "secret-token";
const SIGNATURE_CONTEXT: &str = "dvhub-installer-v1";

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
#[allow(dead_code)]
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

fn store_json(dir: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("installer-portal.json")).expect("Speicherdatei")).expect("JSON")
}
fn write_store(dir: &std::path::Path, v: &Value) {
    std::fs::write(dir.join("installer-portal.json"), serde_json::to_string_pretty(v).expect("json")).expect("schreiben");
}
fn iso(ms: i64) -> String {
    dvhub_ops::jsdate::iso(ms)
}

async fn register(rig: &Rig, seed: u8, name: &str) -> (u16, Value, ed25519_dalek::SigningKey) {
    let (cert, sk) = self_signed_cert([seed; 32], &format!("Anbieter {seed}"));
    let (st, v) = call(rig, Method::POST, "/api/installer/register", None, None, Some(&json!({ "name": name, "cert": cert }))).await;
    (st, v, sk)
}

async fn confirm(rig: &Rig, id: &str, code: &str) -> (u16, Value) {
    call(rig, Method::POST, "/api/installer/confirm", Some(API_TOKEN), None, Some(&json!({ "installerId": id, "pairingCode": code }))).await
}

async fn login(rig: &Rig, sk: &ed25519_dalek::SigningKey, id: &str) -> (u16, Value) {
    let (st, v) = call(rig, Method::POST, "/api/installer/login/challenge", None, None, Some(&json!({ "installerId": id }))).await;
    if st != 200 {
        return (st, v);
    }
    let challenge = v["challenge"].as_str().expect("challenge").to_string();
    let signature = login_signature(sk, id, &challenge);
    call(
        rig,
        Method::POST,
        "/api/installer/login",
        None,
        None,
        Some(&json!({ "installerId": id, "challenge": challenge, "signature": signature })),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installateur_portal_auf_node_stand() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instnode-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    std::fs::write(dir.join("appliance-id"), APPLIANCE_ID).expect("appliance-id");

    let stub_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("stub listener");
    let stub_port = stub_listener.local_addr().expect("stub addr").port();
    let stub = Arc::new(StubState::default());
    tokio::spawn(stub_serve(stub_listener, Arc::clone(&stub)));
    let ctx = test_ctx(&dir, stub_port);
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
    let table = RouteTable::new(dvhub_ops::routes(&ctx)).expect("Routen");
    let app = table.into_router(Arc::new(LoopbackOnly), ctx.clone(), axum::Router::new());
    // Teststelle für den Support-Tunnel: Kopfzeile `x-test-support` markiert die Anfrage wie `dvhub-api` (server.rs:295).
    let app = app.layer(axum::middleware::from_fn(|mut req: axum::extract::Request, next: axum::middleware::Next| async move {
        if req.headers().contains_key("x-test-support") {
            req.extensions_mut().insert(dvhub_core::http::SupportTunnel);
        }
        next.run(req).await
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
    });
    let rig = Rig { base: format!("http://{addr}"), http: reqwest::Client::new() };
    let (st, v) = call(&rig, Method::POST, "/api/installer/settings", Some(API_TOKEN), None, Some(&json!({ "enabled": true }))).await;
    assert_eq!(st, 200, "einschalten: {v}");

    // ── 1. Speicher: Datei, Format, Rechte ──
    let (st, v, sk_a) = register(&rig, 11, "Anbieter A").await;
    assert_eq!(st, 201, "register A: {v}");
    let id_a = v["installerId"].as_str().expect("id").to_string();
    let code_a = v["pairingCode"].as_str().expect("code").to_string();
    let file = dir.join("installer-portal.json");
    assert_eq!(std::fs::metadata(&file).expect("Datei").permissions().mode() & 0o777, 0o600, "Rechte 0600");
    assert!(!dir.join("installer-portal.json.tmp").exists(), "atomar: keine .tmp-Reste");
    let s = store_json(&dir);
    let a = &s["installers"][0];
    assert_eq!(a["id"], json!(id_a));
    assert!(a["certPem"].as_str().is_some_and(|p| p.contains("BEGIN CERTIFICATE")), "certPem wie Node");
    assert_eq!(a["cn"], json!("Anbieter 11"), "cn aus dem Subjekt");
    assert_eq!(a["keyType"], json!("ed25519"));
    assert_eq!(a["status"], json!("pending"));
    assert_eq!(a["pairingCode"], json!(code_a));
    assert!(a["pairingIssuedAt"].is_string() && a["createdAt"].is_string() && a["notBefore"].is_string() && a["notAfter"].is_string());
    assert_eq!(a["confirmedAt"], Value::Null);
    assert!(a.get("sessionGen").is_none());
    // Bestand aus 1.0.x mit unbekanntem Feld: bleibt beim Schreiben erhalten (Rückweg).
    let mut s2 = s.clone();
    s2["installers"][0]["extra"] = json!("bleibt");
    write_store(&dir, &s2);
    let (st, v) = confirm(&rig, &id_a, &code_a).await;
    assert_eq!(st, 200, "confirm A: {v}");
    assert_eq!(store_json(&dir)["installers"][0]["extra"], json!("bleibt"));

    // ── Grenze wartender Einträge: 5, der sechste → 429 ──
    let mut pending_ids = Vec::new();
    for seed in 12..=16u8 {
        let (st, v, _) = register(&rig, seed, &format!("Anbieter {seed}")).await;
        assert_eq!(st, 201, "pending {seed}: {v}");
        pending_ids.push((v["installerId"].as_str().expect("id").to_string(), v["pairingCode"].as_str().expect("code").to_string()));
    }
    let (st, v, _) = register(&rig, 17, "Anbieter 17").await;
    want_err(st, &v, 429, "installer_pending_limit");

    // ── Ablauf wartender Einträge (30 min): aus der Liste, Bestätigung 410, Platz wird frei ──
    let mut s3 = store_json(&dir);
    for i in s3["installers"].as_array_mut().expect("arr") {
        if i["status"] == json!("pending") {
            i["pairingIssuedAt"] = json!(iso(NOW_MS - 31 * 60_000));
        }
    }
    write_store(&dir, &s3);
    let (st, v) = call(&rig, Method::GET, "/api/installer/list", None, None, None).await;
    assert_eq!(st, 200);
    let ids: Vec<&str> = v["installers"].as_array().expect("list").iter().filter_map(|i| i["id"].as_str()).collect();
    assert_eq!(ids, vec![id_a.as_str()], "abgelaufene wartende Einträge fehlen in der Liste");
    let (st, v) = confirm(&rig, &pending_ids[0].0, &pending_ids[0].1).await;
    want_err(st, &v, 410, "pairing_code_expired");
    let (st, v, _) = register(&rig, 17, "Anbieter 17").await;
    assert_eq!(st, 201, "Platz frei nach Ablauf: {v}");
    assert_eq!(store_json(&dir)["installers"].as_array().expect("arr").len(), 2, "abgelaufene sind beim Speichern weg");

    // ── Grenze aktiver Installateure: 20, der 21. → 409 ──
    let mut s4 = store_json(&dir);
    let base = s4["installers"][0].clone();
    for n in 0..19 {
        let mut c = base.clone();
        c["id"] = json!(format!("{:08x}", 0x1000_0000 + n));
        c["fingerprint"] = json!(format!("FP{n:02}"));
        s4["installers"].as_array_mut().expect("arr").push(c);
    }
    write_store(&dir, &s4);
    let (st, v, _) = register(&rig, 18, "Anbieter 18").await;
    want_err(st, &v, 409, "installer_limit_reached");
    let mut s5 = store_json(&dir);
    s5["installers"].as_array_mut().expect("arr").retain(|i| !i["fingerprint"].as_str().is_some_and(|f| f.starts_with("FP")));
    write_store(&dir, &s5);

    // ── 2. Sitzungen ──
    let (st, v) = login(&rig, &sk_a, &id_a).await;
    assert_eq!(st, 200, "login A: {v}");
    let token = v["sessionToken"].as_str().expect("token").to_string();
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 2, "base64url(nutzlast).base64url(hmac)");
    let payload: Value =
        serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(parts[0]).expect("b64")).expect("json");
    assert_eq!(payload["iid"], json!(id_a));
    assert_eq!(payload["g"], json!(0));
    assert_eq!(payload["exp"], json!(NOW_MS + 3_600_000));
    assert_eq!(payload["fp"].as_str().map(str::len), Some(16));
    assert!(store_json(&dir)["installers"][0]["lastSeenAt"].is_string(), "lastSeenAt beim Login");
    let (st, v) = call(&rig, Method::GET, "/api/installer/info", None, Some(&token), None).await;
    assert_eq!(st, 200, "info: {v}");
    assert_eq!(v["applianceId"], json!(APPLIANCE_ID));
    assert!(v["app"].is_object() && v["app"]["version"].is_string(), "app wie getAppVersion: {v}");
    assert!(v["uptimeSec"].is_number());
    assert_eq!(v["updateChannel"], json!("stable"));
    assert_eq!(v["installer"]["id"], json!(id_a));
    // Verfälschte, fremde und fehlende Token: 401.
    let mut bad = token.clone();
    bad.pop();
    bad.push(if token.ends_with('A') { 'B' } else { 'A' });
    for t in [bad.as_str(), "ohnepunkt", "a.", ".b", ""] {
        let (st, v) = call(&rig, Method::GET, "/api/installer/info", None, Some(t), None).await;
        want_err(st, &v, 401, "installer_session_invalid");
    }
    // Kein Token in den Protokollen.
    let logs = serde_json::to_string(&ctx.events.recent(500).iter().map(|e| format!("{e:?}")).collect::<Vec<_>>()).expect("log");
    assert!(!logs.contains(&token) && !logs.contains(parts[1]), "Token nicht im Protokoll");
    // Neustart: der Schlüssel liegt in der Datei (0600) – dasselbe Token gilt, nach Ablauf nicht mehr.
    let kf = dir.join("installer-portal-secret");
    assert_eq!(std::fs::metadata(&kf).expect("Schlüsseldatei").permissions().mode() & 0o777, 0o600);
    let mut cache = None;
    let key = installer_store::signing_key(&dir, &mut cache, || panic!("darf nicht neu erzeugen"));
    assert_eq!(hex::encode(&key), std::fs::read_to_string(&kf).expect("hex").trim());
    assert!(installer_store::verify_session_token(&key, &token, NOW_MS).is_some(), "Neustart übersteht die Sitzung");
    assert!(installer_store::verify_session_token(&key, &token, NOW_MS + 3_600_001).is_none(), "abgelaufen");
    assert!(installer_store::verify_session_token(&[7u8; 32], &token, NOW_MS).is_none(), "fremder Schlüssel");

    // Widerruf: alte Sitzung tot, sessionGen hochgezählt, unbekanntes Feld bleibt.
    let (st, v) = call(&rig, Method::POST, "/api/installer/revoke", Some(API_TOKEN), None, Some(&json!({ "installerId": id_a }))).await;
    assert_eq!(st, 200, "revoke: {v}");
    let (st, v) = call(&rig, Method::GET, "/api/installer/info", None, Some(&token), None).await;
    want_err(st, &v, 401, "installer_session_invalid");
    let s6 = store_json(&dir);
    assert_eq!(s6["installers"][0]["sessionGen"], json!(1));
    assert_eq!(s6["installers"][0]["extra"], json!("bleibt"));
    assert_eq!(s6["installers"][0]["pairingCode"], Value::Null);
    let (st, v) = call(&rig, Method::POST, "/api/installer/login/challenge", None, None, Some(&json!({ "installerId": id_a }))).await;
    want_err(st, &v, 403, "installer_not_active");
    // Neue Registrierung desselben Zertifikats: zurück auf pending, neuer Code, Name wird übernommen.
    let (cert_a, _) = self_signed_cert([11; 32], "Anbieter 11");
    let (st, v) = call(&rig, Method::POST, "/api/installer/register", None, None, Some(&json!({ "name": "A neu", "cert": cert_a }))).await;
    assert_eq!(st, 200, "erneut: {v}");
    assert_eq!(v["status"], json!("pending"));
    assert_eq!(v["installer"]["name"], json!("A neu"));
    assert_eq!(v["installerId"], json!(id_a));
    let code2 = v["pairingCode"].as_str().expect("neuer Code").to_string();
    let s7 = store_json(&dir);
    assert_eq!(s7["installers"][0]["sessionGen"], json!(1), "sessionGen bleibt");
    assert!(s7["installers"][0]["revokedAt"].is_string(), "revokedAt bleibt wie in Node");
    let (st, v) = confirm(&rig, &id_a, &code2).await;
    assert_eq!(st, 200, "confirm: {v}");
    let (st, v) = login(&rig, &sk_a, &id_a).await;
    assert_eq!(st, 200, "login nach Neukopplung: {v}");
    let token2 = v["sessionToken"].as_str().expect("token2").to_string();
    let p2: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(token2.split('.').next().expect("body")).expect("b64"),
    )
    .expect("json");
    assert_eq!(p2["g"], json!(1));
    let (st, _) = call(&rig, Method::GET, "/api/installer/info", None, Some(&token2), None).await;
    assert_eq!(st, 200);
    let (st, v) = call(&rig, Method::GET, "/api/installer/info", None, Some(&token), None).await;
    want_err(st, &v, 401, "installer_session_invalid");
    // Zertifikatsablauf gilt für Login und Sitzung.
    let mut s8 = store_json(&dir);
    s8["installers"][0]["notAfter"] = json!(iso(NOW_MS - 1));
    write_store(&dir, &s8);
    let (st, v) = call(&rig, Method::GET, "/api/installer/info", None, Some(&token2), None).await;
    want_err(st, &v, 401, "installer_session_invalid");
    let (st, v) = call(&rig, Method::POST, "/api/installer/login/challenge", None, None, Some(&json!({ "installerId": id_a }))).await;
    want_err(st, &v, 400, "certificate_expired");
    s8["installers"][0]["notAfter"] = json!(iso(NOW_MS + 86_400_000));
    write_store(&dir, &s8);
    let session = token2;

    // ── 3. Delegierungen mit Freigaben ──
    // Lizenz einspielen geht ohne Lizenz.
    lic.set_field_for_test("status", json!("none"));
    stub.push(Reply::Json(200, json!({ "ok": true, "activated": true })));
    let (st, v) = call(&rig, Method::POST, "/api/installer/license/activate", None, Some(&session), Some(&json!({ "key": "ABC" }))).await;
    assert_eq!(st, 200, "license/activate ohne Lizenz: {v}");
    let cap = stub.last();
    assert_eq!((cap.method.as_str(), cap.target.as_str()), ("POST", "/api/license/activate"));
    assert_eq!(cap.body, r#"{"key":"ABC"}"#);
    // Ohne Lizenz: updates/apply und tunnel/open gesperrt (Support-Route), Stub bleibt unberührt.
    let n = stub.count();
    let (st, v) = call(&rig, Method::POST, "/api/installer/updates/apply", None, Some(&session), Some(&json!({}))).await;
    want_err(st, &v, 403, "license_required");
    let (st, v) = call(&rig, Method::POST, "/api/installer/support-tunnel/open", None, Some(&session), Some(&json!({}))).await;
    want_err(st, &v, 403, "license_required");
    assert_eq!(stub.count(), n);
    // Lizenz gültig, Anlage zu groß: Support-Routen gehen, aber nur mit Kunden-Freigabe.
    lic.set_field_for_test("status", json!("active"));
    lic.set_field_for_test("max_kwp", json!(1.0));
    let (st, v) = call(&rig, Method::POST, "/api/installer/updates/apply", None, Some(&session), Some(&json!({}))).await;
    want_err(st, &v, 403, "updates_not_permitted");
    let (st, v) = call(&rig, Method::POST, "/api/installer/support-tunnel/open", None, Some(&session), Some(&json!({}))).await;
    want_err(st, &v, 403, "tunnel_not_permitted");
    assert_eq!(stub.count(), n, "ohne Freigabe nie ein Aufruf");
    let ev: Vec<String> = ctx.events.recent(500).iter().map(|e| format!("{e:?}")).collect();
    assert!(ev.iter().filter(|e| e.contains("installer_action_denied")).count() >= 2, "Ablehnungen protokolliert");
    // Freigaben des Kunden: jede für sich.
    let (st, v) = call(&rig, Method::POST, "/api/installer/settings", Some(API_TOKEN), None, Some(&json!({ "allowUpdates": true }))).await;
    assert_eq!(st, 200, "allowUpdates: {v}");
    let (st, v) = call(&rig, Method::POST, "/api/installer/support-tunnel/open", None, Some(&session), Some(&json!({}))).await;
    want_err(st, &v, 403, "tunnel_not_permitted");
    stub.push(Reply::Json(200, json!({ "ok": true, "applied": true })));
    let (st, v) = call(&rig, Method::POST, "/api/installer/updates/apply", None, Some(&session), Some(&json!({ "target": "1.2.3" }))).await;
    assert_eq!(st, 200, "updates/apply mit Freigabe: {v}");
    let cap = stub.last();
    assert_eq!((cap.method.as_str(), cap.target.as_str()), ("POST", "/api/admin/update/apply"));
    assert_eq!(cap.body, r#"{"target":"1.2.3"}"#);
    assert_eq!(header_of(&cap, "authorization"), Some(format!("Bearer {API_TOKEN}")));
    let (st, v) = call(&rig, Method::POST, "/api/installer/settings", Some(API_TOKEN), None, Some(&json!({ "allowTunnel": true }))).await;
    assert_eq!(st, 200, "allowTunnel: {v}");
    stub.push(Reply::Json(200, json!({ "ok": true, "open": true })));
    let (st, v) = call(
        &rig,
        Method::POST,
        "/api/installer/support-tunnel/open",
        None,
        Some(&session),
        Some(&json!({ "ttlMin": 5, "uiToken": "fremd" })),
    )
    .await;
    assert_eq!(st, 200, "tunnel/open mit Freigabe: {v}");
    let cap = stub.last();
    assert_eq!(cap.target, "/api/support/tunnel/open");
    assert_eq!(cap.body, r#"{"ttlMin":5}"#, "ein mitgeschickter uiToken wird entfernt");

    // Kommt die delegierte Öffnung selbst über den Support-Tunnel, darf sie nicht öffnen/verlängern
    // (die Markierung ginge sonst in der Loopback-Anfrage verloren).
    let n = stub.count();
    let r = rig
        .http
        .post(format!("{}/api/installer/support-tunnel/open", rig.base))
        .header("x-installer-session", &session)
        .header("x-test-support", "1")
        .json(&json!({ "ttlMin": 5 }))
        .send()
        .await
        .expect("send");
    let st = r.status().as_u16();
    let v = r.json::<Value>().await.unwrap_or(Value::Null);
    assert_eq!((st, v["error"].clone()), (403, json!("support_tunnel_self_extend")), "{v}");
    assert_eq!(stub.count(), n, "nichts darf an die Zielroute gehen");
}

//! Kopplung der Anlage zum Installateur-Portal: Kopplungsdatei, Neustart, Abmeldung, Status und Fehlerzuordnung
//! (Node `services/installer-portal-client.js` `claim`/`status`/`disconnect`/`retryPendingRelease`/`doPoll` und
//! `routes-api.js` `client/pair`, `settings` @84694cce). Das Portal ist eine Attrappe auf 127.0.0.1 unter `/portal`
//! (Node hängt `/api/...` an die volle Portal-URL); die Anlage lauscht auf 127.0.0.1.
//!
//! „Neustart“: die Kopplung steht nur in der Datei (wie Node). Der Test schreibt eine Datei im Format von 1.0.x,
//! ohne vorher zu koppeln, und prüft, dass Status und Abruf sie lesen und unbekannte Felder erhalten.

use axum::extract::{Json, State};
use axum::response::Response;
use dvhub_core::http::{LoopbackOnly, RouteTable, json as http_json};
use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use dvhub_ops::installer_client;
use dvhub_ops::installer_poller::InstallerPoller;
use dvhub_ops::installer_portal_client::PortalClient;
use dvhub_ops::web::{DirectConfigWriter, set_config_writer};
use http::{HeaderMap, Method, StatusCode};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

const NOW_MS: i64 = 1_735_689_600_000; // 2025-01-01T00:00:00Z
const NOW_ISO: &str = "2025-01-01T00:00:00.000Z";
const APPLIANCE_ID: &str = "appliance-sidecar-01";
const API_TOKEN: &str = "secret-token";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Eine am Portal angekommene Anfrage: Pfad, Token-Kopf, Körper.
type Seen = (String, String, Value);

#[derive(Default)]
struct Portal {
    seen: Mutex<Vec<Seen>>,
    claim_replies: Mutex<VecDeque<(u16, Value, u64)>>,
    release_replies: Mutex<VecDeque<u16>>,
    poll_replies: Mutex<VecDeque<(u16, Value)>>,
}

impl Portal {
    fn seen_path(&self, p: &str) -> Vec<Seen> {
        lock(&self.seen).iter().filter(|s| s.0 == p).cloned().collect()
    }
}

fn token_of(h: &HeaderMap) -> String {
    h.get("x-appliance-token").and_then(|v| v.to_str().ok()).unwrap_or("").to_string()
}

async fn p_claim(State(st): State<Arc<Portal>>, h: HeaderMap, body: Option<Json<Value>>) -> Response {
    lock(&st.seen).push(("claim".into(), token_of(&h), body.map(|Json(b)| b).unwrap_or(Value::Null)));
    let (s, v, delay) =
        lock(&st.claim_replies).pop_front().unwrap_or((200, json!({ "ok": true, "applianceToken": "tok-1", "status": "pending" }), 0));
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    http_json(StatusCode::from_u16(s).expect("status"), &v)
}
async fn p_release(State(st): State<Arc<Portal>>, h: HeaderMap, body: Option<Json<Value>>) -> Response {
    lock(&st.seen).push(("release".into(), token_of(&h), body.map(|Json(b)| b).unwrap_or(Value::Null)));
    let s = lock(&st.release_replies).pop_front().unwrap_or(200);
    http_json(StatusCode::from_u16(s).expect("status"), &json!({ "ok": s == 200 }))
}
async fn p_poll(State(st): State<Arc<Portal>>, h: HeaderMap, body: Option<Json<Value>>) -> Response {
    lock(&st.seen).push(("poll".into(), token_of(&h), body.map(|Json(b)| b).unwrap_or(Value::Null)));
    let (s, v) = lock(&st.poll_replies).pop_front().unwrap_or((200, json!({ "ok": true, "approved": true, "commands": [] })));
    http_json(StatusCode::from_u16(s).expect("status"), &v)
}

struct Rig {
    base: String,
    http: reqwest::Client,
    ui: String,
}

impl Rig {
    async fn call(&self, m: Method, path: &str, bearer: bool, body: Option<Value>) -> (u16, Value) {
        let mut r = self.http.request(m, format!("{}{}", self.base, path));
        if bearer {
            r = r.bearer_auth(API_TOKEN);
        }
        if let Some(b) = body {
            r = r.json(&b);
        }
        let resp = r.send().await.expect("Antwort");
        (resp.status().as_u16(), resp.json::<Value>().await.unwrap_or(Value::Null))
    }
    async fn pair(&self, mut body: Value) -> (u16, Value) {
        body["uiToken"] = json!(self.ui);
        self.call(Method::POST, "/api/installer/client/pair", false, Some(body)).await
    }
}

fn sidecar(dir: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("installer-portal-client.json")).expect("Kopplungsdatei")).expect("JSON")
}
fn mode(p: &std::path::Path) -> u32 {
    std::fs::metadata(p).expect("Datei").permissions().mode() & 0o777
}
fn events_text(ctx: &Ctx) -> String {
    ctx.events.recent(200).iter().map(|e| format!("{} {}", e.event, e.details)).collect::<Vec<_>>().join("\n")
}
async fn wait_for(portal: &Portal, path: &str, n: usize) {
    for _ in 0..100 {
        if portal.seen_path(path).len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{path}: weniger als {n} Anfragen angekommen");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kopplung_uebersteht_neustart_und_abmeldung_wird_nachgeholt() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instsc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    std::fs::write(dir.join("appliance-id"), APPLIANCE_ID).expect("appliance-id");
    let cfg = json!({ "apiToken": API_TOKEN, "installerPortal": { "enabled": false } });
    std::fs::write(dir.join("config.json"), cfg.to_string()).expect("config");
    let mut l = empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(NOW_MS)), Paths::for_tests(&dir));
    set_config_writer(Arc::new(DirectConfigWriter));

    // Anlage + Portal-Attrappe.
    let table = RouteTable::new(dvhub_ops::routes(&ctx)).expect("Routen");
    let app = table.into_router(Arc::new(LoopbackOnly), ctx.clone(), axum::Router::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
    });
    let portal = Arc::new(Portal::default());
    let pl = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("portal listener");
    let paddr = pl.local_addr().expect("portal addr");
    let papp = axum::Router::new().nest(
        "/portal",
        axum::Router::new()
            .route("/api/pair/claim", axum::routing::post(p_claim))
            .route("/api/pair/release", axum::routing::post(p_release))
            .route("/api/poll", axum::routing::post(p_poll))
            .with_state(portal.clone()),
    );
    tokio::spawn(async move {
        let _ = axum::serve(pl, papp).await;
    });
    let portal_url = format!("http://{paddr}/portal");
    let mut rig = Rig { base: format!("http://{addr}"), http: reqwest::Client::new(), ui: String::new() };
    let (_, s) = rig.call(Method::GET, "/api/installer/settings", false, None).await;
    rig.ui = s["uiToken"].as_str().expect("uiToken").to_string();

    // ── Nicht gekoppelt: nur ok, paired, applianceId (Node `status()` + Route) ──
    let (st, v) = rig.call(Method::GET, "/api/installer/client/status", false, None).await;
    assert_eq!((st, &v), (200, &json!({ "ok": true, "paired": false, "applianceId": APPLIANCE_ID })));

    // ── Koppeln bei ausgeschaltetem Zugang: schaltet ihn ein, Datei steht, URL ohne Schrägstrich am Ende ──
    lock(&portal.claim_replies).push_back((200, json!({ "ok": true, "applianceToken": "tok-1", "status": "pending" }), 0));
    let (st, v) = rig
        .pair(json!({ "portalUrl": format!("{portal_url}//"), "pairingCode": "123456", "name": "Haus Müller", "allowTunnel": true }))
        .await;
    assert_eq!(st, 200, "pair: {v}");
    assert_eq!(v, json!({ "ok": true, "status": "pending", "portalUrl": portal_url }));
    let claim = portal.seen_path("claim").pop().expect("claim");
    assert_eq!(claim.2["applianceId"], json!(APPLIANCE_ID));
    assert_eq!(claim.2["code"], json!("123456"));
    assert_eq!(claim.2["name"], json!("Haus Müller"));
    assert!(claim.2.get("license").is_some(), "Lizenzblock im claim (Node buildLicenseInfo)");
    let f = dir.join("installer-portal-client.json");
    assert_eq!(mode(&f), 0o600, "Geräteschlüssel nur für DVhub lesbar");
    assert!(!dir.join("installer-portal-client.json.tmp").exists(), "atomar: kein .tmp-Rest");
    let sc = sidecar(&dir);
    assert_eq!(sc["portalUrl"], json!(portal_url));
    assert_eq!(sc["applianceToken"], json!("tok-1"));
    assert_eq!(sc["approved"], json!(false));
    assert_eq!(sc["pairedAt"], json!(NOW_ISO));
    assert_eq!((&sc["lastPollAt"], &sc["lastError"]), (&Value::Null, &Value::Null));
    let (_, s) = rig.call(Method::GET, "/api/installer/settings", false, None).await;
    assert_eq!(
        (s["enabled"].clone(), s["allowTunnel"].clone()),
        (json!(true), json!(true)),
        "Kopplung schaltet Zugang und Tunnel-Haken ein"
    );
    let ev = events_text(&ctx);
    assert!(ev.contains("installer_portal_client_paired"), "{ev}");
    assert!(ev.contains("installer_portal_setting_changed"), "{ev}");
    assert!(!ev.contains("tok-1"), "Geräte-Token nie ins Protokoll: {ev}");
    let (st, v) = rig.call(Method::GET, "/api/installer/client/status", false, None).await;
    assert_eq!(st, 200);
    assert_eq!(
        v,
        json!({ "ok": true, "paired": true, "portalUrl": portal_url, "approved": false, "pairedAt": NOW_ISO, "lastPollAt": null,
                "lastError": null, "revoked": false, "applianceId": APPLIANCE_ID })
    );
    assert!(!v.to_string().contains("tok-1"), "status verrät das Token nicht");

    // ── „Neustart“: Datei im 1.0.x-Format mit unbekannten Feldern; Abruf liest, ergänzt und erhält sie ──
    let old = json!({ "portalUrl": portal_url, "applianceToken": "tok-1", "approved": false, "pairedAt": "2024-12-31T00:00:00.000Z",
                      "lastPollAt": null, "lastError": null, "errorAckId": 12, "lastDayReported": "2024-12-30", "zukunft": { "a": 1 } });
    std::fs::write(&f, serde_json::to_string_pretty(&old).expect("json")).expect("schreiben");
    let poller = InstallerPoller::default();
    let r = poller.poll_once(&ctx).await;
    assert_eq!(r["ok"], json!(true), "Abruf: {r}");
    let sc = sidecar(&dir);
    assert_eq!(sc["approved"], json!(true), "Portal hat freigegeben");
    assert_eq!(sc["lastPollAt"], json!(NOW_ISO));
    assert_eq!(sc["lastError"], Value::Null);
    assert_eq!(
        (sc["errorAckId"].clone(), sc["lastDayReported"].clone(), sc["zukunft"].clone()),
        (json!(12), json!("2024-12-30"), json!({ "a": 1 })),
        "unbekannte Felder bleiben (Rückweg zu 1.0.x)"
    );
    assert_eq!(mode(&f), 0o600);
    assert_eq!(portal.seen_path("poll").pop().expect("poll").1, "tok-1");

    // ── Fehler im Abruf stehen in lastError (Node `catch` in doPoll) ──
    lock(&portal.poll_replies).push_back((500, json!({ "ok": false, "error": "boom" })));
    let r = poller.poll_once(&ctx).await;
    assert_eq!(r, json!({ "ok": false, "error": "boom" }));
    let sc = sidecar(&dir);
    assert_eq!((sc["lastError"].clone(), sc["lastPollAt"].clone()), (json!("boom"), json!(NOW_ISO)));
    let (_, v) = rig.call(Method::GET, "/api/installer/client/status", false, None).await;
    assert_eq!(v["lastError"], json!("boom"));
    assert_eq!(
        installer_client::error_ack_id(&ctx, true).as_deref(),
        Some("12"),
        "gespeicherter Quittungs-Cursor für die Log-Aufbewahrung"
    );

    // ── Portal hat die Kopplung abgelehnt (410): gilt als widerrufen – steht in der Datei, weitere Abrufe unterbleiben ──
    lock(&portal.poll_replies).push_back((410, json!({ "ok": false, "error": "pairing_declined" })));
    assert_eq!(poller.poll_once(&ctx).await, json!({ "ok": false, "revoked": true }));
    let sc = sidecar(&dir);
    assert_eq!((sc["revoked"].clone(), sc["lastError"].clone()), (json!(true), json!("pairing_declined")));
    let polls = portal.seen_path("poll").len();
    assert_eq!(poller.poll_once(&ctx).await, json!({ "skipped": true, "reason": "revoked" }));
    assert_eq!(portal.seen_path("poll").len(), polls, "kein weiterer Abruf");
    let (_, v) = rig.call(Method::GET, "/api/installer/client/status", false, None).await;
    assert_eq!(v["revoked"], json!(true));
    assert_eq!(installer_client::error_ack_id(&ctx, true), None, "widerrufen: kein Quittungs-Cursor");

    // ── Trennen, Portal antwortet 500: Datei weg, Abmeldung vorgemerkt (0600), später nachgeholt ──
    lock(&portal.release_replies).push_back(500);
    let (st, v) = rig.call(Method::POST, "/api/installer/client/disconnect", false, Some(json!({}))).await;
    assert_eq!((st, v), (200, json!({ "ok": true })));
    assert!(!f.exists(), "Kopplungsdatei weg");
    let pend = dir.join("installer-portal-release.json");
    wait_for(&portal, "release", 1).await;
    let pr: Value = serde_json::from_str(&std::fs::read_to_string(&pend).expect("vorgemerkt")).expect("JSON");
    assert_eq!(pr["portalUrl"], json!(portal_url));
    assert_eq!(pr["applianceToken"], json!("tok-1"));
    assert_eq!(pr["applianceId"], json!(APPLIANCE_ID));
    assert_eq!(pr["since"], json!(NOW_ISO));
    assert_eq!(mode(&pend), 0o600);
    let (_, v) = rig.call(Method::GET, "/api/installer/client/status", false, None).await;
    assert_eq!(v["paired"], json!(false));
    let client = PortalClient::new();
    // Der Takt wiederholt: 503 → bleibt vorgemerkt, 200 → erledigt.
    lock(&portal.release_replies).push_back(503);
    assert_eq!(installer_client::retry_pending_release(&ctx, &client).await, json!({ "pending": true, "status": 503 }));
    assert!(pend.exists());
    assert_eq!(installer_client::retry_pending_release(&ctx, &client).await, json!({ "pending": false, "released": true }));
    assert!(!pend.exists(), "nach 200 keine Vormerkung mehr");
    let rel = portal.seen_path("release").pop().expect("release");
    assert_eq!((rel.1.as_str(), &rel.2), ("tok-1", &json!({ "applianceId": APPLIANCE_ID })), "Token im Kopf, Anlagen-ID im Körper");
    assert!(events_text(&ctx).contains("installer_portal_release_done"));
    assert!(!events_text(&ctx).contains("tok-1"));
    // 404 (Portal kennt den Eintrag nicht mehr) beendet die Vormerkung ebenfalls, ohne „released“.
    let rec = |since: &str| json!({ "portalUrl": portal_url, "applianceToken": "tok-2", "applianceId": APPLIANCE_ID, "since": since });
    std::fs::write(&pend, rec(NOW_ISO).to_string()).expect("vormerken");
    lock(&portal.release_replies).push_back(404);
    assert_eq!(installer_client::retry_pending_release(&ctx, &client).await, json!({ "pending": false, "released": false }));
    assert!(!pend.exists());
    // Nach 30 Tagen gibt die Anlage auf – ohne das Portal noch zu fragen.
    std::fs::write(&pend, rec("2024-11-30T00:00:00.000Z").to_string()).expect("vormerken");
    let n = portal.seen_path("release").len();
    assert_eq!(installer_client::retry_pending_release(&ctx, &client).await, json!({ "pending": false, "givenUp": true }));
    assert!(!pend.exists());
    assert_eq!(portal.seen_path("release").len(), n, "kein Aufruf nach dem Aufgeben");
    assert!(events_text(&ctx).contains("installer_portal_release_given_up"));
    // Ohne Vormerkung: nichts zu tun.
    assert_eq!(installer_client::retry_pending_release(&ctx, &client).await, json!({ "pending": false }));

    // ── Zugang ausschalten, während `claim` noch wartet: Antwort wird verworfen, Portal bekommt die Abmeldung ──
    lock(&portal.claim_replies).push_back((200, json!({ "ok": true, "applianceToken": "tok-late", "status": "approved" }), 400));
    let slow = {
        let (http, base, ui) = (rig.http.clone(), rig.base.clone(), rig.ui.clone());
        let url = portal_url.clone();
        tokio::spawn(async move {
            let r = http
                .post(format!("{base}/api/installer/client/pair"))
                .json(&json!({ "portalUrl": url, "pairingCode": "654321", "uiToken": ui }))
                .send()
                .await
                .expect("pair");
            (r.status().as_u16(), r.json::<Value>().await.unwrap_or(Value::Null))
        })
    };
    wait_for(&portal, "claim", 2).await;
    let (st, v) = rig.call(Method::POST, "/api/installer/settings", false, Some(json!({ "enabled": false }))).await;
    assert_eq!(
        (st, v),
        (200, json!({ "ok": true, "enabled": false })),
        "Ausschalten geht ohne Token (Kill-Switch), Antwort nur mit den Feldern"
    );
    let (st, v) = slow.await.expect("pair-Aufgabe");
    assert_eq!((st, v["error"].as_str()), (409, Some("pairing_cancelled")), "{v}");
    assert!(!f.exists(), "verworfene Kopplung nicht gespeichert");
    wait_for(&portal, "release", n + 1).await;
    assert_eq!(portal.seen_path("release").pop().expect("release").1, "tok-late", "verwaiste Anfrage im Portal wird freigegeben");

    // ── Einschalten braucht das Token (privilegien-erweiternd); Prüfreihenfolge wie Node: erst Form, dann Token ──
    let (st, v) = rig.call(Method::POST, "/api/installer/settings", false, Some(json!({ "enabled": "ja" }))).await;
    assert_eq!((st, v["error"].as_str()), (400, Some("enabled_must_be_boolean")), "Form vor Token");
    let (st, v) = rig.call(Method::POST, "/api/installer/settings", false, Some(json!({ "enabled": true }))).await;
    assert_eq!((st, v["error"].as_str()), (403, Some("ui_token_required")));
    assert!(v["detail"].is_string(), "Hinweis wie Node");
    let (st, v) = rig.call(Method::POST, "/api/installer/settings", false, Some(json!({ "enabled": true, "uiToken": rig.ui }))).await;
    assert_eq!((st, v), (200, json!({ "ok": true, "enabled": true })), "Antwort ohne uiToken");

    // ── Fehlerzuordnung des Kopplungspfads (Node `hints`) ──
    let q = |s: u16, v: Value| lock(&portal.claim_replies).push_back((s, v, 0));
    let pair_with = |code: &'static str| json!({ "portalUrl": portal_url, "pairingCode": code });
    q(409, json!({ "ok": false, "error": "pairing_already_claimed" }));
    let (st, v) = rig.pair(pair_with("111111")).await;
    assert_eq!((st, v["error"].as_str()), (409, Some("pairing_already_claimed")));
    q(400, json!({ "ok": false, "error": "etwas_neues" }));
    let (st, v) = rig.pair(pair_with("111111")).await;
    assert_eq!((st, v["error"].as_str()), (500, Some("etwas_neues")), "unbekannter Code → 500, der Status des Portals zählt nicht");
    q(404, json!({}));
    let (st, v) = rig.pair(pair_with("111111")).await;
    assert_eq!((st, v["error"].as_str()), (502, Some("claim_http_404")));
    let (st, v) = rig.pair(json!({ "portalUrl": "http://127.0.0.1:1/x", "pairingCode": "111111" })).await;
    assert_eq!(st, 502, "Portal nicht erreichbar: {v}");
    let (st, v) = rig.pair(json!({ "portalUrl": "https://8.8.8.8.invalid/x", "pairingCode": "12345a" })).await;
    assert_eq!((st, v["error"].as_str()), (400, Some("pairing_code_invalid")));
    let (st, v) = rig.pair(json!({ "portalUrl": "http://example.com/x", "pairingCode": "123456" })).await;
    assert_eq!((st, v["error"].as_str()), (400, Some("portal_url_not_allowed")));
    let (st, v) = rig
        .call(Method::POST, "/api/installer/client/pair", false, Some(json!({ "portalUrl": portal_url, "pairingCode": "123456" })))
        .await;
    assert_eq!((st, v["error"].as_str()), (403, Some("ui_token_required")), "ohne Token oder Bearer");
    assert!(!f.exists(), "nach Fehlschlägen keine Datei");
    assert!(events_text(&ctx).contains("installer_portal_pair_failed"));
    std::fs::remove_file(dir.join("appliance-id")).expect("appliance-id weg");
    let (st, v) = rig.pair(pair_with("111111")).await;
    assert_eq!((st, v["error"].as_str()), (503, Some("appliance_id_missing")));
    let (_, v) = rig.call(Method::GET, "/api/installer/client/status", false, None).await;
    assert_eq!(v["applianceId"], json!("unknown-appliance"), "Route setzt wie Node `unknown-appliance`");
}

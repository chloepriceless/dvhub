//! Die ganze Auth-Kette (`ApiAuthorizer` + `RouteTable::into_router` + `server::wrap`) an Szenarien, deren
//! Erwartung aus `routes-api.js`/`server.js` @84694cce abgelesen ist (Status, Fehlerform, Kopfzeilen).

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_api::auth::{ApiAuthorizer, SupportTunnel};
use dvhub_core::http::{self as dh, AuthClass, PathMatch, Request, RouteDef, RouteTable, handler};
use dvhub_core::{Ctx, FakeClock, Paths};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tower::ServiceExt;

fn ctx(cfg: Value) -> Ctx {
    let mut c = dvhub_core::empty_config("/x/config.json");
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(0)), Paths::for_tests("/x"))
}

fn ok(tag: &'static str) -> Arc<dyn dvhub_core::Handler> {
    handler(move |_r: Request, _c: Ctx| async move { dh::json(StatusCode::OK, &json!({ "route": tag })) })
}

fn app(c: &Ctx, container: bool) -> axum::Router {
    let t = RouteTable::new(vec![
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/status"), AuthClass::LanOrToken, ok("status")).lan_group("status"),
        RouteDef::new("P15", Method::POST, PathMatch::Exact("/api/config"), AuthClass::LanOrToken, ok("config")),
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/setup/state"), AuthClass::Bootstrap, ok("setup")),
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/healthz"), AuthClass::Public, ok("healthz")),
        RouteDef::new("P15", Method::POST, PathMatch::Exact("/api/admin/update/apply"), AuthClass::ServiceAction, ok("upd")),
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/input/push"), AuthClass::PushKey, ok("push")),
        RouteDef::new("P16", Method::GET, PathMatch::Exact("/api/installer/settings"), AuthClass::LanOrToken, ok("inst-settings")),
        RouteDef::new("P16", Method::POST, PathMatch::Exact("/api/installer/confirm"), AuthClass::LanOrToken, ok("inst-confirm")),
        RouteDef::new("P16", Method::POST, PathMatch::Exact("/api/installer/register"), AuthClass::Installer, ok("inst-register")),
        RouteDef::new("P16", Method::POST, PathMatch::Prefix("/api/installer/"), AuthClass::Installer, ok("inst-rest")),
    ])
    .expect("tabelle");
    let fallback = axum::Router::new().fallback(|| async { dh::text(StatusCode::NOT_FOUND, "not found") });
    let r = t.into_router(Arc::new(ApiAuthorizer::with_env("mybox", vec![], container)), c.clone(), fallback);
    dvhub_api::server::wrap(r, c.clone(), Some("abc123def456".into()))
}

struct Call<'a> {
    method: Method,
    uri: &'a str,
    peer: &'a str,
    headers: Vec<(&'a str, &'a str)>,
    support: bool,
}

fn get<'a>(uri: &'a str, peer: &'a str) -> Call<'a> {
    Call { method: Method::GET, uri, peer, headers: vec![("host", "192.168.1.10:8080")], support: false }
}

async fn send(app: &axum::Router, c: Call<'_>) -> (StatusCode, http::HeaderMap, Value) {
    let mut b = http::Request::builder().method(c.method).uri(c.uri);
    for (k, v) in &c.headers {
        b = b.header(*k, *v);
    }
    let mut req = b.body(Body::empty()).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>(c.peer.parse().expect("peer")));
    if c.support {
        req.extensions_mut().insert(SupportTunnel);
    }
    let r = app.clone().oneshot(req).await.expect("antwort");
    let (p, body) = r.into_parts();
    let bytes = body.collect().await.expect("body").to_bytes();
    (p.status, p.headers, serde_json::from_slice(&bytes).unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into())))
}

const LAN: &str = "192.168.1.5:5000";
const WAN: &str = "8.8.8.8:5000";
const LO: &str = "127.0.0.1:5000";

#[tokio::test]
async fn heimnetz_offen_fremde_brauchen_token() {
    let c = ctx(json!({ "apiToken": "s3cret-token-xyz" }));
    let a = app(&c, false);
    let (s, h, b) = send(&a, get("/api/status", LAN)).await;
    assert_eq!((s, b), (StatusCode::OK, json!({"route": "status"})));
    assert_eq!(h.get("x-dvhub-build").map(|v| v.as_bytes()), Some(&b"abc123def456"[..]), "Build-Kennung an json()");
    let (s, h, b) = send(&a, get("/api/status", WAN)).await;
    assert_eq!((s, b), (StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"})));
    assert_eq!(h.get("content-type").map(|v| v.as_bytes()), Some(&b"application/json"[..]), "Node writeHead ohne charset");
    assert!(h.get("x-dvhub-build").is_none());
    let mut call = get("/api/status", WAN);
    call.headers.push(("authorization", "Bearer s3cret-token-xyz"));
    assert_eq!(send(&a, call).await.0, StatusCode::OK);
    let mut call = get("/api/status", WAN);
    call.headers.push(("authorization", "Bearer falsch"));
    assert_eq!(send(&a, call).await.0, StatusCode::UNAUTHORIZED);
    let (s, _, b) = send(&a, get("/api/status?token=s3cret-token-xyz", WAN)).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({"error": "token_in_url_forbidden", "hint": "Use Authorization: Bearer <token>"})));
    // Ohne Route: erst das Tor (401), nicht 404.
    assert_eq!(send(&a, get("/api/gibtsnicht", WAN)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&a, get("/api/gibtsnicht", LAN)).await.0, StatusCode::NOT_FOUND);
    // /healthz frei.
    assert_eq!(send(&a, get("/healthz", WAN)).await.0, StatusCode::OK);
    let events: Vec<String> = c.events.recent(50).into_iter().map(|e| e.event).collect();
    assert!(events.iter().filter(|e| *e == "auth_failed").count() >= 3, "{events:?}");
    assert!(events.contains(&"token_in_url_rejected".to_string()));
}

#[tokio::test]
async fn ohne_token_503_und_rebinding_host() {
    let c = ctx(json!({}));
    let a = app(&c, false);
    let (s, _, b) = send(&a, get("/api/status", WAN)).await;
    assert_eq!((s, b), (StatusCode::SERVICE_UNAVAILABLE, json!({"error": "api_token_not_configured"})));
    let c = ctx(json!({ "apiToken": "t0ken-abcdef" }));
    let a = app(&c, false);
    let mut call = get("/api/status", LAN);
    call.headers = vec![("host", "evil.example.com:8080")];
    let (s, _, b) = send(&a, call).await;
    assert_eq!((s, b), (StatusCode::UNAUTHORIZED, json!({"error": "unauthorized", "reason": "host_not_trusted"})));
    assert!(c.events.recent(10).iter().any(|e| e.event == "lan_bypass_refused_host"));
    let c = ctx(json!({ "apiToken": "t0ken-abcdef", "allowedHosts": ["dvhub.local:8080"] }));
    let a = app(&c, false);
    let (s, _, b) = send(&a, get("/api/status", LAN)).await;
    assert_eq!((s, b), (StatusCode::BAD_REQUEST, json!({"ok": false, "error": "host_not_allowed"})));
    assert_eq!(send(&a, get("/healthz", LAN)).await.0, StatusCode::OK, "healthz vor der Host-Prüfung");
}

#[tokio::test]
async fn lan_vertrauen_restricted_und_strict() {
    let c = ctx(json!({ "apiToken": "t0ken-abcdef", "security": { "lanTrust": "restricted", "lanSafeGroups": ["status"] } }));
    let a = app(&c, false);
    assert_eq!(send(&a, get("/api/status", LAN)).await.0, StatusCode::OK);
    let mut post = get("/api/config", LAN);
    post.method = Method::POST;
    assert_eq!(send(&a, post).await.0, StatusCode::UNAUTHORIZED, "POST nie LAN-sicher");
    let c = ctx(json!({ "apiToken": "t0ken-abcdef", "security": { "lanTrust": "restricted", "lanSafeGroups": ["history"] } }));
    assert_eq!(send(&app(&c, false), get("/api/status", LAN)).await.0, StatusCode::UNAUTHORIZED, "Gruppe nicht frei");
    for trust in ["strict", "Open", "irgendwas"] {
        let c = ctx(json!({ "apiToken": "t0ken-abcdef", "security": { "lanTrust": trust } }));
        let a = app(&c, false);
        assert_eq!(send(&a, get("/api/status", LAN)).await.0, StatusCode::UNAUTHORIZED, "{trust}");
        let mut lo = get("/api/status", LO);
        lo.headers = vec![("host", "127.0.0.1:8080")];
        assert_eq!(send(&a, lo).await.0, StatusCode::OK, "Loopback immer ({trust})");
    }
    // lanCidrs/trustedClientIps engen das Heimnetz ein.
    let c = ctx(json!({ "apiToken": "t0ken-abcdef", "security": { "lanCidrs": ["10.0.0.0/8"] } }));
    assert_eq!(send(&app(&c, false), get("/api/status", LAN)).await.0, StatusCode::UNAUTHORIZED);
    let c = ctx(json!({ "apiToken": "t0ken-abcdef", "security": { "trustedClientIps": ["192.168.1.6"] } }));
    assert_eq!(send(&app(&c, false), get("/api/status", LAN)).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn support_tunnel_ist_nicht_die_box() {
    let c = ctx(json!({ "apiToken": "t0ken-abcdef", "security": { "lanTrust": "strict" } }));
    let a = app(&c, false);
    let mut call = get("/api/status", LO);
    call.headers = vec![("host", "127.0.0.1:47822")];
    call.support = true;
    assert_eq!(send(&a, call).await.0, StatusCode::UNAUTHORIZED);
    // Unter 'open' zählt 127.0.0.1 als Heimnetz-Adresse (isDefaultPrivateAddr) – wie Node.
    let c = ctx(json!({ "apiToken": "t0ken-abcdef" }));
    let mut call = get("/api/status", LO);
    call.headers = vec![("host", "127.0.0.1:47822")];
    call.support = true;
    assert_eq!(send(&app(&c, false), call).await.0, StatusCode::OK);
}

#[tokio::test]
async fn herkunft_schreibender_aufrufe() {
    let c = ctx(json!({ "apiToken": "t0ken-abcdef" }));
    let a = app(&c, false);
    let post = |origin: &'static str, host: &'static str| Call {
        method: Method::POST,
        uri: "/api/config",
        peer: LAN,
        headers: vec![("host", host), ("origin", origin)],
        support: false,
    };
    let (s, _, b) = send(&a, post("https://evil.example", "192.168.1.10:8080")).await;
    assert_eq!((s, b), (StatusCode::FORBIDDEN, json!({"ok": false, "error": "cors_origin_not_allowed"})));
    assert_eq!(send(&a, post("http://192.168.1.10:8080", "192.168.1.10:8080")).await.0, StatusCode::OK);
    let (s, _, b) = send(&a, post("http://evil.example.com:8080", "evil.example.com:8080")).await;
    assert_eq!((s, b), (StatusCode::UNAUTHORIZED, json!({"ok": false, "error": "unauthorized", "reason": "host_not_trusted"})));
    // CORS-Vorabanfrage: fremde Herkunft 403, freigegebene 204 mit ACAO.
    let pre = |origin: &'static str| Call {
        method: Method::OPTIONS,
        uri: "/api/config",
        peer: WAN,
        headers: vec![("origin", origin)],
        support: false,
    };
    let (s, _, b) = send(&a, pre("https://evil.example")).await;
    assert_eq!((s, b), (StatusCode::FORBIDDEN, json!({"error": "cors_origin_not_allowed"})));
    let c = ctx(json!({ "apiToken": "t0ken-abcdef", "corsAllowedOrigins": ["https://ha.example"] }));
    let a = app(&c, false);
    let (s, h, _) = send(&a, pre("https://ha.example")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(h.get("access-control-allow-origin").map(|v| v.as_bytes()), Some(&b"https://ha.example"[..]));
    assert_eq!(h.get("access-control-max-age").map(|v| v.as_bytes()), Some(&b"600"[..]));
    let mut g = get("/api/status", LAN);
    g.headers.push(("origin", "https://ha.example"));
    let (_, h, _) = send(&a, g).await;
    assert_eq!(h.get("vary").map(|v| v.as_bytes()), Some(&b"Origin"[..]));
}

#[tokio::test]
async fn einrichtung_container_und_rate_limit() {
    let c = ctx(json!({ "apiToken": "t0ken-abcdef" }));
    let a = app(&c, true);
    let (s, _, b) = send(&a, get("/api/setup/state", WAN)).await;
    assert_eq!((s, b), (StatusCode::FORBIDDEN, json!({"ok": false, "error": "setup_window_lan_only"})));
    let mut post = get("/api/setup/state", LAN);
    post.method = Method::POST;
    let (s, _, b) = send(&a, post).await;
    assert_eq!((s, b), (StatusCode::NOT_FOUND, json!({"ok": false, "error": "not_found"})));
    assert_eq!(send(&a, get("/api/setup/state", LAN)).await.0, StatusCode::OK);
    // Push-Eingang prüft selbst (kein LAN-Freibrief, aber auch kein Tor davor).
    assert_eq!(send(&a, get("/api/input/push", WAN)).await.0, StatusCode::OK);
    let mut upd = get("/api/admin/update/apply", LAN);
    upd.method = Method::POST;
    let (s, _, b) = send(&a, upd).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(b["code"], "container_runtime");
    // 120/min von außen (frischer Zähler), die 121. Anfrage 429 mit Retry-After.
    let a = app(&c, true);
    for i in 0..120 {
        let mut call = get("/api/status", WAN);
        call.headers.push(("authorization", "Bearer t0ken-abcdef"));
        assert_eq!(send(&a, call).await.0, StatusCode::OK, "Anfrage {}", i + 1);
    }
    let mut call = get("/api/status", WAN);
    call.headers.push(("authorization", "Bearer t0ken-abcdef"));
    let (_, h, b) = send(&a, call).await;
    assert_eq!(h.get("retry-after").map(|v| v.as_bytes()), Some(&b"60"[..]));
    assert_eq!(b, json!({"error": "Too many requests"}));
    // Der Not-Halt hat ein eigenes Kontingent; ohne Token bleibt er verboten.
    let stopp = |auth: &'static str| {
        let mut call = get("/api/control/stop", WAN);
        call.method = Method::POST;
        call.headers.push(("authorization", auth));
        call
    };
    let (s, ..) = send(&a, stopp("Bearer t0ken-abcdef")).await;
    assert!(s != StatusCode::TOO_MANY_REQUESTS && s != StatusCode::UNAUTHORIZED, "{s}");
    assert_eq!(send(&a, stopp("Bearer falsch")).await.0, StatusCode::UNAUTHORIZED);
    // Das Heimnetz hat ein eigenes Kontingent (600/min).
    assert_eq!(send(&a, get("/api/status", LAN)).await.0, StatusCode::OK);
}

/// EnergyLink tauscht den Container, einen Installer gibt es dort nicht; alle anderen Container behalten den Node-Text.
#[test]
fn update_hinweis_je_auslieferung() {
    use dvhub_api::auth::{CONTAINER_REFUSED_ERROR, container_refused_error};
    let el = container_refused_error(Some("image"));
    assert!(el.contains("Container wird getauscht") && !el.contains("install"), "{el}");
    assert_eq!(container_refused_error(None), CONTAINER_REFUSED_ERROR);
    assert_eq!(container_refused_error(Some("")), CONTAINER_REFUSED_ERROR);
}

/// Node `handleInstallerRequest` (routes-api.js:3120 @84694cce): Anmeldung/Registrierung prüfen selbst (Portal),
/// die Kundenrouten (`list`, `confirm`, `revoke`, `settings`, `client/*`) laufen durch `checkAuth` – fremde Adresse
/// ohne Token → 401, Heimnetz und Bearer kommen durch. Ohne diese Prüfung gäbe `GET settings` jedem einen `uiToken`.
#[tokio::test]
async fn installer_kundenrouten_brauchen_checkauth() {
    let c = ctx(json!({ "apiToken": "s3cret-token-xyz" }));
    let a = app(&c, false);
    let call = |m: Method, uri: &'static str, peer: &'static str, tok: bool| {
        let mut x = get(uri, peer);
        x.method = m;
        if tok {
            x.headers.push(("authorization", "Bearer s3cret-token-xyz"));
        }
        x
    };
    for (m, u) in [(Method::GET, "/api/installer/settings"), (Method::POST, "/api/installer/confirm")] {
        let (s, _, b) = send(&a, call(m.clone(), u, WAN, false)).await;
        assert_eq!((s, b), (StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"})), "{u} fremd ohne Token");
        assert_eq!(send(&a, call(m.clone(), u, WAN, true)).await.0, StatusCode::OK, "{u} fremd mit Token");
        assert_eq!(send(&a, call(m.clone(), u, LAN, false)).await.0, StatusCode::OK, "{u} Heimnetz");
    }
    // Falsche Methode auf einer Kundenroute und unbekannter Unterpfad der Kundenklasse: Node prüft erst checkAuth.
    // (Kein Eintrag in der Tabelle: `/api/installer/list` fällt auf die Präfix-Route, die Portal-Sitzung prüft.)
    // Eigene Routen (Registrierung, Anmeldung, Info) bleiben von außen erreichbar.
    assert_eq!(send(&a, call(Method::POST, "/api/installer/register", WAN, false)).await.0, StatusCode::OK);
    assert_eq!(send(&a, call(Method::POST, "/api/installer/login", WAN, false)).await.0, StatusCode::OK);
    // Alle Methoden der Kundenpfade sind geschützt (Node: Pfad entscheidet, nicht die Methode).
    for u in [
        "/api/installer/list",
        "/api/installer/revoke",
        "/api/installer/client/pair",
        "/api/installer/client/status",
        "/api/installer/client/disconnect",
    ] {
        for m in [Method::GET, Method::POST] {
            assert_eq!(send(&a, call(m, u, WAN, false)).await.0, StatusCode::UNAUTHORIZED, "{u}");
        }
    }
}

/// Node räumt ruhende Absender komplett ab: ein dauernd aktiver Absender vorne in der Reihe darf einen später
/// ruhenden nicht vor dem Abräumen schützen (sonst falsches 429 nach langer Ruhe).
#[test]
fn mengenbremse_raeumt_ruhende_hinter_aktiven_ab() {
    use dvhub_api::auth::RateLimiter;
    use std::time::{Duration, Instant};
    let r = RateLimiter::default();
    let t0 = Instant::now();
    assert!(r.check("v4:192.168.0.2", true, t0));
    for _ in 0..121 {
        r.check("v4:8.8.8.8", false, t0);
    }
    for i in 1..=60 {
        r.check("v4:192.168.0.2", true, t0 + Duration::from_secs(60 * i));
    }
    assert!(r.check("v4:8.8.8.8", false, t0 + Duration::from_secs(3600)));
}

/// T9-4: Ist `config.json` beschädigt, kennt DVhub weder `lanTrust` noch das Token. Aus dem Heimnetz bleibt dann nur
/// Ansehen, der Not-Halt und der Weg zum Reparieren; die Box selbst darf alles.
#[tokio::test]
async fn beschaedigte_config_oeffnet_das_heimnetz_nicht() {
    let t = |m: Method, p: &'static str| RouteDef::new("P15", m, PathMatch::Exact(p), AuthClass::LanOrToken, ok("da"));
    let table = || {
        RouteTable::new(vec![
            t(Method::GET, "/api/status").lan_group("status"),
            t(Method::GET, "/api/log"),
            t(Method::POST, "/api/control/write"),
            t(Method::POST, "/api/control/stop"),
            t(Method::POST, "/api/control/resume"),
            t(Method::POST, "/api/config"),
            t(Method::POST, "/api/config/import"),
            RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/setup/state"), AuthClass::Bootstrap, ok("da")),
            RouteDef::new("P15", Method::POST, PathMatch::Exact("/api/admin/token/rotate"), AuthClass::TokenOnly, ok("da")),
            RouteDef::new("P11", Method::POST, PathMatch::Exact("/api/db/restore"), AuthClass::TokenOnly, ok("da")),
        ])
        .expect("tabelle")
    };
    for broken in [true, false] {
        let mut lc = dvhub_core::empty_config("/x/config.json");
        lc.effective_config = json!({ "apiToken": "", "security": { "lanTrust": "open", "lanSafeGroups": ["status"] } });
        lc.broken = broken;
        let c = Ctx::for_tests(lc, Arc::new(FakeClock::new(0)), Paths::for_tests("/x"));
        let fallback = axum::Router::new().fallback(|| async { dh::text(StatusCode::NOT_FOUND, "not found") });
        let r = table().into_router(Arc::new(ApiAuthorizer::with_env("mybox", vec![], false)), c.clone(), fallback);
        let a = dvhub_api::server::wrap(r, c.clone(), None);
        for (method, uri, frei) in [
            (Method::GET, "/api/status", true),
            (Method::GET, "/api/setup/state", true),
            (Method::POST, "/api/control/stop", true),
            (Method::POST, "/api/config", true),
            (Method::POST, "/api/config/import", true),
            (Method::GET, "/api/log", false),
            (Method::POST, "/api/control/write", false),
            (Method::POST, "/api/control/resume", false),
        ] {
            let call = |peer| Call { method: method.clone(), ..get(uri, peer) };
            let (s, _, b) = send(&a, call(LAN)).await;
            if frei || !broken {
                assert_eq!(s, StatusCode::OK, "broken={broken} {method} {uri}: {b}");
            } else {
                assert_eq!((s, &b["error"]), (StatusCode::SERVICE_UNAVAILABLE, &json!("config_broken")), "{method} {uri}: {b}");
                assert!(b["detail"].as_str().is_some_and(|d| d.contains("config.json")), "{b}");
            }
            assert_eq!(send(&a, call(LO)).await.0, StatusCode::OK, "Box selbst: {uri}");
            if uri != "/api/setup/state" {
                assert_ne!(send(&a, call(WAN)).await.0, StatusCode::OK, "von außen: {uri}");
            }
        }
        // Mit Tokenpflicht: Das Token steht in der beschädigten Datei, die Box sieht aus wie eine ohne. Das „erste“ Token gibt es
        // dann nicht aus dem Heimnetz, und die Antwort nennt den wahren Grund statt „noch kein Token“.
        for uri in ["/api/admin/token/rotate", "/api/db/restore"] {
            let (s, _, b) = send(&a, Call { method: Method::POST, ..get(uri, LAN) }).await;
            match (broken, uri) {
                (true, _) => assert_eq!((s, &b["error"]), (StatusCode::SERVICE_UNAVAILABLE, &json!("config_broken")), "{uri}: {b}"),
                (false, "/api/admin/token/rotate") => assert_eq!(s, StatusCode::OK, "{uri}: {b}"),
                (false, _) => {
                    assert_eq!((s, &b["error"]), (StatusCode::SERVICE_UNAVAILABLE, &json!("api_token_not_configured")), "{uri}: {b}")
                }
            }
        }
    }
}

/// Meldet ein Zwischenserver einen Aufrufer aus dem Internet, gilt die Anfrage nicht als Heimnetz, auch ohne eingetragene
/// Zwischenserver. Aufrufer aus dem Heimnetz bleiben ohne Token.
#[tokio::test]
async fn zwischenserver_macht_das_internet_nicht_zum_heimnetz() {
    for cfg in [json!({}), json!({"trustProxy": true}), json!({"trustProxy": true, "trustedProxyIps": ["192.168.1.99"]})] {
        let mut cfg = cfg;
        cfg["apiToken"] = json!("s3cret-token-xyz");
        let c = ctx(cfg.clone());
        let a = app(&c, false);
        for peer in [LAN, LO] {
            for (kopf, wert, frei) in [
                ("x-forwarded-for", "8.8.8.8", false),
                ("x-forwarded-for", "192.168.1.7, 8.8.8.8", false),
                ("x-forwarded-for", "2001:4860:4860::8888", false),
                ("x-real-ip", "8.8.8.8", false),
                ("x-forwarded-for", "192.168.1.7", true),
                ("x-forwarded-for", "unknown", true),
            ] {
                let mut call = get("/api/status", peer);
                call.headers.push((kopf, wert));
                let want = if frei { StatusCode::OK } else { StatusCode::UNAUTHORIZED };
                assert_eq!(send(&a, call).await.0, want, "{cfg} {peer} {kopf}: {wert}");
                let mut call = get("/api/status", peer);
                call.headers.extend([(kopf, wert), ("authorization", "Bearer s3cret-token-xyz")]);
                assert_eq!(send(&a, call).await.0, StatusCode::OK, "mit Token");
            }
        }
    }
}

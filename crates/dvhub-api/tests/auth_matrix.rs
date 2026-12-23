//! Auth-Matrix über **alle** Routen aus `schema/routes.json` (265, Stand Node 84694cce): Jede Route bekommt einen
//! Platzhalter-Handler mit ihrer Auth-Klasse; die Kette (`ApiAuthorizer` + Tabelle + Hülle) muss je Szenario das
//! Ergebnis liefern, das die Auth-Klasse laut Node verlangt. Abweichungen werden gesammelt und alle gemeldet.

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_api::auth::ApiAuthorizer;
use dvhub_core::http::{self as dh, AuthClass, PathMatch, Request, RouteDef, RouteTable, handler};
use dvhub_core::{Ctx, FakeClock, Paths};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tower::ServiceExt;

const TOKEN: &str = "s3cret-token-xyz-1234";

struct R {
    method: Method,
    path: String,
    probe: String,
    auth: String,
    group: Option<String>,
}

fn routes() -> Vec<R> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/routes.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(p).expect("routes.json")).expect("json");
    v["routes"]
        .as_array()
        .expect("routes")
        .iter()
        .map(|r| {
            let path = r["path"].as_str().expect("path").to_string();
            let probe = if r["match"] == "prefix" { format!("{path}probe") } else { path.replace(":id", "x1") };
            R {
                method: r["method"].as_str().expect("m").parse().expect("method"),
                path,
                probe,
                auth: r["auth"].as_str().expect("auth").into(),
                group: r["lanGroup"].as_str().map(str::to_string),
            }
        })
        .collect()
}

fn class(s: &str) -> AuthClass {
    match s {
        "Public" => AuthClass::Public,
        "LanOrToken" => AuthClass::LanOrToken,
        "TokenOnly" => AuthClass::TokenOnly,
        "Ticket" => AuthClass::Ticket,
        "Loopback" => AuthClass::Loopback,
        "ServiceAction" => AuthClass::ServiceAction,
        "UiToken" => AuthClass::UiToken,
        "Installer" => AuthClass::Installer,
        "PushKey" => AuthClass::PushKey,
        "Bootstrap" => AuthClass::Bootstrap,
        o => panic!("unbekannte Klasse {o}"),
    }
}

fn app(cfg: Value, container: bool) -> axum::Router {
    let mut c = dvhub_core::empty_config("/x/config.json");
    c.effective_config = cfg;
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(0)), Paths::for_tests("/x"));
    let defs: Vec<RouteDef> = routes()
        .into_iter()
        .map(|r| {
            let pm = if r.probe.ends_with("probe") {
                PathMatch::Prefix(Box::leak(r.path.clone().into_boxed_str()))
            } else if r.path.contains(':') {
                PathMatch::Pattern(Box::leak(r.path.clone().into_boxed_str()))
            } else {
                PathMatch::Exact(Box::leak(r.path.clone().into_boxed_str()))
            };
            let mut d = RouteDef::new(
                "P15",
                r.method.clone(),
                pm,
                class(&r.auth),
                handler(|_r: Request, _c: Ctx| async { dh::json(StatusCode::IM_A_TEAPOT, &json!({ "handler": true })) }),
            );
            if let Some(g) = &r.group {
                d = d.lan_group(Box::leak(g.clone().into_boxed_str()));
            }
            d
        })
        .collect();
    let t = RouteTable::new(defs).expect("tabelle");
    let fallback = axum::Router::new().fallback(|| async { dh::text(StatusCode::NOT_FOUND, "nf") });
    let r = t.into_router(Arc::new(ApiAuthorizer::with_env("mybox", vec![], container)), ctx.clone(), fallback);
    dvhub_api::server::wrap(r, ctx, None)
}

async fn status(app: &axum::Router, r: &R, peer: &str, host: &str, bearer: bool) -> StatusCode {
    let mut b = http::Request::builder().method(r.method.clone()).uri(&r.probe).header("host", host);
    if bearer {
        b = b.header("authorization", format!("Bearer {TOKEN}"));
    }
    if r.method != Method::GET {
        b = b.header("content-type", "application/json");
    }
    let mut req = b.body(Body::from(if r.method == Method::GET { "" } else { "{}" })).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>(peer.parse().expect("peer")));
    app.clone().oneshot(req).await.expect("antwort").status()
}

const TEAPOT: StatusCode = StatusCode::IM_A_TEAPOT;

/// Pfade, die Node **nicht** über das globale Tor schickt (kein `/api/`), obwohl `routes.json` sie als `LanOrToken`
/// führt: `/integrations` (frei wie jede Seite), `/family*` (Pro-Sperre im Handler). Streitfall an `dvhub`.
const OHNE_GLOBALES_TOR: [&str; 3] = ["/integrations", "/family", "/family.html"];

/// Erwartung je Klasse und Szenario (Node-Auth-Kette, `routes-api.js` @84694cce; Config ohne Einrichtung →
/// Einrichtungsfenster offen).
fn expect(r: &R, scen: &str) -> Vec<StatusCode> {
    use StatusCode as S;
    let a = r.auth.as_str();
    // `/api/installer*`: Registrierung/Anmeldung/Info prüft `handleInstallerRequest` selbst (Portal-Sitzung); die
    // Kundenrouten (Klasse `LanOrToken`) gehen dort durch `checkAuth` (routes-api.js:3159) und folgen der Matrix.
    if (r.path.starts_with("/api/installer") && a != "LanOrToken") || OHNE_GLOBALES_TOR.contains(&r.path.as_str()) {
        return vec![TEAPOT];
    }
    match (scen, a) {
        (_, "PushKey" | "Installer" | "Public" | "Ticket") => vec![TEAPOT],
        ("wan" | "wan_bearer", "Bootstrap") => vec![S::FORBIDDEN],
        (_, "Bootstrap") => vec![TEAPOT],
        ("wan", _) => vec![S::UNAUTHORIZED],
        ("loopback", _) => vec![if a == "TokenOnly" { S::UNAUTHORIZED } else { TEAPOT }],
        // Erst `checkAuth` (restricted ohne Token → 401), dann der Loopback-Check.
        ("lan_restricted", "Loopback") => vec![S::UNAUTHORIZED],
        (_, "Loopback") => vec![S::FORBIDDEN],
        ("wan_bearer", _) => vec![TEAPOT],
        ("lan_open", "TokenOnly") => vec![S::UNAUTHORIZED],
        ("lan_open", _) => vec![TEAPOT],
        ("lan_restricted", _) if r.method == Method::GET && r.group.is_some() && a == "LanOrToken" => vec![TEAPOT],
        ("lan_restricted", _) => vec![S::UNAUTHORIZED],
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn alle_routen_wie_ihre_auth_klasse() {
    let all = routes();
    assert_eq!(all.len(), 279, "routes.json geändert – Matrix prüfen");
    let mut gs: Vec<String> = all.iter().filter_map(|r| r.group.clone()).collect();
    gs.sort();
    gs.dedup();
    let groups = json!(gs);
    let open = app(json!({ "apiToken": TOKEN }), false);
    let restricted = app(json!({ "apiToken": TOKEN, "security": { "lanTrust": "restricted", "lanSafeGroups": groups } }), false);
    let mut bad = Vec::new();
    for (i, r) in all.iter().enumerate() {
        // Eigene Adresse je Route: die Mengenbremse zählt je IP.
        let (w1, w2) = (format!("8.8.{}.{}:5000", i / 200, i % 200 + 1), format!("9.9.{}.{}:5000", i / 200, i % 200 + 1));
        for (scen, app, peer, host, bearer) in [
            ("wan", &open, w1.as_str(), "dvhub.example.org", false),
            ("wan_bearer", &open, w2.as_str(), "dvhub.example.org", true),
            ("loopback", &open, "127.0.0.1:5000", "127.0.0.1:8080", false),
            ("lan_open", &open, "192.168.1.5:5000", "192.168.1.10:8080", false),
            ("lan_restricted", &restricted, "192.168.1.5:5000", "192.168.1.10:8080", false),
        ] {
            let got = status(app, r, peer, host, bearer).await;
            let want = expect(r, scen);
            if !want.contains(&got) {
                bad.push(format!(
                    "{scen:15} {} {} [{}{}] → {} (erwartet {:?})",
                    r.method,
                    r.path,
                    r.auth,
                    r.group.as_deref().map(|g| format!("/{g}")).unwrap_or_default(),
                    got.as_u16(),
                    want.iter().map(StatusCode::as_u16).collect::<Vec<_>>()
                ));
            }
        }
    }
    // Container: Dienst-Aktionen (CONTAINER_REFUSED_ENDPOINTS) → 409 container_runtime.
    let cont = app(json!({ "apiToken": TOKEN }), true);
    for r in all.iter().filter(|r| r.auth == "ServiceAction") {
        let got = status(&cont, r, "127.0.0.1:5000", "127.0.0.1:8080", false).await;
        if got != StatusCode::CONFLICT {
            bad.push(format!("container       {} {} → {} (erwartet 409)", r.method, r.path, got.as_u16()));
        }
    }
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

//! Zugriffsschutz (Gesamtreview 21.12.2026, SI-1/SI-2): Was Geheimnisse herausgibt, Daten ersetzt oder Zugangsdaten
//! einspielt, braucht immer das API-Token – unabhängig von `security.lanTrust` und auch auf der Box selbst.
//! Alle Geheimnisse sind erfundene Attrappen.

use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::{self as dh, AuthClass, PathMatch, Request, RouteDef, RouteTable, handler};
use dvhub_core::{Ctx, FakeClock, Paths};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;

/// Attrappen: selbst gewähltes Kennwort der Sicherung, Kennwort des Brokers.
const PW: &str = "selbstgewaehlt";
const MQ: &str = "ATTRAPPE-mqtt";
const TOKEN: &str = "Xy7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Wq";
const NEU: &str = "Ab7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Zz";
const LAN: &str = "192.168.1.5:4000";
const BOX: &str = "127.0.0.1:4000";

/// Immer mit Token (Methode, Pfad).
const NUR_MIT_TOKEN: &[(&str, &str)] = &[
    ("POST", "/api/config/export"),
    ("POST", "/api/db/restore"),
    ("POST", "/api/admin/token/rotate"),
    ("POST", "/api/admin/token/revoke"),
    ("POST", "/api/vpn/config/upload"),
    ("GET", "/api/db/backup"),
    ("POST", "/api/db/backup/ticket"),
];

fn sec(mode: &str) -> Value {
    json!({ "apiToken": TOKEN, "setupCompleted": true, "mqtt": { "password": MQ },
        "security": { "lanTrust": mode, "lanSafeGroups": ["status", "dashboard", "history", "forecast", "integrations"] } })
}

fn setup(name: &str, cfg: Value) -> (PathBuf, Ctx, axum::Router) {
    let dir = std::env::temp_dir().join(format!("dvhub-zugriff-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("hersteller")).expect("ordner");
    let profil = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
    std::fs::copy(profil, dir.join("hersteller/victron.json")).expect("profil");
    std::fs::write(dir.join("config.json"), cfg.to_string()).expect("config");
    let loaded = dvhub_config::load_config_file(dir.join("config.json")).expect("laden");
    let ctx = Ctx::for_tests(loaded, Arc::new(FakeClock::new(0)), Paths::for_tests(&dir));
    let t = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
    let r = t.into_router(dvhub_api::authorizer(), ctx.clone(), axum::Router::new());
    (dir, ctx.clone(), dvhub_api::server::wrap(r, ctx, None))
}

fn klasse(s: &str) -> AuthClass {
    use AuthClass::*;
    let alle = [Public, LanOrToken, TokenOnly, Ticket, Loopback, ServiceAction, UiToken, Installer, PushKey, Bootstrap];
    alle.into_iter().find(|c| format!("{c:?}") == s).expect("Auth-Klasse")
}

/// Alle Routen des Schemas mit Attrappen-Handler (418 = Handler erreicht) hinter der echten Anmeldekette.
fn schema_app(cfg: Value) -> axum::Router {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/routes.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(p).expect("schema")).expect("json");
    let leak = |s: &Value| -> &'static str { Box::leak(s.as_str().expect("text").to_string().into_boxed_str()) };
    let defs = v["routes"]
        .as_array()
        .expect("routes")
        .iter()
        .filter(|r| r["match"] == "exact")
        .map(|r| {
            let class = klasse(leak(&r["auth"]));
            let h = handler(|_r: Request, _c: Ctx| async { dh::json(StatusCode::IM_A_TEAPOT, &json!({})) });
            RouteDef::new("T", leak(&r["method"]).parse().expect("methode"), PathMatch::Exact(leak(&r["path"])), class, h)
        })
        .collect();
    let mut c = dvhub_core::empty_config("/x/config.json");
    c.effective_config = cfg;
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(0)), Paths::for_tests("/x"));
    let r = RouteTable::new(defs).expect("tabelle").into_router(dvhub_api::authorizer(), ctx.clone(), axum::Router::new());
    dvhub_api::server::wrap(r, ctx, None)
}

async fn call(app: &axum::Router, m: &str, uri: &str, peer: &str, h: &[(&str, &str)], body: Value) -> (StatusCode, Value) {
    let host = if peer == BOX { "127.0.0.1:8080" } else { "192.168.1.10:8080" };
    let mut b = http::Request::builder().method(m.parse::<Method>().expect("m")).uri(uri).header("host", host);
    for (k, v) in h {
        b = b.header(*k, *v);
    }
    let mut q = b.body(Body::from(body.to_string())).expect("req");
    q.extensions_mut().insert(ConnectInfo::<SocketAddr>(peer.parse().expect("peer")));
    let r = app.clone().oneshot(q).await.expect("antwort");
    let s = r.status();
    let b = r.into_body().collect().await.expect("koerper").to_bytes();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn bearer() -> String {
    format!("Bearer {TOKEN}")
}

#[tokio::test]
async fn heikle_routen_immer_mit_token() {
    for mode in ["open", "restricted", "strict"] {
        let app = schema_app(sec(mode));
        for (m, p) in NUR_MIT_TOKEN {
            for peer in [LAN, BOX] {
                let (s, b) = call(&app, m, p, peer, &[], json!({})).await;
                assert_eq!((s, &b["error"]), (StatusCode::UNAUTHORIZED, &json!("token_required")), "{mode} {peer} {m} {p}: {b}");
                assert!(b["detail"].as_str().is_some_and(|d| d.contains("API-Token")), "verständliche Aufforderung: {b}");
                let auth = bearer();
                let (s, _) = call(&app, m, p, peer, &[("authorization", auth.as_str())], json!({})).await;
                assert_eq!(s, StatusCode::IM_A_TEAPOT, "{mode} {peer} {m} {p} mit Token");
                let (s, b) = call(&app, m, p, peer, &[("authorization", "Bearer falsch")], json!({})).await;
                assert_eq!((s, &b["reason"]), (StatusCode::UNAUTHORIZED, &json!("bearer_invalid")), "{m} {p} mit falschem Token");
                // Das Token gehört nicht in die Adresse.
                let (s, _) = call(&app, m, &format!("{p}?token={}", TOKEN.replace('#', "%23")), peer, &[], json!({})).await;
                assert_eq!(s, StatusCode::BAD_REQUEST, "{m} {p}?token=");
            }
        }
    }
}

/// SI-7: Der Datenbank-Download gehört bei `restricted` nicht zu den frei lesbaren Verlaufsdaten. Ein Klick auf einen alten
/// Link zeigt im Browser einen lesbaren Satz statt JSON; der Stand der Sicherung bleibt frei lesbar.
#[tokio::test]
async fn datenbank_download_nur_mit_token() {
    let app = schema_app(sec("restricted"));
    assert_eq!(call(&app, "GET", "/api/db/backup/status", LAN, &[], json!({})).await.0, StatusCode::IM_A_TEAPOT);
    let mut q = http::Request::builder()
        .uri("/api/db/backup")
        .header("host", "192.168.1.10:8080")
        .header("accept", "text/html,application/xhtml+xml,*/*;q=0.8")
        .body(Body::empty())
        .expect("req");
    q.extensions_mut().insert(ConnectInfo::<SocketAddr>(LAN.parse().expect("peer")));
    let r = app.oneshot(q).await.expect("antwort");
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    assert!(r.headers()["content-type"].to_str().expect("typ").starts_with("text/plain"));
    let b = r.into_body().collect().await.expect("koerper").to_bytes();
    assert!(String::from_utf8_lossy(&b).contains("API-Token"), "{b:?}");
}

/// Die übrige Bedienung im Heimnetz bleibt bei `open` ohne Token, ebenso der geschwärzte Export (auch als Link mit `?token=`).
#[tokio::test]
async fn uebrige_bedienung_unveraendert() {
    let app = schema_app(sec("open"));
    for (m, p) in [("POST", "/api/config"), ("POST", "/api/config/import"), ("POST", "/api/control/write"), ("GET", "/api/config/export")] {
        assert_eq!(call(&app, m, p, LAN, &[], json!({})).await.0, StatusCode::IM_A_TEAPOT, "{m} {p}");
    }
    let app = schema_app(sec("strict"));
    let u = format!("/api/config/export?token={}", TOKEN.replace('#', "%23"));
    assert_eq!(call(&app, "GET", &u, LAN, &[], json!({})).await.0, StatusCode::IM_A_TEAPOT);
}

#[tokio::test]
async fn export_mit_geheimnissen_nur_mit_token() {
    let (_d, _c, app) = setup("export", sec("open"));
    let body = json!({ "password": PW });
    let (s, b) = call(&app, "POST", "/api/config/export", LAN, &[], body.clone()).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{b}");
    assert!(b.get("_encryptedSecrets").is_none());
    let auth = bearer();
    let (s, b) = call(&app, "POST", "/api/config/export", LAN, &[("authorization", auth.as_str())], body).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b["_encryptedSecrets"].is_object());
}

/// Wer das Token ersetzen oder löschen will, muss das alte kennen – sonst wäre die Tokenpflicht mit einem Speichern umgangen.
#[tokio::test]
async fn token_ueber_die_konfiguration_nur_mit_token() {
    let (_d, ctx, app) = setup("token-config", sec("open"));
    for (pfad, wert) in [("/api/config", NEU), ("/api/config", ""), ("/api/config/import", NEU), ("/api/config/import", "")] {
        let (s, b) = call(&app, "POST", pfad, LAN, &[], json!({ "config": { "apiToken": wert } })).await;
        assert_eq!((s, &b["error"]), (StatusCode::UNAUTHORIZED, &json!("token_required")), "{pfad} {wert:?}: {b}");
        assert_eq!(ctx.config.current().raw_config["apiToken"], TOKEN);
    }
    // Kein Text statt des Tokens: gilt nach dem Speichern als leer.
    let (s, _) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": { "apiToken": null } })).await;
    assert_ne!(ctx.config.current().effective_config["apiToken"], "", "Status {s}");
    // Unverändert (geschwärzt, weggelassen oder gleich) bleibt Speichern ohne Token möglich.
    for c in [json!({ "apiToken": "***" }), json!({}), json!({ "apiToken": TOKEN })] {
        let (s, b) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": c })).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert_eq!(ctx.config.current().raw_config["apiToken"], TOKEN);
    }
    let auth = bearer();
    let (s, b) =
        call(&app, "POST", "/api/config", LAN, &[("authorization", auth.as_str())], json!({ "config": { "apiToken": NEU } })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ctx.config.current().raw_config["apiToken"], NEU);
}

/// Eine Box ohne Token sperrt nicht aus: das erste Token entsteht im Heimnetz, danach gilt die Tokenpflicht.
#[tokio::test]
async fn box_ohne_token_bekommt_ihr_erstes_token_im_heimnetz() {
    let mut cfg = sec("open");
    cfg["apiToken"] = json!("");
    let (_d, ctx, app) = setup("ohne", cfg);
    let (s, b) = call(&app, "POST", "/api/config/export", LAN, &[], json!({ "password": PW })).await;
    assert_eq!((s, &b["error"]), (StatusCode::SERVICE_UNAVAILABLE, &json!("api_token_not_configured")), "{b}");
    assert!(b["detail"].as_str().is_some_and(|d| d.contains("erzeugen")), "nennt den Weg: {b}");
    // Nicht von außen.
    let (s, _) = call(&app, "POST", "/api/admin/token/rotate", "8.8.8.8:4000", &[], json!({})).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    let (s, b) = call(&app, "POST", "/api/admin/token/rotate", LAN, &[], json!({})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let neu = b["token"].as_str().expect("token").to_string();
    assert_eq!(ctx.config.current().raw_config["apiToken"], neu.as_str());
    let (s, _) = call(&app, "POST", "/api/admin/token/rotate", LAN, &[], json!({})).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "zweites Mal nur mit Token");
    let auth = format!("Bearer {neu}");
    let (s, _) = call(&app, "POST", "/api/config/export", LAN, &[("authorization", auth.as_str())], json!({ "password": PW })).await;
    assert_eq!(s, StatusCode::OK);
}

/// Frische Box (Paket hat das Token schon erzeugt): Wer die Ersteinrichtung abschließt, bekommt es einmal in den Browser.
#[tokio::test]
async fn ersteinrichtung_uebergibt_das_token_einmal() {
    let mut cfg = sec("open");
    cfg["setupCompleted"] = json!(false);
    let (_d, ctx, app) = setup("ersteinrichtung", cfg);
    let ziel = json!({ "victronHost": "192.168.1.20" });
    let (s, b) = call(&app, "POST", "/api/setup/complete", LAN, &[], ziel.clone()).await;
    assert_eq!((s, &b["apiToken"]), (StatusCode::OK, &json!(TOKEN)), "{b}");
    assert_eq!(call(&app, "POST", "/api/setup/complete", LAN, &[], ziel.clone()).await.0, StatusCode::FORBIDDEN);
    // Das Fenster lässt sich nicht ohne Token wieder öffnen, um das Token abzuholen.
    for pfad in ["/api/config", "/api/config/import"] {
        let (s, b) = call(&app, "POST", pfad, LAN, &[], json!({ "config": { "setupCompleted": false } })).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert!(!ctx.config.current().needs_setup, "{pfad} öffnet die Einrichtung nicht wieder");
    }
}

/// Eine eingerichtete Box, deren Herstellerprofil fehlt, öffnet das Einrichtungsfenster ebenfalls – dann ohne Token-Übergabe.
#[tokio::test]
async fn verlorenes_profil_gibt_kein_token_heraus() {
    let mut cfg = sec("open");
    cfg["manufacturer"] = json!("gibtesnicht");
    let (_d, ctx, app) = setup("profil", cfg);
    assert!(ctx.config.current().needs_setup, "Voraussetzung des Tests");
    let (_, b) = call(&app, "POST", "/api/setup/complete", LAN, &[], json!({ "victronHost": "192.168.1.20" })).await;
    assert!(!b.to_string().contains(TOKEN), "{b}");
}

/// SI-3: Wer über eine VPN-Schnittstelle kommt, ist nicht im Heimnetz – auch mit privater Adresse und auch wenn `lanCidrs`
/// sie nennt. Mit Token geht alles.
#[tokio::test]
async fn vpn_gegenstelle_ist_nicht_heimnetz() {
    const VPN: &str = "10.77.0.2:4000";
    let mut mit_netz = sec("open");
    mit_netz["security"]["lanCidrs"] = json!(["10.0.0.0/8", "192.168.1.0/24"]);
    let mut proxy = sec("open");
    proxy["trustProxy"] = json!(true);
    proxy["trustedProxyIps"] = json!(["192.168.1.5"]);
    for (name, cfg, peer, kopf) in [
        ("offen", sec("open"), VPN, None),
        ("restricted", sec("restricted"), VPN, None),
        ("lanCidrs", mit_netz, VPN, None),
        ("hinter Proxy", proxy, LAN, Some(("x-forwarded-for", "10.77.0.2"))),
    ] {
        let auth = dvhub_api::auth::ApiAuthorizer::new().with_vpn_check(|ip, _| ip.starts_with("10.77."));
        let mut c = dvhub_core::empty_config("/x/config.json");
        c.effective_config = cfg;
        c.needs_setup = true;
        let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(0)), Paths::for_tests("/x"));
        let h = || handler(|_r: Request, _c: Ctx| async { dh::json(StatusCode::IM_A_TEAPOT, &json!({})) });
        let defs = vec![
            RouteDef::new("T", Method::GET, PathMatch::Exact("/api/status"), AuthClass::LanOrToken, h()),
            RouteDef::new("T", Method::POST, PathMatch::Exact("/api/config"), AuthClass::LanOrToken, h()),
            RouteDef::new("T", Method::POST, PathMatch::Exact("/api/setup/complete"), AuthClass::Bootstrap, h()),
        ];
        let app = RouteTable::new(defs).expect("tabelle").into_router(Arc::new(auth), ctx, axum::Router::new());
        let mut kopf: Vec<(&str, &str)> = kopf.into_iter().collect();
        for (m, p) in [("GET", "/api/status"), ("POST", "/api/config")] {
            assert_eq!(call(&app, m, p, peer, &kopf, json!({})).await.0, StatusCode::UNAUTHORIZED, "{name}: {m} {p} ohne Token");
        }
        assert_eq!(call(&app, "POST", "/api/setup/complete", peer, &kopf, json!({})).await.0, StatusCode::FORBIDDEN, "{name}");
        let b = bearer();
        kopf.push(("authorization", &b));
        for (m, p) in [("GET", "/api/status"), ("POST", "/api/config")] {
            assert_eq!(call(&app, m, p, peer, &kopf, json!({})).await.0, StatusCode::IM_A_TEAPOT, "{name}: {m} {p} mit Token");
        }
    }
}

/// Das Ziel der automatischen Sicherung (Art, Ordner, Adresse, Freigabe, Pfad, Anmeldung) ändert nur, wer das Token kennt:
/// Die Sicherung enthält die ganze Datenbank. Zeitplan und unverändertes Ziel gehen weiter ohne Token.
#[tokio::test]
async fn sicherungsziel_nur_mit_token() {
    let mut cfg = sec("open");
    cfg["dbBackup"] = json!({ "enabled": true, "targetType": "smb", "destinationDir": "/mnt/usb", "time": "03:30",
        "smb": { "host": "nas.fritz.box", "share": "sicherung", "path": "dvhub", "username": "u1", "password": MQ } });
    let (_d, ctx, app) = setup("ziel", cfg);
    let ziel = || ctx.config.current().raw_config["dbBackup"].clone();
    let vorher = ziel();
    let (_, geladen) = call(&app, "GET", "/api/config", LAN, &[], json!({})).await;
    let geladen = geladen["config"].clone();
    let auth = bearer();
    let mit = [("authorization", auth.as_str())];
    for (zeiger, wert) in [
        ("/dbBackup/targetType", "local"),
        ("/dbBackup/destinationDir", "/mnt/fremd"),
        ("/dbBackup/smb/host", "192.168.1.66"),
        ("/dbBackup/smb/share", "andere"),
        ("/dbBackup/smb/path", "woanders"),
        ("/dbBackup/smb/username", "u2"),
        ("/dbBackup/smb/password", PW),
    ] {
        let mut neu = geladen.clone();
        *neu.pointer_mut(zeiger).expect(zeiger) = json!(wert);
        for pfad in ["/api/config", "/api/config/import"] {
            let (s, b) = call(&app, "POST", pfad, LAN, &[], json!({ "config": neu })).await;
            assert_eq!((s, &b["error"]), (StatusCode::UNAUTHORIZED, &json!("token_required")), "{pfad} {zeiger}: {b}");
            assert!(b["detail"].as_str().is_some_and(|d| d.contains("Sicherung")), "sagt, worum es geht: {b}");
            assert_eq!(ziel(), vorher, "{pfad} {zeiger}: nichts geändert");
        }
        // Der Weg der Oberfläche: geladener Stand als Grundlage.
        let (s, _) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": neu, "base": geladen })).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{zeiger} mit Grundlage");
    }
    // Unverändertes Ziel, anderer Zeitplan: ohne Token.
    let mut neu = geladen.clone();
    neu["dbBackup"]["time"] = json!("04:15");
    let (s, b) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": neu, "base": geladen })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((ziel()["time"].clone(), ziel()["smb"]["password"].clone()), (json!("04:15"), json!(MQ)));
    // Mit Token geht die Änderung.
    neu["dbBackup"]["smb"]["path"] = json!("neu");
    let (s, b) = call(&app, "POST", "/api/config", LAN, &mit, json!({ "config": neu })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ziel()["smb"]["path"], "neu");
}

/// Eine Box ohne Token richtet ihre Sicherung ein wie bisher; Vorgabewerte im Formular zählen nicht als Änderung.
#[tokio::test]
async fn sicherungsziel_ohne_token_und_vorgaben() {
    let neu = json!({ "dbBackup": { "enabled": true, "targetType": "smb", "smb": { "host": "nas", "share": "s" } } });
    let mut cfg = sec("open");
    cfg["apiToken"] = json!("");
    let (_d, _c, app) = setup("ziel-ohne", cfg);
    let (s, b) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": neu })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (_d, _c, app) = setup("ziel-vorgabe", sec("open"));
    let (s, _) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": neu })).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (_, g) = call(&app, "GET", "/api/config", LAN, &[], json!({})).await;
    let mut voll = g["config"].clone();
    voll["dbBackup"] = g["effectiveConfig"]["dbBackup"].clone();
    let (s, b) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": voll })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

/// Uptime-Kuma-Adresse und ntfy-Thema sind selbst der Zugang: In den Einstellungen und im geschwärzten Export steht nur der
/// Server; Zurückspeichern behält das Original, ein Import auf einer anderen Box speichert den Platzhalter nicht.
#[tokio::test]
async fn melde_adressen_geschwaerzt_und_erhalten() {
    const KUMA: &str = "https://kuma.example:3001/api/push/ATTRAPPE1?status=up";
    const NTFY: &str = "https://ntfy.sh/ATTRAPPE2";
    let mut cfg = sec("open");
    cfg["monitoring"] = json!({ "enabled": true, "pushUrl": KUMA });
    cfg["notifications"] = json!({ "providers": { "ntfy": { "enabled": true, "topicUrl": NTFY, "token": MQ } } });
    let (_d, ctx, app) = setup("melden", cfg);
    let auth = bearer();
    let mit = [("authorization", auth.as_str())];
    for pfad in ["/api/config", "/api/config/export"] {
        let (s, b) = call(&app, "GET", pfad, LAN, &[], json!({})).await;
        assert_eq!(s, StatusCode::OK);
        assert!(!b.to_string().contains("ATTRAPPE1") && !b.to_string().contains("ATTRAPPE2"), "{pfad}: {b}");
        assert!(b.to_string().contains("https://ntfy.sh/***"), "Server bleibt lesbar: {b}");
    }
    let (_, g) = call(&app, "GET", "/api/config", LAN, &[], json!({})).await;
    let raw = |p: &str| ctx.config.current().raw_config.pointer(p).cloned().unwrap_or_default();
    for pfad in ["/api/config", "/api/config/import"] {
        let (s, b) = call(&app, "POST", pfad, LAN, &[], json!({ "config": g["config"], "base": g["config"] })).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert!(!b.to_string().contains("ATTRAPPE1"), "auch nicht in der Antwort");
        assert_eq!((raw("/monitoring/pushUrl"), raw("/notifications/providers/ntfy/topicUrl")), (json!(KUMA), json!(NTFY)), "{pfad}");
        assert_eq!(raw("/notifications/providers/ntfy/token"), MQ, "{pfad}: Zugang bleibt");
    }
    // Neuer Wert gilt.
    let mut neu = g["config"].clone();
    neu["notifications"]["providers"]["ntfy"]["topicUrl"] = json!("https://ntfy.sh/anders");
    let (s, _) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": neu })).await;
    assert_eq!((s, raw("/notifications/providers/ntfy/topicUrl")), (StatusCode::OK, json!("https://ntfy.sh/anders")));
    // Verschlüsselte Sicherung nimmt das Original mit; andere Box bekommt es zurück bzw. ohne Kennwort nichts.
    let (_, sicher) = call(&app, "POST", "/api/config/export", LAN, &mit, json!({ "password": PW })).await;
    let (_d2, c2, app2) = setup("melden-2", sec("open"));
    let (s, b) = call(&app2, "POST", "/api/config/import", LAN, &mit, json!({ "config": g["config"] })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(c2.config.current().raw_config.pointer("/monitoring/pushUrl"), Some(&json!("")), "Platzhalter nicht gespeichert");
    let (s, b) = call(&app2, "POST", "/api/config/import", LAN, &mit, json!({ "config": sicher, "password": PW })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(c2.config.current().raw_config.pointer("/monitoring/pushUrl"), Some(&json!(KUMA)));
}

/// Wer ohne Token zugreifen darf, legt nur fest, wer das Token kennt – auch durch Weglassen (dann gälte wieder „offen“).
#[tokio::test]
async fn zugriffsschutz_aendern_nur_mit_token() {
    let mut cfg = sec("open");
    cfg["security"]["trustedClientIps"] = json!(["192.168.1.5"]);
    cfg["allowedHosts"] = json!(["dvhub.example", "192.168.1.10:8080"]);
    let (_d, ctx, app) = setup("schutz", cfg);
    let stand = || {
        let r = ctx.config.current().raw_config.clone();
        ["security", "allowedHosts", "trustProxy", "trustedProxyIps", "corsAllowedOrigins"].map(|k| r.get(k).cloned())
    };
    let vorher = stand();
    let (_, g) = call(&app, "GET", "/api/config", LAN, &[], json!({})).await;
    let geladen = g["config"].clone();
    let auth = bearer();
    let mut faelle: Vec<(String, Value)> = [
        ("security", json!({ "lanTrust": "open", "lanCidrs": ["0.0.0.0/0"] })),
        ("security", json!({ "lanTrust": "restricted" })),
        ("allowedHosts", json!(["fremd.example"])),
        ("trustProxy", json!(true)),
        ("trustProxy", json!("true")),
        ("trustedProxyIps", json!(["192.168.1.5"])),
        ("corsAllowedOrigins", json!(["https://fremd.example"])),
    ]
    .into_iter()
    .map(|(k, v)| {
        let mut n = geladen.clone();
        n[k] = v.clone();
        (format!("{k}={v}"), n)
    })
    .collect();
    for k in ["security", "allowedHosts"] {
        let mut n = geladen.clone();
        n.as_object_mut().expect("objekt").remove(k);
        faelle.push((format!("ohne {k}"), n));
    }
    for (name, neu) in &faelle {
        for pfad in ["/api/config", "/api/config/import"] {
            let (s, b) = call(&app, "POST", pfad, LAN, &[], json!({ "config": neu })).await;
            assert_eq!(
                (s, &b["error"], &b["path"]),
                (StatusCode::UNAUTHORIZED, &json!("token_required"), &json!("security")),
                "{pfad} {name}: {b}"
            );
            assert!(b["detail"].as_str().is_some_and(|d| d.contains("nichts gespeichert")), "{b}");
        }
        let (s, _) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": neu, "base": geladen })).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{name} mit Grundlage");
        assert_eq!(stand(), vorher, "{name}: nichts geändert");
    }
    // Unverändert mitgeschickt, auch mit ausgefüllten Vorgaben: ohne Token.
    let mut voll = geladen.clone();
    for k in ["security", "allowedHosts", "trustProxy", "trustedProxyIps", "corsAllowedOrigins"] {
        voll[k] = g["effectiveConfig"][k].clone();
    }
    for neu in [&geladen, &voll] {
        let mut neu = neu.clone();
        neu["dbBackup"] = json!({ "time": "05:15" });
        for pfad in ["/api/config", "/api/config/import"] {
            let (s, b) = call(&app, "POST", pfad, LAN, &[], json!({ "config": neu })).await;
            assert_eq!(s, StatusCode::OK, "{pfad}: {b}");
        }
    }
    let (s, b) = call(&app, "POST", "/api/config", LAN, &[("authorization", auth.as_str())], json!({ "config": faelle[1].1 })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ctx.config.effective()["security"]["lanTrust"], "restricted");
    // Box ohne Token: wie bisher.
    let mut ohne = sec("open");
    ohne["apiToken"] = json!("");
    let (_d, _c, app) = setup("schutz-ohne", ohne);
    let (s, b) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": { "allowedHosts": ["dvhub.example"] } })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

/// Mehrere wollen gleichzeitig das erste Token einer Box: genau einer bekommt es, und es gilt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn erstes_token_bekommt_nur_einer() {
    let mut cfg = sec("open");
    cfg["apiToken"] = json!("");
    let (_d, ctx, app) = setup("wettlauf", cfg);
    let laeufe: Vec<_> = (0..8)
        .map(|i| {
            let app = app.clone();
            tokio::spawn(async move {
                call(&app, "POST", "/api/admin/token/rotate", &format!("192.168.1.{}:4000", 10 + i), &[], json!({})).await
            })
        })
        .collect();
    let mut tokens = Vec::new();
    for l in laeufe {
        let (s, b) = l.await.expect("lauf");
        match s {
            StatusCode::OK => tokens.push(b["token"].clone()),
            _ => assert_eq!((s, &b["error"]), (StatusCode::UNAUTHORIZED, &json!("token_required")), "{b}"),
        }
    }
    assert_eq!(tokens, [ctx.config.current().raw_config["apiToken"].clone()]);
}

/// D1-3: Eine gespeicherte ntfy-Adresse auf der Box selbst blockiert das Speichern anderer Einstellungen nicht; neu
/// eingegebene Werte werden weiter geprüft.
#[tokio::test]
async fn alte_melde_adresse_sperrt_das_speichern_nicht() {
    for (i, alt) in ["http://127.0.0.1:2586/thema", "http://localhost:2586/thema", "nur-ein-thema"].into_iter().enumerate() {
        let mut cfg = sec("open");
        cfg["notifications"] = json!({ "providers": { "ntfy": { "enabled": true, "topicUrl": alt } } });
        let (_d, ctx, app) = setup(&format!("ntfy-alt-{i}"), cfg);
        let (_, g) = call(&app, "GET", "/api/config", LAN, &[], json!({})).await;
        let mut neu = g["config"].clone();
        neu["meterPollMs"] = json!(3000);
        let auth = bearer();
        for pfad in ["/api/config", "/api/config/import"] {
            let (s, b) = call(&app, "POST", pfad, LAN, &[("authorization", auth.as_str())], json!({ "config": neu })).await;
            assert_eq!(s, StatusCode::OK, "{pfad} {alt}: {b}");
            assert_eq!(ctx.config.current().raw_config.pointer("/notifications/providers/ntfy/topicUrl"), Some(&json!(alt)), "{pfad}");
        }
        neu["notifications"]["providers"]["ntfy"]["topicUrl"] = json!("http://127.0.0.1:9/anderes");
        let (s, b) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": neu })).await;
        assert_eq!((s, &b["error"]), (StatusCode::BAD_REQUEST, &json!("invalid_ntfy_topic_url")), "{b}");
    }
}

/// D1-6: Ohne Token und bei eingeschränktem Heimnetz nennt der Hinweis einen Weg, der wirklich geht.
#[tokio::test]
async fn box_ohne_token_nennt_bei_eingeschraenktem_heimnetz_den_weg_auf_der_box() {
    for mode in ["restricted", "strict"] {
        let mut cfg = sec(mode);
        cfg["apiToken"] = json!("");
        let (_d, _c, app) = setup(&format!("ohne-{mode}"), cfg);
        for (pfad, body) in [("/api/config/export", json!({ "password": PW })), ("/api/admin/token/rotate", json!({}))] {
            let (s, b) = call(&app, "POST", pfad, LAN, &[], body).await;
            assert_eq!((s, &b["error"]), (StatusCode::SERVICE_UNAVAILABLE, &json!("api_token_not_configured")), "{mode} {pfad}: {b}");
            let text = b["detail"].as_str().unwrap_or("");
            assert!(text.contains("127.0.0.1") && !text.contains("Heimnetz unter „Werkzeuge“"), "{mode} {pfad}: {b}");
        }
        // Der genannte Weg geht.
        let (s, b) = call(&app, "POST", "/api/admin/token/rotate", BOX, &[], json!({})).await;
        assert_eq!(s, StatusCode::OK, "{mode}: {b}");
    }
}

/// Issue #64: Keine Änderung darf die Box so zurücklassen, dass das Heimnetz ein Token braucht, das es nicht gibt.
#[tokio::test]
async fn zugriffsschutz_ohne_token_sperrt_nicht_aus() {
    for (name, mode) in [("ein", "restricted"), ("strikt", "strict")] {
        let mut cfg = sec("open");
        cfg["apiToken"] = json!("");
        let (_d, ctx, app) = setup(&format!("aussperren-{name}"), cfg);
        for pfad in ["/api/config", "/api/config/import"] {
            let (s, b) = call(&app, "POST", pfad, LAN, &[], json!({ "config": { "security": { "lanTrust": mode } } })).await;
            assert_eq!((s, &b["error"]), (StatusCode::BAD_REQUEST, &json!("access_would_lock_out")), "{pfad} {mode}: {b}");
            assert!(b["detail"].as_str().is_some_and(|d| d.contains("Token neu erzeugen")), "nennt den Weg: {b}");
            assert_eq!(ctx.config.effective()["security"]["lanTrust"], "open", "nichts geändert");
        }
    }
}

#[tokio::test]
async fn token_leeren_sperrt_bei_eingeschraenktem_heimnetz_nicht_aus() {
    let auth = bearer();
    let h = [("authorization", auth.as_str())];
    for mode in ["restricted", "strict"] {
        let (_d, ctx, app) = setup(&format!("leeren-{mode}"), sec(mode));
        for wert in [json!(""), json!(null)] {
            let mut neu = sec(mode);
            neu["apiToken"] = wert.clone();
            let (s, b) = call(&app, "POST", "/api/config", LAN, &h, json!({ "config": neu })).await;
            assert_eq!((s, &b["error"]), (StatusCode::BAD_REQUEST, &json!("access_would_lock_out")), "{mode} {wert}: {b}");
        }
        let (s, b) = call(&app, "POST", "/api/admin/token/revoke", LAN, &h, json!({})).await;
        assert_eq!((s, &b["error"]), (StatusCode::CONFLICT, &json!("access_would_lock_out")), "{mode}: {b}");
        assert_eq!(ctx.config.current().raw_config["apiToken"], TOKEN);
        // Zusammen mit „offen“ geht das Leeren.
        let mut neu = sec("open");
        neu["apiToken"] = json!("");
        let (s, b) = call(&app, "POST", "/api/config", LAN, &h, json!({ "config": neu })).await;
        assert_eq!(s, StatusCode::OK, "{mode}: {b}");
    }
}

/// Ein Token mit Leerzeichen oder Umlaut kann der Browser nicht (unverändert) senden: gespeichert wäre es eine Sperre.
#[tokio::test]
async fn nicht_uebertragbares_token_wird_abgelehnt() {
    let auth = bearer();
    let h = [("authorization", auth.as_str())];
    let (_d, ctx, app) = setup("zeichen", sec("open"));
    for wert in [format!("{NEU} "), format!(" {NEU}"), format!("{NEU} x"), format!("{NEU}ä"), format!("{NEU}€"), format!("{NEU}\t")] {
        let (s, b) = call(&app, "POST", "/api/config", LAN, &h, json!({ "config": { "apiToken": wert } })).await;
        assert_eq!((s, &b["error"]), (StatusCode::BAD_REQUEST, &json!("token_invalid_chars")), "{wert:?}: {b}");
        assert_eq!(ctx.config.current().raw_config["apiToken"], TOKEN);
    }
    // Ein schon gespeichertes bleibt unangetastet speicherbar.
    let alt = format!("{NEU}ä");
    let mut cfg = sec("open");
    cfg["apiToken"] = json!(alt.clone());
    let (_d, ctx, app) = setup("zeichen-alt", cfg);
    let (s, b) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": { "apiToken": alt } })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(ctx.config.current().raw_config["apiToken"], alt.as_str());
}

/// Ohne Token darf keine Eingrenzung des Heimnetzes den Speichernden selbst ausschließen.
#[tokio::test]
async fn heimnetz_eingrenzung_ohne_token_sperrt_nicht_aus() {
    let mut cfg = sec("open");
    cfg["apiToken"] = json!("");
    let (_d, ctx, app) = setup("aussperren-netz", cfg);
    for (liste, wert) in [("lanCidrs", "10.0.0.0/8"), ("trustedClientIps", "192.168.1.9")] {
        let mut security = json!({ "lanTrust": "open" });
        security[liste] = json!([wert]);
        let (s, b) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": { "security": security } })).await;
        assert_eq!((s, &b["error"]), (StatusCode::BAD_REQUEST, &json!("access_would_lock_out")), "{liste}: {b}");
        assert!(ctx.config.effective()["security"][liste].as_array().is_none_or(Vec::is_empty), "nichts geändert");
    }
    // Das eigene Netz eingrenzen geht.
    let neu = json!({ "security": { "lanTrust": "open", "lanCidrs": ["192.168.1.0/24"] } });
    let (s, b) = call(&app, "POST", "/api/config", LAN, &[], json!({ "config": neu })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

/// `dvhub token new|open` auf der Box, bevor der Dienst neu gestartet ist: Ein Speichern in der Oberfläche nimmt das
/// nicht zurück.
#[tokio::test]
async fn speichern_behaelt_token_und_offen_von_der_box() {
    let mut cfg = sec("restricted");
    cfg["security"]["lanCidrs"] = json!(["10.0.0.0/8"]);
    let (_d, ctx, app) = setup("box-befehl", cfg.clone());
    let pfad = ctx.config.current().path.clone();
    let mut platte: Value = serde_json::from_str(&std::fs::read_to_string(&pfad).expect("lesen")).expect("json");
    platte["apiToken"] = json!("neu-ATTRAPPE");
    platte["security"]["lanTrust"] = json!("open");
    platte["security"].as_object_mut().expect("security").remove("lanCidrs");
    std::fs::write(&pfad, platte.to_string()).expect("schreiben");
    let auth = bearer();
    let h = [("authorization", auth.as_str())];
    let (s, b) = call(&app, "POST", "/api/config", BOX, &h, json!({ "config": cfg })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let raw = ctx.config.current().raw_config.clone();
    assert_eq!((&raw["apiToken"], &raw["security"]["lanTrust"]), (&json!("neu-ATTRAPPE"), &json!("open")));
    assert!(raw["security"]["lanCidrs"].as_array().is_none_or(Vec::is_empty), "{}", raw["security"]);
}

/// War der Schutz schon „Offen“, hebt `dvhub token open` nur die Eingrenzung auf; auch das bleibt beim Speichern.
#[tokio::test]
async fn speichern_behaelt_aufgehobene_eingrenzung() {
    let mut cfg = sec("open");
    cfg["security"]["lanCidrs"] = json!(["10.0.0.0/8"]);
    let (_d, ctx, app) = setup("box-befehl-netz", cfg.clone());
    let pfad = ctx.config.current().path.clone();
    std::fs::write(&pfad, sec("open").to_string()).expect("schreiben");
    let auth = bearer();
    let (s, b) = call(&app, "POST", "/api/config", BOX, &[("authorization", auth.as_str())], json!({ "config": cfg })).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let raw = ctx.config.current().raw_config.clone();
    assert!(raw["security"]["lanCidrs"].as_array().is_none_or(Vec::is_empty), "{}", raw["security"]);
}

/// Erst eingrenzen, dann das Token leeren oder zurückziehen: beides wird abgelehnt, solange das eigene Gerät außerhalb
/// der Heimnetz-Liste liegt.
#[tokio::test]
async fn token_entfernen_bei_eingegrenztem_heimnetz_sperrt_nicht_aus() {
    let auth = bearer();
    let h = [("authorization", auth.as_str())];
    for (liste, wert) in [("lanCidrs", "10.0.0.0/8"), ("trustedClientIps", "192.168.1.9")] {
        let mut cfg = sec("open");
        cfg["security"][liste] = json!([wert]);
        let (_d, ctx, app) = setup(&format!("entfernen-{liste}"), cfg.clone());
        let mut neu = cfg.clone();
        neu["apiToken"] = json!("");
        let (s, b) = call(&app, "POST", "/api/config", LAN, &h, json!({ "config": neu })).await;
        assert_eq!((s, &b["error"]), (StatusCode::BAD_REQUEST, &json!("access_would_lock_out")), "{liste}: {b}");
        let (s, b) = call(&app, "POST", "/api/admin/token/revoke", LAN, &h, json!({})).await;
        assert_eq!((s, &b["error"]), (StatusCode::CONFLICT, &json!("access_would_lock_out")), "{liste}: {b}");
        assert!(b["detail"].as_str().is_some_and(|d| d.contains("Heimnetz")), "{b}");
        assert_eq!(ctx.config.current().raw_config["apiToken"], TOKEN);
        // Vom Rechner selbst aus geht es.
        // Der Neustart danach ist im Test nicht möglich; zurückgezogen ist das Token trotzdem.
        call(&app, "POST", "/api/admin/token/revoke", BOX, &h, json!({})).await;
        assert_eq!(ctx.config.current().raw_config["apiToken"], "", "{liste}");
    }
}

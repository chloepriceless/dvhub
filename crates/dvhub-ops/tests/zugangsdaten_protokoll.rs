//! Zugangsdaten stehen nie in Fehlertext, Protokoll und Diagnosepaket (Gesamtreview T10-3). Nur Attrappen; Namen unter
//! `.invalid` sind nie auflösbar, es geht nichts ins Netz.

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::monitoring::{Heartbeat, kuma_push_once};
use dvhub_ops::notifications::{HttpPoster, Msg, Provider};
use serde_json::{Value, json};
use std::sync::Arc;

const T0: i64 = 1_797_811_200_000;
const TELEGRAM: &str = "123456789:AAEattrappeATTRAPPEattrappeATTRAPPE12";
const KUMA: &str = "ATTRAPPEkumaToken1";
const THEMA: &str = "ATTRAPPE-geheimes-thema";

fn ctx(cfg: Value) -> Ctx {
    let mut c = dvhub_core::empty_config("/x/config.json");
    c.effective_config = cfg.clone();
    c.raw_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(T0)), Paths::for_tests("/x"))
}

fn frei_von_geheimnissen(wo: &str, text: &str) {
    for g in [TELEGRAM, KUMA, THEMA, "ATTRAPPE-"] {
        assert!(!text.contains(g), "{wo} enthält {g}: {text}");
    }
}

#[tokio::test]
async fn fehlertexte_ohne_adresse() {
    let c = ctx(json!({}));
    let poster = HttpPoster(c.http.clone());
    let msg = Msg { level: "info".into(), title: "x".into(), body: "y".into() };
    for (name, cfg) in [
        ("telegram", json!({ "botToken": TELEGRAM, "chatId": "1", "baseUrl": "https://t10.invalid" })),
        ("ntfy", json!({ "topicUrl": format!("https://t10.invalid/{THEMA}") })),
    ] {
        let p = Provider::from_config(name, &cfg).expect("gültig").expect("anbieter");
        let r = p.notify(&poster, &msg).await;
        assert!(!r.ok);
        let e = r.error.expect("Fehlertext");
        assert!(!e.is_empty());
        frei_von_geheimnissen(name, &e);
    }
    let r = kuma_push_once(&poster, &format!("https://t10.invalid/api/push/{KUMA}"), "x", "", "h", "v", "up", T0).await;
    assert_eq!(r["ok"], false);
    frei_von_geheimnissen("Uptime Kuma", &r.to_string());
}

/// Eine abgelehnte Puls-Adresse steht mit Namen, aber ohne Schlüssel im Protokoll.
#[tokio::test]
async fn gesperrte_puls_adresse_im_protokoll_ohne_schluessel() {
    let c = ctx(json!({ "monitoring": { "pushUrl": format!("https://192.168.1.5/api/push/{KUMA}?x={KUMA}") } }));
    let h = Heartbeat::new(c.clone(), Arc::new(HttpPoster(c.http.clone())), "v".into());
    h.restart();
    let ev = c.events.recent(20).into_iter().find(|e| e.event == "monitoring_heartbeat_blocked").expect("Ereignis");
    frei_von_geheimnissen("Protokoll", &ev.details.to_string());
    assert!(ev.details.to_string().contains("192.168.1.5"), "{}", ev.details);
}

#[test]
fn diagnosepaket_ohne_zugangsdaten() {
    let cfg = json!({
        "apiToken": "ATTRAPPE-api", "mqtt": { "password": "ATTRAPPE-mqtt", "brokerUrl": "mqtt://nutzer:ATTRAPPE-pw@b.example" },
        "monitoring": { "pushUrl": format!("https://kuma.example:3001/api/push/{KUMA}?status=up") },
        "notifications": { "providers": { "telegram": { "botToken": TELEGRAM }, "ntfy": { "topicUrl": format!("https://ntfy.sh/{THEMA}") } } },
        "luox": { "password": format!("{}luox", "ATTRAPPE-"), "partner": { "userId": "ATTRAPPE-userid", "clientSecret": "ATTRAPPE-cs" } },
        "optimizer": { "evHttpUrl": "http://auto.example/soc?token=ATTRAPPE-auto&vin=ATTRAPPE-vin" },
        "wallbox": { "goe": { "url": "http://192.168.1.9/api?x=ATTRAPPE-x" } }
    });
    // Einträge älterer Versionen stehen noch mit voller Adresse im Protokoll.
    let alt = [
        format!("error sending request for url (https://api.telegram.org/bot{TELEGRAM}/sendMessage)"),
        format!("error sending request for url (https://kuma.example/api/push/{KUMA}?status=up&msg=OK)"),
        format!("error sending request for url (https://ntfy.sh/{THEMA})"),
        format!("https://kuma.example/api/push/{KUMA}"),
    ];
    let log: Vec<Value> =
        alt.iter().map(|e| json!({ "ts": "2026-12-21T00:00:00.000Z", "event": "notification_sent", "error": e })).collect();
    let b = dvhub_ops::support_bundle::build_support_bundle(&json!({ "version": "x", "config": cfg, "logRing": log }), &json!({}), T0);
    frei_von_geheimnissen("Diagnosepaket", &b.to_string());
    // Zum Eingrenzen eines Fehlers bleibt der Name des Servers.
    assert_eq!(b["config"]["monitoring"]["pushUrl"], "https://kuma.example:3001/***");
    assert_eq!(b["config"]["notifications"]["providers"]["ntfy"]["topicUrl"], "https://ntfy.sh/***");
    assert_eq!(b["config"]["wallbox"]["goe"]["url"], "http://192.168.1.9/api?***");
    assert!(b["logs"].to_string().contains("api.telegram.org"));
}

/// Weitere Schreibweisen im Protokoll (nur Attrappen); der Rest des Textes bleibt lesbar.
#[test]
fn diagnosepaket_weitere_schreibweisen() {
    for (text, bleibt) in [
        ("Authorization: Basic QVRUUkFQUEU6QVRUUkFQUEU= fehlgeschlagen", "fehlgeschlagen"),
        ("\"authorization\":\"Basic QVRUUkFQUEU6QVRUUkFQUEU=\"", "authorization"),
        ("x-dvhub-push-key: ATTRAPPE-key abgelehnt", "abgelehnt"),
        ("PrivateKey = QVRUUkFQUEVBVFRSQVBQRUFUVFJBUFBFQVRUUkFQUEU=", "PrivateKey"),
        ("PresharedKey=QVRUUkFQUEVBVFRSQVBQRUFUVFJBUFBFQVRUUkFQUEU=", "PresharedKey"),
        ("vpn.example.org : PSK \"ATTRAPPE geheim\" Zeile 3", "Zeile 3"),
        (": PSK 0sQVRUUkFQUEU=", "PSK"),
        ("nutzer : EAP \"ATTRAPPE\"", "EAP"),
        ("mqtt://u:ATTRAPPE/x@b.example nicht erreichbar", "nicht erreichbar"),
        ("mqtt://u:ATTRAPPE@x@b.example nicht erreichbar", "nicht erreichbar"),
        ("Verbindung zu http://192.168.1.9:8080/api/status: Zeit abgelaufen", "http://192.168.1.9:8080/api/status: Zeit"),
        ("Basic settings gespeichert", "Basic settings gespeichert"),
    ] {
        let log = json!([{ "ts": "2026-12-21T00:00:00.000Z", "event": "e", "error": text }]);
        let b = dvhub_ops::support_bundle::build_support_bundle(&json!({ "version": "x", "logRing": log }), &json!({}), T0);
        let e = b["logs"][0]["error"].as_str().expect("text");
        assert!(!e.contains("ATTRAPPE") && !e.contains("QVRUUk"), "offen: {e}");
        assert!(e.contains(bleibt), "zu viel entfernt: {e}");
    }
}

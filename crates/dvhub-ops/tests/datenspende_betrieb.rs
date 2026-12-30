//! (Datenspende): Schreibfehler der Kopplungsdatei und gleichzeitige Änderungen.
//! Schreibfehler werden gestellt, indem `datenspende.json.tmp` ein Ordner ist (läuft auch als root im Container).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::datenspende::{Datenspende, SIDECAR_NAME};
use dvhub_ops::datenspende_client::{DsClient, DsRequest, DsTransport};
use dvhub_ops::datenspende_history::{Bounds, HistoryDb};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Stub(Mutex<VecDeque<Result<(u16, String), String>>>);
#[async_trait]
impl DsTransport for Stub {
    async fn send(&self, _r: DsRequest) -> Result<(u16, String), String> {
        self.0.lock().unwrap().pop_front().unwrap_or_else(|| Err("ECONNREFUSED".into()))
    }
}

/// Eine Datenbank ohne Zeilen: jedes Fenster ist leer, der Nachversand rückt nur den Cursor vor.
struct Leer;
#[async_trait]
impl HistoryDb for Leer {
    async fn bounds(&self, _k: &[String]) -> Result<Bounds, String> {
        Ok(Bounds { first_slot: Some("2026-01-01T00:00:00.000Z".into()), live_start: None })
    }
    async fn slot_rows(&self, _f: &str, _t: &str, _k: &[String]) -> Result<Vec<Value>, String> {
        Ok(Vec::new())
    }
    async fn live_rows(&self, _f: &str, _t: &str, _k: &[String]) -> Result<Vec<Value>, String> {
        Ok(Vec::new())
    }
}

fn setup(tag: &str) -> (Arc<Datenspende>, Arc<Stub>, Ctx, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("dvhub-betrieb-ds-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = json!({ "datenspende": { "enabled": true } });
    let mut l = dvhub_core::empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(1_796_724_000_000)), Paths::for_tests(&dir));
    dvhub_ops::web::set_config_writer(Arc::new(dvhub_ops::web::DirectConfigWriter));
    let stub = Arc::new(Stub::default());
    let d = Datenspende::with_client(ctx.clone(), DsClient::new("http://127.0.0.1:31699", stub.clone()), Box::new(|| 0.5), false);
    (d, stub, ctx, dir)
}

fn kaputt(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join(format!("{SIDECAR_NAME}.tmp"))).unwrap();
}

/// Lässt sich die Kopplungsdatei nicht schreiben, ist die Verknüpfung fehlgeschlagen.
#[tokio::test]
async fn verknuepfen_meldet_schreibfehler() {
    let (d, stub, _ctx, dir) = setup("link");
    kaputt(&dir);
    stub.0.lock().unwrap().push_back(Ok((200, r#"{"clientId":"c-9"}"#.into())));
    let r = d.link_api_key("KEY-0123456789abcdef", true).await;
    assert!(r.is_err(), "Verknüpfung darf ohne gespeicherte Datei nicht gelingen: {r:?}");
    assert_eq!(d.status()["linked"], json!(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Kann der neue Cursor nicht gespeichert werden, endet der Nachversand mit Fehler statt dasselbe Fenster
/// endlos zu senden.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nachversand_endet_wenn_cursor_nicht_speicherbar() {
    let (d, _stub, ctx, dir) = setup("cursor");
    d.set_history(Some(Arc::new(Leer)));
    let sc = json!({ "apiKey": "K", "clientId": "c-1", "linkedAt": "2026-06-01T00:00:00.000Z", "meters": {}, "donated": 0,
        "backfill": { "status": "running", "until": "2026-06-01T00:00:00.000Z", "cursor": "2026-01-01T00:00:00.000Z", "liveStart": null, "sent": 0 } });
    std::fs::write(dir.join(SIDECAR_NAME), sc.to_string()).unwrap();
    kaputt(&dir);
    let r = tokio::time::timeout(std::time::Duration::from_secs(10), d.run_backfill()).await;
    assert!(r.is_ok(), "Nachversand hängt in einer Schleife");
    let fehler = ctx.events.recent(100).iter().any(|e| e.event == "datenspende_backfill_error");
    assert!(fehler, "Fehler muss protokolliert sein");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Gleichzeitige Änderungen (Stopp und Fortschritt) dürfen sich nicht überschreiben oder die Datei zerreißen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gleichzeitige_aenderungen_zerreissen_die_datei_nicht() {
    let (d, _stub, _ctx, dir) = setup("race");
    let pad = "x".repeat(300_000);
    let sc = json!({ "apiKey": "K", "clientId": "c-1", "linkedAt": "2026-06-01T00:00:00.000Z", "meters": { "pv": { "name": pad } },
        "donated": 0, "backfill": { "status": "running", "sent": 0 } });
    std::fs::write(dir.join(SIDECAR_NAME), sc.to_string()).unwrap();
    let mut hs = Vec::new();
    for _ in 0..4 {
        let d = d.clone();
        hs.push(tokio::task::spawn_blocking(move || {
            let mut kaputt_gesehen = 0;
            for _ in 0..60 {
                let s = d.stop_backfill();
                if s["linked"] != json!(true) {
                    kaputt_gesehen += 1;
                }
            }
            kaputt_gesehen
        }));
    }
    let mut bad = 0;
    for h in hs {
        bad += h.await.unwrap();
    }
    assert_eq!(bad, 0, "Datei war zeitweise unlesbar (gemeinsamer temporärer Name)");
    let end: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(SIDECAR_NAME)).unwrap()).unwrap();
    assert_eq!(end["backfill"]["status"], json!("stopped"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Nimmt während des Versands einen neuen Messwert auf und lehnt das Paket dann ab.
struct Ablehner(Mutex<Option<std::sync::Weak<Datenspende>>>);
#[async_trait]
impl DsTransport for Ablehner {
    async fn send(&self, _r: DsRequest) -> Result<(u16, String), String> {
        let d = self.0.lock().unwrap().as_ref().and_then(std::sync::Weak::upgrade).unwrap();
        d.sample();
        Ok((400, r#"{"error":"bad_request","message":"nein"}"#.into()))
    }
}

/// Ein abgelehntes Paket verwirft nur die gesendeten Messwerte, nicht die inzwischen neuen.
#[tokio::test]
async fn abgelehntes_paket_laesst_neue_messwerte_stehen() {
    let (_, _, ctx, dir) = setup("ablehnung");
    let w = ctx.state.writer(dvhub_core::state::Slice::Victron).expect("v");
    w.set(json!({ "pvTotalW": 1200.0 }));
    let sc = json!({ "apiKey": "K", "clientId": "c-1", "linkedAt": "2026-06-01T00:00:00.000Z", "donated": 0,
        "meters": { "pv": { "id": "m-pv" } } });
    std::fs::write(dir.join(SIDECAR_NAME), sc.to_string()).unwrap();
    let stub = Arc::new(Ablehner(Mutex::new(None)));
    let d = Datenspende::with_client(ctx.clone(), DsClient::new("http://127.0.0.1:31699", stub.clone()), Box::new(|| 0.5), false);
    *stub.0.lock().unwrap() = Some(Arc::downgrade(&d));
    d.sample();
    let r = d.flush().await;
    assert_eq!(r["kind"], json!("DatenspendeRequestError"), "{r}");
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    let q: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(dvhub_ops::datenspende::QUEUE_NAME)).unwrap()).unwrap();
    assert_eq!(q["readings"].as_array().map(Vec::len), Some(1), "{q}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// AR-1-Rest: `meters` mit falschem Typ in der Kopplungsdatei zählt wie „fehlt“; die Zähler werden neu angelegt.
#[tokio::test]
async fn gegen2_meters_falscher_typ() {
    let faelle = [
        json!([]),
        json!([1]),
        json!("x"),
        json!(5),
        json!(true),
        json!(null),
        json!({"pv": []}),
        json!({"pv": "x"}),
        json!({"pv": {"id": []}}),
    ];
    for (i, m) in faelle.into_iter().enumerate() {
        let (d, stub, ctx, dir) = setup(&format!("typ{i}"));
        ctx.state.writer(dvhub_core::state::Slice::Victron).expect("Schreiber").set(json!({ "pvTotalW": 1200.0 }));
        let sc = json!({ "apiKey": "K", "clientId": "c-1", "linkedAt": "2026-06-01T00:00:00.000Z", "donated": 0, "meters": m });
        std::fs::write(dir.join(SIDECAR_NAME), sc.to_string()).unwrap();
        for _ in 0..6 {
            stub.0.lock().unwrap().push_back(Ok((201, r#"{"meterId":"m-1","id":"m-1"}"#.into())));
        }
        d.sample();
        let r = tokio::spawn(async move { d.flush().await }).await;
        assert!(r.is_ok(), "{m}: {r:?}");
        let datei: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(SIDECAR_NAME)).unwrap()).unwrap();
        println!("{m} -> {}", datei["meters"]);
        assert!(datei["meters"].is_object(), "{m}: {datei}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Merkt sich, unter welchen Namen Zähler angemeldet werden, und wie viele Pakete hinausgehen.
#[derive(Default)]
struct Mitschrift(Mutex<Vec<String>>, std::sync::atomic::AtomicUsize);
#[async_trait]
impl DsTransport for Mitschrift {
    async fn send(&self, r: DsRequest) -> Result<(u16, String), String> {
        if r.url.ends_with("/batch") {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Ok((201, r#"{"accepted":1}"#.into()));
        }
        let text = String::from_utf8(r.body.unwrap_or_default()).unwrap();
        let mut v = self.0.lock().unwrap();
        v.push(text);
        Ok((201, format!(r#"{{"meterId":"m-{}"}}"#, v.len())))
    }
}

fn spende(tag: &str, sources: Value, keys: &[&str]) -> (Arc<Datenspende>, Arc<Mitschrift>, std::path::PathBuf) {
    let (_, _, _, dir) = setup(tag);
    let cfg = json!({ "datenspende": { "enabled": true, "sources": sources } });
    let mut l = dvhub_core::empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(1_796_724_000_000)), Paths::for_tests(&dir));
    let sc = json!({ "apiKey": "K", "clientId": "c-1", "linkedAt": "2026-06-01T00:00:00.000Z", "donated": 0, "meters": {} });
    std::fs::write(dir.join(SIDECAR_NAME), sc.to_string()).unwrap();
    let readings: Vec<Value> = keys.iter().map(|k| json!({ "key": k, "power": 100.0, "measuredAt": "2026-12-08T09:59:00.000Z" })).collect();
    std::fs::write(dir.join(dvhub_ops::datenspende::QUEUE_NAME), json!({ "clientId": "c-1", "readings": readings }).to_string()).unwrap();
    let t = Arc::new(Mitschrift::default());
    (Datenspende::with_client(ctx, DsClient::new("http://127.0.0.1:31699", t.clone()), Box::new(|| 0.5), false), t, dir)
}

/// Die Einwilligung sagt „keine Namen“: Selbst vergebene Namen und Kennungen bleiben auf der Box.
#[tokio::test]
async fn selbst_vergebene_namen_gehen_nicht_hinaus() {
    let (d, t, dir) =
        spende("namen", json!({}), &["pv", "device:annas-zimmer", "device:bertas-zimmer", "tile:annas-kueche", "evcc:1", "wallbox:goe"]);
    let r = d.flush().await;
    assert_eq!(r["ok"], json!(true), "{r}");
    let gesendet = t.0.lock().unwrap().join("\n");
    assert!(!gesendet.contains("anna") && !gesendet.contains("berta"), "{gesendet}");
    for name in ["PV-Erzeugung", "Gerät 1", "Gerät 2", "MQTT-Kachel 1", "Ladepunkt 1", "Wallbox 1"] {
        assert_eq!(gesendet.matches(&format!("\"{name}\"")).count(), 1, "{name}: {gesendet}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Abgewählte Quellen: Auch schon gemessene Werte gehen nicht mehr hinaus.
#[tokio::test]
async fn abgewaehlte_quellen_senden_auch_wartende_werte_nicht() {
    let keys = ["pv", "load", "device:a", "tile:b", "evcc:1", "wallbox:goe"];
    let (d, t, dir) = spende("abgewaehlt", json!({ "load": false, "devices": false, "mqttTiles": false, "wallbox": false }), &keys);
    d.flush().await;
    let zaehler = t.0.lock().unwrap().clone();
    assert_eq!(zaehler.len(), 1, "nur der PV-Zähler: {zaehler:?}");
    let _ = std::fs::remove_dir_all(&dir);
    let aus = json!({ "pv": false, "load": false, "devices": false, "mqttTiles": false, "wallbox": false });
    let (d, t, dir) = spende("abgewaehlt-alle", aus, &keys);
    d.flush().await;
    let zaehler = t.0.lock().unwrap().len();
    assert_eq!((zaehler, t.1.load(std::sync::atomic::Ordering::SeqCst)), (0, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

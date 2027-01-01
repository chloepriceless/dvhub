//! Handy entfernen, Rechte ändern und koppeln, wenn das Speichern scheitert (Gesamtreview O2-2, QUER-07): Entziehen gilt
//! sofort und bleibt gültig, Erteilen gilt erst nach dem Speichern.

use dvhub_core::{Ctx, Paths, SystemClock};
use dvhub_mobile::crypto::Signer;
use dvhub_mobile::link_agent::{Connect, Deps, Loopback, MobileLink, lan_socket};
use dvhub_mobile::link_client::{connect_device, pair_device};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-p17-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("dir");
    d
}

fn ctx_with(dir: &std::path::Path, cfg: Value) -> Ctx {
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg;
    Ctx::for_tests(lc, Arc::new(SystemClock), Paths::for_tests(dir))
}

fn echo_loopback(calls: Arc<Mutex<Vec<(String, String, Option<String>, String)>>>) -> Loopback {
    Arc::new(move |m: String, p: String, b: Option<String>, dev: String| {
        calls.lock().expect("l").push((m.clone(), p.clone(), b.clone(), dev.clone()));
        Box::pin(async move {
            if p.starts_with("/api/schedule/automation/config") {
                return Ok((
                    200,
                    json!({ "ok": true, "config": { "enabled": true, "location": { "latitude": 52.1 }, "stages": [1] }, "optimizerEnabled": true, "globalMinSocPct": 10, "plantBattery": {} }),
                ));
            }
            Ok((200, json!({ "m": m, "p": p, "b": b })))
        })
    })
}

fn deps(dir: &std::path::Path, connect: Connect, loopback: Loopback) -> Deps {
    Deps {
        data_dir: dir.to_path_buf(),
        connect,
        loopback,
        network_hosts: Arc::new(Vec::new),
        build_status: Arc::new(|| json!({ "soc": 55, "alarmsActive": 0, "alarmsSeverity": 0, "emergencyStop": false })),
        version: Arc::new(|| Some("1.1.0-test".into())),
    }
}

async fn wait_status(ml: &MobileLink, pred: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..200 {
        let s = ml.status();
        if pred(&s) {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("Zustand nicht erreicht: {}", ml.status());
}

/// Koppeln (Client im Hintergrund, Freigabe wie die Weboberfläche) → Zugangsdaten.
async fn pair(ml: &Arc<MobileLink>, signer: &Signer, connect: Connect, url: Option<String>, perms: Value) -> Value {
    let p = ml.start_pairing(Some("box.local:8080")).expect("start");
    let qr = p["qr"].as_str().expect("qr").to_string();
    assert!(p["qrSvg"].as_str().expect("svg").starts_with("<svg"));
    let token = p["approveToken"].clone();
    let code = Arc::new(Mutex::new(String::new()));
    let code2 = code.clone();
    let s2 = signer.clone();
    let task = tokio::spawn(async move {
        let mut on_wait = move |w: &Value| *code2.lock().expect("c") = w["code"].as_str().unwrap_or("").to_string();
        // Der Kopplungs-Token erreicht das Relay nach `start_pairing` erst einen Augenblick später (in echt scannt der
        // Mensch den Code nach Sekunden): `pairing_not_open` kurz wiederholen.
        let mut last = Err(String::new());
        for _ in 0..20 {
            last = pair_device(&qr, &s2, "Testhandy", "rust", url.as_deref(), &connect, 30_000, &mut on_wait).await;
            if !matches!(&last, Err(e) if e.contains("pairing_not_open")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        last
    });
    let mut st = Value::Null;
    for _ in 0..200 {
        st = ml.status();
        if st["pairing"]["status"] == "scanned" {
            break;
        }
        if task.is_finished() {
            panic!("Client vorzeitig fertig: {:?}", task.await.expect("join"));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(st["pairing"]["status"], "scanned", "{st}");
    // Falscher Freigabe-Schlüssel → abgelehnt.
    assert_eq!(ml.approve_pairing(Some(&perms), None, Some(&json!("falsch"))).expect_err("token"), "approve_token_invalid");
    let r = ml.approve_pairing(Some(&perms), None, Some(&token)).expect("approve");
    assert_eq!(r["device"]["name"], "Testhandy");
    let creds = task.await.expect("join").expect("pair");
    assert_eq!(st["pairing"]["candidate"]["code"].as_str(), Some(code.lock().expect("c").as_str()), "Vergleichscode gleich");
    creds
}

/// Box über einem Datenordner (auch als Neustart über demselben).
async fn box_ueber(dir: &std::path::Path) -> (Arc<MobileLink>, Connect) {
    let ctx = ctx_with(dir, json!({ "httpPort": 8080, "mobileLink": { "enabled": true, "useRelay": false } }));
    let holder: Arc<Mutex<Option<Arc<MobileLink>>>> = Arc::new(Mutex::new(None));
    let h2 = holder.clone();
    let connect: Connect = Arc::new(move |_url: String| {
        let ml = h2.lock().expect("h").clone();
        Box::pin(async move { ml.and_then(|m| m.lan_relay()).map(lan_socket).ok_or_else(|| "off".to_string()) })
    });
    let ml = MobileLink::new(ctx, deps(dir, connect.clone(), echo_loopback(Arc::default())));
    *holder.lock().expect("h") = Some(ml.clone());
    ml.start();
    wait_status(&ml, |s| s["lan"]["online"] == true).await;
    (ml, connect)
}

async fn aufbau(name: &str) -> (std::path::PathBuf, Arc<MobileLink>, Signer, Connect, Value) {
    let dir = tmp(name);
    let (ml, connect) = box_ueber(&dir).await;
    let signer = Signer::generate();
    let creds = pair(&ml, &signer, connect.clone(), Some("mem".into()), json!(["read", "control"])).await;
    (dir, ml, signer, connect, creds)
}

/// Speichern scheitern lassen (steht für volle Platte): die Zwischendatei ist ein Ordner.
fn sperre(dir: &std::path::Path) -> std::path::PathBuf {
    let p = dir.join("mobile-link.json.tmp");
    std::fs::create_dir_all(p.join("x")).expect("sperre");
    p
}

fn geraete_auf_platte(dir: &std::path::Path) -> usize {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("mobile-link.json")).expect("datei")).expect("json");
    v["devices"].as_array().map_or(0, Vec::len)
}

async fn steuern(dev: &dvhub_mobile::link_client::Device) -> Option<u16> {
    dev.request("POST", "/api/ev/override", Some(json!({})), 2000).await.ok().map(|r| r.0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entfernen_wirkt_sofort_und_ueber_den_neustart() {
    let (dir, ml, signer, connect, creds) = aufbau("rm-voll").await;
    let id = creds["devId"].as_str().expect("id").to_string();
    let dev = connect_device(creds.clone(), signer.clone(), Some("mem"), &connect).await.expect("connect");
    assert_eq!(steuern(&dev).await, Some(200));
    let s = sperre(&dir);
    let r = ml.remove_device(&id).expect("entfernen gilt trotz Speicherfehler");
    assert_eq!((&r["ok"], &r["saved"]), (&json!(true), &json!(false)), "{r}");
    assert!(r["detail"].as_str().is_some_and(|d| !d.is_empty()));
    assert_eq!(steuern(&dev).await, None, "Sitzung getrennt");
    assert!(connect_device(creds.clone(), signer.clone(), Some("mem"), &connect).await.is_err(), "kein neuer Aufbau");
    let st = ml.status();
    assert_eq!(st["devices"], json!([]));
    assert_eq!(st["pendingRemovals"], json!([id]), "Anzeige: noch nicht gespeichert");
    assert_eq!(ml.remove_device(&id).expect("zweiter Versuch")["saved"], false, "nicht „unbekannt“");
    assert_eq!(geraete_auf_platte(&dir), 1, "Voraussetzung: nicht gespeichert");

    // Neustart, bevor gespeichert werden konnte.
    ml.stop();
    let (ml2, c2) = box_ueber(&dir).await;
    assert!(connect_device(creds.clone(), signer.clone(), Some("mem"), &c2).await.is_err(), "nach dem Neustart weiter gesperrt");
    assert_eq!(ml2.status()["pendingRemovals"], json!([id]));
    // Platz wieder da: der nächste Versuch speichert.
    std::fs::remove_dir_all(&s).expect("frei");
    assert_eq!(ml2.remove_device(&id).expect("dritter Versuch")["saved"], true);
    assert_eq!(geraete_auf_platte(&dir), 0);
    assert_eq!(ml2.status()["pendingRemovals"], json!([]));
    // Den Merker löscht der Schreiber im Hintergrund.
    let reste = || std::fs::read_dir(&dir).expect("ordner").flatten().map(|e| e.file_name()).collect::<Vec<_>>();
    let t = std::time::Instant::now();
    while reste().len() > 1 && t.elapsed() < std::time::Duration::from_secs(20) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(reste(), ["mobile-link.json"], "keine Reste");
    // Dasselbe Handy lässt sich neu koppeln.
    let neu = pair(&ml2, &signer, c2.clone(), Some("mem".into()), json!(["read"])).await;
    assert!(connect_device(neu, signer, Some("mem"), &c2).await.is_ok());
    ml2.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ohne weiteres Zutun: Die Box wiederholt das Speichern, bis es klappt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speichern_wird_wiederholt() {
    let (dir, ml, _signer, _connect, creds) = aufbau("rm-wdh").await;
    let s = sperre(&dir);
    ml.remove_device(creds["devId"].as_str().expect("id")).expect("entfernen");
    std::fs::remove_dir_all(&s).expect("frei");
    for _ in 0..150 {
        if geraete_auf_platte(&dir) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(geraete_auf_platte(&dir), 0);
    assert_eq!(ml.status()["pendingRemovals"], json!([]));
    ml.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Jemand anderes hat die Datei inzwischen ersetzt (Rückspielen, zweiter Prozess): das Entfernen gilt auch dann.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ersetzte_datei_bringt_das_handy_nicht_zurueck() {
    let (dir, ml, signer, connect, creds) = aufbau("rm-ersetzt").await;
    let p = dir.join("mobile-link.json");
    let t = std::fs::read_to_string(&p).expect("datei");
    std::fs::write(&p, format!("{t}\n")).expect("ersetzen");
    let r = ml.remove_device(creds["devId"].as_str().expect("id")).expect("entfernen");
    assert_eq!(r["saved"], true, "{r}");
    assert_eq!(geraete_auf_platte(&dir), 0);
    // Das Relay im Heimnetz startet nach dem Ersetzen neu. Bis die Box dort wieder angemeldet ist, kann das Handy am Relay
    // hängen („Box offline“), bekommt aber keine Sitzung; danach wird es abgewiesen.
    let frueh = connect_device(creds.clone(), signer.clone(), Some("mem"), &connect).await;
    if let Ok(d) = &frueh {
        assert_eq!(d.ok["boxOnline"], false, "nie eine Sitzung mit der Box");
    }
    wait_status(&ml, |s| s["lan"]["online"] == true).await;
    if let Ok(d) = &frueh {
        assert_eq!(steuern(d).await, None, "auch später kein Zugriff");
    }
    assert!(connect_device(creds, signer, Some("mem"), &connect).await.is_err());
    ml.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rechte_erst_nach_dem_speichern_entzug_sofort() {
    let (dir, ml, signer, connect, creds) = aufbau("up-voll").await;
    let id = creds["devId"].as_str().expect("id").to_string();
    // Entziehen bei vollem Datenträger: gilt sofort, der Fehler wird gemeldet.
    let s = sperre(&dir);
    ml.update_device(&id, None, Some(&json!(["read"]))).expect_err("nicht gespeichert");
    let dev = connect_device(creds.clone(), signer.clone(), Some("mem"), &connect).await.expect("connect");
    assert_eq!(steuern(&dev).await, Some(403), "Steuern ist entzogen");
    std::fs::remove_dir_all(&s).expect("frei");
    ml.update_device(&id, None, Some(&json!(["read"]))).expect("gespeichert");
    // Erteilen bei vollem Datenträger: gilt nicht.
    let dev = connect_device(creds.clone(), signer.clone(), Some("mem"), &connect).await.expect("connect");
    let s = sperre(&dir);
    ml.update_device(&id, None, Some(&json!(["read", "control"]))).expect_err("nicht gespeichert");
    assert_eq!(steuern(&dev).await, Some(403), "nicht erteilt");
    assert_eq!(ml.status()["devices"][0]["perms"], json!(["read"]));
    std::fs::remove_dir_all(&s).expect("frei");
    ml.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Beschädigt oder von einer neueren Version: Die Datei bleibt unverändert, die Sperre hält trotzdem.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unlesbare_datei_wird_beim_entfernen_nicht_ueberschrieben() {
    for (n, kaputt) in [("rm-neuer", true), ("rm-abgeschnitten", false)] {
        let (dir, ml, signer, connect, creds) = aufbau(n).await;
        let id = creds["devId"].as_str().expect("id").to_string();
        let p = dir.join("mobile-link.json");
        let gut = std::fs::read_to_string(&p).expect("datei");
        let schlecht = if kaputt { gut.replacen("\"v\": 1", "\"v\": 2", 1) } else { gut[..gut.len() / 2].to_string() };
        assert_ne!(schlecht, gut);
        std::fs::write(&p, &schlecht).expect("ersetzen");
        for _ in 0..2 {
            let r = ml.remove_device(&id).expect("entfernen gilt");
            assert!(std::fs::read_to_string(&p).expect("datei") == schlecht, "Datei unverändert");
            assert_eq!((&r["saved"], &r["survivesRestart"]), (&json!(false), &json!(true)), "{r}");
            assert!(r["detail"].as_str().is_some_and(|d| d.contains("nicht lesbar")), "{r}");
        }
        assert!(connect_device(creds.clone(), signer.clone(), Some("mem"), &connect).await.is_err());
        ml.stop();
        // Neustart mit der wiederhergestellten Datei: Das Handy bleibt gesperrt und wird jetzt ausgetragen.
        std::fs::write(&p, &gut).expect("wiederherstellen");
        let (ml2, c2) = box_ueber(&dir).await;
        assert!(connect_device(creds, signer, Some("mem"), &c2).await.is_err(), "Sperre hält");
        assert_eq!((geraete_auf_platte(&dir), &ml2.status()["pendingRemovals"]), (0, &json!([])));
        ml2.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

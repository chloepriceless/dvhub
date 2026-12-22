//! LG-ESS-HTTPS-Client gegen das simulierte Gerät (`lgess::sim`, TLS auf 127.0.0.1, selbstsigniertes Zertifikat).
#![allow(clippy::unwrap_used)]

use dvhub_io::lgess::client::{BattSettings, ErrorKind, LgEssClient, LgEssConfig, Secret};
use dvhub_io::lgess::pin::PinStore;
use dvhub_io::lgess::sim::{self, Expiry, SimState};
use serde_json::json;
use std::time::Duration;

const PW: &str = "example-lg-pw-0a1b";

fn cfg(port: u16, pin: Option<String>, store: Option<PinStore>) -> LgEssConfig {
    LgEssConfig { host: "127.0.0.1".into(), port, password: Secret::new(PW), timeout: Duration::from_millis(1500), pin, pin_store: store }
}

fn tmp_store(name: &str) -> PinStore {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("lgess-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    PinStore::new(dir.join("lgess_tls_pins.json"))
}

#[tokio::test]
async fn anmelden_einstellungen_und_firmware_lesen() {
    let s = sim::start(SimState::default()).await.unwrap();
    let c = LgEssClient::new(cfg(s.addr.port(), None, None));
    let b = c.read_batt().await.unwrap();
    assert_eq!(b, BattSettings { backup_mode: true, backup_soc: 20, auto_charge: false });
    let si = c.read_system_info().await.unwrap();
    assert_eq!(si.pms_version.as_deref(), Some("10.05.7437"));
    assert_eq!(si.firmware_patch(), Some(7437));
    assert_eq!(s.lock().logins, 1, "Sitzung wird wiederverwendet");
    assert!(!format!("{:?}", cfg(1, None, None)).contains(PW), "Passwort nie in Debug");
}

#[tokio::test]
async fn abgelaufene_sitzung_meldet_neu_an_beide_arten() {
    for exp in [Expiry::Status405, Expiry::Body] {
        let s = sim::start(SimState { expiry: exp, ..SimState::default() }).await.unwrap();
        let c = LgEssClient::new(cfg(s.addr.port(), None, None));
        c.read_batt().await.unwrap();
        s.lock().expire_next = true;
        let b = c.read_batt().await.unwrap();
        assert_eq!(b.backup_soc, 20, "{exp:?}");
        assert_eq!(s.lock().logins, 2, "{exp:?}");
        // Ein Schreibbefehl, den das Gerät wegen der Sitzung abweist, wird NICHT im selben Aufruf wiederholt (jeder PUT geht
        // einzeln durchs Tor, Codex 205a31b4 P1): Fehler „nicht gesendet“, der nächste Aufruf meldet vorher neu an.
        s.lock().expire_next = true;
        let e = c.set_batt(&BattSettings { backup_mode: true, backup_soc: 100, auto_charge: false }).await.unwrap_err();
        assert_eq!((e.kind, e.maybe_sent), (ErrorKind::Auth, false), "{exp:?} {e:?}");
        let puts = s.lock().requests.iter().filter(|(m, p)| m == "PUT" && p == "/v1/user/setting/batt").count();
        assert_eq!(puts, 1, "kein zweiter PUT im selben Aufruf");
        assert!(s.lock().sets.is_empty());
        c.ensure_session().await.unwrap();
        c.set_batt_once(&BattSettings { backup_mode: true, backup_soc: 100, auto_charge: false }).await.unwrap();
        assert_eq!(s.lock().sets.len(), 1, "angewendet genau einmal");
        assert_eq!(s.lock().backup_soc, 100);
    }
}

#[tokio::test]
async fn schreiben_genau_die_drei_felder_als_text() {
    let s = sim::start(SimState::default()).await.unwrap();
    let c = LgEssClient::new(cfg(s.addr.port(), None, None));
    c.set_batt(&BattSettings { backup_mode: true, backup_soc: 95, auto_charge: true }).await.unwrap();
    assert_eq!(s.lock().sets, vec![json!({"backupmode": "on", "backup_soc": "95", "autocharge": "1"})]);
    let st = s.lock().clone();
    assert_eq!((st.backup_mode, st.backup_soc, st.auto_charge), (true, 95, true));
    c.set_batt(&BattSettings { backup_mode: false, backup_soc: 0, auto_charge: false }).await.unwrap();
    assert_eq!(s.lock().sets[1], json!({"backupmode": "off", "backup_soc": "0", "autocharge": "0"}));
    let e = c.set_batt(&BattSettings { backup_mode: true, backup_soc: 101, auto_charge: false }).await.unwrap_err();
    assert_eq!((e.kind, e.maybe_sent), (ErrorKind::Protocol, false), "SoC über 100 geht nicht hinaus");
    assert_eq!(s.lock().sets.len(), 2);
}

#[tokio::test]
async fn ablehnung_des_geraets_ist_ein_geraetefehler() {
    let s = sim::start(SimState { reject_set: true, ..SimState::default() }).await.unwrap();
    let c = LgEssClient::new(cfg(s.addr.port(), None, None));
    let e = c.set_batt(&BattSettings { backup_mode: true, backup_soc: 95, auto_charge: true }).await.unwrap_err();
    assert_eq!((e.kind, e.maybe_sent), (ErrorKind::Device, true), "{e:?}");
}

#[tokio::test]
async fn falsches_passwort_ohne_wert_im_text() {
    let s = sim::start(SimState { password: "anders".into(), ..SimState::default() }).await.unwrap();
    let c = LgEssClient::new(cfg(s.addr.port(), None, None));
    let e = c.read_batt().await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Auth);
    assert!(!e.msg.contains(PW) && !e.msg.contains("anders"), "{}", e.msg);
}

#[tokio::test]
async fn alte_firmware_ohne_backup_felder_ist_unlesbar() {
    let s = sim::start(SimState { old_batt_fields: true, ..SimState::default() }).await.unwrap();
    let c = LgEssClient::new(cfg(s.addr.port(), None, None));
    let e = c.read_batt().await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Protocol);
    assert!(e.msg.contains("backup_setting"), "{}", e.msg);
}

#[tokio::test]
async fn zertifikat_beim_ersten_kontakt_gemerkt_danach_geprueft() {
    let s = sim::start(SimState::default()).await.unwrap();
    let store = tmp_store("tofu");
    let key = format!("127.0.0.1:{}", s.addr.port());
    let c = LgEssClient::new(cfg(s.addr.port(), None, Some(store.clone())));
    c.read_batt().await.unwrap();
    assert_eq!(store.get(&key).unwrap().as_deref(), Some(sim::cert_fingerprint(0).as_str()), "erster Kontakt: gemerkt");
    // Das Gerät zeigt jetzt ein anderes Zertifikat (z. B. jemand dazwischen): kein HTTP geht mehr hinaus.
    s.lock().cert = 1;
    let before = s.lock().requests.len();
    let c2 = LgEssClient::new(cfg(s.addr.port(), None, Some(store.clone())));
    let e = c2.read_batt().await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::CertMismatch, "{e:?}");
    assert!(e.msg.contains(&sim::cert_fingerprint(1)) && !e.msg.contains(PW), "{}", e.msg);
    let e = c2.set_batt(&BattSettings { backup_mode: true, backup_soc: 95, auto_charge: true }).await.unwrap_err();
    assert_eq!((e.kind, e.maybe_sent), (ErrorKind::CertMismatch, false));
    assert_eq!(s.lock().requests.len(), before, "nach der Abweichung keine Anfrage (auch keine Anmeldung)");
    assert_eq!(store.get(&key).unwrap().as_deref(), Some(sim::cert_fingerprint(0).as_str()), "gemerkter Abdruck bleibt");
    // Vorgabe aus der Config gilt vor der Ablage.
    let c3 = LgEssClient::new(cfg(s.addr.port(), Some(sim::cert_fingerprint(1)), Some(store)));
    c3.read_batt().await.unwrap();
}

#[tokio::test]
async fn nicht_erreichbar_heisst_nichts_gesendet() {
    // Belegt, aber ohne `listen`: die Verbindung wird abgelehnt, und kein Testserver nebenan bekommt den Port.
    let belegt = tokio::net::TcpSocket::new_v4().unwrap();
    belegt.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = belegt.local_addr().unwrap().port();
    let c = LgEssClient::new(cfg(port, None, None));
    let e = c.set_batt(&BattSettings { backup_mode: true, backup_soc: 95, auto_charge: true }).await.unwrap_err();
    assert_eq!((e.kind, e.maybe_sent), (ErrorKind::Connect, false));
}

#[tokio::test]
async fn nur_ausdrueckliches_success_gilt_als_angenommen() {
    // Auch ein unbekannter Status („pending“) ist kein sicheres „abgelehnt“ (Codex f71b0f32 P1).
    for reply in [r#"{"error":"busy"}"#, r#"{"status":false}"#, "null", "{}", r#"{"status":"pending"}"#] {
        let s = sim::start(SimState { set_reply: Some(reply.into()), ..SimState::default() }).await.unwrap();
        let c = LgEssClient::new(cfg(s.addr.port(), None, None));
        let e = c.set_batt(&BattSettings { backup_mode: true, backup_soc: 95, auto_charge: true }).await.unwrap_err();
        assert!(e.maybe_sent, "{reply}: Ausgang unbekannt, nicht „nicht gesendet“");
        assert_ne!(e.kind, ErrorKind::Device, "{reply}: nur eine eindeutige Ablehnung ist „abgelehnt“ (sonst gilt sie als wirkungslos)");
    }
}

#[tokio::test]
async fn unlesbare_zertifikatsablage_sperrt_statt_neu_zu_lernen() {
    let s = sim::start(SimState::default()).await.unwrap();
    let store = tmp_store("kaputt");
    std::fs::create_dir_all(store.file.parent().unwrap()).unwrap();
    for inhalt in ["{kaputt", r#"{"pins": 5}"#, r#"[1,2]"#] {
        std::fs::write(&store.file, inhalt).unwrap();
        let c = LgEssClient::new(cfg(s.addr.port(), None, Some(store.clone())));
        let e = c.read_batt().await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::CertMismatch, "{inhalt}: {e:?}");
        assert!(!e.maybe_sent);
        assert_eq!(std::fs::read_to_string(&store.file).unwrap(), inhalt, "Ablage bleibt unangetastet");
    }
    assert_eq!(s.lock().connections, 0, "keine Verbindung, kein Passwort hinaus");
    // Fehlende Datei = erster Kontakt (gewollt).
    std::fs::remove_file(&store.file).unwrap();
    LgEssClient::new(cfg(s.addr.port(), None, Some(store.clone()))).read_batt().await.unwrap();
}

/// Antworten des Geräts können Schlüssel oder Zugangsdaten zurückspiegeln: kein Gerätetext in Fehlermeldungen.
#[tokio::test]
async fn kein_geraetetext_in_fehlermeldungen() {
    for reply in [r#"{"echo":"example-geheim"}"#, r#"{"status":"example-geheim"}"#] {
        let s = sim::start(SimState { set_reply: Some(reply.into()), ..SimState::default() }).await.unwrap();
        let c = LgEssClient::new(cfg(s.addr.port(), None, None));
        let e = c.set_batt(&BattSettings { backup_mode: true, backup_soc: 95, auto_charge: true }).await.unwrap_err();
        assert!(!e.msg.contains("geheim"), "{}", e.msg);
    }
}

/// Das gelernte Zertifikat muss gespeichert sein, bevor das Passwort hinausgeht – auch beim zweiten Versuch.
#[tokio::test]
async fn zertifikat_nicht_speicherbar_heisst_keine_anmeldung() {
    let s = sim::start(SimState::default()).await.unwrap();
    let store = tmp_store("voll");
    let dir = store.file.parent().unwrap().to_path_buf();
    // Ein leerer Ordner an der Stelle der Hilfsdatei: Lesen heißt „fehlt“, Schreiben scheitert.
    std::fs::create_dir_all(dir.join("lgess_tls_pins.json.tmp")).unwrap();
    let c = LgEssClient::new(cfg(s.addr.port(), None, Some(store)));
    for _ in 0..2 {
        let e = c.read_batt().await.unwrap_err();
        assert!(!e.maybe_sent, "{e:?}");
    }
    assert!(s.lock().requests.is_empty(), "{:?}", s.lock().requests);
}

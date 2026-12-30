//! Verspätete Antworten, abgebrochene Anfragen, Schreibfehler beim Entfernen.
//! Nur Attrappen (127.0.0.1 nicht einmal nötig: das Netz ist ein Trait), temporäres Verzeichnis.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::license::{LicenseHttp, LicenseOptions, LicenseService, TransportError};
use dvhub_ops::notifications::{OutPost, Poster};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

const VALID: &str = r#"{ "meta": { "valid": true, "code": "VALID" }, "data": { "id": "lic-1", "attributes": {} } }"#;

/// Antwortet erst, wenn der Test das Tor öffnet (wenn `gate` an ist).
struct Http {
    gate: Mutex<bool>,
    open: Notify,
    started: Notify,
    calls: AtomicUsize,
    /// Feste Antwort statt `VALID` (`None` in der Antwort = Netz aus).
    answer: Mutex<Option<Option<&'static str>>>,
    /// Antwort des Bindungs-Dienstes (sonst wie `answer`).
    bind: Mutex<Option<(u16, &'static str)>>,
}
#[async_trait]
impl LicenseHttp for Http {
    async fn post(&self, u: &str, _ct: &str, _b: String, _nr: bool) -> Result<(u16, String), TransportError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let gated = *self.gate.lock().unwrap();
        if gated {
            self.started.notify_one();
            self.open.notified().await;
        }
        if u.starts_with("https://proxy.test/")
            && let Some((code, body)) = *self.bind.lock().unwrap()
        {
            return Ok((code, body.to_string()));
        }
        match *self.answer.lock().unwrap() {
            Some(None) => Err(TransportError { message: "offline".into(), retryable: false }),
            Some(Some(a)) => Ok((200, a.to_string())),
            None => Ok((200, VALID.to_string())),
        }
    }
}
struct NoPost;
#[async_trait]
impl Poster for NoPost {
    async fn post(&self, _p: OutPost) -> Result<(u16, String), String> {
        Err("nein".into())
    }
}

fn setup(tag: &str) -> (Arc<LicenseService>, Arc<Http>, std::path::PathBuf) {
    setup_key(tag, None)
}

fn setup_key(tag: &str, account_public_key: Option<String>) -> (Arc<LicenseService>, Arc<Http>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("dvhub-betrieb-lic-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = json!({ "licensing": { "keygenAccount": "acct" } });
    let mut l = dvhub_core::empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(1_796_724_000_000)), Paths::for_tests(&dir));
    let http = Arc::new(Http {
        gate: Mutex::new(false),
        open: Notify::new(),
        started: Notify::new(),
        calls: AtomicUsize::new(0),
        answer: Mutex::new(None),
        bind: Mutex::new(None),
    });
    let opts = LicenseOptions {
        account_public_key,
        activation_proxy_url: "https://proxy.test/x".into(),
        keygen_base: "https://license.test".into(),
        retry_delay: Duration::ZERO,
        base_dir: dir.clone(),
    };
    let svc = LicenseService::new(ctx, http.clone(), Arc::new(NoPost), opts);
    svc.load_state_from_disk();
    (svc, http, dir)
}

fn status(svc: &LicenseService) -> Value {
    svc.get_state()["status"].clone()
}

/// Die Antwort einer Prüfung, die vor dem Entfernen begann, darf den Schlüssel nicht zurückbringen.
#[tokio::test]
async fn verspaetete_pruefung_bringt_entfernte_lizenz_nicht_zurueck() {
    let (svc, http, dir) = setup("stale");
    assert_eq!(svc.activate_license("DVHB-AAAA-BBBB-CCCC").await["ok"], json!(true));
    *http.gate.lock().unwrap() = true;
    let s2 = svc.clone();
    let task = tokio::spawn(async move { s2.revalidate_license().await });
    http.started.notified().await;
    assert_eq!(svc.remove_license()["status"], json!("none"));
    http.open.notify_one();
    let r = task.await.unwrap();
    assert_eq!(r["ok"], json!(false), "verspätete Antwort muss verworfen werden: {r}");
    assert_eq!(status(&svc), json!("none"));
    let disk = std::fs::read_to_string(dir.join("license_state.json")).unwrap();
    assert!(!disk.contains("DVHB-AAAA"), "Schlüssel darf nicht zurück auf die Platte: {disk}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Wird die Anfrage mitten im Netzaufruf verworfen, muss die Rückruf-Sperre trotzdem frei werden.
#[tokio::test]
async fn abgebrochene_anfrage_gibt_die_rueckrufe_wieder_frei() {
    let (svc, http, dir) = setup("abort");
    let seen = Arc::new(Mutex::new(Vec::<bool>::new()));
    let s = seen.clone();
    svc.on_pro_active_change(Arc::new(move |a| s.lock().unwrap().push(a)));
    *http.gate.lock().unwrap() = true;
    let s2 = svc.clone();
    let task = tokio::spawn(async move { s2.activate_license("DVHB-AAAA-BBBB-CCCC").await });
    http.started.notified().await;
    task.abort();
    let _ = task.await;
    *http.gate.lock().unwrap() = false;
    assert_eq!(svc.activate_license("DVHB-AAAA-BBBB-CCCC").await["ok"], json!(true));
    assert_eq!(*seen.lock().unwrap(), vec![true], "Pro-Wechsel muss gemeldet werden, die Sperre darf nicht hängen");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Lässt sich die Lizenzdatei nicht ersetzen, meldet das Entfernen einen Fehler und der Zustand bleibt
/// wie auf der Platte (sonst käme die Lizenz beim Start zurück).
#[tokio::test]
async fn entfernen_meldet_schreibfehler() {
    let (svc, _http, dir) = setup("persist");
    assert_eq!(svc.activate_license("DVHB-AAAA-BBBB-CCCC").await["ok"], json!(true));
    std::fs::remove_file(dir.join("license_state.json")).unwrap();
    std::fs::create_dir(dir.join("license_state.json")).unwrap();
    let r = svc.remove_license();
    assert_eq!(r, json!({ "ok": false, "error": "license_persist_failed" }));
    assert_eq!(status(&svc), json!("active"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `DVHUB_LICENSE_KEY`: einmal übernehmen, danach gilt die Oberfläche, bis ein anderer Schlüssel kommt.
#[tokio::test]
async fn schluessel_aus_der_umgebung() {
    use dvhub_ops::license_env::{Step, apply};
    const INVALID: &str = r#"{ "meta": { "valid": false, "code": "NOT_FOUND" }, "data": null }"#;
    let key = |svc: &LicenseService| svc.raw_state_for_test()["license_key"].clone();
    let (svc, http, dir) = setup("env");
    let set = |a| *http.answer.lock().unwrap() = a;
    // Ohne Netz: nichts übernommen, später noch einmal.
    set(Some(None));
    assert_eq!(apply(&svc, "DVHB-PORT-AL01").await, Step::Retry);
    assert_eq!(status(&svc), json!("none"));
    set(None);
    assert_eq!(apply(&svc, " DVHB-PORT-AL01\n").await, Step::Done);
    assert_eq!((status(&svc), key(&svc)), (json!("active"), json!("DVHB-PORT-AL01")));
    let m = std::fs::read_to_string(dir.join("license_env.json")).unwrap();
    assert!(!m.contains("PORT"), "Schlüssel steht nicht im Merker: {m}");
    // Neustart fragt nicht noch einmal; in der Oberfläche entfernt bleibt entfernt.
    let n = http.calls.load(Ordering::SeqCst);
    svc.remove_license();
    assert_eq!(apply(&svc, "DVHB-PORT-AL01").await, Step::Done);
    assert_eq!((status(&svc), http.calls.load(Ordering::SeqCst)), (json!("none"), n));
    // In der Oberfläche eingetragen, Portal mit Tippfehler: die gültige Lizenz bleibt.
    assert_eq!(svc.activate_license("DVHB-HAND").await["ok"], json!(true));
    set(Some(Some(INVALID)));
    assert_eq!(apply(&svc, "DVHB-TIPPFEHLER").await, Step::Rejected);
    assert_eq!((status(&svc), key(&svc)), (json!("active"), json!("DVHB-HAND")));
    // Neuer gültiger Schlüssel im Portal ersetzt sie.
    set(None);
    assert_eq!(apply(&svc, "DVHB-PORT-AL02").await, Step::Done);
    assert_eq!(key(&svc), json!("DVHB-PORT-AL02"));
    // Ohne gültige Lizenz zeigt die Oberfläche den abgelehnten Schlüssel als ungültig.
    svc.remove_license();
    set(Some(Some(INVALID)));
    assert_eq!(apply(&svc, "DVHB-FALSCH").await, Step::Done);
    assert_eq!(status(&svc), json!("invalid"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Gültiger Schlüssel im Portal, der schon an ein anderes Gerät gebunden ist.
#[tokio::test]
async fn anderswo_gebundener_schluessel_verdraengt_keine_gueltige_lizenz() {
    use dvhub_ops::license_env::{Step, apply};
    let key = |svc: &LicenseService| svc.raw_state_for_test()["license_key"].clone();
    let (svc, http, dir) = setup_key("env-bind", Some("00".repeat(32)));
    std::fs::write(dir.join("appliance-id"), "0b3f6c1e-1111-4222-8333-444455556666\n").unwrap();
    assert_eq!(svc.activate_license("DVHB-HAND").await["ok"], json!(true));
    let before = svc.raw_state_for_test();
    assert_eq!(before["bind_block"], Value::Null);
    *http.answer.lock().unwrap() =
        Some(Some(r#"{ "meta": { "valid": true, "code": "VALID" }, "data": { "id": "lic-2", "attributes": {} } }"#));
    *http.bind.lock().unwrap() = Some((409, r#"{ "code": "machine_slot_taken", "boundFingerprint": "ffffffffffff" }"#));
    let calls = http.calls.load(Ordering::SeqCst);
    assert_eq!(apply(&svc, "DVHB-PORT-FREMD").await, Step::Rejected);
    assert_eq!(http.calls.load(Ordering::SeqCst), calls + 2, "geprüft und Bindung versucht");
    assert_eq!((status(&svc), key(&svc)), (json!("active"), json!("DVHB-HAND")));
    let after = svc.raw_state_for_test();
    assert_eq!((&after["license_id"], &after["bind_block"]), (&before["license_id"], &Value::Null));
    assert!(!dir.join("license_env.json").exists(), "nicht als übernommen vermerkt");
    let _ = std::fs::remove_dir_all(&dir);
}

const LIC2: &str = r#"{ "meta": { "valid": true, "code": "VALID" }, "data": { "id": "lic-2", "attributes": {} } }"#;

/// Die vorige Lizenz bleibt auf der Platte, bis die Bindung des neuen Schlüssels feststeht.
#[tokio::test]
async fn vorige_lizenz_bleibt_bis_die_bindung_feststeht() {
    use dvhub_ops::license_env::{Step, apply};
    let key = |svc: &LicenseService| svc.raw_state_for_test()["license_key"].clone();
    let (svc, http, dir) = setup_key("env-offen", Some("00".repeat(32)));
    std::fs::write(dir.join("appliance-id"), "0b3f6c1e-1111-4222-8333-444455556666\n").unwrap();
    assert_eq!(svc.activate_license("DVHB-HAND").await["ok"], json!(true));
    let disk = || std::fs::read_to_string(dir.join("license_state.json")).unwrap();
    *http.answer.lock().unwrap() = Some(Some(LIC2));
    // Bindungs-Dienst gestört: alte Lizenz gilt weiter, später noch einmal.
    *http.bind.lock().unwrap() = Some((503, "{}"));
    assert_eq!(apply(&svc, "DVHB-NEU").await, Step::Retry);
    assert_eq!((status(&svc), key(&svc)), (json!("active"), json!("DVHB-HAND")));
    assert!(disk().contains("DVHB-HAND") && !dir.join("license_env.json").exists());
    // Abbruch mitten in der Bindung (Neustart): auf der Platte steht nie der ungebundene Schlüssel.
    *http.gate.lock().unwrap() = true;
    let s2 = svc.clone();
    let task = tokio::spawn(async move { apply(&s2, "DVHB-NEU").await });
    http.started.notified().await;
    http.open.notify_one();
    http.started.notified().await;
    assert!(disk().contains("DVHB-HAND"), "während der Bindung: {}", disk());
    task.abort();
    let _ = task.await;
    assert_eq!(key(&svc), json!("DVHB-HAND"));
    // Danach schreibt der Dienst wieder normal.
    *http.gate.lock().unwrap() = false;
    svc.remove_license();
    assert!(!disk().contains("DVHB-"), "{}", disk());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ohne gespeicherte Lizenz kein Merker, sonst fehlt der Schlüssel nach dem Neustart für immer.
#[tokio::test]
async fn merker_erst_nach_gespeicherter_lizenz() {
    use dvhub_ops::license_env::{Step, apply};
    let (svc, _http, dir) = setup("env-platte");
    let f = dir.join("license_state.json");
    let _ = std::fs::remove_file(&f);
    std::fs::create_dir(&f).unwrap();
    assert_eq!(apply(&svc, "DVHB-PORT").await, Step::Retry);
    assert!(!dir.join("license_env.json").exists());
    std::fs::remove_dir(&f).unwrap();
    assert_eq!(apply(&svc, "DVHB-PORT").await, Step::Done);
    assert!(std::fs::read_to_string(&f).unwrap().contains("DVHB-PORT") && dir.join("license_env.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Eine Prüfung, die während einer Aktivierung begann, bringt den alten Schlüssel nicht zurück.
#[tokio::test]
async fn pruefung_waehrend_der_aktivierung_bringt_alten_schluessel_nicht_zurueck() {
    let (svc, http, dir) = setup("wettlauf");
    assert_eq!(svc.activate_license("DVHB-ALT").await["ok"], json!(true));
    *http.gate.lock().unwrap() = true;
    let s1 = svc.clone();
    let neu = tokio::spawn(async move { s1.activate_license("DVHB-NEU").await });
    http.started.notified().await;
    let s2 = svc.clone();
    let alt = tokio::spawn(async move { s2.revalidate_license().await });
    http.started.notified().await;
    *http.gate.lock().unwrap() = false;
    http.open.notify_one();
    assert_eq!(neu.await.unwrap()["ok"], json!(true));
    http.open.notify_one();
    assert_eq!(alt.await.unwrap()["error"], json!("license_changed"));
    assert_eq!(svc.raw_state_for_test()["license_key"], json!("DVHB-NEU"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Wird ein Schlüssel aus der Umgebung verworfen und die alte Lizenz zurückgeholt, darf eine Prüfung, die den
/// verworfenen Schlüssel schon gelesen hat, ihn nicht wieder einsetzen und speichern.
#[tokio::test]
async fn pruefung_des_verworfenen_schluessels_ersetzt_die_zurueckgeholte_lizenz_nicht() {
    use dvhub_ops::license_env::{Step, apply};
    let key = |svc: &LicenseService| svc.raw_state_for_test()["license_key"].clone();
    let (svc, http, dir) = setup_key("env-verworfen", Some("00".repeat(32)));
    std::fs::write(dir.join("appliance-id"), "0b3f6c1e-1111-4222-8333-444455556666\n").unwrap();
    assert_eq!(svc.activate_license("DVHB-HAND").await["ok"], json!(true));
    *http.answer.lock().unwrap() = Some(Some(LIC2));
    *http.bind.lock().unwrap() = Some((503, "{}"));
    *http.gate.lock().unwrap() = true;
    let s1 = svc.clone();
    let env = tokio::spawn(async move { apply(&s1, "DVHB-NEU").await });
    http.started.notified().await; // Prüfung des neuen Schlüssels
    http.open.notify_one();
    http.started.notified().await; // Bindung wartet
    let s2 = svc.clone();
    let pruef = tokio::spawn(async move { s2.revalidate_license().await }); // liest den neuen Schlüssel
    http.started.notified().await;
    http.open.notify_one(); // Bindung scheitert, alte Lizenz kommt zurück
    assert_eq!(env.await.unwrap(), Step::Retry);
    assert_eq!(key(&svc), json!("DVHB-HAND"));
    *http.gate.lock().unwrap() = false;
    http.open.notify_one(); // verspätete Antwort für den verworfenen Schlüssel
    let r = pruef.await.unwrap();
    assert_eq!(r["error"], json!("license_changed"), "{r}");
    assert_eq!(key(&svc), json!("DVHB-HAND"));
    let disk = std::fs::read_to_string(dir.join("license_state.json")).unwrap();
    assert!(disk.contains("DVHB-HAND") && !disk.contains("DVHB-NEU"), "{disk}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Der Regeltakt fragt die Lizenz in jedem Durchgang. Hängt die Karte beim Speichern der Lizenz, bekommt er trotzdem Antwort, und der
/// abgebrochene Stand landet auch später nicht auf der Platte.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn haengende_karte_haelt_die_lizenzabfrage_nicht_fest() {
    use dvhub_core::ports::LicenseView;
    let (svc, _http, dir) = setup("karte");
    let (file, tmp) = (dir.join("license_state.json"), dir.join("license_state.json.tmp"));
    let alt = br#"{"status":"none","merkmal":"alt"}"#.to_vec();
    std::fs::write(&file, &alt).unwrap();
    svc.load_state_from_disk();
    assert!(std::process::Command::new("mkfifo").arg(&tmp).status().unwrap().success());
    let fifo = tmp.clone();
    let frei = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(6));
        std::mem::forget(std::fs::OpenOptions::new().read(true).write(true).open(&fifo).unwrap());
        std::fs::remove_file(&fifo).unwrap();
    });
    let s = svc.clone();
    let entfernen = tokio::spawn(async move { s.remove_license() });
    std::thread::sleep(Duration::from_millis(200));
    let t = std::time::Instant::now();
    let _ = svc.status();
    assert!(t.elapsed() < Duration::from_secs(3), "Lizenzabfrage nach {:?}", t.elapsed());
    let _ = entfernen.await.unwrap();
    frei.join().unwrap();
    assert!(dvhub_core::durable::settle(Duration::from_secs(10)));
    assert_eq!(std::fs::read(&file).unwrap(), alt, "nicht gespeichert heißt: der alte Stand bleibt");
}

/// Eine langsame Karte (über 2 s) darf eine angenommene Lizenz nicht verlieren: Sie gilt schon und muss auch auf die Platte.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn langsame_karte_verliert_die_neue_lizenz_nicht() {
    let (svc, _http, dir) = setup("langsam");
    let (file, tmp) = (dir.join("license_state.json"), dir.join("license_state.json.tmp"));
    let _ = std::fs::remove_file(&tmp);
    assert!(std::process::Command::new("mkfifo").arg(&tmp).status().unwrap().success());
    let frei = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(5));
        std::mem::forget(std::fs::OpenOptions::new().read(true).write(true).open(&tmp).unwrap());
        std::fs::remove_file(&tmp).unwrap();
    });
    let r = svc.activate_license("DVHB-AAAA-BBBB-CCCC").await;
    assert_eq!(r["ok"], json!(true), "{r}");
    frei.join().unwrap();
    assert!(dvhub_core::durable::settle(Duration::from_secs(10)));
    let disk = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(disk.contains("DVHB-AAAA-BBBB-CCCC"), "Schlüssel fehlt auf der Platte: {disk}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Gemessen war mehr PV, als die alte Lizenz erlaubt. Mit der größeren Lizenz gilt Pro sofort wieder, nicht erst nach der nächsten
/// Tagesprüfung. Dieselbe kleine Lizenz noch einmal einzutragen hebt die Sperre nicht auf.
#[tokio::test]
async fn groessere_lizenz_hebt_die_sperre_sofort_auf() {
    const KLEIN: &str = r#"{ "meta": { "valid": true, "code": "VALID" },
        "data": { "id": "lic-1", "attributes": { "metadata": { "maxKwp": 10 } } } }"#;
    const KLEIN_NACH_DER_FRIST: &str = r#"{ "meta": { "valid": true, "code": "VALID", "ts": "2027-01-20T00:00:00.000Z" },
        "data": { "id": "lic-1", "attributes": { "metadata": { "maxKwp": 10 } } } }"#;
    const GROSS: &str = r#"{ "meta": { "valid": true, "code": "VALID", "ts": "2027-01-20T00:01:00.000Z" },
        "data": { "id": "lic-2", "attributes": { "metadata": { "maxKwp": 30 } } } }"#;
    const OHNE_GRENZE: &str = r#"{ "meta": { "valid": true, "code": "VALID", "ts": "2027-01-20T00:01:00.000Z" },
        "data": { "id": "lic-3", "attributes": {} } }"#;
    for (i, neu) in [GROSS, OHNE_GRENZE].into_iter().enumerate() {
        let (svc, http, dir) = setup(&format!("groesser{i}"));
        let antwort = |a: &'static str| *http.answer.lock().unwrap() = Some(Some(a));
        antwort(KLEIN);
        assert_eq!(svc.activate_license("DVHB-KLEIN").await["ok"], json!(true));
        assert_eq!(svc.update_plant_exceeds_license(20_000.0)["plantExceedsLicense"], json!(true));
        assert!(svc.is_pro_active(), "14 Tage Frist");
        antwort(KLEIN_NACH_DER_FRIST);
        svc.revalidate_license().await;
        assert!(!svc.is_pro_active(), "Frist vorbei");
        svc.activate_license("DVHB-KLEIN").await;
        assert!(!svc.is_pro_active(), "dieselbe Lizenz ändert nichts");
        antwort(neu);
        assert_eq!(svc.activate_license("DVHB-NEU").await["ok"], json!(true));
        assert!(svc.is_pro_active(), "Fall {i}");
        assert_eq!(svc.get_state()["plant_exceeds_grace_until"], json!(null), "Fall {i}");
        // Reicht die Größe am Ende doch nicht (Lizenzdatei kleiner als die Online-Angabe), beginnt keine neue Frist.
        svc.update_plant_exceeds_license(60_000.0);
        assert_eq!(svc.is_pro_active(), i == 1, "Fall {i}: abgelaufene Frist bleibt abgelaufen");
        svc.update_plant_exceeds_license(5_000.0);
        svc.update_plant_exceeds_license(60_000.0);
        assert!(svc.is_pro_active(), "Fall {i}: nach einer Tagesprüfung mit passender Größe zählt die Frist neu");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

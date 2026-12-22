//! Falsche Antworten des Lizenzservers und Tippfehler (Gesamtreview O1-4, O1-6). Nur Attrappen, kein Netz.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE};
use dvhub_core::{Clock, Ctx, FakeClock, Paths};
use dvhub_ops::license::{LicenseHttp, LicenseOptions, LicenseService, TransportError};
use dvhub_ops::notifications::{OutPost, Poster};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const T0: i64 = 1_796_724_000_000;
const TAG: i64 = 86_400_000;
const VALID: &str = r#"{"meta":{"valid":true,"code":"VALID"},"data":{"id":"lic-1","attributes":{}}}"#;

struct Http(Mutex<Option<(u16, String)>>, std::sync::atomic::AtomicUsize);
#[async_trait]
impl LicenseHttp for Http {
    async fn post(&self, _u: &str, _c: &str, _b: String, _n: bool) -> Result<(u16, String), TransportError> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0.lock().unwrap().clone().ok_or(TransportError { message: "aus".into(), retryable: false })
    }
}
struct NoPost;
#[async_trait]
impl Poster for NoPost {
    async fn post(&self, _p: OutPost) -> Result<(u16, String), String> {
        Err("nein".into())
    }
}

struct Rig {
    svc: Arc<LicenseService>,
    http: Arc<Http>,
    clock: Arc<FakeClock>,
    ctx: Ctx,
    dir: std::path::PathBuf,
}
impl Rig {
    fn new(tag: &str, state: &Value) -> Self {
        let dir = std::env::temp_dir().join(format!("dvhub-lizenz-unklar-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("appliance-id"), "box-a\n").unwrap();
        std::fs::write(dir.join("license_state.json"), state.to_string()).unwrap();
        Self::start(dir, T0)
    }
    fn start(dir: std::path::PathBuf, now: i64) -> Self {
        let cfg = json!({ "licensing": { "keygenAccount": "acct" } });
        let mut l = dvhub_core::empty_config(dir.join("config.json"));
        l.raw_config = cfg.clone();
        l.effective_config = cfg;
        let clock = Arc::new(FakeClock::new(now));
        let ctx = Ctx::for_tests(l, clock.clone(), Paths::for_tests(&dir));
        let http = Arc::new(Http(Mutex::new(Some((200, VALID.into()))), Default::default()));
        let svc = LicenseService::new(
            ctx.clone(),
            http.clone(),
            Arc::new(NoPost),
            LicenseOptions {
                account_public_key: Some(hex::encode(signer().verifying_key().to_bytes())),
                activation_proxy_url: "https://proxy.test/x".into(),
                keygen_base: "https://license.test".into(),
                retry_delay: Duration::ZERO,
                base_dir: dir.clone(),
            },
        );
        svc.load_state_from_disk();
        Self { svc, http, clock, ctx, dir }
    }
    /// Neustart mit derselben Platte zur gleichen Zeit.
    fn neustart(self) -> Self {
        let now = self.clock.now_ms();
        Self::start(self.dir, now)
    }
    fn antwort(&self, a: Option<(u16, &str)>) {
        *self.http.0.lock().unwrap() = a.map(|(s, b)| (s, b.to_string()));
    }
    async fn pruefen(&self) {
        self.svc.guarded_revalidate("interval").await;
    }
    fn vor(&self, ms: i64) {
        self.clock.set(self.clock.now_ms() + ms);
    }
    fn schluessel(&self) -> Value {
        self.svc.raw_state_for_test()["license_key"].clone()
    }
}

fn signer() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}
fn key() -> String {
    let d = format!("key/{}", URL_SAFE.encode(json!({"license":{"id":"lic-1"}}).to_string()));
    format!("{d}.{}", URL_SAFE.encode(signer().sign(d.as_bytes()).to_bytes()))
}
fn signiert() -> Value {
    let enc = STANDARD.encode(
        json!({"data":{"type":"machines","attributes":{"fingerprint":"box-a"}},
               "included":[{"type":"licenses","id":"lic-1","attributes":{"metadata":{}}}],"meta":{"expiry":null}})
        .to_string(),
    );
    let sig = STANDARD.encode(signer().sign(format!("machine/{enc}").as_bytes()).to_bytes());
    let mf = STANDARD.encode(json!({"enc":enc,"sig":sig,"alg":"base64+ed25519"}).to_string());
    json!({"status":"active","license_key":key(),"license_id":"lic-1","appliance_id":"box-a",
           "machine_file":format!("-----BEGIN MACHINE FILE-----\n{mf}\n-----END MACHINE FILE-----\n"),
           "last_check_ok_at":"2026-12-07T00:00:00.000Z"})
}
fn nein(code: &str) -> String {
    json!({"meta":{"valid":false,"code":code},"data":{"id":"lic-1","attributes":{}}}).to_string()
}

#[tokio::test]
async fn unklare_antwort_schaltet_nicht_ab() {
    for (name, status, body) in [
        ("leer", 200, "{}".to_string()),
        ("Text statt wahr/falsch", 200, r#"{"meta":{"valid":"nein"}}"#.into()),
        ("Fehlerliste", 200, r#"{"errors":[{"title":"x"}]}"#.into()),
        ("kein JSON", 200, "<html>Wartung</html>".into()),
        ("503", 503, "{}".into()),
        ("NOT_FOUND", 200, r#"{"meta":{"valid":false,"code":"NOT_FOUND"},"data":null}"#.into()),
        ("OVERDUE", 200, nein("OVERDUE")),
        ("neuer Code", 200, nein("ETWAS_NEUES")),
        ("ohne Code", 200, r#"{"meta":{"valid":false}}"#.into()),
    ] {
        let rig = Rig::new("antwort", &signiert());
        assert!(rig.svc.is_pro_active());
        let vorher = rig.svc.raw_state_for_test();
        rig.antwort(Some((status, &body)));
        rig.pruefen().await;
        assert!(rig.svc.is_pro_active(), "{name}: Pro bleibt an");
        assert_eq!(rig.svc.get_status(), "active", "{name}");
        let nachher = rig.svc.raw_state_for_test();
        for k in ["license_key", "machine_file", "license_id", "last_check_ok_at", "online_max_kwp"] {
            assert_eq!(nachher[k], vorher[k], "{name}: {k} bleibt");
        }
        assert_eq!(rig.svc.next_check_in(), Duration::from_secs(3600), "{name}: früher neu prüfen");
        // Repariert: alles wie vorher, wieder täglich.
        rig.antwort(Some((200, VALID)));
        rig.pruefen().await;
        assert!(rig.svc.is_pro_active());
        assert!(rig.svc.get_state().get("check_problem").is_none(), "{name}: Hinweis weg");
        assert_eq!(rig.svc.next_check_in(), Duration::from_secs(86_400), "{name}");
        let _ = std::fs::remove_dir_all(&rig.dir);
    }
}

#[tokio::test]
async fn eindeutige_ablehnung_wirkt_sofort() {
    for (code, status) in [("SUSPENDED", "suspended"), ("BANNED", "suspended"), ("EXPIRED", "expired")] {
        let rig = Rig::new("eindeutig", &signiert());
        rig.antwort(Some((200, &nein(code))));
        rig.pruefen().await;
        assert!(!rig.svc.is_pro_active(), "{code}");
        assert_eq!(rig.svc.get_status(), status);
        let _ = std::fs::remove_dir_all(&rig.dir);
    }
}

/// Die Kulanz ist keine Hintertür: Sie endet nach 14 Tagen, auch über Neustarts, mit zurückgestellter Uhr und wenn
/// der Lizenzserver danach nicht mehr erreichbar ist.
#[tokio::test]
async fn kulanz_endet_nach_14_tagen() {
    let nf = nein("NOT_FOUND");
    let mut rig = Rig::new("kulanz", &signiert());
    rig.antwort(Some((200, &nf)));
    rig.pruefen().await;
    let p = rig.svc.get_state()["check_problem"].clone();
    assert_eq!((p["code"].as_str(), p["since"].as_str()), (Some("NOT_FOUND"), Some("2026-12-08T10:00:00.000Z")), "{p}");
    assert_eq!(p["until"], "2026-12-22T10:00:00.000Z");
    // Eine kaputte Antwort und ein Neustart setzen die Frist nicht zurück.
    rig.vor(7 * TAG);
    rig.antwort(Some((200, "{}")));
    rig.pruefen().await;
    rig = rig.neustart();
    assert!(rig.svc.is_pro_active());
    assert_eq!(rig.svc.get_state()["check_problem"]["until"], "2026-12-22T10:00:00.000Z");
    rig.vor(7 * TAG + 1);
    // Server weg: die Frist läuft trotzdem ab.
    rig.antwort(None);
    rig.pruefen().await;
    assert!(!rig.svc.is_pro_active(), "nach 14 Tagen aus");
    assert_eq!(rig.svc.effective_status(), "unverified_offline");
    // Server sagt weiter nein: jetzt gilt es.
    rig.antwort(Some((200, &nf)));
    rig.pruefen().await;
    assert_eq!(rig.svc.get_status(), "invalid");
    assert_eq!(rig.schluessel(), json!(key()), "der Schlüssel bleibt für die nächste Prüfung");
    assert_eq!(rig.svc.next_check_in(), Duration::from_secs(3600));
    // Server repariert: Pro kommt von selbst zurück.
    rig.antwort(Some((200, VALID)));
    rig.pruefen().await;
    assert!(rig.svc.is_pro_active());
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// Ohne gültige Signatur ist „kennt der Server nicht“ eindeutig, sonst liefe ein erfundener Schlüssel 14 Tage.
#[tokio::test]
async fn unsignierter_unbekannter_schluessel_ohne_kulanz() {
    let st = json!({"status":"active","license_key":"DVHB-ERFUNDEN","license_id":"lic-1","appliance_id":"box-a",
                    "last_check_ok_at":"2026-12-08T00:00:00.000Z"});
    let rig = Rig::new("erfunden", &st);
    rig.antwort(Some((200, &nein("NOT_FOUND"))));
    rig.pruefen().await;
    assert!(!rig.svc.is_pro_active());
    assert_eq!(rig.svc.get_status(), "invalid");
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[tokio::test]
async fn tippfehler_loescht_keine_gueltige_lizenz() {
    let rig = Rig::new("tipp", &signiert());
    let platte = || std::fs::read_to_string(rig.dir.join("license_state.json")).unwrap();
    for body in [nein("NOT_FOUND"), nein("SUSPENDED"), nein("EXPIRED")] {
        rig.antwort(Some((200, &body)));
        let r = rig.svc.activate_license("TIPPFEHLER").await;
        assert_eq!((&r["ok"], &r["error"], &r["keptLicense"]), (&json!(false), &json!("key_rejected"), &json!(true)), "{r}");
        assert!(r["status"].is_string() && r["detail"].as_str().is_some_and(|d| d.contains("bisherige Lizenz")), "{r}");
        assert!(rig.svc.is_pro_active());
        assert_eq!(rig.schluessel(), json!(key()));
        assert!(platte().contains(&key()) && !platte().contains("TIPPFEHLER"));
    }
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// Eine kaputte Antwort beim Eintragen ist kein „ungültig“ und speichert nichts.
#[tokio::test]
async fn kaputte_antwort_beim_eintragen() {
    let rig = Rig::new("eintragen", &json!({"status":"none"}));
    rig.antwort(Some((200, "{}")));
    let r = rig.svc.activate_license("DVHB-NEU").await;
    assert_eq!(r, json!({"ok": false, "error": "server_error"}));
    assert_eq!((rig.svc.get_status().as_str(), rig.schluessel()), ("none", Value::Null));
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// Der eigene, inzwischen gesperrte Schlüssel ist kein Tippfehler: die Sperre gilt.
#[tokio::test]
async fn eigener_gesperrter_schluessel_wird_gesperrt() {
    let rig = Rig::new("eigener", &signiert());
    rig.antwort(Some((200, &nein("SUSPENDED"))));
    let r = rig.svc.activate_license(&key()).await;
    assert_eq!(r["status"], "suspended", "{r}");
    assert!(!rig.svc.is_pro_active());
    // Unklare Antwort zum eigenen Schlüssel: nichts ändert sich.
    let rig2 = Rig::new("eigener2", &signiert());
    rig2.antwort(Some((200, &nein("NOT_FOUND"))));
    assert_eq!(rig2.svc.activate_license(&key()).await["error"], "server_error");
    assert!(rig2.svc.is_pro_active());
    let _ = std::fs::remove_dir_all(&rig.dir);
    let _ = std::fs::remove_dir_all(&rig2.dir);
}

/// Die Kundin erfährt es: einmal ein Ereignis, nicht jede Stunde.
#[tokio::test]
async fn hinweis_nur_einmal() {
    let rig = Rig::new("hinweis", &signiert());
    rig.antwort(Some((200, &nein("NOT_FOUND"))));
    rig.pruefen().await;
    rig.pruefen().await;
    let n = rig.ctx.events.recent(100).iter().filter(|e| e.event == "license_check_unclear").count();
    assert_eq!(n, 1);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// Der Takt richtet sich nach dem Ergebnis: nach einer unklaren Antwort stündlich statt täglich.
#[tokio::test(start_paused = true)]
async fn takt_nach_unklarer_antwort_stuendlich() {
    use std::sync::atomic::Ordering::SeqCst;
    let rig = Rig::new("takt", &signiert());
    rig.antwort(Some((200, "{}")));
    rig.svc.start();
    tokio::time::sleep(Duration::from_secs(31)).await;
    let n = rig.http.1.load(SeqCst);
    assert_eq!(n, 1, "30 s nach dem Start");
    tokio::time::sleep(Duration::from_secs(3600 * 3)).await;
    assert_eq!(rig.http.1.load(SeqCst), 4, "stündlich");
    rig.antwort(Some((200, VALID)));
    tokio::time::sleep(Duration::from_secs(3600)).await;
    let n = rig.http.1.load(SeqCst);
    tokio::time::sleep(Duration::from_secs(3600 * 20)).await;
    assert_eq!(rig.http.1.load(SeqCst), n, "danach täglich");
    rig.svc.close();
    let _ = std::fs::remove_dir_all(&rig.dir);
}

//! H-Spuren: LUOX-Kundenportal wie Node `test/luox-client.test.js` @84694cce (nachgebautes Portal, nichts geht ins Netz).
#![allow(clippy::unwrap_used)] // Testfälle: Fehler erwartet

use base64::Engine;
use dvhub_prices::fetch::{Fetch, FetchError, Request, Response, ScriptedFetch};
use dvhub_prices::js::date_parse;
use dvhub_prices::luox_client::{LOGIN_PAGE_URL, LOGIN_URL, LuoxPortalClient, PORTAL_BASE, REFRESH_URL, jwt_exp};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const EMAIL: &str = "kundin@example.invalid";
const PASSWORD: &str = "geheim-Passwort-123";
const LOGIN_HTML: &str = r#"<html><form method="post"><input type="hidden" value="CSRF-FORM-1" id="csrf" style="display:none;"><input name="username"></form></html>"#;

fn b64url(v: &Value) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
}
fn jwt(exp: i64, n: usize) -> String {
    format!("{}.{}.sig", b64url(&json!({"alg": "none"})), b64url(&json!({"exp": exp, "iss": "https://auth.example.invalid", "n": n})))
}

struct Portal {
    n: usize,
    valid: HashSet<String>,
    current_refresh: Option<String>,
}

struct Fake {
    fetch: Arc<ScriptedFetch>,
    state: Arc<Mutex<Portal>>,
}

impl Fake {
    fn new(clock: Arc<AtomicI64>, password: &'static str, lifetime_s: i64, refresh_works: bool) -> Self {
        let state = Arc::new(Mutex::new(Portal { n: 0, valid: HashSet::new(), current_refresh: None }));
        let st = state.clone();
        let fetch = ScriptedFetch::new(move |req, _| {
            let now_s = clock.load(Ordering::SeqCst) / 1000;
            let mut s = st.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let issue = |s: &mut Portal| {
                s.n += 1;
                let token = jwt(now_s + lifetime_s, s.n);
                s.valid.insert(token.clone());
                s.current_refresh = Some(format!("rt-{}", s.n));
                Response::json(200, &json!({ "user_id": 4242, "token": token, "refresh_token": s.current_refresh }))
            };
            let body: Value = serde_json::from_str(req.body.as_deref().unwrap_or("null")).unwrap_or(Value::Null);
            if req.url == LOGIN_PAGE_URL && req.method == "GET" {
                return Ok(Response::new(200, LOGIN_HTML)
                    .with_header("set-cookie", "csrftoken=COOKIE-CSRF; Path=/; SameSite=Lax")
                    .with_header("set-cookie", "sessionid=sess-1; HttpOnly; Path=/"));
            }
            if req.url == LOGIN_URL && req.method == "POST" {
                if req.header_value("X-CSRFToken") != Some("CSRF-FORM-1")
                    || !req.header_value("Cookie").unwrap_or("").contains("csrftoken=COOKIE-CSRF")
                {
                    return Ok(Response::new(403, "<html>CSRF verification failed</html>"));
                }
                if body["username"] != EMAIL || body["password"] != password {
                    return Ok(Response::json(
                        400,
                        &json!({ "non_field_errors": [format!("Benutzer {} unbekannt", body["username"].as_str().unwrap_or(""))] }),
                    ));
                }
                return Ok(issue(&mut s));
            }
            if req.url == REFRESH_URL && req.method == "POST" {
                if !refresh_works || body["refresh_token"].as_str() != s.current_refresh.as_deref() {
                    return Ok(Response::json(401, &json!({ "detail": "invalid refresh token" })));
                }
                return Ok(issue(&mut s));
            }
            let api = format!("{PORTAL_BASE}/api/");
            if let Some(p) = req.url.strip_prefix(&api)
                && req.method == "GET"
            {
                let token = req.header_value("Authorization").unwrap_or("").trim_start_matches("Bearer ").to_string();
                let exp = jwt_exp(&token).unwrap_or(0.0);
                if !s.valid.contains(&token) || exp <= now_s as f64 {
                    return Ok(Response::new(302, "").with_header("Location", "/login"));
                }
                if p == "contracts" {
                    return Ok(Response::json(
                        200,
                        &json!({ "saas_customer_id": "90000001", "consumer_delivering_points": [], "producer_delivering_points": [] }),
                    ));
                }
                if p.starts_with("epex_price/") {
                    return Ok(Response::new(200, vec![0x50, 0x4b, 0x03, 0x04, 1, 2, 3])
                        .with_header("content-type", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"));
                }
                return Ok(Response::new(500, "<html>Server Error</html>"));
            }
            Err(FetchError::Network(format!("unerwartet: {} {}", req.method, req.url)))
        });
        Self { fetch: Arc::new(fetch), state }
    }
    fn calls_to(&self, url: &str) -> Vec<Request> {
        self.fetch.calls().into_iter().filter(|c| c.url == url).collect()
    }
    fn revoke(&self) {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).valid.clear();
    }
}

struct TmpDir(PathBuf);
impl TmpDir {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("dvhub-luox-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&p);
        Self(p)
    }
    fn file(&self) -> PathBuf {
        self.0.join("tariff-provider").join("luox-token.json")
    }
}
impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn t0() -> Arc<AtomicI64> {
    Arc::new(AtomicI64::new(date_parse("2026-11-11T12:00:00Z").unwrap_or(0)))
}

fn client(fake: &Fake, clock: &Arc<AtomicI64>, password: &str, file: Option<PathBuf>) -> LuoxPortalClient {
    let c = clock.clone();
    LuoxPortalClient::new(EMAIL, password, file, fake.fetch.clone(), Arc::new(move || c.load(Ordering::SeqCst)), None)
}

fn stored(file: &PathBuf) -> Value {
    serde_json::from_str(&std::fs::read_to_string(file).expect("Speicher")).expect("json")
}

#[tokio::test]
async fn anmeldung_wie_das_portal_speicher_0600_ohne_klartext() {
    let tmp = TmpDir::new();
    let file = tmp.file();
    let clock = t0();
    let fake = Fake::new(clock.clone(), PASSWORD, 7 * 86400, true);
    let contracts = client(&fake, &clock, PASSWORD, Some(file.clone())).get_json("contracts").await.expect("Verträge");
    assert_eq!(contracts["saas_customer_id"], "90000001");
    let login = &fake.calls_to(LOGIN_URL)[0];
    assert_eq!(login.method, "POST");
    assert_eq!(login.header_value("X-CSRFToken"), Some("CSRF-FORM-1"));
    assert_eq!(login.header_value("Referer"), Some(LOGIN_PAGE_URL));
    assert!(login.header_value("Cookie").unwrap_or("").contains("csrftoken=COOKIE-CSRF"));
    assert!(login.header_value("Cookie").unwrap_or("").contains("sessionid=sess-1"));
    assert!(!login.timeout.is_zero(), "Zeitgrenze am Anmelde-Aufruf");
    let get = &fake.calls_to(&format!("{PORTAL_BASE}/api/contracts"))[0];
    assert!(get.header_value("Authorization").unwrap_or("").starts_with("Bearer "));
    assert!(!get.timeout.is_zero(), "Zeitgrenze am Abruf");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777, 0o600);
    }
    let raw = std::fs::read_to_string(&file).expect("raw");
    assert!(!raw.contains(PASSWORD), "Passwort steht nicht im Speicher");
    assert!(!raw.contains(EMAIL), "E-Mail steht nicht im Klartext im Speicher");
    let s = stored(&file);
    assert_eq!(s["refreshToken"], "rt-1");
    assert_eq!(s["userId"], 4242);
    let names: Vec<String> = std::fs::read_dir(file.parent().expect("dir"))
        .expect("ls")
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect();
    assert_eq!(names, ["luox-token.json"], "keine Temp-Datei übrig");
}

#[tokio::test]
async fn zweiter_abruf_ohne_anmeldung_refresh_mit_rotation() {
    let tmp = TmpDir::new();
    let file = tmp.file();
    let clock = t0();
    let fake = Fake::new(clock.clone(), PASSWORD, 3600, true);
    client(&fake, &clock, PASSWORD, Some(file.clone())).get_json("contracts").await.expect("1");
    clock.fetch_add(10 * 60_000, Ordering::SeqCst);
    client(&fake, &clock, PASSWORD, Some(file.clone())).get_json("contracts").await.expect("2");
    assert_eq!(fake.calls_to(LOGIN_URL).len(), 1, "gültiges Token aus dem Speicher");
    assert_eq!(fake.calls_to(REFRESH_URL).len(), 0);
    clock.fetch_add(50 * 60_000, Ordering::SeqCst);
    client(&fake, &clock, PASSWORD, Some(file.clone())).get_json("contracts").await.expect("3");
    let refresh = fake.calls_to(REFRESH_URL);
    assert_eq!(refresh.len(), 1);
    let body: Value = serde_json::from_str(refresh[0].body.as_deref().unwrap_or("")).expect("json");
    assert_eq!(body["refresh_token"], "rt-1");
    assert!(body["token"].as_str().is_some_and(|t| !t.is_empty()), "altes Access-Token geht mit");
    assert_eq!(stored(&file)["refreshToken"], "rt-2", "rotiertes Paar gespeichert");
    assert_eq!(fake.calls_to(LOGIN_URL).len(), 1, "kein Passwort-Login für den Refresh");
    clock.fetch_add(60 * 60_000, Ordering::SeqCst);
    client(&fake, &clock, PASSWORD, Some(file.clone())).get_json("contracts").await.expect("4");
    let b2: Value = serde_json::from_str(fake.calls_to(REFRESH_URL)[1].body.as_deref().unwrap_or("")).expect("json");
    assert_eq!(b2["refresh_token"], "rt-2");
}

#[tokio::test]
async fn refresh_abgelehnt_einmal_neu_anmelden() {
    let tmp = TmpDir::new();
    let file = tmp.file();
    let clock = t0();
    let fake = Fake::new(clock.clone(), PASSWORD, 3600, false);
    client(&fake, &clock, PASSWORD, Some(file.clone())).get_json("contracts").await.expect("1");
    clock.fetch_add(2 * 3_600_000, Ordering::SeqCst);
    client(&fake, &clock, PASSWORD, Some(file.clone())).get_json("contracts").await.expect("2");
    assert_eq!(fake.calls_to(REFRESH_URL).len(), 1);
    assert_eq!(fake.calls_to(LOGIN_URL).len(), 2, "Rückfall: Neu-Anmeldung");
    assert_eq!(stored(&file)["refreshToken"], "rt-2");
}

#[tokio::test]
async fn umleitung_auf_login_einmal_erneuern() {
    let tmp = TmpDir::new();
    let clock = t0();
    let fake = Fake::new(clock.clone(), PASSWORD, 7 * 86400, true);
    let c = client(&fake, &clock, PASSWORD, Some(tmp.file()));
    c.get_json("contracts").await.expect("1");
    fake.revoke();
    assert_eq!(c.get_json("contracts").await.expect("2")["saas_customer_id"], "90000001");
    assert_eq!(fake.calls_to(REFRESH_URL).len(), 1);
}

#[tokio::test]
async fn speicher_nur_mit_demselben_passwort() {
    let tmp = TmpDir::new();
    let clock = t0();
    let fake = Fake::new(clock.clone(), PASSWORD, 7 * 86400, true);
    client(&fake, &clock, PASSWORD, Some(tmp.file())).get_json("contracts").await.expect("1");
    let before = fake.fetch.calls().len();
    let e = client(&fake, &clock, "falsch", Some(tmp.file())).get_json("contracts").await.unwrap_err();
    assert_eq!(e.code, "auth");
    assert!(!e.message.contains("falsch") && !e.message.contains(EMAIL));
    let after = &fake.fetch.calls()[before..];
    assert!(!after.iter().any(|c| c.url == format!("{PORTAL_BASE}/api/contracts")), "kein Datenabruf mit dem gespeicherten Token");
}

#[tokio::test]
async fn gesperrter_pfad_geht_nicht_ins_netz() {
    let f: Arc<ScriptedFetch> = Arc::new(ScriptedFetch::new(|_, _| Err(FetchError::Network("darf nicht abfragen".into()))));
    let c = LuoxPortalClient::new(EMAIL, PASSWORD, None, f.clone(), Arc::new(|| 0), None);
    assert!(c.get_json("edit_bank_data/").await.unwrap_err().message.contains("nicht freigegeben"));
    assert!(c.get_binary("terminate_contract/").await.unwrap_err().message.contains("nicht freigegeben"));
    assert!(f.calls().is_empty());
}

#[tokio::test]
async fn zeitueberschreitung_ist_network_ohne_zugangsdaten() {
    let f: Arc<dyn Fetch> = Arc::new(ScriptedFetch::new(|_, _| Err(FetchError::Timeout)));
    let e = LuoxPortalClient::new(EMAIL, PASSWORD, None, f, Arc::new(|| 0), None).get_json("contracts").await.unwrap_err();
    assert_eq!(e.code, "network");
    assert!(!e.message.contains(PASSWORD));
}

#[tokio::test]
async fn fehlendes_csrf_format_portalfehler_api() {
    let no_csrf: Arc<dyn Fetch> = Arc::new(ScriptedFetch::new(|req, _| {
        Ok(if req.url == LOGIN_PAGE_URL { Response::new(200, "<html>neu gestaltet</html>") } else { Response::new(500, "") })
    }));
    assert_eq!(
        LuoxPortalClient::new(EMAIL, PASSWORD, None, no_csrf, Arc::new(|| 0), None).get_json("contracts").await.unwrap_err().code,
        "format"
    );
    let clock = t0();
    let fake = Fake::new(clock.clone(), PASSWORD, 7 * 86400, true);
    let e = client(&fake, &clock, PASSWORD, None).get_json("get_plant_details/P90000001-1").await.unwrap_err();
    assert_eq!(e.code, "api");
    assert!(e.message.contains("500"));
}

#[tokio::test]
async fn fehlermeldung_ohne_kundendaten() {
    let clock = t0();
    let fake = Fake::new(clock.clone(), "anders", 7 * 86400, true);
    let e = client(&fake, &clock, PASSWORD, None).get_json("contracts").await.unwrap_err();
    assert_eq!(e.code, "auth");
    assert!(!e.message.contains(EMAIL) && !e.message.contains("unbekannt"));
}

#[tokio::test]
async fn binaerabruf_liefert_bytes() {
    let clock = t0();
    let fake = Fake::new(clock.clone(), PASSWORD, 7 * 86400, true);
    let buf =
        client(&fake, &clock, PASSWORD, None).get_binary("epex_price/P90000001-1/2026-11-01/2026-11-10/producer/").await.expect("xlsx");
    assert_eq!(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]), 0x0403_4b50);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gleichzeitige_abrufe_nur_ein_refresh() {
    let tmp = TmpDir::new();
    let clock = t0();
    let fake = Fake::new(clock.clone(), PASSWORD, 3600, true);
    client(&fake, &clock, PASSWORD, Some(tmp.file())).get_json("contracts").await.expect("1");
    clock.fetch_add(2 * 3_600_000, Ordering::SeqCst);
    let (a, b, c) = (
        client(&fake, &clock, PASSWORD, Some(tmp.file())),
        client(&fake, &clock, PASSWORD, Some(tmp.file())),
        client(&fake, &clock, PASSWORD, Some(tmp.file())),
    );
    let (ra, rb, rc) = tokio::join!(a.get_json("contracts"), b.get_json("contracts"), c.get_json("contracts"));
    assert!(ra.is_ok() && rb.is_ok() && rc.is_ok());
    assert_eq!(fake.calls_to(REFRESH_URL).len(), 1);
    assert_eq!(fake.calls_to(LOGIN_URL).len(), 1);
}

#[tokio::test]
async fn ohne_zugangsdaten_kein_abruf() {
    let f: Arc<ScriptedFetch> = Arc::new(ScriptedFetch::new(|_, _| Err(FetchError::Network("darf nicht abfragen".into()))));
    for (e, p) in [("", "x"), (EMAIL, "")] {
        let c = LuoxPortalClient::new(e, p, None, f.clone(), Arc::new(|| 0), None);
        assert_eq!(c.get_json("contracts").await.unwrap_err().code, "auth");
    }
    assert!(f.calls().is_empty());
}

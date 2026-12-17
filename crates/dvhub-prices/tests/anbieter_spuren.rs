//! H-Spuren: Anbieter-Antworten (Tibber, LichtBlick) wie in Node `test/tariff-provider-clients.test.js` @84694cce.
#![allow(clippy::unwrap_used)] // Testfälle: Fehler erwartet
//! Es geht nie etwas ins Netz: alle Antworten kommen aus `ScriptedFetch`.

use dvhub_prices::fetch::{Request, Response, ScriptedFetch};
use dvhub_prices::js::{date_parse, form_get, iso};
use dvhub_prices::lichtblick_client::{B2C_CLIENT_ID, B2C_TOKEN_URL, GRAPH_URL, fetch_lichtblick_prices};
use dvhub_prices::tibber_client::{TIBBER_API_URL, fetch_tibber_prices};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

fn reply(status: u16, body: Value) -> Response {
    Response::json(status, &body)
}

fn quarter_prices(start: &str, n: usize, base: f64) -> Vec<Value> {
    let t0 = date_parse(start).unwrap_or(0);
    (0..n).map(|i| json!({ "startsAt": iso(t0 + i as i64 * 900_000), "total": base + i as f64 * 0.001, "energy": 0.1, "tax": 0.05, "currency": "EUR" })).collect()
}

fn body(r: &Request) -> Value {
    serde_json::from_str(r.body.as_deref().unwrap_or("null")).unwrap_or(Value::Null)
}

// ── Tibber ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn tibber_viertelstunden_mit_bearer() {
    let homes = json!([{ "id": "home-1", "appNickname": "Zuhause",
        "currentSubscription": { "status": "running", "priceInfo": { "today": quarter_prices("2026-11-01T00:00:00+01:00", 4, 0.3012), "tomorrow": [] } } }]);
    let f = ScriptedFetch::always(reply(200, json!({ "data": { "viewer": { "homes": homes } } })));
    let r = fetch_tibber_prices(&f, "tok-123", "").await.expect("Preise");
    let calls = f.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, TIBBER_API_URL);
    assert_eq!(calls[0].header_value("Authorization"), Some("Bearer tok-123"));
    assert!(body(&calls[0])["query"].as_str().unwrap_or("").contains("priceInfo(resolution: QUARTER_HOURLY)"));
    assert_eq!(r.provider, "tibber");
    assert_eq!(r.account, json!({ "homeId": "home-1", "label": "Zuhause", "status": "running" }));
    assert_eq!(r.slots.len(), 4);
    assert_eq!(r.slots[0].ct_kwh, 30.12);
    assert_eq!(r.slots[0].duration_ms, 900_000);
    assert_eq!(r.slots[0].ts, date_parse("2026-10-31T23:00:00Z").unwrap_or(-1));
}

#[tokio::test]
async fn tibber_abgelehnter_schluessel_ist_auth() {
    for resp in [
        reply(401, json!({ "message": "unauthorized" })),
        reply(
            200,
            json!({ "errors": [{ "message": "Context creation failed: invalid token", "extensions": { "code": "UNAUTHENTICATED" } }] }),
        ),
    ] {
        let f = ScriptedFetch::always(resp);
        assert_eq!(fetch_tibber_prices(&f, "x", "").await.map(|_| ()).unwrap_err().code, "auth");
    }
}

#[tokio::test]
async fn tibber_ohne_vertrag_no_contract_beendet_leer() {
    let no_sub = ScriptedFetch::always(reply(
        200,
        json!({ "data": { "viewer": { "homes": [{ "id": "h", "appNickname": null, "currentSubscription": null }] } } }),
    ));
    assert_eq!(fetch_tibber_prices(&no_sub, "t", "").await.map(|_| ()).unwrap_err().code, "no_contract");
    let no_home = ScriptedFetch::always(reply(200, json!({ "data": { "viewer": { "homes": [] } } })));
    assert_eq!(fetch_tibber_prices(&no_home, "t", "").await.map(|_| ()).unwrap_err().code, "no_contract");
    let ended = ScriptedFetch::always(reply(
        200,
        json!({ "data": { "viewer": { "homes": [{ "id": "h",
        "currentSubscription": { "status": "ended", "priceInfo": { "today": [], "tomorrow": [] } } }] } } }),
    ));
    let r = fetch_tibber_prices(&ended, "t", "").await.expect("leer, kein Fehler");
    assert!(r.slots.is_empty());
    assert_eq!(r.account["status"], "ended");
}

#[tokio::test]
async fn tibber_zuhause_mit_preisen_home_id_erzwingt() {
    let homes = json!([
        { "id": "alt", "currentSubscription": { "status": "ended", "priceInfo": { "today": [], "tomorrow": [] } } },
        { "id": "neu", "currentSubscription": { "status": "running", "priceInfo": { "today": quarter_prices("2026-11-01T00:00:00+01:00", 2, 0.25), "tomorrow": [] } } }
    ]);
    let f = ScriptedFetch::always(reply(200, json!({ "data": { "viewer": { "homes": homes } } })));
    assert_eq!(fetch_tibber_prices(&f, "t", "").await.expect("ok").account["homeId"], "neu");
    assert_eq!(fetch_tibber_prices(&f, "t", "alt").await.expect("ok").account["homeId"], "alt");
    assert_eq!(fetch_tibber_prices(&f, "t", "gibts-nicht").await.map(|_| ()).unwrap_err().code, "no_contract");
}

#[tokio::test]
async fn tibber_fremde_waehrung_ist_format() {
    let f = ScriptedFetch::always(reply(
        200,
        json!({ "data": { "viewer": { "homes": [{ "id": "h", "currentSubscription": { "status": "running", "priceInfo": {
        "today": [{ "startsAt": "2026-11-01T00:00:00+01:00", "total": 1.2, "currency": "SEK" }], "tomorrow": [] } } }] } } }),
    ));
    assert_eq!(fetch_tibber_prices(&f, "t", "").await.map(|_| ()).unwrap_err().code, "format");
}

// ── LichtBlick ──────────────────────────────────────────────────────────────

struct TmpDir(PathBuf);
impl TmpDir {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("dvhub-lb-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&p);
        Self(p)
    }
    fn file(&self) -> PathBuf {
        self.0.join("sub").join("lichtblick-token.json")
    }
}
impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn lichtblick_backend(today: Value, tomorrow: Value, reject_password: bool) -> ScriptedFetch {
    let n = Arc::new(AtomicUsize::new(0));
    ScriptedFetch::new(move |req, _| {
        if req.url == B2C_TOKEN_URL {
            let b = req.body.as_deref().unwrap_or("");
            if form_get(b, "grant_type").as_deref() == Some("password") && reject_password {
                return Ok(reply(
                    400,
                    json!({ "error": "invalid_grant", "error_description": "AADB2C90225: The username or password provided in the request are invalid." }),
                ));
            }
            let k = n.fetch_add(1, Ordering::SeqCst) + 1;
            return Ok(reply(200, json!({ "access_token": format!("at-{k}"), "refresh_token": format!("rt-{k}"), "expires_in": 3600 })));
        }
        if req.url == GRAPH_URL {
            let b = body(req);
            match b["operationName"].as_str() {
                Some("SelectableContracts") => {
                    return Ok(reply(
                        200,
                        json!({ "data": { "b2cCustomer": { "id": 1, "appSelectableContracts": { "contracts": [
                        { "b2cContractId": 11, "productName": "LichtBlick Gas", "category": "GAS" },
                        { "b2cContractId": 4711, "productName": "ÖkoStrom Dynamic", "category": "POWER" }
                    ] } } } }),
                    ));
                }
                Some("EnergyPriceCurves") => {
                    return Ok(reply(
                        200,
                        json!({ "data": {
                        "todayPriceCurves": { "energyPriceCurvesResponse": { "energyPricesInCents": today, "averagePriceInCents": null } },
                        "tomorrowPriceCurves": { "energyPriceCurvesResponse": { "energyPricesInCents": tomorrow, "averagePriceInCents": null } }
                    } }),
                    ));
                }
                _ => {}
            }
        }
        Err(dvhub_prices::fetch::FetchError::Network(format!("unerwartet: {}", req.url)))
    })
}

fn grants(f: &ScriptedFetch) -> Vec<String> {
    f.calls()
        .iter()
        .filter(|c| c.url == B2C_TOKEN_URL)
        .map(|c| form_get(c.body.as_deref().unwrap_or(""), "grant_type").unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn lichtblick_anmeldung_vertrag_preise_cache_0600() {
    let tmp = TmpDir::new("a");
    let file = tmp.file();
    let now = || date_parse("2026-11-01T14:00:00Z").unwrap_or(0);
    let f = lichtblick_backend(
        json!([
            { "time": "2026-11-01T00:00:00+01:00", "valueInCents": 31.5 },
            { "time": "2026-11-01T00:15:00+01:00", "valueInCents": 30.25 },
            { "time": "0001-01-01T00:00:00Z", "valueInCents": 0 }
        ]),
        json!([{ "time": "2026-11-02T00:00:00+01:00", "valueInCents": 28 }]),
        false,
    );
    let r = fetch_lichtblick_prices(&f, "Kunde@Example.de", "geheim", None, Some(&file), &now).await.expect("Preise");
    let calls = f.calls();
    let login = &calls[0];
    assert_eq!(login.url, B2C_TOKEN_URL);
    let form = login.body.as_deref().unwrap_or("");
    assert_eq!(form_get(form, "grant_type").as_deref(), Some("password"));
    assert_eq!(form_get(form, "client_id").as_deref(), Some(B2C_CLIENT_ID));
    assert_eq!(form_get(form, "username").as_deref(), Some("Kunde@Example.de"));
    assert!(form_get(form, "scope").unwrap_or_default().contains("offline_access"));

    let graph: Vec<&Request> = calls.iter().filter(|c| c.url == GRAPH_URL).collect();
    assert_eq!(graph[0].header_value("apollographql-client-name"), Some("lichtblick-app-android"));
    assert_eq!(graph[0].header_value("Authorization"), Some("Bearer at-1"));
    let curves = body(graph[1]);
    assert_eq!(curves["variables"]["contractId"], 4711, "Strom-Vertrag, nicht Gas");
    assert_eq!(curves["variables"]["startToday"], "2026-11-01T00:00:00+01:00");
    assert_eq!(curves["variables"]["endTomorrow"], "2026-11-03T00:00:00+01:00");

    assert_eq!(r.account, json!({ "contractId": 4711, "label": "ÖkoStrom Dynamic" }));
    let got: Vec<(String, f64)> = r.slots.iter().map(|s| (iso(s.ts), s.ct_kwh)).collect();
    assert_eq!(
        got,
        vec![
            ("2026-10-31T23:00:00.000Z".to_string(), 31.5),
            ("2026-10-31T23:15:00.000Z".to_string(), 30.25),
            ("2026-11-01T23:00:00.000Z".to_string(), 28.0)
        ]
    );
    let raw = std::fs::read_to_string(&file).expect("Zwischenspeicher");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777, 0o600);
    }
    assert!(!raw.contains("geheim"));
    assert!(!raw.contains("Kunde@Example.de"));
    assert_eq!(serde_json::from_str::<Value>(&raw).expect("json")["contractId"], 4711);
}

#[tokio::test]
async fn lichtblick_wiederverwendung_und_refresh_rotation() {
    let tmp = TmpDir::new("b");
    let file = tmp.file();
    let t = Arc::new(AtomicI64::new(date_parse("2026-11-01T14:00:00Z").unwrap_or(0)));
    let tc = t.clone();
    let now = move || tc.load(Ordering::SeqCst);
    let f = lichtblick_backend(json!([]), json!([]), false);
    fetch_lichtblick_prices(&f, "a@b.de", "pw", None, Some(&file), &now).await.expect("1");
    assert_eq!(grants(&f), ["password"]);

    t.fetch_add(10 * 60_000, Ordering::SeqCst);
    fetch_lichtblick_prices(&f, "a@b.de", "pw", None, Some(&file), &now).await.expect("2");
    assert_eq!(grants(&f), ["password"], "gültiges Token wird wiederverwendet");
    let selectable = f.calls().iter().filter(|c| c.url == GRAPH_URL && body(c)["operationName"] == "SelectableContracts").count();
    assert_eq!(selectable, 1, "Vertragsnummer kommt aus dem Zwischenspeicher");

    t.fetch_add(2 * 60 * 60_000, Ordering::SeqCst);
    fetch_lichtblick_prices(&f, "a@b.de", "pw", None, Some(&file), &now).await.expect("3");
    assert_eq!(grants(&f), ["password", "refresh_token"]);
    let refresh = f.calls().into_iter().filter(|c| c.url == B2C_TOKEN_URL).nth(1).expect("refresh");
    assert_eq!(form_get(refresh.body.as_deref().unwrap_or(""), "refresh_token").as_deref(), Some("rt-1"));
    let raw: Value = serde_json::from_str(&std::fs::read_to_string(&file).expect("datei")).expect("json");
    assert_eq!(raw["refreshToken"], "rt-2", "rotierter Refresh-Token gespeichert");
}

#[tokio::test]
async fn lichtblick_cache_nur_mit_demselben_passwort() {
    let tmp = TmpDir::new("c");
    let file = tmp.file();
    let now = || date_parse("2026-11-01T14:00:00Z").unwrap_or(0);
    let good = lichtblick_backend(json!([]), json!([]), false);
    fetch_lichtblick_prices(&good, "a@b.de", "richtig", None, Some(&file), &now).await.expect("ok");
    let wrong = lichtblick_backend(json!([]), json!([]), true);
    let e = fetch_lichtblick_prices(&wrong, "a@b.de", "falsch", None, Some(&file), &now).await.map(|_| ()).unwrap_err();
    assert_eq!(e.code, "auth");
    assert_eq!(
        wrong.calls().iter().filter(|c| c.url == GRAPH_URL).count(),
        0,
        "mit falschem Passwort keine Daten aus dem gespeicherten Token"
    );
}

#[tokio::test]
async fn lichtblick_ohne_stromvertrag() {
    let f = ScriptedFetch::new(|req, _| {
        Ok(if req.url == B2C_TOKEN_URL {
            reply(200, json!({ "access_token": "a", "refresh_token": "r", "expires_in": 3600 }))
        } else {
            reply(
                200,
                json!({ "data": { "b2cCustomer": { "appSelectableContracts": { "contracts": [{ "b2cContractId": 1, "category": "GAS" }] } } } }),
            )
        })
    });
    let now = || 0;
    let e = fetch_lichtblick_prices(&f, "a@b.de", "p", None, None, &now).await.map(|_| ()).unwrap_err();
    assert_eq!(e.code, "no_contract");
}

#[tokio::test]
async fn lichtblick_abgelehntes_token_einmal_erneuert() {
    let graph_calls = Arc::new(AtomicUsize::new(0));
    let g = graph_calls.clone();
    let f = ScriptedFetch::new(move |req, n| {
        if req.url == B2C_TOKEN_URL {
            return Ok(reply(200, json!({ "access_token": format!("a{n}"), "refresh_token": "r", "expires_in": 3600 })));
        }
        if g.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(reply(401, json!({ "errors": [{ "message": "expired", "extensions": { "code": "UNAUTHENTICATED" } }] })));
        }
        let b = body(req);
        Ok(reply(
            200,
            json!({ "data": if b["operationName"] == "EnergyPriceCurves" { json!({ "todayPriceCurves": null, "tomorrowPriceCurves": null }) } else { json!({}) } }),
        ))
    });
    let now = || 0;
    let r = fetch_lichtblick_prices(&f, "a@b.de", "p", Some(&json!(5)), None, &now).await.expect("ok");
    assert!(r.slots.is_empty());
    assert_eq!(f.calls().iter().filter(|c| c.url == B2C_TOKEN_URL).count(), 2);
}

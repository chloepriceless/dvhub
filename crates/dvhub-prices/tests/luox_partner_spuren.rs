//! H-Spuren: Lumenaza-Partner-API wie Node `test/luox-partner.test.js` @84694cce (Antworten aus
#![allow(clippy::unwrap_used)] // Testfälle: Fehler erwartet
//! `testdata/prices/fixtures/lumenaza-partner/responses.json`, Kopie von Node `test/fixtures`).

use dvhub_prices::fetch::{Fetch, FetchError, Request, Response, ScriptedFetch};
use dvhub_prices::js::{date_parse, form_get};
use dvhub_prices::luox_partner_client::{EnergyPoint, LumenazaPartnerClient, PARTNER_HOST_PROD, PARTNER_HOST_TEST, Range};
use reqwest::Url;
use serde_json::Value;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

const CLIENT_ID: &str = "partner-client-id";
const CLIENT_SECRET: &str = "partner-client-secret-xyz";

fn fix() -> &'static Value {
    static F: OnceLock<Value> = OnceLock::new();
    F.get_or_init(|| {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/prices/fixtures/lumenaza-partner/responses.json");
        serde_json::from_str(&std::fs::read_to_string(p).expect("Fixture")).expect("json")
    })
}

fn fake(host: &'static str, reject_first_get: bool, token_status: u16) -> Arc<ScriptedFetch> {
    let tokens = Arc::new(AtomicUsize::new(0));
    let gets = Arc::new(AtomicUsize::new(0));
    Arc::new(ScriptedFetch::new(move |req, _| {
        let u = Url::parse(&req.url).map_err(|e| FetchError::Network(e.to_string()))?;
        assert_eq!(format!("{}://{}", u.scheme(), u.host_str().unwrap_or("")), host, "richtiger Server");
        let f = fix();
        if u.path() == "/oauth2/token/" {
            assert_eq!(req.method, "POST");
            if token_status != 200 {
                return Ok(Response::json(token_status, &f["token"]["401"]));
            }
            let n = tokens.fetch_add(1, Ordering::SeqCst) + 1;
            let mut t = f["token"]["200"].clone();
            t["access_token"] = Value::from(format!("tok-{n}"));
            return Ok(Response::json(200, &t));
        }
        assert_eq!(req.method, "GET", "außer dem Token nur GET");
        if reject_first_get && gets.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(Response::json(401, &serde_json::json!({ "detail": "Authentication credentials were not provided." })));
        }
        let p = u.path();
        let key = if p == "/v3/prices/epex_day_ahead/" {
            "epex_day_ahead"
        } else if p.ends_with("/feed/") {
            "producer_feed"
        } else if p.ends_with("/forecast/") {
            "producer_forecast"
        } else if p.ends_with("/live_data/quality/") {
            "producer_live_data_quality"
        } else if p.ends_with("/outage_energy/") {
            "producer_outage_energy"
        } else if p.ends_with("/plant_data/") {
            "producer_plant_data"
        } else if p.ends_with("/supply/") {
            "consumer_supply"
        } else {
            return Ok(Response::json(404, &serde_json::json!({ "detail": "Not found." })));
        };
        Ok(Response::json(200, &f[key]["200"]))
    }))
}

fn client(f: &Arc<ScriptedFetch>, env: Option<&str>, now: Arc<dyn Fn() -> i64 + Send + Sync>) -> LumenazaPartnerClient {
    LumenazaPartnerClient::new(CLIENT_ID, CLIENT_SECRET, env, f.clone(), now)
}

fn path_of(r: &Request) -> String {
    Url::parse(&r.url).map(|u| u.path().to_string()).unwrap_or_default()
}
fn query(r: &Request, k: &str) -> Option<String> {
    Url::parse(&r.url).ok()?.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned())
}
fn ms(s: &str) -> i64 {
    date_parse(s).unwrap_or(-1)
}
fn range(start: &str, end: &str) -> Range {
    Range { start: Some(start.into()), end: Some(end.into()), aggregation: Some("raw".into()), timezone: None }
}

#[tokio::test]
async fn token_client_credentials_wiederverwendet() {
    let t = Arc::new(AtomicI64::new(ms("2026-11-11T12:00:00Z")));
    let tc = t.clone();
    let f = fake(PARTNER_HOST_PROD, false, 200);
    let c = client(&f, None, Arc::new(move || tc.load(Ordering::SeqCst)));
    c.epex_day_ahead("2024-06-15T00:00:00Z", "2024-06-16T00:00:00Z", None).await.expect("1");
    c.epex_day_ahead("2024-06-15T00:00:00Z", "2024-06-16T00:00:00Z", None).await.expect("2");
    let token_calls: Vec<Request> = f.calls().into_iter().filter(|x| path_of(x) == "/oauth2/token/").collect();
    assert_eq!(token_calls.len(), 1);
    let form = token_calls[0].body.as_deref().unwrap_or("");
    assert_eq!(token_calls[0].header_value("Content-Type"), Some("application/x-www-form-urlencoded"));
    assert_eq!(form_get(form, "grant_type").as_deref(), Some("client_credentials"));
    assert_eq!(form_get(form, "client_id").as_deref(), Some(CLIENT_ID));
    assert_eq!(form_get(form, "client_secret").as_deref(), Some(CLIENT_SECRET));
    assert_eq!(form_get(form, "scope").as_deref(), Some("read"));
    let get = f.calls().into_iter().find(|x| path_of(x) == "/v3/prices/epex_day_ahead/").expect("get");
    assert_eq!(get.header_value("Authorization"), Some("Bearer tok-1"));
    assert!(!get.timeout.is_zero(), "Zeitgrenze");
    t.fetch_add(3_600_000, Ordering::SeqCst);
    c.epex_day_ahead("2024-06-15T00:00:00Z", "2024-06-16T00:00:00Z", None).await.expect("3");
    assert_eq!(f.calls().iter().filter(|x| path_of(x) == "/oauth2/token/").count(), 2);
}

#[tokio::test]
async fn epex_day_ahead_zeilen_in_dvhub_form() {
    let f = fake(PARTNER_HOST_PROD, false, 200);
    let rows = client(&f, None, Arc::new(|| 0)).epex_day_ahead("2024-06-15T00:00:00Z", "2024-06-16T00:00:00Z", None).await.expect("ok");
    let get = f.calls().into_iter().find(|x| path_of(x) == "/v3/prices/epex_day_ahead/").expect("get");
    assert_eq!(query(&get, "from").as_deref(), Some("2024-06-15T00:00:00Z"));
    assert_eq!(query(&get, "to").as_deref(), Some("2024-06-16T00:00:00Z"));
    assert_eq!(query(&get, "aggregation_type").as_deref(), Some("raw"));
    assert_eq!(rows.len(), 4);
    assert_eq!((rows[0].ts, rows[0].duration_ms, rows[0].eur_mwh, rows[0].ct_kwh), (ms("2024-06-15T00:00:00Z"), 3_600_000, 68.42, 6.842));
    assert_eq!(rows[3].ct_kwh, -0.42);
}

#[tokio::test]
async fn erzeuger_und_verbraucher_reihen() {
    let f = fake(PARTNER_HOST_PROD, false, 200);
    let c = client(&f, None, Arc::new(|| 0));
    let r = range("2024-06-26T00:00:00Z", "2024-06-27T00:00:00Z");
    let one = |wh: f64| vec![EnergyPoint { ts: ms("2024-06-26T00:00:00Z"), duration_ms: 900_000, wh }];
    assert_eq!(c.producer_feed("u-1", "P90000001-1", &r).await.expect("feed"), one(1000.0));
    let feed_call = f.calls().into_iter().find(|x| path_of(x).ends_with("/feed/")).expect("feed");
    assert_eq!(path_of(&feed_call), "/v3/producers/u-1/contracts/P90000001-1/feed/");
    assert_eq!(query(&feed_call, "aggregation_type").as_deref(), Some("raw"));
    assert_eq!(query(&feed_call, "start").as_deref(), Some("2024-06-26T00:00:00Z"));
    assert_eq!(query(&feed_call, "end").as_deref(), Some("2024-06-27T00:00:00Z"));
    assert_eq!(c.producer_forecast("u-1", "P90000001-1", r.start.clone(), r.end.clone()).await.expect("fc"), one(500.0));
    assert_eq!(c.producer_outage_energy("u-1", "P90000001-1", &r).await.expect("out"), one(1000.0));
    let q = c.producer_live_data_quality("u-1", "P90000001-1", r.start.clone(), r.end.clone()).await.expect("q");
    assert_eq!(q[0]["coverage"], 0.98);
    let plant = c.producer_plant_data("u-1", "P90000001-1").await.expect("plant");
    assert_eq!(plant["capacity"], 5000);
    assert_eq!(plant["production_type"], "solar");
    let supply = c.consumer_supply("u-1", "C90000001-1", &r).await.expect("supply");
    assert_eq!(supply.len(), 2, "Liste in der Liste wird flach");
    assert_eq!(supply[1], EnergyPoint { ts: ms("2024-06-01T01:00:00Z"), duration_ms: 3_600_000, wh: 1200.0 });
    let sc = f.calls().into_iter().find(|x| path_of(x).ends_with("/supply/")).expect("supply");
    assert_eq!(path_of(&sc), "/v3/consumers/u-1/contracts/C90000001-1/supply/");
}

#[tokio::test]
async fn pfadteile_werden_kodiert() {
    let f = fake(PARTNER_HOST_PROD, false, 200);
    let _ = client(&f, None, Arc::new(|| 0)).producer_plant_data("../../oauth2", "P1/../x").await;
    let call = f.calls().into_iter().find(|x| path_of(x).contains("plant_data")).expect("call");
    let p = path_of(&call);
    assert!(p.starts_with("/v3/producers/"), "{p}");
    assert!(!p.contains("/../"), "{p}");
}

#[tokio::test]
async fn testserver_waehlbar() {
    let f = fake(PARTNER_HOST_TEST, false, 200);
    let rows =
        client(&f, Some("test"), Arc::new(|| 0)).epex_day_ahead("2024-06-15T00:00:00Z", "2024-06-16T00:00:00Z", None).await.expect("ok");
    assert_eq!(rows.len(), 4);
}

#[tokio::test]
async fn bei_401_einmal_neues_token() {
    let f = fake(PARTNER_HOST_PROD, true, 200);
    let rows = client(&f, None, Arc::new(|| 0)).epex_day_ahead("2024-06-15T00:00:00Z", "2024-06-16T00:00:00Z", None).await.expect("ok");
    assert_eq!(rows.len(), 4);
    assert_eq!(f.calls().iter().filter(|x| path_of(x) == "/oauth2/token/").count(), 2);
}

#[tokio::test]
async fn abgelehnt_auth_ohne_geheimnis_fehlend_ohne_abruf() {
    let f = fake(PARTNER_HOST_PROD, false, 401);
    let e = client(&f, None, Arc::new(|| 0)).epex_day_ahead("a", "b", None).await.unwrap_err();
    assert_eq!(e.code, "auth");
    assert!(!e.message.contains(CLIENT_SECRET));
    let none: Arc<ScriptedFetch> = Arc::new(ScriptedFetch::new(|_, _| Err(FetchError::Network("darf nicht abfragen".into()))));
    let n = LumenazaPartnerClient::new("", "", None, none.clone() as Arc<dyn Fetch>, Arc::new(|| 0));
    assert_eq!(n.epex_day_ahead("a", "b", None).await.unwrap_err().code, "auth");
    assert!(none.calls().is_empty());
}

#[tokio::test]
async fn fehler_400_ist_api_mit_hinweis() {
    let f: Arc<ScriptedFetch> = Arc::new(ScriptedFetch::new(|req, _| {
        Ok(if req.url.contains("/oauth2/token/") {
            Response::json(200, &fix()["token"]["200"])
        } else {
            Response::json(400, &fix()["producer_feed"]["400"])
        })
    }));
    let e = client(&f, None, Arc::new(|| 0)).producer_feed("u", "P1", &range("a", "b")).await.unwrap_err();
    assert_eq!(e.code, "api");
    assert!(e.message.contains("delivery start"), "{}", e.message);
}

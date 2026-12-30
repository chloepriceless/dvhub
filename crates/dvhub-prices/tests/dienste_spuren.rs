//! H-Spuren der Dienste und Routen von `dvhub-prices` (nachgebaute Antworten, nichts geht ins Netz): Day-Ahead-Kette mit
//! Rückfall, Anbieterpreis mit Ablage (nur neue/geänderte Preise), Zugangssperre, Routen-Prüfungen.
#![allow(clippy::unwrap_used)] // Testfälle

use axum::body::to_bytes;
use dvhub_core::{Ctx, FakeClock, Paths, Slice};
use dvhub_prices::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_prices::js::{date_parse, iso};
use dvhub_prices::runtime::{PricesRuntime, install};
use dvhub_prices::store::{MemStore, PriceStore};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;

const T0: &str = "2026-11-11T10:00:00Z";

fn ctx(cfg: Value) -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-p14-{}-{}", std::process::id(), rand_id()));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(date_parse(T0).unwrap())), Paths::for_tests(dir))
}

fn rand_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

fn today_quarters() -> (Vec<i64>, Vec<f64>) {
    let start = date_parse("2026-11-10T23:00:00Z").unwrap() / 1000;
    ((0..96).map(|i| start + i * 900).collect(), (0..96).map(|i| 80.0 + i as f64).collect())
}

async fn call(ctx: &Ctx, m: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let defs = dvhub_prices::routes(ctx);
    let def = defs.iter().find(|d| d.meta.method == m && d.meta.path.as_str() == path).unwrap_or_else(|| panic!("Route {path}"));
    let req =
        http::Request::builder().method(m).uri(path).body(axum::body::Body::from(body.map(|b| b.to_string()).unwrap_or_default())).unwrap();
    let r = def.handler.call(req, ctx.clone()).await;
    let s = r.status();
    let b = to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn day_ahead_rueckfall_auf_energy_charts_scheibe_und_port() {
    let c = ctx(
        json!({ "epex": { "enabled": true, "bzn": "DE-LU", "timezone": "Europe/Berlin" }, "schedule": { "timezone": "Europe/Berlin" } }),
    );
    let (unix, price) = today_quarters();
    let f = Arc::new(ScriptedFetch::new(move |req, _| {
        if req.url.starts_with("https://dvhub.online/api/prices?") {
            return Ok(Response::new(500, "kaputt"));
        }
        if req.url.starts_with("https://api.energy-charts.info/price?bzn=DE-LU&start=2026-11-11&end=2026-11-12") {
            return Ok(Response::json(200, &json!({ "unix_seconds": unix, "price": price })));
        }
        Err(FetchError::Network(format!("unerwartet {}", req.url)))
    }));
    let store = Arc::new(MemStore::default());
    let rt = Arc::new(PricesRuntime::new(&c, f.clone(), Some(store.clone() as Arc<dyn PriceStore>)));
    install(&c, rt.clone());
    let (s, body) = call(&c, Method::POST, "/api/epex/refresh", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body, json!({ "ok": true, "error": null }));
    let st = rt.epex.state();
    assert_eq!(st["activeSource"], "energy_charts");
    assert_eq!(st["data"].as_array().unwrap().len(), 96);
    assert_eq!(st["sourceByDay"], json!({ "2026-11-11": "energy_charts" }));
    assert_eq!(st["data"][0]["ct_kwh"], 8.0);
    assert!(c.events.recent(50).iter().any(|e| e.event == "epex_dvhub_api_fallback"), "Rückfall protokolliert");
    // Scheibe epex mit summary (jetzt = 10:00 UTC = 11:00 Ortszeit → Slot 44)
    let slice = c.state.get(Slice::Epex);
    assert_eq!(slice["summary"]["current"]["eur_mwh"], 124.0);
    assert_eq!(slice["summary"]["todayMin"], 80.0);
    // Port PriceSource
    let ports_rt = dvhub_prices::runtime::RuntimePriceSource(Arc::downgrade(&rt));
    let slots = dvhub_core::ports::PriceSource::slots(&ports_rt, date_parse(T0).unwrap(), date_parse(T0).unwrap() + 3_600_000);
    assert_eq!(slots.len(), 4);
    assert_eq!(slots[0].end_ts_ms - slots[0].ts_ms, 900_000);
    assert_eq!(slots[0].source, "energy_charts");
    // Ablage: Day-Ahead als price_ct_kwh/price_eur_mwh (Schreiben läuft im Hintergrund)
    for _ in 0..50 {
        if store.samples.lock().unwrap().len() >= 192 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(store.samples.lock().unwrap().len(), 192);
    assert_eq!(store.samples.lock().unwrap()[0]["resolutionSeconds"], 900);
}

#[tokio::test]
async fn beide_quellen_leer_ist_ein_fehlschlag() {
    let c = ctx(json!({ "epex": { "enabled": true } }));
    let f = Arc::new(ScriptedFetch::new(|req, _| {
        Ok(if req.url.contains("dvhub.online") {
            Response::json(200, &json!({ "data": [] }))
        } else {
            Response::json(200, &json!({ "unix_seconds": [], "price": [] }))
        })
    }));
    let rt = Arc::new(PricesRuntime::new(&c, f, None));
    rt.epex.fetch_epex_day().await;
    let st = rt.epex.state();
    assert_eq!(st["ok"], false);
    assert_eq!(st["error"], "both price sources returned no slots");
}

fn tibber(prices: Vec<f64>) -> Response {
    let t0 = date_parse("2026-11-11T00:00:00+01:00").unwrap();
    let today: Vec<Value> = prices
        .iter()
        .enumerate()
        .map(|(i, p)| json!({ "startsAt": iso(t0 + i as i64 * 900_000), "total": p, "currency": "EUR" }))
        .collect();
    Response::json(
        200,
        &json!({ "data": { "viewer": { "homes": [{ "id": "h1", "appNickname": "Haus", "currentSubscription": { "status": "running", "priceInfo": { "today": today, "tomorrow": [] } } }] } } }),
    )
}

#[tokio::test]
async fn anbieterpreis_nur_neue_oder_geaenderte_preise_in_die_ablage() {
    let c = ctx(json!({ "userEnergyPricing": { "mode": "provider", "provider": { "name": "tibber", "tibber": { "token": "t" } } } }));
    let round = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let r2 = round.clone();
    let f = Arc::new(ScriptedFetch::new(move |_, _| {
        Ok(if r2.load(std::sync::atomic::Ordering::SeqCst) < 2 {
            tibber(vec![0.30, 0.31, 0.32, 0.33])
        } else {
            tibber(vec![0.30, 0.35, 0.32, 0.33])
        })
    }));
    let store = Arc::new(MemStore::default());
    let rt = Arc::new(PricesRuntime::new(&c, f, Some(store.clone() as Arc<dyn PriceStore>)));
    install(&c, rt.clone());
    let (_, r) = call(&c, Method::POST, "/api/tariff-provider/refresh", None).await;
    assert_eq!(r["ok"], true);
    assert_eq!(r["slots"], 4);
    assert_eq!(r["state"]["provider"], "tibber");
    assert_eq!(r["state"]["dbLoaded"], true);
    assert_eq!(store.samples.lock().unwrap().len(), 4);
    let first_fetched = store.samples.lock().unwrap()[1]["meta"]["fetchedAt"].clone();
    round.store(1, std::sync::atomic::Ordering::SeqCst);
    rt.tariff.refresh("manual").await;
    assert_eq!(store.samples.lock().unwrap()[1]["meta"]["fetchedAt"], first_fetched, "unveränderte Preise nicht neu geschrieben");
    round.store(2, std::sync::atomic::Ordering::SeqCst);
    rt.tariff.refresh("manual").await;
    let s = store.samples.lock().unwrap().clone();
    assert_eq!(s.len(), 4);
    assert_eq!(s[1]["value"], 35.0);
    assert_eq!(s[1]["meta"]["previousCtKwh"], 31.0);
    assert!(s[0]["meta"].get("previousCtKwh").is_none());
    assert_eq!(s[1]["seriesKey"], "tariff_import_ct_kwh");
    assert_eq!(s[1]["scope"], "tariff");
    assert_eq!(s[1]["meta"]["priceBasis"], "gross_total");
    // Speicher: Anbieterpreis je Viertelstunde
    assert_eq!(rt.prices.slot_at_ms(date_parse("2026-11-10T23:15:00Z").unwrap()).unwrap().ct_kwh, 35.0);
}

#[tokio::test]
async fn abgelehnte_zugangsdaten_sperren_sechs_stunden() {
    let c = ctx(json!({ "userEnergyPricing": { "mode": "provider", "provider": { "name": "tibber", "tibber": { "token": "falsch" } } } }));
    let f = Arc::new(ScriptedFetch::always(Response::json(401, &json!({ "message": "unauthorized" }))));
    let rt = Arc::new(PricesRuntime::new(&c, f.clone(), None));
    let r = rt.tariff.refresh("manual").await;
    assert_eq!(r["code"], "auth");
    let r = rt.tariff.refresh("manual").await;
    assert_eq!(r["code"], "auth_blocked");
    assert!(r["error"].as_str().unwrap().contains("2026-11-11T16:00:00.000Z"));
    assert_eq!(f.calls().len(), 1, "gesperrt: kein zweiter Abruf");
    let st = rt.tariff.get_state();
    assert_eq!(st["authBlockedUntil"], "2026-11-11T16:00:00.000Z");
    assert_eq!(st["errorCode"], "auth");
    assert_eq!(st["logging"], "ok");
}

#[tokio::test]
async fn backfill_prueft_datum_und_zone_vor_dem_abruf() {
    let c = ctx(json!({ "epex": { "bzn": "DE-LU" } }));
    let f = Arc::new(ScriptedFetch::new(|req, _| {
        assert_eq!(req.url, "https://dvhub.online/api/backfill");
        assert_eq!(req.body.as_deref(), Some(r#"{"zone":"AT","start":"2024-01-01"}"#));
        Ok(Response::json(200, &json!({ "queued": true })))
    }));
    install(&c, Arc::new(PricesRuntime::new(&c, f.clone(), None)));
    assert_eq!(
        call(&c, Method::POST, "/api/epex/backfill", Some(json!({ "start": "2024-13-45" }))).await,
        (StatusCode::BAD_REQUEST, json!({ "error": "Invalid start date, expected YYYY-MM-DD" }))
    );
    assert_eq!(
        call(&c, Method::POST, "/api/epex/backfill", Some(json!({ "zone": "de-lu" }))).await,
        (StatusCode::BAD_REQUEST, json!({ "error": "Invalid zone format" }))
    );
    assert!(f.calls().is_empty());
    assert_eq!(
        call(&c, Method::POST, "/api/epex/backfill", Some(json!({ "zone": "AT", "start": "2024-01-01" }))).await,
        (StatusCode::OK, json!({ "queued": true }))
    );
}

#[tokio::test]
async fn upstream_fehler_ist_502_und_luox_zustand_ohne_geheimnisse() {
    let c = ctx(json!({ "luox": { "email": "kundin@example.invalid", "password": "geheim" } }));
    let f = Arc::new(ScriptedFetch::always(Response::new(503, "")));
    install(&c, Arc::new(PricesRuntime::new(&c, f, None)));
    assert_eq!(
        call(&c, Method::GET, "/api/epex/zones", None).await,
        (StatusCode::BAD_GATEWAY, json!({ "ok": false, "error": "HTTP 503" }))
    );
    let (s, st) = call(&c, Method::GET, "/api/luox", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(st["state"]["portal"]["configured"], true);
    let text = st.to_string();
    assert!(!text.contains("geheim") && !text.contains("kundin@"));
    let (_, t) = call(&c, Method::POST, "/api/tariff-provider/test", Some(json!({ "name": "nix" }))).await;
    assert_eq!(t, json!({ "ok": false, "code": "not_configured", "error": "Bitte einen Anbieter wählen." }));
    let (s, _) = call(&c, Method::POST, "/api/luox/test", None).await;
    assert_eq!(s, StatusCode::OK);
}

/// node:http meldet Auflösungsfehler als `getaddrinfo <code> <host>` (Prüfstand ohne Netz, 08.12.).
#[tokio::test]
async fn upstream_aufloesungsfehler_wie_node_http() {
    let c = ctx(json!({}));
    let f = Arc::new(ScriptedFetch::new(|_, _| Err(dvhub_prices::fetch::FetchError::Network("EAI_AGAIN".into()))));
    install(&c, Arc::new(PricesRuntime::new(&c, f, None)));
    assert_eq!(
        call(&c, Method::GET, "/api/epex/zones", None).await,
        (StatusCode::BAD_GATEWAY, json!({ "ok": false, "error": "getaddrinfo EAI_AGAIN dvhub.online" }))
    );
    let c = ctx(json!({}));
    let f = Arc::new(ScriptedFetch::new(|_, _| Err(dvhub_prices::fetch::FetchError::Network("ECONNRESET".into()))));
    install(&c, Arc::new(PricesRuntime::new(&c, f, None)));
    assert_eq!(call(&c, Method::GET, "/api/epex/zones", None).await.1["error"], "ECONNRESET");
}

/// Q1: beide Test-Ereignisse tragen den Akteur der Anfrage mit (Node `routes-api.js:5690`/`5727`:
/// `pushLog('tariff_provider_test'|'luox_test', …, actorContext(req))`). Ohne die Rust-Änderung
/// (`ctx.events.push` ohne Absender) ist `actor` None und dieser Test rot.
#[tokio::test]
async fn test_ereignisse_tragen_akteur_mit_ip_und_ua() {
    let c = ctx(json!({}));
    let f = Arc::new(ScriptedFetch::always(Response::new(200, "")));
    install(&c, Arc::new(PricesRuntime::new(&c, f, None)));
    for (m, path, body) in
        [(Method::POST, "/api/tariff-provider/test", Some(json!({ "name": "nix" }))), (Method::POST, "/api/luox/test", None)]
    {
        let defs = dvhub_prices::routes(&c);
        let def = defs.iter().find(|d| d.meta.method == m && d.meta.path.as_str() == path).unwrap_or_else(|| panic!("Route {path}"));
        let mut req = http::Request::builder()
            .method(m)
            .uri(path)
            .header("user-agent", "DVhub-Pruefung/1.0")
            .body(axum::body::Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo("192.0.2.7:41000".parse::<std::net::SocketAddr>().unwrap()));
        def.handler.call(req, c.clone()).await;
    }
    for event in ["tariff_provider_test", "luox_test"] {
        let log = c.events.recent(50);
        let entry = log.iter().rev().find(|e| e.event == event);
        let actor = entry.and_then(|e| e.actor.clone()).expect("Ereignis ohne Absender (Node routes-api.js:5690/5727)");
        assert_eq!(actor.ip.as_deref(), Some("192.0.2.7"));
        assert_eq!(actor.ua.as_deref(), Some("DVhub-Pruefung/1.0"));
    }
}

/// Befund V-PREIS1 (P0): Lücke in der Preisreihe. Der Regeltakt braucht denselben aktuellen Preis wie Node
/// (`epexNowNext().current`: letzter Wert vor „jetzt“), sonst fällt der Negativpreisschutz weg.
#[tokio::test]
async fn aktueller_preis_fuer_den_regeltakt_haelt_bei_luecke_und_bei_fehlgeschlagenem_abruf() {
    use dvhub_core::ports::PriceSource;
    let c = ctx(
        json!({ "epex": { "enabled": true, "bzn": "DE-LU", "timezone": "Europe/Berlin" }, "schedule": { "timezone": "Europe/Berlin" } }),
    );
    let now = date_parse(T0).unwrap();
    // 09:30 +5 ct, 09:45 -3 ct, danach erst 11:00 (Lücke von 75 Minuten ab 09:45); „jetzt“ = 10:00.
    let unix = vec![now / 1000 - 1800, now / 1000 - 900, now / 1000 + 3600];
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail2 = fail.clone();
    let f = Arc::new(ScriptedFetch::new(move |req, _| {
        if fail2.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(Response::new(500, "kaputt"));
        }
        if req.url.starts_with("https://dvhub.online/api/prices?") {
            return Ok(Response::new(500, "kaputt"));
        }
        Ok(Response::json(200, &json!({ "unix_seconds": unix, "price": [50.0, -30.0, 90.0] })))
    }));
    let rt = Arc::new(PricesRuntime::new(&c, f, None));
    install(&c, rt.clone());
    rt.epex.fetch_epex_day().await;
    assert_eq!(rt.epex.state()["ok"], true);
    let src = dvhub_prices::runtime::RuntimePriceSource(Arc::downgrade(&rt));
    assert_eq!(src.current_price(now), Some(-3.0), "Lücke: der letzte Wert gilt weiter, wie Node");
    // Fehlgeschlagener Abruf (Internet weg): Der bekannte Preis gilt weiter, sonst endet der Negativpreis-Schutz mitten in
    // der negativen Stunde und der Planer steht ohne Preise da. Node: `epexNowNext()` war bei ok=false null.
    let slots = src.slots(now - 900_000, now + 7_200_000).len();
    assert!(slots >= 2);
    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    rt.epex.fetch_epex_day().await;
    assert_eq!(rt.epex.state()["ok"], false, "der Fehler bleibt sichtbar");
    assert_eq!(src.current_price(now), Some(-3.0));
    assert_eq!(src.slots(now - 900_000, now + 7_200_000).len(), slots);
    // Ein alter Preis gilt trotzdem nicht: 1 h nach Beginn der letzten Zeile ist er unbekannt.
    assert_eq!(src.current_price(now + 3_600_000 + 3_600_000), None);
}

/// Ausfall über Mitternacht und länger: „heute“ ist immer der Kalendertag, alte Tageswerte erscheinen nicht als heutige. Der Stand
/// selbst (Fenster des letzten gelungenen Abrufs) bleibt.
#[tokio::test]
async fn heute_und_morgen_stimmen_auch_nach_tagen_ohne_internet() {
    let clock = Arc::new(FakeClock::new(date_parse(T0).unwrap()));
    let dir = std::env::temp_dir().join(format!("dvhub-p14-{}-{}", std::process::id(), rand_id()));
    let mut cfg = dvhub_core::empty_config(dir.join("config.json"));
    cfg.effective_config =
        json!({ "epex": { "enabled": true, "bzn": "DE-LU", "timezone": "Europe/Berlin" }, "schedule": { "timezone": "Europe/Berlin" } });
    let c = Ctx::for_tests(cfg, clock.clone(), Paths::for_tests(dir));
    // 11.11. durchgehend 50 €/MWh, 12.11. durchgehend -20 €/MWh.
    let start = date_parse("2026-11-10T23:00:00Z").unwrap() / 1000;
    let unix: Vec<i64> = (0..192).map(|i| start + i * 900).collect();
    let price: Vec<f64> = (0..192).map(|i| if i < 96 { 50.0 } else { -20.0 }).collect();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail2 = fail.clone();
    let f = Arc::new(ScriptedFetch::new(move |req, _| {
        if fail2.load(std::sync::atomic::Ordering::SeqCst) || req.url.starts_with("https://dvhub.online/api/prices?") {
            return Ok(Response::new(500, "kaputt"));
        }
        Ok(Response::json(200, &json!({ "unix_seconds": unix, "price": price })))
    }));
    let rt = Arc::new(PricesRuntime::new(&c, f, None));
    install(&c, rt.clone());
    let summary = |at: &str| rt.epex.now_next(date_parse(at).unwrap());
    rt.epex.fetch_epex_day().await;
    let s = summary(T0);
    assert_eq!((&s["today"], &s["todayMax"], &s["tomorrowMin"]), (&json!("2026-11-11"), &json!(50), &json!(-20)));
    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    // Nach Mitternacht: Der frühere Folgetag ist heute, für morgen gibt es nichts.
    clock.set(date_parse("2026-11-12T10:00:00Z").unwrap());
    rt.epex.fetch_epex_day().await;
    let s = summary("2026-11-12T10:00:00Z");
    assert_eq!((&s["current"]["ct_kwh"], &s["today"], &s["todayMax"]), (&json!(-2), &json!("2026-11-12"), &json!(-20)));
    assert_eq!((&s["tomorrow"], &s["tomorrowMin"], &s["tomorrowNegative"]), (&Value::Null, &Value::Null, &json!(false)));
    let kept = rt.epex.state();
    assert_eq!((&kept["date"], &kept["nextDate"]), (&json!("2026-11-11"), &json!("2026-11-12")));
    // Noch einen Tag später sind alle Preise abgelaufen.
    clock.set(date_parse("2026-11-13T10:00:00Z").unwrap());
    rt.epex.fetch_epex_day().await;
    let s = summary("2026-11-13T10:00:00Z");
    assert_eq!((&s["current"], &s["today"], &s["todayMin"]), (&Value::Null, &json!("2026-11-13"), &Value::Null));
}

/// Kurz nach Mitternacht gilt über eine Lücke hinweg noch die letzte Zeile von gestern. „Heute“ ist trotzdem der neue Tag, und
/// fehlt gerade eine Zeile, verschwinden die Tageswerte nicht.
#[test]
fn heute_haengt_nicht_an_der_geltenden_zeile() {
    let at = |s: &str| date_parse(s).unwrap();
    let row = |ts: &str, day: &str, eur: f64| json!({ "ts": at(ts), "day": day, "eur_mwh": eur, "ct_kwh": eur / 10.0 });
    let rec = json!({ "ok": false, "date": "2026-11-11", "nextDate": "2026-11-12", "data": [
        row("2026-11-11T22:45:00Z", "2026-11-11", 50.0),
        row("2026-11-11T23:30:00Z", "2026-11-12", -20.0),
        row("2026-11-12T12:00:00Z", "2026-11-12", 70.0),
    ] });
    let s = dvhub_prices::epex_fetch::epex_now_next(&rec, at("2026-11-11T23:05:00Z"), "Europe/Berlin");
    assert_eq!((&s["current"]["eur_mwh"], &s["today"], &s["todayMax"]), (&json!(50.0), &json!("2026-11-12"), &json!(70)));
    let s = dvhub_prices::epex_fetch::epex_now_next(&rec, at("2026-11-12T05:00:00Z"), "Europe/Berlin");
    assert_eq!((&s["current"], &s["today"], &s["todayMin"]), (&Value::Null, &json!("2026-11-12"), &json!(-20)));
}

/// Anderes Preisgebiet eingestellt und der Abruf scheitert: Die Preise des alten Gebiets dürfen nicht weitergelten.
#[tokio::test]
async fn preise_des_alten_gebiets_gelten_nach_dem_wechsel_nicht_weiter() {
    use dvhub_core::ports::PriceSource;
    let cfg = |bzn: &str| json!({ "epex": { "enabled": true, "bzn": bzn, "timezone": "Europe/Berlin" }, "schedule": { "timezone": "Europe/Berlin" } });
    let c = ctx(cfg("DE-LU"));
    let now = date_parse(T0).unwrap();
    let unix = vec![now / 1000 - 900, now / 1000];
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail2 = fail.clone();
    let f = Arc::new(ScriptedFetch::new(move |req, _| {
        if fail2.load(std::sync::atomic::Ordering::SeqCst) || req.url.starts_with("https://dvhub.online/api/prices?") {
            return Ok(Response::new(500, "kaputt"));
        }
        Ok(Response::json(200, &json!({ "unix_seconds": unix, "price": [50.0, -30.0] })))
    }));
    let rt = Arc::new(PricesRuntime::new(&c, f, None));
    install(&c, rt.clone());
    rt.epex.fetch_epex_day().await;
    let src = dvhub_prices::runtime::RuntimePriceSource(Arc::downgrade(&rt));
    assert_eq!(src.current_price(now), Some(-3.0));
    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut at = dvhub_core::empty_config(c.paths.config.clone());
    at.effective_config = cfg("AT");
    c.config.publish(at);
    rt.epex.fetch_epex_day().await;
    assert_eq!(rt.epex.state()["ok"], false);
    assert_eq!(src.current_price(now), None);
    assert!(src.slots(now - 900_000, now + 900_000).is_empty());
}

/// Befund V-PREIS3 (P1, ARMv7): ein ZIP mit Offsets nahe 0xFFFFFFFF darf nie in Panik geraten (panic = abort).
#[test]
fn zip_mit_riesigen_offsets_ist_ein_formatfehler() {
    let mut b = vec![0u8; 22 + 46];
    // Zentralverzeichnis am Anfang
    b[0..4].copy_from_slice(&0x0201_4b50u32.to_le_bytes());
    b[42..46].copy_from_slice(&0xffff_fffeu32.to_le_bytes()); // lokaler Header weit hinter dem Ende
    let e = 46;
    b[e..e + 4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
    b[e + 10..e + 12].copy_from_slice(&1u16.to_le_bytes());
    b[e + 16..e + 20].copy_from_slice(&0u32.to_le_bytes());
    assert!(dvhub_prices::xlsx_lite::read_zip_entries(&b, 1 << 20).is_err());
    // Zentralverzeichnis selbst bei 0xFFFFFFFF
    b[e + 16..e + 20].copy_from_slice(&0xffff_ffffu32.to_le_bytes());
    assert!(dvhub_prices::xlsx_lite::read_zip_entries(&b, 1 << 20).is_err());
}

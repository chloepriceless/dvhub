//! Umleitungen wie Node 84694cce: Node-`fetch` (undici) folgt bis zu 20 Umleitungen, `outboundFetch` (node:http) und
//! `redirect: 'manual'` nie. Geprüft wird (1) das Folgen selbst ([`Redirecting`]) und (2) je Aufrufer, ob er folgt –
//! dieselbe Wahl wie die Node-Datei (Tabelle in `docs/abweichungen/P14.md`, A-P14-8).
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_prices::fetch::{Fetch, FetchError, MAX_REDIRECTS, Redirecting, Request, Response, ScriptedFetch};
use dvhub_prices::js::date_parse;
use serde_json::json;
use std::sync::Arc;

fn redirect(status: u16, to: &str) -> Response {
    Response::new(status, "").with_header("Location", to)
}

#[tokio::test]
async fn folgt_nur_mit_follow_und_nach_den_fetch_regeln() {
    // ohne follow: die Umleitung kommt als Antwort zurück (outboundFetch / manual)
    let inner = ScriptedFetch::new(|req, _| Ok(if req.url.ends_with("/a") { redirect(302, "/b") } else { Response::new(200, "ok") }));
    let r = Redirecting(inner);
    let res = r.fetch(Request::get("https://x.example/a", 1000)).await.unwrap();
    assert_eq!(res.status, 302);
    assert_eq!(r.0.calls().len(), 1);

    // mit follow: relative Location, 302 bei POST → GET ohne Körper und ohne Körper-Kopfzeilen
    let res = r
        .fetch(Request::post("https://x.example/a", "{}", 1000).header("Content-Type", "application/json").header("Accept", "x").follow())
        .await
        .unwrap();
    assert_eq!(res.text(), "ok");
    let c = r.0.calls();
    let last = c.last().unwrap();
    assert_eq!((last.method.as_str(), last.url.as_str(), last.body.clone()), ("GET", "https://x.example/b", None));
    assert_eq!(last.headers, vec![("Accept".to_string(), "x".to_string())]);
    assert!(c.iter().all(|q| !q.follow), "jeder Schritt einzeln");
}

#[tokio::test]
async fn umleitung_307_behaelt_methode_und_koerper_303_wird_get() {
    let inner = ScriptedFetch::new(|req, _| {
        Ok(match req.url.as_str() {
            "https://x.example/p" => redirect(307, "https://x.example/q"),
            "https://x.example/s" => redirect(303, "https://x.example/q"),
            _ => Response::new(200, ""),
        })
    });
    let r = Redirecting(inner);
    r.fetch(Request::post("https://x.example/p", "k=v", 1000).follow()).await.unwrap();
    let q = r.0.calls()[1].clone();
    assert_eq!((q.method.as_str(), q.body.as_deref()), ("POST", Some("k=v")));
    r.fetch(Request::post("https://x.example/s", "k=v", 1000).follow()).await.unwrap();
    let q = r.0.calls()[3].clone();
    assert_eq!((q.method.as_str(), q.body.as_deref()), ("GET", None));
}

#[tokio::test]
async fn anderer_ursprung_ohne_zugangsdaten_gleicher_ursprung_mit() {
    let inner = ScriptedFetch::new(|req, _| {
        Ok(match req.url.as_str() {
            "https://a.example/1" => redirect(301, "/2"),
            "https://a.example/2" => redirect(308, "https://b.example/3"),
            _ => Response::new(200, ""),
        })
    });
    let r = Redirecting(inner);
    r.fetch(
        Request::get("https://a.example/1", 1000)
            .header("Authorization", "Bearer t")
            .header("Cookie", "c=1")
            .header("Accept", "x")
            .follow(),
    )
    .await
    .unwrap();
    let c = r.0.calls();
    assert_eq!(c[1].header_value("authorization"), Some("Bearer t"), "gleicher Ursprung behält sie");
    assert_eq!(c[2].url, "https://b.example/3");
    assert_eq!((c[2].header_value("authorization"), c[2].header_value("cookie"), c[2].header_value("accept")), (None, None, Some("x")));
}

#[tokio::test]
async fn zwanzig_umleitungen_gehen_die_einundzwanzigste_nicht() {
    let chain = |n: usize| {
        Redirecting(ScriptedFetch::new(move |req, _| {
            let i: usize = req.url.rsplit('/').next().unwrap().parse().unwrap();
            Ok(if i < n { redirect(302, &format!("/{}", i + 1)) } else { Response::new(200, "ende") })
        }))
    };
    assert_eq!(chain(MAX_REDIRECTS).fetch(Request::get("https://x.example/0", 1000).follow()).await.unwrap().text(), "ende");
    assert_eq!(
        chain(MAX_REDIRECTS + 1).fetch(Request::get("https://x.example/0", 1000).follow()).await.unwrap_err(),
        FetchError::Network("redirect count exceeded".into())
    );
    // ohne Location: die 3xx-Antwort selbst; fremdes Schema: Fehler
    let r = Redirecting(ScriptedFetch::new(|req, _| {
        Ok(if req.url.ends_with("/n") { Response::new(302, "") } else { redirect(302, "ftp://x.example/f") })
    }));
    assert_eq!(r.fetch(Request::get("https://x.example/n", 1000).follow()).await.unwrap().status, 302);
    assert!(r.fetch(Request::get("https://x.example/f", 1000).follow()).await.is_err());
}

// ── Wer folgt (wie die Node-Datei) ───────────────────────────────────────────

fn recorder() -> Arc<ScriptedFetch> {
    Arc::new(ScriptedFetch::new(|_, _| Ok(Response::new(500, "{}"))))
}

fn follows(f: &ScriptedFetch, url_part: &str) -> Vec<bool> {
    f.calls().iter().filter(|c| c.url.contains(url_part)).map(|c| c.follow).collect()
}

#[tokio::test]
async fn aufrufer_folgen_wie_in_node() {
    let now = date_parse("2026-11-11T10:00:00Z").unwrap();
    // Tibber + LichtBlick (globalThis.fetch): folgen
    let f = recorder();
    let _ = dvhub_prices::tibber_client::fetch_tibber_prices(f.as_ref(), "t", "").await;
    let _ = dvhub_prices::lichtblick_client::fetch_lichtblick_prices(f.as_ref(), "a@b.invalid", "pw", None, None, &move || now).await;
    assert!(!f.calls().is_empty() && f.calls().iter().all(|c| c.follow), "Tibber/LichtBlick");

    // Lumenaza-Partner (globalThis.fetch): folgt
    let f = recorder();
    let p = dvhub_prices::luox_partner_client::LumenazaPartnerClient::new("id", "sec", None, f.clone(), Arc::new(move || now));
    let _ = p.epex_day_ahead("2026-11-11", "2026-11-12", None).await;
    assert!(!f.calls().is_empty() && f.calls().iter().all(|c| c.follow), "Partner");

    // LUOX-Portal: Anmeldeseite folgt, Anmeldung/Erneuern/Abrufe `redirect: 'manual'`
    let f = Arc::new(ScriptedFetch::new(|req, _| {
        Ok(if req.method == "GET" {
            Response::new(200, r#"<input name="csrfmiddlewaretoken" value="tok">"#).with_header("set-cookie", "csrftoken=c; Path=/")
        } else {
            Response::new(401, "{}")
        })
    }));
    let c = dvhub_prices::luox_client::LuoxPortalClient::new("a@b.invalid", "pw", None, f.clone(), Arc::new(move || now), None);
    let _ = c.ensure_token().await;
    let calls = f.calls();
    assert!(calls.len() >= 2, "{calls:?}");
    assert!(calls[0].follow, "Anmeldeseite");
    assert!(calls[1..].iter().all(|c| !c.follow), "Anmeldung manual");

    // Marktwerte: dvhub.online nie (outboundFetch), netztransparenz/Energy-Charts ja
    let f = recorder();
    let _ = dvhub_prices::market_values::fetch_solar_market_values(
        f.as_ref(),
        f.as_ref(),
        Some(&json!(2026)),
        Some("https://dvhub.online"),
        now,
    )
    .await;
    assert_eq!(follows(&f, "dvhub.online"), [false]);
    assert_eq!(follows(&f, "netztransparenz"), [true]);
    assert_eq!(follows(&f, "energy-charts"), [true, true]);

    // Anzulegende Werte: BNetzA direkt ja, dvhub.online nein
    let f = recorder();
    let _ = dvhub_prices::applicable_values::fetch_bundesnetzagentur_reference_data(f.as_ref(), None).await;
    let _ = dvhub_prices::applicable_values::fetch_central_reference_data(f.as_ref(), "https://dvhub.online").await;
    assert_eq!(follows(&f, "bundesnetzagentur"), [true]);
    assert_eq!(follows(&f, "dvhub.online"), [false]);
}

#[tokio::test]
async fn day_ahead_dvhub_online_nein_energy_charts_ja() {
    let mut c = dvhub_core::empty_config(std::env::temp_dir().join(format!("dvhub-p14-uml-{}", std::process::id())).join("config.json"));
    c.effective_config = json!({ "epex": { "enabled": true, "bzn": "DE-LU" } });
    let ctx = dvhub_core::Ctx::for_tests(
        c,
        Arc::new(dvhub_core::FakeClock::new(date_parse("2026-11-11T10:00:00Z").unwrap())),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p14-uml-{}", std::process::id()))),
    );
    let f = recorder();
    let rt = dvhub_prices::runtime::PricesRuntime::new(&ctx, f.clone(), None);
    rt.epex.fetch_epex_day().await;
    assert!(follows(&f, "dvhub.online").iter().all(|x| !x) && !follows(&f, "dvhub.online").is_empty());
    assert!(follows(&f, "energy-charts").iter().all(|x| *x) && !follows(&f, "energy-charts").is_empty());
    // Preisprognose (outboundFetch): nein
    rt.outlook.fetch_once().await;
    assert!(f.calls().last().is_some_and(|c| !c.follow && c.url.contains("dvhub.online")));
}

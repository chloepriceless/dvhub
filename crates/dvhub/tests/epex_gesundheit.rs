//! EPEX-Gesundheit über den echten Dienstweg (A-P14-7): Node `epex-fetch.js:266` meldet je Erfolg
//! `ctx.healthTracker?.recordSample('epex', { latencyMs: Date.now() - __t0, success: true })`, der Fehlerpfad am
//! äußeren `catch` (`:279`, Kommentar „partial / fallback failures still produce one sample per attempt") meldet
//! `success: false`. Rust: der Haken `EpexHooks::health` läuft über den Port `IntegrationHealthSink`
//! (`crates/dvhub-prices/src/runtime.rs`), den `serve` mit dem `dvhub-api`-Adapter `P15IntegrationHealthSink` auf
//! `dvhub_api::integrations_health::record_sample("epex", …)` einsetzt. War der Haken nicht verdrahtet
//! (`health: None`), gab es nie eine Probe („no_samples"). Der Dienst kommt wie in `serve::package_services` aus
//! `dvhub_prices::services` (das Binary hat keine Bibliothek, der Integrationstest kann den serve-Adapter nicht
//! direkt importieren; er wird hier zeilengetreu nachgebildet und in denselben Port eingesetzt). Attrappe statt
//! Netz (`ScriptedFetch`), nichts verlässt den Prozess.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_prices::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_prices::js::date_parse;
use dvhub_prices::runtime::{PricesRuntime, install};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const T0: &str = "2026-11-11T10:00:00Z"; // Berlin (CET): lokaler Tag 2026-11-11

/// Nachbildung des `dvhub-api`-Adapters `P15IntegrationHealthSink` aus `crates/dvhub/src/serve.rs` (Zeilen mit
/// `impl dvhub_core::ports::IntegrationHealthSink for P15IntegrationHealthSink`): nur System `"epex"`, gemünzt auf
/// `integrations_health::record_sample` mit `latency_ms`/`success` wie Node `{ latencyMs, success }`.
struct P15IntegrationHealthSink(Ctx);

impl dvhub_core::ports::IntegrationHealthSink for P15IntegrationHealthSink {
    fn record(&self, system: &str, ok: bool, latency_ms: i64) {
        if system != "epex" {
            return;
        }
        dvhub_api::integrations_health::record_sample(
            system,
            &dvhub_api::integrations_health::Sample {
                latency_ms: Some(latency_ms as f64),
                success: Some(ok),
                firmware: None,
                every_ms: None,
            },
            self.0.clock.now_ms(),
        );
    }
}

/// Antwort der dvhub-Preis-API (`fetch_dvhub_api`): je Tag eine Zeile (Tag 2026-11-11 und 2026-11-12, Berlin).
fn price_body() -> Value {
    json!({ "data": [
        { "ts": date_parse("2026-11-11T12:00:00Z").unwrap(), "price": 65.0 },
        { "ts": date_parse("2026-11-12T12:00:00Z").unwrap(), "price": 42.5 },
    ] })
}

/// Tracker-Leseweg (wie `GET /api/integrations/health` und `integrations_status_payload`:
/// `integrations_health::tracker().snapshot`): wartet bis `ready` auf die `epex`-Zeile, sonst `None` (Prüffrist).
async fn warte_epex_probe(ctx: &Ctx, ready: impl Fn(&serde_json::Map<String, Value>) -> bool) -> Option<Value> {
    for _ in 0..500 {
        let snap = dvhub_api::integrations_health::tracker().snapshot(ctx.clock.now_ms());
        if let Some(Value::Object(e)) = snap.get("epex")
            && ready(e)
        {
            return Some(Value::Object(e.clone()));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

#[tokio::test]
async fn dienst_epex_meldet_je_abruf_eine_gesundheitsprobe() {
    let t0 = date_parse(T0).unwrap();
    let dir = std::env::temp_dir().join(format!("dvhub-epex-gesundheit-{}", std::process::id()));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = json!({ "epex": { "enabled": true } });
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(t0)), Paths::for_tests(&dir));
    // Wie `serve::build_ctx`: `ctx.ports.integration_health.install(Arc::new(P15IntegrationHealthSink(…)))`.
    ctx.ports.integration_health.install(Arc::new(P15IntegrationHealthSink(ctx.clone())));
    // Nur der erste dvhub.online-Abruf ist erfolgreich, alle weiteren (und alles andere) scheitern am Netz.
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&hits);
    let f = Arc::new(ScriptedFetch::new(move |req, _| {
        if req.url.starts_with("https://dvhub.online/api/prices") && seen.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(Response::json(200, &price_body()));
        }
        Err(FetchError::Network("ECONNREFUSED".into()))
    }));
    let rt = Arc::new(PricesRuntime::new(&ctx, f, None));
    install(&ctx, Arc::clone(&rt));
    // Dienst-Takt: der Start von `prices` ruft `fetch_epex_day` sofort auf (Node `setupEpex`).
    for s in dvhub_prices::services(&ctx).into_iter().filter(|s| s.name() == "prices") {
        s.start(ctx.clone()).await.unwrap();
    }
    // Erste Probe (Erfolg, Node `epex-fetch.js:266`): mit Laufzeit, kein Fehler gezählt.
    let ok = warte_epex_probe(&ctx, |e| e.get("lastSampleAt").is_some_and(Value::is_string)).await;
    let ok = ok.expect("Erfolgs-Probe: der Health-Haken muss je Abruf feuern (vor der Verdrahtung: keine, no_samples)");
    assert_ne!(ok["statusReason"], "no_samples");
    assert!(ok["latencyMs"].is_number(), "Probe mit Laufzeit (latency_ms): {ok}");
    assert_eq!(ok["errors24h"], 0, "Erfolgsabruf zählt keinen Fehler: {ok}");
    assert_eq!(rt.epex.state()["ok"], json!(true));
    // Zweite Probe (Fehler, Node `epex-fetch.js:279`): derselbe Einstieg wie der 15-Minuten-Takt
    // (`tick` → `fetch_epex_day`); die Uhr steht, die Due-Prüfung schlägt daher nicht erneut an.
    rt.epex.fetch_epex_day().await;
    let st = rt.epex.state();
    assert_eq!(st["ok"], json!(false), "zweiter Abruf muss fehlschlagen: {st}");
    let bad = warte_epex_probe(&ctx, |e| e["errors24h"] == json!(1)).await;
    let bad = bad.expect("Fehler-Probe: auch der Fehlerpfad meldet je Versuch eine Probe");
    assert_eq!(bad["errors24h"], 1, "genau eine Fehlers Stichprobe: {bad}");
    assert!(bad["latencyMs"].is_number(), "Fehler-Probe mit Laufzeit: {bad}");
    assert!(bad["lastSampleAt"].is_string());
}

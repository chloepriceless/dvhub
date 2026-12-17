//! Beleg A-P13-15 (`docs/abweichungen/P13.md`): die Kennzahl `forecastAgeSeconds` (`/metrics`) wird bei JEDEM Bau
//! einer Prognose-Antwort gesetzt, wie Node `services/forecast/index.js:449-459` – :454
//! `const lastFetchAt = state.forecast?.pv?.lastFetchAt`, :455
//! `const pvModelLabel = state.forecast?.pv?.model || cfg.forecast?.pv?.model || 'solcast'`, :456-457
//! `if (lastFetchAt) forecastAgeSeconds.set({ model: pvModelLabel }, Math.max(0, (Date.now() - lastFetchAt) / 1000))`;
//! Gauge-Deklaration `routes-api.js:235`; `meta.pvModel` nutzt dieselbe Kette (:483).
//!
//! Echter Dienstweg wie `preisprognose_port.rs`: [`ForecastRuntime`] (derselbe wie `GET /api/forecast`, der Dienst
//! `forecast` aus `dvhub_forecast::services`) mit festgestellter (u. a. springender) Uhr, [`Hooks`] aus
//! [`dvhub_forecast::forecast::hooks_from_ctx`] (wie `dvhub serve`), Attrappe statt Netz (`ScriptedFetch`) – nichts
//! verlässt den Prozess, keine Datenbank nötig (`telemetry.historyImport.vrmToken` und `ctx.db` fehlen, wie in Node
//! ohne VRM-Token). Der Zustandszweig ist bewusst **nicht** Forecast.Solar, sondern **pvnode**
//! (`state.forecast.pv.model = "pvnode"`, `lastFetchAt` gesetzt): wer pvnode fährt, bekam vorher nie einen Wert.
//!
//! Teil 1 nimmt den Aufruf über den Port `ForecastAgeSink` mit einer aufzeichnenden Attrappe ab; Teil 1b prüft das
//! wachsende Alter; Teil 2/3 setzen die `dvhub-api`-Seite (Adapter wie `serve::P15ForecastAge` →
//! `dvhub_api::metrics::forecast_age_set`, das Binary selbst ist nicht importierbar) und lesen die echte
//! `/metrics`-Ausgabe wie der Inline-Test `crates/dvhub-api/src/metrics.rs` (`format_wie_prom_client`):
//! `dvhub_forecast_age_seconds{model="pvnode"} > 0`. Vor der Nachbesserung (Setzer nur am
//! Forecast.Solar-Servicioaufruf, `install_forecast_age`/`publish_forecast_age`) war der Port hier ungenutzt → ROT.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_core::ports::ForecastAgeSink;
use dvhub_core::{Clock, Ctx, Paths};
use dvhub_forecast::env::{self, Env};
use dvhub_forecast::fetch::{Response, ScriptedFetch};
use dvhub_forecast::forecast::{ForecastRuntime, db_from_ctx, hooks_from_ctx, total_mb};
use dvhub_forecast::vrm_forecast::PortSites;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

/// Festgestellte Uhr: liefert je Aufruf denselben Takt vor und springt um `step` ms weiter, damit „Zeit seit dem
/// letzten Abruf“ (`Math.max(0, (Date.now() - lastFetchAt) / 1000)`) deterministisch > 0 und wachsend wird.
#[derive(Default)]
struct TickingClock {
    ms: AtomicI64,
    step: AtomicI64,
}

impl TickingClock {
    fn new(start_ms: i64, step_ms: i64) -> Self {
        Self { ms: AtomicI64::new(start_ms), step: AtomicI64::new(step_ms) }
    }
    /// Um exakt `ms` ms weiterstellen.
    fn advance(&self, ms: i64) {
        self.ms.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for TickingClock {
    fn now_ms(&self) -> i64 {
        self.ms.fetch_add(self.step.load(Ordering::SeqCst), Ordering::SeqCst)
    }
}

/// Aufzeichnender Port **und** die `dvhub-api`-Seite wie `serve::P15ForecastAge` (das Binary hat keine Bibliothek):
/// `dvhub_api::metrics::forecast_age_set`, damit die echte `/metrics`-Ausgabe prüfbar bleibt.
#[derive(Default)]
struct RecordingAgeSink(Mutex<Vec<(String, f64)>>);

impl ForecastAgeSink for RecordingAgeSink {
    fn set(&self, model: &str, seconds: f64) {
        self.0.lock().unwrap().push((model.to_string(), seconds));
        dvhub_api::metrics::forecast_age_set(model, seconds);
    }
}

impl RecordingAgeSink {
    fn calls(&self) -> Vec<(String, f64)> {
        self.0.lock().unwrap().clone()
    }
}

/// Der Gauge in der echten `/metrics`-Ausgabe (`dvhub_forecast_age_seconds{model="…"}`).
fn gauge(out: &str, model: &str) -> Option<f64> {
    let prefix = format!("dvhub_forecast_age_seconds{{model=\"{model}\"}} ");
    out.lines().find(|l| l.starts_with(&prefix)).map(|l| l.rsplit(' ').next().unwrap_or_default().parse::<f64>().unwrap_or(f64::NAN))
}

/// Ein pvnode-Zustand: Modell `pvnode`, `lastFetchAt` in der Vergangenheit, eine Prognosereihe.
fn pvnode_state(last_fetch_at_ms: i64) -> Value {
    json!({
        "lastFetchAt": last_fetch_at_ms,
        "model": "pvnode",
        "confidence": 0.6,
        "data": [
            { "ts": last_fetch_at_ms + 3_600_000, "powerW": 1200.0, "confidence": 0.6 },
            { "ts": last_fetch_at_ms + 3_600_600, "powerW": 1500.5, "confidence": 0.6 }
        ]
    })
}

#[tokio::test]
async fn forecast_age_wird_aus_dem_prognose_dienst_gesetzt() {
    let dir = std::env::temp_dir().join(format!("dvhub-p13-forecast-age-{}", std::process::id()));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    // Ohne `forecast.pv.model` gilt der Node-Rückfall `'solcast'` (services/forecast/index.js:455); der
    // Zustandszweig („pvnode“) soll gewinnen wie Node `state.forecast?.pv?.model || …`.
    c.effective_config = json!({
        "forecast": { "location": { "latitude": 52.52, "longitude": 13.404 } },
        "userEnergyPricing": { "pvPlants": [ { "kwp": 8.0 } ] }
    });
    let t0: i64 = 1_800_000_000_000;
    let clock = Arc::new(TickingClock::new(t0, 1_000));
    let ctx = Ctx::for_tests(c, Arc::clone(&clock) as Arc<dyn Clock>, Paths::for_tests(&dir));

    // Verdrahtung wie `dvhub serve`: Port mit der aufzeichnenden Umsetzung belegen; die Haken kommen aus dem
    // `Ctx` (`hooks_from_ctx`), der Port also austauschbar (kein prozessweites `OnceLock`).
    let recorder = Arc::new(RecordingAgeSink::default());
    ctx.ports.forecast_age.install(Arc::clone(&recorder) as Arc<dyn ForecastAgeSink>);
    let f = Arc::new(ScriptedFetch::always(Response::json(200, &pvnode_state(t0))));
    let rt = ForecastRuntime::new(
        Env::from_ctx(&ctx),
        db_from_ctx(&ctx),
        Arc::clone(&f) as Arc<dyn dvhub_forecast::fetch::Fetch>,
        total_mb(),
        Arc::new(PortSites(ctx.ports.vrm_site.clone())),
        hooks_from_ctx(&ctx),
    );

    // Der PV-Zustand wie nach einem erfolgreichen pvnode-Abruf (`state.forecast.pv`).
    env::lock(&rt.state)["pv"] = pvnode_state(t0);

    // Teil 1: Bau einer Prognose-Antwort → der Port bekommt Modell und Alter (> 0, `Math.max(0, …)`). Vor der
    // Änderung (Setzer nur in `forecast_solar`, nie aufgerufen) blieb der Portstill → rot.
    let resp = rt.build_forecast_response().await;
    assert_eq!(resp["ok"], json!(true), "Antwort wie Node");
    assert_eq!(resp["meta"]["pvModel"], json!("pvnode"), "Zustandsmodell wie Node :455/:483");
    assert_eq!(resp["pv"]["slots"].as_array().map(|a| a.len()), Some(2), "pvnode-Reihe steht in der Antwort");
    let calls = recorder.calls();
    assert_eq!(calls.len(), 1, "genau ein Aufruf je Prognose-Antwort – {calls:?}");
    let (model, seconds) = &calls[0];
    assert_eq!(model, "pvnode", "Node :455 nimmt das Zustandsmodell, nicht Forecast.Solar");
    assert!(*seconds > 0.0, "Alter > 0 (Node: Math.max(0, (Date.now() - lastFetchAt)/1000)): {seconds}");

    // Teil 1b: Uhr +120 s, zweiter Antwortbau. Der Port muss das echte, wachsende Alter melden (>= 120 s): Node
    // `services/forecast/index.js:449-459` setzt den Gauge bei JEDEM `buildForecastResponse` (:457
    // `forecastAgeSeconds.set({model}, Math.max(0, (Date.now() - lastFetchAt)/1000))`), nicht nur beim Abruf.
    clock.advance(120_000);
    let again = rt.build_forecast_response().await;
    assert_eq!(again["ok"], json!(true));
    let calls_after = recorder.calls();
    assert!(calls_after.len() > calls.len(), "zweiter Bau meldet das Alter über den Port – {calls_after:?}");
    let (model_t, age_t) = calls_after.last().expect("Meldung vorhanden");
    assert_eq!(model_t, "pvnode", "Label bleibt das Zustandsmodell");
    assert!(*age_t >= 120.0, "Alter wächst zwischen den Antwortsbauten (>= 120 s nach +120 s Uhr): {age_t}");
    assert!(*age_t > *seconds, "das Alter ist wachsend: {age_t} > {seconds}");

    // Teil 2: die echte `/metrics`-Ausgabe (`dvhub-api`-Seite über denselben Port, wie `serve::P15ForecastAge`).
    let metrics = dvhub_api::metrics::render(&dvhub_api::metrics::ProcStats::default(), 0.0);
    let pvnode_gauge = gauge(&metrics, "pvnode").unwrap_or_else(|| panic!("Gauge fehlt in /metrics:\n{metrics}"));
    assert!(pvnode_gauge > 0.0, "dvhub_forecast_age_seconds{{model=\"pvnode\"}} > 0, ist aber {pvnode_gauge}");
    assert_eq!(gauge(&metrics, "solcast"), None, "ohne Solcast-Zweig steht der Gauge nicht auf `solcast`");

    // Teil 3: ohne Zustandsmodell greift die Modell-Kette von Node :455 auf `cfg.forecast.pv.model` (fehlt) und
    // dann `'solcast'` zurück.
    env::lock(&rt.state)["pv"]["model"] = json!(null);
    rt.build_forecast_response().await;
    let calls_f = recorder.calls();
    let (model_f, age_f) = calls_f.last().expect("Meldung vorhanden");
    assert_eq!(model_f, "solcast", "Node-Rückfall ohne cfg.forecast.pv.model");
    assert!(*age_f >= *age_t, "das Alter bleibt wachsend: {age_f} >= {age_t}");
    let metrics_f = dvhub_api::metrics::render(&dvhub_api::metrics::ProcStats::default(), 0.0);
    let solcast_gauge = gauge(&metrics_f, "solcast").unwrap_or_else(|| panic!("Gauge fehlt in /metrics:\n{metrics_f}"));
    assert!(solcast_gauge > 0.0, "dvhub_forecast_age_seconds{{model=\"solcast\"}} > 0, ist aber {solcast_gauge}");

    // Ohne `lastFetchAt` (Node :456 `if (lastFetchAt)`) bleibt der Gauge stehen: kein neuer Aufruf.
    let vorher = recorder.calls().len();
    env::lock(&rt.state)["pv"]["lastFetchAt"] = json!(null);
    rt.build_forecast_response().await;
    assert_eq!(recorder.calls().len(), vorher, "ohne lastFetchAt keine Meldung wie Node");
}

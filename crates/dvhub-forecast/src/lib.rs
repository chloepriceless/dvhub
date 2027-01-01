//! `dvhub-forecast` – PV-Anbieter, Wetter, Ensemble, Lastprognose, pvlib-Teilmenge.
//!
//! **Besitz: `dvhub-forecast`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
//! Moduldatei steht für eine Node-Datei @84694cce, damit kein Paket `lib.rs` oder `Cargo.toml` eines anderen
//! anfassen muss. Neue externe Abhängigkeiten nur in Absprache mit `dvhub`.
//!
//! Andocken an das Gerüst (`dvhub serve`, Crate `dvhub`):
//! * [`routes`] – die HTTP-Routen dieses Pakets (Pfad/Methode/Auth wie `schema/routes.json`). Routen
//!   aus `schema/routes.json`, die noch kein Paket liefert, beantwortet das Gerüst mit 501 `not_yet_ported`.
//! * [`services`] – die Dienste dieses Pakets (Start-Phase und Stopp-Stufe siehe `dvhub_core::service`).
//! * Ports, die dieses Paket anbietet, setzt es in [`services`] bzw. im eigenen Dienst-Start in `ctx.ports` ein.
//!
//! | Modul | Node-Vorlage |
//! |---|---|
//! | [`accuracy_tracker`] | `services/forecast/accuracy-tracker.js` |
//! | [`effective_pv`] | `services/forecast/effective-pv.js` |
//! | [`ensemble`] | `services/forecast/ensemble.js` |
//! | [`fog_correction`] | `services/forecast/fog-correction.js` |
//! | [`forecast_snapshots`] | `services/forecast/forecast-snapshots.js` |
//! | [`forecast_solar`] | `services/forecast/forecast-solar.js` |
//! | [`forecast_store`] | `services/forecast/forecast-store.js` |
//! | [`forecast`] | `services/forecast/index.js` |
//! | [`inspector`] | `services/forecast/inspector.js` |
//! | [`load_bias_corrector`] | `services/forecast/load-bias-corrector.js` |
//! | [`load_forecast`] | `services/forecast/load-forecast.js` |
//! | [`mqtt_weather`] | `services/forecast/mqtt-weather.js` |
//! | [`open_meteo_archive`] | `services/forecast/open-meteo-archive.js` |
//! | [`open_meteo_solar`] | `services/forecast/open-meteo-solar.js` |
//! | [`pv_forecast`] | `services/forecast/pv-forecast.js` |
//! | [`pv_intraday_correction`] | `services/forecast/pv-intraday-correction.js` |
//! | [`pv_provider_setup`] | `services/forecast/pv-provider-setup.js` |
//! | [`pvnode_backfill`] | `services/forecast/pvnode-backfill.js` |
//! | [`pvnode_client`] | `services/forecast/pvnode-client.js` |
//! | [`pvnode_plans`] | `services/forecast/pvnode-plans.js` |
//! | [`pvnode_quota`] | `services/forecast/pvnode-quota.js` |
//! | [`solcast_client`] | `services/forecast/solcast-client.js` |
//! | [`vrm_forecast`] | `services/forecast/vrm-forecast.js` |
//! | [`weather_fetch`] | `services/forecast/weather-fetch.js` |
//! | [`sun_times_cache`] | `sun-times-cache.js` |
//! | [`fog_mode`], [`fog_guard`] | nur 1.1: Nebelmodus der PV-Prognose (A-P13-51) |
//! | [`sun_times_compute`] | `sun-times-compute.js` |
//! | [`pvlib`] | `services/python-bridge/scripts/pv_forecast.py` – native pvlib-Teilmenge (A-P13-1), Sonnentabellen in `spa_tables` |
//! | [`statsforecast`] | `services/python-bridge/scripts/load_forecast_sf.py` – bewusst nicht nachgebaut (A-P13-2) |
//! | [`routes`] | `routes-api.js (/api/forecast/* ohne Plan-Teile, /api/admin/accuracy-backfill)` |

pub mod accuracy_tracker;
pub mod effective_pv;
pub mod ensemble;
pub mod env;
pub mod fetch;
pub mod fog_correction;
pub mod fog_guard;
pub mod fog_mode;
pub mod forecast;
pub mod forecast_snapshots;
pub mod forecast_solar;
pub mod forecast_store;
pub mod house_load;
pub mod inspector;
pub mod js;
pub mod load_bias_corrector;
pub mod load_forecast;
pub mod mqtt_weather;
pub mod open_meteo_archive;
pub mod open_meteo_solar;
pub mod pv_forecast;
pub mod pv_intraday_correction;
pub mod pv_learning;
// Anschluss-Absicht der Intraday-Korrektur: einziger korrekter Produktions-Aufrufer ist der Rust-Pendant von
// services/forecast/index.js -> buildForecastResponse (crate::forecast; Node-Vorlage L19–20), der außerhalb der
// Dateiliste des Auftrags liegt, der das Modul angelegt hat (Folgetag-Auftrag). Bis dahin öffentliche API,
// hier re-exportiert (echte Referenz); Detail-Begründung im Modul-Header von pv_intraday_correction.
pub use pv_intraday_correction::correct_pv_forecast;
pub mod pv_provider_setup;
pub mod pvlib;
pub mod pvnode_backfill;
pub mod pvnode_client;
pub mod pvnode_plans;
pub mod pvnode_quota;
pub mod radiation;
pub mod routes;
pub mod solcast_client;
#[allow(clippy::all)]
pub mod spa_tables;
pub mod sql;
pub mod statsforecast;
pub mod sun_times_cache;
pub mod sun_times_compute;
pub mod tz;
pub mod vrm_forecast;
pub mod weather_fetch;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P13";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("accuracy_tracker", "services/forecast/accuracy-tracker.js"),
    ("effective_pv", "services/forecast/effective-pv.js"),
    ("ensemble", "services/forecast/ensemble.js"),
    ("fog_correction", "services/forecast/fog-correction.js"),
    ("forecast_snapshots", "services/forecast/forecast-snapshots.js"),
    ("forecast_solar", "services/forecast/forecast-solar.js"),
    ("forecast_store", "services/forecast/forecast-store.js"),
    ("forecast", "services/forecast/index.js"),
    ("inspector", "services/forecast/inspector.js"),
    ("load_bias_corrector", "services/forecast/load-bias-corrector.js"),
    ("load_forecast", "services/forecast/load-forecast.js"),
    ("mqtt_weather", "services/forecast/mqtt-weather.js"),
    ("open_meteo_archive", "services/forecast/open-meteo-archive.js"),
    ("open_meteo_solar", "services/forecast/open-meteo-solar.js"),
    ("pv_forecast", "services/forecast/pv-forecast.js"),
    ("pv_intraday_correction", "services/forecast/pv-intraday-correction.js"),
    ("pv_provider_setup", "services/forecast/pv-provider-setup.js"),
    ("pvnode_backfill", "services/forecast/pvnode-backfill.js"),
    ("pvnode_client", "services/forecast/pvnode-client.js"),
    ("pvnode_plans", "services/forecast/pvnode-plans.js"),
    ("pvnode_quota", "services/forecast/pvnode-quota.js"),
    ("solcast_client", "services/forecast/solcast-client.js"),
    ("vrm_forecast", "services/forecast/vrm-forecast.js"),
    ("weather_fetch", "services/forecast/weather-fetch.js"),
    ("sun_times_cache", "sun-times-cache.js"),
    ("sun_times_compute", "sun-times-compute.js"),
    ("pvlib", "services/python-bridge/scripts/pv_forecast.py (pvlib-Teilmenge, A13)"),
    ("statsforecast", "services/python-bridge/scripts/load_forecast_sf.py (A13, Welle 3)"),
    ("routes", "routes-api.js (/api/forecast/* ohne Plan-Teile, /api/admin/accuracy-backfill)"),
];

/// HTTP-Routen dieses Pakets (16, `schema/routes.json` Paket `dvhub-forecast`).
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    routes::routes(ctx)
}

/// Dienste dieses Pakets: ein Dienst `forecast` (Node `forecast.start()` nach `telemetryReady` +
/// `forecastSnapshots.start()`), Port `ForecastSource`, Scheibe `forecast`.
pub fn services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    vec![Arc::new(ForecastService { rt: forecast::runtime(ctx) })]
}

/// Der Dienst `forecast`.
pub struct ForecastService {
    rt: Arc<forecast::ForecastRuntime>,
}

#[async_trait::async_trait]
impl Service for ForecastService {
    fn name(&self) -> &'static str {
        "forecast"
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        ctx.ports.forecast.install(Arc::new(forecast::RuntimeForecastSource(Arc::downgrade(&self.rt))));
        let rt = Arc::clone(&self.rt);
        // Node wartet auf `telemetryReady` und startet ohne zu blockieren (`forecast.start().catch(...)`).
        tokio::spawn(async move { rt.start().await });
        Ok(())
    }

    async fn stop(&self) {
        self.rt.close();
    }
}

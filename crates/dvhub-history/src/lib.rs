//! `dvhub-history` – Auswertungen Tag/Woche/Monat/Jahr, Tarif, Fluss, MiSpeL, EEG, PV-Strings.
//!
//! **Besitz: `dvhub-history`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`history_runtime`] | `history-runtime.js` |
//! | [`aggregator`] | `services/history-viz/aggregator.js` |
//! | [`history_tariff`] | `history-tariff.js` |
//! | [`history_import`] | `history-import.js` |
//! | [`backfill_coverage`] | `services/history-backfill/coverage.js` |
//! | [`backfill_pv_ac`] | `services/history-backfill/pv-ac.js` |
//! | [`efficiency_calibrator`] | `services/inverter-efficiency/calibrator.js` |
//! | [`efficiency_curve`] | `services/inverter-efficiency/curve.js` |
//! | [`efficiency_daily`] | `services/inverter-efficiency/daily.js` |
//! | [`efficiency_storage`] | `services/inverter-efficiency/storage.js` |
//! | [`market_premium`] | `services/market-premium.js` |
//! | [`mispel_calc`] | `services/mispel/mispel-calc.js` |
//! | [`mispel_tracker`] | `services/optimizer/mispel-tracker.js` |
//! | [`pv_strings`] | `services/pv-strings/index.js` |
//! | [`pv_strings_routes`] | `routes-api.js` 4922–5092 (`/api/pv-strings*`) |
//! | [`energy_source_rule`] | `energy-source-rule.js` |
//! | [`eeg_rules`] | `eeg-rules.js` |
//! | [`eeg_extension`] | `eeg-extension.js` |
//! | [`pvgis_expected_production`] | `pvgis-expected-production.js` |
//! | [`pv_plants`] | `services/pv-plants.js` |
//! | [`routes`] | `routes-api.js (/api/history/*, /api/pv-strings/*, /api/costs, /api/eeg/*, /api/inverter-efficiency/*)` |

pub mod aggregated_slots;
pub mod aggregator;
pub mod api;
pub mod backfill_coverage;
pub mod backfill_pv_ac;
pub mod eeg_extension;
pub mod eeg_rules;
pub mod efficiency_calibrator;
pub mod efficiency_charger;
pub mod efficiency_curve;
pub mod efficiency_daily;
pub mod efficiency_storage;
pub mod energy_costs;
pub mod energy_source_rule;
mod feed_in;
pub mod history_import;
pub mod history_runtime;
pub mod history_tariff;
pub mod import_routes;
pub mod jsv;
pub mod market_premium;
pub mod mispel_calc;
pub mod mispel_tracker;
pub mod pg;
pub mod pv_plants;
pub mod pv_strings;
pub mod pv_strings_routes;
pub mod pvgis_expected_production;
pub mod raw_export;
pub mod raw_parquet;
pub mod routes;
pub mod service;
pub mod store;
pub mod tariff_model;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P12";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("history_runtime", "history-runtime.js"),
    ("aggregator", "services/history-viz/aggregator.js"),
    ("history_tariff", "history-tariff.js"),
    ("history_import", "history-import.js"),
    ("backfill_coverage", "services/history-backfill/coverage.js"),
    ("backfill_pv_ac", "services/history-backfill/pv-ac.js"),
    ("efficiency_calibrator", "services/inverter-efficiency/calibrator.js"),
    ("efficiency_curve", "services/inverter-efficiency/curve.js"),
    ("efficiency_daily", "services/inverter-efficiency/daily.js"),
    ("efficiency_storage", "services/inverter-efficiency/storage.js"),
    ("market_premium", "services/market-premium.js"),
    ("mispel_calc", "services/mispel/mispel-calc.js"),
    ("mispel_tracker", "services/optimizer/mispel-tracker.js"),
    ("pv_strings", "services/pv-strings/index.js"),
    ("energy_source_rule", "energy-source-rule.js"),
    ("eeg_rules", "eeg-rules.js"),
    ("eeg_extension", "eeg-extension.js"),
    ("pvgis_expected_production", "pvgis-expected-production.js"),
    ("pv_plants", "services/pv-plants.js"),
    ("routes", "routes-api.js (/api/history/*, /api/pv-strings/*, /api/costs, /api/eeg/*, /api/inverter-efficiency/*)"),
];

static SHARED: std::sync::OnceLock<Arc<routes::HistoryPackage>> = std::sync::OnceLock::new();

/// Der eine Paket-Zustand des Prozesses (Routen und Dienst teilen ihn; wie `dvhub-store` `service::shared`).
pub fn shared(ctx: &Ctx) -> Arc<routes::HistoryPackage> {
    SHARED.get_or_init(|| routes::HistoryPackage::new(ctx)).clone()
}

/// HTTP-Routen dieses Pakets.
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    routes::routes_of(&shared(ctx))
}

/// Dienste dieses Pakets; setzt `ctx.ports.history_hooks` (`dvhub-store`) und hängt die Tageskosten an den Abfragetakt.
pub fn services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    let pkg = shared(ctx);
    pkg.install_ports();
    vec![Arc::new(service::HistoryService(pkg))]
}

//! `dvhub-prices` – Day-Ahead, Anbieterpreise, Nutzerpreise, Marktwerte, Preisprognose.
//!
//! **Besitz: `dvhub-prices`** (BAUPLAN-1.1-DEV §3.2). Angelegt als kompilierender Platzhalter: jede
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
//! | [`epex_fetch`] | `epex-fetch.js` |
//! | [`common`] | `services/tariff-provider/common.js` |
//! | [`tariff_tariff_provider`] | `services/tariff-provider/index.js` |
//! | [`lichtblick_client`] | `services/tariff-provider/lichtblick-client.js` |
//! | [`luox_client`] | `services/tariff-provider/luox-client.js` |
//! | [`luox_data`] | `services/tariff-provider/luox-data.js` |
//! | [`luox_partner_client`] | `services/tariff-provider/luox-partner-client.js` |
//! | [`luox_pricing`] | `services/tariff-provider/luox-pricing.js` |
//! | [`luox_service`] | `services/tariff-provider/luox-service.js` |
//! | [`price_stats`] | `services/tariff-provider/price-stats.js` |
//! | [`price_store`] | `services/tariff-provider/price-store.js` |
//! | [`provider_pricing`] | `services/tariff-provider/provider-pricing.js` |
//! | [`tibber_client`] | `services/tariff-provider/tibber-client.js` |
//! | [`token_cache`] | `services/tariff-provider/token-cache.js` |
//! | [`xlsx_lite`] | `services/tariff-provider/xlsx-lite.js` |
//! | [`user_energy_pricing`] | `user-energy-pricing.js` |
//! | [`market_values`] | `energy-charts-market-values.js` |
//! | [`applicable_values`] | `bundesnetzagentur-applicable-values.js` |
//! | [`price_outlook`] | `services/optimizer/price-outlook.js` |
//! | [`pricing_period_warning`] | `services/pricing-period-warning.js` |
//! | [`routes`] | `routes-api.js (/api/epex/*, /api/price/*, /api/tariff-provider/*, /api/luox/*)` |

pub mod applicable_values;
pub mod common;
pub mod epex_fetch;
pub mod fetch;
pub mod js;
pub mod lichtblick_client;
pub mod luox_client;
pub mod luox_data;
pub mod luox_partner_client;
pub mod luox_pricing;
pub mod luox_service;
pub mod market_values;
pub mod price_outlook;
pub mod price_stats;
pub mod price_store;
pub mod pricing_period_warning;
pub mod provider_pricing;
pub mod routes;
pub mod runtime;
pub mod store;
pub mod tariff_tariff_provider;
pub mod tibber_client;
pub mod time_bands;
pub mod token_cache;
pub mod tz;
pub mod user_energy_pricing;
pub mod xlsx_lite;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Besitzendes Paket.
pub const PACKAGE: &str = "P14";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("epex_fetch", "epex-fetch.js"),
    ("common", "services/tariff-provider/common.js"),
    ("tariff_tariff_provider", "services/tariff-provider/index.js"),
    ("lichtblick_client", "services/tariff-provider/lichtblick-client.js"),
    ("luox_client", "services/tariff-provider/luox-client.js"),
    ("luox_data", "services/tariff-provider/luox-data.js"),
    ("luox_partner_client", "services/tariff-provider/luox-partner-client.js"),
    ("luox_pricing", "services/tariff-provider/luox-pricing.js"),
    ("luox_service", "services/tariff-provider/luox-service.js"),
    ("price_stats", "services/tariff-provider/price-stats.js"),
    ("price_store", "services/tariff-provider/price-store.js"),
    ("provider_pricing", "services/tariff-provider/provider-pricing.js"),
    ("tibber_client", "services/tariff-provider/tibber-client.js"),
    ("token_cache", "services/tariff-provider/token-cache.js"),
    ("xlsx_lite", "services/tariff-provider/xlsx-lite.js"),
    ("user_energy_pricing", "user-energy-pricing.js"),
    ("market_values", "energy-charts-market-values.js"),
    ("applicable_values", "bundesnetzagentur-applicable-values.js"),
    ("price_outlook", "services/optimizer/price-outlook.js"),
    ("pricing_period_warning", "services/pricing-period-warning.js"),
    ("routes", "routes-api.js (/api/epex/*, /api/price/*, /api/tariff-provider/*, /api/luox/*)"),
];

/// HTTP-Routen dieses Pakets (14, siehe [`routes`]).
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    routes::routes(ctx)
}

/// Dienste dieses Pakets: ein Dienst `prices` (Day-Ahead, Anbieterpreis, LUOX, Preisprognose, Zeitraum-Warnung).
pub fn services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    vec![Arc::new(PricesService { rt: runtime::runtime(ctx), tasks: std::sync::Mutex::new(Vec::new()) })]
}

/// Der Dienst `prices`: Takte wie Node (`epex.start`, `tariffProvider.start`, `luox.start`, `priceOutlook.start`,
/// `refreshPricingPeriodWarning`), Port `PriceSource`, Scheibe `userEnergyPricing`.
pub struct PricesService {
    rt: Arc<runtime::PricesRuntime>,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

/// Day-Ahead: sofort, dann alle 15 min prüfen.
fn spawn_epex_tasks(
    t: &mut Vec<tokio::task::JoinHandle<()>>,
    rt: &Arc<runtime::PricesRuntime>,
    ev: &dvhub_core::EventLog,
    stop: &dvhub_core::ShutdownSignal,
    publish_uep: &Arc<dyn Fn() + Send + Sync>,
) {
    use dvhub_core::safe::safe_interval;
    use std::time::Duration;
    let (rt2, p) = (Arc::clone(rt), Arc::clone(publish_uep));
    t.push(tokio::spawn(async move {
        rt2.epex.fetch_epex_day().await;
        p();
    }));
    let (rt2, p) = (Arc::clone(rt), Arc::clone(publish_uep));
    t.push(safe_interval("epex-fetch.refresh", Duration::from_secs(15 * 60), ev.clone(), stop.clone(), move || {
        let (rt2, p) = (Arc::clone(&rt2), Arc::clone(&p));
        async move {
            rt2.epex.tick().await;
            p();
            Ok(())
        }
    }));
}

/// Anbieterpreis: Laden aus der DB, erster Takt nach 2 s, dann jede Minute.
fn spawn_tariff_tasks(
    t: &mut Vec<tokio::task::JoinHandle<()>>,
    rt: &Arc<runtime::PricesRuntime>,
    ev: &dvhub_core::EventLog,
    stop: &dvhub_core::ShutdownSignal,
) {
    use dvhub_core::safe::safe_interval;
    use std::time::Duration;
    let rt2 = Arc::clone(rt);
    t.push(tokio::spawn(async move {
        let r3 = Arc::clone(&rt2);
        tokio::spawn(async move { r3.tariff.load_on_start().await });
        tokio::time::sleep(Duration::from_secs(2)).await;
        rt2.tariff.tick().await;
    }));
    let rt2 = Arc::clone(rt);
    t.push(safe_interval(
        "tariff-provider.tick",
        Duration::from_millis(tariff_tariff_provider::TICK_MS),
        ev.clone(),
        stop.clone(),
        move || {
            let rt2 = Arc::clone(&rt2);
            async move {
                rt2.tariff.tick().await;
                Ok(())
            }
        },
    ));
}

/// LUOX-Abgleich und Preisprognose.
fn spawn_luox_and_outlook_tasks(
    t: &mut Vec<tokio::task::JoinHandle<()>>,
    rt: &Arc<runtime::PricesRuntime>,
    ev: &dvhub_core::EventLog,
    stop: &dvhub_core::ShutdownSignal,
) {
    use dvhub_core::safe::safe_interval;
    use std::time::Duration;
    // LUOX: täglicher Abgleich (Takt 10 min).
    let rt2 = Arc::clone(rt);
    t.push(safe_interval("luox.tick", Duration::from_millis(luox_service::TICK_MS), ev.clone(), stop.clone(), move || {
        let rt2 = Arc::clone(&rt2);
        async move {
            rt2.luox.tick().await;
            Ok(())
        }
    }));
    // Preisprognose: sofort, dann alle 5 min prüfen.
    let rt2 = Arc::clone(rt);
    t.push(tokio::spawn(async move {
        rt2.outlook.ensure_fresh(false).await;
    }));
    let rt2 = Arc::clone(rt);
    t.push(safe_interval("price-outlook.tick", Duration::from_secs(5 * 60), ev.clone(), stop.clone(), move || {
        let rt2 = Arc::clone(&rt2);
        async move {
            rt2.outlook.ensure_fresh(false).await;
            Ok(())
        }
    }));
}

/// Anzulegende Werte und Marktwert-Nachholung.
fn spawn_applicable_and_backfill_tasks(
    t: &mut Vec<tokio::task::JoinHandle<()>>,
    rt: &Arc<runtime::PricesRuntime>,
    ev: &dvhub_core::EventLog,
    stop: &dvhub_core::ShutdownSignal,
) {
    use dvhub_core::safe::safe_interval;
    use std::time::Duration;
    // Anzulegende Werte: beim Start und alle 15 min prüfen (holt nur, wenn fällig).
    let rt2 = Arc::clone(rt);
    t.push(tokio::spawn(async move {
        rt2.applicable.tick(None).await;
    }));
    let rt2 = Arc::clone(rt);
    t.push(safe_interval(
        "applicable-values.refresh",
        Duration::from_millis(applicable_values::APPLICABLE_VALUE_TICK_MS),
        ev.clone(),
        stop.clone(),
        move || {
            let rt2 = Arc::clone(&rt2);
            async move {
                rt2.applicable.tick(None).await;
                Ok(())
            }
        },
    ));
    // Marktwerte nachholen (Node `startAutomaticMarketValueBackfill`): beim Start und alle 30 min, nur mit Ablage.
    let rt2 = Arc::clone(rt);
    t.push(tokio::spawn(async move {
        rt2.market_value_backfill_tick().await;
    }));
    let rt2 = Arc::clone(rt);
    t.push(safe_interval(
        "market-value-backfill",
        Duration::from_millis(runtime::MARKET_VALUE_BACKFILL_INTERVAL_MS),
        ev.clone(),
        stop.clone(),
        move || {
            let rt2 = Arc::clone(&rt2);
            async move {
                rt2.market_value_backfill_tick().await;
                Ok(())
            }
        },
    ));
}

/// Zeitraum-Warnung alle 10 min, Nutzerpreise jede Minute (der aktuelle Slot wandert).
fn spawn_period_and_user_price_tasks(
    t: &mut Vec<tokio::task::JoinHandle<()>>,
    rt: &Arc<runtime::PricesRuntime>,
    ev: &dvhub_core::EventLog,
    stop: &dvhub_core::ShutdownSignal,
    ctx: &Ctx,
    publish_uep: &Arc<dyn Fn() + Send + Sync>,
) {
    use dvhub_core::safe::safe_interval;
    use std::time::Duration;
    let (rt2, c2) = (Arc::clone(rt), ctx.clone());
    t.push(safe_interval("pricing-period-warning", Duration::from_secs(10 * 60), ev.clone(), stop.clone(), move || {
        let (rt2, c2) = (Arc::clone(&rt2), c2.clone());
        async move {
            rt2.refresh_period_warning(&c2);
            Ok(())
        }
    }));
    let p = Arc::clone(publish_uep);
    t.push(safe_interval("user-energy-pricing", Duration::from_secs(60), ev.clone(), stop.clone(), move || {
        let p = Arc::clone(&p);
        async move {
            p();
            Ok(())
        }
    }));
}

/// Konfig geändert: Zeitraum-Warnung und Nutzerpreise neu.
fn spawn_config_watch(
    t: &mut Vec<tokio::task::JoinHandle<()>>,
    rt: &Arc<runtime::PricesRuntime>,
    ctx: &Ctx,
    publish_uep: &Arc<dyn Fn() + Send + Sync>,
) {
    let (rt2, c2, p) = (Arc::clone(rt), ctx.clone(), Arc::clone(publish_uep));
    let mut rx = ctx.config.subscribe();
    t.push(tokio::spawn(async move {
        loop {
            tokio::select! {
                r = rx.changed() => if r.is_err() { break },
                _ = c2.shutdown.wait() => break,
            }
            rt2.refresh_period_warning(&c2);
            p();
            // Node: Speichern stößt `applicableValueService.tick()` an (Quelle umgestellt, neue Anlage).
            let r3 = Arc::clone(&rt2);
            tokio::spawn(async move {
                r3.applicable.tick(None).await;
            });
        }
    }));
}

#[async_trait::async_trait]
impl Service for PricesService {
    fn name(&self) -> &'static str {
        "prices"
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let rt = Arc::clone(&self.rt);
        runtime::install_ports(&ctx, &rt);
        let uep = ctx.state.writer(dvhub_core::Slice::UserEnergyPricing).ok();
        let publish_uep: Arc<dyn Fn() + Send + Sync> = {
            let rt = Arc::clone(&rt);
            Arc::new(move || {
                rt.epex.publish();
                if let Some(w) = &uep {
                    w.set(rt.user_energy_pricing_summary());
                }
            })
        };
        rt.refresh_period_warning(&ctx);
        publish_uep();
        let mut t = Vec::new();
        let (ev, stop) = (ctx.events.clone(), ctx.shutdown.clone());
        spawn_epex_tasks(&mut t, &rt, &ev, &stop, &publish_uep);
        spawn_tariff_tasks(&mut t, &rt, &ev, &stop);
        spawn_luox_and_outlook_tasks(&mut t, &rt, &ev, &stop);
        spawn_applicable_and_backfill_tasks(&mut t, &rt, &ev, &stop);
        spawn_period_and_user_price_tasks(&mut t, &rt, &ev, &stop, &ctx, &publish_uep);
        spawn_config_watch(&mut t, &rt, &ctx, &publish_uep);
        self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(t);
        Ok(())
    }

    async fn stop(&self) {
        for h in self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..) {
            h.abort();
        }
    }
}

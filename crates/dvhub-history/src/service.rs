//! Dienst `dvhub-history`: Ablage der Tageskosten jede Minute und beim Beenden (Node `polling.js` `persistEnergy`); Import-Stand im
//! Laufzeit-Zustand und automatischer VRM-Lücken-Nachimport beim Start (`history-import.js` `startAutomaticBackfill`).

use crate::routes::HistoryPackage;
use dvhub_core::{Ctx, Service, StopStage};
use std::sync::Arc;
use std::time::Duration;

/// Dienst `history`.
pub struct HistoryService(pub Arc<HistoryPackage>);

#[async_trait::async_trait]
impl Service for HistoryService {
    fn name(&self) -> &'static str {
        "history"
    }
    fn stop_stage(&self) -> StopStage {
        StopStage::Close
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        start_pvgis(&ctx);
        // Tagesbericht ans Installateur-Portal (Node `ctx.historyApi.getSummary`) über den Port.
        ctx.ports.history_summary.install(Arc::new(SummaryRead(self.0.api.clone())));
        // `historyImport` im Zustand (Node: Schnappschuss ruft getStatus() je Abfrage) – alle 5 s und nach jedem Lauf.
        if self.0.import.is_some()
            && let Ok(w) = ctx.state.writer(dvhub_core::Slice::HistoryImport)
        {
            let _ = self.0.import_writer.set(w);
            self.0.publish_import_status();
            let pkg = self.0.clone();
            dvhub_core::safe::safe_interval(
                "history.import-status",
                Duration::from_secs(5),
                ctx.events.clone(),
                ctx.shutdown.clone(),
                move || {
                    let p = pkg.clone();
                    async move {
                        p.publish_import_status();
                        Ok(())
                    }
                },
            );
            // Node `server.js` 2852: automatischer Lücken-Nachimport beim Start.
            crate::import_routes::start_automatic(&self.0);
        }
        // Node `server.js` 2943–2961/3072: Wirkungsgrad-Tagesjobs + Kurve 3 min nach dem Start, danach stündlich.
        if let Some(db) = ctx.db.clone() {
            let pool: Arc<dyn crate::pg::Pool> = Arc::new(crate::pg::PortDb(db));
            let run = {
                let (pkg, ctx, pool) = (self.0.clone(), ctx.clone(), pool.clone());
                move || {
                    let (pkg, ctx, pool) = (pkg.clone(), ctx.clone(), pool.clone());
                    async move {
                        let ready = pkg.live_tables.ready(pool.as_ref()).await;
                        pkg.efficiency.run(&ctx, Some(pool.as_ref()), ready).await;
                        Ok(())
                    }
                }
            };
            let first = run.clone();
            let stop = ctx.shutdown.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = stop.wait() => {}
                    () = tokio::time::sleep(Duration::from_secs(180)) => { let _ = first().await; }
                }
            });
            dvhub_core::safe::safe_interval(
                "inverter-efficiency.daily",
                Duration::from_secs(3600),
                ctx.events.clone(),
                ctx.shutdown.clone(),
                run,
            );
            start_backfills(&ctx, &self.0, pool);
        }
        // Node `services/pv-strings` `start()`: Takt viertelstündlich, erster Lauf nach 60 s; nach 90 s die Abdeckung
        // im Hintergrund zählen.
        {
            let pv = self.0.pv_strings.clone();
            let stop = ctx.shutdown.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = stop.wait() => {}
                    () = tokio::time::sleep(Duration::from_secs(60)) => { pv.tick().await; }
                }
            });
            let pv = self.0.pv_strings.clone();
            let stop = ctx.shutdown.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = stop.wait() => {}
                    () = tokio::time::sleep(Duration::from_secs(90)) => { pv.prewarm().await; }
                }
            });
            let pv = self.0.pv_strings.clone();
            dvhub_core::safe::safe_interval(
                "pv-strings.sync",
                Duration::from_secs(15 * 60),
                ctx.events.clone(),
                ctx.shutdown.clone(),
                move || {
                    let p = pv.clone();
                    async move {
                        p.tick().await;
                        Ok(())
                    }
                },
            );
        }
        let costs = self.0.costs.clone();
        dvhub_core::safe::safe_interval(
            "polling.persist-energy",
            Duration::from_secs(60),
            ctx.events.clone(),
            ctx.shutdown.clone(),
            move || {
                let c = costs.clone();
                async move {
                    c.persist_periodic();
                    Ok(())
                }
            },
        );
        Ok(())
    }
    async fn stop(&self) {
        self.0.costs.persist();
    }
}

/// Node `server.js` 2963–2992: Nachrechnen alter Tage aus Rohwerten – Abdeckung (ab 6 min nach dem Start) und AC-PV (ab
/// 8 min), danach je alle 5 min ein Tag (die Aufträge halten selbst Pausen und Sperren ein).
fn start_backfills(ctx: &Ctx, pkg: &Arc<crate::routes::HistoryPackage>, pool: Arc<dyn crate::pg::Pool>) {
    for pv_ac in [false, true] {
        let (ctx, pkg, pool) = (ctx.clone(), pkg.clone(), pool.clone());
        let stop = ctx.shutdown.clone();
        let events = ctx.events.clone();
        tokio::spawn(async move {
            let delay = if pv_ac { 8 * 60 } else { 6 * 60 };
            let run = {
                let (ctx, pkg, pool) = (ctx.clone(), pkg.clone(), pool.clone());
                move || {
                    let (ctx, pkg, pool) = (ctx.clone(), pkg.clone(), pool.clone());
                    async move {
                        run_backfill(&ctx, &pkg, pool.as_ref(), pv_ac).await;
                        Ok(())
                    }
                }
            };
            tokio::select! {
                () = stop.wait() => return,
                () = tokio::time::sleep(Duration::from_secs(delay)) => {}
            }
            let _ = run.clone()().await;
            dvhub_core::safe::safe_interval(
                if pv_ac { "history.pv-ac-backfill" } else { "history.coverage-backfill" },
                Duration::from_secs(5 * 60),
                events,
                stop,
                run,
            );
        });
    }
}

/// Ein Lauf des Abdeckungs- bzw. AC-PV-Nachtrags.
pub(crate) async fn run_backfill(
    ctx: &Ctx,
    pkg: &crate::routes::HistoryPackage,
    pool: &dyn crate::pg::Pool,
    pv_ac: bool,
) -> serde_json::Value {
    let ev = ctx.events.clone();
    let log = move |e: &str, d: serde_json::Value| ev.push(e, d, dvhub_core::http::infer_severity(e));
    let c = ctx.clone();
    let now = move || c.clock.now_ms();
    // `telemetryStore.noteHistoryRangeChanged(ts)` = `noteHistoryWrite([{ ts }])`.
    let store = pkg.store.clone();
    let changed = move |from: &str| {
        if let Some(s) = &store {
            s.note_history_write(&[serde_json::json!({ "ts": from })]);
        }
    };
    if pv_ac {
        let cov = pkg.coverage.clone();
        pkg.pv_ac.run_once(Some(pool), &now, &log, &changed, &move || cov.is_done()).await
    } else {
        pkg.coverage.run_once(Some(pool), &now, &log, &changed).await
    }
}

/// WS3 (Node `server.js` 539, 2454, 2912): Zwischenspeicher der erwarteten PV-Erzeugung (PVGIS) beim Start und nach jedem
/// Speichern der Konfiguration abgleichen. Ein Treffer des Zwischenspeichers braucht kein Netz.
fn start_pvgis(ctx: &Ctx) {
    use crate::pvgis_expected_production::{PVGIS_BASE, PvgisExpectedProduction, cache_path};
    let (c1, c2) = (ctx.clone(), ctx.clone());
    let svc = Arc::new(PvgisExpectedProduction {
        cache_path: cache_path(&ctx.paths.data_dir),
        get_cfg: Arc::new(move || serde_json::Value::clone(&c1.config.effective())),
        fetch: Arc::new(crate::pv_strings::HttpPvFetch(ctx.http.clone())),
        now_ms: Arc::new(move || c2.clock.now_ms()),
        base: PVGIS_BASE.to_string(),
    });
    let events = ctx.events.clone();
    let boot = svc.clone();
    let stop = ctx.shutdown.clone();
    tokio::spawn(async move {
        let r = tokio::select! { () = stop.wait() => return, r = boot.refresh() => r };
        // `if (r && r.ok === false && r.error) pushLog('pvgis_expected_refresh_skip', r)`.
        if r.get("ok") == Some(&serde_json::Value::Bool(false)) && dvhub_config::js::truthy(r.get("error")) {
            events.push("pvgis_expected_refresh_skip", r, dvhub_core::Severity::Info);
        }
    });
    ctx.ports.config_saved.add("history-pvgis", Arc::new(PvgisOnSave(svc)));
}

/// Port `ConfigSaved`: Node `pvgisExpectedProductionService.refresh()` am Ende von `saveAndApplyConfig`.
struct PvgisOnSave(Arc<crate::pvgis_expected_production::PvgisExpectedProduction>);

impl dvhub_core::ports::ConfigSaved for PvgisOnSave {
    fn after_save(&self, _changed: &[String], _effective: &serde_json::Value) {
        if tokio::runtime::Handle::try_current().is_ok() {
            let svc = self.0.clone();
            tokio::spawn(async move {
                svc.refresh().await;
            });
        }
    }
}

/// Die Zusammenfassung der Historie als Port für `dvhub-ops`.
struct SummaryRead(Arc<crate::api::HistoryApi>);

#[async_trait::async_trait]
impl dvhub_core::ports::HistorySummaryRead for SummaryRead {
    async fn summary(&self, view: &str, date: &str) -> Option<serde_json::Value> {
        let mut q = serde_json::Map::new();
        q.insert("view".into(), serde_json::json!(view));
        q.insert("date".into(), serde_json::json!(date));
        let r = self.0.get_summary(&q).await;
        (r.status == 200).then_some(r.body)
    }
}

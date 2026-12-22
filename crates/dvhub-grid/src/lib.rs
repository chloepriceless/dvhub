//! `dvhub-grid` – NETZ – Peak Shaving, §14a-Dienst, Netzanschluss, Netzstrom-Anteil, zweite GX.
//!
//! Jede Moduldatei steht für eine Node-Datei @84694cce, damit kein anderer Crate `lib.rs` oder `Cargo.toml` dieses
//! Crates anfassen muss. Neue externe Abhängigkeiten gehen über den Gerüst-Crate `dvhub-core`.
//!
//! Andocken an das Gerüst (`dvhub serve`, Crate `dvhub`):
//! * [`routes`] – die HTTP-Routen dieses Crates (Pfad/Methode/Auth wie `schema/routes.json`). Routen
//!   aus `schema/routes.json`, die noch kein Crate liefert, beantwortet das Gerüst mit 501 `not_yet_ported`.
//! * [`services`] – die Dienste dieses Crates (Start-Phase und Stopp-Stufe siehe `dvhub_core::service`).
//! * Ports, die dieser Crate anbietet, setzt es in [`services`] bzw. im eigenen Dienst-Start in `ctx.ports` ein.
//!
//! | Modul | Node-Vorlage |
//! |---|---|
//! | [`peak_shaving_billing`] | `services/peak-shaving/billing.js` |
//! | [`peak_shaving_budget`] | `services/peak-shaving/budget.js` |
//! | [`peak_shaving_builtin`] | `services/peak-shaving/builtin.js` |
//! | [`peak_shaving_peak_shaving`] | `services/peak-shaving/index.js` |
//! | [`p14a_paragraph14a`] | `services/paragraph14a/index.js` |
//! | [`p14a_rules`] | `services/paragraph14a/rules.js` |
//! | [`grid_connection`] | `services/grid-connection/index.js` |
//! | [`import_limit`] | `services/import-limit/core.js (Dienst; Rechenkern in dvhub-control)` |
//! | [`grid_share`] | `services/optimizer/grid-share.js` |
//! | [`grid_share_poll`] | `services/optimizer/grid-share-poll.js` |
//! | [`grid_storage`] | `services/optimizer/grid-storage.js` |
//! | [`multi_gx_floor_handoff`] | `services/multi-gx/floor-handoff.js` |
//! | [`multi_gx_follower_controller`] | `services/multi-gx/follower-controller.js` |
//! | [`multi_gx_multi_gx`] | `services/multi-gx/index.js` |
//! | [`multi_gx_planning`] | `services/multi-gx/planning.js` |
//! | [`eos_threshold_assist`] | `services/optimizer/eos-threshold-assist.js` |
//! | [`routes`] | `routes-api.js (/api/p14a/*, /api/meter/*, /api/battery/grid-share*)` |

pub mod eos_threshold_assist;
pub mod gc_dienst;
pub mod grid_connection;
pub mod grid_share;
pub mod grid_share_poll;
pub mod grid_storage;
pub mod import_limit;
pub mod mg_boden;
pub mod mg_dienst;
pub mod multi_gx_floor_handoff;
pub mod multi_gx_follower_controller;
pub mod multi_gx_multi_gx;
pub mod multi_gx_planning;
pub mod netz;
pub mod p14a_dienst;
pub mod p14a_paragraph14a;
pub mod p14a_rules;
pub mod peak_shaving_billing;
pub mod peak_shaving_budget;
pub mod peak_shaving_builtin;
pub mod peak_shaving_peak_shaving;
pub mod ps_dienst;
pub mod ps_entladen;
pub mod routes;

use dvhub_core::{Ctx, RouteDef, Service};
use std::sync::Arc;

/// Kennung des besitzenden Pakets.
pub const PACKAGE: &str = "P04";

/// Modul → Node-Vorlage (@84694cce).
pub const NODE_SOURCES: &[(&str, &str)] = &[
    ("peak_shaving_billing", "services/peak-shaving/billing.js"),
    ("peak_shaving_budget", "services/peak-shaving/budget.js"),
    ("peak_shaving_builtin", "services/peak-shaving/builtin.js"),
    ("peak_shaving_peak_shaving", "services/peak-shaving/index.js"),
    ("p14a_paragraph14a", "services/paragraph14a/index.js"),
    ("p14a_rules", "services/paragraph14a/rules.js"),
    ("grid_connection", "services/grid-connection/index.js"),
    ("import_limit", "services/import-limit/core.js (Dienst; Rechenkern in dvhub-control)"),
    ("grid_share", "services/optimizer/grid-share.js"),
    ("grid_share_poll", "services/optimizer/grid-share-poll.js"),
    ("grid_storage", "services/optimizer/grid-storage.js"),
    ("multi_gx_floor_handoff", "services/multi-gx/floor-handoff.js"),
    ("multi_gx_follower_controller", "services/multi-gx/follower-controller.js"),
    ("multi_gx_multi_gx", "services/multi-gx/index.js"),
    ("multi_gx_planning", "services/multi-gx/planning.js"),
    ("eos_threshold_assist", "services/optimizer/eos-threshold-assist.js"),
    ("routes", "routes-api.js (/api/p14a/*, /api/meter/*, /api/battery/grid-share*)"),
];

/// HTTP-Routen dieses Crates (bisher Netzstrom im Akku; Rest offen, siehe `.planning/pakete/P04.md`).
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    routes::routes(ctx)
}

/// Dienste dieses Crates: §14a-Takt, Peak Shaving, Netzanschluss-Wächter. Setzt den Regeltakt-Port `grid_hooks` ([`netz::NetzHooks`]: Sperre „Netzstrom im
/// Akku“, §14a-Anteil des Akkus) und meldet den gemeinsamen Zustand für die Routen an ([`netz::register`]).
pub fn services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    let netz = netz::Netz::new(ctx);
    netz::register(ctx, Arc::clone(&netz));
    let hooks = Arc::new(netz::NetzHooks::new(ctx, Arc::clone(&netz)));
    ctx.ports.grid_hooks.install(hooks.clone());
    ctx.ports.grid_takt.install(hooks.clone());
    // Netzanschluss-Deckel je Gerät und §14a-Sicht für `dvhub-devices` und `dvhub-ev` (P04-11).
    ctx.ports.grid.install(hooks.clone());
    ctx.ports.p14a_view.install(hooks);
    // Planungs-Akku: NICHT hier einsetzen – `serve::wire_planning` nimmt [`multi_gx_planning::PlanningView`] als
    // Rückfall hinter Sungrow; ein Einsetzen hier verdrängte die Sungrow-Sicht.
    let standby = Arc::new(std::sync::Mutex::new(grid_storage::StandbyEstimator::new()));
    ctx.ports.grid_storage.install(Arc::new(grid_storage::GridStorageView { estimator: Arc::clone(&standby) }));
    ctx.ports.poll_cycle.add("grid_share", Arc::new(grid_share::GridSharePoll::new(ctx, Arc::clone(&netz.grid_share))));
    let mg = mg_dienst::MgTakt::new(Arc::clone(&netz.boden.handoff));
    ctx.ports.grid_halt.install(Arc::new(NetzHalt { netz: Arc::clone(&netz), mg: Arc::clone(&mg) }));
    vec![
        Arc::new(GridShareFlush { view: Arc::clone(&netz.grid_share), ctx: std::sync::OnceLock::new() }),
        p14a_dienst::P14aTakt::new(Arc::clone(&netz.p14a)),
        ps_dienst::PsTakt::new(Arc::clone(&netz.ps)),
        gc_dienst::GcTakt::new(Arc::clone(&netz.gc)),
        mg,
        Arc::new(grid_storage::StandbyTakt { estimator: standby }),
    ]
}

/// Inhalt einer Zustandsdatei samt vorgemerktem Stand.
pub(crate) fn text_of(file: &std::path::Path) -> std::io::Result<String> {
    dvhub_core::durable::read(file).and_then(|b| String::from_utf8(b).map_err(std::io::Error::other))
}

fn state_text(v: &serde_json::Value) -> Vec<u8> {
    format!("{}\n", dvhub_config::js::stringify(Some(v))).into_bytes()
}

/// Zustand vormerken (`None` = löschen), ohne zu warten; ein Fehlschlag kommt als `event` ins Protokoll.
pub(crate) fn store_later(ctx: &Ctx, file: &std::path::Path, v: Option<&serde_json::Value>, event: &'static str) {
    store_later_with(ctx, file, v, dvhub_core::durable::Flush::Full, event);
}

pub(crate) fn store_later_with(
    ctx: &Ctx,
    file: &std::path::Path,
    v: Option<&serde_json::Value>,
    flush: dvhub_core::durable::Flush,
    event: &'static str,
) {
    let events = ctx.events.clone();
    dvhub_core::durable::later(file, v.map(state_text), false, flush, move |e| {
        events.push(event, serde_json::json!({"error": e}), dvhub_core::Severity::Warn);
    });
}

/// Kundenwerte sichern, bevor DVhub am Gerät schreibt. `Err` = nicht gesichert, dann schreibt DVhub nicht und führt auch keine Sicherung.
pub(crate) fn secure_original(ctx: &Ctx, file: &std::path::Path, v: &serde_json::Value) -> Result<(), String> {
    let r = dvhub_core::durable::secure(file, state_text(v), false, &|| ctx.gate.is_halted());
    if r.is_err() {
        dvhub_core::durable::later(file, None, false, dvhub_core::durable::Flush::Full, |_| ());
    }
    r
}

/// Eigene Vorgaben dieses Crates im Not-Halt (`ctx.ports.grid_halt`).
struct NetzHalt {
    netz: Arc<netz::Netz>,
    mg: Arc<mg_dienst::MgTakt>,
}

#[async_trait::async_trait]
impl dvhub_core::ports::GridHalt for NetzHalt {
    async fn emergency_stop(&self) -> Vec<(String, serde_json::Value)> {
        let (gx2, ps) = tokio::join!(self.mg.emergency_stop(), self.netz.builtin_in_halt());
        [("gx2", gx2), ("peakShaving", ps)].into_iter().filter(|(_, r)| !r.is_null()).map(|(t, r)| (t.to_string(), r)).collect()
    }
    async fn emergency_stop_retry(&self) -> Vec<(String, serde_json::Value)> {
        let r = self.mg.emergency_stop().await;
        if r.is_null() { Vec::new() } else { vec![("gx2".into(), r)] }
    }
}

/// Speichert den Netzstrom-Zähler beim Herunterfahren (Node `server.js:3571` `gridShare.persist()`), nachdem der Poller
/// (Stufe `Close`) keinen Messwert mehr liefert.
struct GridShareFlush {
    view: Arc<grid_share::GridShareView>,
    ctx: std::sync::OnceLock<Ctx>,
}

#[async_trait::async_trait]
impl Service for GridShareFlush {
    fn name(&self) -> &'static str {
        "gridShareFlush"
    }
    fn stop_stage(&self) -> dvhub_core::StopStage {
        dvhub_core::StopStage::Drain
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let _ = self.ctx.set(ctx);
        Ok(())
    }
    async fn stop(&self) {
        if let Some(ctx) = self.ctx.get() {
            self.view.flush(ctx);
        }
    }
}

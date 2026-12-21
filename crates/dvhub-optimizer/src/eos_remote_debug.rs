//! `GET /api/eos/remote/debug` (A-P09-5, Node `routes-api.js:7329–7345` @84694cce): der Port für das
//! Diagnosepaket ([`DebugBundlePort`], Node `ctx.eosRemote.fetchDebugBundle`) mit seiner API
//! ([`set_debug_bundle_port`]/[`debug_bundle_port`], je Datenordner wie der Dienst-Registry in
//! [`crate::routes`]).
//!
//! Node-Vertrag der Route:
//! * `if (!ctx.eosRemote?.fetchDebugBundle) return json(res, 404, { ok: false, error: 'eos_remote_off' });` (7331) —
//!   hier: **kein Port** gesetzt (`None`; Default, weil 1.1 keinen Fernrechendienst hat, A-P09-4/Nachbesserung
//!   10.12.: [`crate::services`] setzt ihn nicht, die Route antwortet 404 `eos_remote_off`);
//! * `const b = await ctx.eosRemote.fetchDebugBundle(); if (!b) return json(res, 404, { ok: false, error:
//!   'no_debug_bundle' });` (7333) — hier: Port liefert [`None`];
//! * 200 als JSON-Anhang `eos-diagnose-<safeId>.json` mit `Cache-Control: no-store` (7336–7345); `safeId` strippt
//!   bei `b.jobId` alles außer `[A-Za-z0-9_-]`.

use dvhub_core::Ctx;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Port für das Diagnosepaket (Node `ctx.eosRemote.fetchDebugBundle`): das letzte Paket oder `None`, wenn keins da ist.
pub type DebugBundlePort = Arc<dyn Fn() -> Option<Value> + Send + Sync>;

/// Ports je Datenordner (wie der Dienst-Registry in [`crate::routes`]: Routen und Dienst entstehen getrennt).
fn ports() -> &'static Mutex<HashMap<PathBuf, DebugBundlePort>> {
    static R: OnceLock<Mutex<HashMap<PathBuf, DebugBundlePort>>> = OnceLock::new();
    R.get_or_init(Mutex::default)
}

/// Den Port des Datenordners setzen oder löschen. `None` löscht: die Route antwortet dann 404 `eos_remote_off`
/// wie Node `!ctx.eosRemote?.fetchDebugBundle` (routes-api.js:7331).
pub fn set_debug_bundle_port(data_dir: PathBuf, port: Option<DebugBundlePort>) {
    let mut m = ports().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(p) = port {
        m.insert(data_dir, p);
    } else {
        m.remove(&data_dir);
    }
}

/// Der für diesen Kontext gesetzte Port (`None` = Fernrechendienst aus, Node 7331).
pub fn debug_bundle_port(ctx: &Ctx) -> Option<DebugBundlePort> {
    ports().lock().unwrap_or_else(PoisonError::into_inner).get(&ctx.paths.data_dir).cloned()
}

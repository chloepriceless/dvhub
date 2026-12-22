//! Treiber für die EOS-evcc-Brücke (`dvhub-ev`) über `ctx.ports.charger_adapters`. Node `server.js`:
//! `getCharger: (cfg, bc) => directWallboxAdapter(bc.charger) || createEvccAdapter(evccIntegration, () => bc.loadpoint,
//! () => bc.stopMode)`.
//!
//! Direkte Box = derselbe Adapter aus dem Cache wie Hauptwallbox und Box-Abfrage (Node `wallboxAdapterCache`), evcc =
//! je Aufruf ein neuer Adapter (Node erzeugt ihn bei jedem `getCharger`). [`BridgeCharger`] übersetzt die Treiber
//! (`wallbox_io::Charger`, Antworten als JSON) in den Kern-Trait der Brücke; fehlende Methoden melden
//! [`AdapterCaps`] und liefern `Err("charger.<x> is not a function")` wie der Node-`TypeError`.

use async_trait::async_trait;
use dvhub_core::ports::charger::{AdapterCaps, ChargeOpts, ChargerAdapter, ChargerAdapters, LimitOpts, ModeHook, StopOpts};
use serde_json::Value;
use std::sync::Arc;

use crate::evcc_integration::EvccApi;
use crate::wallbox_adapter_cache::AdapterCache;
use crate::wallbox_adapters::{EvccAdapter, create_evcc_adapter};
use crate::wallbox_io::{Charger, ChargerRef};
use crate::wallbox_steps::StepOpts;

/// Ein Treiber, wie die Brücke ihn sieht.
pub struct BridgeCharger {
    inner: ChargerRef,
    /// Nur beim evcc-Adapter: dort sitzt der Modus-Haken (`modeHook: true`, `beforeSetMode`).
    evcc: Option<Arc<EvccAdapter>>,
}

impl BridgeCharger {
    pub fn direct(inner: ChargerRef) -> Self {
        Self { inner, evcc: None }
    }
    pub fn evcc(a: Arc<EvccAdapter>) -> Self {
        Self { inner: Arc::clone(&a) as ChargerRef, evcc: Some(a) }
    }
    fn not_a_function(&self, name: &str) -> Result<Value, String> {
        Err(format!("charger.{name} is not a function"))
    }
}

/// `Number(c)` je Eintrag von `ref.currentAs` (Node filtert `Number.isFinite(Number(c))` selbst im Adapter).
fn current_as(ref_state: &Value) -> Vec<f64> {
    ref_state
        .get("currentAs")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|c| dvhub_config::js::to_number(Some(c))).collect())
        .unwrap_or_default()
}

#[async_trait]
impl ChargerAdapter for BridgeCharger {
    fn kind(&self) -> String {
        self.inner.kind().to_string()
    }
    fn caps(&self) -> AdapterCaps {
        let h = |m: &str| self.inner.has(m);
        AdapterCaps {
            limit: h("limit"),
            unlimit: h("unlimit"),
            limit_state: h("limitState"),
            dvhub_state: h("dvhubState"),
            halt_release: h("haltRelease"),
            set_phases: h("setPhases"),
            restore_current: h("restoreCurrent"),
            identity: h("identity"),
            ..AdapterCaps::BASIC
        }
    }
    fn is_configured(&self) -> bool {
        self.inner.is_configured()
    }
    fn identity(&self) -> Result<String, String> {
        if !self.inner.has("identity") {
            return Err("charger.identity is not a function".into());
        }
        self.inner.identity().ok_or_else(|| "identity unavailable".into())
    }
    fn mode_hook(&self) -> bool {
        self.evcc.is_some()
    }
    fn set_before_set_mode(&self, hook: Option<ModeHook>) {
        if let Some(e) = &self.evcc {
            *e.before_set_mode.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
        }
    }
    async fn status(&self, fresh: bool) -> Result<Value, String> {
        Ok(self.inner.status(fresh).await)
    }
    async fn charge(&self, amps: f64, o: ChargeOpts) -> Result<Value, String> {
        let so = StepOpts { limited: o.limited, resend: o.resend, proceed: o.proceed, ..StepOpts::default() };
        Ok(self.inner.charge(amps, &so).await)
    }
    async fn stop(&self, o: StopOpts) -> Result<Value, String> {
        Ok(self.inner.stop(&StepOpts { limited: o.limited, resend: o.resend, ..StepOpts::default() }).await)
    }
    async fn release(&self) -> Result<Value, String> {
        Ok(self.inner.release().await)
    }
    async fn limit(&self, amps: f64, o: Option<LimitOpts>) -> Result<Value, String> {
        if !self.inner.has("limit") {
            return self.not_a_function("limit");
        }
        let so = o.map_or_else(StepOpts::default, |o| StepOpts {
            resume: o.resume,
            stepwise: o.stepwise,
            proceed: o.proceed,
            ..StepOpts::default()
        });
        Ok(self.inner.limit(amps, &so).await)
    }
    async fn unlimit(&self, orig_current_a: Option<f64>) -> Result<Value, String> {
        if !self.inner.has("unlimit") {
            return self.not_a_function("unlimit");
        }
        Ok(self.inner.unlimit(orig_current_a).await)
    }
    async fn limit_state(&self, limit_a: f64) -> Result<Value, String> {
        if !self.inner.has("limitState") {
            return self.not_a_function("limitState");
        }
        Ok(self.inner.limit_state(limit_a).await)
    }
    async fn dvhub_state(&self, ref_state: &Value) -> Result<Value, String> {
        if !self.inner.has("dvhubState") {
            return self.not_a_function("dvhubState");
        }
        Ok(self.inner.dvhub_state(&current_as(ref_state)).await)
    }
    async fn halt_release(&self) -> Result<Value, String> {
        if !self.inner.has("haltRelease") {
            return self.not_a_function("haltRelease");
        }
        Ok(self.inner.halt_release().await)
    }
    async fn set_phases(&self, phases: f64) -> Result<Value, String> {
        if !self.inner.has("setPhases") {
            return self.not_a_function("setPhases");
        }
        let p = if phases.is_finite() { phases.clamp(0.0, 255.0) as u8 } else { 0 };
        Ok(self.inner.set_phases(p).await)
    }
    async fn restore_current(&self, amps: f64) -> Result<Value, String> {
        if !self.inner.has("restoreCurrent") {
            return self.not_a_function("restoreCurrent");
        }
        Ok(self.inner.restore_current(amps).await)
    }
}

/// Die Fabrik für `ctx.ports.charger_adapters`.
pub struct HubChargerAdapters {
    pub cache: Arc<AdapterCache<dyn Charger>>,
    pub evcc: Arc<dyn EvccApi>,
    pub read_only: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ChargerAdapters for HubChargerAdapters {
    fn get(&self, _cfg: &Value, bc: &Value) -> Option<Arc<dyn ChargerAdapter>> {
        let t = bc.get("charger").and_then(Value::as_str).unwrap_or_default();
        if let Some(a) = self.cache.get(t) {
            return Some(Arc::new(BridgeCharger::direct(a)));
        }
        let lp = dvhub_config::js::to_number(bc.get("loadpoint"));
        let lp = if lp.is_finite() { lp as i64 } else { 0 };
        let stop_mode = bc.get("stopMode").and_then(Value::as_str).unwrap_or_default().to_string();
        let a = create_evcc_adapter(
            Arc::clone(&self.evcc),
            Arc::new(move || lp),
            Arc::new(move || stop_mode.clone()),
            Arc::clone(&self.read_only),
        );
        Some(Arc::new(BridgeCharger::evcc(a)))
    }
}

//! Sicht der E-Auto-Planung auf den Node-`ctx` (nur lesen): Config, Fahrzeug-/Wallbox-Quellen, `state.optimizer`.
//!
//! Jede Methode bildet genau einen Node-Zugriff ab und liefert den Wert in Node-Form (JSON). `None` heißt „Dienst bzw.
//! Methode fehlt“ (Node `ctx.x?.getState?.()` → `undefined`); `Some(Value::Null)` heißt „Dienst da, liefert null“.
//! Die Umsetzung im Laufzeitbetrieb ([`crate::service::CtxSources`]) liest die Ports der Pakete `dvhub-devices` (Wallbox,
//! Fahrzeuge) und die Zustandsscheibe `optimizer` (`dvhub-optimizer`); Tests und Vektoren setzen eigene Umsetzungen ein.

use serde_json::Value;

pub trait EvSources: Send + Sync {
    /// `ctx.getCfg()` (wirksame Config).
    fn cfg(&self) -> dvhub_core::SharedConfig;
    /// `ctx.state.optimizer` (Scheibe von `dvhub-optimizer`); fehlt → `Null`.
    fn optimizer_state(&self) -> Value {
        Value::Null
    }
    /// `ctx.teslamateService.getState()`; `None` = kein TeslaMate-Dienst.
    fn teslamate_state(&self) -> Option<Value> {
        None
    }
    /// `ctx.teslamateService.getFieldUpdatedAt?.()` (`None` = Methode fehlt).
    fn teslamate_field_updated_at(&self) -> Option<Value> {
        None
    }
    /// `ctx.teslamateService.lastUpdateAt`.
    fn teslamate_last_update_at(&self) -> Value {
        Value::Null
    }
    /// `ctx.mainWallbox?.state?.()`.
    fn main_wallbox_state(&self) -> Option<Value> {
        None
    }
    /// `ctx.mainWallbox?.isDirect?.()`.
    fn main_wallbox_is_direct(&self) -> bool {
        false
    }
    /// `ctx.mainWallbox.label()` (nur bei direkter Box gelesen).
    fn main_wallbox_label(&self) -> Value {
        Value::Null
    }
    /// `ctx.evccIntegration?.getLoadpoints?.()`.
    fn evcc_loadpoints(&self) -> Option<Value> {
        None
    }
    /// `ctx.evccIntegration?.getStatus?.()`.
    fn evcc_status(&self) -> Option<Value> {
        None
    }
    /// `ctx.vehicleEvcc?.getState?.()`.
    fn vehicle_evcc_state(&self) -> Option<Value> {
        None
    }
    /// `ctx.vehicleMqtt?.getState?.()`.
    fn vehicle_mqtt_state(&self) -> Option<Value> {
        None
    }
    /// `ctx.vehiclePull?.getState?.(kind)` (`kind` = `http` | `homeassistant`).
    fn vehicle_pull_state(&self, _kind: &str) -> Option<Value> {
        None
    }
    /// `ctx.chargerStatus?.fresh?.()`.
    fn charger_fresh(&self) -> Option<Value> {
        None
    }
    /// `ctx.evSocMemory?.get?.()`.
    fn ev_soc_memory(&self) -> Option<Value> {
        None
    }
}

/// Feste Werte (Tests, Vorschau): alles als JSON hinterlegt.
#[derive(Debug, Clone, Default)]
pub struct StaticSources {
    pub cfg: Value,
    pub optimizer: Value,
    pub teslamate_state: Option<Value>,
    pub teslamate_field_updated_at: Option<Value>,
    pub teslamate_last_update_at: Value,
    pub main_wallbox: Option<Value>,
    pub main_wallbox_direct: bool,
    pub main_wallbox_label: Value,
    pub evcc_loadpoints: Option<Value>,
    pub evcc_status: Option<Value>,
    pub vehicle_evcc: Option<Value>,
    pub vehicle_mqtt: Option<Value>,
    pub vehicle_pull_http: Option<Value>,
    pub vehicle_pull_ha: Option<Value>,
    pub charger_fresh: Option<Value>,
    pub soc_memory: Option<Value>,
}

impl EvSources for StaticSources {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.cfg.clone().into()
    }
    fn optimizer_state(&self) -> Value {
        self.optimizer.clone()
    }
    fn teslamate_state(&self) -> Option<Value> {
        self.teslamate_state.clone()
    }
    fn teslamate_field_updated_at(&self) -> Option<Value> {
        self.teslamate_field_updated_at.clone()
    }
    fn teslamate_last_update_at(&self) -> Value {
        self.teslamate_last_update_at.clone()
    }
    fn main_wallbox_state(&self) -> Option<Value> {
        self.main_wallbox.clone()
    }
    fn main_wallbox_is_direct(&self) -> bool {
        self.main_wallbox_direct
    }
    fn main_wallbox_label(&self) -> Value {
        self.main_wallbox_label.clone()
    }
    fn evcc_loadpoints(&self) -> Option<Value> {
        self.evcc_loadpoints.clone()
    }
    fn evcc_status(&self) -> Option<Value> {
        self.evcc_status.clone()
    }
    fn vehicle_evcc_state(&self) -> Option<Value> {
        self.vehicle_evcc.clone()
    }
    fn vehicle_mqtt_state(&self) -> Option<Value> {
        self.vehicle_mqtt.clone()
    }
    fn vehicle_pull_state(&self, kind: &str) -> Option<Value> {
        match kind {
            "http" => self.vehicle_pull_http.clone(),
            "homeassistant" => self.vehicle_pull_ha.clone(),
            _ => None,
        }
    }
    fn charger_fresh(&self) -> Option<Value> {
        self.charger_fresh.clone()
    }
    fn ev_soc_memory(&self) -> Option<Value> {
        self.soc_memory.clone()
    }
}

//! Fassade zu fremden Diensten für Familie und MQTT-Ausgabe (Node: `ctx.deviceService`, `ctx.mainWallbox`,
//! `ctx.evccIntegration`, `ctx.eosEvccBridge`, `ctx.teslamateService`, `ctx.optimizerService`, `ctx.historyApi`,
//! `ctx.epexNowNext`, `ctx.applyManualControlWrite`, `ctx.setEmergencyStop`, `ctx.applyEvConfigPatch`, Abholsenke).
//!
//! Die Besitzer (`dvhub-kern`, `dvhub-devices`, `dvhub-optimizer`, `dvhub-ev`, `dvhub-history`, `dvhub-prices`) haben dafür noch keine Kern-Ports. Bis dahin liefert
//! [`CtxServices`] nur, was `dvhub-core` schon kennt, und sonst „Dienst fehlt“ (`None`) – genau Nodes Verhalten ohne
//! den Dienst (`ctx.x?.y?.()`, D-22). **Schreiben** geht nie an der Fassade vorbei und die Fassade schreibt selbst
//! nichts: Sollwerte und Not-Halt gehören `dvhub-kern` (Tor), Wallbox/Geräte `dvhub-devices` (Tor), E-Auto-Konfig `dvhub-ev`.

use async_trait::async_trait;
use dvhub_core::Ctx;
use serde_json::Value;
use std::sync::{Arc, RwLock};

/// Hauptwallbox (Node `main-wallbox.js`): direkt angebunden oder evcc.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MainWallbox {
    /// `isDirect()`.
    pub direct: bool,
    /// `type()`.
    pub kind: Value,
    /// `state().modes`.
    pub modes: Value,
    /// `state().mode`.
    pub mode: Value,
    /// `loadpoints()`.
    pub loadpoints: Vec<Value>,
}

/// Ergebnis eines Dienstaufrufs: `None` = Dienst fehlt, `Some(Err)` = Dienst warf (Node `catch (err)`).
pub type Call<T> = Option<Result<T, String>>;

#[async_trait]
pub trait AppServices: Send + Sync {
    /// `deviceService.getDevices()`.
    fn devices(&self) -> Option<Vec<Value>> {
        None
    }
    /// `deviceService.setDeviceOutput(id, on)` (`dvhub-devices`, über das Tor).
    async fn device_output(&self, _id: &str, _on: bool) -> Option<Value> {
        None
    }
    /// `ctx.mainWallbox`.
    fn main_wallbox(&self) -> Option<MainWallbox> {
        None
    }
    /// `evccIntegration.getLoadpoints()`.
    fn evcc_loadpoints(&self) -> Call<Vec<Value>> {
        None
    }
    /// `evccIntegration.getStatus()`.
    fn evcc_status(&self) -> Option<Value> {
        None
    }
    /// `mainWallbox.setMode(mode, lp)` bzw. ohne Hauptwallbox `evccIntegration.setMode(lp, mode)`; `None` = keins
    /// von beiden (`wallbox not available`).
    async fn wallbox_set_mode(&self, _mode: &str, _loadpoint: Value) -> Option<Value> {
        None
    }
    /// `eosEvccBridge.getOverride()`; äußeres `None` = keine Brücke.
    fn ev_override(&self) -> Option<Value> {
        None
    }
    /// Brücke mit `setOverride` vorhanden.
    fn ev_bridge(&self) -> bool {
        false
    }
    /// `bridge.setOverride({kind:'stop'})`.
    async fn ev_set_stop(&self) -> Value {
        serde_json::json!({ "ok": false, "error": "wallbox bridge not available" })
    }
    /// `bridge.clearOverride()`.
    async fn ev_clear_override(&self) -> Value {
        serde_json::json!({ "ok": false, "error": "wallbox bridge not available" })
    }
    /// `teslamateService.getState()` + `lastUpdateAt`.
    fn tesla(&self) -> Call<(Value, Value)> {
        None
    }
    /// `optimizerService.getStatus()`.
    fn optimizer_status(&self) -> Call<Value> {
        None
    }
    /// `ctx.epexNowNext()`.
    fn epex_now_next(&self, _now_ms: i64) -> Option<Value> {
        None
    }
    /// `historyApi.getSummary({view, date})` → `result` (mit `body.kpis`).
    async fn history_summary(&self, _view: &str, _date: &str) -> Call<Value> {
        None
    }
    /// `ctx.applyManualControlWrite({target, value, actor, reason})` (`dvhub-kern`, Tor).
    async fn manual_control_write(&self, _target: &str, _value: f64, _actor: &Value, _reason: &str) -> Option<Value> {
        None
    }
    /// `ctx.setEmergencyStop({on, actor})` (`dvhub-kern`).
    async fn set_emergency_stop(&self, _on: bool, _actor: &Value) -> Option<Value> {
        None
    }
    /// `ctx.applyEvConfigPatch({body, actor})` (`dvhub-ev`).
    async fn ev_config_patch(&self, _body: Value, _actor: &Value) -> Option<Value> {
        None
    }
    /// Abholsenke `pickup.handOut(now)` (`{suspended, control, gridLimit, …}`); `None` = selbst bilden.
    fn pickup(&self, _now_ms: i64) -> Option<Value> {
        None
    }
    /// `loadSchedulableDevices(cfg).devices` (planbare Geräte, `dvhub-optimizer`).
    fn scheduled_devices(&self) -> Vec<Value> {
        Vec::new()
    }
    /// `ctx.supportTunnel?.liteStatus?.().open`.
    fn support_tunnel_open(&self) -> bool {
        false
    }
    /// `APP_VERSION.versionLabel`.
    fn app_version(&self) -> Option<String> {
        None
    }
    /// `licenseService.isProActive()`; `None` = kein Lizenzdienst.
    fn pro_active(&self) -> Option<bool> {
        None
    }
}

/// Was der Kern heute schon hat: Pro-Stand über `ctx.license`. Alles andere fehlt, bis der Kern die Ports dafür setzt.
pub struct CtxServices {
    pub ctx: Ctx,
}

#[async_trait]
impl AppServices for CtxServices {
    fn pro_active(&self) -> Option<bool> {
        Some(self.ctx.license.status().pro)
    }
}

fn slot() -> &'static RwLock<Option<Arc<dyn AppServices>>> {
    static S: RwLock<Option<Arc<dyn AppServices>>> = RwLock::new(None);
    &S
}

/// Umsetzung einsetzen (Verdrahtung, Tests). `None` = zurück auf [`CtxServices`].
pub fn set_app_services(s: Option<Arc<dyn AppServices>>) {
    *slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = s;
}

/// Die eingesetzte Umsetzung, sonst [`CtxServices`] über `ctx`.
pub fn app_services(ctx: &Ctx) -> Arc<dyn AppServices> {
    slot().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone().unwrap_or_else(|| Arc::new(CtxServices { ctx: ctx.clone() }))
}

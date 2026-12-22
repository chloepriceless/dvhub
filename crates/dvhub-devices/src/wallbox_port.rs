//! `WallboxPort` (`dvhub-devices` → `dvhub-grid`, `dvhub-ev`, `dvhub-kern`): die Geräteseite einer Leistungsgrenze an der Hauptwallbox.
//!
//! Node hat dafür keinen eigenen Baustein: die Grenze setzt die EOS-Brücke (`ensureLimit` in `eos-evcc-bridge.js`,
//! `dvhub-ev`) mit den Treiber-Methoden `limit`/`unlimit`/`limitState`/`stop`/`charge`. Dieser Port bildet genau diesen
//! Geräteschritt ab, mit Rücklesung („angefragt ≠ geliefert“):
//!
//! * Grenze unter dem Mindeststrom (`applyGridCap`: `capA < max(6, evMinCurrentA)`) → `stop`, bestätigt, wenn die Box
//!   laut frischer Abfrage nicht lädt.
//! * Box mit Grenz-API (`limit`, `unlimit`, `limitState`) → `limit(A, {stepwise})`, bestätigt über `limitState`.
//! * sonst nur, wenn die Box lädt: `charge(A, {resend})`, bestätigt, wenn sie danach nicht klar darüber lädt
//!   (`chargingAbove`: > Grenze + max(300 W, 5 %) oder > A + 1). Lädt sie nicht, bleibt sie unberührt (ein
//!   Ladebefehl könnte sie starten) → nicht bestätigt, der Aufrufer prüft im nächsten Takt wieder.
//! * `None` → `unlimit` (sonst `release`).
//!
//! Die Kette darum (Nachweis je Box-Identität, „erst senken, dann anheben“, Rückhalt mit Grund) bleibt bei der
//! Brücke (`dvhub-ev`) bzw. dem §14a-Dienst (`dvhub-grid`).

use async_trait::async_trait;
use dvhub_core::ports::{AppliedLimit, PortError, PortResult, WallboxPort, WallboxStatus};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_io::{ChargerRef, Io, is_ok, js_max, num_of};
use crate::wallbox_main_wallbox::MainWallbox;
use crate::wallbox_steps::StepOpts;

const VOLTAGE_V: f64 = 230.0;
const NORM_MIN_A: f64 = 6.0;

pub struct DeviceWallboxPort {
    pub main: Arc<MainWallbox>,
    /// evcc-Anbindung (Node `ctx.evccIntegration`) für [`WallboxPort::status_json`].
    pub evcc: Option<Arc<dyn crate::evcc_integration::EvccApi>>,
    /// Abfrage der direkten Box (Node `ctx.chargerStatus`).
    pub charger_status: Option<Arc<dyn crate::wallbox_charger_status::ChargerStatusView>>,
    /// EOS-Brücke (`dvhub-ev`).
    pub bridge: crate::wallbox_main_wallbox::BridgeGetter,
    pub cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    pub get_adapter: Arc<dyn Fn(&str) -> Option<ChargerRef> + Send + Sync>,
    pub io: Io,
    /// Mitgelieferte Profile ohne Victron-Wallbox-Steuerung (`unsupportedProfileIds()`); `None` = Liste fehlt.
    pub unsupported: Arc<dyn Fn() -> Option<std::collections::BTreeSet<String>> + Send + Sync>,
}

/// Phasen und Mindeststrom wie `resolveEvccBridgeConfig`.
fn phases_min(cfg: &Value) -> (f64, f64) {
    let opt = cfg.get("optimizer").cloned().unwrap_or(Value::Null);
    let phases = if num_of(opt.get("evPhases")) == 1.0 { 1.0 } else { 3.0 };
    let m = num_of(opt.get("evMinCurrentA"));
    (phases, if m.is_finite() && m > 0.0 { m } else { 6.0 })
}

fn has_limit_api(c: &ChargerRef) -> bool {
    ["limit", "unlimit", "limitState"].iter().all(|m| c.has(m))
}

impl DeviceWallboxPort {
    fn applied(&self, id: &str, requested_w: Option<f64>, applied_w: Option<f64>, confirmed: bool) -> AppliedLimit {
        AppliedLimit { wallbox: id.to_string(), requested_w, applied_w, confirmed, ts_ms: self.io.now_ms() as i64 }
    }
    fn fail(r: &Value) -> PortError {
        PortError::Rejected {
            code: r.get("error").and_then(Value::as_str).unwrap_or("wallbox_error").to_string(),
            message: r.get("detail").and_then(Value::as_str).map(str::to_string),
        }
    }
}

#[async_trait]
impl WallboxPort for DeviceWallboxPort {
    fn list(&self) -> Vec<WallboxStatus> {
        let s = self.main.state();
        if s["available"] != json!(true) {
            return Vec::new();
        }
        let (phases, _) = phases_min(&(self.cfg)());
        vec![WallboxStatus {
            id: s["type"].as_str().unwrap_or("").to_string(),
            adapter: s["source"].as_str().unwrap_or("").to_string(),
            connected: s["connected"].as_bool(),
            charging: s["charging"].as_bool(),
            power_w: s["powerW"].as_f64(),
            limit_w: None,
            phases: Some(phases as u8),
            extra: s,
        }]
    }

    fn has_evcc_bridge(&self) -> bool {
        (self.bridge)().is_some()
    }
    fn grid_cap_bound_w(&self) -> Option<f64> {
        (self.bridge)().and_then(|b| b.grid_cap_bound_w()).filter(|w| w.is_finite())
    }
    fn extra_cars(&self) -> Vec<dvhub_core::ports::ExtraCarRange> {
        (self.bridge)().map(|b| b.extra_cars()).unwrap_or_default()
    }
    fn evcc_max_before(&self, loadpoint: i64) -> Option<Option<f64>> {
        (self.bridge)().and_then(|b| b.evcc_max_before(loadpoint))
    }
    fn charger_steerable(&self) -> Option<bool> {
        (self.bridge)().and_then(|b| b.charger_steerable())
    }
    fn victron_wallbox_blocked(&self, cfg: &Value) -> Option<bool> {
        Some(crate::wallbox_victron_host::victron_wallbox_blocked(cfg, (self.unsupported)().as_ref()))
    }
    async fn tick(&self) {
        if let Some(b) = (self.bridge)() {
            b.tick().await;
        }
    }
    async fn limits_changed(&self) -> PortResult<()> {
        match (self.bridge)() {
            Some(b) => b.limits_changed().await.map_err(PortError::Other),
            None => Ok(()),
        }
    }
    /// `{evcc: ctx.evccIntegration.getStatus(), charger: ctx.chargerStatus.fresh()}` (je `null`, wenn nicht da).
    fn status_json(&self) -> Value {
        json!({
            "evcc": self.evcc.as_ref().map_or(Value::Null, |e| e.status()),
            "charger": self.charger_status.as_ref().and_then(|c| c.fresh()).unwrap_or(Value::Null),
        })
    }

    async fn set_limit(&self, id: &str, w: Option<f64>, reason: &str) -> PortResult<AppliedLimit> {
        let kind = self.main.kind();
        if id != kind && id != "main" {
            return Err(PortError::Unavailable(format!("Wallbox {id} nicht gewählt ({kind})")));
        }
        // Not-Halt „als ob aus“: keine Writes.
        if self.io.halted() {
            return Err(PortError::Rejected { code: "emergency_stop_active".into(), message: Some(reason.to_string()) });
        }
        let Some(c) = (self.get_adapter)(&kind).filter(|c| c.is_configured()) else {
            return Err(PortError::Unavailable("Wallbox nicht eingerichtet".into()));
        };
        let Some(cap_w) = w.filter(|x| x.is_finite()) else {
            let r = if c.has("unlimit") { c.unlimit(None).await } else { c.release().await };
            return if is_ok(&r) { Ok(self.applied(&kind, None, None, true)) } else { Err(Self::fail(&r)) };
        };
        let (phases, min_a) = phases_min(&(self.cfg)());
        let cap_a = cap_w / (VOLTAGE_V * phases);
        if cap_a < js_max(NORM_MIN_A, min_a) {
            let r = c.stop(&StepOpts::default()).await;
            if !is_ok(&r) {
                return Err(Self::fail(&r));
            }
            let st = c.status(true).await;
            let idle = is_ok(&st) && st.get("charging") == Some(&json!(false));
            return Ok(self.applied(&kind, Some(cap_w), Some(0.0), idle));
        }
        let amps = ((cap_a * 10.0).floor() / 10.0).floor();
        let applied_w = amps * VOLTAGE_V * phases;
        if has_limit_api(&c) {
            let r = c.limit(amps, &StepOpts { stepwise: true, ..StepOpts::default() }).await;
            if !is_ok(&r) {
                return Err(Self::fail(&r));
            }
            let ls = c.limit_state(amps).await;
            let confirmed = ls.get("known") == Some(&json!(true)) && ls.get("active") == Some(&json!(true));
            return Ok(self.applied(&kind, Some(cap_w), Some(applied_w), confirmed));
        }
        let st = c.status(true).await;
        if !(is_ok(&st) && st.get("charging") == Some(&json!(true))) {
            return Ok(self.applied(&kind, Some(cap_w), None, false));
        }
        let r = c.charge(amps, &StepOpts { resend: true, ..StepOpts::default() }).await;
        if !is_ok(&r) {
            return Err(Self::fail(&r));
        }
        let st = c.status(true).await;
        let above = is_ok(&st) && st.get("charging") == Some(&json!(true)) && {
            let pw = st.get("powerW").filter(|v| !v.is_null()).map_or(f64::NAN, |v| num_of(Some(v)));
            let ca = st.get("currentA").filter(|v| !v.is_null()).map_or(f64::NAN, |v| num_of(Some(v)));
            pw > cap_w + js_max(300.0, cap_w * 0.05) || ca > amps + 1.0
        };
        Ok(self.applied(&kind, Some(cap_w), Some(applied_w), is_ok(&st) && !above))
    }
}

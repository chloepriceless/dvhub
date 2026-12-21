//! `services/wallbox/ev-charging.js` @84694cce — lädt das E-Auto gerade (Heizstab-Option „Pausieren, solange das
//! E-Auto lädt“)? `None` = unbekannt.

use serde_json::Value;
use std::sync::Arc;

use crate::evcc_integration::EvccApi;
use crate::wallbox_io::{ChargerRef, is_ok, num_of};
use crate::wallbox_types::is_direct;

pub const EV_CHARGING_MIN_W: f64 = 100.0;
const EVCC_STALE_MS: f64 = 3.0 * 60_000.0;

pub struct EvChargingProbe {
    pub cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    pub evcc: Option<Arc<dyn EvccApi>>,
    pub get_adapter: Arc<dyn Fn(&str) -> Option<ChargerRef> + Send + Sync>,
    pub now: Arc<dyn Fn() -> f64 + Send + Sync>,
}

impl EvChargingProbe {
    pub async fn is_ev_charging(&self) -> Option<bool> {
        let cfg = (self.cfg)();
        let t = cfg.pointer("/wallbox/type").and_then(Value::as_str).unwrap_or("");
        if is_direct(t) {
            let a = (self.get_adapter)(t)?;
            if !a.is_configured() {
                return None;
            }
            let st = a.status(false).await;
            if !is_ok(&st) {
                return None;
            }
            if st.get("charging") != Some(&Value::Bool(true)) {
                return Some(false);
            }
            let p = st.get("powerW");
            return Some(matches!(p, None | Some(Value::Null)) || num_of(p) > EV_CHARGING_MIN_W);
        }
        let st = self.evcc.as_ref()?.status();
        if !st.get("url").is_some_and(|u| dvhub_config::js::truthy(Some(u))) {
            return None;
        }
        let at = num_of(st.get("lastPolledAt"));
        if !dvhub_config::js::truthy(st.get("lastPolledAt")) || (self.now)() - at > EVCC_STALE_MS {
            return None;
        }
        let lps = st.get("loadpoints").and_then(Value::as_array).cloned().unwrap_or_default();
        Some(lps.iter().any(|lp| lp.get("charging") == Some(&Value::Bool(true)) && num_of(lp.get("chargePowerW")) > EV_CHARGING_MIN_W))
    }
}

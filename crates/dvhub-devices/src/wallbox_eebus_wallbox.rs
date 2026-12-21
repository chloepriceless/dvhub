//! `services/wallbox/eebus-wallbox.js` @84694cce — Wallbox über EEBUS (Go-Hilfsprozess `dvhub-eebus`):
//! LPC-Grenze (W) oder – bei OPEV mit gestecktem Auto – Stromgrenzen je Phase.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_max_of, js_min, n, num_of, read_only_res};
use crate::wallbox_steps::{StepOpts, below_min, may_proceed, step_aborted};

const VOLTAGE_V: f64 = 230.0;
const CHARGING_MIN_W: f64 = 100.0;
const MISSING: &str = "EEBUS-Wallbox: EEBUS aus oder Gerät nicht gekoppelt (Integrationen → EEBUS)";

/// Was der Treiber vom EEBUS-Dienst braucht (Node `ctx.eebus`: `deviceInfo`, `setEmsLimit`, `setEvCurrentLimits`,
/// `evMinCurrentA`). Liefert `dvhub-iface` über den EEBUS-Port.
#[async_trait]
pub trait EebusWallboxApi: Send + Sync {
    /// `deviceInfo(ski)`: `{ connected, hasLpc, name, powerW, ev: { connected, opev, opevStop, maxA, powerW, phasesA, soc } }`.
    fn device_info(&self, ski: &str) -> Option<Value>;
    async fn set_ems_limit(&self, ski: &str, w: Option<f64>) -> Value;
    /// `None` = keine Strom-Vorgabe (zurücknehmen). Fehlt die Fähigkeit: `None` aus [`Self::has_ev_limits`].
    async fn set_ev_current_limits(&self, ski: &str, amps: Option<Vec<f64>>) -> Value;
    fn has_ev_limits(&self) -> bool;
    fn ev_min_current_a(&self, ski: &str) -> Option<f64>;
}

/// Der EEBUS-Dienst aus `ctx.ports.eebus` (`dvhub-iface`), je Aufruf gelesen. Node `ctx.eebus` gibt es immer; läuft der Dienst
/// nicht, antwortet er „eebus not running“ (Vorgabe des Ports).
pub struct PortEebus(pub dvhub_core::Slot<dyn dvhub_core::ports::EebusPort>);

#[async_trait]
impl EebusWallboxApi for PortEebus {
    fn device_info(&self, ski: &str) -> Option<Value> {
        self.0.get().device_info(ski)
    }
    async fn set_ems_limit(&self, ski: &str, w: Option<f64>) -> Value {
        self.0.get().set_ems_limit(ski, w).await
    }
    async fn set_ev_current_limits(&self, ski: &str, amps: Option<Vec<f64>>) -> Value {
        self.0.get().set_ev_current_limits(ski, amps).await
    }
    fn has_ev_limits(&self) -> bool {
        self.0.get().has_ev_limits()
    }
    fn ev_min_current_a(&self, ski: &str) -> Option<f64> {
        self.0.get().ev_min_current_a(ski)
    }
}

pub struct EebusWallbox {
    s: Settings,
    io: Io,
    eebus: Arc<dyn Fn() -> Option<Arc<dyn EebusWallboxApi>> + Send + Sync>,
    lpc_set: AtomicBool,
}

pub fn create_eebus_wallbox_adapter(
    s: Settings,
    io: Io,
    eebus: Arc<dyn Fn() -> Option<Arc<dyn EebusWallboxApi>> + Send + Sync>,
) -> ChargerRef {
    Arc::new(EebusWallbox { s, io, eebus, lpc_set: AtomicBool::new(false) })
}

fn failed(r: &Value) -> bool {
    r.get("ok") == Some(&Value::Bool(false))
}

impl EebusWallbox {
    fn ski(&self) -> String {
        crate::wallbox_io::setting_str(&(self.s)(), "ski").to_lowercase()
    }
    fn phases(&self) -> f64 {
        if num_of((self.s)().get("phases")) == 1.0 { 1.0 } else { 3.0 }
    }
    fn opev_ev(&self, e: &Arc<dyn EebusWallboxApi>) -> Option<Value> {
        let ev = e.device_info(&self.ski())?.get("ev").cloned()?;
        (dvhub_config::js::truthy(ev.get("connected")) && dvhub_config::js::truthy(ev.get("opev")) && e.has_ev_limits()).then_some(ev)
    }
    async fn lpc(&self, e: &Arc<dyn EebusWallboxApi>, w: Option<f64>) -> Value {
        if let Err(err) = self.io.permit_write("wallbox:eebus", "lpc").await {
            return json!({"ok": false, "error": err});
        }
        let r = e.set_ems_limit(&self.ski(), w).await;
        if !failed(&r) {
            self.lpc_set.store(w.is_some(), Ordering::SeqCst);
        }
        r
    }
    async fn ev_limits(&self, e: &Arc<dyn EebusWallboxApi>, amps: Option<Vec<f64>>) -> Value {
        if let Err(err) = self.io.permit_write("wallbox:eebus", "evCurrentLimits").await {
            return json!({"ok": false, "error": err});
        }
        e.set_ev_current_limits(&self.ski(), amps).await
    }
    async fn control(&self, amps: Vec<f64>, lpc_w: f64, stop: bool, o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let Some(e) = (self.eebus)().filter(|_| !self.ski().is_empty()) else { return json!({"ok": false, "error": MISSING}) };
        if let Some(ev) = self.opev_ev(&e)
            && (!stop || dvhub_config::js::truthy(ev.get("opevStop")))
        {
            if o.limited {
                let min_a = e.ev_min_current_a(&self.ski());
                if !stop && min_a.is_some_and(|m| amps[0] < m) {
                    return below_min();
                }
                let r = self.ev_limits(&e, Some(amps)).await;
                if failed(&r) || !self.lpc_set.load(Ordering::SeqCst) {
                    return r;
                }
                return if may_proceed(o) { self.lpc(&e, None).await } else { step_aborted() };
            }
            if self.lpc_set.load(Ordering::SeqCst) {
                let r = self.lpc(&e, None).await;
                if failed(&r) {
                    return r;
                }
            }
            return self.ev_limits(&e, Some(amps)).await;
        }
        self.lpc(&e, Some(lpc_w)).await
    }
}

#[async_trait]
impl Charger for EebusWallbox {
    fn kind(&self) -> &'static str {
        "eebus"
    }
    fn is_configured(&self) -> bool {
        let ski = self.ski();
        !ski.is_empty()
            && (self.eebus)().is_some_and(|e| {
                e.device_info(&ski).is_some_and(|i| dvhub_config::js::truthy(i.get("hasLpc"))) || self.opev_ev(&e).is_some()
            })
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        let amps = js_max(6.0, a.floor());
        let max = (self.eebus)().and_then(|e| self.opev_ev(&e)).map(|ev| num_of(ev.get("maxA"))).unwrap_or(f64::NAN);
        let cur = if max.is_finite() && max >= 6.0 { js_min(amps, max) } else { amps };
        self.control(vec![cur], amps * VOLTAGE_V * self.phases(), false, o).await
    }
    async fn stop(&self, o: &StepOpts) -> Value {
        self.control(vec![0.0], 0.0, true, o).await
    }
    async fn release(&self) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let Some(e) = (self.eebus)().filter(|_| !self.ski().is_empty()) else { return json!({"ok": false, "error": MISSING}) };
        if self.opev_ev(&e).is_some() {
            let r = self.ev_limits(&e, None).await;
            if failed(&r) || !self.lpc_set.load(Ordering::SeqCst) {
                return r;
            }
        }
        self.lpc(&e, None).await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(info) = (self.eebus)().and_then(|e| e.device_info(&self.ski())) else { return json!({"ok": false, "error": MISSING}) };
        if !dvhub_config::js::truthy(info.get("connected")) {
            return json!({"ok": false, "error": "EEBUS-Wallbox nicht verbunden"});
        }
        let g = |v: &Value, k: &str| v.get(k).cloned().unwrap_or(Value::Null);
        if let Some(ev) = info.get("ev").filter(|e| dvhub_config::js::truthy(Some(e))) {
            let p = num_of(ev.get("powerW").filter(|v| !v.is_null()).or(info.get("powerW")));
            let amps: Vec<f64> = ev
                .get("phasesA")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_f64).filter(|x| x.is_finite()).collect())
                .unwrap_or_default();
            let conn = dvhub_config::js::truthy(ev.get("connected"));
            let charging = conn && p.is_finite() && p > CHARGING_MIN_W;
            let soc = ev.get("soc").and_then(Value::as_f64).filter(|s| s.is_finite());
            return json!({
                "ok": true,
                "connected": g(ev, "connected"),
                "charging": charging,
                "carState": if charging { json!("charging") } else if conn { json!("waiting") } else { Value::Null },
                "powerW": if p.is_finite() { n(p) } else { Value::Null },
                "currentA": if amps.is_empty() { Value::Null } else { n(js_max_of(&amps)) },
                "vehicleSocPct": if conn { soc.map_or(Value::Null, n) } else { Value::Null },
                "raw": {"hasLpc": g(&info, "hasLpc"), "name": g(&info, "name"), "opev": g(ev, "opev")},
            });
        }
        let p = num_of(info.get("powerW"));
        let charging = p.is_finite().then_some(p > CHARGING_MIN_W);
        json!({
            "ok": true,
            "connected": if charging == Some(true) { json!(true) } else { Value::Null },
            "charging": charging == Some(true),
            "carState": if charging == Some(true) { json!("charging") } else { Value::Null },
            "powerW": if p.is_finite() { n(p) } else { Value::Null },
            "currentA": null,
            "vehicleSocPct": null,
            "raw": {"hasLpc": g(&info, "hasLpc"), "name": g(&info, "name")},
        })
    }
}

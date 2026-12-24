//! Der I/O-Anteil der EOS-Geräte-Brücke als [`DeviceBridgeIo`]-Umsetzung (Port `device_bridge_io`):
//! `dvhub-optimizer` (`eos_device_bridge`) holt die Umsetzung je Aufruf fresh per
//! `ctx.ports.device_bridge_io.get()` — so hängt der Optimierer nicht an `dvhub-devices`.
//!
//! [`DevicesBridgeIo`] reicht 1:1 weiter, KEINE Logikänderung:
//! * [`DeviceBridgeIo::actuate`] = [`device_actuator::apply`] mit dem [`CtxActuatorIo`] der Brücke
//!   (`CtxActuatorIo::new(ctx.clone(), None)`, Tor-Identität `Loop::DeviceBridge` — genau wie in
//!   `dvhub-optimizer/src/eos_device_bridge.rs` `DeviceBridgeService::start`),
//! * [`DeviceBridgeIo::command_key`] = [`device_actuator::command_key`],
//! * [`DeviceBridgeIo::schedulable_devices`] = [`device_schedulable::load_schedulable_devices`],
//! * [`DeviceBridgeIo::heater_power_w`] = [`device_modulating_heater::compute_heater_power_w`],
//! * [`DeviceBridgeIo::ev_charging`] baut die E-Auto-Ladungs-Probe 1:1 wie `ev_charging_source` in
//!   `eos_device_bridge.rs` (Node `createEvChargingProbe`, `server.js:2247–2251`): [`EvChargingProbe`] über die
//!   Ports `vehicle_view` (evcc-Poll-Zustand) und `charger_adapters` (direkte Boxen) und die Konfiguration;
//!   veralteter (> 3 min)/unbekannter Zustand = `Value::Null` → die Brücke regelt normal weiter
//!   (Node-Fail-safe `eos-device-bridge.js:212–213`). Das Ergebnis steht in Node-Form als
//!   `{"ok": true, "charging": <bool>}` (Probe bekannt) bzw. `Value::Null` (unbekannt) an.
//!
//! Verdrahtet: [`crate::services`] installiert die Umsetzung in `ctx.ports.device_bridge_io`.

use crate::device_actuator::{self, CtxActuatorIo};
use crate::device_modulating_heater::compute_heater_power_w;
use crate::device_schedulable::load_schedulable_devices;
use crate::evcc_integration::EvccApi;
use crate::wallbox_ev_charging::EvChargingProbe;
use crate::wallbox_io::{self, Charger, ChargerRef};
use crate::wallbox_steps::StepOpts;
use async_trait::async_trait;
use dvhub_core::ports::VehicleView;
use dvhub_core::ports::charger::ChargerAdapter;
use dvhub_core::ports::devices::DeviceBridgeIo;
use dvhub_core::{Ctx, Slot};
use serde_json::{Value, json};
use std::sync::Arc;

/// Der evcc-Poll-Zustand als [`EvccApi`] für [`EvChargingProbe`] über den Port `vehicle_view` (`dvhub-devices` setzt ihn;
/// `evcc_status()` = Node `ctx.evccIntegration.getStatus()`). 1:1 wie `PortEvcc` in
/// `dvhub-optimizer/src/eos_device_bridge.rs`: die Probe liest nur `status()` und schreibt nie; ohne Dienst
/// liefert der Port `None` → `Value::Null` → die Probe antwortet `None` (unbekannt, Node-Fail-safe).
struct PortEvcc {
    view: Slot<dyn VehicleView>,
}

#[async_trait]
impl EvccApi for PortEvcc {
    fn status(&self) -> Value {
        self.view.get().evcc_status().unwrap_or(Value::Null)
    }
    fn loadpoints(&self) -> Vec<Value> {
        self.view.get().evcc_loadpoints().and_then(|v| v.as_array().cloned()).unwrap_or_default()
    }
    async fn set_mode(&self, _lp: i64, _mode: &str) -> Value {
        json!({"ok": false, "error": "evcc_write_unavailable"})
    }
    async fn set_max_current(&self, _lp: i64, _current_a: f64) -> Value {
        json!({"ok": false, "error": "evcc_write_unavailable"})
    }
    async fn set_phases(&self, _lp: i64, _phases: f64) -> Value {
        json!({"ok": false, "error": "evcc_write_unavailable"})
    }
    async fn refresh(&self) -> bool {
        false
    }
}

/// Eine direkte Wallbox über den Port `charger_adapters` (`dvhub-devices` setzt ihn; wie Node
/// `directWallboxAdapter(bc.charger)`) als [`ChargerRef`] für [`EvChargingProbe`]. 1:1 wie `PortCharger` in
/// `dvhub-optimizer/src/eos_device_bridge.rs`: die Probe liest nur `isConfigured()` und `status()`; die übrigen
/// Treiber-Methoden meldet [`dvhub_devices::wallbox_io::unsupported`].
struct PortCharger {
    inner: Arc<dyn ChargerAdapter>,
}

#[async_trait]
impl Charger for PortCharger {
    fn kind(&self) -> &'static str {
        // Die Probe liest `kind()` nicht (sie verzweigt schon nach `wallbox.type`).
        "wallbox"
    }
    fn is_configured(&self) -> bool {
        self.inner.is_configured()
    }
    async fn charge(&self, _current_a: f64, _o: &StepOpts) -> Value {
        wallbox_io::unsupported("charge")
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        wallbox_io::unsupported("stop")
    }
    async fn release(&self) -> Value {
        wallbox_io::unsupported("release")
    }
    async fn status(&self, fresh: bool) -> Value {
        match self.inner.status(fresh).await {
            Ok(v) => v,
            Err(e) => wallbox_io::err(e),
        }
    }
}

/// [`DeviceBridgeIo`]-Umsetzung von `dvhub-devices`: hält den Aktor-Draht ([`CtxActuatorIo`], Tor-Identität
/// `Loop::DeviceBridge`) und den [`Ctx`] für die Geräte-Platinen ([`load_schedulable_devices`],
/// [`compute_heater_power_w`]) und die E-Auto-Ladungs-Probe. Reines Weiterreichen, keine Logikänderung.
pub struct DevicesBridgeIo {
    io: CtxActuatorIo,
    ctx: Ctx,
}

impl DevicesBridgeIo {
    /// Wie `DeviceBridgeService::start` in `eos_device_bridge.rs`: `CtxActuatorIo::new(ctx.clone(), None)` —
    /// zweites Argument `None` (kein eingefrorenes Start-Handle; das Schalt-Handle kommt je Aufruf fresh aus
    /// dem Port `ctx.ports.device_service`, A-P09-26 Nacheinanderstellung).
    pub fn new(ctx: Ctx) -> Self {
        Self { io: CtxActuatorIo::new(ctx.clone(), None), ctx }
    }
}

#[async_trait]
impl DeviceBridgeIo for DevicesBridgeIo {
    fn available(&self) -> bool {
        true
    }
    async fn actuate(&self, device: &Value, command: &Value) -> Value {
        device_actuator::apply(&self.io, device, command).await
    }
    fn command_key(&self, device: &Value, command: &Value) -> String {
        device_actuator::command_key(device, command)
    }
    fn schedulable_devices(&self, cfg: &Value) -> (Vec<Value>, Vec<Value>) {
        load_schedulable_devices(cfg)
    }
    fn heater_power_w(&self, args: &Value, now_ms: f64) -> Value {
        compute_heater_power_w(args, now_ms)
    }
    /// Node `reserveHeaterLoad({..., localDateOf: (ms) => localDate(ms, tz)})` (`eos-forecast-bridge.js:1666`).
    fn reserve_heater_load(&self, args: &Value, tz: &str) -> Value {
        let tz = tz.to_string();
        let local_date_of = move |ms: f64| dvhub_types::zones::local_date(ms as i64, &tz);
        crate::device_heater_load_reservation::reserve_heater_load(args, Some(&local_date_of))
    }
    /// **Node server.js:2247–2251:** `isEvCharging: createEvChargingProbe({ cfg, evcc, getAdapter: …, now })`
    /// — Aufbau 1:1 wie `ev_charging_source` in `eos_device_bridge.rs` aus denselben Quellen
    /// (`ctx.ports.vehicle_view`, `ctx.ports.charger_adapters`, Konfiguration). Ergebnis:
    /// `{"ok": true, "charging": <bool>}`, wenn die Probe etwas sagt; `Value::Null` bei unbekanntem/
    /// veralteten Zustand (Node-Fail-safe: der Heizstab regelt normal weiter).
    async fn ev_charging(&self, _ctx_now_ms: f64) -> Value {
        let ctx = self.ctx.clone();
        let cfg_ctx = ctx.clone();
        let cfg: Arc<dyn Fn() -> Value + Send + Sync> = Arc::new(move || cfg_ctx.config.effective().to_value());
        let evcc: Arc<dyn EvccApi> = Arc::new(PortEvcc { view: ctx.ports.vehicle_view.clone() });
        let adapters = ctx.ports.charger_adapters.clone();
        let get_adapter: Arc<dyn Fn(&str) -> Option<ChargerRef> + Send + Sync> = Arc::new(move |t| {
            let a = adapters.get().get(&json!({}), &json!({"charger": t}))?;
            Some(Arc::new(PortCharger { inner: a }) as ChargerRef)
        });
        let clock = ctx.clock.clone();
        let now: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(move || clock.now_ms() as f64);
        let probe = EvChargingProbe { cfg, evcc: Some(evcc), get_adapter, now };
        match probe.is_ev_charging().await {
            Some(charging) => json!({"ok": true, "charging": charging}),
            None => Value::Null,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_MS: i64 = 1_700_000_000_000;

    fn test_ctx(cfg_v: Value) -> Ctx {
        let mut lc = dvhub_core::empty_config("/x/config.json");
        lc.raw_config = cfg_v.clone();
        lc.effective_config = cfg_v;
        dvhub_core::Ctx::for_tests(
            lc,
            Arc::new(dvhub_core::FakeClock::new(NOW_MS)),
            dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p08-bridge-io-{}", std::process::id()))),
        )
    }

    /// Gerät-Fixture wie `dvhub-optimizer/tests/eos_device_bridge.rs` (modulierender Heizstab, `mqtt_expose`).
    fn heizstab() -> Value {
        json!({
            "id": "elwa", "name": "Elwa THG", "schedulable": true, "kind": "modulating",
            "plan": {"maxPowerW": 1400, "minPowerW": 400}, "endpoint": {"type": "mqtt_expose"}
        })
    }

    /// Beleg, dass [`DevicesBridgeIo`] an denselben Code weiterreicht wie der direkte Weg
    /// (`dvhub_devices::device_actuator`/`device_schedulable`/`device_modulating_heater`).
    #[tokio::test]
    async fn actuate_und_command_key_reichen_direkt_weiter() {
        let io = DevicesBridgeIo::new(test_ctx(json!({})));
        // Ohne Endpunkt antwortet `apply` wie Node, bevor irgendetwas I/O macht.
        let r = io.actuate(&json!({"id": "x"}), &json!({"on": true})).await;
        assert_eq!(r, json!({"ok": false, "error": "no_endpoint"}), "{r}");
        // Unbekannter Endpunkt-Typ bleibt der Node-Text.
        let r = io.actuate(&json!({"id": "x", "endpoint": {"type": "irgendeine"}}), &json!({"on": true})).await;
        assert_eq!(r, json!({"ok": false, "error": "unknown_endpoint_type"}), "{r}");
        // `commandKey` wie Node (`device_actuator::command_key`): modulierend `p:<W>`, sonst `o:<0|1>`.
        assert_eq!(io.command_key(&heizstab(), &json!({"powerW": 900})), "p:900");
        let deferrable = json!({"id": "waschmaschine", "schedulable": true, "kind": "deferrable", "endpoint": {"type": "shelly"}});
        assert_eq!(io.command_key(&deferrable, &json!({"on": true})), "o:1");
    }

    /// Der Aktor läuft über den `Ctx`: ohne Geräte-Dienst (`device_service` leer) meldet der Shelly-Weg
    /// `device_service_unavailable` — wie in `eos_device_bridge.rs` (Node `createDeviceActuator` ohne Ergebnis).
    #[tokio::test]
    async fn shelly_ohne_geraete_dienst_meldet_nicht_verfuegbar() {
        let io = DevicesBridgeIo::new(test_ctx(json!({})));
        let device = json!({"id": "s1", "endpoint": {"type": "shelly", "shellyDeviceId": "shelly-1"}});
        let r = io.actuate(&device, &json!({"on": true})).await;
        assert_eq!(r, json!({"ok": false, "error": "device_service_unavailable"}), "{r}");
    }

    /// [`DeviceBridgeIo::schedulable_devices`]/[`DeviceBridgeIo::heater_power_w`] sind die Node-Funktionen
    /// [`load_schedulable_devices`]/[`compute_heater_power_w`] (Weiterreichen, keine Logikänderung).
    #[test]
    fn schedulable_und_heizer_power_wie_node() {
        let io = DevicesBridgeIo::new(test_ctx(json!({})));
        let (devices, errors) = io.schedulable_devices(&json!({"devices": [heizstab()]}));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0]["id"], json!("elwa"));
        // Heizstab-Sollwert wie Node: 900 W Überschuss zwischen 400 und 1400 W (kein Below-Min).
        let p = io.heater_power_w(&json!({"maxPowerW": 1400, "minPowerW": 400, "surplusW": 900}), NOW_MS as f64);
        assert_eq!(p, json!({"powerW": 900, "reason": "surplus_follow"}), "{p}");
    }

    /// Ohne Quellen (kein `vehicle_view`-Dienst, keine direkte Box) ist der Ladestand unbekannt →
    /// `Value::Null` (Node-Fail-safe: der Heizstab regelt normal weiter, `eos-device-bridge.js:212–213`).
    #[tokio::test]
    async fn ev_charging_ohne_quellen_null() {
        let io = DevicesBridgeIo::new(test_ctx(json!({})));
        assert!(io.ev_charging(NOW_MS as f64).await.is_null());
    }
}

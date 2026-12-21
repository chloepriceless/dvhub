//! Die eine Hauptwallbox (Node `services/wallbox/main-wallbox.js` @84694cce): Wahl unter Integrationen → Wallbox gilt
//! überall (Anzeige, Abfrage, Steuerung). Ist eine Box direkt gewählt, wird evcc nicht mehr gefragt.
//!
//! Jeder Moduswechsel läuft durch das Schloss der EOS-Brücke (`manualMode`, `dvhub-ev`), wenn eine da ist; dort gilt die
//! Leistungsgrenze. Not-Halt „als ob aus“: auch von Hand steuert DVhub die Wallbox nicht.

use serde_json::{Value, json};
use std::sync::Arc;

use crate::evcc_integration::EvccApi;
use crate::wallbox_charger_status::ChargerStatusView;
use crate::wallbox_io::{ChargerRef, Io, js_max, js_min, js_round, num_of};
use crate::wallbox_steps::StepOpts;
use crate::wallbox_types::WALLBOX_TYPES;
use crate::wallbox_victron_host::{VICTRON_WALLBOX_BLOCKED_TEXT, victron_wallbox_blocked};

pub const WALLBOX_LABELS: [(&str, &str); 24] = [
    ("evcc", "evcc"),
    ("openevse", "OpenEVSE"),
    ("goe", "go-e Charger"),
    ("wattpilot", "Fronius Wattpilot"),
    ("victron", "Victron EV Charging Station"),
    ("openwb", "openWB"),
    ("eebus", "EEBUS-Wallbox"),
    ("charx", "Phoenix Contact CHARX"),
    ("warp", "TinkerForge WARP"),
    ("ocpp", "OCPP-Wallbox"),
    ("keba", "KEBA KeContact"),
    ("heidelberg", "Amperfied / Heidelberg / Elli Gen 2"),
    ("bender", "Bender / Mennekes Professional / SMA EV Charger Business"),
    ("salia", "Hardy Barth Salia"),
    ("peblar", "Peblar"),
    ("nrgkick", "NRGkick"),
    ("abl", "ABL eM4"),
    ("smartwb", "EVSE-WiFi / smartWB"),
    ("nexblue", "Nexblue"),
    ("smartevse", "SmartEVSE"),
    ("em2go", "EM2GO"),
    ("daheimladen", "DaheimLaden"),
    ("schneider", "Schneider EVlink Pro AC"),
    ("phoenix", "Phoenix EV Charge Control"),
];

pub fn label(t: &str) -> Value {
    WALLBOX_LABELS.iter().find(|(k, _)| *k == t).map_or(Value::Null, |(_, l)| json!(l))
}

pub fn evcc_modes() -> Value {
    json!([{"mode": "off", "label": "Aus"}, {"mode": "pv", "label": "PV"}, {"mode": "minpv", "label": "Min+PV"}, {"mode": "now", "label": "Schnell"}])
}
pub fn direct_modes() -> Value {
    json!([{"mode": "off", "label": "Aus"}, {"mode": "pv", "label": "Automatisch"}, {"mode": "now", "label": "Schnell"}])
}
const EVCC_MODE_NAMES: [&str; 4] = ["off", "pv", "minpv", "now"];

pub fn wallbox_type(cfg: &Value) -> String {
    let t = cfg.pointer("/wallbox/type").and_then(Value::as_str).unwrap_or("");
    if WALLBOX_TYPES.contains(&t) { t.to_string() } else { "evcc".into() }
}

/// Lademodus einer direkten Box aus ihrem Rohzustand (go-e/Wattpilot: `frc`; Victron: `mode`).
pub fn direct_mode_from_raw(raw: &Value) -> Value {
    if let Some(m) = raw.get("mode").and_then(Value::as_str).filter(|m| ["off", "pv", "now"].contains(m)) {
        return json!(m);
    }
    let frc = num_of(raw.get("frc"));
    if frc == 1.0 {
        json!("off")
    } else if frc == 2.0 {
        json!("now")
    } else if frc == 0.0 {
        json!("pv")
    } else {
        Value::Null
    }
}

/// `snapToWholeAmps` der Brücke: knapp unter einer ganzen Zahl (< 0,1 A) zählt sie.
pub fn snap_to_whole_amps(a: f64) -> f64 {
    let up = a.ceil();
    if up - a < 0.1 { up } else { a }
}

/// `resolveEvccBridgeConfig(cfg).maxCurrentA` (Schnell-Laden einer direkten Box).
pub fn ev_max_current_a(cfg: &Value) -> f64 {
    let opt = cfg.get("optimizer").cloned().unwrap_or(Value::Null);
    let num = |k: &str, d: f64| {
        let x = num_of(opt.get(k));
        if x.is_finite() && x > 0.0 { x } else { d }
    };
    let phases = if num_of(opt.get("evPhases")) == 1.0 { 1.0 } else { 3.0 };
    let min_a = num("evMinCurrentA", 6.0);
    let one_max = js_min(20.0, num("evOnePhaseMaxCurrentA", 20.0));
    let max_w = if phases == 1.0 { js_min(num("evMaxChargeW", 5000.0), one_max * 230.0) } else { num("evMaxChargeW", 5000.0) };
    let amps = snap_to_whole_amps(max_w / (230.0 * phases));
    if phases == 1.0 { js_min(one_max, js_max(min_a, amps)) } else { js_max(min_a, amps) }
}

pub use dvhub_core::ports::{EvccBridgePort, EvccModeCommand};

/// Die EOS-evcc-Brücke, wie Hauptwallbox und `WallboxPort` sie je Aufruf lesen (Node `ctx.eosEvccBridge`): `None` =
/// keine Brücke (`available() == false`, Node-Verhalten ohne sie).
pub type BridgeGetter = Arc<dyn Fn() -> Option<Arc<dyn EvccBridgePort>> + Send + Sync>;

/// Brücke aus `ctx.ports.evcc_bridge` (`dvhub-ev` setzt ein) – bei jedem Aufruf neu gelesen.
pub fn bridge_from_ports(ports: &dvhub_core::ports::Ports) -> BridgeGetter {
    let slot = ports.evcc_bridge.clone();
    Arc::new(move || {
        let b = slot.get();
        b.available().then_some(b)
    })
}

pub struct MainWallboxDeps {
    pub cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    pub evcc: Option<Arc<dyn EvccApi>>,
    pub charger_status: Option<Arc<dyn ChargerStatusView>>,
    pub get_adapter: Arc<dyn Fn(&str) -> Option<ChargerRef> + Send + Sync>,
    pub get_bridge: BridgeGetter,
    /// Not-Halt-Sicht (Node `notHaltActive()`), über das Tor.
    pub io: Io,
    /// Nicht unterstützte Profile für [`victron_wallbox_blocked`] (`ctx.paths.profiles_dir`).
    pub unsupported_profiles: Arc<dyn Fn() -> Option<std::collections::BTreeSet<String>> + Send + Sync>,
}

pub struct MainWallbox {
    d: MainWallboxDeps,
}

fn fin(v: Option<&Value>) -> Option<f64> {
    let x = num_of(v);
    x.is_finite().then_some(x)
}

impl MainWallbox {
    pub fn new(d: MainWallboxDeps) -> Arc<Self> {
        Arc::new(Self { d })
    }
    pub fn kind(&self) -> String {
        wallbox_type(&(self.d.cfg)())
    }
    pub fn is_direct(&self) -> bool {
        self.kind() != "evcc"
    }
    pub fn label(&self) -> Value {
        label(&self.kind())
    }
    fn victron_blocked(&self) -> bool {
        victron_wallbox_blocked(&(self.d.cfg)(), (self.d.unsupported_profiles)().as_ref())
    }
    fn evcc_loadpoints(&self) -> Vec<Value> {
        self.d.evcc.as_ref().map(|e| e.loadpoints()).unwrap_or_default()
    }
    fn evcc_loadpoint(&self) -> Option<Value> {
        let cfg = (self.d.cfg)();
        let pick = |p: &str| {
            let x = num_of(cfg.pointer(p));
            (x.is_finite() && x != 0.0).then_some(x)
        };
        let id = pick("/optimizer/evEvccLoadpoint").or_else(|| pick("/evcc/dashboardLoadpoint"));
        let lps = self.evcc_loadpoints();
        id.and_then(|id| lps.iter().find(|l| num_of(l.get("id")) == id).cloned()).or_else(|| lps.first().cloned())
    }

    /// Einheitlicher Zustand aus den Caches (Node `state()`).
    pub fn state(&self) -> Value {
        let t = self.kind();
        let lbl = label(&t);
        if t != "evcc" {
            let d = self.d.charger_status.as_ref().and_then(|c| c.fresh());
            let last = self.d.charger_status.as_ref().map(|c| c.raw()).unwrap_or(Value::Null);
            let g = |k: &str| d.as_ref().and_then(|d| d.get(k)).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
            let error = if d.is_some() {
                Value::Null
            } else if t == "victron" && self.victron_blocked() {
                json!(VICTRON_WALLBOX_BLOCKED_TEXT)
            } else {
                last.get("error").filter(|e| e.as_str().is_some_and(|s| !s.is_empty())).cloned().unwrap_or(Value::Null)
            };
            let has = d.is_some();
            let b = |k: &str| if has { json!(g(k) == json!(true)) } else { Value::Null };
            return json!({
                "type": t, "label": lbl, "available": has, "title": lbl,
                "connected": b("connected"),
                "connectedKnown": if has { json!(g("connectedKnown") != json!(false)) } else { Value::Null },
                "sampleAt": g("at"),
                "charging": b("charging"),
                "carState": d.as_ref().and_then(|d| d.get("carState")).filter(|v| v.as_str().is_some_and(|s| !s.is_empty())).cloned().unwrap_or(Value::Null),
                "powerW": g("powerW"),
                "currentA": g("currentA"),
                "vehicleSocPct": g("vehicleSocPct"),
                "vehicleTitle": null,
                "rangeKm": null,
                "mode": d.as_ref().map_or(Value::Null, |d| direct_mode_from_raw(d.get("raw").unwrap_or(&Value::Null))),
                "modes": direct_modes(),
                "loadpointId": 1,
                "source": t,
                "error": error,
            });
        }
        let lp = self.evcc_loadpoint();
        let g = |k: &str| lp.as_ref().and_then(|l| l.get(k)).cloned();
        let truthy_str = |k: &str| g(k).filter(|v| v.as_str().is_some_and(|s| !s.is_empty())).unwrap_or(Value::Null);
        let connected = g("connected") == Some(json!(true));
        json!({
            "type": "evcc", "label": lbl, "available": lp.is_some(), "title": truthy_str("title"),
            "connected": lp.as_ref().map_or(Value::Null, |_| json!(connected)),
            "charging": lp.as_ref().map_or(Value::Null, |_| json!(g("charging") == Some(json!(true)))),
            "carState": null,
            "powerW": fin(g("chargePowerW").as_ref()).map_or(Value::Null, |x| json!(js_round(x))),
            "currentA": null,
            "vehicleSocPct": if connected { fin(g("vehicleSocPct").as_ref()).map_or(Value::Null, |x| json!(x)) } else { Value::Null },
            "vehicleTitle": truthy_str("vehicleTitle"),
            "rangeKm": fin(g("vehicleRangeKm").as_ref()).map_or(Value::Null, |x| json!(js_round(x))),
            "mode": truthy_str("mode"),
            "modes": evcc_modes(),
            "loadpointId": lp.as_ref().map_or(Value::Null, |l| json!(num_of(l.get("id")))),
            "source": "evcc",
            "error": null,
        })
    }

    /// Ladepunkte im Format der evcc-Integration; eine direkte Box ist genau ein Ladepunkt.
    pub fn loadpoints(&self) -> Vec<Value> {
        if !self.is_direct() {
            return self.evcc_loadpoints();
        }
        let s = self.state();
        if s["available"] != json!(true) {
            return Vec::new();
        }
        vec![json!({
            "id": 1, "title": s["label"], "connected": s["connected"], "charging": s["charging"],
            "chargePowerW": s["powerW"], "vehicleSocPct": s["vehicleSocPct"], "vehicleTitle": null, "mode": s["mode"],
        })]
    }

    async fn via_bridge(&self, mode: &str, loadpoint: Option<i64>, command: EvccModeCommand) -> Value {
        match (self.d.get_bridge)() {
            Some(b) => b.manual_mode(mode, loadpoint, command).await,
            None => command(StepOpts::default()).await,
        }
    }

    /// Lademodus setzen (Node `setMode`). evcc: Ladepunkt-Modus; direkte Box: Aus / Automatisch / Schnell.
    pub async fn set_mode(&self, mode: &str, loadpoint: Option<f64>) -> Value {
        if self.d.io.halted() {
            return json!({"ok": false, "error": "emergency_stop_active"});
        }
        let m = mode.trim().to_lowercase();
        if !self.is_direct() {
            let Some(evcc) = self.d.evcc.clone() else { return json!({"ok": false, "error": "evcc not available"}) };
            let lp = loadpoint
                .filter(|x| x.is_finite() && *x != 0.0)
                .or_else(|| self.state()["loadpointId"].as_f64().filter(|x| *x != 0.0))
                .unwrap_or(1.0) as i64;
            let m2 = m.clone();
            let command: EvccModeCommand = Box::new(move |_| Box::pin(async move { evcc.set_mode(lp, &m2).await }));
            return if EVCC_MODE_NAMES.contains(&m.as_str()) {
                self.via_bridge(&m, Some(lp), command).await
            } else {
                command(StepOpts::default()).await
            };
        }
        let t = self.kind();
        let adapter = (self.d.get_adapter)(&t).filter(|a| a.is_configured());
        let Some(adapter) = adapter else {
            let e = if t == "victron" && self.victron_blocked() { VICTRON_WALLBOX_BLOCKED_TEXT } else { "Wallbox nicht eingerichtet" };
            return json!({"ok": false, "error": e});
        };
        let command: EvccModeCommand = match m.as_str() {
            "off" => Box::new(move |_| Box::pin(async move { adapter.stop(&StepOpts::default()).await })),
            "pv" | "minpv" => Box::new(move |_| Box::pin(async move { adapter.release().await })),
            "now" => {
                let a = ev_max_current_a(&(self.d.cfg)());
                Box::new(move |o| Box::pin(async move { adapter.charge(a, &o).await }))
            }
            _ => return json!({"ok": false, "error": "mode must be one of off|pv|now"}),
        };
        self.via_bridge(&m, None, command).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn modus_und_strom_wie_node() {
        assert_eq!(direct_mode_from_raw(&json!({"frc": 1})), json!("off"));
        assert_eq!(direct_mode_from_raw(&json!({"frc": "2"})), json!("now"));
        assert_eq!(direct_mode_from_raw(&json!({"frc": 0, "mode": "now"})), json!("now"));
        assert_eq!(direct_mode_from_raw(&json!({"frc": null})), json!("pv"), "Number(null) = 0");
        assert_eq!(direct_mode_from_raw(&json!({})), Value::Null);
        assert_eq!(wallbox_type(&json!({"wallbox": {"type": "keba"}})), "keba");
        assert_eq!(wallbox_type(&json!({"wallbox": {"type": "x"}})), "evcc");
        // 5000 W / (230 V · 3) = 7,246 A → bleibt; Mindeststrom 6 A
        assert!((ev_max_current_a(&json!({})) - 5000.0 / 690.0).abs() < 1e-9);
        assert_eq!(ev_max_current_a(&json!({"optimizer": {"evMaxChargeW": 11000}})), 16.0, "15,94 A rastet ein");
        assert_eq!(ev_max_current_a(&json!({"optimizer": {"evMaxChargeW": 10000}})), 10000.0 / 690.0);
        assert_eq!(ev_max_current_a(&json!({"optimizer": {"evMaxChargeW": 11040}})), 16.0);
        assert_eq!(ev_max_current_a(&json!({"optimizer": {"evPhases": 1, "evMaxChargeW": 7400}})), 20.0);
        assert_eq!(ev_max_current_a(&json!({"optimizer": {"evMaxChargeW": 1000}})), 6.0);
    }
}

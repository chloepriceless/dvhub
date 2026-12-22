//! Wallbox-Treiber für die EOS-evcc-Brücke (09.12.2026): Node die Objekte aus
//! `services/wallbox/adapters.js`, wie `services/optimizer/eos-evcc-bridge.js` sie benutzt
//! (`directWallboxAdapter(bc.charger) || createEvccAdapter(…)`).
//!
//! Die Brücke liegt bei `dvhub-ev`, die Treiber bei `dvhub-devices`; Fach-Crates hängen nicht aneinander
//! (CI-Regel), deshalb liegen die Traits hier: `dvhub-devices` setzt [`ChargerAdapters`] in `ctx.ports.charger_adapters` ein, `dvhub-ev`
//! holt je Ziel einen [`ChargerAdapter`]. Traits 1:1 aus `dvhub-ev/src/eos_evcc_bridge/adapter.rs` (`dvhub-ev`).
//!
//! Ausnahmen der Node-Adapter (`throw`) sind `Err(Text)`; Antworten bleiben JSON in Node-Form (`{ok, error, …}`).
//! Methoden, die ein Adapter nicht hat (`typeof c.x !== 'function'`), meldet [`AdapterCaps`]; ihr Aufruf liefert
//! `Err("<x> is not a function")` wie der Node-`TypeError`.

use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;

/// Rückfrage „darf der nächste Schritt noch?“ (Node `opts.proceed`, `mayProceed`).
pub type Proceed = Arc<dyn Fn() -> bool + Send + Sync>;
/// Haken unmittelbar vor dem echten Moduswechsel (Node `adapter.beforeSetMode(mode)`).
pub type ModeHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Optionen von `charge(amps, {limited, resend, proceed})`.
#[derive(Clone, Default)]
pub struct ChargeOpts {
    pub limited: bool,
    pub resend: bool,
    pub proceed: Option<Proceed>,
}

/// Optionen von `stop({limited, resend})`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StopOpts {
    pub limited: bool,
    pub resend: bool,
}

/// Optionen von `limit(amps, {resume, stepwise, proceed})` – nur direkte Boxen; evcc bekommt `limit(amps)` ohne.
#[derive(Clone, Default)]
pub struct LimitOpts {
    pub resume: bool,
    pub stepwise: bool,
    pub proceed: Option<Proceed>,
}

/// Welche Methoden der Adapter hat (Node `typeof c.x === 'function'`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdapterCaps {
    pub charge: bool,
    pub stop: bool,
    pub release: bool,
    pub status: bool,
    pub limit: bool,
    pub unlimit: bool,
    pub limit_state: bool,
    pub dvhub_state: bool,
    /// nimmt im Not-Halt selbst alles zurück, was DVhub an der Box hinterlassen hat ([`ChargerAdapter::halt_release`])
    pub halt_release: bool,
    pub set_phases: bool,
    pub restore_current: bool,
    /// eigene `identity()` (sonst gilt [`super::wallbox_identity`])
    pub identity: bool,
}

impl AdapterCaps {
    /// Grundausstattung jeder Box: `charge`, `stop`, `release`, `status`.
    pub const BASIC: Self = Self {
        charge: true,
        stop: true,
        release: true,
        status: true,
        limit: false,
        unlimit: false,
        limit_state: false,
        dvhub_state: false,
        halt_release: false,
        set_phases: false,
        restore_current: false,
        identity: false,
    };
}

fn missing(name: &str) -> Result<Value, String> {
    Err(format!("charger.{name} is not a function"))
}

/// Ein Wallbox-Ziel, wie die Brücke es anspricht (evcc-Ladepunkt oder direkte Box).
#[async_trait]
pub trait ChargerAdapter: Send + Sync {
    /// `c.type` (`evcc`, `goe`, `keba`, …).
    fn kind(&self) -> String;
    fn caps(&self) -> AdapterCaps;
    /// `c.isConfigured()`.
    fn is_configured(&self) -> bool;
    /// `c.identity()` (nur wenn `caps().identity`); `Err` = Ausnahme.
    fn identity(&self) -> Result<String, String> {
        Err("charger.identity is not a function".into())
    }
    /// `c.modeHook === true`: der Adapter ruft [`ChargerAdapter::set_before_set_mode`]-Haken selbst.
    fn mode_hook(&self) -> bool {
        false
    }
    /// `c.beforeSetMode = hook`.
    fn set_before_set_mode(&self, _hook: Option<ModeHook>) {}
    /// `c.status()` bzw. `c.status({fresh: true})`.
    async fn status(&self, _fresh: bool) -> Result<Value, String> {
        missing("status")
    }
    async fn charge(&self, _amps: f64, _opts: ChargeOpts) -> Result<Value, String> {
        missing("charge")
    }
    async fn stop(&self, _opts: StopOpts) -> Result<Value, String> {
        missing("stop")
    }
    async fn release(&self) -> Result<Value, String> {
        missing("release")
    }
    /// `c.limit(amps)` (evcc, `opts = None`) bzw. `c.limit(amps, {resume, stepwise: true, proceed})`.
    async fn limit(&self, _amps: f64, _opts: Option<LimitOpts>) -> Result<Value, String> {
        missing("limit")
    }
    /// `c.unlimit({origCurrentA})`.
    async fn unlimit(&self, _orig_current_a: Option<f64>) -> Result<Value, String> {
        missing("unlimit")
    }
    /// `c.limitState({limitA})` → `{known, active}`.
    async fn limit_state(&self, _limit_a: f64) -> Result<Value, String> {
        missing("limitState")
    }
    /// `c.dvhubState(refState)` → `{known, active}`.
    async fn dvhub_state(&self, _ref_state: &Value) -> Result<Value, String> {
        missing("dvhubState")
    }
    /// Not-Halt: die Box so hinterlassen, wie sie ohne DVhub wäre – eigene Ladung beenden, eigene Vorgabe löschen, fremde Ladung
    /// weiterlaufen lassen. `{ok:true, action:"stopped"|"released"}` oder `{ok:false, error, retry?}`; im Zweifel nichts senden.
    async fn halt_release(&self) -> Result<Value, String> {
        missing("haltRelease")
    }
    async fn set_phases(&self, _phases: f64) -> Result<Value, String> {
        missing("setPhases")
    }
    async fn restore_current(&self, _amps: f64) -> Result<Value, String> {
        missing("restoreCurrent")
    }
}

/// Treiber-Fabrik der Brücke (Node `getCharger(cfg, bc)`: `directWallboxAdapter(bc.charger) || createEvccAdapter(…)`).
/// `bridge_config` ist die Brücken-Einstellung in Node-Form (`resolveEvccBridgeConfig` → `bc`: `charger`, `loadpoint`,
/// `stopMode`, …). `None` = kein Treiber (dann sendet die Brücke nichts).
pub trait ChargerAdapters: Send + Sync {
    fn get(&self, cfg: &Value, bridge_config: &Value) -> Option<Arc<dyn ChargerAdapter>>;
}

/// Leer: keine Treiber (`dvhub-devices` noch nicht verdrahtet).
pub struct NoChargerAdapters;

impl ChargerAdapters for NoChargerAdapters {
    fn get(&self, _cfg: &Value, _bridge_config: &Value) -> Option<Arc<dyn ChargerAdapter>> {
        None
    }
}

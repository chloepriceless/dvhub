//! Fassaden für Fach-Crates, die fremde Dienste brauchen, aber nach der CI-Regel nicht an andere Fach-Crates hängen
//! dürfen (BAUPLAN §3.1). Nur `serve` (`dvhub`) kennt alle Crates und setzt hier die Umsetzungen ein.
//!
//! * [`AppFassade`] → `dvhub_mobile::app_services`: Familie, MQTT-Ausgabe und MQTT-Befehle (`dvhub-mobile`).
//!   **Schreiben geht nie an der Fassade vorbei am Tor:** Sollwerte und Not-Halt laufen als Befehl über den Bus an
//!   den Regeltakt (`dvhub-kern`, `dvhub_kern`), der jeden Write durch `ctx.gate` gibt – genau wie die HTTP-Routen
//!   `/api/control/write` und `/api/control/emergency-stop`. E-Auto-Stopp/-Konfig gehen an die Brücke bzw.
//!   `apply_ev_config_patch` von `dvhub-ev` (dort Not-Halt-Ablehnung und Tor).
//! * [`DienstHaken`] → `dvhub_api::hooks`: HA-Discovery-Aktionen der Integrationsseite (`dvhub-api`) an `dvhub-mobile`.
//! * Datenspende-Quellen → `dvhub_ops::datenspende::set_source_hooks`: Kacheln aus `dvhub-mobile`.
//!
//! Stand 13.12. (s13/app): Geräte, Hauptwallbox, Moduswechsel, Optimierer-Status, Historie, planbare Geräte und die
//! Abholsenke sind verdrahtet (`docs/abweichungen/S13-app-verdrahtung.md`); `None` bleibt nur, wo der Dienst wirklich
//! nicht läuft (Node ohne den Dienst).

use async_trait::async_trait;
use dvhub_core::Ctx;
use dvhub_core::bus::{Command, CommandError, CommandOrigin};
use dvhub_core::state::Slice;
use dvhub_read::system_discovery::{MdnsBrowser, UdpMdns};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Frist für Befehle an den Regeltakt (wie die Kern-Routen).
const SCHEDULER_TIMEOUT: Duration = Duration::from_secs(30);
/// Frist für einen Lademodus-Wechsel (Brücke und evcc dürfen länger brauchen als ein Regeltakt-Befehl).
const WALLBOX_MODE_TIMEOUT: Duration = Duration::from_secs(180);

/// Prozessweite Fassaden einsetzen (einmal je Prozess, `dvhub serve`; Tests rufen es selbst).
pub fn wire_globals(ctx: &Ctx) {
    dvhub_mobile::app_services::set_app_services(Some(Arc::new(AppFassade(ctx.clone()))));
    dvhub_api::hooks::set_service_hooks(Arc::new(DienstHaken(ctx.clone())));
    // Quellen der Datenspende. Kacheln wie Node `ctx.familyMqttTiles.getTiles()` (`dvhub-mobile`, immer
    // angelegt, `server.js:1928`). Geräte (`deviceService.getDevices()`) und Hauptwallbox aus der Sicht von `dvhub-devices`
    // (`dvhub_devices::devices_hub::current_support_view`, ohne gestarteten Geräte-Dienst leer bzw. `None`).
    let tc = ctx.clone();
    dvhub_ops::datenspende::set_source_hooks(dvhub_ops::datenspende::SourceHooks {
        devices: Some(Arc::new(|| {
            dvhub_devices::devices_hub::current_support_view()
                .and_then(|v| v.get("devices").and_then(Value::as_array).cloned())
                .unwrap_or_default()
        })),
        tiles: Some(Arc::new(move || dvhub_mobile::family_routes::current_tiles(&tc, &dvhub_mobile::family_routes::shared(&tc)))),
        wallbox: Some(Arc::new(|| {
            let v = dvhub_devices::devices_hub::current_support_view()?;
            let w = v.get("wallbox").filter(|w| w.is_object())?;
            let s = |k: &str| w.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            Some(dvhub_ops::datenspende::WallboxView {
                direct: w.get("direct").and_then(Value::as_bool).unwrap_or(false),
                kind: s("kind"),
                label: s("label"),
                loadpoints: w.get("loadpoints").and_then(Value::as_array).cloned().unwrap_or_default(),
            })
        })),
    });
}

/// Grund „keine Vorgabe“ aus dem Urteil des Tors (Node `suspensionOf`, `services/gate/pickup.js`): Not-Halt →
/// `not_halt`, Lese-Modus → `read_only`, Freigabe zu → `config_unsafe` (Herstellerprofil) bzw. `not_released`.
fn suspension_of(v: dvhub_gate::PickupVerdict) -> Option<&'static str> {
    match v {
        dvhub_gate::PickupVerdict::Open => None,
        dvhub_gate::PickupVerdict::Closed { blocked_by: "halt", .. } => Some("not_halt"),
        dvhub_gate::PickupVerdict::Closed { blocked_by: "readOnly", .. } => Some("read_only"),
        dvhub_gate::PickupVerdict::Closed { blocked_by: "release", detail, .. } => {
            Some(if detail == "profile_invalid" { "config_unsafe" } else { "not_released" })
        }
        dvhub_gate::PickupVerdict::Closed { .. } => Some("gate_error"),
    }
}

/// Node `pickup.handOut(now)` + `dvSignal` + `scheduleActive` + `flat` (`services/gate/pickup.js`): ein Urteil des
/// Tors je Gerät für eine Herausgabe. Gefragt wird das Tor, ohne seinen Zustand zu ändern ([`dvhub_gate::pickup_verdict`]
/// aus Not-Halt, Lese-Modus und Freigabe): Wechselrichter-Sollwerte nach `inverter_release_state(cfg)`, Netzgrenzen
/// und DV-Signal immer mit offener Freigabe (wie Node). Ungültige Konfiguration heißt nach außen immer
/// `config_unsafe`. Steuerwerte und Grenzen kommen aus der Laufzeit-Sicht (`node_state`), das DV-Signal aus dem Kern.
fn pickup_hand_out(ctx: &Ctx, now_ms: i64) -> Value {
    use dvhub_core::control_snapshot::{control_snapshot_flat, grid_limit_snapshot_flat};
    let cfg = ctx.config.effective();
    let (halted, read_only) = (ctx.gate.is_halted(), ctx.gate.is_read_only());
    let verdict = |rel| dvhub_gate::pickup_verdict(Some(halted), Some(read_only), rel);
    let control_verdict = verdict(dvhub_kern::dv_flag::inverter_release_state(&cfg));
    let control = if matches!(control_verdict, dvhub_gate::PickupVerdict::Closed { blocked_by: "release", .. })
        && cfg.get("writeSafety").and_then(|w| w.get("ok")) == Some(&Value::Bool(false))
    {
        Some("config_unsafe")
    } else {
        suspension_of(control_verdict)
    };
    let grid = suspension_of(verdict(dvhub_gate::ReleaseState::Open));
    let state = dvhub_mobile::mqtt_publisher::node_state(ctx);
    let mut h = dvhub_mobile::pickup_mirror::hand_out(&state, control, grid, now_ms as f64);
    // DV-Signal (Node `dvSignal(h, controlValue)`): eine abgelaufene Lease verfällt nebenbei (Kern, wie
    // `ctx.expireLeaseIfNeeded()`); zu = „kein Signal“ samt Grund.
    let ctrl = ctx.ports.ctrl_view.get();
    let expired = ctrl.dv_lease_expired();
    if expired {
        expire_lease(ctx);
    }
    let forced_off = if expired { Some(Value::Bool(false)) } else { ctrl.get("forcedOff") };
    let dv = match grid {
        Some(s) => json!({ "dvControlValue": null, "forcedOff": null, "suspended": s }),
        None => {
            let mut d = serde_json::Map::new();
            d.insert("dvControlValue".into(), json!(u8::from(!dvhub_config::js::truthy(forced_off.as_ref()))));
            if let Some(f) = forced_off {
                d.insert("forcedOff".into(), f);
            }
            Value::Object(d)
        }
    };
    // scheduleActive: bei geschlossenem Tor jedes Ziel `null`.
    let active = state.get("schedule").and_then(|s| s.get("active")).cloned();
    let schedule_active = match (control, active) {
        (Some(_), Some(Value::Object(m))) => Some(Value::Object(m.into_iter().map(|(k, _)| (k, Value::Null)).collect())),
        (_, a) => a,
    };
    let mut flat = control_snapshot_flat(&h["control"]).as_object().cloned().unwrap_or_default();
    if let Some(s) = control {
        flat.insert("dvhub_control_suspended".into(), json!(s));
    }
    if let Value::Object(g) = grid_limit_snapshot_flat(&h["gridLimit"]) {
        flat.extend(g);
    }
    if let Some(m) = h.as_object_mut() {
        m.insert("dv".into(), dv);
        if let Some(a) = schedule_active {
            m.insert("scheduleActive".into(), a);
        }
        m.insert("flat".into(), Value::Object(flat));
    }
    h
}

/// Node `ctx.expireLeaseIfNeeded()`: das abgelaufene Lease nimmt der Regeltakt zurück (Befehl `dv_expire_lease`,
/// ohne Warten – wie der Modbus-Server des DV, `dv_dienst.rs`).
fn expire_lease(ctx: &Ctx) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
    let ctx = ctx.clone();
    rt.spawn(async move {
        let cmd = Command::new("dv_expire_lease", json!({}), CommandOrigin::Internal("integration"));
        let _ = ctx.bus.call(dvhub_kern::routes::BUS_TARGET, cmd, SCHEDULER_TIMEOUT).await;
    });
}

/// Node `{ ...result, status }`: der HTTP-Status gehört bei `applyManualControlWrite`/`setEmergencyStop`/
/// `applyEvConfigPatch` zum Ergebnis.
fn with_status(mut body: Value, status: u16) -> Value {
    if let Some(m) = body.as_object_mut() {
        m.insert("status".into(), json!(status));
        body
    } else {
        json!({ "ok": false, "status": status, "error": "invalid_result" })
    }
}

/// MQTT-/App-Akteur (`{actor_ip, actor_ua, actor_session}`) → `dvhub_core::Actor`.
fn actor_of(v: &Value) -> dvhub_core::Actor {
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    dvhub_core::Actor { ip: s("actor_ip"), ua: s("actor_ua"), session: s("actor_session") }
}

/// Befehl an den Regeltakt (`dvhub-kern`) wie die Kern-Routen: Antwort `{status, body}` → Node-Ergebnis mit `status`.
async fn scheduler(ctx: &Ctx, name: &str, payload: Value) -> Value {
    let cmd = Command::new(name, payload, CommandOrigin::Mqtt);
    match ctx.bus.call(dvhub_kern::routes::BUS_TARGET, cmd, SCHEDULER_TIMEOUT).await {
        Ok(v) => {
            let code = v.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
            with_status(v.get("body").cloned().unwrap_or(Value::Null), code)
        }
        Err(CommandError::Rejected { status, error, .. }) => json!({ "ok": false, "status": status, "error": error }),
        Err(e) => json!({ "ok": false, "status": 503, "error": format!("scheduler not available: {e}") }),
    }
}

/// Umsetzung von `dvhub_mobile::app_services::AppServices` über Kern-Ports, Bus und die Fach-Crates.
pub struct AppFassade(pub Ctx);

impl AppFassade {
    fn bridge(&self) -> Option<Arc<dyn dvhub_ev::service::BridgeView>> {
        dvhub_ev::service::lookup(&self.0).and_then(|rt| rt.bridge())
    }
}

#[async_trait]
impl dvhub_mobile::app_services::AppServices for AppFassade {
    /// `deviceService.getDevices()` (`dvhub-devices` über den Port `device_service`); ohne laufenden Geräte-Dienst `None`
    /// (Node-Routen: 503 `device_service_unavailable`).
    fn devices(&self) -> Option<Vec<Value>> {
        self.0.ports.device_service.get().devices()
    }
    /// `deviceService.setDeviceOutput(id, on)` – der Dienst schaltet nur über das Tor (`dvhub-devices`).
    async fn device_output(&self, id: &str, on: bool) -> Option<Value> {
        self.0.ports.device_service.get().set_device_output(id, on).await
    }
    /// `ctx.mainWallbox` (`dvhub-devices` über `VehicleView`): `type()`, `isDirect()`, `state().modes/mode`, `loadpoints()`.
    fn main_wallbox(&self) -> Option<dvhub_mobile::app_services::MainWallbox> {
        let v = self.0.ports.vehicle_view.get();
        let st = v.main_wallbox_state()?;
        let get = |k: &str| st.get(k).cloned().unwrap_or(Value::Null);
        Some(dvhub_mobile::app_services::MainWallbox {
            direct: v.main_wallbox_is_direct(),
            kind: get("type"),
            modes: get("modes"),
            mode: get("mode"),
            loadpoints: v.main_wallbox_loadpoints().unwrap_or_default(),
        })
    }
    /// `mainWallbox.setMode(mode, loadpoint)`: Befehl `set_mode` an den Wallbox-Dienst (`dvhub-devices`); der schreibt über die
    /// Brücke und das Tor (Not-Halt: `emergency_stop_active`). Ohne Wallbox-Dienst `None` (`wallbox not available`).
    async fn wallbox_set_mode(&self, mode: &str, loadpoint: Value) -> Option<Value> {
        if !self.0.bus.targets().iter().any(|t| t == dvhub_devices::wallbox_hub::BUS_TARGET) {
            return None;
        }
        let lp = dvhub_config::js::to_number(Some(&loadpoint));
        let payload = json!({ "mode": mode, "loadpoint": if lp.is_finite() { dvhub_config::js::num(lp) } else { Value::Null } });
        let cmd = Command::new("set_mode", payload, CommandOrigin::Internal("app"));
        Some(match self.0.bus.call(dvhub_devices::wallbox_hub::BUS_TARGET, cmd, WALLBOX_MODE_TIMEOUT).await {
            Ok(v) => v,
            Err(e) => json!({ "ok": false, "error": e.to_string() }),
        })
    }
    /// `optimizerService.getStatus()` = `{...state.optimizer}` (`dvhub-optimizer`, Scheibe `optimizer`); `null` = Dienst läuft nicht.
    fn optimizer_status(&self) -> dvhub_mobile::app_services::Call<Value> {
        let v = self.0.state.get(Slice::Optimizer);
        if v.is_null() { None } else { Some(Ok((*v).clone())) }
    }
    /// `historyApi.getSummary({view, date})` → `{status, body}` (`dvhub-history`; Node legt `historyApi` immer an, ohne
    /// Telemetrie-Speicher antwortet es 503 ohne `kpis`).
    async fn history_summary(&self, view: &str, date: &str) -> dvhub_mobile::app_services::Call<Value> {
        let mut q = serde_json::Map::new();
        q.insert("view".into(), json!(view));
        q.insert("date".into(), json!(date));
        let r = dvhub_history::shared(&self.0).api.get_summary(&q).await;
        Some(Ok(json!({ "status": r.status, "body": r.body })))
    }
    /// `loadSchedulableDevices(cfg).devices` (`dvhub-devices`).
    fn scheduled_devices(&self) -> Vec<Value> {
        dvhub_devices::device_schedulable::load_schedulable_devices(&self.0.config.effective()).0
    }
    /// Abholsenke `pickup.handOut(now)` samt DV-Signal, `scheduleActive` und flachen Feldern.
    fn pickup(&self, now_ms: i64) -> Option<Value> {
        Some(pickup_hand_out(&self.0, now_ms))
    }
    /// `ctx.evccIntegration.getLoadpoints()` (`dvhub-devices` über `VehicleView`).
    fn evcc_loadpoints(&self) -> dvhub_mobile::app_services::Call<Vec<Value>> {
        match self.0.ports.vehicle_view.get().evcc_loadpoints()? {
            Value::Array(a) => Some(Ok(a)),
            _ => Some(Ok(Vec::new())),
        }
    }
    fn evcc_status(&self) -> Option<Value> {
        self.0.ports.vehicle_view.get().evcc_status()
    }
    fn ev_override(&self) -> Option<Value> {
        let b = self.bridge()?;
        Some(b.status().get("override").cloned().unwrap_or(Value::Null))
    }
    fn ev_bridge(&self) -> bool {
        self.bridge().is_some()
    }
    async fn ev_set_stop(&self) -> Value {
        match self.bridge() {
            Some(b) => b.set_override("stop", &Value::Null, None).await,
            None => json!({ "ok": false, "error": "wallbox bridge not available" }),
        }
    }
    async fn ev_clear_override(&self) -> Value {
        match self.bridge() {
            Some(b) => b.clear_override().await,
            None => json!({ "ok": false, "error": "wallbox bridge not available" }),
        }
    }
    /// `teslamateService.getState()` + `lastUpdateAt` (`dvhub-devices` über `VehicleView`).
    fn tesla(&self) -> dvhub_mobile::app_services::Call<(Value, Value)> {
        let v = self.0.ports.vehicle_view.get();
        let state = v.teslamate_state()?;
        Some(Ok((state, v.teslamate_last_update_at())))
    }
    /// `epexNowNext(state.epex, now)` (`dvhub-prices`, Scheibe `epex`).
    fn epex_now_next(&self, now_ms: i64) -> Option<Value> {
        use dvhub_prices::epex_fetch::{epex_now_next, tz_of};
        Some(epex_now_next(&self.0.state.get(Slice::Epex), now_ms, &tz_of(&self.0.config.effective())))
    }
    /// `applyManualControlWrite({target, value, actor, reason})` – über den Regeltakt und damit durchs Tor.
    async fn manual_control_write(&self, target: &str, value: f64, actor: &Value, reason: &str) -> Option<Value> {
        let body = json!({ "target": target, "value": dvhub_config::js::num(value), "reason": reason });
        Some(scheduler(&self.0, "control_write", json!({ "body": body, "actor": actor, "reason": reason })).await)
    }
    /// `setEmergencyStop({on, actor})` – Regeltakt (`dvhub-kern`), Not-Halt-Weg wie `/api/control/emergency-stop`.
    async fn set_emergency_stop(&self, on: bool, actor: &Value) -> Option<Value> {
        let payload = json!({ "body": {}, "actor": actor });
        if on {
            let (code, body) = dvhub_kern::routes::emergency_stop(&self.0, payload, CommandOrigin::Mqtt).await;
            return Some(with_status(body, code));
        }
        Some(scheduler(&self.0, "emergency_resume", payload).await)
    }
    /// `applyEvConfigPatch({body, actor})` (`dvhub-ev`).
    async fn ev_config_patch(&self, body: Value, actor: &Value) -> Option<Value> {
        let (status, out) = dvhub_ev::routes::apply_ev_config_patch(&self.0, &body, Some(actor_of(actor))).await;
        Some(with_status(out, status.as_u16()))
    }
    /// Offener Support-Tunnel für Handy-App und Installateur-Portal (derselbe Stand wie in `/api/status`).
    fn support_tunnel_open(&self) -> bool {
        dvhub_ops::support_tunnel::global().is_some_and(|t| t.lite_status().get("open") == Some(&Value::Bool(true)))
    }
    fn app_version(&self) -> Option<String> {
        dvhub_core::app_version::app_version(&self.0.paths.public_dir).get("versionLabel").and_then(Value::as_str).map(str::to_owned)
    }
    fn pro_active(&self) -> Option<bool> {
        Some(self.0.license.status().pro)
    }
}

/// Umsetzung von `dvhub_api::hooks::ServiceHooks`: HA-Discovery an `dvhub-mobile`, Prognose an `dvhub-forecast`.
/// Port `PvnodeBackfillPort` (Entscheidung Koordinator: Port, Verdrahtung in serve). Wie Node
/// `server.js:1895` `createPvnodeBackfill(ctx, {pvnodeClient, quota, store, forecastService})` über die Prognose-
/// Laufzeit; ein Dienst je Prozess (Status bleibt), erst beim ersten Zugriff angelegt. `setNowcastSuspended` hat der
/// Node-Prognosedienst nicht – daher `None`.
pub struct PvnodeNachimport {
    ctx: Ctx,
    dienst: std::sync::OnceLock<Arc<dvhub_forecast::pvnode_backfill::PvnodeBackfill>>,
}

impl PvnodeNachimport {
    pub fn new(ctx: Ctx) -> Self {
        Self { ctx, dienst: std::sync::OnceLock::new() }
    }
    fn dienst(&self) -> &Arc<dvhub_forecast::pvnode_backfill::PvnodeBackfill> {
        self.dienst.get_or_init(|| {
            let rt = dvhub_forecast::forecast::runtime(&self.ctx);
            Arc::new(dvhub_forecast::pvnode_backfill::PvnodeBackfill::new(
                rt.env.clone(),
                rt.pvnode.clone(),
                Some(rt.quota.clone()),
                rt.store.clone(),
                None,
            ))
        })
    }
}

#[async_trait]
impl dvhub_core::ports::PvnodeBackfillPort for PvnodeNachimport {
    fn available(&self) -> bool {
        true
    }
    async fn run(&self, from: &Value, to: &Value) -> Value {
        self.dienst().run(from, to, None).await
    }
    fn get_status(&self) -> Value {
        self.dienst().get_status()
    }
}

/// mDNS-Browser der Anlagen-Suche (`GET /api/discovery/systems`, Haken `system_discovery`):
/// im Betrieb [`UdpMdns`] (`dvhub-read`, `crates/dvhub-read/src/system_discovery.rs` – Kopfzeile :1–:6: die Route
/// `/api/discovery/systems` ruft `discover_systems`); Tests setzen ihn über [`set_test_mdns_browser`] aus, damit
/// der Belegtest nicht real per UDP-Multicast ins LAN senden muss.
static MDNS_BROWSER: std::sync::OnceLock<Arc<std::sync::RwLock<Arc<dyn MdnsBrowser>>>> = std::sync::OnceLock::new();

fn mdns_slot() -> &'static Arc<std::sync::RwLock<Arc<dyn MdnsBrowser>>> {
    MDNS_BROWSER.get_or_init(|| Arc::new(std::sync::RwLock::new(Arc::new(UdpMdns))))
}

fn mdns_browser() -> Arc<dyn MdnsBrowser> {
    mdns_slot().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Nur Test: den mDNS-Browser ersetzen (sonst echtes UDP-Multicast, [`UdpMdns`]).
#[cfg(test)]
fn set_test_mdns_browser(b: Arc<dyn MdnsBrowser>) {
    *mdns_slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = b;
}

pub struct DienstHaken(pub Ctx);

impl DienstHaken {
    /// Befehl an den Wallbox-Dienst (`dvhub-devices`) über den Bus; ohne Dienst oder bei Fehler `None`.
    async fn wallbox_call(&self, name: &str, payload: Value) -> Option<Value> {
        let t = dvhub_devices::wallbox_hub::BUS_TARGET;
        if !self.0.bus.targets().iter().any(|x| x == t) {
            return None;
        }
        let cmd = Command::new(name, payload, CommandOrigin::Internal("integrations"));
        self.0.bus.call(t, cmd, Duration::from_secs(8)).await.ok()
    }

    /// Node `GET /api/integrations/evcc` (`routes-api.js:6540`): die Felder, die nicht aus der Konfig kommen –
    /// Abfahrtsplan und Ladestand (`dvhub-ev`), Brücke (`dvhub-ev`), Fahrzeugquellen und Wallbox-Livezustand (`dvhub-devices`), OCPP.
    async fn evcc_extras(&self, raw: &Value) -> Value {
        use dvhub_ev::ev_departure::{effective_legacy_weekly_plan, effective_weekly_plan, resolve_ev_departure, weekly_migration_notice};
        let ctx = &self.0;
        let empty = json!({});
        let opt = raw.get("optimizer").filter(|o| dvhub_config::js::truthy(Some(o))).unwrap_or(&empty);
        let cfg = ctx.config.effective();
        let now = ctx.clock.now_ms() as f64;
        let st = (*ctx.state.get(Slice::Optimizer)).clone();
        let rt = dvhub_ev::service::runtime_for(ctx);
        let bridge = rt.bridge().map(|b| b.status()).filter(|b| dvhub_config::js::truthy(Some(b)));
        let src = dvhub_ev::service::CtxSources { ctx: ctx.clone(), rt };
        let resolved = resolve_ev_departure(&cfg, now);
        let plugged = dvhub_ev::ev_soc::resolve_ev_plugged(&src).map_or(Value::Null, Value::Bool);
        let a = dvhub_ev::ev_arrival::resolve_ev_arrival(&src, &cfg, &plugged, now, Some(&resolved));
        let ag = |k: &str| a.get(k).cloned().unwrap_or(Value::Null);
        let arrival = json!({ "at": ag("arrivalAt"), "expectedSocPct": ag("pct"), "source": ag("source"), "basePct": ag("basePct"),
            "baseSource": ag("baseSource"), "baseAt": ag("baseAt"), "legs": ag("legs"), "deductPct": ag("deductPct") });
        let view = ctx.ports.vehicle_view.get();
        let mut sources = serde_json::Map::new();
        for k in ["http", "homeassistant"] {
            let s =
                view.vehicle_pull_state(k).filter(|v| dvhub_config::js::truthy(Some(v))).unwrap_or_else(|| json!({ "configured": false }));
            let pick = |f: &str| s.get(f).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
            let text = |f: &str| s.get(f).filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null);
            sources.insert(
                k.into(),
                json!({ "configured": s.get("configured") == Some(&Value::Bool(true)), "socPct": pick("socPct"), "socAt": pick("socAt"),
                    "socStale": s.get("socStale") == Some(&Value::Bool(true)), "plugged": pick("plugged"),
                    "error": text("error"), "warning": text("warning") }),
            );
        }
        let eos = st.get("eos").cloned().unwrap_or(Value::Null);
        // Wallbox-Livezustand: Node fragt nur die eingerichtete Box (URL/Host/Zugang gesetzt, evcc nie).
        let w = raw.get("wallbox").cloned().unwrap_or(Value::Null);
        let wtype = w.get("type").and_then(Value::as_str).unwrap_or("evcc");
        let has = |t: &str, k: &str| dvhub_config::js::truthy(w.get(t).and_then(|x| x.get(k)));
        let wants_live = match wtype {
            "openevse" => has("openevse", "url"),
            "goe" => has("goe", "url"),
            "wattpilot" => has("wattpilot", "host") && has("wattpilot", "password"),
            "victron" | "eebus" | "ocpp" => true,
            "openwb" | "charx" | "warp" | "keba" | "heidelberg" | "bender" | "salia" | "peblar" | "nrgkick" | "abl" | "smartwb"
            | "nexblue" | "smartevse" | "em2go" | "daheimladen" | "schneider" | "phoenix" => has(wtype, "host"),
            _ => false,
        };
        let live = if wants_live { self.wallbox_call("live_status", json!({ "type": wtype })).await } else { None };
        let ocpp_error = self.wallbox_call("ocpp_status", Value::Null).await.and_then(|s| s.get("error").cloned()).unwrap_or(Value::Null);
        let ocpp_list = self.wallbox_call("ocpp_list", Value::Null).await.unwrap_or_else(|| json!([]));
        let found = ctx.ports.victron_gx.get().find_unit("evcharger");
        json!({
            "weeklyDepartures": effective_weekly_plan(opt),
            "weeklyPlan": effective_legacy_weekly_plan(opt),
            "weeklyMigration": weekly_migration_notice(opt),
            "planStatus": Value::Object(dvhub_ev::routes::ev_plan_status_fields(opt, &st).into_iter().map(|(k, v)| (k.to_string(), v)).collect()),
            "resolved": resolved,
            "arrival": arrival,
            "vehicleSources": Value::Object(sources),
            "deadlineSupported": eos.get("supported") == Some(&Value::Bool(true)),
            "chargeStartSupported": eos.get("evChargeStart") == Some(&Value::Bool(true)),
            "eosFlavor": eos.get("flavor").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null),
            "victronFoundUnitId": found.map_or(Value::Null, |u| json!(u)),
            "ocppError": ocpp_error,
            "ocppChargePoints": ocpp_list,
            "wallboxLive": live.unwrap_or(Value::Null),
            "bridge": bridge.unwrap_or(Value::Null),
            "registration": st.get("eosEv").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null),
        })
    }
}

#[async_trait]
impl dvhub_api::hooks::ServiceHooks for DienstHaken {
    /// Das Protokoll des Fern-Supports landet im Tunnel (Node `routes-api.js:1416`
    /// `ctx.supportTunnel?.recordAction?.(entry)`); ohne Tunnel-Dienst ist es ein No-op.
    fn support_tunnel_record_action(&self, entry: &Value) {
        if let Some(t) = dvhub_ops::support_tunnel::global() {
            t.record_action(entry);
        }
    }
    /// Das Feld `supportTunnel` in `/api/status` (Node `routes-api.js:2772`
    /// `ctx.supportTunnel?.liteStatus?.()`); `None` = kein Tunnel angelegt.
    fn support_tunnel_lite_status(&self) -> Option<Value> {
        dvhub_ops::support_tunnel::global().map(|t| t.lite_status())
    }
    /// Das Feld `victronAlarms` in `/api/status` (Node `routes-api.js:2804`
    /// `buildVictronAlarmsPayload(payload.victron?.alarms, now, cfg.victron?.alarms?.pollIntervalMs)`); Umsetzung
    /// [`dvhub_read::victron_alarms::build_victron_alarms_payload`] (`victron-alarms.js:225`), Verdrahtung in
    /// `dvhub-api/src/status.rs`. Vorher fiel der Haken auf die `None`-Vorgabe – die Antwort zeigte nur den
    /// Scheiben-Wert von `dvhub-read` und nie die je-Anfrage-Berechnung (Frische-Schwelle `max(90 s, 3 × Takt)`).
    fn victron_alarms_payload(&self, state: Option<&Value>, now_ms: i64, poll_interval_ms: Option<&Value>) -> Option<Value> {
        Some(dvhub_read::victron_alarms::build_victron_alarms_payload(state, now_ms as f64, poll_interval_ms))
    }
    /// `ctx.forecastService?.buildForecastResponse?.()` über den Port (`dvhub-forecast`).
    async fn forecast_response(&self) -> dvhub_api::hooks::HookResult {
        Ok(self.0.ports.forecast.get().forecast_response().await.unwrap_or(Value::Null))
    }
    // (docs/abweichungen/P15-haken-fahrzeug-geraete.md): die Haken `teslamate`,
    // `evcc_status` und die `lookup`-Namen `devices`/`wallbox.mode`/`schedulable.devices` gehen auf den `dvhub-devices`-Port
    // `ctx.ports.vehicle_view` (Traits `dvhub-core/src/ports/devices.rs`, Nutzung wie AppFassade oben) und auf die
    // Prozess-Sicht des Geräte-Hubs; ohne Haken fielen die Routen `GET /api/integrations/status` und
    // `GET /api/integration/evcc` immer auf die `None`-Vorgabe (`hooks.rs`: `teslamate` → `None`, `evcc_status` →
    // `None`, `lookup` → `None`; Node `ctx.teslamateService.getState() || null`, `ctx.evccIntegration.getStatus()`).
    /// `dvhub-ev` TeslaMate-Haken (`hooks.rs`: `{ state, lastUpdateAt, subscriptionTopic }`; Node
    /// `routes-api.js:4700ff` `ctx.teslamateService.getState() || null`, `.lastUpdateAt || null`,
    /// `getSubscriptionTopic?.() || null`). Quelle der Zustände ist der VehicleView-Port; das abonnierte Topic
    /// rechnet `dvhub_devices::teslamate::subscription_topic(cfg)` wie der TeslaMate-Dienst selbst
    /// (`TeslaMate::subscription_topic`, `crates/dvhub-devices/src/teslamate.rs`). Die drei Felder werden
    /// unabhängig zusammengesetzt (Node liest `.lastUpdateAt || null` ohne Abhängigkeit von
    /// `getState() || null`): `state` darf `null` sein, solange ein Stand gemeldet wird. Erst wenn beide
    /// Quellen leer sind (kein Fahrzeug-Dienst), → `None` wie Node ohne `ctx.teslamateService`.
    fn teslamate(&self) -> Option<Value> {
        let v = self.0.ports.vehicle_view.get();
        let state = v.teslamate_state();
        let last_update_at = v.teslamate_last_update_at();
        if state.is_none() && last_update_at.is_null() {
            return None;
        }
        Some(json!({
            "state": state.unwrap_or(Value::Null),
            "lastUpdateAt": last_update_at,
            "subscriptionTopic": dvhub_devices::teslamate::subscription_topic(&self.0.config.effective()),
        }))
    }
    /// `dvhub-devices` evcc-Haken (`hooks.rs`: `ctx.evccIntegration?.getStatus?.()`; gelesen von `routes-api.js:4694ff`
    /// (`evcc.loadpointCount`/`reachable`/`lastError`) und `integrations_routes.rs` `integration_evcc`
    /// (`/api/integration/evcc`, sonst „evcc integration not initialised“)).
    fn evcc_status(&self) -> Option<Value> {
        self.0.ports.vehicle_view.get().evcc_status()
    }
    /// `dvhub-iface` `ctx.expireLeaseIfNeeded()` vor jeder Status-Antwort: ein abgelaufenes DV-Lease nimmt der Regeltakt zurück
    /// (Befehl `dv_expire_lease`); nur wenn eins abgelaufen ist, damit nicht jede Anfrage den Bus belastet.
    fn expire_lease_if_needed(&self) {
        if self.0.ports.ctrl_view.get().dv_lease_expired() {
            expire_lease(&self.0);
        }
    }
    /// `dvhub-read` `ctx.mqttPublisher?.topicCount ?? 0`: Zahl der Topics des letzten Publisher-Laufs.
    fn mqtt_topic_count(&self) -> f64 {
        dvhub_mobile::mqtt_output::topic_count() as f64
    }
    /// Node `ctx.healthTracker?.snapshot?.()` (`dvhub-api` `integrations_health`, im Betrieb beim Start geladen).
    fn health_snapshot(&self) -> Option<Value> {
        Some(Value::Object(dvhub_api::integrations_health::tracker().snapshot(self.0.clock.now_ms())))
    }
    /// Tor-Abholung: dieselbe Herausgabe wie für die Handy-App ([`pickup_hand_out`]) – `/api/integration/*`,
    /// `/api/integrations/dataflow`; vorher fehlte der Haken und alles stand auf `gate_error` (A14).
    fn pickup(&self, now_ms: i64) -> Option<Value> {
        Some(pickup_hand_out(&self.0, now_ms))
    }
    fn lookup(&self, name: &str) -> Option<Value> {
        match name {
            // Node `{ raw: ctx.chargerStatus.raw(), fresh: ctx.chargerStatus.fresh() }` (Integrationsstatus
            // `evcc.charger`, `routes-api.js:4839`); ohne Rohstand (keine Box-Abfrage) `None` = Node `null`.
            "charger" => {
                let v = self.0.ports.vehicle_view.get();
                let raw = v.charger_raw()?;
                Some(json!({ "raw": raw, "fresh": v.charger_fresh().unwrap_or(Value::Null) }))
            }
            // Node `ctx.eebus?.status?.()` (`dvhub-iface`); ohne EEBUS-Dienst `null`.
            "eebus.status" => Some(self.0.ports.eebus.get().status()).filter(|v| !v.is_null()),
            // Node `typeof ctx.republishHaDiscovery === 'function'`: nach dem Start des MQTT-Hubs vorhanden.
            "mqtt.canResync" => Some(json!(!self.0.ports.mqtt_hub.get().status().is_null())),
            // Node `ctx.vpnManager?.getStatus?.()?.modbusRedirect` (`dvhub-ops`).
            "vpn.modbusRedirect" => dvhub_ops::vpn_manager::global().and_then(|v| v.status().get("modbusRedirect").cloned()),
            // Node `ctx.p14a?.summary?.()` (`dvhub-grid`); ohne §14a-Dienst `null`.
            "p14a.summary" => {
                dvhub_grid::netz::lookup(&self.0).map(|n| dvhub_grid::p14a_paragraph14a::js_ordered(&n.p14a.summary(&self.0)))
            }
            // Node `state.ctrl.p14aBatteryGridW/p14aWallboxCapW` (`services/paragraph14a/index.js:769`) für `/api/status`.
            "p14a.ctrl" => dvhub_grid::netz::lookup(&self.0).map(|n| {
                json!({
                    "p14aBatteryGridW": n.p14a.battery_grid_w().map_or(Value::Null, |w| json!(w)),
                    "p14aWallboxCapW": n.p14a.wallbox_cap_w().map_or(Value::Null, |w| json!(w)),
                })
            }),
            // `/api/integrations` `dv_modbus.listen` (Node `state.modbusListen`, `null` ohne Server).
            "modbusListen" => Some(self.0.ports.modbus_listen_view.get().listen()),
            "mqtt.haDiscoveryEntityCount" => {
                let svc = dvhub_mobile::app_services::app_services(&self.0);
                let devices = svc.devices().unwrap_or_default();
                Some(json!(dvhub_mobile::ha_discovery::entity_count(&devices, &svc.scheduled_devices())))
            }
            // `devices.list` aus der Sicht des laufenden Geräte-Hubs (Node
            // `ctx.deviceService?.getDevices()`; dieselbe Quelle wie die Datenspende oben, `devices_hub.rs`
            // `current_support_view`); ohne gestarteten Dienst `None` = Node-Fallback `[]`.
            "devices" => dvhub_devices::devices_hub::current_support_view().and_then(|v| v.get("devices").cloned()),
            // `wallbox.mode` wie Node `ctx.mainWallbox?.state?.()?.mode`
            // (`routes-api.js:4838ff`, Feld `evcc.charger.mode`); ohne Hauptwallbox `None` → `null`.
            "wallbox.mode" => self.0.ports.vehicle_view.get().main_wallbox_state().and_then(|s| s.get("mode").cloned()),
            // Planbare Geräte wie `GET /api/devices/schedulable` (Node
            // `ctx.deviceService.getSchedulableDevices`), Quelle `device_schedulable::load_schedulable_devices`
            // aus der wirksamen Konfig; Felder `evcc`-Nachbarn `schedulable.total/deferrable/modulating`.
            "schedulable.devices" => {
                let cfg = self.0.config.effective();
                Some(Value::Array(dvhub_devices::device_schedulable::load_schedulable_devices(&cfg).0))
            }
            // `dvhub-api` (integrations_routes.rs `hooks.lookup("pvStrings.status")`, Node `ctx.pvStrings.getStatus?.()`):
            // der prozessweite `dvhub-history`-Handle (`dvhub-history/src/lib.rs` `shared`, Feld `HistoryPackage.pv_strings`,
            // dort immer gebaut – auch ohne Ablage) liefert `PvStringsService::get_status()` unverändert
            // (`{lastSyncAt, lastError, backfill:{running,…}}`); die Route daraus ließt `lastSyncAt`/`lastError`/
            // `backfillRunning` (`integrations_routes.rs` Block `pvstrings`). Ohne Haken fiel sie auf `{}` zurück.
            "pvStrings.status" => Some(dvhub_history::shared(&self.0).pv_strings.get_status()),
            _ => None,
        }
    }
    /// `dvhub-prices` `ctx.priceOutlook?.current?.()`: ohne Abruf und mit der Uhr des `Ctx` – der Haken gab
    /// vorher die `None`-Vorgabe (`ctx.priceOutlook` fehlt), `/api/integrations` las damit nie die Prognose.
    fn price_outlook_current(&self) -> Option<Value> {
        Some(dvhub_prices::runtime::outlook_current_json(&self.0))
    }
    /// `dvhub-optimizer` `ctx.optimizerService?.getStatus?.()` (Node `services/optimizer/index.js:1222` = `{...state.optimizer}`):
    /// die Scheibe [`Slice::Optimizer`] durchreichen, die der EOS-Dienst schreibt (`dvhub-optimizer`, `eos_service.rs:348`);
    /// die Integrationsrouten ziehen daraus `enabled/source/lastRunAt/rulesCount/error` (`or`/`nn` dort, Hook nur
    /// liefern). Scheibe `null` (Optimierer-Dienst nicht gestartet) = `None` wie Node ohne den Dienst – der Block
    /// `dvhub_optimizer` fehlt dann in `/api/integration/*` und `/api/integrations/dataflow`.
    fn optimizer_status(&self) -> Option<Value> {
        let v = self.0.state.get(Slice::Optimizer);
        if v.is_null() { None } else { Some((*v).clone()) }
    }
    /// `dvhub-read` `ctx.buildSystemDiscoveryPayload({ query })` (Node `system-discovery.js` @84694cce, gespiegelt in
    /// `crates/dvhub-read/src/system_discovery.rs`, Kopfzeile :1–:6: „Die Route `/api/discovery/systems` gehört
    /// `dvhub-api` und ruft `discover_systems`"): LAN-Suche per mDNS für `query.manufacturer` (`UdpMdns`, Zeitlimit
    /// [`DEFAULT_DISCOVERY_TIMEOUT_MS`](dvhub_read::system_discovery::DEFAULT_DISCOVERY_TIMEOUT_MS)); unbekannter
    /// Hersteller = Fehler der Suche (Node: `discoverSystems` wirft). Die Route
    /// (`crates/dvhub-api/src/discovery_routes.rs:21`, Node `routes-api.js:3658`) macht aus `ok` 200/400.
    /// Vorher fiel der Haken auf die Vorgabe `{ok:false,error:"discovery_unavailable"}` (`dvhub-api/src/hooks.rs`)
    /// zurück – die Integrationsseite fand auch mit GX/Shelly im LAN nie ein System.
    async fn system_discovery(&self, query: &Value) -> dvhub_api::hooks::HookResult {
        // Node `buildSystemDiscoveryPayload` (server.js:2500): Hersteller getrimmt + klein, `meta.durationMs/cached`
        // und im Fehlerfall `manufacturer` + leere `systems` mitschicken.
        let manufacturer = query.get("manufacturer").and_then(Value::as_str).unwrap_or("").trim().to_lowercase();
        let started = std::time::Instant::now();
        let meta = |started: std::time::Instant| json!({ "durationMs": started.elapsed().as_millis() as u64, "cached": false });
        if manufacturer.is_empty() {
            return Ok(
                json!({ "ok": false, "manufacturer": "", "systems": [], "error": "manufacturer query required", "meta": meta(started) }),
            );
        }
        let timeout = Duration::from_millis(dvhub_read::system_discovery::DEFAULT_DISCOVERY_TIMEOUT_MS);
        match dvhub_read::system_discovery::discover_systems(&manufacturer, timeout, &*mdns_browser()).await {
            Ok(systems) => Ok(json!({ "ok": true, "manufacturer": manufacturer, "systems": systems, "meta": meta(started) })),
            Err(e) => Ok(json!({ "ok": false, "manufacturer": manufacturer, "systems": [], "error": e, "meta": meta(started) })),
        }
    }
    /// `dvhub-store` `ctx.telemetryStore?.listControlEvents({ limit, eventType })` (Route `GET /api/log/dv-signals`,
    /// `crates/dvhub-api/src/log_routes.rs`: `None` → 503 `telemetry store not available`): der Port
    /// `ctx.ports.telemetry_query` (`TelemetryQuery`, `crates/dvhub-core/src/ports/store.rs`) bietet
    /// `list_control_events` nicht an; die Methode steht nur im konkreten `dvhub-store`-Store
    /// (`crates/dvhub-store/src/telemetry_store_pg.rs:1217`, `Store::list_control_events`). Der prozessweite
    /// Zugriff ist der `dvhub-store`-Handle (`dvhub_store::service::shared`, gleiches Muster wie das `dvhub-history`-`shared` in
    /// `lookup`); dessen `store`-Slot setzt der Speicher-Dienst nach erfolgreicher Datenbank-Verbindung. Kein
    /// Store (Telemetry aus / DB nicht verbunden) = `None`, die Route antwortet wie vorher 503.
    async fn list_control_events(&self, limit: usize, event_type: Option<&str>) -> Option<Result<Vec<Value>, String>> {
        let store = dvhub_store::service::shared(&self.0).store.get()?.clone();
        Some(store.list_control_events(Some(limit as f64), event_type).await.map_err(|e| e.message))
    }
    async fn action(&self, name: &str, args: &Value) -> dvhub_api::hooks::HookResult {
        match name {
            "mqtt.republishHaDiscovery" => Ok(json!(dvhub_mobile::mqtt_output::republish_ha_discovery(&self.0))),
            "mqtt.clearHaDiscovery" => {
                let prefix = args.get("prefix").and_then(Value::as_str);
                Ok(json!(dvhub_mobile::mqtt_output::clear_ha_discovery(&self.0, prefix)))
            }
            // Node `parseEvDeparturePatch(departure, label, { opt, nowMs })` (`dvhub-ev`) → `{ ok, patch }` / `{ ok:false, error }`.
            "ev.parseDeparturePatch" => {
                let g = |k: &str| args.get(k).cloned().unwrap_or(Value::Null);
                let label = g("label");
                let now = args.get("nowMs").and_then(Value::as_f64);
                Ok(dvhub_ev::ev_departure::parse_ev_departure_patch(&g("departure"), label.as_str().unwrap_or("departure"), &g("opt"), now))
            }
            // Zusatzfelder der evcc-Integrationsseite (Besitz `dvhub-devices`/`dvhub-optimizer`/`dvhub-ev`, A17): ein Aufruf, Felder einzeln.
            "integrations.evcc_extras" => Ok(self.evcc_extras(args.get("raw").unwrap_or(&Value::Null)).await),
            _ => Err(dvhub_api::hooks::NOT_AVAILABLE.into()),
        }
    }
    // Verdrahtet die Haken aus `dvhub-api/src/hooks.rs` (:36–:56, :85–:93), die bislang auf „Dienst fehlt“
    // fielen, auf die `dvhub-read`-Ports `ctx.ports.mqtt_hub` / `ctx.ports.mqtt_transport` (Traits
    // `dvhub-core/src/ports/mqtt.rs:20`–`:52`, :63–`:95`; Anbieter `dvhub-read` setzt sie in
    // `MqttHubService::start`). Node-Vorgaben: `routes-api.js:4694ff`
    // (`connected: ctx.mqttHub?.connected ?? false`, `topicCount: ctx.mqttPublisher?.topicCount ?? 0`) und
    // `transport-mqtt.js` `createMqttTransport` (Form von `brokerMode`/`inputStatus`/`staleMaxAgeMs`). Leere Ports
    // (NoMqttHub/NoMqttTransport) liefern `None`/false wie Node `ctx.mqttHub?.` / `ctx.transport?.` – nie eine Panik.
    // `mqtt_topic_count` bleibt bewusst auf der Vorgabe 0: `dvhub-mobile/src/mqtt_output.rs` hat keinen Zähler der
    // veröffentlichten Topics (Node `ctx.mqttPublisher?.topicCount`), offen laut Abweichungsdatei.
    /// Node `routes-api.js:4698` `connected: ctx.mqttHub?.connected ?? false`.
    fn mqtt_connected(&self) -> bool {
        self.0.ports.mqtt_hub.get().connected()
    }
    /// Node-Form des Topic-Beobachters (`services/mqtt/topic-observer.js` `getTopics()`/`observedSince`):
    /// `{ topics: [...], observedSince }`; leerer Hub-Port (kein Beobachter) → `None` wie Node ohne Dienst.
    fn mqtt_topics(&self) -> Option<Value> {
        let hub = self.0.ports.mqtt_hub.get();
        let topics = hub.topics();
        let observed_since = hub.observed_since();
        if topics.is_empty() && observed_since.is_none() && !hub.observing() {
            return None;
        }
        Some(json!({ "topics": topics, "observedSince": observed_since }))
    }
    /// Node `{ status: hub.getStatus(), log: hub.getLog(limit) }` (`services/mqtt/index.js`); `status` der
    /// Leer-Umsetzung ist `Null` → `None`, damit die Route `/api/integrations/mqtt/status` ihren Rückfall behält.
    fn mqtt_status(&self, limit: usize) -> Option<Value> {
        let hub = self.0.ports.mqtt_hub.get();
        let status = hub.status();
        if status.is_null() {
            return None;
        }
        Some(json!({ "status": status, "log": hub.log(Some(&json!(limit))) }))
    }
    /// Node `ctx.mqttHub.connect()/disconnect()/restart()` → `{ ok, reason }`; ohne Hub
    /// [`dvhub_api::hooks::MQTT_HUB_UNAVAILABLE`] (die Route antwortet damit 503 wie `ctx.mqttHub` fehlte).
    async fn mqtt_action(&self, action: &str, _body: &Value) -> dvhub_api::hooks::HookResult {
        let v = self.0.ports.mqtt_hub.get().action(action).await;
        if v.get("error").and_then(Value::as_str) == Some(dvhub_api::hooks::MQTT_HUB_UNAVAILABLE) {
            return Err(dvhub_api::hooks::MQTT_HUB_UNAVAILABLE.into());
        }
        Ok(v)
    }
    /// Node `transport` (`transport-mqtt.js` `createMqttTransport`): `{ type, schema, brokerMode, staleMaxAgeMs,
    /// inputStatus }`; dort `brokerMode = mqttCfg.broker ? 'own' : (pushOnly ? 'push-only' : (schema === 'dvhub' ?
    /// 'hub' : 'own'))` – dieselben Namen über die Port-Griffe `push_only()`/`broker_mode()`. Kein MQTT-Transport
    /// (`schema()` → `None`) → `None`, damit `/api/input/status` auf den Konfig-Rückfall fällt.
    fn transport(&self) -> Option<Value> {
        let t = self.0.ports.mqtt_transport.get();
        let schema = t.schema()?;
        let broker_mode = if t.push_only() {
            "push-only"
        } else if t.broker_mode() {
            "hub"
        } else {
            "own"
        };
        Some(json!({
            "type": "mqtt",
            "schema": schema,
            "brokerMode": broker_mode,
            "staleMaxAgeMs": t.stale_max_age_ms(),
            "inputStatus": t.input_status(),
        }))
    }
    /// Node `transport.ingest(input, value, now)` (`transport-mqtt.js`, DVhub-Schema); ohne Transport `false`
    /// (die Route `/api/input/push` nimmt dann nichts an).
    fn transport_ingest(&self, input: &str, value: f64, now_ms: i64) -> bool {
        self.0.ports.mqtt_transport.get().ingest(input, &json!(value), Some(now_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvhub_mobile::app_services::AppServices;
    use std::path::PathBuf;

    fn ctx() -> Ctx {
        let paths =
            dvhub_core::Paths::from_config(std::path::Path::new("/x/config.json"), PathBuf::from("/x/public"), PathBuf::from("/x/h"));
        Ctx::for_tests(dvhub_core::empty_config("/x/config.json"), Arc::new(dvhub_core::SystemClock), paths)
    }

    /// Der Port liefert den echten `dvhub-forecast`-Dienst (Node `ctx.pvnodeBackfill`), nicht die Leer-Vorgabe (503).
    #[tokio::test]
    async fn pvnode_nachimport_ist_verdrahtet() {
        let c = ctx();
        let p = PvnodeNachimport::new(c.clone());
        use dvhub_core::ports::PvnodeBackfillPort;
        assert!(p.available());
        assert_eq!(p.get_status()["state"], json!("idle"), "{}", p.get_status());
    }

    fn mqtt_actor() -> Value {
        json!({ "actor_ip": "mqtt", "actor_ua": "mqtt_command", "actor_session": null })
    }

    /// Sicherheitsrelevant („App-Befehle nur übers Tor“): MQTT `cmd/emergency_stop ON` erreicht über die
    /// Fassade den echten Regeltakt und damit den Not-Halt am Tor – nicht nur eine Antwort.
    #[tokio::test]
    async fn mqtt_not_halt_geht_ueber_den_regeltakt_ans_tor() {
        let c = ctx();
        let kern = dvhub_kern::regeltakt::Kern::new(c.clone());
        let mut inbox = c.bus.register(dvhub_kern::routes::BUS_TARGET, 8).expect("scheduler");
        let k = kern.clone();
        tokio::spawn(async move {
            while let Some(env) = inbox.recv().await {
                let r = k.handle_command(&env.cmd.name, &env.cmd.payload).await;
                env.respond(r);
            }
        });
        let f = AppFassade(c.clone());
        assert!(!c.gate.is_halted());
        let r = f.set_emergency_stop(true, &mqtt_actor()).await.expect("Weg vorhanden");
        assert_eq!((r["ok"].clone(), r["status"].clone(), r["paused"].clone()), (json!(true), json!(200), json!(true)), "{r}");
        assert!(c.gate.is_halted(), "Not-Halt muss am Tor ankommen");
        // Sollwert im Not-Halt: der Regeltakt lehnt ab (Node 409 emergency_stop_active), nichts geht hinaus.
        let w = f.manual_control_write("gridSetpointW", 500.0, &mqtt_actor(), "mqtt_command").await.expect("Weg vorhanden");
        assert_eq!(w["ok"], json!(false), "{w}");
        assert_eq!(w["status"], json!(409), "{w}");
        let r = f.set_emergency_stop(false, &mqtt_actor()).await.expect("Weg vorhanden");
        assert_eq!(r["ok"], json!(true), "{r}");
        assert!(!c.gate.is_halted());
    }

    /// Springt die Wanduhr während einer DV-Abregelung 20 min vor, bleibt die Abholsenke
    /// abgeregelt; erst die monoton gemessene Frist gibt frei.
    #[tokio::test]
    async fn zeitsprung_gibt_die_dv_abregelung_nicht_frei() {
        let dir = std::env::temp_dir().join(format!("dvhub-fassade-lease-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("Ordner");
        let clock = dvhub_core::FakeClock::new(1_796_731_200_000);
        std::fs::write(dir.join("config.json"), r#"{"offLeaseMs": 900000, "telemetry": {"enabled": false}}"#).expect("config");
        let mut c = crate::serve::build_ctx(&crate::serve::ServeOpts {
            config: dir.join("config.json"),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: true,
        })
        .expect("ctx");
        c.clock = Arc::new(clock.clone());
        let kern = dvhub_kern::service::boot(&c).await;
        kern.dv_command("dv_forced_off", &json!({ "reason": "fc16_addr0_0000" })).await.expect("Befehl");
        let dv = || pickup_hand_out(&c, c.clock.now_ms())["dv"].clone();
        let zu = json!({ "dvControlValue": 0, "forcedOff": true });
        assert_eq!(dv(), zu);
        clock.set(c.clock.now_ms() + 20 * 60_000);
        assert_eq!(dv(), zu, "Zeitsprung der Wanduhr");
        clock.advance_mono(900_000);
        assert_eq!(dv(), zu, "genau auf der Frist");
        clock.advance_mono(1);
        assert_eq!(dv(), json!({ "dvControlValue": 1, "forcedOff": false }), "Frist monoton abgelaufen");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Sollwerte von Hand gehen als Befehl `control_write` an den Regeltakt (Herkunft MQTT, Akteur und Grund dabei);
    /// ohne Regeltakt kein anderer Weg (503, fail-closed).
    #[tokio::test]
    async fn sollwert_nur_ueber_den_regeltakt() {
        let c = ctx();
        let f = AppFassade(c.clone());
        let r = f.manual_control_write("gridSetpointW", -300.0, &mqtt_actor(), "mqtt_command").await.expect("Weg vorhanden");
        assert_eq!((r["ok"].clone(), r["status"].clone()), (json!(false), json!(503)), "{r}");
        let mut inbox = c.bus.register(dvhub_kern::routes::BUS_TARGET, 8).expect("scheduler");
        let t = tokio::spawn(async move {
            let env = inbox.recv().await.expect("Befehl");
            let seen = (env.cmd.name.clone(), env.cmd.origin.clone(), env.cmd.payload.clone());
            env.respond(Ok(json!({ "status": 200, "body": { "ok": true, "target": "gridSetpointW" } })));
            seen
        });
        let r = f.manual_control_write("gridSetpointW", -300.0, &mqtt_actor(), "mqtt_command").await.expect("Weg vorhanden");
        assert_eq!(r, json!({ "ok": true, "target": "gridSetpointW", "status": 200 }));
        let (name, origin, payload) = t.await.expect("join");
        assert_eq!((name.as_str(), origin), ("control_write", CommandOrigin::Mqtt));
        assert_eq!(payload["body"]["target"], "gridSetpointW");
        assert_eq!(payload["body"]["value"], json!(-300));
        assert_eq!(payload["actor"], mqtt_actor());
        assert_eq!(payload["reason"], "mqtt_command");
    }

    /// Das Feld `victronAlarms` in `/api/status` geht über den echten Haken an
    /// [`dvhub_read::victron_alarms::build_victron_alarms_payload`] (Node `routes-api.js:2804`):
    /// Frische-Berechnung nach `now`/`pollIntervalMs` statt der `None`-Vorgabe (Scheiben-Wert von `dvhub-read`).
    #[test]
    fn victron_alarms_haken_ist_verdrahtet() {
        use dvhub_api::hooks::ServiceHooks;
        let h = DienstHaken(ctx());
        let state = json!({ "configured": true, "active": [{ "id": "LowSOC", "severity": 2 }], "updatedAt": 1_796_731_100_000_i64 });
        // 30 s alt, Schwelle `max(90 s, 3 × 30 s)` → frisch.
        let fresh = h.victron_alarms_payload(Some(&state), 1_796_731_130_000, Some(&json!(30_000_i64))).expect("payload");
        assert_eq!((fresh["configured"].clone(), fresh["stale"].clone()), (json!(true), json!(false)), "{fresh}");
        assert_eq!(fresh["severity"], json!(2), "{fresh}");
        // 300 s alt → veraltet.
        let stale = h.victron_alarms_payload(Some(&state), 1_796_731_400_000, Some(&json!(30_000_i64))).expect("payload");
        assert_eq!(stale["stale"], true, "{stale}");
        // Kein Alarm-Zustand → `configured: false` (Node ohne Victron-Alarm-Lesung).
        let leer = h.victron_alarms_payload(None, 1_796_731_130_000, None).expect("payload");
        assert_eq!(leer["configured"], json!(false), "{leer}");
    }

    /// Beide `dvhub-api`-Haken gehen an den Tunnel (Node `routes-api.js:1416` `recordAction`,
    /// `routes-api.js:2772` `liteStatus` für `/api/status` `supportTunnel`).
    #[tokio::test]
    async fn support_tunnel_haken_gehen_an_den_tunnel() {
        use dvhub_api::hooks::ServiceHooks;
        /// Alles am System aus: der Haken-Test braucht nur den Dienst, kein Programm und keinen Container.
        struct KeinSystem;
        #[async_trait]
        impl dvhub_ops::support_tunnel::TunnelSys for KeinSystem {
            fn bin_exists(&self, _p: &str) -> bool {
                false
            }
            fn read_proc(&self, _p: &str) -> Option<String> {
                None
            }
            fn spawn(&self, _bin: &str, _args: &[String]) -> Result<dvhub_ops::vpn_manager::Child, String> {
                Err("test startet nichts".into())
            }
            async fn systemctl(&self, _action: &str) -> Result<(), String> {
                Ok(())
            }
            fn unit_mode(&self) -> bool {
                false
            }
            fn is_alive(&self, _pid: i64) -> bool {
                false
            }
            fn boot_id(&self) -> Option<String> {
                None
            }
            fn run_dir(&self) -> Option<PathBuf> {
                None
            }
            fn in_container(&self) -> bool {
                false
            }
            fn sshd_ready(&self) -> bool {
                false
            }
            async fn sleep(&self, _ms: u64) {}
        }
        let dir = std::env::temp_dir().join(format!("dvhub-fassade-tunnel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = dvhub_core::Paths::from_config_with_data_dir(
            &dir.join("config.json"),
            PathBuf::from("/x/public"),
            PathBuf::from("/x/h"),
            Some(dir.clone()),
        );
        let c = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(dvhub_core::SystemClock), paths);
        let t = dvhub_ops::support_tunnel::SupportTunnel::new(c.clone(), Arc::new(KeinSystem));
        dvhub_ops::support_tunnel::install_global(t.clone());
        let h = DienstHaken(c);
        h.support_tunnel_record_action(
            &json!({ "method": "POST", "route": "/api/config", "status": 200, "keys": ["apiToken"], "kind": "token" }),
        );
        assert!(
            t.recent_actions().iter().any(|a| a["route"] == json!("/api/config")),
            "recordAction erreicht den Tunnel: {:?}",
            t.recent_actions()
        );
        let ls = h.support_tunnel_lite_status().expect("Tunnel ist verdrahtet");
        assert_eq!(ls["open"], json!(false), "{ls}");
        assert!(ls.get("ttlRemainingSec").is_some() && ls["recentChanges"].is_array(), "{ls}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `/api/integrations` liest die Preisprognose über den Haken (Node `ctx.priceOutlook?.current?.()`):
    /// die Verdrahtung liefert die Node-Felder ohne Abruf – ohne die Überschreibung gäbe es die `None`-Vorgabe.
    #[test]
    fn price_outlook_current_liefert_p14_felder() {
        use dvhub_api::hooks::ServiceHooks;
        let h = DienstHaken(ctx());
        let v = h.price_outlook_current().expect("P14 verdrahtet");
        for k in ["issuedAt", "fetchedAt", "lastError", "serverStale", "status", "reason", "outlook", "unavailableSince"] {
            assert!(v.get(k).is_some(), "Feld {k} fehlt: {v}");
        }
    }

    /// Die drei HA-Namen der Integrationsseite sind verdrahtet, Unbekanntes bleibt `not_available`.
    #[tokio::test]
    async fn ha_discovery_aktionen_verdrahtet() {
        use dvhub_api::hooks::ServiceHooks;
        let h = DienstHaken(ctx());
        assert!(h.action("mqtt.republishHaDiscovery", &json!({})).await.expect("ok").is_u64());
        assert!(h.action("mqtt.clearHaDiscovery", &json!({ "prefix": "homeassistant" })).await.expect("ok").is_u64());
        assert!(h.lookup("mqtt.haDiscoveryEntityCount").expect("Zahl").is_u64());
        // `ev.parseDeparturePatch` ist seit s13/app verdrahtet (Test `evcc_abfahrt_wird_geprueft`); unbekannt bleibt unbekannt.
        assert_eq!(h.action("unbekannt.aktion", &json!({})).await, Err(dvhub_api::hooks::NOT_AVAILABLE.to_string()));
        assert!(h.lookup("unbekannt").is_none());
    }
}

// ── `dvhub-api` MQTT-/Transport-Haken (docs/abweichungen/P15-haken-mqtt.md) ────────────────────────────────────────────
/// `dvhub-api`-Belegtests der MQTT-/Transport-Haken über den echten Routenweg (Pflicht-Tests für
/// `/api/integrations/status`, `/api/integrations/mqtt/topics`, `/api/input/status`); Aufbau und Erwartungen aus
/// `crates/dvhub-api/tests/integrations_routes.rs:20`–`:58` (`setup`, `call`, `cj`) kopiert.
#[cfg(test)]
pub(crate) mod haken_mqtt_tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use dvhub_core::http::RouteTable;
    use dvhub_core::ports::{MqttHubPort, MqttTransportPort};
    use http::{Method, StatusCode};
    use http_body_util::BodyExt;
    use std::net::SocketAddr;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::{Mutex, MutexGuard};
    use tower::ServiceExt;

    const TOKEN: &str = "Xy7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Wq";
    /// Die Haken sind prozessweit (`dvhub-api/src/hooks.rs:119ff`): Beide Haken-Testmodule
    /// (`haken_mqtt_tests` und `haken_fahrzeug_tests`) serialisieren mit DIESEM Mutex, damit sie sich den
    /// selben prozessweiten Haken-Slot nicht gegenseitig wegsetzen (`pub(super)` für die Wiederverwendung).
    pub(crate) static HOOK_LOCK: Mutex<()> = Mutex::new(());

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dvhub-haken-mqtt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("tmp");
        d
    }

    fn setup(dir: &Path, cfg: Value) -> (Ctx, axum::Router) {
        let p = dir.join("config.json");
        let her = dir.join("hersteller");
        std::fs::create_dir_all(&her).expect("hersteller");
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
        std::fs::copy(src, her.join("victron.json")).expect("victron.json");
        std::fs::write(&p, cfg.to_string()).expect("config");
        let loaded = dvhub_config::load_config_file(&p).expect("laden");
        let ctx = Ctx::for_tests(loaded, Arc::new(dvhub_core::FakeClock::new(1_796_731_200_000)), dvhub_core::Paths::for_tests(dir));
        let t = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
        let fallback = axum::Router::new().fallback(|| async { dvhub_core::http::text(StatusCode::NOT_FOUND, "nf") });
        let r = t.into_router(dvhub_api::authorizer(), ctx.clone(), fallback);
        (ctx.clone(), dvhub_api::server::wrap(r, ctx, None))
    }

    async fn call(app: &axum::Router, method: Method, uri: &str, body: Option<Value>, headers: &[(&str, &str)]) -> (StatusCode, String) {
        let mut b = http::Request::builder().method(method).uri(uri).header("host", "127.0.0.1:8080");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let mut req = b.body(body.map_or(Body::empty(), |v| Body::from(v.to_string()))).expect("req");
        req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
        let r = app.clone().oneshot(req).await.expect("antwort");
        let (p, b) = r.into_parts();
        (p.status, String::from_utf8_lossy(&b.collect().await.expect("body").to_bytes()).into_owned())
    }

    async fn cj(app: &axum::Router, method: Method, uri: &str, body: Option<Value>, headers: &[(&str, &str)]) -> (StatusCode, Value) {
        let (s, t) = call(app, method, uri, body, headers).await;
        (s, serde_json::from_str(&t).unwrap_or(Value::Null))
    }

    /// Fake-Hub (`ctx.mqttHub` + Topic-Beobachter): verbunden, zwei gesehene Themen, Beobachter läuft seit.
    struct FakeHub;
    #[async_trait]
    impl MqttHubPort for FakeHub {
        fn status(&self) -> Value {
            json!({ "enabled": true, "state": "connected", "connected": true })
        }
        fn connected(&self) -> bool {
            true
        }
        fn topics(&self) -> Vec<Value> {
            vec![
                json!({ "topic": "dvhub/input/battery/soc_pct", "count": 2, "lastAt": 1_796_731_199_000i64, "lastPayload": "55" }),
                json!({ "topic": "dvhub/input/grid/total_w", "count": 1, "lastAt": 1_796_731_198_000i64, "lastPayload": "-1200" }),
            ]
        }
        fn observed_since(&self) -> Option<i64> {
            Some(1_796_731_100_000)
        }
        fn observing(&self) -> bool {
            true
        }
    }

    /// Fake-Transport (`ctx.transport`, DVhub-Schema, nur HTTP-Push) wie der Fake in
    /// `crates/dvhub-api/tests/integrations_routes.rs:60ff`.
    struct FakeTransport;
    #[async_trait]
    impl MqttTransportPort for FakeTransport {
        fn input_status(&self) -> Value {
            json!({ "battery_soc": { "topic": "dvhub/input/battery/soc_pct", "value": 55, "ageMs": 1000, "fresh": true } })
        }
        fn schema(&self) -> Option<String> {
            Some("dvhub".into())
        }
        fn push_only(&self) -> bool {
            true
        }
        fn stale_max_age_ms(&self) -> Option<f64> {
            Some(60_000.0)
        }
    }

    /// `dvhub-api`: die MQTT-/Transport-Haken der Fassade gehen an die `dvhub-read`-Ports – `/api/integrations/status`
    /// meldet `mqtt.connected == true` (vorher immer false), `/api/integrations/mqtt/topics` die Themen und
    /// `observedSince` des Beobachters und `/api/input/status` den Transport statt des Konfig-Rückfalls.
    #[tokio::test]
    // Die Serialisierung der prozessweiten Haken (dvhub-api/src/hooks.rs:119ff) verlangt zwingend, dass der
    // Guard über die Await-Punkte der echten Routenaufrufe lebt; der Held bleibt bewusst minimal (nur dieser Test).
    #[allow(clippy::await_holding_lock)]
    async fn mqtt_und_transport_haken_gehen_an_die_ports() {
        // Der Guard-Halt endet in dieser Funktion; der Await-Teil bekommt ihn nur als Referenz
        // (kein zweites lock(), keine zweite Serialisierungsebene).
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        haken_mqtt_routen_pruefen(&g).await;
    }

    async fn haken_mqtt_routen_pruefen(_g: &MutexGuard<'_, ()>) {
        let dir = tmp("haken");
        let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
        ctx.ports.mqtt_hub.install(Arc::new(FakeHub));
        ctx.ports.mqtt_transport.install(Arc::new(FakeTransport));
        crate::fassade::wire_globals(&ctx);
        let bearer = format!("Bearer {TOKEN}");
        let auth: &[(&str, &str)] = &[("authorization", bearer.as_str())];

        // GET /api/integrations/status: connected aus dem Hub; topicCount ist der prozessweite Zähler des Publishers
        // (andere Tests zählen mit, darum nur der Typ).
        let (s, b) = cj(&app, Method::GET, "/api/integrations/status", None, auth).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["mqtt"]["connected"], json!(true), "mqtt.connected: {b}");
        assert!(b["mqtt"]["topicCount"].is_number(), "topicCount: {b}");

        // GET /api/integrations/mqtt/topics: Themenliste und observedSince aus dem Beobachter.
        let (s, b) = cj(&app, Method::GET, "/api/integrations/mqtt/topics", None, auth).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["connected"], json!(true), "{b}");
        assert_eq!(b["observedSince"], json!(1_796_731_100_000i64), "{b}");
        assert_eq!(b["total"], json!(2), "{b}");
        assert_eq!(b["topics"][0]["topic"], json!("dvhub/input/battery/soc_pct"), "{b}");

        // GET /api/input/status: aktiver MQTT-Transport (push-only) statt Konfig-Rückfall.
        let (s, b) = cj(&app, Method::GET, "/api/input/status", None, auth).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["active"], json!(true), "{b}");
        assert_eq!(
            b["broker"],
            json!("kein Broker — nur HTTP-Push (für MQTT: MQTT-Integration einschalten oder Broker-URL eintragen)"),
            "{b}"
        );
        assert_eq!(b["staleMaxAgeMs"], json!(60_000), "{b}");
        assert_eq!(b["inputs"]["battery_soc"]["value"], json!(55), "{b}");

        // Globale Haken zurücksetzen (prozessweit), damit andere Tests der Binary-Crate unberührt bleiben.
        dvhub_api::hooks::set_service_hooks(Arc::new(dvhub_api::hooks::NoServices));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ── `dvhub-api` Fahrzeug-/Geräte-Haken (docs/abweichungen/P15-haken-fahrzeug-geraete.md) ────────────────────────────────
/// `dvhub-api`-Belegtest der Fahrzeug-/Geräte-Haken über den echten Routenweg (Pflicht-Test für
/// `/api/integrations/status` und `/api/integration/evcc`); Aufbau und Erwartungen aus
/// `crates/dvhub-api/tests/integrations_routes.rs:20`–`:58` (`setup`, `call`, `cj`) kopiert. Quelle der Haken ist
/// der Port `ctx.ports.vehicle_view` (Trait `dvhub-core/src/ports/devices.rs:335ff`, Nutzung wie
/// `AppFassade` in fassade.rs:107); ohne Haken-Umsetzung fallen die Routen auf die Vorgaben (0 / null /
/// „evcc integration not initialised“) zurück.
#[cfg(test)]
mod haken_fahrzeug_tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use dvhub_core::http::RouteTable;
    use dvhub_core::ports::VehicleView;
    use http::{Method, StatusCode};
    use http_body_util::BodyExt;
    // Prozessweiter Haken-Slot: dieses Modul nimmt den Lock von `haken_mqtt_tests` (ein Slot, ein Lock),
    // damit beide Haken-Tests sich bei `dvhub_api::hooks::set_service_hooks` nicht gegenseitig stören.
    use super::haken_mqtt_tests::HOOK_LOCK;
    use std::net::SocketAddr;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::MutexGuard;
    use tower::ServiceExt;

    const TOKEN: &str = "Xy7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Wq";

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dvhub-haken-fahrzeug-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("tmp");
        d
    }

    fn setup(dir: &Path, cfg: Value) -> (Ctx, axum::Router) {
        let p = dir.join("config.json");
        let her = dir.join("hersteller");
        std::fs::create_dir_all(&her).expect("hersteller");
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
        std::fs::copy(src, her.join("victron.json")).expect("victron.json");
        std::fs::write(&p, cfg.to_string()).expect("config");
        let loaded = dvhub_config::load_config_file(&p).expect("laden");
        let ctx = Ctx::for_tests(loaded, Arc::new(dvhub_core::FakeClock::new(1_796_731_200_000)), dvhub_core::Paths::for_tests(dir));
        let t = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
        let fallback = axum::Router::new().fallback(|| async { dvhub_core::http::text(StatusCode::NOT_FOUND, "nf") });
        let r = t.into_router(dvhub_api::authorizer(), ctx.clone(), fallback);
        (ctx.clone(), dvhub_api::server::wrap(r, ctx, None))
    }

    async fn call(app: &axum::Router, method: Method, uri: &str, body: Option<Value>, headers: &[(&str, &str)]) -> (StatusCode, String) {
        let mut b = http::Request::builder().method(method).uri(uri).header("host", "127.0.0.1:8080");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let mut req = b.body(body.map_or(Body::empty(), |v| Body::from(v.to_string()))).expect("req");
        req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
        let r = app.clone().oneshot(req).await.expect("antwort");
        let (p, b) = r.into_parts();
        (p.status, String::from_utf8_lossy(&b.collect().await.expect("body").to_bytes()).into_owned())
    }

    async fn cj(app: &axum::Router, method: Method, uri: &str, body: Option<Value>, headers: &[(&str, &str)]) -> (StatusCode, Value) {
        let (s, t) = call(app, method, uri, body, headers).await;
        (s, serde_json::from_str(&t).unwrap_or(Value::Null))
    }

    /// Fake-Quellen (`ctx.ports.vehicle_view`, wie `dvhub-devices` sie einsetzt): evcc mit zwei Loadpoints und TeslaMate als
    /// Status-Objekt; der Haken muss genau diese Werte durchreichen (Node `ctx.evccIntegration.getStatus()` /
    /// `ctx.teslamateService.getState()`).
    struct FakeVehicle;
    impl VehicleView for FakeVehicle {
        fn teslamate_state(&self) -> Option<Value> {
            Some(json!({ "car": "Model 3", "soc": 80, "odoKm": 12345 }))
        }
        fn teslamate_last_update_at(&self) -> Value {
            json!(1_796_731_199_000i64)
        }
        fn evcc_status(&self) -> Option<Value> {
            Some(json!({
                "enabled": true,
                "loadpoints": [
                    { "id": 1, "title": "Garage" },
                    { "id": 2, "title": "Hoffahrt" }
                ],
                "lastError": Value::Null
            }))
        }
    }

    /// `dvhub-api`: die Fahrzeug-/Geräte-Haken der Fassade gehen an den Port `ctx.ports.vehicle_view` –
    /// `/api/integrations/status` meldet `evcc.loadpointCount == 2` und `tesla.state` aus dem Fake (vorher immer
    /// 0 / null, weil `teslamate`/`evcc_status`/`lookup` auf der `None`-Vorgabe fallen) und
    /// `/api/integration/evcc` den Fake-Status statt `{enabled:false, error:"evcc integration not initialised"}`;
    /// `devices.online`/`devices.total` bleiben Zahlen.
    #[tokio::test]
    // Die Serialisierung der prozessweiten Haken (dvhub-api/src/hooks.rs:119ff) verlangt zwingend, dass der
    // Guard über die Await-Punkte der echten Routenaufrufe lebt; der Held bleibt bewusst minimal (nur dieser Test).
    #[allow(clippy::await_holding_lock)]
    async fn fahrzeug_und_geraete_haken_gehen_an_den_vehicle_view() {
        // Der Guard-Halt endet in dieser Funktion; der Await-Teil bekommt ihn nur als Referenz
        // (kein zweites lock(), keine zweite Serialisierungsebene).
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        haken_fahrzeug_routen_pruefen(&g).await;
    }

    async fn haken_fahrzeug_routen_pruefen(_g: &MutexGuard<'_, ()>) {
        let dir = tmp("haken");
        let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
        ctx.ports.vehicle_view.install(Arc::new(FakeVehicle));
        crate::fassade::wire_globals(&ctx);
        let bearer = format!("Bearer {TOKEN}");
        let auth: &[(&str, &str)] = &[("authorization", bearer.as_str())];

        // GET /api/integrations/status: evcc-Loadpoints und TeslaMate-Status aus dem VehicleView.
        let (s, b) = cj(&app, Method::GET, "/api/integrations/status", None, auth).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["evcc"]["loadpointCount"], json!(2), "evcc.loadpointCount: {b}");
        assert_eq!(b["evcc"]["reachable"], json!(true), "evcc.reachable: {b}");
        assert!(b["devices"]["total"].is_number(), "devices.total muss eine Zahl sein: {b}");
        assert!(b["devices"]["online"].is_number(), "devices.online muss eine Zahl sein: {b}");
        assert!(b["devices"]["list"].is_array(), "devices.list muss ein Array sein: {b}");
        assert_eq!(b["tesla"]["state"]["car"], json!("Model 3"), "tesla.state aus dem Fake: {b}");
        assert_eq!(b["tesla"]["state"]["soc"], json!(80), "tesla.state aus dem Fake: {b}");

        // GET /api/integration/evcc: der Fake-Status statt „evcc integration not initialised“.
        let (s, b) = cj(&app, Method::GET, "/api/integration/evcc", None, auth).await;
        assert_eq!(s, StatusCode::OK);
        assert_ne!(b["error"], json!("evcc integration not initialised"), "Fake-Status erwartet: {b}");
        assert_eq!(b["enabled"], json!(true), "{b}");
        assert_eq!(b["loadpoints"].as_array().map_or(0, Vec::len), 2, "{b}");

        // Globale Haken zurücksetzen (prozessweit), damit andere Tests der Binary-Crate unberührt bleiben.
        dvhub_api::hooks::set_service_hooks(Arc::new(dvhub_api::hooks::NoServices));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ── `dvhub-api` Dienst-Haken: Optimizer-Status (docs/abweichungen/P15-haken-dienste-lesen.md) ───────────────────────────
/// `dvhub-api`-Belegtest des `optimizer_status`-Haken über den echten Routenweg (`GET /api/integration/home-assistant`,
/// Block `dvhub_optimizer`); Aufbau und Erwartungen aus `crates/dvhub-api/tests/integrations_routes.rs:20`–`:58`
/// (`setup`, `call`, `cj`) und dem Schwester-Modul `haken_mqtt_tests` kopiert.
#[cfg(test)]
mod haken_dienste_tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use dvhub_core::http::RouteTable;
    use http::{Method, StatusCode};
    use http_body_util::BodyExt;
    use std::net::SocketAddr;
    use std::path::Path;
    use std::path::PathBuf;
    // Prozessweiter Haken-Slot: ein Slot, ein Lock – der von `haken_mqtt_tests` (Sonnet-Befund 11.12.).
    use super::haken_mqtt_tests::HOOK_LOCK;
    use std::sync::{Mutex, MutexGuard};
    use tower::ServiceExt;

    const TOKEN: &str = "Xy7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Wq";

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dvhub-haken-dienste-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("tmp");
        d
    }

    fn setup(dir: &Path, cfg: Value) -> (Ctx, axum::Router) {
        let p = dir.join("config.json");
        let her = dir.join("hersteller");
        std::fs::create_dir_all(&her).expect("hersteller");
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
        std::fs::copy(src, her.join("victron.json")).expect("victron.json");
        std::fs::write(&p, cfg.to_string()).expect("config");
        let loaded = dvhub_config::load_config_file(&p).expect("laden");
        let ctx = Ctx::for_tests(loaded, Arc::new(dvhub_core::FakeClock::new(1_796_731_200_000)), dvhub_core::Paths::for_tests(dir));
        let t = RouteTable::new(dvhub_api::routes(&ctx)).expect("tabelle");
        let fallback = axum::Router::new().fallback(|| async { dvhub_core::http::text(StatusCode::NOT_FOUND, "nf") });
        let r = t.into_router(dvhub_api::authorizer(), ctx.clone(), fallback);
        (ctx.clone(), dvhub_api::server::wrap(r, ctx, None))
    }

    async fn call(app: &axum::Router, method: Method, uri: &str, body: Option<Value>, headers: &[(&str, &str)]) -> (StatusCode, String) {
        let mut b = http::Request::builder().method(method).uri(uri).header("host", "127.0.0.1:8080");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let mut req = b.body(body.map_or(Body::empty(), |v| Body::from(v.to_string()))).expect("req");
        req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
        let r = app.clone().oneshot(req).await.expect("antwort");
        let (p, b) = r.into_parts();
        (p.status, String::from_utf8_lossy(&b.collect().await.expect("body").to_bytes()).into_owned())
    }

    async fn cj(app: &axum::Router, method: Method, uri: &str, body: Option<Value>, headers: &[(&str, &str)]) -> (StatusCode, Value) {
        let (s, t) = call(app, method, uri, body, headers).await;
        (s, serde_json::from_str(&t).unwrap_or(Value::Null))
    }

    /// `dvhub-api` (Haken `optimizer_status`): mit gefüllter Scheibe `Slice::Optimizer` enthält `/api/integration/home-assistant`
    /// den Block `dvhub_optimizer` mit den durchgereichten Feldern (Node `{...state.optimizer}`, vgl.
    /// `integrations_routes.rs` `dvhub_optimizer`); ohne den Haken fiel der Haken auf die `None`-Vorgabe
    /// (`hooks.rs` `optimizer_status`) und der Block fehlte ganz.
    #[tokio::test]
    // Die Serialisierung der prozessweiten Haken (dvhub-api/src/hooks.rs:119ff) verlangt zwingend, dass der
    // Guard über die Await-Punkte der echten Routenaufrufe lebt; der Held bleibt bewusst minimal (nur dieser Test).
    #[allow(clippy::await_holding_lock)]
    async fn optimizer_status_erscheint_im_home_assistant_block() {
        // Der Guard-Halt endet in dieser Funktion; der Await-Teil bekommt ihn nur als Referenz.
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        haken_dienste_routen_pruefen(&g).await;
    }

    async fn haken_dienste_routen_pruefen(_g: &MutexGuard<'_, ()>) {
        let dir = tmp("haken");
        let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
        // Scheibe wie der EOS-Dienst befüllen (Schreibzugriff wie crates/dvhub-optimizer/src/eos_service.rs:348):
        // die Node-Form von `state.optimizer`, die `getStatus()` zurückgibt (services/optimizer/index.js:1222).
        let writer = ctx.state.writer(Slice::Optimizer).expect("erste Scheibe");
        writer.set(json!({ "enabled": true, "source": "eos", "rulesCount": 3, "lastRunAt": "2026-12-10T10:00:00.000Z" }));
        wire_globals(&ctx);
        let bearer = format!("Bearer {TOKEN}");
        let auth: &[(&str, &str)] = &[("authorization", bearer.as_str())];

        // GET /api/integration/home-assistant: Block `dvhub_optimizer` aus der Scheibe.
        let (s, b) = cj(&app, Method::GET, "/api/integration/home-assistant", None, auth).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["dvhub_optimizer"]["rulesCount"], json!(3), "dvhub_optimizer: {b}");
        assert_eq!(b["dvhub_optimizer"]["enabled"], json!(true), "{b}");
        assert_eq!(b["dvhub_optimizer"]["source"], json!("eos"), "{b}");
        assert_eq!(b["dvhub_optimizer"]["lastRunAt"], json!("2026-12-10T10:00:00.000Z"), "{b}");
        assert!(b["dvhub_optimizer"]["error"].is_null(), "{b}");

        // Globale Haken zurücksetzen (prozessweit), damit andere Tests der Binary-Crate unberührt bleiben.
        dvhub_api::hooks::set_service_hooks(Arc::new(dvhub_api::hooks::NoServices));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `dvhub-api` (Haken `lookup("pvStrings.status")`): `/api/integrations/status` liest den Block `pvstrings` vom
    /// prozessweiten `dvhub-history`-Handle (`dvhub-history/src/lib.rs` `shared`, Node `ctx.pvStrings.getStatus?.()`). Ein
    /// laufender Nach-import (öffentliche `begin_backfill` des Dienstes; braucht weder Datenbank noch Abruf)
    /// taucht als `backfillRunning: true` auf – ohne den Haken fiel die Route auf `{}` zurück und meldete
    /// `false` (`integrations_routes.rs` Block `pvstrings`; vorher rot, da der Haken auf die `None`-Vorgabe fällt).
    #[tokio::test]
    // Die Serialisierung der prozessweiten Haken (dvhub-api/src/hooks.rs:119ff) verlangt zwingend, dass der
    // Guard über die Await-Punkte der echten Routenaufrufe lebt; der Held bleibt bewusst minimal (nur dieser Test).
    #[allow(clippy::await_holding_lock)]
    async fn pvstrings_status_geht_an_den_p12_handle() {
        // Der Guard-Halt endet in dieser Funktion; der Await-Teil bekommt ihn nur als Referenz.
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        pvstrings_status_routen_pruefen(&g).await;
    }

    async fn pvstrings_status_routen_pruefen(_g: &MutexGuard<'_, ()>) {
        let dir = tmp("pvstrings");
        let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
        // Zustand des `dvhub-history`-Dienstes wie Node: Nach-import läuft (`begin_backfill` setzt backfill.running = true).
        let pkg = dvhub_history::shared(&ctx);
        assert!(pkg.pv_strings.begin_backfill(None).is_some(), "Nach-import muss starten");
        assert_eq!(pkg.pv_strings.get_status()["backfill"]["running"], json!(true), "Voraussetzung: {}", pkg.pv_strings.get_status());
        wire_globals(&ctx);
        let bearer = format!("Bearer {TOKEN}");
        let auth: &[(&str, &str)] = &[("authorization", bearer.as_str())];

        // GET /api/integrations/status: der Block `pvstrings` spiegelt den Zustand des `dvhub-history`-Handles.
        let (s, b) = cj(&app, Method::GET, "/api/integrations/status", None, auth).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["pvstrings"]["backfillRunning"], json!(true), "pvstrings: {b}");
        assert!(b["pvstrings"]["lastSyncAt"].is_null(), "pvstrings.lastSyncAt: {b}");
        assert!(b["pvstrings"]["lastError"].is_null(), "pvstrings.lastError: {b}");

        // Globale Haken zurücksetzen (prozessweit), damit andere Tests der Binary-Crate unberührt bleiben.
        dvhub_api::hooks::set_service_hooks(Arc::new(dvhub_api::hooks::NoServices));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fake-mDNS-Browser: ein festes Paket mit einer Victron-GX (`venus-abc123.local` → `192.168.2.34`), damit der
    /// Belegtest nicht real im LAN senden muss; die Auswertung ist die echte (`discover_systems` aus `dvhub-read`).
    struct FakeMdns;

    #[async_trait]
    impl MdnsBrowser for FakeMdns {
        async fn browse(&self, _queries: &[Vec<dvhub_read::system_discovery::Question>], _timeout: Duration) -> Result<Vec<Value>, String> {
            Ok(vec![json!({
                "answers": [
                    { "type": "PTR", "name": "_http._tcp.local", "data": "venus-abc123._http._tcp.local" },
                    { "type": "SRV", "name": "venus-abc123._http._tcp.local",
                      "data": { "priority": 0, "weight": 0, "port": 80, "target": "venus-abc123.local" } },
                    { "type": "A", "name": "venus-abc123.local", "data": "192.168.2.34" }
                ],
                "additionals": []
            })])
        }
    }

    /// `dvhub-api` (Haken `system_discovery`): `GET /api/discovery/systems?manufacturer=victron` fährt die echte LAN-Suche
    /// (`discover_systems`, `dvhub-read`) mit dem gefackten `MdnsBrowser` und antwortet `{ok:true, systems:[…]}` (200) –
    /// ohne den Haken fiel die Route auf die Vorgabe `{ok:false,error:"discovery_unavailable"}` (400) zurück.
    #[tokio::test]
    // Die Serialisierung der prozessweiten Haken (dvhub-api/src/hooks.rs:119ff) verlangt zwingend, dass der
    // Guard über die Await-Punkte der echten Routenaufrufe lebt; der Held bleibt bewusst minimal (nur dieser Test).
    #[allow(clippy::await_holding_lock)]
    async fn system_discovery_geht_an_die_mdns_suche() {
        // Der Guard-Halt endet in dieser Funktion; der Await-Teil bekommt ihn nur als Referenz.
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        system_discovery_routen_pruefen(&g).await;
    }

    async fn system_discovery_routen_pruefen(_g: &MutexGuard<'_, ()>) {
        let dir = tmp("discovery");
        let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
        set_test_mdns_browser(Arc::new(FakeMdns));
        wire_globals(&ctx);
        let bearer = format!("Bearer {TOKEN}");
        let auth: &[(&str, &str)] = &[("authorization", bearer.as_str())];

        // GET /api/discovery/systems: die Suche findet die GX aus dem gepacketeten mDNS-Record.
        let (s, b) = cj(&app, Method::GET, "/api/discovery/systems?manufacturer=victron", None, auth).await;
        assert_eq!(s, StatusCode::OK, "status: {b}");
        assert_eq!(b["ok"], json!(true), "{b}");
        assert!(b["systems"].as_array().is_some_and(|a| a.len() == 1), "{b}");
        // id/label folgen der tatsächlichen ID-Bildung in `crates/dvhub-read/src/system_discovery.rs`: Die
        // A-Record-Schleife (:203, `service_name: host`, `extract_service_label` ohne `._tcp.local`-Suffix = Host)
        // setzt das Label auf `venus-abc123.local`; `discovery_id` (:223ff) sluggt das Label (jedes nicht-
        // alphanumerische Zeichen, hier der Punkt, wird zu einem Bindestrich) und baut in :251
        // `format!("{m}-{slug}-{ph}")` daraus `victron-venus-abc123-local-192.168.2.34`.
        assert_eq!(b["systems"][0]["id"], json!("victron-venus-abc123-local-192.168.2.34"), "{b}");
        assert_eq!(b["systems"][0]["label"], json!("venus-abc123.local"), "{b}");
        assert_eq!(b["systems"][0]["host"], json!("venus-abc123.local"), "{b}");
        assert_eq!(b["systems"][0]["ip"], json!("192.168.2.34"), "{b}");

        // Unbekannter Hersteller: die Suche lehnt ab (Route 400, `payload.ok` false), kein Absturz.
        let (s, b) = cj(&app, Method::GET, "/api/discovery/systems?manufacturer=broeck", None, auth).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
        assert_eq!(b["ok"], json!(false), "{b}");
        // Node `buildSystemDiscoveryPayload` (server.js:2500): auch der Fehlerfall trägt Hersteller, leere Liste und `meta`.
        assert_eq!(b["manufacturer"], json!("broeck"), "{b}");
        assert_eq!(b["systems"], json!([]), "{b}");
        assert_eq!(b["meta"]["cached"], json!(false), "{b}");
        assert!(b["meta"]["durationMs"].is_number(), "{b}");
        assert!(b["error"].is_string(), "{b}");
        // Hersteller wird getrimmt und klein geschrieben; ohne Hersteller: `manufacturer query required`.
        let (s, b) = cj(&app, Method::GET, "/api/discovery/systems?manufacturer=%20Victron%20", None, auth).await;
        assert_eq!((s, b["manufacturer"].clone()), (StatusCode::OK, json!("victron")), "{b}");
        assert_eq!(b["meta"]["cached"], json!(false), "{b}");
        let (s, b) = cj(&app, Method::GET, "/api/discovery/systems", None, auth).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
        assert_eq!(b["error"], json!("manufacturer query required"), "{b}");
        assert_eq!(b["manufacturer"], json!(""), "{b}");

        // Globalen Zustand zurücksetzen (prozessweit), damit andere Tests der Binary-Crate unberührt bleiben.
        set_test_mdns_browser(Arc::new(UdpMdns));
        dvhub_api::hooks::set_service_hooks(Arc::new(dvhub_api::hooks::NoServices));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fake-Pool für den `dvhub-store`-Store: beantwortet die echte Abfrage von `Store::list_control_events`
    /// (`FROM control_events`) mit einer festen Zeile in der Form, wie `pg`/`dvhub-sql` sie liefern (`Rows` =
    /// JSON-Zeilenkarte, `meta_json` als geparster jsonb-Wert); die Auswertung (SQL, Clamp, Zeilenabbildung) ist
    /// die echte aus `crates/dvhub-store/src/telemetry_store_pg.rs:1217` – keine Live-Datenbank nötig.
    struct FakeEventPool {
        // Alle Abfragen: der Store ist prozessweit, andere Dienste dürfen dazwischen fragen.
        seen: Mutex<Vec<Vec<Value>>>,
    }

    #[async_trait]
    impl dvhub_store::sql::Sql for FakeEventPool {
        async fn query(&self, sql: &str, params: &[Value]) -> dvhub_store::sql::DbResult<dvhub_store::sql::Rows> {
            if !sql.contains("FROM control_events") {
                return Ok(dvhub_store::sql::Rows::default());
            }
            self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(params.to_vec());
            let mut row = dvhub_store::sql::Row::new();
            row.insert("event_type".into(), json!("dv_signal"));
            row.insert("target".into(), json!("gridSetpointW"));
            row.insert("value_num".into(), json!(500));
            row.insert("value_text".into(), Value::Null);
            row.insert("reason".into(), json!("Wunschwert"));
            row.insert("source".into(), json!("mqtt"));
            row.insert("ts_utc".into(), json!("2026-12-10T10:00:00.000Z"));
            row.insert("meta_json".into(), json!({ "ack": true }));
            Ok(dvhub_store::sql::Rows { row_count: 1, rows: vec![row] })
        }
        async fn batch(&self, _sql: &str) -> dvhub_store::sql::DbResult<()> {
            Ok(())
        }
    }

    #[async_trait]
    impl dvhub_store::sql::Pool for FakeEventPool {
        async fn connect_sql<'a>(&'a self) -> dvhub_store::sql::DbResult<Box<dyn dvhub_store::sql::Sql + 'a>> {
            Err(dvhub_store::sql::DbError::msg("Fake-Pool: keine Verbindung"))
        }
    }

    /// `dvhub-api` (Haken `list_control_events`): `GET /api/log/dv-signals` geht über den prozessweiten `dvhub-store`-Handle
    /// (`dvhub_store::service::shared`, `store`-Slot – der Port `telemetry_query` bietet die Methode nicht an)
    /// an das echte `Store::list_control_events` und antwortet `{ok:true, rows:[…], total:n}`, wobei der
    /// `type`-Filter als Abfrage-Parameter durchgeht (vorher rot: der Haken fiel auf die `None`-Vorgabe von
    /// `hooks.rs` zurück und die Route antwortete 503 `telemetry store not available`). Der Fake-Pool liefert
    /// nur die Ergebniszeile; es wird keine Live-Datenbank gebraucht.
    #[tokio::test]
    // Die Serialisierung der prozessweiten Haken (dvhub-api/src/hooks.rs:119ff) verlangt zwingend, dass der
    // Guard über die Await-Punkte der echten Routenaufrufe lebt; der Held bleibt bewusst minimal (nur dieser Test).
    #[allow(clippy::await_holding_lock)]
    async fn dv_signals_gehen_an_den_p11_handle() {
        // Der Guard-Halt endet in dieser Funktion; der Await-Teil bekommt ihn nur als Referenz.
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        dv_signals_routen_pruefen(&g).await;
    }

    async fn dv_signals_routen_pruefen(_g: &MutexGuard<'_, ()>) {
        use dvhub_store::live_minutes::{BrotliQ6, PackCodec};
        use dvhub_store::telemetry_store_pg::Store;
        let dir = tmp("dv-signals");
        let (ctx, app) = setup(&dir, json!({ "apiToken": TOKEN }));
        // Store-Slot der `dvhub-store`-Prozess-Laufzeit (derselbe Zugriff, den der Haken nimmt) mit einem Store auf dem
        // Fake-Pool füllen; die Zeilen-Auswertung ist die echte `Store::list_control_events`.
        let pool = Arc::new(FakeEventPool { seen: Mutex::new(Vec::new()) });
        let codec: Arc<dyn PackCodec> = Arc::new(BrotliQ6);
        let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(|| 0);
        let store = Store::new(pool.clone(), codec, true, now, 45.0);
        let rt = dvhub_store::service::shared(&ctx);
        assert!(rt.store.set(Arc::new(store)).is_ok(), "Store-Slot ist frei");
        wire_globals(&ctx);
        let bearer = format!("Bearer {TOKEN}");
        let auth: &[(&str, &str)] = &[("authorization", bearer.as_str())];
        let seen = || pool.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();

        // GET /api/log/dv-signals: Zeile aus dem Store, ohne Filter – nur das Limit als Parameter ($1).
        let (s, b) = cj(&app, Method::GET, "/api/log/dv-signals", None, auth).await;
        assert_eq!(s, StatusCode::OK, "dv-signals: {b}");
        assert_eq!(b["ok"], json!(true), "{b}");
        assert_eq!(b["total"], json!(1), "{b}");
        assert_eq!(b["rows"][0]["event"], json!("dv_signal"), "{b}");
        assert_eq!(b["rows"][0]["target"], json!("gridSetpointW"), "{b}");
        assert_eq!(b["rows"][0]["value"], json!(500), "{b}");
        assert_eq!(b["rows"][0]["ts"], json!("2026-12-10T10:00:00.000Z"), "{b}");
        assert_eq!(b["rows"][0]["meta"], json!({ "ack": true }), "{b}");
        let got = seen();
        assert!(got.contains(&vec![json!(200)]), "Parameter ohne Filter: {got:?}");

        // Mit `type`-Filter: der Ereignistyp geht als erster Parameter ($1) durch, das Limit als zweiter ($2).
        let (s, b) = cj(&app, Method::GET, "/api/log/dv-signals?type=dv_signal&limit=5", None, auth).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let got = seen();
        assert!(got.contains(&vec![json!("dv_signal"), json!(5)]), "Parameter mit Filter: {got:?}");

        // Globale Haken zurücksetzen (prozessweit), damit andere Tests der Binary-Crate unberührt bleiben.
        dvhub_api::hooks::set_service_hooks(Arc::new(dvhub_api::hooks::NoServices));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Verdrahtung über den echten Start (`serve`: `build_ctx`, `package_services`, `build_router`, `wire_globals`) und
/// echte Routen – nicht gegen Attrappen-Haken. Sie belegt, dass die Handy-App-, MQTT- und Integrationsrouten
/// im laufenden Dienst auf Dienste treffen und nicht auf die „Dienst fehlt“-Vorgaben (Befund der Nachprüfung 13.12.).
#[cfg(test)]
mod start_tests {
    use super::haken_mqtt_tests::HOOK_LOCK;
    use super::*;
    use crate::serve::{ServeOpts, build_ctx, build_router, package_services};
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use dvhub_core::Service;
    use http::{Method, StatusCode};
    use http_body_util::BodyExt;
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::MutexGuard;
    use tower::ServiceExt;

    const TOKEN: &str = "Xy7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Wq";

    struct Pro;
    impl dvhub_core::ports::LicenseView for Pro {
        fn status(&self) -> dvhub_core::ports::LicenseStatus {
            dvhub_core::ports::LicenseStatus { pro: true, ..Default::default() }
        }
        fn on_pro_active_change(&self, _cb: dvhub_core::ports::ProActiveListener) {}
    }

    struct Start {
        ctx: Ctx,
        app: axum::Router,
        dir: PathBuf,
        svcs: Vec<Arc<dyn Service>>,
    }

    impl Start {
        async fn cj(&self, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
            let mut req = http::Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "127.0.0.1:8080")
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(body.map_or(Body::empty(), |v| Body::from(v.to_string())))
                .expect("req");
            req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:4000".parse().expect("peer")));
            let r = self.app.clone().oneshot(req).await.expect("antwort");
            let (p, b) = r.into_parts();
            let text = String::from_utf8_lossy(&b.collect().await.expect("body").to_bytes()).into_owned();
            (p.status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
        }
        async fn stop(self) {
            for s in self.svcs.iter().rev() {
                s.stop().await;
            }
            dvhub_api::hooks::set_service_hooks(Arc::new(dvhub_api::hooks::NoServices));
            dvhub_mobile::app_services::set_app_services(None);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Wie `dvhub serve`: Kontext, Verdrahtung, Router, dazu die genannten Dienste gestartet.
    async fn boot(name: &str, mut cfg: Value, start: &[&str]) -> Start {
        let dir = std::env::temp_dir().join(format!("dvhub-start-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tmp");
        cfg["apiToken"] = json!(TOKEN);
        cfg["telemetry"] = json!({ "enabled": false });
        cfg["victron"] = json!({ "host": "127.0.0.1", "port": 1, "unitId": 100 });
        let path = dir.join("config.json");
        std::fs::write(&path, cfg.to_string()).expect("config");
        let her = dir.join("hersteller");
        std::fs::create_dir_all(&her).expect("hersteller");
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
        std::fs::copy(src, her.join("victron.json")).expect("victron.json");
        let opts =
            ServeOpts { config: path, public_dir: dir.clone(), profiles_dir: dir.join("hersteller"), listen: None, echtes_tor: true };
        let mut ctx = build_ctx(&opts).expect("ctx");
        ctx.license = Arc::new(Pro);
        wire_globals(&ctx);
        let (router, _, _) = build_router(&ctx, dvhub_api::authorizer()).expect("router");
        let app = dvhub_api::server::wrap(router, ctx.clone(), None);
        let svcs = package_services(&ctx);
        for n in start {
            let s = svcs.iter().find(|s| s.name() == *n).unwrap_or_else(|| panic!("Dienst {n} fehlt")).clone();
            s.start(ctx.clone()).await.unwrap_or_else(|e| panic!("Dienst {n}: {e}"));
        }
        Start { ctx, app, dir, svcs }
    }

    fn halt_tick() -> dvhub_record::write::Tick {
        dvhub_record::write::Tick { loop_: dvhub_record::write::Loop::Event, seq: 1 }
    }

    /// Befund 1: Handy-App-Routen für Geräteschalten und Wallbox-Modus gaben 503, weil `AppFassade` weder
    /// `devices`/`device_output` noch `wallbox_set_mode` umsetzte; HA-Discovery zählte nur die festen Entitäten.
    #[tokio::test]
    // Die prozessweiten Haken-Slots verlangen, dass der Guard über die Await-Punkte lebt (siehe haken_dienste_tests).
    #[allow(clippy::await_holding_lock)]
    async fn app_routen_geraete_und_wallbox_durch_den_start() {
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        geraete_und_wallbox_pruefen(&g).await;
    }

    async fn geraete_und_wallbox_pruefen(_g: &MutexGuard<'_, ()>) {
        let sched = json!({ "schedulable": true, "id": "wama", "name": "Waschmaschine", "kind": "deferrable",
            "endpoint": { "type": "mqtt_expose" }, "plan": { "energyWh": 500, "durationH": 1 } });
        let st = boot("geraete", json!({ "devices": [sched] }), &["wallbox", "devices"]).await;

        // HA-Discovery-Zählung: die planbare Gerät kommt über `scheduled_devices` dazu.
        let basis = dvhub_mobile::ha_discovery::entity_count(&[], &[]);
        let (s, b) = st.cj(Method::GET, "/api/integrations/homeassistant", None).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert!(b["entityCount"].as_u64().unwrap_or(0) > basis as u64, "Geplantes Gerät fehlt in der Zählung: {b}");

        // Geräte schalten: der Dienst läuft (vorher 503 `device_service_unavailable`), das Gerät ist unbekannt.
        let (s, b) = st.cj(Method::POST, "/api/family/device-output", Some(json!({ "id": "nope", "on": true }))).await;
        assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("device_not_found_or_not_switchable")), "{b}");
        // Kennung fehlt: erst Dienst (503), dann Kennung (400) – mit Dienst also 400.
        let (s, b) = st.cj(Method::POST, "/api/family/device-output", Some(json!({ "on": true }))).await;
        assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("device_id_required")), "{b}");

        // Wallbox-Modus: Hauptwallbox läuft (vorher 503 `wallbox not available`); der Moduswechsel geht durch die
        // EOS-Brücke, die kurz nach dem Start die §14a-Grenzen noch nicht kennt (Node: 409 `limits_unknown`).
        let (s, b) = st.cj(Method::POST, "/api/family/evcc/mode", Some(json!({ "mode": "pv", "loadpoint": 1 }))).await;
        assert_eq!((s, b["error"].clone()), (StatusCode::CONFLICT, json!("limits_unknown")), "{b}");

        // Not-Halt: beide Schreibwege melden 409 `emergency_stop_active` und schalten nichts.
        let rep = st.ctx.gate.enter_halt("test", halt_tick()).await;
        assert!(!rep.already_halted);
        let (s, b) = st.cj(Method::POST, "/api/family/device-output", Some(json!({ "id": "nope", "on": true }))).await;
        assert_eq!((s, b["error"].clone()), (StatusCode::CONFLICT, json!("emergency_stop_active")), "{b}");
        let (s, b) = st.cj(Method::POST, "/api/family/evcc/mode", Some(json!({ "mode": "pv", "loadpoint": 1 }))).await;
        assert_eq!((s, b["error"].clone()), (StatusCode::CONFLICT, json!("emergency_stop_active")), "{b}");
        st.stop().await;
    }

    /// Befund 2: ohne `pickup` im Haken zeigte `/api/integration/*` immer `gate_error`. Jetzt urteilt das Tor wie Node:
    /// offen = Werte, Not-Halt/Lese-Modus = „keine Vorgabe“ samt Grund, DV-Signal und `scheduleActive` mit.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn integration_abholsenke_durch_den_start() {
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        abholsenke_pruefen(&g).await;
    }

    async fn abholsenke_pruefen(_g: &MutexGuard<'_, ()>) {
        let st = boot("pickup", json!({}), &[]).await;
        let w = st.ctx.state.writer(Slice::Schedule).expect("Scheibe");
        w.set(json!({ "active": { "gridSetpointW": { "value": 120, "source": "rule:r1", "at": 1_796_731_100_000_i64 } }, "rules": [] }));

        // Offen: Wert, keine Sperrmarke, DV-Signal 1.
        let (s, b) = st.cj(Method::GET, "/api/integration/home-assistant", None).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert!(b.get("dvhub_control_suspended").is_none(), "offen, nicht gate_error: {b}");
        assert_eq!(b["dvhub_control_grid_setpoint_w"], json!(120), "{b}");
        assert_eq!(b["dvControlValue"], json!(1), "{b}");
        assert_eq!(b["scheduleActive"]["gridSetpointW"]["value"], json!(120), "{b}");
        assert_eq!(b["dvhub_control_grid_limit_active"], json!(false), "{b}");

        // Lese-Modus: keine Vorgabe, Grund read_only.
        st.ctx.gate.force_read_only();
        let (_, b) = st.cj(Method::GET, "/api/integration/home-assistant", None).await;
        assert_eq!(b["dvhub_control_suspended"], json!("read_only"), "{b}");
        assert_eq!(b["dvhub_control_grid_setpoint_w"], Value::Null, "{b}");
        assert_eq!(b["dvControlValue"], Value::Null, "{b}");
        assert_eq!(b["scheduleActive"]["gridSetpointW"], Value::Null, "{b}");
        st.stop().await;

        // Not-Halt: Grund not_halt (Reihenfolge der Vorprüfungen: erst Not-Halt).
        let st = boot("pickup-halt", json!({}), &[]).await;
        st.ctx.gate.enter_halt("test", halt_tick()).await;
        let (_, b) = st.cj(Method::GET, "/api/integration/home-assistant", None).await;
        assert_eq!(b["dvhub_control_suspended"], json!("not_halt"), "{b}");
        assert_eq!(b["dvControlValue"], Value::Null, "{b}");
        st.stop().await;
    }

    /// Schreibfreigabe zu: Node `control.blockedBy === 'release' && cfg.writeSafety.ok === false` → `config_unsafe`, egal ob das
    /// Herstellerprofil kaputt (`manufacturer_profile_error`) oder die Einrichtung unvollständig ist; die Netzgrenzen
    /// und das DV-Signal haben immer offene Freigabe (`not_released` kommt für `control` nie vor, weil das Tor nur bei
    /// `writeSafety.ok === false` schließt). Lese-Modus und Not-Halt gehen der Freigabe vor.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn integration_abholsenke_freigabe_zu() {
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        freigabe_zu_pruefen(&g).await;
    }

    async fn freigabe_zu_pruefen(_g: &MutexGuard<'_, ()>) {
        let st = boot("pickup-release", json!({}), &[]).await;
        let w = st.ctx.state.writer(Slice::Schedule).expect("Scheibe");
        w.set(json!({ "active": { "gridSetpointW": { "value": 120, "source": "rule:r1", "at": 1_796_731_100_000_i64 } }, "rules": [] }));
        let set_safety = |ws: Value| {
            let mut l = (*st.ctx.config.current()).clone();
            l.effective_config["writeSafety"] = ws;
            st.ctx.config.publish(l);
        };
        for ws in [json!({ "ok": false, "reason": "manufacturer_profile_error" }), json!({ "ok": false, "reason": "config_incomplete" })] {
            set_safety(ws.clone());
            let (_, b) = st.cj(Method::GET, "/api/integration/home-assistant", None).await;
            assert_eq!(b["dvhub_control_suspended"], json!("config_unsafe"), "{ws}: {b}");
            assert_eq!(b["dvhub_control_grid_setpoint_w"], Value::Null, "{ws}: keine Vorgabe: {b}");
            assert_eq!(b["scheduleActive"]["gridSetpointW"], Value::Null, "{ws}: {b}");
            // Netzgrenzen und DV-Signal bleiben offen (Freigabe `open`).
            assert_eq!(b["dvControlValue"], json!(1), "{ws}: {b}");
            assert!(b.get("dvhub_grid_limit_suspended").is_none(), "{ws}: {b}");
        }
        // Gegenrichtung: Freigabe wieder offen, der Wert kommt zurück.
        set_safety(json!({ "ok": true }));
        let (_, b) = st.cj(Method::GET, "/api/integration/home-assistant", None).await;
        assert!(b.get("dvhub_control_suspended").is_none(), "{b}");
        assert_eq!(b["dvhub_control_grid_setpoint_w"], json!(120), "{b}");
        // Lese-Modus geht vor: Grund `read_only`, auch bei zugeklappter Freigabe.
        set_safety(json!({ "ok": false, "reason": "manufacturer_profile_error" }));
        st.ctx.gate.force_read_only();
        let (_, b) = st.cj(Method::GET, "/api/integration/home-assistant", None).await;
        assert_eq!(b["dvhub_control_suspended"], json!("read_only"), "{b}");
        assert_eq!(b["dvControlValue"], Value::Null, "{b}");
        st.stop().await;
    }

    /// Befund 3: die „leeren“ Lookups der Integrationsseite – Wallbox-Livezustand (`charger`), EEBUS-Status,
    /// HA-Neuabgleich, VPN-Umleitung, §14a-Zusammenfassung, Topic-Zähler und die evcc-Zusatzfelder – kommen aus den
    /// laufenden Diensten.
    struct FakeEebus;
    #[async_trait]
    impl dvhub_core::ports::EebusPort for FakeEebus {
        fn limits(&self) -> dvhub_core::ports::EebusLimits {
            Default::default()
        }
        fn devices(&self) -> Vec<dvhub_core::ports::EebusDevice> {
            Vec::new()
        }
        async fn set_device_limit(&self, _ski: &str, _w: Option<f64>) -> dvhub_core::ports::PortResult<()> {
            Ok(())
        }
        fn status(&self) -> Value {
            json!({ "enabled": true, "status": "running", "trusted": [] })
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn integrationsseite_lookups_durch_den_start() {
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        lookups_pruefen(&g).await;
    }

    async fn lookups_pruefen(_g: &MutexGuard<'_, ()>) {
        let cfg = json!({ "wallbox": { "type": "goe", "goe": { "url": "http://127.0.0.1:1" } } });
        let st = boot("lookups", cfg, &["mqttHub", "vpn", "paragraph14a", "wallbox", "devices"]).await;
        st.ctx.ports.eebus.install(Arc::new(FakeEebus));
        dvhub_mobile::mqtt_output::publish_once(&st.ctx);
        // Die Box-Abfrage läuft beim Start einmal sofort; ihr Rohstand (auch ein Fehler) erscheint als `charger`.
        let mut b = Value::Null;
        for _ in 0..100 {
            b = st.cj(Method::GET, "/api/integrations/status", None).await.1;
            if !b["evcc"]["charger"].is_null() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(b["evcc"]["charger"]["reachable"], json!(false), "charger: {b}");
        assert!(b["evcc"]["charger"]["lastError"].is_string(), "lastError der Box: {b}");
        assert_eq!(b["eebus"]["enabled"], json!(true), "eebus.status: {b}");
        assert_eq!(b["p14a"]["available"], json!(true), "p14a.summary: {b}");
        assert!(b["homeAssistant"]["topicsPublished"].as_u64().unwrap_or(0) > 0, "topicCount: {b}");

        let (_, b) = st.cj(Method::GET, "/api/integrations/homeassistant", None).await;
        assert_eq!(b["canResync"], json!(true), "mqtt.canResync: {b}");

        // VPN-Umleitung (`dv_modbus.redirect`): der Manager läuft, die Umleitung ist ein Objekt statt `null`.
        let (_, b) = st.cj(Method::GET, "/api/integrations/dataflow", None).await;
        fn find_kind(v: &Value, kind: &str) -> Option<Value> {
            match v {
                Value::Object(m) if m.get("kind") == Some(&json!(kind)) => Some(v.clone()),
                Value::Object(m) => m.values().find_map(|x| find_kind(x, kind)),
                Value::Array(a) => a.iter().find_map(|x| find_kind(x, kind)),
                _ => None,
            }
        }
        let dv = find_kind(&b, "dv_modbus").unwrap_or(Value::Null);
        assert!(dv["redirect"].is_object(), "vpn.modbusRedirect: {dv}");

        // evcc-Zusatzfelder: Abfahrt, Ladestand bei Ankunft, Fahrzeugquellen, OCPP und Livezustand der Box.
        let (s, b) = st.cj(Method::GET, "/api/integrations/evcc", None).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let d = &b["eos"]["departure"];
        assert!(d["resolved"].is_object(), "resolved: {d}");
        assert!(d["arrival"].is_object(), "arrival: {d}");
        assert!(d["weeklyDepartures"].is_array(), "weeklyDepartures: {d}");
        assert_eq!(d["vehicleSources"]["http"]["configured"], json!(false), "{d}");
        assert!(b["wallbox"]["ocpp"]["chargePoints"].is_array(), "{b}");
        st.stop().await;
    }

    /// Befund 4: Abfahrts-Patch der EOS-Einstellungen (`ev.parseDeparturePatch`) – ohne Haken 503
    /// `ev_departure_unavailable`, mit Haken wertet `dvhub-ev` die Eingabe.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn evcc_abfahrt_wird_geprueft() {
        let g = HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        abfahrt_pruefen(&g).await;
    }

    async fn abfahrt_pruefen(_g: &MutexGuard<'_, ()>) {
        let st = boot("abfahrt", json!({}), &[]).await;
        let (s, b) = st.cj(Method::POST, "/api/integrations/evcc", Some(json!({ "eos": { "departure": { "time": "25:99" } } }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "ungültige Uhrzeit wird abgelehnt, nicht 503: {b}");
        assert_ne!(b["error"], json!("ev_departure_unavailable"), "{b}");
        st.stop().await;
    }
}

//! Verdrahtung der Geräte- und Fahrzeug-Seite am `Ctx` (Node `server.js` @84694cce: `createDeviceService` +
//! `start()`, `createMypvRegulator` + 1-s-Takt, `createVehicleEvcc` + 60-s-Takt mit erstem Takt nach 20 s,
//! `createVehiclePull` + 15-s-Takt, `createVehicleMqtt`, `createTeslamateSubscriber` + Schnappschuss-Takt).
//!
//! Der Dienst [`DevicesService`] baut alles, startet die Takte, setzt `ctx.ports.vehicle_view` ein (`dvhub-ev`),
//! `ctx.ports.heater_halt` auf den my-PV-Regler (`dvhub-kern`/`dvhub-grid`) und `ctx.ports.device_service` auf den laufenden
//! [`DeviceService`] (`dvhub-optimizer`, EOS-Geräte-Brücke; A-P09-26) und beantwortet Routen und andere Pakete über den Bus
//! ([`BUS_TARGET`]). Netzanschluss-Deckel je Heizstab aus `ctx.ports.grid`
//! (`cap_w("heater:<id>")`).
//!
//! Nicht verdrahtet, weil der Kern keinen Port hat: TeslaMate-Werte in die Zeitreihen
//! (`historiseField`), Status der EOS-Geräte-Brücke (`/api/devices/schedulable` → `bridge`).

use async_trait::async_trait;
use dvhub_core::events::Severity;
use dvhub_core::{Ctx, Service};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::device_mypv::CtxMypvClient;
use crate::device_mypv::MypvClient;
use crate::device_mypv_regulator::{MypvEnv, MypvRegulator};
use crate::devices::{CtxShellyHttp, DeviceDeps, DeviceService, PERSIST_INTERVAL_MS};
use crate::teslamate::TeslaMate;
use crate::vehicle_evcc::{ProcessRunner, TICK_MS as EVCC_TICK_MS, VehicleEvcc};
use crate::vehicle_mqtt::VehicleMqtt;
use crate::vehicle_pull::{CtxFetch, VehiclePull};
use crate::wallbox_hub::{WallboxHub, WallboxService};

/// Bus-Ziel der Geräte-/Fahrzeug-Seite.
pub const BUS_TARGET: &str = "devices";
/// Node `services/vehicle-pull` `TICK_MS`.
pub const VEHICLE_PULL_TICK_MS: u64 = 15_000;
/// Node `vehicleEvcc.start()`: erster Takt nach 20 s.
pub const VEHICLE_EVCC_FIRST_TICK_MS: u64 = 20_000;
/// Node `mypvRegulator.start()`: Takt 1 s.
pub const MYPV_TICK_MS: u64 = 1000;

type CfgFn = Arc<dyn Fn() -> Value + Send + Sync>;
type HubGetter = Arc<dyn Fn() -> Option<Arc<WallboxHub>> + Send + Sync>;

/// Node `liveFromState()` aus dem Live-Schnappschuss (`dvhub-read`-Reihen `grid_export_w`, `grid_import_w`,
/// `battery_discharge_w`, `battery_power_w`, `battery_soc_pct`; Alter monoton aus `grid_total_w`, A26).
/// `meter_failed` = Node `state.meter.ok === false` (letzte Zähler-Abfrage gescheitert): dann gilt kein Messwert als
/// aktuell (`dataAgeMs: null`, „Keine aktuellen Messwerte der Anlage“), auch wenn der letzte Netzwert noch frisch ist.
pub fn live_from_snapshot(snap: &dvhub_types::telemetry::LiveSnapshot, now_mono: Instant, meter_failed: bool) -> Value {
    let v = |k: &str| snap.value(k).filter(|x| x.is_finite());
    let bp = v("battery_power_w").unwrap_or(0.0);
    let discharge = v("battery_discharge_w").filter(|x| *x != 0.0).unwrap_or(if bp < 0.0 { -bp } else { 0.0 });
    let age = snap
        .values
        .get("grid_total_w")
        .filter(|s| s.value.is_some_and(f64::is_finite))
        .map(|s| now_mono.saturating_duration_since(s.mono).as_millis() as f64)
        .filter(|_| !meter_failed);
    json!({
        "exportW": v("grid_export_w").unwrap_or(0.0),
        "importW": v("grid_import_w").unwrap_or(0.0),
        "dischargeW": discharge,
        "socPct": v("battery_soc_pct"),
        "dataAgeMs": age,
    })
}

/// Node `resolveEvPlugged(ctx)` (`ev-soc.js`): Hauptwallbox, sonst MQTT-Topic, sonst HTTP/Home Assistant.
pub fn resolve_ev_plugged(main: Option<Value>, mqtt: &Value, pull: [Value; 2]) -> Option<bool> {
    if let Some(w) = main
        && w.get("available") == Some(&Value::Bool(true))
        && let Some(Value::Bool(c)) = w.get("connected")
    {
        return Some(*c);
    }
    if let Some(Value::Bool(p)) = mqtt.get("plugged") {
        return Some(*p);
    }
    for s in pull {
        if let Some(Value::Bool(p)) = s.get("plugged") {
            return Some(*p);
        }
    }
    None
}

/// Node-Abhängigkeiten des my-PV-Reglers am `Ctx`.
struct CtxMypvEnv {
    ctx: Ctx,
    cfg: CfgFn,
    hub: HubGetter,
    base: Instant,
}

impl MypvEnv for CtxMypvEnv {
    fn cfg(&self) -> Value {
        (self.cfg)()
    }
    fn live(&self) -> Value {
        let meter = self.ctx.state.get(dvhub_core::state::Slice::Meter);
        let failed = meter.get("ok") == Some(&Value::Bool(false));
        live_from_snapshot(&self.ctx.ports.telemetry.get().snapshot(), self.ctx.clock.mono(), failed)
    }
    /// Node `state.ctrl.discretionaryWritesPaused` – eine Quelle: das Tor (A-P08-5).
    fn paused(&self) -> bool {
        self.ctx.gate.is_halted()
    }
    fn read_only(&self) -> bool {
        self.ctx.gate.is_read_only()
    }
    /// Node `getCharger`: `ctx.mainWallbox.state()` → `{connected, charging, carState}`, wenn verfügbar.
    fn charger(&self) -> Option<Value> {
        let w = (self.hub)()?.main.state();
        (w.get("available") == Some(&Value::Bool(true))).then(|| {
            json!({"connected": w.get("connected") == Some(&Value::Bool(true)), "charging": w.get("charging") == Some(&Value::Bool(true)), "carState": w.get("carState").cloned().unwrap_or(Value::Null)})
        })
    }
    /// Node `ctx.gridConnection?.capW?.('heater:<id>') ?? null` über `ctx.ports.grid` (`dvhub-grid` setzt ein).
    fn cap_w(&self, id: &str) -> Option<f64> {
        self.ctx.ports.grid.get().cap_w(&format!("heater:{id}"))
    }
    fn now_ms(&self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn mono_ms(&self) -> f64 {
        self.ctx.clock.mono().saturating_duration_since(self.base).as_millis() as f64
    }
    fn log(&self, event: &str, data: Value, warn: bool) {
        self.ctx.events.push(event, data, if warn { Severity::Warn } else { Severity::Info });
    }
    fn client(&self, id: &str, endpoint: &Value) -> Arc<dyn MypvClient> {
        Arc::new(CtxMypvClient::new(self.ctx.clone(), id, endpoint))
    }
}

/// Fahrzeug- und Wallbox-Quellen der E-Auto-Planung (Port `vehicle_view`): Node `ctx.teslamateService`,
/// `ctx.mainWallbox`, `ctx.evccIntegration`, `ctx.vehicleEvcc`, `ctx.vehicleMqtt`, `ctx.vehiclePull`, `ctx.chargerStatus`.
/// Wallbox-Teile nur, solange der Dienst `wallbox` läuft (sonst `None` wie Node ohne Dienst).
pub struct HubVehicleView {
    pub hub: Arc<DevicesHub>,
    pub ctx: Ctx,
}

impl HubVehicleView {
    /// Gemessene Ladeleistung an den Ladepunkten der geplanten Autos, auch 0 W; `None` ohne frischen Messwert.
    pub fn planned_wallbox_w(&self, cfg: &Value) -> Option<f64> {
        use crate::evcc_integration::EvccApi;
        let wb = (self.hub.wallbox)()?;
        let direct = wb.main.is_direct();
        let status = wb.evcc.status();
        // evcc stempelt mit der Systemuhr; Frist wie beim Netzanschluss-Wächter.
        let age = dvhub_types::Clock::now_ms(&dvhub_types::SystemClock) - status.get("lastPolledAt").and_then(Value::as_i64).unwrap_or(0);
        let evcc_ok = status.get("lastError").is_none_or(Value::is_null) && (0..=90_000).contains(&age);
        let at_loadpoint = |lp: i64| {
            let l = status.get("loadpoints").and_then(Value::as_array)?.iter().find(|l| l.get("id").and_then(Value::as_i64) == Some(lp))?;
            l.get("chargePowerW").and_then(Value::as_f64).filter(|_| evcc_ok)
        };
        let first = if direct {
            wb.charger_status.fresh().and_then(|c| c.get("powerW").and_then(Value::as_f64))
        } else {
            let lp = cfg.pointer("/optimizer/evEvccLoadpoint").and_then(Value::as_i64).filter(|l| *l >= 1).unwrap_or(1);
            at_loadpoint(lp)
        };
        // Weitere Autos hängen immer an evcc; ihre Kennung ist `ev2<Ladepunkt>`.
        let extra = self.ctx.ports.ev_plan.get().extra_car_ids(cfg);
        let extra = extra.iter().filter_map(|id| id.strip_prefix("ev2")?.parse().ok()).filter_map(at_loadpoint);
        let sum = first.into_iter().chain(extra).filter(|w| w.is_finite() && *w >= 0.0).reduce(|a, b| a + b);
        // Fehlt der Messwert des ersten Autos, belegen 0 W an den anderen Ladepunkten nicht, dass keins lädt.
        sum.filter(|w| *w > 0.0 || first.is_some())
    }
}

impl dvhub_core::ports::VehicleView for HubVehicleView {
    /// Hauslast ohne die Lasten, die DVhub selbst plant (A-P13-49): das E-Auto (Messwert der Wallbox, sonst TeslaMate) nur
    /// mit E-Auto-Planung, dazu geplante Geräte und Heizstäbe. Alles andere bleibt Hauslast, sonst fehlte es im Plan.
    fn managed_load(&self, load_w: Option<f64>) -> Option<Value> {
        let cfg = self.ctx.config.effective();
        let sep = cfg.get("loadSeparation");
        let now = self.ctx.clock.now_ms() as f64;
        let ev = crate::managed_load::plans_ev(&cfg);
        let ids = crate::managed_load::planned_device_ids(&cfg);
        let measured: Vec<Value> = if ids.is_empty() {
            Vec::new()
        } else {
            self.hub.devices.devices().into_iter().chain(self.hub.mypv.measured_devices()).collect()
        };
        let mut devices = Vec::new();
        for (i, id) in ids.iter().enumerate().flat_map(|(i, g)| g.iter().map(move |id| (i, id))) {
            for d in measured.iter().filter(|d| d.get("id").and_then(Value::as_str) == Some(id)) {
                let mut d = d.clone();
                d["managed"] = json!(true);
                d["plannedAs"] = json!(i);
                devices.push(d);
            }
        }
        let mut input = json!({
            "loadW": load_w.map_or(Value::Null, dvhub_config::js::num),
            "tesla": if ev { self.hub.teslamate.state() } else { Value::Null },
            "teslaUpdatedAt": self.hub.teslamate.field_updated_at(),
            "devices": devices,
            "nowMs": dvhub_config::js::num(now),
        });
        for k in ["freshnessSeconds", "homeGeofence"] {
            if let Some(v) = sep.and_then(|s| s.get(k)).filter(|v| !v.is_null()) {
                input[k] = v.clone();
            }
        }
        let tm = Arc::clone(&self.hub.teslamate);
        let age = move |k: &str| tm.mono_age(k);
        let wallbox_w = if ev { self.planned_wallbox_w(&cfg) } else { None };
        let r = crate::managed_load::separate_load(&input, now, Some(&age), wallbox_w);
        if !ev {
            return Some(r);
        }
        let ev_w = r.get("evW").and_then(Value::as_f64).unwrap_or(0.0);
        let mut outside = self.hub.ev_outside.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !outside.check(load_w, ev_w, self.ctx.clock.now_ms(), self.ctx.clock.mono()) || ev_w <= 0.0 {
            return Some(r);
        }
        // Die Wallbox hängt nachweislich nicht im Hausverbrauch: nur die geplanten Geräte abziehen.
        input["tesla"] = Value::Null;
        Some(crate::managed_load::separate_load(&input, now, None, None))
    }
    fn teslamate_state(&self) -> Option<Value> {
        Some(self.hub.teslamate.state())
    }
    fn teslamate_field_updated_at(&self) -> Option<Value> {
        Some(self.hub.teslamate.field_updated_at())
    }
    fn teslamate_last_update_at(&self) -> Value {
        self.hub.teslamate.last_update_at().map_or(Value::Null, dvhub_config::js::num)
    }
    fn main_wallbox_state(&self) -> Option<Value> {
        Some((self.hub.wallbox)()?.main.state())
    }
    fn main_wallbox_is_direct(&self) -> bool {
        (self.hub.wallbox)().is_some_and(|w| w.main.is_direct())
    }
    fn main_wallbox_label(&self) -> Value {
        (self.hub.wallbox)().map_or(Value::Null, |w| w.main.label())
    }
    fn evcc_loadpoints(&self) -> Option<Value> {
        use crate::evcc_integration::EvccApi;
        Some(Value::Array((self.hub.wallbox)()?.evcc.loadpoints()))
    }
    fn evcc_status(&self) -> Option<Value> {
        use crate::evcc_integration::EvccApi;
        Some((self.hub.wallbox)()?.evcc.status())
    }
    fn vehicle_evcc_state(&self) -> Option<Value> {
        Some(self.hub.vehicle_evcc.state())
    }
    fn vehicle_mqtt_state(&self) -> Option<Value> {
        Some(self.hub.vehicle_mqtt.state())
    }
    fn vehicle_pull_state(&self, kind: &str) -> Option<Value> {
        Some(self.hub.vehicle_pull.state(kind))
    }
    fn charger_fresh(&self) -> Option<Value> {
        (self.hub.wallbox)()?.charger_status.fresh()
    }
    fn charger_raw(&self) -> Option<Value> {
        Some((self.hub.wallbox)()?.charger_status.raw())
    }
    fn main_wallbox_loadpoints(&self) -> Option<Vec<Value>> {
        Some((self.hub.wallbox)()?.main.loadpoints())
    }
}

/// `ctx.ports.heater_halt` (ruft `dvhub-kern` im Not-Halt und `dvhub-grid`/Netzanschluss-Wächter): der my-PV-Regler
/// für den Netzanschluss-Wächter (`status()` liefert immer `Some` in Node-Form `{<id>: {powerW, setpointW}}`, damit
/// Heizstäbe Geräte des Wächters mit Deckel `heater:<id>` sind) und den Not-Halt (je Heizstab ein Rücknahme-Lauf
/// `halt_release::run_once(ctx, "mypv-<id>", …)` mit 0-W-Write — der Port trägt die Läufe selbst).
pub struct HubHeaterHalt {
    ctx: Ctx,
    mypv: Arc<MypvRegulator>,
}

#[async_trait]
impl dvhub_core::ports::HeaterHalt for HubHeaterHalt {
    /// Der Port ist nur eingesetzt, weil der Regler läuft — daher immer `Some`, auch vor dem ersten Takt (`{}`).
    fn status(&self) -> Option<Value> {
        Some(self.mypv.heater_halt_status())
    }
    async fn emergency_stop(&self) -> Value {
        self.mypv.emergency_stop_released(&self.ctx).await
    }
    async fn emergency_stop_retry(&self) -> Value {
        self.mypv.emergency_stop_again(&self.ctx).await
    }
}

/// Prozessweiter Zugriff auf den laufenden Hub (gesetzt in `DevicesService::start`), damit `serve` die
/// Datenspende-Quellen (Geräteliste, Hauptwallbox) ohne eigenen Port lesen kann.
static CURRENT_HUB: std::sync::RwLock<Option<Arc<DevicesHub>>> = std::sync::RwLock::new(None);

/// Sicht des laufenden Hubs wie [`DevicesHub::support_view`]; ohne gestarteten Dienst `None`.
pub fn current_support_view() -> Option<Value> {
    CURRENT_HUB.read().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().map(|h| h.support_view())
}

/// Zugriff der EOS-Geräte-Brücke (`dvhub-optimizer`, `eos_device_bridge.rs` → `device_actuator::CtxActuatorIo`) auf den
/// laufenden [`DeviceService`] — wie Node den Aktor mit `deviceService` versieht (`server.js:2232–2237`
/// `createDeviceActuator({hub: mqttHub, deviceService, …})`, A-P09-26) — ohne eine zweite `DeviceService`-Instanz.
/// Nacheinanderstellung A-P09-26: ersetzt das frühere globale Static `CURRENT_DEVICE_SERVICE` — wie
/// `vehicle_view`/`heater_halt` steckt der Handle im Port-Slot `ctx.ports.device_service`, den
/// `DevicesService::start` installiert und `stop` wieder leert; die Brücke holt das Handle je Schaltvorgang
/// fresh per `.get()` (sie darf vor dem Geräte-Dienst starten, und nach dessen Stopp schaltet sie nicht
/// weiter über eine tote Referenz).
pub struct HubDeviceService {
    devices: Arc<DeviceService>,
}

#[async_trait]
impl dvhub_core::ports::DeviceServiceView for HubDeviceService {
    async fn set_device_output(&self, id: &str, on: bool) -> Option<Value> {
        Some(self.devices.set_device_output(id, on).await)
    }
    fn devices(&self) -> Option<Vec<Value>> {
        Some(self.devices.devices())
    }
}

/// Alle Geräte-/Fahrzeug-Bausteine.
pub struct DevicesHub {
    pub devices: Arc<DeviceService>,
    pub mypv: Arc<MypvRegulator>,
    pub vehicle_evcc: Arc<VehicleEvcc>,
    pub vehicle_pull: Arc<VehiclePull>,
    pub vehicle_mqtt: Arc<VehicleMqtt>,
    pub teslamate: Arc<TeslaMate>,
    wallbox: HubGetter,
    ev_outside: std::sync::Mutex<crate::managed_load::OutsideHouse>,
}

impl DevicesHub {
    pub fn new(ctx: &Ctx, wallbox: HubGetter) -> Arc<Self> {
        let c = ctx.config.clone();
        let cfg: CfgFn = Arc::new(move || c.current().effective_config.clone());
        let clock = Arc::clone(&ctx.clock);
        let now: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(move || clock.now_ms() as f64);
        let ev = ctx.events.clone();
        let log3: Arc<dyn Fn(&str, Value, bool) + Send + Sync> =
            Arc::new(move |e: &str, d: Value, w: bool| ev.push(e, d, if w { Severity::Warn } else { Severity::Info }));
        let (g1, g2) = (Arc::clone(&ctx.gate), Arc::clone(&ctx.gate));
        let devices = DeviceService::new(DeviceDeps {
            cfg: Arc::clone(&cfg),
            log: Arc::clone(&log3),
            now: Arc::clone(&now),
            http: Arc::new(CtxShellyHttp::new(ctx.clone())),
            // Der Hub kommt in der Phase `Transport` (`dvhub-read`) vor diesem Dienst (`Services`).
            hub: Some(ctx.ports.mqtt_hub.get()),
            read_only: Arc::new(move || g1.is_read_only()),
            halted: Arc::new(move || g2.is_halted()),
            db: ctx.db.clone(),
        });
        let mypv = MypvRegulator::new(Arc::new(CtxMypvEnv {
            ctx: ctx.clone(),
            cfg: Arc::clone(&cfg),
            hub: Arc::clone(&wallbox),
            base: ctx.clock.mono(),
        }));
        let hub_slot = ctx.ports.mqtt_hub.clone();
        let vehicle_mqtt = Arc::new(VehicleMqtt::new(Arc::clone(&cfg), Arc::new(move || hub_slot.get()), Arc::clone(&now)));
        let ev = ctx.events.clone();
        let vehicle_pull = Arc::new(VehiclePull::new(
            Arc::clone(&cfg),
            Arc::new(CtxFetch(ctx.clone())),
            Arc::clone(&now),
            Arc::new(move |e: &str, d: Value| ev.push(e, d, Severity::Info)),
        ));
        let (wb, vm, vp) = (Arc::clone(&wallbox), Arc::clone(&vehicle_mqtt), Arc::clone(&vehicle_pull));
        let plugged: Arc<dyn Fn() -> Option<bool> + Send + Sync> =
            Arc::new(move || resolve_ev_plugged(wb().map(|h| h.main.state()), &vm.state(), [vp.state("http"), vp.state("homeassistant")]));
        let vehicle_evcc = Arc::new(VehicleEvcc::new(
            Arc::clone(&cfg),
            Arc::new(ProcessRunner::new(ctx.clone(), &ctx.paths.data_dir, None)),
            Arc::clone(&now),
            plugged,
            Arc::clone(&log3),
        ));
        let clock = Arc::clone(&ctx.clock);
        let base = ctx.clock.mono();
        let teslamate = Arc::new(TeslaMate::new(
            Arc::clone(&cfg),
            Arc::clone(&now),
            Arc::new(move || clock.mono().saturating_duration_since(base).as_millis() as f64),
            // Node `historiseField` → `ctx.enqueueTelemetry(rows)`: fertige Zeilen über den Telemetrie-Port. Der Slot wird je Aufruf gelesen – der Telemetrie-Dienst setzt ihn evtl. später.
            Some({
                let sink = ctx.ports.telemetry_sink.clone();
                Arc::new(move |rows: Vec<Value>| sink.get().enqueue_rows(rows)) as crate::teslamate::Rows
            }),
        ));
        let ev_outside = std::sync::Mutex::new(crate::managed_load::OutsideHouse::load(
            ctx.paths.data_dir.join("wallbox-nicht-im-haus.json"),
            ctx.clock.now_ms(),
            ctx.clock.mono(),
        ));
        Arc::new(Self { devices, mypv, vehicle_evcc, vehicle_pull, vehicle_mqtt, teslamate, wallbox, ev_outside })
    }

    /// Support-Paket: synchrone Sicht auf die `getDevices()`-Liste und die Hauptwallbox
    /// (`direct`/`kind`/`label`/`loadpoints`, Node `ctx.mainWallbox`). Wallbox nur aus dem `hub`-Getter-Cache,
    /// ohne IO; kein Wallbox-Dienst → `"wallbox": null`. `kind`/`label` über die Typ-Tabelle (`wallbox_type`
    /// ⟹ unbkannt wird zu `evcc`, `WALLBOX_LABELS`, z. B. `keba` → `KEBA KeContact`).
    pub fn support_view(&self) -> Value {
        let wallbox = (self.wallbox)().map(|w| {
            let kind = w.main.kind();
            let lbl = w.main.label();
            json!({
                "direct": w.main.is_direct(),
                "kind": kind,
                "label": lbl.as_str().unwrap_or(kind.as_str()),
                "loadpoints": w.main.loadpoints(),
            })
        });
        json!({"devices": self.devices.devices(), "wallbox": wallbox})
    }

    /// Node `resolveEvPlugged(ctx)` für andere Pakete (Bus `ev_plugged`).
    pub fn ev_plugged(&self) -> Option<bool> {
        resolve_ev_plugged(
            (self.wallbox)().map(|h| h.main.state()),
            &self.vehicle_mqtt.state(),
            [self.vehicle_pull.state("http"), self.vehicle_pull.state("homeassistant")],
        )
    }
}

fn str_arg<'a>(p: &'a Value, k: &str) -> &'a str {
    p.get(k).and_then(Value::as_str).unwrap_or_default()
}

/// Befehle am Bus (Node `ctx.deviceService`, `ctx.mypvRegulator`, `ctx.vehicleEvcc`, `ctx.vehiclePull`,
/// `ctx.vehicleMqtt`, `ctx.teslamateService`).
pub async fn handle(hub: &DevicesHub, name: &str, p: &Value) -> Result<Value, dvhub_core::bus::CommandError> {
    Ok(match name {
        "list" => Value::Array(hub.devices.devices()),
        // `{history: [...]}` bzw. `{error}`; ohne Datenbank `{history: null}` (Route antwortet dann mit `[]`).
        "history" => match hub.devices.history(str_arg(p, "id")).await {
            None => json!({"history": null}),
            Some(Ok(rows)) => json!({"history": rows}),
            Some(Err(e)) => json!({"error": e}),
        },
        "set_output" => hub.devices.set_device_output(str_arg(p, "id"), p.get("on") == Some(&Value::Bool(true))).await,
        "mypv_status" => hub.mypv.status(),
        "heater_energy_today" => hub.mypv.heater_energy_today(),
        "vehicle_evcc_state" => hub.vehicle_evcc.state(),
        "vehicle_evcc_refresh" => {
            let r = hub.vehicle_evcc.refresh(match str_arg(p, "reason") {
                "" => "manual",
                r => r,
            });
            r.await
        }
        "vehicle_pull_state" => hub.vehicle_pull.state(str_arg(p, "kind")),
        "vehicle_mqtt_state" => hub.vehicle_mqtt.state(),
        "teslamate_state" => json!({"state": hub.teslamate.state(), "fieldUpdatedAt": hub.teslamate.field_updated_at()}),
        "ev_plugged" => hub.ev_plugged().map_or(Value::Null, Value::Bool),
        other => return Err(dvhub_core::bus::CommandError::UnknownCommand(other.to_string())),
    })
}

async fn every(
    sd: dvhub_core::service::ShutdownSignal,
    first: Duration,
    period: Duration,
    f: impl Fn() -> futures_util::future::BoxFuture<'static, ()>,
) {
    tokio::select! {
        () = sd.wait() => return,
        () = tokio::time::sleep(first) => {}
    }
    loop {
        f().await;
        tokio::select! {
            () = sd.wait() => break,
            () = tokio::time::sleep(period) => {}
        }
    }
}

/// TeslaMate `start()`: nur wenn `integrations.tesla.enabled`; Schema, Saat aus der Zeitreihe (30 Tage), Abo,
/// Schnappschuss-Takt (`snapshotIntervalSec` ‖ 300).
async fn start_teslamate(ctx: &Ctx, t: &Arc<TeslaMate>, tasks: &mut Vec<tokio::task::JoinHandle<()>>) {
    let cfg = ctx.config.effective();
    let tesla = cfg.pointer("/integrations/tesla").cloned().unwrap_or(Value::Null);
    if tesla.get("enabled").is_none_or(|e| !dvhub_config::js::truthy(Some(e))) {
        return;
    }
    if let Some(db) = &ctx.db
        && let Ok(conn) = db.conn().await
        && let Err(e) = conn.batch_execute(crate::teslamate::SCHEMA_SQL).await
    {
        ctx.events.push("teslamate_schema_error", json!({"error": e.to_string()}), Severity::Warn);
    }
    let q = ctx.ports.telemetry_query.get();
    if q.available() {
        let end = ctx.clock.now_ms() as f64;
        let start = end - 30.0 * 86_400_000.0;
        let keys: Vec<String> = crate::teslamate::CACHE_KEYS.iter().map(|k| crate::teslamate::series_key_for(k)).collect();
        match q
            .query_series(
                &keys,
                &dvhub_types::tz::iso_string(start).unwrap_or_default(),
                &dvhub_types::tz::iso_string(end).unwrap_or_default(),
                None,
                None,
            )
            .await
        {
            Ok(rows) => {
                t.seed(&rows);
            }
            Err(e) => ctx.events.push("teslamate_seed_error", json!({"error": e.to_string()}), Severity::Info),
        }
    }
    let topic = t.subscription_topic();
    let t2 = Arc::clone(t);
    ctx.ports.mqtt_hub.get().subscribe(&topic, Arc::new(move |wire: &str, payload: &[u8], _retain: bool| t2.handle_message(wire, payload)));
    let iv = dvhub_config::js::to_number(tesla.get("snapshotIntervalSec"));
    let iv = if iv.is_finite() && iv > 0.0 { iv } else { 300.0 };
    let (t3, db) = (Arc::clone(t), ctx.db.clone());
    let ev = ctx.events.clone();
    let period = Duration::from_millis((iv * 1000.0) as u64);
    tasks.push(tokio::spawn(every(ctx.shutdown.clone(), period, period, move || {
        let (t, db, ev) = (Arc::clone(&t3), db.clone(), ev.clone());
        Box::pin(async move {
            if let Some(db) = db
                && let Err(e) = crate::teslamate::persist_snapshot(&db, &t).await
            {
                ev.push(&format!("[TeslaMate] Snapshot timer error: {e}"), Value::Null, Severity::Info);
            }
        })
    })));
    let car = tesla.get("teslamateCarId").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(json!(1));
    ctx.events.push("teslamate_connected", json!({"carId": car, "topic": topic}), Severity::Info);
}

/// Dienst „devices“: Geräte-Dienst, my-PV-Regler, Fahrzeug-Quellen, TeslaMate.
pub struct DevicesService {
    wallbox: Arc<WallboxService>,
    hub: Mutex<Option<Arc<DevicesHub>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Der Slot `ctx.ports.device_service` (beim Start gefüllt), damit `stop` ihn wieder leert.
    device_service_slot: Mutex<Option<dvhub_core::Slot<dyn dvhub_core::ports::DeviceServiceView>>>,
}

impl DevicesService {
    pub fn new(wallbox: Arc<WallboxService>) -> Self {
        Self { wallbox, hub: Mutex::default(), tasks: Mutex::default(), device_service_slot: Mutex::default() }
    }
    pub fn hub(&self) -> Option<Arc<DevicesHub>> {
        lock(&self.hub).clone()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[async_trait]
impl Service for DevicesService {
    fn name(&self) -> &'static str {
        "devices"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let wb = Arc::clone(&self.wallbox);
        let hub = DevicesHub::new(&ctx, Arc::new(move || wb.hub()));
        *CURRENT_HUB.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&hub));
        ctx.ports
            .device_service
            .install(Arc::new(HubDeviceService { devices: Arc::clone(&hub.devices) }) as Arc<dyn dvhub_core::ports::DeviceServiceView>);
        *lock(&self.device_service_slot) = Some(ctx.ports.device_service.clone());
        ctx.ports
            .vehicle_view
            .install(Arc::new(HubVehicleView { hub: Arc::clone(&hub), ctx: ctx.clone() }) as Arc<dyn dvhub_core::ports::VehicleView>);
        ctx.ports
            .heater_halt
            .install(Arc::new(HubHeaterHalt { ctx: ctx.clone(), mypv: Arc::clone(&hub.mypv) }) as Arc<dyn dvhub_core::ports::HeaterHalt>);
        let mut inbox = ctx.bus.register(BUS_TARGET, 32)?;
        let mut tasks = Vec::new();
        let h = Arc::clone(&hub);
        tasks.push(tokio::spawn(async move {
            while let Some(env) = inbox.recv().await {
                // Je Befehl eine Aufgabe: ein evcc-Lauf (bis 150 s) hält die anderen nicht auf.
                let h = Arc::clone(&h);
                tokio::spawn(async move {
                    let r = handle(&h, &env.cmd.name, &env.cmd.payload).await;
                    env.respond(r);
                });
            }
        }));
        // Node `deviceService.start()`: Schema, Adapter, erste Abfrage, dann je Shelly ein Takt und der 60-s-Speichertakt.
        let shelly = hub.devices.start().await;
        for (id, sec) in shelly {
            let d = Arc::clone(&hub.devices);
            let p = Duration::from_millis((sec * 1000.0).max(1.0) as u64);
            tasks.push(tokio::spawn(every(ctx.shutdown.clone(), p, p, move || {
                let (d, id) = (Arc::clone(&d), id.clone());
                Box::pin(async move { d.poll_shelly(&id).await })
            })));
        }
        let d = Arc::clone(&hub.devices);
        let p = Duration::from_millis(PERSIST_INTERVAL_MS);
        tasks.push(tokio::spawn(every(ctx.shutdown.clone(), p, p, move || {
            let d = Arc::clone(&d);
            Box::pin(async move { d.persist().await })
        })));
        // my-PV-Regler, 1 s.
        let m = Arc::clone(&hub.mypv);
        let p = Duration::from_millis(MYPV_TICK_MS);
        tasks.push(tokio::spawn(every(ctx.shutdown.clone(), p, p, move || {
            let m = Arc::clone(&m);
            Box::pin(async move { m.tick().await })
        })));
        // Fahrzeug über evcc: 60-s-Takt, erster Takt nach 20 s.
        let v = Arc::clone(&hub.vehicle_evcc);
        tasks.push(tokio::spawn(every(
            ctx.shutdown.clone(),
            Duration::from_millis(VEHICLE_EVCC_FIRST_TICK_MS),
            Duration::from_millis(EVCC_TICK_MS),
            move || {
                let v = Arc::clone(&v);
                Box::pin(async move {
                    if v.due() {
                        // Node `refresh('interval').catch(() => {})` ohne Warten.
                        tokio::spawn(async move {
                            v.refresh("interval").await;
                        });
                    }
                })
            },
        )));
        // Fahrzeug über HTTP/Home Assistant: sofort, dann 15 s.
        let v = Arc::clone(&hub.vehicle_pull);
        tasks.push(tokio::spawn(every(ctx.shutdown.clone(), Duration::ZERO, Duration::from_millis(VEHICLE_PULL_TICK_MS), move || {
            let v = Arc::clone(&v);
            Box::pin(async move {
                for kind in v.due() {
                    let v = Arc::clone(&v);
                    tokio::spawn(async move { v.refresh(kind).await });
                }
            })
        })));
        hub.vehicle_mqtt.start();
        start_teslamate(&ctx, &hub.teslamate, &mut tasks).await;
        *lock(&self.tasks) = tasks;
        *lock(&self.hub) = Some(hub);
        Ok(())
    }
    async fn stop(&self) {
        for t in lock(&self.tasks).drain(..) {
            t.abort();
        }
        let h = lock(&self.hub).take();
        if let Some(h) = h {
            h.mypv.stop().await;
            h.vehicle_mqtt.close();
        }
        // Den Geräte-Dienst-Port wieder leeren: nach dem Stopp darf die Brücke nicht weiter über eine
        // tote Referenz schalten (`device_service_unavailable`, A-P09-26 Nacheinanderstellung).
        if let Some(slot) = lock(&self.device_service_slot).take() {
            slot.install(Arc::new(dvhub_core::ports::NoDeviceServiceView) as Arc<dyn dvhub_core::ports::DeviceServiceView>);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use dvhub_types::telemetry::{LiveSample, LiveSnapshot, SampleSource};

    fn sample(series: &str, v: f64, mono: Instant) -> LiveSample {
        LiveSample { series: series.into(), ts_ms: 0, mono, value: Some(v), unit: None, source: SampleSource::LocalPoll, stale: false }
    }

    /// Netzanschluss-Deckel des Heizstabs aus `ctx.ports.grid` (Node `ctx.gridConnection.capW('heater:<id>')`).
    #[test]
    fn heizstab_deckel_aus_dem_port() {
        struct Deckel;
        impl dvhub_core::ports::GridConstraints for Deckel {
            fn limits(&self) -> dvhub_core::ports::GridLimits {
                dvhub_core::ports::GridLimits::default()
            }
            fn cap_w(&self, id: &str) -> Option<f64> {
                (id == "heater:h1").then_some(1200.0)
            }
        }
        let ctx = Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(dvhub_types::FakeClock::new(1)),
            dvhub_core::Paths::for_tests(std::env::temp_dir()),
        );
        let env = CtxMypvEnv { ctx: ctx.clone(), cfg: Arc::new(|| json!({})), hub: Arc::new(|| None), base: Instant::now() };
        assert_eq!(env.cap_w("h1"), None, "ohne Netzanschluss-Dienst kein Deckel (Node ohne gridConnection)");
        ctx.ports.grid.install(Arc::new(Deckel));
        assert_eq!((env.cap_w("h1"), env.cap_w("h2")), (Some(1200.0), None));
    }

    #[test]
    fn live_wie_node() {
        let t0 = Instant::now();
        let mut s = LiveSnapshot::default();
        for (k, v) in [
            ("grid_export_w", 1200.0),
            ("grid_import_w", 0.0),
            ("battery_power_w", -800.0),
            ("battery_soc_pct", 55.0),
            ("grid_total_w", -1200.0),
        ] {
            s.apply(sample(k, v, t0));
        }
        let l = live_from_snapshot(&s, t0 + Duration::from_millis(2500), false);
        assert_eq!(l, json!({"exportW": 1200.0, "importW": 0.0, "dischargeW": 800.0, "socPct": 55.0, "dataAgeMs": 2500.0}));
        s.apply(sample("battery_discharge_w", 300.0, t0));
        assert_eq!(live_from_snapshot(&s, t0, false)["dischargeW"], json!(300.0), "Node: batteryDischargeW zuerst");
        // Node `state.meter.ok === false` → `dataAgeMs: null` (Bank 08.12.: Zähler aus, Rust meldete „Kein Überschuss“).
        assert_eq!(live_from_snapshot(&s, t0 + Duration::from_millis(2500), true)["dataAgeMs"], Value::Null);
        let leer = live_from_snapshot(&LiveSnapshot::default(), t0, false);
        assert_eq!(leer, json!({"exportW": 0.0, "importW": 0.0, "dischargeW": 0.0, "socPct": null, "dataAgeMs": null}));
    }

    /// Der Dienst setzt `ctx.ports.heater_halt` auf den my-PV-Regler ein (wie
    /// `vehicle_view`). Danach ist `status()` `Some` (leer, bis ein Heizstab getaktet hat) — ohne die Einsetzung
    /// bliebe die Leer-Umsetzung `NoHeaterHalt` stehen und der Netzanschluss-Wächter sähe keine Heizstäbe.
    #[tokio::test]
    async fn regler_wird_als_heater_halt_port_eingesetzt() {
        let ctx = Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(dvhub_types::FakeClock::new(1)),
            dvhub_core::Paths::for_tests(std::env::temp_dir()),
        );
        assert!(ctx.ports.heater_halt.get().status().is_none(), "Vorher: Leer-Umsetzung, kein Heizstab-Status");
        let svc = Arc::new(DevicesService::new(Arc::new(WallboxService::default())));
        svc.start(ctx.clone()).await.expect("Dienst startet");
        // Datenspende-Quelle: nach dem Start liefert die prozessweite Sicht Geräte + Wallbox-Feld.
        let sicht = current_support_view().expect("Hub nach Start erreichbar");
        assert!(sicht["devices"].is_array() && sicht.get("wallbox").is_some(), "{sicht}");
        let st = ctx.ports.heater_halt.get().status();
        assert!(st.is_some(), "nach Dienststart liefert der my-PV-Regler Heizstab-Status über den Port");
        let form = st.clone().map(|v| v.to_string()).unwrap_or_default();
        assert_eq!(st, Some(json!({})), "Form des Netzanschluss-Wächters: {} bis ein Heizstab gelaufen ist", form);
    }

    #[test]
    fn angesteckt_wie_ev_soc() {
        let wb = |a: bool, c: Value| Some(json!({"available": a, "connected": c}));
        let leer = || [json!({}), json!({})];
        assert_eq!(resolve_ev_plugged(wb(true, json!(true)), &json!({"plugged": false}), leer()), Some(true));
        // Box nicht verfügbar → MQTT, dann HTTP, dann Home Assistant.
        assert_eq!(resolve_ev_plugged(wb(false, json!(true)), &json!({"plugged": false}), leer()), Some(false));
        assert_eq!(resolve_ev_plugged(wb(true, Value::Null), &json!({"plugged": null}), [json!({"plugged": true}), json!({})]), Some(true));
        assert_eq!(resolve_ev_plugged(None, &json!({}), [json!({"plugged": null}), json!({"plugged": false})]), Some(false));
        assert_eq!(resolve_ev_plugged(None, &json!({}), leer()), None);
    }

    /// Koordinator 09.12.: TeslaMate-Werte landen über `ctx.ports.telemetry_sink.enqueue_rows` in der Telemetrie
    /// (Node `historiseField`); vorher war der Haken `None` und nichts wurde gespeichert.
    #[tokio::test]
    async fn teslamate_werte_gehen_in_die_telemetrie() {
        #[derive(Default)]
        struct Fang(Mutex<Vec<Value>>);
        impl dvhub_core::ports::TelemetrySink for Fang {
            fn push(&self, _s: &[dvhub_core::ports::telemetry::LiveSample]) {}
            fn push_event(&self, _e: dvhub_core::ports::ControlEvent) {}
            fn enqueue_rows(&self, rows: Vec<Value>) {
                lock(&self.0).extend(rows);
            }
        }
        let ctx = Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(dvhub_types::FakeClock::new(1)),
            dvhub_core::Paths::for_tests(std::env::temp_dir()),
        );
        let hub = DevicesHub::new(&ctx, Arc::new(|| None));
        let fang = Arc::new(Fang::default());
        ctx.ports.telemetry_sink.install(Arc::clone(&fang) as Arc<dyn dvhub_core::ports::TelemetrySink>);
        hub.teslamate.handle_message("teslamate/cars/1/battery_level", b"67");
        let rows = lock(&fang.0).clone();
        assert_eq!(rows.len(), 1, "eine Zeile erwartet: {rows:?}");
        assert_eq!(rows[0]["source"], json!("teslamate"));
        assert_eq!(rows[0]["value"].as_f64(), Some(67.0));
    }

    /// Support-Paket: die synchrone Sicht `support_view()` zeigt `getDevices()` und die
    /// Hauptwallbox (`direct`/`kind`/`label`/`loadpoints`), ohne Wallbox-Dienst `"wallbox": null`.
    #[tokio::test]
    async fn support_sicht_geraete_und_hauptwallbox() {
        // MQTT-Hub-Stub: der Abo-Handler des generischen Geräts wird direkt vom Test gerufen.
        #[derive(Default)]
        struct FakeMqttHub {
            handlers: Mutex<Vec<dvhub_core::ports::MqttHandler>>,
        }
        impl dvhub_core::ports::MqttHubPort for FakeMqttHub {
            fn subscribe(&self, _pattern: &str, handler: dvhub_core::ports::MqttHandler) -> u64 {
                lock(&self.handlers).push(handler);
                1
            }
        }
        /// Wallbox-Draht ohne Netz: `support_view` liest nur Cache, sendet nie.
        struct StubIo;
        #[async_trait::async_trait]
        impl crate::wallbox_io::WallboxIo for StubIo {
            fn read_only(&self) -> bool {
                false
            }
            fn halted(&self) -> bool {
                false
            }
            fn now_ms(&self) -> f64 {
                0.0
            }
            async fn http(&self, _call: crate::wallbox_io::HttpCall) -> Result<crate::wallbox_io::HttpReply, String> {
                Err("stub".into())
            }
            fn modbus(&self) -> Option<crate::wallbox_io::MbCaps> {
                None
            }
            async fn mb_read(&self, _c: &crate::wallbox_io::MbConn, _fc: u8, _address: u16, _quantity: u16) -> Result<Vec<f64>, String> {
                Err("stub".into())
            }
            async fn mb_write_single(&self, _c: &crate::wallbox_io::MbConn, _address: u16, _value: f64) -> Result<(), String> {
                Err("stub".into())
            }
            async fn mb_write_multiple(&self, _c: &crate::wallbox_io::MbConn, _address: u16, _values: &[f64]) -> Result<(), String> {
                Err("stub".into())
            }
            async fn mb_write_coil(&self, _c: &crate::wallbox_io::MbConn, _address: u16, _on: bool) -> Result<(), String> {
                Err("stub".into())
            }
        }
        fn ctx_mit(effective: Value) -> Ctx {
            let mut cfg = dvhub_core::empty_config("/x/config.json");
            cfg.effective_config = effective;
            Ctx::for_tests(cfg, Arc::new(dvhub_types::FakeClock::new(1)), dvhub_core::Paths::for_tests(std::env::temp_dir()))
        }

        // 1) `getDevices()` (MQTT-Generic-Gerät über den Handler) und keine Wallbox → `"wallbox": null`.
        let ctx = ctx_mit(json!({"devices": [{"id": "d1", "name": "Steckdose", "adapter": "mqtt-generic",
            "mqtt": {"topic": "dvhub/dose1", "powerField": "power"}}]}));
        let fake = Arc::new(FakeMqttHub::default());
        ctx.ports.mqtt_hub.install(Arc::clone(&fake) as Arc<dyn dvhub_core::ports::MqttHubPort>);
        let hub = DevicesHub::new(&ctx, Arc::new(|| None));
        hub.devices.start().await;
        let handler = lock(&fake.handlers).last().cloned().expect("generisches MQTT-Gerät hat zu abonniieren");
        handler("dvhub/dose1", br#"{"power": 843.2}"#, false);
        assert_eq!(
            hub.support_view(),
            json!({
                "devices": [{"id": "d1", "name": "Steckdose", "powerW": 843.2, "energyTodayWh": null,
                    "online": true, "lastSeen": 1, "managed": false}],
                "wallbox": null,
            })
        );

        // 2) Direkt gewählte Box (KEBA): `direct`, Art, Bezeichnung, Ladepunkte (direkte Box ohne Zustand: keine).
        let ctx2 = ctx_mit(json!({"wallbox": {"type": "keba"}}));
        let wb = WallboxHub::new(&ctx2, Arc::new(StubIo));
        let hub2 = DevicesHub::new(&ctx2, {
            let wb = Arc::clone(&wb);
            Arc::new(move || Some(Arc::clone(&wb)))
        });
        assert_eq!(
            hub2.support_view(),
            json!({"devices": [], "wallbox": {"direct": true, "kind": "keba", "label": "KEBA KeContact", "loadpoints": []}})
        );

        // 3) Vorgabe ist evcc: nicht direkt, Bezeichnung aus der Typ-Tabelle.
        let ctx3 = ctx_mit(json!({}));
        let wb3 = WallboxHub::new(&ctx3, Arc::new(StubIo));
        let hub3 = DevicesHub::new(&ctx3, {
            let wb = Arc::clone(&wb3);
            Arc::new(move || Some(Arc::clone(&wb)))
        });
        assert_eq!(
            hub3.support_view(),
            json!({"devices": [], "wallbox": {"direct": false, "kind": "evcc", "label": "evcc", "loadpoints": []}})
        );
    }

    /// V-DB P2: die bereinigte Hauslast (`load_power_w_ex_managed`) kommt aus der echten Lasttrennung: ein von EOS
    /// geplantes, frisch gemessenes Gerät wird von der Hauslast abgezogen.
    #[tokio::test]
    async fn managed_load_zieht_geplantes_geraet_ab() {
        #[derive(Default)]
        struct FakeMqttHub {
            handlers: Mutex<Vec<dvhub_core::ports::MqttHandler>>,
        }
        impl dvhub_core::ports::MqttHubPort for FakeMqttHub {
            fn subscribe(&self, _pattern: &str, handler: dvhub_core::ports::MqttHandler) -> u64 {
                lock(&self.handlers).push(handler);
                1
            }
        }
        let mut cfg = dvhub_core::empty_config("/x/config.json");
        cfg.effective_config = json!({"optimizer": {"enabled": true, "eosProxy": {"enabled": true}},
            "devices": [{"id": "d1", "name": "Dose", "adapter": "mqtt-generic", "schedulable": true, "kind": "deferrable",
            "plan": {"energyWh": 1000, "durationH": 1}, "endpoint": {"type": "mqtt_publish", "commandTopic": "dvhub/dose1/set"},
            "mqtt": {"topic": "dvhub/dose1", "powerField": "power"}}]});
        let ctx = Ctx::for_tests(cfg, Arc::new(dvhub_types::FakeClock::new(1)), dvhub_core::Paths::for_tests(std::env::temp_dir()));
        let fake = Arc::new(FakeMqttHub::default());
        ctx.ports.mqtt_hub.install(Arc::clone(&fake) as Arc<dyn dvhub_core::ports::MqttHubPort>);
        let hub = DevicesHub::new(&ctx, Arc::new(|| None));
        hub.devices.start().await;
        let handler = lock(&fake.handlers).last().cloned().expect("Abo");
        handler("dvhub/dose1", br#"{"power": 800}"#, false);
        let view = HubVehicleView { hub, ctx };
        use dvhub_core::ports::VehicleView;
        let r = view.managed_load(Some(2000.0)).expect("Ergebnis");
        assert_eq!((r["exManagedW"].clone(), r["applied"].clone(), r["deviceW"].clone()), (json!(1200), json!(true), json!(800)), "{r}");
        let r = view.managed_load(None).expect("Ergebnis");
        assert_eq!(r["exManagedW"], Value::Null, "{r}");
    }
}

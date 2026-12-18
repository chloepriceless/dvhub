//! Poll-Dienst (`polling.js` Takt mit Rückstau `pollMeterWithBackoff`, `start`/`stop`) @ 84694cce, nur lesend.
//!
//! Je Takt: [`dvhub_drivers::poller::Poller::poll_once`], dann die Zustandsscheiben `meter`, `victron`,
//! `identityProbe`, `gridVoltage` in Node-Gestalt, die Live-Telemetrie ([`crate::telemetry_runtime`]) an den Port
//! `TelemetrySink` und ein neuer Schnappschuss am Port `Telemetry` ([`LiveTelemetry`]). Nächster Takt nach
//! `next_delay_ms` (Rückstau ab 3 Fehlern). Eine geänderte Konfig baut den Poller neu (wie Node `getCfg()` je Takt;
//! Zustände wie `lastPointPollAt` beginnen dabei neu – Abweichung P05-4). Ein zweiter Sungrow-WR läuft mit eigenem
//! Modbus-Client im 5-s-Takt ([`dvhub_drivers::sungrow::SungrowSecond`]).
//!
//! Nach jedem Takt läuft der Alarm-Takt ([`crate::victron_alarms::AlarmPoller`]) auf demselben Lese-Griff; sein Stand
//! steht in der Scheibe `victronAlarms` (roh: `{ configured, active, updatedAt }`, die Banner-Nutzlast baut `dvhub-api` mit
//! [`crate::victron_alarms::build_victron_alarms_payload`]) und ab dem nächsten Takt in `victron.alarms`.
//!
//! Noch nicht: MQTT-Zweig (Transport `mqtt` liest nichts), Einfrier-/Sollwert-Wächter (`dvhub-watch`),
//! Energie-Integrale (`updateEnergyIntegrals`/`persistEnergy`), zweite GX.

use crate::telemetry_runtime::{self, MonoView};
use async_trait::async_trait;
use dvhub_config::EffectiveConfig;
use dvhub_core::Ctx;
use dvhub_core::ports::Telemetry;
use dvhub_core::service::{Phase, Service, StopStage};
use dvhub_core::state::Slice;
use dvhub_drivers::plan::{PollPlan, build_plan};
use dvhub_drivers::poller::{MeterState, Poller, VictronState};
use dvhub_drivers::sungrow::{SUNGROW_SECOND_TICK_MS, SungrowSecond, resolve_second_inverter};
use dvhub_io::modbus::{ClientOptions, ModbusClient, ModbusReader};
use dvhub_types::Clock;
use dvhub_types::telemetry::LiveSnapshot;
use serde_json::{Map, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Uhr des Kontexts als `Clone`-Uhr für den Poller.
#[derive(Clone)]
pub struct CtxClock(pub Arc<dyn Clock>);

impl Clock for CtxClock {
    fn now_ms(&self) -> i64 {
        self.0.now_ms()
    }
    fn mono(&self) -> Instant {
        self.0.mono()
    }
}

/// Port `Telemetry`: letzter Wert je Reihe, ein neuer Stand je Poll-Takt.
pub struct LiveTelemetry {
    tx: watch::Sender<Arc<LiveSnapshot>>,
}

impl Default for LiveTelemetry {
    fn default() -> Self {
        Self { tx: watch::channel(Arc::new(LiveSnapshot::default())).0 }
    }
}

impl LiveTelemetry {
    /// Proben eines Takts übernehmen (Reihen ohne neue Probe behalten ihren letzten Wert).
    pub fn apply(&self, samples: Vec<dvhub_types::telemetry::LiveSample>) {
        let mut snap = (**self.tx.borrow()).clone();
        for s in samples {
            snap.apply(s);
        }
        self.tx.send_replace(Arc::new(snap));
    }
}

impl Telemetry for LiveTelemetry {
    fn snapshot(&self) -> Arc<LiveSnapshot> {
        self.tx.borrow().clone()
    }
    fn subscribe(&self) -> watch::Receiver<Arc<LiveSnapshot>> {
        self.tx.subscribe()
    }
}

/// `state.meter` in Node-Gestalt.
pub fn meter_json(m: &MeterState) -> Value {
    serde_json::to_value(m).unwrap_or(Value::Null)
}

/// `state.victron` in Node-Gestalt: gelesene Punkte (`values`) flach neben den abgeleiteten Feldern.
pub fn victron_json(v: &VictronState) -> Value {
    let mut out = match serde_json::to_value(v) {
        Ok(Value::Object(o)) => o,
        _ => Map::new(),
    };
    let values = out.remove("values");
    if let Some(Value::Object(vals)) = values {
        for (k, x) in vals {
            out.insert(k, x);
        }
    }
    // Kennungsprobe: steht wie in Node (`state.victron.identityProbe`, polling.js 705) auch hier; die eigene Scheibe
    // `identityProbe` speist die Statusmeldung. Ohne Probe fehlt der Schlüssel (skip_serializing_if).
    // Anfangsgestalt von `state.victron` (server.js 396): Felder ohne Lesung stehen als null da (u. a. zweiter Akku,
    // solange keine zweite GX einbezogen ist – polling.js setzt sie dann jeden Takt auf null).
    for k in VICTRON_INITIAL_NULL {
        out.entry(k.to_string()).or_insert(Value::Null);
    }
    Value::Object(out)
}

/// Schlüssel, die `state.victron` in Node von Anfang an trägt (server.js 396–441, Wert null).
pub const VICTRON_INITIAL_NULL: [&str; 38] = [
    "soc",
    "batteryPowerW",
    "pvPowerW",
    "acPvL1W",
    "acPvL2W",
    "acPvL3W",
    "acPv2L1W",
    "acPv2L2W",
    "acPv2L3W",
    "pvAcW",
    "pvTotalW",
    "gridSetpointW",
    "minSocPct",
    "maxDischargeW",
    "feedExcessDcPv",
    "dontFeedExcessAcPv",
    "gridImportW",
    "gridExportW",
    "selfConsumptionW",
    "batteryChargeW",
    "batteryDischargeW",
    "solarDirectUseW",
    "solarToBatteryW",
    "solarToGridW",
    "gridDirectUseW",
    "gridToBatteryW",
    "batteryDirectUseW",
    "batteryToGridW",
    "secondBatteryChargeW",
    "secondBatteryDischargeW",
    "secondSolarToBatteryW",
    "secondGridToBatteryW",
    "secondBatteryToGridW",
    "secondBatteryDirectUseW",
    "secondBatterySocPct",
    "batteryToSecondBatteryW",
    "secondBatteryToBatteryW",
    "updatedAt",
];

/// Der Poll-Dienst (`poller` in der Node-Startfolge, Phase [`Phase::Readers`]).
#[derive(Default)]
pub struct PollerService {
    pub telemetry: Arc<LiveTelemetry>,
    /// Lese-Griff für den GX-Dienst (Node `getTransport()`); nur bei Modbus-Transport gesetzt.
    pub shared: crate::victron_gx_devices::SharedReader,
    /// MQTT-Transport und Hub (gemeinsam mit dem Hub-Dienst).
    pub mqtt: Arc<crate::transport::MqttShared>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl PollerService {
    pub fn new(shared: crate::victron_gx_devices::SharedReader) -> Self {
        Self { shared, ..Self::default() }
    }

    pub fn with_mqtt(shared: crate::victron_gx_devices::SharedReader, mqtt: Arc<crate::transport::MqttShared>) -> Self {
        Self { shared, mqtt, ..Self::default() }
    }
}

fn reader_for(plan: &PollPlan) -> ModbusReader {
    ModbusClient::read_only(ClientOptions {
        read_only: true,
        pacing: plan.pacing.clone().into_iter().collect(),
        rtu: plan.rtu.clone().into_iter().collect(),
        shared: plan.shared.clone().into_iter().collect(),
        // Mit den Schreibsenken des Tors dieselbe Verbindung (Node: ein Transport), sonst stören sich beide am Bus.
        bus: Some(dvhub_io::modbus::SharedBus::plant()),
        ..Default::default()
    })
}

/// Ergebnis eines Takts in Scheiben, Telemetrie-Senke und Schnappschuss.
struct Publish {
    meter: Arc<dvhub_core::state::SliceWriter>,
    victron: Arc<dvhub_core::state::SliceWriter>,
    identity: dvhub_core::state::SliceWriter,
    grid_voltage: dvhub_core::state::SliceWriter,
    alarms: dvhub_core::state::SliceWriter,
    energy_balance: Arc<dvhub_core::state::SliceWriter>,
}

#[async_trait]
impl Service for PollerService {
    fn name(&self) -> &'static str {
        "poller"
    }
    fn phase(&self) -> Phase {
        Phase::Readers
    }
    fn stop_stage(&self) -> StopStage {
        StopStage::Close
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let w = |s| ctx.state.writer(s).map_err(|e| anyhow::anyhow!("{e:?}"));
        let out = Publish {
            meter: Arc::new(w(Slice::Meter)?),
            victron: Arc::new(w(Slice::Victron)?),
            identity: w(Slice::IdentityProbe)?,
            grid_voltage: w(Slice::GridVoltage)?,
            alarms: w(Slice::VictronAlarms)?,
            energy_balance: Arc::new(w(Slice::EnergyBalance)?),
        };
        ctx.ports.telemetry.install(self.telemetry.clone());
        // Port RegisterRead (`dvhub-watch`-Wächter, `dvhub-actuators`, `dvhub-grid`): derselbe Lese-Griff wie der Poller.
        ctx.ports.register_read.install(Arc::new(
            crate::register_read::RegisterReadPort::new(self.shared.clone(), ctx.config.clone()).with_mqtt(self.mqtt.clone()),
        ));
        // Zweiter Sungrow-WR (Node `createSungrowSecond` + `start()` in server.js): ein Leser für den ganzen Dienst, er
        // schreibt `state.sungrowSecond` (Scheibe `SungrowSecond`, `dvhub-read`/`dvhub-sungrow`-Absprache) und teilt den Stand mit
        // dem Poller (`sungrowSystem*`, `victron.sungrowSecond`).
        let second_handle: Arc<Mutex<Option<dvhub_drivers::sungrow::SecondState>>> = Arc::default();
        let second = tokio::spawn(second_loop(ctx.clone(), w(Slice::SungrowSecond)?, second_handle.clone()));
        let telemetry = self.telemetry.clone();
        let c = ctx.clone();
        let shared = self.shared.clone();
        let mqtt = self.mqtt.clone();
        let main = tokio::spawn(async move { run(c, out, telemetry, shared, mqtt, second_handle).await });
        self.tasks.lock().map_err(|_| anyhow::anyhow!("lock"))?.extend([main, second]);
        Ok(())
    }

    async fn stop(&self) {
        if let Ok(mut t) = self.tasks.lock() {
            for h in t.drain(..) {
                h.abort();
            }
        }
    }
}

/// Bedeutung des Vorzeichens am Zähler (`gridPositiveMeans`, Standard `feed_in`).
fn convention_of(effective: &Value) -> String {
    effective.get("gridPositiveMeans").and_then(Value::as_str).unwrap_or("feed_in").to_string()
}

async fn run(
    ctx: Ctx,
    out: Publish,
    telemetry: Arc<LiveTelemetry>,
    shared: crate::victron_gx_devices::SharedReader,
    mqtt_shared: Arc<crate::transport::MqttShared>,
    second_handle: Arc<Mutex<Option<dvhub_drivers::sungrow::SecondState>>>,
) {
    let clock = CtxClock(ctx.clock.clone());
    let mut cfg_rx = ctx.config.subscribe();
    // Plausibilität des Master-Ladestands überdauert Konfig-Wechsel (Node: ein Poller, `ctx.sungrowSocGuard`).
    let soc_guard: Arc<Mutex<dvhub_drivers::sungrow::SocGuard>> = Arc::default();
    // Alarm-Takt überdauert Konfig-Wechsel (Node: ein Poller-Abschluss).
    let mut alarms = crate::victron_alarms::AlarmPoller::default();
    let mono_base = clock.mono();
    let mono_ms = {
        let c = clock.clone();
        move || c.mono().saturating_duration_since(mono_base).as_secs_f64() * 1000.0
    };
    let events = ctx.events.clone();
    let log = move |e: &str, d: Value| events.push(e, d, dvhub_core::events::Severity::Info);
    // Befund V-API6: Wechselt `gridPositiveMeans`, gelten die noch frischen Messwerte (alte Konvention) für keinen Regler,
    // bis die erste Messung mit der neuen Konvention da ist (sonst wird aus 3 kW Bezug 3 kW Einspeisung). Eigene Aufgabe,
    // damit es auch während eines laufenden Abrufs sofort wirkt; ein Abruf mit altem Plan wird unten verworfen.
    spawn_convention_watch(&ctx, &out, &clock);
    'outer: loop {
        // Roher Stand (ohne aufgelöste SunSpec-Adressen): der Plan darf nicht aus seinem eigenen Scan-Ergebnis entstehen.
        // Genau diesen Stand als gesehen merken: eine Änderung während des Aufbaus weckt die Schleife unten.
        let loaded = cfg_rx.borrow_and_update().clone();
        let eff_value = loaded.effective_config.clone();
        let eff = EffectiveConfig::new(eff_value.clone());
        let convention = convention_of(&eff_value);
        let plan = match build_plan(&eff) {
            Ok(p) => p,
            Err(e) => {
                out.meter
                    .set(serde_json::json!({ "ok": false, "error": format!("Konfig nicht lesbar: {e:?}"), "updatedAt": clock.now_ms() }));
                tokio::select! {
                    _ = ctx.shutdown.wait() => break 'outer,
                    _ = cfg_rx.changed() => continue 'outer,
                    _ = tokio::time::sleep(Duration::from_secs(5)) => continue 'outer,
                }
            }
        };
        let reader = reader_for(&plan);
        shared.set((plan.transport != dvhub_drivers::plan::TransportKind::Mqtt).then(|| reader.clone()));
        let paced = plan.pacing.is_some();
        let mut poller = Poller::new(plan, reader.clone(), clock.clone());
        poller.share_sungrow_second(second_handle.clone());
        poller.share_soc_guard(soc_guard.clone(), mono_base);
        if paced {
            poller.set_progress(Some(progress_fn(ctx.clone(), out.meter.clone(), out.victron.clone(), out.energy_balance.clone())));
        }
        // MQTT-Transport (server.js: einmal je Konfig; Wiederholung von init() im Hintergrund).
        let tclock = clock.clone();
        let time: dvhub_io::mqtt::TimeSource = Arc::new(move || (tclock.now_ms(), tclock.mono()));
        poller.set_mqtt(mqtt_shared.ensure_transport(&ctx, &eff_value, time));
        let hooks = ctx.ports.grid_hooks.clone();
        poller.set_follower(Arc::new(move || hooks.get().follower_battery()));
        loop {
            let report = poller.poll_once().await;
            // Die Konvention hat sich während des Abrufs geändert: das Ergebnis gehört zur alten, nicht veröffentlichen.
            if convention_of(&ctx.config.current().effective_config) != convention {
                continue 'outer;
            }
            // SunSpec-Scan: aufgelöste Schreibadressen für den Regler (Node: derselbe `cfg`-Zeiger).
            let resolved = poller.resolved_write_points();
            if !resolved.is_empty() {
                ctx.config.publish_resolved_control_write(&loaded, resolved);
            }
            // Node `polling.js:1279,1311` `ctx.healthTracker?.recordSample('victron', { latencyMs, success })`: je Takt eine
            // Probe; kein Verbindungsfehler (Antwort ohne deutbaren Wert, `consecutiveErrors` bleibt 0) zählt nicht.
            // Dauer = ganzer Takt (Node: nur der Zähler-Teil), siehe docs/abweichungen/P20-bank.md.
            if poller.meter.ok || poller.meter.consecutive_errors > 0 {
                ctx.ports.integration_health.get().record(
                    "victron",
                    poller.meter.ok,
                    i64::try_from(report.duration_us / 1000).unwrap_or(i64::MAX),
                );
            }
            // Kennzahlen (Node `polling.js:1273,1307`): Dauer nur bei gelungenem Zählertakt, ein Fehler je misslungenem Takt.
            let metrics = ctx.ports.poll_metrics.get();
            if poller.meter.ok {
                metrics.meter_poll_duration(report.duration_us as f64 / 1e6);
            } else if poller.meter.consecutive_errors > 0 {
                metrics.meter_poll_error();
            }
            let (mut meter, mut victron) = snapshot(&poller, alarms.state.as_ref());
            // Wächter im Poll-Takt (`dvhub-watch` über `ctx.ports.poll_cycle`): wie Node `polling.js:1770`
            // NACH allen Reads, VOR dem Snapshot – ihre Felder (`victron.freeze`, `sourceMismatch`, …) gehen im selben
            // Takt in die Scheiben, damit der Kern den Entlade-Boden bei eingefrorenen Werten hält.
            run_poll_cycle_listeners(&ctx, &poller, &clock, &mut meter, &mut victron).await;
            // Node `polling.js:1778`: Einfrier-Zustand nach den Wächtern.
            metrics.telemetry_freeze_active(victron.pointer("/freeze/active") == Some(&Value::Bool(true)));
            publish(&ctx, &out, &telemetry, &poller, &clock, meter, victron);
            // Alarm-Takt nach dem Abschluss (Node: pollVictronAlarms nach onPollComplete), Ergebnis im nächsten Stand.
            // MQTT: Alarm-dbus-Pfade aus dem Transport (`getAlarmValues()`), sonst keine.
            let dbus = poller.mqtt().and_then(|t| {
                let (w, m) = t.now();
                t.with_cache(|c| c.alarm_values(None, w, m))
                    .flatten()
                    .map(|a| serde_json::json!({"vebus": a.vebus, "battery": a.battery, "ts": a.ts}))
            });
            let tick = crate::victron_alarms::AlarmTick {
                cfg: &eff_value,
                transport_mqtt: poller.plan.transport == dvhub_drivers::plan::TransportKind::Mqtt,
                dbus_values: dbus.as_ref(),
                meter_consecutive_errors: f64::from(poller.meter.consecutive_errors),
                wall_ms: clock.now_ms(),
            };
            alarms.tick(tick, &reader, &mono_ms, &log).await;
            for (e, d) in poller.take_logs() {
                log(&e, d);
            }
            if let Some(a) = &alarms.state {
                out.alarms.set(a.clone());
            }
            let delay = Duration::from_millis(poller.next_delay_ms().max(1));
            tokio::select! {
                _ = ctx.shutdown.wait() => break 'outer,
                _ = cfg_rx.changed() => continue 'outer,
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }
}

/// Befund V-API6: Wechselt `gridPositiveMeans`, gelten die noch frischen Messwerte (alte Konvention) für keinen Regler,
/// bis die erste Messung mit der neuen Konvention da ist (sonst wird aus 3 kW Bezug 3 kW Einspeisung). Eigene Aufgabe,
/// damit es auch während eines laufenden Abrufs sofort wirkt; ein Abruf mit altem Plan wird in `run` verworfen.
fn spawn_convention_watch(ctx: &Ctx, out: &Publish, clock: &CtxClock) {
    let (meter, clock, ctx) = (out.meter.clone(), clock.clone(), ctx.clone());
    let mut rx = ctx.config.subscribe();
    let mut last = convention_of(&rx.borrow().effective_config);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = ctx.shutdown.wait() => break,
                r = rx.changed() => {
                    if r.is_err() {
                        break;
                    }
                    let now = convention_of(&rx.borrow_and_update().effective_config);
                    if now != last {
                        meter.set(serde_json::json!({
                            "ok": false,
                            "error": "gridPositiveMeans changed, waiting for a new measurement",
                            "updatedAt": clock.now_ms(),
                        }));
                        last = now;
                    }
                }
            }
        }
    });
}

/// Wächter im Poll-Takt (`dvhub-watch` über `ctx.ports.poll_cycle`): wie Node `polling.js:1770` NACH allen
/// Reads, VOR dem Snapshot – ihre Felder (`victron.freeze`, `sourceMismatch`, …) gehen im selben Takt in die Scheiben,
/// damit der Kern den Entlade-Boden bei eingefrorenen Werten hält.
async fn run_poll_cycle_listeners(
    ctx: &Ctx,
    poller: &Poller<ModbusReader, CtxClock>,
    clock: &CtxClock,
    meter: &mut Value,
    victron: &mut Value,
) {
    let mut listeners = ctx.ports.poll_cycle.all();
    listeners.sort_by_key(|l| l.order());
    if !listeners.is_empty() {
        let cycle_mono = clock.mono();
        let (mut cm, mut cv) = (meter.clone(), victron.clone());
        add_mono_marks(poller, cycle_mono, &mut cm, &mut cv);
        let mut cycle =
            dvhub_core::ports::PollCycle { wall_ms: clock.now_ms(), mono: cycle_mono, meter: cm, victron: cv, dv_regs: poller.dv_regs };
        for (i, l) in listeners.iter().enumerate() {
            l.after_poll(&cycle).await;
            // Node: alle arbeiten nacheinander auf demselben `state`. Auch die früheren noch einmal – die drei
            // Wächter teilen sich ein Overlay, das der erste liefert.
            let patches: Vec<_> = listeners[..=i].iter().filter_map(|l| l.state_patch(&cycle)).collect();
            for p in patches {
                p.apply(&mut cycle.meter, &mut cycle.victron);
            }
            drop_moved_marks(victron, &mut cycle.victron);
        }
        for l in &listeners {
            if let Some(p) = l.state_patch(&cycle) {
                p.apply(meter, victron);
            }
        }
        // Marken nie veröffentlichen (Node: WeakMap, nie im JSON) – auch nicht über einen Patch, der
        // `fieldUpdatedAt` aus der Takt-Kopie übernimmt.
        strip_mono_marks(meter, victron);
    }
}

/// Konfig-Ausschnitt des zweiten WR wie im Plan (`build_plan`: `{ sungrow }`).
fn second_cfg(eff: &Value) -> Value {
    serde_json::json!({ "sungrow": eff.get("sungrow").cloned().unwrap_or(Value::Null) })
}

/// `state.sungrowSecond` als JSON (Node `publish()`; ohne `health`, A-P05-36).
/// `batteryCapacitySuggestionWh` setzt Node nur im Lesetakt (nicht bei `starting`/`not_configured`/`no_modbus`).
fn second_json(st: &dvhub_drivers::sungrow::SecondState) -> Value {
    let mut v = serde_json::to_value(st).unwrap_or(Value::Null);
    if matches!(st.reason.as_deref(), Some("starting" | "not_configured" | "no_modbus"))
        && let Some(o) = v.as_object_mut()
    {
        o.remove("batteryCapacitySuggestionWh");
    }
    v
}

/// Leser des zweiten Sungrow-WR (Node `createSungrowSecond`): `start()` veröffentlicht sofort `reason: "starting"`,
/// dann alle 5 s ein Takt (`setInterval`, erster nach 5 s) mit der jeweils gültigen Konfig – auch ohne zweiten WR
/// (`not_configured`). Eigener Modbus-Client für die ganze Laufzeit, nur lesend.
async fn second_loop(ctx: Ctx, writer: dvhub_core::state::SliceWriter, handle: Arc<Mutex<Option<dvhub_drivers::sungrow::SecondState>>>) {
    let clock = CtxClock(ctx.clock.clone());
    let set = |st: &Option<dvhub_drivers::sungrow::SecondState>| {
        if let Ok(mut h) = handle.lock() {
            h.clone_from(st);
        }
        if let Some(st) = st {
            writer.set(second_json(st));
        }
    };
    let enabled = resolve_second_inverter(&second_cfg(&ctx.config.effective())).enabled;
    set(&Some(dvhub_drivers::sungrow::SecondState {
        enabled,
        reason: Some("starting".into()),
        tick_ms: Some(SUNGROW_SECOND_TICK_MS),
        updated_at: clock.now_ms(),
        updated_mono: Some(clock.mono()),
        ..Default::default()
    }));
    let config = ctx.config.clone();
    let src = ModbusClient::read_only(ClientOptions {
        read_only: true,
        // Dieselbe Verbindung wie die Schreibsenke `sungrow-slave`.
        rules: Some(dvhub_io::modbus::LinkRulesSource::new(move || dvhub_drivers::plan::link_rules(&config.effective()))),
        bus: Some(dvhub_io::modbus::SharedBus::plant()),
        ..Default::default()
    });
    let mut second = SungrowSecond::new();
    let base = clock.mono();
    let period = Duration::from_millis(SUNGROW_SECOND_TICK_MS);
    let mut iv = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    // Node `if (running) return`: ein langsamer Takt stapelt keine weiteren.
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = ctx.shutdown.wait() => break,
            _ = iv.tick() => {}
        }
        let cfg = second_cfg(&ctx.config.effective());
        let c = clock.clone();
        let now = || c.now_ms();
        let mono_ms = || i64::try_from(c.mono().saturating_duration_since(base).as_millis()).unwrap_or(i64::MAX);
        second.tick_with_mono(&cfg, &src, &now, &mono_ms, Some(|| c.mono())).await;
        set(&second.state);
    }
}

/// Schlüssel der monotonen Erzeuger-Marken (Node `stampMono` A24).
pub const MONO_MARKS: &str = "$mono";

/// Monotone Erzeuger-Marken in die Takt-Kopie für die Wächter (`ctx.ports.poll_cycle`): `fieldUpdatedAt["$mono"][feld]`,
/// `fieldSourceAt["$mono"][feld]`, `meter["$mono"].updatedAt|sourceAt` = monotone Zeit des Stempels in ms **relativ zu
/// `PollCycle.mono`** (≤ 0; Verbraucher: `MonoMs::at(cycle.mono) + wert`). Nur wo der Wanduhr-Stempel steht (Node: die
/// Marke gilt nur zum gestempelten Wert). Relativ statt absolut, weil Erzeuger und Verbraucher keinen gemeinsamen
/// monotonen Ursprung haben (`Instant` ist nicht serialisierbar).
pub fn add_mono_marks(p: &Poller<ModbusReader, CtxClock>, cycle: std::time::Instant, meter: &mut Value, victron: &mut Value) {
    mono_marks_into(
        cycle,
        meter,
        victron,
        &p.victron.field_updated_mono,
        &p.victron.field_source_mono,
        p.meter.updated_mono,
        p.meter.source_mono,
    );
}

/// Offset in ms (`at − cycle`), auch negativ.
fn rel_ms(at: std::time::Instant, cycle: std::time::Instant) -> f64 {
    match at.checked_duration_since(cycle) {
        Some(d) => d.as_secs_f64() * 1000.0,
        None => -(cycle.duration_since(at).as_secs_f64() * 1000.0),
    }
}

/// Kern von [`add_mono_marks`] (ohne Poller, für Tests).
pub fn mono_marks_into(
    cycle: std::time::Instant,
    meter: &mut Value,
    victron: &mut Value,
    field_updated: &std::collections::BTreeMap<String, std::time::Instant>,
    field_source: &std::collections::BTreeMap<String, std::time::Instant>,
    meter_updated: Option<std::time::Instant>,
    meter_source: Option<std::time::Instant>,
) {
    let marks = |container: &Value, monos: &[(&str, Option<std::time::Instant>)]| -> serde_json::Map<String, Value> {
        monos
            .iter()
            .filter_map(|(k, m)| {
                // Marke nur zum gesetzten Wanduhr-Stempel (Node `stampMono`: ohne endlichen Wert keine Marke).
                container.get(*k).and_then(Value::as_f64).filter(|w| w.is_finite())?;
                Some(((*k).to_string(), serde_json::json!(rel_ms((*m)?, cycle))))
            })
            .collect()
    };
    for (key, monos) in [("fieldUpdatedAt", field_updated), ("fieldSourceAt", field_source)] {
        if let Some(c) = victron.get_mut(key).filter(|c| c.is_object()) {
            let list: Vec<(&str, Option<std::time::Instant>)> = monos.iter().map(|(k, m)| (k.as_str(), Some(*m))).collect();
            let m = marks(c, &list);
            if let Some(o) = c.as_object_mut() {
                o.insert(MONO_MARKS.into(), Value::Object(m));
            }
        }
    }
    if meter.is_object() {
        let m = marks(meter, &[("updatedAt", meter_updated), ("sourceAt", meter_source)]);
        if let Some(o) = meter.as_object_mut() {
            o.insert(MONO_MARKS.into(), Value::Object(m));
        }
    }
}

/// Vom Wächter zurückdatierte Stempel: ihre monotone Marke gilt nicht mehr (Node: Marke nur zum gestempelten Wert).
fn drop_moved_marks(polled: &Value, cycle: &mut Value) {
    for key in ["fieldUpdatedAt", "fieldSourceAt"] {
        let Some(c) = cycle.get_mut(key).and_then(Value::as_object_mut) else { continue };
        let Some(Value::Object(mut marks)) = c.remove(MONO_MARKS) else { continue };
        marks.retain(|f, _| c.get(f) == polled.get(key).and_then(|p| p.get(f)));
        c.insert(MONO_MARKS.into(), Value::Object(marks));
    }
}

/// Marken wieder entfernen (vor dem Veröffentlichen).
pub fn strip_mono_marks(meter: &mut Value, victron: &mut Value) {
    if let Some(o) = meter.as_object_mut() {
        o.remove(MONO_MARKS);
    }
    for key in ["fieldUpdatedAt", "fieldSourceAt"] {
        if let Some(o) = victron.get_mut(key).and_then(Value::as_object_mut) {
            o.remove(MONO_MARKS);
        }
    }
}

/// Stand des Takts in Node-Form (`state.meter`, `state.victron` samt Alarmen), noch nicht veröffentlicht.
/// Zwischenstände während eines Takts (nur mit `requestPacing`, wo ein Takt bis zu einer Minute dauert; sonst liegen
/// zwischen Anfang und Ende Millisekunden): Node schreibt Zähler und jeden Punkt sofort in `state`. Über den zuletzt
/// veröffentlichten Stand gelegt – so bleiben Wächter-Felder und Alarme des letzten Takts stehen wie in Node (dort
/// stehen sie in demselben `state.victron`), frisch gelesene Werte überschreiben sie.
fn progress_fn(
    ctx: Ctx,
    meter_w: Arc<dvhub_core::state::SliceWriter>,
    victron_w: Arc<dvhub_core::state::SliceWriter>,
    energy_w: Arc<dvhub_core::state::SliceWriter>,
) -> dvhub_drivers::poller::ProgressFn {
    Arc::new(move |p| {
        progress_overlay(&meter_w, &victron_w, p);
        // Node rechnet `energyBalance.battery` je /api/status aus `state` – hier nach jedem Zwischenstand.
        let victron = ctx.state.get(Slice::Victron);
        energy_w.set(serde_json::json!({ "battery": energy_battery(&ctx, &victron) }));
    })
}

/// `energyBalance.battery` aus Konfig, `victron`-Scheibe und Planungssicht (Port).
fn energy_battery(ctx: &Ctx, victron: &Value) -> Value {
    let cfg = ctx.config.effective();
    let planning = ctx.ports.planning_battery.get().planning_battery();
    crate::energy_balance_battery::energy_balance_battery(Some(&cfg), victron, planning).unwrap_or(Value::Null)
}

fn progress_overlay(
    meter_w: &dvhub_core::state::SliceWriter,
    victron_w: &dvhub_core::state::SliceWriter,
    p: dvhub_drivers::poller::Progress<'_>,
) {
    match p {
        dvhub_drivers::poller::Progress::Meter { meter, victron } => {
            let fresh = meter_json(meter);
            meter_w.update(|cur| overlay(cur, || meter_json(&MeterState::node_initial()), &fresh, None));
            let v = victron_json(victron);
            victron_w.update(|cur| overlay(cur, victron_initial, &v, Some(&["gridImportW", "gridExportW"])));
        }
        dvhub_drivers::poller::Progress::Point { name, victron } => {
            let fresh = victron_json(victron);
            victron_w.update(|cur| {
                overlay(cur, victron_initial, &fresh, Some(&[name, "errors", "fieldUpdatedAt", "fieldSourceAt", "updatedAt"]))
            });
        }
    }
}

/// Anfangsgestalt von `state.victron` (server.js 396): `updatedAt` 0, Lese- und Ableitungsfelder null, keine
/// Netzspannung – darauf legt der erste Takt seine Zwischenstände.
pub fn victron_initial() -> Value {
    let mut v = victron_json(&VictronState::default());
    if let Some(o) = v.as_object_mut() {
        for k in VICTRON_INITIAL_NULL {
            o.insert(k.to_string(), Value::Null);
        }
        if o.get("gridVoltage").is_some_and(Value::is_null) {
            o.remove("gridVoltage");
        }
        o.insert("updatedAt".into(), Value::from(0));
    }
    v
}

/// `fresh` über `cur` legen: alle Schlüssel oder nur die genannten (fehlt einer in `fresh`, fällt er weg). Noch nichts
/// veröffentlicht → erst die Anfangsgestalt `initial` (wie Node `state` ab Start).
fn overlay(cur: &mut Value, initial: impl FnOnce() -> Value, fresh: &Value, keys: Option<&[&str]>) {
    if !cur.as_object().is_some_and(|o| !o.is_empty()) {
        *cur = initial();
    }
    let (Some(c), Some(f)) = (cur.as_object_mut(), fresh.as_object()) else { return };
    match keys {
        None => {
            for (k, v) in f {
                c.insert(k.clone(), v.clone());
            }
        }
        Some(ks) => {
            for k in ks {
                match f.get(*k) {
                    Some(v) => c.insert((*k).to_string(), v.clone()),
                    None => c.remove(*k),
                };
            }
        }
    }
}

fn snapshot(p: &Poller<ModbusReader, CtxClock>, alarms: Option<&Value>) -> (Value, Value) {
    let meter = meter_json(&p.meter);
    let mut victron = victron_json(&p.victron);
    if let (Some(a), Value::Object(o)) = (alarms, &mut victron) {
        o.insert("alarms".into(), a.clone());
    }
    (meter, victron)
}

fn publish(
    ctx: &Ctx,
    out: &Publish,
    telemetry: &LiveTelemetry,
    p: &Poller<ModbusReader, CtxClock>,
    clock: &CtxClock,
    meter: Value,
    victron: Value,
) {
    out.meter.set(meter.clone());
    out.victron.set(victron.clone());
    out.identity.set(serde_json::to_value(&p.victron.identity_probe).unwrap_or(Value::Null));
    out.grid_voltage.set(serde_json::to_value(&p.victron.grid_voltage).unwrap_or(Value::Null));
    // Kachel „Überschuss / Defizit“ (`energyBalance.battery`); zweite GX über die Planungssicht, Sungrow offen → null.
    out.energy_balance.set(serde_json::json!({ "battery": energy_battery(ctx, &victron) }));
    // onPollComplete: ts = Zählerzeit (sonst jetzt), Auflösung = Poll-Takt in s (mindestens 1).
    let ts_ms = p.meter.updated_at.filter(|t| *t > 0).unwrap_or_else(|| clock.now_ms());
    let ts = dvhub_types::tz::iso_string(ts_ms as f64).unwrap_or_default();
    let res = ((p.plan.poll_ms as f64) / 1000.0).round().max(1.0);
    let mono = MonoView {
        meter_updated: p.meter.updated_mono,
        meter_source: p.meter.source_mono,
        field_updated: Some(&p.victron.field_updated_mono),
        field_source: Some(&p.victron.field_source_mono),
    };
    // Lasttrennung (Node server.js `onPollComplete`): Reihe `load_power_w_ex_managed` = Hauslast minus bestätigte
    // steuerbare Lasten. Nur der „unplausibel“-Fall wird protokolliert (sonst läuft das Protokoll im Pollakt voll).
    let managed = ctx.ports.vehicle_view.get().managed_load(victron.get("selfConsumptionW").and_then(Value::as_f64));
    if let Some(m) = &managed
        && m.get("reason") == Some(&Value::from("implausible_negative"))
    {
        ctx.events.push(
            "load_separation_implausible",
            serde_json::json!({"loadW": victron.get("selfConsumptionW"), "managedW": m.get("managedW"), "evW": m.get("evW"),
                               "deviceW": m.get("deviceW"), "deviceIds": m.get("deviceIds")}),
            dvhub_core::Severity::Info,
        );
    }
    let managed_ex = managed.as_ref().and_then(|m| m.get("exManagedW"));
    let rows = telemetry_runtime::build_live_telemetry_samples(&ts, res, &meter, &victron, managed_ex, &mono);
    let samples = telemetry_runtime::to_live_samples(&rows, ts_ms, p.meter.updated_mono.unwrap_or_else(|| clock.mono()));
    ctx.ports.telemetry_sink.get().push_polled(&samples, res);
    telemetry.apply(samples);
}

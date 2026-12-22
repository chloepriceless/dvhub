//! Beleg (A-P09-26, Wallbox-Vorrang): die Geräte-Brücke bekommt die **echte** Wallbox-Quelle
//! [`ev_charging_source`] — wie der Dienst-Start (`DeviceBridgeService::start`) sie setzt
//! (Node `server.js:2247–2251` `isEvCharging: createEvChargingProbe({…})`,
//! `services/wallbox/ev-charging.js` über den Baustein [`dvhub_devices::wallbox_ev_charging::EvChargingProbe`]).
//! Der Einstieg der ersten beiden Tests ist der Brücken-Takt ([`EosDeviceBridge::tick`]), wie der
//! vorhandene Test `eos_device_bridge.rs` — aber mit der Produktions-Quelle und den Konstruktoren, die
//! der echte Dienst-Start (`DeviceBridgeService::start`) setzt, statt einer Test-Closure; deren einzige
//! externe Abhängigkeit ist der Port `vehicle_view` (`dvhub-devices` setzt ihn auf `EvccIntegration::status()`,
//! hier eine Attrappe mit stellbarem Poll-Zustand):
//! * evcc-Ladepunkt lädt (> 100 W, frischer Zustand) + Heizstab mit `plan.pauseWhileEvCharging`
//!   → 0 W mit `reason:"ev_charging"` (Node `eos-device-bridge.js:209–224`);
//! * evcc lädt nicht (`charging:false`) → normale PV-Regelung (900 W Überschuss);
//! * veralteter Poll-Zustand (> 3 min) → `None` (unbekannt) → normale PV-Regelung (Node-Fail-safe).
//!
//! Der dritte Test (`wallbox_vorrang_ueber_dienste_und_geraete_bruecke_port`) geht über den **echten
//! Dienst-Start**: `dvhub_optimizer::services(&ctx)` aufrufen, den Dienst `eos_device_bridge` starten und
//! den Vorrang über den dabei installierten Port `device_bridge` (`apply()`) belegen — eine
//! Entverdrahtung in `DeviceBridgeService::start`/`services()` (fehlende Wallbox-Quelle oder fehlender
//! Port) macht ihn rot (Prüfbefund vom 10.12.).
//!
//! Rot vor dem Anschluss: `ev_charging_source`/`with_ev_charging_source` gab es nicht —
//! `DeviceBridgeService::start` setzte `.with_ev_charging(|| None)` und der Heizstab hätte beim
//! Autoladen weitergeregelt.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::ports::VehicleView;
use dvhub_core::ports::devices::DeviceBridgeIo;
use dvhub_core::ports::{ApplianceInput, ForecastKind, ForecastSlot, ForecastSource, MqttHubPort};
use dvhub_devices::device_actuator::ActuatorIo;
use dvhub_optimizer::eos_config_sync::OhmConfigSync;
use dvhub_optimizer::eos_device_bridge::{EosDeviceBridge, ev_charging_source};
use dvhub_optimizer::eos_run_trigger::EOS_RUN_TIMEOUT_MS;
use dvhub_optimizer::eos_service::EosService;
use dvhub_optimizer::ohm_engine::OhmEngine;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const NOW_MS: i64 = 1_700_000_000_000;

fn test_ctx(cfg_v: Value) -> dvhub_core::Ctx {
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = cfg_v.clone();
    lc.effective_config = cfg_v;
    dvhub_core::Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(NOW_MS)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p09-heizstab-{}", std::process::id()))),
    )
}

/// Heizstab mit `plan.pauseWhileEvCharging: true` (Fixture wie der vorhandene Test).
fn heizstab_ev() -> Value {
    json!({
        "id": "elwa", "name": "Elwa THG", "schedulable": true, "kind": "modulating",
        "plan": {"maxPowerW": 1400, "minPowerW": 400, "pauseWhileEvCharging": true},
        "endpoint": {"type": "mqtt_expose"}
    })
}

/// Heizstab wie [`heizstab_ev`], aber mit `maxPowerW: 2000`: bei 900 W PV-Überschuss stellt Takt 1
/// 900 W ein, und ein zweiter, höherer Überschuss im nächsten Takt stellt den neuen Sollwert 1400 W —
/// so misst der Beleg, ob die Tagesenergie mit dem NEUEN Sollwert oder der gehaltenen Leistung zählt.
fn heizstab_ev_max2000() -> Value {
    json!({
        "id": "elwa", "name": "Elwa THG", "schedulable": true, "kind": "modulating",
        "plan": {"maxPowerW": 2000, "minPowerW": 400, "pauseWhileEvCharging": true},
        "endpoint": {"type": "mqtt_expose"}
    })
}

/// Attrappen-Endpunkt wie der vorhandene Test: zeichnet `(topic, payload, retain)` auf.
#[derive(Default)]
struct FakeIo(Mutex<Vec<(String, String, bool)>>);

#[async_trait]
impl ActuatorIo for FakeIo {
    async fn set_device_output(&self, _id: &str, _on: bool) -> Option<Value> {
        None
    }
    async fn publish(&self, topic: &str, payload: &str, retain: bool) -> Result<(), String> {
        self.0.lock().unwrap().push((topic.to_string(), payload.to_string(), retain));
        Ok(())
    }
    fn prefix(&self) -> String {
        "dvhub".into()
    }
}

fn log_of(io: &FakeIo) -> Vec<(String, String, bool)> {
    io.0.lock().unwrap().clone()
}

/// Attrappen-Endpunkt, ab dem zweiten Stellbefehl jeden Publish fehlschlagen lässt — der Schalt-Beleg für
/// den Fall „das Schalten schlägt fehl“ (Node eos-device-bridge.js:234: die alte Leistung bleibt dann
/// „gehalten“ und zählt weiter). Takt 1 funktioniert (Publishes Nr. 0, 1); Takt 2 scheitert an Publish
/// Nr. 2 und Takt 3 an Publish Nr. 3 — je Befehl sendet `mqtt_expose` zwei Topics (Leistung + ON/OFF)
/// und bricht nach dem ersten fehlgeschlagenen Publish ab, deshalb verbraucht ein Takt nur einen Aufruf.
#[derive(Default)]
struct FailIo(Mutex<(usize, Vec<(String, String, bool)>)>);

#[async_trait]
impl ActuatorIo for FailIo {
    async fn set_device_output(&self, _id: &str, _on: bool) -> Option<Value> {
        None
    }
    async fn publish(&self, topic: &str, payload: &str, retain: bool) -> Result<(), String> {
        let mut g = self.0.lock().unwrap();
        let n = g.0;
        g.0 += 1;
        if n == 2 || n == 3 {
            return Err("mqtt_publish_testfehler".into());
        }
        g.1.push((topic.to_string(), payload.to_string(), retain));
        Ok(())
    }
    fn prefix(&self) -> String {
        "dvhub".into()
    }
}

/// Port `device_bridge_io` für diese Beleg-Tests (die Brücke holt ihren I/O-Anteil je Aufruf frisch
/// über `ctx.ports.device_bridge_io.get()`): reicht `actuate` 1:1 an den im Test injizierten Attrappen-Aktor
/// weiter (`dvhub-devices` ist Test-Abhängigkeit) und `command_key`/`schedulable_devices`/`heater_power_w`
/// an die echten `dvhub_devices`-Umsetzungen (`device_actuator`/`device_schedulable`/
/// `device_modulating_heater`); `ev_charging` baut die Probe über die Umsetzung in `dvhub-devices`
/// [`dvhub_devices::bridge_io_port::DevicesBridgeIo`] aus dem Test-Ctx (Port `vehicle_view` =
/// [`FakeVehicle`]). Die Produktiv-Verdrahtung ist `dvhub_devices::services(ctx)` — der Dienst-Start-Test
/// unten installiert [`dvhub_devices::bridge_io_port::DevicesBridgeIo`] direkt.
struct IoPort {
    io: Arc<dyn ActuatorIo>,
    ctx: dvhub_core::Ctx,
}

#[async_trait]
impl DeviceBridgeIo for IoPort {
    fn available(&self) -> bool {
        true
    }
    async fn actuate(&self, device: &Value, command: &Value) -> Value {
        dvhub_devices::device_actuator::apply(&*self.io, device, command).await
    }
    fn command_key(&self, device: &Value, command: &Value) -> String {
        dvhub_devices::device_actuator::command_key(device, command)
    }
    fn schedulable_devices(&self, cfg: &Value) -> (Vec<Value>, Vec<Value>) {
        dvhub_devices::device_schedulable::load_schedulable_devices(cfg)
    }
    fn heater_power_w(&self, args: &Value, now_ms: f64) -> Value {
        dvhub_devices::device_modulating_heater::compute_heater_power_w(args, now_ms)
    }
    async fn ev_charging(&self, now_ms: f64) -> Value {
        dvhub_devices::bridge_io_port::DevicesBridgeIo::new(self.ctx.clone()).ev_charging(now_ms).await
    }
}

/// Installiert die Port-Umsetzung [`IoPort`] für den Attrappen-Aktor des Tests.
fn install_io_port(ctx: &dvhub_core::Ctx, io: Arc<dyn ActuatorIo>) {
    ctx.ports.device_bridge_io.install(Arc::new(IoPort { io, ctx: ctx.clone() }) as Arc<dyn DeviceBridgeIo>);
}

/// Fahrzeug-/Wallbox-Sicht, wie `dvhub-devices` sie einsetzt (`HubVehicleView`): hier mit stellbarem evcc-Poll-Zustand.
/// Der Port `vehicle_view` ist die einzige externe Quelle von [`ev_charging_source`].
#[derive(Default)]
struct FakeVehicle(Mutex<Option<Value>>);

impl VehicleView for FakeVehicle {
    fn evcc_status(&self) -> Option<Value> {
        self.0.lock().unwrap().clone()
    }
}

/// evcc-Poll-Zustand in der Form von `EvccIntegration::status()` (Node `ctx.evccIntegration.getStatus()`):
/// `loadpoints[].chargePowerW` in W, `lastPolledAt` in ms — die Probe (`services/wallbox/ev-charging.js`)
/// hält mehr als 3 min alte Zustände für veraltet und antwortet dann `None` (unbekannt).
fn evcc_status(charging: bool, power_w: f64, last_polled_at: i64) -> Value {
    json!({
        "url": "http://10.0.0.9:7070",
        "charging": charging,
        "lastPolledAt": last_polled_at,
        "lastError": Value::Null,
        "loadpoints": [{"id": 1, "charging": charging, "chargePowerW": power_w}],
    })
}

/// Pflicht-Beleg (A-P09-26): Wallbox-Vorrang über die echte Dienst-Quelle — Heizstab mit
/// `pauseWhileEvCharging` bekommt 0 W (`reason:"ev_charging"`) solange ein evcc-Ladepunkt lädt
/// (> 100 W); lädt er nicht oder ist der Zustand unbekannt (veraltet), regelt er normal weiter.
#[tokio::test]
async fn wallbox_vorrang_geht_auf_die_produktionsquelle() {
    let ctx = test_ctx(json!({"devices": [heizstab_ev()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    vw.set(json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let evcc = Arc::new(FakeVehicle::default());
    *evcc.0.lock().unwrap() = Some(evcc_status(true, 1400.0, NOW_MS));
    ctx.ports.vehicle_view.install(Arc::clone(&evcc) as Arc<dyn VehicleView>);
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>)
        .with_read_only(|| false)
        .with_ev_charging_source(ev_charging_source(&ctx));

    // (1) Wallbox lädt (Ladepunkt 1400 W > 100 W, frischer Zustand): trotz 900 W PV-Überschuss
    //     0 W mit `reason:"ev_charging"` (Node `eos-device-bridge.js:209–224`).
    let res = bridge.tick().await;
    assert_eq!(res["status"], json!([{ "id": "elwa", "kind": "modulating", "powerW": 0, "reason": "ev_charging", "ok": true }]), "{res}");
    let plan = bridge.state()["optimizer"]["devicePlan"].clone();
    assert_eq!(plan[0]["reason"], json!("ev_charging"), "{plan}");
    assert_eq!(plan[0]["powerW"], json!(0), "{plan}");
    let log = log_of(&io);
    assert!(log.contains(&("dvhub/device/elwa/desired_power_w".to_string(), "0".to_string(), true)), "{log:?}");

    // (2) Wallbox lädt nicht (`charging:false`): normale PV-Regelung — 900 W Überschuss.
    *evcc.0.lock().unwrap() = Some(evcc_status(false, 0.0, NOW_MS));
    let res2 = bridge.tick().await;
    assert_eq!(res2["status"][0]["powerW"], json!(900), "{res2}");
    assert_eq!(res2["status"][0]["reason"], json!("surplus_follow"), "{res2}");

    // (3) Unbekannt wie Node: Poll-Zustand veraltet (> 3 min) → `None` → normal weiterreguliert.
    //     Der Wert folgt der Node-Regel `surplusW` (eos-device-bridge.js :38–62): PV-Überschuss **plus
    //     die eigene Heizleistung** (`pvToGrid + own − Import − Entladung`) — derselbe Effekt trägt den
    //     Dedup-Fall des vorhandenen Tests `eos_device_bridge.rs` („PV fällt auf 0, aber die eigene
    //     Leistung (900 W) zählt als Überschuss mit → weiter 900 W“). Der Heizstab lief in (2) mit 900 W,
    //     also 900 (PV) + 900 (own) = 1800 → auf `maxPowerW` 1400 geklemmt. Bewiesen ist hier: `None`
    //     ⇒ KEIN `ev_charging` (sonst 0 W), sondern normale Regelung mit `reason:"surplus_follow"`.
    *evcc.0.lock().unwrap() = Some(evcc_status(true, 1400.0, NOW_MS - 4 * 60_000));
    let res3 = bridge.tick().await;
    assert_eq!(res3["status"][0]["powerW"], json!(1400), "{res3}");
    assert_eq!(res3["status"][0]["reason"], json!("surplus_follow"), "{res3}");
}

/// Ctx mit eigener (stellbarer) Wanduhr und eigener Konfig — der Tageswechsel-Test springt über einen Tag.
fn test_ctx_mit_uhr(cfg_v: Value, clock: Arc<dvhub_core::FakeClock>) -> dvhub_core::Ctx {
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = cfg_v.clone();
    lc.effective_config = cfg_v;
    dvhub_core::Ctx::for_tests(
        lc,
        clock,
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p09-heizstab-{}", std::process::id()))),
    )
}

/// Prognose-Port für den Push-Pfad von [`EosService::push`]: leer, aber vorhanden — erst dann läuft
/// `eos_push::push_once` bis an die Heizstab-Reservierung heran (`eos_push.rs:409`, `deliveredToday`).
struct FakeForecast;

#[async_trait]
impl ForecastSource for FakeForecast {
    fn slots(&self, _k: ForecastKind, _f: i64, _t: i64) -> Vec<ForecastSlot> {
        Vec::new()
    }
    async fn forecast_response(&self) -> Option<Value> {
        Some(json!({"price": {"slots": []}, "pv": {"slots": []}, "load": {"slots": []}}))
    }
    fn version(&self) -> u64 {
        1
    }
}

/// Heizstab-Reservierungs-Port: zeichnet die Eingabe von `reserveHeaterLoad` auf —
/// dort liegt das, was Node `heater-load-reservation.js` aus dem gemeinsamen `state` liest (`deliveredToday`).
#[derive(Default)]
struct CaptureAppliance(Mutex<Option<Value>>);

impl ApplianceInput for CaptureAppliance {
    fn reserve_heater_load(&self, _cfg: &Value, input: &Value) -> Option<Value> {
        *self.0.lock().unwrap() = Some(input.clone());
        None
    }
}

/// Pflicht-Beleg Abschnitt (b) (A-P09-26/N1; Node `trackHeaterEnergy`, eos-device-bridge.js:78–107,
/// Verbrauch `heater-load-reservation.js`): die Tagesenergie je Heizstab
/// (`state.optimizer.heaterEnergyToday[id] = {date, wh}`) wächst über mehrere Takte, der Tageswechsel
/// rechnet in der eingestellten Zeitzone (`schedule.timezone` → `optimizer.timezone`, Node :234; hier Europe/Helsinki — `NOW_MS` ist in UTC/Berlin
/// noch 2023-11-14, in Helsinki bereits 2023-11-15) und setzt `wh` auf 0; die Reservierung liest den Stand
/// wie Node über das gemeinsame `state` (`EosService::push` → `eos_push.rs:409` `deliveredToday`).
/// Rot vor dem Anschluss: `heaterEnergyToday` gab es in der Brücke nicht (N1) — der Store blieb leer und
/// `eos_push` sah für die Reservierung immer `null` (EOS vorhält den Tagesbedarf voll).
#[tokio::test]
async fn tagesenergie_der_heizstaete_waechst_und_springt_beim_tageswechsel_auf_null() {
    let clock = Arc::new(dvhub_core::FakeClock::new(NOW_MS));
    let ctx = test_ctx_mit_uhr(
        json!({"schedule": {"timezone": "Europe/Helsinki"}, "optimizer": {}, "devices": [heizstab_ev()]}),
        Arc::clone(&clock),
    );
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    vw.set(json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    // Geteilter Store wie `lib.rs` `services()` ihn teilt (`OptimizerService::heater_energy`).
    let store = Arc::new(Mutex::new(None));
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>)
        .with_read_only(|| false)
        .with_heater_energy_store(Arc::clone(&store));

    // Takt 1 (UTC 2023-11-14T22:13:20 = Helsinki 2023-11-15T01:13): Tag in Helsinki — der UTC-/Berlin-Tag
    // (2023-11-14) wäre ein anderer; Erster Takt zählt 0 Wh (keine Zeit seit dem letzten Takt).
    let res = bridge.tick().await;
    assert_eq!(res["status"][0]["powerW"], json!(900), "{res}");
    let tag = json!({"elwa": {"date": "2023-11-15", "wh": 0}});
    assert_eq!(*store.lock().unwrap(), Some(tag.clone()), "{store:?}");
    assert_eq!(bridge.state()["optimizer"]["heaterEnergyToday"], tag);

    // Takt 2/3 (+60 s je Takt): die eigene Heizleistung zählt in `surplusW` als Übersschuss mit
    // (Muster des Dedup-Falls in `eos_device_bridge.rs`: „PV fällt auf 0, aber die eigene Leistung zählt
    // als Übersschuss mit → weiter 900 W“) — der Heizstab läuft stabil mit 900 W weiter, +15 Wh je Takt.
    vw.set(json!({"solarToGridW": 0, "gridImportW": 0, "batteryDischargeW": 0}));
    clock.set(NOW_MS + 60_000);
    let res2 = bridge.tick().await;
    assert_eq!(res2["status"][0]["powerW"], json!(900), "{res2}");
    assert_eq!(*store.lock().unwrap(), Some(json!({"elwa": {"date": "2023-11-15", "wh": 15}})), "{store:?}");
    clock.set(NOW_MS + 120_000);
    let res3 = bridge.tick().await;
    assert_eq!(res3["status"][0]["powerW"], json!(900), "{res3}");
    let stand = json!({"elwa": {"date": "2023-11-15", "wh": 30}});
    assert_eq!(*store.lock().unwrap(), Some(stand.clone()), "{store:?}");

    // Die Reservierung nutzt den Stand wie Node (gemeinsames `state`-Objekt): ein Push des
    // Optimierer-Dienstes legt den geteilten Store als `optimizer.heaterEnergyToday` in den Push-Zustand;
    // `eos_push.rs:409` reicht ihn als `deliveredToday` an `reserveHeaterLoad` (Port `appliances`).
    ctx.ports.forecast.install(Arc::new(FakeForecast) as Arc<dyn ForecastSource>);
    let ap = Arc::new(CaptureAppliance::default());
    ctx.ports.appliances.install(Arc::clone(&ap) as Arc<dyn ApplianceInput>);
    let engine = Arc::new(OhmEngine::new(NOW_MS));
    let sync = Arc::new(OhmConfigSync::new(ctx.clone(), engine.clone()));
    let eos = EosService::with_heater_energy(
        ctx.clone(),
        engine,
        sync,
        Arc::new(Mutex::new(None)),
        Arc::new(Mutex::new(None)),
        Arc::new(Mutex::new(None)),
        Arc::clone(&store),
        EOS_RUN_TIMEOUT_MS,
    );
    eos.push().await;
    let input = ap.0.lock().unwrap().clone().expect("reserveHeaterLoad wurde aufgerufen");
    assert_eq!(input["deliveredToday"], stand, "{input}");

    // Tageswechsel in der eingestellten Zeitzone: 2023-11-15T22:03:20Z ist in Helsinki bereits
    // 2023-11-16T00:03 (in UTC/Berlin noch 2023-11-15) → die Zählung springt auf {date: 2023-11-16, wh: 0}.
    // Kein Überschuss (Netzbezug 5000 W, eigener Bezug zählt in `surplusW` mit) → Sollwert 0 W. Wie Node
    // (`book[id] = {date, wh: 0}` und danach `book[id].wh += …`) zählt das Intervall (auf 2 min geklemmt, mit
    // der gehaltenen 900 W) noch auf den neuen Eintrag: 900 W · 120 s = 30 Wh.
    vw.set(json!({"solarToGridW": 0, "gridImportW": 5000, "batteryDischargeW": 0}));
    clock.set(NOW_MS + 85_800_000);
    let res4 = bridge.tick().await;
    assert_eq!(res4["status"][0]["powerW"], json!(0), "{res4}");
    let null = json!({"elwa": {"date": "2023-11-16", "wh": 30}});
    assert_eq!(*store.lock().unwrap(), Some(null.clone()), "{store:?}");
    assert_eq!(bridge.state()["optimizer"]["heaterEnergyToday"], null);
}

/// Senke ohne Gerät für das schreibbare Tor — wie `dvhub-watch/tests/poll_takt.rs` (`Leer`): der
/// MQTT-Aktor schreibt nicht über die Senke, sondern über seinen Sendeaufruf (`CtxActuatorIo` →
/// [`dvhub_devices::device_actuator`], `RawCall::send`); die Senke wird nie angefasst.
struct Leer;

impl dvhub_gate::Sink for Leer {
    async fn write(&self, _: &dvhub_gate::WireOp) -> Result<(), dvhub_gate::SinkError> {
        Err(dvhub_gate::SinkError::NotSent("kein Gerät".into()))
    }
    async fn read_back(&self, _: &str, _: &str) -> dvhub_gate::ReadBack {
        dvhub_gate::ReadBack::Unsupported
    }
}

impl dvhub_gate::EventOut for Leer {
    fn emit(&self, _: &dvhub_record::write::WriteEvent) {}
}

/// MQTT-Hub-Attrappe (Port `mqtt_hub`): verbunden, zeichnet `(topic, payload, retain)` auf —
/// so sieht der Test, was die Brücke des Dienstes durchs Tor wirklich veröffentlicht (Node `ctx.mqttHub`).
#[derive(Default)]
struct FakeHub(Mutex<Vec<(String, String, bool)>>);

impl MqttHubPort for FakeHub {
    fn connected(&self) -> bool {
        true
    }
    fn publish(&self, topic: &str, payload: Vec<u8>, _qos: u8, retain: bool) {
        self.0.lock().unwrap().push((topic.to_string(), String::from_utf8_lossy(&payload).into_owned(), retain));
    }
}

/// Pflicht-Beleg über den **echten Dienst-Start** (A-P09-26; Prüfbefund vom 10.12.): `services(&ctx)`
/// aufrufen, den Dienst `eos_device_bridge` starten und den Wallbox-Vorrang über den vom Dienst
/// installierten Port `device_bridge` (`apply()` = `tick({force:true})`, Node `ctx.eosDeviceBridge.apply()`) belegen.
/// Rot bei jeder Entverdrahtung des Startwegs: fehlt `.with_ev_charging_source(ev_charging_source(&ctx))`
/// in `DeviceBridgeService::start`, regelt der Heizstab bei ladender Wallbox normal weiter (900 W,
/// `surplus_follow` statt 0 W/`ev_charging`); fehlt das `ctx.ports.device_bridge.install(…)` dort oder der
/// Dienst in `services()`, antwortet der Port Leer (`Null`) — beide Fälle schlagen hier rot.
#[tokio::test]
async fn wallbox_vorrang_ueber_dienste_und_geraete_bruecke_port() {
    let mut ctx = test_ctx(json!({"devices": [heizstab_ev()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    vw.set(json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let evcc = Arc::new(FakeVehicle::default());
    *evcc.0.lock().unwrap() = Some(evcc_status(true, 1400.0, NOW_MS));
    ctx.ports.vehicle_view.install(Arc::clone(&evcc) as Arc<dyn VehicleView>);
    let hub = Arc::new(FakeHub::default());
    ctx.ports.mqtt_hub.install(Arc::clone(&hub) as Arc<dyn MqttHubPort>);
    // Schreibbares Tor (Vorgabe von `Ctx::for_tests` ist das Nur-Lese-Tor — die Brücke würde dann
    // `skipped:"read_only"`; Muster wie `dvhub-watch/tests/poll_takt.rs:44`). Die Stufe `devices` ist
    // freigegeben, damit der Aktor des Dienstes durchs Tor veröffentlichen darf (Endpunkt `mqtt_expose`).
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: [dvhub_gate::TargetClass::Devices].into_iter().collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    let clock = dvhub_core::FakeClock::new(NOW_MS);
    ctx.gate = Arc::new(dvhub_gate::Gate::new(Leer, clock.clone(), Arc::new(Leer), settings, dvhub_gate::Policies::default()));

    // Der echte Startweg: `services()` liefert den Dienst, `start` verdrahtet die Wallbox-Quelle und
    // setzt den Port `device_bridge` (Node server.js: `createEosDeviceBridge({…})` + `bridge.start()`).
    let svcs = dvhub_optimizer::services(&ctx);
    let bridge_svc = svcs.iter().find(|s| s.name() == "eos_device_bridge").expect("Dienst eos_device_bridge in services()");
    Arc::clone(bridge_svc).start(ctx.clone()).await.expect("Dienst-Start");
    // Wie `dvhub_devices::services(ctx)` (`lib.rs`): die Umsetzung des I/O-Ports in `dvhub-devices` in den Slot — vor dem
    // ersten `apply()`, damit die Brücke den echten Weg (CtxActuatorIo durchs Tor) sieht.
    ctx.ports
        .device_bridge_io
        .install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())) as Arc<dyn DeviceBridgeIo>);

    // (1) Wallbox lädt (1400 W > 100 W, frischer Zustand): über den Port `device_bridge` bekommt der
    //     Heizstab trotz 900 W PV-Überschuss 0 W mit `reason:"ev_charging"` — und der Endpunkt bekommt
    //     den Sollwert 0 W durchs Tor (mqtt_expose, retained wie Node).
    let res = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res["status"], json!([{ "id": "elwa", "kind": "modulating", "powerW": 0, "reason": "ev_charging", "ok": true }]), "{res}");
    let st = ctx.ports.device_bridge.get().status();
    assert_eq!(st["devices"][0]["reason"], json!("ev_charging"), "{st}");
    let hublog = hub.0.lock().unwrap().clone();
    assert!(hublog.contains(&("dvhub/device/elwa/desired_power_w".to_string(), "0".to_string(), true)), "{hublog:?}");

    // (2) Wallbox lädt nicht (`charging:false`): über denselben Port normale PV-Regelung (900 W).
    *evcc.0.lock().unwrap() = Some(evcc_status(false, 0.0, NOW_MS));
    let res2 = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res2["status"][0]["powerW"], json!(900), "{res2}");
    assert_eq!(res2["status"][0]["reason"], json!("surplus_follow"), "{res2}");
    let hublog = hub.0.lock().unwrap().clone();
    assert!(hublog.contains(&("dvhub/device/elwa/desired_power_w".to_string(), "900".to_string(), true)), "{hublog:?}");
}

/// Pflicht-Beleg der Nachbesserung 1 (10.12.; Node eos-device-bridge.js:234): die Tagesenergie zählt die
/// vergangene Zeit mit der zuletzt **erfolgreich gestellten** Leistung (`lastPower`) — VOR dem Schalten —,
/// nicht mit dem neuen Sollwert. Takt 1 stellt 900 W ein (900 W Überschuss), 60 s später (Takt 2) stellt
/// der Regler 2000 W ein: das vergangene Intervall zählt mit der gehaltenen Leistung 900 W ⇒ exakt
/// 900·60/3600 = 15 Wh. Vor der Nachbesserung zählte der Takt 2 mit dem neuen Sollwert und kam auf
/// 2000·60/3600 ≈ 33,3 Wh („33,3 Wh statt 15“ im Ledger — die Sache ist der Sollwert- statt
/// Halte-Wert-Fehler); der geforderte Stand ist hier die exakte 15 Wh.
#[tokio::test]
async fn tagesenergie_zaehlt_mit_gehaltener_leistung_nicht_mit_neuem_sollwert() {
    let clock = Arc::new(dvhub_core::FakeClock::new(NOW_MS));
    let ctx = test_ctx_mit_uhr(
        json!({"schedule": {"timezone": "Europe/Helsinki"}, "optimizer": {}, "devices": [heizstab_ev_max2000()]}),
        Arc::clone(&clock),
    );
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    vw.set(json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let store = Arc::new(Mutex::new(None));
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>)
        .with_read_only(|| false)
        .with_heater_energy_store(Arc::clone(&store));

    // Takt 1: 900 W Überschuss → stellt 900 W ein; erster Takt zählt nichts (keine Zeit seit dem letzten).
    let res = bridge.tick().await;
    assert_eq!(res["status"][0]["powerW"], json!(900), "{res}");
    assert_eq!(*store.lock().unwrap(), Some(json!({"elwa": {"date": "2023-11-15", "wh": 0}})), "{store:?}");

    // Takt 2 (+60 s): neuer Gesamtüberschuss 2000 W (1100 PV + 900 own) → neuer Sollwert 2000 W
    // (an maxPowerW 2000 nicht geklemmt). Gezählt wird das vergangene Intervall mit der gehaltenen
    // Leistung 900 W ⇒ 900·60/3600 = 15 Wh.
    vw.set(json!({"solarToGridW": 1100, "gridImportW": 0, "batteryDischargeW": 0}));
    clock.set(NOW_MS + 60_000);
    let res2 = bridge.tick().await;
    assert_eq!(res2["status"][0]["powerW"], json!(2000), "{res2}");
    assert_eq!(res2["status"][0]["ok"], json!(true), "{res2}");
    assert_eq!(*store.lock().unwrap(), Some(json!({"elwa": {"date": "2023-11-15", "wh": 15}})), "{store:?}");
}

/// Pflicht-Beleg der Nachbesserung 1 (10.12.), Fehlerfall: schlägt das Schalten fehl (Endpunkt-Fehler),
/// bleibt die alte Leistung die „gehaltene“ (Node eos-device-bridge.js:234 — `lastPower` wird nur bei
/// Erfolg gesetzt) und zählt weiter. Takt 1 stellt 900 W ein; Takt 2 versucht 1400 W, der Endpunkt
/// antwortet mit einem Fehler → das vergangene Intervall zählt trotzdem mit der gehaltenen 900 W
/// (nicht mit dem fehlgeschlagenen Sollwert 1400 W); Takt 3 zählt erneut 15 Wh.
#[tokio::test]
async fn tagesenergie_blaebt_beim_schaltfehler_die_alte_leistung_weiter() {
    let clock = Arc::new(dvhub_core::FakeClock::new(NOW_MS));
    let ctx = test_ctx_mit_uhr(
        json!({"schedule": {"timezone": "Europe/Helsinki"}, "optimizer": {}, "devices": [heizstab_ev_max2000()]}),
        Arc::clone(&clock),
    );
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    vw.set(json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    // Der zweite Stellbefehl (Takt 2, Sollwert 1400 W) scheitert an Publish Nr. 2 (mqtt_expose sendet je
    // Befehl Leistung + ON/OFF, bricht aber nach dem ersten fehlgeschlagenen Publish ab); Takt 3 kommt an
    // Publish Nr. 3 und schlägt dort ebenfalls fehl.
    let io = Arc::new(FailIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let store = Arc::new(Mutex::new(None));
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>)
        .with_read_only(|| false)
        .with_heater_energy_store(Arc::clone(&store));

    // Takt 1: 900 W erfolgreich stellen (das ist die „gehaltene“ Leistung).
    let res = bridge.tick().await;
    assert_eq!(res["status"][0]["powerW"], json!(900), "{res}");
    assert_eq!(res["status"][0]["ok"], json!(true), "{res}");

    // Takt 2 (+60 s): neuer Gesamtüberschuss 1400 W (500 PV + 900 own) → Sollwert 1400 W, aber das
    // Schalten schlägt fehl → `ok:false`. Gezählt wird das vergangene Intervall mit der gehaltenen
    // 900 W ⇒ 15 Wh (vor der Nachbesserung: 1400 W → 23,3 Wh).
    vw.set(json!({"solarToGridW": 500, "gridImportW": 0, "batteryDischargeW": 0}));
    clock.set(NOW_MS + 60_000);
    let res2 = bridge.tick().await;
    assert_eq!(res2["status"][0]["powerW"], json!(1400), "{res2}");
    assert_eq!(res2["status"][0]["ok"], json!(false), "{res2}");
    assert_eq!(*store.lock().unwrap(), Some(json!({"elwa": {"date": "2023-11-15", "wh": 15}})), "{store:?}");

    // Takt 3 (+120 s): schlägt mit Publish Nr. 3 ebenfalls fehl; das Fehlschlagen ändert nichts an der
    // Zählung — das Intervall zählt erneut mit der gehaltenen 900 W (die nie auf 1400 gewechselt ist)
    // → 30 Wh.
    clock.set(NOW_MS + 120_000);
    let res3 = bridge.tick().await;
    assert_eq!(res3["status"][0]["powerW"], json!(1400), "{res3}");
    assert_eq!(*store.lock().unwrap(), Some(json!({"elwa": {"date": "2023-11-15", "wh": 30}})), "{store:?}");
}

/// Pflicht-Beleg der Nachbesserung 2 (10.12.; Node eos-device-bridge.js:209–224): im Wallbox-Vorrang
/// macht der Zweig `continue` — die Tagesenergie zählt GAR NICHTS (auch nicht den 0-W-Sollwert). Nach
/// Ende des Vorrangs bleibt der Zählstand unverändert (die „gehaltene“ Leistung ist der 0-W-Befehl des
/// Vorrangs).
#[tokio::test]
async fn ev_vorrang_zaehlt_nichts() {
    let clock = Arc::new(dvhub_core::FakeClock::new(NOW_MS));
    let ctx = test_ctx_mit_uhr(
        json!({"schedule": {"timezone": "Europe/Helsinki"}, "optimizer": {}, "devices": [heizstab_ev()]}),
        Arc::clone(&clock),
    );
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    vw.set(json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let evcc = Arc::new(FakeVehicle::default());
    ctx.ports.vehicle_view.install(Arc::clone(&evcc) as Arc<dyn VehicleView>);
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let store = Arc::new(Mutex::new(None));
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>)
        .with_read_only(|| false)
        .with_heater_energy_store(Arc::clone(&store))
        .with_ev_charging_source(ev_charging_source(&ctx));

    // Takt 1 ohne Autolade: stellt 900 W ein.
    *evcc.0.lock().unwrap() = Some(evcc_status(false, 0.0, NOW_MS));
    let res = bridge.tick().await;
    assert_eq!(res["status"][0]["powerW"], json!(900), "{res}");

    // Takt 2 (+60 s) mit Autolade (1400 W > 100 W, frischer Zustand): Vorrang → 0 W, `ev_charging`
    // (0 W wird hier neu gestellt — Takt 1 hatte 900 W gestellt), und der Zählstand bleibt beim
    // Nichts von Takt 1.
    *evcc.0.lock().unwrap() = Some(evcc_status(true, 1400.0, NOW_MS + 60_000));
    clock.set(NOW_MS + 60_000);
    let res2 = bridge.tick().await;
    assert_eq!(res2["status"][0]["powerW"], json!(0), "{res2}");
    assert_eq!(res2["status"][0]["reason"], json!("ev_charging"), "{res2}");
    // Vor der Nachbesserung zählt der EV-Zweig den 0-W-Sollwert mit (Markierung des Tags) und setzt
    // damit einen Zähl-Eintrag — hier bleibt er unangetastet (Nichts, wh 0).
    assert_eq!(*store.lock().unwrap(), Some(json!({"elwa": {"date": "2023-11-15", "wh": 0}})), "{store:?}");

    // Takt 3 (+120 s), Autolade Ende: normale Regelung weiter (900 W: 900 PV + 0 own). Der Zähler
    // wächst NICHT: die „gehaltene“ Leistung ist seit dem 0-W-Befehl des Vorrangs 0 W, und das
    // Intervall Takt 2→3 zählt demnach nichts (so Node: `lastPower` folgt dem letzten Erfolg).
    *evcc.0.lock().unwrap() = Some(evcc_status(false, 0.0, NOW_MS + 120_000));
    clock.set(NOW_MS + 120_000);
    let res3 = bridge.tick().await;
    assert_eq!(res3["status"][0]["reason"], json!("surplus_follow"), "{res3}");
    let stand = bridge.state()["optimizer"]["heaterEnergyToday"]["elwa"]["wh"].clone();
    assert_eq!(stand, json!(0), "EV-Vorrang zählt nichts: {stand}");
}

/// Node `lastHeaterTickMs` (eos-device-bridge.js:85, :239): wird nur am Ende eines normalen Takts gesetzt, nicht
/// im Lese-Modus und nicht im Not-Halt (die liefern vorher `skipped`). Ein übersprungener Takt verkürzt also das
/// Zählintervall des nächsten normalen Takts nicht: Takt 1 stellt 900 W (T0), Takt 2 (T0+60 s, Lese-Modus) und
/// Takt 3 (T0+90 s, Not-Halt) werden übersprungen, Takt 4 (T0+120 s) zählt 900 W · 120 s = 30 Wh. Rot davor:
/// `last_tick_at` wurde schon zu Beginn gesetzt, Takt 4 zählte nur 900 W · 30 s = 7,5 Wh.
#[tokio::test]
async fn uebersprungene_takte_verkuerzen_das_zaehlintervall_nicht() {
    let clock = Arc::new(dvhub_core::FakeClock::new(NOW_MS));
    let ctx = test_ctx_mit_uhr(
        json!({"schedule": {"timezone": "Europe/Helsinki"}, "optimizer": {}, "devices": [heizstab_ev()]}),
        Arc::clone(&clock),
    );
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    vw.set(json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let store = Arc::new(Mutex::new(None));
    let lese = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let l2 = Arc::clone(&lese);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>)
        .with_read_only(move || l2.load(std::sync::atomic::Ordering::SeqCst))
        .with_heater_energy_store(Arc::clone(&store));

    let res = bridge.tick().await;
    assert_eq!(res["status"][0]["powerW"], json!(900), "{res}");

    lese.store(true, std::sync::atomic::Ordering::SeqCst);
    clock.set(NOW_MS + 60_000);
    assert_eq!(bridge.tick().await["skipped"], json!("read_only"));
    lese.store(false, std::sync::atomic::Ordering::SeqCst);

    let cw = ctx.state.writer(dvhub_core::Slice::Ctrl).unwrap();
    cw.set(json!({"discretionaryWritesPaused": true}));
    clock.set(NOW_MS + 90_000);
    assert_eq!(bridge.tick().await["skipped"], json!("paused"));
    cw.set(json!({}));

    // Die eigene Heizleistung zählt als Überschuss mit: ohne weitere PV bleibt es bei 900 W.
    vw.set(json!({"solarToGridW": 0, "gridImportW": 0, "batteryDischargeW": 0}));
    clock.set(NOW_MS + 120_000);
    let res4 = bridge.tick().await;
    assert_eq!(res4["status"][0]["powerW"], json!(900), "{res4}");
    assert_eq!(*store.lock().unwrap(), Some(json!({"elwa": {"date": "2023-11-15", "wh": 30}})), "{store:?}");
}

/// S13-4 (Node `mypv-regulator.js:157` `trackEnergy` → `state.optimizer.heaterEnergyToday[id]`): Die Tagesenergie des
/// my-PV-Heizstabs (`dvhub-devices`, Bus-Befehl `heater_energy_today` an `devices`) landet in der Heizstab-Reservierung
/// (`deliveredToday`, Push) und im Status (Scheibe `optimizer.heaterEnergyToday`, nachgeführt ohne den nächsten
/// Push). Rot davor: der Befehl hatte keinen Abnehmer — `deliveredToday` und Status kannten nur die Brücke.
#[tokio::test]
async fn mypv_tagesenergie_landet_in_reservierung_und_status() {
    use dvhub_core::bus::Envelope;
    let ctx = test_ctx(json!({"optimizer": {}}));
    let mut inbox = ctx.bus.register("devices", 4).unwrap();
    tokio::spawn(async move {
        while let Some(Envelope { cmd, reply, .. }) = inbox.recv().await {
            assert_eq!(cmd.name, "heater_energy_today");
            if let Some(tx) = reply {
                let _ = tx.send(Ok(json!({"mypv-1": {"date": "2023-11-14", "wh": 1234.5}})));
            }
        }
    });
    ctx.ports.forecast.install(Arc::new(FakeForecast) as Arc<dyn ForecastSource>);
    let ap = Arc::new(CaptureAppliance::default());
    ctx.ports.appliances.install(Arc::clone(&ap) as Arc<dyn ApplianceInput>);
    let engine = Arc::new(OhmEngine::new(NOW_MS));
    let sync = Arc::new(OhmConfigSync::new(ctx.clone(), engine.clone()));
    // Die Brücke zählt einen eigenen (anderen) Heizstab in den geteilten Store.
    let store = Arc::new(Mutex::new(Some(json!({"elwa": {"date": "2023-11-14", "wh": 30}}))));
    let eos = EosService::with_heater_energy(
        ctx.clone(),
        engine,
        sync,
        Arc::new(Mutex::new(None)),
        Arc::new(Mutex::new(None)),
        Arc::new(Mutex::new(None)),
        Arc::clone(&store),
        EOS_RUN_TIMEOUT_MS,
    );
    eos.refresh_heater_energy().await;
    let beide = json!({"elwa": {"date": "2023-11-14", "wh": 30}, "mypv-1": {"date": "2023-11-14", "wh": 1234.5}});
    assert_eq!(ctx.state.get(dvhub_core::Slice::Optimizer)["heaterEnergyToday"], beide, "Status ohne Warten auf den Push");
    eos.push().await;
    let input = ap.0.lock().unwrap().clone().expect("reserveHeaterLoad wurde aufgerufen");
    assert_eq!(input["deliveredToday"], beide, "{input}");
}

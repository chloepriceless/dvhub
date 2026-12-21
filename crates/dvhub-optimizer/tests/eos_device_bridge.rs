//! EOS-Geräte-Brücke (`crates/dvhub-optimizer/src/eos_device_bridge.rs`, Node
//! `services/optimizer/eos-device-bridge.js` @84694cce): der Einstieg ist der Brücken-Takt
//! ([`EosDeviceBridge::tick`], wie Node `bridge.start()` den 30-s-Poller fährt). Beleg (Fall 1):
//! modulierendes Gerät + PV-Überschuss → `state.optimizer.devicePlan` enthält
//! `{device, kind:"modulating", powerW}` und der Endpunkt bekommt den Sollwert (Attrappen-Endpunkt
//! wie [`dvhub_devices`] `device_actuator::ActuatorIo` — hier eine Aufzeichnung statt MQTT).
//!
//! Rot vor der Portierung: die Platzhalter-Datei setzt nie `devicePlan` und kennt keine Brücke.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::SliceWriter;
use dvhub_core::ports::devices::DeviceBridgeIo;
use dvhub_devices::device_actuator::ActuatorIo;
use dvhub_optimizer::eos_device_bridge::EosDeviceBridge;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const NOW_MS: i64 = 1_700_000_000_000;

/// Eigener Ordner je Ctx: die Brücke legt beim Beginn/Ende eines Laufs eine Zustandsdatei ab, parallele Tests dürfen
/// einander nicht beeinflussen.
fn unique_dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::env::temp_dir().join(format!("{tag}-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)))
}

fn test_ctx(cfg_v: Value) -> dvhub_core::Ctx {
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = cfg_v.clone();
    lc.effective_config = cfg_v;
    dvhub_core::Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(NOW_MS)),
        dvhub_core::Paths::for_tests(unique_dir("dvhub-p09-bridge")),
    )
}

/// Gerät-Fixture: `serde_json::json!` ist ab 1.0.157 nicht mehr `const`-fähig (Drops/to_value
/// sind nicht const), daher als Funktion statt `const HEIZSTAB`.
fn heizstab() -> Value {
    json!({
        "id": "elwa", "name": "Elwa THG", "schedulable": true, "kind": "modulating",
        "plan": {"maxPowerW": 1400, "minPowerW": 400}, "endpoint": {"type": "mqtt_expose"}
    })
}

/// Attrappen-Endpunkt: zeichnet `(topic, payload, retain)` auf, statt über MQTT zu veröffentlichen.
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

/// Port `device_bridge_io` für diese Beleg-Tests (die Brücke holt ihren I/O-Anteil je Aufruf frisch
/// über `ctx.ports.device_bridge_io.get()`): reicht die Aufrufe 1:1 an den im Test injizierten Attrappen-Aktor
/// weiter (`dvhub-devices` ist Test-Abhängigkeit). Die Produktiv-Verdrahtung ist `dvhub_devices::services(ctx)`
/// mit `bridge_io_port::DevicesBridgeIo` — gesehen in `eos_device_bridge_shelly.rs`.
struct IoPort {
    io: Arc<dyn ActuatorIo>,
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
}

/// Installiert die Port-Umsetzung [`IoPort`] für den Attrappen-Aktor des Tests.
fn install_io_port(ctx: &dvhub_core::Ctx, io: Arc<dyn ActuatorIo>) {
    ctx.ports.device_bridge_io.install(Arc::new(IoPort { io }) as Arc<dyn DeviceBridgeIo>);
}

/// Victron-Scheibe schreiben. Der [`SliceWriter`] wird einmal je Test-Ctx geholt und wiederverwendet
/// (`StateHub::writer` gewährt das Schreibrecht genau einmal je Scheibe, sonst `AlreadyClaimed`).
fn set_victron(w: &SliceWriter, v: Value) {
    w.set(v);
}

/// Fall (1): modulierendes Gerät + PV-Überschuss → `devicePlan` enthält `{device, kind, powerW}`
/// und der Endpunkt bekommt den Sollwert; Dedup wie Node (`commandKey`) und Fail-safe 0 W.
#[tokio::test]
async fn modulierendes_geraet_mit_pv_ueberschuss_setzt_sollwert_und_geraete_plan() {
    let ctx = test_ctx(json!({"devices": [heizstab()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false);

    let res = bridge.tick().await;
    assert_eq!(res["ok"], json!(true), "{res}");
    let at = dvhub_optimizer::jsv::iso(NOW_MS);
    assert_eq!(
        res["status"],
        json!([{ "id": "elwa", "kind": "modulating", "powerW": 900, "reason": "surplus_follow", "ok": true }]),
        "{res}"
    );
    // Zeile 243: state.optimizer.devicePlan = devicePlan.
    let plan = bridge.state()["optimizer"]["devicePlan"].clone();
    assert_eq!(plan, json!([{ "device": "elwa", "kind": "modulating", "powerW": 900, "reason": "surplus_follow", "at": at }]));
    // Zeile 243 im geteilten State: die Scheibe `optimizer`, die der Mobile-Publisher liest
    // (`crates/dvhub-mobile/src/mqtt_publisher.rs`, `build_optimizer_plan`: `opt.get("devicePlan")`).
    let shared = ctx.state.get(dvhub_core::Slice::Optimizer);
    assert_eq!(shared["devicePlan"], plan, "devicePlan muss in die `optimizer`-Scheibe gespiegelt werden");
    // Der Endpunkt bekommt den Sollwert (mqtt_expose: Leistung retained, dazu ON/OFF).
    let log = log_of(&io);
    assert!(log.contains(&("dvhub/device/elwa/desired_power_w".to_string(), "900".to_string(), true)), "{log:?}");
    assert!(log.contains(&("dvhub/device/elwa/desired".to_string(), "ON".to_string(), true)), "{log:?}");

    // Dedup: PV fällt auf 0, aber die eigene Leistung (900 W) zählt als Überschuss mit →
    // gleiches commandKey → kein zweiter Befehl (Node `lastCmd`).
    set_victron(&vw, json!({"solarToGridW": 0, "gridImportW": 0, "batteryDischargeW": 0}));
    let res2 = bridge.tick().await;
    assert_eq!(res2["status"][0]["powerW"], json!(900), "{res2}");
    assert_eq!(log_of(&io).len(), log.len(), "gleicher Sollwert → kein zweiter Befehl");

    // Netzbezug 900 W drosselt den Schein-Überschuss auf 0 (surplusW: `pvToGrid + own − Import`).
    set_victron(&vw, json!({"solarToGridW": 0, "gridImportW": 900, "batteryDischargeW": 0}));
    let res3 = bridge.tick().await;
    assert_eq!(res3["status"][0]["powerW"], json!(0), "{res3}");
    let plan3 = bridge.state()["optimizer"]["devicePlan"].clone();
    assert_eq!(plan3[0]["powerW"], json!(0), "{plan3}");
    let log3 = log_of(&io);
    assert!(log3.contains(&("dvhub/device/elwa/desired_power_w".to_string(), "0".to_string(), true)), "{log3:?}");
    assert!(log3.contains(&("dvhub/device/elwa/desired".to_string(), "OFF".to_string(), true)), "{log3:?}");
}

/// Fail-safe 0 W (Node `surplusW`, Zeilen 38–62): nichts über Fluss- oder Netzwert bekannt → kein
/// Überschuss angenommen, Sollwert 0 W am Endpunkt.
#[tokio::test]
async fn ohne_ueberfluss_quelle_geht_fail_safe_auf_null_watt() {
    let ctx = test_ctx(json!({"devices": [heizstab()]}));
    // Keine victron-/meter-Scheibe gesetzt (Null) — wie Node ohne Live-Flüsse.
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false);
    let res = bridge.tick().await;
    assert_eq!(res["ok"], json!(true), "{res}");
    let at = dvhub_optimizer::jsv::iso(NOW_MS);
    let plan = bridge.state()["optimizer"]["devicePlan"].clone();
    assert_eq!(plan, json!([{ "device": "elwa", "kind": "modulating", "powerW": 0, "reason": "surplus_follow", "at": at }]), "{plan}");
    let log = log_of(&io);
    assert!(log.contains(&("dvhub/device/elwa/desired_power_w".to_string(), "0".to_string(), true)), "{log:?}");
    assert!(log.contains(&("dvhub/device/elwa/desired".to_string(), "OFF".to_string(), true)), "{log:?}");
}

/// Gate wie Node: Nur-Lese-Tor → kein Takt (`skipped: "read_only"`), kein Plan, kein Befehl; ohne
/// Geräte bleibt der Plan leer (`devicePlan: []`, Node :174–177).
#[tokio::test]
async fn lese_modus_blockt_den_takt() {
    let ctx = test_ctx(json!({"devices": [heizstab()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    // Ohne `.with_read_only`: die Quelle ist das Tor — `Ctx::for_tests` trägt das Nur-Lese-Tor.
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let res = bridge.tick().await;
    assert_eq!(res, json!({"ok": false, "skipped": "read_only"}), "{res}");
    assert!(log_of(&io).is_empty());
    assert_eq!(bridge.state()["optimizer"], json!({}), "kein Plan im Nur-Lese-Takt");
}

/// Gate Not-Halt (Node :170–174: `state.ctrl.discretionaryWritesPaused === true` friert den ganzen
/// Takt ein — „Geraete bleiben im letzten Zustand, kein Schalten, auch nicht das Ausschalten
/// entfernter Geraete“; `actuate` (:128) sperrt ebenso): im Not-Halt `{skipped:"paused"}`, leerer
/// Attrappen-Endpunkt-Log (selbst `stopDropped` sendet nichts); nach dem Aufheben regelt der
/// nächste Takt normal weiter (Node :172–173).
#[tokio::test]
async fn not_halt_paused_blockt_den_takt_und_lasset_geraete_im_zustand() {
    let ctx = test_ctx(json!({"devices": [heizstab()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    // Not-Halt nur LESEN (Scheibe `ctrl`, Zustand lesen — nie umschalten): hier als Zustand gesetzt.
    let cw = ctx.state.writer(dvhub_core::Slice::Ctrl).unwrap();
    cw.set(json!({"discretionaryWritesPaused": true}));
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false);

    let res = bridge.tick().await;
    assert_eq!(res, json!({"ok": false, "skipped": "paused"}), "{res}");
    // Leerer Attrappen-Endpunkt-Log: kein Befehl, kein AUS, kein Stopp — Geräte bleiben im letzten Zustand.
    assert!(log_of(&io).is_empty(), "{:?}", log_of(&io));

    // Aufgehoben: der nächste Takt regelt normal weiter (Node :172–173), Dedup-Merker unberührt.
    cw.set(json!({"discretionaryWritesPaused": false}));
    let res2 = bridge.tick().await;
    assert_eq!(res2["ok"], json!(true), "{res2}");
    let log2 = log_of(&io);
    assert!(log2.contains(&("dvhub/device/elwa/desired_power_w".to_string(), "900".to_string(), true)), "{log2:?}");
}

/// Gerät-Fixture mit `"enabled": false`: bleibt in der ladbaren Geräteliste (Node
/// `loadSchedulableDevices` liefert es mit `enabled:false`), darf aber keinen Befehl bekommen.
fn geraet_mit_enabled_false() -> Value {
    let mut d = heizstab();
    d["id"] = json!("spuk");
    d["enabled"] = json!(false);
    d
}

/// Gate `enabled` (Node :178: `devices.filter((d) => d.enabled !== false && …)`): ein Gerät mit
/// `"enabled":false` bekommt keinen Befehl — der aktive Nachbar wird trotz Überschuss geregelt,
/// Status und `devicePlan` führen nur das aktive Gerät.
#[tokio::test]
async fn geraet_mit_enabled_false_bekommt_keinen_befehl() {
    let ctx = test_ctx(json!({"devices": [heizstab(), geraet_mit_enabled_false()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false);

    let res = bridge.tick().await;
    assert_eq!(res["ok"], json!(true), "{res}");
    // Nur das aktive Gerät im Status/Plan — das deaktivierte taucht nirgends auf.
    assert_eq!(
        res["status"],
        json!([{ "id": "elwa", "kind": "modulating", "powerW": 900, "reason": "surplus_follow", "ok": true }]),
        "{res}"
    );
    let plan = bridge.state()["optimizer"]["devicePlan"].clone();
    assert!(plan.as_array().is_some_and(|a| a.len() == 1 && a[0]["device"] == json!("elwa")), "{plan}");
    let log = log_of(&io);
    // Kein Befehl für das deaktivierte Gerät, der aktive bekommt seinen Sollwert.
    assert!(!log.iter().any(|(t, _, _)| t.starts_with("dvhub/device/spuk/")), "{log:?}");
    assert!(log.contains(&("dvhub/device/elwa/desired_power_w".to_string(), "900".to_string(), true)), "{log:?}");
}

#[tokio::test]
async fn ohne_geraete_leert_der_plan() {
    let ctx = test_ctx(json!({}));
    let io = Arc::new(FakeIo::default());
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false);
    let res = bridge.tick().await;
    assert_eq!(res, json!({"ok": true, "skipped": "no_devices"}), "{res}");
    assert_eq!(bridge.state()["optimizer"]["devicePlan"], json!([]));
    assert!(log_of(&io).is_empty());
}

/// Deferrable-Gerät-Fixture (Node `validate_deferrable_plan` verlangt `plan.energyWh`/`plan.durationH`).
fn geschirrspueler() -> Value {
    json!({
        "id": "dishwasher", "name": "Geschirrspüler", "schedulable": true, "kind": "deferrable",
        "plan": {"energyWh": 900, "durationH": 1}, "endpoint": {"type": "mqtt_expose"}
    })
}

/// Ctx mit eigener (stellbarer) Wanduhr — der Deferrable-Test springt über ein Dispatch-Fenster hinaus.
fn test_ctx_clock(cfg_v: Value, clock: Arc<dvhub_core::FakeClock>) -> dvhub_core::Ctx {
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = cfg_v.clone();
    lc.effective_config = cfg_v;
    dvhub_core::Ctx::for_tests(lc, clock, dvhub_core::Paths::for_tests(unique_dir("dvhub-p09-bridge-def")))
}

/// Lösungszeilen (`getOptimizationSolution`-Form): 5 × 15-Minuten-Slots um `NOW_MS`,
/// `appl_dish_running` in den mittleren 3 Slots an → Fenster `[NOW−30 min, NOW+15 min)` — das
/// `endMs` des letzten An-Slots ist der Beginn des nächsten (Node `parseApplianceRowsDispatch`).
fn dispatch_rows() -> Value {
    let step = 900_000;
    let ts = |k: i64| dvhub_optimizer::jsv::iso(NOW_MS + k * step);
    let ap = |on: bool| json!({"appl_dish_running": if on { 1200 } else { 0 } });
    json!([
        {"ts_utc": ts(-2), "appliances": ap(true)},
        {"ts_utc": ts(-1), "appliances": ap(true)},
        {"ts_utc": ts(0), "appliances": ap(true)},
        {"ts_utc": ts(1), "appliances": ap(false)},
        {"ts_utc": ts(2), "appliances": ap(false)},
    ])
}

/// Pflicht-Fall (2) (Node `services/optimizer/eos-device-bridge.js` :181–199): Deferrable mit
/// Dispatch im Fenster → AN (An/Aus am Endpunkt), außerhalb (oder ohne Lösungszeilen) → AUS
/// (Fail-safe wie Node — :196 ohne Fenster/ohne Geräte-Kennung: `{on:false}`); Plan-Slots
/// (`appliance_dispatch_to_plan_slots`, Node :192) stehen im `devicePlan`, `track_cycle` (:107–127)
/// zählt den abgeschlossenen Lauf in `optimizer.applianceCyclesToday`.
#[tokio::test]
async fn deferrable_geraet_im_fenster_an_ausserhalb_aus() {
    let clock = Arc::new(dvhub_core::FakeClock::new(NOW_MS));
    let ctx = test_ctx_clock(json!({"devices": [geschirrspueler()]}), Arc::clone(&clock));
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let rows = Arc::new(Mutex::new(dispatch_rows()));
    let rows_src = Arc::clone(&rows);
    let hours = Arc::new(Mutex::new(0.0f64));
    let hours_src = Arc::clone(&hours);
    let bridge =
        EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false).with_solution_source(move |h| {
            *hours_src.lock().unwrap() = h;
            Some(json!({"rows": rows_src.lock().unwrap().clone()}))
        });
    // Node :187: `state.optimizer.eosApplianceIdMap` (eosId → DVhub-ID).
    bridge.set_eos_appliance_id_map(&json!({"appl_dish": "dishwasher"}));

    // Takt 1: NOW liegt im Fenster `[NOW−30 min, NOW+15 min)` → AN.
    let res = bridge.tick().await;
    assert_eq!(res["ok"], json!(true), "{res}");
    assert_eq!(*hours.lock().unwrap(), 768.0, "Node :186: getSolution(8*24*4)");
    assert_eq!(res["status"], json!([{ "id": "dishwasher", "kind": "deferrable", "on": true, "ok": true }]), "{res}");
    let plan = bridge.state()["optimizer"]["devicePlan"].clone();
    assert_eq!(
        plan,
        json!([{
            "device": "dishwasher",
            "start": dvhub_optimizer::jsv::iso(NOW_MS - 1_800_000),
            "end": dvhub_optimizer::jsv::iso(NOW_MS + 900_000),
            "action": "on",
            "kind": "deferrable"
        }]),
        "{plan}"
    );
    let log = log_of(&io);
    assert!(log.contains(&("dvhub/device/dishwasher/desired".to_string(), "ON".to_string(), true)), "{log:?}");
    // `track_cycle`: Lauf noch nicht abgeschlossen → Tageszähler 0 (Node :120–125).
    assert_eq!(bridge.state()["optimizer"]["applianceCyclesToday"], json!({"appl_dish": 0}));

    // Takt 2: Sprung über das Fenster hinaus → AUS (Fail-safe wie Node), und der Lauf zählt:
    // `t − since ≥ 0.5 · durationH` (1 h ⇒ ≥ 30 min; hier exakt +30 min — Node `trackCycle` :113–118).
    clock.set(NOW_MS + 1_800_000);
    let res2 = bridge.tick().await;
    assert_eq!(res2["status"], json!([{ "id": "dishwasher", "kind": "deferrable", "on": false, "ok": true }]), "{res2}");
    let log2 = log_of(&io);
    assert!(log2.contains(&("dvhub/device/dishwasher/desired".to_string(), "OFF".to_string(), true)), "{log2:?}");
    assert_eq!(bridge.state()["optimizer"]["applianceCyclesToday"], json!({"appl_dish": 1}));

    // Fail-safe: gar keine Lösungszeilen (GENETIC nicht verdrahtet, A-P09-12 → Leerlauf) → AUS,
    // kein Plan-Slot.
    *rows.lock().unwrap() = json!([]);
    clock.set(NOW_MS + 3_600_000);
    let res3 = bridge.tick().await;
    assert_eq!(res3["status"][0]["on"], json!(false), "{res3}");
    let plan3 = bridge.state()["optimizer"]["devicePlan"].clone();
    assert_eq!(plan3, json!([]), "leerer Dispatch → keine Plan-Slots");
}

/// Heizstab mit `plan.pauseWhileEvCharging: true`.
fn heizstab_ev() -> Value {
    let mut d = heizstab();
    d["plan"]["pauseWhileEvCharging"] = json!(true);
    d
}

/// Node :209–224: Heizstab mit `plan.pauseWhileEvCharging:true` bekommt solange die Wallbox lädt
/// 0 W (`reason:"ev_charging"` in Status und Plan); ohne Ladung regelt er normal weiter.
#[tokio::test]
async fn heizstab_laesst_ev_vorrang_gehen() {
    let ctx = test_ctx(json!({"devices": [heizstab_ev()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let charging = Arc::new(Mutex::new(true));
    let src = Arc::clone(&charging);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>)
        .with_read_only(|| false)
        .with_ev_charging(move || Some(*src.lock().unwrap()));

    // Wallbox lädt → trotz Überschuss 0 W (der PV-Überschuss gehört dann dem Auto).
    let res = bridge.tick().await;
    assert_eq!(res["status"], json!([{ "id": "elwa", "kind": "modulating", "powerW": 0, "reason": "ev_charging", "ok": true }]), "{res}");
    let plan = bridge.state()["optimizer"]["devicePlan"].clone();
    assert_eq!(plan[0]["reason"], json!("ev_charging"), "{plan}");
    assert_eq!(plan[0]["powerW"], json!(0), "{plan}");
    let log = log_of(&io);
    assert!(log.contains(&("dvhub/device/elwa/desired_power_w".to_string(), "0".to_string(), true)), "{log:?}");

    // Keine Ladung → normale PV-Regelung (wie Node-Fail-safe ohne Wallbox-Antwort).
    *charging.lock().unwrap() = false;
    let res2 = bridge.tick().await;
    assert_eq!(res2["status"][0]["powerW"], json!(900), "{res2}");
    assert_eq!(res2["status"][0]["reason"], json!("surplus_follow"), "{res2}");
}

/// H1 (Nachbesserung, A-P09-26): der Geräte-Plan erreicht die `optimizer`-Scheibe **auch dann, wenn der
/// Optimierer-Dienst die Scheibe hält** — wie im Betrieb: `lib.rs` `services()` teilt den Geräte-Plan-Store
/// (`OptimizerService::device_plan`) zwischen `DeviceBridgeService` (schreibt je Takt) und `EosService`
/// (liest ihn beim Spiegeln in die Scheibe, `EosService::mirror`). Der Dienst wird zuerst gebaut (sein
/// `EosService` claimt die Scheibe — wie `OptimizerHandle` in `services()`, das vor der Brücke steht);
/// die Scheibe ist damit **vor der Brücke** geclaimt und deren eigener Spiegel träge (`AlreadyClaimed`).
/// Rot vor dem Fix: die Brücke schrieb nur in den privaten Spiegel, der Voll-Mirror des Dienstes hätte
/// die Scheibe ohne `devicePlan` überschrieben.
#[tokio::test]
async fn geraete_plan_erreicht_die_scheibe_auch_wenn_der_optimierer_dienst_sie_haelt() {
    let ctx = test_ctx(json!({"devices": [heizstab()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    // Optimierer-Dienst wie in `services()`: geteilter Lösungs-Store + geteilter Geräte-Plan-Store.
    let svc = Arc::new(dvhub_optimizer::optimizer::OptimizerService::new());
    // Im Betrieb steht `OptimizerHandle` vor der Brücke in `services()`; sein `EosService` claimt die
    // `optimizer`-Scheibe **vor** der Brücke (hier direkt im Konstruktor; der Takt-Loop des Dienstes nicht nötig).
    let engine = Arc::new(dvhub_optimizer::ohm_engine::OhmEngine::new(NOW_MS));
    let sync = Arc::new(dvhub_optimizer::eos_config_sync::OhmConfigSync::new(ctx.clone(), engine.clone()));
    let eos = dvhub_optimizer::eos_service::EosService::with_run_timeout_and_device_plan(
        ctx.clone(),
        engine,
        sync,
        svc.latest_solution.clone(),
        svc.device_plan.clone(),
        dvhub_optimizer::eos_run_trigger::EOS_RUN_TIMEOUT_MS,
    );
    // Die Brücke kommt danach: ihr eigener Spiegel ist dann träge, der Plan läuft über den geteilten Store.
    let io = Arc::new(FakeIo::default());
    install_io_port(&ctx, Arc::clone(&io) as Arc<dyn ActuatorIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>)
        .with_read_only(|| false)
        .with_device_plan_store(svc.device_plan.clone());

    // Takt 1 (900 W Überschuss): die Brücke legt den Plan in den Store; der nächste Spiegel des Dienstes
    // schreibt die Scheibe neu — ein Lauf ohne Preisdaten endet früh, spiegelt aber den Stand.
    let res = bridge.tick().await;
    assert_eq!(res["ok"], json!(true), "{res}");
    eos.run_optimization().await;
    let shared = (*ctx.state.get(dvhub_core::Slice::Optimizer)).clone();
    assert_eq!(shared["devicePlan"], bridge.state()["optimizer"]["devicePlan"], "{shared}");
    assert_eq!(shared["devicePlan"][0]["powerW"], json!(900), "{shared}");

    // Takt 2 (Netzbezug senkt den Überschuss auf 0): die Scheibe folgt je Takt.
    set_victron(&vw, json!({"solarToGridW": 0, "gridImportW": 900, "batteryDischargeW": 0}));
    let res2 = bridge.tick().await;
    assert_eq!(res2["status"][0]["powerW"], json!(0), "{res2}");
    eos.run_optimization().await;
    let shared = (*ctx.state.get(dvhub_core::Slice::Optimizer)).clone();
    assert_eq!(shared["devicePlan"][0]["powerW"], json!(0), "{shared}");
}

//! S13-Planer, Geräte-Brücke (Korrekturen nach Gegenprüfung, Befunde aus `05-optimierer-dienst.md`).
//! Echter Dienst-Start der Brücke, echtes schreibendes Tor, MQTT-Hub-Attrappe.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::Service as _;
use dvhub_core::ports::MqttHubPort;
use dvhub_core::ports::devices::DeviceBridgeIo;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const NOW_MS: i64 = 1_700_000_000_000;

struct Leer;
impl dvhub_gate::Sink for Leer {
    async fn write(&self, _: &dvhub_gate::WireOp) -> Result<(), dvhub_gate::SinkError> {
        Err(dvhub_gate::SinkError::NotSent("Roh-Weg sendet selbst".into()))
    }
    async fn read_back(&self, _: &str, _: &str) -> dvhub_gate::ReadBack {
        dvhub_gate::ReadBack::Unsupported
    }
}
impl dvhub_gate::EventOut for Leer {
    fn emit(&self, _: &dvhub_record::write::WriteEvent) {}
}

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

/// Dienst-Start der Brücke mit echtem Tor (Stufe `devices` frei) und Hub-Attrappe.
async fn szene(cfg: Value, victron: Value) -> (dvhub_core::Ctx, Arc<FakeHub>, dvhub_core::state::SliceWriter) {
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = cfg.clone();
    lc.effective_config = cfg;
    let mut ctx = dvhub_core::Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(NOW_MS)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-s13-bruecke-{}", std::process::id()))),
    );
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    vw.set(victron);
    let hub = Arc::new(FakeHub::default());
    ctx.ports.mqtt_hub.install(Arc::clone(&hub) as Arc<dyn MqttHubPort>);
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: [dvhub_gate::TargetClass::Devices].into_iter().collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    ctx.gate = Arc::new(dvhub_gate::Gate::new(
        Leer,
        dvhub_core::FakeClock::new(NOW_MS),
        Arc::new(Leer),
        settings,
        dvhub_gate::Policies::default(),
    ));
    let svcs = dvhub_optimizer::services(&ctx);
    let bridge_svc = svcs.iter().find(|s| s.name() == "eos_device_bridge").expect("Dienst");
    Arc::clone(bridge_svc).start(ctx.clone()).await.expect("Start");
    ctx.ports
        .device_bridge_io
        .install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())) as Arc<dyn DeviceBridgeIo>);
    (ctx, hub, vw)
}

fn heizstab_publish(id: &str, topic: &str) -> Value {
    json!({
        "id": id, "name": id, "schedulable": true, "kind": "modulating",
        "plan": {"maxPowerW": 3000, "minPowerW": 400},
        "endpoint": {"type": "mqtt_publish", "powerTopic": topic}
    })
}

/// P0: Not-Halt nimmt einen laufenden MQTT-Heizstab einmal auf 0 W zurück (Node `eos-device-bridge.js:269–284`
/// veröffentlicht 0 W direkt am Hub). Vorher rot: das Tor verwarf den Befehl (`not_halt`), der Heizstab behielt 3000 W.
#[tokio::test]
async fn not_halt_nimmt_mqtt_heizstab_auf_null_zurueck() {
    let (ctx, hub, _vw) = szene(
        json!({"devices": [heizstab_publish("boiler", "heiz/a/power")]}),
        json!({"solarToGridW": 3000, "gridImportW": 0, "batteryDischargeW": 0}),
    )
    .await;
    let res = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res["status"][0]["powerW"], json!(3000), "{res}");
    assert!(hub.0.lock().unwrap().contains(&("heiz/a/power".into(), "3000".into(), false)));
    ctx.gate.enter_halt("api", dvhub_record::write::Tick { loop_: dvhub_record::write::Loop::Event, seq: 1 }).await;
    let r = ctx.ports.device_bridge.get().emergency_stop().await;
    assert_eq!(r, json!({"ok": true}), "{r}");
    let log = hub.0.lock().unwrap().clone();
    assert_eq!(log.last(), Some(&("heiz/a/power".to_string(), "0".to_string(), false)), "0 W muss am Hub ankommen: {log:?}");
}

/// P1 „mehrere Heizstäbe“: zwei Stäbe mit je 3000 W Obergrenze teilen sich 2000 W Überschuss (Node gab jedem die
/// vollen 2000 W). Vorher rot: 2000 + 2000.
#[tokio::test]
async fn zwei_heizstaebe_teilen_sich_den_ueberschuss() {
    let (ctx, hub, vw) = szene(
        json!({"devices": [heizstab_publish("a", "heiz/a"), heizstab_publish("b", "heiz/b")]}),
        json!({"solarToGridW": 2000, "gridImportW": 0, "batteryDischargeW": 0}),
    )
    .await;
    let res = ctx.ports.device_bridge.get().apply().await;
    let summe: f64 = res["status"].as_array().unwrap().iter().map(|s| s["powerW"].as_f64().unwrap()).sum();
    assert!((summe - 2000.0).abs() < 1e-9, "Summe der Stäbe = Überschuss: {res}");
    assert_eq!(res["status"][0]["powerW"], json!(2000), "{res}");
    assert_eq!(res["status"][1]["powerW"], json!(0), "{res}");
    // Zweiter Takt, Zähler zeigt nun den Rest nach Abzug beider Stäbe (0 W Export): beide behalten ihre Leistung nicht
    // zusätzlich: Überschuss = Export + Eigenleistung beider = 2000.
    vw.set(json!({"solarToGridW": 0, "gridImportW": 0, "batteryDischargeW": 0}));
    let res2 = ctx.ports.device_bridge.get().apply().await;
    let summe2: f64 = res2["status"].as_array().unwrap().iter().map(|s| s["powerW"].as_f64().unwrap()).sum();
    assert!((summe2 - 2000.0).abs() < 1e-9, "stabil statt Pendeln: {res2}");
    let _ = hub;
}

/// P1 „Zählerausfall“: fällt der Zähler aus (`meter.ok=false`, alter Messwert bleibt), fordert die Brücke 0 W statt
/// den alten Export plus die schon laufende Heizleistung. Vorher rot: 3000 W.
#[tokio::test]
async fn zaehlerausfall_erhoeht_die_heizleistung_nicht() {
    let (ctx, hub, _vw) = szene(
        json!({"devices": [heizstab_publish("a", "heiz/a")]}),
        json!({"solarToGridW": 1500, "gridImportW": 0, "batteryDischargeW": 0}),
    )
    .await;
    let res = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res["status"][0]["powerW"], json!(1500), "{res}");
    ctx.state.writer(dvhub_core::Slice::Meter).unwrap().set(json!({"ok": false, "error": "timeout"}));
    let res2 = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res2["status"][0]["powerW"], json!(0), "{res2}");
    assert_eq!(hub.0.lock().unwrap().last().map(|l| l.1.clone()), Some("0".to_string()));
}

/// P1 „Endpunktwechsel“: gleiche ID, neues Topic. Das alte Topic bekommt 0 W, das neue den Sollwert (Node ließ das alte
/// Gerät laufen). Vorher rot: kein 0 W an Topic A.
#[tokio::test]
async fn endpunktwechsel_nimmt_den_alten_endpunkt_zurueck() {
    let (ctx, hub, vw) = szene(
        json!({"devices": [heizstab_publish("boiler", "heiz/a")]}),
        json!({"solarToGridW": 2000, "gridImportW": 0, "batteryDischargeW": 0}),
    )
    .await;
    let res = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res["status"][0]["powerW"], json!(2000), "{res}");
    // Der Zähler zeigt jetzt den Rest nach Abzug des Stabs (0 W Export).
    vw.set(json!({"solarToGridW": 0, "gridImportW": 0, "batteryDischargeW": 0}));
    let mut lc = (*ctx.config.current()).clone();
    lc.raw_config = json!({"devices": [heizstab_publish("boiler", "heiz/b")]});
    lc.effective_config = lc.raw_config.clone();
    ctx.config.publish(lc);
    let res2 = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res2["status"][0]["ok"], json!(true), "{res2}");
    let log = hub.0.lock().unwrap().clone();
    assert!(log.contains(&("heiz/a".into(), "0".into(), false)), "altes Topic auf 0 W: {log:?}");
    assert_eq!(log.last(), Some(&("heiz/b".to_string(), "2000".to_string(), false)), "neues Topic bekommt den Sollwert: {log:?}");
}

/// P1 „neue Gerätezuordnung“: dieselbe Lösung, aber die Zuordnung EOS-Kennung → Gerät ändert sich (zwei Geräte tauschen
/// ihre Kennung). Das zweite Gerät darf nicht in das Fenster des ersten fallen. Vorher rot: `dev-b` wurde EIN geschaltet.
#[tokio::test]
async fn neue_zuordnung_sperrt_die_alte_loesung_fuer_die_geraete() {
    let cfg = json!({"devices": [
        {"id": "dev-a", "name": "A", "schedulable": true, "kind": "deferrable", "plan": {"energyWh": 500, "durationH": 1},
         "endpoint": {"type": "mqtt_publish", "commandTopic": "cmd/a", "onPayload": "ON", "offPayload": "OFF"}},
        {"id": "dev-b", "name": "B", "schedulable": true, "kind": "deferrable", "plan": {"energyWh": 500, "durationH": 1},
         "endpoint": {"type": "mqtt_publish", "commandTopic": "cmd/b", "onPayload": "ON", "offPayload": "OFF"}},
    ]});
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = cfg.clone();
    lc.effective_config = cfg;
    let mut ctx = dvhub_core::Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(NOW_MS)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-s13-zuordnung-{}", std::process::id()))),
    );
    let hub = Arc::new(FakeHub::default());
    ctx.ports.mqtt_hub.install(Arc::clone(&hub) as Arc<dyn MqttHubPort>);
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: [dvhub_gate::TargetClass::Devices].into_iter().collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    ctx.gate = Arc::new(dvhub_gate::Gate::new(
        Leer,
        dvhub_core::FakeClock::new(NOW_MS),
        Arc::new(Leer),
        settings,
        dvhub_gate::Policies::default(),
    ));
    let ow = ctx.state.writer(dvhub_core::Slice::Optimizer).unwrap();
    ow.set(json!({"eosApplianceIdMap": {"appl_x": "dev-a", "appl_y": "dev-b"}}));
    let opt = dvhub_optimizer::optimizer::OptimizerService::new();
    let solution = opt.latest_solution.clone();
    *solution.lock().unwrap() =
        Some((json!({"rows": [{"ts_utc": dvhub_optimizer::jsv::iso(NOW_MS - 60_000), "appliances": {"appl_x": 1, "appl_y": 0}}]}), NOW_MS));
    let bridge = dvhub_optimizer::eos_device_bridge::DeviceBridgeService::with_all_stores(
        solution,
        opt.device_plan.clone(),
        opt.appliance_cycles.clone(),
    );
    Arc::new(bridge).start(ctx.clone()).await.expect("Start");
    ctx.ports
        .device_bridge_io
        .install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())) as Arc<dyn DeviceBridgeIo>);
    let res = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res["status"][0], json!({"id": "dev-a", "kind": "deferrable", "on": true, "ok": true}), "{res}");
    assert_eq!(res["status"][1]["on"], json!(false), "{res}");
    // Zuordnung tauscht, die Lösung bleibt dieselbe.
    ow.set(json!({"eosApplianceIdMap": {"appl_x": "dev-b", "appl_y": "dev-a"}}));
    let res2 = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res2["status"][1]["on"], json!(false), "dev-b darf nicht in das Fenster von dev-a fallen: {res2}");
    assert_eq!(res2["status"][0]["on"], json!(false), "{res2}");
    // Ein neuer Lauf mit der neuen Zuordnung darf dieselben Zeilen liefern (gleichwertiges Gerät) und gilt.
    if let Some((sol, _)) = opt.latest_solution.lock().unwrap().as_mut() {
        sol["generatedAt"] = json!("2023-11-14T22:13:20.000Z");
    }
    let res3 = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res3["status"][1]["on"], json!(true), "{res3}");
}

/// Wie `DevicesBridgeIo`, aber das Gerät in `tot` antwortet nicht.
struct TeilweiseTot(dvhub_devices::bridge_io_port::DevicesBridgeIo, Mutex<String>, std::sync::atomic::AtomicBool);
#[async_trait::async_trait]
impl DeviceBridgeIo for TeilweiseTot {
    fn available(&self) -> bool {
        true
    }
    async fn actuate(&self, device: &Value, command: &Value) -> Value {
        if device["id"] == json!(*self.1.lock().unwrap()) {
            return json!({"ok": false, "error": "timeout"});
        }
        self.0.actuate(device, command).await
    }
    fn command_key(&self, device: &Value, command: &Value) -> String {
        self.0.command_key(device, command)
    }
    fn schedulable_devices(&self, cfg: &Value) -> (Vec<Value>, Vec<Value>) {
        self.0.schedulable_devices(cfg)
    }
    fn heater_power_w(&self, args: &Value, now_ms: f64) -> Value {
        self.0.heater_power_w(args, now_ms)
    }
    async fn ev_charging(&self, _now_ms: f64) -> Value {
        json!({"ok": true, "charging": self.2.load(std::sync::atomic::Ordering::SeqCst)})
    }
}

/// Befund vom 14.12.: Pausiert das ladende Auto einen unerreichbaren Stab, fehlt dessen Leistung schon im Überschuss;
/// der andere Stab bekommt den ganzen Export. Vorher rot: 0 W.
#[tokio::test]
async fn fuer_das_auto_pausierter_stab_wird_nicht_doppelt_abgezogen() {
    let cfg = |b_max: f64| {
        let (a, mut b) = (heizstab_publish("a", "heiz/a"), heizstab_publish("b", "heiz/b"));
        b["plan"]["maxPowerW"] = json!(b_max);
        b["plan"]["pauseWhileEvCharging"] = json!(true);
        json!({"devices": [b, a]})
    };
    let (ctx, _hub, vw) = szene(cfg(3000.0), json!({"solarToGridW": 3000, "gridImportW": 0, "batteryDischargeW": 0})).await;
    let io = Arc::new(TeilweiseTot(
        dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone()),
        Mutex::new(String::new()),
        Default::default(),
    ));
    ctx.ports.device_bridge_io.install(io.clone() as Arc<dyn DeviceBridgeIo>);
    let watt = |res: &Value, id: &str| {
        res["status"].as_array().unwrap().iter().find(|s| s["id"] == json!(id)).unwrap()["powerW"].as_f64().unwrap()
    };
    assert_eq!(watt(&ctx.ports.device_bridge.get().apply().await, "b"), 3000.0);
    // b antwortet nicht mehr und hält 3000 W; in der Liste steht er jetzt hinter a.
    *io.1.lock().unwrap() = "b".to_string();
    let mut lc = (*ctx.config.current()).clone();
    lc.raw_config = cfg(1000.0);
    lc.raw_config["devices"].as_array_mut().unwrap().reverse();
    lc.effective_config = lc.raw_config.clone();
    ctx.config.publish(lc);
    vw.set(json!({"solarToGridW": 0, "gridImportW": 0, "batteryDischargeW": 0}));
    ctx.ports.device_bridge.get().apply().await;
    io.2.store(true, std::sync::atomic::Ordering::SeqCst);
    vw.set(json!({"solarToGridW": 1000, "gridImportW": 0, "batteryDischargeW": 0}));
    let vorher = {
        let mut res = ctx.ports.device_bridge.get().apply().await;
        // Was a schon zieht, steckt im Zähler: auf 0 W Export einpendeln lassen.
        for _ in 0..2 {
            let rest = 1000.0 - watt(&res, "a");
            vw.set(json!({"solarToGridW": rest.max(0.0), "gridImportW": (-rest).max(0.0), "batteryDischargeW": 0}));
            res = ctx.ports.device_bridge.get().apply().await;
        }
        res
    };
    assert_eq!(watt(&vorher, "a"), 1000.0, "{vorher}");
    assert_eq!(watt(&vorher, "b"), 0.0, "{vorher}");
}

/// Befund vom 14.12.: Ein Stab, der die Rücknahme nicht annimmt, heizt weiter. Seine Leistung darf kein anderer
/// Stab bekommen, egal in welcher Reihenfolge sie stehen. Vorher rot: der andere bekam 2000 W aus dem Netz.
#[tokio::test]
async fn unerreichbarer_heizstab_gibt_seine_leistung_nicht_ab() {
    for tot in ["a", "b"] {
        let stab = |id: &str, max: f64| {
            let mut d = heizstab_publish(id, &format!("heiz/{id}"));
            d["plan"]["maxPowerW"] = json!(max);
            d
        };
        // Erst nimmt nur `tot` 3000 W auf.
        let cfg = |max_tot: f64, max_rest: f64| {
            let m = |id: &str| if id == tot { max_tot } else { max_rest };
            json!({"devices": [stab("a", m("a")), stab("b", m("b"))]})
        };
        let (ctx, _hub, vw) = szene(cfg(3000.0, 400.0), json!({"solarToGridW": 3000, "gridImportW": 0, "batteryDischargeW": 0})).await;
        let io = Arc::new(TeilweiseTot(
            dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone()),
            Mutex::new(String::new()),
            Default::default(),
        ));
        ctx.ports.device_bridge_io.install(io.clone() as Arc<dyn DeviceBridgeIo>);
        let watt = |res: &Value, id: &str| {
            res["status"].as_array().unwrap().iter().find(|s| s["id"] == json!(id)).unwrap()["powerW"].as_f64().unwrap()
        };
        let rest = if tot == "a" { "b" } else { "a" };
        let gehalten = watt(&ctx.ports.device_bridge.get().apply().await, tot);
        assert!(gehalten >= 2600.0);
        vw.set(json!({"solarToGridW": 0, "gridImportW": 0, "batteryDischargeW": 0}));
        *io.1.lock().unwrap() = tot.to_string();
        let mut lc = (*ctx.config.current()).clone();
        lc.raw_config = cfg(1000.0, 3000.0);
        lc.effective_config = lc.raw_config.clone();
        ctx.config.publish(lc);
        // Der Zähler sieht, was wirklich läuft: 3000 W PV gegen den gehaltenen und den anderen Stab.
        let mut res = ctx.ports.device_bridge.get().apply().await;
        for _ in 0..2 {
            let bezug = gehalten + watt(&res, rest) - 3000.0;
            vw.set(json!({"solarToGridW": (-bezug).max(0.0), "gridImportW": bezug.max(0.0), "batteryDischargeW": 0}));
            res = ctx.ports.device_bridge.get().apply().await;
        }
        assert!(gehalten + watt(&res, rest) <= 3000.0, "{tot} hält seine Leistung noch: {res}");
    }
}

/// P1 „EOS abgeschaltet“: eine gemerkte Lösung mit laufendem Fenster schaltet kein Gerät mehr ein, sobald
/// `optimizer.eosProxy.enabled=false` gilt. Vorher rot: das Gerät wurde EIN geschaltet.
#[tokio::test]
async fn abgeschaltetes_eos_startet_keine_geraete_aus_der_gemerkten_loesung() {
    let cfg = json!({"devices": [
        {"id": "dev-a", "name": "A", "schedulable": true, "kind": "deferrable", "plan": {"energyWh": 500, "durationH": 1},
         "endpoint": {"type": "mqtt_publish", "commandTopic": "cmd/a", "onPayload": "ON", "offPayload": "OFF"}},
    ]});
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = cfg.clone();
    lc.effective_config = cfg.clone();
    let mut ctx = dvhub_core::Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(NOW_MS)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-s13-eosaus-{}", std::process::id()))),
    );
    let hub = Arc::new(FakeHub::default());
    ctx.ports.mqtt_hub.install(Arc::clone(&hub) as Arc<dyn MqttHubPort>);
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: [dvhub_gate::TargetClass::Devices].into_iter().collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    ctx.gate = Arc::new(dvhub_gate::Gate::new(
        Leer,
        dvhub_core::FakeClock::new(NOW_MS),
        Arc::new(Leer),
        settings,
        dvhub_gate::Policies::default(),
    ));
    ctx.state.writer(dvhub_core::Slice::Optimizer).unwrap().set(json!({"eosApplianceIdMap": {"appl_x": "dev-a"}}));
    let opt = dvhub_optimizer::optimizer::OptimizerService::new();
    let solution = opt.latest_solution.clone();
    *solution.lock().unwrap() =
        Some((json!({"rows": [{"ts_utc": dvhub_optimizer::jsv::iso(NOW_MS - 60_000), "appliances": {"appl_x": 1}}]}), NOW_MS));
    let bridge = dvhub_optimizer::eos_device_bridge::DeviceBridgeService::with_all_stores(
        solution,
        opt.device_plan.clone(),
        opt.appliance_cycles.clone(),
    );
    Arc::new(bridge).start(ctx.clone()).await.expect("Start");
    ctx.ports
        .device_bridge_io
        .install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())) as Arc<dyn DeviceBridgeIo>);
    let mut off = cfg;
    off["optimizer"] = json!({"eosProxy": {"enabled": false}});
    let mut lc = (*ctx.config.current()).clone();
    lc.raw_config = off.clone();
    lc.effective_config = off;
    ctx.config.publish(lc);
    let res = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(res["status"][0]["on"], json!(false), "{res}");
    assert!(!hub.0.lock().unwrap().iter().any(|l| l.1 == "ON"), "kein EIN-Befehl: {:?}", hub.0.lock().unwrap());
}

/// Endpunktwechsel mit totem altem Endpunkt (neue IP): nach höchstens 3 Takten Warnung und weiter mit dem neuen.
/// Vorher rot: der neue Endpunkt wurde nie geschaltet.
#[tokio::test]
async fn toter_alter_endpunkt_sperrt_das_geraet_nur_drei_takte() {
    let dev = |ep: Value| json!({"devices": [{"id": "dev-a", "name": "A", "schedulable": true, "kind": "deferrable", "plan": {"energyWh": 500, "durationH": 1}, "endpoint": ep}]});
    // Alter Endpunkt: Shelly ohne Geräte-Dienst, antwortet nie (`device_service_unavailable`).
    let (ctx, hub, _vw) = szene(dev(json!({"type": "shelly", "shellyDeviceId": "alt"})), json!({})).await;
    ctx.ports.device_bridge.get().apply().await;
    let mut lc = (*ctx.config.current()).clone();
    lc.raw_config = dev(json!({"type": "mqtt_publish", "commandTopic": "cmd/neu", "onPayload": "ON", "offPayload": "OFF"}));
    lc.effective_config = lc.raw_config.clone();
    ctx.config.publish(lc);
    for takt in 1..=2 {
        ctx.ports.device_bridge.get().apply().await;
        assert!(hub.0.lock().unwrap().is_empty(), "Takt {takt}: neuer Endpunkt darf noch nicht schalten");
    }
    ctx.ports.device_bridge.get().apply().await;
    assert!(hub.0.lock().unwrap().contains(&("cmd/neu".into(), "OFF".into(), false)), "{:?}", hub.0.lock().unwrap());
    assert!(ctx.events.recent(500).iter().any(|e| e.event == "device_endpoint_switch_unstopped"));
}

/// Schalt-Port, der die ersten `n` Befehle ablehnt.
struct Bockig(Mutex<usize>, Mutex<Vec<Value>>);
#[async_trait::async_trait]
impl DeviceBridgeIo for Bockig {
    async fn actuate(&self, _dev: &Value, cmd: &Value) -> Value {
        self.1.lock().unwrap().push(cmd["powerW"].clone());
        let mut n = self.0.lock().unwrap();
        if *n > 0 {
            *n -= 1;
            return json!({"ok": false, "error": "timeout"});
        }
        json!({"ok": true})
    }
}

/// Not-Halt: 0 W kam nicht an → die Wiederholung sendet sie noch einmal, nach dem Erfolg nicht mehr.
#[tokio::test]
async fn not_halt_wiederholt_bis_das_geraet_annimmt() {
    let (ctx, _hub, _vw) = szene(
        json!({"devices": [heizstab_publish("boiler", "heiz/a/power")]}),
        json!({"solarToGridW": 3000, "gridImportW": 0, "batteryDischargeW": 0}),
    )
    .await;
    ctx.ports.device_bridge.get().apply().await;
    let io = Arc::new(Bockig(Mutex::new(2), Mutex::default()));
    ctx.ports.device_bridge_io.install(io.clone() as Arc<dyn DeviceBridgeIo>);
    ctx.gate.enter_halt("api", dvhub_record::write::Tick { loop_: dvhub_record::write::Loop::Event, seq: 1 }).await;
    let b = ctx.ports.device_bridge.get();
    assert_eq!(b.emergency_stop().await["ok"], false);
    assert_eq!(b.emergency_stop_retry().await["ok"], false);
    assert_eq!(b.emergency_stop_retry().await, json!({"ok": true, "released": 1}));
    assert_eq!(b.emergency_stop_retry().await, json!({"ok": true, "skipped": "not_controlled"}));
    assert_eq!(*io.1.lock().unwrap(), vec![json!(0); 3]);
}

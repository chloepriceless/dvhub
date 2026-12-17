//! Pflicht-Beleg für den schmalen Geräte-Brücke-I/O-Port `dvhub_core::ports::devices::DeviceBridgeIo`
//! (`dvhub-optimizer` ohne Abhängigkeit an `dvhub-devices`): die EOS-Geräte-Brücke
//! (`crates/dvhub-optimizer/src/eos_device_bridge.rs`) holt ihren I/O-Anteil je Aufruf fresh über
//! `ctx.ports.device_bridge_io.get()` — nicht mehr direkt aus `dvhub_devices`.
//!
//! * Fall (a): ein **Fake**, der [`DeviceBridgeIo`] zählt, sitzt im Port-Slot — die Schalt-Aufrufe der
//!   Brücke müssen am Port ankommen (Zähler > 0, Befehl für das modulierende Gerät `elwa`).
//! * Fall (b): die **Leer-Umsetzung** [`NoDeviceBridgeIo`] sitzt im Port-Slot — die Brücke schaltet
//!   nichts (Attrappen-Endpunkt-Log leer) und meldet `{"ok":false,"error":"device_bridge_io_unavailable"}`,
//!   ohne zu paniken.
//!
//! Rot vor der Portierung (`eos_device_bridge.rs` nutzt den Port noch nicht): in beiden Fällen läuft die
//! Brücke über den ihr injecteden `ActuatorIo` (Attrappe) und der Port-Slot bleibt ungenutzt — Fall (a)
//! zählt 0, Fall (b) schaltet über die Attrappe und meldet `{"ok":true,"status":[…]}`.
//!
//! Vertrag für die Umsetzung (damit BEIDE Fälle neben den vorhandenen Tests grün werden — die darf der
//! Port-Weg nicht brechen, siehe `tests/eos_device_bridge.rs` `ohne_geraete_leert_der_plan`):
//! liefert der Port `schedulable_devices` **leere** Liste, obwohl die Konfiguration Geräte trägt
//! (`cfg.devices` nicht leer), ist der Port nicht verdrahtet ⇒ der Takt meldet
//! `{"ok":false,"error":"device_bridge_io_unavailable"}` und schaltet nichts; ist `cfg.devices` leer,
//! bleibt das vorhandene `{"ok":true,"skipped":"no_devices"}`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::SliceWriter;
use dvhub_core::ports::devices::{DeviceBridgeIo, NoDeviceBridgeIo};
use dvhub_devices::device_actuator::ActuatorIo;
use dvhub_optimizer::eos_device_bridge::EosDeviceBridge;
use dvhub_optimizer::jsv::num;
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
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p09-bridge-port-{}", std::process::id()))),
    )
}

/// Gerät-Fixture wie `tests/eos_device_bridge.rs` (modulierender Heizstab, `mqtt_expose`-Endpunkt).
fn heizstab() -> Value {
    json!({
        "id": "elwa", "name": "Elwa THG", "schedulable": true, "kind": "modulating",
        "plan": {"maxPowerW": 1400, "minPowerW": 400}, "endpoint": {"type": "mqtt_expose"}
    })
}

/// Attrappen-Endpunkt wie `tests/eos_device_bridge.rs`: zeichnet `(topic, payload, retain)` auf. Der
/// Brücken-Konstruktor verlangt ein `ActuatorIo`; über den Port kommt der Schalt-Weg NICHT mehr (Ziel
/// dieses Belegs) — der Log bleibt im Port-Weg leer.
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

/// Victron-Scheibe schreiben (wie `tests/eos_device_bridge.rs`; der [`SliceWriter`] wird je Ctx einmal geholt).
fn set_victron(w: &SliceWriter, v: Value) {
    w.set(v);
}

/// Fall (a): Fake [`DeviceBridgeIo`], der die Schalt-Aufrufe zählt. Liefert das Gerät über
/// `schedulable_devices`, rechnet die Sollleistung wie Node `compute_heater_power_w` grob nach
/// (Überschuss zwischen `minPowerW`/`maxPowerW` geklemmt) und zeichnet jeden `actuate`-Aufruf auf.
#[derive(Default)]
struct FakeBridgeIo {
    devices: Mutex<Vec<Value>>,
    calls: Mutex<Vec<(Value, Value)>>,
}

impl FakeBridgeIo {
    fn with_devices(devices: Vec<Value>) -> Self {
        Self { devices: Mutex::new(devices), calls: Mutex::new(Vec::new()) }
    }
    fn calls(&self) -> Vec<(Value, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl DeviceBridgeIo for FakeBridgeIo {
    fn available(&self) -> bool {
        true
    }
    async fn actuate(&self, device: &Value, command: &Value) -> Value {
        self.calls.lock().unwrap().push((device.clone(), command.clone()));
        json!({"ok": true})
    }
    fn command_key(&self, device: &Value, command: &Value) -> String {
        // Node `commandKey`: `${id}:${JSON.stringify(command)}`.
        format!("{}:{}", device.get("id").and_then(Value::as_str).unwrap_or_default(), command)
    }
    fn schedulable_devices(&self, _cfg: &Value) -> (Vec<Value>, Vec<Value>) {
        let list = self.devices.lock().unwrap().clone();
        let heaters: Vec<Value> = list.iter().filter(|d| d.get("kind") == Some(&json!("modulating"))).cloned().collect();
        (list, heaters)
    }
    fn heater_power_w(&self, args: &Value, _now_ms: f64) -> Value {
        // Überschuss-Folge wie Node: `surplusW` zwischen `minPowerW` und `maxPowerW` geklemmt.
        let surplus = args.get("surplusW").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
        let min = args.get("minPowerW").and_then(Value::as_f64).unwrap_or(0.0);
        let max = args.get("maxPowerW").and_then(Value::as_f64).unwrap_or(f64::MAX);
        json!({"powerW": num(surplus.clamp(min, max)), "reason": "surplus_follow"})
    }
    async fn ev_charging(&self, _ctx_now_ms: f64) -> Value {
        json!({"ok": true, "charging": false})
    }
}

/// Fall (a): die Schalt-Aufrufe der Brücke kommen am Port `device_bridge_io` an (der Fake zählt sie) —
/// nicht am direkt injizierten `ActuatorIo` der Brücke.
#[tokio::test]
async fn schalt_aufrufe_der_bruecke_kommen_am_port_an() {
    let ctx = test_ctx(json!({"devices": [heizstab()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    // Attrappe bleibt im Brücken-Konstruktor (Signatur wie die vorhandenen Tests); der Schalt-Weg muss sie
    // künftig NICHT mehr treffen — gezählt wird der Port.
    let io = Arc::new(FakeIo::default());
    let fake = Arc::new(FakeBridgeIo::with_devices(vec![heizstab()]));
    ctx.ports.device_bridge_io.install(Arc::clone(&fake) as Arc<dyn DeviceBridgeIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false);

    let res = bridge.tick().await;
    assert_eq!(res["ok"], json!(true), "{res}");
    // Der Zähler des Fakes muss laufen: Schalt-Aufrufe kommen über den Port an.
    let calls = fake.calls();
    assert!(!calls.is_empty(), "Schalt-Aufrufe müssen über den Port `device_bridge_io` ankommen (Zähler = {})", calls.len());
    // Es ist der Befehl für das modulierende Gerät (Leistung-Sollwert), wie im direkten Weg.
    assert!(
        calls.iter().any(|(d, c)| d.get("id") == Some(&json!("elwa")) && c.get("powerW").is_some()),
        "erwartet: actuate(\"elwa\", {{powerW: …}}), bekommen: {calls:?}"
    );
    // Derselbe Sollwert wie im direkten Weg (900 W Überschuss zwischen 400 und 1400 W geklemmt).
    assert_eq!(res["status"][0]["powerW"], json!(900), "{res}");
    assert_eq!(res["status"][0]["ok"], json!(true), "{res}");
}

/// Der Leer-Umsetzungs-Vertrag selbst (Node-Form der Vorgabe): `actuate` meldet „nicht verfügbar“.
#[tokio::test]
async fn leer_umsetzung_meldet_geraete_bruecke_io_nicht_verfuegbar() {
    let r = NoDeviceBridgeIo.actuate(&heizstab(), &json!({"powerW": 900})).await;
    assert_eq!(r, json!({"ok": false, "error": "device_bridge_io_unavailable"}), "{r}");
    assert_eq!(NoDeviceBridgeIo.command_key(&heizstab(), &json!({"powerW": 900})), "");
    assert_eq!(NoDeviceBridgeIo.schedulable_devices(&json!({})), (Vec::new(), Vec::new()));
    assert!(NoDeviceBridgeIo.heater_power_w(&json!({}), NOW_MS as f64).is_null());
    assert!(NoDeviceBridgeIo.ev_charging(NOW_MS as f64).await.is_null());
}

/// Fall (b): mit der Leer-Umsetzung [`NoDeviceBridgeIo`] im Port schaltet die Brücke nichts
/// (Attrappen-Endpunkt-Log leer, kein Befehl über den injizierten Aktor) und meldet
/// `{"ok":false,"error":"device_bridge_io_unavailable"}` — ohne zu paniken.
#[tokio::test]
async fn ohne_umsetzung_schaltet_die_bruecke_nichts_und_meldet_nicht_verfuegbar() {
    let ctx = test_ctx(json!({"devices": [heizstab()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    // Leer-Umsetzung ausdrücklich installieren (wie der Default-Slot — die Brücke darf nicht paniken
    // und nichts an den injizierten Aktor schicken).
    ctx.ports.device_bridge_io.install(Arc::new(NoDeviceBridgeIo) as Arc<dyn DeviceBridgeIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false);

    // Kein Panic: der Takt läuft durch und kommt zurück.
    let res = bridge.tick().await;
    assert!(log_of(&io).is_empty(), "die Brücke schaltet nichts am Endpunkt: {:?}", log_of(&io));
    assert_eq!(res["ok"], json!(false), "{res}");
    assert_eq!(res["error"], json!("device_bridge_io_unavailable"), "{res}");
    // Kein Sollwert-Schwindel: der fehlgeschlagene Takt legt keinen Sollwert in den Geräte-Plan.
    let plan = bridge.state()["optimizer"]["devicePlan"].clone();
    assert!(plan.is_null() || plan == json!([]), "{plan}");
}

/// Konfig zwischen den Takten umstellen (Config-Änderung wie nach dem Speichern: `ConfigHandle::publish`).
fn republish_devices(ctx: &dvhub_core::Ctx, devices: Value) {
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = json!({"devices": devices});
    lc.effective_config = json!({"devices": devices});
    ctx.config.publish(lc);
}

/// Gerät ohne `schedulable`-Flag: die echte `load_schedulable_devices` (`dvhub-devices`) überspringt es —
/// ein verdrahteter Port liefert für eine solche Konfig RECHTMÄSSIG eine leere Liste.
fn nicht_planbar() -> Value {
    json!({
        "id": "lampe", "name": "Lampe", "kind": "modulating",
        "plan": {"maxPowerW": 1000, "minPowerW": 0}, "endpoint": {"type": "mqtt_expose"}
    })
}

/// Verdrahteter Fake-Port ([`DeviceBridgeIo`]), der seine Geräteliste aus `cfg.devices` selbst ableitet —
/// gefiltert wie `load_schedulable_devices` (nur `schedulable === true`, wie `is_schedulable_device` in
/// `dvhub-devices`): für eine Konfig ohne planbares Gerät liefert er eine LEERE Liste — und zwar korrekt,
/// nicht „Port fehlt“ (Nachbesserung H1). Zählt jeden `actuate`-Aufruf wie [`FakeBridgeIo`].
#[derive(Default)]
struct CfgSchedulableIo(Mutex<Vec<(Value, Value)>>);

impl CfgSchedulableIo {
    fn calls(&self) -> Vec<(Value, Value)> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait]
impl DeviceBridgeIo for CfgSchedulableIo {
    fn available(&self) -> bool {
        true
    }
    async fn actuate(&self, device: &Value, command: &Value) -> Value {
        self.0.lock().unwrap().push((device.clone(), command.clone()));
        json!({"ok": true})
    }
    fn command_key(&self, device: &Value, command: &Value) -> String {
        // Node `commandKey`: `${id}:${JSON.stringify(command)}`.
        format!("{}:{}", device.get("id").and_then(Value::as_str).unwrap_or_default(), command)
    }
    fn schedulable_devices(&self, cfg: &Value) -> (Vec<Value>, Vec<Value>) {
        let all = cfg.get("devices").and_then(Value::as_array).cloned().unwrap_or_default();
        let list: Vec<Value> = all.iter().filter(|d| d.get("schedulable") == Some(&Value::Bool(true))).cloned().collect();
        let heaters: Vec<Value> = list.iter().filter(|d| d.get("kind") == Some(&json!("modulating"))).cloned().collect();
        (list, heaters)
    }
    fn heater_power_w(&self, args: &Value, _now_ms: f64) -> Value {
        // Überschuss-Folge wie Node: `surplusW` zwischen `minPowerW` und `maxPowerW` geklemmt.
        let surplus = args.get("surplusW").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
        let min = args.get("minPowerW").and_then(Value::as_f64).unwrap_or(0.0);
        let max = args.get("maxPowerW").and_then(Value::as_f64).unwrap_or(f64::MAX);
        json!({"powerW": num(surplus.clamp(min, max)), "reason": "surplus_follow"})
    }
    async fn ev_charging(&self, _ctx_now_ms: f64) -> Value {
        json!({"ok": true, "charging": false})
    }
}

/// Nachbesserung H1 (Beleg V1): verdrahteter Port + `cfg.devices` trägt AUSSCHLIESSLICH nicht-planbare
/// Geräte → der Frühabgang `device_bridge_io_unavailable` darf NICHT greifen (leere Port-Antwort ist hier ein
/// legitimer Konfig-Zustand, kein fehlender Port). BASE-Verhalten: `{"ok":true,"skipped":"no_devices"}` und
/// `devicePlan: []`. Rot vor dem Fix: die alte Bedingung („`cfg.devices` nicht leer“) meldete hier
/// `device_bridge_io_unavailable` und ließ Plan-Leerung entfallen.
#[tokio::test]
async fn verdrahteter_port_mit_nicht_planbaren_geraeten_laeuft_den_no_devices_pfad() {
    let ctx = test_ctx(json!({"devices": [nicht_planbar()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    let port = Arc::new(CfgSchedulableIo::default());
    ctx.ports.device_bridge_io.install(Arc::clone(&port) as Arc<dyn DeviceBridgeIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false);

    let res = bridge.tick().await;
    assert_eq!(res, json!({"ok": true, "skipped": "no_devices"}), "{res}");
    // Kein „nicht verfügbar“: der Takt muss den BASE-Pfad `no_devices` nehmen.
    assert!(res.get("error").is_none(), "Frühabgang darf nicht greifen: {res}");
    // Plan-Leerung läuft (BASE: `state.optimizer.devicePlan = []`, der Spiegel existiert immer).
    let plan = bridge.state()["optimizer"]["devicePlan"].clone();
    assert_eq!(plan, json!([]), "{plan}");
    // Der Schalt-Weg läuft über den verdrahteten Port — hier gibt es keine planbaren Geräte, also kein Befehl.
    assert!(port.calls().is_empty(), "kein planbares Gerät ⇒ kein Schalt-Befehl: {:?}", port.calls());
}

/// Nachbesserung H1 (Beleg V2): Takt 1 fährt das planbare Gerät auf 900 W; die Config-Änderung entfernt
/// das planbare Gerät (Takt 2: Port liefert für die neue Konfig leer). Dann muss der Takt 2 `stop_dropped`
/// ausführen können: `powerW: 0` für das entfernte Gerät, `no_devices` und gelöschter Plan — die alte Bedingung
/// hätte hier `device_bridge_io_unavailable` gemeldet, den Heizstab ungesteuert bei 900 W gelassen und den
/// alten Plan-Eintrag stehen lassen. Rot vor dem Fix (kein `powerW:0`-Befehl, Plan bleibt 900).
#[tokio::test]
async fn geraete_aus_der_config_entfernt_schaltet_aus_und_leert_den_plan() {
    let ctx = test_ctx(json!({"devices": [heizstab()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    let port = Arc::new(CfgSchedulableIo::default());
    ctx.ports.device_bridge_io.install(Arc::clone(&port) as Arc<dyn DeviceBridgeIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false);

    // Takt 1: planbares Gerät, 900 W Überschuss zwischen 400/1400 W.
    let r1 = bridge.tick().await;
    assert_eq!(r1["ok"], json!(true), "{r1}");
    assert_eq!(r1["status"][0]["powerW"], json!(900), "{r1}");
    assert_eq!(bridge.state()["optimizer"]["devicePlan"][0]["powerW"], json!(900), "{r1}");

    // Config-Änderung: das planbare Gerät ist weg, nur noch ein nicht-planierbares Gerät übrig.
    republish_devices(&ctx, json!([nicht_planbar()]));

    // Takt 2: kein Frühabgang, SONDERN `stop_dropped` + Plan-Leerung (BASE-Verhalten).
    let r2 = bridge.tick().await;
    assert_eq!(r2, json!({"ok": true, "skipped": "no_devices"}), "{r2}");
    assert!(
        port.calls().iter().any(|(d, c)| d.get("id") == Some(&json!("elwa")) && c == &json!({"powerW": 0})),
        "stop_dropped muss powerW:0 für das entfernte Gerät senden, Port-Log: {:?}",
        port.calls()
    );
    let plan = bridge.state()["optimizer"]["devicePlan"].clone();
    assert_eq!(plan, json!([]), "alter 900-W-Plan-Eintrag muss weg sein: {plan}");
}

/// Verdrahteter Fake-Port, dessen `schedulable_devices` ein Gerät mit `"invalid": true` wie die Validierung in
/// `load_schedulable_devices` weglässt (`schedulable: true` bleibt in der Konfiguration stehen). `available()` = `true`.
#[derive(Default)]
struct ValidatingIo(Mutex<Vec<(Value, Value)>>);

#[async_trait]
impl DeviceBridgeIo for ValidatingIo {
    fn available(&self) -> bool {
        true
    }
    async fn actuate(&self, device: &Value, command: &Value) -> Value {
        self.0.lock().unwrap().push((device.clone(), command.clone()));
        json!({"ok": true})
    }
    fn command_key(&self, device: &Value, command: &Value) -> String {
        format!("{}:{}", device.get("id").and_then(Value::as_str).unwrap_or_default(), command)
    }
    fn schedulable_devices(&self, cfg: &Value) -> (Vec<Value>, Vec<Value>) {
        let all = cfg.get("devices").and_then(Value::as_array).cloned().unwrap_or_default();
        let list: Vec<Value> = all.into_iter().filter(|d| d.get("invalid") != Some(&Value::Bool(true))).collect();
        (list.clone(), list)
    }
    fn heater_power_w(&self, args: &Value, _now_ms: f64) -> Value {
        let surplus = args.get("surplusW").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
        let min = args.get("minPowerW").and_then(Value::as_f64).unwrap_or(0.0);
        let max = args.get("maxPowerW").and_then(Value::as_f64).unwrap_or(f64::MAX);
        json!({"powerW": num(surplus.clamp(min, max)), "reason": "surplus_follow"})
    }
}

/// Node: sind alle planbaren Geräte nach einer Config-Änderung ungültig (`schedulable: true` bleibt, die Validierung
/// lässt sie weg), schaltet `stopDropped` das zuvor eingeschaltete Gerät genau einmal AUS. Rot mit der alten
/// Konfig-Heuristik (Takt brach mit `device_bridge_io_unavailable` vor `stop_dropped` ab, Gerät blieb AN).
#[tokio::test]
async fn ungueltig_gewordene_planbare_geraete_werden_genau_einmal_ausgeschaltet() {
    let ctx = test_ctx(json!({"devices": [heizstab()]}));
    let vw = ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    set_victron(&vw, json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let io = Arc::new(FakeIo::default());
    let port = Arc::new(ValidatingIo::default());
    ctx.ports.device_bridge_io.install(Arc::clone(&port) as Arc<dyn DeviceBridgeIo>);
    let bridge = EosDeviceBridge::new(ctx.clone(), Arc::clone(&io) as Arc<dyn ActuatorIo>).with_read_only(|| false);

    let r1 = bridge.tick().await;
    assert_eq!(r1["status"][0]["powerW"], json!(900), "{r1}");

    let mut ungueltig = heizstab();
    ungueltig["invalid"] = json!(true);
    republish_devices(&ctx, json!([ungueltig]));

    let r2 = bridge.tick().await;
    assert_eq!(r2, json!({"ok": true, "skipped": "no_devices"}), "{r2}");
    let _ = bridge.tick().await;
    let aus: Vec<_> =
        port.0.lock().unwrap().iter().filter(|(d, c)| d.get("id") == Some(&json!("elwa")) && c == &json!({"powerW": 0})).cloned().collect();
    assert_eq!(aus.len(), 1, "genau ein AUS-Befehl erwartet: {aus:?}");
    assert_eq!(bridge.state()["optimizer"]["devicePlan"], json!([]));
}

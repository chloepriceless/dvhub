//! `WallboxPort` an der Hauptwallbox: welcher Treiberschritt bei welcher Grenze, und wann die Grenze als angekommen gilt.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use async_trait::async_trait;
use common::FakeIo;
use dvhub_core::ports::{PortError, WallboxPort};
use dvhub_devices::wallbox_io::{Charger, ChargerRef, Io};
use dvhub_devices::wallbox_main_wallbox::{MainWallbox, MainWallboxDeps};
use dvhub_devices::wallbox_port::DeviceWallboxPort;
use dvhub_devices::wallbox_steps::StepOpts;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

struct Stub {
    api: bool,
    calls: Mutex<Vec<Value>>,
    status: Mutex<VecDeque<Value>>,
    limit_state: Value,
}
#[async_trait]
impl Charger for Stub {
    fn kind(&self) -> &'static str {
        "goe"
    }
    fn is_configured(&self) -> bool {
        true
    }
    fn has(&self, m: &str) -> bool {
        self.api && ["limit", "unlimit", "limitState"].contains(&m)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        self.calls.lock().unwrap().push(json!(["charge", a, o.resend]));
        json!({"ok": true})
    }
    async fn stop(&self, _: &StepOpts) -> Value {
        self.calls.lock().unwrap().push(json!(["stop"]));
        json!({"ok": true})
    }
    async fn release(&self) -> Value {
        self.calls.lock().unwrap().push(json!(["release"]));
        json!({"ok": true})
    }
    async fn status(&self, _: bool) -> Value {
        self.calls.lock().unwrap().push(json!(["status"]));
        self.status.lock().unwrap().pop_front().unwrap_or(json!({"ok": false}))
    }
    async fn limit(&self, a: f64, o: &StepOpts) -> Value {
        self.calls.lock().unwrap().push(json!(["limit", a, o.stepwise]));
        json!({"ok": true})
    }
    async fn unlimit(&self, _: Option<f64>) -> Value {
        self.calls.lock().unwrap().push(json!(["unlimit"]));
        json!({"ok": true})
    }
    async fn limit_state(&self, a: f64) -> Value {
        self.calls.lock().unwrap().push(json!(["limitState", a]));
        self.limit_state.clone()
    }
}

fn port(stub: Arc<Stub>, cfg: Value) -> (DeviceWallboxPort, Arc<FakeIo>) {
    let fake = Arc::new(FakeIo::new(&json!({})));
    let io: Io = fake.clone();
    let c: ChargerRef = stub;
    let ga: Arc<dyn Fn(&str) -> Option<ChargerRef> + Send + Sync> = Arc::new(move |_| Some(Arc::clone(&c)));
    let cf = cfg.clone();
    let cfg_fn: Arc<dyn Fn() -> Value + Send + Sync> = Arc::new(move || cf.clone());
    let main = MainWallbox::new(MainWallboxDeps {
        cfg: Arc::clone(&cfg_fn),
        evcc: None,
        charger_status: None,
        get_adapter: Arc::clone(&ga),
        get_bridge: Arc::new(|| None),
        io: io.clone(),
        unsupported_profiles: Arc::new(|| None),
    });
    (
        DeviceWallboxPort {
            main,
            cfg: cfg_fn,
            get_adapter: ga,
            io,
            evcc: None,
            charger_status: None,
            bridge: Arc::new(|| None),
            unsupported: Arc::new(|| None),
        },
        fake,
    )
}

fn stub(api: bool, status: Vec<Value>, limit_state: Value) -> Arc<Stub> {
    Arc::new(Stub { api, calls: Mutex::new(Vec::new()), status: Mutex::new(status.into()), limit_state })
}

fn goe() -> Value {
    json!({"wallbox": {"type": "goe"}})
}

#[tokio::test]
async fn grenz_api_mit_ruecklesung() {
    let s = stub(true, vec![], json!({"known": true, "active": true}));
    let (p, _) = port(Arc::clone(&s), goe());
    // 4 200 W / 690 = 6,08 A → 6 A (eine Nachkommastelle abgerundet, dann ganze A)
    let r = p.set_limit("goe", Some(4200.0), "p14a").await.unwrap();
    assert!(r.confirmed);
    assert_eq!(r.applied_w, Some(4140.0));
    assert_eq!(*s.calls.lock().unwrap(), vec![json!(["limit", 6.0, true]), json!(["limitState", 6.0])]);
    // Rücklesung sagt „nicht aktiv“ → nicht bestätigt
    let s = stub(true, vec![], json!({"known": true, "active": false}));
    let (p, _) = port(s, goe());
    assert!(!p.set_limit("main", Some(11000.0), "p14a").await.unwrap().confirmed);
}

#[tokio::test]
async fn unter_mindeststrom_stopp() {
    let s = stub(true, vec![json!({"ok": true, "charging": false})], Value::Null);
    let (p, _) = port(Arc::clone(&s), goe());
    let r = p.set_limit("goe", Some(4139.0), "p14a").await.unwrap();
    assert!(r.confirmed);
    assert_eq!(r.applied_w, Some(0.0));
    assert_eq!(*s.calls.lock().unwrap(), vec![json!(["stop"]), json!(["status"])]);
    // einphasig mit 8 A Mindeststrom: 1 800 W / 230 = 7,8 A < 8 → Stopp; lädt weiter → nicht bestätigt
    let s = stub(true, vec![json!({"ok": true, "charging": true})], Value::Null);
    let (p, _) = port(Arc::clone(&s), json!({"wallbox": {"type": "goe"}, "optimizer": {"evPhases": 1, "evMinCurrentA": 8}}));
    assert!(!p.set_limit("goe", Some(1800.0), "p14a").await.unwrap().confirmed);
}

#[tokio::test]
async fn ohne_grenz_api_nur_wenn_sie_laedt() {
    // lädt nicht → kein Ladebefehl (könnte sie starten), nicht bestätigt
    let s = stub(false, vec![json!({"ok": true, "charging": false})], Value::Null);
    let (p, _) = port(Arc::clone(&s), goe());
    let r = p.set_limit("goe", Some(6900.0), "p14a").await.unwrap();
    assert!(!r.confirmed);
    assert_eq!(*s.calls.lock().unwrap(), vec![json!(["status"])]);
    // lädt → charge(10 A, resend); danach 11 A / 7 245 W (= Grenze + 1 A bzw. + 5 %) → bestätigt, 11,5 A → nicht
    for (after, ok) in [
        (json!({"ok": true, "charging": true, "currentA": 11, "powerW": 7245}), true),
        (json!({"ok": true, "charging": true, "currentA": 11.5}), false),
    ] {
        let s = stub(false, vec![json!({"ok": true, "charging": true}), after], Value::Null);
        let (p, _) = port(Arc::clone(&s), goe());
        let r = p.set_limit("goe", Some(6900.0), "p14a").await.unwrap();
        assert_eq!(r.confirmed, ok);
        assert_eq!(s.calls.lock().unwrap()[1], json!(["charge", 10.0, true]));
    }
}

#[tokio::test]
async fn aufheben_not_halt_und_falsche_box() {
    let s = stub(true, vec![], Value::Null);
    let (p, fake) = port(Arc::clone(&s), goe());
    assert!(p.set_limit("goe", None, "p14a_end").await.unwrap().confirmed);
    assert_eq!(*s.calls.lock().unwrap(), vec![json!(["unlimit"])]);
    assert!(matches!(p.set_limit("keba", Some(5000.0), "x").await, Err(PortError::Unavailable(_))));
    fake.halted.store(true, Ordering::SeqCst);
    assert!(matches!(p.set_limit("goe", Some(5000.0), "x").await, Err(PortError::Rejected { .. })));
    assert_eq!(s.calls.lock().unwrap().len(), 1, "im Not-Halt kein Treiberaufruf");
}

// ---- Erweiterung für §14a: Brücke und Messwert ----------------------------------------------------

use dvhub_devices::evcc_integration::EvccApi;
use dvhub_devices::wallbox_charger_status::ChargerStatusView;
use dvhub_devices::wallbox_main_wallbox::{EvccBridgePort, EvccModeCommand};

/// Brücke wie Node `ctx.eosEvccBridge`: `gridCapBoundW()` 4140, `chargerSteerable()` false, `limitsChanged()` wirft.
struct Bridge(Mutex<Vec<&'static str>>);
#[async_trait]
impl EvccBridgePort for Bridge {
    async fn manual_mode(&self, _m: &str, _lp: Option<i64>, c: EvccModeCommand) -> Value {
        c(StepOpts::default()).await
    }
    fn grid_cap_bound_w(&self) -> Option<f64> {
        Some(4140.0)
    }
    fn charger_steerable(&self) -> Option<bool> {
        Some(false)
    }
    async fn tick(&self) {
        self.0.lock().unwrap().push("tick");
    }
    async fn limits_changed(&self) -> Result<(), String> {
        self.0.lock().unwrap().push("limitsChanged");
        Err("Wallbox antwortet nicht".into())
    }
}

struct Evcc;
#[async_trait]
impl EvccApi for Evcc {
    fn status(&self) -> Value {
        json!({"enabled": true, "lastPolledAt": 1_700_000_000_000_i64, "lastError": null, "loadpoints": [{"id": 1, "chargePowerW": 7200, "connected": true}]})
    }
    fn loadpoints(&self) -> Vec<Value> {
        Vec::new()
    }
    async fn set_mode(&self, _: i64, _: &str) -> Value {
        Value::Null
    }
    async fn set_max_current(&self, _: i64, _: f64) -> Value {
        Value::Null
    }
    async fn set_phases(&self, _: i64, _: f64) -> Value {
        Value::Null
    }
    async fn refresh(&self) -> bool {
        false
    }
}

struct Fresh(Option<Value>);
impl ChargerStatusView for Fresh {
    fn fresh(&self) -> Option<Value> {
        self.0.clone()
    }
    fn raw(&self) -> Value {
        Value::Null
    }
}

#[tokio::test]
async fn ohne_bruecke_wie_node_ohne_eos_evcc_bridge() {
    let (p, _) = port(stub(true, vec![], Value::Null), goe());
    assert!(!p.has_evcc_bridge());
    assert_eq!(p.grid_cap_bound_w(), None);
    assert_eq!(p.charger_steerable(), None);
    assert!(p.limits_changed().await.is_ok());
    p.tick().await;
}

#[tokio::test]
async fn bruecke_wird_durchgereicht() {
    let (mut p, _) = port(stub(true, vec![], Value::Null), goe());
    let b = Arc::new(Bridge(Mutex::new(Vec::new())));
    let b2 = Arc::clone(&b) as Arc<dyn EvccBridgePort>;
    p.bridge = Arc::new(move || Some(Arc::clone(&b2)));
    assert!(p.has_evcc_bridge());
    assert_eq!(p.grid_cap_bound_w(), Some(4140.0));
    assert_eq!(p.charger_steerable(), Some(false));
    p.tick().await;
    match p.limits_changed().await {
        Err(PortError::Other(e)) => {
            assert_eq!(e, "Wallbox antwortet nicht", "Node: pushLog(paragraph14a_wallbox_error, {{error: e.message}})")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(*b.0.lock().unwrap(), vec!["tick", "limitsChanged"]);
}

/// Messwert in Node-Form: `evcc` = `ctx.evccIntegration.getStatus()`, `charger` = `ctx.chargerStatus.fresh()` (null,
/// wenn nicht frisch) – der §14a-Dienst wählt je nach `bc.charger` (Node `wallboxState`).
#[tokio::test]
async fn messwert_fuer_p14a() {
    let (mut p, _) = port(stub(true, vec![], Value::Null), goe());
    assert_eq!(p.status_json(), json!({"evcc": null, "charger": null}));
    p.evcc = Some(Arc::new(Evcc));
    p.charger_status = Some(Arc::new(Fresh(Some(json!({"ok": true, "at": 5, "powerW": 4100, "connected": true})))));
    assert_eq!(p.status_json(), json!({"evcc": Evcc.status(), "charger": {"ok": true, "at": 5, "powerW": 4100, "connected": true}}));
    p.charger_status = Some(Arc::new(Fresh(None)));
    assert_eq!(p.status_json()["charger"], Value::Null);
}

/// P04-10: der Port beantwortet Nodes `victronWallboxBlocked(cfg)` mit der Liste der mitgelieferten Profile.
#[test]
fn victron_wallbox_gesperrt_nach_profilliste() {
    let (mut p, _) = port(stub(true, vec![], json!({})), goe());
    let set: std::collections::BTreeSet<String> = ["sungrow".to_string()].into();
    p.unsupported = Arc::new(move || Some(set.clone()));
    assert_eq!(p.victron_wallbox_blocked(&json!({"manufacturer": " Sungrow "})), Some(true));
    assert_eq!(p.victron_wallbox_blocked(&json!({"manufacturer": "bridge-mqtt"})), Some(false));
    assert_eq!(p.victron_wallbox_blocked(&json!({"manufacturer": "victron"})), Some(false));
    assert_eq!(p.victron_wallbox_blocked(&json!({"manufacturer": null})), Some(false));
}

/// Mehrbytezeichen im Host dürfen beim Präfix-Vergleich nicht panicken (Release: panic=abort).
#[test]
fn host_mit_mehrbytezeichen_panickt_nicht() {
    use dvhub_devices::wallbox_io::host_port;
    assert_eq!(host_port("garageä.local", 80), ("garageä.local".to_string(), 80));
    assert_eq!(host_port("ääää:81", 80), ("ääää".to_string(), 81));
    assert_eq!(host_port("HTTP://box.local:8080/x", 80), ("box.local".to_string(), 8080));
}

#[tokio::test]
async fn wattpilot_host_mit_mehrbytezeichen_panickt_nicht() {
    use dvhub_devices::wallbox_wattpilot::create_wattpilot_adapter;
    let io: dvhub_devices::wallbox_io::Io = std::sync::Arc::new(common::FakeIo::new(&serde_json::json!({})));
    let a = create_wattpilot_adapter(std::sync::Arc::new(|| serde_json::json!({"host": "garageä.local", "password": "x"})), io);
    let r = a.status(false).await;
    assert_eq!(r["ok"], serde_json::json!(false));
}

/// CHARX-Ladepunkt 66 bis 99 ergibt Adressen über 65535; es darf nichts in falsche Register gehen.
#[tokio::test]
async fn charx_ladepunkt_ausserhalb_schreibt_nichts() {
    use dvhub_devices::wallbox_charx::create_charx_adapter;
    let fake = Arc::new(FakeIo::new(&json!({})));
    let io: Io = fake.clone();
    let a = create_charx_adapter(Arc::new(|| json!({"host": "192.168.1.5", "chargePoint": 66})), io);
    for r in [a.stop(&StepOpts::default()).await, a.release().await, a.charge(10.0, &StepOpts::default()).await] {
        assert_eq!(r["ok"], json!(false), "{r}");
    }
    let writes: Vec<Value> = fake.trace.lock().unwrap().iter().filter(|e| e["op"] != json!("read")).cloned().collect();
    assert!(writes.is_empty(), "{writes:?}");
}

struct StatusBox {
    antworten: Mutex<VecDeque<Value>>,
}

#[async_trait]
impl Charger for StatusBox {
    fn kind(&self) -> &'static str {
        "test"
    }
    fn is_configured(&self) -> bool {
        true
    }
    async fn charge(&self, _: f64, _: &StepOpts) -> Value {
        json!({"ok": true})
    }
    async fn stop(&self, _: &StepOpts) -> Value {
        json!({"ok": true})
    }
    async fn release(&self) -> Value {
        json!({"ok": true})
    }
    async fn status(&self, _: bool) -> Value {
        self.antworten.lock().unwrap().pop_front().unwrap_or(json!({"ok": false, "error": "leer"}))
    }
}

fn poller(typ: Arc<Mutex<&'static str>>, box_: Arc<StatusBox>) -> Arc<dvhub_devices::wallbox_charger_status::ChargerStatusPoller> {
    let t = Arc::clone(&typ);
    dvhub_devices::wallbox_charger_status::ChargerStatusPoller::new(
        Arc::new(move || json!({"wallbox": {"type": *t.lock().unwrap()}})),
        Arc::new(move |_| Some(box_.clone() as ChargerRef)),
        Arc::new(dvhub_types::FakeClock::new(1_700_000_000_000)),
    )
}

/// Ein unbekannter Fahrzeug-Ladestand (`null`) darf nicht als 0 % weitergereicht werden.
#[tokio::test]
async fn fehlender_ladestand_bleibt_unbekannt() {
    let b = Arc::new(StatusBox {
        antworten: Mutex::new(VecDeque::from([json!({"ok": true, "connected": true, "powerW": 0, "vehicleSocPct": null})])),
    });
    let v = poller(Arc::new(Mutex::new("heidelberg")), b).poll().await;
    assert_eq!(v["ok"], json!(true), "{v}");
    assert_eq!(v["vehicleSocPct"], Value::Null, "{v}");
}

/// Schlägt die erste Abfrage nach einem Typwechsel fehl, gelten die Werte der alten Box nicht weiter.
#[tokio::test]
async fn fehler_nach_typwechsel_erbt_keine_werte_der_alten_box() {
    let ok = json!({"ok": true, "connected": true, "powerW": 3700, "vehicleSocPct": 50});
    let b = Arc::new(StatusBox { antworten: Mutex::new(VecDeque::from([ok, json!({"ok": false, "error": "weg"})])) });
    let typ = Arc::new(Mutex::new("heidelberg"));
    let p = poller(Arc::clone(&typ), b);
    assert_eq!(p.poll().await["ok"], json!(true));
    *typ.lock().unwrap() = "bender";
    let v = p.poll().await;
    assert_eq!(v["ok"], json!(false), "{v}");
    assert_eq!(v["type"], json!("bender"));
    assert!(v.get("powerW").is_none(), "{v}");
    assert!(p.fresh().is_none());
}

struct ImmerAusnahme;
#[async_trait]
impl dvhub_core::ports::RegisterRead for ImmerAusnahme {
    async fn read(&self, _: dvhub_core::ports::RegisterReadRequest) -> dvhub_core::ports::PortResult<Vec<u16>> {
        Err(dvhub_core::ports::PortError::Rejected { code: "modbus_exception".into(), message: Some("modbus exception 2".into()) })
    }
}

/// Die Modbus-Ausnahme muss im Fehlertext der Leser bleiben (em2go erkennt daran `unsupported`).
#[tokio::test]
async fn modbus_ausnahme_bleibt_im_lesefehler() {
    use dvhub_devices::wallbox_io::{MbConn, WallboxIo};
    let ctx = dvhub_core::Ctx::for_tests(
        dvhub_core::empty_config("/x/config.json"),
        Arc::new(dvhub_types::FakeClock::new(1)),
        dvhub_core::Paths::for_tests(std::env::temp_dir()),
    );
    ctx.ports.register_read.install(Arc::new(ImmerAusnahme));
    let io = dvhub_devices::wallbox_ctx::CtxIo::new(ctx);
    let c = MbConn { host: "127.0.0.1".into(), port: 1, unit_id: 1, timeout_ms: 10 };
    let e = io.mb_read(&c, 3, 100, 1).await.unwrap_err();
    assert!(e.to_lowercase().contains("modbus exception"), "{e}");
}

/// Unbekannte Vorlage darf keine gespeicherten Zugangsdaten zurückgeben.
#[test]
fn unbekannte_vorlage_gibt_keine_parameter_zurueck() {
    let v = json!({"enabled": true, "template": "gibt-es-nicht", "params": {"password": "geheim", "token": "t0k"}});
    let m = dvhub_devices::vehicle_evcc::mask_vehicle_settings(&v);
    assert!(!m.to_string().contains("geheim") && !m.to_string().contains("t0k"), "{m}");
}

//! P03 Senken hinter dem Tor: MQTT, HTTP, EEBUS, OCPP, Abholung – je Senke Zustellung wie Node `classifySinkResult` /
//! `classifySinkError` (services/gate/delivery.js @84694cce), Draht-Angaben im Ereignis und eine Not-Halt-Matrix
//! (Eintritt neutralisiert genau einmal durch die Senke, im Not-Halt erreicht nichts den Transport, nach dem Aufheben
//! wieder). Der Verteiler zäunt bei der Sperrmarke jede Senke (A13).

mod common;
use common::{Collect, all_classes, num, send, tick};
use dvhub_gate::sinks::eebus::{EebusChannel, EebusCommand, EebusError, EebusReply, EebusSink};
use dvhub_gate::sinks::http::{HttpError, HttpRequest, HttpSink, HttpTarget, HttpTransport};
use dvhub_gate::sinks::mqtt::{MqttPublisher, MqttSchema, MqttSink, PublishAck, PublishError};
use dvhub_gate::sinks::ocpp::{OcppChannel, OcppError, OcppReply, OcppSink};
use dvhub_gate::sinks::pickup::{PickupSink, suspension_of};
use dvhub_gate::sinks::{AttachError, BoxFut, SinkRouter};
use dvhub_gate::{
    Action, Delivery, Gate, GateOp, LegacyCall, LegacyFn, NeutralPolicy, PointPolicy, Policies, ReleaseState, Settings, Sink, SinkError,
    TargetClass, WireOp,
};
use dvhub_record::write::{EngValue, Impl, Kind, Layer, Loop, Mode, Outcome, TargetKind, Tick};
use dvhub_types::FakeClock;
use serde_json::{Value as J, json};
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<String>>>;

fn log() -> Log {
    Arc::default()
}
fn calls(l: &Log) -> Vec<String> {
    l.lock().expect("lock").clone()
}

/// Antworten der Fake-Transporte (der Reihe nach, danach Standard).
#[derive(Clone)]
struct Script<T: Clone>(Arc<Mutex<Vec<T>>>);
impl<T: Clone> Default for Script<T> {
    fn default() -> Self {
        Self(Arc::default())
    }
}
impl<T: Clone> Script<T> {
    fn push(&self, t: T) {
        self.0.lock().expect("lock").push(t);
    }
    fn next(&self) -> Option<T> {
        let mut v = self.0.lock().expect("lock");
        (!v.is_empty()).then(|| v.remove(0))
    }
}

struct FakeMqtt {
    log: Log,
    push_only: bool,
    connected: Arc<Mutex<bool>>,
    answers: Script<Result<PublishAck, PublishError>>,
}
impl MqttPublisher for FakeMqtt {
    fn push_only(&self) -> bool {
        self.push_only
    }
    fn connected(&self) -> bool {
        *self.connected.lock().expect("lock")
    }
    fn publish<'a>(&'a self, topic: &'a str, payload: Vec<u8>, qos: u8) -> BoxFut<'a, Result<PublishAck, PublishError>> {
        self.log.lock().expect("lock").push(format!("{topic} {} q{qos}", String::from_utf8_lossy(&payload)));
        let a = self.answers.next().unwrap_or(Ok(PublishAck::default()));
        Box::pin(async move { a })
    }
}

struct FakeHttp {
    log: Log,
    answers: Script<Result<u16, HttpError>>,
}
impl HttpTransport for FakeHttp {
    fn request<'a>(&'a self, r: HttpRequest) -> BoxFut<'a, Result<u16, HttpError>> {
        self.log.lock().expect("lock").push(format!("{} {} {}", r.method, r.url, r.body.unwrap_or_default()));
        let a = self.answers.next().unwrap_or(Ok(200));
        Box::pin(async move { a })
    }
}

struct FakeEebus {
    log: Log,
    answers: Script<Result<EebusReply, EebusError>>,
}
impl EebusChannel for FakeEebus {
    fn send(&self, cmd: J) -> BoxFut<'_, Result<EebusReply, EebusError>> {
        self.log.lock().expect("lock").push(cmd.to_string());
        let a = self.answers.next().unwrap_or(Ok(EebusReply { ok: true, error: None }));
        Box::pin(async move { a })
    }
}

struct FakeOcpp {
    log: Log,
    answers: Script<Result<OcppReply, OcppError>>,
    connector: Arc<Mutex<Option<(String, bool)>>>,
}
impl OcppChannel for FakeOcpp {
    fn call<'a>(&'a self, cp: &'a str, action: &'a str, payload: J) -> BoxFut<'a, Result<OcppReply, OcppError>> {
        self.log.lock().expect("lock").push(format!("{cp} {action} {payload}"));
        let a = self.answers.next().unwrap_or(Ok(OcppReply { status: Some("Accepted".into()) }));
        Box::pin(async move { a })
    }
    fn connector(&self, _cp: &str, _c: u32) -> Option<(String, bool)> {
        self.connector.lock().expect("lock").clone()
    }
}

fn pol(class: TargetClass, resource: &str, kind: TargetKind, neutral: NeutralPolicy) -> PointPolicy {
    PointPolicy {
        class,
        resource: resource.into(),
        order: dvhub_gate::DEFAULT_ORDER,
        neutral,
        tolerance: 0.5,
        unit: None,
        target_kind: kind,
        write: None,
        floor: false,
    }
}

struct Rig {
    gate: Arc<Gate<Arc<SinkRouter>, FakeClock>>,
    out: Arc<Collect>,
    router: Arc<SinkRouter>,
    mqtt: Log,
    mqtt_connected: Arc<Mutex<bool>>,
    mqtt_answers: Script<Result<PublishAck, PublishError>>,
    http: Log,
    http_answers: Script<Result<u16, HttpError>>,
    eebus: Log,
    eebus_answers: Script<Result<EebusReply, EebusError>>,
    ocpp: Log,
    ocpp_answers: Script<Result<OcppReply, OcppError>>,
    ocpp_connector: Arc<Mutex<Option<(String, bool)>>>,
    pickup: Arc<PickupSink>,
}

/// Geräte: `venus` (MQTT Venus), `bridge` (MQTT ohne Broker), `goe` (HTTP), `wp` (EEBUS LPC), `ocpp` (OCPP),
/// `loxone` (Abholung). Jedes Ziel mit Neutralwert (außer dem Netz-Sollwert der GX, E14a).
fn rig() -> Rig {
    let (mqtt, http, eebus, ocpp) = (log(), log(), log(), log());
    let mqtt_connected = Arc::new(Mutex::new(true));
    let mqtt_answers = Script::default();
    let http_answers = Script::default();
    let eebus_answers = Script::default();
    let ocpp_answers = Script::default();
    let ocpp_connector = Arc::new(Mutex::new(None));
    let router = Arc::new(SinkRouter::new());
    let venus = FakeMqtt { log: mqtt.clone(), push_only: false, connected: mqtt_connected.clone(), answers: mqtt_answers.clone() };
    router.attach("venus", Arc::new(MqttSink::new(MqttSchema::Venus { portal_id: "c0ffee".into() }, 0, Arc::new(venus)))).expect("venus");
    let bridge = FakeMqtt { log: mqtt.clone(), push_only: true, connected: Arc::new(Mutex::new(false)), answers: Script::default() };
    router.attach("bridge", Arc::new(MqttSink::new(MqttSchema::Dvhub { prefix: "dvhub".into() }, 0, Arc::new(bridge)))).expect("bridge");
    let goe = HttpSink::new(Arc::new(FakeHttp { log: http.clone(), answers: http_answers.clone() })).with_target(
        "currentA",
        HttpTarget {
            method: "GET".into(),
            url: "http://192.0.2.30/api/set?amx={value}".into(),
            body: None,
            headers: vec![],
            timeout_ms: Some(3000),
        },
    );
    router.attach("goe", Arc::new(goe)).expect("goe");
    let wp = EebusSink::new(Arc::new(FakeEebus { log: eebus.clone(), answers: eebus_answers.clone() }))
        .with_point("lpcLimitW", EebusCommand::DeviceLimit { uc: "lpc".into(), entity: "e1".into(), duration_s: 900 });
    router.attach("wp", Arc::new(wp)).expect("wp");
    let oc =
        OcppSink::new("CP1", 1, Arc::new(FakeOcpp { log: ocpp.clone(), answers: ocpp_answers.clone(), connector: ocpp_connector.clone() }));
    router.attach("ocpp", Arc::new(oc)).expect("ocpp");
    let pickup = Arc::new(PickupSink::new());
    router.attach("loxone", pickup.clone()).expect("loxone");

    let mut p = Policies::default();
    p.insert("venus", "maxDischargeW", pol(TargetClass::BatteryGrid, "batteryControl", TargetKind::Mqtt, NeutralPolicy::Fixed(num(-1.0))));
    p.insert("venus", "gridSetpointW", pol(TargetClass::BatteryGrid, "batteryControl", TargetKind::Mqtt, NeutralPolicy::Never));
    p.insert(
        "bridge",
        "minSocPct",
        pol(TargetClass::BatteryGrid, "batteryControlBridge", TargetKind::Mqtt, NeutralPolicy::Fixed(num(10.0))),
    );
    p.insert("goe", "currentA", pol(TargetClass::Wallbox, "wallboxCurrent", TargetKind::Http, NeutralPolicy::Fixed(num(0.0))));
    p.insert("wp", "lpcLimitW", pol(TargetClass::P14a, "lpc", TargetKind::Eebus, NeutralPolicy::Fixed(EngValue::Bool(false))));
    p.insert(
        "ocpp",
        "chargeCurrentA",
        pol(TargetClass::Wallbox, "ocppCurrent", TargetKind::Ocpp, NeutralPolicy::Fixed(EngValue::Bool(false))),
    );
    p.insert("loxone", "heatW", pol(TargetClass::Devices, "loxoneHeat", TargetKind::Http, NeutralPolicy::Fixed(num(0.0))));
    let s = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: all_classes(),
        state_path: None,
        config_rev: Some("sha256:test".into()),
        license_pro: true,
    };
    let out = Arc::new(Collect::default());
    let gate = Arc::new(Gate::new(router.clone(), FakeClock::new(1_762_780_000_000), out.clone(), s, p));
    for d in ["venus", "bridge", "goe", "wp", "ocpp", "loxone"] {
        gate.set_release(d, ReleaseState::Open);
    }
    Rig {
        gate,
        out,
        router,
        mqtt,
        mqtt_connected,
        mqtt_answers,
        http,
        http_answers,
        eebus,
        eebus_answers,
        ocpp,
        ocpp_answers,
        ocpp_connector,
        pickup,
    }
}

fn op(device: &str, point: &str, v: EngValue) -> GateOp {
    let mut o = common::intent(device, point, 0.0, "rule:test");
    o.value = v;
    o
}

async fn w(r: &Rig, device: &str, point: &str, v: EngValue) -> dvhub_gate::SubmitResult {
    send(&r.gate, op(device, point, v)).await
}

fn wire_event(r: &Rig, op_id: &str) -> J {
    let evs = r.out.0.lock().expect("lock").clone();
    let e = evs.iter().find(|e| e.op_id == op_id && e.layer == Layer::Wire).expect("Draht-Ereignis");
    serde_json::to_value(e).expect("json")
}

// ── MQTT ────────────────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn mqtt_venus_topic_nutzlast_und_zustellung_ohne_quittung() {
    let r = rig();
    let a = w(&r, "venus", "maxDischargeW", num(1700.0)).await;
    assert_eq!((a.outcome, a.delivery, a.detail.as_deref()), (Outcome::Ok, Some(Delivery::Unknown), Some("no_ack")), "{a:?}");
    assert_eq!(calls(&r.mqtt), vec![r#"W/c0ffee/settings/0/Settings/CGwacs/MaxDischargePower {"value":1700} q0"#]);
    let e = wire_event(&r, &a.op_id);
    assert_eq!(e["wire"]["topic"], "W/c0ffee/settings/0/Settings/CGwacs/MaxDischargePower", "{e}");
    // Belegte Wirkung → acked.
    r.mqtt_answers.push(Ok(PublishAck { acked: true }));
    let b = w(&r, "venus", "maxDischargeW", num(1800.0)).await;
    assert_eq!((b.delivery, b.detail.as_deref()), (Some(Delivery::Acked), None));
}

#[tokio::test]
async fn mqtt_ohne_broker_abholung_offen_ohne_senden() {
    let r = rig();
    let a = w(&r, "bridge", "minSocPct", num(20.0)).await;
    assert_eq!((a.outcome, a.delivery, a.detail.as_deref()), (Outcome::Ok, Some(Delivery::Unknown), Some("pickupPending")));
    assert!(calls(&r.mqtt).is_empty(), "ohne Broker wird nie gesendet");
    let e = wire_event(&r, &a.op_id);
    assert_eq!(e["wire"]["topic"], "dvhub/control/min_soc_pct/set");
}

#[tokio::test]
async fn mqtt_fehler_nicht_verbunden_unbestimmt_nicht_gesendet_ausdruecklich() {
    let r = rig();
    *r.mqtt_connected.lock().expect("lock") = false;
    let a = w(&r, "venus", "maxDischargeW", num(1700.0)).await;
    assert_eq!((a.outcome, a.delivery), (Outcome::Error, Some(Delivery::Unknown)), "Node classifySinkError: kein Raten");
    *r.mqtt_connected.lock().expect("lock") = true;
    r.mqtt_answers.push(Err(PublishError::NotSent("queue full".into())));
    let b = w(&r, "venus", "maxDischargeW", num(1750.0)).await;
    assert_eq!((b.outcome, b.delivery), (Outcome::Error, Some(Delivery::NotSent)));
}

#[tokio::test]
async fn mqtt_punkt_ohne_topic_wird_nie_gesendet() {
    let r = rig();
    let mut p = Policies::default();
    p.insert("venus", "unbekannt", pol(TargetClass::BatteryGrid, "x", TargetKind::Mqtt, NeutralPolicy::Never));
    let s = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: all_classes(),
        state_path: None,
        config_rev: None,
        license_pro: true,
    };
    let g = Gate::new(r.router.clone(), FakeClock::new(1), r.out.clone(), s, p);
    g.set_release("venus", ReleaseState::Open);
    let a = send(&g, op("venus", "unbekannt", num(1.0))).await;
    assert_eq!((a.outcome, a.delivery, a.detail.as_deref()), (Outcome::BlockedGate, None, Some("encode")), "{a:?}");
    assert!(calls(&r.mqtt).is_empty());
}

// ── HTTP ────────────────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn http_vorlage_methode_url_und_zustellung() {
    let r = rig();
    let a = w(&r, "goe", "currentA", num(16.0)).await;
    assert_eq!((a.outcome, a.delivery), (Outcome::Ok, Some(Delivery::Acked)));
    assert_eq!(calls(&r.http), vec!["GET http://192.0.2.30/api/set?amx=16 "]);
    let e = wire_event(&r, &a.op_id);
    assert_eq!((e["wire"]["method"].clone(), e["wire"]["url"].clone()), (json!("GET"), json!("http://192.0.2.30/api/set?amx=16")));
    r.http_answers.push(Ok(500));
    let b = w(&r, "goe", "currentA", num(10.0)).await;
    assert_eq!((b.outcome, b.delivery), (Outcome::Error, Some(Delivery::Unknown)), "Status ≠ 2xx: womöglich angekommen");
    r.http_answers.push(Err(HttpError::Connect("ECONNREFUSED".into())));
    let c = w(&r, "goe", "currentA", num(8.0)).await;
    assert_eq!((c.outcome, c.delivery), (Outcome::Error, Some(Delivery::NotSent)));
    r.http_answers.push(Err(HttpError::Other("timeout".into())));
    let d = w(&r, "goe", "currentA", num(7.0)).await;
    assert_eq!(d.delivery, Some(Delivery::Unknown));
}

// ── EEBUS ───────────────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn eebus_device_limit_zeile_und_zustellung() {
    let r = rig();
    let a = w(&r, "wp", "lpcLimitW", num(4200.0)).await;
    assert_eq!((a.outcome, a.delivery), (Outcome::Ok, Some(Delivery::Acked)));
    let c: J = serde_json::from_str(&calls(&r.eebus)[0]).expect("json");
    assert_eq!(c, json!({"cmd":"device_limit","uc":"lpc","entity":"e1","w":4200,"duration_s":900,"active":true}));
    assert_eq!(wire_event(&r, &a.op_id)["wire"]["cmd"], "device_limit");
    for (ans, want) in [
        (Ok(EebusReply { ok: false, error: Some("unknown device entity".into()) }), Delivery::Rejected),
        (Ok(EebusReply { ok: false, error: Some("write failed".into()) }), Delivery::Unknown),
        (Err(EebusError::Timeout), Delivery::Unknown),
        (Err(EebusError::NotRunning), Delivery::NotSent),
        (Err(EebusError::WriteFailed("EPIPE".into())), Delivery::NotSent),
    ] {
        r.eebus_answers.push(ans.clone());
        let x = w(&r, "wp", "lpcLimitW", num(4000.0 + calls(&r.eebus).len() as f64)).await;
        assert_eq!((x.outcome, x.delivery), (Outcome::Error, Some(want)), "{ans:?}");
    }
}

// ── OCPP ────────────────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn ocpp_ladeprofil_start_und_zustellung() {
    let r = rig();
    *r.ocpp_connector.lock().expect("lock") = Some(("Preparing".into(), false));
    let a = w(&r, "ocpp", "chargeCurrentA", num(4.7)).await;
    assert_eq!((a.outcome, a.delivery), (Outcome::Ok, Some(Delivery::Acked)));
    let c = calls(&r.ocpp);
    assert_eq!(c.len(), 2, "{c:?}");
    assert!(
        c[0].starts_with("CP1 SetChargingProfile ") && c[0].contains(r#""limit":6"#) && c[0].contains(r#""chargingProfileId":4711"#),
        "{c:?}"
    );
    assert_eq!(c[1], r#"CP1 RemoteStartTransaction {"connectorId":1,"idTag":"DVhub"}"#);
    assert_eq!(wire_event(&r, &a.op_id)["wire"]["cmd"], "SetChargingProfile");
    *r.ocpp_connector.lock().expect("lock") = Some(("Charging".into(), true));
    let b = w(&r, "ocpp", "chargeCurrentA", num(0.0)).await;
    assert_eq!(b.delivery, Some(Delivery::Acked));
    assert!(calls(&r.ocpp)[2].contains(r#""limit":0"#), "0 A = Stopp, kein Start");
    assert_eq!(calls(&r.ocpp).len(), 3);
    for (ans, want) in [
        (Ok(OcppReply { status: Some("Rejected".into()) }), Delivery::Rejected),
        (Err(OcppError::CallError("NotImplemented".into())), Delivery::Rejected),
        (Err(OcppError::NotConnected), Delivery::NotSent),
        (Err(OcppError::Other("timeout".into())), Delivery::Unknown),
    ] {
        r.ocpp_answers.push(ans.clone());
        let x = w(&r, "ocpp", "chargeCurrentA", num(10.0 + calls(&r.ocpp).len() as f64)).await;
        assert_eq!((x.outcome, x.delivery), (Outcome::Error, Some(want)), "{ans:?}");
    }
}

// ── Abholung ────────────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn abholung_legt_ab_und_gibt_nur_bei_offenem_tor_heraus() {
    let r = rig();
    let a = w(&r, "loxone", "heatW", num(1500.0)).await;
    assert_eq!((a.outcome, a.delivery, a.detail.as_deref()), (Outcome::Ok, Some(Delivery::Unknown), Some("pickupPending")));
    assert_eq!(r.pickup.value("loxone", "heatW"), Some(num(1500.0)));
    assert_eq!(suspension_of(r.gate.pickup_verdict("loxone").ok()), None);
    r.gate.enter_halt("api", tick(5)).await;
    assert_eq!(suspension_of(r.gate.pickup_verdict("loxone").ok()), Some("not_halt"));
    assert_eq!(suspension_of(r.gate.pickup_verdict("").ok()), Some("gate_error"));
}

// ── Not-Halt-Matrix je Senke ────────────────────────────────────────────────────────────────────────────────

/// Je Senke: (Gerät, Punkt, Steuerwert, Wert nach dem Aufheben, Transport-Protokoll, erwartete Neutral-Zeile).
#[tokio::test]
async fn not_halt_matrix_je_senke() {
    let r = rig();
    let faelle: Vec<(&str, &str, EngValue, &Log, &str)> = vec![
        ("venus", "maxDischargeW", num(1700.0), &r.mqtt, r#"MaxDischargePower {"value":-1}"#),
        ("goe", "currentA", num(16.0), &r.http, "amx=0"),
        ("wp", "lpcLimitW", num(4200.0), &r.eebus, r#""active":false"#),
        ("ocpp", "chargeCurrentA", num(16.0), &r.ocpp, "ClearChargingProfile"),
    ];
    for (d, p, v, _, _) in &faelle {
        let a = w(&r, d, p, v.clone()).await;
        assert_eq!(a.outcome, Outcome::Ok, "{d}: {a:?}");
    }
    // Netz-Sollwert besitzt DVhub auch, wird aber nie neutralisiert (E14a).
    assert_eq!(w(&r, "venus", "gridSetpointW", num(-2000.0)).await.outcome, Outcome::Ok);
    let w_l = w(&r, "loxone", "heatW", num(1500.0)).await;
    assert_eq!(w_l.outcome, Outcome::Ok);
    let n0: Vec<usize> = faelle.iter().map(|f| calls(f.3).len()).collect();
    let mq0 = calls(&r.mqtt).len();

    let rep = r.gate.enter_halt("api", tick(9)).await;
    for (i, (d, p, _, l, neutral)) in faelle.iter().enumerate() {
        let neu = calls(l)[n0[i]..].to_vec();
        let neu: Vec<_> = neu.into_iter().filter(|c| !c.contains("AcPowerSetPoint")).collect();
        assert_eq!(neu.len(), if *d == "venus" { calls(&r.mqtt).len() - mq0 } else { 1 }, "{d}: genau eine Neutralisierung {neu:?}");
        assert!(neu.iter().any(|c| c.contains(neutral)), "{d}: Neutralwert {neutral} erwartet, kam {neu:?}");
        let x = rep.results.iter().find(|x| x.device == *d && x.point == *p).expect("Ergebnis");
        assert!(x.delivery.is_some(), "{d}: Neutralisierung versucht {x:?}");
    }
    assert!(calls(&r.mqtt)[mq0..].iter().all(|c| !c.contains("AcPowerSetPoint")), "Netz-Sollwert nie");
    assert_eq!(r.pickup.value("loxone", "heatW"), Some(num(0.0)), "Abholpuffer neutralisiert");

    // Im Not-Halt: jede Absicht gesperrt, kein Transport erreicht.
    let vor: Vec<usize> = faelle.iter().map(|f| calls(f.3).len()).collect();
    for (d, p, v, _, _) in &faelle {
        let x = w(&r, d, p, v.clone()).await;
        assert_eq!((x.outcome, x.detail.as_deref(), x.delivery), (Outcome::BlockedNothalt, Some("not_halt"), None), "{d}");
    }
    let x = w(&r, "loxone", "heatW", num(1500.0)).await;
    assert_eq!(x.outcome, Outcome::BlockedNothalt);
    assert_eq!(r.pickup.value("loxone", "heatW"), Some(num(0.0)), "Abholpuffer bleibt neutral");
    let nach: Vec<usize> = faelle.iter().map(|f| calls(f.3).len()).collect();
    assert_eq!(vor, nach, "im Not-Halt erreicht nichts einen Transport");

    // Aufheben: wieder durch.
    assert!(r.gate.resume("api").await);
    for (d, p, v, l, _) in &faelle {
        let before = calls(l).len();
        let x = w(&r, d, p, v.clone()).await;
        assert_eq!(x.outcome, Outcome::Ok, "{d}: nach dem Aufheben {x:?}");
        assert!(calls(l).len() > before, "{d}: Transport wieder erreicht");
    }
}

/// Sperrmarke im Verteiler: ein Write, der unter einer älteren Generation zugelassen wurde, geht an keine Senke.
#[tokio::test]
async fn verteiler_sperrmarke_verwirft_alte_generation_und_zaeunt_alle() {
    let r = rig();
    let g0 = r.router.generation().expect("gen");
    let wire = WireOp {
        op_id: "x".into(),
        action: Action::Command,
        device: "goe".into(),
        point: "currentA".into(),
        value: num(16.0),
        target: dvhub_record::write::Target { kind: Some(TargetKind::Http), device: "goe".into() },
        wire: Default::default(),
        timeout_ms: None,
        remaining_ms: None,
        generation: Some(g0),
    };
    assert!(r.router.write_ack(&wire).await.is_ok());
    r.router.fence();
    let e = r.router.write_ack(&wire).await.expect_err("verworfen");
    assert_eq!(e.delivery(), Delivery::NotSent);
    assert_eq!(calls(&r.http).len(), 1, "nach der Sperrmarke nichts mehr");
    let unbekannt = WireOp { device: "nirgends".into(), generation: r.router.generation(), ..wire.clone() };
    assert!(matches!(r.router.write_ack(&unbekannt).await, Err(SinkError::NotSent(_))), "Gerät ohne Senke");
    // Die Sperrmarke reicht bis in jede angeschlossene Senke (deren Transport-Warteschlange).
    let modbus = common::FakeSink::default();
    r.router.attach("gx", Arc::new(modbus.clone())).expect("gx");
    r.router.fence();
    assert_eq!(modbus.fences(), 1, "Senke hinter dem Verteiler gezäunt");
    assert_eq!(r.router.attach("goe", r.pickup.clone()), Err(AttachError::AlreadyAttached("goe".into())));
    assert_eq!(r.router.attach("", r.pickup.clone()), Err(AttachError::EmptyDevice));
}

#[allow(dead_code)]
fn _typen(_: Kind, _: Loop, _: Tick) {}

// ── Roh-Register-Weg über MQTT (WUNSCH-P02-4 Nr. 2, Node `legacy.fn = 'mqttWrite'`, `inverterLegacySink`) ───────

fn mqtt_call(sink: &str) -> LegacyCall {
    LegacyCall {
        sink: sink.into(),
        func: LegacyFn::MqttWrite,
        host: None,
        port: None,
        unit_id: None,
        address: 0,
        words: vec![],
        timeout_ms: None,
    }
}

fn legacy_op(device: &str, point: &str, v: EngValue, action: Action) -> GateOp {
    let mut o = op(device, point, v);
    o.action = action;
    o.kind = if action == Action::HaltNeutralize { Kind::Neutralize } else { Kind::Write };
    o.lease = None;
    o
}

#[tokio::test]
async fn mqtt_roh_weg_ohne_lease_topic_und_nutzlast_wie_vertrag() {
    let r = rig();
    let run = r.gate.admit_legacy_run("venus", None).expect("Zulassung");
    let a = r.gate.submit_legacy(legacy_op("venus", "gridSetpointW", num(-700.0), Action::Command), mqtt_call("venus"), Some(&run)).await;
    assert_eq!((a.outcome, a.delivery, a.detail.as_deref()), (Outcome::Ok, Some(Delivery::Unknown), Some("no_ack")), "{a:?}");
    assert_eq!(calls(&r.mqtt), vec![r#"W/c0ffee/settings/0/Settings/CGwacs/AcPowerSetPoint {"value":-700} q0"#]);
    let e = wire_event(&r, &a.op_id);
    assert_eq!(e["wire"]["topic"], "W/c0ffee/settings/0/Settings/CGwacs/AcPowerSetPoint", "{e}");
    assert_eq!((e["trust"].as_str(), e["target"]["kind"].as_str()), (Some("legacy"), Some("mqtt")), "{e}");
    assert!(e["wire"]["fc"].is_null() && e["wire"]["address"].is_null(), "{e}");
    // Ohne Zulassung (Rücknahme-Literal, außerhalb des Not-Halts) ebenso ohne Lease.
    let b = r.gate.submit_legacy(legacy_op("venus", "maxDischargeW", num(-1.0), Action::HaltNeutralize), mqtt_call("venus"), None).await;
    assert_eq!(b.outcome, Outcome::Ok, "{b:?}");
    // Bestätigt der Publisher die Wirkung → acked.
    r.mqtt_answers.push(Ok(PublishAck { acked: true }));
    let c = r.gate.submit_legacy(legacy_op("venus", "maxDischargeW", num(1500.0), Action::Command), mqtt_call("venus"), Some(&run)).await;
    assert_eq!((c.delivery, c.detail.as_deref()), (Some(Delivery::Acked), None));
}

#[tokio::test]
async fn mqtt_roh_weg_im_not_halt_ruecknahme_trotz_durchgang_des_tors() {
    // P02-Lücke `neutralize_done`: das Tor hat beim Eintritt selbst zurückgenommen; im Legacy-Modus entscheidet der
    // Pfad (Node), die Rücknahme des Pfads geht durch – ein Befehl nicht.
    let r = rig();
    r.gate.enter_halt("test", tick(1)).await;
    let n = calls(&r.mqtt).len();
    let run = r.gate.admit_legacy_run("venus", Some("dv_release")).expect("Zulassung");
    assert!(run.halted);
    let a =
        r.gate.submit_legacy(legacy_op("venus", "maxDischargeW", num(-1.0), Action::HaltNeutralize), mqtt_call("venus"), Some(&run)).await;
    assert_eq!(a.outcome, Outcome::Ok, "{a:?}");
    let b = r.gate.submit_legacy(legacy_op("venus", "maxDischargeW", num(800.0), Action::Command), mqtt_call("venus"), Some(&run)).await;
    assert_eq!((b.outcome, b.detail.as_deref()), (Outcome::BlockedNothalt, Some("not_halt")));
    assert_eq!(calls(&r.mqtt).len(), n + 1);
}

#[tokio::test]
async fn mqtt_roh_weg_ohne_broker_abholung_und_ohne_verbindung_unbekannt() {
    let r = rig();
    let a = r.gate.submit_legacy(legacy_op("bridge", "minSocPct", num(20.0), Action::Command), mqtt_call("bridge"), None).await;
    // Ohne Zulassung, außerhalb des Not-Halts: Node schreibt zu Ende (kein `fenced`).
    assert_eq!((a.outcome, a.delivery, a.detail.as_deref()), (Outcome::Ok, Some(Delivery::Unknown), Some("pickupPending")), "{a:?}");
    assert!(calls(&r.mqtt).is_empty());
    *r.mqtt_connected.lock().expect("lock") = false;
    let b = r.gate.submit_legacy(legacy_op("venus", "maxDischargeW", num(900.0), Action::Command), mqtt_call("venus"), None).await;
    assert_eq!((b.outcome, b.delivery, b.error.as_deref()), (Outcome::Error, Some(Delivery::Unknown), Some("MQTT nicht verbunden")));
}

#[tokio::test]
async fn mqtt_roh_weg_lese_modus_des_transports_nicht_gesendet() {
    // Der Transport (P05 `MqttTransportPort::publish` → `Err((true, …))`) lehnt im Lese-Modus ab: notSent wie Node
    // `classifySinkError(ReadOnlyViolation)`.
    let r = rig();
    r.mqtt_answers.push(Err(PublishError::ReadOnly("Schreibzugriff im Lese-Modus abgelehnt (MQTT maxDischargeW)".into())));
    let a = r.gate.submit_legacy(legacy_op("venus", "maxDischargeW", num(900.0), Action::Command), mqtt_call("venus"), None).await;
    assert_eq!((a.outcome, a.delivery), (Outcome::Error, Some(Delivery::NotSent)), "{a:?}");
    assert!(a.error.as_deref().is_some_and(|e| e.contains("Lese-Modus abgelehnt (MQTT maxDischargeW)")), "{a:?}");
    // Lese-Modus des Tors: gesperrt, Zeile wie transport-mqtt.js (`MQTT <W/-Topic>`), ohne Topic `Tor <Gerät>/<Punkt>`.
    let o = legacy_op("venus", "maxDischargeW", num(900.0), Action::Command);
    assert_eq!(r.gate.legacy_read_only_what(&o, &mqtt_call("venus")), "MQTT W/c0ffee/settings/0/Settings/CGwacs/MaxDischargePower");
    let o2 = legacy_op("venus", "unbekanntW", num(1.0), Action::Command);
    assert_eq!(r.gate.legacy_read_only_what(&o2, &mqtt_call("venus")), "Tor venus/unbekanntW");
    r.gate.force_read_only();
    let n = calls(&r.mqtt).len();
    let b = r.gate.submit_legacy(o, mqtt_call("venus"), None).await;
    assert_eq!(b.outcome, Outcome::BlockedReadonly);
    assert_eq!(calls(&r.mqtt).len(), n);
}

#[tokio::test]
async fn mqtt_roh_weg_nur_an_mqtt_senken() {
    // Eine HTTP-Senke bietet `mqttWrite` nicht an → `no_sink`; eine MQTT-Senke keine Modbus-Funktion.
    let r = rig();
    let a = r.gate.submit_legacy(legacy_op("goe", "currentA", num(6.0), Action::Command), mqtt_call("goe"), None).await;
    assert_eq!((a.outcome, a.detail.as_deref()), (Outcome::BlockedGate, Some("no_sink")), "{a:?}");
    let mut c = mqtt_call("venus");
    c.func = LegacyFn::WriteSingle;
    c.address = 2700;
    c.words = vec![1];
    let b = r.gate.submit_legacy(legacy_op("venus", "maxDischargeW", num(1.0), Action::Command), c, None).await;
    assert_eq!((b.outcome, b.detail.as_deref()), (Outcome::BlockedGate, Some("no_sink")), "{b:?}");
    assert!(r.router.legacy_offered("venus", LegacyFn::MqttWrite));
    assert!(calls(&r.mqtt).is_empty() && calls(&r.http).is_empty());
}

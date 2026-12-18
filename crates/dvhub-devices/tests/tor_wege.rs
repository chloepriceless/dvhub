//! Gesperrte Schreibwege über das Tor (A12; Node schreibt diese Wege direkt, `rt1-direct-writes.json`):
//! Wallbox-HTTP mit Sendeaufruf über `submit_raw`, Spule (Phoenix) über `submit_legacy` + `WriteCoil`, WebSocket/OCPP/
//! MQTT/EEBUS über die Prüfung vor dem Senden (`permit_write`, A-P08-19), Shelly-Schalten und MQTT-Aktor über
//! `submit_raw` (Klasse `devices`), my-PV-Heizstab (`mypv-<id>`, Klasse `heater`) gesperrt, bis der Netzanschluss-Deckel
//! als Port da ist. Echtes Tor mit aufzeichnender Senke, HTTP-Attrappe nur auf 127.0.0.1 (Ports 30860–30869).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_devices::device_actuator::{ActuatorIo, CtxActuatorIo};
use dvhub_devices::device_mypv::{CtxMypvClient, MypvClient};
use dvhub_devices::devices::{CtxShellyHttp, ShellyHttp};
use dvhub_devices::wallbox_ctx::CtxIo;
use dvhub_devices::wallbox_io::{HttpCall, MbConn, WallboxIo};
use dvhub_gate::TargetClass;
use dvhub_record::write::{Layer, Outcome, TargetKind, WriteEvent};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Default)]
struct Rec(Mutex<Vec<dvhub_gate::WireOp>>);
impl dvhub_gate::Sink for Rec {
    async fn write(&self, op: &dvhub_gate::WireOp) -> Result<(), dvhub_gate::SinkError> {
        self.0.lock().unwrap().push(op.clone());
        Ok(())
    }
    async fn read_back(&self, _: &str, _: &str) -> dvhub_gate::ReadBack {
        dvhub_gate::ReadBack::Unsupported
    }
    fn legacy_offered(&self, _: &str, f: dvhub_gate::LegacyFn) -> bool {
        f.is_modbus()
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<WriteEvent>>);
impl dvhub_gate::EventOut for Events {
    fn emit(&self, ev: &WriteEvent) {
        self.0.lock().unwrap().push(ev.clone());
    }
}

type Tor = Arc<dvhub_gate::Gate<Arc<Rec>, dvhub_core::FakeClock>>;

fn ctx_mit(released: &[TargetClass]) -> (dvhub_core::Ctx, Tor, Arc<Rec>, Arc<Events>) {
    let mut c = dvhub_core::Ctx::for_tests(
        dvhub_core::empty_config("/x/config.json"),
        Arc::new(dvhub_core::FakeClock::new(1_700_000_000_000)),
        dvhub_core::Paths::for_tests(std::env::temp_dir()),
    );
    let rec = Arc::new(Rec::default());
    let ev = Arc::new(Events::default());
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: released.iter().copied().collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    let gate =
        Arc::new(dvhub_gate::Gate::new(rec.clone(), dvhub_core::FakeClock::new(1), ev.clone(), settings, dvhub_gate::Policies::default()));
    c.gate = gate.clone();
    (c, gate, rec, ev)
}

/// HTTP-Attrappe: nimmt Anfragen an, merkt die Anfragezeile, antwortet 200 mit `{"ok":1}`.
async fn attrappe(port: u16) -> Arc<Mutex<Vec<String>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let l = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.expect("Port frei");
    let s = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = l.accept().await {
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_string();
            s.lock().unwrap().push(head);
            let body = "{\"ok\":1}";
            let _ = sock
                .write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes())
                .await;
        }
    });
    seen
}

fn http_write(url: &str) -> HttpCall {
    HttpCall { method: "GET".into(), url: url.into(), headers: vec![], body: None, timeout_ms: 2000, write: true }
}

/// Wallbox-HTTP-Write (go-e `/api/set`): das Tor prüft, ruft den Sendeaufruf, die Antwort kommt beim Treiber an;
/// Ereignis semantisch + Draht mit URL/Methode; Richtlinie `wallbox` mit Ziel-Art HTTP. Ohne Freigabe der Stufe
/// `wallbox` geht nichts auf den Draht.
#[tokio::test]
async fn wallbox_http_write_geht_durchs_tor() {
    let seen = attrappe(30860).await;
    let (ctx, gate, _rec, ev) = ctx_mit(&[TargetClass::Wallbox]);
    let io = CtxIo::new(ctx);
    let r = io.http(http_write("http://127.0.0.1:30860/api/set?amp=6")).await.expect("Write geht durch");
    assert_eq!((r.status, r.body.as_str()), (200, "{\"ok\":1}"));
    assert_eq!(seen.lock().unwrap().clone(), vec!["GET /api/set?amp=6 HTTP/1.1".to_string()]);
    let evs = ev.0.lock().unwrap().clone();
    let wire = evs.iter().find(|e| e.layer == Layer::Wire).expect("Draht-Ereignis");
    assert_eq!(wire.outcome, Outcome::Ok);
    assert_eq!(wire.target.kind, Some(TargetKind::Http));
    assert_eq!(wire.target.device, "wallbox");
    let w = wire.wire.clone().unwrap();
    assert_eq!((w.method.as_deref(), w.url.as_deref()), (Some("GET"), Some("http://127.0.0.1:30860/api/set?amp=6")));
    let pol = gate.policies();
    let pts = pol.device_points("wallbox");
    assert_eq!(pts.len(), 1, "{pts:?}");
    assert_eq!(pts[0].1.target_kind, TargetKind::Http);

    let seen2 = attrappe(30861).await;
    let (ctx, _, _, _) = ctx_mit(&[]);
    let e = CtxIo::new(ctx).http(http_write("http://127.0.0.1:30861/api/set?amp=6")).await.unwrap_err();
    assert!(e.contains("stage_not_released"), "{e}");
    assert!(seen2.lock().unwrap().is_empty(), "Stufe gesperrt: nichts auf dem Draht");
}

/// Not-Halt: auch der HTTP-Weg schreibt nicht (A-P08-24), Nur-Lese-Tor ebenso.
#[tokio::test]
async fn wallbox_http_im_not_halt_und_nur_lesen_nicht() {
    let seen = attrappe(30862).await;
    let (ctx, gate, _, _) = ctx_mit(&[TargetClass::Wallbox]);
    let io = CtxIo::new(ctx);
    gate.enter_halt("api", dvhub_record::write::Tick { loop_: dvhub_record::write::Loop::Event, seq: 1 }).await;
    assert!(io.http(http_write("http://127.0.0.1:30862/api/set?amp=6")).await.unwrap_err().contains("emergency_stop_active"));
    let ro = dvhub_core::Ctx::for_tests(
        dvhub_core::empty_config("/x/config.json"),
        Arc::new(dvhub_core::FakeClock::new(1)),
        dvhub_core::Paths::for_tests(std::env::temp_dir()),
    );
    assert!(CtxIo::new(ro).http(http_write("http://127.0.0.1:30862/api/set?amp=6")).await.is_err());
    assert!(seen.lock().unwrap().is_empty());
}

/// Phoenix EV Charge Control: Spule 400 über `submit_legacy` + `WriteCoil` (FC 5, ein Wort 1/0) an der Senke `wallbox`.
#[tokio::test]
async fn phoenix_spule_geht_durchs_tor() {
    let (ctx, gate, rec, _) = ctx_mit(&[TargetClass::Wallbox]);
    let io = CtxIo::new(ctx);
    assert!(io.modbus().unwrap().coil, "Spule angeboten");
    let mb = MbConn { host: "127.0.0.1".into(), port: 30863, unit_id: 180, timeout_ms: 10 };
    io.mb_write_coil(&mb, 400, true).await.expect("ein");
    io.mb_write_coil(&mb, 400, false).await.expect("aus");
    let w = rec.0.lock().unwrap().clone();
    assert_eq!(w.len(), 2);
    assert_eq!((w[0].wire.fc, w[0].wire.address, w[0].wire.values.clone()), (Some(5), Some(400), Some(vec![1])));
    assert_eq!((w[1].wire.fc, w[1].wire.values.clone()), (Some(5), Some(vec![0])));
    assert_eq!(w[0].wire.unit_id, Some(180));
    assert!(gate.policy("wallbox", "coil400@127.0.0.1:30863").is_some());
}

/// WebSocket/OCPP/MQTT/EEBUS: das Tor entscheidet vor dem Senden (Not-Halt, Nur-Lesen, Freigabe, Stufe) und
/// protokolliert die Absicht mit der Ziel-Art des Wegs; gesendet wird danach vom Treiber (A-P08-19).
#[tokio::test]
async fn permit_fragt_das_tor() {
    let (ctx, _, rec, ev) = ctx_mit(&[TargetClass::Wallbox]);
    let io = CtxIo::new(ctx);
    for (dev, detail, kind) in [
        ("wallbox:ocpp", "SetChargingProfile", TargetKind::Ocpp),
        ("ocpp:CP1", "RemoteStopTransaction", TargetKind::Ocpp),
        ("wallbox:wattpilot", "setValue amp", TargetKind::Ws),
        ("wallbox:openwb", "openWB/set/internal_chargepoint/0/data/set_current", TargetKind::Mqtt),
        ("wallbox:eebus", "lpc", TargetKind::Eebus),
    ] {
        io.permit_write(dev, detail).await.unwrap_or_else(|e| panic!("{dev}: {e}"));
        let evs = ev.0.lock().unwrap().clone();
        let last = evs.iter().rev().find(|e| e.layer == Layer::Semantic).unwrap();
        assert_eq!((last.target.kind, last.outcome), (Some(kind), Outcome::Ok), "{dev}");
    }
    assert!(rec.0.lock().unwrap().is_empty(), "die Senke sendet nichts – der Treiber sendet");
    let (ctx, _, _, _) = ctx_mit(&[]);
    let e = CtxIo::new(ctx).permit_write("wallbox:ocpp", "SetChargingProfile").await.unwrap_err();
    assert!(e.contains("stage_not_released"), "{e}");
}

/// Shelly `Switch.Set` über `submit_raw` (Gerät `shelly`, Klasse `devices`); Stufe gesperrt → nichts auf dem Draht.
#[tokio::test]
async fn shelly_schalten_durchs_tor() {
    let seen = attrappe(30864).await;
    let (ctx, gate, _, _) = ctx_mit(&[TargetClass::Devices]);
    let (status, body) =
        CtxShellyHttp::new(ctx).get("http://127.0.0.1:30864/rpc/Switch.Set?id=0&on=true", 2000, true).await.expect("geschaltet");
    assert_eq!((status, body.as_str()), (200, "{\"ok\":1}"));
    assert_eq!(seen.lock().unwrap().clone(), vec!["GET /rpc/Switch.Set?id=0&on=true HTTP/1.1".to_string()]);
    let pol = gate.policies();
    let pts = pol.device_points("shelly");
    assert_eq!(pts[0].1.class, TargetClass::Devices);

    let seen2 = attrappe(30865).await;
    let (ctx, _, _, _) = ctx_mit(&[TargetClass::Wallbox]);
    let e = CtxShellyHttp::new(ctx).get("http://127.0.0.1:30865/rpc/Switch.Set?id=0&on=true", 2000, true).await.unwrap_err();
    assert!(e.contains("stage_not_released"), "{e}");
    assert!(seen2.lock().unwrap().is_empty());
}

#[derive(Default)]
struct Hub(Mutex<Vec<(String, String, bool)>>);
impl dvhub_core::ports::MqttHubPort for Hub {
    fn connected(&self) -> bool {
        true
    }
    fn publish(&self, topic: &str, payload: Vec<u8>, _qos: u8, retain: bool) {
        self.0.lock().unwrap().push((topic.into(), String::from_utf8(payload).unwrap(), retain));
    }
}

/// MQTT-Aktor (`mqtt_publish`/`mqtt_expose`): veröffentlicht über den Hub im Sendeaufruf des Tors (Gerät `actuator`,
/// Klasse `devices`); Stufe gesperrt → nichts veröffentlicht.
#[tokio::test]
async fn mqtt_aktor_durchs_tor() {
    let hub = Arc::new(Hub::default());
    let (ctx, _, _, ev) = ctx_mit(&[TargetClass::Devices]);
    ctx.ports.mqtt_hub.install(hub.clone());
    let io = CtxActuatorIo::new(ctx, None);
    io.publish("dvhub/devices/h1/desired", "on", true).await.expect("veröffentlicht");
    assert_eq!(hub.0.lock().unwrap().clone(), vec![("dvhub/devices/h1/desired".into(), "on".into(), true)]);
    let evs = ev.0.lock().unwrap().clone();
    let wire = evs.iter().find(|e| e.layer == Layer::Wire).expect("Draht-Ereignis");
    assert_eq!(wire.wire.clone().unwrap().topic.as_deref(), Some("dvhub/devices/h1/desired"));

    let hub2 = Arc::new(Hub::default());
    let (ctx, _, _, _) = ctx_mit(&[TargetClass::Wallbox]);
    ctx.ports.mqtt_hub.install(hub2.clone());
    let e = CtxActuatorIo::new(ctx, None).publish("x/y", "1", false).await.unwrap_err();
    assert!(e.contains("stage_not_released"), "{e}");
    assert!(hub2.0.lock().unwrap().is_empty());
}

/// my-PV-Heizstab (Gerät `mypv-<id>`, Stufe `heater`, Richtlinie je Punkt): FC 6 auf Register 1000 über die Senke des
/// Geräts. Ohne Stufe `heater` geht nichts hinaus (der Deckel `GridConstraints::cap_w('heater:<id>')` wirkt im Regler).
#[tokio::test]
async fn heizstab_schreibt_durchs_tor() {
    let (ctx, gate, rec, _) = ctx_mit(&[TargetClass::Heater]);
    let c = CtxMypvClient::new(ctx, "h1", &json!({"host": "127.0.0.1", "port": 30866, "unit": 1}));
    assert_eq!(c.write_power(1500.0).await, Ok(1500.0));
    let w = rec.0.lock().unwrap().clone();
    assert_eq!((w[0].wire.fc, w[0].wire.address, w[0].wire.values.clone()), (Some(6), Some(1000), Some(vec![1500])));
    assert_eq!(gate.policy("mypv-h1", "reg1000@127.0.0.1:30866").unwrap().class, TargetClass::Heater);
    let (ctx, _, rec, _) = ctx_mit(&[TargetClass::Wallbox, TargetClass::Devices]);
    let e = CtxMypvClient::new(ctx, "h1", &json!({"host": "127.0.0.1", "port": 30866})).write_power(1500.0).await.unwrap_err();
    assert!(e.contains("stage_not_released"), "{e}");
    assert!(rec.0.lock().unwrap().is_empty());
}

/// Not-Halt-Rücknahme genau einmal (`dvhub` `halt_release`, Node `eosEvccBridge.emergencyStop()`): im Bereich von
/// `run_once(ctx, "wallbox", …)` geht genau dieser Lauf als `halt_neutralize` durchs Tor (HTTP und Modbus), ein zweiter
/// Aufruf im selben Not-Halt läuft nicht, außerhalb bleibt alles gesperrt.
#[tokio::test]
async fn not_halt_ruecknahme_genau_einmal() {
    use dvhub_core::halt_release::run_once;
    let seen = attrappe(30867).await;
    let (ctx, gate, rec, ev) = ctx_mit(&[TargetClass::Wallbox]);
    let io = Arc::new(CtxIo::new(ctx.clone()));
    let mb = MbConn { host: "127.0.0.1".into(), port: 30868, unit_id: 1, timeout_ms: 10 };
    io.mb_write_single(&mb, 5004, 16.0).await.expect("vor dem Not-Halt");
    gate.enter_halt("api", dvhub_record::write::Tick { loop_: dvhub_record::write::Loop::Event, seq: 1 }).await;
    assert!(io.mb_write_single(&mb, 5004, 0.0).await.unwrap_err().contains("emergency_stop_active"));
    let io2 = Arc::clone(&io);
    let mb2 = mb.clone();
    let r = run_once(&ctx, "wallbox", "ev_bridge_emergency_stop", async move {
        let a = io2.mb_write_single(&mb2, 5004, 0.0).await;
        let b = io2.http(http_write("http://127.0.0.1:30867/api/set?frc=1")).await.map(|r| r.status);
        json!({"modbus": a.is_ok(), "http": b.ok()})
    })
    .await;
    assert_eq!(r, json!({"modbus": true, "http": 200}));
    assert_eq!(rec.0.lock().unwrap().len(), 2, "Rücknahme auf dem Draht");
    assert_eq!(seen.lock().unwrap().len(), 1);
    let evs = ev.0.lock().unwrap().clone();
    assert!(
        evs.iter().any(|e| e.action == dvhub_record::write::Action::HaltNeutralize && e.outcome == Outcome::Ok),
        "als Rücknahme protokolliert"
    );
    let io3 = Arc::clone(&io);
    let again =
        run_once(&ctx, "wallbox", "ev_bridge_emergency_stop", async move { json!(io3.mb_write_single(&mb, 5004, 0.0).await.is_ok()) })
            .await;
    assert_eq!(again, dvhub_core::halt_release::already_released());
    assert_eq!(rec.0.lock().unwrap().len(), 2, "zweite Rücknahme im selben Not-Halt läuft nicht");
}

/// Eine riesige Antwort einer Gegenstelle wird nach der festen Obergrenze abgebrochen, nicht eingesammelt.
#[tokio::test]
async fn zu_grosse_http_antwort_wird_abgebrochen() {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 30871)).await.expect("Port frei");
    let gesendet = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let g = gesendet.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = l.accept().await {
            let mut buf = vec![0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n").await;
            let chunk = vec![b'x'; 64 * 1024];
            // Bis 64 MiB, dann wäre der Speicher eines kleinen Geräts weg.
            for _ in 0..1024 {
                if sock.write_all(&chunk).await.is_err() {
                    break;
                }
                g.fetch_add(chunk.len(), std::sync::atomic::Ordering::SeqCst);
            }
        }
    });
    let (ctx, _, _, _) = ctx_mit(&[TargetClass::Wallbox]);
    let mut call = http_write("http://127.0.0.1:30871/api/status");
    call.write = false;
    let e = CtxIo::new(ctx).http(call).await.unwrap_err();
    assert!(e.contains("zu groß"), "{e}");
}

struct VollerHub;
impl dvhub_core::ports::MqttHubPort for VollerHub {
    fn connected(&self) -> bool {
        true
    }
    fn try_publish(&self, _: &str, _: Vec<u8>, _: u8, _: bool) -> bool {
        false
    }
}

/// Verwirft der MQTT-Client den Auftrag lokal (Warteschlange voll), meldet der Aktor einen Fehler.
#[tokio::test]
async fn mqtt_aktor_meldet_lokal_verworfene_befehle() {
    let (ctx, _, _, _) = ctx_mit(&[TargetClass::Devices]);
    ctx.ports.mqtt_hub.install(Arc::new(VollerHub));
    let e = CtxActuatorIo::new(ctx, None).publish("dvhub/devices/h1/desired", "off", true).await.unwrap_err();
    assert!(e.contains("mqtt_publish_dropped"), "{e}");
}

/// Eine ältere, langsam beantwortete evcc-Abfrage überschreibt nicht die neuere. Attrappe: die erste
/// Anfrage antwortet nach 400 ms (einphasig), die zweite sofort (dreiphasig).
#[tokio::test]
async fn evcc_aeltere_abfrage_ueberschreibt_nichts() {
    use dvhub_devices::evcc_integration::{EvccApi, EvccIntegration};
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 30869)).await.expect("Port frei");
    tokio::spawn(async move {
        let mut n = 0;
        while let Ok((mut sock, _)) = l.accept().await {
            n += 1;
            let first = n == 1;
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let (phases, wait) = if first { (1, 400) } else { (3, 0) };
                tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                let body = format!("{{\"loadpoints\":[{{\"phasesActive\":{phases}}}]}}");
                let _ = sock
                    .write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes())
                    .await;
            });
        }
    });
    let (ctx, _, _, _) = ctx_mit(&[]);
    let evcc = EvccIntegration::new(Arc::new(|| json!({"url": "http://127.0.0.1:30869"})), Arc::new(CtxIo::new(ctx)), Arc::new(|_, _| {}));
    let a = {
        let e = evcc.clone();
        tokio::spawn(async move { e.tick().await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    evcc.tick().await;
    a.await.unwrap();
    assert_eq!(evcc.loadpoints()[0]["phasesActive"], json!(3));
}

//! Beleg für A-P09-26 (Shelly-Lücke geschlossen): die **echte Dienststart**-Verdrahtung der EOS-Geräte-Brücke
//! schaltet ein Shelly-Gerät über den **laufenden** `dvhub_devices::devices::DeviceService` — Node versieht den
//! Aktor mit `deviceService` (`server.js:2232–2237`
//! `createDeviceActuator({hub: mqttHub, deviceService, …})`); das Shelly-Fenster kommt wie Node
//! `services/optimizer/eos-device-bridge.js` aus der Lösung (`:193` `getSolution(8*24*4)`) und der
//! Geräte-Zuordnung (`:191` `state?.optimizer?.eosApplianceIdMap`), im Fenster AN (`:196`), sonst AUS.
//!
//! Weg wie `serve.rs` (Phase `Services` vor Phase `Planning`): die Dienste von `dvhub_devices::services(ctx)`
//! (Wallbox + Geräte) starten vor der Brücke, verdrahtet wie `dvhub_optimizer::services()` (geteilte Stores);
//! der Port `device_bridge` treibt den Takt. Der Shelly-Write geht durch den DeviceService und das Schreibtor
//! als HTTP `Switch.Set` auf den Draht — dahinter ein Attrappe-Shelly (wie das echte `adapters/shelly-http.js`:
//! `GET /rpc/Switch.GetStatus` lesen, `GET /rpc/Switch.Set` schalten, `crates/dvhub-devices/src/devices.rs`).
//!
//! Belegt: (1) Plan schaltet das Shelly-Gerät EIN → der DeviceService bekommt den Schaltbefehl
//! (`shelly_set_ok`, `Switch.Set?id=0&on=true` am Attrappen-Draht, **kein** `device_service_unavailable`);
//! (2) im Not-Halt (`state.ctrl.discretionaryWritesPaused`, Node `eos-device-bridge.js:170–174`) wird nichts
//! geschaltet (`skipped:"paused"`, kein zweiter Schaltbefehl).
//!
//! Rot vor dem Fix: `DeviceBridgeService::start` schaltete ohne `DeviceService` — ohne ihn meldet der
//! Endpunkt `device_service_unavailable` (`crates/dvhub-devices/src/device_actuator.rs:51–53`) und
//! `Switch.Set` erreicht nie den Draht. (Nacheinanderstellung A-P09-26: der Aktor holt das Handle seither
//! je Schaltvorgang fresh aus dem Port `ctx.ports.device_service` — das hier geprüfte Verhalten bleibt
//! dasselbe, nur ohne eingefrorenen Start-Handle.)
#![allow(clippy::unwrap_used, clippy::expect_used)]

// Kein `DeviceServiceView`-Import nötig: die Probe ruft `set_device_output` auf einem Trait-Objekt
// (`Arc<dyn DeviceServiceView>` aus `ctx.ports.device_service.get()`) — Inhärent-Methode, ohne `-D warnings`
// wäre der Import ungenutzt (wie schon für `device_actuator.rs` behoben).
use dvhub_core::{Ctx, Phase, Service as _, Slice, Supervisor};
use dvhub_gate::{EventOut, Policies, ReadBack, Settings, SinkError, TargetClass, WireOp};
use dvhub_optimizer::eos_device_bridge::DeviceBridgeService;
use dvhub_optimizer::optimizer::OptimizerService;
use dvhub_record::write::{Impl, Mode, WriteEvent};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Fixe Wanduhr wie `tests/eos_device_bridge.rs`.
const NOW_MS: i64 = 1_700_000_000_000;

/// Attrappe-Shelly: antwortet auf jedes `GET` mit `200 {"on":true,…}` (parsefähig für `poll_shelly`) und
/// zeichnet die Anfragepfade auf. `127.0.0.1` besteht die Adressregel des Geräte-Dienstes selbst
/// (`crates/dvhub-devices/src/devices.rs` `is_private_host`).
fn fake_shelly() -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").expect("Port");
    let host = listener.local_addr().expect("Adresse").to_string();
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let server_log = Arc::clone(&log);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let log = Arc::clone(&server_log);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().expect("Duplikat"));
                let mut line = String::new();
                // Lesefehler oder EOF (`Ok(0)`): die Zeile bleibt leer, die Anfrage ist unvollständig.
                if reader.read_line(&mut line).is_err() || line.is_empty() {
                    return;
                }
                // Köpfe bis zur leeren Zeile verwerfen.
                loop {
                    let mut head = String::new();
                    match reader.read_line(&mut head) {
                        Ok(0) | Err(_) => break,
                        Ok(_) if head == "\r\n" || head == "\n" => break,
                        Ok(_) => {}
                    }
                }
                if let Some(path) = line.split_whitespace().nth(1) {
                    log.lock().expect("Aufzeichnung").push(path.to_string());
                }
                let body = "{\"on\":true,\"apower\":12.5,\"aenergy\":{\"total\":100}}";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).and_then(|()| stream.flush());
            });
        }
    });
    (host, log)
}

/// Roh-Writes bringen ihren eigenen Sendeaufruf mit (`dvhub_gate::RawCall::send`) — die Tor-Senke wird nie
/// gebraucht (wie im Tor-Test `freier_schreibweg_hinter_gateport` von `dvhub-core`).
struct KeineSenke;

impl dvhub_gate::Sink for KeineSenke {
    async fn write(&self, _: &WireOp) -> Result<(), SinkError> {
        Err(SinkError::NotSent("Roh-Weg sendet selbst".into()))
    }
    async fn read_back(&self, _: &str, _: &str) -> ReadBack {
        ReadBack::Unsupported
    }
}

struct Leer;

impl EventOut for Leer {
    fn emit(&self, _: &WriteEvent) {}
}

/// Echtes, schreibendes Tor mit nur der Freigabestufe `devices` (`dvhub serve` gibt sie frei); die Punkte
/// meldet das Gerät selbst an (`dvhub-devices/src/gate_raw.rs` `GateDevice::admit`) und öffnet seine Freigabe.
fn schreib_tor() -> dvhub_core::GateHandle {
    let settings = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: [TargetClass::Devices].into_iter().collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    Arc::new(dvhub_gate::Gate::new(KeineSenke, dvhub_core::FakeClock::new(NOW_MS), Arc::new(Leer), settings, Policies::default()))
}

/// Konfig mit genau einem planbaren Shelly-Gerät (deferrable ⇒ `shelly`-Endpunkt erlaubt,
/// `crates/dvhub-devices/src/device_schedulable.rs`): Gerät des Geräte-Dienstes (Adapter `shelly-http`) und
/// Endpunkt der Brücke zeigen auf dieselbe ID.
fn config(host: &str) -> Value {
    json!({"devices": [{
        "id": "shelly-plug", "name": "Waschmaschine", "schedulable": true, "kind": "deferrable",
        "adapter": "shelly-http", "shelly": {"host": host},
        "endpoint": {"type": "shelly", "shellyDeviceId": "shelly-plug"},
        "plan": {"energyWh": 500, "durationH": 1}
    }]})
}

#[tokio::test]
async fn shelly_ein_erreicht_den_laufenden_devices_service_und_not_halt_schaltet_nichts() {
    let (host, wire) = fake_shelly();
    let mut lc = dvhub_core::empty_config("/x/config.json");
    let cfg = config(&host);
    lc.raw_config = cfg.clone();
    lc.effective_config = cfg;
    let mut ctx = Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(NOW_MS)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p09-shelly-{}", std::process::id()))),
    );
    // Wie `serve`: schreibendes Tor statt des Nur-Lese-Tors der Test-Vorgabe.
    ctx.gate = schreib_tor();

    // Geräte-Zuordnung wie Node `state.optimizer.eosApplianceIdMap` (eos-device-bridge.js:191): eosId → Gerät.
    let opt_w = ctx.state.writer(Slice::Optimizer).expect("optimizer-Scheibe");
    opt_w.set(json!({"eosApplianceIdMap": {"washer": "shelly-plug"}}));
    let ctrl_w = ctx.state.writer(Slice::Ctrl).expect("ctrl-Scheibe");

    // Lösung mit laufendem Fenster (Node eos-device-bridge.js:193 `getSolution(8*24*4)`; eine Zeile ⇒
    // mittlere Slotlänge 15 min, `eos_devices::parse_appliance_rows_dispatch`). Der Store ist derselbe Weg
    // wie `dvhub_optimizer::services()` (geteilter `OptimizerService::latest_solution`).
    let opt = OptimizerService::new();
    let solution = opt.latest_solution.clone();
    *solution.lock().expect("Lösungs-Store") =
        Some((json!({"rows": [{"ts_utc": dvhub_optimizer::jsv::iso(NOW_MS - 60_000), "appliances": {"washer": 1}}]}), NOW_MS));
    let bridge = DeviceBridgeService::with_all_stores(solution.clone(), opt.device_plan.clone(), opt.appliance_cycles.clone());

    // Dienststart wie serve.rs: `dvhub_devices::services(ctx)` (Phase `Services`) vor der Brücke (Phase
    // `Planning`); der Supervisor hält die Reihenfolge.
    let mut sup = Supervisor::new();
    sup.extend(dvhub_devices::services(&ctx));
    sup.add(Arc::new(bridge));
    let steps = sup.start_all(&ctx).await;
    for s in &steps {
        assert!(matches!(s.outcome, dvhub_core::service::StepOutcome::Ok), "Dienst {s:?}");
    }
    // Nacheinanderstellung A-P09-26: kein globales Static mehr — `DevicesService::start` setzt den
    // Port `ctx.ports.device_service` ein (dieselbe Instanz wie `services(ctx)`).
    assert!(
        ctx.ports.device_service.get().set_device_output("__probe_kein_geraet__", false).await.is_some(),
        "DevicesService::start setzt den device_service-Port"
    );

    let sets = || wire.lock().expect("Aufzeichnung").iter().filter(|p| p.starts_with("/rpc/Switch.Set") && p.contains("on=true")).count();

    // (1) Fenster ⇒ EIN: der Schaltbefehl läuft über den laufenden DeviceService ans Gerät (Tor + HTTP),
    //     ohne `device_service_unavailable`.
    let r = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["status"], json!([{ "id": "shelly-plug", "kind": "deferrable", "on": true, "ok": true }]), "{r}");
    assert_eq!(sets(), 1, "Shelly-EIN muss über den DeviceService auf den Draht: {wire:?}");
    let events = ctx.events.recent(500);
    assert!(
        !events.iter().any(|e| e.details.to_string().contains("device_service_unavailable")),
        "kein device_service_unavailable mehr (A-P09-26): {events:?}"
    );
    assert!(
        events.iter().any(|e| e.event == "device_command" && e.details["endpoint"] == json!("shelly") && e.details["on"] == json!(true)),
        "device_command am shelly-Endpunkt: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| e.event == "shelly_set_ok" && e.details["deviceId"] == json!("shelly-plug") && e.details["on"] == json!(true)),
        "der DeviceService selbst hat geschaltet: {events:?}"
    );

    // (2) Not-Halt (`state.ctrl.discretionaryWritesPaused`, Node eos-device-bridge.js:170–174): die Brücke
    //     friert ein, es wird nichts geschaltet.
    ctrl_w.set(json!({"discretionaryWritesPaused": true}));
    let r2 = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(r2, json!({"ok": false, "skipped": "paused"}), "{r2}");
    assert_eq!(sets(), 1, "im Not-Halt kein zweiter Schaltbefehl: {wire:?}");
}

/// Szene für die Nacheinanderstellungs-Tests (A-P09-26): wie die Szene oben — echtes schreibendes Tor,
/// Geräte-Zuordnung und Lösung mit laufendem Fenster (Node `eos-device-bridge.js:191/:193`) — aber OHNE
/// Dienststart: die Tests bringen die Startreihenfolge selbst.
fn szene() -> (Arc<Mutex<Vec<String>>>, Ctx, DeviceBridgeService) {
    let (host, wire) = fake_shelly();
    let mut lc = dvhub_core::empty_config("/x/config.json");
    let cfg = config(&host);
    lc.raw_config = cfg.clone();
    lc.effective_config = cfg;
    let mut ctx = Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(NOW_MS)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p09-shelly-nacheinander-{}", std::process::id()))),
    );
    ctx.gate = schreib_tor();
    let opt_w = ctx.state.writer(Slice::Optimizer).expect("optimizer-Scheibe");
    opt_w.set(json!({"eosApplianceIdMap": {"washer": "shelly-plug"}}));
    let opt = OptimizerService::new();
    let solution = opt.latest_solution.clone();
    *solution.lock().expect("Lösungs-Store") =
        Some((json!({"rows": [{"ts_utc": dvhub_optimizer::jsv::iso(NOW_MS - 60_000), "appliances": {"washer": 1}}]}), NOW_MS));
    let bridge = DeviceBridgeService::with_all_stores(solution, opt.device_plan.clone(), opt.appliance_cycles.clone());
    (wire, ctx, bridge)
}

/// Nacheinanderstellung A-P09-26 (a): die Brücke startet VOR `dvhub_devices::services(ctx)` — Phase
/// `Planning` bewusst vor Phase `Services` (wie `serve` die Phasen mit `start_where` aufsteigend fährt, hier
/// gezielt vertauscht). Erst der Geräte-Dienst setzt mit seinem `start` den Port `ctx.ports.device_service`
/// (`devices_hub::DevicesService::start`); die Brücke schaltet trotzdem, denn
/// `device_actuator::CtxActuatorIo` holt das Handle je Schaltvorgang fresh per `.get()` (Node versieht den
/// Aktor mit dem `deviceService` dieses Kontexts, `server.js:2232–2237`
/// `createDeviceActuator({hub: mqttHub, deviceService, …})` — ein zum Start eingefrorener `None`-Handle
/// bliebe `device_service_unavailable`).
#[tokio::test]
async fn bruecke_startet_vor_geraetedienst_und_schaltet_nach_dessen_start() {
    let (wire, ctx, bridge) = szene();
    let mut sup = Supervisor::new();
    sup.add(Arc::new(bridge));
    sup.extend(dvhub_devices::services(&ctx));
    // ZUERST die Brücke (Phase `Planning`); die Phasen `Services` (Wallbox + Geräte) laufen noch nicht:
    let steps = sup.start_where(&ctx, |p| p == Phase::Planning).await;
    assert!(steps.iter().all(|s| matches!(s.outcome, dvhub_core::service::StepOutcome::Ok)), "{steps:?}");
    assert!(
        ctx.ports.device_service.get().set_device_output("__probe_kein_geraet__", false).await.is_none(),
        "vor dem Start von `services(ctx)`: der `device_service`-Slot ist leer"
    );
    // DANN der Geräte-Dienst — sein `start` setzt den Port erst jetzt.
    let steps2 = sup.start_where(&ctx, |p| p == Phase::Services).await;
    assert!(steps2.iter().all(|s| matches!(s.outcome, dvhub_core::service::StepOutcome::Ok)), "{steps2:?}");
    assert!(
        ctx.ports.device_service.get().set_device_output("__probe_kein_geraet__", false).await.is_some(),
        "`DevicesService::start` setzt den Port `ctx.ports.device_service` erst nach dem Brücken-Start"
    );
    let sets = || wire.lock().expect("Aufzeichnung").iter().filter(|p| p.starts_with("/rpc/Switch.Set") && p.contains("on=true")).count();
    // Fenster läuft immer noch ⇒ EIN: die Brücke schaltet über den NACH ihr gestarteten Geräte-Dienst.
    let r = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["status"], json!([{ "id": "shelly-plug", "kind": "deferrable", "on": true, "ok": true }]), "{r}");
    assert_eq!(sets(), 1, "das Shelly-EIN muss über den später gestarteten Geräte-Dienst auf den Draht: {wire:?}");
    let events = ctx.events.recent(500);
    assert!(
        !events.iter().any(|e| e.details.to_string().contains("device_service_unavailable")),
        "kein `device_service_unavailable` (das Handle kommt je Aufruf fresh aus dem Port): {events:?}"
    );
}

/// Nacheinanderstellung A-P09-26 (b): nach dem Stopp des Geräte-Dienstes ist der Port `device_service` wieder
/// geleert (`DevicesService::stop`): die Brücke schaltet nicht weiter über eine tote Referenz — der Endpunkt
/// meldet `device_service_unavailable` (`device_actuator.rs:51–53`, Node: `None` = kein Geräte-Dienst) und
/// kein zweites `Switch.Set` erreicht den Draht.
#[tokio::test]
async fn nach_stop_des_geraetedienstes_schaltet_die_bruecke_nicht_weiter() {
    let (wire, ctx, bridge) = szene();
    let geraete_dienste = dvhub_devices::services(&ctx);
    let geraete_dienst = geraete_dienste.iter().find(|s| s.name() == "devices").expect("Geräte-Dienst in `services(ctx)`").clone();
    let mut sup = Supervisor::new();
    sup.extend(geraete_dienste);
    sup.add(Arc::new(bridge));
    let steps = sup.start_all(&ctx).await;
    assert!(steps.iter().all(|s| matches!(s.outcome, dvhub_core::service::StepOutcome::Ok)), "{steps:?}");
    let sets = || wire.lock().expect("Aufzeichnung").iter().filter(|p| p.starts_with("/rpc/Switch.Set") && p.contains("on=true")).count();
    // Erster Schaltvorgang (laufendes Fenster ⇒ EIN) — tatsächlich über den Geräte-Dienst:
    let r = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(r["status"], json!([{ "id": "shelly-plug", "kind": "deferrable", "on": true, "ok": true }]), "{r}");
    assert_eq!(sets(), 1, "der erste Schaltbefehl geht über den Draht: {wire:?}");
    assert!(
        ctx.ports.device_service.get().set_device_output("__probe_kein_geraet__", false).await.is_some(),
        "vor dem Stopp: der Port trägt den laufenden Geräte-Dienst"
    );
    // Stopp des Geräte-Dienstes (wie das geordnete Herunterfahren aus `serve`: `Service::stop` leert den Slot).
    geraete_dienst.stop().await;
    // Kein schaltendes Handle mehr:
    assert!(
        ctx.ports.device_service.get().set_device_output("__probe_kein_geraet__", false).await.is_none(),
        "`stop()` leert den Port `device_service`"
    );
    // Zweiter Schaltvorgang (der erzwungene `apply` gibt den Befehl neu aus): tote Referenz ⇒
    // `device_service_unavailable`, der Draht bleibt still.
    let r2 = ctx.ports.device_bridge.get().apply().await;
    assert_eq!(r2["status"], json!([{ "id": "shelly-plug", "kind": "deferrable", "on": true, "ok": false }]), "{r2}");
    assert_eq!(sets(), 1, "kein zweites `Switch.Set` auf dem Draht: {wire:?}");
    let events = ctx.events.recent(500);
    assert!(
        events.iter().any(|e| e.event == "device_command_error" && e.details["error"] == json!("device_service_unavailable")),
        "der Endpunkt meldet `device_service_unavailable`: {events:?}"
    );
}

/// Nacheinanderstellung A-P09-26 (c): der Handle steckt im Kontext-Port-Slot (`ctx.ports.device_service`,
/// wie `vehicle_view`/`heater_halt`) und nicht in einem prozessweiten Static (das frühere
/// `CURRENT_DEVICE_SERVICE` wäre im selben Prozess prozessweit sichtbar): zwei getrennte `Ctx`-Instanzen im
/// selben Prozess sehen nicht den Geräte-Dienst des anderen — je Kontext gibt es seinen eigenen
/// `ctx.deviceService` (Node `server.js:2232–2237` versieht den Aktor JESES Kontexts mit dessen
/// `deviceService`; `services/devices/index.js` `createDeviceService` gehört zum jeweiligen Server-Kontext).
#[tokio::test]
async fn zwei_ctx_sehen_den_geraetedienst_des_anderen_nicht() {
    let ctx1 = Ctx::for_tests(
        dvhub_core::empty_config("/x/config.json"),
        Arc::new(dvhub_core::FakeClock::new(NOW_MS)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p09-shelly-ctx1-{}", std::process::id()))),
    );
    // Geräte-Dienst wie `dvhub_devices::services(ctx1)` starten — setzt `ctx1.ports.device_service`.
    let geraete_dienst =
        Arc::new(dvhub_devices::devices_hub::DevicesService::new(Arc::new(dvhub_devices::wallbox_hub::WallboxService::default())));
    geraete_dienst.start(ctx1.clone()).await.expect("Geräte-Dienst startet");
    assert!(
        ctx1.ports.device_service.get().set_device_output("__probe_kein_geraet__", false).await.is_some(),
        "ctx1 hat den laufenden Geräte-Dienst"
    );
    // Zweiter, getrennter Kontext im selben Prozess: sieht weder den Dienst noch den Port von ctx1.
    let ctx2 = Ctx::for_tests(
        dvhub_core::empty_config("/x/config.json"),
        Arc::new(dvhub_core::FakeClock::new(NOW_MS)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p09-shelly-ctx2-{}", std::process::id()))),
    );
    assert!(
        ctx2.ports.device_service.get().set_device_output("__probe_kein_geraet__", false).await.is_none(),
        "ctx2 sieht den Geräte-Dienst von ctx1 nicht (kein prozessweites Static)"
    );
    // Und ctx1 behält seinen:
    assert!(ctx1.ports.device_service.get().set_device_output("__probe_kein_geraet__", false).await.is_some(), "ctx1 behält seinen Handle");
}

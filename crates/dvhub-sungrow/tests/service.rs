//! Der laufende Sungrow-Dienst (`dvhub_sungrow::services()`, `src/service.rs`) am echten Tor, angesprochen wie der Kern
//! (`dvhub-kern`) ihn anspricht: über den Port `ctx.ports.battery` unter `sungrow-ems`. Gegenprobe: dieselben Abläufe direkt am
//! Aktuator (`tests/common` – dort gegen die Node-Aufzeichnungen belegt) ergeben denselben Draht.
//!
//! Christins Regel: **nie Register 13058/13059** (Min-/Max-SoC) schreiben – jeder Ablauf hier prüft den Draht darauf.

mod common;

use async_trait::async_trait;
use common::*;
use dvhub_core::ports::actuators::{ApplyOptions, BatteryActuator, BatteryTarget, NoBatteryActuator};
use dvhub_core::ports::{PortError, PortResult, RegisterRead, RegisterReadRequest};
use dvhub_core::{Clock, Ctx, GateHandle, Service, Severity, Slice, SliceWriter};
use dvhub_record::write::{Loop, Tick};
use dvhub_sungrow::service::{SungrowService, infer_log_level, read_request, sungrow_tick_ms};
use dvhub_sungrow::sungrow::ems::{Conn, EmsBus};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Lesen über den Port wie `dvhub-read`: `target: None` = Poller-Gerät (Master), sonst das fremde Ziel.
struct PortRead {
    bus: Bus,
    seen: Mutex<Vec<Option<String>>>,
    /// Slave antwortet nicht: je Lesung drei Sekunden bis zur Zeitüberschreitung.
    slave_tot: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl RegisterRead for PortRead {
    async fn read(&self, req: RegisterReadRequest) -> PortResult<Vec<u16>> {
        let host = req.target.as_ref().map(|t| t.host.clone());
        self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(host.clone());
        if host.as_deref() == Some(SLAVE_HOST) && self.slave_tot.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            return Err(PortError::Other("Modbus timeout".into()));
        }
        let conn =
            Conn { host: host.unwrap_or_else(|| MASTER_HOST.into()), port: 502, unit_id: req.unit_id.unwrap_or(1), timeout_ms: None };
        self.bus.read(&conn, req.fc, req.address, req.quantity).await.map_err(|e| PortError::Other(e.message))
    }
}

/// Anbieter der übrigen Hersteller (`dvhub-actuators`), der mitzählt.
#[derive(Default)]
struct Inner {
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl BatteryActuator for Inner {
    fn supports(&self, name: &str) -> bool {
        name == "deye-hp3"
    }
    fn accept_seq(&self, _name: &str) -> Option<u64> {
        Some(7)
    }
    async fn apply_setpoint(
        &self,
        name: &str,
        _t: BatteryTarget,
        v: f64,
        _s: &str,
        _o: ApplyOptions,
    ) -> dvhub_core::ports::actuators::ActuatorApply {
        self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("apply {name} {v}"));
        dvhub_core::ports::actuators::ActuatorApply { ok: true, ..Default::default() }
    }
    async fn revoke(&self, name: &str, r: &str, _u: Option<u64>) -> dvhub_core::ports::actuators::Revoke {
        self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("revoke {name} {r}"));
        dvhub_core::ports::actuators::Revoke { revoked: true, idle: false }
    }
    async fn tick(&self) {
        self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push("tick".into());
    }
    async fn release_all(&self, reason: &str) {
        self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("release_all {reason}"));
    }
    fn status(&self) -> Vec<dvhub_core::ports::actuators::ActuatorStatus> {
        Vec::new()
    }
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push("emergency_stop".into());
        vec![("batteryActuators".into(), json!({ "ok": true, "skipped": true, "reason": "none" }))]
    }
}

struct World {
    ctx: Ctx,
    svc: Arc<SungrowService>,
    bus: Bus,
    clock: FakeClock,
    gate: Arc<RealGate>,
    read: Arc<PortRead>,
    inner: Arc<Inner>,
    victron: SliceWriter,
    meter: SliceWriter,
    ctrl: SliceWriter,
    second: SliceWriter,
    split: bool,
    _dir: std::path::PathBuf,
}

/// Konfig wie `common::load_sungrow_config`, als `LoadedConfig` für den Kontext.
fn loaded(persisted: Value, dir: &std::path::Path) -> dvhub_config::LoadedConfig {
    std::fs::create_dir_all(dir.join("hersteller")).expect("Ordner");
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/hersteller/sungrow.json");
    std::fs::copy(src, dir.join("hersteller/sungrow.json")).expect("Profil");
    let mut cfg = json!({ "manufacturer": "sungrow", "updateChannel": "dev", "victron": { "host": MASTER_HOST } });
    if let (Value::Object(a), Value::Object(b)) = (&mut cfg, persisted) {
        for (k, v) in b {
            if let (Some(Value::Object(x)), Value::Object(y)) = (a.get_mut(&k), &v) {
                x.extend(y.clone());
            } else {
                a.insert(k, v);
            }
        }
    }
    std::fs::write(dir.join("config.json"), cfg.to_string()).expect("config");
    let l = dvhub_config::load::load_config_file_at(dir.join("config.json"), T0).expect("laden");
    assert_eq!(l.manufacturer_profile_error, None);
    l
}

/// Ein WR (`split = false`) bzw. zwei WR mit Split, Forced wie `common::rig`.
async fn world(split: bool, read_only: bool) -> World {
    let dir = std::env::temp_dir().join(format!("dvhub-p07-dienst-{}", uniq()));
    let mut sungrow = json!({ "controlMode": "forced", "heartbeatTimeoutS": 30, "secondInverter": { "host": SLAVE_HOST } });
    if split {
        sungrow["secondInverter"] = json!({ "host": SLAVE_HOST, "aggregateTelemetry": true, "control": "split", "maxChargeW": 5000, "maxDischargeW": 5000, "batteryCapacityWh": 5000 });
    }
    let mut persisted = json!({ "gridPositiveMeans": "grid_import", "sungrow": sungrow });
    if split {
        persisted["optimizer"] =
            json!({ "maxChargeW": 5000, "maxDischargeW": 5000, "batteryCapacityWh": 10000, "hardFloorSocPct": 10, "maxSocPct": 100 });
    }
    let l = loaded(persisted, &dir);
    let bus = Bus::default();
    bus.add(MASTER_HOST, MockDev::new("M", sungrow_image()));
    bus.add(SLAVE_HOST, MockDev::new("S", sungrow_image()));
    let clock = FakeClock::new(T0);
    let gate = real_gate(&bus, &clock, read_only);
    let paths = dvhub_core::paths::Paths {
        config: dir.join("config.json"),
        data_dir: dir.clone(),
        public_dir: dir.clone(),
        profiles_dir: dir.join("hersteller"),
    };
    let mut ctx = Ctx::for_tests(l, Arc::new(clock.clone()) as Arc<dyn Clock>, paths);
    ctx.gate = gate.clone() as GateHandle;
    let read = Arc::new(PortRead { bus: bus.clone(), seen: Mutex::new(Vec::new()), slave_tot: Default::default() });
    ctx.ports.register_read.install(read.clone());
    let inner = Arc::new(Inner::default());
    ctx.ports.battery.install(inner.clone());
    let victron = ctx.state.writer(Slice::Victron).expect("victron");
    let meter = ctx.state.writer(Slice::Meter).expect("meter");
    let ctrl = ctx.state.writer(Slice::Ctrl).expect("ctrl");
    // Scheibe `sungrowSecond`: in 1.1 schreibt sie noch niemand – hier wie `common::rig`.
    let second = ctx.state.writer(Slice::SungrowSecond).expect("sungrowSecond");
    ctrl.set(json!({}));
    let svc = Arc::new(SungrowService::default());
    let services = dvhub_sungrow::services(&ctx);
    assert_eq!(services.iter().map(|s| s.name()).collect::<Vec<_>>(), vec!["sungrowEms"], "services() liefert den Aktuator-Dienst");
    svc.clone().start(ctx.clone()).await.expect("start");
    let w = World { ctx, svc, bus, clock, gate, read, inner, victron, meter, ctrl, second, split, _dir: dir };
    fresh(&w, 0.0);
    w
}

/// Messwerte frisch zur aktuellen Uhr (wie `common::rig` + `tel`).
fn fresh(w: &World, grid: f64) {
    let t = w.clock.now_ms();
    let (batt, grid) = if w.split { (-3000, -3000.0 + grid) } else { (-500, grid) };
    let mut v = json!({
        "errors": {}, "fieldUpdatedAt": { "batteryPowerW": t, "pvPowerW": t, "selfConsumptionW": t },
        "device": sungrow_device(json!({ "bdcRatedW": if w.split { 10000 } else { 3000 } })),
        "batteryPowerW": batt, "pvPowerW": 0, "selfConsumptionW": 500,
    });
    if w.split {
        v["soc"] = json!(50);
        v["sungrowMasterSocPct"] = json!(80);
        w.second.set(json!({ "online": true, "updatedAt": t, "socPct": 20, "batteryPowerW": 0, "pvPowerW": 0, "bdcRatedW": 10000 }));
    }
    w.victron.set(v);
    w.meter.set(json!({ "ok": true, "updatedAt": t, "grid_total_w": grid }));
}

/// Christins Regel: nie 13058/13059 (Draht 13057/13058).
fn kein_soc_register(bus: &Bus) {
    for d in bus.devs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).values() {
        for (_, a, _) in &d.writes {
            assert!(*a != wire(13058) && *a != wire(13059), "Write auf {} (13058/13059 sind verboten): {:?}", a + 1, d.writes);
        }
    }
}

fn wire_log(bus: &Bus) -> Vec<String> {
    bus.log()
}

async fn sp(w: &World, value: f64) -> dvhub_core::ports::actuators::ActuatorApply {
    w.ctx.ports.battery.get().apply_setpoint("sungrow-ems", BatteryTarget::GridSetpointW, value, "test", ApplyOptions::default()).await
}

#[tokio::test(start_paused = true)]
async fn port_haengt_vor_den_rahmen_und_laesst_ihn_heil() {
    let w = world(false, false).await;
    let p = w.ctx.ports.battery.get();
    assert!(p.supports("sungrow-ems"));
    assert!(p.supports("deye-hp3"), "übrige Hersteller bleiben erreichbar");
    assert!(!p.supports("solis"));
    assert_eq!(p.accept_seq("deye-hp3"), Some(7));
    p.apply_setpoint("deye-hp3", BatteryTarget::GridSetpointW, 100.0, "x", ApplyOptions::default()).await;
    p.tick().await;
    let calls = w.inner.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(calls, vec!["apply deye-hp3 100", "tick"]);
    // Ziel ungleich Netz-Sollwert: wie Kern/Node „unsupported emulate“.
    let r = p.apply_setpoint("sungrow-ems", BatteryTarget::MinSocPct, 20.0, "x", ApplyOptions::default()).await;
    assert!(!r.ok);
    assert_eq!(r.error.as_deref(), Some("unsupported emulate: sungrow-ems"));
    kein_soc_register(&w.bus);
}

#[tokio::test(start_paused = true)]
async fn sollwert_ueber_den_port_gleicher_draht_wie_am_aktuator() {
    let w = world(false, false).await;
    let seq0 = w.ctx.ports.battery.get().accept_seq("sungrow-ems");
    let r = sp(&w, -2000.0).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(w.ctx.ports.battery.get().accept_seq("sungrow-ems"), seq0.map(|s| s + 1), "acceptSeq zählt je Sollwert");
    // Gegenprobe direkt am (Node-belegten) Aktuator.
    let rig = rig(Opt::single());
    let d = rig.ems.apply_setpoint(-2000.0, "test", false, false, false).await;
    assert_eq!(d.get("ok"), Some(&json!(true)), "{d}");
    assert!(!wire_log(&w.bus).is_empty());
    assert_eq!(wire_log(&w.bus), wire_log(&rig.bus), "Draht über den Dienst = Draht am Aktuator");
    // Status in der Scheibe `sungrowEms` (Node `state.ctrl.sungrowEms`).
    let st = w.ctx.state.get(Slice::SungrowEms);
    assert_eq!(st.get("owns"), Some(&json!(true)), "{st}");
    // Master liest auf der Poller-Verbindung (target None), der Slave über sein eigenes Ziel (Node `sungrowSlaveTransport`).
    let seen = w.read.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert!(seen.iter().any(Option::is_none), "{seen:?}");
    assert!(seen.iter().all(|h| h.is_none() || h.as_deref() == Some(SLAVE_HOST)), "{seen:?}");
    kein_soc_register(&w.bus);
}

#[tokio::test(start_paused = true)]
async fn rueckzug_mit_neuerem_sollwert_bleibt() {
    let w = world(false, false).await;
    let p = w.ctx.ports.battery.get();
    let seq = p.accept_seq("sungrow-ems");
    assert!(sp(&w, -1500.0).await.ok);
    // Eine ältere Ablehnung nimmt den neueren Sollwert nicht zurück (Node `unlessAcceptedAfter`).
    assert!(!p.revoke("sungrow-ems", "rejected", seq).await.revoked);
    assert!(p.revoke("sungrow-ems", "rejected", p.accept_seq("sungrow-ems")).await.revoked);
    kein_soc_register(&w.bus);
}

/// Not-Halt wie der Kern: Tor in den Halt, dann `release_all("emergency_stop")` – die Scheibe `ctrl` trägt den neuen
/// `pausedAt` noch nicht (der Kern veröffentlicht sie erst danach). Zwei Not-Halte nacheinander nehmen je einmal zurück.
#[tokio::test(start_paused = true)]
async fn not_halt_zweimal_je_einmal_zurueck() {
    let w = world(false, false).await;
    let p = w.ctx.ports.battery.get();
    assert!(p.status().iter().any(|s| s.actuator == "sungrow-ems"), "Status meldet den Sungrow-EMS (sonst ruft der Kern nichts)");
    for runde in 1..=2 {
        assert!(sp(&w, -2000.0).await.ok, "Runde {runde}");
        w.bus.clear_log();
        let _ = w.gate.enter_halt("test", Tick { loop_: Loop::Event, seq: runde }).await;
        p.release_all("emergency_stop").await;
        let log = wire_log(&w.bus);
        assert!(
            log.iter().any(|l| l == &format!("M:{}=0", wire(13050)) || l.starts_with(&format!("M:{}=", wire(13051)))),
            "Runde {runde}: zurück in Self-consumption, Draht {log:?}"
        );
        assert!(w.inner.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().any(|c| c == "release_all emergency_stop"));
        // Zweiter Aufruf im selben Halt: nichts mehr.
        w.bus.clear_log();
        p.release_all("emergency_stop").await;
        assert!(wire_log(&w.bus).is_empty(), "Runde {runde}: einmal je Not-Halt");
        let _ = w.gate.resume("test").await;
        w.clock.advance(60_000);
        w.ctrl.set(json!({}));
        fresh(&w, 0.0);
    }
    kein_soc_register(&w.bus);
}

/// Not-Halt am Port (Node `control-commands.js:236–244`): `batteryEms` = Ergebnis von
/// `sungrowEms.emergencyStop()`, danach `batteryActuators` vom übrigen Anbieter – in Node-Reihenfolge. `ok:false`
/// protokolliert der Kern (Node je Schlüssel einmal); der Dienst selbst schreibt kein `emergency_stop_neutralize_failed`
/// (sonst doppelt). Gegenprobe Node 84694cce: `batteryEms {ok:false, error}`, genau ein Protokolleintrag.
#[tokio::test(start_paused = true)]
async fn not_halt_am_port_meldet_batteryems_und_protokolliert_nicht_selbst() {
    // Erfolg: eigener Betrieb → zurück in Self-consumption, Ergebnis `{ok:true}`.
    let w = world(false, false).await;
    let p = w.ctx.ports.battery.get();
    assert!(sp(&w, -2000.0).await.ok);
    w.bus.clear_log();
    let _ = w.gate.enter_halt("test", Tick { loop_: Loop::Event, seq: 1 }).await;
    let r = p.emergency_stop().await;
    let keys: Vec<&str> = r.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["batteryEms", "batteryActuators"], "{r:?}");
    assert_eq!(r[0].1, json!({ "ok": true }), "{r:?}");
    assert_eq!(r[1].1["reason"], "none", "übriger Anbieter unverändert durchgereicht: {r:?}");
    let log = wire_log(&w.bus);
    assert!(log.iter().any(|l| l == &format!("M:{}=0", wire(13050)) || l.starts_with(&format!("M:{}=", wire(13051)))), "{log:?}");
    assert!(w.inner.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().any(|c| c == "emergency_stop"));
    // Zweiter Aufruf im selben Halt: Node `already_done`, nichts auf dem Draht.
    w.bus.clear_log();
    assert_eq!(p.emergency_stop().await[0].1["reason"], "already_done");
    assert!(wire_log(&w.bus).is_empty());
    kein_soc_register(&w.bus);

    // Fehlschlag: der Draht scheitert → `ok:false` an den Kern, aber kein eigenes Protokoll.
    let w = world(false, false).await;
    let p = w.ctx.ports.battery.get();
    assert!(sp(&w, -2000.0).await.ok);
    w.bus.with(MASTER_HOST, |d| {
        for a in [wire(13049), wire(13050), wire(13051), wire(13052)] {
            d.fail_write.insert(a, dvhub_gate::SinkError::Unknown("modbus timeout".into()));
        }
    });
    let _ = w.gate.enter_halt("test", Tick { loop_: Loop::Event, seq: 1 }).await;
    let r = p.emergency_stop().await;
    assert_eq!(r[0].0, "batteryEms");
    assert_eq!(r[0].1["ok"], false, "{r:?}");
    assert!(r[0].1["error"].as_str().is_some_and(|e| !e.is_empty()), "{r:?}");
    let n = w.ctx.events.recent(500).iter().filter(|e| e.event == "emergency_stop_neutralize_failed").count();
    assert_eq!(n, 0, "das Protokoll schreibt der Kern, nicht der Dienst");
    kein_soc_register(&w.bus);

    // Auch der alte Weg (`release_all("emergency_stop")`, gleicher Fehlschlag) protokolliert nicht mehr selbst.
    let w = world(false, false).await;
    let p = w.ctx.ports.battery.get();
    assert!(sp(&w, -2000.0).await.ok);
    w.bus.with(MASTER_HOST, |d| {
        for a in [wire(13049), wire(13050), wire(13051), wire(13052)] {
            d.fail_write.insert(a, dvhub_gate::SinkError::Unknown("modbus timeout".into()));
        }
    });
    let _ = w.gate.enter_halt("test", Tick { loop_: Loop::Event, seq: 1 }).await;
    p.release_all("emergency_stop").await;
    let n = w.ctx.events.recent(500).iter().filter(|e| e.event == "emergency_stop_neutralize_failed").count();
    assert_eq!(n, 0, "release_all protokolliert nicht (der Kern ruft emergency_stop)");
    kein_soc_register(&w.bus);
}

/// Rückzug ohne etwas zurückzunehmen (Node `revoke` → `{ok:true, idle:true}`): `idle` geht an den Kern
/// (`endInvalidPlanSetpoint` endet bei `revoked || idle`).
#[tokio::test(start_paused = true)]
async fn rueckzug_ohne_betrieb_meldet_idle() {
    let w = world(false, false).await;
    let p = w.ctx.ports.battery.get();
    let r = p.revoke("sungrow-ems", "plan_invalid", p.accept_seq("sungrow-ems")).await;
    assert!(r.idle && !r.revoked, "{r:?}");
    assert!(wire_log(&w.bus).is_empty());
    // Mit Sollwert: zurückgenommen, nicht idle.
    assert!(sp(&w, -2000.0).await.ok);
    let r = p.revoke("sungrow-ems", "plan_invalid", p.accept_seq("sungrow-ems")).await;
    assert!(r.revoked && !r.idle, "{r:?}");
    kein_soc_register(&w.bus);
}

/// H-8: Was DVhub nicht gesetzt hat, bleibt – ohne eigenen Betrieb schreibt der Not-Halt nichts.
#[tokio::test(start_paused = true)]
async fn not_halt_ohne_eigenen_betrieb_schreibt_nichts() {
    let w = world(false, false).await;
    let _ = w.gate.enter_halt("test", Tick { loop_: Loop::Event, seq: 1 }).await;
    w.ctx.ports.battery.get().release_all("emergency_stop").await;
    assert!(wire_log(&w.bus).is_empty(), "{:?}", wire_log(&w.bus));
}

/// Beenden (Stufe Release): Slave 0xCC, Master Modus 0 – nur mit eigenem Betrieb; Gegenprobe am Aktuator.
#[tokio::test(start_paused = true)]
async fn beenden_gibt_frei_wie_release_control() {
    let w = world(true, false).await;
    assert!(sp(&w, -2000.0).await.ok);
    w.bus.clear_log();
    w.ctx.shutdown.trigger();
    w.svc.stop().await;
    let ours = wire_log(&w.bus);
    let rig = rig(Opt::split());
    rig.ems.apply_setpoint(-2000.0, "test", false, false, false).await;
    rig.bus.clear_log();
    rig.ems.release_control("shutdown").await;
    assert!(!ours.is_empty());
    assert_eq!(ours, wire_log(&rig.bus));
    assert!(w.ctx.events.recent(500).iter().any(|e| e.event == "sungrow_ems_release"));
    kein_soc_register(&w.bus);
}

/// Antwortet der Slave nicht, ist der Master trotzdem innerhalb der Schrittfrist des Supervisors
/// (5 s) angehalten und zurück im Eigenverbrauch.
#[tokio::test(start_paused = true)]
async fn beenden_gibt_den_master_frei_auch_wenn_der_slave_schweigt() {
    let w = world(true, false).await;
    assert!(sp(&w, -2000.0).await.ok);
    w.bus.clear_log();
    w.read.slave_tot.store(true, std::sync::atomic::Ordering::SeqCst);
    w.ctx.shutdown.trigger();
    let r = tokio::time::timeout(dvhub_core::service::SHUTDOWN_STEP_TIMEOUT, w.svc.stop()).await;
    assert!(r.is_ok(), "Freigabe überschreitet die Schrittfrist");
    let m: Vec<(u16, u16)> = {
        let devs = w.bus.devs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        devs[MASTER_HOST].writes.iter().map(|(_, a, v)| (*a, v[0])).collect()
    };
    assert_eq!(m[m.len() - 2..], [(wire(13051), 0xCC), (wire(13050), 0)], "Master: Stopp, dann Eigenverbrauch: {m:?}");
    assert!(w.ctx.events.recent(500).iter().any(|e| e.event == "sungrow_ems_release"));
    kein_soc_register(&w.bus);
}

/// Lese-Modus: nichts auf dem Draht.
#[tokio::test(start_paused = true)]
async fn nur_lesen_schreibt_nichts() {
    let w = world(false, true).await;
    let r = sp(&w, -2000.0).await;
    assert!(!r.ok);
    assert!(wire_log(&w.bus).is_empty());
}

#[tokio::test(start_paused = true)]
async fn eigener_takt_fuehrt_nach() {
    let w = world(false, false).await;
    assert!(sp(&w, -2000.0).await.ok);
    let before = w.read.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len();
    // Neue Messwerte, 6 s später: der Takt (1 s) regelt selbst nach, ohne Aufruf des Kerns. Mehr Einspeisung als
    // gewollt → weniger Entladen; das gilt sofort (ein Erhöhen hielte der Schreibschutz, P07-27).
    w.clock.advance(6000);
    fresh(&w, -2600.0);
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let after = w.read.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len();
    assert!(after > before, "Takt hat nicht gelesen ({before} → {after})");
    // Nach dem Ende-Signal läuft der Takt nicht weiter.
    w.ctx.shutdown.trigger();
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let n = w.read.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len();
    w.clock.advance(6000);
    tokio::time::sleep(std::time::Duration::from_millis(5000)).await;
    assert_eq!(w.read.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len(), n);
    kein_soc_register(&w.bus);
}

#[test]
fn takt_wie_node_sungrow_tick_ms() {
    assert_eq!(sungrow_tick_ms(&json!({})), 1000);
    assert_eq!(sungrow_tick_ms(&json!({ "sungrow": { "regulateEveryMs": 5000 } })), 1000);
    assert_eq!(sungrow_tick_ms(&json!({ "sungrow": { "regulateEveryMs": 500 } })), 500);
    assert_eq!(sungrow_tick_ms(&json!({ "sungrow": { "regulateEveryMs": 100 } })), 250);
    assert_eq!(sungrow_tick_ms(&json!({ "sungrow": { "regulateEveryMs": "600" } })), 600);
    assert_eq!(sungrow_tick_ms(&json!({ "sungrow": { "regulateEveryMs": 0 } })), 1000);
}

#[test]
fn stufe_aus_dem_namen_wie_node() {
    assert_eq!(infer_log_level("sungrow_ems_read_error"), Severity::Error);
    assert_eq!(infer_log_level("sungrow_ems_split_aborted"), Severity::Info);
    assert_eq!(infer_log_level("sungrow_ems_entry_deferred"), Severity::Info);
    assert_eq!(infer_log_level("sungrow_write_blocked_config_unsafe"), Severity::Info);
    assert_eq!(infer_log_level("sungrow_ems_stale_telemetry"), Severity::Warn);
    assert_eq!(infer_log_level("sungrow_ems_heartbeat_write_failed"), Severity::Error);
}

#[test]
fn lesen_master_poller_slave_fremd() {
    let cfg = json!({ "victron": { "host": "192.0.2.50", "port": 502 } });
    let m = read_request(&cfg, &Conn { host: "192.0.2.50".into(), port: 502, unit_id: 1, timeout_ms: Some(1500.0) }, 3, 13049, 3);
    assert_eq!(m.target, None);
    assert_eq!((m.unit_id, m.timeout_ms), (Some(1), Some(1500)));
    let s = read_request(&cfg, &Conn { host: "192.168.68.83".into(), port: 502, unit_id: 1, timeout_ms: None }, 4, 4999, 2);
    assert_eq!(s.target.map(|t| t.host), Some("192.168.68.83".into()));
    let other_port = read_request(&cfg, &Conn { host: "192.0.2.50".into(), port: 1502, unit_id: 1, timeout_ms: None }, 3, 1, 1);
    assert!(other_port.target.is_some());
}

/// Ohne Profil `sungrow-ems` ruht der Dienst (Node: „ohne dieses Profil ruht er“) und der Status meldet ihn nicht.
#[tokio::test(start_paused = true)]
async fn ohne_profil_ruht_er() {
    let dir = std::env::temp_dir().join(format!("dvhub-p07-dienst-leer-{}", uniq()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let clock = FakeClock::new(T0);
    let paths = dvhub_core::paths::Paths {
        config: dir.join("config.json"),
        data_dir: dir.clone(),
        public_dir: dir.clone(),
        profiles_dir: dir.clone(),
    };
    let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(clock) as Arc<dyn Clock>, paths);
    ctx.ports.battery.install(Arc::new(NoBatteryActuator));
    Arc::new(SungrowService::default()).start(ctx.clone()).await.expect("start");
    let p = ctx.ports.battery.get();
    assert!(p.status().is_empty());
    let r = p.apply_setpoint("sungrow-ems", BatteryTarget::GridSetpointW, -1000.0, "x", ApplyOptions::default()).await;
    assert!(!r.ok);
    tokio::time::sleep(std::time::Duration::from_millis(3000)).await;
    let _ = std::fs::remove_dir_all(&dir);
}

fn bare_ctx() -> (Ctx, FakeClock) {
    let dir = std::env::temp_dir().join(format!("dvhub-p07-env-{}", uniq()));
    let clock = FakeClock::new(T0);
    let paths =
        dvhub_core::paths::Paths { config: dir.join("config.json"), data_dir: dir.clone(), public_dir: dir.clone(), profiles_dir: dir };
    (Ctx::for_tests(dvhub_core::empty_config("config.json"), Arc::new(clock.clone()) as Arc<dyn Clock>, paths), clock)
}

/// Stufe: ohne eigene Stufe aus dem Namen (Node `inferLogLevel`), eine ausdrückliche gewinnt.
#[test]
fn umgebung_stuft_meldungen_wie_node_ein() {
    use dvhub_sungrow::log::Level;
    use dvhub_sungrow::sungrow::ems::EmsEnv;
    let (ctx, _clock) = bare_ctx();
    let env = dvhub_sungrow::service::CtxEmsEnv::new(ctx.clone());
    env.push_log("probe_failed", json!({}), Level::Info);
    env.push_log("probe_rejected", json!({}), Level::Info);
    env.push_log("probe_error", json!({}), Level::Warn);
    env.push_log("probe_ok", json!({}), Level::Info);
    let sev: Vec<(String, Severity)> = ctx.events.recent(10).into_iter().map(|e| (e.event, e.severity)).collect();
    assert_eq!(
        sev,
        vec![
            ("probe_failed".into(), Severity::Error),
            ("probe_rejected".into(), Severity::Warn),
            ("probe_error".into(), Severity::Warn),
            ("probe_ok".into(), Severity::Info)
        ]
    );
}

/// `$mono`-Marken des letzten Poll-Takts hängen nur am selben Wanduhr-Stempel (Node `stampMono`/`monoStampOf`).
#[tokio::test]
async fn marken_aus_dem_poll_takt_nur_zum_selben_stempel() {
    use dvhub_core::ports::{PollCycle, PollCycleListener};
    use dvhub_sungrow::sungrow::ems::EmsEnv;
    let (ctx, clock) = bare_ctx();
    let meter = ctx.state.writer(Slice::Meter).expect("meter");
    let victron = ctx.state.writer(Slice::Victron).expect("victron");
    let env = dvhub_sungrow::service::CtxEmsEnv::new(ctx.clone());
    clock.advance_mono(1000);
    let cycle = PollCycle {
        wall_ms: 5000,
        mono: clock.mono(),
        meter: json!({ "updatedAt": 5000, "sourceAt": 4900, "$mono": { "updatedAt": -200, "sourceAt": -250 } }),
        victron: json!({ "fieldUpdatedAt": { "batteryPowerW": 4000, "soc": 3000, "$mono": { "batteryPowerW": -300, "soc": -900 } } }),
        dv_regs: [0; 5],
    };
    env.after_poll(&cycle).await;
    meter.set(json!({ "updatedAt": 5000, "sourceAt": 4000 }));
    victron.set(json!({ "fieldUpdatedAt": { "batteryPowerW": 4000, "soc": 3500 } }));
    let s = env.state();
    assert_eq!(s.pointer("/meter/$mono"), Some(&json!({ "updatedAt": 800.0 })), "{s}");
    assert_eq!(s.pointer("/victron/fieldUpdatedAt/$mono"), Some(&json!({ "batteryPowerW": 700.0 })), "{s}");
    meter.set(json!({ "updatedAt": 6000 }));
    assert_eq!(env.state().pointer("/meter/$mono"), None);
}

/// Ergebnis an den Kern: `deferred`/`releasePending` sind keine Abweisung (sonst nähme der Kern den Sollwert zurück)
/// und auch kein Lesefehler: sie gehen über die eigenen Felder, sonst stünde im Kern-Ergebnis
/// `readError: true`. Gegenprobe Node 84694cce (Nachzug 08.12.): `{ok:false, error, emsFailure:true}` ohne `readError`,
/// 0 × `control_write_error`; nur `readError` setzt `readError: true`.
#[test]
fn ergebnis_an_den_kern() {
    use dvhub_sungrow::service::apply_out;
    let d = apply_out(&json!({ "ok": false, "deferred": true, "error": "sungrow_entry_deferred" }), 3);
    assert!(!d.ok && !d.blocked && d.deferred && !d.release_pending, "{d:?}");
    assert!(!d.read_error, "deferred ist kein Lesefehler: {d:?}");
    let p = apply_out(&json!({ "ok": false, "error": "sungrow_release_pending", "releasePending": true }), 3);
    assert!(!p.blocked && p.release_pending && !p.deferred, "{p:?}");
    assert!(!p.read_error, "releasePending ist kein Lesefehler: {p:?}");
    let l = apply_out(&json!({ "ok": false, "readError": true, "error": "sungrow_ems_read_error" }), 3);
    assert!(!l.blocked && l.read_error && !l.deferred && !l.release_pending, "{l:?}");
    let b = apply_out(&json!({ "ok": false, "blocked": true, "error": "emergency_stop_active" }), 3);
    assert!(b.blocked && !b.read_error);
    let e = apply_out(&json!({ "ok": false, "error": "write_error" }), 4);
    assert!(!e.blocked && !e.read_error);
    assert_eq!((e.error.as_deref(), e.seq), (Some("write_error"), Some(4)));
}

/// Christins Regel als Grenze: Min-/Max-SoC 13058/13059 haben keinen Tor-Punkt (H-8) und kein Aktuator-Register; ein
/// Roh-Write dorthin kommt am echten Tor nicht auf den Draht – auch nicht, nachdem der Aktuator seine Richtlinien
/// (mit Verbindung) am Tor eingetragen hat.
#[tokio::test(start_paused = true)]
async fn nie_13058_13059_auch_nicht_roh() {
    use dvhub_gate::{Action, ConstraintSet, GateOp};
    use dvhub_record::write::{EngValue, Kind};
    for doc in [13058u16, 13059] {
        assert_eq!(dvhub_sungrow::sungrow::gate_point(wire(doc)), None);
    }
    let keys = dvhub_gate::sungrow_policies().keys();
    assert!(keys.iter().all(|(_, p)| ["emsMode", "emsCmd", "emsPower", "heartbeat"].contains(&p.as_str())), "{keys:?}");
    let w = world(false, false).await;
    w.bus.with(MASTER_HOST, |d| {
        d.image.holding.insert(wire(13058), 10);
        d.image.holding.insert(wire(13059), 100);
    });
    assert!(sp(&w, -2000.0).await.ok, "Richtlinien eingetragen");
    w.bus.clear_log();
    for doc in [13058u16, 13059] {
        let op = GateOp {
            device: "sungrow-master".into(),
            point: format!("reg{}", wire(doc)),
            value: EngValue::Number(5.0),
            requested: None,
            source: "sungrow-ems".into(),
            kind: Kind::Write,
            action: Action::Command,
            lease: None,
            constraints: ConstraintSet::default(),
            valid_until_ms: None,
            tick: Tick { loop_: Loop::Eval, seq: 99 },
            step: 0,
            rule_id: None,
            confirmed_by: None,
        };
        let wire_op = dvhub_core::LegacyWire {
            func: dvhub_core::LegacyFn::WriteSingle,
            address: wire(doc).into(),
            words: vec![5],
            unit: Some(1),
            target: None,
        };
        let r = w.ctx.gate.submit_legacy(op, wire_op, None).await;
        assert_ne!(r.outcome, dvhub_record::write::Outcome::Ok, "{doc}: {r:?}");
    }
    assert!(w.bus.log().is_empty(), "{:?}", w.bus.log());
    kein_soc_register(&w.bus);
}

/// Status-Feld `heartbeatWorkingFc` wie Node: nach dem Verbindungswechsel (`syncEndpoint`: `st.hb = { key, supported }`)
/// fehlt es im JSON (undefined), erst die Herzschlag-Prüfung setzt es (Bank 08.12.: Node ohne, Rust mit `null`).
#[tokio::test]
async fn herzschlag_fc_fehlt_bis_zur_pruefung_wie_node() {
    let r = rig(Opt::single());
    let st = r.ems.status().await;
    assert_eq!(st.get("heartbeatWorkingFc"), Some(&Value::Null), "Anfang: Node `workingFc: null` → Schlüssel da: {st}");
    let _ = r.ems.apply_setpoint(-2000.0, "test", false, false, false).await;
    let st = r.ems.status().await;
    assert!(st.get("heartbeatWorkingFc").is_none(), "nach syncEndpoint ohne Schlüssel: {st}");
}

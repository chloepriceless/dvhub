#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Die Schale [`CtxEnv`] am echten `Ctx`: Messwerte aus den Scheiben (`batteryTelemetry`, Node-Referenz), Lesen über
//! `ctx.ports.register_read`, Sperren über `ctx.ports.control_state`, Schreiben über `GatePort::set_device_policies`,
//! `set_release`, `submit_legacy` und – im Not-Halt – `admit_legacy_run` (A-P06-1, -4, -6, -7).

use async_trait::async_trait;
use dvhub_actuators::battery_actuators::battery_telemetry;
use dvhub_actuators::host::{BatteryActuatorHost, CtxEnv, HostEnv, unwrap_legacy_write, with_battery_at, with_grid_at};
use dvhub_core::ports::{ControlFlags, ControlStateView, PortError, PortResult, RegisterRead, RegisterReadRequest};
use dvhub_core::{GatePort, LegacyFn, LegacyRun, LegacyWire, Slice};
use dvhub_gate::{GateOp, HaltInfo, HaltReport, PointPolicy, PolicyError, ReleaseChange, ReleaseState, SubmitResult};
use dvhub_record::write::{Outcome, Tick};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const REF: &str = include_str!("data/battery-telemetry-84694cce.json");
const SPUR: &str = include_str!("data/host-spur-84694cce.jsonl");

/// `batteryTelemetry` gegen Node @84694cce (`tools/battery-telemetry-referenz.mjs`): Alter je Feld, Grenze genau,
/// leere/Text-Werte, eingefroren/widersprüchlich, Zähler-Vorzeichen, MQTT-Empfang älter als die Abfrage.
#[test]
fn messwerte_wie_node() {
    let cases: BTreeMap<String, Value> = serde_json::from_str(REF).unwrap();
    assert_eq!(cases.len(), 12);
    for (name, c) in cases {
        let st = &c["state"];
        let null = Value::Null;
        let got = battery_telemetry(
            st.get("victron").unwrap_or(&null),
            st.get("meter").unwrap_or(&null),
            &c["cfg"],
            c["now"].as_f64().unwrap(),
            c["maxAgeMs"].as_f64().unwrap(),
        );
        assert_eq!(got, c["want"], "{name}");
    }
}

/// `unwrapLegacyWrite` (legacy.js:224).
#[test]
fn tor_antwort_wie_unwrap_legacy_write() {
    assert_eq!(
        unwrap_legacy_write(&json!({"outcome": "ok", "result": null}), "battery-x", "reg1", "mbWriteMultiple").unwrap(),
        Value::Null
    );
    let e = unwrap_legacy_write(&json!({"outcome": "error", "error": "ECONNRESET"}), "battery-x", "reg1", "mbWriteSingle").unwrap_err();
    assert_eq!((e.message.as_str(), e.code.as_deref()), ("ECONNRESET", None));
    let e = unwrap_legacy_write(&json!({"outcome": "blocked_readonly"}), "battery-x", "reg1", "mbWriteSingle").unwrap_err();
    assert_eq!((e.code.as_deref(), e.name.as_str()), (Some("DVHUB_READ_ONLY"), "ReadOnlyViolation"));
    assert_eq!(e.message, "Schreibzugriff im Lese-Modus abgelehnt (Modbus fc=6)");
    let e = unwrap_legacy_write(
        &json!({"outcome": "blocked_gate", "detail": "legacy_not_ported", "opId": "o1"}),
        "battery-x",
        "reg1",
        "mbWriteMultiple",
    )
    .unwrap_err();
    assert_eq!((e.code.as_deref(), e.name.as_str()), (Some("gate_blocked"), "GateBlockedError"));
    assert_eq!(e.message, "Schreibtor: blocked_gate (legacy_not_ported) battery-x/reg1");
    // Ausgelassen (kein `result`) ist im Legacy-Modus ebenfalls ein Fehler; Not-Halt-Sperre des Tors = gate_blocked.
    for o in ["skipped_unchanged", "blocked_nothalt"] {
        let e = unwrap_legacy_write(&json!({"outcome": o}), "battery-x", "reg1", "mbWriteSingle").unwrap_err();
        assert_eq!(e.code.as_deref(), Some("gate_blocked"), "{o}");
    }
}

// ------------------------------------------------------------------------------------------------- Test-Doubles --

#[derive(Default)]
struct Regs(Mutex<BTreeMap<u16, u16>>, Mutex<Vec<RegisterReadRequest>>);

#[async_trait]
impl RegisterRead for Regs {
    async fn read(&self, req: RegisterReadRequest) -> PortResult<Vec<u16>> {
        self.1.lock().unwrap().push(req.clone());
        let r = self.0.lock().unwrap();
        (0..req.quantity)
            .map(|i| {
                r.get(&(req.address + i))
                    .copied()
                    .ok_or(PortError::Rejected { code: "modbus_exception".into(), message: Some("modbus exception 2".into()) })
            })
            .collect()
    }
}

struct Flags(Mutex<ControlFlags>);
impl ControlStateView for Flags {
    fn device_gate(&self, _cfg: &serde_json::Value) -> Option<String> {
        self.0.lock().unwrap().paused_at_ms.filter(|t| *t == 4242).map(|_| "device_not_identified".into())
    }
    fn flags(&self) -> ControlFlags {
        *self.0.lock().unwrap()
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Policies(String, Vec<String>),
    Release(String, ReleaseState),
    Admit(String, Option<String>),
    Submit { device: String, point: String, action: String, wire: LegacyWire, run: Option<u64> },
}

/// Tor-Double: zeichnet auf; `deliver` = die Senke schreibt in die Register (sonst die Vorgabe `legacy_not_ported`).
struct Gate {
    calls: Mutex<Vec<Call>>,
    halted: AtomicBool,
    deliver: AtomicBool,
    serial: AtomicU64,
    regs: Arc<Regs>,
}

#[async_trait]
impl GatePort for Gate {
    async fn submit(&self, _op: GateOp) -> SubmitResult {
        unreachable!("Akku-Aktuatoren schreiben nur über submit_legacy")
    }
    fn is_halted(&self) -> bool {
        self.halted.load(Ordering::SeqCst)
    }
    fn is_read_only(&self) -> bool {
        false
    }
    fn force_read_only(&self) {}
    async fn halt_info(&self) -> Option<HaltInfo> {
        None
    }
    async fn alarms(&self) -> Vec<String> {
        Vec::new()
    }
    async fn enter_halt(&self, _by: &str, _tick: Tick) -> HaltReport {
        HaltReport { already_halted: self.halted.swap(true, Ordering::SeqCst), results: Vec::new() }
    }
    async fn resume(&self, _by: &str) -> bool {
        self.halted.swap(false, Ordering::SeqCst)
    }
    async fn set_device_policies(&self, device: &str, points: BTreeMap<String, PointPolicy>) -> Result<(), PolicyError> {
        for p in points.values() {
            assert_eq!(
                p.node_json(),
                json!({"class": "battery_grid", "resource": "batteryControl", "targetKind": "modbus", "neutral": {"kind": "restoreBefore"}})
            );
        }
        self.calls.lock().unwrap().push(Call::Policies(device.into(), points.keys().cloned().collect()));
        Ok(())
    }
    fn set_release(&self, device: &str, state: ReleaseState) -> ReleaseChange {
        self.calls.lock().unwrap().push(Call::Release(device.into(), state));
        ReleaseChange { changed: false, generation: 1 }
    }
    fn admit_legacy_run(&self, device: &str, in_halt: Option<&str>) -> LegacyRun {
        self.calls.lock().unwrap().push(Call::Admit(device.into(), in_halt.map(str::to_string)));
        LegacyRun {
            device: device.into(),
            halted: self.is_halted(),
            unknown: false,
            in_halt: in_halt.map(str::to_string),
            serial: self.serial.fetch_add(1, Ordering::SeqCst) + 1,
        }
    }
    async fn submit_legacy(&self, op: GateOp, wire: LegacyWire, run: Option<&LegacyRun>) -> SubmitResult {
        self.calls.lock().unwrap().push(Call::Submit {
            device: op.device.clone(),
            point: op.point.clone(),
            action: serde_json::to_value(op.action).unwrap().as_str().unwrap().to_string(),
            wire: wire.clone(),
            run: run.map(|r| r.serial),
        });
        if !self.deliver.load(Ordering::SeqCst) {
            return SubmitResult {
                op_id: "t".into(),
                outcome: Outcome::BlockedGate,
                delivery: None,
                detail: Some("legacy_not_ported".into()),
                blocked_by: Some("legacy"),
                reason: None,
                exception_code: None,
                error: None,
            };
        }
        let mut r = self.regs.0.lock().unwrap();
        for (i, w) in wire.words.iter().enumerate() {
            r.insert(u16::try_from(wire.address).expect("Adresse") + i as u16, *w);
        }
        SubmitResult {
            op_id: "t".into(),
            outcome: Outcome::Ok,
            delivery: Some(dvhub_gate::Delivery::Acked),
            detail: None,
            blocked_by: None,
            reason: None,
            exception_code: None,
            error: None,
        }
    }
}

/// GoodWe-ET-Sitzung aus der Host-Spur (Sitzung 3: Entladen auf −2000 W, Node `{ok: true}`).
fn goodwe() -> (Value, Value) {
    let row: Value = SPUR
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|r| {
            r["src"] == "test/battery-actuators-vendors.test.js"
                && r["state"]["victron"]["device"]["vendor"] == "goodwe-et"
                && r["events"].as_array().unwrap().iter().any(|e| e["m"] == "applySetpoint" && e["result"] == json!({"ok": true}))
        })
        .unwrap();
    let mut cfg = row["cfg"].clone();
    cfg["goodwe"] = json!({"controlEnabled": true});
    (cfg, row["state"].clone())
}

struct Bench {
    ctx: dvhub_core::Ctx,
    gate: Arc<Gate>,
    regs: Arc<Regs>,
    flags: Arc<Flags>,
}

fn bench() -> Bench {
    let (cfg, state) = goodwe();
    let now = state["meter"]["updatedAt"].as_i64().unwrap() + 1;
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = cfg;
    let mut ctx = dvhub_core::Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(now)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p06-schale-{}-{now}", std::process::id()))),
    );
    // Datenordner wie auf der Box vorhanden (Node legt ihn für die Sicherung auch nicht an).
    std::fs::create_dir_all(&ctx.paths.data_dir).unwrap();
    let regs = Arc::new(Regs::default());
    regs.0.lock().unwrap().extend([(47505, 10), (47511, 1), (47512, 0)]);
    let gate = Arc::new(Gate {
        calls: Mutex::new(Vec::new()),
        halted: AtomicBool::new(false),
        deliver: AtomicBool::new(false),
        serial: AtomicU64::new(0),
        regs: Arc::clone(&regs),
    });
    ctx.gate = Arc::clone(&gate) as Arc<dyn GatePort>;
    ctx.ports.register_read.install(Arc::clone(&regs) as Arc<dyn RegisterRead>);
    let flags = Arc::new(Flags(Mutex::new(ControlFlags::default())));
    ctx.ports.control_state.install(Arc::clone(&flags) as Arc<dyn ControlStateView>);
    ctx.state.writer(Slice::Victron).unwrap().set(state["victron"].clone());
    ctx.state.writer(Slice::Meter).unwrap().set(state["meter"].clone());
    Bench { ctx, gate, regs, flags }
}

#[tokio::test]
async fn schale_liest_messwerte_sperren_und_register_ueber_die_ports() {
    let b = bench();
    let env = CtxEnv::new(b.ctx.clone());
    // Scheiben victron/meter → batteryTelemetry (Zähler 15000 W, Vorzeichen Vorgabe „Einspeisung positiv“ → −15000).
    let (cfg, state) = goodwe();
    let want = battery_telemetry(&state["victron"], &state["meter"], &cfg, env.now(), 90_000.0);
    let got = env.telemetry(Some(90_000.0));
    // Rust-eigen dazu: Zeitpunkte der Akku- und der Netz-Messung, sonst wie Node.
    let mut want_at = want.clone();
    with_battery_at(&mut want_at, &state["victron"]);
    with_grid_at(&mut want_at, &state["meter"]);
    assert_eq!(got, want_at);
    assert_eq!(got["batteryAt"], state["victron"]["fieldUpdatedAt"]["batteryPowerW"], "{got}");
    assert_eq!(got["gridAt"], state["meter"]["updatedAt"], "{got}");
    // Quelle mit eigener Zeit (MQTT): die ältere von beiden; ohne Netzwert kein Zeitpunkt.
    let mut t = json!({"gridImportW": 1});
    with_grid_at(&mut t, &json!({"updatedAt": 2000, "sourceAt": 1500}));
    assert_eq!(t["gridAt"], json!(1500));
    let mut t = json!({"gridImportW": null});
    with_grid_at(&mut t, &json!({"updatedAt": 2000}));
    assert!(t.get("gridAt").is_none());
    // Config der Spur: `gridPositiveMeans: grid_import` → Bezug positiv.
    assert_eq!(cfg["gridPositiveMeans"], "grid_import");
    assert_eq!(want["gridImportW"], json!(15000));
    assert!(!want["socPct"].is_null());
    // Altersgrenze greift (Feld älter als 1 ms → null).
    let stale = env.telemetry(Some(0.5));
    assert!(stale["socPct"].is_null() && stale["gridImportW"].is_null(), "{stale}");
    // Sperren aus dem Port.
    assert!(!env.feed_in_blocked() && !env.charge_blocked());
    assert_eq!(env.paused_at(), 0.0);
    *b.flags.0.lock().unwrap() = ControlFlags { feed_in_blocked: true, charge_blocked: true, paused_at_ms: Some(1234) };
    assert!(env.feed_in_blocked() && env.charge_blocked());
    assert_eq!(env.paused_at(), 1234.0);
    // Lesen: Ziel = Gerät des Pollers (target None), Unit nur, wenn der Treiber eine nennt.
    assert_eq!(env.read(3, 47511, 2, None).await.unwrap(), vec![1, 0]);
    assert_eq!(env.read(4, 47511, 1, Some(7)).await.unwrap(), vec![1]);
    let e = env.read(3, 40000, 1, None).await.unwrap_err();
    assert_eq!((e.code.as_deref(), e.message.as_str()), (Some("modbus_exception"), "modbus exception 2"));
    assert!(env.read(3, 70_000, 1, None).await.is_err(), "Adresse > 16 Bit");
    let reqs = b.regs.1.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    assert_eq!((reqs[0].target.clone(), reqs[0].fc, reqs[0].address, reqs[0].quantity, reqs[0].unit_id), (None, 3, 47511, 2, None));
    assert_eq!((reqs[1].fc, reqs[1].unit_id), (4, Some(7)));
}

#[tokio::test]
async fn sollwert_bis_zum_tor_und_not_halt_mit_zugelassenem_lauf() {
    let b = bench();
    let host = BatteryActuatorHost::new(Arc::new(CtxEnv::new(b.ctx.clone())) as Arc<dyn HostEnv>);
    let opts = json!({"noGridCharge": false, "releaseForFloor": false});

    // 1) Tor ohne Roh-Register-Weg (Stand dev/1.1): Absicht kommt an, wird abgewiesen, nichts geschrieben.
    let r = host.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos_optimization", &opts).await;
    assert_eq!(r["ok"], false, "{r}");
    let calls = std::mem::take(&mut *b.gate.calls.lock().unwrap());
    let dev = "battery-goodwe-et".to_string();
    // Ziel wie Node `endpoint(cfg)`: `victron` des Konfig-Stands, aus dem der Wert kommt.
    let v = goodwe().0["victron"].clone();
    let target = dvhub_core::LegacyTarget {
        host: v["host"].as_str().unwrap().into(),
        port: v["port"].as_u64().map(|p| p as u16),
        timeout_ms: v["timeoutMs"].as_u64(),
    };
    let wire = LegacyWire { func: LegacyFn::WriteRegisters, address: 47511, words: vec![12, 10000], unit: Some(247), target: Some(target) };
    assert_eq!(
        calls,
        vec![
            Call::Policies(dev.clone(), vec!["goodweEmsMode".into()]),
            Call::Release(dev.clone(), ReleaseState::Open),
            Call::Submit { device: dev.clone(), point: "goodweEmsMode".into(), action: "command".into(), wire: wire.clone(), run: None },
        ]
    );
    assert_eq!(b.regs.0.lock().unwrap()[&47511], 1, "nichts auf dem Draht");

    // 2) Tor stellt zu: wie Node `{ok: true}`, Rücklesen bestätigt; Richtlinie nur beim ersten Mal.
    b.gate.deliver.store(true, Ordering::SeqCst);
    // Neuer Sollwert (derselbe hieße nur „refreshed“, wie Node).
    let r = host.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2500.0, "eos_optimization", &opts).await;
    assert_eq!(r, json!({"ok": true}));
    let calls = std::mem::take(&mut *b.gate.calls.lock().unwrap());
    assert!(!calls.iter().any(|c| matches!(c, Call::Policies(..))), "Punkt schon bekannt: {calls:?}");
    assert!(calls.contains(&Call::Submit {
        device: dev.clone(),
        point: "goodweEmsMode".into(),
        action: "command".into(),
        wire,
        run: None
    }));
    assert_eq!(b.regs.0.lock().unwrap()[&47511], 12);

    // 3) Not-Halt: genau eine Rücknahme, mit Lauf, den das Tor am Beginn der Freigabe zugelassen hat.
    b.gate.halted.store(true, Ordering::SeqCst);
    host.emergency_stop().await;
    let calls = std::mem::take(&mut *b.gate.calls.lock().unwrap());
    assert_eq!(calls.first(), Some(&Call::Admit(dev.clone(), Some("battery_actuator_release".into()))), "{calls:?}");
    let restores: Vec<_> =
        calls.iter().filter_map(|c| if let Call::Submit { action, run, .. } = c { Some((action.clone(), *run)) } else { None }).collect();
    assert!(!restores.is_empty(), "{calls:?}");
    assert!(restores.iter().all(|(a, run)| a == "haltNeutralize" && *run == Some(1)), "{restores:?}");
    assert_eq!(b.regs.0.lock().unwrap()[&47511], 1, "Kundenwert zurück");
    // Danach still: kein weiterer Write, auch kein Lauf mehr.
    let r = host.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos_optimization", &opts).await;
    assert_eq!(r["ok"], false);
    assert!(b.gate.calls.lock().unwrap().iter().all(|c| !matches!(c, Call::Submit { .. } | Call::Admit(..))));
}

/// P2-1: Wird der Netz-Sollwert im Betrieb abgeschaltet (Schalter aus), geht die Rückgabe (Enable 0) noch hinaus.
#[tokio::test]
async fn foxess_abgeschaltet_gibt_mit_enable_0_zurueck() {
    let b = bench();
    b.gate.deliver.store(true, Ordering::SeqCst);
    b.regs.0.lock().unwrap().extend([(31002, 0), (31005, 0), (31009, 5001), (44000, 0), (44001, 3660), (44002, 0)]);
    let cfg = |an: bool| {
        let mut c = b.ctx.config.current().effective_config.clone();
        c["controlWrite"] = json!({"gridSetpointW": {"enabled": an, "emulate": "foxess-h1"}});
        c["foxess"] = json!({"controlEnabled": an, "alleinigerSteuerer": an});
        c["optimizer"] = json!({"maxChargeW": 5000, "maxDischargeW": 5000});
        let mut lc = (*b.ctx.config.current()).clone();
        lc.effective_config = c;
        lc
    };
    b.ctx.config.publish(cfg(true));
    let host = BatteryActuatorHost::new(Arc::new(CtxEnv::new(b.ctx.clone())) as Arc<dyn HostEnv>);
    let r = host.apply_setpoint_raw("foxess-h1", "gridSetpointW", -2000.0, "eos_optimization", &json!({})).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(b.regs.0.lock().unwrap()[&44000], 1);
    b.ctx.config.publish(cfg(false));
    host.tick_all().await;
    assert_eq!(b.regs.0.lock().unwrap()[&44000], 0, "Rückgabe nach dem Abschalten");
}

struct Netz;
impl dvhub_core::ports::GridHooks for Netz {
    fn battery_ceiling_w(&self) -> Option<f64> {
        Some(9000.0)
    }
    fn p14a_battery_grid_w(&self) -> Option<f64> {
        Some(500.0)
    }
}

/// §14a: bei aktiver Dimmung ist die Netzbezugs-Grenze der Treiber höchstens der Akku-Anteil am Budget (wie im Regeltakt).
#[tokio::test]
async fn netzgrenze_enthaelt_das_p14a_budget() {
    let b = bench();
    b.ctx.ports.grid_hooks.install(Arc::new(Netz));
    let p14a = b.ctx.state.writer(Slice::P14a).unwrap();
    let env = CtxEnv::new(b.ctx.clone());
    assert_eq!(env.grid_guard().import_ceiling_w, Some(9000.0), "ohne Dimmung nur die Anschluss-Grenze");
    p14a.set(json!({"active": true, "limitW": 4200}));
    assert_eq!(env.grid_guard().import_ceiling_w, Some(500.0));
}

/// Befund Akku-Host ohne Geräteprüfung: `CtxEnv::device_gate` fragt den Port (Node `deviceGate: () => deviceWriteGate(getCfg())`),
/// statt die stets freie Vorgabe zu übernehmen.
#[tokio::test]
async fn schale_reicht_die_geraetesperre_des_ports_durch() {
    let b = bench();
    let env = CtxEnv::new(b.ctx.clone());
    assert_eq!(env.device_gate(), None);
    *b.flags.0.lock().unwrap() = ControlFlags { feed_in_blocked: false, charge_blocked: false, paused_at_ms: Some(4242) };
    assert_eq!(env.device_gate().as_deref(), Some("device_not_identified"));
}

/// `pending` (Sollwert nur vorgemerkt, langsamer Aktor) kommt durch den Port zum Kern.
#[test]
fn vorgemerkt_kommt_durch_den_port() {
    let a = dvhub_actuators::host::apply_out(&json!({"ok": true, "pending": true}), 3);
    assert!(a.ok && a.pending, "{a:?}");
    assert!(!dvhub_actuators::host::apply_out(&json!({"ok": true}), 3).pending);
}

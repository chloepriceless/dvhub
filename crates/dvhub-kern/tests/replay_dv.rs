//! Nachlauf der Replay-Korpora `testdata/replay/node-84694cce/dv` (67 Fälle aus `dv-parity-scenarios.js`
//! `mainScenarios`) und `…/ct` (27 Fälle `applyControlTarget` aus `ct-parity-scenarios.js` `controlTargetScenarios`,
//! beide @84694cce) gegen den Rust-Kern.
//!
//! * Eingabe: die `dvhub.input/1`-Aufzeichnung (Konfig, Lesungen, Aufrufe mit Live-Werten, Not-Halt, Neustart) und
//!   der Anfangszustand je Fall (`tests/data/{dv,ct}-replay-start.json`, aus `tools/dv-replay-start.mjs` – die
//!   Aufzeichnung trägt `ctrl`, Gerätekennung und Merker-Dateien nicht).
//! * Gerät: Lesungen aus der Aufzeichnung (je FC/Adresse/Anzahl in Reihenfolge); Antwort des Tors auf einen Write
//!   aus dem erwarteten Ereignis desselben Punkts (Ausnahme, Lese-Modus …) – das Verhalten des Geräts ist Eingabe.
//! * Vergleich: die Schreibabsichten am Tor (Punkt, Wert, Quelle, Art, Aktion, Schritt), die Zwischenstände
//!   (`steps`) und die Merker-Dateien am Ende.
//!
//! Fälle, deren Node-Ablauf Zustand ändert, den die Aufzeichnung nicht trägt (Not-Halt mitten im Write, Zähler von
//! Hand veraltet, `_lastDvFeedIn` von Hand gesetzt), oder die Dienste anderer Pakete brauchen, stehen mit Grund in
//! [`BEKANNT`]. Jeder andere Fall muss gleich sein. Die beiden Not-Halt-Fälle des Begrenzers
//! (`p4_arbiter_emergency_*`) laufen mit dem echten Begrenzer (`dvhub-watch` `FeedInLimitArbiter` hinter `CapHooks`), gesteuert
//! wie das Node-Szenario ([`BEGRENZER`]).

mod common;

use async_trait::async_trait;
use common::Spur;
use dvhub_core::{Ctx, GatePort, Slice};
use dvhub_gate::{GateOp, HaltInfo, HaltReport, SubmitResult};
use dvhub_kern::emergency_stop::Actor;
use dvhub_kern::regeltakt::{ControlHooks, Kern, Origin};
use dvhub_kern::register_io::{ReadReq, RegisterReader};
use dvhub_record::write::{EngValue, Loop, Outcome, Tick};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Fälle mit bekanntem Unterschied und Grund (Bericht `dvhub-kern`, Abweichung P02-20).
const BEKANNT: &[(&str, &str)] = &[
    (
        "p1_deye_direct",
        "Deye-Aktuator (P06, Node: device_not_supported + emsFailure): im Replay kein Akku-Port verdrahtet \
         (dvhub-actuators wäre eine dev-dependency, WUNSCH-P02-3)",
    ),
    (
        "p1_victron_emergency_stop_real",
        "Not-Halt liest den eigenen Netz-Sollwert zurück und setzt ihn auf 0 W (Entscheidung 29.11.2026); Node lässt ihn stehen, \
         die Aufzeichnung enthält deshalb keine Lesung",
    ),
];

/// Handeingriffe des Node-Szenarios zwischen zwei Schritten, die die Aufzeichnung nicht trägt
/// (`dv-parity-scenarios.js` @84694cce, Zeilen in Klammern). Gilt vor dem Aufruf des genannten Schritts.
enum Hand {
    /// `r.state.ctrl[k] = v`
    Ctrl(&'static str, &'static str),
    /// `r.state.meter.updatedAt = Date.now() - 20_000` (nach dem Einspeisen der Live-Werte)
    ZaehlerAlt,
    /// `r.data.limitW = null`
    GrenzeWeg,
    /// `r.state.victron.device = sungrowDevice({...})` bzw. `{supported, endpointKey}`
    Geraet(&'static str),
    /// `Object.assign(r.state.victron, …)` und `fieldUpdatedAt[f] = now` für die genannten Felder
    Victron(&'static str, &'static [&'static str]),
    /// `r.data.ct = …` (Preis von `epexNowNext`)
    Preis(f64),
    /// `r.data.ceilingW = …` (Netzanschluss-Decke)
    Decke(Option<f64>),
    /// `r.data.floorW = …` (Entlade-Boden „Akku zuerst“)
    Boden(Option<f64>),
    /// `r.state.schedule.rules = …`
    Regeln(&'static str),
    /// `r.state.schedule.config[k] = v`
    Standard(&'static str, &'static str),
    /// `r.transport.broker.echo = …` (MQTT-Gegenstelle)
    Echo(EchoArt),
}

/// Rückmeldung der MQTT-Gegenstelle (Node `broker.echo`).
#[derive(Clone, Copy, PartialEq)]
enum EchoArt {
    /// keine Rückmeldung
    Keins,
    /// Venus: `W/…` kommt als `N/…` mit demselben Wert zurück
    Gleich,
    /// Gegenstelle meldet einen festen Wert
    Wert(f64),
}

const HAND: &[(&str, &str, Hand)] = &[
    ("p5_zfi_soc_cycle", "Zähler veraltet → gehalten", Hand::ZaehlerAlt), // 484
    ("p5_zfi_release", "Freigabe → Ena 0", Hand::Ctrl("_lastDvFeedIn", "true")), // 501
    ("p5_zfi_write_safety", "Freigabe bei writeSafety.ok=false", Hand::Ctrl("_lastDvFeedIn", "true")), // 564
    ("p5_fic_cycle", "Sperre aktiv → eigener Zustand weg", Hand::Ctrl("_lastDvFeedIn", "false")), // 595
    ("p5_fic_cycle", "wieder frei → Enter", Hand::Ctrl("_lastDvFeedIn", "true")), // 597
    ("p5_fic_cycle", "Grenze entfällt → Ena 0", Hand::GrenzeWeg),         // 599
    ("p3_victron_cycle", "Freigabe per API bei aktiver Pflicht-Sperre (A10)", Hand::Ctrl("negativePriceActive", "true")), // 634
    ("p3_victron_cycle", "Freigabe ausdrücklich", Hand::Ctrl("negativePriceActive", "false")), // 636
    ("p2_sungrow_read_error_and_device_gate", "Freigabe nach Endpunktwechsel", Hand::Geraet(r#"{"endpointKey":"192.0.2.99:502:1"}"#)), // 348
    ("p2_sungrow_read_error_and_device_gate", "Freigabe bei nicht unterstütztem Gerät", Hand::Geraet(r#"{"supported":false}"#)), // 350
    // ct-parity-scenarios.js
    ("p1_victron_floor", "-1500 SoC 9 % ≤ Boden", Hand::Victron(r#"{"soc":9}"#, &["soc"])), // 197
    ("p1_victron_clamps", "-40 bei negativem Preis (kein Puffer)", Hand::Preis(-2.0)),      // 214
    ("p1_victron_clamps", "+12000 Peak Shaving", Hand::Preis(12.0)),                        // 216
    ("p1_victron_clamps", "+5000 Netzanschluss-Decke 3000", Hand::Decke(Some(3000.0))),     // 218
    ("p1_victron_clamps", "maxDischargeW 1000 → Akku zuerst 4000", Hand::Boden(Some(4000.0))), // 221
    ("p1_victron_clamps", "+2000 ohne Decke", Hand::Decke(None)),                           // 225
    ("p1_victron_clamps", "+2000 ohne Decke", Hand::Boden(None)),                           // 226
    (
        "p1_victron_nothalt_after_restart",
        "Rücknahme 2000 W, Rücklesung 2000",
        Hand::Victron(r#"{"maxDischargeW":2000}"#, &["maxDischargeW"]),
    ), // 259
    ("p1_victron_nothalt_after_restart", "Rücknahme 2000 W, Rücklesung 4000", Hand::Victron(r#"{"maxDischargeW":4000}"#, &[])), // 262
    ("p1_victron_device_gate", "-500 erkannt", Hand::Geraet(r#"{"supported":true,"endpointKey":"192.0.2.10:502:100"}"#)), // 310
    ("p1_victron_device_gate", "-600 anderer Endpunkt", Hand::Geraet(r#"{"supported":true,"endpointKey":"192.0.2.99:502:100"}"#)), // 312
    ("p1_victron_device_gate", "-600 nicht unterstützt", Hand::Geraet(r#"{"supported":false,"endpointKey":"192.0.2.10:502:100"}"#)), // 314
    ("p1_sungrow_device_gate", "feedInLimitEnable 0x55 anderer Endpunkt", Hand::Geraet(r#"{"endpointKey":"192.0.2.99:502:1"}"#)), // 323
    (
        "p1_victron_eval_rule",
        "Takt 1 Regel",
        Hand::Regeln(
            r#"[{"id":"r1","enabled":true,"target":"gridSetpointW","start":"00:00","end":"23:59","value":-800,"source":"manual"}]"#,
        ),
    ), // 429
    ("p1_victron_eval_rule", "Takt 3 Standard", Hand::Regeln("[]")),                        // 434
    ("p1_victron_eval_rule", "Takt 3 Standard", Hand::Standard("defaultGridSetpointW", "-40")), // 435
    ("p1_victron_eval_rule", "Takt 4 negativer Preis", Hand::Preis(-3.0)),                  // 438
    ("p1_victron_eval_rule", "Takt nach dem Aufheben", Hand::Preis(12.0)),                  // 448
    ("p1_mqtt_venus", "-500", Hand::Echo(EchoArt::Gleich)),                                 // 509
    ("p1_mqtt_venus", "-800 ohne Echo", Hand::Echo(EchoArt::Keins)),                        // 520
    ("p1_mqtt_venus", "-900, Gegenstelle meldet -100", Hand::Echo(EchoArt::Wert(-100.0))),  // 524
];

/// Schritte, deren Node-Rückgabe einem anderen Paket gehört (kein Kern-Zustand) – nur die Absichten am Tor zählen.
const NICHT_VERGLICHEN: &[(&str, &str)] = &[
    ("init", "MQTT-Transport `brokerMode` (P03/P05)"),
    ("Abholpuffer", "Loxone-Route `/api/integration/loxone` (P14)"),
    ("Wächter", "Netzanschluss-Wächter `batteryAssist.status` (P04)"),
    ("Spitze", "Peak-Shaving-Entladetakt `_peakShaving.discharge` (P04)"),
    ("ruhig", "Peak-Shaving-Entladetakt `_peakShaving.discharge` (P04)"),
];

fn korpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/replay/node-84694cce")
}

// --------------------------------------------------------------------------------------------------------------
// Gerät und Tor aus der Aufzeichnung
// --------------------------------------------------------------------------------------------------------------

/// Lesungen je (FC, Adresse, Anzahl) in Aufzeichnungs-Reihenfolge.
type LeseFolge = HashMap<(u8, u16, u16), VecDeque<Result<Vec<u16>, String>>>;

/// Gerät: Modbus-Lesungen aus der Aufzeichnung; MQTT-Rücklesung über die Gegenstellen-Attrappe (Node `realMqtt`).
struct Lesungen {
    regs: Mutex<LeseFolge>,
    mqtt: bool,
    echo: Mutex<EchoArt>,
    tor: Arc<Tor>,
}

#[async_trait]
impl RegisterReader for Lesungen {
    async fn read(&self, r: ReadReq) -> Result<Vec<u16>, String> {
        self.regs
            .lock()
            .expect("Sperre")
            .get_mut(&(r.fc, r.address, r.quantity))
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| Err(format!("replay: keine Lesung fc{} @{} x{}", r.fc, r.address, r.quantity)))
    }
    fn supports_point_read(&self) -> bool {
        self.mqtt
    }
    async fn read_point_since(&self, point: &str, _since_ms: i64) -> Result<f64, String> {
        match *self.echo.lock().expect("Sperre") {
            EchoArt::Keins => Err("mqtt readback timeout".into()),
            EchoArt::Wert(v) => Ok(v),
            EchoArt::Gleich => self
                .tor
                .spur
                .ops
                .lock()
                .expect("Sperre")
                .iter()
                .rev()
                .find(|o| o.point == point)
                .and_then(|o| match o.value {
                    EngValue::Number(x) => Some(x),
                    _ => None,
                })
                .ok_or_else(|| "mqtt readback: nichts geschrieben".into()),
        }
    }
}

/// Tor: merkt sich jede Absicht, antwortet wie das erwartete Ereignis desselben Punkts.
struct Tor {
    spur: Spur,
    antworten: Mutex<VecDeque<Value>>,
}

#[async_trait]
impl GatePort for Tor {
    async fn submit(&self, op: GateOp) -> SubmitResult {
        let ans = {
            let mut a = self.antworten.lock().expect("Sperre");
            let i = a.iter().position(|e| e["point"] == json!(op.point));
            i.and_then(|i| a.remove(i))
        };
        self.spur.ops.lock().expect("Sperre").push(op);
        let (outcome, error) = match ans.as_ref().and_then(|e| e["outcome"].as_str()) {
            Some("error") => (Outcome::Error, ans.as_ref().and_then(|e| e["error"].as_str()).map(str::to_owned)),
            Some("blocked_readonly") => (Outcome::BlockedReadonly, None),
            Some("blocked_nothalt") => (Outcome::BlockedNothalt, None),
            _ => (Outcome::Ok, None),
        };
        let exception_code = error
            .as_deref()
            .and_then(|e| e.strip_prefix("modbus exception "))
            .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|d| d.parse().ok());
        SubmitResult {
            op_id: "replay".into(),
            outcome,
            delivery: None,
            detail: ans.as_ref().and_then(|e| e["detail"].as_str()).map(str::to_owned),
            blocked_by: None,
            reason: None,
            exception_code,
            error,
        }
    }
    async fn submit_legacy(&self, op: GateOp, wire: dvhub_core::LegacyWire, _run: Option<&dvhub_core::LegacyRun>) -> SubmitResult {
        self.spur.legacy.lock().expect("Sperre").push((op.point.clone(), wire, None));
        GatePort::submit(self, op).await
    }
    fn is_halted(&self) -> bool {
        false
    }
    fn is_read_only(&self) -> bool {
        false
    }
    fn force_read_only(&self) {}
    async fn halt_info(&self) -> Option<HaltInfo> {
        None
    }
    async fn alarms(&self) -> Vec<String> {
        vec![]
    }
    async fn enter_halt(&self, _by: &str, _tick: Tick) -> HaltReport {
        HaltReport { already_halted: false, results: vec![] }
    }
    async fn resume(&self, _by: &str) -> bool {
        true
    }
}

/// Rig-Box der Hooks (Node `r.data`): feste Einspeisegrenze, Netzanschluss-Decke, Entlade-Boden.
#[derive(Default)]
struct Box_ {
    grenze: Option<f64>,
    decke: Option<f64>,
    boden: Option<f64>,
}
struct Haken(Arc<Mutex<Box_>>, dvhub_core::ports::Ports);
impl ControlHooks for Haken {
    fn feed_in_cap_limit_w(&self) -> Option<f64> {
        self.0.lock().expect("Sperre").grenze
    }
    fn battery_ceiling_w(&self) -> Option<f64> {
        self.0.lock().expect("Sperre").decke
    }
    fn discharge_floor_w(&self) -> Option<f64> {
        self.0.lock().expect("Sperre").boden
    }
    fn peak_shaving_clamp(&self, cfg: &Value, value: f64, source: &str) -> Option<dvhub_core::ports::PeakClamp> {
        self.1.grid_hooks.get().peak_shaving_clamp(cfg, value, source)
    }
    fn grid_takt(&self) -> Arc<dyn dvhub_core::ports::GridTakt> {
        self.1.grid_takt.get()
    }
}

/// Schritte der Node-Szenarien mit Begrenzer (`dv-parity-scenarios.js` 400–431 @84694cce: `arb.set`, `arb.reapply`).
/// Der Not-Halt selbst ist das aufgezeichnete `setEmergencyStop`; der Begrenzer entscheidet dort über `CapHooks`.
#[derive(Debug, Clone, Copy)]
enum ArbAkt {
    Set(&'static str, Option<f64>),
    Reapply,
}

const BEGRENZER: &[(&str, &str, ArbAkt)] = &[
    ("p4_arbiter_emergency_keeps_fixed", "feste Grenze 6000 W", ArbAkt::Set("fixed", Some(6000.0))),
    ("p4_arbiter_emergency_keeps_fixed", "DV-Teilvorgabe 3000 W", ArbAkt::Set("dv", Some(3000.0))),
    ("p4_arbiter_emergency_keeps_fixed", "DV-Teilvorgabe 2000 W im Not-Halt", ArbAkt::Set("dv", Some(2000.0))),
    ("p4_arbiter_emergency_keeps_fixed", "Nachprüfen im Not-Halt", ArbAkt::Reapply),
    ("p4_arbiter_emergency_keeps_fixed", "DV-Teilvorgabe 2500 W", ArbAkt::Set("dv", Some(2500.0))),
    ("p4_arbiter_emergency_keeps_fixed", "DV-Teilvorgabe aufgehoben", ArbAkt::Set("dv", None)),
    ("p4_arbiter_emergency_restores", "DV-Teilvorgabe 3000 W", ArbAkt::Set("dv", Some(3000.0))),
];

fn mit_begrenzer(fall: &str) -> bool {
    BEGRENZER.iter().any(|(f, ..)| *f == fall)
}

/// Umgebung der festen Einspeisegrenze ohne eigene Grenze (der Begrenzer ist hier das Prüfobjekt, `CapHooks` braucht
/// eine `FeedInCap`): Konfig des Kerns, Modbus, kein Zähler.
struct KeinCapEnv(dvhub_core::ConfigHandle);
impl dvhub_watch::feed_in_cap::FeedInCapEnv for KeinCapEnv {
    fn config(&self) -> Value {
        self.0.effective().to_value()
    }
    fn transport_type(&self) -> Option<String> {
        Some("modbus".into())
    }
    fn grid_export_w(&self) -> Option<f64> {
        None
    }
    fn meter(&self) -> dvhub_watch::feed_in_cap::MeterView {
        dvhub_watch::feed_in_cap::MeterView::default()
    }
    fn set_warning(&self, _id: &str, _msg: Option<String>) {}
    fn push_log(&self, _event: &str, _data: Value, _level: Option<&str>) {}
    fn time_de(&self, _wall_ms: f64) -> String {
        String::new()
    }
}

/// Der echte Begrenzer am Kern wie Node `arbiterOf(r)`: schreibt über `applyDvFeedInLimit`, Not-Halt aus
/// `state.ctrl.discretionaryWritesPaused`; am Not-Halt-Haken des Kerns über `CapHooks` (wie `FeedInCapService`).
fn begrenzer(kern: &Arc<Kern>, clock: &FakeClock) -> Arc<dvhub_watch::feed_in_limit_arbiter::FeedInLimitArbiter> {
    use dvhub_watch::feed_in_limit_arbiter::FeedInLimitArbiter;
    let k = Arc::downgrade(kern);
    let apply: dvhub_watch::feed_in_limit_arbiter::ApplyLimit = Arc::new(move |limit, valid| {
        let k = k.clone();
        Box::pin(async move {
            let k = k.upgrade().ok_or_else(|| "Kern weg".to_string())?;
            k.apply_dv_feed_in_limit_if(limit, valid).await.map_err(|e| dvhub_core::PortError::from(e).into())
        })
    });
    let k = Arc::downgrade(kern);
    let paused: dvhub_watch::feed_in_limit_arbiter::IsPaused =
        Arc::new(move || k.upgrade().is_some_and(|k| k.st.try_lock().is_ok_and(|st| st.ctrl["discretionaryWritesPaused"] == json!(true))));
    let ev = kern.ctx.events.clone();
    let log: dvhub_watch::feed_in_limit_arbiter::PushLog = Arc::new(move |e, d, _| ev.push(e, d, dvhub_core::Severity::Info));
    let arbiter = Arc::new(FeedInLimitArbiter::new(apply, Some(log), Some(paused)));
    let cap = Arc::new(dvhub_watch::feed_in_cap::FeedInCap::new(
        Arc::new(KeinCapEnv(kern.ctx.config.clone())),
        Some(arbiter.clone()),
        Arc::new(clock.clone()),
    ));
    kern.ctx.ports.feed_in_limit.install(Arc::new(dvhub_watch::betrieb::CapHooks { cap, arbiter: arbiter.clone() }));
    arbiter
}

/// EEBUS fehlt im Node-Rig ganz (anders als in `server.js`, wo der Dienst immer besteht).
struct OhneEebus;

#[async_trait]
impl dvhub_core::ports::EebusPort for OhneEebus {
    fn limits(&self) -> dvhub_core::ports::EebusLimits {
        dvhub_core::ports::EebusLimits::default()
    }
    fn devices(&self) -> Vec<dvhub_core::ports::EebusDevice> {
        Vec::new()
    }
    async fn set_device_limit(&self, _ski: &str, _w: Option<f64>) -> dvhub_core::ports::PortResult<()> {
        Ok(())
    }
    async fn emergency_stop(&self) -> Value {
        Value::Null
    }
    fn resume_after_emergency_stop(&self) -> Value {
        Value::Null
    }
}

/// Node `ctx.epexNowNext` der Fälle mit festem Preis (`r.data.ct` von Hand änderbar).
struct Preis(Arc<Mutex<f64>>);
impl dvhub_core::ports::PriceSource for Preis {
    fn slots(&self, f: i64, _t: i64) -> Vec<dvhub_core::ports::PriceSlot> {
        vec![dvhub_core::ports::PriceSlot {
            ts_ms: f - 1,
            end_ts_ms: f + 900_000,
            ct_kwh: *self.0.lock().expect("Sperre"),
            source: "replay".into(),
            estimated: false,
        }]
    }
    fn slot_price(&self, _ts: i64) -> Option<dvhub_core::ports::UserPrice> {
        None
    }
}

// --------------------------------------------------------------------------------------------------------------
// Echtes Tor (`dvhub_gate::Gate`) mit den Richtlinien aus der Konfig des Falls
// --------------------------------------------------------------------------------------------------------------

/// Jede Absicht des Kerns und die Antwort des echten Tors, je Fall.
#[derive(Default)]
struct EchtProtokoll {
    fall: Mutex<String>,
    /// Fall, Absicht, Antwort, Roh-Register-Teil mit Lauf-Zulassung (`None` = Vertragsoperation)
    zeilen: Mutex<Vec<Zeile>>,
    /// Das Tor der laufenden Welt (für den Not-Halt des Prüfstands)
    tor: Mutex<Option<Arc<dyn GatePort>>>,
    /// Je Fall: was `Policies::from_config` nicht annahm (Pfad, Text) und ob der Transport MQTT ist
    faelle: Mutex<BTreeMap<String, FallTor>>,
}

#[derive(Default, Clone)]
struct FallTor {
    entfernt: Vec<(String, String)>,
    mqtt: bool,
}
type EchtLog = Arc<EchtProtokoll>;
type Zeile = (String, GateOp, SubmitResult, Option<(dvhub_core::LegacyWire, dvhub_core::LegacyRun)>);

/// Senke ohne Gerät: jeder Write kommt an (quittiert), Rücklesen nicht unterstützt.
#[derive(Clone, Default)]
struct OkSenke;
impl dvhub_gate::Sink for OkSenke {
    async fn write(&self, _op: &dvhub_gate::WireOp) -> Result<(), dvhub_gate::SinkError> {
        Ok(())
    }
    async fn read_back(&self, _device: &str, _point: &str) -> dvhub_gate::ReadBack {
        dvhub_gate::ReadBack::Unsupported
    }
    /// Roh-Register-Senke am Gerät `inverter` (Node `inverterLegacySink`): FC 6 und FC 16.
    fn legacy_offered(&self, sink: &str, _func: dvhub_gate::LegacyFn) -> bool {
        sink == INVERTER
    }
}

struct Leer;
impl dvhub_gate::EventOut for Leer {
    fn emit(&self, _ev: &dvhub_record::write::WriteEvent) {}
}

/// Das echte Tor, protokolliert.
struct EchtTor {
    gate: Arc<dvhub_gate::Gate<OkSenke, FakeClock>>,
    log: EchtLog,
}

fn echtes_tor(cfg: &Value, clock: &FakeClock, log: &EchtLog) -> Arc<dyn GatePort> {
    // `dvhub-gate` baut für Merkmale, die sein Tor noch nicht schreibt (Sungrow-EMS-Nachbildung, SunSpec-Scan, `identify`,
    // Hersteller-Schreibziele: „M3“), keine Richtlinien. Das beanstandete Feld fällt aus einer Kopie, der Bau wird
    // wiederholt; was entfiel, steht im Protokoll (diese Punkte kennt das Tor dann nicht: `unknown_target`).
    let mut kopie = cfg.clone();
    let mut info = FallTor { mqtt: cfg.pointer("/victron/transport").and_then(Value::as_str) == Some("mqtt"), ..Default::default() };
    let policies = loop {
        match dvhub_gate::Policies::from_config(&dvhub_config::EffectiveConfig::new(kopie.clone())) {
            Ok(p) => break p,
            Err(e) if info.entfernt.len() < 64 && pfad_weg(&mut kopie, &e.path) => info.entfernt.push((e.path.clone(), e.msg.clone())),
            Err(e) => panic!("Richtlinien aus der Konfig: {}: {}", e.path, e.msg),
        }
    };
    let fall = log.fall.lock().expect("Sperre").clone();
    log.faelle.lock().expect("Sperre").insert(fall, info);
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: [
            dvhub_gate::TargetClass::Display,
            dvhub_gate::TargetClass::Heater,
            dvhub_gate::TargetClass::Devices,
            dvhub_gate::TargetClass::Wallbox,
            dvhub_gate::TargetClass::BatteryGrid,
            dvhub_gate::TargetClass::DvCurtail,
            dvhub_gate::TargetClass::P14a,
        ]
        .into_iter()
        .collect(),
        state_path: None,
        config_rev: Some("sha256:replay".into()),
        license_pro: true,
    };
    let gate = Arc::new(dvhub_gate::Gate::new(OkSenke, clock.clone(), Arc::new(Leer), settings, policies));
    let t: Arc<dyn GatePort> = Arc::new(EchtTor { gate, log: log.clone() });
    *log.tor.lock().expect("Sperre") = Some(t.clone());
    t
}

const INVERTER: &str = "inverter";

/// Feld `a.b.c` aus einem JSON-Objekt entfernen; `false`, wenn es nicht da war.
fn pfad_weg(v: &mut Value, pfad: &str) -> bool {
    let teile: Vec<&str> = pfad.split('.').collect();
    let Some((letztes, davor)) = teile.split_last() else { return false };
    let mut cur = v;
    for t in davor {
        match cur.get_mut(*t) {
            Some(n) => cur = n,
            None => return false,
        }
    }
    cur.as_object_mut().is_some_and(|o| o.remove(*letztes).is_some())
}

#[async_trait]
impl GatePort for EchtTor {
    async fn submit(&self, op: GateOp) -> SubmitResult {
        let r = GatePort::submit(&*self.gate, op.clone()).await;
        let fall = self.log.fall.lock().expect("Sperre").clone();
        self.log.zeilen.lock().expect("Sperre").push((fall, op, r.clone(), None));
        r
    }
    fn admit_legacy_run(&self, device: &str, in_halt: Option<&str>) -> dvhub_core::LegacyRun {
        GatePort::admit_legacy_run(&*self.gate, device, in_halt)
    }
    fn set_release(&self, device: &str, state: dvhub_gate::ReleaseState) -> dvhub_gate::ReleaseChange {
        GatePort::set_release(&*self.gate, device, state)
    }
    async fn submit_legacy(&self, op: GateOp, wire: dvhub_core::LegacyWire, run: Option<&dvhub_core::LegacyRun>) -> SubmitResult {
        let r = GatePort::submit_legacy(&*self.gate, op.clone(), wire.clone(), run).await;
        let fall = self.log.fall.lock().expect("Sperre").clone();
        let lauf = run.cloned().unwrap_or(dvhub_core::LegacyRun {
            device: String::new(),
            halted: false,
            unknown: false,
            in_halt: None,
            serial: 0,
        });
        self.log.zeilen.lock().expect("Sperre").push((fall, op, r.clone(), Some((wire, lauf))));
        r
    }
    fn is_halted(&self) -> bool {
        GatePort::is_halted(&*self.gate)
    }
    fn is_read_only(&self) -> bool {
        GatePort::is_read_only(&*self.gate)
    }
    fn force_read_only(&self) {
        GatePort::force_read_only(&*self.gate);
    }
    async fn halt_info(&self) -> Option<HaltInfo> {
        GatePort::halt_info(&*self.gate).await
    }
    async fn alarms(&self) -> Vec<String> {
        GatePort::alarms(&*self.gate).await
    }
    async fn enter_halt(&self, by: &str, tick: Tick) -> HaltReport {
        GatePort::enter_halt(&*self.gate, by, tick).await
    }
    async fn resume(&self, by: &str) -> bool {
        GatePort::resume(&*self.gate, by).await
    }
}

// --------------------------------------------------------------------------------------------------------------
// Ein Fall
// --------------------------------------------------------------------------------------------------------------

struct Welt {
    kern: Arc<Kern>,
    victron: dvhub_core::SliceWriter,
    meter: dvhub_core::SliceWriter,
    /// Echter Begrenzer (nur Fälle aus [`BEGRENZER`])
    arbiter: Option<Arc<dvhub_watch::feed_in_limit_arbiter::FeedInLimitArbiter>>,
}

#[allow(clippy::too_many_arguments)]
async fn welt(
    dir: &Path,
    cfg: &Value,
    start: &Value,
    clock: &FakeClock,
    tor: &Arc<Tor>,
    echt: Option<&EchtLog>,
    leser: &Arc<Lesungen>,
    haken: &Arc<Mutex<Box_>>,
    preis: &Arc<Mutex<f64>>,
    mit_arb: bool,
) -> Welt {
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg.clone();
    let mut ctx = Ctx::for_tests(lc, Arc::new(clock.clone()), dvhub_core::paths::Paths::for_tests(dir));
    ctx.gate = match echt {
        None => tor.clone(),
        Some(log) => echtes_tor(cfg, clock, log),
    };
    let victron = ctx.state.writer(Slice::Victron).expect("Victron");
    let meter = ctx.state.writer(Slice::Meter).expect("Zähler");
    // Die echten `dvhub-grid`-Teile (Peak-Shaving-Deckel, Entladetakt) vor dem Kern-Start.
    let _p04 = dvhub_grid::services(&ctx);
    let kern = dvhub_kern::service::boot(&ctx).await;
    // Node-Rig ohne `ctx.eebus` (`ctx.eebus?.emergencyStop?.()` → null, Wiederaufnahme ohne Schlüssel).
    kern.ctx.ports.eebus.install(Arc::new(OhneEebus));
    kern.set_reader(leser.clone());
    // Der Entladetakt liest 2720/2704 über den Port: dieselbe Aufzeichnung.
    kern.ctx.ports.register_read.install(Arc::new(PortLeser(leser.clone())));
    kern.set_hooks(Arc::new(Haken(haken.clone(), kern.ctx.ports.clone())));
    let arbiter = mit_arb.then(|| begrenzer(&kern, clock));
    if start["epex"]["current"]["ct_kwh"].is_number() {
        kern.ctx.ports.prices.install(Arc::new(Preis(preis.clone())));
    }
    {
        let mut st = kern.st.lock().await;
        // Node-Rig `baseState()`: Laufzeit-Zeitplan leer (server.js füllt `schedule.config` erst beim Start, der Rig nicht).
        st.schedule["config"] = start["schedule"]["config"].as_object().map_or(json!({}), |c| Value::Object(c.clone()));
        st.schedule["rules"] = start["schedule"]["rules"].as_array().map_or(json!([]), |r| Value::Array(r.clone()));
        if let (Some(c), Some(init)) = (st.ctrl.as_object_mut(), start["ctrl"].as_object()) {
            for (k, v) in init {
                c.insert(k.clone(), v.clone());
            }
        }
    }
    Welt { kern, victron, meter, arbiter }
}

/// Einen Schritt des Szenarios am Begrenzer ausführen (Node `await arb.set(…)` / `arb.reapply()`).
async fn arb_schritt(w: &Welt, a: ArbAkt) {
    let arb = w.arbiter.as_ref().expect("Begrenzer");
    let _ = match a {
        ArbAkt::Set(q, v) => arb.set(q, v).await,
        ArbAkt::Reapply => arb.reapply().await,
    };
}

/// Von Hand geänderter Victron-Zustand: Felder, Gerät, frische und veraltete Feld-Stempel.
#[derive(Default)]
struct Hand_ {
    felder: serde_json::Map<String, Value>,
    geraet: Option<Value>,
    frisch: std::collections::HashSet<String>,
    alt: std::collections::HashSet<String>,
}

fn live(w: &Welt, start: &Value, h: &Hand_, live: &Value, ts: i64, zaehler_alt: bool) {
    let mut v = start["victron"].clone();
    if let Some(g) = &h.geraet {
        v["device"] = g.clone();
    }
    if let Some(m) = v.as_object_mut() {
        for (k, x) in h.felder.iter().chain(live["victron"].as_object().into_iter().flatten()) {
            m.insert(k.clone(), x.clone());
        }
    }
    let mut stamps = json!({"soc": ts});
    for k in ["selfConsumptionW", "pvPowerW"] {
        if live["victron"].get(k).is_some() {
            stamps[k] = json!(ts);
        }
    }
    for k in &h.frisch {
        stamps[k.as_str()] = json!(ts);
    }
    for k in &h.alt {
        stamps[k.as_str()] = json!(ts - 600_000);
    }
    v["fieldUpdatedAt"] = stamps;
    v["errors"] = json!({});
    w.victron.set(v);
    let mut m = json!({"ok": true, "updatedAt": if zaehler_alt { ts - 20_000 } else { ts }, "grid_total_w": 0});
    if let Some(sm) = start["meter"].as_object() {
        for (k, x) in sm {
            m[k] = x.clone();
        }
    }
    if let Some(l) = live["meter"].as_object() {
        for (k, x) in l {
            m[k] = x.clone();
        }
    }
    w.meter.set(m);
}

fn dv_state(c: &Value) -> Value {
    json!({
        "dv": c.get("dvControl").cloned().unwrap_or(Value::Null),
        "lastFeedIn": c.get("_lastDvFeedIn").cloned().unwrap_or(Value::Null),
        "partial": c.get("_dvPartialBlock").cloned().unwrap_or(Value::Null),
    })
}

fn cap_of(st: Option<&Value>) -> Value {
    let pct = st.and_then(|s| s.get("limitPct")).filter(|v| !v.is_null()).and_then(Value::as_f64);
    json!({"cap": st.and_then(|s| s.get("capActive")) == Some(&Value::Bool(true)),
        "pct": pct.map_or(Value::Null, |p| dvhub_config::js::num(dvhub_types::js::round_fixed(p, 4)))})
}

#[derive(Debug, Default)]
struct Ergebnis {
    ops: bool,
    steps: bool,
    files: bool,
    detail: Vec<String>,
}

fn op_view(o: &GateOp) -> Value {
    let v = match &o.value {
        EngValue::Number(x) => dvhub_config::js::num(*x),
        EngValue::Bool(b) => json!(b),
        EngValue::Text(t) => json!(t),
    };
    json!([o.point, v, o.source, o.kind, o.action, o.step])
}

fn erwartet_view(e: &Value) -> Value {
    json!([e["point"], e["value"]["eng"], e["cause"]["source"], e["kind"], e["action"], e["step"]])
}

#[allow(clippy::too_many_lines)]
async fn fall(teil: &str, name_case: &str, start: &Value, echt: Option<&EchtLog>) -> Ergebnis {
    let name = name_case;
    let base = korpus().join(teil);
    let input = std::fs::read_to_string(base.join(format!("{name}.input.ndjson"))).expect("Eingabe");
    let erw: Value =
        serde_json::from_str(&std::fs::read_to_string(base.join(format!("{name}.erwartet.json"))).expect("erwartet")).expect("JSON");
    let events: Vec<Value> = input.lines().map(|l| serde_json::from_str(l).expect("Zeile")).collect();
    // Eigener Ordner je Lauf: die Tests laufen parallel über dieselben Fälle (Korpus- und Tor-Lauf).
    let art = match echt {
        Some(_) => "tor",
        None => teil,
    };
    let dir = std::env::temp_dir().join(format!("dvhub-replay-{art}-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    for (f, c) in start["files"].as_object().into_iter().flatten() {
        std::fs::write(dir.join(f), c.to_string()).expect("Datei");
    }
    let t0 = events.first().and_then(|e| e["ts_ms"].as_i64()).unwrap_or(0);
    let clock = FakeClock::new(t0);
    let tor = Arc::new(Tor { spur: Spur::default(), antworten: Mutex::new(erw["events"].as_array().cloned().unwrap_or_default().into()) });
    let leser = Arc::new(Lesungen {
        regs: Mutex::default(),
        mqtt: start["transport"] == "mqtt-stub",
        echo: Mutex::new(EchoArt::Keins),
        tor: tor.clone(),
    });
    let mut cfg = json!({});
    let mut w: Option<Welt> = None;
    let mut steps: Vec<(String, Value)> = Vec::new();
    let mut pending_label: Option<String> = None;
    let mut last_ts = t0;
    let haken = Arc::new(Mutex::new(Box_ {
        grenze: start["data"]["limitW"].as_f64(),
        decke: start["gridConnection"]["ceilingW"].as_f64(),
        boden: start["gridConnection"]["floorW"].as_f64(),
    }));
    let preis = Arc::new(Mutex::new(start["epex"]["current"]["ct_kwh"].as_f64().unwrap_or(0.0)));
    let mut hand = Hand_ {
        alt: start["staleFields"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
        ..Hand_::default()
    };
    // Not-Halt mitten in einem Aufruf (Node: `r.onWrite(… r.halt())`, Lesung/Write im laufenden Aufruf): der Rust-Kern
    // serialisiert Not-Halt und Aufruf über seine Sperre – der Halt greift nach dem Aufruf (Abweichung P02-20).
    let mitten: Vec<bool> = events
        .iter()
        .enumerate()
        .map(|(i, e)| {
            if e["source"] != "control" || e["data"]["via"] != "rig.halt" {
                return false;
            }
            let ist = |x: &Value| x["kind"] == "event";
            let vor = events[..i].iter().rev().find(|x| ist(x));
            let nach = events[i + 1..].iter().find(|x| ist(x));
            vor.is_some_and(|v| v["source"] == "test") && nach.is_some_and(|n| n["source"] == "node-fn")
        })
        .collect();
    let mut halt_danach = false;
    let arb_fall = mit_begrenzer(name_case);
    // Schritt am Begrenzer, der noch aussteht: läuft beim nächsten Aufruf `applyDvFeedInLimit` (dessen Ergebnis er
    // ist) oder – schreibt er nichts (Not-Halt) – vor dem nächsten anderen Ereignis.
    let mut arb_offen: Option<ArbAkt> = None;
    let mut verify_faellig = false;
    let mut ctl_res: Option<Value> = None;
    for (idx, e) in events.iter().enumerate() {
        let ts = e["ts_ms"].as_i64().unwrap_or(last_ts);
        if ts > last_ts {
            clock.advance(ts - last_ts);
            last_ts = ts;
            verify_faellig = true;
        }
        // Node-Zeitgeber (Rücklese-Prüfung) laufen beim Vorstellen der Uhr; im Kern der 1-s-Takt. Erst vor dem
        // nächsten Ereignis, damit die Lesungen desselben Zeitpunkts schon eingereiht sind.
        if verify_faellig
            && e["kind"] == "event"
            && let Some(wl) = &w
        {
            verify_faellig = false;
            wl.kern.run_due_write_verifies().await;
        }
        match e["kind"].as_str().unwrap_or("") {
            "state_file" => {
                let n = e["name"].as_str().unwrap_or("x");
                if e["content"].is_null() {
                    let _ = std::fs::remove_file(dir.join(n));
                } else {
                    std::fs::write(dir.join(n), e["content"].to_string()).expect("Datei");
                }
            }
            "config_rev" => {
                cfg = e["redacted"].clone();
                if let Some(w) = &w {
                    let mut lc = (*w.kern.ctx.config.current()).clone();
                    lc.effective_config = cfg.clone();
                    w.kern.ctx.config.publish(lc);
                }
            }
            "modbus_read" => {
                let k = (
                    e["fc"].as_u64().unwrap_or(3) as u8,
                    e["address"].as_u64().unwrap_or(0) as u16,
                    e["quantity"].as_u64().unwrap_or(1) as u16,
                );
                let r = match e.get("error").and_then(Value::as_str) {
                    Some(er) => Err(er.to_owned()),
                    None => {
                        Ok(e["words"].as_array().map(|a| a.iter().map(|x| x.as_u64().unwrap_or(0) as u16).collect()).unwrap_or_default())
                    }
                };
                leser.regs.lock().expect("Sperre").entry(k).or_default().push_back(r);
            }
            "event" => {
                if w.is_none() {
                    w = Some(welt(&dir, &cfg, start, &clock, &tor, echt, &leser, &haken, &preis, arb_fall).await);
                }
                let wl = w.as_ref().expect("Welt");
                let name = e["name"].as_str().unwrap_or("");
                let data = &e["data"];
                if !(e["source"] == "node-fn" && name == "applyDvFeedInLimit")
                    && let Some(a) = arb_offen.take()
                {
                    arb_schritt(wl, a).await;
                }
                match (e["source"].as_str().unwrap_or(""), name) {
                    ("test", "step") => {
                        pending_label = data["label"].as_str().map(str::to_owned);
                        arb_offen =
                            BEGRENZER.iter().find(|(f, l, _)| *f == name_case && Some(*l) == pending_label.as_deref()).map(|(.., a)| *a);
                        continue;
                    }
                    ("control", "process_restart") => {
                        let old = w.take().expect("Welt");
                        drop(old);
                        w = Some(welt(&dir, &cfg, start, &clock, &tor, echt, &leser, &haken, &preis, arb_fall).await);
                        continue;
                    }
                    ("control", "emergency_stop") if mitten[idx] => {
                        halt_danach = true;
                        continue;
                    }
                    ("control", "emergency_stop") => {
                        if data["via"] == "rig.halt" {
                            {
                                let mut st = wl.kern.st.lock().await;
                                st.ctrl["discretionaryWritesPaused"] = json!(true);
                                st.ctrl["pausedAt"] = json!(ts);
                            }
                            // Node-Prüfstand: das Bestandstor liest dieselbe Marke; das echte Rust-Tor hat eine eigene.
                            if let Some(t) = echt.and_then(|l| l.tor.lock().expect("Sperre").clone()) {
                                let _ = t.enter_halt("rig", Tick { loop_: Loop::Event, seq: 0 }).await;
                            }
                        } else {
                            let r = wl.kern.set_emergency_stop(true, &Actor::default()).await;
                            ctl_res = Some(gespeichert(mit_status(r), &wl.kern));
                        }
                    }
                    ("control", "resume") => {
                        if data["via"] == "rig.resume" {
                            {
                                let mut st = wl.kern.st.lock().await;
                                st.ctrl["discretionaryWritesPaused"] = json!(false);
                                st.ctrl["pausedAt"] = json!(0);
                            }
                            if let Some(t) = echt.and_then(|l| l.tor.lock().expect("Sperre").clone()) {
                                let _ = t.resume("rig").await;
                            }
                        } else {
                            let r = wl.kern.set_emergency_stop(false, &Actor::default()).await;
                            ctl_res = Some(gespeichert(mit_status(r), &wl.kern));
                        }
                    }
                    ("node-fn", f) => {
                        let mut zaehler_alt = false;
                        for (fall, label, h) in HAND {
                            if *fall != name_case || pending_label.as_deref() != Some(*label) {
                                continue;
                            }
                            match h {
                                Hand::Ctrl(k, v) => {
                                    wl.kern.st.lock().await.ctrl[*k] = serde_json::from_str(v).expect("JSON");
                                }
                                Hand::ZaehlerAlt => zaehler_alt = true,
                                Hand::GrenzeWeg => haken.lock().expect("Sperre").grenze = None,
                                Hand::Decke(x) => haken.lock().expect("Sperre").decke = *x,
                                Hand::Boden(x) => haken.lock().expect("Sperre").boden = *x,
                                Hand::Preis(x) => *preis.lock().expect("Sperre") = *x,
                                Hand::Echo(x) => *leser.echo.lock().expect("Sperre") = *x,
                                Hand::Geraet(m) => {
                                    let mut d = start["victron"]["device"].clone();
                                    for (k, x) in serde_json::from_str::<Value>(m).expect("JSON").as_object().into_iter().flatten() {
                                        d[k] = x.clone();
                                    }
                                    hand.geraet = Some(d);
                                }
                                Hand::Victron(m, frisch) => {
                                    for (k, x) in serde_json::from_str::<Value>(m).expect("JSON").as_object().into_iter().flatten() {
                                        hand.felder.insert(k.clone(), x.clone());
                                    }
                                    for f in *frisch {
                                        hand.alt.remove(*f);
                                        hand.frisch.insert((*f).to_owned());
                                    }
                                }
                                Hand::Regeln(r) => {
                                    wl.kern.st.lock().await.schedule["rules"] = serde_json::from_str(r).expect("JSON");
                                }
                                Hand::Standard(k, v) => {
                                    wl.kern.st.lock().await.schedule["config"][*k] = serde_json::from_str(v).expect("JSON");
                                }
                            }
                        }
                        live(wl, start, &hand, &data["live"], ts, zaehler_alt);
                        let a = &data["args"];
                        let mut res = Value::Null;
                        match f {
                            "applyDvVictronControl" => {
                                let cfgv = wl.kern.ctx.config.effective();
                                let mut st = wl.kern.st.lock().await;
                                let explicit = a[1]["explicit"] == json!(true);
                                let reason = a[1]["reason"].as_str();
                                wl.kern.apply_dv_victron_control(&mut st, &cfgv, a[0] == json!(true), explicit, reason).await;
                                wl.kern.publish(&st);
                            }
                            // Node-Aufzeichnung: der Begrenzer ruft `applyDvFeedInLimit` aus `setEmergencyStop` heraus
                            // (vor dem Steuerereignis eingetragen). In Rust fragt der Not-Halt des Kerns den Begrenzer
                            // über `CapHooks`; die Schritt-Marke gehört dem folgenden Not-Halt.
                            "applyDvFeedInLimit" if arb_fall && arbiter_im_halt(&events, idx) => continue,
                            // Ergebnis eines Begrenzer-Schritts: der echte Begrenzer schreibt selbst.
                            "applyDvFeedInLimit" if arb_fall => {
                                let akt = arb_offen.take().unwrap_or_else(|| panic!("{name_case}: Aufruf ohne Begrenzer-Schritt"));
                                arb_schritt(wl, akt).await;
                            }
                            "applyDvFeedInLimit" => {
                                let _ = wl.kern.apply_dv_feed_in_limit(a[0].as_f64()).await;
                            }
                            "zeroFeedInTick" => wl.kern.zero_feed_in_tick().await,
                            "feedInCapTick" => wl.kern.feed_in_cap_tick().await,
                            "evaluateSchedule" => wl.kern.evaluate_schedule().await,
                            "applyControlTarget" => {
                                let mut st = wl.kern.st.lock().await;
                                res = wl
                                    .kern
                                    .apply_control_target(
                                        &mut st,
                                        a[0].as_str().unwrap_or(""),
                                        a[1].as_f64().unwrap_or(f64::NAN),
                                        a[2].as_str().unwrap_or(""),
                                        &Origin::default(),
                                    )
                                    .await;
                                wl.kern.publish(&st);
                            }
                            other => panic!("{name}: unbekannter Aufruf {other}"),
                        }
                        if std::mem::take(&mut halt_danach) {
                            {
                                let mut st = wl.kern.st.lock().await;
                                st.ctrl["discretionaryWritesPaused"] = json!(true);
                                st.ctrl["pausedAt"] = json!(ts);
                            }
                            if let Some(t) = echt.and_then(|l| l.tor.lock().expect("Sperre").clone()) {
                                let _ = t.enter_halt("rig", Tick { loop_: Loop::Event, seq: 0 }).await;
                            }
                        }
                        if let Some(label) = pending_label.take() {
                            let (c, sched) = {
                                let st = wl.kern.st.lock().await;
                                (st.ctrl.clone(), st.schedule.clone())
                            };
                            let want = erw["steps"]
                                .as_array()
                                .and_then(|s| s.iter().find(|s| s["step"] == json!(label)))
                                .map(|s| s["value"].clone());
                            let got = match want.as_ref() {
                                Some(v) if v.get("cap").is_some() => cap_of(c.get(if f == "feedInCapTick" { "_fic" } else { "_zfi" })),
                                Some(v) if v.get("saved").is_some() && v.get("dv").is_none() => {
                                    json!({"saved": c.get("_dvSeqSaved").and_then(|s| s.get("dvFeedInLimitW")).cloned().unwrap_or(Value::Null)})
                                }
                                Some(v) if v.get("res").is_some() => {
                                    let mut d = dv_state(&c);
                                    d["res"] = res.clone();
                                    d
                                }
                                // Schritt ohne Rückgabe (Node: Aufruf über den Schiedsrichter `arb.set`)
                                Some(Value::Null) => Value::Null,
                                Some(v) if v.get("active").is_some() => {
                                    json!({"active": sched["active"].get("gridSetpointW").cloned().unwrap_or(Value::Null)})
                                }
                                _ if teil == "ct" => res.clone(),
                                _ => dv_state(&c),
                            };
                            steps.push((label, got));
                        }
                        continue;
                    }
                    _ => {}
                }
                if let Some(label) = pending_label.take() {
                    let c = wl.kern.st.lock().await.ctrl.clone();
                    steps.push((label, ctl_res.take().unwrap_or_else(|| dv_state(&c))));
                }
            }
            _ => {}
        }
    }
    if let (Some(a), Some(wl)) = (arb_offen.take(), &w) {
        arb_schritt(wl, a).await;
    }
    // Vergleich
    let mut r = Ergebnis::default();
    let got: Vec<Value> = tor.spur.ops.lock().expect("Sperre").iter().map(op_view).collect();
    let want: Vec<Value> = erw["events"].as_array().map(|a| a.iter().map(erwartet_view).collect()).unwrap_or_default();
    r.ops = got == want;
    if !r.ops {
        r.detail.push(format!("ops Rust {}\n      Node {}", Value::Array(got), Value::Array(want)));
    }
    // Gleiche Bezeichnungen kommen mehrfach vor: k-tes Vorkommen gegen k-tes Vorkommen.
    let mut want_steps: BTreeMap<String, VecDeque<Value>> = BTreeMap::new();
    for st in erw["steps"].as_array().into_iter().flatten() {
        want_steps.entry(st["step"].as_str().unwrap_or("").to_owned()).or_default().push_back(st["value"].clone());
    }
    let mut gesehen: HashMap<String, usize> = HashMap::new();
    r.steps = true;
    for (label, got) in &steps {
        let k = gesehen.entry(label.clone()).or_default();
        let want = want_steps.get(label).and_then(|v| v.get(*k));
        *k += 1;
        if NICHT_VERGLICHEN.iter().any(|(l, _)| label.starts_with(l)) {
            continue;
        }
        match want {
            Some(w) if steps_equal(w, got) => {}
            Some(w) => {
                r.steps = false;
                r.detail.push(format!("Schritt „{label}“: Rust {got}\n      Node {w}"));
            }
            None => {}
        }
    }
    let read =
        |f: &str| std::fs::read_to_string(dir.join(f)).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    let files = json!({"saved": norm_saved(read("dv_seq_saved.json")), "writeday": read("dv_seq_writeday.json")});
    let want_files = json!({"saved": norm_saved(erw["files"]["saved"].clone()), "writeday": erw["files"]["writeday"].clone()});
    r.files = files == want_files;
    if !r.files {
        r.detail.push(format!("Dateien Rust {files}\n      Node {want_files}"));
    }
    let _ = std::fs::remove_dir_all(&dir);
    r
}

/// Folgt auf diesen Aufruf (nächstes Ereignis) ein `setEmergencyStop(true)`, war es der Schiedsrichter im Not-Halt.
/// Nur direkt nach einer Schritt-Marke: ein eingereihter Aufruf mit Prüfstand-Halt davor (`p4_arbiter_queued_before_halt`)
/// ist ein gewöhnlicher Aufruf.
fn arbiter_im_halt(events: &[Value], idx: usize) -> bool {
    let ist = |x: &&Value| x["kind"] == "event";
    let vor = events[..idx].iter().rev().find(ist).is_some_and(|v| v["source"] == "test");
    vor && events[idx + 1..]
        .iter()
        .find(ist)
        .is_some_and(|n| n["source"] == "control" && n["name"] == "emergency_stop" && n["data"]["via"] == "setEmergencyStop")
}

/// Node `setEmergencyStop` gibt den HTTP-Status im Ergebnis mit (`status: 200`), Rust als eigenes Feld.
/// `persisted: null` heißt „noch nicht bestätigt“: DVhub antwortet nach 50 ms und schreibt weiter. Node schreibt vor der
/// Antwort; verglichen wird deshalb der Ausgang des Schreibens.
fn gespeichert(mut body: Value, kern: &dvhub_kern::regeltakt::Kern) -> Value {
    if body.get("persisted") == Some(&Value::Null) {
        let file = kern.ctx.paths.state_file("control_state.json");
        body["persisted"] = json!(dvhub_core::durable::outcome(&file, std::time::Duration::from_secs(60)).is_ok());
    }
    body
}

fn mit_status((status, mut body): (u16, Value)) -> Value {
    body["status"] = json!(status);
    // Eigenes Feld von 1.1 (Rücknahme je Gerät), Node kennt es nicht.
    if body["release"]["open"] == false {
        body.as_object_mut().expect("Objekt").remove("release");
    }
    body
}

/// Leere Sicherung `{}` und fehlende Datei sind gleichwertig (Node schreibt `{}` nach dem Zurückstellen).
fn norm_saved(v: Value) -> Value {
    if v.as_object().is_some_and(serde_json::Map::is_empty) { Value::Null } else { v }
}

/// `at` (Wanduhr) und Zahlen in ganzer/gebrochener Schreibweise gleich behandeln.
fn steps_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| steps_equal(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(v, w)| steps_equal(v, w)),
        _ => a == b,
    }
}

async fn korpus_wie_node(teil: &str, start: &str) {
    let index: Value = serde_json::from_str(&std::fs::read_to_string(korpus().join("INDEX.json")).expect("INDEX")).expect("JSON");
    let start: Value = serde_json::from_str(start).expect("Anfangszustand");
    let bekannt: HashMap<&str, &str> = BEKANNT.iter().copied().collect();
    let mut gleich = 0;
    let mut fehler = Vec::new();
    let mut tabelle = String::new();
    let praefix = format!("{teil}/");
    for f in index["faelle"].as_array().expect("Fälle") {
        let Some(name) = f["fall"].as_str().and_then(|s| s.strip_prefix(praefix.as_str())) else { continue };
        assert!(start.get(name).is_some(), "{name}: kein Anfangszustand – tools/dv-replay-start.mjs neu laufen lassen");
        let r = fall(teil, name, &start[name], None).await;
        let ok = r.ops && r.steps && r.files;
        tabelle.push_str(&format!("{name}\tops={} steps={} files={}\n", r.ops, r.steps, r.files));
        if ok {
            gleich += 1;
            assert!(!bekannt.contains_key(name), "{name}: als Unterschied geführt, ist aber gleich – aus BEKANNT streichen");
        } else if !bekannt.contains_key(name) {
            fehler.push(format!("{name}:\n    {}", r.detail.join("\n    ")));
        }
    }
    println!("{tabelle}gleich: {gleich}");
    assert!(gleich > 0, "keine Fälle gelaufen");
    assert!(fehler.is_empty(), "{} Fälle weichen ab:\n{}", fehler.len(), fehler.join("\n"));
}

/// Ein Lauf über beide Korpora (dv + ct) gegen das echte `dvhub-gate`-Tor mit `Policies::from_config` der Fall-Konfig.
async fn echt_lauf(nur: Option<&str>) -> EchtLog {
    let index: Value = serde_json::from_str(&std::fs::read_to_string(korpus().join("INDEX.json")).expect("INDEX")).expect("JSON");
    let starts = [
        ("dv", serde_json::from_str::<Value>(include_str!("data/dv-replay-start.json")).expect("dv")),
        ("ct", serde_json::from_str::<Value>(include_str!("data/ct-replay-start.json")).expect("ct")),
    ];
    let log: EchtLog = Arc::new(EchtProtokoll::default());
    for (teil, start) in &starts {
        let praefix = format!("{teil}/");
        for f in index["faelle"].as_array().expect("Fälle") {
            let Some(name) = f["fall"].as_str().and_then(|s| s.strip_prefix(praefix.as_str())) else { continue };
            if nur.is_some_and(|n| n != name) {
                continue;
            }
            name.clone_into(&mut log.fall.lock().expect("Sperre"));
            let _ = fall(teil, name, &start[name], Some(&log)).await;
        }
    }
    log
}

/// Tor-Annahme: jede Schreibabsicht des Kerns aus allen 94 Fällen geht durchs echte `dvhub-gate`-Tor (`dvhub_gate::Gate`,
/// Richtlinien aus `Policies::from_config`, Senke ohne Gerät), ohne Lease-Stellvertreter. Der Kern schreibt wie Node
/// über den Roh-Register-Weg (`admit_legacy_run` je Lauf, `submit_legacy` ohne Lease, im Not-Halt nach der Regel des
/// Laufs). Gewollt sind nur: geschrieben, „schon gesetzt“, „nicht von DVhub“, Lese-Modus und Not-Halt (außer einer
/// abgewiesenen Rücknahme).
///
/// Eine Lücke bleibt, nur bei MQTT-Transport: Node schreibt auch dort über den Roh-Register-Weg (`legacy.fn =
/// 'mqttWrite'`), das Rust-Tor kennt nur FC 6/16. Der Kern reicht MQTT deshalb als Vertragsoperation ein; die braucht
/// eine Lease (`lease_missing`), und die eine Freigabe im Not-Halt hat das Tor beim Eintritt schon selbst
/// zurückgenommen (`neutralize_done`). Tritt die Lücke nicht mehr auf, wird der Test rot.
#[tokio::test]
async fn echtes_tor_nimmt_jede_absicht_an() {
    let log = echt_lauf(None).await;
    let zeilen = log.zeilen.lock().expect("Sperre").clone();
    let faelle = log.faelle.lock().expect("Sperre").clone();
    let mut arten: BTreeMap<String, usize> = BTreeMap::new();
    let mut fremd = Vec::new();
    let mut mqtt_luecke = 0usize;
    for (f, op, r, leg) in &zeilen {
        let weg = if leg.is_some() { "legacy" } else { "vertrag" };
        *arten.entry(format!("{}:{:?}:{:?}:{weg}:{:?}", op.point, op.kind, op.action, r.outcome)).or_default() += 1;
        let detail = r.detail.as_deref().unwrap_or("");
        let mqtt = faelle.get(f).is_some_and(|i| i.mqtt);
        if mqtt
            && leg.is_none()
            && matches!((r.outcome, detail), (Outcome::BlockedGate, "lease_missing") | (Outcome::BlockedNothalt, "neutralize_done"))
        {
            mqtt_luecke += 1;
            continue;
        }
        let ok = matches!(
            r.outcome,
            Outcome::Ok | Outcome::SkippedUnchanged | Outcome::SkippedNotOwned | Outcome::BlockedReadonly | Outcome::BlockedNothalt
        ) && !(r.outcome == Outcome::BlockedNothalt && op.action == dvhub_record::write::Action::HaltNeutralize);
        // Node: Adresse 70000 scheitert im Transport nach dem Tor (gewollt, Replay ct/p1_victron_modbus_errors).
        let adresse = r.outcome == Outcome::Error && r.error.as_deref().is_some_and(|e| e.ends_with("Received 70000"));
        if !ok && !adresse {
            fremd.push(format!(
                "{f}: {} {:?}/{:?} = {:?} → {:?} {detail} {:?} ({weg})",
                op.point, op.kind, op.action, op.value, r.outcome, r.error
            ));
        }
        // Weg wie Node: Modbus und MQTT über den Roh-Weg mit einer Zulassung dieses Tors.
        match leg {
            Some((_, lauf)) => {
                assert!(lauf.serial > 0 && lauf.device == "inverter", "{f}: {} ohne gültige Lauf-Zulassung: {lauf:?}", op.point);
            }
            None => panic!("{f}: {} als Vertragsoperation (mqtt={mqtt})", op.point),
        }
    }
    for (k, n) in &arten {
        println!("{n:5}  {k}");
    }
    println!("Absichten: {}; MQTT-Lücke: {mqtt_luecke}", zeilen.len());
    assert!(fremd.is_empty(), "{} Absichten abgewiesen:\n{}", fremd.len(), fremd.join("\n"));
    assert_eq!(mqtt_luecke, 0, "MQTT-Lücke");

    // Alle Absichtsarten des Kerns waren dabei (Aktion × Art), und jeder Punkt der Korpora kam am Tor an.
    let aktionen: std::collections::BTreeSet<String> = zeilen.iter().map(|(_, op, ..)| format!("{:?}/{:?}", op.kind, op.action)).collect();
    for a in [
        "Write/Command",
        "Write/AutoRestore",
        "Write/ProtectiveLimit",
        "Keepalive/Keepalive",
        "Keepalive/ProtectiveLimit",
        "Neutralize/HaltNeutralize",
        "Restore/AutoRestore",
        "Restore/Command",
        "Restore/HaltNeutralize",
        "SequenceStep/Command",
        "SequenceStep/ProtectiveLimit",
    ] {
        assert!(aktionen.contains(a), "Absichtsart {a} kam nicht durchs echte Tor");
    }
    let punkte: std::collections::BTreeSet<&str> = zeilen.iter().map(|(_, op, ..)| op.point.as_str()).collect();
    for p in [
        "gridSetpointW",
        "chargeCurrentA",
        "minSocPct",
        "maxDischargeW",
        "dvFeedInLimitW",
        "feedExcessDcPv",
        "dontFeedExcessAcPv",
        "storCtlMod",
        "outWRte",
        "feedInLimitRatio",
        "feedInLimitEnable",
        "workMode",
        "wMaxLimPct",
        "wMaxLimPctRvrtTms",
    ] {
        assert!(punkte.contains(p), "Punkt {p} kam nicht am echten Tor an");
    }
    // Jeder Punkt nimmt das Tor in jeder Aktionsart an, in der er vorkommt (auch die Hersteller-Punkte ohne Adresse in
    // der Richtlinie, die nur der Roh-Register-Weg schreibt), und die Rücknahmen im Not-Halt gehen durch.
    for (p, a) in [
        ("gridSetpointW", "Write/Command"),
        ("gridSetpointW", "Keepalive/Keepalive"),
        ("gridSetpointW", "Write/ProtectiveLimit"),
        ("chargeCurrentA", "Write/Command"),
        ("minSocPct", "Write/Command"),
        ("maxDischargeW", "Write/Command"),
        ("maxDischargeW", "Neutralize/HaltNeutralize"),
        ("dvFeedInLimitW", "SequenceStep/ProtectiveLimit"),
        ("dvFeedInLimitW", "Restore/AutoRestore"),
        ("dvFeedInLimitW", "Restore/HaltNeutralize"),
        ("feedExcessDcPv", "Write/AutoRestore"),
        ("feedExcessDcPv", "Neutralize/HaltNeutralize"),
        ("dontFeedExcessAcPv", "Write/ProtectiveLimit"),
        ("dontFeedExcessAcPv", "Neutralize/HaltNeutralize"),
        ("outWRte", "Write/ProtectiveLimit"),
        ("storCtlMod", "SequenceStep/ProtectiveLimit"),
        ("storCtlMod", "Restore/HaltNeutralize"),
        ("workMode", "SequenceStep/ProtectiveLimit"),
        ("feedInLimitRatio", "SequenceStep/ProtectiveLimit"),
        ("wMaxLimPctRvrtTms", "Write/ProtectiveLimit"),
    ] {
        assert!(
            zeilen.iter().any(|(_, op, r, _)| op.point == p && format!("{:?}/{:?}", op.kind, op.action) == a && r.outcome == Outcome::Ok),
            "{p} {a}: kein Ok vom echten Tor"
        );
    }
}

/// Lauf-Zulassung im Not-Halt: die Rücknahmen des Kerns gehen nur mit der Regel des Laufs durch. Gegenprobe zu
/// [`echtes_tor_nimmt_jede_absicht_an`]: ohne Zulassung weist das Tor sie ab (`neutralize_not_neutral` für die Rücknahme
/// auf den gesicherten Wert, Not-Halt für die Schutzgrenze) – der Weg über `admit_legacy_run` trägt also.
#[tokio::test]
async fn echtes_tor_ohne_lauf_zulassung_weist_ruecknahmen_im_not_halt_ab() {
    let log = echt_lauf(Some("p4_arbiter_emergency_restores")).await;
    let zeilen = log.zeilen.lock().expect("Sperre").clone();
    let (_, op, r, leg) =
        zeilen.iter().find(|(_, op, ..)| op.action == dvhub_record::write::Action::HaltNeutralize).expect("Rücknahme im Not-Halt");
    assert_eq!(r.outcome, Outcome::Ok, "mit Zulassung");
    let (wire, lauf) = leg.clone().expect("Roh-Register-Weg");
    assert_eq!(lauf.in_halt.as_deref(), Some("feed_in_limit_arbiter"));
    let tor = log.tor.lock().expect("Sperre").clone().expect("Tor");
    let ohne = tor.submit_legacy(op.clone(), wire, None).await;
    assert_eq!((ohne.outcome, ohne.detail.as_deref()), (Outcome::BlockedNothalt, Some("neutralize_not_neutral")), "ohne Zulassung");
}

#[tokio::test]
async fn dv_korpus_wie_node() {
    korpus_wie_node("dv", include_str!("data/dv-replay-start.json")).await;
}

#[tokio::test]
async fn ct_korpus_wie_node() {
    korpus_wie_node("ct", include_str!("data/ct-replay-start.json")).await;
}

/// Aufzeichnung auch über `ctx.ports.register_read`.
struct PortLeser(Arc<Lesungen>);
#[async_trait]
impl dvhub_core::ports::RegisterRead for PortLeser {
    async fn read(&self, r: dvhub_core::ports::RegisterReadRequest) -> dvhub_core::ports::PortResult<Vec<u16>> {
        let req = ReadReq {
            fc: r.fc,
            host: Value::Null,
            port: Value::Null,
            unit_id: Value::Null,
            address: r.address,
            quantity: r.quantity,
            timeout_ms: Value::Null,
        };
        self.0.read(req).await.map_err(dvhub_core::ports::PortError::Other)
    }
}

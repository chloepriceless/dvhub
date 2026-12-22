//! Replay-Harness – **Gerüst** (M1, PLAN.md §2.3).
//!
//! `dvhub replay <aufzeichnung>` spielt eine `dvhub.input/1`-Aufzeichnung ab:
//! * **Fake-Uhr** springt von Ereignis zu Ereignis (`ts_ms`);
//! * **Fake-Geräte** antworten mit den aufgezeichneten Modbus-Wörtern/-Fehlern (je Anfrage in
//!   Aufzeichnungsreihenfolge; fehlt eine Antwort, ist das ein Fehler `replay: keine Aufzeichnung`);
//! * `config_rev` (mit Inhalt) baut Leseplan und Tor-Richtlinien, `state_file control_state.json`
//!   setzt den Not-Halt-Zustand, `tick poll` löst einen Poll-Durchlauf aus;
//! * `event control/intent` reicht eine Schreibabsicht ans Tor (bis M3 die Fachlogik sie selbst
//!   erzeugt), `event control/emergency_stop|resume` schaltet den Not-Halt.
//!
//! Ausgabe: die `dvhub.write/2`-Ereignisse des Tors (Modus `replay`) + ein Bericht. Offen (M3/M4):
//! Eval-Takt mit Fachlogik, HTTP-Fakes (Preise/Prognosen), goldene Aufzeichnungen aus Prod.

use dvhub_config::EffectiveConfig;
use dvhub_drivers::plan::build_plan;
use dvhub_drivers::poller::{Poller, RegisterSource};
use dvhub_gate::{Action, EventOut, Gate, GateOp, Policies, ReadBack, ReleaseState, Settings, Sink, SinkError, TargetClass, WireOp};
use dvhub_io::modbus::ReadRequest;
use dvhub_record::input::{InputEvent, InputPayload};
use dvhub_record::write::{EngValue, Impl, Kind, Loop, Mode, Tick, WriteEvent};
use dvhub_types::FakeClock;
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::io::BufRead;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// (Host, Port, Unit, FC, Adresse, Anzahl) – mit Endpunkt, damit zwei Geräte nie Antworten tauschen.
type Key = (String, u16, u8, u8, u16, u16);

/// Fake-Geräte: aufgezeichnete Antworten je (Unit, FC, Adresse, Anzahl) in Reihenfolge.
#[derive(Clone, Default)]
pub struct Recorded {
    answers: Arc<Mutex<BTreeMap<Key, VecDeque<Result<Vec<u16>, String>>>>>,
    pub unanswered: Arc<Mutex<u64>>,
}

impl Recorded {
    pub fn push(&self, k: Key, r: Result<Vec<u16>, String>) {
        self.answers.lock().unwrap_or_else(|e| e.into_inner()).entry(k).or_default().push_back(r);
    }
}

impl RegisterSource for Recorded {
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let k = (req.host.clone(), req.port, req.unit_id, req.fc, req.address, req.quantity);
        let r = self.answers.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&k).and_then(VecDeque::pop_front);
        let r = r.unwrap_or_else(|| {
            *self.unanswered.lock().unwrap_or_else(|e| e.into_inner()) += 1;
            Err(format!("replay: keine Aufzeichnung für {k:?}"))
        });
        async move { r }
    }
}

/// Senke im Replay: schreibt nichts, merkt sich die Draht-Operationen.
#[derive(Clone, Default)]
pub struct ReplaySink(pub Arc<Mutex<Vec<WireOp>>>);

impl Sink for ReplaySink {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(op.clone());
        Ok(())
    }
    async fn read_back(&self, _d: &str, _p: &str) -> ReadBack {
        ReadBack::Unsupported
    }
}

#[derive(Default)]
pub struct Collect(pub Mutex<Vec<WriteEvent>>);
impl EventOut for Collect {
    fn emit(&self, ev: &WriteEvent) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(ev.clone());
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct ReplayReport {
    pub inputs: u64,
    pub modbus_reads: u64,
    pub poll_ticks: u64,
    pub intents: u64,
    pub halts: u64,
    pub write_events: u64,
    pub wire_ops: u64,
    pub unanswered_reads: u64,
    pub last_meter_ok: Option<bool>,
    pub last_grid_total_w: Option<f64>,
    pub skipped_inputs: u64,
}

/// Lückenlose Nummerierung: eine Lücke heißt verlorene Zeilen (z. B. ein fehlender Not-Halt) – das Ergebnis der Wiedergabe
/// wäre dann falsch, also ablehnen (V-DB P2; Schnittstelle: docs/RECORDER-SCHNITTSTELLE.md).
fn check_seq_complete(inputs: &[InputEvent]) -> Result<(), String> {
    for (i, w) in inputs.windows(2).enumerate() {
        if w[1].seq != w[0].seq.wrapping_add(1) {
            return Err(format!(
                "Aufzeichnung unvollständig: seq springt bei Zeile {} (erwartet {}, gefunden {}) – Zeilen fehlen",
                i + 2,
                w[0].seq.wrapping_add(1),
                w[1].seq
            ));
        }
    }
    Ok(())
}

/// Neues Tor mit allen Zielklassen freigegeben und jedem Gerät der Config offen; nach Start-Not-Halt sofort im Halt.
async fn open_gate(
    sink: &ReplaySink,
    clock: &FakeClock,
    out: &Arc<Collect>,
    pol: Policies,
    devices: std::collections::BTreeSet<String>,
    halted_at_start: bool,
) -> Gate<ReplaySink, FakeClock> {
    let all = [
        TargetClass::Display,
        TargetClass::Heater,
        TargetClass::Devices,
        TargetClass::Wallbox,
        TargetClass::BatteryGrid,
        TargetClass::DvCurtail,
        TargetClass::P14a,
    ];
    let settings = Settings {
        implementation: Impl::Rust,
        mode: Mode::Replay,
        read_only: false,
        released: all.into_iter().collect(),
        state_path: None,
        config_rev: None,
        license_pro: true,
    };
    let g = Gate::new(sink.clone(), clock.clone(), out.clone(), settings, pol);
    for d in devices {
        g.set_release(&d, ReleaseState::Open);
    }
    if halted_at_start {
        g.enter_halt("replay:state_file", Tick { loop_: Loop::Event, seq: 0 }).await;
    }
    g
}

/// Absicht aus der Aufzeichnung als Schreibauftrag ans Tor geben (Gerät/Punkt/Quelle mit den Vorgaben der Wiedergabe).
async fn submit_intent(g: &Gate<ReplaySink, FakeClock>, data: &serde_json::Value, seq: u64) {
    let num = data.get("value").and_then(serde_json::Value::as_f64);
    let device = data.get("device").and_then(|v| v.as_str()).unwrap_or("inverter").to_string();
    let point = data.get("point").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let lease = g.lease_for(&device, &point);
    let op = GateOp {
        device,
        point,
        value: num.map(EngValue::Number).unwrap_or(EngValue::Text(String::new())),
        requested: None,
        source: data.get("source").and_then(|v| v.as_str()).unwrap_or("replay").to_string(),
        kind: Kind::Write,
        action: Action::Command,
        lease,
        constraints: Default::default(),
        valid_until_ms: None,
        tick: Tick { loop_: Loop::Eval, seq },
        step: 0,
        rule_id: None,
        confirmed_by: None,
    };
    g.submit(op).await;
}

/// Aufzeichnung abspielen. Gibt Bericht und Ereignisse zurück.
pub async fn replay(inputs: Vec<InputEvent>) -> Result<(ReplayReport, Vec<WriteEvent>), String> {
    check_seq_complete(&inputs)?;
    let mut rep = ReplayReport::default();
    let clock = FakeClock::new(inputs.first().map(|e| e.ts_ms).unwrap_or(0));
    let regs = Recorded::default();
    let sink = ReplaySink::default();
    let out = Arc::new(Collect::default());
    let mut halted_at_start = false;
    let mut poller: Option<Poller<Recorded, FakeClock>> = None;
    let mut gate: Option<Gate<ReplaySink, FakeClock>> = None;
    let mut seq = 0u64;
    // Modbus-Antworten gehören zum Takt, der ihnen folgt: erst einsammeln, beim Tick abspielen.
    for ev in inputs {
        rep.inputs += 1;
        clock.set(ev.ts_ms);
        match ev.payload {
            InputPayload::ConfigRev { redacted: Some(cfg), .. } => {
                let eff = EffectiveConfig::new(cfg);
                let plan = build_plan(&eff).map_err(|e| e.to_string())?;
                let pol = Policies::from_config(&eff).map_err(|e| e.to_string())?;
                poller = Some(Poller::new(plan, regs.clone(), clock.clone()));
                // Neue Config: Tor behalten (Not-Halt, Besitz), nur Richtlinien tauschen.
                // Schreibfreigabe: die Aufzeichnung trägt eine gültige Config (writeSafety liefert P3 später);
                // jedes Gerät der Config ist freigegeben – auch eines, das erst eine spätere Config bringt.
                let devices: std::collections::BTreeSet<String> = pol.keys().into_iter().map(|(d, _)| d).collect();
                if let Some(g) = gate.as_ref() {
                    g.set_policies(pol).await;
                    for d in devices {
                        g.set_release(&d, ReleaseState::Open);
                    }
                    continue;
                }
                gate = Some(open_gate(&sink, &clock, &out, pol, devices, halted_at_start).await);
            }
            InputPayload::StateFile { name, content, error } if name == "control_state.json" => {
                // Wie das Tor beim Start (gleiche Prüfung, fail-closed): fehlt → normal, unlesbar oder
                // strukturell falsch → Not-Halt, pausiert → Not-Halt.
                use dvhub_gate::state_file::{Loaded, from_value};
                halted_at_start = match (error, content) {
                    (Some(_), _) => true,
                    (None, None) => false,
                    (None, Some(c)) => match from_value(&c) {
                        Loaded::Ok(st) => st.discretionary_writes_paused,
                        Loaded::Missing => false,
                        Loaded::Unreadable(_) => true,
                    },
                };
            }
            InputPayload::ModbusRead { host, port, unit_id, fc, address, quantity, words, error, .. } => {
                rep.modbus_reads += 1;
                let r = match (words, error) {
                    (Some(w), None) => Ok(w),
                    (_, Some(e)) => Err(e),
                    (None, None) => Err("replay: Lesung ohne Wörter".into()),
                };
                regs.push((host, port, unit_id, fc, address, quantity), r);
            }
            InputPayload::Tick { loop_: Loop::Poll, .. } => {
                if let Some(p) = poller.as_mut() {
                    p.poll_once().await;
                    p.settle().await;
                    rep.poll_ticks += 1;
                    rep.last_meter_ok = Some(p.meter.ok);
                    rep.last_grid_total_w = p.meter.grid_total_w;
                }
            }
            InputPayload::Event { source, name, data } if source == "control" => {
                let Some(g) = gate.as_ref() else {
                    rep.skipped_inputs += 1;
                    continue;
                };
                seq += 1;
                match name.as_str() {
                    "intent" => {
                        rep.intents += 1;
                        submit_intent(g, &data, seq).await;
                    }
                    "emergency_stop" => {
                        rep.halts += 1;
                        g.enter_halt("replay", Tick { loop_: Loop::Event, seq }).await;
                    }
                    "resume" => {
                        g.resume("replay").await;
                    }
                    _ => rep.skipped_inputs += 1,
                }
            }
            _ => rep.skipped_inputs += 1,
        }
    }
    rep.unanswered_reads = *regs.unanswered.lock().unwrap_or_else(|e| e.into_inner());
    rep.wire_ops = sink.0.lock().unwrap_or_else(|e| e.into_inner()).len() as u64;
    let evs = out.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
    rep.write_events = evs.len() as u64;
    Ok((rep, evs))
}

pub fn read_inputs(path: &Path) -> Result<Vec<InputEvent>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut v = Vec::new();
    for (i, l) in std::io::BufReader::new(f).lines().enumerate() {
        let l = l.map_err(|e| e.to_string())?;
        if !l.trim().is_empty() {
            v.push(dvhub_record::parse_line(&l).map_err(|e| format!("Zeile {}: {e}", i + 1))?);
        }
    }
    Ok(v)
}

/// Datei abspielen, Ereignisse optional als NDJSON schreiben.
pub fn run_file(input: &Path, out: Option<&Path>) -> Result<ReplayReport, String> {
    let inputs = read_inputs(input)?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    let (rep, evs) = rt.block_on(replay(inputs))?;
    if let Some(p) = out {
        let mut s = String::new();
        for e in &evs {
            s.push_str(&dvhub_record::to_line(e).map_err(|e| e.to_string())?);
            s.push('\n');
        }
        std::fs::write(p, s).map_err(|e| e.to_string())?;
    }
    Ok(rep)
}

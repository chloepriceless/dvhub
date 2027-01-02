//! Gemeinsamer Prüfstand der Kern-Tests: Tor-Spur mit Fehlern je Punkt, Register-Leser, Lauf mit Victron- und
//! Zähler-Scheibe.
#![allow(dead_code)]

use async_trait::async_trait;
use dvhub_core::{Ctx, GatePort, Slice};
use dvhub_gate::{GateOp, HaltInfo, HaltReport, SubmitResult};
use dvhub_kern::regeltakt::Kern;
use dvhub_kern::register_io::{ReadReq, RegisterReader};
use dvhub_record::write::{Action, EngValue, Kind, Outcome, Tick};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const NOON: i64 = 1_796_727_600_000;

/// Tor-Spur mit Fehlern je Punkt (`(Text, Modbus-Ausnahme)`).
#[derive(Default)]
pub struct Spur {
    pub ops: Mutex<Vec<GateOp>>,
    pub fail: Mutex<HashMap<String, (String, Option<u8>)>>,
    /// Draht-Teil jedes Roh-Register-Writes (Punkt, Adresse/Wörter/Funktion, Regel der Lauf-Zulassung im Not-Halt).
    pub legacy: Mutex<Vec<(String, dvhub_core::LegacyWire, Option<String>)>>,
    pub halted: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl GatePort for Spur {
    async fn submit(&self, op: GateOp) -> SubmitResult {
        let fail = self.fail.lock().expect("Sperre").get(&op.point).cloned();
        self.ops.lock().expect("Sperre").push(op);
        SubmitResult {
            op_id: "t".into(),
            outcome: if fail.is_some() { Outcome::Error } else { Outcome::Ok },
            delivery: None,
            detail: None,
            blocked_by: None,
            reason: None,
            exception_code: fail.as_ref().and_then(|f| f.1),
            error: fail.map(|f| f.0),
        }
    }
    async fn submit_legacy(&self, op: GateOp, wire: dvhub_core::LegacyWire, run: Option<&dvhub_core::LegacyRun>) -> SubmitResult {
        let in_halt = run.expect("Roh-Register-Write ohne Lauf-Zulassung").in_halt.clone();
        self.legacy.lock().expect("Sperre").push((op.point.clone(), wire, in_halt));
        GatePort::submit(self, op).await
    }
    fn is_halted(&self) -> bool {
        self.halted.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn engage_halt(&self) {
        self.halted.store(true, std::sync::atomic::Ordering::SeqCst);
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
        self.halted.swap(false, std::sync::atomic::Ordering::SeqCst)
    }
}

impl Spur {
    pub fn take(&self) -> Vec<(String, f64, Kind, Action)> {
        self.ops
            .lock()
            .expect("Sperre")
            .drain(..)
            .map(|o| {
                let v = match o.value {
                    EngValue::Number(x) => x,
                    _ => f64::NAN,
                };
                (o.point, v, o.kind, o.action)
            })
            .collect()
    }
}

/// Register am Gerät (Adresse → Wörter) und Lesefehler je Adresse.
#[derive(Default)]
pub struct Leser {
    pub regs: Mutex<HashMap<u16, Vec<u16>>>,
    pub fail: Mutex<HashMap<u16, String>>,
    pub reads: Mutex<Vec<ReadReq>>,
    /// Träges Gerät: so oft noch dieser alte Wert je Adresse.
    pub alt: Mutex<HashMap<u16, (usize, Vec<u16>)>>,
}

#[async_trait]
impl RegisterReader for Leser {
    async fn read(&self, req: ReadReq) -> Result<Vec<u16>, String> {
        self.reads.lock().expect("Sperre").push(req.clone());
        if let Some(e) = self.fail.lock().expect("Sperre").get(&req.address) {
            return Err(e.clone());
        }
        if let Some((n, w)) = self.alt.lock().expect("Sperre").get_mut(&req.address)
            && *n > 0
        {
            *n -= 1;
            return Ok(w.clone());
        }
        self.regs.lock().expect("Sperre").get(&req.address).cloned().ok_or_else(|| "timeout".into())
    }
}

impl Leser {
    pub fn set(&self, a: u16, w: &[u16]) {
        self.regs.lock().expect("Sperre").insert(a, w.to_vec());
    }
}

pub struct Lauf {
    pub kern: Arc<Kern>,
    pub spur: Arc<Spur>,
    pub leser: Arc<Leser>,
    pub clock: FakeClock,
    pub dir: std::path::PathBuf,
    pub victron: dvhub_core::SliceWriter,
    pub meter: dvhub_core::SliceWriter,
}

pub async fn lauf(name: &str, cfg: Value) -> Lauf {
    let dir = std::env::temp_dir().join(format!("dvhub-kern-ein-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    lauf_in(dir, cfg, NOON).await
}

/// Start auf einem vorhandenen Datenordner (Neustart) zur Uhrzeit `start_ms`.
pub async fn lauf_in(dir: std::path::PathBuf, cfg: Value, start_ms: i64) -> Lauf {
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg;
    let clock = FakeClock::new(start_ms);
    let mut ctx = Ctx::for_tests(lc, Arc::new(clock.clone()), dvhub_core::paths::Paths::for_tests(&dir));
    let spur = Arc::new(Spur::default());
    ctx.gate = spur.clone();
    let victron = ctx.state.writer(Slice::Victron).expect("Victron-Schreiber");
    victron.set(json!({"soc": 60, "fieldUpdatedAt": {"soc": NOON}}));
    let meter = ctx.state.writer(Slice::Meter).expect("Zähler-Schreiber");
    let kern = dvhub_kern::service::boot(&ctx).await;
    let leser = Arc::new(Leser::default());
    kern.set_reader(leser.clone());
    Lauf { kern, spur, leser, clock, dir, victron, meter }
}

pub fn events(k: &Kern, name: &str) -> Vec<Value> {
    k.ctx.events.recent(1000).into_iter().filter(|e| e.event == name).map(|e| e.details).collect()
}

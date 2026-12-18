//! Prüfstand für das Schreibtor: Fake-Senke (merkt Writes, Rücklesungen steuerbar, kann Writes
//! anhalten oder scheitern lassen), Ereignis-Sammler, Victron-Richtlinien aus dem echten Profil.
#![allow(dead_code)]

use dvhub_config::EffectiveConfig;
use dvhub_gate::{EventOut, Gate, NeutralPolicy, PointPolicy, Policies, ReadBack, Settings, Sink, SinkError, TargetClass, WireOp};
use dvhub_record::write::{EngValue, Impl, Kind, Loop, Mode, TargetKind, Tick, WriteEvent};
use dvhub_types::FakeClock;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub fn num(x: f64) -> EngValue {
    EngValue::Number(x)
}

pub fn tick(seq: u64) -> Tick {
    Tick { loop_: Loop::Event, seq }
}

pub fn intent(device: &str, point: &str, v: f64, source: &str) -> dvhub_gate::GateOp {
    dvhub_gate::GateOp {
        device: device.into(),
        point: point.into(),
        value: num(v),
        requested: None,
        source: source.into(),
        kind: Kind::Write,
        action: dvhub_gate::Action::Command,
        lease: None,
        constraints: Default::default(),
        valid_until_ms: None,
        tick: Tick { loop_: Loop::Eval, seq: 1 },
        step: 0,
        rule_id: None,
        confirmed_by: None,
    }
}

/// Wie die Fachlogik: fehlt die Lease und braucht die Aktion eine, nimmt sie die aktuelle des Ziels.
pub async fn send<S: Sink, C: dvhub_types::Clock>(g: &Gate<S, C>, mut op: dvhub_gate::GateOp) -> dvhub_gate::SubmitResult {
    if op.lease.is_none() && op.action.requires_lease() {
        op.lease = g.lease_for(&op.device, &op.point);
    }
    g.submit(op).await
}

#[derive(Default)]
struct SinkState {
    writes: Vec<WireOp>,
    attempts: usize,
    readback: BTreeMap<(String, String), ReadBack>,
    fail_next: Option<SinkError>,
    hold: bool,
    pending: usize,
    fences: usize,
    generation: u64,
    hold_readback: bool,
    readback_waiting: usize,
    /// Rücklesung nach einem Write auf diesen Punkt (statt den geschriebenen Wert zu übernehmen).
    after_write: BTreeMap<(String, String), ReadBack>,
    /// Writes warten wie in einer Transport-Warteschlange VOR der Generationsprüfung.
    queue: bool,
    queued: usize,
    /// Roh-Register-Weg abgeschaltet (Senke bietet keine Legacy-Funktion an → `no_sink`).
    legacy_off: bool,
}

#[derive(Clone, Default)]
pub struct FakeSink(Arc<Mutex<SinkState>>);

impl FakeSink {
    pub fn writes(&self) -> Vec<WireOp> {
        self.0.lock().expect("lock").writes.clone()
    }
    pub fn attempts(&self) -> usize {
        self.0.lock().expect("lock").attempts
    }
    pub fn set_readback(&self, d: &str, p: &str, r: ReadBack) {
        self.0.lock().expect("lock").readback.insert((d.into(), p.into()), r);
    }
    /// Nach dem nächsten Write auf (Gerät, Punkt) liest das Gerät `r` zurück (z. B. hat es den Wert nicht
    /// übernommen). Ohne diese Angabe übernimmt ein lesbares Gerät den geschriebenen Wert.
    pub fn set_readback_after_write(&self, d: &str, p: &str, r: ReadBack) {
        self.0.lock().expect("lock").after_write.insert((d.into(), p.into()), r);
    }
    /// Transport-Warteschlange nachbilden: Writes warten vor der Generationsprüfung (z. B. hinter einer Lesung).
    pub fn queue_writes(&self, on: bool) {
        self.0.lock().expect("lock").queue = on;
    }
    pub async fn wait_queued(&self, n: usize) {
        for _ in 0..1000 {
            if self.0.lock().expect("lock").queued >= n {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        panic!("kein eingereihter Write");
    }
    pub fn fail_next(&self, e: SinkError) {
        self.0.lock().expect("lock").fail_next = Some(e);
    }
    pub fn hold_readbacks(&self, on: bool) {
        self.0.lock().expect("lock").hold_readback = on;
    }
    pub async fn wait_readback(&self) {
        for _ in 0..1000 {
            if self.0.lock().expect("lock").readback_waiting > 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        panic!("keine wartende Rücklesung");
    }
    pub fn legacy_off(&self, off: bool) {
        self.0.lock().expect("lock").legacy_off = off;
    }
    pub fn fences(&self) -> usize {
        self.0.lock().expect("lock").fences
    }
    pub fn hold_writes(&self, on: bool) {
        self.0.lock().expect("lock").hold = on;
    }
    pub async fn wait_pending(&self, n: usize) {
        for _ in 0..1000 {
            if self.0.lock().expect("lock").pending >= n {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        panic!("kein laufender Write");
    }
}

impl Sink for FakeSink {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        if self.0.lock().expect("lock").queue {
            self.0.lock().expect("lock").queued += 1;
            while self.0.lock().expect("lock").queue {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            self.0.lock().expect("lock").queued -= 1;
        }
        {
            let mut s = self.0.lock().expect("lock");
            // Wie der Transport: geprüft wird direkt vor dem Draht; „hold“ danach = Rahmen ist
            // unterwegs (gesendet, Quittung steht aus) und lässt sich nicht mehr zurückholen.
            if op.generation.is_some_and(|g| g != s.generation) {
                return Err(SinkError::NotSent("fenced".into()));
            }
            s.attempts += 1;
            s.pending += 1;
        }
        loop {
            if !self.0.lock().expect("lock").hold {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let mut s = self.0.lock().expect("lock");
        s.pending -= 1;
        let fail = s.fail_next.take();
        if fail.as_ref().is_some_and(|e| !e.delivery().on_wire() || e.delivery() == dvhub_gate::Delivery::Rejected) {
            return Err(fail.expect("fehler"));
        }
        // Angekommen (quittiert oder Ausgang unbekannt): ein lesbares Gerät übernimmt den Wert.
        s.writes.push(op.clone());
        let k = (op.device.clone(), op.point.clone());
        if let Some(r) = s.after_write.remove(&k) {
            s.readback.insert(k, r);
        } else if matches!(s.readback.get(&k), Some(ReadBack::Value(_))) {
            s.readback.insert(k, ReadBack::Value(op.value.clone()));
        }
        match fail {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
    async fn read_back(&self, device: &str, point: &str) -> ReadBack {
        self.0.lock().expect("lock").readback_waiting += 1;
        while self.0.lock().expect("lock").hold_readback {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let mut s = self.0.lock().expect("lock");
        s.readback_waiting -= 1;
        s.readback.get(&(device.to_string(), point.to_string())).cloned().unwrap_or(ReadBack::Unsupported)
    }
    fn fence(&self) {
        let mut s = self.0.lock().expect("lock");
        s.fences += 1;
        s.generation += 1;
    }
    fn generation(&self) -> Option<u64> {
        Some(self.0.lock().expect("lock").generation)
    }
    fn legacy_offered(&self, _sink: &str, _func: dvhub_gate::LegacyFn) -> bool {
        !self.0.lock().expect("lock").legacy_off
    }
    fn legacy_kind(&self, _sink: &str) -> Option<TargetKind> {
        Some(TargetKind::Modbus)
    }
}

#[derive(Default)]
pub struct Collect(pub Mutex<Vec<WriteEvent>>);
impl EventOut for Collect {
    fn emit(&self, ev: &WriteEvent) {
        // Jede Zeile muss serialisierbar und schema-konform lesbar sein.
        let line = dvhub_record::to_line(ev).expect("ser");
        let back: WriteEvent = dvhub_record::parse_line(&line).expect("de");
        assert_eq!(&back, ev);
        self.0.lock().expect("lock").push(ev.clone());
    }
}

pub struct Harness {
    pub gate: Arc<Gate<FakeSink, FakeClock>>,
    pub sink: FakeSink,
    pub out: Arc<Collect>,
    pub clock: FakeClock,
}

pub fn victron_policies() -> Policies {
    let prof: serde_json::Value = serde_json::from_str(include_str!("../../../../testdata/hersteller/victron.json")).expect("profil");
    let mut eff = prof.clone();
    // applyVictronDefaults: Verbindung in die Punkte
    for block in ["controlWrite", "dvControl"] {
        if let Some(o) = eff[block].as_object_mut() {
            for v in o.values_mut().filter(|v| v.get("address").is_some()) {
                v["host"] = "192.0.2.10".into();
                v["port"] = 502.into();
                v["unitId"] = 100.into();
                v["timeoutMs"] = 1000.into();
            }
        }
    }
    let mut p = Policies::from_config(&EffectiveConfig::new(eff)).expect("policies");
    p.insert(
        "wallbox",
        "currentA",
        PointPolicy {
            class: TargetClass::Wallbox,
            resource: "wallboxCurrent".into(),
            order: dvhub_gate::DEFAULT_ORDER,
            neutral: NeutralPolicy::Fixed(num(0.0)),
            tolerance: 0.5,
            unit: Some("A".into()),
            target_kind: TargetKind::Http,
            write: None,
            floor: false,
        },
    );
    p.insert(
        "heater",
        "powerW",
        PointPolicy {
            class: TargetClass::Heater,
            resource: "heaterPower".into(),
            order: dvhub_gate::DEFAULT_ORDER,
            neutral: NeutralPolicy::Fixed(num(0.0)),
            tolerance: 1.0,
            unit: Some("W".into()),
            target_kind: TargetKind::Modbus,
            write: None,
            floor: false,
        },
    );
    // Zweite GX: Netz-Sollwert 2716 (int32, FC 16) an einem eigenen Host.
    let gx2 = p.get("inverter", "gridSetpointW").and_then(|x| x.write.clone()).map(|mut w| {
        w.conn.host = Some("192.0.2.20".into());
        w
    });
    p.insert(dvhub_gate::MULTI_GX_DEVICE, "gridSetpointW", dvhub_gate::multi_gx_policy(gx2));
    p
}

pub fn all_classes() -> std::collections::BTreeSet<TargetClass> {
    [
        TargetClass::Display,
        TargetClass::Heater,
        TargetClass::Devices,
        TargetClass::Wallbox,
        TargetClass::BatteryGrid,
        TargetClass::DvCurtail,
        TargetClass::P14a,
    ]
    .into_iter()
    .collect()
}

impl Harness {
    pub fn build(tweak: impl FnOnce(&mut Settings), tweak_pol: impl FnOnce(&mut Policies)) -> Self {
        let mut p = victron_policies();
        tweak_pol(&mut p);
        Self::from_policies(tweak, p)
    }

    /// Tor mit beliebigen Richtlinien; jedes Gerät darin ist freigegeben (`open`).
    pub fn from_policies(tweak: impl FnOnce(&mut Settings), p: Policies) -> Self {
        let mut s = Settings {
            implementation: Impl::Rust,
            mode: Mode::Live,
            read_only: false,
            released: all_classes(),
            state_path: None,
            config_rev: Some("sha256:test".into()),
            license_pro: true,
        };
        tweak(&mut s);
        let sink = FakeSink::default();
        let out = Arc::new(Collect::default());
        let clock = FakeClock::new(1_762_780_000_000);
        let devices: std::collections::BTreeSet<String> = p.keys().into_iter().map(|(d, _)| d).collect();
        let gate = Arc::new(Gate::new(sink.clone(), clock.clone(), out.clone(), s, p));
        for d in devices {
            gate.set_release(&d, dvhub_gate::ReleaseState::Open);
        }
        Self { gate, sink, out, clock }
    }
    pub fn new() -> Self {
        Self::build(|_| {}, |_| {})
    }
    pub fn with_extra(f: impl FnOnce(&mut Policies)) -> Self {
        Self::build(|_| {}, f)
    }
    pub fn with_state(path: &Path) -> Self {
        let p = path.to_path_buf();
        Self::build(move |s| s.state_path = Some(p), |_| {})
    }
    pub fn events(&self) -> Vec<WriteEvent> {
        self.out.0.lock().expect("lock").clone()
    }
}

pub mod rig;

pub fn tempdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-gate-{}-{}", std::process::id(), rand_suffix()));
    std::fs::create_dir_all(&d).expect("tmp");
    d
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst) * 7919
        + std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos() as u64).unwrap_or(0)
}

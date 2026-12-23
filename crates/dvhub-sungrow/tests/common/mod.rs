//! Gemeinsame Sungrow-Testbausteine (Node `test/helpers/sungrow-fixture.js` @84694cce): ausgeliefertes Profil laden,
//! synthetisches SH10RT-Registerbild in Draht-Adressen, ein Modbus-Abbild je Gerät (Lesen über [`EmsBus`], Schreiben
//! über das ECHTE Schreibtor mit einer Fake-Senke) und ein gemeinsames Draht-Protokoll `M:<adr>=<wert>`.
#![allow(dead_code)]

use async_trait::async_trait;
use dvhub_core::{Clock, GateHandle};
use dvhub_gate::{ReadBack, SinkError, WireOp};
use dvhub_record::write::TargetKind;
use dvhub_sungrow::log::Level;
use dvhub_sungrow::sungrow::ems::{BusError, Conn, EmsBus, EmsDeps, EmsEnv, SungrowEms};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub const MASTER_HOST: &str = "192.0.2.50";
pub const SLAVE_HOST: &str = "192.168.68.83";
pub const SUNGROW_ENDPOINT: &str = "192.0.2.50:502:1";
pub const T0: i64 = 1_000_000;
pub const MODE: u16 = wire(13050);
pub const CMD: u16 = wire(13051);
pub const POWER: u16 = wire(13052);
pub const HB: u16 = wire(13080);

/// Doku-Adresse → Draht-Adresse (Doku − 1).
pub const fn wire(doc: u16) -> u16 {
    doc - 1
}

/// Ausgeliefertes Profil + `persisted` wie Node `loadSungrowConfig` (über den Rust-Lader aus `dvhub-config`).
pub fn load_sungrow_config(persisted: Value) -> Value {
    let dir = std::env::temp_dir().join(format!("dvhub-p07-cfg-{}-{}", std::process::id(), uniq()));
    std::fs::create_dir_all(dir.join("hersteller")).expect("Ordner");
    let src = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/hersteller/sungrow.json");
    std::fs::copy(src, dir.join("hersteller/sungrow.json")).expect("Profil");
    let mut cfg = json!({ "manufacturer": "sungrow", "updateChannel": "dev", "victron": { "host": MASTER_HOST } });
    merge(&mut cfg, persisted);
    std::fs::write(dir.join("config.json"), cfg.to_string()).expect("config");
    let loaded = dvhub_config::load::load_config_file_at(dir.join("config.json"), T0).expect("laden");
    assert_eq!(loaded.manufacturer_profile_error, None);
    let _ = std::fs::remove_dir_all(&dir);
    loaded.effective_config
}

fn merge(a: &mut Value, b: Value) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, v) in y {
                merge(x.entry(k).or_insert(Value::Null), v);
            }
        }
        (a, b) => *a = b,
    }
}

pub fn uniq() -> u128 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    // Zähler in den oberen 64 Bit: eindeutig je Prozess, auch wenn die Uhr zurückspringt (CI-VM, Flake 21.12.).
    (u128::from(N.fetch_add(1, Ordering::SeqCst)) << 64) | (t & u128::from(u64::MAX))
}

/// Erkanntes Gerät wie von polling.js (Node `sungrowDevice`).
pub fn sungrow_device(over: Value) -> Value {
    let mut d = json!({ "vendor": "sungrow", "supported": true, "bdcRatedW": 10000, "endpointKey": SUNGROW_ENDPOINT });
    merge(&mut d, over);
    d
}

/// Registerbild (Draht-Adressen).
#[derive(Debug, Clone, Default)]
pub struct Image {
    pub holding: BTreeMap<u16, u16>,
    pub input: BTreeMap<u16, u16>,
}

/// Synthetisches SH10RT-Registerbild (Node `sungrowImage`), nur Holding- und Infoblock-Teile, die der Aktuator liest.
pub fn sungrow_image() -> Image {
    let mut input = BTreeMap::new();
    let mut info = [0u16; 46];
    info[1] = 0b11001;
    info[2] = 123;
    for (i, w) in info.iter().enumerate() {
        input.insert(wire(13000) + i as u16, *w);
    }
    let holding = BTreeMap::from([
        (wire(13050), 0),
        (wire(13051), 0xcc),
        (wire(13052), 0),
        (wire(13080), 20),
        (wire(13081), 0xffff),
        (wire(33047), 1060),
        (wire(33048), 1000),
        (wire(33049), 1000),
        (wire(13074), 5000),
        (wire(13087), 0xaa),
        (wire(13088), 700),
    ]);
    Image { holding, input }
}

pub type ReadHook = Box<dyn Fn(u8, u16) -> Option<String> + Send>;

/// Modbus-Abbild eines Geräts (Node `mockSungrow`).
pub struct MockDev {
    pub label: &'static str,
    pub image: Image,
    pub reads: Vec<(u8, u16, u16)>,
    pub writes: Vec<(u8, u16, Vec<u16>)>,
    pub fail_read_at: Option<u16>,
    pub on_read: Option<ReadHook>,
    pub fail_write_at: Option<u16>,
    pub ignore_write_at: Option<u16>,
    pub apply_then_fail_at: Option<u16>,
    /// Modbus-Ausnahme beim Write an dieser Adresse, der Wert wird trotzdem übernommen (M14).
    pub exception_then_apply_at: Option<u16>,
    /// Node `failWrite[dev:addr]`: Write wird protokolliert, dann scheitert er (nichts übernommen).
    pub fail_write: BTreeMap<u16, SinkError>,
    ack_lost: bool,
    pub hb_qty1_bogus: u16,
}

impl MockDev {
    pub fn new(label: &'static str, image: Image) -> Self {
        Self {
            label,
            image,
            reads: Vec::new(),
            writes: Vec::new(),
            fail_read_at: None,
            on_read: None,
            fail_write_at: None,
            ignore_write_at: None,
            apply_then_fail_at: None,
            exception_then_apply_at: None,
            fail_write: BTreeMap::new(),
            ack_lost: false,
            hb_qty1_bogus: 600,
        }
    }
    pub fn reg(&self, doc: u16) -> Option<u16> {
        self.image.holding.get(&wire(doc)).copied()
    }
}

/// Mehrere Geräte an einem Modbus (Node `sharedMock`): ein Protokoll über alle Writes in Draht-Reihenfolge.
#[derive(Clone, Default)]
pub struct Bus {
    pub devs: Arc<Mutex<BTreeMap<String, MockDev>>>,
    pub log: Arc<Mutex<Vec<String>>>,
    /// Lesefehler für alle Geräte (Verbindung weg).
    pub offline: Arc<Mutex<bool>>,
    /// Haken nach jedem Draht-Write mit dem Protokolleintrag (Node `onWrite`).
    pub on_write: Arc<Mutex<Option<WriteHook>>>,
}

pub type WriteHook = Box<dyn Fn(&str) + Send>;

impl Bus {
    pub fn add(&self, host: &str, dev: MockDev) {
        self.devs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(host.to_string(), dev);
    }
    pub fn with<R>(&self, host: &str, f: impl FnOnce(&mut MockDev) -> R) -> R {
        f(self.devs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_mut(host).expect("Gerät"))
    }
    pub fn has(&self, host: &str) -> bool {
        self.devs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains_key(host)
    }
    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
    pub fn clear_log(&self) {
        self.log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }
    fn read_regs(&self, host: &str, fc: u8, address: u16, quantity: u16) -> Result<Vec<u16>, BusError> {
        if *self.offline.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            return Err(BusError::new("modbus timeout"));
        }
        let mut devs = self.devs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let d = devs.get_mut(host).ok_or_else(|| BusError::new("connect ECONNREFUSED"))?;
        d.reads.push((fc, address, quantity));
        if let Some(e) = d.on_read.as_ref().and_then(|h| h(fc, address)) {
            return Err(BusError::new(e));
        }
        if d.fail_read_at == Some(address) {
            return Err(BusError::new("modbus exception 4"));
        }
        if fc == 3 && address == wire(13080) {
            if quantity <= 1 {
                return Ok(vec![d.hb_qty1_bogus]);
            }
            let Some(v) = d.image.holding.get(&address) else { return Err(BusError::new("modbus exception 2")) };
            return Ok(vec![*v, 0xffff][..usize::from(quantity.min(2))].to_vec());
        }
        let img = if fc == 4 { &d.image.input } else { &d.image.holding };
        (0..quantity).map(|i| img.get(&(address + i)).copied().ok_or_else(|| BusError::new("modbus exception 2"))).collect()
    }
}

#[async_trait]
impl EmsBus for Bus {
    async fn read(&self, conn: &Conn, fc: u8, address: u16, quantity: u16) -> Result<Vec<u16>, BusError> {
        self.read_regs(&conn.host, fc, address, quantity)
    }
}

/// Fake-Senke des echten Tors: Roh-Writes gehen an das Abbild des Hosts aus `op.wire.host`.
#[derive(Clone)]
pub struct Sink(pub Bus);

impl dvhub_gate::Sink for Sink {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        let (entry, r) = self.write_inner(op);
        let hook = self.0.on_write.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let (Some(e), Some(h)) = (entry, hook.as_ref()) {
            h(&e);
        }
        r
    }
    async fn read_back(&self, _: &str, _: &str) -> ReadBack {
        ReadBack::Unsupported
    }
    fn legacy_offered(&self, _sink: &str, _func: dvhub_gate::LegacyFn) -> bool {
        true
    }
    fn legacy_kind(&self, _sink: &str) -> Option<TargetKind> {
        Some(TargetKind::Modbus)
    }
}

impl Sink {
    fn write_inner(&self, op: &WireOp) -> (Option<String>, Result<(), SinkError>) {
        let w = &op.wire;
        let host = w.host.clone().unwrap_or_default();
        let (Some(address), Some(values)) = (w.address, w.values.clone()) else {
            return (None, Err(SinkError::NotSent("Ziel unvollständig".into())));
        };
        let fc = w.fc.unwrap_or(6);
        let mut devs = self.0.devs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(d) = devs.get_mut(&host) else { return (None, Err(SinkError::NotSent(format!("kein Gerät {host}")))) };
        d.writes.push((fc, address, values.clone()));
        let entry = if fc == 16 {
            format!("{}:{address}=[{}]", d.label, values.iter().map(u16::to_string).collect::<Vec<_>>().join(","))
        } else {
            format!("{}:{address}={}", d.label, values[0])
        };
        self.0.log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(entry.clone());
        let e = Some(entry);
        if fc == 16 {
            return (e, Ok(()));
        }
        if let Some(f) = d.fail_write.get(&address) {
            return (e, Err(f.clone()));
        }
        let value = values[0];
        if d.fail_write_at == Some(address) {
            return (e, Err(SinkError::Unknown("modbus timeout".into())));
        }
        if d.apply_then_fail_at == Some(address) && !d.ack_lost {
            d.ack_lost = true;
            d.image.holding.insert(address, value);
            return (e, Err(SinkError::Unknown("modbus timeout".into())));
        }
        if d.exception_then_apply_at == Some(address) {
            d.image.holding.insert(address, value);
            return (e, Err(SinkError::ModbusException(4)));
        }
        if !d.image.holding.contains_key(&address) {
            return (e, Err(SinkError::ModbusException(2)));
        }
        if d.ignore_write_at != Some(address) {
            d.image.holding.insert(address, value);
        }
        (e, Ok(()))
    }
}

/// Tor-Ereignisse der semantischen Ebene als `gerät:punkt=wert:aktion:ergebnis` (Node `onEvent` im Paritätstest).
#[derive(Clone, Default)]
pub struct NoEvents(pub Arc<Mutex<Vec<String>>>);
impl dvhub_gate::EventOut for NoEvents {
    fn emit(&self, ev: &dvhub_record::write::WriteEvent) {
        let v = serde_json::to_value(ev).unwrap_or(Value::Null);
        if v.get("layer").and_then(Value::as_str) != Some("semantic") {
            return;
        }
        let s = |p: &str| {
            v.pointer(p)
                .map(|x| match x {
                    Value::String(t) => t.clone(),
                    Value::Number(n) if n.as_f64().is_some_and(|f| f.fract() == 0.0) => format!("{}", n.as_f64().unwrap_or(0.0) as i64),
                    other => other.to_string(),
                })
                .unwrap_or_default()
        };
        let line = format!("{}:{}={}:{}:{}", s("/target/device"), s("/point"), s("/value/eng"), s("/action"), s("/outcome"));
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(line);
    }
}

pub type RealGate = dvhub_gate::Gate<Sink, FakeClock>;

pub fn real_gate(bus: &Bus, clock: &FakeClock, read_only: bool) -> Arc<RealGate> {
    real_gate_ev(bus, clock, read_only, NoEvents::default())
}

pub fn real_gate_ev(bus: &Bus, clock: &FakeClock, read_only: bool, events: NoEvents) -> Arc<RealGate> {
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only,
        // Freigabestufe der Sungrow-Zielklasse (PLAN §2.5), wie in Node für den Sungrow-Pfad.
        released: {
            let p = dvhub_gate::sungrow_policies();
            p.keys().iter().filter_map(|(d, pt)| p.get(d, pt).map(|x| x.class)).collect()
        },
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    Arc::new(dvhub_gate::Gate::new(Sink(bus.clone()), clock.clone(), Arc::new(events), settings, dvhub_gate::Policies::default()))
}

/// Umgebung: Konfig, Live-Zustand, Status und Protokoll (Node `state`, `getCfg`, `pushLog`).
pub struct Env {
    pub cfg: Mutex<Value>,
    pub state: Mutex<Value>,
    pub logs: Mutex<Vec<(String, Value, Level)>>,
}

impl Env {
    pub fn new(cfg: Value, state: Value) -> Arc<Self> {
        Arc::new(Self { cfg: Mutex::new(cfg), state: Mutex::new(state), logs: Mutex::new(Vec::new()) })
    }
    pub fn events(&self) -> Vec<String> {
        self.logs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().map(|(e, _, _)| e.clone()).collect()
    }
    pub fn log_of(&self, event: &str) -> Option<Value> {
        self.logs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .rev()
            .find(|(e, _, _)| e == event)
            .map(|(_, d, _)| d.clone())
    }
    pub fn set_state(&self, path: &[&str], v: Value) {
        let mut s = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut cur = &mut *s;
        for k in &path[..path.len() - 1] {
            if !cur.get(*k).is_some_and(Value::is_object) {
                cur[*k] = json!({});
            }
            cur = cur.get_mut(*k).expect("Pfad");
        }
        cur[path[path.len() - 1]] = v;
    }
    pub fn status(&self, key: &str) -> Value {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get("ctrl")
            .and_then(|c| c.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    }
}

impl EmsEnv for Env {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.cfg.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone().into()
    }
    fn state(&self) -> Value {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
    fn publish(&self, status_key: &str, status: Value) {
        let mut s = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !s.get("ctrl").is_some_and(Value::is_object) {
            s["ctrl"] = json!({});
        }
        s["ctrl"][status_key] = status;
    }
    fn push_log(&self, event: &str, data: Value, level: Level) {
        self.logs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((event.to_string(), data, level));
    }
}

/// Ein fertiger Aufbau (ein WR oder Master + Slave) mit echtem Tor.
pub struct Rig {
    pub ems: Arc<SungrowEms>,
    pub slave: Option<Arc<SungrowEms>>,
    pub env: Arc<Env>,
    pub bus: Bus,
    pub clock: FakeClock,
    pub gate: Arc<RealGate>,
    pub events: NoEvents,
}

pub fn no_sleep() -> dvhub_sungrow::sungrow::ems::Sleep {
    Arc::new(|_| Box::pin(async {}))
}

pub fn build(cfg: Value, state: Value, slave_image: Option<Image>, master_image: Image) -> Rig {
    build_with(cfg, state, slave_image, master_image, false, |_| {})
}

pub fn build_with(
    cfg: Value,
    state: Value,
    slave_image: Option<Image>,
    master_image: Image,
    read_only: bool,
    tweak: impl Fn(&mut EmsDeps),
) -> Rig {
    let bus = Bus::default();
    bus.add(MASTER_HOST, MockDev::new("M", master_image));
    let clock = FakeClock::new(T0);
    let events = NoEvents::default();
    let gate = real_gate_ev(&bus, &clock, read_only, events.clone());
    let env = Env::new(cfg, state);
    let handle: GateHandle = gate.clone();
    let c: Arc<dyn Clock> = Arc::new(clock.clone());
    let slave = slave_image.map(|img| {
        bus.add(SLAVE_HOST, MockDev::new("S", img));
        let mut d = EmsDeps::new(env.clone(), Arc::new(bus.clone()), handle.clone(), c.clone());
        d.is_slave = true;
        d.sleep = no_sleep();
        d.conn_override = Some(Arc::new(|| Some(Conn { host: SLAVE_HOST.into(), port: 502, unit_id: 1, timeout_ms: None })));
        tweak(&mut d);
        SungrowEms::new(d)
    });
    let mut d = EmsDeps::new(env.clone(), Arc::new(bus.clone()), handle, c);
    d.sleep = no_sleep();
    d.slave = slave.clone();
    tweak(&mut d);
    let ems = SungrowEms::new(d);
    Rig { ems, slave, env, bus, clock, gate, events }
}

/// Node `emsRig` (gate-golden-sungrow.test.js): ein WR, Forced, Messwerte frisch.
pub fn ems_rig(device: Value, battery_power_w: f64, optimizer: Option<Value>) -> Rig {
    let mut persisted = json!({ "gridPositiveMeans": "grid_import", "sungrow": { "controlMode": "forced", "heartbeatTimeoutS": 30, "secondInverter": { "host": SLAVE_HOST } } });
    if let Some(o) = optimizer {
        persisted["optimizer"] = o;
    }
    let cfg = load_sungrow_config(persisted);
    let state = json!({
        "victron": { "errors": {}, "fieldUpdatedAt": { "batteryPowerW": T0, "pvPowerW": T0, "selfConsumptionW": T0 }, "device": device,
                     "batteryPowerW": battery_power_w, "pvPowerW": 0, "selfConsumptionW": 500 },
        "meter": { "ok": true, "updatedAt": T0, "grid_total_w": 0 }, "ctrl": {},
    });
    build(cfg, state, None, sungrow_image())
}

/// Node `splitRig` (gate-golden-sungrow.test.js): zwei WR, soc-balance.
pub fn split_rig(master_soc: f64, slave_soc: f64, battery_power_w: f64, grid: f64, optimizer: Value) -> Rig {
    let mut opt = json!({ "maxChargeW": 5000, "maxDischargeW": 5000, "batteryCapacityWh": 10000, "hardFloorSocPct": 10, "maxSocPct": 100 });
    merge(&mut opt, optimizer);
    let cfg = load_sungrow_config(json!({
        "gridPositiveMeans": "grid_import",
        "sungrow": { "controlMode": "forced", "heartbeatTimeoutS": 30, "secondInverter": { "host": SLAVE_HOST, "aggregateTelemetry": true, "control": "split", "maxChargeW": 5000, "maxDischargeW": 5000, "batteryCapacityWh": 5000 } },
        "optimizer": opt,
    }));
    let state = json!({
        "victron": { "soc": ((master_soc + slave_soc) / 2.0).round(), "sungrowMasterSocPct": master_soc, "batteryPowerW": battery_power_w, "pvPowerW": 0, "selfConsumptionW": 500, "errors": {},
                     "fieldUpdatedAt": { "batteryPowerW": T0, "pvPowerW": T0, "selfConsumptionW": T0 }, "device": sungrow_device(json!({ "bdcRatedW": 10000 })) },
        "meter": { "ok": true, "updatedAt": T0, "grid_total_w": grid }, "ctrl": {},
        "sungrowSecond": { "online": true, "updatedAt": T0, "socPct": slave_soc, "batteryPowerW": 0, "pvPowerW": 0, "bdcRatedW": 10000 },
    });
    build(cfg, state, Some(sungrow_image()), sungrow_image())
}

/// `applySetpoint(w, source)` ohne Zusatzschalter.
pub async fn setpoint(r: &Rig, w: f64, source: &str) -> Value {
    r.ems.apply_setpoint(w, source, false, false, false).await
}

// ---------------------------------------------------------------------------------------------------------------------
// Node `buildRig` (gate-sungrow-parity.test.js) und Helfer, gemeinsam für parity.rs und weitere Tests.

use dvhub_gate::SinkError as SE;
use dvhub_record::write::{Loop, Tick};
use std::time::Duration;

#[derive(Clone)]
pub struct Opt {
    pub split: bool,
    pub control_mode: &'static str,
    pub keepalive_register: Option<&'static str>,
    /// `None` = kein erkanntes Gerät (`device: null`).
    pub device: Option<Value>,
    pub master_soc: f64,
    pub slave_soc: f64,
    pub optimizer: Option<Value>,
    pub master_holding: Vec<(u16, u16)>,
    pub merker: bool,
    pub read_only: bool,
}

impl Opt {
    pub fn single() -> Self {
        Self {
            split: false,
            control_mode: "forced",
            keepalive_register: None,
            device: Some(sungrow_device(json!({ "bdcRatedW": 3000 }))),
            master_soc: 80.0,
            slave_soc: 20.0,
            optimizer: None,
            master_holding: Vec::new(),
            merker: false,
            read_only: false,
        }
    }
    pub fn split() -> Self {
        Self { split: true, device: Some(sungrow_device(json!({ "bdcRatedW": 10000 }))), ..Self::single() }
    }
}

/// Node `buildRig(mode, opts)`.
pub fn rig(o: Opt) -> Rig {
    let mut sungrow = json!({ "controlMode": o.control_mode, "heartbeatTimeoutS": 30 });
    if let Some(k) = o.keepalive_register {
        sungrow["keepaliveRegister"] = json!(k);
    }
    if o.split {
        sungrow["secondInverter"] = json!({ "host": SLAVE_HOST, "aggregateTelemetry": true, "control": "split", "maxChargeW": 5000, "maxDischargeW": 5000, "batteryCapacityWh": 5000 });
    } else if o.control_mode == "forced" {
        sungrow["secondInverter"] = json!({ "host": SLAVE_HOST });
    }
    let mut persisted = json!({ "gridPositiveMeans": "grid_import", "sungrow": sungrow });
    if o.split {
        let mut opt =
            json!({ "maxChargeW": 5000, "maxDischargeW": 5000, "batteryCapacityWh": 10000, "hardFloorSocPct": 10, "maxSocPct": 100 });
        if let (Some(Value::Object(m)), Value::Object(x)) = (o.optimizer.clone(), &mut opt) {
            x.extend(m);
        }
        persisted["optimizer"] = opt;
    } else if let Some(opt) = o.optimizer.clone() {
        persisted["optimizer"] = opt;
    }
    let cfg = load_sungrow_config(persisted);
    let (batt, grid) = if o.split { (-3000, -3000) } else { (-500, 0) };
    let mut victron = json!({
        "errors": {}, "fieldUpdatedAt": { "batteryPowerW": T0, "pvPowerW": T0, "selfConsumptionW": T0 }, "device": o.device.clone().unwrap_or(Value::Null),
        "batteryPowerW": batt, "pvPowerW": 0, "selfConsumptionW": 500,
    });
    if o.split {
        victron["soc"] = json!(((o.master_soc + o.slave_soc) / 2.0).round());
        victron["sungrowMasterSocPct"] = json!(o.master_soc);
    }
    let mut state = json!({ "victron": victron, "meter": { "ok": true, "updatedAt": T0, "grid_total_w": grid }, "ctrl": {} });
    if o.split {
        state["sungrowSecond"] =
            json!({ "online": true, "updatedAt": T0, "socPct": o.slave_soc, "batteryPowerW": 0, "pvPowerW": 0, "bdcRatedW": 10000 });
    }
    let mut img = sungrow_image();
    for (a, v) in &o.master_holding {
        img.holding.insert(*a, *v);
    }
    let merker = o.merker.then(|| {
        let dir = std::env::temp_dir().join(format!("dvhub-p07-merker-{}", uniq()));
        std::fs::create_dir_all(&dir).expect("Ordner");
        let p = dir.join("sungrow_ems_state.json");
        std::fs::write(&p, json!({ "ownMode": 2, "endpointKey": SUNGROW_ENDPOINT, "at": 1 }).to_string()).expect("Merker");
        p
    });
    build_with(cfg, state, o.split.then(sungrow_image), img, o.read_only, move |d| {
        // Node-Tests: monotone Uhr = eingespielte Wanduhr (`pickMonoNow`), also 1 000 000 beim Start.
        d.mono_origin = d.mono_origin.checked_sub(Duration::from_millis(T0 as u64)).unwrap_or(d.mono_origin);
        if !d.is_slave {
            d.state_path = merker.clone();
        }
    })
}

/// Node `setEmergencyStop(ctx, { on: true })` – nur der Teil, der den Sungrow-Aktuator betrifft. Node 84694cce hat
/// keinen Not-Halt-Durchgang im Tor (nur `fence`); mit `TOR_HALT` tritt zusätzlich das Rust-Tor in den Not-Halt.
pub async fn halt(r: &Rig) -> Value {
    r.env.set_state(&["ctrl", "discretionaryWritesPaused"], json!(true));
    r.env.set_state(&["ctrl", "pausedAt"], json!(123));
    if TOR_HALT.with(std::cell::Cell::get) {
        let _ = r.gate.enter_halt("test", Tick { loop_: Loop::Event, seq: 1 }).await;
    }
    r.ems.emergency_stop().await;
    Value::Null
}

pub async fn resume(r: &Rig) -> Value {
    r.env.set_state(&["ctrl", "discretionaryWritesPaused"], json!(false));
    if TOR_HALT.with(std::cell::Cell::get) {
        let _ = r.gate.resume("test").await;
    }
    Value::Null
}

thread_local! {
    pub static TOR_HALT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Node `tel(r, …)`: Messwerte frisch zum aktuellen Takt.
pub fn tel(r: &Rig, grid: f64, batt: f64, load: f64, pv: f64, master_batt: Option<f64>, slave_batt: Option<f64>) {
    let t = r.clock.now_ms();
    r.env.set_state(&["meter"], json!({ "ok": true, "updatedAt": t, "grid_total_w": grid }));
    r.env.set_state(&["victron", "batteryPowerW"], json!(batt));
    r.env.set_state(&["victron", "pvPowerW"], json!(pv));
    r.env.set_state(&["victron", "selfConsumptionW"], json!(load));
    if let Some(m) = master_batt {
        r.env.set_state(&["victron", "sungrowMasterBatteryW"], json!(m));
    }
    for f in ["batteryPowerW", "pvPowerW", "selfConsumptionW"] {
        r.env.set_state(&["victron", "fieldUpdatedAt", f], json!(t));
    }
    if r.env.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get("sungrowSecond").is_some() {
        r.env.set_state(&["sungrowSecond", "updatedAt"], json!(t));
        if let Some(s) = slave_batt {
            r.env.set_state(&["sungrowSecond", "batteryPowerW"], json!(s));
        }
    }
}

pub fn charge_hold_test(r: &Rig) {
    let t = r.clock.now_ms();
    r.env.set_state(
        &["ctrl", "curtailmentTest"],
        json!({ "active": true, "mode": "negativePrice", "blockCharge": true, "until": t + 600_000 }),
    );
    r.env.set_state(&["ctrl", "negativePriceActive"], json!(true));
    r.env.set_state(&["ctrl", "_lastDvFeedIn"], json!(false));
}

pub fn set_cfg(r: &Rig, path: &[&str], v: Value) {
    let mut c = r.env.cfg.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut cur = &mut *c;
    for k in &path[..path.len() - 1] {
        cur = cur.get_mut(*k).expect("Pfad");
    }
    cur[path[path.len() - 1]] = v;
}

pub fn fail(r: &Rig, host: &str, addr: u16, e: SE) {
    r.bus.with(host, |d| {
        d.fail_write.insert(addr, e);
    });
}

/// Gerätezustand (Modus, Befehl, Leistung) im Abbild.
pub fn dev_regs(r: &Rig, host: &str) -> (u16, u16, u16) {
    r.bus.with(host, |d| (d.image.holding[&MODE], d.image.holding[&CMD], d.image.holding[&POWER]))
}

/// Draht-Folge ab Eintrag `n`.
pub fn wire_since(r: &Rig, n: usize) -> Vec<String> {
    r.bus.log()[n..].to_vec()
}

pub fn log_data(r: &Rig, event: &str) -> Vec<(Value, dvhub_sungrow::log::Level)> {
    r.env
        .logs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(e, _, _)| e == event)
        .map(|(_, d, l)| (d.clone(), *l))
        .collect()
}

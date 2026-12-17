//! Profil-Simulator: ein Registerbild (Holding/Input) mit Geräte-Modell hinter den `deps` des Kerns.
//!
//! Nachbau des Node-Prüfstands `test/helpers/battery-actuator-rig.js` ohne TCP: Lesen FC 3/4 (fehlendes Register →
//! „modbus exception 2“), Schreiben FC 6/16 über `submit` (das eine Schreibtor), Modell-Haken nach jedem Write,
//! Messwerte (`telemetry`) aus dem Modell. Uhr: Monouhr eingespielt (`advance`).
#![allow(dead_code, clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_actuators::battery_core::{BatteryCore, CoreDeps, Dep, Driver, Lv};
use dvhub_actuators::js::{JsError, JsResult};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq)]
pub struct Write {
    pub fc: u8,
    pub address: u32,
    pub words: Vec<u16>,
    pub action: String,
}

#[derive(Default, Clone)]
pub struct World {
    pub load: f64,
    pub pv: f64,
    pub soc: f64,
    /// + = Laden (DVhub-Vorzeichen).
    pub battery_w: f64,
    /// + = Bezug.
    pub grid_w: f64,
}

pub type Model = Box<dyn Fn(&mut Image, &mut World) + Send + Sync>;
pub type Refuse = Box<dyn Fn(&Write) -> Option<u8> + Send + Sync>;

#[derive(Default)]
pub struct Image {
    pub holding: BTreeMap<u32, u16>,
    pub input: BTreeMap<u32, u16>,
}

impl Image {
    pub fn h(&self, a: u32) -> u16 {
        self.holding.get(&a).copied().unwrap_or(0)
    }
    pub fn set(&mut self, a: u32, v: i64) -> &mut Self {
        self.holding.insert(a, (v & 0xffff) as u16);
        self
    }
}

pub struct State {
    pub img: Image,
    pub world: World,
    pub writes: Vec<Write>,
    pub reads: Vec<(u8, u32, u32)>,
    pub logs: Vec<(String, Value, Option<&'static str>)>,
    pub store: Value,
    pub mono: f64,
    pub halted: bool,
    pub feed_in_blocked: bool,
    pub refuse: Option<Refuse>,
}

pub struct Sim {
    pub cfg: Mutex<Value>,
    pub st: Mutex<State>,
    pub model: Option<Model>,
    pub persistent: bool,
}

pub const NOW: f64 = 1_796_731_200_000.0; // 08.12.2026 12:00 UTC

impl Sim {
    pub fn new(emulate: &str, loop_key: &str, opts: Value, image: Image, world: World, model: Option<Model>) -> Arc<Self> {
        let cfg = json!({
            "victron": {"host": "127.0.0.1", "port": 30650, "unitId": 1, "timeoutMs": 1000},
            "optimizer": {"maxChargeW": 8000, "maxDischargeW": 8000, "hardFloorSocPct": 10},
            "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": emulate, loop_key: opts}},
        });
        let s = Arc::new(Self {
            cfg: Mutex::new(cfg),
            st: Mutex::new(State {
                img: image,
                world,
                writes: Vec::new(),
                reads: Vec::new(),
                logs: Vec::new(),
                store: Value::Null,
                mono: 1_000_000.0,
                halted: false,
                feed_in_blocked: false,
                refuse: None,
            }),
            model,
            persistent: true,
        });
        s.recompute();
        s
    }
    pub fn recompute(&self) {
        if let Some(m) = &self.model {
            let mut st = self.st.lock().unwrap();
            let State { img, world, .. } = &mut *st;
            m(img, world);
        }
    }
    pub fn advance(&self, ms: f64) {
        self.st.lock().unwrap().mono += ms;
    }
    pub fn writes(&self) -> Vec<Write> {
        self.st.lock().unwrap().writes.clone()
    }
    pub fn clear_writes(&self) {
        self.st.lock().unwrap().writes.clear();
    }
    pub fn addr_seq(&self) -> Vec<(u8, u32)> {
        self.writes().iter().map(|w| (w.fc, w.address)).collect()
    }
    pub fn h(&self, a: u32) -> u16 {
        self.st.lock().unwrap().img.h(a)
    }
    pub fn set(&self, a: u32, v: i64) {
        self.st.lock().unwrap().img.set(a, v);
    }
    pub fn world(&self) -> World {
        self.st.lock().unwrap().world.clone()
    }
    pub fn logs(&self) -> Vec<String> {
        self.st.lock().unwrap().logs.iter().map(|l| l.0.clone()).collect()
    }
    pub fn store(&self) -> Value {
        self.st.lock().unwrap().store.clone()
    }
    pub fn set_halted(&self, h: bool) {
        self.st.lock().unwrap().halted = h;
    }
}

fn ex(code: u8) -> JsError {
    JsError::new(format!("modbus exception {code}"))
}

#[async_trait]
impl CoreDeps for Sim {
    fn has(&self, _d: Dep) -> bool {
        true
    }
    fn now(&self) -> f64 {
        NOW + self.st.lock().unwrap().mono
    }
    fn mono_now(&self) -> f64 {
        self.st.lock().unwrap().mono
    }
    fn get_cfg(&self) -> Value {
        self.cfg.lock().unwrap().clone()
    }
    fn is_halted(&self) -> JsResult<Value> {
        Ok(self.st.lock().unwrap().halted.into())
    }
    async fn telemetry(&self, _opts: Value) -> JsResult<Value> {
        self.recompute();
        let w = self.world();
        Ok(json!({"gridImportW": w.grid_w, "batteryW": w.battery_w, "pvW": w.pv, "loadW": w.load, "socPct": w.soc}))
    }
    fn feed_in_blocked(&self) -> JsResult<Value> {
        Ok(self.st.lock().unwrap().feed_in_blocked.into())
    }
    fn charge_blocked(&self) -> JsResult<Value> {
        Ok(false.into())
    }
    fn push_log(&self, event: &str, data: Value, level: Lv) {
        self.st.lock().unwrap().logs.push((event.into(), data, level.as_str()));
    }
    async fn read(&self, fc: Value, address: Value, count: Value, _unit: Value) -> JsResult<Value> {
        let (fc, a, n) = (fc.as_u64().unwrap() as u8, address.as_u64().unwrap() as u32, count.as_u64().unwrap() as u32);
        let mut st = self.st.lock().unwrap();
        st.reads.push((fc, a, n));
        let img = if fc == 4 { &st.img.input } else { &st.img.holding };
        let mut out = Vec::new();
        for i in 0..n {
            match img.get(&(a + i)) {
                Some(w) => out.push(Value::from(*w)),
                None => return Err(ex(2)),
            }
        }
        Ok(Value::Array(out))
    }
    async fn submit(&self, op: Value) -> JsResult<Value> {
        let args = &op["args"][0];
        let address = args["address"].as_u64().unwrap() as u32;
        let (fc, words): (u8, Vec<u16>) = match args.get("values") {
            Some(Value::Array(v)) => (16, v.iter().map(|x| x.as_u64().unwrap() as u16).collect()),
            _ => (6, vec![args["value"].as_u64().unwrap() as u16]),
        };
        let action = match op["action"].as_str() {
            Some(a) => a.to_string(),
            None if op["restore"] == true => "autoRestore".into(),
            None if op["keepalive"] == true => "keepalive".into(),
            None => "command".into(),
        };
        let w = Write { fc, address, words: words.clone(), action };
        {
            let mut st = self.st.lock().unwrap();
            if st.halted && !matches!(w.action.as_str(), "haltNeutralize" | "autoRestore") {
                return Ok(json!({"outcome": "blocked_halt"}));
            }
            st.writes.push(w.clone());
            if let Some(code) = st.refuse.as_ref().and_then(|r| r(&w)) {
                return Err(ex(code));
            }
            if !(0..words.len() as u32).all(|i| st.img.holding.contains_key(&(address + i))) {
                return Err(ex(2));
            }
            for (i, v) in words.iter().enumerate() {
                st.img.holding.insert(address + i as u32, *v);
            }
        }
        self.recompute();
        Ok(json!({"outcome": "delivered"}))
    }
    fn store_load(&self) -> JsResult<Value> {
        Ok(self.st.lock().unwrap().store.clone())
    }
    fn store_save(&self, v: Value) -> JsResult<()> {
        self.st.lock().unwrap().store = v;
        Ok(())
    }
    fn store_persistent(&self) -> bool {
        self.persistent
    }
}

pub fn core(name: &str, sim: &Arc<Sim>, driver: Driver) -> BatteryCore {
    BatteryCore::new(Some(name), Arc::clone(sim) as Arc<dyn CoreDeps>, driver).unwrap()
}

pub async fn apply(c: &BatteryCore, w: f64) -> Value {
    c.apply_setpoint("gridSetpointW", &json!(w), &json!("eos"), &json!({})).await
}

/// n Takte: Uhr vor, Sollwert auffrischen, Takt.
pub async fn ticks(c: &BatteryCore, sim: &Sim, n: usize, step_ms: f64, setpoint: Option<f64>) {
    for _ in 0..n {
        sim.advance(step_ms);
        if let Some(s) = setpoint {
            apply(c, s).await;
        }
        c.tick().await;
    }
}

pub fn s16(v: u16) -> f64 {
    f64::from(v as i16)
}

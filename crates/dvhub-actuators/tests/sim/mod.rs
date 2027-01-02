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
    /// Zeitpunkt der Akku-Messung (Wanduhr ms); `None` = jetzt.
    pub battery_at: Option<f64>,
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
    pub grid_guard: dvhub_actuators::battery_core::GridGuard,
    /// (Adresse, noch zu überspringende Lesungen, danach zu scheiternde Lesungen).
    pub fail_reads: Vec<(u32, usize, usize)>,
    /// Das Gerät schweigt bei Lesungen dieser Register (Zeitüberschreitung statt Modbus-Ausnahme).
    pub silent: Vec<u32>,
    /// Aussetzer: So oft bleibt eine Lesung dieses Registers unbeantwortet.
    pub deaf: Vec<(u32, usize)>,
    /// Gerade sichtbare Systemhinweise (Kennungen).
    pub warnings: std::collections::BTreeSet<String>,
    /// Träges Gerät: So viele Lesungen zeigen nach einem Write noch den alten Wert (je Register).
    pub lag: usize,
    stale: std::collections::BTreeMap<u32, (u16, usize)>,
    /// `(Adresse, übersprungene Lesungen, Schalter)`: beim passenden Lesen geht `foxess.<Schalter>` aus.
    pub switch_off: Option<(u32, usize, String)>,
    /// Vom Poller veröffentlichte Messwerte statt der wahren (`None` = Messung ohne Verzug).
    pub measured: Option<World>,
    /// Die Akku-Messung fehlt.
    pub no_battery: bool,
    pub refuse: Option<Refuse>,
    /// Register, die das Gerät nur schreiben lässt (SMA „WO“): Lesen → „modbus exception 2“.
    pub write_only: Vec<std::ops::Range<u32>>,
    /// Das Tor steht im Lese-Modus (`DVHUB_READ_ONLY=1`): jeder Write endet mit `blocked_readonly`, nichts am Gerät.
    pub read_only: bool,
    /// Vor dem n-ten Lesen (0 = erstes) dieser Adresse Config und Gerätebild ändern (z. B. Schalter umlegen oder eine
    /// fremde Steuerung übernehmen lassen, zwischen zwei Transfers).
    pub on_read: Option<OnRead>,
    /// Nach dem n-ten Write (0 = erster) an diese Adresse Config und Gerätebild ändern.
    pub on_write: Option<OnRead>,
    /// Alle Schreibversuche am Tor (auch gesperrte).
    pub submits: usize,
    /// Das Gerät führt den Write aus, die Antwort geht aber verloren (Zeitüberschreitung): Ausgang unklar.
    pub uncertain: Option<Box<dyn Fn(&Write) -> bool + Send + Sync>>,
    /// Der Write bleibt in der Schlange hängen (Antwort kommt nie): Abbruch bzw. Absturz mitten im Transfer.
    pub hang: Option<Box<dyn Fn(&Write) -> bool + Send + Sync>>,
}

pub type OnRead = (u32, usize, Box<dyn Fn(&mut Value, &mut Image) + Send>);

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
            "foxess": {"controlEnabled": true, "alleinigerSteuerer": true},
            "goodwe": {"controlEnabled": true},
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
                grid_guard: Default::default(),
                fail_reads: Vec::new(),
                silent: Vec::new(),
                deaf: Vec::new(),
                warnings: Default::default(),
                lag: 0,
                stale: Default::default(),
                switch_off: None,
                measured: None,
                no_battery: false,
                refuse: None,
                write_only: Vec::new(),
                read_only: false,
                on_read: None,
                on_write: None,
                submits: 0,
                uncertain: None,
                hang: None,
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
    pub fn halted(&self) -> bool {
        self.st.lock().unwrap().halted
    }
    /// GoodWe-Schalter.
    pub fn set_switch(&self, on: bool) {
        self.cfg.lock().unwrap()["goodwe"]["controlEnabled"] = on.into();
    }
    pub fn set_opts(&self, o: Value) {
        self.cfg.lock().unwrap()["controlWrite"]["gridSetpointW"]["batteryActuator"] = o;
    }
    pub fn set_halted(&self, h: bool) {
        self.st.lock().unwrap().halted = h;
    }
    /// Die Lesungen der Adresse scheitern: erst `skip` Lesungen normal, dann `times` mal mit Gerätefehler.
    pub fn fail_read(&self, address: u32, skip: usize, times: usize) {
        self.st.lock().unwrap().fail_reads.push((address, skip, times));
    }
    pub fn switch_off_on_read(&self, address: u32, skip: usize, key: &str) {
        self.st.lock().unwrap().switch_off = Some((address, skip, key.to_string()));
    }
    pub fn set_grid_guard(&self, g: dvhub_actuators::battery_core::GridGuard) {
        self.st.lock().unwrap().grid_guard = g;
    }
    pub fn set_readonly(&self, r: bool) {
        self.st.lock().unwrap().read_only = r;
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
    fn get_cfg(&self) -> dvhub_core::SharedConfig {
        self.cfg.lock().unwrap().clone().into()
    }
    fn is_halted(&self) -> JsResult<Value> {
        Ok(self.st.lock().unwrap().halted.into())
    }
    async fn telemetry(&self, _opts: Value) -> JsResult<Value> {
        self.recompute();
        let measured = self.st.lock().unwrap().measured.clone();
        let w = measured.unwrap_or_else(|| self.world());
        let at = w.battery_at.unwrap_or_else(|| self.now());
        let bw = if self.st.lock().unwrap().no_battery { Value::Null } else { json!(w.battery_w) };
        Ok(json!({"gridImportW": w.grid_w, "gridAt": at, "batteryW": bw, "batteryAt": at, "pvW": w.pv, "loadW": w.load, "socPct": w.soc}))
    }
    fn feed_in_blocked(&self) -> JsResult<Value> {
        Ok(self.st.lock().unwrap().feed_in_blocked.into())
    }
    fn charge_blocked(&self) -> JsResult<Value> {
        Ok(false.into())
    }
    fn grid_guard(&self) -> dvhub_actuators::battery_core::GridGuard {
        self.st.lock().unwrap().grid_guard
    }
    fn warning(&self, id: &str, message: Option<&str>) {
        let w = &mut self.st.lock().unwrap().warnings;
        match message {
            Some(_) => w.insert(id.into()),
            None => w.remove(id),
        };
    }
    fn push_log(&self, event: &str, data: Value, level: Lv) {
        self.st.lock().unwrap().logs.push((event.into(), data, level.as_str()));
    }
    async fn read(&self, fc: Value, address: Value, count: Value, _unit: Value) -> JsResult<Value> {
        let (fc, a, n) = (fc.as_u64().unwrap() as u8, address.as_u64().unwrap() as u32, count.as_u64().unwrap() as u32);
        let hook = {
            let mut st = self.st.lock().unwrap();
            match st.on_read.as_mut() {
                Some((x, skip, _)) if *x == a && *skip > 0 => {
                    *skip -= 1;
                    None
                }
                Some((x, ..)) if *x == a => st.on_read.take(),
                _ => None,
            }
        };
        if let Some((_, _, f)) = hook {
            let mut cfg = self.cfg.lock().unwrap();
            f(&mut cfg, &mut self.st.lock().unwrap().img);
        }
        let mut st = self.st.lock().unwrap();
        st.reads.push((fc, a, n));
        if let Some((at, skip, key)) = st.switch_off.clone()
            && at == a
        {
            if skip > 0 {
                st.switch_off = Some((at, skip - 1, key));
            } else {
                st.switch_off = None;
                self.cfg.lock().unwrap()["foxess"][key.as_str()] = Value::Bool(false);
            }
        }
        if st.silent.iter().any(|r| *r >= a && *r < a + n) {
            return Err(JsError::new("timeout"));
        }
        if let Some(d) = st.deaf.iter_mut().find(|d| d.1 > 0 && d.0 >= a && d.0 < a + n) {
            d.1 -= 1;
            return Err(JsError::new("timeout"));
        }
        for f in st.fail_reads.iter_mut() {
            if f.0 >= a && f.0 < a + n {
                if f.1 > 0 {
                    f.1 -= 1;
                } else if f.2 > 0 {
                    f.2 -= 1;
                    return Err(ex(4));
                }
            }
        }
        if st.write_only.iter().any(|r| (a..a + n).any(|x| r.contains(&x))) {
            return Err(ex(2));
        }
        let st = &mut *st;
        let img = if fc == 4 { &st.img.input } else { &st.img.holding };
        let mut out = Vec::new();
        for i in 0..n {
            let stale = st.stale.get_mut(&(a + i)).filter(|s| fc != 4 && s.1 > 0).map(|s| {
                s.1 -= 1;
                s.0
            });
            match stale.or_else(|| img.get(&(a + i)).copied()) {
                Some(w) => out.push(Value::from(w)),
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
        let hangs = {
            let mut st = self.st.lock().unwrap();
            st.submits += 1;
            st.hang.as_ref().is_some_and(|h| h(&w))
        };
        if hangs {
            std::future::pending::<()>().await;
        }
        let uncertain;
        {
            let mut st = self.st.lock().unwrap();
            if st.halted && !matches!(w.action.as_str(), "haltNeutralize" | "autoRestore") {
                return Ok(json!({"outcome": "blocked_halt"}));
            }
            if st.read_only {
                return Ok(json!({"outcome": "blocked_readonly"}));
            }
            st.writes.push(w.clone());
            if let Some(code) = st.refuse.as_ref().and_then(|r| r(&w)) {
                return Err(ex(code));
            }
            if !(0..words.len() as u32).all(|i| st.img.holding.contains_key(&(address + i))) {
                return Err(ex(2));
            }
            let lag = st.lag;
            for (i, v) in words.iter().enumerate() {
                let old = st.img.holding.insert(address + i as u32, *v);
                if lag > 0
                    && let Some(old) = old.filter(|o| o != v)
                {
                    st.stale.insert(address + i as u32, (old, lag));
                }
            }
            uncertain = st.uncertain.as_ref().is_some_and(|u| u(&w));
        }
        let hook = {
            let mut st = self.st.lock().unwrap();
            match st.on_write.as_mut() {
                Some((x, skip, _)) if *x == address && *skip > 0 => {
                    *skip -= 1;
                    None
                }
                Some((x, ..)) if *x == address => st.on_write.take(),
                _ => None,
            }
        };
        if let Some((_, _, f)) = hook {
            let mut cfg = self.cfg.lock().unwrap();
            f(&mut cfg, &mut self.st.lock().unwrap().img);
        }
        self.recompute();
        if uncertain {
            return Err(JsError::new("modbus timeout"));
        }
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
    let r = c.apply_setpoint("gridSetpointW", &json!(w), &json!("eos"), &json!({})).await;
    // Langsam getaktete Treiber (`deferred`) merken nur vor; den Schritt macht der Takt.
    if r["pending"] == true { c.tick().await } else { r }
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

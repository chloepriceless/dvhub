//! Boden-Übergabe der zweiten GX ([`crate::multi_gx_floor_handoff::FloorHandoff`]) im Prozess: `maintain` im
//! Steuertakt vor den Sollwerten (Node schedule-eval 3163, über `GridTakt::floor_handoff_maintain`), `onFloorHold` und
//! `isStopRestore` aus dem Entlade-Boden des Kerns (schedule-eval 2410/1966, Haken des Kerns).
//!
//! Umgebung: Zustand aus den Scheiben plus dem Kern-Teil (`ctrl`, `schedule.lastWrite`/`manualOverride`), Sicherung
//! `mgx_handoff_saved.json` im Datenordner, 2720-Rücklesung über `register_read`, Schreiben über den Kern-Zugang des
//! Takts, Akku-Bedarf aus der Zusammenfassung des Netzanschluss-Wächters (Node `gridNeedsBattery`). Erzeuger-Marken
//! (monoton) gibt es im Prozess noch nicht: die Übergabe nimmt dann wie Node ohne Marke die Wanduhr (P04-39).

use crate::multi_gx_floor_handoff::{FhEnv, FloorHandoff};
use dvhub_config::js::{prop, to_number, truthy};
use dvhub_core::Ctx;
use dvhub_core::ports::KernTakt;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Datei der Sicherung (Node `MGX_HANDOFF_SAVED_PATH`).
pub const SAVED_FILE: &str = "mgx_handoff_saved.json";
const MAX_DISCHARGE_INT16_ADDR: f64 = 2704.0;
const MAX_DISCHARGE_INT32_ADDR: u16 = 2720;

/// Geteilter Stand: Übergabe (Mutex über `maintain` mit seinen Schreibvorgängen), `state.multiGxHandoff` für den
/// Dienst der zweiten GX, gesicherter Wert des laufenden Not-Halt-Rückschreibens.
pub struct Boden {
    fh: tokio::sync::Mutex<Option<FloorHandoff>>,
    pub handoff: Arc<Mutex<Value>>,
    stop_restore: Mutex<Option<f64>>,
    base: Instant,
}

/// Node `gridNeedsBattery()` aus `gridConnection.summary()`.
pub fn grid_needs_battery(sum: &Value) -> bool {
    if !truthy(Some(sum)) || prop(Some(sum), "paused") == Some(&Value::Bool(true)) {
        return false;
    }
    let non_empty = |k: &str| prop(Some(sum), k).and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    let eos = prop(Some(sum), "eosThreshold").filter(|v| !v.is_null());
    non_empty("caps")
        || prop(Some(sum), "exhausted") == Some(&Value::Bool(true))
        || non_empty("assistSources")
        || eos.is_some_and(|e| {
            prop(Some(e), "requested") == Some(&Value::Bool(true)) || prop(Some(e), "coveredBy").is_some_and(|c| !c.is_null())
        })
}

struct Env<'a> {
    ctx: &'a Ctx,
    gc: &'a Arc<crate::gc_dienst::GcRuntime>,
    boden: &'a Boden,
    cfg: Value,
    state: Value,
    kern: Option<&'a mut dyn KernTakt>,
}

impl Env<'_> {
    fn mqtt(&self) -> bool {
        prop(prop(Some(&self.cfg), "victron"), "transport") == Some(&json!("mqtt"))
    }
    fn file(&self) -> std::path::PathBuf {
        self.ctx.paths.data_dir.join(SAVED_FILE)
    }
    fn lw_in_state(&self) -> Option<Value> {
        self.state.get("schedule").and_then(|s| s.get("lastWrite")).and_then(|l| l.get("maxDischargeW")).cloned()
    }
}

#[async_trait::async_trait]
impl FhEnv for Env<'_> {
    fn now(&mut self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn mono(&mut self) -> f64 {
        self.ctx.clock.mono().saturating_duration_since(self.boden.base).as_secs_f64() * 1000.0
    }
    fn cfg(&mut self) -> Value {
        self.cfg.clone()
    }
    fn state(&mut self) -> &mut Value {
        &mut self.state
    }
    fn stamp_of(&mut self, _container: &str, _key: &str) -> Option<f64> {
        None
    }
    fn mono_age_multigx(&mut self) -> Option<f64> {
        None
    }
    fn has_store(&mut self) -> bool {
        true
    }
    fn store_load(&mut self) -> Result<Value, String> {
        match std::fs::read_to_string(self.file()) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
            Err(e) => Err(e.to_string()),
        }
    }
    fn store_save(&mut self, v: &Value) -> Result<(), String> {
        let file = self.file();
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, format!("{}\n", dvhub_config::js::stringify(Some(v)))).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &file).map_err(|e| e.to_string())
    }
    fn store_clear(&mut self) -> Result<(), String> {
        match std::fs::remove_file(self.file()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
    fn transport_type(&mut self) -> String {
        if self.mqtt() { "mqtt".into() } else { "modbus".into() }
    }
    fn battery_needed(&mut self) -> Result<Value, String> {
        Ok(Value::Bool(grid_needs_battery(&self.gc.summary(self.ctx))))
    }
    fn has_read_exact(&mut self) -> bool {
        !self.mqtt()
    }
    /// Node `readExactMaxDischargeW()` (schedule-eval 247).
    async fn read_exact(&mut self) -> Result<Value, String> {
        let conf = prop(prop(Some(&self.cfg), "controlWrite"), "maxDischargeW").cloned();
        let c = conf.as_ref();
        if to_number(prop(c, "address")) != MAX_DISCHARGE_INT16_ADDR {
            return Ok(json!({"unsupported": true}));
        }
        let host = prop(c, "host").filter(|h| truthy(Some(h))).map(|h| dvhub_config::js::to_js_string(Some(h)));
        let port = to_number(prop(c, "port"));
        let unit = to_number(prop(c, "unitId"));
        let tmo = to_number(prop(c, "timeoutMs"));
        let req = dvhub_core::ports::RegisterReadRequest {
            target: host.map(|h| dvhub_core::ports::RegisterTarget { host: h, port: if port.is_finite() { port as u16 } else { 502 } }),
            fc: 3,
            address: MAX_DISCHARGE_INT32_ADDR,
            quantity: 2,
            unit_id: unit.is_finite().then_some(unit as u8),
            timeout_ms: (tmo.is_finite() && tmo > 0.0).then_some(tmo as u64),
        };
        let regs = match self.ctx.ports.register_read.get().read(req).await {
            Ok(r) => r,
            Err(e) => {
                let msg = e.node_text();
                let unknown = ["modbus exception 1", "modbus exception 2"]
                    .iter()
                    .any(|p| msg.strip_prefix(p).is_some_and(|rest| !rest.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_')));
                return if unknown { Ok(json!({"unsupported": true})) } else { Err(msg) };
            }
        };
        if regs.len() < 2 {
            return Err("2720: unvollständige Antwort".into());
        }
        let raw = ((u32::from(regs[0]) << 16) | u32::from(regs[1])) as i32;
        Ok(json!({"value": if raw < 0 { -1 } else { raw }}))
    }
    async fn apply(&mut self, target: &str, value: f64, source: &str, stop_restore: bool) -> Value {
        let lw_state = self.lw_in_state();
        let Some(kern) = self.kern.as_deref_mut() else {
            return json!({"ok": false, "error": "kein Kern-Zugang"});
        };
        // `delete state.schedule.lastWrite.maxDischargeW` der Übergabe an den Kern weitergeben.
        if lw_state.is_none() && kern.last_write(target).is_some() {
            kern.forget_last_write(target);
        }
        if stop_restore {
            *self.boden.stop_restore.lock().expect("Boden") = Some(value);
        }
        let res = kern.apply_control_target(target, value, source, &Value::Null).await;
        *self.boden.stop_restore.lock().expect("Boden") = None;
        let lw = kern.last_write(target);
        if let Some(o) = self.state.as_object_mut() {
            let sch = o.entry("schedule").or_insert_with(|| json!({}));
            if let Some(s) = sch.as_object_mut() {
                let l = s.entry("lastWrite").or_insert_with(|| json!({}));
                if let Some(l) = l.as_object_mut() {
                    match lw {
                        Some(v) => l.insert(target.into(), v),
                        None => l.remove(target),
                    };
                }
            }
        }
        res
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>) {
        self.ctx.events.push(event, data, dvhub_core::events::severity_error_warn(level));
    }
}

/// `ctrl`-Schlüssel, die die Übergabe liest.
const CTRL_KEYS: [&str; 4] = ["discretionaryWritesPaused", "forcedOff", "negativePriceActive", "_peakShaving"];

impl Boden {
    pub fn new(ctx: &Ctx) -> Self {
        Self {
            fh: tokio::sync::Mutex::new(None),
            handoff: Arc::new(Mutex::new(Value::Null)),
            stop_restore: Mutex::new(None),
            base: ctx.clock.mono(),
        }
    }

    fn state(&self, ctx: &Ctx, ctrl: Value, schedule: Value) -> Value {
        let mut s = crate::netz::node_state(ctx);
        if let Some(o) = s.as_object_mut() {
            o.insert("ctrl".into(), ctrl);
            o.insert("schedule".into(), schedule);
            o.insert("multiGxHandoff".into(), self.handoff.lock().expect("Boden").clone());
        }
        s
    }

    fn take_handoff(&self, env: &Env<'_>) {
        if let Some(v) = env.state.get("multiGxHandoff") {
            *self.handoff.lock().expect("Boden") = v.clone();
        }
    }

    /// Node `floorHandoff.maintain(applyControlTarget)`. Fehler meldet die Übergabe selbst.
    pub async fn maintain(&self, ctx: &Ctx, gc: &Arc<crate::gc_dienst::GcRuntime>, cfg: &Value, kern: &mut dyn KernTakt) {
        let mut ctrl = Map::new();
        for k in CTRL_KEYS {
            if let Some(v) = kern.ctrl_get(k) {
                ctrl.insert(k.into(), v);
            }
        }
        let mut lw = Map::new();
        if let Some(v) = kern.last_write("maxDischargeW") {
            lw.insert("maxDischargeW".into(), v);
        }
        let state = self.state(ctx, Value::Object(ctrl), json!({"lastWrite": lw}));
        let mut guard = self.fh.lock().await;
        let mut env = Env { ctx, gc, boden: self, cfg: cfg.clone(), state, kern: Some(kern) };
        let fh = guard.get_or_insert_with(|| FloorHandoff::new(&mut env));
        fh.maintain(&mut env).await;
        // Eine Löschung ohne folgendes Schreiben (Node `delete … lastWrite`) noch an den Kern geben.
        if env.lw_in_state().is_none()
            && let Some(k) = env.kern.as_deref_mut()
            && k.last_write("maxDischargeW").is_some()
        {
            k.forget_last_write("maxDischargeW");
        }
        self.take_handoff(&env);
    }

    /// Node `floorHandoff.onFloorHold(req)` aus dem Entlade-Boden des Kerns; `kern_state` = `{ctrl, schedule}` des
    /// Kerns. Läuft gerade `maintain`, gilt der Boden (kein Warten im Kern-Takt).
    pub fn floor_hold(
        &self,
        ctx: &Ctx,
        gc: &Arc<crate::gc_dienst::GcRuntime>,
        cfg: &Value,
        req: &Value,
        kern_state: &Value,
    ) -> Option<f64> {
        let mut guard = self.fh.try_lock().ok()?;
        let ctrl = kern_state.get("ctrl").cloned().unwrap_or_else(|| json!({}));
        let schedule = kern_state.get("schedule").cloned().unwrap_or_else(|| json!({}));
        let state = self.state(ctx, ctrl, schedule);
        let mut env = Env { ctx, gc, boden: self, cfg: cfg.clone(), state, kern: None };
        let fh = guard.get_or_insert_with(|| FloorHandoff::new(&mut env));
        let r = fh.on_floor_hold(&mut env, req);
        self.take_handoff(&env);
        r
    }

    /// Node `floorHandoff.isStopRestore(value)`: nur während des einen Not-Halt-Rückschreibens der Übergabe.
    pub fn is_stop_restore(&self, value: f64) -> bool {
        self.stop_restore.lock().expect("Boden").is_some_and(|s| value.is_finite() && value == s)
    }
}

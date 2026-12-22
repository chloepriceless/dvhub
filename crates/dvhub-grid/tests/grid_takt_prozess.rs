//! `ctx.ports.grid_takt` im Prozess: `dvhub_grid::services` setzt den Port ein; über ihn laufen der
//! Peak-Shaving-Entladetakt (Rücklesung über `register_read`, Schreiben über `KernTakt::apply_control_target`) und die
//! Boden-Übergabe der zweiten GX. Soll wie Node `peak-shaving-discharge.test.js` „Freigabe nach zwei Takten“
//! @84694cce: gesperrt (eigener 0-Write), Bezug 14 kW, Grenze 10 kW, Abstand 300 W → Schreibfolge [0, 4300], Phase
//! `lifted`; Übergabe ohne `multiGx` schreibt und sichert nichts.

use dvhub_core::ports::{KernTakt, PortError, PortResult, RegisterRead, RegisterReadRequest};
use dvhub_core::{Ctx, Paths, Slice, SystemClock};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Gx {
    regs: Mutex<HashMap<u16, i64>>,
    /// Alte Venus-Version: 2720 gibt es nicht. Fehler genau wie der echte Port (`dvhub-read/src/register_read.rs`).
    alt: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl RegisterRead for Gx {
    async fn read(&self, req: RegisterReadRequest) -> PortResult<Vec<u16>> {
        if req.address == 2720 && self.alt.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(PortError::Rejected { code: "modbus_exception".into(), message: Some("modbus exception 2".into()) });
        }
        let regs = self.regs.lock().expect("gx");
        let r0 = regs.get(&2704).copied().unwrap_or(0);
        let w: i32 = if r0 == 32767 { -1 } else { (r0 * 10) as i32 };
        let b = w.to_be_bytes();
        Ok((0..req.quantity)
            .map(|i| match req.address + i {
                2720 => u16::from_be_bytes([b[0], b[1]]),
                2721 => u16::from_be_bytes([b[2], b[3]]),
                a => regs.get(&a).copied().unwrap_or(0) as u16,
            })
            .collect())
    }
}

struct Kern {
    gx: Arc<Gx>,
    ctrl: Map<String, Value>,
    last_write: Map<String, Value>,
    writes: Vec<f64>,
}

#[async_trait::async_trait]
impl KernTakt for Kern {
    async fn apply_control_target(&mut self, target: &str, value: f64, source: &str, _origin: &Value) -> Value {
        assert_eq!(target, "maxDischargeW");
        if self.last_write.get(target).and_then(|l| l["value"].as_f64()) == Some(value) {
            return json!({"ok": true, "skipped": true, "reason": "already_set"});
        }
        let raw = if value == 0.0 {
            0
        } else if value == -1.0 {
            32767
        } else {
            (value / 10.0) as i64
        };
        self.gx.regs.lock().expect("gx").insert(2704, raw);
        self.writes.push(value);
        self.last_write.insert(target.into(), json!({"value": value, "at": 1, "source": source}));
        json!({"ok": true})
    }
    fn ctrl_get(&self, key: &str) -> Option<Value> {
        self.ctrl.get(key).cloned()
    }
    fn ctrl_set(&mut self, key: &str, value: Value) {
        self.ctrl.insert(key.into(), value);
    }
    fn last_write(&self, target: &str) -> Option<Value> {
        self.last_write.get(target).cloned()
    }
    fn forget_last_write(&mut self, target: &str) {
        self.last_write.remove(target);
    }
    fn device_write_gate(&mut self, _cfg: &Value) -> Option<String> {
        None
    }
}

fn setup(name: &str) -> (Ctx, Arc<Gx>, Value) {
    setup_mit(name, 14000, 0)
}

/// `import_w`: Netzbezug laut Zähler, `entladen_w`: Akku-Leistung.
fn setup_mit(name: &str, import_w: i64, entladen_w: i64) -> (Ctx, Arc<Gx>, Value) {
    let dir = std::env::temp_dir().join(format!("p04-gridtakt-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let cfg = json!({"manufacturer": "victron", "victron": {"host": "192.0.2.10"}, "updateChannel": "dev",
        "peakShaving": {"enabled": true, "gridImportLimitW": 10000, "marginW": 300, "releaseHysteresisW": 500},
        "controlWrite": {"maxDischargeW": {"enabled": true, "fc": 6, "address": 2704, "writeType": "int16", "signed": true,
            "scale": 10, "offset": 0, "wordOrder": "be", "rawSentinels": [0], "rawSentinelMap": {"-1": 32767}}},
        "points": {"maxDischargeW": {"enabled": true, "fc": 4, "address": 2704, "quantity": 1, "signed": true, "scale": 10,
            "offset": 0, "rawSentinels": [-1, 0], "rawSentinelMap": {"-1": 32767}}}});
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg.clone();
    let ctx = Ctx::for_tests(c, Arc::new(SystemClock), Paths::for_tests(&dir));
    let gx = Arc::new(Gx::default());
    ctx.ports.register_read.install(gx.clone());
    let now = ctx.clock.now_ms();
    let f = |_k: &str| json!(now - 1000);
    ctx.state.writer(Slice::Victron).expect("victron").set(json!({"soc": 60, "selfConsumptionW": import_w + entladen_w, "pvPowerW": 0,
        "acPvL1W": 0, "acPvL2W": 0, "acPvL3W": 0, "pvTotalW": 0, "gridImportW": import_w, "gridExportW": 0, "batteryPowerW": -entladen_w,
        "batteryChargeW": 0, "batteryDischargeW": entladen_w,
        "fieldUpdatedAt": {"soc": f("soc"), "selfConsumptionW": f(""), "pvPowerW": f(""), "acPvL1W": f(""), "acPvL2W": f(""), "acPvL3W": f("")}}));
    ctx.state.writer(Slice::Meter).expect("meter").set(json!({"ok": true, "updatedAt": now - 500, "grid_total_w": import_w}));
    (ctx, gx, cfg)
}

#[tokio::test]
async fn entladetakt_und_uebergabe_ueber_den_port() {
    let (ctx, gx, cfg) = setup("takt");
    let _svcs = dvhub_grid::services(&ctx);
    let takt = ctx.ports.grid_takt.get();
    let mut kern = Kern { gx: gx.clone(), ctrl: Map::new(), last_write: Map::new(), writes: vec![] };
    kern.apply_control_target("maxDischargeW", 0.0, "api_manual_write", &Value::Null).await;
    for _ in 0..2 {
        takt.floor_handoff_maintain(&cfg, &mut kern).await;
        takt.after_setpoints(&cfg, &mut kern).await;
    }
    assert_eq!(kern.writes, [0.0, 4300.0]);
    assert_eq!(kern.ctrl["_peakShaving"]["discharge"]["phase"], json!("lifted"));
    assert!(kern.ctrl["_peakShaving"].get("builtin").is_none(), "keine eingebaute Funktion bei Victron");
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    assert!(!ctx.paths.data_dir.join("mgx_handoff_saved.json").exists(), "Übergabe ohne zweite GX sichert nichts");
}

/// Neustart während einer Freigabe (Node `schedule-eval.js:2695–2705`): der Merker wird geladen, nach der Spitze steht
/// die Sperre wieder.
#[tokio::test]
async fn aufgehobene_sperre_kommt_nach_neustart_zurueck() {
    let (ctx, gx, cfg) = setup_mit("neustart", 4000, 4000);
    std::fs::write(ctx.paths.data_dir.join("peak_shaving_lift.json"), "{\"liftedW\":4300,\"since\":1000,\"lastWriteAt\":2000}\n")
        .expect("Merker");
    gx.regs.lock().expect("gx").insert(2704, 430);
    let _svcs = dvhub_grid::services(&ctx);
    let takt = ctx.ports.grid_takt.get();
    let mut kern = Kern { gx: gx.clone(), ctrl: Map::new(), last_write: Map::new(), writes: vec![] };
    for _ in 0..8 {
        takt.after_setpoints(&cfg, &mut kern).await;
    }
    assert_eq!(kern.writes, [0.0], "eigene Freigabe zurückgenommen");
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    assert!(!ctx.paths.data_dir.join("peak_shaving_lift.json").exists(), "Merker gelöscht");
    let ev: Vec<_> = ctx.events.recent(50).into_iter().filter(|e| e.event == "peak_shaving_lift_restored").map(|e| e.details).collect();
    assert_eq!(ev, vec![json!({"liftedW": 4300, "since": 1000})]);
}

/// Alte GX ohne 2720 (Modbus-Ausnahme 2 über den echten Port-Fehler): Rücklesung über 2704, Freigabe **und** Rücknahme.
#[tokio::test]
async fn alte_gx_ohne_2720_nimmt_die_freigabe_zurueck() {
    let (ctx, gx, cfg) = setup_mit("alt", 4000, 4000);
    gx.alt.store(true, std::sync::atomic::Ordering::SeqCst);
    std::fs::write(ctx.paths.data_dir.join("peak_shaving_lift.json"), "{\"liftedW\":4300,\"since\":1000,\"lastWriteAt\":2000}\n")
        .expect("Merker");
    gx.regs.lock().expect("gx").insert(2704, 430);
    let _svcs = dvhub_grid::services(&ctx);
    let takt = ctx.ports.grid_takt.get();
    let mut kern = Kern { gx: gx.clone(), ctrl: Map::new(), last_write: Map::new(), writes: vec![] };
    takt.after_setpoints(&cfg, &mut kern).await;
    let rb = kern.ctrl["_peakShaving"]["readback"].clone();
    assert_eq!((rb["value"].clone(), rb["error"].clone()), (json!(4300), Value::Null), "Rücklesung aus 2704");
    for _ in 0..8 {
        takt.after_setpoints(&cfg, &mut kern).await;
    }
    assert_eq!(kern.writes, [0.0]);
}

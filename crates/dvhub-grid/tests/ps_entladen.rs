//! Peak-Shaving-Entladetakt (`dvhub_grid::ps_entladen`) gegen die Erwartungen der Node-Tests
//! `test/peak-shaving-discharge.test.js` @84694cce: gleiche Anlage (Victron-Profil, Grenze 10 kW, Abstand 300 W,
//! Rückschalt-Abstand 500 W), gleiche GX-Attrappe (`helpers/peak-shaving-harness.js` `makeModbusTransport`: 2720/2721
//! spiegeln 2704 × 10, `legacyGx` antwortet auf 2720 mit „modbus exception 2“) und ein Kern-Ersatz, der wie Node
//! `applyControlTarget('maxDischargeW', …)` schreibt (Skala 10, 0 unskaliert, `lastWrite` mit Quelle, gleicher Wert =
//! `already_set`). Je Fall die geschriebenen Werte, Phase und Protokoll wie dort zugesichert.

use async_trait::async_trait;
use dvhub_control::peak_shaving::{PeakShaving, resolve_peak_shaving};
use dvhub_core::ports::KernTakt;
use dvhub_grid::ps_entladen::{DischargeTick, DtEnv};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

struct Gx {
    regs: HashMap<u16, i64>,
    explicit_2720: bool,
    legacy: bool,
    writes: Vec<f64>,
    reads: Vec<u16>,
}

impl Gx {
    fn read(&mut self, addr: u16) -> Result<i64, String> {
        self.reads.push(addr);
        if (addr == 2720 || addr == 2721) && self.legacy {
            return Err("modbus exception 2".into());
        }
        if (addr == 2720 || addr == 2721)
            && !self.explicit_2720
            && let Some(&r0) = self.regs.get(&2704)
        {
            let r = if r0 > 0x7fff { r0 - 0x10000 } else { r0 };
            let w: i32 = if r == 32767 { -1 } else { (r * 10) as i32 };
            let b = w.to_be_bytes();
            return Ok(if addr == 2720 {
                i64::from(u16::from_be_bytes([b[0], b[1]]))
            } else {
                i64::from(u16::from_be_bytes([b[2], b[3]]))
            });
        }
        self.regs.get(&addr).copied().ok_or_else(|| "Zeitüberschreitung".to_string())
    }
}

struct World {
    now: f64,
    cfg: Value,
    state: Value,
    gx: Gx,
    ctrl: Map<String, Value>,
    last_write: Map<String, Value>,
    logs: Vec<(String, Value)>,
}

type W = std::sync::Arc<std::sync::Mutex<World>>;
struct Env(W);
struct Kern(W);
fn g(w: &W) -> std::sync::MutexGuard<'_, World> {
    w.lock().expect("Welt")
}

#[async_trait]
impl DtEnv for Env {
    fn now(&mut self) -> f64 {
        g(&self.0).now
    }
    fn mono(&mut self) -> f64 {
        g(&self.0).now
    }
    fn state(&mut self) -> Value {
        g(&self.0).state.clone()
    }
    fn control(&mut self, cfg: &Value) -> PeakShaving {
        resolve_peak_shaving(Some(cfg))
    }
    fn transport_mqtt(&mut self) -> bool {
        false
    }
    fn can_read(&mut self) -> bool {
        true
    }
    async fn mb_read(&mut self, _conf: &Value, _fc: u8, address: u16, quantity: u16) -> Result<Vec<Value>, String> {
        let mut w = g(&self.0);
        (0..quantity).map(|i| w.gx.read(address + i).map(|v| json!(v))).collect()
    }
    async fn read_point(&mut self, _name: &str) -> Result<Value, String> {
        Err("kein MQTT".into())
    }
    fn persist_lift(&mut self, _lift: Option<&Value>) -> Result<(), String> {
        Ok(())
    }
    fn log(&mut self, event: &str, data: Value, _level: Option<&str>) {
        g(&self.0).logs.push((event.into(), data));
    }
}

#[async_trait]
impl KernTakt for Kern {
    async fn apply_control_target(&mut self, target: &str, value: f64, source: &str, _origin: &Value) -> Value {
        assert_eq!(target, "maxDischargeW");
        apply(&mut g(&self.0), value, source)
    }
    fn ctrl_get(&self, key: &str) -> Option<Value> {
        g(&self.0).ctrl.get(key).cloned()
    }
    fn ctrl_set(&mut self, key: &str, value: Value) {
        g(&self.0).ctrl.insert(key.into(), value);
    }
    fn last_write(&self, target: &str) -> Option<Value> {
        g(&self.0).last_write.get(target).cloned()
    }
    fn forget_last_write(&mut self, target: &str) {
        g(&self.0).last_write.remove(target);
    }
    fn device_write_gate(&mut self, _cfg: &Value) -> Option<String> {
        None
    }
}

/// Node `applyControlTarget('maxDischargeW', value, source)` (Victron-Profil, Skala 10, 0 unskaliert).
fn apply(w: &mut World, value: f64, source: &str) -> Value {
    if w.last_write.get("maxDischargeW").and_then(|l| l["value"].as_f64()) == Some(value) {
        return json!({"ok": true, "skipped": true, "reason": "already_set"});
    }
    let raw = if value == 0.0 {
        0
    } else if value == -1.0 {
        32767
    } else {
        (value / 10.0) as i64
    };
    w.gx.regs.insert(2704, raw);
    w.gx.writes.push(value);
    w.last_write.insert("maxDischargeW".into(), json!({"value": value, "at": w.now, "source": source}));
    json!({"ok": true})
}

fn world(import_w: f64, regs: &[(u16, i64)], legacy: bool) -> World {
    let now = 1_800_000_000_000.0;
    World {
        now,
        cfg: json!({"manufacturer": "victron", "victron": {"host": "192.0.2.10"}, "updateChannel": "dev",
            "peakShaving": {"enabled": true, "gridImportLimitW": 10000, "marginW": 300, "releaseHysteresisW": 500},
            "controlWrite": {"maxDischargeW": {"enabled": true, "fc": 6, "address": 2704, "writeType": "int16", "signed": true,
                "scale": 10, "offset": 0, "wordOrder": "be", "rawSentinels": [0], "rawSentinelMap": {"-1": 32767}}},
            "points": {"maxDischargeW": {"enabled": true, "fc": 4, "address": 2704, "quantity": 1, "signed": true, "scale": 10,
                "offset": 0, "rawSentinels": [-1, 0], "rawSentinelMap": {"-1": 32767}}}}),
        state: json!({"victron": {"soc": 60, "selfConsumptionW": import_w, "pvPowerW": 0, "acPvL1W": 0, "acPvL2W": 0, "acPvL3W": 0,
                "pvTotalW": 0, "gridImportW": import_w, "gridExportW": 0, "batteryPowerW": 0, "batteryChargeW": 0, "batteryDischargeW": 0,
                "fieldUpdatedAt": {"soc": now - 1000.0, "selfConsumptionW": now - 1000.0, "pvPowerW": now - 1000.0, "acPvL1W": now - 1000.0,
                    "acPvL2W": now - 1000.0, "acPvL3W": now - 1000.0}},
            "meter": {"ok": true, "updatedAt": now - 1000.0, "grid_total_w": import_w}}),
        gx: Gx { regs: regs.iter().copied().collect(), explicit_2720: false, legacy, writes: Vec::new(), reads: Vec::new() },
        ctrl: Map::new(),
        last_write: Map::new(),
        logs: Vec::new(),
    }
}

/// Node `setFlow(state, { importW, batteryDischargeW })`.
fn set_flow(w: &mut World, import_w: f64, dis_w: f64) {
    let v = &mut w.state["victron"];
    v["gridImportW"] = json!(import_w);
    v["batteryPowerW"] = json!(-dis_w);
    v["batteryDischargeW"] = json!(dis_w);
    v["batteryChargeW"] = json!(0);
    w.state["meter"]["updatedAt"] = json!(w.now);
    w.state["meter"]["ok"] = json!(true);
}

async fn ticks(t: &mut DischargeTick, w: &mut World, n: usize) {
    // Env und Kern teilen sich die Welt wie in Node `state`/`transport`.
    let shared: W = std::sync::Arc::new(std::sync::Mutex::new(std::mem::replace(w, world(0.0, &[], false))));
    for _ in 0..n {
        let cfg = {
            let mut x = g(&shared);
            x.now += 1000.0;
            // Node-Tests laufen in Echtzeit: Zähler/Telemetrie bleiben frisch.
            let now = x.now;
            x.state["meter"]["updatedAt"] = json!(now - 500.0);
            x.cfg.clone()
        };
        t.tick(&mut Env(shared.clone()), &mut Kern(shared.clone()), &cfg).await;
    }
    let back = std::mem::replace(&mut *g(&shared), world(0.0, &[], false));
    *w = back;
}

fn phase(w: &World) -> Value {
    w.ctrl["_peakShaving"]["discharge"]["phase"].clone()
}

async fn blocked(import_w: f64) -> (DischargeTick, World) {
    let mut w = world(import_w, &[], false);
    assert_eq!(apply(&mut w, 0.0, "api_manual_write"), json!({"ok": true}));
    (DischargeTick::new(), w)
}

async fn lifted() -> (DischargeTick, World) {
    let (mut t, mut w) = blocked(14000.0).await;
    ticks(&mut t, &mut w, 2).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0]);
    (t, w)
}

#[tokio::test]
async fn freigabe_nach_zwei_takten() {
    let (mut t, mut w) = blocked(14000.0).await;
    ticks(&mut t, &mut w, 1).await;
    assert_eq!(w.gx.writes, [0.0], "ein Takt über der Grenze reicht nicht");
    ticks(&mut t, &mut w, 1).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0]);
    assert_eq!(phase(&w), json!("lifted"));
    assert_eq!(w.ctrl["_peakShaving"]["discharge"]["liftedW"], json!(4300));
    assert!(w.logs.iter().any(|(e, d)| e == "peak_shaving_discharge_release" && d["liftedW"] == json!(4300)));
}

#[tokio::test]
async fn aufrunden_und_deckel() {
    for (imp, want) in [(12345.0, 2700.0), (25000.0, 10000.0)] {
        let (mut t, mut w) = blocked(imp).await;
        ticks(&mut t, &mut w, 2).await;
        assert_eq!(w.gx.writes, [0.0, want], "Bezug {imp}");
    }
}

#[tokio::test]
async fn alter_gx_ohne_eigenen_null_write_nichts() {
    let mut w = world(14000.0, &[(2704, 0)], true);
    let mut t = DischargeTick::new();
    ticks(&mut t, &mut w, 4).await;
    assert!(w.gx.writes.is_empty());
    assert!(w.gx.reads.contains(&2704), "Rückfall auf 2704");
    assert_eq!(w.gx.reads.iter().filter(|a| **a == 2720).count(), 1, "2720 nach Exception 2 nicht weiter versucht");
}

#[tokio::test]
async fn alter_gx_mit_eigenem_null_write_freigabe_und_rueckkehr() {
    let mut w = world(14000.0, &[(2704, 0)], true);
    assert_eq!(apply(&mut w, 0.0, "api_manual_write"), json!({"ok": true}));
    let mut t = DischargeTick::new();
    ticks(&mut t, &mut w, 2).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0]);
    set_flow(&mut w, 3000.0, 0.0);
    ticks(&mut t, &mut w, 6).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0, 0.0]);
}

#[tokio::test]
async fn rueckkehr_nach_sechs_takten_mit_hysterese() {
    let (mut t, mut w) = lifted().await;
    set_flow(&mut w, 5000.0, 4300.0);
    ticks(&mut t, &mut w, 8).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0]);
    set_flow(&mut w, 4800.0, 4300.0);
    ticks(&mut t, &mut w, 5).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0]);
    ticks(&mut t, &mut w, 1).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0, 0.0]);
    assert_eq!(phase(&w), json!("idle"));
    assert!(w.logs.iter().any(|(e, d)| e == "peak_shaving_discharge_restore" && d["reason"] == json!("below_limit")));
}

#[tokio::test]
async fn ausgeschaltet_und_not_halt_sofort_zurueck() {
    let (mut t, mut w) = lifted().await;
    w.cfg["peakShaving"]["enabled"] = json!(false);
    ticks(&mut t, &mut w, 1).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0, 0.0]);
    let (mut t, mut w) = lifted().await;
    w.ctrl.insert("discretionaryWritesPaused".into(), json!(true));
    ticks(&mut t, &mut w, 1).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0, 0.0]);
    assert_eq!(
        w.logs.iter().find(|(e, _)| e == "peak_shaving_discharge_restore").map(|(_, d)| d["reason"].clone()),
        Some(json!("emergency_stop"))
    );
}

#[tokio::test]
async fn betreiber_schreibt_selbst_nicht_zurueck() {
    let (mut t, mut w) = lifted().await;
    apply(&mut w, 8000.0, "api_manual_write");
    set_flow(&mut w, 1000.0, 0.0);
    ticks(&mut t, &mut w, 8).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0, 8000.0]);
    assert_eq!(phase(&w), json!("idle"));
    assert!(w.logs.iter().any(|(e, _)| e == "peak_shaving_lift_superseded"));
}

#[tokio::test]
async fn neu_freigabe_mit_gleichem_wert_wird_geschrieben() {
    let (mut t, mut w) = lifted().await;
    ticks(&mut t, &mut w, 3).await;
    w.gx.regs.insert(2704, 0);
    set_flow(&mut w, 14000.0, 0.0);
    ticks(&mut t, &mut w, 3).await;
    assert_eq!(w.gx.writes, [0.0, 4300.0, 4300.0]);
    assert_eq!(w.gx.regs[&2704], 430);
    ticks(&mut t, &mut w, 3).await;
    assert_eq!(phase(&w), json!("lifted"));
    assert_eq!(w.gx.writes, [0.0, 4300.0, 4300.0]);
}

/// Node `[9cb277fc P3] alter Betreiber-Write mit gleichem Wert, Gerät steht auf 0: Freigabe wird geschrieben`.
#[tokio::test]
async fn alter_betreiber_write_gleicher_wert() {
    let mut w = world(14000.0, &[], false);
    apply(&mut w, 4300.0, "api_manual_write");
    w.gx.regs.insert(2704, 0);
    let mut t = DischargeTick::new();
    ticks(&mut t, &mut w, 2).await;
    assert_eq!(w.gx.writes, [4300.0, 4300.0]);
    assert_eq!(phase(&w), json!("lifted"));
}

// ---------------------------------------------------------------------------------------------------------------------
// Schreibrate an der Grenze (Schreibschutz, 16.12.2026): Nachbau der Schwankungs-Simulation aus Stefans (szech77)
// Review der Energiezentrale. Hauslast springt alle 20 s zufällig um bis zu ±800 W um die Bezugsgrenze, der Takt läuft
// alle 5 s (Kern-Takt `schedule.evaluateMs`), 4 h je Lauf, 5 Läufe mit festen Startwerten. Der Akku entlädt bis zur
// Freigabe 2704 (Victron ESS mit Sollwert 0), der Zähler zeigt Last − Entladen. Gezählt: Writes auf 2704 je Stunde.

/// Kleiner fester Zufallsgenerator (xorshift64*), damit die Läufe wiederholbar sind.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let x = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (x >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Höchstens so viele Writes auf 2704 je Stunde (Richtwert aus dem Auftrag: ≤ 30 je Register).
const MAX_2704_WRITES_H: f64 = 30.0;

async fn rate_2704(seed: u64, base_w: f64, amp_w: f64, takt_ms: f64) -> (f64, f64) {
    let hours = 4.0;
    let (mut t, mut w) = blocked(base_w).await;
    let shared: W = std::sync::Arc::new(std::sync::Mutex::new(std::mem::replace(&mut w, world(0.0, &[], false))));
    let mut rng = Rng(seed);
    let mut load = base_w;
    let start = g(&shared).now;
    let mut max_import: f64 = 0.0;
    let steps = (hours * 3_600_000.0 / takt_ms) as usize;
    for i in 0..steps {
        let cfg = {
            let mut x = g(&shared);
            x.now += takt_ms;
            if ((x.now - start) as i64) % 20_000 < takt_ms as i64 {
                load = base_w + (rng.next() * 2.0 - 1.0) * amp_w;
            }
            let raw = x.gx.regs.get(&2704).copied().unwrap_or(0);
            let freigabe = if raw == 32767 { f64::INFINITY } else { (raw * 10) as f64 };
            let dis = load.min(freigabe.max(0.0));
            let imp = load - dis;
            if i > 12 {
                max_import = max_import.max(imp);
            }
            set_flow(&mut x, imp, dis);
            x.state["victron"]["selfConsumptionW"] = json!(load);
            let now = x.now;
            x.state["victron"]["fieldUpdatedAt"]["soc"] = json!(now - 500.0);
            x.state["victron"]["fieldUpdatedAt"]["selfConsumptionW"] = json!(now - 500.0);
            x.state["meter"]["updatedAt"] = json!(now - 500.0);
            x.cfg.clone()
        };
        t.tick(&mut Env(shared.clone()), &mut Kern(shared.clone()), &cfg).await;
    }
    let x = g(&shared);
    // Der eigene 0-Write vor dem Lauf zählt nicht.
    ((x.gx.writes.len() - 1) as f64 / hours, max_import)
}

/// Peak-Shaving-Freigabe an der Bezugsgrenze (10 kW, Ziel 9,7 kW, Rückschalt-Abstand 500 W).
#[tokio::test]
async fn schreibrate_2704_an_der_bezugsgrenze() {
    for (name, base) in [("an der Grenze", 10_000.0), ("knapp darunter", 9_400.0), ("knapp darüber", 10_600.0)] {
        for seed in 1..=5u64 {
            let (rate, max_imp) = rate_2704(seed * 7919, base, 800.0, 5000.0).await;
            eprintln!("2704 {name} Lauf {seed}: {rate:.1} Writes/h, max. Bezug {max_imp:.0} W");
            assert!(rate <= MAX_2704_WRITES_H, "2704 {name} Lauf {seed}: {rate:.1} Writes je Stunde");
        }
    }
}

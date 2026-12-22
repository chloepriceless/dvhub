//! Peak-Shaving-Teile des Steuertakts im Prozess (`Netz::after_setpoints`, später über `GridTakt`): die eingebaute
//! Funktion liest über `ctx.ports.register_read`, sichert nach `peak_shaving_builtin_saved.json` im Datenordner,
//! schreibt durch das Tor und legt ihren Zustand in `state.ctrl._peakShaving.builtin` ab. Soll wie Node @84694cce
//! (`createBuiltinPeakShaving` mit Lese-Tor `createLegacyGate({readOnly: true})`): Sicherung `{limitRaw: 900, …}`,
//! dann Schreiben abgewiesen mit „Schreibzugriff im Lese-Modus abgelehnt (Modbus fc=6)“ → Zustand `error`.

use dvhub_core::ports::KernTakt;
use dvhub_core::ports::{PortResult, RegisterRead, RegisterReadRequest};
use dvhub_core::{Ctx, Paths, SystemClock};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

struct Gx(Mutex<Vec<RegisterReadRequest>>);

#[async_trait::async_trait]
impl RegisterRead for Gx {
    async fn read(&self, req: RegisterReadRequest) -> PortResult<Vec<u16>> {
        let q = req.quantity;
        self.0.lock().expect("gx").push(req);
        Ok(vec![900; q as usize])
    }
}

#[derive(Default)]
struct Kern {
    ctrl: Map<String, Value>,
    gate: Option<String>,
}

#[async_trait::async_trait]
impl KernTakt for Kern {
    async fn apply_control_target(&mut self, target: &str, _value: f64, _source: &str, _origin: &Value) -> Value {
        panic!("kein Victron-Hebel, trotzdem {target} geschrieben");
    }
    fn ctrl_get(&self, key: &str) -> Option<Value> {
        self.ctrl.get(key).cloned()
    }
    fn ctrl_set(&mut self, key: &str, value: Value) {
        self.ctrl.insert(key.into(), value);
    }
    fn last_write(&self, _target: &str) -> Option<Value> {
        None
    }
    fn forget_last_write(&mut self, _target: &str) {}
    fn device_write_gate(&mut self, _cfg: &Value) -> Option<String> {
        self.gate.clone()
    }
}

fn setup(name: &str) -> (Ctx, Arc<Gx>, std::path::PathBuf, Value) {
    let dir = std::env::temp_dir().join(format!("p04-pstakt-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let cfg = json!({"manufacturer": "fronius", "updateChannel": "dev", "victron": {"host": "192.0.2.20", "port": 502, "unitId": 1},
        "peakShaving": {"enabled": true, "gridImportLimitW": 10000, "marginW": 300, "builtin": {"enabled": true}},
        "peakShavingBuiltin": {"limit": {"address": 40100, "scale": 10}}});
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg.clone();
    let ctx = Ctx::for_tests(c, Arc::new(SystemClock), Paths::for_tests(&dir));
    let gx = Arc::new(Gx(Mutex::new(Vec::new())));
    ctx.ports.register_read.install(gx.clone());
    (ctx, gx, dir, cfg)
}

#[tokio::test]
async fn eingebaute_funktion_sichert_schreibt_durchs_tor_und_meldet() {
    let (ctx, gx, dir, cfg) = setup("bi");
    let netz = dvhub_grid::netz::Netz::new(&ctx);
    let mut kern = Kern::default();
    netz.after_setpoints(&ctx, &cfg, &mut kern).await;

    let reads = gx.0.lock().expect("gx").clone();
    assert_eq!(reads.len(), 1, "Ist-Wert einmal gelesen");
    assert_eq!((reads[0].fc, reads[0].address, reads[0].quantity), (3, 40100, 1));
    assert_eq!(reads[0].target.as_ref().map(|t| (t.host.as_str(), t.port)), Some(("192.0.2.20", 502)));
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("peak_shaving_builtin_saved.json")).expect("Sicherung")).expect("JSON");
    assert_eq!(saved["limitRaw"], json!(900));
    assert_eq!(saved["identity"], json!("fronius|192.0.2.20|502|1|40100|"));
    let bi = &kern.ctrl["_peakShaving"]["builtin"];
    assert_eq!(bi["reason"], json!("error"), "{bi}");
    assert_eq!(bi["error"], json!("Schreibzugriff im Lese-Modus abgelehnt (Modbus fc=6)"));
    let ev: Vec<String> = ctx.events.recent(100).iter().map(|e| e.event.clone()).collect();
    assert!(ev.contains(&"peak_shaving_builtin_saved".to_string()) && ev.contains(&"peak_shaving_builtin_error".to_string()), "{ev:?}");

    // Gerät nicht erkannt (Kern `deviceWriteGate`): nichts gelesen/geschrieben, Zustand `blocked`.
    kern.gate = Some("device_not_identified".into());
    netz.after_setpoints(&ctx, &cfg, &mut kern).await;
    assert_eq!(kern.ctrl["_peakShaving"]["builtin"]["reason"], json!("device_not_identified"));
    assert_eq!(gx.0.lock().expect("gx").len(), 1);
}

#[tokio::test]
async fn ohne_eingebaute_funktion_bleibt_ctrl_unberuehrt() {
    let (ctx, gx, dir, mut cfg) = setup("aus");
    cfg["peakShavingBuiltin"] = json!(null);
    let netz = dvhub_grid::netz::Netz::new(&ctx);
    let mut kern = Kern::default();
    netz.after_setpoints(&ctx, &cfg, &mut kern).await;
    assert!(kern.ctrl.get("_peakShaving").is_none());
    assert!(gx.0.lock().expect("gx").is_empty());
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    assert!(!dir.join("peak_shaving_builtin_saved.json").exists());
}

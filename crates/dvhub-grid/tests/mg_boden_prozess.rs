//! Boden-Übergabe der zweiten GX im Prozess (`Netz::floor_hold` / `Netz::floor_handoff_maintain`, Zustand aus den
//! Scheiben, Sicherung `mgx_handoff_saved.json` im Datenordner, Schreiben über den Kern-Zugang). Soll aus Node
//! `test/multi-gx-floor-handoff.test.js` @84694cce (MQTT-Welt, Boden 5 %, zweite GX 80 %):
//! „an: erst 2704 sichern und 0 schreiben, dann Einspeise-Sollwert durchlassen“ und
//! „Neustart waehrend der Sperre: gesicherter Wert wird zurueckgeschrieben“, „Ruecklesen von vor dem
//! Schreiben bestaetigt die Sperre nicht“, „Sperre an der GX geaendert → DVhub schreibt die 0 wirklich neu“.

use dvhub_core::ports::KernTakt;
use dvhub_core::{Ctx, Paths, Slice};
use dvhub_grid::netz::Netz;
use dvhub_types::{Clock, FakeClock};
use serde_json::{Map, Value, json};
use std::sync::Arc;

struct Kern {
    clock: FakeClock,
    soc: f64,
    last_write: Map<String, Value>,
    applied: Vec<(String, f64, String)>,
}

#[async_trait::async_trait]
impl KernTakt for Kern {
    /// Wie die Node-Attrappe: hält jeden Nicht-0-Wert bei SoC ≤ Boden, gleicher Wert = übersprungen.
    async fn apply_control_target(&mut self, target: &str, value: f64, source: &str, _origin: &Value) -> Value {
        let v = if target == "maxDischargeW" && value != 0.0 && self.soc <= 5.0 { 0.0 } else { value };
        if self.last_write.get(target).and_then(|l| l["value"].as_f64()) == Some(v) {
            return json!({"ok": true, "skipped": true});
        }
        self.applied.push((target.into(), v, source.into()));
        self.last_write.insert(target.into(), json!({"value": v, "at": self.clock.now_ms()}));
        json!({"ok": true})
    }
    fn ctrl_get(&self, key: &str) -> Option<Value> {
        json!({"discretionaryWritesPaused": false, "forcedOff": false, "negativePriceActive": false}).get(key).cloned()
    }
    fn ctrl_set(&mut self, _key: &str, _value: Value) {}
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

fn setup(name: &str, saved: Option<Value>) -> (Ctx, Arc<Netz>, Value, std::path::PathBuf, FakeClock) {
    let dir = std::env::temp_dir().join(format!("p04-boden-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    if let Some(s) = saved {
        std::fs::write(dir.join("mgx_handoff_saved.json"), s.to_string()).expect("Sicherung");
    }
    let cfg = json!({"updateChannel": "dev", "victron": {"telemetryMaxAgeMs": 90000, "transport": "mqtt"},
        "optimizer": {"hardFloorSocPct": 5}, "schedule": {"evaluateMs": 5000}, "controlWrite": {"maxDischargeW": {"enabled": true}},
        "multiGx": {"enabled": true, "host": "192.168.1.20", "minSocPct": 10, "exportHandoffAtFloor": true}});
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg.clone();
    let clock = FakeClock::new(1_800_000_000_000);
    let ctx = Ctx::for_tests(c, Arc::new(clock.clone()), Paths::for_tests(&dir));
    let netz = Netz::new(&ctx);
    (ctx, netz, cfg, dir, clock)
}

struct W(dvhub_core::SliceWriter, dvhub_core::SliceWriter, FakeClock);

fn writers(ctx: &Ctx, clock: &FakeClock) -> W {
    W(ctx.state.writer(Slice::Victron).expect("victron"), ctx.state.writer(Slice::MultiGx).expect("multiGx"), clock.clone())
}

fn telemetry(w: &W, soc: f64, max_dis: f64) {
    telemetry_at(w, soc, max_dis, w.2.now_ms());
}

fn telemetry_at(w: &W, soc: f64, max_dis: f64, t: i64) {
    w.0.set(json!({"soc": soc, "maxDischargeW": max_dis,
        "fieldUpdatedAt": {"soc": t, "maxDischargeW": t}}));
    w.1.set(json!({"online": true, "socPct": 80, "minSocPct": 10, "updatedAt": t}));
}

/// Node `w.advance(ms)`: Zeit läuft weiter (Wanduhr und monotone Uhr).
fn advance(w: &W, ms: i64) {
    w.2.advance(ms);
}

fn phase(netz: &Netz) -> Value {
    netz.boden.handoff.lock().expect("Boden")["phase"].clone()
}

#[tokio::test]
async fn sperre_dann_einspeisung() {
    let (ctx, netz, cfg, dir, clock) = setup("an", None);
    let w = writers(&ctx, &clock);
    telemetry(&w, 4.0, -1.0);
    let mut kern = Kern { clock: clock.clone(), soc: 4.0, last_write: Map::new(), applied: vec![] };
    let req = json!({"target": "gridSetpointW", "requested": -3000, "source": "rule:eos"});
    let ks = json!({"ctrl": {"discretionaryWritesPaused": false}, "schedule": {"lastWrite": {}}});
    assert_eq!(netz.floor_hold(&ctx, &cfg, &req, &ks), None, "erster Takt: Boden hält noch");
    assert_eq!(phase(&netz), json!("arming"));
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("mgx_handoff_saved.json")).expect("Sicherung")).expect("JSON");
    assert_eq!(saved["savedMaxDischargeW"], json!(-1), "Ausgangswert gesichert");
    advance(&w, 5000);
    netz.floor_handoff_maintain(&ctx, &cfg, &mut kern).await;
    assert_eq!(kern.applied, [("maxDischargeW".to_string(), 0.0, "multi_gx_handoff".to_string())]);
    advance(&w, 5000);
    telemetry(&w, 4.0, 0.0);
    let ks = json!({"ctrl": {"discretionaryWritesPaused": false}, "schedule": {"lastWrite": kern.last_write.clone()}});
    assert_eq!(netz.floor_hold(&ctx, &cfg, &req, &ks), Some(-3000.0), "jetzt geht die Einspeisung durch");
    assert_eq!(phase(&netz), json!("active"));
    netz.floor_handoff_maintain(&ctx, &cfg, &mut kern).await;
    assert_eq!(netz.boden.handoff.lock().expect("Boden")["mainDischargeBlocked"], json!(true));
    assert_eq!(kern.applied.len(), 1, "keine weiteren 2704-Schreibvorgänge");
}

#[tokio::test]
async fn neustart_schreibt_gesicherten_wert_zurueck() {
    let (ctx, netz, cfg, dir, clock) = setup("neustart", Some(json!({"savedMaxDischargeW": 4000, "at": 1})));
    let w = writers(&ctx, &clock);
    telemetry(&w, 30.0, 0.0);
    let mut kern = Kern { clock: clock.clone(), soc: 30.0, last_write: Map::new(), applied: vec![] };
    netz.floor_handoff_maintain(&ctx, &cfg, &mut kern).await;
    assert_eq!(kern.applied, [("maxDischargeW".to_string(), 4000.0, "multi_gx_handoff_restore".to_string())]);
    advance(&w, 5000);
    telemetry(&w, 30.0, 4000.0);
    netz.floor_handoff_maintain(&ctx, &cfg, &mut kern).await;
    assert_eq!(phase(&netz), json!("off"));
    dvhub_core::durable::settle(std::time::Duration::from_secs(10));
    assert!(!dir.join("mgx_handoff_saved.json").exists(), "Sicherung gelöscht");
}

fn ks(kern: &Kern) -> Value {
    json!({"ctrl": {"discretionaryWritesPaused": false}, "schedule": {"lastWrite": kern.last_write.clone()}})
}

const REQ: &str = r#"{"target": "gridSetpointW", "requested": -3000, "source": "rule:eos"}"#;

#[tokio::test]
async fn ruecklesung_von_vor_dem_schreiben_bestaetigt_nicht() {
    let (ctx, netz, cfg, _dir, clock) = setup("p1", None);
    let w = writers(&ctx, &clock);
    let t0 = clock.now_ms();
    telemetry_at(&w, 4.0, 5000.0, t0);
    let mut kern = Kern { clock: clock.clone(), soc: 4.0, last_write: Map::new(), applied: vec![] };
    let req: Value = serde_json::from_str(REQ).expect("req");
    netz.floor_hold(&ctx, &cfg, &req, &ks(&kern));
    advance(&w, 5000);
    netz.floor_handoff_maintain(&ctx, &cfg, &mut kern).await;
    telemetry_at(&w, 4.0, 0.0, t0); // GX übernimmt, Stempel noch vom Poll davor
    assert_eq!(netz.floor_hold(&ctx, &cfg, &req, &ks(&kern)), None, "Messwert stammt nicht von nach dem Schreiben");
    advance(&w, 5000);
    telemetry(&w, 4.0, 0.0);
    assert_eq!(netz.floor_hold(&ctx, &cfg, &req, &ks(&kern)), Some(-3000.0));
}

#[tokio::test]
async fn geaenderte_sperre_wird_wirklich_neu_geschrieben() {
    let (ctx, netz, cfg, _dir, clock) = setup("p2", None);
    let w = writers(&ctx, &clock);
    telemetry(&w, 4.0, -1.0);
    let mut kern = Kern { clock: clock.clone(), soc: 4.0, last_write: Map::new(), applied: vec![] };
    let req: Value = serde_json::from_str(REQ).expect("req");
    netz.floor_hold(&ctx, &cfg, &req, &ks(&kern));
    advance(&w, 5000);
    netz.floor_handoff_maintain(&ctx, &cfg, &mut kern).await;
    advance(&w, 5000);
    telemetry(&w, 4.0, 0.0);
    assert_eq!(netz.floor_hold(&ctx, &cfg, &req, &ks(&kern)), Some(-3000.0));
    advance(&w, 5000);
    telemetry(&w, 4.0, 5000.0); // jemand stellt an der GX 5000 W ein
    assert_eq!(netz.floor_hold(&ctx, &cfg, &req, &ks(&kern)), None, "Boden hält wieder");
    advance(&w, 10000);
    netz.floor_handoff_maintain(&ctx, &cfg, &mut kern).await;
    let zeros = kern.applied.iter().filter(|a| a.0 == "maxDischargeW" && a.1 == 0.0).count();
    assert_eq!(zeros, 2, "zweites echtes Schreiben");
    advance(&w, 5000);
    telemetry(&w, 4.0, 0.0);
    assert_eq!(netz.floor_hold(&ctx, &cfg, &req, &ks(&kern)), Some(-3000.0));
}

/// Node-Sonde 08.12. (`createFloorHandoff`, MQTT, Store aus): letzter Write des Kerns (5000 W) jünger als die
/// Rücklesung → keine Sicherung (Phase `off`); nach einem Poll danach → `arming`.
#[tokio::test]
async fn ruecklesung_aelter_als_letzter_kern_write_sichert_nicht() {
    let (ctx, netz, cfg, _dir, clock) = setup("lw", None);
    let w = writers(&ctx, &clock);
    let t0 = clock.now_ms();
    telemetry_at(&w, 4.0, 5000.0, t0 - 1000);
    let mut lw = Map::new();
    lw.insert("maxDischargeW".into(), json!({"value": 5000, "at": t0}));
    let kern = Kern { clock: clock.clone(), soc: 4.0, last_write: lw, applied: vec![] };
    let req: Value = serde_json::from_str(REQ).expect("req");
    assert_eq!(netz.floor_hold(&ctx, &cfg, &req, &ks(&kern)), None);
    assert_eq!(phase(&netz), json!("off"));
    advance(&w, 5000);
    telemetry(&w, 4.0, 5000.0);
    assert_eq!(netz.floor_hold(&ctx, &cfg, &req, &ks(&kern)), None);
    assert_eq!(phase(&netz), json!("arming"));
}

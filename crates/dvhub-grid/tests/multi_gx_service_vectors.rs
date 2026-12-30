//! Dienst der zweiten GX (`dvhub_grid::multi_gx_multi_gx::MultiGx`) gegen Node `createMultiGx` @84694cce: 120 Folgen
//! à 30 Takte mit nachgebildetem Transport und Tor (`tests/data/multi-gx-service.json.gz`, Werkzeug
//! `tools/mgx-service-vectors.mjs`, fester Samen). Je Takt dieselben Aufrufe (Lesen, Freigabe, Schreiben samt
//! Registerwörtern, Verfügbarkeit, Log) in derselben Reihenfolge und derselbe `state.multiGx` danach.

use dvhub_config::js::normalize_numbers;
use dvhub_grid::multi_gx_multi_gx::{MgConf, MgEnv, MultiGx, release_state};
use serde_json::{Value, json};
use std::collections::VecDeque;

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/multi-gx-service.json.gz");

struct Env {
    t: Value,
    want: VecDeque<Value>,
    calls: Vec<Value>,
    published: Option<Value>,
}

impl Env {
    fn next(&mut self, kind: &str) -> Value {
        match self.want.pop_front() {
            Some(c) if c[0] == json!(kind) => c,
            other => panic!("erwartet {other:?}, Rust ruft {kind}"),
        }
    }
}

#[async_trait::async_trait]
impl MgEnv for Env {
    fn now(&mut self) -> f64 {
        self.t["now"].as_f64().expect("now")
    }
    fn mono(&mut self) -> f64 {
        self.t["mono"].as_f64().expect("mono")
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.t["cfg"].clone().into()
    }
    fn state(&mut self) -> Value {
        self.t["state"].clone()
    }
    fn battery_power_stamp(&mut self) -> Option<f64> {
        self.t["bpStamp"].as_f64()
    }
    async fn read(&mut self, c: &MgConf, fc: u8, address: u16, quantity: u16) -> Result<Value, String> {
        let args = json!({"host": c.host, "port": c.port, "unitId": c.unit_id, "fc": fc, "address": address, "quantity": quantity, "timeoutMs": 1500});
        let w = self.next("read");
        let r = w.get(2).cloned().unwrap_or(Value::Null);
        self.calls.push(json!(["read", args, r]));
        if r == json!("throw") { Err("Zeitüberschreitung".into()) } else { Ok(r) }
    }
    fn sync_release(&mut self, cfg: &Value) {
        let _ = self.next("release");
        self.calls.push(json!(["release", "gx2", release_state(cfg)]));
    }
    async fn submit(&mut self, op: Value) -> Result<(), String> {
        let w = self.next("submit");
        self.calls.push(json!(["submit", op, w[2]]));
        match w[2].as_str() {
            Some(e) => Err(e.to_string()),
            None => Ok(()),
        }
    }
    fn on_availability(&mut self, included: bool) {
        let _ = self.next("avail");
        self.calls.push(json!(["avail", included]));
    }
    fn publish(&mut self, v: Value) {
        self.published = Some(v);
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>) {
        let _ = self.next("log");
        self.calls.push(json!(["log", event, data, level]));
    }
}

#[tokio::test]
async fn zweite_gx_wie_node() {
    let out = std::process::Command::new("gzip").args(["-dc", DATA]).output().expect("gzip fehlt");
    assert!(out.status.success());
    let sessions: Vec<Value> = serde_json::from_slice(&out.stdout).expect("JSON");
    let (mut n, mut writes, mut fails) = (0usize, 0usize, Vec::<String>::new());
    'folge: for (si, s) in sessions.iter().enumerate() {
        let mut mg = MultiGx::new();
        let mut last: Option<Value> = None;
        for (k, t) in s["ticks"].as_array().expect("Takte").iter().enumerate() {
            n += 1;
            let mut env = Env {
                t: t.clone(),
                want: t["calls"].as_array().expect("Aufrufe").iter().cloned().collect(),
                calls: vec![],
                published: None,
            };
            let res = futures_like(mg.tick(&mut env)).await;
            if let Some(p) = env.published.take() {
                last = Some(p);
            }
            writes += env.calls.iter().filter(|c| c[0] == json!("submit")).count();
            let mut got = json!({"calls": env.calls, "threw": res.err(), "after": last});
            let mut want = json!({"calls": t["calls"], "threw": t["threw"], "after": t["after"]});
            normalize_numbers(&mut got);
            normalize_numbers(&mut want);
            if got != want {
                fails.push(format!("Folge {si} Takt {k}:\n rust {got}\n node {want}"));
                continue 'folge;
            }
        }
    }
    println!("{n} Takte, {writes} Schreibvorgänge");
    assert!(fails.is_empty(), "{} Folgen weichen ab:\n{}", fails.len(), fails.iter().take(3).cloned().collect::<Vec<_>>().join("\n"));
    assert!(n >= 3600 && writes >= 800);
}

async fn futures_like<F: std::future::Future>(f: F) -> F::Output {
    f.await
}

/// Not-Halt am zweiten GX: Register 2716 (oder Lesefehler) und die Zahl der Schreibfehler.
struct Halt {
    cfg: Value,
    regs: Option<Value>,
    fail: usize,
    ops: Vec<Value>,
}
#[async_trait::async_trait]
impl MgEnv for Halt {
    fn now(&mut self) -> f64 {
        0.0
    }
    fn mono(&mut self) -> f64 {
        0.0
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.cfg.clone().into()
    }
    fn state(&mut self) -> Value {
        Value::Null
    }
    fn battery_power_stamp(&mut self) -> Option<f64> {
        None
    }
    async fn read(&mut self, _c: &MgConf, fc: u8, address: u16, quantity: u16) -> Result<Value, String> {
        assert_eq!((fc, address, quantity), (3, 2716, 2));
        self.regs.clone().ok_or_else(|| "Zeitüberschreitung".into())
    }
    fn sync_release(&mut self, _cfg: &Value) {}
    async fn submit(&mut self, op: Value) -> Result<(), String> {
        self.ops.push(op["args"]["values"].clone());
        if self.fail > 0 {
            self.fail -= 1;
            return Err("timeout".into());
        }
        Ok(())
    }
    fn on_availability(&mut self, _included: bool) {}
    fn publish(&mut self, _v: Value) {}
    fn log(&mut self, _event: &str, _data: Value, _level: Option<&str>) {}
}

/// Eigener Sollwert → einmal 0 W, wiederholt nur nach einem Fehler; fremder Wert und schon 0 → kein Write; nicht lesbar → offen.
#[tokio::test]
async fn not_halt_nimmt_nur_den_eigenen_sollwert_zurueck() {
    let out = std::process::Command::new("gzip").args(["-dc", DATA]).output().expect("gzip fehlt");
    let sessions: Vec<Value> = serde_json::from_slice(&out.stdout).expect("JSON");
    let steht = |t: &Value| {
        let c = t["calls"].as_array()?.iter().rfind(|c| c[0] == "submit")?;
        (c[2].is_null() && c[1]["value"] != json!(0)).then(|| c[1]["args"]["values"].clone())
    };
    let ticks = |i: usize| sessions[i]["ticks"].as_array().expect("Takte").clone();
    let (i, k, eigen) =
        (0..sessions.len()).find_map(|i| ticks(i).iter().enumerate().find_map(|(k, t)| Some((i, k, steht(t)?)))).expect("Sollwert steht");
    for (regs, fail, want) in [
        (Some(eigen.clone()), 0, "zurueck"),
        (Some(eigen.clone()), 1, "zurueck"),
        (Some(json!([0, 0])), 0, "already_neutral"),
        (Some(json!([0, 4321])), 0, "foreign_setpoint"),
        (None, 0, "offen"),
    ] {
        let mut mg = MultiGx::new();
        for t in &ticks(i)[..=k] {
            let want = t["calls"].as_array().expect("Aufrufe").iter().cloned().collect();
            let _ = mg.tick(&mut Env { t: t.clone(), want, calls: vec![], published: None }).await;
        }
        let mut h = Halt { cfg: ticks(i)[k]["cfg"].clone(), regs, fail, ops: vec![] };
        for _ in 0..fail {
            assert_eq!(mg.emergency_stop(&mut h).await["ok"], false);
        }
        let r = mg.emergency_stop(&mut h).await;
        match want {
            "zurueck" => assert_eq!((r, h.ops.clone()), (json!({"ok": true, "value": 0}), vec![json!([0, 0]); fail + 1])),
            "offen" => assert!(r["ok"] == false && r["error"].as_str().is_some_and(|e| e.contains("nicht lesbar")) && h.ops.is_empty()),
            grund => assert!(r["reason"] == grund && h.ops.is_empty(), "{r}"),
        }
        if want != "offen" {
            assert_eq!(mg.emergency_stop(&mut h).await, Value::Null, "danach nichts mehr");
        }
    }
}

/// Zweiter GX mit einem Ziel, das der Test vorgibt: Lesen geht, die ersten `ok` Schreibversuche gelingen, die übrigen scheitern.
struct Strecke {
    cfg: Value,
    t: f64,
    ziel_w: f64,
    ok: usize,
    ops: Vec<Value>,
}
#[async_trait::async_trait]
impl MgEnv for Strecke {
    fn now(&mut self) -> f64 {
        self.t
    }
    fn mono(&mut self) -> f64 {
        self.t
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.cfg.clone().into()
    }
    fn state(&mut self) -> Value {
        json!({"victron": {"batteryPowerW": self.ziel_w, "soc": 50, "minSocPct": 10, "gridSetpointW": 0}, "ctrl": {},
            "meter": {"ok": true, "grid_total_w": 0}})
    }
    fn battery_power_stamp(&mut self) -> Option<f64> {
        None
    }
    async fn read(&mut self, _c: &MgConf, _fc: u8, address: u16, quantity: u16) -> Result<Value, String> {
        Ok(match address {
            843 => json!([50]),
            2901 => json!([100]),
            _ => json!(vec![0; usize::from(quantity)]),
        })
    }
    fn sync_release(&mut self, _cfg: &Value) {}
    async fn submit(&mut self, op: Value) -> Result<(), String> {
        self.ops.push(op["args"]["values"].clone());
        if self.ops.len() > self.ok { Err("timeout".into()) } else { Ok(()) }
    }
    fn on_availability(&mut self, _included: bool) {}
    fn publish(&mut self, _v: Value) {}
    fn log(&mut self, _event: &str, _data: Value, _level: Option<&str>) {}
}

/// F1-3: Nach vielen gescheiterten Schreibversuchen erkennt der Not-Halt den eigenen Sollwert immer noch: den bestätigten, und einen, der
/// ohne Antwort doch angekommen ist.
#[tokio::test]
async fn not_halt_kennt_den_eigenen_sollwert_nach_vielen_fehlern() {
    let cfg = json!({"_updateChannel": "dev", "updateChannel": "dev", "gridPositiveMeans": "grid_import",
        "multiGx": {"enabled": true, "host": "192.0.2.7", "batteryCapacityWh": 20000, "maxChargeW": 20000, "maxDischargeW": 20000, "rampWPerS": 5000, "deadbandW": 0},
        "optimizer": {"batteryCapacityWh": 20000, "maxChargeW": 20000, "maxDischargeW": 20000}});
    for stehen_geblieben in [0, 1] {
        let mut mg = MultiGx::new();
        let mut e = Strecke { cfg: cfg.clone(), t: 1_796_000_000_000.0, ziel_w: 6000.0, ok: usize::MAX, ops: vec![] };
        // Bis ein Sollwert steht; danach scheitert jeder Versuch.
        for _ in 0..5 {
            e.t += 5000.0;
            mg.tick(&mut e).await.expect("Takt");
        }
        let bestaetigt = e.ops.last().cloned().expect("geschrieben");
        assert_ne!(bestaetigt, json!([0, 0]), "Sollwert steht");
        e.ok = 0;
        let ab = e.ops.len();
        for i in 0..40 {
            e.t += 5000.0;
            e.ziel_w = 6500.0 + 100.0 * f64::from(i);
            mg.tick(&mut e).await.expect("Takt");
        }
        let versucht = &e.ops[ab..];
        assert!(versucht.len() > 8 && !versucht[8..].contains(&versucht[0]), "alte Werte wären verdrängt: {versucht:?}");
        let regs = if stehen_geblieben == 0 { bestaetigt } else { versucht[0].clone() };
        let mut h = Halt { cfg: cfg.clone(), regs: Some(regs), fail: 0, ops: vec![] };
        let r = mg.emergency_stop(&mut h).await;
        assert_eq!((r, h.ops), (json!({"ok": true, "value": 0}), vec![json!([0, 0])]), "Fall {stehen_geblieben}");
    }
}

/// Adresse des zweiten GX geändert, während der eigene Sollwert dort steht: der Not-Halt sagt es, statt „fremd“ zu melden.
#[tokio::test]
async fn not_halt_nach_adresswechsel_meldet_den_alten_sollwert() {
    let out = std::process::Command::new("gzip").args(["-dc", DATA]).output().expect("gzip fehlt");
    let sessions: Vec<Value> = serde_json::from_slice(&out.stdout).expect("JSON");
    let steht = |t: &Value| {
        t["calls"]
            .as_array()
            .and_then(|c| c.iter().rfind(|c| c[0] == "submit"))
            .is_some_and(|c| c[2].is_null() && c[1]["value"] != json!(0))
    };
    let (i, k) =
        (0..sessions.len()).find_map(|i| Some((i, sessions[i]["ticks"].as_array()?.iter().position(steht)?))).expect("Sollwert steht");
    let ticks = sessions[i]["ticks"].as_array().expect("Takte");
    let mut mg = MultiGx::new();
    for t in &ticks[..=k] {
        let want = t["calls"].as_array().expect("Aufrufe").iter().cloned().collect();
        let _ = mg.tick(&mut Env { t: t.clone(), want, calls: vec![], published: None }).await;
    }
    let mut cfg = ticks[k]["cfg"].clone();
    cfg["multiGx"]["host"] = json!("192.0.2.77");
    let mut h = Halt { cfg, regs: Some(json!([0, 4321])), fail: 0, ops: vec![] };
    let r = mg.emergency_stop(&mut h).await;
    assert_eq!((&r["ok"], &r["retry"], h.ops.len()), (&json!(false), &json!(false), 0), "{r}");
}

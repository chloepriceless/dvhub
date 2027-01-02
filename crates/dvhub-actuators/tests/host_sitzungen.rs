//! Host-Sitzungen (S) nach `test/battery-actuator-framework.test.js`, `battery-actuator-orphan.test.js`,
//! `battery-actuator-b-e2e.test.js` @84694cce: der echte Rahmen (`host.rs`) mit echten Aktuatoren an einem
//! Registerbild; das Tor ist ein Prüf-Tor (Not-Halt sperrt alles außer der zugelassenen Rücknahme).
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_actuators::battery_core::Lv;
use dvhub_actuators::host::{BatteryActuatorHost, HostEnv};
use dvhub_actuators::js::{JsError, JsResult};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct Env {
    cfg: Mutex<Value>,
    regs: Mutex<BTreeMap<u32, u16>>,
    writes: Mutex<Vec<(u32, Vec<u16>, String)>>,
    ops: Mutex<Vec<Value>>,
    logs: Mutex<Vec<String>>,
    halted: Mutex<bool>,
    paused_at: Mutex<f64>,
    mono: Mutex<f64>,
    dir: Option<PathBuf>,
    device_gate: Mutex<Option<String>>,
}

fn goodwe_cfg(enabled: bool, manufacturer: &str) -> Value {
    json!({
        "manufacturer": manufacturer,
        "goodwe": {"controlEnabled": true},
        "victron": {"host": "127.0.0.1", "port": 30651, "unitId": 247},
        "optimizer": {"maxChargeW": 5000, "maxDischargeW": 5000, "hardFloorSocPct": 10},
        "controlWrite": {"gridSetpointW": {"enabled": enabled, "emulate": "goodwe-et", "batteryActuator": {"bandW": 300, "gain": 0.7}}},
    })
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-p06-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

impl Env {
    fn new(cfg: Value, regs: &[(u32, u16)], dir: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            cfg: Mutex::new(cfg),
            regs: Mutex::new(regs.iter().copied().collect()),
            writes: Mutex::new(Vec::new()),
            ops: Mutex::new(Vec::new()),
            logs: Mutex::new(Vec::new()),
            halted: Mutex::new(false),
            paused_at: Mutex::new(0.0),
            mono: Mutex::new(1_000_000.0),
            dir,
            device_gate: Mutex::new(None),
        })
    }
    fn reg(&self, a: u32) -> u16 {
        self.regs.lock().unwrap()[&a]
    }
    fn writes(&self) -> Vec<(u32, Vec<u16>, String)> {
        self.writes.lock().unwrap().clone()
    }
    fn clear(&self) {
        self.writes.lock().unwrap().clear();
    }
    fn count(&self, ev: &str) -> usize {
        self.logs.lock().unwrap().iter().filter(|l| *l == ev).count()
    }
    fn halt(&self, at: f64) {
        *self.halted.lock().unwrap() = true;
        *self.paused_at.lock().unwrap() = at;
    }
}

#[async_trait]
impl HostEnv for Env {
    // Unter Last reichen die 100 ms des Programms nicht immer, um die gespeicherten Stände zu lesen.
    fn lookup_wait(&self) -> std::time::Duration {
        std::time::Duration::from_secs(10)
    }
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.cfg.lock().unwrap().clone().into()
    }
    fn now(&self) -> f64 {
        1_796_731_200_000.0
    }
    fn mono_now(&self) -> f64 {
        *self.mono.lock().unwrap()
    }
    fn halted(&self) -> bool {
        *self.halted.lock().unwrap()
    }
    fn paused_at(&self) -> f64 {
        *self.paused_at.lock().unwrap()
    }
    fn telemetry(&self, _m: Option<f64>) -> Value {
        json!({"gridImportW": 1500, "batteryW": 0, "pvW": 0, "loadW": 3000, "socPct": 60})
    }
    fn feed_in_blocked(&self) -> bool {
        false
    }
    fn charge_blocked(&self) -> bool {
        false
    }
    fn push_log(&self, event: &str, _data: Value, _level: Lv) {
        self.logs.lock().unwrap().push(event.into());
    }
    fn device_gate(&self) -> Option<String> {
        self.device_gate.lock().unwrap().clone()
    }
    fn state_path_for(&self, name: &str) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join(format!("battery_actuator_{name}.json")))
    }
    async fn read(&self, _fc: u8, address: u32, count: u32, _unit: Option<u16>) -> JsResult<Vec<u16>> {
        let r = self.regs.lock().unwrap();
        (0..count).map(|i| r.get(&(address + i)).copied().ok_or_else(|| JsError::new("modbus exception 2"))).collect()
    }
    async fn gate_submit(&self, op: Value, run_in_halt: bool) -> JsResult<Value> {
        self.ops.lock().unwrap().push(op.clone());
        if *self.halted.lock().unwrap() && !run_in_halt {
            return Ok(json!({"outcome": "blocked_nothalt", "detail": "not_halt", "opId": "t"}));
        }
        let a = &op["legacy"]["args"][0];
        let addr = a["address"].as_u64().unwrap() as u32;
        let words: Vec<u16> = match a.get("values") {
            Some(Value::Array(v)) => v.iter().map(|x| x.as_u64().unwrap() as u16).collect(),
            _ => vec![a["value"].as_u64().unwrap() as u16],
        };
        let mut r = self.regs.lock().unwrap();
        for (i, w) in words.iter().enumerate() {
            r.insert(addr + i as u32, *w);
        }
        self.writes.lock().unwrap().push((addr, words, op["action"].as_str().unwrap().to_string()));
        // Node-Tor: `result` = Rückgabe der Senke (`'result' in res`).
        Ok(json!({"outcome": "ok", "result": null}))
    }
}

const GW: [(u32, u16); 3] = [(47505, 10), (47511, 0x0001), (47512, 0)];

fn host(env: &Arc<Env>) -> BatteryActuatorHost {
    BatteryActuatorHost::new(Arc::clone(env) as Arc<dyn HostEnv>)
}

#[tokio::test]
async fn sollwert_geht_ueber_das_tor_am_geraet_battery_name_und_besitz_steht_in_der_datei() {
    let dir = tmpdir("tor");
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, Some(dir.clone()));
    let h = host(&env);
    let r = h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos_optimization", &json!({})).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(env.writes(), vec![(47511, vec![0x0c, 2450], "command".into())]);
    let op = env.ops.lock().unwrap()[0].clone();
    assert_eq!(op["device"], "battery-goodwe-et");
    assert_eq!(op["kind"], "write");
    assert_eq!(op["legacy"]["fn"], "mbWriteMultiple");
    assert_eq!(op["legacy"]["args"][0]["unitId"], 247, "Verbindung aus der Config");
    assert_eq!(op["x-devicePolicies"]["goodweEmsMode"]["class"], "battery_grid");
    let st: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("battery_actuator_goodwe-et.json")).unwrap()).unwrap();
    assert_eq!(st["owned"], true);
    assert_eq!(st["endpointKey"], "127.0.0.1:30651:247");
    assert_eq!(h.status_value()["goodwe-et"]["owns"], true);
    assert_eq!(h.accept_seq_of("goodwe-et"), 1);
    let r = h.apply_setpoint_raw("sungrow-ems", "gridSetpointW", -2000.0, "x", &json!({})).await;
    assert_eq!(r["error"], "unsupported emulate: sungrow-ems");
}

#[tokio::test]
async fn not_halt_genau_eine_ruecknahme_danach_still() {
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, None);
    let h = host(&env);
    h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    env.clear();
    env.halt(111.0);
    let r = h.emergency_stop().await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(env.writes(), vec![(47511, vec![1, 0], "haltNeutralize".into())]);
    assert_eq!(h.emergency_stop().await["reason"], "already_done");
    env.clear();
    h.tick_all().await;
    let r = h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    assert_eq!(r["error"], "emergency_stop_active");
    assert!(env.writes().is_empty());
    // Ohne Besitz: nichts zurückgesetzt (H-8).
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, None);
    let h = host(&env);
    env.halt(5.0);
    assert_eq!(h.emergency_stop().await["ok"], true);
    assert!(env.writes().is_empty());
}

/// GoodWe mit Frist: Fällt das Gerät im Not-Halt auf 255, geht „Auto“ als Rücknahme durch das Tor – sonst bliebe es stehen.
#[tokio::test]
async fn not_halt_rueckfall_nach_frist_wird_ueber_das_tor_beendet() {
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, None);
    let h = host(&env);
    h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    env.halt(111.0);
    assert_eq!(h.emergency_stop().await["ok"], true);
    env.clear();
    env.regs.lock().unwrap().insert(47511, 255);
    *env.mono.lock().unwrap() += 6_000.0;
    h.tick_all().await;
    assert_eq!(env.writes(), vec![(47511, vec![1, 0], "haltNeutralize".into())]);
    assert_eq!(env.reg(47511), 1);
}

#[tokio::test]
async fn neustart_mit_besitz_stellt_im_takt_zurueck() {
    let dir = tmpdir("neustart");
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, Some(dir.clone()));
    host(&env).apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    env.clear();
    let h2 = host(&env);
    h2.tick_all().await;
    assert_eq!(env.count("battery_actuator_owned_after_restart"), 1);
    assert_eq!(env.writes(), vec![(47511, vec![1, 0], "autoRestore".into())]);
    assert_eq!(env.reg(47511), 1);
}

#[tokio::test]
async fn neustart_an_anderem_geraet_uebernimmt_keinen_fremden_besitz() {
    // Sicherung gehört zu 127.0.0.1; nach dem Neustart zeigt die Config auf ein anderes Gerät → kein Besitz, kein Write.
    let dir = tmpdir("neustart-anderes-geraet");
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, Some(dir.clone()));
    host(&env).apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    env.clear();
    env.cfg.lock().unwrap()["victron"]["host"] = "127.0.0.2".into();
    let h2 = host(&env);
    h2.tick_all().await;
    assert_eq!(env.count("battery_actuator_owned_after_restart"), 0);
    assert!(env.writes().is_empty(), "{:?}", env.writes());
}

#[tokio::test]
async fn verwaist_gleicher_hersteller_stellt_zurueck_anderer_meldet_einmal() {
    let dir = tmpdir("waise-gleich");
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, Some(dir.clone()));
    host(&env).apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    env.clear();
    *env.cfg.lock().unwrap() = goodwe_cfg(false, "goodwe-et");
    let h2 = host(&env);
    h2.tick_all().await;
    assert_eq!(env.reg(47511), 1, "Kundenwert Auto zurück");
    let st: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("battery_actuator_goodwe-et.json")).unwrap()).unwrap();
    assert_ne!(st["owned"], true);

    let dir = tmpdir("waise-anders");
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, Some(dir.clone()));
    host(&env).apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    env.clear();
    let mut c = goodwe_cfg(false, "sofar");
    c["controlWrite"]["gridSetpointW"]["emulate"] = "sofar".into();
    *env.cfg.lock().unwrap() = c;
    let h2 = host(&env);
    h2.tick_all().await;
    h2.tick_all().await;
    assert!(env.writes().is_empty(), "keine GoodWe-Register");
    assert_eq!(env.count("battery_actuator_orphan"), 1);
}

#[tokio::test]
async fn verbindungswechsel_verwirft_ohne_write_und_sicherung_bleibt_beim_alten_geraet() {
    let dir = tmpdir("wechsel");
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, Some(dir.clone()));
    let h = host(&env);
    h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    env.clear();
    env.cfg.lock().unwrap()["victron"]["host"] = "127.0.0.2".into();
    env.regs.lock().unwrap().insert(47511, 1); // neues Gerät in Auto
    h.tick_all().await;
    assert_eq!(env.count("battery_actuator_abandoned"), 1);
    // Die neue Instanz sieht die Sicherung des alten Geräts nicht (endpointKey) → kein Rückschreiben.
    let r = h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -100.0, "eos", &json!({})).await;
    assert_eq!(r["ok"], true, "{r}");
    assert!(env.writes().is_empty(), "{:?}", env.writes());
}

#[tokio::test]
async fn unsichere_config_und_unerkanntes_geraet_schreiben_nicht() {
    let mut c = goodwe_cfg(true, "goodwe-et");
    c["writeSafety"] = json!({"ok": false, "reason": "setup_incomplete"});
    let env = Env::new(c, &GW, None);
    let h = host(&env);
    let r = h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    assert!(r["error"].as_str().unwrap().contains("config_unsafe_setup_incomplete"), "{r}");
    assert!(env.writes().is_empty());
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, None);
    let h = host(&env);
    h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    env.clear();
    *env.device_gate.lock().unwrap() = Some("device_unidentified".into());
    *env.mono.lock().unwrap() += 200_000.0;
    h.tick_all().await;
    let r = h.revoke_raw("goodwe-et", "x", None).await;
    assert_eq!(r["error"], "device_unidentified");
    env.halt(9.0);
    let r = h.emergency_stop().await;
    assert_eq!(r["ok"], false, "Besitz ohne erkanntes Gerät ist ehrlich ein Fehler: {r}");
    assert!(env.writes().is_empty());
}

#[tokio::test]
async fn ruecknahme_nur_ohne_neueren_sollwert() {
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, None);
    let h = host(&env);
    h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await;
    let seq = h.accept_seq_of("goodwe-et");
    h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2100.0, "eos", &json!({})).await;
    env.clear();
    assert_eq!(h.revoke_raw("goodwe-et", "grid_charge", Some(seq)).await["reason"], "newer_setpoint");
    assert!(env.writes().is_empty());
    let r = h.revoke_raw("goodwe-et", "grid_charge", Some(seq + 1)).await;
    assert_eq!(r["revoked"], true, "{r}");
    assert_eq!(env.writes(), vec![(47511, vec![1, 0], "autoRestore".into())]);
}

#[tokio::test]
async fn dienst_setzt_den_port_ein_und_schreibt_ueber_das_nur_lese_tor_nichts() {
    let ctx = dvhub_core::Ctx::for_tests(
        dvhub_core::empty_config("/x/config.json"),
        Arc::new(dvhub_core::FakeClock::new(0)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p06-dienst-{}", std::process::id()))),
    );
    assert!(!ctx.ports.battery.get().supports("solis"), "vorher Leer-Port");
    let svcs = dvhub_actuators::services(&ctx);
    assert_eq!(svcs.iter().map(|s| s.name()).collect::<Vec<_>>(), vec!["batteryActuators", "curtailment"]);
    Arc::clone(&svcs[0]).start(ctx.clone()).await.unwrap();
    let port = ctx.ports.battery.get();
    assert!(port.supports("solis"));
    assert!(!port.supports("sungrow-ems"));
    let r = port
        .apply_setpoint("goodwe-et", dvhub_core::ports::actuators::BatteryTarget::GridSetpointW, -2000.0, "eos", Default::default())
        .await;
    // Ohne Messwerte bleibt der Regler im Eigenverbrauch (Node: ok, idle) — kein Besitz, nichts geschrieben.
    assert!(r.ok, "{r:?}");
    let st = port.status();
    assert_eq!(st.len(), 1);
    assert!(!st[0].owns);
    svcs[0].stop().await;
}

/// Port-Form an den Kern: „zurückgestellt“ (Deye LP1 ohne Quelle, Node `{ok:false, deferred:true,
/// refused:true}`) ist keine Abweisung. Node `schedule-eval.js:2543` `emsFailure = r?.blocked !== true`: ohne `blocked`
/// hält der Kern den Sollwert (`emsFailure`), `deferred` unterdrückt das `control_write_error`, ohne `readError: true`.
/// Gegenprobe Node 84694cce (Nachzug 08.12.): `{ok:false, error, emsFailure:true}`, 0 × `control_write_error`, 0 × revoke.
#[tokio::test]
async fn zurueckgestellt_ist_am_port_keine_abweisung() {
    use dvhub_core::ports::actuators::{BatteryActuator, BatteryTarget};
    let env = Env::new(json!({"controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "deye-lp1"}}}), &[], None);
    let h = host(&env);
    let r = BatteryActuator::apply_setpoint(&h, "deye-lp1", BatteryTarget::GridSetpointW, -2000.0, "eos", Default::default()).await;
    assert!(!r.ok && r.deferred, "{r:?}");
    assert!(!r.blocked, "deferred ist keine Abweisung (sonst fehlt emsFailure im Kern): {r:?}");
    assert!(!r.read_error && !r.release_pending, "{r:?}");
    assert_eq!(r.error.as_deref(), Some(dvhub_actuators::deye_lp1::NO_SOURCE));
    assert!(env.writes().is_empty());
    // Gegenprobe: im Not-Halt ist es eine echte Abweisung (`blocked`), nicht „zurückgestellt“.
    env.halt(1.0);
    let r = BatteryActuator::apply_setpoint(&h, "deye-lp1", BatteryTarget::GridSetpointW, -2000.0, "eos", Default::default()).await;
    assert!(!r.ok && r.blocked && !r.deferred, "{r:?}");
    assert_eq!(r.error.as_deref(), Some("emergency_stop_active"));
}

/// Not-Halt am Port (Node `control-commands.js:236–244` `devices.batteryActuators = await
/// ctx.batteryActuators?.emergencyStop?.()`): das echte Host-Ergebnis unter `batteryActuators`, auch ohne Instanz
/// (Node `{ok:true, skipped:true, reason:'none'}`), nicht das pauschale `{ok:true}` der Vorgabe.
#[tokio::test]
async fn not_halt_am_port_meldet_das_host_ergebnis() {
    use dvhub_core::ports::actuators::BatteryActuator;
    let env = Env::new(json!({}), &[], None);
    let h = host(&env);
    env.halt(1.0);
    assert_eq!(
        BatteryActuator::emergency_stop(&h).await,
        vec![("batteryActuators".to_string(), json!({"ok": true, "skipped": true, "reason": "none"}))]
    );
    let env = Env::new(goodwe_cfg(true, "goodwe-et"), &GW, None);
    let h = host(&env);
    assert_eq!(h.apply_setpoint_raw("goodwe-et", "gridSetpointW", -2000.0, "eos", &json!({})).await["ok"], true);
    env.clear();
    env.halt(2.0);
    let r = BatteryActuator::emergency_stop(&h).await;
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0].0, "batteryActuators");
    assert_eq!(r[0].1["ok"], true, "{r:?}");
    assert!(r[0].1["actuators"]["goodwe-et"].is_object(), "Ergebnis je Aktuator wie Node: {r:?}");
    assert_eq!(env.writes(), vec![(47511, vec![1, 0], "haltNeutralize".into())], "genau eine Rücknahme");
    // Zweiter Aufruf im selben Halt: Node `already_done`, nichts geschrieben.
    env.clear();
    assert_eq!(BatteryActuator::emergency_stop(&h).await[0].1["reason"], "already_done");
    assert!(env.writes().is_empty());
}

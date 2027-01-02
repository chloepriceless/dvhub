//! LG ESS über HTTPS: der echte Rahmen (`host.rs`) mit dem echten Treiber `lg-ess-home-http` und dem echten HTTPS-Client gegen
//! das simulierte Gerät (`dvhub_io::lgess::sim`, TLS auf 127.0.0.1). Das Tor ist ein Prüf-Tor wie in `host_sitzungen.rs`
//! (Not-Halt sperrt alles außer der zugelassenen Rücknahme, Lese-Modus sperrt jeden Write).
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_actuators::battery_core::{GridGuard, Lv};
use dvhub_actuators::host::{BatteryActuatorHost, HostEnv};
use dvhub_actuators::js::{JsError, JsResult};
use dvhub_actuators::lg_ess_http::{NAME, same_device, settings};
use dvhub_io::lgess::client::{BattSettings, ErrorKind, LgEssClient, LgEssConfig, Secret};
use dvhub_io::lgess::sim::{self, Sim, SimState};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PW: &str = "example-lg-pw-0a1b";

struct Env {
    cfg: Mutex<Value>,
    /// Ein Client je HTTPS-Port der Config (wie der Host: folgt `lgEss.httpsPort`).
    clients: Mutex<std::collections::BTreeMap<u16, Arc<LgEssClient>>>,
    /// Beim nächsten Lesen der Akku-Einstellungen schaltet der Betreiber die Steuerung aus (Rennen Probe ↔ Write).
    disable_on_batt_read: Mutex<bool>,
    tel: Mutex<Value>,
    /// (Einstellungen, Aktion) je Aufruf des Tors, auch der abgewiesenen.
    calls: Mutex<Vec<(Value, String)>>,
    logs: Mutex<Vec<String>>,
    halted: Mutex<bool>,
    read_only: Mutex<bool>,
    mono: Mutex<f64>,
    /// Zustandsdatei des Aktors (für Neustart-Tests), sonst keine.
    state_file: Mutex<Option<std::path::PathBuf>>,
    /// Beim Sendeaufruf (im Tor, direkt vor dem PUT) nimmt der Betreiber diesen Schalter weg.
    disable_in_send: Mutex<Option<&'static str>>,
    /// Kam die Absicht mit Richtlinie ans Tor (`x-devicePolicies`)? Je Aufruf.
    policies: Mutex<Vec<bool>>,
    /// Decke für den Netzbezug (Netzanschluss, §14a).
    guard: Mutex<GridGuard>,
    /// Frist für die Suche nach gespeicherten Ständen. Großzügig: Unter Last reichen die 100 ms des Programms nicht immer.
    lookup: Mutex<std::time::Duration>,
}

fn cfg(port: u16) -> Value {
    json!({
        "manufacturer": NAME,
        "victron": {"host": "127.0.0.1", "port": 6502, "unitId": 255},
        "lgEss": {"controlEnabled": true, "alleinigerSteuerer": true, "password": PW, "httpsPort": port},
        "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": NAME, "batteryActuator": {"bandW": 300}}},
    })
}

impl Env {
    fn new(sim: &Sim) -> Arc<Self> {
        Arc::new(Self {
            cfg: Mutex::new(cfg(sim.addr.port())),
            clients: Mutex::new(Default::default()),
            disable_on_batt_read: Mutex::new(false),
            lookup: Mutex::new(std::time::Duration::from_secs(10)),
            // Nachts, 500 W Last aus dem Netz, Akku 30 %.
            tel: Mutex::new(json!({"gridImportW": 500, "batteryW": 0, "pvW": 0, "loadW": 500, "socPct": 30})),
            calls: Mutex::new(Vec::new()),
            logs: Mutex::new(Vec::new()),
            halted: Mutex::new(false),
            read_only: Mutex::new(false),
            mono: Mutex::new(1_000_000.0),
            state_file: Mutex::new(None),
            disable_in_send: Mutex::new(None),
            policies: Mutex::new(Vec::new()),
            guard: Mutex::new(GridGuard::default()),
        })
    }
    fn client(&self) -> Arc<LgEssClient> {
        let port = self.cfg.lock().unwrap()["lgEss"]["httpsPort"].as_u64().unwrap() as u16;
        let mut m = self.clients.lock().unwrap();
        Arc::clone(m.entry(port).or_insert_with(|| {
            Arc::new(LgEssClient::new(LgEssConfig {
                host: "127.0.0.1".into(),
                port,
                password: Secret::new(PW),
                timeout: Duration::from_millis(1500),
                pin: None,
                pin_store: None,
            }))
        }))
    }
    fn device(&self) -> Value {
        let c = self.client();
        json!({"endpoint": format!("127.0.0.1:{}", c.config().port), "cert": c.pinned_fingerprint()})
    }
    fn calls(&self) -> Vec<(Value, String)> {
        self.calls.lock().unwrap().clone()
    }
    fn advance(&self, ms: f64) {
        *self.mono.lock().unwrap() += ms;
    }
}

#[async_trait]
impl HostEnv for Env {
    fn lookup_wait(&self) -> std::time::Duration {
        *self.lookup.lock().unwrap()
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
        if self.halted() { 111.0 } else { 0.0 }
    }
    fn telemetry(&self, _m: Option<f64>) -> Value {
        self.tel.lock().unwrap().clone()
    }
    fn feed_in_blocked(&self) -> bool {
        false
    }
    fn charge_blocked(&self) -> bool {
        false
    }
    fn grid_guard(&self) -> GridGuard {
        *self.guard.lock().unwrap()
    }
    fn push_log(&self, event: &str, data: Value, _level: Lv) {
        self.logs.lock().unwrap().push(format!("{event} {data}"));
    }
    fn state_path_for(&self, name: &str) -> Option<std::path::PathBuf> {
        // Je Aktuator eine Datei; die übrigen haben keine.
        self.state_file.lock().unwrap().clone().map(|f| if name == NAME { f } else { f.with_file_name(format!("{name}.json")) })
    }
    async fn read(&self, _fc: u8, _address: u32, _count: u32, _unit: Option<u16>) -> JsResult<Vec<u16>> {
        Err(JsError::new("kein Modbus in diesem Test"))
    }
    async fn gate_submit(&self, _op: Value, _run_in_halt: bool) -> JsResult<Value> {
        panic!("LG ESS darf nie über den Modbus-Weg des Tors schreiben");
    }
    async fn lgess_read(&self, what: &str) -> JsResult<Value> {
        let e = |e: dvhub_io::lgess::client::LgEssError| JsError::coded("lgess_error", e.msg);
        match what {
            "batt" => {
                let b = self.client().read_batt().await.map_err(e)?;
                if std::mem::take(&mut *self.disable_on_batt_read.lock().unwrap()) {
                    self.cfg.lock().unwrap()["lgEss"]["controlEnabled"] = false.into();
                }
                let mut v = settings(b.backup_mode, b.backup_soc, b.auto_charge);
                v["device"] = self.device();
                Ok(v)
            }
            "system" => {
                let s = self.client().read_system_info().await.map_err(e)?;
                Ok(json!({"pmsVersion": s.pms_version, "firmwarePatch": s.firmware_patch(), "device": self.device()}))
            }
            w => Err(JsError::new(format!("unbekannt {w}"))),
        }
    }
    async fn lgess_write(&self, op: Value, st: (bool, u8, bool), run_in_halt: bool) -> JsResult<Value> {
        self.calls.lock().unwrap().push((settings(st.0, st.1, st.2), op["action"].as_str().unwrap().to_string()));
        self.policies.lock().unwrap().push(op.get("x-devicePolicies").is_some());
        assert!(op.get("legacy").is_none(), "kein Modbus-Anteil in der LG-Absicht");
        if *self.read_only.lock().unwrap() {
            return Ok(json!({"outcome": "blocked_readonly", "detail": "readonly", "opId": "t"}));
        }
        if *self.halted.lock().unwrap() && !run_in_halt {
            return Ok(json!({"outcome": "blocked_nothalt", "detail": "not_halt", "opId": "t"}));
        }
        // Wie der Host: nur an das beim Sichern gebundene Gerät, und direkt vor dem PUT Schalter und Gerät erneut.
        if self.client().pinned_fingerprint().is_none()
            && let Err(e) = self.client().learn_certificate(Duration::from_millis(1500)).await
        {
            return Ok(json!({"outcome": "error", "error": e.msg, "delivery": "notSent"}));
        }
        if !same_device(&op["x-lgessDevice"], &self.device()) {
            let e = json!({"code": "lgess_other_device", "message": "anderes Gerät"});
            return Ok(json!({"outcome": "error", "error": e, "delivery": "notSent"}));
        }
        if let Some(k) = self.disable_in_send.lock().unwrap().take() {
            self.cfg.lock().unwrap()["lgEss"][k] = false.into();
        }
        if op["x-lgessRestore"] != true && !dvhub_actuators::lg_ess_http::authorized(&self.cfg()) {
            return Ok(json!({"outcome": "error", "error": "ausgeschaltet", "delivery": "notSent"}));
        }
        match self.client().set_batt(&BattSettings { backup_mode: st.0, backup_soc: st.1, auto_charge: st.2 }).await {
            Ok(()) => Ok(json!({"outcome": "ok", "result": null, "delivery": "acked"})),
            Err(e) => {
                // Wie das Tor: eine eindeutige Ablehnung ist kein unklarer Ausgang.
                let d = match e.kind {
                    ErrorKind::Device => "rejected",
                    _ if e.maybe_sent => "unknown",
                    _ => "notSent",
                };
                Ok(json!({"outcome": "error", "error": e.msg, "delivery": d}))
            }
        }
    }
}

async fn setup(state: SimState) -> (Sim, Arc<Env>, BatteryActuatorHost) {
    let sim = sim::start(state).await.unwrap();
    let env = Env::new(&sim);
    let host = BatteryActuatorHost::new(Arc::clone(&env) as Arc<dyn HostEnv>);
    (sim, env, host)
}

/// EOS will nachts 7 kW aus dem Netz (500 W Last → 6,5 kW in den Akku, mehr als die feste Ladeleistung 6 kW): Netzladen.
async fn grid_charge(host: &BatteryActuatorHost) -> Value {
    host.apply_setpoint_raw(NAME, "gridSetpointW", 7000.0, "eos", &json!({})).await
}

/// Halten bei 30 % SoC: Backup-SoC = SoC + 1 (wie evcc), kein Netzladen.
fn hold30() -> Value {
    settings(true, 31, false)
}

fn sim_settings(sim: &Sim) -> Value {
    let s = sim.lock();
    settings(s.backup_mode, s.backup_soc, s.auto_charge)
}

#[tokio::test]
async fn eintritt_sichert_den_ist_zustand_und_laedt_aus_dem_netz() {
    let (sim, env, host) = setup(SimState::default()).await;
    let r = grid_charge(&host).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(env.calls(), vec![(settings(true, 95, true), "command".into())]);
    assert_eq!(sim_settings(&sim), settings(true, 95, true));
    let reqs: Vec<String> = sim.lock().requests.iter().map(|(m, p)| format!("{m} {p}")).collect();
    let first_put = reqs.iter().position(|r| r == "PUT /v1/user/setting/batt").unwrap();
    assert!(reqs[..first_put].contains(&"POST /v1/user/setting/systeminfo".to_string()), "Firmware vor dem Write: {reqs:?}");
    assert!(reqs[..first_put].contains(&"POST /v1/user/setting/batt".to_string()), "Ist-Zustand vor dem Write: {reqs:?}");
    let logs = env.logs.lock().unwrap().clone();
    assert!(logs.iter().any(|l| l.starts_with("lgess_saved") && l.contains("Backup-SoC 20 %")), "Werte vor DVhub im Protokoll: {logs:?}");
    let st = host.status_value();
    assert_eq!(st[NAME]["owns"], true, "{st}");
}

#[tokio::test]
async fn schreibt_nur_beim_zustandswechsel_und_nie_im_takt() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    for _ in 0..10 {
        env.advance(10_000.0);
        grid_charge(&host).await;
        host.tick_all().await;
    }
    assert_eq!(env.calls().len(), 1, "gleicher Zustand: kein zweiter Write: {:?}", env.calls());
    // Plan wechselt auf Halten (Netz deckt nur die Last) → Netzladen endet sofort mit einem Write.
    host.apply_setpoint_raw(NAME, "gridSetpointW", 500.0, "eos", &json!({})).await;
    assert_eq!(env.calls().last().unwrap().0, hold30(), "{:?}", env.calls());
    assert_eq!(sim_settings(&sim), hold30());
    // Zurück zu Netzladen erst nach der Mindestzeit (5 min).
    env.advance(10_000.0);
    grid_charge(&host).await;
    assert_eq!(env.calls().len(), 2, "vor der Mindestzeit kein Write: {:?}", env.calls());
    env.advance(300_000.0);
    grid_charge(&host).await;
    assert_eq!(env.calls().len(), 3, "{:?}", env.calls());
    assert_eq!(sim_settings(&sim), settings(true, 95, true));
}

#[tokio::test]
async fn eigenverbrauch_ist_die_freigabe_mit_den_gesicherten_werten() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    // Plan will entladen (Netz 0 bei 500 W Last) → Freigabe: die gelesenen Originalwerte zurück.
    let r = host.apply_setpoint_raw(NAME, "gridSetpointW", -500.0, "eos", &json!({})).await;
    assert_eq!(r["ok"], true, "{r}");
    // Eine Freigabe aus dem Regeltakt läuft im Tor als gewöhnlicher Befehl (wie bei allen Treibern), entscheidend ist der Inhalt.
    assert_eq!(env.calls().last().unwrap().0, settings(true, 20, false), "{:?}", env.calls());
    assert_eq!(env.calls().len(), 2);
    assert_eq!(sim_settings(&sim), settings(true, 20, false));
    assert_eq!(host.status_value()[NAME]["owns"], false);
}

#[tokio::test]
async fn veralteter_sollwert_gibt_frei_weil_das_geraet_nicht_zurueckfaellt() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    // DVhubs Herzschlag: ohne frischen Sollwert (2 min) gibt der Kern frei und schreibt die Sicherung zurück.
    env.advance(130_000.0);
    host.tick_all().await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

#[tokio::test]
async fn not_halt_schreibt_einmal_zurueck_dann_nichts_mehr() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    *env.halted.lock().unwrap() = true;
    host.emergency_stop().await;
    assert_eq!(env.calls().len(), 2, "{:?}", env.calls());
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "Netzladen aktiv zurückgenommen");
    let puts_after_halt = sim.lock().sets.len();
    for _ in 0..5 {
        env.advance(60_000.0);
        grid_charge(&host).await;
        host.tick_all().await;
    }
    let sets = sim.lock().sets.clone();
    assert_eq!(sets.len(), puts_after_halt, "im Not-Halt nichts mehr: {sets:?}");
}

#[tokio::test]
async fn alte_firmware_und_ausgeschaltet_schreiben_nie() {
    let (sim, env, host) = setup(SimState { pms_version: "10.05.6053".into(), ..SimState::default() }).await;
    let r = grid_charge(&host).await;
    assert_ne!(r["ok"], true, "{r}");
    assert!(env.calls().is_empty() && sim.lock().sets.is_empty());
    let logs = env.logs.lock().unwrap().clone();
    assert!(logs.iter().any(|l| l.contains("firmware_unsupported")), "{logs:?}");

    let (sim, env, host) = setup(SimState::default()).await;
    env.cfg.lock().unwrap()["lgEss"]["controlEnabled"] = false.into();
    grid_charge(&host).await;
    host.tick_all().await;
    assert!(env.calls().is_empty());
    assert!(sim.lock().requests.is_empty(), "ausgeschaltet: nicht einmal eine Anfrage");
}

#[tokio::test]
async fn ohne_lesbare_sicherung_kein_eintritt() {
    let (sim, env, host) = setup(SimState { old_batt_fields: true, ..SimState::default() }).await;
    let r = grid_charge(&host).await;
    assert_ne!(r["ok"], true, "{r}");
    assert!(env.calls().is_empty() && sim.lock().sets.is_empty());
}

#[tokio::test]
async fn lese_modus_sperrt_den_write_am_tor() {
    let (sim, env, host) = setup(SimState::default()).await;
    *env.read_only.lock().unwrap() = true;
    let r = grid_charge(&host).await;
    assert_ne!(r["ok"], true, "{r}");
    let sets = sim.lock().sets.clone();
    assert!(sets.is_empty(), "{sets:?}");
}

// ---- Codex-Runde 1 (205a31b4) -------------------------------------------------------------------------------------

/// Halten folgt steigendem SoC erst ab 5 Punkten Abstand (Gegenprüfung P2-2) – kein Write je Prozentpunkt.
#[tokio::test]
async fn halten_mit_soc_plus_eins_und_nachziehen_mit_abstand() {
    let (sim, env, host) = setup(SimState::default()).await;
    host.apply_setpoint_raw(NAME, "gridSetpointW", 500.0, "eos", &json!({})).await;
    assert_eq!(sim_settings(&sim), hold30(), "{:?}", env.calls());
    for (soc, writes) in [(31, 1), (33, 1), (35, 1), (36, 2), (35, 2), (37, 2), (40, 2), (30, 2)] {
        env.tel.lock().unwrap()["socPct"] = soc.into();
        env.advance(70_000.0);
        host.apply_setpoint_raw(NAME, "gridSetpointW", 500.0, "eos", &json!({})).await;
        assert_eq!(env.calls().len(), writes, "SoC {soc}: {:?}", env.calls());
    }
    assert_eq!(sim_settings(&sim), settings(true, 37, false));
}

#[tokio::test]
async fn ohne_soc_weder_laden_noch_halten() {
    let (sim, env, host) = setup(SimState::default()).await;
    env.tel.lock().unwrap()["socPct"] = Value::Null;
    grid_charge(&host).await;
    host.apply_setpoint_raw(NAME, "gridSetpointW", 500.0, "eos", &json!({})).await;
    assert!(env.calls().is_empty() && sim.lock().sets.is_empty(), "{:?}", env.calls());
}

/// Die feste Ladeleistung des Geräts (gridChargeW, Vorgabe 6 kW) muss in den erlaubten Bezug passen – sonst kein Netzladen.
#[tokio::test]
async fn netzladen_nur_wenn_die_feste_ladeleistung_in_den_bezug_passt() {
    let (sim, env, host) = setup(SimState::default()).await;
    // Netzanschluss-Grenze klemmt den Sollwert auf 2 kW: 1,5 kW für den Akku, das Gerät zöge aber bis zu 6 kW.
    host.apply_setpoint_raw(NAME, "gridSetpointW", 2000.0, "eos", &json!({})).await;
    assert!(sim.lock().sets.is_empty(), "{:?}", env.calls());
    // Wer die Ladeleistung seines Geräts kennt, stellt sie ein.
    env.cfg.lock().unwrap()["controlWrite"]["gridSetpointW"]["batteryActuator"]["gridChargeW"] = 1500.into();
    host.apply_setpoint_raw(NAME, "gridSetpointW", 2000.0, "eos", &json!({})).await;
    assert_eq!(sim_settings(&sim), settings(true, 95, true));
}

#[tokio::test]
async fn hoechstens_sechs_eintritte_je_stunde() {
    let (sim, env, host) = setup(SimState::default()).await;
    for _ in 0..7 {
        grid_charge(&host).await;
        env.advance(30_000.0);
        host.apply_setpoint_raw(NAME, "gridSetpointW", -500.0, "eos", &json!({})).await;
        env.advance(30_000.0);
    }
    let entries = env.calls().iter().filter(|(s, _)| *s == settings(true, 95, true)).count();
    assert_eq!(entries, 6, "{:?}", env.calls());
    assert_eq!(sim_settings(&sim), settings(true, 20, false));
}

/// Erster Write gesperrt (Lese-Modus), danach ändert jemand in der App: die Freigabe schreibt die alte Sicherung nicht darüber.
#[tokio::test]
async fn gesperrter_erster_write_gibt_spaeter_keine_alte_sicherung_zurueck() {
    let (sim, env, host) = setup(SimState::default()).await;
    *env.read_only.lock().unwrap() = true;
    grid_charge(&host).await;
    *env.read_only.lock().unwrap() = false;
    sim.lock().backup_soc = 40;
    env.advance(130_000.0);
    host.tick_all().await;
    host.release_all_raw("test").await;
    let sets = sim.lock().sets.clone();
    assert!(sets.is_empty(), "{sets:?}");
    assert_eq!(sim_settings(&sim), settings(true, 40, false));
}

/// Ausgang unbekannt (Antwort ohne Erfolgsmeldung, Gerät hat übernommen): vor einem zweiten PUT erst zurücklesen.
#[tokio::test]
async fn unklarer_ausgang_wird_erst_zurueckgelesen() {
    let (sim, env, host) = setup(SimState { set_reply: Some("{}".into()), ..SimState::default() }).await;
    grid_charge(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 95, true));
    sim.lock().set_reply = None;
    env.advance(10_000.0);
    grid_charge(&host).await;
    env.advance(10_000.0);
    grid_charge(&host).await;
    assert_eq!(sim.lock().sets.len(), 1, "kein zweiter PUT für dieselbe Einstellung: {:?}", env.calls());
}

/// Schaltet der Betreiber während der Probe aus, geht der Befehl nicht mehr hinaus (Prüfung am Tor-Eingang).
#[tokio::test]
async fn schalter_wird_direkt_vor_dem_write_geprueft() {
    let (sim, env, host) = setup(SimState::default()).await;
    *env.disable_on_batt_read.lock().unwrap() = true;
    grid_charge(&host).await;
    let sets = sim.lock().sets.clone();
    assert!(sets.is_empty(), "{sets:?}");
}

/// Anderes Zertifikat = anderes Gerät: die Sicherung des ersten geht nie an das zweite.
#[tokio::test]
async fn sicherung_gehoert_zum_https_ziel() {
    let (_sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    let b = sim::start(SimState { backup_soc: 55, cert: 1, ..SimState::default() }).await.unwrap();
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = b.addr.port().into();
    for _ in 0..3 {
        env.advance(70_000.0);
        host.tick_all().await;
        host.apply_setpoint_raw(NAME, "gridSetpointW", -500.0, "eos", &json!({})).await;
    }
    let sets = b.lock().sets.clone();
    assert!(!sets.iter().any(|v| v["backup_soc"] == "20"), "Sicherung von A an B: {sets:?}");
}

/// Die Sicherung wird exakt zurückgegeben: Halten bei SoC 20 setzt 21 %, die Freigabe muss wieder 20 % schreiben (die
/// Toleranz ±1 gilt nur fürs Rücklesen eigener Befehle, Codex f71b0f32 P2).
#[tokio::test]
async fn freigabe_gibt_die_sicherung_exakt_zurueck() {
    let (sim, env, host) = setup(SimState::default()).await;
    env.tel.lock().unwrap()["socPct"] = 20.into();
    host.apply_setpoint_raw(NAME, "gridSetpointW", 500.0, "eos", &json!({})).await;
    assert_eq!(sim_settings(&sim), settings(true, 21, false), "{:?}", env.calls());
    env.advance(30_000.0);
    host.apply_setpoint_raw(NAME, "gridSetpointW", -500.0, "eos", &json!({})).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

// ---- Zustandsführung ---------------------------------------------------------------------------------------------------

fn host_for(env: &Arc<Env>) -> BatteryActuatorHost {
    BatteryActuatorHost::new(Arc::clone(env) as Arc<dyn HostEnv>)
}

/// Neustart-fähiger Aufbau: Zustandsdatei im Scratch-Ordner des Tests.
async fn setup_stored(state: SimState, tag: &str) -> (Sim, Arc<Env>, BatteryActuatorHost) {
    let sim = sim::start(state).await.unwrap();
    let env = Env::new(&sim);
    let dir = std::env::temp_dir().join(format!("dvhub-lgess-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("battery_actuator_lg.json");
    let _ = std::fs::remove_file(&f);
    *env.state_file.lock().unwrap() = Some(f);
    let host = host_for(&env);
    (sim, env, host)
}

/// R2-1: Not-Halt direkt nach dem Netzladen-PUT, das Gerät hat noch nicht übernommen (liest noch die Sicherung): die
/// Sicherung wird trotzdem geschrieben (ein eben gesendeter Befehl kann noch wirken).
#[tokio::test]
async fn not_halt_direkt_nach_dem_write_schreibt_die_sicherung() {
    let (sim, env, host) = setup(SimState { ignore_set: true, ..SimState::default() }).await;
    grid_charge(&host).await;
    assert_eq!(sim.lock().sets.len(), 1);
    *env.halted.lock().unwrap() = true;
    host.emergency_stop().await;
    let sets = sim.lock().sets.clone();
    assert_eq!(sets.len(), 2, "Rücknahme trotz scheinbar unverändertem Gerät: {sets:?}");
    assert_eq!(sets[1]["backup_soc"], "20", "{sets:?}");
}

/// R2-1: Netzladen → Halten nicht übernommen (Gerät steht noch auf Netzladen, ein eigener Stand): die Freigabe schreibt die
/// Sicherung und hält das nicht für eine fremde Änderung.
#[tokio::test]
async fn nicht_uebernommenes_halten_ist_kein_fremder_stand() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    env.advance(30_000.0);
    sim.lock().ignore_set = true;
    host.apply_setpoint_raw(NAME, "gridSetpointW", 500.0, "eos", &json!({})).await;
    assert_eq!(sim_settings(&sim), settings(true, 95, true));
    sim.lock().ignore_set = false;
    env.advance(30_000.0);
    host.apply_setpoint_raw(NAME, "gridSetpointW", -500.0, "eos", &json!({})).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// R2-2: Halten → Netzladen mit unklarem Ausgang (Gerät hat übernommen), Plan zurück auf Halten: DVhub sendet Halten,
/// die Sicherung bleibt, kein „fremd“.
#[tokio::test]
async fn unklarer_wechsel_und_plan_zurueck_sendet_den_plan() {
    let (sim, env, host) = setup(SimState::default()).await;
    host.apply_setpoint_raw(NAME, "gridSetpointW", 500.0, "eos", &json!({})).await;
    assert_eq!(sim_settings(&sim), hold30());
    env.advance(310_000.0);
    sim.lock().set_reply = Some("{}".into());
    grid_charge(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 95, true));
    sim.lock().set_reply = None;
    env.advance(30_000.0);
    host.apply_setpoint_raw(NAME, "gridSetpointW", 500.0, "eos", &json!({})).await;
    env.advance(30_000.0);
    host.apply_setpoint_raw(NAME, "gridSetpointW", 500.0, "eos", &json!({})).await;
    assert_eq!(sim_settings(&sim), hold30(), "{:?}", env.calls());
    assert_eq!(host.status_value()[NAME]["owns"], true, "{}", host.status_value());
}

/// R2-5/R2-6: Ein eigenes Profil (anderer Herstellername, `emulate` = LG) und ein Portwechsel: die Sicherung geht nicht ans
/// neue Gerät, auch nicht als Freigabe.
#[tokio::test]
async fn eigenes_profil_und_anderes_geraet_bekommen_keine_alte_sicherung() {
    let (_sim, env, host) = setup(SimState::default()).await;
    env.cfg.lock().unwrap()["manufacturer"] = "mein-lg".into();
    grid_charge(&host).await;
    let b = sim::start(SimState { backup_soc: 55, cert: 1, ..SimState::default() }).await.unwrap();
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = b.addr.port().into();
    for _ in 0..3 {
        env.advance(70_000.0);
        host.tick_all().await;
        host.apply_setpoint_raw(NAME, "gridSetpointW", -500.0, "eos", &json!({})).await;
    }
    let sets = b.lock().sets.clone();
    assert!(sets.is_empty(), "an das neue Gerät: {sets:?}");
}

/// R2-7: Unklarer PUT, danach ist das Gerät nicht lesbar: kein zweiter PUT.
#[tokio::test]
async fn unklarer_put_und_unlesbar_kein_zweiter_put() {
    let (sim, env, host) = setup(SimState { set_reply: Some("{}".into()), ignore_set: true, ..SimState::default() }).await;
    grid_charge(&host).await;
    assert_eq!(sim.lock().sets.len(), 1);
    sim.lock().fail_batt_read = true;
    for _ in 0..3 {
        env.advance(30_000.0);
        grid_charge(&host).await;
    }
    assert_eq!(sim.lock().sets.len(), 1, "{:?}", env.calls());
}

/// R2-9: Erster Write gesperrt, Neustart mit gespeichertem Zustand, App-Änderung: nach dem Neustart keine alte Sicherung.
#[tokio::test]
async fn gesperrter_erster_write_ueberlebt_keinen_neustart_als_besitz() {
    let (sim, env, host) = setup_stored(SimState::default(), "r29").await;
    *env.read_only.lock().unwrap() = true;
    grid_charge(&host).await;
    *env.read_only.lock().unwrap() = false;
    drop(host);
    sim.lock().backup_soc = 40;
    let host = host_for(&env);
    env.advance(130_000.0);
    host.tick_all().await;
    host.release_all_raw("test").await;
    let sets = sim.lock().sets.clone();
    assert!(sets.is_empty(), "{sets:?}");
    assert_eq!(host.status_value()[NAME]["owns"], false, "{}", host.status_value());
}

/// Neustart mitten in der Führung (Netzladen läuft): der neue Host findet Sicherung und Führung und gibt frei.
#[tokio::test]
async fn neustart_mit_fuehrung_gibt_die_sicherung_zurueck() {
    let (sim, env, host) = setup_stored(SimState::default(), "neustart").await;
    grid_charge(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 95, true));
    drop(host);
    let host = host_for(&env);
    env.advance(130_000.0);
    host.tick_all().await;
    host.tick_all().await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

// ---- Einfacher Weg (Entscheidung 21.12.2026: kein Besitznachweis, Rückgabe ist Pflicht) --------------------------------

async fn hold(host: &BatteryActuatorHost) -> Value {
    host.apply_setpoint_raw(NAME, "gridSetpointW", 500.0, "eos", &json!({})).await
}
/// Plan will entladen: Freigabe.
async fn release(host: &BatteryActuatorHost) -> Value {
    host.apply_setpoint_raw(NAME, "gridSetpointW", -500.0, "eos", &json!({})).await
}
fn owns(host: &BatteryActuatorHost) -> bool {
    host.status_value()[NAME]["owns"] == true
}
fn sets(sim: &Sim) -> Vec<Value> {
    sim.lock().sets.clone()
}
fn has_log(env: &Env, event: &str) -> bool {
    env.logs.lock().unwrap().iter().any(|l| l.starts_with(event))
}

/// Beide Schalter müssen ein echtes JSON-`true` sein, sonst geht nicht einmal eine Anfrage hinaus.
#[tokio::test]
async fn beide_schalter_nur_mit_echtem_true() {
    for key in ["controlEnabled", "alleinigerSteuerer"] {
        for v in [Value::Null, json!(false), json!("true"), json!(1), json!([])] {
            let (sim, env, host) = setup(SimState::default()).await;
            env.cfg.lock().unwrap()["lgEss"][key] = v.clone();
            grid_charge(&host).await;
            host.tick_all().await;
            assert!(sim.lock().requests.is_empty(), "{key} = {v}");
        }
    }
}

/// Jeder der beiden Schalter wirkt noch direkt vor dem PUT.
#[tokio::test]
async fn jeder_schalter_sperrt_noch_im_sendeaufruf() {
    for key in ["controlEnabled", "alleinigerSteuerer"] {
        let (sim, env, host) = setup(SimState::default()).await;
        *env.disable_in_send.lock().unwrap() = Some(key);
        grid_charge(&host).await;
        assert!(sets(&sim).is_empty(), "{key}: {:?}", sets(&sim));
    }
}

/// Schalter weg (jeder für sich) während DVhub führt: die Sicherung geht zurück.
#[tokio::test]
async fn schalter_aus_gibt_die_sicherung_zurueck() {
    for key in ["controlEnabled", "alleinigerSteuerer"] {
        let (sim, env, host) = setup(SimState::default()).await;
        grid_charge(&host).await;
        env.cfg.lock().unwrap()["lgEss"][key] = false.into();
        env.advance(10_000.0);
        grid_charge(&host).await;
        assert_eq!(sim_settings(&sim), settings(true, 20, false), "{key}: {:?}", env.calls());
        assert!(!owns(&host), "{key}");
    }
}

/// Hingenommen: Änderungen in der LG-App überschreibt DVhub mit seinem Zustand, die Rückgabe schreibt die Sicherung.
#[tokio::test]
async fn app_aenderung_wird_ueberschrieben_und_die_sicherung_bleibt() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().backup_soc = 40;
    sim.lock().auto_charge = false;
    for _ in 0..8 {
        env.advance(10_000.0);
        grid_charge(&host).await;
    }
    assert_eq!(sim_settings(&sim), settings(true, 95, true), "{:?}", env.calls());
    assert_eq!(sets(&sim).len(), 2, "genau einmal nachgesendet: {:?}", env.calls());
    sim.lock().backup_soc = 40;
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false));
    assert!(!owns(&host));
}

/// Springt der Plan in der Einschwingzeit zurück, liest das Gerät noch den alten Stand. DVhub sendet den gewünschten
/// Zustand trotzdem (Codex Runde 3 P1).
#[tokio::test]
async fn plan_zurueck_in_der_einschwingzeit_wird_gesendet() {
    let (sim, env, host) = setup(SimState::default()).await;
    hold(&host).await;
    env.advance(310_000.0);
    sim.lock().ignore_set = true;
    grid_charge(&host).await;
    assert_eq!(sets(&sim).len(), 2);
    assert_eq!(sim_settings(&sim), hold30(), "Netzladen noch nicht übernommen");
    sim.lock().ignore_set = false;
    env.advance(10_000.0);
    hold(&host).await;
    let s = sets(&sim);
    assert_eq!(s.len(), 3, "{s:?}");
    assert_eq!((&s[2]["backup_soc"], &s[2]["autocharge"]), (&json!("31"), &json!("0")));
}

/// Das Tagesbudget gilt am Write selbst, auch beim Nachsenden (Codex Runde 3 P1); die Rückgabe hat eine Reserve.
#[tokio::test]
async fn tagesbudget_gilt_beim_nachsenden_und_die_rueckgabe_hat_reserve() {
    let (sim, env, host) = setup(SimState { ignore_set: true, ..SimState::default() }).await;
    env.cfg.lock().unwrap()["controlWrite"]["gridSetpointW"]["batteryActuator"]["maxWritesPerDay"] = 2.into();
    for _ in 0..60 {
        grid_charge(&host).await;
        host.tick_all().await;
        env.advance(10_000.0);
    }
    let s = sets(&sim);
    let charge = s.iter().filter(|x| x["autocharge"] == "1").count();
    assert_eq!(charge, 2, "{s:?}");
    assert_eq!(s.last().unwrap()["backup_soc"], "20", "am Ende steht die Rückgabe: {s:?}");
    assert!(!owns(&host));
}

/// Scheitert die Rückgabe, bleibt die Sicherung; DVhub wiederholt begrenzt und mit wachsendem Abstand.
#[tokio::test]
async fn gescheiterte_rueckgabe_behaelt_die_sicherung_und_wiederholt_begrenzt() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().reject_set = true;
    for _ in 0..360 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    // Bei Netzladen höchstens 1 min Abstand (P3), insgesamt bis zum Tagesbudget samt Reserve (24 + 10), dann stündlich.
    let n = sets(&sim).len() - 1;
    assert!((20..=34).contains(&n), "Rückgabeversuche in einer Stunde: {n}");
    assert!(owns(&host), "Rückgabe steht aus: {}", host.status_value());
    let errs = env.logs.lock().unwrap().iter().filter(|l| l.starts_with("lgess_restore_failed")).count();
    assert!(errs <= 10, "keine Meldungsflut: {errs}");
    sim.lock().reject_set = false;
    for _ in 0..370 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
    assert!(!owns(&host));
}

/// Die Rückgabe braucht keine Lesung: sind die Einstellungen gerade nicht lesbar, schreibt DVhub die Sicherung trotzdem.
#[tokio::test]
async fn rueckgabe_auch_ohne_lesbare_einstellungen() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().fail_batt_read = true;
    env.advance(30_000.0);
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// Not-Halt: höchstens ein Versuch, dann eine klare Meldung; danach kommt die Rückgabe nach.
#[tokio::test]
async fn not_halt_ein_versuch_dann_meldung_und_spaeter_nachholen() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().reject_set = true;
    *env.halted.lock().unwrap() = true;
    let r = host.emergency_stop().await;
    assert_eq!(r["ok"], false, "{r}");
    for _ in 0..20 {
        env.advance(60_000.0);
        host.tick_all().await;
        host.emergency_stop().await;
    }
    assert_eq!(sets(&sim).len(), 2, "genau ein Rückgabeversuch");
    assert!(has_log(&env, "lgess_restore_failed"), "{:?}", env.logs.lock().unwrap());
    sim.lock().reject_set = false;
    *env.halted.lock().unwrap() = false;
    env.advance(10_000.0);
    host.tick_all().await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false));
}

/// Herunterfahren gibt sofort zurück, auch wenn die Wiederholung gerade wartet.
#[tokio::test]
async fn herunterfahren_wartet_nicht_auf_die_wiederholung() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().reject_set = true;
    env.advance(130_000.0);
    host.tick_all().await;
    sim.lock().reject_set = false;
    env.advance(1_000.0);
    host.release_all_raw("shutdown").await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// Neustart mit ausstehender Rückgabe und neuem Plan: DVhub führt weiter, die Sicherung bleibt die ursprüngliche.
#[tokio::test]
async fn neustart_mit_neuem_plan_ueberschreibt_die_sicherung_nicht() {
    let (sim, env, host) = setup_stored(SimState::default(), "neuplan").await;
    grid_charge(&host).await;
    drop(host);
    let host = host_for(&env);
    env.advance(5_000.0);
    grid_charge(&host).await;
    env.advance(30_000.0);
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// Wechselt nur die Modbus-Verbindung (Port), bleibt das HTTPS-Gerät dasselbe: DVhub hält seine eigenen Werte nicht für die
/// Einstellungen des Kunden.
#[tokio::test]
async fn sicherung_uebersteht_eine_geaenderte_modbus_verbindung() {
    let (sim, env, host) = setup_stored(SimState::default(), "modbus").await;
    grid_charge(&host).await;
    env.cfg.lock().unwrap()["victron"]["port"] = 502.into();
    env.advance(10_000.0);
    grid_charge(&host).await;
    env.advance(30_000.0);
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// Anderes Gerät eingetragen, während die Rückgabe an A aussteht: B bekommt nichts; steht A wieder in der Config, bekommt A
/// seine Sicherung.
#[tokio::test]
async fn rueckgabe_wartet_auf_das_richtige_geraet() {
    let (sim, env, host) = setup_stored(SimState::default(), "wechsel").await;
    grid_charge(&host).await;
    let b = sim::start(SimState { backup_soc: 55, cert: 1, ..SimState::default() }).await.unwrap();
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = b.addr.port().into();
    for _ in 0..30 {
        env.advance(10_000.0);
        grid_charge(&host).await;
        host.tick_all().await;
    }
    assert!(sets(&b).is_empty(), "{:?}", sets(&b));
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = sim.addr.port().into();
    for _ in 0..100 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// Wirklich getauscht: erst nach Aus- und Einschalten führt DVhub das neue Gerät, mit dessen eigener Sicherung. Kommt das alte
/// zurück, gilt dort die alte Sicherung, nie DVhubs eigene Werte.
#[tokio::test]
async fn geraetetausch_nach_aus_und_einschalten() {
    let (sim, env, host) = setup_stored(SimState::default(), "tausch").await;
    grid_charge(&host).await;
    let b = sim::start(SimState { backup_soc: 25, cert: 1, ..SimState::default() }).await.unwrap();
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = b.addr.port().into();
    env.cfg.lock().unwrap()["lgEss"]["controlEnabled"] = false.into();
    env.advance(130_000.0);
    host.tick_all().await;
    assert!(sets(&b).is_empty());
    env.cfg.lock().unwrap()["lgEss"]["controlEnabled"] = true.into();
    env.advance(10_000.0);
    grid_charge(&host).await;
    assert_eq!(sim_settings(&b), settings(true, 95, true), "{:?}", env.calls());
    env.advance(30_000.0);
    release(&host).await;
    assert_eq!(sim_settings(&b), settings(true, 25, false));
    // Die Rückgabe an B muss erst bestätigt sein, vorher führt DVhub kein anderes Gerät.
    env.advance(30_000.0);
    host.tick_all().await;
    // Zurück zu A: dort steht noch DVhubs Netzladen.
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = sim.addr.port().into();
    env.advance(10_000.0);
    hold(&host).await;
    env.advance(30_000.0);
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// Ohne gespeicherte Sicherung kein PUT: kaputte Ablage sperrt, und lässt sich mitten im Lauf nicht speichern, geht kein
/// weiterer gewöhnlicher Befehl hinaus.
#[tokio::test]
async fn ohne_ablage_kein_put() {
    let (sim, env, host) = setup_stored(SimState::default(), "kaputt").await;
    drop(host);
    let f = env.state_file.lock().unwrap().clone().unwrap();
    std::fs::write(&f, "{kaputt").unwrap();
    let host = host_for(&env);
    grid_charge(&host).await;
    assert!(sets(&sim).is_empty(), "kaputte Ablage: {:?}", sets(&sim));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "{kaputt", "Ablage bleibt zur Ansicht liegen");

    let (sim, env, host) = setup_stored(SimState::default(), "voll").await;
    grid_charge(&host).await;
    let dir = env.state_file.lock().unwrap().clone().unwrap().parent().unwrap().to_path_buf();
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, "kein Ordner").unwrap();
    env.advance(30_000.0);
    hold(&host).await;
    assert_eq!(sets(&sim).len(), 1, "nicht speicherbar: {:?}", sets(&sim));
    std::fs::remove_file(&dir).unwrap();
}

/// Volle Platte: Die Rückgabe geht trotzdem hinaus, sonst liefe das Netzladen weiter. Ungespeichert höchstens einmal je Stunde.
#[tokio::test]
async fn rueckgabe_geht_auch_bei_voller_platte_hinaus() {
    let (sim, env, host) = setup_stored(SimState::default(), "rueckgabe-voll").await;
    let own = sim_settings(&sim);
    grid_charge(&host).await;
    let dir = env.state_file.lock().unwrap().clone().unwrap().parent().unwrap().to_path_buf();
    let aside = dir.with_extension("beiseite");
    std::fs::rename(&dir, &aside).unwrap();
    std::fs::write(&dir, "kein Ordner").unwrap();
    env.advance(30_000.0);
    host.revoke_raw(NAME, "override_cleared", None).await;
    assert_eq!((sim_settings(&sim), sets(&sim).len()), (own.clone(), 2), "sofort zurückgegeben");
    let minutes = async |n: usize| {
        for _ in 0..n * 6 {
            env.advance(10_000.0);
            host.tick_all().await;
        }
    };
    minutes(55).await;
    assert_eq!(sets(&sim).len(), 2, "kein Schreiben im Takt");
    minutes(10).await;
    assert_eq!(sets(&sim).len(), 3, "einmal je Stunde");
    host.release_all_raw("shutdown").await;
    assert_eq!(sets(&sim).len(), 4, "beim Beenden immer");
    std::fs::remove_file(&dir).unwrap();
    std::fs::rename(&aside, &dir).unwrap();
    minutes(5).await;
    assert_eq!((sim_settings(&sim), owns(&host)), (own, false), "Platte frei: erledigt");
    assert!(sets(&sim).len() <= 5, "{:?}", sets(&sim));
}

/// Volle Platte nach „Rückgabe abgelehnt, danach wieder Netzladen“: Die neue Rückgabe geht hinaus. Die Sperre von einer Stunde
/// gilt nur für eine Rückgabe, der kein anderer Befehl folgte.
#[tokio::test]
async fn neues_netzladen_hebt_die_stundensperre_der_rueckgabe_auf() {
    let (sim, env, host) = setup_stored(SimState::default(), "rueckgabe-neu").await;
    let own = sim_settings(&sim);
    grid_charge(&host).await;
    env.advance(30_000.0);
    sim.lock().reject_set = true;
    host.revoke_raw(NAME, "override_cleared", None).await;
    sim.lock().reject_set = false;
    env.advance(400_000.0);
    grid_charge(&host).await;
    assert_ne!(sim_settings(&sim), own, "Voraussetzung: lädt wieder aus dem Netz");
    let dir = env.state_file.lock().unwrap().clone().unwrap().parent().unwrap().to_path_buf();
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, "kein Ordner").unwrap();
    env.advance(30_000.0);
    host.revoke_raw(NAME, "override_cleared", None).await;
    assert_eq!(sim_settings(&sim), own, "{:?}", env.calls());
    std::fs::remove_file(&dir).unwrap();
}

/// Ein gewöhnlicher Befehl mit denselben Werten wie die Sicherung (Halten bei 30 % = Backup-SoC 31) zählt nicht als Rückgabe.
#[tokio::test]
async fn halten_mit_den_kundenwerten_zaehlt_nicht_als_rueckgabe() {
    let own = SimState { backup_mode: true, backup_soc: 31, auto_charge: false, ..SimState::default() };
    let (sim, env, host) = setup_stored(own, "halten-wie-kunde").await;
    grid_charge(&host).await;
    env.advance(130_000.0);
    hold(&host).await;
    assert_eq!(sets(&sim).len(), 2);
    let dir = env.state_file.lock().unwrap().clone().unwrap().parent().unwrap().to_path_buf();
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, "kein Ordner").unwrap();
    env.advance(30_000.0);
    host.revoke_raw(NAME, "override_cleared", None).await;
    let sent = sets(&sim);
    assert_eq!(sent.len(), 3, "die erste Rückgabe geht hinaus: {sent:?}");
    assert_eq!(sent[1], sent[2], "Voraussetzung des Tests: Halten und Rückgabe sind gleich");
    std::fs::remove_file(&dir).unwrap();
}

/// Wird während der ersten Probe ausgeschaltet, meldet der nächste Write die Richtlinie trotzdem ans Tor (Codex Runde 3 P2).
#[tokio::test]
async fn richtlinie_nach_abgebrochenem_erstem_write() {
    let (sim, env, host) = setup(SimState::default()).await;
    *env.disable_on_batt_read.lock().unwrap() = true;
    grid_charge(&host).await;
    assert!(env.policies.lock().unwrap().is_empty());
    env.cfg.lock().unwrap()["lgEss"]["controlEnabled"] = true.into();
    env.advance(10_000.0);
    grid_charge(&host).await;
    assert_eq!(*env.policies.lock().unwrap(), vec![true]);
    assert_eq!(sim_settings(&sim), settings(true, 95, true));
}

// ---- Gegenprüfung von 21090ba6 (21.12.2026) ------------------------------------------------------------------------------

#[tokio::test]
async fn gp_a_rueckgabe_mit_verzug_und_schneller_wiedereintritt() {
    let (sim, env, host) = setup(SimState::default()).await;
    hold(&host).await;
    env.advance(60_000.0);
    sim.lock().ignore_set = true;
    release(&host).await;
    assert!(!owns(&host));
    env.advance(10_000.0);
    hold(&host).await;
    sim.lock().ignore_set = false;
    env.advance(60_000.0);
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}
#[tokio::test]
async fn gp_b_neustart_im_halten_dann_plan() {
    let (sim, env, host) = setup_stored(SimState::default(), "gpb").await;
    hold(&host).await;
    drop(host);
    let host = host_for(&env);
    env.advance(5_000.0);
    sim.lock().ignore_set = true;
    host.tick_all().await;
    assert!(!owns(&host), "erster Takt gibt schon zurueck");
    env.advance(5_000.0);
    hold(&host).await;
    sim.lock().ignore_set = false;
    env.advance(60_000.0);
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}
#[tokio::test]
async fn gp_c_rueckgabe_success_nie_uebernommen() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().ignore_set = true;
    env.advance(60_000.0);
    release(&host).await;
    sim.lock().ignore_set = false;
    for _ in 0..360 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert!(has_log(&env, "lgess_restore_failed"), "keine Meldung; Geraet: {}", sim_settings(&sim));
}
#[tokio::test]
async fn gp_d_halten_nach_pv_anstieg() {
    let (sim, env, host) = setup(SimState::default()).await;
    hold(&host).await;
    env.tel.lock().unwrap()["socPct"] = 57.into();
    for _ in 0..12 {
        env.advance(10_000.0);
        hold(&host).await;
    }
    assert!(owns(&host));
    assert!(sim.lock().backup_soc >= 57, "SoC 57, Geraet darf entladen bis {}", sim.lock().backup_soc);
}
#[tokio::test]
async fn gp_e_kundenreserve() {
    let (sim, _env, host) = setup(SimState { backup_soc: 50, ..SimState::default() }).await;
    hold(&host).await;
    assert!(sim.lock().backup_soc >= 50, "Kundenreserve 50, jetzt {}", sim.lock().backup_soc);
}
#[tokio::test]
async fn gp_g_haengendes_geraet_blockiert_jeden_aufruf() {
    let (_sim, env, host) = setup(SimState::default()).await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = l.local_addr().unwrap().port().into();
    // Das Gerät nimmt Verbindungen an und schweigt. Jeder Versuch wartet eine volle Frist, also zählen die Versuche.
    let versuche = Arc::new(AtomicUsize::new(0));
    let n = Arc::clone(&versuche);
    tokio::spawn(async move {
        let mut offen = Vec::new();
        while let Ok((c, _)) = l.accept().await {
            n.fetch_add(1, Ordering::SeqCst);
            offen.push(c);
        }
    });
    for _ in 0..4 {
        env.advance(1_000.0);
        hold(&host).await;
    }
    assert_eq!(versuche.load(Ordering::SeqCst), 1, "4 Aufrufe im Sekundenabstand: nur der erste wartet auf das Gerät");
    env.advance(30_000.0);
    hold(&host).await;
    assert_eq!(versuche.load(Ordering::SeqCst), 2, "nach der Pause ein neuer Versuch");
}
#[tokio::test]
async fn gp_h_reserve_leer_rueckgabe_bis_mitternacht_gesperrt() {
    let (sim, env, host) = setup(SimState::default()).await;
    env.cfg.lock().unwrap()["controlWrite"]["gridSetpointW"]["batteryActuator"]["maxWritesPerDay"] = 1.into();
    grid_charge(&host).await;
    sim.lock().reject_set = true;
    for _ in 0..1080 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    sim.lock().reject_set = false;
    for _ in 0..1080 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "PUTs {}", sets(&sim).len());
}

/// P1-1: Im Not-Halt genau ein Schreibversuch. Übernimmt das Gerät ihn nicht, liest und meldet DVhub nur; danach holt es nach.
#[tokio::test]
async fn not_halt_nicht_uebernommen_nur_lesen_und_melden() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().ignore_set = true;
    *env.halted.lock().unwrap() = true;
    host.emergency_stop().await;
    for _ in 0..20 {
        env.advance(60_000.0);
        host.tick_all().await;
        host.emergency_stop().await;
    }
    assert_eq!(sets(&sim).len(), 2, "genau ein Rückgabeversuch: {:?}", sets(&sim));
    assert!(has_log(&env, "lgess_restore_failed"), "{:?}", env.logs.lock().unwrap());
    sim.lock().ignore_set = false;
    *env.halted.lock().unwrap() = false;
    for _ in 0..100 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// P1-1: Not-Halt, während eine Rückgabe noch unbestätigt ist: der eine Versuch des Not-Halts geht hinaus.
#[tokio::test]
async fn not_halt_waehrend_die_rueckgabe_unbestaetigt_ist() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().ignore_set = true;
    release(&host).await;
    sim.lock().ignore_set = false;
    *env.halted.lock().unwrap() = true;
    host.emergency_stop().await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
    assert_eq!(sets(&sim).len(), 3);
}

/// P1-1: Die unbestätigte Rückgabe übersteht einen Neustart und eine Abwahl des Profils.
#[tokio::test]
async fn unbestaetigte_rueckgabe_uebersteht_neustart_und_abwahl() {
    for deconf in [false, true] {
        let (sim, env, host) = setup_stored(SimState::default(), &format!("unbest{deconf}")).await;
        grid_charge(&host).await;
        env.advance(30_000.0);
        sim.lock().ignore_set = true;
        release(&host).await;
        assert_eq!(sets(&sim).len(), 2);
        drop(host);
        sim.lock().ignore_set = false;
        if deconf {
            env.cfg.lock().unwrap()["controlWrite"]["gridSetpointW"]["enabled"] = false.into();
        }
        let host = host_for(&env);
        for _ in 0..30 {
            env.advance(10_000.0);
            host.tick_all().await;
        }
        assert_eq!(sim_settings(&sim), settings(true, 20, false), "abgewählt={deconf}: {:?}", env.calls());
    }
}

/// P1-1: Bestätigt = Sicherung gelöscht und kein weiterer PUT; danach gelten neue Kundenwerte.
#[tokio::test]
async fn bestaetigte_rueckgabe_loescht_die_sicherung() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    release(&host).await;
    for _ in 0..12 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert_eq!(sets(&sim).len(), 2, "{:?}", sets(&sim));
    sim.lock().backup_soc = 40;
    hold(&host).await;
    env.advance(30_000.0);
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 40, false), "{:?}", env.calls());
}

/// P2-3: Auch das Ladeziel liegt nie unter dem Backup-SoC des Kunden; ohne Backup-Modus gilt dessen Wert nicht.
#[tokio::test]
async fn ladeziel_nie_unter_der_kundenreserve() {
    let (sim, _env, host) = setup(SimState { backup_soc: 98, ..SimState::default() }).await;
    grid_charge(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 98, true));
    let (sim, _env, host) = setup(SimState { backup_mode: false, backup_soc: 50, ..SimState::default() }).await;
    hold(&host).await;
    assert_eq!(sim_settings(&sim), hold30());
}

/// P3: Solange womöglich Netzladen läuft, wartet die Wiederholung der Rückgabe höchstens eine Minute.
#[tokio::test]
async fn rueckgabe_bei_netzladen_wartet_hoechstens_eine_minute() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().reject_set = true;
    for _ in 0..90 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    sim.lock().reject_set = false;
    for _ in 0..7 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// P2-4: Bleibt das Gerät unerreichbar, wächst der Abstand der Versuche; danach geht es von selbst weiter.
#[tokio::test]
async fn unerreichbares_geraet_wird_selten_gefragt() {
    let (sim, env, host) = setup(SimState { fail_batt_read: true, ..SimState::default() }).await;
    for _ in 0..60 {
        env.advance(10_000.0);
        hold(&host).await;
    }
    let n = sim.lock().requests.iter().filter(|(m, p)| m == "POST" && p == "/v1/user/setting/batt").count();
    assert!((2..=6).contains(&n), "Lesungen in 10 min: {n}");
    sim.lock().fail_batt_read = false;
    for _ in 0..32 {
        env.advance(10_000.0);
        hold(&host).await;
    }
    assert!(owns(&host));
}

// ---- NACHPRUEFUNG ----
/// Backup-Modus des Kunden aus: das Geraet laesst den (wirkungslosen) Backup-SoC beim Zurueckstellen stehen.
#[tokio::test]
async fn np_a_backup_aus_soc_bleibt_stehen() {
    let (sim, env, host) = setup(SimState { backup_mode: false, backup_soc: 20, ..SimState::default() }).await;
    hold(&host).await;
    release(&host).await;
    for _ in 0..8640 {
        {
            let mut s = sim.lock();
            if !s.backup_mode {
                s.backup_soc = 31;
            }
        }
        env.advance(10_000.0);
        host.tick_all().await;
    }
    let n = sets(&sim).len();
    assert!(n <= 4, "PUTs an einem Tag, obwohl der Kundenzustand wirkt: {n}; owns {}", owns(&host));
}
/// Unbestaetigt -> Not-Halt scheitert -> aufgehoben -> Halten wird nicht uebernommen: wird nachgesendet?
#[tokio::test]
async fn np_b_fuehrung_nach_gescheitertem_not_halt_sendet_nach() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().ignore_set = true;
    release(&host).await;
    sim.lock().reject_set = true;
    *env.halted.lock().unwrap() = true;
    host.emergency_stop().await;
    *env.halted.lock().unwrap() = false;
    sim.lock().reject_set = false;
    env.advance(10_000.0);
    hold(&host).await;
    let n = sets(&sim).len();
    sim.lock().ignore_set = false;
    for _ in 0..30 {
        env.advance(10_000.0);
        hold(&host).await;
    }
    assert!(owns(&host));
    assert_eq!(sim_settings(&sim), hold30(), "vorher {n}, jetzt {} PUTs", sets(&sim).len());
}
/// Kunde aendert waehrend der Bestaetigung: hoechstens einmal ueberschrieben, danach bleibt seine Aenderung.
#[tokio::test]
async fn np_c_kunde_aendert_nach_rueckgabe() {
    let (sim, env, host) = setup(SimState::default()).await;
    hold(&host).await;
    release(&host).await;
    sim.lock().backup_soc = 40;
    for _ in 0..60 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert_eq!((sets(&sim).len(), owns(&host)), (3, false));
    sim.lock().backup_soc = 40;
    for _ in 0..60 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert_eq!(sim_settings(&sim), settings(true, 40, false));
}
/// Geraet uebernimmt nie, dazu 40 Neustarts am selben Tag.
#[tokio::test]
async fn np_d_nie_uebernommen_und_viele_neustarts() {
    let (sim, env, mut host) = setup_stored(SimState::default(), "npd").await;
    grid_charge(&host).await;
    sim.lock().ignore_set = true;
    for i in 0..40 {
        drop(host);
        host = host_for(&env);
        for _ in 0..12 {
            env.advance(5_000.0);
            host.tick_all().await;
            if i % 2 == 0 {
                hold(&host).await;
            }
        }
    }
    let n = sets(&sim).len();
    assert!(n <= 34, "PUTs {n}");
    sim.lock().ignore_set = false;
    for _ in 0..800 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert_eq!((sim_settings(&sim), owns(&host)), (settings(true, 20, false), false), "PUTs {}", sets(&sim).len());
}
/// Wie `np_b`, aber der Versuch im Not-Halt ging gar nicht hinaus: auch dann ist das Kennzeichen „wird bestätigt“ weg, und die
/// nächste Rückgabe nutzt die alte Sicherung.
#[tokio::test]
async fn fuehrung_nach_nicht_gesendetem_not_halt_sendet_nach() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().ignore_set = true;
    release(&host).await;
    *env.read_only.lock().unwrap() = true;
    *env.halted.lock().unwrap() = true;
    host.emergency_stop().await;
    *env.halted.lock().unwrap() = false;
    *env.read_only.lock().unwrap() = false;
    env.advance(40_000.0);
    hold(&host).await;
    sim.lock().ignore_set = false;
    for _ in 0..30 {
        env.advance(10_000.0);
        hold(&host).await;
    }
    assert_eq!(sim_settings(&sim), hold30(), "{:?}", env.calls());
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false));
}

// ---- Umzug und Zertifikatswechsel (Gegenprüfung 23.12.2026, A-1) ----------------------------------------------------------

/// Zweite Adresse desselben Geräts (neue IP): leitet jede Verbindung unverändert weiter.
async fn neue_adresse(sim: &Sim) -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (port, ziel) = (l.local_addr().unwrap().port(), sim.addr);
    tokio::spawn(async move {
        while let Ok((mut a, _)) = l.accept().await {
            tokio::spawn(async move {
                if let Ok(mut b) = tokio::net::TcpStream::connect(ziel).await {
                    let _ = tokio::io::copy_bidirectional(&mut a, &mut b).await;
                }
            });
        }
    });
    port
}
fn set_switch(env: &Env, on: bool) {
    env.cfg.lock().unwrap()["lgEss"]["controlEnabled"] = on.into();
}
async fn minutes(env: &Env, host: &BatteryActuatorHost, n: usize) {
    for _ in 0..n * 6 {
        env.advance(10_000.0);
        host.tick_all().await;
    }
}

/// Das LG bekommt eine neue Adresse, während DVhub führt: Nach Aus und Ein stehen am Ende die Werte des Kunden, nie DVhubs
/// eigene. Mit der Adresse ändert sich im Betrieb auch die Modbus-Verbindung.
#[tokio::test]
async fn neue_adresse_desselben_geraets_behaelt_die_kundenwerte() {
    for modbus_auch in [false, true] {
        let (sim, env, host) = setup_stored(SimState::default(), &format!("umzug{modbus_auch}")).await;
        grid_charge(&host).await;
        env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = neue_adresse(&sim).await.into();
        if modbus_auch {
            env.cfg.lock().unwrap()["victron"]["port"] = 6503.into();
        }
        env.advance(10_000.0);
        host.tick_all().await;
        set_switch(&env, false);
        minutes(&env, &host, 3).await;
        assert_eq!(sim_settings(&sim), settings(true, 20, false), "ausgeschaltet: zurückgegeben: {:?}", env.calls());
        set_switch(&env, true);
        env.advance(10_000.0);
        grid_charge(&host).await;
        assert_eq!(sim_settings(&sim), settings(true, 95, true), "DVhub führt an der neuen Adresse weiter");
        env.advance(30_000.0);
        release(&host).await;
        assert_eq!(sim_settings(&sim), settings(true, 20, false), "modbus_auch={modbus_auch}: {:?}", env.calls());
    }
}

/// Neue Adresse mitten in der Führung, ohne Aus und Ein: DVhub führt weiter und gibt auch im Not-Halt die Kundenwerte zurück.
#[tokio::test]
async fn neue_adresse_not_halt_gibt_die_kundenwerte_zurueck() {
    let (sim, env, host) = setup_stored(SimState::default(), "umzughalt").await;
    grid_charge(&host).await;
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = neue_adresse(&sim).await.into();
    *env.halted.lock().unwrap() = true;
    host.emergency_stop().await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// Eine vor dem Umzug beiseitegelegte Sicherung gilt an der neuen Adresse desselben Geräts.
#[tokio::test]
async fn beiseitegelegte_sicherung_gilt_nach_dem_umzug() {
    let (sim, env, host) = setup_stored(SimState::default(), "umzugpark").await;
    grid_charge(&host).await;
    let b = sim::start(SimState { backup_soc: 25, cert: 1, ..SimState::default() }).await.unwrap();
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = b.addr.port().into();
    set_switch(&env, false);
    minutes(&env, &host, 3).await;
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = neue_adresse(&sim).await.into();
    set_switch(&env, true);
    env.advance(10_000.0);
    hold(&host).await;
    env.advance(30_000.0);
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// Auch das Zertifikat ist neu (Firmware, Zurücksetzen): DVhub kann das Gerät nicht wiedererkennen, dort stehen aber genau seine
/// eigenen Werte. Es sichert sie nicht, steuert nicht und nennt die Kundenwerte. Sind die eingestellt, geht es weiter.
#[tokio::test]
async fn eigene_werte_nie_als_kundenwerte_gesichert() {
    // `alt`: das letzte Halten kam nicht mehr an, am Gerät steht noch das Netzladen davor.
    for alt in [false, true] {
        let (sim, env, host) = setup_stored(SimState::default(), &format!("zert{alt}")).await;
        grid_charge(&host).await;
        if alt {
            env.advance(30_000.0);
            sim.lock().ignore_set = true;
            hold(&host).await;
            sim.lock().ignore_set = false;
        }
        assert_eq!(sim_settings(&sim), settings(true, 95, true));
        sim.lock().cert = 1;
        env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = neue_adresse(&sim).await.into();
        set_switch(&env, false);
        minutes(&env, &host, 3).await;
        set_switch(&env, true);
        let n = sets(&sim).len();
        for _ in 0..12 {
            env.advance(10_000.0);
            grid_charge(&host).await;
        }
        assert_eq!(sets(&sim).len(), n, "alt={alt}: nichts gesendet");
        assert!(!owns(&host));
        let logs = env.logs.lock().unwrap().clone();
        let own: Vec<_> = logs.iter().filter(|l| l.starts_with("battery_actuator_entry_blocked")).collect();
        assert!(own.len() == 1 && own[0].contains("Backup-SoC 20 %") && own[0].contains("LG-App"), "Kundenwerte nennen: {logs:?}");
        // Der Betreiber stellt seine Werte in der LG-App ein: DVhub übernimmt wieder und gibt genau diese zurück.
        (sim.lock().backup_soc, sim.lock().auto_charge) = (20, false);
        env.advance(10_000.0);
        grid_charge(&host).await;
        assert_eq!(sim_settings(&sim), settings(true, 95, true), "{:?}", env.calls());
        env.advance(30_000.0);
        release(&host).await;
        assert_eq!(sim_settings(&sim), settings(true, 20, false));
    }
}

// ---- Netzladen mit Hysterese, Telemetrie-Lücke, Ablehnung (Gegenprüfung 23.12.2026, A-2/A-3) ------------------------------

async fn plan(host: &BatteryActuatorHost, w: f64, source: &str) -> Value {
    host.apply_setpoint_raw(NAME, "gridSetpointW", w, source, &json!({})).await
}
fn set_load(env: &Env, w: f64) {
    env.tel.lock().unwrap()["loadW"] = w.into();
}

/// Schwankt die Last um die feste Ladeleistung (6500 W Soll, 400/600 W Last), läuft das Netzladen durch.
#[tokio::test]
async fn netzladen_uebersteht_lastschwankungen() {
    let (sim, env, host) = setup(SimState::default()).await;
    for i in 0..60 {
        set_load(&env, if i % 2 == 0 { 400.0 } else { 600.0 });
        plan(&host, 6500.0, "eos").await;
        env.advance(10_000.0);
        host.tick_all().await;
    }
    assert_eq!(sim_settings(&sim), settings(true, 95, true), "{:?}", env.calls());
    assert!(sets(&sim).len() <= 2, "10 min: {:?}", env.calls());
    // Der Start braucht weiter die volle Ladeleistung.
    release(&host).await;
    env.advance(10_000.0);
    set_load(&env, 600.0);
    plan(&host, 6500.0, "eos").await;
    assert_ne!(sim_settings(&sim), settings(true, 95, true), "5900 W geplant: kein Start");
    // Läuft es und bleibt vom Plan deutlich weniger übrig, endet es.
    set_load(&env, 400.0);
    env.advance(310_000.0);
    plan(&host, 6500.0, "eos").await;
    assert_eq!(sim_settings(&sim), settings(true, 95, true));
    set_load(&env, 4000.0);
    env.advance(10_000.0);
    plan(&host, 6500.0, "eos").await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "2500 W geplant: Ende");
}

/// Echte Grenzen kennen keine Hysterese: Netzanschluss/§14a (Decke) und Pflicht-Quellen beenden das Netzladen sofort.
#[tokio::test]
async fn echte_grenzen_beenden_das_netzladen_sofort() {
    for (name, decke, quelle) in
        [("Decke", Some(6500.0), "eos"), ("Akku-Hilfe Netzanschluss", None, "grid_connection_assist"), ("§14a", None, "paragraph14a_limit")]
    {
        let (sim, env, host) = setup(SimState::default()).await;
        env.guard.lock().unwrap().import_ceiling_w = decke;
        set_load(&env, 400.0);
        plan(&host, 6500.0, "eos").await;
        assert_eq!(sim_settings(&sim), settings(true, 95, true), "{name}");
        env.advance(10_000.0);
        set_load(&env, 600.0);
        plan(&host, 6500.0, quelle).await;
        assert_eq!(sim_settings(&sim), settings(true, 20, false), "{name}: 600 W Last + 6000 W über 6500 W");
    }
}

/// Eine kurze Telemetrie-Lücke ändert nichts, eine längere gibt zurück. Ohne Führung beginnt DVhub in der Lücke nichts.
#[tokio::test]
async fn telemetrie_luecke_gibt_nicht_sofort_zurueck() {
    let leer = json!({"gridImportW": null, "batteryW": null, "pvW": null, "loadW": null, "socPct": null});
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    let voll = env.tel.lock().unwrap().clone();
    for _ in 0..3 {
        // Einzelne Lücke.
        *env.tel.lock().unwrap() = leer.clone();
        env.advance(10_000.0);
        grid_charge(&host).await;
        *env.tel.lock().unwrap() = voll.clone();
        env.advance(10_000.0);
        grid_charge(&host).await;
    }
    assert_eq!(sets(&sim).len(), 1, "{:?}", env.calls());
    // In der Lücke gelten Planwechsel und Grenzen weiter.
    *env.tel.lock().unwrap() = leer.clone();
    env.advance(10_000.0);
    env.guard.lock().unwrap().import_ceiling_w = Some(3000.0);
    grid_charge(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "Grenze in der Lücke");

    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    *env.tel.lock().unwrap() = leer.clone();
    for _ in 0..3 {
        env.advance(10_000.0);
        grid_charge(&host).await;
    }
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "nach 30 s ohne Werte zurückgegeben");
    env.advance(10_000.0);
    grid_charge(&host).await;
    assert_eq!(sets(&sim).len(), 2, "kein Eintritt ohne Messwerte");
}

/// Das Gerät lehnt den Wechsel auf Halten ab: Er gilt nicht als geschrieben, der nächste Takt versucht es wieder.
#[tokio::test]
async fn abgelehnter_befehl_gilt_nicht_als_geschrieben() {
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    env.advance(30_000.0);
    sim.lock().reject_set = true;
    assert_ne!(hold(&host).await["ok"], true);
    sim.lock().reject_set = false;
    env.advance(10_000.0);
    hold(&host).await;
    assert_eq!(sim_settings(&sim), hold30(), "{:?}", env.calls());
    // Lehnt es dauernd ab, versucht DVhub das Beenden des Netzladens nach 10, 20 und 40 s, dann jede Minute (nie in jedem Takt), und
    // die Rückgabe bleibt möglich.
    let (sim, env, host) = setup(SimState::default()).await;
    grid_charge(&host).await;
    sim.lock().reject_set = true;
    for _ in 0..60 {
        env.advance(10_000.0);
        hold(&host).await;
        host.tick_all().await;
    }
    let n = sets(&sim).len();
    assert!((10..=14).contains(&n), "10 min Ablehnung: {n} PUTs");
    sim.lock().reject_set = false;
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.calls());
}

/// R3-1-2: Vor dem Eintritt gelesen: „Aufladen vom Netz“ ist am Gerät aus. Lehnt es Halten dauernd ab, wächst der Abstand bis 5 min.
/// Die kurze Grenze von 1 min gilt nur, solange dort womöglich Netzladen läuft; sonst wäre das Tagesbudget nach 20 min verbraucht.
#[tokio::test]
async fn abgelehntes_halten_ohne_netzladen_wartet_bis_fuenf_minuten() {
    let zehn_minuten = async |state: SimState| {
        let (sim, env, host) = setup(state).await;
        sim.lock().reject_set = true;
        for _ in 0..60 {
            env.advance(10_000.0);
            hold(&host).await;
            host.tick_all().await;
        }
        sets(&sim).len()
    };
    let n = zehn_minuten(SimState::default()).await;
    assert!((4..=7).contains(&n), "10 min Ablehnung ohne Netzladen: {n} PUTs");
    // Hat der Kunde selbst „Aufladen vom Netz“ an, beendet Halten es: dann höchstens 1 min Abstand (R2-1-3).
    let n = zehn_minuten(SimState { auto_charge: true, ..SimState::default() }).await;
    assert!((10..=14).contains(&n), "10 min Ablehnung bei Netzladen des Kunden: {n} PUTs");
}

/// R2-1-3: Läuft am Gerät womöglich Netzladen, wartet DVhub nach Ablehnungen mit dem Beenden höchstens 60 s (wie bei der
/// Rückgabe), nicht bis zu 5 min. `halten`: abgelehnt wurde Halten selbst, sonst das Nachsenden des Netzladens.
#[tokio::test]
async fn ablehnungen_bremsen_das_beenden_des_netzladens_hoechstens_eine_minute() {
    for halten in [false, true] {
        let (sim, env, host) = setup(SimState::default()).await;
        grid_charge(&host).await;
        if !halten {
            // In der LG-App geändert, Netzladen läuft weiter: DVhub sendet neu.
            sim.lock().backup_soc = 60;
        }
        sim.lock().reject_set = true;
        for _ in 0..40 {
            env.advance(10_000.0);
            if halten {
                hold(&host).await;
            } else {
                grid_charge(&host).await;
            }
        }
        let abgelehnt = env.calls().len() - 1;
        assert!((4..=12).contains(&abgelehnt), "halten={halten}: Ablehnungen mit Pause: {abgelehnt}");
        assert!(sim.lock().auto_charge, "halten={halten}: Netzladen läuft am Gerät weiter");
        // Der Plan lädt wieder, das Gerät nimmt wieder an. Dann begrenzt §14a den Bezug auf die Hauslast.
        grid_charge(&host).await;
        sim.lock().reject_set = false;
        set_load(&env, 600.0);
        for _ in 0..6 {
            env.advance(10_000.0);
            plan(&host, 600.0, "paragraph14a_limit").await;
        }
        assert!(!sim.lock().auto_charge, "halten={halten}: Netzladen nach 60 s nicht beendet: {:?}", sets(&sim));
    }
}

/// R2-1-1: Gleichen die Kundenwerte zufällig DVhubs Halten (Backup an, 50 %, kein Netzladen; Akku bei 30 %), bleiben sie nach
/// einem Zertifikatswechsel die Kundenwerte. DVhub sperrt nicht dauerhaft, sondern sichert sie und steuert wieder.
#[tokio::test]
async fn kundenwerte_die_dvhubs_halten_gleichen_sperren_nicht() {
    let (sim, env, host) = setup_stored(SimState { backup_soc: 50, ..SimState::default() }, "gleich").await;
    hold(&host).await;
    assert_eq!(env.calls(), vec![(settings(true, 50, false), "command".into())], "Halten = Reserve des Kunden");
    sim.lock().cert = 1;
    env.cfg.lock().unwrap()["lgEss"]["httpsPort"] = neue_adresse(&sim).await.into();
    set_switch(&env, false);
    minutes(&env, &host, 3).await;
    set_switch(&env, true);
    for _ in 0..3 {
        env.advance(10_000.0);
        grid_charge(&host).await;
    }
    assert!(!has_log(&env, "battery_actuator_entry_blocked"), "{:?}", env.logs.lock().unwrap());
    assert_eq!(sim_settings(&sim), settings(true, 95, true), "{:?}", env.calls());
    env.advance(30_000.0);
    release(&host).await;
    assert_eq!(sim_settings(&sim), settings(true, 50, false));
}

/// R2-1-6: Not-Halt vor dem ersten Takt (etwa der gespeicherte beim Start), das Profil heißt inzwischen anders: Die offene
/// Rückgabe geht trotzdem hinaus. Ist das LG gar nicht mehr eingetragen, nennt DVhub die Kundenwerte auch im Not-Halt.
#[tokio::test]
async fn not_halt_vor_dem_ersten_takt_nimmt_verwaisten_besitz_zurueck() {
    let (sim, env, host) = setup_stored(SimState::default(), "halt-verwaist").await;
    grid_charge(&host).await;
    drop(host);
    {
        let mut c = env.cfg.lock().unwrap();
        c["manufacturer"] = "lg-ess-home".into();
        c["controlWrite"]["gridSetpointW"]["enabled"] = false.into();
    }
    *env.halted.lock().unwrap() = true;
    let host = host_for(&env);
    let r = host.emergency_stop().await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{r} {:?}", env.logs.lock().unwrap());

    let (sim, env, host) = setup_stored(SimState::default(), "halt-fremd").await;
    grid_charge(&host).await;
    drop(host);
    {
        let mut c = env.cfg.lock().unwrap();
        c["manufacturer"] = "fronius".into();
        c["victron"]["host"] = "192.0.2.7".into();
        c["controlWrite"] = json!({});
    }
    *env.halted.lock().unwrap() = true;
    let host = host_for(&env);
    let r = host.emergency_stop().await;
    assert_eq!(sets(&sim).len(), 1, "nichts gesendet");
    let logs = env.logs.lock().unwrap().clone();
    assert!(logs.iter().any(|l| l.starts_with("battery_actuator_orphan") && l.contains("Backup-SoC 20 %")), "{logs:?}");
    // R3-1-5: Der Not-Halt selbst nennt den Akku als offen, mit den Werten zum Zurückstellen. Wiederholen erreichte das Gerät nicht.
    let offen = &r["actuators"][NAME];
    assert!(dvhub_core::ports::actuators::release_is_open(offen), "{r}");
    assert_eq!(offen["retry"], false, "{r}");
    assert_eq!(offen["outcome"], dvhub_core::ports::actuators::RELEASE_OUTCOME_UNKNOWN, "{r}");
    assert!(offen["error"].as_str().unwrap_or_default().contains("Backup-SoC 20 %"), "{r}");
    // Auch wenn ein Takt den Hinweis schon ins Protokoll geschrieben hat und der Druck erst danach kommt.
    *env.halted.lock().unwrap() = false;
    let host = host_for(&env);
    host.tick_all().await;
    *env.halted.lock().unwrap() = true;
    let r = host.emergency_stop().await;
    assert!(r["actuators"][NAME]["error"].as_str().unwrap_or_default().contains("Backup-SoC 20 %"), "{r}");
    assert_eq!(sets(&sim).len(), 1, "nichts gesendet");

    // Start im gespeicherten Not-Halt (kein neuer Druck): DVhub schreibt nichts, zeigt den offenen Besitz aber an.
    let (sim, env, host) = setup_stored(SimState::default(), "halt-start").await;
    grid_charge(&host).await;
    drop(host);
    *env.halted.lock().unwrap() = true;
    let host = host_for(&env);
    host.tick_all().await;
    assert_eq!(sets(&sim).len(), 1, "im Not-Halt nichts gesendet");
    assert!(owns(&host), "offener Besitz sichtbar: {}", host.status_value());
}

// ---- Profilwechsel mit offener Rückgabe (Gegenprüfung 23.12.2026, A-4) ----------------------------------------------------

/// Neustart, während noch Netzladen läuft oder die Rückgabe unbestätigt ist, und das Profil heißt jetzt anders (Anzeige-Profil oder
/// eigenes): Dieselbe Adresse, dasselbe Gerät, also gibt DVhub zurück. Das LG fällt von selbst nie zurück.
#[tokio::test]
async fn offene_rueckgabe_uebersteht_den_profilwechsel() {
    for (name, unbestaetigt, modbus) in
        [("lg-ess-home", false, false), ("lg-ess-home", true, false), ("mein-lg", false, false), ("lg-ess-home", false, true)]
    {
        let (sim, env, host) = setup_stored(SimState::default(), &format!("profil{name}{unbestaetigt}{modbus}")).await;
        grid_charge(&host).await;
        if unbestaetigt {
            env.advance(30_000.0);
            sim.lock().ignore_set = true;
            release(&host).await;
            sim.lock().ignore_set = false;
        }
        assert_eq!(sim_settings(&sim), settings(true, 95, true));
        drop(host);
        {
            let mut c = env.cfg.lock().unwrap();
            c["manufacturer"] = name.into();
            c["controlWrite"]["gridSetpointW"]["enabled"] = false.into();
            if modbus {
                c["victron"]["port"] = 6503.into();
            }
        }
        let host = host_for(&env);
        minutes(&env, &host, 5).await;
        assert_eq!(sim_settings(&sim), settings(true, 20, false), "{name}, {unbestaetigt}, {modbus}: {:?}", env.logs.lock().unwrap());
        assert!(!has_log(&env, "battery_actuator_orphan"));
    }
}

/// Ist das LG gar nicht mehr eingetragen, schreibt DVhub nichts und nennt die Werte zum Zurückstellen.
#[tokio::test]
async fn profilwechsel_auf_ein_anderes_geraet_nennt_die_kundenwerte() {
    let (sim, env, host) = setup_stored(SimState::default(), "profilfremd").await;
    grid_charge(&host).await;
    drop(host);
    {
        let mut c = env.cfg.lock().unwrap();
        c["manufacturer"] = "fronius".into();
        c["victron"]["host"] = "192.0.2.7".into();
        c["controlWrite"] = json!({});
    }
    let host = host_for(&env);
    minutes(&env, &host, 5).await;
    assert_eq!(sets(&sim).len(), 1, "nichts gesendet");
    let logs = env.logs.lock().unwrap().clone();
    let own: Vec<_> = logs.iter().filter(|l| l.starts_with("battery_actuator_orphan")).collect();
    assert!(own.len() == 1 && own[0].contains("Backup-SoC 20 %") && own[0].contains("LG-App"), "{logs:?}");
}

/// Das Lesen von `datei` bleibt hängen, bis `frei` kommt oder der Test endet, höchstens 5 s. Danach liegt dort wieder, was vorher da war.
fn lesen_haengt(datei: std::path::PathBuf) -> std::sync::mpsc::Sender<()> {
    let echt = datei.with_extension("echt");
    let war_da = std::fs::rename(&datei, &echt).is_ok();
    assert!(std::process::Command::new("mkfifo").arg(&datei).status().unwrap().success());
    let (frei, warten) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = warten.recv_timeout(Duration::from_secs(5));
        // Erst den Namen wegnehmen und die echte Datei zurücklegen, dann das Schreib-Ende einmal öffnen und schließen: Wer schon
        // hängt, kommt durch und liest nichts; wer danach liest, bekommt die echte Datei.
        let weg = datei.with_extension("haengt");
        std::fs::rename(&datei, &weg).unwrap();
        if war_da {
            std::fs::rename(&echt, &datei).unwrap();
        }
        drop(std::fs::OpenOptions::new().read(true).write(true).open(&weg).unwrap());
        std::fs::remove_file(&weg).unwrap();
    });
    frei
}

/// R3-1-1: Die Suche nach Besitz aus einem früheren Lauf liest Dateien von Treibern, die gar nicht eingestellt sind. Antwortet die
/// Ablage dabei nicht, geht die Rückgabe des Akkus, den DVhub gerade führt, trotzdem sofort hinaus. Offen bleibt nur die Frage nach
/// dem früheren Lauf, und die klärt die Wiederholung.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn haengende_ablage_beim_nachsehen_haelt_die_rueckgabe_nicht_auf() {
    let (sim, env, host) = setup_stored(SimState::default(), "halt-lesen").await;
    grid_charge(&host).await;
    let fremd = env.state_path_for("sma-speedwire").unwrap();
    let frei = lesen_haengt(fremd);
    *env.lookup.lock().unwrap() = std::time::Duration::from_millis(100);
    *env.halted.lock().unwrap() = true;
    let t = std::time::Instant::now();
    let r = host.emergency_stop().await;
    let dauer = t.elapsed();
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "Kundenwerte zurück: {r}");
    assert!(dauer < Duration::from_millis(700), "Antwort nach {dauer:?}: {r}");
    assert_eq!(r["ok"], false, "{r}");
    let offen = r["actuators"]["batteryActuators"]["error"].as_str().unwrap_or_default();
    assert!(offen.contains(dvhub_core::durable::HANGS), "{r}");
    assert_ne!(r["actuators"]["batteryActuators"]["retry"], false, "{r}");

    // Der Takt im Not-Halt bleibt daran nicht hängen.
    let t = std::time::Instant::now();
    host.tick_all().await;
    assert!(t.elapsed() < Duration::from_millis(700), "Takt nach {:?}", t.elapsed());

    *env.lookup.lock().unwrap() = std::time::Duration::from_secs(10);
    frei.send(()).unwrap();
    // Wie im Betrieb: wiederholen, bis der Datenträger wieder antwortet. Auf einem vollen Rechner dauert das länger als einen Versuch.
    let t = std::time::Instant::now();
    let r = loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let r = host.emergency_stop_retry().await;
        if r["ok"] == true || t.elapsed() > Duration::from_secs(20) {
            break r;
        }
    };
    assert_eq!(r["ok"], true, "{r}");
    assert!(r["actuators"]["batteryActuators"].is_null(), "{r}");
}

/// R3-1-1: Dasselbe für die eigene Zustandsdatei. Kommt der Not-Halt, bevor DVhub sie gelesen hat (gleich nach dem Start), und
/// antwortet die Ablage nicht, kommt die Antwort trotzdem, und der Akku steht als offen da: Ob DVhub ihn noch führt, ist unbekannt.
/// Die Wiederholung liest die Datei und gibt die Kundenwerte zurück.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_halt_vor_dem_lesen_der_eigenen_ablage_antwortet_und_holt_nach() {
    let (sim, env, host) = setup_stored(SimState::default(), "halt-eigen").await;
    grid_charge(&host).await;
    drop(host);
    let frei = lesen_haengt(env.state_path_for(NAME).unwrap());
    *env.lookup.lock().unwrap() = std::time::Duration::from_millis(100);
    *env.halted.lock().unwrap() = true;
    let host = host_for(&env);
    let t = std::time::Instant::now();
    let r = host.emergency_stop().await;
    let dauer = t.elapsed();
    assert!(dauer < Duration::from_millis(700), "Antwort nach {dauer:?}: {r}");
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["actuators"][NAME]["error"].as_str().unwrap_or_default().contains(dvhub_core::durable::HANGS), "{r}");
    assert_eq!(sets(&sim).len(), 1, "ohne den gespeicherten Stand geht nichts hinaus");

    *env.lookup.lock().unwrap() = std::time::Duration::from_secs(10);
    frei.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r = host.emergency_stop_retry().await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "Kundenwerte zurück: {r}");
}

/// R3-1-1: Hat der Takt die Ablage schon nach Besitz aus einem früheren Lauf durchsucht, liest der Not-Halt dort nichts mehr. Hängt
/// die Karte erst danach, wartet weder die Rückgabe noch die Antwort, und es bleibt nichts offen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nach_der_suche_im_takt_liest_der_not_halt_die_ablage_nicht_mehr() {
    let (sim, env, host) = setup_stored(SimState::default(), "halt-gesucht").await;
    grid_charge(&host).await;
    host.tick_all().await;
    let frei = lesen_haengt(env.state_path_for("sma-speedwire").unwrap());
    *env.halted.lock().unwrap() = true;
    let t = std::time::Instant::now();
    let r = host.emergency_stop().await;
    let dauer = t.elapsed();
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "Kundenwerte zurück: {r}");
    assert!(dauer < Duration::from_millis(700), "Antwort nach {dauer:?}: {r}");
    assert_eq!(r["ok"], true, "{r}");
    assert!(r["actuators"]["batteryActuators"].is_null(), "{r}");
    drop(frei);
}

/// R3-1-1: Gesucht wird einmal je Einstellung, nicht einmal je Lauf. Ist das LG erst nicht mehr eingetragen und trägt der Kunde
/// seine Adresse dann wieder ein, sucht DVhub neu und gibt die Kundenwerte zurück.
#[tokio::test]
async fn wieder_eingetragenes_lg_bekommt_seine_werte_zurueck() {
    let (sim, env, host) = setup_stored(SimState::default(), "wieder-da").await;
    grid_charge(&host).await;
    drop(host);
    let adresse = env.cfg.lock().unwrap()["victron"]["host"].clone();
    {
        let mut c = env.cfg.lock().unwrap();
        c["manufacturer"] = "fronius".into();
        c["victron"]["host"] = "192.0.2.7".into();
        c["controlWrite"] = json!({});
    }
    let host = host_for(&env);
    minutes(&env, &host, 2).await;
    assert_eq!(sets(&sim).len(), 1, "anderes Gerät eingetragen: nichts gesendet");
    env.cfg.lock().unwrap()["victron"]["host"] = adresse;
    minutes(&env, &host, 5).await;
    assert_eq!(sim_settings(&sim), settings(true, 20, false), "{:?}", env.logs.lock().unwrap());
}

/// Reicht die Frist nicht, um die gespeicherten Stände zu lesen, nennt der Not-Halt das als offen (der Kern wiederholt) und
/// verliert nichts: Der nächste Aufruf findet den Besitz.
#[tokio::test]
async fn not_halt_mit_abgelaufener_suchfrist_bleibt_offen_und_findet_beim_naechsten_mal() {
    let (sim, env, host) = setup_stored(SimState::default(), "halt-frist").await;
    grid_charge(&host).await;
    drop(host);
    {
        let mut c = env.cfg.lock().unwrap();
        c["manufacturer"] = "fronius".into();
        c["victron"]["host"] = "192.0.2.7".into();
        c["controlWrite"] = json!({});
    }
    *env.halted.lock().unwrap() = true;
    *env.lookup.lock().unwrap() = std::time::Duration::ZERO;
    let host = host_for(&env);
    let r = host.emergency_stop().await;
    assert_eq!(r["ok"], false, "{r}");
    assert!(r.to_string().contains("ließ sich nicht nachsehen"), "{r}");
    *env.lookup.lock().unwrap() = std::time::Duration::from_secs(10);
    let r = host.emergency_stop_retry().await;
    assert!(r["actuators"][NAME]["error"].as_str().unwrap_or_default().contains("Backup-SoC 20 %"), "{r}");
    assert_eq!(sets(&sim).len(), 1, "nichts gesendet");
}

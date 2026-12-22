//! Beginn des laufenden Geräte-Laufs (A-P09-37): die Brücke meldet je eosId, seit wann ein planbares Gerät läuft
//! (`<eosId>.run_started_at`, UNIX-Sekunden, `0` = beendet), damit der nächste Planungslauf den Lauf als laufend
//! kennt und weder neu startet noch abbricht. Node meldet das nicht.
//!
//! Hier die Brücke (Randfälle); der Weg bis in den Kern steht in `eos_dienst.rs`
//! (`laufender_geraetelauf_bleibt_ueber_mehrere_planungen_gleich`).
//!
//! Rot vorher: `applianceRunStartedAt` und der reservierte Eintrag im geteilten Store gab es nicht.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::Clock;
use dvhub_core::ports::devices::DeviceBridgeIo;
use dvhub_devices::device_actuator::ActuatorIo;
use dvhub_optimizer::eos_device_bridge::{EosDeviceBridge, RUN_STARTED_STORE_KEY};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 14.11.2023 22:13:20 UTC = 23:13:20 Berlin: 46 min 40 s vor Mitternacht.
const NOW_MS: i64 = 1_700_000_000_000;
const MIN: i64 = 60_000;

fn dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::env::temp_dir().join(format!("dvhub-lauf-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)))
}

/// Endpunkt-Attrappe; `fail` lässt jedes Veröffentlichen scheitern.
#[derive(Default)]
struct Io {
    fail: AtomicBool,
    sent: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl ActuatorIo for Io {
    async fn set_device_output(&self, _: &str, _: bool) -> Option<Value> {
        None
    }
    async fn publish(&self, topic: &str, payload: &str, _: bool) -> Result<(), String> {
        if self.fail.load(Ordering::SeqCst) {
            return Err("kaputt".into());
        }
        self.sent.lock().unwrap().push((topic.into(), payload.into()));
        Ok(())
    }
    fn prefix(&self) -> String {
        "dvhub".into()
    }
}

struct Port(Arc<dyn ActuatorIo>);

#[async_trait]
impl DeviceBridgeIo for Port {
    fn available(&self) -> bool {
        true
    }
    async fn actuate(&self, device: &Value, command: &Value) -> Value {
        dvhub_devices::device_actuator::apply(&*self.0, device, command).await
    }
    fn command_key(&self, device: &Value, command: &Value) -> String {
        dvhub_devices::device_actuator::command_key(device, command)
    }
    fn schedulable_devices(&self, cfg: &Value) -> (Vec<Value>, Vec<Value>) {
        dvhub_devices::device_schedulable::load_schedulable_devices(cfg)
    }
    fn heater_power_w(&self, args: &Value, now_ms: f64) -> Value {
        dvhub_devices::device_modulating_heater::compute_heater_power_w(args, now_ms)
    }
}

fn spueler() -> Value {
    json!({"id": "dishwasher", "name": "Spüler", "schedulable": true, "kind": "deferrable",
           "plan": {"energyWh": 900, "durationH": 2}, "endpoint": {"type": "mqtt_expose"}})
}

struct Bench {
    ctx: dvhub_core::Ctx,
    clock: Arc<dvhub_core::FakeClock>,
    io: Arc<Io>,
    /// Solldienst „Gerät im Fenster“ der Lösung.
    on: Arc<AtomicBool>,
    store: Arc<Mutex<Option<Value>>>,
}

impl Bench {
    fn new(devices: Value, dir: std::path::PathBuf) -> Self {
        let cfg = json!({"devices": devices});
        let mut lc = dvhub_core::empty_config("/x/config.json");
        lc.raw_config = cfg.clone();
        lc.effective_config = cfg;
        let clock = Arc::new(dvhub_core::FakeClock::new(NOW_MS));
        let ctx = dvhub_core::Ctx::for_tests(lc, clock.clone(), dvhub_core::Paths::for_tests(dir));
        let io = Arc::new(Io::default());
        ctx.ports.device_bridge_io.install(Arc::new(Port(io.clone() as Arc<dyn ActuatorIo>)) as Arc<dyn DeviceBridgeIo>);
        Self { ctx, clock, io, on: Arc::new(AtomicBool::new(false)), store: Arc::new(Mutex::new(None)) }
    }

    /// Eine Brücke; mehrere Brücken auf demselben `Bench` stellen einen Neustart von DVhub dar.
    fn bridge(&self) -> EosDeviceBridge {
        let (clock, on) = (self.clock.clone(), self.on.clone());
        let bridge = EosDeviceBridge::new(self.ctx.clone(), self.io.clone() as Arc<dyn ActuatorIo>)
            .with_read_only(|| false)
            .with_appliance_cycles_store(self.store.clone())
            .with_solution_source(move |_| {
                let now = clock.now_ms();
                let row = |k: i64| json!({"ts_utc": dvhub_optimizer::jsv::iso(now - 15 * MIN + k * 15 * MIN), "appliances": {"appl_dish_running": if on.load(Ordering::SeqCst) { 1200 } else { 0 }}});
                Some(json!({"rows": [row(0), row(1), row(2)]}))
            });
        bridge.set_eos_appliance_id_map(&json!({"appl_dish": "dishwasher"}));
        bridge
    }

    async fn tick_at(&self, bridge: &EosDeviceBridge, at_ms: i64, on: bool) -> Value {
        self.clock.set(at_ms);
        self.on.store(on, Ordering::SeqCst);
        bridge.tick().await
    }

    fn started(&self) -> Value {
        self.store.lock().unwrap().clone().and_then(|v| v.get(RUN_STARTED_STORE_KEY).cloned()).unwrap_or(Value::Null)
    }

    fn cycles(&self, bridge: &EosDeviceBridge) -> Value {
        bridge.state()["optimizer"]["applianceCyclesToday"]["appl_dish"].clone()
    }
}

#[tokio::test]
async fn lauf_meldet_beginn_bleibt_gleich_und_endet_mit_null() {
    let b = Bench::new(json!([spueler()]), dir("grund"));
    let bridge = b.bridge();
    assert_eq!(b.started(), Value::Null, "vor dem ersten Takt nichts gemeldet");
    b.tick_at(&bridge, NOW_MS, true).await;
    let start_s = NOW_MS / 1000;
    assert_eq!(b.started(), json!({"appl_dish": start_s}));
    assert_eq!(bridge.state()["optimizer"]["applianceRunStartedAt"], json!({"appl_dish": start_s}));
    // Planungen und Takte alle 15 min während des 2-h-Laufs: derselbe Beginn, kein Neustart.
    for k in 1..=7 {
        b.tick_at(&bridge, NOW_MS + k * 15 * MIN, true).await;
        assert_eq!(b.started(), json!({"appl_dish": start_s}), "Takt {k}");
    }
    // Ende nach 2 h: 0 gemeldet, der Lauf zählt.
    b.tick_at(&bridge, NOW_MS + 120 * MIN, false).await;
    assert_eq!(b.started(), json!({"appl_dish": 0}));
    assert_eq!(b.cycles(&bridge), json!(1));
    // Weitere Takte ohne Lauf lassen die 0 stehen.
    b.tick_at(&bridge, NOW_MS + 135 * MIN, false).await;
    assert_eq!(b.started(), json!({"appl_dish": 0}));
}

#[tokio::test]
async fn lauf_ueber_mitternacht_behaelt_den_beginn() {
    let b = Bench::new(json!([spueler()]), dir("mitternacht"));
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS, true).await; // 23:13 Berlin
    let start_s = NOW_MS / 1000;
    b.tick_at(&bridge, NOW_MS + 30 * MIN, true).await; // 23:43
    b.tick_at(&bridge, NOW_MS + 60 * MIN, true).await; // 00:13, neuer Tag
    assert_eq!(b.started(), json!({"appl_dish": start_s}), "Beginn bleibt über den Tageswechsel");
    b.tick_at(&bridge, NOW_MS + 120 * MIN, false).await; // 01:13
    assert_eq!(b.started(), json!({"appl_dish": 0}));
    // Wie Node `trackCycle`: der Tageszähler wurde um Mitternacht gelöscht, der beendete Lauf zählt für den neuen Tag.
    assert_eq!(b.cycles(&bridge), json!(1));
}

#[tokio::test]
async fn zweiter_lauf_meldet_seinen_eigenen_beginn() {
    let b = Bench::new(json!([spueler()]), dir("zweiter"));
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS, true).await;
    b.tick_at(&bridge, NOW_MS + 60 * MIN, false).await;
    assert_eq!(b.started(), json!({"appl_dish": 0}));
    assert_eq!(b.cycles(&bridge), json!(1));
    b.tick_at(&bridge, NOW_MS + 90 * MIN, true).await;
    assert_eq!(b.started(), json!({"appl_dish": (NOW_MS + 90 * MIN) / 1000}));
    b.tick_at(&bridge, NOW_MS + 150 * MIN, false).await;
    assert_eq!(b.started(), json!({"appl_dish": 0}));
    assert_eq!(b.cycles(&bridge), json!(2));
}

#[tokio::test]
async fn abbruch_vor_der_halben_dauer_zaehlt_nicht_wird_aber_beendet_gemeldet() {
    let b = Bench::new(json!([spueler()]), dir("abbruch"));
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS, true).await;
    // Nach 30 min AUS (Dauer 2 h → halbe Dauer 60 min): kein fertiger Lauf wie in `trackCycle`, der Beginn ist beendet.
    b.tick_at(&bridge, NOW_MS + 30 * MIN, false).await;
    assert_eq!(b.started(), json!({"appl_dish": 0}));
    assert_eq!(b.cycles(&bridge), json!(0));
}

#[tokio::test]
async fn not_halt_und_fehlgeschlagenes_schalten_aendern_den_beginn_nicht() {
    let b = Bench::new(json!([spueler()]), dir("pause"));
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS, true).await;
    let before = b.started();
    // Not-Halt: nichts schalten, nichts zurücksetzen (H-8), auch kein Ende melden.
    let cw = b.ctx.state.writer(dvhub_core::Slice::Ctrl).unwrap();
    cw.set(json!({"discretionaryWritesPaused": true}));
    let r = b.tick_at(&bridge, NOW_MS + 15 * MIN, false).await;
    assert_eq!(r["skipped"], json!("paused"), "{r}");
    assert_eq!(b.started(), before);
    cw.set(json!({"discretionaryWritesPaused": false}));
    // Schalten schlägt fehl: das Gerät gilt nicht als geschaltet, also auch kein Ende melden.
    b.io.fail.store(true, Ordering::SeqCst);
    let r = b.tick_at(&bridge, NOW_MS + 30 * MIN, false).await;
    assert_eq!(r["status"][0]["ok"], json!(false), "{r}");
    assert_eq!(b.started(), before);
    // Fehlgeschlagenes EIN eines nie gelaufenen Geräts meldet keinen Beginn.
    let b2 = Bench::new(json!([spueler()]), dir("fehl"));
    b2.io.fail.store(true, Ordering::SeqCst);
    let bridge2 = b2.bridge();
    b2.tick_at(&bridge2, NOW_MS, true).await;
    assert_eq!(b2.started(), Value::Null);
}

#[tokio::test]
async fn modulierender_heizstab_wird_nicht_als_geraetelauf_gemeldet() {
    let heizstab = json!({"id": "elwa", "name": "Elwa", "schedulable": true, "kind": "modulating",
        "plan": {"maxPowerW": 1400, "minPowerW": 400}, "endpoint": {"type": "mqtt_expose"}});
    let b = Bench::new(json!([heizstab, spueler()]), dir("heizstab"));
    let vw = b.ctx.state.writer(dvhub_core::Slice::Victron).unwrap();
    vw.set(json!({"solarToGridW": 900, "gridImportW": 0, "batteryDischargeW": 0}));
    let bridge = b.bridge();
    let r = b.tick_at(&bridge, NOW_MS, true).await;
    assert!(r["status"].as_array().unwrap().iter().any(|s| s["id"] == json!("elwa") && s["powerW"] == json!(900)), "{r}");
    // Nur das Gerät mit Zuordnung steht im Beginn-Verzeichnis.
    assert_eq!(b.started(), json!({"appl_dish": NOW_MS / 1000}));
}

#[tokio::test]
async fn neustart_mitten_im_lauf_behaelt_den_beginn() {
    let d = dir("neustart");
    let b = Bench::new(json!([spueler()]), d.clone());
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS, true).await;
    let start_s = NOW_MS / 1000;
    assert!(dvhub_core::durable::settle(std::time::Duration::from_secs(10)));
    assert!(d.join(dvhub_optimizer::eos_device_bridge::RUNS_STATE_FILE).exists(), "Beginn wird bei Start geschrieben");
    // Neustart: neue Brücke, leerer Store, gleiche Zustandsdatei.
    drop(bridge);
    *b.store.lock().unwrap() = None;
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS + 45 * MIN, true).await;
    assert_eq!(b.started(), json!({"appl_dish": start_s}), "nicht der Zeitpunkt des Neustarts");
    // Das Ende danach zählt wie ohne Neustart (≥ halbe Dauer seit dem echten Beginn).
    b.tick_at(&bridge, NOW_MS + 90 * MIN, false).await;
    assert_eq!(b.started(), json!({"appl_dish": 0}));
    assert_eq!(b.cycles(&bridge), json!(1));
}

#[tokio::test]
async fn schreibt_nur_bei_beginn_und_ende() {
    let d = dir("wenig");
    let b = Bench::new(json!([spueler()]), d.clone());
    let bridge = b.bridge();
    let file = d.join(dvhub_optimizer::eos_device_bridge::RUNS_STATE_FILE);
    b.tick_at(&bridge, NOW_MS, true).await;
    assert!(dvhub_core::durable::settle(std::time::Duration::from_secs(10)));
    let stamp = std::fs::metadata(&file).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    for k in 1..=5 {
        b.tick_at(&bridge, NOW_MS + k * 15 * MIN, true).await;
    }
    assert!(dvhub_core::durable::settle(std::time::Duration::from_secs(10)));
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), stamp, "keine Schreibung mitten im Lauf");
    b.tick_at(&bridge, NOW_MS + 120 * MIN, false).await;
    assert!(dvhub_core::durable::settle(std::time::Duration::from_secs(10)));
    assert_ne!(std::fs::metadata(&file).unwrap().modified().unwrap(), stamp, "Ende wird geschrieben");
}

/// Neustart ohne jede Lösung: der erste Takt schaltet aus (Fail-safe), beendet aber den gespeicherten Lauf nicht und
/// zählt ihn nicht als abgeschlossen (Befunde e3d1b5278 P1, 17fcd00cf P2-2).
#[tokio::test]
async fn neustart_ohne_loesung_behaelt_den_lauf_und_zaehlt_ihn_nicht() {
    let d = dir("neustart-ohne-loesung");
    let b = Bench::new(json!([spueler()]), d.clone());
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS, true).await;
    let start_s = NOW_MS / 1000;
    drop(bridge);
    *b.store.lock().unwrap() = None;
    // Neue Brücke, noch keine Lösung (EOS ist nach dem Neustart noch nicht gelaufen).
    let blind = EosDeviceBridge::new(b.ctx.clone(), b.io.clone() as Arc<dyn ActuatorIo>)
        .with_read_only(|| false)
        .with_appliance_cycles_store(b.store.clone())
        .with_solution_source(|_| None);
    blind.set_eos_appliance_id_map(&json!({"appl_dish": "dishwasher"}));
    b.clock.set(NOW_MS + 75 * MIN);
    blind.tick().await;
    assert_eq!(blind.state()["optimizer"]["applianceCyclesToday"]["appl_dish"], Value::Null, "Lauf zählt nicht als fertig");
    assert!(dvhub_core::durable::settle(std::time::Duration::from_secs(10)));
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(d.join(dvhub_optimizer::eos_device_bridge::RUNS_STATE_FILE)).unwrap()).unwrap();
    assert_eq!(saved["runs"]["dishwasher"], json!(NOW_MS), "gespeicherter Beginn bleibt");
    // Sobald die Lösung da ist, läuft derselbe Lauf mit seinem echten Beginn weiter.
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS + 76 * MIN, true).await;
    assert_eq!(b.started(), json!({"appl_dish": start_s}));
}

/// Wird ein laufendes Gerät abgeschaltet (deaktiviert oder gelöscht), vergisst die Brücke den Laufbeginn: bei erneutem
/// Einschalten beginnt ein neuer Lauf (Befund 17fcd00cf P2-4).
#[tokio::test]
async fn deaktiviertes_geraet_behaelt_keinen_laufbeginn() {
    let d = dir("deaktiviert");
    let b = Bench::new(json!([spueler()]), d.clone());
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS, true).await;
    assert_eq!(b.started(), json!({"appl_dish": NOW_MS / 1000}));
    // Gerät aus der Konfiguration nehmen.
    let mut lc = (*b.ctx.config.current()).clone();
    lc.effective_config = json!({"devices": []});
    b.ctx.config.publish(lc);
    b.tick_at(&bridge, NOW_MS + 30 * MIN, true).await;
    assert_eq!(b.started(), json!({"appl_dish": 0}), "Beginn zurückgenommen");
    // Wieder eingetragen: neuer Lauf, neuer Beginn.
    let mut lc = (*b.ctx.config.current()).clone();
    lc.effective_config = json!({"devices": [spueler()]});
    b.ctx.config.publish(lc);
    b.tick_at(&bridge, NOW_MS + 90 * MIN, true).await;
    assert_eq!(b.started(), json!({"appl_dish": (NOW_MS + 90 * MIN) / 1000}));
}

/// Der Takt der Brücke liegt bis zu 30 s hinter der Slotgrenze. Beginnt das Fenster des Plans gerade erst, gilt die
/// Slotgrenze als Beginn des Laufs (sonst läuft das Ende in einen Slot zu viel hinein, Befund 17fcd00cf P1). Ein
/// Fenster, das schon lange offen ist (Gerät war aus), beginnt beim echten Einschalten.
#[tokio::test]
async fn beginn_des_laufs_liegt_auf_der_slotgrenze_des_plans() {
    let boundary = (NOW_MS / (15 * MIN) + 1) * 15 * MIN;
    let b = Bench::new(json!([spueler()]), dir("slotgrenze"));
    let clock = b.clock.clone();
    let mk = |first: i64| {
        let bridge = EosDeviceBridge::new(b.ctx.clone(), b.io.clone() as Arc<dyn ActuatorIo>)
            .with_read_only(|| false)
            .with_appliance_cycles_store(b.store.clone())
            .with_solution_source(move |_| {
                let rows: Vec<Value> = (0..8)
                    .map(|k| json!({"ts_utc": dvhub_optimizer::jsv::iso(first + k * 15 * MIN), "appliances": {"appl_dish_running": 1200}}))
                    .collect();
                Some(json!({"rows": rows}))
            });
        bridge.set_eos_appliance_id_map(&json!({"appl_dish": "dishwasher"}));
        bridge
    };
    // Fenster beginnt an der Slotgrenze, die Brücke sieht es 20 s später.
    let bridge = mk(boundary);
    clock.set(boundary + 20_000);
    bridge.tick().await;
    assert_eq!(b.started(), json!({"appl_dish": boundary / 1000}), "Beginn = Slotgrenze, nicht Taktzeit");
    // Fenster läuft schon 45 min, die Brücke sieht es erst jetzt: echter Beginn = jetzt.
    let b2 = Bench::new(json!([spueler()]), dir("slotgrenze-spaet"));
    let first = boundary - 45 * MIN;
    let bridge2 = EosDeviceBridge::new(b2.ctx.clone(), b2.io.clone() as Arc<dyn ActuatorIo>)
        .with_read_only(|| false)
        .with_appliance_cycles_store(b2.store.clone())
        .with_solution_source(move |_| {
            let rows: Vec<Value> = (0..8)
                .map(|k| json!({"ts_utc": dvhub_optimizer::jsv::iso(first + k * 15 * MIN), "appliances": {"appl_dish_running": 1200}}))
                .collect();
            Some(json!({"rows": rows}))
        });
    bridge2.set_eos_appliance_id_map(&json!({"appl_dish": "dishwasher"}));
    b2.clock.set(boundary + 20_000);
    bridge2.tick().await;
    assert_eq!(b2.started(), json!({"appl_dish": (boundary + 20_000) / 1000}));
}

/// Brücke auf festem Stundenraster: Zeilen ab `first`, laufend in den Stunden `on`.
fn stunden_bruecke(b: &Bench, first: i64, on: Arc<Mutex<(i64, Vec<bool>)>>) -> EosDeviceBridge {
    let bridge = EosDeviceBridge::new(b.ctx.clone(), b.io.clone() as Arc<dyn ActuatorIo>)
        .with_read_only(|| false)
        .with_appliance_cycles_store(b.store.clone())
        .with_solution_source(move |_| {
            let (shift, on) = on.lock().unwrap().clone();
            let rows: Vec<Value> = (0..on.len() as i64)
                .map(|k| json!({"ts_utc": dvhub_optimizer::jsv::iso(first + (shift + k) * 60 * MIN), "applianceRun": {"appl_dish": i32::from(on[k as usize])}}))
                .collect();
            Some(json!({"rows": rows, "generatedAt": shift}))
        });
    bridge.set_eos_appliance_id_map(&json!({"appl_dish": "dishwasher"}));
    bridge
}

/// Stundenraster: ein mitten im Slot gestartetes Gerät läuft seine ganze Laufzeit (nicht nur bis zum Slotende) und wird
/// vom Rest eines zu langen Fensters weder weiter betrieben noch neu gestartet (A-P09-45).
#[tokio::test]
async fn sofort_gestartetes_geraet_laeuft_genau_seine_laufzeit() {
    let hour = NOW_MS / (60 * MIN) * 60 * MIN;
    let begin = hour + 20 * MIN;
    let end = begin + 120 * MIN;
    // Plan deckt 2 Slots (bis +2:00), Laufzeit endet +2:20.
    let b = Bench::new(json!([spueler()]), dir("stunde-kurz"));
    let plan = Arc::new(Mutex::new((0, vec![true, true, false, false])));
    let bridge = stunden_bruecke(&b, hour, plan.clone());
    let mut on = Vec::new();
    for m in (0..=180).step_by(5) {
        b.clock.set(begin + m * MIN);
        on.push((m, bridge.tick().await["status"][0]["on"] == json!(true)));
    }
    assert!(on.iter().all(|(m, o)| *o == (*m < 120)), "{on:?}");
    assert_eq!((b.started(), b.cycles(&bridge)), (json!({"appl_dish": 0}), json!(1)));

    // Neu geplant mit laufendem Gerät deckt der Plan 3 Slots (bis +3:00): trotzdem Ende bei +2:20, kein zweiter Start.
    let b = Bench::new(json!([spueler()]), dir("stunde-lang"));
    let plan = Arc::new(Mutex::new((0, vec![true, true, true, false])));
    let bridge = stunden_bruecke(&b, hour, plan.clone());
    let mut on = Vec::new();
    for m in (0..=170).step_by(5) {
        b.clock.set(begin + m * MIN);
        if begin + m * MIN >= hour + 120 * MIN {
            *plan.lock().unwrap() = (2, vec![true, false]);
        }
        on.push((m, bridge.tick().await["status"][0]["on"] == json!(true)));
    }
    assert!(on.iter().all(|(m, o)| *o == (*m < 120)), "{on:?}");
    assert_eq!(b.cycles(&bridge), json!(1));

    // Verschwindet das Fenster mitten im Lauf, bleibt es beim Abbruch; ein späteres Fenster startet wieder.
    let b = Bench::new(json!([spueler()]), dir("stunde-abbruch"));
    let plan = Arc::new(Mutex::new((0, vec![true, true, false, false])));
    let bridge = stunden_bruecke(&b, hour, plan.clone());
    b.clock.set(begin);
    assert_eq!(bridge.tick().await["status"][0]["on"], json!(true));
    *plan.lock().unwrap() = (0, vec![false, false, false, true, true]);
    b.clock.set(begin + 30 * MIN);
    assert_eq!(bridge.tick().await["status"][0]["on"], json!(false));
    b.clock.set(end + 60 * MIN);
    assert_eq!(bridge.tick().await["status"][0]["on"], json!(true));
}

/// Gleiche Kennung, anderer Endpunkt = anderes Gerät: Läufe und Zähler des alten gelten nicht, auch nicht nach einem
/// Neustart, und der Plan von vor dem Tausch startet das neue nicht (A-P09-44).
#[tokio::test]
async fn ersetztes_geraet_erbt_keine_laeufe() {
    let neu = |topic: &str| {
        let mut d = spueler();
        d["endpoint"] = json!({"type": "mqtt_publish", "commandTopic": topic, "onPayload": "1", "offPayload": "0"});
        d
    };
    let tausche = |b: &Bench, d: Value| {
        let mut lc = (*b.ctx.config.current()).clone();
        lc.raw_config = json!({"devices": [d]});
        lc.effective_config = lc.raw_config.clone();
        b.ctx.config.publish(lc);
    };
    let b = Bench::new(json!([neu("a")]), dir("tausch"));
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS - 180 * MIN, true).await;
    b.tick_at(&bridge, NOW_MS - 60 * MIN, false).await;
    assert_eq!(b.cycles(&bridge), json!(1));
    tausche(&b, neu("b"));
    b.tick_at(&bridge, NOW_MS - 59 * MIN, false).await;
    assert_eq!(b.cycles(&bridge), json!(0), "Zähler des alten Geräts");
    let store = b.store.lock().unwrap().clone().unwrap();
    assert_eq!((&store["appl_dish"], &store["__replaced"]), (&json!(0), &json!(["appl_dish"])), "{store}");
    assert_eq!(b.started(), json!({}));

    // Tausch, während DVhub aus ist.
    let b = Bench::new(json!([neu("a")]), dir("tausch-neustart"));
    let bridge = b.bridge();
    b.tick_at(&bridge, NOW_MS - 180 * MIN, true).await;
    b.tick_at(&bridge, NOW_MS - 60 * MIN, false).await;
    *b.store.lock().unwrap() = None;
    b.bridge().publish_restored();
    assert_eq!(b.store.lock().unwrap().clone().unwrap()["__restored"]["cycles"], json!({"dishwasher": 1}), "gleiches Gerät");
    *b.store.lock().unwrap() = None;
    tausche(&b, neu("b"));
    b.bridge().publish_restored();
    assert_eq!(b.store.lock().unwrap().clone(), None, "ersetztes Gerät");

    // Tausch mitten im Lauf: der alte Plan startet das neue Gerät nicht, eine neue Lösung schon.
    let hour = NOW_MS / (60 * MIN) * 60 * MIN;
    let b = Bench::new(json!([neu("a")]), dir("tausch-lauf"));
    let plan = Arc::new(Mutex::new((0, vec![true, true, false])));
    let bridge = stunden_bruecke(&b, hour, plan.clone());
    b.clock.set(hour);
    assert_eq!(bridge.tick().await["status"][0]["on"], json!(true));
    tausche(&b, neu("b"));
    for m in [1, 2] {
        b.clock.set(hour + m * MIN);
        assert_eq!(bridge.tick().await["status"][0]["on"], json!(false));
    }
    *plan.lock().unwrap() = (1, vec![true, true, false]);
    b.clock.set(hour + 60 * MIN);
    assert_eq!(bridge.tick().await["status"][0]["on"], json!(true));
    assert_eq!(b.started(), json!({"appl_dish": (hour + 60 * MIN) / 1000}));
}

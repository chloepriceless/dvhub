//! Verlorene Schaltbefehle und Eingriffe von Hand (A-P09-47, SH-1). Die Brücke merkte sich nur den zuletzt
//! **gesendeten** Befehl, ohne Zeit. Kam ein „an“ ohne Fehler beim Senden nicht am Gerät an (Shelly schaltet nicht),
//! sendete sie es nie wieder, und der Lauf zählte trotzdem als begonnen. Jetzt beim Shelly (meldet seinen Zustand über
//! den Geräte-Dienst): nie bestätigt und widersprochen → nach 60 s erneut; bestätigt und später anders gemessen → von
//! Hand geschaltet, bis zum nächsten anderen Befehl (Fensterende) nichts mehr. MQTT ohne Rückmeldung: einmal, wie Node.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::Clock;
use dvhub_core::ports::DeviceServiceView;
use dvhub_core::ports::devices::DeviceBridgeIo;
use dvhub_devices::device_actuator::ActuatorIo;
use dvhub_optimizer::eos_device_bridge::{EosDeviceBridge, RUN_STARTED_STORE_KEY};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const NOW_MS: i64 = 1_700_000_000_000;
const MIN: i64 = 60_000;

fn dir(tag: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::env::temp_dir().join(format!("dvhub-wdh-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)))
}

/// Endpunkt-Attrappe: Shelly-Schalten meldet immer `ok`, MQTT wird aufgezeichnet.
#[derive(Default)]
struct Io {
    /// Shelly-Schalten scheitert.
    fail: std::sync::atomic::AtomicBool,
    /// `lastSeen` des Geräte-Dienstes: ein gescheitertes Schalten bringt währenddessen eine neue Rückmeldung (+1 ms).
    seen: Mutex<Option<Arc<Mutex<Option<i64>>>>>,
    switched: Mutex<Vec<bool>>,
    sent: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl ActuatorIo for Io {
    async fn set_device_output(&self, _: &str, on: bool) -> Option<Value> {
        if self.fail.load(Ordering::SeqCst) {
            if let Some(seen) = self.seen.lock().unwrap().as_ref() {
                let mut v = seen.lock().unwrap();
                *v = v.map(|x| x + 1);
            }
            return Some(json!({"ok": false, "error": "kaputt"}));
        }
        self.switched.lock().unwrap().push(on);
        Some(json!({"ok": true}))
    }
    async fn publish(&self, topic: &str, payload: &str, _: bool) -> Result<(), String> {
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
}

/// Geräte-Dienst-Attrappe: meldet den Shelly mit dem eingestellten Ausgang.
/// Zweites Feld: `lastSeen` (ms), `None` = ohne Angabe.
struct Dienst(Arc<Mutex<Option<bool>>>, Arc<Mutex<Option<i64>>>);

#[async_trait]
impl DeviceServiceView for Dienst {
    fn devices(&self) -> Option<Vec<Value>> {
        let out = *self.0.lock().unwrap();
        let mut d = json!({"id": "plug", "online": true, "output": out});
        if let Some(seen) = *self.1.lock().unwrap() {
            d["lastSeen"] = json!(seen);
        }
        Some(vec![d])
    }
}

fn shelly() -> Value {
    json!({"id": "plug", "name": "Spüler", "schedulable": true, "kind": "deferrable", "adapter": "shelly-http",
           "shelly": {"host": "127.0.0.1"}, "plan": {"energyWh": 900, "durationH": 2},
           "endpoint": {"type": "shelly", "shellyDeviceId": "plug"}})
}

fn mqtt() -> Value {
    json!({"id": "plug", "name": "Spüler", "schedulable": true, "kind": "deferrable",
           "plan": {"energyWh": 900, "durationH": 2}, "endpoint": {"type": "mqtt_publish", "commandTopic": "spueler/set",
           "onPayload": "ON", "offPayload": "OFF"}})
}

struct Bench {
    ctx: dvhub_core::Ctx,
    /// Die Lösung will das Gerät AN.
    plan_on: Arc<std::sync::atomic::AtomicBool>,
    /// Keine Lösung (EOS liefert nichts).
    no_solution: Arc<std::sync::atomic::AtomicBool>,
    /// Feste Lösungszeilen statt der mitlaufenden.
    rows: Arc<Mutex<Option<Value>>>,
    clock: Arc<dvhub_core::FakeClock>,
    io: Arc<Io>,
    output: Arc<Mutex<Option<bool>>>,
    last_seen: Arc<Mutex<Option<i64>>>,
    store: Arc<Mutex<Option<Value>>>,
    bridge: EosDeviceBridge,
}

impl Bench {
    fn new(device: Value, tag: &str) -> Self {
        let cfg = json!({"devices": [device]});
        let mut lc = dvhub_core::empty_config("/x/config.json");
        lc.raw_config = cfg.clone();
        lc.effective_config = cfg;
        let clock = Arc::new(dvhub_core::FakeClock::new(NOW_MS));
        let ctx = dvhub_core::Ctx::for_tests(lc, clock.clone(), dvhub_core::Paths::for_tests(dir(tag)));
        let io = Arc::new(Io::default());
        ctx.ports.device_bridge_io.install(Arc::new(Port(io.clone() as Arc<dyn ActuatorIo>)) as Arc<dyn DeviceBridgeIo>);
        let output = Arc::new(Mutex::new(Some(false)));
        let last_seen = Arc::new(Mutex::new(None));
        *io.seen.lock().unwrap() = Some(last_seen.clone());
        ctx.ports.device_service.install(Arc::new(Dienst(output.clone(), last_seen.clone())) as Arc<dyn DeviceServiceView>);
        let store = Arc::new(Mutex::new(None));
        let c = clock.clone();
        let plan_on = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let p = plan_on.clone();
        let no_solution = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ns = no_solution.clone();
        let rows = Arc::new(Mutex::new(None::<Value>));
        let fixed = rows.clone();
        let bridge = EosDeviceBridge::new(ctx.clone(), io.clone() as Arc<dyn ActuatorIo>)
            .with_read_only(|| false)
            .with_appliance_cycles_store(store.clone())
            .with_solution_source(move |_| {
                if ns.load(Ordering::SeqCst) {
                    return None;
                }
                if let Some(r) = fixed.lock().unwrap().clone() {
                    return Some(json!({"rows": r}));
                }
                // Ganzer Zeitraum im Fenster (oder ganz außerhalb): die Lösung will das Gerät AN (AUS).
                let now = c.now_ms();
                let w = if p.load(Ordering::SeqCst) { 1200 } else { 0 };
                let row = |k: i64| json!({"ts_utc": dvhub_optimizer::jsv::iso(now - 15 * MIN + k * 15 * MIN), "appliances": {"appl_dish_running": w}});
                Some(json!({"rows": [row(0), row(1), row(2)]}))
            });
        bridge.set_eos_appliance_id_map(&json!({"appl_dish": "plug"}));
        Self { ctx, plan_on, no_solution, rows, clock, io, output, last_seen, store, bridge }
    }

    /// Takte alle 30 s über `secs` Sekunden; Wanduhr und monotone Uhr laufen mit.
    async fn takte(&self, from_s: i64, secs: i64) {
        for s in (from_s..from_s + secs).step_by(30) {
            self.clock.advance(NOW_MS + s * 1000 - self.clock.now_ms());
            self.bridge.tick().await;
        }
    }

    fn started(&self) -> Value {
        self.store.lock().unwrap().clone().and_then(|v| v.get(RUN_STARTED_STORE_KEY).cloned()).unwrap_or(Value::Null)
    }
}

/// Shelly meldet nach dem „an“ weiter AUS: alle 60 s erneut, und der Lauf beginnt erst, wenn das Gerät läuft.
#[tokio::test]
async fn verlorenes_an_wird_wiederholt() {
    let b = Bench::new(shelly(), "verloren");
    b.takte(0, 300).await;
    let n = b.io.switched.lock().unwrap().clone();
    assert!(n.iter().all(|on| *on), "nur AN: {n:?}");
    assert_eq!(n.len(), 5, "0, 60, 120, 180, 240 s: {n:?}");
    assert!(b.started().get("appl_dish").is_none_or(|v| v == 0), "Gerät aus → kein Lauf begonnen: {}", b.started());
    // Jetzt läuft es (z. B. der letzte Befehl kam an): der Lauf beginnt beim nächsten Takt, weitere Befehle bleiben aus.
    *b.output.lock().unwrap() = Some(true);
    b.takte(300, 600).await;
    assert_eq!(b.io.switched.lock().unwrap().len(), 5, "bestätigt: kein weiterer Befehl");
    assert_eq!(b.started(), json!({"appl_dish": (NOW_MS + 300_000) / 1000}));
}

/// Shelly bestätigt sofort: kein weiterer Befehl.
#[tokio::test]
async fn bestaetigtes_an_wird_nicht_wiederholt() {
    let b = Bench::new(shelly(), "bestaetigt");
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 600).await;
    assert_eq!(b.io.switched.lock().unwrap().len(), 1);
    assert_eq!(b.started(), json!({"appl_dish": NOW_MS / 1000}));
}

/// MQTT ohne Rückmeldung: verloren und von Hand lassen sich nicht unterscheiden → einmal senden wie Node.
#[tokio::test]
async fn mqtt_sendet_nur_einmal() {
    let b = Bench::new(mqtt(), "mqtt");
    b.takte(0, 300).await;
    let sent = b.io.sent.lock().unwrap().clone();
    assert_eq!(sent, vec![("spueler/set".to_string(), "ON".to_string())]);
    assert_eq!(b.started(), json!({"appl_dish": NOW_MS / 1000}));
}

/// SH-1: Shelly bestätigt das „an“, dann schaltet jemand ihn von Hand aus. Bis zum Fensterende schaltet DVhub ihn
/// nicht wieder ein und meldet den Eingriff; im nächsten Fenster wieder normal.
#[tokio::test]
async fn hand_aus_gilt_bis_fensterende() {
    let b = Bench::new(shelly(), "hand");
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true]);
    *b.output.lock().unwrap() = Some(false);
    b.takte(60, 600).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true], "kein erneutes Einschalten nach Eingriff von Hand");
    let ev: Vec<Value> = b.ctx.events.recent(500).into_iter().filter(|e| e.event == "device_manual_override").map(|e| e.details).collect();
    assert_eq!(ev.len(), 1, "einmal gemeldet: {ev:?}");
    assert_eq!((ev[0]["id"].clone(), ev[0]["measuredOn"].clone()), (json!("plug"), json!(false)), "{ev:?}");
    assert!(ev[0]["at"].as_i64().is_some(), "{ev:?}");
    assert_eq!(b.started(), json!({"appl_dish": 0}), "Lauf durch den Eingriff beendet");
    // Fensterende: DVhub will AUS (Gerät ist schon aus), dann ein neues Fenster: wieder normal AN.
    b.plan_on.store(false, Ordering::SeqCst);
    b.takte(660, 30).await;
    b.plan_on.store(true, Ordering::SeqCst);
    b.takte(690, 30).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true, false, true], "neues Fenster schaltet wieder");
}

/// Not-Halt: auch die Wiederholung bleibt aus.
#[tokio::test]
async fn im_not_halt_keine_wiederholung() {
    let b = Bench::new(shelly(), "halt");
    b.takte(0, 30).await;
    let n = b.io.switched.lock().unwrap().len();
    b.ctx.state.writer(dvhub_core::Slice::Ctrl).unwrap().set(json!({"discretionaryWritesPaused": true}));
    b.takte(30, 300).await;
    assert_eq!(b.io.switched.lock().unwrap().len(), n);
}

/// Codex P2 (16.12.): Shelly meldet nach dem „an“ AUS und fällt dann aus: der zuletzt gemessene Zustand (aus) gilt
/// weiter, kein erfundener Laufbeginn.
#[tokio::test]
async fn rueckmeldung_faellt_aus_kein_laufbeginn() {
    let b = Bench::new(shelly(), "ausfall");
    b.takte(0, 30).await;
    *b.output.lock().unwrap() = None;
    b.takte(30, 120).await;
    assert!(b.started().get("appl_dish").is_none_or(|v| v == 0), "kein Lauf ohne Messung: {}", b.started());
}

/// Codex P2 (16.12.): die Wiederholung misst monoton. Springt die Wanduhr zurück, kommt sie trotzdem nach 60 s.
#[tokio::test]
async fn wanduhr_springt_zurueck_wiederholung_bleibt() {
    let b = Bench::new(shelly(), "uhr");
    b.takte(0, 30).await;
    // Wanduhr 1 h zurück (NTP); monoton vergehen 60 s.
    b.clock.advance(-3_600_000);
    b.clock.advance(60_000);
    b.bridge.tick().await;
    assert_eq!(b.io.switched.lock().unwrap().len(), 2, "Wiederholung nach 60 s monoton");
}

/// Codex dev/1.1 P2: Der Befehl scheitert, der Shelly meldet aber gültig AUS. Der Lauf endet trotzdem (die Messung zählt
/// unabhängig vom Befehl).
#[tokio::test]
async fn messung_zaehlt_auch_wenn_der_befehl_scheitert() {
    let b = Bench::new(shelly(), "fehl");
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    assert_eq!(b.started(), json!({"appl_dish": NOW_MS / 1000}));
    b.io.fail.store(true, Ordering::SeqCst);
    b.plan_on.store(false, Ordering::SeqCst);
    *b.output.lock().unwrap() = Some(false);
    b.takte(60, 60).await;
    assert_eq!(b.started(), json!({"appl_dish": 0}), "gemessen aus → Lauf beendet");
}

/// Codex dev/1.1 P2: Ein laufender Shelly wird unter derselben ID durch einen anderen ersetzt, der noch nichts meldet;
/// DVhub will AUS. Die alte Messung (an) darf den neuen nicht als laufend zählen.
#[tokio::test]
async fn ersatzgeraet_erbt_keine_messung() {
    let b = Bench::new(shelly(), "ersatz");
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    let mut neu = shelly();
    neu["endpoint"]["shellyDeviceId"] = json!("plug-neu");
    let mut lc = (*b.ctx.config.current()).clone();
    lc.raw_config = json!({"devices": [neu]});
    lc.effective_config = lc.raw_config.clone();
    b.ctx.config.publish(lc);
    b.plan_on.store(false, Ordering::SeqCst);
    b.takte(60, 90).await;
    assert!(b.started().get("appl_dish").is_none_or(|v| v == 0), "Ersatz ohne Messung läuft nicht: {}", b.started());
}

fn manuell(b: &Bench) -> usize {
    b.ctx.events.recent(500).into_iter().filter(|e| e.event == "device_manual_override").count()
}

/// Codex P1: AUS war bestätigt, das „an“ kommt am Gerät an, die Antwort aber nicht (Fehler). Will der Plan danach
/// wieder AUS, ist das kein Eingriff von Hand: AUS geht hinaus.
#[tokio::test]
async fn gescheitertes_an_hebt_die_bestaetigung_auf() {
    let b = Bench::new(shelly(), "zweideutig");
    b.plan_on.store(false, Ordering::SeqCst);
    b.takte(0, 60).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![false]);
    b.plan_on.store(true, Ordering::SeqCst);
    b.io.fail.store(true, Ordering::SeqCst);
    *b.output.lock().unwrap() = Some(true);
    b.takte(60, 30).await;
    b.io.fail.store(false, Ordering::SeqCst);
    b.plan_on.store(false, Ordering::SeqCst);
    b.takte(90, 60).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![false, false], "AUS nach zweideutigem AN nicht gesendet");
    assert_eq!(manuell(&b), 0);
}

/// Codex P1: Jemand schaltet ein Gerät ein, das DVhub aus haben will. DVhub schaltet es wie Node nicht wieder aus,
/// setzt aber keinen Merker: das nächste Fenster schaltet normal an und an seinem Ende wieder aus.
#[tokio::test]
async fn hand_an_ausserhalb_des_fensters_sperrt_nichts() {
    let b = Bench::new(shelly(), "handan");
    b.plan_on.store(false, Ordering::SeqCst);
    b.takte(0, 60).await;
    *b.output.lock().unwrap() = Some(true);
    b.takte(60, 300).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![false], "von Hand an: nicht wieder ausgeschaltet");
    assert_eq!(manuell(&b), 0, "kein Merker für AUS");
    *b.output.lock().unwrap() = Some(false);
    b.plan_on.store(true, Ordering::SeqCst);
    b.takte(360, 30).await;
    *b.output.lock().unwrap() = Some(true);
    b.takte(390, 30).await;
    b.plan_on.store(false, Ordering::SeqCst);
    b.takte(420, 30).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![false, true, false], "Fenster an, Fensterende aus");
}

/// Codex P2: Die Rückmeldung nach dem Schalten scheitert, der Geräte-Dienst hält den alten Stand (`lastSeen` vor dem
/// Befehl). Das ist keine Bestätigung: meldet das Gerät später AUS, ist das ein verlorener Befehl (Wiederholung),
/// kein Eingriff von Hand.
#[tokio::test]
async fn alte_rueckmeldung_bestaetigt_nicht() {
    let b = Bench::new(shelly(), "frisch");
    *b.last_seen.lock().unwrap() = Some(NOW_MS - 600_000);
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    *b.output.lock().unwrap() = Some(false);
    *b.last_seen.lock().unwrap() = Some(NOW_MS + 60_000);
    b.takte(60, 90).await;
    assert_eq!(manuell(&b), 0, "alte Rückmeldung als Bestätigung gezählt");
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true, true, true], "verlorenes AN nicht bei 60 und 120 s wiederholt");
}

/// Codex P2: Speichern eines Geräts löst `tick_force` aus (leert die Befehlsmerker). Hat jemand den Shelly vorher von
/// Hand ausgeschaltet, schaltet auch der erzwungene Takt ihn nicht wieder ein.
#[tokio::test]
async fn erzwungener_takt_uebergeht_hand_aus_nicht() {
    let b = Bench::new(shelly(), "zwang");
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    *b.output.lock().unwrap() = Some(false);
    b.clock.advance(5_000);
    b.bridge.tick_force().await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true], "erzwungener Takt schaltet wieder ein");
    assert_eq!(manuell(&b), 1);
}

/// Codex P2: Das „an“ scheitert an der Antwort, kam aber an, und der Geräte-Dienst meldet frisch AN. Das gilt als
/// bestätigt: schaltet jemand danach aus, ist das ein Eingriff von Hand.
#[tokio::test]
async fn frische_messung_bestaetigt_auch_nach_fehler() {
    let b = Bench::new(shelly(), "fehlerbest");
    *b.last_seen.lock().unwrap() = Some(NOW_MS);
    b.io.fail.store(true, Ordering::SeqCst);
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 30).await;
    b.io.fail.store(false, Ordering::SeqCst);
    *b.output.lock().unwrap() = Some(false);
    *b.last_seen.lock().unwrap() = Some(NOW_MS + 30_000);
    b.takte(30, 120).await;
    assert!(b.io.switched.lock().unwrap().is_empty(), "nach Eingriff von Hand wieder eingeschaltet: {:?}", b.io.switched.lock().unwrap());
    assert_eq!(manuell(&b), 1);
}

/// Codex P2: Die Wanduhr springt nach dem Senden zurück (`lastSeen` kleiner als zur Sendezeit). Eine neue Rückmeldung
/// bestätigt trotzdem; ein Ausschalten von Hand danach gilt.
#[tokio::test]
async fn wanduhr_zurueck_bestaetigung_bleibt() {
    let b = Bench::new(shelly(), "uhrbest");
    // Rückmeldung nach dem Schalten gescheitert: der Dienst hält den Stand von vor dem Befehl.
    *b.last_seen.lock().unwrap() = Some(NOW_MS - 1000);
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 30).await;
    // Wanduhr eine Stunde zurück, dann eine echte neue Rückmeldung (AN), danach von Hand AUS.
    *b.last_seen.lock().unwrap() = Some(NOW_MS - 3_590_000);
    b.takte(30, 30).await;
    *b.output.lock().unwrap() = Some(false);
    *b.last_seen.lock().unwrap() = Some(NOW_MS - 3_560_000);
    b.takte(60, 120).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true], "nach Eingriff von Hand wieder eingeschaltet");
    assert_eq!(manuell(&b), 1);
}

/// Codex P1: Das erste „an“ scheitert an der Antwort, kam aber an; die bestätigende Rückmeldung kommt erst zwischen
/// zwei Takten. Das gilt als bestätigt: kein erneutes Senden, und ein Ausschalten von Hand danach gilt.
#[tokio::test]
async fn bestaetigung_zwischen_den_takten_nach_fehler() {
    let b = Bench::new(shelly(), "zwischen");
    *b.last_seen.lock().unwrap() = Some(NOW_MS);
    *b.io.seen.lock().unwrap() = None;
    b.io.fail.store(true, Ordering::SeqCst);
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 30).await;
    *b.last_seen.lock().unwrap() = Some(NOW_MS + 15_000);
    b.takte(30, 30).await;
    *b.output.lock().unwrap() = Some(false);
    *b.last_seen.lock().unwrap() = Some(NOW_MS + 45_000);
    b.takte(60, 120).await;
    assert!(b.io.switched.lock().unwrap().is_empty(), "erneut gesendet: {:?}", b.io.switched.lock().unwrap());
    assert_eq!(manuell(&b), 1);
}

/// Codex P1: Von Hand außerhalb des Fensters eingeschaltet und länger als die Laufdauer (2 h) angelassen. Das nächste
/// Fenster gehört wieder DVhub: an seinem Ende geht AUS hinaus.
#[tokio::test]
async fn langer_lauf_von_hand_sperrt_spaetere_fenster_nicht() {
    let b = Bench::new(shelly(), "langhand");
    b.plan_on.store(false, Ordering::SeqCst);
    b.takte(0, 60).await;
    *b.output.lock().unwrap() = Some(true);
    b.takte(60, 3 * 3600).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![false], "von Hand an: zwischen den Fenstern nicht ausgeschaltet");
    let t = 60 + 3 * 3600;
    b.plan_on.store(true, Ordering::SeqCst);
    b.takte(t, 60).await;
    b.plan_on.store(false, Ordering::SeqCst);
    b.takte(t + 60, 30).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![false, true, false], "Fenster gehört nicht wieder DVhub");
}

/// Codex P1: Bestätigt, dann leert `tick_force` die Merker, dann fällt die Rückmeldung kurz aus. Das bestätigte „an“
/// geht nicht erneut hinaus, und ein Ausschalten von Hand danach gilt.
#[tokio::test]
async fn bestaetigt_ohne_rueckmeldung_nicht_neu_senden() {
    let b = Bench::new(shelly(), "ohnerueck");
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    b.clock.advance(5_000);
    b.bridge.tick_force().await;
    *b.output.lock().unwrap() = None;
    b.takte(90, 60).await;
    *b.output.lock().unwrap() = Some(false);
    b.takte(150, 120).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true], "ohne Rückmeldung erneut gesendet");
    assert_eq!(manuell(&b), 1);
}

/// Codex P2: Ein Lauf läuft, die Lösung fällt aus (DVhub schaltet aus, bestätigt), dann schaltet jemand von Hand ein und
/// lässt es länger als die Laufdauer an. Kommt die Lösung zurück, gehört das nächste Fenster wieder DVhub.
#[tokio::test]
async fn hand_an_nach_lösungsausfall_erbt_keinen_lauf() {
    let b = Bench::new(shelly(), "loesungweg");
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    assert_eq!(b.started(), json!({"appl_dish": NOW_MS / 1000}));
    b.no_solution.store(true, Ordering::SeqCst);
    b.takte(60, 30).await;
    *b.output.lock().unwrap() = Some(false);
    b.takte(90, 60).await;
    *b.output.lock().unwrap() = Some(true);
    b.takte(150, 3 * 3600).await;
    let t = 150 + 3 * 3600;
    b.no_solution.store(false, Ordering::SeqCst);
    b.plan_on.store(false, Ordering::SeqCst);
    b.takte(t, 60).await;
    b.plan_on.store(true, Ordering::SeqCst);
    b.takte(t + 60, 60).await;
    b.plan_on.store(false, Ordering::SeqCst);
    b.takte(t + 120, 30).await;
    let n = b.io.switched.lock().unwrap().clone();
    assert_eq!(n.last(), Some(&false), "Fensterende schaltet nicht aus: {n:?}");
    assert!(n.len() >= 4, "Fenster gehört nicht wieder DVhub: {n:?}");
    // Codex P2: der unterbrochene Lauf (90 s) zählt nicht als ganzer Lauf.
    let store = b.store.lock().unwrap().clone().unwrap_or(Value::Null);
    let cycles = store.get("appl_dish").and_then(Value::as_u64).unwrap_or(0);
    assert!(cycles <= 1, "{store}");
    assert_eq!(cycles, 0, "unterbrochener Lauf als ganzer gezählt: {store}");
}

/// Codex P2: Lauf unterbrochen (Lösung weg, gemessen AUS), dann setzt DVhub ihn fort und das Gerät läuft wieder. Scheitert
/// danach ein AUS und das Gerät läuft weiter, läuft auch der Lauf weiter (die Unterbrechung ist vorbei).
#[tokio::test]
async fn fortgesetzter_lauf_vergisst_die_unterbrechung() {
    let b = Bench::new(shelly(), "fortsetzen");
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    b.no_solution.store(true, Ordering::SeqCst);
    b.takte(60, 30).await;
    *b.output.lock().unwrap() = Some(false);
    b.takte(90, 30).await;
    b.no_solution.store(false, Ordering::SeqCst);
    *b.output.lock().unwrap() = Some(true);
    b.takte(120, 60).await;
    b.plan_on.store(false, Ordering::SeqCst);
    b.io.fail.store(true, Ordering::SeqCst);
    b.takte(180, 30).await;
    assert_eq!(b.started(), json!({"appl_dish": NOW_MS / 1000}), "Lauf durch gescheitertes AUS beendet");
}

/// Codex P2: Nach einem Eingriff von Hand sind die Schreibbefehle über die Lücke bis zum nächsten Fenster pausiert. Der
/// Eingriff gilt nur bis zum Ende seines Fensters: im nächsten Fenster schaltet DVhub wieder ein.
#[tokio::test]
async fn hand_aus_endet_auch_ueber_eine_pause() {
    let b = Bench::new(shelly(), "pause");
    // Fenster 1 [0, 15 min), Lücke [15, 30 min), Fenster 2 [30, 45 min).
    let row = |k: i64, w: i64| json!({"ts_utc": dvhub_optimizer::jsv::iso(NOW_MS + k * 15 * MIN), "appliances": {"appl_dish_running": w}});
    *b.rows.lock().unwrap() = Some(json!([row(0, 1200), row(1, 0), row(2, 1200), row(3, 0)]));
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    *b.output.lock().unwrap() = Some(false);
    b.takte(60, 60).await;
    assert_eq!(manuell(&b), 1);
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true]);
    // Pause über die ganze Lücke, Ende erst im zweiten Fenster.
    let w = b.ctx.state.writer(dvhub_core::Slice::Ctrl).unwrap();
    w.set(json!({"discretionaryWritesPaused": true}));
    b.takte(120, 31 * 60 - 120).await;
    w.set(json!({"discretionaryWritesPaused": false}));
    b.takte(31 * 60, 60).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true, true], "zweites Fenster nach der Pause schaltet nicht ein");
}

/// Codex P2: Nach dem Eingriff von Hand schaltet jemand kurz wieder ein und erneut aus, dann läuft eine Pause über die
/// Lücke. Die Zwischenmessung bestätigt den alten Befehl nicht neu: das zweite Fenster läuft normal.
#[tokio::test]
async fn zwischenmessung_im_eingriff_bestaetigt_nicht() {
    let b = Bench::new(shelly(), "zwischenmess");
    let row = |k: i64, w: i64| json!({"ts_utc": dvhub_optimizer::jsv::iso(NOW_MS + k * 15 * MIN), "appliances": {"appl_dish_running": w}});
    *b.rows.lock().unwrap() = Some(json!([row(0, 1200), row(1, 0), row(2, 1200), row(3, 0)]));
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    *b.output.lock().unwrap() = Some(false);
    b.takte(60, 60).await;
    *b.output.lock().unwrap() = Some(true);
    b.takte(120, 60).await;
    *b.output.lock().unwrap() = Some(false);
    b.takte(180, 60).await;
    let w = b.ctx.state.writer(dvhub_core::Slice::Ctrl).unwrap();
    w.set(json!({"discretionaryWritesPaused": true}));
    b.takte(240, 31 * 60 - 240).await;
    w.set(json!({"discretionaryWritesPaused": false}));
    b.takte(31 * 60, 60).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true, true], "zweites Fenster unterdrückt");
    assert_eq!(manuell(&b), 1, "nur ein Eingriff von Hand");
}

/// Codex dev/1.1 (P2): Das Gerät bestätigt AN im ersten Fenster, dann sind die Schreibbefehle über die Lücke bis ins
/// zweite Fenster pausiert, und das Gerät ist inzwischen aus. Die Bestätigung gehörte zum ersten Fenster: das erste AUS
/// nach der Pause ist kein Eingriff von Hand fürs zweite Fenster, DVhub schaltet dort wieder ein.
#[tokio::test]
async fn bestaetigung_gilt_nur_im_eigenen_fenster() {
    let b = Bench::new(shelly(), "fensterbestaetigung");
    let row = |k: i64, w: i64| json!({"ts_utc": dvhub_optimizer::jsv::iso(NOW_MS + k * 15 * MIN), "appliances": {"appl_dish_running": w}});
    *b.rows.lock().unwrap() = Some(json!([row(0, 1200), row(1, 0), row(2, 1200), row(3, 0)]));
    *b.output.lock().unwrap() = Some(true);
    b.takte(0, 60).await;
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true]);
    let w = b.ctx.state.writer(dvhub_core::Slice::Ctrl).unwrap();
    w.set(json!({"discretionaryWritesPaused": true}));
    b.takte(60, 20 * 60).await;
    *b.output.lock().unwrap() = Some(false);
    b.takte(21 * 60, 10 * 60).await;
    w.set(json!({"discretionaryWritesPaused": false}));
    b.takte(31 * 60, 60).await;
    assert_eq!(manuell(&b), 0, "AUS nach der Pause als Eingriff von Hand gewertet");
    assert_eq!(*b.io.switched.lock().unwrap(), vec![true, true], "zweites Fenster schaltet nicht ein");
}

/// Codex dev/1.1 Runde 2 (P1): Ein mitten im Slot begonnener Lauf läuft über das Fensterende hinaus (A-P09-45). Das ist
/// derselbe Lauf, kein neues Fenster: das AN geht nicht erneut hinaus (MQTT ohne Rückmeldung).
#[tokio::test]
async fn lauf_ueber_das_fensterende_sendet_kein_zweites_an() {
    let mut d = mqtt();
    d["plan"] = json!({"energyWh": 900, "durationH": 1});
    let b = Bench::new(d, "ueberlauf");
    // Fenster [0, 60 min), Lauf ab 5 min, Laufzeit 1 h: AN bis 65 min.
    let row = |k: i64, w: i64| json!({"ts_utc": dvhub_optimizer::jsv::iso(NOW_MS + k * 15 * MIN), "appliances": {"appl_dish_running": w}});
    *b.rows.lock().unwrap() = Some(json!([row(0, 1200), row(1, 1200), row(2, 1200), row(3, 1200), row(4, 0), row(5, 0), row(6, 0)]));
    let mut on = Vec::new();
    for s in (5 * 60..80 * 60).step_by(30) {
        b.clock.advance(NOW_MS + s * 1000 - b.clock.now_ms());
        on.push((s / 60, b.bridge.tick().await["status"][0]["on"] == json!(true)));
    }
    assert!(on.iter().all(|(m, o)| *o == (*m < 65)), "Lauf über das Fensterende bis 65 min: {on:?}");
    let sent: Vec<String> = b.io.sent.lock().unwrap().iter().map(|(_, p)| p.clone()).collect();
    assert_eq!(sent, vec!["ON".to_string(), "OFF".to_string()], "ein AN, ein AUS");
}

/// Codex dev/1.1 Runde 3 (P1): Wie oben, aber die neue Lösung bei 60 min ersetzt das Fenster durch [60, 75) für den Rest
/// des Laufs. Ein anschließendes Fenster ist keine Lücke: derselbe Lauf, kein zweites AN.
#[tokio::test]
async fn neu_geplantes_anschlussfenster_sendet_kein_zweites_an() {
    let mut d = mqtt();
    d["plan"] = json!({"energyWh": 900, "durationH": 1});
    let b = Bench::new(d, "anschluss");
    let row = |k: i64, w: i64| json!({"ts_utc": dvhub_optimizer::jsv::iso(NOW_MS + k * 15 * MIN), "appliances": {"appl_dish_running": w}});
    *b.rows.lock().unwrap() = Some(json!([row(0, 1200), row(1, 1200), row(2, 1200), row(3, 1200), row(4, 0), row(5, 0), row(6, 0)]));
    let mut on = Vec::new();
    for s in (5 * 60..80 * 60).step_by(30) {
        if s == 60 * 60 {
            *b.rows.lock().unwrap() = Some(json!([row(4, 1200), row(5, 0), row(6, 0)]));
        }
        b.clock.advance(NOW_MS + s * 1000 - b.clock.now_ms());
        on.push((s / 60, b.bridge.tick().await["status"][0]["on"] == json!(true)));
    }
    assert!(on.iter().all(|(m, o)| *o == (*m < 65)), "Lauf bis 65 min: {on:?}");
    let sent: Vec<String> = b.io.sent.lock().unwrap().iter().map(|(_, p)| p.clone()).collect();
    assert_eq!(sent, vec!["ON".to_string(), "OFF".to_string()], "ein AN, ein AUS");
}

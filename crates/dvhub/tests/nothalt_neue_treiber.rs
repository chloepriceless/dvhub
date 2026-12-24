//! Not-Halt mit den drei neuen Akku-Treibern FoxESS H1, LG ESS (HTTPS) und SMA Speedwire: echter Regeltakt und echter
//! Akku-Rahmen, das Gerät steht im Speicher. Geprüft wird je Hersteller, was die Zusammenführung 1.1.1 zusichert:
//! gescheiterte Rücknahme höchstens fünfmal wiederholt und als offen angezeigt; was das Gerät nicht belegt, bleibt offen; und
//! nach dem Not-Halt geht nur noch die Rücknahme hinaus.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_actuators::battery_core::Lv;
use dvhub_actuators::host::{BatteryActuatorHost, HostEnv};
use dvhub_actuators::js::{JsError, JsResult};
use dvhub_core::bus::{Command, CommandOrigin};
use dvhub_core::service::Supervisor;
use dvhub_core::{Ctx, FakeClock, Slice};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const NOON: i64 = 1_796_727_600_000;
const FOX: &str = "foxess-h1";
const LG: &str = "lg-ess-home-http";
const SMA: &str = "sma-speedwire";
const ALLE: [&str; 3] = [FOX, LG, SMA];

type LgStand = (bool, u8, bool);
/// Einstellungen des LG-Kunden vor DVhub.
const LG_KUNDE: LgStand = (true, 20, false);

struct Geraet {
    name: &'static str,
    ctx: Ctx,
    t0: Instant,
    regs: Mutex<BTreeMap<u32, u16>>,
    lg: Mutex<LgStand>,
    /// Was am Gerät ankam oder ankommen sollte, in lesbarer Form.
    writes: Mutex<Vec<String>>,
    /// Vom Tor im Not-Halt abgewiesen.
    gesperrt: Mutex<Vec<String>>,
    /// Verbindung weg: Lesen und Schreiben scheitern.
    weg: AtomicBool,
    /// Das Gerät nimmt Befehle an, setzt sie aber nicht um.
    ignoriert: AtomicBool,
    /// Unter der Adresse antwortet jetzt ein anderes Gerät (LG).
    getauscht: AtomicBool,
    /// Der Betreiber hat die Steuerung ausgeschaltet.
    aus: AtomicBool,
    /// Dauer jedes Transfers in ms.
    dauer: AtomicU64,
    dir: std::path::PathBuf,
}

impl Geraet {
    async fn transfer(&self) -> JsResult<()> {
        tokio::time::sleep(Duration::from_millis(self.dauer.load(SeqCst))).await;
        if self.weg.load(SeqCst) { Err(JsError::new("ETIMEDOUT")) } else { Ok(()) }
    }
    /// Wie das Tor: im Not-Halt nur, was zu einer zugelassenen Rücknahme gehört.
    fn tor(&self, w: &str, run_in_halt: bool) -> Option<Value> {
        if self.halted() && !run_in_halt {
            self.gesperrt.lock().unwrap().push(w.into());
            return Some(json!({"outcome": "blocked_nothalt", "detail": "not_halt", "opId": "t"}));
        }
        self.writes.lock().unwrap().push(w.into());
        None
    }
    fn lg_device(&self) -> Value {
        json!({"endpoint": "127.0.0.1:443", "cert": if self.getauscht.load(SeqCst) { "bb" } else { "aa" }})
    }
}

#[async_trait]
impl HostEnv for Geraet {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        let an = json!({"controlEnabled": !self.aus.load(SeqCst), "alleinigerSteuerer": true});
        json!({"manufacturer": self.name, "victron": {"host": "127.0.0.1", "port": 1, "unitId": 3, "timeoutMs": 1000},
            "foxess": an, "lgEss": an, "sma": an,
            "optimizer": {"maxChargeW": 8000, "maxDischargeW": 8000, "hardFloorSocPct": 10},
            "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": self.name, "batteryActuator": {"maxPowerW": 10000}}}})
        .into()
    }
    fn now(&self) -> f64 {
        NOON as f64 + self.mono_now()
    }
    fn mono_now(&self) -> f64 {
        self.t0.elapsed().as_millis() as f64
    }
    fn halted(&self) -> bool {
        self.ctx.ports.ctrl_view.get().get("discretionaryWritesPaused") == Some(json!(true))
    }
    fn paused_at(&self) -> f64 {
        self.ctx.ports.ctrl_view.get().get("pausedAt").and_then(|v| v.as_f64()).unwrap_or(0.0)
    }
    fn telemetry(&self, _m: Option<f64>) -> Value {
        json!({"gridImportW": 1500, "batteryW": 0, "pvW": 0, "loadW": 1500, "socPct": 60, "gridAt": self.now(), "batteryAt": self.now()})
    }
    fn feed_in_blocked(&self) -> bool {
        false
    }
    fn charge_blocked(&self) -> bool {
        false
    }
    fn push_log(&self, _e: &str, _d: Value, _l: Lv) {}
    fn state_path_for(&self, name: &str) -> Option<std::path::PathBuf> {
        Some(self.dir.join(format!("battery_actuator_{name}.json")))
    }
    async fn read(&self, _fc: u8, a: u32, c: u32, _u: Option<u16>) -> JsResult<Vec<u16>> {
        self.transfer().await?;
        let m = self.regs.lock().unwrap();
        (0..c).map(|i| m.get(&(a + i)).copied().ok_or_else(|| JsError::new("modbus exception 2"))).collect()
    }
    async fn gate_submit(&self, op: Value, h: bool) -> JsResult<Value> {
        let a = &op["legacy"]["args"][0];
        let adr = a["address"].as_u64().unwrap() as u32;
        let ws: Vec<u16> = match a.get("values") {
            Some(Value::Array(v)) => v.iter().map(|x| x.as_u64().unwrap() as u16).collect(),
            _ => vec![a["value"].as_u64().unwrap() as u16],
        };
        if let Some(r) = self.tor(&format!("{adr}={ws:?}"), h) {
            return Ok(r);
        }
        if let Err(e) = self.transfer().await {
            return Ok(json!({"outcome": "error", "error": e.message, "delivery": "unknown"}));
        }
        // SMA: die Steuerregister sind nur schreibbar, sie erscheinen nie im lesbaren Bild.
        if self.name != SMA && !self.ignoriert.load(SeqCst) {
            for (i, w) in ws.iter().enumerate() {
                self.regs.lock().unwrap().insert(adr + i as u32, *w);
            }
        }
        Ok(json!({"outcome": "ok", "result": null, "delivery": "acked"}))
    }
    async fn lgess_read(&self, what: &str) -> JsResult<Value> {
        self.transfer().await?;
        let (m, s, a) = *self.lg.lock().unwrap();
        Ok(match what {
            "batt" => json!({"backupMode": m, "backupSoc": s, "autoCharge": a, "device": self.lg_device()}),
            _ => json!({"pmsVersion": "10.05.7433", "firmwarePatch": 7433, "device": self.lg_device()}),
        })
    }
    async fn lgess_write(&self, op: Value, st: LgStand, h: bool) -> JsResult<Value> {
        if op["x-lgessDevice"] != self.lg_device() {
            let e = json!({"code": dvhub_actuators::host::OTHER_DEVICE, "message": "anderes Gerät"});
            return Ok(json!({"outcome": "error", "error": e, "delivery": "notSent"}));
        }
        if let Some(r) = self.tor(&format!("{st:?}"), h) {
            return Ok(r);
        }
        if let Err(e) = self.transfer().await {
            return Ok(json!({"outcome": "error", "error": e.message, "delivery": "unknown"}));
        }
        if !self.ignoriert.load(SeqCst) {
            *self.lg.lock().unwrap() = st;
        }
        Ok(json!({"outcome": "ok", "result": null, "delivery": "acked"}))
    }
}

struct Anlage {
    ctx: Ctx,
    dev: Arc<Geraet>,
    host: Arc<BatteryActuatorHost>,
    sup: Supervisor,
}

/// Der eine Befehl, der im Not-Halt noch hinausgehen darf.
fn ruecknahme(name: &str) -> String {
    match name {
        FOX => "44000=[0]".into(),
        SMA => "40151=[0, 803]".into(),
        _ => format!("{LG_KUNDE:?}"),
    }
}

fn u32_regs(m: &mut BTreeMap<u32, u16>, a: u32, v: u32) {
    m.insert(a, (v >> 16) as u16);
    m.insert(a + 1, v as u16);
}

async fn start(name: &'static str, test: &str) -> Anlage {
    start_mit(name, test, json!({})).await
}

/// `cfg`: Einstellungen von DVhub außer denen des Akkus.
async fn start_mit(name: &'static str, test: &str, cfg: Value) -> Anlage {
    let dir = std::env::temp_dir().join(format!("dvhub-neue-treiber-{}-{test}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // FoxESS: Fernsteuerung aus, Zeitlimit ab Werk, 50 Hz, keine PV. SMA: SBS 5.0, Zeitlimit 360 s, Rückfallwerte.
    let mut regs: BTreeMap<u32, u16> = [(44000, 0), (44001, 3660), (44002, 0), (31002, 0), (31005, 0), (31009, 5001)].into();
    for (a, v) in [(30051, 8007), (30053, 9359), (41193, 2507), (41195, 360)] {
        u32_regs(&mut regs, a, v);
    }
    let clock = FakeClock::new(NOON);
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    (c.raw_config, c.effective_config) = (cfg.clone(), cfg);
    let ctx = Ctx::for_tests(c, Arc::new(clock.clone()), dvhub_core::Paths::for_tests(&dir));
    let dev = Arc::new(Geraet {
        name,
        ctx: ctx.clone(),
        t0: Instant::now(),
        regs: Mutex::new(regs),
        lg: Mutex::new(LG_KUNDE),
        writes: Mutex::default(),
        gesperrt: Mutex::default(),
        weg: false.into(),
        ignoriert: false.into(),
        getauscht: false.into(),
        aus: false.into(),
        dauer: 0.into(),
        dir,
    });
    let host = Arc::new(BatteryActuatorHost::new(dev.clone() as Arc<dyn HostEnv>));
    ctx.ports.battery.install(host.clone());
    let mut sup = Supervisor::new();
    for s in dvhub_kern::services(&ctx) {
        sup.add(s);
    }
    sup.start_all(&ctx).await;
    let sd = ctx.shutdown.clone();
    tokio::spawn(async move {
        while !sd.is_triggered() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            clock.advance(100);
        }
    });
    Anlage { ctx, dev, host, sup }
}

impl Anlage {
    /// EOS will 8 kW aus dem Netz laden (LG lädt fest mit 6 kW, darunter hielte es nur).
    async fn sollwert(&self) -> Value {
        self.host.apply_setpoint_raw(self.dev.name, "gridSetpointW", 8000.0, "eos", &json!({})).await
    }
    fn w(&self) -> Vec<String> {
        self.dev.writes.lock().unwrap().clone()
    }
    fn stand(&self) -> Value {
        self.ctx.state.get(Slice::EmergencyStop)["release"].clone()
    }
    fn hinweis(&self) -> bool {
        self.ctx.state.warnings_json().to_string().contains("nicht zurückgesetzt")
    }
    /// Systemhinweis zum Not-Halt.
    fn text(&self) -> String {
        self.ctx.state.warnings_json().to_string()
    }
    async fn befehl(&self, name: &str) -> Value {
        let cmd = Command::new(name, json!({"body": {}, "actor": {}}), CommandOrigin::Internal("test"));
        self.ctx.bus.call("scheduler", cmd, Duration::from_secs(30)).await.expect("Antwort")["body"].clone()
    }
    fn nur_ruecknahme(&self) {
        let r = ruecknahme(self.dev.name);
        assert!(self.w().iter().all(|w| *w == r), "{}: etwas anderes als die Rücknahme {r}: {:?}", self.dev.name, self.w());
    }
}

/// Anlage, deren Akku DVhub gerade steuert.
async fn gesteuert(name: &'static str, test: &str) -> Anlage {
    let a = start(name, test).await;
    let r = a.sollwert().await;
    assert_eq!(r["ok"], true, "{name}: {r}");
    // SMA merkt nur vor, der Takt schreibt.
    warte(3).await;
    assert!(!a.w().is_empty() && a.host.status_value()[name]["owns"] == true, "{name}: DVhub steuert: {}", a.host.status_value());
    // LG: die Einschwingzeit des letzten Befehls ist vorbei.
    warte(25).await;
    a.dev.writes.lock().unwrap().clear();
    a
}

async fn warte(s: u64) {
    tokio::time::sleep(Duration::from_secs(s)).await;
}

/// Die Rücknahme kommt nicht am Gerät an: ein Versuch und höchstens fünf Wiederholungen, danach steht der Akku als „nicht
/// zurückgesetzt“ da. Ein erneuter Druck beginnt neu.
#[tokio::test(start_paused = true)]
async fn ruecknahme_scheitert_fuenf_wiederholungen_dann_offen() {
    for name in ALLE {
        let mut a = gesteuert(name, "scheitert").await;
        a.dev.weg.store(true, SeqCst);
        a.befehl("emergency_stop").await;
        warte(130).await;
        for _ in 0..2 {
            let s = a.stand();
            assert_eq!(
                (&s["open"], &s["devices"][0]["device"], &s["devices"][0]["state"], &s["devices"][0]["attempts"]),
                (&json!(true), &json!(name), &json!("failed"), &json!(6)),
                "{name}: {s}"
            );
            assert!(a.hinweis(), "{name}");
            assert_eq!(s["devices"][0]["outcome"], "notDelivered", "{name}: {s}");
            assert_eq!(a.w().len(), 6, "{name}: {:?}", a.w());
            a.nur_ruecknahme();
            warte(3600).await;
        }
        a.dev.weg.store(false, SeqCst);
        a.befehl("emergency_stop").await;
        assert_eq!(a.w().len(), 7, "{name}: erneuter Druck {:?}", a.w());
        a.nur_ruecknahme();
        a.sup.shutdown(&a.ctx).await;
    }
}

/// FoxESS liest zurück: angekommen heißt nachgewiesen, dann ist nichts mehr offen.
#[tokio::test(start_paused = true)]
async fn foxess_nachgewiesen_zurueckgesetzt() {
    let mut a = gesteuert(FOX, "nachweis").await;
    a.befehl("emergency_stop").await;
    assert_eq!((a.stand()["open"].clone(), a.stand()["devices"][0]["state"].clone()), (json!(false), json!("released")), "{}", a.stand());
    warte(600).await;
    assert_eq!(a.w(), [ruecknahme(FOX)]);
    a.sup.shutdown(&a.ctx).await;
}

/// LG meldet „success“, bevor das Gerät übernommen hat: offen, bis das Rücklesen die Kundenwerte zeigt.
#[tokio::test(start_paused = true)]
async fn lg_erst_nach_dem_ruecklesen_zurueckgesetzt() {
    let mut a = gesteuert(LG, "bestaetigt").await;
    let r = a.befehl("emergency_stop").await;
    let akku = &r["devices"]["batteryActuators"]["actuators"][LG];
    assert_eq!((&akku["ok"], &akku["release"]), (&json!(true), &json!("unconfirmed")), "{r}");
    assert_eq!((a.stand()["open"].clone(), a.stand()["devices"][0]["state"].clone()), (json!(true), json!("retrying")), "{}", a.stand());
    warte(40).await;
    assert_eq!((a.stand()["open"].clone(), a.stand()["devices"][0]["state"].clone()), (json!(false), json!("released")), "{}", a.stand());
    assert!(!a.hinweis());
    warte(600).await;
    assert_eq!(a.w(), [ruecknahme(LG)], "ein PUT, sonst nur gelesen");
    a.sup.shutdown(&a.ctx).await;
}

/// LG nimmt die Rückgabe an, übernimmt sie aber nie: begrenzt wiederholt, dann offen. Übernimmt es doch noch, reicht das Nachlesen.
#[tokio::test(start_paused = true)]
async fn lg_nicht_uebernommen_bleibt_offen() {
    let mut a = gesteuert(LG, "ignoriert").await;
    a.dev.ignoriert.store(true, SeqCst);
    a.befehl("emergency_stop").await;
    warte(130).await;
    let s = a.stand();
    assert_eq!((&s["open"], &s["devices"][0]["state"], &s["devices"][0]["attempts"]), (&json!(true), &json!("failed"), &json!(6)), "{s}");
    assert!(a.hinweis());
    let n = a.w().len();
    assert!((2..=6).contains(&n), "erneut gesendet, aber begrenzt: {:?}", a.w());
    warte(3600).await;
    assert_eq!(a.w().len(), n, "danach nur noch gelesen");
    a.nur_ruecknahme();
    // Das Gerät holt es nach: der nächste Druck sieht das und sendet nichts.
    *a.dev.lg.lock().unwrap() = LG_KUNDE;
    a.befehl("emergency_stop").await;
    assert_eq!((a.stand()["open"].clone(), a.w().len()), (json!(false), n), "{}", a.stand());
    a.sup.shutdown(&a.ctx).await;
}

/// LG getauscht und die Steuerung ausgeschaltet: DVhub erreicht das alte Gerät nicht mehr. Im Not-Halt ist das „nicht feststellbar“, nicht
/// „zurückgesetzt“; die Kundenwerte bleiben bis nach dem Aufheben gespeichert und dann beiseitegelegt.
#[tokio::test(start_paused = true)]
async fn lg_getauscht_und_ausgeschaltet_ist_nicht_feststellbar() {
    let mut a = gesteuert(LG, "getauscht").await;
    a.dev.getauscht.store(true, SeqCst);
    a.dev.aus.store(true, SeqCst);
    let r = a.befehl("emergency_stop").await;
    let akku = &r["devices"]["batteryActuators"]["actuators"][LG];
    assert_eq!((&akku["release"], &akku["retry"]), (&json!("unconfirmed"), &json!(false)), "{r}");
    for _ in 0..2 {
        warte(600).await;
        let s = a.stand();
        assert_eq!(
            (&s["open"], &s["devices"][0]["state"], &s["devices"][0]["outcome"]),
            (&json!(true), &json!("failed"), &json!("unknown")),
            "{s}"
        );
        assert!(!a.hinweis() && a.text().contains("nicht feststellbar"), "{}", a.text());
        assert!(datei(&a)["driverState"]["backup"].is_object(), "{}", datei(&a));
        a.befehl("emergency_stop").await;
    }
    assert!(a.w().is_empty(), "das neue Gerät bekommt nichts: {:?}", a.w());
    a.befehl("emergency_resume").await;
    warte(120).await;
    let ds = &datei(&a)["driverState"];
    assert!(ds["backup"].is_null() && ds["parked"][0].is_object(), "beiseitegelegt: {ds}");
    assert!(a.w().is_empty());
    a.sup.shutdown(&a.ctx).await;
}

/// SMA: 803 ist nicht rücklesbar. Angenommen heißt nicht bestätigt: es bleibt offen, und dasselbe noch einmal zu senden ändert
/// daran nichts. Erneuter Druck sendet einmal. Nach dem Aufheben regelt DVhub wieder von vorn, mit eigener Freigabe 802.
#[tokio::test(start_paused = true)]
async fn sma_nicht_ruecklesbar_bleibt_unbestaetigt() {
    let mut a = gesteuert(SMA, "wo").await;
    let r = a.befehl("emergency_stop").await;
    let akku = &r["devices"]["batteryActuators"]["actuators"][SMA];
    assert_eq!((&akku["ok"], &akku["release"], &akku["retry"]), (&json!(true), &json!("unconfirmed"), &json!(false)), "{r}");
    for n in [1, 2] {
        warte(600).await;
        let s = a.stand();
        assert_eq!((&s["open"], &s["devices"][0]["state"]), (&json!(true), &json!("failed")), "{s}");
        // Angenommen, aber nicht nachweisbar: etwas anderes als „kam nicht an“.
        assert_eq!(s["devices"][0]["outcome"], "accepted", "{s}");
        assert!(!a.hinweis() && a.text().contains("Abschaltbefehl angenommen, Bestätigung ist bei SMA nicht möglich"), "{}", a.text());
        assert_eq!(a.w().len(), n, "{:?}", a.w());
        a.nur_ruecknahme();
        if n == 1 {
            a.befehl("emergency_stop").await;
        }
    }
    a.befehl("emergency_resume").await;
    assert_eq!(a.stand(), json!({"open": false, "devices": []}));
    a.dev.writes.lock().unwrap().clear();
    a.sollwert().await;
    warte(120).await;
    let w = a.w();
    let ein = w.iter().position(|w| w == "40151=[0, 802]");
    assert!(ein.is_some() && w[..ein.unwrap()].iter().any(|w| w.starts_with("40149=")), "Sollwert, dann neue Freigabe: {w:?}");
    a.sup.shutdown(&a.ctx).await;
}

/// SMA ohne eigene Freigabe: nichts zurückzunehmen, nichts offen.
#[tokio::test(start_paused = true)]
async fn ohne_uebernahme_nichts_offen_und_kein_write() {
    for name in ALLE {
        let mut a = start(name, "leer").await;
        a.befehl("emergency_stop").await;
        warte(300).await;
        assert_eq!((a.stand()["open"].clone(), a.w().len()), (json!(false), 0), "{name}: {} {:?}", a.stand(), a.w());
        a.sup.shutdown(&a.ctx).await;
    }
}

/// Was auch kommt (laufender Schritt, neue Sollwerte, Takte), nach dem Druck geht nur noch die Rücknahme hinaus.
#[tokio::test(start_paused = true)]
async fn nach_dem_not_halt_schreibt_kein_treiber_etwas_anderes() {
    for name in ALLE {
        // `dauer`: der Not-Halt trifft eine laufende Übernahme an jeder Stelle, 1 = kurz nach Beginn.
        for nach_ms in [1, 450, 950, 1450, 2450, 3450, 5450, 60_000] {
            let a = start(name, &format!("nur-{nach_ms}")).await;
            a.dev.dauer.store(500, SeqCst);
            let h = a.host.clone();
            let lauf = tokio::spawn(async move { h.apply_setpoint_raw(name, "gridSetpointW", 8000.0, "eos", &json!({})).await });
            tokio::time::sleep(Duration::from_millis(nach_ms)).await;
            let vorher = a.w().len();
            let _ = tokio::join!(a.befehl("emergency_stop"), lauf);
            for i in 0..40 {
                // Kunde, EOS und Takt laufen weiter, auch mit Rücknahme-Wunsch des Plans.
                if i % 2 == 0 {
                    a.sollwert().await
                } else {
                    a.host.revoke_raw(name, "test", None).await
                };
                warte(15).await;
            }
            let danach = a.w()[vorher..].to_vec();
            let r = ruecknahme(name);
            assert!(danach.iter().all(|w| *w == r), "{name} nach {nach_ms} ms: {danach:?}");
            assert!(danach.len() <= 6, "{name} nach {nach_ms} ms: {danach:?}");
            if nach_ms == 60_000 {
                assert!(vorher > 0 && !danach.is_empty(), "{name}: gesteuert und zurückgenommen");
            }
            let mut a = a;
            a.sup.shutdown(&a.ctx).await;
        }
    }
}

/// Zweites Gerät: ein Heizstab, dessen Rücknahme einen Transfer (100 ms) braucht und das den Zeitpunkt festhält.
struct Heizstab(std::time::Instant, Mutex<Option<Duration>>);

#[async_trait]
impl dvhub_core::ports::HeaterHalt for Heizstab {
    async fn emergency_stop(&self) -> Value {
        tokio::time::sleep(Duration::from_millis(100)).await;
        *self.1.lock().unwrap() = Some(self.0.elapsed());
        json!({"ok": true})
    }
    fn status(&self) -> Option<Value> {
        Some(json!({"h1": {"powerW": 2000, "setpointW": 2000}}))
    }
}

/// Die Zustandsdatei des Akkus bleibt beim nächsten Schreiben hängen ([`datei_haengt`]).
fn platte_haengt(a: &Anlage) -> std::sync::mpsc::Sender<()> {
    datei_haengt(a.dev.dir.join(format!("battery_actuator_{}.json.tmp", a.dev.name)))
}

/// Das nächste Schreiben nach `tmp` bleibt hängen, bis `frei` kommt; auch wenn der Test scheitert, höchstens 20 s.
fn datei_haengt(tmp: std::path::PathBuf) -> std::sync::mpsc::Sender<()> {
    assert!(std::process::Command::new("mkfifo").arg(&tmp).status().unwrap().success());
    let (frei, warten) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = warten.recv_timeout(Duration::from_secs(20));
        // Erst den Namen wegnehmen, dann beide Enden öffnen (und offen lassen): Der hängende Schreiber kommt durch, findet seine
        // Datei nicht mehr und schreibt beim nächsten Versuch eine echte. Sonst könnte er die Hänge-Datei an den Platz der echten
        // umbenennen, und der Test läse ewig daraus.
        let weg = tmp.with_extension("haengt");
        std::fs::rename(&tmp, &weg).unwrap();
        std::mem::forget(std::fs::OpenOptions::new().read(true).write(true).open(&weg).unwrap());
        std::fs::remove_file(&weg).unwrap();
    });
    frei
}

/// Not-Halt bei hängender Platte: wann die Antwort kam, wann der Heizstab und wie oft der Akku zurückgenommen wurde (nach 1 s).
async fn druck_bei_haengender_platte(a: &Anlage) -> (Duration, Option<Duration>, usize) {
    let t = std::time::Instant::now();
    let h = Arc::new(Heizstab(t, Mutex::default()));
    a.ctx.ports.heater_halt.install(h.clone());
    let vorher = a.w().len();
    let (_, r) = dvhub_kern::routes::emergency_stop(&a.ctx, json!({"body": {}, "actor": {}}), CommandOrigin::Internal("test")).await;
    assert_eq!(r["ok"], true, "{r}");
    let antwort = t.elapsed();
    tokio::time::sleep(Duration::from_secs(1).saturating_sub(antwort)).await;
    let neu = a.w()[vorher..].to_vec();
    assert!(neu.iter().all(|w| *w == ruecknahme(a.dev.name)), "{}: {neu:?}", a.dev.name);
    (antwort, *h.1.lock().unwrap(), neu.len())
}

fn datei(a: &Anlage) -> Value {
    let p = a.dev.dir.join(format!("battery_actuator_{}.json", a.dev.name));
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

/// Bis die Datei der Bedingung genügt; der Hintergrundfaden versucht es nach einem Fehlschlag alle 5 s.
async fn bis_datei(a: &Anlage, was: &str, ok: impl Fn(&Value) -> bool) {
    for _ in 0..150 {
        if ok(&datei(a)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{}: {was} nicht nachgeholt: {}", a.dev.name, datei(a));
}

/// Eine hängende Speicherkarte hält keine Rücknahme auf, weder die des Akkus, dessen Zustand sie nicht annimmt, noch die eines
/// anderen Geräts. Der Zustand wird nachgeholt; die Kundenwerte des LG bleiben gespeichert, bis das Gerät sie zeigt.
/// FoxESS führt keine Zustandsdatei. Echte Zeit, zwei Arbeitsfäden wie im Programm.
async fn haengende_platte_im_not_halt(name: &'static str) {
    let mut a = start(name, "platte").await;
    assert_eq!(a.sollwert().await["ok"], true, "{name}");
    warte(3).await;
    assert!(!a.w().is_empty(), "{name}: DVhub steuert");
    let frei = platte_haengt(&a);
    let (antwort, heizstab, akku) = druck_bei_haengender_platte(&a).await;
    assert!(heizstab.is_some_and(|d| d < Duration::from_millis(600)), "{name}: Heizstab nach {heizstab:?}");
    assert_eq!(akku, 1, "{name}: Akku zurückgenommen");
    assert!(antwort < Duration::from_millis(700), "{name}: Antwort nach {antwort:?}");
    let soll = if name == LG { "retrying" } else { "failed" };
    assert_eq!(a.stand()["devices"].as_array().unwrap().iter().find(|d| d["device"] == name).unwrap()["state"], soll, "{}", a.stand());
    let sicherung = |v: &Value| v["driverState"]["backup"].is_object();
    if name == LG {
        assert!(sicherung(&datei(&a)), "Kundenwerte noch da: {}", datei(&a));
    }
    frei.send(()).unwrap();
    match name {
        SMA => bis_datei(&a, "Freigabe bleibt offen", |v| v["saved"]["enableWritten"] == true).await,
        _ => {
            bis_datei(&a, "Rückgabe wartet auf Bestätigung", |v| v["driverState"]["confirm"] == true && sicherung(v)).await;
            // Nach der Einschwingzeit zeigt das Gerät die Kundenwerte: erst jetzt ist die Sicherung erledigt.
            warte(25).await;
            a.host.tick_all().await;
            bis_datei(&a, "bestätigt", |v| !sicherung(v)).await;
        }
    }
    a.sup.shutdown(&a.ctx).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn haengende_platte_haelt_keine_ruecknahme_auf_lg() {
    haengende_platte_im_not_halt(LG).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn haengende_platte_haelt_keine_ruecknahme_auf_sma() {
    haengende_platte_im_not_halt(SMA).await;
}

/// Die Platte hängt schon in einem laufenden Schritt, der die Sperre des Akkus hält, dann kommt der Not-Halt. Bei der Übernahme ist noch
/// nichts gesendet und nichts zurückzunehmen; bei einer gewöhnlichen Rückgabe (LG) schickt der Not-Halt sie selbst.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_halt_waehrend_ein_schritt_auf_die_platte_wartet() {
    for (name, steuert) in [(LG, false), (SMA, false), (LG, true)] {
        let mut a = start(name, &format!("schritt-{steuert}")).await;
        if steuert {
            assert_eq!(a.sollwert().await["ok"], true, "{name}");
            // LG gibt frühestens nach der Einschwingzeit zurück.
            warte(25).await;
        }
        let frei = platte_haengt(&a);
        let h = a.host.clone();
        let schritt = tokio::spawn(async move {
            if steuert {
                h.revoke_raw(name, "test", None).await
            } else {
                h.apply_setpoint_raw(name, "gridSetpointW", 8000.0, "eos", &json!({})).await
            }
        });
        // SMA übernimmt erst im Takt.
        warte(2).await;
        assert_eq!(a.w().len(), usize::from(steuert), "{name}: ohne Sicherung geht nichts hinaus: {:?}", a.w());
        let (antwort, heizstab, akku) = druck_bei_haengender_platte(&a).await;
        assert!(heizstab.is_some_and(|d| d < Duration::from_millis(600)), "{name}: Heizstab nach {heizstab:?}");
        assert_eq!(akku, usize::from(steuert), "{name}");
        assert!(antwort < Duration::from_millis(700), "{name}: Antwort nach {antwort:?}");
        assert_eq!(a.stand()["open"], steuert, "{name}: {}", a.stand());
        frei.send(()).unwrap();
        schritt.await.unwrap();
        if !steuert {
            // Nichts gesendet, also steht nach dem Nachholen auch kein Besitz auf der Platte: der Neustart gibt nichts zurück.
            tokio::time::sleep(Duration::from_secs(6)).await;
            bis_datei(&a, "Übernahme verworfen", |v| v["owns"] == false && !v["driverState"]["backup"].is_object()).await;
        }
        a.sup.shutdown(&a.ctx).await;
        if !steuert {
            let neu = BatteryActuatorHost::new(a.dev.clone() as Arc<dyn HostEnv>);
            neu.tick_all().await;
            assert_ne!(neu.status_value()[name]["owns"], true, "{name}: {}", neu.status_value());
            assert!(a.w().is_empty(), "{name}: nach dem Neustart {:?}", a.w());
        }
    }
}

/// Eine Gerätegruppe, deren Rücknahme `f` ist (als EEBUS angemeldet).
struct Gruppe<F>(F);
#[async_trait]
impl<F: Fn() -> Value + Send + Sync> dvhub_core::ports::EebusPort for Gruppe<F> {
    fn limits(&self) -> dvhub_core::ports::EebusLimits {
        Default::default()
    }
    fn devices(&self) -> Vec<dvhub_core::ports::EebusDevice> {
        Vec::new()
    }
    async fn set_device_limit(&self, _ski: &str, _w: Option<f64>) -> dvhub_core::ports::PortResult<()> {
        Ok(())
    }
    fn summary(&self) -> Value {
        json!({"enabled": true})
    }
    async fn emergency_stop(&self) -> Value {
        (self.0)()
    }
}

/// Eine Gruppe blockiert ihren Arbeitsfaden, eine andere bricht ab: der Akku wird trotzdem gleich zurückgenommen, und die abgebrochene
/// steht als nicht zurückgesetzt da.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blockierende_und_abgebrochene_gruppe_halten_keine_andere_auf() {
    struct Kaputt;
    #[async_trait]
    impl dvhub_core::ports::HeaterHalt for Kaputt {
        async fn emergency_stop(&self) -> Value {
            panic!("Fehler im Heizstab-Dienst")
        }
        fn status(&self) -> Option<Value> {
            Some(json!({"h1": {"powerW": 2000}}))
        }
    }
    let mut a = start(FOX, "gruppen").await;
    assert_eq!(a.sollwert().await["ok"], true);
    a.ctx.ports.eebus.install(Arc::new(Gruppe(|| {
        std::thread::sleep(Duration::from_secs(3));
        json!({"ok": true, "released": 1})
    })));
    a.ctx.ports.heater_halt.install(Arc::new(Kaputt));
    let (antwort, akku) = druck(&a).await;
    assert_eq!(akku, 1, "Akku binnen 1 s zurückgenommen");
    assert!(antwort < Duration::from_millis(900), "Antwort nach {antwort:?}");
    warte(3).await;
    let heizstab = a.stand()["devices"].as_array().unwrap().iter().find(|d| d["kind"] == "Heizstab").cloned().unwrap_or_default();
    assert!(heizstab["state"] == "retrying" || heizstab["state"] == "failed", "{}", a.stand());
    a.sup.shutdown(&a.ctx).await;
}

/// Not-Halt: wann die Antwort kam und wie oft der Akku nach 1 s zurückgenommen war.
async fn druck(a: &Anlage) -> (Duration, usize) {
    let (t, vorher) = (std::time::Instant::now(), a.w().len());
    let (_, r) = dvhub_kern::routes::emergency_stop(&a.ctx, json!({"body": {}, "actor": {}}), CommandOrigin::Internal("test")).await;
    assert_eq!(r["ok"], true, "{r}");
    let antwort = t.elapsed();
    tokio::time::sleep(Duration::from_secs(1).saturating_sub(antwort)).await;
    (antwort, a.w().len() - vorher)
}

struct EebusUmgebung;
impl dvhub_iface::eebus::EebusEnv for EebusUmgebung {
    fn now(&self) -> dvhub_iface::eebus_limit_state::Now {
        dvhub_iface::eebus_limit_state::Now { wall: NOON as f64, mono: 0.0 }
    }
    fn cfg(&self) -> dvhub_core::SharedConfig {
        json!({}).into()
    }
    fn ctrl_get(&self, _key: &str) -> Option<Value> {
        None
    }
    fn ctrl_set(&self, _key: &str, _v: Value) {}
    fn meter(&self) -> Value {
        Value::Null
    }
    fn energy(&self) -> Value {
        json!({})
    }
    fn epex_data(&self) -> Value {
        json!([])
    }
    fn log(&self, _event: &str, _data: Value, _level: Option<&str>) {}
    fn read_only(&self) -> bool {
        false
    }
    fn set_timeout(&self, _ms: f64, _f: Box<dyn FnOnce() + Send>) -> u64 {
        0
    }
    fn clear_timeout(&self, _id: u64) {}
    fn set_interval(&self, _ms: f64, _f: Arc<dyn Fn() + Send + Sync>) -> u64 {
        0
    }
    fn clear_interval(&self, _id: u64) {}
    fn spawn(
        &self,
        _bin: &str,
        _args: &[String],
        _sink: dvhub_iface::eebus::ChildSink,
    ) -> Result<Box<dyn dvhub_iface::eebus::ChildIo>, String> {
        Err("kein Hilfsprozess".into())
    }
    fn executable(&self, _path: &str) -> bool {
        false
    }
    fn hostname(&self) -> String {
        "test".into()
    }
    fn gen_cert(&self, _bin: &str, _args: Vec<String>) -> dvhub_iface::eebus::BoxFut<Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// Die Platte hängt beim Speichern des echten EEBUS-Dienstes: weder dessen Sperre noch die Rücknahme des Akkus wartet darauf.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn haengende_eebus_datei_haelt_den_akku_nicht_auf() {
    let mut a = start(FOX, "eebus").await;
    assert_eq!(a.sollwert().await["ok"], true);
    let svc = dvhub_iface::eebus::EebusService::new(Arc::new(EebusUmgebung), &a.dev.dir);
    let ordner = a.dev.dir.join("eebus");
    std::fs::create_dir_all(&ordner).unwrap();
    let frei = datei_haengt(ordner.join("energy.json.tmp"));
    let (s, gefragt) = (svc.clone(), Arc::new(Mutex::new(None)));
    let (t, g) = (std::time::Instant::now(), gefragt.clone());
    a.ctx.ports.eebus.install(Arc::new(Gruppe(move || {
        let r = s.halt_unreached();
        *g.lock().unwrap() = Some(t.elapsed());
        json!({"ok": true, "skipped": "not_running", "offen": r})
    })));
    let halt = tokio::spawn(async move { svc.stop().await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (antwort, akku) = druck(&a).await;
    assert_eq!(akku, 1, "Akku binnen 1 s zurückgenommen");
    assert!(antwort < Duration::from_millis(700), "Antwort nach {antwort:?}");
    assert!(gefragt.lock().unwrap().is_some_and(|d| d < Duration::from_millis(900)), "EEBUS antwortet: {gefragt:?}");
    frei.send(()).unwrap();
    halt.await.unwrap();
    for _ in 0..150 {
        if std::fs::read_to_string(ordner.join("energy.json")).is_ok_and(|t| t.contains("importWh")) {
            a.sup.shutdown(&a.ctx).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("energy.json nicht nachgeholt");
}

/// Die Karte hängt für alle: Zählerdatei und Datenspende-Warteschlange schreiben gerade. Beide Arbeitsfäden bleiben frei, der Not-Halt
/// sperrt und der Akku wird gleich zurückgenommen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn haengende_karte_laesst_beide_arbeitsfaeden_frei() {
    let mut a = start(FOX, "karte").await;
    assert_eq!(a.sollwert().await["ok"], true);
    let dir = a.dev.dir.clone();
    std::fs::write(dir.join("datenspende.json"), r#"{"apiKey":"k","clientId":"c"}"#).unwrap();
    let wartend = r#"{"readings":[{"key":"pv","timestamp":"2026-12-08T12:00:00Z","power":1}],"clientId":"c"}"#;
    std::fs::write(dir.join("datenspende-queue.json"), wartend).unwrap();
    let (kosten, spende) = (dvhub_history::energy_costs::EnergyCosts::new(&a.ctx), dvhub_ops::datenspende::Datenspende::new(a.ctx.clone()));
    let frei = [datei_haengt(dir.join("energy_state.json.tmp")), datei_haengt(dir.join("datenspende-queue.json.tmp"))];
    // Sonst hinge auch der Test, wenn kein Arbeitsfaden mehr frei ist.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(4));
        frei.iter().for_each(|f| f.send(()).unwrap());
    });
    let schreiber = [tokio::spawn(async move { kosten.persist() }), tokio::spawn(async move { drop(spende.sample()) })];
    std::thread::sleep(Duration::from_millis(200));
    let (antwort, akku) = druck(&a).await;
    assert!(antwort < Duration::from_millis(700), "Antwort nach {antwort:?}");
    assert_eq!(akku, 1, "Akku binnen 1 s zurückgenommen");
    assert!(a.ctx.gate.is_halted(), "Tor gesperrt");
    for s in schreiber {
        s.await.unwrap();
    }
    for (datei, inhalt) in [("energy_state.json", "importWh"), ("datenspende-queue.json", "\"readings\":[]")] {
        for _ in 0..150 {
            if std::fs::read_to_string(dir.join(datei)).is_ok_and(|t| t.contains(inhalt)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(std::fs::read_to_string(dir.join(datei)).unwrap().contains(inhalt), "{datei} nachgeholt");
    }
    a.sup.shutdown(&a.ctx).await;
}

type Empfang = Arc<Mutex<Option<dvhub_core::ports::MqttHandler>>>;

/// Die Platte hängt beim Speichern des §14a-Relais: die Wallbox-Brücke fragt bei ihrer Rücknahme nach den §14a-Grenzen und bekommt
/// gleich Antwort.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn haengende_relais_datei_haelt_die_wallbox_nicht_auf() {
    struct Hub(Empfang);
    #[async_trait]
    impl dvhub_core::ports::MqttHubPort for Hub {
        fn subscribe(&self, _pattern: &str, handler: dvhub_core::ports::MqttHandler) -> u64 {
            *self.0.lock().unwrap() = Some(handler);
            1
        }
    }
    struct Bruecke(Ctx, Mutex<Option<std::time::Instant>>);
    #[async_trait]
    impl dvhub_core::ports::EvccBridgePort for Bruecke {
        async fn emergency_stop(&self) -> Value {
            let _ = self.0.ports.p14a_view.get().limits_known();
            *self.1.lock().unwrap() = Some(std::time::Instant::now());
            json!({"ok": true, "stopped": true})
        }
    }
    let relais = json!({"enabled": true, "relay": {"enabled": true, "topic": "box/relay"}});
    let mut a = start_mit(FOX, "relais", json!({"paragraph14a": relais})).await;
    let empfang = Empfang::default();
    a.ctx.ports.mqtt_hub.install(Arc::new(Hub(empfang.clone())));
    let _ = dvhub_grid::services(&a.ctx);
    let p14a = dvhub_grid::netz::lookup(&a.ctx).unwrap().p14a.clone();
    p14a.update(&a.ctx);
    assert_eq!(a.sollwert().await["ok"], true);
    let bruecke = Arc::new(Bruecke(a.ctx.clone(), Mutex::default()));
    a.ctx.ports.evcc_bridge.install(bruecke.clone());
    let frei = datei_haengt(a.dev.dir.join("p14a_relay.json.tmp"));
    let melden = empfang.lock().unwrap().clone().unwrap();
    melden("box/relay", b"1", false);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let t = std::time::Instant::now();
    let (antwort, akku) = druck(&a).await;
    assert_eq!(akku, 1, "Akku binnen 1 s zurückgenommen");
    assert!(antwort < Duration::from_millis(700), "Antwort nach {antwort:?}");
    let wallbox = bruecke.1.lock().unwrap().map(|x| x - t);
    assert!(wallbox.is_some_and(|d| d < Duration::from_millis(900)), "Wallbox nach {wallbox:?}");
    frei.send(()).unwrap();
    for _ in 0..150 {
        if std::fs::read_to_string(a.dev.dir.join("p14a_relay.json")).is_ok_and(|t| t.contains("high")) {
            a.sup.shutdown(&a.ctx).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("p14a_relay.json nicht nachgeholt");
}

/// Die Platte hängt beim Speichern der Zeitplan-Regeln (Bediener legt eine Regel an): weder Takt noch Rücknahmen warten darauf. Wer
/// gespeichert hat, erfährt nach kurzer Zeit, dass es noch nicht gelungen ist; danach liegt der jüngste Stand auf der Platte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn haengende_regeldatei_haelt_den_not_halt_nicht_auf() {
    let mut a = start(FOX, "regeln").await;
    assert_eq!(a.sollwert().await["ok"], true);
    let datei = a.dev.dir.join("schedule-rules.json");
    let frei = datei_haengt(datei.with_extension("json.tmp"));
    let regel = |v: i32| {
        let ctx = a.ctx.clone();
        let rules = json!([{"id": "a", "target": "gridSetpointW", "value": v, "start": "01:00", "end": "02:00"}]);
        let cmd = Command::new("rules_set", json!({"body": {"rules": rules}, "actor": {}}), CommandOrigin::Internal("test"));
        tokio::spawn(async move {
            let t = std::time::Instant::now();
            let r = ctx.bus.call("scheduler", cmd, Duration::from_secs(30)).await.expect("Antwort");
            (r["body"].clone(), t.elapsed())
        })
    };
    let erste = regel(1);
    warte(1).await;
    let zweite = regel(2);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (antwort, heizstab, akku) = druck_bei_haengender_platte(&a).await;
    assert!(antwort < Duration::from_millis(700), "Antwort nach {antwort:?}");
    assert!(heizstab.is_some() && akku == 1, "{heizstab:?} {akku}");
    assert_eq!(a.ctx.ports.ctrl_view.get().get("discretionaryWritesPaused"), Some(json!(true)), "der Kern ist im Not-Halt");
    for r in [erste, zweite] {
        let (r, dauer) = r.await.unwrap();
        assert_eq!((&r["ok"], &r["persisted"]), (&json!(true), &json!(false)), "{r}");
        assert!(r["notice"].as_str().unwrap().contains("gilt nur bis zum Neustart") && dauer < Duration::from_secs(8), "{r} {dauer:?}");
    }
    frei.send(()).unwrap();
    for _ in 0..150 {
        if std::fs::read_to_string(&datei).is_ok_and(|t| t.contains("\"value\":2")) {
            a.sup.shutdown(&a.ctx).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("nicht nachgeholt: {:?}", std::fs::read_to_string(&datei));
}

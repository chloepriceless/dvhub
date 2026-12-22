//! §14a und dieselbe Wallbox auf zwei Wegen, kleine Ladepunkte und Wärmepumpen an evcc (Gegenprüfung zu T15-1). `simuliere` rechnet
//! fünf Minuten: Die Box folgt der kleineren Grenze beider Wege, der Zähler zeigt Box und Haus.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use async_trait::async_trait;
use dvhub_core::ports::{AppliedLimit, CtrlView, MqttHandler, MqttHubPort, PortError, PortResult, WallboxPort, WallboxStatus};
use dvhub_core::{Ctx, Paths, Slice};
use dvhub_grid::p14a_dienst::P14aRuntime;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const T: i64 = 1_796_727_600_000;
/// Kennung des Paars aus [`goe`] und [`lp`] 1.
const PAAR: &str = "goe|127.0.0.1|evcc:1|Box 1";

type Direkt = Arc<Mutex<(f64, Option<f64>)>>;
/// Von DVhub gesenkter Höchststrom des Ladepunkts: `Some(vorher)`.
type Gesenkt = Arc<Mutex<Option<Option<f64>>>>;
struct Wb(Arc<Mutex<Value>>, Direkt, Gesenkt);
#[async_trait]
impl WallboxPort for Wb {
    fn list(&self) -> Vec<WallboxStatus> {
        Vec::new()
    }
    async fn set_limit(&self, _i: &str, _w: Option<f64>, _r: &str) -> PortResult<AppliedLimit> {
        Err(PortError::NotYet("x"))
    }
    fn has_evcc_bridge(&self) -> bool {
        true
    }
    fn grid_cap_bound_w(&self) -> Option<f64> {
        self.1.lock().unwrap().1
    }
    fn evcc_max_before(&self, _lp: i64) -> Option<Option<f64>> {
        *self.2.lock().unwrap()
    }
    fn status_json(&self) -> Value {
        json!({"evcc": *self.0.lock().unwrap(), "charger": {"powerW": self.1.lock().unwrap().0, "connected": true}})
    }
}
struct Ctrl(Value);
impl CtrlView for Ctrl {
    fn get(&self, k: &str) -> Option<Value> {
        self.0.get(k).cloned()
    }
}
struct Hub(Mutex<bool>);
#[async_trait]
impl MqttHubPort for Hub {
    fn connected(&self) -> bool {
        *self.0.lock().unwrap()
    }
    fn subscribe(&self, p: &str, h: MqttHandler) -> u64 {
        h(p, b"1", true);
        1
    }
}

struct Rig {
    ctx: Ctx,
    clock: FakeClock,
    evcc: Arc<Mutex<Value>>,
    rt: Arc<P14aRuntime>,
    direkt: Direkt,
    gesenkt: Gesenkt,
    meter: dvhub_core::SliceWriter,
}

fn lp(id: i64, w: f64) -> Value {
    json!({"id": id, "title": format!("Box {id}"), "chargePowerW": w, "charging": w > 0.0, "connected": true, "phasesConfigured": 3})
}

/// EOS-Steuerung aus; `limit` = Grenze der Steuerbox.
fn rig(name: &str, limit: Option<f64>, p14a: Value, wallbox: Value, lps: Vec<Value>) -> Rig {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("p14a-doppel-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    let mut p = json!({"enabled": true, "source": "eebus", "autoDevices": true, "batteryAssist": false});
    p.as_object_mut().unwrap().extend(p14a.as_object().unwrap().clone());
    c.raw_config = json!({"gridPositiveMeans": "grid_import", "paragraph14a": p, "wallbox": wallbox,
        "evcc": {"url": "http://127.0.0.1:7070"},
        "optimizer": {"eosOptimizeEv": false, "evEvccControl": false, "evEvccLoadpoint": 1, "evMaxChargeW": 11000, "evPhases": 3}});
    c.effective_config = c.raw_config.clone();
    let clock = FakeClock::new(T);
    let ctx = Ctx::for_tests(c, Arc::new(clock.clone()), Paths::for_tests(&dir));
    ctx.state.writer(Slice::Victron).unwrap().set(json!({"batteryPowerW": 0}));
    let meter = ctx.state.writer(Slice::Meter).unwrap();
    meter.set(json!({"ok": true, "updatedAt": T, "grid_total_w": 11500}));
    ctx.ports.ctrl_view.install(Arc::new(Ctrl(json!({"eebusConsumptionLimitW": limit}))));
    let direkt: Direkt = Arc::new(Mutex::new((11_000.0, None)));
    let gesenkt = Gesenkt::default();
    let evcc = Arc::new(Mutex::new(json!({"url": "http://127.0.0.1:7070", "lastPolledAt": T, "lastError": null, "loadpoints": lps})));
    ctx.ports.wallbox.install(Arc::new(Wb(evcc.clone(), direkt.clone(), gesenkt.clone())));
    let _ = dvhub_grid::services(&ctx);
    let rt = Arc::clone(&dvhub_grid::netz::lookup(&ctx).unwrap().p14a);
    rt.update(&ctx);
    Rig { ctx, clock, evcc, rt, direkt, gesenkt, meter }
}

fn codes(s: &Value) -> Vec<&str> {
    s["issues"].as_array().unwrap().iter().filter_map(|i| i["code"].as_str()).collect()
}

/// Ampere, die eine dreiphasige Box unter `cap` lädt (unter 6 A: aus).
fn amp(cap: Option<f64>) -> f64 {
    let a = cap.map_or(16.0, |c| (c / 690.0).floor().min(16.0));
    if a < 6.0 { 0.0 } else { a }
}

/// Fünf Minuten: Die Box folgt den Grenzen (`box_` rechnet sie in Ampere um), Zähler = Box + 500 W Haus. Ergebnis: kleinste und
/// größte Leistung der Box in der zweiten Hälfte.
fn simuliere(r: &Rig, lps: impl Fn(f64) -> Vec<Value>, box_: impl Fn(&Rig) -> f64) -> (f64, f64) {
    let mut verlauf = vec![];
    let mut p = 11_000.0;
    for k in 1..=60 {
        r.clock.advance(5_000);
        let now = T + k * 5_000;
        r.meter.set(json!({"ok": true, "updatedAt": now, "grid_total_w": p + 500.0}));
        *r.evcc.lock().unwrap() =
            json!({"url": r.evcc.lock().unwrap()["url"].clone(), "lastPolledAt": now, "lastError": null, "loadpoints": lps(p)});
        r.rt.update(&r.ctx);
        let a = box_(r);
        p = a * 690.0;
        *r.direkt.lock().unwrap() = (p, Some(amp(r.rt.wallbox_cap_w()) * 690.0));
        verlauf.push(p);
    }
    let ende = &verlauf[30..];
    (ende.iter().copied().fold(f64::MAX, f64::min), ende.iter().copied().fold(0.0, f64::max))
}

fn goe() -> Value {
    json!({"type": "goe", "goe": {"url": "http://127.0.0.1:1"}})
}
fn evcc_cap(r: &Rig, id: i64) -> Option<f64> {
    r.ctx.ports.p14a_view.get().evcc_cap_w(&format!("wallbox:evcc:{id}"))
}
/// Ladepunkt mit Höchststrom und Phasen aus evcc.
fn lp_a(id: i64, w: f64, phasen: i64, ampere: i64) -> Value {
    let mut l = lp(id, w);
    l["phasesConfigured"] = json!(phasen);
    l["maxCurrentA"] = json!(ampere);
    l
}
/// (n, Mindestleistung, Grenze)
fn zahlen(r: &Rig) -> (Value, Value, Value) {
    let s = r.rt.summary(&r.ctx);
    (s["n"].clone(), s["pminW"].clone(), s["limitW"].clone())
}

/// Laut Kunde dieselbe Box direkt und über evcc: lädt so viel wie ohne evcc, nie über der Vorgabe.
#[tokio::test]
async fn direkt_und_evcc_laden_wie_ohne_evcc() {
    for (limit, soll) in [(4200.0, 4140.0), (5000.0, 4830.0), (7560.0, 6900.0), (9000.0, 8970.0)] {
        for mit in [false, true] {
            let r = rig(&format!("v{limit}{mit}"), Some(limit), json!({"wallboxPairs": [{"pair": PAAR, "same": true}]}), goe(), vec![]);
            let p = simuliere(
                &r,
                |p| if mit { vec![lp_a(1, p, 3, 16)] } else { vec![] },
                |r| amp(r.rt.wallbox_cap_w()).min(amp(evcc_cap(r, 1))),
            );
            assert_eq!(p, (soll, soll), "Grenze {limit}, auch in evcc: {mit}: {}", r.rt.summary(&r.ctx));
            assert_eq!(r.rt.summary(&r.ctx)["n"], 1);
            if mit {
                assert_eq!(evcc_cap(&r, 1), r.rt.wallbox_cap_w(), "beide Wege, derselbe Anteil");
            }
        }
    }
}

/// Der Verbrauch der doppelt gesehenen Box zählt nur einmal: das Budget wächst nicht über die Vorgabe.
#[tokio::test]
async fn doppelte_box_blaeht_das_budget_nicht_auf() {
    let r = rig("budget", Some(4200.0), json!({}), goe(), vec![lp_a(1, 11_000.0, 3, 16)]);
    let s = r.rt.summary(&r.ctx);
    assert_eq!((&s["budgetW"], &s["shares"]), (&json!(4200), &json!({"wallbox": 4200})), "{s}");
    assert_eq!(codes(&s), ["wallbox_unclear"], "der Nutzer kann es klären");
}

/// Zwei Boxen an evcc, eine davon auch direkt: gleich, welche es ist, bleibt die Summe unter der Vorgabe.
#[tokio::test]
async fn eine_von_zwei_boxen_ist_auch_direkt_angeschlossen() {
    let r = rig("zwei", Some(9000.0), json!({"usePvSurplus": false}), goe(), vec![lp_a(1, 11_000.0, 3, 16), lp_a(2, 11_000.0, 3, 16)]);
    let (d, a, b) = (r.rt.wallbox_cap_w().unwrap(), evcc_cap(&r, 1).unwrap(), evcc_cap(&r, 2).unwrap());
    assert!(d.min(a) + b <= 9000.0 && a + d.min(b) <= 9000.0, "direkt {d}, evcc {a} und {b}");
    assert_eq!(zahlen(&r).0, json!(2));
}

/// Angabe des Kunden zum ersten Paar speichern (`None` = zurücknehmen).
fn angabe(r: &Rig, same: Option<bool>) {
    let pair = r.rt.summary(&r.ctx)["pairs"][0]["pair"].clone();
    let mut c = (*r.ctx.config.current()).clone();
    c.raw_config["paragraph14a"]["wallboxPairs"] = same.map_or(json!([]), |s| json!([{"pair": pair, "same": s}]));
    c.effective_config = c.raw_config.clone();
    r.ctx.config.publish(c);
    r.rt.update(&r.ctx);
}

struct Eeb;
#[async_trait]
impl dvhub_core::ports::EebusPort for Eeb {
    fn limits(&self) -> dvhub_core::ports::EebusLimits {
        Default::default()
    }
    fn devices(&self) -> Vec<dvhub_core::ports::EebusDevice> {
        vec![]
    }
    async fn set_device_limit(&self, _s: &str, _w: Option<f64>) -> PortResult<()> {
        Ok(())
    }
    fn consumption_devices(&self) -> Vec<Value> {
        vec![
            json!({"id": "eebus:abc", "ski": "abc", "name": "Box", "kind": "ladepunkt", "maxW": 11000, "powerW": 11000, "startW": 4140, "available": true}),
        ]
    }
}

/// Dieselbe Box als EEBUS-Gerät und an evcc: einmal zählen, beide Wege bekommen denselben Anteil.
#[tokio::test]
async fn eebus_und_evcc_dieselbe_box() {
    let r = rig("e1", Some(4200.0), json!({}), json!({"type": "evcc"}), vec![lp(1, 11_000.0)]);
    r.ctx.ports.eebus.install(Arc::new(Eeb));
    r.rt.update(&r.ctx);
    let s = r.rt.summary(&r.ctx);
    assert_eq!((&s["n"], &s["budgetW"], &s["shares"]), (&json!(1), &json!(4200), &json!({"eebus:abc": 4200})), "{s}");
    assert_eq!(r.rt.wallbox_cap_w(), Some(0.0), "ungeklärt: 4,2 kW reichen nicht für zwei, EEBUS behält sie");
    angabe(&r, Some(true));
    assert_eq!(r.rt.wallbox_cap_w(), Some(4200.0), "dieselbe: beide Wege");
}

/// Von Hand eingetragen, laut Kunde dieselbe Box: der Ladepunkt an evcc zählt nicht noch einmal und lädt weiter. Ohne Antwort ist
/// die Nennleistung der Box von Hand belegt.
#[tokio::test]
async fn von_hand_eingetragene_box_zaehlt_nicht_doppelt() {
    for (control, n) in [("ems", 1), ("direct", 0)] {
        let hand = json!({"devices": [{"name": "Garage", "kind": "ladepunkt", "powerW": 11000, "control": control, "id": "g"}]});
        let r = rig(&format!("hand-{control}"), Some(4200.0), hand, json!({"type": "evcc"}), vec![lp_a(1, 11_000.0, 3, 16)]);
        assert_eq!(zahlen(&r).0, json!(n), "{control}");
        assert_eq!(codes(&r.rt.summary(&r.ctx)).len(), n, "{control}: nur nachfragen, wenn es etwas ändert");
        assert_eq!(r.rt.wallbox_cap_w(), Some(if control == "ems" { 0.0 } else { 4200.0 }), "{control}");
        angabe(&r, Some(true));
        assert_eq!((zahlen(&r).0, r.rt.wallbox_cap_w()), (json!(n), Some(4200.0)), "{control}");
    }
}

/// Bis 4,2 kW ist ein Ladepunkt keine steuerbare Verbrauchseinrichtung: nicht zählen, nicht drosseln.
#[tokio::test]
async fn kleiner_ladepunkt_zaehlt_nicht_und_wird_nicht_gedrosselt() {
    let r = rig("klein", Some(4200.0), json!({}), json!({"type": "evcc"}), vec![lp_a(1, 11_000.0, 3, 16), lp_a(2, 2_000.0, 1, 10)]);
    assert_eq!(zahlen(&r), (json!(1), json!(4200), json!(4200)));
    assert_eq!((r.rt.wallbox_cap_w(), evcc_cap(&r, 2)), (Some(4200.0), None));
    // Grenzfälle: 18 A einphasig = 4140 W, 19 A = 4370 W.
    for (a, n) in [(18, 1), (19, 2)] {
        let r = rig(&format!("klein{a}"), Some(9000.0), json!({}), json!({"type": "evcc"}), vec![lp_a(1, 0.0, 3, 16), lp_a(2, 0.0, 1, a)]);
        assert_eq!((zahlen(&r).0, evcc_cap(&r, 2).is_some()), (json!(n), n == 2), "{a} A");
    }
    // Der gewählte Ladepunkt selbst ist die Steckdose (Ladeleistung nicht eingestellt = Vorgabe 5000 W).
    let r = rig("klein-gewaehlt", Some(4200.0), json!({}), json!({"type": "evcc"}), vec![lp_a(1, 2_000.0, 1, 10)]);
    let mut c = (*r.ctx.config.current()).clone();
    c.raw_config["optimizer"]["evMaxChargeW"] = json!(5000);
    c.effective_config = c.raw_config.clone();
    r.ctx.config.publish(c);
    r.rt.update(&r.ctx);
    assert_eq!((zahlen(&r).0, r.rt.wallbox_cap_w()), (json!(0), None));
}

/// Unbekannte Nennleistung: hebt die Mindestleistung nicht, bekommt aber eine Grenze. Ebenso eine dreiphasige Box mit 6 A: das ist
/// eine Einstellung, keine Nennleistung.
#[tokio::test]
async fn unbekannte_nennleistung_wird_begrenzt_aber_nicht_gezaehlt() {
    for (name, l) in [("ohne", lp(2, 0.0)), ("sechs", lp_a(2, 0.0, 3, 6))] {
        let r = rig(&format!("unbekannt-{name}"), Some(9000.0), json!({}), json!({"type": "evcc"}), vec![lp_a(1, 11_000.0, 3, 16), l]);
        assert_eq!(zahlen(&r).0, json!(1), "{name}");
        assert!(evcc_cap(&r, 2).is_some(), "{name}");
    }
}

/// Einphasige Box mit 32 A, von DVhub auf 18 A gesenkt: Die Nennleistung bleibt 7,4 kW, sonst fiele die Grenze gleich wieder weg.
#[tokio::test]
async fn von_dvhub_gesenkter_hoechststrom_ist_keine_nennleistung() {
    let r = rig("gesenkt", Some(4200.0), json!({}), json!({"type": "goe"}), vec![lp_a(1, 7_360.0, 1, 32)]);
    assert_eq!((zahlen(&r).0, evcc_cap(&r, 1)), (json!(1), Some(4200.0)));
    *r.gesenkt.lock().unwrap() = Some(Some(32.0));
    r.evcc.lock().unwrap()["loadpoints"] = json!([lp_a(1, 4_140.0, 1, 18)]);
    r.rt.update(&r.ctx);
    assert_eq!((zahlen(&r).0, evcc_cap(&r, 1)), (json!(1), Some(4200.0)));
    // Neustart während der Dimmung: Der Merker der Brücke genügt.
    let neu = P14aRuntime::new(&r.ctx);
    neu.update(&r.ctx);
    assert_eq!((neu.summary(&r.ctx)["n"].clone(), neu.evcc_cap_w("wallbox:evcc:1")), (json!(1), Some(4200.0)));
}

/// Wärmepumpen, Heizstäbe und fest angeschlossene Geräte an evcc sind keine Ladepunkte.
#[tokio::test]
async fn waermepumpe_an_evcc_wird_nicht_als_ladepunkt_gedrosselt() {
    for merkmal in ["heating", "integratedDevice"] {
        let mut wp = lp_a(2, 3_000.0, 3, 16);
        wp[merkmal] = json!(true);
        let r = rig(&format!("wp-{merkmal}"), Some(4200.0), json!({}), json!({"type": "evcc"}), vec![lp_a(1, 11_000.0, 3, 16), wp]);
        assert_eq!((zahlen(&r).0, evcc_cap(&r, 2)), (json!(1), None), "{merkmal}");
    }
}

/// Neustart während der Dimmung: Kennt §14a einen Ladepunkt von evcc noch nicht, gelten die Grenzen als unbekannt. Die Brücke gäbe
/// ihn sonst bis zum nächsten Takt (5 s) frei.
#[tokio::test]
async fn neuer_ladepunkt_waehrend_der_dimmung_wird_nicht_freigegeben() {
    let r = rig("fenster", Some(9000.0), json!({}), json!({"type": "evcc"}), vec![]);
    let view = r.ctx.ports.p14a_view.get();
    assert!(view.limits_known());
    r.evcc.lock().unwrap()["loadpoints"] = json!([lp_a(1, 4_140.0, 3, 6), lp_a(2, 4_140.0, 3, 6)]);
    assert!(evcc_cap(&r, 2).is_none() && !view.limits_known(), "noch nicht gerechnet: nichts freigeben");
    assert!(evcc_cap(&r, 2).is_some() && view.limits_known(), "gleich nachgeholt, nicht erst im nächsten Takt");
}

async fn relais(name: &str, lps: Vec<Value>, eebus: bool) -> Rig {
    let r = rig(name, None, json!({}), json!({"type": "evcc"}), lps);
    r.ctx.ports.mqtt_hub.install(Arc::new(Hub(Mutex::new(true))));
    if eebus {
        r.ctx.ports.eebus.install(Arc::new(Eeb));
    }
    // Erst mit dem Ersatz des Brokers abonnieren.
    let mut c = (*r.ctx.config.current()).clone();
    c.raw_config["paragraph14a"]["relay"] = json!({"enabled": true, "topic": "box/relay"});
    c.effective_config = c.raw_config.clone();
    r.ctx.config.publish(c);
    r.rt.update(&r.ctx);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    r
}

/// Relais: Eine unbenutzte Steckdose oder dieselbe Box über EEBUS hebt die Grenze nicht.
#[tokio::test]
async fn relais_grenze_steigt_nicht_durch_steckdose_oder_doppelte_box() {
    let dose = || {
        let mut l = lp_a(2, 0.0, 1, 10);
        l["connected"] = json!(false);
        l
    };
    let folgt = |r: &Rig| amp(r.rt.wallbox_cap_w());
    let eine = (json!(1), json!(4200), json!(4200));
    let r = relais("r1", vec![lp(1, 11_000.0)], false).await;
    assert_eq!((simuliere(&r, |p| vec![lp(1, p)], folgt), zahlen(&r)), ((4140.0, 4140.0), eine.clone()));
    let r = relais("r2", vec![lp(1, 11_000.0), dose()], false).await;
    assert_eq!((simuliere(&r, |p| vec![lp(1, p), dose()], folgt), zahlen(&r)), ((4140.0, 4140.0), eine.clone()));
    let r = relais("r3", vec![lp(1, 11_000.0)], true).await;
    assert_eq!(zahlen(&r), eine);
}

/// Auch mit EOS-Steuerung des Autos: dieselbe Box über evcc und EEBUS zählt einmal.
#[tokio::test]
async fn eos_steuerung_und_eebus_zaehlen_dieselbe_box_einmal() {
    let r = rig("eos-eebus", Some(4200.0), json!({}), json!({"type": "evcc"}), vec![lp_a(1, 11_000.0, 3, 16)]);
    let mut c = (*r.ctx.config.current()).clone();
    c.raw_config["optimizer"]["eosOptimizeEv"] = json!(true);
    c.raw_config["optimizer"]["evEvccControl"] = json!(true);
    c.effective_config = c.raw_config.clone();
    r.ctx.config.publish(c);
    r.rt.update(&r.ctx);
    assert_eq!((zahlen(&r).0, r.rt.wallbox_cap_w()), (json!(1), Some(4200.0)), "nur über evcc wie bisher");
    r.ctx.ports.eebus.install(Arc::new(Eeb));
    r.rt.update(&r.ctx);
    angabe(&r, Some(true));
    let s = r.rt.summary(&r.ctx);
    assert_eq!((&s["n"], &s["budgetW"], r.rt.wallbox_cap_w()), (&json!(1), &json!(4200), Some(4200.0)), "{s}");
}

// ── Simulation über die Zeit ──────────────────────────────────────────────────────────────────────────────────────

/// Physische Box: Wege, Wunsch (A je Takt), Phasen, Schaltzeit in Takten. (Simulation der Gegenprüfung.)
struct Bx {
    direkt: bool,
    lp: i64,
    wunsch: Box<dyn Fn(i64) -> f64>,
    ph: f64,
}
fn bx(direkt: bool, lp: i64, wunsch: impl Fn(i64) -> f64 + 'static) -> Bx {
    Bx { direkt, lp, wunsch: Box::new(wunsch), ph: 3.0 }
}
#[derive(Clone, Copy)]
struct Opt {
    limit: f64,
    haus: f64,
    takte: i64,
    schalt: usize,
    evcc_cmd: usize,
    evcc_mess: usize,
    direkt_mess: bool,
    evcc_null: bool,
    limit_ab: i64,
    neustart: i64,
    zaehler: bool,
    pv: fn(i64) -> f64,
}
const O: Opt = Opt {
    limit: 4200.0,
    haus: 500.0,
    takte: 480,
    schalt: 0,
    evcc_cmd: 0,
    evcc_mess: 0,
    direkt_mess: true,
    evcc_null: false,
    limit_ab: 0,
    neustart: -1,
    zaehler: true,
    pv: |_| 0.0,
};

struct Erg {
    max: f64,
    ueber_lang: i64,
    ueber_sum: i64,
    ende: Vec<f64>,
    pausen: Vec<i64>,
    paar: String,
    starts: Vec<i64>,
}

fn lauf(name: &str, p14a: Value, boxen: &[Bx], o: Opt) -> Erg {
    lauf_rig(&rig(name, None, p14a, goe(), vec![]), boxen, o)
}

fn lauf_rig(r: &Rig, boxen: &[Bx], o: Opt) -> Erg {
    let n_lp = boxen.iter().map(|b| b.lp).max().unwrap_or(0);
    let a_je = |b: &Bx, cap: Option<f64>| {
        let a = cap.map_or(16.0, |c| (c / 230.0 / b.ph).floor());
        if a < 6.0 { 0.0 } else { a }
    };
    let mut p: Vec<f64> = boxen.iter().map(|b| (b.wunsch)(0) * 230.0 * b.ph).collect();
    let mut hist: Vec<(Option<f64>, Vec<Option<f64>>)> = vec![];
    let mut ph: Vec<Vec<f64>> = vec![];
    let mut e = Erg {
        max: 0.0,
        ueber_lang: 0,
        ueber_sum: 0,
        ende: vec![0.0; boxen.len()],
        pausen: vec![0; boxen.len()],
        paar: String::new(),
        starts: vec![0; boxen.len()],
    };
    let mut ueber = 0;
    let mut rt = r.rt.clone();
    for k in 1..=o.takte {
        r.clock.advance(5_000);
        let now = {
            use dvhub_types::Clock;
            r.clock.now_ms()
        };
        ph.push(p.clone());
        r.meter.set(if o.zaehler {
            json!({"ok": true, "updatedAt": now, "grid_total_w": p.iter().sum::<f64>() + o.haus - (o.pv)(k)})
        } else {
            json!({"ok": false})
        });
        if k % 3 == 1 {
            let alt = &ph[ph.len().saturating_sub(1 + o.evcc_mess)];
            let mut ev = r.evcc.lock().unwrap();
            ev["lastPolledAt"] = json!(now);
            ev["loadpoints"] = (1..=n_lp)
                .map(|i| {
                    let w: f64 = boxen.iter().zip(alt).filter(|(b, _)| b.lp == i).map(|(_, w)| *w).sum();
                    let phasen = boxen.iter().find(|b| b.lp == i).map_or(3.0, |b| b.ph);
                    let mut l = lp(i, if o.evcc_null { 0.0 } else { w });
                    l["phasesConfigured"] = json!(phasen);
                    l["maxCurrentA"] = json!(if phasen == 1.0 { 32 } else { 16 });
                    l
                })
                .collect();
        }
        r.direkt.lock().unwrap().0 =
            if o.direkt_mess { boxen.iter().zip(&p).filter(|(b, _)| b.direkt).map(|(_, w)| *w).sum() } else { f64::NAN };
        if k == o.limit_ab || (k == 1 && o.limit_ab == 0) {
            r.ctx.ports.ctrl_view.install(Arc::new(Ctrl(json!({"eebusConsumptionLimitW": o.limit}))));
        }
        if k == o.neustart {
            rt = P14aRuntime::new(&r.ctx);
        }
        rt.update(&r.ctx);
        let d = rt.wallbox_cap_w();
        let c: Vec<Option<f64>> = (1..=n_lp).map(|i| rt.evcc_cap_w(&format!("wallbox:evcc:{i}"))).collect();
        hist.push((d, c));
        let bei = |t: usize| &hist[hist.len().saturating_sub(1 + t)];
        r.direkt.lock().unwrap().1 = Some(bei(0).0.unwrap_or(11040.0));
        for (i, b) in boxen.iter().enumerate() {
            let mut a = (b.wunsch)(k);
            if b.direkt {
                a = a.min(a_je(b, bei(o.schalt).0).max(if bei(o.schalt).0.is_none() { 32.0 } else { 0.0 }));
            }
            if b.lp > 0 {
                let c = bei(o.schalt + o.evcc_cmd).1[(b.lp - 1) as usize];
                a = a.min(if c.is_none() { 32.0 } else { a_je(b, c) });
            }
            if a > 0.0 && p[i] == 0.0 {
                e.starts[i] += 1;
            }
            p[i] = a * 230.0 * b.ph;
            if p[i] == 0.0 && (b.wunsch)(k) > 0.0 && k > o.limit_ab {
                e.pausen[i] += 5;
            }
            if k > o.takte - 60 {
                e.ende[i] += p[i] / 60.0;
            }
        }
        let s: f64 = p.iter().sum();
        // Schonzeit: erste Regelung nach Beginn der Dimmung.
        if k > o.limit_ab + 1 + (o.schalt + o.evcc_cmd) as i64 {
            e.max = e.max.max(s);
            ueber = if s > o.limit + ((o.pv)(k) - o.haus).max(0.0) {
                e.ueber_sum += 5;
                ueber + 5
            } else {
                0
            };
            e.ueber_lang = e.ueber_lang.max(ueber);
        }
    }
    e.paar = rt.summary(&r.ctx)["pairs"].to_string();
    e
}

fn dimmen(r: &Rig, w: Option<f64>) {
    r.ctx.ports.ctrl_view.install(Arc::new(Ctrl(json!({"eebusConsumptionLimitW": w}))));
}
fn melde(n: &str, e: &Erg) {
    println!(
        "SIM {n} | höchste {:.0} W | darüber längstens {} s, zusammen {} s | Ende {:?} | Starts {:?}",
        e.max, e.ueber_lang, e.ueber_sum, e.ende, e.starts
    );
}
/// Verzögerungen (Takte zu 5 s): Schaltzeit der Box, Befehl über evcc, Messwert in evcc.
const ZEITEN: [(usize, usize, usize); 4] = [(0, 0, 0), (2, 0, 0), (2, 3, 2), (6, 6, 6)];

/// Zwei Boxen ohne Antwort: Nach dem ersten Regeln nie über der Vorgabe, je Box höchstens ein Start; reicht es für beide, laden beide.
#[tokio::test]
async fn ungeklaert_zwei_boxen_ruhig_und_nie_darueber() {
    for (i, (sz, ec, em)) in ZEITEN.into_iter().enumerate() {
        for (f, a0, b0) in [
            ("laden schon", 0, 0),
            ("selber Takt", 40, 40),
            ("b 10 s nach a", 40, 42),
            ("a 10 s nach b", 42, 40),
            ("b 10 min nach a", 40, 160),
        ] {
            for limit in [4200.0, 9000.0] {
                let b = [bx(true, 0, move |k| if k >= a0 { 16.0 } else { 0.0 }), bx(false, 1, move |k| if k >= b0 { 16.0 } else { 0.0 })];
                let e = lauf(&format!("u{i}{a0}{b0}{limit}"), json!({}), &b, Opt { schalt: sz, evcc_cmd: ec, evcc_mess: em, limit, ..O });
                melde(&format!("ZWEI {limit} {sz}/{ec}/{em} {f}"), &e);
                assert_eq!(e.ueber_sum, 0, "{limit} {f}: {} W", e.max);
                assert!(e.starts.iter().all(|s| *s <= 1), "{limit} {f}: {:?}", e.starts);
                assert_eq!(e.ende, if limit == 9000.0 { [4140.0, 4140.0] } else { [4140.0, 0.0] }, "{limit} {f}");
            }
        }
    }
}

/// Eine Box auf zwei Wegen ohne Antwort: lädt mit halbem Anteil weiter, wenn er zum Anlaufen reicht, sonst steht sie bis zum Ende.
/// Auch wenn evcc für sie 0 W meldet, lernt DVhub nichts Falsches.
#[tokio::test]
async fn ungeklaert_eine_box() {
    for (i, (sz, ec, em)) in ZEITEN.into_iter().enumerate() {
        for null in [false, true] {
            for (limit, soll) in [(4200.0, 0.0), (9000.0, 4140.0)] {
                let r = rig(&format!("e{i}{null}{limit}"), None, json!({}), goe(), vec![]);
                let o = Opt { schalt: sz, evcc_cmd: ec, evcc_mess: em, evcc_null: null, limit, ..O };
                let e = lauf_rig(&r, &[bx(true, 1, |_| 16.0)], o);
                melde(&format!("EINE {limit} {sz}/{ec}/{em} evcc 0 W {null}"), &e);
                assert_eq!((e.ueber_sum, e.starts[0], e.ende[0]), (0, 0, soll), "{limit}");
                assert_eq!(codes(&r.rt.summary(&r.ctx)), ["wallbox_unclear"], "der Grund steht dabei");
                // Nach der Antwort voller Anteil, noch in derselben Dimmung.
                angabe(&r, Some(true));
                let e = lauf_rig(&r, &[bx(true, 1, |_| 16.0)], o);
                assert_eq!(e.ende[0], if limit == 9000.0 { 8970.0 } else { 4140.0 }, "beantwortet");
                assert!(codes(&r.rt.summary(&r.ctx)).is_empty());
            }
        }
    }
}

/// Kurze Ladungen (Auto fast voll, Vorheizen, PV-Laden mit kurzen Starts), danach laden beide: nichts gelernt, nie darüber.
#[tokio::test]
async fn kurze_ladungen_aendern_nichts() {
    for (an, zyklus) in [(4, 60), (8, 60), (8, 120), (3, 12)] {
        for haelt_a in [true, false] {
            let kurz = move |k: i64| if k % zyklus < an || k >= 480 { 16.0 } else { 0.0 };
            let voll = |k: i64| if k >= 480 { 16.0 } else { 0.0 };
            let b = if haelt_a { [bx(true, 0, kurz), bx(false, 1, voll)] } else { [bx(true, 0, voll), bx(false, 1, kurz)] };
            let r = rig(&format!("k{an}{zyklus}{haelt_a}"), None, json!({}), goe(), vec![]);
            let e = lauf_rig(&r, &b, Opt { takte: 960, ..O });
            melde(&format!("KURZ {an}/{zyklus} {haelt_a}"), &e);
            assert_eq!((e.ueber_sum, codes(&r.rt.summary(&r.ctx))), (0, vec!["wallbox_unclear"]));
        }
    }
}

/// Von Hand eingetragene Box ohne Antwort: höchstens ein Stopp je Dimmung, kein Pendeln, mit und ohne Zähler.
#[tokio::test]
async fn von_hand_kein_pendeln() {
    let hand = json!({"devices": [{"id": "g", "name": "Garage", "kind": "ladepunkt", "powerW": 11000, "control": "ems"}]});
    for limit in [4200.0, 9000.0, 15_500.0] {
        for haus in [500.0, 1300.0, 1500.0, 3000.0] {
            for (sz, zaehler) in [(0, true), (2, true), (0, false)] {
                let r = rig(&format!("h{limit}{haus}{sz}{zaehler}"), None, hand.clone(), json!({"type": "evcc"}), vec![]);
                let e = lauf_rig(&r, &[bx(true, 1, |_| 16.0)], Opt { limit, haus, zaehler, schalt: sz, ..O });
                melde(&format!("VON HAND {limit} Haus {haus} {sz} {zaehler}"), &e);
                assert_eq!((e.starts[0], e.ueber_sum), (0, 0));
                assert_eq!(e.ende[0], if limit == 15_500.0 { 4140.0 } else { 0.0 }, "11 kW sind belegt");
            }
        }
    }
}

/// Zwei Ladepunkte nur an evcc, ohne Paar: Ein alter Messwert ist kein PV-Überschuss.
#[tokio::test]
async fn alte_messwerte_sind_kein_ueberschuss() {
    for pv in [true, false] {
        for limit in [7560.0, 9000.0, 12000.0, 14000.0] {
            for (sz, ec, em) in [(1, 0, 0), (1, 0, 3), (1, 0, 6), (1, 3, 3), (2, 3, 2), (2, 6, 6)] {
                let r = rig(&format!("i{pv}{limit}{sz}{ec}{em}"), None, json!({"usePvSurplus": pv}), json!({"type": "evcc"}), vec![]);
                // Der zweite hört einmal von selbst auf und fängt wieder an.
                let b =
                    [bx(false, 2, |k| if (300..360).contains(&k) { 0.0 } else { 16.0 }), bx(true, 1, |k| if k > 60 { 16.0 } else { 0.0 })];
                let e = lauf_rig(&r, &b, Opt { schalt: sz, evcc_cmd: ec, evcc_mess: em, limit, takte: 720, ..O });
                melde(&format!("EVCC pv {pv} {limit} {sz}/{ec}/{em}"), &e);
                // Ohne Pendeln: ein Start je Ladewunsch, dazu höchstens einer durch das Umverteilen.
                assert!(e.starts.iter().all(|s| *s <= 2), "{pv} {limit} {sz}/{ec}/{em}: Starts {:?}", e.starts);
                assert_eq!(e.ueber_sum, 0, "{pv} {limit} {sz}/{ec}/{em}: {} W", e.max);
            }
        }
    }
}

/// Echter PV-Überschuss kommt an und pendelt nicht; Wolken und fallende Sonne führen nicht über die Vorgabe.
#[tokio::test]
async fn echter_pv_ueberschuss_kommt_an() {
    for (i, (sz, ec, em)) in ZEITEN.into_iter().enumerate() {
        for (n, pv, mindestens) in [
            ("steht", (|_| 5000.0) as fn(i64) -> f64, 8280.0),
            ("kommt", |k| if k > 100 { 5000.0 } else { 0.0 }, 8280.0),
            ("geht", |k| if k < 200 { 5000.0 } else { 0.0 }, 4140.0),
            ("Wolken", |k| if (k / 40) % 2 == 0 { 5000.0 } else { 0.0 }, 4140.0),
        ] {
            let r = rig(&format!("pv{i}{n}"), None, json!({}), json!({"type": "evcc"}), vec![]);
            // Vorlauf ohne Dimmung, sonst fehlt der Vergleichswert.
            lauf_rig(&r, &[bx(true, 1, |_| 16.0)], Opt { takte: 60, limit: f64::MAX, pv, ..O });
            let e = lauf_rig(&r, &[bx(true, 1, |_| 16.0)], Opt { schalt: sz, evcc_cmd: ec, evcc_mess: em, pv, takte: 720, ..O });
            melde(&format!("PV {n} {sz}/{ec}/{em}"), &e);
            assert!(e.ende[0] >= mindestens && e.starts[0] == 0, "{n}: {:?} Starts {:?}", e.ende, e.starts);
            let je_wechsel = 5 * (2 + sz + ec) as i64;
            assert!(e.ueber_lang <= je_wechsel, "{n} {sz}/{ec}/{em}: {} s", e.ueber_lang);
        }
    }
}

/// Drei Boxen, falsche Zuordnung, einphasig, Neustart mitten in der Dimmung.
#[tokio::test]
async fn drei_boxen_einphasig_neustart() {
    for (sz, ec, em) in [(0, 0, 0), (2, 3, 2)] {
        for limit in [4200.0, 9000.0, 14_000.0] {
            let o = Opt { schalt: sz, evcc_cmd: ec, evcc_mess: em, limit, ..O };
            let ab = |t: i64| move |k: i64| if k > t { 16.0 } else { 0.0 };
            let drei = [bx(true, 0, |_| 16.0), bx(false, 1, ab(60)), bx(false, 2, ab(30))];
            let falsch = [bx(true, 2, |_| 16.0), bx(false, 1, ab(60))];
            let mut ein = [bx(true, 0, |k| if k > 40 { 32.0 } else { 0.0 }), bx(false, 1, |k| if k > 41 { 32.0 } else { 0.0 })];
            ein.iter_mut().for_each(|b| b.ph = 1.0);
            let mut faelle: Vec<(String, Erg)> = vec![
                ("DREI".into(), lauf(&format!("d{sz}{limit}"), json!({}), &drei, o)),
                ("FALSCH ZUGEORDNET".into(), lauf(&format!("f{sz}{limit}"), json!({}), &falsch, o)),
                ("EINPHASIG".into(), lauf(&format!("p{sz}{limit}"), json!({}), &ein, o)),
            ];
            for ns in [10, 30, 70] {
                let b = [bx(true, 0, |_| 16.0), bx(false, 1, |_| 16.0)];
                let e = lauf(&format!("n{sz}{limit}{ns}"), json!({}), &b, Opt { neustart: ns, ..o });
                assert!(e.starts.iter().all(|s| *s <= 1), "Neustart: {:?}", e.starts);
                faelle.push((format!("NEUSTART {ns}"), e));
            }
            let regelzeit = 5 * (sz + ec + em + 5) as i64;
            assert_eq!(faelle[1].1.ende[0], if limit == 4200.0 { 0.0 } else { 4140.0 }, "eine Box, zwei Wege, lädt weiter");
            for (n, e) in &faelle {
                melde(&format!("{n} {limit} {sz}/{ec}/{em}"), e);
                assert!(
                    e.ueber_lang <= regelzeit && e.ueber_sum <= 2 * regelzeit,
                    "{n} {limit}: {} s, {} s, {} W",
                    e.ueber_lang,
                    e.ueber_sum,
                    e.max
                );
            }
        }
    }
}

/// Not-Halt in der Dimmung: keine Grenzen von DVhub; danach gilt sofort wieder eine Entscheidung.
#[tokio::test]
async fn not_halt_und_ende_der_dimmung() {
    let r = rig("nothalt", Some(4200.0), json!({}), goe(), vec![lp_a(1, 11_000.0, 3, 16)]);
    let grenzen = |r: &Rig| (r.rt.wallbox_cap_w(), evcc_cap(r, 1));
    assert_eq!(grenzen(&r), (Some(4200.0), Some(0.0)));
    let schreiben = |aus: bool| {
        r.ctx.ports.ctrl_view.install(Arc::new(Ctrl(json!({"eebusConsumptionLimitW": 4200, "discretionaryWritesPaused": aus}))));
        r.rt.update(&r.ctx);
        r.rt.summary(&r.ctx)["suspended"].clone()
    };
    assert_eq!(schreiben(true), json!("not_halt"));
    assert_eq!(grenzen(&r), (None, None), "Not-Halt: DVhub gibt nichts vor");
    schreiben(false);
    let (d, e) = grenzen(&r);
    assert!(d.unwrap() + e.unwrap() <= 4200.0);
    dimmen(&r, None);
    r.rt.update(&r.ctx);
    assert_eq!(grenzen(&r), (None, None));
}

/// Die Frage steht schon vor jeder Dimmung als Systemhinweis da, aber nur, wenn §14a eingerichtet ist; sie bleibt bis zur Antwort.
#[tokio::test]
async fn frage_kommt_vor_der_dimmung() {
    let hinweis = |r: &Rig| {
        let w = r.ctx.state.warnings_json();
        w.as_array().unwrap().iter().find(|x| x["id"] == "p14a_wallbox_pair").map(|x| x["message"].as_str().unwrap().to_string())
    };
    let r = rig("frage", None, json!({}), goe(), vec![lp_a(1, 0.0, 3, 16)]);
    assert_eq!(hinweis(&r), None, "keine Steuerbox, kein Relais");
    let mut c = (*r.ctx.config.current()).clone();
    c.raw_config["eebus"] = json!({"enabled": true, "trusted": [{"ski": "s", "role": "grid"}]});
    c.effective_config = c.raw_config.clone();
    r.ctx.config.publish(c);
    r.rt.update(&r.ctx);
    let text = hinweis(&r).expect("Frage");
    assert!(text.contains("Box 1") && text.contains("§14a"), "{text}");
    let s = r.rt.summary(&r.ctx);
    assert_eq!((&s["pairs"][0]["state"], &s["pairs"][0]["ask"]), (&json!("unknown"), &json!(true)));
    assert!(codes(&s).is_empty(), "noch keine Störung");
    angabe(&r, Some(false));
    assert_eq!((hinweis(&r), zahlen(&r).0), (None, json!(2)));
    angabe(&r, None);
    assert!(hinweis(&r).is_some());
}

/// Mehrere Ladepunkte: Jedes mögliche Paar ist eine Frage; „dieselbe“ beantwortet auch die übrigen.
#[tokio::test]
async fn jedes_moegliche_paar_ist_eine_frage() {
    let r = rig("mehrere", None, json!({}), goe(), vec![lp_a(1, 0.0, 3, 16), lp_a(2, 0.0, 3, 16)]);
    let paare = |r: &Rig| {
        let s = r.rt.summary(&r.ctx);
        s["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p["b"].as_str().unwrap().to_string(), p["state"].as_str().unwrap().to_string()))
            .collect::<Vec<_>>()
    };
    let p = |b: &str, z: &str| (b.to_string(), z.to_string());
    assert_eq!(paare(&r), [p("Box 1", "unknown"), p("Box 2", "unknown")]);
    let mut c = (*r.ctx.config.current()).clone();
    c.raw_config["paragraph14a"]["wallboxPairs"] = json!([{"pair": "goe|127.0.0.1|evcc:2|Box 2", "same": true}]);
    c.effective_config = c.raw_config.clone();
    r.ctx.config.publish(c);
    r.rt.update(&r.ctx);
    assert_eq!((paare(&r), zahlen(&r).0), (vec![p("Box 2", "same")], json!(2)));
}

/// Zugangsdaten aus der Adresse der Wallbox stehen nie in Kennung, Status oder Hinweis.
#[tokio::test]
async fn keine_zugangsdaten_in_der_kennung() {
    let wb = json!({"type": "goe", "goe": {"url": "http://nutzer:geheim@127.0.0.1:1/api?token=geheim2"}});
    let r = rig("geheim", Some(4200.0), json!({}), wb, vec![lp_a(1, 0.0, 3, 16)]);
    let s = r.rt.summary(&r.ctx);
    assert_eq!(s["pairs"][0]["pair"], json!(PAAR));
    let alles = format!("{s}{}{:?}", r.ctx.state.warnings_json(), r.ctx.events.recent(100));
    assert!(!alles.contains("geheim") && !alles.contains("nutzer"));
}

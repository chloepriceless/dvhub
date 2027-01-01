//! GoodWe ET mit Frist je Write (<https://github.com/evcc-io/evcc/issues/36664>): Das nachgestellte Gerät setzt 47511 40 s
//! nach jedem einzelnen Write auf 255 („Stopped“) – auch nach „Auto“. Ein ESA behält den Wert.
#![allow(clippy::unwrap_used)]

mod sim;

use dvhub_actuators::battery_actuators::RegulatedActuator;
use dvhub_actuators::battery_core::CoreDeps;
use dvhub_actuators::goodwe_et::GoodweEt;
use serde_json::{Value, json};
use sim::{Image, Sim, World};
use std::sync::Arc;

const FRIST_S: u32 = 40;

/// Anlage mit Uhr: ein Sekundentakt wie im Dienst, das Gerät zählt seine Frist selbst.
struct Anlage {
    sim: Arc<Sim>,
    a: RegulatedActuator,
    frist: bool,
    /// Sekunden seit dem letzten Write; `None` = seit dem Neustart des Wechselrichters keiner.
    seit: Option<u32>,
    gesehen: usize,
    /// Sekunden, die das Gerät insgesamt bzw. am Stück höchstens auf 255 stand.
    steht_s: u32,
    steht_am_stueck: u32,
    am_stueck: u32,
}

fn sim(mode: i64, store: Value) -> Arc<Sim> {
    let mut i = Image::default();
    i.set(47505, 10).set(47511, mode).set(47512, 0);
    let w = World { load: 3000.0, pv: 0.0, soc: 60.0, battery_w: 0.0, grid_w: 1500.0, battery_at: None };
    let s = Sim::new("goodwe-et", "batteryActuator", json!({"maxPowerW": 10000}), i, w, None);
    s.st.lock().unwrap().store = store;
    s
}

fn anlage(sim: Arc<Sim>, frist: bool) -> Anlage {
    let a = RegulatedActuator::new(Arc::clone(&sim) as Arc<dyn CoreDeps>, Arc::new(GoodweEt));
    Anlage { sim, a, frist, seit: None, gesehen: 0, steht_s: 0, steht_am_stueck: 0, am_stueck: 0 }
}

impl Anlage {
    async fn soll(&mut self, w: f64) -> Value {
        let r = self.a.apply_setpoint("gridSetpointW", &json!(w), &json!("eos"), &json!({})).await;
        self.geraet();
        r
    }
    fn geraet(&mut self) {
        let n = self.sim.writes().len();
        if n > self.gesehen {
            self.gesehen = n;
            self.seit = Some(0);
        }
    }
    /// `s` Sekunden; `soll` wird alle 10 s neu gesetzt (wie der Regeltakt).
    async fn lauf(&mut self, s: u32, soll: Option<f64>) {
        for t in 0..s {
            self.sim.advance(1000.0);
            self.seit = self.seit.map(|x| x + 1);
            if self.frist && self.seit.is_some_and(|x| x >= FRIST_S) {
                self.sim.set(47511, 255);
            }
            if let Some(w) = soll
                && t % 10 == 0
            {
                self.soll(w).await;
            }
            if self.sim.halted() {
                if self.a.watch_due() {
                    self.a.halt_watch().await;
                }
            } else {
                self.a.tick().await;
            }
            self.geraet();
            if self.sim.h(47511) == 255 {
                self.steht_s += 1;
                self.am_stueck += 1;
                self.steht_am_stueck = self.steht_am_stueck.max(self.am_stueck);
            } else {
                self.am_stueck = 0;
            }
        }
    }
    fn writes(&self) -> Vec<(u32, Vec<u16>, String)> {
        self.sim.writes().into_iter().map(|w| (w.address, w.words, w.action)).collect()
    }
    fn neu(&mut self) {
        self.sim.clear_writes();
        self.gesehen = 0;
        self.steht_s = 0;
        self.steht_am_stueck = 0;
    }
}

#[tokio::test]
async fn befehl_wird_aufgefrischt_das_geraet_bleibt_nie_stehen() {
    let mut x = anlage(sim(1, Value::Null), true);
    x.soll(-2000.0).await;
    x.lauf(600, Some(-2000.0)).await;
    assert_eq!(x.steht_s, 0, "{:?}", x.writes().len());
    assert!(x.writes().iter().all(|w| w.1[0] == 0x0c), "nur der eigene Befehl");
    // Spätestens alle 11 s ein Write.
    assert!(x.writes().len() >= 600 / 11, "{}", x.writes().len());
}

#[tokio::test]
async fn auffrischen_auch_wenn_der_regeltakt_selten_ist() {
    let s = sim(1, Value::Null);
    s.set_opts(json!({"maxPowerW": 10000, "regulateEveryMs": 60000, "keepaliveMs": 0}));
    let mut x = anlage(s, true);
    x.soll(-2000.0).await;
    x.lauf(110, None).await;
    assert_eq!(x.steht_s, 0);
}

#[tokio::test]
async fn nach_der_rueckgabe_wird_auto_nachgehalten() {
    let mut x = anlage(sim(1, Value::Null), true);
    x.soll(-2000.0).await;
    x.neu();
    x.soll(-100.0).await; // Band → zurück auf „Auto“
    assert!(!x.a.owns());
    x.lauf(600, Some(-100.0)).await;
    assert_eq!(x.sim.h(47511), 1);
    assert!(x.steht_am_stueck <= 5, "Wait Mode kommt 10–20 s nach 255: {}", x.steht_am_stueck);
    assert!(x.steht_s <= 5, "nach dem ersten Mal nie wieder: {}", x.steht_s);
    assert!(x.writes().iter().all(|w| w.1 == vec![1, 0]), "{:?}", x.writes());
    assert_eq!(x.a.status()["watchdogLapsed"], true);
}

#[tokio::test]
async fn esa_ohne_frist_bekommt_nach_der_rueckgabe_keinen_write() {
    let mut x = anlage(sim(1, Value::Null), false);
    x.soll(-2000.0).await;
    x.soll(-100.0).await;
    x.neu();
    x.lauf(600, None).await;
    assert_eq!(x.writes(), vec![]);
    assert_eq!(x.a.status()["watchdogLapsed"], false);
}

#[tokio::test]
async fn nach_update_oder_ausfall_stehendes_geraet_wird_zurueckgeholt_auch_mit_schalter_aus() {
    // Stand von 1.1.1: DVhub hatte gesteuert und einmal „Auto“ geschrieben, der Wechselrichter steht seither.
    let s = sim(255, json!({"owned": false, "at": 0}));
    s.set_switch(false);
    let mut x = anlage(s, true);
    x.lauf(300, None).await;
    assert_eq!(x.sim.h(47511), 1);
    assert!(x.steht_am_stueck <= 5);
    assert!(x.writes().iter().all(|w| w.1 == vec![1, 0]), "{:?}", x.writes());
}

#[tokio::test]
async fn ohne_eigene_spur_und_schalter_aus_liest_und_schreibt_nichts() {
    let s = sim(255, Value::Null);
    s.set_switch(false);
    let mut x = anlage(s, true);
    x.lauf(60, None).await;
    assert_eq!(x.writes(), vec![]);
    assert!(x.sim.st.lock().unwrap().reads.is_empty());
}

#[tokio::test]
async fn schalter_aus_steuert_nicht_und_gibt_einen_laufenden_befehl_zurueck() {
    let s = sim(1, Value::Null);
    s.set_switch(false);
    let mut x = anlage(s, true);
    x.soll(-2000.0).await;
    assert_eq!(x.writes(), vec![]);
    x.sim.set_switch(true);
    x.lauf(20, Some(-2000.0)).await;
    assert!(x.a.owns());
    x.neu();
    x.sim.set_switch(false);
    x.lauf(2, None).await;
    assert!(!x.a.owns());
    assert_eq!(x.writes()[0].1, vec![1, 0]);
    x.lauf(300, None).await;
    assert_eq!(x.sim.h(47511), 1, "Frist-Gerät bleibt am Leben");
}

#[tokio::test]
async fn stopped_ist_keine_fremde_steuerung_sobald_dvhub_steuern_darf() {
    let mut x = anlage(sim(255, Value::Null), true);
    let r = x.soll(-2000.0).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(x.writes().iter().map(|w| w.1[0]).collect::<Vec<_>>(), vec![1, 0x0c]);
}

#[tokio::test]
async fn fremde_betriebsart_wird_auch_beim_nachhalten_nicht_ueberschrieben() {
    let mut x = anlage(sim(1, Value::Null), true);
    x.soll(-2000.0).await;
    x.soll(-100.0).await;
    x.lauf(60, None).await;
    x.neu();
    x.frist = false;
    x.sim.set(47511, 4);
    x.lauf(120, None).await;
    assert_eq!(x.writes(), vec![]);
}

#[tokio::test]
async fn not_halt_frist_geraet_bekommt_nur_auto_und_bleibt_nicht_stehen() {
    let mut x = anlage(sim(1, Value::Null), true);
    x.soll(-2000.0).await;
    x.neu();
    x.sim.set_halted(true);
    x.a.release("emergency_stop").await;
    x.geraet();
    x.lauf(600, None).await;
    assert_eq!(x.sim.h(47511), 1);
    assert!(x.steht_am_stueck <= 5, "{}", x.steht_am_stueck);
    assert!(x.writes().iter().all(|w| w.1 == vec![1, 0] && w.2 == "autoRestore"), "{:?}", x.writes());
}

#[tokio::test]
async fn not_halt_geraet_ohne_frist_bekommt_genau_eine_ruecknahme() {
    let mut x = anlage(sim(1, Value::Null), false);
    x.soll(-2000.0).await;
    x.neu();
    x.sim.set_halted(true);
    x.a.release("emergency_stop").await;
    x.lauf(600, None).await;
    assert_eq!(x.writes().len(), 1);
}

#[tokio::test]
async fn fallback_2_oder_unbekannt_steuert_nicht_und_schreibt_nie_47505() {
    for (v, fehler) in [(2, "goodwe-et_fallback_shutdown"), (0, "goodwe-et_fallback_unknown"), (7, "goodwe-et_fallback_unknown")] {
        let mut x = anlage(sim(1, Value::Null), false);
        x.sim.set(47505, v);
        let r = x.soll(-2000.0).await;
        assert_eq!(r["error"], fehler, "{r}");
        x.lauf(120, Some(-2000.0)).await;
        assert_eq!(x.writes(), vec![], "47505 = {v}");
        assert_eq!(x.a.status()["device"]["mode"], 1);
    }
    let mut x = anlage(sim(1, Value::Null), false);
    x.sim.set(47505, 3);
    assert_eq!(x.soll(-2000.0).await["ok"], true);
    assert!(x.writes().iter().all(|w| w.0 == 47511));
}

#[tokio::test]
async fn fallback_2_waehrend_der_steuerung_gibt_zurueck() {
    let mut x = anlage(sim(1, Value::Null), false);
    x.soll(-2000.0).await;
    x.sim.set(47505, 2);
    x.neu();
    x.lauf(45, Some(-2000.0)).await;
    assert!(!x.a.owns());
    assert_eq!(x.sim.h(47511), 1);
    assert_eq!(x.writes().last().unwrap().1, vec![1, 0]);
    assert!(x.writes().iter().all(|w| w.0 == 47511));
}

fn hinweise(x: &Anlage) -> Vec<String> {
    x.sim.st.lock().unwrap().warnings.iter().cloned().collect()
}

#[tokio::test]
async fn hinweise_verschwinden_mit_dem_ausschalten() {
    // Beim Übernehmen steht das Gerät auf 255: zurückgeholt, Hinweis.
    let mut x = anlage(sim(255, Value::Null), true);
    x.lauf(20, Some(-2000.0)).await;
    assert!(hinweise(&x).iter().any(|h| h.ends_with("_watchdog")), "{:?}", hinweise(&x));
    // Rückfall, bei dem das Gerät abschalten würde.
    x.frist = false;
    x.sim.set(47505, 2);
    x.lauf(45, Some(-2000.0)).await;
    assert!(hinweise(&x).iter().any(|h| h.ends_with("_not_supported")), "{:?}", hinweise(&x));
    x.sim.set_switch(false);
    x.lauf(10, None).await;
    assert_eq!(hinweise(&x), Vec::<String>::new());
}

#[tokio::test]
async fn fallback_nicht_mehr_lesbar_gibt_nach_drei_versuchen_zurueck() {
    let mut x = anlage(sim(1, Value::Null), false);
    x.soll(-2000.0).await;
    // Ein einzelner Lesefehler ändert nichts.
    x.sim.fail_read(47505, 0, 1);
    x.lauf(30, Some(-2000.0)).await;
    assert!(x.a.owns());
    x.sim.fail_read(47505, 0, 1000);
    x.lauf(60, Some(-2000.0)).await;
    assert!(!x.a.owns());
    assert_eq!(x.sim.h(47511), 1, "zurück auf Auto, kein Netzladen ohne Aufsicht");
}

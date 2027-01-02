//! Ein Profil-Simulator je Hersteller: der echte Kern (`battery_core`) mit dem echten Rust-Treiber an einem
//! Registerbild mit Geräte-Modell. Nachgebildet aus den Node-Tests `test/battery-actuator-*.test.js` und
//! `test/*-profile.test.js` @84694cce (gleiche Registerbilder, gleiche erwarteten Write-Folgen).
#![allow(clippy::unwrap_used)]

mod sim;

use dvhub_actuators::battery_core::Driver;
use dvhub_actuators::battery_core::DriverP;
use dvhub_actuators::{
    deye_hp3, deye_lp1, deye_lv, growatt_sph, huawei_sun2000, kostal_plenticore, sma_speedwire, solaredge_storedge, solax_g4,
};
use serde_json::{Value, json};
use sim::{Image, Sim, World, apply, core, s16, ticks};
use std::sync::Arc;

// ------------------------------------------------------------------------------------------------- Deye HP3/LP3 --

const DEYE_RATED_W: f64 = 10000.0;

fn deye_image(ty: i64, remote: i64) -> Image {
    let mut i = Image::default();
    let r = (DEYE_RATED_W * 10.0) as i64;
    i.set(0, ty).set(20, r & 0xffff).set(21, r / 65536).set(142, 2);
    i.set(1100, remote);
    for a in 1101..=1109 {
        i.set(a, 0xffff);
    }
    i
}

fn deye_model() -> sim::Model {
    Box::new(|img, w| {
        let remote = img.h(1100) == 1 && img.h(1104) == 1 && img.h(1105) == 2;
        let b = if remote { s16(img.h(1109)) / 1000.0 * DEYE_RATED_W } else { (w.load - w.pv).max(0.0) };
        w.battery_w = -b;
        w.grid_w = w.load - w.pv - b;
    })
}

fn deye_sim(emulate: &str, ty: i64, remote: i64) -> Arc<Sim> {
    let opts = json!({"bandW":300,"gain":0.7,"stepW":100,"regulateEveryMs":10000,"powerMinIntervalMs":10000,"targetMaxAgeMs":120000,"watchdogS":60,"keepaliveMs":20000,"batteryPowerSign":1});
    Sim::new(
        emulate,
        "batteryActuator",
        opts,
        deye_image(ty, remote),
        World { load: 2000.0, pv: 500.0, soc: 60.0, ..World::default() },
        Some(deye_model()),
    )
}

#[tokio::test]
async fn deye_hp3_eintritt_reihenfolge_regelung_und_freigabe() {
    let sim = deye_sim("deye-hp3", 0x0600, 0);
    let c = core("deye-hp3", &sim, Driver::A(Arc::new(deye_hp3::DeyeRemote::hp3())));
    let r = apply(&c, -3000.0).await;
    assert_eq!(r["ok"], true, "{r}");
    // Eintritt: Watchdog, Betriebsart, Leistung, Remote mode an — alles FC 16.
    assert_eq!(sim.addr_seq(), vec![(16, 1101), (16, 1104), (16, 1109), (16, 1100)]);
    let w = sim.writes();
    assert_eq!(w[0].words, vec![60]);
    assert_eq!(w[1].words, vec![1, 2]);
    assert_eq!(w[3].words, vec![1]);
    for _ in 0..12 {
        ticks(&c, &sim, 1, 10000.0, Some(-3000.0)).await;
    }
    sim.recompute();
    let wd = sim.world();
    assert!((wd.grid_w - -3000.0).abs() <= 150.0, "Netz {} W, Soll −3000 W", wd.grid_w);
    assert!(wd.battery_w < 0.0, "Akku entlädt");
    for w in sim.writes() {
        assert!([1100, 1101, 1104, 1109].contains(&w.address), "Write auf {}", w.address);
    }
    assert_eq!(sim.h(142), 2, "Kundeneinstellung unberührt");
    // Freigabe: zuerst Remote mode aus; gesicherte 0xFFFF-Werte („nie gesetzt“) schreibt DVhub nicht zurück.
    sim.clear_writes();
    let r = c.release("test").await;
    assert_eq!(r["ok"], true, "{r}");
    let w = sim.writes();
    assert_eq!((w[0].address, w[0].words.clone()), (1100, vec![0]));
    assert!(w.iter().all(|x| x.address == 1100), "nur 1100: {w:?}");
    assert!(!c.owns());
}

#[tokio::test]
async fn deye_hp3_fremde_fernsteuerung_und_falscher_typ_schreiben_nichts() {
    let sim = deye_sim("deye-hp3", 0x0600, 2);
    let c = core("deye-hp3", &sim, Driver::A(Arc::new(deye_hp3::DeyeRemote::hp3())));
    let r = apply(&c, -3000.0).await;
    assert_ne!(r["ok"], true, "{r}");
    assert!(sim.writes().is_empty());
    let sim = deye_sim("deye-hp3", 0x0500, 0);
    let c = core("deye-hp3", &sim, Driver::A(Arc::new(deye_hp3::DeyeRemote::hp3())));
    let r = apply(&c, -3000.0).await;
    assert_ne!(r["ok"], true, "{r}");
    assert!(sim.writes().is_empty(), "LP3-Typ am HP3-Treiber");
}

#[tokio::test]
async fn deye_hp3_restore_nur_dvhubs_stand() {
    // Kunde hatte Watchdog 120, Betriebsart 0/0, Leistung 50: nach der Freigabe genau zurück.
    let sim = deye_sim("deye-hp3", 0x0600, 0);
    sim.set(1101, 120);
    sim.set(1104, 0);
    sim.set(1105, 0);
    sim.set(1109, 50);
    let c = core("deye-hp3", &sim, Driver::A(Arc::new(deye_hp3::DeyeRemote::hp3())));
    assert_eq!(apply(&c, -3000.0).await["ok"], true);
    sim.clear_writes();
    c.release("test").await;
    let got: Vec<(u32, Vec<u16>)> = sim.writes().into_iter().map(|w| (w.address, w.words)).collect();
    assert_eq!(got, vec![(1100, vec![0]), (1101, vec![120]), (1104, vec![0, 0]), (1109, vec![50])]);
    assert!(sim.writes().iter().skip(1).all(|w| w.action == "autoRestore"));
}

#[tokio::test]
async fn deye_lv_nimmt_lp3_typ_und_lehnt_hp3_ab() {
    let sim = deye_sim("deye-lv", 0x0500, 0);
    let c = core("deye-lv", &sim, Driver::A(Arc::new(deye_lv::driver())));
    assert_eq!(apply(&c, -2000.0).await["ok"], true);
    assert_eq!(sim.addr_seq(), vec![(16, 1101), (16, 1104), (16, 1109), (16, 1100)]);
    let sim = deye_sim("deye-lv", 0x0600, 0);
    let c = core("deye-lv", &sim, Driver::A(Arc::new(deye_lv::driver())));
    assert_ne!(apply(&c, -2000.0).await["ok"], true);
    assert!(sim.writes().is_empty());
}

#[test]
fn deye_lp1_lehnt_immer_ab_und_meldet_einmal() {
    let logs = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let l2 = Arc::clone(&logs);
    let a = deye_lp1::DeyeLp1::new(Box::new(move |e, _d, _l| l2.lock().unwrap().push(e.into())));
    for _ in 0..3 {
        let r = a.apply_setpoint("gridSetpointW");
        assert_eq!(r, json!({"ok": false, "deferred": true, "refused": true, "error": deye_lp1::NO_SOURCE}));
    }
    assert_eq!(logs.lock().unwrap().len(), 1);
    assert_eq!(a.status()["owns"], false);
}

// ------------------------------------------------------------------------------------------------------ SolaX G4 --

fn solax_image(mode: i64, with_pw: bool) -> Image {
    let mut i = Image::default();
    i.set(0x0000, 0).set(0x0015, 0x0e);
    if with_pw {
        i.set(0x00e1, 4711);
    }
    for a in 0x7c..=0x8a {
        i.set(a, 0);
    }
    i.set(0x7c, mode); // das Modell spiegelt 0x7C in den Rücklese-Block
    i.set(0x01a0, mode).set(0x01a1, 0).set(0x01a2, 0);
    i
}

fn solax_model() -> sim::Model {
    // Der Block 0x7C ff. wirkt: Modus und BatWTarget (+ = Entladen) erscheinen im Rücklese-Block 0x01A0.
    Box::new(|img, w| {
        let mode = img.h(0x7c);
        img.set(0x01a0, i64::from(mode));
        img.set(0x01a1, i64::from(img.h(0x89)));
        img.set(0x01a2, i64::from(img.h(0x8a)));
        let bat =
            if mode == 4 { f64::from(((u32::from(img.h(0x8a)) << 16) | u32::from(img.h(0x89))) as i32) } else { (w.load - w.pv).max(0.0) };
        w.battery_w = -bat;
        w.grid_w = w.load - w.pv - bat;
    })
}

fn solax_sim(mode: i64, with_pw: bool) -> Arc<Sim> {
    let opts = json!({"bandW":300,"gain":0.7,"stepW":100,"regulateEveryMs":10000,"powerMinIntervalMs":10000,"targetMaxAgeMs":120000,"waitTimeoutS":30,"keepaliveMs":10000});
    Sim::new(
        "solax-g4",
        "batteryActuator",
        opts,
        solax_image(mode, with_pw),
        World { load: 2000.0, pv: 500.0, soc: 60.0, ..World::default() },
        Some(solax_model()),
    )
}

#[tokio::test]
async fn solax_freischaltung_block_und_abschalten() {
    let sim = solax_sim(0, true);
    let c = core("solax-g4", &sim, Driver::A(Arc::new(solax_g4::SolaxG4::new())));
    let r = apply(&c, -3000.0).await;
    assert_eq!(r["ok"], true, "{r}");
    let w = sim.writes();
    assert_eq!((w[0].fc, w[0].address, w[0].words.clone()), (6, 0, vec![4711]), "Freischaltung mit Advance Password");
    assert_eq!((w[1].fc, w[1].address, w[1].words.len()), (16, 0x7c, 15));
    assert_eq!(w[1].words[0], 4);
    for _ in 0..10 {
        ticks(&c, &sim, 1, 10000.0, Some(-3000.0)).await;
    }
    sim.recompute();
    assert!((sim.world().grid_w - -3000.0).abs() <= 150.0, "Netz {}", sim.world().grid_w);
    sim.clear_writes();
    assert_eq!(c.release("test").await["ok"], true);
    let w = sim.writes();
    assert_eq!((w[0].address, w[0].words[0], w[0].words.len()), (0x7c, 0, 15), "ganzer Block mit Modus 0");
    assert_eq!(sim.h(0x01a0), 0);
}

#[tokio::test]
async fn solax_ohne_lesbares_passwort_werkspasswort_und_fremder_modus() {
    let sim = solax_sim(0, false);
    let c = core("solax-g4", &sim, Driver::A(Arc::new(solax_g4::SolaxG4::new())));
    assert_eq!(apply(&c, -3000.0).await["ok"], true);
    assert_eq!(sim.writes()[0].words, vec![2014]);
    assert!(sim.logs().iter().any(|l| l == "battery_actuator_solax_default_password"));
    let sim = solax_sim(4, true);
    let c = core("solax-g4", &sim, Driver::A(Arc::new(solax_g4::SolaxG4::new())));
    assert_ne!(apply(&c, -3000.0).await["ok"], true);
    assert!(sim.writes().is_empty(), "fremde VPP-Steuerung bleibt unberührt");
}

// --------------------------------------------------------------------------------------------------- Growatt SPH --

fn growatt_image() -> Image {
    let mut i = Image::default();
    i.input.insert(37, 5000);
    for a in 1070..=1071 {
        i.set(a, 0);
    }
    i.set(1070, 100).set(1071, 5);
    i.set(1090, 100).set(1091, 100).set(1092, 0);
    for a in 1080..=1088 {
        i.set(a, 0);
    }
    for a in 1100..=1108 {
        i.set(a, 0);
    }
    i.set(1100, 0x0100).set(1101, 0x0500); // Kundenzeiten Fenster 1 (aus)
    i
}

fn growatt_sim() -> Arc<Sim> {
    let opts =
        json!({"bandW":300,"minPowerW":50,"regulateEveryMs":30000,"targetMaxAgeMs":120000,"minModeDwellMs":600000,"chargeStopSocPct":100});
    Sim::new("growatt-sph", "batteryActuator", opts, growatt_image(), World { load: 1000.0, pv: 0.0, soc: 50.0, ..World::default() }, None)
}

#[tokio::test]
async fn growatt_battery_first_und_freigabe_stellt_genau_zurueck() {
    let sim = growatt_sim();
    let c = core("growatt-sph", &sim, Driver::A(Arc::new(growatt_sph::GrowattSph::new())));
    let r = apply(&c, 5000.0).await;
    assert_eq!(r["ok"], true, "{r}");
    let got: Vec<(u32, Vec<u16>)> = sim.writes().into_iter().map(|w| (w.address, w.words)).collect();
    // Bedarf 5000 − (1000 − 0) = 4000 W von 8000 W → 50 %, Stopp-SoC 100, Netzladen an; Fenster ganzer Tag.
    assert_eq!(got, vec![(1090, vec![50, 100, 1]), (1100, vec![0, 0x173b, 1])]);
    let st = sim.store();
    assert_eq!(st["cmd"]["wrote"], json!({"batFirst": [[50, 100, 1]]}), "Schreibversuch gemerkt: {st}");
    sim.clear_writes();
    assert_eq!(c.release("test").await["ok"], true);
    let got: Vec<(u32, Vec<u16>)> = sim.writes().into_iter().map(|w| (w.address, w.words)).collect();
    // Fenster aus (Zeiten wie am Gerät), dann Raten und Fenster des Kunden zurück.
    assert_eq!(got[0], (1100, vec![0, 0x173b, 0]));
    assert!(got.contains(&(1090, vec![100, 100, 0])), "{got:?}");
    assert!(got.contains(&(1100, vec![0x0100, 0x0500, 0])), "{got:?}");
}

#[tokio::test]
async fn growatt_kundenfenster_und_ohne_sicherung_kein_eintritt() {
    let sim = growatt_sim();
    sim.set(1085, 1); // Fenster 2 von Grid First aktiv
    let c = core("growatt-sph", &sim, Driver::A(Arc::new(growatt_sph::GrowattSph::new())));
    assert_ne!(apply(&c, 5000.0).await["ok"], true);
    assert!(sim.writes().is_empty());
    let mut s = Arc::try_unwrap(growatt_sim()).ok().unwrap();
    s.persistent = false;
    let sim = Arc::new(s);
    let c = core("growatt-sph", &sim, Driver::A(Arc::new(growatt_sph::GrowattSph::new())));
    assert_ne!(apply(&c, 5000.0).await["ok"], true);
    assert!(sim.writes().is_empty(), "ohne Sicherung (kein Watchdog) kein Eintritt");
}

/// Fenster 1 von Battery First abschalten schlägt fehl (Gerät lehnt den Block ab).
fn refuse_bat_window_off(sim: &Sim) {
    sim.st.lock().unwrap().refuse = Some(Box::new(|w| (w.address == 1100 && w.words.get(2) == Some(&0)).then_some(4)));
}

/// Befund P0 03-aktoren (Growatt): Scheitert beim Not-Halt die Rücknahme des eigenen Fensters (`exit_own`), darf der
/// Kern weder „released“ melden noch Besitz und Sicherung löschen (Node meldet hier fälschlich Erfolg).
#[tokio::test]
async fn growatt_not_halt_ruecknahme_eigenes_fenster_scheitert_ist_kein_erfolg() {
    let sim = growatt_sim();
    let c = core("growatt-sph", &sim, Driver::A(Arc::new(growatt_sph::GrowattSph::new())));
    assert_eq!(apply(&c, 5000.0).await["ok"], true);
    sim.set(1085, 1); // fremdes Fenster 2 von Grid First aktiv → verify: foreign + releaseOwn
    refuse_bat_window_off(&sim);
    sim.set_halted(true);
    let r = c.release("emergency_stop").await;
    assert_eq!(r["ok"], false, "{r}");
    assert!(r.get("released").is_none(), "{r}");
    assert_eq!(sim.h(1102), 1, "eigenes Fenster ist noch an");
    let st = sim.store();
    assert_eq!(st["owns"], true, "Besitz bleibt: {st}");
    assert!(!st["saved"].is_null(), "Sicherung bleibt: {st}");
}

/// Befund P1 03-aktoren: Ein fehlgeschlagener Rücknahmeversuch eines früheren Not-Halts darf den nächsten nicht
/// blockieren (`halt_release_failed` ohne neuen Versuch).
#[tokio::test]
async fn growatt_naechster_not_halt_versucht_die_ruecknahme_neu() {
    let sim = growatt_sim();
    let c = core("growatt-sph", &sim, Driver::A(Arc::new(growatt_sph::GrowattSph::new())));
    assert_eq!(apply(&c, 5000.0).await["ok"], true);
    refuse_bat_window_off(&sim);
    sim.set_halted(true);
    assert_eq!(c.release("emergency_stop").await["ok"], false);
    // Fortsetzen, Gerät wieder erreichbar, normaler Sollwert.
    sim.set_halted(false);
    sim.st.lock().unwrap().refuse = None;
    assert_eq!(apply(&c, 5000.0).await["ok"], true);
    // Neuer Not-Halt: es muss wirklich neu geschrieben werden.
    sim.clear_writes();
    sim.set_halted(true);
    let r = c.release("emergency_stop").await;
    assert_eq!(r["ok"], true, "{r}");
    assert!(sim.writes().iter().any(|w| w.address == 1100 && w.words.get(2) == Some(&0)), "{:?}", sim.writes());
    assert_eq!(sim.h(1102), 0);
}

// ------------------------------------------------------------------------------------------------ Huawei SUN2000 --

fn put32(i: &mut Image, a: u32, v: i64) {
    i.set(a, (v >> 16) & 0xffff).set(a + 1, v & 0xffff);
}

fn huawei_image(setting: i64) -> Image {
    let mut i = Image::default();
    let b = b"SUN2000-10KTL-M1\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
    for k in 0..15u32 {
        i.set(30000 + k, i64::from(b[2 * k as usize]) << 8 | i64::from(b[2 * k as usize + 1]));
    }
    i.set(37760, 500);
    put32(&mut i, 37113, 0);
    put32(&mut i, 37765, 0);
    put32(&mut i, 32064, 0);
    put32(&mut i, 47075, 5000);
    put32(&mut i, 47077, 5000);
    i.set(47083, 0).set(47087, 1).set(47100, 0).set(47246, setting);
    put32(&mut i, 47247, 0);
    put32(&mut i, 47249, 0);
    i
}

fn p_sim(emulate: &str, opts: Value, image: Image) -> Arc<Sim> {
    Sim::new(emulate, "batteryLoop", opts, image, World { soc: 50.0, ..World::default() }, None)
}

fn huawei_opts() -> Value {
    json!({"bandW":300,"gain":0.7,"stepW":100,"regulateEveryMs":10000,"renewEveryMs":60000,"forcibleMinutes":5,"targetMaxAgeMs":120000,"configWritesPerDay":20})
}

#[tokio::test]
async fn huawei_zwangsladen_entladen_band_und_freigabe() {
    let sim = p_sim("huawei-sun2000", huawei_opts(), huawei_image(0));
    let c = core("huawei-sun2000", &sim, Driver::P(Arc::new(huawei_sun2000::HuaweiSun2000)));
    let r = apply(&c, 3000.0).await;
    assert_eq!(r["ok"], true, "{r}");
    let got: Vec<(u8, u32, Vec<u16>)> = sim.writes().into_iter().map(|w| (w.fc, w.address, w.words)).collect();
    assert_eq!(got, vec![(16, 47247, vec![0, 2100]), (6, 47083, vec![5]), (6, 47100, vec![1])]);
    sim.clear_writes();
    assert_eq!(apply(&c, -2000.0).await["ok"], true);
    let got: Vec<(u32, Vec<u16>)> = sim.writes().into_iter().map(|w| (w.address, w.words)).collect();
    assert_eq!(got, vec![(47249, vec![0, 1400]), (47083, vec![5]), (47100, vec![2])]);
    sim.clear_writes();
    assert_eq!(c.release("test").await["ok"], true);
    let w = sim.writes();
    assert_eq!(w.iter().map(|w| (w.address, w.words.clone())).collect::<Vec<_>>(), vec![(47100, vec![0])]);
    assert_eq!(w[0].action, "autoRestore");
    // Band und nicht im Besitz → still.
    let sim = p_sim("huawei-sun2000", huawei_opts(), huawei_image(0));
    let c = core("huawei-sun2000", &sim, Driver::P(Arc::new(huawei_sun2000::HuaweiSun2000)));
    assert_eq!(apply(&c, 100.0).await["ok"], true);
    ticks(&c, &sim, 1, 60000.0, None).await;
    assert!(sim.writes().is_empty());
}

#[tokio::test]
async fn huawei_einstellmodus_wird_gesetzt_und_zurueckgestellt() {
    let sim = p_sim("huawei-sun2000", huawei_opts(), huawei_image(1));
    let c = core("huawei-sun2000", &sim, Driver::P(Arc::new(huawei_sun2000::HuaweiSun2000)));
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    assert_eq!(sim.writes()[0].address, 47246);
    assert_eq!(sim.h(47246), 0);
    c.release("test").await;
    assert_eq!(sim.h(47246), 1, "gesicherter Einstellmodus zurück");
}

// -------------------------------------------------------------------------------------------- SolarEdge StorEdge --

fn solaredge_image(e004: i64) -> Image {
    let mut i = Image::default();
    i.set(0xf142, 1).set(0xf143, 0).set(0xf104, 4).set(0xf105, 0).set(0xe000, 0).set(0xe004, e004).set(0xe005, 1).set(0xe00a, 1);
    i.set(0xe00b, 0).set(0xe00c, 0).set(0xe00d, 7);
    for a in 0xe00e..=0xe011 {
        i.set(a, 0);
    }
    // 0xE144 Nennleistung des Akkus als Float32, Wortreihenfolge CDAB (LSW zuerst): 5000 W.
    i.set(0xe144, 0x4000).set(0xe145, 0x459c).set(0xe146, 0x4000).set(0xe147, 0x459c);
    i
}

fn solaredge_opts() -> Value {
    json!({"bandW":300,"gain":0.7,"stepW":100,"regulateEveryMs":10000,"renewEveryMs":20000,"commandTimeoutS":60,"targetMaxAgeMs":120000,"configWritesPerDay":20})
}

#[tokio::test]
async fn solaredge_remote_control_laden_und_freigabe() {
    let sim = p_sim("solaredge-storedge", solaredge_opts(), solaredge_image(1));
    let c = core("solaredge-storedge", &sim, Driver::P(Arc::new(solaredge_storedge::SolaredgeStoredge)));
    let r = apply(&c, 3000.0).await;
    assert_eq!(r["ok"], true, "{r} {:?}", sim.st.lock().unwrap().reads);
    assert_eq!(sim.h(0xe004), 4, "Remote-Modus");
    assert_eq!(sim.h(0xe00d), 3, "aus PV+Netz laden");
    sim.clear_writes();
    assert_eq!(c.release("test").await["ok"], true);
    assert_eq!(sim.h(0xe004), 1, "gesicherter Steuermodus zurück");
    assert_eq!(sim.h(0xe00a), 1);
    let sim = p_sim("solaredge-storedge", solaredge_opts(), solaredge_image(4));
    let c = core("solaredge-storedge", &sim, Driver::P(Arc::new(solaredge_storedge::SolaredgeStoredge)));
    assert_ne!(apply(&c, 3000.0).await["ok"], true);
    assert!(sim.writes().is_empty(), "anderer Regler (E004 = 4) bleibt");
}

// ---------------------------------------------------------------------------------------------- KOSTAL PLENTICORE --

fn kostal_image(mgmt: i64) -> Image {
    let mut i = Image::default();
    i.set(0x05, 0).set(0x438, mgmt);
    i.set(1034, 0).set(1035, 0);
    i
}

#[tokio::test]
async fn kostal_sollwert_float_und_freigabe_null() {
    let opts = json!({"bandW":0,"gain":0.7,"stepW":50,"regulateEveryMs":5000,"renewEveryMs":5000,"targetMaxAgeMs":120000});
    let sim = p_sim("kostal-plenticore", opts.clone(), kostal_image(2));
    let c = core("kostal-plenticore", &sim, Driver::P(Arc::new(kostal_plenticore::KostalPlenticore)));
    let r = apply(&c, 3000.0).await;
    assert_eq!(r["ok"], true, "{r} {:?}", sim.logs());
    let w = sim.writes();
    assert_eq!((w[0].fc, w[0].address), (16, 1034));
    // CDAB-Float, negativ = laden: −2100 W.
    let v = f32::from_bits((u32::from(w[0].words[1]) << 16) | u32::from(w[0].words[0]));
    assert_eq!(v, -2100.0);
    sim.clear_writes();
    c.release("test").await;
    let w = sim.writes();
    assert_eq!((w[0].address, w[0].words.clone()), (1034, vec![0, 0]));
    let sim = p_sim("kostal-plenticore", opts, kostal_image(0));
    let c = core("kostal-plenticore", &sim, Driver::P(Arc::new(kostal_plenticore::KostalPlenticore)));
    assert_ne!(apply(&c, 3000.0).await["ok"], true);
    assert!(sim.writes().is_empty(), "ohne externes Batteriemanagement (0x438 ≠ 2) nichts");
}

// ------------------------------------------------------------ Vergleich mit SMA: Messversatz und engere Grenze --

/// Messung, keine Prüfung: Treten bei Huawei, SolarEdge und Kostal die SMA-Fehler auf (Netz und Akku aus verschiedenen
/// Zeitpunkten, langsame neue Grenze)? Poller alle `poll` s, Netz zuerst, Akku `versatz` s später, veröffentlicht am
/// Ende; der Akku folgt `traege` s nach dem Befehl. Der Kern gibt den Sollwert alle `takt` s neu (Vorgabe 15 s, mindestens
/// 5 s), beim Wechsel sofort. Hausnetz ohne Akku: `net` W.
#[tokio::test]
#[ignore = "Messung für HANDOVER, von Hand"]
async fn messung_messversatz_und_grenze_andere_hersteller() {
    type Fall = (&'static str, Value, Image, Driver);
    let faelle = || -> Vec<Fall> {
        vec![
            ("huawei-sun2000", huawei_opts(), huawei_image(0), Driver::P(Arc::new(huawei_sun2000::HuaweiSun2000))),
            ("solaredge-storedge", solaredge_opts(), solaredge_image(1), Driver::P(Arc::new(solaredge_storedge::SolaredgeStoredge))),
            (
                "kostal-plenticore",
                json!({"bandW":0,"gain":0.7,"stepW":50,"regulateEveryMs":5000,"renewEveryMs":5000,"targetMaxAgeMs":120000}),
                kostal_image(2),
                Driver::P(Arc::new(kostal_plenticore::KostalPlenticore)),
            ),
        ]
    };
    // Sollwert vorher/nachher, Netz ohne Akku, „nur PV laden“, Grenze für den Netzbezug (W).
    let szenen =
        [("Bezug 5000 -> 1000 W", 5000.0, 1000.0, 1000.0, false, 1000.0), ("PV-Laden nach Entladen", -5000.0, 3000.0, -2000.0, true, 0.0)];
    for (poll, versatz, takt) in [(1.0, 0.1, 15), (2.0, 0.5, 15), (5.0, 2.0, 15), (2.0, 0.5, 5), (5.0, 2.0, 5)] {
        for traege in [0.5, 3.0, 8.0] {
            for (szene, vorher, nachher, net, ngc, grenze) in szenen {
                for nr in 0..3 {
                    let (mut ganz, mut mx, mut sek, mut name) = (0f64, 0f64, 0f64, "");
                    for off in 0..20 {
                        let (n, opts, img, drv) = faelle().swap_remove(nr);
                        name = n;
                        let sim = p_sim(n, opts, img);
                        let c = core(n, &sim, drv);
                        let ab = 120.0 + f64::from(off) * 0.7;
                        let mut soll: std::collections::VecDeque<f64> = std::iter::repeat_n(0.0, (traege * 10.0) as usize + 1).collect();
                        let (mut netz_gelesen, mut ueber_zuletzt, mut ueber_n) = (net, 0f64, 0u32);
                        set_world(&sim, |w| (w.battery_w, w.grid_w) = (0.0, net));
                        for k in 0..2400 {
                            let t = f64::from(k) / 10.0;
                            let st = c.status();
                            let p = st["command"]["powerW"].as_f64().unwrap_or(0.0);
                            soll.push_back(match st["command"]["kind"].as_str() {
                                Some("charge") => p,
                                Some("discharge") => -p,
                                Some("self") | None => (-net).clamp(-5000.0, 5000.0),
                                _ => 0.0,
                            });
                            let bat = soll.pop_front().unwrap();
                            let grid = net + bat;
                            let phase = f64::from(k % (poll * 10.0) as i32) / 10.0;
                            if phase == 0.0 {
                                netz_gelesen = grid;
                            }
                            {
                                let mut s = sim.st.lock().unwrap();
                                (s.world.battery_w, s.world.grid_w) = (bat, grid);
                                if (phase - versatz).abs() < 0.01 {
                                    let (pv, load) = if net < 0.0 { (-net, f64::NAN) } else { (0.0, f64::NAN) };
                                    s.measured =
                                        Some(World { pv, load, soc: 50.0, battery_w: bat, grid_w: netz_gelesen, battery_at: None });
                                }
                            }
                            let wechsel = t >= ab && t - 0.1 < ab;
                            if k > 0 && (k % (takt * 10) == 5 || wechsel) {
                                let sp = if t < ab { vorher } else { nachher };
                                c.apply_setpoint("gridSetpointW", &json!(sp), &json!("eos"), &json!({"noGridCharge": ngc})).await;
                            }
                            if k > 0 && k % 10 == 0 {
                                c.tick().await;
                            }
                            // Ab dem Wechsel: Überschreitung über 300 W.
                            if t > ab && grid > grenze + 300.0 {
                                (ueber_zuletzt, ueber_n) = (t - ab, ueber_n + 1);
                                mx = mx.max(grid - grenze);
                            }
                            sim.advance(100.0);
                        }
                        ganz = ganz.max(ueber_zuletzt);
                        sek = sek.max(f64::from(ueber_n) / 10.0);
                    }
                    println!(
                        "{szene} | {name} | Poll {poll} s, Versatz {versatz} s, Sollwert alle {takt} s, Akku folgt nach {traege} s | über der Grenze max {mx:.0} W, {sek:.1} s, eingehalten nach {ganz:.1} s"
                    );
                }
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------ SMA Speedwire --
// Registerbild nach der SMA-Liste SBS3.7–6.0 (FW 3.12.33.R) und STP-SE (FW 3.01.09.R): 40149 WSpt (S32 W) und 40151
// WCtlComAct (U32, 802/803) lassen sich nur schreiben (WO), die Lesespiegel 44425/44427 ebenso. 41193 Rückfall
// (2506 halten, 2507 Rückfallwerte), 41195 Zeitlimit in s. DVhub steuert wie evcc: ohne Rücklesen, mit Bestätigung
// des Betreibers (`sma.alleinigerSteuerer`) und einer Plausibilitätsprüfung der gemessenen Akku-Leistung.

const SMA_NAN_S32: i64 = 0x8000_0000;
const SMA_NAN_U32: i64 = 0xffff_ffff;
const SMA_NOT_FOLLOWING: &str = "Akku folgt nicht – anderes Energiemanagement?";

fn sma_image(mss: i64, tms_s: i64) -> Image {
    let mut i = Image::default();
    put32(&mut i, 40149, SMA_NAN_S32);
    put32(&mut i, 40151, SMA_NAN_U32);
    // Typenschild: Batterie-Wechselrichter, SBS5.0-10.
    put32(&mut i, 30051, 8007);
    put32(&mut i, 30053, 9358);
    put32(&mut i, 41193, mss);
    put32(&mut i, 41195, tms_s);
    i
}

fn u32_of(img: &Image, a: u32) -> i64 {
    (i64::from(img.h(a)) << 16) | i64::from(img.h(a + 1))
}

fn s32_of(img: &Image, a: u32) -> i64 {
    i64::from(u32_of(img, a) as u32 as i32)
}

/// Mit Freigabe 802 folgt der Akku dem Sollwert (SMA + = Entladen), sonst regelt das Gerät selbst auf Eigenverbrauch.
/// `follows = false`: ein anderes Energiemanagement führt den Akku, DVhubs Vorgaben wirken nicht.
fn sma_model(follows: bool) -> sim::Model {
    Box::new(move |img, w| {
        let act = u32_of(img, 40151);
        let sp = s32_of(img, 40149);
        w.battery_w = if follows && act == 802 && sp != i64::from(i32::MIN) { -(sp as f64) } else { w.pv - w.load };
        w.grid_w = w.load - w.pv + w.battery_w;
    })
}

fn sma_opts() -> Value {
    sma_speedwire::SmaSpeedwire.defaults()
}

fn sma_sim_full(image: Image, follows: bool) -> Arc<Sim> {
    let sim = Sim::new(
        sma_speedwire::NAME,
        "batteryLoop",
        sma_opts(),
        image,
        World { load: 1000.0, pv: 0.0, soc: 50.0, ..World::default() },
        Some(sma_model(follows)),
    );
    // Laut SMA-Liste nur schreibbar: Steuerobjekte und ihre Spiegel.
    sim.st.lock().unwrap().write_only.extend([40149..40153, 44425..44429]);
    {
        let mut cfg = sim.cfg.lock().unwrap();
        cfg["sma"] = json!({"controlEnabled": true, "alleinigerSteuerer": true});
        // Wie das Profil: 10 s Abstand, 5 s Antwortzeit.
        cfg["victron"]["timeoutMs"] = json!(5000);
        cfg["victron"]["requestPacing"] = json!({"minRequestGapMs": 10000, "maxRegistersPerRequest": 10, "minPollIntervalMs": 10000});
    }
    sim
}

fn sma_sim_with(image: Image) -> Arc<Sim> {
    sma_sim_full(image, true)
}

fn sma_sim() -> Arc<Sim> {
    sma_sim_with(sma_image(2507, 600))
}

fn sma_core(sim: &Arc<Sim>) -> dvhub_actuators::battery_core::BatteryCore {
    core(sma_speedwire::NAME, sim, Driver::P(Arc::new(sma_speedwire::SmaSpeedwire)))
}

fn sma_writes(sim: &Sim) -> Vec<(u8, u32, i64)> {
    sim.writes()
        .into_iter()
        .map(|w| (w.fc, w.address, ((i64::from(w.words[0]) << 16) | i64::from(w.words[1])) as u32 as i32 as i64))
        .collect()
}

/// Sekundentakt wie der Host: n Sekunden, der EMS gibt jede Sekunde den Sollwert.
async fn sma_seconds(c: &dvhub_actuators::battery_core::BatteryCore, sim: &Sim, n: usize, setpoint: Option<f64>) {
    ticks(c, sim, n, 1000.0, setpoint).await;
}

#[tokio::test]
async fn sma_sollwert_dann_freigabe_mit_vorzeichen_ohne_ruecklesen() {
    let sim = sma_sim();
    let c = sma_core(&sim);
    // Netz-Sollwert +3000 W (Bezug), Gerät deckt vorher selbst 1000 W Last aus dem Akku (Netz 0): −1000 + 0,7 · 3000 =
    // 1100 W Laden → SMA −1100 (− = Laden). Erst der Sollwert, dann die Freigabe: so wirkt nie ein alter Sollwert.
    let r = apply(&c, 3000.0).await;
    assert_eq!(r["ok"], true, "{r} {:?}", sim.logs());
    assert_eq!(sma_writes(&sim), vec![(16, 40149, -1100), (16, 40151, 802)]);
    let w = sim.writes();
    assert_eq!(w[0].words, vec![0xffff, 0xfbb4], "S32 Big Endian, High-Wort zuerst");
    assert_eq!(w[1].words, vec![0, 802], "U32 802");
    // Nie Rücklesen: weder die WO-Register noch ihre Spiegel.
    let reads = sim.st.lock().unwrap().reads.clone();
    assert!(reads.iter().all(|(_, a, n)| !(*a..*a + *n).any(|x| (40149..40153).contains(&x) || (44425..44429).contains(&x))), "{reads:?}");
    assert_eq!(c.status()["readbacks"], 0);
    // Entladen: Sollwert −2000 W → SMA positiv, keine neue Freigabe.
    sim.clear_writes();
    ticks(&c, &sim, 1, 60000.0, Some(-2000.0)).await;
    let w = sma_writes(&sim);
    assert!(!w.is_empty() && w.iter().all(|(_, a, _)| *a == 40149), "nur der Sollwert: {w:?}");
    assert!(w.last().is_some_and(|(_, _, v)| *v > 0), "+ = Entladen: {w:?}");
}

#[tokio::test]
async fn sma_freigabe_nur_bei_aenderung_sollwert_jede_runde() {
    let sim = sma_sim();
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    let renew = sma_opts()["renewEveryMs"].as_f64().unwrap();
    // 30 min gleicher Sollwert im Sekundentakt: 40151 nie wieder, 40149 in jeder Regelrunde.
    let mut last_at = sim.st.lock().unwrap().mono;
    let mut max_gap: f64 = 0.0;
    let mut n_before = sim.writes().len();
    for _ in 0..1800 {
        sma_seconds(&c, &sim, 1, Some(3000.0)).await;
        let n = sim.writes().len();
        let now = sim.st.lock().unwrap().mono;
        if n > n_before {
            max_gap = max_gap.max(now - last_at);
            last_at = now;
            n_before = n;
        }
    }
    let w = sma_writes(&sim);
    assert_eq!(w.iter().filter(|(_, a, _)| *a == 40151).count(), 1, "Freigabe genau einmal: {w:?}");
    assert!(w.iter().filter(|(_, a, _)| *a == 40149).count() >= (1_800_000.0 / (renew + 1000.0)) as usize, "{w:?}");
    assert!(max_gap <= renew + 1000.0, "Sollwert-Lücke {max_gap} ms > Auffrischen {renew} + Sekundentakt");
    assert!(sim.writes().iter().all(|x| [40149, 40151].contains(&x.address)), "nur die Steuerobjekte");
}

/// Lese-Transfers eines Poll-Durchlaufs aus dem Profil: Zähler und Punkte (ein `combineBlock` = ein Transfer, sonst
/// je Adresse einer). Alle können vor einem Sollwert-Write in der Schlange stehen (der Poller stellt die Punkte
/// gleichzeitig ein, `poller.rs` `poll_points`).
fn sma_profile_reads(p: &Value) -> usize {
    let transfers = |c: &Value| -> usize {
        if c["enabled"] == false || (c.get("address").is_none() && c.get("combine").is_none()) {
            0
        } else if c["combineBlock"] == true || c.get("combine").is_none() {
            1
        } else {
            c["combine"].as_array().map_or(1, Vec::len)
        }
    };
    transfers(&p["meter"]) + p["points"].as_object().unwrap().values().map(transfers).sum::<usize>()
}

#[test]
fn sma_zeitgrenze_aus_dem_profil_nachgerechnet() {
    // Rechnet die Grenze aus dem Takt des ausgelieferten Profils nach: ändert sich das Profil, muss die Konstante mit.
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/hersteller/sma-speedwire-steuerung.json");
    let p: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let reads = sma_profile_reads(&p);
    assert_eq!(reads, 5, "Netz, SoC, Akku, PV A, PV B");
    assert_eq!(sma_speedwire::QUEUED_READS_MAX as usize, reads, "Konstante passt nicht mehr zum Profil");
    let gap = p["victron"]["requestPacing"]["minRequestGapMs"].as_f64().unwrap();
    let resp = p["victron"]["timeoutMs"].as_f64().unwrap();
    let mut opts = sma_opts();
    for (k, v) in p["controlWrite"]["gridSetpointW"]["batteryLoop"].as_object().unwrap() {
        opts[k] = v.clone();
    }
    let renew = opts["renewEveryMs"].as_f64().unwrap();
    assert!(renew < opts["regulateEveryMs"].as_f64().unwrap(), "jede Runde frischt auf");
    // Auffrischen + Host-Takt + (alle Lesungen + eigener Write) × (Abstand + Antwortzeit).
    let want = renew + 1000.0 + (reads as f64 + 1.0) * (gap + resp);
    assert_eq!(want, 136_000.0);
    assert_eq!(sma_speedwire::refresh_worst_case_ms(&opts, gap, resp), want);
    // Zwei verlorene Writes in Folge: jeder kostet höchstens Host-Takt + volle Schlange, ehe der nächste am Gerät ist.
    let retry = 1000.0 + (reads as f64 + 1.0) * (gap + resp);
    assert_eq!(sma_speedwire::min_device_timeout_s(&opts, gap, resp), ((want + 2.0 * retry) / 1000.0).ceil());
    assert_eq!(sma_speedwire::min_device_timeout_s(&opts, gap, resp), 318.0, "136 + 2 × 91 s");
    assert!(f64::from(sma_speedwire::RECOMMENDED_TIMEOUT_S) >= 318.0, "Empfehlung unter dem Mindestwert");
    assert!(opts["telemetryMaxAgeMs"].as_f64().unwrap() >= 150_000.0, "Messwerte kommen bei SMA nur alle 50–150 s");
}

#[tokio::test]
async fn sma_zeitlimit_41195_nur_lesen_und_pruefen() {
    // Zu kurz (317 s < 318 s, auch die früher empfohlenen 300 s), nicht lesbar, oder Rückfall „Werte halten“ (2506):
    // keine Übernahme, nichts geschrieben.
    for (name, image) in [
        ("317 s", sma_image(2507, 317)),
        ("300 s", sma_image(2507, 300)),
        ("0 s", sma_image(2507, 0)),
        ("NaN", sma_image(2507, SMA_NAN_U32)),
        ("2506", sma_image(2506, 600)),
    ] {
        let sim = sma_sim_with(image);
        let c = sma_core(&sim);
        let r = apply(&c, 3000.0).await;
        assert_ne!(r["ok"], true, "{name}: {r}");
        assert!(sim.writes().is_empty(), "{name}: {:?}", sim.writes());
        assert!(!c.owns(), "{name}");
        let br = c.status()["blockedReason"].as_str().unwrap_or("").to_string();
        if name == "2506" {
            assert!(br.contains("41193") && br.contains("2507"), "{name}: klare Meldung für den Installateur: {br}");
        } else {
            assert!(br.contains("41195"), "{name}: {br}");
        }
    }
    let mut i = sma_image(2507, 600);
    for a in 41193..41197 {
        i.holding.remove(&a);
    }
    let sim = sma_sim_with(i);
    let c = sma_core(&sim);
    assert_ne!(apply(&c, 3000.0).await["ok"], true);
    assert!(sim.writes().is_empty());
    // 318 s, 360 s (Empfehlung), 600 s (Werk): übernommen; 41195 wird angezeigt, nie geschrieben.
    for (tms, mss) in [(318, 2507), (360, 2507), (600, 2507)] {
        let sim = sma_sim_with(sma_image(mss, tms));
        let c = sma_core(&sim);
        assert_eq!(apply(&c, 3000.0).await["ok"], true, "{tms} s / {mss}");
        assert_eq!(c.status()["device"]["timeoutS"], tms, "{}", c.status());
        assert_eq!(c.status()["device"]["fallbackMode"], mss, "{}", c.status());
        assert!(sim.writes().iter().all(|w| ![41193, 41195, 41215].contains(&w.address)), "Flash-Register nie");
        if tms > 360 {
            assert!(sim.logs().iter().any(|l| l.contains("device_timeout_long")), "{tms}: {:?}", sim.logs());
        }
    }
}

#[tokio::test]
async fn sma_beide_schalter_nur_echtes_true() {
    // Steuerung nur, wenn beide Schalter ein echtes `true` sind; sonst nur Anzeige: kein Write, gemeldet als gesperrt
    // und vorgemerkt (kein Schreibfehler je Takt).
    let off = [None, Some(json!(false)), Some(json!("true")), Some(json!(1))];
    for key in ["controlEnabled", "alleinigerSteuerer"] {
        for v in &off {
            let sim = sma_sim();
            match v {
                None => {
                    sim.cfg.lock().unwrap()["sma"].as_object_mut().unwrap().remove(key);
                }
                Some(x) => sim.cfg.lock().unwrap()["sma"][key] = x.clone(),
            }
            let c = sma_core(&sim);
            let r = c.apply_setpoint("gridSetpointW", &json!(3000.0), &json!("eos"), &json!({})).await;
            assert_eq!(
                (r["ok"].clone(), r["blocked"].clone(), r["deferred"].clone()),
                (json!(false), json!(true), json!(true)),
                "{key}={v:?}: {r}"
            );
            ticks(&c, &sim, 3, 60000.0, Some(3000.0)).await;
            assert!(sim.writes().is_empty(), "{key}={v:?}: {:?}", sim.writes());
        }
    }
    // Übernommen, dann die Bestätigung zurückgenommen: beim nächsten Takt einmal 803, danach Ruhe.
    for key in ["controlEnabled", "alleinigerSteuerer"] {
        let sim = sma_sim();
        let c = sma_core(&sim);
        assert_eq!(apply(&c, 3000.0).await["ok"], true);
        sim.clear_writes();
        sim.cfg.lock().unwrap()["sma"][key] = json!(false);
        sma_seconds(&c, &sim, 180, Some(3000.0)).await;
        assert_eq!(sma_writes(&sim), vec![(16, 40151, 803)], "{key}");
        assert!(!c.owns(), "{key}");
    }
}

#[tokio::test]
async fn sma_schalter_aus_zwischen_zwei_transfers_schreibt_nichts_mehr() {
    // Die Bestätigung fällt nach dem Sollwert-Write, vor der Freigabe: keine Freigabe mehr (Prüfung vor jedem Write).
    for key in ["controlEnabled", "alleinigerSteuerer"] {
        let sim = sma_sim();
        sim.st.lock().unwrap().on_write = Some((
            40149,
            0,
            Box::new(move |cfg: &mut Value, _: &mut Image| {
                cfg["sma"][key] = json!(false);
            }),
        ));
        let c = sma_core(&sim);
        let r = apply(&c, 3000.0).await;
        assert_ne!(r["ok"], true, "{key}: {r}");
        assert_eq!(sma_writes(&sim), vec![(16, 40149, -1100)], "{key}");
        // Nie freigegeben: auch die Rückgabe schreibt nichts.
        sma_seconds(&c, &sim, 120, Some(3000.0)).await;
        assert_eq!(sma_writes(&sim), vec![(16, 40149, -1100)], "{key}");
        assert!(!c.owns(), "{key}");
    }
}

#[tokio::test]
async fn sma_akku_folgt_nicht_tritt_einmal_zurueck_bis_aus_und_ein() {
    let sim = sma_sim_full(sma_image(2507, 600), false);
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    let follow = sma_opts()["followTimeoutMs"].as_f64().unwrap();
    // Vor Ablauf der Folgezeit kein Rücktritt.
    sma_seconds(&c, &sim, (follow / 1000.0) as usize - 70, Some(3000.0)).await;
    assert!(!sma_writes(&sim).contains(&(16, 40151, 803)), "zu früh zurückgetreten: {:?}", sma_writes(&sim));
    // Danach: einmal 803, Meldung, kein Besitz.
    sma_seconds(&c, &sim, 200, Some(3000.0)).await;
    let w = sma_writes(&sim);
    assert_eq!(w.iter().filter(|x| **x == (16, 40151, 803)).count(), 1, "{w:?}");
    assert!(!c.owns());
    let st = c.status();
    assert_eq!(st["lockout"]["reason"], SMA_NOT_FOLLOWING, "{st}");
    assert!(sim.logs().iter().any(|l| l.contains("not_following")), "{:?}", sim.logs());
    // Gesperrt, auch nach einem Neustart von DVhub: keine Writes, Sollwerte nur vorgemerkt und gesperrt.
    sim.clear_writes();
    sma_seconds(&c, &sim, 600, Some(3000.0)).await;
    assert!(sim.writes().is_empty(), "{:?}", sim.writes());
    let c = sma_core(&sim);
    let r = c.apply_setpoint("gridSetpointW", &json!(3000.0), &json!("eos"), &json!({})).await;
    assert_eq!((r["ok"].clone(), r["blocked"].clone(), r["error"].clone()), (json!(false), json!(true), json!(SMA_NOT_FOLLOWING)), "{r}");
    sma_seconds(&c, &sim, 300, Some(3000.0)).await;
    assert!(sim.writes().is_empty(), "nach Neustart: {:?}", sim.writes());
    // Erst wieder nach Aus und Ein (eine der beiden Bestätigungen).
    sim.cfg.lock().unwrap()["sma"]["alleinigerSteuerer"] = json!(false);
    sma_seconds(&c, &sim, 2, Some(3000.0)).await;
    sim.cfg.lock().unwrap()["sma"]["alleinigerSteuerer"] = json!(true);
    assert!(c.status()["lockout"].is_null(), "{}", c.status());
    sma_seconds(&c, &sim, 70, Some(3000.0)).await;
    assert!(sma_writes(&sim).contains(&(16, 40151, 802)), "{:?}", sma_writes(&sim));
}

#[tokio::test]
async fn sma_plausibilitaet_ohne_fehlalarm() {
    // Der Akku folgt: nie ein Rücktritt in 30 min.
    let sim = sma_sim();
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    sma_seconds(&c, &sim, 1800, Some(3000.0)).await;
    assert!(!sma_writes(&sim).contains(&(16, 40151, 803)), "{:?}", sma_writes(&sim));
    assert!(c.owns());
    // Akku voll (Laden kann nicht folgen), Messung älter als der Befehl oder nicht frisch: kein Fehlalarm.
    for case in ["voll", "alte Messung"] {
        let sim = sma_sim_full(sma_image(2507, 600), false);
        match case {
            "voll" => sim.st.lock().unwrap().world.soc = 100.0,
            // Bleibt auf dem Stand vor dem ersten Befehl stehen.
            _ => {
                let at = sim::NOW + sim.st.lock().unwrap().mono;
                sim.st.lock().unwrap().world.battery_at = Some(at);
            }
        }
        let c = sma_core(&sim);
        assert_eq!(apply(&c, 3000.0).await["ok"], true, "{case}");
        sma_seconds(&c, &sim, 1800, Some(3000.0)).await;
        assert!(!sma_writes(&sim).contains(&(16, 40151, 803)), "{case}: {:?}", sma_writes(&sim));
        assert!(c.owns(), "{case}");
        if case == "alte Messung" {
            // Ohne zusammenpassende Messung ist die Hauslast unbekannt: nach `pairMaxAgeMs` 0 W.
            assert_eq!(sma_writes(&sim).last(), Some(&(16, 40149, 0)), "{:?}", sma_writes(&sim));
        }
    }
}

#[tokio::test]
async fn sma_sollwert_wird_nur_vorgemerkt_der_takt_schreibt() {
    // Eine Übernahme braucht bei 10 s Taktung mehrere Transfers: applySetpoint darf weder schreiben noch warten.
    let sim = sma_sim();
    let c = sma_core(&sim);
    let r = c.apply_setpoint("gridSetpointW", &json!(3000.0), &json!("eos"), &json!({})).await;
    assert_eq!((r["ok"].clone(), r["pending"].clone()), (json!(true), json!(true)), "{r}");
    assert!(sim.writes().is_empty() && sim.st.lock().unwrap().reads.is_empty(), "nichts am Gerät");
    let t = c.tick().await;
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(sma_writes(&sim), vec![(16, 40149, -1100), (16, 40151, 802)]);
    // Gleicher Sollwert wieder: kein neuer Schritt vor dem Takt.
    sim.clear_writes();
    sim.advance(1000.0);
    c.apply_setpoint("gridSetpointW", &json!(3000.0), &json!("eos"), &json!({})).await;
    c.tick().await;
    assert!(sim.writes().is_empty(), "{:?}", sim.writes());
    // Nur „kein Netzladen“ ändert sich: das macht den Schritt fällig.
    sim.advance(1000.0);
    c.apply_setpoint("gridSetpointW", &json!(3000.0), &json!("eos"), &json!({"noGridCharge": true})).await;
    c.tick().await;
    assert!(!sim.writes().is_empty(), "noGridCharge geändert, aber kein Schritt");
}

#[tokio::test]
async fn sma_band_laesst_das_geraet_selbst_regeln() {
    // Sollwert im Band (±300 W, z. B. 0 W oder −40 W): ohne Besitz nichts, mit Besitz einmal 803, danach Ruhe.
    let sim = sma_sim();
    let c = sma_core(&sim);
    for sp in [0.0, -40.0, 250.0] {
        let r = apply(&c, sp).await;
        assert_eq!(r["ok"], true, "{sp}: {r}");
    }
    assert!(sim.writes().is_empty(), "{:?}", sim.writes());
    assert!(!c.owns());
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    sim.clear_writes();
    ticks(&c, &sim, 18, 60000.0, Some(0.0)).await;
    let w = sma_writes(&sim);
    assert_eq!(w.iter().filter(|(_, a, _)| *a == 40151).collect::<Vec<_>>(), vec![&(16, 40151, 803)], "{w:?}");
    assert_eq!(w.last(), Some(&(16, 40151, 803)), "Rückgabe an das Gerät, danach kein 0-W-Takten: {w:?}");
    // Wieder außerhalb des Bands: Freigabe einmal neu.
    sim.clear_writes();
    ticks(&c, &sim, 2, 60000.0, Some(3000.0)).await;
    assert_eq!(sma_writes(&sim).iter().filter(|(_, a, _)| *a == 40151).count(), 1, "{:?}", sma_writes(&sim));
}

#[tokio::test]
async fn sma_not_halt_einmal_803_dann_keine_writes() {
    let sim = sma_sim();
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    sim.clear_writes();
    sim.set_halted(true);
    let r = c.release("emergency_stop").await;
    // 803 ist nicht rücklesbar: angenommen, aber nicht bestätigt.
    assert_eq!((&r["ok"], &r["release"]), (&json!(true), &json!("unconfirmed")), "{r}");
    assert_eq!(sma_writes(&sim), vec![(16, 40151, 803)], "im Not-Halt nur die Freigabe zurück");
    sim.clear_writes();
    ticks(&c, &sim, 10, 30000.0, Some(3000.0)).await;
    assert!(sim.writes().is_empty(), "nach dem Not-Halt nichts mehr: {:?}", sim.writes());
    assert!(c.owns(), "unbestätigt: die Rücknahme bleibt fällig");
    // Derselbe Not-Halt sendet nicht doppelt; ein erneuter Druck: `nothalt_neue_treiber.rs`.
    c.release("emergency_stop").await;
    assert!(sim.writes().is_empty());
}

#[tokio::test]
async fn sma_herunterfahren_803_als_erster_write() {
    let sim = sma_sim();
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    sim.clear_writes();
    sim.st.lock().unwrap().reads.clear();
    let r = c.release("shutdown").await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(sma_writes(&sim), vec![(16, 40151, 803)], "nur 803, ohne Rücklesen davor");
    assert!(sim.st.lock().unwrap().reads.is_empty(), "{:?}", sim.st.lock().unwrap().reads);
    assert!(sim.writes().iter().all(|w| w.action == "autoRestore"), "{:?}", sim.writes());
    assert!(!c.owns());
    // Nicht übernommen: Herunterfahren schreibt nichts.
    let sim = sma_sim();
    let c = sma_core(&sim);
    assert_eq!(c.release("shutdown").await["ok"], true);
    assert!(sim.writes().is_empty());
}

#[tokio::test]
async fn sma_lese_modus_schreibt_nichts_und_uebernimmt_nicht() {
    let sim = sma_sim();
    sim.st.lock().unwrap().read_only = true;
    let c = sma_core(&sim);
    let r = apply(&c, 3000.0).await;
    assert_ne!(r["ok"], true, "{r}");
    assert!(!c.owns(), "sicher nicht gesendet: Besitz zurückgenommen");
    sma_seconds(&c, &sim, 300, Some(3000.0)).await;
    assert!(sim.writes().is_empty());
    assert!(!c.owns());
    let n = sim.st.lock().unwrap().submits;
    assert!(n <= 300 / 50 + 2, "Versuche im Regeltakt, nicht jede Sekunde: {n}");
    assert_ne!(sim.store()["saved"]["enableWritten"], true, "nie gesendet: keine Rücknahme fällig");
    assert_ne!(sim.store()["budget"]["n"], 1, "nie gesendet: Tagesgrenze unberührt");
    let img = &sim.st.lock().unwrap().img;
    assert_eq!((u32_of(img, 40151), u32_of(img, 40149)), (SMA_NAN_U32, SMA_NAN_S32), "Gerät unberührt");
}

#[tokio::test]
async fn sma_tagesgrenze_mit_reserve_fuer_803() {
    // Übernahme nur, wenn 802 und das spätere 803 in die Tagesgrenze passen; nicht einmal der Sollwert geht sonst raus.
    for budget in [0, 1] {
        let sim = sma_sim();
        sim.cfg.lock().unwrap()["controlWrite"]["gridSetpointW"]["batteryLoop"]["configWritesPerDay"] = json!(budget);
        let c = sma_core(&sim);
        assert_ne!(apply(&c, 3000.0).await["ok"], true, "{budget}");
        assert!(sim.writes().is_empty(), "{budget}: {:?}", sim.writes());
    }
    // Genau 2: Übernahme, und die Rückgabe geht trotz voller Grenze raus.
    let sim = sma_sim();
    sim.cfg.lock().unwrap()["controlWrite"]["gridSetpointW"]["batteryLoop"]["configWritesPerDay"] = json!(2);
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    // Band: 803 (zweiter Write des Tages); danach wieder außerhalb: kein Sollwert, keine Freigabe.
    ticks(&c, &sim, 18, 60000.0, Some(0.0)).await;
    assert_eq!(sma_writes(&sim).last(), Some(&(16, 40151, 803)));
    sim.clear_writes();
    ticks(&c, &sim, 3, 60000.0, Some(3000.0)).await;
    assert!(sim.writes().is_empty(), "Grenze verbraucht: {:?}", sim.writes());
    // Ein Not-Halt-803 wird nie von der Grenze unterdrückt.
    let sim = sma_sim();
    sim.cfg.lock().unwrap()["controlWrite"]["gridSetpointW"]["batteryLoop"]["configWritesPerDay"] = json!(2);
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    sim.cfg.lock().unwrap()["controlWrite"]["gridSetpointW"]["batteryLoop"]["configWritesPerDay"] = json!(0);
    sim.clear_writes();
    sim.set_halted(true);
    assert_eq!(c.release("emergency_stop").await["ok"], true);
    assert_eq!(sma_writes(&sim), vec![(16, 40151, 803)]);
}

#[tokio::test]
async fn sma_wiedereintritt_und_neustart_pruefen_41195_neu() {
    // Nach dem Band (Gerät regelt selbst, Besitz bleibt) wird das Zeitlimit vor der nächsten Freigabe neu gelesen.
    let sim = sma_sim();
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    ticks(&c, &sim, 18, 60000.0, Some(0.0)).await;
    assert_eq!(sma_writes(&sim).last(), Some(&(16, 40151, 803)));
    put32(&mut sim.st.lock().unwrap().img, 41195, 100);
    sim.clear_writes();
    ticks(&c, &sim, 3, 60000.0, Some(3000.0)).await;
    assert!(!sma_writes(&sim).contains(&(16, 40151, 802)), "{:?}", sma_writes(&sim));
    assert!(
        c.status()["error"].as_str().is_some_and(|e| e.contains("41195"))
            || c.status()["blockedReason"].as_str().is_some_and(|e| e.contains("41195")),
        "{}",
        c.status()
    );
    // Neustart von DVhub mit gespeichertem Besitz: vor der neuen Freigabe ebenfalls neu gelesen.
    let sim = sma_sim();
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    sim.st.lock().unwrap().store["saved"]["enableRun"] = json!("früherer-lauf");
    put32(&mut sim.st.lock().unwrap().img, 41195, 100);
    let c = sma_core(&sim);
    sim.clear_writes();
    ticks(&c, &sim, 3, 60000.0, Some(3000.0)).await;
    assert!(!sma_writes(&sim).contains(&(16, 40151, 802)), "nach Neustart: {:?}", sma_writes(&sim));
}

#[tokio::test]
async fn sma_freigabe_unklar_oder_abgelehnt() {
    // Unklar: Das Gerät führt 802 aus, die Antwort geht verloren. Zählt gegen die Tagesgrenze, Rücknahme bleibt fällig,
    // kein blindes Wiederholen; ob der Akku folgt, entscheidet die Plausibilität.
    let sim = sma_sim();
    sim.st.lock().unwrap().uncertain = Some(Box::new(|w| w.address == 40151 && w.words == [0, 802]));
    let c = sma_core(&sim);
    apply(&c, 3000.0).await;
    sim.st.lock().unwrap().uncertain = None;
    assert_eq!(sim.store()["budget"]["n"], 1, "unklar zählt");
    assert_eq!(sim.store()["saved"]["enableWritten"], true, "Rücknahme bleibt fällig");
    sma_seconds(&c, &sim, 600, Some(3000.0)).await;
    assert_eq!(sma_writes(&sim).iter().filter(|x| **x == (16, 40151, 802)).count(), 1, "nicht wiederholt: {:?}", sma_writes(&sim));
    assert!(c.owns(), "Akku folgt: bleibt in Führung");
    // Abgelehnt (Exception): sicher nicht ausgeführt → keine Rücknahme fällig, Grenze unberührt.
    let sim = sma_sim();
    sim.st.lock().unwrap().refuse = Some(Box::new(|w| (w.address == 40151 && w.words == [0, 802]).then_some(2)));
    let c = sma_core(&sim);
    assert_ne!(apply(&c, 3000.0).await["ok"], true);
    assert_ne!(sim.store()["saved"]["enableWritten"], true);
    assert_ne!(sim.store()["budget"]["n"], 1);
    sim.st.lock().unwrap().refuse = None;
    sim.clear_writes();
    assert_eq!(c.release("shutdown").await["ok"], true);
    assert!(!sma_writes(&sim).contains(&(16, 40151, 803)), "kein unnötiges 803: {:?}", sma_writes(&sim));
}

#[tokio::test]
async fn sma_sperre_vor_dem_803_gespeichert() {
    // Bleibt das 803 des Rücktritts in der Schlange hängen (Absturz, Abbruch), steht die Sperre schon im Speicher.
    let sim = sma_sim_full(sma_image(2507, 600), false);
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    sim.st.lock().unwrap().hang = Some(Box::new(|w| w.address == 40151 && w.words == [0, 803]));
    let mut hung = false;
    for _ in 0..600 {
        sim.advance(1000.0);
        // `apply` taktet selbst mit: beides unter die Zeitgrenze, sonst wartet der Test ewig auf das hängende 803.
        let step = async {
            apply(&c, 3000.0).await;
            c.tick().await
        };
        if tokio::time::timeout(std::time::Duration::from_millis(50), step).await.is_err() {
            hung = true;
            break;
        }
    }
    assert!(hung, "Rücktritt nie erreicht");
    assert_eq!(sim.store()["lockout"]["reason"], SMA_NOT_FOLLOWING, "{}", sim.store());
    assert_eq!(sim.store()["saved"]["enableWritten"], true, "803 bleibt fällig");
    // „Neustart“: neue Instanz übernimmt nicht, sondern gibt zurück (803).
    sim.st.lock().unwrap().hang = None;
    let c = sma_core(&sim);
    sim.clear_writes();
    sma_seconds(&c, &sim, 120, Some(3000.0)).await;
    assert_eq!(sma_writes(&sim), vec![(16, 40151, 803)], "{:?}", sma_writes(&sim));
}

#[tokio::test]
async fn sma_profilwechsel_vor_dem_write_geprueft() {
    // Während der Übernahme wird auf ein Profil ohne Schreibziel gewechselt (Schalter bleiben an): keine Freigabe mehr.
    for change in ["emulate", "enabled", "weg"] {
        let sim = sma_sim();
        sim.st.lock().unwrap().on_write = Some((
            40149,
            0,
            Box::new(move |cfg: &mut Value, _: &mut Image| match change {
                "emulate" => cfg["controlWrite"]["gridSetpointW"]["emulate"] = json!("sungrow-ems"),
                "enabled" => cfg["controlWrite"]["gridSetpointW"]["enabled"] = json!(false),
                _ => {
                    cfg["controlWrite"].as_object_mut().unwrap().remove("gridSetpointW");
                }
            }),
        ));
        let c = sma_core(&sim);
        apply(&c, 3000.0).await;
        assert_eq!(sma_writes(&sim), vec![(16, 40149, -1100)], "{change}");
    }
}

#[tokio::test]
async fn sma_abweichung_nur_ununterbrochen() {
    // Eine Abweichung, dann 6 min ohne Prüfung (Akku voll): danach zählt das Fenster neu, kein sofortiger Rücktritt.
    let sim = sma_sim_full(sma_image(2507, 600), false);
    let c = sma_core(&sim);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    sma_seconds(&c, &sim, 120, Some(3000.0)).await;
    sim.st.lock().unwrap().world.soc = 100.0;
    sma_seconds(&c, &sim, 360, Some(3000.0)).await;
    sim.st.lock().unwrap().world.soc = 50.0;
    sma_seconds(&c, &sim, 150, Some(3000.0)).await;
    assert!(!sma_writes(&sim).contains(&(16, 40151, 803)), "{:?}", sma_writes(&sim));
    // Danach ununterbrochen: Rücktritt.
    sma_seconds(&c, &sim, 400, Some(3000.0)).await;
    assert!(sma_writes(&sim).contains(&(16, 40151, 803)));
}

/// Bedingung (a) für die hingenommenen Grenzen: Nach Schalter-aus und beim Herunterfahren ist der letzte Write
/// immer 803 – auch wenn die Antwort auf 802 nie kam (Absicht vor dem Senden gespeichert).
#[tokio::test]
async fn sma_letzter_write_ist_immer_803() {
    for how in ["aus", "shutdown", "aus_unklar", "shutdown_unklar"] {
        let sim = sma_sim();
        if how.ends_with("unklar") {
            sim.st.lock().unwrap().uncertain = Some(Box::new(|w| w.words == [0, 802]));
        }
        let c = sma_core(&sim);
        apply(&c, 3000.0).await;
        sim.st.lock().unwrap().uncertain = None;
        if how.starts_with("aus") {
            sim.cfg.lock().unwrap()["sma"]["alleinigerSteuerer"] = json!(false);
            sma_seconds(&c, &sim, 5, Some(3000.0)).await;
        } else {
            c.release("shutdown").await;
        }
        assert_eq!(sma_writes(&sim).last(), Some(&(16, 40151, 803)), "{how}: {:?}", sma_writes(&sim));
        if how.starts_with("aus") {
            let n = sma_writes(&sim).len();
            sma_seconds(&c, &sim, 120, Some(3000.0)).await;
            assert_eq!(sma_writes(&sim).len(), n, "{how}: danach nichts mehr");
        }
    }
}

/// Reiner Batterie-Wechselrichter mit eigenen, von außen verstellbaren Grenzen (Laden, Entladen in W).
fn sma_begrenzt(caps: &Arc<std::sync::Mutex<(f64, f64)>>, soc: f64) -> Arc<Sim> {
    let k = Arc::clone(caps);
    let sim = Sim::new(
        sma_speedwire::NAME,
        "batteryLoop",
        sma_opts(),
        sma_image(2507, 600),
        World { load: 1000.0, pv: 0.0, soc, ..World::default() },
        Some(Box::new(move |img, w| {
            let (cha, dis) = *k.lock().unwrap();
            let want = if u32_of(img, 40151) == 802 { -(s32_of(img, 40149) as f64) } else { w.pv - w.load };
            w.battery_w = want.clamp(-dis, cha);
            w.grid_w = w.load - w.pv + w.battery_w;
        })),
    );
    sim.cfg.lock().unwrap()["sma"] = json!({"controlEnabled": true, "alleinigerSteuerer": true});
    sim
}

fn sma_count(sim: &Sim, act: i64) -> usize {
    sma_writes(sim).iter().filter(|x| **x == (16, 40151, act)).count()
}

#[tokio::test]
async fn sma_typ_nur_belegte_sbs_werden_gesteuert() {
    // Alles außer der Positivliste bleibt nur lesend, auch mit beiden Schaltern: Smart Energy, SBS 1.5–2.5, Unbekanntes.
    for (name, class, typ) in [
        ("STP 5.0 SE", 8009, 19048),
        ("STP 10.0 SE", 8009, 19051),
        ("SBS 2.5", 8007, 9326),
        ("unbekannter Batterie-WR", 8007, 12345),
        ("Hybrid mit SBS-Typ", 8009, 9358),
        ("PV-WR", 8001, 9344),
        ("Klasse NaN", SMA_NAN_U32, 9358),
        ("Typ NaN", 8007, SMA_NAN_U32),
    ] {
        let sim = sma_sim();
        put32(&mut sim.st.lock().unwrap().img, 30051, class);
        put32(&mut sim.st.lock().unwrap().img, 30053, typ);
        let c = sma_core(&sim);
        sma_seconds(&c, &sim, 900, Some(3000.0)).await;
        sma_seconds(&c, &sim, 300, Some(-6000.0)).await;
        assert!(sim.writes().is_empty(), "{name}: {:?}", sim.writes());
        assert!(!c.owns(), "{name}");
        let br = c.status()["blockedReason"].as_str().unwrap_or("").to_string();
        assert!(br.contains("nur lesend") && br.contains("30053"), "{name}: {br}");
    }
    // Typenschild nicht lesbar: ebenso.
    let mut i = sma_image(2507, 600);
    for a in 30051..30055 {
        i.holding.remove(&a);
    }
    let sim = sma_sim_with(i);
    let c = sma_core(&sim);
    sma_seconds(&c, &sim, 300, Some(3000.0)).await;
    assert!(sim.writes().is_empty(), "{:?}", sim.writes());
    assert!(c.status()["blockedReason"].as_str().is_some_and(|b| b.contains("nur lesend")), "{}", c.status());
    // Belegte Typen (SMA-Liste SBS3.7–6.0-10).
    for typ in [9356, 9358, 9359, 9360, 9361, 9362] {
        let sim = sma_sim();
        put32(&mut sim.st.lock().unwrap().img, 30053, typ);
        let c = sma_core(&sim);
        assert_eq!(apply(&c, 3000.0).await["ok"], true, "{typ}");
        assert_eq!(sma_count(&sim, 802), 1, "{typ}");
        assert_eq!(c.status()["device"]["deviceType"], typ, "{}", c.status());
    }
}

#[tokio::test]
async fn sma_typ_alte_freigabe_an_falschem_geraet_nur_zurueckgeben() {
    // Freigabe aus einem früheren Lauf, das Gerät ist aber ein Smart Energy: einmal 803, sonst nichts.
    let sim = sma_sim();
    assert_eq!(apply(&sma_core(&sim), 3000.0).await["ok"], true);
    sim.st.lock().unwrap().store["saved"]["enableRun"] = json!("früherer-lauf");
    put32(&mut sim.st.lock().unwrap().img, 30051, 8009);
    put32(&mut sim.st.lock().unwrap().img, 30053, 19051);
    sim.clear_writes();
    let c = sma_core(&sim);
    sma_seconds(&c, &sim, 600, Some(3000.0)).await;
    assert_eq!(sma_writes(&sim), vec![(16, 40151, 803)]);
    assert!(!c.owns());
}

#[tokio::test]
async fn sma_zu_wenig_leistung_gibt_zurueck_und_versucht_neu() {
    // Eigene Reserve des Geräts bzw. gedrosseltes Laden: gesunde Anlagen, keine Dauersperre.
    for (name, cha, dis, soc, sp) in [("Reserve", 5000.0, 0.0, 20.0, -2000.0), ("gedrosselt", 400.0, 5000.0, 94.0, 5000.0)] {
        let caps = Arc::new(std::sync::Mutex::new((cha, dis)));
        let sim = sma_begrenzt(&caps, soc);
        let c = sma_core(&sim);
        sma_seconds(&c, &sim, 900, Some(sp)).await;
        assert!(c.status()["lockout"].is_null(), "{name}: Dauersperre {}", c.status()["lockout"]);
        assert_eq!((sma_count(&sim, 802), sma_count(&sim, 803)), (1, 1), "{name}: einmal zurück, dann warten: {:?}", sma_writes(&sim));
        assert!(!c.owns(), "{name}: in der Pause führt DVhub den Akku nicht");
        assert!(c.status()["blockedReason"].as_str().is_some_and(|b| b.contains("neuer Versuch")), "{name}: {}", c.status());
        // Das Gerät gibt wieder frei: DVhub übernimmt von selbst und bleibt.
        *caps.lock().unwrap() = (5000.0, 5000.0);
        sma_seconds(&c, &sim, 3600, Some(sp)).await;
        assert_eq!((sma_count(&sim, 802), sma_count(&sim, 803)), (2, 1), "{name}: {:?}", sma_writes(&sim));
        assert!(c.owns(), "{name}");
    }
}

#[tokio::test]
async fn sma_zu_wenig_leistung_sperrt_nie_dauerhaft() {
    // 24 h ohne Entladung (z. B. eigene Reserve): 15, 30, 60, dann höchstens alle 120 min ein Versuch, nie eine Sperre.
    let caps = Arc::new(std::sync::Mutex::new((5000.0, 0.0)));
    let sim = sma_begrenzt(&caps, 50.0);
    let c = sma_core(&sim);
    let (mut starts, mut n) = (Vec::new(), 0);
    for t in 0..24 * 3600 {
        sma_seconds(&c, &sim, 1, Some(-2000.0)).await;
        if sma_count(&sim, 802) > n {
            n = sma_count(&sim, 802);
            starts.push(f64::from(t) / 60.0);
        }
        assert!(c.status()["lockout"].is_null(), "nach {t} s gesperrt: {}", c.status()["lockout"]);
    }
    let gaps: Vec<f64> = starts.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(starts.len() >= 10, "versucht weiter: {starts:?}");
    assert!(gaps[3..].iter().all(|g| (120.0..135.0).contains(g)), "alle 2 h: {gaps:?}");
    // Nach dem Ende der Störung geht es ohne Zutun weiter.
    *caps.lock().unwrap() = (5000.0, 5000.0);
    sma_seconds(&c, &sim, 2 * 3600 + 900, Some(-2000.0)).await;
    assert!(c.owns(), "{}", c.status());
}

#[tokio::test]
async fn sma_pause_gilt_je_richtung() {
    // Leerer Akku: Entladen pausiert, Laden geht trotzdem; danach ist die Entladepause noch da.
    let caps = Arc::new(std::sync::Mutex::new((5000.0, 0.0)));
    let sim = sma_begrenzt(&caps, 50.0);
    let c = sma_core(&sim);
    sma_seconds(&c, &sim, 420, Some(-2000.0)).await;
    assert_eq!((sma_count(&sim, 802), sma_count(&sim, 803)), (1, 1), "{:?}", sma_writes(&sim));
    sim.clear_writes();
    sma_seconds(&c, &sim, 120, Some(3000.0)).await;
    assert_eq!(sma_count(&sim, 802), 1, "Laden in der Entladepause: {} {:?}", c.status(), sma_writes(&sim));
    assert!(sim.world().battery_w > 1000.0, "lädt: {}", sim.world().battery_w);
    // Zurück auf Entladen, die Pause läuft noch: Rückgabe, kein Entladeversuch.
    sma_seconds(&c, &sim, 120, Some(-2000.0)).await;
    assert_eq!((sma_count(&sim, 802), sma_count(&sim, 803)), (1, 1), "{:?}", sma_writes(&sim));
    assert!(sma_writes(&sim).iter().all(|w| w.1 != 40149 || w.2 <= 0), "kein Entladen: {:?}", sma_writes(&sim));
}

#[tokio::test]
async fn sma_abgelehntes_803_alle_45_s() {
    // Schalter aus, kein Sollwert mehr, Sperre: ein abgelehntes 803 geht nicht in jedem Takt neu hinaus.
    for how in ["schalter", "ziel", "sperre", "sollwerte"] {
        let sim = if how == "sperre" { sma_sim_full(sma_image(2507, 600), false) } else { sma_sim() };
        let c = sma_core(&sim);
        sma_seconds(&c, &sim, 60, Some(3000.0)).await;
        sim.st.lock().unwrap().refuse = Some(Box::new(|w| (w.words == [0, 803]).then_some(4)));
        let mut sp = Some(3000.0);
        match how {
            "schalter" => sim.cfg.lock().unwrap()["sma"]["controlEnabled"] = json!(false),
            "ziel" => {
                c.request_release();
                sp = None;
            }
            "sperre" => sma_seconds(&c, &sim, 300, sp).await,
            _ => {
                sim.st.lock().unwrap().no_battery = true;
            }
        }
        sim.clear_writes();
        for i in 0..450 {
            // „sollwerte“: der Sollwert ändert sich jede Sekunde und macht jeden Takt fällig.
            sma_seconds(&c, &sim, 1, if how == "sollwerte" { Some(3000.0 + f64::from(i)) } else { sp }).await;
        }
        let n = sma_count(&sim, 803);
        assert!((9..=11).contains(&n), "{how}: {n} Versuche in 450 s");
        sim.st.lock().unwrap().refuse = None;
        sim.clear_writes();
        sma_seconds(&c, &sim, 60, sp).await;
        assert_eq!(sma_count(&sim, 803), 1, "{how}: {:?}", sma_writes(&sim));
    }
    // Not-Halt und Herunterfahren warten nicht auf die 45 s.
    for reason in ["emergency_stop", "shutdown"] {
        let sim = sma_sim();
        let c = sma_core(&sim);
        sma_seconds(&c, &sim, 60, Some(3000.0)).await;
        sim.st.lock().unwrap().refuse = Some(Box::new(|w| (w.words == [0, 803]).then_some(4)));
        c.request_release();
        sma_seconds(&c, &sim, 2, None).await;
        sim.st.lock().unwrap().refuse = None;
        sim.clear_writes();
        sim.set_halted(reason == "emergency_stop");
        assert_eq!(c.release(reason).await["ok"], true, "{reason}");
        assert_eq!(sma_count(&sim, 803), 1, "{reason}");
    }
}

#[tokio::test]
async fn sma_pause_gilt_ueber_neustart_und_endet_mit_dem_schalter() {
    let caps = Arc::new(std::sync::Mutex::new((5000.0, 0.0)));
    let sim = sma_begrenzt(&caps, 50.0);
    let c = sma_core(&sim);
    sma_seconds(&c, &sim, 500, Some(-2000.0)).await;
    assert_eq!(sma_count(&sim, 803), 1, "{:?}", sma_writes(&sim));
    *caps.lock().unwrap() = (5000.0, 5000.0);
    sim.clear_writes();
    let c = sma_core(&sim);
    sma_seconds(&c, &sim, 300, Some(-2000.0)).await;
    assert!(sim.writes().is_empty(), "Pause nach Neustart vergessen: {:?}", sim.writes());
    sim.cfg.lock().unwrap()["sma"]["controlEnabled"] = json!(false);
    sma_seconds(&c, &sim, 2, Some(-2000.0)).await;
    sim.cfg.lock().unwrap()["sma"]["controlEnabled"] = json!(true);
    sma_seconds(&c, &sim, 120, Some(-2000.0)).await;
    assert_eq!(sma_count(&sim, 802), 1, "Aus und Ein beendet die Pause: {:?}", sma_writes(&sim));
}

#[tokio::test]
async fn sma_verlorenes_803_vor_der_pause_zaehlt_nicht_als_fehlschlag() {
    // Das 803 kommt mehrmals nicht an: DVhub holt es nach, es bleibt aber bei einem Fehlschlag und der ersten Pause.
    let caps = Arc::new(std::sync::Mutex::new((5000.0, 0.0)));
    let sim = sma_begrenzt(&caps, 50.0);
    let lost = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let l = Arc::clone(&lost);
    sim.st.lock().unwrap().refuse =
        Some(Box::new(move |w| (w.words == [0, 803] && l.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 6).then_some(11)));
    let c = sma_core(&sim);
    sma_seconds(&c, &sim, 900, Some(-2000.0)).await;
    assert_eq!(lost.load(std::sync::atomic::Ordering::SeqCst), 7, "nachgeholt: {:?}", sma_writes(&sim));
    assert!(c.status()["lockout"].is_null(), "{}", c.status());
    assert_eq!(c.status()["kept"]["discharge"]["fails"].as_f64(), Some(1.0), "{}", c.status());
    assert_eq!(sma_writes(&sim).last(), Some(&(16, 40151, 803)));
    assert!(!c.owns());
}

#[tokio::test]
async fn sma_pendeln_um_das_band_schont_die_freigabe() {
    // (a) um die Bandgrenze, (b) zwischen klar innen und klar außen.
    for (hi, lo) in [(310.0, 290.0), (2000.0, 0.0)] {
        let sim = sma_sim();
        let c = sma_core(&sim);
        for i in 0..240 {
            sma_seconds(&c, &sim, 15, Some(if i % 2 == 0 { hi } else { lo })).await;
        }
        let n = sma_writes(&sim).iter().filter(|(_, a, _)| *a == 40151).count();
        assert!(n <= 10, "{hi}/{lo}: {n} Freigabe-Writes in einer Stunde");
        sma_seconds(&c, &sim, 120, Some(3000.0)).await;
        assert!(c.owns(), "{hi}/{lo}: danach steuert DVhub wieder");
    }
}

#[tokio::test]
async fn sma_band_hysterese_und_mindestdauer() {
    let sim = sma_sim();
    let c = sma_core(&sim);
    sma_seconds(&c, &sim, 60, Some(3000.0)).await;
    // Mindestdauer: 14 min nach der Freigabe noch keine Rückgabe wegen des Bands, danach schon.
    sma_seconds(&c, &sim, 13 * 60, Some(0.0)).await;
    assert_eq!(sma_count(&sim, 803), 0, "{:?}", sma_writes(&sim));
    // Hysterese: 200 W (über der halben Bandbreite) hält die Führung, 100 W gibt zurück.
    sma_seconds(&c, &sim, 600, Some(200.0)).await;
    assert_eq!(sma_count(&sim, 803), 0, "{:?}", sma_writes(&sim));
    sma_seconds(&c, &sim, 60, Some(100.0)).await;
    assert_eq!(sma_count(&sim, 803), 1, "{:?}", sma_writes(&sim));
    // Ohne Führung reichen 200 W nicht für eine Übernahme.
    sma_seconds(&c, &sim, 600, Some(200.0)).await;
    assert_eq!(sma_count(&sim, 802), 1, "{:?}", sma_writes(&sim));
    // Fehlende Messwerte geben sofort zurück, nicht erst nach der Mindestdauer.
    let sim = sma_sim();
    let c = sma_core(&sim);
    sma_seconds(&c, &sim, 60, Some(3000.0)).await;
    sim.st.lock().unwrap().no_battery = true;
    sma_seconds(&c, &sim, 60, Some(3000.0)).await;
    assert_eq!(sma_count(&sim, 803), 1, "{:?}", sma_writes(&sim));
}

#[tokio::test]
async fn sma_zwei_verlorene_sollwerte_in_folge() {
    // Der Sollwert erreicht das Gerät zweimal nicht: Wiederholung im Auffrischtakt, keine Rückgabe, keine neue Freigabe.
    let sim = sma_sim();
    let c = sma_core(&sim);
    sma_seconds(&c, &sim, 120, Some(3000.0)).await;
    let lost = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let l = Arc::clone(&lost);
    sim.st.lock().unwrap().refuse =
        Some(Box::new(move |w| (w.address == 40149 && l.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2).then_some(11)));
    let t0 = sim.st.lock().unwrap().mono;
    while lost.load(std::sync::atomic::Ordering::SeqCst) < 3 {
        sma_seconds(&c, &sim, 1, Some(3000.0)).await;
        assert!(sim.st.lock().unwrap().mono - t0 < 200_000.0, "dritter Versuch zu spät");
    }
    // Auffrischen + zwei Wiederholungen, je Auffrischtakt + Host-Takt.
    assert!(sim.st.lock().unwrap().mono - t0 <= 3.0 * 46_000.0 + 1000.0);
    assert!(c.owns() && c.status()["lockout"].is_null());
    assert_eq!((sma_count(&sim, 802), sma_count(&sim, 803)), (1, 0), "{:?}", sma_writes(&sim));
}

#[tokio::test]
async fn sma_von_null_auf_entladen_beginnt_die_folgezeit_neu() {
    // 0 W hat keine Richtung: eine Messung von vor dem Entladebefehl zählt nicht gegen ihn (`0.0.signum()` ist +1).
    let caps = Arc::new(std::sync::Mutex::new((5000.0, 0.0)));
    let sim = sma_begrenzt(&caps, 50.0);
    let c = sma_core(&sim);
    for _ in 0..120 {
        sim.advance(1000.0);
        c.apply_setpoint("gridSetpointW", &json!(3000.0), &json!("eos"), &json!({"noGridCharge": true})).await;
        c.tick().await;
    }
    assert!(sma_writes(&sim).iter().filter(|w| w.1 == 40149).all(|w| w.2 == 0), "nur 0 W: {:?}", sma_writes(&sim));
    let at = sim::NOW + sim.st.lock().unwrap().mono;
    sim.st.lock().unwrap().world.battery_at = Some(at);
    sma_seconds(&c, &sim, 700, Some(-3000.0)).await;
    assert!(sma_writes(&sim).iter().any(|w| w.1 == 40149 && w.2 > 0), "Entladen befohlen: {:?}", sma_writes(&sim));
    assert_eq!(sma_count(&sim, 803), 0, "alte Messung zählt: {:?}", sma_writes(&sim));
}

/// P2-5: Der SBS liefert keinen PV-Wert (30773/30961 fehlen in seiner Liste), damit auch keine Hauslast. Überschuss und
/// Restlast ergeben sich aus Netz und Akku (Last − PV = Netz − Akku).
#[tokio::test]
async fn sma_ohne_pv_und_lastwert_gelten_die_grenzen_trotzdem() {
    let anlage = |pv: f64, load: f64| {
        let sim = Sim::new(
            sma_speedwire::NAME,
            "batteryLoop",
            sma_opts(),
            sma_image(2507, 600),
            World { load: f64::NAN, pv: f64::NAN, soc: 50.0, ..World::default() },
            Some(Box::new(move |img, w| {
                w.battery_w = if u32_of(img, 40151) == 802 { -(s32_of(img, 40149) as f64) } else { pv - load };
                w.grid_w = load - pv + w.battery_w;
            })),
        );
        sim.cfg.lock().unwrap()["sma"] = json!({"controlEnabled": true, "alleinigerSteuerer": true});
        sim
    };
    // „Nur PV laden“ bei 2 kW Überschuss: lädt mit dem Überschuss, nie mehr.
    let sim = anlage(3000.0, 1000.0);
    let c = sma_core(&sim);
    for _ in 0..600 {
        sim.advance(1000.0);
        c.apply_setpoint("gridSetpointW", &json!(3000.0), &json!("eos"), &json!({"noGridCharge": true})).await;
        c.tick().await;
    }
    let w = sma_writes(&sim);
    assert!(w.iter().filter(|x| x.1 == 40149).all(|x| x.2 == -2000), "Überschuss 2000 W: {w:?}");
    // Ohne Überschuss: kein Netzladen.
    let sim = anlage(0.0, 1000.0);
    let c = sma_core(&sim);
    for _ in 0..600 {
        sim.advance(1000.0);
        c.apply_setpoint("gridSetpointW", &json!(3000.0), &json!("eos"), &json!({"noGridCharge": true})).await;
        c.tick().await;
    }
    assert!(sma_writes(&sim).iter().filter(|x| x.1 == 40149).all(|x| x.2 == 0), "{:?}", sma_writes(&sim));
    // „Nur Last decken“ (Einspeisung gesperrt): entlädt höchstens die Restlast, speist nie aus dem Akku ein.
    let sim = anlage(0.0, 1500.0);
    sim.st.lock().unwrap().feed_in_blocked = true;
    let c = sma_core(&sim);
    sma_seconds(&c, &sim, 600, Some(-3000.0)).await;
    let w = sma_writes(&sim);
    assert!(w.iter().filter(|x| x.1 == 40149).all(|x| x.2 == 1500), "Restlast 1500 W: {w:?}");
}

// ------------------------------------------------- Gemeinsamer Regler: GoodWe ET, SOFAR HYD, AlphaESS, Solis --
// Messwerte wie in test/battery-actuators-vendors.test.js: Netz 1500 W Bezug, Hauslast 3000 W, kein PV, Akku ruht →
// Sollwert −2000 W ergibt Entladen 0,7 · 3500 = 2450 W.

use dvhub_actuators::battery_actuators::{RegulatedActuator, Vendor};
use dvhub_actuators::{alphaess_smile, foxess_h1, goodwe_et, sofar, solis};

fn img(pairs: &[(u32, i64)]) -> Image {
    let mut i = Image::default();
    for (a, v) in pairs {
        i.set(*a, *v);
    }
    i
}

fn reg_sim(emulate: &str, image: Image, opts: Value) -> Arc<Sim> {
    let w = World { load: 3000.0, pv: 0.0, soc: 60.0, battery_w: 0.0, grid_w: 1500.0, battery_at: None };
    Sim::new(emulate, "batteryActuator", opts, image, w, None)
}

fn reg(sim: &Arc<Sim>, v: Arc<dyn Vendor>) -> RegulatedActuator {
    RegulatedActuator::new(Arc::clone(sim) as Arc<dyn dvhub_actuators::battery_core::CoreDeps>, v)
}

async fn set(a: &RegulatedActuator, w: f64) -> Value {
    a.apply_setpoint("gridSetpointW", &json!(w), &json!("eos_optimization"), &json!({})).await
}

fn aw(sim: &Sim) -> Vec<(u8, u32, Vec<u16>)> {
    sim.writes().into_iter().map(|w| (w.fc, w.address, w.words)).collect()
}

fn set_world(sim: &Sim, f: impl FnOnce(&mut World)) {
    f(&mut sim.st.lock().unwrap().world);
}

#[tokio::test]
async fn goodwe_entladen_laden_band_und_fremdbetrieb() {
    let sim = reg_sim("goodwe-et", img(&[(47505, 10), (47511, 1), (47512, 0)]), json!({"maxPowerW": 10000}));
    let a = reg(&sim, Arc::new(goodwe_et::GoodweEt));
    let r = set(&a, -2000.0).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(aw(&sim), vec![(16, 47511, vec![0x0c, 2450])]);
    assert_eq!(a.status()["saved"], json!({"mode": 1, "set": 0}));
    sim.clear_writes();
    set_world(&sim, |w| {
        w.grid_w = -3000.0;
        w.pv = 3500.0;
        w.load = 500.0;
    });
    assert_eq!(set(&a, -1000.0).await["ok"], true);
    assert_eq!(aw(&sim), vec![(16, 47511, vec![0x0b, 1400])]);
    sim.clear_writes();
    assert_eq!(set(&a, -100.0).await["ok"], true);
    assert_eq!(aw(&sim), vec![(16, 47511, vec![1, 0])], "Band → genau Auto/0 zurück");
    assert!(!a.owns());
    // App: Import-AC (0x04) → keine Übernahme.
    let sim = reg_sim("goodwe-et", img(&[(47505, 10), (47511, 4), (47512, 0)]), json!({}));
    let a = reg(&sim, Arc::new(goodwe_et::GoodweEt));
    let r = set(&a, -2000.0).await;
    assert_eq!(r["error"], "goodwe-et_foreign_control", "{r}");
    assert!(sim.writes().is_empty());
}

#[tokio::test]
async fn goodwe_ohne_lebenszeichen_und_ablauf_des_sollwerts() {
    let sim = reg_sim("goodwe-et", img(&[(47505, 10), (47511, 1), (47512, 0)]), json!({}));
    let a = reg(&sim, Arc::new(goodwe_et::GoodweEt));
    set(&a, -2000.0).await;
    sim.clear_writes();
    set_world(&sim, |w| {
        w.grid_w = -2000.0;
        w.battery_w = -2450.0;
    });
    for _ in 0..3 {
        sim.advance(10000.0);
        set(&a, -2000.0).await;
        a.tick().await;
    }
    // Gleicher Befehl: alle 10 s aufgefrischt (GoodWe-Frist), nichts anderes.
    assert_eq!(aw(&sim), vec![(16, 47511, vec![0x0c, 2450]); 3]);
    sim.clear_writes();
    sim.advance(121_000.0);
    a.tick().await;
    assert_eq!(aw(&sim), vec![(16, 47511, vec![1, 0])], "Sollwert abgelaufen → zurück");
}

const SF_MODE: u32 = 0x1110;
const SF_TO: u32 = 0x1184;
const SF_PB: u32 = 0x1187;

fn sofar_image(mode: i64) -> Image {
    let mut i = img(&[(SF_MODE, mode), (SF_TO, 0), (SF_TO + 1, 0)]);
    for k in 0..6 {
        i.set(SF_PB + k, 0);
    }
    i
}

#[tokio::test]
async fn sofar_eintritt_nachfuehren_lebenszeichen_und_band() {
    let sim = reg_sim("sofar", sofar_image(0), json!({"keepaliveMs": 45000}));
    let a = reg(&sim, Arc::new(sofar::Sofar));
    assert_eq!(set(&a, -2000.0).await["ok"], true);
    let pas = |g: f64, b: f64| {
        sofar::passive_words(&json!({"command": if b < 0.0 {"discharge"} else {"charge"}, "powerW": b.abs(), "setpointW": g}))
    };
    assert_eq!(aw(&sim), vec![(16, SF_TO, vec![120, 1]), (16, SF_PB, pas(-2000.0, -2450.0)), (16, SF_MODE, vec![3])]);
    sim.clear_writes();
    // Lebenszeichen nach 45 s: derselbe Passiv-Block, Tor-Klasse keepalive.
    sim.advance(20000.0);
    a.tick().await;
    assert!(sim.writes().is_empty());
    sim.advance(26000.0);
    set(&a, -2000.0).await;
    let w = sim.writes();
    assert_eq!(w.iter().map(|w| (w.address, w.words.clone())).collect::<Vec<_>>(), vec![(SF_PB, pas(-2000.0, -2450.0))]);
    assert_eq!(w[0].action, "keepalive");
    sim.clear_writes();
    assert_eq!(set(&a, -40.0).await["ok"], true);
    assert_eq!(aw(&sim), vec![(16, SF_MODE, vec![0]), (16, SF_TO, vec![0, 0]), (16, SF_PB, vec![0; 6])]);
    for mode in [1, 2, 3, 4] {
        let sim = reg_sim("sofar", sofar_image(mode), json!({}));
        let a = reg(&sim, Arc::new(sofar::Sofar));
        assert_eq!(set(&a, -2000.0).await["error"], "sofar_foreign_control");
        assert!(sim.writes().is_empty());
    }
}

#[tokio::test]
async fn sofar_geraeteeigener_rueckfall_streng_nach_h8() {
    let sim = reg_sim("sofar", sofar_image(0), json!({"keepaliveMs": 45000}));
    let a = reg(&sim, Arc::new(sofar::Sofar));
    set(&a, -2000.0).await;
    sim.set(SF_MODE, 0);
    sim.set(SF_TO, 300); // Kunde: 300 s per App
    sim.clear_writes();
    sim.advance(31000.0);
    set(&a, -100.0).await;
    assert_eq!(aw(&sim), vec![(16, SF_PB, vec![0; 6])], "nur DVhubs Passiv-Block zurück");
    assert_eq!(sim.h(SF_TO), 300);
}

/// FoxESS H1: Remote-Block 44000–44002, PV 31002/31005, Netzfrequenz 31009 (Werkszustand: Enable `enable`, Timeout 3660).
fn fox_image(enable: i64) -> Image {
    img(&[(44000, enable), (44001, 3660), (44002, 0), (31002, 1000), (31005, 500), (31009, 5001)])
}

const AL_START: u32 = 0x0880;

fn alpha_image() -> Image {
    img(&[(0x0880, 0), (0x0881, 0), (0x0882, 32000), (0x0883, 0), (0x0884, 32000), (0x0885, 5), (0x0886, 0), (0x0887, 0), (0x0888, 0)])
}

/// Befund P1 03-aktoren (AlphaESS): Scheitert die Übernahme nach `START=1` beim Leistungs-Write, nimmt DVhub den selbst
/// gesetzten Startbefehl zurück (vorher: Besitz als „fremd“ verworfen, START=1 blieb stehen).
#[tokio::test]
async fn alphaess_teilfehler_bei_der_uebernahme_nimmt_den_startbefehl_zurueck() {
    let sim = reg_sim("alphaess-smile", alpha_image(), json!({}));
    let a = reg(&sim, Arc::new(alphaess_smile::AlphaessSmile));
    sim.st.lock().unwrap().refuse = Some(Box::new(|w| (w.address == 0x0881).then_some(4)));
    assert_ne!(set(&a, -2000.0).await["ok"], true);
    assert_eq!(sim.h(0x0880), 0, "START wieder 0");
    assert_eq!(sim.h(0x0885), 5, "Betriebsart des Kunden unverändert");
    sim.st.lock().unwrap().refuse = None;
    sim.clear_writes();
    assert_eq!(set(&a, -2000.0).await["ok"], true);
    sim.advance(60_000.0);
    a.tick().await;
    assert_eq!(aw(&sim).first(), Some(&(16, 0x0880, vec![1])), "{:?}", aw(&sim));
}

#[tokio::test]
async fn alphaess_dispatch_laden_band_und_fremdes_ems() {
    let sim = reg_sim("alphaess-smile", alpha_image(), json!({}));
    let a = reg(&sim, Arc::new(alphaess_smile::AlphaessSmile));
    assert_eq!(set(&a, -2000.0).await["ok"], true);
    assert_eq!(
        aw(&sim),
        vec![
            (16, 0x0880, vec![1]),
            (16, 0x0881, vec![0, 34450]),
            (16, 0x0887, vec![0, 300]),
            (16, 0x0886, vec![25]),
            (16, 0x0885, vec![2])
        ]
    );
    sim.clear_writes();
    set_world(&sim, |w| {
        w.grid_w = -3000.0;
        w.pv = 3500.0;
        w.load = 500.0;
    });
    assert_eq!(set(&a, -1000.0).await["ok"], true);
    assert_eq!(aw(&sim), vec![(16, 0x0881, vec![0, 30600]), (16, 0x0886, vec![250])]);
    sim.clear_writes();
    assert_eq!(set(&a, -100.0).await["ok"], true);
    assert_eq!(
        aw(&sim),
        vec![(16, 0x0880, vec![0]), (16, 0x0881, vec![0, 32000]), (16, 0x0887, vec![0, 0]), (16, 0x0886, vec![0]), (16, 0x0885, vec![5])]
    );
    let mut i = alpha_image();
    i.set(AL_START, 1).set(0x0885, 3);
    let sim = reg_sim("alphaess-smile", i, json!({}));
    let a = reg(&sim, Arc::new(alphaess_smile::AlphaessSmile));
    assert_eq!(set(&a, -2000.0).await["error"], "alphaess-smile_foreign_control");
    assert!(sim.writes().is_empty());
}

#[tokio::test]
async fn alphaess_lebenszeichen_und_abgelaufener_dispatch() {
    let sim = reg_sim("alphaess-smile", alpha_image(), json!({}));
    let a = reg(&sim, Arc::new(alphaess_smile::AlphaessSmile));
    set(&a, -2000.0).await;
    set_world(&sim, |w| {
        w.grid_w = -2000.0;
        w.battery_w = -2450.0;
    });
    sim.clear_writes();
    sim.advance(30000.0);
    set(&a, -2000.0).await;
    a.tick().await;
    assert!(sim.writes().is_empty(), "vor 60 s nichts");
    sim.advance(31000.0);
    set(&a, -2000.0).await;
    assert_eq!(sim.writes().iter().map(|w| w.address).collect::<Vec<_>>(), vec![0x0881, 0x0886, 0x0887]);
    // Gerät gibt selbst frei (Start 0), Kunde setzt SoC 80 % → bleibt; DVhubs Modus 2 zurück auf 5.
    sim.set(AL_START, 0);
    sim.set(0x0886, 200);
    sim.clear_writes();
    sim.advance(31000.0);
    set(&a, -100.0).await;
    assert_eq!(sim.h(0x0886), 200, "Kundenwert bleibt");
    assert_eq!(sim.h(0x0885), 5);
    assert!(!sim.writes().iter().any(|w| w.address == AL_START), "Gerät war schon frei");
}

const SO_DIS: u32 = 43129;
const SO_MODE: u32 = 43135;
const SO_CHG: u32 = 43136;

fn solis_image(ty: i64) -> Image {
    let mut i = Image::default();
    for a in 43128..=43136 {
        i.set(a, 0);
    }
    i.set(SO_DIS, 150).set(SO_CHG, 220);
    i.input.insert(35000, ty as u16);
    i
}

#[tokio::test]
async fn solis_entladen_freigabe_lebenszeichen_und_typpruefung() {
    let sim = reg_sim("solis", solis_image(0x2070), json!({"keepaliveMs": 60000}));
    let a = reg(&sim, Arc::new(solis::Solis));
    assert_eq!(set(&a, -2000.0).await["ok"], true);
    assert_eq!(aw(&sim), vec![(6, SO_DIS, vec![245]), (6, SO_MODE, vec![2])]);
    assert_eq!(a.status()["saved"], json!({"mode": 0, "chargeWord": 220, "dischargeWord": 150}));
    sim.clear_writes();
    set_world(&sim, |w| {
        w.grid_w = -2000.0;
        w.battery_w = -2450.0;
    });
    sim.advance(50000.0);
    set(&a, -2000.0).await;
    assert!(sim.writes().is_empty(), "vor der Frist (50 s) kein Write");
    sim.advance(11000.0);
    set(&a, -2000.0).await;
    assert_eq!(aw(&sim), vec![(6, SO_MODE, vec![2])], "Lebenszeichen nur 43135");
    sim.clear_writes();
    set(&a, -100.0).await;
    assert_eq!(aw(&sim), vec![(6, SO_MODE, vec![0]), (6, SO_DIS, vec![150])], "43136 unverändert → nicht geschrieben");
    for ty in [0x2090, 0x2080, 0x0000] {
        let sim = reg_sim("solis", solis_image(ty), json!({}));
        let a = reg(&sim, Arc::new(solis::Solis));
        let r = set(&a, -2000.0).await;
        assert!(r["error"].as_str().unwrap().contains("device_not_supported"), "{r}");
        assert!(sim.writes().is_empty());
        assert!(sim.logs().iter().any(|l| l == "battery_actuator_device_not_supported"));
    }
}

#[tokio::test]
async fn solis_not_halt_und_kundenwert_nach_rueckfall() {
    let sim = reg_sim("solis", solis_image(0x2070), json!({}));
    let a = reg(&sim, Arc::new(solis::Solis));
    set(&a, -2000.0).await;
    sim.clear_writes();
    sim.set_halted(true);
    assert_eq!(a.release("emergency_stop").await["ok"], true);
    assert_eq!(aw(&sim), vec![(6, SO_MODE, vec![0]), (6, SO_DIS, vec![150])]);
    sim.clear_writes();
    a.tick().await;
    set(&a, -2000.0).await;
    assert!(sim.writes().is_empty(), "im Not-Halt schreibt weder Sollwert noch Takt");
    // Rückfall des Geräts, Kunde setzt 43129 = 400 per App → bleibt.
    let sim = reg_sim("solis", solis_image(0x2070), json!({}));
    let a = reg(&sim, Arc::new(solis::Solis));
    set(&a, -2000.0).await;
    sim.set(SO_MODE, 0);
    sim.set(SO_DIS, 400);
    sim.set(SO_CHG, 300);
    sim.clear_writes();
    set(&a, -100.0).await;
    assert!(sim.writes().is_empty(), "{:?}", aw(&sim));
    assert_eq!(sim.h(SO_DIS), 400);
    assert_eq!(sim.h(SO_CHG), 300, "Ladewort nie von DVhub geschrieben → bleibt");
}

// ------------------------------------------------------------------------------------ Not-Halt: Rücknahme scheitert --

/// Aktuator hinter einer Schnittstelle: Kern (Treiber A/P) oder gemeinsamer Regler (Vendor).
enum Act {
    Core(dvhub_actuators::battery_core::BatteryCore),
    Reg(Box<RegulatedActuator>),
}

impl Act {
    async fn apply(&self, w: f64) -> Value {
        match self {
            Act::Core(c) => apply(c, w).await,
            Act::Reg(a) => set(a, w).await,
        }
    }
    async fn release(&self, reason: &str) -> Value {
        match self {
            Act::Core(c) => c.release(reason).await,
            Act::Reg(a) => a.release(reason).await,
        }
    }
    fn owns(&self) -> bool {
        match self {
            Act::Core(c) => c.owns(),
            Act::Reg(a) => a.owns(),
        }
    }
    /// Gesicherte Kundenwerte (Sicherung) noch vorhanden.
    fn has_saved(&self, sim: &Sim) -> bool {
        match self {
            Act::Core(_) => !sim.store()["saved"].is_null(),
            Act::Reg(a) => !a.status()["saved"].is_null(),
        }
    }
}

struct HaltCase {
    name: &'static str,
    sim: Arc<Sim>,
    act: Act,
    setpoint: f64,
}

fn halt_cases() -> Vec<HaltCase> {
    let c = |name, sim: Arc<Sim>, d: Driver, setpoint| {
        let act = Act::Core(core(name, &sim, d));
        HaltCase { name, sim, act, setpoint }
    };
    let r = |name, sim: Arc<Sim>, v: Arc<dyn Vendor>, setpoint| {
        let act = Act::Reg(Box::new(reg(&sim, v)));
        HaltCase { name, sim, act, setpoint }
    };
    vec![
        c("deye-hp3", deye_sim("deye-hp3", 0x0600, 0), Driver::A(Arc::new(deye_hp3::DeyeRemote::hp3())), -3000.0),
        c(
            "huawei-sun2000",
            p_sim("huawei-sun2000", huawei_opts(), huawei_image(1)),
            Driver::P(Arc::new(huawei_sun2000::HuaweiSun2000)),
            3000.0,
        ),
        c(
            "kostal-plenticore",
            p_sim(
                "kostal-plenticore",
                json!({"bandW":0,"gain":0.7,"stepW":50,"regulateEveryMs":5000,"renewEveryMs":5000,"targetMaxAgeMs":120000}),
                kostal_image(2),
            ),
            Driver::P(Arc::new(kostal_plenticore::KostalPlenticore)),
            3000.0,
        ),
        c(
            "solaredge-storedge",
            p_sim("solaredge-storedge", solaredge_opts(), solaredge_image(1)),
            Driver::P(Arc::new(solaredge_storedge::SolaredgeStoredge)),
            3000.0,
        ),
        c(sma_speedwire::NAME, sma_sim(), Driver::P(Arc::new(sma_speedwire::SmaSpeedwire)), 3000.0),
        c("solax-g4", solax_sim(0, true), Driver::A(Arc::new(solax_g4::SolaxG4::new())), -3000.0),
        r(
            "goodwe-et",
            reg_sim("goodwe-et", img(&[(47505, 10), (47511, 1), (47512, 0)]), json!({"maxPowerW": 10000})),
            Arc::new(goodwe_et::GoodweEt),
            -2000.0,
        ),
        r("sofar", reg_sim("sofar", sofar_image(0), json!({"keepaliveMs": 45000})), Arc::new(sofar::Sofar), -2000.0),
        r("foxess-h1", reg_sim("foxess-h1", fox_image(1), json!({})), Arc::new(foxess_h1::FoxessH1::default()), -2000.0),
        r("solis", reg_sim("solis", solis_image(0x2070), json!({})), Arc::new(solis::Solis), -2000.0),
        r("alphaess-smile", reg_sim("alphaess-smile", alpha_image(), json!({})), Arc::new(alphaess_smile::AlphaessSmile), -2000.0),
    ]
}

/// Jeder Schreibfehler der Rücknahme ist ein Fehlschlag (nie `ok`/`released`), Besitz und Sicherung bleiben, und der
/// nächste Not-Halt versucht die Rücknahme neu (Befund P0/P1 03-aktoren, alle Hersteller). Das Gerät lehnt ab dem
/// k-ten Write der Rücknahme alles ab (k = 0: gleich der erste; größere k: Fehler mitten in der Rücknahme).
#[tokio::test]
async fn not_halt_ruecknahme_schreibfehler_alle_hersteller() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for idx in 0..halt_cases().len() {
        let mut failed_at_least_once = false;
        for k in 0..12usize {
            let HaltCase { name, sim, act, setpoint } = halt_cases().into_iter().nth(idx).unwrap();
            // SMA kann die Rücknahme nicht bestätigen und behält sie darum fällig.
            let unproven = name == sma_speedwire::NAME;
            let ok = act.apply(setpoint).await;
            assert_eq!(ok["ok"], true, "{name}: Eintritt {ok}");
            assert!(act.owns(), "{name}: Besitz nach Eintritt");
            let seen = Arc::new(AtomicUsize::new(0));
            let s2 = Arc::clone(&seen);
            sim.st.lock().unwrap().refuse = Some(Box::new(move |_| (s2.fetch_add(1, Ordering::SeqCst) >= k).then_some(4)));
            sim.clear_writes();
            sim.set_halted(true);
            let r = act.release("emergency_stop").await;
            if r["ok"] == true {
                // Die Rücknahme brauchte weniger als k Writes: ab hier ist nichts mehr zu prüfen.
                assert!(seen.load(Ordering::SeqCst) <= k, "{name} k={k}: ok trotz abgelehntem Write: {r}");
                assert_eq!((act.owns(), r["release"] == "unconfirmed"), (unproven, unproven), "{name} k={k}: Besitz nach ok {r}");
                break;
            }
            failed_at_least_once = true;
            assert_eq!(r["ok"], false, "{name} k={k}: Fehlschlag muss gemeldet werden: {r}");
            assert!(r.get("released").is_none_or(|v| v != &json!(true)), "{name} k={k}: nie released: {r}");
            assert!(act.owns(), "{name} k={k}: Besitz muss bleiben");
            // SolaX sichert nichts (probe liefert `saved: null`); alle anderen haben Kundenwerte gesichert.
            assert_eq!(act.has_saved(&sim), name != "solax-g4", "{name} k={k}: Sicherung muss bleiben");
            // Fortsetzen, Gerät wieder erreichbar, Sollwert, dann neuer Not-Halt.
            sim.set_halted(false);
            sim.st.lock().unwrap().refuse = None;
            let again = act.apply(setpoint).await;
            assert_eq!(again["ok"], true, "{name} k={k}: Fortsetzen {again}");
            sim.clear_writes();
            sim.set_halted(true);
            let r = act.release("emergency_stop").await;
            assert_eq!(r["ok"], true, "{name} k={k}: zweiter Not-Halt {r}");
            assert!(!sim.writes().is_empty(), "{name} k={k}: zweiter Not-Halt schreibt nichts (Rücknahme nicht neu versucht)");
            assert_eq!(act.owns(), unproven, "{name} k={k}: Besitz nach gelungener Rücknahme");
        }
        assert!(failed_at_least_once, "Fall {idx}: Fehlerweg nie geprüft");
    }
}

/// Befund P1 03-aktoren (Teilfehler bei der Übernahme): Scheitert genau der k-te Write der Übernahme, darf kein halb
/// gesetzter Zustand stehen bleiben: das Gerät hat danach wieder die Werte des Kunden, DVhub führt es nicht mehr, und
/// ein neuer Versuch gelingt. (k läuft über alle Writes der Übernahme, bis keiner mehr scheitert.)
#[tokio::test]
async fn uebernahme_teilfehler_laesst_keinen_halben_zustand_alle_regler_hersteller() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    type Make = fn() -> (Arc<Sim>, Arc<dyn Vendor>);
    let makers: Vec<(&str, Make)> = vec![
        ("goodwe-et", || {
            (reg_sim("goodwe-et", img(&[(47505, 10), (47511, 1), (47512, 0)]), json!({"maxPowerW": 10000})), Arc::new(goodwe_et::GoodweEt))
        }),
        ("sofar", || (reg_sim("sofar", sofar_image(0), json!({"keepaliveMs": 45000})), Arc::new(sofar::Sofar))),
        ("foxess-h1", || (reg_sim("foxess-h1", fox_image(0), json!({})), Arc::new(foxess_h1::FoxessH1::default()))),
        ("solis", || (reg_sim("solis", solis_image(0x2070), json!({})), Arc::new(solis::Solis))),
        ("alphaess-smile", || (reg_sim("alphaess-smile", alpha_image(), json!({})), Arc::new(alphaess_smile::AlphaessSmile))),
    ];
    for (name, make) in makers {
        let mut hit = 0;
        for k in 0..12usize {
            let (sim, v) = make();
            let a = reg(&sim, v);
            let before = sim.st.lock().unwrap().img.holding.clone();
            let seen = Arc::new(AtomicUsize::new(0));
            let s2 = Arc::clone(&seen);
            sim.st.lock().unwrap().refuse = Some(Box::new(move |_| (s2.fetch_add(1, Ordering::SeqCst) == k).then_some(4)));
            let r = set(&a, -2000.0).await;
            if r["ok"] == true {
                break; // weniger als k+1 Writes in der Übernahme
            }
            hit += 1;
            sim.st.lock().unwrap().refuse = None;
            let mut after = sim.st.lock().unwrap().img.holding.clone();
            // FoxESS (Grundsatz 21.12.): Rückgabe ist allein „Enable 0“. Der Timeout 44001 bleibt stehen, ohne Enable ist er wirkungslos.
            if name == "foxess-h1" {
                after.insert(44001, before[&44001]);
            }
            assert_eq!(after, before, "{name} k={k}: halb gesetzter Zustand bleibt stehen: {r}");
            assert_eq!(set(&a, -2000.0).await["ok"], true, "{name} k={k}: neuer Versuch");
        }
        assert!(hit > 0, "{name}: Fehlerweg nie geprüft");
    }
}

/// Eine verweigerte Übernahme steht einmal im Protokoll, nicht bei jedem Versuch (alle 50 s), auch wenn der Text eine laufende
/// Restzeit nennt. Nach einer gelungenen Übernahme zählt derselbe Grund wieder als neu (Gegenprüfung 23.12.2026, A-6).
#[tokio::test]
async fn sma_verweigerte_uebernahme_meldet_nur_neue_gruende() {
    let blocked = |sim: &Sim| sim.logs().iter().filter(|l| l.contains("blocked")).count();
    let sim = sma_sim();
    let c = sma_core(&sim);
    put32(&mut sim.st.lock().unwrap().img, 30053, 12345);
    sma_seconds(&c, &sim, 3600, Some(3000.0)).await;
    assert_eq!(blocked(&sim), 1, "1 h falscher Typ: {:?}", sim.logs());
    put32(&mut sim.st.lock().unwrap().img, 30053, 9358);
    sma_seconds(&c, &sim, 300, Some(3000.0)).await;
    assert!(c.owns(), "{}", c.status());
    assert_eq!(c.release("test").await["ok"], true);
    put32(&mut sim.st.lock().unwrap().img, 30053, 12345);
    sma_seconds(&c, &sim, 1800, Some(3000.0)).await;
    assert_eq!(blocked(&sim), 2, "neuer Anlass: {:?}", sim.logs());
}

// ------------------------------------------------------------------------------------------- Growatt SPH, VPP --

fn growatt_vpp() -> (Arc<Sim>, dvhub_actuators::battery_core::BatteryCore) {
    let mut i = growatt_image();
    i.set(30099, 201).set(30100, 0).set(30407, 0).set(30408, 0).set(30409, 0).set(30410, 0).set(30474, 0);
    let opts =
        json!({"bandW":300,"minPowerW":50,"regulateEveryMs":30000,"targetMaxAgeMs":120000,"minModeDwellMs":600000,"chargeStopSocPct":100});
    let s = Sim::new("growatt-sph", "batteryActuator", opts, i, World { load: 1000.0, pv: 0.0, soc: 50.0, ..World::default() }, None);
    let c = core("growatt-sph", &s, Driver::A(Arc::new(growatt_sph::GrowattSph::new())));
    (s, c)
}

#[tokio::test]
async fn growatt_vpp_befehl_mit_dauer_erneuert_und_freigegeben() {
    let (s, c) = growatt_vpp();
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    assert_eq!((s.h(30100), s.h(30407), s.h(30408), s.h(30410)), (1, 1, 5, 1));
    assert!((s.h(30409) as i16) > 0);
    assert!(s.writes().iter().all(|w| w.address >= 30000), "keine Zeitfenster");
    // 10 min: erneuert alle 2 min, also immer vor Ablauf der 5 min.
    s.clear_writes();
    s.set(30474, i64::from(s.h(30409)));
    ticks(&c, &s, 20, 30_000.0, Some(3000.0)).await;
    let n = s.writes().iter().filter(|w| w.address == 30408).count();
    assert!((4..=6).contains(&n), "{n}");
    assert!(s.writes().iter().all(|w| w.address == 30408 || w.address == 30409 || w.address == 30407));
    c.release("test").await;
    assert_eq!((s.h(30100), s.h(30407), s.h(30410)), (0, 0, 0));
}

#[tokio::test]
async fn growatt_schweigt_auf_die_vpp_version_dann_zeitfenster() {
    let (s, c) = growatt_vpp();
    s.st.lock().unwrap().silent = vec![30099];
    let r = apply(&c, 5000.0).await;
    assert_eq!(r["ok"], true, "{r}");
    assert!(s.writes().iter().any(|w| w.address == 1100), "Zeitfenster: {:?}", s.addr_seq());
    assert!(s.writes().iter().all(|w| w.address < 30000));
}

#[tokio::test]
async fn growatt_spaeterer_lesefehler_wird_gemeldet_und_die_laufende_art_bleibt() {
    let (s, c) = growatt_vpp();
    s.st.lock().unwrap().silent = vec![30100];
    let r = apply(&c, 3000.0).await;
    assert_eq!((r["ok"].clone(), r["readError"].clone()), (json!(false), json!(true)), "{r}");
    assert!(s.writes().is_empty(), "{:?}", s.addr_seq());
    // Steuert DVhub schon per VPP, ändert ein stummes Versionsregister nichts.
    let (s, c) = growatt_vpp();
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    s.set(30474, i64::from(s.h(30409)));
    s.clear_writes();
    s.st.lock().unwrap().silent = vec![30099];
    ticks(&c, &s, 20, 30_000.0, Some(3000.0)).await;
    assert!(!s.writes().is_empty() && s.writes().iter().all(|w| w.address >= 30000), "{:?}", s.addr_seq());
}

fn growatt_vpp_bis(stop: i64, soc: f64) -> (Arc<Sim>, dvhub_actuators::battery_core::BatteryCore) {
    let (s, c) = growatt_vpp();
    s.cfg.lock().unwrap()["controlWrite"]["gridSetpointW"]["batteryActuator"]["chargeStopSocPct"] = json!(stop);
    s.st.lock().unwrap().world.soc = soc;
    (s, c)
}

/// Ladegrenze im VPP-Betrieb: Das Gerät kennt sie nicht, DVhub beendet das Laden selbst.
#[tokio::test]
async fn growatt_vpp_beachtet_die_ladegrenze() {
    let (s, c) = growatt_vpp_bis(80, 50.0);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    assert!((s.h(30409) as i16) > 0);
    s.set(30474, i64::from(s.h(30409)));
    s.st.lock().unwrap().world.soc = 80.0;
    ticks(&c, &s, 2, 30_000.0, Some(3000.0)).await;
    assert_eq!((s.h(30407), s.h(30100), s.h(30410)), (0, 0, 0), "freigegeben: {:?}", s.addr_seq());
    s.clear_writes();
    ticks(&c, &s, 20, 30_000.0, Some(3000.0)).await;
    assert!(s.writes().is_empty(), "{:?}", s.addr_seq());
    // Schon beim ersten Befehl über der Grenze: nie eine Ladeleistung.
    let (s, c) = growatt_vpp_bis(80, 85.0);
    apply(&c, 3000.0).await;
    ticks(&c, &s, 2, 30_000.0, Some(3000.0)).await;
    assert!(s.writes().iter().filter(|w| w.address == 30409).all(|w| w.words == [0]), "{:?}", s.writes().len());
    assert_eq!(s.h(30407), 0);
    // Vorgabe 100 %: wie bisher.
    let (s, c) = growatt_vpp_bis(100, 100.0);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    assert_eq!(s.h(30407), 1);
}

#[tokio::test]
async fn growatt_vpp_schaltet_bei_abweichender_istleistung_nicht_aus_und_ein() {
    let (s, c) = growatt_vpp();
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    s.set(30474, 0); // Das Gerät folgt dauerhaft nicht (Akku voll, Grenze des Akkus).
    s.clear_writes();
    ticks(&c, &s, 20, 30_000.0, Some(3000.0)).await;
    assert!(s.writes().iter().any(|w| w.address == 30407), "erneuert");
    assert!(s.writes().iter().all(|w| w.address != 30407 || w.words == [1]), "nie aus");
}

#[tokio::test]
async fn growatt_einzelner_aussetzer_umgeht_die_fremde_steuerung_nicht() {
    let (s, c) = growatt_vpp();
    s.set(30407, 1); // Ein anderer steuert.
    s.st.lock().unwrap().deaf = vec![(30099, 1)];
    let r = apply(&c, 3000.0).await;
    assert_eq!(r["error"], "foreign_control", "{r}");
    assert!(s.writes().is_empty(), "{:?}", s.addr_seq());
}

/// Ladestand schwankt an der eigenen Grenze: erst deutlich darunter wird wieder geladen, dauerhaft gespeicherte Register bleiben ruhig.
#[tokio::test]
async fn growatt_vpp_pendelt_nicht_an_der_ladegrenze() {
    let (s, c) = growatt_vpp_bis(80, 50.0);
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    s.st.lock().unwrap().world.soc = 80.0;
    ticks(&c, &s, 2, 30_000.0, Some(3000.0)).await;
    assert_eq!(s.h(30407), 0, "freigegeben");
    s.clear_writes();
    for i in 0..60 {
        s.st.lock().unwrap().world.soc = if i % 2 == 0 { 79.0 } else { 80.0 };
        ticks(&c, &s, 4, 30_000.0, Some(3000.0)).await;
    }
    assert!(s.writes().is_empty(), "{} Writes: {:?}", s.writes().len(), s.addr_seq().first());
    s.st.lock().unwrap().world.soc = 77.0;
    ticks(&c, &s, 40, 30_000.0, Some(3000.0)).await;
    assert_eq!(s.h(30407), 1, "3 % unter der Grenze wird wieder geladen");
}

/// Meldet das Gerät trotz Auffrischung keine Leistung, steht das einmal im Protokoll.
#[tokio::test]
async fn growatt_vpp_ohne_istleistung_steht_einmal_im_protokoll() {
    let (s, c) = growatt_vpp();
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    s.set(30474, 0);
    ticks(&c, &s, 30, 30_000.0, Some(3000.0)).await;
    assert_eq!(s.logs().iter().filter(|l| l.contains("growatt_vpp_not_following")).count(), 1, "{:?}", s.logs());
}

//! Ein Profil-Simulator je Hersteller: der echte Kern (`battery_core`) mit dem echten Rust-Treiber an einem
//! Registerbild mit Geräte-Modell. Nachgebildet aus den Node-Tests `test/battery-actuator-*.test.js` und
//! `test/*-profile.test.js` @84694cce (gleiche Registerbilder, gleiche erwarteten Write-Folgen).
#![allow(clippy::unwrap_used)]

mod sim;

use dvhub_actuators::battery_core::Driver;
use dvhub_actuators::{deye_hp3, deye_lp1, deye_lv, growatt_sph, huawei_sun2000, kostal_plenticore, solaredge_storedge, solax_g4};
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

// ------------------------------------------------- Gemeinsamer Regler: GoodWe ET, SOFAR HYD, AlphaESS, Solis --
// Messwerte wie in test/battery-actuators-vendors.test.js: Netz 1500 W Bezug, Hauslast 3000 W, kein PV, Akku ruht →
// Sollwert −2000 W ergibt Entladen 0,7 · 3500 = 2450 W.

use dvhub_actuators::battery_actuators::{RegulatedActuator, Vendor};
use dvhub_actuators::{alphaess_smile, goodwe_et, sofar, solis};

fn img(pairs: &[(u32, i64)]) -> Image {
    let mut i = Image::default();
    for (a, v) in pairs {
        i.set(*a, *v);
    }
    i
}

fn reg_sim(emulate: &str, image: Image, opts: Value) -> Arc<Sim> {
    let w = World { load: 3000.0, pv: 0.0, soc: 60.0, battery_w: 0.0, grid_w: 1500.0 };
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
    let sim = reg_sim("goodwe-et", img(&[(47511, 1), (47512, 0)]), json!({"maxPowerW": 10000}));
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
    let sim = reg_sim("goodwe-et", img(&[(47511, 4), (47512, 0)]), json!({}));
    let a = reg(&sim, Arc::new(goodwe_et::GoodweEt));
    let r = set(&a, -2000.0).await;
    assert_eq!(r["error"], "goodwe-et_foreign_control", "{r}");
    assert!(sim.writes().is_empty());
}

#[tokio::test]
async fn goodwe_ohne_lebenszeichen_und_ablauf_des_sollwerts() {
    let sim = reg_sim("goodwe-et", img(&[(47511, 1), (47512, 0)]), json!({}));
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
    assert!(sim.writes().is_empty(), "gleicher Befehl schreibt nicht neu: {:?}", aw(&sim));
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
        c("solax-g4", solax_sim(0, true), Driver::A(Arc::new(solax_g4::SolaxG4::new())), -3000.0),
        r(
            "goodwe-et",
            reg_sim("goodwe-et", img(&[(47511, 1), (47512, 0)]), json!({"maxPowerW": 10000})),
            Arc::new(goodwe_et::GoodweEt),
            -2000.0,
        ),
        r("sofar", reg_sim("sofar", sofar_image(0), json!({"keepaliveMs": 45000})), Arc::new(sofar::Sofar), -2000.0),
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
                assert!(!act.owns(), "{name} k={k}: ok, aber noch Besitz");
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
            assert!(!act.owns(), "{name} k={k}: nach gelungener Rücknahme kein Besitz mehr");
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
            (reg_sim("goodwe-et", img(&[(47511, 1), (47512, 0)]), json!({"maxPowerW": 10000})), Arc::new(goodwe_et::GoodweEt))
        }),
        ("sofar", || (reg_sim("sofar", sofar_image(0), json!({"keepaliveMs": 45000})), Arc::new(sofar::Sofar))),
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
            let after = sim.st.lock().unwrap().img.holding.clone();
            assert_eq!(after, before, "{name} k={k}: halb gesetzter Zustand bleibt stehen: {r}");
            assert_eq!(set(&a, -2000.0).await["ok"], true, "{name} k={k}: neuer Versuch");
        }
        assert!(hit > 0, "{name}: Fehlerweg nie geprüft");
    }
}

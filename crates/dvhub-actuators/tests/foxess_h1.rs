//! FoxESS H1/AC1 (Karte H1_LAN, Block 31000): Akku-Steuerung über den Remote-Control-Block 44000/44001/44002.
//! Nur Rust, keine Node-Vorlage – die Erwartungen stammen aus der Spec `2026-11-15-foxess-modbus-control-spec.md` §5 und
//! dem Quelltext von nathanmarlor/foxess_modbus (`remote_control_manager.py`, abgerufen 21.12.2026). AM GERÄT UNGEPRÜFT.
//!
//! Grundsatz (Christin 21.12.): DVhub beweist keinen Besitz; zwei strenge Schalter, Rückgabe = Enable 0 einmal.
//!
//! Der Regler-Rahmen ist der gemeinsame (`RegulatedActuator`); Messwerte der Sim: Netz 1500 W Bezug, Hauslast 3000 W,
//! Akku ruht → Sollwert −2000 W ergibt Entladen 0,7 · 3500 = 2450 W, Sollwert +2000 W ergibt Laden 0,7 · 500 = 350 W.
#![allow(clippy::unwrap_used)]

mod sim;

use dvhub_actuators::battery_actuators::{Bounds, RegulatedActuator, Vendor, configured_battery_actuators, resolve_regulator_options};
use dvhub_actuators::battery_core::CoreDeps;
use dvhub_actuators::foxess_h1::{self, FoxessH1};
use serde_json::{Value, json};
use sim::{Image, Sim, World};
use std::sync::Arc;

const EN: u32 = 44000;
const TO: u32 = 44001;
const AP: u32 = 44002;
const PV1: u32 = 31002;
const PV2: u32 = 31005;
const FREQ: u32 = 31009;

/// Registerbild eines H1 im Ruhezustand (Werkswerte aus foxess_modbus: Enable 1, Timeout 3660, Leistung 0).
fn image(enable: i64, timeout: i64, power: i64, pv1: i64, pv2: i64) -> Image {
    let mut i = Image::default();
    i.set(EN, enable).set(TO, timeout).set(AP, power).set(PV1, pv1).set(PV2, pv2).set(FREQ, 5001);
    i
}

fn sim_with(image: Image) -> Arc<Sim> {
    let w = World { load: 3000.0, pv: 0.0, soc: 60.0, battery_w: 0.0, grid_w: 1500.0, battery_at: None };
    Sim::new("foxess-h1", "batteryActuator", json!({}), image, w, None)
}

fn actuator(sim: &Arc<Sim>) -> RegulatedActuator {
    RegulatedActuator::new(Arc::clone(sim) as Arc<dyn CoreDeps>, Arc::new(FoxessH1::default()))
}

async fn set(a: &RegulatedActuator, w: f64) -> Value {
    a.apply_setpoint("gridSetpointW", &json!(w), &json!("eos_optimization"), &json!({})).await
}

fn aw(sim: &Sim) -> Vec<(u8, u32, Vec<u16>)> {
    sim.writes().into_iter().map(|w| (w.fc, w.address, w.words)).collect()
}

/// Zweierkomplement eines negativen Watt-Werts.
fn neg(w: u32) -> u16 {
    (0x10000 - w) as u16
}

// ------------------------------------------------------------------------------------------------ Kodierung --

#[test]
fn kodierung_der_wirkleistung_vorzeichen_und_pv() {
    let w = |cmd: &str, p: f64, pv: f64| foxess_h1::ac_word(&json!({"command": cmd, "powerW": p}), pv, &Bounds::default());
    // + = Ausgabe am AC-Anschluss (Entladen), − = Aufnahme (Laden aus dem Netz). AC = PV + Akku-Entladung.
    assert_eq!(w("discharge", 2450.0, 0.0), 2450);
    assert_eq!(w("discharge", 2450.0, 1500.0), 3950);
    assert_eq!(w("charge", 350.0, 1500.0), 1150, "PV deckt die Ladung, der Rest geht ans Netz");
    assert_eq!(w("charge", 350.0, 0.0), neg(350), "nachts: Aufnahme aus dem Netz");
    assert_eq!(w("charge", 5000.0, 1000.0), neg(4000));
    assert_eq!(w("stop", 0.0, 1500.0), 1500, "Akku ruht: AC = PV");
    assert_eq!(w("stop", 0.0, 0.0), 0);
    // Regler-Grenzen, auf die frische PV neu angewandt (Codex 21.12., P1): Laden nur aus dem PV-Überschuss heißt, das Haus
    // bleibt zuerst versorgt (Wort ≥ Hauslast, aber nie über der PV); Entladen nur für die Hauslast heißt Entladung ≤ Last − PV.
    let only = Bounds { charge_pv_only: true, discharge_load_only: true, load_w: Some(500.0), import_ceiling_w: None };
    let c = |p: f64, pv: f64| foxess_h1::ac_word(&json!({"command": "charge", "powerW": p}), pv, &only);
    assert_eq!(c(1750.0, 3500.0), 1750, "PV 3500 deckt Last 500 und Ladung 1750 (Rest wird exportiert)");
    assert_eq!(c(1750.0, 0.0), 0, "PV eingebrochen: keine Aufnahme aus dem Netz");
    assert_eq!(c(1750.0, 1000.0), 500, "Ladung höchstens der Überschuss (PV − Last)");
    assert_eq!(c(1750.0, 300.0), 300, "PV unter der Last: keine Ladung, Wort = PV");
    let load = Bounds { charge_pv_only: false, discharge_load_only: true, load_w: Some(3000.0), import_ceiling_w: None };
    let d = |p: f64, pv: f64| foxess_h1::ac_word(&json!({"command": "discharge", "powerW": p}), pv, &load);
    assert_eq!(d(1750.0, 0.0), 1750);
    assert_eq!(d(1750.0, 2500.0), 3000, "PV stieg: Entladung nur noch Last − PV = 500");
    assert_eq!(d(1750.0, 4000.0), 4000, "PV über der Last: keine Entladung");
    let unknown = Bounds { charge_pv_only: false, discharge_load_only: true, load_w: None, import_ceiling_w: None };
    assert_eq!(
        foxess_h1::ac_word(&json!({"command": "discharge", "powerW": 1750.0}), 2500.0, &unknown),
        2500,
        "Last unbekannt, Entladen nur für die Last: im Zweifel Stop (Wort = PV)"
    );
    // Negative oder fehlende PV (Nachtrauschen) zählt als 0; Rundung auf ganze Watt.
    assert_eq!(w("discharge", 100.0, -7.0), 100);
    assert_eq!(w("discharge", 100.4, 0.0), 100);
    assert_eq!(w("discharge", 100.0, f64::NAN), 100);
    // I16-Grenzen, nie ein Überlauf auf das falsche Vorzeichen.
    assert_eq!(w("discharge", 60000.0, 0.0), 32767);
    assert_eq!(w("charge", 60000.0, 0.0), 0x8000);
}

// --------------------------------------------------------------------------------------------- Übernahme --

#[tokio::test]
async fn eintritt_timeout_freigabe_dann_sollwert() {
    let sim = sim_with(image(0, 3660, 0, 1000, 500));
    let a = actuator(&sim);
    let r = set(&a, -2000.0).await;
    assert_eq!(r["ok"], true, "{r}");
    // Reihenfolge wie foxess_modbus: Timeout, Freigabe, zuletzt der Sollwert (der den Timer neu startet).
    assert_eq!(aw(&sim), vec![(6, TO, vec![40]), (6, EN, vec![1]), (16, AP, vec![3950])]);
    assert!(a.owns());
}

#[tokio::test]
async fn laden_aus_netz_und_mit_pv() {
    let sim = sim_with(image(0, 3660, 0, 0, 0));
    let a = actuator(&sim);
    assert_eq!(set(&a, 2000.0).await["ok"], true);
    assert_eq!(aw(&sim).last().unwrap(), &(16, AP, vec![neg(350)]), "Laden ohne PV: negative Wirkleistung");

    let sim = sim_with(image(0, 3660, 0, 1000, 500));
    let a = actuator(&sim);
    assert_eq!(set(&a, 2000.0).await["ok"], true);
    assert_eq!(aw(&sim).last().unwrap(), &(16, AP, vec![1150]));
}

#[tokio::test]
async fn jeder_regelschritt_schreibt_den_sollwert_mit_frischer_pv() {
    let sim = sim_with(image(0, 3660, 0, 1000, 500));
    let a = actuator(&sim);
    set(&a, -2000.0).await;
    for pv1 in [1000, 2000] {
        sim.clear_writes();
        sim.set(PV1, pv1);
        sim.advance(10000.0);
        a.tick().await;
        // Nur 44002 (Timeout und Enable stehen): das hält den Timer des Geräts am Laufen.
        assert_eq!(aw(&sim), vec![(16, AP, vec![u16::try_from(pv1 + 500 + 2450).unwrap()])]);
    }
}

#[tokio::test]
async fn nur_der_remote_block_wird_je_geschrieben_nie_flash() {
    let sim = sim_with(image(1, 3660, 0, 1000, 500));
    let a = actuator(&sim);
    set(&a, -2000.0).await;
    set(&a, 2000.0).await;
    sim.advance(10000.0);
    a.tick().await;
    set(&a, -100.0).await; // Band → Freigabe
    let addrs: std::collections::BTreeSet<u32> = sim.writes().iter().map(|w| w.address).collect();
    assert!(addrs.is_subset(&[EN, TO, AP].into_iter().collect()), "Flash-Register angefasst: {addrs:?}");
}

// ------------------------------------------------------------------------------------------------ Rückgabe --

#[tokio::test]
async fn rueckgabe_ist_genau_einmal_enable_0() {
    let sim = sim_with(image(0, 3660, 0, 1000, 500));
    let a = actuator(&sim);
    set(&a, -2000.0).await;
    sim.clear_writes();
    assert_eq!(set(&a, -100.0).await["ok"], true, "Band → zurück an das Gerät");
    assert_eq!(aw(&sim), vec![(6, EN, vec![0])]);
    assert!(!a.owns());
    sim.clear_writes();
    sim.advance(60000.0);
    a.tick().await;
    assert_eq!(a.release("test").await["skipped"], true);
    assert!(sim.writes().is_empty(), "{:?}", aw(&sim));
}

#[tokio::test]
async fn ausbleibender_sollwert_gibt_das_geraet_frei() {
    let sim = sim_with(image(0, 3660, 0, 1000, 500));
    let a = actuator(&sim);
    set(&a, -2000.0).await;
    sim.clear_writes();
    sim.advance(130_000.0);
    a.tick().await;
    assert_eq!(aw(&sim), vec![(6, EN, vec![0])]);
    assert!(!a.owns());
}

#[tokio::test]
async fn not_halt_nimmt_einmal_zurueck_dann_keine_writes() {
    let sim = sim_with(image(0, 3660, 0, 1000, 500));
    let a = actuator(&sim);
    set(&a, -2000.0).await;
    sim.clear_writes();
    sim.set_halted(true);
    assert_eq!(a.release("emergency_stop").await["ok"], true);
    assert_eq!(aw(&sim), vec![(6, EN, vec![0])]);
    assert!(sim.writes().iter().all(|w| w.action == "autoRestore"));
    sim.clear_writes();
    a.tick().await;
    set(&a, -2000.0).await;
    sim.advance(60000.0);
    a.tick().await;
    assert_eq!(a.release("emergency_stop").await["skipped"], true);
    assert!(sim.writes().is_empty(), "{:?}", aw(&sim));
}

#[tokio::test]
async fn neustart_ohne_ziel_schreibt_nichts_mit_ziel_tritt_neu_ein() {
    let sim = sim_with(image(0, 3660, 0, 1000, 500));
    let a = actuator(&sim);
    set(&a, -2000.0).await;
    drop(a);
    sim.clear_writes();
    let b = actuator(&sim); // Neustart
    assert!(!b.owns(), "kein Besitz aus der Ablage");
    sim.advance(60000.0);
    b.tick().await;
    b.release("test").await;
    assert!(sim.writes().is_empty(), "ohne Ziel nichts, der Timeout des Geräts räumt auf: {:?}", aw(&sim));
    assert_eq!(set(&b, -2000.0).await["ok"], true);
    assert_eq!(aw(&sim), vec![(16, AP, vec![3950])], "Timeout und Enable stehen noch");
}

#[tokio::test]
async fn fremde_werte_werden_nicht_erkannt_sondern_ueberschrieben() {
    // Bekannte Grenze (Grundsatz 21.12.): wer beide Schalter setzt, bestätigt, dass nichts anderes steuert.
    let sim = sim_with(image(1, 35, 0xFC18, 1000, 500));
    let a = actuator(&sim);
    assert_eq!(set(&a, -2000.0).await["ok"], true);
    assert_eq!(aw(&sim), vec![(6, TO, vec![40]), (16, AP, vec![3950])]);
}

#[tokio::test]
async fn abweichende_werte_am_geraet_werden_wieder_gesetzt() {
    let sim = sim_with(image(0, 3660, 0, 1000, 500));
    let a = actuator(&sim);
    set(&a, -2000.0).await;
    sim.set(TO, 3660);
    sim.set(EN, 0);
    sim.clear_writes();
    sim.advance(10000.0);
    a.tick().await;
    assert_eq!(aw(&sim), vec![(6, TO, vec![40]), (6, EN, vec![1]), (16, AP, vec![3950])]);
}

// ------------------------------------------------------------------------------------------ Gerätekennung --

#[tokio::test]
async fn ohne_plausible_netzfrequenz_wird_nichts_geschrieben() {
    for freq in [0, 3000, 7000] {
        let mut i = image(0, 3660, 0, 1000, 500);
        i.set(FREQ, freq);
        let sim = sim_with(i);
        let a = actuator(&sim);
        let r = set(&a, -2000.0).await;
        assert_eq!(r["error"], "foxess-h1_device_not_supported", "freq {freq}: {r}");
        assert!(sim.writes().is_empty());
        assert!(!a.owns());
    }
    for freq in [4700, 5001, 5300, 5700, 6000, 6300] {
        let mut i = image(0, 3660, 0, 1000, 500);
        i.set(FREQ, freq);
        let sim = sim_with(i);
        assert_eq!(set(&actuator(&sim), -2000.0).await["ok"], true, "freq {freq}");
    }
}

#[tokio::test]
async fn fehlende_register_geben_keinen_write() {
    // Block 44xxx nicht lesbar (z. B. H1 über LAN mit alter Firmware): kein Eintritt, kein Write.
    let mut i = Image::default();
    i.set(PV1, 0).set(PV2, 0).set(FREQ, 5001);
    let sim = sim_with(i);
    let a = actuator(&sim);
    let r = set(&a, -2000.0).await;
    assert_eq!(r["ok"], false, "{r}");
    assert!(sim.writes().is_empty());
    // PV nicht lesbar: ohne PV lässt sich die Wirkleistung nicht bilden → kein Sollwert.
    let mut i = image(0, 3660, 0, 0, 0);
    i.holding.remove(&PV2);
    let sim = sim_with(i);
    let a = actuator(&sim);
    assert_eq!(set(&a, -2000.0).await["ok"], false);
    assert!(sim.writes().is_empty(), "kein Write ohne PV: {:?}", aw(&sim));
}

// -------------------------------------------------------------------------------------------- Lesemodus --

#[tokio::test]
async fn lesemodus_dvhub_read_only_schreibt_nichts() {
    let sim = sim_with(image(0, 3660, 0, 1000, 500));
    sim.set_readonly(true);
    let a = actuator(&sim);
    let r = set(&a, -2000.0).await;
    assert_eq!(r["ok"], false, "{r}");
    assert!(sim.writes().is_empty());
    assert_eq!((sim.h(EN), sim.h(TO), sim.h(AP)), (0, 3660, 0), "Gerät unverändert");
}

#[tokio::test]
async fn netzladen_gesperrt_schreibt_nie_negativ_wenn_die_pv_eingebrochen_ist() {
    // Messung (Telemetrie): 3500 W PV, 500 W Last, 3000 W Einspeisung; der Regler lädt aus dem Überschuss. Die frische PV im
    // Register ist inzwischen 0: ein negatives Wort würde den Akku aus dem Netz laden.
    let w = World { load: 500.0, pv: 3500.0, soc: 60.0, battery_w: 0.0, grid_w: -3000.0, battery_at: None };
    let sim = Sim::new("foxess-h1", "batteryActuator", json!({}), image(0, 3660, 0, 0, 0), w, None);
    let a = actuator(&sim);
    let r = a.apply_setpoint("gridSetpointW", &json!(500.0), &json!("eos_optimization"), &json!({"noGridCharge": true})).await;
    assert_eq!(r["ok"], true, "{r}");
    let last = aw(&sim).into_iter().rfind(|w| w.1 == AP).expect("Sollwert geschrieben");
    assert!(i16::from_ne_bytes(last.2[0].to_ne_bytes()) >= 0, "nie negativ bei gesperrtem Netzladen: {last:?}");
    // Gegenprobe: ohne Sperre lädt derselbe Lauf mit negativem Wort (sonst prüfte der Test nichts).
    let w = World { load: 500.0, pv: 3500.0, soc: 60.0, battery_w: 0.0, grid_w: -3000.0, battery_at: None };
    let sim = Sim::new("foxess-h1", "batteryActuator", json!({}), image(0, 3660, 0, 0, 0), w, None);
    let a = actuator(&sim);
    a.apply_setpoint("gridSetpointW", &json!(500.0), &json!("eos_optimization"), &json!({})).await;
    let last = aw(&sim).into_iter().rfind(|w| w.1 == AP).expect("Sollwert geschrieben");
    assert!(i16::from_ne_bytes(last.2[0].to_ne_bytes()) < 0, "ohne Sperre Aufnahme aus dem Netz: {last:?}");
}

#[tokio::test]
async fn export_ziel_laedt_nie_aus_dem_netz_auch_wenn_die_pv_eingebrochen_ist() {
    // Ziel −500 W (Einspeisung): der Regler begrenzt das Laden auf den Überschuss (3500 − 500). Das PV-Register zeigt
    // inzwischen 0 → Wort 0, nicht −1750 (Codex 21.12., P1).
    let w = World { load: 500.0, pv: 3500.0, soc: 60.0, battery_w: 0.0, grid_w: -3000.0, battery_at: None };
    let sim = Sim::new("foxess-h1", "batteryActuator", json!({}), image(0, 3660, 0, 0, 0), w, None);
    let a = actuator(&sim);
    let r = a.apply_setpoint("gridSetpointW", &json!(-500.0), &json!("eos_optimization"), &json!({})).await;
    assert_eq!(r["ok"], true, "{r}");
    let last = aw(&sim).into_iter().rfind(|w| w.1 == AP).expect("Sollwert geschrieben");
    assert_eq!(last.2, vec![0], "{last:?}");
}

#[tokio::test]
async fn entladen_fuer_die_last_wird_mit_der_frischen_pv_neu_begrenzt() {
    // Last 3000, PV laut Messung 0, Ziel +500 W: der Regler entlädt 1750 W (nur für die Last). Das PV-Register zeigt 2500:
    // Entladung höchstens Last − PV = 500 → Wort 3000, nicht 4250 (sonst Export).
    let w = World { load: 3000.0, pv: 0.0, soc: 60.0, battery_w: 0.0, grid_w: 3000.0, battery_at: None };
    let sim = Sim::new("foxess-h1", "batteryActuator", json!({}), image(0, 3660, 0, 1500, 1000), w, None);
    let a = actuator(&sim);
    let r = a.apply_setpoint("gridSetpointW", &json!(500.0), &json!("eos_optimization"), &json!({})).await;
    assert_eq!(r["ok"], true, "{r}");
    let last = aw(&sim).into_iter().rfind(|w| w.1 == AP).expect("Sollwert geschrieben");
    assert_eq!(last.2, vec![3000], "{last:?}");
}

// ------------------------------------------------------------------------------ Entwurf 21.12.: Invarianten --

/// I1–I5 des Entwurfs `docs/entwurf/foxess-ac-sollwert.md` über ein Raster aus PV, Last, Decke, P, Sperren, auch mit unbekannter Last
/// und Decke: Richtung, Betrag, Überschuss-Laden, Last-Entladen, Netzdecke nur verkleinernd. Fehlt eine Information, gilt Stop.
#[test]
fn ac_wort_invarianten_ueber_das_ganze_raster() {
    let pvs = [0.0, 300.0, 1000.0, 3500.0];
    let loads = [None, Some(0.0), Some(500.0), Some(3000.0), Some(5001.0)];
    let ceils = [None, Some(0.0), Some(2000.0)];
    let ps = [0.0, 50.0, 350.0, 1750.0, 9000.0];
    for pv in pvs {
        for load in loads {
            for ceil in ceils {
                for p in ps {
                    for (cpv, dlo) in [(false, false), (true, false), (false, true), (true, true)] {
                        for kind in ["charge", "discharge", "stop"] {
                            let b = Bounds { charge_pv_only: cpv, discharge_load_only: dlo, load_w: load, import_ceiling_w: ceil };
                            let w = i32::from(foxess_h1::ac_word(&json!({"command": kind, "powerW": p}), pv, &b) as i16);
                            let bat = pv as i32 - w; // + = Akku lädt
                            let ctx = format!("{kind} P={p} pv={pv} load={load:?} ceil={ceil:?} pvOnly={cpv} loadOnly={dlo} -> wort {w}");
                            match kind {
                                "charge" => {
                                    assert!(bat >= 0 && f64::from(bat) <= p + 1.0, "I1/I2 {ctx}");
                                    if cpv {
                                        let sur = load.map_or(0.0, |l| (pv - l).max(0.0));
                                        assert!(f64::from(bat) <= sur + 1.0, "I3 {ctx}");
                                    }
                                    if let Some(c) = ceil {
                                        let allowed = load.map_or(0.0, |l| (c + pv - l).max(0.0));
                                        assert!(f64::from(bat) <= allowed + 1.0, "I5 {ctx}");
                                    }
                                }
                                "discharge" => {
                                    assert!(bat <= 0 && f64::from(-bat) <= p + 1.0, "I1/I2 {ctx}");
                                    if dlo {
                                        let net = load.map_or(0.0, |l| (l - pv).max(0.0));
                                        assert!(f64::from(-bat) <= net + 1.0, "I4 {ctx}");
                                    }
                                }
                                _ => assert!(bat.abs() <= 1, "Stop: Wort = PV {ctx}"),
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn netzdecke_zwingt_nie_zur_entladung_und_verkleinert_nur_die_ladung() {
    let b = Bounds { charge_pv_only: false, discharge_load_only: false, load_w: Some(5001.0), import_ceiling_w: Some(2000.0) };
    let w = |k: &str, p: f64, pv: f64| i32::from(foxess_h1::ac_word(&json!({"command": k, "powerW": p}), pv, &b) as i16);
    assert_eq!(w("stop", 0.0, 0.0), 0, "Stop bleibt Stop, auch wenn die Last die Decke übersteigt");
    assert_eq!(w("charge", 1000.0, 0.0), 0, "Ladung auf 0 verkleinert, nie in Entladung gekippt");
    assert_eq!(w("discharge", 1000.0, 0.0), 1000);
}

#[tokio::test]
async fn grid_share_sperre_begrenzt_das_entladen_auf_die_last() {
    // Ziel −2000 W (Export gewünscht), Last 1500, PV 0: ohne Sperre entlädt der Regler 1750 W (Export), mit Sperre höchstens die Last.
    let w = World { load: 1500.0, pv: 0.0, soc: 60.0, battery_w: 0.0, grid_w: 500.0, battery_at: None };
    let sim = Sim::new("foxess-h1", "batteryActuator", json!({}), image(0, 3660, 0, 0, 0), w, None);
    sim.set_grid_guard(dvhub_actuators::battery_core::GridGuard { share_locked: true, import_ceiling_w: None });
    let a = actuator(&sim);
    let r = a.apply_setpoint("gridSetpointW", &json!(-2000.0), &json!("eos_optimization"), &json!({})).await;
    assert_eq!(r["ok"], true, "{r}");
    let last = aw(&sim).into_iter().rfind(|w| w.1 == AP).expect("Sollwert geschrieben");
    assert!(i16::from_ne_bytes(last.2[0].to_ne_bytes()) <= 1500, "kein Export aus der gesperrten Batterie: {last:?}");
}

#[tokio::test]
async fn netzdecke_aus_dem_host_begrenzt_die_ladung_am_netzbezug() {
    // Last 2000, PV laut Messung 3000, Ziel +4000 W (Netzladen): der Regler lädt weit über 1000 W; die Decke 3000 W erlaubt bei
    // frischer PV 0 nur Bezug 3000 → Ladung höchstens 1000 W (Wort −1000), nicht −3500.
    let w = World { load: 2000.0, pv: 3000.0, soc: 60.0, battery_w: 0.0, grid_w: -1000.0, battery_at: None };
    let sim = Sim::new("foxess-h1", "batteryActuator", json!({}), image(0, 3660, 0, 0, 0), w, None);
    sim.set_grid_guard(dvhub_actuators::battery_core::GridGuard { share_locked: false, import_ceiling_w: Some(3000.0) });
    let a = actuator(&sim);
    let r = a.apply_setpoint("gridSetpointW", &json!(4000.0), &json!("eos_optimization"), &json!({})).await;
    assert_eq!(r["ok"], true, "{r}");
    let last = aw(&sim).into_iter().rfind(|w| w.1 == AP).expect("Sollwert geschrieben");
    assert_eq!(last.2, vec![neg(1000)], "{last:?}");
}

// ------------------------------------------------------------------------------------------ Engere Grenzen --

#[tokio::test]
async fn engere_grenze_wird_auch_bei_gleichem_ziel_neu_geschrieben() {
    let sim = sim_with(image(0, 3660, 0, 0, 0));
    let a = actuator(&sim);
    set(&a, 2000.0).await;
    assert_eq!(sim.h(AP), neg(350));
    // §14a/Anschluss: Netzbezug höchstens 3100 W bei Last 3000 → Ladung höchstens 100 W.
    sim.set_grid_guard(dvhub_actuators::battery_core::GridGuard { share_locked: false, import_ceiling_w: Some(3100.0) });
    sim.clear_writes();
    sim.advance(10000.0);
    a.tick().await;
    assert_eq!(aw(&sim), vec![(16, AP, vec![neg(100)])]);
}

// ---------------------------------------------------------------------------------------------- Schalter --

const SCHALTER: [&str; 2] = ["controlEnabled", "alleinigerSteuerer"];

#[tokio::test]
async fn jeder_der_zwei_schalter_nur_ein_json_true_zaehlt() {
    for sw in SCHALTER {
        for v in [None, Some(json!(false)), Some(json!("true")), Some(json!(1)), Some(json!(null))] {
            let sim = sim_with(image(0, 3660, 0, 1000, 500));
            match &v {
                None => {
                    sim.cfg.lock().unwrap()["foxess"].as_object_mut().unwrap().remove(sw);
                }
                Some(x) => sim.cfg.lock().unwrap()["foxess"][sw] = x.clone(),
            }
            let a = actuator(&sim);
            set(&a, -2000.0).await;
            a.tick().await;
            assert!(sim.writes().is_empty(), "{sw} {v:?}: {:?}", aw(&sim));
            assert!(!a.owns());
        }
    }
}

#[tokio::test]
async fn ausschalten_gibt_das_geraet_einmal_frei() {
    for sw in SCHALTER {
        let sim = sim_with(image(0, 3660, 0, 1000, 500));
        let a = actuator(&sim);
        assert_eq!(set(&a, -2000.0).await["ok"], true);
        sim.cfg.lock().unwrap()["foxess"][sw] = json!(false);
        sim.clear_writes();
        sim.advance(11000.0);
        a.tick().await;
        assert_eq!(aw(&sim), vec![(6, EN, vec![0])], "{sw}");
        sim.clear_writes();
        sim.advance(11000.0);
        a.tick().await;
        set(&a, -2000.0).await;
        assert!(sim.writes().is_empty(), "{sw}: {:?}", aw(&sim));
    }
}

#[tokio::test]
async fn schalter_wird_direkt_vor_jedem_write_geprueft() {
    // Der Schalter geht mitten im Schritt aus: nach dem Lesen der PV (vor Timeout/Enable/Sollwert) bzw. erst nach Enable (vor dem
    // Sollwert, beim Folgeschritt). Danach geht kein Steuer-Write mehr hinaus.
    for sw in SCHALTER {
        let sim = sim_with(image(0, 3660, 0, 1000, 500));
        let a = actuator(&sim);
        sim.switch_off_on_read(PV2, 0, sw);
        set(&a, -2000.0).await;
        assert!(sim.writes().iter().all(|w| w.address == EN && w.words == [0]), "{sw}: {:?}", aw(&sim));

        let sim = sim_with(image(0, 3660, 0, 1000, 500));
        let a = actuator(&sim);
        set(&a, -2000.0).await;
        sim.clear_writes();
        sim.switch_off_on_read(EN, 0, sw);
        sim.advance(10000.0);
        a.tick().await;
        assert!(sim.writes().iter().all(|w| w.address == EN && w.words == [0]), "{sw}: {:?}", aw(&sim));
    }
}

// ------------------------------------------------------------------------------------------------- Profil --

#[test]
fn profil_haengt_den_akku_an_den_aktuator_mit_lebenszeichen_weit_unter_dem_watchdog() {
    let p: Value = serde_json::from_str(include_str!("../../../packaging/hersteller/foxess-h1-steuerung.json")).unwrap();
    assert_eq!(configured_battery_actuators(&p), vec!["foxess-h1".to_string()]);
    assert!(dvhub_actuators::host::supports("foxess-h1"));
    let conf = p.pointer("/controlWrite/gridSetpointW");
    let o = resolve_regulator_options(conf, &FoxessH1::default().defaults());
    let ka = o["keepaliveMs"].as_f64().unwrap();
    assert_eq!(ka, 0.0, "kein eigener Lebenszeichen-Takt: jeder Regelschritt schreibt den Sollwert");
    let every = o["regulateEveryMs"].as_f64().unwrap();
    assert!(every <= 10_000.0 && every * 3.0 <= f64::from(foxess_h1::TIMEOUT_S) * 1000.0, "{every} ms gegen den Watchdog");
}

// ------------------------------------------------------------------------------ Gegenprüfung db1d2fe5 --

/// P2-2: Ein Lesefehler auf 44000 darf die Rückgabe nicht verschlucken (Not-Halt und Dienstende haben keinen zweiten Versuch).
#[tokio::test]
async fn freigabe_schreibt_enable_0_auch_wenn_44000_nicht_lesbar_ist() {
    for (reason, halted) in [("emergency_stop", true), ("shutdown", false)] {
        for fails in [1, 5] {
            let sim = sim_with(image(0, 3660, 0, 1000, 500));
            let a = actuator(&sim);
            set(&a, -2000.0).await;
            sim.clear_writes();
            sim.set_halted(halted);
            sim.fail_read(EN, 0, fails);
            a.release(reason).await;
            assert!(aw(&sim).contains(&(6, EN, vec![0])), "{reason} {fails}: {:?}", aw(&sim));
            assert_eq!(sim.h(EN), 0);
        }
    }
}

/// P3-2: Lehnt das Gerät 44002 dauernd ab, pendelt DVhub nicht im Regeltakt, sondern pausiert.
#[tokio::test]
async fn abgelehnte_sollwerte_fuehren_zu_einer_pause() {
    let sim = sim_with(image(0, 3660, 0, 0, 0));
    let a = actuator(&sim);
    sim.st.lock().unwrap().refuse = Some(Box::new(|w| (w.address == AP).then_some(4)));
    for t in 0..3600 {
        sim.advance(1000.0);
        if t % 15 == 0 {
            set(&a, -2000.0).await;
        }
        a.tick().await;
    }
    let n = |ad: u32| sim.writes().iter().filter(|w| w.address == ad).count();
    assert!(n(AP) >= 10 && n(AP) <= 20, "44002 je Stunde: {}", n(AP));
    assert!(n(EN) <= 40 && n(TO) <= 20, "EN {} TO {}", n(EN), n(TO));
    // Nimmt das Gerät wieder an, läuft es spätestens nach der Pause weiter.
    sim.st.lock().unwrap().refuse = None;
    sim.clear_writes();
    for t in 0..420 {
        sim.advance(1000.0);
        if t % 15 == 0 {
            set(&a, -2000.0).await;
        }
        a.tick().await;
    }
    assert!(n(AP) >= 5 && sim.h(EN) == 1, "{:?}", sim.writes().len());
}

/// P3-5: Der Regeltakt darf den Watchdog nicht überholen; andere Hersteller behalten ihre Einstellung.
#[test]
fn regeltakt_hoechstens_10_s_nur_fuer_foxess() {
    let conf = json!({"batteryActuator": {"regulateEveryMs": 60000}});
    assert_eq!(resolve_regulator_options(Some(&conf), &FoxessH1::default().defaults())["regulateEveryMs"], json!(10000));
    assert_eq!(resolve_regulator_options(Some(&conf), &dvhub_actuators::sofar::Sofar.defaults())["regulateEveryMs"], json!(60000));
}

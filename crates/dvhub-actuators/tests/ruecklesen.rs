//! Rücklesen mit Nachfrist (ein Gerät zeigt den neuen Wert erst bei der dritten Lesung), Huawei-Auffrischen kurz vor Ablauf
//! und Deye mit nicht verfügbarer Fernsteuerung.
#![allow(clippy::unwrap_used)]

mod sim;

use dvhub_actuators::battery_actuators::RegulatedActuator;
use dvhub_actuators::battery_core::{CoreDeps, Driver};
use dvhub_actuators::{deye_hp3, goodwe_et, huawei_sun2000};
use serde_json::{Value, json};
use sim::{Image, Sim, World, apply, core, ticks};
use std::sync::Arc;

fn goodwe() -> (Arc<Sim>, RegulatedActuator) {
    let mut i = Image::default();
    i.set(47505, 10).set(47511, 1).set(47512, 0);
    let w = World { load: 3000.0, soc: 60.0, grid_w: 1500.0, ..World::default() };
    let s = Sim::new("goodwe-et", "batteryActuator", json!({"maxPowerW": 10000}), i, w, None);
    let a = RegulatedActuator::new(Arc::clone(&s) as Arc<dyn CoreDeps>, Arc::new(goodwe_et::GoodweEt));
    (s, a)
}

async fn set(a: &RegulatedActuator, w: f64) -> Value {
    a.apply_setpoint("gridSetpointW", &json!(w), &json!("eos"), &json!({})).await
}

#[tokio::test]
async fn gemeinsamer_regler_wartet_auf_ein_traeges_geraet() {
    let (s, a) = goodwe();
    s.st.lock().unwrap().lag = 2;
    let r = set(&a, -2000.0).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(s.writes().len(), 1, "kein zweiter Write, nur zweites Lesen");
}

#[tokio::test]
async fn gemeinsamer_regler_scheitert_wenn_der_wert_nie_kommt() {
    let (s, a) = goodwe();
    s.st.lock().unwrap().lag = 100;
    let r = set(&a, -2000.0).await;
    assert!(r["error"].as_str().unwrap().contains("Rücklesung"), "{r}");
    let reads = s.st.lock().unwrap().reads.iter().filter(|r| r.1 == 47511).count();
    assert_eq!(reads, 1 + 4, "Übernahme-Lesung und vier Rücklesungen");
}

#[tokio::test]
async fn not_halt_beendet_das_warten_sofort() {
    let (s, a) = goodwe();
    s.st.lock().unwrap().lag = 100;
    let halt = Arc::clone(&s);
    let t0 = std::time::Instant::now();
    let (r, ()) = tokio::join!(set(&a, -2000.0), async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        halt.set_halted(true);
    });
    assert_eq!(r["error"], "emergency_stop_active", "{r}");
    assert!(t0.elapsed() < std::time::Duration::from_millis(600), "{:?}", t0.elapsed());
}

// ------------------------------------------------------------------------------------------------------- Huawei --

fn huawei() -> (Arc<Sim>, dvhub_actuators::battery_core::BatteryCore) {
    let mut i = Image::default();
    let b = b"SUN2000-10KTL-M1\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
    for k in 0..15u32 {
        i.set(30000 + k, i64::from(b[2 * k as usize]) << 8 | i64::from(b[2 * k as usize + 1]));
    }
    i.set(37760, 500);
    for a in [37113, 37765, 32064] {
        i.set(a, 0).set(a + 1, 0);
    }
    for a in [47075, 47077] {
        i.set(a, 0).set(a + 1, 5000);
    }
    for a in [47247, 47248, 47249, 47250] {
        i.set(a, 0);
    }
    i.set(47083, 0).set(47087, 1).set(47100, 0).set(47246, 0);
    // Wie ausgeliefert: ohne eigene Angabe zu `renewEveryMs`.
    let opts = json!({"bandW":300,"gain":0.7,"stepW":100,"regulateEveryMs":10000,"forcibleMinutes":5,"targetMaxAgeMs":120000,"configWritesPerDay":20});
    let w = World { load: 3000.0, soc: 60.0, grid_w: 1500.0, ..World::default() };
    let s = Sim::new("huawei-sun2000", "batteryLoop", opts, i, w, None);
    let c = core("huawei-sun2000", &s, Driver::P(Arc::new(huawei_sun2000::HuaweiSun2000)));
    (s, c)
}

#[tokio::test]
async fn huawei_erneuert_erst_kurz_vor_ablauf_und_nie_zu_spaet() {
    let (s, c) = huawei();
    assert_eq!(apply(&c, 3000.0).await["ok"], true);
    s.clear_writes();
    let mut seit_s = 0;
    let mut laengste = 0;
    let mut gesehen = 0;
    for _ in 0..180 {
        ticks(&c, &s, 1, 10_000.0, Some(3000.0)).await;
        seit_s += 10;
        laengste = laengste.max(seit_s);
        let n = s.writes().iter().filter(|w| w.address == 47083).count();
        if n > gesehen {
            gesehen = n;
            seit_s = 0;
        }
    }
    // 30 min: alle 3 min statt jede Minute; 5 min Dauer, also mindestens 110 s Luft.
    assert!((9..=11).contains(&gesehen), "{gesehen}");
    assert!(laengste <= 190, "{laengste}");
}

#[tokio::test]
async fn huawei_wiederholt_nach_einem_fehlschlag_vor_dem_ablauf() {
    let (s, c) = huawei();
    apply(&c, 3000.0).await;
    ticks(&c, &s, 17, 10_000.0, Some(3000.0)).await;
    s.clear_writes();
    // Zwei Takte lang lehnt der Dongle ab.
    s.st.lock().unwrap().refuse = Some(Box::new(|w| (w.address == 47083).then_some(6)));
    ticks(&c, &s, 2, 10_000.0, Some(3000.0)).await;
    s.st.lock().unwrap().refuse = None;
    s.clear_writes();
    ticks(&c, &s, 2, 10_000.0, Some(3000.0)).await;
    assert!(s.writes().iter().any(|w| w.address == 47083), "{:?}", s.writes().len());
}

#[tokio::test]
async fn huawei_treiber_wartet_auf_ein_traeges_geraet() {
    let (s, c) = huawei();
    s.st.lock().unwrap().lag = 2;
    let r = apply(&c, 3000.0).await;
    assert_eq!(r["ok"], true, "{r}");
}

// --------------------------------------------------------------------------------------------------------- Deye --

#[tokio::test]
async fn deye_fernsteuerung_0xffff_wird_benannt_und_nicht_beschrieben() {
    let mut i = Image::default();
    i.set(0, 6).set(20, 100_000 & 0xffff).set(21, 100_000 / 65536).set(142, 2).set(1100, 0xffff);
    for a in 1101..=1109 {
        i.set(a, 0xffff);
    }
    let opts = json!({"bandW":300,"gain":0.7,"stepW":100,"regulateEveryMs":10000,"powerMinIntervalMs":10000,"targetMaxAgeMs":120000,"watchdogS":60,"keepaliveMs":20000,"batteryPowerSign":1});
    let w = World { load: 2000.0, pv: 500.0, soc: 60.0, ..World::default() };
    let s = Sim::new("deye-hp3", "batteryActuator", opts, i, w, None);
    let c = core("deye-hp3", &s, Driver::A(Arc::new(deye_hp3::DeyeRemote::hp3())));
    let r = apply(&c, -2000.0).await;
    assert_eq!(r["error"], "remote_mode_unavailable", "{r}");
    ticks(&c, &s, 5, 60_000.0, Some(-2000.0)).await;
    assert!(s.writes().is_empty(), "{}", s.writes().len());
}

/// Ein Lebenszeichen hängt nicht am Regeltakt: Auch wenn nur alle 5 min geregelt wird, kommt es vor Ablauf der 60 s im Gerät.
#[tokio::test]
async fn deye_lebenszeichen_auch_bei_seltenem_regeltakt() {
    let mut i = Image::default();
    i.set(0, 6).set(20, 100_000 & 0xffff).set(21, 100_000 / 65536).set(142, 2);
    for a in 1100..=1109 {
        i.set(a, 0);
    }
    let opts = json!({"bandW":300,"gain":0.7,"stepW":100,"regulateEveryMs":300_000,"powerMinIntervalMs":10000,"targetMaxAgeMs":120000,"watchdogS":60,"keepaliveMs":20000,"batteryPowerSign":1});
    let w = World { load: 2000.0, pv: 500.0, soc: 60.0, ..World::default() };
    let s = Sim::new("deye-hp3", "batteryActuator", opts, i, w, None);
    let c = core("deye-hp3", &s, Driver::A(Arc::new(deye_hp3::DeyeRemote::hp3())));
    apply(&c, -2000.0).await;
    c.tick().await;
    assert!(!s.writes().is_empty(), "übernommen");
    s.clear_writes();
    let mut abstaende = vec![0u32];
    for t in 1..=110u32 {
        s.advance(1000.0);
        if t % 60 == 0 {
            apply(&c, -2000.0).await;
        }
        let vorher = s.writes().len();
        c.tick().await;
        if s.writes().len() > vorher {
            abstaende.push(t);
        }
    }
    let groesste = abstaende.windows(2).map(|p| p[1] - p[0]).max().unwrap_or(110).max(110 - abstaende[abstaende.len() - 1]);
    assert!(groesste < 60, "Lücke {groesste} s, Writes bei {abstaende:?}");
}

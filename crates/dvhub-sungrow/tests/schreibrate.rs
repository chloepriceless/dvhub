//! Schreibrate des Sungrow-Reglers an einer Grenze (Schreibschutz, 16.12.2026).
//!
//! Nachbau der Schwankungs-Simulation aus Stefans (szech77) Review der Energiezentrale (#163): Hauslast springt alle
//! 20 s zufällig um bis zu ±800 W, der Regler läuft im echten Takt (1 s fest bzw. 5 s ohne Antwortzeit), 4 h je Lauf,
//! 5 Läufe mit festen Startwerten. Gezählt werden die Draht-Writes je Register und Stunde am ECHTEN Schreibtor.
//!
//! Anlage: ein WR, Forced mode, Akku folgt dem Befehl sofort, Zähler = Last − PV + Akku. Drei Lagen:
//! * Netzladen an der Bezugsgrenze (8 kW, Grundlast 3,5 kW → frei knapp 4,5 kW, Sollwert 8000 W),
//! * Eigenverbrauch (Sollwert 0, Last 2 kW, keine PV → Entladen),
//! * PV-Überschuss (Sollwert 0, PV 6 kW, Last 2 kW → Laden aus PV).
//!
//! Dazu der Zeitversatz: der Zähler zeigt die Akku-Änderung erst 3 s später, der Akku sofort (Stefans
//! `GRID_FEEDBACK_S`). Ohne Abgleich zählt der Regler dieselbe Abweichung doppelt.

mod common;

use common::*;
use serde_json::json;

const HOUR_MS: i64 = 3_600_000;

/// Kleiner fester Zufallsgenerator (xorshift64*), damit die Läufe wiederholbar sind.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let x = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (x >> 11) as f64 / (1u64 << 53) as f64
    }
    fn uniform(&mut self, amp: f64) -> f64 {
        (self.next() * 2.0 - 1.0) * amp
    }
}

#[derive(Clone, Copy)]
struct Lage {
    setpoint_w: f64,
    base_load_w: f64,
    pv_w: f64,
    amp_w: f64,
    /// Fester Regeltakt (`sungrow.regulateEveryMs`), 0 = adaptiv (ohne Antwortzeit 5 s).
    takt_ms: f64,
    /// So lange zeigt der Zähler nach einer Akku-Änderung noch den alten Akku-Wert.
    meter_lag_ms: i64,
}

#[derive(Debug, Default)]
struct Ergebnis {
    /// Writes je Stunde: Leistung 13052, Befehl 13051, Modus 13050.
    power_h: f64,
    cmd_h: f64,
    mode_h: f64,
    /// Mittlere Abweichung des Netzbezugs vom Sollwert (W, Betrag), zeigt den Preis der Haltezeit.
    mean_dev_w: f64,
    /// Mittlerer Netzbezug über dem Sollwert (W): Bezug, den der Akku hätte decken können.
    mean_over_w: f64,
    /// Höchster Netzbezug (W).
    max_import_w: f64,
    /// Minuten je Stunde mit ungewolltem Bezug über 200 W (Netz mehr als 200 W über dem Sollwert).
    over_200_min_h: f64,
}

fn cfg(takt_ms: f64) -> serde_json::Value {
    let mut sungrow = json!({ "controlMode": "forced", "heartbeatTimeoutS": 30 });
    if takt_ms > 0.0 {
        sungrow["regulateEveryMs"] = json!(takt_ms);
    }
    load_sungrow_config(json!({
        "gridPositiveMeans": "grid_import",
        "sungrow": sungrow,
        "gridConnection": { "limitKw": 8 },
        "optimizer": { "allowGridCharge": true, "maxChargeW": 10000, "maxDischargeW": 10000 },
    }))
}

fn akku_w(r: &Rig) -> f64 {
    let (mode, cmd, power) = dev_regs(r, MASTER_HOST);
    if mode != 2 {
        return 0.0;
    }
    match cmd {
        0xaa => f64::from(power),
        0xbb => -f64::from(power),
        _ => 0.0,
    }
}

async fn lauf(l: Lage, seed: u64, hours: i64) -> Ergebnis {
    let state = json!({
        "victron": { "errors": {}, "soc": 50, "fieldUpdatedAt": { "batteryPowerW": T0, "pvPowerW": T0, "selfConsumptionW": T0 },
                     "device": sungrow_device(json!({ "bdcRatedW": 10000 })), "batteryPowerW": 0, "pvPowerW": l.pv_w,
                     "selfConsumptionW": l.base_load_w },
        "meter": { "ok": true, "updatedAt": T0, "grid_total_w": l.base_load_w - l.pv_w }, "ctrl": {},
    });
    let guard = std::env::var("SR_OHNE_SCHUTZ").is_err();
    let r = build_with(cfg(l.takt_ms), state, None, sungrow_image(), false, move |d| d.write_guard = guard);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ seed.wrapping_mul(0x1234_5678_9abc_def1));
    let mut load = l.base_load_w;
    // Zähler mit Zeitversatz: er sieht den Akku-Wert von vor `meter_lag_ms` (Verzögerungsleitung).
    let mut batt_hist: std::collections::VecDeque<(i64, f64)> = std::collections::VecDeque::new();
    let end = T0 + hours * HOUR_MS;
    let (mut n, mut sum_dev, mut sum_over, mut max_imp, mut over_200_s) = (0.0, 0.0, 0.0, f64::MIN, 0.0);
    let mut warm = true;
    let mut t = T0;
    while t < end {
        if (t - T0) % 20_000 == 0 {
            load = l.base_load_w + rng.uniform(l.amp_w);
        }
        let batt = akku_w(&r);
        batt_hist.push_back((t, batt));
        while batt_hist.len() > 1 && batt_hist[1].0 <= t - l.meter_lag_ms {
            batt_hist.pop_front();
        }
        let meter_batt = batt_hist[0].1;
        let grid = load - l.pv_w + meter_batt;
        tel(&r, grid, batt, load, l.pv_w, None, None);
        if (t - T0) % 15_000 == 0 {
            r.ems.apply_setpoint(l.setpoint_w, "eos", false, false, false).await;
        } else {
            r.ems.tick().await;
        }
        // Die erste Minute (Eintritt in Forced mode) zählt nicht mit.
        if warm && t - T0 >= 60_000 {
            warm = false;
            r.bus.clear_log();
        }
        if !warm {
            let real_grid = load - l.pv_w + akku_w(&r);
            sum_dev += (real_grid - l.setpoint_w.min(8000.0)).abs();
            sum_over += (real_grid - l.setpoint_w.min(8000.0)).max(0.0);
            max_imp = max_imp.max(real_grid);
            if real_grid - l.setpoint_w.min(8000.0) > 200.0 {
                over_200_s += 1.0;
            }
            n += 1.0;
        }
        t += 1000;
        r.clock.advance(1000);
    }
    let h = (end - T0 - 60_000) as f64 / HOUR_MS as f64;
    let count = |adr: u16| r.bus.log().iter().filter(|e| e.starts_with(&format!("M:{adr}="))).count() as f64 / h;
    Ergebnis {
        power_h: count(POWER),
        cmd_h: count(CMD),
        mode_h: count(MODE),
        mean_dev_w: sum_dev / n,
        mean_over_w: sum_over / n,
        max_import_w: max_imp,
        over_200_min_h: over_200_s / 60.0 / h,
    }
}

async fn fuenf_laeufe(name: &str, l: Lage) -> Vec<Ergebnis> {
    let mut v = Vec::new();
    for seed in 1..=5 {
        let e = lauf(l, seed, 4).await;
        eprintln!(
            "{name} Lauf {seed}: 13052 {:.1}/h, 13051 {:.1}/h, 13050 {:.1}/h, Abweichung {:.0} W, Bezug über Soll {:.0} W, max. Bezug {:.0} W, über 200 W {:.1} min/h",
            e.power_h, e.cmd_h, e.mode_h, e.mean_dev_w, e.mean_over_w, e.max_import_w, e.over_200_min_h
        );
        v.push(e);
    }
    v
}

/// Grenzen je Lage (SG-2, 16.12.2026): Maßstab ist der Netzbezug nahe am Sollwert, Writes je Stunde werden nur
/// mitgeschrieben. Gemessen (5 × 4 h): ohne Schutz Eigenverbrauch 51 W mittleres Netzabweichen, 0,5 min/h Bezug > 200 W
/// über dem Sollwert; mit Schutz (Abgleich 10 s, Totband 100 W) 72 W / 5,5 min/h; mit der alten Haltezeit 120 s / 300 W
/// 477 W / 38,5 min/h. Die Grenzen liegen mit Abstand über dem gewählten Stand und weit unter 120 s.
/// Mit 3 s Zählerversatz ohne Schutz: 2847–2855 Leistungs-Writes/h, 640 Befehls-Writes/h, bis 12,3 kW Bezug an der
/// 8-kW-Grenze, 27,3 min/h über 200 W; mit Schutz 530–578/h, keine Befehls-Writes, höchstens 8,45 kW.
struct Grenze {
    /// Höchstens so viele Leistungs-Writes je Stunde (nur gegen Aufschwingen).
    power_h: f64,
    /// Bezugsgrenze (W): darf höchstens um einen Lastsprung (bis 1600 W) bis zum nächsten Takt überschritten werden.
    limit_w: Option<f64>,
    /// Höchstes mittleres Netzabweichen vom Sollwert (W).
    max_dev_w: f64,
    /// Höchstens so viele Minuten je Stunde mit Bezug > 200 W über dem Sollwert.
    max_over_200_min_h: f64,
}

fn pruefe(name: &str, v: &[Ergebnis], g: Grenze) {
    for (i, e) in v.iter().enumerate() {
        let lauf = i + 1;
        assert!(e.power_h <= g.power_h, "{name} Lauf {lauf}: {:.1} Leistungs-Writes je Stunde (höchstens {})", e.power_h, g.power_h);
        // Kein Pendeln: die Regelung wechselt nicht selbst zwischen Laden und Entladen.
        assert!(e.cmd_h == 0.0, "{name} Lauf {lauf}: {:.1} Befehls-Writes je Stunde (Pendeln)", e.cmd_h);
        assert!(e.mode_h <= 1.0, "{name} Lauf {lauf}: Moduswechsel {:.1}/h", e.mode_h);
        assert!(e.mean_dev_w <= g.max_dev_w, "{name} Lauf {lauf}: im Mittel {:.0} W vom Sollwert entfernt", e.mean_dev_w);
        assert!(
            e.over_200_min_h <= g.max_over_200_min_h,
            "{name} Lauf {lauf}: {:.1} min/h Bezug > 200 W über dem Sollwert",
            e.over_200_min_h
        );
        if let Some(l) = g.limit_w {
            assert!(e.max_import_w <= l + 1600.0, "{name} Lauf {lauf}: Bezug {:.0} W über der Grenze {l:.0} W", e.max_import_w);
        }
    }
}

#[tokio::test]
async fn netzladen_an_der_bezugsgrenze_takt_1s() {
    let l = Lage { setpoint_w: 8000.0, base_load_w: 3500.0, pv_w: 0.0, amp_w: 800.0, takt_ms: 1000.0, meter_lag_ms: 0 };
    let v = fuenf_laeufe("Netzladen 1 s", l).await;
    pruefe("Netzladen 1 s", &v, Grenze { power_h: 300.0, limit_w: Some(8000.0), max_dev_w: 150.0, max_over_200_min_h: 2.0 });
}

#[tokio::test]
async fn netzladen_an_der_bezugsgrenze_takt_5s() {
    let l = Lage { setpoint_w: 8000.0, base_load_w: 3500.0, pv_w: 0.0, amp_w: 800.0, takt_ms: 0.0, meter_lag_ms: 0 };
    let v = fuenf_laeufe("Netzladen 5 s", l).await;
    pruefe("Netzladen 5 s", &v, Grenze { power_h: 300.0, limit_w: Some(8000.0), max_dev_w: 200.0, max_over_200_min_h: 4.0 });
}

#[tokio::test]
async fn eigenverbrauch_entladen_takt_1s() {
    let l = Lage { setpoint_w: 0.0, base_load_w: 2000.0, pv_w: 0.0, amp_w: 800.0, takt_ms: 1000.0, meter_lag_ms: 0 };
    let v = fuenf_laeufe("Eigenverbrauch 1 s", l).await;
    pruefe("Eigenverbrauch 1 s", &v, Grenze { power_h: 300.0, limit_w: None, max_dev_w: 100.0, max_over_200_min_h: 8.0 });
}

#[tokio::test]
async fn pv_ueberschuss_laden_takt_1s() {
    let l = Lage { setpoint_w: 0.0, base_load_w: 2000.0, pv_w: 6000.0, amp_w: 800.0, takt_ms: 1000.0, meter_lag_ms: 0 };
    let v = fuenf_laeufe("PV-Überschuss 1 s", l).await;
    pruefe("PV-Überschuss 1 s", &v, Grenze { power_h: 300.0, limit_w: None, max_dev_w: 100.0, max_over_200_min_h: 1.0 });
}

/// Zeitversatz Zähler/Akku: der Akku meldet die neue Leistung sofort, der Zähler erst 3 s später. Ohne Abgleich
/// verplant der Regler den alten Netzwert ein zweites Mal und schwingt (2847–2855 Writes/h, 12,3 kW Bezug). Das
/// Netzabweichen liegt hier unter dem Sollwert (der Akku lädt weniger als er dürfte), nicht im Bezug.
#[tokio::test]
async fn verzoegerter_zaehler_zaehlt_nicht_doppelt() {
    let l = Lage { setpoint_w: 8000.0, base_load_w: 3500.0, pv_w: 0.0, amp_w: 800.0, takt_ms: 1000.0, meter_lag_ms: 3000 };
    let v = fuenf_laeufe("Zähler 3 s verzögert", l).await;
    pruefe("Zähler 3 s verzögert", &v, Grenze { power_h: 700.0, limit_w: Some(8000.0), max_dev_w: 500.0, max_over_200_min_h: 2.0 });
}

// ---------------------------------------------------------------------------------------------------------------------
// Einzelne Regeln des Schreibschutzes: wann ein Leistungs-Write sofort kommt und wann er wartet.

/// Fährt die Anlage `secs` Sekunden im 1-s-Takt; `load(t)`/`setpoint(t)` mit `t` = Sekunden seit Start. Liefert die
/// Leistungs-Writes (13052) als (Sekunde, Wert).
async fn fahre(r: &Rig, secs: i64, pv_w: f64, load: impl Fn(i64) -> f64, setpoint: impl Fn(i64) -> f64) -> Vec<(i64, u16)> {
    let mut out = Vec::new();
    for s in 0..secs {
        let batt = akku_w(r);
        let l = load(s);
        tel(r, l - pv_w + batt, batt, l, pv_w, None, None);
        let n = r.bus.log().len();
        if s % 15 == 0 || (s > 0 && setpoint(s) != setpoint(s - 1)) {
            r.ems.apply_setpoint(setpoint(s), "eos", false, false, false).await;
        } else {
            r.ems.tick().await;
        }
        for e in &r.bus.log()[n..] {
            if let Some(v) = e.strip_prefix(&format!("M:{POWER}=")) {
                out.push((s, v.parse().expect("Wert")));
            }
        }
        r.clock.advance(1000);
    }
    out
}

fn anlage(pv_w: f64, load_w: f64) -> Rig {
    let state = json!({
        "victron": { "errors": {}, "soc": 50, "fieldUpdatedAt": { "batteryPowerW": T0, "pvPowerW": T0, "selfConsumptionW": T0 },
                     "device": sungrow_device(json!({ "bdcRatedW": 10000 })), "batteryPowerW": 0, "pvPowerW": pv_w,
                     "selfConsumptionW": load_w },
        "meter": { "ok": true, "updatedAt": T0, "grid_total_w": load_w - pv_w }, "ctrl": {},
    });
    let guard = std::env::var("SR_OHNE_SCHUTZ").is_err();
    build_with(cfg(1000.0), state, None, sungrow_image(), false, move |d| d.write_guard = guard)
}

fn writes_in(w: &[(i64, u16)], from: i64, to: i64) -> Vec<(i64, u16)> {
    w.iter().copied().filter(|(s, _)| *s >= from && *s < to).collect()
}

/// Netzladen an der Grenze: steigt die Last, sinkt die Ladeleistung im nächsten Takt; fällt sie wieder, steigt die
/// Ladeleistung ebenfalls sofort (SG-2: keine Haltezeit). Nur eine zweite Erhöhung innerhalb von 10 s nach einer
/// Erhöhung wartet den Abgleich ab.
#[tokio::test]
async fn senken_und_erhoehen_sofort_nur_abgleich_wartet() {
    let r = anlage(0.0, 3500.0);
    let last = |s: i64| match s {
        200..300 => 4300.0,
        300..303 => 3700.0,
        _ => 3000.0,
    };
    let w = fahre(&r, 400, 0.0, last, |_| 8000.0).await;
    let senken = writes_in(&w, 200, 300);
    assert!(senken.first().is_some_and(|(s, _)| *s <= 201), "Senken nicht sofort: {senken:?}");
    let erhoehen = writes_in(&w, 300, 400);
    assert!(erhoehen.first().is_some_and(|(s, _)| *s == 300), "Erhöhen nicht sofort: {w:?}");
    let erste = erhoehen[0].0;
    let zweite = erhoehen.iter().find(|(s, _)| *s > erste).map(|(s, _)| *s).expect("zweite Erhöhung");
    assert!(zweite >= erste + 10, "zweite Erhöhung vor dem Abgleich: {erhoehen:?}");
    assert!(zweite <= erste + 12, "zweite Erhöhung zu spät: {erhoehen:?}");
}

/// Bezug über der Bezugsgrenze: mehr Entladen gilt sofort, auch während der Haltezeit.
#[tokio::test]
async fn bezugsgrenze_ueberschritten_entladen_sofort() {
    let r = anlage(0.0, 9000.0);
    let w = fahre(&r, 300, 0.0, |s| if s >= 200 { 9800.0 } else { 9000.0 }, |_| 8000.0).await;
    let vorher = writes_in(&w, 100, 200);
    assert!(vorher.is_empty(), "vor dem Sprung eingeregelt: {vorher:?}");
    let nachher = writes_in(&w, 200, 300);
    assert!(nachher.first().is_some_and(|(s, _)| *s <= 201), "Entladen über der Grenze nicht sofort erhöht: {w:?}");
    assert_eq!(dev_regs(&r, MASTER_HOST).1, 0xbb, "entlädt");
}

/// Einspeisung gesperrt (Negativpreis) und es wird eingespeist: mehr Laden gilt sofort, auch im Abgleich. Die Last fällt
/// zweimal kurz hintereinander (mehr Laden, dann noch mehr): mit Sperre beide sofort, ohne Sperre wartet die zweite
/// den Abgleich von 10 s ab.
#[tokio::test]
async fn einspeisung_gesperrt_laden_sofort() {
    let last = |s: i64| match s {
        0..150 => 2000.0,
        150..153 => 1200.0,
        _ => 400.0,
    };
    let r = anlage(6000.0, 2000.0);
    r.env.set_state(&["ctrl", "negativePriceActive"], json!(true));
    let w = fahre(&r, 200, 6000.0, last, |_| 0.0).await;
    let nachher = writes_in(&w, 150, 200);
    assert!(nachher.first().is_some_and(|(s, _)| *s == 150), "mehr Laden nicht sofort: {w:?}");
    assert!(nachher.iter().any(|(s, _)| (153..=154).contains(s)), "zweite Erhöhung bei gesperrter Einspeisung nicht sofort: {w:?}");
    // Gegenprobe ohne Sperre: die zweite Erhöhung wartet den Abgleich ab.
    let r = anlage(6000.0, 2000.0);
    let w = fahre(&r, 200, 6000.0, last, |_| 0.0).await;
    let nachher = writes_in(&w, 150, 200);
    assert!(nachher.first().is_some_and(|(s, _)| *s == 150), "{w:?}");
    assert!(nachher.iter().skip(1).all(|(s, _)| *s >= 160), "ohne Sperre erhöht vor dem Abgleich: {w:?}");
}

/// Codex dev/1.1 P2: Endet die Übernahme (Freigabe; Not-Halt und Endpunktwechsel gehen über denselben Weg), beginnt
/// der Schreibschutz neu. Eine spätere Übernahme mit demselben Sollwert erbt weder Abgleich noch Einschwingbeginn.
#[tokio::test]
async fn freigabe_leert_den_schreibschutz() {
    let r = anlage(0.0, 2000.0);
    let _ = fahre(&r, 60, 0.0, |_| 2000.0, |_| 0.0).await;
    assert!(r.ems.debug_hold_applied().await, "nach 60 s Entladen ist eine Vorgabe gemerkt");
    let rel = r.ems.force_release("manual_release", None).await;
    assert_eq!(rel["ok"], true, "{rel}");
    assert!(!r.ems.debug_hold_applied().await, "Freigabe hat den Schreibschutz nicht geleert");
}

/// Ein neuer Sollwert ist ein neuer Zielzustand: der Regler stellt ihn ohne Haltezeit ein.
#[tokio::test]
async fn neuer_sollwert_ohne_haltezeit() {
    let r = anlage(0.0, 2000.0);
    let w = fahre(&r, 300, 0.0, |_| 2000.0, |s| if s >= 200 { -3000.0 } else { 0.0 }).await;
    let nachher = writes_in(&w, 200, 300);
    assert!(nachher.first().is_some_and(|(s, _)| *s == 200), "neuer Sollwert nicht sofort: {w:?}");
    // Eingeregelt innerhalb der Einschwingzeit: Netz bei −3000 W ± 100 W.
    let netz = 2000.0 + akku_w(&r);
    assert!((netz + 3000.0).abs() <= 150.0, "nicht eingeregelt: Netz {netz} W, Writes {nachher:?}");
}

/// Codex P1 (16.12.): Senken innerhalb des Abgleichs. PV-Laden 4 kW, der Überschuss fällt zweimal kurz hintereinander:
/// beide Senkungen gelten sofort, sonst lüde der Akku aus dem Netz.
#[tokio::test]
async fn zweimal_senken_kurz_hintereinander_sofort() {
    let r = anlage(6000.0, 2000.0);
    let last = |s: i64| match s {
        0..100 => 2000.0,
        100..104 => 3000.0,
        _ => 5000.0,
    };
    let w = fahre(&r, 130, 6000.0, last, |_| 0.0).await;
    let senken = writes_in(&w, 100, 110);
    assert!(senken.iter().any(|(s, _)| *s == 100) && senken.iter().any(|(s, _)| *s == 104), "beide Senkungen sofort: {w:?}");
    let netz = 5000.0 - 6000.0 + akku_w(&r);
    assert!(netz <= 150.0, "kein Netzladen: Netz {netz} W, Writes {w:?}");
}

/// Codex P1 (16.12.): Bezugs-Sollwert als Deckel (Peak Shaving, §14a), hier 5 kW unter der Bezugsgrenze von 8 kW.
/// Der Akku entlädt, damit der Bezug beim Sollwert bleibt; steigt die Last um weniger als den Abstand von 300 W,
/// entlädt er trotzdem sofort mehr.
#[tokio::test]
async fn bezugs_sollwert_kleiner_anstieg_entladen_sofort() {
    let r = anlage(0.0, 7000.0);
    let w = fahre(&r, 300, 0.0, |s| if s >= 200 { 7250.0 } else { 7000.0 }, |_| 5000.0).await;
    let nachher = writes_in(&w, 200, 300);
    assert!(nachher.first().is_some_and(|(s, _)| *s <= 201), "kleiner Anstieg über dem Deckel nicht sofort: {w:?}");
    let netz = 7250.0 + akku_w(&r);
    assert!(netz <= 5000.0 + 100.0, "Bezug {netz} W über dem Deckel, Writes {w:?}");
}

/// Zeigt der Wechselrichter den neuen Modus erst kurz danach, ist der Befehl gelungen (Nachfrist beim Rücklesen).
#[tokio::test]
async fn ruecklesen_wartet_auf_ein_traeges_geraet() {
    let bus: std::sync::Arc<std::sync::OnceLock<Bus>> = Default::default();
    let spaet = bus.clone();
    let state = json!({
        "victron": { "errors": {}, "soc": 50, "fieldUpdatedAt": { "batteryPowerW": T0, "pvPowerW": T0, "selfConsumptionW": T0 },
                     "device": sungrow_device(json!({ "bdcRatedW": 10000 })), "batteryPowerW": 0, "pvPowerW": 0,
                     "selfConsumptionW": 2000 },
        "meter": { "ok": true, "updatedAt": T0, "grid_total_w": 2000 }, "ctrl": {},
    });
    let r = build_with(cfg(5000.0), state, None, sungrow_image(), false, move |d| {
        let spaet = spaet.clone();
        d.sleep = std::sync::Arc::new(move |ms| {
            if ms == 200
                && let Some(b) = spaet.get()
            {
                b.with(MASTER_HOST, |g| g.image.holding.insert(MODE, 2));
            }
            Box::pin(async {})
        });
    });
    let _ = bus.set(r.bus.clone());
    r.bus.with(MASTER_HOST, |g| g.ignore_write_at = Some(MODE));
    let a = r.ems.apply_setpoint(-3000.0, "eos", false, false, false).await;
    assert_eq!(a["ok"], true, "{a}");
}

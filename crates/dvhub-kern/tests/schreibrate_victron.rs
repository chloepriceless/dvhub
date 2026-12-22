//! Schreibrate am Victron (Schreibschutz, 16.12.2026): Nachbau der Schwankungs-Simulation aus Stefans (szech77) Review
//! der Energiezentrale. Hauslast springt alle 20 s zufällig um bis zu ±800 W, der Regeltakt läuft im echten Takt
//! (`schedule.evaluateMs` 5000), 4 h je Lauf, 5 Läufe. Gezählt werden die Ops am Tor je Punkt und Stunde, getrennt nach
//! „neuer Wert“ und „gleicher Wert“ (Lebenszeichen).
//!
//! Bewertung: Der Netz-Sollwert 2716/2717 ist im GX flüchtig (`com.victronenergy.hub4 /Overrides/Setpoint`, RAM, Victron
//! Register-Liste) und muss ohnehin alle `controlKeepaliveMs` (5 s) neu geschrieben werden: dort schont weniger Schreiben
//! keinen Speicher, der Test zählt nur mit. Für die dauerhaften Einstellungen (2704 Entladegrenze, 2705 Ladestrom,
//! 2706 Einspeisegrenze, 2901 SoC-Boden) gilt die Obergrenze von 30 Writes je Stunde.

mod common;

use common::*;
use dvhub_core::Slice;
use dvhub_record::write::EngValue;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const HOURS: f64 = 4.0;
/// Dauerhafte Einstellungen im GX: höchstens so viele Writes je Stunde.
const MAX_PERSISTENT_WRITES_H: f64 = 30.0;
const PERSISTENT: [&str; 4] = ["maxDischargeW", "chargeCurrentA", "dvFeedInLimitW", "minSocPct"];

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let x = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (x >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn cfg() -> Value {
    json!({
        "manufacturer": "victron",
        "victron": {"transport": "modbus", "host": "192.0.2.10"},
        "gridPositiveMeans": "grid_import",
        "controlWrite": {
            "gridSetpointW": {"enabled": true, "fc": 16, "address": 2716, "writeType": "int32", "signed": true},
            "chargeCurrentA": {"enabled": true, "fc": 6, "address": 2705},
            "minSocPct": {"enabled": true, "fc": 6, "address": 2901},
            "maxDischargeW": {"enabled": true, "fc": 6, "address": 2704, "writeType": "int16", "signed": true, "scale": 10}
        },
        "schedule": {"rules": [], "defaultGridSetpointW": -50, "evaluateMs": 5000, "controlKeepaliveMs": 5000},
        "dvControl": {"enabled": false}
    })
}

#[derive(Default, Debug)]
struct Zahl {
    alle: f64,
    neu: f64,
    /// Kleinster und größter geschriebener Wert.
    min: f64,
    max: f64,
}

/// Ein Lauf: Last um `base_w` ±`amp_w`, PV `pv_w`; der Akku folgt dem Sollwert sofort (Netz = Sollwert, solange der Akku
/// kann). Liefert je Punkt (alle Ops, neue Werte) je Stunde.
#[derive(Clone, Copy, Default)]
enum Netz {
    #[default]
    Ohne,
    /// `dvhub_grid::services` (Peak Shaving, Netzanschluss, §14a-Dienst) eingesetzt.
    Dienste,
    /// §14a aktiv, Anteil des Speichers fest (W).
    P14a(f64),
}

struct P14aAnteil(f64);
impl dvhub_core::ports::GridHooks for P14aAnteil {
    fn p14a_battery_grid_w(&self) -> Option<f64> {
        Some(self.0)
    }
}

async fn lauf_sim(name: &str, c: Value, netz: Netz, seed: u64, base_w: f64, pv_w: f64, amp_w: f64) -> BTreeMap<String, Zahl> {
    let l = lauf(name, c).await;
    let _dienste = match netz {
        Netz::Dienste => Some(dvhub_grid::services(&l.kern.ctx)),
        Netz::P14a(w) => {
            l.kern.ctx.ports.grid_hooks.install(std::sync::Arc::new(P14aAnteil(w)));
            l.kern.ctx.state.writer(Slice::P14a).expect("§14a").set(json!({"active": true, "limitW": 4200, "source": "eebus"}));
            None
        }
        Netz::Ohne => None,
    };
    let mut rng = Rng(seed);
    let mut load = base_w;
    let mut last: BTreeMap<String, f64> = BTreeMap::new();
    let mut z: BTreeMap<String, Zahl> = BTreeMap::new();
    let steps = (HOURS * 3_600_000.0 / 5000.0) as i64;
    for i in 0..steps {
        if i % 4 == 0 {
            load = base_w + (rng.next() * 2.0 - 1.0) * amp_w;
        }
        let now = NOON + i * 5000;
        let sp = last.get("gridSetpointW").copied().unwrap_or(0.0);
        let batt = load - pv_w - sp; // > 0: Akku entlädt
        let f = ["soc", "pvTotalW", "pvPowerW", "selfConsumptionW", "batteryPowerW", "gridImportW"];
        l.victron.set(json!({"soc": 60, "pvTotalW": pv_w, "pvPowerW": pv_w, "selfConsumptionW": load, "batteryPowerW": -batt,
            "gridImportW": sp.max(0.0), "gridExportW": (-sp).max(0.0),
            "fieldUpdatedAt": f.iter().map(|k| (k.to_string(), json!(now))).collect::<serde_json::Map<_, _>>()}));
        l.meter.set(json!({"ok": true, "updatedAt": now, "grid_total_w": sp}));
        l.kern.evaluate_schedule().await;
        for o in l.spur.ops.lock().expect("Sperre").drain(..) {
            let EngValue::Number(v) = o.value else { continue };
            let e = z.entry(o.point.clone()).or_insert(Zahl { min: f64::INFINITY, max: f64::NEG_INFINITY, ..Default::default() });
            e.alle += 1.0;
            e.min = e.min.min(v);
            e.max = e.max.max(v);
            if last.get(&o.point) != Some(&v) {
                e.neu += 1.0;
            }
            last.insert(o.point, v);
        }
        l.clock.advance(5000);
    }
    for e in z.values_mut() {
        e.alle /= HOURS;
        e.neu /= HOURS;
    }
    z
}

async fn pruefe(lage: &str, c: Value, netz: Netz, base_w: f64, pv_w: f64) -> Vec<BTreeMap<String, Zahl>> {
    let mut out = Vec::new();
    for seed in 1..=5u64 {
        let z = lauf_sim(&format!("{lage}-{seed}"), c.clone(), netz, seed * 7919, base_w, pv_w, 800.0).await;
        let txt: Vec<String> =
            z.iter().map(|(p, e)| format!("{p} {:.0}/h (neu {:.1}/h, {:.0}…{:.0})", e.alle, e.neu, e.min, e.max)).collect();
        eprintln!("{lage} Lauf {seed}: {}", txt.join(", "));
        for p in PERSISTENT {
            let n = z.get(p).map_or(0.0, |e| e.alle);
            assert!(n <= MAX_PERSISTENT_WRITES_H, "{lage} Lauf {seed}: {p} {n:.1} Writes je Stunde");
        }
        out.push(z);
    }
    out
}

/// Normaler Sollwert (Standard −50 W): nur das Lebenszeichen, kein neuer Wert.
#[tokio::test]
async fn normaler_sollwert() {
    let z = pruefe("Standard", cfg(), Netz::Ohne, 2000.0, 0.0).await;
    for r in &z {
        assert!(r["gridSetpointW"].neu <= 1.0, "Standardwert ändert sich nicht: {:?}", r["gridSetpointW"]);
    }
}

/// EOS „Akku halten“ (Sollwert = Netto-Last − 300 W): folgt der Last.
#[tokio::test]
async fn eos_akku_halten() {
    let mut c = cfg();
    c["optimizer"] = json!({"enabled": true});
    c["schedule"]["rules"] = json!([{"id": "eos-1", "source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW",
        "value": 0, "closedLoopHold": true, "start": "00:00", "end": "23:59"}]);
    pruefe("EOS halten", c, Netz::Ohne, 3000.0, 1000.0).await;
}

/// Peak Shaving an der Bezugsgrenze (10 kW, Hebel Victron: Deckel auf den Sollwert, Freigabe 2704) mit Netzladen
/// 12 kW: der Deckel hält den Sollwert unter der Grenze.
#[tokio::test]
async fn peak_shaving_an_der_grenze() {
    let mut c = cfg();
    c["optimizer"] = json!({"enabled": true, "allowGridCharge": true});
    c["updateChannel"] = json!("dev"); // Peak Shaving ohne Lizenzprüfung (wie die Tests in dvhub-grid)
    c["peakShaving"] = json!({"enabled": true, "gridImportLimitW": 10000, "marginW": 300, "releaseHysteresisW": 500});
    c["points"] = json!({"maxDischargeW": {"enabled": true, "fc": 4, "address": 2704, "quantity": 1, "signed": true, "scale": 10}});
    c["schedule"]["rules"] = json!([{"id": "laden", "target": "gridSetpointW", "value": 12000, "start": "00:00", "end": "23:59"}]);
    let z = pruefe("Peak Shaving", c, Netz::Dienste, 6000.0, 0.0).await;
    for r in &z {
        let sp = &r["gridSetpointW"];
        assert!(sp.max <= 10_000.0, "Deckel greift nicht: {sp:?}");
    }
}

/// §14a aktiv: Netzladen 8 kW, Anteil des Speichers 4,2 kW → Sollwert gedeckelt.
#[tokio::test]
async fn p14a_deckel() {
    let mut c = cfg();
    c["optimizer"] = json!({"enabled": true, "allowGridCharge": true});
    c["schedule"]["rules"] = json!([{"id": "laden", "target": "gridSetpointW", "value": 8000, "start": "00:00", "end": "23:59"}]);
    let z = pruefe("§14a", c, Netz::P14a(4200.0), 2000.0, 0.0).await;
    for r in &z {
        let sp = &r["gridSetpointW"];
        assert!(sp.neu <= 1.0 && sp.max == 4200.0, "fester Anteil, fester Deckel: {sp:?}");
    }
}

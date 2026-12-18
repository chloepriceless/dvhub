//! Abspieltest: reine Exporte von Node `services/optimizer/grid-share.js` (@84694cce) gegen
//! `dvhub_control::grid_share` – `stepGridShare` (inkl. „Netzstrom zuerst ins Haus“), `gridShareExportCapW`,
//! `gridShareBatteryUncertain`, `gridShareLockApplies`. Der Tracker ist im Hook ausgenommen (schreibt Dateien).

mod common;

use common::{arg, num, opt_num, who};
use dvhub_config::js::to_number;
use dvhub_control::grid_share::{
    BatteryTelemetry, ContentCarry, EXPORT_MARGIN_W, StepInput, battery_uncertain, export_cap_w, lock_applies, step,
};
use dvhub_vectors::{Cursor, Vector, as_f64, diff, load, same};
use serde_json::{Value, json};

const MODUL: &str = "services/optimizer/grid-share.js";
const EXPORTE: [&str; 4] = ["stepGridShare", "gridShareExportCapW", "gridShareBatteryUncertain", "gridShareLockApplies"];

/// JS-Zahl eines Felds: fehlend/`null`/`''` → `None`, sonst `Number(v)`.
fn n(o: Option<&Value>, k: &str) -> Option<f64> {
    match o.and_then(|o| o.get(k)) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(x) => Some(to_number(Some(x))),
    }
}

fn rust(v: &Vector) -> Result<Value, String> {
    Ok(match v.function.as_str() {
        "stepGridShare" => {
            let g = arg(v, 0)?;
            let p = arg(v, 1)?;
            let p = p.as_ref();
            let carry = p.and_then(|o| o.get("contentCarry")).filter(|c| c.is_object()).map(|c| ContentCarry {
                // `===`: nur eine echte Zahl kann gleich sein
                stored_wh: c.get("storedWh").and_then(Value::as_f64),
                content_wh: n(Some(c), "contentWh"),
                moved_since_change_wh: n(Some(c), "movedSinceChangeWh"),
            });
            let input = StepInput {
                dt_ms: n(p, "dtMs"),
                grid_to_battery_w: n(p, "gridToBatteryW"),
                battery_to_home_w: n(p, "batteryToHomeW"),
                battery_to_grid_w: n(p, "batteryToGridW"),
                battery_charge_w: n(p, "batteryChargeW"),
                soc_pct: n(p, "socPct"),
                capacity_wh: n(p, "capacityWh"),
                floor_pct: n(p, "floorPct"),
                extra_in_wh: n(p, "extraInWh"),
                content_carry: carry,
            };
            let gw = match &g {
                None | Some(Value::Null) => None,
                Some(x) => Some(to_number(Some(x))),
            };
            let r = step(gw, &input);
            json!({
                "gridWh": num(r.grid_wh), "inWh": num(r.in_wh), "toHomeWh": num(r.to_home_wh), "toGridWh": num(r.to_grid_wh),
                "lossWh": num(r.loss_wh), "capLossWh": num(r.cap_loss_wh), "share": opt_num(r.share),
                "storedWh": opt_num(r.stored_wh), "contentWh": opt_num(r.content_wh),
                "movedSinceChangeWh": opt_num(r.moved_since_change_wh),
            })
        }
        "gridShareExportCapW" => {
            let p = arg(v, 0)?;
            let p = p.as_ref();
            // Vorgaben: bufferW = 0, marginW = 100 (nur bei undefined); `Number(x) || 0` macht die Funktion selbst.
            let raw = |k: &str| p.and_then(|o| o.get(k));
            let buffer = raw("bufferW").map_or(0.0, |x| to_number(Some(x)));
            let margin = raw("marginW").map_or(EXPORT_MARGIN_W, |x| to_number(Some(x)));
            num(export_cap_w(n(p, "pvAcW"), n(p, "pvDcW"), n(p, "loadW"), buffer, margin))
        }
        "gridShareBatteryUncertain" => {
            let victron = arg(v, 0)?;
            let opts = arg(v, 1)?;
            let mut cur = Cursor::new("nowMs", &v.ext);
            let now = match opts.as_ref().and_then(|o| o.get("nowMs")) {
                Some(x) => to_number(Some(x)),
                None => as_f64(cur.clock("Date.now").map_err(|e| e.to_string())?).ok_or("Uhr ohne Zahl")?,
            };
            cur.finish().map_err(|e| e.to_string())?;
            let max = to_number(opts.as_ref().and_then(|o| o.get("maxAgeMs")));
            let r = battery_uncertain(&BatteryTelemetry::from_json(victron.as_ref()), now, max);
            Value::Array(r.into_iter().map(|u| json!(u.as_str())).collect())
        }
        "gridShareLockApplies" => json!(lock_applies(arg(v, 0)?.as_ref())),
        f => return Err(format!("unbekannter Export {f}")),
    })
}

fn vectors() -> Vec<Vector> {
    load(MODUL).expect("Vektoren").into_iter().filter(Vector::replayable).collect()
}

#[test]
fn netzstrom_anteil_wie_node() {
    let mut fehler = Vec::new();
    let mut je_fn = std::collections::BTreeMap::<String, usize>::new();
    for v in vectors() {
        let want = v.returns().unwrap_or_else(|| panic!("{}: Node warf", who(&v)));
        match rust(&v) {
            Ok(got) if same(&got, want) => *je_fn.entry(v.function.clone()).or_default() += 1,
            Ok(got) => fehler.push(format!("{}: {}", who(&v), diff(&got, want).unwrap_or_default())),
            Err(e) => fehler.push(format!("{}: {e}", who(&v))),
        }
    }
    eprintln!("{MODUL}: gleich je Export {je_fn:?}");
    assert!(fehler.is_empty(), "Rust weicht von Node ab ({}):\n{}", fehler.len(), fehler.join("\n"));
    assert_eq!(je_fn.len(), EXPORTE.len(), "jeder Export verglichen");
    assert!(je_fn["stepGridShare"] >= 25);
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    for v in vectors() {
        let got = rust(&v).expect("unverfälscht");
        let want = v.returns().expect("Ergebnis");
        let falsch = match want {
            Value::Bool(b) => json!(!b),
            Value::Number(x) => json!(x.as_f64().unwrap_or(0.0) + 1.0),
            Value::Array(a) if a.is_empty() => json!(["soc_stale"]),
            Value::Array(a) => Value::Array(a[1..].to_vec()),
            Value::Object(m) => {
                let mut m = m.clone();
                let g = m.get("gridWh").and_then(Value::as_f64).unwrap_or(0.0);
                m.insert("gridWh".into(), json!(g + 1.0));
                Value::Object(m)
            }
            other => panic!("{}: unerwartete Form {other}", who(&v)),
        };
        assert!(!same(&got, &falsch), "{}: verfälschter Vektor bliebe grün", who(&v));
        n += 1;
    }
    assert!(n >= 45);
}

#[test]
fn jeder_export_hat_gegenstueck() {
    let pin = dvhub_vectors::Pin::read().expect("PIN.txt");
    for f in &pin.modul(MODUL).expect("Modul").fns {
        assert!(EXPORTE.contains(&f.name.as_str()), "neuer Export {} – Rust nachziehen", f.name);
    }
}

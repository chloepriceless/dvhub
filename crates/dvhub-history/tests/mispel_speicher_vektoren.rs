//! Abspieltest: Node 84694cce `services/mispel/mispel-calc.js` (Pauschal- und Abgrenzungsoption) und
//! `services/inverter-efficiency/storage.js` (Summen, Messbarkeit) gegen Rust. Vektoren aus
//! `tests/fixtures/grenz-vektoren.mjs` (feste Zufallsfolge, keine echten Daten).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_history::efficiency_storage as st;
use dvhub_history::mispel_calc as mc;
use dvhub_vectors::{Vector, diff, same};
use serde_json::{Map, Value, json};

fn load(file: &str) -> Vec<Vector> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(file);
    std::fs::read_to_string(p).expect("Vektoren").lines().filter(|l| !l.is_empty()).map(|l| Vector::parse(l).expect("Vektor")).collect()
}

/// JS `num(v)`: null/'' → null, sonst `Number(v)`, wenn endlich.
fn num(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(x) => Some(dvhub_config::js::to_number(Some(x))).filter(|n| n.is_finite()),
    }
}

/// JS `Number(x) || 0`.
fn n0(v: Option<&Value>) -> f64 {
    let x = dvhub_config::js::to_number(v);
    if x.is_nan() { 0.0 } else { x }
}

fn mslot(s: &Value) -> mc::MSlot {
    mc::MSlot {
        ts: String::new(),
        month: s.get("month").and_then(Value::as_str).unwrap_or_default().to_string(),
        import_kwh: n0(s.get("importKwh")),
        export_kwh: n0(s.get("exportKwh")),
        charge_kwh: n0(s.get("batteryChargeKwh")),
        discharge_kwh: n0(s.get("batteryDischargeKwh")),
        price: num(s.get("priceCtKwh")),
        aw_zero: s.get("awZero").and_then(Value::as_bool),
    }
}

fn period_json(p: &mc::Period) -> Value {
    json!({ "von": p.von, "bis": p.bis, "tr": p.tr, "trs": p.trs, "tk": p.tk, "rumpf": p.rumpf, "change": p.change })
}

fn period_of(v: &Value) -> mc::Period {
    let s = |k: &str| v[k].as_str().unwrap().to_string();
    let i = |k: &str| v[k].as_i64().unwrap();
    mc::Period {
        von: s("von"),
        bis: s("bis"),
        tr: i("tr"),
        trs: i("trs"),
        tk: i("tk"),
        rumpf: v["rumpf"].as_bool().unwrap(),
        change: v["change"].clone(),
    }
}

fn mispel(v: &Vector) -> Value {
    let a = &v.args;
    match v.function.as_str() {
        "daysInYear" => json!(mc::days_in_year(a[0].as_i64().unwrap())),
        "periodDays" => {
            let (tr, trs) = mc::period_days(a[0].as_str().unwrap(), a[1].as_str().unwrap());
            json!({ "tr": tr, "trs": trs })
        }
        "pauschalLimits" => {
            let o = &a[0];
            let tr = num(o.get("tr"));
            let trs = num(o.get("trs")).unwrap_or(f64::NAN);
            let tk = num(o.get("tk")).unwrap_or(365.0);
            let storage = num(o.get("storageKwh"));
            mc::pauschal_limits(o["kwp"].as_f64().unwrap(), storage, tr, trs, tk)
        }
        "periodsForYear" => {
            let o = &a[1];
            let changes = o["changes"].as_array().cloned().unwrap_or_default();
            Value::Array(mc::periods_for_year(a[0].as_i64().unwrap(), o.get("startDate"), &changes).iter().map(period_json).collect())
        }
        "plantForPeriod" => {
            let o = &a[1];
            let stages = o["storageAt"].as_object().cloned().unwrap_or_default();
            let at = move |d: &str| stages.get(d).and_then(Value::as_f64);
            let changes = o["changes"].as_array().cloned().unwrap_or_default();
            let (k, sk) = mc::plant_for_period(&period_of(&a[0]), num(o.get("kwp")), &at, &changes);
            json!({ "kwp": k, "storageKwh": sk })
        }
        "sumPauschalSlots" => {
            let slots: Vec<mc::MSlot> = a[0].as_array().unwrap().iter().map(mslot).collect();
            let (p7, p9, p14, n, ohne) = mc::sum_pauschal_slots(&slots);
            json!({ "P7": p7, "P9": p9, "P14": p14, "slots": n, "ohnePreis": ohne })
        }
        "pauschalYearEnd" => {
            let g = |k: &str| a[1][k].as_f64().unwrap();
            mc::pauschal_year_end(&a[0], g("P7"), g("P9"), g("P14"))
        }
        "abgrenzungMonths" => {
            let slots: Vec<mc::MSlot> = a[0].as_array().unwrap().iter().map(mslot).collect();
            mc::abgrenzung_months(&slots)
        }
        other => panic!("unbekannter Export {other}"),
    }
}

fn storage(v: &Vector) -> Value {
    let a = &v.args;
    match v.function.as_str() {
        "summarizeStorageRows" => {
            let rows: Vec<Map<String, Value>> = a[0].as_array().unwrap().iter().map(|r| r.as_object().cloned().unwrap()).collect();
            let zehn = |_: &str| Some(10.0);
            let stufen = |d: &str| if d < "2026-11-12" { Some(7.7) } else { None };
            match a[1].as_str().unwrap() {
                "10" => st::summarize_storage_rows(&rows, Some(&zehn)),
                "stufen" => st::summarize_storage_rows(&rows, Some(&stufen)),
                _ => st::summarize_storage_rows(&rows, None),
            }
        }
        "storageEfficiencyCapability" => st::storage_efficiency_capability(&a[0]),
        other => panic!("unbekannter Export {other}"),
    }
}

fn check(file: &str, min: usize, f: fn(&Vector) -> Value) {
    let vs = load(file);
    assert!(vs.len() >= min, "{file}: zu wenige Vektoren: {}", vs.len());
    let mut fehler = Vec::new();
    for v in &vs {
        let want = v.returns().expect("Ergebnis");
        let got = f(v);
        if !same(&got, want) {
            fehler.push(format!("{}: {}", v.function, diff(&got, want).unwrap_or_default()));
        }
    }
    assert!(fehler.is_empty(), "{file}: {} von {} abweichend:\n{}", fehler.len(), vs.len(), fehler[..fehler.len().min(10)].join("\n"));
}

#[test]
fn mispel_pauschal_und_abgrenzung_wie_node() {
    check("mispel-calc.jsonl", 370, mispel);
}

#[test]
fn speicher_wirkungsgrad_wie_node() {
    check("storage-efficiency.jsonl", 50, storage);
}

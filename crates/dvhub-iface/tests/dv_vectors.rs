//! Abspieltest: Node `dv-profile-check.js` und `dv-interface-luox.js` (reine Teile) @84694cce gegen
//! `dvhub_iface::{dv_profile_check, dv_interface_luox}`. Vektoren: `tools/dv-vectors.mjs` (Seed 4711).

use dvhub_iface::dv_interface_luox as luox;
use dvhub_iface::dv_profile_check::{DvRequest, classify_dv_request};
use serde_json::{Map, Value, json};

const DATA: &str = include_str!("data/dv.jsonl");

fn words(v: &[u16]) -> Value {
    json!(v)
}

fn u16s(v: &Value) -> Vec<u16> {
    v.as_array().map(|a| a.iter().map(|x| x.as_u64().expect("Wort") as u16).collect()).unwrap_or_default()
}

fn num(x: f64) -> Value {
    dvhub_config::js::num(if x == 0.0 { 0.0 } else { x })
}

fn rust(f: &str, a: &[Value]) -> Value {
    match f {
        "classify" => {
            let r = &a[1];
            let req = DvRequest {
                fc: r["fc"].as_u64().expect("fc") as u8,
                addr: r.get("addr").and_then(Value::as_u64).unwrap_or(0) as u16,
                qty: r.get("qty").and_then(Value::as_u64).unwrap_or(1) as u16,
                values: r.get("values").map(u16s).unwrap_or_default(),
            };
            classify_dv_request(a[0].as_str().unwrap_or_default(), &req).map_or(Value::Null, Value::String)
        }
        "profile" => json!(luox::dv_interface_profile(&a[0])),
        "feedIn" => num(luox::luox_feed_in_w(&a[0], &a[1])),
        "refW" => num(luox::luox_reference_power_w(&a[0])),
        "input" => words(&luox::luox_input_registers(&a[0], &a[1])),
        "holding" => words(&luox::luox_holding_registers(a.first().unwrap_or(&Value::Null))),
        "window" => {
            let regs = a[0].as_array().cloned().unwrap_or_default();
            words(&luox::read_window(&regs, a[1].as_u64().expect("addr") as usize, a[2].as_u64().expect("qty") as usize))
        }
        "apply" => {
            let w = luox::luox_apply_write(a.first().unwrap_or(&Value::Null), a[1].as_u64().expect("addr") as u16, &u16s(&a[2]));
            let mut m = Map::new();
            if let Some(e) = w.error {
                m.insert("error".into(), json!(e));
            }
            if let Some(s) = w.setpoint_pct {
                m.insert("setpointPct".into(), json!(s));
            }
            if let Some(d) = w.watchdog {
                m.insert("watchdog".into(), json!(d));
            }
            Value::Object(m)
        }
        "u32" => num(luox::words_to_u32(dvhub_config::js::to_number(Some(&a[0])), dvhub_config::js::to_number(Some(&a[1])))),
        other => panic!("unbekannt {other}"),
    }
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().zip(y).all(|((ka, va), (kb, vb))| ka == kb && same(va, vb)),
        _ => a == b,
    }
}

#[test]
fn dv_bausteine_wie_node() {
    let mut n = 0;
    let mut fehler = Vec::new();
    for l in DATA.lines() {
        let c: Value = serde_json::from_str(l).expect("Zeile");
        let f = c["fn"].as_str().expect("fn");
        // `undefined` fehlt im JSON: bei `holding`/`apply` ist das erste Argument dann `null`.
        let args = c["args"].as_array().cloned().unwrap_or_default();
        let got = rust(f, &args);
        n += 1;
        if !same(&got, &c["out"]) && fehler.len() < 10 {
            fehler.push(format!("{f} {}: Rust {got} Node {}", c["args"], c["out"]));
        }
    }
    assert!(n >= 7000, "Vektoren fehlen ({n})");
    assert!(fehler.is_empty(), "{} Abweichungen:\n{}", fehler.len(), fehler.join("\n"));
}

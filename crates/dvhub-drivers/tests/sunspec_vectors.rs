//! SunSpec-Scan gegen Node `sunspec.js` @ 8c0f34ea (`tools/node-vectors/point-read/sunspec.mjs`): Modellkette lesen
//! (Anfragen, Basis, Modelle bzw. Fehlertext wörtlich) und `sunspec`-Einträge auflösen (Adresse, abgeschaltet,
//! fehlende Modelle). Der Scan im Poll-Takt (Gruppen je Verbindung, 60-s-Wiederholung, Zähler/Phasen, `sfOffset`,
//! M160) ist in `point_read_poll_cycles.rs` gegen den echten Node-Poller belegt.

use dvhub_drivers::point_read::Conf;
use dvhub_drivers::sunspec::{Scan, resolve_sunspec, scan_sunspec_models};
use serde_json::{Value, json};
use std::cell::RefCell;

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

#[tokio::test]
async fn scan_und_aufloesung_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/sunspec.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let mut bad = Vec::new();
    let mut scans: Vec<(String, Scan)> = Vec::new();
    for s in d["scan"].as_array().expect("scan") {
        let id = s["id"].as_str().unwrap_or("?").to_string();
        let dev = &s["device"];
        let log = RefCell::new(Vec::new());
        let read = |address: u32, quantity: u16| {
            log.borrow_mut().push(json!({"address": address, "quantity": quantity}));
            let a = address.to_string();
            let res = if let Some(e) = dev["fail"][&a].as_str() {
                Err(e.to_string())
            } else if address > 0xffff {
                Err(format!("The value of \"value\" is out of range. It must be >= 0 and <= 65535. Received {address}"))
            } else {
                let mut out: Vec<u16> =
                    (0..u32::from(quantity)).map(|i| dev["regs"][(address + i).to_string()].as_u64().unwrap_or(0) as u16).collect();
                if let Some(k) = dev["short"][&a].as_u64() {
                    out.truncate(out.len().saturating_sub(k as usize));
                }
                Ok(out)
            };
            async move { res }
        };
        let got = match scan_sunspec_models(read).await {
            Ok(r) => {
                let models: Vec<Value> = r
                    .models
                    .iter()
                    .map(|m| json!({"id": m.id, "length": m.length, "headerAddress": m.header_address, "address": m.address}))
                    .collect();
                scans.push((id.clone(), r.clone()));
                json!({"base": r.base, "models": models})
            }
            Err(e) => json!({"error": e}),
        };
        if !same(&s["result"], &got) {
            bad.push(format!("{id}: node {} / rust {got}", s["result"]));
        }
        if !same(&s["requests"], &Value::Array(log.into_inner())) {
            bad.push(format!("{id}: Anfragen weichen ab"));
        }
    }
    for r in d["resolve"].as_array().expect("resolve") {
        let sid = r["scan"].as_str().unwrap_or("?");
        let Some((_, scan)) = scans.iter().find(|(i, _)| i == sid) else {
            bad.push(format!("{sid}: Scan fehlt in Rust"));
            continue;
        };
        let mut missing = Vec::new();
        for (name, conf) in r["points"].as_object().expect("points") {
            let Value::Object(c) = conf else { continue }; // kein Objekt: Node gibt es unverändert zurück
            let c: Conf = c.clone();
            let got = match resolve_sunspec(&c, scan) {
                Ok(x) => x,
                Err((x, model)) => {
                    missing.push(json!({"name": name, "model": model}));
                    x
                }
            };
            if !same(&r["resolved"][name], &Value::Object(got.clone())) {
                bad.push(format!("{sid} {name}: node {} / rust {}", r["resolved"][name], Value::Object(got)));
            }
        }
        if !same(&r["missing"], &Value::Array(missing.clone())) {
            bad.push(format!("{sid}: missing node {} / rust {missing:?}", r["missing"]));
        }
    }
    assert!(scans.len() >= 3, "zu wenige Scans");
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

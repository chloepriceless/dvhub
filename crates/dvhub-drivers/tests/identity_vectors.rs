//! Kennungsprobe E10 gegen Node `identity-probe.js` @ 8c0f34ea (`tools/node-vectors/point-read/identity.mjs`):
//! Normalisierung (Ergebnis bzw. Fehlertext wörtlich), Probe-Läufe gegen dasselbe Fake-Gerät (Anfragen, Status,
//! ausgeblendete Werte, Prüfungen, Meldungstext) und die Registertext-Dekodierung.

use dvhub_drivers::identity::{Kind, Probe, decode_register_string, normalize_identity_probe, run_identity_probe};
use dvhub_drivers::point_read::Conf;
use dvhub_drivers::poller::RegisterSource;
use dvhub_io::modbus::ReadRequest;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Normalisierte Probe in Nodes Form (`normalizeIdentityProbe`).
fn node_form(p: &Probe) -> Value {
    let checks: Vec<Value> = p
        .checks
        .iter()
        .map(|c| {
            let mut o = json!({"fc": c.fc, "address": c.address, "label": c.label});
            if let Some(u) = c.unit_id {
                o["unitId"] = json!(u);
            }
            match &c.kind {
                Kind::Prefix(s) => {
                    o["kind"] = json!("prefix");
                    o["prefix"] = json!(s);
                    o["quantity"] = json!(c.quantity);
                }
                Kind::Equals(list) => {
                    o["kind"] = json!("equals");
                    o["equals"] = list.iter().map(|x| dvhub_config::js::num(*x)).collect();
                    o["quantity"] = json!(c.quantity);
                    o["decode"] = Value::Object(c.decode.clone());
                }
                Kind::Range(lo, hi) => {
                    o["kind"] = json!("range");
                    o["range"] = json!([dvhub_config::js::num(*lo), dvhub_config::js::num(*hi)]);
                    o["quantity"] = json!(c.quantity);
                    o["decode"] = Value::Object(c.decode.clone());
                }
            }
            o
        })
        .collect();
    json!({"checks": checks, "hideOnMismatch": p.hide_on_mismatch, "everyMs": p.every_ms})
}

#[test]
fn kennungsprobe_normalisieren_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/identity.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let mut bad = Vec::new();
    let cases = d["normalize"].as_array().expect("normalize");
    for n in cases {
        let got = normalize_identity_probe(Some(&n["raw"]));
        let ok = match (&got, n.get("error")) {
            (Err(e), Some(Value::String(want))) => e == want,
            (Ok(p), None) => node_form(p) == n["out"],
            _ => false,
        };
        if !ok {
            bad.push(format!("{}\n    node {}\n    rust {:?}", n["raw"], n.get("error").unwrap_or(&n["out"]), got.map(|p| node_form(&p))));
        }
    }
    let strings = d["strings"].as_array().expect("strings");
    for s in strings {
        let regs: Vec<u16> = serde_json::from_value(s["regs"].clone()).expect("regs");
        if decode_register_string(&regs) != s["out"].as_str().unwrap_or("?") {
            bad.push(format!("Text {regs:?}: node {} / rust {:?}", s["out"], decode_register_string(&regs)));
        }
    }
    assert!(cases.len() > 50 && strings.len() >= 10, "zu wenige Fälle");
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

/// Fake-Gerät wie in identity.mjs: Wert je Adresse (Liste = Register ab der Adresse), Fehler, verkürzte Antwort.
#[derive(Clone)]
struct Dev {
    spec: Value,
    log: Arc<Mutex<Vec<ReadRequest>>>,
}

impl RegisterSource for Dev {
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.log.lock().expect("lock").push(req.clone());
        let a = req.address.to_string();
        let res = if let Some(e) = self.spec["fail"][&a].as_str() {
            Err(e.to_string())
        } else {
            let base = &self.spec["regs"][&a];
            let mut out: Vec<u16> = (0..usize::from(req.quantity))
                .map(|i| match base {
                    Value::Array(l) => l.get(i).and_then(Value::as_u64).unwrap_or(0) as u16,
                    v if i == 0 => v.as_u64().unwrap_or(0) as u16,
                    _ => 0,
                })
                .collect();
            if let Some(k) = self.spec["short"][&a].as_u64() {
                out.truncate(out.len().saturating_sub(k as usize));
            }
            Ok(out)
        };
        async move { res }
    }
}

#[tokio::test]
async fn kennungsprobe_laeufe_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/identity.json")).expect("json");
    let mut bad = Vec::new();
    let runs = d["run"].as_array().expect("run");
    for r in runs {
        let id = r["id"].as_str().unwrap_or("?");
        let probe = normalize_identity_probe(Some(&r["raw"])).expect("Probe gültig");
        let dev = Dev { spec: r["responses"].clone(), log: Arc::default() };
        let res = run_identity_probe(&probe, &dev, &Conf::new()).await;
        let got = serde_json::to_value(&res).expect("json");
        if got != r["result"] {
            bad.push(format!("{id}: Ergebnis\n    node {}\n    rust {got}", r["result"]));
        }
        let want: Vec<(u64, u64, u64, Option<u64>)> = r["requests"]
            .as_array()
            .expect("req")
            .iter()
            .map(|q| {
                (
                    q["fc"].as_u64().unwrap_or(0),
                    q["address"].as_u64().unwrap_or(0),
                    q["quantity"].as_u64().unwrap_or(0),
                    q["unitId"].as_u64(),
                )
            })
            .collect();
        let log = dev.log.lock().expect("lock").clone();
        let got_req: Vec<(u64, u64, u64, Option<u64>)> = log
            .iter()
            .zip(&want)
            .map(|(q, w)| (u64::from(q.fc), u64::from(q.address), u64::from(q.quantity), w.3.map(|_| u64::from(q.unit_id))))
            .collect();
        if log.len() != want.len() || got_req != want {
            bad.push(format!("{id}: Anfragen node {want:?} / rust {log:?}"));
        }
    }
    assert!(runs.len() > 20, "zu wenige Läufe");
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

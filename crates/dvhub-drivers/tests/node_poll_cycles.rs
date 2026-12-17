//! Differenzialtest gegen den echten Node-Poller (tools/node-vectors/poll-cycles.mjs):
//! fünf Szenarien × 40 Takte, gleiche effektive Config, gleiche Registerwörter/Fehler, gleiche
//! Uhr. Verglichen werden je Takt: angefragte Register in Reihenfolge, Zählerzustand, dvRegs,
//! gelesene Werte (bitgenau), Frische-Stempel, Fehler, abgeleitete Größen, Netzspannung, Backoff.
//!
//! Seit P3d stellt Rust auch den SunSpec-Geräte-Scan (Fronius: Unit 1 auf 40000/50000/0, alle 60 s) – er wird
//! mitverglichen. Ausgenommen bleibt nur die 2720-Rücklesung des Sollwert-Folge-Wächters (M3).

use dvhub_config::EffectiveConfig;
use dvhub_drivers::plan::build_plan;
use dvhub_drivers::poller::{Poller, RegisterSource};
use dvhub_io::modbus::ReadRequest;
use dvhub_types::FakeClock;
use serde_json::Value;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct Fake {
    answers: Arc<Mutex<Vec<Value>>>,
    seen: Arc<Mutex<Vec<(u8, u8, u16, u16)>>>,
}

impl RegisterSource for Fake {
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        // Beim Aufruf einreihen/aufzeichnen (Vertrag von RegisterSource).
        self.seen.lock().expect("lock").push((req.unit_id, req.fc, req.address, req.quantity));
        let answers = self.answers.lock().expect("lock").clone();
        async move { Self::answer(&answers, &req) }
    }
}

impl Fake {
    fn answer(answers: &[Value], req: &ReadRequest) -> Result<Vec<u16>, String> {
        let hit = answers.iter().find(|a| {
            a["unitId"].as_u64() == Some(u64::from(req.unit_id))
                && a["fc"].as_u64() == Some(u64::from(req.fc))
                && a["address"].as_u64() == Some(u64::from(req.address))
                && a["quantity"].as_u64() == Some(u64::from(req.quantity))
        });
        match hit {
            Some(a) if a["error"].is_string() => Err(a["error"].as_str().unwrap_or_default().to_string()),
            Some(a) => Ok(serde_json::from_value(a["words"].clone()).expect("words")),
            None => Err(format!("Fake: keine Antwort für {req:?}")),
        }
    }
}

/// Anfragen, die Rust bewusst (noch) nicht stellt: die eigene 2720-Rücklesung des Sollwert-Folge-Wächters (M3).
fn is_scan(r: &Value) -> bool {
    r["address"] == 2720
}

fn num_eq(a: &Value, b: Option<f64>) -> bool {
    match (a, b) {
        (Value::Null, None) => true,
        (Value::Number(n), Some(x)) => n.as_f64().is_some_and(|y| y == x),
        _ => false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn poll_durchlauf_gleich_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/poll_cycles.json")).expect("json");
    let mut diffs = Vec::new();
    let mut compared = 0usize;
    let mut locked = Vec::new();
    for sc in d["scenarios"].as_array().expect("scenarios") {
        let id = sc["id"].as_str().unwrap_or("?");
        let cfg = EffectiveConfig::new(sc["effectiveConfig"].clone());
        // Lesesperre (dvhub-config Positivliste, P3): Merkmale, deren Lese-Semantik Rust noch fehlt (Fronius:
        // SunSpec-Scan, m160_battery), liefern keinen Plan. Nur für Nicht-Victron zulässig; P3b hebt sie auf.
        let plan = match build_plan(&cfg) {
            Ok(p) => p,
            Err(e) if e.msg.starts_with("lesen nicht unterstützt") && sc["effectiveConfig"]["manufacturer"] != "victron" => {
                locked.push(id.to_string());
                continue;
            }
            Err(e) => panic!("plan {id}: {e:?}"),
        };
        let cycles = sc["cycles"].as_array().expect("cycles");
        let clock = FakeClock::new(cycles[0]["now"].as_i64().expect("now"));
        let fake = Fake { answers: Arc::new(Mutex::new(Vec::new())), seen: Arc::new(Mutex::new(Vec::new())) };
        let mut p = Poller::new(plan, fake.clone(), clock.clone());
        // Der Generator lässt Wanduhr und monotone Uhr gemeinsam laufen (je Takt + 2 s).
        let mut prev = cycles[0]["now"].as_i64().expect("now");
        for (i, c) in cycles.iter().enumerate() {
            let now = c["now"].as_i64().expect("now");
            clock.advance(now - prev);
            prev = now;
            *fake.answers.lock().expect("lock") = c["requests"].as_array().expect("req").clone();
            fake.seen.lock().expect("lock").clear();
            p.poll_once().await;
            for _ in 0..4 {
                tokio::task::yield_now().await;
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            p.apply_background();
            let tag = format!("{id} Takt {i}");
            // Anfragen in Reihenfolge
            let want: Vec<(u8, u8, u16, u16)> = c["requests"]
                .as_array()
                .expect("req")
                .iter()
                .filter(|r| !is_scan(r))
                .map(|r| {
                    (
                        r["unitId"].as_u64().unwrap_or(0) as u8,
                        r["fc"].as_u64().unwrap_or(0) as u8,
                        r["address"].as_u64().unwrap_or(0) as u16,
                        r["quantity"].as_u64().unwrap_or(0) as u16,
                    )
                })
                .collect();
            let got = fake.seen.lock().expect("lock").clone();
            if got != want {
                diffs.push(format!("{tag}: Anfragen\n  node {want:?}\n  rust {got:?}"));
            }
            // Zähler
            let m = &c["meter"];
            if m["ok"].as_bool() != Some(p.meter.ok)
                || !num_eq(&m["grid_total_w"], p.meter.grid_total_w)
                || !num_eq(&m["grid_l1_w"], p.meter.grid_l1_w)
                || !num_eq(&m["grid_l3_w"], p.meter.grid_l3_w)
                || m["consecutiveErrors"].as_u64().unwrap_or(0) != u64::from(p.meter.consecutive_errors)
                || m["error"].as_str() != p.meter.error.as_deref()
            {
                diffs.push(format!("{tag}: meter node {m} rust {:?}", p.meter));
            }
            let dv: Vec<u16> = serde_json::from_value(c["dvRegs"].clone()).expect("dv");
            if dv != p.dv_regs {
                diffs.push(format!("{tag}: dvRegs node {dv:?} rust {:?}", p.dv_regs));
            }
            // Werte, Stempel, Fehler
            let v = &c["victron"];
            for (k, nv) in v["values"].as_object().expect("values") {
                let rv = p.victron.values.get(k).copied().flatten();
                if !num_eq(nv, rv) {
                    diffs.push(format!("{tag}: {k} node {nv} rust {rv:?}"));
                }
            }
            let rkeys: Vec<&String> = p.victron.values.keys().collect();
            let nkeys: Vec<&String> = v["values"].as_object().expect("values").keys().collect();
            let mut a = rkeys.clone();
            a.sort();
            let mut b = nkeys.clone();
            b.sort();
            if a != b {
                diffs.push(format!("{tag}: Wert-Schlüssel node {b:?} rust {a:?}"));
            }
            let nfu: std::collections::BTreeMap<String, i64> = serde_json::from_value(v["fieldUpdatedAt"].clone()).expect("fu");
            if nfu != p.victron.field_updated_at {
                diffs.push(format!("{tag}: fieldUpdatedAt node {nfu:?} rust {:?}", p.victron.field_updated_at));
            }
            let nerr: std::collections::BTreeMap<String, String> = serde_json::from_value(v["errors"].clone()).expect("err");
            if nerr != p.victron.errors {
                diffs.push(format!("{tag}: errors node {nerr:?} rust {:?}", p.victron.errors));
            }
            let der = serde_json::to_value(&p.victron).expect("ser");
            for (k, nv) in v["derived"].as_object().expect("derived") {
                if !num_eq(nv, der[k].as_f64()) {
                    diffs.push(format!("{tag}: {k} node {nv} rust {}", der[k]));
                }
            }
            let ngv = &v["gridVoltage"];
            let rgv = p.victron.grid_voltage.as_ref().map(|g| serde_json::to_value(g).expect("gv"));
            match (ngv, rgv) {
                (Value::Null, None) => {}
                (n, Some(r)) if !n.is_null() => {
                    for k in ["l1", "l2", "l3", "frequencyHz", "updatedAt", "error"] {
                        if n[k] != r[k] && !(n[k].as_f64().is_some() && n[k].as_f64() == r[k].as_f64()) {
                            diffs.push(format!("{tag}: gridVoltage.{k} node {} rust {}", n[k], r[k]));
                        }
                    }
                }
                (n, r) => diffs.push(format!("{tag}: gridVoltage node {n} rust {r:?}")),
            }
            // Backoff (Formel aus polling.js, Basis = meterPollMs)
            let ce = p.meter.consecutive_errors;
            let base = 2000.0f64;
            let want_delay = if ce >= 3 { (base * 1.5f64.powi((ce - 3) as i32)).min(30_000.0) } else { base } as u64;
            if p.next_delay_ms() != want_delay {
                diffs.push(format!("{tag}: Verzögerung {} statt {want_delay}", p.next_delay_ms()));
            }
            compared += 1;
        }
    }
    // P3d: SunSpec-Scan und m160_battery in Rust – auch fronius-float liefert einen Plan.
    assert!(locked.is_empty(), "gesperrte Szenarien: {locked:?}");
    assert_eq!(compared, 200);
    assert!(diffs.is_empty(), "{} Abweichungen:\n{}", diffs.len(), diffs.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
}

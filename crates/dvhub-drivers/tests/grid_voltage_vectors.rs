//! `services/grid-voltage.js` @ 84694cce, Victron-Modbus-Zweig mit Unit-Suche, gegen Rust: Anfragen, `gridVoltage`,
//! Protokoll und gefundene Unit je Takt. Den Takt (30 s, Zählerfehler-Sperre) bildet der Test wie `onPoll` nach.

use dvhub_drivers::grid_voltage::{GvClocks, VictronGridSearch, grid_scan_order};
use dvhub_drivers::plan::ReadBase;
use dvhub_drivers::poller::RegisterSource;
use dvhub_io::modbus::ReadRequest;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Gx {
    gx: Arc<Mutex<Value>>,
    log: Arc<Mutex<Vec<Value>>>,
}

impl RegisterSource for Gx {
    fn read(&self, r: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.log.lock().expect("l").push(json!({ "unitId": r.unit_id, "fc": r.fc, "address": r.address, "quantity": r.quantity,
            "host": r.host, "port": r.port, "timeoutMs": r.timeout_ms }));
        let gx = self.gx.lock().expect("g").clone();
        let silent =
            gx["silent"] == "all" || gx["silent"].as_array().is_some_and(|s| s.iter().any(|u| u.as_u64() == Some(u64::from(r.unit_id))));
        let res = if silent {
            Err("modbus timeout".to_string())
        } else {
            match gx["units"].get(r.unit_id.to_string()) {
                None => Err("modbus exception 11 (gateway target device failed to respond)".to_string()),
                Some(u) => {
                    let mut regs = Vec::new();
                    let mut res = None;
                    for a in r.address..r.address + r.quantity {
                        match u.get(a.to_string()).and_then(Value::as_u64) {
                            Some(v) => regs.push(v as u16),
                            None if gx["short"] == true => {
                                res = Some(Ok(regs.clone()));
                                break;
                            }
                            None => {
                                res = Some(Err("modbus exception 2 (illegal data address)".to_string()));
                                break;
                            }
                        }
                    }
                    res.unwrap_or(Ok(regs))
                }
            }
        };
        async move { res }
    }
}

/// `sourceOf` + Plan: Victron (oder ohne Hersteller) mit Host; Unit `unitIdOrNull ?? 100`, Port `|| 502`, Frist `|| 1500`.
fn base_of(cfg: &Value) -> Option<ReadBase> {
    let man = cfg["manufacturer"].as_str().unwrap_or("");
    let v = &cfg["victron"];
    let host = v["host"].as_str().filter(|h| !h.is_empty())?;
    if !man.is_empty() && man != "victron" {
        return None;
    }
    Some(ReadBase {
        host: host.into(),
        port: v["port"].as_u64().map_or(502, |p| p as u16),
        unit_id: v["unitId"].as_u64().filter(|u| (1..=247).contains(u)).map_or(100, |u| u as u8),
        timeout_ms: v["timeoutMs"].as_u64().unwrap_or(1500),
    })
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

#[tokio::test]
async fn netzspannung_mit_unit_suche_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/grid_voltage.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let order: Vec<u64> = grid_scan_order().into_iter().map(u64::from).collect();
    assert_eq!(serde_json::to_value(&order).expect("o"), d["scanOrder"]);
    let base_ms = d["base"].as_i64().expect("base");
    let mut bad = Vec::new();
    let mut found_logs = 0;
    for sc in d["scenarios"].as_array().expect("s") {
        let id = sc["id"].as_str().expect("id");
        let gx = Gx { gx: Arc::new(Mutex::new(Value::Null)), log: Arc::default() };
        let mut search = VictronGridSearch::default();
        let mut gv: Option<dvhub_drivers::poller::GridVoltage> = None;
        let t0 = Instant::now();
        let mut next_at = 10_000.0; // GRID_VOLTAGE_FIRST_DELAY_MS
        for (i, c) in sc["cycles"].as_array().expect("c").iter().enumerate() {
            *gx.gx.lock().expect("g") = sc["gxByStep"][i].clone();
            let mono = c["mono"].as_f64().expect("mono");
            let mut log = Vec::new();
            if let Some(base) = base_of(&sc["cfg"]) {
                // onPoll: fällig, Fenster weiter, Zählerfehler-Sperre.
                if mono >= next_at {
                    next_at = mono + 30_000.0;
                    if c["meterErrors"].as_f64() == Some(0.0) {
                        let now_ms = move || base_ms + mono as i64;
                        let mono_ms = move || mono;
                        let mono_mark = move || t0 + Duration::from_millis(mono as u64);
                        let clocks = GvClocks { now_ms: &now_ms, mono_ms: &mono_ms, mono_mark: &mono_mark };
                        gv = Some(search.read_modbus(&gx, &base, gv.as_ref(), &clocks, &mut log).await);
                    }
                }
            }
            let req = Value::Array(std::mem::take(&mut *gx.log.lock().expect("l")));
            let logs = Value::Array(log.iter().map(|(e, d)| json!({ "e": e, "d": d })).collect());
            found_logs += log.len();
            let got_gv = gv.as_ref().map_or(Value::Null, |g| serde_json::to_value(g).expect("gv"));
            let found = search.found_unit.map_or(Value::Null, Value::from);
            for (what, got, want) in [
                ("requests", &req, &c["requests"]),
                ("logs", &logs, &c["logs"]),
                ("gridVoltage", &got_gv, &c["gridVoltage"]),
                ("foundUnit", &found, &c["foundUnit"]),
            ] {
                if !same(got, want) {
                    bad.push(format!(
                        "{id} Takt {i} {what}:\n  node {}\n  rust {}",
                        want.to_string().chars().take(600).collect::<String>(),
                        got.to_string().chars().take(600).collect::<String>()
                    ));
                }
            }
        }
    }
    assert!(found_logs >= 10, "zu wenig Protokoll: {found_logs}");
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.iter().take(12).cloned().collect::<Vec<_>>().join("\n"));
}

//! Nachweis H: die Wallbox-Treiber gegen die Aufnahmen aus Node @84694cce (`tools/wallbox-referenz.mjs`,
//! Szenarien `tests/data/wallbox-szenarien.json` aus `tools/wallbox-szenarien.py`). Verglichen werden jede Anfrage
//! auf dem Draht (HTTP: Methode, Pfad, Rumpf, Anmeldung; Modbus: Art, Ziel, Register, Werte) in ihrer Reihenfolge
//! und jedes Ergebnis.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{FakeIo, norm};
use dvhub_devices::wallbox_adapters::{self as wa, Settings, VictronDeps};
use dvhub_devices::wallbox_io::{ChargerRef, Io};
use dvhub_devices::wallbox_steps::StepOpts;
use dvhub_devices::*;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const HOST: &str = "wb.test:30810";

fn subst(v: &Value) -> Value {
    let s = serde_json::to_string(v).unwrap().replace("{URL}", &format!("http://{HOST}")).replace("{HOST}", HOST);
    serde_json::from_str(&s).unwrap()
}

fn build(sc: &Value, io: Io) -> ChargerRef {
    let settings = subst(&sc["settings"]);
    let s: Settings = Arc::new(move || settings.clone());
    match sc["adapter"].as_str().unwrap() {
        "openevse" => wa::create_openevse_adapter(s, io),
        "goe" => wa::create_goe_adapter(s, io),
        "victron" => {
            let v = sc["victron"].clone();
            let blocked = sc["blocked"] == json!(true);
            let unit = sc["unit"].as_u64().map(|u| u as u8);
            wa::create_victron_evcs_adapter(
                s,
                VictronDeps {
                    io: Some(io),
                    victron: Arc::new(move || v.clone()),
                    is_blocked: Arc::new(move || blocked),
                    find_unit: Arc::new(move |_| unit),
                },
            )
        }
        "keba" => wallbox_keba::create_keba_adapter(s, io),
        "heidelberg" => wallbox_heidelberg::create_heidelberg_adapter(s, io),
        "abl" => wallbox_abl::create_abl_adapter(s, io),
        "bender" => wallbox_bender::create_bender_adapter(s, io),
        "charx" => wallbox_charx::create_charx_adapter(s, io),
        "peblar" => wallbox_peblar::create_peblar_adapter(s, io),
        "em2go" => wallbox_em2go::create_em2go_adapter(s, io),
        "daheimladen" => wallbox_em2go::create_daheimladen_adapter(s, io),
        "nexblue" => wallbox_nexblue::create_nexblue_adapter(s, io),
        "salia" => wallbox_salia::create_salia_adapter(s, io),
        "schneider" => wallbox_schneider::create_schneider_adapter(s, io),
        "phoenix" => wallbox_phoenix::create_phoenix_adapter(s, io),
        "warp" => wallbox_warp::create_warp_adapter(s, io),
        "smartwb" => wallbox_smartwb::create_smartwb_adapter(s, io),
        "nrgkick" => wallbox_nrgkick::create_nrgkick_adapter(s, io),
        "smartevse" => wallbox_smartevse::create_smartevse_adapter(s, io),
        other => panic!("unbekannter Treiber {other}"),
    }
}

fn opts(v: Option<&Value>) -> StepOpts {
    let Some(v) = v.filter(|v| v.is_object()) else { return StepOpts::default() };
    let proceed = v.get("proceed").and_then(Value::as_array).map(|seq| {
        let seq: Vec<bool> = seq.iter().map(|b| b.as_bool().unwrap()).collect();
        let last = *seq.last().unwrap();
        let q = Arc::new(Mutex::new(std::collections::VecDeque::from(seq)));
        let f: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || q.lock().unwrap().pop_front().unwrap_or(last));
        f
    });
    StepOpts {
        limited: v["limited"] == json!(true),
        resend: v["resend"] == json!(true),
        stepwise: v["stepwise"] == json!(true),
        resume: v["resume"] == json!(true),
        proceed,
    }
}

async fn run(sc: &Value) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let fake = Arc::new(FakeIo::new(sc));
    let io: Io = fake.clone();
    let a = build(sc, io);
    let mut results = Vec::new();
    for c in sc["calls"].as_array().unwrap() {
        if let Some(ms) = c.get("advance") {
            fake.now.fetch_add(ms.as_u64().unwrap(), Ordering::SeqCst);
            continue;
        }
        let m = c["m"].as_str().unwrap();
        let args = c["a"].as_array().cloned().unwrap_or_default();
        let num = |i: usize| args.get(i).and_then(Value::as_f64).unwrap_or(f64::NAN);
        fake.push(json!({"t": "call", "m": m}));
        let r = match m {
            "charge" => a.charge(num(0), &opts(args.get(1))).await,
            "stop" => a.stop(&opts(args.first())).await,
            "release" => a.release().await,
            "status" => a.status(false).await,
            "limit" => a.limit(num(0), &opts(args.get(1))).await,
            "unlimit" => a.unlimit(args.first().and_then(Value::as_f64)).await,
            "limitState" => a.limit_state(num(0)).await,
            "dvhubState" => {
                let cs: Vec<f64> =
                    args.first().and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
                a.dvhub_state(&cs).await
            }
            "restoreCurrent" => a.restore_current(num(0)).await,
            "isConfigured" => json!(a.is_configured()),
            "identity" => a.identity().map_or(Value::Null, Value::String),
            other => panic!("unbekannter Aufruf {other}"),
        };
        results.push(json!({"m": m, "r": r}));
    }
    let trace = fake.trace.lock().unwrap().clone();
    let raw = fake.raw_bodies.lock().unwrap().clone();
    (trace, results, raw)
}

#[tokio::test]
async fn wallbox_treiber_wie_node() {
    let szen: Vec<Value> = serde_json::from_str(include_str!("data/wallbox-szenarien.json")).unwrap();
    let refs: Vec<Value> = include_str!("data/wallbox-84694cce.jsonl").lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(szen.len(), refs.len());
    let mut fails = Vec::new();
    for (sc, rf) in szen.iter().zip(&refs) {
        assert_eq!(sc["name"], rf["name"]);
        let (trace, results, raw) = run(sc).await;
        let mut want_trace = rf["trace"].as_array().unwrap().clone();
        // Node-Attrappe läuft auf 127.0.0.1:<port>, der Rust-Draht auf HOST – Modbus-Ziele bleiben gleich. Der
        // Rumpf-Text (`raw`) wird für sich verglichen: Zahlen im Rumpf genau wie `JSON.stringify` (1e+21).
        let mut want_raw = Vec::new();
        for t in &mut want_trace {
            if t["t"] == "http" {
                let o = t.as_object_mut().unwrap();
                o.remove("host");
                want_raw.push(o.remove("raw").unwrap_or(Value::Null));
            }
        }
        if raw != want_raw {
            fails.push(format!("{} Rumpf-Text:\n  rust {raw:?}\n  node {want_raw:?}", sc["name"]));
        }
        for (i, (got, want)) in trace.iter().zip(&want_trace).enumerate() {
            if norm(got) != norm(want) {
                fails.push(format!("{} Draht[{i}]:\n  rust {got}\n  node {want}", sc["name"]));
                break;
            }
        }
        if trace.len() != want_trace.len() {
            fails.push(format!("{} Draht-Länge rust {} node {}", sc["name"], trace.len(), want_trace.len()));
        }
        for (got, want) in results.iter().zip(rf["results"].as_array().unwrap()) {
            if norm(got) != norm(want) {
                fails.push(format!("{} Ergebnis:\n  rust {got}\n  node {want}", sc["name"]));
            }
        }
    }
    assert!(fails.is_empty(), "{} Abweichungen:\n{}", fails.len(), fails.join("\n"));
}

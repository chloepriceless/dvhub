//! Nachweis V: die 48 aufgezeichneten Sitzungen von `createBatteryActuator` (Node 84694cce) Wert für Wert abspielen.
//! Vertrag A (Deye, SolaX, Growatt): Treiber aus der Aufzeichnung — geprüft wird der Kern. Vertrag P (Huawei,
//! SolarEdge, Kostal): die Treiber-Aufrufe sind nicht aufgezeichnet (Argumente mit Funktionen), also laufen die echten
//! Rust-Treiber; geprüft werden Kern und Treiber gegen die aufgezeichneten Register-Lesungen, Writes (submit),
//! Speicherstände und Meldungen.

mod common;

use common::{RecordedDeps, RecordedDriverA, SharedTape, Tape};
use dvhub_actuators::battery_core::{BatteryCore, Driver};
use dvhub_vectors::{Outcome, Vector, diff, load, same};
use serde_json::Value;
use std::sync::{Arc, Mutex};

const MODUL: &str = "services/inverter/actuators/battery-core.js";

fn driver_for(v: &Vector, tape: &SharedTape) -> Result<(Option<String>, Driver), String> {
    let a = &v.args[0];
    let name = a.get("name").and_then(Value::as_str).map(str::to_string);
    let drv = &a["driver"];
    let is_p = drv.get("prepare").is_some() && drv.get("apply").is_some() && drv.get("release").is_some();
    if !is_p {
        let n = name.clone().unwrap_or_default();
        return Ok((name, Driver::A(Arc::new(RecordedDriverA::new(drv, &n, &a["deps"], Arc::clone(tape))))));
    }
    let dn = drv.get("name").and_then(Value::as_str).unwrap_or_default();
    let d = dvhub_actuators::registry_actuators::prepare_apply_driver(dn).ok_or_else(|| format!("kein Rust-Treiber {dn}"))?;
    let mut node = drv["defaults"].clone();
    // Rust-Abweichung: Huawei erneuert erst nach 3 statt 1 min (weniger Writes über den SDongle).
    if dn == "huawei-sun2000" {
        node["renewEveryMs"] = 180_000.into();
    }
    if !same(&d.defaults(), &node) {
        return Err(format!("Treiber-Standard {dn} weicht ab: {:?}", diff(&d.defaults(), &node)));
    }
    if d.self_native() != (drv.get("selfNative") == Some(&Value::Bool(true))) {
        return Err(format!("selfNative {dn} weicht ab"));
    }
    Ok((name, Driver::P(d)))
}

async fn call(core: &BatteryCore, method: &str, args: &[Value]) -> Result<Value, String> {
    let s = |i: usize| args.get(i).and_then(Value::as_str).map(str::to_string);
    let undef = serde_json::json!({"$undefined": true});
    Ok(match method {
        "applySetpoint" => {
            let empty = serde_json::json!({});
            let opts = args.get(3).filter(|o| !dvhub_vectors::is_undefined(o)).unwrap_or(&empty);
            core.apply_setpoint(&s(0).unwrap_or_default(), args.get(1).unwrap_or(&undef), args.get(2).unwrap_or(&undef), opts).await
        }
        "tick" => core.tick().await,
        "release" => core.release(&s(0).unwrap_or_else(|| "release".into())).await,
        "status" => core.status(),
        "abandon" => {
            core.abandon(s(0).as_deref());
            undef
        }
        m => return Err(format!("unbekannte Methode {m}")),
    })
}

async fn play(i: usize, v: &Vector) -> Result<(), String> {
    let tape: SharedTape = Arc::new(Mutex::new(Tape::default()));
    let late =
        v.events.iter().flatten().flat_map(|e| &e.ext).any(|x| matches!(x, dvhub_vectors::Ext::Callback { label, .. } if label == "?"));
    let deps = Arc::new(RecordedDeps::from_args(&v.args[0]["deps"], Arc::clone(&tape), late));
    let (name, driver) = driver_for(v, &tape)?;
    tape.lock().map_err(|e| e.to_string())?.load(&format!("Vektor {i} Fabrik"), &v.ext);
    let core = BatteryCore::new(name.as_deref(), deps, driver).map_err(|e| format!("Vektor {i}: Fabrik wirft {e}"))?;
    {
        let t = tape.lock().map_err(|e| e.to_string())?;
        if let Some(e) = t.error.clone().or_else(|| t.rest()) {
            return Err(e);
        }
    }
    for (k, ev) in v.events.iter().flatten().enumerate() {
        let where_ = format!("Vektor {i} ({}) Ereignis {k} {}", v.src, ev.method);
        tape.lock().map_err(|e| e.to_string())?.load(&where_, &ev.ext);
        let got = call(&core, &ev.method, &ev.args).await?;
        let t = tape.lock().map_err(|e| e.to_string())?;
        if let Some(e) = t.error.clone() {
            return Err(e);
        }
        if let Some(e) = t.rest() {
            return Err(e);
        }
        let Outcome::Returns(want) = &ev.outcome else { return Err(format!("{where_}: Wurf erwartet {:?}", ev.outcome)) };
        let want = want.get("$promise").and_then(|p| p.get("resolved")).unwrap_or(want);
        if !(same(want, &got) || (dvhub_vectors::is_undefined(want) && got.is_null())) {
            return Err(format!("{where_}: Ergebnis {}\n  Node: {want}\n  Rust: {got}", diff(want, &got).unwrap_or_default()));
        }
    }
    Ok(())
}

fn run(filter: impl Fn(usize, &Vector) -> bool) -> (usize, Vec<String>) {
    dvhub_actuators::battery_core::node_parity();
    let vs = load(MODUL).expect("Vektoren");
    assert_eq!(vs.len(), 48, "48 battery-core-Sitzungen");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
    let mut n = 0;
    let mut fails = Vec::new();
    for (i, v) in vs.iter().enumerate() {
        if !filter(i, v) {
            continue;
        }
        n += 1;
        if let Err(e) = rt.block_on(play(i, v)) {
            fails.push(e);
        }
    }
    (n, fails)
}

fn is_p(v: &Vector) -> bool {
    v.args[0]["driver"].get("prepare").is_some()
}

#[test]
fn vertrag_a_alle_sitzungen() {
    let (n, fails) = run(|_, v| !is_p(v));
    assert!(n >= 27, "{n} Sitzungen Vertrag A");
    assert!(fails.is_empty(), "{} von {n} Sitzungen weichen ab:\n{}", fails.len(), fails.join("\n\n"));
}

#[test]
fn vertrag_p_alle_sitzungen() {
    let (n, fails) = run(|_, v| is_p(v));
    assert!(n >= 21, "{n} Sitzungen Vertrag P");
    assert!(fails.is_empty(), "{} von {n} Sitzungen weichen ab:\n{}", fails.len(), fails.join("\n\n"));
}

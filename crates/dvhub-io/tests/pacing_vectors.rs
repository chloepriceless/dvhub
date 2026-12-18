//! Anfrage-Taktung E7 und RTU über TCP E12 gegen den echten Node-Transport (`tools/node-vectors/point-read/pacing.mjs`,
//! transport-modbus.js @ 8c0f34ea, virtuelle Uhr): gleiche Taktung, gleiche Aufrufe zur selben Zeit, gleiches Gerät.
//! Verglichen: Verbindungsaufbauten (Zeit), jeder Rahmen auf dem Draht je Verbindung (Zeit, TID, Unit, FC, Adresse,
//! Menge/Wert) und das Ergebnis jedes Aufrufs (Zeit, Wörter bzw. Fehlertext).
//!
//! Bekannte, dokumentierte Abweichungen (ABWEICHUNGEN.md), die der Vergleich zulässt:
//! * wartende Anfragen, die nach einem Verbindungsfehler nie gesendet wurden, heißen in Rust „nicht gesendet: …“,
//!   Node meldet denselben Fehler ohne Zusatz;
//! * ein durch den Not-Halt verworfener Write: Rust meldet `Fenced` mit eigenem Text, schon wenn er an der Reihe ist
//!   (Node erst nach der Wartezeit) – in beiden geht er nie auf den Draht.

#[path = "common/sim.rs"]
mod sim;

use dvhub_io::modbus::{ClientOptions, ModbusClient, ModbusError, Pacing, PacingRule, ReadRequest, RtuRule};
use serde_json::Value;
use sim::Device;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn pacing_of(v: &Value) -> Vec<PacingRule> {
    if v.is_null() {
        return Vec::new();
    }
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    vec![PacingRule {
        host: "gx".into(),
        port: 502,
        pacing: Pacing {
            min_request_gap_ms: n("minRequestGapMs"),
            connect_delay_ms: n("connectDelayMs"),
            max_registers_per_request: n("maxRegistersPerRequest") as u16,
        },
    }]
}

fn request(a: &Value) -> ReadRequest {
    let n = |k: &str| a[k].as_u64().unwrap_or(0);
    ReadRequest {
        host: a["host"].as_str().unwrap_or("").into(),
        port: n("port") as u16,
        unit_id: n("unitId") as u8,
        fc: n("fc") as u8,
        address: n("address") as u16,
        quantity: n("quantity") as u16,
        timeout_ms: Some(n("timeoutMs")),
    }
}

type Outcome = (u64, Result<Vec<u16>, ModbusError>);

#[tokio::test(start_paused = true)]
async fn taktung_wie_node_transport() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/pacing.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let writes_allowed = !dvhub_io::guard::is_read_only();
    let mut bad = Vec::new();
    let (mut frames, mut ops_n) = (0usize, 0usize);
    for sc in d["scenarios"].as_array().expect("scenarios") {
        let id = sc["id"].as_str().unwrap_or("?");
        let ops = sc["ops"].as_array().expect("ops");
        if !writes_allowed && ops.iter().any(|o| o["op"] == "write") {
            continue;
        }
        let rtu = sc["rtu"] == true;
        let dev = Device::with_framing(&sc["connects"], &sc["wire"], rtu);
        let client = ModbusClient::new(ClientOptions {
            pacing: pacing_of(&sc["pacing"]),
            rtu: if rtu { vec![RtuRule { host: "gx".into(), port: 502 }] } else { Vec::new() },
            dialer: Some(dev.dialer()),
            ..Default::default()
        });
        let (reader, writer) = client.split();
        let writer = Arc::new(writer);
        let results: Arc<Mutex<Vec<Option<Outcome>>>> = Arc::new(Mutex::new(vec![None; ops.len()]));
        let mut tasks = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            tokio::time::sleep_until(dev.start() + Duration::from_millis(op["at"].as_u64().unwrap_or(0))).await;
            let (res, dev2) = (results.clone(), dev.clone());
            match op["op"].as_str().unwrap_or("") {
                "read" => {
                    let req = request(&op["args"]);
                    let f = if op["atomic"] == true {
                        Box::pin(reader.start_read_atomic(&req)) as std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send>>
                    } else {
                        Box::pin(reader.start_read(&req))
                    };
                    tasks.push(tokio::spawn(async move {
                        let r = f.await;
                        res.lock().expect("lock")[i] = Some((dev2.now(), r));
                    }));
                }
                "write" => {
                    let a = op["args"].clone();
                    let w = writer.clone();
                    let n = |k: &str| a[k].as_u64().unwrap_or(0);
                    let (host, port, unit, address, value, t) = (
                        a["host"].as_str().unwrap_or("").to_string(),
                        n("port") as u16,
                        n("unitId") as u8,
                        n("address") as u16,
                        n("value") as u16,
                        n("timeoutMs"),
                    );
                    // Wie Node: eingereiht wird beim Aufruf (der Task läuft im selben Augenblick an).
                    tasks.push(tokio::spawn(async move {
                        let r = w.write_single(&host, port, unit, address, value, Some(t), None, None).await.map(|()| Vec::new());
                        res.lock().expect("lock")[i] = Some((dev2.now(), r));
                    }));
                    tokio::task::yield_now().await;
                }
                "fence" => {
                    writer.fence();
                    res.lock().expect("lock")[i] = Some((dev.now(), Ok(Vec::new())));
                }
                "drop" => {
                    let n = reader.drop_connections();
                    res.lock().expect("lock")[i] = Some((dev.now(), Ok(vec![n as u16])));
                }
                o => panic!("op {o}"),
            }
        }
        for t in tasks {
            t.await.expect("join");
        }
        tokio::time::sleep(Duration::from_secs(70)).await;
        for p in dev.diff(&sc["connects"], &sc["wire"]) {
            bad.push(format!("{id}: {p}"));
        }
        frames += sc["wire"].as_array().map_or(0, Vec::len);
        let got = results.lock().expect("lock").clone();
        for (i, (op, want)) in ops.iter().zip(sc["results"].as_array().expect("results")).enumerate() {
            ops_n += 1;
            let Some((at, r)) = &got[i] else {
                bad.push(format!("{id} op {i}: kein Ergebnis"));
                continue;
            };
            let tag = format!("{id} op {i} ({} @{})", op["op"], op["at"]);
            match op["op"].as_str().unwrap_or("") {
                "fence" => continue,
                "drop" => {
                    if want["dropped"].as_u64() != r.as_ref().ok().and_then(|v| v.first()).map(|x| u64::from(*x)) {
                        bad.push(format!("{tag}: dropped {} / {r:?}", want["dropped"]));
                    }
                    continue;
                }
                _ => {}
            }
            let node_err = want["error"].as_str();
            let fenced = matches!(r, Err(ModbusError::Fenced)) && node_err == Some("modbus write verworfen (Not-Halt seit dem Einreihen)");
            if !fenced && want["at"].as_u64() != Some(*at) {
                bad.push(format!("{tag}: Zeit node {} / rust {at}", want["at"]));
            }
            match (r, node_err) {
                (Ok(words), None) => {
                    let w: Vec<u16> = if want["ok"] == true { Vec::new() } else { serde_json::from_value(want["ok"].clone()).expect("ok") };
                    if *words != w {
                        bad.push(format!("{tag}: Wörter node {w:?} / rust {words:?}"));
                    }
                }
                (Err(e), Some(msg)) => {
                    let text = e.to_string();
                    let same = text == msg || text.strip_prefix("nicht gesendet: ") == Some(msg) || fenced;
                    if !same {
                        bad.push(format!("{tag}: Fehler node {msg:?} / rust {text:?}"));
                    }
                    if want["code"] == "MODBUS_ATOMIC_OVER_CAP" && !dvhub_io::modbus::is_atomic_over_cap(&text) {
                        bad.push(format!("{tag}: MODBUS_ATOMIC_OVER_CAP nicht erkennbar"));
                    }
                }
                _ => bad.push(format!("{tag}: node {want} / rust {r:?}")),
            }
        }
    }
    eprintln!("Taktung: {frames} Rahmen, {ops_n} Aufrufe verglichen");
    // Mit DVHUB_READ_ONLY=1 fällt das Schreib-Szenario weg.
    let (min_frames, min_ops) = if writes_allowed { (70, 75) } else { (60, 65) };
    assert!(frames >= min_frames && ops_n >= min_ops, "zu wenige Vektoren: {frames} Rahmen, {ops_n} Aufrufe");
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

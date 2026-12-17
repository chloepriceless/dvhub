//! Poll-Takte mit Anfrage-Taktung E7 gegen den echten Node-Poller über den echten Node-Transport
//! (`tools/node-vectors/point-read/pacing-poll.mjs`, polling.js + transport-modbus.js @ 8c0f34ea, virtuelle Uhr).
//! Rust: [`Poller`] über den echten [`ModbusClient`] mit der Taktung aus dem Leseplan; das Fake-Gerät spielt Nodes
//! Verbindungsaufbauten und Antworten ab (Speicher-Duplex, angehaltene Tokio-Uhr). Der Takt plant sich selbst wie
//! `pollMeterWithBackoff`: nächster Start = Ende + `next_delay_ms()` (Grundtakt mit `minPollIntervalMs`, Backoff).
//!
//! Verglichen: Start und Ende jedes Takts, nächste Verzögerung, jeder Rahmen auf dem Draht mit Zeit und TID, jeder
//! Verbindungsaufbau mit Zeit, dazu der volle Zustand nach jedem Takt (wie `point_read_poll_cycles.rs`). Dazu die
//! Normalisierung der Taktung und der Config-Auflöser aus `pacing.json`.

#[path = "../../dvhub-io/tests/common/sim.rs"]
mod sim;
#[path = "common/state.rs"]
mod state;

use dvhub_config::EffectiveConfig;
use dvhub_drivers::plan::{build_plan, normalize_pacing, pacing_rule};
use dvhub_drivers::poller::Poller;
use dvhub_io::modbus::{ClientOptions, ModbusClient, Pacing};
use dvhub_types::Clock;
use serde_json::Value;
use sim::Device;
use std::collections::BTreeMap;
use std::time::Duration;

/// Uhr des Pollers auf der (angehaltenen) Tokio-Zeitachse: T0 + vergangene ms.
#[derive(Clone)]
struct TokioClock {
    start: tokio::time::Instant,
    t0: i64,
}

impl Clock for TokioClock {
    fn now_ms(&self) -> i64 {
        self.t0 + (tokio::time::Instant::now() - self.start).as_millis() as i64
    }
    fn mono(&self) -> std::time::Instant {
        tokio::time::Instant::now().into_std()
    }
}

/// Profile mit Taktung (und ein ungetaktetes zum Vergleich), die freigegeben sein müssen.
const PROFILE: &[&str] = &["alphaess-smile", "huawei-sun2000", "sma-speedwire", "solis", "foxess-h1"];

#[tokio::test(start_paused = true)]
async fn poll_takte_mit_taktung_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/pacing_poll.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let mut diffs = Vec::new();
    let mut compared: BTreeMap<String, usize> = BTreeMap::new();
    let mut frames = 0usize;
    for sc in d["scenarios"].as_array().expect("scenarios") {
        let id = sc["id"].as_str().unwrap_or("?");
        let man = sc["manufacturer"].as_str().unwrap_or("?");
        assert!(PROFILE.contains(&man), "{id}: unbekanntes Profil");
        let cfg = EffectiveConfig::new(sc["effectiveConfig"].clone());
        let plan = build_plan(&cfg).unwrap_or_else(|e| panic!("{id}: {man} muss lesbar sein: {e}"));
        let dev = Device::new(&sc["connects"], &sc["wire"]);
        let pacing = plan.pacing.clone().into_iter().collect();
        let reader = ModbusClient::read_only(ClientOptions { read_only: true, pacing, dialer: Some(dev.dialer()), ..Default::default() });
        let clock = TokioClock { start: dev.start(), t0: sc["t0"].as_i64().expect("t0") };
        let mut p = Poller::new(plan, reader, clock);
        for (i, c) in sc["cycles"].as_array().expect("cycles").iter().enumerate() {
            let tag = format!("{id} Takt {i}");
            let start = dev.now();
            if c["start"].as_u64() != Some(start) {
                diffs.push(format!("{tag}: Start node {} / rust {start}", c["start"]));
            }
            p.poll_once().await;
            p.settle().await;
            let end = dev.now();
            if c["end"].as_u64() != Some(end) {
                diffs.push(format!("{tag}: Ende node {} / rust {end}", c["end"]));
            }
            diffs.extend(state::compare_state(&tag, c, &p));
            let delay = p.next_delay_ms();
            // Node: setTimeout schneidet einen gebrochenen Wert ab (15187.5 → 15187).
            let want = c["nextDelayMs"].as_f64().map(|x| x.trunc() as u64);
            if want != Some(delay) {
                diffs.push(format!("{tag}: nächste Verzögerung node {} / rust {delay}", c["nextDelayMs"]));
            }
            *compared.entry(man.to_string()).or_default() += 1;
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        frames += sc["wire"].as_array().map_or(0, Vec::len);
        for e in dev.diff(&sc["connects"], &sc["wire"]) {
            diffs.push(format!("{id}: {e}"));
        }
    }
    eprintln!("Taktung im Poll-Takt: {compared:?}, {frames} Rahmen");
    for m in PROFILE {
        assert!(compared.get(*m).is_some_and(|n| *n >= 10), "{m}: zu wenige Takte verglichen");
    }
    assert!(diffs.is_empty(), "{} Abweichungen:\n{}", diffs.len(), diffs.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
}

fn node_pacing(v: &Value) -> Option<Pacing> {
    if v.is_null() {
        return None;
    }
    let n = |k: &str| v[k].as_u64().expect("Zahl");
    Some(Pacing {
        min_request_gap_ms: n("minRequestGapMs"),
        connect_delay_ms: n("connectDelayMs"),
        max_registers_per_request: n("maxRegistersPerRequest") as u16,
    })
}

#[test]
fn taktung_normalisieren_und_aufloesen_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/pacing.json")).expect("json");
    let mut bad = Vec::new();
    let norm = d["normalize"].as_array().expect("normalize");
    for n in norm {
        // „Infinity“ ist im JSON ein Text (JSON kennt kein Infinity) – als Zahlentext liest Number() ihn genauso.
        let got = normalize_pacing(Some(&n["raw"]));
        if got != node_pacing(&n["out"]) {
            bad.push(format!("normalize {}: node {} / rust {got:?}", n["raw"], n["out"]));
        }
    }
    let res = d["resolve"].as_array().expect("resolve");
    for r in res {
        let rule = pacing_rule(r["cfg"].get("victron"));
        let (host, port) = (r["host"].as_str().unwrap_or(""), r["port"].as_u64().unwrap_or(0));
        let got = rule.filter(|x| x.host == host && u64::from(x.port) == port).map(|x| x.pacing);
        let want = normalize_pacing(Some(&r["out"]));
        if got != want {
            bad.push(format!("resolve {} {host}:{port}: node {} / rust {got:?}", r["cfg"], r["out"]));
        }
    }
    for r in d["framing"].as_array().expect("framing") {
        let rule = dvhub_drivers::plan::rtu_rule(r["cfg"].get("victron"));
        let (host, port) = (r["host"].as_str().unwrap_or(""), r["port"].as_u64().unwrap_or(0));
        let got = rule.is_some_and(|x| x.host == host && u64::from(x.port) == port);
        if got != (r["out"] == "rtu-over-tcp") {
            bad.push(format!("framing {} {host}:{port}: node {} / rust {got}", r["cfg"], r["out"]));
        }
    }
    assert!(norm.len() > 25 && res.len() > 40, "zu wenige Fälle");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

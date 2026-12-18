//! Fake-Gerät für Vektoren aus `tools/node-vectors/point-read/sim.mjs`: spielt je Verbindung (`host:port`) die
//! Verbindungsaufbauten und Antworten genau so ab, wie Node sie bekommen hat (Latenz, Fehler, keine Antwort,
//! Verbindung zu), über einen Speicher-Duplex statt TCP. Mit angehaltener Tokio-Uhr (`start_paused`) ist die Zeitachse
//! dieselbe wie Nodes virtuelle Uhr. Aufgezeichnet: jeder Aufbau und jeder Rahmen mit Zeit (ms ab Start).
#![allow(dead_code)]

use dvhub_io::modbus::{BoxStream, Dialer};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;

#[derive(Debug, Clone)]
pub enum Resp {
    Words(Vec<u16>),
    Raw(Vec<u8>),
    Exception(u8),
    Ack,
    None,
    Close,
}

/// Ein Rahmen auf dem Draht (Node-Aufzeichnung bzw. von Rust gesehen).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub at: u64,
    pub tid: u16,
    pub unit: u8,
    pub fc: u8,
    pub address: u16,
    /// Menge (FC 1–4, 16) bzw. Wert (FC 5/6).
    pub qty_or_value: u16,
}

#[derive(Debug, Clone)]
struct Planned {
    frame: Frame,
    resp: Resp,
    latency: u64,
    /// Nach der Antwort: fremde Bytes nach `delay` ms (ohne offene Anfrage).
    extra: Option<(u64, Vec<u8>)>,
    /// Nach der Antwort: Gerät schließt nach so vielen ms.
    close_after: Option<u64>,
}

#[derive(Debug, Clone)]
struct Connect {
    latency: u64,
    error: Option<String>,
    /// Gerät schließt so viele ms nach dem Aufbau.
    close_after: Option<u64>,
}

#[derive(Default)]
struct State {
    connects: HashMap<String, VecDeque<Connect>>,
    wire: HashMap<String, VecDeque<Planned>>,
    seen_connects: Vec<(String, u64)>,
    seen_frames: Vec<(String, Frame)>,
    problems: Vec<String>,
}

#[derive(Clone)]
pub struct Device {
    start: Instant,
    st: Arc<Mutex<State>>,
    /// E12: Anfragen kommen als RTU-Rahmen (Unit, PDU, CRC), Antworten als rohe Bytes aus dem Vektor.
    rtu: bool,
}

pub fn key(host: &str, port: u64) -> String {
    format!("{host}:{port}")
}

fn frame_of(w: &Value) -> Frame {
    let n = |k: &str| w[k].as_u64().unwrap_or(0);
    Frame {
        at: n("at"),
        tid: n("tid") as u16,
        unit: n("unitId") as u8,
        fc: n("fc") as u8,
        address: n("address") as u16,
        qty_or_value: if w["value"].is_number() { n("value") as u16 } else { n("quantity") as u16 },
    }
}

impl Device {
    /// Aus `connects` und `wire` eines Node-Szenarios. Rahmen gehören über `sid` zu ihrem Verbindungsaufbau.
    pub fn new(connects: &Value, wire: &Value) -> Self {
        Self::with_framing(connects, wire, false)
    }

    pub fn with_framing(connects: &Value, wire: &Value, rtu: bool) -> Self {
        let mut st = State::default();
        let mut by_sid: HashMap<u64, String> = HashMap::new();
        for c in connects.as_array().expect("connects") {
            let k = key(c["host"].as_str().unwrap_or(""), c["port"].as_u64().unwrap_or(0));
            by_sid.insert(c["sid"].as_u64().unwrap_or(0), k.clone());
            st.connects.entry(k).or_default().push_back(Connect {
                latency: c["latency"].as_u64().unwrap_or(0),
                error: c["error"].as_str().map(String::from),
                close_after: c["closeAfter"].as_u64(),
            });
        }
        for w in wire.as_array().expect("wire") {
            let k = by_sid.get(&w["sid"].as_u64().unwrap_or(0)).cloned().unwrap_or_default();
            let r = &w["response"];
            let resp = match r["kind"].as_str().unwrap_or("") {
                "words" => Resp::Words(serde_json::from_value(r["words"].clone()).expect("words")),
                "raw" => Resp::Raw(serde_json::from_value(r["bytes"].clone()).expect("bytes")),
                "exception" => Resp::Exception(r["code"].as_u64().unwrap_or(0) as u8),
                "ack" => Resp::Ack,
                "none" => Resp::None,
                "close" => Resp::Close,
                k => panic!("Antwortart {k}"),
            };
            let extra = r["extra"]
                .as_object()
                .map(|x| (x["delay"].as_u64().unwrap_or(0), serde_json::from_value::<Vec<u8>>(x["bytes"].clone()).expect("extra")));
            st.wire.entry(k).or_default().push_back(Planned {
                frame: frame_of(w),
                resp,
                latency: w["latency"].as_u64().unwrap_or(0),
                extra,
                close_after: r["closeAfter"].as_u64(),
            });
        }
        Self { start: Instant::now(), st: Arc::new(Mutex::new(st)), rtu }
    }

    pub fn now(&self) -> u64 {
        (Instant::now() - self.start).as_millis() as u64
    }

    pub fn start(&self) -> Instant {
        self.start
    }

    pub fn dialer(&self) -> Dialer {
        let dev = self.clone();
        Dialer::new(move |host, port| {
            let dev = dev.clone();
            let k = key(host, u64::from(port));
            Box::pin(async move { dev.dial(k).await })
        })
    }

    async fn dial(&self, k: String) -> std::io::Result<BoxStream> {
        let plan = {
            let mut st = self.st.lock().expect("lock");
            st.seen_connects.push((k.clone(), self.now()));
            st.connects.get_mut(&k).and_then(VecDeque::pop_front)
        };
        let Some(plan) = plan else {
            self.st.lock().expect("lock").problems.push(format!("{k}: Verbindungsaufbau, den Node nicht hatte"));
            return Err(std::io::Error::other("Fake: kein Verbindungsaufbau geplant"));
        };
        tokio::time::sleep(Duration::from_millis(plan.latency)).await;
        if let Some(e) = plan.error {
            return Err(std::io::Error::other(e));
        }
        let (client, server) = tokio::io::duplex(64 * 1024);
        let dev = self.clone();
        let close_after = plan.close_after;
        tokio::spawn(async move {
            match close_after {
                // Gerät schließt nach `d` ms (Stream fällt weg → der Client liest das Ende).
                Some(d) => {
                    tokio::select! {
                        _ = dev.serve(k, server) => {}
                        _ = tokio::time::sleep(Duration::from_millis(d)) => {}
                    }
                }
                None => dev.serve(k, server).await,
            }
        });
        Ok(Box::new(client))
    }

    /// RTU-Anfrage lesen: Unit, FC, dann je FC der Rest (FC 1–6: 4 Byte + CRC; FC 15/16: 5 Byte + Daten + CRC).
    async fn read_rtu(s: &mut tokio::io::DuplexStream) -> Option<Vec<u8>> {
        let mut head = [0u8; 2];
        s.read_exact(&mut head).await.ok()?;
        let mut f = head.to_vec();
        let rest = if head[1] == 15 || head[1] == 16 {
            let mut five = [0u8; 5];
            s.read_exact(&mut five).await.ok()?;
            f.extend_from_slice(&five);
            usize::from(five[4]) + 2
        } else {
            6
        };
        let mut r = vec![0u8; rest];
        s.read_exact(&mut r).await.ok()?;
        f.extend_from_slice(&r);
        Some(f)
    }

    async fn serve(&self, k: String, mut s: tokio::io::DuplexStream) {
        loop {
            if self.rtu {
                let Some(f) = Self::read_rtu(&mut s).await else { return };
                let got = Frame {
                    at: self.now(),
                    tid: 0,
                    unit: f[0],
                    fc: f[1],
                    address: u16::from_be_bytes([f[2], f[3]]),
                    qty_or_value: u16::from_be_bytes([f[4], f[5]]),
                };
                let plan = {
                    let mut st = self.st.lock().expect("lock");
                    st.seen_frames.push((k.clone(), got.clone()));
                    st.wire.get_mut(&k).and_then(VecDeque::pop_front)
                };
                let Some(plan) = plan else {
                    self.st.lock().expect("lock").problems.push(format!("{k}: Rahmen, den Node nicht hatte: {got:?}"));
                    return;
                };
                match &plan.resp {
                    Resp::None => continue,
                    Resp::Close => {
                        tokio::time::sleep(Duration::from_millis(plan.latency)).await;
                        return;
                    }
                    Resp::Raw(bytes) => {
                        tokio::time::sleep(Duration::from_millis(plan.latency)).await;
                        if s.write_all(bytes).await.is_err() {
                            return;
                        }
                    }
                    other => panic!("RTU-Antwort {other:?} im Vektor"),
                }
                // Danach (ohne offene Anfrage): fremde Bytes bzw. Gerät schließt. Kommt vorher schon eine Anfrage,
                // wird sie erst danach gelesen – die Vektoren legen beides vor die nächste Anfrage.
                if let Some((delay, bytes)) = &plan.extra {
                    tokio::time::sleep(Duration::from_millis(*delay)).await;
                    if s.write_all(bytes).await.is_err() {
                        return;
                    }
                }
                if let Some(d) = plan.close_after {
                    tokio::time::sleep(Duration::from_millis(d)).await;
                    return;
                }
                continue;
            }
            let mut head = [0u8; 7];
            if s.read_exact(&mut head).await.is_err() {
                return;
            }
            let len = usize::from(u16::from_be_bytes([head[4], head[5]]));
            let mut rest = vec![0u8; len.saturating_sub(1)];
            if s.read_exact(&mut rest).await.is_err() {
                return;
            }
            let mut f = head.to_vec();
            f.extend_from_slice(&rest);
            let tid = u16::from_be_bytes([f[0], f[1]]);
            let fc = f[7];
            let got = Frame {
                at: self.now(),
                tid,
                unit: f[6],
                fc,
                address: u16::from_be_bytes([f[8], f[9]]),
                qty_or_value: u16::from_be_bytes([f[10], f[11]]),
            };
            let plan = {
                let mut st = self.st.lock().expect("lock");
                st.seen_frames.push((k.clone(), got.clone()));
                st.wire.get_mut(&k).and_then(VecDeque::pop_front)
            };
            let Some(plan) = plan else {
                self.st.lock().expect("lock").problems.push(format!("{k}: Rahmen, den Node nicht hatte: {got:?}"));
                return;
            };
            let resp: Option<Vec<u8>> = match &plan.resp {
                Resp::None => None,
                Resp::Close => {
                    tokio::time::sleep(Duration::from_millis(plan.latency)).await;
                    return;
                }
                Resp::Exception(code) => Some(vec![f[0], f[1], 0, 0, 0, 3, f[6], fc | 0x80, *code]),
                Resp::Words(words) => {
                    let mut r = vec![f[0], f[1], 0, 0];
                    r.extend_from_slice(&(3 + 2 * words.len() as u16).to_be_bytes());
                    r.extend_from_slice(&[f[6], fc, (2 * words.len()) as u8]);
                    for w in words {
                        r.extend_from_slice(&w.to_be_bytes());
                    }
                    Some(r)
                }
                Resp::Raw(bytes) => {
                    let mut r = bytes.clone();
                    r[0] = f[0];
                    r[1] = f[1];
                    Some(r)
                }
                Resp::Ack => {
                    let mut a = f[..12].to_vec();
                    a[4] = 0;
                    a[5] = 6;
                    Some(a)
                }
            };
            if let Some(r) = resp {
                tokio::time::sleep(Duration::from_millis(plan.latency)).await;
                if s.write_all(&r).await.is_err() {
                    return;
                }
            }
        }
    }

    /// Unterschiede zur Node-Aufzeichnung: Aufbauten und Rahmen je Verbindung in Reihenfolge, mit Zeit.
    pub fn diff(&self, want_connects: &Value, want_wire: &Value) -> Vec<String> {
        let st = self.st.lock().expect("lock");
        let mut out = st.problems.clone();
        let mut by_sid: HashMap<u64, String> = HashMap::new();
        let mut want_c: HashMap<String, Vec<u64>> = HashMap::new();
        for c in want_connects.as_array().expect("connects") {
            let k = key(c["host"].as_str().unwrap_or(""), c["port"].as_u64().unwrap_or(0));
            by_sid.insert(c["sid"].as_u64().unwrap_or(0), k.clone());
            want_c.entry(k).or_default().push(c["at"].as_u64().unwrap_or(0));
        }
        let mut got_c: HashMap<String, Vec<u64>> = HashMap::new();
        for (k, at) in &st.seen_connects {
            got_c.entry(k.clone()).or_default().push(*at);
        }
        if want_c != got_c {
            out.push(format!("Verbindungsaufbau\n    node {want_c:?}\n    rust {got_c:?}"));
        }
        let mut want_f: HashMap<String, Vec<Frame>> = HashMap::new();
        for w in want_wire.as_array().expect("wire") {
            let k = by_sid.get(&w["sid"].as_u64().unwrap_or(0)).cloned().unwrap_or_default();
            want_f.entry(k).or_default().push(frame_of(w));
        }
        let mut got_f: HashMap<String, Vec<Frame>> = HashMap::new();
        for (k, f) in &st.seen_frames {
            got_f.entry(k.clone()).or_default().push(f.clone());
        }
        let mut keys: Vec<&String> = want_f.keys().chain(got_f.keys()).collect();
        keys.sort();
        keys.dedup();
        for k in keys {
            let (w, g) = (want_f.get(k).cloned().unwrap_or_default(), got_f.get(k).cloned().unwrap_or_default());
            if w != g {
                out.push(format!("Rahmen {k}\n    node {w:?}\n    rust {g:?}"));
            }
        }
        out
    }
}

//! `system-discovery.js` @ 84694cce gegen Rust: Ersatz-mDNS spielt dieselben Pakete; Anfragen, Ergebnis, Fehler.
//! Dazu der DNS-Kodierer/-Dekodierer an einem selbst gebauten Paket (kein Netz).

use async_trait::async_trait;
use dvhub_read::system_discovery::*;
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::Duration;

struct Replay {
    packets: Vec<Value>,
    error: Option<String>,
    queries: Mutex<Vec<Value>>,
}

#[async_trait]
impl MdnsBrowser for Replay {
    async fn browse(&self, queries: &[Vec<Question>], _t: Duration) -> Result<Vec<Value>, String> {
        let mut q = self.queries.lock().expect("q");
        for x in queries {
            q.push(Value::Array(x.iter().map(|(n, t)| json!({ "name": n, "type": t })).collect()));
        }
        match &self.error {
            Some(e) => Err(e.clone()),
            None => Ok(self.packets.clone()),
        }
    }
}

#[tokio::test]
async fn erkennung_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/system_discovery.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let mut bad = Vec::new();
    for sc in d["scenarios"].as_array().expect("s") {
        let b = Replay {
            packets: sc["packets"].as_array().cloned().unwrap_or_default(),
            error: sc["error_in"].as_str().map(String::from),
            queries: Mutex::default(),
        };
        let got = discover_systems(sc["manufacturer"].as_str().expect("m"), Duration::from_millis(40), &b).await;
        let (res, err) = match got {
            Ok(v) => (Value::Array(v), Value::Null),
            Err(e) => (Value::Null, Value::String(e)),
        };
        let q = Value::Array(b.queries.lock().expect("q").clone());
        if res != sc["result"] || err != sc["error"] || q != sc["queries"] {
            bad.push(format!("{}:\n  node {} {} {}\n  rust {res} {err} {q}", sc["id"], sc["result"], sc["error"], sc["queries"]));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn dns_paket_hin_und_zurueck() {
    let q = encode_query(&[("_http._tcp.local", "PTR")]);
    assert_eq!(q, [&[0u8, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0][..], b"\x05_http\x04_tcp\x05local\x00\x00\x0c\x00\x01"].concat());
    // Antwort: 1 Frage, 1 Antwort (PTR mit Zeiger), 0, 2 Zusatz (SRV, A) + AAAA.
    let mut p = vec![0, 0, 0x84, 0, 0, 1, 0, 1, 0, 0, 0, 3];
    p.extend_from_slice(b"\x05_http\x04_tcp\x05local\x00\x00\x0c\x00\x01"); // Frage ab 12
    // PTR: Name = Zeiger 12, Daten = "Venus GX" + Zeiger 12
    p.extend_from_slice(&[0xc0, 12, 0, 12, 0, 1, 0, 0, 0, 120, 0, 11]);
    let inst = p.len();
    p.extend_from_slice(b"\x08Venus GX\xc0\x0c");
    // SRV: Name = Zeiger inst, Ziel einstein.local
    p.extend_from_slice(&[0xc0, inst as u8, 0, 33, 0, 1, 0, 0, 0, 120, 0, 6 + 11]);
    p.extend_from_slice(&[0, 0, 0, 0, 0, 80]);
    let tgt = p.len();
    p.extend_from_slice(b"\x08einstein\xc0\x17");
    p.extend_from_slice(&[0xc0, tgt as u8, 0, 1, 0, 1, 0, 0, 0, 120, 0, 4, 192, 168, 1, 50]);
    p.extend_from_slice(&[0xc0, tgt as u8, 0, 28, 0, 1, 0, 0, 0, 120, 0, 16, 0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    let v = decode_packet(&p).expect("paket");
    assert_eq!(v["answers"], json!([{ "type": "PTR", "name": "_http._tcp.local", "data": "Venus GX._http._tcp.local" }]));
    assert_eq!(
        v["additionals"][0],
        json!({ "type": "SRV", "name": "Venus GX._http._tcp.local", "data": { "priority": 0, "weight": 0, "port": 80, "target": "einstein.local" } })
    );
    assert_eq!(v["additionals"][1]["data"], "192.168.1.50");
    assert_eq!(v["additionals"][2]["data"], "fe80::1");
    assert!(decode_packet(&p[..p.len() - 3]).is_none(), "abgeschnitten → None");
    let mut c = Candidates::new();
    update_candidates(&mut c, &collect_mdns_records(&v), "victron", &["victron", "venus", "cerbo", "gx"]);
    let sys = normalize_and_dedupe(
        &c.iter()
            .map(|(_, x)| json!({ "label": x.label, "host": x.host, "ip": x.ip, "ipv4": x.ipv4, "ipv6": x.ipv6, "meta": x.meta }))
            .collect::<Vec<_>>(),
        "victron",
    );
    assert_eq!(sys[0]["id"], "victron-venus-gx-192.168.1.50");
}

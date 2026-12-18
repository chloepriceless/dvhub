//! Geräteliste des SPiNE EnergyLink (A-P08-35) gegen eine Attrappe der lokalen API auf 127.0.0.1.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn test_ctx() -> dvhub_core::Ctx {
    dvhub_core::Ctx::for_tests(
        dvhub_core::empty_config("/x/config.json"),
        Arc::new(dvhub_core::FakeClock::new(1_700_000_000_000)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-spine-{}", std::process::id()))),
    )
}

/// Antworten wie am EnergyLink One gelesen (14.12.2026), Kennungen erfunden.
fn answer(path: &str) -> Option<Value> {
    Some(match path {
        "/data/keys" => json!({"read": ["host:metric:report:memory:used", "asset:meter:2:config:name", "asset:meter:2:config:capabilities",
            "asset:meter:2:config:hardware_id", "asset:meter:2:report:active:power:+", "asset:meter:2:report:active:power:l1:+",
            "asset:meter:2:report:reachable", "asset:battery:1:config:capabilities", "asset:battery:1:report:soc"], "write": []}),
        "/data/get?key=asset%3Ameter%3A2%3Aconfig%3Aname" => json!({"value": "Netzzähler"}),
        "/data/get?key=asset%3Ameter%3A2%3Aconfig%3Acapabilities" => json!({"value": {"setpoint": {}}}),
        "/data/get?key=asset%3Ameter%3A2%3Areport%3Aactive%3Apower%3A%2B" => {
            json!({"value": 4.1, "unit": "W", "timestamp": "2026-12-14T18:25:31Z"})
        }
        "/data/get?key=asset%3Ameter%3A2%3Areport%3Areachable" => json!({"value": true}),
        "/data/get?key=asset%3Abattery%3A1%3Aconfig%3Acapabilities" => json!({"value": {"setpoint": {"active:power": {"unit": "W"}}}}),
        "/discovery/devices" => json!([
            {"id": "self-1", "ip": "10.0.0.1", "self": true, "protocols": ["eebus"]},
            {"id": "a", "ip": "10.0.0.2", "self": false},
            {"id": "serial-x-1", "ip": "10.0.0.3", "name": "WR", "self": false, "state": "present", "protocols": ["sunspec", "modbus"]},
            {"id": "../../data/set?key=x", "ip": "10.0.0.4", "self": false, "protocols": ["modbus"]}]),
        "/discovery/devices/serial-x-1" => json!({"ip": "10.0.0.3", "name": "WR", "manufacturer": "Fronius", "model": "Symo",
            "categories": ["pv"], "protocols": ["sunspec", "modbus"], "sunspec:port": 502, "sunspec:unit_id": 1, "serial": "GEHEIM", "state": "present"}),
        "/discovery/status" => json!({"scan": {"finished_at": "2026-12-02T14:50:41Z"}}),
        _ => return None,
    })
}

async fn stub(keys: Option<Value>) -> (String, Arc<Mutex<Vec<String>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(vec![]));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let (log, keys) = (Arc::clone(&log), keys.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut b = [0u8; 2048];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut b).await {
                        Ok(n) if n > 0 => buf.extend_from_slice(&b[..n]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let mut w = head.split_whitespace();
                let (method, path) = (w.next().unwrap().to_string(), w.next().unwrap().to_string());
                log.lock().unwrap().push(format!("{method} {path}"));
                let a = if path == "/data/keys" && keys.is_some() { keys } else { answer(&path) };
                let (code, body) = a.map_or(("404 Not Found", "{}".to_string()), |v| ("200 OK", v.to_string()));
                let _ = s
                    .write_all(format!("HTTP/1.1 {code}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes())
                    .await;
            });
        }
    });
    (base, seen)
}

/// Nacheinander: beide Abläufe teilen sich den Zwischenspeicher des Dienstes.
#[tokio::test]
async fn spine_geraete() {
    ohne_energylink_und_fremde_antwort().await;
    liste_aus_portal_und_netzsuche().await;
}

async fn liste_aus_portal_und_netzsuche() {
    let ctx = test_ctx();
    let (base, seen) = stub(None).await;
    let first = dvhub_devices::spine::devices(&ctx, &base).await;
    assert_eq!((&first["detailsPending"], &first["network"].as_array().unwrap().len()), (&json!(true), &2), "Liste kommt ohne Warten");
    let mut v = first;
    for _ in 0..100 {
        if v["detailsPending"] == json!(false) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        v = dvhub_devices::spine::devices(&ctx, &base).await;
    }
    assert_eq!((&v["ok"], &v["available"], &v["truncated"]), (&json!(true), &json!(true), &json!(false)), "{v}");
    let a = v["assets"].as_array().unwrap();
    assert_eq!(a.len(), 2);
    assert_eq!((&a[0]["category"], &a[0]["setpoints"]), (&json!("battery"), &json!(["active:power"])), "Akku ist steuerbar");
    assert_eq!((&a[1]["name"], &a[1]["reachable"], &a[1]["setpoints"]), (&json!("Netzzähler"), &json!(true), &json!([])));
    assert_eq!(a[1]["values"], json!({"active:power:+": {"value": 4.1, "unit": "W", "at": "2026-12-14T18:25:31Z"}}));
    let all = seen.lock().unwrap().iter().filter(|c| c.contains("/data/keys")).count();
    assert_eq!(all, 1, "Messwerte bleiben gemerkt, während Einzelheiten nachkommen");
    let n = v["network"].as_array().unwrap();
    assert_eq!(n.len(), 2, "eigenes Gerät und Geräte ohne Protokoll fehlen");
    assert_eq!((&n[0]["manufacturer"], &n[0]["modbusPort"], &n[0]["modbusUnitId"]), (&json!("Fronius"), &json!(502), &json!(1)));
    assert_eq!(v["scan"], json!({"at": "2026-12-02T14:50:41Z", "found": 3}));
    assert_eq!(seen.lock().unwrap().iter().filter(|c| c.contains("/discovery/devices/")).count(), 1, "Einzelheiten genau einmal");
    assert!(!v.to_string().contains("GEHEIM"), "Seriennummern werden nicht weitergegeben");

    let calls = seen.lock().unwrap().clone();
    assert!(calls.iter().all(|c| c.starts_with("GET ") && !c.contains("/data/set") && !c.contains("scan")), "nur lesen: {calls:?}");
    let before = calls.len();
    assert_eq!(dvhub_devices::spine::devices(&ctx, &base).await, v);
    assert_eq!(seen.lock().unwrap().len(), before, "zweiter Aufruf kommt aus dem Zwischenspeicher");
}

async fn ohne_energylink_und_fremde_antwort() {
    let ctx = test_ctx();
    let nix = json!({"ok": true, "available": false});
    assert_eq!(dvhub_devices::spine::devices(&ctx, "auto").await, nix, "kein EnergyLink: keine Karte, kein Fehler");
    assert_eq!(dvhub_devices::spine::devices(&ctx, "").await, json!({"ok": true, "available": false}));
    let (base, seen) = stub(Some(json!({"hallo": 1}))).await;
    let v = dvhub_devices::spine::devices(&ctx, &base).await;
    assert_eq!(v, json!({"ok": false, "available": true, "error": "not_spine"}));
    assert_eq!(seen.lock().unwrap().len(), 1, "fremder Dienst wird nicht weiter gefragt");
}

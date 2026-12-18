//! Zähler-Scan `/api/meter/scan` (`dvhub-read`, Node routes-api.js 8629/8651 `runMeterScan`, services/host-address.js).

use dvhub_core::http::{Request, RouteDef};
use dvhub_core::{Ctx, Slice};
use dvhub_read::meter_scan::{HostKind, addresses, check_request, classify_host, is_private_or_loopback, normalize_params};

/// Node-Namen der Einordnung (`classifyHost` gibt Zeichenketten zurück).
fn kind_str(k: HostKind) -> &'static str {
    match k {
        HostKind::Loopback => "loopback",
        HostKind::Private => "private",
        HostKind::LinkLocal => "linklocal",
        HostKind::Unspecified => "unspecified",
        HostKind::Public => "public",
        HostKind::Name => "name",
        HostKind::Invalid => "invalid",
    }
}
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn host_einordnung_wie_node() {
    let v: Value = serde_json::from_str(include_str!("../../../testdata/vectors/host_address.json")).expect("vektoren");
    assert!(v["refCommit"].as_str().expect("ref").starts_with("84694cce"));
    let mut n = 0;
    for c in v["cases"].as_array().expect("cases") {
        let host = match (c.get("host"), c.get("hostValue")) {
            (Some(Value::String(h)), _) => h.clone(),
            (_, Some(hv)) => {
                // String(x || '')
                let truthy = match hv {
                    Value::Bool(b) => *b,
                    Value::Number(x) => x.as_f64() != Some(0.0),
                    Value::Null => false,
                    _ => true,
                };
                if truthy { dvhub_read::meter_scan::js_string(Some(hv)) } else { String::new() }
            }
            _ => panic!("Fall ohne Host: {c}"),
        };
        assert_eq!(kind_str(classify_host(&host)), c["kind"].as_str().expect("kind"), "{host:?}");
        assert_eq!(is_private_or_loopback(&host), c["privateOrLoopback"].as_bool().expect("b"), "{host:?}");
        n += 1;
    }
    assert!(n >= 60, "{n}");
}

#[test]
fn anfrage_pruefung_und_parameter() {
    let scan = json!({"host": "", "port": 502, "unitId": 0, "fc": 4, "start": 2500, "end": 2700, "step": 10, "quantity": 10, "timeoutMs": 700, "onlyNonZero": true});
    let e = check_request(&json!({}), &scan).expect_err("leerer Host");
    assert_eq!(e.1, json!({"ok": false, "error": "host_not_in_rfc1918", "host": ""}));
    let e = check_request(&json!({}), &json!({})).expect_err("ohne scan.host");
    assert_eq!(e.1, json!({"ok": false, "error": "host_not_in_rfc1918"}), "undefined fällt weg");
    let e = check_request(&json!({"host": "8.8.8.8"}), &scan).expect_err("Internet");
    assert_eq!(e.1["host"], "8.8.8.8");
    let e = check_request(&json!({"host": "192.168.1.5", "port": 70000}), &scan).expect_err("Port");
    assert_eq!(e.1, json!({"ok": false, "error": "port_out_of_range", "port": 70000}));
    let e = check_request(&json!({"host": "192.168.1.5", "port": "x"}), &scan).expect_err("Port NaN");
    assert_eq!(e.1["port"], Value::Null);
    // port: null → ?? nimmt scan.port
    assert!(check_request(&json!({"host": "192.168.1.5", "port": null}), &scan).is_ok());

    let p = normalize_params(&json!({"host": "10.0.0.2", "quantity": 500, "step": 0, "start": "3"}), &scan);
    assert_eq!(p["quantity"], 125);
    assert_eq!(p["step"], 1);
    assert_eq!(p["start"], 3);
    assert_eq!(p["timeoutMs"], 700);
    let p = normalize_params(&json!({"quantity": -4, "step": "x"}), &scan);
    assert_eq!(p["quantity"], 1);
    assert_eq!(p["step"], Value::Null, "Math.max(1, NaN) = NaN → null");
    // NaN-Schritt: nur die Startadresse; leerer Bereich: keine.
    assert_eq!(addresses(5.0, 9.0, f64::NAN).collect::<Vec<_>>(), [5.0]);
    assert_eq!(addresses(5.0, 4.0, 1.0).count(), 0);
    assert_eq!(addresses(0.0, 20.0, 10.0).collect::<Vec<_>>(), [0.0, 10.0, 20.0]);
    assert_eq!(
        dvhub_read::meter_scan::out_of_range_text(5e9, 65535),
        "The value of \"value\" is out of range. It must be >= 0 and <= 65535. Received 5_000_000_000"
    );
    assert_eq!(
        dvhub_read::meter_scan::out_of_range_text(-0.5, 255),
        "The value of \"value\" is out of range. It must be >= 0 and <= 255. Received -0.5"
    );
}

/// Zahlentext aus der gemeinsamen Quelle (`dvhub_types::js::number_to_string`, `dvhub`): Node 22
/// `Buffer.writeUInt16BE(v)`-Meldungen und `String(v)` mit Exponenten und Rundung, wörtlich aus Node aufgenommen.
#[test]
fn zahlentext_wie_node_mit_exponent() {
    let t = |v: f64| dvhub_read::meter_scan::out_of_range_text(v, 65535);
    let pre = "The value of \"value\" is out of range. It must be >= 0 and <= 65535. Received ";
    for (v, r) in [
        (-1.5e-7, "-1.5e-7"),
        (1e21, "1e_+21"),
        (5e21, "5e_+21"),
        (70000.5, "70000.5"),
        (123_456_789_012.0, "123_456_789_012"),
        (-0.1, "-0.1"),
        (f64::MAX, "1._797_693_134_862_315_7e+_308"),
    ] {
        assert_eq!(t(v), format!("{pre}{r}"), "{v}");
    }
    let s = |v: serde_json::Value| dvhub_read::meter_scan::js_string(Some(&v));
    assert_eq!(s(json!(1.5e-7)), "1.5e-7");
    assert_eq!(s(json!([1, null, 2.5e-7])), "1,,2.5e-7");
    assert_eq!(s(json!(1e21)), "1e+21");
}

/// Modbus-Attrappe: FC 3/4 → Wort = Adresse (Adresse 20 → Ausnahme 2), FC 1/2 → Bits; zählt Schreib-FCs.
async fn fake_device() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w2 = writes.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            let w3 = w2.clone();
            tokio::spawn(async move {
                let mut h = [0u8; 12];
                while s.read_exact(&mut h).await.is_ok() {
                    let fc = h[7];
                    let addr = u16::from_be_bytes([h[8], h[9]]);
                    let qty = u16::from_be_bytes([h[10], h[11]]);
                    let mut resp = h[..8].to_vec();
                    if !(1..=4).contains(&fc) {
                        w3.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        resp[7] = fc | 0x80;
                        resp.push(1);
                    } else if addr == 20 {
                        resp[7] = fc | 0x80;
                        resp.push(2);
                    } else if fc <= 2 {
                        let n = usize::from(qty).div_ceil(8);
                        resp.push(n as u8);
                        resp.extend(std::iter::repeat_n(0xA5u8, n));
                    } else {
                        resp.push((qty * 2) as u8);
                        for i in 0..qty {
                            let v = if addr == 0 { 0 } else { addr.wrapping_add(i).wrapping_mul(1000) };
                            resp.extend(v.to_be_bytes());
                        }
                    }
                    let len = (resp.len() - 6) as u16;
                    resp[4..6].copy_from_slice(&len.to_be_bytes());
                    if s.write_all(&resp).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, writes)
}

fn ctx(cfg: Value) -> Ctx {
    let mut c = dvhub_core::empty_config("/nicht/da/config.json");
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(1_765_000_000_000)), dvhub_core::paths::Paths::for_tests("/tmp/p05-scan"))
}

async fn call(routes: &[RouteDef], ctx: &Ctx, method: &str, body: &str) -> (u16, Value) {
    let r = routes.iter().find(|r| r.meta.method.as_str() == method).expect("Route");
    let req: Request =
        http::Request::builder().method(method).uri("/api/meter/scan").body(axum::body::Body::from(body.to_string())).expect("t");
    let res = r.handler.call(req, ctx.clone()).await;
    let status = res.status().as_u16();
    let b = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("t");
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn wait_done(routes: &[RouteDef], ctx: &Ctx) -> Value {
    for _ in 0..200 {
        let (_, st) = call(routes, ctx, "GET", "").await;
        if st["running"] == false && st["params"] != Value::Null {
            return st;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("Scan endet nicht");
}

#[tokio::test]
async fn scan_lauf_wie_node() {
    let (port, writes) = fake_device().await;
    let cfg = json!({"victron": {"host": "10.9.9.9", "port": port},
        "scan": {"host": "", "port": 502, "unitId": 0, "fc": 4, "start": 2500, "end": 2700, "step": 10, "quantity": 10, "timeoutMs": 700, "onlyNonZero": true}});
    let ctx = ctx(cfg);
    let routes = dvhub_read::meter_scan::routes(&ctx);
    assert_eq!(ctx.state.get(Slice::Scan)["running"], json!(false), "Scheibe scan von Anfang an");
    let (s, st) = call(&routes, &ctx, "GET", "").await;
    assert_eq!((s, st), (200, json!({"running": false, "updatedAt": 0, "params": null, "rows": [], "error": null})));

    // Das Ziel des Laufs unten (127.0.0.1) steht nicht in der Config: Node scannt jedes Heimnetz-Gerät.
    let (s, b) = call(&routes, &ctx, "POST", r#"{"host":"8.8.8.8"}"#).await;
    assert_eq!((s, b["error"].clone()), (400, json!("host_not_in_rfc1918")));
    let (s, b) = call(&routes, &ctx, "POST", "{kaputt").await;
    assert_eq!((s, b["error"].clone()), (400, json!("invalid_json_body")));

    let body = json!({"host": "127.0.0.1", "port": port, "unitId": 1, "fc": 3, "start": 0, "end": 30, "step": 10, "quantity": 2, "onlyNonZero": true});
    let (s, b) = call(&routes, &ctx, "POST", &body.to_string()).await;
    assert_eq!((s, b), (200, json!({"ok": true, "running": true})));
    let st = wait_done(&routes, &ctx).await;
    assert_eq!(st["error"], Value::Null);
    assert_eq!(st["params"]["timeoutMs"], 700, "Vorgaben aus scan.*");
    assert_eq!(
        st["rows"],
        json!([
            {"addr": 10, "regs": [10000, 11000], "s16": [10000, 11000]},
            {"addr": 20, "error": "modbus exception 2"},
            {"addr": 30, "regs": [30000, 31000], "s16": [30000, 31000]}
        ]),
        "Adresse 0 (nur Nullen) fällt bei onlyNonZero weg"
    );
    assert_eq!(st["updatedAt"], 1_765_000_000_000i64);
    let ev: Vec<String> = ctx.events.recent(10).iter().map(|e| e.event.clone()).collect();
    assert!(ev.contains(&"scan_start".to_string()) && ev.contains(&"scan_done".to_string()), "{ev:?}");

    // Schreib-FC: nie auf dem Draht, Fehlertext wie Node.
    let body = json!({"host": "127.0.0.1", "port": port, "unitId": 1, "fc": 6, "start": 5, "end": 5, "step": 1, "quantity": 1});
    call(&routes, &ctx, "POST", &body.to_string()).await;
    let st = wait_done(&routes, &ctx).await;
    assert_eq!(st["rows"], json!([{"addr": 5, "error": "modbus read: fc 6 ist keine Lese-Funktion"}]));
    let body = json!({"host": "127.0.0.1", "port": port, "unitId": 1, "fc": 16, "start": 5, "end": 5, "step": 1, "quantity": 1});
    call(&routes, &ctx, "POST", &body.to_string()).await;
    wait_done(&routes, &ctx).await;
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 0, "kein Schreibrahmen am Gerät");

    // Adresse über 65535 und Text-unitId wie Node.
    let body = json!({"host": "127.0.0.1", "port": port, "unitId": "1", "fc": 4, "start": 65535, "end": 70000, "step": 4465, "quantity": 1, "onlyNonZero": false});
    call(&routes, &ctx, "POST", &body.to_string()).await;
    let st = wait_done(&routes, &ctx).await;
    // Wortlaut gegengeprüft: node -e 'Buffer.alloc(2).writeUInt16BE(70000)' (Node 22).
    assert_eq!(
        st["rows"],
        json!([
            {"addr": 65535, "error": "invalid modbus response"},
            {"addr": 70000, "error": "The value of \"value\" is out of range. It must be >= 0 and <= 65535. Received 70000"}
        ])
    );
    assert_eq!(ctx.state.get(Slice::Scan)["rows"].as_array().map(Vec::len), Some(2), "Scheibe nachgeführt");
}

#[tokio::test]
async fn zweiter_start_waehrend_lauf_startet_nichts() {
    // Gerät antwortet nie → der erste Lauf hängt in der Frist; jeder weitere POST lässt ihn unberührt. Node setzt
    // hier running=false, der dritte POST startete dann parallel (Befund P2 18-lesen-sungrow).
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n2 = n.clone();
    tokio::spawn(async move {
        let mut keep = vec![];
        while let Ok((s, _)) = l.accept().await {
            n2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            keep.push(s);
        }
    });
    let ctx = ctx(
        json!({"victron": {"host": "127.0.0.1"}, "scan": {"fc": 4, "start": 0, "end": 0, "step": 1, "quantity": 1, "timeoutMs": 400, "port": port}}),
    );
    let routes = dvhub_read::meter_scan::routes(&ctx);
    let body = json!({"host": "127.0.0.1", "unitId": 1}).to_string();
    assert_eq!(call(&routes, &ctx, "POST", &body).await.0, 200);
    for _ in 0..2 {
        let (s, b) = call(&routes, &ctx, "POST", &body).await;
        assert_eq!((s, b), (200, json!({"ok": true, "running": true})));
        let (_, st) = call(&routes, &ctx, "GET", "").await;
        assert_eq!((st["running"].clone(), st["error"].clone()), (json!(true), json!(null)));
    }
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    let (_, st) = call(&routes, &ctx, "GET", "").await;
    assert_eq!(st["rows"], json!([{"addr": 0, "error": "modbus timeout"}]), "der erste Lauf schreibt seine Zeilen");
    assert_eq!(st["running"], false);
    assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), 1, "nur ein Lauf am Gerät");
}

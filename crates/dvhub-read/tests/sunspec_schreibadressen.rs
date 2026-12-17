//! Befund Fronius-SunSpec (voll-1.1/03, P0): Der Scan des Pollers löst die Schreibadresse von `controlWrite.*` auf. Der
//! Regler liest die Konfiguration über `effective_resolved()` (Node: dasselbe `cfg`-Objekt). Echter Poller-Dienst gegen
//! einen Modbus-TCP-Attrappen-Server auf 127.0.0.1.
#![allow(clippy::unwrap_used)]

use dvhub_core::{Ctx, Service};
use dvhub_read::victron_gx_devices::SharedReader;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn sunspec_geraet() -> u16 {
    let mut regs: HashMap<u16, u16> = HashMap::new();
    regs.insert(40000, 0x5375);
    regs.insert(40001, 0x6e53);
    regs.insert(40002, 1); // Modell 1, Länge 2
    regs.insert(40003, 2);
    regs.insert(40006, 123); // Modell 123, Länge 3 → Daten ab 40008
    regs.insert(40007, 3);
    regs.insert(40011, 0xffff); // Kettenende
    regs.insert(40012, 0);
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            let regs = regs.clone();
            tokio::spawn(async move {
                loop {
                    let mut h = [0u8; 7];
                    if s.read_exact(&mut h).await.is_err() {
                        return;
                    }
                    let len = usize::from(u16::from_be_bytes([h[4], h[5]]));
                    let mut rest = vec![0u8; len - 1];
                    if s.read_exact(&mut rest).await.is_err() {
                        return;
                    }
                    let fc = rest[0];
                    let addr = u16::from_be_bytes([rest[1], rest[2]]);
                    let q = u16::from_be_bytes([rest[3], rest[4]]);
                    let mut r = vec![h[0], h[1], 0, 0];
                    if fc == 3 || fc == 4 {
                        r.extend_from_slice(&(3 + 2 * q).to_be_bytes());
                        r.extend_from_slice(&[h[6], fc, (2 * q) as u8]);
                        for i in 0..q {
                            r.extend_from_slice(&regs.get(&(addr + i)).copied().unwrap_or(0).to_be_bytes());
                        }
                    } else {
                        r.extend_from_slice(&6u16.to_be_bytes());
                        r.push(h[6]);
                        r.extend_from_slice(&rest[..5]);
                    }
                    if s.write_all(&r).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

#[tokio::test]
async fn scan_adresse_kommt_beim_regler_an() {
    let port = sunspec_geraet().await;
    let mut cfg = dvhub_core::empty_config("/nicht/da/config.json");
    cfg.effective_config = json!({
        "manufacturer": "victron",
        "victron": {"host": "127.0.0.1", "port": port, "unitId": 1, "timeoutMs": 500},
        "controlWrite": {"wMaxLimPct": {"enabled": true, "fc": 6, "sunspec": {"model": 123, "offset": 5}}}
    });
    let c = Ctx::for_tests(cfg, Arc::new(dvhub_core::SystemClock), dvhub_core::paths::Paths::for_tests("/tmp/p06-sunspec-schreiben"));
    assert!(c.config.effective_resolved()["controlWrite"]["wMaxLimPct"]["address"].is_null());
    let svc = Arc::new(dvhub_read::poller_service::PollerService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("start");
    let mut adr = serde_json::Value::Null;
    for _ in 0..100 {
        adr = c.config.effective_resolved()["controlWrite"]["wMaxLimPct"]["address"].clone();
        if !adr.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    svc.stop().await;
    assert_eq!(adr, json!(40_013), "Modell 123 ab 40008 + Offset 5");
    // Der rohe Stand bleibt unverändert (der Plan entsteht nie aus dem Scan-Ergebnis).
    assert!(c.config.effective()["controlWrite"]["wMaxLimPct"]["address"].is_null());
}

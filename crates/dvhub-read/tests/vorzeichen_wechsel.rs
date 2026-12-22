//! Befund V-API6 (P0, voll-1.1/14): Wechselt `gridPositiveMeans`, dürfen die noch frischen Messwerte mit der alten Konvention
//! für keinen Regler gelten. Echter Poller-Dienst gegen eine Attrappe auf 127.0.0.1, die nie antwortet (der Poll bleibt hängen,
//! der ungültige Zustand ist dadurch lange sichtbar).
#![allow(clippy::unwrap_used)]

use dvhub_core::{Ctx, Service, Slice};
use dvhub_read::victron_gx_devices::SharedReader;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

fn config(port: u16, convention: &str) -> Value {
    json!({
        "manufacturer": "victron",
        "gridPositiveMeans": convention,
        "meter": {"fc": 4, "address": 820, "quantity": 3, "host": "127.0.0.1", "port": port, "unitId": 100, "timeoutMs": 1500},
        "victron": {"host": "127.0.0.1", "port": port, "unitId": 1, "timeoutMs": 1500}
    })
}

#[tokio::test]
async fn konventionswechsel_macht_den_zaehler_ungueltig_bis_zur_neuen_messung() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut halten = Vec::new();
        while let Ok((s, _)) = l.accept().await {
            halten.push(s); // nie antworten
        }
    });
    let mut cfg = dvhub_core::empty_config("/nicht/da/config.json");
    cfg.effective_config = config(port, "feed_in");
    let c = Ctx::for_tests(cfg.clone(), Arc::new(dvhub_core::SystemClock), dvhub_core::paths::Paths::for_tests("/tmp/p06-vorzeichen"));
    let svc = Arc::new(dvhub_read::poller_service::PollerService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("start");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(c.state.get(Slice::Meter)["updatedAt"].is_null(), "der erste Abruf hängt noch");
    let mut next = cfg;
    next.effective_config = config(port, "grid_import");
    c.config.publish(next);
    let mut gesehen = false;
    for _ in 0..40 {
        let m = c.state.get(Slice::Meter);
        if m["ok"] == json!(false) && m["error"].as_str().is_some_and(|e| e.contains("gridPositiveMeans")) {
            gesehen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    svc.stop().await;
    assert!(gesehen, "nach dem Wechsel gilt der alte Zählerwert nicht weiter");
}

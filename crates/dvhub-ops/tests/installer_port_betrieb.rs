//! Installateur-Befehle und Delegierung gehen an den tatsächlich gebundenen Port, nicht an einen
//! abweichenden `httpPort` (dort könnte ein fremder Dienst lauschen und den API-Token mitlesen).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use dvhub_ops::installer_delegate::delegate_to_internal;
use dvhub_ops::installer_poller::InstallerPoller;
use http::Method;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Nimmt Verbindungen an, zählt sie, antwortet mit `{"ok":true}`.
async fn stub() -> (u16, Arc<AtomicUsize>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            n2.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{\"ok\":true}").await;
            });
        }
    });
    (port, n)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn befehle_gehen_an_den_gebundenen_port() {
    let (wrong_port, wrong) = stub().await;
    let (real_port, real) = stub().await;
    let dir = std::env::temp_dir().join(format!("dvhub-betrieb-port-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = json!({ "apiToken": "geheim", "httpPort": wrong_port });
    let mut l = empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    let ctx = Ctx::for_tests(l, Arc::new(FakeClock::new(1_735_689_600_000)), Paths::for_tests(&dir));
    ctx.ports.serve_info.set_http_port(real_port);

    let r = delegate_to_internal(&ctx, &Method::POST, "127.0.0.1", "/api/support/tunnel/close", "", Some(&json!({}))).await;
    assert_eq!(r.status().as_u16(), 200);
    let poller = InstallerPoller::default();
    let r = poller.exec_loopback(&ctx, &json!({ "type": "close_tunnel" })).await.expect("antwort");
    assert_eq!(r.status, 200);
    assert_eq!(real.load(Ordering::SeqCst), 2, "beide Wege an den gebundenen Port");
    assert_eq!(wrong.load(Ordering::SeqCst), 0, "der konfigurierte Port darf keinen Token sehen");
    let _ = std::fs::remove_dir_all(&dir);
}

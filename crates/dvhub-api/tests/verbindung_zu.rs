//! Geht der Client, endet auch seine Anfrage: Darauf verlässt sich `dvhub_core::heavy` (wartende Rechnungen ohne Aufrufer
//! werden übersprungen, laufende rechnen ohne ihn weiter).

use dvhub_core::{Ctx, FakeClock, Paths};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;

/// Meldet, wenn die Anfrage endet, ohne fertig zu werden.
struct Abgebrochen(Arc<Notify>);

impl Drop for Abgebrochen {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verbindung_zu_bricht_die_anfrage_ab() {
    let (laeuft, weg) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (l2, w2) = (laeuft.clone(), weg.clone());
    let router = axum::Router::new().route(
        "/langsam",
        axum::routing::get(move || async move {
            let _abgebrochen = Abgebrochen(w2);
            l2.notify_one();
            std::future::pending::<()>().await;
        }),
    );
    let ctx = Ctx::for_tests(dvhub_core::empty_config("/x/config.json"), Arc::new(FakeClock::new(0)), Paths::for_tests("/x"));
    let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let router = dvhub_api::server::wrap(router, ctx.clone(), None);
    let ls = dvhub_api::server::start(&ctx, http, router, None).await.expect("start");
    let mut client = tokio::net::TcpStream::connect(ls.http).await.expect("connect");
    client.write_all(b"GET /langsam HTTP/1.1\r\nhost: 127.0.0.1\r\n\r\n").await.expect("write");
    let frist = Duration::from_secs(10);
    tokio::time::timeout(frist, laeuft.notified()).await.expect("Anfrage kam nicht an");
    drop(client);
    tokio::time::timeout(frist, weg.notified()).await.expect("Anfrage läuft ohne Client weiter");
}

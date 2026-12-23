//! Die weiteren Autos ziehen direkt nach dem Takt des ersten Autos nach (Summen-Deckel: kein 30-s-Versatz).
#![allow(clippy::unwrap_used)]
use dvhub_ev::eos_evcc_bridge::{BridgeDeps, EosEvccBridge};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn nachzuegler_laeuft_nach_jedem_takt_des_ersten_autos() {
    let ticks = Arc::new(AtomicUsize::new(0));
    let t = ticks.clone();
    let mut d = BridgeDeps::new(Arc::new(|| json!({}).into()), Arc::new(|_| Box::pin(async { Ok(None) })), Arc::new(|_, _| None));
    d.now = Arc::new(|| 1_796_731_200_000.0);
    let b = EosEvccBridge::new(d);
    b.start_then(
        40,
        Some(Arc::new(move || {
            let t = t.clone();
            Box::pin(async move {
                t.fetch_add(1, Ordering::SeqCst);
            })
        })),
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    b.stop();
    let n = ticks.load(Ordering::SeqCst);
    assert!(n >= 3, "Nachzügler lief {n}-mal");
}

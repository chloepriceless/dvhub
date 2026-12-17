//! Wiederkehrende Aufgaben, die nie still sterben (Node `services/safe-async.js` `safeInterval`/`safeAsync`).
//!
//! Ein Fehler oder Panik-freier `Err` eines Laufs wird protokolliert (`safe_interval_error`), der nächste Lauf kommt
//! trotzdem. Die Schleife endet mit dem [`ShutdownSignal`](crate::ShutdownSignal). Abstände misst die monotone Uhr
//! (tokio `interval`), Uhrsprünge der Wanduhr verschieben nichts (A11).

use crate::{EventLog, Severity, ShutdownSignal};
use std::future::Future;
use std::time::Duration;

/// Startet `f` alle `period` (erster Lauf nach `period`, wie `setInterval`).
pub fn safe_interval<F, Fut>(
    name: &'static str,
    period: Duration,
    events: EventLog,
    stop: ShutdownSignal,
    mut f: F,
) -> tokio::task::JoinHandle<()>
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    tokio::spawn(async move {
        let mut iv = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = stop.wait() => break,
                _ = iv.tick() => {
                    if let Err(e) = f().await {
                        tracing::error!(name, error = %e, "safe_interval_error");
                        events.push("safe_interval_error", serde_json::json!({ "name": name, "error": e.to_string() }), Severity::Error);
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(start_paused = true)]
    async fn fehler_stoppen_die_schleife_nicht() {
        let n = Arc::new(AtomicUsize::new(0));
        let ev = EventLog::new(10);
        let stop = ShutdownSignal::new();
        let n2 = Arc::clone(&n);
        let h = safe_interval("test", Duration::from_secs(1), ev.clone(), stop.clone(), move || {
            let n = Arc::clone(&n2);
            async move {
                n.fetch_add(1, Ordering::SeqCst);
                anyhow::bail!("immer kaputt")
            }
        });
        tokio::time::sleep(Duration::from_millis(3500)).await;
        stop.trigger();
        h.await.expect("beendet");
        assert_eq!(n.load(Ordering::SeqCst), 3);
        assert_eq!(ev.recent(10).len(), 3);
    }
}

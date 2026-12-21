//! Laufzeit-Helfer (Node `runtime-performance.js` @84694cce) – Besitz `dvhub-api`.
//!
//! Hier: `resolutionFilterLimit`, `normalizePollIntervalMs`, `createSerialTaskRunner`. Die Schreibpuffer
//! (`createTelemetryWriteBuffer`, `createControlEventBuffer`, `isRetryableWriteError`) hat `dvhub-store` in
//! `dvhub_store::buffers` gebaut – dort, wo sie schreiben; hier nicht doppelt.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::{Mutex, Notify};

/// Node `RESOLUTION_CARRY_SLACK_SECONDS`.
pub const RESOLUTION_CARRY_SLACK_SECONDS: f64 = 1.0;

/// Node `resolutionFilterLimit(maxSeconds)`: feine Ansichten (< 900 s) lassen 1 s Rundungsübertrag mehr zu.
pub fn resolution_filter_limit(max_seconds: f64) -> f64 {
    if !max_seconds.is_finite() {
        return max_seconds;
    }
    if max_seconds < 900.0 { max_seconds + RESOLUTION_CARRY_SLACK_SECONDS } else { max_seconds }
}

/// Node `normalizePollIntervalMs(value, minimumMs = 1000)` (`value` schon als `Number(value)`).
pub fn normalize_poll_interval_ms(value: f64, minimum_ms: f64) -> f64 {
    if !value.is_finite() || value <= 0.0 {
        return minimum_ms;
    }
    minimum_ms.max((value + 0.5).floor())
}

type Task = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Default)]
struct RunnerState {
    running: bool,
    queued: bool,
    /// Zähler abgeschlossener Läufe (wartende `run()` warten auf „ihren“ Lauf).
    finished: u64,
}

/// Node `createSerialTaskRunner({ task, queueWhileRunning })`: höchstens ein Lauf gleichzeitig; ein Aufruf während
/// eines Laufs merkt (bei `queue_while_running`) genau einen Folgelauf vor und wartet wie Node auf das Ende der Schleife.
#[derive(Clone)]
pub struct SerialTaskRunner {
    task: Task,
    queue_while_running: bool,
    state: Arc<Mutex<RunnerState>>,
    done: Arc<Notify>,
}

impl SerialTaskRunner {
    pub fn new<F, Fut>(task: F, queue_while_running: bool) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self { task: Arc::new(move || Box::pin(task())), queue_while_running, state: Arc::default(), done: Arc::new(Notify::new()) }
    }

    /// Node `run()`: läuft schon einer, auf dessen Schleifen-Ende warten (ggf. Folgelauf vormerken).
    pub async fn run(&self) {
        let mut st = self.state.lock().await;
        if st.running {
            if self.queue_while_running {
                st.queued = true;
            }
            let target = st.finished + 1;
            let notified = self.done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            drop(st);
            loop {
                notified.as_mut().await;
                if self.state.lock().await.finished >= target {
                    return;
                }
                notified.set(self.done.notified());
                notified.as_mut().enable();
            }
        }
        st.running = true;
        drop(st);
        loop {
            self.state.lock().await.queued = false;
            (self.task)().await;
            let mut st = self.state.lock().await;
            if !st.queued {
                st.running = false;
                st.finished += 1;
                break;
            }
        }
        self.done.notify_waiters();
    }

    /// Node `isRunning()`.
    pub async fn is_running(&self) -> bool {
        self.state.lock().await.running
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn grenzen_wie_node() {
        assert_eq!(resolution_filter_limit(5.0), 6.0);
        assert_eq!(resolution_filter_limit(900.0), 900.0);
        assert!(resolution_filter_limit(f64::NAN).is_nan());
        assert_eq!(normalize_poll_interval_ms(f64::NAN, 1000.0), 1000.0);
        assert_eq!(normalize_poll_interval_ms(-5.0, 1000.0), 1000.0);
        assert_eq!(normalize_poll_interval_ms(500.0, 1000.0), 1000.0);
        assert_eq!(normalize_poll_interval_ms(2500.4, 1000.0), 2500.0);
        assert_eq!(normalize_poll_interval_ms(2500.5, 1000.0), 2501.0);
    }

    #[tokio::test]
    async fn seriell_mit_einem_folgelauf() {
        let n = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Notify::new());
        let (n2, g2) = (n.clone(), gate.clone());
        let r = SerialTaskRunner::new(
            move || {
                let (n, g) = (n2.clone(), g2.clone());
                async move {
                    n.fetch_add(1, Ordering::SeqCst);
                    g.notified().await;
                }
            },
            true,
        );
        let a = tokio::spawn({
            let r = r.clone();
            async move { r.run().await }
        });
        while n.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        assert!(r.is_running().await);
        // Zwei Aufrufe während des Laufs → genau ein Folgelauf.
        let b = tokio::spawn({
            let r = r.clone();
            async move { r.run().await }
        });
        let c = tokio::spawn({
            let r = r.clone();
            async move { r.run().await }
        });
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        gate.notify_one();
        while n.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
        gate.notify_one();
        let _ = tokio::join!(a, b, c);
        assert_eq!(n.load(Ordering::SeqCst), 2);
        assert!(!r.is_running().await);
    }
}

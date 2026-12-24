//! Eigener Thread mit niedriger Priorität für die Planrechnung.
//!
//! Ein Planlauf rechnet am Stück, auf einem Gerät mit einem Kern minutenlang. Mit gleicher Priorität bekam er so viel
//! Rechenzeit wie die Regelung und das Lesen der Geräte; deren Takt hatte dann Aussetzer. Der Thread lebt nur für einen
//! Lauf: Die Priorität lässt sich ohne Sonderrechte senken, aber nicht wieder heben, ein wiederverwendeter Thread (z. B. aus
//! `spawn_blocking`) bliebe für alles Spätere langsam. Threads, die der Kern selbst startet, erben die Priorität.

use tokio::sync::oneshot;

/// Nice-Wert der Planrechnung (0 = normal, 19 = niedrigste): rund ein Zehntel der Rechenzeit, solange andere rechnen
/// wollen, sonst alles.
#[cfg(target_os = "linux")]
const PLAN_NICE: i32 = 10;

/// Rechnet `job` in einem eigenen Thread. Wie bei `spawn_blocking` läuft `job` zu Ende, auch wenn niemand mehr auf das Ergebnis
/// wartet, und eine Panik kommt als Fehlertext an.
pub fn spawn<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> impl Future<Output = Result<T, String>> + Send + 'static {
    let (tx, rx) = oneshot::channel();
    let work = move || {
        lower_priority();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).map_err(|p| {
            let text = p.downcast_ref::<&str>().map(|s| (*s).to_string()).or_else(|| p.downcast_ref::<String>().cloned());
            format!("plan thread panicked with message {:?}", text.unwrap_or_default())
        });
        let _ = tx.send(r);
    };
    let started = std::thread::Builder::new().name("eos-plan".into()).spawn(work);
    async move {
        // Startet der Thread nicht, ist `job` schon verworfen (samt Sperre) und der Lauf gescheitert.
        started.map_err(|e| format!("plan thread not started: {e}"))?;
        rx.await.map_err(|e| e.to_string())?
    }
}

/// Senkt nur den aufrufenden Thread. Gelingt es nicht, rechnet er mit normaler Priorität. Läuft der Dienst schon mit niedrigerer
/// Priorität, bleibt sie.
#[cfg(target_os = "linux")]
fn lower_priority() {
    use rustix::process::{getpriority_process, setpriority_process};
    // Unter Linux gilt die Priorität je Thread, `None` ist der aufrufende.
    if getpriority_process(None).is_ok_and(|now| now < PLAN_NICE) {
        let _ = setpriority_process(None, PLAN_NICE);
    }
}
#[cfg(not(target_os = "linux"))]
fn lower_priority() {}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Nice-Wert des aufrufenden Threads.
    #[cfg(target_os = "linux")]
    fn nice() -> i32 {
        let s = std::fs::read_to_string("/proc/thread-self/stat").unwrap();
        s.rsplit_once(')').unwrap().1.split_whitespace().nth(16).unwrap().parse().unwrap()
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn nur_die_planrechnung_hat_niedrige_prioritaet() {
        let before = nice();
        let (own, child) = spawn(|| (nice(), std::thread::spawn(nice).join().unwrap())).await.unwrap();
        assert_eq!((own, child), (PLAN_NICE.max(before), PLAN_NICE.max(before)), "auch die Such-Threads des Kerns");
        assert_eq!(nice(), before, "der aufrufende Thread bleibt, wie er war");
        for _ in 0..4 {
            assert_eq!(tokio::task::spawn_blocking(nice).await.unwrap(), before, "keine Priorität in wiederverwendeten Threads");
        }
    }

    #[tokio::test]
    async fn panik_kommt_als_fehler_an_und_gibt_alles_frei() {
        struct Frei(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Frei {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard = Frei(done.clone());
        let e = spawn(move || -> u8 {
            let _guard = guard;
            panic!("Kern kaputt")
        })
        .await
        .unwrap_err();
        assert!(e.contains("panicked") && e.contains("Kern kaputt"), "{e}");
        assert!(done.load(std::sync::atomic::Ordering::SeqCst), "Sperre des Laufs bleibt nicht hängen");
    }

    #[tokio::test]
    async fn laeuft_ohne_wartenden_zu_ende() {
        let (tx, rx) = oneshot::channel();
        drop(spawn(move || tx.send(7)));
        assert_eq!(rx.await, Ok(7));
    }
}

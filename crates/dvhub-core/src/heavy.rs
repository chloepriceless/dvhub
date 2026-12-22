//! Schwere Anfragen in Reihe (Node `services/heavy-queue.js`, Christin 02.10.2026: schnelles Durchklicken der
//! Historie trieb DVhub über sein Container-Limit).
//!
//! * höchstens `max` Berechnungen gleichzeitig, der Rest wartet,
//! * ist der Aufrufer beim Start schon weg, wird übersprungen ([`Skipped`]),
//! * gleiche Anfrage (Schlüssel, z. B. Pfad + Query) gleichzeitig → nur einmal rechnen, alle bekommen dasselbe.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::{Semaphore, broadcast};

/// Aufrufer war schon weg, als die Berechnung an der Reihe war (Node `SKIPPED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Skipped;

type Shared<T> = Result<T, Skipped>;

pub struct HeavyQueue<T: Clone + Send + 'static> {
    permits: Arc<Semaphore>,
    inflight: Arc<Mutex<HashMap<String, broadcast::Sender<Shared<T>>>>>,
}

impl<T: Clone + Send + 'static> Clone for HeavyQueue<T> {
    fn clone(&self) -> Self {
        Self { permits: Arc::clone(&self.permits), inflight: Arc::clone(&self.inflight) }
    }
}

impl<T: Clone + Send + 'static> HeavyQueue<T> {
    /// Node-Vorgabe `max = 2`.
    pub fn new(max: usize) -> Self {
        Self { permits: Arc::new(Semaphore::new(max.max(1))), inflight: Arc::new(Mutex::new(HashMap::new())) }
    }

    /// `gone()` wird beim Start geprüft (Verbindung zu → überspringen).
    pub async fn run<F, Fut>(&self, key: Option<&str>, gone: impl Fn() -> bool, f: F) -> Shared<T>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        // Wird der Aufrufer (die HTTP-Anfrage) abgebrochen, während er rechnet, wird dieses Future fallengelassen:
        // der Eintrag muss dann trotzdem aus `inflight` verschwinden, sonst wartet jede spätere gleiche Anfrage
        // ewig auf einen Absender, der nie sendet. Wartende, deren Absender weg ist, rechnen selbst weiter.
        struct Cleanup<'a, V> {
            m: &'a Mutex<HashMap<String, broadcast::Sender<V>>>,
            k: Option<String>,
        }
        impl<V> Cleanup<'_, V> {
            fn take(&mut self) -> Option<broadcast::Sender<V>> {
                let k = self.k.take()?;
                self.m.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&k)
            }
        }
        impl<V> Drop for Cleanup<'_, V> {
            fn drop(&mut self) {
                self.take();
            }
        }
        let mut cleanup = Cleanup { m: &self.inflight, k: None };
        if let Some(k) = key {
            loop {
                let rx = {
                    let mut m = self.inflight.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    match m.get(k) {
                        Some(tx) => Some(tx.subscribe()),
                        None => {
                            let (tx, _) = broadcast::channel(1);
                            m.insert(k.to_string(), tx);
                            None
                        }
                    }
                };
                let Some(mut rx) = rx else {
                    cleanup.k = Some(k.to_string());
                    break;
                };
                match rx.recv().await {
                    Ok(r) => return r,
                    // Absender weg, ohne zu senden (abgebrochen): erneut versuchen, notfalls selbst rechnen.
                    Err(_) => {
                        if gone() {
                            return Err(Skipped);
                        }
                    }
                }
            }
        }
        let r = match self.permits.acquire().await {
            Ok(_permit) if !gone() => Ok(f().await),
            _ => Err(Skipped),
        };
        if let Some(tx) = cleanup.take() {
            let _ = tx.send(r.clone());
        }
        r
    }

    /// Laufende/wartende (für `/api/runtime`-Diagnose).
    pub fn stats(&self) -> (usize, usize) {
        let inflight = self.inflight.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len();
        (self.permits.available_permits(), inflight)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn gleiche_anfrage_nur_einmal_und_weg_wird_uebersprungen() {
        let q: HeavyQueue<u32> = HeavyQueue::new(2);
        let calls = Arc::new(AtomicUsize::new(0));
        let mk = |c: Arc<AtomicUsize>| {
            move || async move {
                c.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                7
            }
        };
        let (a, b) = tokio::join!(
            q.run(Some("/api/history?m=1"), || false, mk(Arc::clone(&calls))),
            q.run(Some("/api/history?m=1"), || false, mk(Arc::clone(&calls)))
        );
        assert_eq!((a, b), (Ok(7), Ok(7)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(q.run(None, || true, mk(Arc::clone(&calls))).await, Err(Skipped));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// Abgebrochene Anfrage (Future fallengelassen) darf spätere gleiche Anfragen nicht ewig warten lassen.
    #[tokio::test]
    async fn abgebrochene_anfrage_blockiert_spaetere_nicht() {
        let q: HeavyQueue<u32> = HeavyQueue::new(2);
        let abgebrochen = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            q.run(
                Some("/api/history/summary?x=1"),
                || false,
                || async {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    1
                },
            ),
        )
        .await;
        assert!(abgebrochen.is_err(), "erste Anfrage war noch am Rechnen und wurde abgebrochen");
        let spaeter =
            tokio::time::timeout(std::time::Duration::from_secs(2), q.run(Some("/api/history/summary?x=1"), || false, || async { 9 }))
                .await;
        assert_eq!(spaeter.expect("hängt nicht"), Ok(9));
        assert_eq!(q.stats().1, 0, "nichts bleibt in inflight stehen");
    }

    /// Wartende, deren Absender abgebrochen wurde, rechnen selbst weiter statt `Skipped` zu bekommen.
    #[tokio::test]
    async fn wartende_rechnen_nach_abbruch_des_absenders_selbst() {
        let q: HeavyQueue<u32> = HeavyQueue::new(2);
        let q2 = q.clone();
        let owner = tokio::spawn(async move {
            q2.run(
                Some("k"),
                || false,
                || async {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    1
                },
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let q3 = q.clone();
        let waiter = tokio::spawn(async move { q3.run(Some("k"), || false, || async { 5 }).await });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        owner.abort();
        let r = tokio::time::timeout(std::time::Duration::from_secs(2), waiter).await.expect("hängt nicht").expect("join");
        assert_eq!(r, Ok(5));
    }
}

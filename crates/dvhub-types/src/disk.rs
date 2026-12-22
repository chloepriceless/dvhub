//! Dateizugriffe, die auf einer langsamen oder hängenden Speicherkarte stehen bleiben können.

use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};

/// Alles, was auf die Platte schreibt und nicht über `dvhub_core::durable` läuft, gehört hier hinein: DVhub hat nur zwei Arbeitsfäden.
/// Solange `f` läuft, übernimmt ein anderer Faden die übrigen Tasks; nur der aufrufende wartet. Ohne Runtime und in der einfädigen
/// Runtime der Tests läuft `f` direkt.
///
/// Nicht unter einer Sperre aufrufen, die der Regeltakt oder der Not-Halt braucht: Sie bliebe so lange zu. Muss es unter einer anderen
/// Sperre sein, dann gehört sie mit [`lock`] genommen.
pub fn blocking<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// Eine Sperre nehmen, unter der geschrieben wird: Ist sie belegt, gibt auch der Wartende seinen Arbeitsfaden frei.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => blocking(|| m.lock().unwrap_or_else(PoisonError::into_inner)),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{blocking, lock};

    #[test]
    fn laeuft_ohne_runtime_einfaedig_und_verschachtelt() {
        assert_eq!(blocking(|| 1), 1);
        let einfaedig = tokio::runtime::Builder::new_current_thread().build().unwrap();
        assert_eq!(einfaedig.block_on(async { blocking(|| 2) }), 2);
        let mehrere = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
        let task = async { blocking(|| blocking(|| 3)) };
        assert_eq!(mehrere.block_on(async { tokio::spawn(task).await.unwrap() }), 3);
        assert_eq!(mehrere.block_on(async { tokio::task::spawn_blocking(|| blocking(|| 4)).await.unwrap() }), 4);
    }

    /// Ein einziger Arbeitsfaden, und der Schreiber hängt: andere Tasks laufen weiter.
    #[test]
    fn ein_haengender_schreiber_gibt_den_faden_frei() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
        let (frei, warten) = std::sync::mpsc::channel::<()>();
        let haengt = rt.spawn(async move { blocking(|| warten.recv().is_ok()) });
        let (fertig, ergebnis) = std::sync::mpsc::channel();
        rt.spawn(async move { fertig.send(()).unwrap() });
        assert!(ergebnis.recv_timeout(std::time::Duration::from_secs(5)).is_ok(), "zweiter Task läuft");
        frei.send(()).unwrap();
        assert!(rt.block_on(haengt).unwrap());
    }

    /// Wie oben, und ein zweiter Task wartet auf die Sperre des hängenden Schreibers.
    #[test]
    fn auch_wer_auf_seine_sperre_wartet_gibt_den_faden_frei() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
        let m = std::sync::Arc::new(std::sync::Mutex::new(0));
        let (frei, warten) = std::sync::mpsc::channel::<()>();
        let (hat, hat_sperre) = std::sync::mpsc::channel();
        let a = m.clone();
        let haengt = rt.spawn(async move {
            let mut g = lock(&a);
            hat.send(()).unwrap();
            let _ = blocking(|| warten.recv());
            *g += 1;
        });
        hat_sperre.recv().unwrap();
        let (beginnt, begonnen) = std::sync::mpsc::channel();
        let wartet = rt.spawn(async move {
            beginnt.send(()).unwrap();
            *lock(&m)
        });
        begonnen.recv().unwrap();
        let (fertig, ergebnis) = std::sync::mpsc::channel();
        rt.spawn(async move { fertig.send(()).unwrap() });
        assert!(ergebnis.recv_timeout(std::time::Duration::from_secs(5)).is_ok(), "dritter Task läuft");
        frei.send(()).unwrap();
        rt.block_on(haengt).unwrap();
        assert_eq!(rt.block_on(wartet).unwrap(), 1);
    }
}

//! `services/wallbox/steps.js` @84694cce — Bausteine für Befehle aus mehreren Schritten.
//!
//! Optionen der Brücke je Befehl: `limited` (erst Strom einzeln quittiert, dann freigeben), `resend` (gemerkter Strom
//! gilt nicht als gesendet), `proceed` (vor jedem weiteren Schritt: Not-Halt oder strengere Grenze beendet die Folge).

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// `STEP_ABORTED`.
pub fn step_aborted() -> Value {
    json!({"ok": false, "aborted": true, "error": STEP_ABORTED_ERROR})
}
pub const STEP_ABORTED_ERROR: &str = "abgebrochen (Not-Halt oder strengere Grenze)";

/// `BELOW_MIN`: die Box kann so wenig Strom nicht.
pub fn below_min() -> Value {
    json!({"ok": false, "error": "below_min"})
}

/// Schritt-Optionen (Node `opts` `{limited, resend, stepwise, resume, proceed}`): derselbe Typ wie der Port der
/// EOS-evcc-Brücke ([`dvhub_core::ports::EvccStepOpts`]).
pub use dvhub_core::ports::EvccStepOpts as StepOpts;

/// `mayProceed(opts)`.
pub fn may_proceed(o: &StepOpts) -> bool {
    o.proceed.as_ref().is_none_or(|p| p())
}

/// `checkStep(opts)` als Fehler (für Treiber, die Fehler als Ausnahme melden).
pub fn check_step(o: &StepOpts) -> Result<(), String> {
    if may_proceed(o) { Ok(()) } else { Err(STEP_ABORTED_ERROR.to_string()) }
}

const REWRITE_MS: f64 = 5.0 * 60_000.0;
const RESEND_MIN_MS: f64 = 5_000.0;

/// `createWriteMemo(now)`: denselben Wert höchstens alle 5 min schreiben, mit `resend` frühestens nach 5 s. Der Merker
/// gilt erst nach der Quittung — vor jedem Schreiben wird er gelöscht.
pub struct WriteMemo {
    now: Arc<dyn Fn() -> f64 + Send + Sync>,
    written: Mutex<HashMap<String, (Value, f64)>>,
}

impl WriteMemo {
    pub fn new(now: Arc<dyn Fn() -> f64 + Send + Sync>) -> Self {
        Self { now, written: Mutex::new(HashMap::new()) }
    }
    pub fn value(&self, key: &str) -> Option<Value> {
        self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(key).map(|(v, _)| v.clone())
    }
    /// `true` = wirklich geschrieben. `send` gibt `Err` bei Fehler (dann bleibt kein Merker).
    pub async fn write<F, Fut, E>(&self, key: &str, value: Value, send: F, force: bool, resend: bool) -> Result<bool, E>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), E>>,
    {
        {
            let mut w = self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((v, at)) = w.get(key) {
                let gap = if resend { RESEND_MIN_MS } else { REWRITE_MS };
                if !force && *v == value && (self.now)() - at < gap {
                    return Ok(false);
                }
            }
            w.remove(key);
        }
        send().await?;
        let at = (self.now)();
        self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key.to_string(), (value, at));
        Ok(true)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[tokio::test]
    async fn merker_wie_node() {
        let t = Arc::new(AtomicU64::new(1_000_000));
        let tc = Arc::clone(&t);
        let m = WriteMemo::new(Arc::new(move || tc.load(Ordering::SeqCst) as f64));
        let ok = || async { Ok::<(), ()>(()) };
        assert_eq!(m.write("a", json!(6), ok, false, false).await, Ok(true));
        assert_eq!(m.write("a", json!(6), ok, false, false).await, Ok(false));
        t.fetch_add(4_999, Ordering::SeqCst);
        assert_eq!(m.write("a", json!(6), ok, false, true).await, Ok(false), "resend erst nach 5 s");
        t.fetch_add(1, Ordering::SeqCst);
        assert_eq!(m.write("a", json!(6), ok, false, true).await, Ok(true));
        assert_eq!(m.write("a", json!(7), ok, false, false).await, Ok(true), "anderer Wert sofort");
        assert_eq!(m.write("a", json!(7), ok, true, false).await, Ok(true), "force");
        // Fehler: Merker gelöscht, nächster Versuch schreibt.
        assert_eq!(m.write("a", json!(7), || async { Err::<(), ()>(()) }, true, false).await, Err(()));
        assert_eq!(m.value("a"), None);
        assert_eq!(m.write("a", json!(7), ok, false, false).await, Ok(true));
        t.fetch_add(300_000, Ordering::SeqCst);
        assert_eq!(m.write("a", json!(7), ok, false, false).await, Ok(true), "nach 5 min erneut");
        assert!(may_proceed(&StepOpts::default()));
        let no = StepOpts { proceed: Some(Arc::new(|| false)), ..Default::default() };
        assert_eq!(check_step(&no), Err(STEP_ABORTED_ERROR.to_string()));
    }
}

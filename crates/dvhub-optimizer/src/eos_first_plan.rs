//! Erstplan-Wache (Node `services/optimizer/eos-first-plan.js` @84694cce): **entfällt im Prozess** (A-P09-18).
//! Die Wache holte nach einem Neustart den ersten Plan eines EOS, das nach eigenem Takt rechnet
//! (`optimizer.eosStartAfterPreviousRun`). Der Kern im Prozess rechnet nur, wenn DVhub ihn anstößt
//! ([`crate::eos_run_trigger`]); übrig bleibt die Frische-Prüfung.

use serde_json::Value;

/// Node `isFreshEosSolution(solution, sinceMs)`.
pub fn is_fresh_eos_solution(solution: Option<&Value>, since_ms: Option<f64>) -> bool {
    let Some(sol) = solution.filter(|s| crate::jsv::truthy(Some(s))) else { return false };
    let Some(since) = since_ms.filter(|s| s.is_finite()) else { return true };
    crate::jsv::date_parse(sol.get("generatedAt")).is_some_and(|g| g as f64 >= since)
}

//! Not-Halt-Rücknahme genau einmal (Entscheidung vom 09.12., sicherheitsrelevant).
//!
//! Christins Regel „als ob die Kiste aus ist“: beim Eintritt in den Not-Halt nimmt DVhub seine eigenen Vorgaben
//! **einmal** zurück, danach schreibt es nichts mehr. Node: `control-commands.js:229`
//! `ctx.eosEvccBridge?.emergencyStop?.()` – die Brücke stoppt die Ladung, die DVhub selbst gestartet hat (Eigentum in
//! `ev_owned.json`), bzw. hebt die eigene Begrenzung auf. Node schickt Wallbox-Writes nicht durchs Tor; Rust schon
//! (A12), und das Tor sperrt im Not-Halt jede normale Absicht.
//!
//! Weg durchs Tor: [`run_once`] lässt beim Not-Halt-Eintritt **einen** Rücknahme-Lauf je Gerät und Not-Halt zu
//! (Tor-Zulassung `admit_legacy_run(device, Some(rule))` = „im Not-Halt mit Regel“) und legt ihn für die Dauer des
//! Aufrufs in einen Task-Bereich. Der Schreibweg des Geräts (`dvhub-devices`) holt ihn mit [`current`] und reicht seine Absicht
//! mit `Action::HaltNeutralize` und diesem Lauf ein. Ergebnis am Tor:
//!
//! * im Bereich: zugelassen (Not-Halt-Regel des Laufs; `never`-Punkte bleiben auch hier gesperrt, H-8);
//! * außerhalb (später, anderer Task, zweiter Aufruf im selben Not-Halt): kein Lauf → `haltNeutralize` ohne Literal
//!   `neutralize_not_neutral`, `command` `not_halt` – nichts geht mehr raus.
//!
//! Ob DVhub die Ladung gestartet hat, entscheidet die Brücke (`dvhub-ev`, Eigentum); dieses Modul begrenzt nur den Weg.
//! Grenze: der Bereich ist ein `tokio::task_local` – was die Brücke in einer neuen Task (`tokio::spawn`) sendet, hat
//! keinen Lauf und wird gesperrt (sicher, aber dann fehlt die Rücknahme).

use crate::Ctx;
use crate::gate::LegacyRun;
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

/// Gemerkte Rücknahmen: je Gerät die Nummer des Not-Halts, in dem zuletzt zurückgenommen wurde (nicht die Uhrzeit: nach
/// einem Rücksprung der Systemzeit hielte sie einen neuen Not-Halt für den alten). Liegt in `ctx.ports.halt_release`.
#[derive(Clone, Default)]
pub struct HaltReleaseLatch {
    used: Arc<Mutex<HashMap<String, u64>>>,
}

impl HaltReleaseLatch {
    /// `true`, wenn für diesen Not-Halt noch keine Rücknahme lief (und merkt sie dann).
    fn claim(&self, device: &str, halt: u64) -> bool {
        self.used.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(device.to_string(), halt) != Some(halt)
    }
}

/// Der Lauf im aktuellen Bereich.
#[derive(Debug, Clone)]
struct Scope {
    run: LegacyRun,
}

tokio::task_local! {
    static SCOPE: Scope;
}

/// Ergebnis, wenn im selben Not-Halt schon zurückgenommen wurde (die Rücknahme selbst läuft nicht noch einmal).
pub fn already_released() -> Value {
    serde_json::json!({ "ok": true, "skipped": "halt_release_used" })
}

/// Rücknahme `release` für `device` genau einmal je Not-Halt; `rule` steht als `in_halt` in der Tor-Zulassung
/// (Protokoll). Nur im Not-Halt: außerhalb läuft nichts (`{ok:true, skipped:"not_halted"}`).
pub async fn run_once<F>(ctx: &Ctx, device: &str, rule: &str, release: F) -> Value
where
    F: Future<Output = Value>,
{
    if !ctx.gate.is_halted() {
        return serde_json::json!({ "ok": true, "skipped": "not_halted" });
    }
    let halt = ctx.gate.halt_generation().await;
    if !ctx.ports.halt_release.claim(device, halt) {
        return already_released();
    }
    let run = ctx.gate.admit_legacy_run(device, Some(rule));
    SCOPE.scope(Scope { run }, release).await
}

/// Wiederholung einer Rücknahme, die nachweislich noch aussteht (`dvhub-kern`, `halt_retry`): wie [`run_once`], ohne die Sperre
/// „schon gelaufen“. Zahl und Abstand begrenzt der Kern; ob es noch etwas zurückzunehmen gibt, entscheidet der Aufgerufene.
pub async fn run_again<F>(ctx: &Ctx, device: &str, rule: &str, release: F) -> Value
where
    F: Future<Output = Value>,
{
    if !ctx.gate.is_halted() {
        return serde_json::json!({ "ok": true, "skipped": "not_halted" });
    }
    let run = ctx.gate.admit_legacy_run(device, Some(rule));
    SCOPE.scope(Scope { run }, release).await
}

/// Rücknahme-Lauf für `device`, wenn der aufrufende Task gerade in [`run_once`] für dieses Gerät läuft.
pub fn current(device: &str) -> Option<LegacyRun> {
    SCOPE.try_with(|s| (s.run.device == device).then(|| s.run.clone())).ok().flatten()
}

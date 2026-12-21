//! Abholpfad hinter dem Tor (VCL v6 D.1 R-T3; Node `pickupVerdict`, `services/gate/index.js@8c0f34ea`).
//!
//! Was ein Abnehmer selbst abholt (`GET /api/integration/loxone`, `/home-assistant`, der MQTT-Spiegel
//! `control/*`), ist ein Schreibpfad: wer abholt, setzt den Wert um. Herausgegeben wird eine Vorgabe nur,
//! wenn das Tor für das Gerät offen ist. Es urteilen die Vorprüfungen, die eine Vorgabe (`command`)
//! unabhängig von Wert und Punkt sperren, in derselben Reihenfolge: 1 Not-Halt (auch unlesbar),
//! 3 Lese-Modus (auch unlesbar), 4 Schreibfreigabe (jeder Zustand außer `open`).
//!
//! Reine Funktion: kein Ereignis, keine `opId`, keine Lese-Modus-Zählung – Herausgeben ist kein
//! Schreibversuch von DVhub, der Abnehmer fragt alle paar Sekunden.

use crate::release::ReleaseState;
use dvhub_record::write::Outcome;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickupVerdict {
    /// Vorgabe darf herausgegeben werden.
    Open,
    /// „Keine Vorgabe“ – mit dem Grund wie bei `submit`.
    Closed { outcome: Outcome, detail: &'static str, blocked_by: &'static str },
}

impl PickupVerdict {
    pub fn is_open(self) -> bool {
        self == Self::Open
    }

    /// Form wie Node: `{ open: true }` bzw. `{ open: false, outcome, detail, blockedBy }`.
    pub fn node_json(self) -> serde_json::Value {
        match self {
            Self::Open => serde_json::json!({ "open": true }),
            Self::Closed { outcome, detail, blocked_by } => {
                serde_json::json!({ "open": false, "outcome": outcome, "detail": detail, "blockedBy": blocked_by })
            }
        }
    }
}

/// Urteil für den Abholpfad eines Geräts. `halted`/`read_only`: `None` = Zustand unlesbar → sperrt
/// (fail-closed, Node `halt_state_unknown` / `read_only_state_unknown`).
pub fn pickup_verdict(halted: Option<bool>, read_only: Option<bool>, release: ReleaseState) -> PickupVerdict {
    match halted {
        Some(false) => {}
        Some(true) => return PickupVerdict::Closed { outcome: Outcome::BlockedNothalt, detail: "not_halt", blocked_by: "halt" },
        None => return PickupVerdict::Closed { outcome: Outcome::BlockedNothalt, detail: "halt_state_unknown", blocked_by: "halt" },
    }
    match read_only {
        Some(false) => {}
        Some(true) => return PickupVerdict::Closed { outcome: Outcome::BlockedReadonly, detail: "read_only", blocked_by: "readOnly" },
        None => {
            return PickupVerdict::Closed { outcome: Outcome::BlockedReadonly, detail: "read_only_state_unknown", blocked_by: "readOnly" };
        }
    }
    match release.detail() {
        None => PickupVerdict::Open,
        Some(detail) => PickupVerdict::Closed { outcome: Outcome::BlockedGate, detail, blocked_by: "release" },
    }
}

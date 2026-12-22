//! Zustellung je Versuch (VCL-Vertrag v6 §0.2, B.5, H-6) und das Ergebnis einer Tor-Operation.
//!
//! Vier Werte, kein fünfter – wie Node `services/gate/constants.js` `DELIVERIES` (@8c0f34ea):
//!
//! | Wert | Bedeutung | Folge für den Besitz |
//! |---|---|---|
//! | `acked` | Gegenstelle hat den Empfang quittiert (nicht: „Gerät steht im Sollzustand“) | bestätigt |
//! | `rejected` | nachgewiesene Nichtwirkung | unverändert |
//! | `notSent` | nachweislich nicht gesendet | unverändert |
//! | `unknown` | Wirkung unbestimmt – zählt als angekommen | unsicherer Kandidat |
//!
//! Modbus-Ausnahmen werden **nach Code** eingeordnet (H-6), nicht pauschal: 01/02/03 = Anfrage abgelehnt,
//! nichts geschrieben → `rejected`; 04/05/06/08/0A/0B und jeder nicht gelistete Code → `unknown`
//! (Node `delivery.js` `MODBUS_EXCEPTION_DELIVERY`, `classifyModbusError`). Beleg: Ein Rücknahme-Write
//! kann mit Ausnahme 4 scheitern, obwohl der Zielwert schon am Gerät steht.

pub use dvhub_record::write::Delivery;
use dvhub_record::write::Outcome;

/// Modbus-Ausnahme-Code → Zustellung (H-6). Nicht gelistete Codes (07, 09, ≥ 0C): `unknown` –
/// im Zweifel womöglich angekommen (IOP-5).
pub fn modbus_exception_delivery(code: u8) -> Delivery {
    match code {
        0x01..=0x03 => Delivery::Rejected,
        _ => Delivery::Unknown,
    }
}

/// Ergebnis einer Tor-Operation (`SubmitResult`, Anhang I.1 plus die Zusatzfelder des Node-Tors).
/// `delivery: None` = nicht versucht.
#[derive(Debug, Clone, PartialEq)]
pub struct SubmitResult {
    /// Je Versuch eindeutig: `loop-seq-device-point-step`, bei Wiederholung `~n` (Node `nextOpId`).
    pub op_id: String,
    pub outcome: Outcome,
    pub delivery: Option<Delivery>,
    /// Zusatzgrund (`not_halt`, `expired`, `lease_epoch_stale`, …).
    pub detail: Option<String>,
    /// Welche Vorprüfung entschieden hat (`halt`, `deadline`, …, `shape`, `dispatch`).
    pub blocked_by: Option<&'static str>,
    /// Grund aus der Einschränkungsprüfung bzw. der Formprüfung.
    pub reason: Option<String>,
    /// Modbus-Ausnahme-Code, wenn die Senke damit antwortete.
    pub exception_code: Option<u8>,
    /// Fehlermeldung der Senke.
    pub error: Option<String>,
}

impl SubmitResult {
    /// Gegenstelle hat quittiert (B.5 Zusatzfeld `delivered`).
    pub fn delivered(&self) -> bool {
        self.delivery == Some(Delivery::Acked)
    }

    /// Kann gewirkt haben (B.5 Zusatzfeld `possiblyEffective`).
    pub fn possibly_effective(&self) -> bool {
        self.delivery.is_some_and(Delivery::possibly_effective)
    }

    /// Wert liegt abholbereit (B.5 Zusatzfeld `pickup`).
    pub fn pickup(&self) -> bool {
        self.detail.as_deref() == Some("pickupPending")
    }

    /// JSON-Form wie Node `SubmitResult` (`types.js`, Feldnamen in Node-Schreibweise; Christin 20.11.:
    /// das gemeinsame Schema folgt den Node-Namen). Vertrauensklasse `contract`.
    pub fn node_json(&self) -> serde_json::Value {
        self.node_json_trust(false)
    }

    /// Wie [`Self::node_json`], für eine Roh-Register-Operation (`legacy: true`) mit Vertrauensklasse `legacy` (D.2).
    pub fn node_json_trust(&self, legacy: bool) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        m.insert("opId".into(), self.op_id.clone().into());
        m.insert("outcome".into(), serde_json::to_value(self.outcome).unwrap_or_default());
        m.insert("delivery".into(), self.delivery.map_or(serde_json::Value::Null, |d| d.as_str().into()));
        if let Some(d) = &self.detail {
            m.insert("detail".into(), d.clone().into());
        }
        if let Some(b) = self.blocked_by {
            m.insert("blockedBy".into(), b.into());
        }
        if let Some(r) = &self.reason {
            m.insert("reason".into(), r.clone().into());
        }
        if let Some(c) = self.exception_code {
            m.insert("exceptionCode".into(), c.into());
        }
        m.insert("trust".into(), if legacy { "legacy" } else { "contract" }.into());
        m.insert("delivered".into(), self.delivered().into());
        m.insert("pickup".into(), self.pickup().into());
        m.insert("possiblyEffective".into(), self.possibly_effective().into());
        serde_json::Value::Object(m)
    }
}

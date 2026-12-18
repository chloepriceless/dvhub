//! Abholsenke: DVhub stellt Sollwerte zum Abholen bereit (`GET /api/integration/loxone`, `/home-assistant`, MQTT-Spiegel
//! `<prefix>/control/*`; Node `services/gate/pickup.js` @84694cce). Ein Write ins Tor legt den Wert hier ab
//! (Zustellung `unknown` + `pickupPending`: niemand hat ihn abgeholt). Herausgegeben wird nur mit offenem Urteil des
//! Tors je Gerät ([`crate::Gate::pickup_verdict`]); sonst „keine Vorgabe“ mit Grund ([`suspension_of`]).

use crate::pickup::PickupVerdict;
use crate::{ReadBack, Sink, SinkAck, SinkError, WireOp};
use dvhub_record::write::EngValue;
use std::collections::BTreeMap;
use std::sync::RwLock;

/// Geräte des Abholpuffers im Tor (Node `PICKUP_GATE_DEVICES`).
pub const PICKUP_CONTROL: &str = "inverter";
pub const PICKUP_GRID_LIMIT: &str = "gridLimit";
pub const PICKUP_DV_SIGNAL: &str = "dvSignal";

/// Gründe für „keine Vorgabe“ (Node `PICKUP_SUSPENDED`).
pub const PICKUP_SUSPENDED: [&str; 5] = ["not_halt", "read_only", "config_unsafe", "not_released", "gate_error"];

/// Urteil → Grund oder `None` (offen); Node `suspensionOf`.
pub fn suspension_of(v: Option<PickupVerdict>) -> Option<&'static str> {
    match v {
        Some(PickupVerdict::Open) => None,
        Some(PickupVerdict::Closed { blocked_by: "halt", .. }) => Some("not_halt"),
        Some(PickupVerdict::Closed { blocked_by: "readOnly", .. }) => Some("read_only"),
        Some(PickupVerdict::Closed { blocked_by: "release", detail, .. }) => {
            Some(if detail == "profile_invalid" { "config_unsafe" } else { "not_released" })
        }
        _ => Some("gate_error"),
    }
}

/// Abholpuffer: letzter Wert je Gerät und Punkt.
#[derive(Default)]
pub struct PickupSink {
    values: RwLock<BTreeMap<(String, String), EngValue>>,
}

impl PickupSink {
    pub fn new() -> Self {
        Self::default()
    }

    /// Abgelegter Wert – nur für die Herausgabe nach offenem Urteil.
    pub fn value(&self, device: &str, point: &str) -> Option<EngValue> {
        self.values.read().unwrap_or_else(|e| e.into_inner()).get(&(device.to_string(), point.to_string())).cloned()
    }
}

impl Sink for PickupSink {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        self.write_ack(op).await.map(|_| ())
    }

    async fn write_ack(&self, op: &WireOp) -> Result<SinkAck, SinkError> {
        self.values.write().unwrap_or_else(|e| e.into_inner()).insert((op.device.clone(), op.point.clone()), op.value.clone());
        Ok(SinkAck::pickup_pending())
    }

    async fn read_back(&self, device: &str, point: &str) -> ReadBack {
        match self.value(device, point) {
            Some(v) => ReadBack::Value(v),
            None => ReadBack::Unsupported,
        }
    }
}

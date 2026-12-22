//! Platzhalter für `services/inverter/actuators/index.js` @84694cce – Besitz `dvhub-actuators`, angelegt als Platzhalter.

use crate::battery_core::DriverP;
use std::sync::Arc;

/// Vertrag-P-Treiber nach Name (Huawei, SolarEdge, Kostal).
pub fn prepare_apply_driver(name: &str) -> Option<Arc<dyn DriverP>> {
    match name {
        crate::huawei_sun2000::NAME => Some(Arc::new(crate::huawei_sun2000::HuaweiSun2000)),
        crate::solaredge_storedge::NAME => Some(Arc::new(crate::solaredge_storedge::SolaredgeStoredge)),
        crate::kostal_plenticore::NAME => Some(Arc::new(crate::kostal_plenticore::KostalPlenticore)),
        crate::sma_speedwire::NAME => Some(Arc::new(crate::sma_speedwire::SmaSpeedwire)),
        _ => None,
    }
}

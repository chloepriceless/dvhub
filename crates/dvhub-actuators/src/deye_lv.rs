//! `services/inverter/actuators/deye-lv.js` @84694cce — Deye LP3 (Niedervolt): derselbe Remote-mode-Treiber wie HP3,
//! andere Gerätetypen.

use crate::deye_hp3::DeyeRemote;

pub const LV_TYPES: [u16; 2] = [0x0500, 0x0005];

/// `DEYE_LV_DRIVER`.
pub fn driver() -> DeyeRemote {
    DeyeRemote { accept_types: LV_TYPES.to_vec(), label: "Deye LP3".into() }
}

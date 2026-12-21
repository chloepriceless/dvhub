//! `services/inverter/actuators/deye-lp1.js` @84694cce — Deye LP1: keine offizielle Registerkarte für die Akku-Steuerung,
//! DVhub lehnt immer ab (einmal gemeldet).

use crate::battery_core::Lv;
use crate::js::obj;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};

pub const NO_SOURCE: &str = "deye_lp1_no_official_source";

/// `createDeyeLp1Actuator(deps)`.
pub struct DeyeLp1 {
    logged: AtomicBool,
    push_log: Box<dyn Fn(&str, Value, Lv) + Send + Sync>,
}

impl DeyeLp1 {
    pub fn new(push_log: Box<dyn Fn(&str, Value, Lv) + Send + Sync>) -> Self {
        Self { logged: AtomicBool::new(false), push_log }
    }
    pub fn apply_setpoint(&self, target: &str) -> Value {
        if !self.logged.swap(true, Ordering::SeqCst) {
            (self.push_log)(
                "battery_actuator_entry_blocked",
                obj([
                    ("actuator", "deye-lp1".into()),
                    ("error", NO_SOURCE.into()),
                    ("target", target.into()),
                    ("text", "Deye LP1: keine offizielle Registerkarte für die Akku-Steuerung — DVhub steuert den Akku nicht.".into()),
                ]),
                Lv::Warn,
            );
        }
        obj([("ok", false.into()), ("deferred", true.into()), ("refused", true.into()), ("error", NO_SOURCE.into())])
    }
    pub fn tick(&self) -> Value {
        obj([("ok", true.into()), ("idle", true.into())])
    }
    pub fn release(&self) -> Value {
        obj([("ok", true.into()), ("idle", true.into())])
    }
    pub fn status(&self) -> Value {
        obj([("actuator", "deye-lp1".into()), ("owns", false.into()), ("blocked", NO_SOURCE.into())])
    }
}

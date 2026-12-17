//! Börsenautomatik für die Handy-App – `services/mobile-link/automation-view.js` @84694cce.
//!
//! Die Sicht (Positivliste fürs Lesen und Schreiben) liegt jetzt an einer Stelle:
//! [`dvhub_core::mobile_automation`] (vorher wortgleiche Kopie hier). Der Box-Agent setzt sie selbst durch
//! ([`crate::link_agent`], A-P17-8);
//! `dvhub-kern` prüft die Kennung zusätzlich in den Automations-Routen (`routes.rs`).

pub use dvhub_core::mobile_automation::{MOBILE_AUTOMATION_KEYS, PatchResult, config_view, parse_patch, plant_max_discharge_w};

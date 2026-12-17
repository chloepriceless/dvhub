//! Push-Eingang (Node `services/input-push.js` @84694cce): Feldliste, Schlüsseldatei und Kopfzeile. Eine Quelle für
//! `dvhub-read` (`input_push`, Besitzer) und `dvhub-api` (Routen `/api/input/*`).

use serde::Serialize;

pub const PUSH_KEY_FILE: &str = "input-push-key";
pub const PUSH_HEADER: &str = "x-dvhub-push-key";

/// Ein Push-Feld: logischer Eingang des Transports und Grenzen.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PushField {
    pub input: &'static str,
    pub min: f64,
    pub max: f64,
    pub label: &'static str,
}

/// `PUSH_FIELDS` (Vorzeichen wie im MQTT-Schema: Netz Bezug +, Batterie Laden +).
pub const PUSH_FIELDS: [(&str, PushField); 11] = [
    ("grid_w", PushField { input: "grid_total", min: -1e6, max: 1e6, label: "Netz gesamt (Bezug +)" }),
    ("grid_l1_w", PushField { input: "grid_l1", min: -1e6, max: 1e6, label: "Netz L1" }),
    ("grid_l2_w", PushField { input: "grid_l2", min: -1e6, max: 1e6, label: "Netz L2" }),
    ("grid_l3_w", PushField { input: "grid_l3", min: -1e6, max: 1e6, label: "Netz L3" }),
    ("pv_w", PushField { input: "pv_total", min: 0.0, max: 1e6, label: "PV gesamt" }),
    ("battery_w", PushField { input: "battery_power", min: -1e6, max: 1e6, label: "Batterie (Laden +)" }),
    ("soc_pct", PushField { input: "battery_soc", min: 0.0, max: 100.0, label: "Batterie-SoC" }),
    ("load_w", PushField { input: "consumption_total", min: 0.0, max: 1e6, label: "Hausverbrauch" }),
    ("load_l1_w", PushField { input: "consumption_l1", min: 0.0, max: 1e6, label: "Hausverbrauch L1" }),
    ("load_l2_w", PushField { input: "consumption_l2", min: 0.0, max: 1e6, label: "Hausverbrauch L2" }),
    ("load_l3_w", PushField { input: "consumption_l3", min: 0.0, max: 1e6, label: "Hausverbrauch L3" }),
];

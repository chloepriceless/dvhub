//! Beta-Funktionen und Update-Kanal (Node `beta-features.js` @84694cce) – Besitz `dvhub-api`.
//!
//! `runtime`-Merkmale laufen nur auf dem Kanal `dev`; `display`-Merkmale werden nur in der Oberfläche markiert.
//! Unbekannte Schlüssel sind zu (fail-closed).

use serde_json::Value;

/// Art der Sperre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Runtime,
    Display,
}

/// Ein Beta-Merkmal (Node `BETA_FEATURES[key]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BetaFeature {
    pub key: &'static str,
    pub label: &'static str,
    pub gate: Gate,
    pub paths: &'static [&'static str],
}

/// Node `BETA_FEATURES` (Reihenfolge wie dort).
pub const BETA_FEATURES: &[BetaFeature] = &[
    BetaFeature { key: "mqttCrossCheck", label: "MQTT-Kreuzprobe", gate: Gate::Runtime, paths: &["victron.mqttCrossCheck"] },
    BetaFeature { key: "multiGx", label: "Zweite GX-Anlage am selben Anschluss", gate: Gate::Runtime, paths: &["multiGx"] },
    BetaFeature { key: "peakShaving", label: "Peak Shaving (Bezugsgrenze)", gate: Gate::Runtime, paths: &["peakShaving"] },
    BetaFeature { key: "eosProxy", label: "DV-EOS-Optimierer", gate: Gate::Display, paths: &["optimizer.eosProxy"] },
    BetaFeature { key: "sungrowEms", label: "Sungrow-Akkusteuerung", gate: Gate::Display, paths: &["sungrow"] },
    BetaFeature {
        key: "accessControl",
        label: "Sicherheit & Zugang",
        gate: Gate::Display,
        paths: &[
            "security.lanCidrs",
            "security.lanSafeGroups",
            "security.trustedClientIps",
            "allowedHosts",
            "corsAllowedOrigins",
            "trustProxy",
            "trustedProxyIps",
            "modbusAllowedClients",
        ],
    },
];

pub const DEV_CHANNEL: &str = "dev";

/// Node `updateChannelOf(cfg)`: fehlt der Schlüssel, gilt `stable`.
pub fn update_channel_of(cfg: &Value) -> String {
    match cfg.get("updateChannel") {
        Some(Value::String(s)) if !dvhub_config::js::trim(s).is_empty() => dvhub_config::js::trim(s).to_string(),
        _ => "stable".into(),
    }
}

/// Node `betaGateOpen(cfg, key)`.
pub fn beta_gate_open(cfg: &Value, key: &str) -> bool {
    match BETA_FEATURES.iter().find(|f| f.key == key) {
        Some(f) if f.gate == Gate::Runtime => update_channel_of(cfg) == DEV_CHANNEL,
        _ => false,
    }
}

/// Node `betaFeatureForPath(path)`.
pub fn beta_feature_for_path(path: &str) -> Option<&'static str> {
    if path.is_empty() {
        return None;
    }
    BETA_FEATURES
        .iter()
        .find(|f| f.paths.iter().any(|p| path == *p || path.strip_prefix(p).is_some_and(|r| r.starts_with('.'))))
        .map(|f| f.key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wie_node_tests() {
        // test/beta-gate.test.js
        assert_eq!(update_channel_of(&json!({})), "stable");
        assert_eq!(update_channel_of(&json!({"updateChannel": "  dev "})), "dev");
        assert_eq!(update_channel_of(&json!({"updateChannel": 5})), "stable");
        assert!(beta_gate_open(&json!({"updateChannel": "dev"}), "peakShaving"));
        assert!(!beta_gate_open(&json!({"updateChannel": "stable"}), "peakShaving"));
        assert!(!beta_gate_open(&json!({"updateChannel": "dev"}), "eosProxy"), "display-Merkmal ist nie offen");
        assert!(!beta_gate_open(&json!({"updateChannel": "dev"}), "peakShavin"), "Tippfehler = zu");
        assert_eq!(beta_feature_for_path("peakShaving.enabled"), Some("peakShaving"));
        assert_eq!(beta_feature_for_path("peakShavingX"), None);
        assert_eq!(beta_feature_for_path("security.lanCidrs"), Some("accessControl"));
        assert_eq!(beta_feature_for_path(""), None);
    }
}

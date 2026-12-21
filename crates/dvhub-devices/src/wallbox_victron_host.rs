//! `services/wallbox/victron-host.js` @84694cce — die Victron-Wallbox nur mit passendem Wechselrichter.
//!
//! Gesperrt, wenn als Hersteller ein mitgeliefertes Profil gewählt ist, mit dem DVhub den GX nicht per Modbus erreicht
//! (Profil ohne `victron.transport = 'mqtt'` oder mit `victron.mqtt.schema = 'dvhub'`). Frei sind Victron und „kein
//! Hersteller“. Ist die Profilliste nicht lesbar, ist jeder andere Hersteller gesperrt.

use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

pub const VICTRON_WALLBOX_BLOCKED_TEXT: &str = "Die Victron-Wallbox lässt sich mit diesem Wechselrichter nicht steuern – dafür muss als Hersteller Victron eingestellt sein. DVhub gibt ihr nichts vor, auch keine Leistungsgrenze. Die letzte Vorgabe kann dort noch gelten: Die Box lädt dann vielleicht weiter oder bleibt gedrosselt oder gestoppt. Bitte direkt an der Wallbox prüfen und umstellen.";

pub const VICTRON_WALLBOX_UNTOUCHED_TEXT: &str = "DVhub kann die Victron-Wallbox mit diesem Wechselrichter nicht steuern und hat sie nicht angesprochen. Bitte direkt an der Wallbox prüfen und umstellen.";

/// `unsupportedProfileIds()`: mitgelieferte Profile, mit denen sie nicht steuerbar ist; `None` = Liste fehlt, ist
/// kaputt oder leer.
pub fn unsupported_profile_ids(profile_dir: &Path) -> Option<BTreeSet<String>> {
    let files: Vec<String> = std::fs::read_to_string(profile_dir.join(".shipped-hashes.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("profiles").and_then(Value::as_object).map(|m| m.keys().filter(|f| f.ends_with(".json")).cloned().collect()))
        .unwrap_or_default();
    if files.is_empty() {
        return None;
    }
    let mut ids = BTreeSet::new();
    for f in files {
        if f == "victron.json" {
            continue;
        }
        // Nicht lesbar: im Zweifel gesperrt.
        let v = std::fs::read_to_string(profile_dir.join(&f))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|p| p.get("victron").cloned());
        let transport_mqtt = v.as_ref().and_then(|v| v.get("transport")).and_then(Value::as_str) == Some("mqtt");
        let schema_dvhub = v.as_ref().and_then(|v| v.pointer("/mqtt/schema")).and_then(Value::as_str) == Some("dvhub");
        if !transport_mqtt || schema_dvhub {
            ids.insert(f[..f.len() - 5].to_string());
        }
    }
    Some(ids)
}

/// `victronWallboxBlocked(cfg, unsupported)`.
pub fn victron_wallbox_blocked(cfg: &Value, unsupported: Option<&BTreeSet<String>>) -> bool {
    let id = match cfg.get("manufacturer") {
        None | Some(Value::Null) => String::new(),
        Some(v) => dvhub_config::js::trim(&dvhub_config::js::to_js_string(Some(v))).to_lowercase(),
    };
    if id.is_empty() || id == "victron" {
        return false;
    }
    unsupported.is_none_or(|u| u.contains(&id))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nur_victron_und_kein_hersteller_frei() {
        let dir = std::env::temp_dir().join(format!("p08-vh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".shipped-hashes.json"),
            r#"{"profiles":{"victron.json":"x","sma.json":"y","bridge.json":"z","dv.json":"w","README.md":"q"}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("bridge.json"), r#"{"victron":{"transport":"mqtt"}}"#).unwrap();
        std::fs::write(dir.join("dv.json"), r#"{"victron":{"transport":"mqtt","mqtt":{"schema":"dvhub"}}}"#).unwrap();
        // sma.json fehlt → gesperrt
        let u = unsupported_profile_ids(&dir).unwrap();
        assert_eq!(u.iter().cloned().collect::<Vec<_>>(), vec!["dv".to_string(), "sma".to_string()]);
        assert!(!victron_wallbox_blocked(&json!({}), Some(&u)));
        assert!(!victron_wallbox_blocked(&json!({"manufacturer": " Victron "}), Some(&u)));
        assert!(victron_wallbox_blocked(&json!({"manufacturer": "SMA"}), Some(&u)));
        assert!(!victron_wallbox_blocked(&json!({"manufacturer": "bridge"}), Some(&u)));
        assert!(victron_wallbox_blocked(&json!({"manufacturer": "bridge"}), None));
        assert!(unsupported_profile_ids(&dir.join("fehlt")).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

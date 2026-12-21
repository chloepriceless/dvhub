//! Mit welchem Herstellerprofil lässt sich die Victron-Wallbox steuern? `services/wallbox/victron-host.js` @84694cce
//! (Abweichung P04-10 entfällt damit).
//!
//! DVhub spricht sie über das GX an (`victron.host`). Frei sind Victron, kein Hersteller, eigene Profile und
//! mitgelieferte MQTT-Profile im Venus-Schema (`bridge-mqtt`). Gesperrt sind die übrigen mitgelieferten Profile, auch
//! `dvhub-mqtt` (Schema „dvhub“). Mitgeliefert ist, was in `hersteller/.shipped-hashes.json` steht.

use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

/// Node `VICTRON_WALLBOX_BLOCKED_TEXT`.
pub const VICTRON_WALLBOX_BLOCKED_TEXT: &str = "Die Victron-Wallbox lässt sich mit diesem Wechselrichter nicht steuern – dafür muss als Hersteller Victron eingestellt sein. DVhub gibt ihr nichts vor, auch keine Leistungsgrenze. Die letzte Vorgabe kann dort noch gelten: Die Box lädt dann vielleicht weiter oder bleibt gedrosselt oder gestoppt. Bitte direkt an der Wallbox prüfen und umstellen.";

/// Node `VICTRON_WALLBOX_UNTOUCHED_TEXT`.
pub const VICTRON_WALLBOX_UNTOUCHED_TEXT: &str = "DVhub kann die Victron-Wallbox mit diesem Wechselrichter nicht steuern und hat sie nicht angesprochen. Bitte direkt an der Wallbox prüfen und umstellen.";

/// Node `unsupportedProfileIds()`: mitgelieferte Profile ohne Venus-MQTT; `None` = Liste fehlt, ist kaputt oder leer.
/// Ein nicht lesbares Profil gilt als gesperrt.
pub fn unsupported_profile_ids(profiles_dir: &Path) -> Option<BTreeSet<String>> {
    let list: Value =
        std::fs::read_to_string(profiles_dir.join(".shipped-hashes.json")).ok().and_then(|s| serde_json::from_str(&s).ok())?;
    let files: Vec<String> = list.get("profiles")?.as_object()?.keys().filter(|f| f.ends_with(".json")).cloned().collect();
    if files.is_empty() {
        return None;
    }
    let mut ids = BTreeSet::new();
    for f in files {
        if f == "victron.json" {
            continue;
        }
        let v: Option<Value> = std::fs::read_to_string(profiles_dir.join(&f))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|p| p.get("victron").cloned());
        let venus = v.as_ref().is_some_and(|v| {
            v.get("transport").and_then(Value::as_str) == Some("mqtt")
                && v.get("mqtt").and_then(|m| m.get("schema")).and_then(Value::as_str) != Some("dvhub")
        });
        if !venus {
            ids.insert(f[..f.len() - 5].to_string());
        }
    }
    Some(ids)
}

/// Ist `id` ein mitgeliefertes Profil, mit dem die Victron-Wallbox nicht steuerbar ist? Ohne Liste
/// (`None`) gilt jedes Profil außer `victron` und „kein Hersteller“ als gesperrt (wie Node).
pub fn profile_is_shipped_non_venus(id: &str, unsupported: Option<&BTreeSet<String>>) -> bool {
    let id = id.trim().to_lowercase();
    if id.is_empty() || id == "victron" {
        return false;
    }
    unsupported.is_none_or(|u| u.contains(&id))
}

/// Node `victronWallboxBlocked(cfg, unsupported)`.
pub fn victron_wallbox_blocked(cfg: &Value, unsupported: Option<&BTreeSet<String>>) -> bool {
    let id = match cfg.get("manufacturer") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    profile_is_shipped_non_venus(&id, unsupported)
}

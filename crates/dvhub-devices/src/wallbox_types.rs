//! `services/wallbox/types.js` @84694cce — die eine Liste der Wallbox-Typen.
//!
//! `evcc` = über einen evcc-Ladepunkt; alle anderen sind direkt angebunden.

use dvhub_config::js::trim;
use serde_json::Value;

/// `DIRECT_WALLBOX_TYPES` (Reihenfolge wie Node).
pub const DIRECT_WALLBOX_TYPES: [&str; 23] = [
    "openevse",
    "goe",
    "wattpilot",
    "victron",
    "openwb",
    "eebus",
    "charx",
    "warp",
    "ocpp",
    "keba",
    "heidelberg",
    "bender",
    "salia",
    "peblar",
    "nrgkick",
    "abl",
    "smartwb",
    "nexblue",
    "smartevse",
    "em2go",
    "daheimladen",
    "schneider",
    "phoenix",
];

/// `WALLBOX_TYPES` = `['evcc', ...DIRECT_WALLBOX_TYPES]`.
pub const WALLBOX_TYPES: [&str; 24] = [
    "evcc",
    "openevse",
    "goe",
    "wattpilot",
    "victron",
    "openwb",
    "eebus",
    "charx",
    "warp",
    "ocpp",
    "keba",
    "heidelberg",
    "bender",
    "salia",
    "peblar",
    "nrgkick",
    "abl",
    "smartwb",
    "nexblue",
    "smartevse",
    "em2go",
    "daheimladen",
    "schneider",
    "phoenix",
];

pub fn is_direct(t: &str) -> bool {
    DIRECT_WALLBOX_TYPES.contains(&t)
}

fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for p in path {
        cur = cur.get(*p)?;
    }
    Some(cur)
}

/// `Boolean(x)` für einen Konfig-Wert (JS-Wahrheit).
fn truthy(v: Option<&Value>) -> bool {
    dvhub_config::js::truthy(v)
}

/// `Boolean(String(x || '').trim())`.
fn host_set(v: Option<&Value>) -> bool {
    if !truthy(v) {
        return false;
    }
    !trim(&dvhub_config::js::to_js_string(v)).is_empty()
}

/// `directWallboxConfigured(cfg)`: Ist die gewählte direkte Wallbox eingerichtet (Adresse bzw. GX vorhanden)?
pub fn direct_wallbox_configured(cfg: &Value) -> bool {
    let w = cfg.get("wallbox").cloned().unwrap_or(Value::Null);
    let t = w.get("type").and_then(Value::as_str).unwrap_or("");
    match t {
        "openevse" => truthy(s(&w, &["openevse", "url"])),
        "goe" => truthy(s(&w, &["goe", "url"])),
        "wattpilot" => truthy(s(&w, &["wattpilot", "host"])),
        "victron" => truthy(s(cfg, &["victron", "host"])),
        "openwb" | "phoenix" | "em2go" | "daheimladen" | "schneider" | "smartevse" | "nexblue" | "smartwb" | "abl" | "nrgkick"
        | "peblar" | "salia" | "bender" | "heidelberg" | "keba" | "charx" | "warp" => host_set(s(&w, &[t, "host"])),
        "ocpp" => s(cfg, &["ocpp", "enabled"]) == Some(&Value::Bool(true)),
        "eebus" => {
            let ski =
                if truthy(s(&w, &["eebus", "ski"])) { dvhub_config::js::to_js_string(s(&w, &["eebus", "ski"])) } else { String::new() };
            let ski = trim(&ski);
            ski.len() == 40 && ski.chars().all(|c| c.is_ascii_hexdigit())
        }
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn eingerichtet_wie_node() {
        assert!(direct_wallbox_configured(&json!({"wallbox": {"type": "goe", "goe": {"url": "http://box"}}})));
        assert!(!direct_wallbox_configured(&json!({"wallbox": {"type": "goe", "goe": {"url": ""}}})));
        assert!(!direct_wallbox_configured(&json!({"wallbox": {"type": "keba", "keba": {"host": "   "}}})));
        assert!(direct_wallbox_configured(&json!({"wallbox": {"type": "keba", "keba": {"host": " 10.0.0.2 "}}})));
        assert!(direct_wallbox_configured(&json!({"wallbox": {"type": "victron"}, "victron": {"host": "gx"}})));
        assert!(direct_wallbox_configured(&json!({"wallbox": {"type": "ocpp"}, "ocpp": {"enabled": true}})));
        assert!(!direct_wallbox_configured(&json!({"wallbox": {"type": "ocpp"}, "ocpp": {"enabled": "true"}})));
        let ski = "0123456789abcdef0123456789ABCDEF01234567";
        assert!(direct_wallbox_configured(&json!({"wallbox": {"type": "eebus", "eebus": {"ski": format!(" {ski} ")}}})));
        assert!(!direct_wallbox_configured(&json!({"wallbox": {"type": "eebus", "eebus": {"ski": &ski[1..]}}})));
        assert!(!direct_wallbox_configured(&json!({"wallbox": {"type": "evcc"}})));
        assert_eq!(WALLBOX_TYPES[1..], DIRECT_WALLBOX_TYPES);
    }
}

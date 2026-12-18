//! Fern-Support-Protokoll (Node `routes-api.js` `trackSupportTunnelWrite`/`logSupportTunnelWrite`,
//! `services/support-tunnel-policy.js` @84694cce) – Besitz `dvhub-api` (Rahmen).
//!
//! Jede schreibende Anfrage über den Support-Tunnel kommt ins Protokoll (`support_tunnel_action`): Route, Feldnamen
//! des Körpers, Query-Schlüssel, geänderte Konfig-Pfade, Ergebnis – nie Werte. Die geänderten Pfade meldet das
//! Speichern über [`record_changed_paths`] an die laufende Anfrage (Node `AsyncLocalStorage`, hier `task_local`).
//! Die Einwilligungs-Liste (Datenspende, Ortsnetz, Fernzugang) gehört inhaltlich zu `dvhub-ops`
//! (`support_tunnel_policy`); bis `dvhub` sie nach `dvhub-core` hebt, steht die Regel hier.

use serde_json::{Map, Value, json};

// Anfrage-Speicher liegt in `dvhub-core` (auch Fach-Routen tragen bei).
pub use dvhub_core::support_audit::{AuditStore, Shared, record_body_keys, record_changed_paths, scope, set_explicit_changes};

// ── services/support-tunnel-policy.js ───────────────────────────────────────────────────────────────────────────

/// Einwilligungen, die nur der Kunde erteilt (Node `SUPPORT_TUNNEL_CONSENTS` ∩ `SUPPORT_TUNNEL_BLOCKED_CONSENTS`).
const CONSENT_ACTIONS: &[&str] = &[
    "datenspende_link",
    "datenspende_settings",
    "datenspende_backfill",
    "ortsnetz_settings",
    "support_tunnel_open",
    "installer_portal_grant",
];
/// Node `supportTunnelKeptConfigRoots()`.
pub const KEPT_CONFIG_ROOTS: &[&str] = &["datenspende", "ortsnetz", "support", "installerPortal"];

/// Node `isSupportTunnelConsentAction(action)`.
pub fn is_consent_action(action: &str) -> bool {
    CONSENT_ACTIONS.contains(&action)
}

/// Node `denySupportConsent(req, res, action)`: über den Tunnel erteilt der Support keine Einwilligung des Kunden.
/// `Some(Antwort)` = abgelehnt (403), `None` = weiter.
pub fn deny_support_consent(ctx: &dvhub_core::Ctx, req: &dvhub_core::http::Request, action: &str) -> Option<dvhub_core::http::Response> {
    if req.extensions().get::<crate::auth::SupportTunnel>().is_none() || !is_consent_action(action) {
        return None;
    }
    crate::server_utils::push_log(
        ctx,
        "support_tunnel_consent_denied",
        json!({ "action": action }),
        Some(&crate::auth::actor_context(req)),
        None,
    );
    Some(crate::server_utils::json(
        http::StatusCode::FORBIDDEN,
        &json!({ "ok": false, "error": "support_tunnel_consent_denied", "detail": "Diese Einwilligung erteilt der Kunde selbst, nicht über den Fern-Support. Ausschalten geht." }),
    ))
}

/// Node `isSupportTunnelKeptMigrationFile(rel)`.
pub fn is_kept_migration_file(rel: &str) -> bool {
    rel == "data/datenspende.json" || rel.starts_with("data/support/")
}

/// Node `isSupportTunnelWrite(method, pathname)`.
pub fn is_support_tunnel_write(method: &str, path: &str) -> bool {
    let m = method.to_ascii_uppercase();
    if m == "GET" || m == "HEAD" || m == "OPTIONS" {
        return false;
    }
    (path.starts_with("/api/") || path == "/eosdash" || path.starts_with("/eosdash/")) && path != "/api/log"
}

/// Node `bodyKeyNames(keys)`.
pub fn body_key_names(keys: Option<&[String]>) -> Vec<String> {
    keys.unwrap_or_default().iter().take(40).map(|k| dvhub_config::js::utf16_prefix(k, 64)).collect()
}

fn starts_with_path(p: &str, prefix: &str) -> bool {
    p == prefix || p.strip_prefix(prefix).is_some_and(|r| r.starts_with('.')) || prefix.strip_prefix(p).is_some_and(|r| r.starts_with('.'))
}

/// Node `supportTunnelActionKind(pathname, { changedPaths, migrate })`.
pub fn action_kind(path: &str, changed: &[String], migrate: bool) -> Option<&'static str> {
    const TOKEN_ROUTES: [&str; 4] = ["/api/admin/token/rotate", "/api/admin/token/revoke", "/api/setup/complete", "/api/input/push-key"];
    const PAIRING_PREFIXES: [&str; 6] = [
        "/api/mobile-link/pair/",
        "/api/mobile-link/devices/update",
        "/api/eebus/trust",
        "/api/eebus/pairing",
        "/api/installer/client/pair",
        "/api/installer/confirm",
    ];
    const SECURITY_CONFIG: [&str; 11] = [
        "security",
        "allowedHosts",
        "corsAllowedOrigins",
        "trustProxy",
        "trustedProxyIps",
        "vpn",
        "eebus.trusted",
        "mqtt.brokerUrl",
        "victron.mqtt.broker",
        "victron.mqttCrossCheck.broker",
        "forecast.weather.mqtt.brokerUrl",
    ];
    const PAIRING_CONFIG: [&str; 2] = ["mobileLink", "eebus.trusted"];
    if TOKEN_ROUTES.contains(&path) || changed.iter().any(|x| starts_with_path(x, "apiToken")) {
        return Some("token");
    }
    if path == "/api/mobile-link/settings" || PAIRING_PREFIXES.iter().any(|x| path.starts_with(x)) {
        return Some("kopplung");
    }
    if migrate || path == "/api/config/export" || path.starts_with("/api/vpn/") {
        return Some("sicherheit");
    }
    if changed.iter().any(|x| SECURITY_CONFIG.iter().any(|s| starts_with_path(x, s))) {
        return Some("sicherheit");
    }
    if changed.iter().any(|x| PAIRING_CONFIG.iter().any(|s| starts_with_path(x, s))) {
        return Some("kopplung");
    }
    None
}

/// Node `SUPPORT_TUNNEL_KIND_LABELS`.
pub fn kind_label(kind: &str) -> &str {
    match kind {
        "token" => "API-Token oder Zugangsschlüssel",
        "kopplung" => "Kopplung",
        "sicherheit" => "Sicherheitseinstellung",
        other => other,
    }
}

/// Node `logSupportTunnelWrite(req, url, status)` – liefert `(entry, ok, kind)`.
pub fn build_entry(
    method: &str,
    path: &str,
    query_keys: &[String],
    status: u16,
    store: &AuditStore,
) -> (Value, bool, Option<&'static str>) {
    let changed: Option<Vec<String>> = match &store.explicit {
        Some(e) => Some(e.iter().take(200).cloned().collect()),
        None if !store.changed.is_empty() => {
            let mut seen = std::collections::HashSet::new();
            Some(store.changed.iter().filter(|p| seen.insert((*p).clone())).take(200).cloned().collect())
        }
        None => None,
    };
    let ok = (200..400).contains(&status) || changed.as_ref().is_some_and(|c| !c.is_empty());
    let kind = if ok { action_kind(path, changed.as_deref().unwrap_or_default(), store.migrate) } else { None };
    let mut q: Vec<String> = Vec::new();
    for k in query_keys {
        if !q.contains(k) {
            q.push(k.clone());
        }
    }
    let q: Vec<String> = q.into_iter().take(20).map(|k| dvhub_config::js::utf16_prefix(&k, 64)).collect();
    let mut m = Map::new();
    m.insert("via".into(), "Fern-Support".into());
    m.insert("method".into(), method.to_ascii_uppercase().into());
    m.insert("route".into(), path.into());
    m.insert("status".into(), status.into());
    m.insert("keys".into(), json!(body_key_names(store.body_keys.as_deref())));
    if !q.is_empty() {
        m.insert("query".into(), json!(q));
    }
    if let Some(c) = &changed {
        m.insert("changedPaths".into(), json!(c));
    }
    if let Some(k) = kind {
        m.insert("kind".into(), k.into());
        m.insert("label".into(), kind_label(k).into());
    }
    (Value::Object(m), ok, kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regeln_wie_node() {
        assert!(is_support_tunnel_write("post", "/api/config"));
        assert!(!is_support_tunnel_write("POST", "/api/log"));
        assert!(is_support_tunnel_write("DELETE", "/eosdash/x"));
        assert!(!is_support_tunnel_write("GET", "/api/config"));
        assert_eq!(action_kind("/api/config", &["apiToken".into()], false), Some("token"));
        assert_eq!(action_kind("/api/config", &["security.lanCidrs".into()], false), Some("sicherheit"));
        assert_eq!(action_kind("/api/config", &["eebus".into()], false), Some("sicherheit"), "Elternpfad zählt");
        assert_eq!(action_kind("/api/config", &["mobileLink.relayUrl".into()], false), Some("kopplung"));
        assert_eq!(action_kind("/api/config", &["schedule.rules".into()], true), Some("sicherheit"));
        assert_eq!(action_kind("/api/config", &["schedule.rules".into()], false), None);
        assert!(is_consent_action("support_tunnel_open") && !is_consent_action("support_tunnel_close"));
    }

    #[test]
    fn eintrag_ohne_werte() {
        let st = AuditStore {
            changed: vec!["a.b".into(), "a.b".into(), "trustProxy".into()],
            body_keys: Some(vec!["x".into()]),
            ..AuditStore::default()
        };
        let (e, ok, kind) = build_entry("post", "/api/eebus/x", &["q".into(), "q".into()], 500, &st);
        assert!(ok, "Änderung zählt trotz 500");
        assert_eq!(kind, Some("sicherheit"));
        assert_eq!(
            e,
            json!({"via":"Fern-Support","method":"POST","route":"/api/eebus/x","status":500,"keys":["x"],"query":["q"],"changedPaths":["a.b","trustProxy"],"kind":"sicherheit","label":"Sicherheitseinstellung"})
        );
        let (e, ok, _) = build_entry("POST", "/api/x", &[], 403, &AuditStore::default());
        assert!(!ok);
        assert_eq!(e, json!({"via":"Fern-Support","method":"POST","route":"/api/x","status":403,"keys":[]}));
    }
}

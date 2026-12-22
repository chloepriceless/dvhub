//! Fern-Support-Protokoll, Anfrage-Speicher (Node `routes-api.js` `trackSupportTunnelWrite`, `AsyncLocalStorage`):
//! was eine Anfrage über den Support-Tunnel ändert – Feldnamen des Körpers, geänderte Konfig-Pfade, nie Werte.
//! Liegt in `dvhub-core`, damit auch Fach-Routen beitragen; den Rahmen (Eintrag bauen,
//! Einwilligungen) hält `dvhub-api` in `dvhub_api::support_audit`. Außerhalb einer Tunnel-Anfrage ist alles wirkungslos.

use serde_json::Value;
use std::sync::{Arc, Mutex};

/// Was eine Tunnel-Anfrage geändert hat.
#[derive(Debug, Default, Clone)]
pub struct AuditStore {
    /// Gesammelte Pfade jedes Speicherns während der Anfrage (Node `store.changedPaths`, höchstens 400).
    pub changed: Vec<String>,
    /// Ausdrücklich gesetzte Liste (Node `req.dvhubAuditChanges`, POST `/api/config`).
    pub explicit: Option<Vec<String>>,
    /// Node `req.dvhubAuditMigrate`.
    pub migrate: bool,
    /// Schlüssel des JSON-Körpers (Node `req.dvhubBodyKeys`).
    pub body_keys: Option<Vec<String>>,
}

pub type Shared = Arc<Mutex<AuditStore>>;

tokio::task_local! {
    static AUDIT: Shared;
}

fn with_store(f: impl FnOnce(&mut AuditStore)) {
    let _ = AUDIT.try_with(|s| f(&mut s.lock().unwrap_or_else(std::sync::PoisonError::into_inner)));
}

/// Das Speichern meldet seine Pfade (außerhalb einer Tunnel-Anfrage wirkungslos).
pub fn record_changed_paths(paths: &[String]) {
    with_store(|s| {
        for p in paths {
            if s.changed.len() < 400 {
                s.changed.push(p.clone());
            }
        }
    });
}

/// POST `/api/config`: die Liste des Speicherns als Ganzes (+ Umzug).
pub fn set_explicit_changes(paths: Vec<String>, migrate: bool) {
    with_store(|s| {
        s.explicit = Some(paths);
        if migrate {
            s.migrate = true;
        }
    });
}

/// `readJsonBody` merkt sich die Schlüssel (höchstens 40). Jede Route, die einen JSON-Körper liest, ruft das.
pub fn record_body_keys(body: &Value) {
    if let Value::Object(m) = body {
        let keys: Vec<String> = m.keys().take(40).cloned().collect();
        with_store(|s| s.body_keys = Some(keys));
    }
}

/// Die Anfrage mit eigenem Speicher ausführen.
pub async fn scope<F: std::future::Future>(store: Shared, f: F) -> F::Output {
    AUDIT.scope(store, f).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nur_in_der_anfrage() {
        record_body_keys(&serde_json::json!({"a": 1}));
        let s: Shared = Arc::default();
        scope(s.clone(), async {
            record_body_keys(&serde_json::json!({"x": 1, "y": 2}));
            record_changed_paths(&["schedule.timezone".to_string()]);
        })
        .await;
        let st = s.lock().expect("lock").clone();
        assert_eq!(st.body_keys, Some(vec!["x".to_string(), "y".to_string()]));
        assert_eq!(st.changed, vec!["schedule.timezone".to_string()]);
    }
}

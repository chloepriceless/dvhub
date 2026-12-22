//! Lizenzschlüssel aus der Umgebung (`DVHUB_LICENSE_KEY`), z. B. vom Kundenportal des EnergyLink (Christin, 14.12.2026).
//!
//! Jeder Wert wird genau einmal übernommen; `license_env.json` im Datenordner merkt sich dessen Prüfsumme (nie den
//! Schlüssel). Danach gilt, was in der Oberfläche geändert oder entfernt wird, bis das Portal einen anderen Schlüssel
//! übergibt. Ohne Netz geht es später weiter. Ein abgelehnter Schlüssel verdrängt keine gültige Lizenz.

use crate::license::{LicenseService, fingerprint, normalize_key};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub const ENV: &str = "DVHUB_LICENSE_KEY";
const RETRY_FIRST: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(15 * 60);
const RETRY_REJECTED: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Step {
    /// Übernommen oder schon früher übernommen.
    Done,
    /// Lizenzserver nicht erreichbar oder Anfrage überholt: bald noch einmal.
    Retry,
    /// Schlüssel abgelehnt, die bisherige gültige Lizenz bleibt: in einigen Stunden noch einmal.
    Rejected,
}

fn marker(svc: &LicenseService) -> PathBuf {
    svc.data_dir().join("license_env.json")
}

fn hash(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

fn mark(svc: &LicenseService, key: &str) {
    let path = marker(svc);
    let tmp = path.with_extension("json.tmp");
    let text = format!("{}\n", json!({ "applied_sha256": hash(key) }));
    if let Err(e) = dvhub_core::disk::blocking(|| std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &path))) {
        svc.log_event("license_env_marker_failed", json!({ "error": e.to_string() }));
    }
}

/// Ein Versuch, den Schlüssel zu übernehmen.
pub async fn apply(svc: &Arc<LicenseService>, raw: &str) -> Step {
    let key = normalize_key(raw);
    if key.is_empty() {
        return Step::Done;
    }
    let seen = std::fs::read_to_string(marker(svc)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    if seen.as_ref().and_then(|v| v["applied_sha256"].as_str()) == Some(hash(&key).as_str()) {
        return Step::Done;
    }
    if !svc.has_key(&key) {
        let r = svc.activate_license(&key).await;
        if !svc.has_key(&key) {
            let rejected = r["error"] == "key_rejected";
            svc.log_event("license_env_not_applied", json!({ "error": r["error"], "key_fingerprint": fingerprint(&key) }));
            return if rejected { Step::Rejected } else { Step::Retry };
        }
    }
    // Erst wenn die Lizenz sicher auf der Platte steht, gilt der Schlüssel als übernommen.
    if let Err(e) = svc.save() {
        svc.log_event("license_env_not_applied", json!({ "error": e.to_string(), "key_fingerprint": fingerprint(&key) }));
        return Step::Retry;
    }
    mark(svc, &key);
    svc.log_event("license_env_applied", json!({ "key_fingerprint": fingerprint(&key) }));
    Step::Done
}

pub(crate) async fn run(svc: &Arc<LicenseService>, raw: &str) {
    let mut wait = RETRY_FIRST;
    loop {
        match apply(svc, raw).await {
            Step::Done => return,
            Step::Rejected => tokio::time::sleep(RETRY_REJECTED).await,
            Step::Retry => {
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(RETRY_MAX);
            }
        }
    }
}

//! `services/installer-portal-client.js` @84694cce – der HTTP-Client der Anlage zum externen Installateur-Portal
//! (NAT-Modell): Kopplungscode bestätigen (`POST /api/pair/claim`), freigeben (`POST /api/pair/release`), Aufträge
//! und Fehler abrufen (`POST /api/poll`, `POST /api/command-result`).
//!
//! Verdrahtungspunkte:
//! * **Error-Ack über den `OpsControl`-Port** – der Quittungs-Cursor kommt aus [`crate::ops_control`]
//!   (`ctx.ports.ops_control.get().error_ack_id()`, Node `installerPortalClient.errorAckId()`);
//! * **`storageErrorCode` aus [`crate::relay_sidecar`]** – scheitert ein Speichern, trägt die Antwort den stabilen
//!   Speichercode (`ENOSPC` → `disk_full`) im `detail` ([`storage_error_code_for`]).

use dvhub_core::Ctx;
use serde_json::Value;
use std::time::Duration;

/// Timeout einer Portal-Anfrage.
const PORTAL_TIMEOUT: Duration = Duration::from_secs(15);

/// Node `PAIRING_CODE_RE` (`/^\d{6}$/`).
pub fn is_pairing_code(s: &str) -> bool {
    s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit())
}

/// Erlaubte Portal-URL wie Node `isAllowedPortalUrl`: `https` überall, `http` nur zu Loopback und Heimnetz.
/// `Some(origin)` = erlaubt; `None` → `portal_url_not_allowed`.
pub fn portal_origin(portal_url: &str) -> Option<String> {
    let u = reqwest::Url::parse(portal_url.trim()).ok()?;
    // Node `isAllowedPortalUrl`: https überall, http nur zur Box selbst oder ins Heimnetz (SSRF-Bremse).
    let host = u.host_str()?.trim();
    if host.is_empty() {
        return None;
    }
    match u.scheme() {
        "https" => {}
        "http" if dvhub_core::host_address::is_private_or_loopback_host(host) => {}
        _ => return None,
    }
    Some(u.origin().ascii_serialization().to_string())
}

/// Antwort eines Aufrufs (Node `{ status, json }`).
pub use crate::installer_poller::Reply;

/// HTTP-Client zum externen Portal. Wie Node `http.request`: kein Proxy (das Geräte-Token bleibt in der Anlage), keine
/// Weiterleitungen, 15 s Zeitgrenze.
#[derive(Clone)]
pub struct PortalClient {
    http: reqwest::Client,
}

impl Default for PortalClient {
    fn default() -> Self {
        Self::new()
    }
}

impl PortalClient {
    pub fn new() -> Self {
        Self { http: reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap_or_default() }
    }

    /// Node `request(url, { method, headers, body })`: JSON hin, JSON (oder `null`) zurück; `Err` = Netz/Zeitüberschreitung
    /// (Node: der Fehlertext des Aufrufs, hier `timeout` bzw. `fetch_failed`).
    pub async fn request(
        &self,
        method: reqwest::Method,
        url: &str,
        headers: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Reply, String> {
        let mut rb = self.http.request(method, url).timeout(PORTAL_TIMEOUT).header("content-type", "application/json");
        for (k, v) in headers {
            rb = rb.header(*k, v.as_str());
        }
        if let Some(b) = body {
            rb = rb.body(dvhub_core::http::json_text(b));
        }
        let resp = rb.send().await.map_err(|e| if e.is_timeout() { "timeout".to_string() } else { "fetch_failed".to_string() })?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|_| "fetch_failed".to_string())?;
        Ok(Reply { status, json: serde_json::from_slice::<Value>(&bytes).ok() })
    }
}

/// Node `installerPortalClient.errorAckId()`: Quittungs-Cursor der vom Portal quittierten Fehler-Meldungen –
/// Quelle ist der `OpsControl`-Port, nicht das Sidecar.
pub fn error_ack_id(ctx: &Ctx) -> Option<String> {
    ctx.ports.ops_control.get().error_ack_id()
}

/// Fehlertext → stabiler Speichercode wie Node `storageErrorCode(err)` aus `services/relay-sidecar.js`
/// (`ENOSPC` → `disk_full` …). Der Text enthält den Fehlernamen (Node `err.code` in der Meldung).
pub fn storage_error_code_for(msg: &str) -> &'static str {
    for name in ["ENOSPC", "EDQUOT", "EROFS", "EACCES", "EPERM", "EIO"] {
        if msg.contains(name) {
            return crate::relay_sidecar::storage_error_code_name(Some(name));
        }
    }
    "unknown"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_und_urls_wie_node() {
        assert!(is_pairing_code("123456"));
        assert!(!is_pairing_code("12ab45"));
        assert!(!is_pairing_code("12345"));
        assert!(portal_origin("http://127.0.0.1:8099/portal").is_some(), "Loopback ist beim Kunden-Portal erlaubt");
        assert!(portal_origin("https://portal.dvhub.de/x").is_some());
        assert!(portal_origin("notaurl").is_none());
        assert!(portal_origin("ftp://x/").is_none());
        assert!(portal_origin("http://192.168.1.5:8080/").is_some(), "http ins Heimnetz erlaubt");
        assert!(portal_origin("http://8.8.8.8/").is_none(), "http ins Internet nie (Node isAllowedPortalUrl)");
        assert!(portal_origin("http://portal.example.com/").is_none());
        assert_eq!(storage_error_code_for("ENOSPC: no space left on device"), "disk_full");
        assert_eq!(storage_error_code_for("irgendwas"), "unknown");
    }
}

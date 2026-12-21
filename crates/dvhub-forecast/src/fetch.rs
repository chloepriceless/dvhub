//! Ausgehende HTTP-Abrufe der Preis-Module als austauschbarer Baustein (Node: `fetchImpl`/`outboundFetch`).
//!
//! Die Node-Dienste bekommen ihr `fetch` per Abhängigkeit; die Tests hängen dort nachgebaute Antworten ein. Rust
//! macht es genauso: [`Fetch`] ist ein Trait, im Betrieb [`OutboundFetch`] über `ctx.http.internet` (Namensprüfung
//! beim Verbinden, je Abruf genau eine Antwort – `dvhub_core::outbound`), in Tests [`ScriptedFetch`] mit aufgezeichneten
//! Antworten (HTTP-Nachweis „H“, BAUPLAN §3.2).
//!
//! Umleitungen wie Node: Wo Node das eingebaute `fetch` nimmt (folgt bis zu 20 Umleitungen), setzt der Aufrufer
//! [`Request::follow`]; [`Redirecting`] folgt dann nach den Regeln von `fetch` (undici), jeder Schritt wieder über die
//! Namensprüfung. Wo Node `outboundFetch` (node:http, folgt nie) oder `redirect: 'manual'` nimmt, bleibt es bei einer
//! Antwort.
//!
//! Der Baustein liegt jetzt in [`dvhub_core::fetch`]; hier nur noch die Umleitungs-Hülle mit den
//! Kopfzeilen-Regeln dieses Pakets.

use async_trait::async_trait;
pub use dvhub_core::fetch::{
    Fetch, FetchError, MAX_BODY_BYTES, MAX_REDIRECTS, OutboundFetch, Recorded, Request, Response, ScriptedFetch, node_error_code,
    node_fetch_message,
};

/// Folgt Umleitungen für [`Request::follow`] wie `fetch` (undici), siehe [`dvhub_core::fetch::follow_redirects`].
/// Beim Ursprungswechsel fallen zusätzlich `X-Authorization` weg (VRM-Token).
pub struct Redirecting<T>(pub T);

#[async_trait]
impl<T: Fetch> Fetch for Redirecting<T> {
    async fn fetch(&self, req: Request) -> Result<Response, FetchError> {
        dvhub_core::fetch::follow_redirects(&self.0, req, &["x-authorization"]).await
    }
}

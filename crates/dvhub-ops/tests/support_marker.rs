//! Fern-Support-Markierung ohne Anmeldung (Koordinator 08.12., sicherheitsrelevant): `dvhub-ops` erkennt Tunnel-Anfragen
//! allein an `dvhub_core::http::SupportTunnel`. Ein (früher nötiger) Anmelde-Haken ändert nichts – auch einer, der
//! „nie Tunnel“ meldet, öffnet `dvhub-ops` nicht.

use dvhub_core::{Ctx, FakeClock, Paths};
use std::sync::Arc;

fn parts(tunnel: bool) -> http::request::Parts {
    let mut r = http::Request::builder().uri("/api/ortsnetz/settings").body(()).expect("req");
    if tunnel {
        r.extensions_mut().insert(dvhub_core::http::SupportTunnel);
    }
    r.into_parts().0
}

#[test]
fn markierung_reicht_ohne_anmeldung() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-marker-{}", std::process::id()));
    let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(FakeClock::new(0)), Paths::for_tests(&dir));
    let p = parts(true);
    assert!(dvhub_ops::web::is_support_tunnel(&p.extensions));
    let r = dvhub_ops::web::deny_support_consent(&ctx, &p, "ortsnetz_settings").expect("abgelehnt");
    assert_eq!(r.status(), http::StatusCode::FORBIDDEN);
    assert!(ctx.events.recent(5).iter().any(|e| e.event == "support_tunnel_consent_denied"));
    // Normaler Listener: keine Ablehnung.
    let p = parts(false);
    assert!(!dvhub_ops::web::is_support_tunnel(&p.extensions));
    assert!(dvhub_ops::web::deny_support_consent(&ctx, &p, "ortsnetz_settings").is_none());
}

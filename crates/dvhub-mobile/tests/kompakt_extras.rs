//! A-P17-6: Kompakt-Status mit Version, `feedInLimit.limitW` und `sources` aus dem laufenden System
//! (Node `buildCompactStatus`: `ctx.feedInLimit.effective()/sources()`, `ctx.getAppVersion().versionLabel`).

use dvhub_core::ports::FeedInLimitHooks;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_mobile::compact_status::{Extras, from_ctx};
use serde_json::{Value, json};
use std::sync::Arc;

struct Arbiter;
impl FeedInLimitHooks for Arbiter {
    fn effective_limit_w(&self) -> Option<f64> {
        Some(4200.0)
    }
    fn limit_sources(&self) -> Value {
        json!({ "dv": 4200, "eebus": 6000 })
    }
}

#[test]
fn kompakt_status_traegt_einspeisegrenze_und_version() {
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config("/x/config.json"),
        Arc::new(FakeClock::new(1_796_740_632_000)),
        Paths::for_tests("/x/kompakt"),
    );
    let leer = from_ctx(&ctx, &Extras::from_ctx(&ctx));
    assert_eq!(leer["controls"]["feedInLimit"]["limitW"], Value::Null);
    assert_eq!(leer["controls"]["feedInLimit"]["sources"], json!({}));
    ctx.ports.feed_in_limit.install(Arc::new(Arbiter));
    let s = from_ctx(&ctx, &Extras::from_ctx(&ctx));
    assert_eq!(s["controls"]["feedInLimit"]["limitW"], json!(4200));
    assert_eq!(s["controls"]["feedInLimit"]["sources"], json!({ "dv": 4200, "eebus": 6000 }));
    let want = dvhub_core::app_version::app_version(&ctx.paths.public_dir).get("versionLabel").and_then(Value::as_str).map(str::to_string);
    assert_eq!(s["version"], want.map_or(Value::Null, Value::String));
}

/// Der offene Support-Tunnel kommt vom Dienst, nicht aus einer Zustandsscheibe (Node `liteStatus().open`).
#[test]
fn offener_support_tunnel_steht_im_kompakt_status() {
    struct Tunnel;
    impl dvhub_mobile::app_services::AppServices for Tunnel {
        fn support_tunnel_open(&self) -> bool {
            true
        }
    }
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config("/x/config.json"),
        Arc::new(FakeClock::new(1_796_740_632_000)),
        Paths::for_tests("/x/kompakt-tunnel"),
    );
    assert_eq!(from_ctx(&ctx, &Extras::from_ctx(&ctx))["supportTunnelOpen"], false);
    dvhub_mobile::app_services::set_app_services(Some(Arc::new(Tunnel)));
    let s = from_ctx(&ctx, &Extras::from_ctx(&ctx));
    dvhub_mobile::app_services::set_app_services(None);
    assert_eq!(s["supportTunnelOpen"], true);
}

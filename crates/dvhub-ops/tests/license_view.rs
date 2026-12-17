//! `dvhub_ops::license::view()` (in serve `ctx.license`) reicht alle Lizenz-Sichten an den Dienst weiter
//! (Koordinator 08.12.): 403-Körper mit Grund, Bindungshinweis, EOS-Nachweis, Anlagen-Tagesjob, Pro-Wechsel-Rückrufe –
//! auch solche, die vor dem Dienststart angemeldet wurden.

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::license::{LicenseHttp, LicenseOptions, LicenseService, TransportError};
use dvhub_ops::notifications::{OutPost, Poster};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

struct NoHttp;
#[async_trait]
impl LicenseHttp for NoHttp {
    async fn post(&self, _u: &str, _c: &str, _b: String, _n: bool) -> Result<(u16, String), TransportError> {
        Err(TransportError { message: "aus".into(), retryable: false })
    }
}
struct NoPost;
#[async_trait]
impl Poster for NoPost {
    async fn post(&self, _p: OutPost) -> Result<(u16, String), String> {
        Err("nein".into())
    }
}

#[tokio::test]
async fn sicht_reicht_alles_weiter() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-licview-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config(dir.join("config.json")),
        Arc::new(FakeClock::new(1_796_724_000_000)),
        Paths::for_tests(&dir),
    );
    let v = dvhub_ops::license::view();
    // Vor dem Dienst: Vorgaben, Rückruf geparkt.
    assert_eq!(v.pro_denied_body("eos-optimizer"), Some(json!({ "error": "pro_required", "feature": "eos-optimizer" })));
    assert_eq!(v.binding_notice(), Value::Null);
    assert_eq!(v.update_plant_exceeds(1.0), Value::Null);
    v.on_pro_active_change(Arc::new(|_| {}));
    let opts = LicenseOptions {
        account_public_key: None,
        activation_proxy_url: "https://proxy.test/x".into(),
        keygen_base: "https://license.test".into(),
        retry_delay: Duration::ZERO,
        base_dir: dir.clone(),
    };
    let svc = LicenseService::new(ctx.clone(), Arc::new(NoHttp), Arc::new(NoPost), opts);
    let before = svc.listener_count_for_test();
    dvhub_ops::license::install_global(svc.clone());
    assert_eq!(svc.listener_count_for_test(), before + 1, "geparkter Rückruf übergeben");
    v.on_pro_active_change(Arc::new(|_| {}));
    assert_eq!(svc.listener_count_for_test(), before + 2, "danach direkt");
    // Bindung blockiert → Grund im 403-Körper wie der Dienst.
    svc.set_field_for_test("status", json!("active"));
    svc.set_field_for_test("bind_block", json!("bound_to_other_box"));
    let body = v.pro_denied_body("eos-optimizer").expect("gesperrt");
    assert_eq!(Some(body.clone()), svc.pro_denied_body("eos-optimizer"));
    assert!(body.get("reason").is_some(), "Grund fehlt: {body}");
    assert_eq!(v.binding_notice(), svc.get_binding_notice());
    assert_eq!(v.remote_proof(), svc.get_remote_proof());
    assert_ne!(v.update_plant_exceeds(1000.0), Value::Null);
    let _ = std::fs::remove_dir_all(&dir);
}

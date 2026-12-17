//! `vrm-site.js` @ 84694cce gegen Rust mit Fake-fetch: Einordnung, vorübergehende Fehler, Auflösung samt Cache.

use async_trait::async_trait;
use dvhub_read::vrm_site::*;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

fn vectors() -> Value {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/vrm_site.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    d
}

struct Fake {
    replies: Mutex<Vec<Value>>,
    log: Mutex<Vec<Value>>,
}

#[async_trait]
impl VrmFetch for Fake {
    async fn get(&self, url: &str, token: &str) -> Result<FetchReply, String> {
        self.log.lock().expect("l").push(json!({ "url": url, "accept": "application/json", "auth": format!("Token {token}") }));
        let mut r = self.replies.lock().expect("r");
        if r.is_empty() {
            return Err("ENOTFOUND".into());
        }
        let x = r.remove(0);
        match x["throw"].as_str() {
            Some("TimeoutError") => return Err("ETIMEDOUT".into()),
            Some(code) => return Err(code.into()),
            None => {}
        }
        let body = match x.get("raw") {
            Some(Value::String(s)) => serde_json::from_str(s).ok(),
            _ => Some(x["body"].clone()),
        };
        Ok(FetchReply { status: x["status"].as_u64().expect("status") as u16, body })
    }
}

#[test]
fn einordnung_wie_node() {
    let d = vectors();
    assert_eq!(d["apiBase"], VRM_API_BASE);
    for c in d["classify"].as_array().expect("c") {
        let r = (!c["ref"].is_null()).then_some(&c["ref"]);
        let (k, v) = classify_vrm_installation_ref(r);
        assert_eq!(json!({ "kind": k.as_str(), "value": v }), c["out"], "{}", c["ref"]);
    }
    for c in d["transient"].as_array().expect("t") {
        let e = &c["err"];
        let x = VrmSiteResolveError {
            message: String::new(),
            code: match e["code"].as_str() {
                Some("network") => "network",
                Some("auth") => "auth",
                _ => "",
            },
            status: e["status"].as_u64().or_else(|| e["status"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0) as u16,
        };
        assert_eq!(Value::Bool(is_transient_vrm_error(&x)), c["out"], "{e}");
    }
}

#[tokio::test]
async fn aufloesung_wie_node() {
    let d = vectors();
    let mut bad = Vec::new();
    for sc in d["scenarios"].as_array().expect("s") {
        let f = Fake { replies: Mutex::new(sc["replies"].as_array().cloned().unwrap_or_default()), log: Mutex::default() };
        let cache = VrmSiteCache::default();
        let clock = Arc::new(AtomicI64::new(1_765_000_000_000));
        for r in sc["results"].as_array().expect("r") {
            let call = &r["call"];
            clock.fetch_add(call["advance"].as_i64().unwrap_or(0), Ordering::SeqCst);
            let c2 = clock.clone();
            let now = move || c2.load(Ordering::SeqCst);
            let raw = (!call["ref"].is_null()).then_some(&call["ref"]);
            let got = resolve_vrm_site_id(raw, call["token"].as_str().unwrap_or(""), &f, &cache, &now, CACHE_TTL_MS).await;
            let got = match got {
                Ok(s) => json!({ "siteId": s }),
                Err(e) => json!({ "error": { "message": e.message, "code": e.code, "status": e.status } }),
            };
            let want = if r.get("siteId").is_some() { json!({ "siteId": r["siteId"] }) } else { json!({ "error": r["error"] }) };
            let req = Value::Array(std::mem::take(&mut *f.log.lock().expect("l")));
            if got != want || req != r["requests"] {
                bad.push(format!("{} {}:\n  node {want} {}\n  rust {got} {req}", sc["id"], call, r["requests"]));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Port `VrmSiteResolver`: Site-ID direkt, Portal-ID über die Anfragen, Fehler mit Node-Kennung; zweiter Aufruf aus
/// dem Zwischenspeicher (keine weitere Anfrage).
#[tokio::test]
async fn port_vrm_site_resolver() {
    use dvhub_core::ports::VrmSiteResolver;
    let fake = Arc::new(Fake {
        replies: Mutex::new(vec![
            json!({"status": 200, "body": {"success": true, "user": {"id": 7}}}),
            json!({"status": 200, "body": {"success": true, "records": [{"idSite": 4711, "identifier": "c0619ab1abcd"}]}}),
        ]),
        log: Mutex::default(),
    });
    let port = VrmSitePort::new(fake.clone());
    assert_eq!(port.resolve(&json!(" 123456 "), "").await.as_deref(), Ok("123456"));
    assert_eq!(port.resolve(&json!(null), "t").await.map_err(|e| e.code), Err("missing".to_string()));
    assert_eq!(port.resolve(&json!("c0619ab1abcd"), "").await.map_err(|e| e.code), Err("missing".to_string()), "ohne Token");
    assert_eq!(port.resolve(&json!("c0619ab1abcd"), "tok").await.as_deref(), Ok("4711"));
    assert_eq!(port.resolve(&json!("C0619AB1ABCD"), "tok").await.as_deref(), Ok("4711"), "Zwischenspeicher");
    assert_eq!(fake.log.lock().expect("l").len(), 2, "nur zwei Anfragen");
    let e = port.resolve(&json!("??"), "tok").await.expect_err("ungültig");
    assert_eq!((e.code.as_str(), e.status), ("invalid", 0));
}

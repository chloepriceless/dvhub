//! Lizenz gegen Node 84694cce (`tools/node-vectors/license.mjs` → `testdata/license-vectors.json`): Keygen-Prüfung,
//! kWp-Stufe, appliance-id und 20 Dienst-Szenarien Schritt für Schritt (Ergebnis, `getState`, Pro, Datei-Bytes,
//! ausgehende Anfragen, Protokoll, Pro-Wechsel). Testschlüssel aus festem Seed, nie die Prod-Lizenz; kein Netz.

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::keygen_verify as kv;
use dvhub_ops::license::{DirectNotify, LicenseHttp, LicenseOptions, LicenseService, TransportError};
use dvhub_ops::notifications::{OutPost, Poster};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn vectors() -> Value {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/license-vectors.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("Vektoren")).expect("json")
}

/// Zahlen als f64, damit 24 und 24.0 gleich sind.
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64()),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        x => x.clone(),
    }
}

#[test]
fn keygen_pruefung_wie_node() {
    let d = vectors();
    let mut n = 0;
    for c in d["verifyCases"].as_array().expect("fälle") {
        let name = c["name"].as_str().unwrap_or("");
        let pubk = c["pub"].as_str().unwrap_or("");
        let out = &c["out"];
        if c["kind"] == "signedKey" {
            let key = c["key"].as_str().unwrap_or("");
            let r = kv::verify_signed_key(key, pubk);
            assert_eq!(json!(r.valid), out["valid"], "{name}");
            assert_eq!(r.reason.map_or(Value::Null, Value::from), out.get("reason").cloned().unwrap_or(Value::Null), "{name}");
            assert_eq!(kv::decode_payload(key).unwrap_or(Value::Null), c["payload"], "{name} payload");
        } else {
            let r = kv::verify_machine_file(c["file"].as_str().unwrap_or(""), pubk, c["prefix"].as_str().unwrap_or("machine"));
            assert_eq!(json!(r.valid), out["valid"], "{name}");
            assert_eq!(r.reason.map_or(Value::Null, Value::from), out.get("reason").cloned().unwrap_or(Value::Null), "{name}");
            if r.valid {
                assert_eq!(r.fingerprint, out["fingerprint"], "{name} fingerprint");
                assert_eq!(r.expiry, out["expiry"], "{name} expiry");
                assert_eq!(r.license_id, out["licenseId"], "{name} licenseId");
                assert_eq!(norm(&r.max_kwp.map_or(Value::Null, |x| json!(x))), norm(&out["maxKwp"]), "{name} maxKwp");
                assert_eq!(r.kind.map_or(Value::Null, Value::from), out["kind"], "{name} kind");
                assert_eq!(r.dataset, out["dataset"], "{name} dataset");
            }
        }
        n += 1;
    }
    assert!(n >= 25, "{n}");
    for c in d["kwpCases"].as_array().expect("kwp") {
        let (s, m) = (c["systemKwp"].as_f64().unwrap_or(f64::NAN), c["maxKwp"].as_f64().unwrap_or(f64::NAN));
        assert_eq!(dvhub_ops::kwp_tier::clean_kwp(s), c["clean"].as_f64().unwrap_or(f64::NAN), "{c}");
        assert_eq!(json!(dvhub_ops::kwp_tier::fits_licensed_kwp(s, m)), c["fits"], "{c}");
    }
    for c in d["applianceCases"].as_array().expect("aid") {
        let dir = tmp("aid");
        std::fs::write(dir.join("appliance-id"), c["raw"].as_str().unwrap_or("")).expect("w");
        assert_eq!(kv::read_appliance_id(&dir).map_or(Value::Null, Value::from), c["out"], "{c}");
    }
}

fn tmp(name: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let i = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("dvhub-p16-lic-{name}-{}-{i}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("tmp");
    d
}

#[derive(Default)]
struct FakeHttp {
    queue: Mutex<VecDeque<Value>>,
    requests: Mutex<Vec<Value>>,
}

#[async_trait]
impl LicenseHttp for FakeHttp {
    async fn post(&self, url: &str, ct: &str, body: String, no_redirect: bool) -> Result<(u16, String), TransportError> {
        self.requests.lock().expect("l").push(json!({
            "url": url, "body": serde_json::from_str::<Value>(&body).expect("körper"), "contentType": ct,
            "redirect": if no_redirect { json!("error") } else { Value::Null },
        }));
        let Some(r) = self.queue.lock().expect("l").pop_front() else {
            return Err(TransportError { message: "fetch failed".into(), retryable: true });
        };
        if r.get("throw").is_some() {
            return Err(TransportError { message: "fetch failed".into(), retryable: true });
        }
        let text = match &r["body"] {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        Ok((r["status"].as_u64().unwrap_or(0) as u16, text))
    }
}

struct NoPost;
#[async_trait]
impl Poster for NoPost {
    async fn post(&self, _p: OutPost) -> Result<(u16, String), String> {
        Err("kein Netz im Test".into())
    }
}

#[derive(Default)]
struct Direct(Mutex<Vec<Value>>);
#[async_trait]
impl DirectNotify for Direct {
    async fn send_direct(&self, event: &str, level: &str, title: &str, body: &str) -> usize {
        self.0.lock().expect("l").push(json!({ "event": event, "level": level, "title": title, "body": body }));
        1
    }
}

fn ctx_for(dir: &std::path::Path, cfg: &Value, now: i64) -> (Ctx, Arc<FakeClock>) {
    let mut l = dvhub_core::empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg.clone();
    let clock = Arc::new(FakeClock::new(now));
    (Ctx::for_tests(l, clock.clone(), Paths::for_tests(dir)), clock)
}

#[tokio::test]
async fn dienst_szenarien_wie_node() {
    let d = vectors();
    let pubk = d["pub"].as_str().expect("pub").to_string();
    let mut checked = 0;
    for sc in d["scenarios"].as_array().expect("szenarien") {
        let name = sc["name"].as_str().unwrap_or("");
        let dir = tmp("sz");
        if let Some(aid) = sc["aid"].as_str() {
            std::fs::write(dir.join("appliance-id"), aid).expect("aid");
        }
        if sc["file"].is_object() {
            std::fs::write(dir.join("license_state.json"), sc["file"].to_string()).expect("datei");
        }
        if let Some(raw) = sc["fileRaw"].as_str() {
            std::fs::write(dir.join("license_state.json"), raw).expect("datei");
        }
        let first_now = sc["steps"][0]["nowMs"].as_i64().expect("now");
        let (ctx, clock) = ctx_for(&dir, &sc["cfg"], first_now);
        let http = Arc::new(FakeHttp::default());
        let opts = LicenseOptions {
            account_public_key: Some(pubk.clone()),
            activation_proxy_url: sc["proxy"].as_str().expect("proxy").into(),
            keygen_base: dvhub_ops::license::KEYGEN_BASE.into(),
            retry_delay: Duration::ZERO,
            base_dir: dir.clone(),
        };
        let svc = LicenseService::new(ctx.clone(), http.clone(), Arc::new(NoPost), opts);
        let direct = Arc::new(Direct::default());
        svc.set_notify_direct(direct.clone());
        let fires = Arc::new(Mutex::new(Vec::<bool>::new()));
        let f2 = fires.clone();
        svc.on_pro_active_change(Arc::new(move |v| f2.lock().expect("l").push(v)));
        for (si, st) in sc["steps"].as_array().expect("schritte").iter().enumerate() {
            let at = format!("{name} / Schritt {si} ({})", st["op"]);
            *http.queue.lock().expect("l") = st["responses"].as_array().cloned().unwrap_or_default().into();
            http.requests.lock().expect("l").clear();
            fires.lock().expect("l").clear();
            let ev_before = ctx.events.recent(10_000).len();
            let result = match st["op"].as_str().unwrap_or("") {
                "load" => {
                    svc.load_state_from_disk();
                    Value::Null
                }
                "activate" => svc.activate_license(st["key"].as_str().unwrap_or("")).await,
                "revalidate" => svc.revalidate_license().await,
                "node_lock" => svc.activate_node_lock(None).await,
                "remove" => svc.remove_license(),
                "plant" => svc.update_plant_exceeds_license(st["w"].as_f64().unwrap_or(f64::NAN)),
                "advance" => {
                    clock.advance(st["ms"].as_i64().unwrap_or(0));
                    Value::Null
                }
                "notice" => svc.get_binding_notice(),
                "cap" => svc.get_cap_kwp().map_or(Value::Null, |x| json!(x)),
                "require_pro" => match svc.pro_denied_body(st["feature"].as_str().unwrap_or("")) {
                    None => json!({ "allowed": true, "status": 200, "body": null }),
                    Some(b) => json!({ "allowed": false, "status": 403, "body": b }),
                },
                _ => Value::Null,
            };
            for _ in 0..5 {
                tokio::task::yield_now().await;
            }
            assert_eq!(clock_now(&ctx), st["nowMs"].as_i64().unwrap_or(0), "{at} Uhr");
            assert_eq!(norm(&result), norm(&st["result"]), "{at} Ergebnis");
            assert_eq!(norm(&svc.get_state()), norm(&st["state"]), "{at} getState");
            assert_eq!(json!(svc.is_pro_active()), st["pro"], "{at} pro");
            assert_eq!(json!(svc.is_support_eligible()), st["support"], "{at} support");
            let file = std::fs::read_to_string(dir.join("license_state.json")).ok().map_or(Value::Null, Value::from);
            assert_eq!(file, st["file"], "{at} license_state.json (Bytes)");
            assert_eq!(Value::Array(http.requests.lock().expect("l").clone()), st["requests"], "{at} Anfragen");
            assert_eq!(json!(fires.lock().expect("l").clone()), st["fires"], "{at} Pro-Wechsel");
            assert_eq!(json!(http.queue.lock().expect("l").len()), st["leftover"], "{at} übrige Antworten");
            let all = ctx.events.recent(10_000);
            let logs: Vec<Value> = all[ev_before..]
                .iter()
                .map(|e| {
                    if e.event == "license_state_load_error" {
                        json!({ "event": e.event })
                    } else {
                        mask_json_error(json!({ "event": e.event, "details": norm(&e.details) }))
                    }
                })
                .collect();
            let want: Vec<Value> = st["logs"]
                .as_array()
                .expect("logs")
                .iter()
                .map(|l| if l["event"] == "license_state_load_error" { json!({ "event": l["event"] }) } else { mask_json_error(norm(l)) })
                .collect();
            assert_eq!(logs, want, "{at} Protokoll");
            checked += 1;
        }
        assert_eq!(Value::Array(direct.0.lock().expect("l").clone()), norm(&sc["direct"]), "{name} Direktmeldungen");
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert!(checked >= 50, "{checked}");
}

/// JSON-Fehlertexte von V8 baut Rust nicht nach (A-P16-4): nur Ereignis und Status vergleichen.
fn mask_json_error(mut l: Value) -> Value {
    if l["event"].as_str().is_some_and(|e| e.ends_with("_http_error") || e == "license_scope_check_error")
        && let Some(d) = l.get_mut("details").and_then(Value::as_object_mut)
        && d.contains_key("error")
    {
        d.insert("error".into(), json!("<V8-Text>"));
    }
    l
}

fn clock_now(ctx: &Ctx) -> i64 {
    ctx.clock.now_ms()
}

//! Reine Helfer der Auth-Kette gegen Node 84694cce (`testdata/api/auth-vectors.json`, erzeugt mit
//! `tools/node-oracle/auth-vectors.mjs`).

use dvhub_api::auth;
use http::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

fn vectors() -> Value {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/api/auth-vectors.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("auth-vectors.json")).expect("json")
}

fn headers(v: &Value) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (k, x) in v.as_object().into_iter().flatten() {
        h.insert(HeaderName::from_bytes(k.as_bytes()).expect("name"), HeaderValue::from_str(x.as_str().unwrap_or("")).expect("wert"));
    }
    h
}

#[test]
fn helfer_wie_node() {
    let v = vectors();
    assert_eq!(v["ref"], "84694ccea045cdf180c0d5c5947a74c4aa640a43");
    let mut bad = Vec::new();
    let mut n = 0;
    for t in v["trusted"].as_array().expect("trusted") {
        let cfg = &v["cfgs"][t["cfg"].as_u64().expect("cfg") as usize];
        let got = auth::is_trusted_box_host(t["host"].as_str().expect("host"), cfg, t["hostname"].as_str().expect("hn"));
        n += 1;
        if Value::Bool(got) != t["out"] {
            bad.push(format!("isTrustedBoxHost {t}: Rust {got}"));
        }
    }
    for t in v["cidr"].as_array().expect("cidr") {
        let got = auth::ip_matches_cidr(t["ip"].as_str().expect("ip"), t["cidr"].as_str().expect("cidr"));
        n += 1;
        if Value::Bool(got) != t["out"] {
            bad.push(format!("ipMatchesCidr {t}: Rust {got}"));
        }
    }
    for t in v["hextets"].as_array().expect("hextets") {
        let got = auth::ipv6_to_hextets(t["ip"].as_str().expect("ip")).map_or(Value::Null, |h| serde_json::json!(h));
        n += 1;
        if got != t["out"] {
            bad.push(format!("ipv6ToHextets {t}: Rust {got}"));
        }
    }
    for t in v["own"].as_array().expect("own") {
        let got = auth::is_own_origin(t["origin"].as_str().expect("o"), &headers(&t["headers"]));
        n += 1;
        if Value::Bool(got) != t["out"] {
            bad.push(format!("isOwnOrigin {t}: Rust {got}"));
        }
    }
    for t in v["derive"].as_array().expect("derive") {
        let cfg = &v["dcfgs"][t["cfg"].as_u64().expect("cfg") as usize];
        let mut h = HeaderMap::new();
        let xff = t["xff"].as_str().expect("xff");
        if !xff.is_empty() {
            h.insert("x-forwarded-for", HeaderValue::from_str(xff).expect("xff"));
        }
        let remote = t["remote"].as_str().expect("remote");
        let got = auth::derive_client_ip(remote.strip_prefix("::ffff:").unwrap_or(remote), &h, cfg);
        n += 1;
        if Value::String(got.clone()) != t["out"] {
            bad.push(format!("deriveClientIp {t}: Rust {got}"));
        }
    }
    let hcfgs = [
        serde_json::json!({}),
        serde_json::json!({"allowedHosts": []}),
        serde_json::json!({"allowedHosts": ["Dvhub.Local"]}),
        serde_json::json!({"allowedHosts": "x"}),
    ];
    for t in v["hostAllowed"].as_array().expect("hostAllowed") {
        let got = auth::is_host_allowed(t["host"].as_str().expect("h"), &hcfgs[t["cfg"].as_u64().expect("c") as usize]);
        n += 1;
        if Value::Bool(got) != t["out"] {
            bad.push(format!("isHostAllowed {t}: Rust {got}"));
        }
    }
    let ccfgs = [
        serde_json::json!({}),
        serde_json::json!({"corsAllowedOrigins": ["https://a.example"]}),
        serde_json::json!({"corsAllowedOrigins": "https://a.example"}),
    ];
    for t in v["cors"].as_array().expect("cors") {
        let got = auth::resolve_cors_allowed_origin(t["origin"].as_str().expect("o"), &ccfgs[t["cfg"].as_u64().expect("c") as usize]);
        n += 1;
        if got.map_or(Value::Null, Value::String) != t["out"] {
            bad.push(format!("resolveCorsAllowedOrigin {t}"));
        }
    }
    let rcfgs = [serde_json::json!({}), serde_json::json!({"trustProxy": true})];
    for t in v["reqHost"].as_array().expect("reqHost") {
        let cfg = &rcfgs[t["cfg"].as_u64().expect("c") as usize];
        let h = headers(&t["headers"]);
        n += 2;
        if Value::String(auth::request_host(&h, cfg)) != t["host"] {
            bad.push(format!("getRequestHost {t}"));
        }
        if serde_json::json!(auth::request_host_names(&h, cfg)) != t["names"] {
            bad.push(format!("requestHostNames {t}: Rust {:?}", auth::request_host_names(&h, cfg)));
        }
    }
    assert!(n > 390, "zu wenige Fälle: {n}");
    assert!(bad.is_empty(), "{} von {n} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

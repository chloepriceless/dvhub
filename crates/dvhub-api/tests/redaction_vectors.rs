//! `config-redaction.js` gegen Node 84694cce (`testdata/api/redaction-vectors.json`, erzeugt mit
//! `tools/node-oracle/redaction-vectors.mjs`).

use dvhub_api::config_redaction as r;
use serde_json::{Value, json};

#[test]
fn schwaerzen_wie_node() {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/api/redaction-vectors.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(p).expect("datei")).expect("json");
    assert_eq!(v["ref"], "84694ccea045cdf180c0d5c5947a74c4aa640a43");
    assert_eq!(v["redactedPaths"], json!(r::REDACTED_PATHS));
    assert_eq!(v["secretTargetPaths"], json!(r::SECRET_TARGET_PATHS));
    let mut bad = Vec::new();
    let mut n = 0;
    for t in v["urls"].as_array().expect("urls") {
        let i = t["in"].as_str().expect("in");
        n += 2;
        if r::redact_url_creds(i) != t["out"].as_str().expect("out") {
            bad.push(format!("redactUrlCreds {i:?}: Node {} Rust {:?}", t["out"], r::redact_url_creds(i)));
        }
        if r::redact_host_creds(i) != t["host"].as_str().expect("host") {
            bad.push(format!("redactHostCreds {i:?}"));
        }
    }
    for t in v["texts"].as_array().expect("texts") {
        let i = t["in"].as_str().expect("in");
        n += 1;
        if r::scrub_text(i) != t["out"].as_str().expect("out") {
            bad.push(format!("scrubText {i:?}: Node {} Rust {:?}", t["out"], r::scrub_text(i)));
        }
    }
    for t in v["deep"].as_array().expect("deep") {
        n += 1;
        if r::scrub_deep(&t["in"]) != t["out"] {
            bad.push(format!("scrubDeep {}: Rust {}", t["in"], r::scrub_deep(&t["in"])));
        }
    }
    for t in v["redact"].as_array().expect("redact") {
        n += 1;
        if r::redact_config(&t["in"]) != t["out"] {
            bad.push(format!("redactConfig {}: Node {} Rust {}", t["in"], t["out"], r::redact_config(&t["in"])));
        }
    }
    for t in v["restore"].as_array().expect("restore") {
        n += 2;
        let got = r::restore_redacted(&t["incoming"], &t["current"]);
        if got != t["out"] {
            bad.push(format!("restoreRedacted edit {} {}: Node {} Rust {got}", t["edit"], t["current"], t["out"]));
        }
        if json!(r::unchanged_secret_paths(&t["out"], &t["current"])) != t["unchanged"] {
            bad.push(format!("unchangedSecretPaths edit {} {}", t["edit"], t["current"]));
        }
    }
    assert!(n > 200, "zu wenige Fälle: {n}");
    assert!(bad.is_empty(), "{} von {n} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

//! LG-Benutzerpasswort (LG ESS über HTTPS, nur in Rust): wird wie die Geheimnisse aus Node behandelt – in der Oberfläche
//! geschwärzt, beim Speichern aus dem Bestand zurückgeholt, im Sicherungspaket verschlüsselt geführt und beim Wechsel der
//! Anlagenadresse oder des HTTPS-Ports verworfen, damit es nie an ein neues Ziel geht.

#![allow(clippy::unwrap_used)]

use dvhub_api::config_redaction as r;
use dvhub_api::config_secrets_crypto::{apply_secrets, collect_secrets};
use serde_json::{Value, json};

const PFAD: &str = "lgEss.password";

fn cfg(host: &str, port: u64) -> Value {
    json!({"victron": {"host": host}, "lgEss": {"controlEnabled": true, "httpsPort": port, "password": "example-lg-geheim",
        "certSha256": "ab".repeat(32)}})
}

#[test]
fn schwaerzen_wiederherstellen_und_listen() {
    assert!(r::is_redacted_path(PFAD));
    assert!(!r::REDACTED_PATHS.contains(&PFAD), "die Node-Liste bleibt unverändert (Vektoren)");
    let c = cfg("192.0.2.50", 443);
    let out = r::redact_config(&c);
    assert_eq!(r::get_path(&out, PFAD), Some(&json!("***")));
    assert_eq!(out["lgEss"]["controlEnabled"], true);
    assert_eq!(out["lgEss"]["certSha256"], "ab".repeat(32), "der Fingerabdruck ist öffentlich, kein Geheimnis");
    assert!(!out.to_string().contains("lg-geheim"), "{out}");
    let back = r::restore_redacted(&out, &c);
    assert_eq!(back, c);
}

#[test]
fn adresse_oder_port_geaendert_verwirft_das_passwort() {
    let alt = cfg("192.0.2.50", 443);
    for (host, port) in [("192.0.2.99", 443), ("192.0.2.50", 8443)] {
        let mut neu = r::redact_config(&alt);
        neu["victron"]["host"] = json!(host);
        neu["lgEss"]["httpsPort"] = json!(port);
        let back = r::restore_redacted(&neu, &alt);
        assert_eq!(r::get_path(&back, PFAD), Some(&json!("")), "darf nicht an {host}:{port} gehen");
    }
    // Fehlender Port gilt als 443.
    let mut ohne_port = r::redact_config(&alt);
    ohne_port["lgEss"].as_object_mut().unwrap().remove("httpsPort");
    let back = r::restore_redacted(&ohne_port, &alt);
    assert_eq!(r::get_path(&back, PFAD), Some(&json!("example-lg-geheim")));
}

#[test]
fn sicherungspaket_fuehrt_das_passwort_mit() {
    let c = cfg("192.0.2.50", 443);
    let secrets = collect_secrets(&c);
    assert!(secrets.contains_key(PFAD));
    let neu = apply_secrets(&json!({"victron": {"host": "192.0.2.50"}}), &secrets);
    assert_eq!(neu["lgEss"]["password"], "example-lg-geheim");
}

#[test]
fn sanitize_schwaerzt_auch_ueber_die_konstanten() {
    let c = dvhub_config::data::constants();
    assert!(c.redacted_paths.iter().any(|p| p == PFAD), "auch die Prüfung der Config kennt das Geheimnis");
}

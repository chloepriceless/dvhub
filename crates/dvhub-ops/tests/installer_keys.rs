//! Prüfung der Installateur-Signaturen gegen Vektoren, die Node 22 (OpenSSL 3.6) erzeugt hat
//! (`crypto.sign` + `crypto.verify(null, …)`, services/installer-portal.js:96–118 @84694cce): RSA (PKCS#1 v1.5, SHA-256),
//! ECDSA (DER, SHA-256), Ed448 und schwache Schlüssel. Die Vektoren stehen in `installer_keys/vectors.rs`.
//!
//! Wo Rust von Node abweicht, steht es in `RUST_PRUEFT` und in `docs/abweichungen/q-p16-installateur-red-test.md`:
//! Node prüft jeden Schlüsseltyp, den OpenSSL kennt (auch RSA unter 1024 Bit, ECDSA P-521, Ed448); Rust prüft mit
//! `ring` RSA ab 1024 Bit, ECDSA P-256/P-384 und Ed25519 – alles andere scheitert geschlossen (Signatur ungültig).

use base64::Engine as _;
use dvhub_ops::installer_portal::parse_cert_pem;

#[path = "installer_keys/vectors.rs"]
mod vectors;

/// Diese Vektoren prüft Rust wie Node als gültig.
const RUST_PRUEFT: &[&str] = &["rsa1024", "rsa2048", "rsa4096", "ec256", "ec384"];

fn b64(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(s).expect("base64")
}

#[test]
fn signaturen_wie_node() {
    for v in vectors::ALL {
        let cert = parse_cert_pem(v.cert_pem).unwrap_or_else(|e| panic!("{}: Zertifikat: {e}", v.name));
        assert_eq!(cert.key_type, v.key_type, "{}: asymmetricKeyType", v.name);
        let ok = b64(v.sig_ok);
        let soll = RUST_PRUEFT.contains(&v.name);
        assert_eq!(cert.verify(vectors::PAYLOAD.as_bytes(), &ok), soll, "{}: gültige Signatur", v.name);
        // Was Node ablehnt, lehnt Rust ab: falscher Digest, PSS, P1363-Kodierung.
        for (label, sig) in v.sig_bad {
            assert!(!cert.verify(vectors::PAYLOAD.as_bytes(), &b64(sig)), "{}: {label} muss scheitern", v.name);
        }
        // Anderer Inhalt, abgeschnittene und leere Signatur, ein verdrehtes Bit.
        assert!(!cert.verify(b"anderer inhalt", &ok), "{}: anderer Inhalt", v.name);
        assert!(!cert.verify(vectors::PAYLOAD.as_bytes(), &ok[..ok.len() - 1]), "{}: abgeschnitten", v.name);
        assert!(!cert.verify(vectors::PAYLOAD.as_bytes(), &[]), "{}: leer", v.name);
        let mut flipped = ok.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 1;
        assert!(!cert.verify(vectors::PAYLOAD.as_bytes(), &flipped), "{}: ein Bit verdreht", v.name);
    }
}

#[test]
fn fremde_signatur_passt_nicht_zum_anderen_schluessel() {
    let rsa = vectors::ALL.iter().find(|v| v.name == "rsa2048").expect("rsa2048");
    let ec = vectors::ALL.iter().find(|v| v.name == "ec256").expect("ec256");
    let c_rsa = parse_cert_pem(rsa.cert_pem).expect("rsa");
    let c_ec = parse_cert_pem(ec.cert_pem).expect("ec");
    assert!(!c_rsa.verify(vectors::PAYLOAD.as_bytes(), &b64(ec.sig_ok)));
    assert!(!c_ec.verify(vectors::PAYLOAD.as_bytes(), &b64(rsa.sig_ok)));
}

//! Installateur-Zertifikate mit RSA-, ECDSA- und anderen Schlüsseln (Node `crypto.X509Certificate` +
//! `crypto.verify(null, …)`, services/installer-portal.js:49–118 @84694cce): Anmeldung gegen Attrappen auf 127.0.0.1,
//! Ablauf des ganzen Weges (register, confirm, Challenge, Signatur, Sitzung). Signiert wird mit `ring`; die Schlüssel
//! sind Wegwerf-Schlüssel nur für diese Tests (DER ohne PEM-Rahmen). Die reine Prüfung gegen Node-Vektoren steht in
//! `installer_keys.rs`.

use base64::Engine as _;
use dvhub_core::http::{LoopbackOnly, RouteTable};
use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use http::Method;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, RSA_PKCS1_SHA256, RsaKeyPair};
use serde_json::{Value, json};
use std::sync::Arc;

/// 2027-01-01: die Zertifikate gelten ab dem 13.12.2026 für 100 Jahre.
const NOW_MS: i64 = 1_798_761_600_000;
const APPLIANCE_ID: &str = "appliance-keys-01";
const API_TOKEN: &str = "secret-token";

const RSA2048_CERT: &str = r#"-----BEGIN CERTIFICATE-----
MIIC+DCCAeCgAwIBAgIUWdhfaIrl7oW2nEj5osGjXAX/EikwDQYJKoZIhvcNAQEL
BQAwGzEZMBcGA1UEAwwQQW5iaWV0ZXIgcnNhMjA0ODAgFw0yNjEyMTMxMTM4NTNa
GA8yMTI2MTExOTExMzg1M1owGzEZMBcGA1UEAwwQQW5iaWV0ZXIgcnNhMjA0ODCC
ASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBAKRmp7jde0R2GFQq4JuUaJFA
tMsJs7NSaEwJiR8W5xecbsUL2YSYjuO0S/FD+DUPf45xgykWgvj5T6VBjX+k6KC3
ixr42pskGGCy1gSwXVkQk4isoVLI/jejWkEFgpCUhIg84J7g/odDohg1dZdS451K
cnLpm6GSgU63QA+JMjJt9Qfy1df695d3Af5GP+w3I6GG7dyLwoKoGgNFW5TQfTrG
zRsD0QBCdaM+7qBL+x78iNsKc5ISwkmDF8h3UyzV6EHK8vE0w8Wan4qAQw3d90mS
08pRT/f59x+2r05CIspRn34MwCQedJJJthTaqqAtkd0v2m0aF71v8RXN2UJ7hDcC
AwEAAaMyMDAwHQYDVR0OBBYEFOXrYrsQFb+wXwFzRV0832vOy9jeMA8GA1UdEwEB
/wQFMAMBAf8wDQYJKoZIhvcNAQELBQADggEBADZJdKQ7hMNyGC4rEblQJHz96kzS
EjlUc9Rd7DxZ0vncA3MoVWO944ZT1b47kBgwXVL1Jnze9AEjOJ/W6oBGvWlpX4pD
HmCouoY58yznzPmmArXubfDBFnDBWxWoD27RdvralQIkyslvavRVv9e5/t+69x0e
Iq/uMc/B/6FoK4utXsb1lP1y1tdu4fPF71h6jcudLDoveLd9ytod00X/jcuL3VNB
cO1ZXbQz/No07G7be/UrUwvb7Y0l8QdmleqEtRn0kNsv69ln1Crw/KIRbj17ELNI
YV96lSXs9k5nqD3KAUSuxdgcPbcxsvmtWXf/+3+33Xv424dELY+KOZXHSXo=
-----END CERTIFICATE-----
"#;
const RSA2048_KEY_B64: &str = r#"MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQCkZqe43XtEdhhUKuCblGiRQLTLCbOzUmhMCYkfFucXnG7FC9mEmI7jtEvxQ/g1D3+OcYMpFoL4+U+lQY1/pOigt4sa+NqbJBhgstYEsF1ZEJOIrKFSyP43o1pBBYKQlISIPOCe4P6HQ6IYNXWXUuOdSnJy6ZuhkoFOt0APiTIybfUH8tXX+veXdwH+Rj/sNyOhhu3ci8KCqBoDRVuU0H06xs0bA9EAQnWjPu6gS/se/IjbCnOSEsJJgxfId1Ms1ehByvLxNMPFmp+KgEMN3fdJktPKUU/3+fcftq9OQiLKUZ9+DMAkHnSSSbYU2qqgLZHdL9ptGhe9b/EVzdlCe4Q3AgMBAAECggEALFlzEohRGhlfm8kLWX0SLmkNvJ4r54qqDyUdZBEqGzD8otR9A+uh1GSNfhLvcOTy7KrLjrh/cYnUBgkmklIa3UxWTtrmIib9Gozz9kTbkczKd/rV9D67caf0D4lcfQNLs3L0x3d7wmKo5i35wG5Ab+ym7j/913rtvh3qPqasr3SSRUXZi4PkXNbQN+64W7FztOh4C1Tbus422hVEaaBAUULIZxNygm90752PsL43KVEoULTQBFcePr5EiQMvd0cQYiOX1hlcoyJ1weJwenzVGMYPCTlK8+/wJM3vgoKW7yJzGOg/TzgBfXRm2j9sQIhfxRbM8LMfJ/cxXpyLOD/cqQKBgQDchvqNas/dJBSaoUyXFavp5x0B8vHvORuzg7iBHi9xD8epRPP2Ln1reP26Dehi8UDWWY9fZnkAtGEKSO4U+DNi5kw/GzLjJPJteV9xhAB0moB9kbybemVDGbiPF7a/KZbJEiYqExdgc3xk9hPPVvFd4HEZtu9R0ViUmeKsTQC2XwKBgQC+2HiWBQztvX96ltERV4GCxlmaa/OhNKeQC2AEFnyHmIAj7q4gr/WSSnrnZzuNH2aLotVuWY7uXTX820dLPtQP5G7ecNM72hc5ECIqyZDUhghtjwsxVY1ncwxKPgAR+Lvn3zyO74JO2hpeNUDJLBPocCv7i0TgIT4Rnihxcf4RKQKBgGQAlagBcsducCV61beBrVbBZicXG10HAafTKJzsqkjUBg+dZCAUDu3ojO6NFf+gNW2+aUSyvFZ0dbjrP4Ok1fCYTKUlWVslywWXz48zc91snq3So7vBsh/OjyHceBOR8X22zDWyOJyVYiiKaotQet2+RKuLiFUK4OdqLR9DP/pzAoGBALEwLG0kzUchrGz1/6/5Lb5sSB7uYWlniLddSE0jT4VZWoeB/9tLY1Xqnsef+hNhdwToLv7gWasHkattL3k2IQ+MSD9wQz6Lkwog54gQUs5ujv6hU4P/aWUF1QBNJiWJaXSzt/cBeluZdefHy5m7udQR6VQHjvAFDSqwS95gNsJZAoGAUO+5/dFz7gwpkpD4bnOPNGbqEtoHeAVf00N8Ls2MxKO0y/1mzeL8c36MTTe64wuY4RthhqCAN4TKJBo2/172s+AhkGLz6wA3vP1CQ4nDO7DAPYwC36olNFPKVGJKaHQhbohTvvzOSXwv3UiHTds38wjXEj9xKdmnwgW47R6ICN0="#;
const EC256_CERT: &str = r#"-----BEGIN CERTIFICATE-----
MIIBZzCCAQ6gAwIBAgIUfaCqu6Pee+5e945N4hP2W9l17UQwCgYIKoZIzj0EAwIw
GTEXMBUGA1UEAwwOQW5iaWV0ZXIgZWMyNTYwIBcNMjYxMjEzMTEzODUzWhgPMjEy
NjExMTkxMTM4NTNaMBkxFzAVBgNVBAMMDkFuYmlldGVyIGVjMjU2MFkwEwYHKoZI
zj0CAQYIKoZIzj0DAQcDQgAENiBrIp1CJP/THz8jdDr1YaN83UtQRLd/hZcmIn2r
JmkY8y7cdZm/+djI6+njhzL5SMLAN4ijpRZNtD05QyYsRqMyMDAwHQYDVR0OBBYE
FErXWupfhZuDxS70llDqlGz9Ixa9MA8GA1UdEwEB/wQFMAMBAf8wCgYIKoZIzj0E
AwIDRwAwRAIgL83potjWcGcSzXSTD4d2+feOe215hcQDMzErxpVpONQCIC36JuY5
nCs7ShGbG2z72J/hUMHk4lrTZ/YbgiTpQF6z
-----END CERTIFICATE-----
"#;
const EC256_KEY_B64: &str = r#"MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgxk8/b1eW8VvF08vhjuwO6LzjQ2P8L9bnr6e0TVVtSbShRANCAAQ2IGsinUIk/9MfPyN0OvVho3zdS1BEt3+FlyYifasmaRjzLtx1mb/52Mjr6eOHMvlIwsA3iKOlFk20PTlDJixG"#;
const ED448_CERT: &str = r#"-----BEGIN CERTIFICATE-----
MIIBcjCB86ADAgECAhQIJDhWiN5ExGE8qC4XUcO3Pz2L/DAFBgMrZXEwGTEXMBUG
A1UEAwwOQW5iaWV0ZXIgZWQ0NDgwIBcNMjYxMjEzMTEzODUzWhgPMjEyNjExMTkx
MTM4NTNaMBkxFzAVBgNVBAMMDkFuYmlldGVyIGVkNDQ4MEMwBQYDK2VxAzoA/8up
n15rJSi6Xh3gKMWq7t4pjEMKst/29zcQo/bdwp9Mx2tDne8gIg2UoW4IhKlmoWyQ
UYCKH9SAozIwMDAdBgNVHQ4EFgQUd+bAbphOhDAIA0o1QLaLGmc3u5MwDwYDVR0T
AQH/BAUwAwEB/zAFBgMrZXEDcwAK6GFiakpYjkERAzOUqhp8QlU/ZYLJxpt/Hrvj
MeRDrR5FSyL5afmPqmjzngrTQGS70ivdGj2GtYDydAq0qIdqSNpm+yBdRQFj6/XD
i9bd1TT0CE/dXLbgSCZen68Jy35Hh+d7neJYvbUS9PrKnH81JgA=
-----END CERTIFICATE-----
"#;
const RSA512_CERT: &str = r#"-----BEGIN CERTIFICATE-----
MIIBXDCCAQagAwIBAgIUDzd3ROj9qoqKuCZ33BM0j6T5aJkwDQYJKoZIhvcNAQEL
BQAwEjEQMA4GA1UEAwwHd2VhazUxMjAgFw0yNjEyMTMxMTM5MTBaGA8yMTI2MTEx
OTExMzkxMFowEjEQMA4GA1UEAwwHd2VhazUxMjBcMA0GCSqGSIb3DQEBAQUAA0sA
MEgCQQDiDY6n5/HVGQnlKPfw1kS57OxcJDwFc7+o85dqjFQsubMG9VbG3lB9+g/d
gjtkBsfsUpAUOs5SBbGQ8hQPtfPvAgMBAAGjMjAwMB0GA1UdDgQWBBTmbY3sE508
818xEIOvYyjHbEqUBzAPBgNVHRMBAf8EBTADAQH/MA0GCSqGSIb3DQEBCwUAA0EA
q1IushwEVCY+AHlluZzjb39L6Mdmp+cP0JdHh8VNBBBoDaVZsX4UJ5hLY7kD6gAE
LZCxQAzmRwkOmTHAND+BfQ==
-----END CERTIFICATE-----
"#;

fn payload(installer_id: &str, challenge: &str) -> String {
    format!("dvhub-installer-v1\n{APPLIANCE_ID}\n{installer_id}\n{challenge}")
}

fn b64d(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(s).expect("base64")
}

fn sign_rsa(msg: &str) -> String {
    let kp = RsaKeyPair::from_pkcs8(&b64d(RSA2048_KEY_B64)).expect("RSA-Schlüssel");
    let mut sig = vec![0u8; kp.public().modulus_len()];
    kp.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), msg.as_bytes(), &mut sig).expect("signieren");
    base64::engine::general_purpose::STANDARD.encode(sig)
}

fn sign_ec(msg: &str) -> String {
    let rng = SystemRandom::new();
    let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &b64d(EC256_KEY_B64), &rng).expect("EC-Schlüssel");
    base64::engine::general_purpose::STANDARD.encode(kp.sign(&rng, msg.as_bytes()).expect("signieren").as_ref())
}

fn test_ctx(dir: &std::path::Path) -> Ctx {
    let cfg = json!({ "apiToken": API_TOKEN, "installerPortal": { "enabled": true, "sessionTtlMin": 60 } });
    let mut l = empty_config(dir.join("config.json"));
    l.raw_config = cfg.clone();
    l.effective_config = cfg;
    Ctx::for_tests(l, Arc::new(FakeClock::new(NOW_MS)), Paths::for_tests(dir))
}

struct Rig {
    base: String,
    http: reqwest::Client,
}

async fn call(rig: &Rig, m: Method, path: &str, bearer: bool, body: Option<&Value>) -> (u16, Value) {
    let mut r = rig.http.request(m, format!("{}{}", rig.base, path));
    if bearer {
        r = r.bearer_auth(API_TOKEN);
    }
    if let Some(b) = body {
        r = r.json(b);
    }
    let resp = r.send().await.expect("Antwort");
    let st = resp.status().as_u16();
    (st, resp.json::<Value>().await.unwrap_or(Value::Null))
}

/// register + confirm → Eintrag-ID.
async fn pair(rig: &Rig, cert: &str, name: &str) -> (String, Value) {
    let (st, v) = call(rig, Method::POST, "/api/installer/register", false, Some(&json!({ "name": name, "cert": cert }))).await;
    assert_eq!(st, 201, "register {name}: {v}");
    let id = v["installerId"].as_str().expect("id").to_string();
    let code = v["pairingCode"].as_str().expect("code").to_string();
    let (st, c) = call(rig, Method::POST, "/api/installer/confirm", true, Some(&json!({ "installerId": id, "pairingCode": code }))).await;
    assert_eq!(st, 200, "confirm {name}: {c}");
    (id, v)
}

async fn challenge(rig: &Rig, id: &str) -> String {
    let (st, v) = call(rig, Method::POST, "/api/installer/login/challenge", false, Some(&json!({ "installerId": id }))).await;
    assert_eq!(st, 200, "challenge: {v}");
    v["challenge"].as_str().expect("challenge").to_string()
}

async fn login(rig: &Rig, id: &str, chal: &str, sig: &str) -> (u16, Value) {
    call(rig, Method::POST, "/api/installer/login", false, Some(&json!({ "installerId": id, "challenge": chal, "signature": sig }))).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anmeldung_mit_rsa_ecdsa_und_anderen_schluesseln() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-instkeys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    std::fs::write(dir.join("appliance-id"), APPLIANCE_ID).expect("appliance-id");
    let ctx = test_ctx(&dir);
    let table = RouteTable::new(dvhub_ops::routes(&ctx)).expect("Routen");
    let app = table.into_router(Arc::new(LoopbackOnly), ctx.clone(), axum::Router::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
    });
    let rig = Rig { base: format!("http://{addr}"), http: reqwest::Client::new() };

    // ── RSA-2048 (PKCS#1 v1.5 mit SHA-256, wie Node `verify(null, …)` bei RSA) ──
    let (id, v) = pair(&rig, RSA2048_CERT, "RSA-Anbieter").await;
    assert_eq!(v["installer"]["keyType"], json!("rsa"), "keyType wie Node asymmetricKeyType");
    let chal = challenge(&rig, &id).await;
    let (st, v) = login(&rig, &id, &chal, &sign_rsa(&payload(&id, &chal))).await;
    assert_eq!(st, 200, "RSA-Login: {v}");
    let token = v["sessionToken"].as_str().expect("Token").to_string();
    // Die Aufforderung ist einmalig: dieselbe Antwort ein zweites Mal wird abgewiesen.
    let (st, v) = login(&rig, &id, &chal, &sign_rsa(&payload(&id, &chal))).await;
    assert_eq!((st, v["error"].as_str()), (401, Some("challenge_unknown")), "einmalig: {v}");
    // Falsche Signatur (anderer Inhalt) scheitert und verbraucht die Aufforderung trotzdem.
    let chal = challenge(&rig, &id).await;
    let (st, v) = login(&rig, &id, &chal, &sign_rsa(&payload(&id, "etwas-anderes"))).await;
    assert_eq!((st, v["error"].as_str()), (401, Some("signature_invalid")), "falsche RSA-Signatur: {v}");
    let (st, v) = login(&rig, &id, &chal, &sign_rsa(&payload(&id, &chal))).await;
    assert_eq!((st, v["error"].as_str()), (401, Some("challenge_unknown")), "nach Fehlversuch verbraucht: {v}");
    // Die Sitzung gilt, bis der Eintrag widerrufen wird.
    let info = rig.http.get(format!("{}/api/installer/info", rig.base)).header("x-installer-session", &token).send().await.expect("info");
    assert_eq!(info.status().as_u16(), 200, "Sitzung gültig");

    // ── ECDSA P-256 (DER-Signatur über SHA-256) ──
    let (id_ec, v) = pair(&rig, EC256_CERT, "EC-Anbieter").await;
    assert_eq!(v["installer"]["keyType"], json!("ec"));
    let chal = challenge(&rig, &id_ec).await;
    let (st, v) = login(&rig, &id_ec, &chal, &sign_ec(&payload(&id_ec, &chal))).await;
    assert_eq!(st, 200, "EC-Login: {v}");
    // Eine RSA-Signatur zählt für den EC-Eintrag nicht.
    let chal = challenge(&rig, &id_ec).await;
    let (st, v) = login(&rig, &id_ec, &chal, &sign_rsa(&payload(&id_ec, &chal))).await;
    assert_eq!((st, v["error"].as_str()), (401, Some("signature_invalid")), "fremde Signaturart: {v}");

    // ── Widerruf macht die RSA-Sitzung sofort ungültig ──
    let (st, v) = call(&rig, Method::POST, "/api/installer/revoke", true, Some(&json!({ "installerId": id }))).await;
    assert_eq!(st, 200, "revoke: {v}");
    let info = rig.http.get(format!("{}/api/installer/info", rig.base)).header("x-installer-session", &token).send().await.expect("info");
    assert_eq!(info.status().as_u16(), 401, "Sitzung nach Widerruf");

    // ── Ed448: Node nimmt den Eintrag an (asymmetricKeyType „ed448“); Rust kann ihn nicht prüfen, die Anmeldung scheitert
    //    geschlossen (docs/abweichungen/q-p16-installateur-red-test.md) ──
    let (id_448, v) = pair(&rig, ED448_CERT, "Ed448-Anbieter").await;
    assert_eq!(v["installer"]["keyType"], json!("ed448"));
    let chal = challenge(&rig, &id_448).await;
    let (st, v) = login(&rig, &id_448, &chal, &sign_rsa(&payload(&id_448, &chal))).await;
    assert_eq!((st, v["error"].as_str()), (401, Some("signature_invalid")), "Ed448: {v}");
    // ── RSA-512 (schwach): Node nimmt ihn an; Rust prüft keine RSA-Schlüssel unter 1024 Bit ──
    let (id_512, v) = pair(&rig, RSA512_CERT, "Schwacher Anbieter").await;
    assert_eq!(v["installer"]["keyType"], json!("rsa"));
    let chal = challenge(&rig, &id_512).await;
    let (st, v) = login(&rig, &id_512, &chal, &sign_rsa(&payload(&id_512, &chal))).await;
    assert_eq!((st, v["error"].as_str()), (401, Some("signature_invalid")), "RSA-512: {v}");
}

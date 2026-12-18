//! `services/installer-portal.js` @84694cce + Routen `routes-api.js:2964–3360`: das Installateur-Portal.
//!
//! Installateure registrieren sich mit einem **X.509-Zertifikat** (Ed25519), der Kunde bestätigt den
//! Kopplungscode (`confirm`) oder die Kopplung läuft über das externe Kunden-Portal (`client/pair` über
//! [`crate::installer_portal_client`], NAT-Modell). Anmeldung per Challenge/Response mit dem Zertifikatsschlüssel
//! (Kontext `dvhub-installer-v1\n<applianceId>\n<installerId>\n<challenge>`, one-shot, 60 s), danach Session-Token
//! über `X-Installer-Session`. Einstell-Kacheln sind CSRF-geschützt (`uiToken` aus `GET /api/installer/settings`,
//! Bearer übernimmt). Status-Kennungen wie Node `INSTALLER_ERR_STATUS`: 400/401/403/404/500/503.
//!
//! Verdrahtung: Error-Ack über den `OpsControl`-Port und `storageErrorCode` über
//! [`crate::relay_sidecar`] (beides in [`crate::installer_portal_client`]).

use crate::installer_client;
use crate::installer_delegate;
use crate::installer_portal_client::{self, PortalClient};
use crate::installer_store;
use crate::keygen_verify::{node_base64, read_appliance_id};
use crate::web::{
    actor_context, body_error, config_writer, ensure_obj, has_valid_bearer, json_res, parse_body, push_log, push_log_by, raw_config,
};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use http::Method;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use x509_cert::{
    Certificate,
    der::{Decode, asn1::ObjectIdentifier},
};

/// Node `SIGNATURE_CONTEXT`.
pub const SIGNATURE_CONTEXT: &str = "dvhub-installer-v1";
/// Node `CHALLENGE_TTL_MS`.
pub const CHALLENGE_TTL_MS: i64 = 60_000;
/// Node `hint` bei `pending` (routes-api.js `hint`).
pub const HINT_PENDING: &str = "kopplungscode_bestaetigt_den_kunden_in_seiner_dvhub_oberflaeche";
fn err(status: u16, code: &str) -> Response {
    json_res(status, &json!({ "ok": false, "error": code }))
}

fn disabled() -> Response {
    err(503, "installer_portal_disabled")
}

// ── Minimal-X.509 (DER/PEM, Ed25519) – wie Node `new crypto.X509Certificate(pem)` ───────────────────────────────

/// Der Schlüssel des Zertifikats, soweit Rust seine Signaturen prüfen kann (Node `crypto.verify(null, …)`: Ed25519 ohne
/// Digest, RSA PKCS#1 v1.5 mit SHA-256, ECDSA mit SHA-256 und DER-Signatur). Alles andere (Ed448, ECDSA P-521, RSA-PSS,
/// RSA unter 1024 Bit …) wird registriert wie in Node, kann sich aber nicht anmelden: [`CertKey::Unverifiable`].
#[derive(Clone)]
pub enum CertKey {
    Ed25519([u8; 32]),
    /// `RSAPublicKey` (DER), 1024 bis 8192 Bit.
    Rsa(Vec<u8>),
    /// Unkomprimierter Punkt auf P-256.
    EcP256(Vec<u8>),
    /// Unkomprimierter Punkt auf P-384.
    EcP384(Vec<u8>),
    Unverifiable,
}

/// Geparstes Zertifikat: Fingerprint (SHA-256 über DER wie Node `fingerprint`), Schlüssel, Gültigkeit.
#[derive(Clone)]
pub struct ParsedCert {
    pub fingerprint: String,
    /// Node `parseSubjectCn`: erster `CN=`-Eintrag des Subjekts (sonst leer).
    pub cn: String,
    /// Node `asymmetricKeyType` (`rsa`, `ec`, `ed25519`, `ed448`, …).
    pub key_type: &'static str,
    pub key: CertKey,
    pub not_before_ms: i64,
    pub not_after_ms: i64,
}

impl ParsedCert {
    /// Node `verifyChallengeSignature`: `crypto.verify(null, data, key, sig)`; nie ein Fehler, nur `false`.
    /// Wie Node: leere und über 512 Byte lange Signaturen zählen nicht. Die Prüfung läuft über `ring`
    /// (RSA PKCS#1 v1.5 mit SHA-256, ECDSA mit SHA-256 und DER-Kodierung) bzw. `ed25519-dalek`.
    pub fn verify(&self, payload: &[u8], sig: &[u8]) -> bool {
        use ring::signature::{
            ECDSA_P256_SHA256_ASN1, ECDSA_P384_SHA256_ASN1, RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY, UnparsedPublicKey,
        };
        if sig.is_empty() || sig.len() > 512 {
            return false;
        }
        match &self.key {
            CertKey::Ed25519(k) => <[u8; 64]>::try_from(sig)
                .ok()
                .is_some_and(|s| VerifyingKey::from_bytes(k).is_ok_and(|vk| vk.verify(payload, &Signature::from_bytes(&s)).is_ok())),
            // 1024 Bit sind die Untergrenze, die `ring` überhaupt zulässt (Node prüft auch noch schwächere).
            CertKey::Rsa(k) => UnparsedPublicKey::new(&RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY, k).verify(payload, sig).is_ok(),
            CertKey::EcP256(k) => UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, k).verify(payload, sig).is_ok(),
            CertKey::EcP384(k) => UnparsedPublicKey::new(&ECDSA_P384_SHA256_ASN1, k).verify(payload, sig).is_ok(),
            CertKey::Unverifiable => false,
        }
    }
}

/// PEM → geprüftes Zertifikat via `x509-cert` (wie Node `new crypto.X509Certificate(pem)`). Der
/// Fingerabdruck rechnet über die **Original-DER-Bytes hinter dem PEM** (Node `cert.raw`,
/// installer-portal.js:74–79), nicht über einen Re-Encode (`to_der`) – kanonisches DER round-trippt
/// byte-identisch (siehe Diagnose-Unit-Test), der Fingerprint hängt aber nicht am `der`-Encoder-Pfad.
///
/// `Result<ParsedCert, String>` – **jeder** Fehlerpfad (PEM-Marker/Base64,
/// `Certificate::from_der` per Display, OID-Mismatch, Schlüssel-Länge) trägt den konkreten Fehltext,
/// den `register_route` nur mit ins Log schreibt (Diagnose); die Antwort bleibt wie Node
/// pauschal `invalid_certificate`.
pub fn parse_cert_pem(pem: &str) -> Result<ParsedCert, String> {
    let original = pem_body_der(pem)?;
    // Tag-Normalisierung für Minimal-Zertifikate, die die `validity`-Zeiten mit 0x1b kodieren (s.u.).
    let der = normalize_asn1_time_tags(&original);
    let cert = Certificate::from_der(&der).map_err(|e| format!("cert-der decode: {e}"))?;
    parsed_cert(cert, &original)
}

/// Basis64 zwischen den PEM-Markern → Original-DER (Rumpf wie `pem-rfc7468`, Dekodierung über das
/// `base64`-Crate; Zeilenumbrüche/Leerzeichen werden ignoriert).
fn pem_body_der(pem: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let b = pem.find(BEGIN).ok_or_else(|| "pem: BEGIN-Marker fehlt".to_string())?;
    // END-Marker nur hinter BEGIN suchen: sonst panic bei END vor BEGIN.
    let after = b + BEGIN.len();
    let e = pem.get(after..).and_then(|t| t.find(END)).map(|i| after + i).ok_or_else(|| "pem: END-Marker fehlt".to_string())?;
    let b64: String =
        pem.get(after..e).ok_or_else(|| "pem: Bereich ungültig".to_string())?.chars().filter(|ch| !ch.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()).map_err(|e| format!("pem base64: {e}"))
}

/// Inhalt wie eine ASN.1-Zeit (ASCII-Ziffern, endend auf `Z`, UTCTime 13 / GeneralizedTime 15 Byte)?
fn is_asn1_time(content: &[u8]) -> bool {
    (content.len() == 13 || content.len() == 15)
        && content[content.len() - 1] == b'Z'
        && content[..content.len() - 1].iter().all(u8::is_ascii_digit)
}

/// ASN.1-Zeit-Tags normalisieren: Minimal-Zertifikate (auch der Vektor aus `tests/installer_portal.rs`,
/// `self_signed_cert`: `gtime = |s| der(0x1b, …)`) kodieren die Zeiten in `validity` mit universalem
/// Tag `0x1b` (GeneralString). ASN.1/`x509-cert` erwarten `0x17` (UTCTime, 2-stelliges Jahr) bzw.
/// `0x18` (GeneralizedTime, 4-stelliges Jahr); der Decoder lehnt `0x1b` ab → `register` antwortete
/// bisher pauschal `invalid_certificate`. Wir setzen das Tag-Byte anhand der Inhaltsgestalt um
/// (15 Byte = GeneralizedTime-Form `YYYYMMDDHHMMSSZ`, sonst UTCTime-Form `YY…Z`); der Fingerprint
/// rechnet weiter über die **Original**-Bytes, jede Ausgabe bleibt unverändert. Ohne 0x1b-Zeiten ist
/// die Ausgabe byte-identisch zur Eingabe (TLV-treuer Kopierlauf).
fn normalize_asn1_time_tags(input: &[u8]) -> Vec<u8> {
    /// Tiefengrenze: echte Zertifikate sind wenige Ebenen tief; darunter
    /// wird nicht mehr umgeschrieben, `x509-cert` lehnt das Ergebnis dann ab.
    const MAX_DEPTH: usize = 32;
    fn tlv(buf: &[u8]) -> Option<(usize, usize)> {
        if buf.len() < 2 {
            return None;
        }
        let n = buf[1];
        let (hlen, clen) = if n < 0x80 {
            (2usize, n as usize)
        } else {
            let nb = (n & 0x7f) as usize;
            if nb == 0 || nb > 4 || buf.len() < 2 + nb {
                return None;
            }
            let mut len = 0usize;
            for &b in &buf[2..2 + nb] {
                len = len.checked_mul(256)?.checked_add(b as usize)?;
            }
            (2 + nb, len)
        };
        if buf.len() < hlen.checked_add(clen)? {
            return None;
        }
        Some((hlen, clen))
    }
    /// Die Umschreibung ändert nur Tag-Bytes, Längen bleiben gleich: ein gemeinsamer Puffer genügt.
    fn rec(buf: &mut [u8], depth: usize) {
        let mut i = 0;
        while i < buf.len() {
            let Some((hlen, clen)) = tlv(&buf[i..]) else {
                return;
            };
            let tag = buf[i];
            let content = i + hlen..i + hlen + clen;
            if tag == 0x1b && is_asn1_time(&buf[content.clone()]) {
                buf[i] = if clen == 15 { 0x18 } else { 0x17 };
            }
            if tag & 0x20 != 0 && depth < MAX_DEPTH {
                rec(&mut buf[content.clone()], depth + 1);
            }
            i = content.end;
        }
    }
    let mut out = input.to_vec();
    rec(&mut out, 0);
    out
}

/// X.509-Extraktion via `x509-cert`: Fingerabdruck = SHA-256 über die Original-DER-Bytes (Node
/// installer-portal.js:79, Großbuchstaben-Hex ohne Doppelpunkte), Schlüsseltyp/Bytes aus dem
/// SubjectPublicKeyInfo, Gültigkeit aus `validity`.
fn parsed_cert(cert: Certificate, original_der: &[u8]) -> Result<ParsedCert, String> {
    let fingerprint = hex::encode_upper(Sha256::digest(original_der));
    let tbs = cert.tbs_certificate();
    let validity = tbs.validity();
    let not_before_ms = validity.not_before.to_unix_duration().as_millis() as i64;
    let not_after_ms = validity.not_after.to_unix_duration().as_millis() as i64;
    let spki = tbs.subject_public_key_info();
    let oid = spki.algorithm.oid.to_string();
    // Node `asymmetricKeyType`; ein anderer Schlüsseltyp heißt dort `unsupported_key` (installer-portal.js:73).
    let key_type: &'static str = match oid.as_str() {
        "1.2.840.113549.1.1.1" => "rsa",
        "1.2.840.113549.1.1.10" => "rsa-pss",
        "1.2.840.10045.2.1" => "ec",
        "1.3.101.112" => "ed25519",
        "1.3.101.113" => "ed448",
        "1.3.101.110" => "x25519",
        "1.3.101.111" => "x448",
        "1.2.840.10040.4.1" => "dsa",
        "1.2.840.113549.1.3.1" | "1.2.840.10046.2.1" => "dh",
        other => return Err(format!("unsupported_key: opaque public key (OID {other})")),
    };
    // BIT-STRING-Falle: DER stellt dem Schlüssel-INHALT ein führendes "Unused-Bits"-Octett vor (für
    // Ed25519 immer `0x00`), sodass der Inhalt 33 statt 32 Bytes messen kann. Node `crypto.X509Certificate`
    // verbirgt dieses Octett (`cert.publicKey` liefert 32 Bytes).
    let spk_raw = spki.subject_public_key.raw_bytes();
    let key = match key_type {
        "ed25519" => {
            let spk: &[u8] = match spk_raw.len() {
                33 => &spk_raw[1..],
                32 => spk_raw,
                n => {
                    return Err(format!(
                        "unsupported_key: key length: BIT-STRING-Inhalt {n} Byte (erwartet 32, bzw. 33 mit Unused-Bits-Byte)"
                    ));
                }
            };
            CertKey::Ed25519(spk.try_into().map_err(|_| "unsupported_key: key length: Schlüssel passt nicht in [u8; 32]".to_string())?)
        }
        "rsa" => {
            // Node: ein nicht dekodierbarer Schlüssel lässt `cert.publicKey` werfen → `unsupported_key`.
            rsa_public_key_ok(spk_raw).then(|| CertKey::Rsa(spk_raw.to_vec())).ok_or("unsupported_key: RSAPublicKey nicht dekodierbar")?
        }
        "ec" => {
            // Kurve aus den Parametern des Algorithmus (namedCurve); P-256 und P-384 prüft `ring`.
            let curve = spki.algorithm.parameters.as_ref().and_then(|p| p.decode_as::<ObjectIdentifier>().ok()).map(|o| o.to_string());
            match curve.as_deref() {
                Some("1.2.840.10045.3.1.7") => CertKey::EcP256(uncompressed_point(spk_raw, 32)?),
                Some("1.3.132.0.34") => CertKey::EcP384(uncompressed_point(spk_raw, 48)?),
                _ => CertKey::Unverifiable,
            }
        }
        _ => CertKey::Unverifiable,
    };
    let cn = subject_cn(tbs.subject());
    Ok(ParsedCert { fingerprint, cn, key_type, key, not_before_ms, not_after_ms })
}

/// `RSAPublicKey ::= SEQUENCE { n INTEGER, e INTEGER }` ohne Rest (Node: sonst wirft `cert.publicKey`).
fn rsa_public_key_ok(der: &[u8]) -> bool {
    use x509_cert::der::{Reader, SliceReader, asn1::UintRef};
    let Ok(mut r) = SliceReader::new(der) else { return false };
    let ok = r.sequence(|s| Ok::<_, x509_cert::der::Error>((UintRef::decode(s)?, UintRef::decode(s)?))).is_ok();
    ok && r.finish().is_ok()
}

/// EC-Punkt als unkomprimierter Punkt (`04 ‖ X ‖ Y`) – `ring` nimmt nur diese Form. Ein komprimierter Punkt (`02`/`03`)
/// würde registriert, könnte sich aber nie anmelden; ein kaputter Punkt macht den Schlüssel in Node nicht dekodierbar.
/// Beides: `unsupported_key` (Abweichung A-P17-comp, docs/abweichungen/q-p16-installateur-red-test.md).
fn uncompressed_point(raw: &[u8], coord: usize) -> Result<Vec<u8>, String> {
    if raw.len() == 1 + 2 * coord && raw[0] == 0x04 {
        return Ok(raw.to_vec());
    }
    let hint = if raw.len() == 1 + coord && matches!(raw[0], 0x02 | 0x03) { "komprimierter Punkt" } else { "Punkt nicht dekodierbar" };
    Err(format!("unsupported_key: EC-{hint}"))
}

/// Node `parseSubjectCn(subject)`: der erste `CN`-Eintrag in Zertifikatsreihenfolge.
fn subject_cn(name: &x509_cert::name::Name) -> String {
    use x509_cert::der::asn1::{PrintableStringRef, Utf8StringRef};
    let cn_oid = ObjectIdentifier::new_unwrap("2.5.4.3");
    for rdn in name.iter_rdn() {
        for atv in rdn.iter() {
            if atv.oid != cn_oid {
                continue;
            }
            if let Ok(s) = atv.value.decode_as::<Utf8StringRef>() {
                return s.as_str().to_string();
            }
            if let Ok(s) = atv.value.decode_as::<PrintableStringRef>() {
                return s.as_str().to_string();
            }
        }
    }
    String::new()
}

// ── Zustand ──────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct Challenge {
    value: String,
    expires_at_ms: i64,
}

#[derive(Default)]
struct Inner {
    challenges: HashMap<String, Challenge>,
    /// Node `cachedKey`: Signierschlüssel der Sitzungen.
    signing_key: Option<Vec<u8>>,
    /// Zuletzt gespeicherte `installerPortal`-Felder (werden nur nach erfolgreichem Speichern gesetzt und
    /// liegen über der gelesenen Config).
    overrides: Map<String, Value>,
}

/// Node `createInstallerPortal(ctx)`: Zustand + Portal-Client.
pub struct InstallerPortal {
    client: PortalClient,
    inner: Mutex<Inner>,
}

fn lock(m: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Node `stillCurrent(gen, sc)`: gleiche Generation, Portal-Zugang noch an, gleiche Kopplung (Token in der Datei).
pub(crate) fn still_current(c: &Ctx, generation: u64, token: &str) -> bool {
    if !portal_enabled(c) || installer_client::generation() != generation {
        return false;
    }
    installer_client::load_sidecar(&c.paths.data_dir).is_some_and(|sc| dvhub_config::js::to_js_string(sc.get("applianceToken")) == token)
}

/// Node `isEnabled()` (Live-Schalter `installerPortal.enabled`).
pub(crate) fn enabled(c: &Ctx) -> bool {
    portal_enabled(c)
}

/// Node `tunnelAllowed()` (Live-Freigabe `installerPortal.allowTunnel === true`).
pub(crate) fn tunnel_allowed(c: &Ctx) -> bool {
    merged_portal_cfg(c).pointer("/allowTunnel") == Some(&Value::Bool(true))
}

static GLOBAL: RwLock<Option<Arc<InstallerPortal>>> = RwLock::new(None);

pub fn global() -> Option<Arc<InstallerPortal>> {
    GLOBAL.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Den Portal-Zustand holen und beim ersten Aufruf anlegen (Tests und `serve` teilen ihn).
pub fn ensure() -> Arc<InstallerPortal> {
    if let Some(g) = global() {
        return g;
    }
    let mut w = GLOBAL.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    if w.is_none() {
        *w = Some(Arc::new(InstallerPortal { client: PortalClient::new(), inner: Mutex::new(Inner::default()) }));
    }
    match w.as_ref() {
        Some(g) => Arc::clone(g),
        None => Arc::new(InstallerPortal { client: PortalClient::new(), inner: Mutex::new(Inner::default()) }),
    }
}

fn rand_bytes(n: usize) -> Vec<u8> {
    // Wie Node `crypto.randomBytes`: ohne Zufall des Systems keine Codes/Schlüssel (kein
    // vorhersagbarer Ersatz aus der Uhrzeit). Scheitert der Zufall auch beim zweiten Versuch,
    // ist das System kaputt; dann lieber abbrechen als einen erratbaren Kopplungscode ausgeben.
    let mut b = vec![0u8; n];
    if getrandom::fill(&mut b).is_err() && getrandom::fill(&mut b).is_err() {
        tracing::error!("installer portal: kein Systemzufall verfügbar, Abbruch");
        std::process::abort();
    }
    b
}

fn rand_hex(n: usize) -> String {
    hex::encode(rand_bytes(n))
}

/// Node `newPairingCode()`: 6 Ziffern.
fn new_pairing_code() -> String {
    // Gleichverteilt wie Node `crypto.randomInt(0, 1_000_000)`: Werte ab 4_294_000_000 verwerfen.
    let n = loop {
        let b = rand_bytes(4);
        let v = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        if v < 4_294_000_000 {
            break v % 1_000_000;
        }
    };
    format!("{n:06}")
}

fn hint_for(status: &str) -> Value {
    if status == "pending" { json!(HINT_PENDING) } else { Value::Null }
}

fn appliance_id(c: &Ctx) -> Option<String> {
    read_appliance_id(&c.paths.data_dir)
}

/// Die `installerPortal`-Sicht: gelesene Config überlagert mit zuletzt gespeicherten Feldern.
fn merged_portal_cfg(c: &Ctx) -> Value {
    let base = c.config.effective().get("installerPortal").cloned().unwrap_or(Value::Null);
    let ov = {
        let p = ensure();
        let mut st = lock(&p.inner);
        // Hat die Konfiguration den vorgemerkten Wert inzwischen übernommen, gilt wieder sie allein.
        st.overrides.retain(|k, v| base.get(k) != Some(v));
        st.overrides.clone()
    };
    let mut m = match base {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    for (k, v) in ov {
        m.insert(k, v);
    }
    Value::Object(m)
}

fn portal_enabled(c: &Ctx) -> bool {
    merged_portal_cfg(c).pointer("/enabled") == Some(&Value::Bool(true))
}

/// Node `issueUiToken`/CSRF-Gate: Bearer übernimmt, sonst der `uiToken` aus `GET /api/installer/settings`.
fn ui_ok(c: &Ctx, parts: &http::request::Parts, body: &Value) -> bool {
    has_valid_bearer(&parts.headers, &c.config.effective()) || c.ports.ui_nonce.check(body.get("uiToken").and_then(Value::as_str))
}

fn settings_json(c: &Ctx) -> Value {
    let cfg = merged_portal_cfg(c);
    let flag = |k: &str| cfg.pointer(&format!("/{k}")) == Some(&Value::Bool(true));
    json!({
        "ok": true,
        "enabled": flag("enabled"),
        "allowTunnel": flag("allowTunnel"),
        "allowUpdates": flag("allowUpdates"),
        "sessionTtlMin": cfg.pointer("/sessionTtlMin").and_then(Value::as_i64).unwrap_or(60),
        "uiToken": c.ports.ui_nonce.issue(),
    })
}

// ── Routen (routes-api.js:2964–3360; die `INSTALLER_DELEGATE`-Ziele sind Loopback-Delegierungen) ────────────────

/// Node `handleInstallerRequest`: `checkRateLimit` steht vor jedem Tor (Anmeldung, Kundenrouten, Delegierungen).
fn limited<F, Fut>(f: F) -> std::sync::Arc<dyn dvhub_core::http::Handler>
where
    F: Fn(Request, Ctx) -> Fut + Send + Sync + Copy + 'static,
    Fut: std::future::Future<Output = Response> + Send + 'static,
{
    handler(move |q: Request, c: Ctx| async move {
        if let Some(r) = crate::installer_rate::gate(&q, &c) {
            return r;
        }
        f(q, c).await
    })
}

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    // Zugriffsklassen wie `schema/routes.json`: nur Registrierung, Anmeldung und Info prüfen selbst
    // (Portal-Sitzung); Liste, Freigabe, Widerruf, Einstellungen und Kopplung sind Kundenrouten.
    let r = |m: Method, p: &'static str, a: AuthClass, h| RouteDef::new(crate::PACKAGE, m, PathMatch::Exact(p), a, h);
    let own = AuthClass::Installer;
    let lan = AuthClass::LanOrToken;
    let mut v = vec![
        r(Method::POST, "/api/installer/register", own, limited(register_route)),
        r(Method::POST, "/api/installer/login/challenge", own, limited(login_challenge_route)),
        r(Method::POST, "/api/installer/login", own, limited(login_route)),
        r(Method::GET, "/api/installer/list", lan, limited(list_route)),
        r(Method::POST, "/api/installer/confirm", lan, limited(confirm_route)),
        r(Method::POST, "/api/installer/revoke", lan, limited(revoke_route)),
        r(Method::GET, "/api/installer/settings", lan, limited(settings_get_route)),
        r(Method::POST, "/api/installer/settings", lan, limited(settings_post_route)),
        r(Method::POST, "/api/installer/client/pair", lan, limited(client_pair_route)),
        r(Method::GET, "/api/installer/client/status", lan, limited(client_status_route)),
        r(Method::POST, "/api/installer/client/disconnect", lan, limited(client_disconnect_route)),
        r(Method::GET, "/api/installer/info", own, limited(info_route)),
    ];
    // Falsche Methode auf Kundenrouten (Node: erst `checkAuth`, dann Portal aus → 503, sonst 405) …
    for (path, m) in [
        ("/api/installer/list", Method::POST),
        ("/api/installer/confirm", Method::GET),
        ("/api/installer/revoke", Method::GET),
        ("/api/installer/client/pair", Method::GET),
        ("/api/installer/client/status", Method::POST),
        ("/api/installer/client/disconnect", Method::GET),
    ] {
        v.push(r(m, path, lan, limited(wrong_method_route)));
    }
    // … und alles Übrige unter `/api/installer` (Node `handleInstallerRequest`: fällt auf das Sitzungs-Gate durch –
    // Portal aus 503 `installer_portal_disabled`, ohne Sitzung 401, sonst 404 `not_found`).
    for m in [Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
        v.push(r(m.clone(), "/api/installer", own, limited(unmatched_route)));
        v.push(RouteDef::new(crate::PACKAGE, m, PathMatch::Prefix("/api/installer/"), own, limited(unmatched_route)));
    }
    // A-P16-30…35: die `INSTALLER_DELEGATE`-Ziele als Loopback-Delegierungen (routes-api.js:2994–3001);
    // Gates (Portal/Sitzung/Lizenz) wie 3307–3331, Delegierung selbst in [`installer_delegate`].
    for (path, d) in installer_delegate::DELEGATES {
        // `d.method`/kopieren, bevor `d` in den Closure geht: `Method` ist nicht `Copy`, ein Move aus `d`
        // würde `d` nur teilweise verschieben und der Closure-Bindung entgegenstehen.
        let method = d.method.clone();
        let d = d.clone();
        // `Fn`-Closure: `d` darf nicht in das `async move` hinein verschoben werden (E0507),
        // sondern wird je Aufruf geklont (Compiler-Vorschlag).
        v.push(r(
            method,
            path,
            own,
            handler(move |q: Request, c: Ctx| {
                let value = d.clone();
                async move {
                    if let Some(r) = crate::installer_rate::gate(&q, &c) {
                        return r;
                    }
                    delegate_route(q, c, value).await
                }
            }),
        ));
    }
    v
}

async fn wrong_method_route(_req: Request, c: Ctx) -> Response {
    if !portal_enabled(&c) {
        return disabled();
    }
    err(405, "method_not_allowed")
}

async fn unmatched_route(req: Request, c: Ctx) -> Response {
    let (parts, _body) = req.into_parts();
    match session_gate(&c, &parts) {
        Err(r) => r,
        Ok(_) => err(404, "not_found"),
    }
}

// ── register (routes-api.js:3128–3146) ───────────────────────────────────────────────────────────────────────────

fn data_dir(c: &Ctx) -> &std::path::Path {
    &c.paths.data_dir
}

/// Node `installerErr`: Code = Meldung bis zum ersten `:`, Status aus `INSTALLER_ERR_STATUS`, sonst 500.
fn installer_err(code: &str) -> Response {
    err(installer_store::status_of(code), code)
}

/// Node `portal.applianceId()`: ohne Datei `unknown-appliance`.
fn appliance_id_or_unknown(c: &Ctx) -> String {
    appliance_id(c).unwrap_or_else(|| "unknown-appliance".to_string())
}

async fn register_route(req: Request, c: Ctx) -> Response {
    if !portal_enabled(&c) {
        return disabled();
    }
    let (_parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return body_error(&e),
    };
    let cert_v = body.get("cert").cloned().unwrap_or(Value::Null);
    let cert = to_js_string_or_empty(&cert_v);
    let parsed = if cert.trim().is_empty() {
        None
    } else {
        match parse_cert_pem(&cert) {
            Ok(p) => Some(p),
            // Konkreter Fehltext nur ins Log (Diagnose); die Antwort bleibt wie Node pauschal
            // `invalid_certificate` (installer-portal.js:55–61).
            Err(detail) => {
                // Node: `unsupported_key` (Schlüsseltyp ohne `asymmetricKeyType`), sonst `invalid_certificate`.
                let code = if detail.starts_with("unsupported_key") { "unsupported_key" } else { "invalid_certificate" };
                push_log(&c, "installer_auth_failed", json!({ "reason": code, "detail": detail }));
                return err(400, code);
            }
        }
    };
    let Some(parsed) = parsed else {
        push_log(&c, "installer_auth_failed", json!({ "reason": "invalid_certificate" }));
        return err(400, "invalid_certificate");
    };
    // Gültigkeitsfenster wie Node installer-portal.js:63–70.
    let now = c.clock.now_ms();
    if parsed.not_after_ms <= now {
        push_log(&c, "installer_auth_failed", json!({ "reason": "certificate_expired" }));
        return err(400, "certificate_expired");
    }
    if parsed.not_before_ms > now {
        push_log(&c, "installer_auth_failed", json!({ "reason": "certificate_not_yet_valid" }));
        return err(400, "certificate_not_yet_valid");
    }
    let id = rand_hex(8);
    let code = new_pairing_code();
    let portal = ensure();
    let _g = lock(&portal.inner);
    let r = installer_store::register(
        data_dir(&c),
        now,
        &parsed,
        body.get("name").unwrap_or(&Value::Null),
        body.get("company").unwrap_or(&Value::Null),
        &cert_v,
        &id,
        &code,
    );
    drop(_g);
    let (view, pairing, already) = match r {
        Ok(x) => x,
        Err(code) => return installer_err(&code),
    };
    if !already {
        push_log(
            &c,
            "installer_registered",
            json!({ "installerId": view["id"], "fingerprint": parsed.fingerprint.chars().take(16).collect::<String>() }),
        );
    }
    json_res(
        if already { 200 } else { 201 },
        &json!({
            "ok": true,
            "installerId": view["id"],
            "status": view["status"],
            "pairingCode": pairing.map_or(Value::Null, |s| json!(s)),
            "hint": hint_for(view["status"].as_str().unwrap_or("")),
            "installer": view,
        }),
    )
}

fn to_js_string_or_empty(v: &Value) -> String {
    if dvhub_config::js::truthy(Some(v)) { dvhub_config::js::to_js_string(Some(v)) } else { String::new() }
}

/// Node `signingKey()` (Schlüsseldatei im Datenordner, Zwischenspeicher im Zustand).
fn session_key(c: &Ctx) -> Vec<u8> {
    let portal = ensure();
    let mut st = lock(&portal.inner);
    installer_store::signing_key(data_dir(c), &mut st.signing_key, || rand_bytes(32))
}

// ── Challenge/Response-Login (routes-api.js:3148–3166, installer-portal.js `issueChallenge`/`verifyLogin`) ────────

async fn login_challenge_route(req: Request, c: Ctx) -> Response {
    if !portal_enabled(&c) {
        return disabled();
    }
    let (_parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return body_error(&e),
    };
    let id = to_js_string_or_empty(body.get("installerId").unwrap_or(&Value::Null));
    let Some(inst) = installer_store::get(data_dir(&c), &id) else { return installer_err("installer_not_found") };
    if inst.get("status").and_then(Value::as_str) != Some("active") {
        return installer_err("installer_not_active");
    }
    let now = c.clock.now_ms();
    if installer_store::cert_expired(&inst, now) {
        return installer_err("certificate_expired");
    }
    let challenge = {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand_bytes(24))
    };
    let portal = ensure();
    {
        let mut st = lock(&portal.inner);
        st.challenges.retain(|_, v| v.expires_at_ms > now);
        st.challenges.insert(id.clone(), Challenge { value: challenge.clone(), expires_at_ms: now + CHALLENGE_TTL_MS });
    }
    let aid = appliance_id_or_unknown(&c);
    // Hinweis wie Node: wortwörtliche `\n`-Sequenzen (Anzeige), die Signatur nutzt echte Zeilen.
    let hint = format!("{SIGNATURE_CONTEXT}\\n<applianceId>\\n{id}\\n<challenge>");
    json_res(
        200,
        &json!({ "ok": true, "challenge": challenge, "applianceId": aid, "expiresInMs": CHALLENGE_TTL_MS, "signaturePayloadHint": hint }),
    )
}

async fn login_route(req: Request, c: Ctx) -> Response {
    if !portal_enabled(&c) {
        return disabled();
    }
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return body_error(&e),
    };
    let id = to_js_string_or_empty(body.get("installerId").unwrap_or(&Value::Null));
    let challenge = to_js_string_or_empty(body.get("challenge").unwrap_or(&Value::Null));
    let signature = to_js_string_or_empty(body.get("signature").unwrap_or(&Value::Null));
    let now = c.clock.now_ms();
    let portal = ensure();
    // Einmalig: die Challenge wird auch bei Fehlern verbraucht (Node `challenges.delete` vor dem Vergleich).
    let pending = {
        let mut st = lock(&portal.inner);
        st.challenges.retain(|_, v| v.expires_at_ms > now);
        st.challenges.remove(&id)
    };
    let Some(pending) = pending else { return installer_err("challenge_unknown") };
    if !installer_store::ct_eq(pending.value.as_bytes(), challenge.as_bytes()) {
        return installer_err("challenge_mismatch");
    }
    let inst = installer_store::get(data_dir(&c), &id).filter(|i| i.get("status").and_then(Value::as_str) == Some("active"));
    let Some(inst) = inst else { return installer_err("installer_not_active") };
    if installer_store::cert_expired(&inst, now) {
        return installer_err("certificate_expired");
    }
    let aid = appliance_id_or_unknown(&c);
    let payload = installer_store::signature_payload(&aid, &id, &pending.value);
    let sig = node_base64(&signature);
    let ok = inst
        .get("certPem")
        .and_then(Value::as_str)
        .and_then(|p| parse_cert_pem(p).ok())
        .is_some_and(|cert| cert.verify(payload.as_bytes(), &sig));
    if !ok {
        push_log(&c, "installer_login_bad_signature", json!({ "installerId": id }));
        return installer_err("signature_invalid");
    }
    let ttl_ms = installer_store::session_ttl_ms(merged_portal_cfg(&c).get("sessionTtlMin"));
    let fp = inst.get("fingerprint").and_then(Value::as_str).unwrap_or("");
    let gen_ = inst.get("sessionGen").and_then(Value::as_i64).unwrap_or(0);
    let token = installer_store::sign_session_token(&session_key(&c), &id, fp, ttl_ms, now, gen_);
    installer_store::touch(data_dir(&c), now, &id);
    push_log_by(&c, "installer_login", json!({ "installerId": id }), &actor_context(&parts));
    json_res(
        200,
        &json!({ "ok": true, "sessionToken": token, "expiresAt": crate::jsdate::iso(now + ttl_ms), "installer": installer_store::public_view(&inst) }),
    )
}

// ── list / confirm / revoke (Kundenseite, routes-api.js:3168–3308) ───────────────────────────────────────────────

async fn list_route(_req: Request, c: Ctx) -> Response {
    let enabled = portal_enabled(&c);
    let installers = installer_store::list(data_dir(&c), c.clock.now_ms());
    json_res(200, &json!({ "ok": true, "enabled": enabled, "applianceId": appliance_id_or_unknown(&c), "installers": installers }))
}

async fn confirm_route(req: Request, c: Ctx) -> Response {
    // Node: Portal aus → 503 vor allem anderen; dann CSRF-Gate; erst danach die Prüfungen des Eintrags.
    if !portal_enabled(&c) {
        return disabled();
    }
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return body_error(&e),
    };
    if !ui_ok(&c, &parts, &body) {
        return csrf_fail();
    }
    let now = c.clock.now_ms();
    let portal = ensure();
    let r = {
        let _g = lock(&portal.inner);
        installer_store::confirm(
            data_dir(&c),
            now,
            body.get("installerId").unwrap_or(&Value::Null),
            body.get("pairingCode").unwrap_or(&Value::Null),
        )
    };
    match r {
        Err(code) => installer_err(&code),
        Ok((view, already)) => {
            if !already {
                push_log_by(&c, "installer_pairing_confirmed", json!({ "installerId": view["id"] }), &actor_context(&parts));
            }
            json_res(200, &json!({ "ok": true, "installer": view, "alreadyActive": already }))
        }
    }
}

async fn revoke_route(req: Request, c: Ctx) -> Response {
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return body_error(&e),
    };
    // Unbekannter Eintrag zuerst (Node-Antwort 404); Rust bleibt danach strenger als Node: Node verlangt für den
    // Widerruf kein CSRF-Token (nur das LAN-/Bearer-Gate).
    let wanted = to_js_string_or_empty(body.get("installerId").unwrap_or(&Value::Null));
    if !installer_store::load(data_dir(&c)).iter().any(|i| i.get("id").and_then(Value::as_str) == Some(wanted.as_str())) {
        return installer_err("installer_not_found");
    }
    if !ui_ok(&c, &parts, &body) {
        return csrf_fail();
    }
    let now = c.clock.now_ms();
    let portal = ensure();
    let r = {
        let _g = lock(&portal.inner);
        installer_store::revoke(data_dir(&c), now, body.get("installerId").unwrap_or(&Value::Null))
    };
    match r {
        Err(code) => installer_err(&code),
        Ok(view) => {
            push_log_by(&c, "installer_revoked", json!({ "installerId": view["id"] }), &actor_context(&parts));
            json_res(200, &json!({ "ok": true, "installer": view }))
        }
    }
}

// ── settings + CSRF-uiToken (routes-api.js:3157–3196) ────────────────────────────────────────────────────────────

async fn settings_get_route(_req: Request, c: Ctx) -> Response {
    json_res(200, &settings_json(&c))
}

/// Node `csrfFail()`.
fn csrf_fail() -> Response {
    json_res(
        403,
        &json!({
            "ok": false,
            "error": "ui_token_required",
            "detail": "Sicherheits-Token fehlt oder abgelaufen — Seite neu laden und erneut versuchen.",
        }),
    )
}

async fn settings_post_route(req: Request, c: Ctx) -> Response {
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return body_error(&e),
    };
    // Schalter im UI: installerPortal.{enabled,allowTunnel,allowUpdates}. Wirkt sofort, ohne Neustart.
    let mut patch = Map::new();
    for k in ["enabled", "allowTunnel", "allowUpdates"] {
        match body.get(k) {
            None => {}
            Some(Value::Bool(b)) => {
                patch.insert(k.into(), json!(b));
            }
            Some(_) => return err(400, &format!("{k}_must_be_boolean")),
        }
    }
    if patch.is_empty() {
        return err(400, "enabled_must_be_boolean");
    }
    // Nur Ausschalten ist privilegien-REDUZIEREND und geht immer (Kill-Switch). Freigaben für den Fernzugang erteilt der
    // Kunde, nicht der Support über den offenen Tunnel.
    let only_reducing = patch.values().all(|v| v == &Value::Bool(false));
    if !only_reducing {
        if let Some(r) = crate::web::deny_support_consent(&c, &parts, "installer_portal_grant") {
            return r;
        }
        if !ui_ok(&c, &parts, &body) {
            return csrf_fail();
        }
    }
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    c.config
        .clone()
        .with_edit_lock(async {
            let mut next = raw_config(&c);
            if let Some(m) = next.as_object_mut() {
                let o = ensure_obj(m, "installerPortal");
                for (k, v) in &patch {
                    o.insert(k.clone(), v.clone());
                }
            }
            if let Err(e) = config_writer().save_and_apply(&c, next).await {
                // storageErrorCode aus relay_sidecar (Ledger): stabiler Code im `detail`.
                let detail = installer_portal_client::storage_error_code_for(&e);
                push_log(&c, "installer_settings_save_failed", json!({ "detail": detail }));
                return json_res(500, &json!({ "ok": false, "error": "config_save_failed", "detail": detail }));
            }
            remember_saved(&c, &patch);
            // Ausschalten verwirft auch eine gerade laufende Kopplungs-Anfrage – deren Erfolg würde den Zugang sonst wieder
            // einschalten.
            if patch.get("enabled") == Some(&Value::Bool(false)) {
                installer_client::cancel_pending();
            }
            push_log_by(&c, "installer_portal_setting_changed", Value::Object(patch.clone()), &actor_context(&parts));
            let mut out = Map::new();
            out.insert("ok".into(), json!(true));
            out.extend(patch);
            json_res(200, &Value::Object(out))
        })
        .await
}

/// Gespeicherte Felder vormerken, falls der Speicherweg den neuen Stand nicht selbst veröffentlicht (Tests mit eigenem
/// Speicherweg): sonst überdeckte eine veraltete Vormerkung später eine Änderung der Konfiguration von anderer Stelle –
/// die Freigaben (`allowTunnel`, `allowUpdates`) hingen dann an einem alten „ja“.
fn remember_saved(c: &Ctx, patch: &Map<String, Value>) {
    let eff = c.config.effective();
    let p = ensure();
    let mut st = lock(&p.inner);
    for (k, v) in patch {
        if eff.pointer(&format!("/installerPortal/{k}")) == Some(v) {
            st.overrides.remove(k);
        } else {
            st.overrides.insert(k.clone(), v.clone());
        }
    }
}

// ── client/pair · client/status · client/disconnect (NAT-Modell) ─────────────────────────────────────────────────

async fn client_status_route(_req: Request, c: Ctx) -> Response {
    let st = installer_client::status(&c);
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    if let Value::Object(m) = st {
        out.extend(m);
    }
    // Node: `st.applianceId = portal.applianceId()` (ohne Datei `unknown-appliance`).
    out.insert("applianceId".into(), json!(appliance_id_or_unknown(&c)));
    json_res(200, &Value::Object(out))
}

/// Node `hints` des Kopplungspfads: Fehlercode → Status, sonst 502 bei Netz-/`claim_http_`-Fehlern, sonst 500.
fn pair_error_status(code: &str) -> u16 {
    match code {
        "portal_url_not_allowed" | "pairing_code_invalid" => 400,
        "appliance_id_missing" => 503,
        "pairing_not_found" => 404,
        "pairing_code_mismatch" => 403,
        "pairing_already_claimed" | "pairing_declined" | "pairing_cancelled" => 409,
        "pairing_code_expired" => 410,
        "pairing_locked" | "rate_limited" => 429,
        _ => {
            let l = code.to_lowercase();
            if code.contains("claim_http_") || ["fetch", "timeout", "econn", "enotfound"].iter().any(|n| l.contains(n)) { 502 } else { 500 }
        }
    }
}

async fn client_pair_route(req: Request, c: Ctx) -> Response {
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return body_error(&e),
    };
    if !ui_ok(&c, &parts, &body) {
        return csrf_fail();
    }
    // Portal-Kopplung darf der Fern-Support – aber nur, wenn der Kunde den Portal-Zugang schon eingeschaltet hat:
    // Einschalten und „Installateur darf Tunnel öffnen“ sind seine Einwilligung.
    let want_tunnel_grant = body.get("allowTunnel") == Some(&Value::Bool(true));
    if (!portal_enabled(&c) || (want_tunnel_grant && !installer_portal_tunnel_permitted(&c)))
        && let Some(r) = crate::web::deny_support_consent(&c, &parts, "installer_portal_grant")
    {
        return r;
    }
    let portal = ensure();
    let r = installer_client::claim(
        &c,
        &portal.client,
        body.get("portalUrl").unwrap_or(&Value::Null),
        body.get("pairingCode").unwrap_or(&Value::Null),
        body.get("name").unwrap_or(&Value::Null),
    )
    .await;
    let r = match r {
        Ok(r) => r,
        Err(msg) => return pair_failed(&c, &parts, &msg),
    };
    // Der Kunde hat die Kopplung selbst gestartet – das ist die Zustimmung zum Portal-Zugang. Ist der (ab Werk aus)
    // Schalter noch aus, schalten wir ihn jetzt ein, sonst würde der Client nie pollen. Der Haken „Installateur darf den
    // Tunnel öffnen“ im Kopplungsdialog: nur einschalten, nie stillschweigend ausschalten.
    let want_tunnel = want_tunnel_grant && !installer_portal_tunnel_permitted(&c);
    if !portal_enabled(&c) || want_tunnel {
        // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
        let failed: Option<Response> = c
            .config
            .clone()
            .with_edit_lock(async {
                let mut next = raw_config(&c);
                let mut set = Map::new();
                set.insert("enabled".into(), json!(true));
                if want_tunnel_grant {
                    set.insert("allowTunnel".into(), json!(true));
                }
                if let Some(m) = next.as_object_mut() {
                    let o = ensure_obj(m, "installerPortal");
                    for (k, v) in &set {
                        o.insert(k.clone(), v.clone());
                    }
                }
                if let Err(e) = config_writer().save_and_apply(&c, next).await {
                    return Some(pair_failed(&c, &parts, &e));
                }
                remember_saved(&c, &set);
                let mut d = set;
                d.insert("via".into(), json!("client_pair"));
                push_log_by(&c, "installer_portal_setting_changed", Value::Object(d), &actor_context(&parts));
                None
            })
            .await;
        if let Some(r) = failed {
            return r;
        }
    }
    json_res(200, &r)
}

/// Node `portal.permissions().allowTunnel === true`.
fn installer_portal_tunnel_permitted(c: &Ctx) -> bool {
    tunnel_allowed(c)
}

/// Node: `code = String(e.message || 'internal_error').split(':')[0]`, Protokoll `installer_portal_pair_failed`.
fn pair_failed(c: &Ctx, parts: &http::request::Parts, msg: &str) -> Response {
    let code = {
        let m = if msg.is_empty() { "internal_error" } else { msg };
        m.split(':').next().unwrap_or("internal_error").to_string()
    };
    push_log_by(c, "installer_portal_pair_failed", json!({ "error": code }), &actor_context(parts));
    json_res(pair_error_status(&code), &json!({ "ok": false, "error": code }))
}

async fn client_disconnect_route(_req: Request, c: Ctx) -> Response {
    let r = installer_client::disconnect(&c);
    json_res(if r["ok"] == true { 200 } else { 500 }, &r)
}

// ── Sitzungs-Gate, Delegierungen und info (routes-api.js:3105–3126, 3310–3375) ─────────────────────────────────

/// Node `installerSessionGate(req, res)`: Portal aus → 503, ungültige Sitzung → 401 (mit Protokolleintrag ohne Token),
/// sonst `touchSession` und der Eintrag des Installateurs.
fn session_gate(c: &Ctx, parts: &http::request::Parts) -> Result<Value, Response> {
    if !portal_enabled(c) {
        return Err(disabled());
    }
    let token = parts.headers.get("x-installer-session").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let now = c.clock.now_ms();
    let key = session_key(c);
    match installer_store::session_installer(data_dir(c), &key, &token, now) {
        Some(inst) => {
            if let Some(id) = inst.get("id").and_then(Value::as_str) {
                installer_store::touch(data_dir(c), now, id);
            }
            Ok(inst)
        }
        None => {
            // Node `req.url` (Pfad + Query).
            let req_url = parts.uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| parts.uri.path().to_string());
            push_log_by(c, "installer_auth_failed", json!({ "path": req_url }), &actor_context(parts));
            Err(err(401, "installer_session_invalid"))
        }
    }
}

/// Node `INSTALLER_DELEGATE` mit allen Gates (routes-api.js:3316–3367): Sitzung → Lizenz (Lizenz einspielen
/// ausgenommen; `INSTALLER_SUPPORT_ROUTES` mit `isSupportEligible`, sonst `isProActive`) → Kunden-Freigaben
/// (`allowTunnel`/`allowUpdates`) → Loopback-Aufruf.
async fn delegate_route(req: Request, c: Ctx, d: installer_delegate::Delegate) -> Response {
    let (parts, body_req) = req.into_parts();
    let inst = match session_gate(&c, &parts) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if !d.license_free {
        let allowed = match crate::license::global() {
            Some(s) => {
                if d.support_route {
                    s.is_support_eligible()
                } else {
                    s.is_pro_active()
                }
            }
            None => false,
        };
        if !allowed {
            return err(403, "license_required");
        }
    }
    // Eingreifende Aktionen brauchen eine eigene Kunden-Freigabe zusätzlich zur Kopplung.
    let installer_id = inst.get("id").cloned().unwrap_or(Value::Null);
    let cfg = merged_portal_cfg(&c);
    let flag = |k: &str| cfg.pointer(&format!("/{k}")) == Some(&Value::Bool(true));
    if d.path == "/api/support/tunnel/open" && !flag("allowTunnel") {
        push_log_by(&c, "installer_action_denied", json!({ "action": "tunnel_open", "installerId": installer_id }), &actor_context(&parts));
        return err(403, "tunnel_not_permitted");
    }
    // Über den Support-Tunnel eingehend darf die Öffnung nicht delegiert werden: die Markierung ginge in der
    // Loopback-Anfrage verloren und die Selbstverlängerung wäre möglich.
    if d.path == "/api/support/tunnel/open" && crate::web::is_support_tunnel(&parts.extensions) {
        push_log_by(&c, "support_tunnel_self_extend_denied", json!({ "via": "installer" }), &actor_context(&parts));
        return json_res(
            403,
            &json!({ "ok": false, "error": "support_tunnel_self_extend", "detail": "Über den Support-Tunnel lässt er sich nicht öffnen oder verlängern — das macht der Kunde." }),
        );
    }
    if d.path == "/api/admin/update/apply" && !flag("allowUpdates") {
        push_log_by(
            &c,
            "installer_action_denied",
            json!({ "action": "updates_apply", "installerId": installer_id }),
            &actor_context(&parts),
        );
        return err(403, "updates_not_permitted");
    }
    let method = parts.method.clone();
    // Host-Header der Eingangsanfrage spiegeln (Node ~3034–3036), damit die Host-Allowlist des eigenen Servers passt.
    let host = installer_delegate::host_of(&parts.headers, &c);
    let mut search = String::new();
    let mut body = None;
    if method == Method::GET {
        if let Some(q) = parts.uri.query() {
            search = format!("?{q}");
        }
    } else {
        match parse_body(Request::from_parts(parts, body_req)).await {
            Ok((_, b)) => {
                let mut out = if b.is_object() { b } else { json!({}) };
                // Tunnel-open verlangt Bearer ODER Tunnel-UI-Nonce: ein mitgeschickter `uiToken` wird entfernt; ohne
                // apiToken (tokenlose Installation) holen wir uns den Nonce in-process.
                if d.path == "/api/support/tunnel/open"
                    && let Some(m) = out.as_object_mut()
                {
                    m.remove("uiToken");
                    let token = c.config.effective().get("apiToken").cloned();
                    if !dvhub_config::js::truthy(token.as_ref())
                        && let Some(t) = crate::support_tunnel::global().map(|t| t.status()).and_then(|s| s.get("uiToken").cloned())
                    {
                        m.insert("uiToken".into(), t);
                    }
                }
                body = Some(out);
            }
            Err(e) => return body_error(&e),
        }
    }
    installer_delegate::delegate_to_internal(&c, &method, &host, d.path, &search, body.as_ref()).await
}

static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Prozess-/Dienst-Start festhalten (Node `process.uptime()`): der Dienst ruft es beim Start.
pub fn mark_started() {
    let _ = STARTED.get_or_init(std::time::Instant::now);
}

async fn info_route(req: Request, c: Ctx) -> Response {
    let (parts, _body) = req.into_parts();
    let inst = match session_gate(&c, &parts) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let channel =
        c.config.effective().get("updateChannel").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(json!("stable"));
    let uptime = STARTED.get_or_init(std::time::Instant::now).elapsed().as_secs_f64().round();
    json_res(
        200,
        &json!({
            "ok": true,
            "applianceId": appliance_id_or_unknown(&c),
            "app": dvhub_core::app_version::app_version(&c.paths.public_dir),
            "updateChannel": channel,
            "uptimeSec": dvhub_config::js::num(uptime),
            "installer": installer_store::public_view(&inst),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    /// END-Marker vor BEGIN-Marker darf nicht panicken (Release: abort).
    #[test]
    fn pem_end_vor_begin_ist_fehler_kein_panic() {
        let pem = "-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nAAAA\n";
        assert!(parse_cert_pem(pem).is_err());
        let pem2 = "-----END CERTIFICATE----------BEGIN CERTIFICATE-----";
        assert!(parse_cert_pem(pem2).is_err());
    }

    /// Tief verschachtelte SEQUENCEs (innerhalb 256 KiB) brauchen weder
    /// quadratischen Speicher noch Stack und werden als ungültig abgewiesen.
    #[test]
    fn tief_verschachteltes_asn1_wird_ohne_absturz_abgewiesen() {
        let mut d = vec![0x05u8, 0x00];
        for _ in 0..60_000 {
            let n = d.len();
            let mut v = vec![0x30u8, 0x83, (n >> 16) as u8, (n >> 8) as u8, n as u8];
            v.extend_from_slice(&d);
            d = v;
            if d.len() > 180_000 {
                break;
            }
        }
        let t = normalize_asn1_time_tags(&d);
        assert_eq!(t.len(), d.len());
        let b64 = base64::engine::general_purpose::STANDARD.encode(&d);
        let pem = format!("-----BEGIN CERTIFICATE-----\n{b64}\n-----END CERTIFICATE-----");
        assert!(parse_cert_pem(&pem).is_err());
    }
    use ed25519_dalek::{Signer, SigningKey};

    /// DER-TLV exakt wie `der` in `tests/installer_portal.rs` (inkl. Langform 0x81/0x82).
    fn der(tag: u8, body: &[u8]) -> Vec<u8> {
        let n = body.len();
        let mut v = Vec::with_capacity(n + 4);
        v.push(tag);
        if n < 0x80 {
            v.push(n as u8);
        } else {
            let mut bytes = Vec::new();
            let mut x = n;
            while x > 0 {
                bytes.push((x & 0xff) as u8);
                x >>= 8;
            }
            v.push(0x80 | bytes.len() as u8);
            bytes.reverse();
            v.append(&mut bytes);
        }
        v.extend_from_slice(body);
        v
    }

    fn der_oid(b: &[u8]) -> Vec<u8> {
        let mut v = vec![0x06u8, b.len() as u8];
        v.extend_from_slice(b);
        v
    }

    const ED25519_OID_T: [u8; 3] = [0x2b, 0x65, 0x70];
    const CN_OID_T: [u8; 3] = [0x55, 0x04, 0x03];

    /// Dasselbe Zertifikat wie `self_signed_cert` im Integrationstest (identische Bytes), optional ohne
    /// [0]-version und/oder mit [3]-extensions – Node `crypto.X509Certificate` prüft beides nicht strenger.
    fn cert_der(seed: [u8; 32], cn: &str, version: bool, extensions: bool) -> Vec<u8> {
        let sk = SigningKey::from_bytes(&seed);
        let vk = sk.verifying_key();
        let algid = der(0x30, &der_oid(&ED25519_OID_T));
        let name = |s: &str| {
            let atv = der(0x30, &[der_oid(&CN_OID_T), der(0x0c, s.as_bytes())].concat());
            der(0x30, &der(0x31, &atv))
        };
        let gtime = |s: &str| der(0x1b, s.as_bytes());
        let spki = der(0x30, &[algid.clone(), der(0x03, &[vec![0u8], vk.as_bytes().to_vec()].concat())].concat());
        let mut tbs_fields: Vec<u8> = Vec::new();
        if version {
            tbs_fields.extend_from_slice(&der(0xa0, &der(0x02, &[0x02])));
        }
        tbs_fields.extend_from_slice(&der(0x02, &[0x01]));
        tbs_fields.extend_from_slice(&algid);
        tbs_fields.extend_from_slice(&name(cn));
        tbs_fields.extend_from_slice(&der(0x30, &[gtime("20240101000000Z"), gtime("20340101000000Z")].concat()));
        tbs_fields.extend_from_slice(&name(cn));
        tbs_fields.extend_from_slice(&spki);
        if extensions {
            tbs_fields.extend_from_slice(&der(0xa3, &der(0x30, &[])));
        }
        let tbs = der(0x30, &tbs_fields);
        let sig = sk.sign(&tbs).to_bytes();
        der(0x30, &[tbs, algid, der(0x03, &[vec![0u8], sig.to_vec()].concat())].concat())
    }

    /// Zertifikat mit frei gewähltem SubjectPublicKeyInfo (Signatur wertlos: `parse_cert_pem` prüft sie nicht).
    fn cert_with_spki(spki: Vec<u8>) -> String {
        let algid = der(0x30, &der_oid(&ED25519_OID_T));
        let name = {
            let atv = der(0x30, &[der_oid(&CN_OID_T), der(0x0c, b"X")].concat());
            der(0x30, &der(0x31, &atv))
        };
        let gtime = |s: &str| der(0x1b, s.as_bytes());
        let tbs_fields = [
            der(0x02, &[0x01]),
            algid.clone(),
            name.clone(),
            der(0x30, &[gtime("20240101000000Z"), gtime("20340101000000Z")].concat()),
            name,
            spki,
        ]
        .concat();
        let tbs = der(0x30, &tbs_fields);
        der_to_pem(&der(0x30, &[tbs, algid, der(0x03, &[0u8; 65])].concat()))
    }

    fn spki_ec(curve_oid: &[u8], point: &[u8]) -> Vec<u8> {
        let alg = der(0x30, &[der_oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]), der_oid(curve_oid)].concat());
        der(0x30, &[alg, der(0x03, &[vec![0u8], point.to_vec()].concat())].concat())
    }

    const P256_OID: [u8; 8] = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    const P384_OID: [u8; 5] = [0x2b, 0x81, 0x04, 0x00, 0x22];

    fn spki_rsa(key_bits: &[u8]) -> Vec<u8> {
        let alg = der(0x30, &[der_oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01]), vec![0x05, 0x00]].concat());
        der(0x30, &[alg, der(0x03, &[vec![0u8], key_bits.to_vec()].concat())].concat())
    }

    /// Node (OpenSSL) lässt den Schlüssel nicht zu, wenn er sich nicht dekodieren lässt: `cert.publicKey` wirft,
    /// `keyType` bleibt leer, die Anmeldung antwortet `unsupported_key`. Komprimierte EC-Punkte nimmt Node an, `ring`
    /// prüft aber nur unkomprimierte: ein solches Zertifikat bekäme eine Registrierung, mit der nie eine Anmeldung
    /// gelingt – es wird deshalb gleich abgelehnt (docs/abweichungen/q-p16-installateur-red-test.md).
    #[test]
    fn schluessel_die_sich_nicht_anmelden_koennen_werden_bei_der_registrierung_abgelehnt() {
        let unsupported = |pem: String| parse_cert_pem(&pem).err().is_some_and(|e| e.starts_with("unsupported_key"));
        // EC: unkomprimiert (04 + 2×32 bzw. 2×48 Byte) wird angenommen, alles andere nicht.
        let mut p256 = vec![0x04u8];
        p256.extend_from_slice(&[7u8; 64]);
        assert!(matches!(parse_cert_pem(&cert_with_spki(spki_ec(&P256_OID, &p256))).map(|c| c.key), Ok(CertKey::EcP256(_))));
        let mut p384 = vec![0x04u8];
        p384.extend_from_slice(&[7u8; 96]);
        assert!(matches!(parse_cert_pem(&cert_with_spki(spki_ec(&P384_OID, &p384))).map(|c| c.key), Ok(CertKey::EcP384(_))));
        let mut komprimiert = vec![0x02u8];
        komprimiert.extend_from_slice(&[7u8; 32]);
        assert!(unsupported(cert_with_spki(spki_ec(&P256_OID, &komprimiert))), "komprimierter P-256-Punkt");
        let mut komprimiert384 = vec![0x03u8];
        komprimiert384.extend_from_slice(&[7u8; 48]);
        assert!(unsupported(cert_with_spki(spki_ec(&P384_OID, &komprimiert384))), "komprimierter P-384-Punkt");
        assert!(unsupported(cert_with_spki(spki_ec(&P256_OID, &[0x04, 1, 2, 3]))), "zu kurzer EC-Punkt");
        // RSA: nur eine echte RSAPublicKey-Struktur (SEQUENCE { n, e }) ist ein Schlüssel.
        let mut n = vec![0x00u8];
        n.extend_from_slice(&[0xc1u8; 128]);
        let rsa_ok = der(0x30, &[der(0x02, &n), der(0x02, &[0x01, 0x00, 0x01])].concat());
        assert!(matches!(parse_cert_pem(&cert_with_spki(spki_rsa(&rsa_ok))).map(|c| c.key), Ok(CertKey::Rsa(_))));
        assert!(unsupported(cert_with_spki(spki_rsa(&[0xde, 0xad, 0xbe, 0xef]))), "RSA-Schlüssel aus Müll");
        // Ed25519 mit falscher Länge: Node → unsupported_key, nicht invalid_certificate.
        let alg = der(0x30, &der_oid(&ED25519_OID_T));
        let ed_kurz = der(0x30, &[alg, der(0x03, &[vec![0u8], vec![1u8; 20]].concat())].concat());
        assert!(unsupported(cert_with_spki(ed_kurz)), "Ed25519 mit 20 Byte");
    }

    /// DER → PEM (derselbe Umweg wie `self_signed_cert` in `tests/installer_portal.rs`): PEM ist die
    /// Eingabe von [`parse_cert_pem`] – so bekommt es `register` den Wert aus dem Body.
    fn der_to_pem(der_bytes: &[u8]) -> String {
        let b64 = base64::engine::general_purpose::STANDARD.encode(der_bytes);
        let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
        for chunk in b64.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(chunk).expect("base64 ist ASCII"));
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
        pem
    }

    /// Der Vektor aus `tests/installer_portal.rs` (`self_signed_cert([1u8; 32], "Solar Installateure GmbH")`)
    /// über [`parse_cert_pem`] (`x509-cert` statt eigenem DER-Parser). War rot, solange `civil_to_ms`
    /// die Tage in Sekunden (× 86_400) statt ms (× 86_400_000) auswies: `not_after` fiel unter `NOW_MS`
    /// und `register` antwortete `invalid_certificate`.
    #[test]
    fn parse_cert_pem_ueber_den_integrationstest_vektor() {
        let der_bytes = cert_der([1u8; 32], "Solar Installateure GmbH", true, false);
        let parsed = parse_cert_pem(&der_to_pem(&der_bytes)).expect("DER wie Node `crypto.X509Certificate` parsebar");
        // `[1u8; 32]` ist der geheime Seed; der öffentliche Schlüssel ist dessen Ableitung.
        let vk = SigningKey::from_bytes(&[1u8; 32]).verifying_key().to_bytes();
        assert!(matches!(parsed.key, CertKey::Ed25519(k) if k == vk));
        assert_eq!(parsed.key_type, "ed25519");
        assert_eq!(parsed.fingerprint, hex::encode(Sha256::digest(&der_bytes)).to_uppercase(), "wie Node (Großbuchstaben)");
        // 2024-01-01T00:00:00Z bzw. 2034-01-01T00:00:00Z in ms; der Test (`NOW_MS` = 2025-01-01) liegt dazwischen.
        assert_eq!(parsed.not_before_ms, 1_704_067_200_000);
        assert_eq!(parsed.not_after_ms, 2_019_686_400_000);
        assert!(parsed.not_before_ms <= 1_735_689_600_000 && 1_735_689_600_000 < parsed.not_after_ms, "2025-01-01 liegt in der Gültigkeit");
    }

    /// Rust darf nicht strenger sein als Node: fehlendes [0]-version und vorhandene [3]-extensions parsen.
    #[test]
    fn parse_cert_pem_toleriert_wie_node_ohne_version_mit_extensions() {
        let ohne_version = cert_der([2u8; 32], "Zwei GmbH", false, false);
        assert!(parse_cert_pem(&der_to_pem(&ohne_version)).is_ok(), "[0] version fehlt – von Node akzeptiert, likewise hier");
        let mit_extensions = cert_der([3u8; 32], "Drei Solar", true, true);
        assert!(parse_cert_pem(&der_to_pem(&mit_extensions)).is_ok(), "[3] extensions vorhanden – von Node akzeptiert, likewise hier");
    }

    /// Diagnose: dasselbe Minimal-DER wie `self_signed_cert` in `tests/installer_portal.rs`
    /// (Zeilen 72–96, hier byte-identisch nachgebaut). `parse_cert_pem` trägt den
    /// Fehltext selbst: der Test panikt bei Rot mit dem konkreten Grund (inkl. Display des
    /// `x509_cert`-Dekodier-Fehlers) statt stumm `None` zu liefern. Die direkten
    /// `from_pem`/`from_der`-Aufrufe der früheren Diagnose entfallen, weil sie die Tag-Normalisierung
    /// (0x1b → 0x17/0x18) umgehen und der Beauftragte den temporären Debug-Test nach Grün verlangt hat.
    #[test]
    fn diagnose_certificate_aus_dem_integrationstest_vektor() {
        let der_bytes = cert_der([1u8; 32], "Solar Installateure GmbH", true, false);
        let pem = der_to_pem(&der_bytes);
        match parse_cert_pem(&pem) {
            Ok(p) => {
                // `[1u8; 32]` ist der geheime Seed; der öffentliche Schlüssel ist dessen Ableitung.
                let vk = SigningKey::from_bytes(&[1u8; 32]).verifying_key().to_bytes();
                assert!(matches!(p.key, CertKey::Ed25519(k) if k == vk));
                assert_eq!(p.fingerprint, hex::encode_upper(Sha256::digest(&der_bytes)), "wie Node (Großbuchstaben)");
            }
            Err(e) => panic!("DIAG parse_cert_pem FEHLER: {e}"),
        }
    }
}

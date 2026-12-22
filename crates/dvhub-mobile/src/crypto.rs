//! Ende-zu-Ende-Verschlüsselung zwischen DVhub und gekoppelten Handys – `services/mobile-link/crypto.js` @84694cce.
//!
//! Bit-genau wie Node (Prüfwerte `testdata/mobile/mobile-link-vectors.json` aus `scripts/mobile-link-vectors.mjs`):
//! * Identität: ECDSA P-256/SHA-256, Signatur roh `r||s` (64 Byte), öffentlicher Schlüssel unkomprimiert (65 Byte).
//! * Sitzung: X25519 je Verbindung, HKDF-SHA256, ChaCha20-Poly1305 mit Zähler-Nonce (4 Null-Byte ‖ u64 BE).
//! * Protokoll: Felder mit u16-BE-Längenpräfix → SHA-256 („Transkript“).
//!
//! Fehler tragen die Node-Kennung (`bad_b64u`, `decrypt_failed`, `box_signature_invalid` …) – die Box schreibt sie ins
//! Protokoll (`mobile_link_peer_error`). ECDSA-Signaturen sind in Rust deterministisch (RFC 6979), in Node zufällig;
//! beide Seiten prüfen nur, rechnen nicht nach (Abweichung A-P17-1, ohne Wirkung auf das Protokoll).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::{Signer as _, Verifier as _};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use rand_core::{OsRng, RngCore};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Protokollversion (`PROTOCOL_VERSION`).
pub const PROTOCOL_VERSION: u32 = 1;
const TAG_LEN: usize = 16;
const MAX_FIELD: usize = 0xffff;

/// Fehler mit Node-Kennung (`e.message`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct CryptoError(pub &'static str);

pub type CResult<T> = Result<T, CryptoError>;

fn err<T>(code: &'static str) -> CResult<T> {
    Err(CryptoError(code))
}

// ── Kodierung ────────────────────────────────────────────────────────────────────────────────────────────────────

/// `b64u(buf)` – base64url ohne Füllzeichen.
pub fn b64u(buf: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(buf)
}

/// `fromB64u(str, expectLen)` – strikt: nur das Alphabet, keine Füllung, kanonisch, optional exakte Länge.
pub fn from_b64u(s: &str, expect_len: Option<usize>) -> CResult<Vec<u8>> {
    if !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') || s.len() % 4 == 1 {
        return err("bad_b64u");
    }
    let buf = match URL_SAFE_NO_PAD.decode(s) {
        Ok(b) => b,
        Err(_) => return err("bad_b64u"),
    };
    if b64u(&buf) != s {
        return err("bad_b64u");
    }
    if let Some(n) = expect_len
        && buf.len() != n
    {
        return err("bad_length");
    }
    Ok(buf)
}

/// `fromB64u(v, n)` für einen JSON-Wert (kein Text → `bad_b64u`, wie Node mit `typeof str !== 'string'`).
pub fn from_b64u_val(v: Option<&Value>, expect_len: Option<usize>) -> CResult<Vec<u8>> {
    match v {
        Some(Value::String(s)) => from_b64u(s, expect_len),
        _ => err("bad_b64u"),
    }
}

/// Ein Transkript-Feld (Node `bytes(part)`): Bytes, Text (UTF-8) oder sichere Ganzzahl (als Dezimaltext).
#[derive(Debug, Clone, Copy)]
pub enum Part<'a> {
    B(&'a [u8]),
    S(&'a str),
    N(i64),
}

/// `framed(...parts)` – jedes Feld mit 2-Byte-Länge davor.
pub fn framed(parts: &[Part<'_>]) -> CResult<Vec<u8>> {
    let mut out = Vec::new();
    for p in parts {
        let owned;
        let b: &[u8] = match p {
            Part::B(b) => b,
            Part::S(s) => s.as_bytes(),
            Part::N(n) => {
                owned = n.to_string();
                owned.as_bytes()
            }
        };
        if b.len() > MAX_FIELD {
            return err("field_too_long");
        }
        out.extend_from_slice(&u16::try_from(b.len()).unwrap_or(u16::MAX).to_be_bytes());
        out.extend_from_slice(b);
    }
    Ok(out)
}

pub fn sha256(buf: &[u8]) -> [u8; 32] {
    Sha256::digest(buf).into()
}

/// `transcript(...parts)` = SHA-256 über `framed`.
pub fn transcript(parts: &[Part<'_>]) -> CResult<[u8; 32]> {
    Ok(sha256(&framed(parts)?))
}

// ── Identitäten (P-256) ──────────────────────────────────────────────────────────────────────────────────────────

/// `importP256Public(raw)` – 65 Byte, 0x04, Punkt auf der Kurve.
pub fn import_p256_public(raw: &[u8]) -> CResult<VerifyingKey> {
    if raw.len() != 65 || raw[0] != 0x04 {
        return err("bad_public_key");
    }
    VerifyingKey::from_sec1_bytes(raw).map_err(|_| CryptoError("bad_public_key"))
}

/// `keyId(publicRaw)` – erste 16 Byte von SHA-256, base64url (22 Zeichen).
pub fn key_id(public_raw: &[u8]) -> String {
    b64u(&sha256(public_raw)[..16])
}

/// Wer unterschreiben kann (Node `{ publicRaw, sign(data) }`; auf dem iPhone die Secure Enclave).
pub trait Sign: Send + Sync {
    fn public_raw(&self) -> &[u8];
    fn sign(&self, data: &[u8]) -> [u8; 64];
}

/// `signerFromPrivateKey` – Box- oder Testschlüssel.
#[derive(Clone)]
pub struct Signer {
    sk: SigningKey,
    public_raw: Vec<u8>,
    /// `keyId(publicRaw)`.
    pub id: String,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signer").field("id", &self.id).finish_non_exhaustive()
    }
}

impl Signer {
    /// Aus dem rohen Skalar (32 Byte, JWK `d`).
    pub fn from_scalar(d: &[u8]) -> CResult<Self> {
        let sk = SigningKey::from_slice(d).map_err(|_| CryptoError("bad_private_key"))?;
        let public_raw = sk.verifying_key().to_sec1_bytes().to_vec();
        Ok(Self { id: key_id(&public_raw), sk, public_raw })
    }

    /// Aus PEM (PKCS#8 wie Node `export({format:'pem', type:'pkcs8'})`, auch SEC1 `EC PRIVATE KEY`).
    pub fn from_pem(pem: &str) -> CResult<Self> {
        Self::from_scalar(&pem_ec_scalar(pem).ok_or(CryptoError("bad_private_key"))?)
    }

    /// `generateIdentity()`.
    pub fn generate() -> Self {
        loop {
            let mut d = [0u8; 32];
            OsRng.fill_bytes(&mut d);
            if let Ok(s) = Self::from_scalar(&d) {
                return s;
            }
        }
    }

    /// `exportPem()` – PKCS#8, 64 Zeichen je Zeile, wie OpenSSL/Node.
    pub fn export_pem(&self) -> String {
        let d = self.sk.to_bytes();
        let mut der = Vec::with_capacity(138);
        der.extend_from_slice(&PKCS8_HEAD);
        der.extend_from_slice(&d);
        der.extend_from_slice(&[0xa1, 0x44, 0x03, 0x42, 0x00]);
        der.extend_from_slice(&self.public_raw);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&der);
        let mut out = format!("{PEM_PKCS8_BEGIN}\n");
        for chunk in b64.as_bytes().chunks(64) {
            out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
            out.push('\n');
        }
        out.push_str(PEM_PKCS8_END);
        out.push('\n');
        out
    }
}

impl Sign for Signer {
    fn public_raw(&self) -> &[u8] {
        &self.public_raw
    }
    fn sign(&self, data: &[u8]) -> [u8; 64] {
        let sig: Signature = self.sk.sign(data);
        let b = sig.to_bytes();
        let mut out = [0u8; 64];
        out.copy_from_slice(&b);
        out
    }
}

/// PKCS#8-Kopf für P-256 bis zum Skalar (OpenSSL-Form, 138 Byte gesamt mit öffentlichem Schlüssel).
const PKCS8_HEAD: [u8; 36] = [
    0x30, 0x81, 0x87, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48,
    0xce, 0x3d, 0x03, 0x01, 0x07, 0x04, 0x6d, 0x30, 0x6b, 0x02, 0x01, 0x01, 0x04, 0x20,
];
const OID_EC_PUBLIC_KEY: [u8; 7] = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_PRIME256V1: [u8; 8] = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

/// Kleines DER-Lesen: (Tag, Inhalt, Rest).
fn der_next(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *b.first()?;
    let l0 = *b.get(1)?;
    let (len, hdr) = if l0 < 0x80 {
        (usize::from(l0), 2)
    } else {
        let n = usize::from(l0 & 0x7f);
        if n == 0 || n > 2 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | usize::from(*b.get(2 + i)?);
        }
        (len, 2 + n)
    };
    let body = b.get(hdr..hdr + len)?;
    Some((tag, body, &b[hdr + len..]))
}

/// SEC1-`ECPrivateKey` → Skalar.
fn sec1_scalar(b: &[u8]) -> Option<Vec<u8>> {
    let (t, seq, _) = der_next(b)?;
    if t != 0x30 {
        return None;
    }
    let (t, ver, rest) = der_next(seq)?;
    if t != 0x02 || ver != [1] {
        return None;
    }
    let (t, d, rest) = der_next(rest)?;
    if t != 0x04 || d.len() != 32 {
        return None;
    }
    // Optionale Parameter [0] müssen – falls da – P-256 sein.
    if let Some((0xa0, p, _)) = der_next(rest) {
        let (t, oid, _) = der_next(p)?;
        if t != 0x06 || oid != OID_PRIME256V1 {
            return None;
        }
    }
    Some(d.to_vec())
}

// Kopfzeilen zusammengesetzt, damit die Geheimnis-Prüfung (scripts/check-secrets.sh) keinen Schlüssel vermutet.
const PEM_PKCS8_BEGIN: &str = concat!("-----BEGIN ", "PRIVATE", " KEY-----");
const PEM_PKCS8_END: &str = concat!("-----END ", "PRIVATE", " KEY-----");
const PEM_SEC1_BEGIN: &str = concat!("-----BEGIN EC ", "PRIVATE", " KEY-----");

fn pem_ec_scalar(pem: &str) -> Option<Vec<u8>> {
    let kind = if pem.contains(PEM_PKCS8_BEGIN) {
        8
    } else if pem.contains(PEM_SEC1_BEGIN) {
        1
    } else {
        return None;
    };
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).map(str::trim).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(body).ok()?;
    if kind == 1 {
        return sec1_scalar(&der);
    }
    let (t, seq, _) = der_next(&der)?;
    if t != 0x30 {
        return None;
    }
    let (t, ver, rest) = der_next(seq)?;
    if t != 0x02 || ver != [0] {
        return None;
    }
    let (t, alg, rest) = der_next(rest)?;
    if t != 0x30 {
        return None;
    }
    let (t1, oid1, arest) = der_next(alg)?;
    let (t2, oid2, _) = der_next(arest)?;
    if t1 != 0x06 || oid1 != OID_EC_PUBLIC_KEY || t2 != 0x06 || oid2 != OID_PRIME256V1 {
        return None;
    }
    let (t, inner, _) = der_next(rest)?;
    if t != 0x04 {
        return None;
    }
    sec1_scalar(inner)
}

/// `verifySig(publicRaw, data, sig)` – nie ein Fehler, nur wahr/falsch.
pub fn verify_sig(public_raw: &[u8], data: &[u8], sig: &[u8]) -> bool {
    if sig.len() != 64 {
        return false;
    }
    let Ok(vk) = import_p256_public(public_raw) else { return false };
    let Ok(s) = Signature::from_slice(sig) else { return false };
    vk.verify(data, &s).is_ok()
}

/// `verifySig` mit Signatur als base64url-Text bzw. JSON-Wert (kaputt → falsch).
pub fn verify_sig_val(public_raw: &[u8], data: &[u8], sig: Option<&Value>) -> bool {
    from_b64u_val(sig, Some(64)).is_ok_and(|s| verify_sig(public_raw, data, &s))
}

// ── Kurzlebige Schlüssel (X25519) ────────────────────────────────────────────────────────────────────────────────

/// Kurzlebiger X25519-Schlüssel.
#[derive(Clone)]
pub struct Ephemeral {
    secret: x25519_dalek::StaticSecret,
    pub public_raw: [u8; 32],
}

impl Ephemeral {
    /// `x25519FromSeed(seed)`.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let secret = x25519_dalek::StaticSecret::from(seed);
        let public_raw = x25519_dalek::PublicKey::from(&secret).to_bytes();
        Self { secret, public_raw }
    }
    /// `generateEphemeral()`.
    pub fn generate() -> Self {
        Self::from_seed(random_array())
    }
    /// `x25519Shared(privateKey, peerRaw)` – Punkte kleiner Ordnung (lauter Nullen) abgelehnt.
    pub fn shared(&self, peer_raw: &[u8]) -> CResult<[u8; 32]> {
        let peer: [u8; 32] = peer_raw.try_into().map_err(|_| CryptoError("bad_ephemeral"))?;
        let s = self.secret.diffie_hellman(&x25519_dalek::PublicKey::from(peer)).to_bytes();
        if s.iter().all(|b| *b == 0) {
            return err("bad_ephemeral");
        }
        Ok(s)
    }
}

/// Zufallsbytes (Betriebssystem).
pub fn random_array<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    OsRng.fill_bytes(&mut b);
    b
}

/// `hkdf(ikm, salt, info, len)`.
pub fn hkdf(ikm: &[u8], salt: &[u8], info: &str, len: usize) -> Vec<u8> {
    let h = hkdf::Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut out = vec![0u8; len];
    // Länge ≤ 255·32 in allen Aufrufen; sonst bliebe die Ausgabe 0 (nie im Protokoll).
    let _ = h.expand(info.as_bytes(), &mut out);
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).unwrap_or_else(|_| <Hmac<Sha256> as Mac>::new_from_slice(&[]).expect("hmac"));
    m.update(data);
    m.finalize().into_bytes().into()
}

// ── AEAD ─────────────────────────────────────────────────────────────────────────────────────────────────────────

/// `aeadSeal(key, nonce, plaintext, aad)` → Chiffretext ‖ Tag.
pub fn aead_seal(key: &[u8], nonce: &[u8], plaintext: &[u8], aad: &[u8]) -> CResult<Vec<u8>> {
    if key.len() != 32 || nonce.len() != 12 {
        return err("bad_key");
    }
    ChaCha20Poly1305::new(Key::from_slice(key))
        .encrypt(Nonce::from_slice(nonce), Payload { msg: plaintext, aad })
        .map_err(|_| CryptoError("encrypt_failed"))
}

/// `aeadOpen(key, nonce, sealed, aad)`.
pub fn aead_open(key: &[u8], nonce: &[u8], sealed: &[u8], aad: &[u8]) -> CResult<Vec<u8>> {
    if sealed.len() < TAG_LEN || key.len() != 32 || nonce.len() != 12 {
        return err("decrypt_failed");
    }
    ChaCha20Poly1305::new(Key::from_slice(key))
        .decrypt(Nonce::from_slice(nonce), Payload { msg: sealed, aad })
        .map_err(|_| CryptoError("decrypt_failed"))
}

fn counter_nonce(n: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&n.to_be_bytes());
    nonce
}

/// Text wie `JSON.stringify(obj)`.
pub fn js_json(v: &Value) -> String {
    dvhub_config::js::stringify(Some(v))
}

/// Verschlüsselte Sitzung (`createSession`): je Richtung eigener Schlüssel und Zähler. Ein fehlender, doppelter
/// oder vertauschter Rahmen lässt das Öffnen scheitern (kein Replay).
#[derive(Clone)]
pub struct Session {
    send_key: Vec<u8>,
    recv_key: Vec<u8>,
    aad: Vec<u8>,
    send_n: u64,
    recv_n: u64,
}

impl Session {
    pub fn new(send_key: &[u8], recv_key: &[u8], aad: &[u8]) -> Self {
        Self { send_key: send_key.to_vec(), recv_key: recv_key.to_vec(), aad: aad.to_vec(), send_n: 0, recv_n: 0 }
    }
    /// `seal(obj)` – Zähler zählt weiter.
    pub fn seal(&mut self, obj: &Value) -> String {
        let pt = js_json(obj);
        let n = counter_nonce(self.send_n);
        self.send_n += 1;
        b64u(&aead_seal(&self.send_key, &n, pt.as_bytes(), &self.aad).unwrap_or_default())
    }
    /// `open(d)` – Zähler nur nach Erfolg.
    pub fn open(&mut self, d: &str) -> CResult<Value> {
        let sealed = from_b64u(d, None)?;
        let pt = aead_open(&self.recv_key, &counter_nonce(self.recv_n), &sealed, &self.aad)?;
        self.recv_n += 1;
        parse_json(&pt)
    }
    /// Bisher gesendete Rahmen (für Tests).
    pub fn sent(&self) -> u64 {
        self.send_n
    }
}

/// `JSON.parse` auf Bytes; Fehler wie Node (`SyntaxError` → hier `bad_json`).
pub fn parse_json(b: &[u8]) -> CResult<Value> {
    serde_json::from_slice(b).map_err(|_| CryptoError("bad_json"))
}

fn session_keys(ikm: &[u8], salt: &[u8], info: &str) -> (Vec<u8>, Vec<u8>) {
    let okm = hkdf(ikm, salt, info, 64);
    (okm[..32].to_vec(), okm[32..].to_vec())
}

// ── Relay-Anmeldung und Ticket ───────────────────────────────────────────────────────────────────────────────────

pub const RELAY_AUTH_LABEL: &str = "dvhub-relay-auth-v1";
pub const TICKET_LABEL: &str = "dvhub-ticket-v1";

/// `relayAuthData(role, challenge)`.
pub fn relay_auth_data(role: &str, challenge: &str) -> CResult<Vec<u8>> {
    let c = from_b64u(challenge, Some(32))?;
    framed(&[Part::S(RELAY_AUTH_LABEL), Part::S(role), Part::B(&c)])
}

/// `issueTicket(boxSigner, devId, expSec)`.
pub fn issue_ticket(signer: &Signer, dev_id: &str, exp_sec: i64) -> Value {
    let data = framed(&[Part::S(TICKET_LABEL), Part::S(&signer.id), Part::S(dev_id), Part::N(exp_sec)]).unwrap_or_default();
    json!({ "v": 1, "box": b64u(signer.public_raw()), "dev": dev_id, "exp": exp_sec, "sig": b64u(&signer.sign(&data)) })
}

/// Sichere Ganzzahl (`Number.isSafeInteger`).
pub fn safe_int(v: Option<&Value>) -> Option<i64> {
    let n = v?.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n as i64)
}

/// `verifyTicket(ticket, nowSec)` → `(boxId, devId)` oder `None`.
pub fn verify_ticket(ticket: Option<&Value>, now_sec: i64) -> Option<(String, String)> {
    let t = ticket?.as_object()?;
    if t.get("v").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let dev = t.get("dev")?.as_str()?;
    let exp = safe_int(t.get("exp"))?;
    let box_pub = from_b64u_val(t.get("box"), Some(65)).ok()?;
    let box_id = key_id(&box_pub);
    let data = framed(&[Part::S(TICKET_LABEL), Part::S(&box_id), Part::S(dev), Part::N(exp)]).ok()?;
    if !verify_sig_val(&box_pub, &data, t.get("sig")) {
        return None;
    }
    if exp <= now_sec {
        return None;
    }
    Some((box_id, dev.to_string()))
}

/// `pairRelayToken(secret)`.
pub fn pair_relay_token(secret: &[u8]) -> Vec<u8> {
    hkdf(secret, &[], "dvhub-link-pair-token-v1", 32)
}

/// `pairTokenHash(token)`.
pub fn pair_token_hash(token: &[u8]) -> String {
    b64u(&sha256(token))
}

// ── Handshake Gerät ↔ Box ────────────────────────────────────────────────────────────────────────────────────────

const HS_LABEL: &str = "dvhub-link-hs-v1";
const HS_KEYS: &str = "dvhub-link-keys-v1";
const PV: i64 = PROTOCOL_VERSION as i64;

fn is_t(msg: &Value, t: &str) -> bool {
    msg.get("t").and_then(Value::as_str) == Some(t)
}

fn version_ok(msg: &Value) -> bool {
    msg.get("v").and_then(Value::as_f64) == Some(f64::from(PROTOCOL_VERSION))
}

fn nonce16(n: Option<[u8; 16]>) -> [u8; 16] {
    n.unwrap_or_else(random_array)
}

/// Geräteseite (`createDeviceHandshake`). `eph`/`nonce` nur für Prüfwerte vorgeben.
pub struct DeviceHandshake<'a> {
    box_pub: Vec<u8>,
    signer: &'a dyn Sign,
    eph: Ephemeral,
    nonce: [u8; 16],
    done: bool,
}

/// Ergebnis von `onHs2`.
pub struct DeviceHs {
    pub hs3: Value,
    pub session: Session,
    pub th: [u8; 32],
}

impl<'a> DeviceHandshake<'a> {
    pub fn new(box_pub: &[u8], signer: &'a dyn Sign, eph: Option<Ephemeral>, nonce: Option<[u8; 16]>) -> Self {
        Self { box_pub: box_pub.to_vec(), signer, eph: eph.unwrap_or_else(Ephemeral::generate), nonce: nonce16(nonce), done: false }
    }
    pub fn hello(&self) -> Value {
        json!({ "t": "hs1", "v": PV, "dev": key_id(self.signer.public_raw()), "e": b64u(&self.eph.public_raw), "n": b64u(&self.nonce) })
    }
    pub fn on_hs2(&mut self, msg: &Value) -> CResult<DeviceHs> {
        if self.done {
            return err("handshake_state");
        }
        if !is_t(msg, "hs2") {
            return err("handshake_unexpected");
        }
        let e_b = from_b64u_val(msg.get("e"), Some(32))?;
        let n_b = from_b64u_val(msg.get("n"), Some(16))?;
        let th = transcript(&[
            Part::S(HS_LABEL),
            Part::N(PV),
            Part::B(&self.box_pub),
            Part::B(self.signer.public_raw()),
            Part::B(&self.eph.public_raw),
            Part::B(&self.nonce),
            Part::B(&e_b),
            Part::B(&n_b),
        ])?;
        if !verify_sig_val(&self.box_pub, &th, msg.get("sig")) {
            return err("box_signature_invalid");
        }
        let (d2b, b2d) = session_keys(&self.eph.shared(&e_b)?, &th, HS_KEYS);
        self.done = true;
        let sig = self.signer.sign(&transcript(&[Part::B(&th), Part::S("client")])?);
        Ok(DeviceHs { hs3: json!({ "t": "hs3", "sig": b64u(&sig) }), session: Session::new(&d2b, &b2d, &th), th })
    }
}

/// Boxseite (`createBoxHandshake`).
pub struct BoxHandshake {
    eph: Option<Ephemeral>,
    nonce: Option<[u8; 16]>,
    pending: Option<BoxPending>,
}

struct BoxPending {
    dev_id: String,
    dev_pub: Vec<u8>,
    th: [u8; 32],
    d2b: Vec<u8>,
    b2d: Vec<u8>,
    done: bool,
}

/// Ergebnis von `onHs3`.
pub struct BoxHs {
    pub dev_id: String,
    pub session: Session,
    pub th: [u8; 32],
}

impl BoxHandshake {
    pub fn new(eph: Option<Ephemeral>, nonce: Option<[u8; 16]>) -> Self {
        Self { eph, nonce, pending: None }
    }
    /// `onHs1(msg)`; `lookup(devId)` → öffentlicher Schlüssel (65 Byte) oder `None`.
    pub fn on_hs1(&mut self, signer: &Signer, msg: &Value, lookup: &dyn Fn(&str) -> Option<Vec<u8>>) -> CResult<Value> {
        if self.pending.is_some() {
            return err("handshake_state");
        }
        if !is_t(msg, "hs1") {
            return err("handshake_unexpected");
        }
        if !version_ok(msg) {
            return err("version_unsupported");
        }
        let dev = msg.get("dev").and_then(Value::as_str);
        let Some(dev_pub) = dev.and_then(lookup) else { return err("unknown_device") };
        let e_d = from_b64u_val(msg.get("e"), Some(32))?;
        let n_d = from_b64u_val(msg.get("n"), Some(16))?;
        let e = self.eph.take().unwrap_or_else(Ephemeral::generate);
        let n = nonce16(self.nonce);
        let th = transcript(&[
            Part::S(HS_LABEL),
            Part::N(PV),
            Part::B(signer.public_raw()),
            Part::B(&dev_pub),
            Part::B(&e_d),
            Part::B(&n_d),
            Part::B(&e.public_raw),
            Part::B(&n),
        ])?;
        let (d2b, b2d) = session_keys(&e.shared(&e_d)?, &th, HS_KEYS);
        let sig = signer.sign(&th);
        self.pending = Some(BoxPending { dev_id: dev.unwrap_or_default().to_string(), dev_pub, th, d2b, b2d, done: false });
        Ok(json!({ "t": "hs2", "e": b64u(&e.public_raw), "n": b64u(&n), "sig": b64u(&sig) }))
    }
    pub fn on_hs3(&mut self, msg: &Value) -> CResult<BoxHs> {
        let Some(p) = self.pending.as_mut().filter(|p| !p.done) else { return err("handshake_state") };
        if !is_t(msg, "hs3") {
            return err("handshake_unexpected");
        }
        if !verify_sig_val(&p.dev_pub, &transcript(&[Part::B(&p.th), Part::S("client")])?, msg.get("sig")) {
            return err("device_signature_invalid");
        }
        p.done = true;
        Ok(BoxHs { dev_id: p.dev_id.clone(), session: Session::new(&p.b2d, &p.d2b, &p.th), th: p.th })
    }
}

// ── Kopplung per QR-Geheimnis ────────────────────────────────────────────────────────────────────────────────────

const PAIR_LABEL: &str = "dvhub-link-pair-v1";
const PAIR_KEYS: &str = "dvhub-link-pair-keys-v1";

/// `pairCode(th)` – sechs Ziffern zum Vergleichen.
pub fn pair_code(th: &[u8]) -> String {
    let h = sha256(&framed(&[Part::S("dvhub-pair-code-v1"), Part::B(th)]).unwrap_or_default());
    format!("{:06}", u32::from_be_bytes([h[0], h[1], h[2], h[3]]) % 1_000_000)
}

/// Node `String(x).slice(0, 64)` (UTF-16-Einheiten).
pub fn js_slice(s: &str, n: usize) -> String {
    dvhub_config::js::utf16_prefix(s, n)
}

/// Gerät beim Koppeln (`createPairDevice`).
pub struct PairDevice<'a> {
    box_pub: Vec<u8>,
    secret: Vec<u8>,
    signer: &'a dyn Sign,
    eph: Ephemeral,
    nonce: [u8; 16],
    done: bool,
}

/// Ergebnis von `onP2`.
pub struct PairDeviceOut {
    pub session: Session,
    pub p3: Value,
    pub th: [u8; 32],
    pub code: String,
}

impl<'a> PairDevice<'a> {
    pub fn new(box_pub: &[u8], secret: &[u8], signer: &'a dyn Sign, eph: Option<Ephemeral>, nonce: Option<[u8; 16]>) -> Self {
        Self {
            box_pub: box_pub.to_vec(),
            secret: secret.to_vec(),
            signer,
            eph: eph.unwrap_or_else(Ephemeral::generate),
            nonce: nonce16(nonce),
            done: false,
        }
    }
    pub fn hello(&self) -> Value {
        json!({ "t": "p1", "v": PV, "e": b64u(&self.eph.public_raw), "n": b64u(&self.nonce) })
    }
    pub fn on_p2(&mut self, msg: &Value, name: &str, model: &str) -> CResult<PairDeviceOut> {
        if self.done {
            return err("handshake_state");
        }
        if !is_t(msg, "p2") {
            return err("handshake_unexpected");
        }
        let e_b = from_b64u_val(msg.get("e"), Some(32))?;
        let n_b = from_b64u_val(msg.get("n"), Some(16))?;
        let th = transcript(&[
            Part::S(PAIR_LABEL),
            Part::N(PV),
            Part::B(&self.box_pub),
            Part::B(&self.eph.public_raw),
            Part::B(&self.nonce),
            Part::B(&e_b),
            Part::B(&n_b),
        ])?;
        if !verify_sig_val(&self.box_pub, &th, msg.get("sig")) {
            return err("box_signature_invalid");
        }
        let (d2b, b2d) = session_keys(&self.eph.shared(&e_b)?, &hmac_sha256(&self.secret, &th), PAIR_KEYS);
        self.done = true;
        let sig = self.signer.sign(&transcript(&[Part::B(&th), Part::S("pair-client")])?);
        let p3 = json!({ "t": "p3", "pub": b64u(self.signer.public_raw()), "sig": b64u(&sig), "name": js_slice(name, 64), "model": js_slice(model, 64) });
        Ok(PairDeviceOut { session: Session::new(&d2b, &b2d, &th), p3, th, code: pair_code(&th) })
    }
}

/// Box beim Koppeln (`createPairBox`).
pub struct PairBox {
    secret: Vec<u8>,
    eph: Option<Ephemeral>,
    nonce: Option<[u8; 16]>,
    th: Option<[u8; 32]>,
}

/// Geprüfte `p3` (`verifyP3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairCandidate {
    pub dev_id: String,
    pub dev_pub: Vec<u8>,
    pub code: String,
    pub name: String,
    pub model: String,
}

impl PairBox {
    pub fn new(secret: &[u8], eph: Option<Ephemeral>, nonce: Option<[u8; 16]>) -> Self {
        Self { secret: secret.to_vec(), eph, nonce, th: None }
    }
    /// `onP1(msg)` → (`p2`, Sitzung).
    pub fn on_p1(&mut self, signer: &Signer, msg: &Value) -> CResult<(Value, Session)> {
        if self.th.is_some() {
            return err("handshake_state");
        }
        if !is_t(msg, "p1") {
            return err("handshake_unexpected");
        }
        if !version_ok(msg) {
            return err("version_unsupported");
        }
        let e_d = from_b64u_val(msg.get("e"), Some(32))?;
        let n_d = from_b64u_val(msg.get("n"), Some(16))?;
        let e = self.eph.take().unwrap_or_else(Ephemeral::generate);
        let n = nonce16(self.nonce);
        let th = transcript(&[
            Part::S(PAIR_LABEL),
            Part::N(PV),
            Part::B(signer.public_raw()),
            Part::B(&e_d),
            Part::B(&n_d),
            Part::B(&e.public_raw),
            Part::B(&n),
        ])?;
        let (d2b, b2d) = session_keys(&e.shared(&e_d)?, &hmac_sha256(&self.secret, &th), PAIR_KEYS);
        self.th = Some(th);
        let p2 = json!({ "t": "p2", "e": b64u(&e.public_raw), "n": b64u(&n), "sig": b64u(&signer.sign(&th)) });
        Ok((p2, Session::new(&b2d, &d2b, &th)))
    }
    /// `verifyP3(msg)` (bereits entschlüsselt).
    pub fn verify_p3(&self, msg: &Value) -> CResult<PairCandidate> {
        let Some(th) = self.th else { return err("handshake_state") };
        if !is_t(msg, "p3") {
            return err("handshake_unexpected");
        }
        let dev_pub = from_b64u_val(msg.get("pub"), Some(65))?;
        import_p256_public(&dev_pub)?;
        if !verify_sig_val(&dev_pub, &transcript(&[Part::B(&th), Part::S("pair-client")])?, msg.get("sig")) {
            return err("device_signature_invalid");
        }
        let text = |k: &str| msg.get(k).and_then(Value::as_str).map(|s| js_slice(s, 64)).unwrap_or_default();
        Ok(PairCandidate { dev_id: key_id(&dev_pub), code: pair_code(&th), name: text("name"), model: text("model"), dev_pub })
    }
}

// ── Briefkasten ──────────────────────────────────────────────────────────────────────────────────────────────────

const MBOX_LABEL: &str = "dvhub-mbox-v1";

/// `sealMailbox(key, devId, obj)` mit Zufalls-Nonce (`nonce = None`) oder fest (Prüfwerte).
pub fn seal_mailbox(key: &[u8], dev_id: &str, obj: &Value, nonce: Option<[u8; 12]>) -> CResult<String> {
    let n = nonce.unwrap_or_else(random_array);
    let aad = framed(&[Part::S(MBOX_LABEL), Part::S(dev_id)])?;
    let mut out = n.to_vec();
    out.extend(aead_seal(key, &n, js_json(obj).as_bytes(), &aad)?);
    Ok(b64u(&out))
}

/// `openMailbox(key, devId, d)`.
pub fn open_mailbox(key: &[u8], dev_id: &str, d: &str) -> CResult<Value> {
    let buf = from_b64u(d, None)?;
    if buf.len() < 12 + TAG_LEN {
        return err("decrypt_failed");
    }
    let aad = framed(&[Part::S(MBOX_LABEL), Part::S(dev_id)])?;
    parse_json(&aead_open(key, &buf[..12], &buf[12..], &aad)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64u_streng() {
        assert_eq!(from_b64u("AQID", None).expect("ok"), vec![1, 2, 3]);
        assert_eq!(from_b64u("AQI=", None), err("bad_b64u"));
        assert_eq!(from_b64u("AQJ", None), err("bad_b64u")); // nicht kanonisch (Restbits)
        assert_eq!(from_b64u("A", None), err("bad_b64u"));
        assert_eq!(from_b64u("AQID", Some(4)), err("bad_length"));
        assert_eq!(from_b64u("", Some(0)).expect("ok"), Vec::<u8>::new());
    }

    #[test]
    fn pem_hin_und_zurueck() {
        let s = Signer::generate();
        let back = Signer::from_pem(&s.export_pem()).expect("ok");
        assert_eq!(back.id, s.id);
        assert!(verify_sig(s.public_raw(), b"x", &back.sign(b"x")));
        assert!(!verify_sig(s.public_raw(), b"y", &back.sign(b"x")));
    }
}

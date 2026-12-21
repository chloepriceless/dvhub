//! TLS-Prüfung für die MQTT-Clients (Transport, Hub, Kreuzprobe) wie Node `tls.connect` über rustls/ring (schon im
//! Baum): `rejectUnauthorized: false` nimmt jedes Zertifikat (Kanal bleibt verschlüsselt, Handshake-Signaturen werden
//! geprüft), `true` prüft gegen die Mozilla-Wurzeln (`webpki-roots`, wie Node ohne `ca`) und den Hostnamen bzw. die IP.
//! Fehler tragen den OpenSSL-Text, den Node meldet (`self-signed certificate`, `unable to verify the first
//! certificate`, …). Aus `dvhub-read/src/crosscheck_client.rs` hierher verschoben.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};
use std::sync::Arc;

/// DER: Tag, Inhalt, Rest.
fn der_tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = b.split_first()?;
    let (&l0, rest) = rest.split_first()?;
    let (len, rest) = if l0 < 0x80 {
        (usize::from(l0), rest)
    } else {
        let n = usize::from(l0 & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        (rest[..n].iter().fold(0usize, |a, x| (a << 8) | usize::from(*x)), &rest[n..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

/// Aussteller == Inhaber (Node `DEPTH_ZERO_SELF_SIGNED_CERT` prüft das am Blatt).
pub fn is_self_issued(cert: &[u8]) -> bool {
    let names = || -> Option<bool> {
        let (_, c, _) = der_tlv(cert)?;
        let (_, tbs, _) = der_tlv(c)?;
        let mut r = tbs;
        let (t, _, rest) = der_tlv(r)?;
        if t == 0xa0 {
            r = rest;
        }
        let (_, _, rest) = der_tlv(r)?; // Seriennummer
        let (_, _, rest) = der_tlv(rest)?; // Signatur-Algorithmus
        let (_, issuer, rest) = der_tlv(rest)?;
        let (_, _, rest) = der_tlv(rest)?; // Gültigkeit
        let (_, subject, _) = der_tlv(rest)?;
        Some(issuer == subject)
    };
    names().unwrap_or(false)
}

fn provider() -> Arc<CryptoProvider> {
    // ring ohne Post-Quanten-Schlüsseltausch (aws-lc nicht im Baum, wie dvhub-api); deshalb die veraltete Funktion.
    #[allow(deprecated)]
    Arc::new(rustls::crypto::ring::default_provider())
}

/// `rejectUnauthorized: false`: jedes Zertifikat, Handshake-Signaturen trotzdem geprüft.
#[derive(Debug)]
struct AcceptAny(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// `rejectUnauthorized: true`: Mozilla-Wurzeln; Fehler mit dem Node-Text (`rustls::Error::General`).
#[derive(Debug)]
struct NodeTexts(Arc<rustls::client::WebPkiServerVerifier>);

/// Node-Text eines Zertifikatsfehlers (OpenSSL-Meldungen, wie `tls.connect` sie wirft).
pub fn node_cert_text(e: &CertificateError, end_entity: &[u8], intermediates: usize, host: &str) -> String {
    // OpenSSL bricht beim Kettenbau ab, bevor es Zeit, CA-Kennzeichen oder Namen prüft: ein selbst ausgestelltes Blatt
    // ohne Zwischenzertifikat heißt immer `self-signed certificate` (`DEPTH_ZERO_SELF_SIGNED_CERT`).
    if intermediates == 0 && is_self_issued(end_entity) {
        return "self-signed certificate".into();
    }
    match e {
        CertificateError::UnknownIssuer if intermediates == 0 => "unable to verify the first certificate".into(),
        CertificateError::UnknownIssuer => "unable to get local issuer certificate".into(),
        CertificateError::Expired | CertificateError::ExpiredContext { .. } => "certificate has expired".into(),
        CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => "certificate is not yet valid".into(),
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
            let kind = if host.parse::<std::net::IpAddr>().is_ok() { "IP" } else { "Host" };
            format!("Hostname/IP does not match certificate's altnames: {kind}: {host}")
        }
        other => format!("{other:?}"),
    }
}

impl ServerCertVerifier for NodeTexts {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.0.verify_server_cert(end_entity, intermediates, server_name, ocsp, now).map_err(|e| match e {
            rustls::Error::InvalidCertificate(c) => {
                rustls::Error::General(node_cert_text(&c, end_entity, intermediates.len(), &server_name.to_str()))
            }
            e => e,
        })
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

pub fn tls_config(reject_unauthorized: bool) -> Result<Arc<rustls::ClientConfig>, String> {
    let p = provider();
    let verifier: Arc<dyn ServerCertVerifier> = if reject_unauthorized {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let v =
            rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), p.clone()).build().map_err(|e| e.to_string())?;
        Arc::new(NodeTexts(v))
    } else {
        Arc::new(AcceptAny(p.clone()))
    };
    let cfg = rustls::ClientConfig::builder_with_provider(p)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Text eines TLS-Fehlers (rustls steckt im `io::Error`).
pub fn tls_error_text(e: &std::io::Error) -> String {
    match e.get_ref().and_then(|x| x.downcast_ref::<rustls::Error>()) {
        Some(rustls::Error::General(t)) => t.clone(),
        Some(other) => other.to_string(),
        None => stream_text(e),
    }
}

pub fn stream_text(e: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::ConnectionReset => "read ECONNRESET".into(),
        K::BrokenPipe => "write EPIPE".into(),
        K::TimedOut => "read ETIMEDOUT".into(),
        _ => e.to_string(),
    }
}

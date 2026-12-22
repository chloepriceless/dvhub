//! Zertifikat merken und prüfen (TOFU, „trust on first use“) für die selbstsignierte HTTPS-Schnittstelle des LG ESS.
//!
//! * Beim **ersten** Kontakt nimmt DVhub das Zertifikat an, das das Gerät zeigt, und merkt sich seinen SHA-256-Fingerabdruck
//!   (über das DER des Blattzertifikats). Ab dann gilt **nur noch** dieses Zertifikat; ein anderes bricht den Handshake ab,
//!   bevor eine Anfrage (und damit das Passwort) hinausgeht. Gemerkt wird erst nach geprüfter Handshake-Signatur.
//! * Die Signatur des Handshakes wird immer geprüft (die Gegenstelle muss den Schlüssel zum Zertifikat besitzen), nur die
//!   Kette zu einer Wurzel nicht – die gibt es bei LG nicht.
//! * Vorgegeben (`lgEss.certSha256` in der Config) gilt der Fingerabdruck von Anfang an, ohne Lernen.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// Kennung im Fehlertext des Handshakes, an der der Client die Abweichung erkennt.
pub const MISMATCH_TAG: &str = "lgess_cert_mismatch:";

/// SHA-256 eines Zertifikats (DER) als 64 Hex-Zeichen, klein.
pub fn fingerprint_hex(der: &[u8]) -> String {
    Sha256::digest(der).iter().map(|b| format!("{b:02x}")).collect()
}

/// Fingerabdruck aus der Config normalisieren: Hex mit oder ohne Doppelpunkte/Leerzeichen, groß oder klein. `None`, wenn es
/// keine 64 Hex-Zeichen sind.
pub fn normalize(s: &str) -> Option<String> {
    let h: String = s.chars().filter(|c| !matches!(c, ':' | ' ' | '-')).collect::<String>().to_ascii_lowercase();
    (h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())).then_some(h)
}

/// Gemeinsamer Stand: der gültige Fingerabdruck (oder noch keiner) und ob er eben erst gelernt wurde.
#[derive(Debug, Default)]
pub struct PinState {
    pub pinned: Option<String>,
    /// Beim ersten Kontakt gezeigt, Signatur noch nicht geprüft.
    pub candidate: Option<String>,
    /// Beim letzten Handshake gelernt, noch nicht gespeichert.
    pub learned: Option<String>,
    /// Zuletzt gezeigter abweichender Fingerabdruck (für die Meldung).
    pub rejected: Option<String>,
}

/// Prüfer für rustls.
#[derive(Debug)]
pub struct PinVerifier {
    provider: Arc<CryptoProvider>,
    pub state: Arc<Mutex<PinState>>,
}

impl PinVerifier {
    pub fn new(provider: Arc<CryptoProvider>, state: Arc<Mutex<PinState>>) -> Self {
        Self { provider, state }
    }

    /// Die Gegenstelle besitzt den Schlüssel zum gezeigten Zertifikat: beim ersten Kontakt jetzt merken.
    fn signature_ok(&self, cert: &CertificateDer<'_>) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let shown = fingerprint_hex(cert.as_ref());
        if s.candidate.take().is_some_and(|c| c == shown) && s.pinned.is_none() {
            s.pinned = Some(shown.clone());
            s.learned = Some(shown);
        }
    }
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let got = fingerprint_hex(end_entity.as_ref());
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match s.pinned.clone() {
            Some(p) if p == got => Ok(ServerCertVerified::assertion()),
            Some(_) => {
                s.rejected = Some(got.clone());
                Err(rustls::Error::General(format!("{MISMATCH_TAG}{got}")))
            }
            None => {
                s.candidate = Some(got);
                Ok(ServerCertVerified::assertion())
            }
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
            .inspect(|_| self.signature_ok(cert))
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
            .inspect(|_| self.signature_ok(cert))
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Ablage der gelernten Fingerabdrücke: eine JSON-Datei `{ "pins": { "<host>:<port>": "<hex>" } }` im Datenordner.
#[derive(Debug, Clone)]
pub struct PinStore {
    pub file: PathBuf,
}

impl PinStore {
    pub fn new(file: impl Into<PathBuf>) -> Self {
        Self { file: file.into() }
    }

    /// Alle Einträge. Nur eine **fehlende** Datei gilt als leer (erster Kontakt); unlesbar, kaputt oder falsch aufgebaut ist ein
    /// Fehler – sonst würde ein schon gemerktes Gerät wie ein erster Kontakt behandelt und jedes Zertifikat angenommen.
    fn read_all(path: &Path) -> Result<serde_json::Map<String, serde_json::Value>, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(serde_json::Map::new()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: kein JSON ({e})", path.display()))?;
        let pins = v.get("pins").and_then(|p| p.as_object()).ok_or_else(|| format!("{}: Eintrag „pins“ fehlt", path.display()))?;
        if pins.values().any(|x| x.as_str().and_then(normalize).is_none()) {
            return Err(format!("{}: ungültiger Fingerabdruck", path.display()));
        }
        Ok(pins.clone())
    }

    /// Gemerkter Fingerabdruck für `key` (`host:port`); `Err`, wenn die Ablage nicht lesbar ist.
    pub fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(Self::read_all(&self.file)?.get(key).and_then(|v| v.as_str()).and_then(normalize))
    }

    /// Fingerabdruck für `key` speichern (atomar: temporäre Datei, dann umbenennen). Eine unlesbare Ablage wird nicht
    /// überschrieben.
    pub fn put(&self, key: &str, fp: &str) -> std::io::Result<()> {
        dvhub_types::disk::blocking(|| {
            let mut all = Self::read_all(&self.file).map_err(std::io::Error::other)?;
            all.insert(key.to_string(), fp.into());
            let text = serde_json::to_string_pretty(&serde_json::json!({ "pins": all })).unwrap_or_default();
            if let Some(dir) = self.file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.file.with_extension("json.tmp");
            std::fs::write(&tmp, text + "\n")?;
            std::fs::File::open(&tmp)?.sync_all()?;
            std::fs::rename(&tmp, &self.file)?;
            crate::lgess::sync_dir(&self.file);
            Ok(())
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn fingerabdruck_normalisieren() {
        let h = "EC:08:F0:28:AE:15:43:40:3D:36:63:47:3D:F1:F4:5C:82:9A:82:0D:B6:50:42:36:36:14:7C:09:22:EC:C6:F2";
        assert_eq!(normalize(h).unwrap(), "ec08f028ae1543403d3663473df1f45c829a820db650423636147c0922ecc6f2");
        assert!(normalize("abc").is_none());
        assert!(normalize(&"g".repeat(64)).is_none());
    }

    /// Ein gezeigtes Zertifikat allein genügt nicht: gemerkt wird es erst, wenn die Gegenstelle mit ihrer Signatur den Schlüssel
    /// dazu bewiesen hat (Gegenprüfung 21.12.2026, P3).
    #[test]
    fn ohne_gepruefte_signatur_wird_nichts_gemerkt() {
        #[allow(deprecated)]
        let p = Arc::new(rustls::crypto::ring::default_provider());
        let st = Arc::new(Mutex::new(PinState::default()));
        let v = PinVerifier::new(p, Arc::clone(&st));
        let cert = CertificateDer::from(vec![1u8, 2, 3]);
        let name = ServerName::try_from("127.0.0.1").unwrap();
        v.verify_server_cert(&cert, &[], &name, &[], UnixTime::since_unix_epoch(std::time::Duration::from_secs(1))).unwrap();
        let s = st.lock().unwrap();
        assert_eq!((&s.pinned, &s.learned), (&None, &None));
    }

    #[test]
    fn ablage_rundlauf() {
        let dir = std::env::temp_dir().join(format!("lgess-pin-{}", std::process::id()));
        let st = PinStore::new(dir.join("lgess_tls_pins.json"));
        assert_eq!(st.get("10.0.0.7:443").unwrap(), None);
        st.put("10.0.0.7:443", &"a".repeat(64)).unwrap();
        st.put("10.0.0.8:443", &"b".repeat(64)).unwrap();
        assert_eq!(st.get("10.0.0.7:443").unwrap().unwrap(), "a".repeat(64));
        assert_eq!(st.get("10.0.0.8:443").unwrap().unwrap(), "b".repeat(64));
        let _ = std::fs::remove_dir_all(dir);
    }
}

//! Asynchroner Client für die lokale HTTPS-Schnittstelle des LG ESS Home.
//!
//! * Anmeldung `PUT /v1/user/setting/login {"password"}` → `{"status":"success","auth_key"}` (Benutzerpasswort, meist die
//!   MAC-Adresse klein ohne Doppelpunkte). Lesen: `POST` mit `{"auth_key"}`. Abgelaufene Sitzung: HTTP 405 (evcc) oder
//!   `{"auth":"auth_key failed"}` (pyess) → einmal neu anmelden und die Anfrage wiederholen (das Gerät hat sie abgewiesen).
//! * **Ein** Schreibbefehl: `PUT /v1/user/setting/batt {"backupmode","backup_soc","autocharge"}` (alles Text, wie evcc).
//!   Im Nur-Lesen-Modus (`DVHUB_READ_ONLY=1`) geht er nie hinaus (nicht einmal eine Verbindung). Weitere Schreibbefehle
//!   (Betrieb Start/Stopp, Wintermodus, Uhrzeit) gibt es in diesem Client bewusst nicht.
//! * TLS mit gemerktem Zertifikat ([`super::pin`]). Jede Anfrage eine eigene Verbindung (`Connection: close`).
//! * Das Passwort und der Sitzungsschlüssel erscheinen weder in `Debug` noch in Fehlertexten.

use super::http;
use super::pin::{MISMATCH_TAG, PinState, PinStore, PinVerifier, normalize};
use crate::guard;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

/// Ein Geheimnis: zeigt sich nie in `Debug`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

/// Standardport (HTTPS).
pub const DEFAULT_PORT: u16 = 443;

/// Pfad des einzigen Schreibbefehls.
pub const BATT_PATH: &str = "/v1/user/setting/batt";
const LOGIN_PATH: &str = "/v1/user/setting/login";
const SYSTEMINFO_PATH: &str = "/v1/user/setting/systeminfo";

/// Verbindungsangaben.
#[derive(Debug, Clone)]
pub struct LgEssConfig {
    pub host: String,
    pub port: u16,
    pub password: Secret,
    /// Gesamtfrist je Anfrage (Verbindung, Handshake und Antwort zusammen).
    pub timeout: Duration,
    /// Vorgegebener Fingerabdruck (SHA-256 hex); geht vor der Ablage.
    pub pin: Option<String>,
    /// Ablage gelernter Fingerabdrücke; `None` = nur im Speicher.
    pub pin_store: Option<PinStore>,
}

/// Art eines Fehlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Connect,
    /// TLS-Handshake gescheitert (nicht wegen des Fingerabdrucks).
    Tls,
    /// Das Gerät zeigt ein anderes Zertifikat als das gemerkte.
    CertMismatch,
    /// Passwort abgelehnt.
    Auth,
    Timeout,
    Io,
    /// Antwort unbrauchbar (kein JSON, Felder fehlen, unerwarteter Status) oder ungültige Eingabe.
    Protocol,
    /// Das Gerät hat den Befehl abgelehnt (`status` ≠ `success`).
    Device,
    /// Nur-Lesen-Modus.
    ReadOnly,
}

/// Fehler des Clients (ohne Zugangsdaten im Text).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{msg}")]
pub struct LgEssError {
    pub kind: ErrorKind,
    pub msg: String,
    /// Der Schreibbefehl ging (vielleicht) auf den Draht. `false` = nachweislich nichts gesendet.
    pub maybe_sent: bool,
}

impl LgEssError {
    fn new(kind: ErrorKind, msg: impl Into<String>, maybe_sent: bool) -> Self {
        Self { kind, msg: msg.into(), maybe_sent }
    }
}

/// Die drei Akku-Einstellungen, die DVhub liest, sichert und schreibt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BattSettings {
    /// Backup-Modus (`backup_setting` / `backupmode`).
    pub backup_mode: bool,
    /// Backup-SoC in % (`backup_soc`): darunter entlädt der Akku nicht.
    pub backup_soc: u8,
    /// Aufladen vom Netz bis zum Backup-SoC (`auto_charge` / `autocharge`).
    pub auto_charge: bool,
}

impl BattSettings {
    /// Kurzform für Protokoll und Schreibereignis (ohne Geheimnisse).
    pub fn wire(&self) -> String {
        format!(
            "PUT {BATT_PATH} backupmode={} backup_soc={} autocharge={}",
            if self.backup_mode { "on" } else { "off" },
            self.backup_soc,
            u8::from(self.auto_charge)
        )
    }

    fn body(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("backupmode".into(), (if self.backup_mode { "on" } else { "off" }).into());
        m.insert("backup_soc".into(), self.backup_soc.to_string().into());
        m.insert("autocharge".into(), (if self.auto_charge { "1" } else { "0" }).into());
        m
    }
}

/// Auszug aus `systeminfo`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemInfo {
    pub pms_version: Option<String>,
    pub pms_build: Option<String>,
    pub model: Option<String>,
}

impl SystemInfo {
    /// Patch-Nummer hinter dem letzten Punkt (`10.05.7437` → 7437), wie evcc sie für die Freigabe (≥ 7430) liest.
    pub fn firmware_patch(&self) -> Option<u32> {
        let v = self.pms_version.as_deref()?.trim();
        let (_, last) = v.rsplit_once('.')?;
        (last.len() >= 4 && last.chars().all(|c| c.is_ascii_digit())).then(|| last.parse().ok()).flatten()
    }
}

/// An/aus aus der Antwort des Geräts (`"on"`/`"off"`, `"1"`/`"0"`, Zahl oder Wahrheitswert).
fn flag(v: Option<&Value>) -> Option<bool> {
    match v? {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => match n.as_f64() {
            Some(0.0) => Some(false),
            Some(1.0) => Some(true),
            _ => None,
        },
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "on" | "1" | "true" => Some(true),
            "off" | "0" | "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn percent(v: Option<&Value>) -> Option<u8> {
    let x = match v? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    (x.is_finite() && (0.0..=100.0).contains(&x)).then(|| x.round() as u8)
}

/// Akku-Einstellungen aus der Antwort von `POST /v1/user/setting/batt`. Fehlt eines der drei Felder (ältere Firmware ohne
/// Backup-Steuerung), ist das ein Fehler – ohne gesicherten Ist-Zustand steuert DVhub nicht.
pub fn parse_batt(v: &Value) -> Result<BattSettings, String> {
    let m = flag(v.get("backup_setting"));
    let s = percent(v.get("backup_soc"));
    let a = flag(v.get("auto_charge"));
    match (m, s, a) {
        (Some(backup_mode), Some(backup_soc), Some(auto_charge)) => Ok(BattSettings { backup_mode, backup_soc, auto_charge }),
        _ => {
            let missing: Vec<&str> = [("backup_setting", m.is_none()), ("backup_soc", s.is_none()), ("auto_charge", a.is_none())]
                .iter()
                .filter(|x| x.1)
                .map(|x| x.0)
                .collect();
            Err(format!("Akku-Einstellungen unvollständig oder unlesbar (fehlt: {}) – Firmware zu alt?", missing.join(", ")))
        }
    }
}

/// Der Client. Eine Sitzung (Schlüssel) je Client, Anfragen strikt nacheinander.
pub struct LgEssClient {
    cfg: LgEssConfig,
    pin: Arc<Mutex<PinState>>,
    tls: Arc<rustls::ClientConfig>,
    session: tokio::sync::Mutex<Option<String>>,
    /// Zertifikatsablage unlesbar (und kein fester Fingerabdruck): dann geht keine Verbindung hinaus.
    pin_store_error: Option<String>,
}

impl std::fmt::Debug for LgEssClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LgEssClient").field("host", &self.cfg.host).field("port", &self.cfg.port).finish_non_exhaustive()
    }
}

enum Outcome {
    Ok(Value),
    /// Sitzung abgelaufen/ungültig: das Gerät hat die Anfrage abgewiesen.
    Expired,
}

impl LgEssClient {
    pub fn new(cfg: LgEssConfig) -> Self {
        let key = format!("{}:{}", cfg.host, cfg.port);
        let fixed = cfg.pin.as_deref().and_then(normalize);
        let (stored, pin_store_error) = match (&fixed, cfg.pin_store.as_ref()) {
            (None, Some(s)) => match s.get(&key) {
                Ok(p) => (p, None),
                Err(e) => (None, Some(e)),
            },
            _ => (None, None),
        };
        let pinned = fixed.or(stored);
        let pin = Arc::new(Mutex::new(PinState { pinned, ..PinState::default() }));
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(PinVerifier::new(Arc::clone(&provider), Arc::clone(&pin)));
        #[allow(clippy::expect_used)]
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("TLS-Versionen des ring-Anbieters")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        Self { cfg, pin, tls: Arc::new(tls), session: tokio::sync::Mutex::new(None), pin_store_error }
    }

    pub fn config(&self) -> &LgEssConfig {
        &self.cfg
    }

    /// Der gültige Fingerabdruck (gemerkt oder vorgegeben), sonst `None` (noch kein Kontakt).
    pub fn pinned_fingerprint(&self) -> Option<String> {
        self.pin.lock().unwrap_or_else(PoisonError::into_inner).pinned.clone()
    }

    fn pin_key(&self) -> String {
        format!("{}:{}", self.cfg.host, self.cfg.port)
    }

    /// Eben gelernten Fingerabdruck ablegen – nach dem TLS-Handschlag, **vor** der ersten Anfrage (die das Passwort trägt).
    /// Scheitert das Speichern, geht nichts hinaus, und der nächste Versuch speichert erneut.
    fn store_learned(&self) -> Result<(), LgEssError> {
        let mut pin = self.pin.lock().unwrap_or_else(PoisonError::into_inner);
        if let (Some(fp), Some(store)) = (pin.learned.as_deref(), self.cfg.pin_store.as_ref()) {
            store.put(&self.pin_key(), fp).map_err(|e| {
                LgEssError::new(
                    ErrorKind::Io,
                    format!("LG ESS {}: Zertifikat nicht speicherbar ({e}) – nichts gesendet", self.pin_key()),
                    false,
                )
            })?;
            tracing::info!("LG ESS {}: Zertifikat gemerkt (SHA-256 {fp})", self.pin_key());
        }
        pin.learned = None;
        Ok(())
    }

    /// Nur den TLS-Handschlag: prüft bzw. merkt das Zertifikat ([`Self::pinned_fingerprint`]), ohne Anfrage und ohne Passwort.
    pub async fn learn_certificate(&self, to: Duration) -> Result<(), LgEssError> {
        self.connect(tokio::time::Instant::now() + to).await.map(drop)
    }

    /// Verbindung mit geprüftem und gespeichertem Zertifikat.
    async fn connect(&self, until: tokio::time::Instant) -> Result<tokio_rustls::client::TlsStream<TcpStream>, LgEssError> {
        let addr = format!("{}:{}", self.cfg.host, self.cfg.port);
        if let Some(e) = &self.pin_store_error {
            return Err(LgEssError::new(
                ErrorKind::CertMismatch,
                format!(
                    "LG ESS {addr}: gemerkte Zertifikate nicht lesbar ({e}) – nichts gesendet. Datei prüfen/löschen oder den \
                     Fingerabdruck unter lgEss.certSha256 eintragen."
                ),
                false,
            ));
        }
        let tcp = match tokio::time::timeout_at(until, TcpStream::connect(&addr)).await {
            Err(_) => return Err(LgEssError::new(ErrorKind::Timeout, format!("LG ESS {addr}: Verbindung: Zeitüberschreitung"), false)),
            Ok(Err(e)) => return Err(LgEssError::new(ErrorKind::Connect, format!("LG ESS {addr}: Verbindung: {e}"), false)),
            Ok(Ok(s)) => s,
        };
        let name = rustls::pki_types::ServerName::try_from(self.cfg.host.clone())
            .map_err(|_| LgEssError::new(ErrorKind::Connect, format!("LG ESS: ungültige Adresse {}", self.cfg.host), false))?;
        let conn = tokio_rustls::TlsConnector::from(Arc::clone(&self.tls));
        let tls = match tokio::time::timeout_at(until, conn.connect(name, tcp)).await {
            Err(_) => return Err(LgEssError::new(ErrorKind::Timeout, format!("LG ESS {addr}: TLS: Zeitüberschreitung"), false)),
            Ok(Err(e)) => {
                let t = crate::mqtt_tls::tls_error_text(&e);
                if let Some(got) = t.strip_prefix(MISMATCH_TAG) {
                    let want = self.pinned_fingerprint().unwrap_or_default();
                    return Err(LgEssError::new(
                        ErrorKind::CertMismatch,
                        format!(
                            "LG ESS {addr}: Zertifikat weicht vom gemerkten ab (gemerkt SHA-256 {want}, jetzt {got}) – nichts gesendet. \
                             Wurde das Gerät getauscht oder neu eingerichtet, den neuen Fingerabdruck unter lgEss.certSha256 eintragen."
                        ),
                        false,
                    ));
                }
                return Err(LgEssError::new(ErrorKind::Tls, format!("LG ESS {addr}: TLS: {t}"), false));
            }
            Ok(Ok(s)) => s,
        };
        self.store_learned()?;
        Ok(tls)
    }

    /// Eine Anfrage, eine Verbindung, zusammen höchstens `to`. `write` = Schreibbefehl (für `maybe_sent`).
    async fn exchange(&self, method: &str, path: &str, body: &Value, write: bool, to: Duration) -> Result<http::Response, LgEssError> {
        let until = tokio::time::Instant::now() + to;
        let addr = self.pin_key();
        let mut tls = self.connect(until).await?;
        let raw = serde_json::to_vec(body).unwrap_or_default();
        let req = http::build_request(method, &self.cfg.host, path, &raw);
        let io = async {
            tls.write_all(&req).await?;
            tls.flush().await?;
            http::read_response(&mut tls).await
        };
        let res = match tokio::time::timeout_at(until, io).await {
            Err(_) => return Err(LgEssError::new(ErrorKind::Timeout, format!("LG ESS {addr} {method} {path}: Zeitüberschreitung"), write)),
            Ok(Err(e)) => return Err(LgEssError::new(ErrorKind::Io, format!("LG ESS {addr} {method} {path}: {e}"), write)),
            Ok(Ok(r)) => r,
        };
        close(&mut tls, until).await;
        Ok(res)
    }

    async fn login(&self, to: Duration) -> Result<String, LgEssError> {
        if self.cfg.password.is_empty() {
            return Err(LgEssError::new(ErrorKind::Auth, "LG ESS: kein Passwort eingetragen (lgEss.password)", false));
        }
        let r = self.exchange("PUT", LOGIN_PATH, &json!({"password": self.cfg.password.expose()}), false, to).await?;
        let v: Value = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
        let status = v.get("status").and_then(Value::as_str).unwrap_or("");
        match (r.status, status, v.get("auth_key").and_then(Value::as_str)) {
            (200, "success", Some(k)) if !k.is_empty() => Ok(k.to_string()),
            (_, "password mismatched", _) => Err(LgEssError::new(ErrorKind::Auth, "LG ESS: Passwort abgelehnt", false)),
            // Kein Gerätetext in Meldungen: er könnte Zugangsdaten zurückspiegeln.
            (s, _, _) => Err(LgEssError::new(ErrorKind::Auth, format!("LG ESS: Anmeldung gescheitert (HTTP {s})"), false)),
        }
    }

    async fn once(
        &self,
        method: &str,
        path: &str,
        key: &str,
        extra: &Map<String, Value>,
        write: bool,
        to: Duration,
    ) -> Result<Outcome, LgEssError> {
        let mut body = Map::new();
        body.insert("auth_key".into(), key.into());
        body.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
        let r = self.exchange(method, path, &Value::Object(body), write, to).await?;
        if r.status == 405 || r.status == 401 {
            return Ok(Outcome::Expired);
        }
        let v: Value = serde_json::from_slice(&r.body).map_err(|_| {
            LgEssError::new(ErrorKind::Protocol, format!("LG ESS {method} {path}: Antwort ist kein JSON (HTTP {})", r.status), write)
        })?;
        if v.get("auth").and_then(Value::as_str) == Some("auth_key failed") {
            return Ok(Outcome::Expired);
        }
        if r.status != 200 {
            return Err(LgEssError::new(ErrorKind::Protocol, format!("LG ESS {method} {path}: HTTP {}", r.status), write));
        }
        Ok(Outcome::Ok(v))
    }

    /// Angemeldete Anfrage; bei abgelaufener Sitzung einmal neu anmelden und wiederholen.
    async fn authed(&self, method: &str, path: &str, extra: Map<String, Value>, write: bool) -> Result<Value, LgEssError> {
        let mut session = self.session.lock().await;
        for attempt in 0..2 {
            let key = match session.clone() {
                Some(k) => k,
                None => {
                    let k = self.login(self.cfg.timeout).await?;
                    *session = Some(k.clone());
                    k
                }
            };
            match self.once(method, path, &key, &extra, write, self.cfg.timeout).await? {
                Outcome::Ok(v) => return Ok(v),
                Outcome::Expired => {
                    *session = None;
                    if attempt == 1 {
                        break;
                    }
                }
            }
        }
        Err(LgEssError::new(ErrorKind::Auth, format!("LG ESS {method} {path}: Sitzung nach Neuanmeldung wieder abgewiesen"), false))
    }

    /// Akku-Einstellungen lesen (Backup-Modus, Backup-SoC, Aufladen vom Netz).
    pub async fn read_batt(&self) -> Result<BattSettings, LgEssError> {
        let v = self.authed("POST", BATT_PATH, Map::new(), false).await?;
        parse_batt(&v).map_err(|m| LgEssError::new(ErrorKind::Protocol, format!("LG ESS: {m}"), false))
    }

    /// Systeminfo lesen (Firmware für die Freigabe).
    pub async fn read_system_info(&self) -> Result<SystemInfo, LgEssError> {
        let v = self.authed("POST", SYSTEMINFO_PATH, Map::new(), false).await?;
        let s = |p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_string);
        Ok(SystemInfo { pms_version: s("/version/pms_version"), pms_build: s("/version/pms_build_date"), model: s("/pms/model") })
    }

    /// Der eine Schreibbefehl: alle drei Akku-Einstellungen in **einem** PUT (wie evcc): bei Bedarf anmelden, dann
    /// [`Self::set_batt_once`]. Keine Wiederholung – auch nicht nach abgewiesener Sitzung (der Aufrufer entscheidet).
    pub async fn set_batt(&self, s: &BattSettings) -> Result<(), LgEssError> {
        if s.backup_soc > 100 {
            return Err(LgEssError::new(ErrorKind::Protocol, format!("LG ESS: Backup-SoC {} außerhalb 0–100", s.backup_soc), false));
        }
        if guard::is_read_only() {
            guard::note_blocked_write(&format!("LG ESS {}", s.wire()));
            return Err(LgEssError::new(ErrorKind::ReadOnly, "LG ESS: Schreibzugriff im Lese-Modus abgelehnt (DVHUB_READ_ONLY=1)", false));
        }
        self.ensure_session().await?;
        self.set_batt_once(s).await
    }

    /// Anmelden, falls noch keine Sitzung besteht (vor dem Schreiben, **außerhalb** des Tors: nur Lesen/Anmelden).
    pub async fn ensure_session(&self) -> Result<(), LgEssError> {
        let mut session = self.session.lock().await;
        if session.is_none() {
            *session = Some(self.login(self.cfg.timeout).await?);
        }
        Ok(())
    }

    /// Vor einer Rückgabe: eine frisch bestätigte Sitzung (die LG-App kann den Schlüssel verworfen haben, und ein abgewiesener
    /// PUT wäre im Not-Halt der einzige Versuch). Eine bestehende Sitzung wird mit einer kleinen Lesung geprüft, sonst meldet
    /// sich DVhub neu an. Zusammen höchstens `to`; es wird nichts geschrieben.
    pub async fn refresh_session(&self, to: Duration) -> Result<(), LgEssError> {
        let run = async {
            let mut session = self.session.lock().await;
            if let Some(key) = session.clone() {
                match self.once("POST", SYSTEMINFO_PATH, &key, &Map::new(), false, to).await {
                    Ok(Outcome::Expired) => *session = None,
                    // Antwortet das Gerät, nur nicht brauchbar, liegt es nicht an der Sitzung.
                    Ok(Outcome::Ok(_)) => {}
                    Err(e) if e.kind == ErrorKind::Protocol => {}
                    Err(e) => return Err(e),
                }
            }
            if session.is_none() {
                *session = Some(self.login(to).await?);
            }
            Ok(())
        };
        tokio::time::timeout(to, run)
            .await
            .unwrap_or_else(|_| Err(LgEssError::new(ErrorKind::Timeout, "LG ESS: Anmeldung: Zeitüberschreitung", false)))
    }

    /// Genau **ein** PUT mit der bestehenden Sitzung – keine Anmeldung, keine Wiederholung, damit jeder Schreibversuch einzeln
    /// durchs Tor geht (Not-Halt dazwischen wirkt). Weist das Gerät die Sitzung ab, ist nichts angewendet: Fehler „nicht
    /// gesendet“, die Sitzung wird verworfen. Angenommen ist nur ein ausdrückliches `{"status":"success"}`; jede andere
    /// Antwort heißt „Ausgang unbekannt“ (das Gerät kann die Einstellung trotzdem übernommen haben).
    pub async fn set_batt_once(&self, s: &BattSettings) -> Result<(), LgEssError> {
        self.set_batt_within(s, self.cfg.timeout).await
    }

    /// Wie [`Self::set_batt_once`], mit eigener Frist (kürzer beim Beenden).
    pub async fn set_batt_within(&self, s: &BattSettings, to: Duration) -> Result<(), LgEssError> {
        if s.backup_soc > 100 {
            return Err(LgEssError::new(ErrorKind::Protocol, format!("LG ESS: Backup-SoC {} außerhalb 0–100", s.backup_soc), false));
        }
        if guard::is_read_only() {
            guard::note_blocked_write(&format!("LG ESS {}", s.wire()));
            return Err(LgEssError::new(ErrorKind::ReadOnly, "LG ESS: Schreibzugriff im Lese-Modus abgelehnt (DVHUB_READ_ONLY=1)", false));
        }
        let mut session = self.session.lock().await;
        let Some(key) = session.clone() else {
            return Err(LgEssError::new(ErrorKind::Auth, "LG ESS: keine Sitzung – nichts gesendet", false));
        };
        match self.once("PUT", BATT_PATH, &key, &s.body(), true, to).await? {
            Outcome::Expired => {
                *session = None;
                Err(LgEssError::new(ErrorKind::Auth, "LG ESS: Sitzung abgelaufen, Einstellung nicht angewendet – nichts gesendet", false))
            }
            Outcome::Ok(v) => match v.get("status").and_then(Value::as_str) {
                Some("success") => Ok(()),
                // Nur eine eindeutige Ablehnung gilt als „abgelehnt“ (dann hat der Befehl nicht gewirkt).
                Some(st @ ("fail" | "failed" | "failure" | "error")) => {
                    Err(LgEssError::new(ErrorKind::Device, format!("LG ESS: Akku-Einstellung abgelehnt (Status „{st}“)"), true))
                }
                // Ohne Gerätetext: die Antwort könnte Schlüssel oder Zugangsdaten zurückspiegeln.
                _ => Err(LgEssError::new(ErrorKind::Protocol, "LG ESS: Antwort ohne Erfolgsmeldung – Ausgang unbekannt", true)),
            },
        }
    }
}

/// Verbindung bis `until` schließen. Die Antwort ist schon da; ein Fehler dabei ändert nichts.
async fn close<S: tokio::io::AsyncWrite + Unpin>(s: &mut S, until: tokio::time::Instant) {
    let _ = tokio::time::timeout_at(until, s.shutdown()).await;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Gegenstelle, die das Schließen nie abschließt.
    struct Haengt;
    impl tokio::io::AsyncWrite for Haengt {
        fn poll_write(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>, b: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Ready(Ok(b.len()))
        }
        fn poll_flush(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Pending
        }
        fn poll_shutdown(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Pending
        }
    }

    #[tokio::test(start_paused = true)]
    async fn schliessen_haelt_die_gesamtfrist_ein() {
        let t = tokio::time::Instant::now();
        let to = Duration::from_secs(8);
        let r = tokio::time::timeout(Duration::from_secs(60), close(&mut Haengt, t + to)).await;
        assert!(r.is_ok() && t.elapsed() <= to + Duration::from_millis(5), "hängt {:?} statt höchstens {to:?}", t.elapsed());
    }

    #[test]
    fn felder_tolerant_lesen() {
        let b = parse_batt(&json!({"backup_setting": "on", "backup_soc": "35", "auto_charge": "0"})).unwrap();
        assert_eq!(b, BattSettings { backup_mode: true, backup_soc: 35, auto_charge: false });
        let b = parse_batt(&json!({"backup_setting": 0, "backup_soc": 80.4, "auto_charge": "on"})).unwrap();
        assert_eq!(b, BattSettings { backup_mode: false, backup_soc: 80, auto_charge: true });
        let e = parse_batt(&json!({"backup_setting": "vielleicht", "backup_soc": "120"})).unwrap_err();
        assert!(e.contains("backup_setting, backup_soc, auto_charge"), "{e}");
    }

    #[test]
    fn firmware_patch_wie_evcc() {
        let si = |v: &str| SystemInfo { pms_version: Some(v.into()), ..SystemInfo::default() };
        assert_eq!(si("10.05.7437").firmware_patch(), Some(7437));
        assert_eq!(si("10.05.6053").firmware_patch(), Some(6053));
        assert_eq!(si("10.05").firmware_patch(), None);
        assert_eq!(si("x").firmware_patch(), None);
        assert_eq!(SystemInfo::default().firmware_patch(), None);
    }

    #[test]
    fn kurzform_ohne_geheimnisse() {
        let w = BattSettings { backup_mode: true, backup_soc: 95, auto_charge: true }.wire();
        assert_eq!(w, "PUT /v1/user/setting/batt backupmode=on backup_soc=95 autocharge=1");
    }
}

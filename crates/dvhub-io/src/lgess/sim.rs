//! Simuliertes LG ESS (HTTPS auf 127.0.0.1, selbstsigniertes Zertifikat) für Tests – keine Gerätesoftware, nur die Teile der
//! Schnittstelle, die DVhub benutzt, so wie evcc (`lgpcs`), ioBroker (`lg-ess-home` 0.4.1) und pyess sie beschreiben:
//! Anmeldung, Akku-Einstellungen lesen/schreiben, Systeminfo. Abgelaufene Sitzungen meldet es wahlweise als HTTP 405 (evcc)
//! oder als `{"auth":"auth_key failed"}` (pyess).

use super::http;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

/// Zwei feste Testzertifikate (EC P-256, selbstsigniert, nur für Tests).
pub const CERTS: [(&[u8], &[u8]); 2] = [
    (include_bytes!("testcert/cert-a.der"), include_bytes!("testcert/key-a.der")),
    (include_bytes!("testcert/cert-b.der"), include_bytes!("testcert/key-b.der")),
];

/// Wie das Gerät eine abgelaufene Sitzung meldet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expiry {
    /// HTTP 405 (so wertet evcc es aus).
    Status405,
    /// HTTP 200 mit `{"auth":"auth_key failed"}` (so wertet pyess es aus).
    Body,
}

/// Zustand des simulierten Geräts.
#[derive(Debug, Clone)]
pub struct SimState {
    pub password: String,
    pub auth_key: Option<String>,
    pub logins: u32,
    /// `backup_setting` (an/aus).
    pub backup_mode: bool,
    pub backup_soc: u8,
    pub auto_charge: bool,
    pub pms_version: String,
    pub pms_build: String,
    /// Angekommene Akku-Schreibbefehle (Körper ohne `auth_key`).
    pub sets: Vec<Value>,
    /// Jede Anfrage: (Methode, Pfad).
    pub requests: Vec<(String, String)>,
    /// Angenommene TCP-Verbindungen.
    pub connections: u32,
    /// Nächste angemeldete Anfrage als abgelaufen behandeln.
    pub expire_next: bool,
    pub expiry: Expiry,
    /// `POST setting/batt` ohne die Backup-Felder beantworten (alte Firmware).
    pub old_batt_fields: bool,
    /// `PUT setting/batt` mit `{"status":"fail"}` ablehnen.
    pub reject_set: bool,
    /// Antwortkörper auf `PUT setting/batt` ersetzen (die Einstellung wird trotzdem übernommen).
    pub set_reply: Option<String>,
    /// Index des Zertifikats in [`CERTS`].
    pub cert: usize,
    /// `PUT setting/batt` mit „success“ beantworten, aber (noch) nicht übernehmen (Gerät übernimmt mit Verzug).
    pub ignore_set: bool,
    /// `POST setting/batt` mit HTTP 500 beantworten (Einstellungen nicht lesbar).
    pub fail_batt_read: bool,
}

impl Default for SimState {
    fn default() -> Self {
        Self {
            password: "example-lg-pw-0a1b".into(),
            auth_key: None,
            logins: 0,
            backup_mode: true,
            backup_soc: 20,
            auto_charge: false,
            pms_version: "10.05.7437".into(),
            pms_build: "2025-01-14 R2173".into(),
            sets: Vec::new(),
            requests: Vec::new(),
            connections: 0,
            expire_next: false,
            expiry: Expiry::Status405,
            old_batt_fields: false,
            reject_set: false,
            set_reply: None,
            cert: 0,
            ignore_set: false,
            fail_batt_read: false,
        }
    }
}

/// Laufendes simuliertes Gerät; endet mit `Drop`.
pub struct Sim {
    pub addr: SocketAddr,
    state: Arc<Mutex<SimState>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Sim {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Sim {
    pub fn lock(&self) -> MutexGuard<'_, SimState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// SHA-256 des Testzertifikats `i`.
pub fn cert_fingerprint(i: usize) -> String {
    super::pin::fingerprint_hex(CERTS[i].0)
}

fn server_config(i: usize) -> Arc<rustls::ServerConfig> {
    #[allow(deprecated)]
    let p = Arc::new(rustls::crypto::ring::default_provider());
    let (c, k) = CERTS[i];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(k.to_vec()));
    #[allow(clippy::expect_used)]
    let cfg = rustls::ServerConfig::builder_with_provider(p)
        .with_safe_default_protocol_versions()
        .expect("TLS-Versionen")
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(c.to_vec())], key)
        .expect("Testzertifikat");
    Arc::new(cfg)
}

/// Gerät auf 127.0.0.1 (freier Port) starten.
pub async fn start(state: SimState) -> std::io::Result<Sim> {
    let l = TcpListener::bind("127.0.0.1:0").await?;
    let addr = l.local_addr()?;
    let state = Arc::new(Mutex::new(state));
    let st = Arc::clone(&state);
    let task = tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = l.accept().await else { return };
            let st = Arc::clone(&st);
            tokio::spawn(async move {
                let cert = {
                    let mut s = st.lock().unwrap_or_else(PoisonError::into_inner);
                    s.connections += 1;
                    s.cert
                };
                let acc = tokio_rustls::TlsAcceptor::from(server_config(cert));
                let Ok(mut tls) = acc.accept(tcp).await else { return };
                let Ok((head, rest)) = http::read_head(&mut tls).await else { return };
                let Ok(body) = http::read_body(&mut tls, &head, rest).await else { return };
                let (status, out) = handle(&st, &head, &body);
                let reason = if status == 200 { "OK" } else { "Error" };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = tls.write_all(resp.as_bytes()).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    Ok(Sim { addr, state, task })
}

fn onoff(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

fn handle(st: &Arc<Mutex<SimState>>, head: &str, body: &[u8]) -> (u16, String) {
    let line = head.split("\r\n").next().unwrap_or("");
    let mut p = line.split_whitespace();
    let (method, path) = (p.next().unwrap_or("").to_string(), p.next().unwrap_or("").to_string());
    let req: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let mut s = st.lock().unwrap_or_else(PoisonError::into_inner);
    s.requests.push((method.clone(), path.clone()));
    if method == "PUT" && path == "/v1/user/setting/login" {
        if req.get("password").and_then(Value::as_str) != Some(s.password.as_str()) {
            return (200, json!({"status": "password mismatched"}).to_string());
        }
        s.logins += 1;
        let k = format!("sim-key-{}", s.logins);
        s.auth_key = Some(k.clone());
        return (200, json!({"status": "success", "auth_key": k, "role": "user"}).to_string());
    }
    let authed = s.auth_key.is_some() && req.get("auth_key").and_then(Value::as_str) == s.auth_key.as_deref();
    if !authed || s.expire_next {
        s.expire_next = false;
        s.auth_key = None;
        return match s.expiry {
            Expiry::Status405 => (405, "{}".into()),
            Expiry::Body => (200, json!({"auth": "auth_key failed"}).to_string()),
        };
    }
    match (method.as_str(), path.as_str()) {
        ("POST", "/v1/user/setting/batt") if s.fail_batt_read => (500, "{}".into()),
        ("POST", "/v1/user/setting/batt") => {
            let mut v = json!({"winter_setting": "off", "winter_status": "off", "alg_setting": "0", "safty_soc": "20"});
            if !s.old_batt_fields {
                v["backup_setting"] = onoff(s.backup_mode).into();
                v["backup_soc"] = s.backup_soc.to_string().into();
                v["auto_charge"] = (if s.auto_charge { "1" } else { "0" }).into();
            }
            (200, v.to_string())
        }
        ("POST", "/v1/user/setting/systeminfo") => (
            200,
            json!({"pms": {"model": "D010KE1N211", "serialno": "SIM", "ac_input_power": "10000", "ac_output_power": "10"},
                   "version": {"pms_version": s.pms_version, "pms_build_date": s.pms_build, "pcs_version": "LG SIM", "bms_version": "SIM"}})
            .to_string(),
        ),
        ("PUT", "/v1/user/setting/batt") => {
            let mut rec = req.clone();
            if let Some(o) = rec.as_object_mut() {
                o.remove("auth_key");
            }
            s.sets.push(rec);
            if s.reject_set {
                return (200, json!({"status": "fail"}).to_string());
            }
            if s.ignore_set {
                return (200, json!({"status": "success"}).to_string());
            }
            if let Some(m) = req.get("backupmode").and_then(Value::as_str) {
                s.backup_mode = m == "on";
            }
            if let Some(x) =
                req.get("backup_soc").and_then(|v| v.as_str().and_then(|t| t.parse::<u8>().ok()).or(v.as_u64().map(|n| n as u8)))
            {
                s.backup_soc = x;
            }
            if let Some(a) = req.get("autocharge").and_then(Value::as_str) {
                s.auto_charge = a == "1";
            }
            // Übernommen, aber ggf. mit seltsamer Antwort (Ausgang für DVhub unklar).
            if let Some(r) = s.set_reply.clone() {
                return (200, r);
            }
            (200, json!({"status": "success"}).to_string())
        }
        _ => (404, "{}".into()),
    }
}

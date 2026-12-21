//! HTTP-Senke: Sollwerte an Wallboxen und Geräte über HTTP (go-e/OpenEVSE `/api/set`, Shelly `Switch.Set`, evcc
//! `POST /api/loadpoints/…`, Keba/Warp/… – Node `services/wallbox/adapters.js` `request`, `devices/adapters/shelly-http.js`,
//! `evcc-integration.js` `postEmpty` @84694cce; dort noch Direktaufrufe außerhalb des Tors, `rt1-direct-writes.json`).
//!
//! Ein Ziel ist eine Vorlage aus Methode, URL und Rumpf; `{value}` wird durch den Wert ersetzt (ganze Zahlen ohne `.0`,
//! Schalter `true`/`false`). Die Senke kodiert selbst ([`crate::Sink::encode`]: `wire.method`, `wire.url`).
//!
//! Zustellung wie Node `classifySinkResult('http')`/`classifySinkError`: Antwort 2xx → `acked`; Verbindung nie
//! aufgebaut (abgelehnt, Name unbekannt) → `notSent`; alles andere (Zeitüberschreitung, Abbruch, Status ≠ 2xx) →
//! `unknown` – im Zweifel womöglich angekommen.

use super::{BoxFut, value_text};
use crate::{ReadBack, Sink, SinkError, WireOp};
use dvhub_record::write::EngValue;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Eine HTTP-Anfrage, wie die Senke sie stellt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub body: Option<String>,
    pub headers: Vec<(String, String)>,
    pub timeout_ms: Option<u64>,
}

/// Fehler des Transports.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    /// Verbindung nie aufgebaut (ECONNREFUSED, ENOTFOUND, EAI_AGAIN) – nachweislich nicht gesendet.
    #[error("nicht verbunden: {0}")]
    Connect(String),
    /// Nach dem Senden (Zeitüberschreitung, Abbruch) – Ausgang unbestimmt.
    #[error("{0}")]
    Other(String),
}

/// Ausgehendes HTTP ins LAN (Umsetzung: `dvhub_core::OutboundHttp`, P00/P08).
pub trait HttpTransport: Send + Sync + 'static {
    /// Statuscode der Antwort.
    fn request<'a>(&'a self, req: HttpRequest) -> BoxFut<'a, Result<u16, HttpError>>;
}

/// Ziel eines Punkts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpTarget {
    pub method: String,
    /// URL-Vorlage, `{value}` wird ersetzt (URL-kodiert).
    pub url: String,
    /// Rumpf-Vorlage, `{value}` wird ersetzt.
    pub body: Option<String>,
    pub headers: Vec<(String, String)>,
    pub timeout_ms: Option<u64>,
}

/// HTTP-Senke für ein Gerät.
pub struct HttpSink {
    targets: BTreeMap<String, HttpTarget>,
    transport: Arc<dyn HttpTransport>,
}

fn url_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl HttpSink {
    pub fn new(transport: Arc<dyn HttpTransport>) -> Self {
        Self { targets: BTreeMap::new(), transport }
    }

    pub fn with_target(mut self, point: &str, t: HttpTarget) -> Self {
        self.targets.insert(point.to_string(), t);
        self
    }

    /// Anfrage für Punkt und Wert (Vorlage ausgefüllt).
    pub fn request_for(&self, point: &str, v: &EngValue) -> Option<HttpRequest> {
        let t = self.targets.get(point)?;
        let text = value_text(v);
        Some(HttpRequest {
            method: t.method.clone(),
            url: t.url.replace("{value}", &url_escape(&text)),
            body: t.body.as_ref().map(|b| b.replace("{value}", &text)),
            headers: t.headers.clone(),
            timeout_ms: t.timeout_ms,
        })
    }
}

impl Sink for HttpSink {
    async fn write(&self, op: &WireOp) -> Result<(), SinkError> {
        let Some(req) = self.request_for(&op.point, &op.value) else {
            return Err(SinkError::NotSent(format!("kein HTTP-Ziel für {}", op.point)));
        };
        let req = HttpRequest { timeout_ms: op.timeout_ms.or(req.timeout_ms), ..req };
        match self.transport.request(req).await {
            Ok(s) if (200..300).contains(&s) => Ok(()),
            Ok(s) => Err(SinkError::Unknown(format!("HTTP {s}"))),
            Err(HttpError::Connect(m)) => Err(SinkError::NotSent(m)),
            Err(HttpError::Other(m)) => Err(SinkError::Unknown(m)),
        }
    }

    async fn read_back(&self, _device: &str, _point: &str) -> ReadBack {
        ReadBack::Unsupported
    }

    fn encode(&self, op: &mut WireOp) -> Result<(), String> {
        let Some(req) = self.request_for(&op.point, &op.value) else { return Err(format!("kein HTTP-Ziel für {}", op.point)) };
        op.wire.method = Some(req.method);
        op.wire.url = Some(req.url);
        Ok(())
    }
}

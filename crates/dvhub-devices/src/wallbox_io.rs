//! Gemeinsame Schicht der Wallbox-Treiber: die Schnittstelle eines Treibers ([`Charger`], Node „jede Methode liefert
//! `{ ok, error? }`“ in `services/wallbox/adapters.js`) und der Draht ([`WallboxIo`]).
//!
//! In Node sprechen die Treiber selbst HTTP (`node:http`) und Modbus (`transport.mbRequest`/`mbWrite*`); geschrieben
//! wird dort am Tor vorbei (`rt1-direct-writes.json`). In Rust geht jeder Treiber über [`WallboxIo`]: Lesen über den
//! Lese-Port, **Schreiben nur durchs Tor** (A12). Was das Tor noch nicht annimmt, wird abgewiesen – nichts geht auf den
//! Draht. Die Treiber bauen ihre Anfragen und werten Antworten aus wie Node; Tests setzen einen
//! aufzeichnenden Draht ein und vergleichen mit den Aufnahmen aus Node.

use async_trait::async_trait;
use dvhub_config::js;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_steps::StepOpts;

/// Eine HTTP-Anfrage eines Treibers (wie Node sie stellt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpCall {
    pub method: String,
    /// Volle URL (`http://host:port/pfad?abfrage`).
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub timeout_ms: u64,
    /// Ändert die Anfrage etwas an der Box (Tor)? go-e schreibt mit `GET /api/set`.
    pub write: bool,
}

/// Antwort auf eine HTTP-Anfrage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpReply {
    pub status: u16,
    pub body: String,
}

/// Ziel einer Modbus-Anfrage (Node `conn = { host, port, unitId, timeoutMs }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MbConn {
    pub host: String,
    pub port: u16,
    pub unit_id: u8,
    pub timeout_ms: u64,
}

/// Welche Modbus-Schreibarten der Transport kennt (Node `typeof t.mbWriteMultiple === 'function'` …).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MbCaps {
    pub single: bool,
    pub multiple: bool,
    pub coil: bool,
}

/// Der Draht eines Treibers.
#[async_trait]
pub trait WallboxIo: Send + Sync {
    /// Node `isReadOnlyMode()` (`DVHUB_READ_ONLY=1`) bzw. Tor im Nur-Lesen.
    fn read_only(&self) -> bool;
    /// Node `notHaltActive()`.
    fn halted(&self) -> bool;
    /// Wanduhr (ms) für die Schreib-Merker.
    fn now_ms(&self) -> f64;
    /// `Err` = Transportfehler (Text wie `e.message`).
    async fn http(&self, call: HttpCall) -> Result<HttpReply, String>;
    /// `None` = kein Modbus-Transport (Node `getTransport()` ohne `mbRequest`).
    fn modbus(&self) -> Option<MbCaps>;
    async fn mb_read(&self, c: &MbConn, fc: u8, address: u16, quantity: u16) -> Result<Vec<f64>, String>;
    async fn mb_write_single(&self, c: &MbConn, address: u16, value: f64) -> Result<(), String>;
    async fn mb_write_multiple(&self, c: &MbConn, address: u16, values: &[f64]) -> Result<(), String>;
    async fn mb_write_coil(&self, c: &MbConn, address: u16, on: bool) -> Result<(), String>;
    /// Schreiben über einen Weg ohne eigene Draht-Methode (OCPP-Aufruf, Wattpilot-WebSocket, EEBUS-Befehl): vorher
    /// beim Tor anfragen. `Err` = abgewiesen (Text für `{ ok: false, error }`), nichts wird gesendet.
    async fn permit_write(&self, _device: &str, _detail: &str) -> Result<(), String> {
        Ok(())
    }
}

pub type Io = Arc<dyn WallboxIo>;

/// Die Treiber-Schnittstelle (Node: Objekt mit `type`, `isConfigured`, `charge`, `stop`, `release`, `status` und den
/// optionalen `limit`, `unlimit`, `limitState`, `dvhubState`, `identity`, `setPhases`, `restoreCurrent`).
///
/// Ergebnisse sind JSON wie in Node (`{ ok, error?, … }`), damit die Aufnahmen 1:1 vergleichbar sind.
#[async_trait]
pub trait Charger: Send + Sync {
    fn kind(&self) -> &'static str;
    fn is_configured(&self) -> bool;
    async fn charge(&self, current_a: f64, o: &StepOpts) -> Value;
    async fn stop(&self, o: &StepOpts) -> Value;
    async fn release(&self) -> Value;
    /// `fresh` nur bei evcc (neu abfragen).
    async fn status(&self, fresh: bool) -> Value;
    /// Hat der Treiber diese optionale Methode (Node `typeof c.limit === 'function'`)?
    fn has(&self, _method: &str) -> bool {
        false
    }
    async fn limit(&self, _current_a: f64, _o: &StepOpts) -> Value {
        unsupported("limit")
    }
    async fn unlimit(&self, _orig_current_a: Option<f64>) -> Value {
        unsupported("unlimit")
    }
    async fn limit_state(&self, _limit_a: f64) -> Value {
        json!({"known": false})
    }
    async fn dvhub_state(&self, _current_as: &[f64]) -> Value {
        json!({"known": false})
    }
    /// Siehe `dvhub_core::ports::ChargerAdapter::halt_release` (nur mit `has("haltRelease")`).
    async fn halt_release(&self) -> Value {
        unsupported("haltRelease")
    }
    fn identity(&self) -> Option<String> {
        None
    }
    async fn set_phases(&self, _phases: u8) -> Value {
        unsupported("setPhases")
    }
    async fn restore_current(&self, _current_a: f64) -> Value {
        unsupported("restoreCurrent")
    }
}

pub type ChargerRef = Arc<dyn Charger>;

pub fn unsupported(m: &str) -> Value {
    json!({"ok": false, "error": format!("{m} unsupported")})
}

/// `READ_ONLY = { ok: false, error: 'read_only' }`.
pub fn read_only_res() -> Value {
    json!({"ok": false, "error": "read_only"})
}

pub fn ok() -> Value {
    json!({"ok": true})
}

pub fn err(msg: impl Into<String>) -> Value {
    json!({"ok": false, "error": msg.into()})
}

/// `res.ok === true`.
pub fn is_ok(v: &Value) -> bool {
    v.get("ok") == Some(&Value::Bool(true))
}

/// JS-Zahl als JSON (`null` für NaN/±∞ wie `JSON.stringify`).
pub fn n(x: f64) -> Value {
    js::num(x)
}

/// `Number(x)` eines JSON-Werts (fehlend = `undefined` → NaN).
pub fn num_of(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(v) => js::to_number(Some(v)),
    }
}

/// `Math.floor(Number(x))` mit Untergrenze 6 (Node `wholeAmps`).
pub fn whole_amps(a: f64) -> f64 {
    js_max(6.0, a.floor())
}

/// `Math.max(a, b)` (NaN gewinnt).
pub fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}

/// `Math.min(a, b)` (NaN gewinnt).
pub fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

/// `Math.max(...xs)` (leer = -∞).
pub fn js_max_of(xs: &[f64]) -> f64 {
    xs.iter().fold(f64::NEG_INFINITY, |m, &x| js_max(m, x))
}

/// `Math.round(x)` (halbe nach +∞).
pub fn js_round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    (x + 0.5).floor()
}

/// `String(x || '').trim()` eines Einstellungswerts.
pub fn setting_str(s: &Value, key: &str) -> String {
    let v = s.get(key);
    if !js::truthy(v) {
        return String::new();
    }
    js::trim(&js::to_js_string(v)).to_string()
}

/// `Number(s.key) || dflt`.
pub fn setting_num_or(s: &Value, key: &str, dflt: f64) -> f64 {
    let x = num_of(s.get(key));
    if x.is_nan() || x == 0.0 { dflt } else { x }
}

/// Unit-ID wie Node `unit >= lo && unit <= hi ? unit : dflt` (`Number(s.unitId)`).
pub fn unit_or(s: &Value, lo: f64, hi: f64, dflt: u8) -> u8 {
    let u = num_of(s.get("unitId"));
    if u >= lo && u <= hi { u as u8 } else { dflt }
}

/// Basic-Auth-Kopf (`'Basic ' + base64(user:pass)`).
pub fn basic_auth(user: &str, pass: &str) -> String {
    format!("Basic {}", base64(format!("{user}:{pass}").as_bytes()))
}

/// Base64 (Standard-Alphabet, mit Auffüllung).
pub fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let v = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(A[((v >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `JSON.parse(raw)`; `None` bei Fehler.
pub fn parse_json(raw: &str) -> Option<Value> {
    let mut v: Value = serde_json::from_str(raw).ok()?;
    js::normalize_numbers(&mut v);
    Some(v)
}

/// Host-Teil wie Node `String(host).trim().replace(/^https?:\/\//, '').replace(/\/.*$/, '')` → `(hostname, port)`.
pub fn host_port(host: &str, dflt_port: u16) -> (String, u16) {
    let mut s = js::trim(host).to_string();
    for p in ["http://", "https://"] {
        if s.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)) {
            s = s[p.len()..].to_string();
            break;
        }
    }
    if let Some(i) = s.find('/') {
        s.truncate(i);
    }
    let mut it = s.split(':');
    let hostname = it.next().unwrap_or("").to_string();
    let port = it.next().map(js::string_to_number).filter(|p| *p != 0.0 && p.is_finite()).map_or(dflt_port, |p| p as u16);
    (hostname, port)
}

/// Feste Wahrheit eines Werts: `x === true`.
pub use dvhub_types::jsvalue::is_true;

/// Objekt aus Paaren (Hilfe für Ergebnisse).
pub use dvhub_types::jsvalue::obj;

/// `e?.message || String(e)` für Treiberfehler.
pub fn err_text(e: &str) -> String {
    e.to_string()
}

/// HTTP an `host` (Node `http.request({ hostname, port: Number(port) || 80, path, method, headers })`).
pub async fn host_call(
    io: &Io,
    host: &str,
    method: &str,
    path: &str,
    headers: Vec<(String, String)>,
    body: Option<String>,
    timeout_ms: u64,
    write: bool,
) -> Result<HttpReply, String> {
    let (hostname, port) = host_port(host, 80);
    let call = HttpCall { method: method.into(), url: format!("http://{hostname}:{port}{path}"), headers, body, timeout_ms, write };
    io.http(call).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn helfer_wie_node() {
        assert_eq!(base64(b"admin:geheim"), "YWRtaW46Z2VoZWlt");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(whole_amps(9.7), 9.0);
        assert_eq!(whole_amps(3.0), 6.0);
        assert!(whole_amps(f64::NAN).is_nan());
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(host_port(" http://10.0.0.5:8080/x ", 80), ("10.0.0.5".into(), 8080));
        assert_eq!(host_port("box", 80), ("box".into(), 80));
        assert_eq!(js_max_of(&[]), f64::NEG_INFINITY);
    }
}

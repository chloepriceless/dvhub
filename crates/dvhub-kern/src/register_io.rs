//! Lesen am Wechselrichter für Rücklese-Prüfung, Sichern vor dem Sperren und Drift-Prüfung des Nulleinspeise-Deckels.
//!
//! Node liest dafür direkt am Transport (`transport.mbRequest({fc: 3|4, …})`, MQTT `transport.readPointSince`). Rust
//! schreibt nur über das Tor; **gelesen** wird über diesen Port, den der Transport (`dvhub-read`) bereitstellt. Ohne Verdrahtung
//! ([`NoReader`]) scheitert jedes Lesen mit [`NOT_WIRED`] – dann gilt, was Node bei einem Lesefehler tut (Sichern
//! scheitert → keine Sperre, Rücklese-Prüfung protokolliert `control_write_verify_error`).
//!
//! Fehlertexte folgen Node (`modbus exception <n> …`), damit die Ausnahmen-Erkennung (`isMissingRegisterError`,
//! `isModbusException`) gleich greift.

use async_trait::async_trait;
use dvhub_config::profile::WriteConf;
use serde_json::Value;

/// Fehlertext ohne verdrahteten Leser.
pub const NOT_WIRED: &str = "register_read_not_wired";

/// Ein Modbus-Lesewunsch (Node `{fc, host, port, unitId, address, quantity, timeoutMs}`).
#[derive(Debug, Clone, PartialEq)]
pub struct ReadReq {
    pub fc: u8,
    pub host: Value,
    pub port: Value,
    pub unit_id: Value,
    pub address: u16,
    pub quantity: u16,
    pub timeout_ms: Value,
}

#[async_trait]
pub trait RegisterReader: Send + Sync {
    /// Register lesen (FC 3/4). `Err` mit Node-Text (`modbus exception 2 …`, Zeitüberschreitung …).
    async fn read(&self, req: ReadReq) -> Result<Vec<u16>, String>;
    /// MQTT: kann der Transport einen Punkt nach dem Write zurücklesen (`readPointSince`)?
    fn supports_point_read(&self) -> bool {
        false
    }
    /// MQTT `readPointSince(target, sinceMs)` → Wert des Punkts, frühestens ab `since_ms` empfangen.
    async fn read_point_since(&self, _target: &str, _since_ms: i64) -> Result<f64, String> {
        Err(NOT_WIRED.into())
    }
}

/// Leser über den Port `ctx.ports.register_read` (`dvhub-read` setzt ihn). Vorgabe des Kerns.
///
/// Der Port wird je Aufruf frisch geholt (spät verdrahtet oder ersetzt gilt sofort). `PortError::NotYet` →
/// [`NOT_WIRED`]; sonst der Fehlertext des Anbieters (Node-Wortlaut, z. B. `modbus exception 2 …`).
pub struct PortReader(pub dvhub_core::ports::Ports);

fn port_err(e: dvhub_core::PortError) -> String {
    use dvhub_core::PortError as E;
    match e {
        E::NotYet(_) => NOT_WIRED.into(),
        E::Unavailable(s) | E::Other(s) => s,
        E::Rejected { code, message } => message.unwrap_or(code),
        E::Timeout => "timeout".into(),
    }
}

/// Node-Wert → Zahl (`Number(x)`), nur endliche nicht-negative Ganzzahlen.
fn uint_of(v: &Value) -> Option<u64> {
    let x = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    (x.is_finite() && x >= 0.0 && x.fract() == 0.0).then_some(x as u64)
}

/// [`ReadReq`] → Port-Anfrage. Ohne Host (`null`/leer) liest der Anbieter am konfigurierten Gerät.
pub fn port_request(req: &ReadReq) -> dvhub_core::ports::RegisterReadRequest {
    let host = req.host.as_str().map(str::trim).filter(|h| !h.is_empty());
    let port = uint_of(&req.port).and_then(|p| u16::try_from(p).ok()).unwrap_or(502);
    dvhub_core::ports::RegisterReadRequest {
        target: host.map(|h| dvhub_core::ports::RegisterTarget { host: h.to_string(), port }),
        fc: req.fc,
        address: req.address,
        quantity: req.quantity,
        unit_id: uint_of(&req.unit_id).and_then(|u| u8::try_from(u).ok()),
        timeout_ms: uint_of(&req.timeout_ms),
    }
}

#[async_trait]
impl RegisterReader for PortReader {
    async fn read(&self, req: ReadReq) -> Result<Vec<u16>, String> {
        self.0.register_read.get().read(port_request(&req)).await.map_err(port_err)
    }
    fn supports_point_read(&self) -> bool {
        self.0.register_read.get().supports_point_read()
    }
    async fn read_point_since(&self, target: &str, since_ms: i64) -> Result<f64, String> {
        self.0.register_read.get().read_point_since(target, since_ms).await.map_err(port_err)
    }
}

/// Leer-Vorgabe (Tests): jedes Lesen scheitert mit [`NOT_WIRED`].
pub struct NoReader;

#[async_trait]
impl RegisterReader for NoReader {
    async fn read(&self, _req: ReadReq) -> Result<Vec<u16>, String> {
        Err(NOT_WIRED.into())
    }
}

/// `/^modbus exception (1|2)\b/` – Register fehlt (Node `isMissingRegisterError`).
pub fn is_missing_register_error(e: &str) -> bool {
    e.strip_prefix("modbus exception ").is_some_and(|r| {
        let mut it = r.chars();
        matches!(it.next(), Some('1' | '2')) && it.next().is_none_or(|c| !c.is_alphanumeric() && c != '_')
    })
}

/// `/^modbus exception \d+/` (Node `isModbusException`).
pub fn is_modbus_exception(e: &str) -> bool {
    e.strip_prefix("modbus exception ").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
}

/// Konfig eines Schreibpunkts als [`WriteConf`] (für Kodierung/Dekodierung).
pub fn write_conf(conf: &Value) -> Option<WriteConf> {
    serde_json::from_value(conf.clone()).ok()
}

/// Node `seqReadReq(pconf, quantity)`: FC 3 an der Schreibadresse, außer der Punkt trägt `read: {fc, address}`.
pub fn seq_read_req(pconf: &Value, quantity: u16) -> Option<ReadReq> {
    let r = pconf.get("read").filter(|r| r.is_object());
    let fc = if r.and_then(|r| r.get("fc")).is_some_and(|f| dvhub_config::js::to_number(Some(f)) == 4.0) { 4 } else { 3 };
    let ra = r.and_then(|r| r.get("address")).filter(|a| !a.is_null());
    let address = match ra {
        Some(a) if dvhub_config::js::to_number(Some(a)).fract() == 0.0 => dvhub_config::js::to_number(Some(a)),
        _ => dvhub_config::js::to_number(pconf.get("address")),
    };
    Some(ReadReq {
        fc,
        host: pconf.get("host").cloned().unwrap_or(Value::Null),
        port: pconf.get("port").cloned().unwrap_or(Value::Null),
        unit_id: pconf.get("unitId").cloned().unwrap_or(Value::Null),
        address: u16::try_from(address as i64).ok()?,
        quantity,
        timeout_ms: pconf.get("timeoutMs").cloned().unwrap_or(Value::Null),
    })
}

/// Node `toRawForWrite` mit `writeConfFor` (abwärts runden bei oberen Grenzen): `(raw, words, scaled, writeType,
/// wordOrder)`.
pub fn encode(point: &str, value: f64, conf: &Value) -> Result<(u16, Vec<u16>, f64, String, String), String> {
    let wc = write_conf(conf).unwrap_or_default();
    let floor = dvhub_gate::wire::UPPER_LIMIT_POINTS.contains(&point) && conf.get("roundMode").is_none_or(Value::is_null)
        || conf.get("roundMode").and_then(Value::as_str) == Some("floor");
    let enc = dvhub_gate::wire::to_raw_for_write(value, &wc, floor)?;
    let wt = dvhub_gate::wire::norm_write_type(&wc);
    let order = if enc.words.len() > 1 {
        let le = matches!(wc.word_order.as_deref().unwrap_or("be").to_ascii_lowercase().as_str(), "le" | "little" | "swapped" | "swap");
        if le { "le" } else { "be" }
    } else {
        "be"
    };
    Ok((enc.words.first().copied().unwrap_or(0), enc.words.clone(), enc.scaled, wt, order.into()))
}

/// Node `fromRawForSave(regs, conf)` (Fehler wie Node).
pub fn decode(words: &[u16], conf: &Value) -> Result<f64, String> {
    let wc = write_conf(conf).unwrap_or_default();
    let wt = dvhub_gate::wire::norm_write_type(&wc);
    if words.is_empty() {
        return Err("saveBefore: no register value".into());
    }
    if (wt == "int32" || wt == "uint32") && words.len() < 2 {
        return Err("saveBefore: 32-bit point needs two registers".into());
    }
    dvhub_gate::wire::from_raw(words, &wc).ok_or_else(|| "saveBefore: register not implemented (float NaN)".into())
}

/// Register gleich (Node `words.every((w, i) => (Number(regs[i]) & 0xffff) === (Number(w) & 0xffff))`; ein fehlendes
/// Wort liest JavaScript als `NaN & 0xffff = 0`).
pub fn words_match(regs: &[u16], words: &[u16]) -> bool {
    words.iter().enumerate().all(|(i, w)| regs.get(i).copied().unwrap_or(0) == *w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ausnahmen_wie_node() {
        assert!(is_missing_register_error("modbus exception 2 illegal data address"));
        assert!(is_missing_register_error("modbus exception 1"));
        assert!(!is_missing_register_error("modbus exception 12"));
        assert!(!is_missing_register_error("modbus exception 3"));
        assert!(is_modbus_exception("modbus exception 3 x"));
        assert!(!is_modbus_exception("timeout"));
    }

    #[test]
    fn kodieren_und_zuruecklesen() {
        let c = json!({"address": 40242, "writeType": "int16", "scale": 0.01});
        let (raw, words, scaled, wt, wo) = encode("wMaxLimPct", 55.0, &c).expect("kodiert");
        assert_eq!((raw, words.clone(), scaled, wt.as_str(), wo.as_str()), (5500, vec![5500], 5500.0, "int16", "be"));
        assert_eq!(decode(&words, &c), Ok(55.0));
        // obere Grenze rundet ab
        let (_, w, ..) = encode("dvFeedInLimitW", 99.9, &json!({"address": 1})).expect("kodiert");
        assert_eq!(w, vec![99]);
        // Lesen an anderer Stelle (SolaX)
        let r = seq_read_req(&json!({"address": 66, "read": {"fc": 4, "address": 182}}), 1).expect("req");
        assert_eq!((r.fc, r.address), (4, 182));
        assert!(words_match(&[1, 2], &[1, 2]));
        assert!(words_match(&[], &[0]));
        assert!(!words_match(&[1], &[2]));
    }
}

#[cfg(test)]
mod port_reader_tests {
    use super::*;
    use dvhub_core::ports::{PortResult, Ports, RegisterRead, RegisterReadRequest};
    use std::sync::{Arc, Mutex};

    struct Spur(Mutex<Vec<RegisterReadRequest>>);
    #[async_trait]
    impl RegisterRead for Spur {
        async fn read(&self, req: RegisterReadRequest) -> PortResult<Vec<u16>> {
            let q = req.quantity;
            self.0.lock().expect("spur").push(req);
            if q == 99 {
                Err(dvhub_core::PortError::Other("modbus exception 2 illegal data address".into()))
            } else {
                Ok(vec![7; q as usize])
            }
        }
    }

    fn req(q: u16, host: Value) -> ReadReq {
        ReadReq {
            fc: 3,
            host,
            port: serde_json::json!("1502"),
            unit_id: serde_json::json!(1),
            address: 40_000,
            quantity: q,
            timeout_ms: serde_json::json!(1500),
        }
    }

    /// Der Kern liest über `ctx.ports.register_read`; ein später eingesetzter Port gilt sofort,
    /// der Node-Fehlertext bleibt erhalten.
    #[tokio::test]
    async fn kern_liest_ueber_den_port() {
        let ports = Ports::default();
        let r = PortReader(ports.clone());
        assert_eq!(r.read(req(2, Value::Null)).await, Err(NOT_WIRED.to_string()));
        assert!(!r.supports_point_read());
        let spur = Arc::new(Spur(Mutex::new(Vec::new())));
        ports.register_read.install(spur.clone());
        assert_eq!(r.read(req(2, serde_json::json!("192.168.1.10"))).await, Ok(vec![7, 7]));
        let e = r.read(req(99, Value::Null)).await.expect_err("ausnahme");
        assert!(is_missing_register_error(&e), "{e}");
        let got = spur.0.lock().expect("spur").clone();
        assert_eq!(got[0].target.as_ref().map(|t| (t.host.as_str(), t.port)), Some(("192.168.1.10", 1502)));
        assert_eq!((got[0].unit_id, got[0].timeout_ms), (Some(1), Some(1500)));
        assert!(got[1].target.is_none());
    }
}

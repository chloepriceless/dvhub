//! Echter Abspieltest: Node `services/gate/delivery.js` `classifyModbusError` gegen Rust
//! `dvhub_gate::modbus_sink::classify` (Zustell-Einordnung eines Modbus-Fehlers, VCL H-6).
//!
//! Node-Fehler werden auf Rusts `ModbusError` abgebildet, wo es ein Gegenstück gibt (Meldungstext bzw. `code` wie in
//! `transport-modbus.js`); RTU-Meldungen (E12, in Rust noch nicht da), die Adressprüfung der Tor-Senke und freie Texte
//! haben keins und werden gezählt, nicht verglichen.
//!
//! Bekannte Abweichung (Abgleich 20.11. G6, VCL R-9): Rust macht JEDE Modbus-Ausnahme zu `Rejected`; Node nur 01/02/03,
//! alle anderen Codes `unknown` („Wirkung unbestimmt“). Der Test lässt genau diese Abweichung zu und schlägt bei jeder
//! anderen fehl. Ist G6 in `dvhub-gate` behoben, bleibt er grün und meldet 0 zugelassene Abweichungen —
//! dann `G6_OFFEN` auf `false` setzen, damit sie nicht zurückkommt.

use dvhub_gate::SinkError;
use dvhub_gate::modbus_sink::classify;
use dvhub_io::modbus::ModbusError;
use dvhub_vectors::{load_fn, tag};
use serde_json::Value;

const MODUL: &str = "services/gate/delivery.js";
/// G6 ist mit P1-T2 behoben (Merge 8e6677e): keine Abweichung mehr zulassen.
const G6_OFFEN: bool = false;

/// Node-Fehler → Rust-Fehler (None = kein Gegenstück in Rust).
fn to_rust(err: &Value) -> Option<ModbusError> {
    let (name, message, code, exc) = match tag(err) {
        Some(("$error", e)) => (
            e.get("name").and_then(Value::as_str).unwrap_or(""),
            e.get("message").and_then(Value::as_str).unwrap_or(""),
            e.get("code").and_then(Value::as_str),
            e.get("exceptionCode").and_then(Value::as_u64),
        ),
        _ => ("", "", None, err.get("exceptionCode").and_then(Value::as_u64)),
    };
    let exc = exc.or_else(|| message.strip_prefix("modbus exception ").and_then(|n| n.parse().ok()));
    if let Some(c) = exc {
        return u8::try_from(c).ok().filter(|c| *c > 0).map(ModbusError::Exception);
    }
    if name == "ReadOnlyViolation" {
        let fc = message.rsplit_once("fc=").and_then(|(_, r)| r.trim_end_matches(')').parse().ok()).unwrap_or(6);
        return Some(ModbusError::ReadOnly(fc));
    }
    match code {
        Some("ECONNREFUSED" | "ENOTFOUND" | "EAI_AGAIN") => return Some(ModbusError::Io(message.to_string())),
        Some("ECONNRESET") => return Some(ModbusError::Closed), // Rust: Abbruch nach dem Senden = Closed
        _ => {}
    }
    Some(match message {
        "modbus timeout" => ModbusError::Timeout,
        "modbus connect timeout" => ModbusError::ConnectTimeout,
        "connection closed" => ModbusError::Closed,
        "pool cleanup" => ModbusError::PoolCleanup,
        "modbus queue full" => ModbusError::QueueFull,
        "modbus write multiple: empty values" => ModbusError::BadWrite("empty values"),
        "modbus write multiple: too many values" => ModbusError::BadWrite("too many values"),
        m if m.starts_with("invalid write ack") => ModbusError::InvalidWriteAck,
        m if m.starts_with("modbus write verworfen") => ModbusError::Fenced,
        _ => return None,
    })
}

fn rust_delivery(e: &SinkError) -> &'static str {
    e.delivery().as_str()
}

#[test]
fn classify_modbus_error_wie_node() {
    let vs = load_fn(MODUL, "classifyModbusError").expect("Vektoren");
    let (mut gleich, mut ohne_gegenstueck, mut g6) = (0, 0, 0);
    let mut fehler = Vec::new();
    for v in vs.iter().filter(|v| v.pure_function()) {
        let node = v.returns().and_then(|r| r.get("delivery")).and_then(Value::as_str).expect("Node-Ergebnis mit delivery");
        let Some(e) = to_rust(&v.args[0]) else {
            ohne_gegenstueck += 1;
            continue;
        };
        let rust = rust_delivery(&classify(&e));
        if rust == node {
            gleich += 1;
        } else if G6_OFFEN && matches!(e, ModbusError::Exception(c) if c > 3) && node == "unknown" && rust == "rejected" {
            g6 += 1;
        } else {
            fehler.push(format!("{} → Node {node}, Rust {rust} ({e:?}, aus {})", v.args[0], v.src));
        }
    }
    eprintln!("classifyModbusError: {gleich} gleich, {g6} bekannte Abweichung G6, {ohne_gegenstueck} ohne Rust-Gegenstück");
    assert!(fehler.is_empty(), "Rust weicht von Node ab:\n{}", fehler.join("\n"));
    assert!(gleich >= 10, "zu wenige vergleichbare Vektoren ({gleich}) — Vektoren neu ziehen?");
}

#[test]
fn ausnahme_codes_01_bis_03_abgelehnt() {
    // Der Teil, in dem Node und Rust heute übereinstimmen müssen (unabhängig von G6).
    let vs = load_fn(MODUL, "classifyModbusError").expect("Vektoren");
    let mut n = 0;
    for v in vs.iter().filter(|v| v.pure_function()) {
        if let Some(ModbusError::Exception(c @ 1..=3)) = to_rust(&v.args[0]) {
            assert_eq!(v.returns().and_then(|r| r.get("delivery")).and_then(Value::as_str), Some("rejected"));
            assert_eq!(rust_delivery(&classify(&ModbusError::Exception(c))), "rejected");
            n += 1;
        }
    }
    assert!(n >= 3, "Ausnahme 01/02/03 fehlen in den Vektoren");
}

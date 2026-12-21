//! Lese-Modus (`DVHUB_READ_ONLY=1`): blockiert jeden schreibenden Zugriff auf die Anlage.
//!
//! Port von Node `read-only-guard.js` @84694cce. In Node sitzt die Sperre im Transport (jedes Modbus-Telegramm mit
//! Schreib-Funktionscode, die eine MQTT-Schreibfunktion). In Rust geht jeder Write durch das Schreibtor (A12); der
//! Lese-Modus schaltet deshalb das Tor dauerhaft auf Nur-Lesen ([`dvhub_core::GatePort::force_read_only`]), das jede
//! Absicht als `blocked_readonly` abweist. Aktivierung nur über die Umgebung – eine kopierte `config.json` bringt den
//! Modus weder mit noch hebt sie ihn auf.

use std::sync::atomic::{AtomicU64, Ordering};

/// Modbus-Funktionscodes, die den Zustand der Anlage verändern (Node `MODBUS_WRITE_FUNCTION_CODES`).
pub use dvhub_types::modbus_write::MODBUS_WRITE_FUNCTION_CODES;

/// Node `isReadOnlyMode(env)`: genau `DVHUB_READ_ONLY=1`.
pub fn is_read_only_mode(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Aus der Prozess-Umgebung.
pub fn read_only_from_env() -> bool {
    is_read_only_mode(std::env::var("DVHUB_READ_ONLY").ok().as_deref())
}

/// Schreib-Funktionscode eines fertigen Modbus/TCP-Rahmens, sonst `None` (Node `modbusWriteFunctionCode`).
pub use dvhub_types::modbus_write::modbus_write_function_code;

static BLOCKED: AtomicU64 = AtomicU64::new(0);

/// Abgewehrte Schreibversuche seit Start (Node `blockedWriteCount`).
pub fn blocked_write_count() -> u64 {
    BLOCKED.load(Ordering::Relaxed)
}

/// Einen abgewehrten Versuch zählen und laut melden (Node `noteBlockedWrite`); liefert den neuen Stand.
pub fn note_blocked_write(what: &str) -> u64 {
    let n = BLOCKED.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::warn!("[READ-ONLY] Schreibzugriff blockiert: {what} (bisher {n})");
    n
}

/// Fehlertext eines im Lese-Modus abgewiesenen Writes (Node `ReadOnlyViolation`; `controlFailureStatus` → 409).
pub fn violation_message(what: &str) -> String {
    format!("Schreibzugriff im Lese-Modus blockiert: {what}")
}

/// Node `legacyReadOnlyError(op)` (transport-modbus.js:485 / transport-mqtt.js:816): Text eines vom Tor im Lese-Modus
/// abgewiesenen Wechselrichter-Writes – Modbus mit Funktionscode, MQTT mit Punktname.
pub fn legacy_violation_message(mqtt: bool, fc: u8, point: &str) -> String {
    if mqtt {
        format!("Schreibzugriff im Lese-Modus abgelehnt (MQTT {point})")
    } else {
        format!("Schreibzugriff im Lese-Modus abgelehnt (Modbus fc={fc})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nur_genau_eins_schaltet() {
        assert!(is_read_only_mode(Some("1")));
        for v in [None, Some(""), Some("true"), Some("0"), Some(" 1")] {
            assert!(!is_read_only_mode(v), "{v:?}");
        }
    }

    #[test]
    fn schreibcodes_im_rahmen() {
        let mut f = [0u8; 12];
        for fc in [5u8, 6, 15, 16, 22, 23] {
            f[7] = fc;
            assert_eq!(modbus_write_function_code(&f), Some(fc));
        }
        for fc in [1u8, 2, 3, 4, 43] {
            f[7] = fc;
            assert_eq!(modbus_write_function_code(&f), None);
        }
        assert_eq!(modbus_write_function_code(&[0; 7]), None, "zu kurz");
        let before = blocked_write_count();
        assert!(note_blocked_write("test") > before);
        assert!(violation_message("x").starts_with("Schreibzugriff im Lese-Modus"));
        assert_eq!(legacy_violation_message(false, 16, "x"), "Schreibzugriff im Lese-Modus abgelehnt (Modbus fc=16)");
        assert_eq!(legacy_violation_message(true, 6, "feedExcessDcPv"), "Schreibzugriff im Lese-Modus abgelehnt (MQTT feedExcessDcPv)");
    }
}

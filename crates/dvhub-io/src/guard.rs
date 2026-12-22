//! Nur-Lesen-Sperre (Gegenstück zu `read-only-guard.js`).
//!
//! Aktiv **nur** über die Umgebung `DVHUB_READ_ONLY=1`, nie über die Config: eine kopierte
//! config.json darf den Modus weder mitbringen noch aufheben (GX-Modbus-Vorfall 24.07.2026).
//! Einmal gesetzt, bleibt die Sperre für die Laufzeit des Prozesses (kein Zurücksetzen).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Modbus-Funktionscodes, die den Zustand der Anlage verändern, und ihre Erkennung im Rahmen (eine Quelle in `dvhub-types`).
pub use dvhub_types::modbus_write::{MODBUS_WRITE_FUNCTION_CODES, modbus_write_function_code};

static FROM_ENV: OnceLock<bool> = OnceLock::new();
static FORCED: AtomicBool = AtomicBool::new(false);
static BLOCKED: AtomicU64 = AtomicU64::new(0);

/// `DVHUB_READ_ONLY=1` (genau `"1"`, wie Node).
pub fn env_says_read_only(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Ist der Prozess im Nur-Lesen-Modus?
pub fn is_read_only() -> bool {
    FORCED.load(Ordering::SeqCst) || *FROM_ENV.get_or_init(|| env_says_read_only(std::env::var("DVHUB_READ_ONLY").ok().as_deref()))
}

/// Nur-Lesen dauerhaft einschalten (z. B. Schatten- oder Bench-Betrieb). Es gibt kein Gegenstück.
pub fn force_read_only() {
    FORCED.store(true, Ordering::SeqCst);
}

/// Zählt und protokolliert einen abgewehrten Schreibversuch (laut, ungefiltert – wie Node).
pub fn note_blocked_write(what: &str) {
    let n = BLOCKED.fetch_add(1, Ordering::SeqCst) + 1;
    tracing::warn!("[READ-ONLY] Schreibzugriff blockiert: {what} (bisher {n})");
}

pub fn blocked_write_count() -> u64 {
    BLOCKED.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nur_genau_eins_schaltet() {
        assert!(env_says_read_only(Some("1")));
        for v in [None, Some("0"), Some("true"), Some("yes"), Some(" 1"), Some("")] {
            assert!(!env_says_read_only(v), "{v:?}");
        }
    }

    #[test]
    fn schreib_fc_im_rahmen() {
        let mut f = [0u8, 1, 0, 0, 0, 6, 100, 3, 0, 1, 0, 1];
        assert_eq!(modbus_write_function_code(&f), None);
        for fc in [5u8, 6, 15, 16, 22, 23] {
            f[7] = fc;
            assert_eq!(modbus_write_function_code(&f), Some(fc));
        }
        for fc in [1u8, 2, 3, 4, 43] {
            f[7] = fc;
            assert_eq!(modbus_write_function_code(&f), None);
        }
        assert_eq!(modbus_write_function_code(&[0u8; 7]), None, "zu kurzer Rahmen");
    }
}

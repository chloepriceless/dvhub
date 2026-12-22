//! HTTP-Push-Eingang für externe Messwerte (Loxone, Home Assistant, Skripte): `services/input-push.js` @ 84694cce.
//!
//! [`parse_push_fields`] prüft die Felder (Query oder JSON) gegen [`PUSH_FIELDS`]; [`InputPush`] verwaltet den
//! Push-Schlüssel `${DATA_DIR}/input-push-key` (32 Byte zufällig als Hex, 0600). Die Routen `/api/input/*` gehören `dvhub-api`
//! (Daten von `dvhub-read`); die Werte landen im MQTT-Eingangs-Cache (`transport.ingest`) – das verdrahtet der MQTT-Transport.

use dvhub_config::js::{js_key_order, number_to_string, to_js_string, trim};
use serde::Serialize;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

// Feldliste, Schlüsseldatei und Kopfzeile: eine Quelle in `dvhub-types` (auch für `dvhub-api` `/api/input/*`).
pub use dvhub_types::input_push::{PUSH_FIELDS, PUSH_HEADER, PUSH_KEY_FILE, PushField};

/// Ein gültiger Wert.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PushValue {
    pub field: String,
    pub input: &'static str,
    pub value: f64,
}

/// Ergebnis von [`parse_push_fields`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Parsed {
    pub values: Vec<PushValue>,
    pub errors: Vec<String>,
}

/// `/^-?\d+(\.\d+)?$/` (ASCII-Ziffern).
fn is_plain_number(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s, None),
    };
    !int.is_empty()
        && int.bytes().all(|c| c.is_ascii_digit())
        && frac.is_none_or(|f| !f.is_empty() && f.bytes().all(|c| c.is_ascii_digit()))
}

/// `parsePushFields(obj)`: unbekannte Felder, Nicht-Zahlen und Werte außerhalb der Grenzen werden Fehler; `uiToken`
/// wird übergangen.
pub fn parse_push_fields(obj: &Map<String, Value>) -> Parsed {
    let mut out = Parsed::default();
    for (field, raw) in js_key_order(obj) {
        if field == "uiToken" {
            continue;
        }
        let Some((_, spec)) = PUSH_FIELDS.iter().find(|(k, _)| *k == field) else {
            out.errors.push(format!("{field}: unbekanntes Feld"));
            continue;
        };
        let s = match raw {
            Value::Number(_) => to_js_string(Some(raw)),
            Value::Null => String::new(),
            other => trim(&to_js_string(Some(other))).replacen(',', ".", 1),
        };
        if !is_plain_number(&s) {
            out.errors.push(format!("{field}: keine Zahl"));
            continue;
        }
        let value = dvhub_config::js::string_to_number(&s);
        if value < spec.min || value > spec.max {
            out.errors.push(format!("{field}: außerhalb {}…{}", number_to_string(spec.min), number_to_string(spec.max)));
            continue;
        }
        out.values.push(PushValue { field: field.clone(), input: spec.input, value });
    }
    out
}

/// Push-Schlüssel (`createInputPush`).
#[derive(Debug, Clone)]
pub struct InputPush {
    data_dir: PathBuf,
}

fn is_key(k: &str) -> bool {
    k.len() == 64 && k.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl InputPush {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self { data_dir: data_dir.into() }
    }

    fn key_path(&self) -> PathBuf {
        self.data_dir.join(PUSH_KEY_FILE)
    }

    /// `readKey()`: 64 Hex-Zeichen (klein) nach `trim`, sonst `None`.
    pub fn read_key(&self) -> Option<String> {
        let raw = std::fs::read(self.key_path()).ok()?;
        let s = String::from_utf8_lossy(&raw);
        let k = trim(&s);
        is_key(k).then(|| k.to_string())
    }

    pub fn has_key(&self) -> bool {
        self.read_key().is_some()
    }

    /// `regenerate()`: neuer Schlüssel, atomar über eine `.tmp`-Datei mit Modus 0600.
    pub fn regenerate(&self) -> std::io::Result<String> {
        use std::io::Read;
        let mut b = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
        let k: String = b.iter().map(|x| format!("{x:02x}")).collect();
        let path = self.key_path();
        let tmp = PathBuf::from(format!("{}.tmp", path.display()));
        write_0600(&tmp, k.as_bytes())?;
        dvhub_core::disk::blocking(|| std::fs::rename(&tmp, &path))?;
        Ok(k)
    }

    /// `verifyKey(candidate)`: nur Zeichenketten; `trim` und Vergleich in konstanter Zeit.
    pub fn verify_key(&self, candidate: Option<&Value>) -> bool {
        let Some(k) = self.read_key() else { return false };
        let Some(Value::String(c)) = candidate else { return false };
        let a = trim(c).as_bytes();
        let b = k.as_bytes();
        a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

fn write_0600(p: &Path, data: &[u8]) -> std::io::Result<()> {
    dvhub_core::disk::blocking(|| {
        use std::io::Write;
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        o.mode(0o600);
        o.open(p)?.write_all(data)
    })
}

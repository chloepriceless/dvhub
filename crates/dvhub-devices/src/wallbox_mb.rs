//! Gemeinsames der Modbus-Wallboxen (KEBA, Heidelberg, ABL, Bender, CHARX, Peblar, EM2GO/DaheimLaden, Nexblue, Salia,
//! Schneider, Phoenix): Ziel aus den Einstellungen, Lesen, Schreiben mit Merker. Node hat das in jeder Datei einzeln
//! (`target()`, `read()`, `write()`); die Bedeutung ist überall dieselbe.

use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Io, MbCaps, MbConn, num_of, setting_num_or, setting_str};
use crate::wallbox_steps::WriteMemo;

/// Ein Modbus-Ziel (Node `x = { t, conn }`).
pub struct Mb {
    pub io: Io,
    pub conn: MbConn,
    pub caps: MbCaps,
}

/// Node `target()`: Adresse eingetragen und Modbus-Transport vorhanden. `unit` = feste Unit oder aus `unitId` mit Bereich.
pub fn target(s: &Settings, io: &Io, unit: impl Fn(&Value) -> u8) -> Option<Mb> {
    let st = s();
    let host = setting_str(&st, "host");
    if host.is_empty() {
        return None;
    }
    let caps = io.modbus()?;
    let conn = MbConn {
        host,
        port: setting_num_or(&st, "port", 502.0) as u16,
        unit_id: unit(&st),
        timeout_ms: setting_num_or(&st, "timeoutMs", 3000.0) as u64,
    };
    Some(Mb { io: Arc::clone(io), conn, caps })
}

impl Mb {
    /// Lesen; Node `if (!Array.isArray(w)) throw new Error('keine Antwort')` steckt im Draht (`Err`).
    pub async fn read(&self, fc: u8, address: u16, quantity: u16) -> Result<Vec<f64>, String> {
        self.io.mb_read(&self.conn, fc, address, quantity).await
    }
    /// Erstes Wort (fehlend = NaN wie `undefined`).
    pub async fn read1(&self, fc: u8, address: u16) -> Result<f64, String> {
        Ok(self.read(fc, address, 1).await?.first().copied().unwrap_or(f64::NAN))
    }
    pub async fn single(&self, address: u16, value: f64) -> Result<(), String> {
        self.io.mb_write_single(&self.conn, address, value).await
    }
    pub async fn multiple(&self, address: u16, values: &[f64]) -> Result<(), String> {
        self.io.mb_write_multiple(&self.conn, address, values).await
    }
    pub async fn coil(&self, address: u16, on: bool) -> Result<(), String> {
        self.io.mb_write_coil(&self.conn, address, on).await
    }
    /// `memo.write(key, value, () => mbWriteSingle(...), o)`.
    pub async fn memo_single(&self, memo: &WriteMemo, address: u16, value: f64, force: bool, resend: bool) -> Result<bool, String> {
        memo.write(&address.to_string(), crate::wallbox_io::n(value), || self.single(address, value), force, resend).await
    }
    /// `memo.write(key, value, () => mbWriteMultiple({ values: [value] }), o)`.
    pub async fn memo_multi1(&self, memo: &WriteMemo, address: u16, value: f64, force: bool, resend: bool) -> Result<bool, String> {
        memo.write(
            &address.to_string(),
            crate::wallbox_io::n(value),
            || async move { self.multiple(address, &[value]).await },
            force,
            resend,
        )
        .await
    }
}

/// Wort an Stelle `i` (fehlend = NaN).
pub fn w(v: &[f64], i: usize) -> f64 {
    v.get(i).copied().unwrap_or(f64::NAN)
}

/// Unit-ID `Number(s.unitId)` im Bereich, sonst Vorgabe.
pub fn unit_in(lo: f64, hi: f64, dflt: u8) -> impl Fn(&Value) -> u8 {
    move |s: &Value| {
        let u = num_of(s.get("unitId"));
        if u >= lo && u <= hi { u as u8 } else { dflt }
    }
}

pub fn fixed_unit(u: u8) -> impl Fn(&Value) -> u8 {
    move |_| u
}

/// Schreib-Merker mit der Uhr des Drahts.
pub fn memo_for(io: &Io) -> WriteMemo {
    let io = Arc::clone(io);
    WriteMemo::new(Arc::new(move || io.now_ms()))
}

/// `Boolean(target())`.
pub fn configured(s: &Settings, io: &Io) -> bool {
    !setting_str(&s(), "host").is_empty() && io.modbus().is_some()
}

/// `{ ok: false, error }` mit Präfix wie `${name}: ${e?.message || e}`.
pub fn fail(name: &str, e: &str) -> Value {
    json!({"ok": false, "error": format!("{name}: {e}")})
}

/// Gemeinsamer Ablauf `guarded(fn)`: Lese-Modus, Ziel, Fehler mit Präfix.
pub async fn guarded<F, Fut>(io: &Io, t: Option<Mb>, missing: &str, name: &str, f: F) -> Value
where
    F: FnOnce(Mb) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    if io.read_only() {
        return crate::wallbox_io::read_only_res();
    }
    let Some(x) = t else { return json!({"ok": false, "error": missing}) };
    match f(x).await {
        Ok(()) => json!({"ok": true}),
        Err(e) => fail(name, &e),
    }
}

/// Bytes zweier Wörter in Big-Endian-Reihenfolge.
pub fn be_bytes(words: &[f64]) -> Vec<u8> {
    words.iter().flat_map(|x| ((*x as i64 as u32 & 0xffff) as u16).to_be_bytes()).collect()
}

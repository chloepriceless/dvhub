//! FoxESS H1 (Karte H1_LAN/H1_G1, Block 31000) über den Remote-Control-Block 44000–44002. Nur Rust, keine
//! Node-Vorlage. AM GERÄT UNGEPRÜFT (Beta).
//!
//! Belege: `.planning/docs/research/2026-11-15-foxess-modbus-control-spec.md` §5 und foxess_modbus (nathanmarlor, main,
//! `remote_control_manager.py`/`modbus_remote_control_config.py`, abgerufen 21.12.2026; Merkel „FoxESS H1 Remote-Control“).
//!
//! * 44000 Remote Enable, 44001 Timeout Set (s, Watchdog), 44002 Active Power (I16, W): die Leistung am **AC-Anschluss**
//!   des Wechselrichters, `+` = Ausgabe, `−` = Aufnahme. Die Akku-Leistung ergibt sich als PV − Active Power; [`ac_word`] bildet
//!   den Sollwert aus dem Befehl des Reglers und der frisch gelesenen PV (31002 + 31005) und ist die **einzige** Umrechnungsstelle.
//! * Der Timer (Timeout Set) wird nur durch einen Write auf 44002 neu gestartet, nicht durch Enable. Läuft er ab, fällt der
//!   Wechselrichter in seinen Work-Mode zurück: der Rückfall „als ob DVhub nicht da ist“ (Absturz, Neustart, Verbindung weg).
//! * **Einfacher Weg (Christin 21.12.):** DVhub vertraut darauf, dass kein anderes System den Akku steuert, und beweist das nicht
//!   (die Geräte geben es nicht her). Dafür gibt es zwei Betreiber-Schalter (`foxess.controlEnabled`, `foxess.alleinigerSteuerer`),
//!   beide ab Werk aus, beide direkt vor jedem Write geprüft. Kein Besitzbeweis, kein Dauerspeicher: Nach einem Neustart tritt DVhub
//!   neu ein; hat es dann kein Ziel, schreibt es nichts, der Timeout des Geräts räumt auf.
//! * Jeder Regelschritt stellt Timeout (40 s) und Enable (1) sicher, falls sie abweichen, und schreibt dann 44002 (Lebenszeichen).
//!   Freigabe, Schalter aus, Herunterfahren und Not-Halt: **Enable 0 einmal**, danach keine Writes. Timeout und Sollwert bleiben
//!   stehen (ohne Enable wirkungslos).
//! * Flash-Register (Work-Mode 41000, Max-SoC 41010, Ladefenster 41001–41006) schreibt dieser Treiber nie.

use crate::battery_actuators::{ApplyCtx, Bounds, Class, RegIo, Vendor, readback_mismatch};
use crate::js::{JsError, JsResult, get, js_num, math_round, obj, path};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub const ENABLE: u32 = 44000;
pub const TIMEOUT: u32 = 44001;
pub const ACTIVE_POWER: u32 = 44002;
/// PV1/PV2-Leistung (I16, W) der Karte H1_LAN/H1_G1.
pub const PV1_POWER: u32 = 31002;
pub const PV2_POWER: u32 = 31005;
/// Netzfrequenz (0,01 Hz) für die Plausibilitätsprüfung, dass der Block 31000 antwortet.
pub const GRID_FREQ: u32 = 31009;
/// Watchdog, den DVhub setzt: kurz genug für schnellen Rückfall, lang genug für mehrere verpasste Regelschritte (Takt 10 s).
pub const TIMEOUT_S: u16 = 40;
/// Nach so vielen abgelehnten Writes auf 44002 in Folge …
const PAUSE_AFTER: u32 = 3;
/// … pausiert DVhub so lange (sonst pendelte Enable im Regeltakt).
const PAUSE_MS: f64 = 300_000.0;
/// Die beiden Betreiber-Schalter; nur ein echtes JSON-`true` zählt.
pub const SWITCHES: [&str; 2] = ["foxess.controlEnabled", "foxess.alleinigerSteuerer"];

/// Wirkleistungs-Sollwert (Wort, I16) aus dem Befehl des Reglers und der frischen PV. 44002 ist die Leistung am AC-Anschluss:
/// Wort = PV + Entladung (Entladen `+`, Laden `−`). Der Regler bildet seinen Befehl an der Telemetrie, die PV-Register sind
/// frischer – dies ist die **einzige** Stelle, die beides zusammenführt. Invarianten (Tests `ac_wort_invarianten_…`):
///
/// * I1 Richtung: Ladebefehl lädt (Wort ≤ PV), Entladebefehl entlädt (Wort ≥ PV), Stop = PV.
/// * I2 Betrag: die Akku-Leistung übersteigt nie `powerW`.
/// * I3 Laden nur aus dem Überschuss: Ladung ≤ max(PV − Last, 0); ohne Last keine Ladung.
/// * I4 Entladen nur für die Last (auch Grid-Share-Sperre): Entladung ≤ max(Last − PV, 0); ohne Last keine Entladung.
/// * I5 Netzdecke (Anschluss-Decke und §14a-Budget): Bezug (Last − Wort) ≤ Decke, nur durch kleinere Ladung (nie Zwang zur
///   Entladung); ohne Last keine Ladung.
///
/// Fehlt eine Information, schreibt der Treiber nie mehr, als der Regler ohne sie erlaubt hätte: im Zweifel Stop.
pub fn ac_word(cmd: &Value, pv_w: f64, bounds: &Bounds) -> u16 {
    let p = js_num(get(cmd, "powerW"));
    let p = if p.is_finite() { p.abs() } else { 0.0 };
    let pv = if pv_w.is_finite() { pv_w.max(0.0) } else { 0.0 };
    let load = bounds.load_w.filter(|l| l.is_finite()).map(|l| l.max(0.0));
    let ac = match get(cmd, "command").and_then(Value::as_str) {
        Some("charge") => {
            let mut c = p;
            if bounds.charge_pv_only {
                c = c.min(load.map_or(0.0, |l| (pv - l).max(0.0)));
            }
            if let Some(ceil) = bounds.import_ceiling_w.filter(|c| c.is_finite()) {
                c = c.min(load.map_or(0.0, |l| (ceil + pv - l).max(0.0)));
            }
            pv - c
        }
        Some("discharge") => {
            let mut d = p;
            if bounds.discharge_load_only {
                d = d.min(load.map_or(0.0, |l| (l - pv).max(0.0)));
            }
            pv + d
        }
        _ => pv,
    };
    (math_round(ac).clamp(-32768.0, 32767.0) as i16) as u16
}

/// Sind beide Betreiber-Schalter an (live gelesen, nicht der Schnappschuss des Schritts)?
pub fn switches_on(cfg: &Value) -> bool {
    SWITCHES.iter().all(|sw| path(cfg, sw) == Some(&Value::Bool(true)))
}

/// Jeder Write außer einer Freigabe: beide Schalter direkt davor prüfen. Freigaben (`restore`) laufen immer hinaus.
fn guard(io: &RegIo) -> JsResult<()> {
    if io.is_restoring() || switches_on(&io.cfg()) {
        return Ok(());
    }
    Err(JsError::coded(
        "control_disabled",
        "foxess-h1: Schalter foxess.controlEnabled/foxess.alleinigerSteuerer nicht beide an — kein Write",
    ))
}

async fn write_single(io: &RegIo, point: &str, address: u32, w: u16) -> JsResult<()> {
    guard(io)?;
    io.submit(point, f64::from(w), address, &[w], false).await?;
    io.note_applied();
    let back = io.read_back(address, &[w]).await?;
    if back[0] != w {
        io.note_not_applied();
        return Err(readback_mismatch("foxess-h1", &address.to_string(), &json!([w]), &json!([back[0]])));
    }
    Ok(())
}

async fn read_one(io: &RegIo, address: u32) -> JsResult<u16> {
    Ok(io.read(3, address, 1).await?[0])
}

async fn read_pv(io: &RegIo) -> JsResult<f64> {
    // Einzeln gelesen: foxess_modbus meldet, dass manche Geräte Holding-Register nicht blockweise lesen.
    let a = read_one(io, PV1_POWER).await? as i16;
    let b = read_one(io, PV2_POWER).await? as i16;
    Ok(f64::from(a).max(0.0) + f64::from(b).max(0.0))
}

/// Freigabe: Fernsteuerung aus (Enable 0), nur nicht, wenn sie schon aus ist. Nicht lesbar = trotzdem schreiben: bei Not-Halt und
/// Dienstende gibt es keinen zweiten Versuch.
async fn release_enable(io: &RegIo) -> JsResult<()> {
    if read_one(io, ENABLE).await.ok() != Some(0) {
        write_single(io, "foxessEnable", ENABLE, 0).await?;
    }
    Ok(())
}

#[derive(Default)]
pub struct FoxessH1 {
    /// Abgelehnte Writes auf 44002 in Folge und Ende der Pause (monotone ms).
    refused: Mutex<(u32, f64)>,
}

impl FoxessH1 {
    fn refused(&self) -> MutexGuard<'_, (u32, f64)> {
        self.refused.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl Vendor for FoxessH1 {
    fn name(&self) -> &'static str {
        "foxess-h1"
    }
    fn defaults(&self) -> Value {
        // Jeder Regelschritt (Takt 10 s) schreibt 44002 als Lebenszeichen gegen den 40-s-Watchdog; kein eigener Lebenszeichen-Takt.
        json!({"keepaliveMs": 0, "deviceRecheckMs": 60000, "maxRegulateEveryMs": 10000})
    }
    fn always_apply(&self) -> bool {
        true
    }
    fn persists(&self) -> bool {
        false
    }
    fn release_without_read(&self) -> bool {
        true
    }
    fn enable_switches(&self) -> &'static [&'static str] {
        &SWITCHES
    }
    async fn read_device(&self, io: &RegIo) -> JsResult<Value> {
        Ok(obj([("enable", read_one(io, ENABLE).await?.into())]))
    }
    /// Kein Besitzbeweis (Grundsatz oben): im Besitz ist DVhub, was es übernommen hat; sonst ist das Gerät frei.
    fn classify(&self, _dev: &Value, owned: bool) -> Class {
        if owned { Class::Ours } else { Class::Neutral }
    }
    /// Netzfrequenz 31009 (0,01 Hz) muss 47–53 oder 57–63 Hz zeigen: sonst antwortet die Karte nicht (G2, KH, H3 …).
    async fn check_device(&self, io: &RegIo) -> JsResult<Option<Value>> {
        let hz = f64::from(read_one(io, GRID_FREQ).await?) * 0.01;
        if (47.0..=53.0).contains(&hz) || (57.0..=63.0).contains(&hz) {
            return Ok(Some(json!({"ok": true})));
        }
        Ok(Some(json!({
            "ok": false,
            "error": "device_not_supported",
            "text": format!("FoxESS: Netzfrequenz 31009 = {hz:.2} Hz ist nicht plausibel — falsche Registerkarte (nur H1/AC1 mit Block 31000) oder Netz weg. DVhub schreibt nichts.")
        })))
    }
    async fn capture(&self, _io: &RegIo, dev: &Value) -> JsResult<Value> {
        Ok(obj([("enable", get(dev, "enable").cloned().unwrap_or(Value::Null))]))
    }
    /// Jeder Schritt: PV frisch lesen, Wort bilden (`ac_word`), Timeout und Enable sicherstellen (nur wenn sie abweichen), zuletzt der
    /// Sollwert. Die Reihenfolge Timeout → Enable → Sollwert wie foxess_modbus.
    async fn apply(&self, io: &RegIo, cmd: &Value, ctx: ApplyCtx<'_>) -> JsResult<Option<Value>> {
        guard(io)?;
        if io.mono() < self.refused().1 {
            return Err(JsError::coded("write_paused", "foxess-h1: 44002 wurde wiederholt abgelehnt — Pause, kein Write"));
        }
        let pv = read_pv(io).await?;
        let w = ac_word(cmd, pv, &ctx.bounds);
        if read_one(io, TIMEOUT).await? != TIMEOUT_S {
            write_single(io, "foxessTimeout", TIMEOUT, TIMEOUT_S).await?;
        }
        if read_one(io, ENABLE).await? != 1 {
            write_single(io, "foxessEnable", ENABLE, 1).await?;
        }
        guard(io)?;
        let r = io.write_checked("foxessActivePower", ACTIVE_POWER, &[w], f64::from(w as i16), "44002").await;
        // Eigene Sperren (Not-Halt, Lesemodus, Schalter) sind keine Ablehnung des Geräts.
        let own =
            |e: &JsError| ["emergency_stop_active", "control_disabled", "gate_blocked", "DVHUB_READ_ONLY"].iter().any(|c| e.code_is(c));
        let mut st = self.refused();
        match &r {
            Ok(_) => *st = (0, 0.0),
            Err(e) if !own(e) => {
                st.0 = st.0.saturating_add(1);
                if st.0 >= PAUSE_AFTER {
                    st.1 = io.mono() + PAUSE_MS;
                }
            }
            Err(_) => {}
        }
        drop(st);
        r.map(|_| None)
    }
    /// Teilfehler bei der Übernahme (Timeout und/oder Freigabe stehen): Fernsteuerung wieder aus.
    async fn rollback_entry(&self, io: &RegIo, _saved: &Value) -> JsResult<bool> {
        Ok(release_enable(io).await.is_ok())
    }
    /// Freigabe, Schalter aus, Herunterfahren, Not-Halt.
    async fn restore(&self, io: &RegIo, _saved: &Value) -> JsResult<()> {
        release_enable(io).await
    }
}

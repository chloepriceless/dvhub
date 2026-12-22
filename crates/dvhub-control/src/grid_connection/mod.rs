//! Netzanschluss-Wächter: der gemessene Netzbezug darf die Leistung des Hausanschlusses nie überschreiten (Christin
//! 06.11.2026).
//!
//! Port der reinen Exporte von Node `services/grid-connection/index.js` @ `feat/vcl-tor` 8c0f34ea. Der Laufzeitdienst
//! `createGridConnectionGuard` (Zeitgeber, Dateien, Writes an Geräte, Not-Halt-Pause) ist **nicht** Teil dieses
//! Bausteins – er gehört in die Schale und ruft die Funktionen hier je Takt auf.
//!
//! * [`resolve`] – Konfig- und Victron-Seite: wirksame Grenze ([`resolve_grid_connection`]), Victron-Grenze aus
//!   Reg. 2714 ([`victron_limit_extra`], [`phase_voltages_from_state`], [`grid_connection_from_state`]), Akku-Hebel
//!   ([`resolve_battery_lever`]), EOS-Grenzen ([`eos_grid_charge_cap_w`], [`eos_grid_import_limit_w`]), Akku-Hilfe
//!   ([`assist_value_w`]), Wallbox-Grenze ([`wallbox_grid_cap_w`]) und Sollwert-Deckel
//!   ([`cap_setpoint_to_grid_connection`]).
//! * [`guard`] – ein Regeltakt als Zustandsautomat ([`guard_step`], [`GuardState::new`]): Akku-Sollwert-Decke,
//!   Lasten kürzen (Reihenfolge), Freigabe mit Rückschalt-Abstand, Fail-safe bei gestörtem Zähler, Akku zuerst bei
//!   Nicht-Victron-Anlagen.
//!
//! **Victron-Grenze ohne Abstand** (Christin 07.11.2026): Reg. 2714 ist die Grenze, kein Abzug; die DVhub-Einstellung
//! gilt mit ihrem Sicherheitsabstand; das strengere Ziel gilt.
//!
//! **Not-Halt** („als ob die Kiste aus ist“): [`guard_step`] kennt keinen Not-Halt. Node pausiert im Dienst (`tick`):
//! im Not-Halt wird `guardStep` gar nicht aufgerufen, der Zustand auf [`GuardState::new`] zurückgesetzt und höchstens
//! die eigene, angehobene Entladegrenze **einmal** auf den Wert davor zurückgeschrieben. Das bildet die Schale ab.

pub mod guard;
pub mod resolve;

pub use guard::*;
pub use resolve::*;

/// Kleinste plausible Grenze (W); darunter ist es ein Tippfehler (W statt kW).
pub const MIN_LIMIT_W: f64 = 2000.0;
/// Größte plausible Grenze (W), Hausanschluss bis Mittelspannung.
pub const MAX_LIMIT_W: f64 = 2_000_000.0;
/// Sicherheitsabstand ab Werk: 3 % der Grenze …
pub const AUTO_MARGIN_PCT: f64 = 3.0;
/// … mindestens 1 kW.
pub const AUTO_MARGIN_MIN_W: f64 = 1000.0;

/// Takte über dem Ziel, bis Geräte gekürzt werden.
pub const ENTER_TICKS: u32 = 2;
/// So lange Luft (gemessene Zeit), bis ein Gerät wieder mehr darf.
pub const RELEASE_MS: f64 = 30_000.0;
/// = 30 s bei 2-s-Abfrage (nur Doku/Tests in Node).
pub const RELEASE_TICKS: u32 = 16;
/// Nach einem Eingriff frühestens so spät freigeben.
pub const HOLD_AFTER_CUT_MS: f64 = 60_000.0;
/// Ungehorsam: Befehl höchstens so oft erzwungen neu.
pub const REASSERT_MS: f64 = 30_000.0;
/// So viele Takte über dem Deckel, bis er erneut gesendet wird.
pub const DISOBEY_TICKS: u32 = 3;
/// Toleranz über dem Deckel (Messung, Anlauf), mindestens 10 %.
pub(crate) const DISOBEY_TOL_W: f64 = 500.0;
/// So lange zählt ein Befehl als „unterwegs“.
pub const OBEY_MS: f64 = 20_000.0;
/// So lange darf der Multi zum Senken seiner Ladung brauchen (über der harten Grenze).
pub const BATTERY_OBEY_MS: f64 = 10_000.0;
/// Unter der harten Grenze (nur im Sicherheitsabstand) bekommt der Multi mehr Zeit.
pub const BATTERY_OBEY_SOFT_MS: f64 = 30_000.0;
/// Übliches Einregeln des Multi um den Sollwert.
pub const BATTERY_TRACK_TOLERANCE_W: f64 = 300.0;
/// So lange gilt ein hängender Akku als hängend.
pub const BATTERY_STUCK_HOLD_MS: f64 = 15.0 * 60_000.0;
/// „Hängt“ endet vorzeitig, sobald die Akku-Ladung seit dem Hängen um so viel stieg (Bezug auf dem Sollwert).
pub const BATTERY_FOLLOW_EVIDENCE_W: f64 = 500.0;
/// Takte ohne frische Messung bis zum Fail-safe.
pub const FAILSAFE_TICKS: u32 = 2;
/// Höchstes Alter des Zählerwerts – 90 s wie beim Netzstrom-Zähler.
pub const METER_MAX_AGE_MS: f64 = crate::grid_share::FIELD_MAX_AGE_MS;
/// Schrittweite aller Grenzen (W).
pub(crate) const STEP_W: f64 = 100.0;

/// Akku-Hilfe (Nicht-Victron): Regelabstand über dem Überschuss.
pub const ASSIST_MARGIN_W: f64 = 200.0;
/// Eigene Quelle der Akku-Hilfe (kein „Wunsch“ einer anderen Quelle).
pub const ASSIST_SOURCE: &str = "grid_connection_assist";
/// Eigene Quelle beim Zurückschreiben der Entladegrenze.
pub const ASSIST_RESTORE_SOURCE: &str = "grid_connection_restore";
/// Anforderungen anderer Quellen (§14a, EOS-Schwelle) gelten so lange ohne Erneuerung.
pub const ASSIST_REQUEST_MAX_AGE_MS: f64 = 120_000.0;

/// „Aus“ für EOS' eigene Bezugsgrenze (1 GW – begrenzt nie; ein `null` setzt den Wert in EOS nicht zurück).
pub const EOS_GRID_IMPORT_OFF_W: f64 = 1_000_000_000.0;

/// Victron-Anlagen am Netzanschluss: dreiphasig angenommen.
pub const VICTRON_ASSUMED_PHASES: usize = 3;
/// So lange gilt ein gelesener Wert von Reg. 2714 (gelesen wird alle 60 s).
pub const VICTRON_LIMIT_MAX_AGE_MS: f64 = 5.0 * 60_000.0;
/// Netzspannung je Phase: nur so frisch, sonst gilt 230 V.
pub const PHASE_VOLTAGE_MAX_AGE_MS: f64 = 2.0 * 60_000.0;
/// Plausible Phasenspannung (V), untere Grenze.
pub(crate) const VOLTAGE_MIN_V: f64 = 150.0;
/// Plausible Phasenspannung (V), obere Grenze.
pub(crate) const VOLTAGE_MAX_V: f64 = 300.0;
/// Hysterese der Victron-Grenze: nach oben erst ab so viel Zuwachs (W).
pub const VICTRON_LIMIT_RAISE_W: f64 = 200.0;

/// Höchste Entladeleistung, die DVhub als Entladegrenze schreibt (Node `server-utils.js` `MAX_BATTERY_DISCHARGE_W`).
pub const MAX_BATTERY_DISCHARGE_W: f64 = 30_000.0;

/// Vorgabe Rückschalt-Abstand (W), Node `GRID_CONNECTION_DEFAULTS.releaseHysteresisW`.
pub const DEFAULT_RELEASE_HYSTERESIS_W: f64 = 1000.0;
/// Vorgabe geschätzte Grundlast (W), Node `GRID_CONNECTION_DEFAULTS.baseLoadW`.
pub const DEFAULT_BASE_LOAD_W: f64 = 1000.0;

/// Node `down(w)`: auf 100 W abrunden.
pub(crate) fn down(w: f64) -> f64 {
    (w / STEP_W).floor() * STEP_W
}

/// Node `up(w)`: auf 100 W aufrunden.
pub(crate) fn up(w: f64) -> f64 {
    (w / STEP_W).ceil() * STEP_W
}

/// `Math.max(...xs)` wie in JS (leer → −∞, NaN gewinnt, +0 > −0).
pub(crate) fn max_all(xs: impl IntoIterator<Item = f64>) -> f64 {
    xs.into_iter().fold(f64::NEG_INFINITY, crate::js::max)
}

/// `Math.min(...xs)` wie in JS (leer → +∞, NaN gewinnt, −0 < +0).
pub(crate) fn min_all(xs: impl IntoIterator<Item = f64>) -> f64 {
    xs.into_iter().fold(f64::INFINITY, crate::js::min)
}

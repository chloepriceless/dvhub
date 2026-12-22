//! Grundtypen für dvhub-rs.
//!
//! * Einheiten als Newtypes ([`Watt`], [`WattHour`], [`Percent`], [`Ampere`]) – verhindern
//!   Verwechslungen in der Fachlogik.
//! * Uhr als Trait ([`Clock`]) – Leitsatz 1 (ARCHITEKTUR.md): Uhr nur über die Schale, damit
//!   Replay und Schatten dieselbe Zeit sehen wie Node.
//! * JS-Zahlensemantik ([`js`]) – Node rechnet z. B. `Number(v.toFixed(3))`; Rust muss
//!   bitgleich runden, sonst weichen Steuerwerte im Schatten ab (PLAN.md R1).

pub mod disk;
pub mod input_push;
pub mod js;
pub mod jsdate;
pub mod jsvalue;
pub mod modbus_write;
pub mod mqtt_auth;
pub mod telemetry;
pub mod tz;
pub mod zones;

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;

macro_rules! unit {
    ($(#[$m:meta])* $name:ident, $sym:literal) => {
        $(#[$m])*
        ///
        /// Feld privat: nur über [`new`](Self::new) (weist NaN/∞ ab) – kein `Watt(f64::NAN)` möglich.
        #[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Serialize, Deserialize)]
        #[serde(try_from = "f64", into = "f64")]
        pub struct $name(f64);
        impl $name {
            pub const UNIT: &'static str = $sym;
            pub const ZERO: Self = Self(0.0);
            /// `None` für NaN/±∞.
            pub fn new(v: f64) -> Option<Self> {
                v.is_finite().then_some(Self(v))
            }
            pub fn value(self) -> f64 {
                self.0
            }
            pub fn abs(self) -> Self {
                Self(self.0.abs())
            }
            pub fn max(self, o: Self) -> Self {
                Self(self.0.max(o.0))
            }
            pub fn min(self, o: Self) -> Self {
                Self(self.0.min(o.0))
            }
        }
        impl TryFrom<f64> for $name {
            type Error = String;
            fn try_from(v: f64) -> Result<Self, String> {
                Self::new(v).ok_or_else(|| format!("{}: kein endlicher Wert ({v})", stringify!($name)))
            }
        }
        impl From<$name> for f64 {
            fn from(v: $name) -> f64 {
                v.0
            }
        }
        impl std::ops::Add for $name {
            type Output = Self;
            /// Überlauf sättigt bei ±f64::MAX – nie ∞/NaN im Typ.
            fn add(self, o: Self) -> Self {
                Self((self.0 + o.0).clamp(f64::MIN, f64::MAX))
            }
        }
        impl std::ops::Sub for $name {
            type Output = Self;
            fn sub(self, o: Self) -> Self {
                Self((self.0 - o.0).clamp(f64::MIN, f64::MAX))
            }
        }
        impl std::ops::Neg for $name {
            type Output = Self;
            fn neg(self) -> Self {
                Self(-self.0)
            }
        }
        /// Skalieren mit einer endlichen Zahl; ein nicht endliches Ergebnis wird 0 (nie NaN im Typ).
        impl std::ops::Mul<f64> for $name {
            type Output = Self;
            fn mul(self, k: f64) -> Self {
                Self::new(self.0 * k).unwrap_or(Self::ZERO)
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{} {}", self.0, $sym)
            }
        }
    };
}

unit!(/// Leistung in W (Vorzeichen bedeutet nichts Festes – Richtung über [`GridFlow`]).
    Watt, "W");
unit!(/// Energie in Wh.
    WattHour, "Wh");
unit!(/// Prozent (SoC, Grenzen).
    Percent, "%");
unit!(/// Strom in A.
    Ampere, "A");
unit!(/// Spannung in V.
    Volt, "V");
unit!(/// Preis in ct/kWh.
    CtPerKwh, "ct/kWh");

impl Watt {
    pub fn from_kw(kw: f64) -> Option<Self> {
        Self::new(kw * 1000.0)
    }
    /// Energie über eine Dauer (Stunden).
    pub fn over_hours(self, h: f64) -> WattHour {
        WattHour::new(self.0 * h).unwrap_or(WattHour::ZERO)
    }
}

impl Ampere {
    /// Leistung eines Stroms je Phase bei gegebener Spannung und Phasenzahl (P = I · U · n).
    /// Bewusst ausdrücklich: die Netzanschluss-Grenze (Victron 2714, A je Phase) war in Node fest
    /// dreiphasig (STEUERLOGIK-INVENTAR §3.3).
    pub fn power(self, per_phase: Volt, phases: u8) -> Watt {
        Watt::new(self.0 * per_phase.0 * f64::from(phases)).unwrap_or(Watt::ZERO)
    }
}

/// Bedeutung des Vorzeichens am Netzzähler (`gridPositiveMeans`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridSign {
    PositiveIsImport,
    PositiveIsFeedIn,
}

/// Netzfluss mit Richtung statt Vorzeichen (`gridDirection` in server-utils.js).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridFlow {
    Import(Watt),
    Export(Watt),
    Neutral,
}

impl GridFlow {
    pub fn from_signed(raw: Watt, sign: GridSign) -> Self {
        let v = raw.value();
        if v == 0.0 {
            return Self::Neutral;
        }
        let exporting = match sign {
            GridSign::PositiveIsFeedIn => v > 0.0,
            GridSign::PositiveIsImport => v < 0.0,
        };
        if exporting { Self::Export(raw.abs()) } else { Self::Import(raw.abs()) }
    }
    pub fn import(self) -> Watt {
        if let Self::Import(w) = self { w } else { Watt::ZERO }
    }
    pub fn export(self) -> Watt {
        if let Self::Export(w) = self { w } else { Watt::ZERO }
    }
}

/// Messwert mit Herkunft und Zeit. Fachlogik, die z. B. entladen will, verlangt ein
/// [`Fresh`] – das gibt es nur über [`Measured::fresh`] mit eingespeister Uhr.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measured<T> {
    pub value: T,
    /// Zeitpunkt der erfolgreichen Messung (Uhr der Schale).
    pub at_ms: EpochMs,
}

/// Nachweislich frischer Messwert (Alter ≤ Grenze zum Prüfzeitpunkt). Nur über [`Measured::fresh`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fresh<T> {
    value: T,
    at_ms: EpochMs,
}

impl<T: Copy> Measured<T> {
    /// Frisch, wenn `0 ≤ now − at ≤ max_age`. Messzeit in der Zukunft gilt nicht als frisch.
    pub fn fresh(&self, now_ms: EpochMs, max_age_ms: i64) -> Option<Fresh<T>> {
        let age = now_ms - self.at_ms;
        (self.at_ms > 0 && (0..=max_age_ms).contains(&age)).then_some(Fresh { value: self.value, at_ms: self.at_ms })
    }
}

impl<T: Copy> Fresh<T> {
    pub fn value(&self) -> T {
        self.value
    }
    pub fn at_ms(&self) -> EpochMs {
        self.at_ms
    }
}

/// Millisekunden seit Unix-Epoche (wie `Date.now()` in Node).
pub type EpochMs = i64;

/// Uhr der Schale. Fachlogik bekommt `now` nur hierüber (BAUPLAN A11, T-NZ-002):
///
/// * [`Clock::now_ms`] – Wanduhr (`Date.now()`), nur für **Zeitpunkte** (Zeitstempel, Kalender, Preise je Slot).
/// * [`Clock::mono`] – monotone Uhr (`performance.now()` in Node `services/mono-clock.js`), für **Abstände, Fristen
///   und Frische**. Springt die Wanduhr (NTP, Zeitumstellung von Hand), läuft sie unbeirrt weiter.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> EpochMs;
    /// Monotone Zeit. Vorgabe: [`std::time::Instant::now`]; Test-Uhren überschreiben das ([`FakeClock`]).
    fn mono(&self) -> Instant {
        Instant::now()
    }
}

/// Echte Systemuhr.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> EpochMs {
        let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
    }
}

/// Stellbare Uhr für Tests und Replay (springt von Ereignis zu Ereignis).
///
/// Wanduhr und monotone Uhr sind getrennt stellbar: [`FakeClock::advance`] lässt beide gleich weit laufen,
/// [`FakeClock::set`] stellt nur die Wanduhr (Uhrsprung), [`FakeClock::advance_mono`] nur die monotone.
#[derive(Debug, Clone)]
pub struct FakeClock {
    wall: Arc<AtomicI64>,
    mono_ms: Arc<AtomicI64>,
    base: Instant,
}

impl Default for FakeClock {
    fn default() -> Self {
        Self::new(0)
    }
}

impl FakeClock {
    pub fn new(start_ms: EpochMs) -> Self {
        Self { wall: Arc::new(AtomicI64::new(start_ms)), mono_ms: Arc::new(AtomicI64::new(0)), base: Instant::now() }
    }
    /// Nur die Wanduhr stellen (Uhrsprung); die monotone Uhr bleibt stehen.
    pub fn set(&self, ms: EpochMs) {
        self.wall.store(ms, Ordering::SeqCst);
    }
    /// Zeit vergeht: Wanduhr und monotone Uhr laufen um `ms` weiter (negativ: nur die Wanduhr springt zurück).
    pub fn advance(&self, ms: i64) {
        self.wall.fetch_add(ms, Ordering::SeqCst);
        if ms > 0 {
            self.mono_ms.fetch_add(ms, Ordering::SeqCst);
        }
    }
    /// Nur die monotone Uhr weiterlaufen lassen (z. B. Ruhezustand ohne Wanduhr-Abgleich).
    pub fn advance_mono(&self, ms: u64) {
        self.mono_ms.fetch_add(i64::try_from(ms).unwrap_or(i64::MAX), Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> EpochMs {
        self.wall.load(Ordering::SeqCst)
    }
    fn mono(&self) -> Instant {
        let off = u64::try_from(self.mono_ms.load(Ordering::SeqCst)).unwrap_or(0);
        self.base + std::time::Duration::from_millis(off)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_clock_springt() {
        let c = FakeClock::new(1_000);
        c.advance(500);
        assert_eq!(c.now_ms(), 1_500);
        c.set(42);
        assert_eq!(c.now_ms(), 42);
    }

    #[test]
    fn fake_clock_mono_unabhaengig_von_der_wanduhr() {
        let c = FakeClock::new(1_000);
        let m0 = c.mono();
        c.set(-5_000_000); // Wanduhr springt weit zurück
        assert_eq!(c.mono(), m0, "Uhrsprung bewegt die monotone Uhr nicht");
        c.advance(250);
        assert_eq!(c.mono() - m0, std::time::Duration::from_millis(250));
        c.advance(-100); // Rücksprung der Wanduhr: monoton bleibt stehen
        assert_eq!(c.mono() - m0, std::time::Duration::from_millis(250));
        c.advance_mono(50);
        assert_eq!(c.mono() - m0, std::time::Duration::from_millis(300));
        assert_eq!(c.now_ms(), -5_000_000 + 150);
    }

    #[test]
    fn einheit_anzeige_und_rechnen() {
        let w = Watt::new(-40.0).expect("w");
        assert_eq!(w.to_string(), "-40 W");
        assert!(Watt::new(f64::NAN).is_none() && Watt::new(f64::INFINITY).is_none());
        assert_eq!((w + Watt::new(50.0).expect("w")).value(), 10.0);
        assert_eq!((w * f64::NAN), Watt::ZERO, "nie NaN im Typ");
        assert_eq!(Watt::new(2000.0).expect("w").over_hours(0.5).value(), 1000.0);
        assert_eq!(Ampere::new(16.0).expect("a").power(Volt::new(230.0).expect("v"), 3).value(), 11040.0);
        assert!(serde_json::from_str::<Watt>("1e400").is_err());
        let max = Watt::new(f64::MAX).expect("w");
        let s = max + max;
        assert!(s.value().is_finite() && s.value() == f64::MAX, "Überlauf sättigt");
        assert!((s - (-max)).value().is_finite());
        assert!((Watt::new(f64::MIN).expect("w") - max).value().is_finite());
    }

    #[test]
    fn richtung_statt_vorzeichen_wie_griddirection() {
        // gridDirection(value, gridPositiveMeans): Standard feed_in = positiv ist Einspeisung.
        let w = |x| Watt::new(x).expect("w");
        assert_eq!(GridFlow::from_signed(w(500.0), GridSign::PositiveIsFeedIn), GridFlow::Export(w(500.0)));
        assert_eq!(GridFlow::from_signed(w(-500.0), GridSign::PositiveIsFeedIn), GridFlow::Import(w(500.0)));
        assert_eq!(GridFlow::from_signed(w(500.0), GridSign::PositiveIsImport), GridFlow::Import(w(500.0)));
        assert_eq!(GridFlow::from_signed(w(0.0), GridSign::PositiveIsImport), GridFlow::Neutral);
        assert_eq!(GridFlow::from_signed(w(-300.0), GridSign::PositiveIsImport).export(), w(300.0));
    }

    #[test]
    fn frische_als_typ() {
        let m = Measured { value: 55.0, at_ms: 10_000 };
        assert!(m.fresh(100_000, 90_000).is_some());
        assert!(m.fresh(100_001, 90_000).is_none(), "älter als 90 s");
        assert!(m.fresh(9_000, 90_000).is_none(), "Messzeit in der Zukunft");
        assert!(Measured { value: 1.0, at_ms: 0 }.fresh(1, 90_000).is_none(), "nie gemessen");
        assert_eq!(m.fresh(20_000, 90_000).map(|f| f.value()), Some(55.0));
    }
}

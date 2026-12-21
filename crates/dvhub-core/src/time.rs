//! Ortszeit für Meldungen (08.12.2026).
//!
//! Node formatiert Uhrzeiten in Meldungen mit `new Date(ms).toLocaleTimeString('de-DE')` in der Zeitzone des
//! Prozesses; DVhub läuft auf allen Zielgeräten in Europe/Berlin (`TZ` der Unit bzw. des Containers). Alle Pakete
//! formatieren darüber gleich, statt UTC zu schreiben. Ohne `chrono` (Workspace-Regel): Sommerzeit-Regeln aus
//! [`dvhub_types::tz::berlin_offset_ms`].

use dvhub_types::tz::berlin_offset_ms;

const DAY_MS: i64 = 86_400_000;

/// Zeitzonen, die die Hilfe kennt. Alles andere fällt auf Europe/Berlin zurück (wie ein DVhub-Gerät).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LocalZone {
    #[default]
    Berlin,
    Utc,
}

impl LocalZone {
    /// Aus einem IANA-Namen (`schedule.timezone`, `TZ`): `UTC`/`Etc/UTC`/`GMT` → UTC, sonst Berlin.
    pub fn from_name(name: Option<&str>) -> Self {
        match name.map(str::trim) {
            Some("UTC" | "Etc/UTC" | "GMT" | "Etc/GMT" | "Z") => Self::Utc,
            _ => Self::Berlin,
        }
    }

    /// Zone des Prozesses, wie Node sie für `toLocale*` nimmt: die von `apply_system_time_zone` gemerkte Zone aus
    /// `schedule.timezone` (Node setzt damit `process.env.TZ`, `system-timezone.js:31–41`), vorher `TZ`; sonst Berlin.
    pub fn process() -> Self {
        let tz = dvhub_config::system_timezone::process_time_zone().lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        Self::from_name(tz.as_deref())
    }

    /// Abstand zu UTC (ms) für einen UTC-Zeitpunkt.
    pub fn offset_ms(self, utc_ms: i64) -> i64 {
        match self {
            Self::Berlin => berlin_offset_ms(utc_ms),
            Self::Utc => 0,
        }
    }
}

/// `new Date(ms).toLocaleTimeString('de-DE')` → `HH:MM:SS` (24 h, zweistellig) in der Zone `zone`.
pub fn local_hms(wall_ms: i64, zone: LocalZone) -> String {
    let local = wall_ms + zone.offset_ms(wall_ms);
    let r = local.rem_euclid(DAY_MS);
    format!("{:02}:{:02}:{:02}", r / 3_600_000, (r / 60_000) % 60, (r / 1000) % 60)
}

/// Wie [`local_hms`] in der Zone des Prozesses ([`LocalZone::process`]).
pub fn local_hms_process(wall_ms: i64) -> String {
    local_hms(wall_ms, LocalZone::process())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winter_sommer_und_utc() {
        // 2026-01-15T12:34:56Z → 13:34:56 MEZ
        assert_eq!(local_hms(1_768_480_496_000, LocalZone::Berlin), "13:34:56");
        // 2026-07-15T12:34:56Z → 14:34:56 MESZ
        assert_eq!(local_hms(1_784_118_896_000, LocalZone::Berlin), "14:34:56");
        assert_eq!(local_hms(1_784_118_896_000, LocalZone::Utc), "12:34:56");
        // Mitternacht-Übergang: 2026-12-08T23:30:00Z → 00:30:00 MEZ
        assert_eq!(local_hms(1_796_772_600_000, LocalZone::Berlin), "00:30:00");
    }

    #[test]
    fn zonen_namen() {
        assert_eq!(LocalZone::from_name(Some("Europe/Berlin")), LocalZone::Berlin);
        assert_eq!(LocalZone::from_name(Some("Etc/UTC")), LocalZone::Utc);
        assert_eq!(LocalZone::from_name(None), LocalZone::Berlin);
    }
}

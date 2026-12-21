//! Messwerte, wie sie zwischen den Paketen reisen (Port `Telemetry`/`TelemetrySink` in `dvhub-core`).
//!
//! Node hält die Live-Werte in `state.meter`/`state.victron` (Felder siehe `runtime-state.js` `METER_FIELDS`,
//! `VICTRON_FIELDS`) und schreibt Reihen über `telemetry-runtime.js` als Zeilen
//! `{seriesKey, ts, value, unit, source, scope}` in `timeseries_samples`. Rust führt beides in einer Form:
//!
//! * [`LiveSample`] – ein Wert einer Reihe zu einem Zeitpunkt (Wanduhr) samt monotonem Stempel (A11).
//! * [`LiveSnapshot`] – der jeweils letzte Wert je Reihe (für Regeltakt, Status, App).
//!
//! Reihen-Schlüssel sind die Node-Schlüssel (`grid_total_w`, `soc`, `batteryPowerW`, …) – `dvhub-read` legt die Liste fest,
//! `dvhub-store` schreibt sie wortgleich in die Datenbank.

use crate::EpochMs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Instant;

/// Herkunft eines Messwerts (Node `source`-Spalte; `local_poll` = eigene 5-s-Werte, siehe `live-minutes.js`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleSource {
    /// Eigene Abfrage (Modbus/MQTT/HTTP) – Node `local_poll`.
    LocalPoll,
    /// Von außen geschoben (Loxone/HA, `services/input-push.js`).
    InputPush,
    /// Aus einem Import (VRM, Rückfüllung).
    Import,
    /// Berechnet (Energiebilanz, Flussaufteilung).
    Derived,
    /// Sonstige, wortgleich aus Node übernommene Kennung.
    Other(String),
}

impl SampleSource {
    /// Node-Schreibweise für die Spalte `source`.
    pub fn node_name(&self) -> &str {
        match self {
            Self::LocalPoll => "local_poll",
            Self::InputPush => "input_push",
            Self::Import => "import",
            Self::Derived => "derived",
            Self::Other(s) => s,
        }
    }
}

/// Ein Messwert einer Reihe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveSample {
    /// Reihen-Schlüssel wie Node (`series_key`).
    pub series: String,
    /// Zeitpunkt (Wanduhr, ms).
    pub ts_ms: EpochMs,
    /// Monotoner Stempel beim Empfang (A11) – nur im Prozess gültig, wird nie gespeichert.
    #[serde(skip, default = "Instant::now")]
    pub mono: Instant,
    /// Wert; `None` = Reihe gelesen, aber ohne gültigen Wert (Node `null`).
    pub value: Option<f64>,
    /// Einheit wie Node (`W`, `%`, `Wh`, …).
    pub unit: Option<String>,
    pub source: SampleSource,
    /// Schnappschuss veraltet (Node `meta: {stale: true}` aus `liveSnapshotStale`): zählt in `energy_slots_15m` als
    /// Energie, nicht als Abdeckung. Setzt `dvhub-read`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

/// Letzter Wert je Reihe.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveSnapshot {
    /// Zeitpunkt des Schnappschusses (Wanduhr).
    pub at_ms: EpochMs,
    pub values: BTreeMap<String, LiveSample>,
}

impl LiveSnapshot {
    /// Wert einer Reihe, wenn vorhanden und endlich.
    pub fn value(&self, series: &str) -> Option<f64> {
        self.values.get(series).and_then(|s| s.value).filter(|v| v.is_finite())
    }

    /// Wert einer Reihe, wenn er höchstens `max_age` alt ist (gemessen mit der monotonen Uhr, A11).
    pub fn fresh_value(&self, series: &str, now_mono: Instant, max_age: std::time::Duration) -> Option<f64> {
        let s = self.values.get(series)?;
        (now_mono.saturating_duration_since(s.mono) <= max_age).then_some(s.value).flatten().filter(|v| v.is_finite())
    }

    /// Wert übernehmen (neuer Stand je Reihe).
    pub fn apply(&mut self, s: LiveSample) {
        self.at_ms = self.at_ms.max(s.ts_ms);
        self.values.insert(s.series.clone(), s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(series: &str, v: Option<f64>, mono: Instant) -> LiveSample {
        LiveSample {
            series: series.into(),
            ts_ms: 1_000,
            mono,
            value: v,
            unit: Some("W".into()),
            source: SampleSource::LocalPoll,
            stale: false,
        }
    }

    #[test]
    fn frische_nach_monotoner_uhr() {
        let t0 = Instant::now();
        let mut snap = LiveSnapshot::default();
        snap.apply(sample("grid_total_w", Some(1200.0), t0));
        let d = std::time::Duration::from_secs(5);
        assert_eq!(snap.fresh_value("grid_total_w", t0 + d, d), Some(1200.0));
        assert_eq!(snap.fresh_value("grid_total_w", t0 + d + std::time::Duration::from_millis(1), d), None);
        assert_eq!(snap.value("fehlt"), None);
        snap.apply(sample("soc", Some(f64::NAN), t0));
        assert_eq!(snap.value("soc"), None, "NaN gilt nicht als Wert");
        assert_eq!(SampleSource::LocalPoll.node_name(), "local_poll");
    }
}

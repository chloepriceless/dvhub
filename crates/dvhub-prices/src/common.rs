//! Gemeinsame Helfer der Anbieter-Abrufe (Node `services/tariff-provider/common.js` @84694cce).

use crate::fetch::{Fetch, FetchError, Request};
use crate::js::{self, jnum};
use crate::tz;
use serde_json::{Value, json};

pub const QUARTER_MS: i64 = 15 * 60 * 1000;
pub const HOUR_MS: i64 = 60 * 60 * 1000;
pub const REQUEST_TIMEOUT_MS: u64 = 30_000;

/// Node `TariffProviderError`: `code` = `auth` (Zugangsdaten falsch/abgelaufen), `no_contract`, `network`, `api`
/// (Fehlerantwort), `format` (unerwartete Daten) und einige mehr (`auth_token`, `not_configured`, …).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct TariffProviderError {
    pub code: String,
    pub message: String,
}

impl TariffProviderError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

pub type TpResult<T> = Result<T, TariffProviderError>;

/// Node-Fehlertext eines Netzfehlers (`error?.cause?.code || error?.name`).
pub fn net_kind(e: &FetchError) -> String {
    match e {
        FetchError::Timeout => "TimeoutError".into(),
        FetchError::Network(c) => c.clone(),
    }
}

/// `postJson`: POST mit Zeitlimit, liefert `(status, json)`; Fehlerantworten mit JSON-Körper inklusive.
pub async fn post_json(fetch: &dyn Fetch, url: &str, headers: &[(&str, &str)], body: String) -> TpResult<(u16, Value)> {
    // Tibber und LichtBlick: Node-`fetch` folgt Umleitungen.
    let mut req = Request::post(url, body, REQUEST_TIMEOUT_MS).follow();
    for (k, v) in headers {
        req = req.header(k, *v);
    }
    let res = fetch.fetch(req).await.map_err(|e| TariffProviderError::new("network", format!("Netzwerkfehler: {}", net_kind(&e))))?;
    let text = res.text();
    let json = if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::Null) };
    Ok((res.status, json))
}

/// Ein Preis-Abschnitt (Beginn ms, ct/kWh, Dauer ms).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slot {
    pub ts: i64,
    pub ct_kwh: f64,
    pub duration_ms: i64,
}

impl Slot {
    pub fn to_json(&self) -> Value {
        json!({ "ts": self.ts, "ctKwh": jnum(self.ct_kwh), "durationMs": self.duration_ms })
    }
}

/// Ein Preis-Punkt (Beginn als JSON-Zeit, ct/kWh).
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    pub ts: Value,
    pub ct_kwh: f64,
}

/// `pointsToSlots`: Dauer bis zum nächsten Punkt, der letzte so lang wie sein Vorgänger (sonst 15 min). Lücken > 1 h
/// werden nicht überbrückt. Gleicher Beginn: der erste (nach stabiler Sortierung) gilt.
pub fn points_to_slots(points: &[Point]) -> Vec<Slot> {
    let mut sorted: Vec<(i64, f64)> =
        points.iter().filter_map(|p| js::ts_of(Some(&p.ts)).map(|t| (t, p.ct_kwh))).filter(|(_, c)| c.is_finite()).collect();
    sorted.sort_by_key(|p| p.0);
    let mut out: Vec<Slot> = Vec::with_capacity(sorted.len());
    for i in 0..sorted.len() {
        if i > 0 && sorted[i].0 == sorted[i - 1].0 {
            continue;
        }
        let prev = out.last().map(|s| s.duration_ms);
        let mut d = match sorted.get(i + 1) {
            Some(n) => n.0 - sorted[i].0,
            None => prev.unwrap_or(QUARTER_MS),
        };
        if d <= 0 || d > HOUR_MS {
            d = prev.unwrap_or(QUARTER_MS);
        }
        out.push(Slot { ts: sorted[i].0, ct_kwh: sorted[i].1, duration_ms: d });
    }
    out
}

/// `pointsToSlots` für JSON-Punkte `{ts, ctKwh}` (Golden-Vektoren).
pub fn points_to_slots_json(points: &Value) -> Value {
    let pts: Vec<Point> = points
        .as_array()
        .map(|a| a.iter().map(|p| Point { ts: p.get("ts").cloned().unwrap_or(Value::Null), ct_kwh: js::number(p.get("ctKwh")) }).collect())
        .unwrap_or_default();
    Value::Array(points_to_slots(&pts).iter().map(Slot::to_json).collect())
}

/// `localDateOf(ms, timeZone)`.
pub fn local_date_of(ms: i64, time_zone: &str) -> String {
    tz::local_date(ms, time_zone)
}

/// `addDaysToDate(date, days)`; ungültiges Datum → `"Invalid"` wie JS (`RangeError` bei toISOString – Node wirft).
pub fn add_days_to_date(date: &str, days: i64) -> Option<String> {
    tz::add_days(date, days)
}

/// `localMidnight(date, timeZone)` → `{ ms, iso }`.
pub fn local_midnight(date: &str, time_zone: &str) -> Option<(i64, String)> {
    tz::local_midnight(date, time_zone)
}

/// `localMinuteOfDay(ms, timeZone)`.
pub fn local_minute_of_day(ms: i64, time_zone: &str) -> i64 {
    tz::local_minute_of_day(ms, time_zone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_aus_punkten() {
        // Node tariff-provider-clients.test.js „pointsToSlots: Dauer aus dem Abstand, Stundenwerte bleiben Stunden“
        let h = points_to_slots(&[
            Point { ts: json!("2026-11-01T01:00:00Z"), ct_kwh: 2.0 },
            Point { ts: json!("2026-11-01T00:00:00Z"), ct_kwh: 1.0 },
        ]);
        assert_eq!(h.iter().map(|s| s.duration_ms).collect::<Vec<_>>(), vec![3_600_000, 3_600_000]);
        assert_eq!(h[0].ct_kwh, 1.0, "sortiert");
        assert_eq!(points_to_slots(&[Point { ts: json!("2026-11-01T00:00:00Z"), ct_kwh: 5.0 }])[0].duration_ms, 900_000);
    }
}

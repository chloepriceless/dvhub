//! Spitzenwerte für Peak Shaving (Port [`dvhub_core::ports::PeakStore`]) – Node
//! `telemetry-store-pg.js` @84694cce: `getGridImportPeak` (`GRID_IMPORT_PEAK_SQL`) und `getPeakBillingMonths`
//! (`PEAK_BILLING_MONTHS_SQL`). Abfragen wortgleich, Nachbearbeitung wie Node (`Math.round(kWh × 4000)`,
//! `new Date(…).toISOString()`, `Number(x) || 0`).

use crate::rows::js_num;
use crate::sql::{DbError, DbResult, iso, num, parse_iso_ms, ts_ms};
use crate::telemetry_store_pg::Store;
use dvhub_types::js::math_round;
use serde_json::{Value, json};

/// Node `GRID_IMPORT_PEAK_SQL`.
pub const GRID_IMPORT_PEAK_SQL: &str = "
      WITH per_slot AS (
        SELECT slot_start_utc, MAX(value_num) AS value_num
        FROM energy_slots_15m
        WHERE series_key = 'grid_import_w'
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
          AND value_num IS NOT NULL
        GROUP BY slot_start_utc
      )
      SELECT slot_start_utc, value_num FROM per_slot
      ORDER BY value_num DESC, slot_start_utc ASC
      LIMIT 1
    ";

/// Node `PEAK_BILLING_MONTHS_SQL`.
pub const PEAK_BILLING_MONTHS_SQL: &str = "
      WITH g AS (
        SELECT slot_start_utc, MAX(value_num) AS imp
        FROM energy_slots_15m
        WHERE series_key = 'grid_import_w'
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
          AND value_num IS NOT NULL
        GROUP BY slot_start_utc
      ), b AS (
        SELECT slot_start_utc, MAX(value_num) AS dis
        FROM energy_slots_15m
        WHERE series_key = 'battery_discharge_w'
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
          AND value_num IS NOT NULL
        GROUP BY slot_start_utc
      ), j AS (
        SELECT g.slot_start_utc, g.imp, b.dis,
               to_char(g.slot_start_utc AT TIME ZONE $3, 'YYYY-MM') AS ym
        FROM g LEFT JOIN b USING (slot_start_utc)
      )
      SELECT ym,
             SUM(imp) AS energy_kwh,
             MAX(imp) AS peak_kwh,
             (ARRAY_AGG(slot_start_utc ORDER BY imp DESC, slot_start_utc ASC))[1] AS peak_slot,
             -- Fehlender Akku-Wert zählt als 0 (Untergrenze): sonst läge die Spitze „ohne Akku“ unter der gemessenen,
             -- wenn gerade die Spitzen-Viertelstunde keinen Akku-Wert hat (Codex Integration 24.11.). Ganz ohne
             -- Akku-Werte bleibt sie unbekannt.
             CASE WHEN COUNT(dis) > 0 THEN MAX(imp + COALESCE(dis, 0)) END AS uncapped_kwh,
             COUNT(*) AS slots,
             COUNT(dis) AS battery_slots
      FROM j
      GROUP BY ym
      ORDER BY ym
    ";

/// Node `isoTimestamp(input = new Date())`: fehlend → jetzt, Zahl → ms, Text → `Date.parse`; ungültig wirft
/// `RangeError: Invalid time value`.
fn iso_timestamp(v: Option<&Value>, now_ms: i64) -> DbResult<String> {
    let ms = match v {
        None => Some(now_ms),
        Some(Value::Null) => Some(0),
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()).map(|x| x as i64),
        Some(Value::String(s)) => parse_iso_ms(s),
        Some(_) => None,
    };
    ms.map(iso).ok_or_else(|| DbError::msg("Invalid time value"))
}

/// `Number(x) || 0`.
fn num_or0(v: Option<&Value>) -> f64 {
    num(v).filter(|x| *x != 0.0).unwrap_or(0.0)
}

impl Store {
    /// Node `getGridImportPeak({ start, end })` → `{ slotStart, powerW, energyKwh }` oder `null`.
    pub async fn get_grid_import_peak(&self, start: Option<&Value>, end: Option<&Value>) -> DbResult<Value> {
        let now = self.clock_ms();
        let r = self.db().query(GRID_IMPORT_PEAK_SQL, &[json!(iso_timestamp(start, now)?), json!(iso_timestamp(end, now)?)]).await?;
        let Some(row) = r.rows.first() else { return Ok(Value::Null) };
        let raw = row.get("value_num");
        let Some(kwh) = raw.filter(|v| !v.is_null()).and_then(|v| num(Some(v))) else { return Ok(Value::Null) };
        let slot = ts_ms(row.get("slot_start_utc")).map(iso).ok_or_else(|| DbError::msg("Invalid time value"))?;
        Ok(json!({"slotStart": slot, "powerW": js_num(math_round(kwh * 4000.0)), "energyKwh": js_num(kwh)}))
    }

    /// Node `getPeakBillingMonths({ start, end, timeZone = 'Europe/Berlin' })`.
    pub async fn get_peak_billing_months(&self, start: Option<&Value>, end: Option<&Value>, time_zone: Option<&Value>) -> DbResult<Value> {
        let now = self.clock_ms();
        // `String(timeZone || 'Europe/Berlin')`
        let tz = match time_zone {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::Number(n)) if n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()) => {
                crate::sql::js_number_string(n.as_f64().unwrap_or(0.0))
            }
            Some(Value::Bool(true)) => "true".into(),
            Some(Value::Array(_) | Value::Object(_)) => "[object Object]".into(),
            _ => "Europe/Berlin".into(),
        };
        let r = self
            .db()
            .query(PEAK_BILLING_MONTHS_SQL, &[json!(iso_timestamp(start, now)?), json!(iso_timestamp(end, now)?), json!(tz)])
            .await?;
        let rows: Vec<Value> = r
            .rows
            .iter()
            .map(|row| {
                let peak_slot =
                    row.get("peak_slot").filter(|v| !v.is_null() && v.as_str() != Some("")).and_then(|v| ts_ms(Some(v))).map(iso);
                let uncapped = row.get("uncapped_kwh").filter(|v| !v.is_null());
                json!({
                    "ym": row.get("ym").map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string)).unwrap_or_default(),
                    "energyKwh": js_num(num_or0(row.get("energy_kwh"))),
                    "peakW": num(row.get("peak_kwh")).map_or(Value::Null, |k| js_num(math_round(k * 4000.0))),
                    "peakSlot": peak_slot,
                    "uncappedPeakW": uncapped.and_then(|u| num(Some(u))).map_or(Value::Null, |k| js_num(math_round(k * 4000.0))),
                    "slots": js_num(num_or0(row.get("slots"))),
                    "batterySlots": js_num(num_or0(row.get("battery_slots"))),
                })
            })
            .collect();
        Ok(Value::Array(rows))
    }
}

/// Port [`dvhub_core::ports::PeakStore`] auf dem Datenbank-Dienst (eingesetzt mit `ctx.db` in [`crate::db_port`]).
pub struct PgPeakStore(pub std::sync::Arc<crate::service::StoreRuntime>);

#[async_trait::async_trait]
impl dvhub_core::ports::PeakStore for PgPeakStore {
    async fn grid_import_peak(&self, period: Value) -> Result<Value, String> {
        let s = self.0.store.get().cloned().ok_or_else(|| "telemetry store not ready".to_string())?;
        s.get_grid_import_peak(period.get("start"), period.get("end")).await.map_err(|e| e.message)
    }
    async fn peak_billing_months(&self, q: Value) -> Result<Value, String> {
        let s = self.0.store.get().cloned().ok_or_else(|| "telemetry store not ready".to_string())?;
        s.get_peak_billing_months(q.get("start"), q.get("end"), q.get("timeZone")).await.map_err(|e| e.message)
    }
}

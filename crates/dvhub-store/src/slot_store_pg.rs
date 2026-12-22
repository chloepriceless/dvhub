//! Port `SlotStore` – Node `telemetry-store-pg.js` @84694cce:
//! `listPvActualSlots`/`listLoadActualSlots`/`listBatteryActualSlots` (:2638/:2666/:2686) und `writeForecastPoints`
//! (:2561). Abfragen wortgleich, Nachbearbeitung wie Node (je Slot der erste Treffer, `local_live` vor `vrm_import`).

use crate::rows::{js_num, js_number};
use crate::sql::{DbError, DbResult, Sql, in_transaction, iso, ts_ms};
use crate::telemetry_store_pg::Store;
use serde_json::{Value, json};
use std::collections::HashSet;

/// Reihen, die Node über eigene Funktionen anbietet (`listPvActualSlots`, `listLoadActualSlots`,
/// `listBatteryActualSlots`).
pub const ACTUAL_SLOT_SERIES: [&str; 3] = ["pv_total_w", "load_power_w", "battery_power_w"];

/// Node-Abfrage der drei `list*ActualSlots` (nur `series_key` verschieden; hier als Parameter, Text sonst gleich).
fn actual_slots_sql(series: &str) -> String {
    format!(
        "
        SELECT slot_start_utc, value_num, source_kind
        FROM energy_slots_15m
        WHERE series_key = '{series}'
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
        ORDER BY slot_start_utc ASC, source_kind ASC
      "
    )
}

/// Node `writeForecastPoints` (Einfügen je Punkt).
pub const FORECAST_UPSERT_SQL: &str = "
            INSERT INTO vrm_forecasts (forecast_type, ts_utc, value_w, fetched_at, forecast_for_date, source, meta_json)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (forecast_type, ts_utc, forecast_for_date)
            DO UPDATE SET value_w = EXCLUDED.value_w, fetched_at = EXCLUDED.fetched_at, source = EXCLUDED.source
          ";

use dvhub_types::jsvalue::truthy;

/// Node `isoTimestamp(x)`; ungültig → `RangeError: Invalid time value`.
fn iso_ts(v: &str) -> DbResult<String> {
    ts_ms(Some(&Value::String(v.to_string()))).map(iso).ok_or_else(|| DbError::msg("Invalid time value"))
}

/// Parameter eines Punkts wie Node (`undefined` → `null`, `fetchedAt || now`, `source || 'vrm'`,
/// `meta ? JSON.stringify(meta) : null` mit Zahlen wie V8).
pub fn forecast_point_params(pt: &Value, now_iso: &str) -> Vec<Value> {
    let f = |k: &str| pt.get(k).cloned().unwrap_or(Value::Null);
    let fetched_at = if truthy(pt.get("fetchedAt")) { f("fetchedAt") } else { Value::String(now_iso.to_string()) };
    let source = if truthy(pt.get("source")) { f("source") } else { Value::String("vrm".into()) };
    let meta = match pt.get("meta") {
        m @ Some(v) if truthy(m) => Value::String(dvhub_core::http::json_text(v)),
        _ => Value::Null,
    };
    vec![f("forecastType"), f("tsUtc"), f("valueW"), fetched_at, f("forecastForDate"), source, meta]
}

impl Store {
    /// Node `list{Pv,Load,Battery}ActualSlots({ start, end })` → `[{ start, powerW }]`.
    pub async fn list_actual_slots(&self, series: &str, start: &str, end: &str) -> DbResult<Vec<Value>> {
        if !ACTUAL_SLOT_SERIES.contains(&series) {
            return Err(DbError::msg(format!("unknown actual slot series: {series}")));
        }
        let params = [Value::String(iso_ts(start)?), Value::String(iso_ts(end)?)];
        let rows = self.db().query(&actual_slots_sql(series), &params).await?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for r in &rows.rows {
            // `new Date(row.slot_start_utc).toISOString()`; Spalte ist NOT NULL.
            let Some(ms) = ts_ms(r.get("slot_start_utc")) else { continue };
            let ts = iso(ms);
            if seen.insert(ts.clone()) {
                // `Number(row.value_num) * 4000`: `null` → 0 wie `Number(null)`.
                let v = match r.get("value_num") {
                    None | Some(Value::Null) => 0.0,
                    Some(x) => js_number(x).unwrap_or(f64::NAN),
                };
                out.push(json!({ "start": ts, "powerW": js_num(v * 4000.0) }));
            }
        }
        Ok(out)
    }

    /// Node `writeForecastPoints(points)`: alle Punkte in einer Transaktion, Anzahl zurück; leer → 0 ohne Verbindung.
    pub async fn write_forecast_points(&self, points: &[Value]) -> DbResult<usize> {
        if points.is_empty() {
            return Ok(0);
        }
        let now_iso = iso(self.clock_ms());
        let all: Vec<Vec<Value>> = points.iter().map(|p| forecast_point_params(p, &now_iso)).collect();
        in_transaction(self.db(), move |c: &dyn Sql| {
            Box::pin(async move {
                let mut n = 0usize;
                for params in &all {
                    c.query(FORECAST_UPSERT_SQL, params).await?;
                    n += 1;
                }
                Ok(n)
            })
        })
        .await
    }
}

/// Port-Umsetzung über den Laufzeit-Store (eingesetzt in [`crate::db_port`]).
pub struct PgSlotStore(pub std::sync::Arc<crate::service::StoreRuntime>);

#[async_trait::async_trait]
impl dvhub_core::ports::SlotStore for PgSlotStore {
    async fn list_actual_slots(&self, series: &str, start: &str, end: &str) -> dvhub_core::ports::PortResult<Vec<Value>> {
        let store = self.store()?;
        store.list_actual_slots(series, start, end).await.map_err(port_err)
    }
    async fn write_forecast_points(&self, points: &[Value]) -> dvhub_core::ports::PortResult<usize> {
        let store = self.store()?;
        store.write_forecast_points(points).await.map_err(port_err)
    }
    /// Erst mit eingerichteter Ablage (Node setzt `ctx.telemetryStore` nach der Einrichtung); davor bleiben die
    /// Nutzer bei ihrem Rückfall.
    fn available(&self) -> bool {
        self.0.store.get().is_some()
    }
}

impl PgSlotStore {
    fn store(&self) -> dvhub_core::ports::PortResult<std::sync::Arc<Store>> {
        self.0.store.get().cloned().ok_or_else(|| dvhub_core::ports::PortError::Unavailable("telemetry store not ready".into()))
    }
}

fn port_err(e: DbError) -> dvhub_core::ports::PortError {
    dvhub_core::ports::PortError::Unavailable(e.message)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::live_minutes::NoPackCodec;
    use crate::sql::Row;
    use crate::testutil::RecSql as Fake;
    use std::sync::Arc;

    fn row(ts: &str, v: Value, kind: &str) -> Row {
        let mut r = Row::new();
        r.insert("slot_start_utc".into(), json!(ts));
        r.insert("value_num".into(), v);
        r.insert("source_kind".into(), json!(kind));
        r
    }

    fn store(fake: Arc<Fake>) -> Store {
        // 2026-12-08T10:00:00.000Z
        Store::new(fake, Arc::new(NoPackCodec), false, Arc::new(|| 1_796_724_000_000), 45.0)
    }

    #[tokio::test]
    async fn port_erst_mit_eingerichteter_ablage() {
        use dvhub_core::ports::SlotStore as _;
        let rt = crate::service::StoreRuntime::new(None);
        let port = PgSlotStore(rt.clone());
        assert!(!port.available(), "vor der Einrichtung: Rückfall der Nutzer");
        assert!(port.write_forecast_points(&[json!({})]).await.is_err());
        let _ = rt.store.set(Arc::new(store(Arc::new(Fake::default()))));
        assert!(port.available());
        assert_eq!(port.write_forecast_points(&[]).await, Ok(0));
    }

    #[tokio::test]
    async fn gemessene_slots_wie_node() {
        let fake = Arc::new(Fake {
            rows: vec![
                row("2026-12-08T10:00:00.000Z", json!(0.5), "local_live"),
                row("2026-12-08T10:00:00.000Z", json!(0.9), "vrm_import"),
                row("2026-12-08T10:15:00.000Z", json!(0.000_25), "vrm_import"),
                row("2026-12-08T10:30:00.000Z", Value::Null, "local_live"),
            ],
            from: "FROM energy_slots_15m",
            ..Default::default()
        });
        let s = store(fake.clone());
        let got = s.list_actual_slots("load_power_w", "2026-12-08T10:00:00Z", "2026-12-08T11:00:00.000Z").await.unwrap();
        assert_eq!(
            got,
            vec![
                json!({"start": "2026-12-08T10:00:00.000Z", "powerW": 2000}),
                json!({"start": "2026-12-08T10:15:00.000Z", "powerW": 1}),
                json!({"start": "2026-12-08T10:30:00.000Z", "powerW": 0}),
            ]
        );
        let log = fake.log.lock().unwrap().clone();
        assert_eq!(log.len(), 1);
        assert!(log[0].0.contains("WHERE series_key = 'load_power_w'"));
        // `isoTimestamp(start)`: Millisekunden ergänzt.
        assert_eq!(log[0].1, vec![json!("2026-12-08T10:00:00.000Z"), json!("2026-12-08T11:00:00.000Z")]);
        assert!(s.list_actual_slots("pv_total_w", "kaputt", "2026-12-08T11:00:00Z").await.is_err());
        assert!(s.list_actual_slots("grid_total_w", "2026-12-08T10:00:00Z", "2026-12-08T11:00:00Z").await.is_err());
    }

    #[tokio::test]
    async fn prognose_punkte_in_einer_transaktion() {
        let fake = Arc::new(Fake::default());
        let s = store(fake.clone());
        assert_eq!(s.write_forecast_points(&[]).await.unwrap(), 0);
        assert!(fake.log.lock().unwrap().is_empty(), "leer: keine Verbindung wie Node");
        let pts = vec![
            json!({"forecastType": "solar", "tsUtc": "2026-12-08T11:00:00.000Z", "valueW": 1234.5,
                   "forecastForDate": "2026-12-08", "meta": {"k": 101.0, "f": 0.1}}),
            json!({"forecastType": "consumption", "tsUtc": "2026-12-08T11:15:00.000Z", "valueW": 7,
                   "fetchedAt": "2026-12-08T09:00:00.000Z", "source": "vrm-x", "meta": ""}),
            json!({"forecastType": "x", "tsUtc": "2026-12-08T11:30:00.000Z", "valueW": null, "fetchedAt": null,
                   "source": "", "meta": 0}),
        ];
        assert_eq!(s.write_forecast_points(&pts).await.unwrap(), 3);
        let log = fake.log.lock().unwrap().clone();
        let sqls: Vec<&str> = log.iter().map(|(q, _)| q.as_str()).collect();
        assert_eq!(sqls[0], "BEGIN");
        assert_eq!(sqls[4], "COMMIT");
        assert_eq!(sqls.len(), 5);
        assert_eq!(
            log[1].1,
            vec![
                json!("solar"),
                json!("2026-12-08T11:00:00.000Z"),
                json!(1234.5),
                json!("2026-12-08T10:00:00.000Z"),
                json!("2026-12-08"),
                json!("vrm"),
                json!("{\"k\":101,\"f\":0.1}"),
            ]
        );
        assert_eq!(
            log[2].1,
            vec![
                json!("consumption"),
                json!("2026-12-08T11:15:00.000Z"),
                json!(7),
                json!("2026-12-08T09:00:00.000Z"),
                Value::Null,
                json!("vrm-x"),
                Value::Null,
            ]
        );
        // `fetchedAt || now`, `source || 'vrm'`, `meta ? … : null` mit falschen Werten.
        assert_eq!(
            log[3].1,
            vec![
                json!("x"),
                json!("2026-12-08T11:30:00.000Z"),
                Value::Null,
                json!("2026-12-08T10:00:00.000Z"),
                Value::Null,
                json!("vrm"),
                Value::Null,
            ]
        );
        // Fehler im zweiten Punkt: ROLLBACK, Fehler weiter.
        fake.log.lock().unwrap().clear();
        let bad = vec![pts[0].clone(), json!({"forecastType": "fail"})];
        assert!(s.write_forecast_points(&bad).await.is_err());
        let sqls: Vec<String> = fake.log.lock().unwrap().iter().map(|(q, _)| q.clone()).collect();
        assert_eq!(sqls.first().map(String::as_str), Some("BEGIN"));
        assert_eq!(sqls.last().map(String::as_str), Some("ROLLBACK"));
        assert!(!sqls.iter().any(|q| q == "COMMIT"));
    }
}

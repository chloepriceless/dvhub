//! Preis- und Marktwert-Ablage – Node `telemetry-store-pg.js` @84694cce:
//! `listSeriesSamples`, `listPriceSlots`, `listMaterializedEnergySlots`, `upsertSolarMarketValue`,
//! `listSolarMarketValuesForYear`, `markSolarMarketValueAttempt`. Abfragen wortgleich, Nachbearbeitung wie Node
//! (gleiche Reihenfolge beim Aufsummieren, damit die Mittelwerte bitgleich sind).

use crate::live_minutes::fine_from_between;
use crate::rows::{SampleRow, js_num};
use crate::sql::{DbError, DbResult, Row, iso, ts_ms};
use crate::telemetry_store_pg::Store;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// Node `DEFAULT_PRICE_BUCKET_SECONDS`.
pub const DEFAULT_PRICE_BUCKET_SECONDS: i64 = 900;
const PRICE_QUARTER_MS: i64 = 900_000;
const PRICE_HOUR_MS: i64 = 3_600_000;
/// Node `PRICE_COVERAGE_PAD_MS` (eine Stunde).
pub const PRICE_COVERAGE_PAD_MS: i64 = PRICE_HOUR_MS;
/// Node `QUARTER_HOUR_DAY_AHEAD_START_MS = Date.UTC(2025, 8, 30, 22)`.
pub const QUARTER_HOUR_DAY_AHEAD_START_MS: i64 = 1_759_269_600_000;
/// Node `CONFIRMED_ZERO_SUFFIX` (util.js).
pub const CONFIRMED_ZERO_SUFFIX: &str = ":confirmed-zero";

/// Node `energy-source-rule.js`.
const SLOT_SECONDS: i64 = 900;
const LOCAL_COVERAGE_MIN_TOLERANCE_SECONDS: i64 = 15;
const LOCAL_COVERAGE_SPACING_FACTOR: f64 = 1.5;
const LOCAL_SAMPLE_MAX_GAP_SECONDS: i64 = 90;

/// Node `PRIMARY_FLOW_SERIES`.
pub const PRIMARY_FLOW_SERIES: [&str; 14] = [
    "grid_import_w",
    "grid_export_w",
    "pv_total_w",
    "load_power_w",
    "battery_power_w",
    "battery_charge_w",
    "battery_discharge_w",
    "solar_direct_use_w",
    "solar_to_battery_w",
    "solar_to_grid_w",
    "grid_direct_use_w",
    "grid_to_battery_w",
    "battery_direct_use_w",
    "battery_to_grid_w",
];
/// Node `BATTERY_FLOW_SERIES`.
pub const BATTERY_FLOW_SERIES: [&str; 6] =
    ["battery_charge_w", "battery_discharge_w", "battery_direct_use_w", "battery_to_grid_w", "solar_to_battery_w", "grid_to_battery_w"];

/// Node `SECOND_BATTERY_SLOT_FIELDS`.
pub const SECOND_BATTERY_SLOT_FIELDS: [(&str, &str); 8] = [
    ("secondBatteryChargeKwh", "second_battery_charge_w"),
    ("secondBatteryDischargeKwh", "second_battery_discharge_w"),
    ("secondSolarToBatteryKwh", "second_solar_to_battery_w"),
    ("secondGridToBatteryKwh", "second_grid_to_battery_w"),
    ("secondBatteryToGridKwh", "second_battery_to_grid_w"),
    ("secondBatteryDirectUseKwh", "second_battery_direct_use_w"),
    ("batteryToSecondBatteryKwh", "battery_to_second_battery_w"),
    ("secondBatteryToBatteryKwh", "second_battery_to_battery_w"),
];

/// Node `MATERIALIZED_SLOT_FIELDS` (23 Hauptfelder + zweiter Akku).
pub fn materialized_slot_fields() -> Vec<(&'static str, &'static str)> {
    let mut v = vec![
        ("importKwh", "grid_import_w"),
        ("exportKwh", "grid_export_w"),
        ("gridKwh", "grid_total_w"),
        ("pvKwh", "pv_total_w"),
        ("pvAcKwh", "pv_ac_w"),
        ("batteryKwh", "battery_power_w"),
        ("batteryChargeKwh", "battery_charge_w"),
        ("batteryDischargeKwh", "battery_discharge_w"),
        ("loadKwh", "load_power_w"),
        ("vrmSolarYieldKwh", "vrm_solar_yield_w"),
        ("vrmSiteConsumptionKwh", "vrm_site_consumption_w"),
        ("vrmGridImportRefKwh", "vrm_grid_import_ref_w"),
        ("vrmGridExportRefKwh", "vrm_grid_export_ref_w"),
        ("vrmConsumptionInputKwh", "vrm_consumption_input_w"),
        ("vrmConsumptionOutputKwh", "vrm_consumption_output_w"),
        ("selfConsumptionKwh", "self_consumption_w"),
        ("solarDirectUseKwh", "solar_direct_use_w"),
        ("solarToBatteryKwh", "solar_to_battery_w"),
        ("solarToGridKwh", "solar_to_grid_w"),
        ("gridDirectUseKwh", "grid_direct_use_w"),
        ("gridToBatteryKwh", "grid_to_battery_w"),
        ("batteryDirectUseKwh", "battery_direct_use_w"),
        ("batteryToGridKwh", "battery_to_grid_w"),
    ];
    v.extend(SECOND_BATTERY_SLOT_FIELDS);
    v
}

/// Node `MATERIALIZED_TRACKED_SERIES`.
pub const MATERIALIZED_TRACKED_SERIES: [&str; 7] =
    ["grid_import_w", "grid_export_w", "pv_total_w", "battery_power_w", "battery_charge_w", "battery_discharge_w", "load_power_w"];

/// Node `localCoverageCompleteSql(metaExpr)`.
pub fn local_coverage_complete_sql(meta: &str) -> String {
    let cov = format!("(({meta})::jsonb ->> 'coverageS')::float8");
    let n = format!("(({meta})::jsonb ->> 'samples')::float8");
    let max_res = format!("(({meta})::jsonb ->> 'maxResS')::float8");
    format!(
        "COALESCE({cov} > 0 AND COALESCE({max_res}, 0) <= {LOCAL_SAMPLE_MAX_GAP_SECONDS} AND {cov} >= {SLOT_SECONDS} - GREATEST({LOCAL_COVERAGE_MIN_TOLERANCE_SECONDS}, {LOCAL_COVERAGE_SPACING_FACTOR} * {cov} / NULLIF({n}, 0)), false)"
    )
}

/// Node `dropExactBatteryPower`.
pub fn drop_exact_battery_power(
    keys: Vec<&'static str>,
    power: Option<&str>,
    charge: Option<&str>,
    discharge: Option<&str>,
) -> Vec<&'static str> {
    if !keys.contains(&"battery_power_w") || power.is_none() || charge != power || discharge != power {
        return keys;
    }
    if keys.contains(&"battery_charge_w") || keys.contains(&"battery_discharge_w") {
        return keys;
    }
    keys.into_iter().filter(|k| *k != "battery_power_w").collect()
}

/// Node `isoTimestamp(input)` für Text/Zahl; ungültig → Fehler wie `RangeError: Invalid time value`.
fn iso_ts(v: &str) -> DbResult<String> {
    ts_ms(Some(&Value::String(v.to_string()))).map(iso).ok_or_else(|| DbError::msg("Invalid time value"))
}

/// Node `isHourlyPriceRow(ms, prevMs, nextMs)`.
fn is_hourly_price_row(ms: i64, prev: Option<i64>, next: Option<i64>) -> bool {
    if ms >= QUARTER_HOUR_DAY_AHEAD_START_MS || ms.rem_euclid(PRICE_HOUR_MS) != 0 {
        return false;
    }
    if prev.is_some_and(|p| ms - p < PRICE_HOUR_MS) {
        return false;
    }
    if next.is_some_and(|n| n - ms < PRICE_HOUR_MS) {
        return false;
    }
    true
}

/// Node `expandHourlyPriceRows(rows)`: Stundenpreise vor dem 01.10.2025 zusätzlich auf :15/:30/:45.
pub fn expand_hourly_price_rows(rows: &[Row]) -> Vec<Row> {
    // Map mit Einfügereihenfolge je Reihe (wie JS `Map`).
    let mut order: Vec<String> = Vec::new();
    let mut by_series: HashMap<String, (Vec<i64>, HashMap<i64, Vec<usize>>)> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        let Some(ms) = ts_ms(r.get("ts_utc")) else { continue };
        let key = r.get("series_key").and_then(Value::as_str).unwrap_or_default().to_string();
        let e = by_series.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            (Vec::new(), HashMap::new())
        });
        let list = e.1.entry(ms).or_insert_with(|| {
            e.0.push(ms);
            Vec::new()
        });
        list.push(i);
    }
    let mut out: Vec<Row> = rows.to_vec();
    for key in &order {
        let Some((first_seen, by_ts)) = by_series.get(key) else { continue };
        let mut times = first_seen.clone();
        times.sort_unstable();
        for (idx, &ms) in times.iter().enumerate() {
            let prev = idx.checked_sub(1).map(|j| times[j]);
            let next = times.get(idx + 1).copied();
            if !is_hourly_price_row(ms, prev, next) {
                continue;
            }
            for q in 1..4 {
                let ts = iso(ms + q * PRICE_QUARTER_MS);
                for &i in by_ts.get(&ms).map(Vec::as_slice).unwrap_or_default() {
                    let mut r = rows[i].clone();
                    r.insert("ts_utc".into(), Value::String(ts.clone()));
                    out.push(r);
                }
            }
        }
    }
    out
}

/// Node `weightedAverage(entries)` (Gewicht = `resolution_seconds || 1`).
fn weighted_average(entries: &[&Row]) -> Option<f64> {
    let (mut total, mut weight) = (0.0_f64, 0.0_f64);
    for e in entries {
        let v = e.get("value_num").and_then(crate::rows::js_number).unwrap_or(f64::NAN);
        let w = match e.get("resolution_seconds") {
            None | Some(Value::Null) => 1.0,
            Some(x) => match crate::rows::js_number(x) {
                Some(0.0) => 1.0,
                Some(n) => n,
                None => f64::NAN,
            },
        };
        if !v.is_finite() || !w.is_finite() || w <= 0.0 {
            continue;
        }
        total += v * w;
        weight += w;
    }
    (weight > 0.0).then(|| total / weight)
}

fn opt_num(v: Option<f64>) -> Value {
    v.map_or(Value::Null, js_num)
}

fn num_or_nan(v: Option<&Value>) -> f64 {
    match v {
        None | Some(Value::Null) => 0.0,
        Some(x) => crate::rows::js_number(x).unwrap_or(f64::NAN),
    }
}

fn text_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn opt_iso(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => Value::Null,
        x => ts_ms(x).map_or(Value::Null, |m| Value::String(iso(m))),
    }
}

/// `error || null` (leerer Text zählt als fehlend).
fn error_or_null(v: Option<&Value>) -> Value {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Value::String(s.clone()),
        _ => Value::Null,
    }
}

/// Node `mapSolarMarketValueRow`.
fn map_market_row(r: &Row) -> Value {
    json!({
        "scope": r.get("scope"), "key": r.get("key"), "ctKwh": js_num(num_or_nan(r.get("ct_kwh"))),
        "source": r.get("source"), "fetchedAt": opt_iso(r.get("fetched_at")),
        "lastAttemptAt": opt_iso(r.get("last_attempt_at")), "cooldownUntil": opt_iso(r.get("cooldown_until")),
        "status": r.get("status"), "error": error_or_null(r.get("error")),
    })
}

/// Node `mapSolarMarketValueAttemptRow`.
fn map_attempt_row(r: Option<&Row>) -> Value {
    let Some(r) = r else { return Value::Null };
    json!({
        "year": js_num(num_or_nan(r.get("year"))),
        "lastAttemptAt": opt_iso(r.get("last_attempt_at")), "cooldownUntil": opt_iso(r.get("cooldown_until")),
        "status": r.get("status"), "error": error_or_null(r.get("error")),
    })
}

/// Node `summarizeSolarMarketValueRows(entries)` (util.js): eine unbestätigte 0 zählt als fehlend.
pub fn summarize_solar_market_value_rows(entries: &[Value]) -> Value {
    let mut monthly = Map::new();
    let mut annual = Map::new();
    let mut running: Option<Value> = None;
    for e in entries {
        let Some(ct) = e.get("ctKwh").and_then(crate::rows::js_number).filter(|x| x.is_finite()) else { continue };
        let source = e.get("source").and_then(Value::as_str).unwrap_or_default();
        if ct == 0.0 && !source.ends_with(CONFIRMED_ZERO_SUFFIX) {
            continue;
        }
        let key = e.get("key").and_then(Value::as_str).unwrap_or_default().to_string();
        match e.get("scope").and_then(Value::as_str) {
            Some("monthly") => {
                monthly.insert(key, js_num(ct));
            }
            Some("annual") => {
                annual.insert(key, js_num(ct));
            }
            Some("running") => running = Some(js_num(ct)),
            _ => {}
        }
    }
    let mut s = Map::new();
    s.insert("monthlyCtKwhByMonth".into(), Value::Object(js_key_order(monthly)));
    s.insert("annualCtKwhByYear".into(), Value::Object(js_key_order(annual)));
    if let Some(r) = running {
        s.insert("runningAnnualCtKwh".into(), r);
    }
    Value::Object(s)
}

/// JS-Objekte führen ganzzahlige Schlüssel (Array-Indizes) zuerst und aufsteigend, dann die übrigen in
/// Einfügereihenfolge – relevant für `annualCtKwhByYear` („2024“ …).
fn js_key_order(m: Map<String, Value>) -> Map<String, Value> {
    let is_index = |k: &str| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) && (k == "0" || !k.starts_with('0')) && k.len() < 10;
    let mut idx: Vec<(u64, String, Value)> = Vec::new();
    let mut rest: Vec<(String, Value)> = Vec::new();
    for (k, v) in m {
        if is_index(&k) {
            idx.push((k.parse().unwrap_or(0), k, v));
        } else {
            rest.push((k, v));
        }
    }
    idx.sort_by_key(|x| x.0);
    idx.into_iter().map(|(_, k, v)| (k, v)).chain(rest).collect()
}

impl Store {
    /// Node `writeSamples(rows)` ohne `batchId` (Preis-Module): Zeilen in Node-Form.
    pub async fn write_sample_values(&self, rows: &[Value]) -> DbResult<()> {
        let rows: Vec<SampleRow> =
            rows.iter().map(|r| SampleRow::from_json(r).ok_or_else(|| DbError::msg("Invalid time value"))).collect::<DbResult<_>>()?;
        self.write_samples(&rows, None).await.map(|_| ())
    }

    /// Node `listSeriesSamples({seriesKey, scope, start, end, limit = 500000})`.
    pub async fn list_series_samples(
        &self,
        series_key: &str,
        scope: Option<&str>,
        start: Option<&str>,
        end: Option<&str>,
    ) -> DbResult<Vec<Value>> {
        let _slot = self.db().heavy_slot().await;
        // Minutenwerte gibt es nur im Bereich „live“. Für Preise und Tarife nicht mitlesen: Ohne Zeitgrenze öffnet
        // PostgreSQL sonst jeden Tages-Chunk (Kopie der .60: 514, Verbindung wuchs auf 105 MB und behielt 60 MB).
        let minutes = self.live_tables_ready() && scope.is_none_or(|s| s == "live");
        let opt = |s: Option<&str>| -> DbResult<Value> {
            match s.filter(|x| !x.is_empty()) {
                Some(x) => iso_ts(x).map(Value::String),
                None => Ok(Value::Null),
            }
        };
        let (from, to) = (opt(start)?, opt(end)?);
        let sql = format!(
            "
      SELECT ts_utc, source, resolution_seconds, value_num
      FROM {}
      WHERE series_key = $1
        AND ($2::text IS NULL OR scope = $2)
        AND ($3::timestamptz IS NULL OR ts_utc >= $3)
        AND ($4::timestamptz IS NULL OR ts_utc < $4)
        AND value_num IS NOT NULL
      ORDER BY ts_utc ASC
      LIMIT $5
    ",
            fine_from_between("timeseries_samples", minutes, from.as_str(), to.as_str())
        );
        let params = [json!(series_key), scope.map_or(Value::Null, |s| json!(s)), from, to, json!(500_000)];
        let r = self.db().query(&sql, &params).await?;
        Ok(r.rows
            .iter()
            .map(|row| {
                json!({
                    "ts": opt_iso(row.get("ts_utc")),
                    "source": row.get("source"),
                    "resolutionSeconds": js_num(num_or_nan(row.get("resolution_seconds"))),
                    "value": js_num(num_or_nan(row.get("value_num"))),
                })
            })
            .collect())
    }

    /// Node `listPriceSlots({start, end, bucketSeconds = 900})`.
    pub async fn list_price_slots(&self, start: &str, end: &str, bucket_seconds: i64) -> DbResult<Vec<Value>> {
        let start_ms = ts_ms(Some(&Value::String(iso_ts(start)?))).unwrap_or(0);
        let end_ms = ts_ms(Some(&Value::String(iso_ts(end)?))).unwrap_or(0);
        let r = self
            .db()
            .query(
                "
      SELECT series_key, ts_utc, resolution_seconds, value_num
      FROM timeseries_samples
      WHERE series_key IN ('price_ct_kwh', 'price_eur_mwh')
        AND value_num IS NOT NULL
        AND ts_utc >= $1 AND ts_utc < $2
      ORDER BY ts_utc ASC
    ",
                &[json!(iso(start_ms - PRICE_COVERAGE_PAD_MS)), json!(iso(end_ms + PRICE_COVERAGE_PAD_MS))],
            )
            .await?;
        let expanded = expand_hourly_price_rows(&r.rows);
        let bucket_ms = bucket_seconds.saturating_mul(1000);
        // ts → (Reihe → Einträge), Reihen in Einfügereihenfolge.
        let mut buckets: HashMap<String, Vec<(String, Vec<&Row>)>> = HashMap::new();
        for row in &expanded {
            let Some(ms) = ts_ms(row.get("ts_utc")) else { continue };
            if !(ms >= start_ms && ms < end_ms) {
                continue;
            }
            if bucket_ms <= 0 {
                return Err(DbError::msg("Invalid time value"));
            }
            let ts = iso(ms.div_euclid(bucket_ms) * bucket_ms);
            let key = row.get("series_key").and_then(Value::as_str).unwrap_or_default().to_string();
            let b = buckets.entry(ts).or_default();
            match b.iter_mut().find(|(k, _)| *k == key) {
                Some((_, list)) => list.push(row),
                None => b.push((key, vec![row])),
            }
        }
        let mut keys: Vec<String> = buckets.keys().cloned().collect();
        keys.sort();
        let get = |b: &Vec<(String, Vec<&Row>)>, k: &str| b.iter().find(|(x, _)| x == k).map(|(_, l)| weighted_average(l)).unwrap_or(None);
        Ok(keys
            .into_iter()
            .filter_map(|ts| {
                let b = &buckets[&ts];
                let (ct, eur) = (get(b, "price_ct_kwh"), get(b, "price_eur_mwh"));
                (ct.is_some() || eur.is_some()).then(|| json!({"ts": ts, "priceCtKwh": opt_num(ct), "priceEurMwh": opt_num(eur)}))
            })
            .collect())
    }

    /// Node `listMaterializedEnergySlots({start, end, sourceKinds = ['vrm_import', 'local_live']})`.
    pub async fn list_materialized_energy_slots(&self, start: &str, end: &str, source_kinds: Option<&[String]>) -> DbResult<Vec<Value>> {
        let preferred: Vec<Value> = match source_kinds {
            Some(k) => k.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).map(Value::String).collect(),
            None => vec![json!("vrm_import"), json!("local_live")],
        };
        let fields = materialized_slot_fields();
        let series_list: Vec<Value> = crate::telemetry_store_pg::materialized_energy_series().iter().map(|s| json!(s)).collect();
        let params = [
            Value::Array(series_list),
            json!(iso_ts(start)?),
            json!(iso_ts(end)?),
            Value::Array(preferred),
            Value::Array(fields.iter().map(|(_, s)| json!(s)).collect()),
            json!(MATERIALIZED_TRACKED_SERIES),
            json!(PRIMARY_FLOW_SERIES),
            json!(BATTERY_FLOW_SERIES),
        ];
        let value_columns = fields
            .iter()
            .map(|(_, s)| format!("MAX(value_num) FILTER (WHERE rn = 1 AND series_key = '{s}') AS \"{s}\""))
            .collect::<Vec<_>>()
            .join(",\n        ");
        let sql = format!(
            "
      WITH ranked AS (
        SELECT slot_start_utc, series_key, source_kind, value_num, meta_json,
               ROW_NUMBER() OVER (
                 PARTITION BY slot_start_utc, series_key
                 ORDER BY CASE WHEN source_kind = 'local_live' AND {cov} THEN 0 ELSE 1 END,
                   array_position($4::text[], source_kind)
               ) AS rn
        FROM energy_slots_15m
        WHERE series_key = ANY($1::text[])
          AND slot_start_utc >= $2
          AND slot_start_utc < $3
          AND source_kind = ANY($4::text[])
      )
      SELECT slot_start_utc,
        {value_columns},
        array_agg(DISTINCT source_kind) FILTER (WHERE series_key = ANY($5::text[])) AS available_kinds,
        array_agg(DISTINCT source_kind) FILTER (WHERE rn = 1 AND series_key = ANY($6::text[])) AS selected_kinds,
        COALESCE(bool_or(rn = 1 AND source_kind = 'vrm_import' AND series_key = ANY($7::text[])), false) AS vrm_selected,
        COALESCE(bool_or(rn = 1 AND source_kind = 'vrm_import' AND series_key = ANY($8::text[])), false) AS battery_vrm,
        array_agg(series_key) FILTER (
          WHERE rn = 1 AND (meta_json::jsonb ->> 'estimated') = 'true'
        ) AS estimated_keys,
        array_agg(series_key || '=' || source_kind) FILTER (
          WHERE rn = 1 AND series_key IN ('battery_power_w', 'battery_charge_w', 'battery_discharge_w')
        ) AS battery_kinds,
        array_agg(series_key) FILTER (
          WHERE rn = 1 AND (meta_json::jsonb ->> 'incomplete') = 'true'
        ) AS incomplete_keys
      FROM ranked
      GROUP BY slot_start_utc
      ORDER BY slot_start_utc ASC
    ",
            cov = local_coverage_complete_sql("meta_json"),
        );
        let r = self.db().query(&sql, &params).await?;
        Ok(r.rows.iter().map(|row| materialized_slot(row, &fields)).collect())
    }

    /// Node `upsertSolarMarketValue(entry)`.
    pub async fn upsert_solar_market_value(&self, e: &Value) -> DbResult<()> {
        let s = |k: &str| match e.get(k) {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(x)) => x.clone(),
            Some(x) => x.to_string(),
        };
        let fetched_at = match e.get("fetchedAt").filter(|v| js_truthy(v)) {
            Some(v) => iso_any(v)?,
            None => iso(self.clock_ms()),
        };
        let last = match e.get("lastAttemptAt").filter(|v| js_truthy(v)) {
            Some(v) => iso_any(v)?,
            None => fetched_at.clone(),
        };
        let cooldown = match e.get("cooldownUntil").filter(|v| js_truthy(v)) {
            Some(v) => json!(iso_any(v)?),
            None => Value::Null,
        };
        let source = e.get("source").filter(|v| js_truthy(v)).map_or("energy_charts".to_string(), |_| s("source"));
        let status = e.get("status").filter(|v| js_truthy(v)).cloned().unwrap_or(json!("ready"));
        let ct = e.get("ctKwh").map_or(f64::NAN, |v| if v.is_null() { 0.0 } else { crate::rows::js_number(v).unwrap_or(f64::NAN) });
        self.db()
            .query(
                "
        INSERT INTO solar_market_values (scope, key, ct_kwh, source, fetched_at, last_attempt_at, cooldown_until, status, error)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        ON CONFLICT (scope, key)
        DO UPDATE SET ct_kwh = EXCLUDED.ct_kwh, source = EXCLUDED.source, fetched_at = EXCLUDED.fetched_at,
          last_attempt_at = EXCLUDED.last_attempt_at, cooldown_until = EXCLUDED.cooldown_until, status = EXCLUDED.status, error = EXCLUDED.error
      ",
                &[
                    json!(s("scope")),
                    json!(s("key")),
                    nan_param(ct),
                    json!(source),
                    json!(fetched_at),
                    json!(last),
                    cooldown,
                    status,
                    e.get("error").cloned().unwrap_or(Value::Null),
                ],
            )
            .await
            .map(|_| ())
    }

    /// Node `listSolarMarketValuesForYear({year})`.
    pub async fn list_solar_market_values_for_year(&self, year: i64) -> DbResult<Value> {
        let r = self
            .db()
            .query(
                "
        SELECT * FROM solar_market_values
        WHERE status = 'ready' AND (
          (scope = 'monthly' AND key >= $1 AND key < $2)
          OR (scope = 'annual' AND CAST(key AS INTEGER) <= $3)
          OR (scope = 'running' AND key = $4)
        ) ORDER BY scope ASC, key ASC
      ",
                &[json!(format!("{year}-")), json!(format!("{}-", year + 1)), json!(year), json!(year.to_string())],
            )
            .await?;
        let mapped: Vec<Value> = r.rows.iter().map(map_market_row).collect();
        let summary = summarize_solar_market_value_rows(&mapped);
        let a = self.db().query("SELECT * FROM solar_market_value_year_attempts WHERE year = $1", &[json!(year)]).await?;
        let attempt = map_attempt_row(a.rows.first());
        let monthly_n = summary["monthlyCtKwhByMonth"].as_object().map_or(0, Map::len);
        let has_annual = summary["annualCtKwhByYear"].as_object().is_some_and(|m| m.contains_key(&year.to_string()));
        let current_year = dvhub_types::tz::civil_from_days(self.clock_ms().div_euclid(86_400_000)).0;
        let has_complete = year < current_year && monthly_n >= 12 && has_annual;
        let cooldown = attempt.get("cooldownUntil").filter(|v| js_truthy(v)).cloned().unwrap_or(Value::Null);
        Ok(json!({
            "hasAny": !r.rows.is_empty(), "hasComplete": has_complete, "summary": summary,
            "cooldownUntil": cooldown, "attempt": attempt,
        }))
    }

    /// Node `markSolarMarketValueAttempt(entry)`.
    pub async fn mark_solar_market_value_attempt(&self, e: &Value) -> DbResult<()> {
        let Some(year) = e.get("year").and_then(crate::rows::js_number).filter(|y| y.is_finite() && y.fract() == 0.0) else {
            return Ok(());
        };
        let at = match e.get("attemptedAt").filter(|v| js_truthy(v)) {
            Some(v) => iso_any(v)?,
            None => iso(self.clock_ms()),
        };
        let cooldown = match e.get("cooldownUntil").filter(|v| js_truthy(v)) {
            Some(v) => json!(iso_any(v)?),
            None => Value::Null,
        };
        let status = match e.get("status").filter(|v| js_truthy(v)) {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => "ready".into(),
        };
        self.db()
            .query(
                "
        INSERT INTO solar_market_value_year_attempts (year, last_attempt_at, cooldown_until, status, error)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (year)
        DO UPDATE SET last_attempt_at = EXCLUDED.last_attempt_at, cooldown_until = EXCLUDED.cooldown_until, status = EXCLUDED.status, error = EXCLUDED.error
      ",
                &[js_num(year), json!(at), cooldown, json!(status), e.get("error").cloned().unwrap_or(Value::Null)],
            )
            .await
            .map(|_| ())
    }
}

fn js_truthy(v: &Value) -> bool {
    dvhub_types::jsvalue::truthy(Some(v))
}

fn iso_any(v: &Value) -> DbResult<String> {
    ts_ms(Some(v)).map(iso).ok_or_else(|| DbError::msg("Invalid time value"))
}

/// `Number(x)` als Parameter: NaN schickt `pg` als Text „NaN“.
fn nan_param(x: f64) -> Value {
    if x.is_finite() { js_num(x) } else { json!("NaN") }
}

fn materialized_slot(row: &Row, fields: &[(&'static str, &'static str)]) -> Value {
    let mut available = text_list(row.get("available_kinds"));
    available.sort();
    let selected = text_list(row.get("selected_kinds"));
    let overall = match selected.len() {
        1 => Value::String(selected[0].clone()),
        0 => Value::Null,
        _ => json!("mixed"),
    };
    let est: HashSet<String> = text_list(row.get("estimated_keys")).into_iter().collect();
    let inc: HashSet<String> = text_list(row.get("incomplete_keys")).into_iter().collect();
    let kinds: HashMap<String, String> = text_list(row.get("battery_kinds"))
        .into_iter()
        .filter_map(|e| e.find('=').map(|at| (e[..at].to_string(), e[at + 1..].to_string())))
        .collect();
    let est_keys = drop_exact_battery_power(
        MATERIALIZED_TRACKED_SERIES.iter().copied().filter(|k| est.contains(*k)).collect(),
        kinds.get("battery_power_w").map(String::as_str),
        kinds.get("battery_charge_w").map(String::as_str),
        kinds.get("battery_discharge_w").map(String::as_str),
    );
    let inc_keys: Vec<&str> = MATERIALIZED_TRACKED_SERIES.iter().copied().filter(|k| inc.contains(*k)).collect();
    let mut m = Map::new();
    m.insert("ts".into(), opt_iso(row.get("slot_start_utc")));
    m.insert("sourceKind".into(), overall);
    m.insert("sourceKinds".into(), json!(available));
    m.insert("estimated".into(), json!(!est_keys.is_empty()));
    m.insert("incomplete".into(), json!(!inc_keys.is_empty()));
    m.insert("estimatedSeriesCount".into(), json!(est_keys.len()));
    m.insert("incompleteSeriesCount".into(), json!(inc_keys.len()));
    m.insert("estimatedSeriesKeys".into(), json!(est_keys));
    m.insert("incompleteSeriesKeys".into(), json!(inc_keys));
    for (field, series) in fields {
        // `Number(row[seriesKey] || 0)`
        let v = match row.get(*series) {
            None | Some(Value::Null) => 0.0,
            Some(x) => crate::rows::js_number(x).unwrap_or(f64::NAN),
        };
        m.insert((*field).into(), js_num(if v == 0.0 { 0.0 } else { v }));
    }
    m.insert("batteryFlowsVrm".into(), json!(row.get("battery_vrm") == Some(&Value::Bool(true))));
    if row.get("vrm_selected") == Some(&Value::Bool(true)) {
        for (f, _) in SECOND_BATTERY_SLOT_FIELDS {
            m.insert(f.into(), json!(0));
        }
        m.insert("vrmFlows".into(), json!(true));
    }
    Value::Object(m)
}

/// Port-Umsetzung für `dvhub-prices`/`dvhub-read` (`dvhub_core::ports::{PriceStore, MarketValueStore, TelemetryQuery}`) über den
/// gemeinsamen [`Store`]. Eingesetzt, sobald `ctx.db` gesetzt wird ([`crate::db_port`]); bis der Store nach den
/// Migrationen steht, antwortet sie „nicht verfügbar“ (Node: `telemetryStore` da, Abfragen scheitern bis die Tabellen
/// stehen).
pub struct PgPriceStore(pub std::sync::Arc<crate::service::StoreRuntime>);

impl PgPriceStore {
    pub(crate) fn store(&self) -> dvhub_core::ports::PortResult<std::sync::Arc<Store>> {
        self.0.store.get().cloned().ok_or_else(|| dvhub_core::ports::PortError::Unavailable("telemetry store not ready".into()))
    }
}

/// Höchstens so lange wartet `telemetry_bounds` auf die Einrichtung (Verbindungs-Wiederholungen 140 s + Migrationen).
pub const INIT_WAIT_MAX: std::time::Duration = std::time::Duration::from_secs(180);

fn port_err(e: DbError) -> dvhub_core::ports::PortError {
    dvhub_core::ports::PortError::Unavailable(e.message)
}

#[async_trait::async_trait]
impl dvhub_core::ports::PriceStore for PgPriceStore {
    async fn write_samples(&self, rows: Vec<Value>) -> dvhub_core::ports::PortResult<()> {
        self.store()?.write_sample_values(&rows).await.map_err(port_err)
    }
    async fn list_series_samples(
        &self,
        series_key: &str,
        scope: Option<&str>,
        start: Option<&str>,
        end: Option<&str>,
    ) -> dvhub_core::ports::PortResult<Vec<Value>> {
        self.store()?.list_series_samples(series_key, scope, start, end).await.map_err(port_err)
    }
    async fn list_price_slots(&self, start: &str, end: &str, bucket_seconds: i64) -> dvhub_core::ports::PortResult<Vec<Value>> {
        self.store()?.list_price_slots(start, end, bucket_seconds).await.map_err(port_err)
    }
    async fn list_materialized_energy_slots(&self, start: &str, end: &str) -> dvhub_core::ports::PortResult<Vec<Value>> {
        self.store()?.list_materialized_energy_slots(start, end, None).await.map_err(port_err)
    }
    /// Node `getTelemetryBounds()`.
    async fn telemetry_bounds(&self) -> dvhub_core::ports::PortResult<Value> {
        // Node ruft getTelemetryBounds erst nach `telemetryReady` (Marktwert-Nachholtakt beim Start, History-Import):
        // hier auf die Einrichtung warten, statt im Startmoment „not ready“ zu melden (Fund Vergleichsbank 08.12.:
        // der Starttakt lief vor dem Speicher und wartete dann 30 min).
        self.0.wait_init(INIT_WAIT_MAX).await;
        self.store()?.get_telemetry_bounds().await.map_err(port_err)
    }
}

/// Der Port kennt keine Fehler (Signatur `dvhub`/`dvhub-prices`): Ablage nicht bereit oder Fehler → `None` bzw. nichts.
#[async_trait::async_trait]
impl dvhub_core::ports::MarketValueStore for PgPriceStore {
    async fn list_solar_market_values_for_year(&self, year: i64) -> Option<Value> {
        self.store().ok()?.list_solar_market_values_for_year(year).await.ok()
    }
    async fn upsert_solar_market_value(&self, row: Value) {
        if let Ok(s) = self.store() {
            let _ = s.upsert_solar_market_value(&row).await;
        }
    }
    async fn mark_solar_market_value_attempt(&self, row: Value) {
        if let Ok(s) = self.store() {
            let _ = s.mark_solar_market_value_attempt(&row).await;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Grenzen erst nach der Einrichtung (Node `telemetryReady`), nie länger als [`INIT_WAIT_MAX`].
    #[tokio::test(start_paused = true)]
    async fn grenzen_warten_auf_einrichtung() {
        use dvhub_core::ports::{PortError, PriceStore};
        let rt = crate::service::StoreRuntime::new(None);
        let ps = std::sync::Arc::new(PgPriceStore(rt.clone()));
        let p2 = ps.clone();
        let call = tokio::spawn(async move { p2.telemetry_bounds().await });
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        assert!(!call.is_finished(), "wartet, solange die Einrichtung läuft");
        rt.mark_init_done();
        assert!(matches!(call.await.unwrap(), Err(PortError::Unavailable(_))), "ohne Speicher danach sofort");
        // Einrichtung meldet sich nie: nach höchstens INIT_WAIT_MAX Schluss.
        let rt = crate::service::StoreRuntime::new(None);
        let t0 = tokio::time::Instant::now();
        assert!(PgPriceStore(rt).telemetry_bounds().await.is_err());
        assert_eq!(t0.elapsed(), INIT_WAIT_MAX);
    }

    fn row(k: &str, ts: &str, res: i64, v: f64) -> Row {
        json!({"series_key": k, "ts_utc": ts, "resolution_seconds": res, "value_num": v}).as_object().unwrap().clone()
    }

    #[test]
    fn stundenpreise_vor_oktober_2025_auf_viertelstunden() {
        let rows =
            vec![row("price_ct_kwh", "2025-09-01T10:00:00.000Z", 3600, 10.0), row("price_ct_kwh", "2025-09-01T11:00:00.000Z", 3600, 12.0)];
        let out = expand_hourly_price_rows(&rows);
        assert_eq!(out.len(), 8);
        assert_eq!(out[2]["ts_utc"], json!("2025-09-01T10:15:00.000Z"));
        // ab 01.10.2025 nicht mehr
        let rows = vec![row("price_ct_kwh", "2025-10-01T10:00:00.000Z", 3600, 10.0)];
        assert_eq!(expand_hourly_price_rows(&rows).len(), 1);
        // Viertelstunden-Nachbar → keine Stundenzeile
        let rows =
            vec![row("price_ct_kwh", "2025-09-01T10:00:00.000Z", 900, 1.0), row("price_ct_kwh", "2025-09-01T10:15:00.000Z", 900, 2.0)];
        assert_eq!(expand_hourly_price_rows(&rows).len(), 2);
        assert_eq!(QUARTER_HOUR_DAY_AHEAD_START_MS, ts_ms(Some(&json!("2025-09-30T22:00:00.000Z"))).unwrap());
    }

    #[test]
    fn zusammenfassung_unbestaetigte_null_fehlt() {
        let s = summarize_solar_market_value_rows(&[
            json!({"scope": "monthly", "key": "2025-01", "ctKwh": 0, "source": "energy_charts"}),
            json!({"scope": "monthly", "key": "2025-02", "ctKwh": 0, "source": "x:confirmed-zero"}),
            json!({"scope": "annual", "key": "2025", "ctKwh": 4.5}),
            json!({"scope": "annual", "key": "2024", "ctKwh": 6}),
            json!({"scope": "running", "key": "2025", "ctKwh": 5.1}),
        ]);
        assert_eq!(
            serde_json::to_string(&s).unwrap(),
            r#"{"monthlyCtKwhByMonth":{"2025-02":0},"annualCtKwhByYear":{"2024":6,"2025":4.5},"runningAnnualCtKwh":5.1}"#
        );
    }

    #[test]
    fn akku_leistung_exakt_aus_gleicher_quelle() {
        let k = vec!["battery_power_w", "load_power_w"];
        assert_eq!(drop_exact_battery_power(k.clone(), Some("vrm_import"), Some("vrm_import"), Some("vrm_import")), vec!["load_power_w"]);
        assert_eq!(drop_exact_battery_power(k.clone(), Some("vrm_import"), Some("local_live"), Some("vrm_import")), k);
        assert!(local_coverage_complete_sql("meta_json").starts_with("COALESCE(((meta_json)::jsonb ->> 'coverageS')::float8 > 0"));
    }
}

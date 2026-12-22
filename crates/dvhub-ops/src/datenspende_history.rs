//! `services/datenspende/history.js` @84694cce (+ `energy-source-rule.js` `isCompleteLocalSlotRow`) – Bestandsdaten
//! für den Nachversand: Viertelstunden aus `energy_slots_15m`, danach die Live-Werte.
//!
//! Die reinen Umrechnungen sind wie Node. Das Lesen aus der Datenbank geht über [`HistoryDb`]: `serve` kann den
//! `dvhub-store`-Leser einsetzen ([`set_history_db`], mit Minutenwerten wie Node `fineFrom`); sonst liest [`PgHistory`] über
//! `ctx.db` die Einzelzeilen – wie Node, solange die Minuten-Tabellen fehlen (A-P16-21).

use async_trait::async_trait;
use dvhub_config::js::to_number;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};

const KWH15_TO_W: f64 = 4000.0;
pub const SLOT_SOURCES: [&str; 2] = ["vrm_import", "local_live"];
const SLOT_SECONDS: f64 = 900.0;
const LOCAL_COVERAGE_MIN_TOLERANCE_SECONDS: f64 = 15.0;
const LOCAL_COVERAGE_SPACING_FACTOR: f64 = 1.5;
const LOCAL_SAMPLE_MAX_GAP_SECONDS: f64 = 90.0;

/// Zeitstempel auf volle Sekunde (`2026-09-28T12:00:00Z`).
pub fn iso_second(ms: f64) -> String {
    let s = (ms / 1000.0).floor() * 1000.0;
    crate::jsdate::iso(s as i64).replace(".000Z", "Z")
}

pub fn round1(v: f64) -> f64 {
    dvhub_types::js::math_round(v * 10.0) / 10.0
}

fn on(sources: &Value, k: &str) -> bool {
    dvhub_config::js::truthy(sources.get(k))
}

fn slot_to_w(value: Option<&Value>, unit: &str) -> Option<f64> {
    let v = to_number(value);
    if !v.is_finite() {
        return None;
    }
    match unit {
        "kWh" => Some(v * KWH15_TO_W),
        "W" => Some(v),
        _ => None,
    }
}

/// Node `slotSeriesFor(sources)`.
pub fn slot_series_for(sources: &Value) -> Vec<String> {
    let mut k = Vec::new();
    if on(sources, "grid") {
        k.extend(["grid_import_w", "grid_export_w"]);
    }
    if on(sources, "pv") {
        k.push("pv_total_w");
    }
    if on(sources, "load") {
        k.push("self_consumption_w");
    }
    if on(sources, "battery") {
        k.extend(["battery_charge_w", "battery_discharge_w"]);
    }
    k.into_iter().map(String::from).collect()
}

/// Node `liveSeriesFor(sources, tileIds)`.
pub fn live_series_for(sources: &Value, tile_ids: &[String]) -> Vec<String> {
    let mut k: Vec<String> = Vec::new();
    if on(sources, "grid") {
        k.extend(["grid_import_w".into(), "grid_export_w".into()]);
    }
    if on(sources, "pv") {
        k.push("pv_total_w".into());
    }
    if on(sources, "load") {
        k.push("self_consumption_w".into());
    }
    if on(sources, "battery") {
        k.push("battery_power_w".into());
    }
    if on(sources, "mqttTiles") {
        for id in tile_ids {
            k.push(format!("mqtt_tile_{id}"));
        }
    }
    k
}

fn parse_meta(meta: Option<&Value>) -> Option<Value> {
    match meta {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => serde_json::from_str(s).ok(),
        Some(Value::Bool(false)) => None,
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => None,
        Some(v) if v.is_object() || v.is_array() => Some(v.clone()),
        // Zahlen/true: `JSON.parse(String(x))` – ergibt keinen Eintrag mit `coverageS`.
        Some(_) => None,
    }
}

fn num_or_null(v: Option<&Value>) -> Option<f64> {
    let x = to_number(v);
    x.is_finite().then_some(x)
}

/// Node `isCompleteLocalSlotRow(row)`.
pub fn is_complete_local_slot_row(row: &Value) -> bool {
    if row.get("source_kind").and_then(Value::as_str) != Some("local_live") {
        return false;
    }
    let Some(meta) = parse_meta(row.get("meta_json")) else { return false };
    let Some(cov) = meta.get("coverageS").filter(|v| !v.is_null()) else { return false };
    let coverage = to_number(Some(cov));
    if !coverage.is_finite() {
        return false;
    }
    let samples = num_or_null(meta.get("samples"));
    let max_res = num_or_null(meta.get("maxResS"));
    // isLocalCoverageComplete: `Number(null)` = 0.
    if max_res.unwrap_or(0.0) > LOCAL_SAMPLE_MAX_GAP_SECONDS || coverage <= 0.0 {
        return false;
    }
    let count = samples.unwrap_or(0.0);
    let spacing = if count > 0.0 { coverage / count } else { 0.0 };
    let tol = LOCAL_COVERAGE_MIN_TOLERANCE_SECONDS.max(LOCAL_COVERAGE_SPACING_FACTOR * spacing);
    coverage >= SLOT_SECONDS - tol
}

fn reading(key: &str, ts: String, power: f64) -> Value {
    json!({ "key": key, "timestamp": ts, "power": dvhub_config::js::num(round1(power)) })
}

/// Zeitpunkt einer Zeile (`new Date(x).getTime()`): ISO-Text oder ms.
fn row_ms(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::String(s)) => crate::jsdate::date_parse(s).map(|x| x as f64),
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()),
        _ => None,
    }
}

/// Node `slotRowsToReadings(rows, sources)`. Zeilen `{ slot_start_utc, series_key, source_kind, unit, value_num,
/// meta_json }`.
pub fn slot_rows_to_readings(rows: &[Value], sources: &Value) -> Vec<Value> {
    // (ms, key) → (rank, w); Einfügereihenfolge wie JS-Map.
    let mut best: Vec<((i64, String), (i32, f64))> = Vec::new();
    let mut idx: HashMap<(i64, String), usize> = HashMap::new();
    for r in rows {
        let Some(ms) = row_ms(r.get("slot_start_utc")) else { continue };
        let kind = r.get("source_kind").and_then(Value::as_str).unwrap_or("");
        let Some(listed) = SLOT_SOURCES.iter().position(|s| *s == kind) else { continue };
        let rank = if is_complete_local_slot_row(r) { -1 } else { listed as i32 };
        let unit = dvhub_config::js::to_js_string(r.get("unit"));
        let Some(w) = slot_to_w(r.get("value_num"), &unit) else { continue };
        let key = (ms as i64, r.get("series_key").and_then(Value::as_str).unwrap_or("").to_string());
        match idx.get(&key) {
            Some(&i) => {
                if rank < best[i].1.0 {
                    best[i].1 = (rank, w);
                }
            }
            None => {
                idx.insert(key.clone(), best.len());
                best.push((key, (rank, w)));
            }
        }
    }
    let mut by_slot: BTreeMap<i64, HashMap<String, f64>> = BTreeMap::new();
    for ((ms, key), (_, w)) in best {
        by_slot.entry(ms).or_default().insert(key, w);
    }
    let pair = |a: Option<&f64>, b: Option<&f64>| -> Option<f64> {
        if a.is_none() && b.is_none() { None } else { Some(a.copied().unwrap_or(0.0) - b.copied().unwrap_or(0.0)) }
    };
    let mut out = Vec::new();
    for (ms, s) in by_slot {
        let ts = iso_second(ms as f64);
        if on(sources, "grid")
            && let Some(v) = pair(s.get("grid_import_w"), s.get("grid_export_w"))
        {
            out.push(reading("grid", ts.clone(), v));
        }
        if on(sources, "pv")
            && let Some(v) = s.get("pv_total_w")
        {
            out.push(reading("pv", ts.clone(), *v));
        }
        if on(sources, "load")
            && let Some(v) = s.get("self_consumption_w")
        {
            out.push(reading("load", ts.clone(), *v));
        }
        if on(sources, "battery")
            && let Some(v) = pair(s.get("battery_charge_w"), s.get("battery_discharge_w"))
        {
            out.push(reading("battery", ts.clone(), v));
        }
    }
    out
}

/// Node `liveRowsToReadings(rows, sources)`. Zeilen `{ ts_utc, series_key, value_num, unit }`.
pub fn live_rows_to_readings(rows: &[Value], sources: &Value) -> Vec<Value> {
    let mut netz: Vec<(i64, (Option<f64>, Option<f64>))> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<(f64, Value)> = Vec::new();
    let mut push = |key: &str, ms: f64, power: f64, out: &mut Vec<(f64, Value)>| {
        let ts = iso_second(ms);
        if seen.insert(format!("{key}|{ts}")) {
            out.push((ms, reading(key, ts, power)));
        }
    };
    for r in rows {
        let Some(ms) = row_ms(r.get("ts_utc")) else { continue };
        // `Number(null)` = 0 wie Node.
        let v = to_number(r.get("value_num"));
        if !v.is_finite() {
            continue;
        }
        let k = r.get("series_key").and_then(Value::as_str).unwrap_or("");
        if k == "grid_import_w" || k == "grid_export_w" {
            let i = match netz.iter().position(|(m, _)| *m == ms as i64) {
                Some(i) => i,
                None => {
                    netz.push((ms as i64, (None, None)));
                    netz.len() - 1
                }
            };
            if k == "grid_import_w" {
                netz[i].1.0 = Some(v);
            } else {
                netz[i].1.1 = Some(v);
            }
        } else if k == "pv_total_w" && on(sources, "pv") {
            push("pv", ms, v, &mut out);
        } else if k == "self_consumption_w" && on(sources, "load") {
            push("load", ms, v, &mut out);
        } else if k == "battery_power_w" && on(sources, "battery") {
            push("battery", ms, v, &mut out);
        } else if let Some(id) = k.strip_prefix("mqtt_tile_")
            && on(sources, "mqttTiles")
        {
            let unit = match r.get("unit") {
                None | Some(Value::Null) => "W".to_string(),
                Some(Value::String(s)) if s.is_empty() => "W".to_string(),
                u => dvhub_config::js::to_js_string(u),
            };
            if unit == "W" || unit == "kW" {
                push(&format!("tile:{id}"), ms, if unit == "kW" { v * 1000.0 } else { v }, &mut out);
            }
        }
    }
    if on(sources, "grid") {
        for (ms, (imp, exp)) in netz {
            if let (Some(i), Some(e)) = (imp, exp) {
                push("grid", ms as f64, i - e, &mut out);
            }
        }
    }
    // Stabile Sortierung nach Zeit wie `Array#sort`.
    out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    out.into_iter().map(|(_, v)| v).collect()
}

/// Grenzen der Bestandsdaten (Node `findHistoryBounds`): ISO-Zeiten.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bounds {
    pub first_slot: Option<String>,
    pub live_start: Option<String>,
}

/// Lesen aus der Datenbank. Fehler als Text.
#[async_trait]
pub trait HistoryDb: Send + Sync {
    async fn bounds(&self, slot_keys: &[String]) -> Result<Bounds, String>;
    /// Rohzeilen `energy_slots_15m` im Fenster `[from, to)`.
    async fn slot_rows(&self, from: &str, to: &str, keys: &[String]) -> Result<Vec<Value>, String>;
    /// Rohzeilen der Live-Werte (`scope = 'live'`) im Fenster `[from, to)`, nach Zeit sortiert.
    async fn live_rows(&self, from: &str, to: &str, keys: &[String]) -> Result<Vec<Value>, String>;
}

/// Node `readSlotWindow`.
pub async fn read_slot_window(db: &dyn HistoryDb, from: &str, to: &str, sources: &Value) -> Result<Vec<Value>, String> {
    let keys = slot_series_for(sources);
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    Ok(slot_rows_to_readings(&db.slot_rows(from, to, &keys).await?, sources))
}

/// Node `readLiveWindow`.
pub async fn read_live_window(
    db: &dyn HistoryDb,
    from: &str,
    to: &str,
    sources: &Value,
    tile_ids: &[String],
) -> Result<Vec<Value>, String> {
    let keys = live_series_for(sources, tile_ids);
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    Ok(live_rows_to_readings(&db.live_rows(from, to, &keys).await?, sources))
}

static HISTORY_DB: RwLock<Option<Arc<dyn HistoryDb>>> = RwLock::new(None);

/// `serve`: den `dvhub-store`-Leser einsetzen (mit Minutenwerten, Node `fineFrom`).
pub fn set_history_db(h: Arc<dyn HistoryDb>) {
    *HISTORY_DB.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(h);
}

/// Der Leser für `ctx`: der gesetzte, sonst [`PgHistory`] über `ctx.db`, ohne Datenbank `None`.
pub fn history_db(ctx: &dvhub_core::Ctx) -> Option<Arc<dyn HistoryDb>> {
    if let Some(h) = HISTORY_DB.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone() {
        return Some(h);
    }
    ctx.db.clone().map(|db| Arc::new(PgHistory(db)) as Arc<dyn HistoryDb>)
}

/// Einzelzeilen über `ctx.db` (Node mit `liveTablesReady = false`).
pub struct PgHistory(pub dvhub_core::ports::db::Db);

const ISO_SQL: &str = "'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'";

/// Node `liveTablesReady`: Minutenstufe angelegt (`timeseries_samples_1m` und `telemetry_live_since` vorhanden).
/// Ohne die Tabellen liest der Spender nur die Einzelzeilen (wie Node vor den Migrationen).
///
/// Läuft über die schon gehaltene Verbindung: bei `pool.max: 1` wartete eine zweite Anforderung
/// sonst 30 s, die Minutentabelle galt fälschlich als fehlend und der Cursor rückte über vorhandene Werte hinweg.
/// Ein Abfragefehler ist ein Fehler, nicht „Tabelle fehlt“.
macro_rules! live_tables_ready {
    ($c:expr) => {
        $c.query_one(
            "SELECT to_regclass('timeseries_samples_1m') IS NOT NULL AND to_regclass('telemetry_live_since') IS NOT NULL AS ok",
            &[],
        )
        .await
        .map(|r| r.get::<_, bool>("ok"))
        .map_err(|e| e.to_string())
    };
}

#[async_trait]
impl HistoryDb for PgHistory {
    async fn bounds(&self, slot_keys: &[String]) -> Result<Bounds, String> {
        let c = self.0.conn().await.map_err(|e| e.to_string())?;
        let kinds: Vec<String> = SLOT_SOURCES.iter().map(|s| s.to_string()).collect();
        let keys: Vec<String> = slot_keys.to_vec();
        let first = if keys.is_empty() {
            None
        } else {
            let sql = format!(
                "SELECT to_char(min(slot_start_utc) AT TIME ZONE 'UTC', {ISO_SQL}) AS t FROM energy_slots_15m WHERE series_key = ANY($1) AND source_kind = ANY($2)"
            );
            let rows = c.query(sql.as_str(), &[&keys, &kinds]).await.map_err(|e| e.to_string())?;
            rows.first().and_then(|r| r.get::<_, Option<String>>("t"))
        };
        // Node `history.js` `readBounds`: LEAST(früheste Einzelzeile, früheste direkt geschriebene Minute) – seit den
        // Minutenwerten liegen die eigenen Live-Werte auch (oder nur noch) in der Minutenstufe.
        let ready = live_tables_ready!(c)?;
        let mut live_first = "NULL::timestamptz".to_string();
        if ready && let Some(r) = c.query_opt(dvhub_sql::live_packs::LIVE_EDGES_SQL, &[]).await.map_err(|e| e.to_string())? {
            let t = |k: &str| r.get::<_, String>(k);
            for sql in dvhub_sql::live_packs::live_minute_edge_sql("MIN", Some("grid_import_w"), &t("started"), &t("early"), &t("late")) {
                let found = c.query_one(sql.as_str(), &[]).await.map_err(|e| e.to_string())?.get::<_, Option<String>>("value");
                if let Some(v) = found {
                    live_first = format!("'{v}'::timestamptz");
                    break;
                }
            }
        }
        let sql = format!(
            "SELECT to_char(LEAST((SELECT ts_utc FROM timeseries_samples WHERE series_key = 'grid_import_w' AND scope = 'live' ORDER BY ts_utc ASC LIMIT 1), {}) AT TIME ZONE 'UTC', {ISO_SQL}) AS t",
            live_first
        );
        let rows = c.query(sql.as_str(), &[]).await.map_err(|e| e.to_string())?;
        let live = rows.first().and_then(|r| r.get::<_, Option<String>>("t"));
        Ok(Bounds { first_slot: first, live_start: live })
    }

    async fn slot_rows(&self, from: &str, to: &str, keys: &[String]) -> Result<Vec<Value>, String> {
        let c = self.0.conn().await.map_err(|e| e.to_string())?;
        let kinds: Vec<String> = SLOT_SOURCES.iter().map(|s| s.to_string()).collect();
        let keys: Vec<String> = keys.to_vec();
        let (from, to) = (from.to_string(), to.to_string());
        let sql = format!(
            "SELECT to_char(slot_start_utc AT TIME ZONE 'UTC', {ISO_SQL}) AS slot_start_utc, series_key, source_kind, unit::text AS unit,
                    value_num::float8 AS value_num, meta_json::text AS meta_json FROM energy_slots_15m
              WHERE slot_start_utc >= $1::text::timestamptz AND slot_start_utc < $2::text::timestamptz AND series_key = ANY($3) AND source_kind = ANY($4)"
        );
        let rows = c.query(sql.as_str(), &[&from, &to, &keys, &kinds]).await.map_err(|e| e.to_string())?;
        Ok(rows
            .iter()
            .map(|r| {
                let mut m = Map::new();
                m.insert("slot_start_utc".into(), json!(r.get::<_, Option<String>>("slot_start_utc")));
                m.insert("series_key".into(), json!(r.get::<_, Option<String>>("series_key")));
                m.insert("source_kind".into(), json!(r.get::<_, Option<String>>("source_kind")));
                m.insert("unit".into(), json!(r.get::<_, Option<String>>("unit")));
                m.insert("value_num".into(), json!(r.get::<_, Option<f64>>("value_num")));
                m.insert("meta_json".into(), json!(r.get::<_, Option<String>>("meta_json")));
                Value::Object(m)
            })
            .collect())
    }

    async fn live_rows(&self, from: &str, to: &str, keys: &[String]) -> Result<Vec<Value>, String> {
        let _slot = self.0.heavy_slot().await;
        let c = self.0.conn().await.map_err(|e| e.to_string())?;
        let keys: Vec<String> = keys.to_vec();
        let (from, to) = (from.to_string(), to.to_string());
        // Node `history.js` `readLiveWindow`: `FROM ${fineFrom()}` – Einzelzeilen plus Minutenwerte der eigenen Live-Werte.
        let ready = live_tables_ready!(c)?;
        let sql = format!(
            "SELECT to_char(ts_utc AT TIME ZONE 'UTC', {ISO_SQL}) AS ts_utc, series_key, value_num::float8 AS value_num, unit::text AS unit
               FROM {} WHERE scope = 'live' AND series_key = ANY($1) AND ts_utc >= $2::text::timestamptz AND ts_utc < $3::text::timestamptz ORDER BY ts_utc",
            dvhub_sql::live_sql::fine_from_between("timeseries_samples", ready, Some(&from), Some(&to))
        );
        let rows = c.query(sql.as_str(), &[&keys, &from, &to]).await.map_err(|e| e.to_string())?;
        Ok(rows
            .iter()
            .map(|r| {
                json!({
                    "ts_utc": r.get::<_, Option<String>>("ts_utc"),
                    "series_key": r.get::<_, Option<String>>("series_key"),
                    "value_num": r.get::<_, Option<f64>>("value_num"),
                    "unit": r.get::<_, Option<String>>("unit"),
                })
            })
            .collect())
    }
}

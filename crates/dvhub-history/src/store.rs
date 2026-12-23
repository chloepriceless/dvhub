//! Ablage-Zugriffe der Historie (Node `telemetry-store-pg.js` @84694cce): Prüfwerte je Abschnitt mit Merkspeicher
//! (`historySectionFingerprints`, `noteHistoryWrite`), Monatsablage (`getHistoryCacheEntries`,
//! `putHistoryCacheEntry`), Rand-Ladestände (`getSeriesBoundaryValues` mit Datenstufen und Merkspeicher). Die
//! 15-min-Energie- und Preis-Viertelstunden kommen über den Port `PriceStore` (`dvhub-store`). Jede Abfrage läuft mit
//! `statement_timeout` (BAUPLAN A4, Gedächtnis „Abfragen an echter Datenmenge“).

use crate::pg::{DbError, DbResult, Pool, bytea_param, iso, num, parse_iso_ms, ts_ms};
use async_trait::async_trait;
use dvhub_core::ports::{HistoryHooks, PriceStore};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio_postgres::types::{ToSql, Type};

/// Zeitlimit je Abfrage der Historie (ms). Node setzt keins; eine Jahresabfrage dauert an der .60-Kopie < 2 s.
pub const HISTORY_STATEMENT_TIMEOUT_MS: u64 = 120_000;

/// Node `MATERIALIZED_ENERGY_SERIES` in Node-Reihenfolge (24 Hauptreihen + zweiter Akku).
pub const MATERIALIZED_ENERGY_SERIES: [&str; 32] = [
    "grid_import_w",
    "grid_export_w",
    "grid_total_w",
    "pv_total_w",
    "pv_ac_w",
    "battery_power_w",
    "battery_charge_w",
    "battery_discharge_w",
    "load_power_w",
    "load_power_w_ex_managed",
    "vrm_solar_yield_w",
    "vrm_site_consumption_w",
    "vrm_grid_import_ref_w",
    "vrm_grid_export_ref_w",
    "vrm_consumption_input_w",
    "vrm_consumption_output_w",
    "self_consumption_w",
    "solar_direct_use_w",
    "solar_to_battery_w",
    "solar_to_grid_w",
    "grid_direct_use_w",
    "grid_to_battery_w",
    "battery_direct_use_w",
    "battery_to_grid_w",
    "second_battery_charge_w",
    "second_battery_discharge_w",
    "second_solar_to_battery_w",
    "second_grid_to_battery_w",
    "second_battery_to_grid_w",
    "second_battery_direct_use_w",
    "battery_to_second_battery_w",
    "second_battery_to_battery_w",
];

/// Node `TIER_1M_TABLE` / `TIER_15M_TABLE`.
const TIER_1M_TABLE: &str = "timeseries_samples_1m";
const TIER_15M_TABLE: &str = "timeseries_samples_15m";
const TIERS_MISSING_RETRY_MS: i64 = 10 * 60_000;
const FINGERPRINT_MEMO_TTL_MS: i64 = 6 * 3_600_000;
const FINGERPRINT_MEMO_MAX: usize = 512;
/// So oft stellt sich eine Abfrage auf Kleinstgeräten bei vollem Verbindungsvorrat an (je bis 30 s).
const POOL_WAIT_TRIES: u32 = 10;
const BOUNDARY_START_MEMO_TTL_MS: i64 = 10 * 60_000;
const BOUNDARY_START_MEMO_MAX: usize = 64;

/// Prüfwert eines Abschnitts.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionFp {
    pub slot_rows: f64,
    pub fp: String,
}

/// Eintrag der Monatsablage.
#[derive(Debug, Clone)]
pub struct CacheEntry {
    pub fingerprint: String,
    pub payload: Vec<u8>,
}

/// Was die Historie von der Ablage braucht (Node `store` in `createHistoryRuntime`).
#[async_trait]
pub trait HistoryStore: Send + Sync {
    /// `listMaterializedEnergySlots({start, end, sourceKinds: ['vrm_import', 'local_live']})`.
    async fn list_materialized_energy_slots(&self, start: &str, end: &str) -> DbResult<Vec<Value>>;
    /// `listPriceSlots({start, end})` (900 s).
    async fn list_price_slots(&self, start: &str, end: &str) -> DbResult<Vec<Value>>;
    /// `listAggregatedEnergySlots({start, end, bucketSeconds: 900, scopes: ['history', 'live']})`; `None` = gibt es
    /// nicht (Node: `typeof store.listAggregatedEnergySlots !== 'function'`).
    async fn list_aggregated_energy_slots(&self, _start: &str, _end: &str) -> DbResult<Option<Vec<Value>>> {
        Ok(None)
    }
    /// `historySectionFingerprints({boundaries})`.
    async fn history_section_fingerprints(&self, boundaries: &[String]) -> DbResult<Vec<SectionFp>>;
    /// `getHistoryCacheEntries(prefix)`.
    async fn get_history_cache_entries(&self, prefix: &str) -> DbResult<HashMap<String, CacheEntry>>;
    /// `putHistoryCacheEntry(key, fingerprint, payload)`.
    async fn put_history_cache_entry(&self, key: &str, fingerprint: &str, payload: &[u8]) -> DbResult<()>;
    /// `getSeriesBoundaryValues({seriesKey, start, end})` → (Anfangswert, Endwert).
    async fn get_series_boundary_values(&self, series_key: &str, start: &str, end: &str) -> DbResult<(Option<f64>, Option<f64>)>;
    /// Platz für eine schwere Abfrage ([`Sql::heavy_slot`](crate::pg::Sql::heavy_slot)); gilt, bis der Rückgabewert fällt.
    async fn heavy_slot(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        None
    }
    /// Schwere Abfragen laufen einzeln (Kleinstgerät): Monate dann nacheinander laden und rechnen.
    fn heavy_one_at_a_time(&self) -> bool {
        false
    }
}

/// Uhr der Ablage (ms seit Epoche).
pub type NowFn = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Default)]
struct Memos {
    /// (Beginn, Ende) in ms → (geprüft um, Prüfwert), je Abschnitt.
    fingerprint: HashMap<(i64, i64), (i64, SectionFp)>,
    /// key → (at, value, foundMs); Reihenfolge = zuletzt benutzt hinten.
    boundary_start: Vec<(String, i64, f64, i64)>,
    history_write_gen: u64,
    tiers_missing_until: i64,
}

/// Umsetzung über `ctx.db` (SQL wie Node) und den Port `PriceStore`.
pub struct PgHistoryStore {
    db: Arc<dyn Pool>,
    /// `ctx.db` als Port: unbenannte Abfragen wie node-pg ([`unnamed_query`]).
    raw: Option<dvhub_core::ports::Db>,
    prices: Arc<dyn Fn() -> Arc<dyn PriceStore> + Send + Sync>,
    now: NowFn,
    memos: Mutex<Memos>,
    /// Node `liveTablesReady` für `fineFrom()` im Rohdaten-Ausweichpfad.
    live_tables: crate::raw_export::LiveTables,
}

fn err(e: dvhub_core::ports::PortError) -> DbError {
    DbError::msg(e.to_string())
}

/// Eine Abfrage mit Zeitlimit (eigene Transaktion, `SET LOCAL`). BEGIN und SET in einem Text (einfaches Protokoll,
/// ein Hin und Her) – die Messlatte zählt jede Runde. Die Parameter typisiert der jeweils andere Ende: bei
/// [`PortDb`](crate::pg::PortDb) als [`Pool`] gehen sie über [`typed_client_query`](crate::pg::typed_client_query)
/// als echte Typen raus.
pub async fn timed_query(db: &dyn Pool, sql: &str, params: &[Value]) -> DbResult<Vec<crate::pg::Row>> {
    let c = db.connect_sql().await?;
    c.batch(&format!("BEGIN; SET LOCAL statement_timeout = {HISTORY_STATEMENT_TIMEOUT_MS}")).await?;
    match c.query(sql, params).await {
        Ok(r) => {
            c.batch("COMMIT").await?;
            Ok(r.rows)
        }
        Err(e) => {
            let _ = c.batch("ROLLBACK").await;
            Err(e)
        }
    }
}

/// Wie [`timed_query`], aber wie node-pg als **unbenannte** Anweisung mit **typisierten** Parametern (ein Hin und
/// Her, geplant mit den Werten): [`typed_params`](crate::pg::typed_params) macht aus
/// den JSON-Werten echte Typen (INT8/FLOAT8/TEXT/BOOL/BYTEA/TIMESTAMPTZ/_text/NULL) statt untypisierten Texts –
/// `query` über `dvhub-sql` bereitet erst eine benannte Anweisung vor; an der DB-Kopie kosteten die Hypertabellen-
/// Abfragen so bis doppelt so lang wie in Node. Zeilen bleiben `tokio_postgres::Row`.
pub async fn unnamed_rows(db: &dvhub_core::ports::Db, sql: &str, params: &[Value]) -> DbResult<Vec<tokio_postgres::Row>> {
    let c = db.conn().await.map_err(err)?;
    c.batch_execute(&format!("BEGIN; SET LOCAL statement_timeout = {HISTORY_STATEMENT_TIMEOUT_MS}")).await?;
    let tp = crate::pg::typed_params(params);
    let typed: Vec<(&(dyn ToSql + Sync), Type)> = crate::pg::typed_refs(&tp);
    match c.query_typed(sql, &typed).await {
        Ok(rows) => {
            c.batch_execute("COMMIT").await?;
            Ok(rows)
        }
        Err(e) => {
            let _ = c.batch_execute("ROLLBACK").await;
            Err(e.into())
        }
    }
}

/// [`unnamed_rows`] als Zeilen wie node-pg (JSON).
pub async fn unnamed_query(db: &dvhub_core::ports::Db, sql: &str, params: &[Value]) -> DbResult<Vec<crate::pg::Row>> {
    crate::pg::rows_to_json(&unnamed_rows(db, sql, params).await?)
}

/// Wie [`unnamed_rows`], die Zeilen aber einzeln an `f`, während sie ankommen (große Rohabfragen ohne alle Zeilen im
/// Speicher).
pub async fn unnamed_each(
    db: &dvhub_core::ports::Db,
    sql: &str,
    params: &[Value],
    mut f: impl FnMut(&tokio_postgres::Row) -> DbResult<()> + Send,
) -> DbResult<()> {
    use futures_util::TryStreamExt;
    let c = db.conn().await.map_err(err)?;
    c.batch_execute(&format!("BEGIN; SET LOCAL statement_timeout = {HISTORY_STATEMENT_TIMEOUT_MS}")).await?;
    let tp = crate::pg::typed_params(params);
    let run = async {
        let typed: Vec<(&(dyn ToSql + Sync), Type)> = crate::pg::typed_refs(&tp);
        let stream = c.query_typed_raw(sql, typed).await?;
        futures_util::pin_mut!(stream);
        while let Some(row) = stream.try_next().await? {
            f(&row)?;
        }
        Ok::<(), DbError>(())
    };
    match run.await {
        Ok(()) => {
            c.batch_execute("COMMIT").await?;
            Ok(())
        }
        Err(e) => {
            let _ = c.batch_execute("ROLLBACK").await;
            Err(e)
        }
    }
}

/// Eine Zeile der Rohabfrage des Ausweichpfads (getypt, ohne JSON-Umweg).
fn raw_sample(row: &tokio_postgres::Row) -> DbResult<crate::aggregated_slots::RawSample> {
    let ts: std::time::SystemTime = row.try_get("ts_utc")?;
    let ms = match ts.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    };
    let res: Option<f64> = match row.try_get::<_, Option<i32>>("resolution_seconds") {
        Ok(v) => v.map(f64::from),
        Err(_) => row.try_get::<_, Option<i64>>("resolution_seconds").map(|v| v.map(|x| x as f64))?,
    };
    let meta: Option<Value> = match row.try_get::<_, Option<Value>>("meta_json") {
        Ok(v) => v,
        Err(_) => row.try_get::<_, Option<String>>("meta_json")?.map(Value::String),
    };
    Ok(crate::aggregated_slots::RawSample::from_parts(
        row.try_get("series_key")?,
        row.try_get("scope")?,
        ms,
        res,
        row.try_get("value_num")?,
        meta.as_ref(),
    ))
}

impl PgHistoryStore {
    /// `prices` liefert je Aufruf den aktuellen Port (`ctx.ports.price_store.get()`).
    pub fn new(db: Arc<dyn Pool>, prices: Arc<dyn Fn() -> Arc<dyn PriceStore> + Send + Sync>, now: NowFn) -> Arc<Self> {
        Arc::new(Self { db, raw: None, prices, now, memos: Mutex::new(Memos::default()), live_tables: Default::default() })
    }

    /// Wie [`Self::new`]; eigene Abfragen laufen dann über [`unnamed_query`] (wie node-pg).
    pub fn with_raw(
        db: Arc<dyn Pool>,
        raw: dvhub_core::ports::Db,
        prices: Arc<dyn Fn() -> Arc<dyn PriceStore> + Send + Sync>,
        now: NowFn,
    ) -> Arc<Self> {
        Arc::new(Self { db, raw: Some(raw), prices, now, memos: Mutex::new(Memos::default()), live_tables: Default::default() })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Memos> {
        self.memos.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Eine Abfrage mit Zeitlimit (eigene Transaktion, `SET LOCAL`). BEGIN und SET in einem Text (einfaches
    /// Protokoll, ein Hin und Her) – die Messlatte zählt jede Runde.
    async fn q(&self, sql: &str, params: Vec<Value>) -> DbResult<Vec<crate::pg::Row>> {
        self.when_free(|| async {
            match &self.raw {
                Some(raw) => unnamed_query(raw, sql, &params).await,
                None => timed_query(self.db.as_ref(), sql, &params).await,
            }
        })
        .await
    }

    /// Kleinstgerät: Sind alle Verbindungen länger belegt, als der Vorrat wartet, erneut anstellen (die Abfrage lief noch
    /// nicht) – sonst wäre die ganze Rechnung über Monate verloren. Alles andere sofort melden.
    async fn when_free<T, F, Fut>(&self, f: F) -> DbResult<T>
    where
        F: Fn() -> Fut + Send + Sync,
        Fut: std::future::Future<Output = DbResult<T>> + Send,
    {
        let mut tries = if self.db.heavy_one_at_a_time() { POOL_WAIT_TRIES } else { 1 };
        loop {
            tries -= 1;
            match f().await {
                Err(e) if tries > 0 && crate::pg::pool_timeout(&e.message) => {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
                r => return r,
            }
        }
    }

    /// Node `noteHistoryWrite(rows)`: Merkspeicher verwerfen, die ein Schreiben in die Vergangenheit trifft.
    pub fn note_history_write(&self, rows: &[Value]) {
        let now = (self.now)();
        let mut m = self.lock();
        let mut earliest = i64::MAX;
        let times: Vec<Option<i64>> = rows.iter().map(|r| ts_ms(r.get("ts"))).collect();
        for t in times.iter().flatten() {
            earliest = earliest.min(*t);
        }
        // Node: new Date(undefined) → NaN; Math.min mit NaN bleibt (im if) unwirksam, Infinity < x ist falsch.
        if earliest < now - 3_600_000 {
            m.history_write_gen += 1;
        }
        m.boundary_start.retain(|(_, _, _, found)| earliest > *found);
        m.fingerprint.retain(|(s, e), _| !times.iter().flatten().any(|t| (*s..*e).contains(t)));
    }

    async fn query_fingerprints(&self, bounds: &[String], sections: usize) -> DbResult<Vec<SectionFp>> {
        let first = bounds[0].clone();
        let last = bounds[bounds.len() - 1].clone();
        let b: Vec<Value> = bounds.iter().map(|s| json!(s)).collect();
        let series: Vec<Value> = MATERIALIZED_ENERGY_SERIES.iter().map(|s| json!(s)).collect();
        let (energy, prices) = (
            self.q(
                "
        SELECT width_bucket(slot_start_utc, $1::timestamptz[]) AS section,
               COUNT(*)::bigint AS n,
               (EXTRACT(EPOCH FROM MAX(updated_at)) * 1000000)::bigint AS last_us
        FROM energy_slots_15m
        WHERE series_key = ANY($2::text[])
          AND slot_start_utc >= $3 AND slot_start_utc < $4
          AND source_kind = ANY($5::text[])
        GROUP BY 1
      ",
                vec![Value::Array(b.clone()), Value::Array(series), json!(first), json!(last), json!(["vrm_import", "local_live"])],
            ),
            self.q(
                "
        SELECT width_bucket(ts_utc, $1::timestamptz[]) AS section,
               COUNT(*)::bigint AS n,
               SUM(value_num::numeric)::text AS total,
               (EXTRACT(EPOCH FROM MAX(created_at)) * 1000000)::bigint AS last_us
        FROM timeseries_samples
        WHERE series_key IN ('price_ct_kwh', 'price_eur_mwh', 'tariff_import_ct_kwh')
          AND value_num IS NOT NULL
          AND ts_utc >= $2 AND ts_utc < $3
        GROUP BY 1
      ",
                vec![Value::Array(b), json!(first), json!(last)],
            ),
        );
        // Kleinstgerät: nacheinander, damit die Prüfung nur eine der wenigen Verbindungen belegt.
        let (energy, prices) =
            if self.db.heavy_one_at_a_time() { (energy.await?, prices.await?) } else { tokio::try_join!(energy, prices)? };
        let mut out: Vec<SectionFp> = (0..sections).map(|_| SectionFp { slot_rows: 0.0, fp: "0||0||".into() }).collect();
        let mut parts: Vec<(String, String)> = (0..sections).map(|_| ("0|".to_string(), "0||".to_string())).collect();
        let text = |v: Option<&Value>| match v {
            None | Some(Value::Null) => "null".to_string(),
            Some(Value::String(s)) => s.clone(),
            Some(x) => x.to_string(),
        };
        for row in &energy {
            let i = num(row.get("section")).unwrap_or(0.0) as i64 - 1;
            if i < 0 || i as usize >= sections {
                continue;
            }
            let i = i as usize;
            out[i].slot_rows = num(row.get("n")).unwrap_or(0.0);
            parts[i].0 = format!("{}|{}", text(row.get("n")), text(row.get("last_us")));
        }
        for row in &prices {
            let i = num(row.get("section")).unwrap_or(0.0) as i64 - 1;
            if i < 0 || i as usize >= sections {
                continue;
            }
            parts[i.max(0) as usize].1 = format!("{}|{}|{}", text(row.get("n")), text(row.get("total")), text(row.get("last_us")));
        }
        for (i, (e, p)) in parts.iter().enumerate() {
            out[i].fp = format!("{e}|{p}");
        }
        Ok(out)
    }

    fn tier_edge_sql(asc: bool) -> String {
        let (col, dir) = if asc { ("value_first", "ASC") } else { ("value_last", "DESC") };
        format!(
            "
      SELECT v, b FROM (
        (SELECT {col} AS v, bucket_ts AS b FROM {TIER_1M_TABLE}
          WHERE series_key = $1 AND bucket_ts >= $2 AND bucket_ts < $3 AND bucket_ts + interval '60 seconds' <= $3
            AND {col} IS NOT NULL
          ORDER BY bucket_ts {dir} LIMIT 1)
        UNION ALL
        (SELECT {col}, bucket_ts FROM {TIER_15M_TABLE}
          WHERE series_key = $1 AND bucket_ts >= $2 AND bucket_ts < $3 AND bucket_ts + interval '900 seconds' <= $3
            AND {col} IS NOT NULL
          ORDER BY bucket_ts {dir} LIMIT 1)
      ) x ORDER BY b {dir} LIMIT 1"
        )
    }

    async fn tier_edge_value(&self, asc: bool, series: &str, from: &str, until: &str) -> Option<(f64, i64)> {
        if (self.now)() < self.lock().tiers_missing_until {
            return None;
        }
        match self.q(&Self::tier_edge_sql(asc), vec![json!(series), json!(from), json!(until)]).await {
            Ok(rows) => {
                let r = rows.first()?;
                let v = r.get("v").filter(|v| !v.is_null())?;
                Some((num(Some(v)).unwrap_or(f64::NAN), ts_ms(r.get("b")).unwrap_or(0)))
            }
            Err(e) => {
                if e.code.as_deref() == Some("42P01") {
                    self.lock().tiers_missing_until = (self.now)() + TIERS_MISSING_RETRY_MS;
                }
                None
            }
        }
    }

    async fn boundary_start(&self, series: &str, start: &str, end: &str) -> DbResult<Option<f64>> {
        let key = format!("{series}|{start}|{end}");
        let now = (self.now)();
        {
            let mut m = self.lock();
            if let Some(pos) = m.boundary_start.iter().position(|e| e.0 == key) {
                let hit = m.boundary_start.remove(pos);
                if now - hit.1 < BOUNDARY_START_MEMO_TTL_MS {
                    let v = hit.2;
                    m.boundary_start.push(hit);
                    return Ok(Some(v));
                }
                m.boundary_start.insert(pos, hit);
            }
        }
        let write_gen = self.lock().history_write_gen;
        let rows = self
            .q(
                "SELECT value_num, ts_utc FROM timeseries_samples
       WHERE series_key = $1 AND ts_utc >= $2 AND ts_utc < $3 ORDER BY ts_utc ASC LIMIT 1",
                vec![json!(series), json!(start), json!(end)],
            )
            .await?;
        let r = rows.first();
        let start_ms = parse_iso_ms(start).unwrap_or(0);
        let end_ms = parse_iso_ms(end).unwrap_or(0);
        let first_raw = r.and_then(|r| ts_ms(r.get("ts_utc")));
        let mut value = r.and_then(|r| r.get("value_num")).filter(|v| !v.is_null()).map(|v| num(Some(v)).unwrap_or(f64::NAN));
        let mut found = first_raw;
        if first_raw.is_none_or(|f| f - start_ms >= 60_000) {
            let until = first_raw.unwrap_or(end_ms);
            if let Some((v, ms)) = self.tier_edge_value(true, series, start, &iso(until)).await {
                value = Some(v);
                found = Some(ms + 900_000);
            }
        }
        let now = (self.now)();
        if let (Some(v), Some(f)) = (value, found) {
            let mut m = self.lock();
            if f < now - 3_600_000 && write_gen == m.history_write_gen {
                m.boundary_start.retain(|e| e.0 != key);
                m.boundary_start.push((key, now, v, f));
                while m.boundary_start.len() > BOUNDARY_START_MEMO_MAX {
                    m.boundary_start.remove(0);
                }
            }
        }
        Ok(value)
    }
}

/// Node `isoTimestamp(x)`.
fn iso_ts(s: &str) -> DbResult<String> {
    parse_iso_ms(s).map(iso).ok_or_else(|| DbError::msg("Invalid time value"))
}

#[async_trait]
impl HistoryStore for PgHistoryStore {
    async fn list_materialized_energy_slots(&self, start: &str, end: &str) -> DbResult<Vec<Value>> {
        self.when_free(|| async { (self.prices)().list_materialized_energy_slots(start, end).await.map_err(err) }).await
    }

    async fn list_price_slots(&self, start: &str, end: &str) -> DbResult<Vec<Value>> {
        self.when_free(|| async { (self.prices)().list_price_slots(start, end, 900).await.map_err(err) }).await
    }

    /// Node `listAggregatedEnergySlots({start, end, bucketSeconds: 900, scopes: ['history', 'live']})` (1339–1420):
    /// gleiche Abfrage; mit `ctx.db` werden die Zeilen geordnet gelesen und je Bucket sofort zusammengefasst.
    async fn list_aggregated_energy_slots(&self, start: &str, end: &str) -> DbResult<Option<Vec<Value>>> {
        use crate::aggregated_slots::{SlotAggregator, aggregate_rows, aggregated_slots_params, aggregated_slots_sql};
        const SCOPES: [&str; 2] = ["history", "live"];
        let (from, to) = (iso_ts(start)?, iso_ts(end)?);
        let params = aggregated_slots_params(&from, &to, &SCOPES);
        let ready = self.live_tables.ready(self.db.as_ref()).await;
        let sql = aggregated_slots_sql(SCOPES.len(), ready, Some((&from, &to)));
        match &self.raw {
            Some(raw) => {
                let mut agg = SlotAggregator::new(900);
                unnamed_each(raw, &sql, &params, |row| {
                    agg.push_ordered(raw_sample(row)?);
                    Ok(())
                })
                .await?;
                Ok(Some(agg.finish()))
            }
            None => Ok(Some(aggregate_rows(&timed_query(self.db.as_ref(), &sql, &params).await?, 900))),
        }
    }

    async fn history_section_fingerprints(&self, boundaries: &[String]) -> DbResult<Vec<SectionFp>> {
        let bounds: Vec<String> = boundaries.iter().map(|b| iso_ts(b)).collect::<DbResult<_>>()?;
        let sections = bounds.len().saturating_sub(1);
        if sections == 0 {
            return Ok(Vec::new());
        }
        // Je Abschnitt (Monat) eine Abfrage und ein Merker: über ein ganzes Jahr am Stück lief sie auf kleinen Geräten in
        // die Zeitgrenze, und jedes Schreiben in einen Monat verwarf die Prüfwerte aller anderen.
        let mut out = Vec::with_capacity(sections);
        for w in bounds.windows(2) {
            let key = (parse_iso_ms(&w[0]).unwrap_or(0), parse_iso_ms(&w[1]).unwrap_or(0));
            let now = (self.now)();
            let (known, write_gen) = {
                let m = self.lock();
                (m.fingerprint.get(&key).filter(|(at, _)| now - at < FINGERPRINT_MEMO_TTL_MS).map(|(_, v)| v.clone()), m.history_write_gen)
            };
            if let Some(v) = known {
                out.push(v);
                continue;
            }
            let slot = self.db.heavy_slot().await;
            let value = self.query_fingerprints(w, 1).await?.pop().unwrap_or(SectionFp { slot_rows: 0.0, fp: "0||0||".into() });
            drop(slot);
            let mut m = self.lock();
            // Während der Abfrage in die Vergangenheit geschrieben: nicht merken, der Wert kann schon alt sein.
            if m.history_write_gen == write_gen {
                if m.fingerprint.len() >= FINGERPRINT_MEMO_MAX {
                    m.fingerprint.clear();
                }
                m.fingerprint.insert(key, (now, value.clone()));
            }
            out.push(value);
        }
        Ok(out)
    }

    async fn get_history_cache_entries(&self, prefix: &str) -> DbResult<HashMap<String, CacheEntry>> {
        let rows = self
            .q(
                "SELECT cache_key, fingerprint, payload FROM history_summary_cache
       WHERE starts_with(cache_key, $1)",
                vec![json!(prefix)],
            )
            .await?;
        let mut out = HashMap::new();
        for r in rows {
            let key = r.get("cache_key").and_then(Value::as_str).unwrap_or_default().to_string();
            let fingerprint = r.get("fingerprint").and_then(Value::as_str).unwrap_or_default().to_string();
            let payload = r
                .get("payload")
                .and_then(|p| p.get("$bytes"))
                .and_then(Value::as_str)
                .and_then(|h| hex::decode(h).ok())
                .unwrap_or_default();
            out.insert(key, CacheEntry { fingerprint, payload });
        }
        Ok(out)
    }

    async fn heavy_slot(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        self.db.heavy_slot().await
    }

    fn heavy_one_at_a_time(&self) -> bool {
        self.db.heavy_one_at_a_time()
    }

    async fn put_history_cache_entry(&self, key: &str, fingerprint: &str, payload: &[u8]) -> DbResult<()> {
        self.q(
            "INSERT INTO history_summary_cache (cache_key, fingerprint, payload, updated_at)
       VALUES ($1, $2, $3, now())
       ON CONFLICT (cache_key)
       DO UPDATE SET fingerprint = EXCLUDED.fingerprint, payload = EXCLUDED.payload, updated_at = now()",
            vec![json!(key), json!(fingerprint), bytea_param(payload)],
        )
        .await?;
        Ok(())
    }

    async fn get_series_boundary_values(&self, series_key: &str, start: &str, end: &str) -> DbResult<(Option<f64>, Option<f64>)> {
        let start = iso_ts(start)?;
        let end = iso_ts(end)?;
        let (start_value, end_rows) = tokio::try_join!(
            self.boundary_start(series_key, &start, &end),
            self.q(
                "SELECT value_num, ts_utc FROM timeseries_samples
         WHERE series_key = $1 AND ts_utc >= $2 AND ts_utc < $3 ORDER BY ts_utc DESC LIMIT 1",
                vec![json!(series_key), json!(start), json!(end)],
            )
        )?;
        let end_row = end_rows.first();
        let mut end_value = end_row.and_then(|r| r.get("value_num")).filter(|v| !v.is_null()).map(|v| num(Some(v)).unwrap_or(f64::NAN));
        let end_ms = parse_iso_ms(&end).unwrap_or(0);
        let last_raw = end_row.and_then(|r| ts_ms(r.get("ts_utc")));
        if last_raw.is_none_or(|l| end_ms - l >= 60_000) {
            let from = last_raw.map_or(start.clone(), |l| iso(l + 1));
            if let Some((v, _)) = self.tier_edge_value(false, series_key, &from, &end).await {
                end_value = Some(v);
            }
        }
        Ok((start_value, end_value))
    }
}

/// Port `HistoryHooks` (`dvhub-history` → `dvhub-store`): Schreiben in die Vergangenheit verwirft die Merkspeicher.
pub struct StoreHistoryHooks {
    pub store: Arc<PgHistoryStore>,
    /// Node `rawConsumersReady` (Nachrechnungen fertig); bis Rückfüllung/Wirkungsgrad portiert sind: `true`.
    pub raw_ready: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl HistoryHooks for StoreHistoryHooks {
    fn raw_consumers_ready(&self) -> bool {
        (self.raw_ready)()
    }
    fn note_history_write(&self, rows: &[Value]) {
        self.store.note_history_write(rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoDb;
    #[async_trait::async_trait]
    impl crate::pg::Sql for NoDb {
        async fn query(&self, _sql: &str, _params: &[Value]) -> DbResult<crate::pg::Rows> {
            Err(DbError::msg("keine DB"))
        }
        async fn batch(&self, _sql: &str) -> DbResult<()> {
            Err(DbError::msg("keine DB"))
        }
    }
    #[async_trait::async_trait]
    impl Pool for NoDb {
        async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn crate::pg::Sql + 'a>> {
            Err(DbError::msg("keine DB"))
        }
    }

    const NOW: i64 = 1_765_000_000_000;

    fn store() -> Arc<PgHistoryStore> {
        let s = PgHistoryStore::new(
            Arc::new(NoDb),
            Arc::new(|| Arc::new(dvhub_core::ports::NoPriceStore) as Arc<dyn PriceStore>),
            Arc::new(|| NOW),
        );
        {
            let mut m = s.lock();
            m.boundary_start = vec![("a".into(), 0, 1.0, NOW - 10 * 3_600_000), ("b".into(), 0, 2.0, NOW - 2 * 3_600_000)];
            m.fingerprint.insert((0, NOW - 5 * 3_600_000), (0, SectionFp { slot_rows: 0.0, fp: String::new() }));
        }
        s
    }

    fn row(ms: i64) -> Value {
        json!({ "ts": dvhub_types::jsdate::iso(ms) })
    }

    /// Verwerf-Regeln wie Node `noteHistoryWrite` (`telemetry-store-pg.js` 1446): Zähler nur bei Schreiben älter als 1 h,
    /// Anfangswerte mit `earliest <= foundMs` weg, Fingerabdrücke weg, sobald eine Zeile in ihrem Abschnitt liegt.
    #[test]
    fn merkspeicher_verwerfen_wie_node() {
        // Live-Schreiben (jüngste Stunde): nichts verworfen, Zähler bleibt.
        let s = store();
        s.note_history_write(&[row(NOW - 60_000)]);
        let m = s.lock();
        assert_eq!((m.history_write_gen, m.boundary_start.len(), m.fingerprint.len()), (0, 2, 1));
        drop(m);
        // Genau auf den gefundenen Zeitpunkt von „b“ (<=): b weg, a bleibt; Fingerabdruck bleibt (nicht vor dem Ende).
        let s = store();
        s.note_history_write(&[row(NOW - 2 * 3_600_000)]);
        let m = s.lock();
        assert_eq!(m.history_write_gen, 1);
        assert_eq!(m.boundary_start.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), vec!["a"]);
        assert_eq!(m.fingerprint.len(), 1);
        drop(m);
        // Eine Zeile vor dem Fingerabdruck-Ende: alles weg.
        let s = store();
        s.note_history_write(&[row(NOW - 30 * 60_000), row(NOW - 6 * 3_600_000)]);
        let m = s.lock();
        assert_eq!((m.history_write_gen, m.boundary_start.len(), m.fingerprint.len()), (1, 1, 0));
        drop(m);
        // Ungültige Zeitpunkte zählen nicht (Node NaN): nichts verworfen.
        let s = store();
        s.note_history_write(&[json!({ "ts": "kaputt" }), json!({})]);
        let m = s.lock();
        assert_eq!((m.history_write_gen, m.boundary_start.len(), m.fingerprint.len()), (0, 2, 1));
    }

    /// Zählt die Abfragen und merkt sich deren Zeitraum (letzte zwei Zeitwerte der Parameter).
    #[derive(Clone, Default)]
    struct Zaehler(Arc<Mutex<Vec<(String, String)>>>);
    #[async_trait::async_trait]
    impl crate::pg::Sql for Zaehler {
        async fn query(&self, _sql: &str, params: &[Value]) -> DbResult<crate::pg::Rows> {
            let zeit: Vec<String> = params.iter().filter_map(Value::as_str).map(str::to_string).collect();
            self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((zeit[0].clone(), zeit[1].clone()));
            Ok(crate::pg::Rows::default())
        }
        async fn batch(&self, _sql: &str) -> DbResult<()> {
            Ok(())
        }
    }
    #[async_trait::async_trait]
    impl Pool for Zaehler {
        async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn crate::pg::Sql + 'a>> {
            Ok(Box::new(self.clone()))
        }
    }

    /// Kleine Geräte: eine Prüfabfrage über das ganze Jahr lief dort in die Zeitgrenze (120 s), dann galt kein Monat der
    /// Ablage. Je Monat eine eigene Abfrage, jeder Monat bleibt für sich gemerkt.
    #[tokio::test]
    async fn gueltigkeit_je_monat_geprueft_und_gemerkt() -> DbResult<()> {
        let db = Zaehler::default();
        let s = PgHistoryStore::new(
            Arc::new(db.clone()),
            Arc::new(|| Arc::new(dvhub_core::ports::NoPriceStore) as Arc<dyn PriceStore>),
            Arc::new(|| NOW),
        );
        let g: Vec<String> =
            ["2025-01-01", "2025-02-01", "2025-03-01", "2025-04-01"].iter().map(|d| format!("{d}T00:00:00.000Z")).collect();
        let abfragen = || std::mem::take(&mut *db.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        assert_eq!(s.history_section_fingerprints(&g[..3]).await?.len(), 2);
        let mut a = abfragen();
        a.dedup();
        assert_eq!(a, vec![(g[0].clone(), g[1].clone()), (g[1].clone(), g[2].clone())]);
        // Ein Monat mehr: nur der neue wird geprüft.
        assert_eq!(s.history_section_fingerprints(&g).await?.len(), 3);
        let mut a = abfragen();
        a.dedup();
        assert_eq!(a, vec![(g[2].clone(), g[3].clone())]);
        // Schreiben in den Februar: nur der Februar wird neu geprüft.
        s.note_history_write(&[json!({ "ts": "2025-02-10T00:00:00.000Z" })]);
        s.history_section_fingerprints(&g).await?;
        let mut a = abfragen();
        a.dedup();
        assert_eq!(a, vec![(g[1].clone(), g[2].clone())]);
        Ok(())
    }

    /// Alle Verbindungen belegt (kleines Gerät): Eine Jahresansicht rechnet viele Minuten, ein einzelnes Warten über die
    /// Frist des Verbindungsvorrats darf sie nicht verwerfen. Größere Geräte melden den Fehler sofort.
    #[tokio::test(start_paused = true)]
    async fn voller_verbindungsvorrat_verwirft_die_historie_nicht() {
        struct Voll(std::sync::atomic::AtomicUsize, bool, &'static str);
        #[async_trait::async_trait]
        impl crate::pg::Sql for Voll {
            async fn query(&self, _sql: &str, _params: &[Value]) -> DbResult<crate::pg::Rows> {
                Err(DbError::msg("nur über eine Verbindung"))
            }
            async fn batch(&self, _sql: &str) -> DbResult<()> {
                Ok(())
            }
            fn heavy_one_at_a_time(&self) -> bool {
                self.1
            }
        }
        #[async_trait::async_trait]
        impl Pool for Voll {
            async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn crate::pg::Sql + 'a>> {
                use std::sync::atomic::Ordering::SeqCst;
                if self.0.load(SeqCst) > 0 {
                    self.0.fetch_sub(1, SeqCst);
                    return Err(DbError::msg(self.2));
                }
                Ok(Box::new(Zaehler::default()))
            }
        }
        let voll = "keine Datenbankverbindung: Timeout occurred while waiting for a slot to become available";
        for (klein, text, geht) in
            [(true, voll, true), (false, voll, false), (true, "keine Datenbankverbindung: connection refused", false)]
        {
            let s = PgHistoryStore::new(
                Arc::new(Voll(std::sync::atomic::AtomicUsize::new(3), klein, text)),
                Arc::new(|| Arc::new(dvhub_core::ports::NoPriceStore) as Arc<dyn PriceStore>),
                Arc::new(|| NOW),
            );
            let r = s.q("SELECT 1", vec![json!("a"), json!("b")]).await;
            assert_eq!(r.is_ok(), geht, "{klein} {text}: {r:?}");
        }
    }
}

//! Schreibmenge je Tag (Auftrag `dvhub-store`): ein simulierter Tag eigener 5-s-Werte durch Puffer + Store, WAL-Bytes gemessen.
//! Nur mit `DVHUB_DAY_PG=host:port:pw`, `DVHUB_DAY_DB=<frische DB mit Schema>`, `DVHUB_DAY_FILE=<day.json>`.
//! Gegenstück Node: `.cache/p11-w/node-day.mjs` (siehe `.planning/pakete/P11.md`).

#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_store::buffers::{BatchWriter, Snapshot, TelemetryWriteBuffer, WriteBufferCfg};
use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::live_minutes::BrotliQ6;
use dvhub_store::rows::SampleRow;
use dvhub_store::sql::Sql;
use dvhub_store::telemetry_store_pg::{Store, WriteOpts};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

struct W(Arc<Store>, AtomicUsize);

#[async_trait]
impl BatchWriter for W {
    async fn write(&self, rows: &[SampleRow], opts: Option<&mut WriteOpts>) -> bool {
        self.1.fetch_add(1, Ordering::SeqCst);
        // DVHUB_DAY_OHNE_PAKET=1: Pakete weglassen (Zerlegung der Schreibmenge, Gegenstück Node OHNE_PAKET=1).
        let mut opts = opts;
        if std::env::var("DVHUB_DAY_OHNE_PAKET").is_ok()
            && let Some(o) = opts.as_deref_mut()
        {
            o.pack = None;
        }
        match self.0.write_samples(rows, opts).await {
            Ok(_) => true,
            Err(e) => {
                eprintln!("{}", e.message);
                false
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ein_tag_schreibmenge() {
    let (Ok(pgv), Ok(name), Ok(file)) = (std::env::var("DVHUB_DAY_PG"), std::env::var("DVHUB_DAY_DB"), std::env::var("DVHUB_DAY_FILE"))
    else {
        eprintln!("DVHUB_DAY_* fehlen – übersprungen");
        return;
    };
    let mut p = pgv.splitn(3, ':');
    let (host, port, pw): (String, u16, String) = (p.next().unwrap().into(), p.next().unwrap().parse().unwrap(), p.next().unwrap().into());
    let db = PgDb::new(DbConfig { host, port, name, user: "postgres".into(), password: pw, ssl: false, pool_max: Some(3) }, 3).unwrap();
    let day: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let t0 = day["t0"].as_i64().unwrap();
    let keys: Vec<String> = serde_json::from_value(day["keys"].clone()).unwrap();
    let units: Vec<String> = serde_json::from_value(day["units"].clone()).unwrap();
    let snaps = day["snaps"].as_array().unwrap();
    let clock = Arc::new(AtomicI64::new(t0));
    let c1 = clock.clone();
    let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(move || c1.load(Ordering::SeqCst));
    let store = Arc::new(Store::new(db.clone(), Arc::new(BrotliQ6), true, now, 45.0));
    store.refresh_live_tables(true).await;
    let w = Arc::new(W(store, AtomicUsize::new(0)));
    let (c2, c3) = (clock.clone(), clock.clone());
    let buf = TelemetryWriteBuffer::new(
        WriteBufferCfg { batch_ms: 300_000.0, live_minutes: true, ..Default::default() },
        w.clone(),
        Arc::new(move || c2.load(Ordering::SeqCst) as f64),
        Arc::new(move || c3.load(Ordering::SeqCst) as f64),
    );
    let wal = || {
        let db = db.clone();
        async move {
            db.query("SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '0/0')::float8 AS b", &[]).await.unwrap().rows[0]["b"]
                .as_f64()
                .unwrap()
        }
    };
    db.batch("CHECKPOINT").await.unwrap();
    let w0 = wal().await;
    let cpu0 = std::time::Instant::now();
    for (n, s) in snaps.iter().enumerate() {
        let t = t0 + n as i64 * 5000;
        clock.store(t, Ordering::SeqCst);
        let rows = keys
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let mut r = SampleRow::live(k, t, 5.0, s[i].as_f64(), &units[i]);
                r.resolution_seconds = None;
                r
            })
            .collect();
        buf.capture(Snapshot { rows, resolution_seconds: Some(5.0) });
        buf.flush(false);
        buf.settle().await;
        if n % 360 == 359 {
            db.batch("CHECKPOINT").await.unwrap();
        }
    }
    clock.fetch_add(3_600_000, Ordering::SeqCst);
    buf.flush(true);
    buf.settle().await;
    db.batch("CHECKPOINT").await.unwrap();
    let w1 = wal().await;
    let sz = db
        .query("SELECT sum(pg_total_relation_size(c.oid))::float8 AS b FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE c.relkind IN ('r','t','i') AND n.nspname IN ('public','_timescaledb_internal')", &[])
        .await
        .unwrap()
        .rows[0]["b"]
        .as_f64()
        .unwrap();
    let cnt = db
        .query("SELECT (SELECT count(*) FROM timeseries_samples)::int s, (SELECT count(*) FROM timeseries_samples_1m)::int m, (SELECT count(*) FROM telemetry_raw_packs)::int p, (SELECT coalesce(sum(octet_length(data)),0)::int FROM telemetry_raw_packs) pb, (SELECT count(*) FROM energy_slots_15m)::int e", &[])
        .await
        .unwrap()
        .rows[0]
        .clone();
    let mut out = json!({"seite": "rust", "schreibvorgaenge": w.1.load(Ordering::SeqCst), "wal_MB": ((w1 - w0) / 1e4).round() / 100.0, "db_MB": (sz / 1e4).round() / 100.0, "lauf_s": cpu0.elapsed().as_secs_f64().round()});
    for (k, v) in cnt {
        out[k] = v;
    }
    println!("ERGEBNIS {out}");
    db.close();
}

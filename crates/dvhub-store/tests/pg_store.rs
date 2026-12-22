//! Gegen eine echte TimescaleDB (nur mit `DVHUB_TEST_PG=host:port:passwort`, sonst übersprungen). Jeder Test legt
//! eine eigene frische Datenbank an.

#![allow(clippy::unwrap_used)]

use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::live_minutes::NoPackCodec;
use dvhub_store::rows::SampleRow;
use dvhub_store::sql::{Pool, Sql};
use dvhub_store::telemetry_store_pg::{Store, ensure_pg_schema, run_pending_migrations};
use serde_json::{Value, json};
use std::sync::Arc;

fn pg_env() -> Option<(String, u16, String)> {
    let v = std::env::var("DVHUB_TEST_PG").ok()?;
    let mut p = v.splitn(3, ':');
    Some((p.next()?.to_string(), p.next()?.parse().ok()?, p.next()?.to_string()))
}

async fn fresh_db(name: &str) -> Option<Arc<PgDb>> {
    let (host, port, pw) = pg_env()?;
    let admin = PgDb::new(
        DbConfig {
            host: host.clone(),
            port,
            name: "postgres".into(),
            user: "postgres".into(),
            password: pw.clone(),
            ssl: false,
            pool_max: Some(1),
        },
        1,
    )
    .ok()?;
    admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.expect("drop");
    admin.batch(&format!("CREATE DATABASE {name}")).await.expect("create");
    admin.close();
    PgDb::new(DbConfig { host, port, name: name.into(), user: "postgres".into(), password: pw, ssl: false, pool_max: Some(3) }, 3).ok()
}

async fn setup(name: &str, timescale: bool) -> Option<Arc<PgDb>> {
    let db = fresh_db(name).await?;
    ensure_pg_schema(db.as_ref()).await.expect("schema");
    let m = run_pending_migrations(db.as_ref(), timescale).await.expect("migrations");
    assert_eq!(m["failed"], json!([]), "{m}");
    assert_eq!(m["missing"], json!([]), "{m}");
    Some(db)
}

fn now_fixed() -> Arc<dyn Fn() -> i64 + Send + Sync> {
    Arc::new(|| 1_796_194_800_000 + 3_600_000)
}

async fn scalar(db: &dyn Sql, q: &str) -> Value {
    db.query(q, &[]).await.expect(q).rows.into_iter().next().and_then(|r| r.into_iter().next().map(|x| x.1)).unwrap_or(Value::Null)
}

#[tokio::test]
async fn schema_migrationen_und_schreibweg() {
    let Some(db) = setup("p11_schreibweg", true).await else {
        eprintln!("DVHUB_TEST_PG fehlt – übersprungen");
        return;
    };
    // Zweiter Lauf: nichts mehr anzuwenden.
    let m = run_pending_migrations(db.as_ref(), true).await.expect("migrations 2");
    assert_eq!(m["applied"], json!([]));
    let store = Store::new(db.clone(), Arc::new(NoPackCodec), false, now_fixed(), 45.0);
    let t0 = 1_796_194_800_000i64; // 2026-12-02 07:00 UTC
    let rows: Vec<SampleRow> = (0..12).map(|i| SampleRow::live("grid_import_w", t0 + i * 5000, 5.0, Some(3600.0), "W")).collect();
    store.write_raw_samples(&rows).await.expect("write");
    assert_eq!(scalar(db.as_ref(), "SELECT count(*)::int FROM timeseries_samples").await, json!(12));
    let e = scalar(db.as_ref(), "SELECT value_num FROM energy_slots_15m WHERE series_key = 'grid_import_w' AND source_kind = 'local_live'")
        .await;
    assert!((e.as_f64().unwrap() - 0.06).abs() < 1e-9, "12 × 5 s × 3,6 kW = 0,06 kWh, war {e}");
    // Wiederholung desselben Pakets: Energie bleibt (Doppelzählschutz über xmax = 0).
    store.write_raw_samples(&rows).await.expect("write 2");
    let e2 = scalar(db.as_ref(), "SELECT value_num FROM energy_slots_15m WHERE series_key = 'grid_import_w'").await;
    assert_eq!(e, e2, "Wiederholung zählt nicht doppelt");
    let meta = scalar(db.as_ref(), "SELECT meta_json::text FROM energy_slots_15m WHERE series_key = 'grid_import_w'").await;
    let meta: Value = serde_json::from_str(meta.as_str().unwrap()).unwrap();
    assert_eq!(meta, json!({"coverageS": 60, "samples": 12, "maxResS": 5}));
    // Status und Grenzen
    let st = store.get_status().await.expect("status");
    assert_eq!(st["dbPath"], json!("postgresql"));
    let b = store.get_telemetry_bounds().await.expect("bounds");
    assert_eq!(b["earliest"], json!("2026-12-02T07:00:00.000Z"));
    db.close();
}

#[tokio::test]
async fn minutenwerte_mit_kennung_nur_einmal() {
    let Some(db) = setup("p11_minuten", true).await else { return };
    let store = Store::new(db.clone(), Arc::new(NoPackCodec), true, now_fixed(), 45.0);
    assert!(store.refresh_live_tables(true).await, "Tabellen aus Migration 028");
    let t0 = 1_796_194_800_000i64;
    let rows: Vec<SampleRow> = (0..24).map(|i| SampleRow::live("pv_total_w", t0 + i * 5000, 5.0, Some(1200.0), "W")).collect();
    let r = store.write_live_batch("boot-1", &rows, None).await.expect("live");
    assert!(r.written);
    assert_eq!(r.minutes, 2);
    let again = store.write_live_batch("boot-1", &rows, None).await.expect("live 2");
    assert!(!again.written, "gleiche Kennung → nichts");
    assert_eq!(scalar(db.as_ref(), "SELECT count(*)::int FROM timeseries_samples_1m").await, json!(2));
    assert_eq!(scalar(db.as_ref(), "SELECT sum(n)::int FROM timeseries_samples_1m").await, json!(24));
    let e = scalar(db.as_ref(), "SELECT value_num FROM energy_slots_15m WHERE series_key = 'pv_total_w'").await;
    assert!((e.as_f64().unwrap() - 0.04).abs() < 1e-9, "{e}");
    assert_eq!(scalar(db.as_ref(), "SELECT count(*)::int FROM telemetry_live_since").await, json!(1));
    // Grenzen: nur Minuten da (keine Einzelzeilen).
    let b = store.get_telemetry_bounds().await.expect("bounds");
    assert_eq!(b, json!({"earliest": "2026-12-02T07:00:00.000Z", "latest": "2026-12-02T07:01:00.000Z"}));
    // Beginn weit vor der ersten Minute: der Rand von 30 Tagen ist leer, gesucht wird dann ab dem Beginn. Minuten davor
    // zählen nicht.
    db.batch(
        "UPDATE telemetry_live_since SET started_at = '2026-03-01T00:00:00Z';
         INSERT INTO timeseries_samples_1m SELECT (jsonb_populate_record(t, '{\"bucket_ts\": \"2026-02-01T00:00:00Z\"}')).*
           FROM timeseries_samples_1m t ORDER BY bucket_ts LIMIT 1",
    )
    .await
    .expect("alte Minute");
    assert_eq!(store.get_telemetry_bounds().await.expect("bounds 2"), b);
    assert_eq!(store.get_status().await.expect("status")["lastWriteAt"], json!("2026-12-02T07:01:00.000Z"));
    db.close();
}

#[tokio::test]
async fn stufen_verdichten_echt() {
    let Some(db) = setup("p11_stufen", true).await else { return };
    // Feinwerte 07:00–08:00 UTC, Verdichter bis „jetzt − 30 min“.
    let store = Store::new(db.clone(), Arc::new(NoPackCodec), false, now_fixed(), 45.0);
    let t0 = 1_796_194_800_000i64;
    let rows: Vec<SampleRow> =
        (0..720).map(|i| SampleRow::live("battery_soc_pct", t0 + i * 5000, 5.0, Some(50.0 + (i % 10) as f64), "%")).collect();
    store.write_raw_samples(&rows).await.expect("write");
    let pool: Arc<dyn Pool> = db.clone();
    let tiers = dvhub_store::telemetry_tiers::TelemetryTiers::new(pool, Arc::new(move || t0 + 2 * 3_600_000), Arc::new(|| false));
    let out = tiers.run_once(&|_, _, _| {}).await.expect("lauf");
    assert!(out.get("error").is_none(), "{out}");
    assert_eq!(scalar(db.as_ref(), "SELECT count(*)::int FROM timeseries_samples_1m").await, json!(60));
    assert_eq!(scalar(db.as_ref(), "SELECT count(*)::int FROM timeseries_samples_15m").await, json!(4));
    let avg = scalar(db.as_ref(), "SELECT round(avg(value_avg)::numeric, 3)::text FROM timeseries_samples_15m").await;
    assert_eq!(avg, json!("54.500"));
    let cov = tiers.coverage().await.expect("cov");
    assert_eq!(cov["cursor"], json!("2026-12-02T08:30:00.000Z"), "{cov}");
    db.close();
}

/// Profilwechsel über alle Profile an echtem TimescaleDB (Fund Vergleichsbank 08.12.: `SELECT alter_job(...)` gibt
/// `record` zurück – der Lauf brach mit „Spaltentyp record nicht unterstützt“ ab, Node ignoriert das Ergebnis).
#[tokio::test]
async fn timescale_tuning_alle_profile() {
    use dvhub_store::db_tuning::tune_timescale;
    use dvhub_store::storage_profile::profile;
    let Some(db) = setup("p11_tuning", true).await else { return };
    let mut sched_changed = false;
    for name in ["gross", "mittel", "klein", "winzig", "gross"] {
        let p = profile(name).expect("profil");
        let r = tune_timescale(db.as_ref(), Some(&p)).await.unwrap_or_else(|e| panic!("{name}: {e:?}"));
        sched_changed |= r["changed"].as_array().is_some_and(|c| c.contains(&json!("compress_schedule")));
        let again = tune_timescale(db.as_ref(), Some(&p)).await.expect("zweiter lauf");
        assert_eq!(again["changed"], json!([]), "{name}: stabil nach einem Lauf");
    }
    assert!(sched_changed, "mindestens ein Zeitplan-Wechsel geprüft");
    db.close();
}

/// Stufen-Tabellen werden wie in Node zu Hypertables mit Kompression (Fund Vergleichsbank 08.12.: Node-DB hatte
/// `timeseries_samples_1m/_15m` als Hypertables, Rust nicht – `create_hypertable` gibt `record` zurück).
#[tokio::test]
async fn stufen_werden_hypertables() {
    use dvhub_store::telemetry_tiers::ensure_tier_storage;
    let Some(db) = setup("p11_tier_ht", true).await else { return };
    let st = ensure_tier_storage(db.as_ref()).await.expect("stufen");
    for (name, t) in st["tables"].as_object().expect("tables") {
        assert!(t.get("error").is_none(), "{name}: {t}");
        assert_eq!((name.as_str(), &t["hypertable"], &t["compression"]), (name.as_str(), &json!(true), &json!(true)), "{st}");
    }
    let n = scalar(
        db.as_ref(),
        "SELECT count(*)::int AS n FROM timescaledb_information.hypertables
          WHERE hypertable_name IN ('timeseries_samples_1m', 'timeseries_samples_15m') AND compression_enabled",
    )
    .await;
    assert_eq!(n, json!(2));
    for t in st["tables"].as_object().expect("tables").values() {
        assert_eq!(t["changed"], json!(["hypertable", "compression_enabled", "compression_policy"]), "{st}");
    }
    let again = ensure_tier_storage(db.as_ref()).await.expect("zweiter lauf");
    for t in again["tables"].as_object().expect("tables").values() {
        assert_eq!((&t["hypertable"], &t["changed"]), (&json!(true), &json!([])), "zweiter Lauf ändert nichts: {again}");
    }
    db.close();
}

/// Preise und Tarife stehen nie in den Minutenwerten: deren Tabelle darf `list_series_samples` für sie nicht anfassen
/// (Kopie der .60: 514 Tages-Chunks geöffnet, 105 MB je Verbindung). Beweis: Die Minutentabelle ist gesperrt.
#[tokio::test]
async fn preisreihen_lesen_keine_minutenwerte() {
    let Some(db) = setup("p11_preis_min", true).await else { return };
    dvhub_store::telemetry_tiers::ensure_tier_storage(db.as_ref()).await.expect("stufen");
    let st = Store::new(db.clone(), Arc::new(NoPackCodec), true, Arc::new(|| 1_797_000_000_000), 45.0);
    assert!(st.refresh_live_tables(true).await, "Minuten-Tabellen da");
    db.batch(
        "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
         VALUES ('tarif_x', 'tariff', 'test', 'raw', '2026-12-01T00:00:00Z', 3600, 31.5)",
    )
    .await
    .expect("preis");
    let halter = db.connect().await.expect("verbindung");
    halter.batch("BEGIN; LOCK TABLE timeseries_samples_1m IN ACCESS EXCLUSIVE MODE").await.expect("sperre");
    let r = tokio::time::timeout(std::time::Duration::from_secs(5), st.list_series_samples("tarif_x", Some("tariff"), None, None)).await;
    let live = tokio::time::timeout(std::time::Duration::from_secs(1), st.list_series_samples("tarif_x", Some("live"), None, None)).await;
    halter.batch("ROLLBACK").await.expect("sperre auf");
    let rows = r.expect("wartet nicht auf die Minutentabelle").expect("abfrage");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["value"], json!(31.5));
    assert!(live.is_err(), "im Bereich live werden die Minuten weiter gelesen");
    db.close();
}

/// Alte Verbindungen werden geschlossen, sonst behält PostgreSQL deren Speicher für immer.
#[tokio::test]
async fn alte_verbindungen_werden_ersetzt() {
    let Some(db) = fresh_db("p11_alter").await else { return };
    let cfg = db.config.clone();
    db.close();
    let pid = "SELECT pg_backend_pid() AS n";
    let jung = PgDb::new(cfg.clone(), 1).expect("pool");
    assert_eq!(scalar(jung.as_ref(), pid).await, scalar(jung.as_ref(), pid).await, "junge Verbindung bleibt");
    jung.close();
    let alt = PgDb::new(cfg, 1).expect("pool").with_max_age(std::time::Duration::from_millis(200));
    let a = scalar(alt.as_ref(), pid).await;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_ne!(a, scalar(alt.as_ref(), pid).await, "alte Verbindung ersetzt");
    alt.close();
}

/// Nach einer schweren Abfrage gibt PostgreSQL den Speicher erst mit der Verbindung frei: auf kleinen Geräten schließen.
#[tokio::test]
async fn schwere_abfrage_hinterlaesst_keine_verbindung() {
    let Some(db) = fresh_db("p11_schwer").await else { return };
    let cfg = db.config.clone();
    db.close();
    let pid = "SELECT pg_backend_pid() AS n";
    for (gate, neu) in [(true, true), (false, false)] {
        let db = PgDb::new(cfg.clone(), 1).expect("pool").with_heavy_gate(gate);
        let slot = dvhub_store::sql::Sql::heavy_slot(db.as_ref()).await;
        let a = scalar(db.as_ref(), pid).await;
        assert_eq!(a, scalar(db.as_ref(), pid).await, "während der Abfrage dieselbe");
        drop(slot);
        assert_eq!(a != scalar(db.as_ref(), pid).await, neu, "gate={gate}");
        db.close();
    }
}

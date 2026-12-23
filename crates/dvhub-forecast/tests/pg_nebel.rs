//! Nebelmodus und pvnode-Wetter gegen eine echte TimescaleDB: altes Schema → neues, Lesen und Schreiben, Lernen aus den
//! Schnappschüssen, Aufräumen, alte Version danach. Läuft nur mit `DVHUB_TEST_PG=host:port:passwort`.
#![allow(clippy::unwrap_used, clippy::expect_used)] // Testfälle

use async_trait::async_trait;
use dvhub_forecast::env::Env;
use dvhub_forecast::fog_guard::{DbFog, FogData, FogDay, FogGuard, PvnodeHour};
use dvhub_forecast::forecast::DbActuals;
use dvhub_forecast::forecast_store::ForecastStore;
use dvhub_forecast::sql::{DbError, DbResult, Rows, Sql, client_query};
use serde_json::{Value, json};
use std::sync::Arc;

struct ClientSql(tokio_postgres::Client);
#[async_trait]
impl Sql for ClientSql {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        client_query(&self.0, sql, params).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.0.batch_execute(sql).await.map_err(DbError::from)
    }
}

async fn connect(host: &str, port: u16, pw: &str, db: &str) -> tokio_postgres::Client {
    let cs = format!("host={host} port={port} user=postgres password={pw} dbname={db}");
    let (c, conn) = tokio_postgres::connect(&cs, tokio_postgres::NoTls).await.expect("connect");
    tokio::spawn(conn);
    c
}

const H: i64 = 3_600_000;
const Q: i64 = 900_000;
/// 2026-12-07 23:00 UTC = Mitternacht am 08.12. in Berlin.
const DAY0: i64 = 1_796_684_400_000;

fn iso(ms: i64) -> String {
    dvhub_forecast::js::iso(ms)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nebel_tabellen_gegen_echte_datenbank() {
    let Ok(pgv) = std::env::var("DVHUB_TEST_PG") else {
        eprintln!("PG-NEBEL: übersprungen (DVHUB_TEST_PG fehlt)");
        return;
    };
    let mut p = pgv.splitn(3, ':');
    let (host, port, pw) = (p.next().unwrap().to_string(), p.next().unwrap().parse::<u16>().unwrap(), p.next().unwrap().to_string());
    let admin = connect(&host, port, &pw, "postgres").await;
    admin.batch_execute("DROP DATABASE IF EXISTS p13_nebel WITH (FORCE)").await.unwrap();
    admin.batch_execute("CREATE DATABASE p13_nebel").await.unwrap();
    let pool: Arc<dyn Sql> = Arc::new(ClientSql(connect(&host, port, &pw, "p13_nebel").await));
    let cfg = json!({ "schedule": { "timezone": "Europe/Berlin" }, "forecast": { "location": { "latitude": 52.0, "longitude": 10.0 } } });
    let env = Env::fixed(cfg, DAY0 + H);
    let store = Arc::new(ForecastStore::new(env.clone()));

    // Stand 1.1.0 mit Daten, dann 1.1.1 darüber, zweimal; danach startet die alte Version (nur ihr Schema) wieder.
    store.ensure_schema(pool.clone()).await.unwrap();
    pool.batch(
        "CREATE TABLE IF NOT EXISTS energy_slots_15m (slot_start_utc TIMESTAMPTZ, slot_end_utc TIMESTAMPTZ, series_key TEXT, source_kind TEXT, quality TEXT, value_num DOUBLE PRECISION, unit TEXT, meta_json JSONB);
         CREATE TABLE IF NOT EXISTS timeseries_samples (ts_utc TIMESTAMPTZ, series_key TEXT, value_num DOUBLE PRECISION, resolution_seconds INTEGER)",
    )
    .await
    .unwrap();
    store.insert_weather(&json!({ "provider": "open_meteo", "ts_utc": iso(DAY0), "temperature_c": 3 })).await.unwrap();
    store.ensure_fog_schema().await.unwrap();
    store.ensure_fog_schema().await.unwrap();
    store.ensure_schema(pool.clone()).await.unwrap();
    assert_eq!(store.query("SELECT 1 AS x FROM weather_forecasts", &[]).await.unwrap().rows.len(), 1);

    let actuals = Arc::new(DbActuals {
        db: {
            let p = pool.clone();
            Arc::new(move || Some(p.clone()))
        },
        slots: Arc::new(|| None),
    });
    let db = Arc::new(DbFog { store: store.clone(), actuals });

    // Zeile je Tag: hin und zurück, auch leere Felder.
    let day = |d: &str, fog: bool| FogDay {
        day: d.into(),
        hours_open_meteo: Some(if fog { 7 } else { 0 }),
        source: Some("open_meteo".into()),
        fog,
        start_factor: fog.then_some(0.5),
        factor: fog.then_some(0.5),
        ..Default::default()
    };
    for d in [day("2026-12-07", true), day("2026-12-08", false), day("2026-10-01", true)] {
        db.save_day(&d).await.unwrap();
    }
    db.save_day(&FogDay { hours_pvnode: Some(4), ..day("2026-12-08", false) }).await.unwrap();
    let rows = db.load_days("2026-11-08").await.unwrap();
    assert_eq!(rows, vec![day("2026-12-07", true), FogDay { hours_pvnode: Some(4), ..day("2026-12-08", false) }]);

    // Schnappschuss vom 07.12.: gedämpft 500 W ausgeliefert, 1000 W roh. Eine Rohzeile von einem älteren Lauf zählt nicht.
    let mut snap = Vec::new();
    for i in 32..64 {
        let slot = iso(DAY0 - 24 * H + i * Q);
        let row = |layer: &str, w: i64, fd: &str| json!({ "forecast_date": fd, "target_date": slot[..10], "slot_utc": slot, "layer": layer, "power_w": w });
        snap.push(row("merged", 500, "2026-12-07"));
        snap.push(row("merged_raw", if i < 63 { 1000 } else { 9999 }, if i < 63 { "2026-12-07" } else { "2026-12-06" }));
    }
    store.insert_snapshot_batch(&snap).await.unwrap();
    for i in 32..64 {
        let t = DAY0 - 24 * H + i * Q;
        store
            .query(
                "INSERT INTO energy_slots_15m (slot_start_utc, slot_end_utc, series_key, source_kind, quality, value_num, unit)
                 VALUES ($1::text::timestamptz, $2::text::timestamptz, 'pv_total_w', 'local_live', 'derived', $3, 'kWh')",
                &[json!(iso(t)), json!(iso(t + Q)), json!(0.0625)],
            )
            .await
            .unwrap();
    }
    // Ein Stundenpreis unter null um 8 Uhr nimmt vier Viertelstunden heraus.
    store
        .query("INSERT INTO timeseries_samples VALUES ($1::text::timestamptz, 'price_ct_kwh', -1, 3600)", &[json!(iso(DAY0 - 16 * H))])
        .await
        .unwrap();
    let (from, to) = (iso(DAY0 - 24 * H), iso(DAY0));
    let raw = db.raw_forecast(&from, &to).await.unwrap();
    let sum: f64 = raw.iter().map(|r| r["power_w"].as_f64().unwrap()).sum();
    assert_eq!((raw.len(), sum), (32, 31.0 * 1000.0 + 500.0));
    assert_eq!(db.negative_slots(&from, &to).await.unwrap().len(), 4);
    assert_eq!(db.actuals(&from, &to).await.unwrap().len(), 32);

    // Ganzer Weg: auswerten, lernen, dämpfen.
    let fog = FogGuard::new(env, db.clone());
    fog.daily().await;
    let d = db.load_days("2026-12-07").await.unwrap()[0].clone();
    assert!((d.raw_kwh.unwrap() - 6.875).abs() < 1e-9 && (d.actual_kwh.unwrap() - 1.75).abs() < 1e-9, "{d:?}");
    fog.note_open_meteo((24..48).map(|i| (DAY0 + i * H, 45)).collect());
    let at = DAY0 + 36 * H;
    let out = fog.evaluate(&[json!({ "ts_utc": iso(at), "power_w": 1000 })]).await;
    let want = (1.5 + 1.75 / 6.875) / 4.0;
    assert!((out.factor(at) - want).abs() < 1e-9, "{} statt {want}", out.factor(at));
    let saved = db.load_days("2026-12-09").await.unwrap();
    assert_eq!((saved.len(), saved[0].hours_open_meteo, saved[0].fog), (1, Some(9), true));

    // pvnode-Wetter: zwei Stände je Stunde, Überschreiben, Aufräumen.
    let hour = |t: i64, c: i64| PvnodeHour { ts_ms: t, weather_code: Some(c), temperature_c: Some(1.5), ..Default::default() };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let old = now - 500 * 24 * H;
    db.save_pvnode_weather(&[(hour(now, 45), 1), (hour(now, 3), 0), (hour(old, 45), 0), (hour(now - 40 * 24 * H, 45), 0)]).await.unwrap();
    db.save_pvnode_weather(&[(hour(now, 48), 0)]).await.unwrap();
    db.save_pvnode_weather(&[]).await.unwrap();
    let count = |sql: &'static str| {
        let s = store.clone();
        async move { s.query(sql, &[]).await.unwrap().rows.len() }
    };
    assert_eq!(count("SELECT 1 AS x FROM pvnode_weather WHERE weather_code = 48 AND lead_days = 0").await, 1);
    assert_eq!(count("SELECT 1 AS x FROM pvnode_weather").await, 4);
    db.prune().await.unwrap();
    assert_eq!(count("SELECT 1 AS x FROM pvnode_weather").await, 3);
    let mut tight = ForecastStore::new(Env::fixed(json!({}), now));
    tight.free_disk_pct = Arc::new(|| Some(1.0));
    tight.ensure_schema(pool.clone()).await.unwrap();
    tight.run_smart_retention().await.unwrap();
    assert_eq!(count("SELECT 1 AS x FROM pvnode_weather").await, 2);
    eprintln!("PG-NEBEL: gegen {host} gelaufen, alle Schritte geprüft");
}

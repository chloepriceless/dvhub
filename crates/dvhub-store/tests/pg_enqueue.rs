//! Port `TelemetrySink::enqueue_rows` (Node `ctx.enqueueTelemetry` → `liveTelemetryBuffer.enqueue`)
//! durch den echten Dienst bis in die Tabelle `timeseries_samples`. Nur mit `DVHUB_TEST_PG=host:port:pw` (eigene
//! Wegwerf-Datenbank, nie pg-12), sonst übersprungen. Jeder Test legt eine eigene frische Datenbank an.

#![allow(clippy::unwrap_used)]

use dvhub_core::service::Service;
use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::service::{StoreRuntime, StoreService, open_db};
use dvhub_store::sql::Sql;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

fn pg_env() -> Option<(String, u16, String)> {
    let v = std::env::var("DVHUB_TEST_PG").ok()?;
    let mut p = v.splitn(3, ':');
    Some((p.next()?.to_string(), p.next()?.parse().ok()?, p.next()?.to_string()))
}

/// Frische Datenbank, Dienst gestartet und eingerichtet; `None` ohne `DVHUB_TEST_PG`.
async fn dienst(name: &str, write_batch_sec: Value) -> Option<(dvhub_core::Ctx, Arc<StoreService>, Arc<PgDb>)> {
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
    let cfg = json!({"telemetry": {
        "enabled": true,
        "writeBatchSec": write_batch_sec,
        "database": {"host": host, "port": port, "name": name, "user": "postgres", "password": pw, "pool": {"max": 3}}
    }});
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = cfg.clone();
    let dir = std::env::temp_dir().join(format!("dvhub-{name}"));
    let ctx = dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::SystemClock), dvhub_core::Paths::for_tests(&dir));
    let rt = StoreRuntime::new(open_db(&cfg));
    let db = rt.db.clone().unwrap();
    let svc = StoreService::new(rt.clone());
    svc.clone().start(ctx.clone()).await.unwrap();
    rt.wait_init(Duration::from_secs(60)).await;
    assert!(rt.store.get().is_some(), "Ablage nicht eingerichtet");
    Some((ctx, svc, db))
}

/// TeslaMate `historiseField` (Node `services/mqtt/teslamate.js`): Text-Feld mit Zahlencode und Meta.
fn tesla_zeilen() -> Vec<Value> {
    vec![
        json!({"seriesKey": "tesla_charging_state", "scope": "live", "source": "teslamate", "quality": "raw",
               "ts": "2026-12-08T20:00:00.000Z", "resolutionSeconds": 1, "value": 2, "valueText": "Charging",
               "unit": null, "meta": {"field": "chargingState"}}),
        json!({"seriesKey": "tesla_plugged_in", "scope": "live", "source": "teslamate", "quality": "raw",
               "ts": "2026-12-08T20:00:01.000Z", "resolutionSeconds": 1, "value": 1, "valueText": "true",
               "unit": null, "meta": {"field": "pluggedIn"}}),
    ]
}

async fn zeilen(db: &dyn Sql) -> Value {
    let t = db
        .query(
            "SELECT series_key, scope, source, quality, to_char(ts_utc AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS') AS ts,
                    resolution_seconds, value_num, value_text, meta_json
               FROM timeseries_samples WHERE source = 'teslamate' ORDER BY ts_utc",
            &[],
        )
        .await
        .unwrap();
    // `meta_json` ist Text aus `jsonb` (Postgres setzt Leerzeichen nach `:`): als JSON vergleichen.
    Value::Array(
        t.rows
            .into_iter()
            .map(|mut r| {
                let m = r.get("meta_json").and_then(Value::as_str).and_then(|s| serde_json::from_str::<Value>(s).ok());
                r.insert("meta_json".into(), m.unwrap_or(Value::Null));
                Value::Object(r)
            })
            .collect(),
    )
}

fn erwartet() -> Value {
    json!([
        {"series_key": "tesla_charging_state", "scope": "live", "source": "teslamate", "quality": "raw",
         "ts": "2026-12-08T20:00:00", "resolution_seconds": 1, "value_num": 2.0, "value_text": "Charging",
         "meta_json": {"field": "chargingState"}},
        {"series_key": "tesla_plugged_in", "scope": "live", "source": "teslamate", "quality": "raw",
         "ts": "2026-12-08T20:00:01", "resolution_seconds": 1, "value_num": 1.0, "value_text": "true",
         "meta_json": {"field": "pluggedIn"}}
    ])
}

/// Mit Sammeln (Vorgabe 300 s): die Zeilen bleiben im RAM und kommen mit dem nächsten Paket (hier: Leeren beim
/// Beenden) in die Tabelle – kein eigener Commit je Nachricht.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zeilen_kommen_mit_dem_paket_in_die_tabelle() {
    let Some((ctx, svc, db)) = dienst("p11_enqueue_paket", Value::Null).await else {
        eprintln!("DVHUB_TEST_PG fehlt – übersprungen");
        return;
    };
    ctx.ports.telemetry_sink.get().enqueue_rows(tesla_zeilen());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(zeilen(db.as_ref()).await, json!([]), "vor dem Paket nichts geschrieben");
    svc.stop().await;
    assert_eq!(zeilen(db.as_ref()).await, erwartet());
}

/// `telemetry.writeBatchSec = 0`: sofort (Node `run(rows)`). Zeile ohne lesbares `ts` fällt weg.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ohne_sammeln_sofort() {
    let Some((ctx, svc, db)) = dienst("p11_enqueue_sofort", json!(0)).await else {
        eprintln!("DVHUB_TEST_PG fehlt – übersprungen");
        return;
    };
    let mut rows = tesla_zeilen();
    rows.push(json!({"seriesKey": "tesla_kaputt", "source": "teslamate", "ts": "kein Datum", "value": 1}));
    ctx.ports.telemetry_sink.get().enqueue_rows(rows);
    let mut got = Value::Null;
    for _ in 0..50 {
        got = zeilen(db.as_ref()).await;
        if got.as_array().is_some_and(|a| a.len() >= 2) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(got, erwartet());
    svc.stop().await;
}

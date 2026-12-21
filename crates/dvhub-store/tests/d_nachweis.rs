//! D-Nachweis (Auftrag `dvhub-store`): dieselbe Schreibfolge wie Node in eine frische Datenbank. Nur mit
//! `DVHUB_D_PG=host:port:pw`, `DVHUB_D_DB=<name>` und optional `DVHUB_D_SEQ=<datei>` (Schreibfolge als JSON,
//! `{ops: [...]}` in Node-Form); ohne `DVHUB_D_SEQ` nur Schema + Migrationen. Vergleich der Dumps macht das Skript
//! außerhalb (siehe `.planning/pakete/P11.md`).

#![allow(clippy::unwrap_used)]

use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::live_minutes::NoPackCodec;
use dvhub_store::rows::SampleRow;
use dvhub_store::sql::ts_ms;
use dvhub_store::telemetry_store_pg::{ControlEventRow, Store, ensure_pg_schema, run_pending_migrations};
use serde_json::Value;
use std::sync::Arc;

fn ev(v: &Value) -> ControlEventRow {
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    ControlEventRow {
        event_type: s("eventType").unwrap_or_default(),
        target: s("target"),
        value_num: v.get("valueNum").and_then(Value::as_f64),
        value_text: s("valueText"),
        reason: s("reason"),
        source: s("source"),
        ts_ms: ts_ms(v.get("ts")).unwrap_or_default(),
        meta: v.get("meta").filter(|m| !m.is_null()).cloned(),
        actor_ip: s("actor_ip"),
        actor_ua: s("actor_ua"),
        actor_session: s("actor_session"),
    }
}

#[tokio::test]
async fn schreibfolge_wie_node() {
    let (Ok(pgv), Ok(name)) = (std::env::var("DVHUB_D_PG"), std::env::var("DVHUB_D_DB")) else {
        eprintln!("DVHUB_D_PG/DVHUB_D_DB fehlen – übersprungen");
        return;
    };
    let mut p = pgv.splitn(3, ':');
    let (host, port, pw) = (
        p.next().unwrap_or_default().to_string(),
        p.next().and_then(|x| x.parse().ok()).unwrap_or(5432),
        p.next().unwrap_or_default().to_string(),
    );
    let db =
        PgDb::new(DbConfig { host, port, name, user: "postgres".into(), password: pw, ssl: false, pool_max: Some(3) }, 3).expect("pool");
    ensure_pg_schema(db.as_ref()).await.expect("schema");
    let m = run_pending_migrations(db.as_ref(), true).await.expect("migrations");
    eprintln!("migrations {m}");
    let Ok(seq) = std::env::var("DVHUB_D_SEQ") else { return };
    let j: Value = serde_json::from_str(&std::fs::read_to_string(seq).expect("folge")).expect("json");
    let now: Arc<dyn Fn() -> i64 + Send + Sync> =
        Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0));
    let store = Store::new(db.clone(), Arc::new(NoPackCodec), true, now, 45.0);
    assert!(store.refresh_live_tables(true).await);
    let rows = |v: &Value| v.as_array().map(|a| a.iter().filter_map(SampleRow::from_json).collect::<Vec<_>>()).unwrap_or_default();
    for o in j["ops"].as_array().expect("ops") {
        let r = match o["op"].as_str().unwrap_or_default() {
            "writeSamples" => store.write_raw_samples(&rows(&o["rows"])).await.map(|_| "null".to_string()),
            "writeLiveBatch" => store
                .write_live_batch(o["batchId"].as_str().unwrap_or_default(), &rows(&o["rows"]), None)
                .await
                .map(|r| format!("{{\"written\":{},\"minutes\":{},\"packRows\":{}}}", r.written, r.minutes, r.pack_rows)),
            "writeControlEvents" => {
                store.write_control_events(&o["events"].as_array().unwrap().iter().map(ev).collect::<Vec<_>>()).await.map(|_| "null".into())
            }
            "writeControlEvent" => store.write_control_event(&ev(&o["event"])).await.map(|_| "null".into()),
            "writeScheduleSnapshot" => {
                let s = &o["snapshot"];
                store
                    .write_schedule_snapshot(
                        ts_ms(s.get("ts")).unwrap_or_default(),
                        &s["rules"],
                        s["defaultGridSetpointW"].as_f64(),
                        s["defaultChargeCurrentA"].as_f64(),
                        s["source"].as_str(),
                    )
                    .await
                    .map(|_| "null".into())
            }
            "writeOptimizerRun" => store.write_optimizer_run(&o["run"]).await.map(|id| id.to_string()),
            "writeImportJob" => store.write_import_job(&o["job"]).await.map(|id| id.to_string()),
            x => panic!("unbekannt {x}"),
        };
        eprintln!("{} {}", o["op"].as_str().unwrap_or_default(), r.expect("op"));
    }
    db.close();
}

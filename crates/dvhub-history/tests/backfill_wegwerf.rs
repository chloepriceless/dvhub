//! Nachträge aus Rohwerten gegen eine eigene Wegwerf-Datenbank (`DVHUB_P12_WEGWERF`): die Fälle des Node-Tests
//! `test/history-coverage-backfill.test.js` (SQL gegen echtes PostgreSQL, Erwartungen dort von Hand nachgerechnet,
//! `meta_json` als jsonb und als text) über den Auftrag [`CoverageBackfill`] samt typisierten Parametern und
//! `rowCount`, dazu ein End-zu-End-Lauf des AC-PV-Nachtrags ([`PvAcBackfill`]).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_history::backfill_coverage::CoverageBackfill;
use dvhub_history::backfill_pv_ac::PvAcBackfill;
use dvhub_history::pg::{PortDb, Sql};
use dvhub_store::db_client::{DbConfig, PgDb};
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

async fn port(name: &str) -> PortDb {
    let spec = std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt");
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    assert!(o.get("host").and_then(Value::as_str).is_some_and(|h| h.contains("wegwerf")), "nur gegen den Wegwerf-Server");
    let admin = PgDb::new(DbConfig::from_json(&Value::Object(o.clone())), 1).unwrap();
    admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {name}")).await.unwrap();
    admin.close();
    o.insert("name".into(), json!(name));
    PortDb(PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap())
}

async fn tables(p: &PortDb, meta_type: &str) {
    p.batch(&format!(
        "CREATE TABLE timeseries_samples (id bigserial, series_key text, scope text, source text, ts_utc timestamptz,
           resolution_seconds integer, value_num double precision, meta_json {meta_type});
         CREATE TABLE energy_slots_15m (id bigserial PRIMARY KEY, slot_start_utc timestamptz, series_key text, source_kind text,
           quality text, value_num double precision, unit text, meta_json {meta_type},
           created_at timestamptz DEFAULT now(), updated_at timestamptz DEFAULT now() - interval '30 days',
           UNIQUE (slot_start_utc, series_key, source_kind));"
    ))
    .await
    .unwrap();
}

fn at(hm: &str) -> String {
    format!("2026-11-01T{hm}:00.000Z")
}

/// `seedRaw`: Proben von `start` bis `end` (ausschließlich) im Takt `step_s`, je Reihe eine; `stale_every` kennzeichnet
/// jede n-te Probe (Zählung über alle Schritte, auch übersprungene), `skip` lässt ein Fenster aus.
#[allow(clippy::too_many_arguments)]
async fn seed_raw(
    p: &PortDb,
    meta_type: &str,
    (start, end): (&str, &str),
    step_s: f64,
    res: i32,
    (scope, source): (&str, &str),
    series: &[&str],
    stale_every: i64,
    skip: Option<(&str, &str)>,
) {
    let keys = series.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(",");
    let skip_sql = skip.map_or(String::new(), |(a, b)| format!("WHERE NOT (ts >= '{a}'::timestamptz AND ts < '{b}'::timestamptz)"));
    let stale = if stale_every > 0 { format!("(g.i % {stale_every} = 0)") } else { "false".into() };
    p.batch(&format!(
        "INSERT INTO timeseries_samples (series_key, scope, source, ts_utc, resolution_seconds, value_num, meta_json)
         SELECT k, '{scope}', '{source}', g.ts, {res}, 1000, CASE WHEN {stale} THEN '{{\"stale\":true}}'::text::{meta_type} ELSE NULL END
         FROM (SELECT ts, row_number() OVER (ORDER BY ts) - 1 AS i
               FROM generate_series('{start}'::timestamptz, '{end}'::timestamptz - interval '1 microsecond', interval '{step_s} seconds') ts) g
         CROSS JOIN unnest(ARRAY[{keys}]) k
         {}",
        skip_sql.replace("WHERE NOT (ts", "WHERE NOT (g.ts").replace("AND ts <", "AND g.ts <")
    ))
    .await
    .unwrap();
}

async fn insert_slot(p: &PortDb, slot: &str, local: &[(&str, f64)], vrm: &[(&str, f64)]) {
    for (series, v) in local {
        p.batch(&format!("INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, meta_json) VALUES ('{slot}', '{series}', 'local_live', 'raw_derived', {v}, NULL)")).await.unwrap();
    }
    for (series, v) in vrm {
        p.batch(&format!("INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, meta_json) VALUES ('{slot}', '{series}', 'vrm_import', 'backfilled', {v}, NULL)")).await.unwrap();
    }
}

async fn meta(p: &PortDb, slot: &str, series: &str, kind: &str) -> Value {
    let r = p
        .query(
            "SELECT meta_json::text AS m FROM energy_slots_15m WHERE slot_start_utc = $1::timestamptz AND series_key = $2 AND source_kind = $3",
            &[json!(slot), json!(series), json!(kind)],
        )
        .await
        .unwrap();
    r.rows.first().and_then(|r| r.get("m")).and_then(Value::as_str).map_or(Value::Null, |s| serde_json::from_str(s).unwrap())
}

/// Auftrag so lange laufen lassen, bis er `{done: true}` meldet; die Uhr springt je Lauf über die Pause.
async fn run_coverage(p: &PortDb) -> (Vec<Value>, Vec<String>) {
    let job = CoverageBackfill::default();
    let t = Arc::new(AtomicI64::new(1_800_000_000_000));
    let t2 = t.clone();
    let now = move || t2.load(Ordering::SeqCst);
    let logs: Mutex<Vec<Value>> = Mutex::default();
    let log = |e: &str, d: Value| logs.lock().unwrap().push(json!({ "e": e, "d": d }));
    let changed: Mutex<Vec<String>> = Mutex::default();
    let on_day = |f: &str| changed.lock().unwrap().push(f.to_string());
    let mut results = Vec::new();
    for _ in 0..6 {
        let r = job.run_once(Some(p), &now, &log, &on_day).await;
        let done = r.get("done").is_some();
        results.push(r);
        t.fetch_add(3_600_000, Ordering::SeqCst);
        if done {
            break;
        }
    }
    assert!(job.is_done());
    let c = changed.lock().unwrap().clone();
    (results, c)
}

async fn coverage_case(meta_type: &str) {
    let p = port(&format!("p12_backfill_cov_{meta_type}")).await;
    tables(&p, meta_type).await;
    let [a, b, c, d, e, f, g, h, i, j, k] =
        ["00:00", "00:15", "00:30", "00:45", "01:00", "01:15", "01:30", "01:45", "02:00", "02:15", "02:30"].map(at);
    let ok_local = [("grid_import_w", 0.5), ("load_power_w", 0.72), ("battery_discharge_w", 0.25)];
    let ok_vrm = [("grid_import_w", 0.5), ("load_power_w", 0.72), ("battery_discharge_w", 0.2)];
    for slot in [&a, &b, &d, &e, &g] {
        insert_slot(&p, slot, &ok_local, &ok_vrm).await;
    }
    insert_slot(&p, &c, &[("grid_import_w", 1.0), ("load_power_w", 1.22), ("battery_discharge_w", 0.25)], &ok_vrm).await;
    insert_slot(&p, &f, &[("battery_discharge_w", 0.25)], &[("battery_discharge_w", 0.2)]).await;
    insert_slot(&p, &h, &ok_local, &[]).await;
    insert_slot(
        &p,
        &i,
        &[("grid_import_w", 0.0), ("load_power_w", 0.2), ("battery_discharge_w", 0.75)],
        &[("grid_import_w", 0.0), ("load_power_w", 0.2), ("battery_discharge_w", 0.2)],
    )
    .await;
    insert_slot(
        &p,
        &j,
        &[
            ("grid_import_w", 0.5),
            ("load_power_w", 0.32),
            ("battery_discharge_w", 0.25),
            ("second_battery_charge_w", 0.4),
            ("second_battery_discharge_w", 0.0),
        ],
        &ok_vrm,
    )
    .await;
    let l = at("02:45");
    insert_slot(
        &p,
        &l,
        &[
            ("grid_import_w", 0.75),
            ("load_power_w", 1.04),
            ("battery_discharge_w", 0.28),
            ("second_battery_charge_w", 0.16),
            ("second_battery_discharge_w", 0.14),
        ],
        &[("grid_import_w", 0.75), ("load_power_w", 1.0)],
    )
    .await;
    insert_slot(
        &p,
        &k,
        &[("pv_total_w", 2.5), ("grid_import_w", 0.0), ("grid_export_w", 1.4), ("load_power_w", 1.0), ("battery_discharge_w", 0.0)],
        &[("pv_total_w", 2.5), ("grid_export_w", 1.4), ("load_power_w", 1.0)],
    )
    .await;
    p.batch(&format!("UPDATE energy_slots_15m SET meta_json = '{{\"coverageS\":777,\"samples\":3,\"maxResS\":5}}'::text::{meta_type} WHERE slot_start_utc = '{e}' AND source_kind = 'local_live'")).await.unwrap();
    let series = ["battery_discharge_w", "grid_import_w", "load_power_w"];
    let live = ("live", "local_poll");
    seed_raw(
        &p,
        meta_type,
        ("2026-10-31T23:58:00.000Z", &d),
        5.0,
        5,
        live,
        &series,
        0,
        Some(("2026-11-01T00:20:00.000Z", "2026-11-01T00:25:00.000Z")),
    )
    .await;
    seed_raw(&p, meta_type, (&d, &e), 5.3, 5, live, &series, 0, None).await;
    seed_raw(&p, meta_type, (&e, &g), 5.0, 5, live, &series, 10, None).await;
    seed_raw(
        &p,
        meta_type,
        (&g, "2026-11-01T03:00:00.000Z"),
        5.0,
        5,
        live,
        &series,
        0,
        Some(("2026-11-01T01:37:00.000Z", "2026-11-01T01:38:00.000Z")),
    )
    .await;
    p.batch(&format!("INSERT INTO timeseries_samples (series_key, scope, source, ts_utc, resolution_seconds, value_num) SELECT 'load_measured_w', 'live', 'local_poll', '{l}'::timestamptz + i * interval '5 seconds', 5, 4000 FROM generate_series(0, 179) i")).await.unwrap();
    seed_raw(&p, meta_type, (&a, &b), 300.0, 300, ("history", "vrm_import"), &series, 0, None).await;
    p.batch("INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, meta_json) VALUES ('2026-11-02T00:00:00Z', 'battery_discharge_w', 'local_live', 'raw_derived', 0.01, NULL)").await.unwrap();

    let (results, changed) = run_coverage(&p).await;
    // Erst der Folgetag (neueste zuerst; dort eine Zeile ohne Rohwerte), dann der 01.11.: A, B, C, D, G, H, I je 3 Reihen,
    // F 1, J 5, K 5, L 5; nicht E, nicht VRM → 37 (Node-Test).
    assert_eq!(results[0], json!({ "day": "2026-11-02", "updated": 1, "remaining": 1 }), "{results:?}");
    assert_eq!(results[1], json!({ "day": "2026-11-01", "updated": 37, "remaining": 0 }), "{results:?}");
    assert_eq!(results[2], json!({ "done": true }));
    assert_eq!(changed, vec!["2026-11-02T00:00:00.000Z".to_string(), "2026-11-01T00:00:00.000Z".to_string()]);
    let m = |slot: &String| {
        let slot = slot.clone();
        let p = &p;
        async move { meta(p, &slot, "battery_discharge_w", "local_live").await }
    };
    assert_eq!(m(&a).await, json!({ "coverageS": 900, "samples": 180, "maxResS": 5, "coverageBackfill": "raw" }));
    assert_eq!(
        meta(&p, &a, "load_power_w", "local_live").await,
        json!({ "coverageS": 900, "samples": 180, "maxResS": 5, "coverageBackfill": "raw" })
    );
    assert_eq!(m(&b).await, json!({ "coverageS": 600, "samples": 120, "maxResS": 305, "coverageBackfill": "raw" }));
    assert_eq!(m(&c).await, json!({ "coverageBackfill": "vrm-mismatch" }));
    let dm = m(&d).await;
    assert_eq!(dm["coverageBackfill"], json!("raw"));
    assert!((dm["coverageS"].as_f64().unwrap() - 900.0).abs() < 5.31, "{dm}");
    assert_eq!(dm["samples"], json!(170));
    assert_eq!(m(&e).await, json!({ "coverageS": 777, "samples": 3, "maxResS": 5 }));
    assert_eq!(m(&f).await, json!({ "coverageBackfill": "unverified" }));
    assert_eq!(m(&g).await, json!({ "coverageS": 840, "samples": 168, "maxResS": 65, "coverageBackfill": "raw" }));
    assert_eq!(m(&h).await, json!({ "coverageBackfill": "unverified" }));
    assert_eq!(m(&i).await, json!({ "coverageBackfill": "vrm-mismatch" }));
    for slot in [&j, &k, &l] {
        let v = if *slot == k { meta(&p, slot, "pv_total_w", "local_live").await } else { m(slot).await };
        assert_eq!(v["coverageBackfill"], json!("raw"), "{slot}");
    }
    assert_eq!(meta(&p, &a, "battery_discharge_w", "vrm_import").await, Value::Null);
    let r = p.query("SELECT count(*)::int AS n FROM energy_slots_15m WHERE updated_at > now() - interval '5 minutes'", &[]).await.unwrap();
    assert_eq!(r.rows[0]["n"], json!(38), "updated_at neu bei allen 38 geänderten Zeilen");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abdeckung_meta_jsonb() {
    coverage_case("jsonb").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abdeckung_meta_text() {
    coverage_case("text").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac_pv_nachtrag_ende_zu_ende() {
    let p = port("p12_backfill_pvac").await;
    tables(&p, "jsonb").await;
    let live = ("live", "local_poll");
    // Zwei Reihen alle 5 s über eine Viertelstunde: PV gesamt 3000 W, DC 2000 W → 0,75 kWh gesamt, 0,25 kWh AC.
    p.batch("INSERT INTO timeseries_samples (series_key, scope, source, ts_utc, resolution_seconds, value_num)
             SELECT k.key, 'live', 'local_poll', ts, 5, k.w
             FROM generate_series('2026-10-30T00:00:00Z'::timestamptz, '2026-10-30T00:15:00Z'::timestamptz - interval '1 microsecond', interval '5 seconds') ts
             CROSS JOIN (VALUES ('pv_total_w', 3000), ('pv_dc_w', 2000)) k(key, w)").await.unwrap();
    let _ = live;
    let meta_ok = r#"'{"coverageS":900,"samples":180,"maxResS":5,"coverageBackfill":"raw"}'::jsonb"#;
    // 00:00 – Rohwerte passen; 00:15 – gespeicherter Wert ohne Rohwerte (Platz-Wache hat sie gelöscht) → bleibt offen.
    for (slot, v) in [("2026-10-30T00:00:00Z", 0.75), ("2026-10-30T00:15:00Z", 0.75)] {
        p.batch(&format!("INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json) VALUES ('{slot}', 'pv_total_w', 'local_live', 'raw_derived', {v}, 'kWh', {meta_ok})")).await.unwrap();
    }
    // Ein Tag, an dem die Abdeckung noch nicht durch ist (kein Vermerk) → nicht abgeschlossen, nicht offen.
    p.batch("INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json) VALUES ('2026-10-31T00:00:00Z', 'pv_total_w', 'local_live', 'raw_derived', 0.5, 'kWh', NULL)").await.unwrap();
    let job = PvAcBackfill::default();
    let t = Arc::new(AtomicI64::new(1_793_836_800_000)); // 2026-11-05T00:00:00Z
    let t2 = t.clone();
    let now = move || t2.load(Ordering::SeqCst);
    let logs: Mutex<Vec<Value>> = Mutex::default();
    let log = |e: &str, d: Value| logs.lock().unwrap().push(json!({ "e": e, "d": d }));
    let changed: Mutex<Vec<String>> = Mutex::default();
    let on_day = |f: &str| changed.lock().unwrap().push(f.to_string());
    let up = || true;
    let r1 = job.run_once(Some(&p), &now, &log, &on_day, &up).await;
    assert_eq!(r1, json!({ "day": "2026-10-30", "inserted": 1, "remaining": 0 }), "{r1}");
    assert_eq!(*changed.lock().unwrap(), vec!["2026-10-30T00:00:00.000Z".to_string()]);
    let row = p.query("SELECT slot_start_utc::text AS s, value_num, quality, unit, meta_json::text AS m FROM energy_slots_15m WHERE series_key = 'pv_ac_w'", &[]).await.unwrap();
    assert_eq!(row.rows.len(), 1);
    assert!((row.rows[0]["value_num"].as_f64().unwrap() - 0.25).abs() < 1e-9, "{:?}", row.rows[0]);
    assert_eq!(row.rows[0]["quality"], json!("raw_derived"));
    assert_eq!(row.rows[0]["unit"], json!("kWh"));
    assert_eq!(serde_json::from_str::<Value>(row.rows[0]["m"].as_str().unwrap()).unwrap()["coverageBackfill"], json!("raw"));
    // Zweiter Lauf: Tag gilt als bearbeitet (Slot 00:15 bleibt ohne Rohwerte offen, wird nicht wiederholt) → fertig.
    t.fetch_add(3_600_000, Ordering::SeqCst);
    let r2 = job.run_once(Some(&p), &now, &log, &on_day, &up).await;
    assert_eq!(r2, json!({ "done": true }), "{r2}");
    assert!(job.is_done());
    // Idempotent: ein frischer Auftrag legt nichts doppelt an (ON CONFLICT DO NOTHING).
    let job2 = PvAcBackfill::default();
    let r3 = job2.run_once(Some(&p), &now, &log, &on_day, &up).await;
    assert_eq!(r3, json!({ "day": "2026-10-30", "inserted": 0, "remaining": 0 }), "{r3}");
}

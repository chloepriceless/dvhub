//! Wechselrichter-/Speicher-Tagesjob und Kurve gegen Node (`services/inverter-efficiency/*` @84694cce): Aufnahme
//! `data/wirkungsgrad-node.json.gz` (`fixtures/wirkungsgrad-node.mjs`, nur erfundene Werte). Verglichen werden je
//! Szenario alle Abfragen (SQL-Text und Parameter), Ergebnisse und Protokolleinträge; bei der Kurve zusätzlich die
//! gespeicherte Datei; dazu 927 Aufrufe der reinen Funktionen.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_core::http::json_text;
use dvhub_history::efficiency_calibrator::{CURVE_FILE, InverterCurveCalibrator};
use dvhub_history::efficiency_curve::{curve_window, eta_at, fit_inverter_curve};
use dvhub_history::efficiency_daily::{InverterEfficiencyDaily, bucket_bounds_w, bucket_of_bin, local_date_string};
use dvhub_history::efficiency_storage::StorageEfficiencyDaily;
use dvhub_history::pg::{DbError, DbResult, Rows, Sql};
use serde_json::{Value, json};
use std::io::Read;
use std::sync::Mutex;

fn load() -> Value {
    let gz = include_bytes!("data/wirkungsgrad-node.json.gz");
    let mut s = String::new();
    flate2::read::GzDecoder::new(&gz[..]).read_to_string(&mut s).unwrap();
    serde_json::from_str(&s).unwrap()
}

/// Attrappen-Datenbank nach Drehbuch (wie `db.query` im Node-Harness).
struct Scripted {
    script: Vec<Value>,
    used: Mutex<Vec<u64>>,
    calls: Mutex<Vec<Value>>,
}

impl Scripted {
    fn new(script: &Value) -> Self {
        let script = script.as_array().cloned().unwrap_or_default();
        Self { used: Mutex::new(vec![0; script.len()]), script, calls: Mutex::new(Vec::new()) }
    }
}

#[async_trait]
impl Sql for Scripted {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        self.calls.lock().unwrap().push(json!({ "sql": sql, "params": params }));
        let mut used = self.used.lock().unwrap();
        let hit = self.script.iter().enumerate().position(|(k, e)| {
            sql.contains(e["match"].as_str().unwrap()) && e.get("times").and_then(Value::as_u64).is_none_or(|t| used[k] < t)
        });
        let Some(i) = hit else { return Ok(Rows::default()) };
        used[i] += 1;
        let e = &self.script[i];
        if let Some(err) = e.get("error") {
            return Err(DbError::with_code(err["code"].as_str().unwrap(), err["message"].as_str().unwrap()));
        }
        let rows = e["rows"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|r| match r.get("hex").and_then(Value::as_str) {
                Some(h) => json!({ "data": { "$bytes": h } }).as_object().cloned().unwrap(),
                None => r.as_object().cloned().unwrap_or_default(),
            })
            .collect();
        Ok(Rows { rows, row_count: 0 })
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Ok(())
    }
}

fn ms(iso: &Value) -> i64 {
    dvhub_history::jsv::parse_ms(iso.as_str().unwrap()).unwrap()
}

fn same(what: &str, node: &Value, rust: &Value) {
    let (a, b) = (json_text(node), json_text(rust));
    assert!(a == b, "{what}\nNode: {}\nRust: {}", &a[..a.len().min(1500)], &b[..b.len().min(1500)]);
}

#[tokio::test]
async fn tagesjobs_wie_node() {
    let v = load();
    let mut n = 0;
    for s in v["scenarios"].as_array().unwrap() {
        let name = s["name"].as_str().unwrap();
        let db = Scripted::new(&s["script"]);
        let logs = Mutex::new(Vec::<Value>::new());
        let log = |e: &str, d: Value| logs.lock().unwrap().push(json!({ "event": e, "data": d }));
        let ready = s["ready"].as_bool().unwrap();
        let (daily, storage) = (InverterEfficiencyDaily::default(), StorageEfficiencyDaily::default());
        let mut results = Vec::new();
        for _ in 0..s["runs"].as_u64().unwrap() {
            let r = if s["kind"] == "daily" {
                daily.run_once(Some(&db), &s["cfg"], ms(&s["now"]), ready, &log).await
            } else {
                let mut r = storage.run_once(Some(&db), &s["cfg"], ms(&s["now"]), ready, &log).await;
                r["backfillDone"] = json!(storage.is_backfill_done());
                r
            };
            results.push(r);
        }
        // Abweichung A-P12-LIVE: den Beginn der Minutenwerte fragt 1.1 vorab ab und setzt ihn fest ein (im Drehbuch: keiner).
        let mut calls = db.calls.lock().unwrap().clone();
        calls.retain(|c| c["sql"] != dvhub_sql::live_packs::LIVE_EDGES_SQL);
        // Ebenso die zusätzlichen festen Tagesgrenzen (`with_day_bounds`).
        for c in &mut calls {
            let sql = c["sql"].as_str().unwrap_or_default().to_string();
            if let Some((a, rest)) = sql.split_once(" FROM timeseries_samples WHERE ts_utc >= '2")
                && let Some((_, b)) = rest.split_once('\n')
            {
                c["sql"] = json!(format!("{a} FROM timeseries_samples\n{b}"));
            }
        }
        let bound = dvhub_sql::live_packs::live_minute_bound_sql("MIN", Some("battery_power_w"), true);
        let mut node_calls = s["calls"].as_array().unwrap().clone();
        for c in &mut node_calls {
            c["sql"] = json!(c["sql"].as_str().unwrap().replace(&bound, "NULL::timestamptz"));
        }
        assert_eq!(calls.len(), node_calls.len(), "{name}: Zahl der Abfragen");
        for (i, (a, b)) in node_calls.iter().zip(&calls).enumerate() {
            assert!(a["sql"] == b["sql"], "{name}: SQL {i}\nNode: {}\nRust: {}", a["sql"], b["sql"]);
            same(&format!("{name}: Parameter {i}"), &a["params"], &b["params"]);
        }
        same(&format!("{name}: Ergebnisse"), &s["results"], &json!(results));
        same(&format!("{name}: Protokoll"), &s["logs"], &json!(*logs.lock().unwrap()));
        n += 1;
    }
    assert_eq!(n, 6);
}

#[tokio::test]
async fn kurve_wie_node() {
    let v = load();
    for s in v["calib"].as_array().unwrap() {
        let name = s["name"].as_str().unwrap();
        let dir = std::env::temp_dir().join(format!("p12-kurve-{}-{name}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = s["file"].as_bool().unwrap().then(|| dir.join(CURVE_FILE));
        let c = InverterCurveCalibrator::new(file.clone());
        let logs = Mutex::new(Vec::<Value>::new());
        let log = |e: &str, d: Value| logs.lock().unwrap().push(json!({ "event": e, "data": d }));
        let mut calls = Vec::new();
        let (mut results, mut files, mut changes) = (Vec::new(), Vec::new(), 0);
        for rows in s["refreshes"].as_array().unwrap() {
            let db = Scripted::new(&json!([{ "match": "inverter_efficiency_bins_daily", "rows": rows }]));
            let (changed, curve) = c.refresh((!rows.is_null()).then_some(&db as &dyn Sql), &s["cfg"], ms(&s["now"]), &log).await.unwrap();
            calls.extend(db.calls.lock().unwrap().clone());
            if curve.get("skipped").is_some() {
                results.push(curve);
            } else {
                changes += usize::from(changed);
                results.push(json!({ "changed": changed, "curve": curve }));
            }
            files.push(file.as_ref().map_or(Value::Null, |f| json!(std::fs::read_to_string(f).unwrap())));
        }
        same(&format!("{name}: Abfragen"), &s["calls"], &json!(calls));
        same(&format!("{name}: Ergebnisse"), &s["results"], &json!(results));
        same(&format!("{name}: Dateien"), &s["files"], &json!(files));
        same(&format!("{name}: Protokoll"), &s["logs"], &json!(*logs.lock().unwrap()));
        assert_eq!(s["changes"], json!(changes), "{name}: onChange");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn reine_funktionen_wie_node() {
    let v = load();
    let mut n = 0;
    for f in v["fns"].as_array().unwrap() {
        let a = f["args"].as_array().unwrap();
        let got = match f["fn"].as_str().unwrap() {
            "curveWindow" => curve_window(a[0].as_str().unwrap()).map_or(Value::Null, |(from, to)| json!({ "from": from, "to": to })),
            "fitInverterCurve" => {
                let rows: Vec<_> = a[0].as_array().unwrap().iter().map(|r| r.as_object().cloned().unwrap()).collect();
                let w = a[2].as_object().map(|w| (w["from"].as_str().unwrap(), w["to"].as_str().unwrap()));
                fit_inverter_curve(&rows, &a[1], w)
            }
            "etaAt" => {
                let pts: Vec<(f64, f64)> =
                    a[0].as_array().unwrap().iter().map(|p| (p[0].as_f64().unwrap(), p[1].as_f64().unwrap())).collect();
                eta_at(&pts, a[1].as_f64().unwrap()).map_or(Value::Null, |x| json!(x))
            }
            "bucketBoundsW" => bucket_bounds_w(Some(&a[0])),
            "bucketOfBin" => {
                let b = a[0].as_i64().unwrap();
                usize::try_from(b).ok().and_then(bucket_of_bin).map_or(Value::Null, |s| json!(s))
            }
            "localDateString" => json!(local_date_string(a[0].as_i64().unwrap(), a[1].as_str().unwrap())),
            other => panic!("unbekannt {other}"),
        };
        same(&format!("{} {}", f["fn"], json_text(&f["args"]).chars().take(200).collect::<String>()), &f["result"], &got);
        n += 1;
    }
    assert_eq!(n, 927);
}

/// Leitet SELECTs an die echte Datenbank weiter und zeichnet INSERTs nur auf (schreibt nichts).
struct NurLesen<'a> {
    db: &'a dyn Sql,
    rec: Mutex<Vec<Value>>,
}

#[async_trait]
impl Sql for NurLesen<'_> {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        if sql.trim_start().starts_with("INSERT") {
            self.rec.lock().unwrap().push(json!(params));
            return Ok(Rows::default());
        }
        self.db.query(sql, params).await
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Err(DbError::msg("nur lesen"))
    }
}

/// Wie `fixtures/wirkungsgrad-db-node.mjs` an der DB-Kopie: je Tag Anzahl/Prüfsumme der Upsert-Werte und Zeit, die
/// Kurve zu drei Zeitpunkten (ohne `computedAt`). Läuft nur mit `DVHUB_P12_PG`, schreibt nichts.
#[tokio::test]
#[ignore = "braucht DVHUB_P12_PG (echte Datenbank)"]
async fn wirkungsgrad_wie_node_an_echter_db() {
    use sha2::Digest;
    let Ok(spec) = std::env::var("DVHUB_P12_PG") else { return };
    let mut o = serde_json::Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    let pg = dvhub_store::db_client::PgDb::new(dvhub_store::db_client::DbConfig::from_json(&Value::Object(o)), 2).unwrap();
    let db = NurLesen { db: pg.as_ref(), rec: Mutex::new(Vec::new()) };
    let sha = |v: &Value| hex::encode(sha2::Sha256::digest(json_text(v).as_bytes()))[..16].to_string();
    let cfg = json!({ "manufacturer": "victron" });
    let days = std::env::var("P12_DAYS")
        .unwrap_or_else(|_| "2026-03-26,2026-03-29,2026-06-15,2026-10-25,2026-11-15,2026-11-24,2026-11-25,2026-11-30".into());
    let (d, s) = (InverterEfficiencyDaily::default(), StorageEfficiencyDaily::default());
    for day in days.split(',') {
        for name in ["wr", "speicher"] {
            db.rec.lock().unwrap().clear();
            let t = std::time::Instant::now();
            if name == "wr" {
                d.compute_day(&db, &cfg, day).await.unwrap();
            } else {
                s.compute_day(&db, &cfg, day).await.unwrap();
            }
            let rec = json!(*db.rec.lock().unwrap());
            println!("{name} {day} {} {} {}ms", rec.as_array().unwrap().len(), sha(&rec), t.elapsed().as_millis());
        }
    }
    let c = InverterCurveCalibrator::new(None);
    for now in ["2026-12-01T10:00:00Z", "2026-11-20T10:00:00Z", "2026-07-01T10:00:00Z"] {
        let t = std::time::Instant::now();
        let (_, mut curve) = c.refresh(Some(&db), &cfg, ms(&json!(now)), &|_, _| {}).await.unwrap();
        curve.as_object_mut().unwrap().remove("computedAt");
        let n = curve["points"].as_array().unwrap().len();
        println!("kurve {now} {} {n} {} {}ms", curve["status"].as_str().unwrap(), sha(&curve), t.elapsed().as_millis());
    }
}

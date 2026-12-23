//! `PgStore` gegen eine echte TimescaleDB (`DVHUB_P12_WEGWERF`, startet `scripts/in-builder.sh` selbst). Tabellen wie Node
//! @84694cce (`telemetry-store-pg.js`, `services/forecast/forecast-store.js`), Daten = die Node-Referenz.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_actuators::curtailment_service::{CurtailmentService, CurtailmentStore, MemStore, PgStore, Window, js_date_parse};
use dvhub_core::ports::{DbPort, PortResult};
use serde_json::{Value, json};
use std::sync::Arc;

struct TestDb(deadpool_postgres::Pool);

#[async_trait]
impl DbPort for TestDb {
    async fn conn(&self) -> PortResult<deadpool_postgres::Object> {
        self.0.get().await.map_err(|e| dvhub_core::ports::PortError::Unavailable(e.to_string()))
    }
    fn ready(&self) -> bool {
        true
    }
}

/// Frische Datenbank auf dem Wegwerf-Server.
async fn datenbank(name: &str, verbindungen: usize) -> deadpool_postgres::Pool {
    let spec = std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt – scripts/in-builder.sh startet die Datenbank selbst");
    let host = spec.split_whitespace().find_map(|p| p.strip_prefix("host=")).unwrap().to_string();
    assert!(host.contains("wegwerf"), "nur gegen den Wegwerf-Server");
    let pool = |db: &str, n: usize| {
        let mut cfg = deadpool_postgres::Config::new();
        cfg.url = Some(format!("postgres://postgres@{host}:5432/{db}"));
        cfg.pool = Some(deadpool_postgres::PoolConfig::new(n));
        cfg.create_pool(Some(deadpool_postgres::Runtime::Tokio1), tokio_postgres::NoTls).unwrap()
    };
    let admin = pool("postgres", 1).get().await.unwrap();
    admin.batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
    admin.batch_execute(&format!("CREATE DATABASE {name}")).await.unwrap();
    let pool = pool(name, verbindungen);
    pool.get().await.unwrap().batch_execute(DDL).await.unwrap();
    pool
}

const DDL: &str = "
CREATE TABLE energy_slots_15m (id BIGSERIAL PRIMARY KEY, slot_start_utc TIMESTAMPTZ NOT NULL, series_key TEXT NOT NULL,
  source_kind TEXT NOT NULL, quality TEXT NOT NULL, value_num DOUBLE PRECISION, unit TEXT, meta_json TEXT,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  UNIQUE(slot_start_utc, series_key, source_kind));
CREATE TABLE timeseries_samples (id BIGSERIAL, series_key TEXT NOT NULL, scope TEXT NOT NULL, source TEXT NOT NULL,
  quality TEXT NOT NULL, ts_utc TIMESTAMPTZ NOT NULL, resolution_seconds INTEGER NOT NULL, value_num DOUBLE PRECISION,
  value_text TEXT, unit TEXT, meta_json TEXT, created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  UNIQUE(series_key, scope, source, quality, ts_utc, resolution_seconds));
SELECT create_hypertable('timeseries_samples', 'ts_utc', chunk_time_interval => INTERVAL '1 day');
CREATE TABLE weather_observed (id BIGSERIAL PRIMARY KEY, source TEXT NOT NULL, ts_utc TIMESTAMPTZ NOT NULL,
  ghi_wm2 DOUBLE PRECISION, temperature_c DOUBLE PRECISION, resolution_seconds INTEGER,
  observed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), UNIQUE(source, ts_utc));
CREATE TABLE weather_forecasts (id BIGSERIAL PRIMARY KEY, provider TEXT NOT NULL DEFAULT 'open_meteo', ts_utc TIMESTAMPTZ NOT NULL,
  ghi_wm2 DOUBLE PRECISION, dni_wm2 DOUBLE PRECISION, dhi_wm2 DOUBLE PRECISION, temperature_c DOUBLE PRECISION,
  wind_speed_ms DOUBLE PRECISION, cloud_cover_pct DOUBLE PRECISION, visibility_m DOUBLE PRECISION, humidity_pct DOUBLE PRECISION,
  fetched_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), UNIQUE(provider, ts_utc));
CREATE TABLE pv_calibration (array_id TEXT NOT NULL, month SMALLINT NOT NULL, elev_band SMALLINT NOT NULL, slope DOUBLE PRECISION,
  sample_count INTEGER NOT NULL DEFAULT 0, trusted BOOLEAN NOT NULL DEFAULT FALSE, p_ac_rated DOUBLE PRECISION, inputs_hash TEXT,
  computed_from TEXT, computed_to TEXT, updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), UNIQUE(array_id, month, elev_band));
";

fn data() -> Value {
    serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/curtailment-referenz.json")).unwrap())
        .unwrap()
}

fn ms(v: &Value) -> f64 {
    js_date_parse(v.as_str().unwrap()).unwrap()
}

/// Dieselben Zeilen in die DB und in einen `MemStore` (Vergleich der Lese-Reihenfolge).
async fn fill(c: &deadpool_postgres::Object) -> MemStore {
    let d = data();
    let mem = MemStore::default();
    let (mut pt, mut pk, mut pv) = (vec![], vec![], vec![]);
    let mut seen = std::collections::HashSet::new();
    for r in d["pvRows"].as_array().unwrap() {
        let t = ms(&r["slot_start_utc"]);
        let k = if seen.insert(t as i64) { "local_live" } else { "vrm_import" };
        pt.push(t);
        pk.push(k.to_string());
        pv.push(r["value_num"].as_f64());
        mem.pv.lock().unwrap().push((t, k.into(), r["value_num"].as_f64()));
    }
    // Eine PV-Zeile ohne Wert zählt 0 (Node `Number(null)`).
    // Außerhalb des Kalibrier-Fensters, innerhalb des zweiten Lese-Fensters.
    pt.push(ms(&json!("2026-06-30T10:00:00.000Z")));
    pk.push("local_live".into());
    pv.push(None);
    mem.pv.lock().unwrap().push((*pt.last().unwrap(), "local_live".into(), None));
    c.execute(
        "INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num)
         SELECT to_timestamp(t / 1000.0), 'pv_total_w', k, 'raw', v FROM unnest($1::float8[], $2::text[], $3::float8[]) AS x(t, k, v)",
        &[&pt, &pk, &pv],
    )
    .await
    .unwrap();
    let (xt, xv): (Vec<f64>, Vec<f64>) =
        d["priceRows"].as_array().unwrap().iter().map(|r| (ms(&r["ts_utc"]), r["value_num"].as_f64().unwrap())).unzip();
    *mem.price.lock().unwrap() = xt.iter().zip(&xv).map(|(t, v)| (*t, Some(*v))).collect();
    c.execute(
        "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
         SELECT 'price_ct_kwh', 'market', 'epex', 'raw', to_timestamp(t / 1000.0), 900, v FROM unnest($1::float8[], $2::float8[]) AS x(t, v)",
        &[&xt, &xv],
    )
    .await
    .unwrap();
    let (mut gt, mut gg, mut gtemp, mut gs, mut gr) = (vec![], vec![], vec![], vec![], vec![]);
    // UNIQUE(source, ts_utc): die synthetische Referenz hat an einem Tag zwei Archiv-Zeilen derselben Stunde; die zweite
    // ändert nichts (gleicher Rang → die erste gewinnt) und fällt hier weg.
    let mut keys = std::collections::HashSet::new();
    for r in d["ghiRows"].as_array().unwrap() {
        if !keys.insert((r["source"].as_str().unwrap().to_string(), r["ts_utc"].as_str().unwrap().to_string())) {
            continue;
        }
        gt.push(ms(&r["ts_utc"]));
        gg.push(r["ghi_wm2"].as_f64());
        gtemp.push(r["temperature_c"].as_f64());
        gs.push(r["source"].as_str().unwrap().to_string());
        gr.push(r["resolution_seconds"].as_i64().map(|x| x as i32));
        mem.observed.lock().unwrap().push(dvhub_actuators::curtailment::GhiRow {
            ts: *gt.last().unwrap(),
            ghi: *gg.last().unwrap(),
            temp: *gtemp.last().unwrap(),
            source: gs.last().unwrap().clone(),
            resolution_seconds: r["resolution_seconds"].as_f64(),
        });
    }
    c.execute(
        "INSERT INTO weather_observed (ts_utc, ghi_wm2, temperature_c, source, resolution_seconds)
         SELECT to_timestamp(t / 1000.0), g, tc, s, r FROM unnest($1::float8[], $2::float8[], $3::float8[], $4::text[], $5::int4[]) AS x(t, g, tc, s, r)",
        &[&gt, &gg, &gtemp, &gs, &gr],
    )
    .await
    .unwrap();
    // Prognose für die letzten Tage (nur im Anwenden-Pfad).
    let ft: Vec<f64> = (0..24).map(|h| ms(&json!("2026-06-29T00:00:00.000Z")) + f64::from(h) * 3_600_000.0).collect();
    let fg: Vec<Option<f64>> = (0..24).map(|h| if (6..20).contains(&h) { Some(500.0) } else { None }).collect();
    for (t, g) in ft.iter().zip(&fg) {
        mem.forecasts.lock().unwrap().push((*t, *g, Some(20.0), "open_meteo".into()));
    }
    c.execute(
        "INSERT INTO weather_forecasts (ts_utc, ghi_wm2, temperature_c, provider)
         SELECT to_timestamp(t / 1000.0), g, 20, 'open_meteo' FROM unnest($1::float8[], $2::float8[]) AS x(t, g)",
        &[&ft, &fg],
    )
    .await
    .unwrap();
    mem
}

/// Die Messwerte liegen in Tagesblöcken. Wer sie mit einer Zeit abfragt, die die Datenbank beim Planen noch nicht kennt, plant
/// alle Blöcke durch; auf einem eHive dauerte so die Preisabfrage der Abregelung 1,6 bis 3 s je Ansicht.
#[tokio::test]
async fn preisabfrage_sieht_nur_die_passenden_bloecke() {
    let pool = datenbank("abregelung_bloecke", 1).await;
    let c = pool.get().await.unwrap();
    fill(&c).await;
    // Planen sperrt jeden betrachteten Block bis zum Ende der Transaktion.
    c.batch_execute("BEGIN").await.unwrap();
    drop(c);
    let pg = PgStore { db: Arc::new(TestDb(pool.clone())) };
    let rows = pg.read_window("2026-06-10T00:00:00.000Z", "2026-06-11T00:00:00.000Z", true).await.unwrap();
    assert!(!rows.price.is_empty());
    let c = pool.get().await.unwrap();
    let bloecke = "SELECT count(DISTINCT c.oid) FROM pg_class c JOIN pg_locks l ON l.relation = c.oid AND l.pid = pg_backend_pid()
                   WHERE c.relname LIKE '%hyper%chunk'";
    let n: i64 = c.query_one(bloecke, &[]).await.unwrap().get(0);
    assert_eq!(n, 1, "ein Tag liegt in einem Block");
}

#[tokio::test]
async fn pg_speicher_wie_node_und_wie_der_arbeitsspeicher() {
    let pool = datenbank("abregelung", 4).await;
    let c = pool.get().await.unwrap();
    let mem = fill(&c).await;
    let pg = Arc::new(PgStore { db: Arc::new(TestDb(pool.clone())) });

    // Lesen: dieselben Zeilen in derselben Reihenfolge wie der Arbeitsspeicher (der die SQL-Ordnung nachbildet).
    for (f, t, fc) in
        [("2026-05-20T00:00:00.000Z", "2026-06-03T00:00:00.000Z", false), ("2026-06-20T00:00:00.000Z", "2026-07-01T00:00:00.000Z", true)]
    {
        let mut a = pg.read_window(f, t, fc).await.unwrap();
        let mut b = mem.read_window(f, t, fc).await.unwrap();
        // Innerhalb desselben Zeitpunkts legt SQL keine Reihenfolge fest (Node ebenso); verglichen wird je (ts, Quelle).
        for w in [&mut a, &mut b] {
            w.ghi.sort_by(|x, y| x.ts.total_cmp(&y.ts).then_with(|| x.source.cmp(&y.source)));
        }
        assert_eq!(a.pv.len(), b.pv.len());
        assert_eq!(a, b, "Fenster {f}..{t}");
    }

    let d = data();
    let want = &d["results"]["measured"];
    let cfgv = json!({"userEnergyPricing": {"totalKwp": 24.2}, "forecast": {"location": {"latitude": d["lat"], "longitude": d["lon"]}}});
    let svc = CurtailmentService::new(
        pg.clone(),
        Arc::new(move || cfgv.clone()),
        Arc::new(|| 1_783_000_000_000.0),
        Arc::new(|_: &str, _: Value, _| {}),
    );
    let w = Window { cal_from: "2026-05-20".into(), cal_to: "2026-06-29".into() };
    let r = svc.run_recalibration(w.clone(), false).await.unwrap();
    assert_eq!(r["inputsHash"], want["hash"], "{r}");
    assert_eq!(r["sampleCount"], want["samplesN"]);
    // Zweimal kalibrieren: ersetzen, nicht anhäufen.
    svc.run_recalibration(w, false).await.unwrap();
    let bins = pg.calibration_bins("total").await.unwrap();
    assert_eq!(bins.len(), want["bins"].as_array().unwrap().len());
    assert!(bins.iter().all(|b| b.updated_at_ms.is_some() && b.computed_from.as_deref() == Some("2026-05-20")));
    for (b, wb) in bins.iter().zip({
        let mut v = want["bins"].as_array().unwrap().clone();
        v.sort_by_key(|x| (x["month"].as_i64().unwrap(), x["elevBand"].as_i64().unwrap()));
        v
    }) {
        assert_eq!(b.slope, wb["slope"].as_f64(), "Steigung verlustfrei durch die DB");
        assert_eq!(b.sample_count as u64, wb["n"].as_u64().unwrap());
    }
    let p = svc.compute_for_range("2026-05-20T00:00:00.000Z", "2026-06-29T00:00:00.000Z", None, None).await.unwrap();
    assert_eq!(p["curtailedKwh"], want["curtailment"]["curtailedKwh"], "{p}");
    assert_eq!(p["expectedKwh"], want["curtailment"]["expectedKwh"]);

    // Prüfwerte je Abschnitt: gemessen + Prognose, leer = "0".
    let fp = pg
        .weather_fingerprints(&[
            "2026-05-20T00:00:00.000Z".into(),
            "2026-06-01T00:00:00.000Z".into(),
            "2026-07-01T00:00:00.000Z".into(),
            "2026-08-01T00:00:00.000Z".into(),
        ])
        .await
        .unwrap();
    assert_eq!(fp.len(), 3);
    let (a, b) = (js_date_parse("2026-05-20").unwrap(), js_date_parse("2026-06-01").unwrap());
    let n_obs = mem.observed.lock().unwrap().iter().filter(|r| r.ts >= a && r.ts < b).count();
    assert!(fp[0].starts_with(&format!("{n_obs}|")), "{n_obs} gemessene Zeilen: {}", fp[0]);
    assert!(fp[0].ends_with("#0"), "{}", fp[0]);
    assert!(fp[1].contains("#14|"), "14 Prognose-Stunden mit GHI: {}", fp[1]);
    assert_eq!(fp[2], "0#0");
    let again = pg.weather_fingerprints(&["2026-05-20T00:00:00.000Z".into(), "2026-06-01T00:00:00.000Z".into()]).await.unwrap();
    assert_eq!(again[0], fp[0], "stabil");
}

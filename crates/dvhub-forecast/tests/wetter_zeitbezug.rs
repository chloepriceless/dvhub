//! Open-Meteo vom Abruf bis zur PV-Prognose: Einheit des Winds, Zeitlage der Einstrahlung, Richtung der Dachflächen und
//! Lücken. Klarer Tag an einem allgemeinen Ort (Berlin Mitte), Antwort wie vom Dienst (Mittel der Stunde davor).
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use async_trait::async_trait;
use dvhub_forecast::env::initial_forecast_state;
use dvhub_forecast::fetch::{Response, ScriptedFetch};
use dvhub_forecast::forecast_store::ForecastStore;
use dvhub_forecast::open_meteo_solar::OpenMeteoSolar;
use dvhub_forecast::pv_forecast as pf;
use dvhub_forecast::pvlib::{NativePvlib, solar_position};
use dvhub_forecast::sql::{DbResult, Rows, Sql};
use dvhub_forecast::weather_fetch::WeatherFetch;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use support::*;

const LAT: f64 = 52.52;
const LON: f64 = 13.405;
/// 2027-06-21 00:00:00 UTC
const DAY: i64 = 1_813_536_000_000;
const H: i64 = 3_600_000;

/// Merkt sich die Wetterzeilen und gibt sie wieder heraus.
#[derive(Default)]
struct Db(Mutex<BTreeMap<String, Value>>);
#[async_trait]
impl Sql for Db {
    async fn query(&self, sql: &str, p: &[Value]) -> DbResult<Rows> {
        if sql.contains("INSERT INTO weather_forecasts") {
            let keys = ["provider", "ts_utc", "ghi_wm2", "dni_wm2", "dhi_wm2", "temperature_c", "wind_speed_ms"];
            let row: serde_json::Map<String, Value> = keys.iter().zip(p).map(|(k, v)| ((*k).to_string(), v.clone())).collect();
            self.0.lock().unwrap().insert(p[1].as_str().unwrap().to_string(), Value::Object(row));
        }
        if sql.contains("SELECT * FROM weather_forecasts") {
            let from = p[0].as_str().unwrap().to_string();
            let rows = self.0.lock().unwrap().range(from..).map(|(_, v)| v.as_object().unwrap().clone()).collect();
            return Ok(Rows { rows, ..Rows::default() });
        }
        Ok(Rows::default())
    }
    async fn batch(&self, _s: &str) -> DbResult<()> {
        Ok(())
    }
}

fn mu(ms: i64) -> f64 {
    solar_position(ms as f64 / 1000.0, LAT, LON, 1013.25, 12.0).0.to_radians().cos()
}

/// Mittel der Stunde, die bei `end` endet: `(ghi, dni, dhi)` eines klaren Himmels.
fn hour_mean(end: i64) -> (f64, f64, f64) {
    let (mut g, mut n) = (0.0, 0.0);
    for m in 0..60 {
        let c = mu(end - H + m * 60_000 + 30_000);
        if c > 0.01 {
            let global = 1098.0 * c * (-0.057 / c).exp();
            g += global / 60.0;
            // Streuanteil 16 %, der Rest kommt direkt: global = direkt × cos + gestreut.
            n += (0.84 * global / c).min(950.0) / 60.0;
        }
    }
    (g, n, 0.16 * g)
}

fn answer(hole: fn(i64) -> bool) -> Value {
    let times: Vec<i64> = (0..48).map(|i| DAY + i * H).collect();
    let col = |f: &dyn Fn(i64) -> f64| times.iter().map(|t| if hole(*t) { Value::Null } else { json!(f(*t)) }).collect::<Vec<_>>();
    json!({ "hourly": {
        "time": times.iter().map(|t| t / 1000).collect::<Vec<_>>(),
        "shortwave_radiation": col(&|t| hour_mean(t).0),
        "direct_normal_irradiance": col(&|t| hour_mean(t).1),
        "diffuse_radiation": col(&|t| hour_mean(t).2),
        "temperature_2m": times.iter().map(|_| 15).collect::<Vec<_>>(),
        "windspeed_10m": times.iter().map(|_| 3).collect::<Vec<_>>(),
    } })
}

fn cfg(azimuth: i64) -> Value {
    json!({ "forecast": { "enabled": true, "location": { "latitude": LAT, "longitude": LON },
        "pv": { "model": "pvlib", "totalKwp": 10, "configLevel": "detailed", "strings": [{ "kwp": 10, "tiltDeg": 35, "azimuthDeg": azimuth }] } } })
}

struct Rig {
    env: dvhub_forecast::env::Env,
    logs: Arc<Mutex<Vec<(String, Value)>>>,
    store: Arc<ForecastStore>,
    urls: Arc<Mutex<Vec<String>>>,
}

/// Wetter abrufen und ablegen.
async fn rig(azimuth: i64, hole: fn(i64) -> bool) -> Rig {
    let (env, logs) = test_env(cfg(azimuth), DAY);
    let store = Arc::new(ForecastStore::new(env.clone()));
    store.ensure_schema(Arc::new(Db::default())).await.unwrap();
    let urls = Arc::new(Mutex::new(Vec::new()));
    let u = urls.clone();
    let fetch = ScriptedFetch::new(move |req, _| {
        u.lock().unwrap().push(req.url.clone());
        Ok(Response::new(200, answer(hole).to_string()))
    });
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    WeatherFetch::new(env.clone(), Arc::new(fetch), store.clone(), state, Arc::new(|| {})).fetch_weather().await;
    Rig { env, logs, store, urls }
}

/// Erster Tag als `(Beginn, W)`.
fn first_day(slots: &[Value]) -> Vec<(i64, f64)> {
    slots
        .iter()
        .filter_map(|s| {
            let ts = s.get("ts_utc").or_else(|| s.get("ts"))?;
            Some((dvhub_forecast::js::ts_of(Some(ts))?, s["power_w"].as_f64()?))
        })
        .filter(|(t, _)| *t < DAY + 24 * H)
        .collect()
}

/// Schwerpunkt der Erzeugung in Stunden UTC; ein Wert gilt bis zum nächsten.
fn centre(series: &[(i64, f64)]) -> f64 {
    let step = series[1].0 - series[0].0;
    let total: f64 = series.iter().map(|(_, w)| w).sum();
    series.iter().map(|(t, w)| (*t - DAY + step / 2) as f64 / H as f64 * w).sum::<f64>() / total
}

/// Sonnenhöchststand an diesem Tag (Stunden UTC).
fn noon() -> f64 {
    let m = (600..780).max_by(|a, b| mu(DAY + a * 60_000).total_cmp(&mu(DAY + b * 60_000))).unwrap();
    m as f64 / 60.0
}

async fn open_meteo(r: &Rig) -> Vec<(i64, f64)> {
    first_day(&OpenMeteoSolar::new(r.env.clone(), r.store.clone()).generate_forecast().await.unwrap_or_default())
}

async fn pvlib(r: &Rig) -> Vec<(i64, f64)> {
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let p = pf::PvProviders { pvlib: Some(Arc::new(NativePvlib::new(r.env.clone()))), ..Default::default() };
    let pv = pf::PvForecast::new(r.env.clone(), state.clone(), None, r.store.clone(), p);
    pv.run_forecast().await.unwrap();
    let data = state.lock().unwrap().pointer("/pv/data").and_then(Value::as_array).cloned();
    first_day(&data.unwrap_or_default())
}

#[tokio::test]
async fn wind_wird_in_metern_je_sekunde_abgerufen() {
    let r = rig(180, |_| false).await;
    assert!(r.urls.lock().unwrap()[0].contains("wind_speed_unit=ms"));
}

#[test]
fn weather4lox_wind_kommt_in_km_je_stunde() {
    let raw = json!({ "hfc1_date": 500_000_000, "hfc1_sr": 100, "hfc1_ws": "36.0", "hfc2_date": 500_003_600, "hfc2_sr": -9999, "hfc2_ws": -9999 });
    let rows = dvhub_forecast::mqtt_weather::build_weather4lox_rows(Some(&raw), "mqtt", 2);
    assert_eq!(rows[0]["wind_speed_ms"].as_f64(), Some(10.0));
    assert!(rows[1]["ghi_wm2"].is_null() && rows[1]["wind_speed_ms"].is_null());
}

#[tokio::test]
async fn open_meteo_spitze_liegt_beim_sonnenhoechststand() {
    let got = centre(&open_meteo(&rig(180, |_| false).await).await);
    assert!((got - noon()).abs() < 0.1, "Schwerpunkt {got:.2} h, Sonne {:.2} h", noon());
}

#[tokio::test]
async fn pvlib_spitze_liegt_beim_sonnenhoechststand() {
    let got = centre(&pvlib(&rig(180, |_| false).await).await);
    assert!((got - noon()).abs() < 0.1, "Schwerpunkt {got:.2} h, Sonne {:.2} h", noon());
}

#[tokio::test]
async fn open_meteo_rechnet_die_richtung_mit() {
    let east = centre(&open_meteo(&rig(90, |_| false).await).await);
    let west = centre(&open_meteo(&rig(270, |_| false).await).await);
    assert!(east < noon() - 1.0 && west > noon() + 1.0, "Ost {east:.2} h, West {west:.2} h, Sonne {:.2} h", noon());
}

#[tokio::test]
async fn fehlende_einstrahlung_ist_keine_nacht_und_wird_einmal_gemeldet() {
    // Keine Werte ab 10 Uhr: die Reihe endet davor.
    let hole = |t: i64| t > DAY + 10 * H && t < DAY + 30 * H;
    let r = rig(180, hole).await;
    for series in [open_meteo(&r).await, pvlib(&r).await] {
        assert!(!series.is_empty());
        assert!(series.iter().all(|(t, _)| *t < DAY + 10 * H), "Werte in der Lücke: {:?}", series.last());
    }
    let model = OpenMeteoSolar::new(r.env.clone(), r.store.clone());
    model.generate_forecast().await;
    model.generate_forecast().await;
    let n = r.logs.lock().unwrap().iter().filter(|(e, d)| e == "pv_weather_radiation_gap" && d["model"] == "open_meteo").count();
    assert_eq!(n, 2, "je Instanz einmal");
}

/// Wetter aus MQTT kennt nur die Gesamtstrahlung; pvlib leitet Direkt- und Streuanteil daraus ab.
#[tokio::test]
async fn wetter_ohne_direkt_und_streuanteil_ergibt_trotzdem_eine_prognose() {
    let r = rig(180, |_| false).await;
    let full: f64 = pvlib(&r).await.iter().map(|(_, w)| w / 4.0).sum();
    for h in 0..48 {
        let (ghi, ..) = hour_mean(DAY + (h + 1) * H);
        let row = json!({ "provider": "mqtt", "ts_utc": dvhub_forecast::js::iso(DAY + h * H), "ghi_wm2": ghi, "temperature_c": 15 });
        r.store.insert_weather(&row).await.unwrap();
    }
    let only_global: f64 = pvlib(&r).await.iter().map(|(_, w)| w / 4.0).sum();
    assert!((only_global / full - 1.0).abs() < 0.12, "nur global {only_global:.0} Wh, vollständig {full:.0} Wh");
}

/// Echte Datenbank: Zeilen des alten Stands werden genau einmal umgestellt. Ohne `DVHUB_TEST_PG` ausgelassen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg_attr(not(dvhub_test_pg), ignore = "braucht DVHUB_TEST_PG")]
async fn alter_stand_wird_einmal_umgestellt() {
    let pgv = std::env::var("DVHUB_TEST_PG").expect("DVHUB_TEST_PG");
    let mut p = pgv.splitn(3, ':');
    let (host, port, pw) = (p.next().unwrap(), p.next().unwrap(), p.next().unwrap());
    let connect = |db: &str| {
        let cs = format!("host={host} port={port} user=postgres password={pw} dbname={db}");
        async move {
            let (c, conn) = tokio_postgres::connect(&cs, tokio_postgres::NoTls).await.unwrap();
            tokio::spawn(conn);
            c
        }
    };
    let admin = connect("postgres").await;
    admin.batch_execute("DROP DATABASE IF EXISTS om_basis WITH (FORCE)").await.unwrap();
    admin.batch_execute("CREATE DATABASE om_basis").await.unwrap();
    let pool: Arc<dyn Sql> = Arc::new(ClientSql(connect("om_basis").await));
    let (env, _logs) = test_env(cfg(180), DAY);
    let store = ForecastStore::new(env);
    store.ensure_schema(pool.clone()).await.unwrap();
    pool.batch(
        "INSERT INTO weather_forecasts (provider, ts_utc, ghi_wm2, dni_wm2, dhi_wm2, temperature_c, wind_speed_ms) VALUES
           ('open_meteo','2027-06-20 10:00Z',100,110,120,10,36), ('open_meteo','2027-06-20 11:00Z',200,210,220,11,18),
           ('open_meteo','2027-06-20 12:00Z',300,310,320,12,7.2), ('mqtt','2027-06-20 10:00Z',50,NULL,NULL,9,36);
         INSERT INTO weather_observed (source, ts_utc, ghi_wm2, temperature_c, resolution_seconds) VALUES
           ('open_meteo_archive','2027-06-20 10:00Z',100,10,3600), ('open_meteo_archive','2027-06-20 11:00Z',200,11,3600),
           ('loxone_measured','2027-06-20 10:00Z',77,10,900)",
    )
    .await
    .unwrap();
    for _ in 0..2 {
        store.ensure_weather_basis().await.unwrap();
    }
    eprintln!("PG: alter Stand zweimal umgestellt ({})", pool.query("SELECT version() AS x", &[]).await.unwrap().rows[0]["x"]);
    // Eine neue Zeile gilt von selbst als umgestellt.
    store.insert_weather(&json!({ "ts_utc": "2027-06-20T13:00:00Z", "ghi_wm2": 400, "wind_speed_ms": 4 })).await.unwrap();
    store.ensure_weather_basis().await.unwrap();
    let read = |sql: &'static str| {
        let pool = pool.clone();
        async move { pool.query(sql, &[]).await.unwrap().rows.into_iter().map(|r| r["x"].as_str().unwrap().to_string()).collect::<Vec<_>>() }
    };
    assert_eq!(
        read(
            "SELECT concat_ws(' ', to_char(ts_utc AT TIME ZONE 'UTC','HH24'), provider, COALESCE(ghi_wm2::text,'-'), COALESCE(dni_wm2::text,'-'), COALESCE(temperature_c::text,'-'), COALESCE(wind_speed_ms::text,'-')) AS x FROM weather_forecasts ORDER BY provider, ts_utc"
        )
        .await,
        ["10 mqtt 50 - 9 10", "09 open_meteo 100 110 - -", "10 open_meteo 200 210 10 10", "11 open_meteo 300 310 11 5", "12 open_meteo - - 12 2", "13 open_meteo 400 - - 4"]
    );
    assert_eq!(
        read("SELECT concat_ws(' ', to_char(ts_utc AT TIME ZONE 'UTC','HH24'), source, COALESCE(ghi_wm2::text,'-')) AS x FROM weather_observed ORDER BY source, ts_utc").await,
        ["10 loxone_measured 77", "09 open_meteo_archive 100", "10 open_meteo_archive 200", "11 open_meteo_archive -"]
    );
}

struct ClientSql(tokio_postgres::Client);
#[async_trait]
impl Sql for ClientSql {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        dvhub_forecast::sql::client_query(&self.0, sql, params).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.0.batch_execute(sql).await.map_err(dvhub_forecast::sql::DbError::from)
    }
}

/// Gelingt die Umstellung nicht, geht kein Wetter in die Ablage: Neue Zeilen würden sonst später mit verschoben.
#[tokio::test]
async fn ohne_umstellung_wird_kein_wetter_geschrieben() {
    #[derive(Default)]
    struct Stur {
        heil: std::sync::atomic::AtomicBool,
        inserts: std::sync::atomic::AtomicUsize,
    }
    #[async_trait]
    impl Sql for Stur {
        async fn query(&self, sql: &str, _p: &[Value]) -> DbResult<Rows> {
            if sql.contains("INSERT INTO weather_") {
                self.inserts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(Rows::default())
        }
        async fn batch(&self, sql: &str) -> DbResult<()> {
            if sql.contains("ts_basis") && !self.heil.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(dvhub_forecast::sql::DbError::msg("keine Rechte"));
            }
            Ok(())
        }
    }
    let db = Arc::new(Stur::default());
    let (env, _logs) = test_env(cfg(180), DAY);
    let store = ForecastStore::new(env);
    store.ensure_schema(db.clone()).await.unwrap();
    assert!(store.ensure_weather_basis().await.is_err());
    let row = json!({ "source": "loxone_measured", "ts_utc": "2027-06-20T13:00:00Z", "ghi_wm2": 400 });
    let e = store.insert_weather(&row).await.expect_err("kein Wetter ohne Umstellung");
    assert!(e.message.contains("keine Rechte"), "{}", e.message);
    assert!(store.insert_observed_weather_batch(std::slice::from_ref(&row)).await.is_err());
    assert_eq!(db.inserts.load(std::sync::atomic::Ordering::SeqCst), 0);
    db.heil.store(true, std::sync::atomic::Ordering::SeqCst);
    store.insert_weather(&row).await.unwrap();
    store.insert_observed_weather_batch(std::slice::from_ref(&row)).await.unwrap();
    assert_eq!(db.inserts.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// Weather4Lox: `sr` gilt für die Stunde bis `date`.
#[test]
fn weather4lox_strahlung_gehoert_zur_stunde_davor() {
    use dvhub_forecast::mqtt_weather::{LOXONE_EPOCH_OFFSET_S, build_weather4lox_rows};
    let epoch = |h: i64| 1_799_971_200 + h * 3600 - LOXONE_EPOCH_OFFSET_S as i64;
    let raw = json!({ "hfc1_date": epoch(10), "hfc1_sr": 100, "hfc1_tt": 1, "hfc2_date": epoch(11), "hfc2_sr": 300, "hfc2_tt": 2 });
    let rows = build_weather4lox_rows(Some(&raw), "t", 2);
    assert_eq!((rows[0]["ts_utc"].as_str(), rows[0]["ghi_wm2"].as_f64()), (Some("2027-01-15T10:00:00.000Z"), Some(300.0)));
    assert_eq!((rows[0]["temperature_c"].as_f64(), rows[1]["ghi_wm2"].as_f64()), (Some(1.0), None));
}

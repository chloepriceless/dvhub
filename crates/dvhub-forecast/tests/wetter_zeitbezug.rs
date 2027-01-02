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

/// Echte Datenbank: Zeilen des alten Stands werden genau einmal umgestellt. Läuft nur mit `DVHUB_TEST_PG`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg_attr(not(dvhub_test_pg), ignore = "braucht DVHUB_TEST_PG")]
async fn alter_stand_wird_einmal_umgestellt() {
    let pool = postgres("om_basis").await;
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

/// Frische Datenbank (`DVHUB_TEST_PG=host:port:passwort`).
async fn postgres(name: &str) -> Arc<dyn Sql> {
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
    admin.batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
    admin.batch_execute(&format!("CREATE DATABASE {name}")).await.unwrap();
    Arc::new(ClientSql(connect(name).await))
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

/// Echte Datenbank: Wechselt ein Anbieter von Viertelstunden auf Stunden, bleiben keine alten Zwischenwerte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg_attr(not(dvhub_test_pg), ignore = "braucht DVHUB_TEST_PG")]
async fn grobes_raster_ersetzt_das_feine() {
    let pool = postgres("om_takt").await;
    let (env, _logs) = test_env(cfg(180), DAY);
    let store = ForecastStore::new(env);
    store.ensure_schema(pool.clone()).await.unwrap();
    let rows = |model: &str, step: i64, n: i64, w: i64| -> Vec<Value> {
        (0..n).map(|i| json!({ "model": model, "ts_utc": dvhub_forecast::js::iso(DAY + 10 * H + i * step), "power_w": w })).collect()
    };
    for model in ["pvnode", "combined"] {
        store.insert_pv_forecast_batch(&rows(model, H / 4, 12, 100)).await.unwrap();
        store.insert_pv_forecast_batch(&rows(model, H, 3, 200)).await.unwrap();
    }
    let n = |model: &'static str| {
        let pool = pool.clone();
        async move { pool.query("SELECT ts_utc FROM pv_forecasts WHERE model = $1", &[json!(model)]).await.unwrap().rows.len() }
    };
    assert_eq!(n("pvnode").await, 3);
    assert_eq!(n("combined").await, 12, "die Mischung schreibt auch Teilmengen");
}

/// Nichts Begrenztes wird gelernt: weder vermerkte Abregelung noch ein voller Akku noch eine flache Kappe.
#[test]
fn lernen_ohne_begrenzte_zeiten() {
    use dvhub_forecast::pv_learning::{History, learn, plateau_slots};
    use std::collections::{HashMap, HashSet};
    let (mut forecast, mut actual) = (BTreeMap::new(), BTreeMap::new());
    for d in 1..=20 {
        for q in 0..96 {
            let t = DAY - d * 24 * H + q * H / 4;
            // Glockenförmig wie ein klarer Tag; der Ertrag ist 80 % davon, der Laderegler kappt bei 3,2 kW.
            let w = (5000.0 * mu(t)).max(0.0);
            forecast.insert(t, w);
            actual.insert(t, (0.8 * w).min(2400.0));
        }
    }
    let snapshots = HashMap::from([("open_meteo".to_string(), forecast)]);
    let factor = |actual: &BTreeMap<i64, f64>, curtailed: &HashSet<i64>| {
        learn(&History { snapshots: &snapshots, actual, curtailed, today: "2027-06-21", zone: "UTC", location: (LAT, LON) }).factor["open_meteo"]
    };
    let flat = plateau_slots(&actual);
    let (with, without) = (factor(&actual, &flat), factor(&actual, &HashSet::new()));
    println!("Faktor mit Leistungsgrenze ausgenommen {with:.3}, mitgelernt {without:.3} (richtig 0,800)");
    assert!((with - 0.8).abs() < 0.005, "{with}");
    assert!(without < 0.77, "{without}");
    // Ohne Kappung gilt ein klarer Tag nirgends als begrenzt.
    let free: BTreeMap<i64, f64> = snapshots["open_meteo"].iter().map(|(t, w)| (*t, 0.8 * w)).collect();
    assert!(plateau_slots(&free).is_empty());
}

#[test]
fn gruende_fuer_eine_begrenzung() {
    use dvhub_forecast::pv_learning::curtail_reason;
    let cfg = json!({ "optimizer": { "inverterMaxPowerW": 10000 } });
    let r = |live: Value| curtail_reason(&live, &cfg);
    assert_eq!(r(json!({ "ctrl": { "forcedOff": true } })), Some("Direktvermarkter-Abregelung"));
    assert_eq!(r(json!({ "victron": { "soc": 97 } })), Some("Akku fast voll"));
    assert_eq!(r(json!({ "feedInLimitW": 7000, "victron": { "gridExportW": 6950 } })), Some("Einspeisegrenze erreicht"));
    assert_eq!(r(json!({ "eebus": { "applied": { "productionBlock": true } } })), Some("Erzeugungsgrenze des Netzbetreibers"));
    assert_eq!(r(json!({ "victron": { "pvTotalW": 11000, "batteryChargeW": 1100 } })), Some("Wechselrichter an der Leistungsgrenze"));
    assert_eq!(r(json!({ "victron": { "pvTotalW": 11000, "batteryChargeW": 5000, "soc": 60 } })), None);
    assert_eq!(r(Value::Null), None);
}

/// Echte Datenbank, ganzer Weg: gelernter Faktor in der Prognose, danach die Tageskorrektur am Ertrag von heute.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg_attr(not(dvhub_test_pg), ignore = "braucht DVHUB_TEST_PG")]
async fn gelernt_und_am_ertrag_nachgefuehrt() {
    use dvhub_forecast::forecast::{ForecastRuntime, Hooks};
    let db = postgres("om_lernen").await;
    let now = DAY + 10 * H;
    let mut c = cfg(180);
    c["forecast"]["pv"]["model"] = json!("open_meteo");
    // Die Tabellen der Messwerte legt sonst die Ablage an.
    db.batch(
        "CREATE TABLE energy_slots_15m (slot_start_utc TIMESTAMPTZ, series_key TEXT, source_kind TEXT, value_num DOUBLE PRECISION, unit TEXT, meta_json JSONB);
         CREATE TABLE timeseries_samples (ts_utc TIMESTAMPTZ, series_key TEXT, value_num DOUBLE PRECISION)",
    )
    .await
    .unwrap();
    let build = |c: Value| {
        let (env, _logs) = test_env(c, now);
        let d = db.clone();
        let fetch = ScriptedFetch::new(|_, _| Err(dvhub_forecast::fetch::FetchError::Network("kein Netz".into())));
        let hooks = Hooks { has_telemetry: Arc::new(|| true), ..Hooks::default() };
        let sites = Arc::new(dvhub_forecast::vrm_forecast::NumericSiteOnly);
        ForecastRuntime::new(env, Arc::new(move || Some(d.clone())), Arc::new(fetch), 1, sites, hooks)
    };
    let rt = build(c.clone());
    rt.store.ensure_schema(db.clone()).await.unwrap();
    rt.store.ensure_weather_basis().await.unwrap();
    for i in 0..48 {
        let (g, n, d) = hour_mean(DAY + (i + 1) * H);
        let row = json!({ "provider": "open_meteo", "ts_utc": dvhub_forecast::js::iso(DAY + i * H), "ghi_wm2": g, "dni_wm2": n, "dhi_wm2": d, "temperature_c": 15 });
        rt.store.insert_weather(&row).await.unwrap();
    }
    let day = |rows: &[Value]| first_day(rows).into_iter().filter(|(t, _)| *t >= now).map(|(_, w)| w).sum::<f64>();
    let state = |rt: &ForecastRuntime| rt.state.lock().unwrap().pointer("/pv/data").and_then(Value::as_array).cloned().unwrap();
    rt.pv.run_forecast().await.unwrap();
    let raw = day(&state(&rt));

    // 20 Tage: geliefert werden 80 % der Vorhersage; jeden zweiten Tag mittags abgeregelt (200 W, vermerkt oder Akku voll).
    let from = dvhub_forecast::js::iso(DAY - 20 * 24 * H);
    let to = dvhub_forecast::js::iso(DAY - H / 4);
    let slots = format!(
        "SELECT t, extract(hour FROM t AT TIME ZONE 'UTC') BETWEEN 2 AND 19 AS light,
                extract(hour FROM t AT TIME ZONE 'UTC') IN (10, 11) AND extract(day FROM t AT TIME ZONE 'UTC')::int % 2 = 0 AS cut,
                extract(day FROM t AT TIME ZONE 'UTC')::int % 4 = 0 AS full_battery,
                -- Glockenförmig wie ein klarer Tag (eine flache Reihe gälte als gekappt).
                greatest(20, 1000 * sin(pi() * (extract(epoch FROM (t AT TIME ZONE 'UTC')::time) / 3600 - 2) / 18)) AS shape
         FROM generate_series('{from}'::timestamptz, '{to}'::timestamptz, interval '15 min') t"
    );
    db.batch(&format!(
        "INSERT INTO forecast_snapshots (forecast_date, target_date, slot_utc, layer, power_w, fetched_at)
           SELECT t::date, t::date, t, 'open_meteo', CASE WHEN light THEN shape ELSE 0 END, t - interval '1 day' FROM ({slots}) s;
         INSERT INTO energy_slots_15m
           SELECT t, 'pv_total_w', 'local_live', (CASE WHEN cut THEN 200 WHEN light THEN 0.8 * shape ELSE 0 END) / 4000.0, 'kWh' FROM ({slots}) s;
         INSERT INTO pv_curtailed_slots SELECT t, 'Test' FROM ({slots}) s WHERE cut AND NOT full_battery;
         INSERT INTO timeseries_samples SELECT t, 'battery_soc_pct', 99 FROM ({slots}) s WHERE cut AND full_battery"
    ))
    .await
    .unwrap();

    // Schnappschüsse von vor der Umstellung des Wetters zählen nicht.
    db.batch("UPDATE pv_learning_basis SET at = '2027-06-22'").await.unwrap();
    let rt = build(c.clone());
    rt.store.ensure_schema(db.clone()).await.unwrap();
    rt.pv.run_forecast().await.unwrap();
    assert!((day(&state(&rt)) / raw - 1.0).abs() < 0.001, "alte Schnappschüsse");
    db.batch("UPDATE pv_learning_basis SET at = '2000-01-01'").await.unwrap();

    let rt = build(c.clone());
    rt.store.ensure_schema(db.clone()).await.unwrap();
    rt.pv.run_forecast().await.unwrap();
    let learned = day(&state(&rt)) / raw;
    assert!((learned - 0.8).abs() < 0.002, "{learned}");
    // Anzeige im PV-Teil: Faktor, Gewicht und seit wann.
    let insp = rt.inspector.get_pv_providers(None, None).await;
    let row = &insp["correction"][0];
    assert_eq!((row["provider"].as_str(), row["days"].as_i64()), (Some("open_meteo"), Some(14)), "{insp}");
    assert!((row["factor"].as_f64().unwrap() - 0.8).abs() < 0.002, "{row}");
    assert_eq!((row["weight"].as_f64(), row["since"].as_str()), (Some(1.0), Some("2027-06-01")), "{row}");
    // Auch die Stände der vier Dienste von vor ihrer Umstellung zählen nicht.
    db.batch(
        "INSERT INTO forecast_snapshots (forecast_date, target_date, slot_utc, layer, power_w, fetched_at)
           SELECT forecast_date, target_date, slot_utc, l, power_w, fetched_at FROM forecast_snapshots,
                  unnest(ARRAY['pvnode','solcast','vrm','forecast_solar']) l WHERE layer = 'open_meteo'",
    )
    .await
    .unwrap();
    for (basis, want) in [("2027-06-22", 1), ("2000-01-01", 5)] {
        db.batch(&format!("UPDATE pv_learning_basis SET at = '{basis}' WHERE key = 'services'")).await.unwrap();
        let rt = build(c.clone());
        rt.store.ensure_schema(db.clone()).await.unwrap();
        rt.pv.run_forecast().await.unwrap();
        let insp = rt.inspector.get_pv_providers(None, None).await;
        assert_eq!(insp["correction"].as_array().map(Vec::len), Some(want), "Basis {basis}: {insp}");
    }
    db.batch("DELETE FROM forecast_snapshots WHERE layer <> 'open_meteo'").await.unwrap();
    let mut off = c.clone();
    off["forecast"]["pv"]["correction"] = json!({ "biasEnabled": false });
    let plain = build(off);
    plain.store.ensure_schema(db.clone()).await.unwrap();
    plain.pv.run_forecast().await.unwrap();
    assert!((day(&state(&plain)) / raw - 1.0).abs() < 0.001, "abgeschaltet");

    // Heute kommt in den letzten drei Stunden nur halb so viel wie (gelernt korrigiert) vorhergesagt: 3000 W × 0,8 × 0,5.
    let past = format!(
        "SELECT t FROM generate_series('{}'::timestamptz, '{}'::timestamptz, interval '15 min') t",
        dvhub_forecast::js::iso(now - 3 * H),
        dvhub_forecast::js::iso(now - H / 4)
    );
    db.batch(&format!(
        "DELETE FROM pv_forecasts WHERE ts_utc < '{}';
         INSERT INTO pv_forecasts (model, ts_utc, power_w) SELECT 'open_meteo', t, 3000 FROM ({past}) p;
         INSERT INTO energy_slots_15m SELECT t, 'pv_total_w', 'local_live', 1200 / 4000.0, 'kWh' FROM ({past}) p",
        dvhub_forecast::js::iso(now)
    ))
    .await
    .unwrap();
    let resp = rt.build_forecast_response().await;
    let meta = &resp["meta"]["pvCorrection"];
    assert_eq!(meta["stage"], "stage1", "{meta}");
    assert!((meta["factor"].as_f64().unwrap() - 0.5).abs() < 0.02, "{meta}");
    let at = |rows: &[Value], key: &str, w: &str| {
        rows.iter().find(|r| dvhub_forecast::js::ts_of(r.get(key)) == Some(now + H)).and_then(|r| r[w].as_f64()).unwrap()
    };
    let ratio = at(resp["pv"]["slots"].as_array().unwrap(), "start", "powerW") / at(&state(&rt), "ts_utc", "power_w");
    // Eine Stunde voraus ist die Kürzung halb abgeklungen (Halbwertszeit 2 h).
    assert!((ratio - (1.0 - 0.5 * 0.5_f64.sqrt())).abs() < 0.02, "{ratio}");
    // Seltene Abfrage (alle 120 s, je Probe höchstens 90 s angerechnet) ist keine Lücke: weiter kürzen.
    db.batch(&format!(
        r#"UPDATE energy_slots_15m SET meta_json = '{{"coverageS": 675, "samples": 8, "maxResS": 120}}' WHERE slot_start_utc >= '{}'"#,
        dvhub_forecast::js::iso(now - 3 * H)
    ))
    .await
    .unwrap();
    let rt = build(c.clone());
    rt.store.ensure_schema(db.clone()).await.unwrap();
    rt.pv.run_forecast().await.unwrap();
    let resp = rt.build_forecast_response().await;
    assert!(resp["meta"]["pvCorrection"]["factor"].as_f64().is_some_and(|f| f < 0.9), "{}", resp["meta"]["pvCorrection"]);
    // War DVhub in diesen Viertelstunden zeitweise aus, ist der Ertrag keine Messung: nichts kürzen.
    db.batch(&format!(
        r#"UPDATE energy_slots_15m SET meta_json = '{{"coverageS": 300, "samples": 60, "maxResS": 5}}' WHERE slot_start_utc >= '{}'"#,
        dvhub_forecast::js::iso(now - 3 * H)
    ))
    .await
    .unwrap();
    let rt = build(c.clone());
    rt.store.ensure_schema(db.clone()).await.unwrap();
    rt.pv.run_forecast().await.unwrap();
    let resp = rt.build_forecast_response().await;
    assert_eq!(resp["meta"]["pvCorrection"]["factor"].as_f64(), Some(1.0), "{}", resp["meta"]["pvCorrection"]);
}

#[test]
fn schnee_kommt_mit_dem_wetter() {
    use dvhub_forecast::weather_fetch::{add_snow, request_url, to_slot_start};
    assert!(request_url(Some(&json!(LAT)), Some(&json!(LON))).contains(",snowfall,snow_depth&"));
    let mut rows: Vec<Value> = (0..3).map(|i| json!({ "ts_utc": dvhub_forecast::js::iso(DAY + i * H) })).collect();
    add_snow(&mut rows, &json!({ "hourly": { "snowfall": [0.0, 1.5, 0.0], "snow_depth": [0.01, 0.02, 0.03] } }));
    let rows = to_slot_start(&rows);
    // Der Schneefall gilt wie die Einstrahlung für die Stunde davor, die Schneehöhe für den Zeitpunkt.
    assert_eq!((rows[0]["snowfall_cm"].as_f64(), rows[0]["snow_depth_cm"].as_f64()), (Some(1.5), Some(1.0)));
}

/// Stundenmittel (VRM) und Halbstundenmittel (Solcast) liegen nach der Umrechnung in Viertelstunden nicht mehr zu spät.
#[tokio::test]
async fn periodenmittel_ohne_versatz() {
    struct Fixed(Vec<Value>);
    #[async_trait]
    impl pf::PvProvider for Fixed {
        async fn fetch(&self) -> Result<Option<Vec<Value>>, String> {
            Ok(Some(self.0.clone()))
        }
    }
    for (name, step) in [("vrm", H), ("solcast", H / 2)] {
        let rows: Vec<Value> = (0..24 * H / step)
            .map(|i| {
                let t = DAY + i * step;
                let w = (0..30).map(|m| 8000.0 * mu(t + step * (2 * m + 1) / 60).max(0.0)).sum::<f64>() / 30.0;
                json!({ "ts_utc": dvhub_forecast::js::iso(t), "power_w": w })
            })
            .collect();
        let mut c = cfg(180);
        c["forecast"]["pv"]["model"] = json!(name);
        c["forecast"]["solcast"] = json!({ "apiKey": "x", "siteId": "y" });
        c["telemetry"] = json!({ "historyImport": { "enabled": true, "vrmToken": "x", "vrmPortalId": "1" } });
        let (env, _logs) = test_env(c, DAY);
        let store = Arc::new(ForecastStore::new(env.clone()));
        store.ensure_schema(Arc::new(Db::default())).await.unwrap();
        let fixed: Arc<dyn pf::PvProvider> = Arc::new(Fixed(rows));
        let p = match name {
            "vrm" => pf::PvProviders { vrm: Some(fixed), ..Default::default() },
            _ => pf::PvProviders { solcast: Some(fixed), ..Default::default() },
        };
        let state = Arc::new(Mutex::new(initial_forecast_state(0)));
        let forecast = pf::PvForecast::new(env, state.clone(), None, store, p);
        forecast.run_forecast().await.unwrap();
        let data = state.lock().unwrap().pointer("/pv/data").and_then(Value::as_array).cloned().unwrap_or_default();
        let late = (centre(&first_day(&data)) - noon()) * 60.0;
        println!("{name}: Schwerpunkt {late:+.1} min zum Sonnenhöchststand");
        assert!(late.abs() < 5.0, "{name}: {late}");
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

/// pvnode stempelt eine Viertelstunde mit ihrem Ende.
#[test]
fn zeitstempel_von_pvnode() {
    let slots = dvhub_forecast::pvnode_client::extract_values(
        &serde_json::json!({ "timezone": "UTC", "values": [{ "timestamp": "2027-01-15T10:15:00", "pv_power": 500 }] }),
    );
    assert_eq!(slots[0]["ts_utc"], "2027-01-15T10:00:00.000Z");
}

/// Nowcast-Anhebung: ab Werk aus; eingeschaltet zählt pvnode in den nächsten sechs Stunden zu 60 %.
#[tokio::test]
async fn nowcast_hebt_pvnode_in_den_naechsten_stunden() {
    use dvhub_forecast::env::Env;
    use dvhub_forecast::pv_forecast::PvProvider;
    struct Fest(f64);
    #[async_trait]
    impl PvProvider for Fest {
        async fn fetch(&self) -> Result<Option<Vec<Value>>, String> {
            let slot = |i: i64| json!({ "ts_utc": dvhub_forecast::js::iso(DAY + 8 * H + i * H / 4), "power_w": self.0 });
            Ok(Some((0..40).map(slot).collect()))
        }
    }
    let run = |boost: bool| async move {
        let env = Env::fixed(
            json!({ "forecast": { "enabled": true, "location": { "latitude": LAT, "longitude": LON },
                "pv": { "model": "auto", "totalKwp": 10, "correction": { "nowcastBoostEnabled": boost } },
                "pvnode": { "apiKey": "x", "siteId": "s" } } }),
            DAY + 9 * H,
        );
        let store = Arc::new(ForecastStore::new(env.clone()));
        store.ensure_schema(Arc::new(Db::default())).await.unwrap();
        let state = Arc::new(Mutex::new(initial_forecast_state(0)));
        let providers =
            pf::PvProviders { pvnode: Some(Arc::new(Fest(1000.0))), open_meteo: Some(Arc::new(Fest(3000.0))), ..Default::default() };
        pf::PvForecast::new(env, state.clone(), None, store, providers).run_forecast().await.unwrap();
        let data = state.lock().unwrap().pointer("/pv/data").and_then(Value::as_array).cloned().unwrap_or_default();
        let at = |h: i64| {
            let ts = dvhub_forecast::js::iso(DAY + h * H);
            data.iter()
                .find(|r| r["ts_utc"] == json!(ts) || r["ts"] == json!(ts))
                .and_then(|r| r["power_w"].as_f64().or(r["powerW"].as_f64()))
                .unwrap()
        };
        (at(10), at(16))
    };
    let (off, on) = (run(false).await, run(true).await);
    assert!((on.0 - 1800.0).abs() < 1.0, "60 % pvnode: {on:?}");
    assert!(off.0 > on.0, "ohne Schalter wiegt pvnode weniger: {off:?}");
    assert_eq!(off.1, on.1, "nach sechs Stunden gilt wieder die übliche Mischung");
}

/// Vorlauf-Stände: nur Tageslicht, je Viertelstunde die Vorläufe, für die der Stand zählt.
#[test]
fn vorlaeufe_eines_standes() {
    use dvhub_forecast::pv_vintages::rows_for;
    let slots: Vec<Value> = [DAY, DAY + 12 * H, DAY + 2 * 24 * H + 12 * H]
        .iter()
        .map(|t| json!({ "ts_utc": dvhub_forecast::js::iso(*t), "power_w": 1234.56 }))
        .collect();
    // Stand am 21.06. um 08:00 UTC.
    let rows = rows_for("pvnode", &slots, DAY + 8 * H, (LAT, LON), "UTC");
    assert_eq!(rows.len(), 2, "Mitternacht ist Nacht: {rows:?}");
    let keys = |i: usize| {
        rows[i]
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| !k.ends_with("_at") && k.as_str() != "layer" && k.as_str() != "slot_utc")
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
    };
    let set = |k: &[&str]| k.iter().map(|k| (*k).to_string()).collect::<std::collections::BTreeSet<_>>();
    // Heute Mittag, nach 06:00 entstanden: kein d0.
    assert_eq!(keys(0), set(&["i09", "i12", "r60", "r0"]));
    // Übermorgen: vor 06:00 des Tages selbst und des Vortags, nicht mehr vor 06:00 von vor zwei Tagen (heute 06:00).
    assert_eq!(keys(1), set(&["d0", "d1", "i09", "i12", "r60", "r0"]));
    assert_eq!(rows[0]["r0"], json!(1234.6));
}

/// Echte Datenbank: Ein späterer Stand überschreibt nur, wofür er zählt; Vergangenes in `pv_forecasts` bleibt stehen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg_attr(not(dvhub_test_pg), ignore = "braucht DVHUB_TEST_PG")]
async fn staende_und_vergangenes_bleiben() {
    let db = postgres("om_vorlauf").await;
    let (env, _logs) = test_env(cfg(180), DAY);
    let store = ForecastStore::new(env);
    store.ensure_schema(db.clone()).await.unwrap();
    store.ensure_vintage_schema().await.unwrap();
    let slot = "2027-06-21T12:00:00.000Z";
    store
        .upsert_vintages(&[json!({ "layer": "pvnode", "slot_utc": slot, "d1": 100, "r0": 100, "r0_issued_at": "2027-06-20T05:00:00Z" })])
        .await
        .unwrap();
    store
        .upsert_vintages(&[json!({ "layer": "pvnode", "slot_utc": slot, "r0": 200, "r0_issued_at": "2027-06-21T11:00:00Z" })])
        .await
        .unwrap();
    let r = db.query("SELECT concat_ws(' ', d1::text, r0::text) AS x FROM pv_forecast_vintages", &[]).await.unwrap();
    assert_eq!(r.rows[0]["x"], json!("100 200"));
    // Derselbe Wert mit neuem Stand schreibt nichts neu (SD-Karte); gemessen an 2700 Zeilen.
    let rows = |issued: &str, w: i64| -> Vec<Value> {
        (0..2700)
            .map(|i| {
                json!({ "layer": "solcast", "slot_utc": dvhub_forecast::js::iso(DAY + i * H / 4), "d1": w, "r60": w, "r0": w,
                "r60_issued_at": issued, "r0_issued_at": issued })
            })
            .collect()
    };
    let wal = async || {
        let r = db.query("SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '0/0')::float8 AS x", &[]).await.unwrap();
        r.rows[0]["x"].as_f64().unwrap()
    };
    let versions = async || {
        let r = db
            .query("SELECT string_agg(xmin::text, ',' ORDER BY slot_utc) AS x FROM pv_forecast_vintages WHERE layer = 'solcast'", &[])
            .await;
        r.unwrap().rows[0]["x"].clone()
    };
    store.upsert_vintages(&rows("2027-05-31T05:00:00Z", 100)).await.unwrap();
    let before = versions().await;
    let start = wal().await;
    store.upsert_vintages(&rows("2027-05-31T06:00:00Z", 100)).await.unwrap();
    println!("unverändert: {} Byte WAL", wal().await - start);
    assert_eq!(versions().await, before, "keine Zeile neu geschrieben");
    let start = wal().await;
    store.upsert_vintages(&rows("2027-05-31T07:00:00Z", 101)).await.unwrap();
    println!("geändert: {} Byte WAL", wal().await - start);
    assert_ne!(versions().await, before);
    db.batch("DELETE FROM pv_forecast_vintages WHERE layer = 'solcast'").await.unwrap();
    store.prune_vintages("2027-07-01T00:00:00Z").await.unwrap();
    assert!(db.query("SELECT 1 AS x FROM pv_forecast_vintages", &[]).await.unwrap().rows.is_empty());
    // Vergangene und künftige Viertelstunde, je zweimal geschrieben.
    let row = |t: &str, w: i64| json!({ "model": "pvnode", "ts_utc": t, "power_w": w });
    for w in [1, 2] {
        store.insert_pv_forecast_batch(&[row("2020-06-21T12:00:00Z", w), row("2099-06-21T12:00:00Z", w)]).await.unwrap();
    }
    let r = db.query("SELECT power_w::int::text AS x FROM pv_forecasts WHERE model = 'pvnode' ORDER BY ts_utc", &[]).await.unwrap();
    assert_eq!(r.rows.iter().map(|r| r["x"].clone()).collect::<Vec<_>>(), vec![json!("1"), json!("2")]);
}

/// Echte Datenbank: Kappt nur ein Regler, zählen seine Viertelstunden als begrenzt, auch wenn die Summe rund bleibt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg_attr(not(dvhub_test_pg), ignore = "braucht DVHUB_TEST_PG")]
async fn ein_gekappter_regler_wird_nicht_gelernt() {
    use dvhub_forecast::pv_learning::PvLearning;
    let db = postgres("om_regler").await;
    db.batch(
        "CREATE TABLE energy_slots_15m (series_key TEXT, source_kind TEXT, slot_start_utc TIMESTAMPTZ, value_num DOUBLE PRECISION,
           unit TEXT, sample_count INTEGER, resolution_seconds INTEGER, quality TEXT, meta_json JSONB)",
    )
    .await
    .unwrap();
    let (env, _logs) = test_env(cfg(180), DAY);
    let store = Arc::new(ForecastStore::new(env.clone()));
    store.ensure_schema(db.clone()).await.unwrap();
    store.ensure_weather_basis().await.unwrap();
    // Gestern: Regler 1 steht zwei Stunden bei 2400 W, die Summe steigt und fällt mit Regler 2.
    db.batch(
        "INSERT INTO energy_slots_15m (series_key, source_kind, slot_start_utc, value_num, unit)
         SELECT k, 'local_live', TIMESTAMPTZ '2027-06-20 10:00Z' + i * INTERVAL '15 minutes',
                CASE k WHEN 'pv_mppt_1_w' THEN 2400 WHEN 'pv_mppt_2_w' THEN 1000 + 200 * i ELSE 3400 + 200 * i END, 'W'
         FROM generate_series(0, 7) i, unnest(ARRAY['pv_mppt_1_w', 'pv_mppt_2_w', 'pv_total_w']) k",
    )
    .await
    .unwrap();
    let hit = PvLearning::new(env, Arc::clone(&store)).controller_plateaus(DAY - 2 * 24 * H).await.unwrap();
    // Nur Regler 1 ist flach: seine acht Viertelstunden.
    let want: std::collections::HashSet<i64> = (0..8).map(|i| DAY - 24 * H + 10 * H + i * H / 4).collect();
    assert_eq!(hit, want);
}

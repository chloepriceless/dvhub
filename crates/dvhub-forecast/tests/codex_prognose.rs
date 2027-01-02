//! Prüfbefunde zu `crates/dvhub-forecast`: je Befund ein Test über den echten Weg
//! (Dienst, Zeitgeber-Eingang, Ablage-Attrappe, Zustand), ohne Netz und ohne echte Datenbank.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use async_trait::async_trait;
use dvhub_forecast::env::{DbFn, Env, initial_forecast_state};
use dvhub_forecast::fetch::{Fetch, Redirecting, Request, Response, ScriptedFetch};
use dvhub_forecast::mqtt_weather::{MqttWeather, WeatherSink};
use dvhub_forecast::pv_forecast as pf;
use dvhub_forecast::sql::{DbError, DbResult, Rows, Sql};
use dvhub_forecast::vrm_forecast as vf;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use support::*;

const NOW: i64 = 1_796_749_200_000; // 2026-12-08 17:00:00 UTC

// ── PV-Prognose: Attrappen ──────────────────────────────────────────────────────────────────────────────────────

struct Rows_(Mutex<Vec<Value>>);
#[async_trait]
impl pf::PvProvider for Rows_ {
    async fn fetch(&self) -> Result<Option<Vec<Value>>, String> {
        Ok(Some(self.0.lock().unwrap().clone()))
    }
}

struct NoStore;
#[async_trait]
impl pf::PvStore for NoStore {
    async fn get_forecast_accuracy_row(&self, _d: &str) -> Option<Result<Option<Value>, String>> {
        None
    }
    async fn get_latest_accuracy_row(&self) -> Option<Result<Option<Value>, String>> {
        None
    }
    async fn insert_pv_forecast_batch(&self, _r: &[Value]) -> Result<(), String> {
        Ok(())
    }
    async fn get_latest_weather(&self, _s: &str, _e: &str) -> Result<Vec<Value>, String> {
        Ok(Vec::new())
    }
}

struct Layers(Mutex<Vec<Value>>);
#[async_trait]
impl pf::SnapshotSink for Layers {
    async fn write_snapshot(&self, layers: Value) -> Result<(), String> {
        self.0.lock().unwrap().push(layers);
        Ok(())
    }
}

fn no_providers() -> pf::PvProviders {
    pf::PvProviders { pvnode: None, solcast: None, vrm: None, forecast_solar: None, open_meteo: None, pvlib: None }
}

fn iso(ms: i64) -> String {
    dvhub_forecast::js::iso(ms)
}

fn open_meteo_cfg() -> Value {
    json!({ "forecast": { "location": { "latitude": 52.5, "longitude": 13.4 }, "pv": { "totalKwp": 10 } } })
}

fn pv_data(state: &Arc<Mutex<Value>>) -> Vec<Value> {
    state.lock().unwrap().pointer("/pv/data").and_then(Value::as_array).cloned().unwrap_or_default()
}

/// P1 „bis zu 75 % zu wenig Energie“: Node zählt jeden veröffentlichten Wert 15 min lang. Ein einzelner Dienst mit
/// Stundenwerten (2 000 W) muss deshalb als Viertelstundenreihe erscheinen, sonst sind es nur ein Viertel der Energie.
#[tokio::test]
async fn einzelner_dienst_wird_als_viertelstundenreihe_veroeffentlicht() {
    let (env, _logs) = test_env(open_meteo_cfg(), NOW);
    let hourly: Vec<Value> = (0..4).map(|i| json!({ "ts_utc": iso(NOW + i * 3_600_000), "power_w": 2000 })).collect();
    let mut p = no_providers();
    p.open_meteo = Some(Arc::new(Rows_(Mutex::new(hourly))));
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let pv = pf::PvForecast::new(env, Arc::clone(&state), None, Arc::new(NoStore), p);
    pv.run_forecast().await.unwrap();
    let data = pv_data(&state);
    assert_eq!(state.lock().unwrap().pointer("/pv/model"), Some(&json!("open_meteo")));
    // 3 h Spanne = 13 Viertelstunden zu je 2 000 W (statt 4 Stundenwerte, die als je 15 min gezählt würden).
    assert_eq!(data.len(), 13, "{data:?}");
    assert!(data.iter().all(|r| r["power_w"] == json!(2000)));
    let kwh: f64 = data.iter().map(|r| r["power_w"].as_f64().unwrap() * 0.25 / 1000.0).sum();
    assert!((kwh - 6.5).abs() < 1e-9, "{kwh}");
}

/// P1 „Jahr 9999“: ein Ausreißer-Zeitpunkt darf nicht zu Millionen Viertelstunden führen.
#[tokio::test]
async fn ausreisser_zeitstempel_wird_nicht_aufgefuellt() {
    let (env, _logs) = test_env(open_meteo_cfg(), NOW);
    let rows = vec![
        json!({ "ts_utc": iso(NOW), "power_w": 1000 }),
        json!({ "ts_utc": "2060-01-01T00:00:00.000Z", "power_w": 1000 }), // 9999 würde 280 Mio. Zeilen erzeugen
    ];
    let mut p = no_providers();
    p.open_meteo = Some(Arc::new(Rows_(Mutex::new(rows))));
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let pv = pf::PvForecast::new(env, Arc::clone(&state), None, Arc::new(NoStore), p);
    let sink = Arc::new(Layers(Mutex::new(Vec::new())));
    pv.set_snapshots(sink.clone());
    pv.run_forecast().await.unwrap();
    let layers = sink.0.lock().unwrap();
    let n = layers[0]["open_meteo"].as_array().unwrap().len();
    assert!(n <= 2, "{n} Viertelstunden aus zwei Punkten");
    assert!(pv_data(&state).len() <= 2);
}

/// P2 „zeitlich verschobene Leistung“: gleiche Länge, gleicher Start, gleiche Summe – aber andere Verteilung.
#[tokio::test]
async fn pvnode_nachzug_erkennt_verschobene_leistung() {
    let cfg = json!({ "forecast": { "pvnode": { "apiKey": "k", "siteId": "s" } } });
    let (env, _logs) = test_env(cfg, NOW);
    let make = |a: i64, b: i64| vec![json!({ "ts_utc": iso(NOW), "power_w": a }), json!({ "ts_utc": iso(NOW + 900_000), "power_w": b })];
    let prov = Arc::new(Rows_(Mutex::new(make(3000, 1000))));
    let mut p = no_providers();
    p.pvnode = Some(prov.clone());
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let pv = pf::PvForecast::new(env, Arc::clone(&state), None, Arc::new(NoStore), p);
    pv.run_forecast().await.unwrap();
    assert_eq!(pv_data(&state)[0]["power_w"], json!(3000));
    *prov.0.lock().unwrap() = make(1000, 3000);
    pv.refresh_pvnode_only().await.unwrap();
    let d = pv_data(&state);
    assert_eq!((d[0]["power_w"].clone(), d[1]["power_w"].clone()), (json!(1000), json!(3000)), "{d:?}");
}

/// P1 „Kaltstart ohne VRM-Werte“: nach dem ersten VRM-Import rechnet die PV-Prognose noch einmal.
#[tokio::test]
async fn pv_prognose_rechnet_nach_dem_ersten_vrm_import_neu() {
    let cfg = json!({ "telemetry": { "historyImport": { "enabled": true, "vrmPortalId": "1", "vrmToken": "t" } } });
    let (env, _logs) = test_env(cfg, NOW);
    let prov = Arc::new(Rows_(Mutex::new(Vec::new()))); // erster Lauf: VRM-Tabelle leer
    let mut p = no_providers();
    p.vrm = Some(prov.clone());
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let pv = pf::PvForecast::new(env, Arc::clone(&state), None, Arc::new(NoStore), p);
    pv.run_forecast().await.unwrap();
    assert!(pv_data(&state).is_empty());
    *prov.0.lock().unwrap() = vec![json!({ "ts_utc": iso(NOW), "power_w": 1500 })];
    pv.rerun_after_vrm_import().await;
    assert_eq!(pv_data(&state).len(), 1);
}

// ── Forecast.Solar: Zeitzone der Anlage ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn forecast_solar_liest_ortszeit_in_der_zone_der_anlage() {
    let cfg = json!({
        "schedule": { "timezone": "Europe/London" },
        "forecast": { "location": { "latitude": 51.5, "longitude": -0.1 }, "pv": { "totalKwp": 5, "tiltDeg": 30, "azimuthDeg": 180 } }
    });
    let (env, _logs) = test_env(cfg, NOW);
    let store = test_store(&env, RecordSql::with(vec![])).await;
    let body = json!({ "result": { "watts": { "2026-06-01 12:00:00": 1000, "2026-06-01T12:00:00+02:00": 500 } } });
    let fetch = Arc::new(ScriptedFetch::always(Response::json(200, &body)));
    let fs = dvhub_forecast::forecast_solar::ForecastSolar::new(env, fetch, store);
    let slots = fs.fetch_forecast().await.unwrap();
    // London im Sommer = UTC+1 → 12:00 Ortszeit = 11:00 UTC; ein ausdrücklicher Versatz gilt unverändert.
    // Also eine Stunde von 500 W (10:00 UTC) auf 1000 W (11:00 UTC), als Mittel je Viertelstunde.
    let got: Vec<(&str, f64)> = slots.iter().filter_map(|s| Some((s["ts_utc"].as_str()?, s["power_w"].as_f64()?))).collect();
    assert_eq!(got.first(), Some(&("2026-06-01T10:00:00.000Z", 562.5)), "{slots:?}");
    assert_eq!(got.last(), Some(&("2026-06-01T10:45:00.000Z", 937.5)), "{slots:?}");
}

// ── VRM ─────────────────────────────────────────────────────────────────────────────────────────────────────────

async fn vrm_with(cfg: Value, now: i64, sql: Arc<RecordSql>, fetch: Arc<ScriptedFetch>) -> Arc<vf::VrmForecast> {
    let (env, _l) = test_env(cfg, now);
    let s2 = Arc::clone(&sql);
    let db: DbFn = Arc::new(move || Some(s2.clone() as Arc<dyn Sql>));
    let store = test_store(&env, RecordSql::with(vec![])).await;
    vf::VrmForecast::new(
        env,
        Arc::clone(&db),
        store,
        fetch,
        Arc::new(Mutex::new(initial_forecast_state(0))),
        Arc::new(vf::NumericSiteOnly),
        Arc::new(vf::DbPointsSink(db, dvhub_forecast::forecast::no_slot_store())),
    )
}

fn vrm_cfg(tz: Option<&str>) -> Value {
    let mut c = json!({ "telemetry": { "historyImport": { "enabled": true, "vrmPortalId": "123456", "vrmToken": "tok" } } });
    if let Some(z) = tz {
        c["schedule"] = json!({ "timezone": z });
    }
    c
}

/// P1 „doppelt gespeichert“: die Tagesgrenzen kommen aus der Anlagenzone, nicht aus der Umgebungsvariable `TZ`.
#[tokio::test]
async fn vrm_tagesgrenzen_aus_der_anlagenzone() {
    let now = 1_781_524_800_000; // 2026-06-15 12:00 UTC
    let fetch = Arc::new(ScriptedFetch::always(Response::json(200, &json!({ "success": true, "records": {} }))));
    let vrm = vrm_with(vrm_cfg(Some("Europe/London")), now, RecordSql::with(vec![]), Arc::clone(&fetch)).await;
    vrm.fetch_vrm_forecast().await;
    // 15.06. 00:00 London (Sommerzeit) = 14.06. 23:00 UTC
    assert!(fetch.calls()[0].url.contains("start=1781478000&"), "{}", fetch.calls()[0].url);
}

/// P2 Zeitumstellung: am 25.10.2026 00:30 (noch Sommerzeit) ist „morgen“ der 26.10.
#[tokio::test]
async fn vrm_morgen_ist_ein_kalendertag_auch_bei_zeitumstellung() {
    let now = 1_792_881_000_000; // 2026-10-24 22:30 UTC = 25.10. 00:30 Berlin
    let rows = vec![
        json!({ "forecast_type": "solar_yield", "day_local": "2026-10-25", "kwh": 3, "slots": 96 }),
        json!({ "forecast_type": "solar_yield", "day_local": "2026-10-26", "kwh": 5, "slots": 96 }),
    ];
    let sql = RecordSql::with(vec![("FROM vrm_forecasts", rows)]);
    let fetch = Arc::new(ScriptedFetch::new(|_, _| panic!("kein Abruf")));
    let vrm = vrm_with(vrm_cfg(None), now, sql, fetch).await;
    let t = vrm.read_daily_totals(now, "Europe/Berlin").await.unwrap();
    assert_eq!(t["today"]["pvKwh"], json!(3));
    assert_eq!(t["tomorrow"]["pvKwh"], json!(5), "{t}");
}

/// P1 „Kaltstart“ (Verdrahtung): der Rückruf läuft einmal nach dem ersten Abruf mit Daten.
#[tokio::test]
async fn vrm_meldet_den_ersten_import_einmal() {
    let body = json!({ "success": true, "records": { "solar_yield_forecast": [[NOW + 3_600_000, 1234.5]] } });
    let fetch = Arc::new(ScriptedFetch::always(Response::json(200, &body)));
    let vrm = vrm_with(vrm_cfg(None), NOW, RecordSql::with(vec![]), fetch).await;
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = Arc::clone(&n);
    vrm.on_first_import(Arc::new(move || {
        n2.fetch_add(1, Ordering::SeqCst);
    }));
    vrm.fetch_vrm_forecast().await;
    vrm.fetch_vrm_forecast().await;
    assert_eq!(n.load(Ordering::SeqCst), 1);
}

// ── Abruf: X-Authorization bei Ursprungswechsel ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn umleitung_zu_fremdem_ursprung_laesst_das_vrm_token_zurueck() {
    let inner = ScriptedFetch::new(|_, n| {
        if n == 1 { Ok(Response::new(302, "").with_header("location", "https://fremd.example/x")) } else { Ok(Response::new(200, "{}")) }
    });
    let calls = Arc::clone(&inner.calls);
    let f = Redirecting(inner);
    let req = Request::get("https://vrmapi.victronenergy.com/v2/x", 5_000).header("x-authorization", "Token geheim").follow();
    f.fetch(req).await.unwrap();
    let c = calls.lock().unwrap();
    assert_eq!(c.len(), 2);
    assert!(c[0].header_value("x-authorization").is_some());
    assert!(c[1].header_value("x-authorization").is_none(), "Token an fremden Ursprung gesendet");
}

// ── pvnode: Anlagenwechsel ──────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn pvnode_wechsel_der_site_id_verwirft_den_zwischenspeicher() {
    let cfg = Arc::new(Mutex::new(json!({ "forecast": { "pvnode": { "apiKey": "k", "siteId": "A", "plan": "free" } } })));
    let c2 = Arc::clone(&cfg);
    let env = Env {
        get_cfg: Arc::new(move || c2.lock().unwrap().clone()),
        now: Arc::new(|| NOW),
        log: Arc::new(|_, _, _| {}),
        mqtt_tunnel: io_tunnel(),
    };
    let store = test_store(&env, RecordSql::with(vec![])).await;
    let fetch = Arc::new(ScriptedFetch::new(|r, _| {
        let p = if r.url.contains("/forecast/A") { 1000 } else { 2000 };
        Ok(Response::json(200, &json!({ "timezone": "UTC", "values": [{ "timestamp": "2026-12-08T18:00:00Z", "pv_power": p }] })))
    }));
    let mut c = dvhub_forecast::pvnode_client::PvnodeClient::new(env, fetch.clone(), store, None);
    c.retry_base_ms = 0;
    let a = c.fetch_forecast().await.unwrap().unwrap();
    assert_eq!(a[0]["power_w"], json!(1000));
    cfg.lock().unwrap()["forecast"]["pvnode"]["siteId"] = json!("B");
    let b = c.fetch_forecast().await.unwrap().unwrap();
    assert_eq!(b[0]["power_w"], json!(2000), "Prognose der alten Anlage wiederverwendet");
}

// ── Genauigkeit: Datenbankfehler dürfen nichts überschreiben ────────────────────────────────────────────────────

struct FailActuals {
    calls: Mutex<Vec<String>>,
}
#[async_trait]
impl Sql for FailActuals {
    async fn query(&self, sql: &str, _p: &[Value]) -> DbResult<Rows> {
        self.calls.lock().unwrap().push(sql.to_string());
        if sql.contains("energy_slots_15m") { Err(DbError::msg("Verbindung weg")) } else { Ok(Rows::default()) }
    }
    async fn batch(&self, _s: &str) -> DbResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn abfragefehler_ueberschreibt_vorhandene_tageswerte_nicht() {
    let (env, _l) = test_env(json!({}), NOW);
    let sql = Arc::new(FailActuals { calls: Mutex::new(Vec::new()) });
    let store = Arc::new(dvhub_forecast::forecast_store::ForecastStore::new(env.clone()));
    store.ensure_schema(sql.clone()).await.unwrap();
    let t = dvhub_forecast::accuracy_tracker::AccuracyTracker::new(env, store, Arc::new(|| true), Arc::new(|_, _| {}));
    let r = t.evaluate_and_write("2026-12-07").await;
    assert!(r.is_err(), "Abfragefehler muss als Fehler zurückkommen");
    assert!(!sql.calls.lock().unwrap().iter().any(|s| s.contains("INSERT INTO forecast_accuracy")), "UPSERT trotz Fehler");
}

// ── Wetter-Fehler im Status ─────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn wetterfehler_wird_veroeffentlicht() {
    let cfg = json!({ "forecast": { "location": { "latitude": 52.5, "longitude": 13.4 } } });
    let (env, _l) = test_env(cfg, NOW);
    let store = test_store(&env, RecordSql::with(vec![])).await;
    let fetch = Arc::new(ScriptedFetch::new(|_, _| Ok(Response::new(500, ""))));
    let bumps = Arc::new(AtomicUsize::new(0));
    let b2 = Arc::clone(&bumps);
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let w = dvhub_forecast::weather_fetch::WeatherFetch::new(
        env,
        fetch,
        store,
        Arc::clone(&state),
        Arc::new(move || {
            b2.fetch_add(1, Ordering::SeqCst);
        }),
    );
    w.fetch_weather().await;
    assert!(state.lock().unwrap().pointer("/weather/error").is_some_and(|e| !e.is_null()));
    assert_eq!(bumps.load(Ordering::SeqCst), 1, "Fehler nicht an die Status-API veröffentlicht");
}

// ── MQTT-Wetter ─────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct Rec {
    weather: AtomicUsize,
    observed: AtomicUsize,
}
#[async_trait]
impl WeatherSink for Rec {
    async fn insert_weather(&self, _r: &Value) -> Result<(), String> {
        self.weather.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn insert_observed_weather_batch(&self, rows: &[Value]) -> Option<Result<(), String>> {
        self.observed.fetch_add(rows.len(), Ordering::SeqCst);
        Some(Ok(()))
    }
}

fn mqtt_env(clock: Arc<AtomicI64>) -> Env {
    let cfg = json!({ "forecast": { "weather": { "provider": "mqtt", "mqtt": { "brokerUrl": "mqtt://127.0.0.1:1" } } } });
    Env {
        get_cfg: Arc::new(move || cfg.clone()),
        now: Arc::new(move || clock.load(Ordering::SeqCst)),
        log: Arc::new(|_, _, _| {}),
        mqtt_tunnel: io_tunnel(),
    }
}

fn mqtt_dienst() -> (Arc<MqttWeather>, Arc<Rec>, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(NOW));
    let rec = Arc::new(Rec::default());
    let w = MqttWeather::new(mqtt_env(Arc::clone(&clock)), rec.clone(), Arc::new(Mutex::new(initial_forecast_state(0))), Arc::new(|| {}));
    (w, rec, clock)
}

/// P1 „erfundene Einstrahlungsmessungen“: ein seit Stunden nicht erneuerter Wert wird nicht mehr als Messung abgelegt.
#[tokio::test]
async fn mqtt_alte_messwerte_werden_nicht_als_messung_abgelegt() {
    let (w, rec, _clock) = mqtt_dienst();
    assert_eq!(w.ingest(Some("weather4lox/cur_sr"), Some(&json!("800"))), Some("cur_sr".into()));
    w.flush().await;
    assert_eq!(rec.observed.load(Ordering::SeqCst), 1);
    w.advance_age_clock(3 * 3_600_000); // Sensor/Broker seit 3 h still
    w.flush().await;
    assert_eq!(rec.observed.load(Ordering::SeqCst), 1, "alter Wert erneut als Messung geschrieben");
}

/// P2 „unveränderte Prognosen jede Minute neu“.
#[tokio::test]
async fn mqtt_unveraenderte_prognose_wird_nicht_neu_geschrieben() {
    let (w, rec, clock) = mqtt_dienst();
    let date = (NOW as f64 / 1000.0 - dvhub_forecast::mqtt_weather::LOXONE_EPOCH_OFFSET_S).to_string();
    w.ingest(Some("weather4lox/hfc1_date"), Some(&json!(date)));
    w.ingest(Some("weather4lox/hfc1_sr"), Some(&json!("300")));
    let next = (date.parse::<f64>().unwrap() + 3600.0).to_string();
    w.ingest(Some("weather4lox/hfc2_date"), Some(&json!(next)));
    w.ingest(Some("weather4lox/hfc2_sr"), Some(&json!("300")));
    w.flush().await;
    assert_eq!(rec.weather.load(Ordering::SeqCst), 2);
    clock.fetch_add(60_000, Ordering::SeqCst);
    w.flush().await;
    assert_eq!(rec.weather.load(Ordering::SeqCst), 2, "gleiche Zeile erneut geschrieben");
    w.ingest(Some("weather4lox/hfc2_sr"), Some(&json!("310")));
    w.flush().await;
    assert_eq!(rec.weather.load(Ordering::SeqCst), 4, "geänderte Zeile muss geschrieben werden");
}

/// P2 „Puffer wächst unbegrenzt“.
#[tokio::test]
async fn mqtt_unbekannte_topics_belegen_keinen_speicher() {
    let (w, _rec, _c) = mqtt_dienst();
    for i in 0..1000 {
        w.ingest(Some(&format!("weather4lox/muell_{i}")), Some(&json!("1")));
    }
    w.ingest(Some("weather4lox/hfc49_sr"), Some(&json!("1"))); // hinter dem Horizont von 48 Stunden
    w.ingest(Some("weather4lox/hfc48_sr"), Some(&json!("1")));
    let n = w.raw_snapshot().as_object().unwrap().len();
    assert_eq!(n, 1, "{n}");
}

#[test]
fn mqtt_url_zugangsdaten_wie_mqtt_js() {
    use dvhub_forecast::mqtt_weather::{redact_url_credentials, url_credentials};
    assert_eq!(url_credentials("mqtt://wetter:geheim@example:1883"), Some(("wetter".into(), Some("geheim".into()))));
    assert_eq!(url_credentials("mqtt://wetter@host"), Some(("wetter".into(), None)));
    assert_eq!(url_credentials("mqtt://a:b%40c@example"), Some(("a".into(), Some("b@c".into()))));
    assert_eq!(url_credentials("mqtt://host:1883"), None);
    assert_eq!(redact_url_credentials("Missing: mqtt://u:pw@127.0.0.1:70000 fertig"), "Missing: mqtt://***@127.0.0.1:70000 fertig");
}

/// P1 „fremde Zugangsdaten“ und „Passwort im Protokoll“ über den echten Start-Weg.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtt_start_nutzt_url_zugangsdaten_und_loggt_sie_nie() {
    use tokio::io::AsyncReadExt;
    // 1) Der Wetterbroker (Attrappe) bekommt die Zugangsdaten aus seiner URL, nicht die des Hauptbrokers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let got = Arc::new(Mutex::new(Vec::<u8>::new()));
    let g2 = Arc::clone(&got);
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 512];
            if let Ok(n) = s.read(&mut buf).await {
                g2.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        }
    });
    let logs = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let l2 = Arc::clone(&logs);
    let cfg = json!({
        "mqtt": { "username": "haupt", "password": "geheim1" },
        "forecast": { "weather": { "provider": "mqtt", "mqtt": { "brokerUrl": format!("mqtt://wetter:wettergeheim@127.0.0.1:{port}") } } }
    });
    let env = Env {
        get_cfg: Arc::new(move || cfg.clone()),
        now: Arc::new(|| NOW),
        log: Arc::new(move |e, d, _| l2.lock().unwrap().push((e.to_string(), d))),
        mqtt_tunnel: io_tunnel(),
    };
    let w = MqttWeather::new(env, Arc::new(Rec::default()), Arc::new(Mutex::new(initial_forecast_state(0))), Arc::new(|| {}));
    w.start();
    for _ in 0..100 {
        if !got.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    w.close();
    let bytes = got.lock().unwrap().clone();
    let has = |needle: &str| bytes.windows(needle.len()).any(|x| x == needle.as_bytes());
    assert!(has("wetter") && has("wettergeheim"), "URL-Zugangsdaten fehlen im CONNECT");
    assert!(!has("haupt") && !has("geheim1"), "Zugangsdaten des Hauptbrokers an den Wetterbroker gesendet");

    // 2) Ungültiger Port: der Fehlertext im Protokoll enthält kein Passwort.
    let logs2 = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let l3 = Arc::clone(&logs2);
    let cfg2 =
        json!({ "forecast": { "weather": { "provider": "mqtt", "mqtt": { "brokerUrl": "mqtt://wetter:wettergeheim@127.0.0.1:70000" } } } });
    let env2 = Env {
        get_cfg: Arc::new(move || cfg2.clone()),
        now: Arc::new(|| NOW),
        log: Arc::new(move |e, d, _| l3.lock().unwrap().push((e.to_string(), d))),
        mqtt_tunnel: io_tunnel(),
    };
    let w2 = MqttWeather::new(env2, Arc::new(Rec::default()), Arc::new(Mutex::new(initial_forecast_state(0))), Arc::new(|| {}));
    w2.start();
    for _ in 0..100 {
        if logs2.lock().unwrap().iter().any(|(e, _)| e == "mqtt_weather_start_error") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    w2.close();
    let all = format!("{:?}", logs2.lock().unwrap());
    assert!(all.contains("mqtt_weather_start_error"), "{all}");
    assert!(!all.contains("wettergeheim"), "Passwort im Protokoll: {all}");
    drop(logs);
}

// ── Issue #36: pvlib im Ensemble ────────────────────────────────────────────────────────────────────────────────

struct FixedPvlib(Vec<Value>);
#[async_trait]
impl pf::PvlibEngine for FixedPvlib {
    async fn call(&self, _input: &Value) -> Result<Option<Vec<Value>>, String> {
        Ok(Some(self.0.clone()))
    }
}

struct RecStore(Mutex<Vec<Value>>);
#[async_trait]
impl pf::PvStore for RecStore {
    async fn get_forecast_accuracy_row(&self, _d: &str) -> Option<Result<Option<Value>, String>> {
        None
    }
    async fn get_latest_accuracy_row(&self) -> Option<Result<Option<Value>, String>> {
        None
    }
    async fn insert_pv_forecast_batch(&self, r: &[Value]) -> Result<(), String> {
        self.0.lock().unwrap().extend(r.iter().cloned());
        Ok(())
    }
    async fn get_latest_weather(&self, _s: &str, _e: &str) -> Result<Vec<Value>, String> {
        Ok(Vec::new())
    }
}

/// #36: Im Ensemble (pvlib + VRM) schreibt pvlib keine eigenen Zeilen; der Leitstand liest die Einzelkurve je Modell
/// aus `pv_forecasts`, also fehlten Tages-Peak, kWh, Zeit und Kurve von pvlib.
#[tokio::test]
async fn ensemble_mit_pvlib_speichert_pvlibs_eigene_zeilen() {
    let cfg = json!({
        "forecast": { "location": { "latitude": 48.15, "longitude": 9.48 },
            "pv": { "configLevel": "simple", "totalKwp": 10, "tiltDeg": 35, "azimuthDeg": 180, "model": "both" } },
        "telemetry": { "historyImport": { "enabled": true, "vrmPortalId": "1", "vrmToken": "t" } }
    });
    let (env, _logs) = test_env(cfg, NOW);
    let pvlib = vec![json!({ "ts": iso(NOW), "power_w": 4000 }), json!({ "ts": iso(NOW + 900_000), "power_w": 4200 })];
    let vrm = vec![json!({ "ts_utc": iso(NOW), "power_w": 5000 }), json!({ "ts_utc": iso(NOW + 900_000), "power_w": 5400 })];
    let mut p = no_providers();
    p.pvlib = Some(Arc::new(FixedPvlib(pvlib)));
    p.vrm = Some(Arc::new(Rows_(Mutex::new(vrm))));
    let store = Arc::new(RecStore(Mutex::new(Vec::new())));
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let pv = pf::PvForecast::new(env, Arc::clone(&state), None, store.clone(), p);
    pv.run_forecast().await.unwrap();
    assert_eq!(state.lock().unwrap().pointer("/pv/model"), Some(&json!("combined")), "pvlib + VRM laufen über die Mischung");
    let rows = store.0.lock().unwrap();
    let own: Vec<&Value> = rows.iter().filter(|r| r["model"] == "pvlib").collect();
    assert_eq!(own.len(), 2, "{rows:?}");
    let first = own.iter().find(|r| r["ts_utc"] == json!(iso(NOW))).unwrap();
    assert_eq!(first["power_w"], json!(4000), "pvlibs eigener Wert, nicht der gemischte");
    assert_eq!(first["confidence"], json!(0.4));
}

#[tokio::test]
async fn vrm_tagessummen_in_der_anlagenzone() {
    // Helsinki 25.10. 00:30, Berlin noch 24.10. Über den Zeitwechsel 49 Stunden.
    let now = 1_792_877_400_000;
    let sql = RecordSql::with(vec![(
        "FROM vrm_forecasts",
        vec![
            json!({"forecast_type":"solar_yield","day_local":"2026-10-25","kwh":3,"slots":25}),
            json!({"forecast_type":"solar_yield","day_local":"2026-10-26","kwh":5,"slots":24}),
        ],
    )]);
    let fetch = Arc::new(ScriptedFetch::new(|_, _| panic!("kein Abruf")));
    let vrm = vrm_with(vrm_cfg(Some("Europe/Helsinki")), now, sql.clone(), fetch).await;
    let totals = vrm.read_daily_totals(now, "Europe/Helsinki").await.unwrap();
    assert_eq!(totals["today"]["pvKwh"], 3);
    assert_eq!(totals["tomorrow"]["pvKwh"], 5);
    assert_eq!(
        sql.calls_with("FROM vrm_forecasts"),
        vec![vec![json!("Europe/Helsinki"), json!("2026-10-24T21:00:00.000Z"), json!("2026-10-26T22:00:00.000Z")]]
    );
}

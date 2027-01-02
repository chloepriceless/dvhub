//! Forecast.Solar mit mehreren Dachflächen: je Fläche ein Abruf, Addition ohne Energieverlust, alle oder keine,
//! Kontingent (12 Abrufe je Stunde). Erfundener Ort (50 N, 10 O), nachgestellte Antworten, kein Netz.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::ensemble::resample_to_15min;
use dvhub_forecast::env::Env;
use dvhub_forecast::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_forecast::forecast_solar::{ForecastSolar, resolve_forecast_solar_params};
use dvhub_forecast::forecast_store::ForecastStore;
use dvhub_forecast::js;
use dvhub_forecast::pv_provider_setup::plan_pv_providers;
use dvhub_forecast::sql::{DbError, DbResult, Rows, Sql};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const NOW: i64 = 1_780_293_600_000; // 2026-06-01 06:00:00 UTC
const MIN: i64 = 60_000;
const BASE: &str = "https://api.forecast.solar/estimate/50/10";

fn strings_cfg(strings: &[(f64, f64, f64)]) -> Value {
    let total: f64 = strings.iter().map(|s| s.0).sum();
    let list: Vec<Value> = strings.iter().map(|(kwp, tilt, az)| json!({ "kwp": kwp, "tiltDeg": tilt, "azimuthDeg": az })).collect();
    json!({ "forecast": { "location": { "latitude": 50, "longitude": 10 },
                          "pv": { "configLevel": "detailed", "totalKwp": total, "strings": list } } })
}

fn north_south() -> Value {
    strings_cfg(&[(8.0, 40.0, 180.0), (4.0, 25.0, 0.0)])
}

/// Datenbank-Attrappe, die nur den Zwischenstand behält (überlebt „Neustarts“).
#[derive(Default)]
struct MemSql {
    state: Mutex<Option<String>>,
    pv_rows: Mutex<Vec<Value>>,
    /// So viele Lesezugriffe auf den Zwischenstand scheitern noch.
    read_errors: AtomicUsize,
}

#[async_trait::async_trait]
impl Sql for MemSql {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        if sql.contains("INSERT INTO forecast_solar_state") {
            *self.state.lock().unwrap() = params[0].as_str().map(String::from);
        } else if sql.contains("FROM forecast_solar_state") {
            if self.read_errors.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                return Err(DbError::msg("canceling statement due to statement timeout"));
            }
            if let Some(s) = self.state.lock().unwrap().clone() {
                let row = json!({ "state": s }).as_object().cloned().unwrap();
                return Ok(Rows { rows: vec![row], row_count: 1 });
            }
        } else if sql.contains("INSERT INTO pv_forecasts") {
            self.pv_rows.lock().unwrap().extend(params.chunks(5).map(|c| json!({ "ts_utc": c[1], "power_w": c[2] })));
        }
        Ok(Rows::default())
    }
    async fn batch(&self, _sql: &str) -> DbResult<()> {
        Ok(())
    }
}

struct Lab {
    cfg: Arc<Mutex<Value>>,
    now: Arc<AtomicI64>,
    sql: Arc<MemSql>,
    logs: Arc<Mutex<Vec<String>>>,
    fetch: Arc<ScriptedFetch>,
}

type Handler = dyn Fn(&str, usize) -> Result<Response, FetchError> + Send + Sync;

impl Lab {
    fn new(cfg: Value, handler: Box<Handler>) -> Self {
        Self {
            cfg: Arc::new(Mutex::new(cfg)),
            now: Arc::new(AtomicI64::new(NOW)),
            sql: Arc::default(),
            logs: Arc::default(),
            fetch: Arc::new(ScriptedFetch::new(move |r, n| handler(&r.url, n))),
        }
    }
    /// Neuer Dienst über derselben Datenbank = Neustart.
    async fn start(&self) -> ForecastSolar {
        let (c, n, l) = (Arc::clone(&self.cfg), Arc::clone(&self.now), Arc::clone(&self.logs));
        let env = Env {
            get_cfg: Arc::new(move || c.lock().unwrap().clone()),
            now: Arc::new(move || n.load(Ordering::SeqCst)),
            log: Arc::new(move |e, _, _| l.lock().unwrap().push(e.to_string())),
            mqtt_tunnel: support::io_tunnel(),
        };
        let store = Arc::new(ForecastStore::new(env.clone()));
        store.ensure_schema(Arc::clone(&self.sql) as Arc<dyn Sql>).await.unwrap();
        ForecastSolar::new(env, Arc::clone(&self.fetch) as _, store)
    }
    fn advance(&self, ms: i64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
    }
    fn urls(&self) -> Vec<String> {
        self.fetch.calls().into_iter().map(|r| r.url).collect()
    }
}

/// Antwort mit Stützpunkten `(Uhrzeit Berlin, W)` am 01. und 02.06.
fn answer(points: &[(&str, f64)]) -> Response {
    let mut w = serde_json::Map::new();
    for day in ["2026-06-01", "2026-06-02"] {
        for (t, p) in points {
            w.insert(format!("{day} {t}:00"), json!(p));
        }
    }
    Response::json(200, &json!({ "result": { "watts": w } }))
}

/// Süd und Nord mit verschiedenen Rändern (Sonnenauf- und -untergang).
const SOUTH: &[(&str, f64)] = &[("05:17", 0.0), ("06:00", 400.0), ("09:00", 3000.0), ("12:00", 6000.0), ("20:00", 500.0), ("21:23", 0.0)];
const NORTH: &[(&str, f64)] = &[("05:02", 0.0), ("06:00", 900.0), ("12:00", 2000.0), ("21:00", 700.0), ("21:41", 0.0)];

fn by_azimuth() -> Box<Handler> {
    // …/{dec}/{az}/{kwp}: Süd hat az 0, Nord -180.
    Box::new(|url, _| Ok(answer(if url.contains("/-180/") { NORTH } else { SOUTH })))
}

/// Energie in Wh, linear zwischen den Stützpunkten (so rechnet die API `watt_hours_period`), zwei Tage.
fn trapezoid_wh(points: &[(&str, f64)]) -> f64 {
    let min = |t: &str| t[..2].parse::<f64>().unwrap() * 60.0 + t[3..].parse::<f64>().unwrap();
    2.0 * points.windows(2).map(|p| (p[0].1 + p[1].1) / 2.0 * (min(p[1].0) - min(p[0].0)) / 60.0).sum::<f64>()
}

fn quarter_wh(slots: &[Value]) -> f64 {
    slots.iter().map(|s| js::number(s.get("power_w")) * 0.25).sum()
}

#[tokio::test]
async fn nord_und_sued_werden_ohne_energieverlust_addiert() {
    let lab = Lab::new(north_south(), by_azimuth());
    let slots = lab.start().await.fetch_forecast().await.unwrap();
    assert_eq!(lab.urls(), vec![format!("{BASE}/40/0/8"), format!("{BASE}/25/-180/4")]);
    let want = trapezoid_wh(SOUTH) + trapezoid_wh(NORTH);
    assert!((quarter_wh(&slots) - want).abs() < 5.0, "{} statt {want}", quarter_wh(&slots));
    // Der Weg in die Mischung darf daran nichts mehr ändern, auch nicht nachts.
    let again = resample_to_15min(Some(&Value::Array(slots.clone())));
    assert_eq!(again.len(), slots.len());
    assert!((quarter_wh(&again) - want).abs() < 5.0);
    // Nachts (01.06. 23:00 UTC) kommt nichts dazu.
    let night = slots.iter().find(|s| s["ts_utc"] == json!("2026-06-01T23:00:00.000Z")).unwrap();
    assert_eq!(night["power_w"], json!(0));
    // Sonnenaufgang Nord 05:02 (03:02 UTC) zählt, obwohl Süd erst 05:17 beginnt.
    assert_eq!(slots[0]["ts_utc"], json!("2026-06-01T03:00:00.000Z"));
    assert!(js::number(slots[0].get("power_w")) > 0.0);
    assert_eq!(lab.sql.pv_rows.lock().unwrap().len(), slots.len());
}

#[tokio::test]
async fn vier_flaechen_sind_vier_abrufe() {
    let cfg = strings_cfg(&[(5.0, 35.0, 90.0), (6.0, 35.0, 180.0), (4.0, 35.0, 270.0), (3.0, 20.0, 0.0)]);
    let lab = Lab::new(cfg, Box::new(|_, _| Ok(answer(&[("06:00", 0.0), ("12:00", 1000.0), ("18:00", 0.0)]))));
    let slots = lab.start().await.fetch_forecast().await.unwrap();
    assert_eq!(
        lab.urls(),
        vec![format!("{BASE}/35/0/6"), format!("{BASE}/35/-90/5"), format!("{BASE}/35/90/4"), format!("{BASE}/20/-180/3")]
    );
    assert!((quarter_wh(&slots) - 4.0 * 12_000.0).abs() < 5.0);
}

#[test]
fn gleich_ausgerichtete_flaechen_bleiben_ein_abruf_wie_bisher() {
    // ≤ 10° Azimut und ≤ 5° Neigung: eine Abfrage mit der Ausrichtung der größten Fläche und der Gesamtgröße.
    let p = resolve_forecast_solar_params(&strings_cfg(&[(3.0, 33.0, 175.0), (5.0, 35.0, 185.0)])).unwrap();
    assert_eq!(p, json!({ "lat": 50, "lon": 10, "dec": 35, "az": 5, "kwp": 8 }));
    // Zwei davon gleich, eine abgewandt: zwei Abrufe.
    let p = resolve_forecast_solar_params(&strings_cfg(&[(5.0, 35.0, 180.0), (4.0, 25.0, 0.0), (3.0, 30.0, 170.0)])).unwrap();
    assert_eq!(p["planes"], json!([{ "dec": 35, "az": 0, "kwp": 8 }, { "dec": 25, "az": -180, "kwp": 4 }]));
    // Über Nord hinweg (355° und 3°) ist es dieselbe Richtung.
    let p = resolve_forecast_solar_params(&strings_cfg(&[(5.0, 30.0, 355.0), (3.0, 30.0, 3.0)])).unwrap();
    assert_eq!(p["kwp"], json!(8));
    assert!(p.get("planes").is_none(), "{p}");
}

#[test]
fn neigung_und_richtung_stehen_als_ganze_zahlen_in_der_abfrage() {
    // Die API nimmt für Neigung und Richtung nur ganze Zahlen (doc.forecast.solar/api:estimate: „integer“).
    let p = resolve_forecast_solar_params(&strings_cfg(&[(8.0, 22.5, 187.4), (4.0, 12.4, 0.6)])).unwrap();
    assert_eq!(p["planes"], json!([{ "dec": 23, "az": 7, "kwp": 8 }, { "dec": 12, "az": -179, "kwp": 4 }]));
    let one = json!({ "forecast": { "location": { "latitude": 50, "longitude": 10 },
                                    "pv": { "totalKwp": 5, "tiltDeg": 22.5, "azimuthDeg": 187.4 } } });
    assert_eq!(resolve_forecast_solar_params(&one).unwrap(), json!({ "lat": 50, "lon": 10, "dec": 23, "az": 7, "kwp": 5 }));
}

#[test]
fn mehr_als_vier_gruppen_werden_zusammengelegt_ohne_kwp_zu_verlieren() {
    let cfg =
        strings_cfg(&[(6.0, 35.0, 180.0), (5.0, 35.0, 90.0), (4.0, 35.0, 270.0), (3.0, 35.0, 0.0), (0.7, 35.0, 200.0), (0.4, 35.0, 110.0)]);
    let p = resolve_forecast_solar_params(&cfg).unwrap();
    let planes = p["planes"].as_array().unwrap();
    assert_eq!(planes.len(), 4);
    assert_eq!(planes[0], json!({ "dec": 35, "az": 0, "kwp": 6.7 }));
    assert_eq!(planes[1], json!({ "dec": 35, "az": -90, "kwp": 5.4 }));
    let sum: f64 = planes.iter().map(|x| js::number(x.get("kwp"))).sum();
    let eff = dvhub_forecast::effective_pv::effective_pv_kwp(&cfg).unwrap();
    assert!((sum - eff).abs() < 1e-6, "{sum} statt {eff}");
}

#[test]
fn zweiter_wechselrichter_zaehlt_nicht_doppelt() {
    let mut cfg = north_south();
    cfg["manufacturer"] = json!("sungrow");
    cfg["sungrow"] = json!({ "secondInverter": { "host": "wr2", "pvKwp": 4 } });
    let p = resolve_forecast_solar_params(&cfg).unwrap();
    let sum: f64 = p["planes"].as_array().unwrap().iter().map(|x| js::number(x.get("kwp"))).sum();
    assert!((sum - 12.0).abs() < 1e-9, "{p}");
}

#[test]
fn verschiedene_ausrichtung_ist_kein_hinderungsgrund_mehr() {
    let mut cfg = north_south();
    cfg["forecast"]["pv"]["model"] = json!("forecast_solar");
    let plan = plan_pv_providers(&cfg, false);
    assert!(plan.wants("forecast_solar"), "{:?}", plan.providers["forecast_solar"]);
    assert_eq!(plan.model, "forecast_solar");
}

#[tokio::test]
async fn ein_abruf_scheitert_keine_teilsumme() {
    for bad in [500_u16, 200] {
        // Abruf 2 (Nord) des zweiten Laufs scheitert: einmal mit Fehlerstatus, einmal mit leerer Antwort.
        let lab = Lab::new(
            north_south(),
            Box::new(move |url, n| {
                if n == 4 {
                    return Ok(Response::json(bad, &json!({ "result": {} })));
                }
                Ok(answer(if url.contains("/-180/") { NORTH } else { SOUTH }))
            }),
        );
        let fs = lab.start().await;
        let first = fs.fetch_forecast().await.unwrap();
        let rows = lab.sql.pv_rows.lock().unwrap().len();
        lab.advance(61 * MIN);
        assert_eq!(fs.fetch_forecast().await.unwrap(), first);
        assert_eq!(lab.urls().len(), 4);
        assert_eq!(lab.sql.pv_rows.lock().unwrap().len(), rows, "nichts Halbes gespeichert");
        // Kein sofortiger neuer Versuch.
        lab.advance(MIN);
        assert_eq!(fs.fetch_forecast().await.unwrap(), first);
        assert_eq!(lab.urls().len(), 4);
    }
}

#[tokio::test]
async fn erster_lauf_scheitert_liefert_nichts_und_ein_abgelaufener_stand_gilt_nicht() {
    let lab = Lab::new(north_south(), Box::new(|_, _| Err(FetchError::Timeout)));
    assert_eq!(lab.start().await.fetch_forecast().await, None);
    assert_eq!(lab.urls().len(), 1, "nach dem ersten Fehler wird nicht weiter abgefragt");

    let lab = Lab::new(north_south(), Box::new(|_, n| if n <= 2 { Ok(answer(SOUTH)) } else { Err(FetchError::Timeout) }));
    let fs = lab.start().await;
    fs.fetch_forecast().await.unwrap();
    lab.advance(3 * 86_400_000);
    assert_eq!(fs.fetch_forecast().await, None, "Prognose ohne Zukunft ist kein Stand");
}

#[tokio::test]
async fn nach_429_eine_stunde_pause_auch_ueber_den_neustart() {
    let lab = Lab::new(
        north_south(),
        Box::new(|url, n| {
            if n == 3 {
                return Ok(Response::json(429, &json!({ "message": { "code": 429 } })));
            }
            Ok(answer(if url.contains("/-180/") { NORTH } else { SOUTH }))
        }),
    );
    let fs = lab.start().await;
    let first = fs.fetch_forecast().await.unwrap();
    lab.advance(30 * MIN);
    assert_eq!(fs.fetch_forecast().await.unwrap(), first);
    assert_eq!(lab.urls().len(), 3, "nach 429 kein zweiter Abruf im selben Lauf");
    lab.advance(59 * MIN);
    assert_eq!(fs.fetch_forecast().await.unwrap(), first);
    assert_eq!(lab.start().await.fetch_forecast().await.unwrap(), first);
    assert_eq!(lab.urls().len(), 3);
    lab.advance(2 * MIN);
    fs.fetch_forecast().await.unwrap();
    assert_eq!(lab.urls().len(), 5);
    assert!(lab.logs.lock().unwrap().iter().any(|e| e == "forecast_solar_rate_limited"));
}

/// E-5: Scheitert nach dem Neustart das Lesen des Zwischenstands einmal, gelten Pause und letzter Stand trotzdem.
#[tokio::test(start_paused = true)]
async fn pause_nach_429_uebersteht_einen_lesefehler_nach_dem_neustart() {
    let limited = Lab::new(north_south(), Box::new(|_, _| Ok(Response::json(429, &json!({ "message": { "code": 429 } })))));
    limited.start().await.fetch_forecast().await;
    assert_eq!(limited.urls().len(), 1);
    limited.advance(10 * MIN);
    limited.sql.read_errors.store(1, Ordering::SeqCst);
    let fs = limited.start().await;
    fs.fetch_forecast().await;
    limited.advance(10 * MIN);
    fs.fetch_forecast().await;
    assert_eq!(limited.urls().len(), 1, "während der Pause kein Abruf");
    limited.advance(41 * MIN);
    fs.fetch_forecast().await;
    assert_eq!(limited.urls().len(), 2);
}

#[tokio::test]
async fn nie_mehr_als_12_abrufe_je_stunde_trotz_neustarts_und_anlagenwechsel() {
    let four = strings_cfg(&[(5.0, 35.0, 90.0), (6.0, 35.0, 180.0), (4.0, 35.0, 270.0), (3.0, 20.0, 0.0)]);
    let one = strings_cfg(&[(5.0, 35.0, 180.0)]);
    for scenario in [vec![four.clone()], vec![one.clone(), four.clone(), north_south()]] {
        let lab = Lab::new(scenario[0].clone(), Box::new(|_, _| Ok(answer(SOUTH))));
        let mut times = Vec::new();
        for minute in 0..300 {
            *lab.cfg.lock().unwrap() = scenario[(minute / 47) % scenario.len()].clone();
            let before = lab.urls().len();
            lab.start().await.fetch_forecast().await;
            times.extend(std::iter::repeat_n(minute, lab.urls().len() - before));
            lab.advance(MIN);
        }
        for t in &times {
            let in_hour = times.iter().filter(|x| **x >= *t && **x < *t + 60).count();
            assert!(in_hour <= 12, "{in_hour} Abrufe ab Minute {t}");
        }
        assert!(times.len() >= 40, "{}", times.len());
    }
}

#[tokio::test]
async fn neustart_innerhalb_des_abstands_liefert_den_gespeicherten_stand() {
    let lab = Lab::new(north_south(), by_azimuth());
    let first = lab.start().await.fetch_forecast().await.unwrap();
    lab.advance(2 * MIN);
    let fs = lab.start().await;
    assert_eq!(fs.fetch_forecast().await.unwrap(), first);
    assert_eq!(lab.urls().len(), 2);
    assert_eq!(fs.cached_slots(), first.len());
}

#[tokio::test]
async fn anlagenwechsel_verwirft_den_alten_stand() {
    let lab = Lab::new(north_south(), by_azimuth());
    let fs = lab.start().await;
    fs.fetch_forecast().await.unwrap();
    lab.cfg.lock().unwrap()["forecast"]["location"]["latitude"] = json!(51);
    lab.advance(MIN);
    assert_eq!(fs.fetch_forecast().await, None, "Stand der alten Anlage");
    assert_eq!(lab.urls().len(), 2);
    lab.advance(10 * MIN);
    assert!(fs.fetch_forecast().await.is_some());
    assert_eq!(lab.urls().len(), 4);
}

/// Die Mischung: Forecast.Solar war lange aus und hat keinen 7-Tage-Fehler – er steigt mit dem Mittel der anderen ein.
#[tokio::test]
async fn ohne_eigenen_7_tage_fehler_neutraler_einstieg() {
    struct Store;
    #[async_trait::async_trait]
    impl dvhub_forecast::pv_forecast::PvStore for Store {
        async fn get_forecast_accuracy_row(&self, _d: &str) -> Option<Result<Option<Value>, String>> {
            Some(Ok(Some(json!({ "mae_7d_open_meteo": 400, "mae_7d_vrm": 600, "mae_7d_forecast_solar": null }))))
        }
        async fn get_latest_accuracy_row(&self) -> Option<Result<Option<Value>, String>> {
            Some(Ok(Some(json!({ "mae_7d_forecast_solar": 1 }))))
        }
        async fn insert_pv_forecast_batch(&self, _r: &[Value]) -> Result<(), String> {
            Ok(())
        }
        async fn get_latest_weather(&self, _s: &str, _e: &str) -> Result<Vec<Value>, String> {
            Ok(Vec::new())
        }
    }
    let row = json!([{ "ts_utc": "2026-06-01T10:00:00.000Z", "power_w": 1000 }]);
    let by = json!({ "open_meteo": row, "vrm": row, "forecast_solar": row });
    let (_, w) = dvhub_forecast::pv_forecast::merge_pv_forecasts_weighted(&by, Some(&Store), None).await;
    // Fehler 400 und 600, Neuling mit dem Mittel 500.
    let inv = 1.0 / 400.0 + 1.0 / 600.0 + 1.0 / 500.0;
    assert!((js::number(w.get("forecast_solar")) - (1.0 / 500.0) / inv).abs() < 1e-9, "{w}");
}

/// Auch eine einzige Fläche: Die Viertelstunde trägt ihre mittlere Leistung, nicht den Augenblickswert am Zeitpunkt der
/// Antwort (der Aufgang 05:17 stünde sonst mit 0 W für 05:15 bis 05:30 da, und Energie ginge verloren).
#[tokio::test]
async fn eine_flaeche_ergibt_viertelstundenmittel() {
    let lab = Lab::new(strings_cfg(&[(8.0, 40.0, 180.0)]), by_azimuth());
    let slots = lab.start().await.fetch_forecast().await.unwrap();
    assert_eq!(lab.urls(), vec![format!("{BASE}/40/0/8")]);
    let want = trapezoid_wh(SOUTH);
    assert!((quarter_wh(&slots) - want).abs() < 5.0, "{} statt {want}", quarter_wh(&slots));
    assert!(slots.iter().all(|s| js::ts_of(s.get("ts_utc")).unwrap() % (15 * MIN) == 0), "Viertelstundenraster");
}

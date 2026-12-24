//! Nebelmodus: Entscheidung, alle Veröffentlichungswege, laufender Tag, Ausfälle und das Wetter aus der pvnode-Antwort.
//! Ort erfunden. Datenbankwege: `pg_nebel.rs`.
#![allow(clippy::unwrap_used)] // Testfälle

use async_trait::async_trait;
use dvhub_forecast::env::{Env, initial_forecast_state};
use dvhub_forecast::fog_guard::{Damping, FogData, FogDay, FogGuard, PvnodeHour};
use dvhub_forecast::pv_forecast as pf;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const H: i64 = 3_600_000;
const Q: i64 = 900_000;
/// 2026-12-07 23:00 UTC = Mitternacht am 08.12. in Berlin.
const DAY0: i64 = 1_796_684_400_000;

fn iso(ms: i64) -> String {
    dvhub_forecast::js::iso(ms)
}

#[derive(Default)]
struct Mem {
    down: AtomicBool,
    fail: AtomicBool,
    hang: AtomicBool,
    days: Mutex<BTreeMap<String, FogDay>>,
    saves: AtomicUsize,
    raw: Mutex<Vec<Value>>,
    actual: Mutex<Vec<Value>>,
    negative: Mutex<HashSet<String>>,
    weather: Mutex<Vec<(PvnodeHour, u8)>>,
    weather_writes: AtomicUsize,
}

fn between(rows: &[Value], from: &str, to: &str) -> Vec<Value> {
    rows.iter().filter(|r| r["ts_utc"].as_str().is_some_and(|t| t >= from && t < to)).cloned().collect()
}

#[async_trait]
impl FogData for Mem {
    fn is_ready(&self) -> bool {
        !self.down.load(Ordering::SeqCst)
    }
    async fn load_days(&self, from: &str) -> Result<Vec<FogDay>, String> {
        if self.hang.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err("kaputt".into());
        }
        Ok(self.days.lock().unwrap().values().filter(|d| d.day.as_str() >= from).cloned().collect())
    }
    async fn save_day(&self, d: &FogDay) -> Result<(), String> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        self.days.lock().unwrap().insert(d.day.clone(), d.clone());
        Ok(())
    }
    async fn save_measured(&self, day: &str, raw: f64, actual: f64) -> Result<(), String> {
        let mut days = self.days.lock().unwrap();
        let d = days.get_mut(day).unwrap();
        (d.raw_kwh, d.actual_kwh) = (Some(raw), Some(actual));
        Ok(())
    }
    async fn raw_forecast(&self, from: &str, to: &str) -> Result<Vec<Value>, String> {
        Ok(between(&self.raw.lock().unwrap(), from, to))
    }
    async fn actuals(&self, from: &str, to: &str) -> Result<Vec<Value>, String> {
        Ok(between(&self.actual.lock().unwrap(), from, to))
    }
    async fn negative_slots(&self, _f: &str, _t: &str) -> Result<HashSet<String>, String> {
        Ok(self.negative.lock().unwrap().clone())
    }
    async fn save_pvnode_weather(&self, rows: &[(PvnodeHour, u8)]) -> Result<(), String> {
        self.weather_writes.fetch_add(1, Ordering::SeqCst);
        self.weather.lock().unwrap().extend(rows.iter().cloned());
        Ok(())
    }
    async fn prune(&self) -> Result<(), String> {
        Ok(())
    }
}

struct Prov(Mutex<Vec<Value>>, AtomicUsize);
#[async_trait]
impl pf::PvProvider for Prov {
    async fn fetch(&self) -> Result<Option<Vec<Value>>, String> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Ok(Some(self.0.lock().unwrap().clone()))
    }
}

/// Merkt sich, was in `pv_forecasts` und in den Schnappschuss geht.
#[derive(Default)]
struct Sink {
    rows: Mutex<Vec<Value>>,
    snaps: Mutex<Vec<Value>>,
}
#[async_trait]
impl pf::PvStore for Sink {
    async fn get_forecast_accuracy_row(&self, _d: &str) -> Option<Result<Option<Value>, String>> {
        None
    }
    async fn get_latest_accuracy_row(&self) -> Option<Result<Option<Value>, String>> {
        None
    }
    async fn insert_pv_forecast_batch(&self, r: &[Value]) -> Result<(), String> {
        self.rows.lock().unwrap().extend(r.iter().cloned());
        Ok(())
    }
    async fn get_latest_weather(&self, _s: &str, _e: &str) -> Result<Vec<Value>, String> {
        Ok(Vec::new())
    }
}
#[async_trait]
impl pf::SnapshotSink for Sink {
    async fn write_snapshot(&self, p: Value) -> Result<(), String> {
        self.snaps.lock().unwrap().push(p);
        Ok(())
    }
}

/// Drei Tage ab 08.12. Ortszeit, hell von 8 bis 16 Uhr mit gleicher Leistung.
fn series(w: f64) -> Vec<Value> {
    (0..288)
        .map(|i| {
            let h = (i % 96) / 4;
            json!({ "ts_utc": iso(DAY0 + i * Q), "power_w": if (8..16).contains(&h) { json!(w) } else { json!(0) } })
        })
        .collect()
}

/// Wettercodes für drei Tage: `fog[d]` Nebelstunden ab 8 Uhr.
fn codes(fog: [i64; 3]) -> BTreeMap<i64, i64> {
    (0..72).map(|i| (DAY0 + i * H, if (8..8 + fog[(i / 24) as usize]).contains(&(i % 24)) { 45 } else { 3 })).collect()
}

struct Rig {
    pv: Arc<pf::PvForecast>,
    fog: Arc<FogGuard>,
    mem: Arc<Mem>,
    sink: Arc<Sink>,
    state: Arc<Mutex<Value>>,
    now: Arc<AtomicI64>,
    logs: Arc<Mutex<Vec<(String, Value)>>>,
    provs: Vec<Arc<Prov>>,
    cfg: Arc<Mutex<Value>>,
}

impl Rig {
    fn set(&self, path: &str, v: Value) {
        let mut c = self.cfg.lock().unwrap();
        *path.split('.').fold(&mut *c, |c, k| &mut c[k]) = v;
    }
    fn power(&self, day: i64, hour: i64) -> f64 {
        let t = json!(iso(DAY0 + (day * 24 + hour) * H));
        let s = self.state.lock().unwrap();
        s.pointer("/pv/data").and_then(Value::as_array).unwrap().iter().find(|r| r["ts_utc"] == t).unwrap()["power_w"].as_f64().unwrap()
    }
    fn count(&self, ev: &str) -> usize {
        self.logs.lock().unwrap().iter().filter(|(e, _)| e == ev).count()
    }
    fn fetches(&self) -> usize {
        self.provs.iter().map(|p| p.1.load(Ordering::SeqCst)).sum()
    }
    fn hint(&self) -> Value {
        self.fog.status().unwrap()["hinweis"].clone()
    }
}

fn cfg() -> Value {
    json!({ "schedule": { "timezone": "Europe/Berlin" }, "forecast": { "enabled": true, "location": { "latitude": 52.0, "longitude": 10.0 },
        "pv": { "totalKwp": 10 }, "pvnode": { "apiKey": "k", "siteId": "s" } } })
}

fn rig_with(cfg: Value, both: bool, attach: bool) -> Rig {
    let now = Arc::new(AtomicI64::new(DAY0 + H));
    let logs: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let solcast = cfg.pointer("/forecast/solcast").is_some();
    let cfg = Arc::new(Mutex::new(cfg));
    let (mut env, l2, n2, c2) = (Env::fixed(Value::Null, 0), logs.clone(), now.clone(), cfg.clone());
    env.get_cfg = Arc::new(move || c2.lock().unwrap().clone());
    env.now = Arc::new(move || n2.load(Ordering::SeqCst));
    env.log = Arc::new(move |e: &str, v: Value, _l: &str| l2.lock().unwrap().push((e.into(), v)));
    let provs: Vec<Arc<Prov>> =
        (0..if both { 2 } else { 1 }).map(|_| Arc::new(Prov(Mutex::new(series(1000.0)), AtomicUsize::new(0)))).collect();
    let mut p = pf::PvProviders { open_meteo: provs.get(1).map(|p| p.clone() as Arc<dyn pf::PvProvider>), ..Default::default() };
    *(if solcast { &mut p.solcast } else { &mut p.pvnode }) = Some(provs[0].clone());
    let state = Arc::new(Mutex::new(initial_forecast_state(0)));
    let sink = Arc::new(Sink::default());
    let mem = Arc::new(Mem::default());
    let pv = pf::PvForecast::new(env.clone(), state.clone(), None, sink.clone(), p);
    pv.set_snapshots(sink.clone());
    let fog = FogGuard::new(env, mem.clone());
    if attach {
        pv.set_fog(fog.clone());
    }
    Rig { pv, fog, mem, sink, state, now, logs, provs, cfg }
}

fn rig(both: bool) -> Rig {
    rig_with(cfg(), both, true)
}

#[tokio::test]
async fn mischung_wird_gedaempft_anbieter_bleiben_roh() {
    let r = rig(true);
    r.fog.note_open_meteo(codes([0, 5, 2]));
    r.pv.run_forecast().await.unwrap();
    assert_eq!((r.power(0, 12), r.power(1, 12), r.power(2, 12)), (1000.0, 500.0, 1000.0), "nur morgen, 2 Stunden reichen nicht");
    let at = json!(iso(DAY0 + 36 * H));
    let rows = r.sink.rows.lock().unwrap().clone();
    assert!(rows.iter().any(|x| x["model"] == "combined" && x["ts_utc"] == at && x["power_w"] == 500.0));
    let snap = r.sink.snaps.lock().unwrap()[0].clone();
    let layer = |k: &str| snap[k].as_array().unwrap().iter().find(|x| x["ts_utc"] == at).unwrap()["power_w"].as_f64().unwrap();
    assert_eq!((layer("merged"), layer("merged_raw"), layer("pvnode"), layer("open_meteo")), (500.0, 1000.0, 1000.0, 1000.0));
    assert_eq!(snap["merged_raw"].as_array().unwrap().len(), 32, "nur gedämpfte Viertelstunden");
    assert_eq!(r.hint(), json!("Nebel erwartet: PV-Prognose für morgen um 50 % gesenkt"));
    assert_eq!((r.fog.day_factor(0), r.fog.day_factor(1)), (1.0, 0.5), "für die VRM-Tagessummen");
    assert_eq!(r.count("pv_fog_mode"), 1);
    let d = r.mem.days.lock().unwrap()["2026-12-09"].clone();
    assert_eq!((d.hours_open_meteo, d.fog, d.start_factor, d.factor), (Some(5), true, Some(0.5), Some(0.5)));
    assert!(!r.mem.days.lock().unwrap().contains_key("2026-12-10"), "übermorgen noch nicht schreiben");
}

#[tokio::test]
async fn einzelner_anbieter_wird_gedaempft_ohne_mischungszeilen() {
    let r = rig(false);
    r.fog.note_open_meteo(codes([0, 9, 0]));
    r.pv.run_forecast().await.unwrap();
    assert_eq!(r.power(1, 12), 500.0);
    assert_eq!(r.state.lock().unwrap().pointer("/pv/model"), Some(&json!("pvnode")));
    // Auch der Nachzug von pvnode allein; dessen Ablagezeile bleibt roh.
    *r.provs[0].0.lock().unwrap() = series(2000.0);
    r.now.fetch_add(4 * H, Ordering::SeqCst);
    r.pv.refresh_pvnode_only().await.unwrap();
    assert_eq!((r.power(0, 12), r.power(1, 12)), (2000.0, 1000.0));
    let rows = r.sink.rows.lock().unwrap().clone();
    assert!(!rows.is_empty() && rows.iter().all(|x| x["model"] == "pvnode"));
    assert!(rows.iter().any(|x| x["ts_utc"] == json!(iso(DAY0 + 36 * H)) && x["power_w"] == 2000.0));
}

#[tokio::test]
async fn wiederholter_nachzug_daempft_nur_einmal() {
    let r = rig(true);
    r.fog.note_open_meteo(codes([0, 9, 0]));
    r.pv.run_forecast().await.unwrap();
    for i in 1..=4 {
        *r.provs[0].0.lock().unwrap() = series(1000.0 + f64::from(i) * 200.0);
        r.now.fetch_add(4 * H, Ordering::SeqCst);
        r.pv.refresh_pvnode_only().await.unwrap();
        assert_eq!(r.power(1, 12), (1000.0 + f64::from(i) * 100.0) * 0.5, "Runde {i}");
        assert!(!r.pv.refresh_fog().await, "ohne Änderung nichts Neues");
        assert_eq!(r.power(1, 12), (1000.0 + f64::from(i) * 100.0) * 0.5);
    }
    assert_eq!(r.count("pv_fog_mode"), 1, "Protokoll nur bei Änderung");
    assert_eq!(r.mem.saves.load(Ordering::SeqCst), 2, "je eine Zeile für heute und morgen");
}

#[tokio::test]
async fn neues_wetter_daempft_ohne_neue_anbieterabrufe() {
    let r = rig(true);
    r.fog.note_open_meteo(codes([0, 0, 0]));
    r.pv.run_forecast().await.unwrap();
    let (calls, fetched) = (r.fetches(), r.state.lock().unwrap().pointer("/pv/lastFetchAt").cloned());
    r.sink.rows.lock().unwrap().clear();
    r.now.fetch_add(H, Ordering::SeqCst);
    r.fog.note_open_meteo(codes([0, 4, 0]));
    assert!(r.pv.refresh_fog().await);
    assert_eq!((r.power(1, 12), r.fetches()), (500.0, calls));
    assert_eq!(r.state.lock().unwrap().pointer("/pv/lastFetchAt").cloned(), fetched, "Abruf bleibt so alt, wie er ist");
    assert_eq!(r.sink.rows.lock().unwrap().len(), 32, "nur geänderte Viertelstunden schreiben");
    // Nebel wieder abgemeldet: genau der alte Stand.
    r.fog.note_open_meteo(codes([0, 0, 0]));
    assert!(r.pv.refresh_fog().await);
    assert_eq!(r.power(1, 12), 1000.0);
    assert_eq!(r.count("pv_fog_mode"), 2);
    assert_eq!(r.hint(), Value::Null);
}

#[tokio::test]
async fn laufender_tag_nimmt_die_daempfung_zurueck() {
    let r = rig(true);
    r.fog.note_open_meteo(codes([5, 0, 0]));
    r.pv.run_forecast().await.unwrap();
    assert_eq!(r.power(0, 14), 500.0);
    let set = |w: f64| *r.mem.actual.lock().unwrap() = (0..96).map(|i| json!({ "ts_utc": iso(DAY0 + i * Q), "value_num": w })).collect();
    // 10 Uhr: weniger als gedämpft gemessen → nicht stärker dämpfen.
    r.now.store(DAY0 + 10 * H, Ordering::SeqCst);
    set(200.0);
    assert!(!r.pv.refresh_fog().await);
    // Sonne kommt durch; Negativpreis-Zeiten zählen nicht.
    set(800.0);
    *r.mem.negative.lock().unwrap() = (0..96).map(|i| iso(DAY0 + i * Q)).collect();
    assert!(!r.pv.refresh_fog().await, "abgeregelte Zeiten sagen nichts");
    r.mem.negative.lock().unwrap().clear();
    assert!(r.pv.refresh_fog().await);
    assert_eq!((r.power(0, 9), r.power(0, 14)), (500.0, 800.0), "Vergangenes bleibt wie ausgeliefert");
    assert_eq!(r.hint(), json!("Nebel erwartet: PV-Prognose für heute um 20 % gesenkt"));
    set(1000.0);
    r.now.store(DAY0 + 11 * H, Ordering::SeqCst);
    assert!(r.pv.refresh_fog().await);
    assert_eq!(r.power(0, 14), 1000.0);
    assert!(r.hint().as_str().unwrap().contains("die Sonne kommt durch"));
    assert!(!r.pv.refresh_fog().await);
    // Meldet das Wetter den Nebel am Tag selbst ab, bleibt der Vortagsstand; abends ist der Hinweis weg.
    r.fog.note_open_meteo(codes([0, 0, 0]));
    r.now.store(DAY0 + 20 * H, Ordering::SeqCst);
    r.pv.refresh_fog().await;
    assert_eq!(r.fog.status().unwrap()["tage"][0]["stunden"], json!(5));
    assert_eq!(r.hint(), Value::Null);
}

#[tokio::test]
async fn pvnode_korrigiert_sich_selbst_dann_keine_doppelte_daempfung() {
    let r = rig(false);
    r.fog.note_open_meteo(codes([9, 0, 0]));
    r.pv.run_forecast().await.unwrap();
    *r.mem.actual.lock().unwrap() = (0..96).map(|i| json!({ "ts_utc": iso(DAY0 + i * Q), "value_num": 400 })).collect();
    r.now.store(DAY0 + 10 * H, Ordering::SeqCst);
    // Der neue Stand von pvnode sagt schon 400 W, gemessen sind 400 W.
    *r.provs[0].0.lock().unwrap() = series(400.0);
    r.pv.refresh_pvnode_only().await.unwrap();
    assert_eq!(r.power(0, 14), 400.0);
}

#[tokio::test]
async fn ohne_wetter_ort_oder_datenbank_bleibt_die_prognose_unberuehrt() {
    // Wetter fehlt
    let r = rig(true);
    r.pv.run_forecast().await.unwrap();
    assert_eq!(r.power(1, 12), 1000.0);
    assert_eq!(r.fog.status().unwrap()["grund"], json!("noch keine Wetterdaten"));
    // zu wenige Stunden mit Code
    r.fog.note_open_meteo((8..12).map(|h| (DAY0 + (24 + h) * H, 45)).collect());
    assert!(!r.pv.refresh_fog().await);
    // Ort fehlt
    let mut c = cfg();
    c["forecast"].as_object_mut().unwrap().remove("location");
    let r = rig_with(c, true, true);
    r.fog.note_open_meteo(codes([9, 9, 9]));
    r.pv.run_forecast().await.unwrap();
    assert_eq!(r.power(1, 12), 1000.0);
    // Datenbank fehlt, danach da
    let r = rig(true);
    r.mem.down.store(true, Ordering::SeqCst);
    r.fog.note_open_meteo(codes([9, 9, 9]));
    r.pv.run_forecast().await.unwrap();
    assert_eq!((r.power(1, 12), r.fog.status().unwrap()["grund"].clone()), (1000.0, json!("keine Datenbank")));
    r.mem.down.store(false, Ordering::SeqCst);
    r.mem.fail.store(true, Ordering::SeqCst);
    assert!(!r.pv.refresh_fog().await);
    assert!(!r.pv.refresh_fog().await);
    assert_eq!(r.count("pv_fog_error"), 2, "je Schritt (Laden, Auswerten) nur einmal");
    r.mem.fail.store(false, Ordering::SeqCst);
    assert!(r.pv.refresh_fog().await);
    assert_eq!(r.power(1, 12), 500.0);
}

#[tokio::test(start_paused = true)]
async fn haengende_datenbank_haelt_die_prognose_nicht_auf() {
    let r = rig(true);
    r.mem.hang.store(true, Ordering::SeqCst);
    r.fog.note_open_meteo(codes([9, 9, 9]));
    let t = tokio::time::Instant::now();
    r.pv.run_forecast().await.unwrap();
    assert!(t.elapsed().as_secs() <= 15);
    assert_eq!(r.power(1, 12), 1000.0);
}

#[tokio::test]
async fn aus_ist_bitgleich_mit_dem_stand_ohne_nebelmodus() {
    for both in [true, false] {
        let mut c = cfg();
        c["forecast"]["pv"]["fogMode"] = json!("off");
        let (off, bare) = (rig_with(c, both, true), rig_with(cfg(), both, false));
        for r in [&off, &bare] {
            r.fog.note_open_meteo(codes([9, 9, 9]));
            r.pv.run_forecast().await.unwrap();
            assert!(!r.pv.refresh_fog().await);
            *r.provs[0].0.lock().unwrap() = series(1234.5);
            r.now.fetch_add(4 * H, Ordering::SeqCst);
            r.pv.refresh_pvnode_only().await.unwrap();
        }
        let text = |r: &Rig| {
            let (s, rows, snaps) = (r.state.lock().unwrap(), r.sink.rows.lock().unwrap(), r.sink.snaps.lock().unwrap());
            format!("{s}\n{:?}\n{:?}", rows, snaps)
        };
        assert_eq!(text(&off), text(&bare));
        assert_eq!(off.fog.status(), None);
        assert_eq!((off.mem.saves.load(Ordering::SeqCst), off.count("pv_fog_mode")), (0, 0));
    }
}

#[tokio::test]
async fn pvnode_wetter_nur_als_ersatz() {
    let hours = |fog: [i64; 3]| {
        codes(fog).into_iter().map(|(t, c)| PvnodeHour { ts_ms: t, weather_code: Some(c), ..Default::default() }).collect::<Vec<_>>()
    };
    let r = rig(true);
    r.fog.note_pvnode(hours([0, 6, 0]));
    r.pv.run_forecast().await.unwrap();
    assert_eq!(r.power(1, 12), 500.0, "Open-Meteo fehlt, pvnode gilt");
    assert!(r.fog.status().unwrap()["tage"][0]["grund"].as_str().unwrap().contains("(pvnode)"));
    r.fog.note_open_meteo(codes([0, 0, 0]));
    assert!(r.pv.refresh_fog().await);
    assert_eq!(r.power(1, 12), 1000.0, "Open-Meteo geht vor");
    let d = r.mem.days.lock().unwrap()["2026-12-09"].clone();
    assert_eq!((d.hours_open_meteo, d.hours_pvnode, d.fog), (Some(0), Some(6), false));
}

#[tokio::test]
async fn pvnode_wetter_wird_sparsam_mitgeschrieben() {
    let r = rig(true);
    r.now.store(DAY0 + 10 * H + 60_000, Ordering::SeqCst);
    let hours =
        |c: i64| (0..72).map(|i| PvnodeHour { ts_ms: DAY0 + i * H, weather_code: Some(c), ..Default::default() }).collect::<Vec<_>>();
    let settle = || async {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    };
    r.fog.note_pvnode(hours(45));
    settle().await;
    {
        let w = r.mem.weather.lock().unwrap();
        assert_eq!(w.iter().filter(|(_, l)| *l == 0).count(), 14, "heute ab der laufenden Stunde");
        assert_eq!(w.iter().filter(|(h, l)| *l == 1 && h.ts_ms >= DAY0 + 24 * H).count(), 24, "morgen als Vortagsstand");
        assert_eq!(w.len(), 38, "übermorgen noch nicht");
    }
    r.fog.note_pvnode(hours(3));
    settle().await;
    assert_eq!(r.mem.weather_writes.load(Ordering::SeqCst), 1, "höchstens stündlich");
    r.now.fetch_add(H, Ordering::SeqCst);
    r.fog.note_pvnode(hours(45));
    settle().await;
    assert_eq!(r.mem.weather_writes.load(Ordering::SeqCst), 1, "unverändert: nichts schreiben");
    r.fog.note_pvnode(hours(3));
    settle().await;
    assert_eq!(r.mem.weather_writes.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn vergangene_tage_lehren_den_faktor() {
    for limited in [false, true] {
        let r = rig(true);
        if limited {
            r.set("feedInCap", json!({ "mode": "watts", "watts": 0 }));
        }
        r.mem.days.lock().unwrap().insert("2026-12-07".into(), FogDay { raw_kwh: None, actual_kwh: None, ..dark_day("2026-12-07") });
        let past = |w: f64, key: &str| -> Vec<Value> {
            series(w)
                .iter()
                .map(|x| json!({ "ts_utc": iso(dvhub_forecast::js::ts_of(x.get("ts_utc")).unwrap() - 24 * H), key: x["power_w"] }))
                .collect()
        };
        *r.mem.raw.lock().unwrap() = past(1000.0, "power_w");
        *r.mem.actual.lock().unwrap() = past(200.0, "value_num");
        // Negativpreis von 8 bis 10 Uhr: dieselben Viertelstunden fehlen auf beiden Seiten.
        *r.mem.negative.lock().unwrap() = (32..40).map(|i| iso(DAY0 - 24 * H + i * Q)).collect();
        r.fog.note_open_meteo(codes([0, 9, 0]));
        r.pv.run_forecast().await.unwrap();
        assert_eq!(r.power(1, 12), 500.0, "noch nichts gelernt");
        assert_eq!(r.pv.refresh_fog().await, !limited);
        let d = r.mem.days.lock().unwrap()["2026-12-07"].clone();
        assert_eq!((d.raw_kwh, d.actual_kwh), (Some(6.0), Some(1.2)), "gespeichert wird immer");
        assert_eq!(r.power(1, 12), if limited { 500.0 } else { 425.0 }, "(3 · 0,5 + 0,2) / 4");
        assert!(!r.pv.refresh_fog().await, "nur einmal am Tag");
    }
}

/// Ausgewerteter Nebeltag mit gemessen / Prognose = 0,2.
fn dark_day(day: &str) -> FogDay {
    FogDay {
        day: day.into(),
        hours_open_meteo: Some(6),
        source: Some("open_meteo".into()),
        fog: true,
        start_factor: Some(0.5),
        factor: Some(0.5),
        raw_kwh: Some(10.0),
        actual_kwh: Some(2.0),
        ..Default::default()
    }
}

/// Fünf dunkle Nebeltage in der Ablage, morgen Nebel. Gelernt: (3 · 0,5 + 5 · 0,2) / 8 = 0,3125.
fn rig_with_history() -> Rig {
    let r = rig(true);
    *r.mem.days.lock().unwrap() = (1..=5).map(|n| format!("2026-12-{n:02}")).map(|d| (d.clone(), dark_day(&d))).collect();
    r.fog.note_open_meteo(codes([0, 9, 0]));
    r
}

#[tokio::test]
async fn unter_halber_einspeisung_gilt_nur_der_startwert() {
    let cap = |mode: &str, key: &str, v: f64| ("feedInCap", json!({ "mode": mode, key: v }));
    let line = |w: i64| ("system.power.gridConnectionExportLimitW", json!(w));
    for (changes, learns) in [
        (vec![], true),
        (vec![("feedInCap", json!({ "mode": "none" }))], true),
        (vec![("feedInCap", json!({ "mode": "pct70" }))], true),
        (vec![("feedInCap", json!({ "mode": "pct60" }))], true),
        (vec![cap("pct", "percent", 50.0)], true),
        (vec![cap("watts", "watts", 5000.0)], true),
        (vec![cap("watts", "watts", 4900.0)], false),
        (vec![cap("pct", "percent", 30.0)], false),
        (vec![cap("watts", "watts", 0.0)], false),
        // Netzanschluss: die kleinere Grenze zählt, 0 heißt dort „nicht eingetragen“.
        (vec![line(8000)], true),
        (vec![line(0)], true),
        (vec![line(3000)], false),
        (vec![("feedInCap", json!({ "mode": "pct70" })), line(3000)], false),
        // Grenze (3 Stellen) und Größe (2 Stellen) sind verschieden gerundet: 4998 W von 10,00 kWp sind die eingestellten 50 %.
        (vec![("userEnergyPricing.pvPlants", json!([{ "kwp": 9.996 }])), cap("pct", "percent", 50.0)], true),
        // Größe unbekannt: im Zweifel nicht lernen.
        (vec![("forecast.pv", json!({})), cap("watts", "watts", 5000.0)], false),
    ] {
        let r = rig_with_history();
        for (path, v) in &changes {
            r.set(path, v.clone());
        }
        // Ohne Anlagengröße rechnet Open-Meteo nicht mit, pvnode liefert trotzdem.
        r.pv.run_forecast().await.unwrap();
        assert_eq!(r.power(1, 12), if learns { 312.5 } else { 500.0 }, "{changes:?}");
        let d = r.mem.days.lock().unwrap()["2026-12-09"].clone();
        assert_eq!((d.start_factor, d.factor), (Some(0.5), Some(if learns { 0.3125 } else { 0.5 })), "{changes:?}");
        let s = r.fog.status().unwrap();
        assert_eq!(
            s["lernhinweis"].as_str().is_none_or(|t| !t.starts_with("DVhub lernt nicht aus deinen Nebeltagen, weil")),
            learns,
            "{s}"
        );
    }
}

#[tokio::test]
async fn einspeisegrenze_umschalten_wirkt_beim_naechsten_lauf() {
    let r = rig_with_history();
    r.pv.run_forecast().await.unwrap();
    assert_eq!(r.power(1, 12), 312.5);
    for (cap, want) in [(json!({ "mode": "watts", "watts": 0 }), 500.0), (json!({ "mode": "none" }), 312.5)] {
        r.set("feedInCap", cap);
        assert!(r.pv.refresh_fog().await);
        assert_eq!(r.power(1, 12), want);
        assert!(!r.pv.refresh_fog().await);
    }
}

#[tokio::test]
async fn ruecknahme_gilt_auch_bei_nulleinspeisung() {
    let r = rig(true);
    r.set("feedInCap", json!({ "mode": "watts", "watts": 0 }));
    r.fog.note_open_meteo(codes([9, 0, 0]));
    r.pv.run_forecast().await.unwrap();
    assert_eq!(r.power(0, 14), 500.0);
    *r.mem.actual.lock().unwrap() = (0..96).map(|i| json!({ "ts_utc": iso(DAY0 + i * Q), "value_num": 800 })).collect();
    r.now.store(DAY0 + 10 * H, Ordering::SeqCst);
    assert!(r.pv.refresh_fog().await);
    assert_eq!(r.power(0, 14), 800.0);
}

/// Solcast liefert halbe Stunden und nur ab der laufenden. Bis drei Viertelstunden der Reihe vorbei sind, fehlt der Vergleich.
#[tokio::test]
async fn solcast_allein_beginnt_erst_ab_jetzt() {
    let mut c = cfg();
    let f = c["forecast"].as_object_mut().unwrap();
    f.remove("pvnode");
    f.insert("solcast".into(), json!({ "enabled": true, "apiKey": "k", "siteId": "s" }));
    f["pv"]["model"] = json!("solcast");
    let r = rig_with(c, false, true);
    let minute = |m: i64| r.now.store(DAY0 + m * 60_000, Ordering::SeqCst);
    let fetch = |m: i64| {
        minute(m);
        let rows =
            (m / 30..144).map(|i| json!({ "ts": iso(DAY0 + i * 2 * Q), "powerW": if (16..32).contains(&(i % 48)) { 1000 } else { 0 } }));
        *r.provs[0].0.lock().unwrap() = rows.collect();
    };
    *r.mem.actual.lock().unwrap() = (0..96).map(|i| json!({ "ts_utc": iso(DAY0 + i * Q), "value_num": 900 })).collect();
    r.fog.note_open_meteo(codes([9, 0, 0]));

    // Abruf 9:07 Uhr, die Reihe beginnt um 9:00.
    fetch(9 * 60 + 7);
    r.pv.run_forecast().await.unwrap();
    assert_eq!(r.state.lock().unwrap().pointer("/pv/model"), Some(&json!("solcast")));
    assert_eq!(r.power(0, 14), 500.0);
    for m in [16, 31] {
        minute(9 * 60 + m);
        assert!(!r.pv.refresh_fog().await, "9:{m}: noch kein Vergleich");
    }
    assert_eq!(r.power(0, 14), 500.0);
    minute(9 * 60 + 46);
    assert!(r.pv.refresh_fog().await, "drei Viertelstunden vorbei");
    assert_eq!((r.power(0, 9), r.power(0, 14)), (500.0, 900.0), "Vergangenes bleibt wie ausgeliefert");

    // Neuer Abruf um 12:07 Uhr: wieder kein Vergleich möglich, der Stand bleibt.
    for m in [10 * 60 + 1, 11 * 60 + 1, 12 * 60 + 1] {
        minute(m);
        assert!(!r.pv.refresh_fog().await);
    }
    fetch(12 * 60 + 7);
    r.pv.run_forecast().await.unwrap();
    assert_eq!(r.power(0, 14), 900.0);
    for m in [16, 31, 46, 61, 76] {
        minute(12 * 60 + m);
        assert!(!r.pv.refresh_fog().await, "12 Uhr + {m} min: kein Hin und Her");
    }
    // Abends reicht die Reihe erst ab Dunkelheit, nachts beginnt der nächste Tag.
    for m in [18 * 60 + 7, 24 * 60 + 7] {
        fetch(m);
        r.pv.run_forecast().await.unwrap();
        r.pv.refresh_fog().await;
        assert_eq!(r.power(1, 12), 1000.0);
    }
    assert_eq!(r.count("pv_fog_mode"), 2, "gesenkt und einmal zurückgenommen");
}

#[tokio::test]
async fn nach_dem_neustart_gilt_die_gespeicherte_entscheidung() {
    let r = rig(true);
    r.fog.note_open_meteo(codes([5, 0, 0]));
    r.pv.run_forecast().await.unwrap();
    let n = rig(true);
    *n.mem.days.lock().unwrap() = r.mem.days.lock().unwrap().clone();
    n.pv.run_forecast().await.unwrap();
    assert_eq!(n.power(0, 12), 500.0, "schon vor dem ersten Wetterabruf");
    assert_eq!(n.mem.saves.load(Ordering::SeqCst), 0);
}

#[test]
fn ohne_nebeltag_bleiben_zeilen_bitgleich() {
    let raw = series(1234.567);
    assert_eq!(Damping::default().apply(&raw), raw);
}

// ── pvnode-Abruf mit Wetter ─────────────────────────────────────────────────────────────────────────────────────

mod pvnode {
    use super::*;
    use dvhub_forecast::fetch::{Fetch, FetchError, Request, Response};
    use dvhub_forecast::forecast_store::ForecastStore;
    use dvhub_forecast::pvnode_client::{PvnodeClient, extract_weather};
    use dvhub_forecast::pvnode_quota::PvnodeQuota;
    use dvhub_forecast::sql::{DbResult, Rows, Sql};

    /// Zählt nur die Kontingent-Buchungen.
    #[derive(Default)]
    struct Count(AtomicUsize);
    #[async_trait]
    impl Sql for Count {
        async fn query(&self, sql: &str, _p: &[Value]) -> DbResult<Rows> {
            if sql.contains("quota") && sql.contains("INSERT") {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            Ok(Rows::default())
        }
        async fn batch(&self, _s: &str) -> DbResult<()> {
            Ok(())
        }
    }

    struct Api(Mutex<Vec<String>>, fn(bool) -> u16);
    #[async_trait]
    impl Fetch for Api {
        async fn fetch(&self, req: Request) -> Result<Response, FetchError> {
            let with = req.url.contains("include=default&include=weather");
            self.0.lock().unwrap().push(req.url.clone());
            Ok(Response::new((self.1)(with), body(with).to_string()))
        }
    }

    fn body(weather: bool) -> Value {
        let values: Vec<Value> = (0..8)
            .map(|i| {
                let mut v = json!({ "timestamp": format!("2026-12-09T{:02}:{:02}:00", 10 + i / 4, i % 4 * 15), "pv_power": 100 * i });
                if weather {
                    v["weather_code"] = json!([45, 45, 3, 3, 3, 48, 48, 48][i]);
                    v["temp"] = json!(i);
                    v["precipitation_mm"] = json!(0.1);
                }
                v
            })
            .collect();
        json!({ "timezone": "Europe/Berlin", "values": values })
    }

    struct P {
        c: PvnodeClient,
        api: Arc<Api>,
        count: Arc<Count>,
        now: Arc<AtomicI64>,
        mem: Arc<Mem>,
        logs: Arc<Mutex<Vec<(String, Value)>>>,
    }

    async fn client(status: fn(bool) -> u16) -> P {
        let r = rig(false);
        let logs: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let (mut env, l2, n2) = (Env::fixed(cfg(), 0), logs.clone(), r.now.clone());
        env.now = Arc::new(move || n2.load(Ordering::SeqCst));
        env.log = Arc::new(move |e: &str, v: Value, _l: &str| l2.lock().unwrap().push((e.into(), v)));
        let store = Arc::new(ForecastStore::new(env.clone()));
        let count = Arc::new(Count::default());
        store.ensure_schema(count.clone()).await.unwrap();
        let api = Arc::new(Api(Mutex::default(), status));
        let quota = Arc::new(PvnodeQuota::new(env.clone(), store.clone()));
        let mut c = PvnodeClient::new(env.clone(), api.clone(), store, Some(quota));
        c.retry_base_ms = 0;
        c.set_weather_sink(FogGuard::new(env, r.mem.clone()));
        P { c, api, count, now: r.now, mem: r.mem, logs }
    }

    #[test]
    fn stunden_aus_viertelstunden() {
        let h = extract_weather(&body(true));
        assert_eq!(h.len(), 2);
        assert_eq!(
            (h[0].ts_ms, h[0].weather_code, h[1].weather_code),
            (DAY0 + 34 * H, Some(45), Some(48)),
            "Ortszeit nach UTC, Gleichstand: der frühere"
        );
        assert_eq!((h[0].temperature_c, h[0].precipitation_mm, h[0].wind_speed_ms), (Some(1.5), Some(0.4), None));
        assert!(extract_weather(&body(false)).is_empty());
        assert!(extract_weather(&json!([])).is_empty());
    }

    #[tokio::test]
    async fn mit_wetter_ein_abruf() {
        let p = client(|_| 200).await;
        assert_eq!(p.c.fetch_forecast().await.unwrap().unwrap().len(), 8);
        assert_eq!((p.api.0.lock().unwrap().len(), p.count.0.load(Ordering::SeqCst)), (1, 1));
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(p.mem.weather.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn abgelehntes_wetter_einmal_ohne_wiederholen_und_merken() {
        for status in [(|w| if w { 422 } else { 200 }) as fn(bool) -> u16, |w| if w { 400 } else { 200 }, |w| if w { 403 } else { 200 }] {
            let p = client(status).await;
            assert_eq!(p.c.fetch_forecast().await.unwrap().unwrap().len(), 8, "Prognose fällt nicht aus");
            assert_eq!((p.api.0.lock().unwrap().len(), p.count.0.load(Ordering::SeqCst)), (2, 1), "ein Abruf gezählt");
            p.now.fetch_add(24 * H, Ordering::SeqCst);
            p.c.fetch_forecast().await.unwrap();
            let urls = p.api.0.lock().unwrap().clone();
            assert_eq!((urls.len(), p.count.0.load(Ordering::SeqCst)), (3, 2), "gemerkt");
            assert!(!urls[2].contains("include"));
            assert_eq!(p.logs.lock().unwrap().iter().filter(|(e, _)| e == "pvnode_weather_unavailable").count(), 1);
            p.now.fetch_add(7 * 24 * H, Ordering::SeqCst);
            p.c.fetch_forecast().await.unwrap();
            assert!(p.api.0.lock().unwrap()[3].contains("include=weather"), "nach einer Woche neu versuchen");
        }
    }

    #[tokio::test]
    async fn andere_fehler_loesen_keinen_zweiten_abruf_aus() {
        for status in [(|_| 429) as fn(bool) -> u16, |_| 401, |_| 404] {
            let p = client(status).await;
            assert!(p.c.fetch_forecast().await.unwrap().is_none());
            assert_eq!((p.api.0.lock().unwrap().len(), p.count.0.load(Ordering::SeqCst)), (1, 0));
        }
    }
}

// ── Ganzer Dienst: Start, Wetterabruf, /api/forecast ────────────────────────────────────────────────────────────

mod dienst {
    use super::*;
    use dvhub_forecast::fetch::{Fetch, FetchError, Request, Response};
    use dvhub_forecast::forecast::{ForecastRuntime, Hooks};
    use dvhub_forecast::sql::{DbResult, Rows, Sql};
    use std::time::Duration;

    struct Empty;
    #[async_trait]
    impl Sql for Empty {
        async fn query(&self, _s: &str, _p: &[Value]) -> DbResult<Rows> {
            Ok(Rows::default())
        }
        async fn batch(&self, _s: &str) -> DbResult<()> {
            Ok(())
        }
    }

    /// pvnode antwortet sofort, das Wetter (morgen Nebel) erst nach der ersten Prognose.
    struct Net(Mutex<Vec<String>>);
    #[async_trait]
    impl Fetch for Net {
        async fn fetch(&self, req: Request) -> Result<Response, FetchError> {
            self.0.lock().unwrap().push(req.url.clone());
            if req.url.contains("api.pvnode.com") {
                let values: Vec<Value> =
                    series(1000.0).iter().map(|r| json!({ "timestamp": r["ts_utc"], "pv_power": r["power_w"] })).collect();
                return Ok(Response::new(200, json!({ "timezone": "Europe/Berlin", "values": values }).to_string()));
            }
            if !req.url.contains("api.open-meteo.com") {
                return Err(FetchError::Network("im Test kein Netz".into()));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            let c = codes([0, 6, 0]);
            let (time, code): (Vec<i64>, Vec<i64>) = c.iter().map(|(t, c)| (t / 1000, *c)).unzip();
            Ok(Response::new(200, json!({ "hourly": { "time": time, "weather_code": code } }).to_string()))
        }
    }

    #[tokio::test]
    async fn vom_wetterabruf_bis_zur_api() {
        let env = Env::fixed(cfg(), DAY0 + H);
        let net = Arc::new(Net(Mutex::default()));
        let replans = Arc::new(Mutex::new(Vec::<String>::new()));
        let r2 = replans.clone();
        let hooks = Hooks { replan: Arc::new(move |r: &str| r2.lock().unwrap().push(r.into())), ..Hooks::default() };
        let sites = Arc::new(dvhub_forecast::vrm_forecast::NumericSiteOnly);
        let rt = ForecastRuntime::new(env, Arc::new(|| Some(Arc::new(Empty) as Arc<dyn Sql>)), net.clone(), 1, sites, hooks);
        assert!(rt.build_forecast_response().await["meta"].get("nebel").is_none(), "vor der ersten Prognose nichts melden");
        rt.start().await;
        for _ in 0..100 {
            if !replans.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(*replans.lock().unwrap(), ["pv_forecast"], "Planer einmal anstoßen");
        let r = rt.build_forecast_response().await;
        assert_eq!(r["meta"]["nebel"]["hinweis"], json!("Nebel erwartet: PV-Prognose für morgen um 50 % gesenkt"));
        assert_eq!(r["meta"]["nebel"]["tage"][0]["tag"], json!("2026-12-09"));
        let noon = |sec: &str| {
            r[sec]["slots"].as_array().unwrap().iter().find(|s| s["start"] == json!(iso(DAY0 + 36 * H))).unwrap()["powerW"].clone()
        };
        assert_eq!((noon("pv"), noon("rawPv")), (json!(500), json!(500)));
        // Derselbe Stand für Planer und Vermarktung.
        let s = rt.slots(dvhub_core::ports::ForecastKind::Pv, DAY0 + 36 * H, DAY0 + 36 * H + 1);
        assert_eq!(s[0].w, 500.0);
        let asked = net.0.lock().unwrap().iter().filter(|u| u.contains("api.pvnode.com")).count();
        assert_eq!(asked, 1, "kein zusätzlicher pvnode-Abruf");
        rt.close();
    }
}

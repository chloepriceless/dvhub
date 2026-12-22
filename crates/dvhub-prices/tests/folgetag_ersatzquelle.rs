//! T6-1/O3-4 (Review 21.12.2026, A-P14-26): Liefert dvhub.online den Folgetag nicht (oder heute nur lückenhaft), fragt die Box
//! Energy-Charts – ab 14:30 plus Versatz je Box und höchstens stündlich. Davor: jede nicht leere Antwort gewann, der
//! Folgetag fehlte bis Mitternacht.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_prices::common::TpResult;
use dvhub_prices::epex_fetch::{LuoxDayAhead, epex_refresh_due};
use dvhub_prices::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_prices::js::{date_parse, iso};
use dvhub_prices::runtime::{PricesRuntime, install};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

const TZ: &str = "Europe/Berlin";
/// 21.12.2026 00:00 Berlin.
const DAY: &str = "2026-12-20T23:00:00Z";

/// Was die Quellen gerade liefern (Slots ab heute 00:00) und wie oft Energy-Charts gefragt wurde.
struct World {
    clock: Arc<FakeClock>,
    rt: Arc<PricesRuntime>,
    dvhub: Arc<Mutex<BTreeSet<i64>>>,
    charts: Arc<Mutex<BTreeSet<i64>>>,
    down: Arc<AtomicBool>,
    asked: Arc<AtomicUsize>,
    cfg: Value,
}

impl World {
    fn new(name: &str, source: &str) -> Self {
        let cfg = json!({"epex": {"enabled": true, "bzn": "DE-LU", "timezone": TZ, "priceSource": source}, "schedule": {"timezone": TZ}});
        let dir = std::env::temp_dir().join(format!("dvhub-folgetag-{}-{name}", std::process::id()));
        let mut c = dvhub_core::empty_config(dir.join("config.json"));
        c.effective_config = cfg.clone();
        let clock = Arc::new(FakeClock::new(date_parse(DAY).unwrap()));
        let ctx = Ctx::for_tests(c, clock.clone(), Paths::for_tests(dir));
        let (dvhub, charts) = (Arc::new(Mutex::new((0..96).collect())), Arc::new(Mutex::new((0..192).collect())));
        let (down, asked) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let (d, e, w, n) = (dvhub.clone(), charts.clone(), down.clone(), asked.clone());
        let ts = |s: &Mutex<BTreeSet<i64>>| s.lock().unwrap().iter().map(|i| date_parse(DAY).unwrap() + i * 900_000).collect::<Vec<_>>();
        // dvhub.online 50, Energy-Charts 70 €/MWh: die Herkunft steht im Preis.
        let fetch = Arc::new(ScriptedFetch::new(move |req, _| {
            if req.url.contains("dvhub.online") {
                let rows: Vec<Value> = ts(&d).into_iter().map(|t| json!({"ts": iso(t), "price": 50.0})).collect();
                return Ok(Response::json(200, &json!({ "data": rows })));
            }
            assert!(req.url.starts_with("https://api.energy-charts.info/price?bzn=DE-LU"), "nur Day-Ahead: {}", req.url);
            n.fetch_add(1, SeqCst);
            if w.load(SeqCst) {
                return Err(FetchError::Network("weg".into()));
            }
            let rows = ts(&e);
            let prices = vec![70.0; rows.len()];
            Ok(Response::json(200, &json!({"unix_seconds": rows.iter().map(|t| t / 1000).collect::<Vec<_>>(), "price": prices})))
        }));
        let rt = Arc::new(PricesRuntime::new(&ctx, fetch, None));
        install(&ctx, rt.clone());
        rt.epex.set_supplement_offset_min(0);
        World { clock, rt, dvhub, charts, down, asked, cfg }
    }

    /// Den echten Takt von `from` bis `to` (Ortszeit in Minuten) alle 15 min laufen lassen.
    async fn run(&self, from: i64, to: i64) {
        for m in (from..to).step_by(15) {
            self.clock.set(date_parse(DAY).unwrap() + m * 60_000);
            self.rt.epex.tick().await;
        }
    }

    /// Preis je Slot, `None` = Lücke.
    fn prices(&self) -> Vec<Option<f64>> {
        let st = self.rt.epex.state();
        let day = date_parse(DAY).unwrap();
        (0..192)
            .map(|i| {
                st["data"].as_array().unwrap().iter().find(|r| r["ts"] == json!(day + i * 900_000)).map(|r| r["eur_mwh"].as_f64().unwrap())
            })
            .collect()
    }
}

const H: i64 = 60;

#[tokio::test]
async fn fehlender_folgetag_kommt_von_energy_charts() {
    let w = World::new("fehlt", "dvhub");
    w.run(12 * H, 14 * H + 30).await;
    assert_eq!(w.asked.load(SeqCst), 0, "vor 14:30 wartet die Box auf dvhub.online");
    w.run(14 * H + 30, 20 * H).await;
    assert_eq!(w.asked.load(SeqCst), 1, "einmal reicht");
    let p = w.prices();
    assert_eq!(p[..96], vec![Some(50.0); 96], "heute bleibt von dvhub.online");
    assert_eq!(p[96..], vec![Some(70.0); 96], "morgen von Energy-Charts");
    let st = w.rt.epex.state();
    assert_eq!(st["sourceByDay"], json!({"2026-12-21": "dvhub", "2026-12-22": "energy_charts"}));
    assert_eq!(st["activeSource"], json!("dvhub"));
    assert!(!epex_refresh_due(Some(&st), &w.cfg, date_parse(DAY).unwrap() + 20 * H * 60_000), "kein weiterer Abruf fällig");
    // Liefert dvhub.online den Tag später vollständig, gilt wieder die Hauptquelle.
    *w.dvhub.lock().unwrap() = (0..192).collect();
    w.rt.epex.fetch_epex_day().await;
    assert_eq!(w.prices(), vec![Some(50.0); 192]);
}

#[tokio::test]
async fn ersatzquelle_hoechstens_stuendlich_und_je_box_versetzt() {
    for (name, down) in [("leer", false), ("aus", true)] {
        let w = World::new(name, "dvhub");
        *w.charts.lock().unwrap() = (0..96).collect();
        w.down.store(down, SeqCst);
        w.rt.epex.set_supplement_offset_min(20);
        w.run(14 * H + 30, 14 * H + 50).await;
        assert_eq!(w.asked.load(SeqCst), 0, "{name}: Versatz 20 min");
        w.run(14 * H + 50, 18 * H + 50).await;
        assert_eq!(w.asked.load(SeqCst), 4, "{name}: 4 Stunden, stündlich");
        assert_eq!(w.rt.epex.state()["ok"], json!(true), "{name}: heute bleibt gültig");
        assert_eq!(w.prices()[..96], vec![Some(50.0); 96], "{name}");
    }
}

/// Heute lückenhaft: Der Tag kommt ganz aus einer Quelle, gemischt wird nicht. Auch vormittags.
#[tokio::test]
async fn lueckenhafter_heutiger_tag_kommt_ganz_von_energy_charts() {
    let w = World::new("luecke", "dvhub");
    w.dvhub.lock().unwrap().retain(|i| !(40..44).contains(i));
    w.run(10 * H, 11 * H).await;
    assert_eq!(w.asked.load(SeqCst), 1);
    assert_eq!(w.prices()[..96], vec![Some(70.0); 96]);
}

/// Vollständige Antwort: Energy-Charts wird nie gefragt.
#[tokio::test]
async fn vollstaendige_antwort_fragt_niemanden_sonst() {
    let w = World::new("voll", "dvhub");
    *w.dvhub.lock().unwrap() = (0..192).collect();
    w.run(0, 24 * H).await;
    assert_eq!(w.asked.load(SeqCst), 0);
}

/// Preisquelle LUOX ohne Folgetag: dieselbe Kette dahinter.
#[tokio::test]
async fn luox_ohne_folgetag_nutzt_die_ersatzquelle() {
    struct Today;
    #[async_trait]
    impl LuoxDayAhead for Today {
        async fn fetch_day_ahead_rows(&self) -> TpResult<Vec<(i64, f64)>> {
            Ok((0..96).map(|i| (date_parse(DAY).unwrap() + i * 900_000, 60.0)).collect())
        }
    }
    let w = World::new("luox", "luox");
    w.rt.epex.set_luox(Arc::new(Today));
    w.run(15 * H, 17 * H).await;
    assert_eq!(w.asked.load(SeqCst), 1);
    let p = w.prices();
    assert_eq!((p[50], p[150]), (Some(60.0), Some(70.0)));
    assert_eq!(w.rt.epex.state()["sourceByDay"]["2026-12-22"], json!("energy_charts"));
}

/// Gegenprüfung P3-7: Vollständig ist ein Tag am Markttag (MEZ), nicht am Ortstag. In einer anderen Zeitzone fehlt am Ortstag
/// sonst immer eine Stunde, und die Box fragte Energy-Charts stündlich, obwohl dvhub.online alles hat.
#[tokio::test]
async fn andere_zeitzone_fragt_nicht_unnoetig() {
    for (tz, bzn) in [("Europe/Berlin", "DE-LU"), ("Europe/Helsinki", "FI"), ("Europe/London", "DE-LU"), ("Atlantic/Canary", "ES")] {
        for missing in [false, true] {
            let name = format!("{tz}, Folgetag fehlt: {missing}");
            let dir = std::env::temp_dir().join(format!("dvhub-markttag-{}-{}-{missing}", std::process::id(), tz.replace('/', "-")));
            let mut c = dvhub_core::empty_config(dir.join("config.json"));
            c.effective_config = json!({"epex": {"enabled": true, "bzn": bzn, "timezone": tz}, "schedule": {"timezone": tz}});
            let t0 = date_parse(DAY).unwrap();
            let clock = Arc::new(FakeClock::new(t0));
            let ctx = Ctx::for_tests(c, clock.clone(), Paths::for_tests(dir));
            let asked = Arc::new(Mutex::new(Vec::new()));
            let main_asked = Arc::new(AtomicUsize::new(0));
            let (c2, a2, m2) = (clock.clone(), asked.clone(), main_asked.clone());
            // Beide Quellen kennen ganze Markttage, den Folgetag ab 13 Uhr MEZ, und liefern nach Tagen in MEZ.
            let fetch = Arc::new(ScriptedFetch::new(move |req, _| {
                let min = (dvhub_core::Clock::now_ms(&*c2) - t0) / 60_000;
                let q =
                    |k: &str| date_parse(&format!("{}T00:00:00+01:00", &req.url.split(&format!("{k}=")).nth(1).unwrap()[..10])).unwrap();
                let charts = req.url.contains("energy-charts");
                let days = 1 + i64::from(min % 1440 >= 13 * 60 && (charts || !missing));
                let known = t0 + (min.div_euclid(1440) + days) * 86_400_000;
                let to = q("end") + if charts { 86_400_000 } else { 0 };
                let ts: Vec<i64> = (q("start")..to.min(known)).step_by(900_000).collect();
                if charts {
                    a2.lock().unwrap().push(min);
                    return Ok(Response::json(
                        200,
                        &json!({"unix_seconds": ts.iter().map(|t| t / 1000).collect::<Vec<_>>(), "price": vec![70.0; ts.len()]}),
                    ));
                }
                m2.fetch_add(1, SeqCst);
                Ok(Response::json(200, &json!({"data": ts.iter().map(|t| json!({"ts": iso(*t), "price": 50.0})).collect::<Vec<_>>()})))
            }));
            let rt = Arc::new(PricesRuntime::new(&ctx, fetch, None));
            install(&ctx, rt.clone());
            rt.epex.set_supplement_offset_min(0);
            for m in (0..1440).step_by(15) {
                clock.set(t0 + m * 60_000);
                rt.epex.tick().await;
            }
            // In Helsinki beginnt um 23 Uhr MEZ ein neuer Ortstag: Erst dann gehört die letzte Stunde des Markttags zum Fenster.
            let want: Vec<i64> = match (missing, tz) {
                (false, _) => vec![],
                (true, "Europe/Helsinki") => vec![14 * 60 + 30, 23 * 60],
                (true, _) => vec![14 * 60 + 30],
            };
            assert_eq!(*asked.lock().unwrap(), want, "{name}");
            // N-3: Auch die Hauptquelle wird nur bei Bedarf gefragt: Start, neuer Ortstag, Folgetag ab 13 Uhr MEZ, sonst alle 6 Stunden.
            let n = main_asked.load(SeqCst);
            assert!(missing || n <= 6, "{name}: dvhub.online {n}-mal am Tag gefragt");
            if missing {
                let st = rt.epex.state();
                let at = |h: i64| {
                    st["data"].as_array().unwrap().iter().find(|r| r["ts"] == json!(t0 + h * 3_600_000)).map(|r| r["eur_mwh"].clone())
                };
                assert_eq!((at(23), at(30), at(46)), (Some(json!(50)), Some(json!(70)), Some(json!(70))), "{name}");
            }
        }
    }
}

//! Vorfall 23.12.2026 (A-P14-29): dvhub.online lieferte um 12:10 Uhr, vor der Auktion, 96 falsche Zeilen für den Folgetag
//! (`verified: false`). Die Box hielt ihn für vollständig und rechnete sechs Stunden damit; die echten Preise stießen
//! keinen neuen Plan an.
#![allow(clippy::unwrap_used)]

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_prices::epex_fetch::{EpexFetcher, EpexHooks, epex_refresh_due};
use dvhub_prices::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_prices::js::{date_parse, iso};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

/// 23.12.2026 00:00 MEZ. Slots und Minuten zählen ab hier, also in Marktzeit.
const DAY: &str = "2026-12-22T23:00:00Z";
const H: i64 = 60;
const TODAY: Range<i64> = 0..96;
const TOMORROW: Range<i64> = 96..192;

fn t0() -> i64 {
    date_parse(DAY).unwrap()
}

/// Slot → (Preis, `verified`; `None` = Feld fehlt).
type Rows = BTreeMap<i64, (f64, Option<bool>)>;

struct World {
    clock: Arc<FakeClock>,
    ctx: Ctx,
    epex: EpexFetcher,
    server: Arc<Mutex<Rows>>,
    /// Energy-Charts erreichbar (liefert dann beide Tage zu 70 €/MWh).
    charts: Arc<AtomicBool>,
    /// Aufrufe des Hakens `tomorrow_arrived`.
    hook: Arc<Mutex<Vec<String>>>,
    cfg: Value,
}

impl World {
    fn new(name: &str, tz: &str) -> Self {
        let cfg = json!({"epex": {"enabled": true, "bzn": "DE-LU", "timezone": tz}, "schedule": {"timezone": tz}});
        let dir = std::env::temp_dir().join(format!("dvhub-unbestaetigt-{}-{name}", std::process::id()));
        let clock = Arc::new(FakeClock::new(t0()));
        let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), clock.clone(), Paths::for_tests(dir));
        let server = Arc::new(Mutex::new(Rows::new()));
        let charts = Arc::new(AtomicBool::new(false));
        let hook = Arc::new(Mutex::new(Vec::new()));
        let (s, c, h, k, g) = (server.clone(), charts.clone(), hook.clone(), clock.clone(), cfg.clone());
        let fetch = Arc::new(ScriptedFetch::new(move |req, _| {
            if req.url.contains("dvhub.online") {
                let row = |(i, (price, verified)): (&i64, &(f64, Option<bool>))| {
                    let mut r = json!({"ts": iso(t0() + i * 900_000), "price": price});
                    if let Some(v) = verified {
                        r["verified"] = json!(v);
                    }
                    r
                };
                return Ok(Response::json(200, &json!({"data": s.lock().unwrap().iter().map(row).collect::<Vec<_>>()})));
            }
            if !c.load(SeqCst) {
                return Err(FetchError::Network("weg".into()));
            }
            let ts: Vec<i64> = (0..192).map(|i| t0() / 1000 + i * 900).collect();
            Ok(Response::json(200, &json!({"unix_seconds": ts, "price": vec![70.0; 192]})))
        }));
        let epex = EpexFetcher::new(
            Arc::new(move || g.clone()),
            fetch,
            Arc::new(move || dvhub_core::Clock::now_ms(&*k)),
            Some(ctx.events.clone()),
            None,
            EpexHooks { tomorrow_arrived: Some(Arc::new(move |d: &str| h.lock().unwrap().push(d.to_string()))), ..EpexHooks::default() },
        );
        epex.set_supplement_offset_min(0);
        World { clock, ctx, epex, server, charts, hook, cfg }
    }

    fn serve(&self, slots: Range<i64>, price: f64, verified: Option<bool>) {
        self.server.lock().unwrap().extend(slots.map(|i| (i, (price, verified))));
    }

    /// Den echten 15-min-Takt von `from` bis vor `to` (Minuten Marktzeit) laufen lassen.
    async fn run(&self, from: i64, to: i64) {
        for m in (from..to).step_by(15) {
            self.clock.set(t0() + m * 60_000);
            self.epex.tick().await;
        }
    }

    /// Gehaltene Preise je Slot.
    fn held(&self) -> BTreeMap<i64, f64> {
        let st = self.epex.state();
        let rows = st["data"].as_array().unwrap();
        rows.iter().map(|r| ((r["ts"].as_i64().unwrap() - t0()) / 900_000, r["eur_mwh"].as_f64().unwrap())).collect()
    }

    fn hooks(&self) -> Vec<String> {
        self.hook.lock().unwrap().clone()
    }

    fn events(&self, name: &str) -> Vec<Value> {
        self.ctx.events.recent(500).iter().filter(|e| e.event == name).map(|e| e.details.clone()).collect()
    }
}

fn flat(slots: Range<i64>, price: f64) -> BTreeMap<i64, f64> {
    slots.map(|i| (i, price)).collect()
}

fn both(today: f64, tomorrow: f64) -> BTreeMap<i64, f64> {
    flat(TODAY, today).into_iter().chain(flat(TOMORROW, tomorrow)).collect()
}

/// a) Der Vorfall.
#[tokio::test]
async fn vorfall_unbestaetigter_folgetag_wird_nicht_benutzt() {
    let w = World::new("vorfall", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(true));
    w.serve(TOMORROW, 78.0, Some(false));
    w.run(12 * H + 10, 13 * H).await;
    assert_eq!(w.held(), flat(TODAY, 50.0), "morgen fehlt noch");
    assert!(!epex_refresh_due(Some(&w.epex.state()), &w.cfg, t0() + (13 * H - 1) * 60_000), "vor 13 Uhr kein Dauerabruf");
    assert!(epex_refresh_due(Some(&w.epex.state()), &w.cfg, t0() + 13 * H * 60_000), "ab 13 Uhr nachfragen");
    w.run(13 * H + 10, 14 * H + 15).await;
    assert_eq!(w.held(), flat(TODAY, 50.0));
    assert_eq!(w.hooks(), Vec::<String>::new());
    assert_eq!(w.events("epex_dayahead_unverified"), vec![json!({"date": "2026-12-24", "slots": 96})], "einmal gemeldet, nicht je Abruf");
    w.serve(TOMORROW, 9.0, Some(true));
    w.run(14 * H + 25, 23 * H).await;
    assert_eq!(w.held(), both(50.0, 9.0), "die echten Preise");
    assert_eq!(w.hooks(), ["2026-12-24"], "genau einmal neu planen");
    assert_eq!(w.events("epex_dayahead_changed"), Vec::<Value>::new());
}

/// b) Der Server bestätigt nicht, Energy-Charts hat den Tag.
#[tokio::test]
async fn unbestaetigt_kommt_ab_halb_drei_von_energy_charts() {
    let w = World::new("charts", "Europe/Berlin");
    w.charts.store(true, SeqCst);
    w.epex.set_supplement_offset_min(15);
    w.serve(TODAY, 50.0, Some(true));
    w.serve(TOMORROW, 78.0, Some(false));
    w.run(12 * H, 14 * H + 45).await;
    assert_eq!(w.held(), flat(TODAY, 50.0), "vor 14:30 plus Versatz");
    w.run(14 * H + 45, 22 * H).await;
    assert_eq!(w.held(), both(50.0, 70.0));
    assert_eq!(w.epex.state()["sourceByDay"], json!({"2026-12-23": "dvhub", "2026-12-24": "energy_charts"}));
    assert_eq!(w.hooks(), ["2026-12-24"]);
}

/// c) Niemand bestätigt: ab 23 Uhr Marktzeit gelten die unbestätigten Werte, damit Mitternacht nicht ohne Preise kommt.
#[tokio::test]
async fn unbestaetigt_gilt_erst_ab_23_uhr() {
    let w = World::new("nacht", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(true));
    w.serve(TOMORROW, 78.0, Some(false));
    w.run(12 * H, 23 * H).await;
    assert_eq!(w.held(), flat(TODAY, 50.0), "bis 22:45 fehlt morgen");
    w.run(23 * H, 23 * H + 15).await;
    assert_eq!(w.held(), both(50.0, 78.0));
    w.run(23 * H + 15, 24 * H + 15).await;
    assert_eq!(w.held(), flat(TOMORROW, 78.0), "nach Mitternacht sind es die Werte von heute");
    assert_eq!(w.hooks(), ["2026-12-24"]);
}

/// c) Unbestätigt füllt nur eine Lücke: Hält die Box morgen schon von Energy-Charts, bleibt es auch nach 23 Uhr dabei.
#[tokio::test]
async fn unbestaetigt_ersetzt_auch_nach_23_uhr_nichts_vollstaendiges() {
    let w = World::new("ersetzt", "Europe/Berlin");
    w.charts.store(true, SeqCst);
    w.serve(TODAY, 50.0, Some(true));
    w.serve(TOMORROW, 78.0, Some(false));
    // Erster Abruf 17:00, der nächste nach dem 6-h-Grundtakt um 23:15.
    w.run(17 * H, 23 * H + 15).await;
    let before = w.epex.state();
    assert_eq!(before["updatedAt"], json!(t0() + 17 * H * 60_000));
    w.run(23 * H + 15, 24 * H).await;
    let after = w.epex.state();
    assert_eq!(after["updatedAt"], json!(t0() + (23 * H + 15) * 60_000), "nach 23 Uhr wurde wirklich abgerufen");
    assert_eq!(w.held(), both(50.0, 70.0));
    assert_eq!(after["sourceByDay"], json!({"2026-12-23": "dvhub", "2026-12-24": "energy_charts"}));
    assert_eq!(after["sourceByDay"], before["sourceByDay"]);
    assert_eq!(w.events("epex_dayahead_changed"), Vec::<Value>::new());
    assert_eq!(w.hooks(), ["2026-12-24"], "nur das Eintreffen um 17 Uhr");
}

/// d) Unbestätigte Zeilen von heute bleiben (19.12.2026: nur eine Quelle).
#[tokio::test]
async fn unbestaetigter_heutiger_tag_bleibt() {
    let w = World::new("heute", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(false));
    w.run(10 * H, 12 * H).await;
    assert_eq!(w.held(), flat(TODAY, 50.0));
    assert_eq!(w.epex.state()["activeSource"], json!("dvhub"));
    assert_eq!(w.events("epex_dayahead_unverified"), Vec::<Value>::new());
}

/// e) Alte und eigene Preisserver ohne das Feld.
#[tokio::test]
async fn antwort_ohne_feld_gilt_als_bestaetigt() {
    let w = World::new("ohne", "Europe/Berlin");
    w.serve(TODAY, 50.0, None);
    w.serve(TOMORROW, 60.0, None);
    w.run(12 * H + 10, 12 * H + 25).await;
    assert_eq!(w.held(), both(50.0, 60.0));
    assert_eq!(w.hooks(), ["2026-12-24"]);
}

/// f) Verworfen wird nach Markttag und Marktzeit. In Lissabon gehört die erste Stunde des neuen Markttags noch zum heutigen
/// Ortstag, in Helsinki die letzte Stunde des heutigen Markttags schon zum morgigen.
#[tokio::test]
async fn andere_zeitzone_verwirft_nach_markttag() {
    // Erster und letzter Slot des Abruffensters (zwei Ortstage) in Marktzeit.
    for (tz, from, to) in [("Europe/Lisbon", 4, 192), ("UTC", 4, 192), ("Europe/Helsinki", 0, 188)] {
        let w = World::new(&tz.replace('/', "-"), tz);
        w.serve(TODAY, 50.0, Some(false));
        w.serve(TOMORROW, 78.0, Some(false));
        w.run(12 * H, 23 * H).await;
        assert_eq!(w.held(), flat(from..96, 50.0), "{tz}: heute ganz, morgen gar nicht");
        assert_eq!(w.events("epex_dayahead_unverified")[0], json!({"date": "2026-12-24", "slots": to - 96}), "{tz}");
        w.run(23 * H, 23 * H + 15).await;
        assert_eq!(w.held().get(&100), Some(&78.0), "{tz}: ab 23 Uhr Marktzeit");
    }
}

/// g) Ändern sich die Preise für morgen noch, wird genau einmal neu geplant; gleicher Inhalt löst nichts aus.
#[tokio::test]
async fn geaenderter_folgetag_plant_genau_einmal_neu() {
    let w = World::new("geaendert", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(true));
    w.serve(TOMORROW, 60.0, Some(true));
    w.run(13 * H, 19 * H).await;
    assert_eq!(w.hooks().len(), 1, "eingetroffen");
    // Der heutige Tag darf sich ändern, ohne dass der Haken für morgen feuert.
    w.serve(0..4, 51.0, Some(true));
    w.epex.fetch_epex_day().await;
    assert_eq!(w.hooks().len(), 1, "gleicher Inhalt für morgen");
    w.serve(100..102, 55.0, Some(true));
    w.serve(110..111, 72.5, Some(true));
    // Der letzte Abruf war um 18:45, der nächste reguläre käme nach 6 h; hier direkt.
    w.epex.fetch_epex_day().await;
    assert_eq!(w.hooks(), ["2026-12-24", "2026-12-24"], "geändert");
    assert_eq!(w.events("epex_dayahead_changed"), vec![json!({"date": "2026-12-24", "slots": 3, "maxDiffEurMwh": 12.5})]);
    assert_eq!(w.events("epex_dayahead_arrived").len(), 1);
    w.epex.fetch_epex_day().await;
    assert_eq!(w.hooks().len(), 2, "unverändert");
}

/// g) Wie am 23.12. im 6-h-Takt und mit anderem Zeitraster: Stundenwerte, später Viertelstunden zum selben Preis.
#[tokio::test]
async fn anderes_zeitraster_im_grundtakt_zaehlt_als_aenderung() {
    let w = World::new("raster", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(true));
    for i in TOMORROW.step_by(4) {
        w.serve(i..i + 1, 60.0, Some(true));
    }
    w.run(13 * H, 13 * H + 15).await;
    assert_eq!(w.held().len(), 96 + 24);
    w.serve(TOMORROW, 60.0, Some(true));
    w.run(13 * H + 15, 19 * H + 15).await;
    assert_eq!(w.hooks().len(), 1, "vor Ablauf der 6 h kein Abruf");
    w.run(19 * H + 15, 23 * H).await;
    assert_eq!(w.hooks().len(), 2);
    assert_eq!(w.held(), both(50.0, 60.0));
    assert_eq!(w.events("epex_dayahead_changed"), vec![json!({"date": "2026-12-24", "slots": 72, "maxDiffEurMwh": 0})]);
}

//! Vorfall 23.12.2026 (A-P14-29): dvhub.online lieferte um 12:10 Uhr, vor der Auktion, 96 falsche Zeilen für den Folgetag
//! (`verified: false`). Die Box hielt ihn für vollständig und rechnete sechs Stunden damit; die echten Preise stießen
//! keinen neuen Plan an. Dazu die Gegenprüfung vom selben Tag (F2-1, F2-2, F2-11): Die Regel gilt je Markttag, heute wie morgen.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_prices::common::TpResult;
use dvhub_prices::epex_fetch::{EpexFetcher, EpexHooks, LuoxDayAhead, epex_refresh_due};
use dvhub_prices::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_prices::js::{date_parse, iso};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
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
    /// Beginn des ersten Markttags; Slots und Minuten zählen ab hier.
    base: i64,
    clock: Arc<FakeClock>,
    ctx: Ctx,
    epex: EpexFetcher,
    server: Arc<Mutex<Rows>>,
    /// Energy-Charts erreichbar (liefert dann beide Tage zu 70 €/MWh).
    charts: Arc<AtomicBool>,
    /// Anfragen an dvhub.online.
    asked: Arc<AtomicUsize>,
    /// Aufrufe des Hakens `tomorrow_arrived`.
    hook: Arc<Mutex<Vec<String>>>,
    cfg: Value,
}

impl World {
    fn new(name: &str, tz: &str) -> Self {
        Self::build(name, json!({"enabled": true, "bzn": "DE-LU", "timezone": tz}), t0())
    }

    fn build(name: &str, epex: Value, base: i64) -> Self {
        let cfg = json!({"schedule": {"timezone": epex["timezone"]}, "epex": epex});
        let dir = std::env::temp_dir().join(format!("dvhub-unbestaetigt-{}-{name}", std::process::id()));
        let clock = Arc::new(FakeClock::new(base));
        let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), clock.clone(), Paths::for_tests(dir));
        let server = Arc::new(Mutex::new(Rows::new()));
        let charts = Arc::new(AtomicBool::new(false));
        let (hook, asked) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
        let n = asked.clone();
        let (s, c, h, k, g) = (server.clone(), charts.clone(), hook.clone(), clock.clone(), cfg.clone());
        let fetch = Arc::new(ScriptedFetch::new(move |req, _| {
            if req.url.contains("dvhub.online") {
                n.fetch_add(1, SeqCst);
                let row = |(i, (price, verified)): (&i64, &(f64, Option<bool>))| {
                    let mut r = json!({"ts": iso(base + i * 900_000), "price": price});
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
            let ts: Vec<i64> = (0..192).map(|i| base / 1000 + i * 900).collect();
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
        World { base, clock, ctx, epex, server, charts, asked, hook, cfg }
    }

    fn serve(&self, slots: Range<i64>, price: f64, verified: Option<bool>) {
        self.server.lock().unwrap().extend(slots.map(|i| (i, (price, verified))));
    }

    /// Den echten 15-min-Takt von `from` bis vor `to` (Minuten Marktzeit) laufen lassen.
    async fn run(&self, from: i64, to: i64) {
        for m in (from..to).step_by(15) {
            self.clock.set(self.base + m * 60_000);
            self.epex.tick().await;
        }
    }

    /// Gehaltene Preise je Slot.
    fn held(&self) -> BTreeMap<i64, f64> {
        let st = self.epex.state();
        let rows = st["data"].as_array().unwrap();
        rows.iter().map(|r| ((r["ts"].as_i64().unwrap() - self.base) / 900_000, r["eur_mwh"].as_f64().unwrap())).collect()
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
    // F2-1: Um Mitternacht wird morgen zu heute, der Server ist weiter unbestätigt. Jetzt fehlt auch noch Energy-Charts.
    w.charts.store(false, SeqCst);
    w.run(24 * H, 24 * H + 15).await;
    assert_eq!(w.held(), flat(TOMORROW, 70.0), "auch als heutiger Tag");
    w.run(24 * H + 15, 36 * H).await;
    assert_eq!(w.held(), flat(TOMORROW, 70.0));
    let st = w.epex.state();
    assert_eq!((&st["ok"], &st["activeSource"]), (&json!(true), &json!("energy_charts")), "die Preise gelten weiter");
    assert_eq!(st["sourceByDay"], json!({"2026-12-24": "energy_charts"}));
    assert_eq!(w.events("epex_dayahead_changed"), Vec::<Value>::new());
    assert_eq!(w.hooks(), ["2026-12-24"], "nur das Eintreffen um 17 Uhr");
}

/// F2-2: Nach der Annahme um 23 Uhr alle 15 min nachfragen. Die Bestätigung um 00:20 bringt andere Preise für heute: melden, neu
/// planen. Danach wieder Grundtakt.
#[tokio::test]
async fn bestaetigung_nach_mitternacht_kommt_an_und_plant_neu() {
    let w = World::new("bestaetigt", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(true));
    w.serve(TOMORROW, 78.0, Some(false));
    w.run(23 * H, 24 * H + 20).await;
    assert_eq!(w.held(), flat(TOMORROW, 78.0));
    assert_eq!(w.asked.load(SeqCst), 6, "jeder Takt fragt");
    w.serve(TOMORROW, 9.0, Some(true));
    w.run(24 * H + 30, 25 * H).await;
    assert_eq!(w.held(), flat(TOMORROW, 9.0));
    // Gezählt wird ab der laufenden Viertelstunde (00:30).
    assert_eq!(w.events("epex_dayahead_changed"), vec![json!({"date": "2026-12-24", "slots": 94, "maxDiffEurMwh": 69})]);
    assert_eq!(w.hooks(), ["2026-12-24", "2026-12-24"], "eingetroffen, geändert");
    w.run(25 * H, 30 * H).await;
    assert_eq!(w.asked.load(SeqCst), 7, "bestätigt: kein Dauerabruf mehr");
}

/// Bestätigt sich der Tag mit denselben Preisen, wird nicht neu geplant, und der Dauerabruf endet.
#[tokio::test]
async fn bestaetigung_mit_gleichen_preisen_loest_nichts_aus() {
    let w = World::new("gleich", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(false));
    w.run(8 * H, 9 * H).await;
    assert_eq!(w.asked.load(SeqCst), 4);
    w.serve(TODAY, 50.0, Some(true));
    w.run(9 * H, 12 * H).await;
    assert_eq!(w.asked.load(SeqCst), 5);
    assert_eq!((w.hooks().len(), w.events("epex_dayahead_changed").len()), (0, 0));
}

/// Unbestätigt darf Unbestätigt ersetzen, auch heute; auch das stößt den Planer an.
#[tokio::test]
async fn unbestaetigt_ersetzt_unbestaetigt() {
    let w = World::new("beide", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(false));
    w.run(8 * H, 8 * H + 15).await;
    w.serve(TODAY, 40.0, Some(false));
    w.run(8 * H + 15, 9 * H).await;
    assert_eq!(w.held(), flat(TODAY, 40.0));
    assert_eq!(w.hooks(), ["2026-12-23"]);
    assert_eq!(w.events("epex_dayahead_changed"), vec![json!({"date": "2026-12-23", "slots": 63, "maxDiffEurMwh": 10})]);
}

/// Ein bestätigter Tag bleibt, wenn derselbe Server ihn später nur noch unbestätigt nennt. Das wird einmal gemeldet.
#[tokio::test]
async fn bestaetigter_heutiger_tag_bleibt() {
    let w = World::new("rueckfall", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(true));
    w.run(5 * H, 5 * H + 15).await;
    w.serve(TODAY, 78.0, Some(false));
    w.epex.fetch_epex_day().await;
    w.epex.fetch_epex_day().await;
    assert_eq!(w.held(), flat(TODAY, 50.0));
    assert_eq!(w.epex.state()["ok"], json!(true));
    assert_eq!(w.events("epex_dayahead_unverified"), vec![json!({"date": "2026-12-23", "slots": 96})]);
    assert!(!epex_refresh_due(Some(&w.epex.state()), &w.cfg, w.base + 6 * H * 60_000), "gehalten ist ein bestätigter Tag");
}

/// Eine Lücke im heutigen Tag füllen unbestätigte Zeilen. Teilweise bestätigt: Bestätigte Werte kommen dazu, gehen aber nicht verloren.
#[tokio::test]
async fn teilweise_bestaetigter_tag() {
    let w = World::new("teil", "Europe/Berlin");
    w.serve(0..90, 50.0, Some(true));
    w.run(5 * H, 5 * H + 15).await;
    assert_eq!(w.held().len(), 90);
    w.serve(90..96, 78.0, Some(false));
    w.epex.fetch_epex_day().await;
    let filled: BTreeMap<i64, f64> = flat(0..90, 50.0).into_iter().chain(flat(90..96, 78.0)).collect();
    assert_eq!(w.held(), filled, "Lücke gefüllt");
    w.serve(0..96, 60.0, Some(false));
    w.epex.fetch_epex_day().await;
    assert_eq!(w.held(), filled, "Unbestätigt verdrängt nichts Bestätigtes");
    w.serve(0..93, 50.0, Some(true));
    w.serve(93..96, 79.0, Some(false));
    w.epex.fetch_epex_day().await;
    assert_eq!((w.held()[&92], w.held()[&93]), (50.0, 79.0), "drei weitere bestätigt");
}

/// F2-1 außerhalb der Marktzeit: Der Tag aus der Ersatzquelle übersteht 23 Uhr, die Markt-Mitternacht und den eigenen Tageswechsel.
#[tokio::test]
async fn ersatzquelle_bleibt_in_jeder_zeitzone() {
    for tz in ["Atlantic/Azores", "Europe/London", "Europe/Helsinki", "Asia/Dubai"] {
        let w = World::new(&format!("ersatz-{}", tz.replace('/', "-")), tz);
        w.charts.store(true, SeqCst);
        w.serve(TODAY, 50.0, Some(true));
        w.serve(TOMORROW, 78.0, Some(false));
        w.run(14 * H, 15 * H).await;
        assert_eq!(w.held()[&100], 70.0, "{tz}");
        for m in (15 * H..30 * H).step_by(15) {
            w.run(m, m + 1).await;
            let wrong = w.held().values().filter(|p| **p == 78.0).count();
            assert_eq!((wrong, w.epex.state()["ok"].clone()), (0, json!(true)), "{tz}, Minute {m}");
        }
        assert_eq!(w.held()[&130], 70.0, "{tz}");
        assert_eq!(w.hooks(), ["2026-12-24"], "{tz}: ein Anstoß");
        assert_eq!(w.events("epex_dayahead_changed"), Vec::<Value>::new(), "{tz}");
    }
}

/// F2-11: Eintreffen und Änderung stoßen den Planer in jeder Zeitzone genau einmal an.
#[tokio::test]
async fn anstoss_in_jeder_zeitzone() {
    for tz in ["Atlantic/Canary", "Europe/London", "Europe/Berlin", "Europe/Helsinki"] {
        let w = World::new(&format!("anstoss-{}", tz.replace('/', "-")), tz);
        w.serve(TODAY, 50.0, Some(true));
        w.serve(TOMORROW, 60.0, Some(true));
        w.run(13 * H, 24 * H).await;
        assert_eq!(w.hooks(), ["2026-12-24"], "{tz}: eingetroffen");
        w.serve(TOMORROW, 65.0, Some(true));
        w.run(24 * H, 31 * H).await;
        assert_eq!(w.hooks(), ["2026-12-24", "2026-12-24"], "{tz}: geändert");
        assert_eq!(w.events("epex_dayahead_changed").len(), 1, "{tz}");
    }
}

/// Tage mit 92 und 100 Viertelstunden: 23-Uhr-Grenze, Schutz über Mitternacht, Bestätigung.
#[tokio::test]
async fn zeitumstellung() {
    for (day, len) in [("2026-03-27T23:00:00Z", 92), ("2026-10-23T22:00:00Z", 100)] {
        for charts in [false, true] {
            let epex = json!({"enabled": true, "bzn": "DE-LU", "timezone": "Europe/Berlin"});
            let w = World::build(&format!("umstellung-{len}-{charts}"), epex, date_parse(day).unwrap());
            let switch = 96..96 + len;
            w.serve(TODAY, 50.0, Some(true));
            w.serve(switch.clone(), 78.0, Some(false));
            w.run(12 * H, 23 * H).await;
            assert_eq!(w.held(), flat(TODAY, 50.0), "{len}: vor 23 Uhr");
            if charts {
                // Vollständig und bestätigt gehalten, dann nur noch unbestätigt.
                w.serve(switch.clone(), 70.0, Some(true));
                w.run(23 * H, 23 * H + 15).await;
                w.serve(switch.clone(), 78.0, Some(false));
                w.run(23 * H + 15, 26 * H).await;
                assert_eq!(w.held(), flat(switch.clone(), 70.0), "{len}");
                continue;
            }
            w.run(23 * H, 26 * H).await;
            assert_eq!(w.held(), flat(switch.clone(), 78.0), "{len}");
            w.serve(switch.clone(), 9.0, Some(true));
            w.run(26 * H, 27 * H).await;
            assert_eq!(w.held(), flat(switch.clone(), 9.0), "{len}: bestätigt");
            assert_eq!(w.hooks().len(), 2, "{len}");
        }
    }
}

/// Neustart: Der Speicher ist leer, die Kennzeichnung kommt mit der ersten Antwort wieder. Heute füllt eine Lücke, morgen wartet.
#[tokio::test]
async fn neustart_fragt_weiter_nach() {
    let w = World::new("neustart", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(false));
    w.serve(TOMORROW, 78.0, Some(false));
    w.run(9 * H, 9 * H + 15).await;
    w.epex.set_state(dvhub_prices::epex_fetch::initial_state());
    w.run(9 * H + 15, 10 * H).await;
    assert_eq!(w.held(), flat(TODAY, 50.0));
    assert_eq!(w.asked.load(SeqCst), 4, "weiter jeder Takt");
}

/// Zonenwechsel: Der gehaltene Tag einer anderen Preiszone schützt nichts und zählt nicht als Änderung.
#[tokio::test]
async fn zonenwechsel_vergleicht_nicht() {
    let w = World::new("zone", "Europe/Berlin");
    w.serve(TODAY, 50.0, Some(true));
    w.run(9 * H, 9 * H + 15).await;
    let mut st = w.epex.state();
    st["bzn"] = json!("FR");
    w.epex.set_state(st);
    w.serve(TODAY, 78.0, Some(false));
    w.run(9 * H + 15, 9 * H + 30).await;
    assert_eq!(w.held(), flat(TODAY, 78.0));
    assert_eq!(w.events("epex_dayahead_changed"), Vec::<Value>::new());
}

/// Preisquelle LUOX ohne Daten: Die Kette dahinter holt die Bestätigung ebenso.
#[tokio::test]
async fn hinter_luox_gilt_dieselbe_regel() {
    struct Leer;
    #[async_trait]
    impl LuoxDayAhead for Leer {
        async fn fetch_day_ahead_rows(&self) -> TpResult<Vec<(i64, f64)>> {
            Ok(Vec::new())
        }
    }
    let epex = json!({"enabled": true, "bzn": "DE-LU", "timezone": "Europe/Berlin", "priceSource": "luox"});
    let w = World::build("luox", epex, t0());
    w.epex.set_luox(Arc::new(Leer));
    w.serve(TODAY, 50.0, Some(false));
    w.run(9 * H, 9 * H + 15).await;
    w.serve(TODAY, 9.0, Some(true));
    w.run(9 * H + 15, 9 * H + 30).await;
    assert_eq!(w.held(), flat(TODAY, 9.0));
    assert_eq!(w.hooks(), ["2026-12-23"]);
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
    // Eine Änderung an schon vergangenen Viertelstunden (00:00–01:00) plant nicht neu.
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

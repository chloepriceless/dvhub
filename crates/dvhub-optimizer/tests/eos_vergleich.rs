//! Mitschnitt für den EOS-Vergleich (`docs/EOS-VERGLEICH.md`): Das Paket aus `GET /api/eos/vergleichspaket` ergibt auf einem
//! frischen Motor denselben Plan, hält ohne Schalter nichts fest und trägt weder Standort noch Zugangsdaten.
//! Alle Werte hier sind erfunden.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use dvhub_core::ports::{LicenseStatus, LicenseView, VehicleView};
use dvhub_core::{Ctx, FakeClock, Paths, Service, Slice};
use dvhub_optimizer::jsdate::iso;
use dvhub_optimizer::ohm_engine::{NATIVE_PATH, OhmEngine};
use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService};
use serde_json::{Map, Value, json};

/// 2026-12-14 (Montag) 05:07 Berlin: der Lauf beginnt mitten in einer Viertelstunde.
const NOW_MS: i64 = 1_797_220_800_000 + 7 * 60_000;
const PATH: &str = "/api/eos/vergleichspaket";

struct Pro;
impl LicenseView for Pro {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: true, ..LicenseStatus::default() }
    }
}

struct Lps;
impl VehicleView for Lps {
    fn evcc_loadpoints(&self) -> Option<Value> {
        let lp = |id: u32, soc: u32| {
            json!({"id": id, "connected": true, "vehicleSocPct": soc, "maxCurrentA": 16, "minCurrentA": 6, "phasesConfigured": 3,
                   "vehicleCapacityWh": 40000})
        };
        Some(json!([lp(1, 40), lp(2, 35)]))
    }
}

fn week(dep: &str, home: &str, min: u32) -> Value {
    let day = |d: u32| json!({"day": d, "departure": dep, "minSocPct": min, "tripSocPct": 10, "homeFrom": home, "homeFromPrevDay": true});
    Value::Array((1..=5).map(day).collect())
}

fn plant(compare: Value, cars: bool, reserve: Option<&str>) -> Value {
    let mut c = json!({
        "timeZone": "Europe/Berlin", "manufacturer": "victron", "wallbox": {"type": "evcc"},
        "controlWrite": {"gridSetpointW": {"enabled": true}},
        "optimizer": {
            "enabled": true, "eosProxy": {"enabled": true}, "primarySource": "eos", "eosOptimizeEv": cars,
            "batteryCapacityWh": 12000, "maxChargeW": 5000, "maxDischargeW": 5000, "roundTripEfficiency": 0.9,
            "hardFloorSocPct": 10, "maxSocPct": 95, "eosOptimizationIntervalSec": 900, "inverterMaxPowerW": 8000,
            "allowGridCharge": true, "gridChargeWithoutMispel": true, "allowGridDischarge": true,
            "tariff": {"feedInMode": "fixed"}, "gridExportLimitW": 6000,
            "eosCompareEnabled": compare,
        },
        "userEnergyPricing": {"costs": {"batteryBaseCtKwh": 2}},
    });
    if cars {
        c["optimizer"].as_object_mut().unwrap().extend(
            json!({
                "evSocSource": "evcc", "evEvccLoadpoint": 1, "evCapacityWh": 40000, "evMaxChargeW": 11000, "evMinSocPct": 60,
                "evDepartureEnabled": true, "evWeeklyDepartures": week("07:00", "17:30", 70),
                "evCars": [{"loadpoint": 2, "evCapacityWh": 40000, "evMaxChargeW": 11000, "evMinSocPct": 50,
                            "evDepartureEnabled": true, "evWeeklyDepartures": week("08:00", "15:00", 60)}],
            })
            .as_object()
            .unwrap()
            .clone(),
        );
    }
    if let Some(mode) = reserve {
        c["optimizer"]["eosReserveSocPct"] = json!(35);
        c["optimizer"]["eosReserveMode"] = json!(mode);
    }
    c
}

struct Box_ {
    ctx: Ctx,
    svc: Arc<OptimizerService>,
    engine: Arc<OhmEngine>,
    now: i64,
}

static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

async fn start(cfg: Value, now: i64) -> Box_ {
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("dvhub-vergleich-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    let mut ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(now)), Paths::for_tests(dir));
    ctx.license = Arc::new(Pro);
    ctx.ports.vehicle_view.install(Arc::new(Lps));
    ctx.state.writer(Slice::Victron).unwrap().set(json!({"soc": 50}));
    let _ = dvhub_ev::services(&ctx);
    let svc = Arc::new(OptimizerService::new());
    svc.timer_loop.store(false, std::sync::atomic::Ordering::SeqCst);
    Arc::new(OptimizerHandle(svc.clone())).start(ctx.clone()).await.unwrap();
    dvhub_optimizer::routes::register(&ctx, svc.clone());
    let engine = svc.engine.lock().unwrap().clone().unwrap();
    Box_ { ctx, svc, engine, now }
}

/// Erfundener Tagesgang; `shift` verschiebt die Last, damit sich Importe unterscheiden.
fn curve(col: &str, i: i64, shift: f64) -> f64 {
    let h = (i as f64 / 4.0) % 24.0;
    let wave = |peak: f64, width: f64| (-((h - peak) / width).powi(2)).exp();
    match col {
        "pvforecast_ac_power" => (6500.0 * wave(12.5, 2.4)).round(),
        "loadforecast_power_w" => (350.0 + shift + 900.0 * wave(7.5, 1.2) + 1700.0 * wave(18.5, 1.8)).round(),
        "elecprice_marketprice_wh" => ((26.0 + 9.0 * wave(18.0, 2.5) - 11.0 * wave(3.0, 2.5)) * 100.0).round() / 1e7,
        _ => 0.00008,
    }
}

const SERIES: [(&str, &str); 4] = [
    ("PVForecastImport", "pvforecast_ac_power"),
    ("LoadImport", "loadforecast_power_w"),
    ("ElecPriceImport", "elecprice_marketprice_wh"),
    ("FeedInTariffImport", "feed_in_tariff_wh"),
];

fn put(e: &OhmEngine, path: &str, body: Value, now: i64) {
    let r = e.handle("PUT", path, Some(body), now);
    assert_eq!(r.status, 200, "{path}: {:?}", r.body);
}

fn feed(e: &OhmEngine, now: i64, from: i64, to: i64, shift: f64) {
    let hour = now.div_euclid(3_600_000) * 3_600_000;
    for (provider, col) in SERIES {
        let data: Map<String, Value> = (from..to).map(|i| (iso(hour + i * 900_000), json!({ col: curve(col, i + 16, shift) }))).collect();
        put(e, &format!("/v1/prediction/import/{provider}?force_enable=true"), json!({"data": data, "tz": "Europe/Berlin"}), now);
    }
}

impl Box_ {
    /// Abgleich, Zeiträume, Prognosen: wie die Brücke vor einem Lauf.
    fn prepare(&self) {
        let sync = self.svc.config_sync.lock().unwrap().clone().unwrap();
        let out = sync.run();
        assert_eq!(out["ok"], json!(true), "Abgleich: {out}");
        put(&self.engine, "/v1/config/prediction/hours", json!(48), self.now);
        put(&self.engine, "/v1/config/optimization/horizon_hours", json!(24), self.now);
        put(&self.engine, "/v1/config/optimization/tail_horizon_hours", json!(20), self.now);
        feed(&self.engine, self.now, -8, 48 * 4, 0.0);
    }

    fn run(&self, soc: &Value) -> Value {
        let r = self.engine.handle("POST", "/v1/optimize", Some(json!({ "soc": soc })), self.now);
        assert_eq!(r.status, 200, "{:?}", r.body);
        native(&self.engine, self.now)
    }

    async fn get(&self) -> (u16, Value) {
        let defs = dvhub_optimizer::routes(&self.ctx);
        let def = defs.iter().find(|d| d.meta.path.as_str() == PATH).unwrap();
        assert_eq!(def.meta.method, http::Method::GET);
        assert_eq!(def.meta.auth, dvhub_core::http::AuthClass::TokenOnly, "Verbrauch und Abfahrten nur mit Token");
        let req = http::Request::builder().uri(PATH).body(axum::body::Body::empty()).unwrap();
        let r = def.handler.call(req, self.ctx.clone()).await;
        assert_eq!(r.headers()[http::header::CACHE_CONTROL], "no-store");
        let status = r.status().as_u16();
        (status, serde_json::from_slice(&axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap()).unwrap())
    }
}

/// Native Lösung ohne die gemessene Rechenzeit.
fn native(e: &OhmEngine, now: i64) -> Value {
    let mut n = e.handle("GET", NATIVE_PATH, None, now).body.unwrap();
    n["statistics"].as_object_mut().unwrap().remove("seconds").unwrap();
    n
}

/// Spielt ein Paket auf einem frischen Motor ab.
fn replay(packet: &Value, now: i64) -> Value {
    let e = OhmEngine::new(now);
    e.set_mark_reserve(true);
    e.set_drop_unplannable_appliances(packet["dienst"]["nicht_planbare_geraete_weglassen"].as_bool().unwrap());
    for a in packet["anfragen"].as_array().unwrap() {
        let r = e.handle(a["method"].as_str().unwrap(), a["path"].as_str().unwrap(), a.get("body").cloned(), now);
        assert_eq!(r.status, 200, "{}: {:?}", a["path"], r.body);
    }
    e.set_vehicle_away(packet["abwesenheiten"].as_object().unwrap().clone());
    let r = e.handle("POST", "/v1/optimize", Some(packet["lauf"].clone()), now);
    assert_eq!(r.status, 200, "{:?}", r.body);
    native(&e, now)
}

fn all_soc() -> Value {
    json!({"battery1": 50, "ev11": 40, "ev22": 35})
}

#[tokio::test]
async fn ohne_schalter_wird_nichts_gemerkt() {
    for off in [Value::Null, json!(false), json!("true")] {
        let b = start(plant(off.clone(), false, None), NOW_MS).await;
        b.prepare();
        b.run(&json!({"battery1": 50}));
        assert!(b.engine.compare_packet(None).is_none(), "{off}");
        let (status, body) = b.get().await;
        assert_eq!((status, &body["error"]), (409, &json!("eos_compare_disabled")), "{off}");
        assert!(body["detail"].as_str().unwrap().contains("optimizer.eosCompareEnabled"));
    }
}

#[tokio::test]
async fn paket_ergibt_auf_frischem_eos_denselben_plan() {
    let b = start(plant(json!(true), true, None), NOW_MS).await;
    b.prepare();
    // Überlappende Pfade: ein Unterpfad ändert ein schon gesendetes Gerät.
    put(&b.engine, "/v1/config/devices/batteries/battery1/min_soc_percentage", json!(15), b.now);
    // Teilweise überschriebene Prognose und ein gelöschter Bereich am Ende.
    feed(&b.engine, b.now, 20, 60, 250.0);
    let gone = format!("/v1/prediction/range?key=elecprice_marketprice_wh&start_datetime={}", iso(b.now + 40 * 3_600_000));
    assert_eq!(b.engine.handle("DELETE", &gone, None, b.now).status, 200);
    let want = b.run(&all_soc());
    let (status, body) = b.get().await;
    assert_eq!((status, &body["ok"], &body["schema"]), (200, &json!(true), &json!(1)));
    let p = &body["paket"];
    assert!(!p["abwesenheiten"].as_object().unwrap().is_empty(), "Abfahrtszeiten fehlen");
    assert_eq!(replay(p, b.now), want, "Plan aus dem Paket");
    let r = &p["ergebnis"];
    assert_eq!((&r["ok"], &r["warmstart"], &r["fehler"]), (&json!(true), &json!(false), &Value::Null));
    assert_eq!(r["ziel_eur"], want["objective"]["total_eur"]);
    assert!(r["ziel_eur"].is_number() && r["rechnen_s"].is_number() && r["dauer_ms"].is_u64(), "{r}");
    assert_eq!(p["beginn"], json!(iso(b.now)));
    let a = &r["aufwand"];
    assert!(a["ram_gilt_fuer"].as_str().unwrap().contains("ganzer DVhub"), "{a}");
    if cfg!(target_os = "linux") {
        for k in ["ram_vorher", "ram_spitze", "ram_nachher"] {
            assert!(a[k]["rss_kb"].as_u64().unwrap() > 1000 && a[k]["swap_kb"].is_u64(), "{k}: {a}");
        }
        assert!(a["cpu_s"].is_number() && a["ram_zuwachs_spitze_kb"].is_i64(), "{a}");
    }
    let size = body.to_string().len();
    assert!(size < 200_000, "Paket {size} Bytes");
    eprintln!("Paket: {size} Bytes, {} Anfragen", p["anfragen"].as_array().unwrap().len());
}

/// Einschalten im laufenden Betrieb: der Abgleich schickt nur Geändertes, das Paket muss trotzdem vollständig sein.
#[tokio::test]
async fn spaet_eingeschaltet_ist_das_paket_vollstaendig() {
    let b = start(plant(json!(false), false, None), NOW_MS).await;
    b.prepare();
    b.engine.set_compare(true);
    let want = b.run(&json!({"battery1": 50}));
    let p = b.engine.compare_packet(None).unwrap();
    assert_eq!(replay(&p["paket"], b.now), want);
}

#[tokio::test]
async fn mitschneiden_aendert_den_plan_nicht_und_aus_verwirft() {
    let (on, off) =
        (start(plant(json!(true), true, Some("soft")), NOW_MS).await, start(plant(json!(false), true, Some("soft")), NOW_MS).await);
    for _ in 0..2 {
        on.prepare();
        off.prepare();
        assert_eq!(on.run(&all_soc()), off.run(&all_soc()));
    }
    let p = on.engine.compare_packet(None).unwrap();
    assert_eq!(p["paket"]["ergebnis"]["warmstart"], json!(true), "zweiter Lauf");
    assert_eq!(p["paket"]["dienst"]["weiche_reserve_merker"], json!(true));
    assert_ne!(p["vorheriges"]["kennung"], p["paket"]["kennung"]);
    let known = on.engine.compare_packet(p["paket"]["kennung"].as_str()).unwrap();
    assert!(known["paket"].get("anfragen").is_none(), "schon bekanntes Paket ohne Anfragen");
    assert_eq!(known["paket"]["ergebnis"], p["paket"]["ergebnis"]);
    assert_eq!(p["vorheriges"]["ergebnis"]["warmstart"], json!(false));
    on.engine.set_compare(false);
    assert!(on.engine.compare_packet(None).is_none());
    on.engine.set_compare(true);
    assert!(on.engine.compare_packet(None).is_none(), "altes Paket nach dem Wiedereinschalten");
}

#[tokio::test]
async fn gescheiterter_lauf_steht_mit_grund_im_paket() {
    let b = start(plant(json!(true), false, None), NOW_MS).await;
    b.prepare();
    let gone = "/v1/prediction/range?key=loadforecast_power_w";
    assert_eq!(b.engine.handle("DELETE", gone, None, b.now).status, 200);
    let r = b.engine.handle("POST", "/v1/optimize", Some(json!({"soc": {"battery1": 50}})), b.now);
    assert_ne!(r.status, 200);
    let p = b.engine.compare_packet(None).unwrap();
    assert_eq!(p["paket"]["ergebnis"]["ok"], json!(false));
    assert!(!p["paket"]["ergebnis"]["fehler"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn weder_standort_noch_zugangsdaten_im_paket() {
    let b = start(plant(json!(true), false, None), NOW_MS).await;
    b.prepare();
    for (path, body) in [
        ("general/latitude", json!(12.3456)),
        ("ems/notify_url", json!("http://geheim.invalid/haken")),
        ("pvforecast/provider_settings", json!({"api_key": "geheim"})),
        ("elecprice", json!({"provider": "ElecPriceImport", "token": "geheim"})),
        ("server/admin", json!("geheim")),
    ] {
        put(&b.engine, &format!("/v1/config/{path}"), body, b.now);
    }
    b.run(&json!({"battery1": 50}));
    let p = b.engine.compare_packet(None).unwrap();
    let text = p.to_string();
    assert!(!text.contains("geheim") && !text.contains("12.3456"), "Geheimnis oder Standort im Paket");
    let omitted = p["paket"]["ausgelassen"].as_array().unwrap();
    for path in ["general/latitude", "ems/notify_url", "pvforecast/provider_settings", "elecprice/token", "server/admin"] {
        assert!(omitted.contains(&json!(path)), "{path} fehlt in {omitted:?}");
    }
}

/// Ein Haushaltsgerät mit Laufzähler: 100 min lang 0, dann 100 min lang 1.
fn dishwasher(b: &Box_) {
    let dev = json!({"appl_dw_1": {"device_id": "appl_dw_1", "consumption_wh": 1000, "duration_h": 1}});
    put(&b.engine, "/v1/config/devices/max_home_appliances", json!(1), b.now);
    put(&b.engine, "/v1/config/devices/home_appliances", dev, b.now);
    for k in 0..40i64 {
        let v = i64::from(k >= 20);
        let path = format!("/v1/measurement/value?key=appl_dw_1.cycles_completed&value={v}&datetime={}", iso(b.now - (40 - k) * 300_000));
        assert_eq!(b.engine.handle("PUT", &path, None, b.now).status, 200);
    }
}

/// Meldungen der Haushaltsgeräte (Verlauf) kommen mit, gleiche aufeinanderfolgende Werte nur einmal.
#[tokio::test]
async fn messwerte_der_geraete_kommen_mit() {
    let b = start(plant(json!(true), false, None), NOW_MS).await;
    b.prepare();
    dishwasher(&b);
    let want = b.run(&json!({"battery1": 50}));
    let p = b.engine.compare_packet(None).unwrap();
    let list = p["paket"]["anfragen"].as_array().unwrap();
    let sent = list.iter().filter(|a| a["path"].as_str().unwrap().starts_with("/v1/measurement/value")).count();
    assert_eq!(sent, 3, "erster Wert, Wechsel, letzter Wert");
    assert_eq!(replay(&p["paket"], b.now), want);
}

/// Beleg gegen ein echtes EOS (docs/EOS-VERGLEICH.md): schreibt Pakete mit erfundenen Werten und der jetzigen Uhrzeit nach
/// `$DVHUB_VERGLEICH_DUMP`, dazu die native Lösung des eingebauten EOS.
#[tokio::test]
async fn pakete_fuer_den_beleg_schreiben() {
    let Ok(dir) = std::env::var("DVHUB_VERGLEICH_DUMP") else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let now = i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap();
    for (name, cars, reserve) in [
        ("akku", false, None),
        ("autos", true, None),
        ("fest", false, Some("window")),
        ("weich", false, Some("soft")),
        ("aufschlag", false, Some("load_margin")),
        ("geraet", false, None),
        ("boerse", false, None),
    ] {
        let mut cfg = plant(json!(true), cars, reserve);
        if name == "boerse" {
            // Direktvermarktung zum Börsenpreis, Bezugsgrenze am Netzanschluss.
            cfg["optimizer"]["tariff"]["feedInMode"] = json!("spot");
            cfg["gridConnection"] = json!({"limitKw": 3.0});
        }
        let b = start(cfg, now).await;
        b.prepare();
        if name == "geraet" {
            dishwasher(&b);
        }
        b.run(&if cars { all_soc() } else { json!({"battery1": 50}) });
        let full = b.engine.handle("GET", NATIVE_PATH, None, now).body.unwrap();
        std::fs::write(format!("{dir}/{name}.paket.json"), b.get().await.1.to_string()).unwrap();
        std::fs::write(format!("{dir}/{name}.dvhub.json"), full.to_string()).unwrap();
    }
}

/// Zweiter Teil des Belegs: `$DVHUB_VERGLEICH_NACH` enthält je Paket die Lösung des fremden EOS (`<name>.fremd.json`). Der
/// eingebaute Motor rechnet dasselbe Paket mit der Uhrzeit, zu der das fremde EOS begann (auf 1 ms genau, das fremde rechnet
/// mit Mikrosekunden). Der Zielwert muss gleich sein; Stellwerte dürfen nur abweichen, wo zwei Stellungen gleich viel kosten.
#[tokio::test]
async fn fremdes_eos_plant_dasselbe() {
    let Ok(dir) = std::env::var("DVHUB_VERGLEICH_NACH") else { return };
    let read = |p: String| -> Option<Value> { Some(serde_json::from_str(&std::fs::read_to_string(p).ok()?).unwrap()) };
    let changed = |a: &Value, b: &Value| -> usize {
        let (a, b) = (a["controls"].as_object().unwrap(), b["controls"].as_object().unwrap());
        assert!(a.keys().eq(b.keys()));
        a.iter().map(|(k, v)| v.as_array().unwrap().iter().zip(b[k].as_array().unwrap()).filter(|(x, y)| x != y).count()).sum()
    };
    let eur = |v: &Value| v["objective"]["total_eur"].as_f64().unwrap();
    for (name, same_problem) in
        [("akku", true), ("autos", true), ("fest", true), ("geraet", true), ("boerse", true), ("weich", false), ("aufschlag", false)]
    {
        let Some(other) = read(format!("{dir}/{name}.fremd.json")) else { continue };
        let packet = read(format!("{dir}/{name}.paket.json")).unwrap()["paket"].clone();
        let at = dvhub_optimizer::jsdate::date_parse(other["observation_datetime"].as_str().unwrap()).unwrap();
        let (own, later) = (replay(&packet, at), replay(&packet, at + 1));
        let delta = eur(&other) - eur(&own);
        eprintln!(
            "BELEG {name}: Warmstart {}, andere Stellwerte {} (eingebautes EOS 1 ms später: {}), Zielwert {delta:+.1e} €",
            other["warm_started"],
            changed(&own, &other),
            changed(&own, &later)
        );
        // Ein Warmstart des fremden EOS beginnt die Suche an einem anderen Plan und darf woanders enden.
        assert!(!same_problem || other["warm_started"] == json!(true) || delta.abs() < 1e-6, "{name}: {delta}");
    }
}

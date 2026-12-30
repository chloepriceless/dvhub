//! Feldabgleich (Review T16, 21.12.2026): Eine Anlage mit lauter verschiedenen Werten geht den echten Weg (Einstellungen →
//! Abgleich → Prognose-Push → Motor), und jedes Feld der Kern-Eingabe wird gegen das Eingestellte geprüft. Die Paritätstests
//! zeigen nur, dass Rust wie Python rechnet, nicht, dass die Eingabe stimmt (T16-1, PL-4 und PL-5 lagen alle dort).
//! Ein neues Feld im Kern macht den Test rot, bis hier steht, woher es kommt.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::ports::{ForecastKind, ForecastSlot, ForecastSource, LicenseStatus, LicenseView, MarketValues, TariffModel, VehicleView};
use dvhub_core::{Ctx, FakeClock, Paths, Service, Slice};
use dvhub_optimizer::jsdate::iso;
use dvhub_optimizer::ohm_engine::resolve::Task;
use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;

/// 14.12.2026 (Montag) 00:00 Berlin.
const NOW: i64 = 1_797_202_800_000;
const SLOT: i64 = 900_000;

struct Pro;
impl LicenseView for Pro {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: true, ..LicenseStatus::default() }
    }
}

struct Fc(Value);
#[async_trait]
impl ForecastSource for Fc {
    fn slots(&self, _k: ForecastKind, _f: i64, _t: i64) -> Vec<ForecastSlot> {
        Vec::new()
    }
    async fn forecast_response(&self) -> Option<Value> {
        Some(self.0.clone())
    }
    fn version(&self) -> u64 {
        1
    }
}

/// Der echte Tarif aus `dvhub-prices`.
struct Tariff;
impl TariffModel for Tariff {
    fn resolve_user_import_price_ct_kwh_for_slot_with_tz(&self, ts: &str, ct: Option<f64>, tz: &str, pricing: &Value) -> Option<f64> {
        let store = dvhub_prices::price_store::ProviderStore::default();
        let row = json!({"ts": ts, "ct_kwh": ct});
        dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(&store, Some(&row), pricing, tz)
    }
    fn resolve_user_import_price_ct_kwh_for_slot(&self, ts: &str, ct: Option<f64>, pricing: &Value) -> Option<f64> {
        self.resolve_user_import_price_ct_kwh_for_slot_with_tz(ts, ct, "Europe/Berlin", pricing)
    }
}

/// Marktwerte des Vorjahres (2025).
struct Values(Value);
#[async_trait]
impl MarketValues for Values {
    async fn solar_market_values(&self, year: i32) -> Value {
        if year == 2025 { self.0.clone() } else { Value::Null }
    }
}

/// Ladepunkt mit angestecktem (`true`) oder abwesendem Auto.
struct Loadpoint(bool);
impl VehicleView for Loadpoint {
    fn evcc_loadpoints(&self) -> Option<Value> {
        Some(json!([{"id": 1, "connected": self.0, "vehicleSocPct": 41, "maxCurrentA": 16, "minCurrentA": 6, "phasesConfigured": 3}]))
    }
}

// Prognosen: je Viertelstunde ein eigener Wert, damit eine Verschiebung um einen Slot auffällt.
fn pv(i: i64) -> f64 {
    1000.0 + 7.0 * i as f64
}
fn load(i: i64) -> f64 {
    400.0 + 3.0 * i as f64
}
/// Börsenpreis [ct/kWh]; Slots 20 bis 23 negativ. Schritt 0,011: kein Bezugspreis liegt genau auf der Rundungsgrenze.
fn spot(i: i64) -> f64 {
    if (20..24).contains(&i) { -2.0 } else { 5.0 + 0.011 * i as f64 }
}

fn settings() -> Value {
    json!({
        "timeZone": "Europe/Berlin", "manufacturer": "victron", "wallbox": {"type": "evcc"},
        "optimizer": {
            "enabled": true, "eosProxy": {"enabled": true}, "primarySource": "eos", "eosOptimizationIntervalSec": 900,
            "batteryCapacityWh": 33000, "maxChargeW": 7000, "maxDischargeW": 9000, "roundTripEfficiency": 0.81,
            "hardFloorSocPct": 12, "maxSocPct": 93, "inverterMaxPowerW": 11000, "gridExportLimitW": 8000,
            "allowGridDischarge": true, "allowGridCharge": true, "gridChargeWithoutMispel": true, "eosReserveValueCtKwh": null,
            "tariff": {"feedInMode": "spot", "feedInIncludeMarketPremium": true},
            "eosOptimizeEv": true, "evSocSource": "evcc", "evEvccLoadpoint": 1, "evCapacityWh": 61000, "evMaxChargeW": 10350,
            "evMinSocPct": 72, "evMaxSocPct": 86,
        },
        "gridConnection": {"limitKw": 17, "marginW": 600},
        "userEnergyPricing": {
            "mode": "dynamic", "applicableValueOverrideCtKwh": 7.5,
            "dynamicComponents": {"energyMarkupCtKwh": 2, "gridChargesCtKwh": 8, "leviesAndFeesCtKwh": 4, "vatPct": 19},
            "costs": {"batteryBaseCtKwh": 2.5},
        },
    })
}

/// Der echte Weg bis zur Aufgabe, die der Kern bekommt.
async fn task(tag: &str, cfg: Value) -> Task {
    task_with(tag, cfg, true).await
}

async fn task_with(tag: &str, cfg: Value, plugged: bool) -> Task {
    task_values(tag, cfg, plugged, json!({"annualCtKwhByYear": {"2025": 4.5}})).await
}

async fn task_values(tag: &str, cfg: Value, plugged: bool, market_values: Value) -> Task {
    let dir = std::env::temp_dir().join(format!("dvhub-feldabgleich-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Letzter bekannter Ladestand des Autos, drei Stunden alt (für die Schätzung bei Rückkehr).
    std::fs::write(dir.join("ev-soc-last.json"), json!({"pct": 41, "source": "evcc", "atMs": NOW - 3 * 3_600_000}).to_string()).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    let mut ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(NOW)), Paths::for_tests(dir));
    ctx.license = Arc::new(Pro);
    let row = |i: i64, key: &str, v: f64| json!({"start": iso(NOW + i * SLOT), "end": iso(NOW + (i + 1) * SLOT), key: v});
    let slots = |key: &str, f: fn(i64) -> f64| (0..4 * 96).map(|i| row(i, key, f(i))).collect::<Vec<_>>();
    ctx.ports.forecast.install(Arc::new(Fc(json!({
        "pv": {"slots": slots("powerW", pv)}, "load": {"slots": slots("powerW", load)}, "price": {"slots": slots("ctKwh", spot)},
    }))));
    ctx.ports.tariff_model.install(Arc::new(Tariff));
    ctx.ports.market_values.install(Arc::new(Values(market_values)));
    ctx.ports.vehicle_view.install(Arc::new(Loadpoint(plugged)));
    ctx.state.writer(Slice::Victron).unwrap().set(json!({"soc": 47}));
    let _ = dvhub_ev::services(&ctx);
    let svc = Arc::new(OptimizerService::new());
    svc.timer_loop.store(false, std::sync::atomic::Ordering::SeqCst);
    Arc::new(OptimizerHandle(svc.clone())).start(ctx.clone()).await.unwrap();
    let eos = svc.eos_service().unwrap();
    let synced = eos.config_sync();
    assert_eq!(synced["ok"], json!(true), "{synced}");
    let res = eos.push().await;
    assert_eq!(res["pushed"].as_array().map_or(0, Vec::len), 4, "Prognosen angekommen: {res}");
    // Die Wertstufen des Autos rechnen mit den gesendeten Preisen: zweiter Abgleich wie im Betrieb vor jedem Lauf.
    let synced = eos.config_sync();
    assert_eq!(synced["ok"], json!(true), "{synced}");
    let mut soc = json!({"battery1": 47});
    if ctx.config.effective()["optimizer"]["eosOptimizeEv"] == json!(true) {
        soc["ev11"] = json!(41);
    }
    eos.engine.task(soc.as_object().unwrap(), NOW).unwrap_or_else(|e| panic!("Aufgabe: {e:?}"))
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok())
}

fn same(got: &Value, want: &Value) -> bool {
    match (got, want) {
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y)),
        _ => match (num(got), num(want)) {
            (Some(a), Some(b)) => (a - b).abs() <= 1e-9 * b.abs().max(1e-3),
            _ => got == want,
        },
    }
}

/// Jedes Feld von `got` steht in `want` und stimmt; `want` nennt keins, das es nicht gibt.
fn compare(what: &str, got: &Value, want: &Value) {
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<BTreeSet<_>>();
    assert_eq!(keys(got), keys(want), "{what}: Felder ohne geprüfte Herkunft bzw. weggefallene Felder");
    let wrong: Vec<String> = want
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, w)| !same(&got[k.as_str()], w))
        .map(|(k, w)| format!("{k}: Kern {} statt {w}", got[k.as_str()]))
        .collect();
    assert!(wrong.is_empty(), "{what}:\n{}", wrong.join("\n"));
}

/// Kurve des Akkus aus der Rundlauf-Zahl: Form upstream `generic-lfp`, höchster Wert √(Rundlauf), bei `w` Watt.
fn battery_eta(w: f64) -> f64 {
    let shape =
        [(0.05, 0.975), (0.1, 0.975), (0.25, 0.97), (0.5, 0.96)].map(|(c, e): (f64, f64)| (c, (e / 0.975 * 0.9 * 1e6).round() / 1e6));
    let c = (w / 33_000.0).max(shape[0].0);
    let i = (1..shape.len()).find(|i| c <= shape[*i].0).unwrap();
    let ((a, x), (b, y)) = (shape[i - 1], shape[i]);
    x + (c - a) / (b - a) * (y - x)
}

fn battery_curve(max_w: f64) -> Vec<Value> {
    (0..=20).map(|i| i as f64 / 20.0).map(|f| json!([f, battery_eta(f * max_w)])).collect()
}

fn slots(n: std::ops::Range<i64>, f: impl Fn(i64) -> f64) -> Vec<f64> {
    n.map(f).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jedes_feld_der_kern_eingabe_kommt_aus_den_einstellungen() {
    let t = task("voll", settings()).await;
    let p = &t.kernel["problem"];
    compare(
        "Akku",
        &p["batteries"][0],
        &json!({
            "capacity_wh": 33000, "initial_soc_pct": 47, "min_soc_pct": 12, "max_soc_pct": 93,
            "max_charge_power_w": 7000, "max_discharge_power_w": 9000,
            "charge_power_limit_w_by_soc": vec![7000; 101], "discharge_power_limit_w_by_soc": vec![9000; 101],
            "charging_efficiency": battery_eta(7000.0), "discharging_efficiency": battery_eta(9000.0),
            "charging_efficiency_curve": battery_curve(7000.0), "discharging_efficiency_curve": battery_curve(9000.0),
            "lcos_per_kwh": 0.025,
            "charge_rates": [0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1],
            // Fest: DVhub hat dafür keine Einstellung.
            "peak_shaving": false, "charge_power_step_w": null, "is_vehicle": false, "available": null,
            // Reserve und Vollladung aus.
            "discharge_floor_pct": null, "full_charge_hold_slots": 0,
        }),
    );
    let inverters = p["inverters"].as_array().unwrap();
    assert_eq!(inverters.len(), 1);
    compare(
        "Wechselrichter",
        &inverters[0],
        &json!({
            "max_power_w": 11000, "battery_index": 0, "max_ac_charge_power_w": 7000,
            // Ohne gemessene Kurve steckt der Verlust im Akku (Rundlauf-Zahl).
            "dc_to_ac_efficiency": 1, "ac_to_dc_efficiency": 1,
            "dc_to_ac_efficiency_curve": [[0, 1], [1, 1]], "ac_to_dc_efficiency_curve": [[0, 1], [1, 1]],
            "dc_to_ac_efficiency_reference_load_fraction": 0.06, "ac_charge_limits_total_charge": false, "standby_power_w": 0,
        }),
    );
    compare("Netz", &p["grid"], &json!({"import_limit_w": 16400, "export_limit_w": 8000}));
    assert_eq!(p["vehicles"].as_array().map(Vec::len), Some(1));
    let car = &p["vehicles"][0];
    // Höchst-Ladestand 100 statt der eingestellten 86: Er gilt wie in Node nur mit Wochenplan (`ev_targets.rs`), hier ist keiner.
    for (k, w) in [("capacity_wh", 61000), ("initial_soc_pct", 41), ("max_charge_power_w", 10350), ("max_soc_pct", 100)] {
        assert!(same(&car[k], &json!(w)), "Auto {k}: {} statt {w}", car[k]);
    }
    assert_eq!(car["is_vehicle"], json!(true));
    assert_eq!(t.vehicle_targets[0].map(|x| x.0), Some(72.0), "Mindest-Ladestand des Autos");

    // Reihen: Steuerfenster ab jetzt, danach der Rest der Vorschau. Leistung → Wh je Viertelstunde, ct/kWh → €/Wh.
    let n = p["pv_wh"].as_array().unwrap().len() as i64;
    let tail = p["tail_pv_wh"].as_array().unwrap().len() as i64;
    assert!(n >= 96 && tail > 0, "{n} + {tail} Slots");
    // Der Tarif rundet auf 0,01 ct.
    let import = |i: i64| ((spot(i) + 2.0 + 8.0 + 4.0) * 119.0).round() / 1e7;
    // Einspeisewert: Börsenpreis plus Marktprämie (7,5 − 4,5 ct), bei negativem Preis ohne Prämie (§ 51 EEG).
    let feed = |i: i64| (spot(i) + if spot(i) >= 0.0 { 3.0 } else { 0.0 }) / 100_000.0;
    compare(
        "Aufgabe",
        p,
        &json!({
            "slot_duration_h": 0.25, "first_slot_fraction": 1, "direct_marketing": true, "load_margin_wh": [],
            "pv_wh": slots(0..n, |i| pv(i) / 4.0), "load_wh": slots(0..n, |i| load(i) / 4.0),
            "import_price_per_wh": slots(0..n, import), "feed_in_tariff_per_wh": slots(0..n, feed),
            "tail_pv_wh": slots(n..n + tail, |i| pv(i) / 4.0), "tail_load_wh": slots(n..n + tail, |i| load(i) / 4.0),
            "tail_import_price_per_wh": slots(n..n + tail, import), "tail_feed_in_tariff_per_wh": slots(n..n + tail, feed),
            // Oben einzeln geprüft bzw. in dieser Anlage leer.
            "batteries": p["batteries"], "vehicles": p["vehicles"], "inverters": p["inverters"], "grid": p["grid"],
            "appliances": [], "appliance_cycles": [], "thermal": [],
        }),
    );
    // T16-4: Eine periodische Vollladung hat DVhub nicht als Einstellung, der Kern plant keine.
    assert_eq!(t.kernel["objective_settings"]["full_charge_targets"], json!([null]));
}

/// Gegenprüfung P2-2: Der Schalter „Akku ins Netz“ sperrt im Kern nur den Verkauf aus dem Akku. Direktvermarktung der PV (Abregeln
/// bei negativem Preis) und das Aufschieben des PV-Ladens zugunsten des Verkaufs (`pv_charge_switchable`) bleiben.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn akku_ins_netz_sperrt_nur_den_akku() {
    let mut problems = Vec::new();
    for (allow, levels) in [(json!(true), json!([[0.25, 0.5, 0.75, 1]])), (json!(false), json!([[]])), (Value::Null, json!([[]]))] {
        let mut c = settings();
        c["optimizer"]["allowGridDischarge"] = allow.clone();
        let t = task(&format!("verkauf-{allow}"), c).await;
        let s = &t.kernel["search_settings"];
        assert!(same(&s["battery_export_levels"], &levels), "{allow}: {}", s["battery_export_levels"]);
        assert_eq!(s["battery_pv_switchable"], json!([true]), "{allow}");
        let o = &t.kernel["objective_settings"];
        let tail = if allow == json!(true) { json!([1, 0.75, 0.5, 0.25]) } else { json!([]) };
        assert!(same(&o["terminal_value"]["tail_export_rates"], &tail), "{allow}: Nachlauf {}", o["terminal_value"]["tail_export_rates"]);
        assert_eq!(t.kernel["problem"]["direct_marketing"], json!(true), "{allow}: PV bleibt in der Direktvermarktung");
        problems.push(t.kernel["problem"].clone());
    }
    assert!(problems.windows(2).all(|w| w[0] == w[1]), "sonst ändert sich an der Aufgabe nichts");
}

/// Dieselbe Anlage mit den Gegenstücken: feste Vergütung, kein Netzladen, Reserve, kein Auto, Stundenraster.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn feste_verguetung_ohne_netzladen_mit_reserve() {
    let mut c = settings();
    let o = &mut c["optimizer"];
    o["tariff"] = json!({"feedInMode": "fixed", "feedInCtKwh": 8.11});
    o["allowGridCharge"] = json!(false);
    o["eosOptimizeEv"] = json!(false);
    o["eosOptimizationIntervalSec"] = json!(3600);
    o["eosReserveSocPct"] = json!(31);
    o["gridExportLimitW"] = Value::Null;
    c["gridConnection"] = Value::Null;
    let t = task("fest", c).await;
    let p = &t.kernel["problem"];
    assert!(same(&p["slot_duration_h"], &json!(1)));
    assert_eq!(p["direct_marketing"], json!(false), "Akku darf bei fester Vergütung nicht einspeisen");
    assert!(same(&p["inverters"][0]["max_ac_charge_power_w"], &json!(0)), "Netzladen aus: {}", p["inverters"][0]);
    assert!(same(&p["batteries"][0]["max_charge_power_w"], &json!(7000)), "PV-Laden bleibt");
    assert_eq!(p["vehicles"], json!([]));
    assert_eq!(p["grid"]["export_limit_w"], Value::Null);
    assert!(num(&p["grid"]["import_limit_w"]).is_none_or(|w| w >= 1e8), "keine Bezugsgrenze: {}", p["grid"]);
    assert!(t.reserve || t.soft, "Reserve angekommen");
    // Stunde 5 ist negativ: feste Vergütung setzt aus, sonst 8,11 ct.
    for (h, ct) in [(4usize, 8.11), (5, 0.0), (6, 8.11)] {
        assert!(same(&p["feed_in_tariff_per_wh"][h], &json!(ct / 100_000.0)), "Stunde {h}: {}", p["feed_in_tariff_per_wh"][h]);
    }
    assert!(same(&p["load_wh"][2], &json!((8..12).map(load).sum::<f64>() / 4.0)));
}

/// Auto mit aktivem Wochenplan: Mindest- und Höchst-Ladestand, Frist, Ladebeginn und Wertstufen; angesteckt (Abfahrt heute 7 Uhr)
/// und noch unterwegs (Rückkehr heute 17:30, Abfahrt morgen 7 Uhr).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_mit_wochenplan() {
    for (first_day, plugged) in [(1, true), (2, false)] {
        let mut c = settings();
        let o = &mut c["optimizer"];
        o["evDepartureEnabled"] = json!(true);
        o["evWeeklyDepartures"] = (first_day..=5)
            .map(|d| json!({"day": d, "departure": "07:00", "minSocPct": 64, "tripSocPct": 20, "homeFrom": "17:30", "homeFromPrevDay": true}))
            .collect();
        o["evValueMarginCt"] = json!(0);
        let t = task_with(&format!("wochenplan-{first_day}"), c, plugged).await;
        let car = &t.kernel["problem"]["vehicles"][0];
        // 6 bis 16 A dreiphasig, höchstens 10,35 kW: 4140 W sind 0,4 davon.
        let rates = json!([0, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1]);
        for (k, w) in
            [("capacity_wh", json!(61000)), ("max_soc_pct", json!(86)), ("max_charge_power_w", json!(10350)), ("charge_rates", rates)]
        {
            assert!(same(&car[k], &w), "angesteckt {plugged}, {k}: {} statt {w}", car[k]);
        }
        // Unterwegs beginnt das Laden mit der Rückkehr um 17:30 (Slot 70).
        let available =
            if plugged { Value::Null } else { (0..t.kernel["problem"]["pv_wh"].as_array().unwrap().len()).map(|i| i >= 70).collect() };
        assert_eq!(car["available"], available, "angesteckt {plugged}: Ladebeginn");
        let target = &t.kernel["objective_settings"]["vehicle_targets"][0];
        assert!(same(&target["target_soc_pct"], &json!(64)), "{target}");
        assert_eq!(target["deadline_slot"], json!(if plugged { 28 } else { 96 + 28 }), "Abfahrt 7 Uhr");
        // Über dem Mindestziel bis zum Höchst-Ladestand: jede weitere kWh höchstens so viel wert wie die davor und wie der teuerste Bezug.
        let steps: Vec<(f64, f64)> =
            target["value_steps"].as_array().unwrap().iter().map(|s| (num(&s[0]).unwrap(), num(&s[1]).unwrap())).collect();
        assert_eq!(steps.last().map(|s| s.0), Some(86.0), "{steps:?}");
        assert!(steps[0].0 > 64.0 && steps.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 >= w[1].1), "{steps:?}");
        assert!(steps.iter().all(|s| s.1 > 0.0 && s.1 < 0.28), "€/kWh: {steps:?}");
    }
}

/// N-5: `min_charge_power_w` (fest 50 W) steht nicht selbst in der Kern-Eingabe, es streicht die Ladestufen darunter: Bei 400 W
/// Ladeleistung fällt die Stufe 0,1 (40 W) weg.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kleinste_ladeleistung_des_akkus() {
    let mut c = settings();
    c["optimizer"]["maxChargeW"] = json!(400);
    let t = task("mindestleistung", c).await;
    let rates = &t.kernel["problem"]["batteries"][0]["charge_rates"];
    assert!(same(rates, &json!([0, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1])), "{rates}");
}

/// Der amtliche Jahresmarktwert erscheint erst im Lauf des Januars. Bis dahin rechnet der Planer die Marktprämie mit dem laufenden Wert
/// desselben Jahres; ist der amtliche da, gilt er. Ohne beide bleibt es beim Börsenpreis.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn marktpraemie_im_januar_mit_laufendem_jahreswert() {
    for (i, (values, premium_ct)) in [
        (json!({"annualCtKwhByYear": {"2024": 4.6}, "runningAnnualCtKwh": 4.4}), 3.1),
        (json!({"annualCtKwhByYear": {"2025": 4.5}, "runningAnnualCtKwh": 4.4}), 3.0),
        (json!({"annualCtKwhByYear": {}, "runningAnnualCtKwh": null}), 0.0),
    ]
    .into_iter()
    .enumerate()
    {
        let t = task_values(&format!("januar-{i}"), settings(), true, values).await;
        let got = &t.kernel["problem"]["feed_in_tariff_per_wh"][0];
        assert!(same(got, &json!((spot(0) + premium_ct) / 100_000.0)), "Fall {i}: {got}");
    }
}

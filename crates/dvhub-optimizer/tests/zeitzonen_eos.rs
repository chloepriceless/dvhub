//! Z6 (Plan `.planning/pakete/ZEITVARIABLE-TARIFE.md`, A-P14-23): EOS-Preisreihe mit Octopus-Heat-Bändern Ende zu Ende.
//! Der Prognose-Push (`push_once`) rechnet den Bezugspreis je Slot mit dem echten Auflöser (`dvhub-prices`): über den
//! ganzen Horizont samt aufgefüllter Prognose-Slots, über die Zeitraumgrenze LichtBlick (Anbieterpreis bis 08.01.) →
//! Heat (ab 09.01.) um Mitternacht Ortszeit, mit Rückfall auf den Spot bei fehlendem Preis. Stündliche Marktzeilen gehen
//! mit Bändern viertelstündlich in die Reihe (Band 10:15–10:45 bleibt erhalten). Der Planer (OHMRAKEL im Prozess) lädt
//! aus dieser Reihe im Niedrigband.
#![allow(clippy::unwrap_used)]

use dvhub_core::{Ctx, FakeClock, Paths, Service};
use dvhub_optimizer::eos_push::{BridgeMem, PushDeps, PushInput, push_once_as};
use dvhub_optimizer::eos_run::{EosRunState, ForecastInput, run_ohm};
use dvhub_optimizer::jsdate::iso;
use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService};
use dvhub_prices::price_outlook::{Outlook, fill_price_slots_from_outlook};
use dvhub_prices::price_store::ProviderStore;
use eos_genetic::facade::store::Store;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

const H: i64 = 3_600_000;
const Q: i64 = 900_000;
/// 08.01.2027 00:00 Berlin (UTC+1).
const D8: i64 = 1_799_362_800_000;
/// 09.01.2027 00:00 Berlin: erster Tag von Octopus Heat.
const D9: i64 = D8 + 24 * H;
const NIEDRIG: f64 = 25.91;
const STANDARD: f64 = 32.92;
const HOCH: f64 = 37.91;

/// Ortsstunde (Berlin, Januar) eines UTC-Zeitpunkts.
fn local_h(t: i64) -> f64 {
    ((t - D8) as f64 / H as f64).rem_euclid(24.0)
}

fn heat(t: i64) -> f64 {
    let h = local_h(t);
    if (2.0..6.0).contains(&h) || (12.0..16.0).contains(&h) {
        NIEDRIG
    } else if (18.0..21.0).contains(&h) {
        HOCH
    } else {
        STANDARD
    }
}

fn spot(t: i64) -> f64 {
    // Spot ohne Bezug zu den Zonen, je Viertelstunde verschieden.
    10.0 + ((t / Q) % 7) as f64
}

fn heat_bands() -> Value {
    json!([
        { "id": "n1", "label": "Niedrig", "start": "02:00", "end": "06:00", "priceCtKwh": NIEDRIG },
        { "id": "n2", "label": "Niedrig", "start": "12:00", "end": "16:00", "priceCtKwh": NIEDRIG },
        { "id": "h1", "label": "Hoch", "start": "18:00", "end": "21:00", "priceCtKwh": HOCH },
    ])
}

fn pricing(standard: Option<f64>, bands: Value) -> Value {
    json!({
        "mode": "fixed",
        "periods": [
            { "id": "lb", "label": "LichtBlick", "startDate": "2027-01-01", "endDate": "2027-01-08", "mode": "provider" },
            { "id": "heat", "label": "Octopus Heat", "startDate": "2027-01-09", "endDate": "2027-12-31", "mode": "fixed",
              "fixedGrossImportCtKwh": standard, "timeBands": bands },
        ],
    })
}

fn cfg(pricing: Value) -> Value {
    json!({
        "timeZone": "Europe/Berlin",
        "optimizer": { "eosProxy": { "enabled": true }, "timezone": "Europe/Berlin", "eosOptimizationIntervalSec": 900,
                       "tariff": { "feedInMode": "fixed", "feedInCtKwh": 7 } },
        "userEnergyPricing": pricing,
    })
}

struct Deps {
    store: ProviderStore,
}

impl PushDeps for Deps {
    fn import_price_ct(&self, ts: &Value, ct: &Value, pricing: &Value, tz: &str) -> Option<f64> {
        let row = json!({"ts": ts, "ct_kwh": ct});
        dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(&self.store, Some(&row), pricing, tz)
    }
    fn fill_price_slots(&self, real: &[Value], outlook: &Value, until_ms: f64, now_ms: f64) -> Value {
        let o = Outlook::from_json(outlook);
        fill_price_slots_from_outlook(real, o.as_ref(), until_ms, now_ms).to_json()
    }
    fn configured_max_soc_pct(&self, opt: &Value) -> Option<f64> {
        dvhub_ev::ev_targets::configured_max_soc_pct(opt)
    }
    fn ev_value_inputs(
        &self,
        price_slots: &Value,
        import_ct_of: &dyn Fn(&Value) -> f64,
        feed_in_ct_of: &dyn Fn(&Value) -> f64,
        pv: &Value,
        load: &Value,
        now_ms: f64,
    ) -> Value {
        dvhub_ev::ev_targets::build_ev_value_inputs(price_slots, import_ct_of, feed_in_ct_of, pv, load, now_ms)
    }
}

/// Anlage über mehrere Pushs: Zustand der Brücke und Prognose-Ablage des Planers im Prozess (Import und Löschen wie
/// `ohm_engine`).
struct Anlage {
    state: Value,
    eos: Store,
    /// Löschen schlägt mit HTTP 500 fehl.
    fail_delete: bool,
    /// Planer, an den der Dienst die Anfragen schickt (`None` = aus `optimizer.eos.flavor`).
    engine: Option<&'static str>,
}

impl Anlage {
    fn new() -> Self {
        Self {
            state: json!({ "optimizer": { "eos": { "flavor": "ohmrakel42", "supported": true } } }),
            eos: Store::default(),
            fail_delete: false,
            engine: None,
        }
    }

    /// Bezugspreise in der Ablage des Planers (ct/kWh) ab `from`.
    fn stored_prices(&self, from: i64) -> BTreeMap<i64, f64> {
        let v = self.eos.series("elecprice_marketprice_wh", Some(from), None).unwrap();
        v["data"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, x)| (dvhub_optimizer::jsdate::date_parse(k).unwrap(), (x.as_f64().unwrap() * 100_000.0 * 1e6).round() / 1e6))
            .collect()
    }
}

/// Ergebnis eines Pushs: gesendete Bezugspreis-Reihe (ms → ct/kWh) und Zahl der Preis-Slots (echt + aufgefüllt).
struct Pushed {
    elecprice: BTreeMap<i64, f64>,
    price_slots: usize,
    estimated_from: Option<i64>,
    result: Value,
}

/// Ein Push um `now` mit Marktzeilen ab `from` bis `real_until` im Raster `step`; danach füllt der Preisausblick bis `fill_until`.
fn push(pricing: Value, now: i64, from: i64, real_until: i64, step: i64, fill_until: i64, provider: &[(i64, f64)]) -> Pushed {
    push_on(&mut Anlage::new(), &cfg(pricing), now, from, real_until, step, fill_until, provider)
}

#[allow(clippy::too_many_arguments)]
fn push_on(
    anlage: &mut Anlage,
    cfg: &Value,
    now: i64,
    from: i64,
    real_until: i64,
    step: i64,
    fill_until: i64,
    provider: &[(i64, f64)],
) -> Pushed {
    let prices: Vec<Value> = (0..)
        .map(|i| from + i * step)
        .take_while(|t| *t < real_until)
        .map(|t| json!({"start": iso(t), "end": iso(t + Q), "ctKwh": spot(t)}))
        .collect();
    let pv: Vec<Value> =
        (0..).map(|i| now + i * Q).take_while(|t| *t < fill_until).map(|t| json!({"start": iso(t), "powerW": 0})).collect();
    let load: Vec<Value> =
        (0..).map(|i| now + i * H).take_while(|t| *t < fill_until).map(|t| json!({"start": iso(t), "powerW": 1000})).collect();
    let hours: Vec<Value> = (0..24 * 6)
        .map(|i| now - now.rem_euclid(H) + i * H)
        .map(|t| json!({"ms": t, "p10": 50.0, "p50": 120.0, "p90": 200.0, "leadDays": 1}))
        .collect();
    let outlook = json!({ "status": "live", "reason": null, "issuedAt": iso(now - 6 * H), "fetchedAt": iso(now - 6 * H),
        "unavailableSince": null,
        "outlook": { "issuedAt": iso(now - 6 * H), "issuedMs": now - 6 * H, "lastKnownDay": null, "biddingZone": "DE-LU",
                     "modelVersion": null, "schemaVersion": 1, "stale": false, "hours": hours } });
    let inp = PushInput {
        now_ms: now as f64,
        forecast_service: true,
        forecast: Ok(json!({ "price": { "slots": prices }, "pv": { "slots": pv }, "load": { "slots": load } })),
        stored_rows: Some(Ok(vec![])),
        outlook_current: Some(outlook),
    };
    let store = ProviderStore::default();
    let slots: Vec<Value> = provider.iter().map(|(t, ct)| json!({"ts": iso(*t), "ctKwh": ct})).collect();
    store.put_slots("lichtblick", &slots);
    let deps = Deps { store };
    let mut sent: Option<Value> = None;
    let store = &mut anlage.eos;
    let fail_delete = anlage.fail_delete;
    let mut eos = |method: &str, path: &str, body: Option<Value>| -> (u16, String) {
        if method == "PUT"
            && let Some(rest) = path.strip_prefix("/v1/prediction/import/")
        {
            let provider = rest.split('?').next().unwrap();
            if provider == "ElecPriceImport" {
                sent = body.clone();
            }
            store.import_prediction(provider, &body.unwrap_or(Value::Null), now).unwrap();
        } else if method == "DELETE"
            && let Some(q) = path.strip_prefix("/v1/prediction/range?")
        {
            if fail_delete {
                return (500, "kaputt".into());
            }
            let arg = |k: &str| {
                q.split('&')
                    .find_map(|kv| kv.strip_prefix(&format!("{k}=")))
                    .map(eos_genetic::facade::http::percent_decode)
                    .unwrap_or_default()
            };
            let at = |k: &str| dvhub_optimizer::jsdate::date_parse(&arg(k));
            let _ = store.delete_range(&arg("key"), at("start_datetime"), at("end_datetime"));
        }
        (200, String::new())
    };
    let mut logs = Vec::new();
    let state = &mut anlage.state;
    let result = push_once_as(anlage.engine, &mut BridgeMem::new(now as f64), cfg, state, &inp, &deps, &mut eos, &mut logs);
    let frame = sent.expect("ElecPriceImport gesendet");
    let elecprice = frame["data"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| {
            let ms = dvhub_optimizer::jsdate::date_parse(k).unwrap_or_else(|| panic!("Zeit {k}"));
            (ms, (v["elecprice_marketprice_wh"].as_f64().unwrap() * 100_000.0 * 1e6).round() / 1e6)
        })
        .collect();
    let price_slots = result["pushed"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p.as_str()?.strip_prefix("ElecPriceImport(")?.strip_suffix(')')?.parse().ok())
        .next()
        .unwrap_or(0);
    let estimated_from = state["optimizer"]["eosPriceEstimate"]["from"].as_str().and_then(dvhub_optimizer::jsdate::date_parse);
    Pushed { elecprice, price_slots, estimated_from, result }
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

/// Heat-Bänder über den ganzen Horizont: echte Marktzeilen bis 10.01. 00:00, dahinter aufgefüllte Prognose-Slots bis
/// 11.01. 00:00. Jede Viertelstunde trägt den Bandpreis (Spot egal), auch die aufgefüllten; die Grenze 08./09.01. liegt
/// auf Ortsmitternacht (23:00 UTC); LichtBlick-Viertelstunden ohne Anbieterpreis fallen auf den Spot zurück.
#[test]
fn heat_baender_ueber_den_ganzen_horizont_samt_auffuellung_und_zeitraumgrenze() {
    let now = D8 + 20 * H; // 08.01. 20:00
    let real_until = D9 + 24 * H;
    let fill_until = D9 + 48 * H;
    let lb = [(D9 - 2 * Q, 28.5), (D9 - Q, 28.75)]; // 23:30 und 23:45 mit Anbieterpreis, davor keiner
    let p = push(pricing(Some(STANDARD), heat_bands()), now, now, real_until, Q, fill_until, &lb);
    let est_from = p.estimated_from.unwrap_or_else(|| panic!("Prognose-Slots erwartet: {}", p.result));
    assert_eq!(est_from, real_until, "aufgefüllt ab dem Ende der echten Preise");
    assert_eq!(p.price_slots, p.elecprice.len(), "jeder Preis-Slot in der Reihe");
    let last = *p.elecprice.keys().last().unwrap();
    assert!(last + Q >= fill_until, "Reihe bis zum Ende der Auffüllung (Horizont nicht gekürzt): {}", iso(last));
    for (&t, &ct) in &p.elecprice {
        let want = if t >= D9 {
            heat(t)
        } else if let Some((_, c)) = lb.iter().find(|(s, _)| *s == t) {
            *c
        } else {
            spot(t)
        };
        assert!(approx(ct, want), "{} (Ortsstunde {}): {ct} statt {want}", iso(t), local_h(t));
    }
    // Zeitraumgrenze um Mitternacht Ortszeit (08.01. 23:45 LichtBlick, 09.01. 00:00 Heat Standard, 02:00 Niedrig).
    assert!(approx(p.elecprice[&(D9 - Q)], 28.75));
    assert!(approx(p.elecprice[&D9], STANDARD));
    assert!(approx(p.elecprice[&(D9 + 2 * H - Q)], STANDARD));
    assert!(approx(p.elecprice[&(D9 + 2 * H)], NIEDRIG));
    assert!(approx(p.elecprice[&(D9 + 24 * H + 18 * H)], HOCH), "Hoch auch im aufgefüllten Teil");
}

/// Rückfall bei fehlendem Preis: ohne Standard-Preis des Heat-Zeitraums trägt jede Viertelstunde außerhalb der
/// Bänder den Spot, die Bänder ihren Preis.
#[test]
fn ohne_standard_preis_faellt_die_reihe_ausserhalb_der_baender_auf_den_spot_zurueck() {
    let now = D9 - 4 * H;
    let p = push(pricing(None, heat_bands()), now, now, D9 + 24 * H, Q, D9 + 24 * H, &[]);
    for (&t, &ct) in p.elecprice.iter().filter(|(t, _)| **t >= D9) {
        let want = if heat(t) == STANDARD { spot(t) } else { heat(t) };
        assert!(approx(ct, want), "{}: {ct} statt {want}", iso(t));
    }
}

/// A-P14-22 (Lücke): stündliche Marktzeilen. Mit Bändern geht jede Stunde viertelstündlich in die Reihe, jede
/// Viertelstunde mit ihrem Bandpreis; ein Band 10:15–10:45 bleibt erhalten, im 15-min-Raster des Planers genau, im
/// Stundenraster als Mittel. Ohne Bänder bleibt die Reihe stündlich.
#[test]
fn stuendliche_marktzeilen_verlieren_kein_viertelstunden_band() {
    let mut bands = heat_bands();
    bands.as_array_mut().unwrap().insert(0, json!({ "id": "s", "label": "Spitze", "start": "10:15", "end": "10:45", "priceCtKwh": 50.0 }));
    let now = D9;
    let p = push(pricing(Some(STANDARD), bands), now, now, D9 + 24 * H, H, D9 + 24 * H, &[]);
    let ten = D9 + 10 * H;
    let got: Vec<f64> = (0..4).map(|q| p.elecprice.get(&(ten + q * Q)).copied().unwrap_or(f64::NAN)).collect();
    assert_eq!(got, [STANDARD, 50.0, 50.0, STANDARD], "10:00–11:00 je Viertelstunde");
    assert_eq!(p.elecprice.len(), 96, "ganzer Tag viertelstündlich, nicht gekürzt");
    assert_eq!(p.price_slots, 96);
    for (&t, &ct) in &p.elecprice {
        let want = if (ten + Q..ten + 3 * Q).contains(&t) { 50.0 } else { heat(t) };
        assert!(approx(ct, want), "{}: {ct} statt {want}", iso(t));
    }
    // Was der Planer liest (Raster 15 min und 1 h), aus derselben Reihe.
    let series: Vec<(f64, f64)> = p.elecprice.iter().map(|(t, ct)| (*t as f64 / 1000.0, ct / 100_000.0)).collect();
    let start = D9 as f64 / 1000.0;
    let q15 = eos_genetic::request::forecast::bounded_forecast_array(Some(&series), start, start + 86_400.0, 900).unwrap();
    assert!(approx(q15[41] * 100_000.0, 50.0) && approx(q15[40] * 100_000.0, STANDARD), "15-min-Raster: {:?}", &q15[40..44]);
    let h1 = eos_genetic::request::forecast::bounded_forecast_array(Some(&series), start, start + 86_400.0, 3600).unwrap();
    assert!(approx(h1[10] * 100_000.0, (2.0 * STANDARD + 2.0 * 50.0) / 4.0), "Stundenraster mittelt: {}", h1[10] * 100_000.0);

    // Ohne Bänder: stündlich wie bisher (eine Zeile je Stunde, Festpreis).
    let ohne = push(json!({ "mode": "fixed", "fixedGrossImportCtKwh": STANDARD }), now, now, D9 + 24 * H, H, D9 + 24 * H, &[]);
    assert_eq!(ohne.elecprice.len(), 24, "{:?}", ohne.elecprice.keys().take(3).collect::<Vec<_>>());
}

/// Der Planer lädt aus der Heat-Reihe im Niedrigband: Tageslauf ab 09.01. 00:00 mit der vom Push gesendeten Reihe
/// (echter Auflöser), 29,4 kWh, 1 kW Last, kein PV.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn planer_laedt_im_niedrigband() {
    let now = D9;
    let p = push(pricing(Some(STANDARD), heat_bands()), now, now - 24 * H, D9 + 72 * H, Q, D9 + 72 * H, &[]);
    let dir = std::env::temp_dir().join(format!("dvhub-z6-{}", std::process::id()));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = json!({
        "updateChannel": "dev", "timeZone": "Europe/Berlin", "manufacturer": "victron",
        "optimizer": {
            "eosProxy": {"enabled": true}, "primarySource": "eos", "timezone": "Europe/Berlin",
            "batteryCapacityWh": 29400, "maxChargeW": 6000, "maxDischargeW": 6000, "roundTripEfficiency": 0.9,
            "hardFloorSocPct": 10, "maxSocPct": 100, "allowGridCharge": true, "mispel": {"mode": "pauschal"},
            "eosOptimizationIntervalSec": 900, "inverterMaxPowerW": 10000, "ruleHorizonHours": 24,
        },
        "userEnergyPricing": {"costs": {"batteryBaseCtKwh": 0}},
    });
    let clock = Arc::new(FakeClock::new(now));
    let ctx = Ctx::for_tests(c, clock.clone(), Paths::for_tests(dir));
    let svc = Arc::new(OptimizerService::new());
    Arc::new(OptimizerHandle(svc.clone())).start(ctx).await.unwrap();
    let mut f = ForecastInput { prediction_hours: 48, horizon_hours: 24, ..Default::default() };
    for (&t, &ct) in &p.elecprice {
        f.price_eur_per_wh.push((t, ct / 100_000.0));
        f.pv_w.push((t, 0.0));
        f.load_w.push((t, 1000.0));
        f.feed_in_eur_per_wh.push((t, 7.0 / 100_000.0));
    }
    let sync = svc.config_sync.lock().unwrap().clone().unwrap();
    run_ohm(&sync, &f, 20.0, &mut EosRunState::default()).unwrap();
    let engine = svc.engine.lock().unwrap().clone().unwrap();
    let sol = engine.handle("GET", "/v1/energy-management/optimization/solution", None, now).body.unwrap();
    let rows: Vec<Value> = sol["solution"]["data"].as_object().unwrap().values().cloned().collect();
    let mut charged: Vec<(f64, f64)> = Vec::new();
    for (i, r) in rows.iter().take(96).enumerate() {
        if r["genetic_ac_charge_factor"].as_f64().unwrap_or(0.0) > 0.0 {
            let t = now + i as i64 * Q;
            charged.push((local_h(t), heat(t)));
        }
    }
    eprintln!("Netzladen (Ortsstunde, ct): {charged:?}");
    assert!(!charged.is_empty(), "Netzladen im Niedrigband erwartet");
    assert!(charged.iter().all(|(_, ct)| *ct == NIEDRIG), "nur im Niedrigband geladen: {charged:?}");
}

/// Codex-Runde 1 (P1): Die Ablage des Planers mischt Importe. Fallen die Bänder bei stündlichen Marktzeilen weg, dürfen
/// die Viertelstunden-Bandpreise des letzten Pushs nicht stehen bleiben; danach gilt wieder der Festpreis je Stunde.
#[test]
fn ohne_baender_bleiben_keine_alten_viertelstunden_preise_in_der_ablage() {
    let mut a = Anlage::new();
    let mut bands = heat_bands();
    bands.as_array_mut().unwrap().insert(0, json!({ "id": "s", "label": "Spitze", "start": "10:15", "end": "10:45", "priceCtKwh": 50.0 }));
    let with = cfg(pricing(Some(STANDARD), bands));
    push_on(&mut a, &with, D9, D9, D9 + 24 * H, H, D9 + 24 * H, &[]);
    assert!(approx(a.stored_prices(D9)[&(D9 + 10 * H + Q)], 50.0), "Band in der Ablage");
    let ohne = cfg(json!({ "mode": "fixed", "fixedGrossImportCtKwh": STANDARD }));
    push_on(&mut a, &ohne, D9 + Q, D9, D9 + 24 * H, H, D9 + 24 * H, &[]);
    let stored = a.stored_prices(D9);
    assert!(stored.values().all(|ct| approx(*ct, STANDARD)), "keine alten Bandpreise: {stored:?}");
    assert!(stored.keys().all(|t| t % H == 0), "nur noch Stundenwerte: {:?}", stored.keys().map(|t| iso(*t)).collect::<Vec<_>>());
    // Ein weiterer Push ohne Bänder löscht nichts mehr (Merker zurückgesetzt).
    assert!(a.state["optimizer"].get("eosPriceQuarterSplit").is_none(), "{}", a.state["optimizer"]);
}

/// Codex-Runde 1 (P2): Die E-Auto-Wertgrundlage nutzt dieselben Viertelstunden-Bandpreise wie die Reihe an den Planer.
#[test]
fn e_auto_wertgrundlage_sieht_das_viertelstunden_band() {
    let mut a = Anlage::new();
    a.state["optimizer"]["eos"]["evSocValue"] = json!(true);
    let mut bands = heat_bands();
    bands.as_array_mut().unwrap().insert(0, json!({ "id": "s", "label": "Spitze", "start": "10:15", "end": "10:45", "priceCtKwh": 50.0 }));
    let mut c = cfg(pricing(Some(STANDARD), bands));
    c["optimizer"]["eosOptimizeEv"] = json!(true);
    c["optimizer"]["evMaxSocPct"] = json!(80);
    let now = D9 + 9 * H;
    push_on(&mut a, &c, now, now, D9 + 24 * H, H, D9 + 24 * H, &[]);
    let ev = &a.state["optimizer"]["evValueInputs"];
    let imp: Vec<f64> =
        ev["importCt"].as_array().unwrap_or_else(|| panic!("evValueInputs: {ev}")).iter().map(|v| v.as_f64().unwrap()).collect();
    assert_eq!(ev["baseMs"].as_f64(), Some(now as f64), "{ev}");
    assert!(imp.len() >= 8, "{imp:?}");
    assert_eq!(&imp[4..8], &[STANDARD, 50.0, 50.0, STANDARD], "10:00–11:00 je Viertelstunde: {imp:?}");
}

/// Codex-Runde 2 (P1): Ein Tag später ohne Bänder: auch die schon vergangenen Viertelstunden des letzten geteilten
/// Pushs müssen aus der Ablage, sonst liest der Planer die ganze Spalte im 15-min-Raster und die Stundenwerte decken je
/// nur eine Viertelstunde (Lücken im Steuerhorizont).
#[test]
fn ohne_baender_am_naechsten_tag_keine_viertelstunden_mehr_in_der_ganzen_ablage() {
    let mut a = Anlage::new();
    let with = cfg(pricing(Some(STANDARD), heat_bands()));
    push_on(&mut a, &with, D9, D9, D9 + 24 * H, H, D9 + 24 * H, &[]);
    let ohne = cfg(json!({ "mode": "fixed", "fixedGrossImportCtKwh": STANDARD }));
    let later = D9 + 30 * H;
    push_on(&mut a, &ohne, later, later, later + 24 * H, H, later + 24 * H, &[]);
    let stored = a.stored_prices(D9 - 48 * H);
    assert!(
        stored.keys().all(|t| t % H == 0),
        "Viertelstunden übrig: {:?}",
        stored.keys().filter(|t| *t % H != 0).map(|t| iso(*t)).take(4).collect::<Vec<_>>()
    );
}

/// Codex-Runde 2 (P2): Der Merker gilt je Planer (OHMRAKEL, GENETIC haben getrennte Ablagen). Räumt GENETIC auf, bleibt
/// der Merker für OHMRAKEL stehen.
#[test]
fn merker_je_planer() {
    let mut a = Anlage::new();
    let with = cfg(pricing(Some(STANDARD), heat_bands()));
    push_on(&mut a, &with, D9, D9, D9 + 24 * H, H, D9 + 24 * H, &[]);
    a.state["optimizer"]["eos"]["flavor"] = json!("upstream-genetic");
    let ohne = cfg(json!({ "mode": "fixed", "fixedGrossImportCtKwh": STANDARD }));
    push_on(&mut a, &ohne, D9 + Q, D9, D9 + 24 * H, H, D9 + 24 * H, &[]);
    assert_eq!(a.state["optimizer"]["eosPriceQuarterSplit"], json!({ "ohmrakel42": true }), "{}", a.state["optimizer"]);
}

/// Codex-Runde 3 (P2): Vor der Planer-Erkennung (ohne `optimizer.eos.flavor`) gesetzter Merker räumt auch auf, wenn
/// der Planer inzwischen erkannt ist.
#[test]
fn merker_vor_planer_erkennung_raeumt_trotzdem_auf() {
    let mut a = Anlage::new();
    a.state["optimizer"]["eos"].as_object_mut().unwrap().remove("flavor");
    let mut bands = heat_bands();
    bands.as_array_mut().unwrap().insert(0, json!({ "id": "s", "label": "Spitze", "start": "10:15", "end": "10:45", "priceCtKwh": 50.0 }));
    push_on(&mut a, &cfg(pricing(Some(STANDARD), bands)), D9, D9, D9 + 24 * H, H, D9 + 24 * H, &[]);
    a.state["optimizer"]["eos"]["flavor"] = json!("ohmrakel42");
    let ohne = cfg(json!({ "mode": "fixed", "fixedGrossImportCtKwh": STANDARD }));
    push_on(&mut a, &ohne, D9 + Q, D9, D9 + 24 * H, H, D9 + 24 * H, &[]);
    assert!(a.stored_prices(D9).keys().all(|t| t % H == 0), "alte Viertelstunden übrig");
    assert!(a.state["optimizer"].get("eosPriceQuarterSplit").is_none(), "{}", a.state["optimizer"]);
}

/// Codex-Runde 3 (P2): Scheitert das Löschen, darf kein Lauf auf gemischten Preisen rechnen; der Merker bleibt.
#[test]
fn gescheitertes_loeschen_sperrt_den_lauf() {
    let mut a = Anlage::new();
    push_on(&mut a, &cfg(pricing(Some(STANDARD), heat_bands())), D9, D9, D9 + 24 * H, H, D9 + 24 * H, &[]);
    a.fail_delete = true;
    let ohne = cfg(json!({ "mode": "fixed", "fixedGrossImportCtKwh": STANDARD }));
    let r = push_on(&mut a, &ohne, D9 + Q, D9, D9 + 24 * H, H, D9 + 24 * H, &[]).result;
    assert_eq!(r["ok"], json!(false), "{r}");
    assert_eq!(r["runReady"], json!(false), "{r}");
    assert!(r["runBlockedBy"].as_str().is_some_and(|b| b.contains("priceQuarterClear")), "{r}");
    assert_eq!(a.state["optimizer"]["eosPriceQuarterSplit"], json!({ "ohmrakel42": true }));
}

/// Codex dev/1.1 (P2): Vor der Planer-Erkennung kennt der Dienst den Planer schon (`use_genetic`): der Merker steht
/// unter ihm, nicht unter "". Wechselt der Planer vor dem ersten ungeteilten Push, räumt dieser nicht die Ablage des
/// anderen ab, und der Merker des ersten bleibt stehen.
#[test]
fn merker_vor_planer_erkennung_gehoert_dem_angesprochenen_planer() {
    let mut a = Anlage::new();
    a.state["optimizer"]["eos"].as_object_mut().unwrap().remove("flavor");
    a.engine = Some("ohmrakel42");
    push_on(&mut a, &cfg(pricing(Some(STANDARD), heat_bands())), D9, D9, D9 + 24 * H, H, D9 + 24 * H, &[]);
    assert_eq!(a.state["optimizer"]["eosPriceQuarterSplit"], json!({ "ohmrakel42": true }), "{}", a.state["optimizer"]);
    // Planer gewechselt (Fassung noch nicht veröffentlicht): der ungeteilte Push an GENETIC lässt den Merker stehen.
    a.engine = Some("upstream-genetic");
    let ohne = cfg(json!({ "mode": "fixed", "fixedGrossImportCtKwh": STANDARD }));
    push_on(&mut a, &ohne, D9 + Q, D9, D9 + 24 * H, H, D9 + 24 * H, &[]);
    assert_eq!(a.state["optimizer"]["eosPriceQuarterSplit"], json!({ "ohmrakel42": true }), "{}", a.state["optimizer"]);
}

//! Port `TariffModel` (für die Historie) und `horizonHint` in `GET /api/price/outlook` über den
//! Port `EosHorizonHint` (`dvhub-optimizer`) – Node `horizonHintFor` in routes-api.js.
#![allow(clippy::unwrap_used)] // Testfälle

use axum::body::to_bytes;
use dvhub_core::ports::{EosHorizonHint, TariffModel};
use dvhub_core::{Ctx, FakeClock, Paths, Slice};
use dvhub_prices::fetch::{FetchError, ScriptedFetch};
use dvhub_prices::js::{date_parse, iso};
use dvhub_prices::price_outlook::{Hour, Outlook};
use dvhub_prices::runtime::{PricesRuntime, RuntimeTariffModel, horizon_outlook_end_ms, install, install_ports};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const T0: &str = "2026-11-11T10:00:00Z";

fn ctx(cfg: Value) -> Ctx {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-p14-hz-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(date_parse(T0).unwrap())), Paths::for_tests(dir))
}

fn no_net() -> Arc<ScriptedFetch> {
    Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("unerwartet {}", r.url)))))
}

fn outlook(from_ms: i64, hours: i64) -> Outlook {
    Outlook {
        issued_at: None,
        issued_ms: from_ms as f64,
        last_known_day: None,
        bidding_zone: None,
        model_version: None,
        schema_version: None,
        stale: false,
        hours: (0..hours)
            .map(|i| Hour { ms: (from_ms + i * 3_600_000) as f64, p10: Some(5.0), p50: Some(8.0), p90: Some(12.0), lead_days: Some(1.0) })
            .collect(),
    }
}

fn epex(from_ms: i64, quarters: i64) -> Value {
    Value::Array((0..quarters).map(|i| json!({ "ts": from_ms + i * 900_000, "ct_kwh": 10.0 + i as f64 })).collect())
}

#[test]
fn ende_der_preisprognose_fuer_den_hinweis() {
    let now = date_parse(T0).unwrap();
    // feste Preise bis now + 2 h, Prognose 5 h lückenlos ab dort → Ende now + 7 h
    let o = outlook(now + 2 * 3_600_000, 5);
    assert_eq!(horizon_outlook_end_ms(Some(&epex(now, 8)), Some(&o), now as f64), Some((now + 7 * 3_600_000) as f64));
    // feste Preise decken nur now + 1 h (< 1 h 15 min) → kein Ende
    assert_eq!(horizon_outlook_end_ms(Some(&epex(now, 4)), Some(&outlook(now + 3_600_000, 5)), now as f64), None);
    // genau 1 h 15 min reicht; die Prognose muss die Stunde des Endes enthalten (10:00 + 1:15 → ab 11:00)
    assert_eq!(
        horizon_outlook_end_ms(Some(&epex(now, 5)), Some(&outlook(now + 3_600_000, 3)), now as f64),
        Some((now + 4 * 3_600_000) as f64)
    );
    // ohne Prognose, ohne Preise, ungültige Zeilen werden übergangen
    assert_eq!(horizon_outlook_end_ms(Some(&epex(now, 8)), None, now as f64), None);
    assert_eq!(horizon_outlook_end_ms(None, Some(&o), now as f64), None);
    let mut rows = epex(now, 8);
    rows.as_array_mut().unwrap().push(json!({ "ts": "x", "ct_kwh": 1 }));
    rows.as_array_mut().unwrap().push(json!({ "ts": now + 20 * 3_600_000, "ct_kwh": "abc" }));
    assert_eq!(horizon_outlook_end_ms(Some(&rows), Some(&o), now as f64), Some((now + 7 * 3_600_000) as f64));
    // `Number(null)` = 0 ist ein gültiger Preis (Node) → feste Preise reichen bis +20 h 15 min, dort keine Prognose
    rows.as_array_mut().unwrap().push(json!({ "ts": now + 20 * 3_600_000, "ct_kwh": null }));
    assert_eq!(horizon_outlook_end_ms(Some(&rows), Some(&o), now as f64), None);
}

struct Hint(Mutex<Vec<(Option<f64>, f64)>>);
impl EosHorizonHint for Hint {
    fn horizon_hint(&self, end: Option<f64>, now: f64) -> Value {
        self.0.lock().unwrap().push((end, now));
        json!({ "targetHours": 69, "text": "Hinweis" })
    }
}

async fn get_outlook(c: &Ctx) -> Value {
    let defs = dvhub_prices::routes(c);
    let def = defs.iter().find(|d| d.meta.path.as_str() == "/api/price/outlook" && d.meta.method == Method::GET).unwrap();
    let req = http::Request::builder().method(Method::GET).uri("/api/price/outlook").body(axum::body::Body::empty()).unwrap();
    let r = def.handler.call(req, c.clone()).await;
    assert_eq!(r.status(), StatusCode::OK);
    serde_json::from_slice(&to_bytes(r.into_body(), usize::MAX).await.unwrap()).unwrap()
}

#[tokio::test]
async fn outlook_traegt_den_hinweis_aus_dem_port() {
    let c = ctx(json!({}));
    let rt = Arc::new(PricesRuntime::new(&c, no_net(), None));
    install(&c, rt);
    // Ohne `dvhub-optimizer`: Feld immer da, `null` (Node: horizonHintFor fängt alles und liefert null)
    let body = get_outlook(&c).await;
    assert_eq!(body["horizonHint"], Value::Null);
    assert_eq!(body.as_object().unwrap().keys().next_back().map(String::as_str), Some("horizonHint"), "wie Node zuletzt");
    let hint = Arc::new(Hint(Mutex::new(Vec::new())));
    c.ports.eos_horizon_hint.install(hint.clone());
    let body = get_outlook(&c).await;
    assert_eq!(body["horizonHint"], json!({ "targetHours": 69, "text": "Hinweis" }));
    assert_eq!(hint.0.lock().unwrap().as_slice(), &[(None, date_parse(T0).unwrap() as f64)], "ohne Preise kein Prognose-Ende");
}

#[tokio::test]
async fn preisschwanz_aus_der_scheibe_optimizer() {
    let c = ctx(json!({}));
    let rt = Arc::new(PricesRuntime::new(&c, no_net(), None));
    install(&c, rt);
    let tail = json!({ "fromMs": 1, "slots": [] });
    c.state.writer(Slice::Optimizer).unwrap().set(json!({ "eosPriceTail": tail }));
    let body = get_outlook(&c).await;
    let direct = dvhub_prices::price_outlook::build_price_outlook_payload(
        &dvhub_prices::price_store::ProviderStore::new(),
        &dvhub_prices::price_outlook::ImportMemo::default(),
        None,
        Some(&json!({ "fromMs": 1, "slots": [] })),
        &json!({}),
        None,
        date_parse(T0).unwrap() as f64,
    );
    for k in direct.as_object().unwrap().keys().filter(|k| k.to_lowercase().contains("tail")) {
        assert_eq!(body[k], direct[k], "{k} aus state.optimizer.eosPriceTail");
    }
}

#[tokio::test]
async fn tarifmodell_ueber_den_anbieterpreis_speicher() {
    let c = ctx(json!({}));
    let rt = Arc::new(PricesRuntime::new(&c, no_net(), None));
    install_ports(&c, &rt);
    let tm = c.ports.tariff_model.get();
    let t = date_parse("2026-11-11T10:00:00Z").unwrap();
    assert!(!tm.provider_slot_at(t));
    assert_eq!(tm.first_provider_slot_ms(), None);
    rt.prices.put_slots("lichtblick", &[json!({ "ts": iso(t), "ctKwh": 31.5 }), json!({ "ts": iso(t + 900_000), "ctKwh": 32.5 })]);
    assert!(tm.provider_slot_at(t + 600_000));
    assert!(!tm.provider_slot_at(t + 1_800_000));
    assert_eq!(tm.first_provider_slot_ms(), Some(t));
    assert!(!tm.has_provider_estimate());
    tm.when_provider_prices_loaded().await; // nichts lädt → sofort zurück
    // Anbieter-Modus
    assert!(tm.provider_mode_in_use(&json!({ "mode": "provider" })));
    assert!(
        tm.provider_mode_in_use(&json!({ "mode": "fixed", "periods": [{ "mode": "provider", "endDate": "2020-01-01" }] })),
        "ohne heute"
    );
    assert!(!tm.provider_mode_in_use(&json!({ "mode": "fixed" })));
    // Preis je Slot: Festpreis und Anbieterpreis wie die reinen Funktionen (Berlin)
    let fixed = json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30.0 });
    let ts = iso(t);
    assert_eq!(
        tm.resolve_user_import_price_ct_kwh_for_slot(&ts, Some(12.0), &fixed),
        dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(
            &rt.prices,
            Some(&json!({ "ts": ts, "ct_kwh": 12.0 })),
            &fixed,
            "Europe/Berlin"
        )
    );
    let prov = json!({ "mode": "provider" });
    let p = tm.resolve_user_import_price_ct_kwh_for_slot(&ts, None, &prov);
    assert_eq!(
        p,
        dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(
            &rt.prices,
            Some(&json!({ "ts": ts, "ct_kwh": null })),
            &prov,
            "Europe/Berlin"
        )
    );
    assert!(p.is_some(), "Anbieterpreis aus dem Speicher dieser Laufzeit");
    assert_eq!(
        tm.describe_user_import_tariff_for_slot(&ts, &fixed),
        dvhub_prices::user_energy_pricing::describe_user_import_tariff_for_slot(Some(&json!(ts)), &fixed, "Europe/Berlin")
    );
    assert_eq!(tm.resolve_user_import_tariff_mode_for_timestamp(&ts, &prov), "provider");
    let cmp = json!({ "mode": "provider", "comparisonFixedCtKwh": 33.3, "comparisonBaseFeeEurMonth": 12 });
    assert_eq!(
        tm.resolve_comparison_fixed_price_for_date("2026-11-11", &cmp),
        dvhub_prices::user_energy_pricing::resolve_comparison_fixed_price_for_date(Some(&json!("2026-11-11")), &cmp)
    );
    assert!(!tm.resolve_comparison_fixed_price_for_date("2026-11-11", &cmp).is_null());
    assert_eq!(
        tm.resolve_comparison_base_fee_for_date("2026-11-11", &cmp),
        dvhub_prices::user_energy_pricing::resolve_comparison_base_fee_for_date(Some(&json!("2026-11-11")), &cmp)
    );
    assert_eq!(
        tm.resolve_base_tariff_valid_from(&prov, "2026-11-11", Some("2026-10-01")),
        dvhub_prices::user_energy_pricing::resolve_base_tariff_valid_from(&prov, Some(&json!("2026-11-11")), Some(&json!("2026-10-01")))
    );
    // Laufzeit weg → Vorgaben wie NoTariffModel
    let gone = RuntimeTariffModel(std::sync::Weak::new());
    assert_eq!((gone.first_provider_slot_ms(), gone.provider_slot_at(t)), (None, false));
}

/// Q6/P09b-5: Port-Fall mit `optimizer.timezone` ≠ Berlin. Node `cost-model.js:122` (`const timeZone =
/// cfg?.optimizer?.timezone || 'Europe/Berlin'`) gibt die Zone in Zeile 132 an
/// `resolveUserImportPriceCtKwhForSlot({ ts, ct_kwh }, pricing, { timeZone })` weiter (Fallback Berlin
/// `config-model.js:7557`: `const timeZone = options.timeZone || BERLIN_TIME_ZONE`). 2026-11-10T23:30Z ist in
/// Berlin 2026-11-11 (CET, 00:30), in London 2026-11-10 (GMT) – die Tarif-Periodengrenze trifft je Zone einen
/// anderen Slot; erwartet wird der Preis nach dortiger Zeitrechnung. London statt New York: `zones.rs` deckt nur
/// europäische Zonen ab, andere fallen auf Berlin zurück (Abweichung A-P14-1).
#[test]
fn tarifmodell_rechnet_in_der_optimizer_zone() {
    let c = ctx(json!({}));
    let rt = Arc::new(PricesRuntime::new(&c, no_net(), None));
    install_ports(&c, &rt);
    let tm = c.ports.tariff_model.get();
    let ts = "2026-11-10T23:30:00Z";
    let pricing = json!({
        "mode": "fixed",
        "periods": [
            { "startDate": "2000-01-01", "endDate": "2026-11-10", "fixedGrossImportCtKwh": 40.0 },
            { "startDate": "2026-11-11", "endDate": "2030-01-01", "fixedGrossImportCtKwh": 30.0 }
        ]
    });
    let pure_ldn = dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(
        &rt.prices,
        Some(&json!({ "ts": ts, "ct_kwh": null })),
        &pricing,
        "Europe/London",
    );
    let pure_berlin = dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(
        &rt.prices,
        Some(&json!({ "ts": ts, "ct_kwh": null })),
        &pricing,
        "Europe/Berlin",
    );
    // Fixture-Beleg: die Periodengrenze fällt in den beiden Zonen tatsächlich unterschiedlich aus.
    assert_eq!(pure_ldn, Some(40.0), "London ist am 10.11. → alter Zeitraum");
    assert_eq!(pure_berlin, Some(30.0), "Berlin ist am 11.11. → neuer Zeitraum");
    // Der Port rechnet in der übergebenen Zone (wie Node `options.timeZone`).
    assert_eq!(tm.resolve_user_import_price_ct_kwh_for_slot_with_tz(ts, None, "Europe/London", &pricing), pure_ldn);
    assert_ne!(tm.resolve_user_import_price_ct_kwh_for_slot_with_tz(ts, None, "Europe/London", &pricing), pure_berlin);
    // Alte Signatur ohne Zone bleibt Berlin – wie Node ohne `options` (history-runtime.js:2130–2136).
    assert_eq!(tm.resolve_user_import_price_ct_kwh_for_slot(ts, None, &pricing), pure_berlin);
}

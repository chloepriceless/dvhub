//! `dynamicComponents.energyMarkupPct`: prozentualer Aufschlag auf den Börsenpreis (Rust-eigen).
//! brutto = (Börse + |Börse| × pct/100 + Aufschlag + Netzentgelte + Umlagen) × (1 + MwSt).
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_prices::js::{date_parse, round_ct_kwh};
use dvhub_prices::price_store::ProviderStore;
use dvhub_prices::provider_pricing::provider_import_price_ct_kwh;
use dvhub_prices::user_energy_pricing::{self as uep, CompiledPricing};
use serde_json::{Value, json};

const TZ: &str = "Europe/Berlin";
const TS: &str = "2026-11-10T11:00:00.000Z";

fn dc(pct: Option<Value>) -> Value {
    let mut c = json!({ "energyMarkupCtKwh": 2.739, "gridChargesCtKwh": 8.5, "leviesAndFeesCtKwh": 3, "vatPct": 19 });
    if let Some(p) = pct {
        c["energyMarkupPct"] = p;
    }
    c
}

fn exact(v: f64) -> f64 {
    v
}

fn row(ct: f64) -> Value {
    json!({ "ts": TS, "ct_kwh": ct })
}

/// Preis über beide Rechenwege (ohne Vorberechnung / `CompiledPricing`).
fn prices(pricing: &Value, ct: f64) -> (f64, f64) {
    let store = ProviderStore::new();
    let a = uep::resolve_import_price_ct_kwh_for_slot(&store, Some(&row(ct)), pricing, TZ).unwrap();
    let b = CompiledPricing::new(pricing).import_price(&store, Some(&row(ct)), TZ).unwrap();
    (a, b)
}

#[test]
fn drei_prozent_auf_den_boersenpreis() {
    let c = dc(Some(json!(3)));
    let raw = uep::dynamic_gross_import(7.97, Some(&c), exact);
    assert!((raw - 22.4481 * 1.19).abs() < 1e-9, "{raw}");
    assert_eq!(uep::dynamic_gross_import(7.97, Some(&c), round_ct_kwh), 26.71);
    assert_eq!(prices(&json!({ "mode": "dynamic", "dynamicComponents": c }), 7.97), (26.71, 26.71));
}

#[test]
fn negativer_boersenpreis_wird_nicht_noch_negativer() {
    let c = json!({ "energyMarkupPct": 3, "vatPct": 0 });
    let raw = uep::dynamic_gross_import(-5.0, Some(&c), exact);
    assert!((raw - -4.85).abs() < 1e-12, "{raw}");
    let m3 = uep::dynamic_gross_import_module3(-5.0, Some(&c), 10.0, exact);
    assert!((m3 - 5.15).abs() < 1e-12, "{m3}");
}

#[test]
fn modul3_der_aufschlag_gehoert_zum_energiepreis() {
    let c = dc(Some(json!(3)));
    let raw = uep::dynamic_gross_import_module3(7.97, Some(&c), 4.0, exact);
    // (7.97 × 1.03 + 2.739 + 3) × 1.19 + Fensterpreis (ersetzt die Netzentgelte)
    assert!((raw - (13.9481 * 1.19 + 4.0)).abs() < 1e-9, "{raw}");
    let pricing = json!({
        "mode": "dynamic", "dynamicComponents": c, "usesParagraph14aModule3": true,
        "module3Windows": { "window1": { "enabled": true, "start": "00:00", "end": "23:45", "priceCtKwh": 4 } }
    });
    assert_eq!(prices(&pricing, 7.97), (20.6, 20.6));
}

#[test]
fn ohne_feld_oder_mit_null_bleibt_alles_gleich() {
    let ohne = dc(None);
    for pct in [json!(0), json!("0"), json!(""), Value::Null, json!("abc"), json!(-3), json!(101)] {
        let mit = dc(Some(pct.clone()));
        for i in -4000..4000 {
            let market = f64::from(i) * 0.0125;
            for round in [exact as fn(f64) -> f64, round_ct_kwh] {
                assert_eq!(
                    uep::dynamic_gross_import(market, Some(&mit), round).to_bits(),
                    uep::dynamic_gross_import(market, Some(&ohne), round).to_bits(),
                    "{pct} {market}"
                );
                assert_eq!(
                    uep::dynamic_gross_import_module3(market, Some(&mit), 4.56, round).to_bits(),
                    uep::dynamic_gross_import_module3(market, Some(&ohne), 4.56, round).to_bits(),
                    "{pct} {market}"
                );
            }
        }
    }
}

#[test]
fn zeitraum_hat_seinen_eigenen_prozentsatz_und_erbt_keinen() {
    let period = |pct: Option<Value>| json!({ "id": "p", "startDate": "2026-11-01", "endDate": "2026-11-30", "mode": "dynamic", "dynamicComponents": dc(pct) });
    // Zeitraum ohne Feld: 0 %, auch wenn der Standard-Tarif 3 % hat.
    let ohne = json!({ "mode": "dynamic", "dynamicComponents": dc(Some(json!(3))), "periods": [period(None)] });
    let cp = CompiledPricing::new(&ohne);
    let store = ProviderStore::new();
    assert_eq!(cp.import_price(&store, Some(&row(7.97)), TZ), Some(26.43));
    let ctx = cp.context_at_ms(date_parse(TS), TZ);
    assert!(ctx.effective["dynamicComponents"].get("energyMarkupPct").is_none());
    let active = uep::resolve_active_for_timestamp(Some(&json!(TS)), &ohne, TZ).unwrap();
    assert!(active["dynamicComponents"].get("energyMarkupPct").is_none());
    // Zeitraum mit Feld: seins gilt.
    let mit = json!({ "mode": "dynamic", "dynamicComponents": dc(None), "periods": [period(Some(json!(3)))] });
    assert_eq!(CompiledPricing::new(&mit).import_price(&store, Some(&row(7.97)), TZ), Some(26.71));
}

#[test]
fn anbieterweg_ohne_prozentaufschlag() {
    let store = ProviderStore::new();
    for basis in ["net_energy", "gross_total"] {
        let p = |c: Value| json!({ "mode": "provider", "provider": { "priceBasis": basis }, "dynamicComponents": c });
        assert_eq!(
            provider_import_price_ct_kwh(&store, Some(&row(7.97)), &p(dc(Some(json!(3)))), None),
            provider_import_price_ct_kwh(&store, Some(&row(7.97)), &p(dc(None)), None),
            "{basis}"
        );
    }
}

#[test]
fn zusammenfassung_nennt_den_aufschlag_nur_wenn_gesetzt() {
    let summary = |c: Value| {
        let cfg = json!({ "userEnergyPricing": { "mode": "dynamic", "dynamicComponents": c } });
        let now = date_parse(TS).unwrap();
        uep::user_energy_pricing_summary(&ProviderStore::new(), &cfg, None, None, now, TZ)["dynamicComponents"].clone()
    };
    assert_eq!(summary(dc(Some(json!(3))))["energyMarkupPct"], json!(3));
    assert!(summary(dc(None)).get("energyMarkupPct").is_none());
    assert!(summary(dc(Some(json!(0)))).get("energyMarkupPct").is_none());
}

//! Port `TariffModel` baut die Preis-Einstellung (`CompiledPricing`) nicht je Aufruf neu, sondern
//! behält die letzte je `pricing` (Konfig-Speichern ändert `pricing` → neu gebaut). Ergebnisse gleich den reinen
//! Funktionen (die wie Node je Aufruf rechnen); dazu eine Messung (`--ignored --nocapture`).
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_prices::fetch::{FetchError, ScriptedFetch};
use dvhub_prices::js::{date_parse, iso};
use dvhub_prices::runtime::{PricesRuntime, install_ports};
use dvhub_prices::user_energy_pricing as uep;
use serde_json::{Value, json};
use std::sync::Arc;

const TZ: &str = "Europe/Berlin";

fn ctx() -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-p14-tz-{}", std::process::id()));
    let c = dvhub_core::empty_config(dir.join("config.json"));
    Ctx::for_tests(c, Arc::new(FakeClock::new(date_parse("2026-11-11T10:00:00Z").unwrap())), Paths::for_tests(dir))
}

fn no_net() -> Arc<ScriptedFetch> {
    Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("unerwartet {}", r.url)))))
}

/// Dynamischer Tarif mit Bestandteilen, §14a-Modul 3 und Zeiträumen (fest, Anbieter, dynamisch) wie in der Historie.
fn pricing(markup: f64) -> Value {
    json!({
        "mode": "dynamic",
        "dynamicComponents": { "energyMarkupCtKwh": markup, "gridChargesCtKwh": 9.1, "leviesAndFeesCtKwh": 3.2, "vatPct": 19 },
        "baseFeeEurMonth": 14.9,
        "usesParagraph14aModule3": true,
        "module3Windows": {
            "low": { "enabled": true, "start": "00:00", "end": "06:00", "priceCtKwh": 3.1 },
            "high": { "enabled": true, "start": "17:00", "end": "20:00", "priceCtKwh": 12.4 }
        },
        "periods": [
            { "id": "p1", "label": "Fest 2025", "startDate": "2025-01-01", "endDate": "2025-12-31", "mode": "fixed", "fixedGrossImportCtKwh": 31.2, "baseFeeEurMonth": 11 },
            { "id": "p2", "label": "Anbieter", "startDate": "2026-01-01", "endDate": "2026-06-30", "mode": "provider" },
            { "id": "p3", "label": "Dyn alt", "startDate": "2026-07-01", "endDate": "2026-10-31", "mode": "dynamic",
              "dynamicComponents": { "energyMarkupCtKwh": 1.5, "gridChargesCtKwh": 8.0, "vatPct": 19 } }
        ]
    })
}

fn slots(from: &str, n: i64) -> Vec<String> {
    let t0 = date_parse(from).unwrap();
    (0..n).map(|i| iso(t0 + i * 900_000)).collect()
}

#[tokio::test]
async fn gleiche_ergebnisse_und_wiederverwendung() {
    let c = ctx();
    let rt = Arc::new(PricesRuntime::new(&c, no_net(), None));
    install_ports(&c, &rt);
    let tm = c.ports.tariff_model.get();
    // Über Zeitraumgrenzen und Sommer-/Winterzeit; zwei Einstellungen im Wechsel (Konfig gespeichert).
    for (i, ts) in slots("2025-12-31T20:00:00Z", 96 * 3).iter().chain(slots("2026-10-24T00:00:00Z", 96 * 3).iter()).enumerate() {
        let p = pricing(if i % 97 == 0 { 2.0 } else { 1.0 });
        let m = Some(5.0 + (i % 13) as f64);
        assert_eq!(
            tm.resolve_user_import_price_ct_kwh_for_slot(ts, m, &p),
            uep::resolve_user_import_price_ct_kwh_for_slot(&rt.prices, Some(&json!({ "ts": ts, "ct_kwh": m })), &p, TZ),
            "{ts}"
        );
        assert_eq!(tm.describe_user_import_tariff_for_slot(ts, &p), uep::describe_user_import_tariff_for_slot(Some(&json!(ts)), &p, TZ));
        assert_eq!(
            tm.resolve_user_import_tariff_mode_for_timestamp(ts, &p),
            uep::resolve_user_import_tariff_mode_for_timestamp(Some(&json!(ts)), &p, TZ)
        );
    }
    // Wiederverwendung: gleiche Einstellung → dieselbe vorberechnete; andere (gespeichert) → neu.
    let a = rt.compiled_pricing(&pricing(1.0));
    assert!(Arc::ptr_eq(&a, &rt.compiled_pricing(&pricing(1.0))));
    let b = rt.compiled_pricing(&pricing(1.7));
    assert!(!Arc::ptr_eq(&a, &b));
    assert!(Arc::ptr_eq(&b, &rt.compiled_pricing(&pricing(1.7))));
    assert!(!Arc::ptr_eq(&a, &rt.compiled_pricing(&pricing(1.0))), "nur die letzte wird behalten");
}

/// Messung: ein Jahr Viertelstunden (35 040 Slots) mit Preis + Beschreibung + Modus über den Port.
#[tokio::test]
#[ignore = "Messung, mit --ignored --nocapture"]
async fn messung_jahr() {
    let c = ctx();
    let rt = Arc::new(PricesRuntime::new(&c, no_net(), None));
    install_ports(&c, &rt);
    let tm = c.ports.tariff_model.get();
    let ts = slots("2025-12-31T23:00:00Z", 35_040);
    let p = pricing(1.0);
    for runde in 0..3 {
        let t = std::time::Instant::now();
        let mut sum = 0.0;
        for s in &ts {
            sum += tm.resolve_user_import_price_ct_kwh_for_slot(s, Some(10.0), &p).unwrap_or(0.0);
            let _ = tm.describe_user_import_tariff_for_slot(s, &p);
            let _ = tm.resolve_user_import_tariff_mode_for_timestamp(s, &p);
        }
        println!("MESSUNG runde {runde}: {:.1} ms (Summe {sum:.3})", t.elapsed().as_secs_f64() * 1000.0);
    }
}

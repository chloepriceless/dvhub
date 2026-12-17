//! Z5 (A-P14-23): Vergleichs-Festpreis und Vergleichs-Grundgebühr der Historie an einem Tag mit Zeitzonen-Tarif.
//! Verglichen wird mit dem Standard-Preis desselben Tarifs („was hätte ein Einheitspreis gekostet“), dieselbe
//! Grundgebühr; ein eingestellter Vergleichspreis geht vor; ohne Bänder wie Node.
#![allow(clippy::unwrap_used)]

use dvhub_prices::user_energy_pricing::{resolve_comparison_base_fee_for_date, resolve_comparison_fixed_price_for_date};
use serde_json::{Value, json};

fn bands() -> Value {
    json!([{ "id": "n1", "label": "Niedrig", "start": "02:00", "end": "06:00", "priceCtKwh": 25.91 }])
}

fn cmp(d: &str, p: &Value) -> Value {
    resolve_comparison_fixed_price_for_date(Some(&json!(d)), p)
}

fn fee(d: &str, p: &Value) -> Value {
    resolve_comparison_base_fee_for_date(Some(&json!(d)), p)
}

#[test]
fn zeitraum_mit_baendern_vergleicht_mit_seinem_standard_preis() {
    let p = json!({
        "mode": "fixed", "fixedGrossImportCtKwh": 30.0, "baseFeeEurMonth": 12.0,
        "periods": [
            { "id": "alt", "label": "Alt", "startDate": "2026-01-01", "endDate": "2026-12-31", "mode": "fixed", "fixedGrossImportCtKwh": 28.0 },
            { "id": "heat", "label": "Octopus Heat", "startDate": "2027-01-09", "endDate": "2027-12-31", "mode": "fixed",
              "fixedGrossImportCtKwh": 32.92, "baseFeeEurMonth": 17.75, "timeBands": bands() },
        ],
    });
    assert_eq!(
        cmp("2027-01-09", &p),
        json!({ "ctKwh": 32.92, "source": "period", "periodId": "heat", "label": "Octopus Heat", "startDate": "2027-01-09" })
    );
    assert_eq!(fee("2027-01-09", &p), json!({ "eurMonth": 17.75, "source": "period" }));
    // Ohne Bänder (Tag ohne Zeitraum, Festpreis): wie Node der letzte abgelaufene Festpreis-Zeitraum.
    assert_eq!(cmp("2027-01-05", &p), json!({ "ctKwh": 28, "source": "period", "periodId": "alt", "label": "Alt" }));
    // Eingestellter Vergleichspreis geht vor.
    let mut q = p.clone();
    q["comparisonFixedCtKwh"] = json!(31.0);
    assert_eq!(cmp("2027-01-09", &q)["source"], json!("configured"));
    // Ohne Standard-Preis kein Vergleich (nicht der alte Zeitraum).
    let mut r = p.clone();
    r["periods"][1]["fixedGrossImportCtKwh"] = Value::Null;
    r["fixedGrossImportCtKwh"] = Value::Null;
    assert_eq!(cmp("2027-01-09", &r), Value::Null);
}

#[test]
fn standard_tarif_mit_baendern_vergleicht_mit_eigener_grundgebuehr() {
    let p = json!({ "mode": "fixed", "fixedGrossImportCtKwh": 32.92, "baseFeeEurMonth": 17.75, "timeBands": bands() });
    assert_eq!(cmp("2027-02-01", &p), json!({ "ctKwh": 32.92, "source": "base", "periodId": null, "label": null }));
    assert_eq!(fee("2027-02-01", &p), json!({ "eurMonth": 17.75, "source": "base" }));
    // Ohne Bänder wie Node: Standard-Tarif ohne Vergleichs-Grundgebühr.
    let ohne = json!({ "mode": "fixed", "fixedGrossImportCtKwh": 32.92, "baseFeeEurMonth": 17.75 });
    assert_eq!(fee("2027-02-01", &ohne), Value::Null);
}

/// Codex-Runde 1 (P3): Zwei Zeiträume mit derselben Kennung – die Vergleichs-Grundgebühr kommt aus dem Zeitraum des Tages.
#[test]
fn grundgebuehr_aus_dem_zeitraum_des_tages_auch_bei_gleicher_kennung() {
    let p = json!({
        "mode": "fixed", "fixedGrossImportCtKwh": 30.0,
        "periods": [
            { "id": "heat", "label": "Heat 2027", "startDate": "2027-01-09", "endDate": "2027-12-31", "mode": "fixed",
              "fixedGrossImportCtKwh": 32.92, "baseFeeEurMonth": 17.75, "timeBands": bands() },
            { "id": "heat", "label": "Heat 2028", "startDate": "2028-01-01", "endDate": "2028-12-31", "mode": "fixed",
              "fixedGrossImportCtKwh": 33.5, "baseFeeEurMonth": 19.0, "timeBands": bands() },
        ],
    });
    assert_eq!(cmp("2028-02-01", &p)["ctKwh"], json!(33.5));
    assert_eq!(fee("2028-02-01", &p), json!({ "eurMonth": 19, "source": "period" }));
}

/// Codex-Runde 3 (P2): Nach dem Ende eines Zeitzonen-Zeitraums vergleicht der Rückfall mit demselben Zeitraum – mit
/// derselben Kennung (`startDate`) wie an dessen eigenen Tagen, damit die Historie nur eine Quelle zeigt.
#[test]
fn abgelaufener_zeitzonen_zeitraum_behaelt_seine_kennung() {
    let p = json!({
        "mode": "dynamic",
        "periods": [
            { "id": "heat", "label": "Heat", "startDate": "2027-01-09", "endDate": "2027-01-31", "mode": "fixed",
              "fixedGrossImportCtKwh": 32.92, "timeBands": bands() },
        ],
    });
    assert_eq!(cmp("2027-01-20", &p), cmp("2027-02-05", &p));
}

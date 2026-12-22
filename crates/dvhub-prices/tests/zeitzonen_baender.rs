//! Zeitvariable Festpreis-Tarife (`timeBands`, Paket Z1, Plan ZEITVARIABLE-TARIFE §3/§5): Octopus Heat und Co.
//!
//! Ein Band ersetzt im Modus `fixed` den Grundpreis (`fixedGrossImportCtKwh`); erstes passendes Band gewinnt; über
//! Mitternacht, `24:00` als Ende, `days` (1 = Montag … 7 = Sonntag, Tag des Bandbeginns) und `months` (1–12).
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_prices::js::{date_parse, iso};
use dvhub_prices::price_outlook::{DisplayHour, import_price_outlook_slots};
use dvhub_prices::price_store::ProviderStore;
use dvhub_prices::user_energy_pricing::{self as uep, CompiledPricing};
use serde_json::{Value, json};

const TZ: &str = "Europe/Berlin";

fn heat_bands() -> Value {
    json!([
        { "id": "n1", "label": "Niedrig", "start": "02:00", "end": "06:00", "priceCtKwh": 25.91 },
        { "id": "n2", "label": "Niedrig", "start": "12:00", "end": "16:00", "priceCtKwh": 25.91 },
        { "id": "h1", "label": "Hoch", "start": "18:00", "end": "21:00", "priceCtKwh": 37.91 }
    ])
}

/// LichtBlick-artiger Festpreis als Standard-Tarif, Heat als Zeitraum ab 09.01.2027.
fn heat_pricing() -> Value {
    json!({
        "mode": "fixed",
        "fixedGrossImportCtKwh": 30.0,
        "periods": [{
            "id": "heat-2027", "label": "Octopus Heat", "startDate": "2027-01-09", "endDate": "2027-12-31",
            "mode": "fixed", "fixedGrossImportCtKwh": 32.92, "baseFeeEurMonth": 17.75, "timeBands": heat_bands()
        }]
    })
}

fn price_at(cp: &CompiledPricing, ts: &str) -> Option<f64> {
    cp.import_price(&ProviderStore::new(), Some(&json!({ "ts": ts, "ct_kwh": 7.5 })), TZ)
}

fn ms(ts: &str) -> i64 {
    date_parse(ts).unwrap()
}

/// Erwarteter Heat-Preis zur lokalen Minute.
fn heat_expected(minute: i64) -> f64 {
    match minute {
        120..360 | 720..960 => 25.91,
        1080..1260 => 37.91,
        _ => 32.92,
    }
}

#[test]
fn heat_alle_96_viertelstunden() {
    let cp = CompiledPricing::new(&heat_pricing());
    // 15.01.2027 (Winterzeit): lokal 00:00 = 23:00Z am Vortag.
    let t0 = ms("2027-01-14T23:00:00Z");
    for i in 0..96 {
        let t = t0 + i * 900_000;
        let minute = i * 15;
        assert_eq!(price_at(&cp, &iso(t)), Some(heat_expected(minute)), "lokal {:02}:{:02}", minute / 60, minute % 60);
    }
    // Grenzen ausdrücklich: 02:00 Niedrig, 06:00 Standard, 21:00 Standard, 18:00 Hoch.
    assert_eq!(price_at(&cp, "2027-01-15T01:00:00Z"), Some(25.91));
    assert_eq!(price_at(&cp, "2027-01-15T05:00:00Z"), Some(32.92));
    assert_eq!(price_at(&cp, "2027-01-15T20:00:00Z"), Some(32.92));
    assert_eq!(price_at(&cp, "2027-01-15T17:00:00Z"), Some(37.91));
    assert_eq!(price_at(&cp, "2027-01-15T19:59:59Z"), Some(37.91));
}

#[test]
fn zeitraumgrenze_um_mitternacht_lokal() {
    let cp = CompiledPricing::new(&heat_pricing());
    // 08.01. 23:45 lokal = 22:45Z → Standard-Tarif 30 (keine Bänder dort, auch nicht 18–21 Uhr).
    assert_eq!(price_at(&cp, "2027-01-08T22:45:00Z"), Some(30.0));
    assert_eq!(price_at(&cp, "2027-01-08T18:00:00Z"), Some(30.0));
    // 09.01. 00:00 lokal = 08.01. 23:00Z → Heat Standard; 02:00 lokal → Niedrig.
    assert_eq!(price_at(&cp, "2027-01-08T23:00:00Z"), Some(32.92));
    assert_eq!(price_at(&cp, "2027-01-09T01:00:00Z"), Some(25.91));
    // Nach dem Zeitraum wieder der Standard-Tarif.
    assert_eq!(price_at(&cp, "2027-12-31T23:00:00Z"), Some(30.0));
}

#[test]
fn zeitumstellung_maerz_und_oktober() {
    let cp = CompiledPricing::new(&heat_pricing());
    // 28.03.2027: 02:00 CET → 03:00 CEST um 01:00Z.
    assert_eq!(price_at(&cp, "2027-03-28T00:45:00Z"), Some(32.92), "01:45 CET Standard");
    assert_eq!(price_at(&cp, "2027-03-28T01:00:00Z"), Some(25.91), "03:00 CEST Niedrig");
    assert_eq!(price_at(&cp, "2027-03-28T03:45:00Z"), Some(25.91), "05:45 CEST Niedrig");
    assert_eq!(price_at(&cp, "2027-03-28T04:00:00Z"), Some(32.92), "06:00 CEST Standard");
    let count = |day0: &str, n: i64| {
        let t0 = ms(day0);
        (0..n).filter(|i| price_at(&cp, &iso(t0 + i * 900_000)) == Some(25.91)).count()
    };
    // Lokaler Tag 28.03.: 23 h (92 Slots) ab 27.03. 23:00Z; Niedrig 03–06 (3 h) + 12–16 (4 h) = 28 Slots.
    assert_eq!(count("2027-03-27T23:00:00Z", 92), 28);
    // 31.10.2027: 03:00 CEST → 02:00 CET um 01:00Z; lokaler Tag 25 h (100 Slots) ab 30.10. 22:00Z; 02–06 doppelt
    // durchlaufene Stunde: 5 h + 4 h = 36 Slots.
    assert_eq!(count("2027-10-30T22:00:00Z", 100), 36);
    assert_eq!(price_at(&cp, "2027-10-31T00:00:00Z"), Some(25.91), "02:00 CEST");
    assert_eq!(price_at(&cp, "2027-10-31T01:00:00Z"), Some(25.91), "02:00 CET");
    assert_eq!(price_at(&cp, "2027-10-31T05:00:00Z"), Some(32.92), "06:00 CET");
}

#[test]
fn tage_monate_und_reihenfolge() {
    let p = json!({
        "mode": "fixed", "fixedGrossImportCtKwh": 30,
        "timeBands": [
            { "id": "sommer", "label": "Sommer-Mittag", "start": "13:00", "end": "15:00", "priceCtKwh": 15, "months": [6, 7, 8] },
            { "id": "we", "label": "Wochenende", "start": "10:00", "end": "14:00", "priceCtKwh": 20, "days": [6, 7] },
            { "id": "spaeter", "label": "Überdeckt", "start": "10:00", "end": "14:00", "priceCtKwh": 99 }
        ]
    });
    let cp = CompiledPricing::new(&p);
    // Sa 16.01.2027 11:00 lokal (10:00Z): Wochenende.
    assert_eq!(price_at(&cp, "2027-01-16T10:00:00Z"), Some(20.0));
    // Fr 15.01.2027 11:00: kein Wochenende → drittes Band (Liste in Reihenfolge).
    assert_eq!(price_at(&cp, "2027-01-15T10:00:00Z"), Some(99.0));
    // So 04.07.2027 13:30 CEST (11:30Z): Sommer-Band steht vorn → 15.
    assert_eq!(price_at(&cp, "2027-07-04T11:30:00Z"), Some(15.0));
    // Sa 16.01. 13:30 lokal: kein Sommer → Wochenende.
    assert_eq!(price_at(&cp, "2027-01-16T12:30:00Z"), Some(20.0));
    // Sa 16.01. 15:00 lokal: kein Band → Grundpreis.
    assert_eq!(price_at(&cp, "2027-01-16T14:00:00Z"), Some(30.0));
}

#[test]
fn ueber_mitternacht_zaehlt_der_beginntag_und_24_uhr_als_ende() {
    let p = json!({
        "mode": "fixed", "fixedGrossImportCtKwh": 30,
        "timeBands": [
            { "id": "fr-nacht", "start": "22:00", "end": "02:00", "priceCtKwh": 10, "days": [5] },
            { "id": "abend", "start": "20:00", "end": "24:00", "priceCtKwh": 12, "months": [3] }
        ]
    });
    let cp = CompiledPricing::new(&p);
    // Fr 15.01.2027 23:00 lokal → 10; Sa 16.01. 01:45 → 10 (gehört zur Freitagnacht); Sa 02:00 → 30.
    assert_eq!(price_at(&cp, "2027-01-15T22:00:00Z"), Some(10.0));
    assert_eq!(price_at(&cp, "2027-01-16T00:45:00Z"), Some(10.0));
    assert_eq!(price_at(&cp, "2027-01-16T01:00:00Z"), Some(30.0));
    // Fr 15.01. 01:00 lokal gehört zur Donnerstagnacht → 30; Sa 23:00 → 30.
    assert_eq!(price_at(&cp, "2027-01-15T00:00:00Z"), Some(30.0));
    assert_eq!(price_at(&cp, "2027-01-16T22:00:00Z"), Some(30.0));
    // 24:00: März 23:45 lokal (22:45Z) im Band, 00:00 nicht mehr.
    assert_eq!(price_at(&cp, "2027-03-10T22:45:00Z"), Some(12.0));
    assert_eq!(price_at(&cp, "2027-03-10T23:00:00Z"), Some(30.0));
    // Bandbeginn 31.03. 20:00 (März), 01.04. 00:00 schon April und nach 24:00 ohnehin vorbei.
    assert_eq!(price_at(&cp, "2027-03-31T21:30:00Z"), Some(12.0));
}

#[test]
fn ungueltige_baender_werden_uebersprungen() {
    let p = json!({
        "mode": "fixed", "fixedGrossImportCtKwh": 30,
        "timeBands": [
            "kein Objekt",
            { "id": "ohne-preis", "start": "00:00", "end": "24:00" },
            { "id": "leerer-preis", "start": "00:00", "end": "24:00", "priceCtKwh": "" },
            { "id": "text-preis", "start": "00:00", "end": "24:00", "priceCtKwh": "abc" },
            { "id": "zeit", "start": "25:00", "end": "24:00", "priceCtKwh": 1 },
            { "id": "start-24", "start": "24:00", "end": "02:00", "priceCtKwh": 1 },
            { "id": "gleich", "start": "05:00", "end": "05:00", "priceCtKwh": 1 },
            { "id": "tage-leer", "start": "00:00", "end": "24:00", "priceCtKwh": 1, "days": [] },
            { "id": "tag-8", "start": "00:00", "end": "24:00", "priceCtKwh": 1, "days": [8] },
            { "id": "monat-0", "start": "00:00", "end": "24:00", "priceCtKwh": 1, "months": [0] },
            { "id": "gut", "start": "10:00", "end": "11:00", "priceCtKwh": 21.004 }
        ]
    });
    let cp = CompiledPricing::new(&p);
    assert_eq!(price_at(&cp, "2027-01-15T08:00:00Z"), Some(30.0), "09:00 lokal: kein gültiges Band");
    assert_eq!(price_at(&cp, "2027-01-15T04:00:00Z"), Some(30.0), "05:00 lokal: start = end trifft nie");
    assert_eq!(price_at(&cp, "2027-01-15T09:15:00Z"), Some(21.0), "gültiges Band, gerundet auf 2 Stellen");
}

#[test]
fn standard_tarif_vererbung_und_abschalten_im_zeitraum() {
    let p = json!({
        "mode": "fixed", "fixedGrossImportCtKwh": 30,
        "timeBands": [{ "id": "go", "label": "Go", "start": "00:00", "end": "05:00", "priceCtKwh": 22 }],
        "periods": [
            { "id": "erbt", "startDate": "2027-02-01", "endDate": "2027-02-28", "mode": "fixed", "fixedGrossImportCtKwh": 31 },
            { "id": "aus", "startDate": "2027-03-01", "endDate": "2027-03-31", "mode": "fixed", "fixedGrossImportCtKwh": 32, "timeBands": [] },
            { "id": "dyn", "startDate": "2027-04-01", "endDate": "2027-04-30", "mode": "dynamic",
              "dynamicComponents": { "energyMarkupCtKwh": 1, "gridChargesCtKwh": 10, "leviesAndFeesCtKwh": 2, "vatPct": 19 } }
        ]
    });
    let cp = CompiledPricing::new(&p);
    // Standard-Tarif: 01:00 lokal → Go, 06:00 → 30.
    assert_eq!(price_at(&cp, "2027-01-15T00:00:00Z"), Some(22.0));
    assert_eq!(price_at(&cp, "2027-01-15T05:00:00Z"), Some(30.0));
    // Zeitraum ohne eigene Bänder erbt sie (wie module3Windows), Grundpreis aus dem Zeitraum.
    assert_eq!(price_at(&cp, "2027-02-15T00:00:00Z"), Some(22.0));
    assert_eq!(price_at(&cp, "2027-02-15T05:00:00Z"), Some(31.0));
    // Leere Liste im Zeitraum schaltet ab.
    assert_eq!(price_at(&cp, "2027-03-15T00:00:00Z"), Some(32.0));
    // Modus dynamic: Bänder wirken nicht (gleich wie ohne Bänder im Standard-Tarif).
    let mut ohne = p.clone();
    ohne.as_object_mut().unwrap().remove("timeBands");
    let dyn_price = price_at(&CompiledPricing::new(&ohne), "2027-04-15T00:00:00Z");
    assert!(dyn_price.is_some_and(|d| (d - 30.0).abs() > 1.0), "{dyn_price:?}");
    assert_eq!(price_at(&cp, "2027-04-15T00:00:00Z"), dyn_price);
}

#[test]
fn baender_im_dynamischen_standard_tarif_wirken_nicht_auch_nicht_vor_gilt_ab() {
    let dynamic = json!({
        "mode": "dynamic", "validFrom": "2027-02-01", "fixedGrossImportCtKwh": 30,
        "dynamicComponents": { "energyMarkupCtKwh": 1, "gridChargesCtKwh": 10, "leviesAndFeesCtKwh": 2, "vatPct": 19 }
    });
    let mut with_bands = dynamic.clone();
    with_bands["timeBands"] = json!([{ "start": "00:00", "end": "24:00", "priceCtKwh": 1 }]);
    let (a, b) = (CompiledPricing::new(&dynamic), CompiledPricing::new(&with_bands));
    for ts in ["2027-01-15T00:00:00Z", "2027-03-15T00:00:00Z"] {
        assert_eq!(price_at(&b, ts), price_at(&a, ts), "{ts}");
    }
    assert_eq!(price_at(&b, "2027-01-15T00:00:00Z"), Some(30.0), "vor „gilt ab“: Festpreis ohne Bänder");
    // Gegenprobe: derselbe Standard-Tarif als Festpreis nutzt die Bänder.
    let mut fixed = with_bands.clone();
    fixed["mode"] = json!("fixed");
    assert_eq!(price_at(&CompiledPricing::new(&fixed), "2027-03-15T00:00:00Z"), Some(1.0));
}

#[test]
fn modul3_fenster_geht_vor_band() {
    let p = json!({
        "mode": "fixed", "fixedGrossImportCtKwh": 30,
        "usesParagraph14aModule3": true,
        "module3Windows": { "window1": { "enabled": true, "start": "02:00", "end": "03:00", "priceCtKwh": 5 } },
        "timeBands": heat_bands()
    });
    let cp = CompiledPricing::new(&p);
    assert_eq!(price_at(&cp, "2027-01-15T01:30:00Z"), Some(5.0), "02:30 lokal: Fenster");
    assert_eq!(price_at(&cp, "2027-01-15T02:30:00Z"), Some(25.91), "03:30 lokal: Band");
}

#[test]
fn ohne_bandliste_einzel_rechner_und_vorberechnung_gleich() {
    let p = heat_pricing();
    let t0 = ms("2027-01-08T20:00:00Z");
    for i in 0..(96 * 2) {
        let ts = iso(t0 + i * 900_000);
        let row = json!({ "ts": ts, "ct_kwh": 7.5 });
        assert_eq!(
            uep::resolve_user_import_price_ct_kwh_for_slot(&ProviderStore::new(), Some(&row), &p, TZ),
            price_at(&CompiledPricing::new(&p), &ts),
            "{ts}"
        );
    }
    // 09.01. 02:00 lokal: beide Wege rechnen Niedrig.
    let row = json!({ "ts": "2027-01-09T01:00:00Z", "ct_kwh": 7.5 });
    assert_eq!(uep::resolve_user_import_price_ct_kwh_for_slot(&ProviderStore::new(), Some(&row), &p, TZ), Some(25.91));
}

#[test]
fn preisausblick_nutzt_baender() {
    let cp = CompiledPricing::new(&heat_pricing());
    // Stunde 15.01.2027 02:00 lokal (01:00Z) und 18:00 lokal (17:00Z).
    let hours: Vec<DisplayHour> = ["2027-01-15T01:00:00Z", "2027-01-15T17:00:00Z", "2027-01-15T07:00:00Z"]
        .iter()
        .map(|t| DisplayHour { ts: ms(t) as f64, p50: 9.0, p10: Some(5.0), p90: Some(14.0), lead_days: Some(1.0) })
        .collect();
    let slots = import_price_outlook_slots(&ProviderStore::new(), &hours, &cp, TZ, ms("2027-01-14T00:00:00Z") as f64);
    let p50: Vec<f64> = slots.iter().map(|s| s["p50"].as_f64().unwrap()).collect();
    assert_eq!(p50, [25.91; 4].into_iter().chain([37.91; 4]).chain([32.92; 4]).collect::<Vec<_>>());
    // Festpreis-Band: Spanne ohne Bedeutung, p10 = p90 = p50.
    assert_eq!(slots[0]["p10"], json!(25.91));
    assert_eq!(slots[0]["p90"], json!(25.91));
}

#[test]
fn status_vergleich_nutzt_baender() {
    let cfg = json!({ "userEnergyPricing": heat_pricing() });
    let rows = json!([
        { "ts": "2027-01-15T01:00:00Z", "ct_kwh": 8.0 },
        { "ts": "2027-01-15T05:00:00Z", "ct_kwh": 8.0 },
        { "ts": "2027-01-15T17:00:00Z", "ct_kwh": 8.0 }
    ]);
    let cur = json!("2027-01-15T01:00:00Z");
    let s = uep::user_energy_pricing_summary(&ProviderStore::new(), &cfg, Some(&rows), Some(&cur), ms("2027-01-15T01:00:00Z"), TZ);
    let imports: Vec<Value> = s["slots"].as_array().unwrap().iter().map(|r| r["importPriceCtKwh"].clone()).collect();
    assert_eq!(imports, vec![json!(25.91), json!(32.92), json!(37.91)]);
    assert_eq!(s["current"]["importPriceCtKwh"], json!(25.91));
}

#[test]
fn tage_als_kommazahl_ohne_rest_gelten() {
    // JSON-Zahl 6.0 statt 6 (von Hand bearbeitete Datei, andere Werkzeuge): gleiche Bedeutung wie im Sanitizer.
    let p = json!({
        "mode": "fixed", "fixedGrossImportCtKwh": 30,
        "timeBands": [{ "start": "00:00", "end": "24:00", "priceCtKwh": 20, "days": [6.0, 7.0], "months": [1.0] }]
    });
    let cp = CompiledPricing::new(&p);
    assert_eq!(price_at(&cp, "2027-01-16T10:00:00Z"), Some(20.0), "Samstag im Januar");
    assert_eq!(price_at(&cp, "2027-01-15T10:00:00Z"), Some(30.0), "Freitag");
}

#[test]
fn preis_nur_als_zahl_und_zeiten_im_viertelstundenraster() {
    // `false`, `[]`, Leerraum würden nach JS-Regeln 0 (kostenloser Strom), `true` 1: Band verwerfen.
    for bad in [json!(false), json!(true), json!([]), json!("  "), json!({})] {
        let p = json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30,
            "timeBands": [{ "start": "00:00", "end": "24:00", "priceCtKwh": bad }] });
        assert_eq!(price_at(&CompiledPricing::new(&p), "2027-01-15T10:00:00Z"), Some(30.0), "{bad}");
    }
    let p = json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30,
        "timeBands": [{ "start": "00:00", "end": "24:00", "priceCtKwh": " 21.5 " }] });
    assert_eq!(price_at(&CompiledPricing::new(&p), "2027-01-15T10:00:00Z"), Some(21.5), "Zahl als Text");
    // Slots sind Viertelstunden: 10:05 oder 10:20 passen nicht ins Raster → verworfen.
    for (start, end) in [("10:05", "11:00"), ("10:00", "10:20")] {
        let p = json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30,
            "timeBands": [{ "start": start, "end": end, "priceCtKwh": 5 }] });
        assert_eq!(price_at(&CompiledPricing::new(&p), "2027-01-15T09:15:00Z"), Some(30.0), "{start}–{end}");
    }
}

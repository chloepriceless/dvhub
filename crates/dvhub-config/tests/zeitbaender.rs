//! Zeitvariable Bänder `userEnergyPricing.timeBands` und `periods[].timeBands` (Paket Z2, Abweichung A-P14-22):
//! Sanitizer, Grenzen, Rundlauf Speichern/Laden, Schema. Ohne Bänder bleibt alles wie in Node (Golden-Tests).
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_config::sanitize::sanitize_raw_config;
use dvhub_config::{load_config_file_at, save_config_file_at};
use serde_json::{Value, json};

fn heat_bands() -> Value {
    json!([
        { "id": "n1", "label": "Niedrig", "start": "02:00", "end": "06:00", "priceCtKwh": 25.91 },
        { "id": "n2", "label": "Niedrig", "start": "12:00", "end": "16:00", "priceCtKwh": 25.91 },
        { "id": "h1", "label": "Hoch", "start": "18:00", "end": "21:00", "priceCtKwh": 37.91 }
    ])
}

fn heat_period(bands: Value) -> Value {
    json!({
        "id": "heat-2027", "label": "Octopus Heat", "startDate": "2027-01-09", "endDate": "2027-12-31",
        "mode": "fixed", "fixedGrossImportCtKwh": 32.92, "timeBands": bands
    })
}

fn sanitize(uep: Value) -> (Value, Vec<String>) {
    let r = sanitize_raw_config(&json!({ "userEnergyPricing": uep }), 0).unwrap();
    (r.raw["userEnergyPricing"].clone(), r.warnings)
}

fn period_bands(uep: Value) -> (Value, Vec<String>) {
    let (u, w) = sanitize(json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30, "periods": [heat_period(uep)] }));
    (u["periods"][0].get("timeBands").cloned().unwrap_or(Value::Null), w)
}

fn band_warnings(w: &[String]) -> Vec<&String> {
    w.iter().filter(|w| w.contains("timeBands")).collect()
}

#[test]
fn heat_bleibt_im_zeitraum_und_im_standard_tarif_erhalten() {
    let (b, w) = period_bands(heat_bands());
    assert_eq!(b, heat_bands());
    assert!(band_warnings(&w).is_empty(), "{w:?}");
    let (u, w) = sanitize(json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30, "timeBands": heat_bands() }));
    assert_eq!(u["timeBands"], heat_bands());
    assert!(band_warnings(&w).is_empty(), "{w:?}");
    // Leere Liste im Zeitraum bleibt (schaltet geerbte Bänder ab).
    assert_eq!(period_bands(json!([])).0, json!([]));
}

#[test]
fn normalisiert_zahlen_tage_monate_und_kennung() {
    let (b, w) = period_bands(json!([
        { "start": " 22:00 ", "end": "24:00", "priceCtKwh": "21.5", "days": [7, 5, 5], "months": [12, 1] },
        { "id": "", "label": 7, "start": "00:00", "end": "05:00", "priceCtKwh": -1.2 }
    ]));
    assert_eq!(
        b,
        json!([
            { "id": "band-1", "label": "", "start": "22:00", "end": "24:00", "priceCtKwh": 21.5, "days": [5, 7], "months": [1, 12] },
            { "id": "band-2", "label": "7", "start": "00:00", "end": "05:00", "priceCtKwh": -1.2 }
        ])
    );
    assert!(band_warnings(&w).is_empty(), "{w:?}");
}

#[test]
fn fehlerhafte_baender_werden_mit_warnung_verworfen() {
    let cases = [
        json!("kein Objekt"),
        json!({ "start": "2:00", "end": "06:00", "priceCtKwh": 1 }),
        json!({ "start": "24:00", "end": "06:00", "priceCtKwh": 1 }),
        json!({ "start": "02:00", "end": "25:00", "priceCtKwh": 1 }),
        json!({ "start": "02:00", "end": "02:00", "priceCtKwh": 1 }),
        json!({ "start": "02:00", "end": "06:00" }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": "" }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": "25,91" }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": 1, "days": [] }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": 1, "days": [0] }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": 1, "days": ["mo"] }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": 1, "months": [13] }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": 1, "months": [1.5] }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": 1, "months": "1" }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": false }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": true }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": [] }),
        json!({ "start": "02:00", "end": "06:00", "priceCtKwh": "   " }),
        json!({ "start": "02:05", "end": "06:00", "priceCtKwh": 1 }),
        json!({ "start": "02:00", "end": "06:10", "priceCtKwh": 1 }),
    ];
    for c in cases {
        let (b, w) = period_bands(json!([c.clone(), { "id": "gut", "start": "10:00", "end": "11:00", "priceCtKwh": 2 }]));
        assert_eq!(b, json!([{ "id": "gut", "label": "", "start": "10:00", "end": "11:00", "priceCtKwh": 2 }]), "{c}");
        assert_eq!(band_warnings(&w).len(), 1, "{c}: {w:?}");
        assert!(band_warnings(&w)[0].starts_with("userEnergyPricing.periods.heat-2027.timeBands.0:"), "{w:?}");
    }
    // Keine Liste: Feld weg mit Warnung, Zeitraum bleibt.
    let (u, w) = sanitize(json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30, "periods": [heat_period(json!({ "a": 1 }))] }));
    assert!(u["periods"][0].get("timeBands").is_none());
    assert_eq!(u["periods"][0]["id"], json!("heat-2027"));
    assert_eq!(band_warnings(&w).len(), 1, "{w:?}");
}

#[test]
fn hoher_preis_warnt_bleibt_aber() {
    let (b, w) = period_bands(json!([{ "id": "x", "start": "10:00", "end": "11:00", "priceCtKwh": 120 }]));
    assert_eq!(b[0]["priceCtKwh"], json!(120));
    assert_eq!(band_warnings(&w).len(), 1, "{w:?}");
    let (_, w) = period_bands(json!([{ "id": "x", "start": "10:00", "end": "11:00", "priceCtKwh": 99 }]));
    assert!(band_warnings(&w).is_empty(), "99 ct ist noch erlaubt: {w:?}");
}

#[test]
fn hoechstens_24_baender() {
    let many: Vec<Value> =
        (0..30).map(|i| json!({ "id": format!("b{i}"), "start": format!("{:02}:00", i % 24), "end": "24:00", "priceCtKwh": i })).collect();
    let (b, w) = period_bands(Value::Array(many));
    let b = b.as_array().unwrap();
    assert_eq!(b.len(), 24);
    assert_eq!(b[23]["id"], json!("b23"));
    assert_eq!(band_warnings(&w).len(), 1, "{w:?}");
}

#[test]
fn baender_ausserhalb_festpreis_werden_verworfen() {
    let dc = json!({ "energyMarkupCtKwh": 1, "gridChargesCtKwh": 10, "leviesAndFeesCtKwh": 2, "vatPct": 19 });
    let mut p = heat_period(heat_bands());
    p["mode"] = json!("dynamic");
    p["dynamicComponents"] = dc.clone();
    let (u, w) = sanitize(json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30, "periods": [p] }));
    assert!(u["periods"][0].get("timeBands").is_none());
    assert_eq!(u["periods"][0]["mode"], json!("dynamic"), "Zeitraum bleibt");
    assert_eq!(band_warnings(&w).len(), 1, "{w:?}");
    // Standard-Tarif dynamisch oder Anbieter: Feld weg mit Warnung.
    for mode in ["dynamic", "provider"] {
        let (u, w) = sanitize(json!({ "mode": mode, "dynamicComponents": dc, "timeBands": heat_bands() }));
        assert!(u.get("timeBands").is_none(), "{mode}");
        assert_eq!(band_warnings(&w).len(), 1, "{mode}: {w:?}");
    }
}

#[test]
fn rundlauf_speichern_laden_ohne_verlust() {
    let dir = std::env::temp_dir().join(format!("dvhub-zv-cfg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    let raw = json!({
        "userEnergyPricing": {
            "mode": "fixed", "fixedGrossImportCtKwh": 30,
            "timeBands": [{ "id": "go", "label": "Go", "start": "00:00", "end": "05:00", "priceCtKwh": 22, "days": [1, 2, 3, 4, 5] }],
            "periods": [heat_period(heat_bands())]
        }
    });
    save_config_file_at(&path, &raw, 0).unwrap();
    let a = load_config_file_at(&path, 0).unwrap();
    let u = &a.raw_config["userEnergyPricing"];
    assert_eq!(u["timeBands"], raw["userEnergyPricing"]["timeBands"]);
    assert_eq!(u["periods"][0]["timeBands"], heat_bands());
    assert_eq!(a.effective_config["userEnergyPricing"]["periods"][0]["timeBands"], heat_bands());
    // Zweites Speichern des Geladenen ändert nichts.
    save_config_file_at(&path, &a.raw_config, 0).unwrap();
    let b = load_config_file_at(&path, 0).unwrap();
    assert_eq!(b.raw_config, a.raw_config);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn schema_kennt_das_feld_und_ohne_baender_kommt_keins_dazu() {
    assert!(dvhub_config::data::fields().iter().any(|f| f.path == "userEnergyPricing.timeBands"));
    let (u, _) = sanitize(json!({ "mode": "fixed", "fixedGrossImportCtKwh": 30, "periods": [{
        "id": "p", "startDate": "2027-01-01", "endDate": "2027-01-31", "mode": "fixed", "fixedGrossImportCtKwh": 31 }] }));
    assert!(u.get("timeBands").is_none());
    assert!(u["periods"][0].get("timeBands").is_none());
}

/// Christin 17.12.2026: In abgeschlossenen Jahren ändert sich nichts mehr. Ein Zeitraum, der vor dem laufenden Jahr
/// endete und die Bänder des Standard-Tarifs übernimmt, behält beim Ändern des Standard-Tarifs die alten Bänder.
#[test]
fn abgeschlossene_jahre_behalten_die_baender_beim_aendern_des_standard_tarifs() {
    use dvhub_config::load::freeze_closed_periods;
    let now = 1_797_512_400_000; // 17.12.2026
    let alt = json!([{ "id": "go", "label": "Go", "start": "00:00", "end": "05:00", "priceCtKwh": 22 }]);
    let p2025 = json!({ "id": "2025", "startDate": "2025-01-01", "endDate": "2025-12-31", "mode": "fixed", "fixedGrossImportCtKwh": 31 });
    let p2026 = json!({ "id": "2026", "startDate": "2026-01-01", "endDate": "2026-12-31", "mode": "fixed", "fixedGrossImportCtKwh": 32 });
    let cfg = |mode: &str, bands: Value, periods: Value| json!({ "userEnergyPricing": { "mode": mode, "fixedGrossImportCtKwh": 30, "timeBands": bands, "periods": periods } });
    let periods = json!([p2025, p2026]);
    let saved = freeze_closed_periods(&cfg("fixed", alt.clone(), periods.clone()), &cfg("fixed", heat_bands(), periods.clone()), now);
    let out = &saved["userEnergyPricing"]["periods"];
    assert_eq!(out[0]["timeBands"], alt, "2025 behält die alten Bänder: {}", out[0]);
    assert!(out[1].get("timeBands").is_none(), "das laufende Jahr übernimmt weiter: {}", out[1]);
    // Hatte der Standard-Tarif vorher keine Bänder, bleibt der abgeschlossene Zeitraum ohne.
    let saved = freeze_closed_periods(&cfg("fixed", Value::Null, periods.clone()), &cfg("fixed", heat_bands(), periods.clone()), now);
    assert_eq!(saved["userEnergyPricing"]["periods"][0]["timeBands"], json!([]));
    // Unveränderter Standard-Tarif: nichts wird festgeschrieben.
    let same = cfg("fixed", alt.clone(), periods.clone());
    assert_eq!(freeze_closed_periods(&same, &same, now), same);
    // Wechsel des Standard-Tarifs auf „Anbieter“ entfernt seine Bänder: auch dann behält 2025 die alten.
    let saved = freeze_closed_periods(&cfg("fixed", alt.clone(), periods.clone()), &cfg("provider", alt.clone(), periods.clone()), now);
    assert_eq!(saved["userEnergyPricing"]["periods"][0]["timeBands"], alt);
    // Ein neu angelegter alter Zeitraum und einer, der vorher eigene Bänder hatte, übernehmen wie gewünscht.
    let own = json!([{ "id": "eigen", "label": "E", "start": "01:00", "end": "02:00", "priceCtKwh": 15 }]);
    let mut p2025_own = p2025.clone();
    p2025_own["timeBands"] = own;
    let p2024 = json!({ "id": "2024", "startDate": "2024-01-01", "endDate": "2024-12-31", "mode": "fixed", "fixedGrossImportCtKwh": 29 });
    let saved = freeze_closed_periods(&cfg("fixed", alt, json!([p2025_own])), &cfg("fixed", heat_bands(), json!([p2025, p2024])), now);
    let out = &saved["userEnergyPricing"]["periods"];
    assert!(out[0].get("timeBands").is_none() && out[1].get("timeBands").is_none(), "{out}");
    // Ohne Modus gilt „fest“; die Kennung kommt als Zahl oder fehlt (dann period-1).
    let sparse =
        |bands: Value, p: Value| json!({ "userEnergyPricing": { "fixedGrossImportCtKwh": 30, "timeBands": bands, "periods": [p] } });
    let mut numeric = p2025.clone();
    numeric["id"] = json!(2025);
    let saved = freeze_closed_periods(&sparse(alt2(), p2025.clone()), &sparse(heat_bands(), numeric), now);
    assert_eq!(saved["userEnergyPricing"]["periods"][0]["timeBands"], alt2());
    let mut unnamed = p2025.clone();
    unnamed.as_object_mut().unwrap().remove("id");
    let saved = freeze_closed_periods(&sparse(alt2(), unnamed.clone()), &sparse(heat_bands(), unnamed), now);
    assert_eq!(saved["userEnergyPricing"]["periods"][0]["timeBands"], alt2());
}

fn alt2() -> Value {
    json!([{ "id": "go", "label": "Go", "start": "00:00", "end": "05:00", "priceCtKwh": 22 }])
}

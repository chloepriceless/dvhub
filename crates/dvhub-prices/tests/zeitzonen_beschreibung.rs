//! Beschreibung je Slot mit zeitvariablen Bändern (Paket Z3): `bandId`, `bandLabel`, `tariffKind`, `nextChangeAt`,
//! `nextPriceCtKwh` in `describe()`, über den Port `TariffModel` (Historie), im Preis-Ausblick und in
//! `userEnergyPricing.current` (`/api/status`). Ohne Bänder bleibt die Ausgabe wie in Node (keine neuen Felder).
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_prices::fetch::{FetchError, ScriptedFetch};
use dvhub_prices::js::date_parse;
use dvhub_prices::price_outlook::{DisplayHour, import_price_outlook_slots};
use dvhub_prices::price_store::ProviderStore;
use dvhub_prices::runtime::{PricesRuntime, install_ports};
use dvhub_prices::user_energy_pricing::{self as uep, CompiledPricing};
use serde_json::{Value, json};
use std::sync::Arc;

const TZ: &str = "Europe/Berlin";

fn heat_pricing() -> Value {
    json!({
        "mode": "fixed",
        "fixedGrossImportCtKwh": 30.0,
        "periods": [
            { "id": "heat-2027", "label": "Octopus Heat", "startDate": "2027-01-09", "endDate": "2027-12-31",
              "mode": "fixed", "fixedGrossImportCtKwh": 32.92, "baseFeeEurMonth": 17.75,
              "timeBands": [
                { "id": "n1", "label": "Niedrig", "start": "02:00", "end": "06:00", "priceCtKwh": 25.91 },
                { "id": "n2", "label": "Niedrig", "start": "12:00", "end": "16:00", "priceCtKwh": 25.91 },
                { "id": "h1", "label": "Hoch", "start": "18:00", "end": "21:00", "priceCtKwh": 37.91 }
              ] },
            { "id": "dyn-2028", "startDate": "2028-01-01", "endDate": "2028-12-31", "mode": "dynamic",
              "dynamicComponents": { "energyMarkupCtKwh": 1, "gridChargesCtKwh": 10, "leviesAndFeesCtKwh": 2, "vatPct": 19 } }
        ]
    })
}

fn ms(ts: &str) -> i64 {
    date_parse(ts).unwrap()
}

fn describe(ts: &str) -> Value {
    uep::describe_user_import_tariff_for_slot(Some(&json!(ts)), &heat_pricing(), TZ)
}

fn next(d: &Value) -> Value {
    json!([d["nextChangeAt"], d["nextPriceCtKwh"]])
}

fn fields(d: &Value) -> Value {
    json!([d["bandId"], d["bandLabel"], d["tariffKind"], d["nextChangeAt"], d["nextPriceCtKwh"], d["module3Active"]])
}

#[test]
fn felder_je_slot_im_heat_zeitraum() {
    // 15.01.2027 02:00 lokal (01:00Z): Niedrig bis 06:00 lokal (05:00Z), danach Standard.
    assert_eq!(fields(&describe("2027-01-15T01:00:00Z")), json!(["n1", "Niedrig", "tou", "2027-01-15T05:00:00.000Z", 32.92, false]));
    // 05:45 lokal: gleiche Zone, Wechsel noch 05:00Z.
    assert_eq!(fields(&describe("2027-01-15T04:45:00Z"))[3], json!("2027-01-15T05:00:00.000Z"));
    // 06:00 lokal: Standard (kein Band), nächster Wechsel 12:00 lokal auf Niedrig.
    assert_eq!(fields(&describe("2027-01-15T05:00:00Z")), json!([null, null, "tou", "2027-01-15T11:00:00.000Z", 25.91, false]));
    // 16:00 → 18:00 Hoch; 18:00 → 21:00 Standard; 21:00 → 02:00 am Folgetag Niedrig.
    assert_eq!(next(&describe("2027-01-15T15:00:00Z")), json!(["2027-01-15T17:00:00.000Z", 37.91]));
    assert_eq!(fields(&describe("2027-01-15T17:00:00Z")), json!(["h1", "Hoch", "tou", "2027-01-15T20:00:00.000Z", 32.92, false]));
    assert_eq!(next(&describe("2027-01-15T20:00:00Z")), json!(["2027-01-16T01:00:00.000Z", 25.91]));
    // Grundgebühr und Tarif kommen weiter aus dem Zeitraum.
    let d = describe("2027-01-15T01:00:00Z");
    assert_eq!(
        (d["tariffKey"].clone(), d["baseFeeEurMonth"].clone(), d["mode"].clone()),
        (json!("period:heat-2027"), json!(17.75), json!("fixed"))
    );
}

#[test]
fn naechster_wechsel_ueber_zeitraum_und_zeitumstellung() {
    // 08.01. 20:00 lokal: Standard-Tarif 30 ohne Bänder; Wechsel um Mitternacht lokal (23:00Z) auf Heat-Standard.
    let d = describe("2027-01-08T19:00:00Z");
    assert_eq!(fields(&d), json!([null, null, "fixed", "2027-01-08T23:00:00.000Z", 32.92, false]));
    // 28.03.2027 01:00 CET (00:00Z): Standard bis 02:00 CET → die Uhr springt auf 03:00 CEST = 01:00Z, dann Niedrig.
    assert_eq!(next(&describe("2027-03-28T00:00:00Z")), json!(["2027-03-28T01:00:00.000Z", 25.91]));
    // 31.10.2027 02:00 CEST (00:00Z): Niedrig bis 06:00 CET = 05:00Z (eine Stunde länger).
    assert_eq!(next(&describe("2027-10-31T00:00:00Z")), json!(["2027-10-31T05:00:00.000Z", 32.92]));
    // 31.12.2027 21:00 lokal: nächster Wechsel 01.01.2028 00:00 lokal auf dynamisch → Preis unbekannt.
    assert_eq!(next(&describe("2027-12-31T20:00:00Z")), json!(["2027-12-31T23:00:00.000Z", null]));
    // Im dynamischen Zeitraum: kein Festpreis-Wechsel bestimmbar.
    assert_eq!(fields(&describe("2028-02-01T10:00:00Z")), json!([null, null, "dynamic", null, null, false]));
}

#[test]
fn ohne_baender_keine_neuen_felder() {
    let mut p = heat_pricing();
    p["periods"][0].as_object_mut().unwrap().remove("timeBands");
    let d = uep::describe_user_import_tariff_for_slot(Some(&json!("2027-01-15T01:00:00Z")), &p, TZ);
    for k in ["bandId", "bandLabel", "tariffKind", "nextChangeAt", "nextPriceCtKwh"] {
        assert!(d.get(k).is_none(), "{k}");
    }
    // Gegenprobe mit Bändern: Felder da.
    assert!(describe("2027-01-15T01:00:00Z").get("tariffKind").is_some());
}

#[tokio::test]
async fn port_tarifmodell_liefert_felder() {
    let dir = std::env::temp_dir().join(format!("dvhub-zv-beschr-{}", std::process::id()));
    let c = Ctx::for_tests(
        dvhub_core::empty_config(dir.join("config.json")),
        Arc::new(FakeClock::new(ms("2027-01-15T10:00:00Z"))),
        Paths::for_tests(dir),
    );
    let net = Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("unerwartet {}", r.url)))));
    let rt = Arc::new(PricesRuntime::new(&c, net, None));
    install_ports(&c, &rt);
    let tm = c.ports.tariff_model.get();
    let d = tm.describe_user_import_tariff_for_slot("2027-01-15T17:30:00Z", &heat_pricing());
    // Port = Historie je Viertelstunde: Zone ja, aber ohne den 8-Tage-Blick nach vorn (wird dort nicht gezeigt und
    // kostete je Slot bis zu Hunderte Schritte).
    assert_eq!(json!([d["bandId"], d["bandLabel"], d["tariffKind"], d["module3Active"]]), json!(["h1", "Hoch", "tou", false]));
    assert!(d.get("nextChangeAt").is_none() && d.get("nextPriceCtKwh").is_none(), "{d}");
}

#[tokio::test]
async fn port_preisquelle_rechnet_band_zur_angefragten_zeit() {
    let dir = std::env::temp_dir().join(format!("dvhub-zv-quelle-{}", std::process::id()));
    let c = Ctx::for_tests(
        dvhub_core::empty_config(dir.join("config.json")),
        Arc::new(FakeClock::new(ms("2027-01-15T17:05:00Z"))),
        Paths::for_tests(dir),
    );
    let net = Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("unerwartet {}", r.url)))));
    let mut rt = PricesRuntime::new(&c, net, None);
    let cfg = json!({ "userEnergyPricing": heat_pricing() });
    rt.get_cfg = Arc::new(move || cfg.clone());
    let rt = Arc::new(rt);
    rt.epex.set_state(json!({ "data": [{ "ts": ms("2027-01-15T16:45:00Z"), "ct_kwh": 8.0 }] }));
    install_ports(&c, &rt);
    // Letzte Marktzeile 17:45 lokal (Standard), gefragt 18:05 lokal (Hoch).
    let p = c.ports.prices.get().slot_price(ms("2027-01-15T17:05:00Z")).unwrap();
    assert_eq!(p.import_ct_kwh, Some(37.91));
}

#[test]
fn status_ueberbrueckt_mitternacht_in_dynamischen_zeitraum() {
    let mut p = heat_pricing();
    p["periods"][1]["costs"] = json!({ "pvCtKwh": 5 });
    let cfg = json!({ "userEnergyPricing": p });
    let rows = json!([{ "ts": "2027-12-31T22:45:00Z", "ct_kwh": 8.0 }]);
    let cur = json!("2027-12-31T22:45:00Z");
    // Jetzt 01.01.2028 00:05 lokal: dynamischer Zeitraum, Marktpreis 8 ct aus dem überbrückten Slot.
    let s = uep::user_energy_pricing_summary(&ProviderStore::new(), &cfg, Some(&rows), Some(&cur), ms("2027-12-31T23:05:00Z"), TZ);
    let c = &s["current"];
    // (8 + 1 + 10 + 2) · 1,19 = 24,99
    assert_eq!(json!([c["tariffKind"], c["importPriceCtKwh"], c["bandId"], s["mode"]]), json!(["dynamic", 24.99, null, "dynamic"]));
    // Margen aus den Kosten des neuen Zeitraums (PV 5 ct): 8 − 5 = 3; Slot-Zeit bleibt die des Marktslots.
    assert_eq!(json!([c["ts"], c["pvMarginCtKwh"], c["bestSource"], s["costs"]["pvCtKwh"]]), json!(["2027-12-31T22:45:00Z", 3, "pv", 5]));
}

#[test]
fn preisausblick_traegt_zone() {
    let cp = CompiledPricing::new(&heat_pricing());
    let hours = vec![DisplayHour { ts: ms("2027-01-15T04:00:00Z") as f64, p50: 9.0, p10: None, p90: None, lead_days: None }];
    let slots = import_price_outlook_slots(&ProviderStore::new(), &hours, &cp, TZ, 0.0);
    let zones: Vec<Value> = slots.iter().map(|s| json!([s["bandId"], s["bandLabel"]])).collect();
    // 05:00–06:00 lokal: Niedrig bis 06:00.
    assert_eq!(zones, vec![json!(["n1", "Niedrig"]); 4]);
    let hours = vec![DisplayHour { ts: ms("2027-01-15T05:00:00Z") as f64, p50: 9.0, p10: None, p90: None, lead_days: None }];
    let slots = import_price_outlook_slots(&ProviderStore::new(), &hours, &cp, TZ, 0.0);
    assert_eq!(slots[0]["bandId"], Value::Null);
    assert!(slots[0].get("bandId").is_some());
}

#[test]
fn status_current_traegt_zone_und_wechsel() {
    let cfg = json!({ "userEnergyPricing": heat_pricing() });
    let rows = json!([{ "ts": "2027-01-15T17:00:00Z", "ct_kwh": 8.0 }]);
    let cur = json!("2027-01-15T17:00:00Z");
    let s = uep::user_energy_pricing_summary(&ProviderStore::new(), &cfg, Some(&rows), Some(&cur), ms("2027-01-15T17:05:00Z"), TZ);
    let c = &s["current"];
    assert_eq!(
        json!([c["importPriceCtKwh"], c["bandId"], c["bandLabel"], c["tariffKind"], c["nextChangeAt"], c["nextPriceCtKwh"]]),
        json!([37.91, "h1", "Hoch", "tou", "2027-01-15T20:00:00.000Z", 32.92])
    );
}

#[test]
fn status_current_beschreibt_die_jetzige_zeit_auch_bei_altem_marktslot() {
    // Lücke im Day-Ahead: epex_now_next überbrückt mit dem 16:45-Slot (lokal 17:45), jetzt ist 18:05 lokal (Hoch).
    let cfg = json!({ "userEnergyPricing": heat_pricing() });
    let rows = json!([{ "ts": "2027-01-15T16:45:00Z", "ct_kwh": 8.0 }]);
    let cur = json!("2027-01-15T16:45:00Z");
    let s = uep::user_energy_pricing_summary(&ProviderStore::new(), &cfg, Some(&rows), Some(&cur), ms("2027-01-15T17:05:00Z"), TZ);
    let c = &s["current"];
    assert_eq!(
        json!([c["bandId"], c["tariffKind"], c["nextChangeAt"], c["nextPriceCtKwh"]]),
        json!(["h1", "tou", "2027-01-15T20:00:00.000Z", 32.92])
    );
    // Preis und Spanne passen zur Zone von jetzt (Marktpreis des überbrückten Slots bleibt die Grundlage).
    assert_eq!(json!([c["ts"], c["importPriceCtKwh"], c["spreadToImportCtKwh"]]), json!(["2027-01-15T16:45:00Z", 37.91, -29.91]));
    // Die Liste der Slots bleibt je Slot gerechnet.
    assert_eq!(s["slots"][0]["importPriceCtKwh"], json!(32.92));
}

#[test]
fn status_modul3_fenster_unterdrueckt_band_auch_in_kurzschreibweise() {
    // Fenster „2:00“ (einstellige Stunde) gilt im Status-Preisvergleich (user-energy-pricing.js-Regeln): dann kein Band.
    let mut p = heat_pricing();
    p["periods"][0]["usesParagraph14aModule3"] = json!(true);
    p["periods"][0]["module3Windows"] = json!({ "window1": { "enabled": true, "start": "2:00", "end": "3:00", "priceCtKwh": 5 } });
    let cfg = json!({ "userEnergyPricing": p });
    let rows = json!([{ "ts": "2027-01-15T01:15:00Z", "ct_kwh": 8.0 }]);
    let cur = json!("2027-01-15T01:15:00Z");
    let s = uep::user_energy_pricing_summary(&ProviderStore::new(), &cfg, Some(&rows), Some(&cur), ms("2027-01-15T01:20:00Z"), TZ);
    let c = &s["current"];
    assert_eq!(json!([c["importPriceCtKwh"], c["bandId"], c["bandLabel"], c["tariffKind"]]), json!([5, null, null, "tou"]));
    // Nächster Wechsel nach denselben Regeln: Fensterende 03:00 lokal, dann wieder Niedrig.
    assert_eq!(json!([c["nextChangeAt"], c["nextPriceCtKwh"]]), json!(["2027-01-15T02:00:00.000Z", 25.91]));
}

#[test]
fn ablaufwarnung_nennt_zeitvariablen_standard_tarif() {
    use dvhub_prices::pricing_period_warning::pricing_period_end_warning;
    let p = json!({
        "mode": "fixed", "fixedGrossImportCtKwh": 30,
        "timeBands": [{ "id": "go", "label": "Go", "start": "00:00", "end": "05:00", "priceCtKwh": 22 }],
        "periods": [{ "id": "p", "label": "Alt", "startDate": "2027-01-01", "endDate": "2027-01-20", "mode": "fixed", "fixedGrossImportCtKwh": 31 }]
    });
    let w = pricing_period_end_warning(&p, ms("2027-01-15T10:00:00Z"), Some(TZ), None).unwrap();
    assert!(w.contains("zeitvariabel"), "{w}");
    // Ohne Bänder unverändert.
    let mut ohne = p.clone();
    ohne.as_object_mut().unwrap().remove("timeBands");
    let w = pricing_period_end_warning(&ohne, ms("2027-01-15T10:00:00Z"), Some(TZ), None).unwrap();
    assert!(w.contains("fest 30 ct/kWh") && !w.contains("zeitvariabel"), "{w}");
}

#[test]
fn status_zone_nach_status_regeln_bei_fenster_mit_leerraum() {
    // Fenster „ 02:00 “ (mit Leerraum) zählt im Status-Preisvergleich nicht (user-energy-pricing.js-Regeln): dort gilt
    // das Band, also muss auch die Zone dabei stehen.
    let mut p = heat_pricing();
    p["periods"][0]["usesParagraph14aModule3"] = json!(true);
    p["periods"][0]["module3Windows"] = json!({ "window1": { "enabled": true, "start": " 02:00 ", "end": "03:00", "priceCtKwh": 5 } });
    let cfg = json!({ "userEnergyPricing": p });
    let rows = json!([{ "ts": "2027-01-15T01:15:00Z", "ct_kwh": 8.0 }]);
    let cur = json!("2027-01-15T01:15:00Z");
    let s = uep::user_energy_pricing_summary(&ProviderStore::new(), &cfg, Some(&rows), Some(&cur), ms("2027-01-15T01:20:00Z"), TZ);
    let c = &s["current"];
    assert_eq!(json!([c["importPriceCtKwh"], c["bandId"], c["bandLabel"]]), json!([25.91, "n1", "Niedrig"]));
}

/// Codex dev/1.1 (P2): Ohne Marktslot (EPEX aus, nicht erreichbar, Lücke über 1 h) bestimmt ein fester Zonen-Tarif
/// Preis, Zone und nächsten Wechsel trotzdem; marktabhängige Werte bleiben leer.
#[test]
fn status_current_zone_ohne_marktslot() {
    let cfg = json!({ "userEnergyPricing": heat_pricing() });
    let now = ms("2027-01-15T17:05:00Z");
    for (rows, cur) in [(None, None), (Some(json!([])), None), (Some(json!([{ "ts": "2027-01-15T14:00:00Z", "ct_kwh": 8.0 }])), None)] {
        let s = uep::user_energy_pricing_summary(&ProviderStore::new(), &cfg, rows.as_ref(), cur, now, TZ);
        let c = &s["current"];
        assert_eq!(
            json!([c["importPriceCtKwh"], c["bandId"], c["bandLabel"], c["tariffKind"], c["nextChangeAt"], c["nextPriceCtKwh"]]),
            json!([37.91, "h1", "Hoch", "tou", "2027-01-15T20:00:00.000Z", 32.92]),
            "{s}"
        );
        assert_eq!(
            json!([c["exportPriceCtKwh"], c["spreadToImportCtKwh"], c["bestSource"], c["bestMarginCtKwh"]]),
            json!([null, null, null, null]),
            "{c}"
        );
    }
    // Dynamischer Zeitraum ohne Marktslot: kein Preis bestimmbar, `current` bleibt leer.
    let s = uep::user_energy_pricing_summary(&ProviderStore::new(), &cfg, None, None, ms("2028-02-01T10:00:00Z"), TZ);
    assert_eq!(s["current"], Value::Null);
    // Ohne Bänder wie Node: ohne Marktslot kein `current`.
    let ohne = json!({ "userEnergyPricing": { "mode": "fixed", "fixedGrossImportCtKwh": 30 } });
    let s = uep::user_energy_pricing_summary(&ProviderStore::new(), &ohne, None, None, now, TZ);
    assert_eq!(s["current"], Value::Null);
}

/// Codex dev/1.1 (P2): Abgelaufener Zeitzonen-Zeitraum mit wiederholter Kennung – die Grundgebühr des Vergleichs kommt
/// aus demselben Zeitraum wie der Vergleichspreis (Kennung und `startDate`), nicht aus dem ersten mit dieser Kennung.
#[test]
fn vergleichs_grundgebuehr_abgelaufener_zeitzonen_zeitraum_mit_doppelter_kennung() {
    let bands = json!([{ "id": "n", "label": "Niedrig", "start": "02:00", "end": "06:00", "priceCtKwh": 25.0 }]);
    let p = json!({
        "mode": "fixed", "fixedGrossImportCtKwh": 30,
        "periods": [
            { "id": "heat", "startDate": "2027-01-01", "endDate": "2027-06-30", "mode": "fixed",
              "fixedGrossImportCtKwh": 31, "baseFeeEurMonth": 10, "timeBands": bands },
            { "id": "heat", "startDate": "2027-07-01", "endDate": "2027-12-31", "mode": "fixed",
              "fixedGrossImportCtKwh": 33, "baseFeeEurMonth": 15, "timeBands": bands },
            { "id": "dyn", "startDate": "2028-01-01", "endDate": "2028-12-31", "mode": "dynamic",
              "dynamicComponents": { "energyMarkupCtKwh": 1, "gridChargesCtKwh": 10, "leviesAndFeesCtKwh": 2, "vatPct": 19 } }
        ]
    });
    let day = json!("2028-02-01");
    let cmp = uep::resolve_comparison_fixed_price_for_date(Some(&day), &p);
    assert_eq!(json!([cmp["ctKwh"], cmp["periodId"], cmp["startDate"]]), json!([33, "heat", "2027-07-01"]), "{cmp}");
    let fee = uep::resolve_comparison_base_fee_for_date(Some(&day), &p);
    assert_eq!(fee, json!({ "eurMonth": 15, "source": "period" }));
}

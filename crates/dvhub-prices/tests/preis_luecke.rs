//! Aktueller Preis (16.12.2026): eine Zeile gilt bis zum nächsten Beginn, höchstens 1 h ab ihrem Beginn. Kurze Lücken
//! überbrückt der letzte Wert (Befund V-PREIS1); ein Preis aus einem älteren Zeitraum ist unbekannt (Christin
//! 29.11.: ohne Preis kein Schutz).
use dvhub_prices::epex_fetch::epex_now_next;
use serde_json::{Value, json};

const T0: i64 = 1_797_300_000_000; // Viertelstundengrenze
const Q: i64 = 900_000;

fn row(ts: i64, ct: f64) -> Value {
    json!({"ts": ts, "day": "2026-12-16", "eur_mwh": ct * 10.0, "ct_kwh": ct})
}
fn rec(rows: Vec<Value>) -> Value {
    json!({"ok": true, "date": "2026-12-16", "nextDate": "2026-12-17", "data": rows})
}

#[test]
fn zeile_deckt_jetzt_ab() {
    let r = rec(vec![row(T0, 1.0), row(T0 + Q, -2.0), row(T0 + 2 * Q, 3.0)]);
    assert_eq!(epex_now_next(&r, T0 + Q + 5)["current"]["ct_kwh"], json!(-2.0));
    assert_eq!(epex_now_next(&r, T0 + Q + 5)["next"]["ct_kwh"], json!(3.0));
    // letzte Zeile deckt noch ihre eigene Viertelstunde ab
    assert_eq!(epex_now_next(&r, T0 + 3 * Q - 1)["current"]["ct_kwh"], json!(3.0));
}

#[test]
fn nach_der_letzten_zeile_ist_der_preis_unbekannt() {
    let r = rec(vec![row(T0, 1.0), row(T0 + Q, -2.0)]);
    assert_eq!(epex_now_next(&r, T0 + 2 * Q)["current"]["ct_kwh"], json!(-2.0), "kurz nach dem Ende gilt der Wert noch");
    assert_eq!(epex_now_next(&r, T0 + 5 * Q)["current"], Value::Null, "1 h nach Beginn der letzten Zeile");
    assert_eq!(epex_now_next(&r, T0 + 30 * Q)["current"], Value::Null, "Preis von gestern");
}

#[test]
fn luecke_in_den_daten_ist_unbekannt() {
    // Zeilen bis T0+Q, dann erst wieder 3 h später: dazwischen kein Preis
    let r = rec(vec![row(T0, 1.0), row(T0 + Q, -2.0), row(T0 + 13 * Q, 4.0)]);
    assert_eq!(epex_now_next(&r, T0 + 5 * Q)["current"], Value::Null);
    assert_eq!(epex_now_next(&r, T0 + 5 * Q)["next"]["ct_kwh"], json!(4.0));
}

#[test]
fn vor_der_ersten_zeile_ist_der_preis_unbekannt() {
    let r = rec(vec![row(T0, 1.0), row(T0 + Q, -2.0)]);
    assert_eq!(epex_now_next(&r, T0 - 1)["current"], Value::Null);
    assert_eq!(epex_now_next(&r, T0 - 1)["next"]["ct_kwh"], json!(1.0));
}

#[test]
fn stundenpreise_decken_die_stunde_ab() {
    let h = 4 * Q;
    let r = rec(vec![row(T0, 1.0), row(T0 + h, -2.0)]);
    assert_eq!(epex_now_next(&r, T0 + h + 3 * Q)["current"]["ct_kwh"], json!(-2.0));
    assert_eq!(epex_now_next(&r, T0 + 2 * h)["current"], Value::Null);
}

#[test]
fn nach_fehlgeschlagenem_abruf_gelten_die_bekannten_preise() {
    // Internet weg: `ok` ist false, die Zeilen von heute liegen weiter vor.
    let mut r = rec(vec![row(T0, 1.0), row(T0 + Q, -2.0), row(T0 + 2 * Q, 3.0)]);
    r["ok"] = json!(false);
    assert_eq!(epex_now_next(&r, T0 + Q + 5)["current"]["ct_kwh"], json!(-2.0));
    assert_eq!(epex_now_next(&r, T0 + 30 * Q)["current"], Value::Null, "Preis von gestern bleibt unbekannt");
    r["data"] = json!([]);
    assert_eq!(epex_now_next(&r, T0 + Q + 5), Value::Null);
}

#[test]
fn nach_mitternacht_ohne_abruf_ist_der_folgetag_heute() {
    let mut r = rec(vec![
        row(T0, 9.0),
        json!({"ts": T0 + Q, "day": "2026-12-17", "eur_mwh": -20.0, "ct_kwh": -2.0}),
        json!({"ts": T0 + 2 * Q, "day": "2026-12-17", "eur_mwh": 30.0, "ct_kwh": 3.0}),
    ]);
    r["ok"] = json!(false);
    let vor = epex_now_next(&r, T0 + 5);
    assert_eq!((&vor["today"], &vor["todayMax"], &vor["tomorrowMin"]), (&json!("2026-12-16"), &json!(90), &json!(-20)));
    let nach = epex_now_next(&r, T0 + Q + 5);
    assert_eq!((&nach["today"], &nach["todayMin"], &nach["todayMax"]), (&json!("2026-12-17"), &json!(-20), &json!(30)));
    assert_eq!((&nach["tomorrow"], &nach["tomorrowMin"], &nach["tomorrowNegative"]), (&Value::Null, &Value::Null, &json!(false)));
}

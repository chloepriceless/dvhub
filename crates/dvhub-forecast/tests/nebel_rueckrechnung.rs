//! Rechnet `fog_mode` dasselbe wie die Rückrechnung, aus der die Regel stammt? Die Prüfdatei entsteht außerhalb des Repos aus echten
//! Tagen einer Anlage und bleibt privat; ihr Pfad kommt aus `DVHUB_NEBEL_PRUEF`. Der Test ist deshalb ausgelassen
//! („ignored“) und läuft nur von Hand: `DVHUB_NEBEL_PRUEF=… cargo test -p dvhub-forecast --test nebel_rueckrechnung -- --ignored`.
//! Die Meldungen nennen weder Ort noch Sonnenhöhe.
#![allow(clippy::unwrap_used, clippy::expect_used)] // Testfälle

use dvhub_forecast::fog_mode as fm;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap()
}
fn list(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap()
}
/// `[[Beginn der Viertelstunde in ms, W], …]`
fn power(v: &Value) -> BTreeMap<i64, f64> {
    list(v).iter().map(|p| (p[0].as_i64().unwrap(), num(&p[1]))).collect()
}

#[test]
#[ignore = "braucht die private Prüfdatei (DVHUB_NEBEL_PRUEF)"]
fn faktoren_wie_in_der_rueckrechnung() {
    let path = std::env::var("DVHUB_NEBEL_PRUEF").expect("DVHUB_NEBEL_PRUEF ist nicht gesetzt: nichts geprüft");
    let file: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let (zone, lat) = (file["zone"].as_str().unwrap(), num(&file["breite"]));
    let mut wrong: Vec<String> = Vec::new();
    let (mut fog_days, mut slots, mut changes) = (0, 0, 0);
    for d in list(&file["tage"]) {
        let day = d["tag"].as_str().unwrap();
        let mut same = |what: &str, a: Option<f64>, b: Option<f64>| match (a, b) {
            (None, None) => {}
            (Some(a), Some(b)) if (a - b).abs() < 1e-9 => {}
            (Some(a), Some(b)) => wrong.push(format!("{day} {what}: {:.1e} daneben", (a - b).abs())),
            _ => wrong.push(format!("{day} {what}: nur auf einer Seite")),
        };
        let codes: BTreeMap<i64, i64> = list(&d["codes"]).iter().map(|c| (c[0].as_i64().unwrap(), c[1].as_i64().unwrap())).collect();
        let hours = fm::count_fog_hours(&codes, zone).get(day).copied().unwrap_or_default();
        same("Nebelstunden", Some(f64::from(hours.fog)), d["stunden"].as_f64());
        let fog = hours.known >= fm::MIN_KNOWN_HOURS && hours.fog >= fm::MIN_FOG_HOURS;
        same("Nebeltag", Some(f64::from(u8::from(fog))), Some(f64::from(u8::from(d["nebel"] == Value::Bool(true)))));
        let height = fm::noon_height_deg(lat, day).unwrap();
        same("Sonnenstand", Some(height), d["hoehe"].as_f64());
        let mut factor = 1.0;
        if fog {
            fog_days += 1;
            let start = fm::start_value(height);
            same("Startwert", Some(start), d["start"].as_f64());
            // Alle früheren Nebeltage: welche davon zählen, entscheidet `learned_factor`.
            let mut learned = Vec::new();
            for p in list(&d["frueher"]) {
                let q = fm::quotient(num(&p["ist"]), num(&p["roh"])).unwrap();
                same("gemessen / Prognose", Some(q), p["q"].as_f64());
                learned.push(fm::Learned { day: p["tag"].as_str().unwrap().into(), q });
            }
            factor = fm::learned_factor(start, day, &learned);

            let run = &d["verlauf"];
            let (raw, actual) = (power(&run["roh"]), power(&run["gemessen"]));
            let skip: HashSet<i64> = list(&run["ohne"]).iter().map(|t| t.as_i64().unwrap()).collect();
            let mut current = factor;
            for s in list(&run["schritte"]) {
                let now = s[0].as_i64().unwrap();
                let ratio = fm::recent_ratio(&raw, &actual, &skip, now, num(&run["spitze"]));
                same("Verhältnis am laufenden Tag", ratio, s[1].as_f64());
                let next = fm::effective_factor(factor, current, ratio);
                changes += i32::from((next - current).abs() > 1e-9);
                current = next;
                let at = dvhub_forecast::js::iso(now);
                same(&format!("Rücknahme um {}", &at[11..16]), Some(current), s[2].as_f64());
                slots += 1;
            }
        }
        same("Faktor", Some(factor), d["faktor"].as_f64());
        same("gesenkte Tagessumme", Some(num(&d["roh"]) * factor), d["neu"].as_f64());
    }
    let all = list(&file["tage"]).len();
    eprintln!("PRUEF-NEBEL: {all} Tage verglichen, davon {fog_days} Nebeltage mit {slots} Viertelstunden und {changes} Wechseln");
    assert!(wrong.is_empty(), "{} Abweichungen:\n{}", wrong.len(), wrong.join("\n"));
    assert!(fog_days > 0 && slots > 0, "Prüfdatei ohne Nebeltage");
}

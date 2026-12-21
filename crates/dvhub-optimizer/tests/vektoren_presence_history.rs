//! Orakel-Vektoren des Anwesenheitsanbieters `PresenceHistory` (Python OHMRAKEL fab6332f, `prediction/presence.py`,
//! reine Funktion `forecast_presence`). 120 Vektoren: je einer der 61 Wärme-Aufnahmen (Anfang des Laufs, Hälfte mit angebrochener
//! erster Viertelstunde, 28 Tage Sensorverlauf eines Haushalts) und gezielte Randfälle (leere Historie, Lücken, vorläufige
//! Historie, Sensorzustände, Störfenster, Zeitumstellung in Berlin/London/Helsinki, gemeldete Abwesenheiten, manuelle
//! Korrekturen, Teilviertelstunde, Fehler der Eingabeprüfung). Erzeugt mit `tools/ohm-orakel/run_presence.sh`.
//!
//! Die Schnittstelle legt dieser Test fest (`dvhub_optimizer::ohm_engine::presence`, noch nicht vorhanden):
//! `forecast_presence(&Input) -> Result<Vec<Estimate>, String>`, Fehlertext wie Pythons `ValueError`.
//! Verglichen wird: alles Diskrete (Quelle, Stützpunkttage, vorläufig, Komfort nötig, Zeitpunkt) genau; Wahrscheinlichkeiten
//! auf 1e-9 absolut (Python rechnet die Markov-Raten mit BLAS/LAPACK, die Summationsreihenfolge ist nicht übertragbar).
#![allow(clippy::unwrap_used)]

use std::io::Read;
use std::path::PathBuf;

use dvhub_optimizer::ohm_engine::presence::{Absence, Correction, Estimate, Input, Sample, Settings, forecast_presence};
use flate2::read::GzDecoder;
use serde_json::Value;

const TOLERANZ: f64 = 1e-9;

fn float(v: &Value) -> Option<f64> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.parse().unwrap()),
        Value::Number(n) => n.as_f64(),
        _ => panic!("keine Zahl: {v}"),
    }
}

fn settings(v: &Value) -> Settings {
    let i = |k: &str| v[k].as_i64().unwrap();
    Settings {
        history_days: i("history_days"),
        minimum_support_days: i("minimum_support_days"),
        allow_provisional_setback: v["allow_provisional_setback"].as_bool().unwrap(),
        sample_max_age_seconds: i("sample_max_age_seconds"),
        occupancy_hold_seconds: i("occupancy_hold_seconds"),
        absence_delay_seconds: i("absence_delay_seconds"),
        local_correction_seconds: i("local_correction_seconds"),
        recency_half_life_days: float(&v["recency_half_life_days"]).unwrap(),
        minimum_bucket_coverage: float(&v["minimum_bucket_coverage"]).unwrap(),
        absence_probability_threshold: float(&v["absence_probability_threshold"]).unwrap(),
        absence_return_hold_minutes: i("absence_return_hold_minutes"),
        absences: Vec::new(),
    }
}

/// Messwerte: `[t, wert]` oder `[t, wert, status]`; Wert 0/1 als Ganzzahl, sonst als Text.
fn samples(v: &Value, key: &str) -> Vec<Sample> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| Sample {
            time_s: s[0].as_i64().unwrap(),
            key: key.to_string(),
            value: float(&s[1]),
            status: s.get(2).and_then(Value::as_str).unwrap_or("measured").to_string(),
        })
        .collect()
}

fn input_of(inp: &Value) -> Input {
    let key = inp["measurement_key"].as_str().unwrap();
    let mut all = samples(&inp["samples"], key);
    all.extend(inp["other_key_samples"].as_array().unwrap().iter().map(|s| Sample {
        time_s: s[0].as_i64().unwrap(),
        key: "other".into(),
        value: float(&s[1]),
        status: "measured".into(),
    }));
    let pair = |a: &Value| (a[0].as_i64().unwrap(), a[1].as_i64());
    Input {
        samples: all,
        measurement_key: key.to_string(),
        now_s: inp["now"].as_i64().unwrap(),
        starts_s: inp["starts"].as_array().unwrap().iter().map(|s| s.as_i64().unwrap()).collect(),
        timezone_name: inp["timezone"].as_str().unwrap().to_string(),
        settings: settings(&inp["settings"]),
        correction: inp["correction"].as_object().map(|c| Correction {
            kind: c["kind"].as_str().unwrap().to_string(),
            issued_at_s: c["issued"].as_i64().unwrap(),
            valid_until_s: c["until"].as_i64().unwrap(),
        }),
        // Von `PresenceAbsence.resolve` aufgelöst (Unix-Sekunden); `None` = die Abwesenheiten der Einstellungen.
        absences: inp["absences"].as_array().map(|l| l.iter().map(|a| Absence { start_s: pair(a).0, end_s: pair(a).1 }).collect()),
        ignore_windows: inp["ignore_windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (w[0].as_str().unwrap().to_string(), w[1].as_str().unwrap().to_string()))
            .collect(),
        first_interval_end_s: inp["first_interval_end"].as_i64(),
    }
}

fn vergleiche(name: &str, want: &Value, got: &Estimate, i: usize, fehler: &mut Vec<String>) {
    let mut f = |what: &str, a: String, b: String| fehler.push(format!("{name} [{i}] {what}: python={a} rust={b}"));
    if want["start"].as_i64().unwrap() != got.start_s {
        f("start", want["start"].to_string(), got.start_s.to_string());
    }
    for (what, w, g) in [
        ("probability", float(&want["probability"]), got.probability),
        ("historical_probability", float(&want["historical_probability"]), got.historical_probability),
        ("probability_upper", float(&want["probability_upper"]), got.probability_upper),
    ] {
        let same = match (w, g) {
            (None, None) => true,
            (Some(a), Some(b)) => (a - b).abs() <= TOLERANZ,
            _ => false,
        };
        if !same {
            f(what, format!("{w:?}"), format!("{g:?}"));
        }
    }
    if want["support_days"].as_i64().unwrap() != got.support_days {
        f("support_days", want["support_days"].to_string(), got.support_days.to_string());
    }
    if want["history_is_provisional"].as_bool().unwrap() != got.history_is_provisional {
        f("history_is_provisional", want["history_is_provisional"].to_string(), got.history_is_provisional.to_string());
    }
    if want["require_comfort"].as_bool().unwrap() != got.require_comfort {
        f("require_comfort", want["require_comfort"].to_string(), got.require_comfort.to_string());
    }
    if want["source"].as_str().unwrap() != got.source {
        f("source", want["source"].to_string(), got.source.clone());
    }
}

#[test]
fn presence_history_gleich_python() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-presence/vektoren.json.gz");
    let mut text = String::new();
    GzDecoder::new(std::fs::File::open(&path).unwrap()).read_to_string(&mut text).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap();
    let vectors = doc["vectors"].as_array().unwrap();
    assert!(vectors.len() >= 120, "{} Vektoren", vectors.len());
    let (mut gleich, mut abweichend) = (0usize, 0usize);
    let mut fehler: Vec<String> = Vec::new();
    for v in vectors {
        let name = v["name"].as_str().unwrap();
        let before = fehler.len();
        let got = forecast_presence(&input_of(&v["input"]));
        match (&v["expect"]["error"], got) {
            (Value::String(want), Err(e)) => {
                if *want != e {
                    fehler.push(format!("{name}: Fehlertext python={want:?} rust={e:?}"));
                }
            }
            (Value::String(want), Ok(_)) => fehler.push(format!("{name}: Python wirft {want:?}, Rust rechnet")),
            (_, Err(e)) => fehler.push(format!("{name}: Rust wirft {e:?}")),
            (_, Ok(list)) => {
                let want = v["expect"]["estimates"].as_array().unwrap();
                if want.len() != list.len() {
                    fehler.push(format!("{name}: {} Schätzungen erwartet, {} geliefert", want.len(), list.len()));
                } else {
                    want.iter().zip(&list).enumerate().for_each(|(i, (w, g))| vergleiche(name, w, g, i, &mut fehler));
                }
            }
        }
        if fehler.len() == before { gleich += 1 } else { abweichend += 1 }
    }
    for l in fehler.iter().take(30) {
        println!("DIFF {l}");
    }
    println!("OHM-PRESENCE gleich={gleich} abweichend={abweichend}");
    assert!(abweichend == 0 && gleich == vectors.len(), "OHM-PRESENCE: gleich={gleich} abweichend={abweichend}");
}

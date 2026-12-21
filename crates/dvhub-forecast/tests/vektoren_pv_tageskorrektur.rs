//! Orakel-Vektoren der PV-Tageskorrektur (Node `services/forecast/pv-intraday-correction.js`, DVhub
//! `feat/pv-tageskorrektur` 0a41d504). Erzeugt mit `gen-vektoren.mjs` (Koordinator, 09.12.): 75 Szenarien
//! (Nebel, Aufklaren, Morgennebel, Schnee, Schnee+Nebel, Abregelung, Messlücken, „Halten“, normal; Tage im Winter,
//! Sommer und an beiden Zeitumstellungen; Europe/Berlin, Europe/London, Europe/Helsinki) mit 5380 Aufrufen.
//! Jeder Aufruf bekommt den Zustand, den Node an dieser Stelle bekommen hat; verglichen werden alle Slots,
//! der neue Zustand und die Diagnose (Stufe, Verhältnis, Text).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::float_cmp)] // Testfälle

use dvhub_forecast::pv_intraday_correction::{Carry, Input, Slot, State, WeatherHour, correct_pv_forecast};
use serde_json::Value;

const DATEI: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/daten/pv_intraday_correction.json");

fn num(v: &Value) -> Option<f64> {
    v.as_f64()
}

fn slots(v: &Value) -> Vec<Slot> {
    v.as_array().unwrap().iter().map(|p| Slot { start_ms: p[0].as_i64().unwrap(), power_w: num(&p[1]) }).collect()
}

fn state(v: &Value) -> Option<State> {
    if v.is_null() {
        return None;
    }
    let carry = &v["carry"];
    Some(State {
        active: v["active"].as_bool().unwrap(),
        factor: v["factor"].as_f64().unwrap(),
        day: v["day"].as_str().map(str::to_owned),
        carry: if carry.is_null() {
            None
        } else {
            Some(Carry {
                factor: carry["factor"].as_f64().unwrap(),
                since_ms: carry["sinceMs"].as_i64().unwrap(),
                day: carry["day"].as_str().unwrap().to_owned(),
            })
        },
    })
}

fn nah(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

#[test]
fn node_orakel() {
    let j: Value = serde_json::from_str(&std::fs::read_to_string(DATEI).unwrap()).unwrap();
    let mut n = 0usize;
    let mut fehler: Vec<String> = Vec::new();
    for sz in j["faelle"].as_array().unwrap() {
        let fall = sz["fall"].as_str().unwrap();
        let tz = sz["timeZone"].as_str().unwrap();
        let ac = sz["installedAcW"].as_f64().unwrap();
        let fc = slots(&sz["forecastSlots"]);
        let m_all = slots(&sz["measuredSlots"]);
        let c_all: Vec<i64> = sz["curtailedStarts"].as_array().unwrap().iter().map(|x| x.as_i64().unwrap()).collect();
        let wx: Vec<WeatherHour> = sz["weatherHours"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| WeatherHour {
                ts: w["ts"].as_i64().unwrap(),
                snowfall_cm: num(&w["snowfallCm"]),
                snow_depth_cm: num(&w["snowDepthCm"]),
                temperature_c: num(&w["temperatureC"]),
                weather_code: num(&w["weatherCode"]),
                visibility_m: num(&w["visibilityM"]),
            })
            .collect();
        for a in sz["aufrufe"].as_array().unwrap() {
            n += 1;
            let now = a["nowMs"].as_i64().unwrap();
            // Wie der Generator: gemessen und abgeregelt sind die Slots mit start <= now − 15 min.
            let measured: Vec<Slot> = m_all.iter().filter(|s| s.start_ms <= now - 900_000).cloned().collect();
            let curtailed: Vec<i64> = c_all.iter().copied().filter(|t| *t <= now - 900_000).collect();
            let st = state(&a["state"]);
            let hold = a["holdReason"].as_str();
            let out = correct_pv_forecast(&Input {
                now_ms: now,
                time_zone: tz,
                installed_ac_w: ac,
                forecast: &fc,
                measured: &measured,
                weather: &wx,
                state: st.as_ref(),
                curtailed_starts: &curtailed,
                hold_reason: hold,
            });
            let e = &a["erwartet"];
            let wo = format!("{fall} now={now}");
            // Slots: geänderte Werte wie Node, alle anderen unverändert, gleiche Länge und Reihenfolge.
            if out.slots.len() != fc.len() {
                fehler.push(format!("{wo}: {} statt {} Slots", out.slots.len(), fc.len()));
                continue;
            }
            let mut soll: Vec<Option<f64>> = fc.iter().map(|s| s.power_w).collect();
            for g in e["geaendert"].as_array().unwrap() {
                soll[g[0].as_u64().unwrap() as usize] = num(&g[1]);
            }
            for (i, (ist, s)) in out.slots.iter().zip(&soll).enumerate() {
                let gleich = match (ist.power_w, s) {
                    (Some(x), Some(y)) => nah(x, *y),
                    (None, None) => true,
                    _ => false,
                };
                if !gleich || ist.start_ms != fc[i].start_ms {
                    fehler.push(format!("{wo}: Slot {i} ist {:?}, Node {:?}", ist.power_w, s));
                    break;
                }
            }
            // Zustand.
            let es = state(&e["state"]).expect("Node liefert immer einen Zustand");
            let carry_gleich = match (&out.state.carry, &es.carry) {
                (Some(x), Some(y)) => nah(x.factor, y.factor) && x.since_ms == y.since_ms && x.day == y.day,
                (None, None) => true,
                _ => false,
            };
            if out.state.active != es.active || !nah(out.state.factor, es.factor) || out.state.day != es.day || !carry_gleich {
                fehler.push(format!("{wo}: Zustand {:?}, Node {:?}", out.state, es));
            }
            // Diagnose.
            let ratio_gleich = match (out.info.ratio, num(&e["info"]["ratio"])) {
                (Some(x), Some(y)) => nah(x, y),
                (None, None) => true,
                _ => false,
            };
            if out.info.stage != e["info"]["stage"].as_str().unwrap()
                || !ratio_gleich
                || out.info.reason != e["info"]["reason"].as_str().unwrap()
            {
                fehler.push(format!(
                    "{wo}: Info ({}, {:?}, {:?}), Node ({}, {}, {})",
                    out.info.stage, out.info.ratio, out.info.reason, e["info"]["stage"], e["info"]["ratio"], e["info"]["reason"]
                ));
            }
        }
    }
    assert_eq!(n, 5380, "Anzahl der Aufrufe in der Vektordatei");
    assert!(
        fehler.is_empty(),
        "{} von {n} Aufrufen weichen ab, die ersten:\n{}",
        fehler.len(),
        fehler.iter().take(15).cloned().collect::<Vec<_>>().join("\n")
    );
}

/// Ohne Prognose oder ohne installierte Leistung: nichts ändern, inaktiv, nie Panik.
#[test]
fn leere_und_unvollstaendige_eingaben() {
    let leer = correct_pv_forecast(&Input {
        now_ms: 1_765_281_600_000,
        time_zone: "Europe/Berlin",
        installed_ac_w: 18_000.0,
        forecast: &[],
        measured: &[],
        weather: &[],
        state: None,
        curtailed_starts: &[],
        hold_reason: None,
    });
    assert!(leer.slots.is_empty());
    assert!(!leer.state.active);
    assert_eq!(leer.state.factor, 1.0);
    assert_eq!(leer.info.stage, "none");

    let fc = vec![Slot { start_ms: 1_765_281_600_000, power_w: Some(5000.0) }];
    let ohne_ac = correct_pv_forecast(&Input {
        now_ms: 1_765_281_600_000,
        time_zone: "Europe/Berlin",
        installed_ac_w: 0.0,
        forecast: &fc,
        measured: &[],
        weather: &[],
        state: None,
        curtailed_starts: &[],
        hold_reason: None,
    });
    assert_eq!(ohne_ac.slots, fc);
    assert!(!ohne_ac.state.active);
}

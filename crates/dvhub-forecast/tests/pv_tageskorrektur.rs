//! Die PV-Tageskorrektur: nur nach unten, klingt über 2 h ab, bei Schnee bleibt sie und geht in den nächsten Tag.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_forecast::pv_intraday_correction::{Input, Output, Slot, State, WeatherHour, correct_pv_forecast};

const Q: i64 = 900_000;
const H: i64 = 3_600_000;
/// 2027-01-15 00:00:00 UTC
const DAY: i64 = 1_799_971_200_000;
const NOW: i64 = DAY + 11 * H;

/// Prognose 08:00–16:00 an zwei Tagen.
fn forecast() -> Vec<Slot> {
    [0, 24 * H].iter().flat_map(|d| (32..64).map(move |q| Slot { start_ms: DAY + d + q * Q, power_w: Some(4000.0) })).collect()
}
/// Gemessen in den Viertelstunden vor `NOW`, als Anteil der Prognose.
fn measured(ratios: &[f64]) -> Vec<Slot> {
    ratios.iter().rev().zip(1..).map(|(r, i)| Slot { start_ms: NOW - i * Q, power_w: Some(4000.0 * r) }).collect()
}
fn run(ratios: &[f64], weather: &[WeatherHour], state: Option<&State>, curtailed: &[i64], hold: Option<&str>, now: i64) -> Output {
    let (f, m) = (forecast(), measured(ratios));
    correct_pv_forecast(&Input {
        now_ms: now,
        time_zone: "UTC",
        forecast: &f,
        measured: &m,
        weather,
        state,
        curtailed_starts: curtailed,
        hold_reason: hold,
    })
}
fn at(o: &Output, t: i64) -> f64 {
    o.slots.iter().find(|s| s.start_ms == t).unwrap().power_w.unwrap()
}
fn snow() -> Vec<WeatherHour> {
    (0..48)
        .map(|h| WeatherHour {
            ts: DAY + h * H,
            snowfall_cm: Some(if h == 3 { 2.0 } else { 0.0 }),
            snow_depth_cm: Some(3.0),
            temperature_c: Some(-2.0),
            weather_code: Some(3.0),
            visibility_m: Some(20000.0),
        })
        .collect()
}

#[test]
fn halber_ertrag_kuerzt_und_klingt_ab() {
    let o = run(&[0.5; 6], &[], None, &[], None, NOW);
    assert_eq!((o.info.stage, o.state.factor), ("stage1", 0.5));
    assert!((at(&o, NOW) - 2000.0).abs() < 1.0);
    assert!((at(&o, NOW + 2 * H) - 3000.0).abs() < 1.0, "nach 2 h halb abgeklungen");
    assert_eq!(at(&o, NOW - Q), 4000.0, "Vergangenes bleibt");
    assert_eq!(at(&o, DAY + 24 * H + 44 * Q), 4000.0, "morgen ohne Schnee unverändert");
    assert_eq!(o.state.carry, None);
}

#[test]
fn nie_nach_oben_nie_unter_ein_fuenftel_erst_ab_zehn_prozent() {
    assert_eq!(run(&[1.6; 6], &[], None, &[], None, NOW).state.factor, 1.0);
    assert_eq!(run(&[0.0; 6], &[], None, &[], None, NOW).state.factor, 0.2);
    assert_eq!(run(&[0.95; 6], &[], None, &[], None, NOW).state.factor, 1.0);
}

#[test]
fn ohne_genug_werte_oder_bei_begrenzung_bleibt_der_faktor() {
    let half = run(&[0.5; 6], &[], None, &[], None, NOW).state;
    // Gerade begrenzt.
    let o = run(&[1.0; 6], &[], Some(&half), &[], Some("Akku fast voll"), NOW);
    assert_eq!((o.state.factor, o.info.stage), (0.5, "stage1"));
    // Vier der sechs Viertelstunden abgeregelt: nur zwei übrig.
    let cut: Vec<i64> = (1..=4).map(|i| NOW - i * Q).collect();
    assert_eq!(run(&[0.3; 6], &[], None, &cut, None, NOW).state.factor, 1.0);
    // Abgeregelte zählen nicht ins Mittel.
    assert_eq!(run(&[1.0, 1.0, 1.0, 0.0, 0.0, 0.0], &[], None, &cut[..3], None, NOW).state.factor, 1.0);
    // Neuer Tag: Faktor 1.
    assert_eq!(run(&[], &[], Some(&half), &[], None, NOW + 24 * H).state.factor, 1.0);
}

#[test]
fn bei_schnee_klingt_nichts_ab_und_der_naechste_tag_folgt() {
    let o = run(&[0.3; 6], &snow(), None, &[], None, NOW);
    assert!((at(&o, NOW + 4 * H) - 1200.0).abs() < 1.0);
    assert!((at(&o, DAY + 24 * H + 44 * Q) - 1200.0).abs() < 1.0);
    // Am Folgetag, noch ohne Messwerte, gilt der Übertrag.
    let next = run(&[], &snow(), Some(&o.state), &[], None, NOW + 24 * H);
    assert_eq!(next.info.stage, "carry");
    assert!((at(&next, DAY + 24 * H + 44 * Q) - 1200.0).abs() < 1.0);
    // Ohne Schnee entfällt er.
    let clear = run(&[], &[], Some(&o.state), &[], None, NOW + 24 * H);
    assert_eq!(clear.state.carry, None);
    assert_eq!(at(&clear, DAY + 24 * H + 44 * Q), 4000.0);
}

#[test]
fn preis_sperrt_nur_seinen_zeitraum_und_ein_fehlender_preis_nichts() {
    use dvhub_forecast::pv_intraday_correction::non_positive_price_quarters;
    let row = |t: i64, p: serde_json::Value| serde_json::json!({ "ts": t, "ct_kwh": p });
    // Viertelstundenpreise: nur die eine Viertelstunde.
    let q = serde_json::json!([row(DAY, 5.0.into()), row(DAY + Q, 0.0.into()), row(DAY + 2 * Q, 5.0.into())]);
    assert_eq!(non_positive_price_quarters(&q), vec![DAY + Q]);
    // Stundenpreise: vier Viertelstunden.
    let h = serde_json::json!([row(DAY, (-1.0).into()), row(DAY + H, 5.0.into())]);
    assert_eq!(non_positive_price_quarters(&h), (0..4).map(|i| DAY + i * Q).collect::<Vec<_>>());
    // Fehlender Preis.
    let n = serde_json::json!([row(DAY, serde_json::Value::Null), { "ts": DAY + Q }]);
    assert!(non_positive_price_quarters(&n).is_empty());
}

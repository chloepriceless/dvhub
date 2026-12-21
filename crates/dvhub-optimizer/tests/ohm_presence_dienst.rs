//! Anwesenheit (`PresenceHistory`) über den ECHTEN Planungsweg des Dienstes (`OhmEngine`), nicht nur die reine
//! Funktion `presence::forecast_presence`.
//!
//! Vorlage ist `PresenceHistory.forecast_zone` (Python `prediction/presence.py` Z. 624–675): die Zone holt die
//! Messwerte `binding.measurement_key` aus `now - history_days` bis `now + 1 s`, ruft `forecast_presence(...)` mit
//! Zeitzone (`general.timezone`), Einstellungen (`presence`-Konfiguration), ohne Korrektur, mit den gemeldeten
//! Konfig-Abwesenheiten (`presence.absences`, nach `zone_ids` der Zone gefiltert; leer bleibt nur der
//! REST-Abwesenheitsspeicher, den es in Rust nicht gibt), den `ignore_windows` der Zone und
//! `first_interval_end` auf; aktiv nur, wenn
//! `presence.provider == "PresenceHistory"` (Python `ThermalResolver._presence`,
//! `optimization/request/thermal.py` Z. 655–703: ohne Provider oder ohne Zone-Fläche ist die Anwesenheit `None`).
//!
//! Fünf Belege:
//! 1. Konfiguration mit Wärmequelle + Anwesenheitsfläche + `presence.provider = "PresenceHistory"` + Messwerten im
//!    Messspeicher: der Dienst rechnet (KEIN `Resolve::Unsupported`) und `task.thermal[0].presence_probability`
//!    stimmt Slot für Slot mit `forecast_presence` auf denselben Messwerten überein. Gegen den Ist-Zustand
//!    (`presence: None` in `ohm_engine/mod.rs`) ist dieser Test rot: der Dienst lehnt dann mit
//!    „Anwesenheitsprognose PresenceHistory: der Motor hat keinen Anbieter dafür“ ab.
//! 2. Ohne Provider-Daten (kein Messwert der Anwesenheitsfläche im Messspeicher): `Resolve::Unsupported` mit dem
//!    Grund wie bisher (Text nennt `PresenceHistory`).
//! 3. Ohne `provider` in der Konfiguration: Verhalten wie bisher – die Planung rechnet, aber ohne Anwesenheit
//!    (`presence_probability` bleibt `None`; Python `_presence` liefert `None`, wenn der Provider nicht gewählt ist).
//! 4. `history_days = 14` mit 10 Tagen Messwerten: die Dienst-Prognose nutzt alle 10 Tage (8-Tage-Kappe rot, s. u.).
//! 5. `PUT /v1/measurement/value` lehnt nicht-endliche Werte („nan“, „inf“) mit 422 ab.
//! 6. Konfig-Abwesenheiten (`presence.absences`, Pruefer-2-Befund M1) werden übernommen und nach `zone_ids`
//!    gefiltert (leer = alle Flächen): die Abwesenheits-Wirkung erscheint im Dienst wie in `forecast_presence`
//!    auf denselben Messwerten; eine Abwesenheit einer fremden Fläche bleibt raus.
//!
//! Keine Datenbank und keine Hardware nötig: alles läuft über die HTTP-Wege des Dienstes (`handle`) im Prozess.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use dvhub_optimizer::ohm_engine::OhmEngine;
use dvhub_optimizer::ohm_engine::presence::{Input, Sample, Settings, forecast_presence};
use dvhub_optimizer::ohm_engine::resolve::{self, Resolve};
use serde_json::{Map, Value, json};

/// Zeitzone der Vorgabe-Konfiguration (`general.timezone`).
const TZ: &str = "Europe/Berlin";
/// Lauf-Zeit: 2026-06-15T12:00:00Z (Berlin 14:00 CEST); liegt auf Viertelstunden- und Stundenrand, damit
/// Beobachtung == EMS-Start gilt und `first_interval_end` wie Python `first_quarter + 900 s` gesetzt ist.
const NOW_MS: i64 = 1_781_524_800_000;
/// Messkanal der Anwesenheitsfläche (`presence.zones.flaeche1.measurement_key`).
const PRESENCE_KEY: &str = "anwesenheit";
/// Steuer-Horizont in Stunden (`optimization.horizon_hours`, Intervall 900 s → 48 Slots = 48 Viertelstunden).
const HORIZON_H: i64 = 12;

/// Anwesenheits-Messverlauf: 3 Tage im 900-s-Raster bis (nicht bis) `now_s`; UTC-Stunde 6–20 = 1.0 (anwesend),
/// sonst 0.0. Deckt pro Viertelstunde vollständig ab und lehrt damit ein belastbares Tagesmuster.
fn presence_messwerte(now_s: i64) -> Vec<(i64, f64)> {
    let start = now_s - 3 * 86_400 + 900;
    (start..now_s)
        .step_by(900)
        .map(|t| {
            let stunde = (t / 3600).rem_euclid(24);
            (t, if (6..=20).contains(&stunde) { 1.0 } else { 0.0 })
        })
        .collect()
}

/// Thermische Messverläufe: 60-s-Werte über 2 Stunden bis `now_s` (`state_history_hours: 2`).
fn thermischer_verlauf(wert: f64) -> Vec<(i64, f64)> {
    (0..=120i64).rev().map(|m| (NOW_MS / 1000 - m * 60, wert)).collect()
}

/// Kennfeld der Test-Wärmepumpe (Luft/Wasser): COP und Maximalwärme auf einem Außentemperatur-Raster
/// (-30 … 40 °C in 5°-Schritten, Lieferung 45 °C) – jede Bewertung des Horizonsts liegt in der Stützweite.
fn kennfeld_punkte(wert: f64, feld: &str) -> Value {
    let mut out = Vec::new();
    for i in 0..=14i64 {
        let outdoor = -30.0 + 5.0 * i as f64;
        let mut m = Map::new();
        m.insert("outdoor_temperature_c".into(), json!(outdoor));
        m.insert("delivery_temperature_c".into(), json!(45.0));
        m.insert(feld.into(), json!(wert));
        out.push(Value::Object(m));
    }
    Value::Array(out)
}

fn waermepumpen_profil() -> Value {
    json!({
        "profile_id": "test-luf-wasser",
        "heat_pump_type": "air_to_water",
        "cop_points": kennfeld_punkte(4.0, "cop"),
        "thermal_max_points": kennfeld_punkte(7000.0, "thermal_power_w"),
        "provenance": {"source": "test", "quality": "user_supplied"},
    })
}

/// Die `presence`-Sektion der Konfiguration (Feldnamen wie Pythons `PresenceCommonSettings`,
/// `prediction/presence.py` Z. 114–167). `provider` = `null` schaltet den Anbieter ab.
fn presence_konfiguration(provider: Value) -> Value {
    json!({
        "provider": provider,
        "zones": {"flaeche1": {"measurement_key": PRESENCE_KEY, "ignore_windows": []}},
        "history_days": 7,
        "minimum_support_days": 2,
        "allow_provisional_setback": false,
        "sample_max_age_seconds": 1800,
        "occupancy_hold_seconds": 600,
        "absence_delay_seconds": 1800,
        "local_correction_seconds": 3600,
        "recency_half_life_days": 21.0,
        "minimum_bucket_coverage": 0.8,
        "absence_probability_threshold": 0.2,
        "absence_return_hold_minutes": 120,
    })
}

/// Dieselben Vorgaben als aufgelöste `Settings` für den direkten [`forecast_presence`]-Aufruf.
fn presence_einstellungen() -> Settings {
    Settings {
        history_days: 7,
        minimum_support_days: 2,
        allow_provisional_setback: false,
        sample_max_age_seconds: 1800,
        occupancy_hold_seconds: 600,
        absence_delay_seconds: 1800,
        local_correction_seconds: 3600,
        recency_half_life_days: 21.0,
        minimum_bucket_coverage: 0.8,
        absence_probability_threshold: 0.2,
        absence_return_hold_minutes: 120,
        absences: Vec::new(),
    }
}

/// Örtlicher Mitternacht-Ursprung des Starttags (wie `TimeGrid.origin_s` in `resolve.rs`).
fn raster_origin_s() -> f64 {
    let start = resolve::ems_start_s(NOW_MS, 900, TZ);
    let date = dvhub_optimizer::tz::local_date(start * 1000, TZ);
    dvhub_optimizer::tz::local_midnight(&date, TZ).map_or(start - start.rem_euclid(86_400), |(ms, _)| ms / 1000) as f64
}

fn messwert(engine: &OhmEngine, key: &str, t_s: i64, v: f64) {
    let iso = dvhub_optimizer::jsdate::iso(t_s * 1000);
    let r = engine.handle("PUT", &format!("/v1/measurement/value?key={key}&value={v}&datetime={iso}"), None, NOW_MS);
    assert_eq!(r.status, 200, "Messwert {key}: {:?}", r.body);
}

/// Ein Dienst wie im Betrieb gefüttert: Profil, Konfiguration, Prognosen und Messwerte nur über `handle`.
/// `provider`: Wert für `presence.provider` (`null` = Anbieter ab); `mit_anwesenheit`: Messwerte der Fläche.
fn dienst(provider: Value, mit_anwesenheit: bool) -> OhmEngine {
    let engine = OhmEngine::new(NOW_MS);
    let put = |path: &str, body: Value| {
        let r = engine.handle("PUT", path, Some(body), NOW_MS);
        assert_eq!(r.status, 200, "PUT {path}: {:?}", r.body);
    };
    put(
        "/v1/profile/inverter/generic-hybrid",
        json!({
            "dc_to_ac_efficiency": {"interpolation": "linear", "out_of_range_behavior": "clamp_to_nearest",
                                    "load_fraction": [0.0, 1.0], "efficiency": [0.95, 0.96]},
            "ac_to_dc_efficiency": {"interpolation": "linear", "out_of_range_behavior": "clamp_to_nearest",
                                    "load_fraction": [0.0, 1.0], "efficiency": [0.96, 0.95]},
        }),
    );
    put("/v1/config/optimization", json!({"interval_sec": 900, "horizon_hours": HORIZON_H}));
    put("/v1/config/thermal/measurement_max_age_seconds", json!(600));
    put(
        "/v1/config/thermal/zones",
        json!({"zimmer": {
            "zone_id": "zimmer",
            "enabled": true,
            "room_temperature_measurement_key": "living-temp",
            "outdoor_temperature_measurement_key": "outdoor-temp",
            "presence_area_id": "flaeche1",
            "model_reference": "rc2",
            "model_parameters": {"room_loss_per_hour": 3.0, "room_mass_exchange_per_hour": 1.0,
                                 "mass_capacity_ratio": 5.0, "heat_gain_kelvin_per_kwh": 30.0},
            "comfort": {"min_temperature_c": 19.0, "target_temperature_c": 21.0, "max_temperature_c": 23.0},
            "state_history_hours": 2,
            "minimum_state_history_hours": 1,
        }}),
    );
    put("/v1/config/devices/inverters", json!({"wr1": {"inverter_profile": "generic-hybrid"}}));
    put(
        "/v1/config/devices/heat_sources",
        json!({"wp1": {
            "device_id": "wp1",
            "kind": "heat_pump",
            "enabled": true,
            "max_electric_power_w": 5000.0,
            "min_electric_power_w": 0.0,
            "electric_power_measurement_key": "hp-power",
            "thermal_power_measurement_key": "hp-heat",
            "zone_ids": ["zimmer"],
            "heat_pump": {"custom_profile": waermepumpen_profil(), "delivery_temperature_c": 45.0},
        }}),
    );
    put("/v1/config/presence", presence_konfiguration(provider));
    put("/v1/config/measurement/channels/anwesenheit", json!({"quantity": "presence"}));

    // Prognosen: 260 Viertelstunden ab örtlicher Mitternacht (deckung + Rand), Wetter im Stützweitenbereich.
    let origin = raster_origin_s();
    let mut rows: BTreeMap<i64, Map<String, Value>> = BTreeMap::new();
    for i in 0..260i64 {
        let t = origin + i as f64 * 900.0;
        let wetter = 10.0 + 5.0 * (2.0 * std::f64::consts::PI * (i as f64 % 96.0) / 96.0).sin();
        let row = rows.entry((t * 1000.0) as i64).or_default();
        row.insert("pvforecast_ac_power".into(), json!(0.0));
        row.insert("loadforecast_power_w".into(), json!(500.0));
        row.insert("elecprice_marketprice_wh".into(), json!(0.05));
        row.insert("feed_in_tariff_wh".into(), json!(0.05));
        row.insert("weather_temp_air".into(), json!(wetter));
    }
    let data: Map<String, Value> = rows.into_iter().map(|(ms, row)| (dvhub_optimizer::jsdate::iso(ms), Value::Object(row))).collect();
    let r = engine.handle("PUT", "/v1/prediction/import/LoadImport?force_enable=true", Some(json!({"data": data})), NOW_MS);
    assert_eq!(r.status, 200, "Prognose-Import: {:?}", r.body);

    // Messwerte der Wärme-Messkanäle (raum, außen, Leistung, zugeführte Wärme) bis `now_s`.
    for (key, wert) in [("living-temp", 20.8), ("outdoor-temp", 5.0), ("hp-power", 800.0), ("hp-heat", 3000.0)] {
        for (t, v) in thermischer_verlauf(wert) {
            messwert(&engine, key, t, v);
        }
    }
    if mit_anwesenheit {
        for (t, v) in presence_messwerte(NOW_MS / 1000) {
            messwert(&engine, PRESENCE_KEY, t, v);
        }
    }
    engine
}

/// (1) Echter Weg mit Anbieter und Messwerten: kein `Unsupported`, und `presence_probability` stimmt Slot für
/// Slot mit `forecast_presence` auf denselben Messwerten überein (Python `forecast_zone`, presence.py Z. 624–675:
/// Messwerte des Bindungsschlüssels, Zeitzone, Einstellungen, keine Korrektur/Abwesenheiten, Zonen-Störfenster,
/// `first_interval_end`).
#[test]
fn anwesenheit_ueber_den_dienst_gleich_forecast_presence() {
    let now_s = NOW_MS / 1000;
    let engine = dienst(json!("PresenceHistory"), true);
    let task = engine
        .task(&Map::new(), NOW_MS)
        // (rot im Ist-Zustand: ohne Verkabelung ist der Lauf Unsupported)
        .unwrap_or_else(|e| panic!("Der echte Weg muss mit presence.provider=PresenceHistory rechnen: {e:?}"));
    assert_eq!(task.thermal.len(), 1, "ein Wärmegerät der Quelle wp1");
    let device = &task.thermal[0];
    let geraten = device.presence_probability.as_ref().expect("presence_probability ohne Anbieter-Prognose");

    // Die erwarteten Schätzungen: dieselben Messwerte, derselbe Raster, dieselben Einstellungen.
    let start_s = resolve::ems_start_s(NOW_MS, 900, TZ);
    let first_quarter = now_s / 900 * 900;
    let start_index = (first_quarter - start_s).div_euclid(900).max(0);
    let total = HORIZON_H * 4; // control * (interval/900), wie `thermal.rs::_presence`
    let mut starts: Vec<i64> = (start_index..total).map(|i| start_s + i * 900).collect();
    if let Some(first) = starts.first_mut() {
        *first = now_s; // `starts[0] = grid.observation` (Python `_presence`).
    }
    let schaetzungen = forecast_presence(&Input {
        samples: presence_messwerte(now_s)
            .into_iter()
            .map(|(t, v)| Sample { time_s: t, key: PRESENCE_KEY.into(), value: Some(v), status: "measured".into() })
            .collect(),
        measurement_key: PRESENCE_KEY.into(),
        now_s,
        starts_s: starts,
        timezone_name: TZ.into(),
        settings: presence_einstellungen(),
        correction: None,
        absences: None,
        ignore_windows: Vec::new(),
        first_interval_end_s: Some(first_quarter + 900),
    })
    .expect("forecast_presence");
    assert_eq!(schaetzungen.len(), total as usize);

    // Slotweiser Vergleich: Intervall 900 s → ein Viertelstunde je Slot (Intervall 600 s/900 s = 1, s. `slot_presence`).
    assert_eq!(geraten.len(), total as usize);
    let mut geschrieben = 0usize;
    for (i, p) in geraten.iter().enumerate() {
        let want = schaetzungen[(start_index + i as i64) as usize].probability;
        match (p, want) {
            (Some(a), Some(b)) => {
                assert!((a - b).abs() <= 1e-12, "Slot {i}: Dienst {a}, forecast_presence {b}");
                geschrieben += 1;
            }
            (None, None) => {}
            (a, b) => panic!("Slot {i}: Dienst {a:?}, forecast_presence {b:?}"),
        }
    }
    assert!(geschrieben > 0, "keine Wahrscheinlichkeit: der Vergleich wäre leer");
    // Gegenprobe: die wirksame Gewichtung ist ebenfalls gefüllt (nur mit Anwesenheitsprognose).
    assert!(device.presence_comfort_weight.is_some());
}

/// (2) Ohne Provider-Daten im Messspeicher: der Dienst bleibt ehrlich und lehnt mit `Resolve::Unsupported` ab –
/// mit dem Grund wie bisher (Text nennt `PresenceHistory`; kein stiller Ersatz).
#[test]
fn ohne_anwesenheits_messwerte_bleibt_unterstuetzt() {
    let engine = dienst(json!("PresenceHistory"), false);
    match engine.task(&Map::new(), NOW_MS) {
        Err(Resolve::Unsupported(why)) => {
            assert!(why.contains("PresenceHistory"), "Grund wie bisher erwartet, bekam: {why}");
        }
        Err(Resolve::Invalid(why)) => panic!("Invalid statt Unsupported: {why}"),
        Ok(_) => panic!("Der Dienst hätte mit „nicht unterstützt“ ablehnen müssen"),
    }
}

/// (3) Ohne `provider` in der Konfiguration: Verhalten wie bisher – die Planung rechnet, aber ohne
/// Anwesenheit (`presence_probability` bleibt `None`; Python `_presence` liefert `None`, presence.py thermal.py
/// Z. 655–660: `presence_area_id is None or provider != "PresenceHistory"`).
#[test]
fn ohne_provider_in_der_konfiguration_bleibt_verhalten_wie_heute() {
    let engine = dienst(Value::Null, true);
    let task = engine.task(&Map::new(), NOW_MS).expect("ohne Provider rechnet der Dienst");
    assert_eq!(task.thermal.len(), 1);
    assert!(task.thermal[0].presence_probability.is_none(), "ohne Provider keine Anwesenheit");
}

/// Anwesenheits-Messverlauf über `tage` Tage im 900-s-Raster bis (nicht bis) `now_s`; gleiches Muster wie
/// [`presence_messwerte`], deckt aber mehr als die 8-Tage-Kappe ab (Beleg 4).
fn presence_messwerte_tage(now_s: i64, tage: i64) -> Vec<(i64, f64)> {
    let start = now_s - tage * 86_400 + 900;
    (start..now_s)
        .step_by(900)
        .map(|t| {
            let stunde = (t / 3600).rem_euclid(24);
            (t, if (6..=20).contains(&stunde) { 1.0 } else { 0.0 })
        })
        .collect()
}

/// (4) `history_days = 14` mit 10 Tagen Messwerten (Prüfer 1, Befund mittel): die 8-Tage-Kappe der Wärme-Messkanäle
/// (`THERMAL_HISTORY_KEEP_MS` in `ohm_engine/mod.rs`) verwirft alles Ältere still — ohne die Aufbewahrungs-Anhebung
/// hat `history_days` über 8 Tage hinaus keine Wirkung. Der Anbieter `PresenceHistory` liest aber
/// `presence.history_days` Tage (Python `prediction/presence.py:120` erlaubt 7–89, Vorgabe 56; `forecast_zone`,
/// presence.py:649–653, holt `now - history_days` bis `now + 1 s`), also muss die Dienst-Prognose alle 10 Tage
/// nutzen: sie stimmt Slot für Slot mit `forecast_presence` über alle 10 Tage überein und unterscheidet sich von
/// derselben Prognose über nur die jüngsten 8 Tage. ROT ohne die Aufbewahrungs-Anhebung in `mod.rs`: der Dienst
/// sieht dann nur die jüngsten 8 Tage im Messspeicher.
#[test]
fn anwesenheit_nutzt_history_days_ueber_die_8_tage_kappe_hinaus() {
    let now_s = NOW_MS / 1000;
    let engine = dienst(json!("PresenceHistory"), false);
    // 14-Tage-Fenster, 10 Tage Daten im 900-s-Raster — alles über den echten PUT-/Dienst-Weg.
    let r = engine.handle("PUT", "/v1/config/presence/history_days", Some(json!(14)), NOW_MS);
    assert_eq!(r.status, 200, "config presence/history_days: {:?}", r.body);
    let messwerte = presence_messwerte_tage(now_s, 10);
    assert!(messwerte.len() > 8 * 96, "erwartet mehr als 8 Tage Messwerte, bekam {}", messwerte.len());
    for (t, v) in &messwerte {
        messwert(&engine, PRESENCE_KEY, *t, *v);
    }
    let task =
        engine.task(&Map::new(), NOW_MS).unwrap_or_else(|e| panic!("Der echte Weg muss mit presence.history_days=14 rechnen: {e:?}"));
    assert_eq!(task.thermal.len(), 1);
    let geraten = task.thermal[0].presence_probability.as_ref().expect("presence_probability ohne Anbieter-Prognose");

    // Raster wie Beleg 1:EMS-Start, erste Viertelstunde, Intervall 900 s.
    let start_s = resolve::ems_start_s(NOW_MS, 900, TZ);
    let first_quarter = now_s / 900 * 900;
    let start_index = (first_quarter - start_s).div_euclid(900).max(0);
    let total = HORIZON_H * 4;
    let mut starts: Vec<i64> = (start_index..total).map(|i| start_s + i * 900).collect();
    if let Some(first) = starts.first_mut() {
        *first = now_s;
    }
    let mut einstellungen = presence_einstellungen();
    einstellungen.history_days = 14;
    let prognose = |werte: &[(i64, f64)]| -> Vec<Option<f64>> {
        forecast_presence(&Input {
            samples: werte
                .iter()
                .map(|(t, v)| Sample { time_s: *t, key: PRESENCE_KEY.into(), value: Some(*v), status: "measured".into() })
                .collect(),
            measurement_key: PRESENCE_KEY.into(),
            now_s,
            starts_s: starts.clone(),
            timezone_name: TZ.into(),
            settings: einstellungen.clone(),
            correction: None,
            absences: None,
            ignore_windows: Vec::new(),
            first_interval_end_s: Some(first_quarter + 900),
        })
        .expect("forecast_presence")
        .into_iter()
        .map(|e| e.probability)
        .collect()
    };
    let ganz = prognose(&messwerte);
    let kappe_s = now_s - 8 * 86_400;
    let nur_jüngste_8_tage: Vec<(i64, f64)> = messwerte.iter().copied().filter(|(t, _)| *t >= kappe_s).collect();
    let kappe = prognose(&nur_jüngste_8_tage);
    assert_eq!(ganz.len(), total as usize);
    assert_eq!(kappe.len(), total as usize);

    assert_eq!(geraten.len(), total as usize);
    let mut gleich = 0usize;
    let mut unterschied = 0usize;
    for (i, p) in geraten.iter().enumerate() {
        let idx = (start_index + i as i64) as usize;
        let (want, capped) = (ganz[idx], kappe[idx]);
        match (p, want) {
            (Some(a), Some(b)) => {
                assert!((a - b).abs() <= 1e-12, "Slot {i}: Dienst {a}, 10-Tage-Prognose {b} (8-Tage-Kappe: {capped:?})");
                gleich += 1;
                if capped.is_some_and(|c| (c - a).abs() > 1e-12) {
                    unterschied += 1;
                }
            }
            (None, None) => {}
            (a, b) => panic!("Slot {i}: Dienst {a:?}, 10-Tage-Prognose {b:?}"),
        }
    }
    assert!(gleich > 0, "keine Wahrscheinlichkeit: der Vergleich wäre leer");
    assert!(unterschied > 0, "der Dienst stimmt mit der 8-Tage-Kappe überein — history_days=14 wirkt über 8 Tage hinaus nicht");
}

/// (4b) Nachprüfung 13.12.: `presence.history_days` ist in Python auf 7–89 begrenzt (presence.py:120). Rust prüft die
/// Konfiguration nicht; ein riesiger Wert (hier 100000) ließ die Aufbewahrung der Anwesenheits-Messkanäle ungebremst
/// wachsen (Speicher auf kleinen Boxen). Gehalten werden höchstens 89 Tage: die Dienst-Prognose gleicht der
/// Prognose über genau die jüngsten 89 Tage (ältere, bewusst gegensätzliche Werte dürfen nicht mehr wirken).
#[test]
fn anwesenheit_haelt_hoechstens_89_tage_auch_bei_riesigem_history_days() {
    let now_s = NOW_MS / 1000;
    let engine = dienst(json!("PresenceHistory"), false);
    let r = engine.handle("PUT", "/v1/config/presence/history_days", Some(json!(100_000)), NOW_MS);
    assert_eq!(r.status, 200, "{:?}", r.body);
    // Die Aufbewahrung rechnet ab dem jüngsten Messwert (`newest - keep`), nicht ab `now`.
    let neuester = presence_messwerte_tage(now_s, 100).last().map(|(t, _)| *t).expect("Messwerte");
    let grenze = neuester - 89 * 86_400;
    // 100 Tage; alles vor der 89-Tage-Grenze ist gegensätzlich (1 - Wert).
    let messwerte: Vec<(i64, f64)> =
        presence_messwerte_tage(now_s, 100).into_iter().map(|(t, v)| (t, if t < grenze { 1.0 - v } else { v })).collect();
    for (t, v) in &messwerte {
        messwert(&engine, PRESENCE_KEY, *t, *v);
    }
    let task = engine.task(&Map::new(), NOW_MS).unwrap_or_else(|e| panic!("Dienstweg: {e:?}"));
    let geraten = task.thermal[0].presence_probability.as_ref().expect("presence_probability").clone();
    let start_s = resolve::ems_start_s(NOW_MS, 900, TZ);
    let first_quarter = now_s / 900 * 900;
    let start_index = (first_quarter - start_s).div_euclid(900).max(0);
    let total = HORIZON_H * 4;
    let mut starts: Vec<i64> = (start_index..total).map(|i| start_s + i * 900).collect();
    if let Some(first) = starts.first_mut() {
        *first = now_s;
    }
    let mut einstellungen = presence_einstellungen();
    einstellungen.history_days = 100_000;
    let jungste: Vec<(i64, f64)> = messwerte.iter().copied().filter(|(t, _)| *t >= grenze).collect();
    let want: Vec<Option<f64>> = forecast_presence(&Input {
        samples: jungste
            .iter()
            .map(|(t, v)| Sample { time_s: *t, key: PRESENCE_KEY.into(), value: Some(*v), status: "measured".into() })
            .collect(),
        measurement_key: PRESENCE_KEY.into(),
        now_s,
        starts_s: starts,
        timezone_name: TZ.into(),
        settings: einstellungen,
        correction: None,
        absences: None,
        ignore_windows: Vec::new(),
        first_interval_end_s: Some(first_quarter + 900),
    })
    .expect("forecast_presence")
    .into_iter()
    .map(|e| e.probability)
    .collect();
    let mut verglichen = 0;
    for (i, p) in geraten.iter().enumerate() {
        let idx = (start_index + i as i64) as usize;
        match (p, want[idx]) {
            (Some(a), Some(b)) => {
                assert!((a - b).abs() <= 1e-12, "Slot {i}: Dienst {a}, 89-Tage-Prognose {b}");
                verglichen += 1;
            }
            (None, None) => {}
            (a, b) => panic!("Slot {i}: Dienst {a:?}, 89-Tage-Prognose {b:?}"),
        }
    }
    assert!(verglichen > 0, "keine Wahrscheinlichkeit: der Vergleich wäre leer");
}

/// (5) Nicht-endliche Messwerte lehnt `PUT /v1/measurement/value` mit 422 ab: Node lässt sie nie an den Endpunkt
/// kommen (`services/optimizer/eos-forecast-bridge.js` pushSoc: `Number.isFinite`-Wächter, Zeilen 1021–1024), und
/// ein „nan“ im Speicher wäre in der Wärme-/Anwesenheitsprognose ein stiller Wertverschieber.
#[test]
fn nicht_endliche_messwerte_werden_mit_422_abgelehnt() {
    let engine = dienst(json!("PresenceHistory"), true);
    for wert in ["nan", "inf", "-inf"] {
        let iso = dvhub_optimizer::jsdate::iso(NOW_MS);
        let r = engine.handle("PUT", &format!("/v1/measurement/value?key={PRESENCE_KEY}&value={wert}&datetime={iso}"), None, NOW_MS);
        assert_eq!(r.status, 422, "value={wert} muss abgelehnt werden, bekam {:?}", r.body);
    }
}

/// (6) Die gemeldete Konfig-Abwesenheit (`presence.absences`, Pruefer-2-Befund M1) schlägt über den echten Dienstweg
/// durch und wird nach `zone_ids` gefiltert wie Python `forecast_zone` (presence.py:663–670:
/// `if not item.zone_ids or zone in item.zone_ids`). Abwesenheit ab der Beobachtungszeit bis auf Widerruf
/// (`"start": jetzt` Ortszeit, `"end": null`) ⇒ jede Slots-Viertelstunde liegt im Abwesenheitsfenster.
/// ROT ohne die Übernahme in `ohm_engine/mod.rs`: der Dienst lieferte dann den Sensor-/Markov-Wert ≈ 0.96,
/// während `forecast_presence` auf denselben Messwerten mit derselben Abwesenheit 0 (`reported_absence`) rechnet.
#[test]
fn konfig_abwesenheit_wirkt_und_wird_nach_zone_ids_gefiltert() {
    let now_s = NOW_MS / 1000;
    let engine = dienst(json!("PresenceHistory"), true);
    let put = |path: &str, body: Value| {
        let r = engine.handle("PUT", path, Some(body), NOW_MS);
        assert_eq!(r.status, 200, "PUT {path}: {:?}", r.body);
    };
    // Naive Ortszeit (Berlin-CEST = UTC+2; ist `now_s + 60 s`) wie Python `PresenceAbsence.resolve`
    // (presence.py:96–111): naive Werte löst der Dienst in `general.timezone` auf.
    let start_naiv = "2026-06-15T14:01:00";
    put(
        "/v1/config/presence",
        json!({
            "provider": "PresenceHistory",
            "zones": {"flaeche1": {"measurement_key": PRESENCE_KEY, "ignore_windows": []}},
            "history_days": 7,
            "minimum_support_days": 2,
            "allow_provisional_setback": false,
            "sample_max_age_seconds": 1800,
            "occupancy_hold_seconds": 600,
            "absence_delay_seconds": 1800,
            "local_correction_seconds": 3600,
            "recency_half_life_days": 21.0,
            "minimum_bucket_coverage": 0.8,
            "absence_probability_threshold": 0.2,
            "absence_return_hold_minutes": 120,
            "absences": [
                {"start": start_naiv, "end": null, "zone_ids": []},
                {"start": start_naiv, "end": null, "zone_ids": ["fremde_flaeche"]},
            ],
        }),
    );
    let task = engine.task(&Map::new(), NOW_MS).unwrap_or_else(|e| panic!("Der echte Weg muss mit presence.absences rechnen: {e:?}"));
    assert_eq!(task.thermal.len(), 1);
    let geraten = task.thermal[0].presence_probability.as_ref().expect("presence_probability ohne Anbieter-Prognose");

    // Raster wie Beleg 1: EMS-Start, erste Viertelstunde, Intervall 900 s.
    let start_s = resolve::ems_start_s(NOW_MS, 900, TZ);
    let first_quarter = now_s / 900 * 900;
    let start_index = (first_quarter - start_s).div_euclid(900).max(0);
    let total = HORIZON_H * 4;
    let mut starts: Vec<i64> = (start_index..total).map(|i| start_s + i * 900).collect();
    if let Some(first) = starts.first_mut() {
        *first = now_s;
    }
    let schaetzungen = forecast_presence(&Input {
        samples: presence_messwerte(now_s)
            .into_iter()
            .map(|(t, v)| Sample { time_s: t, key: PRESENCE_KEY.into(), value: Some(v), status: "measured".into() })
            .collect(),
        measurement_key: PRESENCE_KEY.into(),
        now_s,
        starts_s: starts,
        timezone_name: TZ.into(),
        settings: presence_einstellungen(),
        correction: None,
        absences: Some(vec![dvhub_optimizer::ohm_engine::presence::Absence { start_s: now_s + 60, end_s: None }]),
        ignore_windows: Vec::new(),
        first_interval_end_s: Some(first_quarter + 900),
    })
    .expect("forecast_presence");
    assert_eq!(schaetzungen.len(), total as usize);

    assert_eq!(geraten.len(), total as usize);
    let mut geschrieben = 0usize;
    for (i, p) in geraten.iter().enumerate() {
        let want = schaetzungen[(start_index + i as i64) as usize].probability;
        match (p, want) {
            (Some(a), Some(b)) => {
                assert!((a - b).abs() <= 1e-12, "Slot {i}: Dienst {a}, forecast_presence mit Abwesenheit {b}");
                geschrieben += 1;
            }
            (None, None) => {}
            (a, b) => panic!("Slot {i}: Dienst {a:?}, forecast_presence mit Abwesenheit {b:?}"),
        }
    }
    assert!(geschrieben > 0, "keine Wahrscheinlichkeit: der Vergleich wäre leer");
    // Die gemeldete Konfig-Abwesenheit muss sichtbar wirken: jeder Slot ab `local_correction_seconds` (3600 s,
    // hier ab Slot 4) liegt im Abwesenheitsfenster und muss exakt 0.0 sein (`reported_absence`; der Zweig in
    // `presence.rs` greift erst außerhalb der Near-Term-Zone: `if source != "sensor_present"`). Nur die Slots
    // 0–3 (start < now_s + 3600) liegen noch vor der Korrekturgrenze; dort gewinnt der Sensor („jemand ist
    // gerade zu Hause: der Sensor gewinnt") und `reported_absence` überschreibt ihn nicht — sie dürfen den
    // sensor_present-Wert behalten.
    let correction_s = presence_einstellungen().local_correction_seconds;
    let mut gewirkt = 0usize;
    for (i, p) in geraten.iter().enumerate() {
        let start_i = schaetzungen[(start_index + i as i64) as usize].start_s;
        if start_i >= now_s + correction_s {
            assert_eq!(p.as_ref(), Some(&0.0), "Slot {i} (start {start_i}): gemeldete Abwesenheit muss 0.0 sein, bekam {p:?}");
            gewirkt += 1;
        }
    }
    assert!(gewirkt > 0, "die gemeldete Abwesenheit ändert die Prognose nicht");
}

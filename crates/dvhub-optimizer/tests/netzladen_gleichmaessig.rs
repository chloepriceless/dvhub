//! Gleichmäßiges Netzladen (`grid_charge_equalize_ct_kwh`, `optimizer.eosChargeEqualizeCtKwh`): Weitergabe an OHMRAKEL und
//! Wirkung im Dienst, vom Abgleich bis zur Lösung.
#![allow(clippy::unwrap_used)]

use dvhub_optimizer::eos_config_sync::{DEFAULT_CHARGE_EQUALIZE_CT_KWH, grid_charge_equalize_ct_kwh};
use serde_json::{Value, json};

#[test]
fn schwelle_nur_mit_netzladen_vorgabe_aus() {
    let licensed = json!({"optimizer": {"allowGridCharge": true, "gridChargeWithoutMispel": true}});
    // Opt-in, bis am Gerät erprobt (Koordinator 18.12.2026): ohne Eintrag aus.
    assert_eq!(DEFAULT_CHARGE_EQUALIZE_CT_KWH, 0.0);
    assert_eq!(grid_charge_equalize_ct_kwh(&licensed), None);
    let with = |v: Value| {
        let mut c = licensed.clone();
        c["optimizer"]["eosChargeEqualizeCtKwh"] = v;
        grid_charge_equalize_ct_kwh(&c)
    };
    assert_eq!(with(json!(1.2)), Some(1.2));
    assert_eq!(with(json!(0)), None, "0 = aus");
    assert_eq!(with(json!(-1)), None);
    assert_eq!(with(json!("x")), None);
    assert_eq!(with(Value::Null), None);
    assert_eq!(with(json!(0.5)), Some(0.5));
    assert_eq!(grid_charge_equalize_ct_kwh(&json!({"optimizer": {"allowGridCharge": false}})), None, "ohne Netzladen kein Feld");
    assert_eq!(grid_charge_equalize_ct_kwh(&json!({})), None);
}

/// Aufnahme r005 im Winter: keine PV, 400 W Last, nachts 25 ct mit Schwankungen um wenige Zehntel, tagsüber 40 ct, Reserve
/// 50 % ab 6 Uhr. `equalize`: Schwelle am Akku. Ergebnis: Netzladestufe je Viertelstunde von 0 bis 6 Uhr UTC.
fn night(equalize: Option<f64>) -> Vec<f64> {
    night_at(equalize, 900)
}

/// Wie [`night`] mit dem Raster `interval` [s].
fn night_at(equalize: Option<f64>, interval: u64) -> Vec<f64> {
    night_col(equalize, interval, "genetic_ac_charge_factor", 24, None)
}

/// Spalte `key` der ersten `n` Slots.
/// `until_s`: Ende der echten Preise am Akku (`grid_charge_equalize_until_s`), `None` = keins.
fn night_col(equalize: Option<f64>, interval: u64, key: &str, n: usize, until_s: Option<i64>) -> Vec<f64> {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine/r005.json");
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let start = dvhub_optimizer::jsdate::date_parse("2026-12-18T00:00:00Z").unwrap();
    let engine = dvhub_optimizer::ohm_engine::OhmEngine::new(start);
    let series = |key: &str, f: &dyn Fn(i64) -> f64| {
        let data: serde_json::Map<String, Value> =
            (-12..4 * 72).map(|i: i64| (dvhub_optimizer::jsdate::iso(start + i * 900_000), json!({key: f(i.rem_euclid(96))}))).collect();
        json!({"data": data})
    };
    // Viertelstunde des Tages → Preis [EUR/Wh].
    let price = |q: i64| {
        let wobble = [0.0, 0.15, 0.05, 0.3, 0.1, 0.25, 0.0, 0.2][q as usize % 8];
        (if q < 24 { 25.0 + wobble } else { 40.0 }) / 100_000.0
    };
    let mut solution = Value::Null;
    for ex in rec["exchange"].as_array().unwrap() {
        let (method, mut path) = (ex["method"].as_str().unwrap(), ex["path"].as_str().unwrap());
        let mut body = ex.get("body").filter(|b| !b.is_null()).cloned();
        match path {
            p if p.ends_with("interval_sec") && p.contains("optimization") => body = Some(json!(interval)),
            p if p.ends_with("/devices/batteries") => {
                let b = &mut body.as_mut().unwrap()["battery1"];
                if let Some(ct) = equalize {
                    b["grid_charge_equalize_ct_kwh"] = json!(ct);
                }
                if let Some(until) = until_s {
                    b["grid_charge_equalize_until_s"] = json!(until);
                }
            }
            p if p.contains("PVForecastImport?") => body = Some(series("pvforecast_ac_power", &|_| 0.0)),
            p if p.contains("LoadImport?") => body = Some(series("loadforecast_power_w", &|_| 400.0)),
            p if p.contains("ElecPriceImport?") => body = Some(series("elecprice_marketprice_wh", &price)),
            p if p.contains("FeedInTariffImport?") => body = Some(series("feed_in_tariff_wh", &|_| 0.0778e-3)),
            p if p.contains("measurement/value") => {
                path = "/v1/measurement/value?datetime=2026-12-17T23%3A59%3A30Z&key=battery1-soc-factor&value=0.1";
            }
            _ => {}
        }
        let reply = engine.handle(method, path, body, start);
        assert!(reply.status == 200, "{method} {path}: {} {:?}", reply.status, reply.body);
        if path == "/v1/energy-management/optimization/solution" {
            solution = reply.body.unwrap();
        }
    }
    let data = solution["solution"]["data"].as_object().unwrap();
    let mut rows: Vec<(&String, &Value)> = data.iter().collect();
    rows.sort_by_key(|(k, _)| k.as_str());
    rows.iter().take(n).map(|(_, r)| r[key].as_f64().unwrap_or(0.0)).collect()
}

#[test]
fn dienst_verteilt_das_netzladen_nur_mit_schwelle() {
    let plain = night(None);
    let even = night(Some(0.5));
    eprintln!("ohne {plain:?}\nmit  {even:?}");
    let energy = |v: &[f64]| v.iter().sum::<f64>();
    assert!(energy(&plain) > 0.5, "Die Nacht lädt aus dem Netz: {plain:?}");
    let top = |v: &[f64]| v.iter().copied().fold(0.0, f64::max);
    assert!(top(&even) < top(&plain), "flacher: {plain:?} → {even:?}");
    assert!((energy(&even) - energy(&plain)).abs() <= 0.2, "etwa dieselbe Energie: {} gegen {}", energy(&even), energy(&plain));
    assert_eq!(night(Some(0.0)), plain, "0 = aus");
}

/// Codex P1 (Runde 4): Auf dem Stundenraster sind die Viertelstundenpreise gemittelt; die Spanne darunter sieht der Schritt
/// nicht. Dort bleibt er aus.
#[test]
fn stundenraster_glaettet_nicht() {
    let plain = night_at(None, 3600);
    let with = night_at(Some(0.5), 3600);
    eprintln!("ohne {plain:?}\nmit  {with:?}");
    assert_eq!(with, plain);
}

/// Codex P2 (Runde 9): Hinter dem Ende der echten Preise (`grid_charge_equalize_until_s`) glättet der Dienst nicht; DVhub
/// führt diese Slots nicht aus.
#[test]
fn hinter_den_echten_preisen_nicht_glaetten() {
    let start_s = dvhub_optimizer::jsdate::date_parse("2026-12-18T00:00:00Z").unwrap() / 1000;
    let plain = night_col(None, 900, "genetic_ac_charge_factor", 24, None);
    let none = night_col(Some(0.5), 900, "genetic_ac_charge_factor", 24, Some(start_s));
    eprintln!("ohne {plain:?}\nbis 0 {none:?}");
    assert_eq!(none, plain, "echte Preise enden sofort: nichts geglättet");
}

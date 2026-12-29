//! Vorzeichen des Einspeisepreises auf dem Weg zum Kern (Lücke aus Teil 5: Hand-Mutant P1 „Einspeisepreis ohne
//! Vorzeichen“ blieb grün). Ursache: der Mutant traf `feed_in_ct_of` (Wertgrundlage des E-Autos,
//! `state.optimizer.evValueInputs.feedInCt`); den Zweig erreicht weder der E2E-Takt (kein E-Auto) noch der ausgedünnte
//! Repo-Satz der Push-Golden-Fälle (kein Fall mit Wertgrundlage), nur der volle Satz (`DVHUB_PUSH_GOLDEN`, nicht in
//! CI). Die Abregelung des Kerns bei negativem Preis deckt das nicht ab – sie hängt selbst am Vorzeichen.
//!
//! Dieser Test prüft das Vorzeichen unabhängig vom Verhalten des Kerns: Prognose-Push (`push_once`, Spot-Einspeisung
//! mit/ohne Marktprämie und Faktor) in die echte In-Prozess-Fassung (`OhmEngine`), dann die aufgelöste Kern-Eingabe
//! (`feed_in_tariff_per_wh` + `tail_…` in `task.kernel`) je Slot gegen den Spotpreis; dazu die E-Auto-Wertgrundlage (echte Funktion aus `dvhub-ev`).

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use dvhub_optimizer::eos_push::{BridgeMem, PushDeps, PushInput, push_once};
use dvhub_optimizer::jsdate::{date_parse, iso};
use dvhub_optimizer::ohm_engine::OhmEngine;
use serde_json::{Map, Value, json};

/// Bausteine an der Port-Grenze: Bezugspreis = Spot, Marktprämie aus anzulegendem Wert/Jahresmarktwert, Wertgrundlage
/// und Max-SoC echt aus `dvhub-ev`.
struct Deps {
    premium: bool,
    /// Höchst-Ladestand eines weiteren Autos `ev22` (dvhub#34); `None` = kein weiteres Auto.
    extra_max: Option<f64>,
}

impl PushDeps for Deps {
    fn applicable_value_ct(&self, _cfg: &Value) -> Option<f64> {
        self.premium.then_some(9.1)
    }
    fn annual_market_value_ct(&self, _year: i32) -> Option<f64> {
        self.premium.then_some(6.0)
    }
    fn configured_max_soc_pct(&self, opt: &Value) -> Option<f64> {
        dvhub_ev::ev_targets::configured_max_soc_pct(opt)
    }
    fn ev_extra_car_ids(&self, _cfg: &Value) -> Vec<String> {
        self.extra_max.map(|_| vec!["ev22".to_string()]).unwrap_or_default()
    }
    fn ev_car_max_soc_pct(&self, car: &str, _cfg: &Value) -> Option<f64> {
        (car == "ev22").then_some(self.extra_max).flatten()
    }
    fn ev_value_inputs(
        &self,
        price_slots: &Value,
        import_ct_of: &dyn Fn(&Value) -> f64,
        feed_in_ct_of: &dyn Fn(&Value) -> f64,
        pv: &Value,
        load: &Value,
        now_ms: f64,
    ) -> Value {
        dvhub_ev::ev_targets::build_ev_value_inputs(price_slots, import_ct_of, feed_in_ct_of, pv, load, now_ms)
    }
}

/// Aufnahme s016 (Kern-Lauf 200): Konfig und Profile in die Fassung, Prognosen bleiben dem Push.
fn engine_and_forecast() -> (OhmEngine, i64, f64, Value) {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine/s016.json");
    let d: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    let now = date_parse(d["now"].as_str().unwrap()).unwrap();
    let engine = OhmEngine::new(now);
    let mut soc = 50.0;
    let mut fc = json!({"pv": {"slots": []}, "load": {"slots": []}, "price": {"slots": []}});
    for e in d["exchange"].as_array().unwrap() {
        let (m, path) = (e["method"].as_str().unwrap(), e["path"].as_str().unwrap());
        let body = &e["body"];
        if path == "/v1/optimize" {
            soc = body["soc"]["battery1"].as_f64().unwrap();
            break;
        }
        if let Some(provider) = path.strip_prefix("/v1/prediction/import/") {
            let (key, col) = match provider.split('?').next().unwrap() {
                "PVForecastImport" => ("pv", "pvforecast_ac_power"),
                "LoadImport" => ("load", "loadforecast_power_w"),
                "ElecPriceImport" => ("price", "elecprice_marketprice_wh"),
                _ => continue,
            };
            let mut slots = Vec::new();
            for (k, row) in body["data"].as_object().unwrap() {
                let ms = date_parse(k).unwrap();
                let v = row[col].as_f64().unwrap();
                slots.push(if key == "price" {
                    json!({"start": iso(ms), "end": iso(ms + 900_000), "ctKwh": (v * 100_000.0 * 100.0).round() / 100.0})
                } else {
                    json!({"start": iso(ms), "powerW": v})
                });
            }
            fc[key]["slots"] = Value::Array(slots);
            continue;
        }
        if m == "PUT" && path.starts_with("/v1/measurement/") {
            continue;
        }
        engine.handle(m, path, Some(body.clone()).filter(|b| !b.is_null()), now);
    }
    (engine, now, soc, fc)
}

fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).or_else(|| m.values().find_map(|x| find(x, key))),
        Value::Array(a) => a.iter().find_map(|x| find(x, key)),
        _ => None,
    }
}

/// Spotpreise mit wechselndem Vorzeichen je Stunde (positive Beträge ≥ 2 ct).
fn alternate_prices(fc: &mut Value) -> BTreeMap<i64, f64> {
    let mut spot = BTreeMap::new();
    for s in fc["price"]["slots"].as_array_mut().unwrap() {
        let ms = date_parse(s["start"].as_str().unwrap()).unwrap();
        let ct = s["ctKwh"].as_f64().unwrap().abs().max(2.0);
        // Negative Stunden: jede zweite Viertelstunde knapp unter null (−1 ct) – dort kippte eine fälschlich addierte
        // Marktprämie (3,1 ct) das Vorzeichen.
        let ct = match ((ms / 3_600_000) % 2, (ms / 900_000) % 2) {
            (0, 0) => -1.0,
            (0, _) => -ct,
            _ => ct,
        };
        s["ctKwh"] = json!(ct);
        spot.insert(ms, ct);
    }
    spot
}

#[test]
fn einspeisepreis_vorzeichen_bis_in_den_kern() {
    for (premium, factor, ev) in [(false, 1.0, false), (true, 0.9, true), (false, 1.1, true)] {
        let (engine, now, soc, mut fc) = engine_and_forecast();
        let spot = alternate_prices(&mut fc);
        let mut tariff = json!({"feedInMode": "spot", "feedInSpotFactor": factor});
        if premium {
            tariff["feedInIncludeMarketPremium"] = json!(true);
        }
        let mut cfg = json!({"timeZone": "Europe/Berlin", "optimizer": {"eosProxy": {"enabled": true}, "tariff": tariff},
                             "userEnergyPricing": {"applicableValueOverrideCtKwh": 9.1}});
        let mut state = json!({"victron": {"soc": soc}, "optimizer": {"eos": {"flavor": "ohmrakel42", "supported": true}}});
        if ev {
            cfg["optimizer"]["eosOptimizeEv"] = json!(true);
            cfg["optimizer"]["evMaxSocPct"] = json!(90);
            cfg["optimizer"]["evTargetValue"] = json!(80);
            cfg["optimizer"]["evCapacityWh"] = json!(60000);
            state["optimizer"]["eos"]["evSocValue"] = json!(true);
        }
        let label = format!("Prämie {premium}, Faktor {factor}, E-Auto {ev}");
        let inp = PushInput { now_ms: now as f64, forecast_service: true, forecast: Ok(fc), stored_rows: None, outlook_current: None };
        let mut mem = BridgeMem::new(now as f64);
        let mut eos = |m: &str, p: &str, b: Option<Value>| {
            let r = engine.handle(m, p, b, now);
            (r.status, r.body.map(|b| b.to_string()).unwrap_or_default())
        };
        let mut logs = Vec::new();
        let res = push_once(&mut mem, &cfg, &mut state, &inp, &Deps { premium, extra_max: None }, &mut eos, &mut logs);
        assert_eq!(res["ok"], json!(true), "{label}: Push {res}");

        // Kern-Eingabe: Einspeisevergütung je Slot hat das Vorzeichen des Spotpreises.
        let mut s = Map::new();
        s.insert("battery1".into(), json!(soc));
        let task = engine.task(&s, now).unwrap_or_else(|e| panic!("{label}: Auflösung {e:?}"));
        // Was der Kern bekommt: Steuerteil + Schwanz aus der Kern-Eingabe (nicht aus der Zwischenstufe).
        let tariffs: Vec<f64> = ["feed_in_tariff_per_wh", "tail_feed_in_tariff_per_wh"]
            .iter()
            .flat_map(|k| {
                find(&task.kernel, k).unwrap_or_else(|| panic!("{label}: {k} fehlt in der Kern-Eingabe")).as_array().unwrap().clone()
            })
            // Zahlen als Text im Format der Kern-Brücke (`repr`).
            .map(|v| v.as_str().and_then(|t| t.parse::<f64>().ok()).unwrap_or(f64::NAN))
            .collect();
        assert_eq!(tariffs.len(), task.forecasts.tariff_per_wh.len(), "{label}: Länge Kern-Eingabe");
        let (mut neg, mut pos) = (0, 0);
        for (i, t) in tariffs.iter().enumerate() {
            let ms = task.grid.slot_start_s(i as i64) * 1000;
            let Some(ct) = spot.get(&ms) else { continue };
            assert!(t.is_finite() && t.signum() == ct.signum(), "{label}: Slot {} Spot {ct} ct, Kern-Tarif {t} €/Wh", iso(ms));
            if *ct < 0.0 {
                neg += 1;
            } else {
                pos += 1;
            }
        }
        assert!(neg >= 8 && pos >= 8, "{label}: zu wenig Slots im Kern ({neg} negativ, {pos} positiv)");

        // Wertgrundlage des E-Autos (`dvhub-ev` `ev-targets` → Kern): gleiches Vorzeichen.
        let evi = &state["optimizer"]["evValueInputs"];
        if ev {
            let base = evi["baseMs"].as_f64().unwrap() as i64;
            let step = evi["slotMs"].as_f64().unwrap() as i64;
            let fit = evi["feedInCt"].as_array().unwrap();
            let negs = fit
                .iter()
                .enumerate()
                .filter(|(i, v)| {
                    let ct = spot[&(base + *i as i64 * step)];
                    assert_eq!(v.as_f64().unwrap().signum(), ct.signum(), "{label}: feedInCt[{i}] {v} bei Spot {ct}");
                    ct < 0.0
                })
                .count();
            assert!(negs >= 4, "{label}: Wertgrundlage ohne negative Slots ({negs} von {})", fit.len());
        } else {
            assert!(evi.is_null(), "{label}: Wertgrundlage ohne E-Auto {evi}");
        }
    }
}

/// dvhub#34 (Codex P2): hat nur ein weiteres Auto einen Höchst-Ladestand (das erste keinen), braucht es trotzdem die
/// Wertgrundlage für „laden, wenn günstig“; ohne weiteres Auto und ohne Höchst-Ladestand bleibt sie weg (wie Node).
#[test]
fn wertgrundlage_auch_wenn_nur_ein_weiteres_auto_einen_hoechst_ladestand_hat() {
    for (extra_max, want) in [(Some(90.0), true), (None, false)] {
        let (engine, now, soc, fc) = engine_and_forecast();
        let cfg = json!({"timeZone": "Europe/Berlin", "optimizer": {"eosProxy": {"enabled": true}, "eosOptimizeEv": true,
                         "evCapacityWh": 60000}});
        let mut state =
            json!({"victron": {"soc": soc}, "optimizer": {"eos": {"flavor": "ohmrakel42", "supported": true, "evSocValue": true}}});
        let inp = PushInput { now_ms: now as f64, forecast_service: true, forecast: Ok(fc), stored_rows: None, outlook_current: None };
        let mut mem = BridgeMem::new(now as f64);
        let mut eos = |m: &str, p: &str, b: Option<Value>| {
            let r = engine.handle(m, p, b, now);
            (r.status, r.body.map(|b| b.to_string()).unwrap_or_default())
        };
        let mut logs = Vec::new();
        let res = push_once(&mut mem, &cfg, &mut state, &inp, &Deps { premium: false, extra_max }, &mut eos, &mut logs);
        assert_eq!(res["ok"], json!(true), "{res}");
        let evi = &state["optimizer"]["evValueInputs"];
        assert_eq!(!evi.is_null(), want, "Höchst-Ladestand Auto 2 {extra_max:?}: Wertgrundlage {evi}");
    }
}

/// Issue #49: Ein ausdrücklich eingetragener fester Satz geht beiden Planern vor dem anzulegenden Wert; vor dem
/// „gilt ab“-Tag zählt der Börsenpreis. Ohne eingetragenen Satz bleibt alles beim Alten.
#[test]
fn fester_satz_gilt_im_planer_ab_dem_eingetragenen_tag() {
    // Die Preise der Aufnahme beginnen zwei Stunden vor Mitternacht und enden vor der nächsten: „ab heute“ trifft beide Seiten
    // der Grenze im internen Planer, „ab morgen“ lässt den ganzen EOS-Lauf beim Börsenpreis.
    fester_satz_ab(0, 0, json!("fixed"));
    fester_satz_ab(0, 1, json!("spot"));
    // Sieben Stunden früher (23 Uhr) liegt Mitternacht mitten im Lauf: Beide Tarife im Plan, also keine gemeinsame Grundlage.
    fester_satz_ab(7, 1, Value::Null);
}

fn fester_satz_ab(stunden_frueher: i64, tage: i64, grundlage: Value) {
    use dvhub_optimizer::cost_model::enrich_price_slots_with_costs;
    let (engine, now, soc, mut fc) = engine_and_forecast();
    let now = now - stunden_frueher * 3_600_000;
    let spot = alternate_prices(&mut fc);
    let zone = "Europe/Berlin";
    let tag = dvhub_types::zones::add_days(&dvhub_types::zones::local_date(now, zone), tage).unwrap();
    let ab = dvhub_types::zones::local_midnight(&tag, zone).unwrap().0;
    let cfg = json!({"schedule": {"timezone": zone}, "optimizer": {"eosProxy": {"enabled": true},
                     "eosOptimizeEv": true, "evMaxSocPct": 90, "evTargetValue": 80, "evCapacityWh": 60000,
                     "tariff": {"feedInMode": "fixed", "feedInCtKwh": 28.74, "feedInValidFrom": tag}},
                     "userEnergyPricing": {"applicableValueOverrideCtKwh": 9.1}});
    // Vor dem Tag der Börsenpreis mit Vorzeichen, danach der Satz und bei negativem Börsenpreis 0.
    let soll = |ms: i64, ct: f64| {
        if ms < ab {
            ct
        } else if ct < 0.0 {
            0.0
        } else {
            28.74
        }
    };

    let slots: Vec<dvhub_optimizer::forecast_normalizer::Slot> = spot
        .iter()
        .map(|(ms, ct)| dvhub_optimizer::forecast_normalizer::Slot { ts: *ms as f64, ct_kwh: Some(*ct), ..Default::default() })
        .collect();
    let price = |_: f64, ct: Option<f64>, _: &Value, _: &str| ct;
    for (s, (ms, ct)) in enrich_price_slots_with_costs(&slots, &cfg, Some(9.1), &price).iter().zip(&spot) {
        // Der interne Planer rechnet negative Preise immer mit 0, auch bei Spot (wie Node).
        assert_eq!(s.feed_in_ct_kwh, Some(soll(*ms, *ct).max(0.0)), "interner Planer {}", iso(*ms));
    }
    let ohne_satz = json!({"optimizer": {"tariff": {"feedInMode": "fixed"}}});
    let alt = enrich_price_slots_with_costs(&slots, &ohne_satz, Some(9.1), &price);
    assert!(alt.iter().all(|s| matches!(s.feed_in_ct_kwh, Some(x) if x == 0.0 || x == 9.1)));

    let mut state = json!({"victron": {"soc": soc}, "optimizer": {"eos": {"flavor": "ohmrakel42", "supported": true, "evSocValue": true}}});
    let inp = PushInput { now_ms: now as f64, forecast_service: true, forecast: Ok(fc), stored_rows: None, outlook_current: None };
    let mut mem = BridgeMem::new(now as f64);
    let mut eos = |m: &str, p: &str, b: Option<Value>| {
        let r = engine.handle(m, p, b, now);
        (r.status, r.body.map(|b| b.to_string()).unwrap_or_default())
    };
    let res = push_once(&mut mem, &cfg, &mut state, &inp, &Deps { premium: false, extra_max: None }, &mut eos, &mut Vec::new());
    assert_eq!(res["ok"], json!(true), "Push {res}");
    let mut falsch = Vec::new();
    if state["optimizer"]["eosFeedInBasis"]["feedIn"] != grundlage {
        falsch.push(format!("Grundlage {} statt {grundlage}", state["optimizer"]["eosFeedInBasis"]));
    }
    // Wertgrundlage des E-Autos (`feed_in_ct_of`).
    let evi = &state["optimizer"]["evValueInputs"];
    let (base, step) = (evi["baseMs"].as_f64().unwrap() as i64, evi["slotMs"].as_f64().unwrap() as i64);
    for (i, v) in evi["feedInCt"].as_array().unwrap().iter().enumerate() {
        let ms = base + i as i64 * step;
        let Some(ct) = spot.get(&ms) else { continue };
        if (v.as_f64().unwrap() - soll(ms, *ct)).abs() > 1e-6 {
            falsch.push(format!("E-Auto {}: {v} statt {}", iso(ms), soll(ms, *ct)));
        }
    }
    let mut s = Map::new();
    s.insert("battery1".into(), json!(soc));
    let task = engine.task(&s, now).unwrap();
    let mut slots = 0;
    let reihe = ["feed_in_tariff_per_wh", "tail_feed_in_tariff_per_wh"].map(|k| find(&task.kernel, k).unwrap().as_array().unwrap());
    for (i, t) in reihe.into_iter().flatten().enumerate() {
        let ms = task.grid.slot_start_s(i as i64) * 1000;
        let Some(ct) = spot.get(&ms) else { continue };
        let t: f64 = t.as_str().unwrap().parse().unwrap();
        if (t * 100_000.0 - soll(ms, *ct)).abs() > 1e-6 {
            falsch.push(format!("EOS {}: {t} €/Wh statt {} ct", iso(ms), soll(ms, *ct)));
        }
        slots += 1;
    }
    assert!(falsch.is_empty(), "{}, ab {tag}: {falsch:#?}", iso(now));
    assert!(slots >= 40, "nur {slots} Slots verglichen");
}

//! Mehrere Autos (MEHRERE-AUTOS.md): welche weiteren Autos es gibt und wie ihre Config-Sicht aussieht.
#![allow(clippy::unwrap_used)]
use dvhub_ev::cars::{car_cfg, extra_cars};
use serde_json::{Value, json};

fn lps() -> Vec<serde_json::Value> {
    vec![
        json!({"id": 1, "connected": true, "vehicleSocPct": 40, "minCurrentA": 6, "maxCurrentA": 16, "phasesConfigured": 3}),
        json!({"id": 2, "connected": true, "vehicleSocPct": 55, "minCurrentA": 6, "maxCurrentA": 32, "phasesConfigured": 1,
               "limitSocPct": 80, "vehicleCapacityWh": 60000, "planTimeAt": "2026-12-14T06:30:00.000Z"}),
    ]
}

#[test]
fn ohne_evcars_gibt_es_kein_weiteres_auto() {
    assert!(extra_cars(&json!({"optimizer": {"evEvccLoadpoint": 1}})).is_empty());
    assert!(extra_cars(&json!({"optimizer": {"evCars": []}})).is_empty());
    assert!(extra_cars(&json!({"optimizer": {"evCars": "x"}})).is_empty());
    assert!(extra_cars(&json!({})).is_empty());
}

#[test]
fn ungueltige_und_doppelte_ladepunkte_fallen_weg() {
    let cfg = json!({"optimizer": {"evEvccLoadpoint": 1, "evCars": [
        {"loadpoint": 1}, {"loadpoint": 2}, {"loadpoint": 2}, {"loadpoint": "x"}, {"loadpoint": 0}, {}, 7, {"loadpoint": 3}]}});
    let cars = extra_cars(&cfg);
    let ids: Vec<_> = cars.iter().map(|c| (c.id.as_str(), c.loadpoint)).collect();
    assert_eq!(ids, vec![("ev22", 2.0), ("ev23", 3.0)], "Kennung aus dem Ladepunkt, Ladepunkt des ersten Autos und Doppelte entfallen");
}

#[test]
fn kennung_haengt_nur_am_ladepunkt_nicht_an_der_listenposition() {
    let a = json!({"optimizer": {"evEvccLoadpoint": 1, "evCars": [{"loadpoint": 2}, {"loadpoint": 3}, {"loadpoint": 12}]}});
    let b = json!({"optimizer": {"evEvccLoadpoint": 1, "evCars": [{"loadpoint": 12}, {"loadpoint": 3}]}});
    let id_of = |cfg: &serde_json::Value, lp: f64| extra_cars(cfg).into_iter().find(|c| c.loadpoint == lp).map(|c| c.id);
    for lp in [3.0, 12.0] {
        assert_eq!(id_of(&a, lp), id_of(&b, lp), "Ladepunkt {lp}: Eintrag gelöscht/umsortiert ändert die Kennung nicht");
    }
    assert_eq!(id_of(&a, 12.0).as_deref(), Some("ev212"));
    // Nie die Kennung des ersten Autos, auch wenn dessen Ladepunkt nicht 1 ist.
    let c = json!({"optimizer": {"evEvccLoadpoint": 2, "evCars": [{"loadpoint": 1}]}});
    assert_eq!(extra_cars(&c)[0].id, "ev21");
}

#[test]
fn sicht_nimmt_evcc_werte_und_eigene_felder() {
    let cfg = json!({"optimizer": {"eosOptimizeEv": true, "evEvccControl": true, "evEvccLoadpoint": 1, "evMaxChargeW": 11000,
        "evMinSocPct": 70, "evCapacityWh": 75000, "evSocSource": "teslamate", "evStopMode": "pause",
        "evCars": [{"loadpoint": 2, "evMinSocPct": 40}]}, "wallbox": {"type": "evcc"}});
    let car = &extra_cars(&cfg)[0];
    let c = car_cfg(&cfg, car, &lps());
    let o = &c["optimizer"];
    assert_eq!(o["evEvccLoadpoint"], json!(2));
    assert_eq!(o["evSocSource"], json!("evcc"), "weitere Autos lesen nur ihren Ladepunkt");
    assert_eq!(o["evMaxChargeW"], json!(7360), "32 A einphasig, aus evcc");
    assert_eq!(o["evPhases"], json!(1));
    assert_eq!(o["evMinCurrentA"], json!(6));
    assert_eq!(o["evCapacityWh"], json!(60000), "Akkugröße aus evcc statt vom ersten Auto");
    assert_eq!(o["evMaxSocPct"], json!(80));
    assert_eq!(o["evMinSocPct"], json!(40), "eigenes Feld gewinnt");
    assert_eq!(o["evDepartureOnce"], json!("2026-12-14T06:30:00.000Z"), "Planzeit aus evcc");
    assert_eq!(o["evEvccControl"], json!(true), "Anlagenweit geerbt");
    assert_eq!(o["evStopMode"], json!("pause"));
    assert_eq!(o["eosOptimizeEv"], json!(true));
    assert_eq!(c["wallbox"]["type"], json!("evcc"), "weitere Autos laden nur über evcc");
}

#[test]
fn sicht_erbt_keine_felder_des_ersten_autos() {
    let cfg = json!({"optimizer": {"evEvccLoadpoint": 1, "evMaxChargeW": 11000, "evCapacityWh": 75000, "evDepartureTime": "07:00",
        "evMinSocPct": 70, "evCars": [{"loadpoint": 2}]}});
    let c = car_cfg(&cfg, &extra_cars(&cfg)[0], &[]);
    let o = &c["optimizer"];
    for k in ["evMaxChargeW", "evCapacityWh", "evDepartureTime", "evMinSocPct", "evCars"] {
        assert!(o.get(k).is_none(), "{k} darf nicht vom ersten Auto kommen: {o}");
    }
    assert_eq!(o["evEvccLoadpoint"], json!(2));
}

/// Ein abweichender Ladepunkt oder eine andere Quelle im Eintrag lenkt das Auto nicht um (sonst führe es das erste Auto).
#[test]
fn eintrag_kann_ladepunkt_und_quelle_nicht_ueberschreiben() {
    let cfg = json!({"optimizer": {"evEvccLoadpoint": 1, "evCars": [{"loadpoint": 2, "evEvccLoadpoint": 1, "evSocSource": "teslamate"}]}});
    let c = car_cfg(&cfg, &extra_cars(&cfg)[0], &lps());
    assert_eq!(c["optimizer"]["evEvccLoadpoint"], json!(2));
    assert_eq!(c["optimizer"]["evSocSource"], json!("evcc"));
}

/// (14.12.): Die Oberfläche trug Abfahrten ein, der Planer ignorierte sie mangels `evDepartureEnabled`.
#[test]
fn eingetragener_wochenplan_gilt_ohne_eigenen_schalter() {
    let sicht = |extra: serde_json::Value| {
        let mut car = json!({"loadpoint": 2});
        car.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let cfg = json!({"optimizer": {"evDepartureEnabled": true, "evCars": [car]}});
        car_cfg(&cfg, &extra_cars(&cfg)[0], &lps())["optimizer"]["evDepartureEnabled"].clone()
    };
    let plan = json!([{"day": 1, "departure": "06:30"}]);
    assert_eq!(sicht(json!({"evWeeklyDepartures": plan})), json!(true));
    assert_eq!(sicht(json!({"evWeeklyDepartures": plan, "evDepartureEnabled": false})), json!(false), "abgeschaltet bleibt aus");
    assert_eq!(sicht(json!({"evWeeklyDepartures": []})), serde_json::Value::Null);
    assert_eq!(sicht(json!({})), serde_json::Value::Null, "der Schalter des ersten Autos gilt nicht mit");
}

/// Einmal-Ziel aus der evcc-Planung (dvhub#34): Ziel ist der Plan-Ladestand, nicht die Ladegrenze; nur ohne ihn die Ladegrenze.
#[test]
fn einmal_ziel_aus_evcc_ist_der_plan_ladestand() {
    let cfg = json!({"optimizer": {"evEvccLoadpoint": 1, "evCars": [{"loadpoint": 2}]}, "wallbox": {"type": "evcc"}});
    let car = &extra_cars(&cfg)[0];
    let mut l = lps();
    l[1]["planSocPct"] = json!(60);
    let o = car_cfg(&cfg, car, &l)["optimizer"].clone();
    assert_eq!(o["evDepartureOnceMinSocPct"], json!(60), "Planziel 60 %, Ladegrenze 80 % bleibt Höchstziel");
    assert_eq!(o["evMaxSocPct"], json!(80));
    let o = car_cfg(&cfg, car, &lps())["optimizer"].clone();
    assert_eq!(o["evDepartureOnceMinSocPct"], json!(80), "ohne Planziel wie bisher die Ladegrenze");
}

/// Codex P1 (Runde 2): Mindest-Ladestand 40 %, tägliche Abfahrt und Höchst-Ladestand 60 % aus der Oberfläche – das Ziel der
/// Abfahrt ist 40 %, nicht die Vorgabe 80 %, die den Höchst-Ladestand angehoben hätte. Eigene Tagesziele bleiben.
#[test]
fn mindest_ladestand_ist_das_ziel_der_taeglichen_abfahrt() {
    let rows: Vec<_> = [1, 2, 3, 4, 5, 6, 7].iter().map(|d| json!({"day": d, "departure": "07:00"})).collect();
    let mut rows = rows;
    rows[1]["minSocPct"] = json!(55);
    rows[2]["targetValue"] = json!(70);
    // Normalform eines Tages ohne Ziel (`empty_departure`): Donnerstag ist die erste Abfahrt der Vorausschau.
    rows[3]["minSocPct"] = Value::Null;
    let cfg = json!({"timeZone": "Europe/Berlin", "optimizer": {"evEvccLoadpoint": 1, "evCars": [
        {"loadpoint": 2, "evMinSocPct": 40, "evMaxSocPct": 60, "evWeeklyDepartures": rows}]}});
    let car = extra_cars(&cfg).remove(0);
    let v = car_cfg(&cfg, &car, &lps());
    let got: Vec<_> = v["optimizer"]["evWeeklyDepartures"].as_array().unwrap().iter().map(|r| r.get("minSocPct").cloned()).collect();
    assert_eq!(got[0], Some(json!(40)));
    assert_eq!(got[1], Some(json!(55)), "eigenes Tagesziel bleibt");
    // Codex dev/1.1 (P2): `targetValue` (Einheit `evTargetMode`, hier %) liest der Wochenplan nicht; die Sicht rechnet es in
    // `minSocPct` um, sonst gälte die Vorgabe 80 %.
    assert_eq!(got[2], Some(json!(70)), "Tagesziel aus targetValue in Prozent");
    assert_eq!(got[3], Some(json!(40)), "minSocPct: null gilt als kein Ziel");
    let now = dvhub_ev::jsx::date_parse(Some(&json!("2026-12-16T12:00:00.000Z"))).unwrap();
    let trips = dvhub_ev::ev_departure::build_ev_trips(&v, now, 2.0);
    let first = &trips["trips"][0];
    assert_eq!(first["minPct"].as_f64(), Some(40.0), "{trips}");
    // Mittwoch 16.12. 07:00 (Ortszeit), vom Dienstag aus gesehen, ist die Abfahrt mit `targetValue: 70`: Ziel 70 %, nicht
    // die Vorgabe 80 %.
    let tue = dvhub_ev::jsx::date_parse(Some(&json!("2026-12-15T12:00:00.000Z"))).unwrap();
    let wed = dvhub_ev::jsx::date_parse(Some(&json!("2026-12-16T06:00:00.000Z"))).unwrap();
    let trips = dvhub_ev::ev_departure::build_ev_trips(&v, tue, 2.0);
    let wed_trip = trips["trips"].as_array().unwrap().iter().find(|t| t["depMs"].as_f64() == Some(wed));
    assert_eq!(wed_trip.and_then(|t| t["minPct"].as_f64()), Some(70.0), "{trips}");
    // Ohne eigenen Mindest-Ladestand bleibt der Wochenplan unberührt.
    let cfg2 = json!({"optimizer": {"evEvccLoadpoint": 1, "evCars": [{"loadpoint": 2, "evWeeklyDepartures": [{"day": 1, "departure": "07:00"}]}]}});
    let car2 = extra_cars(&cfg2).remove(0);
    assert!(car_cfg(&cfg2, &car2, &lps())["optimizer"]["evWeeklyDepartures"][0].get("minSocPct").is_none());
}

/// Codex dev/1.1 Runde 3 (P2): Tagesziel `targetValue` neben einem leeren `minSocPct: ""` gilt wie ohne Feld (der Wochenplan
/// liest "" als kein Ziel). In km ohne eigenen Verbrauch rechnet die Abfahrt nicht (`resolve_ev_departure`: „Ziel nicht
/// berechenbar“), also auch die Sicht nicht: dann gilt der Mindest-Ladestand.
#[test]
fn tagesziel_umrechnung_wie_die_abfahrt() {
    let sicht = |car: Value| {
        let cfg = json!({"timeZone": "Europe/Berlin", "optimizer": {"evEvccLoadpoint": 1, "evCars": [car]}});
        let c = extra_cars(&cfg).remove(0);
        car_cfg(&cfg, &c, &lps())["optimizer"]["evWeeklyDepartures"][0].get("minSocPct").cloned()
    };
    let rows = |r: Value| json!([r]);
    assert_eq!(
        sicht(
            json!({"loadpoint": 2, "evWeeklyDepartures": rows(json!({"day": 1, "departure": "07:00", "minSocPct": "", "targetValue": 60}))})
        ),
        Some(json!(60)),
        "leeres minSocPct"
    );
    assert_eq!(
        sicht(json!({"loadpoint": 2, "evMinSocPct": 40, "evTargetMode": "km",
                     "evWeeklyDepartures": rows(json!({"day": 1, "departure": "07:00", "targetValue": 200}))})),
        Some(json!(40)),
        "km ohne Verbrauch: Mindest-Ladestand"
    );
    assert_eq!(
        sicht(json!({"loadpoint": 2, "evTargetMode": "km", "evConsumptionKwhPer100km": 18, "evCapacityWh": 50000,
                     "evWeeklyDepartures": rows(json!({"day": 1, "departure": "07:00", "targetValue": 200}))})),
        Some(json!(72)),
        "km mit Verbrauch"
    );
}

/// „Modus bei Stopp“ gibt es in der Oberfläche nur bei evcc. Ein Rest aus evcc-Zeiten darf eine direkte Box nicht weiterladen lassen.
#[test]
fn modus_bei_stopp_nur_wo_es_ihn_gibt() {
    use dvhub_ev::eos_evcc_bridge::{charger_types, resolve_evcc_bridge_config};
    for t in charger_types() {
        let cfg = json!({"optimizer": {"evStopMode": "pv"}, "wallbox": {"type": t}});
        let soll = if matches!(t, "evcc" | "goe") { "pv" } else { "off" };
        assert_eq!(resolve_evcc_bridge_config(&cfg).stop_mode, soll, "{t}");
    }
}

//! Beliebiger Unsinn je Feld/Abschnitt: Laden bricht nicht ab, der geladene Stand ist speicherbar.
use dvhub_config::{
    Confirmed, SaveOptions, data, is_config_file_broken, load::save_violations, load_config_file_at, save_config_file_at,
    save_config_file_with,
};
use serde_json::{Value, json};
use std::path::PathBuf;
const NOW: i64 = 1_797_800_000_000;

fn dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("gegen-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("hersteller")).expect("Ordner");
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
    std::fs::copy(src, d.join("hersteller/victron.json")).expect("Profil");
    d
}
fn put(root: &mut Value, path: &str, v: Value) {
    let mut cur = root;
    let p: Vec<&str> = path.split('.').collect();
    for k in &p[..p.len() - 1] {
        if !cur[*k].is_object() {
            cur[*k] = json!({});
        }
        cur = &mut cur[*k];
    }
    cur[p[p.len() - 1]] = v;
}
fn walk(v: &Value, pre: &str, out: &mut Vec<String>) {
    if let Value::Object(m) = v {
        for (k, x) in m {
            let p = if pre.is_empty() { k.clone() } else { format!("{pre}.{k}") };
            out.push(p.clone());
            walk(x, &p, out);
        }
    }
}

#[test]
fn unsinn_ist_ladbar_und_danach_speicherbar() {
    let d = dir("unsinn");
    let p = d.join("config.json");
    let mut pfade: Vec<String> = data::fields().iter().map(|f| f.path.clone()).collect();
    walk(&data::defaults(), "", &mut pfade);
    for x in [
        "userEnergyPricing.periods",
        "userEnergyPricing.pvPlants",
        "userEnergyPricing.timeBands",
        "optimizer.batteryStages",
        "optimizer.mispel",
        "optimizer.mispel.changes",
        "optimizer.eosReserveWindows",
        "optimizer.evCars",
        "paragraph14a.devices",
        "schedule.rules",
        "userEnergyPricing.module3Windows",
        "schedule.smallMarketAutomation.stages",
        "userEnergyPricing.pvPlantSet",
        "luox",
        "httpsPort",
    ] {
        pfade.push(x.into());
    }
    pfade.sort();
    pfade.dedup();
    let werte = [
        json!(-1),
        json!(0),
        json!(1.5),
        json!(1e12),
        json!("abc"),
        json!(""),
        json!(" "),
        json!("1,5"),
        json!("é€😀2026-1é-0"),
        json!(null),
        json!([]),
        json!({}),
        json!(true),
        json!([null, 1, "x", {}, []]),
        json!([{"id":"a","startDate":"2026-01-01","endDate":"2026-0é-1","mode":"dynamic","date":"2026-0é-1"}]),
        json!({"a": {"enabled": "ja", "start": "é:00"}}),
        json!([{"start":"é1:00","end":"25:00","value":-5,"priceCtKwh":"x","kwp":-1,"capacityWh":0}]),
    ];
    let (mut n, mut schlecht) = (0, vec![]);
    for pf in &pfade {
        for w in &werte {
            let mut c = json!({});
            put(&mut c, pf, w.clone());
            std::fs::write(&p, c.to_string()).expect("w");
            let r = std::panic::catch_unwind(|| load_config_file_at(&p, NOW));
            n += 1;
            match r {
                Err(_) => schlecht.push(format!("PANIK {pf} = {w}")),
                Ok(Err(e)) => schlecht.push(format!("LADEFEHLER {pf} = {w}: {e:?}")),
                Ok(Ok(l)) => {
                    match save_violations(&l.raw_config, NOW) {
                        Ok(v) if v.is_empty() => {}
                        o => schlecht.push(format!("NICHT SPEICHERBAR {pf} = {w}: {o:?}")),
                    }
                    // Oberfläche schickt wirksame Werte zurück
                    match save_violations(&l.persisted_config, NOW) {
                        Ok(v) if v.is_empty() => {}
                        o => schlecht.push(format!("PERSISTED {pf} = {w}: {o:?}")),
                    }
                }
            }
        }
    }
    assert!(n > 1000, "{n}");
    assert!(schlecht.is_empty(), "{} Befunde: {:#?}", schlecht.len(), schlecht.iter().take(50).collect::<Vec<_>>());
}

#[test]
fn werksvorgaben_sind_speicherbar() {
    assert_eq!(save_violations(&data::defaults(), NOW).expect("prüfen"), vec![]);
    let d = dir("werk");
    for f in std::fs::read_dir(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller")).expect("h").flatten() {
        std::fs::copy(f.path(), d.join("hersteller").join(f.file_name())).expect("c");
        let id = f.path().file_stem().expect("s").to_string_lossy().into_owned();
        let p = d.join("config.json");
        std::fs::write(&p, json!({"manufacturer": id}).to_string()).expect("w");
        let l = load_config_file_at(&p, NOW).expect("l");
        for c in [&l.raw_config, &l.effective_config] {
            assert_eq!(save_violations(c, NOW).expect("prüfen"), vec![], "{id}");
        }
    }
}

/// Der Ersatzwert einer Schutzgrenze wird durch das Speichern einer anderen Einstellung nicht zum Kundenwert: Hinweis und
/// Ersatzwert bleiben, bis genau dieses Feld bestätigt oder geändert wird.
#[test]
fn ersatzwert_bleibt_ein_hinweis_bis_das_feld_gespeichert_wird() {
    let d = dir("dauerhaft");
    let p = d.join("config.json");
    let roh = json!({"gridConnection": {"limitKw": 0}, "peakShaving": {"enabled": true, "gridImportLimitW": 25}, "optimizer": {"hardFloorSocPct": 120}, "security": {"lanTrust": "aus"}, "feedInCap": 5});
    std::fs::write(&p, roh.to_string()).expect("w");
    let datei = || serde_json::from_str::<Value>(&std::fs::read_to_string(&p).expect("r")).expect("json");
    let mut l = load_config_file_at(&p, NOW).expect("l");
    let offen = |l: &dvhub_config::LoadedConfig| l.violations.iter().map(|v| v.path.clone()).collect::<Vec<_>>();
    let alle = offen(&l);
    assert_eq!(alle.len(), 5, "{alle:?}");
    for i in 0..3 {
        let mut raw = l.raw_config.clone();
        raw["meterPollMs"] = json!(2000 + i);
        l = save_config_file_at(&p, &raw, NOW + 1000 * i).expect("speichern");
        assert_eq!(offen(&l), alle, "Runde {i}");
        assert_eq!(l.effective_config["gridConnection"]["limitKw"], 2);
        assert_eq!(l.effective_config["security"]["lanTrust"], "restricted");
        assert_eq!(
            (&datei()["gridConnection"]["limitKw"], &datei()["feedInCap"], &datei()["meterPollMs"]),
            (&json!(0), &json!(5), &json!(2000 + i))
        );
    }
    // Ein Feld geändert, eins bestätigt: nur diese beiden sind erledigt.
    let mut raw = l.raw_config.clone();
    raw["peakShaving"]["gridImportLimitW"] = json!(9000);
    let opts = SaveOptions { confirmed: Confirmed::Fields(vec!["gridConnection.limitKw".into()]), ..Default::default() };
    let l = save_config_file_with(&p, &raw, NOW + 9000, opts).expect("speichern");
    let mut rest = offen(&l);
    rest.sort();
    assert_eq!(rest, ["feedInCap", "optimizer.hardFloorSocPct", "security.lanTrust"]);
    assert_eq!((&datei()["gridConnection"]["limitKw"], &datei()["peakShaving"]["gridImportLimitW"]), (&json!(2), &json!(9000)));
    // Geleert heißt entschieden: keine Grenze.
    let mut raw = l.raw_config.clone();
    raw["optimizer"]["hardFloorSocPct"] = json!(null);
    let l = save_config_file_at(&p, &raw, NOW + 10_000).expect("speichern");
    assert!(!offen(&l).contains(&"optimizer.hardFloorSocPct".to_string()));
    // Import: alles bestätigt.
    let l = save_config_file_with(&p, &l.raw_config, NOW + 11_000, SaveOptions { confirmed: Confirmed::All, ..Default::default() })
        .expect("speichern");
    assert!(offen(&l).is_empty(), "{:?}", offen(&l));
}

/// T9-5: eine vorhandene, aber leere Datei ist beschädigt (abgebrochenes Schreiben); `{}` ist eine gültige leere Konfiguration.
#[test]
fn leere_datei_ist_beschaedigt() {
    let d = dir("leer0");
    let p = d.join("config.json");
    for (t, kaputt) in [("", true), ("  \n", true), ("\u{feff}", true), ("\0\0\0\0", true), ("{}", false)] {
        std::fs::write(&p, t).expect("w");
        let l = load_config_file_at(&p, NOW).expect("l");
        assert_eq!((l.broken, l.valid, is_config_file_broken(&p)), (kaputt, !kaputt, kaputt), "{t:?}");
        assert_eq!(save_config_file_at(&p, &json!({}), NOW).is_err(), kaputt, "{t:?}");
    }
}

/// DA-2: unbekannter Text für Ja/Nein-Felder wird beim Speichern abgelehnt; das Laden deutet ihn wie bisher.
#[test]
fn unbekannter_text_fuer_schalter_wird_nur_beim_speichern_abgelehnt() {
    let d = dir("schalter");
    let p = d.join("config.json");
    let pfade = |c: &Value| save_violations(c, NOW).expect("prüfen").into_iter().map(|v| v.path).collect::<Vec<_>>();
    let mut zwei = pfade(&json!({"peakShaving": {"enabled": "aus"}, "optimizer": {"enabled": "vielleicht"}}));
    zwei.sort();
    assert_eq!(zwei, ["optimizer.enabled", "peakShaving.enabled"]);
    for (pfad, c) in [
        ("schedule.smallMarketAutomation.enabled", json!({"schedule": {"smallMarketAutomation": {"enabled": "aus"}}})),
        (
            "schedule.rules.1.enabled",
            json!({"schedule": {"rules": [{"id": "a"}, {"id": "b", "target": "gridSetpointW", "enabled": "aus"}]}}),
        ),
        ("userEnergyPricing.usesParagraph14aModule3", json!({"userEnergyPricing": {"usesParagraph14aModule3": "aus"}})),
    ] {
        assert_eq!(pfade(&c), [pfad]);
    }
    for w in [json!("true"), json!("Ja"), json!(" off "), json!("nein"), json!("0"), json!(""), json!(null), json!(1), json!(false)] {
        assert!(pfade(&json!({"peakShaving": {"enabled": w}})).is_empty(), "{w}");
    }
    std::fs::write(&p, json!({"peakShaving": {"enabled": "aus"}}).to_string()).expect("w");
    let l = load_config_file_at(&p, NOW).expect("l");
    assert_eq!((&l.effective_config["peakShaving"]["enabled"], l.violations.len()), (&json!(true), 0));
    assert!(save_config_file_at(&p, &json!({"peakShaving": {"enabled": "aus"}}), NOW).is_err());
}

/// D1-5: Die Schalter, die das Steuern eines Akkus freigeben, nehmen beim Speichern nur echtes `true`/`false` – nichts
/// wird still zu „aus“.
#[test]
fn steuerschalter_nehmen_beim_speichern_nur_true_und_false() {
    let pfade = |c: &Value| save_violations(c, NOW).expect("prüfen").into_iter().map(|v| v.path).collect::<Vec<_>>();
    for pfad in [
        "foxess.controlEnabled",
        "foxess.alleinigerSteuerer",
        "lgEss.controlEnabled",
        "lgEss.alleinigerSteuerer",
        "sma.controlEnabled",
        "sma.alleinigerSteuerer",
    ] {
        let mit = |w: Value| {
            let mut c = json!({});
            put(&mut c, pfad, w);
            c
        };
        for w in [json!("true"), json!(1), json!(0), json!("false"), json!("ja"), json!("")] {
            assert_eq!(pfade(&mit(w.clone())), [pfad], "{w}");
        }
        for w in [json!(true), json!(false), json!(null)] {
            assert!(pfade(&mit(w.clone())).is_empty(), "{pfad} {w}");
        }
    }
}

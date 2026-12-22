//! T9-1/T13-1: Laden scheitert nie an einem ungültigen Wert, aber eine Schutzgrenze verschwindet dabei nicht.
//! Speichern lehnt ungültige Werte ab ([`SaveError`]); die Datei bleibt byte-gleich.

use dvhub_config::{LoadedConfig, load_config_file_at, save_config_file_at};
use serde_json::{Value, json};
use std::path::PathBuf;

const NOW: i64 = 1_797_800_000_000;

fn dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("schutz-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("hersteller")).expect("Ordner");
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller/victron.json");
    std::fs::copy(src, d.join("hersteller/victron.json")).expect("Profil");
    d
}

fn load(name: &str, cfg: &Value) -> LoadedConfig {
    let p = dir(name).join("config.json");
    std::fs::write(&p, cfg.to_string()).expect("schreiben");
    let l = load_config_file_at(&p, NOW).expect("laden");
    assert!(l.valid, "{name}: Laden scheitert nie an einem Wert");
    l
}

fn at(l: &LoadedConfig, p: &str) -> Value {
    l.effective_config.pointer(p).cloned().unwrap_or(Value::Null)
}

#[test]
fn schutzgrenzen_bleiben_beim_laden_bestehen() {
    // (Pfad, gespeicherter Wert, geladener Wert)
    let faelle = [
        ("/gridConnection/limitKw", json!(1.5), json!(2)),
        ("/gridConnection/limitKw", json!(30000), json!(2000)),
        ("/gridConnection/limitKw", json!("29,5"), json!(29.5)),
        ("/gridConnection/limitKw", json!("abc"), json!(2)),
        ("/gridConnection/phaseLimitA", json!(5), json!(6)),
        ("/peakShaving/gridImportLimitW", json!(25), json!(1000)),
        ("/feedInCap/watts", json!(-1), json!(0)),
        ("/feedInCap/percent", json!(170), json!(100)),
        ("/optimizer/hardFloorSocPct", json!(120), json!(100)),
        ("/optimizer/hardFloorSocPct", json!("abc"), json!(5)),
        ("/schedule/manualOverrideMinSocPct", json!(101), json!(100)),
    ];
    for (i, (p, roh, soll)) in faelle.iter().enumerate() {
        let k: Vec<&str> = p.trim_start_matches('/').split('/').collect();
        let l = load(&format!("grenze-{i}"), &json!({ k[0]: { k[1]: roh } }));
        assert_eq!(at(&l, p), *soll, "{p} = {roh}");
        assert!(l.warnings.iter().any(|w| w.starts_with(&k.join("."))), "{p}: Warnung fehlt: {:?}", l.warnings);
    }
}

#[test]
fn leer_heisst_weiter_keine_grenze() {
    for leer in [json!(null), json!("")] {
        let l = load("leer", &json!({"gridConnection": {"limitKw": leer}, "peakShaving": {"gridImportLimitW": leer}}));
        assert_eq!(at(&l, "/gridConnection/limitKw"), Value::Null);
        assert_eq!(at(&l, "/peakShaving/gridImportLimitW"), Value::Null);
        assert!(l.warnings.is_empty(), "{:?}", l.warnings);
    }
}

#[test]
fn lan_vertrauen_faellt_nie_still_auf_offen() {
    let t = "Xy7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Wq";
    for (i, (cfg, soll)) in [
        (json!({"apiToken": t, "security": {"lanTrust": "Strict"}}), "strict"),
        (json!({"apiToken": t, "security": {"lanTrust": " restricted "}}), "restricted"),
        (json!({"apiToken": t, "security": {"lanTrust": "strikt"}}), "strict"),
        (json!({"apiToken": t, "security": {"lanTrust": null}}), "strict"),
        (json!({"apiToken": t, "security": "strict"}), "strict"),
        // Ohne Token käme mit `strict` niemand mehr hinein: nur lesen.
        (json!({"security": {"lanTrust": "strikt"}}), "restricted"),
        (json!({"security": {"lanTrust": "open"}}), "open"),
        (json!({}), "open"),
    ]
    .iter()
    .enumerate()
    {
        let l = load(&format!("lan-{i}"), cfg);
        assert_eq!(at(&l, "/security/lanTrust"), *soll, "{cfg}");
        assert!(at(&l, "/security/lanSafeGroups").is_array(), "{cfg}: übrige Vorgaben bleiben");
    }
}

#[test]
fn einspeisegrenze_mit_falscher_art_bleibt_eine_grenze() {
    for (i, (cap, soll)) in [
        (json!({"mode": "Watts", "watts": 600}), "watts"),
        (json!({"mode": "watt", "watts": 600}), "watts"),
        (json!({"mode": "prozent", "percent": 70}), "pct"),
        (json!({"mode": "60"}), "pct60"),
        (json!({"mode": ""}), ""),
        (json!({"mode": "none"}), "none"),
    ]
    .iter()
    .enumerate()
    {
        let l = load(&format!("art-{i}"), &json!({"feedInCap": cap}));
        assert_eq!(at(&l, "/feedInCap/mode"), *soll, "{cap}");
    }
}

#[test]
fn abschnitt_mit_falschem_typ_ist_sichtbar() {
    for k in ["gridConnection", "peakShaving", "feedInCap", "security"] {
        let l = load(&format!("typ-{k}"), &json!({ k: 5 }));
        assert!(at(&l, &format!("/{k}")).is_object(), "{k}");
        assert!(l.warnings.iter().any(|w| w.starts_with(k)), "{k}: {:?}", l.warnings);
    }
}

#[test]
fn speichern_lehnt_ab_und_laesst_die_datei_stehen() {
    let p = dir("ablehnen").join("config.json");
    save_config_file_at(&p, &json!({"peakShaving": {"enabled": true, "gridImportLimitW": 25000}}), NOW).expect("gültig");
    let vorher = std::fs::read(&p).expect("Datei");
    for falsch in [
        json!({"peakShaving": {"enabled": true, "gridImportLimitW": 25}}),
        json!({"gridConnection": {"limitKw": "abc"}}),
        json!({"security": {"lanTrust": "Strict"}}),
        json!({"security": {"lanTrust": null}}),
        json!({"meterPollMs": 1}),
        json!({"httpPort": 70000}),
        json!({"schedule": {"timezone": "Europe/Berln"}}),
        json!({"optimizer": {"batteryStages": [{"id": "a", "startDate": "2026-13-01", "capacityWh": 5000}]}}),
        json!({"userEnergyPricing": {"periods": [{"id": "x", "startDate": "2027-01-01", "endDate": "2027-12-31", "mode": "dynamic", "dynamicComponents": {"vatPct": 19}}]}}),
    ] {
        let e = save_config_file_at(&p, &falsch, NOW + 1).expect_err(&falsch.to_string());
        assert!(e.to_string().contains("nichts gespeichert"), "{e}");
        assert_eq!(std::fs::read(&p).expect("Datei"), vorher, "{falsch}");
    }
    let n = std::fs::read_dir(p.parent().expect("Ordner")).expect("lesen").count();
    assert_eq!(n, 2, "keine Sicherung, keine Teildatei");
}

#[test]
fn umstieg_und_gewollte_aenderungen_werden_nicht_abgelehnt() {
    let p = dir("umstieg").join("config.json");
    for ok in [
        json!({"optimizer": {"eosProxy": {"mode": "remote"}}}),
        json!({"datenspende": {"clientType": "dvhub"}}),
        json!({"epex": {"priceApiUrl": "https://api.dvhub.de"}}),
        json!({"meter": {"host": "x"}, "points": {}, "controlWrite": {}}),
        json!({"manufacturer": "Kein Profil!"}),
        json!({"peakShaving": {"gridImportLimitW": null}, "optimizer": {"maxSocPct": ""}, "victron": {"acPvSource": ""}}),
        json!({"httpsPort": 0, "schedule": {"timezone": ""}, "victron": {"mqtt": {"broker": "mqtt://192.0.2.1:1833"}}}),
        // Wechsel weg vom Festpreis: die Zeitbänder fallen gewollt weg.
        json!({"userEnergyPricing": {"mode": "dynamic", "timeBands": [{"start": "00:00", "end": "05:00", "priceCtKwh": 20}]}}),
    ] {
        save_config_file_at(&p, &ok, NOW).unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
}

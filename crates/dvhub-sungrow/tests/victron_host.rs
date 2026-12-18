//! `victronWallboxBlocked` / `unsupportedProfileIds` gegen Node @84694cce (`services/wallbox/victron-host.js`) mit den
//! mitgelieferten Profilen (`testdata/hersteller`, gleich dem Node-Stand, geprüft per Prüfsumme). Node-Ergebnis (Node 22, 08.12.2026):
//! gesperrt sind alle 19 Profile außer `victron` und `bridge-mqtt`.

use dvhub_sungrow::victron_host::{profile_is_shipped_non_venus, unsupported_profile_ids, victron_wallbox_blocked};
use serde_json::json;
use std::path::PathBuf;

/// Profile aus `testdata/hersteller` plus Node-Liste `hersteller/.shipped-hashes.json` (in `testdata` fehlt sie) in
/// einem eigenen Ordner.
fn hersteller() -> PathBuf {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller");
    let dir = std::env::temp_dir().join(format!("dvhub-p07-hersteller-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    for e in std::fs::read_dir(&src).expect("testdata/hersteller") {
        let p = e.expect("Eintrag").path();
        if p.extension().is_some_and(|x| x == "json") {
            std::fs::copy(&p, dir.join(p.file_name().expect("Name"))).expect("Kopie");
        }
    }
    std::fs::write(dir.join(".shipped-hashes.json"), include_str!("fixtures/shipped-hashes-84694cce.json")).expect("Liste");
    dir
}

#[test]
fn gesperrte_profile_wie_node() {
    let ids = unsupported_profile_ids(&hersteller()).expect("Liste");
    let node = [
        "alphaess-smile",
        "deye-hp3",
        "deye-lp1",
        "deye-lv",
        "dvhub-mqtt",
        "e3dc",
        "foxess-h1",
        "fronius",
        "goodwe-et",
        "growatt-sph",
        "huawei-sun2000",
        "kostal-plenticore",
        "lg-ess-home",
        "sma-speedwire",
        "sofar",
        "solaredge-storedge",
        "solax-g4",
        "solis",
        "sungrow",
    ];
    assert_eq!(ids.iter().map(String::as_str).collect::<Vec<_>>(), node);
    for (id, want) in [
        ("", false),
        ("victron", false),
        ("Victron ", false),
        ("sungrow", true),
        ("bridge-mqtt", false),
        ("dvhub-mqtt", true),
        ("eigenes", false),
        (" SUNGROW", true),
    ] {
        assert_eq!(victron_wallbox_blocked(&json!({ "manufacturer": id }), Some(&ids)), want, "{id:?}");
        assert_eq!(profile_is_shipped_non_venus(id, Some(&ids)), want, "{id:?}");
    }
    assert!(!victron_wallbox_blocked(&json!({}), Some(&ids)), "kein Hersteller");
}

#[test]
fn ohne_liste_alles_ausser_victron_gesperrt() {
    let leer = std::env::temp_dir().join(format!("dvhub-p07-vh-{}", std::process::id()));
    std::fs::create_dir_all(&leer).expect("dir");
    assert_eq!(unsupported_profile_ids(&leer), None);
    std::fs::write(leer.join(".shipped-hashes.json"), r#"{"profiles":{}}"#).expect("w");
    assert_eq!(unsupported_profile_ids(&leer), None, "leere Liste wie fehlende");
    assert!(profile_is_shipped_non_venus("eigenes", None));
    assert!(!profile_is_shipped_non_venus("victron", None));
    assert!(!profile_is_shipped_non_venus("  ", None));
    // Kaputtes Profil zählt als gesperrt.
    std::fs::write(leer.join(".shipped-hashes.json"), r#"{"profiles":{"kaputt.json":"x","bridge-mqtt.json":"y","victron.json":"z"}}"#)
        .expect("w");
    std::fs::write(leer.join("kaputt.json"), "{nicht json").expect("w");
    std::fs::write(leer.join("bridge-mqtt.json"), r#"{"victron":{"transport":"mqtt","mqtt":{"schema":"venus"}}}"#).expect("w");
    let ids = unsupported_profile_ids(&leer).expect("Liste");
    assert_eq!(ids.into_iter().collect::<Vec<_>>(), vec!["kaputt".to_string()]);
    let _ = std::fs::remove_dir_all(&leer);
}

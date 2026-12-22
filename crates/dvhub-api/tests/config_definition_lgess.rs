//! Die LG-Gruppe muss in der Oberfläche erreichbar sein: die Oberfläche zeigt nur Gruppen, die ein Bereich in `groups` oder
//! `advanced` nennt (Codex f71b0f32 P1).
#![allow(clippy::unwrap_used)]

#[test]
fn lg_gruppe_steht_im_bereich_anlage() {
    let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/data/config-definition.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let d = &v["definition"];
    let n = d["fields"].as_array().unwrap().iter().filter(|f| f["group"] == "lgEssHttps").count();
    assert_eq!(n, 6, "sechs LG-Felder");
    let b = d["fields"].as_array().unwrap().iter().find(|f| f["path"] == "lgEss.alleinigerSteuerer").unwrap();
    assert_eq!(b["default"], false);
    assert_eq!(b["label"], "Ich bestätige: Kein anderes Energiemanagement und keine App-Automatik steuert diesen Akku.");
    let plant = d["areas"].as_array().unwrap().iter().find(|a| a["id"] == "plant").unwrap();
    let listed = |k: &str| plant[k].as_array().is_some_and(|g| g.iter().any(|x| x == "lgEssHttps"));
    assert!(listed("groups") || listed("advanced"), "lgEssHttps fehlt im Bereich „plant“");
}

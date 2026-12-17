//! Jede `dvhub-api`-Route steht mit Methode, Pfad, Auth-Klasse, LAN-Gruppe und Pro-Merkmal so in `schema/routes.json`
//! (dieselbe Prüfung wie `dvhub::serve::tests::paket_routen_passen_zum_schema`, aber alle Abweichungen auf einmal).

use dvhub_core::{Ctx, FakeClock, Paths};
use serde_json::Value;
use std::sync::Arc;

#[test]
fn alle_p15_routen_wie_schema() {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/routes.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(p).expect("routes.json")).expect("json");
    let schema = v["routes"].as_array().expect("routes");
    let ctx = Ctx::for_tests(dvhub_core::empty_config("/x/config.json"), Arc::new(FakeClock::new(0)), Paths::for_tests("/x"));
    let mut bad = Vec::new();
    let defs = dvhub_api::routes(&ctx);
    for d in &defs {
        let m = &d.meta;
        let (method, path) = (m.method.to_string(), m.path.as_str().to_string());
        let Some(s) = schema.iter().find(|s| s["method"] == method.as_str() && s["path"] == path.as_str()) else {
            bad.push(format!("{method} {path}: nicht im Schema"));
            continue;
        };
        let want = (s["package"].as_str(), s["auth"].as_str().map(str::to_string), s["lanGroup"].as_str(), s["pro"].as_str());
        let got = (Some(m.package), Some(format!("{:?}", m.auth)), m.lan_group, m.pro);
        if want != got {
            bad.push(format!("{method} {path}: Schema {want:?}, Code {got:?}"));
        }
    }
    let p15 = schema.iter().filter(|s| s["package"] == "P15").count();
    assert_eq!(defs.len(), p15, "Anzahl P15-Routen");
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

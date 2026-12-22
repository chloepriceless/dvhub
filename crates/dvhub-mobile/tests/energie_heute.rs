//! A-P17-20: Node `publisher.js:148–151` veröffentlicht `state.energy.{importWh,exportWh,costEur,revenueEur}` (Tageszähler,
//! `polling.js`). In Rust liegt dieser Zähler in der Scheibe `costs` (`EnergyCosts::summary`); `node_state` muss ihn als
//! `energy` bereitstellen, sonst standen die vier Topics immer auf 0.

use dvhub_core::{Ctx, FakeClock, Paths, Slice};
use serde_json::json;
use std::sync::Arc;

#[test]
fn node_state_energie_aus_den_tageszaehlern() {
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config("/x/config.json"),
        Arc::new(FakeClock::new(1_796_740_632_000)),
        Paths::for_tests("/x/energie-heute"),
    );
    // Vor dem ersten Zählerstand: wie Node der Startzustand 0.
    let s = dvhub_mobile::mqtt_publisher::node_state(&ctx);
    assert_eq!(s["energy"], json!({ "importWh": 0, "exportWh": 0, "costEur": 0, "revenueEur": 0 }));
    ctx.state.writer(Slice::Costs).expect("w").set(json!({
        "day": "2026-12-13", "importWh": 1234.5, "exportWh": 678.25, "importKwh": 1.2345, "exportKwh": 0.6783,
        "costEur": 0.4321, "revenueEur": 0.0567, "netEur": -0.3754, "priceNowCtKwh": 20, "userImportPriceNowCtKwh": 0
    }));
    let s = dvhub_mobile::mqtt_publisher::node_state(&ctx);
    assert_eq!(s["energy"], json!({ "importWh": 1234.5, "exportWh": 678.25, "costEur": 0.4321, "revenueEur": 0.0567 }));
}

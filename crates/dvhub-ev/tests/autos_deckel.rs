//! Summen-Deckel für weitere Autos: Gesamtdeckel minus Leistung der Autos davor; „davor“ steht live in der Config
//! (Umsortieren oder Entfernen eines Eintrags wirkt sofort, nichts bleibt vom Anlegen der Brücke eingefroren).
#![allow(clippy::unwrap_used)]
use dvhub_core::ports::{GridConstraints, GridLimits, VehicleView};
use dvhub_core::{Ctx, Paths, empty_config};
use dvhub_ev::service::{ExtraBridges, runtime_for};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;

struct Grid(f64);
impl GridConstraints for Grid {
    fn limits(&self) -> GridLimits {
        GridLimits::default()
    }
    fn cap_w(&self, id: &str) -> Option<f64> {
        (id == "wallbox").then_some(self.0)
    }
}
struct Lps;
impl VehicleView for Lps {
    fn evcc_loadpoints(&self) -> Option<Value> {
        Some(json!([{"id": 1, "chargePowerW": 3000}, {"id": 2, "chargePowerW": 2000}, {"id": 3, "chargePowerW": 500}]))
    }
}

fn cfg_with(cars: Value) -> Value {
    json!({"optimizer": {"eosOptimizeEv": true, "evEvccLoadpoint": 1, "evCars": cars}})
}

fn publish(ctx: &Ctx, cars: Value) {
    let mut next = (*ctx.config.current()).clone();
    next.raw_config = cfg_with(cars);
    next.effective_config = next.raw_config.clone();
    ctx.config.publish(next);
}

#[tokio::test]
async fn deckel_vorgaenger_stehen_live_in_der_config() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("autos-deckel");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = empty_config(dir.join("config.json"));
    cfg.raw_config = cfg_with(json!([{"loadpoint": 2}, {"loadpoint": 3}]));
    cfg.effective_config = cfg.raw_config.clone();
    let ctx = Ctx::for_tests(cfg, Arc::new(FakeClock::new(1_796_731_200_000)), Paths::for_tests(&dir));
    ctx.ports.grid.install(Arc::new(Grid(11_000.0)));
    ctx.ports.vehicle_view.install(Arc::new(Lps));
    let x = ExtraBridges::new(ctx.clone(), runtime_for(&ctx));
    x.sync();
    // Erstes Auto 3000 W, Auto 2 (Lp 2) 2000 W davor für Auto 3.
    assert_eq!(x.grid_cap_for("ev22"), Some(8_000.0));
    assert_eq!(x.grid_cap_for("ev23"), Some(6_000.0));
    // Umsortiert: Auto an Lp 3 kommt vor Lp 2; die laufenden Brücken folgen ohne Neuanlage.
    publish(&ctx, json!([{"loadpoint": 3}, {"loadpoint": 2}]));
    assert_eq!(x.grid_cap_for("ev23"), Some(8_000.0), "Lp 3 jetzt direkt nach dem ersten Auto");
    assert_eq!(x.grid_cap_for("ev22"), Some(7_500.0), "Lp 2 jetzt hinter Lp 3 (500 W)");
    // Eintrag davor gelöscht: kein Rest seiner Leistung im Deckel.
    publish(&ctx, json!([{"loadpoint": 2}]));
    assert_eq!(x.grid_cap_for("ev22"), Some(8_000.0));
}

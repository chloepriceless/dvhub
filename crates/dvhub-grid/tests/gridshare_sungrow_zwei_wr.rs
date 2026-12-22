//! P04-33: der Netzstrom-Zähler mit zweitem Sungrow-WR. `grid_share_capacity_input` fragt den
//! Sungrow-Teil über den Port `SocHooks` **vor** dem Mehr-GX-Zweig (Node `gridShareCapacityInput`,
//! grid-share-poll.js Z. 82–83: `const sungrow = sungrowSystemCapacityInput(ctx, cfg, main); if (sungrow)
//! return { ...sungrow, floorPct };`): Kapazität = Summe beider Akkus, `socPct` der echte System-SoC aus dem
//! Port, `floorPct` unverändert. Fake ohne Sungrow (`None`, Node Z. 48 `return null`) → der normale
//! (Master-only-) Pfad wie heute. Beleg-Test; die echte Umsetzung liegt in `dvhub-sungrow`
//! (`dvhub_sungrow::planning::SungrowPlanning::system_capacity_input`, siehe tests/planning_system_capacity.rs).

use dvhub_core::ports::SocHooks;
use dvhub_core::ports::control::SystemCapacity;
use dvhub_core::{Ctx, Paths, SystemClock};
use dvhub_grid::grid_share::{CapacityInput, grid_share_capacity_input};
use serde_json::{Value, json};
use std::sync::Arc;

/// Fake mit eingebundenem zweitem WR (`aggregateTelemetry`): liefert wie Node Z. 66
/// `{capacityWh: mainCapWh + secondCap, socPct, capacityMissing: false}` (hier `secondCap` = 5000 Wh).
struct FakeSungrow {
    second_cap: f64,
    soc: f64,
}
impl SocHooks for FakeSungrow {
    fn system_capacity_input(&self, _cfg: &Value, main_cap_wh: f64) -> Option<SystemCapacity> {
        Some(SystemCapacity { capacity_wh: Some(main_cap_wh + self.second_cap), soc_pct: Some(self.soc), capacity_missing: false })
    }
}

/// Fake ohne Sungrow: `None` = wird gerade NICHT aggregiert (Node Z. 48:
/// `if (!resolveSecondInverter(cfg).aggregateTelemetry) return null;`) → Master-only-Pfad.
struct FakeOhneSungrow;
impl SocHooks for FakeOhneSungrow {
    fn system_capacity_input(&self, _cfg: &Value, _main_cap_wh: f64) -> Option<SystemCapacity> {
        None
    }
}

fn ctx_mit(hooks: Arc<dyn SocHooks>) -> Ctx {
    let dir = std::env::temp_dir().join(format!("p04-gs-zwei-wr-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(SystemClock), Paths::for_tests(&dir));
    ctx.ports.soc_hooks.install(hooks);
    ctx
}

fn zustand() -> Value {
    json!({ "victron": { "soc": 42 } })
}

fn konfig() -> Value {
    json!({ "optimizer": { "batteryCapacityWh": 10000, "hardFloorSocPct": 12 } })
}

/// Sungrow-Zweig vor dem Mehr-GX-Zweig: Kapazität = Summe (Main 10000 + Zweit 5000, Node Z. 66), `socPct` aus
/// dem Port (echter System-SoC 66, NICHT `state.victron.soc` = 42, Node Z. 61–62), `floor_pct` unverändert.
#[test]
fn sungrow_zweig_liefert_summe_und_soc_aus_dem_port() {
    let ctx = ctx_mit(Arc::new(FakeSungrow { second_cap: 5000.0, soc: 66.0 }));
    let (state, cfg) = (zustand(), konfig());
    let got = grid_share_capacity_input(&ctx, &state, &cfg);
    // Node Z. 66: `return { capacityWh: mainCapWh + secondCap, socPct, capacityMissing: false };`
    assert_eq!(got.capacity_wh, Some(10000.0 + 5000.0), "Kapazität muss die Summe beider Akkus sein");
    // Node Z. 61–62: `const socPct = finiteOrNullGs(planningSocPct(ctx));` — der echte System-SoC aus dem Port.
    assert_eq!(got.soc_pct, Some(66.0), "socPct muss aus dem Port kommen, nicht aus state.victron.soc");
    assert!(!got.capacity_missing, "beide Kapazitäten gültig → keine fehlende Kapazität");
    // Node Z. 80/83: `floorPct` bleibt der vorher berechnete (hier hardFloor 12), unabhängig davon, welcher
    // Zweig danach greift (Vergleich mit dem Pfad ohne Sungrow).
    let ohne = grid_share_capacity_input(&ctx_mit(Arc::new(FakeOhneSungrow)), &state, &cfg);
    assert_eq!(got.floor_pct, 12.0);
    assert_eq!(got.floor_pct, ohne.floor_pct, "floor_pct darf der Sungrow-Zweig nicht ändern");
}

/// Fake ohne Sungrow (`None`): der Tick verhält sich wie heute — Master-Kapazität aus der Konfig, `socPct` aus
/// `victron.soc`, kein Sungrow-Eingriff, `second_inverter_missing` bleibt die Vorgabe `false`.
#[test]
fn fake_ohne_sungrow_verhalten_wie_heute() {
    let ctx = ctx_mit(Arc::new(FakeOhneSungrow));
    let (state, cfg) = (zustand(), konfig());
    let got = grid_share_capacity_input(&ctx, &state, &cfg);
    // Wie vor P04-33 (Mehr-GX-Zweig): kein zweiter GX eingetragen → Master-only (Node Z. 88–96).
    assert_eq!(got, CapacityInput { capacity_wh: Some(10000.0), soc_pct: Some(42.0), floor_pct: 12.0, capacity_missing: false });
}

/// Ein einzelner Sungrow (kein `aggregateTelemetry`): Ladestand und Entladeboden kommen aus der Sungrow-Planung, sonst
/// bucht der Zähler keine Entladung ab und die Sperre bleibt stehen (Befund P1 18-lesen-sungrow).
#[test]
fn einzelner_sungrow_liefert_ladestand_und_boden_aus_der_planung() {
    struct Einer;
    impl SocHooks for Einer {
        fn planning_soc_pct(&self, _v: &Value) -> Option<Value> {
            Some(json!(37.5))
        }
        fn planning_min_soc_pct(&self, primary: f64) -> f64 {
            primary + 3.0
        }
    }
    let mut cfg = konfig();
    cfg["manufacturer"] = json!("sungrow");
    let got = grid_share_capacity_input(&ctx_mit(Arc::new(Einer)), &zustand(), &cfg);
    assert_eq!(got, CapacityInput { capacity_wh: Some(10000.0), soc_pct: Some(37.5), floor_pct: 15.0, capacity_missing: false });
}

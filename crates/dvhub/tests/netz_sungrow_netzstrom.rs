//! Netzstrom im Akku bei einem einzelnen Sungrow: Kapazität, Ladestand und Entlade-Boden über die echte
//! Sungrow-Planung (Node `gridShareCapacityInput` → `planningMinSocPct`/`planningSocPct`, multi-gx/planning.js:214–275).

use dvhub_core::{Ctx, Paths, SystemClock};
use dvhub_grid::grid_share::{CapacityInput, grid_share_capacity_input};
use serde_json::json;
use std::sync::Arc;

#[test]
fn einzelner_sungrow_nutzt_den_echten_entladeboden() {
    let dir = std::env::temp_dir().join(format!("dvhub-netz-sungrow-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let cfg = json!({"manufacturer": "sungrow", "optimizer": {"batteryCapacityWh": 20000, "hardFloorSocPct": 5}});
    let state = json!({"victron": {"soc": 0, "device": {"minSocPctDevice": 10, "maxSocPctDevice": 100}}});
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.raw_config = cfg.clone();
    lc.effective_config = cfg.clone();
    let ctx = Ctx::for_tests(lc, Arc::new(SystemClock), Paths::for_tests(&dir));
    let (st, c) = (state.clone(), cfg.clone());
    ctx.ports.soc_hooks.install(Arc::new(dvhub_sungrow::planning::SungrowPlanning {
        state: Arc::new(move || st.clone()),
        cfg: Arc::new(move || c.clone()),
        now: Arc::new(|| dvhub_sungrow::planning::Now { wall_ms: 1_796_727_600_000, mono_ms: 0.0 }),
        fallback: None,
    }));
    // Gemeldet 0 % im Fenster 10–100 % = echte 10 %, also genau am Boden: kein entladbarer Inhalt.
    assert_eq!(
        grid_share_capacity_input(&ctx, &state, &cfg),
        CapacityInput { capacity_wh: Some(20_000.0), soc_pct: Some(10.0), floor_pct: 10.0, capacity_missing: false }
    );
}

//! Mehr-GX-Planung (`dvhub_grid::multi_gx_planning`) gegen Node `services/multi-gx/planning.js` @84694cce: 400
//! zufällige Fälle (`tests/data/multi-gx-planning.json`, Werkzeug `tools/mgx-planning-vectors.mjs`, fester Samen).
//! Je Fall `planningCfg`, `planningSocPct`, `planningMinSocPct`, `secondGxMissing`, `followerBatteryForFlow`.
//! Sungrow-Fälle: Rust gibt `None` (Sungrow-Zweig bleibt bei `dvhub-sungrow`, P04-24) und wird übersprungen.

use dvhub_config::js::normalize_numbers;
use dvhub_grid::multi_gx_planning as p;
use serde_json::{Value, json};

const DATA: &str = include_str!("data/multi-gx-planning.json");

#[test]
fn mehr_gx_planung_wie_node() {
    let cases: Vec<Value> = serde_json::from_str(DATA).expect("JSON");
    let (mut n, mut changed, mut sg, mut fails) = (0usize, 0usize, 0usize, Vec::new());
    for (i, c) in cases.iter().enumerate() {
        let (cfg, st, pm) = (&c["cfg"], &c["state"], &c["primaryMin"]);
        if p::is_sungrow(st, Some(cfg)) {
            sg += 1;
            continue;
        }
        n += 1;
        let pc = p::planning_cfg(st, cfg);
        if pc != *cfg {
            changed += 1;
        }
        let flow = p::follower_battery_for_flow(st, Some(cfg), c["now"].as_f64().expect("now"), None)
            .map_or(Value::Null, |(w, s)| json!({"batteryPowerW": w, "socPct": s}));
        let mut got = json!({
            "planningCfg": pc,
            "planningSocPct": p::planning_soc_pct(st, Some(cfg)).expect("kein Sungrow"),
            "planningMinSocPct": p::planning_min_soc_pct(st, Some(cfg), pm).expect("kein Sungrow"),
            "secondGxMissing": p::second_gx_missing(st, Some(cfg)),
            "flow": flow,
        });
        let mut want = json!({"planningCfg": c["planningCfg"], "planningSocPct": c["planningSocPct"],
            "planningMinSocPct": c["planningMinSocPct"], "secondGxMissing": c["secondGxMissing"], "flow": c["flow"]});
        normalize_numbers(&mut got);
        normalize_numbers(&mut want);
        if got != want {
            fails.push(format!("Fall {i}:\n rust {got}\n node {want}"));
        }
    }
    println!("{n} Fälle, {changed} mit geänderter Planung, {sg} Sungrow übersprungen");
    assert!(n >= 300 && changed >= 25);
    assert!(fails.is_empty(), "{} Abweichungen:\n{}", fails.len(), fails.iter().take(4).cloned().collect::<Vec<_>>().join("\n"));
}

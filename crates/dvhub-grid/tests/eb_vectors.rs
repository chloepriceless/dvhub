//! Planungs-Akku der Leitstand-Kachel mit zweiter GX (`multi_gx_planning::energy_balance_battery`, Port
//! `ctx.ports.planning_battery`) gegen Node `energyBalanceBattery` @84694cce: 600 Fälle aus `tools/eb-vectors.mjs`.
//! Sungrow liefert Rust `None`; dort wird nur gezählt.

use dvhub_grid::multi_gx_planning::energy_balance_battery;
use serde_json::{Value, json};

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/eb-vectors.json.gz");

fn opt(v: Option<f64>) -> Value {
    v.map_or(Value::Null, dvhub_config::js::num)
}

#[test]
fn planungs_akku_wie_node() {
    let out = std::process::Command::new("gzip").args(["-dc", DATA]).output().expect("gzip fehlt");
    let cases: Vec<Value> = serde_json::from_slice(&out.stdout).expect("JSON");
    let (mut n, mut sungrow) = (0, 0);
    for (i, c) in cases.iter().enumerate() {
        let got = energy_balance_battery(&c["state"], &c["cfg"]);
        let Some(b) = got else {
            assert_eq!(c["cfg"]["manufacturer"], json!("sungrow"), "Fall {i}: None nur für Sungrow");
            sungrow += 1;
            continue;
        };
        let mut g = json!({"capacityWh": opt(b.capacity_wh), "socPct": opt(b.soc_pct), "minSocPct": opt(b.min_soc_pct)});
        dvhub_config::js::normalize_numbers(&mut g);
        let mut w = c["want"].clone();
        dvhub_config::js::normalize_numbers(&mut w);
        assert_eq!(g, w, "Fall {i}: {}", c["cfg"]);
        n += 1;
    }
    assert_eq!((n, sungrow), (475, 125));
}

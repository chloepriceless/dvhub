//! `GET /api/ev`: `cars` nur mit `optimizer.evCars` (sonst Antwort wie in Node); je Auto Ladepunkt und Stand aus evcc.
#![allow(clippy::unwrap_used)]
use dvhub_core::{Ctx, Paths, empty_config};
use dvhub_ev::routes::get_ev;
use dvhub_ev::service::runtime_for;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;

fn ctx_with(opt: Value, tag: &str) -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-ev-cars-api-{}-{tag}", std::process::id()));
    let mut cfg = empty_config(dir.join("config.json"));
    cfg.raw_config = json!({"optimizer": opt});
    cfg.effective_config = cfg.raw_config.clone();
    Ctx::for_tests(cfg, Arc::new(FakeClock::new(1_796_731_200_000)), Paths::for_tests(&dir))
}

#[tokio::test]
async fn ohne_evcars_kein_cars_schluessel() {
    let ctx = ctx_with(json!({"eosOptimizeEv": true, "evEvccLoadpoint": 1}), "ohne");
    let out = get_ev(&ctx, &runtime_for(&ctx)).await;
    assert!(out.get("cars").is_none(), "{out}");
    assert_eq!(out["ok"], json!(true));
}

#[tokio::test]
async fn mit_evcars_je_auto_ein_eintrag() {
    let ctx = ctx_with(
        json!({"eosOptimizeEv": true, "evEvccLoadpoint": 1, "evCars": [{"loadpoint": 2, "evCapacityWh": 40000, "evMaxChargeW": 7360}]}),
        "mit",
    );
    let out = get_ev(&ctx, &runtime_for(&ctx)).await;
    let cars = out["cars"].as_array().unwrap_or_else(|| panic!("cars fehlt: {out}"));
    assert_eq!(cars.len(), 1);
    assert_eq!(cars[0]["id"], json!("ev22"));
    assert_eq!(cars[0]["loadpoint"], json!(2));
    assert_eq!(cars[0]["capacityWh"], json!(40000));
    assert_eq!(cars[0]["maxChargeW"], json!(7360));
    assert_eq!(cars[0]["registered"], Value::Null, "noch kein Abgleich gelaufen");
}

#[test]
fn evcars_ueberlebt_laden_der_config() {
    // Der echte Lader: unbekannte Schlüssel bleiben (kein Umbau der Config, Rückweg auf 1.0.x unkritisch).
    let dir = std::env::temp_dir().join(format!("dvhub-ev-cars-cfg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("config.json");
    std::fs::write(&p, r#"{"optimizer": {"eosOptimizeEv": true, "evCars": [{"loadpoint": 2, "evMinSocPct": 40}]}}"#).unwrap();
    let loaded = dvhub_config::load::load_config_file_at(&p, 1_796_731_200_000).expect("laden");
    assert_eq!(loaded.effective_config["optimizer"]["evCars"][0]["loadpoint"], json!(2));
    let cars = dvhub_ev::cars::extra_cars(&loaded.effective_config);
    assert_eq!(cars.len(), 1);
    assert_eq!(cars[0].id, "ev22");
    assert_eq!(loaded.raw_config["optimizer"]["evCars"][0]["evMinSocPct"], json!(40), "bleibt beim Speichern erhalten");
}

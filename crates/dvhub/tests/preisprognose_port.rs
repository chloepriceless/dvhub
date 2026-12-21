//! Preisprognose-Port über den echten Dienstweg (`dvhub-prices` → `ctx.ports.price_outlook`): Node `server.js:2334` legt
//! `ctx.priceOutlook` immer an, die EOS-Brücke (`eos-forecast-bridge.js:899–921`) und `/api/eos/plan` lesen ihn.
//! Ohne die Einsetzung in `install_ports` blieb der Port die Null-Attrappe (`no_outlook`/`None`).
//! Der Dienst kommt wie in `serve::package_services` aus `dvhub_prices::services` (das Binary hat keine Bibliothek).
//! Attrappe statt Netz (`ScriptedFetch`), nichts verlässt den Prozess.
#![allow(clippy::unwrap_used)] // Testfälle

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_prices::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_prices::js::{date_parse, iso};
use dvhub_prices::runtime::{PricesRuntime, install};
use serde_json::{Value, json};
use std::sync::Arc;

const T0: &str = "2026-11-11T10:00:00Z";

fn outlook_body(t0: i64) -> Value {
    let hours: Vec<Value> = (1..=60)
        .map(|h| json!({ "ts": iso(t0 + h * 3_600_000), "price_eur_mwh": { "p10": 60.0, "p50": 80.0, "p90": 100.0 }, "lead_days": 1.0 }))
        .collect();
    json!({ "issued_at": iso(t0 - 3_600_000), "bidding_zone": "DE-LU", "hours": hours })
}

#[tokio::test]
async fn dienst_prices_setzt_den_preisprognose_port_ein() {
    let t0 = date_parse(T0).unwrap();
    let dir = std::env::temp_dir().join(format!("dvhub-p14-port-{}", std::process::id()));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = json!({ "epex": { "enabled": true, "priceOutlook": "on" } });
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(t0)), Paths::for_tests(&dir));
    let body = outlook_body(t0);
    let f = Arc::new(ScriptedFetch::new(move |req, _| {
        if req.url.ends_with("/v1/residual-load/outlook") {
            return Ok(Response::json(200, &body));
        }
        Err(FetchError::Network(format!("unerwartet {}", req.url)))
    }));
    install(&ctx, Arc::new(PricesRuntime::new(&ctx, f, None)));
    for s in dvhub_prices::services(&ctx).into_iter().filter(|s| s.name() == "prices") {
        s.start(ctx.clone()).await.unwrap();
    }
    let p = ctx.ports.price_outlook.get();
    let cur = p.current(t0 as f64).await.expect("Dienst vorhanden");
    assert_eq!(cur["status"], "live");
    assert!(cur["outlook"]["hours"].as_array().is_some_and(|h| !h.is_empty()));
    // feste Preise bis +4 h (ab +2 h hinter MIN_REAL_AHEAD), Prognose füllt bis +10 h
    let real: Vec<Value> = (0..16)
        .map(|i| {
            let s = t0 + 2 * 3_600_000 + i * 900_000;
            json!({ "start": iso(s), "end": iso(s + 900_000), "ctKwh": 10.0 })
        })
        .collect();
    let until = (t0 + 10 * 3_600_000) as f64;
    let r = p.fill_price_slots(&real, &cur["outlook"], until, t0 as f64);
    assert_ne!(r["reason"], "no_outlook");
    assert!(r["slots"].as_array().unwrap().len() > real.len(), "Prognose füllt auf: {r}");
    assert_eq!(r["estimate"]["priceSource"].as_str().unwrap_or("residual_load"), "residual_load");
    let epex: Vec<Value> =
        real.iter().map(|s| json!({ "ts": date_parse(s["start"].as_str().unwrap()).unwrap(), "ct_kwh": 10.0 })).collect();
    assert!(p.horizon_outlook_end_ms(Some(&json!(epex)), t0 as f64).is_some());
}

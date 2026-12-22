//! O3-6 (Review 21.12.2026, A-P14-27): Preise außerhalb der Grenzen des Day-Ahead-Markts übernimmt die Box aus keiner
//! Quelle; die Viertelstunde bleibt eine Lücke und wird gemeldet. Davor lief 99 999 €/MWh bis in Automatik und Kosten.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::ports::{DAY_AHEAD_MAX_EUR_MWH, DAY_AHEAD_MIN_EUR_MWH};
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_prices::common::TpResult;
use dvhub_prices::epex_fetch::LuoxDayAhead;
use dvhub_prices::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_prices::js::{date_parse, iso};
use dvhub_prices::runtime::{PricesRuntime, install};
use serde_json::{Value, json};
use std::sync::Arc;

/// 21.12.2026 00:00 Berlin.
const DAY: &str = "2026-12-20T23:00:00Z";

fn slot(i: i64) -> i64 {
    date_parse(DAY).unwrap() + i * 900_000
}

/// Heutiger Tag: 50 €/MWh, dazu die Grenzen selbst (gültig) und vier unmögliche Werte.
fn price(i: i64) -> f64 {
    match i {
        10 => DAY_AHEAD_MIN_EUR_MWH,
        11 => DAY_AHEAD_MAX_EUR_MWH,
        20 => DAY_AHEAD_MIN_EUR_MWH - 0.01,
        21 => DAY_AHEAD_MAX_EUR_MWH + 0.01,
        22 => 99_999.0,
        23 => -99_999.0,
        _ => 50.0,
    }
}

struct Luox;
#[async_trait]
impl LuoxDayAhead for Luox {
    async fn fetch_day_ahead_rows(&self) -> TpResult<Vec<(i64, f64)>> {
        Ok((0..96).map(|i| (slot(i), price(i))).collect())
    }
}

#[tokio::test]
async fn unmoegliche_preise_bleiben_eine_luecke() {
    for source in ["dvhub", "energy_charts", "luox"] {
        let dir = std::env::temp_dir().join(format!("dvhub-preisgrenzen-{}-{source}", std::process::id()));
        let mut c = dvhub_core::empty_config(dir.join("config.json"));
        c.effective_config =
            json!({"epex": {"enabled": true, "bzn": "DE-LU", "priceSource": source}, "schedule": {"timezone": "Europe/Berlin"}});
        let clock = Arc::new(FakeClock::new(slot(40)));
        let ctx = Ctx::for_tests(c, clock.clone(), Paths::for_tests(dir));
        let fetch = Arc::new(ScriptedFetch::new(move |req, _| {
            // Nur die geprüfte Quelle antwortet, damit keine andere den Tag ersetzt.
            let dvhub = req.url.contains("dvhub.online");
            match (source, dvhub) {
                ("dvhub", true) => {
                    let rows: Vec<Value> = (0..96).map(|i| json!({"ts": iso(slot(i)), "price": price(i)})).collect();
                    Ok(Response::json(200, &json!({ "data": rows })))
                }
                ("energy_charts", false) => {
                    let (t, p): (Vec<i64>, Vec<f64>) = (0..96).map(|i| (slot(i) / 1000, price(i))).unzip();
                    Ok(Response::json(200, &json!({"unix_seconds": t, "price": p})))
                }
                _ => Err(FetchError::Network("weg".into())),
            }
        }));
        let rt = Arc::new(PricesRuntime::new(&ctx, fetch, None));
        install(&ctx, rt.clone());
        rt.epex.set_luox(Arc::new(Luox));
        rt.epex.fetch_epex_day().await;
        let state = rt.epex.state();
        assert_eq!(state["activeSource"], json!(source));
        let got: Vec<i64> = state["data"].as_array().unwrap().iter().map(|r| (r["ts"].as_i64().unwrap() - slot(0)) / 900_000).collect();
        let want: Vec<i64> = (0..96).filter(|i| !(20..24).contains(i)).collect();
        assert_eq!(got, want, "{source}: genau die vier unmöglichen fehlen, die Grenzwerte gelten");
        // Gemeldet einmal, nicht bei jedem Abruf.
        clock.advance(3_600_000);
        rt.epex.fetch_epex_day().await;
        let events: Vec<_> = ctx.events.recent(100).into_iter().filter(|e| e.event == "epex_price_impossible").collect();
        assert_eq!(events.len(), 1, "{source}");
        assert_eq!((&events[0].details["source"], &events[0].details["slots"]), (&json!(source), &json!(4)));
    }
}

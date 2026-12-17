//! Golden-Vektoren (Node 84694cce) der reinen Grundfunktionen: wirksame PV-Größe, Nebel-Korrektur.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::{effective_pv as ep, fog_correction, js};
use serde_json::{Value, json};
use support::*;

/// Argument als Wert (`undefined` → `null`, `undefined` in Feldern entfernt).
fn a(v: &dvhub_vectors::Vector, i: usize) -> Value {
    arg(v, i).map_or(Value::Null, strip_undefined)
}

fn opt_num(x: Option<f64>) -> Value {
    x.map_or(Value::Null, js::jnum)
}

const EP: &str = "services/forecast/effective-pv.js";

#[test]
fn wirksame_pv_groesse() {
    replay(EP, "effectivePvKwp", 40, |v| ok(opt_num(ep::effective_pv_kwp(&a(v, 0)))));
    replay(EP, "plantSizeKwp", 60, |v| ok(opt_num(ep::plant_size_kwp(&a(v, 0)))));
    replay(EP, "plantBaseKwp", 30, |v| ok(opt_num(ep::plant_base_kwp(&a(v, 0)))));
    replay(EP, "secondInverterPvKwp", 1, |v| ok(js::jnum(ep::second_inverter_pv_kwp(&a(v, 0)))));
    replay(EP, "stringsCoverWholePlant", 5, |v| ok(json!(ep::strings_cover_whole_plant(&a(v, 0)))));
    replay(EP, "premiumKwpOf", 3, |v| {
        let p = a(v, 0);
        ok(ep::premium_kwp_of(Some(&p)).cloned().unwrap_or(Value::Null))
    });
    replay(EP, "premiumPlantsKwp", 3, |v| ok(js::jnum(ep::premium_plants_kwp(Some(&a(v, 0))))));
    replay(EP, "forecastPlants", 10, |v| ok(Value::Array(ep::forecast_plants(&a(v, 0)))));
}

#[test]
fn nebel_korrektur() {
    replay("services/forecast/fog-correction.js", "applyFogCorrection", 13, |v| {
        let p = dvhub_vectors::as_f64(&a(v, 0)).unwrap_or(f64::NAN);
        let vis = arg(v, 1).and_then(dvhub_vectors::as_f64);
        let hum = arg(v, 2).map_or(f64::NAN, |h| dvhub_vectors::as_f64(h).unwrap_or_else(|| js::number(Some(h))));
        let (w, f) = fog_correction::apply_fog_correction(p, vis, hum);
        ok(json!({ "correctedW": js::jnum(w), "fogFactor": js::jnum(f) }))
    });
}

#[test]
fn ensemble() {
    use dvhub_forecast::ensemble as en;
    const M: &str = "services/forecast/ensemble.js";
    replay(M, "computeWeights", 5, |v| ok(Value::Object(en::compute_weights(arg(v, 0)))));
    replay(M, "mergeForecasts", 14, |v| ok(Value::Array(en::merge_forecasts(arg(v, 0), arg(v, 1)))));
    replay(M, "resampleTo15min", 18, |v| ok(Value::Array(en::resample_to_15min(arg(v, 0)))));
}

#[test]
fn sonnenzeiten_wie_node() {
    use dvhub_forecast::sun_times_compute as sc;
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/forecast/fixtures/sun-times-node.json");
    let fx: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    let mut n = 0;
    for (name, loc) in fx.as_object().unwrap().iter().filter(|(k, _)| *k != "einzel") {
        let got = sc::build_sun_times_year_cache(
            loc["year"].as_i64().unwrap(),
            loc["latitude"].as_f64().unwrap(),
            loc["longitude"].as_f64().unwrap(),
        );
        assert_eq!(Value::Object(got), loc["cache"], "{name}");
        n += loc["cache"].as_object().unwrap().len();
    }
    for e in fx["einzel"].as_array().unwrap() {
        let a = &e["args"];
        let s = sc::compute_sunrise_sunset(
            a["year"].as_i64().unwrap(),
            a["month"].as_i64().unwrap(),
            a["day"].as_i64().unwrap(),
            a["latitude"].as_f64().unwrap(),
            a["longitude"].as_f64().unwrap(),
        );
        assert_eq!(s.to_json(), e["result"]);
    }
    assert!(n > 1400);
    // Zwischenspeicher
    use dvhub_forecast::sun_times_cache as cache;
    const C: &str = "sun-times-cache.js";
    replay(C, "buildSunTimesCacheKey", 1, |v| {
        let o = arg(v, 0);
        ok(json!(cache::build_sun_times_cache_key(opt(o, "latitude"), opt(o, "longitude"), opt(o, "year"))))
    });
    replay(C, "readSunTimesForDate", 5, |v| {
        let o = arg(v, 0);
        ok(cache::read_sun_times_for_date(opt(o, "cache"), &js::to_js_string(opt(o, "dateKey"))))
    });
    replay(C, "isSunTimesCacheStale", 1, |v| {
        let o = arg(v, 0);
        ok(json!(cache::is_sun_times_cache_stale(
            opt(o, "cachedLocation"),
            opt(o, "requestedLocation"),
            opt(o, "cachedYear"),
            opt(o, "requestedYear")
        )))
    });
}

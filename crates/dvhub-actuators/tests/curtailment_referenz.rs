//! Abregelungs-Rechnung gegen Referenzwerte aus Node @84694cce (`services/curtailment/*.js`, erzeugt im
//! Wegwerf-Worktree mit einem Skript): 40 Tage synthetische Messwerte (GHI aus zwei Quellen und feinen
//! Messungen, PV mit Doppelzeilen, Preise mit negativen Stunden), beide Quellen-Rangfolgen, Rückfall-Stufe.
#![allow(clippy::unwrap_used)]

use dvhub_actuators::curtailment::{self as c, GhiRow};
use dvhub_actuators::curtailment_calibration::{self as cal, Bin, CalOpts, OrdMap, Pt};
use dvhub_actuators::curtailment_solar_position as sp;
use serde_json::Value;

fn data() -> Value {
    serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/curtailment-referenz.json")).unwrap())
        .unwrap()
}

/// `YYYY-MM-DDTHH:MM:SS.sssZ` (Node `toISOString`) → ms.
fn iso(v: &Value) -> f64 {
    let s = v.as_str().unwrap();
    let n = |a: usize, b: usize| s[a..b].parse::<i64>().unwrap();
    let days = dvhub_types::tz::days_from_civil(n(0, 4), n(5, 7) as u32, n(8, 10) as u32);
    (days * 86_400_000 + n(11, 13) * 3_600_000 + n(14, 16) * 60_000 + n(17, 19) * 1000 + n(20, 23)) as f64
}

fn close(a: f64, b: f64, what: &str) {
    assert!((a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0), "{what}: Rust {a} ≠ Node {b}");
}

#[test]
fn sonnenhoehe_und_baender_wie_node() {
    let d = data();
    for e in d["elev"].as_array().unwrap() {
        let r = sp::solar_elevation_deg(e["lat"].as_f64().unwrap(), e["lon"].as_f64().unwrap(), e["t"].as_f64().unwrap());
        close(r, e["e"].as_f64().unwrap(), "Sonnenhöhe");
        assert_eq!(i64::from(sp::elevation_band(r)), e["band"].as_i64().unwrap());
    }
    let m: Vec<f64> = d["median"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
    assert_eq!(cal::median(&[3.0, 1.0, 2.0]), m[0]);
    assert_eq!(cal::median(&[4.0, 1.0, 3.0, 2.0]), m[1]);
    assert_eq!(cal::percentile(&[5.0, 1.0, 4.0, 2.0, 3.0], 0.99), m[2]);
    assert_eq!(cal::percentile(&[5.0, 1.0, 4.0, 2.0, 3.0], 0.5), m[3]);
    let pts: Vec<Pt> = d["zero"]["pts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| Pt { ts: p["ts"].as_f64().unwrap(), x: p["x"].as_f64().unwrap(), y: p["y"].as_f64().unwrap() })
        .collect();
    let f = cal::fit_zero_intercept(&pts);
    close(f.slope.unwrap(), d["zero"]["fit"]["slope"].as_f64().unwrap(), "Nullpunkt-Steigung");
    assert_eq!(f.n as u64, d["zero"]["fit"]["n"].as_u64().unwrap(), "Ausreißer entfernt");
    close(cal::estimate_would_have_w(800.0, 0.8, 24.2, Some(30.0), Some(15000.0)).unwrap(), d["would"][0].as_f64().unwrap(), "Kappung");
    close(cal::estimate_would_have_w(800.0, 0.8, 24.2, None, None).unwrap(), d["would"][1].as_f64().unwrap(), "ohne Temperatur");
    let rows = vec![
        c::BinRow { inputs_hash: Some("a".into()), updated_at_ms: Some(1.0) },
        c::BinRow { inputs_hash: Some("b".into()), updated_at_ms: Some(3.0) },
        c::BinRow { inputs_hash: Some("b".into()), updated_at_ms: Some(2.0) },
    ];
    assert_eq!(c::latest_generation_bins(&rows), vec![1, 2]);
    assert_eq!(d["latest"].as_array().unwrap().len(), 2);
}

#[test]
fn kalibrierung_und_abregelung_wie_node() {
    let d = data();
    let (lat, lon, kwp) = (d["lat"].as_f64().unwrap(), d["lon"].as_f64().unwrap(), d["kWp"].as_f64().unwrap());
    let opt = |v: &Value| v.as_f64();
    let ghi_rows: Vec<GhiRow> = d["ghiRows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| GhiRow {
            ts: iso(&r["ts_utc"]),
            ghi: opt(&r["ghi_wm2"]),
            temp: opt(&r["temperature_c"]),
            source: r["source"].as_str().unwrap().into(),
            resolution_seconds: opt(&r["resolution_seconds"]),
        })
        .collect();
    let pv: Vec<(f64, f64)> =
        d["pvRows"].as_array().unwrap().iter().map(|r| (iso(&r["slot_start_utc"]), r["value_num"].as_f64().unwrap())).collect();
    let price: Vec<(f64, f64)> =
        d["priceRows"].as_array().unwrap().iter().map(|r| (iso(&r["ts_utc"]), r["value_num"].as_f64().unwrap())).collect();
    for primary in ["measured", "archive"] {
        let want = &d["results"][primary];
        let g = c::build_ghi_index(&ghi_rows, primary);
        assert_eq!(g.by_hour.len() as u64, want["byHour"].as_u64().unwrap(), "{primary}: Stunden");
        assert_eq!(g.by_slot.len() as u64, want["bySlot"].as_u64().unwrap(), "{primary}: Viertelstunden");
        let dirty = c::build_dirty_days(&price);
        let mut dv: Vec<String> = dirty.iter().cloned().collect();
        dv.sort();
        let wd: Vec<String> = want["dirty"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
        assert_eq!(dv, wd, "{primary}: schmutzige Tage");
        let actual = c::build_actual_by_ts(&pv);
        assert_eq!(actual.len() as u64, want["actualN"].as_u64().unwrap());
        let samples = c::build_samples(&actual, &g, &dirty, kwp, lat, lon);
        assert_eq!(samples.len() as u64, want["samplesN"].as_u64().unwrap(), "{primary}: Proben");
        for (s, w) in samples.iter().zip(want["samplesHead"].as_array().unwrap()) {
            assert_eq!(s.ts, w["ts"].as_f64().unwrap());
            assert_eq!(s.ghi, w["ghi"].as_f64().unwrap());
            assert_eq!(i64::from(s.elev_band), w["elevBand"].as_i64().unwrap());
            assert_eq!(u64::from(s.month), w["month"].as_u64().unwrap());
            close(s.actual_w, w["actualW"].as_f64().unwrap(), "actualW");
        }
        close(samples.iter().map(|s| s.actual_w).sum(), want["sumActualW"].as_f64().unwrap(), "Summe actualW");
        let fit = cal::calibrate(&samples, CalOpts::default());
        let wb = want["bins"].as_array().unwrap();
        assert_eq!(fit.bins.len(), wb.len(), "{primary}: Bins");
        for ((k, b), w) in fit.bins.entries.iter().zip(wb) {
            assert_eq!(k, w["k"].as_str().unwrap(), "Reihenfolge der Bins");
            close(b.slope.unwrap(), w["slope"].as_f64().unwrap(), k);
            assert_eq!(b.n as u64, w["n"].as_u64().unwrap(), "{k}: n");
            assert_eq!(b.trusted, w["trusted"].as_bool().unwrap(), "{k}: vertraut");
        }
        let pac = fit.p_ac_rated_by_array.get("total").copied();
        close(pac.unwrap(), want["pAc"].as_f64().unwrap(), "P_ac");
        assert_eq!(c::calibration_inputs_hash(&serde_json::json!(kwp), &samples), want["hash"].as_str().unwrap(), "{primary}: Kennung");
        let r = c::compute_curtailment(&price, &actual, &g, &fit.bins, pac, kwp, lat, lon);
        let wc = &want["curtailment"];
        assert_eq!(r.curtailed_kwh, wc["curtailedKwh"].as_f64().unwrap(), "{primary}: abgeregelt");
        assert_eq!(r.expected_kwh, wc["expectedKwh"].as_f64().unwrap());
        assert_eq!(u64::from(r.neg_slots), wc["negSlots"].as_u64().unwrap());
        assert_eq!(u64::from(r.computed_slots), wc["computedSlots"].as_u64().unwrap());
        // Rückfall-Stufe: jeder dritte Bin fehlt, der erste verbleibende ist nicht vertraut.
        let mut bins2: OrdMap<Bin> = OrdMap::default();
        let keys: Vec<&str> = want["fallbackKeys"].as_array().unwrap().iter().map(|k| k.as_str().unwrap()).collect();
        for (i, k) in keys.iter().enumerate() {
            let mut b = fit.bins.get(k).unwrap().clone();
            if i == 0 {
                b.trusted = false;
            }
            bins2.insert(k, b);
        }
        let r = c::compute_curtailment(&price, &actual, &g, &bins2, pac, kwp, lat, lon);
        let wf = &want["curtailmentFallback"];
        assert_eq!(r.curtailed_kwh, wf["curtailedKwh"].as_f64().unwrap(), "{primary}: Rückfall abgeregelt");
        assert_eq!(u64::from(r.fallback_slots), wf["fallbackSlots"].as_u64().unwrap());
        assert_eq!(u64::from(r.computed_slots), wf["computedSlots"].as_u64().unwrap());
    }
}

//! Karten Sankey, Tagesprofil, Stapel, Heatmap (`aggregator.js` 1126–1570).

use super::{
    BRow, CardResult, VizAggregator, berlin_midnight_utc_ms, berlin_parts, bucket_labels_for_view, bucket_series_by_hour,
    bucket_series_kwh, nums, resolve_range, round3, utc_parts, validate,
};
use crate::api::ApiResponse;
use crate::jsv::{self, jn};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

const DAY_MS: i64 = 86_400_000;
pub(crate) const PRICE_SERIES_KEY: &str = "price_ct_kwh";

impl VizAggregator {
    pub(crate) async fn get_sankey(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        let key = format!("sankey:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let interval = if view == "day" { "15 minutes" } else { "1 hour" };
        let rows = match self.fetch_bucketed_energy_slots(&super::FLOW_SERIES_KEYS, &start, &end, view, Some(interval)).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_sankey_error", &e, view, date),
        };
        let f = super::decompose_energy_flows(&rows, self.grid_charge_allowed());
        let pv_kwh = f.total_pv;
        let eigen = f.pv_to_load + f.battery_to_load + f.second_battery_to_load + f.grid_to_load;
        let einsp = f.pv_to_export + f.battery_to_export + f.second_battery_to_export;
        let all = [
            ("PV", "Eigenverbrauch", f.pv_to_load),
            ("PV", "Akku-Laden", f.pv_to_battery),
            ("PV", "Einspeisung", f.pv_to_export),
            ("Netzbezug", "Eigenverbrauch", f.grid_to_load),
            ("Netzbezug", "Akku-Laden", f.grid_to_battery),
            ("Akku-Entladen", "Eigenverbrauch", f.battery_to_load),
            ("Akku-Entladen", "Einspeisung", f.battery_to_export),
            ("PV", "Akku 2-Laden", f.pv_to_second_battery),
            ("Netzbezug", "Akku 2-Laden", f.grid_to_second_battery),
            ("Akku 2-Entladen", "Eigenverbrauch", f.second_battery_to_load),
            ("Akku 2-Entladen", "Einspeisung", f.second_battery_to_export),
            ("Akku-Entladen", "Akku 2-Laden", f.battery_to_second_battery),
            ("Akku 2-Entladen", "Akku-Laden", f.second_battery_to_battery),
        ];
        let flows: Vec<Value> = all
            .iter()
            .map(|(a, b, v)| (a, b, round3(*v)))
            .filter(|(_, _, v)| *v > 0.01)
            .map(|(a, b, v)| json!({ "from": a, "to": b, "flow": jn(v) }))
            .collect();
        let r = |x: f64| jn(round3(x));
        let breakdown = json!({
            "pvToLoad": r(f.pv_to_load),
            "pvToBattery": r(f.pv_to_battery),
            "pvToExport": r(f.pv_to_export),
            "gridToLoad": r(f.grid_to_load),
            "gridToBattery": r(f.grid_to_battery),
            "batteryToLoad": r(f.battery_to_load),
            "batteryToExport": r(f.battery_to_export),
            "pvToSecondBattery": r(f.pv_to_second_battery),
            "gridToSecondBattery": r(f.grid_to_second_battery),
            "secondBatteryToLoad": r(f.second_battery_to_load),
            "secondBatteryToExport": r(f.second_battery_to_export),
            "batteryToSecondBattery": r(f.battery_to_second_battery),
            "secondBatteryToBattery": r(f.second_battery_to_battery),
        });
        let payload = self.payload(
            "sankey",
            view,
            date,
            vec![
                ("flows", Value::Array(flows)),
                ("breakdown", breakdown),
                ("totals", json!({ "pvKwh": r(pv_kwh), "eigenverbrauchKwh": r(eigen), "einspeisungKwh": r(einsp) })),
            ],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_day_profile(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        if view != "day" {
            return ApiResponse::err(400, "view not supported (day-profile is day-only)");
        }
        let key = format!("day-profile:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let rows = match self.fetch_bucketed_energy_slots(&["pv_total_w", "load_power_w"], &start, &end, view, None).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_day_profile_error", &e, view, date),
        };
        let payload = self.payload(
            "day-profile",
            view,
            date,
            vec![
                ("hours", json!(24)),
                ("pv", bucket_series_by_hour(&rows, "pv_total_w")),
                ("load", bucket_series_by_hour(&rows, "load_power_w")),
            ],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_stack(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        let key = format!("stack:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let keys = [
            "pv_total_w",
            "battery_discharge_w",
            "grid_import_w",
            "load_power_w",
            "second_battery_discharge_w",
            "battery_to_second_battery_w",
            "second_battery_to_battery_w",
        ];
        let rows = match self.fetch_bucketed_energy_slots(&keys, &start, &end, view, None).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_stack_error", &e, view, date),
        };
        let series =
            |k: &str| -> Vec<f64> { if view == "all" { sum_by_year(&rows, k).1 } else { bucket_series_kwh(&rows, k, view, &start) } };
        let pv = series("pv_total_w");
        let d1 = series("battery_discharge_w");
        let d2 = series("second_battery_discharge_w");
        let t12 = series("battery_to_second_battery_w");
        let t21 = series("second_battery_to_battery_w");
        let grid = series("grid_import_w");
        let load = series("load_power_w");
        let labels: Vec<String> = if view == "all" {
            sum_by_year(&rows, "").0.iter().map(ToString::to_string).collect()
        } else {
            bucket_labels_for_view(view, &start)
        };
        let at = |v: &[f64], i: usize| v.get(i).copied().unwrap_or(0.0);
        let second_net: Vec<f64> = d2.iter().enumerate().map(|(i, &x)| 0f64.max(x - at(&t21, i).min(x))).collect();
        let discharge: Vec<f64> = d1
            .iter()
            .enumerate()
            .map(|(i, &x)| {
                let t = at(&t12, i).min(x);
                round3(0f64.max(x - t) + at(&second_net, i))
            })
            .collect();
        let pv_direct: Vec<f64> = pv.iter().enumerate().map(|(i, &x)| round3(x.min(at(&load, i)))).collect();
        let payload = self.payload(
            "stack",
            view,
            date,
            vec![
                ("buckets", json!(labels.len())),
                ("bucketLabels", json!(labels)),
                ("pvDirectKwh", nums(&pv_direct)),
                ("batteryDischargeKwh", nums(&discharge)),
                ("secondBatteryDischargeKwh", nums(&second_net.iter().map(|x| round3(*x)).collect::<Vec<_>>())),
                ("gridImportKwh", nums(&grid)),
                ("loadKwh", nums(&load)),
            ],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_heatmap(self: &Arc<Self>, view: Option<&str>, date: Option<&str>, granularity: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        if view == "day" || view == "all" {
            return ApiResponse::err(400, "view not supported (heatmap is week|month|year only)");
        }
        let gran = if granularity == Some("15min") { "15min" } else { "1h" };
        let key = format!("heatmap:{view}:{date}:{gran}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (ay, am, ad) = jsv::parse_date_only(date).unwrap_or((1970, 1, 1));
        let (am, ad) = (i64::from(am), i64::from(ad));
        let (start_ms, end_ms) = match view {
            "week" => {
                let s = jsv::date_utc_ms(ay, am, ad) - 6 * DAY_MS;
                let e = jsv::date_utc_ms(ay, am, ad) + DAY_MS;
                let (sy, sm, sd, _, _) = utc_parts(s);
                let (ey, em, ed, _, _) = utc_parts(e);
                (berlin_midnight_utc_ms(sy, i64::from(sm) + 1, i64::from(sd)), berlin_midnight_utc_ms(ey, i64::from(em) + 1, i64::from(ed)))
            }
            "month" => (berlin_midnight_utc_ms(ay, am, 1), berlin_midnight_utc_ms(ay, am + 1, 1)),
            _ => (berlin_midnight_utc_ms(ay, 1, 1), berlin_midnight_utc_ms(ay + 1, 1, 1)),
        };
        let (start, end) = (jsv::iso(start_ms), jsv::iso(end_ms));
        let fine = gran == "15min" && (view == "week" || view == "month");
        let interval = fine.then_some("15 minutes");
        let pv_rows = match self.fetch_bucketed_energy_slots(&["pv_total_w"], &start, &end, view, interval).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_heatmap_error", &e, view, date),
        };
        let price_interval = if view == "year" { Some("1 hour") } else { interval };
        let price_rows = match self.fetch_bucketed(&[PRICE_SERIES_KEY], &start, &end, view, &[PRICE_SERIES_KEY], price_interval).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_heatmap_error", &e, view, date),
        };
        let rows: Vec<&BRow> = pv_rows.iter().chain(price_rows.iter()).collect();
        let mut domain_max = 0.0f64;
        let mut matrix = Vec::new();
        let (x_labels, y_labels): (Vec<String>, Vec<String>);
        // Zellen: kWh und Preis-Summe/Anzahl je Schlüssel.
        let mut cells: HashMap<String, f64> = HashMap::new();
        let mut price_cells: HashMap<String, (f64, u32)> = HashMap::new();
        let mut add = |k: String, r: &BRow| {
            if r.key == PRICE_SERIES_KEY {
                if r.value.is_finite() {
                    let pc = price_cells.entry(k).or_insert((0.0, 0));
                    pc.0 += r.value;
                    pc.1 += 1;
                }
                return;
            }
            if r.key != "pv_total_w" {
                return;
            }
            if let Some(kwh) = r.kwh() {
                *cells.entry(k).or_insert(0.0) += kwh;
            }
        };
        if view == "week" || view == "month" {
            let mut xs = Vec::new();
            let (sy, sm, sd, _) = berlin_parts(start_ms);
            let mut cur = jsv::date_utc_ms(sy, i64::from(sm), i64::from(sd)) + 12 * 3_600_000;
            loop {
                let (cy, cm, cd, _) = berlin_parts(cur);
                if berlin_midnight_utc_ms(cy, i64::from(cm), i64::from(cd)) >= end_ms {
                    break;
                }
                xs.push(format!("{cy:04}-{cm:02}-{cd:02}"));
                cur += DAY_MS;
            }
            let slots = if gran == "15min" { 96 } else { 24 };
            let ys: Vec<String> = if gran == "15min" {
                (0..96).map(|i| format!("{:02}:{:02}", i / 4, (i % 4) * 15)).collect()
            } else {
                (0..24).map(|h| format!("{h:02}")).collect()
            };
            for r in &rows {
                let (y, m, d, h, mi) = jsv::local_parts(r.ts_ms());
                let slot = if gran == "15min" { h * 4 + mi / 15 } else { h };
                add(format!("{y:04}-{m:02}-{d:02}:{slot}"), r);
            }
            for x in &xs {
                for (y, yl) in ys.iter().enumerate().take(slots) {
                    let k = format!("{x}:{y}");
                    let v = round3(cells.get(&k).copied().unwrap_or(0.0));
                    if v > domain_max {
                        domain_max = v;
                    }
                    let neg = price_cells.get(&k).is_some_and(|(s, c)| *c > 0 && s / f64::from(*c) < 0.0);
                    matrix.push(json!({ "x": x, "y": yl, "v": jn(v), "neg": neg }));
                }
            }
            (x_labels, y_labels) = (xs, ys);
        } else {
            let xs = bucket_labels_for_view("year", &jsv::iso(jsv::date_utc_ms(ay, 1, 1)));
            let ys: Vec<String> = (1..=31).map(|d| format!("{d:02}")).collect();
            let (start_y, start_m1, ..) = berlin_parts(start_ms);
            let start_m = i64::from(start_m1) - 1;
            for r in &rows {
                let (y, m, d, _) = berlin_parts(r.ts_ms());
                let month_idx = (y - start_y) * 12 + (i64::from(m) - 1 - start_m);
                if !(0..=11).contains(&month_idx) {
                    continue;
                }
                add(format!("{month_idx}:{d}"), r);
            }
            for (m, xl) in xs.iter().enumerate().take(12) {
                for d in 1..=31usize {
                    let k = format!("{m}:{d}");
                    let v = round3(cells.get(&k).copied().unwrap_or(0.0));
                    if v > domain_max {
                        domain_max = v;
                    }
                    let neg = price_cells.get(&k).is_some_and(|(s, c)| *c > 0 && s / f64::from(*c) < 0.0);
                    matrix.push(json!({ "x": xl, "y": ys[d - 1], "v": jn(v), "neg": neg }));
                }
            }
            (x_labels, y_labels) = (xs, ys);
        }
        let payload = self.payload(
            "heatmap",
            view,
            date,
            vec![
                ("granularity", json!(gran)),
                ("xLabels", json!(x_labels)),
                ("yLabels", json!(y_labels)),
                ("matrix", Value::Array(matrix)),
                ("domain", json!({ "min": 0, "max": jn(round3(domain_max)), "unit": "kWh" })),
            ],
        );
        self.done(&key, payload)
    }
}

/// „Alle“: Jahre aus den Zeilen (sortiert) und kWh je Jahr für Reihe `k` (gerundet).
pub(crate) fn sum_by_year(rows: &[BRow], k: &str) -> (Vec<i64>, Vec<f64>) {
    let mut years: Vec<i64> = rows.iter().map(|r| utc_parts(r.ts_ms()).0).collect();
    years.sort_unstable();
    years.dedup();
    let mut out = vec![0.0f64; years.len()];
    for r in rows.iter().filter(|r| r.key == k) {
        let Some(kwh) = r.kwh() else { continue };
        if let Ok(i) = years.binary_search(&utc_parts(r.ts_ms()).0) {
            out[i] += kwh;
        }
    }
    (years, out.into_iter().map(round3).collect())
}

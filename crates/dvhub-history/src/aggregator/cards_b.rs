//! Karten Ledger, Autarkie-Kalender, Ring, Dauerlinie (`aggregator.js` 1572–1994).

use super::cards_a::PRICE_SERIES_KEY;
use super::{
    BRow, CardResult, DOW_DE_SHORT, Flows, VizAggregator, berlin_parts, decompose_energy_flows, resolve_range, round1, round3, utc_parts,
    validate,
};
use crate::api::ApiResponse;
use crate::jsv::{self, jn};
use dvhub_types::js::math_round;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const DAY_MS: i64 = 86_400_000;
static THRESHOLDS_DEFAULT_LOGGED: AtomicBool = AtomicBool::new(false);

/// `priceRowsSql()`.
pub(crate) fn price_rows_sql() -> String {
    format!(
        "
      SELECT value_num AS price_ct_kwh, resolution_seconds
      FROM timeseries_samples
      WHERE series_key = '{PRICE_SERIES_KEY}'
        AND value_num IS NOT NULL
        AND ts_utc >= $1::timestamptz
        AND ts_utc <  $2::timestamptz
      ORDER BY value_num DESC
    "
    )
}

/// Summe der Dauer (Stunden) der Zeilen, deren Preis `pred` erfüllt; auf 3 Stellen gerundet.
pub(crate) fn duration_hours(rows: &[(f64, f64)], pred: impl Fn(f64) -> bool) -> f64 {
    round3(rows.iter().filter(|(p, _)| pred(*p)).map(|(_, h)| h).sum())
}

/// `autarkyDonutFromFlows(f)` → (autarkyPct, shares).
pub(crate) fn autarky_donut(f: &Flows) -> (f64, Value) {
    let pv_direct = f.pv_to_load;
    let battery = f.battery_to_load + f.second_battery_to_load;
    let grid = f.grid_to_load;
    let total = pv_direct + battery + grid;
    let pct = if total > 0.0 { (((pv_direct + battery) / total) * 100.0).clamp(0.0, 100.0) } else { 0.0 };
    (round1(pct), json!({ "pvDirect": jn(round3(pv_direct)), "battery": jn(round3(battery)), "grid": jn(round3(grid)) }))
}

impl VizAggregator {
    /// `resolveDurationThresholds()` → (chargeBelowCt, sellAboveCt).
    pub(crate) fn duration_thresholds(&self) -> (f64, f64) {
        let cfg = self.cfg();
        let opt = cfg.get("optimizer").filter(|v| jsv::truthy(Some(v)));
        let num = |k: &str| {
            let n = jsv::number(opt.and_then(|o| o.get(k)));
            n.is_finite().then_some(n)
        };
        let (charge, sell) = (num("chargeBelowCt"), num("sellAboveCt"));
        if (charge.is_none() || sell.is_none()) && !THRESHOLDS_DEFAULT_LOGGED.swap(true, Ordering::Relaxed) {
            (self.d.log)(
                "history_viz_duration_thresholds_default",
                json!({ "reason": "optimizer.chargeBelowCt/sellAboveCt not configured", "fallback": { "chargeBelowCt": 5, "sellAboveCt": 12 } }),
            );
        }
        (charge.unwrap_or(5.0), sell.unwrap_or(12.0))
    }

    pub(crate) async fn get_ledger(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        if view != "day" {
            return ApiResponse::err(400, "view not supported (ledger is day-only)");
        }
        let feed_in = crate::feed_in::FeedIn::from_config(&self.cfg());
        let key = format!("ledger{}:{view}:{date}", feed_in.cache_tag());
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let sql = "
        SELECT
          ps.slot_start,
          ps.grid_import_wh,
          ps.grid_export_wh,
          ps.battery_charge_grid_wh,
          ps.battery_charge_pv_wh,
          ps.battery_discharge_load_wh,
          ps.battery_discharge_export_wh,
          ps.expected_profit_eur,
          mps.price_ct_kwh
        FROM opt.plan_slots ps
        LEFT JOIN shared.market_price_slots mps
          ON mps.slot_start = ps.slot_start
         AND mps.price_kind = 'market'
        WHERE ps.slot_start >= $1::timestamptz
          AND ps.slot_start <  $2::timestamptz
        ORDER BY ps.slot_start DESC
        LIMIT 12
      ";
        let mut rows = match self.query(sql, &[json!(start), json!(end)]).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_ledger_error", &e.to_string(), view, date),
        };
        let ts = |r: &crate::pg::Row| dvhub_config::js::to_js_string(r.get("slot_start"));
        rows.sort_by_key(|a| std::cmp::Reverse(ts(a)));
        rows.truncate(12);
        let mut total = 0.0;
        let slots: Vec<Value> = rows
            .iter()
            .map(|row| {
                let imp = super::num_or0(row.get("grid_import_wh"));
                let exp = super::num_or0(row.get("grid_export_wh"));
                let action = if exp > imp && exp > 0.0 {
                    "sell"
                } else if imp > exp && imp > 0.0 {
                    "buy"
                } else {
                    "hold"
                };
                let rev = round3(super::num_or0(row.get("expected_profit_eur")));
                total += rev;
                // Verkauf: Wert der Einspeisung (Issue #49), sonst Börsenpreis.
                let market = row.get("price_ct_kwh").filter(|v| !v.is_null()).map(|v| super::num_or0(Some(v)));
                let ct = match crate::jsv::parse_ms(&ts(row)) {
                    Some(ms) if action == "sell" => feed_in.price_alone(ms, market).ct,
                    _ => market,
                };
                json!({
                    "ts": ts(row),
                    "action": action,
                    "kwh": jn(round3(imp.max(exp) / 1000.0)),
                    "priceCt": jn(round3(ct.unwrap_or(0.0))),
                    "revenueEur": jn(rev),
                })
            })
            .collect();
        let payload = self.payload("ledger", view, date, vec![("slots", Value::Array(slots)), ("totalEur", jn(round3(total)))]);
        self.done(&key, payload)
    }

    pub(crate) async fn get_autarky_calendar(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        let key = format!("autarky-calendar:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let interval = if view == "day" { "15 minutes" } else { "1 hour" };
        let rows = match self.fetch_bucketed_energy_slots(&super::FLOW_SERIES_KEYS, &start, &end, view, Some(interval)).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_autarky_calendar_error", &e, view, date),
        };
        let gca = self.grid_charge_allowed();
        if view == "day" {
            let (pct, shares) = autarky_donut(&decompose_energy_flows(&rows, gca));
            let payload =
                self.payload("autarky-calendar", view, date, vec![("mode", json!("donut")), ("autarkyPct", jn(pct)), ("shares", shares)]);
            return self.done(&key, payload);
        }
        let berlin_keys = view == "year" || view == "all";
        let mut by_day: HashMap<String, Vec<BRow>> = HashMap::new();
        for r in &rows {
            let dk = if berlin_keys {
                let (y, m, d, _) = berlin_parts(r.ts_ms());
                format!("{y:04}-{m:02}-{d:02}")
            } else {
                r.ts.get(0..10).unwrap_or("").to_string()
            };
            by_day.entry(dk).or_default().push(r.clone());
        }
        let mut dates: Vec<&String> = by_day.keys().collect();
        dates.sort();
        let mut matrix = Vec::new();
        let mut week_keys: Vec<String> = Vec::new();
        for d in dates {
            let (pct, _) = autarky_donut(&decompose_energy_flows(&by_day[d], gca));
            let day_ms = jsv::parse_ms(&format!("{d}T12:00:00.000Z")).unwrap_or(0);
            let dow_idx = (utc_parts(day_ms).3 + 6) % 7;
            let monday = jsv::iso(day_ms - i64::from(dow_idx) * DAY_MS)[0..10].to_string();
            if !week_keys.contains(&monday) {
                week_keys.push(monday.clone());
            }
            matrix.push(json!({ "x": monday, "y": DOW_DE_SHORT[dow_idx as usize], "v": jn(round1(pct)), "d": d }));
        }
        let (ppct, pshares) = autarky_donut(&decompose_energy_flows(&rows, gca));
        let payload = self.payload(
            "autarky-calendar",
            view,
            date,
            vec![
                ("mode", json!("calendar")),
                ("xLabels", json!(week_keys)),
                ("yLabels", json!(DOW_DE_SHORT)),
                ("matrix", Value::Array(matrix)),
                ("domain", json!({ "min": 0, "max": 100, "unit": "%" })),
                ("periodTotal", json!({ "autarkyPct": jn(ppct), "shares": pshares })),
            ],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_ring(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        if view != "day" {
            return ApiResponse::err(400, "view not supported (ring is day-only)");
        }
        let key = format!("ring:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let rows = match self.fetch_bucketed_energy_slots(&["pv_total_w", "load_power_w"], &start, &end, view, None).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_ring_error", &e, view, date),
        };
        let mut pv = [0.0f64; 24];
        let mut load = [0.0f64; 24];
        for r in &rows {
            let Some(kwh) = r.kwh() else { continue };
            let h = utc_parts(r.ts_ms()).4 as usize;
            match r.key.as_str() {
                "pv_total_w" => pv[h] += kwh,
                "load_power_w" => load[h] += kwh,
                _ => {}
            }
        }
        let mut spot = [0.0f64; 24];
        let price_sql = format!(
            "
          SELECT EXTRACT(HOUR FROM ts_utc) AS h, AVG(value_num) AS avg_ct
          FROM timeseries_samples
          WHERE series_key = '{PRICE_SERIES_KEY}'
            AND value_num IS NOT NULL
            AND ts_utc >= $1::timestamptz
            AND ts_utc <  $2::timestamptz
          GROUP BY 1
          ORDER BY 1
        "
        );
        match self.query(&price_sql, &[json!(start), json!(end)]).await {
            Ok(pr) => {
                for row in &pr {
                    let h = jsv::number(row.get("h")).trunc();
                    if (0.0..24.0).contains(&h) {
                        spot[h as usize] = round3(super::num_or0(row.get("avg_ct")));
                    }
                }
            }
            Err(e) => (self.d.log)("history_viz_ring_price_error", json!({ "error": e.to_string(), "view": view, "date": date })),
        }
        let mut hourly = Vec::with_capacity(24);
        let mut deficit = 0.0;
        for h in 0..24 {
            let (p, l) = (round3(pv[h]), round3(load[h]));
            deficit += 0f64.max(l - p);
            hourly.push(json!({ "h": h, "pvKwh": jn(p), "loadKwh": jn(l), "spotCt": jn(spot[h]) }));
        }
        let pv_total: f64 = pv.iter().fold(0.0, |s, x| s + x);
        let load_total: f64 = load.iter().fold(0.0, |s, x| s + x);
        let autarky = if load_total > 0.0 { math_round(((load_total - deficit) / load_total) * 100.0).clamp(0.0, 100.0) } else { 0.0 };
        let payload = self.payload(
            "ring",
            view,
            date,
            vec![
                ("hourly", Value::Array(hourly)),
                ("totals", json!({ "pvKwh": jn(round3(pv_total)), "loadKwh": jn(round3(load_total)), "autarkyPct": jn(autarky) })),
            ],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_duration(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        let key = format!("duration:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let rows = match self.fast_rows(&price_rows_sql(), &[json!(start), json!(end)]).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_duration_error", &e.to_string(), view, date),
        };
        // `price_ct_kwh` = float8 (`value_num`), nie NULL (WHERE).
        let mut prices: Vec<f64> =
            rows.iter().filter_map(|r| r.try_get::<_, Option<f64>>(0).ok().flatten()).filter(|n| n.is_finite()).collect();
        prices.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        // Abweichung S13-Historie (auch in Node): die Stunden-Kennzahlen zählen Dauer (Auflösung je Zeile), nicht Zeilen.
        let timed: Vec<(f64, f64)> = rows
            .iter()
            .filter_map(|r| {
                let p = r.try_get::<_, Option<f64>>(0).ok().flatten().filter(|n| n.is_finite())?;
                let secs = r.try_get::<_, Option<i32>>(1).ok().flatten().filter(|s| *s > 0).map_or(900.0, f64::from);
                Some((p, secs / 3600.0))
            })
            .collect();
        // Die Liste (Jahr ≈ 35 000 Einträge) direkt als Text; der Rest über `json_text`.
        let mut slots = String::with_capacity(prices.len() * 32 + 2);
        slots.push('[');
        for (i, p) in prices.iter().enumerate() {
            if i > 0 {
                slots.push(',');
            }
            slots.push_str("{\"rank\":");
            slots.push_str(&(i + 1).to_string());
            slots.push_str(",\"priceCt\":");
            super::fast_js_number(round3(*p), &mut slots);
            slots.push('}');
        }
        slots.push(']');
        let (charge, sell) = self.duration_thresholds();
        let mean = if prices.is_empty() { 0.0 } else { round3(prices.iter().fold(0.0, |s, p| s + p) / prices.len() as f64) };
        let stats = json!({
            "meanCt": jn(mean),
            "hoursBelowChargeThreshold": jn(duration_hours(&timed, |p| p < charge)),
            "hoursAboveSellThreshold": jn(duration_hours(&timed, |p| p > sell)),
        });
        let payload = self.payload(
            "duration",
            view,
            date,
            vec![("slots", Value::Null), ("thresholds", json!({ "chargeBelowCt": jn(charge), "sellAboveCt": jn(sell) })), ("stats", stats)],
        );
        // Erstes `"slots":null` ist das oberste Feld (davor nur geprüfte Kopf-Felder).
        let text = dvhub_core::http::json_text(&payload).replacen("\"slots\":null", &format!("\"slots\":{slots}"), 1);
        self.done_text(&key, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dauer_in_stunden_statt_zeilen() {
        // Vier Viertelstunden unter der Schwelle = eine Stunde, eine Stundenzeile = eine Stunde.
        let rows = [(1.0, 0.25), (1.0, 0.25), (1.0, 0.25), (1.0, 0.25), (2.0, 1.0), (50.0, 0.25)];
        assert_eq!(duration_hours(&rows, |p| p < 10.0), 2.0);
        assert_eq!(duration_hours(&rows, |p| p > 10.0), 0.25);
    }
}

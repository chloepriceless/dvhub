//! Karten Preis-Heatmap, Negativpreise, Ladestand-Spaghetti, Zyklen, Top 10, Jahreskalender, Streuung, Wirkungsgrad
//! (`aggregator.js` 2015–2889).

use super::cards_a::PRICE_SERIES_KEY;
use super::{
    BRow, CardResult, DOW_DE_SHORT, HourlyKind, MONTH_DE_SHORT, VizAggregator, berlin_day_start_iso, berlin_parts, bucket_labels_for_view,
    iso_week, num_or0, resolve_range, round1, round3, utc_parts, validate,
};
use crate::api::ApiResponse;
use crate::feed_in::FeedIn;
use crate::jsv::{self, jn};
use dvhub_types::js::math_round;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// `QUARTER_HOUR_DAY_AHEAD_START_MS` = `Date.UTC(2025, 8, 30, 22)`.
const QUARTER_HOUR_DAY_AHEAD_START_ISO: &str = "2025-09-30T22:00:00.000Z";

/// `hourlyPriceExpansionCteSql({seriesKey, rangeSql})` (`telemetry-runtime.js`).
pub(crate) fn hourly_price_expansion_cte_sql(series_key: &str, range_sql: &str) -> String {
    format!(
        "price_rows AS (
        SELECT ts_utc, value_num, resolution_seconds
          FROM timeseries_samples
         WHERE series_key = '{series_key}' AND value_num IS NOT NULL AND {range_sql}
      ), price_spaced AS (
        SELECT ts_utc,
               EXTRACT(EPOCH FROM ts_utc - lag(ts_utc) OVER (ORDER BY ts_utc)) AS gap_prev,
               EXTRACT(EPOCH FROM lead(ts_utc) OVER (ORDER BY ts_utc) - ts_utc) AS gap_next
          FROM (SELECT DISTINCT ts_utc FROM price_rows) AS d
      ), price_hourly AS (
        SELECT ts_utc FROM price_spaced
         WHERE ts_utc < TIMESTAMPTZ '{QUARTER_HOUR_DAY_AHEAD_START_ISO}'
           AND EXTRACT(EPOCH FROM ts_utc)::bigint % 3600 = 0
           AND COALESCE(gap_prev, 3600) >= 3600
           AND COALESCE(gap_next, 3600) >= 3600
      ), price_expanded AS (
        SELECT ts_utc AS ts, value_num, resolution_seconds FROM price_rows
        UNION ALL
        SELECT r.ts_utc + q.k * interval '900 seconds', r.value_num, r.resolution_seconds
          FROM price_rows r
          JOIN price_hourly h ON h.ts_utc = r.ts_utc
         CROSS JOIN (VALUES (1), (2), (3)) AS q(k)
      )"
    )
}

/// `dispatchSlotsCte()`; Bezug zum Börsenpreis, Einspeisung zu ihrem Wert ([`FeedIn::sql_ct`], Issue #49). `price_ct_kwh` ist
/// der Preis der Einspeisung, ohne feste Vergütung also der Börsenpreis.
fn dispatch_slots_cte(feed_in: &FeedIn) -> String {
    let price = feed_in.sql_ct("f.ts", "p.price_ct_kwh");
    let net = if feed_in.fixed.is_none() {
        "(COALESCE(f.export_kwh, 0) - COALESCE(f.import_kwh, 0))
            * COALESCE(p.price_ct_kwh, 0) / 100.0"
            .to_string()
    } else {
        format!("(COALESCE(f.export_kwh, 0) * ({price}) - COALESCE(f.import_kwh, 0) * COALESCE(p.price_ct_kwh, 0)) / 100.0")
    };
    format!(
        "
      WITH slot_src AS (
        SELECT DISTINCT ON (slot_start_utc, series_key)
          slot_start_utc, series_key, value_num
        FROM energy_slots_15m
        WHERE series_key IN ('grid_import_w', 'grid_export_w')
          AND unit = 'kWh'
          AND value_num IS NOT NULL
          AND slot_start_utc >= $1::timestamptz
          AND slot_start_utc <  $2::timestamptz
        ORDER BY slot_start_utc, series_key,
          {}
      ),
      slot_flows AS (
        SELECT
          slot_start_utc AS ts,
          SUM(value_num) FILTER (WHERE series_key = 'grid_import_w') AS import_kwh,
          SUM(value_num) FILTER (WHERE series_key = 'grid_export_w') AS export_kwh
        FROM slot_src
        GROUP BY slot_start_utc
      ),
      {},
      slot_price AS (
        SELECT
          date_bin('15 minutes', ts, TIMESTAMPTZ '2000-01-01 00:00:00+00') AS ts,
          AVG(value_num) AS price_ct_kwh
        FROM price_expanded
        WHERE ts >= $1::timestamptz
          AND ts <  $2::timestamptz
        GROUP BY 1
      ),
      slot_net AS (
        SELECT
          f.ts,
          COALESCE(f.import_kwh, 0) AS import_kwh,
          COALESCE(f.export_kwh, 0) AS export_kwh,
          {price} AS price_ct_kwh,
          {net} AS net_eur
        FROM slot_flows f
        LEFT JOIN slot_price p ON p.ts = f.ts
      )",
        super::slot_rank_sql(),
        hourly_price_expansion_cte_sql(
            PRICE_SERIES_KEY,
            "ts_utc >= $1::timestamptz - interval '1 hour' AND ts_utc < $2::timestamptz + interval '1 hour'"
        )
    )
}

/// `pearsonR(xs, ys)`.
fn pearson_r(xs: &[f64], ys: &[f64]) -> f64 {
    let n = xs.len().min(ys.len());
    if n < 2 {
        return 0.0;
    }
    let (mut sx, mut sy, mut sxy, mut sx2, mut sy2) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for i in 0..n {
        let (x, y) = (xs[i], ys[i]);
        sx += x;
        sy += y;
        sxy += x * y;
        sx2 += x * x;
        sy2 += y * y;
    }
    let nf = n as f64;
    let num = nf * sxy - sx * sy;
    let den = ((nf * sx2 - sx * sx) * (nf * sy2 - sy * sy)).sqrt();
    if !den.is_finite() || den == 0.0 {
        return 0.0;
    }
    num / den
}

/// `Math.trunc(Number(v))`.
fn trunc(v: Option<&Value>) -> f64 {
    jsv::number(v).trunc()
}

fn ts_text(v: Option<&Value>) -> String {
    dvhub_config::js::to_js_string(v)
}

impl VizAggregator {
    fn battery_nominal_kwh(&self, opt: Option<&Value>) -> f64 {
        let wh = jsv::number(opt.and_then(|o| o.get("batteryCapacityWh")));
        if wh.is_finite() && wh > 0.0 { wh / 1000.0 } else { 10.0 }
    }

    pub(crate) async fn get_pheat(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        let key = format!("pheat:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let sql = format!(
            "
        SELECT
          EXTRACT(DOW  FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS dow,
          EXTRACT(HOUR FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS hr,
          AVG(value_num) AS avg_ct
        FROM timeseries_samples
        WHERE series_key = '{PRICE_SERIES_KEY}'
          AND value_num IS NOT NULL
          AND ts_utc >= $1::timestamptz
          AND ts_utc <  $2::timestamptz
        GROUP BY dow, hr
        ORDER BY dow, hr
      "
        );
        let rows = match self.query(&sql, &[json!(start), json!(end)]).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_pheat_error", &e.to_string(), view, date),
        };
        let mut grid = [[None; 24]; 7];
        let mut domain_max = 0.0f64;
        let mut domain_min = 0.0f64;
        for r in &rows {
            let (pg_dow, hr, avg) = (trunc(r.get("dow")), trunc(r.get("hr")), jsv::number(r.get("avg_ct")));
            if !pg_dow.is_finite() || !hr.is_finite() || !(0.0..=23.0).contains(&hr) {
                continue;
            }
            let dow_idx = (pg_dow + 6.0) % 7.0;
            if !(0.0..=6.0).contains(&dow_idx) {
                continue;
            }
            // Abweichung S13-Historie (auch in Node): negative Stundenmittel bleiben erhalten (kein `max(0)`).
            if !avg.is_finite() {
                continue;
            }
            let v = avg;
            grid[dow_idx as usize][hr as usize] = Some(round3(v));
            if v > domain_max {
                domain_max = v;
            }
            if v < domain_min {
                domain_min = v;
            }
        }
        let xs: Vec<String> = (0..24).map(|h| format!("{h:02}")).collect();
        let mut matrix = Vec::with_capacity(168);
        for (y, row) in grid.iter().enumerate() {
            for (x, v) in row.iter().enumerate() {
                matrix.push(json!({ "x": xs[x], "y": DOW_DE_SHORT[y], "v": jn(v.unwrap_or(0.0)), "hasData": v.is_some() }));
            }
        }
        let payload = self.payload(
            "pheat",
            view,
            date,
            vec![
                ("xLabels", json!(xs)),
                ("yLabels", json!(DOW_DE_SHORT)),
                ("matrix", Value::Array(matrix)),
                ("domain", json!({ "min": jn(round3(domain_min)), "max": jn(round3(domain_max)), "unit": "ct/kWh" })),
            ],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_neg_price(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        if view != "month" && view != "year" {
            return ApiResponse::err(400, "view not supported (neg-price is month|year only)");
        }
        let key = format!("neg-price:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        // Abweichung S13-Historie (auch in Node): die SQL-Gruppierung läuft in Berliner Zeit, also müssen die Grenzen
        // Berliner Mitternacht sein (sonst fehlt der Monatserste 0 Uhr und der Folgemonat reicht herein).
        let (range_start, range_end) = resolve_range(view, date);
        let (start, end) = (berlin_day_start_iso(&range_start), berlin_day_start_iso(&range_end));
        let sql = if view == "month" {
            format!(
                "
          SELECT
            EXTRACT(DAY  FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS dom,
            EXTRACT(HOUR FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS hr,
            AVG(value_num) AS agg_ct
          FROM timeseries_samples
          WHERE series_key = '{PRICE_SERIES_KEY}'
            AND value_num IS NOT NULL
            AND ts_utc >= $1::timestamptz
            AND ts_utc <  $2::timestamptz
          GROUP BY dom, hr
          ORDER BY dom, hr
        "
            )
        } else {
            format!(
                "
          SELECT
            EXTRACT(YEAR  FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS yr,
            EXTRACT(MONTH FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS mon,
            EXTRACT(DAY   FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS dom,
            MIN(value_num) AS agg_ct
          FROM timeseries_samples
          WHERE series_key = '{PRICE_SERIES_KEY}'
            AND value_num IS NOT NULL
            AND ts_utc >= $1::timestamptz
            AND ts_utc <  $2::timestamptz
          GROUP BY yr, mon, dom
          ORDER BY yr, mon, dom
        "
            )
        };
        let rows = match self.query(&sql, &[json!(start), json!(end)]).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_neg_price_error", &e.to_string(), view, date),
        };
        let (mut dmin, mut dmax) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut cells: HashMap<(i64, i64), f64> = HashMap::new();
        let mut matrix = Vec::new();
        let (xs, ys): (Vec<String>, Vec<String>);
        let mut emit = |x: &str, y: &str, v: Option<f64>| {
            if let Some(v) = v {
                if v < dmin {
                    dmin = v;
                }
                if v > dmax {
                    dmax = v;
                }
            }
            matrix.push(json!({ "x": x, "y": y, "v": v.map_or(Value::Null, jn) }));
        };
        if view == "month" {
            xs = (1..=31).map(|d| format!("{d:02}")).collect();
            ys = (0..24).map(|h| format!("{h:02}")).collect();
            for r in &rows {
                let (dom, hr, v) = (trunc(r.get("dom")), trunc(r.get("hr")), jsv::number(r.get("agg_ct")));
                if !dom.is_finite() || !(1.0..=31.0).contains(&dom) || !hr.is_finite() || !(0.0..=23.0).contains(&hr) || !v.is_finite() {
                    continue;
                }
                cells.insert((dom as i64, hr as i64), round3(v));
            }
            for d in 1..=31i64 {
                for h in 0..24i64 {
                    emit(&xs[(d - 1) as usize], &ys[h as usize], cells.get(&(d, h)).copied());
                }
            }
        } else {
            xs = bucket_labels_for_view("year", &range_start);
            ys = (1..=31).map(|d| d.to_string()).collect();
            let (sy, sm, ..) = utc_parts(jsv::parse_ms(&range_start).unwrap_or(0));
            for r in &rows {
                let (yr, mon, dom, v) = (trunc(r.get("yr")), trunc(r.get("mon")), trunc(r.get("dom")), jsv::number(r.get("agg_ct")));
                if !yr.is_finite() || !mon.is_finite() || !dom.is_finite() || !v.is_finite() {
                    continue;
                }
                let month_idx = (yr as i64 - sy) * 12 + ((mon as i64 - 1) - i64::from(sm));
                if !(0..=11).contains(&month_idx) || !(1.0..=31.0).contains(&dom) {
                    continue;
                }
                cells.insert((month_idx, dom as i64), round3(v));
            }
            for m in 0..12i64 {
                for d in 1..=31i64 {
                    emit(&xs[m as usize], &ys[(d - 1) as usize], cells.get(&(m, d)).copied());
                }
            }
        }
        let dmin = if dmin.is_finite() { dmin } else { 0.0 };
        let dmax = if dmax.is_finite() { dmax } else { 0.0 };
        let payload = self.payload(
            "neg-price",
            view,
            date,
            vec![
                ("xLabels", json!(xs)),
                ("yLabels", json!(ys)),
                ("matrix", Value::Array(matrix)),
                ("domain", json!({ "min": jn(round3(dmin)), "max": jn(round3(dmax)), "unit": "ct/kWh" })),
            ],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_spaghetti(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        if view == "day" || view == "all" {
            return ApiResponse::err(400, "view not supported (spaghetti is week|month|year only)");
        }
        let key = format!("spaghetti:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let (bs, be) = (berlin_day_start_iso(&start), berlin_day_start_iso(&end));
        let rows: Vec<BRow> = if view == "year" {
            match self.load_hourly_energy(&bs, &be, HourlyKind::Soc).await {
                Ok(by) => by
                    .get("battery_soc_pct")
                    .map(|e| {
                        e.ts.iter()
                            .zip(&e.kwh)
                            .map(|(t, v)| BRow {
                                key: "battery_soc_pct".into(),
                                ts: jsv::iso(*t),
                                value: *v,
                                value_avg: None,
                                resolution: 0.0,
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                Err(e) => return self.fail("history_viz_spaghetti_error", &e, view, date),
            }
        } else {
            match self.fetch_bucketed(&["battery_soc_pct"], &bs, &be, view, &["battery_soc_pct"], Some("1 hour")).await {
                Ok(r) => r,
                Err(e) => return self.fail("history_viz_spaghetti_error", &e, view, date),
            }
        };
        // Gruppe → (Woche, Summen, Anzahl), Reihenfolge egal (sortiert ausgegeben).
        let mut groups: HashMap<String, (i64, [f64; 24], [u32; 24])> = HashMap::new();
        for r in rows.iter().filter(|r| r.key == "battery_soc_pct") {
            if !r.value.is_finite() {
                continue;
            }
            let (y, m, d, h) = berlin_parts(r.ts_ms());
            let day = jsv::date_utc_ms(y, i64::from(m), i64::from(d));
            let (gk, week) = if view == "year" {
                let (iy, w) = iso_week(day);
                (format!("{iy}-W{w:02}"), w)
            } else {
                (jsv::iso(day)[0..10].to_string(), 0)
            };
            let g = groups.entry(gk).or_insert((week, [0.0; 24], [0; 24]));
            g.1[h as usize] += r.value;
            g.2[h as usize] += 1;
        }
        let mut keys: Vec<&String> = groups.keys().collect();
        keys.sort();
        if view != "year" {
            let skip = keys.len().saturating_sub(30);
            keys.drain(..skip);
        }
        let series: Vec<Value> = keys
            .iter()
            .map(|k| {
                let (week, sums, counts) = &groups[*k];
                let points: Vec<Value> = (0..24)
                    .map(|h| {
                        let soc = if counts[h] > 0 { round1(sums[h] / f64::from(counts[h])) } else { 0.0 };
                        json!({ "h": h, "soc": jn(soc) })
                    })
                    .collect();
                if view == "year" {
                    json!({ "date": k, "label": format!("KW {week}"), "isToday": false, "points": points })
                } else {
                    json!({ "date": k, "isToday": k.as_str() == date, "points": points })
                }
            })
            .collect();
        let payload = self.payload("spaghetti", view, date, vec![("series", Value::Array(series)), ("todayDate", json!(date))]);
        self.done(&key, payload)
    }

    pub(crate) async fn get_cycles(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        if view == "day" {
            return ApiResponse::err(400, "view not supported (cycles is week|month|year only)");
        }
        let key = format!("cycles:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let rows = match self.fetch_bucketed_energy_slots(&["battery_charge_w", "battery_discharge_w"], &start, &end, view, None).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_cycles_error", &e, view, date),
        };
        let cfg = self.cfg();
        let opt = cfg.get("optimizer").filter(|v| jsv::truthy(Some(v)));
        let mut warn = Vec::new();
        let stages = dvhub_control::battery_stages::sanitize_battery_stages(opt.and_then(|o| o.get("batteryStages")), &mut warn);
        let fallback = Some(jsv::number(opt.and_then(|o| o.get("batteryCapacityWh"))));
        let nominal = self.battery_nominal_kwh(opt);
        let (mut ch, mut dis, mut cyc) = ([0.0f64; 7], [0.0f64; 7], [0.0f64; 7]);
        for r in &rows {
            let Some(kwh) = r.kwh() else { continue };
            let ts = r.ts_ms();
            let dow = ((utc_parts(ts).3 + 6) % 7) as usize;
            match r.key.as_str() {
                "battery_charge_w" => ch[dow] += kwh,
                "battery_discharge_w" => {
                    dis[dow] += kwh;
                    let cap = dvhub_control::battery_stages::resolve_capacity_wh_for_timestamp(&stages, ts as f64, fallback)
                        .filter(|w| w.is_finite() && *w > 0.0)
                        .map_or(nominal, |w| w / 1000.0);
                    if cap > 0.0 {
                        cyc[dow] += kwh / cap;
                    }
                }
                _ => {}
            }
        }
        let (mut tc, mut td, mut ty) = (0.0, 0.0, 0.0);
        let per_dow: Vec<Value> = (0..7)
            .map(|d| {
                let (c, di, cy) = (round3(ch[d]), round3(dis[d]), round3(cyc[d]));
                tc += c;
                td += di;
                ty += cy;
                json!({ "dow": d, "label": DOW_DE_SHORT[d], "chargedKwh": jn(c), "dischargedKwh": jn(di), "cycles": jn(cy) })
            })
            .collect();
        let payload = self.payload(
            "cycles",
            view,
            date,
            vec![
                ("perDow", Value::Array(per_dow)),
                ("totals", json!({ "chargedKwh": jn(round3(tc)), "dischargedKwh": jn(round3(td)), "cycles": jn(round3(ty)) })),
            ],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_top10(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        if view == "day" {
            return ApiResponse::err(400, "view not supported (top10 is week|month|year only)");
        }
        let feed_in = FeedIn::from_config(&self.cfg());
        let key = format!("top10{}:{view}:{date}", feed_in.cache_tag());
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (start, end) = resolve_range(view, date);
        let sql = format!(
            "
        {}
        SELECT ts, import_kwh, export_kwh, price_ct_kwh, net_eur
        FROM slot_net
        WHERE export_kwh > import_kwh
        ORDER BY net_eur DESC NULLS LAST
        LIMIT 10
      ",
            dispatch_slots_cte(&feed_in)
        );
        let rows = match self.query(&sql, &[json!(start), json!(end)]).await {
            Ok(r) => r,
            Err(e) => {
                (self.d.log)("history_viz_top10_error", json!({ "error": e.to_string(), "view": view, "date": date }));
                return ApiResponse::json(500, json!({ "ok": false, "card": "top10", "error": e.to_string() }));
            }
        };
        let mut slots: Vec<(f64, Value)> = rows
            .iter()
            .map(|row| {
                let (imp, exp) = (num_or0(row.get("import_kwh")), num_or0(row.get("export_kwh")));
                let (action, kwh) = slot_action_and_kwh(imp, exp);
                let rev = round3(num_or0(row.get("net_eur")));
                (
                    rev,
                    json!({
                        "ts": ts_text(row.get("ts")),
                        "action": action,
                        "kwh": jn(round3(kwh)),
                        "priceCt": jn(round3(num_or0(row.get("price_ct_kwh")))),
                        "revenueEur": jn(rev),
                    }),
                )
            })
            .collect();
        slots.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        slots.truncate(10);
        let total = round3(slots.iter().fold(0.0, |s, x| s + x.0));
        let payload = self.payload(
            "top10",
            view,
            date,
            vec![("slots", Value::Array(slots.into_iter().map(|s| s.1).collect())), ("totalEur", jn(total))],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_cal_year(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        if view != "year" {
            return ApiResponse::err(400, "view not supported (cal-year is year-only)");
        }
        let feed_in = FeedIn::from_config(&self.cfg());
        let key = format!("cal-year{}:{view}:{date}", feed_in.cache_tag());
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (rs, re) = resolve_range(view, date);
        let (start, end) = (berlin_day_start_iso(&rs), berlin_day_start_iso(&re));
        let sql = format!(
            "
        {}
        SELECT
          to_char(date_trunc('day', ts AT TIME ZONE 'Europe/Berlin'), 'YYYY-MM-DD') AS d,
          SUM(net_eur) AS net_eur
        FROM slot_net
        GROUP BY 1
        ORDER BY 1
      ",
            dispatch_slots_cte(&feed_in)
        );
        let rows = match self.query(&sql, &[json!(start), json!(end)]).await {
            Ok(r) => r,
            Err(e) => {
                (self.d.log)("history_viz_cal_year_error", json!({ "error": e.to_string(), "view": view, "date": date }));
                return ApiResponse::json(500, json!({ "ok": false, "card": "cal-year", "error": e.to_string() }));
            }
        };
        let ys: Vec<String> = (1..=31).map(|d| d.to_string()).collect();
        let (mut minv, mut maxv) = (0.0f64, 0.0f64);
        let mut matrix = Vec::new();
        for row in &rows {
            let d = match row.get("d") {
                Some(v) if jsv::truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
                _ => String::new(),
            };
            let Some((_, m, day)) = jsv::parse_date_only(&d) else { continue };
            let (mi, di) = (i64::from(m) - 1, i64::from(day) - 1);
            if !(0..=11).contains(&mi) || !(0..=30).contains(&di) {
                continue;
            }
            let v = round3(num_or0(row.get("net_eur")));
            minv = minv.min(v);
            maxv = maxv.max(v);
            matrix.push(json!({ "x": MONTH_DE_SHORT[mi as usize], "y": ys[di as usize], "v": jn(v) }));
        }
        let payload = self.payload(
            "cal-year",
            view,
            date,
            vec![
                ("xLabels", json!(MONTH_DE_SHORT)),
                ("yLabels", json!(ys)),
                ("matrix", Value::Array(matrix)),
                ("domain", json!({ "min": jn(0f64.min(minv)), "max": jn(0f64.max(maxv)), "unit": "€" })),
            ],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_scatter(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        if view == "day" {
            return ApiResponse::err(400, "view not supported (scatter is week|month|year only)");
        }
        let feed_in = FeedIn::from_config(&self.cfg());
        let key = format!("scatter{}:{view}:{date}", feed_in.cache_tag());
        if let Some(h) = self.hit(&key) {
            return h;
        }
        let (rs, re) = resolve_range(view, date);
        let berlin_year = view == "year";
        let (start, end) = if berlin_year { (berlin_day_start_iso(&rs), berlin_day_start_iso(&re)) } else { (rs, re) };
        let zone = if berlin_year { "Europe/Berlin" } else { "UTC" };
        let sql = format!(
            "
        {},
        daily_net AS (
          SELECT
            to_char(date_trunc('day', ts AT TIME ZONE '{zone}'), 'YYYY-MM-DD') AS d,
            SUM(net_eur) AS net_eur,
            SUM(import_kwh) AS import_kwh,
            SUM(export_kwh) AS export_kwh
          FROM slot_net
          GROUP BY 1
        ),
        daily_weather AS (
          SELECT
            to_char(date_trunc('day', ts_utc AT TIME ZONE '{zone}'), 'YYYY-MM-DD') AS d,
            AVG(ghi_wm2) AS ghi
          FROM weather_forecasts
          WHERE ts_utc >= $1::timestamptz
            AND ts_utc <  $2::timestamptz
            AND ghi_wm2 IS NOT NULL
          GROUP BY 1
        )
        SELECT
          n.d,
          w.ghi,
          n.net_eur,
          n.import_kwh,
          n.export_kwh
        FROM daily_net n
        JOIN daily_weather w ON w.d = n.d
        ORDER BY n.d
      ",
            dispatch_slots_cte(&feed_in)
        );
        let rows = match self.query(&sql, &[json!(start), json!(end)]).await {
            Ok(r) => r,
            Err(e) => {
                (self.d.log)("history-viz", json!("scatter aggregator failed"));
                let _ = e;
                return ApiResponse::json(500, json!({ "ok": false, "card": "scatter", "error": "aggregator failed", "cached": false }));
            }
        };
        if rows.is_empty() {
            let payload = self.payload(
                "scatter",
                view,
                date,
                vec![("points", json!([])), ("correlation", json!({ "r": 0, "n": 0 })), ("weatherDataAvailable", json!(false))],
            );
            return self.done(&key, payload);
        }
        let mut points = Vec::new();
        let (mut gs, mut ns) = (Vec::new(), Vec::new());
        for row in &rows {
            let ghi = jsv::number(row.get("ghi"));
            if !ghi.is_finite() {
                continue;
            }
            let net = round3(num_or0(row.get("net_eur")));
            let auto = jsv::number(row.get("autarky_pct"));
            let autarky = if auto.is_finite() {
                math_round(auto).clamp(0.0, 100.0)
            } else {
                let (imp, exp) = (num_or0(row.get("import_kwh")), num_or0(row.get("export_kwh")));
                let total = exp + imp;
                if total > 0.0 { math_round((exp / total) * 100.0).clamp(0.0, 100.0) } else { 0.0 }
            };
            let d = match row.get("d") {
                Some(v) if jsv::truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
                _ => String::new(),
            };
            let g = round1(ghi);
            gs.push(g);
            ns.push(net);
            points.push(json!({ "date": d, "ghi": jn(g), "netEur": jn(net), "autarkyPct": jn(autarky) }));
        }
        let r = round3(pearson_r(&gs, &ns));
        let n = points.len();
        let payload = self.payload(
            "scatter",
            view,
            date,
            vec![("points", Value::Array(points)), ("correlation", json!({ "r": jn(r), "n": n })), ("weatherDataAvailable", json!(n > 0))],
        );
        self.done(&key, payload)
    }

    pub(crate) async fn get_inverter_efficiency(self: &Arc<Self>, view: Option<&str>, date: Option<&str>) -> CardResult {
        if let Some(bad) = validate(view, date) {
            return bad;
        }
        let (view, date) = (view.unwrap_or(""), date.unwrap_or(""));
        let key = format!("inverter-efficiency:{view}:{date}");
        if let Some(h) = self.hit(&key) {
            return h;
        }
        if !self.has_db() {
            return ApiResponse::err(503, "database unavailable");
        }
        let (start, end) = resolve_range(view, date);
        let sql = "SELECT to_char(day, 'YYYY-MM-DD') AS day, bucket, ac_wh, dc_wh, seconds
           FROM inverter_efficiency_daily
          WHERE day >= $1::date AND day < $2::date
          ORDER BY day";
        let rows = match self.query(sql, &[json!(&start[0..10]), json!(&end[0..10])]).await {
            Ok(r) => r,
            Err(e) => return self.fail("history_viz_inverter_efficiency_error", &e.to_string(), view, date),
        };
        let period_len = match view {
            "year" => 7,
            "all" => 4,
            _ => 10,
        };
        let mut groups: Vec<(String, Vec<&crate::pg::Row>)> = Vec::new();
        for r in &rows {
            let day = dvhub_config::js::to_js_string(r.get("day"));
            let k: String = day.chars().take(period_len).collect();
            match groups.iter_mut().find(|(g, _)| *g == k) {
                Some(g) => g.1.push(r),
                None => groups.push((k, vec![r])),
            }
        }
        let series: Vec<Value> = if view == "day" {
            Vec::new()
        } else {
            groups
                .iter()
                .map(|(period, rs)| {
                    let s = crate::efficiency_daily::summarize_efficiency_rows(rs);
                    json!({ "period": period, "base": s["base"]["etaPct"], "full": s["full"]["etaPct"] })
                })
                .collect()
        };
        let all: Vec<&crate::pg::Row> = rows.iter().collect();
        let cfg = self.cfg();
        let payload = self.payload(
            "inverter-efficiency",
            view,
            date,
            vec![
                ("totals", crate::efficiency_daily::summarize_efficiency_rows(&all)),
                ("series", Value::Array(series)),
                ("buckets", crate::efficiency_daily::bucket_bounds_w(Some(&cfg))),
            ],
        );
        self.done(&key, payload)
    }
}

/// `slotActionAndKwh(importKwh, exportKwh)`.
fn slot_action_and_kwh(imp: f64, exp: f64) -> (&'static str, f64) {
    let action = if exp > imp && exp > 0.0 {
        "sell"
    } else if imp > exp && imp > 0.0 {
        "buy"
    } else {
        "hold"
    };
    (action, imp.max(exp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn korrelation_wie_node() {
        assert_eq!(pearson_r(&[1.0], &[2.0]), 0.0);
        assert!((pearson_r(&[1.0, 2.0, 3.0], &[2.0, 4.0, 6.0]) - 1.0).abs() < 1e-12);
        assert_eq!(pearson_r(&[1.0, 1.0], &[2.0, 3.0]), 0.0);
        assert_eq!(slot_action_and_kwh(0.0, 0.0), ("hold", 0.0));
        assert_eq!(slot_action_and_kwh(1.0, 2.0), ("sell", 2.0));
    }
}

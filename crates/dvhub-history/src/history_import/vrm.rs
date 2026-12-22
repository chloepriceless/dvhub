//! VRM-Abbildung aus `history-import.js` @84694cce (Z. 341–1255): Rohreihen (`parseVrmSeries`), Verteilung der
//! Proben auf 15-min-Fächer (`addVrmValuesToSlotBuckets`), Abbildung auf die kanonischen Reihen
//! (`mapCanonicalRowsFromVrm`) und Rekonstruktion der Energieflüsse (`reconstructSlotBucket`). Reihenfolge der
//! Fächer und Proben wie die JS-`Map`s (Einfügereihenfolge, `set` auf vorhandenen Schlüssel behält den Platz).

use crate::jsv::{iso, jn, number};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// `CORE_SLOT_FIELDS` mit `FIELD_TO_SERIES`.
const CORE: [(&str, &str); 6] = [
    ("loadPowerW", "load_power_w"),
    ("pvTotalW", "pv_total_w"),
    ("gridImportW", "grid_import_w"),
    ("gridExportW", "grid_export_w"),
    ("batteryChargeW", "battery_charge_w"),
    ("batteryDischargeW", "battery_discharge_w"),
];

/// `FLOW_FIELD_TO_SERIES` + `VRM_REFERENCE_FIELD_TO_SERIES`.
fn mapped_series(field: &str) -> Option<&'static str> {
    Some(match field {
        "solarDirectUseW" => "solar_direct_use_w",
        "solarToBatteryW" => "solar_to_battery_w",
        "solarToGridW" => "solar_to_grid_w",
        "gridDirectUseW" => "grid_direct_use_w",
        "gridToBatteryW" => "grid_to_battery_w",
        "batteryDirectUseW" => "battery_direct_use_w",
        "batteryToGridW" => "battery_to_grid_w",
        "selfConsumptionW" => "self_consumption_w",
        "vrmSolarYieldW" => "vrm_solar_yield_w",
        "vrmSiteConsumptionW" => "vrm_site_consumption_w",
        "vrmGridImportRefW" => "vrm_grid_import_ref_w",
        "vrmGridExportRefW" => "vrm_grid_export_ref_w",
        "vrmConsumptionInputW" => "vrm_consumption_input_w",
        "vrmConsumptionOutputW" => "vrm_consumption_output_w",
        _ => return None,
    })
}

/// `new Date(x).toISOString()` für Zeitstempel aus VRM (Zahl = ms, Text = `Date.parse`); ungültig → RangeError.
pub fn to_iso(v: &Value) -> Result<String, String> {
    let ms = match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()).map(|x| x.trunc()),
        Value::String(s) => dvhub_types::jsdate::date_parse(s).map(|x| x as f64),
        Value::Null => Some(0.0),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    };
    match ms {
        Some(ms) if ms.abs() <= 8.64e15 => Ok(iso(ms as i64)),
        _ => Err("Invalid time value".into()),
    }
}

/// `pushSample(rows, seriesKey, value, unit, base)` aus `telemetry-runtime.js` mit den Vorgaben von
/// `buildHistoricalTelemetrySample` (history/vrm_import/backfilled).
pub fn historical_sample(
    series_key: &str,
    ts: &str,
    value: Option<f64>,
    unit: &str,
    resolution_seconds: f64,
    meta: Value,
) -> Option<Value> {
    let v = value.filter(|x| x.is_finite())?;
    let res = if resolution_seconds == 0.0 || resolution_seconds.is_nan() { 1.0 } else { resolution_seconds };
    Some(json!({
        "seriesKey": series_key,
        "value": jn(v),
        "unit": unit,
        "scope": "history",
        "source": "vrm_import",
        "quality": "backfilled",
        "ts": ts,
        "resolutionSeconds": jn(res),
        "meta": if meta.is_object() || meta.is_array() { meta } else { Value::Null },
    }))
}

/// `pushSeriesRow(rows, entry)` (Rohreihen `vrm_<typ>_<code>` und Ableitungen).
fn push_series_row(rows: &mut Vec<Value>, series_key: &str, ts: &str, value: Option<&Value>, unit: &str, res: f64, meta: Value) {
    let Some(v) = value.filter(|v| !v.is_null()) else { return };
    let n = number(Some(v));
    if !n.is_finite() {
        return;
    }
    rows.push(json!({
        "seriesKey": series_key,
        "ts": ts,
        "value": jn(n),
        "unit": unit,
        "resolutionSeconds": jn(if res == 0.0 || res.is_nan() { 900.0 } else { res }),
        "scope": "history",
        "source": "vrm_import",
        "quality": "backfilled",
        "meta": meta,
    }));
}

/// `parseVrmSeries(type, records, resolutionSeconds)`.
pub fn parse_vrm_series(ty: &str, records: &Value, res: f64) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    let Some(records) = records.as_object() else { return Ok(rows) };
    for (code, values) in dvhub_config::js::js_key_order(records) {
        let Some(values) = values.as_array() else { continue };
        for item in values {
            let Some(item) = item.as_array().filter(|a| a.len() >= 2) else { continue };
            let ts = to_iso(&item[0])?;
            let value = Some(&item[1]);
            let unit = if ty == "venus" {
                match code.as_str() {
                    "tsT" => "C",
                    "bs" => "%",
                    _ => "W",
                }
            } else {
                "kWh"
            };
            let meta = if item.len() > 2 { json!({ "extra": item[2..].to_vec() }) } else { Value::Null };
            push_series_row(&mut rows, &format!("vrm_{ty}_{code}"), &ts, value, unit, res, meta);
            if ty != "venus" {
                continue;
            }
            match code.as_str() {
                "Pdc" => push_series_row(&mut rows, "pv_dc_w", &ts, value, "W", res, Value::Null),
                "Pac" => push_series_row(&mut rows, "pv_ac_w", &ts, value, "W", res, Value::Null),
                "tsT" => {
                    let meta = if item.len() > 3 { json!({ "min": item[2], "max": item[3] }) } else { Value::Null };
                    push_series_row(&mut rows, "temperature_c", &ts, value, "C", res, meta)
                }
                "bs" => push_series_row(&mut rows, "battery_soc_pct", &ts, value, "%", res, Value::Null),
                _ => {}
            }
        }
    }
    Ok(rows)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Power,
    Energy,
}

struct Agg {
    ty: String,
    code: String,
    mode: Option<Mode>,
    sample_count: f64,
    coverage_seconds: f64,
    weighted_value_seconds: f64,
    total_energy_kwh: f64,
}

/// Ein 15-min-Fach (`getOrCreateSlotBucket`).
pub struct Bucket {
    ts: String,
    res: f64,
    values: HashMap<&'static str, f64>,
    meta_by_field: HashMap<&'static str, Value>,
    samples: Vec<(String, Value)>,
    aggs: Vec<Agg>,
}

impl Bucket {
    fn val(&self, field: &str) -> Option<f64> {
        self.values.get(field).copied().filter(|x| x.is_finite())
    }
    fn val0(&self, field: &str) -> f64 {
        self.values.get(field).copied().filter(|x| !x.is_nan()).unwrap_or(0.0)
    }
}

/// Die Fächer eines Abrufs (JS `Map` `${ts}:${resolutionSeconds}` → Fach).
#[derive(Default)]
pub struct SlotBuckets {
    list: Vec<Bucket>,
    index: HashMap<String, usize>,
}

impl SlotBuckets {
    fn get_or_create(&mut self, ts: String, res: f64) -> &mut Bucket {
        let key = format!("{ts}:{}", crate::jsv::jn(res));
        let i = match self.index.get(&key) {
            Some(i) => *i,
            None => {
                self.list.push(Bucket {
                    ts,
                    res,
                    values: HashMap::new(),
                    meta_by_field: HashMap::new(),
                    samples: Vec::new(),
                    aggs: Vec::new(),
                });
                self.index.insert(key, self.list.len() - 1);
                self.list.len() - 1
            }
        };
        &mut self.list[i]
    }

    /// `[...slotBuckets.values()].flatMap(finalizeVrmSlotBucket)`.
    pub fn finalize(self) -> Vec<Value> {
        self.list.into_iter().flat_map(finalize_bucket).collect()
    }
}

fn vrm_aggregate_mode(ty: &str, code: &str) -> Option<Mode> {
    if ty == "venus" && code != "tsT" {
        return Some(Mode::Power);
    }
    if ty == "consumption" || ty == "kwh" {
        return Some(Mode::Energy);
    }
    None
}

/// `accumulateVrmAggregate(bucket, {...})`.
fn accumulate(bucket: &mut Bucket, ty: &str, code: &str, raw: &Value, duration_seconds: f64, energy_share: f64) {
    let numeric = number(Some(raw));
    if !numeric.is_finite() {
        return;
    }
    let i = match bucket.aggs.iter().position(|a| a.ty == ty && a.code == code) {
        Some(i) => i,
        None => {
            bucket.aggs.push(Agg {
                ty: ty.into(),
                code: code.into(),
                mode: vrm_aggregate_mode(ty, code),
                sample_count: 0.0,
                coverage_seconds: 0.0,
                weighted_value_seconds: 0.0,
                total_energy_kwh: 0.0,
            });
            bucket.aggs.len() - 1
        }
    };
    let a = &mut bucket.aggs[i];
    let Some(mode) = a.mode else { return };
    a.sample_count += 1.0;
    if duration_seconds.is_finite() && duration_seconds > 0.0 {
        a.coverage_seconds += duration_seconds;
    }
    if mode == Mode::Power {
        let s = if duration_seconds.is_finite() && duration_seconds > 0.0 { duration_seconds } else { 0.0 };
        a.weighted_value_seconds += numeric * s;
        return;
    }
    let share = if energy_share.is_finite() && energy_share >= 0.0 { energy_share } else { 1.0 };
    a.total_energy_kwh += numeric * share;
}

/// `sampleSpanEndMs(startMs, seconds, nextStartMs)` aus `telemetry-runtime.js`.
pub fn sample_span_end_ms(start_ms: f64, seconds: f64, next_start_ms: Option<f64>) -> f64 {
    let end = start_ms + seconds * 1000.0;
    if let Some(next) = next_start_ms
        && seconds >= 86400.0
        && next.is_finite()
        && next > start_ms
        && (next - end).abs() <= 3_600_000.0
    {
        return next;
    }
    end
}

fn bucket_ms(ms: f64, seconds: f64) -> f64 {
    let b = seconds * 1000.0;
    (ms / b).floor() * b
}

/// `addVrmValuesToSlotBuckets(slotBuckets, {...})`.
pub fn add_vrm_values(
    buckets: &mut SlotBuckets,
    ty: &str,
    code: &str,
    values: &Value,
    slot_res: f64,
    source_res: f64,
    range_end_ms: Option<f64>,
) {
    let Some(values) = values.as_array().filter(|a| !a.is_empty()) else { return };
    let mut sorted: Vec<(f64, &Value)> = values
        .iter()
        .filter_map(|item| {
            let a = item.as_array().filter(|a| a.len() >= 2)?;
            let t = number(Some(&a[0]));
            (t.is_finite() && number(Some(&a[1])).is_finite()).then_some((t, &a[1]))
        })
        .collect();
    sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let src = if source_res == 0.0 || source_res.is_nan() { slot_res } else { source_res };
    for (i, (current, raw)) in sorted.iter().enumerate() {
        let next = sorted.get(i + 1).map(|n| n.0);
        let sample_end = sample_span_end_ms(*current, src.max(1.0), next);
        let mut bounded_end = sample_end;
        for v in [next, Some(sample_end), range_end_ms].into_iter().flatten() {
            if v.is_finite() {
                bounded_end = bounded_end.min(v);
            }
        }
        let mut span_end = sample_end;
        for v in [next, Some(sample_end)].into_iter().flatten() {
            if v.is_finite() {
                span_end = span_end.min(v);
            }
        }
        let span = span_end - current;
        let mut seg_start = *current;
        while seg_start < bounded_end {
            let slot_start = bucket_ms(seg_start, slot_res);
            let slot_end = slot_start + slot_res * 1000.0;
            let seg_end = slot_end.min(bounded_end);
            let duration = (seg_end - seg_start).max(0.0) / 1000.0;
            if duration > 0.0 {
                let b = buckets.get_or_create(iso(slot_start as i64), slot_res);
                let share = if span > 0.0 { (duration * 1000.0) / span } else { 1.0 };
                accumulate(b, ty, code, raw, duration, share);
            }
            seg_start = seg_end;
        }
    }
}

fn set_field(bucket: &mut Bucket, field: &'static str, value: f64, meta: &Value) {
    if !value.is_finite() {
        return;
    }
    bucket.values.insert(field, value);
    bucket.meta_by_field.insert(field, meta.clone());
}

fn add_sample(bucket: &mut Bucket, sample: Option<Value>, field: Option<&'static str>) {
    let Some(sample) = sample else { return };
    let Some(key) = sample.get("seriesKey").and_then(Value::as_str).map(str::to_owned) else { return };
    if let Some(f) = field {
        let v = sample.get("value").and_then(Value::as_f64).unwrap_or(f64::NAN);
        let meta = sample.get("meta").cloned().unwrap_or(Value::Null);
        set_field(bucket, f, v, &meta);
    }
    match bucket.samples.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = sample,
        None => bucket.samples.push((key, sample)),
    }
}

/// `addMappedCanonicalSample(bucket, {seriesKey, field, value, unit, meta})`.
fn add_mapped(bucket: &mut Bucket, series_key: &str, field: Option<&'static str>, value: Option<f64>, unit: &str, meta: Value) {
    let s = historical_sample(series_key, &bucket.ts.clone(), value, unit, bucket.res, meta);
    add_sample(bucket, s, field);
}

fn extract_vrm_sources(meta: Option<&Value>) -> Vec<Value> {
    let Some(m) = meta.filter(|m| crate::jsv::truthy(Some(m))) else { return Vec::new() };
    let t = |v: Option<&Value>| crate::jsv::truthy(v);
    if let Some(list) = m.get("vrmSources").and_then(Value::as_array) {
        return list
            .iter()
            .filter(|i| t(Some(i)) && t(i.get("vrmType")) && t(i.get("vrmCode")))
            .map(|i| json!({ "vrmType": i["vrmType"], "vrmCode": i["vrmCode"] }))
            .collect();
    }
    if t(m.get("vrmType")) && t(m.get("vrmCode")) {
        return vec![json!({ "vrmType": m["vrmType"], "vrmCode": m["vrmCode"] })];
    }
    Vec::new()
}

/// `addAccumulatedCanonicalSample(bucket, {...})` (Pdc + Pac → pv_total_w).
fn add_accumulated(bucket: &mut Bucket, series_key: &str, field: &'static str, value: f64, meta: Value) {
    let Some(existing) = bucket.val(field) else {
        add_mapped(bucket, series_key, Some(field), Some(value), "W", meta);
        return;
    };
    let add = if value == 0.0 || value.is_nan() { 0.0 } else { value };
    let mut sources = extract_vrm_sources(bucket.meta_by_field.get(field));
    sources.extend(extract_vrm_sources(Some(&meta)));
    add_mapped(
        bucket,
        series_key,
        Some(field),
        Some(existing + add),
        "W",
        json!({ "provenance": "summed_from_vrm", "vrmSources": sources }),
    );
}

fn field_static(field: &str) -> Option<&'static str> {
    const ALL: [&str; 21] = [
        "solarDirectUseW",
        "solarToBatteryW",
        "solarToGridW",
        "gridDirectUseW",
        "gridToBatteryW",
        "batteryDirectUseW",
        "batteryToGridW",
        "selfConsumptionW",
        "vrmSolarYieldW",
        "vrmSiteConsumptionW",
        "vrmGridImportRefW",
        "vrmGridExportRefW",
        "vrmConsumptionInputW",
        "vrmConsumptionOutputW",
        "loadPowerW",
        "pvTotalW",
        "gridImportW",
        "gridExportW",
        "batteryChargeW",
        "batteryDischargeW",
        "batteryPowerW",
    ];
    ALL.iter().find(|f| **f == field).copied()
}

/// `addMappedFlowSample` / `addMappedReferenceSample`.
fn add_flow(bucket: &mut Bucket, field: &str, value: Option<f64>, meta: Value) {
    let (Some(series), Some(f)) = (mapped_series(field), field_static(field)) else { return };
    add_mapped(bucket, series, Some(f), value, "W", meta);
}

fn kwh_to_avg_power(value: f64, res: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    let r = if res == 0.0 || res.is_nan() { 900.0 } else { res };
    Some((value * 3_600_000.0) / r)
}

/// `mapBatterySamples(bucket, value, type, code)`.
fn map_battery(bucket: &mut Bucket, value: Option<f64>, ty: &str, code: &str) {
    let meta = json!({ "provenance": "mapped_from_vrm", "vrmType": ty, "vrmCode": code });
    add_mapped(bucket, "battery_power_w", Some("batteryPowerW"), value, "W", meta.clone());
    // JS: `null >= 0` ist wahr; `null` landet nicht (pushSample).
    let v = value.unwrap_or(0.0);
    if value.is_none() || v >= 0.0 {
        add_mapped(bucket, "battery_discharge_w", Some("batteryDischargeW"), value, "W", meta.clone());
        add_mapped(bucket, "battery_charge_w", Some("batteryChargeW"), Some(0.0), "W", meta);
        return;
    }
    add_mapped(bucket, "battery_charge_w", Some("batteryChargeW"), Some(v.abs()), "W", meta.clone());
    add_mapped(bucket, "battery_discharge_w", Some("batteryDischargeW"), Some(0.0), "W", meta);
}

/// `mapCanonicalRowsFromVrm({bucket, type, code, rawValue, resolutionSeconds, meta})`.
fn map_canonical(bucket: &mut Bucket, ty: &str, code: &str, raw: f64, res: f64, agg_meta: &Map<String, Value>) {
    let mut m = Map::new();
    m.insert("provenance".into(), json!("mapped_from_vrm"));
    m.insert("vrmType".into(), json!(ty));
    m.insert("vrmCode".into(), json!(code));
    for (k, v) in agg_meta {
        m.insert(k.clone(), v.clone());
    }
    let meta = Value::Object(m);
    let venus = ty == "venus";
    let energy = ty == "consumption" || ty == "kwh";
    match code {
        "bs" if venus => add_mapped(bucket, "battery_soc_pct", Some("batterySocPct"), Some(raw), "%", meta),
        "Pdc" | "Pac" if venus => add_accumulated(bucket, "pv_total_w", "pvTotalW", raw, meta),
        "solar_yield" if venus => add_flow(bucket, "vrmSolarYieldW", Some(raw), meta),
        "consumption" if venus => add_flow(bucket, "vrmSiteConsumptionW", Some(raw), meta),
        "ac_loads" if venus && bucket.val("vrmSiteConsumptionW").is_none() => add_flow(bucket, "vrmSiteConsumptionW", Some(raw), meta),
        "consumption_input" if venus => add_flow(bucket, "vrmConsumptionInputW", Some(raw), meta),
        "consumption_output" if venus => add_flow(bucket, "vrmConsumptionOutputW", Some(raw), meta),
        "from_to_grid" if venus => {
            let f = if raw >= 0.0 { "vrmGridImportRefW" } else { "vrmGridExportRefW" };
            add_flow(bucket, f, Some(raw.abs()), meta)
        }
        "Pc" if energy => add_flow(bucket, "solarDirectUseW", kwh_to_avg_power(raw, res), meta),
        "Pb" if ty == "consumption" => add_flow(bucket, "solarToBatteryW", kwh_to_avg_power(raw, res), meta),
        "Gc" if energy => add_flow(bucket, "gridDirectUseW", kwh_to_avg_power(raw, res), meta),
        "Gb" if energy => add_flow(bucket, "gridToBatteryW", kwh_to_avg_power(raw, res), meta),
        "Bc" if energy => add_flow(bucket, "batteryDirectUseW", kwh_to_avg_power(raw, res), meta),
        "Bg" if energy => add_flow(bucket, "batteryToGridW", kwh_to_avg_power(raw, res), meta),
        "Gs" | "Pg" if energy => add_flow(bucket, "solarToGridW", kwh_to_avg_power(raw, res), meta),
        "Pb" if ty == "kwh" => map_battery(bucket, kwh_to_avg_power(raw, res), ty, code),
        _ => {}
    }
}

fn pos(x: f64) -> f64 {
    if x.is_finite() && x > 0.0 { x } else { 0.0 }
}

/// Kandidat in `allocateSourceTotal`: (Feld, Bedarf, Gewicht).
type Cand = (&'static str, &'static str, f64);

/// `allocateSourceTotal(total, candidates, remainingDemands)`.
fn allocate(total: f64, cands: &[Cand], demands: &mut HashMap<&'static str, f64>) -> HashMap<&'static str, f64> {
    let mut alloc: HashMap<&'static str, f64> = cands.iter().map(|c| (c.0, 0.0)).collect();
    let d = |m: &HashMap<&'static str, f64>, k: &str| pos(m.get(k).copied().unwrap_or(0.0));
    let mut remaining = pos(total);
    let mut it = 0;
    while it < 6 && remaining > 1e-9 {
        it += 1;
        let weighted: Vec<(&'static str, &'static str, f64)> = cands
            .iter()
            .filter(|c| d(demands, c.1) > 1e-9)
            .map(|c| (c.0, c.1, if pos(c.2) > 0.0 { pos(c.2) } else { d(demands, c.1) }))
            .collect();
        if weighted.is_empty() {
            break;
        }
        let total_weight: f64 = weighted.iter().map(|c| c.2).sum();
        let mut allocated = 0.0;
        for c in &weighted {
            let share = if total_weight > 0.0 { remaining * (c.2 / total_weight) } else { remaining / weighted.len() as f64 };
            let amount = share.min(d(demands, c.1));
            *alloc.entry(c.0).or_default() += amount;
            let left = (d(demands, c.1) - amount).max(0.0);
            demands.insert(c.1, left);
            allocated += amount;
        }
        if allocated <= 1e-9 {
            let f = weighted[0];
            let amount = remaining.min(d(demands, f.1));
            *alloc.entry(f.0).or_default() += amount;
            let left = (d(demands, f.1) - amount).max(0.0);
            demands.insert(f.1, left);
            allocated += amount;
        }
        remaining = (remaining - allocated).max(0.0);
    }
    alloc
}

/// Flusswerte in `reconstructSlotBucket` (sieben Flüsse).
#[derive(Clone, Copy, Default)]
struct Flows {
    solar_direct: f64,
    solar_to_battery: f64,
    solar_to_grid: f64,
    grid_direct: f64,
    grid_to_battery: f64,
    battery_direct: f64,
    battery_to_grid: f64,
}

/// `normalizeFlowValuesToVrmAnchors(flowValues, anchors)`; Anker (pv, load, import, export).
fn normalize_to_anchors(f: Flows, a: (f64, f64, f64, f64)) -> Flows {
    let (pv, load, import, export) = a;
    let charge = (pv + import - load - export).max(0.0);
    let discharge = (load + export - pv - import).max(0.0);
    let mut demands: HashMap<&'static str, f64> = HashMap::from([("load", load), ("export", export), ("charge", charge)]);
    let solar = allocate(
        pv,
        &[
            ("solarDirectW", "load", f.solar_direct),
            ("solarToGridW", "export", f.solar_to_grid),
            ("solarToBatteryW", "charge", f.solar_to_battery),
        ],
        &mut demands,
    );
    let grid = allocate(import, &[("gridDirectW", "load", f.grid_direct), ("gridToBatteryW", "charge", f.grid_to_battery)], &mut demands);
    let battery =
        allocate(discharge, &[("batteryDirectW", "load", f.battery_direct), ("batteryToGridW", "export", f.battery_to_grid)], &mut demands);
    let g = |m: &HashMap<&'static str, f64>, k: &str| pos(m.get(k).copied().unwrap_or(0.0));
    Flows {
        solar_direct: g(&solar, "solarDirectW"),
        solar_to_battery: g(&solar, "solarToBatteryW"),
        solar_to_grid: g(&solar, "solarToGridW"),
        grid_direct: g(&grid, "gridDirectW"),
        grid_to_battery: g(&grid, "gridToBatteryW"),
        battery_direct: g(&battery, "batteryDirectW"),
        battery_to_grid: g(&battery, "batteryToGridW"),
    }
}

/// `deriveMissingField(values, field)`.
fn derive_missing(b: &Bucket, field: &str) -> Option<f64> {
    let load = b.val("loadPowerW");
    let pv = b.val("pvTotalW");
    let gi = b.val("gridImportW");
    let ge = b.val("gridExportW");
    let bc = b.val("batteryChargeW");
    let bd = b.val("batteryDischargeW");
    match field {
        "loadPowerW" => Some(pv? + bd? + gi? - ge? - bc?),
        "pvTotalW" => Some(load? - bd? - gi? + ge? + bc?),
        "gridImportW" => Some(load? - pv? - bd? + ge? + bc?),
        "gridExportW" => Some(pv? + bd? + gi? - bc? - load?),
        "batteryChargeW" => Some(pv? + bd? + gi? - ge? - load?),
        "batteryDischargeW" => Some(load? - pv? - gi? + ge? + bc?),
        _ => None,
    }
}

fn prov(p: &str, from: &[&str]) -> Value {
    json!({ "provenance": p, "derivedFrom": from })
}

/// `reconstructSlotBucket(bucket)`.
fn reconstruct(mut b: Bucket) -> Vec<Value> {
    let mut flows = Flows {
        solar_direct: b.val0("solarDirectUseW"),
        solar_to_battery: b.val0("solarToBatteryW"),
        solar_to_grid: b.val0("solarToGridW"),
        grid_direct: b.val0("gridDirectUseW"),
        grid_to_battery: b.val0("gridToBatteryW"),
        battery_direct: b.val0("batteryDirectUseW"),
        battery_to_grid: b.val0("batteryToGridW"),
    };
    let p = |b: &Bucket, f: &str| pos(b.values.get(f).copied().unwrap_or(0.0));
    let anchors = (p(&b, "vrmSolarYieldW"), p(&b, "vrmSiteConsumptionW"), p(&b, "vrmGridImportRefW"), p(&b, "vrmGridExportRefW"));
    let has_anchors = anchors.0 > 0.0 || anchors.1 > 0.0 || anchors.2 > 0.0 || anchors.3 > 0.0;
    if has_anchors {
        flows = normalize_to_anchors(flows, anchors);
        add_normalized_flows(&mut b, &flows);
    }
    let direct_present = ["solarDirectUseW", "gridDirectUseW", "batteryDirectUseW"].iter().filter(|f| b.val(f).is_some()).count();
    let f = flows;
    if has_anchors {
        map_anchor_series(&mut b, anchors, &f);
    }
    add_derived_series(&mut b, &f, direct_present);
    let self_c = (direct_present >= 2).then_some(f.solar_direct + f.grid_direct + f.battery_direct);
    add_flow(
        &mut b,
        "selfConsumptionW",
        self_c,
        prov("derived_from_vrm_flows", &["solar_direct_use_w", "grid_direct_use_w", "battery_direct_use_w"]),
    );
    let mut changed = true;
    while changed {
        changed = false;
        for (field, series) in CORE {
            if b.val(field).is_some() {
                continue;
            }
            let Some(derived) = derive_missing(&b, field).filter(|x| x.is_finite()) else { continue };
            let from: Vec<&str> = CORE.iter().filter(|(c, _)| *c != field && b.val(c).is_some()).map(|(_, s)| *s).collect();
            let s = historical_sample(series, &b.ts.clone(), Some(derived), "W", b.res, prov("estimated", &from));
            add_sample(&mut b, s, Some(field));
            changed = true;
        }
    }
    let (bc, bd) = (b.val("batteryChargeW"), b.val("batteryDischargeW"));
    if (bc.is_some() || bd.is_some()) && !b.samples.iter().any(|(k, _)| k == "battery_power_w") {
        let power = b.val0("batteryDischargeW") - b.val0("batteryChargeW");
        let p = if bc.is_some() && bd.is_some() { "derived_from_vrm_flows" } else { "estimated" };
        let s = historical_sample(
            "battery_power_w",
            &b.ts.clone(),
            Some(power),
            "W",
            b.res,
            prov(p, &["battery_discharge_w", "battery_charge_w"]),
        );
        add_sample(&mut b, s, Some("batteryPowerW"));
    }
    let incomplete = CORE.iter().any(|(f, _)| b.val(f).is_none());
    b.samples
        .into_iter()
        .map(|(_, mut s)| {
            let mut meta = s.get("meta").and_then(Value::as_object).cloned().unwrap_or_default();
            meta.insert("incomplete".into(), Value::Bool(incomplete));
            s["meta"] = Value::Object(meta);
            s
        })
        .collect()
}

/// Auf die VRM-Bezugswerte normierte Flüsse als Reihen eintragen (Herkunft `normalized_from_vrm_reference`).
fn add_normalized_flows(b: &mut Bucket, flows: &Flows) {
    let nm = json!({
        "provenance": "normalized_from_vrm_reference",
        "derivedFrom": ["vrm_solar_yield_w", "vrm_site_consumption_w", "vrm_grid_import_ref_w", "vrm_grid_export_ref_w"],
    });
    add_flow(b, "solarDirectUseW", Some(flows.solar_direct), nm.clone());
    add_flow(b, "solarToBatteryW", Some(flows.solar_to_battery), nm.clone());
    add_flow(b, "solarToGridW", Some(flows.solar_to_grid), nm.clone());
    add_flow(b, "gridDirectUseW", Some(flows.grid_direct), nm.clone());
    add_flow(b, "gridToBatteryW", Some(flows.grid_to_battery), nm.clone());
    add_flow(b, "batteryDirectUseW", Some(flows.battery_direct), nm.clone());
    add_flow(b, "batteryToGridW", Some(flows.battery_to_grid), nm);
}

/// Bezugswerte (Solarertrag, Verbrauch, Netzbezug/-einspeisung) und die daraus folgenden Batterieleistungen als
/// Reihen eintragen.
fn map_anchor_series(b: &mut Bucket, anchors: (f64, f64, f64, f64), f: &Flows) {
    let (pv, load, import, export) = anchors;
    let load_v = if load > 0.0 { load } else { f.solar_direct + f.grid_direct + f.battery_direct };
    add_mapped(b, "load_power_w", Some("loadPowerW"), Some(load_v), "W", prov("mapped_from_vrm_reference", &["vrm_site_consumption_w"]));
    add_mapped(b, "grid_import_w", Some("gridImportW"), Some(import), "W", prov("mapped_from_vrm_reference", &["vrm_grid_import_ref_w"]));
    add_mapped(b, "grid_export_w", Some("gridExportW"), Some(export), "W", prov("mapped_from_vrm_reference", &["vrm_grid_export_ref_w"]));
    add_mapped(b, "pv_total_w", Some("pvTotalW"), Some(pv), "W", prov("mapped_from_vrm_reference", &["vrm_solar_yield_w"]));
    add_mapped(
        b,
        "battery_charge_w",
        Some("batteryChargeW"),
        Some(f.solar_to_battery + f.grid_to_battery),
        "W",
        prov("derived_from_vrm_flows", &["solar_to_battery_w", "grid_to_battery_w"]),
    );
    add_mapped(
        b,
        "battery_discharge_w",
        Some("batteryDischargeW"),
        Some(f.battery_direct + f.battery_to_grid),
        "W",
        prov("derived_from_vrm_flows", &["battery_direct_use_w", "battery_to_grid_w"]),
    );
}

/// Aus den Flüssen abgeleitete Kernreihen eintragen, soweit sie fehlen.
fn add_derived_series(b: &mut Bucket, f: &Flows, direct_present: usize) {
    let derived: [(&str, &'static str, f64, bool, [&str; 3]); 6] = [
        (
            "load_power_w",
            "loadPowerW",
            f.solar_direct + f.grid_direct + f.battery_direct,
            direct_present >= 2,
            ["solar_direct_use_w", "grid_direct_use_w", "battery_direct_use_w"],
        ),
        ("grid_import_w", "gridImportW", f.grid_direct + f.grid_to_battery, true, ["grid_direct_use_w", "grid_to_battery_w", ""]),
        ("grid_export_w", "gridExportW", f.solar_to_grid + f.battery_to_grid, true, ["solar_to_grid_w", "battery_to_grid_w", ""]),
        (
            "battery_charge_w",
            "batteryChargeW",
            f.solar_to_battery + f.grid_to_battery,
            true,
            ["solar_to_battery_w", "grid_to_battery_w", ""],
        ),
        (
            "battery_discharge_w",
            "batteryDischargeW",
            f.battery_direct + f.battery_to_grid,
            true,
            ["battery_direct_use_w", "battery_to_grid_w", ""],
        ),
        (
            "pv_total_w",
            "pvTotalW",
            f.solar_direct + f.solar_to_battery + f.solar_to_grid,
            true,
            ["solar_direct_use_w", "solar_to_battery_w", "solar_to_grid_w"],
        ),
    ];
    for (series, field, value, cond, from) in derived {
        if b.val(field).is_none() && value > 0.0 && cond {
            let from: Vec<&str> = from.into_iter().filter(|s| !s.is_empty()).collect();
            add_mapped(b, series, Some(field), Some(value), "W", prov("derived_from_vrm_flows", &from));
        }
    }
}

/// `finalizeVrmSlotBucket(bucket)`.
fn finalize_bucket(mut b: Bucket) -> Vec<Value> {
    let aggs = std::mem::take(&mut b.aggs);
    for a in &aggs {
        let Some(mode) = a.mode else { continue };
        if a.sample_count <= 0.0 {
            continue;
        }
        let mut meta = Map::new();
        meta.insert("sampleCount".into(), jn(a.sample_count));
        meta.insert("coverageSeconds".into(), jn(a.coverage_seconds));
        meta.insert("slotNormalized".into(), Value::Bool(true));
        let res = b.res;
        if mode == Mode::Power {
            let avg = a.weighted_value_seconds / if res == 0.0 || res.is_nan() { 900.0 } else { res };
            if !avg.is_finite() {
                continue;
            }
            map_canonical(&mut b, &a.ty, &a.code, avg, res, &meta);
            continue;
        }
        map_canonical(&mut b, &a.ty, &a.code, a.total_energy_kwh, res, &meta);
    }
    b.aggs = aggs;
    reconstruct(b)
}

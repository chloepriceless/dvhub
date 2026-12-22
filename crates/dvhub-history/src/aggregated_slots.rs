//! Rohdaten-Ausweichpfad der Historie: Node `telemetry-store-pg.js` `listAggregatedEnergySlots` @84694cce (1339–1420).
//! Gilt, wenn es im ganzen Zeitraum keine Viertelstunden in `energy_slots_15m` gibt: die feinen Werte (`fineFrom()`)
//! je Bucket und Reihe gewichtet mitteln, je Reihe EINE Quelle (eigene Werte zuerst, VRM füllt auf, nie gemittelt).
//!
//! Gleiche Abfrage wie Node (SQL-Text, Parameter); die Zeilen werden hier aber nicht als Objekte gehalten, sondern
//! als kleine [`RawSample`] und – bei geordneter Eingabe aus der Datenbank – je Bucket sofort zusammengefasst. Ein
//! Monat sind an der .60-Kopie 8,4 Mio. Zeilen; Node hält sie alle als Objekte.

use crate::energy_source_rule::{
    BATTERY_FLOW_SERIES, LOCAL_SAMPLE_MAX_CREDIT_SECONDS, PRIMARY_FLOW_SERIES, VRM_RAW_SCOPE, drop_exact_battery_power,
    is_local_coverage_complete, parse_meta,
};
use crate::jsv::{iso, jn, round2};
use crate::pg::Row;
use dvhub_sql::live_sql::fine_from_between;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Node `SECOND_BATTERY_SLOT_FIELDS` (`telemetry-store-pg.js` 48–58).
pub const SECOND_BATTERY_SLOT_FIELDS: [(&str, &str); 8] = [
    ("secondBatteryChargeKwh", "second_battery_charge_w"),
    ("secondBatteryDischargeKwh", "second_battery_discharge_w"),
    ("secondSolarToBatteryKwh", "second_solar_to_battery_w"),
    ("secondGridToBatteryKwh", "second_grid_to_battery_w"),
    ("secondBatteryToGridKwh", "second_battery_to_grid_w"),
    ("secondBatteryDirectUseKwh", "second_battery_direct_use_w"),
    ("batteryToSecondBatteryKwh", "battery_to_second_battery_w"),
    ("secondBatteryToBatteryKwh", "second_battery_to_battery_w"),
];

/// Feld → Reihe in der Ausgabereihenfolge von Node (vor den Feldern der zweiten Anlage).
const KWH_FIELDS: [(&str, &str); 23] = [
    ("importKwh", "grid_import_w"),
    ("exportKwh", "grid_export_w"),
    ("gridKwh", "grid_total_w"),
    ("pvKwh", "pv_total_w"),
    ("pvAcKwh", "pv_ac_w"),
    ("batteryKwh", "battery_power_w"),
    ("batteryChargeKwh", "battery_charge_w"),
    ("batteryDischargeKwh", "battery_discharge_w"),
    ("loadKwh", "load_power_w"),
    ("vrmSolarYieldKwh", "vrm_solar_yield_w"),
    ("vrmSiteConsumptionKwh", "vrm_site_consumption_w"),
    ("vrmGridImportRefKwh", "vrm_grid_import_ref_w"),
    ("vrmGridExportRefKwh", "vrm_grid_export_ref_w"),
    ("vrmConsumptionInputKwh", "vrm_consumption_input_w"),
    ("vrmConsumptionOutputKwh", "vrm_consumption_output_w"),
    ("selfConsumptionKwh", "self_consumption_w"),
    ("solarDirectUseKwh", "solar_direct_use_w"),
    ("solarToBatteryKwh", "solar_to_battery_w"),
    ("solarToGridKwh", "solar_to_grid_w"),
    ("gridDirectUseKwh", "grid_direct_use_w"),
    ("gridToBatteryKwh", "grid_to_battery_w"),
    ("batteryDirectUseKwh", "battery_direct_use_w"),
    ("batteryToGridKwh", "battery_to_grid_w"),
];

/// Reihen mit Markierung „geschätzt“/„unvollständig“ je Slot.
const TRACKED_SERIES: [&str; 7] =
    ["grid_import_w", "grid_export_w", "pv_total_w", "battery_power_w", "battery_charge_w", "battery_discharge_w", "load_power_w"];

const N_SERIES: usize = KWH_FIELDS.len() + SECOND_BATTERY_SLOT_FIELDS.len();

/// Node `energySeries` (Reihenfolge = Parameter der Abfrage).
pub fn energy_series() -> impl Iterator<Item = &'static str> {
    KWH_FIELDS.iter().map(|(_, s)| *s).chain(SECOND_BATTERY_SLOT_FIELDS.iter().map(|(_, s)| *s))
}

fn series_index(key: &str) -> Option<usize> {
    energy_series().position(|s| s == key)
}

/// Abfrage wie Node (wortgleich, auch die Leerzeichen): `scopes` nur, wenn welche da sind; `ready` = Minuten-Tabellen
/// da (`fineFrom()`), `range` = Anfang und Ende (ISO) als feste Grenzen der Sicht ([`fine_from_between`]).
pub fn aggregated_slots_sql(scope_count: usize, ready: bool, range: Option<(&str, &str)>) -> String {
    let scope_clause = if scope_count > 0 {
        format!(" AND scope IN ({})", (0..scope_count).map(|i| format!("${}", i + 3)).collect::<Vec<_>>().join(", "))
    } else {
        String::new()
    };
    let first = 3 + scope_count;
    let series = (0..N_SERIES).map(|i| format!("${}", first + i)).collect::<Vec<_>>().join(", ");
    format!(
        "
      SELECT series_key, scope, ts_utc, weight_s AS resolution_seconds, value_num, meta_json
      FROM {}
      WHERE series_key IN ({series})
        AND value_num IS NOT NULL
        AND ts_utc >= $1 AND ts_utc < $2
        {scope_clause}
      ORDER BY ts_utc ASC
    ",
        fine_from_between("timeseries_samples", ready, range.map(|r| r.0), range.map(|r| r.1))
    )
}

/// Parameter wie Node: Anfang, Ende (ISO), Scopes, Reihen.
pub fn aggregated_slots_params(start_iso: &str, end_iso: &str, scopes: &[&str]) -> Vec<Value> {
    let mut p = vec![json!(start_iso), json!(end_iso)];
    p.extend(scopes.iter().map(|s| json!(s)));
    p.extend(energy_series().map(|s| json!(s)));
    p
}

/// Eine Rohzeile, auf das Nötige verdichtet.
#[derive(Debug, Clone, Copy)]
pub struct RawSample {
    /// Index in [`energy_series`]; `None` = andere Reihe (legt nur den Bucket an, wie Node).
    series: Option<u8>,
    /// `scope === 'history'` (VRM-Import).
    vrm: bool,
    ms: i64,
    /// `Number(resolution_seconds)` (null → 0, fehlt → NaN).
    res: f64,
    /// `Number(resolution_seconds || 1)`.
    weight: f64,
    /// `Number(value_num)`.
    value: f64,
    stale: bool,
    estimated: bool,
    incomplete: bool,
}

/// Merkmale aus `meta_json`: (veraltet, geschätzt, unvollständig) – `isStaleSampleMeta`, `parseMetaJson`.
fn meta_flags(meta: Option<&Value>) -> (bool, bool, bool) {
    match parse_meta(meta) {
        Some(m) => (
            m.get("stale") == Some(&Value::Bool(true)),
            m.get("provenance").and_then(Value::as_str) == Some("estimated"),
            m.get("incomplete") == Some(&Value::Bool(true)),
        ),
        None => (false, false, false),
    }
}

impl RawSample {
    /// Aus einer Zeile wie node-pg (JSON); ohne lesbaren Zeitpunkt `None` (Node: ungültiges Datum wirft).
    pub fn from_json(row: &Row) -> Option<Self> {
        let ms = dvhub_sql::ts_ms(row.get("ts_utc"))?;
        let res_v = row.get("resolution_seconds");
        let res = match res_v {
            None => f64::NAN,
            v => crate::jsv::number(v),
        };
        let weight = if crate::jsv::truthy(res_v) { res } else { 1.0 };
        let (stale, estimated, incomplete) = meta_flags(row.get("meta_json"));
        Some(Self {
            series: row.get("series_key").and_then(Value::as_str).and_then(series_index).map(|i| i as u8),
            vrm: row.get("scope").and_then(Value::as_str) == Some(VRM_RAW_SCOPE),
            ms,
            res,
            weight,
            value: crate::jsv::number(row.get("value_num")),
            stale,
            estimated,
            incomplete,
        })
    }

    /// Aus getypten Spalten der Datenbank (Abfrage oben).
    pub fn from_parts(series_key: &str, scope: &str, ms: i64, res: Option<f64>, value: f64, meta: Option<&Value>) -> Self {
        let (stale, estimated, incomplete) = meta_flags(meta);
        let r = res.unwrap_or(0.0);
        Self {
            series: series_index(series_key).map(|i| i as u8),
            vrm: scope == VRM_RAW_SCOPE,
            ms,
            res: r,
            weight: if r == 0.0 || r.is_nan() { 1.0 } else { r },
            value,
            stale,
            estimated,
            incomplete,
        }
    }
}

/// Node `localSampleCreditSeconds`.
fn credit(s: &RawSample, bucket_s: f64) -> f64 {
    if s.stale || !s.res.is_finite() || s.res <= 0.0 {
        return 0.0;
    }
    s.res.min(LOCAL_SAMPLE_MAX_CREDIT_SECONDS).min(bucket_s)
}

/// Node `chooseRawEntries`: eigene Werte, wenn sie den Bucket abdecken; sonst VRM, falls da; sonst die eigenen.
fn choose(entries: &[RawSample], bucket_s: f64) -> Vec<&RawSample> {
    if !entries.iter().any(|e| e.vrm) {
        return entries.iter().collect();
    }
    let local: Vec<&RawSample> = entries.iter().filter(|e| !e.vrm).collect();
    let vrm = || entries.iter().filter(|e| e.vrm).collect();
    if local.is_empty() {
        return vrm();
    }
    let coverage: f64 = local.iter().map(|e| credit(e, bucket_s)).sum();
    let max_res = local.iter().fold(0.0_f64, |m, e| m.max(if e.res.is_nan() { 0.0 } else { e.res }));
    if is_local_coverage_complete(Some(coverage), Some(local.len() as f64), bucket_s, Some(max_res)) { local } else { vrm() }
}

/// Node `weightedAverage` (Gewicht `resolution_seconds || 1`).
fn weighted_average(entries: &[&RawSample]) -> Option<f64> {
    let (mut total, mut weight) = (0.0_f64, 0.0_f64);
    for e in entries {
        if !e.value.is_finite() || !e.weight.is_finite() || e.weight <= 0.0 {
            continue;
        }
        total += e.value * e.weight;
        weight += e.weight;
    }
    (weight > 0.0).then(|| total / weight)
}

/// Node `rawEntriesKind`.
fn kind(entries: &[&RawSample]) -> Option<&'static str> {
    entries.first().map(|e| if e.vrm { "vrm_import" } else { "local_live" })
}

/// Fasst Rohzeilen je Bucket zu Slots zusammen (Node: Map je Bucket, Ausgabe nach Zeit sortiert).
pub struct SlotAggregator {
    bucket_ms: i64,
    bucket_s: f64,
    open: BTreeMap<i64, Vec<Vec<RawSample>>>,
    out: Vec<Value>,
}

impl SlotAggregator {
    pub fn new(bucket_seconds: i64) -> Self {
        Self { bucket_ms: bucket_seconds * 1000, bucket_s: bucket_seconds as f64, open: BTreeMap::new(), out: Vec::new() }
    }

    /// Zeile in beliebiger Reihenfolge.
    pub fn push(&mut self, s: RawSample) {
        let b = s.ms.div_euclid(self.bucket_ms) * self.bucket_ms;
        let bucket = self.open.entry(b).or_insert_with(|| vec![Vec::new(); N_SERIES]);
        if let Some(i) = s.series {
            bucket[i as usize].push(s);
        }
    }

    /// Zeile aus einer nach Zeit geordneten Eingabe (`ORDER BY ts_utc`): ältere Buckets sind fertig und werden sofort
    /// zusammengefasst, es bleibt nur der laufende im Speicher.
    pub fn push_ordered(&mut self, s: RawSample) {
        let b = s.ms.div_euclid(self.bucket_ms) * self.bucket_ms;
        while let Some(entry) = self.open.first_entry() {
            if *entry.key() >= b {
                break;
            }
            let (ts, series) = entry.remove_entry();
            self.out.push(build_slot(ts, &series, self.bucket_s));
        }
        self.push(s);
    }

    pub fn finish(mut self) -> Vec<Value> {
        let open = std::mem::take(&mut self.open);
        for (ts, series) in open {
            self.out.push(build_slot(ts, &series, self.bucket_s));
        }
        self.out
    }
}

/// Ein Slot wie Node (Schlüsselreihenfolge gleich).
fn build_slot(ts: i64, series: &[Vec<RawSample>], bucket_s: f64) -> Value {
    let idx = |key: &str| series_index(key).unwrap_or(0);
    let chosen: Vec<Vec<&RawSample>> = series.iter().map(|e| choose(e, bucket_s)).collect();
    let chosen_of = |key: &str| &chosen[idx(key)];
    let energy = |i: usize| weighted_average(&chosen[i]).filter(|v| v.is_finite()).map_or(0.0, |avg| round2(avg * bucket_s / 3_600_000.0));
    let estimated_keys = drop_exact_battery_power(
        TRACKED_SERIES.iter().filter(|k| chosen_of(k).iter().any(|e| e.estimated)).map(|k| (*k).to_string()).collect(),
        kind(chosen_of("battery_power_w")),
        kind(chosen_of("battery_charge_w")),
        kind(chosen_of("battery_discharge_w")),
    );
    let incomplete_keys: Vec<&str> = TRACKED_SERIES.iter().copied().filter(|k| chosen_of(k).iter().any(|e| e.incomplete)).collect();
    let has_vrm = |list: &[&str]| list.iter().any(|k| chosen_of(k).iter().any(|e| e.vrm));
    let drop_local = has_vrm(PRIMARY_FLOW_SERIES);

    let mut m = Map::new();
    m.insert("ts".into(), Value::String(iso(ts)));
    for (i, (field, _)) in KWH_FIELDS.iter().enumerate() {
        m.insert((*field).into(), jn(energy(i)));
    }
    for (j, (field, _)) in SECOND_BATTERY_SLOT_FIELDS.iter().enumerate() {
        let v = energy(KWH_FIELDS.len() + j);
        m.insert((*field).into(), jn(if drop_local { 0.0 } else { v }));
    }
    if drop_local {
        m.insert("vrmFlows".into(), Value::Bool(true));
    }
    m.insert("batteryFlowsVrm".into(), Value::Bool(has_vrm(BATTERY_FLOW_SERIES)));
    m.insert("estimated".into(), Value::Bool(!estimated_keys.is_empty()));
    m.insert("incomplete".into(), Value::Bool(!incomplete_keys.is_empty()));
    m.insert("estimatedSeriesCount".into(), json!(estimated_keys.len()));
    m.insert("incompleteSeriesCount".into(), json!(incomplete_keys.len()));
    m.insert("estimatedSeriesKeys".into(), json!(estimated_keys));
    m.insert("incompleteSeriesKeys".into(), json!(incomplete_keys));
    Value::Object(m)
}

/// Ganzer Weg über Zeilen wie node-pg (beliebige Reihenfolge).
pub fn aggregate_rows(rows: &[Row], bucket_seconds: i64) -> Vec<Value> {
    let mut agg = SlotAggregator::new(bucket_seconds);
    for r in rows {
        if let Some(s) = RawSample::from_json(r) {
            agg.push(s);
        }
    }
    agg.finish()
}

//! `energy-source-rule.js` @84694cce: welche Quelle je Reihe und Viertelstunde gilt (eigene Werte zuerst, VRM füllt
//! auf, nie gemittelt). Gemeinsam für Speicher-Abfragen und Diagramme der Historie.

use crate::pg::{Row, num};
use serde_json::Value;
use std::collections::BTreeMap;

pub const SLOT_SECONDS: f64 = 900.0;
pub const LOCAL_COVERAGE_MIN_TOLERANCE_SECONDS: f64 = 15.0;
pub const LOCAL_COVERAGE_SPACING_FACTOR: f64 = 1.5;
/// Längste Probe, die noch keine Lücke ist (60-s-Abfrage + Abfragedauer).
pub const LOCAL_SAMPLE_MAX_GAP_SECONDS: f64 = 90.0;
pub const LOCAL_SAMPLE_MAX_CREDIT_SECONDS: f64 = LOCAL_SAMPLE_MAX_GAP_SECONDS;
pub const LOCAL_SOURCE_KIND: &str = "local_live";
pub const VRM_SOURCE_KIND: &str = "vrm_import";
/// Rohdaten: VRM-Import landet mit scope 'history'.
pub const VRM_RAW_SCOPE: &str = "history";

pub const PRIMARY_FLOW_SERIES: &[&str] = &[
    "grid_import_w",
    "grid_export_w",
    "pv_total_w",
    "load_power_w",
    "battery_power_w",
    "battery_charge_w",
    "battery_discharge_w",
    "solar_direct_use_w",
    "solar_to_battery_w",
    "solar_to_grid_w",
    "grid_direct_use_w",
    "grid_to_battery_w",
    "battery_direct_use_w",
    "battery_to_grid_w",
];

pub const BATTERY_FLOW_SERIES: &[&str] =
    &["battery_charge_w", "battery_discharge_w", "battery_direct_use_w", "battery_to_grid_w", "solar_to_battery_w", "grid_to_battery_w"];

/// `Number(x)` für JS-Vergleiche (`null` → 0, nicht lesbar → NaN).
fn js_num(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(x) => num(Some(x)).unwrap_or(f64::NAN),
    }
}

/// Sekunden, die eine Live-Probe zur Abdeckung ihres Slots beiträgt (veraltet: 0).
pub fn local_sample_credit_seconds(resolution_seconds: Option<&Value>, slot_seconds: f64, stale: bool) -> f64 {
    if stale {
        return 0.0;
    }
    let s = js_num(resolution_seconds);
    if !s.is_finite() || s <= 0.0 {
        return 0.0;
    }
    s.min(LOCAL_SAMPLE_MAX_CREDIT_SECONDS).min(slot_seconds)
}

/// Deckt die Abdeckung den Slot vollständig ab? Unbekannt ⇒ false.
pub fn is_local_coverage_complete(coverage_s: Option<f64>, samples: Option<f64>, slot_seconds: f64, max_res_s: Option<f64>) -> bool {
    let Some(coverage) = coverage_s else { return false };
    if max_res_s.is_some_and(|m| m > LOCAL_SAMPLE_MAX_GAP_SECONDS) {
        return false;
    }
    if !coverage.is_finite() || coverage <= 0.0 {
        return false;
    }
    let spacing = match samples {
        Some(c) if c.is_finite() && c > 0.0 => coverage / c,
        _ => 0.0,
    };
    let tolerance = LOCAL_COVERAGE_MIN_TOLERANCE_SECONDS.max(LOCAL_COVERAGE_SPACING_FACTOR * spacing);
    coverage >= slot_seconds - tolerance
}

/// `parseMeta`: Objekt bleibt, Text wird geparst, sonst nichts.
pub fn parse_meta(meta: Option<&Value>) -> Option<serde_json::Map<String, Value>> {
    match meta? {
        Value::Object(m) => Some(m.clone()),
        Value::String(s) if !s.is_empty() => match serde_json::from_str::<Value>(s).ok()? {
            Value::Object(m) => Some(m),
            _ => None,
        },
        _ => None,
    }
}

/// Abdeckung aus meta_json; `None`, wenn keine gespeichert ist.
pub fn local_coverage_from_meta(meta: Option<&Value>) -> Option<(f64, Option<f64>, Option<f64>)> {
    let m = parse_meta(meta)?;
    let c = m.get("coverageS").filter(|v| !v.is_null())?;
    let coverage = js_num(Some(c));
    if !coverage.is_finite() {
        return None;
    }
    let fin = |k: &str| Some(js_num(m.get(k))).filter(|x| x.is_finite());
    Some((coverage, fin("samples"), fin("maxResS")))
}

/// Ist eine Rohprobe als veraltet gekennzeichnet (meta_json.stale)?
pub fn is_stale_sample_meta(meta: Option<&Value>) -> bool {
    parse_meta(meta).is_some_and(|m| m.get("stale") == Some(&Value::Bool(true)))
}

/// Ist eine energy_slots_15m-Zeile ein vollständig abgedeckter eigener Wert?
pub fn is_complete_local_slot_row(row: &Row) -> bool {
    if row.get("source_kind").and_then(Value::as_str) != Some(LOCAL_SOURCE_KIND) {
        return false;
    }
    local_coverage_from_meta(row.get("meta_json")).is_some_and(|(c, n, m)| is_local_coverage_complete(Some(c), n, SLOT_SECONDS, m))
}

/// Zeile einer Reihe im Slot wählen (`bySource` in Einfügereihenfolge): vollständiger eigener Wert zuerst, sonst die
/// übergebene Reihenfolge, sonst die erste vorhandene.
pub fn pick_slot_source_row<'a>(by_source: &'a [(String, Row)], preferred: &[&str]) -> Option<&'a Row> {
    let get = |k: &str| by_source.iter().find(|(s, _)| s == k).map(|(_, r)| r);
    if let Some(local) = get(LOCAL_SOURCE_KIND)
        && preferred.contains(&LOCAL_SOURCE_KIND)
        && is_complete_local_slot_row(local)
    {
        return Some(local);
    }
    for k in preferred {
        if let Some(r) = get(k) {
            return Some(r);
        }
    }
    by_source.first().map(|(_, r)| r)
}

/// PostgreSQL-Ausdruck: vollständige Abdeckung (wie [`is_local_coverage_complete`]).
pub fn local_coverage_complete_sql(meta_expr: &str) -> String {
    let cov = format!("(({meta_expr})::jsonb ->> 'coverageS')::float8");
    let n = format!("(({meta_expr})::jsonb ->> 'samples')::float8");
    let max_res = format!("(({meta_expr})::jsonb ->> 'maxResS')::float8");
    format!("COALESCE({cov} > 0 AND COALESCE({max_res}, 0) <= 90 AND {cov} >= 900 - GREATEST(15, 1.5 * {cov} / NULLIF({n}, 0)), false)")
}

/// PostgreSQL-Rang je Zeile (kleiner = bevorzugt).
pub fn slot_source_rank_sql(kind_expr: &str, meta_expr: &str) -> String {
    format!(
        "CASE WHEN {kind_expr} = 'local_live' AND {} THEN 0 WHEN {kind_expr} = 'vrm_import' THEN 1 WHEN {kind_expr} = 'local_live' THEN 2 ELSE 3 END",
        local_coverage_complete_sql(meta_expr)
    )
}

/// Rohdaten-Ausweichpfad: Einträge EINER Reihe in EINEM Bucket → die Einträge der gewählten Quelle.
pub fn choose_raw_entries<'a>(entries: &[&'a Row], bucket_seconds: f64) -> Vec<&'a Row> {
    let scope = |e: &Row| e.get("scope").and_then(Value::as_str) == Some(VRM_RAW_SCOPE);
    let vrm: Vec<&Row> = entries.iter().copied().filter(|e| scope(e)).collect();
    if vrm.is_empty() {
        return entries.to_vec();
    }
    let local: Vec<&Row> = entries.iter().copied().filter(|e| !scope(e)).collect();
    if local.is_empty() {
        return vrm;
    }
    let coverage: f64 = local
        .iter()
        .map(|e| local_sample_credit_seconds(e.get("resolution_seconds"), bucket_seconds, is_stale_sample_meta(e.get("meta_json"))))
        .sum();
    let max_res = local.iter().fold(0.0_f64, |m, e| {
        let r = js_num(e.get("resolution_seconds"));
        m.max(if r.is_nan() || r == 0.0 { 0.0 } else { r })
    });
    if is_local_coverage_complete(Some(coverage), Some(local.len() as f64), bucket_seconds, Some(max_res)) { local } else { vrm }
}

/// Akku-Leistung = Entladen − Laden ist exakt: nicht als geschätzt zählen, wenn alle drei aus derselben Quelle kommen.
pub fn drop_exact_battery_power(
    estimated: Vec<String>,
    power_kind: Option<&str>,
    charge_kind: Option<&str>,
    discharge_kind: Option<&str>,
) -> Vec<String> {
    let has = |k: &str| estimated.iter().any(|x| x == k);
    if !has("battery_power_w") || power_kind.is_none() || charge_kind != power_kind || discharge_kind != power_kind {
        return estimated;
    }
    if has("battery_charge_w") || has("battery_discharge_w") {
        return estimated;
    }
    estimated.into_iter().filter(|k| k != "battery_power_w").collect()
}

/// Reihen eines Buckets in Einfügereihenfolge (wie `Map`).
pub type Bucket<'a> = BTreeMap<String, Vec<&'a Row>>;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(v: Value) -> Row {
        v.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn abdeckung_wie_node() {
        // Node: isLocalCoverageComplete(885, 15) = true (Toleranz max(15, 1.5·59) = 88.5), 800/15 = false
        assert!(is_local_coverage_complete(Some(885.0), Some(15.0), 900.0, None));
        assert!(is_local_coverage_complete(Some(812.0), Some(10.0), 900.0, None));
        assert!(!is_local_coverage_complete(Some(800.0), Some(15.0), 900.0, None));
        assert!(!is_local_coverage_complete(Some(900.0), Some(10.0), 900.0, Some(91.0)));
        assert!(!is_local_coverage_complete(None, None, 900.0, None));
        assert_eq!(local_sample_credit_seconds(Some(&json!(120)), 900.0, false), 90.0);
        assert_eq!(local_sample_credit_seconds(Some(&json!("60")), 900.0, true), 0.0);
    }

    #[test]
    fn auswahl_wie_node() {
        let v = row(json!({"scope": "history", "resolution_seconds": 900}));
        let l: Vec<Row> = (0..15).map(|_| row(json!({"scope": "live", "resolution_seconds": 60}))).collect();
        let mut all: Vec<&Row> = l.iter().collect();
        all.push(&v);
        assert_eq!(choose_raw_entries(&all, 900.0).len(), 15, "eigene Werte decken ab");
        let part: Vec<&Row> = vec![&l[0], &l[1], &v];
        assert_eq!(choose_raw_entries(&part, 900.0).len(), 1, "VRM füllt auf");
        let keys = vec!["battery_power_w".to_string(), "grid_import_w".to_string()];
        assert_eq!(drop_exact_battery_power(keys.clone(), Some("vrm"), Some("vrm"), Some("vrm")), vec!["grid_import_w"]);
        assert_eq!(drop_exact_battery_power(keys.clone(), Some("vrm"), Some("local"), Some("vrm")), keys);
    }
}

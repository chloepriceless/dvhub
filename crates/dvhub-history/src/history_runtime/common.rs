//! Gemeinsame Konstanten, Summenfelder und kleine Objekt-Helfer.

use super::*;

/// Node `SUMMARY_CACHE_VERSION` – bei jeder Änderung an Slot-Bewertung oder Summen erhöhen (gleich mit Node!).
pub const SUMMARY_CACHE_VERSION: i64 = 17;
pub(super) const MAX_SECOND_BATTERY_VRM_RUNS: usize = 48;
pub(super) const SLOT_BUCKET_SECONDS: i64 = 900;
/// Node `SUPPORTED_VIEWS`.
pub const SUPPORTED_VIEWS: [&str; 5] = ["day", "week", "month", "year", "all"];

/// Node `AGGREGATE_SUM_FIELDS`.
pub const AGGREGATE_SUM_FIELDS: [&str; 56] = [
    "importKwh",
    "exportKwh",
    "loadKwh",
    "pvKwh",
    "pvAcKwh",
    "solarDirectUseKwh",
    "solarToBatteryKwh",
    "solarToGridKwh",
    "gridDirectUseKwh",
    "gridToBatteryKwh",
    "batteryDirectUseKwh",
    "batteryToGridKwh",
    "batteryChargeKwh",
    "batteryDischargeKwh",
    "secondSolarToBatteryKwh",
    "secondGridToBatteryKwh",
    "secondBatteryDirectUseKwh",
    "secondBatteryToGridKwh",
    "secondBatteryChargeKwh",
    "secondBatteryDischargeKwh",
    "batteryToSecondBatteryKwh",
    "secondBatteryToBatteryKwh",
    "selfConsumptionKwh",
    "gridShareKwh",
    "pvShareKwh",
    "batteryShareKwh",
    "secondBatteryShareKwh",
    "importCostEur",
    "gridCostEur",
    "pvCostEur",
    "batteryCostEur",
    "avoidedImportGrossEur",
    "avoidedImportPvGrossEur",
    "avoidedImportBatteryGrossEur",
    "opportunityCostEur",
    "opportunityCostPvEur",
    "opportunityCostBatteryEur",
    "selfConsumptionCostEur",
    "exportRevenueEur",
    "exportPvRevenueEur",
    "exportBatteryRevenueEur",
    "exportPvValuedKwh",
    "exportBatteryValuedKwh",
    "exportSecondBatteryRevenueEur",
    "exportSecondBatteryValuedKwh",
    "solarCompensationEur",
    "netEur",
    "premiumEligibleExportKwh",
    "premiumValuedExportKwh",
    "marketPremiumCtTotal",
    "variableImportKwh",
    "variableImportCtTotal",
    "fixedCompareImportKwh",
    "fixedCompareActualCtTotal",
    "fixedCompareFixedCtTotal",
    "fixedCompareSavingsEurDummy",
];

/// Die echten Summenfelder (ohne den Platzhalter am Ende, der nur die Länge festhält).
pub(super) fn sum_fields() -> &'static [&'static str] {
    &AGGREGATE_SUM_FIELDS[..55]
}

pub(super) type Obj = Map<String, Value>;

// ── kleine Helfer ──────────────────────────────────────────────────────────

pub(super) fn n0(m: &Obj, k: &str) -> f64 {
    num0(m.get(k))
}
pub(super) fn set(m: &mut Obj, k: &str, v: Value) {
    m.insert(k.to_string(), v);
}
pub(super) fn setn(m: &mut Obj, k: &str, x: f64) {
    m.insert(k.to_string(), jn(x));
}
/// `m[k] = m[k] + x` (Zahl, `Number(m[k])`).
pub(super) fn addn(m: &mut Obj, k: &str, x: f64) {
    let cur = number(m.get(k));
    m.insert(k.to_string(), jn(cur + x));
}
/// Option → Zahl oder null; NaN → null.
pub(super) fn opt(x: Option<f64>) -> Value {
    jo(x)
}
pub(super) fn finite_opt(x: f64) -> Option<f64> {
    x.is_finite().then_some(x)
}
pub(super) fn nn(v: &Value) -> Option<f64> {
    fin_strict(Some(v))
}

/// JS-Objekt aus `Value` (kein Objekt → leer).
pub(super) fn as_obj(v: Value) -> Obj {
    match v {
        Value::Object(m) => m,
        _ => Obj::new(),
    }
}

pub(super) fn sha256(text: &str) -> String {
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    hex::encode(h.finalize())
}

/// `bucketTimestamp(value)`.
pub(super) fn bucket_timestamp(ts: &str) -> String {
    match parse_ms(ts) {
        Some(ms) => iso(ms.div_euclid(SLOT_BUCKET_SECONDS * 1000) * SLOT_BUCKET_SECONDS * 1000),
        None => ts.to_string(),
    }
}

pub(super) fn ts_of(slot: &Obj) -> &str {
    slot.get("ts").and_then(Value::as_str).unwrap_or_default()
}
pub(super) fn ms_of(slot: &Obj) -> i64 {
    parse_ms(ts_of(slot)).unwrap_or(0)
}

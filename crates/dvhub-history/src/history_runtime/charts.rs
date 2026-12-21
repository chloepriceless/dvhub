//! Diagramme und Reihen.

use super::*;

// ── Diagramme und Reihen ──────────────────────────────────────────────────

pub(super) fn r2(slot: &Obj, k: &str) -> Value {
    jn(round2(n0(slot, k)))
}
pub(super) fn r2max(slot: &Obj, k: &str) -> Value {
    jn(round2(n0(slot, k).max(0.0)))
}
pub(super) fn cp(slot: &Obj, k: &str) -> Value {
    slot.get(k).cloned().unwrap_or(Value::Null)
}

pub(super) fn pick(src: &Obj, keys: &[&str], out: &mut Obj) {
    for k in keys {
        match src.get(*k) {
            Some(v) => {
                out.insert((*k).to_string(), v.clone());
            }
            None => {
                // undefined: Schlüssel fehlt in JSON
            }
        }
    }
}

pub(super) fn build_day_charts(slots: &[Obj]) -> Value {
    let energy: Vec<Value> = slots
        .iter()
        .map(|s| {
            let ms = ms_of(s);
            let bk = match s.get("batteryDischargeKwh") {
                Some(v) if !v.is_null() => number(Some(v)),
                _ => match s.get("batteryKwh") {
                    Some(v) if !v.is_null() => number(Some(v)),
                    _ => 0.0,
                },
            };
            let mut m = Obj::new();
            set(&mut m, "ts", cp(s, "ts"));
            set(&mut m, "label", json!(local_time_label(ms)));
            for k in [
                "pvKwh",
                "pvAcKwh",
                "solarDirectUseKwh",
                "solarToBatteryKwh",
                "solarToGridKwh",
                "gridDirectUseKwh",
                "gridToBatteryKwh",
                "batteryDirectUseKwh",
                "batteryToGridKwh",
            ] {
                set(&mut m, k, r2(s, k));
            }
            pick(s, &["importKwh"], &mut m);
            set(&mut m, "selfConsumptionKwh", r2(s, "selfConsumptionKwh"));
            set(&mut m, "batteryKwh", jn(round2(if bk.is_nan() { f64::NAN } else { bk.max(0.0) })));
            set(&mut m, "batteryChargeKwh", r2max(s, "batteryChargeKwh"));
            set(&mut m, "batteryDischargeKwh", r2max(s, "batteryDischargeKwh"));
            for k in ["secondSolarToBatteryKwh", "secondGridToBatteryKwh", "secondBatteryDirectUseKwh", "secondBatteryToGridKwh"] {
                set(&mut m, k, r2(s, k));
            }
            set(&mut m, "secondBatteryChargeKwh", r2max(s, "secondBatteryChargeKwh"));
            set(&mut m, "secondBatteryDischargeKwh", r2max(s, "secondBatteryDischargeKwh"));
            set(&mut m, "batteryToSecondBatteryKwh", r2(s, "batteryToSecondBatteryKwh"));
            set(&mut m, "secondBatteryToBatteryKwh", r2(s, "secondBatteryToBatteryKwh"));
            pick(s, &["exportKwh"], &mut m);
            set(&mut m, "loadKwh", r2(s, "loadKwh"));
            set(&mut m, "estimated", json!(truthy(s.get("estimated"))));
            set(&mut m, "incomplete", json!(truthy(s.get("incomplete"))));
            Value::Object(m)
        })
        .collect();
    let prices: Vec<Value> = slots
        .iter()
        .map(|s| {
            json!({ "ts": cp(s, "ts"), "label": local_time_label(ms_of(s)), "marketPriceCtKwh": cp(s, "marketPriceCtKwh"),
                    "userImportPriceCtKwh": cp(s, "userImportPriceCtKwh"), "estimated": truthy(s.get("estimated")), "incomplete": truthy(s.get("incomplete")) })
        })
        .collect();
    let fin_keys = [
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
        "netEur",
    ];
    let financial: Vec<Value> = slots
        .iter()
        .map(|s| {
            let mut m = Obj::new();
            set(&mut m, "ts", cp(s, "ts"));
            set(&mut m, "label", json!(local_time_label(ms_of(s))));
            pick(s, &fin_keys, &mut m);
            set(&mut m, "estimated", json!(truthy(s.get("estimated"))));
            set(&mut m, "incomplete", json!(truthy(s.get("incomplete"))));
            Value::Object(m)
        })
        .collect();
    json!({ "dayEnergyLines": energy, "dayPriceLines": prices, "dayFinancialLines": financial })
}

pub(super) const PERIOD_FINANCIAL: [&str; 27] = [
    "label",
    "exportKwh",
    "exportRevenueEur",
    "exportPvRevenueEur",
    "exportBatteryRevenueEur",
    "exportSecondBatteryRevenueEur",
    "exportPvCtKwh",
    "exportBatteryCtKwh",
    "exportSecondBatteryCtKwh",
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
    "netEur",
    "grossReturnEur",
    "premiumEligibleExportKwh",
    "premiumValuedExportKwh",
    "marketPremiumEur",
    "marketPremiumCtKwh",
    "estimatedSlots",
    "incompleteSlots",
];
pub(super) const PERIOD_COMBINED: [&str; 49] = [
    "label",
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
    "cycles",
    "selfConsumptionKwh",
    "gridShareKwh",
    "pvShareKwh",
    "batteryShareKwh",
    "secondBatteryShareKwh",
    "exportRevenueEur",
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
    "netEur",
    "grossReturnEur",
    "premiumEligibleExportKwh",
    "premiumValuedExportKwh",
    "marketPremiumEur",
    "marketPremiumCtKwh",
    "estimatedSlots",
    "incompleteSlots",
    "label",
];
pub(super) const PERIOD_ENERGY: [&str; 17] = [
    "label",
    "importKwh",
    "exportKwh",
    "loadKwh",
    "pvKwh",
    "pvAcKwh",
    "batteryChargeKwh",
    "batteryDischargeKwh",
    "secondBatteryChargeKwh",
    "secondBatteryDischargeKwh",
    "selfConsumptionKwh",
    "gridShareKwh",
    "pvShareKwh",
    "batteryShareKwh",
    "secondBatteryShareKwh",
    "estimatedSlots",
    "incompleteSlots",
];

pub(super) fn build_period_charts(rows: &[Obj]) -> Value {
    let map = |keys: &[&str]| -> Value {
        Value::Array(
            rows.iter()
                .map(|r| {
                    let mut m = Obj::new();
                    pick(r, keys, &mut m);
                    Value::Object(m)
                })
                .collect(),
        )
    };
    json!({ "periodFinancialBars": map(&PERIOD_FINANCIAL), "periodCombinedBars": map(&PERIOD_COMBINED[..48]), "periodEnergyBars": map(&PERIOD_ENERGY) })
}

pub(super) fn build_summary_series(view: &str, slots: &[Obj]) -> Value {
    if view == "year" || view == "all" {
        return json!({ "financial": [], "energy": [], "prices": [] });
    }
    let financial: Vec<Value> = slots
        .iter()
        .map(|s| {
            let mut m = Obj::new();
            pick(
                s,
                &[
                    "ts",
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
                    "importCostEur",
                    "exportRevenueEur",
                    "netEur",
                ],
                &mut m,
            );
            Value::Object(m)
        })
        .collect();
    let energy: Vec<Value> = slots
        .iter()
        .map(|s| {
            let mut m = Obj::new();
            pick(s, &["ts", "importKwh", "exportKwh", "loadKwh"], &mut m);
            for k in [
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
            ] {
                set(&mut m, k, r2(s, k));
            }
            Value::Object(m)
        })
        .collect();
    let prices: Vec<Value> = slots
        .iter()
        .map(|s| {
            let mut m = Obj::new();
            pick(s, &["ts", "marketPriceCtKwh", "userImportPriceCtKwh"], &mut m);
            Value::Object(m)
        })
        .collect();
    json!({ "financial": financial, "energy": energy, "prices": prices })
}

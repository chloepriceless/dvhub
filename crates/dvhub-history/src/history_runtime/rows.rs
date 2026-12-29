//! Zeilen der Ansicht: Tarif-Vergleich, Summen, Zeilen-Sammler.

use super::*;

// ── Zeilen ─────────────────────────────────────────────────────────────────

/// `buildTariffCompareAccumulator()` in ein Objekt.
pub(super) fn tariff_compare_acc(m: &mut Obj) {
    for (k, v) in [
        ("variableTariffSlotCount", json!(0)),
        ("variableImportKwh", json!(0)),
        ("variableImportCtTotal", json!(0)),
        ("variableImportCtKwh", Value::Null),
        ("variablePriceCtSum", json!(0)),
        ("variablePriceSlotCount", json!(0)),
        ("variablePriceAvgCtKwh", Value::Null),
        ("fixedCompareSlotCount", json!(0)),
        ("fixedCompareImportKwh", json!(0)),
        ("fixedCompareActualCtTotal", json!(0)),
        ("fixedCompareFixedCtTotal", json!(0)),
        ("fixedCompareActualEur", Value::Null),
        ("fixedCompareFixedEur", Value::Null),
        ("fixedCompareSavingsEur", Value::Null),
        ("fixedCompareCtKwh", Value::Null),
    ] {
        m.insert(k.into(), v);
    }
}

/// `buildRowAccumulator(key, label)` ohne `tariffSums` (liegt in [`RowAcc`]).
pub(super) fn build_row(key: &str, label: &str) -> Obj {
    let mut m = Obj::new();
    set(&mut m, "key", json!(key));
    set(&mut m, "label", json!(label));
    for f in &sum_fields()[..22] {
        setn(&mut m, f, 0.0);
    }
    set(&mut m, "cyclesAcc", json!(0));
    set(&mut m, "cyclesKnown", json!(false));
    for f in [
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
    ] {
        setn(&mut m, f, 0.0);
    }
    for f in ["exportPvCtKwh", "exportBatteryCtKwh", "exportSecondBatteryCtKwh", "exportSpotCtKwh"] {
        set(&mut m, f, Value::Null);
    }
    for (k, v) in [
        ("spotPriceCtSum", json!(0)),
        ("spotPriceSlotCount", json!(0)),
        ("spotPriceAvgCtKwh", Value::Null),
        ("solarCompensationEur", json!(0)),
        ("premiumEligibleExportKwh", json!(0)),
        ("premiumValuedExportKwh", json!(0)),
        ("marketPremiumCtTotal", json!(0)),
        ("marketPremiumEur", Value::Null),
        ("marketPremiumCtKwh", Value::Null),
        ("grossReturnEur", Value::Null),
        ("solarMarketValueCtKwh", Value::Null),
        ("marketPriceWeightedCtKwh", Value::Null),
        ("userImportPriceWeightedCtKwh", Value::Null),
        ("marketPriceWeightKwh", json!(0)),
        ("userImportPriceWeightKwh", json!(0)),
        ("marketPriceWeightedCtTotal", json!(0)),
        ("userImportPriceWeightedCtTotal", json!(0)),
    ] {
        m.insert(k.into(), v);
    }
    tariff_compare_acc(&mut m);
    for (k, v) in [
        ("netEur", json!(0)),
        ("slotCount", json!(0)),
        ("incompleteSlots", json!(0)),
        ("estimatedSlots", json!(0)),
        ("sourceKind", Value::Null),
        ("sourceKinds", json!([])),
    ] {
        m.insert(k.into(), v);
    }
    m
}

pub(super) fn add_tariff_compare_fields(t: &mut Obj, slot: &Obj) {
    if truthy(slot.get("variableTariff")) {
        addn(t, "variableTariffSlotCount", 1.0);
    }
    if let Some(p) = slot.get("variablePriceCtKwh").and_then(nn) {
        addn(t, "variablePriceCtSum", p);
        addn(t, "variablePriceSlotCount", 1.0);
    }
    if truthy(slot.get("fixedCompareKey")) {
        addn(t, "fixedCompareSlotCount", 1.0);
    }
}

pub(super) fn finalize_tariff_compare(t: &mut Obj) {
    if t.contains_key("userImportPriceWeightedCtTotal") {
        let v = round2(n0(t, "userImportPriceWeightedCtTotal") / 100.0);
        setn(t, "importPricedCostEur", v);
    }
    let vk = n0(t, "variableImportKwh");
    let v = if vk > 0.0 { jn(round2(n0(t, "variableImportCtTotal") / vk)) } else { Value::Null };
    set(t, "variableImportCtKwh", v);
    let ps = n0(t, "variablePriceSlotCount");
    let v = if ps > 0.0 { jn(round2(n0(t, "variablePriceCtSum") / ps)) } else { Value::Null };
    set(t, "variablePriceAvgCtKwh", v);
    let v = round2(n0(t, "variablePriceCtSum"));
    setn(t, "variablePriceCtSum", v);
    let compared = n0(t, "fixedCompareSlotCount") > 0.0;
    let actual = n0(t, "fixedCompareActualCtTotal");
    let fixed = n0(t, "fixedCompareFixedCtTotal");
    let ckwh = n0(t, "fixedCompareImportKwh");
    let ae = round2(actual / 100.0);
    let fe = round2(fixed / 100.0);
    set(t, "fixedCompareActualEur", if compared { jn(ae) } else { Value::Null });
    set(t, "fixedCompareFixedEur", if compared { jn(fe) } else { Value::Null });
    set(t, "fixedCompareSavingsEur", if compared { jn(round2(fe - ae)) } else { Value::Null });
    set(t, "fixedCompareCtKwh", if compared && ckwh > 0.0 { jn(round2(fixed / ckwh)) } else { Value::Null });
}

/// `finalizeAggregateSums(target, AGGREGATE_SUM_FIELDS, options)`; `tariff` = Summen der Zeile (falls vorhanden).
pub(super) fn finalize_aggregate_sums(t: &mut Obj, tariff: Option<&TariffSums>, exclude: bool) {
    // Mit fester Vergütung sind Beträge und Mengen noch ungerundet: Die Sätze (ct/kWh) kommen aus diesen Summen, sonst
    // würden aus 0,02 kWh zu 28,74 ct „50 ct/kWh“.
    let exact = t.contains_key(feed_in::FIXED_KWH).then(|| t.clone());
    for f in [feed_in::FIXED_KWH, feed_in::BEFORE_KWH] {
        if t.contains_key(f) {
            let v = round2(n0(t, f));
            setn(t, f, v);
        }
    }
    if t.contains_key("fixedCompareSlotCount") {
        finalize_tariff_compare(t);
    }
    if let Some(ts) = tariff {
        t.insert("tariff".into(), Value::Object(ht::finalize_tariff_row(ts, exclude)));
        t.shift_remove("tariffSums");
    }
    if t.contains_key("marketPriceWeightedCtKwh") {
        let w = n0(t, "marketPriceWeightKwh");
        let v = if w > 0.0 { jn(round2(n0(t, "marketPriceWeightedCtTotal") / w)) } else { Value::Null };
        set(t, "marketPriceWeightedCtKwh", v);
    }
    if t.contains_key("userImportPriceWeightedCtKwh") {
        let w = n0(t, "userImportPriceWeightKwh");
        let v = if w > 0.0 { jn(round2(n0(t, "userImportPriceWeightedCtTotal") / w)) } else { Value::Null };
        set(t, "userImportPriceWeightedCtKwh", v);
    }
    for f in sum_fields() {
        if t.contains_key(*f) {
            let v = round2(n0(t, f));
            setn(t, f, v);
        }
    }
    for f in ["marketPriceWeightKwh", "userImportPriceWeightKwh", "marketPriceWeightedCtTotal", "userImportPriceWeightedCtTotal"] {
        if t.contains_key(f) {
            let v = round2(n0(t, f));
            setn(t, f, v);
        }
    }
    if t.contains_key("netEur") {
        let v = round2(n0(t, "exportRevenueEur") - n0(t, "selfConsumptionCostEur"));
        setn(t, "netEur", v);
    }
    if t.contains_key("cyclesAcc") {
        let known = truthy(t.get("cyclesKnown"));
        let acc = n0(t, "cyclesAcc");
        t.shift_remove("cyclesAcc");
        t.shift_remove("cyclesKnown");
        set(t, "cycles", if known { jn(dvhub_types::js::math_round(acc * 100.0) / 100.0) } else { Value::Null });
    }
    if t.contains_key("marketPremiumEur") || t.contains_key("marketPremiumCtTotal") || t.contains_key("premiumValuedExportKwh") {
        let pv = n0(t, "premiumValuedExportKwh");
        let ct = n0(t, "marketPremiumCtTotal");
        set(t, "marketPremiumEur", if pv > 0.0 { jn(round2(ct / 100.0)) } else { Value::Null });
        set(t, "marketPremiumCtKwh", if pv > 0.0 { jn(round2(ct / pv)) } else { Value::Null });
    }
    if t.contains_key("grossReturnEur") {
        let v = round2(n0(t, "netEur") + n0(t, "avoidedImportGrossEur"));
        setn(t, "grossReturnEur", v);
    }
    let rate = |t: &Obj, rev: &str, kwh: &str| {
        let t = exact.as_ref().unwrap_or(t);
        let k = n0(t, kwh);
        if k > 0.0 { jn(round2((n0(t, rev) / k) * 100.0)) } else { Value::Null }
    };
    if t.contains_key("exportPvRevenueEur") {
        let v = rate(t, "exportPvRevenueEur", "exportPvValuedKwh");
        set(t, "exportPvCtKwh", v);
    }
    if t.contains_key("exportBatteryRevenueEur") {
        let v = rate(t, "exportBatteryRevenueEur", "exportBatteryValuedKwh");
        set(t, "exportBatteryCtKwh", v);
    }
    if t.contains_key("exportSecondBatteryRevenueEur") {
        let v = rate(t, "exportSecondBatteryRevenueEur", "exportSecondBatteryValuedKwh");
        set(t, "exportSecondBatteryCtKwh", v);
    }
    if t.contains_key("exportSpotCtKwh") {
        let s = exact.as_ref().unwrap_or(t);
        let valued = n0(s, "exportPvValuedKwh") + n0(s, "exportBatteryValuedKwh") + n0(s, "exportSecondBatteryValuedKwh");
        let v = if valued > 0.0 {
            jn(round2(
                ((n0(s, "exportPvRevenueEur") + n0(s, "exportBatteryRevenueEur") + n0(s, "exportSecondBatteryRevenueEur")) / valued)
                    * 100.0,
            ))
        } else {
            Value::Null
        };
        set(t, "exportSpotCtKwh", v);
    }
    if t.contains_key("spotPriceCtSum") {
        let c = n0(t, "spotPriceSlotCount");
        let v = if c > 0.0 { jn(round2(n0(t, "spotPriceCtSum") / c)) } else { Value::Null };
        set(t, "spotPriceAvgCtKwh", v);
        t.shift_remove("spotPriceCtSum");
        t.shift_remove("spotPriceSlotCount");
    }
}

/// Zeile mit ihren Tarif-Summen.
#[derive(Clone)]
pub(super) struct RowAcc {
    pub(super) m: Obj,
    pub(super) tariff: TariffSums,
}

/// `createRowsAccumulator(view, resolveCapacityKwhForTs)`.
pub(super) struct RowsAcc {
    pub(super) view: String,
    pub(super) order: Vec<String>,
    pub(super) rows: HashMap<String, RowAcc>,
}

impl RowsAcc {
    pub(super) fn new(view: &str) -> Self {
        Self { view: view.to_string(), order: Vec::new(), rows: HashMap::new() }
    }

    pub(super) fn add(&mut self, slot: &Obj, cap_kwh: Option<f64>, fixed: Option<&FixedFeedIn>) {
        let ms = ms_of(slot);
        let (key, label) = match self.view.as_str() {
            "week" | "month" => {
                let k = local_date(ms);
                (k.clone(), k)
            }
            "year" => {
                let k = local_month(ms);
                (k.clone(), k)
            }
            "all" => {
                let k = local_year(ms);
                (k.clone(), k)
            }
            _ => (ts_of(slot).to_string(), local_time_label(ms)),
        };
        if !self.rows.contains_key(&key) {
            let with_fee = self.view != "day";
            self.rows.insert(key.clone(), RowAcc { m: build_row(&key, &label), tariff: ht::create_tariff_sums(false, with_fee) });
            self.order.push(key.clone());
        }
        let Some(r) = self.rows.get_mut(&key) else { return };
        let row = &mut r.m;
        for f in sum_fields() {
            if *f == "solarCompensationEur" || *f == "netEur" {
                continue;
            }
            addn(row, f, n0(slot, f));
        }
        let mw = n0(slot, "pvShareKwh") + n0(slot, "batteryShareKwh") + n0(slot, "secondBatteryShareKwh") + n0(slot, "exportKwh");
        let mp = number(slot.get("marketPriceCtKwh"));
        if mp.is_finite() && mw > 0.0 {
            addn(row, "marketPriceWeightKwh", mw);
            addn(row, "marketPriceWeightedCtTotal", mw * mp);
        }
        if slot.get("marketPriceCtKwh").is_some_and(|v| !v.is_null()) && mp.is_finite() {
            addn(row, "spotPriceCtSum", mp);
            addn(row, "spotPriceSlotCount", 1.0);
        }
        let iw = n0(slot, "importKwh");
        if truthy(slot.get("importPriceKnown")) && iw > 0.0 {
            addn(row, "userImportPriceWeightKwh", iw);
            addn(row, "userImportPriceWeightedCtTotal", iw * number(slot.get("userImportPriceCtKwh")));
        }
        add_tariff_compare_fields(row, slot);
        ht::add_slot_to_tariff_sums(&mut r.tariff, slot);
        let row = &mut r.m;
        if let Some(cap) = cap_kwh
            && cap.is_finite()
            && cap > 0.0
        {
            let bd = number(slot.get("batteryDischargeKwh"));
            addn(row, "cyclesAcc", (if bd.is_nan() { 0.0 } else { bd }).max(0.0) / cap);
            set(row, "cyclesKnown", json!(true));
        }
        addn(row, "slotCount", 1.0);
        if let Some(fixed) = fixed {
            add_fixed_kwh(row, slot, fixed);
        }
        if self.view == "day"
            && let Some(ct) = slot.get(feed_in::SLOT_FIELD)
        {
            set(row, feed_in::SLOT_FIELD, ct.clone());
        }
        if truthy(slot.get("incomplete")) {
            addn(row, "incompleteSlots", 1.0);
        }
        if truthy(slot.get("estimated")) {
            addn(row, "estimatedSlots", 1.0);
        }
        let mut kinds: BTreeSet<String> = row
            .get("sourceKinds")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        if let Some(k @ ("local_live" | "vrm_import")) = slot.get("sourceKind").and_then(Value::as_str) {
            kinds.insert(k.to_string());
        }
        if let Some(a) = slot.get("sourceKinds").and_then(Value::as_array) {
            for k in a {
                if truthy(Some(k)) {
                    kinds.insert(to_js_string(Some(k)));
                }
            }
        }
        let sk = match kinds.len() {
            1 => json!(kinds.iter().next()),
            0 => Value::Null,
            _ => json!("mixed"),
        };
        set(row, "sourceKinds", json!(kinds.into_iter().collect::<Vec<_>>()));
        set(row, "sourceKind", sk);
    }

    pub(super) fn finish(&self, exclude: bool) -> Vec<Obj> {
        self.order
            .iter()
            .filter_map(|k| self.rows.get(k))
            .map(|r| {
                let mut m = r.m.clone();
                finalize_aggregate_sums(&mut m, Some(&r.tariff), exclude);
                if self.view == "day" && m.shift_remove(feed_in::SLOT_FIELD).is_some() {
                    // Die Apps zählen die Viertelstunden des Tages zusammen („bis jetzt“): Beträge ungerundet lassen.
                    for k in [
                        "exportRevenueEur",
                        "exportPvRevenueEur",
                        "exportBatteryRevenueEur",
                        "exportSecondBatteryRevenueEur",
                        "opportunityCostEur",
                        "opportunityCostPvEur",
                        "opportunityCostBatteryEur",
                    ] {
                        set(&mut m, k, cp(&r.m, k));
                    }
                    let net = n0(&m, "exportRevenueEur") - n0(&m, "selfConsumptionCostEur");
                    setn(&mut m, "netEur", net);
                    let gross = net + n0(&m, "avoidedImportGrossEur");
                    setn(&mut m, "grossReturnEur", gross);
                }
                m
            })
            .collect()
    }

    /// `exportState()` → `[[key, row], …]` (Zeile mit `tariffSums`).
    pub(super) fn export_state(&self) -> Value {
        Value::Array(
            self.order
                .iter()
                .filter_map(|k| self.rows.get(k).map(|r| (k, r)))
                .map(|(k, r)| {
                    let mut m = r.m.clone();
                    m.insert("tariffSums".into(), serde_json::to_value(&r.tariff).unwrap_or(Value::Null));
                    json!([k, m])
                })
                .collect(),
        )
    }

    pub(super) fn import_state(&mut self, entries: &Value) {
        self.order.clear();
        self.rows.clear();
        for e in entries.as_array().map(Vec::as_slice).unwrap_or_default() {
            let key = e.get(0).map(|k| to_js_string(Some(k))).unwrap_or_default();
            let mut m = as_obj(e.get(1).cloned().unwrap_or(Value::Null));
            let tariff = m.shift_remove("tariffSums").and_then(|t| serde_json::from_value(t).ok()).unwrap_or_default();
            if !self.rows.contains_key(&key) {
                self.order.push(key.clone());
            }
            self.rows.insert(key, RowAcc { m, tariff });
        }
    }
}

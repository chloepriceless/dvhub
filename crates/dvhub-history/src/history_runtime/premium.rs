//! Marktwerte und Marktprämie.

use super::*;

// ── Marktwerte und Prämie ─────────────────────────────────────────────────

pub(super) fn summarize_solar_market_value(year: i64, rows: &[Obj], smv: &Value) -> Value {
    let annual = smv.get("annualCtKwhByYear").cloned().unwrap_or(json!({}));
    let monthly = smv.get("monthlyCtKwhByMonth").cloned().unwrap_or(json!({}));
    let mv_of = |label: &Value| number(monthly.get(to_js_string(Some(label))));
    let available = rows.iter().filter(|r| mv_of(r.get("label").unwrap_or(&Value::Null)).is_finite()).count() as f64;
    let official = number(annual.get(year.to_string()));
    if official.is_finite() {
        return json!({ "year": year, "annualCtKwh": jn(round2(official)), "source": "official_annual", "availableMonths": jn(available) });
    }
    let running = smv.get("runningAnnualCtKwh");
    if running.is_some_and(|v| !v.is_null()) && number(running).is_finite() {
        return json!({ "year": year, "annualCtKwh": jn(round2(number(running))), "source": "running_national", "availableMonths": jn(available) });
    }
    let (mut wct, mut wk) = (0.0, 0.0);
    for r in rows {
        let ct = mv_of(r.get("label").unwrap_or(&Value::Null));
        let e = n0(r, "exportKwh");
        if !ct.is_finite() || e <= 0.0 {
            continue;
        }
        wct += ct * e;
        wk += e;
    }
    if wk <= 0.0 {
        return Value::Null;
    }
    json!({ "year": year, "annualCtKwh": jn(round2(wct / wk)), "source": "derived_monthly_weighted", "availableMonths": jn(available) })
}

/// `applySolarMarketValues` (nur Jahr) – ändert Zeilen, Kennzahlen und meta an Ort und Stelle.
pub(super) fn apply_solar_market_values(rows: &mut [Obj], view: &str, date: &str, kpis: &mut Obj, meta: &mut Obj, smv: &Value) {
    if view != "year" {
        return;
    }
    let Some((year, _, _)) = start_of_year(date).as_deref().and_then(parse_date_only) else { return };
    let monthly = smv.get("monthlyCtKwhByMonth").cloned().unwrap_or(json!({}));
    for row in rows.iter_mut() {
        let ct = number(monthly.get(to_js_string(row.get("label"))));
        let e = n0(row, "exportKwh");
        let comp = if ct.is_finite() && e > 0.0 { round2((e * ct) / 100.0) } else { 0.0 };
        set(row, "solarMarketValueCtKwh", opt(finite_opt(ct)));
        setn(row, "solarCompensationEur", comp);
    }
    let smv_sum = summarize_solar_market_value(year, rows, smv);
    let comp = if smv_sum.get("source").and_then(Value::as_str) == Some("official_annual") {
        round2((n0(kpis, "exportKwh") * num0(smv_sum.get("annualCtKwh"))) / 100.0)
    } else {
        round2(rows.iter().map(|r| n0(r, "solarCompensationEur")).sum::<f64>())
    };
    setn(kpis, "solarCompensationEur", comp);
    set(meta, "solarMarketValue", smv_sum);
}

/// Börsenpreis der Viertelstunde für die Marktprämie; `NaN` bei fester Vergütung, denn dazu gibt es keine Prämie.
fn premium_price(slot: &Obj) -> f64 {
    if slot.contains_key(feed_in::SLOT_FIELD) { f64::NAN } else { number(slot.get("marketPriceCtKwh")) }
}

/// Förderfähige kWh je Monat (`eligibleExportKwhByMonth`), sortiert nach Monat.
pub(super) fn eligible_export_kwh_by_month(slots: &[Obj], months: &[String]) -> BTreeMap<String, f64> {
    let mut out: BTreeMap<String, f64> = BTreeMap::new();
    // Node: Map in Einfügereihenfolge; die Slots sind zeitlich sortiert, also auch die Monate.
    for (s, mk) in slots.iter().zip(months) {
        let price = premium_price(s);
        if s.get("marketPriceCtKwh").is_none_or(Value::is_null) || !price.is_finite() || price < 0.0 {
            continue;
        }
        let kwh = n0(s, "exportKwh");
        // NaN zählt wie in Node nicht (`!(kwh > 0)`).
        if kwh.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
            continue;
        }
        *out.entry(mk.clone()).or_insert(0.0) += kwh;
    }
    out
}

pub(super) fn premium_eligible_sum(slots: &[Obj]) -> f64 {
    round2(slots.iter().fold(0.0, |sum, s| {
        let p = premium_price(s);
        if !p.is_finite() || p < 0.0 { sum } else { sum + n0(s, "exportKwh") }
    }))
}

pub(super) fn mp_meta(meta: &mut Obj) -> &mut Obj {
    if !meta.get("marketPremium").is_some_and(Value::is_object) {
        meta.insert("marketPremium".into(), json!({}));
    }
    meta.get_mut("marketPremium").and_then(Value::as_object_mut).expect("Objekt")
}

/// `applyAnnualMarketPremium` (nur Jahr).
pub(super) fn apply_annual_market_premium(
    slots: &[Obj],
    months: &[String],
    kpis: &mut Obj,
    meta: &mut Obj,
    pricing: &Value,
    wav: &Value,
    current_date: &str,
) {
    let selected = meta.get("selectedDate").and_then(Value::as_str).and_then(start_of_year).and_then(|s| parse_date_only(&s)).map(|p| p.0);
    let current = start_of_year(current_date).and_then(|s| parse_date_only(&s)).map(|p| p.0);
    let smv = meta.get("solarMarketValue").cloned().unwrap_or(Value::Null);
    let src = smv.get("source").and_then(Value::as_str);
    let official = (src == Some("official_annual")).then(|| round2(num0(smv.get("annualCtKwh"))));
    let derived = (matches!(src, Some("derived_monthly_weighted" | "running_national"))
        && selected.is_some()
        && current.is_some()
        && selected == current)
        .then(|| round2(num0(smv.get("annualCtKwh"))));
    let annual = official.or(derived);
    let w = wav.get("weightedApplicableValueCtKwh").and_then(nn);
    let monthly = meta.get("solarMarketValueMonthlyCtKwhByMonth").cloned().unwrap_or(json!({}));
    let mode = market_value_mode(pricing);
    let eligible = premium_eligible_sum(slots);
    let available = num0(smv.get("availableMonths"));
    let plant_counts = |m: &mut Obj| {
        set(m, "configuredPlantCount", wav.get("configuredPlantCount").cloned().unwrap_or(Value::Null));
        set(m, "resolvedPlantCount", wav.get("resolvedPlantCount").cloned().unwrap_or(Value::Null));
    };
    if mode == "monthly"
        && let Some(w) = w
    {
        let (mut valued, mut prem_ct, mut wmv) = (0.0, 0.0, 0.0);
        for (s, mk) in slots.iter().zip(months) {
            let p = premium_price(s);
            let e = n0(s, "exportKwh");
            let mmv = number(monthly.get(mk.as_str()));
            if !p.is_finite() || p < 0.0 || e <= 0.0 || !mmv.is_finite() {
                continue;
            }
            valued += e;
            prem_ct += e * (w - mmv);
            wmv += e * mmv;
        }
        let valued = round2(valued);
        let cfg_annual = (valued > 0.0).then(|| round2(wmv / valued));
        let eur = (valued > 0.0).then(|| round2(prem_ct / 100.0));
        let ctk = (valued > 0.0).then(|| round2(prem_ct / valued));
        let source = if valued > 0.0 { json!("configured_monthly") } else { Value::Null };
        set(kpis, "annualMarketValueCtKwh", opt(cfg_annual));
        set(kpis, "weightedApplicableValueCtKwh", jn(w));
        setn(kpis, "premiumEligibleExportKwh", eligible);
        setn(kpis, "premiumValuedExportKwh", valued);
        set(kpis, "marketPremiumEur", opt(eur));
        set(kpis, "marketPremiumCtKwh", opt(ctk));
        setn(kpis, "marketPremiumCtTotal", if valued > 0.0 { round2(prem_ct) } else { 0.0 });
        let mut mp = Obj::new();
        set(&mut mp, "source", source);
        set(&mut mp, "annualMarketValueCtKwh", opt(cfg_annual));
        set(&mut mp, "weightedApplicableValueCtKwh", jn(w));
        setn(&mut mp, "premiumEligibleExportKwh", eligible);
        setn(&mut mp, "premiumValuedExportKwh", valued);
        set(&mut mp, "marketPremiumEur", opt(eur));
        set(&mut mp, "marketPremiumCtKwh", opt(ctk));
        setn(&mut mp, "availableMarketValueMonths", available);
        plant_counts(&mut mp);
        set(meta, "marketPremium", Value::Object(mp));
        return;
    }
    let mut valued = 0.0;
    let mut eur = None;
    let mut ctk = None;
    let mut source = if official.is_some() { json!("official_annual") } else { Value::Null };
    if let (Some(o), Some(w)) = (official, w) {
        valued = eligible;
        eur = (eligible > 0.0).then(|| round2((eligible * (w - o)) / 100.0));
        ctk = (eligible > 0.0).then(|| round2(w - o));
    } else if let (Some(d), Some(w)) = (derived, w) {
        valued = eligible;
        ctk = (eligible > 0.0).then(|| round2(w - d));
        eur = match ctk {
            Some(c) if eligible > 0.0 => Some(round2((eligible * c) / 100.0)),
            _ => None,
        };
        source = if eligible > 0.0 { json!("derived_monthly_running") } else { Value::Null };
    }
    set(kpis, "annualMarketValueCtKwh", opt(annual));
    set(kpis, "weightedApplicableValueCtKwh", opt(w));
    setn(kpis, "premiumEligibleExportKwh", eligible);
    setn(kpis, "premiumValuedExportKwh", valued);
    set(kpis, "marketPremiumEur", opt(eur));
    set(kpis, "marketPremiumCtKwh", opt(ctk));
    setn(
        kpis,
        "marketPremiumCtTotal",
        match ctk {
            Some(c) if valued > 0.0 => round2(valued * c),
            _ => 0.0,
        },
    );
    let mut mp = Obj::new();
    set(&mut mp, "source", source);
    set(&mut mp, "marketValueMode", json!(mode));
    set(&mut mp, "annualMarketValueCtKwh", opt(annual));
    set(&mut mp, "weightedApplicableValueCtKwh", opt(w));
    setn(&mut mp, "premiumEligibleExportKwh", eligible);
    setn(&mut mp, "premiumValuedExportKwh", valued);
    set(&mut mp, "marketPremiumEur", opt(eur));
    set(&mut mp, "marketPremiumCtKwh", opt(ctk));
    setn(&mut mp, "availableMarketValueMonths", available);
    plant_counts(&mut mp);
    set(meta, "marketPremium", Value::Object(mp));
}

/// `applyPeriodPremiumDisplay`.
pub(super) fn apply_period_premium_display(
    view: &str,
    date: &str,
    slots: &[Obj],
    months: &[String],
    kpis: &mut Obj,
    meta: &mut Obj,
    pricing: &Value,
    w: Option<f64>,
) {
    if view == "day" {
        return;
    }
    let annual_by_year = meta.get("solarMarketValueAnnualCtKwhByYear").cloned().unwrap_or(json!({}));
    let monthly = meta.get("solarMarketValueMonthlyCtKwhByMonth").cloned().unwrap_or(json!({}));
    let mode = market_value_mode(pricing);
    set(mp_meta(meta), "marketValueMode", json!(mode));
    let eligible = premium_eligible_sum(slots);
    if view == "year" {
        set(kpis, "weightedApplicableValueCtKwh", opt(w.map(round2)));
        let a = number(kpis.get("annualMarketValueCtKwh"));
        set(kpis, "periodMarketValueCtKwh", if a.is_finite() { jn(round2(a)) } else { Value::Null });
        let src = mp_meta(meta).get("source").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
        set(mp_meta(meta), "displaySource", src);
        return;
    }
    let Some(w) = w else {
        set(kpis, "weightedApplicableValueCtKwh", Value::Null);
        setn(kpis, "premiumEligibleExportKwh", eligible);
        set(kpis, "periodMarketValueCtKwh", Value::Null);
        set(kpis, "marketPremiumEur", Value::Null);
        set(kpis, "marketPremiumCtKwh", Value::Null);
        let m = mp_meta(meta);
        setn(m, "premiumEligibleExportKwh", eligible);
        set(m, "displaySource", Value::Null);
        return;
    };
    let finish = |kpis: &mut Obj, meta: &mut Obj, period: Option<f64>, ctk: Option<f64>, display: Value| {
        let eur = match ctk {
            Some(c) if eligible > 0.0 => Some(round2((eligible * c) / 100.0)),
            _ => None,
        };
        setn(kpis, "weightedApplicableValueCtKwh", round2(w));
        setn(kpis, "premiumEligibleExportKwh", eligible);
        set(kpis, "periodMarketValueCtKwh", opt(period));
        set(kpis, "marketPremiumEur", opt(eur));
        set(kpis, "marketPremiumCtKwh", opt(ctk));
        let m = mp_meta(meta);
        setn(m, "premiumEligibleExportKwh", eligible);
        set(m, "displaySource", display);
    };
    let selected_year = start_of_year(date).and_then(|s| parse_date_only(&s)).map(|p| p.0);
    if view == "month" {
        let sel_month = start_of_month(date).map(|s| s[..7].to_string()).unwrap_or_default();
        let mmv = number(monthly.get(&sel_month));
        if mode == "monthly" {
            let ctk = mmv.is_finite().then(|| round2(w - mmv));
            finish(
                kpis,
                meta,
                mmv.is_finite().then(|| round2(mmv)),
                ctk,
                if mmv.is_finite() { json!("official_monthly_configured") } else { Value::Null },
            );
            return;
        }
        let official = number(selected_year.and_then(|y| annual_by_year.get(y.to_string())));
        if official.is_finite() {
            let ctk = round2(w - official);
            let eur = (eligible > 0.0).then(|| round2((eligible * ctk) / 100.0));
            setn(kpis, "weightedApplicableValueCtKwh", round2(w));
            setn(kpis, "premiumEligibleExportKwh", eligible);
            setn(kpis, "periodMarketValueCtKwh", round2(official));
            set(kpis, "marketPremiumEur", opt(eur));
            setn(kpis, "marketPremiumCtKwh", ctk);
            let m = mp_meta(meta);
            setn(m, "premiumEligibleExportKwh", eligible);
            set(m, "displaySource", json!("official_annual"));
            return;
        }
        let ctk = mmv.is_finite().then(|| round2(w - mmv));
        finish(
            kpis,
            meta,
            mmv.is_finite().then(|| round2(mmv)),
            ctk,
            if mmv.is_finite() { json!("official_monthly") } else { Value::Null },
        );
        return;
    }
    if view == "week" {
        let (mut e, mut wct, mut missing) = (0.0, 0.0, false);
        for (s, mk) in slots.iter().zip(months) {
            let p = premium_price(s);
            if !(p.is_finite() && p >= 0.0 && n0(s, "exportKwh") > 0.0) {
                continue;
            }
            let mmv = number(monthly.get(mk.as_str()));
            let x = n0(s, "exportKwh");
            if !mmv.is_finite() {
                missing = true;
                continue;
            }
            e += x;
            wct += x * mmv;
        }
        let period = (!missing && e > 0.0).then(|| round2(wct / e));
        let ctk = period.map(|p| round2(w - p));
        finish(kpis, meta, period, ctk, if period.is_some() { json!("weighted_monthly") } else { Value::Null });
    }
}

/// `applyMarketPremiumResult` (M34, C5).
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_market_premium_result(
    view: &str,
    kpis: &mut Obj,
    meta: &mut Obj,
    rows: &mut [Obj],
    slots: &[Obj],
    months: &[String],
    range: &ViewRange,
    mode: &str,
    av: &Value,
    mv: &crate::market_premium::MarketValues,
) {
    if view == "day" {
        return;
    }
    let by_month = eligible_export_kwh_by_month(slots, months);
    let display: Vec<String> = if view == "all" { by_month.keys().cloned().collect() } else { months_of_range(range) };
    let months: Vec<MonthKwh> = by_month.iter().map(|(m, k)| MonthKwh { month: m.clone(), eligible_kwh: *k }).collect();
    let result = compute_market_premium(mode, &months, av, mv, Some(&display));
    let eur = result.get("premiumEur").and_then(nn);
    let eligible = num0(result.get("eligibleKwh"));
    set(kpis, "marketPremium", result.clone());
    set(kpis, "premiumEligibleExportKwh", result.get("eligibleKwh").cloned().unwrap_or(Value::Null));
    set(kpis, "weightedApplicableValueCtKwh", opt(result.get("applicableValueCtKwh").and_then(nn).map(round2)));
    set(kpis, "periodMarketValueCtKwh", opt(result.get("marketValueCtKwh").and_then(nn).map(round2)));
    set(kpis, "marketPremiumEur", result.get("premiumEur").cloned().unwrap_or(Value::Null));
    set(kpis, "marketPremiumCtKwh", result.get("premiumCtKwh").cloned().unwrap_or(Value::Null));
    setn(kpis, "marketPremiumCtTotal", eur.map_or(0.0, |e| round2(e * 100.0)));
    setn(kpis, "premiumValuedExportKwh", if eur.is_none() { 0.0 } else { eligible });
    if view == "year" || view == "all" {
        let p = kpis.get("periodMarketValueCtKwh").cloned().unwrap_or(Value::Null);
        set(kpis, "annualMarketValueCtKwh", p);
    }
    let r = |k: &str| result.get(k).cloned().unwrap_or(Value::Null);
    let wav = kpis.get("weightedApplicableValueCtKwh").cloned().unwrap_or(Value::Null);
    let pmv = kpis.get("periodMarketValueCtKwh").cloned().unwrap_or(Value::Null);
    let m = mp_meta(meta);
    for (k, v) in [
        ("marketValueMode", r("mode")),
        ("source", r("marketValueKind")),
        ("displaySource", r("marketValueKind")),
        ("provisional", r("provisional")),
        ("runningMonths", r("runningMonths")),
        ("reason", r("reason")),
        ("unchecked", r("unchecked")),
        ("premiumEligibleExportKwh", r("eligibleKwh")),
        ("marketPremiumEur", r("premiumEur")),
        ("marketPremiumCtKwh", r("premiumCtKwh")),
        ("premiumCtKwhExact", r("premiumCtKwhExact")),
        ("weightedApplicableValueCtKwh", wav),
        ("annualMarketValueCtKwh", pmv),
    ] {
        m.insert(k.into(), v);
    }
    let months_all = months;
    for row in rows.iter_mut() {
        let key = match row.get("key").filter(|v| !v.is_null()).or_else(|| row.get("label")) {
            Some(v) if !v.is_null() => to_js_string(Some(v)),
            _ => String::new(),
        };
        let kb = key.as_bytes();
        let digits = |r: std::ops::Range<usize>| kb.get(r).is_some_and(|s| s.iter().all(u8::is_ascii_digit));
        let row_months: Vec<MonthKwh> = if kb.len() == 4 && digits(0..4) {
            months_all.iter().filter(|m| m.month.starts_with(&format!("{key}-"))).cloned().collect()
        } else if kb.len() == 7 && digits(0..4) && kb[4] == b'-' && digits(5..7) {
            vec![MonthKwh { month: key.clone(), eligible_kwh: by_month.get(&key).copied().unwrap_or(0.0) }]
        } else if kb.len() == 10 && is_date_only(&key) {
            vec![MonthKwh { month: key[..7].to_string(), eligible_kwh: n0(row, "premiumEligibleExportKwh") }]
        } else {
            continue;
        };
        let disp: Vec<String> = row_months.iter().map(|m| m.month.clone()).collect();
        let rr = compute_market_premium(mode, &row_months, av, mv, Some(&disp));
        let reur = rr.get("premiumEur").and_then(nn);
        set(row, "marketPremiumEur", rr.get("premiumEur").cloned().unwrap_or(Value::Null));
        set(row, "marketPremiumCtKwh", rr.get("premiumCtKwh").cloned().unwrap_or(Value::Null));
        setn(row, "marketPremiumCtTotal", reur.map_or(0.0, |e| round2(e * 100.0)));
        setn(row, "premiumValuedExportKwh", if reur.is_none() { 0.0 } else { num0(rr.get("eligibleKwh")) });
    }
}

/// `capPvKpisForDisplay(slots, kpis, capKwp, slotHours)`.
pub(super) fn cap_pv_kpis_for_display(slots: &[Obj], kpis: &mut Obj, cap_kwp: Option<f64>, slot_hours: f64) {
    let Some(cap) = cap_kwp.filter(|c| c.is_finite() && *c > 0.0) else { return };
    let cap_slot = cap * slot_hours;
    let (mut pv, mut pv_ac, mut d, mut b, mut b2, mut gr) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for s in slots {
        let p = n0(s, "pvKwh");
        let ratio = if p > cap_slot && p > 0.0 { cap_slot / p } else { 1.0 };
        pv += p.min(cap_slot);
        pv_ac += n0(s, "pvAcKwh") * ratio;
        d += n0(s, "solarDirectUseKwh") * ratio;
        b += n0(s, "solarToBatteryKwh") * ratio;
        b2 += n0(s, "secondSolarToBatteryKwh") * ratio;
        gr += n0(s, "solarToGridKwh") * ratio;
    }
    setn(kpis, "pvKwh", round2(pv));
    setn(kpis, "pvAcKwh", round2(pv_ac));
    setn(kpis, "solarDirectUseKwh", round2(d));
    setn(kpis, "solarToBatteryKwh", round2(b));
    setn(kpis, "secondSolarToBatteryKwh", round2(b2));
    setn(kpis, "solarToGridKwh", round2(gr));
    setn(kpis, "pvCapKwp", cap);
}

//! Rechenstand eines `getSummary`-Aufrufs: Bewertung und Summierung der Viertelstunden.

use super::*;

/// Rechenstand eines `getSummary`-Aufrufs (Node: die `let`-Variablen in `getSummary`).
pub(super) struct Calc<'a> {
    pub(super) _deps: &'a HistoryDeps,
    /// `false`: Anbieterpreise noch nicht geladen, nichts in die Monatsablage schreiben.
    pub(super) cacheable: bool,
    /// Ein Anbieter-Tarif wird benutzt: eigene Rechenstufe im Prüfwert der Monatsablage.
    pub(super) provider_tariff: bool,
    pub(super) view: String,
    pub(super) range: ViewRange,
    pub(super) pricing: Value,
    pub(super) tariff: Arc<dyn TariffModel>,
    pub(super) neg_rule: NegPriceRule,
    pub(super) ev_full: Option<f64>,
    pub(super) ev_partial: Option<f64>,
    pub(super) weighted_av: Option<f64>,
    pub(super) smv_monthly: Value,
    pub(super) pv_cost: f64,
    pub(super) battery_cost: Option<f64>,
    /// Bewertung der Einspeisung (Issue #49).
    pub(super) feed_in: FeedIn,
    pub(super) stages: Vec<dvhub_control::battery_stages::BatteryStage>,
    pub(super) capacity_fallback: Option<f64>,
    pub(super) consecutive_neg_hours: f64,
    /// Stundenindex (ms / 3,6 Mio.) der zuletzt gewerteten Stunde der Negativpreisfolge (S13: Messlücken unterbrechen).
    pub(super) last_neg_hour: Option<i64>,
    pub(super) comparison_by_date: HashMap<String, Value>,
    pub(super) comparison_source_by_key: HashMap<String, Value>,
    pub(super) tariff_mode_by_date: HashMap<String, String>,
    pub(super) tariff_day_by_date: HashMap<String, Obj>,
    pub(super) kpi: Obj,
    pub(super) detail_sums: TariffSums,
    pub(super) month_sums: Option<BTreeMap<String, TariffSums>>,
    pub(super) missing_import: f64,
    pub(super) missing_market: f64,
    pub(super) incomplete: f64,
    pub(super) estimated: f64,
    pub(super) slot_count: f64,
    pub(super) rows: RowsAcc,
    pub(super) active_export_months: Vec<String>,
    pub(super) local_live_slots: f64,
    pub(super) vrm_import_slots: f64,
    pub(super) vrm_runs: Vec<(i64, i64)>,
    pub(super) vrm_slots: f64,
    pub(super) last_from_vrm: bool,
    pub(super) keep_full: bool,
    pub(super) slots: Vec<Obj>,
}

impl Calc<'_> {
    pub(super) fn in_range(&self, ms: i64) -> bool {
        let d = local_date(ms);
        d >= self.range.start_date && d < self.range.end_date_exclusive
    }

    /// `feedNegPriceStreak(prePassSlots, priceIndex, result)`.
    pub(super) fn feed_neg_price_streak(&mut self, slots: &[Value], index: &PriceIndex, result: &mut HashMap<String, bool>) {
        let mut by_hour: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
        for s in slots {
            let ts = to_js_string(s.get("ts"));
            let ms = parse_ms(&ts).unwrap_or(0);
            let key = iso(ms);
            let hk = format!("{}-{}-{}-{}", &key[0..4], &key[5..7], &key[8..10], &key[11..13]);
            by_hour.entry(hk).or_default().push(s);
        }
        for (hk, list) in &by_hour {
            // Abweichung S13-Historie (auch in Node): Stunden ohne Energiewert zwischen zwei Stunden mit Werten
            // gehören zur Folge; sie zählen nach dem Preisraster (negativ = weiter, sonst Unterbrechung).
            let hour = parse_ms(&format!("{}-{}-{}T{}:00:00Z", &hk[0..4], &hk[5..7], &hk[8..10], &hk[11..13])).map(|ms| ms / 3_600_000);
            if let (Some(prev), Some(h)) = (self.last_neg_hour, hour)
                && h > prev + 1
            {
                if h - prev > 25 {
                    self.consecutive_neg_hours = 0.0;
                } else {
                    for g in (prev + 1)..h {
                        let (mut gs, mut gc) = (0.0, 0.0);
                        for q in 0..4 {
                            if let Some(p) = index.price_ct(&iso(g * 3_600_000 + q * 900_000)) {
                                gs += p;
                                gc += 1.0;
                            }
                        }
                        let gneg = gc > 0.0 && (gs / gc) < 0.0;
                        self.consecutive_neg_hours = if gneg { self.consecutive_neg_hours + 1.0 } else { 0.0 };
                    }
                }
            }
            if hour.is_some() {
                self.last_neg_hour = hour;
            }
            let (mut sum, mut cnt) = (0.0, 0.0);
            for s in list {
                if let Some(p) = index.price_ct(&to_js_string(s.get("ts"))) {
                    sum += p;
                    cnt += 1.0;
                }
            }
            let neg = cnt > 0.0 && (sum / cnt) < 0.0;
            self.consecutive_neg_hours = if neg { self.consecutive_neg_hours + 1.0 } else { 0.0 };
            let year: i64 = hk[0..4].parse().unwrap_or(0);
            let affected = is_negative_price_slot_affected(&self.neg_rule, f64::NAN, self.consecutive_neg_hours, Some(year));
            for s in list {
                let ts = to_js_string(s.get("ts"));
                if self.in_range(parse_ms(&ts).unwrap_or(0)) {
                    result.insert(ts, affected);
                }
            }
        }
    }

    pub(super) fn neg_price_affected_for(&mut self, slots: &[Value], index: &PriceIndex) -> HashMap<String, bool> {
        let mut result = HashMap::new();
        if self.neg_rule.rule == "none" {
            return result;
        }
        if self.neg_rule.rule == "15min" {
            for s in slots {
                let ts = to_js_string(s.get("ts"));
                if !self.in_range(parse_ms(&ts).unwrap_or(0)) {
                    continue;
                }
                let p = index.price_ct(&ts);
                result.insert(ts, p.is_some_and(|p| p < 0.0));
            }
            return result;
        }
        self.feed_neg_price_streak(slots, index, &mut result);
        result
    }

    pub(super) fn comparison_for_date(&mut self, d: &str) -> Value {
        if let Some(v) = self.comparison_by_date.get(d) {
            return v.clone();
        }
        // Ohne Zone aufgerufen wie Node `history-runtime.js:2129–2136` (kein `options`) → Port-Default rechnet Berlin.
        let cmp = self.tariff.resolve_comparison_fixed_price_for_date(d, &self.pricing);
        let out = if cmp.is_object() {
            let mut key = format!(
                "{}|{}|{}",
                to_js_string(cmp.get("source")),
                match cmp.get("periodId") {
                    None | Some(Value::Null) => String::new(),
                    v => to_js_string(v),
                },
                to_js_string(cmp.get("ctKwh"))
            );
            // Zeitzonen-Zeitraum (A-P14-23): Beginn dazu, Kennungen dürfen sich wiederholen; sonst Schlüssel wie Node.
            if let Some(start) = cmp.get("startDate").and_then(Value::as_str) {
                key.push('|');
                key.push_str(start);
            }
            self.comparison_source_by_key.entry(key.clone()).or_insert_with(|| cmp.clone());
            let mut m = as_obj(cmp);
            m.insert("key".into(), json!(key));
            Value::Object(m)
        } else {
            Value::Null
        };
        self.comparison_by_date.insert(d.to_string(), out.clone());
        out
    }

    /// `enrichSlot(slot, priceIndex, negPriceAffectedByTs)`.
    pub(super) fn enrich(&mut self, slot: Obj, index: &PriceIndex, neg: &HashMap<String, bool>) -> Obj {
        let ts = ts_of(&slot).to_string();
        let ms = parse_ms(&ts).unwrap_or(0);
        let market = finite_opt(match index.price(&ts) {
            None => f64::NAN,
            Some(v) => number(Some(v)),
        });
        let user_import_raw = self.tariff.resolve_user_import_price_ct_kwh_for_slot(&ts, market, &self.pricing);
        let user_import = user_import_raw.filter(|x| x.is_finite());
        let month_key = local_month(ms);
        let monthly_mv = number(self.smv_monthly.get(&month_key));
        let (desc, desc_mode, price_source) = self.describe_slot_tariff(&ts, ms, user_import);
        let tc = self.slot_tariff_compare(&slot, &ts, ms, market, user_import, &desc, &desc_mode);
        let (v, flows) = self.slot_values(&slot, &ts, market, user_import, tc.ui, monthly_mv, neg);
        let mut out = slot;
        self.write_value_fields(&mut out, &v, market, user_import);
        write_compare_fields(&mut out, &tc);
        write_tariff_fields(&mut out, &tc, &desc, price_source, flows);
        finish_slot_flags(&mut out, &v);
        out
    }

    /// Tarif-Beschreibung der Viertelstunde und Preisquelle (`slotPriceSource` / `slotModule3Delta`).
    fn describe_slot_tariff(&self, ts: &str, ms: i64, user_import: Option<f64>) -> (Obj, String, Value) {
        let mut desc = as_obj(self.tariff.describe_user_import_tariff_for_slot(ts, &self.pricing));
        let desc_mode = desc.get("mode").and_then(Value::as_str).unwrap_or_default().to_string();
        // slotPriceSource / slotModule3Delta
        let price_source: Value = match desc_mode.as_str() {
            "dynamic" => json!("tariff"),
            // Zeitzonen-Tarif (A-P14-23): Preis aus Band oder Standard-Preis des Zeitraums.
            "fixed" if is_tou(&desc) => json!("tou"),
            "fixed" => json!("fixed"),
            _ => {
                if self.tariff.provider_slot_at(ms) {
                    json!("provider")
                } else if user_import.is_some() {
                    json!("estimate")
                } else {
                    Value::Null
                }
            }
        };
        if desc_mode == "provider"
            && desc.get("module3DeltaCtKwh").is_none_or(Value::is_null)
            && price_source == json!("estimate")
            && !self.tariff.has_provider_estimate()
        {
            match desc.get("module3FormulaDeltaCtKwh").cloned() {
                Some(v) => {
                    desc.insert("module3DeltaCtKwh".into(), v);
                }
                None => {
                    desc.shift_remove("module3DeltaCtKwh");
                }
            }
        }
        (desc, desc_mode, price_source)
    }

    /// `tariffCompareForSlot` und `tariffDayInfo`: Tarifart, Vergleichspreis und Tageswerte der Viertelstunde.
    #[allow(clippy::too_many_arguments)]
    fn slot_tariff_compare(
        &mut self,
        slot: &Obj,
        ts: &str,
        ms: i64,
        market: Option<f64>,
        user_import: Option<f64>,
        desc: &Obj,
        desc_mode: &str,
    ) -> TariffCompare {
        // tariffCompareForSlot
        let ld = local_date(ms);
        let mode = match self.tariff_mode_by_date.get(&ld) {
            Some(m) => m.clone(),
            None => {
                let m = self.tariff.resolve_user_import_tariff_mode_for_timestamp(ts, &self.pricing);
                self.tariff_mode_by_date.insert(ld.clone(), m.clone());
                m
            }
        };
        // Ein Festpreis-Tarif mit Bändern zählt als variabel (A-P14-23): Vergleich, Zonen.
        let tou = is_tou(desc);
        let variable = mode != "fixed" || tou;
        let import_known = user_import.is_some() && (mode != "dynamic" || market.is_some());
        let price_known = variable && import_known;
        let cmp = if price_known { self.comparison_for_date(&ld) } else { Value::Null };
        let import_kwh = n0(slot, "importKwh").max(0.0);
        let ui = user_import.unwrap_or(f64::NAN);
        let m3_active = truthy(desc.get("module3Active"));
        let m3_delta_strict = desc.get("module3DeltaCtKwh").and_then(nn);
        let has_cmp = cmp.is_object();
        let cmp_ct = number(cmp.get("ctKwh"));
        // tariffDayInfo
        if !self.tariff_day_by_date.contains_key(&ld) {
            let dim = parse_date_only(&ld).map_or(30.0, |(y, m, _)| f64::from(days_in_month(y, m)));
            let dvar = desc_mode != "fixed" || tou;
            let dcmp = if dvar { self.comparison_for_date(&ld) } else { Value::Null };
            let cmp_fee = if dcmp.is_object() { self.tariff.resolve_comparison_base_fee_for_date(&ld, &self.pricing) } else { Value::Null };
            let mut info = Obj::new();
            set(&mut info, "tariffDate", json!(ld));
            let fee = desc.get("baseFeeEurMonth");
            set(&mut info, "tariffFeeEurDay", if fee.is_none_or(Value::is_null) { Value::Null } else { jn(number(fee) / dim) });
            set(&mut info, "tariffCompareDay", json!(dcmp.is_object()));
            set(
                &mut info,
                "tariffCompareCtKwh",
                if dcmp.is_object() { dcmp.get("ctKwh").cloned().unwrap_or(Value::Null) } else { Value::Null },
            );
            set(
                &mut info,
                "tariffCompareFeeEurDay",
                if truthy(Some(&cmp_fee)) { jn(number(cmp_fee.get("eurMonth")) / dim) } else { Value::Null },
            );
            self.tariff_day_by_date.insert(ld.clone(), info);
        }
        let day = self.tariff_day_by_date.get(&ld).cloned().unwrap_or_default();
        let priced = variable && price_known;
        TariffCompare { variable, import_known, price_known, priced, import_kwh, ui, has_cmp, cmp, cmp_ct, m3_active, m3_delta_strict, day }
    }

    /// Mengen und Beträge der Viertelstunde (Quellenanteile, Kosten, Erlöse, Prämie, Negativpreis-Anteile) und die
    /// Tarif-Flüsse.
    #[allow(clippy::too_many_arguments)]
    fn slot_values(
        &self,
        slot: &Obj,
        ts: &str,
        market: Option<f64>,
        user_import: Option<f64>,
        ui: f64,
        monthly_mv: f64,
        neg: &HashMap<String, bool>,
    ) -> (SlotValues, Value) {
        // Werte
        let (gs, ps, bs, sbs) = proportional_source_shares(slot);
        let pv_export = n0(slot, "solarToGridKwh").max(0.0);
        let batt_export = n0(slot, "batteryToGridKwh").max(0.0);
        let sec_export = n0(slot, "secondBatteryToGridKwh").max(0.0);
        let storage_share = bs + sbs;
        let local_self = round2(ps + storage_share);
        let self_cons = round2(gs + local_self);
        let export_kwh = number(slot.get("exportKwh"));
        let missing_import = n0(slot, "importKwh") > 0.0 && user_import.is_none();
        let neg_aff = neg.get(ts).copied().unwrap_or(false);
        let feed_in = self.feed_in.price(parse_ms(ts).unwrap_or(0), market, neg_aff);
        let missing_market = export_kwh > 0.0 && feed_in.ct.is_none();
        let grid_cost = cost_for_share_eur(number(slot.get("importKwh")), ui);
        let pv_cost = cost_for_share_eur(ps + pv_export, self.pv_cost);
        let batt_cost = cost_for_share_eur(storage_share + batt_export + sec_export, self.battery_cost.unwrap_or(f64::NAN));
        let av_pv = cost_for_share_eur(ps, ui);
        let av_batt = cost_for_share_eur(storage_share, ui);
        let av_gross = round2(av_pv.unwrap_or(0.0) + av_batt.unwrap_or(0.0));
        // Gerundete Mengen wie bisher am Börsenpreis; mit fester Vergütung rundet auch hier erst die Summe.
        let opp = feed_in.eur_of_share(feed_in.round(ps + storage_share));
        let opp_pv = feed_in.eur_of_share(ps);
        let opp_batt = feed_in.eur_of_share(storage_share);
        let sc_cost = round2(grid_cost.unwrap_or(0.0) + pv_cost.unwrap_or(0.0) + batt_cost.unwrap_or(0.0));
        let export_rev = (!missing_market).then(|| feed_in.round((export_kwh * feed_in.ct.unwrap_or(0.0)) / 100.0));
        let exp_pv = feed_in.eur(pv_export);
        let exp_batt = feed_in.eur(batt_export);
        let exp_sec = feed_in.eur(sec_export);
        let net = feed_in.round(export_rev.unwrap_or(0.0) - sc_cost);
        // Marktprämie gibt es nur in der Direktvermarktung, nie zur festen Vergütung.
        let prem_elig = if !feed_in.fixed_applies && market.is_some_and(|m| m >= 0.0) { round2(n0(slot, "exportKwh")) } else { 0.0 };
        let prem_valued = if prem_elig > 0.0 && self.weighted_av.is_some() && monthly_mv.is_finite() { prem_elig } else { 0.0 };
        let prem_ct = if prem_valued > 0.0 { round2(prem_valued * (self.weighted_av.unwrap_or(0.0) - monthly_mv)) } else { 0.0 };
        let gross = feed_in.round(net + av_gross);
        let neg_pv = if neg_aff { 0.0 } else { round2(n0(slot, "pvKwh")) };
        let neg_exp = if neg_aff { 0.0 } else { round2(n0(slot, "exportKwh")) };
        let flows = ht::tariff_flows_value(slot);
        (
            SlotValues {
                gs,
                ps,
                bs,
                sbs,
                pv_export,
                batt_export,
                sec_export,
                self_cons,
                av_gross,
                sc_cost,
                net,
                prem_elig,
                prem_valued,
                prem_ct,
                gross,
                neg_pv,
                neg_exp,
                grid_cost,
                pv_cost,
                batt_cost,
                av_pv,
                av_batt,
                opp,
                opp_pv,
                opp_batt,
                export_rev,
                exp_pv,
                exp_batt,
                exp_sec,
                feed_in,
                neg_aff,
                missing_import,
                missing_market,
            },
            flows,
        )
    }

    /// Werte der Viertelstunde in die Zeile schreiben (Mengen, Kosten, Erlöse, Prämie, Negativpreis).
    fn write_value_fields(&self, out: &mut Obj, v: &SlotValues, market: Option<f64>, user_import: Option<f64>) {
        let SlotValues {
            gs,
            ps,
            bs,
            sbs,
            pv_export,
            batt_export,
            sec_export,
            self_cons,
            av_gross,
            sc_cost,
            net,
            prem_elig,
            prem_valued,
            prem_ct,
            gross,
            neg_pv,
            neg_exp,
            grid_cost,
            pv_cost,
            batt_cost,
            av_pv,
            av_batt,
            opp,
            opp_pv,
            opp_batt,
            export_rev,
            exp_pv,
            exp_batt,
            exp_sec,
            feed_in,
            neg_aff,
            ..
        } = *v;
        for k in [
            "solarDirectUseKwh",
            "pvAcKwh",
            "solarToBatteryKwh",
            "solarToGridKwh",
            "gridDirectUseKwh",
            "gridToBatteryKwh",
            "batteryDirectUseKwh",
            "batteryToGridKwh",
            "secondSolarToBatteryKwh",
            "secondGridToBatteryKwh",
            "secondBatteryDirectUseKwh",
            "secondBatteryToGridKwh",
            "secondBatteryChargeKwh",
            "secondBatteryDischargeKwh",
            "batteryToSecondBatteryKwh",
            "secondBatteryToBatteryKwh",
        ] {
            let v = round2(n0(out, k));
            setn(out, k, v);
        }
        setn(out, "gridShareKwh", gs);
        setn(out, "pvShareKwh", ps);
        setn(out, "batteryShareKwh", bs);
        setn(out, "secondBatteryShareKwh", sbs);
        setn(out, "selfConsumptionKwh", self_cons);
        set(out, "marketPriceCtKwh", opt(market));
        if feed_in.fixed_applies {
            set(out, feed_in::SLOT_FIELD, opt(feed_in.ct));
        }
        set(out, "userImportPriceCtKwh", opt(user_import));
        set(out, "gridCostEur", opt(grid_cost));
        set(out, "pvCostEur", opt(pv_cost));
        set(out, "batteryCostEur", opt(batt_cost));
        setn(out, "avoidedImportGrossEur", av_gross);
        set(out, "avoidedImportPvGrossEur", opt(av_pv));
        set(out, "avoidedImportBatteryGrossEur", opt(av_batt));
        set(out, "opportunityCostEur", opt(opp));
        set(out, "opportunityCostPvEur", opt(opp_pv));
        set(out, "opportunityCostBatteryEur", opt(opp_batt));
        setn(out, "selfConsumptionCostEur", sc_cost);
        set(out, "importCostEur", opt(grid_cost));
        set(out, "exportRevenueEur", opt(export_rev));
        set(out, "exportPvRevenueEur", opt(exp_pv));
        set(out, "exportBatteryRevenueEur", opt(exp_batt));
        let valued = |kwh: f64| if feed_in.kind() == Kind::Unknown { 0.0 } else { feed_in.round(kwh) };
        setn(out, "exportPvValuedKwh", valued(pv_export));
        setn(out, "exportBatteryValuedKwh", valued(batt_export));
        set(out, "exportSecondBatteryRevenueEur", opt(exp_sec));
        setn(out, "exportSecondBatteryValuedKwh", valued(sec_export));
        setn(out, "netEur", net);
        setn(out, "grossReturnEur", gross);
        setn(out, "premiumEligibleExportKwh", prem_elig);
        setn(out, "premiumValuedExportKwh", prem_valued);
        setn(out, "marketPremiumCtTotal", prem_ct);
        set(out, "marketPremiumEur", if prem_valued > 0.0 { jn(round2(prem_ct / 100.0)) } else { Value::Null });
        set(out, "marketPremiumCtKwh", if prem_valued > 0.0 { jn(round2(prem_ct / prem_valued)) } else { Value::Null });
        setn(out, "negPriceEligiblePvKwh", neg_pv);
        setn(out, "negPriceEligibleExportKwh", neg_exp);
        set(out, "isNegPriceAffected", json!(neg_aff));
        set(out, "hypFullFeedInCtTotal", opt(self.ev_full.map(|e| round2(neg_pv * e))));
        set(out, "hypSurplusFeedInCtTotal", opt(self.ev_partial.map(|e| round2(neg_exp * e))));
    }

    /// `addSlotToKpiTotals(totals, slot)`.
    pub(super) fn add_kpi(&mut self, s: &Obj) {
        let t = &mut self.kpi;
        addn(t, "importKwh", number(s.get("importKwh")));
        addn(t, "exportKwh", number(s.get("exportKwh")));
        for k in &sum_fields()[2..27] {
            addn(t, k, n0(s, k));
        }
        for k in [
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
            addn(t, k, n0(s, k));
        }
        if let Some(fixed) = &self.feed_in.fixed {
            add_fixed_kwh(t, s, fixed);
        }
        setn(t, "solarCompensationEur", 0.0);
        addn(t, "netEur", number(s.get("netEur")));
        for k in ["grossReturnEur", "configuredPvCapacityKwp", "pvFullLoadHours", "annualMarketValueCtKwh", "weightedApplicableValueCtKwh"]
        {
            set(t, k, Value::Null);
        }
        for k in ["premiumEligibleExportKwh", "premiumValuedExportKwh", "marketPremiumCtTotal"] {
            addn(t, k, n0(s, k));
        }
        set(t, "marketPremiumEur", Value::Null);
        set(t, "marketPremiumCtKwh", Value::Null);
        addn(t, "negPriceEligiblePvKwh", n0(s, "negPriceEligiblePvKwh"));
        addn(t, "negPriceEligibleExportKwh", n0(s, "negPriceEligibleExportKwh"));
        addn(t, "negPriceAffectedSlots", if truthy(s.get("isNegPriceAffected")) { 1.0 } else { 0.0 });
        for k in ["hypFullFeedInCtTotal", "hypSurplusFeedInCtTotal"] {
            if let Some(v) = s.get(k).filter(|v| !v.is_null()) {
                let cur = num0(t.get(k));
                setn(t, k, cur + number(Some(v)));
            }
        }
        let iw = n0(s, "importKwh");
        if truthy(s.get("importPriceKnown")) && iw > 0.0 {
            addn(t, "userImportPriceWeightKwh", iw);
            addn(t, "userImportPriceWeightedCtTotal", iw * number(s.get("userImportPriceCtKwh")));
        }
        for k in
            ["variableImportKwh", "variableImportCtTotal", "fixedCompareImportKwh", "fixedCompareActualCtTotal", "fixedCompareFixedCtTotal"]
        {
            addn(t, k, n0(s, k));
        }
        add_tariff_compare_fields(t, s);
        ht::add_slot_to_tariff_sums(&mut self.detail_sums, s);
        if let Some(ms) = self.month_sums.as_mut() {
            let mk = local_month(ms_of(s));
            ht::add_slot_to_tariff_sums(ms.entry(mk).or_insert_with(|| ht::create_tariff_sums(false, true)), s);
        }
        if let Some(key) = s.get("fixedCompareKey").filter(|v| truthy(Some(v))).map(|v| to_js_string(Some(v))) {
            let imp = n0(s, "fixedCompareImportKwh");
            let src = self.comparison_source_by_key.get(&key).cloned().unwrap_or(json!({}));
            let t = &mut self.kpi;
            if !t.get("fixedCompareSources").is_some_and(Value::is_object) {
                t.insert("fixedCompareSources".into(), json!({}));
            }
            let sources = t.get_mut("fixedCompareSources").and_then(Value::as_object_mut).expect("Objekt");
            if let Some(known) = sources.get_mut(&key).and_then(Value::as_object_mut) {
                addn(known, "importKwh", imp);
            } else {
                let nul = |k: &str| src.get(k).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
                sources.insert(
                    key,
                    json!({ "ctKwh": nul("ctKwh"), "source": nul("source"), "periodId": nul("periodId"), "label": nul("label"), "importKwh": jn(imp) }),
                );
            }
        }
    }

    /// `accumulate(slot)`.
    pub(super) fn accumulate(&mut self, slot: Obj) {
        self.add_kpi(&slot);
        let ms = ms_of(&slot);
        if number(slot.get("importKwh")) > 0.0 && slot.get("userImportPriceCtKwh").and_then(nn).is_none() {
            self.missing_import += 1.0;
        }
        if number(slot.get("exportKwh")) > 0.0 && feed_in::slot_price(&slot).and_then(nn).is_none() {
            self.missing_market += 1.0;
        }
        if truthy(slot.get("incomplete")) {
            self.incomplete += 1.0;
        }
        if truthy(slot.get("estimated")) {
            self.estimated += 1.0;
        }
        self.slot_count += 1.0;
        let cap = dvhub_control::battery_stages::resolve_capacity_wh_for_timestamp(&self.stages, ms as f64, self.capacity_fallback)
            .filter(|w| w.is_finite() && *w > 0.0)
            .map(|w| w / 1000.0);
        self.rows.add(&slot, cap, self.feed_in.fixed.as_ref());
        if n0(&slot, "exportKwh") > 0.0 {
            let m = local_month(ms);
            if !self.active_export_months.contains(&m) {
                self.active_export_months.push(m);
            }
        }
        let kinds = slot.get("sourceKinds").and_then(Value::as_array);
        let sk = slot.get("sourceKind").and_then(Value::as_str);
        if sk == Some("local_live") || kinds.is_some_and(|a| a.iter().any(|k| k == "local_live")) {
            self.local_live_slots += 1.0;
        }
        if sk == Some("vrm_import") || kinds.is_some_and(|a| a.iter().any(|k| k == "vrm_import")) {
            self.vrm_import_slots += 1.0;
        }
        let from_vrm = slot.get("vrmFlows") == Some(&Value::Bool(true)) || sk == Some("vrm_import");
        if from_vrm {
            let end = ms + SLOT_BUCKET_SECONDS * 1000;
            if self.last_from_vrm
                && let Some(last) = self.vrm_runs.last_mut()
            {
                last.1 = end;
            } else {
                self.vrm_runs.push((ms, end));
            }
            self.vrm_slots += 1.0;
        }
        self.last_from_vrm = from_vrm;
        if self.keep_full {
            self.slots.push(slot);
        } else {
            let mut lean = Obj::new();
            for k in [
                "ts",
                "exportKwh",
                "marketPriceCtKwh",
                feed_in::SLOT_FIELD,
                "pvKwh",
                "pvAcKwh",
                "solarDirectUseKwh",
                "solarToBatteryKwh",
                "secondSolarToBatteryKwh",
                "solarToGridKwh",
            ] {
                if let Some(v) = slot.get(k) {
                    lean.insert(k.into(), v.clone());
                }
            }
            self.slots.push(lean);
        }
    }

    pub(super) fn snapshot_state(&self) -> Value {
        let mut kpi = self.kpi.clone();
        kpi.insert("tariffDetailSums".into(), serde_json::to_value(&self.detail_sums).unwrap_or(Value::Null));
        json!({
            "kpiTotals": kpi,
            "missingImportPriceSlots": jn(self.missing_import),
            "missingMarketPriceSlots": jn(self.missing_market),
            "incompleteSlots": jn(self.incomplete),
            "estimatedSlots": jn(self.estimated),
            "slotCount": jn(self.slot_count),
            "rows": self.rows.export_state(),
            "activeExportMonths": self.active_export_months,
            "sourceSummary": { "localLiveSlots": jn(self.local_live_slots), "vrmImportSlots": jn(self.vrm_import_slots) },
            "consecutiveNegHours": jn(self.consecutive_neg_hours),
            "lastNegHour":self.last_neg_hour,
            "secondBatteryVrmRuns": self.vrm_runs.iter().map(|(s, e)| json!({ "startMs": s, "endMs": e })).collect::<Vec<_>>(),
            "secondBatteryVrmSlots": jn(self.vrm_slots),
            "lastSlotFromVrm": self.last_from_vrm,
            "tariffMonthSums": self.month_sums.as_ref().map_or(Value::Null, |m| serde_json::to_value(m).unwrap_or(Value::Null)),
        })
    }

    pub(super) fn restore_state(&mut self, st: &Value) {
        let mut kpi = as_obj(st.get("kpiTotals").cloned().unwrap_or(Value::Null));
        self.detail_sums = kpi.shift_remove("tariffDetailSums").and_then(|t| serde_json::from_value(t).ok()).unwrap_or_default();
        self.kpi = kpi;
        let n = |k: &str| num0(st.get(k));
        self.missing_import = n("missingImportPriceSlots");
        self.missing_market = n("missingMarketPriceSlots");
        self.incomplete = n("incompleteSlots");
        self.estimated = n("estimatedSlots");
        self.slot_count = n("slotCount");
        self.rows.import_state(st.get("rows").unwrap_or(&Value::Null));
        self.active_export_months = st
            .get("activeExportMonths")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|x| to_js_string(Some(x))).collect())
            .unwrap_or_default();
        let ss = st.get("sourceSummary");
        self.local_live_slots = num0(ss.and_then(|s| s.get("localLiveSlots")));
        self.vrm_import_slots = num0(ss.and_then(|s| s.get("vrmImportSlots")));
        self.consecutive_neg_hours = n("consecutiveNegHours");
        self.last_neg_hour = st.get("lastNegHour").and_then(Value::as_i64);
        self.vrm_runs = st
            .get("secondBatteryVrmRuns")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|r| (num0(r.get("startMs")) as i64, num0(r.get("endMs")) as i64)).collect())
            .unwrap_or_default();
        self.vrm_slots = n("secondBatteryVrmSlots");
        self.last_from_vrm = st.get("lastSlotFromVrm") == Some(&Value::Bool(true));
        self.month_sums = match st.get("tariffMonthSums") {
            Some(v) if !v.is_null() => serde_json::from_value(v.clone()).ok(),
            _ => (self.view == "all").then(BTreeMap::new),
        };
    }
}

/// Bewertete Einspeisung der Viertelstunde (Preis bekannt, auch 0 ct) der festen Vergütung oder der Zeit davor zuordnen.
/// Schon das Feld sagt, dass es die feste Vergütung oder Einspeisung davor gab, auch mit 0 kWh.
pub(super) fn add_fixed_kwh(sum: &mut Obj, slot: &Obj, fixed: &FixedFeedIn) {
    let kwh = n0(slot, "exportKwh");
    let applies = fixed.applies_at(ms_of(slot));
    if applies || kwh > 0.0 {
        let key = if applies { feed_in::FIXED_KWH } else { feed_in::BEFORE_KWH };
        let valued = if feed_in::slot_price(slot).and_then(nn).is_some() { kwh } else { 0.0 };
        setn(sum, key, n0(sum, key) + valued);
    }
}

pub(super) fn initial_kpi(ev_full: Option<f64>, ev_partial: Option<f64>) -> Obj {
    let mut t = Obj::new();
    for k in &sum_fields()[..27] {
        setn(&mut t, k, 0.0);
    }
    for k in [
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
    ] {
        setn(&mut t, k, 0.0);
    }
    for k in ["grossReturnEur", "configuredPvCapacityKwp", "pvFullLoadHours", "annualMarketValueCtKwh", "weightedApplicableValueCtKwh"] {
        set(&mut t, k, Value::Null);
    }
    for k in ["premiumEligibleExportKwh", "premiumValuedExportKwh", "marketPremiumCtTotal"] {
        setn(&mut t, k, 0.0);
    }
    set(&mut t, "marketPremiumEur", Value::Null);
    set(&mut t, "marketPremiumCtKwh", Value::Null);
    for k in ["negPriceEligiblePvKwh", "negPriceEligibleExportKwh", "negPriceAffectedSlots"] {
        setn(&mut t, k, 0.0);
    }
    set(&mut t, "hypFullFeedInCtTotal", if ev_full.is_some() { json!(0) } else { Value::Null });
    set(&mut t, "hypSurplusFeedInCtTotal", if ev_partial.is_some() { json!(0) } else { Value::Null });
    setn(&mut t, "userImportPriceWeightKwh", 0.0);
    setn(&mut t, "userImportPriceWeightedCtTotal", 0.0);
    set(&mut t, "userImportPriceWeightedCtKwh", Value::Null);
    tariff_compare_acc(&mut t);
    set(&mut t, "fixedCompareSources", json!({}));
    t
}

/// `tariffCompare`-Felder der Zeile (Vergleich variabler gegen festen Tarif).
fn write_compare_fields(out: &mut Obj, tc: &TariffCompare) {
    let variable = tc.variable;
    let import_known = tc.import_known;
    let price_known = tc.price_known;
    let import_kwh = tc.import_kwh;
    let ui = tc.ui;
    let has_cmp = tc.has_cmp;
    let cmp = &tc.cmp;
    let cmp_ct = tc.cmp_ct;
    let m3_active = tc.m3_active;
    let m3_delta_strict = tc.m3_delta_strict;
    // ...tariffCompare
    set(out, "importPriceKnown", json!(import_known));
    set(out, "variableTariff", json!(variable));
    set(out, "variablePriceCtKwh", if price_known { jn(ui) } else { Value::Null });
    setn(out, "variableImportKwh", if price_known { import_kwh } else { 0.0 });
    setn(out, "variableImportCtTotal", if price_known { import_kwh * ui } else { 0.0 });
    set(out, "fixedCompareKey", if has_cmp { cmp.get("key").cloned().unwrap_or(Value::Null) } else { Value::Null });
    setn(out, "fixedCompareImportKwh", if has_cmp { import_kwh } else { 0.0 });
    setn(out, "fixedCompareActualCtTotal", if has_cmp { import_kwh * ui } else { 0.0 });
    let m3_add = if m3_active { m3_delta_strict.unwrap_or(0.0) } else { 0.0 };
    setn(out, "fixedCompareFixedCtTotal", if has_cmp { import_kwh * (cmp_ct + m3_add) } else { 0.0 });
}

/// `tariffFields` der Zeile (Tarif, Fenster, Tageswerte, Flüsse).
fn write_tariff_fields(out: &mut Obj, tc: &TariffCompare, desc: &Obj, price_source: Value, flows: Value) {
    let variable = tc.variable;
    let priced = tc.priced;
    let day = &tc.day;
    // ...tariffFields
    set(out, "priceSource", price_source);
    set(out, "tariffVariable", json!(variable));
    set(out, "tariffPriced", json!(priced));
    let dget = |k: &str| desc.get(k).cloned();
    for (k, src) in [
        ("tariffMode", "mode"),
        ("tariffKey", "tariffKey"),
        ("tariffLabel", "tariffLabel"),
        ("tariffWindowId", "windowId"),
        ("tariffWindowLabel", "windowLabel"),
        ("tariffVatPct", "vatPct"),
    ] {
        match dget(src) {
            Some(v) => set(out, k, v),
            None => {
                out.shift_remove(k);
            }
        }
    }
    let wid = desc.get("windowId").filter(|v| truthy(Some(v))).map_or("std".to_string(), |v| to_js_string(Some(v)));
    set(out, "tariffGroupKey", json!(format!("{}|{}", to_js_string(desc.get("tariffKey")), wid)));
    for k in ["tariffDate", "tariffFeeEurDay", "tariffCompareDay", "tariffCompareFeeEurDay"] {
        set(out, k, day.get(k).cloned().unwrap_or(Value::Null));
    }
    set(out, "tariffCompareCtKwh", if priced { day.get("tariffCompareCtKwh").cloned().unwrap_or(Value::Null) } else { Value::Null });
    // Zeitzonen-Tarif (A-P14-23): nur, wenn die Beschreibung sie trägt (irgendein Tarif hat Bänder), sonst wie Node.
    for (k, src) in [("tariffKind", "tariffKind"), ("tariffBandId", "bandId"), ("tariffBandLabel", "bandLabel")] {
        if let Some(v) = dget(src) {
            set(out, k, v);
        }
    }
    for (k, src) in [("tariffM3Active", "module3Active"), ("tariffM3DeltaCtKwh", "module3DeltaCtKwh")] {
        match dget(src) {
            Some(v) => set(out, k, v),
            None => {
                out.shift_remove(k);
            }
        }
    }
    set(out, "tariffFlows", flows);
}

/// Gilt für die Viertelstunde ein Zeitzonen-Tarif (`tariffKind: "tou"`, A-P14-22/23)?
fn is_tou(desc: &Obj) -> bool {
    desc.get("tariffKind").and_then(Value::as_str) == Some("tou")
}

/// `estimated`/`incomplete` der Zeile festlegen.
fn finish_slot_flags(out: &mut Obj, v: &SlotValues) {
    let SlotValues { missing_import, missing_market, .. } = *v;
    let est = truthy(out.get("estimated"));
    let inc = truthy(out.get("incomplete")) || missing_import || missing_market;
    set(out, "estimated", json!(est));
    set(out, "incomplete", json!(inc));
}

/// Bewertete Werte einer Viertelstunde (Ergebnis von `slot_values`).
#[derive(Clone, Copy)]
struct SlotValues {
    gs: f64,
    ps: f64,
    bs: f64,
    sbs: f64,
    pv_export: f64,
    batt_export: f64,
    sec_export: f64,
    self_cons: f64,
    av_gross: f64,
    sc_cost: f64,
    net: f64,
    prem_elig: f64,
    prem_valued: f64,
    prem_ct: f64,
    gross: f64,
    neg_pv: f64,
    neg_exp: f64,
    grid_cost: Option<f64>,
    pv_cost: Option<f64>,
    batt_cost: Option<f64>,
    av_pv: Option<f64>,
    av_batt: Option<f64>,
    opp: Option<f64>,
    opp_pv: Option<f64>,
    opp_batt: Option<f64>,
    export_rev: Option<f64>,
    exp_pv: Option<f64>,
    exp_batt: Option<f64>,
    exp_sec: Option<f64>,
    feed_in: feed_in::Price,
    neg_aff: bool,
    missing_import: bool,
    missing_market: bool,
}

/// Tarif-Vergleich der Viertelstunde (Ergebnis von `slot_tariff_compare`).
struct TariffCompare {
    variable: bool,
    import_known: bool,
    price_known: bool,
    priced: bool,
    import_kwh: f64,
    ui: f64,
    has_cmp: bool,
    cmp: Value,
    cmp_ct: f64,
    m3_active: bool,
    m3_delta_strict: Option<f64>,
    day: Obj,
}

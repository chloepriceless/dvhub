//! `getSummary` (Zusammenfassung Tag/Woche/Monat/Jahr/Alle), in benannten Teilschritten.
//!
//! Die Reihenfolge der Schritte, der Abfragen an den Speicher und der Rechnungen ist die von Node
//! (`history-runtime.js` `getSummary`); die Schritte reichen den Rechenstand ([`Calc`]) und die Kennzahlen (`kpis`)
//! weiter, rechnen aber nichts anders als vorher am Stück.

use super::*;

/// Zeitraum, Tarif-Gültigkeit und Preiskonfiguration einer Anfrage (Anfang von `getSummary`).
struct Resolved {
    range: ViewRange,
    start: String,
    end: String,
    tariff: Arc<dyn TariffModel>,
    current_date: String,
    valid_from: Value,
    pricing: Value,
    year_of_date: Option<i64>,
    /// Beträge dürfen in die Monatsablage (kein Anbieter-Tarif, oder dessen Preise sind geladen).
    cacheable: bool,
    /// Ein Anbieter-Tarif wird benutzt.
    provider_tariff: bool,
}

/// Anzulegende Werte und die daraus folgenden Vergleichswerte (Einspeisevergütung voll/Überschuss).
struct AppliedValues {
    wav: Value,
    auto_av: Value,
    weighted_av: Option<f64>,
    aw_full: Option<f64>,
    ev_full: Option<f64>,
    ev_partial: Option<f64>,
}

impl HistoryRuntime {
    /// `getSummary({...})`.
    pub async fn get_summary(&self, args: SummaryArgs) -> Result<Value, HistoryError> {
        let d = &self.deps;
        let view = args.view.as_str();
        let date = args.date.as_str();
        let r = self.resolve_inputs(view, date).await?;
        let exclude = args.exclude_estimated;
        let av = self.resolve_applicable_values(&r).await;
        let plants = r.pricing.get("pvPlants");
        let optimizer = (d.optimizer)();
        let feed_in = FeedIn::new(FixedFeedIn::from_optimizer(&optimizer, &(d.time_zone)()), plants);
        let neg_rule = feed_in.neg_rule.clone();
        let smv = args.solar_market_values.clone().filter(|v| truthy(Some(v))).unwrap_or_else(|| (d.solar_summary)(r.year_of_date));
        let smv_monthly = smv.get("monthlyCtKwhByMonth").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
        let hour_based = neg_rule.hour_based();
        let mut c = new_calc(d, view, &r, &av, feed_in, &smv_monthly, &optimizer);
        let curtail_sections = self.process_slots(&mut c, &r, view, hour_based).await?;

        let (detail, mut kpis) = finish_kpi_totals(&mut c, &neg_rule, view);
        self.apply_dv_comparison(&mut kpis, view, &r, &c.active_export_months, &av);
        apply_pv_full_load_hours(&mut kpis, plants);
        tokio::task::yield_now().await;
        let base_rows = c.rows.finish(exclude);
        tokio::task::yield_now().await;
        apply_cycles(&mut kpis, &base_rows);
        let nominal = fin(optimizer.get("batteryCapacityWh")).filter(|w| *w > 0.0).map(|w| w / 1000.0);
        set(&mut kpis, "batteryNominalCapacityKwh", opt(nominal));
        let mut meta = base_meta(&c, date, &r.current_date);
        let mut rows = base_rows.clone();
        apply_solar_market_values(&mut rows, view, date, &mut kpis, &mut meta, &smv);
        set(&mut meta, "solarMarketValueMonthlyCtKwhByMonth", smv_monthly.clone());
        set(
            &mut meta,
            "solarMarketValueAnnualCtKwhByYear",
            smv.get("annualCtKwhByYear").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({})),
        );
        let slots = std::mem::take(&mut c.slots);
        let slot_months: Vec<String> = slots.iter().map(|s| local_month(ms_of(s))).collect();
        self.apply_premiums(
            view,
            date,
            &r,
            &av,
            &smv,
            args.load_solar_market_values.as_ref(),
            &slots,
            &slot_months,
            &mut kpis,
            &mut meta,
            &mut rows,
        )
        .await;
        recompute_dv_revenue(&mut kpis, view);
        if let Some(fixed) = &c.feed_in.fixed {
            apply_fixed_feed_in(view, &mut kpis, &mut meta, &mut rows, fixed);
        }
        self.apply_curtailment_estimate(&mut kpis, view, &r, curtail_sections.as_ref()).await;
        self.apply_battery_soc_edges(&mut kpis, nominal, &r, &c).await;
        let fits = self.build_tariff_value(&mut kpis, &detail, &r, exclude).await;
        let tariff_month_rows = build_tariff_month_rows(view, &base_rows, &c, exclude);
        cap_pv_kpis_for_display(&slots, &mut kpis, (d.cap_kwp)(), SLOT_BUCKET_SECONDS as f64 / 3600.0);
        let charts = if view == "day" { build_day_charts(&slots) } else { build_period_charts(&rows) };
        let (start, end, range) = (&r.start, &r.end, &r.range);

        let mut out = Obj::new();
        set(&mut out, "view", json!(view));
        set(&mut out, "date", json!(date));
        set(
            &mut out,
            "range",
            json!({ "startDate": range.start_date, "endDateExclusive": range.end_date_exclusive, "start": start, "end": end }),
        );
        set(&mut out, "kpis", Value::Object(kpis));
        set(
            &mut out,
            "series",
            if view == "day" || args.include_slots { build_summary_series(view, &slots) } else { build_summary_series("year", &[]) },
        );
        set(&mut out, "charts", charts);
        set(&mut out, "rows", Value::Array(rows.into_iter().map(Value::Object).collect()));
        let show_slots = view == "day" || (args.include_slots && view != "year" && view != "all");
        set(&mut out, "slots", if show_slots { Value::Array(slots.iter().cloned().map(Value::Object).collect()) } else { json!([]) });
        if let Some(t) = tariff_month_rows {
            set(&mut out, "tariffMonthRows", t);
        }
        if args.include_tariff_scatter {
            set(&mut out, "tariffScatter", Value::Object(build_tariff_scatter(view, &slots, exclude, &fits)));
        }
        finish_meta(&mut meta, &c, &av);
        set(&mut out, "meta", Value::Object(meta));
        Ok(Value::Object(out))
    }

    /// Zeitraum, Tarif-Gültigkeit und Preiskonfiguration.
    async fn resolve_inputs(&self, view: &str, date: &str) -> Result<Resolved, HistoryError> {
        let d = &self.deps;
        let today_wall = self.current_berlin_date();
        let range = normalize_view_range(view, date, &today_wall).map_err(HistoryError)?;
        let start = local_midnight_iso(&range.start_date).unwrap_or_default();
        let end = local_midnight_iso(&range.end_date_exclusive).unwrap_or_default();
        let configured = (d.pricing)();
        let tariff = d.tariff.clone();
        let provider_in_use = tariff.provider_mode_in_use(&configured);
        if provider_in_use {
            tariff.when_provider_prices_loaded().await;
        }
        // Vor dem Rechnen festhalten: Endet das Laden erst währenddessen, ist die Rechnung noch halb ohne Preise.
        let cacheable = !provider_in_use || tariff.provider_prices_loaded();
        let first_provider = if configured.get("mode").and_then(Value::as_str) == Some("provider") {
            tariff.first_provider_slot_ms().map(local_date)
        } else {
            None
        };
        let current_date = (d.current_date)();
        let valid_from = tariff.resolve_base_tariff_valid_from(&configured, &current_date, first_provider.as_deref());
        let pricing = if truthy(valid_from.get("date")) && valid_from.get("source").and_then(Value::as_str) != Some("configured") {
            let mut m = as_obj(configured.clone());
            m.insert("validFrom".into(), valid_from.get("date").cloned().unwrap_or(Value::Null));
            Value::Object(m)
        } else {
            configured
        };
        let year_of_date =
            start_of_year(date).and_then(|s| parse_date_only(&s)).map(|p| p.0).or_else(|| parse_date_only(&today_wall).map(|p| p.0));
        Ok(Resolved {
            range,
            start,
            end,
            tariff,
            current_date,
            valid_from,
            pricing,
            year_of_date,
            cacheable,
            provider_tariff: provider_in_use,
        })
    }

    /// Anzulegende Werte (je Anfrage geladen), gewichteter Wert, Wert für Volleinspeisung und die Vergleichsvergütungen.
    async fn resolve_applicable_values(&self, r: &Resolved) -> AppliedValues {
        let d = &self.deps;
        let pricing = &r.pricing;
        let year_of_date = r.year_of_date;
        let plants = pricing.get("pvPlants");
        let applicable: Arc<dyn ApplicableValues> = match &d.applicable_loader {
            Some(load) => load(year_of_date, plants.cloned().unwrap_or(json!([]))).await,
            None => d.applicable.clone(),
        };
        let av_summary = applicable.summary(year_of_date, plants.unwrap_or(&json!([])));
        let wav =
            summarize_weighted_applicable_value(plants, &av_summary, applicable.as_ref(), pricing.get("applicableValueOverrideCtKwh"));
        let weighted_av = wav.get("weightedApplicableValueCtKwh").and_then(nn);
        let auto_av = summarize_weighted_applicable_value(plants, &av_summary, applicable.as_ref(), None);
        let aw_full = full_feed_applicable_value(plants, applicable.as_ref(), &av_summary, weighted_av);
        let ev_full = get_feed_in_compensation_ct_kwh(aw_full, false);
        let ev_partial = get_feed_in_compensation_ct_kwh(weighted_av, false);
        AppliedValues { wav, auto_av, weighted_av, aw_full, ev_full, ev_partial }
    }

    /// Verarbeitet die Viertelstunden: Jahr/Alle Monat für Monat mit Ablage, sonst der ganze Bereich (ein abgeschlossener
    /// Monat ebenfalls mit Ablage). Liefert die
    /// abgeschlossenen Monate für die Abregelung (`curtailSections`).
    async fn process_slots(&self, c: &mut Calc<'_>, r: &Resolved, view: &str, hour_based: bool) -> Result<Option<Value>, HistoryError> {
        let d = &self.deps;
        let (start, end, pricing, current_date) = (&r.start, &r.end, &r.pricing, &r.current_date);
        let mut curtail_sections: Option<Value> = None;
        if view == "year" || view == "all" {
            curtail_sections = self.process_by_month(c, start, pricing, hour_based, current_date).await?;
            if c.slot_count == 0.0
                && let Some(raw) = d.store.list_aggregated_energy_slots(start, end).await?
            {
                c.consecutive_neg_hours = 0.0;
                c.last_neg_hour = None;
                self.process_whole_range(c, raw, start, end, hour_based).await?;
            }
        } else if view == "month" && start_of_month(current_date).is_some_and(|m| r.range.end_date_exclusive <= m) {
            curtail_sections = self.process_closed_month(c, (start, end), pricing, hour_based, current_date).await?;
        } else {
            self.process_range(c, start, end, hour_based).await?;
        }
        Ok(curtail_sections)
    }

    /// DV-Vergleich (Wochen-, Monats- und Jahresansicht): Erlös, hypothetische Einspeisevergütung, Kosten, Vorteil.
    fn apply_dv_comparison(&self, kpis: &mut Obj, view: &str, r: &Resolved, active_export_months: &[String], av: &AppliedValues) {
        let (pricing, range) = (&r.pricing, &r.range);
        let (aw_full, weighted_av, ev_full, ev_partial) = (av.aw_full, av.weighted_av, av.ev_full, av.ev_partial);
        if view == "week" || view == "month" || view == "year" {
            let hyp_full = kpis.get("hypFullFeedInCtTotal").and_then(nn).map(|x| round2(x / 100.0));
            let hyp_sur = kpis.get("hypSurplusFeedInCtTotal").and_then(nn).map(|x| round2(x / 100.0));
            let mpt = n0(kpis, "marketPremiumCtTotal");
            let dv_rev = round2(n0(kpis, "exportRevenueEur") + if mpt != 0.0 { round2(mpt / 100.0) } else { 0.0 });
            let dv_excess = hyp_sur.map(|h| round2(dv_rev - h));
            let dv_monthly = number(pricing.get("dvCostMonthlyEur"));
            let mut dv_cost = None;
            if dv_monthly.is_finite() {
                if view == "month" {
                    dv_cost = Some(round2(dv_monthly));
                } else if view == "week" {
                    let today = self.current_berlin_date();
                    let mut cost = 0.0;
                    let mut cursor = range.start_date.clone();
                    while cursor < range.end_date_exclusive && cursor <= today {
                        let (y, m, _) = parse_date_only(&cursor).unwrap_or((0, 1, 1));
                        cost += dv_monthly / f64::from(days_in_month(y, m));
                        cursor = add_days(&cursor, 1).unwrap_or_default();
                    }
                    dv_cost = Some(round2(cost));
                } else {
                    let months = if active_export_months.is_empty() { 1.0 } else { active_export_months.len() as f64 };
                    dv_cost = Some(round2(dv_monthly * months));
                }
            }
            let dv_net = match (dv_excess, dv_cost) {
                (Some(e), Some(c)) => Some(round2(e - c)),
                _ => None,
            };
            let ek = n0(kpis, "exportKwh");
            for (k, v) in [
                ("dvRevenueEur", jn(dv_rev)),
                ("dvRevenueCtKwh", if ek > 0.0 { jn(round2((dv_rev / ek) * 100.0)) } else { Value::Null }),
                ("hypFullFeedInEur", opt(hyp_full)),
                ("hypSurplusFeedInEur", opt(hyp_sur)),
                ("dvExcessEur", opt(dv_excess)),
                ("dvCostEur", opt(dv_cost)),
                ("dvNetAdvantageEur", opt(dv_net)),
                ("awFullCtKwh", opt(aw_full)),
                ("awPartialCtKwh", opt(weighted_av)),
                ("hypFullFeedInCtKwh", opt(ev_full)),
                ("hypSurplusFeedInCtKwh", opt(ev_partial)),
            ] {
                kpis.insert(k.into(), v);
            }
        } else {
            for k in [
                "dvRevenueEur",
                "dvRevenueCtKwh",
                "hypFullFeedInEur",
                "hypSurplusFeedInEur",
                "dvExcessEur",
                "dvCostEur",
                "dvNetAdvantageEur",
                "awFullCtKwh",
                "awPartialCtKwh",
                "hypFullFeedInCtKwh",
                "hypSurplusFeedInCtKwh",
            ] {
                set(kpis, k, Value::Null);
            }
        }
    }

    /// Marktwerte, Marktprämie (Jahr: Jahresrechnung; sonst Zeitraum mit Marktwerten weiterer Jahre).
    #[allow(clippy::too_many_arguments)]
    async fn apply_premiums(
        &self,
        view: &str,
        date: &str,
        r: &Resolved,
        av: &AppliedValues,
        smv: &Value,
        load_solar_market_values: Option<&MarketValueLoader>,
        slots: &[Obj],
        slot_months: &[String],
        kpis: &mut Obj,
        meta: &mut Obj,
        rows: &mut [Obj],
    ) {
        let (pricing, range, current_date) = (&r.pricing, &r.range, &r.current_date);
        let (wav, weighted_av) = (&av.wav, av.weighted_av);
        if view == "year" {
            let cd = if is_date_only(current_date) { current_date.clone() } else { self.current_berlin_date() };
            apply_annual_market_premium(slots, slot_months, kpis, meta, pricing, wav, &cd);
        }
        apply_period_premium_display(view, date, slots, slot_months, kpis, meta, pricing, weighted_av);
        if view != "day" {
            let selected_year = start_of_year(date).and_then(|s| parse_date_only(&s)).map(|p| p.0);
            let range_months = if view == "all" { Vec::new() } else { months_of_range(range) };
            let years: BTreeSet<i64> = eligible_export_kwh_by_month(slots, slot_months)
                .keys()
                .chain(range_months.iter())
                .filter_map(|m| m.get(0..4).and_then(|y| y.parse().ok()))
                .collect();
            let mut first = as_obj(smv.clone());
            first.insert("year".into(), opt(selected_year.map(|y| y as f64)));
            let mut summaries = vec![Value::Object(first)];
            if let Some(loader) = load_solar_market_values {
                for y in years {
                    if Some(y) == selected_year {
                        continue;
                    }
                    let mut m = as_obj(loader(y).await.unwrap_or(Value::Null));
                    m.insert("year".into(), json!(y));
                    summaries.push(Value::Object(m));
                }
            }
            let mv = merge_market_value_summaries(&summaries);
            apply_market_premium_result(view, kpis, meta, rows, slots, slot_months, range, market_value_mode(pricing), wav, &mv);
        }
    }

    /// Abregel-Schätzung (`applyCurtailmentEstimate`).
    async fn apply_curtailment_estimate(&self, kpis: &mut Obj, view: &str, r: &Resolved, curtail_sections: Option<&Value>) {
        let d = &self.deps;
        let (start, end, range, pricing) = (&r.start, &r.end, &r.range, &r.pricing);
        // applyCurtailmentEstimate (history-runtime.js:1186-1219): erst die kalibrierte Schätzung über den
        // Haken (`dvhub-actuators`, `curtailment_compute`), PVGIS-Rückfall wenn der Dienst fehlt, ablehnt (`ok: false`)
        // oder ein Fenster mit Neg-Preis-Slots gar nicht gerechnet wurde (Node: `r.negSlots === 0 ||
        // r.computedSlots > 0 || r.fallbackSlots > 0`, sonst CF bis zum PVGIS-Zweig).
        if let Some(expected) = compute_expected_pv_kwh(view, range, pricing, (d.pvgis_monthly)()) {
            let actual = n0(kpis, "pvKwh");
            setn(kpis, "expectedPvKwh", expected);
            let mut calibrated = false;
            if let Some(hook) = &d.curtailment_estimate
                && let Some(r) = hook(start.clone(), end.clone(), curtail_sections.cloned()).await
                && r.get("ok") == Some(&Value::Bool(true))
                && (r.get("negSlots").is_some_and(|v| num0(Some(v)) == 0.0)
                    || num0(r.get("computedSlots")) > 0.0
                    || num0(r.get("fallbackSlots")) > 0.0)
                && let Some(curtailed) = fin_strict(r.get("curtailedKwh"))
            {
                setn(kpis, "curtailedPvKwh", round2(curtailed));
                set(kpis, "curtailmentSource", json!("calibrated"));
                calibrated = true;
            }
            if !calibrated {
                setn(kpis, "curtailedPvKwh", round2((expected - actual).max(0.0)));
                set(kpis, "curtailmentSource", json!("pvgis"));
            }
        }
    }

    /// Ladestand-Randkorrektur: Speicherstand am Anfang und Ende des Zeitraums, Speicher-Änderung in kWh.
    async fn apply_battery_soc_edges(&self, kpis: &mut Obj, nominal: Option<f64>, r: &Resolved, c: &Calc<'_>) {
        let d = &self.deps;
        let (start, end) = (&r.start, &r.end);
        if let Some(cap) = nominal
            && let Ok((Some(sv), Some(ev))) = d.store.get_series_boundary_values("battery_soc_pct", start, end).await
        {
            setn(kpis, "batterySocStartPct", round2(sv));
            setn(kpis, "batterySocEndPct", round2(ev));
            setn(kpis, "batteryStoredDeltaKwh", round2(((ev - sv) / 100.0) * cap));
        }
        if let Some(cap2) = (d.second_battery_capacity_kwh)().filter(|c| c.is_finite() && *c > 0.0)
            && let Ok((Some(sv), Some(ev))) = d.store.get_series_boundary_values("second_battery_soc_pct", start, end).await
        {
            let mut local_delta = ev - sv;
            if !c.vrm_runs.is_empty() {
                if c.vrm_runs.len() <= MAX_SECOND_BATTERY_VRM_RUNS {
                    let ws = parse_ms(start).unwrap_or(0);
                    let we = parse_ms(end).unwrap_or(0);
                    let mut pieces = Vec::new();
                    let mut cursor = ws;
                    for (rs, re) in &c.vrm_runs {
                        if *rs > cursor {
                            pieces.push((cursor, (*rs).min(we)));
                        }
                        cursor = cursor.max(*re);
                    }
                    if cursor < we {
                        pieces.push((cursor, we));
                    }
                    local_delta = 0.0;
                    for (f, t) in pieces {
                        if t <= f {
                            continue;
                        }
                        if let Ok((Some(a), Some(b))) = d.store.get_series_boundary_values("second_battery_soc_pct", &iso(f), &iso(t)).await
                        {
                            local_delta += b - a;
                        }
                    }
                } else {
                    local_delta *= if c.slot_count > 0.0 { (c.slot_count - c.vrm_slots).max(0.0) / c.slot_count } else { 0.0 };
                }
            }
            setn(kpis, "secondBatterySocStartPct", round2(sv));
            setn(kpis, "secondBatterySocEndPct", round2(ev));
            setn(kpis, "secondBatteryStoredDeltaKwh", round2((local_delta / 100.0) * cap2));
        }
    }

    /// Dynamischer Tarif: Zeile, Streuung, Speicherweg mit Wandlung und Eigenverbrauch (`kpis.tariff`).
    async fn build_tariff_value(&self, kpis: &mut Obj, detail: &TariffSums, r: &Resolved, exclude: bool) -> ht::TariffFits {
        let d = &self.deps;
        let (range, valid_from) = (&r.range, &r.valid_from);
        let deltas: Vec<f64> = ["batteryStoredDeltaKwh", "secondBatteryStoredDeltaKwh"]
            .iter()
            .filter_map(|k| kpis.get(*k).filter(|v| !v.is_null()).map(|v| number(Some(v))))
            .filter(|x| x.is_finite())
            .collect();
        let stored_delta = (!deltas.is_empty()).then(|| jn(deltas.iter().sum()));
        let fits = ht::finalize_tariff_fits(detail, exclude);
        let mut tariff_v = ht::finalize_tariff_row(detail, exclude);
        tariff_v.insert("validFrom".into(), valid_from.clone());
        tariff_v.insert("fits".into(), fits.fits.clone());
        tariff_v.insert("overallFit".into(), fits.overall.clone());
        tariff_v.insert("spotP10CtKwh".into(), opt(fits.spot_p10));
        tariff_v.insert("spotP90CtKwh".into(), opt(fits.spot_p90));
        // T12: Speicherweg mit Wandlung (Tagesjob). Ein Fehler hier kostet nur den Systemwirkungsgrad, nie die Karte.
        let storage: Option<Value> = match &d.storage_efficiency {
            Some(load) if !range.start_date.is_empty() && !range.end_date_exclusive.is_empty() => {
                let opt_cfg = (d.optimizer)();
                let stages = dvhub_control::battery_stages::sanitize_battery_stages(opt_cfg.get("batteryStages"), &mut Vec::new());
                let fallback = fin(opt_cfg.get("batteryCapacityWh"));
                let cap_for_day: crate::tariff_model::CapacityForDay = Arc::new(move |day: &str| {
                    dvhub_control::battery_stages::resolve_capacity_wh_for_date(&stages, Some(day), fallback)
                        .filter(|wh| wh.is_finite() && *wh > 0.0)
                        .map(|wh| wh / 1000.0)
                });
                load(range.start_date.clone(), range.end_date_exclusive.clone(), cap_for_day).await.map(|loaded| {
                    let mut m = as_obj(loaded);
                    let second = num0(kpis.get("secondBatteryChargeKwh")) > 0.0 || num0(kpis.get("secondBatteryDischargeKwh")) > 0.0;
                    m.insert("secondBattery".into(), json!(second));
                    Value::Object(m)
                })
            }
            _ => None,
        };
        tariff_v.insert("selfUse".into(), ht::finalize_self_use(detail.self_use.as_ref(), stored_delta.as_ref(), storage.as_ref()));
        set(kpis, "tariff", Value::Object(tariff_v));
        fits
    }
}

/// Anzulegender Wert für Volleinspeisung, gewichtet über die Anlagen (`None`, wenn keine Anlage aufzulösen ist).
fn full_feed_applicable_value(
    plants: Option<&Value>,
    applicable: &dyn ApplicableValues,
    av_summary: &Value,
    weighted_av: Option<f64>,
) -> Option<f64> {
    let list = plants.and_then(Value::as_array).filter(|a| !a.is_empty())?;
    if !applicable.has_lookup() {
        return weighted_av;
    }
    let (mut total, mut wct, mut resolved) = (0.0, 0.0, 0);
    for p in list {
        let kwp = number(premium_kwp_of(p));
        if !kwp.is_finite() || kwp <= 0.0 {
            continue;
        }
        let at = p.get("commissionedAt").cloned().unwrap_or(Value::Null);
        let full = applicable.lookup(av_summary, &at, kwp, Some("full"));
        let partial = applicable.lookup(av_summary, &at, kwp, Some("partial"));
        let fv = if full.is_null() { None } else { finite_opt(number(Some(&full))) };
        let pv = if partial.is_null() { None } else { finite_opt(number(Some(&partial))) };
        let ct = fv.or(pv)?;
        total += kwp;
        wct += kwp * ct;
        resolved += 1;
    }
    if total <= 0.0 || resolved == 0 {
        return weighted_av;
    }
    Some(round2(wct / total))
}

/// Frühestes Inbetriebnahmedatum der Anlagen (für die Negativpreis-Regel).
pub(crate) fn earliest_commissioning(plants: Option<&Value>) -> Value {
    let mut dates: Vec<String> = plants
        .and_then(Value::as_array)
        .map(|a| {
            a.iter().filter_map(|p| p.get("commissionedAt").and_then(Value::as_str)).filter(|s| !s.is_empty()).map(str::to_string).collect()
        })
        .unwrap_or_default();
    dates.sort();
    match dates.first() {
        Some(s) => json!(s),
        None => plants.and_then(|p| p.get(0)).and_then(|p| p.get("commissionedAt")).cloned().unwrap_or(Value::Null),
    }
}

/// Rechenstand für diese Anfrage anlegen (die `let`-Variablen von Node-`getSummary`).
fn new_calc<'a>(
    d: &'a HistoryDeps,
    view: &str,
    r: &Resolved,
    av: &AppliedValues,
    feed_in: FeedIn,
    smv_monthly: &Value,
    optimizer: &Value,
) -> Calc<'a> {
    let (range, pricing, tariff) = (&r.range, &r.pricing, &r.tariff);
    let (ev_full, ev_partial, weighted_av) = (av.ev_full, av.ev_partial, av.weighted_av);
    let costs = pricing.get("costs");
    let pv_cost = number(costs.and_then(|c| c.get("pvCtKwh")));
    let battery_cost = effective_battery_cost_ct_kwh(costs);
    let mut warn = Vec::new();
    let stages = dvhub_control::battery_stages::sanitize_battery_stages(optimizer.get("batteryStages"), &mut warn);
    let capacity_fallback = fin(optimizer.get("batteryCapacityWh"));
    Calc {
        cacheable: r.cacheable,
        provider_tariff: r.provider_tariff,
        _deps: d,
        view: view.to_string(),
        range: range.clone(),
        pricing: pricing.clone(),
        tariff: tariff.clone(),
        neg_rule: feed_in.neg_rule.clone(),
        ev_full,
        ev_partial,
        weighted_av,
        smv_monthly: smv_monthly.clone(),
        pv_cost,
        battery_cost,
        feed_in,
        stages,
        capacity_fallback,
        consecutive_neg_hours: 0.0,
        last_neg_hour: None,
        comparison_by_date: HashMap::new(),
        comparison_source_by_key: HashMap::new(),
        tariff_mode_by_date: HashMap::new(),
        tariff_day_by_date: HashMap::new(),
        kpi: initial_kpi(ev_full, ev_partial),
        detail_sums: ht::create_tariff_sums(true, true),
        month_sums: (view == "all").then(BTreeMap::new),
        missing_import: 0.0,
        missing_market: 0.0,
        incomplete: 0.0,
        estimated: 0.0,
        slot_count: 0.0,
        rows: RowsAcc::new(view),
        active_export_months: Vec::new(),
        local_live_slots: 0.0,
        vrm_import_slots: 0.0,
        vrm_runs: Vec::new(),
        vrm_slots: 0.0,
        last_from_vrm: false,
        keep_full: !(view == "year" || view == "all"),
        slots: Vec::new(),
    }
}

/// Summen abschließen: feste Vergleichsquellen, Negativpreis-Regel und §51-Verlängerung, Einspeisepreise.
/// Liefert die Tarif-Summen des Zeitraums und die Kennzahlen.
fn finish_kpi_totals(c: &mut Calc<'_>, neg_rule: &NegPriceRule, view: &str) -> (TariffSums, Obj) {
    let detail = std::mem::take(&mut c.detail_sums);
    let mut kpis = std::mem::take(&mut c.kpi);
    // Sätze mit fester Vergütung aus den ungerundeten Summen (wie in `finalize_aggregate_sums`).
    let exact = kpis.contains_key(feed_in::FIXED_KWH).then(|| kpis.clone());
    finalize_aggregate_sums(&mut kpis, None, false);
    if let Some(Value::Object(src)) = kpis.get("fixedCompareSources").cloned() {
        let list: Vec<Value> = src
            .into_iter()
            .map(|(_, mut e)| {
                if let Some(m) = e.as_object_mut() {
                    let v = round2(n0(m, "importKwh"));
                    setn(m, "importKwh", v);
                }
                e
            })
            .collect();
        set(&mut kpis, "fixedCompareSources", Value::Array(list));
    } else {
        set(&mut kpis, "fixedCompareSources", json!([]));
    }
    let neg_slots = n0(&kpis, "negPriceAffectedSlots");
    let ext_hours = round2(neg_slots * (SLOT_BUCKET_SECONDS as f64 / 3600.0));
    set(&mut kpis, "negPriceRule", json!(neg_rule.rule));
    set(&mut kpis, "negPriceRuleDescription", json!(neg_rule.description));
    setn(&mut kpis, "eegExtensionHours", ext_hours);
    setn(&mut kpis, "eegExtensionMonths", if ext_hours > 0.0 { round2(ext_hours / 730.5) } else { 0.0 });
    let vlv = vollast_viertelstunden(neg_slots);
    setn(&mut kpis, "negPriceQuarterHourCount", neg_slots);
    setn(&mut kpis, "volllastViertelstunden", vlv);
    set(
        &mut kpis,
        "eegExtensionMonthsVlv",
        if view == "year" { jn(round2(num0(extension_from_vollast(vlv).get("accruedMonths")))) } else { Value::Null },
    );
    // Mit fester Vergütung nur über die bewertete Menge: Ohne Preis ist auch kein Erlös gezählt.
    let (wek, wer) = match &exact {
        Some(x) => (n0(x, feed_in::FIXED_KWH) + n0(x, feed_in::BEFORE_KWH), n0(x, "exportRevenueEur")),
        None => (n0(&kpis, "exportKwh"), n0(&kpis, "exportRevenueEur")),
    };
    set(&mut kpis, "avgSpotPriceCtKwh", if wek > 0.0 { jn(round2((wer / wek) * 100.0)) } else { Value::Null });
    set(&mut kpis, "avgSpotPriceBasis", json!(view));
    for k in ["exportPvRevenueEur", "exportBatteryRevenueEur", "exportPvValuedKwh", "exportBatteryValuedKwh"] {
        let v = round2(n0(&kpis, k));
        setn(&mut kpis, k, v);
    }
    let rate = |k: &Obj, rev: &str, kwh: &str| {
        let k = exact.as_ref().unwrap_or(k);
        if n0(k, kwh) > 0.0 { jn(round2((n0(k, rev) / n0(k, kwh)) * 100.0)) } else { Value::Null }
    };
    let v = rate(&kpis, "exportPvRevenueEur", "exportPvValuedKwh");
    set(&mut kpis, "exportPvCtKwh", v);
    let v = rate(&kpis, "exportBatteryRevenueEur", "exportBatteryValuedKwh");
    set(&mut kpis, "exportBatteryCtKwh", v);
    for k in ["exportSecondBatteryRevenueEur", "exportSecondBatteryValuedKwh"] {
        let v = round2(n0(&kpis, k));
        setn(&mut kpis, k, v);
    }
    let v = rate(&kpis, "exportSecondBatteryRevenueEur", "exportSecondBatteryValuedKwh");
    set(&mut kpis, "exportSecondBatteryCtKwh", v);

    (detail, kpis)
}

/// `applyPvFullLoadHours`.
fn apply_pv_full_load_hours(kpis: &mut Obj, plants: Option<&Value>) {
    let cap_kwp_cfg = summarize_configured_pv_capacity(plants);
    let flh = match cap_kwp_cfg {
        Some(k) if k > 0.0 && n0(kpis, "pvKwh") > 0.0 => Some(round2(n0(kpis, "pvKwh") / k)),
        _ => None,
    };
    set(kpis, "configuredPvCapacityKwp", opt(cap_kwp_cfg));
    set(kpis, "pvFullLoadHours", opt(flh));
}

/// Zyklen der Zeilen mit Wert (Summe, auf 2 Stellen).
fn apply_cycles(kpis: &mut Obj, base_rows: &[Obj]) {
    let with_cycles: Vec<&Obj> = base_rows.iter().filter(|r| r.get("cycles").is_some_and(|v| !v.is_null())).collect();
    set(
        kpis,
        "cycles",
        if with_cycles.is_empty() {
            Value::Null
        } else {
            jn(dvhub_types::js::math_round(with_cycles.iter().map(|r| n0(r, "cycles")).sum::<f64>() * 100.0) / 100.0)
        },
    );
}

/// `meta` mit gewähltem Datum, aktuellem Datum und den nicht aufgelösten Viertelstunden.
fn base_meta(c: &Calc<'_>, date: &str, current_date: &str) -> Obj {
    let mut meta = Obj::new();
    set(&mut meta, "selectedDate", json!(date));
    set(&mut meta, "currentDate", json!(current_date));
    set(
        &mut meta,
        "unresolved",
        json!({ "missingImportPriceSlots": jn(c.missing_import), "missingMarketPriceSlots": jn(c.missing_market),
                    "incompleteSlots": jn(c.incomplete), "estimatedSlots": jn(c.estimated), "slotCount": jn(c.slot_count) }),
    );
    meta
}

/// DV-Erlös nach der Marktprämie neu rechnen (Woche, Monat, Jahr, Alle).
fn recompute_dv_revenue(kpis: &mut Obj, view: &str) {
    if matches!(view, "week" | "month" | "year" | "all") {
        let fmp = n0(kpis, "marketPremiumEur");
        let ek = n0(kpis, "exportKwh");
        let dv_rev = round2(n0(kpis, "exportRevenueEur") + fmp);
        let dv_ct = if ek > 0.0 { jn(round2((dv_rev / ek) * 100.0)) } else { Value::Null };
        let excess = kpis.get("hypSurplusFeedInEur").filter(|v| !v.is_null()).map(|h| round2(dv_rev - number(Some(h))));
        let net = match (excess, kpis.get("dvCostEur").filter(|v| !v.is_null())) {
            (Some(e), Some(c)) => Some(round2(e - number(Some(c)))),
            _ => None,
        };
        setn(kpis, "dvRevenueEur", dv_rev);
        set(kpis, "dvRevenueCtKwh", dv_ct);
        set(kpis, "dvExcessEur", opt(excess));
        set(kpis, "dvNetAdvantageEur", opt(net));
    }
}

/// Feste Einspeisevergütung im Zeitraum (Issue #49): Satz und Menge ausweisen. War alles fest vergütet, gibt es weder
/// Marktprämie noch einen Vergleich mit der Direktvermarktung: Diese Felder bleiben leer, denn an ihnen erkennen Apps und
/// Oberfläche die Direktvermarktung. Ein gemischter Zeitraum behält sie, nur „lohnt sich die Direktvermarktung?“ entfällt.
fn apply_fixed_feed_in(view: &str, kpis: &mut Obj, meta: &mut Obj, rows: &mut [Obj], fixed: &FixedFeedIn) {
    for row in rows.iter_mut() {
        if feed_in::only_fixed(row) {
            for k in ["marketPremiumEur", "marketPremiumCtKwh"] {
                set(row, k, Value::Null);
            }
        }
        for k in [feed_in::FIXED_KWH, feed_in::BEFORE_KWH] {
            row.shift_remove(k);
        }
    }
    let kwh = kpis.shift_remove(feed_in::FIXED_KWH);
    let before = kpis.shift_remove(feed_in::BEFORE_KWH);
    let Some(kwh) = kwh else { return };
    let mut info = as_obj(feed_in::fixed_to_json(fixed));
    set(&mut info, "exportKwh", kwh);
    set(kpis, "fixedFeedIn", Value::Object(info));
    for k in ["dvExcessEur", "dvCostEur", "dvNetAdvantageEur"] {
        set(kpis, k, Value::Null);
    }
    if before.is_some() {
        return;
    }
    for k in [
        "dvRevenueEur",
        "dvRevenueCtKwh",
        "hypFullFeedInCtTotal",
        "hypSurplusFeedInCtTotal",
        "hypFullFeedInEur",
        "hypSurplusFeedInEur",
        "hypFullFeedInCtKwh",
        "hypSurplusFeedInCtKwh",
        "awFullCtKwh",
        "awPartialCtKwh",
        "marketPremiumEur",
        "marketPremiumCtKwh",
        "marketPremium",
        "weightedApplicableValueCtKwh",
        "periodMarketValueCtKwh",
        "annualMarketValueCtKwh",
    ] {
        set(kpis, k, Value::Null);
    }
    set(meta, "marketPremium", Value::Null);
    if view != "day" {
        // Durchschnittssatz: Daran erkennen die Apps den rein fest vergüteten Zeitraum.
        let average = cp(kpis, "avgSpotPriceCtKwh");
        set(kpis, "fixedFeedInCtKwh", average);
    }
}

/// Tarif je Monat (Jahr: aus den Zeilen, Alle: aus den Monatssummen).
fn build_tariff_month_rows(view: &str, base_rows: &[Obj], c: &Calc<'_>, exclude: bool) -> Option<Value> {
    match view {
        "year" => Some(Value::Array(
            base_rows
                .iter()
                .map(|r| {
                    let mut m = Obj::new();
                    set(&mut m, "key", cp(r, "key"));
                    if let Some(Value::Object(t)) = r.get("tariff") {
                        for (k, v) in t {
                            m.insert(k.clone(), v.clone());
                        }
                    }
                    Value::Object(m)
                })
                .collect(),
        )),
        "all" => Some(Value::Array(
            c.month_sums
                .as_ref()
                .map(|ms| {
                    ms.iter()
                        .map(|(k, s)| {
                            let mut m = Obj::new();
                            set(&mut m, "key", json!(k));
                            for (kk, v) in ht::finalize_tariff_row(s, exclude) {
                                m.insert(kk, v);
                            }
                            Value::Object(m)
                        })
                        .collect()
                })
                .unwrap_or_default(),
        )),
        _ => None,
    }
}

/// Streuung der Tarif-Preise (`tariffScatter`).
fn build_tariff_scatter(view: &str, slots: &[Obj], exclude: bool, fits: &ht::TariffFits) -> Obj {
    let mut sc = Obj::new();
    set(&mut sc, "excludeEstimated", json!(exclude));
    set(&mut sc, "bins", ht::build_scatter_bins(&fits.bin_list));
    if matches!(view, "week" | "month" | "day") {
        let p = ht::build_scatter_points(slots.iter(), exclude);
        set(&mut sc, "points", p.get("points").cloned().unwrap_or(Value::Null));
        set(&mut sc, "thinned", p.get("thinned").cloned().unwrap_or(Value::Null));
    } else {
        set(&mut sc, "points", Value::Null);
        set(&mut sc, "thinned", json!(false));
    }
    set(&mut sc, "fits", fits.fits.clone());
    set(&mut sc, "overallFit", fits.overall.clone());
    set(&mut sc, "spotP10CtKwh", opt(fits.spot_p10));
    set(&mut sc, "spotP90CtKwh", opt(fits.spot_p90));
    sc
}

/// `meta`: Quellen der Viertelstunden und Stand der anzulegenden Werte.
fn finish_meta(meta: &mut Obj, c: &Calc<'_>, av: &AppliedValues) {
    let (wav, aw_full, auto_av) = (&av.wav, av.aw_full, &av.auto_av);
    set(meta, "sourceSummary", json!({ "localLiveSlots": jn(c.local_live_slots), "vrmImportSlots": jn(c.vrm_import_slots) }));
    set(
        meta,
        "applicableValue",
        json!({
            "status": wav.get("status").cloned().unwrap_or(Value::Null),
            "missingMonths": wav.get("missingMonths").cloned().unwrap_or(json!([])),
            "fullFeedStatus": if aw_full.is_some() { json!("ok") } else { auto_av.get("status").cloned().unwrap_or(Value::Null) },
            "fullFeedMissingMonths": if aw_full.is_some() { json!([]) } else { auto_av.get("missingMonths").cloned().unwrap_or(json!([])) },
        }),
    );
}

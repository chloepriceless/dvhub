//! Nachweis V (BAUPLAN §3.2, `dvhub-prices`): Preisrechner und reine Preis-Funktionen gegen die Golden-Vektoren aus Node 84694cce.

mod support;

use dvhub_prices::js;
use dvhub_prices::price_outlook as po;
use dvhub_prices::price_store::{ProviderStore, fit_provider_estimate_json};
use dvhub_prices::pricing_period_warning::pricing_period_end_warning;
use dvhub_prices::provider_pricing::{provider_import_price_ct_kwh, provider_mode_in_use};
use dvhub_prices::user_energy_pricing as uep;
use dvhub_prices::{common, tz};
use serde_json::{Value, json};
use support::{Got, arg, ok, opt, replay};

const CM: &str = "config-model.js";
const UEP: &str = "user-energy-pricing.js";
const PP: &str = "services/tariff-provider/provider-pricing.js";
const PS: &str = "services/tariff-provider/price-store.js";
const PO: &str = "services/optimizer/price-outlook.js";
const COMMON: &str = "services/tariff-provider/common.js";

fn pricing_arg(v: &dvhub_vectors::Vector, i: usize) -> Value {
    arg(v, i).cloned().unwrap_or_else(|| json!({}))
}

fn time_zone(o: Option<&Value>) -> String {
    opt(o, "timeZone").filter(|t| js::truthy(Some(t))).map_or_else(|| tz::BERLIN.to_string(), |t| js::to_js_string(Some(t)))
}

// --- config-model.js (Nutzerpreise mit Zeiträumen und „gilt ab“) ---------------------------------------------------------

#[test]
fn v_slot_preis_resolve_user_import_price() {
    let store = ProviderStore::new();
    replay(CM, "resolveUserImportPriceCtKwhForSlot", 150, |v| {
        ok(js::jopt(uep::resolve_user_import_price_ct_kwh_for_slot(&store, arg(v, 0), &pricing_arg(v, 1), &time_zone(arg(v, 2)))))
    });
}

/// Rundung des Preisrechners: config-model rundet mit `Math.round((v + EPSILON) · 100) / 100`, nicht über
/// `toFixed(2)` – bei 30,345 (binär 30,34499…) gibt das 30,35 statt 30,34 (Fund 08.12. über buildPriceOutlookPayload;
/// Node-Gegenprobe: `resolveUserImportPriceCtKwhForSlot({ts, ct_kwh: 10.5}, …)` = 30.35).
#[test]
fn slot_preis_rundet_wie_config_model() {
    let p = json!({"mode": "dynamic", "dynamicComponents": {"energyMarkupCtKwh": 2, "gridChargesCtKwh": 10, "leviesAndFeesCtKwh": 3, "vatPct": 19}});
    let row = json!({"ts": 1_794_657_600_000_i64, "ct_kwh": 10.5});
    assert_eq!(uep::resolve_user_import_price_ct_kwh_for_slot(&ProviderStore::new(), Some(&row), &p, tz::BERLIN), Some(30.35));
    // user-energy-pricing.js (Preisvergleich ohne Zeiträume) rundet über toFixed: 30,34
    assert_eq!(uep::resolve_import_price_ct_kwh_for_slot(&ProviderStore::new(), Some(&row), &p, tz::BERLIN), Some(30.34));
}

#[test]
fn v_tarif_beschreibung() {
    replay(CM, "describeUserImportTariffForSlot", 150, |v| {
        ok(uep::describe_user_import_tariff_for_slot(arg(v, 0), &pricing_arg(v, 1), &time_zone(arg(v, 2))))
    });
}

#[test]
fn v_tarif_modus() {
    replay(CM, "resolveUserImportTariffModeForTimestamp", 150, |v| {
        ok(Value::from(uep::resolve_user_import_tariff_mode_for_timestamp(arg(v, 0), &pricing_arg(v, 1), &time_zone(arg(v, 2)))))
    });
}

#[test]
fn v_vergleichs_festpreis_und_grundgebuehr() {
    replay(CM, "resolveComparisonFixedPriceForDate", 150, |v| {
        ok(uep::resolve_comparison_fixed_price_for_date(arg(v, 0), &pricing_arg(v, 1)))
    });
    replay(CM, "resolveComparisonBaseFeeForDate", 150, |v| ok(uep::resolve_comparison_base_fee_for_date(arg(v, 0), &pricing_arg(v, 1))));
}

#[test]
fn v_gilt_ab_und_aktiver_zeitraum() {
    replay(CM, "resolveBaseTariffValidFrom", 25, |v| {
        let o = arg(v, 1);
        ok(uep::resolve_base_tariff_valid_from(&pricing_arg(v, 0), opt(o, "today"), opt(o, "firstProviderPriceDate")))
    });
    replay(CM, "resolveActiveUserEnergyPricingForTimestamp", 5, |v| {
        ok(uep::resolve_active_for_timestamp(arg(v, 0), &pricing_arg(v, 1), &time_zone(arg(v, 2))).unwrap_or(Value::Null))
    });
}

// --- user-energy-pricing.js --------------------------------------------------------------------------------------------

#[test]
fn v_preisvergleich_ohne_zeitraeume() {
    let store = ProviderStore::new();
    replay(UEP, "configuredModule3Windows", 1, |v| {
        ok(Value::Array(uep::configured_module3_windows(&pricing_arg(v, 0)).iter().map(uep::Module3Window::to_json).collect()))
    });
    replay(UEP, "effectiveBatteryCostCtKwh", 1, |v| ok(js::jopt(uep::effective_battery_cost_ct_kwh(arg(v, 0).or(Some(&json!({})))))));
    replay(UEP, "mixedCostCtKwh", 1, |v| ok(js::jopt(uep::mixed_cost_ct_kwh(arg(v, 0).or(Some(&json!({})))))));
    replay(UEP, "resolveImportPriceCtKwhForSlot", 4, |v| {
        let tz = arg(v, 2).and_then(Value::as_str).unwrap_or(tz::BERLIN).to_string();
        ok(js::jopt(uep::resolve_import_price_ct_kwh_for_slot(&store, arg(v, 0), &pricing_arg(v, 1), &tz)))
    });
    replay(UEP, "slotComparison", 2, |v| {
        let tz = arg(v, 2).and_then(Value::as_str).unwrap_or(tz::BERLIN).to_string();
        ok(uep::slot_comparison(&store, arg(v, 0), &pricing_arg(v, 1), &tz))
    });
}

// --- provider-pricing.js / price-store.js -------------------------------------------------------------------------------

#[test]
fn v_anbieterpreis_ohne_gespeicherten_preis() {
    // Aufgenommen mit leerem Speicher und ohne Schätzgerade (die Node-Tests mit gefülltem Speicher prüfen über die
    // Rechner-Funktion; siehe anbieterpreis_mit_speicher in tests/anbieter.rs).
    let store = ProviderStore::new();
    replay(PP, "providerImportPriceCtKwh", 190, |v| {
        let window = arg(v, 2).and_then(|w| w.get("priceCtKwh")).map(|p| js::number(Some(p)));
        ok(js::jopt(provider_import_price_ct_kwh(&store, arg(v, 0), &pricing_arg(v, 1), window)))
    });
    replay(PP, "providerModeInUse", 30, |v| ok(Value::Bool(provider_mode_in_use(&pricing_arg(v, 0), arg(v, 1)))));
}

#[test]
fn v_preisspeicher() {
    replay(PS, "fitProviderEstimate", 4, |v| ok(fit_provider_estimate_json(arg(v, 0).unwrap_or(&json!([])))));
    let store = ProviderStore::new();
    // Aufgenommen wurden nur Abfragen auf leeren Speicher (null).
    replay(PS, "providerSlotAt", 150, |v| {
        ok(store
            .slot_at(arg(v, 0))
            .map_or(Value::Null, |s| json!({"ctKwh": s.ct_kwh, "durationMs": s.duration_ms, "provider": s.provider})))
    });
    replay(PS, "firstProviderSlotMs", 1, |_| ok(js::jopt(store.first_slot_ms().map(|x| x as f64))));
    replay(PS, "getProviderEstimate", 1, |_| ok(store.estimate().map_or(Value::Null, |e| e.raw)));
}

// --- pricing-period-warning.js -----------------------------------------------------------------------------------------

#[test]
fn v_zeitraum_warnung() {
    replay("services/pricing-period-warning.js", "pricingPeriodEndWarning", 10, |v| {
        let o = arg(v, 2);
        let tzv = opt(o, "timeZone").and_then(Value::as_str).map(str::to_string);
        let lead = opt(o, "leadDays").and_then(Value::as_f64);
        let now = js::number(arg(v, 1)) as i64;
        ok(pricing_period_end_warning(&pricing_arg(v, 0), now, tzv.as_deref(), lead).map_or(Value::Null, Value::from))
    });
}

// --- price-outlook.js ---------------------------------------------------------------------------------------------------

fn outlook_arg(v: Option<&Value>) -> Option<po::Outlook> {
    v.filter(|o| js::truthy(Some(o))).and_then(po::Outlook::from_json)
}

#[test]
fn v_preisprognose_rein() {
    replay(PO, "parseOutlook", 10, |v| ok(po::parse_outlook_json(arg(v, 0).unwrap_or(&Value::Null))));
    replay(PO, "outlookUsable", 6, |v| {
        let o = arg(v, 1);
        let now = opt(o, "nowMs").map_or(f64::NAN, |x| js::number(Some(x)));
        let max = opt(o, "maxAgeMs").map_or(po::OUTLOOK_MAX_AGE_MS as f64, |x| js::number(Some(x)));
        let r = po::outlook_usable(outlook_arg(arg(v, 0)).as_ref(), now, max);
        ok(match r {
            Ok(()) => json!({"ok": true, "reason": null}),
            Err(e) => json!({"ok": false, "reason": e}),
        })
    });
    replay(PO, "realPriceCoverage", 20, |v| ok(po::real_price_coverage_json(arg(v, 0).unwrap_or(&Value::Null))));
    replay(PO, "fillPriceSlotsFromOutlook", 40, |v| {
        let list = arg(v, 0).and_then(Value::as_array).cloned().unwrap_or_default();
        let o = arg(v, 1);
        let until = opt(o, "untilMs").map_or(f64::NAN, |x| x.as_f64().unwrap_or(f64::NAN));
        let now = opt(o, "nowMs").map_or(f64::NAN, |x| js::number(Some(x)));
        ok(po::fill_price_slots_from_outlook(&list, outlook_arg(opt(o, "outlook")).as_ref(), until, now).to_json())
    });
    replay(PO, "outlookContiguousEndMs", 4, |v| {
        let from = arg(v, 1).and_then(Value::as_f64).unwrap_or(f64::NAN);
        ok(js::jopt(po::outlook_contiguous_end_ms(outlook_arg(arg(v, 0)).as_ref(), from)))
    });
    replay(PO, "nextScheduledFetchMs", 3, |v| ok(json!(po::next_scheduled_fetch_ms(js::number(arg(v, 0)) as i64))));
    replay(PO, "outlookFetchDue", 5, |v| {
        let s = arg(v, 0);
        let cache = opt(s, "cache").filter(|c| js::truthy(Some(c)));
        let at = opt(s, "lastAttemptAt").and_then(Value::as_f64);
        let okv = opt(s, "lastAttemptOk").and_then(Value::as_bool);
        let fetched = js::number(cache.and_then(|c| c.get("fetchedAt")));
        ok(Value::Bool(po::outlook_fetch_due(cache.is_some(), fetched, at, okv, js::number(arg(v, 1)))))
    });
    replay(PO, "outlookDisabledReason", 20, |v| {
        ok(po::outlook_disabled_reason(arg(v, 0).unwrap_or(&Value::Null)).map_or(Value::Null, Value::from))
    });
    replay(PO, "publicPriceTail", 3, |v| ok(po::public_price_tail(arg(v, 0))));
}

/// Golden `price-outlook*.test.js`: Antwort von `GET /api/price/outlook` (ohne horizonHint, der gehört `dvhub-optimizer`).
#[test]
fn v_preisprognose_antwort() {
    replay(PO, "buildPriceOutlookPayload", 15, |v| {
        let a = arg(v, 0);
        let state = opt(a, "state");
        let cfg = opt(a, "cfg").cloned().unwrap_or(Value::Null);
        let now = opt(a, "nowMs").map_or(f64::NAN, |x| js::number(Some(x)));
        let has_service = opt(a, "priceOutlook").is_some_and(|p| js::truthy(Some(p)));
        let cur = if has_service { support::callback_result(v, "0.priceOutlook.current").and_then(po::Current::from_json) } else { None };
        // Ein Dienst ohne current-Rückruf (Wurf o. Ä.) liefert null wie Node.
        let store = ProviderStore::new();
        let memo = po::ImportMemo::default();
        let epex = state.and_then(|s| s.get("epex")).and_then(|e| e.get("data"));
        let tail = state.and_then(|s| s.get("optimizer")).and_then(|o| o.get("eosPriceTail"));
        ok(po::build_price_outlook_payload(&store, &memo, epex, tail, &cfg, cur.as_ref(), now))
    });
}

// --- common.js ---------------------------------------------------------------------------------------------------------

#[test]
fn v_gemeinsame_helfer() {
    let tzs = |v: &dvhub_vectors::Vector, i| arg(v, i).and_then(Value::as_str).unwrap_or(tz::BERLIN).to_string();
    replay(COMMON, "localDateOf", 150, |v| ok(Value::from(common::local_date_of(js::number(arg(v, 0)) as i64, &tzs(v, 1)))));
    replay(COMMON, "localMinuteOfDay", 10, |v| ok(json!(common::local_minute_of_day(js::number(arg(v, 0)) as i64, &tzs(v, 1)))));
    replay(COMMON, "addDaysToDate", 15, |v| {
        let d = js::to_js_string(arg(v, 0));
        match common::add_days_to_date(&d, js::number(arg(v, 1)) as i64) {
            Some(x) => ok(Value::from(x)),
            None => Some(Got::Throws("RangeError: Invalid time value".into())),
        }
    });
    replay(COMMON, "localMidnight", 20, |v| {
        let d = js::to_js_string(arg(v, 0));
        let (ms, iso) = common::local_midnight(&d, &tzs(v, 1)).unwrap_or((0, String::new()));
        ok(json!({"ms": ms, "iso": iso}))
    });
    replay(COMMON, "pointsToSlots", 6, |v| ok(common::points_to_slots_json(arg(v, 0).unwrap_or(&json!([])))));
}

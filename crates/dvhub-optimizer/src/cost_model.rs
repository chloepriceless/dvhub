//! Kostenmodell des internen Planers (Node `services/optimizer/cost-model.js` @84694cce): Bezugs- und
//! Einspeisepreis je Slot.
//!
//! * [`compute_slot_costs`] – Bezugspreis aus Spot + Umlagen (fest/dynamisch/gemischt, §14a-Abschlag) und
//!   Einspeisepreis (fest oder Spot; **negativer Spot → 0**, gilt für alle Tarifarten).
//! * [`enrich_price_slots_with_costs`] – Bezugspreis aus derselben Quelle wie Oberfläche und EOS-Brücke
//!   (`resolveUserImportPriceCtKwhForSlot`, hier als Rückruf: im Dienst der Port `TariffModel`, umgesetzt in `dvhub-prices`), sonst Spot;
//!   Einspeisung nur aus `optimizer.tariff.feedInMode` (`spot`, Groß-/Kleinschreibung egal), sonst fest
//!   (eingetragener Satz [`FixedFeedIn`], sonst anzulegender Wert, sonst `optimizer.tariff.feedInCtKwh`, Vorgabe 7,78).
//! * [`to_eos_strompreis_array`] – Stundenmittel in €/Wh.

use crate::forecast_normalizer::Slot;
use crate::jsv::{num, round, to_js_string, to_number};
use dvhub_config::fixed_feed_in::FixedFeedIn;
use serde_json::{Value, json};

/// `a ?? d` für Zahlen aus der Config (`undefined`/`null` → Vorgabe, sonst `Number`-Semantik der Rechnung).
fn nn(v: Option<&Value>, d: f64) -> f64 {
    match v {
        None | Some(Value::Null) => d,
        Some(x) => to_number(Some(x)),
    }
}

/// `computeSlotCosts(spotCtKwh, tariff, paragraph14a)` → `{importCtKwh, feedInCtKwh, components}`.
pub fn compute_slot_costs(spot: f64, tariff: &Value, p14a: &Value) -> Value {
    let feed_in = if spot < 0.0 {
        0.0
    } else if tariff.get("feedInMode").and_then(Value::as_str) == Some("spot") {
        spot * nn(tariff.get("feedInSpotFactor"), 1.0)
    } else {
        nn(tariff.get("feedInCtKwh"), 7.78)
    };
    if tariff.get("type").and_then(Value::as_str) == Some("fixed") {
        return json!({
            "importCtKwh": tariff.get("fixedCtKwh").cloned().unwrap_or(Value::Null),
            "feedInCtKwh": num(feed_in),
            "components": {"type": "fixed"},
        });
    }
    let netzentgelt = nn(tariff.get("netzentgeltCtKwh"), 9.26);
    let kwk = nn(tariff.get("kwkCtKwh"), 0.446);
    let offshore = nn(tariff.get("offshoreCtKwh"), 0.941);
    let stromnev = nn(tariff.get("stromnevCtKwh"), 1.559);
    let stromsteuer = nn(tariff.get("stromsteuerCtKwh"), 2.05);
    let konzession = nn(tariff.get("konzessionsabgabeCtKwh"), 1.66);
    let vertrieb = nn(tariff.get("vertriebsaufschlagCtKwh"), 0.0);
    let vat = nn(tariff.get("vatPct"), 19.0);
    let p14a_on = crate::jsv::truthy(p14a.get("enabled"));
    let reduction = if p14a_on { nn(p14a.get("reductionCtKwh"), 0.0) } else { 0.0 };
    let mut netto = spot + netzentgelt + kwk + offshore + stromnev + stromsteuer + konzession + vertrieb - reduction;
    if tariff.get("type").and_then(Value::as_str) == Some("mixed") {
        netto = crate::jsv::max(netto, nn(tariff.get("minCtKwh"), 20.0));
    }
    let import = round(netto * (1.0 + vat / 100.0) * 1000.0) / 1000.0;
    json!({
        "importCtKwh": num(import),
        "feedInCtKwh": num(feed_in),
        "components": {
            "spot": num(spot), "netzentgelt": num(netzentgelt), "kwk": num(kwk), "offshore": num(offshore),
            "stromnev": num(stromnev), "stromsteuer": num(stromsteuer), "konzession": num(konzession),
            "vertrieb": num(vertrieb), "p14aReduction": num(reduction), "vatPct": num(vat),
        },
    })
}

/// Bezugspreis-Quelle `resolveUserImportPriceCtKwhForSlot({ts, ct_kwh}, pricing, {timeZone})`.
pub type ImportPriceFn<'a> = dyn Fn(f64, Option<f64>, &Value, &str) -> Option<f64> + 'a;

/// Einspeisepreis eines Slots aus `optimizer.tariff` (+ Anzulegender Wert) wie `enrichPriceSlotsWithCosts`.
pub fn feed_in_ct_kwh(spot: f64, cfg: &Value, applicable_value_ct_kwh: Option<f64>) -> f64 {
    let tariff = cfg.pointer("/optimizer/tariff").filter(|v| !v.is_null());
    let mode = tariff.and_then(|t| t.get("feedInMode")).filter(|v| crate::jsv::truthy(Some(v)));
    let spot_mode = mode.map_or_else(|| "fixed".to_string(), |m| to_js_string(Some(m))).to_lowercase() == "spot";
    let fixed = match applicable_value_ct_kwh {
        Some(x) => x,
        None => nn(tariff.and_then(|t| t.get("feedInCtKwh")), 7.78),
    };
    if spot < 0.0 {
        0.0
    } else if spot_mode {
        spot * nn(tariff.and_then(|t| t.get("feedInSpotFactor")), 1.0)
    } else {
        fixed
    }
}

/// `enrichPriceSlotsWithCosts(priceSlots, cfg, {applicableValueCtKwh})`.
pub fn enrich_price_slots_with_costs(
    slots: &[Slot],
    cfg: &Value,
    applicable_value_ct_kwh: Option<f64>,
    import_price: &ImportPriceFn<'_>,
) -> Vec<Slot> {
    let empty = json!({});
    let pricing = cfg.get("userEnergyPricing").filter(|v| !v.is_null()).unwrap_or(&empty);
    let tz_v = cfg.pointer("/optimizer/timezone").filter(|v| crate::jsv::truthy(Some(v)));
    let tz = tz_v.map_or_else(|| "Europe/Berlin".to_string(), |v| to_js_string(Some(v)));
    // Ein ausdrücklich eingetragener fester Satz geht vor dem anzulegenden Wert; vor seinem „gilt ab“-Tag zählt der Börsenpreis
    // (Issue #49).
    let fixed = FixedFeedIn::from_config(cfg);
    let feed_in = |ts: f64, spot: f64| match &fixed {
        Some(_) if spot < 0.0 => 0.0,
        Some(f) if spot.is_finite() && !f.applies_at(ts as i64) => spot,
        Some(f) => f.ct,
        None => feed_in_ct_kwh(spot, cfg, applicable_value_ct_kwh),
    };
    slots
        .iter()
        .map(|s| {
            let spot = s.ct_kwh.unwrap_or(f64::NAN);
            let import = import_price(s.ts, s.ct_kwh, pricing, &tz).filter(|x| x.is_finite()).unwrap_or(spot);
            Slot { import_ct_kwh: Some(import), feed_in_ct_kwh: Some(feed_in(s.ts, spot)), ..s.clone() }
        })
        .collect()
}

/// `toEosStrompreisArray(enrichedSlots)`: Stundenmittel des Bezugspreises in €/Wh, nach Zeit.
pub fn to_eos_strompreis_array(slots: &[Slot]) -> Vec<f64> {
    let mut buckets: Vec<(f64, f64, usize)> = Vec::new();
    for s in slots {
        let hour = s.ts - (s.ts % 3_600_000.0);
        let v = s.import_ct_kwh.unwrap_or(f64::NAN);
        match buckets.iter_mut().find(|(h, _, _)| *h == hour || (h.is_nan() && hour.is_nan())) {
            Some(b) => {
                b.1 += v;
                b.2 += 1;
            }
            None => buckets.push((hour, v, 1)),
        }
    }
    buckets.sort_by(|a, b| crate::forecast_normalizer::js_cmp(a.0 - b.0));
    buckets.into_iter().map(|(_, sum, n)| sum / n as f64 / 100_000.0).collect()
}

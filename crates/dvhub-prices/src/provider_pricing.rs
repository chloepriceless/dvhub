//! Bezugspreis je Slot im Modus „Vom Stromanbieter“ (Node `services/tariff-provider/provider-pricing.js` @84694cce).
//!
//! `gross_total`: Anbieterpreis ist der Endpreis (nichts dazu, auch kein Modul 3). `net_energy`: Anbieterpreis ist der
//! Energiepreis netto, DVhub rechnet wie beim dynamischen Tarif. Fehlt der Anbieterpreis, wird geschätzt
//! (Ausgleichsgerade, sonst dynamischer Tarif aus dem Börsenpreis).

use crate::js::{self, truthy};
use crate::price_store::ProviderStore;
use serde_json::Value;

pub const PROVIDER_NAMES: [&str; 3] = ["tibber", "lichtblick", "luox"];
pub const PRICE_BASES: [&str; 2] = ["gross_total", "net_energy"];

/// `roundCtKwh` dieses Moduls: `Math.round((Number(value || 0) + EPSILON) * 100) / 100`.
pub fn round_ct(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 { js::round_eps(0.0, 2) } else { js::round_eps(x, 2) }
}

/// `Number(x || 0)`.
pub fn num_or0(v: Option<&Value>) -> f64 {
    if truthy(v) { js::number(v) } else { 0.0 }
}

fn dynamic_gross(energy_ct: f64, components: Option<&Value>, window_gross: Option<f64>) -> f64 {
    let c = |k: &str| num_or0(components.and_then(|c| c.get(k)));
    let energy = if energy_ct.is_nan() || energy_ct == 0.0 { 0.0 } else { energy_ct };
    let with_grid = window_gross.is_none();
    let base = energy + c("energyMarkupCtKwh") + if with_grid { c("gridChargesCtKwh") } else { 0.0 } + c("leviesAndFeesCtKwh");
    let w = window_gross.map_or(0.0, |w| if w.is_nan() { 0.0 } else { w });
    round_ct(base * (1.0 + c("vatPct") / 100.0) + if with_grid { 0.0 } else { w })
}

/// `pricing?.provider?.priceBasis === 'net_energy'`.
pub fn is_net_energy(pricing: &Value) -> bool {
    pricing.get("provider").and_then(|p| p.get("priceBasis")).and_then(Value::as_str) == Some("net_energy")
}

/// `providerImportPriceCtKwh(row, pricing, activeWindow)`; `window_ct` = Preis des aktiven Modul-3-Fensters.
pub fn provider_import_price_ct_kwh(store: &ProviderStore, row: Option<&Value>, pricing: &Value, window_ct: Option<f64>) -> Option<f64> {
    let net = is_net_energy(pricing);
    let components = pricing.get("dynamicComponents").filter(|c| truthy(Some(c)));
    let slot = store.slot_at(row.and_then(|r| r.get("ts")));
    let market = match row.and_then(|r| r.get("ct_kwh")) {
        None | Some(Value::Null) => f64::NAN,
        Some(Value::String(s)) if s.is_empty() => f64::NAN,
        other => js::number(other),
    };
    let provider_ct = match slot {
        Some(s) => s.ct_kwh,
        None => {
            if !market.is_finite() {
                return None;
            }
            match store.estimate() {
                Some(m) => m.slope * market + m.intercept,
                None if !net => return Some(dynamic_gross(market, components, window_ct)),
                None => market,
            }
        }
    };
    if net {
        return Some(dynamic_gross(provider_ct, components, window_ct));
    }
    Some(round_ct(provider_ct))
}

/// `providerModeInUse(pricing, todayLocalDate)`: Anbieter-Modus heute oder künftig (Grundtarif oder ein Zeitraum).
pub fn provider_mode_in_use(pricing: &Value, today: Option<&Value>) -> bool {
    if pricing.get("mode").and_then(Value::as_str) == Some("provider") {
        return true;
    }
    let Some(periods) = pricing.get("periods").and_then(Value::as_array) else { return false };
    periods.iter().any(|p| {
        if p.get("mode").and_then(Value::as_str) != Some("provider") {
            return false;
        }
        if !truthy(today) {
            return true;
        }
        let end = p.get("endDate").filter(|e| truthy(Some(e)));
        let end = js::to_js_string(Some(end.unwrap_or(&Value::String(String::new()))));
        match today {
            Some(Value::String(t)) => end.as_str() >= t.as_str(),
            // Zahl o. Ä.: JS vergleicht dann numerisch
            other => {
                let a = js::string_to_number(&end);
                let b = js::number(other);
                a >= b
            }
        }
    })
}

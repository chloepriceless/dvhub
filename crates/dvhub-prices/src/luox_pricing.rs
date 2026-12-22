//! Endkundenpreis „LUOX Dynamisch“ je Viertelstunde aus den Produktbestandteilen des Portals
//! (Node `services/tariff-provider/luox-pricing.js` @84694cce).
//!
//! VORBEREITET, UNGEPRÜFT wie in Node (hinter `luox.endCustomerPrice.enabled`): Endpreis brutto =
//! (Spot + % × |Spot|) × (1 + MwSt) + Σ feste Bestandteile je kWh brutto.

use crate::js::{self, jnum, truthy};
use serde_json::{Map, Value, json};

const SPOT_CLASSIFICATION: &str = "spot_working_price";
const SPOT_PERCENT_TYPE: &str = "percentage_service_fee_on_spot_working_price";

fn num(v: Option<&Value>) -> Option<f64> {
    if js::nullish_or_empty(v) {
        return None;
    }
    let n = js::number(v);
    n.is_finite().then_some(n)
}

/// JS `a <= b` mit `b` als Zeichenkette (Zeichenketten lexikografisch, sonst als Zahl).
fn le(a: &Value, b: &str) -> bool {
    match a {
        Value::String(s) => s.as_str() <= b,
        other => js::number(Some(other)) <= js::string_to_number(b),
    }
}
fn ge(a: &Value, b: &str) -> bool {
    match a {
        Value::String(s) => s.as_str() >= b,
        other => js::number(Some(other)) >= js::string_to_number(b),
    }
}

fn valid_on(x: &Value, date: &str) -> bool {
    let f = x.get("valid_from").filter(|v| truthy(Some(v)));
    let u = x.get("valid_until").filter(|v| truthy(Some(v)));
    f.is_none_or(|f| js::to_js_string(Some(f)).as_str() <= date) && u.is_none_or(|u| js::to_js_string(Some(u)).as_str() >= date)
}

fn round(v: f64, d: i32) -> f64 {
    js::round_plain(v, d)
}

/// `a || b` als Text für Vorlagen (`undefined` → "undefined").
fn or_text(a: Option<&Value>, b: Option<&Value>) -> String {
    if truthy(a) { js::to_js_string(a) } else { js::to_js_string(b) }
}

/// `a || b` als Wert (`None` = undefined).
fn or_val<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    if truthy(a) { a } else { b }
}

fn arr(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn empty(reason: &str) -> Map<String, Value> {
    match json!({
        "complete": false, "displayName": null, "productName": null, "percentOfSpot": null, "vatPct": null,
        "perKwh": null, "perKwhItems": [], "monthlyItems": [], "notes": [reason]
    }) {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn item(name: Option<&Value>, net: f64, gross: f64) -> Value {
    let mut m = Map::new();
    if let Some(n) = name {
        m.insert("name".into(), n.clone());
    }
    m.insert("net".into(), jnum(net));
    m.insert("gross".into(), jnum(gross));
    Value::Object(m)
}

/// `extractLuoxTariff(json, {date})`: Bestandteile des Tarifs am Tag `date` (Ortszeit).
pub fn extract_luox_tariff(json: &Value, date: &str) -> Value {
    let infos = arr(json.get("product_infos"));
    if infos.is_empty() {
        return Value::Object(empty("Keine Produktangaben vom LUOX-Portal."));
    }
    let info = infos.iter().find(|p| {
        let f = p.get("product_valid_from").filter(|v| truthy(Some(v)));
        let u = p.get("product_valid_until").filter(|v| truthy(Some(v)));
        f.is_none_or(|f| le(f, date)) && u.is_none_or(|u| ge(u, date))
    });
    let Some(info) = info else { return Value::Object(empty(&format!("Kein gültiges Produkt am {date}."))) };
    let or_null = |v: Option<&Value>| v.filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null);
    let display_name = or_null(info.get("display_name"));
    let product_name = or_null(info.get("product_name"));
    let with_meta = |mut m: Map<String, Value>| {
        m.insert("displayName".into(), display_name.clone());
        m.insert("productName".into(), product_name.clone());
        m
    };
    let period = arr(info.get("periods")).iter().find(|p| {
        let s = p.get("period_start").filter(|v| truthy(Some(v)));
        let e = p.get("period_end").filter(|v| truthy(Some(v)));
        s.is_none_or(|s| le(s, date)) && e.is_none_or(|e| ge(e, date))
    });
    let Some(period) = period else {
        return Value::Object(with_meta(empty(&format!("Keine Preisperiode am {date} (das Portal kennt Preise nur bis heute)."))));
    };
    let mut notes: Vec<Value> = Vec::new();
    let mut per_kwh: Vec<(f64, f64)> = Vec::new();
    let mut per_kwh_items: Vec<Value> = Vec::new();
    let mut monthly: Vec<Value> = Vec::new();
    let mut spot_item = false;
    let mut ratio: Option<f64> = None;
    let add_ratio = |net: f64, gross: f64, ratio: &mut Option<f64>| {
        if net > 0.0 && gross > 0.0 && ratio.is_none() {
            *ratio = Some(gross / net);
        }
    };
    for it in arr(period.get("product_items")) {
        if !valid_on(it, date) {
            continue;
        }
        let name = if truthy(it.get("display_name")) {
            js::to_js_string(it.get("display_name"))
        } else if truthy(it.get("internal_name")) {
            js::to_js_string(it.get("internal_name"))
        } else if truthy(it.get("classification")) {
            js::to_js_string(it.get("classification"))
        } else {
            "?".into()
        };
        let unit = it.get("unit").and_then(Value::as_str);
        if it.get("classification").and_then(Value::as_str) == Some(SPOT_CLASSIFICATION) && unit == Some("ct/kWh") {
            spot_item = true;
            for c in arr(it.get("associated_costs")) {
                if !valid_on(c, date) {
                    continue;
                }
                if c.get("unit").and_then(Value::as_str) != Some("ct/kWh") {
                    notes.push(Value::from(format!(
                        "Posten „{}“ ({}) nicht je kWh — nicht im Viertelstundenpreis.",
                        or_text(c.get("display_name"), c.get("name")),
                        js::to_js_string(c.get("unit"))
                    )));
                    continue;
                }
                let (Some(net), Some(gross)) = (num(c.get("cost_per_unit_net")), num(c.get("cost_per_unit_gross"))) else { continue };
                add_ratio(net, gross, &mut ratio);
                per_kwh.push((net, gross));
                per_kwh_items.push(item(or_val(c.get("display_name"), c.get("name")), net, gross));
            }
            continue;
        }
        let net = num(it.get("amount_net"));
        let gross = num(it.get("amount_gross"));
        match (unit, net, gross) {
            (Some("ct/kWh"), Some(n), Some(g)) => {
                add_ratio(n, g, &mut ratio);
                per_kwh.push((n, g));
                per_kwh_items.push(item(Some(&Value::from(name)), n, g));
            }
            (Some(u @ ("ct/m" | "ct/y")), _, _) => {
                monthly.push(json!({ "name": name, "unit": u, "net": js::jopt(net), "gross": js::jopt(gross) }));
            }
            _ => notes.push(Value::from(format!("Posten „{name}“ ({}) nicht verrechnet.", js::to_js_string(it.get("unit"))))),
        }
    }
    let mut percent: Option<f64> = None;
    for v in arr(period.get("variable_costs")) {
        if !valid_on(v, date) {
            continue;
        }
        let label = if truthy(v.get("display_name")) {
            js::to_js_string(v.get("display_name"))
        } else {
            or_text(v.get("name"), v.get("cost_type"))
        };
        let ct = v.get("cost_type");
        if ct.and_then(Value::as_str) == Some(SPOT_PERCENT_TYPE)
            && v.get("unit").and_then(Value::as_str) == Some("1/100")
            && num(v.get("value")).is_some()
        {
            percent = num(v.get("value"));
            continue;
        }
        if ct.and_then(Value::as_str) == Some(SPOT_CLASSIFICATION) {
            continue;
        }
        if js::to_js_string(ct).contains("distribution_cost") {
            notes.push(Value::from(format!("{label}: monatlich, Betrag erst nachträglich — nicht im Viertelstundenpreis.")));
            continue;
        }
        let val = if num(v.get("value")).is_some() { format!(", {}", js::to_js_string(v.get("value"))) } else { String::new() };
        notes.push(Value::from(format!(
            "Unbekannter Posten „{label}“ ({}{val}) — nicht verrechnet, bitte prüfen.",
            js::to_js_string(v.get("unit"))
        )));
    }
    if !spot_item {
        let reason = "Kein Börsen-Arbeitspreis im Produkt (kein dynamischer Tarif?).";
        let mut m = with_meta(empty(reason));
        m.insert("monthlyItems".into(), Value::Array(monthly));
        let mut n = vec![Value::from(reason)];
        n.extend(notes);
        m.insert("notes".into(), Value::Array(n));
        return Value::Object(m);
    }
    let vat = match ratio {
        Some(r) if r != 0.0 => js::round_plain((r - 1.0) * 1000.0, 0) / 10.0,
        _ => 19.0,
    };
    if percent.is_none() {
        notes.push(Value::from("Kein prozentualer Aufschlag auf den Spot gefunden — mit 0 % gerechnet."));
    }
    let net_sum = per_kwh.iter().fold(0.0, |s, i| s + i.0);
    let gross_sum = per_kwh.iter().fold(0.0, |s, i| s + i.1);
    json!({
        "complete": true,
        "displayName": display_name,
        "productName": product_name,
        "periodStart": or_null(period.get("period_start")),
        "periodEnd": or_null(period.get("period_end")),
        "percentOfSpot": jnum(percent.unwrap_or(0.0)),
        "vatPct": jnum(vat),
        "perKwh": { "net": jnum(round(net_sum, 7)), "gross": jnum(round(gross_sum, 7)) },
        "perKwhItems": per_kwh_items,
        "monthlyItems": monthly,
        "notes": notes,
    })
}

/// `luoxEndCustomerGrossCtKwh(spotCtKwh, tariff)`.
pub fn luox_end_customer_gross_ct_kwh(spot: Option<&Value>, tariff: &Value) -> Option<f64> {
    let spot = js::number(spot);
    if !truthy(tariff.get("complete")) || !spot.is_finite() {
        return None;
    }
    let pct = {
        let p = js::number(tariff.get("percentOfSpot"));
        if p.is_nan() { 0.0 } else { p }
    };
    let energy = spot + pct / 100.0 * spot.abs();
    let gross = js::number(tariff.get("perKwh").and_then(|p| p.get("gross")));
    Some(round(energy * (1.0 + js::number(tariff.get("vatPct")) / 100.0) + gross, 4))
}

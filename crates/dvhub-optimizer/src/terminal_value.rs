//! Planende-Wert aus der EOS-Lösung (Node `services/optimizer/terminal-value.js` @84694cce).

use crate::jsv::{num, to_number};
use serde_json::{Value, json};

/// Unter so viel gehaltener Energie ist der Wert je kWh nicht aussagekräftig.
pub const MIN_ENERGY_WH: f64 = 10.0;

/// Node `n(v)`: null/undefined/'' → null, sonst `Number(v)` wenn endlich.
fn n(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(x) => Some(to_number(Some(x))).filter(|x| x.is_finite()),
    }
}

fn is_object(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Object(_) | Value::Array(_)))
}

/// Node `marginalEurPerKwhAt(curve, energyWh)`.
pub fn marginal_eur_per_kwh_at(curve: Option<&Value>, energy_wh: Option<&Value>) -> Option<f64> {
    let curve = curve.filter(|c| is_object(Some(c)))?;
    let en = curve.get("energy_wh").and_then(Value::as_array)?;
    let mg = curve.get("marginal_euro_per_kwh").and_then(Value::as_array)?;
    if mg.is_empty() {
        return None;
    }
    let e = n(energy_wh).unwrap_or(0.0);
    if n(en.first()).is_some() && e <= to_number(en.first()) {
        return n(mg.first());
    }
    for i in 0..mg.len() {
        let hi = to_number(en.get(i + 1));
        if !hi.is_finite() {
            break;
        }
        if e < hi {
            return n(mg.get(i));
        }
    }
    n(mg.last())
}

/// Node `deriveTerminalValue(tv)`.
pub fn derive_terminal_value(tv: Option<&Value>) -> Value {
    let Some(tv) = tv.filter(|t| is_object(Some(t))) else {
        return json!({
            "available": false, "ctPerKwh": null, "basis": null, "mode": null,
            "batteryEnergyWh": null, "heldCharge": false,
            "creditedEuro": null, "continuationEuro": null, "tailOperatingEuro": null,
            "importLowCt": null, "importHighCt": null, "source": "eos", "reason": null,
        });
    };
    let mode = tv.get("mode").and_then(Value::as_str);
    let battery = n(tv.get("battery_energy_wh"));
    let credited = n(tv.get("credited_euro"));
    let curve = tv.get("curve").filter(|c| is_object(Some(c)));
    let mut ct: Option<f64> = None;
    let mut basis: Option<&str> = None;
    if let Some(marginal) = marginal_eur_per_kwh_at(curve, tv.get("battery_energy_wh")) {
        ct = Some(marginal * 100.0);
        basis = Some("curve");
    } else if let (Some(b), Some(c)) = (battery, credited)
        && b >= MIN_ENERGY_WH
    {
        ct = Some((c / b) * 100_000.0);
        basis = Some("credit");
    }
    let td = tv.get("tail_diagnostics").filter(|t| is_object(Some(t)));
    let low = td.and_then(|t| n(t.get("min_import_price_euro_per_kwh")));
    let high = td.and_then(|t| n(t.get("max_import_price_euro_per_kwh")));
    let ct = ct.filter(|x| x.is_finite());
    let opt = |x: Option<f64>| x.map_or(Value::Null, num);
    json!({
        "available": ct.is_some(),
        "ctPerKwh": opt(ct),
        "basis": basis,
        "mode": mode,
        "batteryEnergyWh": opt(battery),
        "heldCharge": battery.is_some_and(|b| b >= MIN_ENERGY_WH),
        "creditedEuro": opt(credited),
        "continuationEuro": opt(n(tv.get("continuation_value_euro"))),
        "tailOperatingEuro": opt(n(tv.get("tail_operating_euro"))),
        "importLowCt": opt(low.map(|x| x * 100.0)),
        "importHighCt": opt(high.map(|x| x * 100.0)),
        "source": "eos",
        "reason": tv.get("reason").and_then(Value::as_str).filter(|s| !s.is_empty()),
    })
}

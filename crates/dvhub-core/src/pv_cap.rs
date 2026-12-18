//! PV-Grenze der Lizenzstufe für die Anzeige (Node `licenseService.getCapKwp()`, `capVictronPvForDisplay`) – eine
//! gemeinsame Quelle für `dvhub_forecast::forecast::cap_kwp`, `dvhub_api::status` und `dvhub-mobile`
//! (`family`); die bisherigen Pfade reichen weiter.

use serde_json::Value;

/// Node `licenseService.getCapKwp()`: Stufe `max_kwp`; passt die Anlage (nur volle kWp), gilt ihre Größe.
pub fn cap_kwp(kwp: Option<(f64, f64)>) -> Option<f64> {
    let (cap, declared) = kwp?;
    if !(cap.is_finite() && cap > 0.0) {
        return None;
    }
    Some(if declared > 0.0 && dvhub_config::pv_plants::clean_kwp(declared).floor() <= cap { declared } else { cap })
}

/// Node `capVictronPvForDisplay(victron, capW)` – kappt die angezeigten PV-Felder eines frischen Abzugs.
pub fn cap_victron_pv_for_display(victron: &mut Value, cap_w: Option<f64>) {
    let Some(cap) = cap_w.filter(|c| c.is_finite() && *c > 0.0) else { return };
    let Value::Object(v) = victron else { return };
    let capf = |x: &mut Value| {
        if x.is_null() {
            return;
        }
        if dvhub_config::js::to_number(Some(x)) > cap {
            *x = dvhub_config::js::num(cap);
        }
    };
    for k in ["pvPowerW", "pvAcW", "pvTotalW"] {
        if let Some(x) = v.get_mut(k) {
            capf(x);
        }
    }
    if let Some(Value::Object(d)) = v.get_mut("dcExportMode") {
        for k in ["pvTotalW", "pvDcW"] {
            if let Some(x) = d.get_mut(k) {
                capf(x);
            }
        }
    }
}

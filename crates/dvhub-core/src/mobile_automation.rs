//! Schmale Sicht der Börsenautomatik für die Handy-App – Node `services/mobile-link/automation-view.js` @84694cce
//! (sicherheitsrelevant).
//!
//! `schedule.smallMarketAutomation` trägt auch den Standort (`location`), die Stufen und die Engine. Hat eine Anfrage
//! an `/api/schedule/automation/config` die Kennung `x-dvhub-client: mobile-link` ([`is_mobile_link`]), liefert Node
//! (`routes-api.js:9179/9210`) nur die benannten Felder ([`config_view`]) und nimmt nur sie an ([`parse_patch`], 409
//! `managed_by_plant`, wenn „Meine Anlage“ die Entladeleistung vorgibt). Die Kennung gibt nur **weniger** heraus,
//! sie zu fälschen bringt nichts. `dvhub-mobile` setzt die Sicht zusätzlich im Box-Agenten durch (A-P17-8); `dvhub-kern` wendet sie
//! hier als zweite Schicht wie Node in der Route an.
//!
//! Hier statt in `dvhub-types`, weil ToNumber/Schlüsselreihenfolge (`dvhub_config::js`) über `dvhub-types` liegen.
//! Code 1:1 aus `dvhub_mobile::automation_view` (pkg/17-app d84bbc7); Node-Vektoren in
//! `tests/fixtures/mobile-automation-84694cce.json`.

use serde_json::{Map, Value};

/// Kopfzeile der App-Kennung (setzt der Box-Agent, Node `mobile-link/agent.js`).
pub const CLIENT_HEADER: &str = "x-dvhub-client";
/// Wert der App-Kennung.
pub const MOBILE_LINK_CLIENT: &str = "mobile-link";

/// Node `req.headers['x-dvhub-client'] === 'mobile-link'` (Wert exakt, Name ohne Groß/Klein).
pub fn is_mobile_link(headers: &http::HeaderMap) -> bool {
    headers.get(CLIENT_HEADER).is_some_and(|v| v.as_bytes() == MOBILE_LINK_CLIENT.as_bytes())
}

/// Nur diese Felder liest und schreibt die App (Reihenfolge wie Node `FIELDS`).
pub const MOBILE_AUTOMATION_KEYS: &[&str] =
    &["enabled", "searchWindowStart", "searchWindowEnd", "targetSlotCount", "maxDischargeW", "minSocPct"];

fn hhmm(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b.iter().enumerate().all(|(i, c)| i == 2 || c.is_ascii_digit())
        && matches!((b[0], b[1]), (b'0' | b'1', _) | (b'2', b'0'..=b'3'))
        && b[3] <= b'5'
}

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

fn valid(key: &str, v: &Value) -> bool {
    match key {
        "enabled" => v.is_boolean(),
        "searchWindowStart" | "searchWindowEnd" => v.as_str().is_some_and(hhmm),
        "targetSlotCount" => v.is_null() || finite(v).is_some_and(|x| x.fract() == 0.0 && (0.0..=24.0).contains(&x)),
        "maxDischargeW" => finite(v).is_some_and(|x| x.abs() <= 100_000.0),
        "minSocPct" => finite(v).is_some_and(|x| (0.0..=100.0).contains(&x)),
        _ => false,
    }
}

/// `resolvePlantBattery(cfg).maxDischargeW` – kleinere der Grenzen `optimizer.maxDischargeW`/`inverterMaxPowerW`.
pub fn plant_max_discharge_w(cfg: &Value) -> Option<f64> {
    let opt = cfg.get("optimizer");
    let w = |k: &str| dvhub_config::js::to_number(opt.and_then(|o| o.get(k))).abs();
    [w("maxDischargeW"), w("inverterMaxPowerW")].into_iter().filter(|x| x.is_finite() && *x > 0.0).reduce(f64::min)
}

/// `mobileAutomationConfigView(config, plant)`; `plant_discharge_w` = [`plant_max_discharge_w`].
pub fn config_view(config: Option<&Value>, plant_discharge_w: Option<f64>) -> Value {
    let c = config.and_then(Value::as_object);
    let mut out = Map::new();
    if let Some(c) = c {
        for k in MOBILE_AUTOMATION_KEYS {
            if let Some(v) = c.get(*k).filter(|v| valid(k, v)) {
                out.insert((*k).to_string(), v.clone());
            }
        }
    }
    let from_plant = plant_discharge_w.filter(|x| x.is_finite() && *x > 0.0);
    if let Some(w) = from_plant {
        out.insert("maxDischargeW".into(), dvhub_config::js::num(-w));
    }
    out.insert("maxDischargeFromPlant".into(), Value::Bool(from_plant.is_some()));
    Value::Object(out)
}

/// Ergebnis von [`parse_patch`]: `Err((Status, Fehler))`.
pub type PatchResult = Result<Map<String, Value>, (u16, String)>;

/// `parseMobileAutomationPatch(body, plant)`.
pub fn parse_patch(body: &Value, plant_discharge_w: Option<f64>) -> PatchResult {
    let Some(b) = body.as_object() else { return Err((400, "invalid body".into())) };
    let mut patch = Map::new();
    for (k, v) in dvhub_config::js::js_key_order(b) {
        if !MOBILE_AUTOMATION_KEYS.contains(&k.as_str()) {
            return Err((400, format!("field_not_allowed:{}", dvhub_config::js::utf16_prefix(k, 40))));
        }
        if k == "maxDischargeW" && plant_discharge_w.is_some_and(|x| x.is_finite() && x > 0.0) {
            return Err((409, "managed_by_plant".into()));
        }
        if !valid(k, v) {
            return Err((400, format!("{k} invalid")));
        }
        patch.insert(k.clone(), v.clone());
    }
    if patch.is_empty() {
        return Err((400, "nothing to change".into()));
    }
    Ok(patch)
}

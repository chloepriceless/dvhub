//! Hinweis „mit der Preisprognose bis zu ~5 Tage vorausplanen“ (Node `services/optimizer/eos-horizon-hint.js`
//! @84694cce) samt den Steuerzeitraum-Helfern aus `eos-forecast-bridge.js`, die er braucht.
//!
//! `GET /api/price/outlook` setzt `horizonHint` über [`horizon_hint_for`] ein (Port
//! [`crate::optimizer::HorizonHintSource`]).

use crate::jsv::{at, fin, num, round, to_js_string, to_number};
use serde_json::{Value, json};

pub const HORIZON_HINT_MAX_H: f64 = 120.0;
pub const HORIZON_HINT_MIN_RUNS: f64 = 3.0;
pub const HORIZON_HINT_MIN_GAIN_H: f64 = 12.0;
/// `eos-run-hint.js` `EOS_SLOW_RUN_HINT_S`.
pub const EOS_SLOW_RUN_HINT_S: f64 = 600.0;
const HOUR_MS: f64 = 3_600_000.0;

// eos-forecast-bridge.js
pub const CONTROL_HORIZON_ABS_MAX_H: f64 = 48.0;
pub const CONTROL_HORIZON_FORECAST_MAX_H: f64 = 120.0;
pub const EOS_TAIL_HOURS: f64 = 48.0;
pub const EOS_PREDICTION_HOURS_MAX: f64 = 72.0;
pub const EOS_PREDICTION_HOURS_LIMIT: f64 = 168.0;
pub const EOS_MIN_TAIL_HOURS: f64 = 12.0;
pub const CONTROL_HORIZON_AUTO: &str = "auto";
pub const CONTROL_HORIZON_FORECAST: &str = "forecast";

/// `positiveInt(v)`: `Math.floor(Number(v))`, nur > 0.
pub fn positive_int(v: Option<&Value>) -> Option<f64> {
    let n = to_number(v).floor();
    (n.is_finite() && n > 0.0).then_some(n)
}

/// Node `eos-remote.js` `eosRemoteActive`: seit 1.0.10 immer aus.
pub fn eos_remote_active(_cfg: Option<&Value>) -> bool {
    false
}

/// Node `eos-run-trigger.js` `dvhubTriggersEosRuns`.
pub fn dvhub_triggers_eos_runs(cfg: Option<&Value>) -> bool {
    at(cfg, &["optimizer", "eosStartAfterPreviousRun"]) != Some(&Value::Bool(true))
}

/// Node `controlHorizonMode(cfg)`: `full` | `cap` | `auto` | `forecast`.
pub fn control_horizon_mode(cfg: Option<&Value>) -> &'static str {
    let v = at(cfg, &["optimizer", "eosControlHorizonMaxHours"]);
    let t = to_js_string(v).trim().to_lowercase();
    if t == CONTROL_HORIZON_AUTO {
        return "auto";
    }
    if t == CONTROL_HORIZON_FORECAST {
        return "forecast";
    }
    if positive_int(v).is_some() { "cap" } else { "full" }
}

/// Node `resolveEosPredictionHours(cfg)` (lokales EOS).
pub fn resolve_eos_prediction_hours(cfg: Option<&Value>) -> f64 {
    if let Some(fixed) = positive_int(at(cfg, &["optimizer", "eosPredictionHours"])) {
        return fixed.min(EOS_PREDICTION_HOURS_LIMIT);
    }
    if control_horizon_mode(cfg) == "forecast" {
        return EOS_PREDICTION_HOURS_LIMIT;
    }
    let ctrl = positive_int(at(cfg, &["optimizer", "eosControlHorizonMaxHours"]))
        .unwrap_or(CONTROL_HORIZON_ABS_MAX_H)
        .min(CONTROL_HORIZON_ABS_MAX_H);
    (ctrl + EOS_TAIL_HOURS).min(EOS_PREDICTION_HOURS_MAX)
}

/// Node `resolveControlHorizonMaxHours(cfg)`.
pub fn resolve_control_horizon_max_hours(cfg: Option<&Value>) -> f64 {
    let user = positive_int(at(cfg, &["optimizer", "eosControlHorizonMaxHours"]));
    let with_tail = (resolve_eos_prediction_hours(cfg) - EOS_MIN_TAIL_HOURS).max(1.0);
    if control_horizon_mode(cfg) == "forecast" && !eos_remote_active(cfg) {
        return CONTROL_HORIZON_FORECAST_MAX_H.min(with_tail);
    }
    user.unwrap_or(CONTROL_HORIZON_ABS_MAX_H).min(CONTROL_HORIZON_ABS_MAX_H).min(with_tail)
}

fn fmt_seconds(s: f64) -> String {
    if !s.is_finite() {
        return "—".into();
    }
    if s < 10.0 {
        return format!("{} s", dvhub_config::js::number_to_string(round(s * 10.0) / 10.0).replace('.', ","));
    }
    if s < 120.0 {
        return format!("{} s", dvhub_config::js::number_to_string(round(s)));
    }
    format!("{} min", dvhub_config::js::number_to_string(round(s / 60.0)))
}

/// Eingaben von Node `eosHorizonHint`.
#[derive(Default)]
pub struct HintInput<'a> {
    pub cfg: Option<&'a Value>,
    /// `state.optimizer.eosRun`.
    pub run: Option<&'a Value>,
    /// Ende der lückenlosen Preisprognose hinter den festen Preisen.
    pub outlook_end_ms: Option<f64>,
    /// Ende der PV-Prognose beim letzten Push.
    pub pv_until_ms: Option<f64>,
    /// `full` | `cap` | `auto` | `forecast` (Node-Vorgabe `full`).
    pub control_mode: Option<&'a str>,
    /// Zuletzt an EOS gesendeter Steuerzeitraum (h).
    pub control_hours: Option<&'a Value>,
    pub now_ms: f64,
}

/// Node `eosHorizonHint`; `null` = kein Hinweis.
pub fn eos_horizon_hint(p: &HintInput<'_>) -> Value {
    let cfg = p.cfg;
    if !crate::jsv::truthy(at(cfg, &["optimizer", "eosProxy", "enabled"])) {
        return Value::Null;
    }
    if outlook_disabled_reason(cfg.unwrap_or(&Value::Null)).is_some() {
        return Value::Null;
    }
    if eos_remote_active(cfg) || !dvhub_triggers_eos_runs(cfg) {
        return Value::Null;
    }
    if p.control_mode.unwrap_or("full") == "forecast" {
        return Value::Null;
    }
    let Some(outlook_end) = p.outlook_end_ms.filter(|e| e.is_finite() && *e > p.now_ms) else { return Value::Null };
    let pv_end = p.pv_until_ms.filter(|e| e.is_finite() && *e > p.now_ms);
    let end_ms = pv_end.map_or(outlook_end, |pv| outlook_end.min(pv));
    let mut prospective = cfg.cloned().unwrap_or_else(|| json!({}));
    if !prospective.is_object() {
        prospective = json!({});
    }
    {
        let m = prospective.as_object_mut().expect("Objekt");
        let mut opt = m.get("optimizer").and_then(Value::as_object).cloned().unwrap_or_default();
        opt.insert("eosControlHorizonMaxHours".into(), json!(CONTROL_HORIZON_FORECAST));
        m.insert("optimizer".into(), Value::Object(opt));
    }
    let cfg_max_h = HORIZON_HINT_MAX_H.min(resolve_control_horizon_max_hours(Some(&prospective)));
    let target_hours = cfg_max_h.min(((end_ms - p.now_ms) / HOUR_MS).floor());
    let run = p.run;
    let n = to_number(at(run, &["recentRuns"]));
    let sec_per_h = to_number(at(run, &["secPerControlHour"]));
    let cur_h = to_number(at(run, &["avgControlHours"]));
    let measured = n >= HORIZON_HINT_MIN_RUNS && sec_per_h > 0.0 && cur_h > 0.0;
    let sent_h = to_number(p.control_hours);
    let current_hours = if cur_h > 0.0 {
        Some(round(cur_h))
    } else if sent_h > 0.0 {
        Some(round(sent_h))
    } else {
        None
    };
    if target_hours < current_hours.unwrap_or(34.0) + HORIZON_HINT_MIN_GAIN_H {
        return Value::Null;
    }
    let limited_by_pv = pv_end.is_some_and(|pv| pv < outlook_end) && target_hours < cfg_max_h;
    let limited_by_prediction = !limited_by_pv && cfg_max_h < HORIZON_HINT_MAX_H && target_hours == cfg_max_h;
    let days = round(target_hours / 24.0 * 2.0) / 2.0;
    let days_text = dvhub_config::js::number_to_string(days).replace('.', ",");
    let th = dvhub_config::js::number_to_string(target_hours);
    let mut text = format!("Mit der Preisprognose kann EOS bis zu {days_text} Tage ({th} h) vorausplanen");
    if limited_by_pv {
        text.push_str(" — so weit reicht hier die PV-Prognose");
    }
    if limited_by_prediction {
        text.push_str(" — mehr lässt der eingestellte Prognosehorizont nicht zu (12 h bleiben Schwanz)");
    }
    text.push_str(": Steuerzeitraum „Bis in die Preisprognose“ (Einstellungen → EOS-Optimierung).");
    let mut estimate_s: Option<f64> = None;
    let mut current_s: Option<f64> = None;
    let mut slow = false;
    if measured {
        let est = sec_per_h * target_hours;
        estimate_s = Some(est);
        let avg = to_number(at(run, &["avgDurationS"]));
        let cur = if avg > 0.0 { avg } else { sec_per_h * cur_h };
        current_s = Some(cur);
        slow = est >= EOS_SLOW_RUN_HINT_S;
        text.push_str(&format!(
            " Ein Lauf dauert dann auf diesem Gerät geschätzt {} statt {} (gemessen über {} Läufe bei im Mittel {} h Steuerzeitraum, linear hochgerechnet).",
            fmt_seconds(est),
            fmt_seconds(cur),
            dvhub_config::js::number_to_string(n),
            dvhub_config::js::number_to_string(round(cur_h))
        ));
        if slow {
            text.push_str(" Das ist für dieses Gerät zu lang — besser beim Standard bleiben.");
        }
    } else {
        text.push_str(" Die Rechenzeit wächst etwa im selben Verhältnis wie der Steuerzeitraum (120 h ≈ 4× 30 h); sobald einige Läufe gemessen sind, schätzt DVhub sie hier für dieses Gerät.");
    }
    text.push_str(" Ein längerer Prognosehorizont allein (96–144 h) kostet kaum Rechenzeit, plant die Tage aber nicht Slot für Slot. Umgesetzt wird nur, was auf festen Börsenpreisen liegt. DVhub stellt nichts von selbst um.");
    let r1 = |x: Option<f64>| x.map_or(Value::Null, |v| num(round(v * 10.0) / 10.0));
    json!({
        "text": text,
        "targetHours": num(target_hours),
        "currentHours": current_hours.map(num),
        "estimateS": r1(estimate_s),
        "currentS": r1(current_s),
        "measuredRuns": num(if n.is_finite() { n } else { 0.0 }),
        "slow": slow,
        "limitedByPv": limited_by_pv,
    })
}

/// `horizonHint` für `GET /api/price/outlook` (Node `routes-api.js` `horizonHintFor`): `outlook_end_ms` liefert der
/// Preisdienst (Ende der lückenlosen Prognose hinter den festen Preisen, nur bei festen Preisen bis jetzt + 1 h 15 min),
/// den Rest der Optimierer-Zustand.
pub fn horizon_hint_for(cfg: &Value, optimizer_state: Option<&Value>, outlook_end_ms: Option<f64>, now_ms: f64) -> Value {
    let pv_until = crate::jsv::date_parse(at(optimizer_state, &["eosPriceTail", "lookahead", "pvUntil"])).map(|x| x as f64);
    eos_horizon_hint(&HintInput {
        cfg: Some(cfg),
        run: at(optimizer_state, &["eosRun"]).filter(|r| crate::jsv::truthy(Some(r))),
        outlook_end_ms,
        pv_until_ms: pv_until,
        control_mode: Some(control_horizon_mode(Some(cfg))),
        control_hours: at(optimizer_state, &["eosControlHorizonH"]).filter(|v| !v.is_null()),
        now_ms,
    })
}

/// `isNum` für Tests.
pub fn finite(v: Option<&Value>) -> Option<f64> {
    fin(v)
}

const OUTLOOK_ZONE: &str = "DE-LU";

/// `priceOutlookSetting(cfg)` (Kopie aus `dvhub-prices/src/price_outlook.rs`).
fn price_outlook_setting(cfg: &Value) -> &'static str {
    match cfg.get("epex").and_then(|e| e.get("priceOutlook")) {
        Some(Value::Bool(true)) => "on",
        Some(Value::Bool(false)) => "off",
        v => {
            let t = match v {
                None | Some(Value::Null) => String::new(),
                other => to_js_string(other),
            };
            match t.trim().to_lowercase().as_str() {
                "on" => "on",
                "off" => "off",
                _ => "auto",
            }
        }
    }
}

/// `outlookDisabledReason(cfg)` (price-outlook.js; Kopie aus `dvhub-prices`): `prices_off`, `switched_off`, `source_public`,
/// `zone` oder `None`.
pub fn outlook_disabled_reason(cfg: &Value) -> Option<&'static str> {
    let epex = cfg.get("epex").filter(|e| crate::jsv::truthy(Some(e)));
    let at = |k: &str| epex.and_then(|e| e.get(k));
    if matches!(at("enabled"), Some(Value::Bool(false))) {
        return Some("prices_off");
    }
    let setting = price_outlook_setting(cfg);
    if setting == "off" {
        return Some("switched_off");
    }
    let or = |k: &str, d: &str| if crate::jsv::truthy(at(k)) { to_js_string(at(k)) } else { d.to_string() };
    if setting == "auto" && or("priceSource", "dvhub") == "public" {
        return Some("source_public");
    }
    if or("bzn", OUTLOOK_ZONE) != OUTLOOK_ZONE {
        return Some("zone");
    }
    None
}

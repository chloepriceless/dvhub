//! `services/optimizer/eos-run-hint.js` @84694cce: Hinweis bei langen EOS-Läufen (`/api/eos/plan` `runHint`), dazu
//! `pickGeneticSizing` aus `eos-config-sync.js` (Generationen/Individuen der GENETIC-Fassung).

use crate::eos_horizon_hint::{EOS_SLOW_RUN_HINT_S, eos_remote_active};
use crate::jsv::{at, to_js_string, to_number};
use serde_json::{Map, Value, json};

/// Node `EOS_SLOW_RUN_MIN_RUNS`.
pub const EOS_SLOW_RUN_MIN_RUNS: f64 = 4.0;
/// Node `EOS_SUGGESTED_GENERATIONS`.
pub const EOS_SUGGESTED_GENERATIONS: f64 = 100.0;
/// Node `EOS_DEFAULT_GENERATIONS` (`eos-config-sync.js`).
pub const EOS_DEFAULT_GENERATIONS: f64 = 200.0;

/// Node `pickGeneticSizing(intervalSec, generationsOverride)` → `(generations, individuals)`.
pub fn pick_genetic_sizing(generations_override: Option<&Value>) -> (f64, f64) {
    // `Number(undefined)` = NaN, `Number(null)` = 0 – beides fällt auf die Vorgabe.
    let g = generations_override.map_or(f64::NAN, |v| to_number(Some(v)));
    let generations = if g.is_finite() && g > 0.0 { crate::jsv::round(g).clamp(50.0, 1000.0) } else { EOS_DEFAULT_GENERATIONS };
    (generations, 300.0)
}

/// Node `eosSlowRunHint(run, cfg)`.
pub fn eos_slow_run_hint(run: Option<&Value>, cfg: &Value) -> Value {
    let num = |k: &str| match run.and_then(|r| r.get(k)) {
        None => f64::NAN,
        Some(v) => to_number(Some(v)),
    };
    let avg = num("avgDurationS");
    let n = num("recentRuns");
    if avg.is_nan() || avg < EOS_SLOW_RUN_HINT_S || n.is_nan() || n < EOS_SLOW_RUN_MIN_RUNS {
        return Value::Null;
    }
    if eos_remote_active(Some(cfg)) {
        return Value::Null;
    }
    let mut suggest = Map::new();
    if pick_genetic_sizing(at(Some(cfg), &["optimizer", "eosGeneticGenerations"])).0 > EOS_SUGGESTED_GENERATIONS {
        suggest.insert("generations".into(), json!(EOS_SUGGESTED_GENERATIONS as i64));
    }
    let cap = at(Some(cfg), &["optimizer", "eosControlHorizonMaxHours"]);
    let cap_str = match cap {
        None | Some(Value::Null) => String::new(),
        Some(v) => to_js_string(Some(v)),
    };
    let cap_n = cap.map_or(f64::NAN, |v| to_number(Some(v)));
    let full_price_horizon = (cap_n.is_nan() || cap_n <= 0.0) && cap_str.trim().to_lowercase() != "auto";
    if full_price_horizon {
        suggest.insert("controlHorizon".into(), json!("auto"));
    }
    if suggest.is_empty() {
        return Value::Null;
    }
    let mut parts: Vec<String> = Vec::new();
    if suggest.contains_key("generations") {
        parts.push(format!("{} Generationen", EOS_SUGGESTED_GENERATIONS as i64));
    }
    if suggest.contains_key("controlHorizon") {
        parts.push("Steuerzeitraum „automatisch“".into());
    }
    let min = crate::jsv::round(avg / 60.0);
    let mut why = "— zusammen über ein Jahr gerechnet gleich gut bei etwa einem Viertel der Rechenzeit.";
    if !suggest.contains_key("controlHorizon") {
        why = "— etwa die halbe Rechenzeit, ohne messbaren Verlust.";
    } else if !suggest.contains_key("generations") {
        why = "— spürbar kürzere Läufe, über ein Jahr gerechnet gleich gut.";
    }
    let text = format!(
        "EOS-Läufe dauern im Mittel {} min. Für diese Hardware empfohlen: {} (Einstellungen → EOS-Optimierung) {why} DVhub stellt nichts von selbst um.",
        dvhub_core::http::js_number(min),
        parts.join(" und ")
    );
    json!({"text": text, "avgDurationS": crate::jsv::round(avg), "recentRuns": n, "suggest": suggest})
}

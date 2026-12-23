//! Anmeldung des Autos bei EOS (Vorplanung vor der Ankunft) – Port von Node `services/optimizer/ev-registration.js`
//! @84694cce.
//!
//! `register` entscheidet, ob DVhub das Auto bei EOS anmeldet: angesteckt immer (mit Ladestand), sonst nur mit
//! „Vorplanung“ (Ankunft steht bevor, EOS kennt einen frühesten Ladestart, erwarteter Ladestand bekannt) bzw. ohne
//! „nur angesteckt planen“. OHMRAKEL42 ohne Ladestart: nur sicher angesteckt.

use crate::ev_arrival::resolve_ev_arrival;
use crate::ev_departure::resolve_ev_departure;
use crate::ev_soc::{resolve_ev_plugged, resolve_ev_soc_pct_at};
use crate::jsx::{assign, date_parse, get, is_true, number_undef_marke, obj, truthy_undef_marke};
use crate::sources::EvSources;
use serde_json::{Value, json};

/// Kulanz nach der Ankunftszeit, in der die Vorplanung noch gilt.
pub const PREPLAN_GRACE_MS: f64 = 30.0 * 60_000.0;
pub const PREPLAN_NEEDS_CHARGE_START: &str = "Vorplanung braucht EOS mit Ladestart";
pub const PREPLAN_NO_EXPECTED_SOC: &str = "kein erwarteter Ladestand bei Ankunft";
/// `EOS_FLAVOR.OHMRAKEL42` (Node `eos-capabilities.js`, Besitz `dvhub-optimizer`).
pub const EOS_FLAVOR_OHMRAKEL42: &str = "ohmrakel42";

/// Steckzustand als JSON (`true`/`false`/`null`).
pub fn plugged_json(p: Option<bool>) -> Value {
    p.map_or(Value::Null, Value::Bool)
}

/// Node `computeEvRegistration(ctx, cfg, {chargeStartSupported, plugged, nowMs})`. `plugged`: `None` =
/// `undefined` (dann [`resolve_ev_plugged`]), sonst der übergebene Wert.
pub fn compute_ev_registration(
    ctx: &dyn EvSources,
    cfg: &Value,
    charge_start_supported: bool,
    plugged: Option<Value>,
    now_ms: f64,
) -> Value {
    let opt = get(Some(cfg), "optimizer").filter(|o| truthy_undef_marke(Some(o)));
    let wanted = is_true(get(opt, "eosOptimizeEv"));
    let only_when_plugged = get(opt, "evPlanOnlyWhenPlugged") != Some(&Value::Bool(false));
    let base = obj(vec![
        ("wanted", Value::Bool(wanted)),
        ("register", Value::Bool(false)),
        ("reason", Value::Null),
        ("mode", Value::Null),
        ("onlyWhenPlugged", Value::Bool(only_when_plugged)),
        ("plugged", Value::Null),
        ("socPct", Value::Null),
        ("socSource", Value::Null),
        ("chargeStartAt", Value::Null),
        ("arrivalAt", Value::Null),
        ("departureAt", Value::Null),
        ("expectedSocPct", Value::Null),
        ("expectedSource", Value::Null),
        ("preplanBlocked", Value::Null),
    ]);
    if !wanted {
        return assign(&base, vec![("reason", json!("eosOptimizeEv=false"))]);
    }
    let is_plugged = plugged.unwrap_or_else(|| plugged_json(resolve_ev_plugged(ctx)));
    let soc = resolve_ev_soc_pct_at(ctx, now_ms);
    let departure = resolve_ev_departure(cfg, now_ms);
    let arrival = resolve_ev_arrival(ctx, cfg, &is_plugged, now_ms, Some(&departure));
    let arrival_at = get(Some(&departure), "arrivalAt");
    let arrival_ms = match arrival_at {
        Some(v) if truthy_undef_marke(Some(v)) => date_parse(Some(&Value::String(dvhub_config::js::to_js_string(Some(v))))),
        _ => None,
    };
    let dep_field = |k: &str| get(Some(&departure), k).cloned().unwrap_or(Value::Null);
    let mut out = assign(
        &base,
        vec![
            ("plugged", is_plugged.clone()),
            ("socPct", soc.as_ref().and_then(|s| s.get("pct").cloned()).unwrap_or(Value::Null)),
            ("socSource", soc.as_ref().and_then(|s| s.get("source").cloned()).unwrap_or(Value::Null)),
            ("arrivalAt", dep_field("arrivalAt")),
            ("departureAt", dep_field("departureAt")),
            ("expectedSocPct", arrival.get("pct").cloned().unwrap_or(Value::Null)),
            ("expectedSource", arrival.get("source").cloned().unwrap_or(Value::Null)),
        ],
    );
    let plugged_true = is_plugged == Value::Bool(true);
    let preplan_window =
        truthy_undef_marke(get(Some(&departure), "enabled")) && !plugged_true && arrival_ms.is_some_and(|a| now_ms < a + PREPLAN_GRACE_MS);
    if preplan_window {
        if !charge_start_supported {
            out["preplanBlocked"] = json!(PREPLAN_NEEDS_CHARGE_START);
        } else if arrival.get("pct").is_none_or(Value::is_null) {
            out["preplanBlocked"] = json!(PREPLAN_NO_EXPECTED_SOC);
        } else {
            let a_ms = arrival_ms.unwrap_or(f64::NAN);
            return assign(
                &out,
                vec![
                    ("register", Value::Bool(true)),
                    ("mode", json!("preplan")),
                    ("socPct", arrival["pct"].clone()),
                    ("socSource", arrival.get("source").cloned().unwrap_or(Value::Null)),
                    ("chargeStartAt", if a_ms > now_ms { dep_field("arrivalAt") } else { Value::Null }),
                ],
            );
        }
    }
    if only_when_plugged && !plugged_true {
        let reason =
            if is_plugged == Value::Bool(false) { "nicht angesteckt" } else { "Steckzustand unbekannt (Wallbox/evcc nicht erreichbar)" };
        return assign(&out, vec![("reason", json!(reason))]);
    }
    let flavor = ctx.optimizer_state().get("eos").and_then(|e| e.get("flavor")).cloned();
    if !charge_start_supported && !plugged_true && flavor.as_ref().and_then(Value::as_str) == Some(EOS_FLAVOR_OHMRAKEL42) {
        return assign(&out, vec![("reason", json!(PREPLAN_NEEDS_CHARGE_START)), ("preplanBlocked", json!(PREPLAN_NEEDS_CHARGE_START))]);
    }
    if soc.is_none() {
        return assign(
            &out,
            vec![("reason", json!("keine Quelle meldet den Ladestand des Autos — EOS 0.4 wuerde sonst gar nicht rechnen"))],
        );
    }
    assign(&out, vec![("register", Value::Bool(true)), ("mode", json!(if plugged_true { "plugged" } else { "always" }))])
}

/// Ladestand für EOS (Node `evSocForEos`): in der Vorplanung der erwartete bei Ankunft, sonst der echte.
pub fn ev_soc_for_eos(ctx: &dyn EvSources, now_ms: f64) -> Option<Value> {
    let st = ctx.optimizer_state();
    let reg = st.get("eosEv").filter(|r| truthy_undef_marke(Some(r)));
    if let Some(reg) = reg
        && is_true(reg.get("register"))
        && reg.get("mode").and_then(Value::as_str) == Some("preplan")
        && resolve_ev_plugged(ctx) != Some(true)
    {
        let cfg = ctx.cfg();
        let cfg = if truthy_undef_marke(Some(&cfg)) { cfg } else { json!({}).into() };
        let arrival = resolve_ev_arrival(ctx, &cfg, &Value::Bool(false), now_ms, None);
        if arrival.get("pct").is_some_and(|p| !p.is_null()) {
            let src = dvhub_config::js::to_js_string(arrival.get("source"));
            return Some(obj(vec![("pct", arrival["pct"].clone()), ("source", json!(format!("arrival-{src}")))]));
        }
        let n = number_undef_marke(reg.get("socPct"));
        if n.is_finite() {
            let src = if truthy_undef_marke(reg.get("socSource")) {
                dvhub_config::js::to_js_string(reg.get("socSource"))
            } else {
                "estimate".into()
            };
            return Some(obj(vec![("pct", crate::jsx::jnum(n)), ("source", json!(format!("arrival-{src}")))]));
        }
    }
    resolve_ev_soc_pct_at(ctx, now_ms)
}

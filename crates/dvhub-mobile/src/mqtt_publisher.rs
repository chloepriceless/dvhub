//! MQTT-Ausgabe – `services/mqtt/publisher.js` @84694cce (`createMqttPublisher`) samt `services/optimizer-plan.js`.
//!
//! Alle `mqtt.publishIntervalMs` (Vorgabe 5000) gehen die Live-Werte retained unter `mqtt.topicPrefix` (Vorgabe
//! `dvhub`) an den gemeinsamen Hub (`dvhub-read`, `MqttHubPort`): Netz, Akku, PV, Preis, Optimierer + Plan, System, Energie,
//! Steuer-Spiegel (Abholsenke, [`crate::pickup_mirror`]), E-Auto, schaltbare Geräte. Nur lesend: der Publisher schreibt
//! nie auf eine Anlage. `buildOptimizerPlan` ist eine Kopie (`dvhub-optimizer` hat `optimizer_plan` noch nicht portiert).

use crate::app_services::AppServices;
use crate::pickup_mirror::{hand_out, mirror_messages, resolve_control_origin, suspension};
use dvhub_config::js::{num, stringify, to_js_string, to_number, truthy};
use serde_json::{Map, Value, json};

fn get<'a>(v: &'a Value, p: &[&str]) -> Option<&'a Value> {
    p.iter().try_fold(v, |c, k| c.get(*k))
}

fn nn_or(v: Option<&Value>, d: Value) -> Value {
    match v {
        None | Some(Value::Null) => d,
        Some(x) => x.clone(),
    }
}

fn js_round(x: f64) -> f64 {
    crate::family::js_round(x)
}

use dvhub_types::jsdate::iso_or_null as iso;

// ── optimizer-plan.js ─────────────────────────────────────────────────────────────────────────────────────────

fn is_plan_rule(r: &Value) -> bool {
    truthy(Some(r))
        && r.get("enabled") != Some(&Value::Bool(false))
        && to_number(r.get("slotTs")).is_finite()
        && to_number(r.get("slotEndTs")).is_finite()
        && (r.get("autoManaged") == Some(&Value::Bool(true))
            || matches!(r.get("source").and_then(Value::as_str), Some("forecast_optimizer" | "small_market_automation")))
}

/// `planAction(rule)`.
pub fn plan_action(r: &Value) -> &'static str {
    match r.get("target").and_then(Value::as_str) {
        Some("dcExportMode") => {
            let v = to_number(r.get("value"));
            if v != 0.0 && !v.is_nan() { "export_surplus" } else { "hold" }
        }
        Some("gridSetpointW") => {
            let v = to_number(r.get("value"));
            if !v.is_finite() || v == 0.0 {
                "hold"
            } else if v < 0.0 {
                "export"
            } else {
                "import"
            }
        }
        _ => "set",
    }
}

fn to_slot(r: &Value, rules: &Value) -> Value {
    let id = r.get("id");
    let rule_src = json!(format!("rule:{}", id.map_or_else(|| "undefined".to_string(), |x| to_js_string(Some(x)))));
    let v = to_number(r.get("value"));
    let mut s = Map::new();
    s.insert("start".into(), iso(to_number(r.get("slotTs"))));
    s.insert("end".into(), iso(to_number(r.get("slotEndTs"))));
    s.insert("target".into(), if truthy(r.get("target")) { r["target"].clone() } else { Value::Null });
    s.insert("value".into(), if v.is_finite() { num(v) } else { Value::Null });
    s.insert("action".into(), json!(plan_action(r)));
    s.insert("source".into(), resolve_control_origin(Some(&rule_src), Some(rules)));
    s.insert(
        "rule".into(),
        match id {
            None | Some(Value::Null) => Value::Null,
            x => json!(to_js_string(x)),
        },
    );
    let cr = to_number(r.get("chargeReserveW"));
    if cr > 0.0 {
        s.insert("chargeReserveW".into(), num(js_round(cr)));
    }
    for k in ["targetSocPct", "confidence"] {
        let x = to_number(r.get(k));
        if x.is_finite() {
            s.insert(k.into(), num(x));
        }
    }
    Value::Object(s)
}

/// `mergeRanges(slots, planSource)`.
pub fn merge_ranges(slots: &[Value], plan_source: &Value) -> Vec<Value> {
    struct R {
        v: Map<String, Value>,
        target: Value,
        source: Value,
    }
    let mut out: Vec<R> = Vec::new();
    for s in slots {
        if let Some(p) = out.last_mut() {
            let same = p.v["end"] == s["start"]
                && p.target == s["target"]
                && p.v["value"] == s["value"]
                && p.v["action"] == s["action"]
                && p.source == s["source"]
                && nn_or(p.v.get("chargeReserveW"), Value::Null) == nn_or(s.get("chargeReserveW"), Value::Null);
            if same {
                p.v.insert("end".into(), s["end"].clone());
                let n = p.v["slots"].as_i64().unwrap_or(0) + 1;
                p.v.insert("slots".into(), json!(n));
                continue;
            }
        }
        let mut v = Map::new();
        for k in ["start", "end", "action", "value"] {
            v.insert(k.into(), s[k].clone());
        }
        v.insert("slots".into(), json!(1));
        if let Some(c) = s.get("chargeReserveW").filter(|c| !c.is_null()) {
            v.insert("chargeReserveW".into(), c.clone());
        }
        if truthy(s.get("source")) && s["source"] != *plan_source {
            v.insert("source".into(), s["source"].clone());
        }
        out.push(R { v, target: s["target"].clone(), source: s["source"].clone() });
    }
    out.into_iter().map(|r| Value::Object(r.v)).collect()
}

/// `buildOptimizerPlan(state, nowMs)` → `(plan, ranges, current, next)`.
pub fn build_optimizer_plan(state: &Value, now: f64) -> (Value, Vec<Value>, Value, Value) {
    let rules = get(state, &["schedule", "rules"]).filter(|r| r.is_array()).cloned().unwrap_or(json!([]));
    let opt = state.get("optimizer").filter(|o| truthy(Some(o))).cloned().unwrap_or(json!({}));
    let arr = rules.as_array().cloned().unwrap_or_default();
    let mut sel: Vec<&Value> = arr.iter().filter(|r| is_plan_rule(r) && to_number(r.get("slotEndTs")) > now).collect();
    sel.sort_by(|a, b| to_number(a.get("slotTs")).partial_cmp(&to_number(b.get("slotTs"))).unwrap_or(std::cmp::Ordering::Equal));
    let slots: Vec<Value> = sel.iter().map(|r| to_slot(r, &rules)).collect();
    let slot_minutes = if slots.is_empty() {
        Value::Null
    } else {
        let f = arr.iter().find(|r| is_plan_rule(r));
        let d = f.map_or(f64::NAN, |r| to_number(r.get("slotEndTs")) - to_number(r.get("slotTs")));
        if d.is_finite() && d > 0.0 { num(js_round(d / 60000.0)) } else { Value::Null }
    };
    let psrc = if truthy(opt.get("source")) { opt["source"].clone() } else { Value::Null };
    let ranges = merge_ranges(&slots, &psrc);
    let ms = |s: &Value, k: &str| s.get(k).and_then(Value::as_str).and_then(crate::jsdate::parse).map_or(f64::NAN, |t| t as f64);
    let current = slots.iter().find(|s| ms(s, "start") <= now && ms(s, "end") > now).cloned().unwrap_or(Value::Null);
    let next = match slots.iter().find(|s| ms(s, "start") > now) {
        Some(u) => {
            let mut m = u.as_object().cloned().unwrap_or_default();
            m.insert("startsInMin".into(), num(js_round((ms(u, "start") - now) / 60000.0)));
            Value::Object(m)
        }
        None => Value::Null,
    };
    let plan = json!({
        "source": psrc, "generatedAt": if truthy(opt.get("lastRunAt")) { opt["lastRunAt"].clone() } else { Value::Null },
        "slotMinutes": slot_minutes,
        "validFrom": slots.first().map_or(Value::Null, |s| s["start"].clone()),
        "validUntil": slots.last().map_or(Value::Null, |s| s["end"].clone()),
        "slotCount": slots.len(), "rangeCount": ranges.len(), "slots": slots,
        "devices": opt.get("devicePlan").filter(|d| d.is_array()).cloned().unwrap_or(json!([])),
    });
    (plan, ranges, current, next)
}

// ── publishOnce ───────────────────────────────────────────────────────────────────────────────────────────────

/// Was `publishOnce` außer Zustand und Konfig braucht.
pub struct Extras {
    /// `pickup.handOut(now)`; `None` = aus [`suspension`] bilden.
    pub pickup: Option<Value>,
    pub halted: bool,
    pub read_only: bool,
    pub uptime_sec: f64,
}

/// Topic-Präfix (`mqtt.topicPrefix || 'dvhub'`).
pub fn prefix(cfg: &Value) -> String {
    let p = get(cfg, &["mqtt", "topicPrefix"]);
    if truthy(p) { to_js_string(p) } else { "dvhub".into() }
}

/// Alle Nachrichten eines `publishOnce` in Node-Reihenfolge: `(topic, nutzlast)`.
pub fn publish_once_messages(state: &Value, cfg: &Value, now: i64, svc: &dyn AppServices, ex: &Extras) -> Vec<(String, String)> {
    let pre = prefix(cfg);
    let mut out: Vec<(String, String)> = Vec::new();
    let mut publ = |suffix: &str, v: Value| {
        let payload = match &v {
            Value::String(s) => s.clone(),
            other => stringify(Some(other)),
        };
        out.push((format!("{pre}/{suffix}"), payload));
    };
    let sv = |p: &[&str], d: Value| nn_or(get(state, p), d);
    publ("energy/grid_power_w", sv(&["meter", "grid_total_w"], json!(0)));
    publ("energy/grid_l1_w", sv(&["meter", "grid_l1_w"], json!(0)));
    publ("energy/grid_l2_w", sv(&["meter", "grid_l2_w"], json!(0)));
    publ("energy/grid_l3_w", sv(&["meter", "grid_l3_w"], json!(0)));
    publ("battery/soc_pct", sv(&["victron", "soc"], Value::Null));
    publ("battery/power_w", sv(&["victron", "batteryPowerW"], Value::Null));
    publ("battery/min_soc_pct", sv(&["victron", "minSocPct"], Value::Null));
    publ("solar/pv_total_w", sv(&["victron", "pvTotalW"], Value::Null));
    publ("solar/pv_dc_w", sv(&["victron", "pvPowerW"], Value::Null));
    let price = get(state, &["epex", "data"])
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|s| to_number(s.get("startTs")) <= now as f64 && to_number(s.get("endTs")) > now as f64))
        .map_or(Value::Null, |s| nn_or(s.get("price"), Value::Null));
    publ("price/epex_current_ct_kwh", price);

    let opt = state.get("optimizer").filter(|o| truthy(Some(o))).cloned().unwrap_or(json!({}));
    let sma = get(state, &["schedule", "smallMarketAutomation"]).filter(|o| truthy(Some(o))).cloned().unwrap_or(json!({}));
    let lo = sma.get("lastOutcome");
    let sma_active = truthy(lo) && lo != Some(&json!("idle")) && lo != Some(&json!("disabled"));
    let cfg_src = get(cfg, &["optimizer", "primarySource"]).and_then(Value::as_str);
    let configured = match cfg_src {
        Some(s @ ("eos" | "internal")) => s,
        Some("best") => "auto",
        _ => "internal",
    };
    let (mut src, mut status) = ("none".to_string(), "disabled");
    let osrc = opt.get("source").and_then(Value::as_str);
    if matches!(osrc, Some("eos" | "internal")) {
        src = osrc.unwrap_or_default().into();
        status = if truthy(opt.get("error")) {
            "error"
        } else if truthy(opt.get("enabled")) {
            "active"
        } else {
            "disabled"
        };
    } else if osrc == Some("gated_no_license") {
        src = "gated".into();
    } else if truthy(opt.get("enabled")) {
        src = configured.into();
        status = if truthy(opt.get("error")) { "error" } else { "starting" };
    } else if sma_active {
        src = "market_automation".into();
        status = "active";
    }
    publ("optimizer/status", json!(status));
    publ("optimizer/source", json!(src));
    let last = if truthy(opt.get("lastRunAt")) {
        opt["lastRunAt"].clone()
    } else if truthy(sma.get("lastRunDate")) {
        sma["lastRunDate"].clone()
    } else {
        Value::Null
    };
    publ("optimizer/last_run_at", last);
    let rc = to_number(opt.get("rulesCount"));
    publ("optimizer/rules_count", if rc.is_finite() { num(rc) } else { Value::Null });
    publ("optimizer/error", if truthy(opt.get("error")) { json!(to_js_string(opt.get("error"))) } else { Value::Null });

    let (mut plan, ranges, current, next) = build_optimizer_plan(state, now as f64);
    if !truthy(plan.get("source")) {
        plan["source"] = json!(src);
    }
    publ("optimizer/plan", plan.clone());
    publ(
        "optimizer/plan/ranges",
        json!({
            "source": plan["source"], "generatedAt": plan["generatedAt"], "slotMinutes": plan["slotMinutes"], "validFrom": plan["validFrom"],
            "validUntil": plan["validUntil"], "rangeCount": ranges.len(), "ranges": ranges,
        }),
    );
    publ("optimizer/plan/slot_count", plan["slotCount"].clone());
    publ("optimizer/plan/current", current);
    let next_start = next.get("start").cloned().unwrap_or(Value::Null);
    publ("optimizer/plan/next", next);
    publ("optimizer/plan/next_start", next_start);

    publ("system/uptime_sec", num(js_round(ex.uptime_sec)));
    publ("system/meter_ok", sv(&["meter", "ok"], json!(false)));
    publ("system/victron_updated_at", sv(&["victron", "updatedAt"], json!(0)));
    publ("energy/import_wh", sv(&["energy", "importWh"], json!(0)));
    publ("energy/export_wh", sv(&["energy", "exportWh"], json!(0)));
    publ("energy/cost_eur", sv(&["energy", "costEur"], json!(0)));
    publ("energy/revenue_eur", sv(&["energy", "revenueEur"], json!(0)));

    let h = match &ex.pickup {
        Some(h) => h.clone(),
        None => {
            let s = suspension(ex.halted, ex.read_only, cfg);
            let g = suspension(ex.halted, ex.read_only, &json!({}));
            hand_out(state, s, g, now as f64)
        }
    };
    for (suffix, v) in mirror_messages(&h) {
        publ(&suffix, v);
    }

    let oc = cfg.get("optimizer").filter(|o| truthy(Some(o))).cloned().unwrap_or(json!({}));
    publ("ev/optimize", json!(oc.get("eosOptimizeEv") == Some(&Value::Bool(true))));
    publ("ev/only_when_plugged", json!(oc.get("evPlanOnlyWhenPlugged") != Some(&Value::Bool(false))));
    let mode_pct = !truthy(oc.get("evTargetMode")) || oc.get("evTargetMode") == Some(&json!("percent"));
    let tv = oc.get("evTargetValue").filter(|v| !v.is_null());
    publ("ev/target_soc_pct", if mode_pct && tv.is_some() { num(to_number(tv)) } else { Value::Null });
    let ev_mode = if let Some(m) = svc.main_wallbox() {
        if truthy(Some(&m.mode)) { m.mode } else { Value::Null }
    } else {
        let st = svc.evcc_status().unwrap_or(json!({}));
        let lps = st.get("loadpoints").and_then(Value::as_array).cloned().unwrap_or_default();
        let a = to_number(oc.get("evEvccLoadpoint"));
        let b = to_number(get(cfg, &["evcc", "dashboardLoadpoint"]));
        let lp_id = [a, b].into_iter().find(|x| *x != 0.0 && !x.is_nan()).unwrap_or(1.0);
        let lp = lps.iter().find(|l| to_number(l.get("id")) == lp_id).or(lps.first());
        lp.and_then(|l| l.get("mode")).filter(|m| truthy(Some(m))).cloned().unwrap_or(Value::Null)
    };
    publ("ev/mode", ev_mode);
    publ("ev/stop", json!(svc.ev_override().is_some_and(|o| o.get("kind") == Some(&json!("stop")))));
    for d in svc.devices().unwrap_or_default() {
        if let Some(Value::Bool(on)) = d.get("output") {
            publ(&format!("device/{}/state", to_js_string(d.get("id"))), json!(if *on { "ON" } else { "OFF" }));
        }
    }
    out
}

/// Zustand in Node-Form für den Publisher: alle Scheiben inkl. der internen (`optimizer`).
pub fn node_state(ctx: &dvhub_core::Ctx) -> Value {
    let mut m = ctx.state.status_map();
    m.insert("optimizer".into(), (*ctx.state.get(dvhub_core::Slice::Optimizer)).clone());
    // Node `state.energy` (Tageszähler aus `polling.js`, Start 0): in Rust die Scheibe `costs` (`EnergyCosts`).
    let costs = ctx.state.get(dvhub_core::Slice::Costs);
    let n = |k: &str| match costs.get(k) {
        Some(v) if v.is_number() => v.clone(),
        _ => json!(0),
    };
    m.insert(
        "energy".into(),
        json!({ "importWh": n("importWh"), "exportWh": n("exportWh"), "costEur": n("costEur"), "revenueEur": n("revenueEur") }),
    );
    Value::Object(m)
}

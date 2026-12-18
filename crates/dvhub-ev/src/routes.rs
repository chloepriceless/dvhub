//! HTTP-Routen `/api/ev*` – Port von Node `routes-api.js` @84694cce (6336–6545) und
//! `services/control-commands.js#applyEvConfigPatch`.
//!
//! | Route | Node | Pro |
//! |---|---|---|
//! | `GET /api/ev` | Kachel: Abfahrt, Ziele, Fahrzeug, Ankunft, EOS-Plan bis zur Abfahrt, Brücke | – (LAN-Gruppe `status`) |
//! | `POST /api/ev` | `applyEvConfigPatch` (nur `eosOptimizeEv`, `evPlanOnlyWhenPlugged`, Abfahrtsfelder) | `eos` |
//! | `POST /api/ev/preview` | `previewEvDeparture` (speichert nichts) | – |
//! | `POST`/`DELETE /api/ev/override` | „Sofort laden“/„Laden stoppen“ an der Brücke; Beenden geht ohne Pro | `eos` nur POST |

use crate::eos_evcc_bridge::effective_ev_max_charge_w;
use crate::ev_arrival::resolve_ev_arrival;
use crate::ev_departure::{
    describe_ev_once, effective_legacy_weekly_plan, effective_weekly_plan, parse_ev_departure_patch, preview_ev_departure,
    resolve_ev_departure, summarize_ev_plan, target_soc_pct, weekly_migration_notice,
};
use crate::ev_registration::plugged_json;
use crate::ev_soc::{resolve_ev_plugged, resolve_ev_soc_pct_at};
use crate::jsx::{date_parse, get, is_true, jnum, number_undef_marke, obj, truthy_undef_marke};
use crate::service::{CtxSources, EvRuntime, runtime_for};
use crate::sources::EvSources;
use dvhub_core::http::{AuthClass, PathMatch, Request, RouteDef, actor_context, actor_from_json, handler, json};
use dvhub_core::state::Slice;
use dvhub_core::{Actor, Ctx, Severity};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Höchstgröße eines Bodys (Node `MAX_BODY_BYTES`, 256 KB).
const MAX_BODY_BYTES: usize = 256 * 1024;

/// Node `parseBody`: leer → `{}`, kein JSON/zu groß → Fehler.
async fn parse_body(req: Request) -> Result<Value, ()> {
    let (_p, body) = req.into_parts();
    let bytes = http_body_util::Limited::new(body, MAX_BODY_BYTES).collect().await.map_err(|_| ())?.to_bytes();
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    let v = dvhub_config::load::parse_json_text(&String::from_utf8_lossy(&bytes)).map_err(|_| ())?;
    dvhub_core::support_audit::record_body_keys(&v);
    Ok(v)
}

fn bad(error: &str) -> axum::response::Response {
    json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": error}))
}

fn actor_of(v: &Value) -> Actor {
    actor_from_json(v).unwrap_or_default()
}

fn now_ms(ctx: &Ctx) -> f64 {
    ctx.clock.now_ms() as f64
}

/// `x ?? null` eines Felds.
fn or_null(v: Option<&Value>) -> Value {
    v.filter(|x| !x.is_null()).cloned().unwrap_or(Value::Null)
}

/// `x ?? d`.
fn or_default(v: Option<&Value>, d: Value) -> Value {
    v.filter(|x| !x.is_null()).cloned().unwrap_or(d)
}

/// `Number(x) || d`.
fn num_or(v: Option<&Value>, d: f64) -> f64 {
    let n = number_undef_marke(v);
    if n.is_nan() || n == 0.0 { d } else { n }
}

/// Node `evPlanStatusFields(opt, state)` (Felder in Einfügereihenfolge).
pub fn ev_plan_status_fields(opt: &Value, optimizer_state: &Value) -> Vec<(&'static str, Value)> {
    let o = Some(opt);
    vec![
        ("onceMinSocPct", or_null(get(o, "evDepartureOnceMinSocPct"))),
        ("onceTripSocPct", or_null(get(o, "evDepartureOnceTripSocPct"))),
        ("maxSocPct", get(o, "evMaxSocPct").cloned().unwrap_or_else(|| jnum(80.0))),
        ("valueMarginCt", or_default(get(o, "evValueMarginCt"), jnum(1.0))),
        (
            "defaultMinSocPct",
            target_soc_pct(&json!({
                "mode": get(o, "evTargetMode").filter(|m| truthy_undef_marke(Some(m))).cloned().unwrap_or_else(|| json!("percent")),
                "value": or_default(get(o, "evTargetValue"), jnum(80.0)),
                "capacityWh": jnum(num_or(get(o, "evCapacityWh"), 50_000.0)),
                "consumptionKwhPer100km": or_default(get(o, "evConsumptionKwhPer100km"), jnum(18.0)),
            })),
        ),
        ("valueSupported", Value::Bool(is_true(optimizer_state.get("eos").and_then(|e| e.get("evSocValue"))))),
        ("targets", optimizer_state.get("evTargets").filter(|t| truthy_undef_marke(Some(t))).cloned().unwrap_or(Value::Null)),
    ]
}

fn lp_of(lps: &[Value], id: f64) -> Option<Value> {
    lps.iter().find(|l| number_undef_marke(l.get("id")) == id).or_else(|| lps.first()).cloned()
}

/// Fahrzeug-Zustand der Kachel (Node-Block `vehicle: { … }` ohne Ladestand/Anmeldung).
fn vehicle_state(src: &dyn EvSources, lp: Option<&Value>, plugged: Option<bool>) -> Map<String, Value> {
    let mut m = Map::new();
    let mut put = |k: &str, v: Option<&Value>| {
        if let Some(v) = v {
            m.insert(k.into(), v.clone());
        }
    };
    if let Some(w) = src.main_wallbox_state().filter(|w| truthy_undef_marke(Some(w)))
        && w.get("type").and_then(Value::as_str) != Some("evcc")
    {
        put("connected", w.get("connected"));
        put("charging", w.get("charging"));
        put("chargePowerW", w.get("powerW"));
        put("source", w.get("type"));
        return m;
    }
    if let Some(d) = src.charger_fresh().filter(|d| truthy_undef_marke(Some(d))) {
        put("connected", d.get("connected"));
        put("charging", d.get("charging"));
        put("chargePowerW", d.get("powerW"));
        put("source", d.get("type"));
        return m;
    }
    if let Some(lp) = lp {
        let p = number_undef_marke(lp.get("chargePowerW"));
        m.insert("connected".into(), Value::Bool(is_true(lp.get("connected"))));
        m.insert("charging".into(), Value::Bool(is_true(lp.get("charging"))));
        m.insert("chargePowerW".into(), if p.is_finite() { jnum(crate::jsx::round(p)) } else { Value::Null });
        m.insert("source".into(), json!("evcc"));
        return m;
    }
    let via = match plugged {
        None => Value::Null,
        Some(_) => {
            if src.vehicle_mqtt_state().and_then(|s| s.get("plugged").cloned()).is_some_and(|p| p.is_boolean()) {
                json!("mqtt")
            } else {
                ["http", "homeassistant"]
                    .into_iter()
                    .find(|k| src.vehicle_pull_state(k).and_then(|s| s.get("plugged").cloned()).is_some_and(|p| p.is_boolean()))
                    .map_or(Value::Null, |k| json!(k))
            }
        }
    };
    m.insert("connected".into(), plugged_json(plugged));
    m.insert("charging".into(), Value::Null);
    m.insert("chargePowerW".into(), Value::Null);
    m.insert("source".into(), via);
    m
}

/// `GET /api/ev`.
pub async fn get_ev(ctx: &Ctx, rt: &Arc<EvRuntime>) -> Value {
    let src = CtxSources { ctx: ctx.clone(), rt: Arc::clone(rt) };
    let loaded = ctx.config.current();
    let raw = loaded.raw_config.clone();
    let cfg = loaded.effective_config.clone();
    drop(loaded);
    let empty = json!({});
    let opt = get(Some(&raw), "optimizer").filter(|o| truthy_undef_marke(Some(o))).unwrap_or(&empty).clone();
    let now = now_ms(ctx);
    let resolved = resolve_ev_departure(&cfg, now);
    let evcc_status = src.evcc_status().filter(|s| truthy_undef_marke(Some(s))).unwrap_or_else(|| json!({}));
    let lps: Vec<Value> = evcc_status.get("loadpoints").and_then(Value::as_array).cloned().unwrap_or_default();
    let lp_id = num_or(opt.get("evEvccLoadpoint"), num_or(get(get(Some(&raw), "evcc"), "dashboardLoadpoint"), 1.0));
    let lp = lp_of(&lps, lp_id);
    let st = (*ctx.state.get(Slice::Optimizer)).clone();
    let reg = st.get("eosEv").filter(|r| truthy_undef_marke(Some(r))).cloned();
    let ev_soc = resolve_ev_soc_pct_at(&src, now);
    let plugged = resolve_ev_plugged(&src);
    let arrival = resolve_ev_arrival(&src, &cfg, &plugged_json(plugged), now, Some(&resolved));

    let (plan, plan_error) = ev_plan_summary(ctx, &opt, &resolved, &cfg, now).await;
    let bridge = rt.bridge().map(|b| b.status());
    let b = |k: &str| bridge.as_ref().and_then(|s| s.get(k)).filter(|v| truthy_undef_marke(Some(v))).cloned().unwrap_or(Value::Null);
    let bt = |k: &str| bridge.as_ref().and_then(|s| s.get(k)) == Some(&Value::Bool(true));

    let departure = departure_view(&opt, &st, &cfg, now, &resolved);

    let direct = src.main_wallbox_is_direct();
    let title = [
        if direct { Some(src.main_wallbox_label()) } else { None },
        lp.as_ref().and_then(|l| l.get("vehicleTitle").cloned()),
        lp.as_ref().and_then(|l| l.get("title").cloned()),
    ]
    .into_iter()
    .flatten()
    .find(|t| truthy_undef_marke(Some(t)))
    .unwrap_or(Value::Null);
    let mut vehicle = Map::new();
    vehicle.insert("title".into(), title);
    vehicle.extend(vehicle_state(&src, lp.as_ref(), plugged));
    vehicle.insert("socPct".into(), ev_soc.as_ref().map_or(Value::Null, |s| or_null(s.get("pct"))));
    vehicle.insert("socSource".into(), ev_soc.as_ref().map_or(Value::Null, |s| or_null(s.get("source"))));
    let range = lp.as_ref().map_or(f64::NAN, |l| number_undef_marke(l.get("vehicleRangeKm")));
    vehicle.insert("rangeKm".into(), if !direct && range.is_finite() { jnum(crate::jsx::round(range)) } else { Value::Null });
    let r = |k: &str| reg.as_ref().and_then(|r| r.get(k));
    vehicle.insert("registered".into(), reg.as_ref().map_or(Value::Null, |r| Value::Bool(is_true(r.get("register")))));
    vehicle.insert("registrationReason".into(), r("reason").filter(|v| truthy_undef_marke(Some(v))).cloned().unwrap_or(Value::Null));
    vehicle.insert("registrationMode".into(), or_null(r("mode")));
    vehicle.insert("chargeStartAt".into(), or_null(r("chargeStartAt")));
    vehicle.insert("preplanBlocked".into(), or_null(r("preplanBlocked")));
    vehicle.insert("plugged".into(), plugged_json(plugged));

    let cars = extra_cars_status(ctx, rt, &cfg, &st, &lps, now).await;
    let a = |k: &str| arrival.get(k).cloned().unwrap_or(Value::Null);
    let mut out = obj(vec![
        ("ok", Value::Bool(true)),
        ("optimizeEv", Value::Bool(is_true(opt.get("eosOptimizeEv")))),
        ("onlyWhenPlugged", Value::Bool(opt.get("evPlanOnlyWhenPlugged") != Some(&Value::Bool(false)))),
        ("evccControl", Value::Bool(is_true(opt.get("evEvccControl")))),
        ("capacityWh", jnum(num_or(opt.get("evCapacityWh"), 50_000.0))),
        ("maxChargeW", jnum(num_or(opt.get("evMaxChargeW"), 5000.0))),
        ("departure", Value::Object(departure)),
        ("vehicle", Value::Object(vehicle)),
        (
            "arrival",
            obj(vec![
                ("at", a("arrivalAt")),
                ("expectedSocPct", a("pct")),
                ("source", a("source")),
                ("basePct", a("basePct")),
                ("baseSource", a("baseSource")),
                ("baseAt", a("baseAt")),
                ("legs", a("legs")),
                ("deductPct", a("deductPct")),
                ("tripPct", a("tripPct")),
            ]),
        ),
        ("plan", plan),
        ("planError", plan_error),
        ("targets", st.get("evTargets").filter(|t| truthy_undef_marke(Some(t))).cloned().unwrap_or(Value::Null)),
        ("maxStop", b("maxStop")),
        ("override", b("override")),
        ("overrideLimits", b("overrideLimits")),
        ("chargerConfigured", Value::Bool(bt("chargerConfigured"))),
        ("chargerBlocked", Value::Bool(bt("chargerBlocked"))),
        ("lastCommand", b("lastSent")),
        ("lastCommandError", b("lastError")),
    ]);
    // Weitere Autos (`optimizer.evCars`); ohne sie fehlt der Schlüssel, die Antwort bleibt wie in Node.
    if let Some(cars) = cars {
        out["cars"] = cars;
        // Höchstleistung des ersten Autos, wie die Brücke sie rechnet (Ladeleistung je Auto im EOS-Fahrplan, dvhub#34).
        let w = effective_ev_max_charge_w(&cfg);
        out["maxChargeWEffective"] = if w.is_finite() { jnum(w) } else { Value::Null };
    }
    out
}

/// Plan des Fahrzeugs aus der aktuellen EOS-Lösung (nur bei `eosOptimizeEv`): `(plan, planError)`.
async fn ev_plan_summary(ctx: &Ctx, opt: &Value, resolved: &Value, cfg: &Value, now: f64) -> (Value, Value) {
    let mut plan = Value::Null;
    let mut plan_error = Value::Null;
    // Node `if (opt.eosOptimizeEv && ctx.eosMonitor)` – der Monitor ist in Node immer da. Ohne `dvhub-optimizer`-Sicht
    // (`NoEosSolutionView`: keine Lösung, `isUp` falsch) gilt dasselbe wie ein Monitor ohne Antwort.
    if is_true(opt.get("eosOptimizeEv")) {
        let sol = ctx.ports.eos_solution.get();
        let dep_ms = date_parse(resolved.get("departureAt").filter(|v| truthy_undef_marke(Some(v))).or(Some(&json!(""))));
        let to_ms = (now + 48.0 * 3_600_000.0).min((now + 24.0 * 3_600_000.0).max(dep_ms.map_or(0.0, |d| d + 3_600_000.0)));
        let out = sol.latest_solution().await;
        let reason = if sol.is_up() { "noch kein EOS-Plan" } else { "EOS antwortet nicht" };
        match out.as_ref().and_then(|o| o.get("rows")).filter(|r| r.is_array()) {
            Some(rows) => {
                let o = out.as_ref().unwrap_or(&Value::Null);
                let opts = json!({
                    "maxChargeW": jnum(effective_ev_max_charge_w(cfg)),
                    "slotMinutes": jnum(num_or(o.get("slotMinutes"), 15.0)),
                    "nowMs": jnum(now),
                    "departureAt": or_null(resolved.get("departureAt")),
                    "targetSocPct": or_null(resolved.get("targetSocPct")),
                    "horizonMs": jnum(to_ms - now),
                });
                let mut p = Map::new();
                p.insert(
                    "generatedAt".into(),
                    o.get("generatedAt").filter(|g| truthy_undef_marke(Some(g))).cloned().unwrap_or(Value::Null),
                );
                if let Value::Object(s) = summarize_ev_plan(rows, &opts, now) {
                    p.extend(s);
                }
                plan = Value::Object(p);
            }
            None => plan_error = json!(reason),
        }
    }
    (plan, plan_error)
}

/// Abfahrts-Block von `GET /api/ev`: Einstellungen, Plan-Stand, Auflösung und was die EOS-Version unterstützt.
fn departure_view(opt: &Value, st: &Value, cfg: &Value, now: f64, resolved: &Value) -> Map<String, Value> {
    let mut departure = Map::new();
    let o = Some(opt);
    departure.insert("enabled".into(), Value::Bool(is_true(get(o, "evDepartureEnabled"))));
    departure.insert(
        "time".into(),
        get(o, "evDepartureTime").filter(|t| truthy_undef_marke(Some(t))).cloned().unwrap_or_else(|| json!("07:00")),
    );
    departure.insert("days".into(), get(o, "evDepartureDays").filter(|d| d.is_array()).cloned().unwrap_or_else(|| json!([1, 2, 3, 4, 5])));
    departure
        .insert("once".into(), get(o, "evDepartureOnce").filter(|t| truthy_undef_marke(Some(t))).cloned().unwrap_or_else(|| json!("")));
    departure.insert("weeklyDepartures".into(), effective_weekly_plan(opt));
    departure.insert("weeklyPlan".into(), effective_legacy_weekly_plan(opt));
    departure.insert("weeklyMigration".into(), weekly_migration_notice(opt));
    departure.insert(
        "arrivalOnce".into(),
        get(o, "evArrivalOnce").filter(|t| truthy_undef_marke(Some(t))).cloned().unwrap_or_else(|| json!("")),
    );
    for (k, v) in ev_plan_status_fields(opt, st) {
        departure.insert(k.into(), v);
    }
    departure.insert("onceInfo".into(), describe_ev_once(cfg, now));
    departure.insert(
        "commuteKm".into(),
        jnum({
            let n = number_undef_marke(get(o, "evCommuteKm"));
            if n.is_nan() { 0.0 } else { n }
        }),
    );
    departure.insert("consumptionKwhPer100km".into(), or_default(get(o, "evConsumptionKwhPer100km"), jnum(18.0)));
    departure.insert(
        "targetMode".into(),
        get(o, "evTargetMode").filter(|m| truthy_undef_marke(Some(m))).cloned().unwrap_or_else(|| json!("percent")),
    );
    departure.insert("targetValue".into(), or_default(get(o, "evTargetValue"), jnum(80.0)));
    departure.insert("resolved".into(), resolved.clone());
    let eos = st.get("eos").cloned().unwrap_or(Value::Null);
    departure.insert("deadlineSupported".into(), Value::Bool(is_true(eos.get("supported"))));
    departure.insert("chargeStartSupported".into(), Value::Bool(is_true(eos.get("evChargeStart"))));
    departure
}

/// `cars` in `GET /api/ev`: je weiteres Auto Ladepunkt, Fahrzeug, Ladestand, Anmeldung, Ziele, Plan und Brücke.
async fn extra_cars_status(ctx: &Ctx, rt: &Arc<EvRuntime>, cfg: &Value, st: &Value, lps: &[Value], now: f64) -> Option<Value> {
    let defs = crate::cars::extra_cars(cfg);
    if defs.is_empty() {
        return None;
    }
    // Sperre vor dem Status-Aufruf freigeben: die Brücken lesen dabei selbst die Laufzeit.
    let extras = rt.extras.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let bridges = extras.map(|x| x.statuses()).unwrap_or(Value::Null);
    let cfg_lps = CtxSources { ctx: ctx.clone(), rt: Arc::clone(rt) }.car_loadpoints();
    let solution = ctx.ports.eos_solution.get().latest_solution().await;
    let mut out = Vec::new();
    for def in defs {
        let car_cfg = crate::cars::car_cfg(cfg, &def, &cfg_lps);
        // Nur der eigene Ladepunkt: kennt evcc ihn nicht, sind die Fahrzeugwerte unbekannt (nicht die des ersten Autos).
        let lp = lps.iter().find(|l| number_undef_marke(l.get("id")) == def.loadpoint).cloned();
        let own = st.get("eosEvCars").and_then(|c| c.get(&def.id)).cloned().unwrap_or(Value::Null);
        let decision = own.get("decision").cloned().unwrap_or(Value::Null);
        let bridge = bridges.get(&def.id).cloned().unwrap_or(Value::Null);
        let b = |k: &str| bridge.get(k).filter(|v| truthy_undef_marke(Some(v))).cloned().unwrap_or(Value::Null);
        let lpv = |k: &str| lp.as_ref().and_then(|l| l.get(k)).cloned().unwrap_or(Value::Null);
        let max_w = effective_ev_max_charge_w(&car_cfg);
        let title = [lpv("vehicleTitle"), lpv("title")].into_iter().find(|t| truthy_undef_marke(Some(t))).unwrap_or(Value::Null);
        let plan = match solution.as_ref().map(|s| crate::service::map_solution_to_car(s.clone(), &def.id)) {
            Some(sol) if sol.get("rows").is_some_and(Value::is_array) => {
                let opts = json!({"maxChargeW": jnum(max_w), "slotMinutes": jnum(num_or(sol.get("slotMinutes"), 15.0)), "nowMs": jnum(now),
                                  "departureAt": Value::Null, "targetSocPct": Value::Null, "horizonMs": jnum(24.0 * 3_600_000.0)});
                let rows = sol.get("rows").cloned().unwrap_or(Value::Null);
                summarize_ev_plan(&rows, &opts, now)
            }
            _ => Value::Null,
        };
        out.push(json!({
            "id": def.id,
            "loadpoint": jnum(def.loadpoint),
            "title": title,
            "plugged": lp.as_ref().map_or(Value::Null, |l| Value::Bool(is_true(l.get("connected")))),
            "socPct": lpv("vehicleSocPct"),
            "capacityWh": jnum(num_or(car_cfg.pointer("/optimizer/evCapacityWh"), 50_000.0)),
            "maxChargeW": jnum(max_w),
            "registered": decision.get("register").cloned().unwrap_or(Value::Null),
            "registrationReason": or_null(decision.get("reason")),
            "registrationMode": or_null(decision.get("mode")),
            "targets": own.get("targets").cloned().unwrap_or(Value::Null),
            "plan": plan,
            "override": b("override"),
            "chargerConfigured": Value::Bool(bridge.get("chargerConfigured") == Some(&Value::Bool(true))),
            "chargerBlocked": Value::Bool(bridge.get("chargerBlocked") == Some(&Value::Bool(true))),
            "lastCommand": b("lastSent"),
            "lastCommandError": b("lastError"),
        }));
    }
    Some(Value::Array(out))
}

/// Node `applyEvConfigPatch(ctx, {body, actor})` → `(status, payload)` (geteilt mit MQTT `cmd/ev/*`, `dvhub-mobile`).
pub async fn apply_ev_config_patch(ctx: &Ctx, body: &Value, actor: Option<Actor>) -> (StatusCode, Value) {
    // Stand lesen, ändern, speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config.with_edit_lock(apply_ev_config_patch_locked(ctx, body, actor)).await
}

async fn apply_ev_config_patch_locked(ctx: &Ctx, body: &Value, actor: Option<Actor>) -> (StatusCode, Value) {
    let mut patch = Map::new();
    let has = |k: &str| body.get(k).is_some();
    if has("optimizeEv") {
        patch.insert("eosOptimizeEv".into(), Value::Bool(is_true(body.get("optimizeEv"))));
    }
    if has("onlyWhenPlugged") {
        patch.insert("evPlanOnlyWhenPlugged".into(), Value::Bool(is_true(body.get("onlyWhenPlugged"))));
    }
    let raw = ctx.config.current().raw_config.clone();
    if let Some(d) = body.get("departure").filter(|d| !d.is_null()) {
        let opt = get(Some(&raw), "optimizer").filter(|o| truthy_undef_marke(Some(o))).cloned().unwrap_or_else(|| json!({}));
        let dep = parse_ev_departure_patch(d, "departure", &opt, Some(now_ms(ctx)));
        if !is_true(dep.get("ok")) {
            let mut out = Map::new();
            out.insert("ok".into(), Value::Bool(false));
            out.insert("error".into(), dep.get("error").cloned().unwrap_or(Value::Null));
            if let Some(c) = dep.get("code").filter(|c| truthy_undef_marke(Some(c))) {
                out.insert("code".into(), c.clone());
            }
            return (StatusCode::BAD_REQUEST, Value::Object(out));
        }
        if let Some(p) = dep.get("patch").and_then(Value::as_object) {
            for (k, v) in p {
                patch.insert(k.clone(), v.clone());
            }
        }
    }
    if patch.is_empty() {
        return (StatusCode::BAD_REQUEST, json!({"ok": false, "error": "nothing to change"}));
    }
    let mut next = if raw.is_object() { raw } else { json!({}) };
    if !next.get("optimizer").is_some_and(|o| o.is_object()) {
        next["optimizer"] = json!({});
    }
    if let Some(o) = next["optimizer"].as_object_mut() {
        for (k, v) in &patch {
            o.insert(k.clone(), v.clone());
        }
    }
    if let Err(e) = ctx.ports.config_writer.get().save_and_apply(ctx, next).await {
        ctx.events.push("ev_config_save_error", json!({"error": e}), Severity::Info);
        return (StatusCode::INTERNAL_SERVER_ERROR, json!({"ok": false, "error": "save failed"}));
    }
    let patch = Value::Object(patch);
    match actor {
        Some(a) => ctx.events.push_by("ev_config_saved", patch.clone(), Severity::Info, a),
        None => ctx.events.push("ev_config_saved", patch.clone(), Severity::Info),
    }
    if patch.get("eosOptimizeEv").is_some() || patch.get("evPlanOnlyWhenPlugged").is_some() {
        ctx.ports.eos_replan.get().request_replan("ev_config");
    }
    (StatusCode::OK, json!({"ok": true, "patch": patch}))
}

async fn post_ev(req: Request, ctx: Ctx) -> axum::response::Response {
    let actor = actor_of(&actor_context(&req));
    let Ok(body) = parse_body(req).await else { return bad("invalid json") };
    if !(body.is_object() || body.is_array()) {
        return bad("object required");
    }
    let (status, payload) = apply_ev_config_patch(&ctx, &body, Some(actor)).await;
    json(status, &payload)
}

async fn post_preview(req: Request, ctx: Ctx) -> axum::response::Response {
    let Ok(body) = parse_body(req).await else { return bad("invalid json") };
    if !(body.is_object() || body.is_array()) {
        return bad("object required");
    }
    let cfg = ctx.config.current().effective_config.clone();
    let dep = body.get("departure").cloned().unwrap_or(Value::Null);
    let out = preview_ev_departure(&cfg, &dep, now_ms(&ctx), body.get("capacityWh"));
    let status = if is_true(out.get("ok")) { StatusCode::OK } else { StatusCode::BAD_REQUEST };
    json(status, &out)
}

/// Angegebener Ladepunkt eines Auftrags (dvhub#34): fehlt (Node), ungültig oder eine ganze Zahl ab 1.
enum LpSel {
    Absent,
    Invalid,
    At(f64),
}

fn lp_sel(v: Option<f64>) -> LpSel {
    match v {
        Some(l) if l.is_finite() && l.fract() == 0.0 && l >= 1.0 => LpSel::At(l),
        _ => LpSel::Invalid,
    }
}

/// `?loadpoint=<n>`.
fn loadpoint_query(req: &Request) -> LpSel {
    // Dekodiert (`load%70oint=%32`); Schlüssel ohne Wert (`?loadpoint`, `?loadpoint=`) ist eine Angabe, keine fehlende.
    match req.uri().query().and_then(|q| dvhub_core::http::search_get(q, "loadpoint")) {
        None => LpSel::Absent,
        Some(v) => lp_sel(v.trim().parse::<f64>().ok()),
    }
}

/// Feld `loadpoint` im Auftrag (`null` = fehlt).
fn loadpoint_body(body: &Value) -> LpSel {
    match body.get("loadpoint") {
        None | Some(Value::Null) => LpSel::Absent,
        Some(v) => lp_sel(v.as_f64()),
    }
}

/// Wen der Auftrag trifft: `Ok(None)` = erstes Auto (ohne Angabe wie Node, oder dessen Ladepunkt), `Ok(Some)` = das weitere
/// Auto an diesem Ladepunkt. Ein ungültiger oder unbekannter Ladepunkt wird abgelehnt, nie still an das erste Auto gegeben.
fn order_target(
    ctx: &Ctx,
    rt: &Arc<EvRuntime>,
    sel: &LpSel,
) -> Result<Option<crate::eos_evcc_bridge::EosEvccBridge>, axum::response::Response> {
    let l = match sel {
        LpSel::Absent => return Ok(None),
        LpSel::Invalid => return Err(json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "loadpoint_invalid"}))),
        LpSel::At(l) => *l,
    };
    let extras = rt.extras.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    if let Some(b) = extras.and_then(|x| x.active_bridge_at(l)) {
        return Ok(Some(b));
    }
    if l == crate::cars::first_loadpoint(&ctx.config.current().effective_config) {
        return Ok(None);
    }
    Err(json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "loadpoint_unknown"})))
}

async fn override_route(req: Request, ctx: Ctx, delete: bool) -> axum::response::Response {
    let rt = runtime_for(&ctx);
    let Some(bridge) = rt.bridge() else {
        return json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": "eos-evcc bridge not initialised"}));
    };
    let actor = actor_of(&actor_context(&req));
    let query_lp = loadpoint_query(&req);
    if delete {
        let extra = match order_target(&ctx, &rt, &query_lp) {
            Ok(b) => b,
            Err(resp) => return resp,
        };
        let out = match &extra {
            Some(b) => b.clear_override().await,
            None => bridge.clear_override().await,
        };
        let mut details = json!({"ok": is_true(out.get("ok")), "error": out.get("error").filter(|e| truthy_undef_marke(Some(e))).cloned().unwrap_or(Value::Null)});
        if let (Some(_), LpSel::At(l)) = (&extra, &query_lp) {
            details["loadpoint"] = jnum(*l);
        }
        ctx.events.push_by("ev_override_clear", details, Severity::Info, actor);
        return json(StatusCode::OK, &out);
    }
    if let Some(denied) = ctx.license.pro_denied_body("eos") {
        return json(StatusCode::FORBIDDEN, &denied);
    }
    let Ok(body) = parse_body(req).await else { return bad("invalid json") };
    if !(body.is_object() || body.is_array()) {
        return bad("object required");
    }
    let sel = if matches!(query_lp, LpSel::Absent) { loadpoint_body(&body) } else { query_lp };
    let extra = match order_target(&ctx, &rt, &sel) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let until_ms = if body.get("untilMs").is_some_and(|u| !u.is_null()) {
        Some(number_undef_marke(body.get("untilMs")))
    } else if body.get("durationMin").is_some_and(|u| !u.is_null()) {
        let d = number_undef_marke(body.get("durationMin"));
        if !d.is_finite() || d <= 0.0 {
            return bad("durationMin must be > 0");
        }
        Some(now_ms(&ctx) + d * 60_000.0)
    } else {
        None
    };
    let kind = if body.get("kind").and_then(Value::as_str) == Some("stop") { "stop" } else { "charge" };
    let power = body.get("powerW").cloned().unwrap_or(Value::Null);
    let out = match &extra {
        Some(b) => b.set_override(kind, &power, until_ms).await,
        None => bridge.set_override(kind, &power, until_ms).await,
    };
    let ov = out.get("override");
    let mut details = json!({
        "ok": is_true(out.get("ok")) && !truthy_undef_marke(out.get("error")),
        "kind": kind,
        "powerW": or_null(ov.and_then(|o| o.get("powerW"))),
        "until": or_null(ov.and_then(|o| o.get("until"))),
        "error": out.get("error").filter(|e| truthy_undef_marke(Some(e))).cloned().unwrap_or(Value::Null),
    });
    if let (Some(_), LpSel::At(l)) = (&extra, &sel) {
        details["loadpoint"] = jnum(*l);
    }
    ctx.events.push_by("ev_override_set", details, Severity::Info, actor);
    let status = if truthy_undef_marke(out.get("ok")) { StatusCode::OK } else { StatusCode::BAD_REQUEST };
    json(status, &out)
}

/// Die `dvhub-ev`-Routen (Pfad/Methode/Auth wie `schema/routes.json`).
pub fn all() -> Vec<RouteDef> {
    let p = crate::PACKAGE;
    vec![
        RouteDef::new(
            p,
            Method::GET,
            PathMatch::Exact("/api/ev"),
            AuthClass::LanOrToken,
            handler(|_req: Request, ctx: Ctx| async move {
                let rt = runtime_for(&ctx);
                json(StatusCode::OK, &get_ev(&ctx, &rt).await)
            }),
        )
        .lan_group("status"),
        RouteDef::new(p, Method::POST, PathMatch::Exact("/api/ev"), AuthClass::LanOrToken, handler(post_ev)).pro("eos"),
        RouteDef::new(p, Method::POST, PathMatch::Exact("/api/ev/preview"), AuthClass::LanOrToken, handler(post_preview)),
        // Node prüft Pro im Handler: Beenden (DELETE) geht immer, auch ohne Pro, und die 503 ohne Brücke kommt vor
        // der Pro-Prüfung (`override_route`). Schema `pro: null` im Gerüst (`dvhub`).
        RouteDef::new(
            p,
            Method::POST,
            PathMatch::Exact("/api/ev/override"),
            AuthClass::LanOrToken,
            handler(|req: Request, ctx: Ctx| override_route(req, ctx, false)),
        ),
        RouteDef::new(
            p,
            Method::DELETE,
            PathMatch::Exact("/api/ev/override"),
            AuthClass::LanOrToken,
            handler(|req: Request, ctx: Ctx| override_route(req, ctx, true)),
        ),
    ]
}

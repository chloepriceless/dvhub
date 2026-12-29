//! `/healthz`, `/health` und `/api/status` (Node `routes-api.js` `buildApiStatusResponse`, `runtime-state.js`
//! `buildWorkerBackedStatusResponse`, `server.js` `buildCurrentStatusPayload`/`buildRuntimeRouteMeta` @84694cce) –
//! Besitz `dvhub-api`.
//!
//! Die Zustandsscheiben schreiben ihre Pakete (`schema/status-slices.json`); `dvhub-api` berechnet je Anfrage, was Node je
//! Anfrage berechnet: `now`, `timeZone`, `runtime`, `setup`, die Sammelscheibe `systemWarnings` (+ Hinweis der
//! Kennungsprobe) und die Lizenz-Kappung der angezeigten PV (`capVictronPvForDisplay`). Node läuft hier im
//! Ein-Prozess-Betrieb (`mode: in_process`, kein Runtime-Worker) – so läuft auch Rust.

use crate::hooks::services;
use crate::server_utils::{json, uptime_s};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use dvhub_core::state::Slice;
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    crate::server_utils::mark_started();
    vec![
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/healthz"), AuthClass::Public, handler(healthz)),
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/health"), AuthClass::Public, handler(health)),
        RouteDef::new("P15", Method::GET, PathMatch::Exact("/api/status"), AuthClass::LanOrToken, handler(status)).lan_group("status"),
    ]
}

/// Node `{ ok: true, uptimeSec: Math.floor(process.uptime()), store: state.telemetry?.ok ?? null }`.
async fn healthz(_req: Request, ctx: Ctx) -> Response {
    let store = ctx.state.get(Slice::Telemetry).get("ok").cloned().filter(|v| !v.is_null()).unwrap_or(Value::Null);
    json(StatusCode::OK, &json!({ "ok": true, "uptimeSec": uptime_s().floor(), "store": store }))
}

/// Node `/health`: Lebenszeichen + Bereitschaft der Telemetrie (Status immer 200).
pub fn health_payload(ctx: &Ctx) -> Value {
    let cfg = ctx.config.current();
    let configured = cfg.effective_config.get("telemetry").and_then(|t| t.get("enabled")) == Some(&Value::Bool(true));
    let tel = ctx.state.get(Slice::Telemetry);
    let ok = dvhub_config::js::truthy(tel.get("ok"));
    let last_error = tel.get("lastError").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null);
    let migrations_ok = match tel.get("migrations") {
        Some(m) if dvhub_config::js::truthy(Some(m)) => m.get("ok").cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let version = crate::app_version::app_version(&ctx.paths.public_dir)
        .get("versionLabel")
        .filter(|v| dvhub_config::js::truthy(Some(v)))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "ok": true,
        "uptimeSec": uptime_s().round(),
        "version": version,
        "ready": !configured || ok,
        "telemetry": { "configured": configured, "ok": ok, "lastError": last_error, "migrationsOk": migrations_ok }
    })
}

async fn health(_req: Request, ctx: Ctx) -> Response {
    json(StatusCode::OK, &health_payload(&ctx))
}

/// Node `buildRuntimeRouteMeta(now)` im Ein-Prozess-Betrieb (`RUNTIME_FIELDS`).
pub fn runtime_route_meta() -> Value {
    json!({ "ready": true, "busy": false, "queueDepth": 0, "snapshotAgeMs": null, "heartbeatAgeMs": null, "mode": "in_process", "lastError": null })
}

/// Node `capVictronPvForDisplay(victron, capW)` – liegt in `dvhub_core::pv_cap`.
pub use dvhub_core::pv_cap::cap_victron_pv_for_display;

/// Node `METER_FIELDS`.
pub const METER_FIELDS: &[&str] = &[
    "ok",
    "updatedAt",
    "raw",
    "grid_l1_w",
    "grid_l2_w",
    "grid_l3_w",
    "grid_total_w",
    "error",
    "l1Dir",
    "l2Dir",
    "l3Dir",
    "totalDir",
    "semantics",
];
/// Node `VICTRON_FIELDS`.
pub const VICTRON_FIELDS: &[&str] = &[
    "updatedAt",
    "connected",
    "soc",
    "batteryPowerW",
    "pvPowerW",
    "acPvL1W",
    "acPvL2W",
    "acPvL3W",
    "acPv2L1W",
    "acPv2L2W",
    "acPv2L3W",
    "pvAcW",
    "pvTotalW",
    "gridSetpointW",
    "minSocPct",
    "activeSocLimitPct",
    "maxDischargeW",
    "feedExcessDcPv",
    "dontFeedExcessAcPv",
    "gridImportW",
    "gridExportW",
    "selfConsumptionW",
    "batteryChargeW",
    "batteryDischargeW",
    "solarDirectUseW",
    "solarToBatteryW",
    "solarToGridW",
    "gridDirectUseW",
    "gridToBatteryW",
    "batteryDirectUseW",
    "batteryToGridW",
    "secondBatteryChargeW",
    "secondBatteryDischargeW",
    "secondSolarToBatteryW",
    "secondGridToBatteryW",
    "secondBatteryToGridW",
    "secondBatteryDirectUseW",
    "secondBatterySocPct",
    "batteryToSecondBatteryW",
    "secondBatteryToBatteryW",
    "errors",
    "device",
    "alarms",
    "freeze",
    "sourceMismatch",
    "gridVoltage",
    "sungrowSecond",
    "sungrowSystemPvW",
    "sungrowSystemBatteryW",
    "sungrowSystemLoadW",
    "sungrowMasterLoadW",
    "sungrowMasterBatteryW",
    "sungrowMasterPvW",
    "sungrowMasterSocPct",
    "socFloorPct",
    "runningState",
    "runningStateText",
    "emergencyCharge",
    "deviceMaxChargeW",
    "deviceMaxDischargeW",
    "deviceMaxChargeA",
    "deviceMaxDischargeA",
    "identityProbe",
    "mppt",
];
/// Node `SCHEDULE_FIELDS`.
pub const SCHEDULE_FIELDS: &[&str] = &["config", "rules", "active", "lastWrite", "manualOverride", "lastEvalAt", "smallMarketAutomation"];
/// Node `TELEMETRY_FIELDS`.
pub const TELEMETRY_FIELDS: &[&str] = &["enabled", "dbPath", "ok", "lastWriteAt", "lastRollupAt", "lastCleanupAt", "lastError"];
/// Node `HISTORY_IMPORT_FIELDS`.
pub const HISTORY_IMPORT_FIELDS: &[&str] = &[
    "enabled",
    "provider",
    "ready",
    "mode",
    "vrmPortalId",
    "backfillRunning",
    "runningMode",
    "lastStartedAt",
    "lastFinishedAt",
    "lastError",
];

/// Node `pickFields(source, fields)` (JSON kennt keine Funktionen/`undefined`, `sanitizeValue` ist damit Identität).
pub fn pick_fields(source: &Value, fields: &[&str]) -> Value {
    let mut out = Map::new();
    if let Value::Object(m) = source {
        for f in fields {
            if let Some(v) = m.get(*f) {
                out.insert((*f).to_string(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// Node `gridDirection(value, gridPositiveMeans)`.
pub fn grid_direction(value: Option<&Value>, positive_means: Option<&Value>) -> Value {
    let v = dvhub_config::js::to_number(value);
    let v = if v.is_nan() { 0.0 } else { v };
    let positive_feed_in = positive_means.and_then(Value::as_str) != Some("grid_import");
    if v == 0.0 {
        return json!({ "mode": "neutral", "label": "neutral" });
    }
    let exporting = if positive_feed_in { v > 0.0 } else { v < 0.0 };
    if exporting { json!({ "mode": "feed_in", "label": "Einspeisung" }) } else { json!({ "mode": "grid_import", "label": "Netzbezug" }) }
}

/// Node `buildCurrentRuntimeSnapshot().meter` → `buildMeterSnapshot`: Richtungen und Bedeutung je Anfrage.
pub fn meter_snapshot(meter: &Value, cfg: &Value) -> Value {
    let pm = cfg.get("gridPositiveMeans");
    let mut m = match meter {
        Value::Object(o) => o.clone(),
        _ => Map::new(),
    };
    for (k, src) in [("l1Dir", "grid_l1_w"), ("l2Dir", "grid_l2_w"), ("l3Dir", "grid_l3_w"), ("totalDir", "grid_total_w")] {
        let d = grid_direction(meter.get(src), pm);
        m.insert(k.into(), d);
    }
    let mut sem = Map::new();
    if let Some(p) = pm {
        sem.insert("positiveMeans".into(), p.clone());
    }
    m.insert("semantics".into(), Value::Object(sem));
    pick_fields(&Value::Object(m), METER_FIELDS)
}

/// Node `buildVictronSnapshot(victron)`: Felder filtern, `connected` aus der Frische von `fieldUpdatedAt.soc` (90 s).
pub fn victron_snapshot(victron: &Value, now_ms: i64) -> Value {
    let mut s = pick_fields(victron, VICTRON_FIELDS);
    let soc_ok_at = dvhub_config::js::to_number(victron.get("fieldUpdatedAt").and_then(|f| f.get("soc")));
    if soc_ok_at.is_finite()
        && let Value::Object(m) = &mut s
    {
        m.insert("connected".into(), Value::Bool((now_ms as f64 - soc_ok_at) <= 90_000.0));
    }
    s
}

/// Node `GRID_VOLTAGE_MAX_AGE_MS` (`services/grid-voltage.js`): Netzspannung ist 2 Minuten frisch.
const GRID_VOLTAGE_MAX_AGE_MS: f64 = 120_000.0;

/// Node `freshGridVoltage(gv, now)` (`services/grid-voltage.js:104–116`, Wanduhr wie das Rust-Gegenstück
/// `dvhub_ops::ortsnetz::fresh_grid_voltage` – ohne Poller-Marke, die gilt nur dort, wo sie gesetzt wird):
/// kein Objekt oder keine Zahl in l1/l2/l3 → `{ok:false, reason:"voltage_unavailable"}` (+ `error`-String, falls
/// `gv.error` truthy); `updatedAt` keine Zahl oder älter als 120 s (`now - updatedAt > maxAgeMs`) →
/// `{ok:false, reason:"voltage_stale"}`; sonst Kopie mit `{ok:true, l1, l2, l3, frequencyHz: gv.frequencyHz ?? null,
/// updatedAt: <Zahl>, source}` plus `phaseAt` (Kopie, nur wenn Objekt). Rückgabeformat wie
/// `dvhub_ops::ortsnetz::fresh_grid_voltage`, aber als Wert statt `Result`.
pub fn fresh_grid_voltage(input: Option<&Value>, now_ms: f64) -> Value {
    let unavailable = |error: Option<String>| {
        let mut o = Map::new();
        o.insert("ok".into(), Value::Bool(false));
        o.insert("reason".into(), Value::from("voltage_unavailable"));
        if let Some(e) = error {
            o.insert("error".into(), Value::String(e));
        }
        Value::Object(o)
    };
    // Node istNum (`services/grid-voltage.js:57`): `typeof v === 'number' && Number.isFinite(v)`.
    let is_num = |v: Option<&Value>| v.and_then(Value::as_f64).is_some_and(|x| x.is_finite());
    let gv = match input.and_then(Value::as_object) {
        Some(gv) => gv,
        // `!gv || typeof gv !== 'object'` → kein `error`-Feld (Node kurzschließt vor `gv?.error`).
        None => return unavailable(None),
    };
    if !["l1", "l2", "l3"].iter().any(|k| is_num(gv.get(*k))) {
        let err = gv.get("error").filter(|e| dvhub_config::js::truthy(Some(e))).map(|e| dvhub_config::js::to_js_string(Some(e)));
        return unavailable(err);
    }
    let at = dvhub_config::js::to_number(gv.get("updatedAt"));
    if !at.is_finite() || (now_ms - at) > GRID_VOLTAGE_MAX_AGE_MS {
        return json!({ "ok": false, "reason": "voltage_stale" });
    }
    let mut out = Map::new();
    out.insert("ok".into(), Value::Bool(true));
    for k in ["l1", "l2", "l3"] {
        // Node `l1: gv.l1`: fehlt der Wert, entfällt der Schlüssel in der JSON-Antwort (undefined), er wird nicht `null`.
        if let Some(v) = gv.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    // Node `gv.frequencyHz ?? null`: nur null/fehlend wird zu null.
    out.insert("frequencyHz".into(), gv.get("frequencyHz").filter(|x| !x.is_null()).cloned().unwrap_or(Value::Null));
    out.insert("updatedAt".into(), dvhub_config::js::num(at));
    // Node `source: gv.source`: fehlend → Schlüssel entfällt.
    if let Some(v) = gv.get("source") {
        out.insert("source".into(), v.clone());
    }
    if let Some(Value::Object(_)) = gv.get("phaseAt") {
        out.insert("phaseAt".into(), gv.get("phaseAt").cloned().unwrap_or(Value::Null));
    }
    Value::Object(out)
}

/// Node `server.js:1040–1056`: `heater = { reservation: state.optimizer?.heaterReservation ?? null,
/// energyToday: state.optimizer?.heaterEnergyToday ?? null }`. Beide kommen aus der Optimierer-Scheibe
/// (`Slice::Optimizer`): `heaterReservation` als `{reservedWh, byDay}` (`crates/dvhub-optimizer/src/eos_push.rs:420`),
/// `heaterEnergyToday` als `{id: {date, wh}}` (Geräte-Brücke zählt, `EosService::push`/`mirror` tragen den Stand
/// in die Scheibe). Fehlend/`null` → `null`.
fn heater_payload(optimizer: &Value) -> Value {
    let pick = |k: &str| optimizer.get(k).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
    json!({ "reservation": pick("heaterReservation"), "energyToday": pick("heaterEnergyToday") })
}

/// Node `licenseService.getCapKwp()` aus `(max_kwp, system_kwp)` – jetzt [`dvhub_core::pv_cap::cap_kwp`].
pub fn license_cap_kwp(kwp: Option<(f64, f64)>) -> Option<f64> {
    dvhub_core::pv_cap::cap_kwp(kwp)
}

/// `v[gruppe][feld] || null` – falsy wird zu `null` (JS-`||`), fehlende Zwischenobjekte ebenso.
fn js_path_or_null(v: &Value, gruppe: Option<&str>, feld: &str) -> Value {
    let obj = match gruppe {
        Some(g) => v.get(g),
        None => Some(v),
    };
    obj.and_then(|o| o.get(feld)).filter(|x| dvhub_config::js::truthy(Some(x))).cloned().unwrap_or(Value::Null)
}

/// Node `buildCurrentStatusPayload` (`server.js:1061–1069`): `state.forecast` ist im Status die Kurzfassung mit
/// genau diesen sieben Feldern – die Roh-Scheibe (Datenzeilen) bleibt für andere Leser bestehen. Scheibe `null`
/// (Prognose-Dienst noch nicht gestartet) → `forecast: null`; `pythonAvailable` ist im Betrieb immer `true`
/// (Node `state.forecast?.pythonAvailable === true` als Passthrough; der Schreiber der Scheibe setzt `true`, weil pvlib
/// seit A-P13-1 nativ eingebaut ist).
pub fn forecast_summary(forecast: &Value) -> Value {
    if !forecast.is_object() {
        return Value::Null;
    }
    json!({
        // Node nutzt hier kein `||`: `0` bleibt `0`; nur fehlendes Feld (oder Nicht-Objekt oben) → `null`,
        // damit die sieben Schlüssel stabil bleiben.
        "totalMB": forecast.get("totalMB").cloned().unwrap_or(Value::Null),
        "pythonAvailable": forecast.get("pythonAvailable") == Some(&Value::Bool(true)),
        "pvModel": js_path_or_null(forecast, Some("pv"), "model"),
        "pvLastFetchAt": js_path_or_null(forecast, Some("pv"), "lastFetchAt"),
        "loadLastFetchAt": js_path_or_null(forecast, Some("load"), "lastFetchAt"),
        "weatherLastFetchAt": js_path_or_null(forecast, Some("weather"), "lastFetchAt"),
        "weatherError": js_path_or_null(forecast, Some("weather"), "error"),
    })
}

/// Node `buildApiStatusResponse(now)`.
pub fn build_api_status(ctx: &Ctx, now_ms: i64) -> Value {
    let mut m: Map<String, Value> = ctx.state.status_map();
    let cfg = ctx.config.current();
    let tz = cfg
        .effective_config
        .get("schedule")
        .and_then(|s| s.get("timezone"))
        .filter(|v| dvhub_config::js::truthy(Some(v)))
        .cloned()
        .unwrap_or_else(|| Value::from("Europe/Berlin"));
    let eff = &cfg.effective_config;
    let meter = meter_snapshot(&ctx.state.get(Slice::Meter), eff);
    m.insert("meter".into(), meter);
    let victron = victron_snapshot(&ctx.state.get(Slice::Victron), now_ms);
    // Node `routes-api.js:2794–2798` (`buildApiStatusResponse`): `batteryActuators`/`dvSeqBudget` kommen je Anfrage aus
    // der ctrl-Scheibe (`state.ctrl?.batteryActuators ?? null`, `state.ctrl?.dvSeqBudget ?? null`).
    let ctrl = ctx.state.get(Slice::Ctrl);
    // Node `?? null`: nur null/fehlend wird zu null (`routes-api.js:2789`, `:2795`, `:2798`);
    // Node `|| null`: jedes falsy wird zu null (`routes-api.js:2813`, `:2827`, `:2833`).
    let nullish = |v: Option<&Value>| v.filter(|x| !x.is_null()).cloned();
    let falsy = |v: Option<&Value>| v.filter(|x| dvhub_config::js::truthy(Some(x))).cloned();
    // identityProbe: primär das Feld `victron.identityProbe` (Node `routes-api.js:2827`); fehlt es bzw. ist es falsy,
    // bleibt die IdentityProbe-Scheibe der Rückfall – so nutzt die Hinweis-Logik unten weiterhin dieselbe Quelle.
    let probe = falsy(victron.get("identityProbe")).or_else(|| falsy(m.get("identityProbe")));
    // batteryActuators: wie Node zuerst `ctrl.batteryActuators` (`?? null`); ist es null/fehlend, der Rückfall die
    // eigene Scheibe `Slice::BatteryActuators` (Besitzer `dvhub-actuators` – Rust schreibt den Stand nicht in die Ctrl-Scheibe).
    // Der Schlüssel bleibt genau einer: `status_map` trägt die Scheibe bereits positionsgleich, `Map::insert` hier
    // ersetzt ihn an dieser Stelle.
    let battery_actuators_slice = ctx.state.get(Slice::BatteryActuators);
    let battery_actuators = nullish(ctrl.get("batteryActuators")).or_else(|| nullish(Some(battery_actuators_slice.as_ref())));
    let abgeleitet = [
        ("dvSeqBudget", nullish(ctrl.get("dvSeqBudget"))),
        ("batteryActuators", battery_actuators.clone()),
        ("telemetryFreeze", falsy(victron.get("freeze"))),
        ("telemetrySourceMismatch", falsy(victron.get("sourceMismatch"))),
        ("sungrowSecond", nullish(victron.get("sungrowSecond"))),
        ("identityProbe", probe),
    ];
    m.insert("victron".into(), victron);
    // `Map::insert` hält vorhandene Schlüssel an ihrer Position; fehlende Quelle → explizit `null` (Schlüssel bleibt).
    for (k, v) in abgeleitet {
        m.insert(k.into(), v.unwrap_or(Value::Null));
    }
    // Node `routes-api.js:2816`: `payload.gridVoltage = freshGridVoltage(payload.victron?.gridVoltage, now)` –
    // die Frische wird je Anfrage nach der Wanduhr berechnet; der Schlüssel steht bereits positionsgleich in der
    // Status-Karte (`Slice::GridVoltage`), `Map::insert` ersetzt ihn an seiner Stelle.
    let grid_voltage = fresh_grid_voltage(m.get("victron").and_then(|v| v.get("gridVoltage")), now_ms as f64);
    m.insert("gridVoltage".into(), grid_voltage);
    // Node `routes-api.js:2804`: `payload.victronAlarms = buildVictronAlarmsPayload(payload.victron?.alarms, now,
    // cfg.victron?.alarms?.pollIntervalMs)` – je Anfrage über den Haken (`dvhub_read::victron_alarms` in
    // `crates/dvhub/src/fassade.rs`); `None` (kein Haken) lässt den Scheiben-Wert stehen.
    if let Some(v) = services().victron_alarms_payload(
        m.get("victron").and_then(|v| v.get("alarms")),
        now_ms,
        eff.get("victron").and_then(|v| v.get("alarms")).and_then(|a| a.get("pollIntervalMs")),
    ) {
        m.insert("victronAlarms".into(), v);
    }
    // Node `server.js:1037`: `p14a: ctx.p14a?.summary?.() ?? null` (je Anfrage, nicht die Scheibe `ui`), dazu
    // `state.ctrl.p14aBatteryGridW/p14aWallboxCapW` (`services/paragraph14a/index.js:769–770`, nach jedem Rechentakt
    // gesetzt, ohne Vorgabe `null`). Ohne §14a-Dienst (kein Wert vom Haken) bleibt die Scheibe stehen.
    if let Some(p) = services().lookup("p14a.summary") {
        m.insert("p14a".into(), p);
    }
    if let Some(Value::Object(c)) = services().lookup("p14a.ctrl") {
        let mut ctrl_out = match m.get("ctrl") {
            Some(Value::Object(o)) => o.clone(),
            _ => Map::new(),
        };
        ctrl_out.extend(c);
        m.insert("ctrl".into(), Value::Object(ctrl_out));
    }
    // Beide Ansichten verwenden denselben Stand, auch wenn nur die separate
    // Aktuator-Scheibe vorliegt oder es noch keine Messung gibt.
    if let Some(Value::Object(ctrl)) = m.get_mut("ctrl") {
        ctrl.insert("batteryActuators".into(), battery_actuators.unwrap_or(Value::Null));
    }
    // Node `server.js:1040–1043`: `heater` ist je Anfrage immer ein Objekt mit `reservation` und `energyToday`;
    // der Schlüssel bleibt an seiner Position (Scheibe `Slice::Heater`).
    m.insert("heater".into(), heater_payload(&ctx.state.get(Slice::Optimizer)));
    m.insert("schedule".into(), pick_fields(&ctx.state.get(Slice::Schedule), SCHEDULE_FIELDS));
    // Node projiziert die Prognose (server.js:1061–1069); Position des Schlüssels bleibt die der Scheibe.
    m.insert("forecast".into(), forecast_summary(&ctx.state.get(Slice::Forecast)));
    let mut tel = pick_fields(&ctx.state.get(Slice::Telemetry), TELEMETRY_FIELDS);
    let hi = ctx.state.get(Slice::HistoryImport);
    let hi = if hi.is_object() { pick_fields(&hi, HISTORY_IMPORT_FIELDS) } else { Value::Null };
    if let Value::Object(t) = &mut tel {
        t.insert("historyImport".into(), hi);
    }
    m.insert("telemetry".into(), tel);
    m.insert("now".into(), dvhub_config::js::num(now_ms as f64));
    m.insert("timeZone".into(), tz);
    m.insert("runtime".into(), runtime_route_meta());
    // #60: `setup.plant` = eingestellter Hersteller (Leitstand-Akkukarte).
    let mut setup = crate::config_routes::config_meta_payload(ctx);
    setup["plant"] = crate::config_routes::plant(ctx);
    m.insert("setup".into(), setup);
    // Node routes-api.js:2772: das Feld wird je Anfrage berechnet (`ctx.supportTunnel?.liteStatus?.()`);
    // Haken `None` = kein Tunnel-Dienst → der Wert der Scheibe bleibt stehen.
    if let Some(v) = services().support_tunnel_lite_status() {
        m.insert("supportTunnel".into(), v);
    }
    // Sammelscheibe + Kennungsprobe (Node: jedes Ergebnis außer „ok“ mit Text als Hinweis).
    let mut warnings = match m.get("systemWarnings") {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    if let Some(p) = m.get("identityProbe").filter(|p| dvhub_config::js::truthy(Some(p)))
        && p.get("status").and_then(Value::as_str) != Some("ok")
        && dvhub_config::js::truthy(p.get("text"))
    {
        warnings.push(json!({ "id": "identity_probe", "message": dvhub_config::js::to_js_string(p.get("text")) }));
    }
    // Ungültige Werte in der geladenen Datei (T9-1): sichtbar, bis ein gültiger Stand gespeichert ist.
    warnings.extend(crate::config_violations::load_warning(&ctx.config.current()));
    m.insert("systemWarnings".into(), Value::Array(warnings));
    if let Some(v) = m.get_mut("victron") {
        cap_victron_pv_for_display(v, license_cap_kwp(ctx.license.kwp()).map(|c| c * 1000.0));
    }
    let mut out = Value::Object(m);
    dvhub_config::js::normalize_numbers(&mut out);
    out
}

async fn status(_req: Request, ctx: Ctx) -> Response {
    services().expire_lease_if_needed();
    let now = ctx.clock.now_ms();
    json(StatusCode::OK, &build_api_status(&ctx, now))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn ctx() -> Ctx {
        Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(dvhub_core::FakeClock::new(1_765_000_000_000)),
            dvhub_core::Paths::for_tests("/x"),
        )
    }

    #[test]
    fn status_reihenfolge_und_eigene_felder() {
        let c = ctx();
        c.state.writer(Slice::Meter).expect("w").set(json!({"grid_total_w": 1200}));
        c.state.writer(Slice::IdentityProbe).expect("w").set(json!({"status": "mismatch", "text": "Kennung passt nicht"}));
        c.state.warn("storage_low", "Platz knapp", true);
        let v = build_api_status(&c, 1_765_000_000_000);
        let keys: Vec<&str> = v.as_object().expect("obj").keys().map(String::as_str).collect();
        assert_eq!(&keys[..3], ["now", "timeZone", "dvControlValue"]);
        let pos = |k: &str| keys.iter().position(|x| *x == k).expect(k);
        assert!(pos("forecast") < pos("runtime") && pos("runtime") < pos("setup") && pos("setup") < pos("supportTunnel"));
        assert_eq!(keys.last(), Some(&"isDay"));
        assert_eq!(v["now"], 1_765_000_000_000_i64);
        assert_eq!(v["timeZone"], "Europe/Berlin");
        assert_eq!(v["runtime"]["mode"], "in_process");
        assert_eq!(v["setup"]["needsSetup"], true);
        assert_eq!(
            v["systemWarnings"],
            json!([{"id": "storage_low", "message": "Platz knapp", "severity": "error"}, {"id": "identity_probe", "message": "Kennung passt nicht"}])
        );
    }

    /// `/api/status` holt das Feld `supportTunnel` beim Haken (Node `routes-api.js:2772`
    /// `ctx.supportTunnel?.liteStatus?.()`); ohne Haken (Vorgabe `None`) bleibt der Wert der Scheibe stehen.
    #[test]
    fn support_tunnel_lite_status_als_feld() {
        struct MitTunnel;
        impl crate::hooks::ServiceHooks for MitTunnel {
            fn support_tunnel_lite_status(&self) -> Option<Value> {
                Some(
                    json!({ "open": true, "expiresAt": 1_765_000_060_000_i64, "ttlRemainingSec": 60, "expiringSoon": false, "recentChanges": [] }),
                )
            }
        }
        let c = ctx();
        crate::hooks::set_service_hooks(Arc::new(MitTunnel));
        let v = build_api_status(&c, 1_765_000_000_000);
        crate::hooks::set_service_hooks(Arc::new(crate::hooks::NoServices));
        assert_eq!(v["supportTunnel"]["open"], true, "{}", v["supportTunnel"]);
        assert_eq!(v["supportTunnel"]["ttlRemainingSec"], 60, "{}", v["supportTunnel"]);
        // Vorgabe ohne Tunnel: kein Einbruch, der Scheiben-Wert bleibt (Schlüssel weiterhin vorhanden).
        let v2 = build_api_status(&c, 1_765_000_000_000);
        assert!(v2.as_object().expect("obj").contains_key("supportTunnel"));
    }

    #[test]
    fn zaehler_und_victron_wie_node() {
        let m = meter_snapshot(
            &json!({"ok": true, "grid_l1_w": -50, "grid_l2_w": 0, "grid_l3_w": "x", "grid_total_w": 300, "consecutiveErrors": 2}),
            &json!({"gridPositiveMeans": "grid_import"}),
        );
        assert_eq!(m["l1Dir"], json!({"mode": "feed_in", "label": "Einspeisung"}));
        assert_eq!(m["l2Dir"]["mode"], "neutral");
        assert_eq!(m["l3Dir"]["mode"], "neutral");
        assert_eq!(m["totalDir"], json!({"mode": "grid_import", "label": "Netzbezug"}));
        assert_eq!(m["semantics"], json!({"positiveMeans": "grid_import"}));
        assert!(m.get("consecutiveErrors").is_none());
        assert_eq!(meter_snapshot(&json!({}), &json!({}))["semantics"], json!({}));
        let v = victron_snapshot(&json!({"soc": 50, "fieldUpdatedAt": {"soc": 1_000}, "acInputLimitA": 16}), 91_001);
        assert_eq!(
            v,
            json!({"connected": false, "soc": 50})
                .as_object()
                .map(|o| {
                    let mut r = Map::new();
                    r.insert("connected".into(), o["connected"].clone());
                    r.insert("soc".into(), o["soc"].clone());
                    Value::Object(r)
                })
                .expect("o")
        );
        assert_eq!(victron_snapshot(&json!({"fieldUpdatedAt": {"soc": 1_000}}), 91_000)["connected"], true);
        assert_eq!(victron_snapshot(&json!({"connected": true}), 5)["connected"], true);
        assert_eq!(
            victron_snapshot(&json!({"connected": true, "fieldUpdatedAt": {"soc": null}}), 5)["connected"],
            true,
            "Number(null)=0 → 5 ms alt"
        );
    }

    #[test]
    fn pv_kappung_nur_mit_grenze() {
        let mut v = json!({"pvPowerW": 9000, "pvAcW": null, "pvTotalW": 12000.5, "dcExportMode": {"pvTotalW": 7000, "pvDcW": 11000}});
        cap_victron_pv_for_display(&mut v, None);
        assert_eq!(v["pvTotalW"], 12000.5);
        cap_victron_pv_for_display(&mut v, Some(10_000.0));
        assert_eq!(v, json!({"pvPowerW": 9000, "pvAcW": null, "pvTotalW": 10000, "dcExportMode": {"pvTotalW": 7000, "pvDcW": 10000}}));
    }

    /// Node `freshGridVoltage` (`services/grid-voltage.js:104–116`) – Frische je Anfrage nach der Wanduhr.
    #[test]
    fn fresh_grid_voltage_frisch_veraltet_fehlend() {
        const NOW: f64 = 1_796_731_200_000.0;
        // Frisch (1 s alt) → ok mit allen Schlüsseln; Kopie, unbeteiligte Felder (unitId, falsy error) entfallen,
        // phaseAt nur als Kopie wenn Objekt.
        let gv = json!({
            "l1": 230.1, "l2": null, "l3": 231.0,
            "frequencyHz": 50.01, "updatedAt": 1_796_731_199_000_i64,
            "source": "victron_modbus", "phaseAt": { "l1": "L1", "confidence": 0.9 },
            "error": "ignored-bei-ok", "unitId": 100
        });
        assert_eq!(
            fresh_grid_voltage(Some(&gv), NOW),
            json!({
                "ok": true, "l1": 230.1, "l2": null, "l3": 231.0,
                "frequencyHz": 50.01, "updatedAt": 1_796_731_199_000_i64,
                "source": "victron_modbus", "phaseAt": { "l1": "L1", "confidence": 0.9 }
            })
        );
        // Fehlende l2/l3/source entfallen wie bei Node (undefined), nur frequencyHz wird null.
        let nol = fresh_grid_voltage(Some(&json!({ "l1": 230.0, "updatedAt": 1_796_731_199_000_i64 })), NOW);
        assert_eq!(nol, json!({ "ok": true, "l1": 230.0, "frequencyHz": null, "updatedAt": 1_796_731_199_000_i64 }));
        // Frisch ohne frequencyHz/phaseAt → frequencyHz null, phaseAt fehlt.
        let nof = fresh_grid_voltage(Some(&json!({ "l1": 230.0, "updatedAt": 1_796_731_199_000_i64 })), NOW);
        assert_eq!(nof["ok"], true);
        assert_eq!(nof["frequencyHz"], Value::Null);
        assert!(nof.get("phaseAt").is_none());
        // Rand: genau 120 s alt ist noch frisch (Node: `> maxAgeMs`).
        let edge = fresh_grid_voltage(Some(&json!({ "l2": 230.0, "updatedAt": 1_796_731_080_000_i64 })), NOW);
        assert_eq!(edge["ok"], true);
        // Veraltet: updatedAt älter als 120_000 ms → voltage_stale.
        assert_eq!(
            fresh_grid_voltage(Some(&json!({ "l1": 230.0, "updatedAt": 1_796_731_079_999_i64 })), NOW),
            json!({ "ok": false, "reason": "voltage_stale" })
        );
        // updatedAt keine Zahl (hier "x" → Number NaN; fehlend → Number(undefined) NaN) → voltage_stale.
        assert_eq!(
            fresh_grid_voltage(Some(&json!({ "l1": 230.0, "updatedAt": "x" })), NOW),
            json!({ "ok": false, "reason": "voltage_stale" })
        );
        assert_eq!(fresh_grid_voltage(Some(&json!({ "l1": 230.0 })), NOW), json!({ "ok": false, "reason": "voltage_stale" }));
        // Fehlend (None/null → kein Objekt) → voltage_unavailable, ohne error-Schlüssel.
        assert_eq!(fresh_grid_voltage(None, NOW), json!({ "ok": false, "reason": "voltage_unavailable" }));
        assert_eq!(fresh_grid_voltage(Some(&Value::Null), NOW), json!({ "ok": false, "reason": "voltage_unavailable" }));
        // Keine Zahl in l1/l2/l3 → voltage_unavailable (ohne Fehlerangabe).
        assert_eq!(
            fresh_grid_voltage(Some(&json!({ "l1": "x", "l2": null, "l3": false, "updatedAt": 1_796_731_199_000_i64 })), NOW),
            json!({ "ok": false, "reason": "voltage_unavailable" })
        );
        // … und mit `error`: String(gv.error) wenn truthy.
        assert_eq!(
            fresh_grid_voltage(Some(&json!({ "error": "grid down", "updatedAt": 1_796_731_199_000_i64 })), NOW),
            json!({ "ok": false, "reason": "voltage_unavailable", "error": "grid down" })
        );
    }

    /// `/api/status` berechnet `gridVoltage` je Anfrage aus `victron.gridVoltage` (Node
    /// `routes-api.js:2816`); der Schlüssel bleibt an seiner Position (`isDay` bleibt der letzte).
    #[test]
    fn status_grid_voltage_wird_je_anfrage_berechnet() {
        const NOW: i64 = 1_796_731_200_000;
        let c = Ctx::for_tests(
            dvhub_core::empty_config("/x/config.json"),
            Arc::new(dvhub_core::FakeClock::new(NOW)),
            dvhub_core::Paths::for_tests("/x"),
        );
        let w = c.state.writer(Slice::Victron).expect("w");
        // Frisch (30 s alt) → ok mit allen Schlüsseln.
        w.set(json!({ "gridVoltage": {
            "l1": 229.9, "l2": 230.2, "l3": 230,
            "frequencyHz": 49.99, "updatedAt": 1_796_731_170_000_i64, "source": "victron_mqtt"
        } }));
        let v = build_api_status(&c, NOW);
        assert_eq!(
            v["gridVoltage"],
            json!({
                "ok": true, "l1": 229.9, "l2": 230.2, "l3": 230,
                "frequencyHz": 49.99, "updatedAt": 1_796_731_170_000_i64, "source": "victron_mqtt"
            })
        );
        // Veraltet (3 min alt) → voltage_stale.
        w.set(json!({ "gridVoltage": { "l1": 229.9, "updatedAt": 1_796_731_020_000_i64 } }));
        let v = build_api_status(&c, NOW);
        assert_eq!(v["gridVoltage"], json!({ "ok": false, "reason": "voltage_stale" }));
        // Fehlend → voltage_unavailable; Position des Schlüssels bleibt (isDay ist der letzte Schlüssel).
        w.set(json!({}));
        let v = build_api_status(&c, NOW);
        assert_eq!(v["gridVoltage"], json!({ "ok": false, "reason": "voltage_unavailable" }));
        let keys: Vec<&str> = v.as_object().expect("obj").keys().map(String::as_str).collect();
        assert_eq!(keys.last(), Some(&"isDay"));
    }

    #[test]
    fn health_ohne_telemetrie_bereit() {
        let c = ctx();
        let h = health_payload(&c);
        assert_eq!(h["ready"], true);
        assert_eq!(h["telemetry"], json!({"configured": false, "ok": false, "lastError": null, "migrationsOk": null}));
    }
}

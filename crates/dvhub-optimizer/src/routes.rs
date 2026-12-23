//! HTTP-Routen dieses Crates (Pfad/Methode/Auth/LAN-Gruppe/Pro wie `schema/routes.json`, Node `routes-api.js` @84694cce).
//!
//! Teil 1 (A-P09-4): die Routen der entfallenen Bausteine (`eos-remote.js`, `eos-restarter.js`, Lösungs-Meldung) antworten
//! wie Node, wenn der Baustein fehlt — ausgenommen `POST /api/eos/restart` (A-P09-6, [`crate::eos_restart`]),
//! `GET /api/eos/remote/debug` (A-P09-5, [`crate::eos_remote_debug`]), `GET /api/eos/restart-request`
//! (A-P09-7, [`crate::eos_restart_request`]) und `POST /api/eos/solution-ready` (A-P09-8, [`crate::eos_solution_ready`]),
//! die echte Handler haben. Teil 7: die übrigen 15 Routen aus dem Optimierer-Dienst ([`lookup`]):
//!
//! | Route | Node | Quelle hier |
//! |---|---|---|
//! | `GET /api/optimizer/status` | 3702 `optimizerService.getStatus()` | `EosService::optimizer_state` |
//! | `GET /api/optimizer/runs/latest` | 3713 `telemetryStore.getLatestOptimizerRun` | `ctx.db` (SQL wie `telemetry-store-pg.js`) |
//! | `GET /api/eos/status` | 6046 `eosMonitor.status()` | [`monitor_status`] (Kern im Prozess, A-P09-21) |
//! | `GET /api/eos/plan` | 7271 `eosMonitor.displayPlan()` | letzte Lösung (`latest_solution`) |
//! | `GET /api/eos/vergleichspaket` | nur Rust | [`compare_packet`] |
//! | `POST /api/eos/sync-from-dvhub` | 7351 (Zweig OHMRAKEL42) | `EosService::config_sync` |
//! | `GET /api/integrations/dveos`, `POST …` | 5904, 6081 | Konfig, [`monitor_status`] |
//! | `GET /api/integration/eos`, `…/emhass` | 7245 `eosState()`, 7477 `emhassState()` | Scheiben `victron`, `meter`, `epex` |
//! | `POST /api/integration/eos/apply`, `…/emhass/apply` | 8852, 8878 `applyControlTarget` | Bus `scheduler` `apply_control_target` |
//! | `GET /api/integration/evcc/eos`, `POST …/apply` | 3679, 3686 `eosEvccBridge` | `ctx.ports.evcc_bridge` |
//! | `GET /api/forecast/inspector/eos`, `…/optimizer-cold` | 8449, 8350 `inspector.getEos/getOptimizerCold` | Dienst, `ctx.db` |
//!
//! Die Prüfung „nur Loopback“ macht der Authorizer (`dvhub-api`) über [`AuthClass::Loopback`], die Pro-Sperre über
//! [`RouteDef::pro`].

use crate::eos_ohmrakel::{is_ohm_state, ohm_notice};
use crate::jsv::{at, to_js_string, to_number, truthy};
use crate::optimizer::OptimizerService;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, actor_context, handler, json};
use dvhub_core::state::Slice;
use dvhub_core::{Actor, Ctx, Severity};
use http::{HeaderValue, Method, StatusCode};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

// --- Anmeldung des Dienstes (Routen und Dienst entstehen getrennt, `lib.rs`) ------------------------------------------

fn registry() -> &'static Mutex<HashMap<PathBuf, Arc<OptimizerService>>> {
    static R: OnceLock<Mutex<HashMap<PathBuf, Arc<OptimizerService>>>> = OnceLock::new();
    R.get_or_init(Mutex::default)
}

/// Dienst für die Routen anmelden (je Datenordner, wie `dvhub-ev`).
pub fn register(ctx: &Ctx, svc: Arc<OptimizerService>) {
    registry().lock().unwrap_or_else(PoisonError::into_inner).insert(ctx.paths.data_dir.clone(), svc);
}

/// Angemeldeter Dienst (Node `ctx.optimizerService`); `None`, wenn `services()` nicht lief.
pub fn lookup(ctx: &Ctx) -> Option<Arc<OptimizerService>> {
    registry().lock().unwrap_or_else(PoisonError::into_inner).get(&ctx.paths.data_dir).cloned()
}

// --- Helfer ---------------------------------------------------------------------------------------------------------

fn route<F, Fut>(method: Method, path: &'static str, f: F) -> RouteDef
where
    F: Fn(Request, Ctx) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Response> + Send + 'static,
{
    route_with(method, path, AuthClass::LanOrToken, f)
}

/// Wie [`route`], aber mit anderer Auth-Klasse (z. B. [`AuthClass::Loopback`] für die Neustart-Anforderungs-
/// Abfrage, Node routes-api.js:7251 `isLoopbackRequest` → 403 `loopback_only`).
fn route_with<F, Fut>(method: Method, path: &'static str, auth: AuthClass, f: F) -> RouteDef
where
    F: Fn(Request, Ctx) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Response> + Send + 'static,
{
    RouteDef::new(crate::PACKAGE, method, PathMatch::Exact(path), auth, handler(f))
}

/// Höchstgröße eines Bodys (Node `MAX_BODY_BYTES`, 256 KB).
const MAX_BODY_BYTES: usize = 256 * 1024;

/// Node `parseBody`: leer → `{}`, zu groß → 413, kein JSON → 400.
async fn parse_body(req: Request) -> Result<Value, u16> {
    let (_p, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_BODY_BYTES).await.map_err(|_| 413u16)?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    dvhub_config::load::parse_json_text(&String::from_utf8_lossy(&bytes)).map_err(|_| 400u16)
}

fn actor_of(v: &Value) -> Actor {
    let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
    Actor { ip: s("actor_ip"), ua: s("actor_ua"), session: s("actor_session") }
}

pub use dvhub_core::http::search_get;

fn query(req: &Request, k: &str) -> Option<String> {
    req.uri().query().and_then(|q| search_get(q, k))
}

/// JS `Date.parse(x)` für beliebige Werte (Zahl → Text, `undefined` → NaN).
fn date_parse_any(v: Option<&Value>) -> Option<i64> {
    match v {
        None => None,
        Some(Value::String(s)) => crate::jsdate::date_parse(s),
        Some(v) => crate::jsdate::date_parse(&to_js_string(Some(v))),
    }
}

/// `Number(x ?? 0)`.
fn num0(v: Option<&Value>) -> f64 {
    match v {
        None | Some(Value::Null) => 0.0,
        Some(v) => to_number(Some(v)),
    }
}

fn iso_or_null(ms: Option<f64>) -> Value {
    match ms {
        Some(m) if m.is_finite() && m.abs() <= 8.64e15 => json!(crate::jsv::iso(m as i64)),
        _ => Value::Null,
    }
}

/// `Number.isFinite(x) ? new Date(x).toISOString() : null` für einen Wert.
fn iso_of(v: Option<&Value>) -> Value {
    iso_or_null(v.and_then(Value::as_f64))
}

fn opt_state(ctx: &Ctx) -> Value {
    match lookup(ctx).and_then(|s| s.eos_service()) {
        Some(e) => e.optimizer_state(),
        None => (*ctx.state.get(Slice::Optimizer)).clone(),
    }
}

fn state_with(opt: &Value) -> Value {
    json!({"optimizer": opt})
}

// --- EOS-„Monitor“ (Kern im Prozess, A-P09-21) ------------------------------------------------------------------------

/// Node `eosMonitor.status()` für den Kern im Prozess: kein Fremdprozess, also keine pid, keine Neustarts, keine
/// Lösungs-Meldung von außen (`push` bleibt leer). Eingeschaltet = erreichbar (`up`), rechnet der Kern noch nach einer
/// Zeitüberschreitung: `busy`.
pub fn monitor_status(ctx: &Ctx) -> Value {
    let cfg = ctx.config.effective();
    let enabled = crate::eos_service::eos_proxy_enabled(&cfg);
    let svc = lookup(ctx);
    let eos = svc.as_ref().and_then(|s| s.eos_service());
    let busy = eos.as_ref().is_some_and(|e| e.kernel_busy());
    let opt = eos.as_ref().map(|e| e.optimizer_state()).unwrap_or(Value::Null);
    // Node `createEosMonitor`: `unknown` bis EOS zum ersten Mal antwortet – im Prozess bis zum ersten gelungenen
    // Abgleich (`optimizer.eos.detectedAt`); ohne Dienst bleibt es dabei.
    let seen = at(Some(&opt), &["eos", "detectedAt"]).is_some_and(|v| !v.is_null());
    let status = if !enabled {
        "disabled"
    } else if !seen {
        "unknown"
    } else if busy {
        "busy"
    } else {
        "up"
    };
    let up = matches!(status, "up" | "busy");
    let latest = svc.as_ref().and_then(|s| s.latest_solution.lock().unwrap_or_else(PoisonError::into_inner).clone());
    let engine = at(Some(&opt), &["eos", "engine", "kind"]).cloned().unwrap_or(json!("ohmrakel42"));
    json!({
        "status": status,
        "pid": null, "version": null, "startedAt": null, "lastCheckAt": null, "lastOkAt": null, "lastError": null,
        "restarts": 0, "lastRestartAt": null, "lastRestartReason": null,
        "engine": if seen { engine } else { Value::Null },
        "native": if seen { json!(true) } else { Value::Null },
        "enabled": enabled,
        "reachable": enabled && up,
        "solutionAt": latest.as_ref().map_or(Value::Null, |(_, t)| json!(t)),
        "solutionGeneratedAt": latest.as_ref().and_then(|(d, _)| d.get("generatedAt").cloned()).unwrap_or(Value::Null),
        "push": {"active": false, "lastAt": null, "count": 0},
    })
}

/// Node `ctx.eosBuildInfo` (`eos-version.env`): hier rechnet der Rust-Kern im Prozess dieser DVhub-Version.
fn dvhub_eos_build() -> Value {
    let v = env!("CARGO_PKG_VERSION");
    json!({"build": null, "nativeCore": v, "label": format!("Rust-Kern {v} (im Prozess)")})
}

/// Node `eosRunStats(run)`.
pub fn eos_run_stats(run: Option<&Value>) -> Value {
    let num = |k: &str| match run.and_then(|r| r.get(k)) {
        None | Some(Value::Null) => Value::Null,
        Some(v) => {
            let n = to_number(Some(v));
            if n.is_finite() { json!(n) } else { Value::Null }
        }
    };
    if run.is_none_or(|r| !truthy(Some(r))) || num("lastDurationS").is_null() {
        return Value::Null;
    }
    json!({
        "avgDurationS": num("avgDurationS"), "recentRuns": num("recentRuns"), "lastDurationS": num("lastDurationS"),
        "secPerControlHour": num("secPerControlHour"), "avgControlHours": num("avgControlHours"),
    })
}

/// `x ?? null`.
fn nn(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

/// Node `publicPriceTail(tail)` (`price-outlook.js`; Kopie aus `dvhub-prices`, A-P09-11).
pub fn public_price_tail(tail: Option<&Value>) -> Value {
    let Some(t) = tail.filter(|t| t.is_object()) else { return Value::Null };
    let look = t.get("lookahead").filter(|l| l.is_object());
    let used = t.get("used") == Some(&Value::Bool(true));
    json!({
        "used": used,
        "status": nn(t.get("status")), "reason": nn(t.get("reason")), "why": nn(t.get("why")),
        "from": nn(t.get("from")), "until": nn(t.get("until")), "realUntil": nn(t.get("realUntil")),
        "issuedAt": nn(t.get("issuedAt")), "unavailableSince": nn(t.get("unavailableSince")),
        "source": if used { json!("dvhub.online") } else { Value::Null },
        "lookahead": match look {
            Some(l) => json!({
                "until": nn(l.get("until")), "limitedBy": nn(l.get("limitedBy")), "pvUntil": nn(l.get("pvUntil")),
                "loadUntil": nn(l.get("loadUntil")), "pricesUntil": nn(l.get("pricesUntil")),
                "predictionUntil": nn(l.get("predictionUntil")), "tailUntil": nn(l.get("tailUntil")),
            }),
            None => Value::Null,
        },
        "at": iso_of(t.get("at")),
    })
}

// --- Routen ---------------------------------------------------------------------------------------------------------

async fn optimizer_status(ctx: Ctx) -> Response {
    match lookup(&ctx).and_then(|s| s.eos_service()) {
        Some(e) => json(StatusCode::OK, &e.status_state()),
        None => json(StatusCode::OK, &json!({"enabled": false, "error": "Optimizer service not initialized"})),
    }
}

/// Node `telemetryStore.getLatestOptimizerRun({optimizer})`.
pub async fn latest_optimizer_run(db: &dvhub_core::ports::Db, optimizer: Option<&str>) -> Result<Option<Value>, String> {
    let c = db.conn().await.map_err(|e| e.to_string())?;
    // Zeiten wie `Date#toISOString()` (ms, `Z`).
    const ISO: &str = r#"'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"'"#;
    let mut sql = format!(
        "SELECT id::float8 AS id, optimizer, to_char(run_started_at AT TIME ZONE 'UTC', {ISO}) AS s, \
         to_char(run_finished_at AT TIME ZONE 'UTC', {ISO}) AS f, status, source, \
         to_json(input_json)::text AS input_json, to_json(result_json)::text AS result_json FROM optimizer_runs"
    );
    // Erst die Zeile bestimmen, dann ihre großen Texte lesen: sonst entpackt PostgreSQL sie für alle Läufe (Anlage mit
    // 46.000 Läufen: 13 s).
    let rows = if let Some(o) = optimizer {
        sql.push_str(" WHERE id = (SELECT id FROM optimizer_runs WHERE optimizer = $1 ORDER BY run_started_at DESC LIMIT 1)");
        c.query(sql.as_str(), &[&o]).await
    } else {
        sql.push_str(" WHERE id = (SELECT id FROM optimizer_runs ORDER BY run_started_at DESC LIMIT 1)");
        c.query(sql.as_str(), &[]).await
    }
    .map_err(|e| e.to_string())?;
    let Some(r) = rows.first() else { return Ok(None) };
    let id: f64 = r.try_get("id").map_err(|e| e.to_string())?;
    let s = |k: &str| r.try_get::<_, Option<String>>(k).ok().flatten().map_or(Value::Null, Value::from);
    // Wie `pg` in Node: aus einer TEXT-Spalte kommt der gespeicherte Text, aus einer JSONB-Spalte (alte Anlagen) das Objekt.
    let j = |k: &str| {
        let text = r.try_get::<_, Option<String>>(k).ok().flatten();
        text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
    };
    let series = c
        .query(
            &format!(
                "SELECT series_key, scope, to_char(ts_utc AT TIME ZONE 'UTC', {ISO}) AS ts, resolution_seconds::float8 AS res, \
                 value_num::float8 AS v, unit FROM optimizer_run_series WHERE optimizer_run_id = $1::float8::bigint \
                 ORDER BY ts_utc ASC, series_key ASC"
            ),
            &[&id],
        )
        .await
        .map_err(|e| e.to_string())?;
    let series: Vec<Value> = series
        .iter()
        .map(|row| {
            let s = |k: &str| row.try_get::<_, Option<String>>(k).ok().flatten().map_or(Value::Null, Value::from);
            let f = |k: &str| row.try_get::<_, Option<f64>>(k).ok().flatten().map_or(Value::Null, crate::jsv::num);
            json!({"seriesKey": s("series_key"), "scope": s("scope"), "ts": s("ts"), "resolutionSeconds": f("res"),
                   "value": f("v"), "unit": s("unit")})
        })
        .collect();
    Ok(Some(json!({
        "id": crate::jsv::num(id), "optimizer": s("optimizer"), "runStartedAt": s("s"), "runFinishedAt": s("f"), "status": s("status"),
        "source": s("source"), "inputJson": j("input_json"), "resultJson": j("result_json"), "series": series,
    })))
}

async fn runs_latest(req: Request, ctx: Ctx) -> Response {
    let Some(db) = ctx.db.clone() else {
        return json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": "telemetry store not available"}));
    };
    let optimizer = query(&req, "optimizer").filter(|s| !s.is_empty());
    match latest_optimizer_run(&db, optimizer.as_deref()).await {
        Ok(None) => json(StatusCode::OK, &json!({"ok": true, "run": null})),
        Ok(Some(run)) => {
            let mut by_key: Map<String, Value> = Map::new();
            for s in run["series"].as_array().into_iter().flatten() {
                let k = to_js_string(s.get("seriesKey"));
                let e = by_key.entry(k).or_insert_with(|| json!([]));
                if let Some(a) = e.as_array_mut() {
                    a.push(json!({"ts": s["ts"], "value": s["value"], "scope": s["scope"], "unit": s["unit"]}));
                }
            }
            json(
                StatusCode::OK,
                &json!({"ok": true, "run": {
                    "id": run["id"], "optimizer": run["optimizer"], "runStartedAt": run["runStartedAt"],
                    "runFinishedAt": run["runFinishedAt"], "status": run["status"], "source": run["source"],
                    "inputJson": run["inputJson"], "seriesByKey": by_key,
                }}),
            )
        }
        Err(e) => {
            ctx.events.push("optimizer_runs_api_error", json!({"error": e}), Severity::Info);
            json(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": e}))
        }
    }
}

async fn optimizer_cold(ctx: Ctx) -> Response {
    let cfg = ctx.config.effective();
    let body = if at(Some(&cfg), &["optimizer", "enabled"]) == Some(&Value::Bool(false)) {
        json!({"lastRunAt": null, "daysSinceLastRun": null, "isStale": false, "reason": "optimizer_disabled"})
    } else if let Some(db) = ctx.db.clone() {
        match latest_optimizer_run(&db, None).await {
            Ok(None) => json!({"lastRunAt": null, "daysSinceLastRun": null, "isStale": true, "reason": "never_run"}),
            Ok(Some(run)) => match date_parse_any(run.get("runStartedAt")) {
                None => json!({"lastRunAt": null, "daysSinceLastRun": null, "isStale": true, "reason": "invalid_timestamp"}),
                Some(last) => {
                    let days = (ctx.clock.now_ms() - last) as f64 / 86_400_000.0;
                    json!({"lastRunAt": run["runStartedAt"], "daysSinceLastRun": (days * 10.0).floor() / 10.0,
                           "isStale": days >= 2.0, "optimizer": if truthy(run.get("optimizer")) { run["optimizer"].clone() } else { Value::Null }})
                }
            },
            Err(e) => {
                ctx.events.push("inspector_optimizer_cold_error", json!({"error": e}), Severity::Info);
                json!({"lastRunAt": null, "daysSinceLastRun": null, "isStale": true, "reason": "query_failed"})
            }
        }
    } else {
        json!({"lastRunAt": null, "daysSinceLastRun": null, "isStale": true, "reason": "telemetry_unavailable"})
    };
    let mut out = json!({"ok": true});
    if let (Some(o), Value::Object(b)) = (out.as_object_mut(), body) {
        o.extend(b);
    }
    json(StatusCode::OK, &out)
}

async fn eos_status(ctx: Ctx) -> Response {
    let mut st = monitor_status(&ctx);
    if let Some(o) = st.as_object_mut() {
        // Node: `ok` zuerst, `restart` (kein Neustart-Wächter: null) und Bauidentität dahinter.
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.extend(std::mem::take(o));
        out.insert("restart".into(), crate::eos_restart::status_or_null(&ctx));
        out.insert("dvhubEos".into(), dvhub_eos_build());
        return json(StatusCode::OK, &Value::Object(out));
    }
    json(StatusCode::OK, &st)
}

/// Node `GET /api/eos/plan`.
pub async fn eos_plan_body(ctx: &Ctx, rows_param: Option<&str>) -> Value {
    let cfg = ctx.config.effective();
    let status = monitor_status(ctx);
    if status["enabled"] != Value::Bool(true) {
        return json!({"ok": true, "available": false, "reason": "eos_off", "output": null});
    }
    let opt = opt_state(ctx);
    let state = state_with(&opt);
    let ohm = is_ohm_state(Some(&state));
    let latest = lookup(ctx).and_then(|s| s.latest_solution.lock().unwrap_or_else(PoisonError::into_inner).clone());
    let Some((data, at_ms)) = latest else {
        let reachable = status["reachable"] == Value::Bool(true);
        let mut out = json!({"ok": true, "available": reachable, "reason": if reachable { Value::Null } else { json!("eos_not_answering") },
                             "output": null, "eos": {"status": status["status"]}, "remote": null});
        if ohm {
            out["ohmNotice"] = ohm_notice(Some(&state));
        }
        return out;
    };
    let rows_n = rows_param.map_or(0.0, |s| to_number(Some(&json!(s))));
    // `Number(rows) || 300`: nur 0 und NaN fallen auf 300 (Infinity bleibt, `min` macht 768 daraus).
    let rows_n = if rows_n.is_nan() || rows_n == 0.0 { 300.0 } else { rows_n };
    let max_rows = rows_n.clamp(1.0, 8.0 * 24.0 * 4.0);
    let rows: Vec<Value> = data.get("rows").and_then(Value::as_array).cloned().unwrap_or_default();
    let generated_ms = date_parse_any(data.get("generatedAt")).map_or(f64::NAN, |x| x as f64);
    let control = crate::eos_run_trigger::plan_control_for(at(Some(&opt), &["eosRun", "lastPlanControl"]), generated_ms);
    let est_from = match control.get("estimatedFrom") {
        Some(v) if truthy(Some(v)) => date_parse_any(Some(v)),
        _ => None,
    };
    // `rows.slice(0, maxRows)`: Bruchteile schneidet `slice` ab.
    let take = if max_rows.is_finite() { max_rows.trunc() as usize } else { rows.len() };
    let shown: Vec<Value> = rows
        .iter()
        .take(take)
        .map(|r| match (est_from, date_parse_any(r.get("ts_utc"))) {
            (Some(e), Some(t)) if t >= e => {
                let mut m = r.as_object().cloned().unwrap_or_default();
                m.insert("priceEstimated".into(), json!(true));
                m.insert("priceSource".into(), json!("residual_load"));
                Value::Object(m)
            }
            _ => r.clone(),
        })
        .collect();
    let mut output = data.as_object().cloned().unwrap_or_default();
    output.insert("rows".into(), Value::Array(shown));
    output.insert("truncated".into(), json!(rows.len() as f64 > max_rows));
    output.insert("totalCount".into(), json!(rows.len()));
    let run = at(Some(&opt), &["eosRun"]).filter(|r| truthy(Some(r)));
    let last_dur = run.and_then(|r| r.get("lastDurationS")).map_or(f64::NAN, |v| to_number(Some(v)));
    let now = ctx.clock.now_ms() as f64;
    // Ende der lückenlosen Preisprognose (Node `horizonHintFor`: feste Preise aus `state.epex.data` + Ausblick), über
    // den Preis-Port.
    let epex = ctx.state.get(dvhub_core::Slice::Epex);
    let outlook_end = ctx.ports.price_outlook.get().horizon_outlook_end_ms(epex.get("data"), now);
    let horizon = crate::eos_horizon_hint::horizon_hint_for(&cfg, Some(&opt), outlook_end, now);
    let mut out = json!({
        "ok": true, "available": true, "reason": null,
        "output": output,
        "plan": {"fetchedAt": crate::jsv::iso(at_ms), "current": true},
        "priceBasis": crate::eos_forecast_bridge::eos_plan_feed_in_basis(Some(&opt), &cfg, generated_ms, last_dur * 1000.0),
        "control": control,
        "priceTail": public_price_tail(opt.get("eosPriceTail")),
        "run": eos_run_stats(run),
        "runHint": crate::eos_run_hint::eos_slow_run_hint(run, &cfg),
        "horizonHint": horizon,
    });
    if ohm {
        out["ohmNotice"] = ohm_notice(Some(&state));
    }
    out["eos"] = json!({"status": status["status"], "push": status["push"]});
    out["remote"] = Value::Null;
    out
}

async fn eos_plan(req: Request, ctx: Ctx) -> Response {
    let rows = query(&req, "rows");
    json(StatusCode::OK, &eos_plan_body(&ctx, rows.as_deref()).await)
}

/// Node `POST /api/eos/sync-from-dvhub`. Im Prozess ist die Fassung immer bekannt (OHMRAKEL42, A-P09-15): es gilt
/// allein der normale Abgleich (`syncOhm`).
async fn sync_from_dvhub(ctx: Ctx) -> Response {
    let Some(eos) = lookup(&ctx).and_then(|s| s.eos_service()) else {
        return json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": "eos_sync_unavailable"}));
    };
    eos.sync.invalidate_sent_config();
    let r = eos.config_sync();
    let mut results = Map::new();
    for s in r.get("applied").and_then(Value::as_array).into_iter().flatten() {
        results.insert(to_js_string(Some(s)), json!({"ok": true}));
    }
    for (s, e) in r.get("errors").and_then(Value::as_object).into_iter().flatten() {
        results.insert(s.clone(), json!({"ok": false, "error": e}));
    }
    let ok = r.get("ok") == Some(&Value::Bool(true));
    let code = if ok { StatusCode::OK } else { StatusCode::MULTI_STATUS };
    json(code, &json!({"ok": ok, "results": results, "ohmrakel42": true}))
}

async fn dveos_get(ctx: Ctx) -> Response {
    let cfg = ctx.config.effective();
    let opt = cfg.get("optimizer").cloned().unwrap_or(json!({}));
    let primary = match opt.get("primarySource") {
        Some(v) if truthy(Some(v)) => v.clone(),
        _ => json!("internal"),
    };
    let enabled = crate::eos_service::eos_proxy_enabled(&cfg);
    let monitor = monitor_status(&ctx);
    let reachable = enabled && monitor["reachable"] == Value::Bool(true);
    let url = match at(Some(&opt), &["eosProxy", "url"]) {
        Some(v) if truthy(Some(v)) => v.clone(),
        _ => json!(""),
    };
    let p = primary.as_str().unwrap_or("");
    let mode = if at(Some(&opt), &["eosProxy", "mode"]).and_then(Value::as_str) == Some("local-native") { "local-native" } else { "local" };
    json(
        StatusCode::OK,
        &json!({
            "ok": true, "enabled": enabled, "primarySource": primary,
            "active": enabled && (p == "eos" || p == "best"),
            "url": url, "mode": mode, "remote": null, "reachable": reachable,
            "monitor": monitor, "eosdashUrl": "/eosdash/",
        }),
    )
}

/// Node `POST /api/integrations/dveos` (gleiche SSRF-Regel wie das Speichern: http nur RFC1918/Loopback, https überall).
async fn dveos_post(req: Request, ctx: Ctx) -> Response {
    let actor = actor_of(&actor_context(&req));
    let Ok(body) = parse_body(req).await else {
        return json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "invalid json"}));
    };
    let Some(raw_url) = body.get("url").and_then(Value::as_str).filter(|_| body.is_object()) else {
        return json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "url required"}));
    };
    let trimmed = raw_url.trim().trim_end_matches('/');
    let candidate: String = trimmed.encode_utf16().take(512).collect::<Vec<u16>>().pipe(|u| String::from_utf16_lossy(&u));
    // S13-Planer P2: Adressen mit Benutzername/Passwort lehnt die Route ab (sie stünden im Ereignisspeicher). Node nimmt sie an.
    let ok = dvhub_core::wurl::parse(&candidate).is_some_and(|u| {
        u.username.is_empty()
            && u.password.is_empty()
            && (u.scheme == "https"
                || (u.scheme == "http"
                    && (dvhub_core::host_address::is_private_or_loopback_host(&u.hostname) || u.hostname == "localhost")))
    });
    if !ok {
        return json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "invalid_eos_proxy_url"}));
    }
    // Lesen, Zusammenführen, Speichern und Veröffentlichen unter der gemeinsamen Sperre (Befund V-API1).
    ctx.config.clone().with_edit_lock(dveos_save(ctx, actor, candidate)).await
}

async fn dveos_save(ctx: Ctx, actor: Actor, candidate: String) -> Response {
    let raw = ctx.config.current().raw_config.clone();
    let mut next = if raw.is_object() { raw } else { json!({}) };
    if !next.get("optimizer").is_some_and(Value::is_object) {
        next["optimizer"] = json!({});
    }
    if !next["optimizer"].get("eosProxy").is_some_and(Value::is_object) {
        next["optimizer"]["eosProxy"] = json!({});
    }
    next["optimizer"]["eosProxy"]["url"] = json!(candidate);
    if let Err(e) = ctx.ports.config_writer.get().save_and_apply(&ctx, next).await {
        ctx.events.push("dveos_url_save_error", json!({"error": e}), Severity::Info);
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": "save failed"}));
    }
    ctx.events.push_by("dveos_url_saved", json!({"url": candidate}), Severity::Info, actor);
    json(StatusCode::OK, &json!({"ok": true, "url": candidate}))
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}
impl<T> Pipe for T {}

/// Der interne EPEX-Abruf liefert Epoch-Millisekunden, ältere Integrationen ISO-Text.
fn epex_price_array(epex: &Value) -> Vec<Value> {
    if !truthy(epex.get("ok")) {
        return Vec::new();
    }
    let Some(data) = epex.get("data").and_then(Value::as_array) else { return Vec::new() };
    data.iter()
        .filter_map(|row| {
            let ts = row.get("ts").filter(|v| v.is_number() || v.is_string())?;
            let ms = dvhub_types::jsvalue::ts_of(Some(ts))?;
            let eur_mwh = row.get("eur_mwh")?.as_f64()?;
            Some(json!({
                "ts": row.get("ts").cloned().unwrap_or(Value::Null),
                "ts_iso": crate::jsv::iso(ms),
                "eur_mwh": eur_mwh,
                "eur_kwh": eur_mwh / 1000.0,
                "ct_kwh": row.get("ct_kwh").and_then(Value::as_f64).unwrap_or(eur_mwh / 10.0),
            }))
        })
        .collect()
}

/// Node `eosState()`.
pub fn eos_state(ctx: &Ctx) -> Value {
    let cfg = ctx.config.effective();
    let now = crate::jsv::iso(ctx.clock.now_ms());
    let v = ctx.state.get(Slice::Victron);
    let m = ctx.state.get(Slice::Meter);
    let soc = num0(v.get("soc"));
    let grid_total = num0(m.get("grid_total_w"));
    let pos_import = cfg.get("gridPositiveMeans").and_then(Value::as_str) == Some("grid_import");
    let imp = (if pos_import { grid_total } else { -grid_total }).max(0.0);
    let exp = (if pos_import { -grid_total } else { grid_total }).max(0.0);
    let poll = to_number(cfg.get("meterPollMs")) / 1000.0;
    json!({
        "measurement": {
            "start_datetime": now,
            "interval": format!("{} seconds", dvhub_core::http::js_number(poll)),
            "battery_soc": [soc / 100.0],
            "battery_power": [num0(v.get("batteryPowerW"))],
            "grid_import_w": [imp], "grid_export_w": [exp],
            "pv_power": [num0(v.get("pvTotalW"))],
            "load_power": [num0(v.get("selfConsumptionW"))],
            "power_l1_w": [num0(m.get("grid_l1_w"))], "power_l2_w": [num0(m.get("grid_l2_w"))], "power_l3_w": [num0(m.get("grid_l3_w"))],
        },
        "system": {
            "timestamp": now, "soc_pct": soc,
            "battery_power_w": num0(v.get("batteryPowerW")), "pv_total_w": num0(v.get("pvTotalW")),
            "grid_total_w": grid_total, "grid_import_w": imp, "grid_export_w": exp,
            "grid_setpoint_w": num0(v.get("gridSetpointW")), "min_soc_pct": num0(v.get("minSocPct")),
            "self_consumption_w": num0(v.get("selfConsumptionW")),
        },
        "prices": epex_price_array(&ctx.state.get(Slice::Epex)),
    })
}

/// Node `emhassState()`.
pub fn emhass_state(ctx: &Ctx) -> Value {
    let v = ctx.state.get(Slice::Victron);
    let m = ctx.state.get(Slice::Meter);
    let prices = epex_price_array(&ctx.state.get(Slice::Epex));
    let eur: Vec<Value> = prices.iter().map(|p| p["eur_kwh"].clone()).collect();
    json!({
        "soc_init": num0(v.get("soc")) / 100.0,
        "battery_power_w": num0(v.get("batteryPowerW")),
        "pv_power_w": num0(v.get("pvTotalW")),
        "load_power_w": num0(v.get("selfConsumptionW")),
        "grid_power_w": num0(m.get("grid_total_w")),
        "load_cost_forecast": eur,
        "price_timestamps": prices.iter().map(|p| p["ts_iso"].clone()).collect::<Vec<_>>(),
        "prod_price_forecast": eur,
        "timestamp": crate::jsv::iso(ctx.clock.now_ms()),
        "grid_setpoint_w": num0(v.get("gridSetpointW")),
        "min_soc_pct": num0(v.get("minSocPct")),
    })
}

/// Node `controlFailureStatus(result)` (`routes-api.js`; Kopie aus `dvhub-kern::commands`, A-P09-11).
pub fn control_failure_status(result: &Value) -> u16 {
    let e = match result.get("error") {
        None | Some(Value::Null) => String::new(),
        Some(v) => to_js_string(Some(v)),
    };
    if result.get("blocked") == Some(&Value::Bool(true)) || e == "emergency_stop_active" {
        return 409;
    }
    if e.starts_with("Schreibzugriff im Lese-Modus") || e == "write target not enabled in config" || e.starts_with("unsafe address 0") {
        return 409;
    }
    if e == "grid_charge_not_allowed" || e == "grid_discharge_not_allowed" || e == "dv_control_disabled" {
        return 403;
    }
    if ["value_", "charge_current_", "max_discharge_", "feed_excess_", "minsoc_"].iter().any(|p| e.starts_with(p)) {
        return 400;
    }
    if e.starts_with("sunspec address not resolved") {
        return 503;
    }
    502
}

/// Node `POST /api/integration/{eos,emhass}/apply`: Stellwerte über `applyControlTarget` (Kern, Bus `scheduler`,
/// derselbe Weg wie Plan-Regeln – Tor, Not-Halt, EEG-Sperre greifen dort).
async fn apply(req: Request, ctx: Ctx, optimizer: &'static str) -> Response {
    let body = match parse_body(req).await {
        Ok(b) => b,
        Err(413) => return json(StatusCode::PAYLOAD_TOO_LARGE, &json!({"ok": false, "error": "body_too_large"})),
        Err(_) => return json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "invalid_json_body"})),
    };
    let source = format!("{optimizer}_optimization");
    let mut results: Vec<Value> = Vec::new();
    for target in ["gridSetpointW", "chargeCurrentA", "minSocPct"] {
        let Some(v) = body.get(target) else { continue };
        let n = to_number(Some(v));
        if !n.is_finite() {
            continue;
        }
        let cmd = dvhub_core::Command::new(
            "apply_control_target",
            json!({"target": target, "value": n, "source": source}),
            dvhub_core::bus::CommandOrigin::Internal("P09"),
        );
        let r = match ctx.bus.call(crate::optimizer::SCHEDULER_TARGET, cmd, std::time::Duration::from_secs(30)).await {
            Ok(v) => v,
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        };
        results.push(r);
    }
    ctx.events.push(&format!("{optimizer}_apply"), json!({"targets": results.len(), "body": body}), Severity::Info);
    crate::optimizer::write_optimizer_run_safe(
        &ctx,
        crate::optimizer::build_optimizer_run_payload(optimizer, &body, &format!("{optimizer}_apply"), ctx.clock.now_ms()),
    );
    let failed = results.iter().find(|r| r.get("ok") != Some(&Value::Bool(true)));
    let code = failed.map_or(200, control_failure_status);
    json(StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY), &json!({"ok": failed.is_none(), "results": results}))
}

async fn evcc_eos_get(ctx: Ctx) -> Response {
    let st = ctx.ports.evcc_bridge.get().status();
    if st.is_null() || !ctx.ports.evcc_bridge.get().available() {
        return json(StatusCode::OK, &json!({"enabled": false, "error": "eos-evcc bridge not initialised"}));
    }
    json(StatusCode::OK, &st)
}

async fn evcc_eos_apply(_req: Request, ctx: Ctx) -> Response {
    if !ctx.ports.evcc_bridge.get().available() {
        return json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": "eos-evcc bridge not initialised"}));
    }
    // Node: `result?.ok ? 200 : 409`, Protokoll `eos_evcc_apply`.
    let result = ctx.ports.evcc_bridge.get().apply().await;
    let ok = result.get("ok") == Some(&Value::Bool(true));
    let err = result.get("error").filter(|e| truthy(Some(e))).or_else(|| result.get("skipped").filter(|e| truthy(Some(e)))).cloned();
    ctx.events.push("eos_evcc_apply", json!({"ok": ok, "error": err.unwrap_or(Value::Null)}), Severity::Info);
    json(if ok { StatusCode::OK } else { StatusCode::CONFLICT }, &result)
}

/// Node `inspector.getEos({from, to})` (`services/forecast/inspector.js` 401–634) aus der Ablage im Prozess.
pub async fn inspector_eos(ctx: &Ctx, from: &str, to: &str) -> Value {
    let window = json!({"from": from, "to": to});
    let status = monitor_status(ctx);
    let available = status["reachable"] == Value::Bool(true);
    let opt = opt_state(ctx);
    let state = state_with(&opt);
    let ohm = is_ohm_state(Some(&state));
    let svc = lookup(ctx);
    let stored = svc.as_ref().and_then(|s| s.eos_service()).and_then(|e| e.stored_plan());
    let shown = svc.as_ref().and_then(|s| s.latest_solution.lock().unwrap_or_else(PoisonError::into_inner).clone());
    if !available {
        if status["enabled"] != Value::Bool(true) {
            return json!({"available": false, "reason": "eos_off", "window": window});
        }
        if stored.is_none() && shown.is_none() {
            let mut out = json!({"available": false, "reason": "eos_not_answering", "window": window, "restart": null});
            if ohm {
                out["ohmNotice"] = ohm_notice(Some(&state));
            }
            return out;
        }
    }
    let forecast = ctx.ports.forecast.get().forecast_response().await;
    let last_push = opt.get("lastEosPush").filter(|p| truthy(Some(p)));
    let (push_ok, push_error) = match last_push {
        Some(p) => {
            let ok = p.get("ok") == Some(&Value::Bool(true));
            let err = match p.get("error") {
                Some(e) if truthy(Some(e)) => e.clone(),
                _ => Value::Null,
            };
            (ok, if ok { Value::Null } else { err })
        }
        None => (false, json!("seit dem Start noch keine Übertragung")),
    };
    let (pull_ok, pull_rows, pull_error) = match &stored {
        Some(p) => (true, p.schedule.clone(), Value::Null),
        None => (false, Vec::new(), json!("noch kein EOS-Plan übernommen")),
    };
    let pull_slots: Vec<Value> = pull_rows.iter().map(pull_slot).collect();
    let slots_of = |sec: Option<&Value>| -> Vec<Value> {
        match sec {
            Some(Value::Array(a)) => a.clone(),
            Some(v) => v.get("slots").and_then(Value::as_array).cloned().unwrap_or_default(),
            None => Vec::new(),
        }
    };
    const PREVIEW: usize = 200;
    let preview = |sec: Option<&Value>, unit: &str, f: &dyn Fn(&Value) -> f64| -> Value {
        let all = slots_of(sec);
        let rows: Vec<Value> = all
            .iter()
            .take(PREVIEW)
            .filter(|s| truthy(Some(s)))
            .filter_map(|s| {
                let ts = s.get("ts").filter(|v| !v.is_null()).or(s.get("start"));
                let ms = match ts {
                    Some(Value::Number(n)) => n.as_f64(),
                    Some(Value::String(t)) => crate::jsdate::date_parse(t).map(|x| x as f64),
                    Some(Value::Null) | None => ts.is_some_and(Value::is_null).then_some(0.0),
                    Some(other) => crate::jsdate::date_parse(&to_js_string(Some(other))).map(|x| x as f64),
                }?;
                (ms.is_finite() && ms.abs() <= 8.64e15).then(|| json!({"ts_utc": crate::jsv::iso(ms as i64), "value": f(s)}))
            })
            .collect();
        json!({"rows": rows, "unit": unit, "truncated": all.len() > PREVIEW, "totalCount": all.len()})
    };
    let watts = |s: &Value| -> f64 {
        let v = if s.get("watts").is_some_and(|x| !x.is_null()) {
            s.get("watts")
        } else if s.get("powerW").is_some_and(|x| !x.is_null()) {
            s.get("powerW")
        } else {
            None
        };
        let n = v.map_or(0.0, |x| to_number(Some(x)));
        if n.is_nan() { 0.0 } else { n }
    };
    let price = |s: &Value| -> f64 {
        let pick = |k: &str| s.get(k).filter(|x| !x.is_null()).map(|x| to_number(Some(x)));
        let n = pick("importCtKwh").or_else(|| pick("ctKwh")).unwrap_or(0.0);
        if n.is_nan() || n == 0.0 { 0.0 } else { n }
    };
    let (summary, providers) = match &forecast {
        Some(f) => (
            json!({"pvSlotCount": slots_of(f.get("pv")).len(), "loadSlotCount": slots_of(f.get("load")).len(),
                   "priceSlotCount": slots_of(f.get("price")).len()}),
            json!({"pv": preview(f.get("pv"), "W", &watts), "load": preview(f.get("load"), "W", &watts),
                   "price": preview(f.get("price"), "ct/kWh", &price)}),
        ),
        None => (
            json!({"pvSlotCount": 0, "loadSlotCount": 0, "priceSlotCount": 0}),
            json!({"pv": {"rows": [], "unit": "W", "truncated": false, "totalCount": 0},
                   "load": {"rows": [], "unit": "W", "truncated": false, "totalCount": 0},
                   "price": {"rows": [], "unit": "ct/kWh", "truncated": false, "totalCount": 0}}),
        ),
    };
    let is_404 = |v: &Value| v.as_str().is_some_and(|s| s.contains("HTTP 404"));
    let not_configured = !push_ok && !pull_ok && is_404(&push_error) && (pull_error.is_null() || is_404(&pull_error));
    let cfg = ctx.config.effective();
    let run = opt.get("eosRun").filter(|r| truthy(Some(r)));
    let r = |k: &str| run.and_then(|r| r.get(k));
    let mut out = json!({
        "available": true,
        "reason": if not_configured { json!("eos_not_configured") } else { Value::Null },
        "window": window,
        "push": {"ok": push_ok, "payloadSummary": summary, "providers": providers, "error": push_error,
                 "at": last_push.map_or(Value::Null, |p| iso_of(p.get("at")))},
        "pull": {"ok": pull_ok, "slots": pull_slots, "error": pull_error, "at": stored.as_ref().map_or(Value::Null, |p| iso_or_null(Some(p.at)))},
        "eos": {"status": status["status"], "solutionAt": shown.as_ref().map_or(Value::Null, |(_, t)| iso_or_null(Some(*t as f64)))},
        "run": {
            "inFlight": r("inFlight") == Some(&Value::Bool(true)),
            "startedAt": iso_of(r("startedAt")), "lastDoneAt": iso_of(r("lastDoneAt")),
            "lastError": match r("lastError") { Some(e) if truthy(Some(e)) => e.clone(), _ => Value::Null },
            "lastErrorAt": iso_of(r("lastErrorAt")), "nextAt": iso_of(r("nextAt")),
        },
        "restart": null,
    });
    if ohm {
        out["ohmNotice"] = ohm_notice(Some(&state));
    }
    out["output"] = shown.map_or(Value::Null, |(d, _)| if truthy(Some(&d)) { d } else { Value::Null });
    out["operator"] = json!({"allowGridCharge": at(Some(&cfg), &["optimizer", "allowGridCharge"]) == Some(&Value::Bool(true))});
    // Reserve-Gates des Python-Drop-ins gibt es mit dem Kern im Prozess nicht (Node ohne Drop-in-Ordner).
    out["reserve"] = json!({"available": false, "reason": "dropin_dir_unreadable: ENOENT"});
    out["meta"] = json!({"source": "store", "previewLimit": PREVIEW});
    out
}

/// Node `pullSlots`-Abbildung einer Planzeile.
fn pull_slot(s: &Value) -> Value {
    let ts_utc = if let Some(t) = s.get("ts_utc").and_then(Value::as_str) {
        json!(t)
    } else if let Some(t) = s.get("start").and_then(Value::as_str) {
        json!(t)
    } else {
        let ms = s.get("ts").and_then(Value::as_f64).or_else(|| s.get("start").and_then(Value::as_f64));
        iso_or_null(ms)
    };
    let p = if s.get("powerW").is_some_and(|v| !v.is_null()) {
        to_number(s.get("powerW"))
    } else if s.get("planPowerW").is_some_and(|v| !v.is_null()) {
        to_number(s.get("planPowerW"))
    } else {
        0.0
    };
    let action = match s.get("action").filter(|a| truthy(Some(a))).or(s.get("planAction").filter(|a| truthy(Some(a)))) {
        Some(a) => a.clone(),
        None if p > 50.0 => json!("charge"),
        None if p < -50.0 => json!("discharge"),
        None => json!("idle"),
    };
    json!({"ts_utc": ts_utc, "planAction": action, "planPowerW": if p.is_finite() { p } else { 0.0 }})
}

/// Node `GET /api/eos/remote/debug` (routes-api.js:7329–7345, A-P09-5): Diagnosepaket des Fernrechendienstes.
/// Ohne Port 404 `eos_remote_off` (Node 7331; Default ohne Fernrechendienst, A-P09-4), Port ohne Paket 404
/// `no_debug_bundle` (Node 7333), sonst 200 als JSON-Anhang `eos-diagnose-<safeId>.json` mit
/// `Cache-Control: no-store`; `safeId` (Node: `String(b.jobId ?? '').replace(/[^A-Za-z0-9_-]/g, '')`) strippt
/// bei `jobId` alles außer `[A-Za-z0-9_-]`. Der Port kommt aus [`crate::eos_remote_debug`].
async fn remote_debug(_req: Request, ctx: Ctx) -> Response {
    let Some(port) = crate::eos_remote_debug::debug_bundle_port(&ctx) else {
        // Node 7331: `if (!ctx.eosRemote?.fetchDebugBundle) return json(res, 404, { ok: false, error: 'eos_remote_off' });`
        return json(StatusCode::NOT_FOUND, &json!({"ok": false, "error": "eos_remote_off"}));
    };
    let Some(b) = port() else {
        // Node 7333: `const b = await ctx.eosRemote.fetchDebugBundle(); if (!b) return json(res, 404, { ok: false, error: 'no_debug_bundle' });`
        return json(StatusCode::NOT_FOUND, &json!({"ok": false, "error": "no_debug_bundle"}));
    };
    let job = b.get("jobId").filter(|v| !v.is_null()).map(|v| crate::jsv::to_js_string(Some(v))).unwrap_or_default();
    let safe: String = job.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    let mut resp = json(StatusCode::OK, &b);
    // Node 7336–7345: `Content-Disposition: attachment; filename="eos-diagnose-${safeId}.json"`, `Cache-Control: no-store`.
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"eos-diagnose-{safe}.json\"")) {
        resp.headers_mut().insert(http::header::CONTENT_DISPOSITION, v);
    }
    resp.headers_mut().insert(http::header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// `optimizer.eosCompareEnabled`: nur ein echtes `true` zählt.
pub(crate) fn compare_enabled(cfg: &Value) -> bool {
    at(Some(cfg), &["optimizer", "eosCompareEnabled"]) == Some(&Value::Bool(true))
}

/// `GET /api/eos/vergleichspaket` (nur Rust, docs/EOS-VERGLEICH.md): Eingaben und Ergebnis des letzten OHMRAKEL-Laufs für den
/// Dienst `tools/eos-vergleich`; mit `?kennung=` des schon bekannten Pakets nur dessen Ergebnis. Nur mit Token, auch
/// aus dem Heimnetz: Verbrauch, Ladestände und Abfahrtszeiten stehen darin.
async fn compare_packet(req: Request, ctx: Ctx) -> Response {
    let engine = lookup(&ctx).and_then(|s| s.engine.lock().unwrap_or_else(PoisonError::into_inner).clone());
    let on = compare_enabled(&ctx.config.effective());
    if let Some(e) = &engine {
        // Der Schalter wirkt sonst erst mit dem nächsten Abgleich; hier gilt er sofort in beide Richtungen.
        e.set_compare(on);
    }
    let (status, body) = if !on {
        let hint = "Der EOS-Vergleich ist aus. Einschalten: Einstellungen, EOS-Optimierung, „EOS-Vergleich: Rechenpaket bereithalten“ (optimizer.eosCompareEnabled).";
        (StatusCode::CONFLICT, json!({"ok": false, "error": "eos_compare_disabled", "detail": hint}))
    } else if let Some(Value::Object(packet)) = engine.and_then(|e| e.compare_packet(query(&req, "kennung").as_deref())) {
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.extend(packet);
        (StatusCode::OK, Value::Object(out))
    } else {
        (StatusCode::OK, json!({"ok": true, "paket": null, "hinweis": "Seit dem Einschalten gab es noch keinen EOS-Lauf."}))
    };
    let mut resp = json(status, &body);
    resp.headers_mut().insert(http::header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn inspector_eos_route(req: Request, ctx: Ctx) -> Response {
    let (from, to) = (query(&req, "from"), query(&req, "to"));
    let parsed = |s: &Option<String>| s.as_deref().filter(|s| !s.is_empty()).and_then(crate::jsdate::date_parse);
    let (Some(f), Some(t)) = (parsed(&from), parsed(&to)) else {
        return json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "invalid_window"}));
    };
    let span = t - f;
    if !(0..=7 * 86_400_000).contains(&span) {
        return json(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "invalid_window"}));
    }
    let payload = inspector_eos(&ctx, from.as_deref().unwrap_or(""), to.as_deref().unwrap_or("")).await;
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    if let Value::Object(m) = payload {
        out.extend(m);
    }
    json(StatusCode::OK, &Value::Object(out))
}

/// Node `POST /api/eos/restart` (routes-api.js:6059–6075, A-P09-6): Neustart des prozess-internen Optimierers.
/// Ohne Baustein (kein `ctx.eosRestarter`, hier: kein Eintrag/kein Engine-Port) 503 `eos_restart_unavailable`
/// (Node 6061), `!canRestart` 409 `reason` + `restart` (Node 6063), `restarting` 202 `alreadyRunning` (Node
/// 6064), manueller Minutengang 60 s → 429 `too_soon`, sonst 502 (Node 6069–6071), Erfolg 202
/// `{ok:true, accepted:true, restart: status()}` (Node 6074). Der Zustand kommt aus [`crate::eos_restart`].
async fn eos_restart_post(_req: Request, ctx: Ctx) -> Response {
    let Some(ctl) = crate::eos_restart::restart_ctl(&ctx) else {
        // Node 6061: `if (!ctx.eosRestarter) return json(res, 503, { ok: false, error: 'eos_restart_unavailable' });`
        return json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": "eos_restart_unavailable"}));
    };
    let st = ctl.status(&ctx);
    if st.get("canRestart") != Some(&json!(true)) {
        // Node 6063: `if (!st.canRestart) return json(res, 409, { ok: false, error: st.reason, restart: st });`
        let error = st.get("reason").cloned().unwrap_or_default();
        return json(StatusCode::CONFLICT, &json!({"ok": false, "error": error, "restart": st}));
    }
    if st.get("restarting") == Some(&json!(true)) {
        // Node 6064: `if (st.restarting) return json(res, 202, { ok: true, accepted: true, alreadyRunning: true, restart: st });`
        return json(StatusCode::ACCEPTED, &json!({"ok": true, "accepted": true, "alreadyRunning": true, "restart": st}));
    }
    // Node 6065: `const pending = ctx.eosRestarter.restart({ via: 'ui', actor: actorContext(req) });` — abgewiesene
    // oder gescheiterte Aufrufe meldet die Route direkt (Node 6067–6072: `too_soon` → 429, sonst 502); der
    // Neustart selbst läuft im Hintergrund (Prozess-Adaptation der 50-ms-`Promise.race`: die Prüfung ist
    // synchron, der Lauf nicht).
    match ctl.restart(&ctx, "ui") {
        Ok(_) => json(StatusCode::ACCEPTED, &json!({"ok": true, "accepted": true, "restart": ctl.status(&ctx)})),
        Err(error) => {
            let code = if error == "too_soon" { StatusCode::TOO_MANY_REQUESTS } else { StatusCode::BAD_GATEWAY };
            json(code, &json!({"ok": false, "error": error, "detail": Value::Null, "restart": ctl.status(&ctx)}))
        }
    }
}

/// Node `GET /api/eos/restart-request` (routes-api.js:7250–7254, A-P09-7): die von `POST /api/eos/restart`
/// abgelegte Neustart-Anforderung dem Loopback-Wächter melden. Ohne Baustein 200 `{ok:true, requestedAt:null}`
/// (Node 7252). Node gibt `?boot=` an `helperPoll` weiter (7253); nur eine Abfrage mit finiter `boot >=
/// requestedAt` schließt die Anforderung ab (eos-restarter.js:182), siehe [`crate::eos_restart_request`].
async fn eos_restart_request_get(req: Request, ctx: Ctx) -> Response {
    // Node 7253: `helperPoll({ boot: url.searchParams.get('boot') })`.
    json(StatusCode::OK, &crate::eos_restart_request::helper_poll(&ctx, query(&req, "boot").as_deref()))
}

/// Node `POST /api/eos/solution-ready` (routes-api.js:7259–7266, A-P09-8): die Loopback-Meldung „Lösung fertig“.
/// Den Loopback-Check erzwingt der Authorizer (`dvhub-api`) über [`AuthClass::Loopback`] (Node 7260: `isLoopbackRequest`
/// → 403 `loopback_only`); der Body wird wie Nodes `req.resume()` (7261) verworfen. Ohne Baustein/Engine-Port
/// 503 `eos_monitor_unavailable` (Node 7263); sonst stößt die Lösungs-Prüfung im Hintergrund an (Node:
/// `.catch(() => {})`) und die Antwort ist 204 ohne Body (Node 7265–7266) — siehe [`crate::eos_solution_ready`].
async fn eos_solution_ready_post(req: Request, ctx: Ctx) -> Response {
    // Node 7261: `req.resume();` — der Body wird verworfen (analog: ungelesen verwerfen).
    let (_parts, body) = req.into_parts();
    drop(body);
    if !crate::eos_solution_ready::notify(&ctx) {
        // Node 7263: `if (!ctx.eosMonitor?.notifySolutionReady) return json(res, 503, { ok: false, error: 'eos_monitor_unavailable' });`
        return json(StatusCode::SERVICE_UNAVAILABLE, &json!({"ok": false, "error": "eos_monitor_unavailable"}));
    }
    // Node 7265–7266: `ctx.eosMonitor.notifySolutionReady().catch(() => {}); res.writeHead(204); res.end();`
    let mut r = Response::new(axum::body::Body::empty());
    *r.status_mut() = StatusCode::NO_CONTENT;
    r
}

/// Die Routen dieses Crates.
pub fn all() -> Vec<RouteDef> {
    vec![
        // --- Teil 1: entfallene Bausteine (A-P09-4) ---
        // Node routes-api.js:7250–7254 (A-P09-7): echter Handshake-Vertrag — die von `POST /api/eos/restart`
        // abgelegte Neustart-Anforderung melden und `?boot=` auswerten (`eos_restart_request`); ohne Baustein
        // bleibt die Antwort `{ok:true, requestedAt:null}` (Node 7252).
        route_with(Method::GET, "/api/eos/restart-request", AuthClass::Loopback, eos_restart_request_get),
        // Node routes-api.js:6059–6075 (A-P09-6): echter Handler gegen den prozess-internen Optimierer
        // (`eos_restart`); der 503-Zweig `eos_restart_unavailable` bleibt der Fall „kein Baustein/kein Engine-Port“.
        route(Method::POST, "/api/eos/restart", eos_restart_post),
        // Node routes-api.js:7329–7345 (A-P09-5): echter Handler mit dem Diagnosepaket-Port (`eos_remote_debug`);
        // ohne Port bleibt der Paritäts-Zweig 404 `eos_remote_off` der Default.
        route(Method::GET, "/api/eos/remote/debug", remote_debug),
        // Node routes-api.js:7259–7266 (A-P09-8): echter Handler mit dem Lösungs-Melde-Baustein
        // (`eos_solution_ready`); der 503-Zweig `eos_monitor_unavailable` bleibt der Fall „kein Baustein/kein
        // Engine-Port“.
        route_with(Method::POST, "/api/eos/solution-ready", AuthClass::Loopback, eos_solution_ready_post),
        // --- Teil 7 ---
        route(Method::GET, "/api/optimizer/status", |_r, c| optimizer_status(c)).lan_group("status"),
        route(Method::GET, "/api/optimizer/runs/latest", runs_latest),
        route(Method::GET, "/api/eos/status", |_r, c| eos_status(c)).lan_group("status"),
        route(Method::GET, "/api/eos/plan", eos_plan).lan_group("status").pro("forecast-inspector-eos"),
        route_with(Method::GET, "/api/eos/vergleichspaket", AuthClass::TokenOnly, compare_packet),
        route(Method::POST, "/api/eos/sync-from-dvhub", |_r, c| sync_from_dvhub(c)),
        route(Method::GET, "/api/integrations/dveos", |_r, c| dveos_get(c)),
        route(Method::POST, "/api/integrations/dveos", dveos_post),
        route(Method::GET, "/api/integration/eos", |_r, c: Ctx| async move { json(StatusCode::OK, &eos_state(&c)) })
            .lan_group("integrations"),
        route(Method::GET, "/api/integration/emhass", |_r, c: Ctx| async move { json(StatusCode::OK, &emhass_state(&c)) })
            .lan_group("integrations"),
        route(Method::POST, "/api/integration/eos/apply", |r, c| apply(r, c, "eos")),
        route(Method::POST, "/api/integration/emhass/apply", |r, c| apply(r, c, "emhass")),
        route(Method::GET, "/api/integration/evcc/eos", |_r, c| evcc_eos_get(c)).lan_group("integrations"),
        route(Method::POST, "/api/integration/evcc/eos/apply", evcc_eos_apply).pro("eos"),
        route(Method::GET, "/api/forecast/inspector/eos", inspector_eos_route).lan_group("forecast").pro("forecast-inspector-eos"),
        route(Method::GET, "/api/forecast/inspector/optimizer-cold", |_r, c| optimizer_cold(c)).lan_group("forecast"),
    ]
}

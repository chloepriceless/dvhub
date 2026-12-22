//! Fern-Support-Paket (Node `services/support-bundle.js` @84694cce, Route `routes-api.js:7496`): eine teilbare
//! Diagnose-Datei aus ausdrücklich übergebenen Quellen (Version, System, Migrationen, Protokoll-Ring, Audit,
//! geschwärzte Config, Gesundheit). Zwei Schwärzungs-Schichten wie Node: `redactConfig` für bekannte
//! Geheimnis-Pfade, danach `scrubDeep` über alles Freitext-Artige.
//!
//! **Sicherheit:** Die Schwärzung liegt in `dvhub_core::config_redaction` (eine Quelle für
//! `dvhub-api`/`dvhub-ops`/`dvhub-mobile`); dieses Modul ruft sie direkt. Das Paket geht nie ungeschwärzt hinaus (kein Schwärzer-Slot, kein
//! 503-Weg).

use crate::web::{actor_context, json_res, log_row, push_log_by};
use async_trait::async_trait;
use dvhub_config::js::{num, string_to_number, to_js_string, to_number, truthy};
use dvhub_core::Ctx;
use dvhub_core::config_redaction::{redact_config_for_bundle, scrub_deep, scrub_text};
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::Method;
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock, RwLock};

/// Node `SUPPORT_BUNDLE_VERSION`.
pub const SUPPORT_BUNDLE_VERSION: i64 = 1;
const DEFAULT_MAX: f64 = 1000.0;

/// Quelle der dauerhaften Steuer-/Audit-Ereignisse (Node `ctx.telemetryStore.listControlEvents({ limit })`).
#[async_trait]
pub trait AuditSource: Send + Sync {
    async fn list_control_events(&self, limit: usize) -> Result<Vec<Value>, String>;
}

fn audit_slot() -> &'static RwLock<Option<Arc<dyn AuditSource>>> {
    static S: OnceLock<RwLock<Option<Arc<dyn AuditSource>>>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(None))
}

/// Audit-Quelle setzen (`serve`).
pub fn set_audit_source(a: Arc<dyn AuditSource>) {
    *audit_slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(a);
}
fn audit_source() -> Option<Arc<dyn AuditSource>> {
    audit_slot().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// `a ?? b` für JSON (fehlend oder `null` → `b`).
fn nn(v: Option<&Value>) -> Option<&Value> {
    v.filter(|x| !x.is_null())
}

/// JS `Date.parse(String(t))` bzw. die Zahl selbst; nicht endlich → `None`.
fn js_ms(t: &Value) -> Option<f64> {
    let ms = match t {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => crate::jsdate::date_parse(s)? as f64,
        other => crate::jsdate::date_parse(&to_js_string(Some(other)))? as f64,
    };
    ms.is_finite().then_some(ms)
}

/// Node `tsOf(entry)`: `entry && (entry.ts ?? entry.at ?? entry.timestamp)`.
fn ts_of(entry: &Value) -> Option<f64> {
    if !truthy(Some(entry)) {
        // `entry && …` liefert den falschen Wert selbst: `0` ist eine Zahl, `""`/`false` ergeben NaN.
        return match entry {
            Value::Null => None,
            v => js_ms(v),
        };
    }
    let t = match entry {
        Value::Object(m) => nn(m.get("ts")).or_else(|| nn(m.get("at"))).or_else(|| nn(m.get("timestamp")))?,
        _ => return None,
    };
    js_ms(t)
}

/// `rows.length > max ? rows.slice(-max) : rows` mit JS-Zahlenregeln (`max` wie übergeben).
fn cap(rows: Vec<Value>, max: &Value) -> Vec<Value> {
    let m = to_number(Some(max));
    let len = rows.len();
    // NaN vergleicht nie größer (JS `len > NaN` ist false).
    if (len as f64).partial_cmp(&m) != Some(std::cmp::Ordering::Greater) {
        return rows;
    }
    // slice(-max): ToIntegerOrInfinity(-m); negativ → vom Ende, sonst ab dieser Stelle.
    let rel = (-m).trunc();
    let start = if rel < 0.0 { (len as f64 + rel).max(0.0) } else { rel.min(len as f64) };
    rows.into_iter().skip(start as usize).collect()
}

/// Node `selectAndScrub(entries, { max, sinceMs, nowMs })`.
fn select_and_scrub(entries: Option<&Value>, max: &Value, since_ms: Option<&Value>, now_ms: f64) -> Value {
    let Some(Value::Array(all)) = entries else { return json!([]) };
    let mut rows: Vec<Value> = all.clone();
    if let Some(Value::Number(s)) = since_ms {
        let s = s.as_f64().unwrap_or(f64::NAN);
        if s.is_finite() && s > 0.0 && now_ms.is_finite() {
            let floor = now_ms - s;
            rows.retain(|e| ts_of(e).is_none_or(|t| t >= floor));
        }
    }
    scrub_deep(&Value::Array(cap(rows, max)))
}

/// Node `buildSupportBundle(sources, options)`; `now_ms` ersetzt `new Date()` (nur ohne `options.nowIso`).
pub fn build_support_bundle(sources: &Value, options: &Value, now_ms: i64) -> Value {
    let src = |k: &str| sources.get(k);
    let opt = |k: &str| options.get(k);
    let max_log = opt("maxLogEntries").cloned().unwrap_or_else(|| num(DEFAULT_MAX));
    let max_audit = opt("maxAuditEntries").cloned().unwrap_or_else(|| num(DEFAULT_MAX));
    let since = opt("sinceMs").cloned().unwrap_or(Value::Null);
    let now_iso = opt("nowIso").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| Value::String(crate::jsdate::iso(now_ms)));
    let now_parsed = js_ms(&match &now_iso {
        Value::String(_) => now_iso.clone(),
        v => Value::String(to_js_string(Some(v))),
    })
    .unwrap_or(f64::NAN);

    let logs = select_and_scrub(src("logRing"), &max_log, Some(&since), now_parsed);
    let audit = select_and_scrub(src("auditEntries"), &max_audit, Some(&since), now_parsed);
    let config = match src("config") {
        Some(c) if truthy(Some(c)) => scrub_deep(&redact_config_for_bundle(c)),
        _ => Value::Null,
    };
    let count = |v: &Value| v.as_array().map_or(0, Vec::len);
    let window = if truthy(Some(&since)) { json!({ "sinceMs": since }) } else { json!({ "sinceMs": null }) };
    json!({
        "meta": {
            "bundleVersion": SUPPORT_BUNDLE_VERSION,
            "generatedAt": now_iso,
            "dvhubVersion": nn(src("version")).cloned().unwrap_or(Value::Null),
            "redaction": "allowlist-sources + redactConfig + scrubDeep",
            "counts": { "logs": count(&logs), "audit": count(&audit) },
            "window": window,
            "caps": { "maxLogEntries": max_log, "maxAuditEntries": max_audit },
        },
        "system": scrub_deep(nn(src("system")).unwrap_or(&json!({}))),
        "migrations": nn(src("migrations")).cloned().unwrap_or_else(|| json!({})),
        "health": scrub_deep(nn(src("health")).unwrap_or(&json!({}))),
        "config": config,
        "logs": logs,
        "audit": audit,
    })
}

/// Node `supportBundleFilename(nowIso, version)`.
pub fn support_bundle_filename(now_iso: &Value, version: &Value, now_ms: i64) -> String {
    let v: Value = match version {
        Value::Object(m) => m
            .get("version")
            .filter(|x| truthy(Some(x)))
            .or_else(|| m.get("versionLabel").filter(|x| truthy(Some(x))))
            .cloned()
            .unwrap_or_else(|| json!("")),
        Value::Array(_) => json!(""),
        other => other.clone(),
    };
    let v = if truthy(Some(&v)) { to_js_string(Some(&v)) } else { String::new() };
    let v = match v.chars().next() {
        Some('v' | 'V') => v[1..].to_string(),
        _ => v,
    };
    let stamp_src = if truthy(Some(now_iso)) { to_js_string(Some(now_iso)) } else { crate::jsdate::iso(now_ms) };
    let stamp = stamp_src.replace([':', '.'], "-").replacen('T', "_", 1).replacen('Z', "", 1);
    let suffix = if v.is_empty() {
        String::new()
    } else {
        let clean: String = scrub_text(&v).chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).collect();
        format!("_v{clean}")
    };
    format!("dvhub-support_{stamp}{suffix}.json")
}

/// `url.searchParams.get(key)` als JS-Zahl (`Number(null)` = 0).
fn query_number(q: &str, key: &str) -> f64 {
    crate::web::query_get(q, key).map_or(0.0, |s| string_to_number(&s))
}

/// Node `process.platform`/`process.arch` aus den Rust-Werten.
fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        o => o,
    }
}
fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        "powerpc64" => "ppc64",
        a => a,
    }
}

fn started() -> std::time::Instant {
    static S: OnceLock<std::time::Instant> = OnceLock::new();
    *S.get_or_init(std::time::Instant::now)
}

/// Zeitpunkt des Prozess-Starts merken (Node `process.uptime()`); `routes()` ruft das beim Aufbau.
pub fn mark_started() {
    let _ = started();
}

/// Node: nur mit `DV_ENABLE_SERVICE_ACTIONS=1` `systemctl is-active <dienst>`; Fehler/leer → `null`.
async fn service_active() -> Value {
    if std::env::var("DV_ENABLE_SERVICE_ACTIONS").ok().as_deref() != Some("1") {
        return Value::Null;
    }
    let s = crate::ops_control::ServiceSettings::from_env();
    let (cmd, args) = s.command_parts(&["is-active", &s.service_name]);
    match crate::exec::runner().run(&cmd, &args, 8_000).await {
        Ok(o) if !o.stdout.trim().is_empty() => Value::String(o.stdout.trim().to_string()),
        _ => Value::Null,
    }
}

/// `GET /api/support/bundle?sinceHours=&maxEntries=` (Node `routes-api.js:7496`).
async fn bundle_route(req: Request, c: Ctx) -> Response {
    let (parts, _) = req.into_parts();
    let actor = actor_context(&parts);
    let q = parts.uri.query().unwrap_or("");
    let mut opts = Map::new();
    let since_hours = query_number(q, "sinceHours");
    if since_hours.is_finite() && since_hours > 0.0 {
        opts.insert("sinceMs".into(), num(since_hours * 3600.0 * 1000.0));
    }
    let max_entries = query_number(q, "maxEntries");
    if max_entries.is_finite() && max_entries > 0.0 {
        opts.insert("maxLogEntries".into(), num(max_entries));
        opts.insert("maxAuditEntries".into(), num(max_entries));
    }
    // Audit best effort (Node: Fehler still, Ring ist die Hauptquelle). `limit: maxAuditEntries || 1000`.
    let mut audit = Vec::new();
    if let Some(a) = audit_source() {
        let limit = if max_entries.is_finite() && max_entries > 0.0 { max_entries } else { DEFAULT_MAX };
        if let Ok(rows) = a.list_control_events(limit.clamp(1.0, 1e9) as usize).await {
            audit = rows;
        }
    }
    let loaded = c.config.current();
    let raw = loaded.raw_config.clone();
    let eff = &loaded.effective_config;
    let transport =
        if eff.get("victron").and_then(|v| v.get("transport")).and_then(Value::as_str) == Some("mqtt") { "mqtt" } else { "modbus" };
    let tel = c.state.get(dvhub_core::Slice::Telemetry);
    let log_ring: Vec<Value> = c.events.recent(1000).iter().map(log_row).collect();
    let version = dvhub_core::app_version::app_version(&c.paths.public_dir);
    let sources = json!({
        "version": version,
        "system": {
            // Kein Node-Prozess: `node` bleibt leer (A-P16-31); die Version steht in `meta.dvhubVersion`.
            "node": null,
            "platform": node_platform(),
            "arch": node_arch(),
            "uptimeSec": started().elapsed().as_secs_f64().round(),
            "serviceActive": service_active().await,
            "transport": transport,
        },
        "migrations": { "configSchemaVersion": nn(raw.get("configSchemaVersion")).cloned().unwrap_or(Value::Null) },
        "logRing": log_ring,
        "auditEntries": audit,
        "config": raw,
        "health": {
            "configValid": loaded.exists && loaded.valid,
            "needsSetup": loaded.needs_setup,
            "telemetryEnabled": truthy(eff.get("telemetry").and_then(|t| t.get("enabled"))),
            "telemetryOk": truthy(tel.get("ok")),
        },
    });
    let now = c.clock.now_ms();
    let bundle = build_support_bundle(&sources, &Value::Object(opts), now);
    let meta = &bundle["meta"];
    push_log_by(
        &c,
        "support_bundle_generated",
        json!({ "logs": meta["counts"]["logs"], "audit": meta["counts"]["audit"], "window": meta["window"]["sinceMs"] }),
        &actor,
    );
    let fname = support_bundle_filename(&meta["generatedAt"], &meta["dvhubVersion"], now);
    let text = match serde_json::to_string_pretty(&bundle) {
        Ok(t) => t,
        Err(e) => {
            push_log_by(&c, "support_bundle_error", json!({ "error": e.to_string() }), &actor);
            return json_res(500, &json!({ "ok": false, "error": e.to_string() }));
        }
    };
    http::Response::builder()
        .status(200)
        .header("Content-Type", "application/json; charset=utf-8")
        .header("Content-Disposition", format!("attachment; filename=\"{fname}\""))
        .header("Cache-Control", "no-store")
        .body(axum::body::Body::from(text))
        .unwrap_or_else(|_| json_res(500, &json!({ "ok": false, "error": "response_build_failed" })))
}

/// Route dieses Moduls.
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    mark_started();
    vec![RouteDef::new(crate::PACKAGE, Method::GET, PathMatch::Exact("/api/support/bundle"), AuthClass::LanOrToken, handler(bundle_route))]
}

//! `services/ortsnetz/index.js` @84694cce + Routen `routes-api.js:5577–5627`: Netzspannung (L1–L3, Frequenz) mit
//! Standort an ortsnetz-auslastung.de melden – nur mit Einwilligung (`ortsnetz.enabled === true`), alle 5 min.
//!
//! Quelle ist die Scheibe `gridVoltage` (`dvhub-read`). Frische nach Wanduhr (`updatedAt`, 2 min), wie Node ohne Poller-Marke
//! (A-P16-18). PV-Tagesprognose aus `ctx.ports.forecast` (Node: VRM-Tagessumme, A-P16-18).

use crate::notifications::{OutPost, Poster};
use crate::web::{json_res, parse_body, push_log, push_log_by};
use dvhub_config::js::{num, to_number, truthy};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use dvhub_core::ports::market::ForecastKind;
use dvhub_core::state::Slice;
use http::Method;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub const ORTSNETZ_API_URL: &str = "https://www.ortsnetz-auslastung.de/v1/measurements";
pub const ORTSNETZ_INTERVAL: Duration = Duration::from_secs(300);
const FORECAST_TTL_MS: i64 = 3_600_000;
pub const GRID_VOLTAGE_MAX_AGE_MS: f64 = 120_000.0;

fn smartmeter_model(src: &str) -> &'static str {
    match src {
        "victron_modbus" | "victron_mqtt" => "Victron GX Netzzähler",
        "spine_http" => "SPiNE EnergyLink Netzzähler",
        _ => "Netzzähler",
    }
}

fn round(v: f64, d: i32) -> f64 {
    let f = 10f64.powi(d);
    dvhub_types::js::math_round(v * f) / f
}

/// Node `isNum(v)`: nicht null/undefined/'' und `Number(v)` endlich.
pub(crate) fn is_num(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) if s.is_empty() => false,
        Some(x) => to_number(Some(x)).is_finite(),
    }
}

/// Eingaben von [`build_payload`] (Node: Objekt-Parameter).
#[derive(Debug, Clone, Default)]
pub struct Measure {
    pub now_ms: i64,
    pub latitude: Option<Value>,
    pub longitude: Option<Value>,
    pub l1: Option<Value>,
    pub l2: Option<Value>,
    pub l3: Option<Value>,
    pub frequency_hz: Option<Value>,
    pub plant_kwp: Option<f64>,
    pub pv_forecast_kwh: Option<f64>,
    pub model: Option<String>,
    pub version: Option<String>,
}

/// Node `buildPayload(…)` → `Ok(payload)` oder `Err(reason)`.
pub fn build_payload(m: &Measure) -> Result<Value, &'static str> {
    let n = |v: &Option<Value>| to_number(v.as_ref());
    if !is_num(m.latitude.as_ref()) || !is_num(m.longitude.as_ref()) || n(&m.latitude).abs() > 90.0 || n(&m.longitude).abs() > 180.0 {
        return Err("location_missing");
    }
    let volts = [&m.l1, &m.l2, &m.l3];
    if !volts.iter().all(|v| is_num(v.as_ref())) {
        return Err("voltage_missing");
    }
    if !volts.iter().all(|v| (150.0..=300.0).contains(&n(v))) {
        return Err("voltage_out_of_range");
    }
    let iso = crate::jsdate::iso(m.now_ms);
    let observed = match iso.rfind('.') {
        Some(i) if iso.ends_with('Z') && iso.len() - i == 5 => format!("{}Z", &iso[..i]),
        _ => iso,
    };
    let mut p = Map::new();
    p.insert("observed_at".into(), json!(observed));
    p.insert("latitude".into(), num(round(n(&m.latitude), 6)));
    p.insert("longitude".into(), num(round(n(&m.longitude), 6)));
    p.insert("l1_v".into(), num(round(n(&m.l1), 1)));
    p.insert("l2_v".into(), num(round(n(&m.l2), 1)));
    p.insert("l3_v".into(), num(round(n(&m.l3), 1)));
    let f = n(&m.frequency_hz);
    if is_num(m.frequency_hz.as_ref()) && (45.0..=55.0).contains(&f) {
        p.insert("grid_frequency_hz".into(), num(round(f, 2)));
    }
    if let Some(k) = m.plant_kwp.filter(|k| k.is_finite() && *k > 0.0 && *k <= 1000.0) {
        p.insert("plant_capacity_kwp".into(), num(round(k, 2)));
    }
    if let Some(k) = m.pv_forecast_kwh.filter(|k| k.is_finite() && (0.0..=100_000.0).contains(k)) {
        p.insert("pv_forecast_kwh".into(), num(round(k, 2)));
    }
    if let Some(s) = m.model.as_deref().filter(|s| !s.is_empty()) {
        p.insert("smartmeter_model".into(), json!(s.chars().take(120).collect::<String>()));
    }
    if let Some(s) = m.version.as_deref().filter(|s| !s.is_empty()) {
        p.insert("integration_version".into(), json!(s.chars().take(32).collect::<String>()));
    }
    Ok(Value::Object(p))
}

/// Node `freshGridVoltage(gv, now)` (Wanduhr) → `Ok(gv)` oder `Err((reason, error))`.
pub fn fresh_grid_voltage(gv: &Value, now_ms: i64) -> Result<Value, (&'static str, Option<String>)> {
    let ph = ["l1", "l2", "l3"];
    if !gv.is_object() || !ph.iter().any(|k| is_num(gv.get(*k))) {
        let err = gv.get("error").filter(|e| truthy(Some(e))).map(|e| dvhub_config::js::to_js_string(Some(e)));
        return Err(("voltage_unavailable", err));
    }
    let at = to_number(gv.get("updatedAt"));
    if !at.is_finite() || (now_ms as f64 - at) > GRID_VOLTAGE_MAX_AGE_MS {
        return Err(("voltage_stale", None));
    }
    Ok(gv.clone())
}

struct St {
    v: Map<String, Value>,
    forecast_at: i64,
    forecast_kwh: Option<f64>,
}

type PvFn = Arc<dyn Fn(&Ctx) -> Option<f64> + Send + Sync>;

/// Node `createOrtsnetz(ctx)`.
pub struct Ortsnetz {
    ctx: Ctx,
    poster: Arc<dyn Poster>,
    running: tokio::sync::Mutex<()>,
    st: Mutex<St>,
    /// Test-Naht: ersetzt die Prognose.
    pv_today: RwLock<Option<PvFn>>,
}

/// PV-Tagesprognose aus `ctx.ports.forecast`: Summe der PV-Abschnitte des Berliner Tages in kWh. Wie Planung und Anzeige
/// (mit Tageskorrektur und Lizenzgrenze); ohne Antwort die Abschnitte aus dem Zustand.
pub async fn pv_today_from_forecast(ctx: &Ctx) -> Option<f64> {
    let now = ctx.clock.now_ms();
    let off = dvhub_types::tz::berlin_offset_ms(now);
    let day0 = (now + off).div_euclid(86_400_000) * 86_400_000 - off;
    let port = ctx.ports.forecast.get();
    let day = day0..day0 + 86_400_000;
    if let Some(resp) = port.forecast_response().await {
        let own: Vec<f64> = resp
            .pointer("/pv/slots")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|s| s.get("start").and_then(Value::as_str).and_then(crate::jsdate::date_parse).is_some_and(|t| day.contains(&t)))
            .filter_map(|s| s.get("powerW").and_then(Value::as_f64))
            .collect();
        if !own.is_empty() {
            return Some(own.iter().sum::<f64>() / 4000.0);
        }
    }
    let slots = port.slots(ForecastKind::Pv, day.start, day.end);
    if slots.is_empty() {
        return None;
    }
    Some(slots.iter().map(|s| s.w * (s.end_ts_ms - s.ts_ms) as f64 / 3_600_000.0).sum::<f64>() / 1000.0)
}

impl Ortsnetz {
    pub fn new(ctx: Ctx, poster: Arc<dyn Poster>) -> Arc<Self> {
        let mut v = Map::new();
        for k in ["lastAttemptAt", "lastSentAt", "lastError", "lastSkip", "lastMeasurement", "lastResponse"] {
            v.insert(k.into(), Value::Null);
        }
        v.insert("sentCount".into(), json!(0));
        Arc::new(Self {
            ctx,
            poster,
            running: tokio::sync::Mutex::new(()),
            st: Mutex::new(St { v, forecast_at: i64::MIN / 2, forecast_kwh: None }),
            pv_today: RwLock::new(None),
        })
    }

    /// Test-Naht: Quelle der PV-Tagesprognose.
    pub fn set_pv_today(&self, f: PvFn) {
        *self.pv_today.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(f);
    }

    fn settings(&self) -> Value {
        self.ctx.config.effective().get("ortsnetz").cloned().unwrap_or(Value::Null)
    }

    fn st(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn location(&self) -> Value {
        let c = self.ctx.config.effective();
        let o = self.settings();
        if is_num(o.get("latitude")) && is_num(o.get("longitude")) {
            return json!({ "latitude": num(to_number(o.get("latitude"))), "longitude": num(to_number(o.get("longitude"))), "source": "ortsnetz" });
        }
        for (src, ptr) in [("forecast", "/forecast/location"), ("schedule", "/schedule/smallMarketAutomation/location")] {
            if let Some(l) = c.pointer(ptr).filter(|l| truthy(Some(l)))
                && is_num(l.get("latitude"))
                && is_num(l.get("longitude"))
            {
                return json!({ "latitude": num(to_number(l.get("latitude"))), "longitude": num(to_number(l.get("longitude"))), "source": src });
            }
        }
        Value::Null
    }

    fn plant_kwp(&self) -> Option<f64> {
        if let Some(s) = crate::license::global() {
            let st = s.get_state();
            if is_num(st.get("system_kwp")) && to_number(st.get("system_kwp")) > 0.0 {
                return Some(to_number(st.get("system_kwp")));
            }
        }
        let cfg = self.ctx.config.effective();
        let plants = cfg.pointer("/userEnergyPricing/pvPlants").and_then(Value::as_array).cloned().unwrap_or_default();
        let sum = crate::license::base_plants_kwp(&plants);
        (sum > 0.0).then_some(sum)
    }

    async fn pv_forecast_kwh(&self) -> Option<f64> {
        if self.settings().get("sendPvForecast") == Some(&Value::Bool(false)) {
            return None;
        }
        let now = self.ctx.clock.now_ms();
        {
            let s = self.st();
            if now - s.forecast_at < FORECAST_TTL_MS {
                return s.forecast_kwh;
            }
        }
        let f = self.pv_today.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let kwh = match f {
            Some(f) => f(&self.ctx),
            None => pv_today_from_forecast(&self.ctx).await,
        }
        .filter(|k| k.is_finite());
        let mut s = self.st();
        s.forecast_at = now;
        s.forecast_kwh = kwh;
        kwh
    }

    fn source(&self) -> Result<Value, (&'static str, Option<String>)> {
        fresh_grid_voltage(&self.ctx.state.get(Slice::GridVoltage), self.ctx.clock.now_ms())
    }

    /// Node `tick()`.
    pub async fn tick(&self) -> Value {
        let Ok(_guard) = self.running.try_lock() else { return json!({ "skipped": "busy" }) };
        if self.settings().get("enabled") != Some(&Value::Bool(true)) {
            return json!({ "skipped": "disabled" });
        }
        let now = self.ctx.clock.now_ms();
        self.st().v.insert("lastAttemptAt".into(), json!(crate::jsdate::iso(now)));
        let src = match self.source() {
            Ok(s) => s,
            Err((reason, err)) => {
                let mut s = self.st();
                s.v.insert("lastSkip".into(), json!(reason));
                s.v.insert("lastError".into(), err.map_or(Value::Null, Value::String));
                return json!({ "skipped": reason });
            }
        };
        let loc = self.location();
        let at = to_number(src.get("updatedAt")) as i64;
        let pick = |k: &str| src.get(k).cloned().unwrap_or(Value::Null);
        self.st().v.insert(
            "lastMeasurement".into(),
            json!({ "l1": pick("l1"), "l2": pick("l2"), "l3": pick("l3"), "frequencyHz": pick("frequencyHz"), "at": crate::jsdate::iso(at) }),
        );
        let m = Measure {
            now_ms: at,
            latitude: loc.get("latitude").cloned(),
            longitude: loc.get("longitude").cloned(),
            l1: src.get("l1").cloned(),
            l2: src.get("l2").cloned(),
            l3: src.get("l3").cloned(),
            frequency_hz: src.get("frequencyHz").cloned(),
            plant_kwp: self.plant_kwp(),
            pv_forecast_kwh: self.pv_forecast_kwh().await,
            model: Some(smartmeter_model(src.get("source").and_then(Value::as_str).unwrap_or("")).into()),
            version: Some(format!("dvhub-{}", crate::app_version::version(&self.ctx))),
        };
        let payload = match build_payload(&m) {
            Ok(p) => p,
            Err(reason) => {
                self.st().v.insert("lastSkip".into(), json!(reason));
                return json!({ "skipped": reason });
            }
        };
        let post = OutPost {
            method: "POST",
            url: ORTSNETZ_API_URL.into(),
            headers: vec![("content-type".into(), "application/json".into()), ("accept".into(), "application/json".into())],
            body: payload.to_string().into_bytes(),
            user_service: false,
        };
        match self.poster.post(post).await {
            Err(e) => {
                let e: String = e.chars().take(160).collect();
                self.st().v.insert("lastError".into(), json!(e));
                json!({ "ok": false, "error": e })
            }
            Ok((status, body)) => {
                if status != 202 && status != 200 {
                    let err = if status == 403 { "standort_gesperrt".to_string() } else { format!("http_{status}") };
                    self.st().v.insert("lastError".into(), json!(err));
                    push_log(&self.ctx, "ortsnetz_send_failed", json!({ "status": status }));
                    return json!({ "ok": false, "status": status });
                }
                let j: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let or_null = |k: &str| j.get(k).filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
                let mut s = self.st();
                let attempt = s.v["lastAttemptAt"].clone();
                s.v.insert("lastSentAt".into(), attempt);
                s.v.insert("lastError".into(), Value::Null);
                s.v.insert("lastSkip".into(), Value::Null);
                let n = s.v["sentCount"].as_i64().unwrap_or(0) + 1;
                s.v.insert("sentCount".into(), json!(n));
                s.v.insert(
                    "lastResponse".into(),
                    json!({ "status": or_null("status"), "storageRecommendation": or_null("storage_recommendation") }),
                );
                json!({ "ok": true })
            }
        }
    }

    /// Node `status()`.
    pub fn status(&self) -> Map<String, Value> {
        let o = self.settings();
        let mut m = Map::new();
        m.insert("enabled".into(), json!(o.get("enabled") == Some(&Value::Bool(true))));
        m.insert("sendPvForecast".into(), json!(o.get("sendPvForecast") != Some(&Value::Bool(false))));
        m.insert("location".into(), self.location());
        let src = match self.source() {
            Ok(s) => s.get("source").cloned().unwrap_or(Value::Null),
            Err((r, _)) => json!(r),
        };
        m.insert("source".into(), src);
        m.extend(self.st().v.clone());
        m
    }

    /// Node `start()`: erster Lauf nach 60 s, dann alle 5 min.
    pub fn start(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let sd = me.ctx.shutdown.clone();
            let mut next = Duration::from_secs(60);
            loop {
                tokio::select! {
                    () = tokio::time::sleep(next) => { me.tick().await; }
                    () = sd.wait() => break,
                }
                next = ORTSNETZ_INTERVAL;
            }
        })
    }
}

static GLOBAL: RwLock<Option<Arc<Ortsnetz>>> = RwLock::new(None);

pub fn install_global(o: Arc<Ortsnetz>) {
    *GLOBAL.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(o);
}

pub fn global() -> Option<Arc<Ortsnetz>> {
    GLOBAL.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

fn ok_with(m: Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.extend(m);
    Value::Object(out)
}

/// `/api/ortsnetz/{status,settings,send-now}`.
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, a: AuthClass, h| RouteDef::new(crate::PACKAGE, m, PathMatch::Exact(p), a, h);
    vec![
        r(Method::GET, "/api/ortsnetz/status", AuthClass::LanOrToken, handler(|_q: Request, c: Ctx| async move { status_route(&c) }))
            .lan_group("integrations"),
        // Nonce oder Bearer prüft der Rumpf selbst (wie Node).
        r(Method::POST, "/api/ortsnetz/settings", AuthClass::UiToken, handler(settings_route)),
        r(Method::POST, "/api/ortsnetz/send-now", AuthClass::UiToken, handler(send_now_route)),
    ]
    .into_iter()
    .chain([Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::PATCH].into_iter().map(|m| {
        RouteDef::new(
            crate::PACKAGE,
            m,
            PathMatch::Prefix("/api/ortsnetz/"),
            AuthClass::LanOrToken,
            handler(|_q: Request, _c: Ctx| async move { rest_route() }),
        )
    }))
    .collect()
}

/// Node-Zweig `url.pathname.startsWith('/api/ortsnetz/')`: ohne Dienst 503, sonst alles Unbekannte (auch eine falsche Methode)
/// als JSON `404 { ok: false, error: 'not_found' }`.
fn rest_route() -> Response {
    if global().is_none() {
        return unavailable();
    }
    json_res(404, &json!({ "ok": false, "error": "not_found" }))
}

fn unavailable() -> Response {
    json_res(503, &json!({ "ok": false, "error": "ortsnetz_unavailable" }))
}

fn status_route(c: &Ctx) -> Response {
    let Some(on) = global() else { return unavailable() };
    let mut m = on.status();
    m.insert("uiToken".into(), json!(c.ports.ui_nonce.issue()));
    json_res(200, &ok_with(m))
}

pub(crate) fn nonce_ok(c: &Ctx, parts: &http::request::Parts, body: &Value) -> bool {
    crate::web::has_valid_bearer(&parts.headers, &c.config.effective())
        || c.ports.ui_nonce.check(body.get("uiToken").and_then(Value::as_str))
}

async fn settings_route(req: Request, c: Ctx) -> Response {
    let Some(on) = global() else { return unavailable() };
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return crate::web::body_error(&e),
    };
    if !nonce_ok(&c, &parts, &body) {
        return json_res(403, &json!({ "ok": false, "error": "ui_token_required" }));
    }
    let mut patch = Map::new();
    for k in ["enabled", "sendPvForecast"] {
        match body.get(k) {
            None => {}
            Some(Value::Bool(b)) => {
                patch.insert(k.into(), json!(b));
            }
            Some(_) => return json_res(400, &json!({ "ok": false, "error": format!("{k}_must_be_boolean") })),
        }
    }
    for (k, lim) in [("latitude", 90.0), ("longitude", 180.0)] {
        match body.get(k) {
            None => continue,
            Some(Value::Null) => {
                patch.insert(k.into(), Value::Null);
            }
            Some(Value::String(s)) if s.is_empty() => {
                patch.insert(k.into(), Value::Null);
            }
            Some(v) => {
                let n = to_number(Some(&Value::String(dvhub_config::js::to_js_string(Some(v)).replacen(',', ".", 1))));
                if !n.is_finite() || n.abs() > lim {
                    return json_res(400, &json!({ "ok": false, "error": format!("{k}_invalid") }));
                }
                patch.insert(k.into(), num(dvhub_types::js::math_round(n * 1e6) / 1e6));
            }
        }
    }
    let only_narrowing =
        !patch.is_empty() && patch.iter().all(|(k, v)| (k == "enabled" || k == "sendPvForecast") && *v == Value::Bool(false));
    if !only_narrowing && let Some(r) = crate::web::deny_support_consent(&c, &parts, "ortsnetz_settings") {
        return r;
    }
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    c.config
        .clone()
        .with_edit_lock(async {
            let mut next = crate::web::raw_config(&c);
            if let Some(m) = next.as_object_mut() {
                let o = crate::web::ensure_obj(m, "ortsnetz");
                for (k, v) in &patch {
                    o.insert(k.clone(), v.clone());
                }
            }
            if let Err(e) = crate::web::config_writer().save_and_apply(&c, next).await {
                return json_res(500, &json!({ "ok": false, "error": e }));
            }
            push_log_by(&c, "ortsnetz_setting_changed", Value::Object(patch.clone()), &crate::web::actor_context(&parts));
            if patch.get("enabled") == Some(&Value::Bool(true)) {
                let on2 = Arc::clone(&on);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    on2.tick().await;
                });
            }
            json_res(200, &ok_with(on.status()))
        })
        .await
}

async fn send_now_route(req: Request, c: Ctx) -> Response {
    let Some(on) = global() else { return unavailable() };
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return crate::web::body_error(&e),
    };
    if !nonce_ok(&c, &parts, &body) {
        return json_res(403, &json!({ "ok": false, "error": "ui_token_required" }));
    }
    let r = on.tick().await;
    let mut m = Map::new();
    m.insert("ok".into(), json!(true));
    m.insert("result".into(), r);
    m.extend(on.status());
    json_res(200, &Value::Object(m))
}

/// Dienst `ortsnetz`.
#[derive(Default)]
pub struct OrtsnetzDienst(Mutex<Option<tokio::task::JoinHandle<()>>>);

#[async_trait::async_trait]
impl dvhub_core::Service for OrtsnetzDienst {
    fn name(&self) -> &'static str {
        "ortsnetz"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let on = Ortsnetz::new(ctx.clone(), Arc::new(crate::notifications::HttpPoster(ctx.http.clone())));
        install_global(Arc::clone(&on));
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(on.start());
        Ok(())
    }
    async fn stop(&self) {
        if let Some(h) = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            h.abort();
        }
    }
}

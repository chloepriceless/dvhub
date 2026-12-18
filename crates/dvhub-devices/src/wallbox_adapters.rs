//! `services/wallbox/adapters.js` @84694cce — Wallbox-Treiber OpenEVSE (Claims-API), go-e (API v2), Victron EV
//! Charging Station (Modbus am GX) und evcc (über die evcc-Anbindung). Fronius Wattpilot steht in
//! [`crate::wallbox_wattpilot`].
//!
//! Lese-Modus wie Node `guardWrites`: jeder schreibende Aufruf liefert `{ ok: false, error: 'read_only' }`, bevor
//! etwas gesendet wird.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use crate::evcc_integration::EvccApi;
use crate::wallbox_io::{
    Charger, ChargerRef, HttpCall, Io, MbConn, basic_auth, err, is_ok, js_min, n, num_of, ok, parse_json, read_only_res, whole_amps,
};
use crate::wallbox_steps::{StepOpts, check_step, may_proceed, step_aborted};
use crate::wallbox_victron_host::VICTRON_WALLBOX_BLOCKED_TEXT;

/// Vendor 0xFFFE (Unregistered) << 16 | 0x0D01 („DVhub“).
pub const OPENEVSE_DVHUB_CLIENT: u32 = 0xFFFE_0D01;

/// Einstellungen eines Treibers, jedes Mal frisch gelesen (Node `getSettings()`).
pub type Settings = Arc<dyn Fn() -> Value + Send + Sync>;

/// Node `request(urlStr, { method, body, auth, timeoutMs })` → `{ ok, status, data }` / `{ ok: false, error }`.
pub async fn request(
    io: &Io,
    url: &str,
    method: &str,
    body: Option<&Value>,
    auth: Option<(&str, &str)>,
    timeout_ms: u64,
    write: bool,
) -> Value {
    if !(url.starts_with("http://") || url.starts_with("https://")) || url.len() <= "http://".len() {
        return err("invalid url: Invalid URL");
    }
    let mut headers = vec![("accept".to_string(), "application/json".to_string())];
    let payload = body.map(dvhub_core::http::json_text);
    if let Some(p) = &payload {
        headers.push(("content-type".into(), "application/json".into()));
        headers.push(("content-length".into(), p.len().to_string()));
    }
    if let Some((u, p)) = auth
        && !u.is_empty()
    {
        headers.push(("authorization".into(), basic_auth(u, p)));
    }
    let call = HttpCall { method: method.into(), url: url.into(), headers, body: payload, timeout_ms, write };
    match io.http(call).await {
        Err(e) => err(e),
        Ok(r) => {
            let data = if r.body.is_empty() { Value::Null } else { parse_json(&r.body).unwrap_or(Value::String(r.body.clone())) };
            if (200..300).contains(&r.status) {
                json!({"ok": true, "status": r.status, "data": data})
            } else {
                json!({"ok": false, "status": r.status, "error": format!("HTTP {}", r.status), "data": data})
            }
        }
    }
}

fn s_str(s: &Value, k: &str) -> String {
    match s.get(k) {
        Some(Value::String(x)) => x.clone(),
        Some(v) if dvhub_config::js::truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
        _ => String::new(),
    }
}

fn timeout_of(s: &Value, dflt: u64) -> u64 {
    let t = num_of(s.get("timeoutMs"));
    if t.is_nan() || t == 0.0 { dflt } else { t as u64 }
}

/// `String(url || '').replace(/\/+$/, '')`.
fn base_url(s: &Value) -> String {
    s_str(s, "url").trim_end_matches('/').to_string()
}

/// Fremder Auftrag an der OpenEVSE (Node `findForeignClaim`).
pub fn find_foreign_claim(claims: &Value, own: u32) -> Value {
    let Some(list) = claims.as_array() else { return Value::Null };
    let mut foreign: Vec<&Value> = list
        .iter()
        .filter(|c| {
            dvhub_config::js::truthy(Some(c))
                && num_of(c.get("client")) != f64::from(own)
                && (c.get("state") == Some(&json!("disabled")) || num_of(c.get("charge_current")).is_finite())
        })
        .collect();
    if foreign.is_empty() {
        return Value::Null;
    }
    // Stabile Sortierung nach Priorität absteigend (NaN → 0).
    let prio = |c: &Value| {
        let p = num_of(c.get("priority"));
        if p.is_nan() { 0.0 } else { p }
    };
    foreign.sort_by(|a, b| prio(b).partial_cmp(&prio(a)).unwrap_or(std::cmp::Ordering::Equal));
    let c = foreign[0];
    let fin = |k: &str| {
        let x = num_of(c.get(k));
        if x.is_finite() { n(x) } else { Value::Null }
    };
    json!({
        "client": n(num_of(c.get("client"))),
        "priority": fin("priority"),
        "state": c.get("state").filter(|v| v.is_string()).cloned().unwrap_or(Value::Null),
        "chargeCurrentA": fin("charge_current"),
    })
}

// ───────────────────────────── OpenEVSE ─────────────────────────────

pub struct OpenEvse {
    s: Settings,
    io: Io,
}

pub fn create_openevse_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(OpenEvse { s, io })
}

impl OpenEvse {
    fn base(&self) -> String {
        base_url(&(self.s)())
    }
    fn claim_url(&self) -> String {
        format!("{}/claims/{}", self.base(), OPENEVSE_DVHUB_CLIENT)
    }
    async fn req(&self, url: &str, method: &str, body: Option<&Value>, write: bool) -> Value {
        let s = (self.s)();
        let (u, p) = (s_str(&s, "username"), s_str(&s, "password"));
        request(&self.io, url, method, body, Some((&u, &p)), timeout_of(&s, 5000), write).await
    }
    async fn post(&self, mut body: Value) -> Value {
        if let Some(m) = body.as_object_mut() {
            m.insert("auto_release".into(), Value::Bool(false));
        }
        self.req(&self.claim_url(), "POST", Some(&body), true).await
    }
    /// Eigener Auftrag: `Some(Some(claim))`, `Some(None)` (keiner) oder `None` (nicht lesbar).
    async fn own_claim(&self) -> Option<Option<Value>> {
        let claims = self.req(&format!("{}/claims", self.base()), "GET", None, false).await;
        let list = claims.get("data").and_then(Value::as_array).filter(|_| is_ok(&claims))?;
        Some(
            list.iter().find(|c| dvhub_config::js::truthy(Some(c)) && num_of(c.get("client")) == f64::from(OPENEVSE_DVHUB_CLIENT)).cloned(),
        )
    }
    async fn delete_claim(&self) -> Value {
        let res = self.req(&self.claim_url(), "DELETE", None, true).await;
        if is_ok(&res) || res.get("status") == Some(&json!(404)) { ok() } else { res }
    }
}

#[async_trait]
impl Charger for OpenEvse {
    fn kind(&self) -> &'static str {
        "openevse"
    }
    fn is_configured(&self) -> bool {
        !self.base().is_empty()
    }
    fn has(&self, m: &str) -> bool {
        matches!(m, "limit" | "unlimit" | "limitState" | "dvhubState")
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let amps = n(whole_amps(a));
        let mut body = json!({"state": "active", "charge_current": amps});
        if o.limited {
            body["max_current"] = amps;
        }
        self.post(body).await
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        self.req(&self.claim_url(), "POST", Some(&json!({"state": "disabled", "auto_release": false})), true).await
    }
    async fn release(&self) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        self.delete_claim().await
    }
    async fn limit(&self, a: f64, o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let amps = n(whole_amps(a));
        let own = if o.resume { Some(None) } else { self.own_claim().await };
        let Some(own) = own else { return err("OpenEVSE: Aufträge nicht lesbar") };
        match own.as_ref().and_then(|c| c.get("state")).and_then(Value::as_str) {
            Some("active") => self.post(json!({"state": "active", "charge_current": amps, "max_current": amps})).await,
            Some("disabled") => self.post(json!({"state": "disabled", "max_current": amps})).await,
            _ => self.post(json!({"max_current": amps})).await,
        }
    }
    async fn unlimit(&self, orig: Option<f64>) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let Some(own) = self.own_claim().await else { return err("OpenEVSE: Aufträge nicht lesbar") };
        match own.as_ref().and_then(|c| c.get("state")).and_then(Value::as_str) {
            Some("active") => {
                let o = orig.unwrap_or(f64::NAN);
                let cur = if o >= 6.0 { o } else { num_of(own.as_ref().and_then(|c| c.get("charge_current"))) };
                self.post(json!({"state": "active", "charge_current": n(whole_amps(cur))})).await
            }
            Some("disabled") => self.post(json!({"state": "disabled"})).await,
            _ => self.delete_claim().await,
        }
    }
    async fn limit_state(&self, limit_a: f64) -> Value {
        let claims = self.req(&format!("{}/claims", self.base()), "GET", None, false).await;
        let Some(list) = claims.get("data").and_then(Value::as_array).filter(|_| is_ok(&claims)) else {
            return json!({"known": false});
        };
        let own = list.iter().find(|c| dvhub_config::js::truthy(Some(c)) && num_of(c.get("client")) == f64::from(OPENEVSE_DVHUB_CLIENT));
        json!({"known": true, "active": own.is_some_and(|c| num_of(c.get("max_current")) == whole_amps(limit_a))})
    }
    async fn dvhub_state(&self, _c: &[f64]) -> Value {
        let claims = self.req(&format!("{}/claims", self.base()), "GET", None, false).await;
        let Some(list) = claims.get("data").and_then(Value::as_array).filter(|_| is_ok(&claims)) else {
            return json!({"known": false});
        };
        let own = list.iter().find(|c| dvhub_config::js::truthy(Some(c)) && num_of(c.get("client")) == f64::from(OPENEVSE_DVHUB_CLIENT));
        json!({"known": true, "active": own.and_then(|c| c.get("state")) == Some(&json!("active"))})
    }
    async fn status(&self, _fresh: bool) -> Value {
        let res = self.req(&format!("{}/status", self.base()), "GET", None, false).await;
        let d = match res.get("data") {
            Some(d) if is_ok(&res) && (d.is_object() || d.is_array() || d.is_null()) => d.clone(),
            _ => return err(res.get("error").and_then(Value::as_str).unwrap_or("no status")),
        };
        let claims = self.req(&format!("{}/claims", self.base()), "GET", None, false).await;
        let foreign = if is_ok(&claims) {
            find_foreign_claim(claims.get("data").unwrap_or(&Value::Null), OPENEVSE_DVHUB_CLIENT)
        } else {
            Value::Null
        };
        let fin = |k: &str| {
            let x = num_of(d.get(k));
            if x.is_finite() { n(x) } else { Value::Null }
        };
        let soc = num_of(d.get("battery_level"));
        // `null` als Antwort: Node liest `d.vehicle` von null → TypeError; ohne Objekt bleibt hier `{}`.
        json!({
            "ok": true,
            "foreignClaim": foreign,
            "connected": num_of(d.get("vehicle")) == 1.0,
            "charging": dvhub_config::js::to_js_string(d.get("status")) == "active" && num_of(d.get("amp")) > 0.0,
            "powerW": fin("power"),
            "currentA": fin("pilot"),
            "vehicleSocPct": if soc > 0.0 { n(soc) } else { Value::Null },
            "raw": pick(&d, &["status", "state", "vehicle", "pilot", "amp", "max_current"]),
        })
    }
}

// ───────────────────────────── go-e ─────────────────────────────

pub struct Goe {
    s: Settings,
    io: Io,
}

pub fn create_goe_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(Goe { s, io })
}

/// `/api/set` antwortet je Schlüssel mit `true` oder einer Fehlermeldung.
fn expect_ok(res: &Value) -> Value {
    if !is_ok(res) {
        return res.clone();
    }
    let bad: Vec<String> = match res.get("data") {
        Some(Value::Object(m)) => m
            .iter()
            .filter(|(_, v)| **v != Value::Bool(true))
            .map(|(k, v)| format!("{k}: {}", dvhub_config::js::to_js_string(Some(v))))
            .collect(),
        _ => Vec::new(),
    };
    if bad.is_empty() { ok() } else { err(bad.join(", ")) }
}

impl Goe {
    fn base(&self) -> String {
        base_url(&(self.s)())
    }
    async fn set(&self, query: &str) -> Value {
        let s = (self.s)();
        request(&self.io, &format!("{}/api/set?{query}", self.base()), "GET", None, None, timeout_of(&s, 5000), true).await
    }
    async fn get_status(&self, filter: &str) -> Value {
        let s = (self.s)();
        request(&self.io, &format!("{}/api/status?filter={filter}", self.base()), "GET", None, None, timeout_of(&s, 5000), false).await
    }
    async fn amp_then(&self, a: f64, then: &str, o: &StepOpts) -> Value {
        let res = self.set(&format!("amp={}", n(whole_amps(a)))).await;
        let cur = expect_ok(&res);
        if !is_ok(&cur) {
            return cur;
        }
        if res.get("data").and_then(|d| d.get("amp")) != Some(&Value::Bool(true)) {
            return err("go-e: Strom nicht bestätigt");
        }
        if may_proceed(o) { expect_ok(&self.set(then).await) } else { step_aborted() }
    }
}

#[async_trait]
impl Charger for Goe {
    fn kind(&self) -> &'static str {
        "goe"
    }
    fn is_configured(&self) -> bool {
        !self.base().is_empty()
    }
    fn has(&self, m: &str) -> bool {
        matches!(m, "limit" | "unlimit" | "limitState" | "dvhubState")
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        if o.limited {
            return self.amp_then(a, "frc=2", o).await;
        }
        expect_ok(&self.set(&format!("amp={}&frc=2", n(whole_amps(a)))).await)
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        expect_ok(&self.set("frc=1").await)
    }
    async fn release(&self) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        expect_ok(&self.set("frc=0").await)
    }
    async fn limit(&self, a: f64, o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        if o.resume && o.stepwise {
            let p = StepOpts { proceed: o.proceed.clone(), ..Default::default() };
            return self.amp_then(a, "frc=0", &p).await;
        }
        expect_ok(&self.set(&format!("amp={}{}", n(whole_amps(a)), if o.resume { "&frc=0" } else { "" })).await)
    }
    async fn unlimit(&self, orig: Option<f64>) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        match orig {
            Some(a) if a.is_finite() && a >= 6.0 => expect_ok(&self.set(&format!("amp={}", n(a.floor()))).await),
            _ => ok(),
        }
    }
    async fn limit_state(&self, limit_a: f64) -> Value {
        let res = self.get_status("amp,frc").await;
        match res.get("data") {
            Some(d @ Value::Object(_)) if is_ok(&res) => json!({"known": true, "active": num_of(d.get("amp")) == whole_amps(limit_a)}),
            _ => json!({"known": false}),
        }
    }
    async fn dvhub_state(&self, currents: &[f64]) -> Value {
        let res = self.get_status("amp,frc").await;
        let d = match res.get("data") {
            Some(d @ (Value::Object(_) | Value::Array(_) | Value::Null)) if is_ok(&res) => d.clone(),
            _ => return json!({"known": false}),
        };
        let cs: Vec<f64> = currents.iter().copied().filter(|c| c.is_finite()).collect();
        let amp_ok = cs.is_empty() || cs.iter().any(|c| num_of(d.get("amp")) == whole_amps(*c));
        json!({"known": true, "active": num_of(d.get("frc")) == 2.0 && amp_ok})
    }
    async fn status(&self, _fresh: bool) -> Value {
        let res = self.get_status("car,amp,frc,alw,nrg,fwv").await;
        let d = match res.get("data") {
            Some(d @ (Value::Object(_) | Value::Array(_) | Value::Null)) if is_ok(&res) => d.clone(),
            _ => return err(res.get("error").and_then(Value::as_str).unwrap_or("no status")),
        };
        goe_like_status(&d, pick(&d, &["car", "amp", "frc", "alw", "fwv"]))
    }
}

/// `{ a: d.a, b: d.b }` nach `JSON.stringify`: fehlende Felder (`undefined`) entfallen.
pub fn pick(d: &Value, keys: &[&str]) -> Value {
    let mut m = serde_json::Map::new();
    for k in keys {
        if let Some(v) = d.get(*k) {
            m.insert((*k).to_string(), v.clone());
        }
    }
    Value::Object(m)
}

/// Gemeinsame Auswertung go-e/Wattpilot (`car`, `nrg[11]`, `amp`).
pub fn goe_like_status(d: &Value, raw: Value) -> Value {
    let car = num_of(d.get("car"));
    let total = d.get("nrg").and_then(Value::as_array).map(|a| num_of(a.get(11))).filter(|x| x.is_finite());
    let amp = num_of(d.get("amp"));
    json!({
        "ok": true,
        "connected": json!((2.0..=4.0).contains(&car)),
        "charging": car == 2.0,
        "carState": if car == 3.0 { json!("waiting") } else if car == 4.0 { json!("complete") } else if car == 2.0 { json!("charging") } else { Value::Null },
        "powerW": total.map_or(Value::Null, n),
        "currentA": if amp.is_finite() { n(amp) } else { Value::Null },
        "vehicleSocPct": null,
        "raw": raw,
    })
}

// ───────────────────────── Victron EV Charging Station ─────────────────────────

const EVCS_BLOCK: u16 = 3814;
const EVCS_MODE: u16 = 3815;
const EVCS_SET_CURRENT: u16 = 3825;
const EVCS_START_STOP: u16 = 3826;
const EVCS_MANUAL: f64 = 0.0;
const EVCS_AUTO: f64 = 1.0;

/// Abhängigkeiten der Victron-Wallbox (Node `deps`).
#[derive(Clone)]
pub struct VictronDeps {
    /// Transport des GX; `None` = MQTT oder keiner.
    pub io: Option<Io>,
    /// `cfg.victron` (host, port, timeoutMs).
    pub victron: Settings,
    pub is_blocked: Arc<dyn Fn() -> bool + Send + Sync>,
    pub find_unit: Arc<dyn Fn(&str) -> Option<u8> + Send + Sync>,
}

pub struct VictronEvcs {
    s: Settings,
    d: VictronDeps,
}

pub fn create_victron_evcs_adapter(s: Settings, d: VictronDeps) -> ChargerRef {
    Arc::new(VictronEvcs { s, d })
}

struct Evcs {
    max_current_a: f64,
    mode: f64,
    power_w: f64,
    current_a: f64,
    status: f64,
    set_current_a: f64,
    start_stop: f64,
}

impl VictronEvcs {
    fn target(&self) -> Option<(Io, MbConn)> {
        let io = self.d.io.clone()?;
        io.modbus()?;
        let v = (self.d.victron)();
        let host = s_str(&v, "host");
        if host.is_empty() {
            return None;
        }
        let fixed = num_of((self.s)().get("unitId"));
        let unit = if fixed.fract() == 0.0 && (1.0..=247.0).contains(&fixed) { Some(fixed as u8) } else { (self.d.find_unit)("evcharger") };
        let unit = unit.filter(|u| *u != 0)?;
        let port = num_of(v.get("port"));
        let port = if port.is_nan() || port == 0.0 { 502 } else { port as u16 };
        Some((io, MbConn { host, port, unit_id: unit, timeout_ms: timeout_of(&v, 2000) }))
    }
    fn missing(&self) -> Value {
        err(if (self.d.is_blocked)() {
            VICTRON_WALLBOX_BLOCKED_TEXT
        } else {
            "keine Victron-Wallbox am GX gefunden (Modbus TCP am GX an?)"
        })
    }
    fn check_profile(&self) -> Result<(), String> {
        if (self.d.is_blocked)() { Err(VICTRON_WALLBOX_BLOCKED_TEXT.to_string()) } else { Ok(()) }
    }
    async fn read_block(&self, io: &Io, c: &MbConn) -> Result<Evcs, String> {
        self.check_profile()?;
        let r = io.mb_read(c, 3, EVCS_BLOCK, 13).await?;
        if r.len() < 13 {
            return Err("Victron-Wallbox: kurze Antwort".into());
        }
        Ok(Evcs { max_current_a: r[0], mode: r[1], power_w: r[7], current_a: r[9], status: r[10], set_current_a: r[11], start_stop: r[12] })
    }
    async fn write(&self, io: &Io, c: &MbConn, address: u16, value: f64) -> Result<(), String> {
        self.check_profile()?;
        if !io.modbus().is_some_and(|m| m.single) {
            return Err("Modbus-Schreiben nicht verfügbar".into());
        }
        io.mb_write_single(c, address, value).await
    }
    fn capped(max: f64, a: f64) -> f64 {
        if max.is_finite() && max >= 6.0 && max != 65535.0 { js_min(whole_amps(a), max) } else { whole_amps(a) }
    }
    fn read_only(&self) -> bool {
        self.d.io.as_ref().is_some_and(|io| io.read_only())
    }
}

fn wrap(r: Result<Value, String>) -> Value {
    r.unwrap_or_else(err)
}

#[async_trait]
impl Charger for VictronEvcs {
    fn kind(&self) -> &'static str {
        "victron"
    }
    fn is_configured(&self) -> bool {
        self.target().is_some()
    }
    fn has(&self, m: &str) -> bool {
        matches!(m, "restoreCurrent" | "dvhubState" | "identity")
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        if self.read_only() {
            return read_only_res();
        }
        let Some((io, c)) = self.target() else { return self.missing() };
        wrap(
            async {
                let cur = self.read_block(&io, &c).await?;
                let amps = Self::capped(cur.max_current_a, a);
                check_step(o)?;
                if o.limited && cur.mode != EVCS_MANUAL {
                    let _ = self.write(&io, &c, EVCS_SET_CURRENT, amps).await;
                    check_step(o)?;
                }
                if cur.mode != EVCS_MANUAL {
                    self.write(&io, &c, EVCS_MODE, EVCS_MANUAL).await?;
                }
                check_step(o)?;
                self.write(&io, &c, EVCS_SET_CURRENT, amps).await?;
                check_step(o)?;
                self.write(&io, &c, EVCS_START_STOP, 1.0).await?;
                Ok(ok())
            }
            .await,
        )
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        if self.read_only() {
            return read_only_res();
        }
        let Some((io, c)) = self.target() else { return self.missing() };
        wrap(
            async {
                let cur = self.read_block(&io, &c).await?;
                if cur.mode != EVCS_MANUAL {
                    self.write(&io, &c, EVCS_MODE, EVCS_MANUAL).await?;
                }
                self.write(&io, &c, EVCS_START_STOP, 0.0).await?;
                Ok(ok())
            }
            .await,
        )
    }
    async fn release(&self) -> Value {
        if self.read_only() {
            return read_only_res();
        }
        let Some((io, c)) = self.target() else { return self.missing() };
        wrap(
            async {
                self.write(&io, &c, EVCS_MODE, EVCS_AUTO).await?;
                Ok(ok())
            }
            .await,
        )
    }
    async fn restore_current(&self, a: f64) -> Value {
        if self.read_only() {
            return read_only_res();
        }
        let Some((io, c)) = self.target() else { return self.missing() };
        wrap(
            async {
                let cur = self.read_block(&io, &c).await?;
                if cur.mode != EVCS_MANUAL || cur.start_stop != 1.0 {
                    return Ok(json!({"ok": true, "skipped": "not_charging"}));
                }
                self.write(&io, &c, EVCS_SET_CURRENT, Self::capped(cur.max_current_a, a)).await?;
                Ok(ok())
            }
            .await,
        )
    }
    async fn dvhub_state(&self, currents: &[f64]) -> Value {
        let Some((io, c)) = self.target() else { return json!({"known": false}) };
        match self.read_block(&io, &c).await {
            Err(_) => json!({"known": false}),
            Ok(d) => {
                let cs: Vec<f64> = currents.iter().copied().filter(|x| x.is_finite()).collect();
                let amp_ok = cs.is_empty() || cs.iter().any(|x| d.set_current_a == Self::capped(d.max_current_a, *x));
                json!({"known": true, "active": d.mode == EVCS_MANUAL && d.start_stop == 1.0 && amp_ok})
            }
        }
    }
    fn identity(&self) -> Option<String> {
        self.target().map(|(_, c)| format!("victron|{}|{}|{}", c.host, c.port, c.unit_id))
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some((io, c)) = self.target() else { return self.missing() };
        match self.read_block(&io, &c).await {
            Err(e) => err(e),
            Ok(d) => {
                let s = d.status;
                let error = (8.0..=14.0).contains(&s);
                let mode = if d.mode == EVCS_AUTO || d.mode == 2.0 {
                    json!("pv")
                } else if d.mode == EVCS_MANUAL {
                    json!(if d.start_stop == 1.0 { "now" } else { "off" })
                } else {
                    Value::Null
                };
                let car = if error {
                    json!("error")
                } else if s == 3.0 {
                    json!("complete")
                } else if [4.0, 5.0, 6.0, 7.0].contains(&s) {
                    json!("waiting")
                } else if s == 2.0 {
                    json!("charging")
                } else {
                    Value::Null
                };
                let charging = [2.0, 21.0, 22.0, 23.0].contains(&s);
                json!({
                    "ok": true,
                    "connected": if error { Value::Null } else { Value::Bool(s != 0.0) },
                    "charging": charging,
                    "carState": car,
                    "powerW": if d.power_w == 65535.0 { Value::Null } else { n(d.power_w) },
                    "currentA": if d.current_a == 65535.0 { Value::Null } else { n(d.current_a) },
                    "vehicleSocPct": null,
                    "raw": {"mode": mode, "evcsMode": n(d.mode), "status": n(s), "startStop": n(d.start_stop), "setCurrentA": n(d.set_current_a), "maxCurrentA": n(d.max_current_a), "unitId": c.unit_id},
                })
            }
        }
    }
}

// ───────────────────────────── evcc ─────────────────────────────

/// Haken der EOS-Brücke unmittelbar vor dem echten `setMode` (Node `adapter.beforeSetMode`).
pub type BeforeSetMode = Arc<dyn Fn(&str) + Send + Sync>;

pub struct EvccAdapter {
    evcc: Arc<dyn EvccApi>,
    loadpoint: Arc<dyn Fn() -> i64 + Send + Sync>,
    stop_mode: Arc<dyn Fn() -> String + Send + Sync>,
    read_only: Arc<dyn Fn() -> bool + Send + Sync>,
    pub before_set_mode: Mutex<Option<BeforeSetMode>>,
}

pub fn create_evcc_adapter(
    evcc: Arc<dyn EvccApi>,
    loadpoint: Arc<dyn Fn() -> i64 + Send + Sync>,
    stop_mode: Arc<dyn Fn() -> String + Send + Sync>,
    read_only: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Arc<EvccAdapter> {
    Arc::new(EvccAdapter { evcc, loadpoint, stop_mode, read_only, before_set_mode: Mutex::new(None) })
}

impl EvccAdapter {
    fn hook(&self, mode: &str) {
        let h = self.before_set_mode.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(h) = h {
            h(mode);
        }
    }
}

#[async_trait]
impl Charger for EvccAdapter {
    fn kind(&self) -> &'static str {
        "evcc"
    }
    fn is_configured(&self) -> bool {
        self.evcc.status().get("url").is_some_and(|u| dvhub_config::js::truthy(Some(u)))
    }
    fn has(&self, m: &str) -> bool {
        matches!(m, "limit" | "setPhases")
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        if (self.read_only)() {
            return read_only_res();
        }
        let cur = self.evcc.set_max_current((self.loadpoint)(), a).await;
        if !is_ok(&cur) {
            return cur;
        }
        if !may_proceed(o) {
            return step_aborted();
        }
        self.hook("now");
        self.evcc.set_mode((self.loadpoint)(), "now").await
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        if (self.read_only)() {
            return read_only_res();
        }
        let mode = (self.stop_mode)();
        self.hook(&mode);
        self.evcc.set_mode((self.loadpoint)(), &mode).await
    }
    async fn limit(&self, a: f64, _o: &StepOpts) -> Value {
        if (self.read_only)() {
            return read_only_res();
        }
        self.evcc.set_max_current((self.loadpoint)(), a).await
    }
    async fn set_phases(&self, p: u8) -> Value {
        if (self.read_only)() {
            return read_only_res();
        }
        self.evcc.set_phases((self.loadpoint)(), f64::from(p)).await
    }
    async fn release(&self) -> Value {
        if (self.read_only)() {
            return read_only_res();
        }
        ok()
    }
    async fn status(&self, fresh: bool) -> Value {
        if fresh && !self.evcc.refresh().await {
            return err("evcc nicht erreichbar");
        }
        let id = (self.loadpoint)();
        let lps = self.evcc.loadpoints();
        let Some(lp) = lps.iter().find(|l| l.get("id").and_then(Value::as_i64) == Some(id)) else {
            return err("Ladepunkt nicht gefunden");
        };
        let gv = |k: &str| lp.get(k).cloned().unwrap_or(Value::Null);
        json!({
            "ok": true, "connected": gv("connected"), "charging": gv("charging"), "powerW": gv("chargePowerW"),
            "currentA": null, "vehicleSocPct": gv("vehicleSocPct"),
            "raw": {"mode": gv("mode"), "phasesConfigured": gv("phasesConfigured")},
        })
    }
}

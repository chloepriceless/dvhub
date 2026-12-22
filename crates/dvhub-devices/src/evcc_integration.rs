//! `evcc-integration.js` @84694cce — evcc als Durchreiche zur Wallbox: liest `/api/state` (Ladepunkte, Fahrzeug,
//! Ladeleistung) und setzt auf Anweisung Modus, Ladestrom und Phasen (`POST /api/loadpoints/{id}/…`).
//!
//! Geschrieben wird über den Wallbox-Draht ([`crate::wallbox_io::WallboxIo`], `write: true` → Tor).

use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::wallbox_io::{HttpCall, Io, num_of, parse_json};

pub const EVCC_MODES: [&str; 4] = ["off", "pv", "minpv", "now"];

/// Protokoll-Ereignis (Node `ctx.pushLog(event, data)`).
pub type PushLog = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Was Wallbox-Treiber, Hauptwallbox und Routen von der evcc-Anbindung brauchen.
#[async_trait]
pub trait EvccApi: Send + Sync {
    /// `getStatus()`.
    fn status(&self) -> Value;
    /// `getLoadpoints()` (Kopien).
    fn loadpoints(&self) -> Vec<Value>;
    async fn set_mode(&self, lp: i64, mode: &str) -> Value;
    async fn set_max_current(&self, lp: i64, current_a: f64) -> Value;
    async fn set_phases(&self, lp: i64, phases: f64) -> Value;
    /// Sofort neu abfragen; `true`, wenn evcc geantwortet hat.
    async fn refresh(&self) -> bool;
}

/// `deriveLoadpoints(state)`.
pub fn derive_loadpoints(state: &Value) -> Vec<Value> {
    let Some(lps) = state.get("loadpoints").and_then(Value::as_array) else { return Vec::new() };
    let nn = |v: Option<&Value>| {
        let x = match v {
            None | Some(Value::Null) => f64::NAN,
            Some(v) => num_of(Some(v)),
        };
        // Number(null) = 0 in JS – aber `lp?.x` von null ist undefined; `null`-Felder zählen als 0.
        let x = if matches!(v, Some(Value::Null)) { 0.0 } else { x };
        if x.is_finite() { crate::wallbox_io::n(x) } else { Value::Null }
    };
    lps.iter()
        .enumerate()
        .map(|(i, lp)| {
            let get = |k: &str| if lp.is_object() { lp.get(k) } else { None };
            let title = match get("title") {
                Some(Value::String(t)) if !t.is_empty() => t.clone(),
                _ => format!("Ladepunkt {}", i + 1),
            };
            let mode = match get("mode") {
                Some(Value::String(m)) if EVCC_MODES.contains(&m.as_str()) => json!(m),
                _ => Value::Null,
            };
            let vehicle = [get("vehicleTitle"), get("vehicleName")]
                .into_iter()
                .flatten()
                .find(|v| dvhub_config::js::truthy(Some(v)))
                .cloned()
                .unwrap_or(Value::Null);
            let limit = match get("effectiveLimitSoc") {
                None | Some(Value::Null) => get("limitSoc"),
                v => v,
            };
            let mut out = json!({
                "id": i + 1,
                "title": title,
                "mode": mode,
                "charging": get("charging") == Some(&Value::Bool(true)),
                "connected": get("connected") == Some(&Value::Bool(true)),
                "chargePowerW": nn(get("chargePower")),
                "vehicleTitle": vehicle,
                "vehicleSocPct": nn(get("vehicleSoc")),
                "minCurrentA": nn(get("minCurrent")),
                "maxCurrentA": nn(get("maxCurrent")),
                "phasesConfigured": nn(get("phasesConfigured")),
                "vehicleRangeKm": nn(get("vehicleRange")),
                "limitSocPct": nn(limit),
                "phasesActive": nn(get("phasesActive")),
                "phases1p3p": get("chargerPhases1p3p") == Some(&Value::Bool(true)),
            });
            // Merkmale des Geräts (1.1.1, nur wenn gesetzt): Wärmepumpe oder Heizstab, fest angeschlossen ohne Fahrzeug.
            for (k, name) in [("chargerFeatureHeating", "heating"), ("chargerFeatureIntegratedDevice", "integratedDevice")] {
                if get(k) == Some(&Value::Bool(true)) {
                    out[name] = json!(true);
                }
            }
            // Nur wenn evcc sie meldet (neu in 1.1 für mehrere Autos; sonst bleibt die Ausgabe wie in Node):
            // Akkugröße des Fahrzeugs in Wh (evcc nennt kWh, am Ladepunkt oder im Fahrzeug `vehicles.<Name>.capacity`) und Planzeit.
            let name = [get("vehicleName"), get("vehicleTitle")].into_iter().flatten().find_map(Value::as_str).unwrap_or("");
            let cap_kwh = ["vehicleCapacity"]
                .into_iter()
                .filter_map(get)
                .chain(state.get("vehicles").and_then(|v| v.get(name)).and_then(|v| v.get("capacity")))
                .map(|v| num_of(Some(v)))
                .find(|c| c.is_finite() && *c > 0.0);
            if let Some(c) = cap_kwh {
                out["vehicleCapacityWh"] = crate::wallbox_io::n((c * 1000.0).round());
            }
            let plan = match get("effectivePlanTime") {
                Some(Value::String(t)) if !t.is_empty() && !t.starts_with("0001") => Some(t.clone()),
                _ => match get("planTime") {
                    Some(Value::String(t)) if !t.is_empty() && !t.starts_with("0001") => Some(t.clone()),
                    _ => None,
                },
            };
            if let Some(t) = plan {
                out["planTimeAt"] = json!(t);
                // Ziel der Planung (dvhub#34: Einmal-Ziel eines weiteren Autos), nur wenn evcc es meldet.
                let soc =
                    ["effectivePlanSoc", "planSoc"].into_iter().map(|k| num_of(get(k))).find(|s| s.is_finite() && *s > 0.0 && *s <= 100.0);
                if let Some(s) = soc {
                    out["planSocPct"] = crate::wallbox_io::n(s);
                }
            }
            out
        })
        .collect()
}

fn any_charging(state: &Value) -> bool {
    state
        .get("loadpoints")
        .and_then(Value::as_array)
        .is_some_and(|l| l.iter().any(|lp| lp.get("charging") == Some(&Value::Bool(true)) && num_of(lp.get("chargePower")) > 100.0))
}

/// `new URL(path, base).toString()` für einen absoluten Pfad: Schema und Host aus `base`.
pub fn join_url(base: &str, path: &str) -> Result<String, String> {
    let b = dvhub_config::js::trim(base);
    let (scheme, rest) = b.split_once("://").ok_or_else(|| "Invalid URL".to_string())?;
    if scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
        return Err("Invalid URL".into());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("Invalid URL".into());
    }
    Ok(format!("{}://{}{}", scheme.to_ascii_lowercase(), authority, path))
}

#[derive(Default)]
struct St {
    last_charging: bool,
    last_polled_at: i64,
    last_error: Option<String>,
    last_charge_power: Value,
    last_battery_soc: Value,
    loadpoints: Vec<Value>,
    fatal: Vec<Value>,
    phase_write_seq: u64,
    phase_writes: HashMap<i64, (f64, u64)>,
    poll_seq: u64,
    applied_poll: u64,
}

/// `createEvccIntegration(ctx)`.
pub struct EvccIntegration {
    cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    io: Io,
    log: PushLog,
    st: Mutex<St>,
    /// Für den Nachtakt nach einem Befehl (Node `tick().catch(() => {})`).
    me: std::sync::Weak<EvccIntegration>,
}

impl EvccIntegration {
    /// `cfg` liefert `ctx.getCfg().evcc`.
    pub fn new(cfg: Arc<dyn Fn() -> Value + Send + Sync>, io: Io, log: PushLog) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            cfg,
            io,
            log,
            st: Mutex::new(St { last_charge_power: json!(0), last_battery_soc: Value::Null, ..Default::default() }),
            me: me.clone(),
        })
    }

    /// Node `tick().catch(() => {})` nach einem Befehl: neu abfragen, ohne zu warten.
    fn tick_later(&self) {
        if let (Some(me), Ok(h)) = (self.me.upgrade(), tokio::runtime::Handle::try_current()) {
            h.spawn(async move { me.tick().await });
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn timeout(c: &Value) -> u64 {
        let t = num_of(c.get("requestTimeoutMs"));
        if t.is_nan() || t == 0.0 { 5000 } else { t as u64 }
    }

    fn url(c: &Value) -> Option<String> {
        c.get("url").filter(|u| dvhub_config::js::truthy(Some(u))).map(|u| dvhub_config::js::to_js_string(Some(u)))
    }

    /// Abfrageabstand (`Math.max(5000, Number(pollIntervalMs) || 15000)`).
    pub fn interval_ms(&self) -> u64 {
        let t = num_of((self.cfg)().get("pollIntervalMs"));
        let t = if t.is_nan() || t == 0.0 { 15000.0 } else { t };
        t.max(5000.0) as u64
    }

    async fn fetch_json(&self, url: &str, timeout_ms: u64) -> Result<Value, String> {
        let call = HttpCall {
            method: "GET".into(),
            url: url.into(),
            headers: vec![("accept".into(), "application/json".into())],
            body: None,
            timeout_ms,
            write: false,
        };
        let r = self.io.http(call).await?;
        if r.status != 200 {
            return Err(format!("HTTP {}", r.status));
        }
        parse_json(&r.body).ok_or_else(|| "json parse: Unexpected end of JSON input".to_string())
    }

    async fn post_empty(&self, url: &str, timeout_ms: u64) -> Result<String, String> {
        let call = HttpCall {
            method: "POST".into(),
            url: url.into(),
            headers: vec![("accept".into(), "application/json".into()), ("content-length".into(), "0".into())],
            body: None,
            timeout_ms,
            write: true,
        };
        let r = self.io.http(call).await?;
        if (200..300).contains(&r.status) { Ok(r.body) } else { Err(format!("HTTP {}", r.status)) }
    }

    /// Ein Abfragetakt (Node `tick`).
    pub async fn tick(&self) {
        let c = (self.cfg)();
        let (seq_at_start, my_poll) = {
            let mut s = self.lock();
            s.poll_seq += 1;
            (s.phase_write_seq, s.poll_seq)
        };
        let Some(url) = Self::url(&c) else {
            let mut s = self.lock();
            s.last_error = Some("no url configured".into());
            s.loadpoints.clear();
            s.fatal.clear();
            return;
        };
        let res = match join_url(&url, "/api/state") {
            Ok(u) => self.fetch_json(&u, Self::timeout(&c)).await,
            Err(e) => Err(e),
        };
        let state = match res {
            Ok(v) => v,
            Err(e) => {
                self.lock().last_error = Some(e.clone());
                (self.log)("evcc_poll_error", json!({"error": e}));
                return;
            }
        };
        // Ladepunkte zuerst rechnen, dann Reihenfolgeprüfung und Übernahme unter derselben Sperre: eine ältere Abfrage
        // kann keine neueren Phasenwerte mehr überschreiben (Node: zwischen Prüfung und Übernahme kein await).
        let mut fresh = derive_loadpoints(&state);
        let mut s = self.lock();
        if my_poll < s.applied_poll {
            return;
        }
        s.applied_poll = my_poll;
        s.last_polled_at = dvhub_types::SystemClock.now_ms_i64();
        s.last_error = None;
        for lp in &mut fresh {
            let id = lp["id"].as_i64().unwrap_or(0);
            if let Some((p, seq)) = s.phase_writes.get(&id).copied() {
                if seq > seq_at_start {
                    lp["phasesConfigured"] = crate::wallbox_io::n(p);
                } else {
                    s.phase_writes.remove(&id);
                }
            }
        }
        s.loadpoints = fresh;
        s.fatal = state
            .get("fatal")
            .and_then(Value::as_array)
            .map(|f| {
                f.iter()
                    .take(10)
                    .map(|f| {
                        let t = |k: &str| f.get(k).filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null);
                        let e = f.get("error").filter(|v| dvhub_config::js::truthy(Some(v)));
                        json!({"class": t("class"), "device": t("device"), "error": dvhub_config::js::utf16_prefix(&e.map(|e| dvhub_config::js::to_js_string(Some(e))).unwrap_or_default(), 300)})
                    })
                    .collect()
            })
            .unwrap_or_default();
        s.last_charging = any_charging(&state);
        s.last_charge_power = state.pointer("/loadpoints/0/chargePower").filter(|v| !v.is_null()).cloned().unwrap_or(json!(0));
        s.last_battery_soc = state.pointer("/battery/soc").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
    }

    fn check_lp(lp: i64) -> Result<i64, Value> {
        if lp < 1 { Err(json!({"ok": false, "error": "invalid loadpoint"})) } else { Ok(lp) }
    }
}

trait NowI64 {
    fn now_ms_i64(&self) -> i64;
}
impl NowI64 for dvhub_types::SystemClock {
    fn now_ms_i64(&self) -> i64 {
        use dvhub_types::Clock;
        self.now_ms()
    }
}

#[async_trait]
impl EvccApi for EvccIntegration {
    fn status(&self) -> Value {
        let c = (self.cfg)();
        let s = self.lock();
        json!({
            "url": Self::url(&c).map_or(Value::Null, Value::String),
            "charging": s.last_charging,
            "lastPolledAt": s.last_polled_at,
            "lastError": s.last_error,
            "lastChargePower": s.last_charge_power,
            "lastBatterySoc": s.last_battery_soc,
            "fatal": s.fatal,
            "loadpoints": s.loadpoints,
        })
    }
    fn loadpoints(&self) -> Vec<Value> {
        self.lock().loadpoints.clone()
    }
    async fn set_mode(&self, lp: i64, mode: &str) -> Value {
        if self.io.read_only() {
            return json!({"ok": false, "error": "read_only"});
        }
        let c = (self.cfg)();
        let Some(url) = Self::url(&c) else { return json!({"ok": false, "error": "no url configured"}) };
        if !EVCC_MODES.contains(&mode) {
            return json!({"ok": false, "error": "invalid mode"});
        }
        let id = match Self::check_lp(lp) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let r = match join_url(&url, &format!("/api/loadpoints/{id}/mode/{mode}")) {
            Ok(u) => self.post_empty(&u, Self::timeout(&c)).await,
            Err(e) => Err(e),
        };
        match r {
            Ok(_) => {
                (self.log)("evcc_mode_set", json!({"loadpoint": id, "mode": mode}));
                if let Some(l) = self.lock().loadpoints.iter_mut().find(|l| l["id"].as_i64() == Some(id)) {
                    l["mode"] = json!(mode);
                }
                self.tick_later();
                json!({"ok": true, "mode": mode})
            }
            Err(e) => {
                (self.log)("evcc_mode_set_error", json!({"loadpoint": id, "mode": mode, "error": e}));
                json!({"ok": false, "error": e})
            }
        }
    }
    async fn set_max_current(&self, lp: i64, a: f64) -> Value {
        if self.io.read_only() {
            return json!({"ok": false, "error": "read_only"});
        }
        let c = (self.cfg)();
        let Some(url) = Self::url(&c) else { return json!({"ok": false, "error": "no url configured"}) };
        let id = match Self::check_lp(lp) {
            Ok(i) => i,
            Err(e) => return e,
        };
        if !a.is_finite() || !(6.0..=63.0).contains(&a) {
            return json!({"ok": false, "error": "invalid current"});
        }
        let an = crate::wallbox_io::n(a);
        let r = match join_url(&url, &format!("/api/loadpoints/{id}/maxcurrent/{}", dvhub_config::js::number_to_string(a))) {
            Ok(u) => self.post_empty(&u, Self::timeout(&c)).await,
            Err(e) => Err(e),
        };
        match r {
            Ok(_) => {
                (self.log)("evcc_maxcurrent_set", json!({"loadpoint": id, "currentA": an}));
                json!({"ok": true, "currentA": an})
            }
            Err(e) => {
                (self.log)("evcc_maxcurrent_set_error", json!({"loadpoint": id, "currentA": an, "error": e}));
                json!({"ok": false, "error": e})
            }
        }
    }
    async fn set_phases(&self, lp: i64, p: f64) -> Value {
        if self.io.read_only() {
            return json!({"ok": false, "error": "read_only"});
        }
        let c = (self.cfg)();
        let Some(url) = Self::url(&c) else { return json!({"ok": false, "error": "no url configured"}) };
        let id = match Self::check_lp(lp) {
            Ok(i) => i,
            Err(e) => return e,
        };
        if ![0.0, 1.0, 3.0].contains(&p) {
            return json!({"ok": false, "error": "invalid phases"});
        }
        let r = match join_url(&url, &format!("/api/loadpoints/{id}/phases/{}", p as i64)) {
            Ok(u) => self.post_empty(&u, Self::timeout(&c)).await,
            Err(e) => Err(e),
        };
        match r {
            Ok(_) => {
                (self.log)("evcc_phases_set", json!({"loadpoint": id, "phases": p as i64}));
                let mut s = self.lock();
                s.phase_write_seq += 1;
                let seq = s.phase_write_seq;
                s.phase_writes.insert(id, (p, seq));
                if let Some(l) = s.loadpoints.iter_mut().find(|l| l["id"].as_i64() == Some(id)) {
                    l["phasesConfigured"] = json!(p as i64);
                }
                drop(s);
                self.tick_later();
                json!({"ok": true, "phases": p as i64})
            }
            Err(e) => {
                (self.log)("evcc_phases_set_error", json!({"loadpoint": id, "phases": p as i64, "error": e}));
                json!({"ok": false, "error": e})
            }
        }
    }
    async fn refresh(&self) -> bool {
        self.tick().await;
        self.lock().last_error.is_none()
    }
}

//! Geräte-Dienst: Steckdosen/Zähler mit Live-Leistung (Node `services/devices/index.js` mit den Adaptern
//! `adapters/shelly-http.js` und `adapters/mqtt-generic.js` @84694cce).
//!
//! * Shelly Gen2/3: `GET http://<host>/rpc/Switch.GetStatus?id=0` je Gerät im eigenen Takt (Standard 30 s), nur
//!   `apower`, `aenergy.total`, `output`; offline nach 3 Fehlern; nur Adressen im eigenen Netz (SSRF-Regel wie Node).
//! * MQTT generisch: je Gerät ein Topic, flacher Schlüssel (`powerField`, `energyField`) oder reine Zahl; offline nach
//!   5 min ohne Nachricht.
//! * `managed` kommt aus der Konfig (nicht vom Adapter).
//! * Speichern in `device_readings` jede Minute (Tabelle wird vorher angelegt, nach 42P01 neu), Fehler einmal je
//!   Episode (`device_persist_error` → `device_persist_recovered`).
//!
//! Abweichung (A12, A-P08-23): Schalten (`Switch.Set`) ist ein HTTP-Schreibweg. Am `Ctx` geht er nur durchs Tor; das
//! Tor geht über `raw` mit `TargetKind::Http`; bei Fehlern bleibt das Relais, wie es ist.

use async_trait::async_trait;
use dvhub_config::js::{num, to_js_string, to_number};
use dvhub_core::ports::{MqttHandler, MqttHubPort};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub const DEFAULT_POLL_INTERVAL_SEC: f64 = 30.0;
pub const FETCH_TIMEOUT_MS: u64 = 5000;
pub const OFFLINE_AFTER_FAILURES: u32 = 3;
pub const MQTT_OFFLINE_THRESHOLD_MS: f64 = 5.0 * 60_000.0;
pub const PERSIST_INTERVAL_MS: u64 = 60_000;

pub const SCHEMA_SQL: &str = "CREATE TABLE IF NOT EXISTS device_readings (
    id BIGSERIAL PRIMARY KEY,
    device_id TEXT NOT NULL,
    ts_utc TIMESTAMPTZ NOT NULL DEFAULT now(),
    power_w DOUBLE PRECISION,
    energy_today_wh DOUBLE PRECISION,
    online BOOLEAN NOT NULL DEFAULT true,
    meta_json TEXT
  );
  CREATE INDEX IF NOT EXISTS idx_device_readings_device_ts ON device_readings(device_id, ts_utc);";

/// Node `PRIVATE_IP_RE` nach Abschneiden eines `:port`.
pub fn is_private_host(host_with_port: &str) -> bool {
    let host = match host_with_port.rfind(':') {
        Some(i) if i + 1 < host_with_port.len() && host_with_port[i + 1..].bytes().all(|b| b.is_ascii_digit()) => &host_with_port[..i],
        _ => host_with_port,
    };
    if host == "127.0.0.1" || host == "localhost" {
        return true;
    }
    let p: Vec<&str> = host.split('.').collect();
    let oct = |s: &str| (1..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if p.len() != 4 || !p.iter().all(|x| oct(x)) {
        return false;
    }
    match (p[0], p[1]) {
        ("192", "168") | ("10", _) => true,
        ("172", b) => b.len() == 2 && matches!(b.parse::<u8>(), Ok(16..=31)),
        _ => false,
    }
}

/// JS `parseFloat(str)`.
pub fn js_parse_float(s: &str) -> f64 {
    let t = s.trim_start_matches(dvhub_config::js::is_js_space);
    for lit in ["Infinity", "+Infinity"] {
        if t.starts_with(lit) {
            return f64::INFINITY;
        }
    }
    if t.starts_with("-Infinity") {
        return f64::NEG_INFINITY;
    }
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let ds = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut digits = i - ds;
    if i < b.len() && b[i] == b'.' {
        let f = i + 1;
        let mut j = f;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        digits += j - f;
        if digits > 0 {
            i = j;
        }
    }
    if digits == 0 {
        return f64::NAN;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let e = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > e {
            i = j;
        }
    }
    t[..i].parse().unwrap_or(f64::NAN)
}

/// HTTP des Shelly-Adapters: lesen (`write = false`) und schalten (`write = true`).
#[async_trait]
pub trait ShellyHttp: Send + Sync {
    /// GET → `(status, Rumpf)`; Fehler als Text (Node `e.message`).
    async fn get(&self, url: &str, timeout_ms: u64, write: bool) -> Result<(u16, String), String>;
}

/// Shelly am `Ctx`: lesen über `ctx.http.lan`, schalten (`Switch.Set`) nur durchs Tor – `submit_raw` mit Sendeaufruf,
/// Gerät `shelly`, Klasse `devices` (Stufe gibt `serve` frei, `dvhub`), Punkt `GET <URL ohne Anfrageteil>`.
pub struct CtxShellyHttp {
    ctx: dvhub_core::Ctx,
    dev: crate::gate_raw::GateDevice,
}

/// Gerätename der Shelly-Schalter im Tor.
pub const SHELLY_GATE_DEVICE: &str = "shelly";

impl CtxShellyHttp {
    pub fn new(ctx: dvhub_core::Ctx) -> Self {
        let dev = crate::gate_raw::GateDevice::new(
            ctx.gate.clone(),
            SHELLY_GATE_DEVICE,
            dvhub_gate::TargetClass::Devices,
            "devices",
            dvhub_record::write::Loop::DeviceBridge,
        );
        Self { ctx, dev }
    }
}

/// GET über `ctx.http.lan` mit Frist; Fehler als (nachweislich nicht gesendet?, Text wie Node `e.message`).
async fn shelly_get(ctx: &dvhub_core::Ctx, url: &str, timeout_ms: u64) -> Result<(u16, String), (bool, String)> {
    let rb = ctx.http.lan(reqwest::Method::GET, url).map_err(|e| (true, e.to_string()))?;
    let fut = async {
        let r = rb.send().await.map_err(|e| crate::gate_raw::classify_reqwest(&e))?;
        let status = r.status().as_u16();
        Ok((status, r.text().await.map_err(|e| (false, dvhub_core::outbound::error_text(&e)))?))
    };
    tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), fut)
        .await
        .unwrap_or_else(|_| Err((false, "This operation was aborted".into())))
}

#[async_trait]
impl ShellyHttp for CtxShellyHttp {
    async fn get(&self, url: &str, timeout_ms: u64, write: bool) -> Result<(u16, String), String> {
        if !write {
            return shelly_get(&self.ctx, url, timeout_ms).await.map_err(|(_, e)| e);
        }
        use crate::gate_raw::{http_outcome, http_point, url_for_event};
        let point = http_point("GET", url);
        let value = serde_json::json!(url.split_once('?').map_or("", |(_, q)| q));
        let wire = dvhub_record::write::Wire { url: Some(url_for_event(url)), method: Some("GET".into()), ..Default::default() };
        let slot: Arc<std::sync::Mutex<Option<Result<(u16, String), String>>>> = Arc::default();
        let (ctx, out, u) = (self.ctx.clone(), Arc::clone(&slot), url.to_string());
        let send: dvhub_gate::RawSend = Box::new(move || {
            Box::pin(async move {
                let r = shelly_get(&ctx, &u, timeout_ms).await;
                let ack = http_outcome(&r);
                if let Ok(mut g) = out.lock() {
                    *g = Some(r.map_err(|(_, e)| e));
                }
                ack
            })
        });
        let gate = self.dev.raw(&point, value, dvhub_record::write::TargetKind::Http, wire, send).await;
        let sent = slot.lock().ok().and_then(|mut g| g.take());
        match (sent, gate) {
            (Some(r), _) => r,
            (None, Err(e)) => Err(e),
            (None, Ok(())) => Err("Schreibtor: ok ohne Sendeaufruf".into()),
        }
    }
}

#[derive(Clone, Debug)]
struct Shelly {
    id: String,
    name: Value,
    host: String,
    poll_interval_sec: f64,
    power_w: Option<f64>,
    energy_wh: Option<f64>,
    output: Option<bool>,
    last_seen: f64,
    fail_count: u32,
    online: bool,
}

#[derive(Clone, Debug)]
struct MqttDev {
    id: String,
    name: Value,
    power_w: Option<f64>,
    energy_wh: Option<f64>,
    last_seen: f64,
}

pub type Log = Arc<dyn Fn(&str, Value, bool) + Send + Sync>;

/// Abhängigkeiten des Dienstes (Node `ctx` + Adapter-Draht).
#[derive(Clone)]
pub struct DeviceDeps {
    pub cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    pub log: Log,
    pub now: Arc<dyn Fn() -> f64 + Send + Sync>,
    pub http: Arc<dyn ShellyHttp>,
    pub hub: Option<Arc<dyn MqttHubPort>>,
    /// Lese-Modus (Node `isReadOnlyMode()`).
    pub read_only: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Not-Halt (Node `notHaltActive()`).
    pub halted: Arc<dyn Fn() -> bool + Send + Sync>,
    pub db: Option<dvhub_core::ports::Db>,
}

#[derive(Default)]
struct Inner {
    shelly: Vec<Shelly>,
    mqtt: Vec<MqttDev>,
    started_shelly: bool,
    started_mqtt: bool,
    schema_ready: bool,
    persist_failure: Option<(f64, u64)>,
}

/// Node `createDeviceService(ctx, hub)`.
pub struct DeviceService {
    deps: DeviceDeps,
    inner: Arc<Mutex<Inner>>,
}

fn opt(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

impl DeviceService {
    pub fn new(deps: DeviceDeps) -> Arc<Self> {
        Arc::new(Self { deps, inner: Arc::default() })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn log(&self, e: &str, d: Value) {
        (self.deps.log)(e, d, false);
    }

    /// Node `start()` ohne Takte: Schema, Adapter, erste Shelly-Abfrage. Liefert die Shelly-Kennungen mit Takt (s).
    pub async fn start(&self) -> Vec<(String, f64)> {
        if let Err(e) = self.ensure_schema().await
            && let Some(e) = e
        {
            (self.deps.log)("device_schema_error", json!({"error": e.0, "code": e.1}), true);
        }
        let cfg = (self.deps.cfg)();
        let devices: Vec<Value> = cfg.get("devices").and_then(Value::as_array).cloned().unwrap_or_default();
        if devices.is_empty() {
            self.log("device_service_skip", json!({"reason": "no devices configured"}));
            return Vec::new();
        }
        let mqtt: Vec<&Value> = devices.iter().filter(|d| d.get("adapter") == Some(&json!("mqtt-generic"))).collect();
        let shelly: Vec<&Value> = devices.iter().filter(|d| d.get("adapter") == Some(&json!("shelly-http"))).collect();
        if !mqtt.is_empty()
            && let Some(hub) = &self.deps.hub
        {
            self.start_mqtt(hub, &mqtt);
        }
        let mut timers = Vec::new();
        if !shelly.is_empty() {
            self.build_shelly(&shelly);
            let list: Vec<(String, f64)> = self.lock().shelly.iter().map(|d| (d.id.clone(), d.poll_interval_sec)).collect();
            for (id, _) in &list {
                self.poll_shelly(id).await;
            }
            if !list.is_empty() {
                self.log("shelly_http_started", json!({"count": list.len()}));
            }
            timers = list;
        }
        self.log("device_service_started", json!({"count": devices.len()}));
        timers
    }

    fn build_shelly(&self, cfgs: &[&Value]) {
        let mut out: Vec<Shelly> = Vec::new();
        for c in cfgs {
            let host = c.pointer("/shelly/host");
            let host_s = if dvhub_config::js::truthy(host) { to_js_string(host) } else { String::new() };
            if host_s.is_empty() || !is_private_host(&host_s) {
                let shown = if host_s.is_empty() { "(empty)".to_string() } else { host_s };
                self.log("shelly_ssrf_blocked", json!({"host": shown, "deviceId": c.get("id").cloned().unwrap_or(Value::Null)}));
                continue;
            }
            let pis = to_number(c.pointer("/shelly/pollIntervalSec"));
            let dev = Shelly {
                id: to_js_string(c.get("id")),
                name: c.get("name").cloned().unwrap_or(Value::Null),
                host: host_s,
                poll_interval_sec: if pis.is_nan() || pis == 0.0 { DEFAULT_POLL_INTERVAL_SEC } else { pis },
                power_w: None,
                energy_wh: None,
                output: None,
                last_seen: 0.0,
                fail_count: 0,
                online: false,
            };
            match out.iter_mut().find(|d| d.id == dev.id) {
                Some(d) => *d = dev,
                None => out.push(dev),
            }
        }
        let mut g = self.lock();
        g.shelly = out;
        g.started_shelly = true;
    }

    fn start_mqtt(&self, hub: &Arc<dyn MqttHubPort>, cfgs: &[&Value]) {
        let mut list: Vec<MqttDev> = Vec::new();
        for c in cfgs {
            let d = MqttDev {
                id: to_js_string(c.get("id")),
                name: c.get("name").cloned().unwrap_or(Value::Null),
                power_w: None,
                energy_wh: None,
                last_seen: 0.0,
            };
            match list.iter_mut().find(|x| x.id == d.id) {
                Some(x) => *x = d,
                None => list.push(d),
            }
        }
        {
            let mut g = self.lock();
            g.mqtt = list;
            g.started_mqtt = true;
        }
        for c in cfgs {
            let topic = to_js_string(c.pointer("/mqtt/topic"));
            let (inner, now, cfg) = (Arc::clone(&self.inner), Arc::clone(&self.deps.now), (*c).clone());
            let h: MqttHandler = Arc::new(move |_t: &str, payload: &[u8], _r: bool| {
                let (p, e) = mqtt_reading(&cfg, &String::from_utf8_lossy(payload));
                let id = to_js_string(cfg.get("id"));
                let mut g = inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(r) = g.mqtt.iter_mut().find(|r| r.id == id) {
                    r.power_w = p;
                    r.energy_wh = e;
                    r.last_seen = now();
                }
            });
            hub.subscribe(&topic, h);
        }
        self.log("mqtt_generic_started", json!({"count": cfgs.len()}));
    }

    /// Node `pollDevice(id)` (Shelly).
    pub async fn poll_shelly(&self, id: &str) {
        let Some(host) = self.lock().shelly.iter().find(|d| d.id == id).map(|d| d.host.clone()) else { return };
        let r = self.deps.http.get(&format!("http://{host}/rpc/Switch.GetStatus?id=0"), FETCH_TIMEOUT_MS, false).await;
        let parsed = r.and_then(|(status, body)| {
            if !(200..300).contains(&status) {
                return Err(format!("HTTP {status}"));
            }
            serde_json::from_str::<Value>(&body).map_err(|e| e.to_string())
        });
        let now = (self.deps.now)();
        let mut g = self.lock();
        let Some(d) = g.shelly.iter_mut().find(|d| d.id == id) else { return };
        match parsed {
            Ok(data) => {
                let fin = |v: Option<&Value>| {
                    let n = match v {
                        None => f64::NAN,
                        x => to_number(x),
                    };
                    n.is_finite().then_some(n)
                };
                d.power_w = fin(data.get("apower"));
                d.energy_wh = fin(data.pointer("/aenergy/total"));
                d.output = data.get("output").and_then(Value::as_bool);
                d.last_seen = now;
                d.fail_count = 0;
                d.online = true;
            }
            Err(_) => {
                d.fail_count += 1;
                if d.fail_count >= OFFLINE_AFTER_FAILURES {
                    d.online = false;
                }
            }
        }
    }

    async fn shelly_set(&self, id: &str, on: bool) -> Value {
        let Some(host) = self.lock().shelly.iter().find(|d| d.id == id).map(|d| d.host.clone()) else {
            return json!({"ok": false, "error": "unknown_device"});
        };
        let url = format!("http://{host}/rpc/Switch.Set?id=0&on={on}");
        let r = self
            .deps
            .http
            .get(&url, FETCH_TIMEOUT_MS, true)
            .await
            .and_then(|(s, _)| if (200..300).contains(&s) { Ok(()) } else { Err(format!("HTTP {s}")) });
        match r {
            Ok(()) => {
                self.poll_shelly(id).await;
                let output = self.lock().shelly.iter().find(|d| d.id == id).and_then(|d| d.output);
                self.log("shelly_set_ok", json!({"deviceId": id, "on": on, "output": output}));
                json!({"ok": true, "output": output})
            }
            Err(e) => {
                self.log("shelly_set_error", json!({"deviceId": id, "on": on, "error": e}));
                json!({"ok": false, "error": e})
            }
        }
    }

    /// Node `getDevices()`: Shelly zuerst, wenn beide Adapter laufen, gilt Nodes Reihenfolge (MQTT vor Shelly).
    pub fn devices(&self) -> Vec<Value> {
        let cfg = (self.deps.cfg)();
        let managed = |id: &str| {
            cfg.get("devices")
                .and_then(Value::as_array)
                .and_then(|l| l.iter().rev().find(|d| d.get("id").is_some_and(|x| to_js_string(Some(x)) == id && !x.is_null())))
                .is_some_and(|d| d.get("managed") == Some(&Value::Bool(true)))
        };
        let now = (self.deps.now)();
        let g = self.lock();
        let mut out = Vec::new();
        if g.started_mqtt {
            for r in &g.mqtt {
                out.push(json!({"id": r.id, "name": r.name, "powerW": opt(r.power_w), "energyTodayWh": opt(r.energy_wh),
                    "online": r.last_seen > 0.0 && now - r.last_seen < MQTT_OFFLINE_THRESHOLD_MS, "lastSeen": num(r.last_seen), "managed": managed(&r.id)}));
            }
        }
        if g.started_shelly {
            for d in &g.shelly {
                out.push(
                    json!({"id": d.id, "name": d.name, "powerW": opt(d.power_w), "energyTodayWh": opt(d.energy_wh), "output": d.output,
                    "switchable": true, "online": d.online, "lastSeen": num(d.last_seen), "managed": managed(&d.id)}),
                );
            }
        }
        out
    }

    /// Node `setDeviceOutput(id, on)`.
    pub async fn set_device_output(&self, id: &str, on: bool) -> Value {
        if (self.deps.read_only)() {
            return json!({"ok": false, "error": "read_only"});
        }
        if (self.deps.halted)() {
            return json!({"ok": false, "error": "emergency_stop_active"});
        }
        if self.lock().started_shelly {
            let r = self.shelly_set(id, on).await;
            if r["ok"] == json!(true) || r["error"] != json!("unknown_device") {
                return r;
            }
        }
        json!({"ok": false, "error": "device_not_found_or_not_switchable"})
    }

    async fn ensure_schema(&self) -> Result<(), Option<(String, Option<String>)>> {
        let Some(db) = &self.deps.db else { return Err(None) };
        let conn = db.conn().await.map_err(|e| Some((e.to_string(), None)))?;
        match conn.batch_execute(SCHEMA_SQL).await {
            Ok(()) => {
                self.lock().schema_ready = true;
                Ok(())
            }
            Err(e) => Err(Some((e.to_string(), e.code().map(|c| c.code().to_string())))),
        }
    }

    /// Node `persistReadings()`.
    pub async fn persist(&self) {
        let Some(db) = self.deps.db.clone() else { return };
        if !self.lock().schema_ready {
            let _ = self.ensure_schema().await;
        }
        let readings = self.devices();
        let mut first: Option<(String, String, Option<String>)> = None;
        let mut wrote = 0;
        for r in &readings {
            let mut res = insert(&db, r).await;
            if let Err((_, Some(code))) = &res
                && code == "42P01"
            {
                self.lock().schema_ready = false;
                if self.ensure_schema().await.is_ok() {
                    res = insert(&db, r).await;
                }
            }
            match res {
                Ok(()) => wrote += 1,
                Err((m, c)) => {
                    if first.is_none() {
                        first = Some((to_js_string(r.get("id")), m, c));
                    }
                }
            }
        }
        let now = (self.deps.now)();
        if let Some((id, m, c)) = first {
            let fresh = {
                let mut g = self.lock();
                let fresh = g.persist_failure.is_none();
                let e = g.persist_failure.get_or_insert((now, 0));
                e.1 += 1;
                fresh
            };
            if fresh {
                (self.deps.log)(
                    "device_persist_error",
                    json!({"device": id, "error": m, "code": c, "note": "Geräte-Verlauf wird nicht gespeichert; Meldung einmal je Episode, das Ende meldet device_persist_recovered"}),
                    true,
                );
            }
        } else if wrote > 0
            && let Some((since, failed)) = self.lock().persist_failure.take()
        {
            self.log(
                "device_persist_recovered",
                json!({"failed": failed, "minutes": num(crate::device_heater_load_reservation::js_round((now - since) / 60_000.0))}),
            );
        }
    }

    /// Node `GET /api/devices/:id` – Verlauf (288 Zeilen, neueste zuerst). `None` = keine Datenbank.
    pub async fn history(&self, id: &str) -> Option<Result<Vec<Value>, String>> {
        let db = self.deps.db.clone()?;
        let sql = "SELECT to_char(ts_utc AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS ts_utc, power_w, energy_today_wh, online \
                   FROM device_readings WHERE device_id = $1 ORDER BY ts_utc DESC LIMIT 288";
        let r = async {
            let conn = db.conn().await.map_err(|e| e.to_string())?;
            let rows = conn.query(sql, &[&id]).await.map_err(|e| e.to_string())?;
            Ok(rows
                .iter()
                .map(|row| {
                    let ts: Option<String> = row.get(0);
                    let p: Option<f64> = row.get(1);
                    let e: Option<f64> = row.get(2);
                    let o: bool = row.get(3);
                    json!({"ts_utc": ts, "power_w": opt(p), "energy_today_wh": opt(e), "online": o})
                })
                .collect())
        };
        Some(r.await)
    }
}

async fn insert(db: &dvhub_core::ports::Db, r: &Value) -> Result<(), (String, Option<String>)> {
    let conn = db.conn().await.map_err(|e| (e.to_string(), None))?;
    let id = to_js_string(r.get("id"));
    let p = r.get("powerW").and_then(Value::as_f64);
    let e = r.get("energyTodayWh").and_then(Value::as_f64);
    let online = r.get("online") == Some(&Value::Bool(true));
    let meta = r.get("output").filter(|o| !o.is_null()).map(|o| json!({"output": o}).to_string());
    conn.execute(
        "INSERT INTO device_readings (device_id, ts_utc, power_w, energy_today_wh, online, meta_json) VALUES ($1, now(), $2, $3, $4, $5)",
        &[&id, &p, &e, &online, &meta],
    )
    .await
    .map(|_| ())
    .map_err(|e| (e.to_string(), e.code().map(|c| c.code().to_string())))
}

/// Node `handleMessage` des MQTT-Adapters → `(powerW, energyTodayWh)`.
pub fn mqtt_reading(cfg: &Value, payload: &str) -> (Option<f64>, Option<f64>) {
    let safe = |v: Option<&Value>| match v {
        None | Some(Value::Null) => None,
        x => {
            let n = to_number(x);
            n.is_finite().then_some(n)
        }
    };
    if let Ok(mut j) = serde_json::from_str::<Value>(payload) {
        dvhub_config::js::normalize_numbers(&mut j);
        let key = |k: &str| {
            let f = cfg.pointer(&format!("/mqtt/{k}"));
            match f {
                None => "undefined".to_string(),
                x => to_js_string(x),
            }
        };
        let field = |k: &str| match &j {
            Value::Object(m) => m.get(&key(k)).cloned(),
            Value::Array(a) => dvhub_config::js::array_index(&key(k)).and_then(|i| a.get(i as usize).cloned()),
            _ => None,
        };
        if j.is_object() || j.is_array() {
            return (safe(field("powerField").as_ref()), safe(field("energyField").as_ref()));
        }
    }
    let n = js_parse_float(payload);
    (n.is_finite().then_some(n), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privat_und_parse_float() {
        for ok in ["192.168.1.5", "10.0.0.1:8080", "172.16.0.1", "172.31.255.1", "127.0.0.1", "localhost:80"] {
            assert!(is_private_host(ok), "{ok}");
        }
        for bad in ["172.32.0.1", "8.8.8.8", "127.0.0.2", "shelly.local", "192.168.1", "[::1]", "10.0.0.1:x"] {
            assert!(!is_private_host(bad), "{bad}");
        }
        assert_eq!(js_parse_float(" 125.3W"), 125.3);
        assert_eq!(js_parse_float("-.5e2x"), -50.0);
        assert!(js_parse_float("abc").is_nan());
        assert!(js_parse_float(".").is_nan());
        assert_eq!(js_parse_float("1e"), 1.0);
        assert_eq!(js_parse_float("Infinity"), f64::INFINITY);
    }
}

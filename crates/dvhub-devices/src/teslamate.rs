//! TeslaMate-MQTT-Abonnent (Node `services/mqtt/teslamate.js` @84694cce). Nur Anzeige, keine Fahrzeugsteuerung.
//!
//! Abonniert `<topicPrefix>/<carId>/#` (Standard `teslamate/cars/1/#`), hält 15 (+ `since`) Felder, historisiert jeden
//! Wert als `tesla_<topic>` (Aufzählungen zusätzlich als feste Zahl, `pluggedIn` 0/1), sät den Zwischenspeicher beim
//! Start aus der jüngsten Probe je Reihe (Zeitstempel der Probe, nie „jetzt“) und schreibt alle
//! `snapshotIntervalSec` (300 s) einen Schnappschuss in `tesla_snapshots`.
//!
//! Abweichungen: Historisieren über `ctx.ports.price_store.write_samples` (Node `telemetryStore.writeSamples`),
//! Säen über `ctx.ports.telemetry_query.query_series` (Zeilen `series_key`/`ts_utc`/`value_num` oder Node-Form).

use dvhub_config::js::{num, to_js_string, trim};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

/// (Topic, Feld, Art) in Node-Reihenfolge; Art: `s` Text, `n` Zahl, `b` `=== 'true'`.
pub const TOPIC_MAP: [(&str, &str, char); 16] = [
    ("display_name", "displayName", 's'),
    ("state", "state", 's'),
    ("since", "since", 's'),
    ("battery_level", "batteryLevel", 'n'),
    ("usable_battery_level", "usableBatteryLevel", 'n'),
    ("est_battery_range_km", "estRangeKm", 'n'),
    ("rated_battery_range_km", "ratedRangeKm", 'n'),
    ("plugged_in", "pluggedIn", 'b'),
    ("charging_state", "chargingState", 's'),
    ("charge_energy_added", "chargeEnergyAdded", 'n'),
    ("charge_limit_soc", "chargeLimitSoc", 'n'),
    ("charger_power", "chargerPower", 'n'),
    ("charger_voltage", "chargerVoltage", 'n'),
    ("charger_actual_current", "chargerCurrent", 'n'),
    ("geofence", "geofence", 's'),
    ("inside_temp", "insideTemp", 'n'),
];

pub const CACHE_KEYS: [&str; 15] = [
    "displayName",
    "state",
    "batteryLevel",
    "usableBatteryLevel",
    "estRangeKm",
    "ratedRangeKm",
    "pluggedIn",
    "chargingState",
    "chargeEnergyAdded",
    "chargeLimitSoc",
    "chargerPower",
    "chargerVoltage",
    "chargerCurrent",
    "geofence",
    "insideTemp",
];

const ENUM_STATE: [&str; 9] = ["", "asleep", "online", "offline", "charging", "driving", "suspended", "updating", "parked"];
const ENUM_CHARGING: [&str; 7] = ["", "Disconnected", "Charging", "Complete", "Stopped", "Starting", "NoPower"];

fn enum_list(field: &str) -> Option<&'static [&'static str]> {
    match field {
        "state" => Some(&ENUM_STATE),
        "chargingState" => Some(&ENUM_CHARGING),
        _ => None,
    }
}

/// Node `encodeEnum(field, str)`.
pub fn encode_enum(field: &str, s: &str) -> Option<f64> {
    let i = enum_list(field)?.iter().position(|x| *x == s)?;
    (i > 0).then_some(i as f64)
}

/// Node `decodeEnum(field, code)`.
pub fn decode_enum(field: &str, code: f64) -> Option<&'static str> {
    let l = enum_list(field)?;
    let i = crate::device_heater_load_reservation::js_round(code);
    (i.is_finite() && i > 0.0 && (i as usize) < l.len()).then(|| l[i as usize])
}

/// Reihen-Schlüssel `tesla_<topic>`.
pub fn series_key_for(cache_key: &str) -> String {
    let topic = TOPIC_MAP.iter().find(|(_, k, _)| *k == cache_key).map_or(cache_key, |(t, _, _)| t);
    format!("tesla_{topic}")
}

fn kind_of(cache_key: &str) -> Option<char> {
    TOPIC_MAP.iter().find(|(_, k, _)| *k == cache_key).map(|(_, _, c)| *c)
}

/// Abonniertes Topic aus der Konfig (`integrations.tesla`).
pub fn subscription_topic(cfg: &Value) -> String {
    format!("{}/{}/#", base(cfg), car_id(cfg))
}

fn tesla(cfg: &Value) -> Value {
    cfg.pointer("/integrations/tesla").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or_else(|| json!({}))
}

fn car_id(cfg: &Value) -> String {
    let t = tesla(cfg);
    let c = t.get("teslamateCarId");
    if dvhub_config::js::truthy(c) { to_js_string(c) } else { "1".into() }
}

fn base(cfg: &Value) -> String {
    let t = tesla(cfg);
    let p = t.get("topicPrefix");
    let s = if dvhub_config::js::truthy(p) { trim(&to_js_string(p)).to_string() } else { String::new() };
    let s = if s.is_empty() { "teslamate/cars".to_string() } else { s };
    s.trim_end_matches('/').to_string()
}

struct Inner {
    cache: Map<String, Value>,
    updated_at: Map<String, Value>,
    mono: std::collections::BTreeMap<String, f64>,
    last_update_at: Option<f64>,
}

pub type Rows = Arc<dyn Fn(Vec<Value>) + Send + Sync>;

/// Node `createTeslamateSubscriber(hub, ctx)` (ohne Hub: [`Self::handle_message`] bekommt die Nachrichten).
pub struct TeslaMate {
    cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    now: Arc<dyn Fn() -> f64 + Send + Sync>,
    mono: Arc<dyn Fn() -> f64 + Send + Sync>,
    historise: Option<Rows>,
    inner: Mutex<Inner>,
}

impl TeslaMate {
    pub fn new(
        cfg: Arc<dyn Fn() -> Value + Send + Sync>,
        now: Arc<dyn Fn() -> f64 + Send + Sync>,
        mono: Arc<dyn Fn() -> f64 + Send + Sync>,
        historise: Option<Rows>,
    ) -> Self {
        let cache = CACHE_KEYS.iter().map(|k| ((*k).to_string(), Value::Null)).collect();
        Self {
            cfg,
            now,
            mono,
            historise,
            inner: Mutex::new(Inner { cache, updated_at: Map::new(), mono: Default::default(), last_update_at: None }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn historise_field(&self, key: &str, value: &Value) {
        let Some(h) = &self.historise else { return };
        let (n, text) = match value {
            Value::Number(x) => (x.as_f64().filter(|v| v.is_finite()).map(num), None),
            Value::Bool(b) => (Some(json!(u8::from(*b))), Some(if *b { "true" } else { "false" }.to_string())),
            Value::String(s) => (encode_enum(key, s).map(num), Some(s.clone())),
            _ => (None, None),
        };
        if n.is_none() && text.is_none() {
            return;
        }
        let ts = dvhub_types::tz::iso_string((self.now)()).unwrap_or_default();
        h(vec![json!({
            "seriesKey": series_key_for(key), "scope": "live", "source": "teslamate", "quality": "raw", "ts": ts,
            "resolutionSeconds": 1, "value": n, "valueText": text, "unit": null, "meta": {"field": key},
        })]);
    }

    /// Node `handleMessage(topic, payload)`.
    pub fn handle_message(&self, topic: &str, payload: &[u8]) {
        let cfg = (self.cfg)();
        let prefix = format!("{}/{}/", base(&cfg), car_id(&cfg));
        let Some(field) = topic.strip_prefix(&prefix) else { return };
        let Some((_, key, kind)) = TOPIC_MAP.iter().find(|(t, _, _)| *t == field) else { return };
        let raw = String::from_utf8_lossy(payload);
        let raw = trim(&raw);
        let parsed = match kind {
            'n' => {
                if raw.is_empty() {
                    return;
                }
                let n = dvhub_config::js::string_to_number(raw);
                if !n.is_finite() {
                    return;
                }
                num(n)
            }
            'b' => Value::Bool(raw == "true"),
            _ => json!(raw),
        };
        let now = (self.now)();
        {
            let mut g = self.lock();
            g.cache.insert((*key).to_string(), parsed.clone());
            g.last_update_at = Some(now);
            g.updated_at.insert((*key).to_string(), json!(dvhub_types::tz::iso_string(now)));
            let m = (self.mono)();
            g.mono.insert((*key).to_string(), m);
        }
        self.historise_field(key, &parsed);
    }

    /// Node `seedCacheFromStore()` mit den Zeilen der Abfrage (aufsteigend). Liefert die Zahl gesäter Felder.
    pub fn seed(&self, rows: &[Value]) -> usize {
        let mut latest: Map<String, Value> = Map::new();
        for r in rows {
            let k = r.get("key").or_else(|| r.get("series_key")).and_then(Value::as_str);
            if let Some(k) = k {
                latest.insert(k.to_string(), r.clone());
            }
        }
        let mut seeded = 0;
        let mut newest: Option<f64> = None;
        let mut g = self.lock();
        for key in CACHE_KEYS {
            let Some(row) = latest.get(&series_key_for(key)) else { continue };
            let v = row.get("value").or_else(|| row.get("value_num")).filter(|v| !v.is_null());
            let Some(v) = v else { continue };
            let x = dvhub_config::js::to_number(Some(v));
            let restored = match kind_of(key) {
                Some('n') => x.is_finite().then(|| num(x)),
                Some('b') => Some(Value::Bool(x == 1.0)),
                _ => decode_enum(key, x).map(|s| json!(s)),
            };
            let Some(restored) = restored else { continue };
            g.cache.insert(key.to_string(), restored);
            seeded += 1;
            let ts = row.get("ts").or_else(|| row.get("ts_utc")).and_then(|t| {
                crate::device_heater_load_reservation::to_ms(Some(t))
                    .is_finite()
                    .then(|| crate::device_heater_load_reservation::to_ms(Some(t)))
            });
            if let Some(ts) = ts {
                g.updated_at.insert(key.to_string(), json!(dvhub_types::tz::iso_string(ts)));
                g.mono.remove(key);
                if newest.is_none_or(|n| ts > n) {
                    newest = Some(ts);
                }
            }
        }
        if seeded > 0
            && let Some(n) = newest
        {
            g.last_update_at = Some(n);
        }
        seeded
    }

    /// Node `getState()`.
    pub fn state(&self) -> Value {
        Value::Object(self.lock().cache.clone())
    }

    /// Node `getFieldUpdatedAt()` (ISO-Zeiten).
    pub fn field_updated_at(&self) -> Value {
        Value::Object(self.lock().updated_at.clone())
    }

    /// Monotones Alter (ms) eines live empfangenen Felds (A26); `None` = gesät oder nie empfangen.
    pub fn mono_age(&self, key: &str) -> Option<f64> {
        let m = *self.lock().mono.get(key)?;
        Some((self.mono)() - m)
    }

    /// Node `lastUpdateAt` (ms).
    pub fn last_update_at(&self) -> Option<f64> {
        self.lock().last_update_at
    }

    /// Node `getSubscriptionTopic()`.
    pub fn subscription_topic(&self) -> String {
        subscription_topic(&(self.cfg)())
    }

    /// Parameter des Schnappschusses (Node `persistSnapshot`); `None` = noch nichts da.
    pub fn snapshot_params(&self) -> Option<(i32, Value, String)> {
        let g = self.lock();
        let c = &g.cache;
        if c["batteryLevel"].is_null() && c["state"].is_null() {
            return None;
        }
        let cid = dvhub_config::js::to_number(Some(&json!(car_id(&(self.cfg)()))));
        let meta = json!({"displayName": c["displayName"], "ratedRangeKm": c["ratedRangeKm"], "chargerVoltage": c["chargerVoltage"], "chargerCurrent": c["chargerCurrent"]});
        Some((if cid.is_finite() { cid as i32 } else { 1 }, Value::Object(c.clone()), meta.to_string()))
    }
}

pub const SCHEMA_SQL: &str = "CREATE TABLE IF NOT EXISTS tesla_snapshots (
    id BIGSERIAL PRIMARY KEY, car_id INTEGER NOT NULL DEFAULT 1, ts_utc TIMESTAMPTZ NOT NULL DEFAULT now(),
    battery_level DOUBLE PRECISION, usable_battery_level DOUBLE PRECISION, est_range_km DOUBLE PRECISION, state TEXT,
    charging_state TEXT, charger_power_kw DOUBLE PRECISION, charge_energy_added_kwh DOUBLE PRECISION,
    charge_limit_soc DOUBLE PRECISION, plugged_in BOOLEAN, geofence TEXT, inside_temp_c DOUBLE PRECISION, meta_json TEXT,
    CONSTRAINT tesla_snapshots_battery_level_range CHECK (battery_level IS NULL OR (battery_level >= 0 AND battery_level <= 100)),
    CONSTRAINT tesla_snapshots_usable_battery_range CHECK (usable_battery_level IS NULL OR (usable_battery_level >= 0 AND usable_battery_level <= 100)),
    CONSTRAINT tesla_snapshots_charge_limit_range CHECK (charge_limit_soc IS NULL OR (charge_limit_soc >= 0 AND charge_limit_soc <= 100)),
    CONSTRAINT tesla_snapshots_state_enum CHECK (state IS NULL OR state IN ('asleep', 'online', 'offline', 'charging', 'driving')),
    CONSTRAINT tesla_snapshots_charging_state_enum CHECK (charging_state IS NULL OR charging_state IN ('Disconnected', 'Charging', 'Complete', 'Stopped', 'Starting', 'NoPower')),
    CONSTRAINT tesla_snapshots_unique_car_ts UNIQUE (car_id, ts_utc)
  );";

/// Schnappschuss schreiben (Node `persistSnapshot`, parametrisiert).
pub async fn persist_snapshot(db: &dvhub_core::ports::Db, t: &TeslaMate) -> Result<(), String> {
    let Some((car, c, meta)) = t.snapshot_params() else { return Ok(()) };
    let f = |k: &str| c.get(k).and_then(Value::as_f64);
    let s = |k: &str| c.get(k).and_then(Value::as_str).map(str::to_string);
    let conn = db.conn().await.map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO tesla_snapshots (car_id, battery_level, usable_battery_level, est_range_km, state, charging_state, charger_power_kw, \
         charge_energy_added_kwh, charge_limit_soc, plugged_in, geofence, inside_temp_c, meta_json) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
        &[
            &car,
            &f("batteryLevel"),
            &f("usableBatteryLevel"),
            &f("estRangeKm"),
            &s("state"),
            &s("chargingState"),
            &f("chargerPower"),
            &f("chargeEnergyAdded"),
            &f("chargeLimitSoc"),
            &c.get("pluggedIn").and_then(Value::as_bool),
            &s("geofence"),
            &f("insideTemp"),
            &meta,
        ],
    )
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

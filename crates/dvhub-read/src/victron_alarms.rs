//! Victron-Gerätealarme (VE.Bus + Batterie/BMS) für das Banner: `victron-alarms.js` @ 84694cce (Katalog, Dekodierung,
//! Aufbereitung) und der Alarm-Takt aus `polling.js` `pollVictronAlarms` (gedrosselt, Rückstau, Gesundheitssperre).
//! Nur Anzeige, kein Steuerweg.

use dvhub_config::js::{num, number_to_string, to_number, truthy};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::cmp::Ordering;

/// Dekodierart eines Alarms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Kind {
    /// 0 = ok, 1 = Warnung, ≥ 2 = Alarm.
    #[serde(rename = "ova")]
    Ova,
    /// 0 = ok, sonst Alarm.
    #[serde(rename = "na")]
    Na,
    /// 0 = ok, 1 = Vor-Alarm, ≥ 2 = Alarm.
    #[serde(rename = "pre")]
    Pre,
    /// 0 = ok, sonst Alarm.
    #[serde(rename = "bool")]
    Bool,
    /// 0 = ok, sonst Alarm mit Klartext.
    #[serde(rename = "vebusError")]
    VebusError,
}

/// Eintrag im Register-Katalog.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct RegEntry {
    pub addr: u16,
    pub key: &'static str,
    pub label: &'static str,
    pub kind: Kind,
}

/// Eintrag im dbus-Katalog (MQTT).
#[derive(Debug, Clone, Copy, Serialize)]
pub struct DbusEntry {
    pub path: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub kind: Kind,
}

/// Registerblock (ein Blocklesen je Dienst).
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Block {
    pub start: u16,
    pub count: u16,
}

pub const VEBUS_BLOCK: Block = Block { start: 31, count: 64 };
pub const BATTERY_BLOCK: Block = Block { start: 267, count: 63 };

pub fn vebus_error_text(v: f64) -> Option<&'static str> {
    Some(match v as i64 {
        _ if v.fract() != 0.0 => return None,
        1 => "Gerät abgeschaltet (andere Phase aus)",
        2 => "MK2-Typen gemischt",
        3 => "Nicht alle erwarteten Geräte gefunden",
        4 => "Kein weiteres Gerät erkannt",
        5 => "Überspannung an AC-Ausgang",
        6 => "Fehler im DDC-Programm",
        7 => "VE.Bus BMS verbunden, aber Assistant fehlt",
        10 => "Zeit-Synchronisationsproblem",
        14 => "Gerät kann keine Daten senden",
        16 => "Dongle fehlt",
        17 => "Master ausgefallen, Slave übernahm",
        18 => "AC-Überspannung am Slave-Ausgang",
        22 => "Gerät kann nicht als Slave arbeiten",
        24 => "Umschalt-Schutz ausgelöst",
        25 => "Firmware-Inkompatibilität",
        26 => "Interner Fehler",
        _ => return None,
    })
}

macro_rules! reg {
    ($a:expr, $k:expr, $l:expr, $t:ident) => {
        RegEntry { addr: $a, key: $k, label: $l, kind: Kind::$t }
    };
}
macro_rules! dbus {
    ($p:expr, $k:expr, $l:expr, $t:ident) => {
        DbusEntry { path: $p, key: $k, label: $l, kind: Kind::$t }
    };
}

pub const VEBUS_CATALOG: [RegEntry; 9] = [
    reg!(32, "vebus.error", "VE.Bus-Fehler", VebusError),
    reg!(34, "vebus.highTemp", "Wechselrichter: Übertemperatur", Ova),
    reg!(35, "vebus.lowBattery", "Wechselrichter: Batterie schwach", Ova),
    reg!(36, "vebus.overload", "Wechselrichter: Überlast", Ova),
    reg!(42, "vebus.tempSensor", "Temperatursensor-Fehler", Ova),
    reg!(43, "vebus.voltSensor", "Spannungssensor-Fehler", Ova),
    reg!(60, "vebus.bmsError", "VE.Bus BMS-Fehler", Bool),
    reg!(64, "vebus.gridLost", "Netz verloren (GridLost)", Na),
    reg!(94, "vebus.bmsPreAlarm", "BMS Vor-Alarm", Pre),
];

pub const BATTERY_CATALOG: [RegEntry; 19] = [
    reg!(267, "batt.alarm", "Batterie: allgemeiner Alarm", Na),
    reg!(268, "batt.lowVoltage", "Batterie: Unterspannung", Na),
    reg!(269, "batt.highVoltage", "Batterie: Überspannung", Na),
    reg!(272, "batt.lowSoc", "Batterie: Ladezustand niedrig", Na),
    reg!(273, "batt.lowTemp", "Batterie: Untertemperatur", Na),
    reg!(274, "batt.highTemp", "Batterie: Übertemperatur", Na),
    reg!(275, "batt.midVoltage", "Batterie: Mittenspannungs-Abweichung", Na),
    reg!(278, "batt.fuseBlown", "Batterie: Sicherung ausgelöst", Na),
    reg!(279, "batt.highInternalTemp", "Batterie: interne Übertemperatur", Na),
    reg!(320, "batt.highChargeCurrent", "Batterie: Ladestrom zu hoch", Na),
    reg!(321, "batt.highDischargeCurrent", "Batterie: Entladestrom zu hoch", Na),
    reg!(322, "batt.cellImbalance", "Batterie: Zell-Ungleichgewicht", Na),
    reg!(323, "batt.internalFailure", "Batterie: interner Fehler", Na),
    reg!(324, "batt.highChargeTemp", "Batterie: Ladetemperatur zu hoch", Na),
    reg!(325, "batt.lowChargeTemp", "Batterie: Ladetemperatur zu niedrig", Na),
    reg!(326, "batt.lowCellVoltage", "Batterie: Zellspannung niedrig", Pre),
    reg!(327, "batt.bmsCable", "Batterie: BMS-Kabel", Ova),
    reg!(328, "batt.contactor", "Batterie: Schütz", Ova),
    reg!(329, "batt.highCurrent", "Batterie: Strom zu hoch", Ova),
];

pub const VEBUS_DBUS_CATALOG: [DbusEntry; 13] = [
    dbus!("VebusError", "vebus.error", "VE.Bus-Fehler", VebusError),
    dbus!("Alarms/HighTemperature", "vebus.highTemp", "Wechselrichter: Übertemperatur", Ova),
    dbus!("Alarms/LowBattery", "vebus.lowBattery", "Wechselrichter: Batterie schwach", Ova),
    dbus!("Alarms/Overload", "vebus.overload", "Wechselrichter: Überlast", Ova),
    dbus!("Alarms/TemperatureSensor", "vebus.tempSensor", "Temperatursensor-Fehler", Ova),
    dbus!("Alarms/VoltageSensor", "vebus.voltSensor", "Spannungssensor-Fehler", Ova),
    dbus!("Alarms/GridLost", "vebus.gridLost", "Netz verloren (GridLost)", Na),
    dbus!("Alarms/BmsPreAlarm", "vebus.bmsPreAlarm", "BMS Vor-Alarm", Pre),
    dbus!("Alarms/BmsConnectionLost", "vebus.bmsConnectionLost", "VE.Bus: BMS-Verbindung verloren", Na),
    dbus!("Alarms/Ripple", "vebus.ripple", "Wechselrichter: DC-Welligkeit", Ova),
    dbus!("Alarms/HighDcVoltage", "vebus.highDcVoltage", "Wechselrichter: DC-Überspannung", Ova),
    dbus!("Alarms/HighDcCurrent", "vebus.highDcCurrent", "Wechselrichter: DC-Strom zu hoch", Ova),
    dbus!("Alarms/PhaseRotation", "vebus.phaseRotation", "Wechselrichter: Phasenfolge", Ova),
];

pub const BATTERY_DBUS_CATALOG: [DbusEntry; 16] = [
    dbus!("Alarms/Alarm", "batt.alarm", "Batterie: allgemeiner Alarm", Na),
    dbus!("Alarms/LowVoltage", "batt.lowVoltage", "Batterie: Unterspannung", Na),
    dbus!("Alarms/HighVoltage", "batt.highVoltage", "Batterie: Überspannung", Na),
    dbus!("Alarms/LowSoc", "batt.lowSoc", "Batterie: Ladezustand niedrig", Na),
    dbus!("Alarms/LowTemperature", "batt.lowTemp", "Batterie: Untertemperatur", Na),
    dbus!("Alarms/HighTemperature", "batt.highTemp", "Batterie: Übertemperatur", Na),
    dbus!("Alarms/HighChargeCurrent", "batt.highChargeCurrent", "Batterie: Ladestrom zu hoch", Na),
    dbus!("Alarms/HighDischargeCurrent", "batt.highDischargeCurrent", "Batterie: Entladestrom zu hoch", Na),
    dbus!("Alarms/CellImbalance", "batt.cellImbalance", "Batterie: Zell-Ungleichgewicht", Na),
    dbus!("Alarms/InternalFailure", "batt.internalFailure", "Batterie: interner Fehler", Na),
    dbus!("Alarms/HighChargeTemperature", "batt.highChargeTemp", "Batterie: Ladetemperatur zu hoch", Na),
    dbus!("Alarms/LowChargeTemperature", "batt.lowChargeTemp", "Batterie: Ladetemperatur zu niedrig", Na),
    dbus!("Alarms/LowCellVoltage", "batt.lowCellVoltage", "Batterie: Zellspannung niedrig", Pre),
    dbus!("Alarms/HighCellVoltage", "batt.highCellVoltage", "Batterie: Zellspannung hoch", Na),
    dbus!("Alarms/ChargeBlocked", "batt.chargeBlocked", "Batterie: Laden gesperrt", Na),
    dbus!("Alarms/DischargeBlocked", "batt.dischargeBlocked", "Batterie: Entladen gesperrt", Na),
];

/// Ergebnis von [`decode_alarm_value`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Decoded {
    pub severity: u8,
    pub active: bool,
    pub text: Option<String>,
}

/// `decodeAlarmValue(entry, raw)`; `kind = None` ist eine unbekannte Art (Vorgabe: 0 = ok, sonst Alarm).
pub fn decode_alarm_value(kind: Option<Kind>, raw: Option<&Value>) -> Decoded {
    let n = to_number(raw);
    let v = if n.is_finite() { n } else { 0.0 };
    let (severity, text) = match kind {
        Some(Kind::Ova | Kind::Pre) => (
            if v <= 0.0 {
                0
            } else if v == 1.0 {
                1
            } else {
                2
            },
            None,
        ),
        Some(Kind::VebusError) if v != 0.0 => {
            (2, Some(vebus_error_text(v).map_or_else(|| format!("Fehler-Code {}", number_to_string(v)), str::to_string)))
        }
        Some(Kind::VebusError) => (0, None),
        Some(Kind::Na | Kind::Bool) | None => (if v <= 0.0 { 0 } else { 2 }, None),
    };
    Decoded { severity, active: severity > 0, text }
}

/// Ein aktiver Alarm.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActiveAlarm {
    pub key: String,
    pub label: String,
    pub severity: u8,
    pub text: Option<String>,
    pub unit: &'static str,
    pub raw: f64,
    pub since: Value,
}

/// `String.prototype.localeCompare` für die ASCII-Schlüssel des Katalogs (ICU-Wurzel: erst ohne Groß/klein, dann
/// klein vor groß).
fn locale_cmp(a: &str, b: &str) -> Ordering {
    a.to_ascii_lowercase()
        .cmp(&b.to_ascii_lowercase())
        .then_with(|| a.bytes().zip(b.bytes()).find(|(x, y)| x != y).map_or(Ordering::Equal, |(x, y)| y.cmp(&x)))
}

fn prev_since(prev: &[Value], key: &str) -> Option<Value> {
    // Letzter Eintrag je Schlüssel gewinnt (Node: prevByKey[a.key] = a).
    prev.iter()
        .rfind(|a| truthy(a.get("key")) && a.get("key").and_then(Value::as_str) == Some(key))
        .and_then(|a| a.get("since").filter(|s| truthy(Some(s))).cloned())
}

fn sort(out: &mut [ActiveAlarm]) {
    out.sort_by(|a, b| b.severity.cmp(&a.severity).then_with(|| locale_cmp(&a.key, &b.key)));
}

fn now_iso(now_ms: f64) -> Value {
    dvhub_types::tz::iso_string(now_ms).map_or(Value::Null, Value::String)
}

/// `buildActiveAlarms({ vebus, battery }, prevActive, now)`: Blöcke (oder `None` = nicht gelesen) → aktive Alarme.
pub fn build_active_alarms(vebus: Option<&[Value]>, battery: Option<&[Value]>, prev: &[Value], now_ms: f64) -> Vec<ActiveAlarm> {
    let iso = now_iso(now_ms);
    let mut out = Vec::new();
    let mut scan = |block: Option<&[Value]>, start: u16, cat: &[RegEntry], unit: &'static str| {
        let Some(block) = block else { return };
        for e in cat {
            let idx = usize::from(e.addr - start);
            let Some(raw) = block.get(idx) else { continue };
            let d = decode_alarm_value(Some(e.kind), Some(raw));
            if !d.active {
                continue;
            }
            let r = to_number(Some(raw));
            out.push(ActiveAlarm {
                key: e.key.into(),
                label: e.label.into(),
                severity: d.severity,
                text: d.text,
                unit,
                raw: if r.is_nan() || r == 0.0 { 0.0 } else { r },
                since: prev_since(prev, e.key).unwrap_or_else(|| iso.clone()),
            });
        }
    };
    scan(vebus, VEBUS_BLOCK.start, &VEBUS_CATALOG, "vebus");
    scan(battery, BATTERY_BLOCK.start, &BATTERY_CATALOG, "battery");
    sort(&mut out);
    out
}

/// `buildActiveAlarmsFromDbus(values, prevActive, now)`: fehlender Pfad oder `null` trägt nichts bei.
pub fn build_active_alarms_from_dbus(values: &Value, prev: &[Value], now_ms: f64) -> Vec<ActiveAlarm> {
    let iso = now_iso(now_ms);
    let mut out = Vec::new();
    let mut scan = |map: Option<&Value>, cat: &[DbusEntry], unit: &'static str| {
        let Some(Value::Object(m)) = map else { return };
        for e in cat {
            let Some(raw) = m.get(e.path) else { continue };
            if raw.is_null() {
                continue;
            }
            let d = decode_alarm_value(Some(e.kind), Some(raw));
            if !d.active {
                continue;
            }
            let r = to_number(Some(raw));
            out.push(ActiveAlarm {
                key: e.key.into(),
                label: e.label.into(),
                severity: d.severity,
                text: d.text,
                unit,
                raw: if r.is_nan() || r == 0.0 { 0.0 } else { r },
                since: prev_since(prev, e.key).unwrap_or_else(|| iso.clone()),
            });
        }
    };
    scan(values.get("vebus"), &VEBUS_DBUS_CATALOG, "vebus");
    scan(values.get("battery"), &BATTERY_DBUS_CATALOG, "battery");
    sort(&mut out);
    out
}

/// `maxSeverity(active)` (JS-`Math.max`: NaN steckt an).
pub fn max_severity(active: &[Value]) -> f64 {
    active.iter().fold(0.0, |m: f64, a| {
        let s = a.get("severity").filter(|s| truthy(Some(s)));
        let v = s.map_or(0.0, |s| to_number(Some(s)));
        if m.is_nan() || v.is_nan() { f64::NAN } else { m.max(v) }
    })
}

/// `buildVictronAlarmsPayload(alarmsState, now, pollIntervalMs)` für `/api/status.victronAlarms` (`dvhub-api`): veraltet, wenn
/// die letzte Lesung älter als `max(90 s, 3 × Takt)` ist.
pub fn build_victron_alarms_payload(state: Option<&Value>, now_ms: f64, poll_interval_ms: Option<&Value>) -> Value {
    let a = state.filter(|v| v.is_object());
    let Some(a) = a.filter(|a| a.get("configured") != Some(&Value::Bool(false))) else {
        return json!({ "configured": false, "active": [], "updatedAt": null, "ageMs": null, "stale": false, "severity": 0 });
    };
    let active: Vec<Value> = a.get("active").and_then(Value::as_array).cloned().unwrap_or_default();
    let updated = a.get("updatedAt").filter(|u| truthy(Some(u))).cloned();
    let age = updated.as_ref().map(|u| {
        let t = match u {
            Value::String(s) => crate::telemetry_runtime::parse_iso_ms(s).map_or(f64::NAN, |x| x as f64),
            other => to_number(Some(other)),
        };
        let d = now_ms - t;
        if d.is_nan() { f64::NAN } else { d.max(0.0) }
    });
    let iv = to_number(poll_interval_ms);
    let base = if iv == 0.0 || iv.is_nan() { 30_000.0 } else { iv };
    let thr = (base * 3.0).max(90_000.0);
    let stale = age.is_none_or(|x| x > thr);
    let sev = max_severity(&active);
    let mut o = Map::new();
    o.insert("configured".into(), Value::Bool(true));
    o.insert("active".into(), Value::Array(active));
    o.insert("updatedAt".into(), updated.unwrap_or(Value::Null));
    o.insert("ageMs".into(), age.map_or(Value::Null, num));
    o.insert("stale".into(), Value::Bool(stale));
    o.insert("severity".into(), num(sev));
    Value::Object(o)
}

/// `alarmUnitIdOrNull(v)`: ganzzahlig 1–255, sonst `None` (`null`/`''` ausdrücklich `None`).
pub fn alarm_unit_id(v: Option<&Value>) -> Option<u8> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        other => {
            let n = to_number(other);
            (n.fract() == 0.0 && (1.0..=255.0).contains(&n)).then_some(n as u8)
        }
    }
}

/// Der Alarm-Takt (`pollVictronAlarms` in `polling.js`): Grundtakt ≥ 60 s (Vorgabe 120 s) plus anpassbarer Zuschlag
/// (langsamer Lauf verdoppelt bis 15 min, Fehler bis 60 min, schnelle Läufe bauen 25 % ab), keine Lesung solange der
/// Zähler-Poll Fehler meldet. Zeiten monoton (A24; Node: Wanduhr).
#[derive(Debug, Default)]
pub struct AlarmPoller {
    last_poll_mono_ms: Option<f64>,
    dyn_ms: f64,
    /// `state.victron.alarms` (`{ configured, active, updatedAt }`), `None` bis zum ersten Lauf.
    pub state: Option<Value>,
}

/// Eingaben eines Alarm-Laufs.
pub struct AlarmTick<'a> {
    pub cfg: &'a Value,
    pub transport_mqtt: bool,
    /// MQTT-dbus-Werte (`transport.getAlarmValues()`), `None` = keine frischen Werte.
    pub dbus_values: Option<&'a Value>,
    pub meter_consecutive_errors: f64,
    pub wall_ms: i64,
}

impl AlarmPoller {
    pub fn dyn_ms(&self) -> f64 {
        self.dyn_ms
    }

    fn prev_active(&self) -> Vec<Value> {
        self.state.as_ref().and_then(|s| s.get("active")).and_then(Value::as_array).cloned().unwrap_or_default()
    }

    fn mark_configured(&mut self) {
        let mut s = match self.state.take() {
            Some(Value::Object(o)) => o,
            _ => {
                let mut o = Map::new();
                o.insert("active".into(), json!([]));
                o
            }
        };
        s.insert("configured".into(), Value::Bool(true));
        self.state = Some(Value::Object(s));
    }

    /// Ein Lauf nach dem Poll-Takt. `mono_ms` misst Drosselung und Laufzeit; `log(event, details)` wie `pushLog`.
    pub async fn tick<S: dvhub_drivers::poller::RegisterSource>(
        &mut self,
        t: AlarmTick<'_>,
        src: &S,
        mono_ms: &(dyn Fn() -> f64 + Send + Sync),
        log: &(dyn Fn(&str, Value) + Send + Sync),
    ) {
        let victron = t.cfg.get("victron");
        let Some(a) = victron.and_then(|v| v.get("alarms")).filter(|a| truthy(Some(a))) else { return };
        if a.get("enabled") == Some(&Value::Bool(false)) {
            return;
        }
        if t.transport_mqtt {
            let Some(values) = t.dbus_values else {
                self.mark_configured();
                return;
            };
            let active = build_active_alarms_from_dbus(values, &self.prev_active(), t.wall_ms as f64);
            self.state = Some(json!({ "configured": true, "active": active, "updatedAt": now_iso(t.wall_ms as f64) }));
            return;
        }
        let vebus_id = alarm_unit_id(a.get("vebusUnitId"));
        let battery_id = alarm_unit_id(a.get("batteryUnitId"));
        if vebus_id.is_none() && battery_id.is_none() {
            let updated = self.state.as_ref().and_then(|s| s.get("updatedAt")).filter(|u| truthy(Some(u))).cloned().unwrap_or(Value::Null);
            self.state = Some(json!({ "configured": false, "active": [], "updatedAt": updated }));
            return;
        }
        let iv = to_number(a.get("pollIntervalMs"));
        let base = (if iv == 0.0 || iv.is_nan() { 120_000.0 } else { iv }).max(60_000.0);
        let interval = base + self.dyn_ms;
        let now = mono_ms();
        if self.last_poll_mono_ms.is_some_and(|l| now - l < interval) {
            return;
        }
        if t.meter_consecutive_errors > 0.0 {
            self.last_poll_mono_ms = Some(now);
            return;
        }
        self.last_poll_mono_ms = Some(now);
        let t0 = mono_ms();
        let host = dvhub_config::js::to_js_string(victron.and_then(|v| v.get("host")));
        let port = {
            let p = to_number(victron.and_then(|v| v.get("port")));
            if p.is_finite() && p > 0.0 && p <= 65535.0 { p as u16 } else { 502 }
        };
        let timeout = {
            let x = to_number(a.get("timeoutMs"));
            if x == 0.0 || x.is_nan() { 1500.0 } else { x }
        };
        let read = |unit: u8, b: Block| {
            let req = dvhub_io::modbus::ReadRequest {
                host: host.clone(),
                port,
                unit_id: unit,
                fc: 4,
                address: b.start,
                quantity: b.count,
                timeout_ms: Some(timeout.max(1.0) as u64),
            };
            let f = src.read(req);
            async move { f.await.ok().map(|r| r.into_iter().map(Value::from).collect::<Vec<Value>>()) }
        };
        let vebus = match vebus_id {
            Some(u) => read(u, VEBUS_BLOCK).await,
            None => None,
        };
        let battery = match battery_id {
            Some(u) => read(u, BATTERY_BLOCK).await,
            None => None,
        };
        let cycle_ms = mono_ms() - t0;
        let failed = (vebus_id.is_some() && vebus.is_none()) || (battery_id.is_some() && battery.is_none());
        if failed {
            let doubled = self.dyn_ms * 2.0;
            let next = (if doubled == 0.0 { 300_000.0 } else { doubled }).clamp(300_000.0, 3_600_000.0);
            if next != self.dyn_ms {
                log("victron_alarm_poll_backoff", json!({ "cycleMs": num(cycle_ms), "nextIntervalMs": num(base + next) }));
            }
            self.dyn_ms = next;
            self.mark_configured();
            return;
        }
        if cycle_ms > 1500.0 {
            let doubled = self.dyn_ms * 2.0;
            self.dyn_ms = (if doubled == 0.0 { 60_000.0 } else { doubled }).clamp(60_000.0, 900_000.0);
        } else {
            self.dyn_ms = if self.dyn_ms > 1000.0 { dvhub_types::js::math_round(self.dyn_ms * 0.75) } else { 0.0 };
        }
        let active = build_active_alarms(vebus.as_deref(), battery.as_deref(), &self.prev_active(), t.wall_ms as f64);
        self.state = Some(json!({ "configured": true, "active": active, "updatedAt": now_iso(t.wall_ms as f64) }));
    }
}

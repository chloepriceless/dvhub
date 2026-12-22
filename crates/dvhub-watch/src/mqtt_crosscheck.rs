//! T-CROSSCHECK Zweitquellen-Kreuzprobe MQTT ↔ Modbus (Node `services/mqtt-crosscheck.js` @84694cce).
//!
//! Anlass 24.07.2026: der GX-Modbus-Dienst lieferte 2,5 h einen falschen, in sich stimmigen Weltzustand. Sehen kann
//! das nur eine Quelle außerhalb von `dbus-modbustcp`: MQTT (`dbus-mqtt`) spiegelt denselben dbus wie das Display. Im
//! Normalbetrieb stimmen beide auf den Watt überein – jede **anhaltende** Abweichung ist ein echtes Signal. Der Alarm
//! ist das Hauptprodukt; `victron.sourceMismatch` sperrt zusätzlich neue Entladebefehle (Steuerung, `dvhub-actuators`).
//!
//! [`compare_sources`] ist rein. [`CrossCheck`] hält den Empfangs-Cache (rein lesender MQTT-Client: Abos auf die
//! `N/`-Topics, Keepalive `R/<portalId>/keepalive`; die Verbindung selbst liefert der MQTT-Transport über
//! [`CrossCheckClient`]) und vergleicht im Takt `compareMs`. Retained-Nachrichten zählen nicht (T-MQTT-RETAIN).
//! Dauern monoton (A26).

use crate::js;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;

/// Ein Feld der Kreuzprobe; `abs`/`rel`: erlaubte Abweichung (beide müssen gerissen sein).
#[derive(Debug, Clone, Copy)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub unit: &'static str,
    pub abs: f64,
    pub rel: f64,
}

pub const CROSSCHECK_FIELDS: [Field; 3] = [
    Field { key: "soc", label: "Ladestand", unit: "%", abs: 3.0, rel: 0.0 },
    Field { key: "batteryPowerW", label: "Akku-Leistung", unit: "W", abs: 400.0, rel: 0.15 },
    Field { key: "gridTotalW", label: "Netzleistung", unit: "W", abs: 400.0, rel: 0.15 },
];

/// Optionen (Node `resolveCrossCheckOptions`).
#[derive(Debug, Clone, PartialEq)]
pub struct CrossCheckOptions {
    pub enabled: bool,
    pub broker: String,
    pub portal_id: String,
    pub username: String,
    pub password: String,
    pub reject_unauthorized: bool,
    pub compare_ms: f64,
    pub sustain_ms: f64,
    pub max_age_ms: f64,
    pub keepalive_ms: f64,
}

/// Node `updateChannelOf`: fehlt der Kanal, gilt `stable`.
pub fn update_channel(cfg: &J) -> String {
    cfg.get("updateChannel").and_then(J::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("stable").to_string()
}

fn text_or(a: Option<&J>, b: Option<&J>) -> String {
    let t = |v: Option<&J>| v.filter(|x| js::truthy(Some(x))).map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_string));
    t(a).or_else(|| t(b)).unwrap_or_default()
}

use crate::js::num_or;

pub fn resolve_crosscheck_options(cfg: &J) -> CrossCheckOptions {
    let c = js::path(cfg, &["victron", "mqttCrossCheck"]).cloned().unwrap_or(J::Null);
    let m = js::path(cfg, &["victron", "mqtt"]).cloned().unwrap_or(J::Null);
    let host = js::path(cfg, &["victron", "host"]).filter(|h| js::truthy(Some(h))).and_then(J::as_str).unwrap_or("");
    let mut broker = text_or(c.get("broker"), m.get("broker"));
    if broker.is_empty() && !host.is_empty() {
        broker = format!("mqtts://{host}:8883");
    }
    CrossCheckOptions {
        // Beta-Gate: nur im Bleeding-Edge-Kanal (Node betaGateOpen(cfg, 'mqttCrossCheck')).
        enabled: c.get("enabled") == Some(&J::Bool(true)) && update_channel(cfg) == "dev",
        broker,
        portal_id: text_or(c.get("portalId"), m.get("portalId")),
        username: text_or(c.get("username"), m.get("username")),
        password: text_or(c.get("password"), m.get("password")),
        reject_unauthorized: c.get("rejectUnauthorized") == Some(&J::Bool(true)),
        compare_ms: num_or(c.get("compareMs"), 15_000.0, 5000.0),
        sustain_ms: num_or(c.get("sustainMs"), 180_000.0, 30_000.0),
        max_age_ms: num_or(c.get("maxAgeMs"), 60_000.0, 10_000.0),
        keepalive_ms: num_or(c.get("keepaliveMs"), 25_000.0, 5000.0),
    }
}

/// Werte einer Seite: Feld → (Wert, Alter in ms; `None` = unbekannt).
pub type Snapshot = BTreeMap<&'static str, (f64, Option<f64>)>;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Diverging {
    pub since: f64,
    pub since_mono: f64,
    pub worst: f64,
    pub mqtt: f64,
    pub modbus: f64,
}

/// Vergleichs-Gedächtnis.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CrossMem {
    pub fields: BTreeMap<&'static str, Diverging>,
    pub active: bool,
    pub since: Option<f64>,
    pub mismatches: Vec<Mismatch>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mismatch {
    pub key: &'static str,
    pub label: &'static str,
    pub unit: &'static str,
    pub mqtt: f64,
    pub modbus: f64,
    pub diff: f64,
    pub limit: f64,
    pub seit_ms: f64,
}

impl Mismatch {
    pub fn to_json(&self) -> J {
        json!({
            "key": self.key, "label": self.label, "unit": self.unit, "mqtt": js::num(self.mqtt), "modbus": js::num(self.modbus),
            "diff": js::num(self.diff), "limit": js::num(self.limit), "seitMs": js::num(self.seit_ms),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossTransition {
    Mismatch,
    Clear,
}

/// `Number(x.toFixed(1))`.
fn fixed1(x: f64) -> f64 {
    format!("{x:.1}").parse().unwrap_or(x)
}

/// Ein Vergleich (rein; Node `compareSources`). `mono_ms` = monotone Zeit für die Dauer des Widerspruchs.
pub fn compare_sources(
    mqtt: &Snapshot,
    modbus: &Snapshot,
    mem: &mut CrossMem,
    o: &CrossCheckOptions,
    now_ms: f64,
    mono_ms: f64,
) -> (Vec<Mismatch>, Option<CrossTransition>) {
    let mut out = Vec::new();
    for f in CROSSCHECK_FIELDS {
        let a = mqtt.get(f.key).copied();
        let b = modbus.get(f.key).copied();
        let fresh = |age: Option<f64>| age.is_none_or(|x| !x.is_finite() || x <= o.max_age_ms);
        let (Some((a, aa)), Some((b, ba))) = (a, b) else {
            mem.fields.remove(f.key);
            continue;
        };
        if !(a.is_finite() && b.is_finite() && fresh(aa) && fresh(ba)) {
            mem.fields.remove(f.key);
            continue;
        }
        let diff = (a - b).abs();
        let limit = f.abs.max(f.rel * a.abs().max(b.abs()));
        if diff <= limit {
            mem.fields.remove(f.key);
            continue;
        }
        let e = mem.fields.entry(f.key).or_insert(Diverging { since: now_ms, since_mono: mono_ms, worst: 0.0, mqtt: a, modbus: b });
        e.worst = e.worst.max(diff);
        e.mqtt = a;
        e.modbus = b;
        let seit = js::round(mono_ms - e.since_mono);
        if seit >= o.sustain_ms {
            out.push(Mismatch {
                key: f.key,
                label: f.label,
                unit: f.unit,
                mqtt: a,
                modbus: b,
                diff: fixed1(diff),
                limit: fixed1(limit),
                seit_ms: seit,
            });
        }
    }
    let active = !out.is_empty();
    let t = match (active, mem.active) {
        (true, false) => Some(CrossTransition::Mismatch),
        (false, true) => Some(CrossTransition::Clear),
        _ => None,
    };
    match t {
        Some(CrossTransition::Mismatch) => mem.since = Some(now_ms),
        Some(CrossTransition::Clear) => mem.since = None,
        None => {}
    }
    mem.active = active;
    mem.mismatches = out.clone();
    (out, t)
}

/// Topics der MQTT-Seite (Venus `N/<portalId>/system/0/…`).
pub fn topics(portal_id: &str) -> [(&'static str, String); 5] {
    let t = |p: &str| format!("N/{portal_id}/system/0/{p}");
    [
        ("soc", t("Dc/Battery/Soc")),
        ("batteryPowerW", t("Dc/Battery/Power")),
        ("gridL1W", t("Ac/Grid/L1/Power")),
        ("gridL2W", t("Ac/Grid/L2/Power")),
        ("gridL3W", t("Ac/Grid/L3/Power")),
    ]
}

/// Modbus-Seite aus dem Live-Zustand (`state.victron`, `state.meter`), Alter schon berechnet (A24-Marke, sonst Wanduhr).
#[derive(Debug, Clone, Copy, Default)]
pub struct ModbusView {
    pub soc: Option<(f64, Option<f64>)>,
    pub battery_power_w: Option<(f64, Option<f64>)>,
    /// Nur wenn `meter.ok` und `grid_total_w` vorhanden.
    pub grid_total_w: Option<(f64, Option<f64>)>,
}

/// Seiteneffekte (Protokoll, Steuer-Ereignis, Benachrichtigung, Uptime-Kuma).
pub trait CrossCheckEnv: Send + Sync {
    fn push_log(&self, event: &str, data: J, level: Option<&str>);
    fn control_event(&self, _event: J) {}
    fn notify(&self, _msg: J) {}
    fn alert_push(&self, _status: &str, _msg: &str, _opts: Option<J>) {}
}

/// Rein lesender MQTT-Client zum GX (Umsetzung: MQTT-Transport `dvhub-read`, `rumqttc`).
pub trait CrossCheckClient: Send + Sync {
    fn connected(&self) -> bool;
    fn subscribe(&self, topics: &[String]);
    fn publish(&self, topic: &str, payload: &[u8]);
}

#[derive(Debug, Clone)]
struct CacheEntry {
    value: J,
    ts: f64,
    mono: Option<f64>,
}

/// Der Dienst ohne Verbindung (Cache, Vergleich, Status).
#[derive(Debug, Default)]
pub struct CrossCheck {
    cache: BTreeMap<String, CacheEntry>,
    mem: CrossMem,
    connected_at: Option<f64>,
    last_error: Option<String>,
    /// `victron.sourceMismatch`.
    pub source_mismatch: Option<J>,
}

impl CrossCheck {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mem(&self) -> &CrossMem {
        &self.mem
    }

    /// Verbunden: abonnieren und Keepalive senden (danach alle `keepaliveMs` [`Self::keepalive`]).
    pub fn on_connect(&mut self, o: &CrossCheckOptions, client: &dyn CrossCheckClient, now_ms: f64, env: &dyn CrossCheckEnv) {
        self.connected_at = Some(now_ms);
        self.last_error = None;
        let t: Vec<String> = topics(&o.portal_id).into_iter().map(|(_, t)| t).collect();
        client.subscribe(&t);
        Self::keepalive(o, client);
        env.push_log("mqtt_crosscheck_connected", json!({ "broker": o.broker }), None);
    }

    pub fn keepalive(o: &CrossCheckOptions, client: &dyn CrossCheckClient) {
        client.publish(&format!("R/{}/keepalive", o.portal_id), b"");
    }

    pub fn on_error(&mut self, e: &str, stopping: bool, env: &dyn CrossCheckEnv) {
        self.last_error = Some(e.to_string());
        if !stopping {
            env.push_log("mqtt_crosscheck_connection_error", json!({ "error": e }), Some("warn"));
        }
    }

    /// Nachricht empfangen: Retained zählt nicht, nur JSON mit `value` ≠ null.
    pub fn on_message(&mut self, topic: &str, payload: &[u8], retain: bool, now_ms: f64, mono_ms: f64) {
        if retain {
            return;
        }
        let Ok(msg) = serde_json::from_slice::<J>(payload) else { return };
        if let Some(v) = msg.get("value").filter(|v| !v.is_null()) {
            self.cache.insert(topic.to_string(), CacheEntry { value: v.clone(), ts: now_ms, mono: Some(mono_ms) });
        }
    }

    fn age(e: &CacheEntry, now: f64, mono: Option<f64>) -> f64 {
        match (mono, e.mono) {
            (Some(m), Some(em)) => m - em,
            _ => now - e.ts,
        }
    }

    fn cached(&self, topic: &str, o: &CrossCheckOptions, now: f64, mono: Option<f64>) -> Option<&CacheEntry> {
        self.cache.get(topic).filter(|e| !e.value.is_null() && Self::age(e, now, mono) <= o.max_age_ms)
    }

    /// MQTT-Seite in DVhub-Konvention (Venus: positiv = Netzbezug).
    pub fn mqtt_snapshot(&self, o: &CrossCheckOptions, grid_positive_import: bool, now: f64, mono: Option<f64>) -> Snapshot {
        let t = topics(&o.portal_id);
        let mut out = Snapshot::new();
        for (k, topic) in &t[..2] {
            if let Some(e) = self.cached(topic, o, now, mono) {
                out.insert(k, (js::number(Some(&e.value)), Some(Self::age(e, now, mono))));
            }
        }
        let phases: Vec<Option<&CacheEntry>> = t[2..].iter().map(|(_, topic)| self.cached(topic, o, now, mono)).collect();
        let seen: Vec<&CacheEntry> = phases.into_iter().flatten().collect();
        if !seen.is_empty() {
            let sum: f64 = seen.iter().map(|e| if js::truthy(Some(&e.value)) { js::number(Some(&e.value)) } else { 0.0 }).sum();
            let age = seen.iter().map(|e| Self::age(e, now, mono)).fold(f64::NEG_INFINITY, f64::max);
            out.insert("gridTotalW", (if grid_positive_import { sum } else { -sum }, Some(age)));
        }
        out
    }

    fn alarm(m: &[Mismatch], env: &dyn CrossCheckEnv) {
        let list: Vec<String> = m
            .iter()
            .map(|x| format!("{}: MQTT {}{} vs. Modbus {}{}", x.label, js::num(x.mqtt), x.unit, js::num(x.modbus), x.unit))
            .collect();
        let mj: Vec<J> = m.iter().map(Mismatch::to_json).collect();
        env.push_log("telemetry_source_mismatch", json!({ "mismatches": mj }), Some("critical"));
        let keys: Vec<&str> = m.iter().map(|x| x.key).collect();
        env.control_event(json!({
            "eventType": "telemetry_source_mismatch", "target": "telemetry", "valueNum": null,
            "reason": keys.join("+"), "source": "runtime", "meta": { "mismatches": mj },
        }));
        env.notify(json!({
            "event": "telemetry_source_mismatch", "level": "critical", "title": "DVhub: Anlagendaten widersprüchlich",
            "body": format!("Die Anlage meldet über zwei getrennte Wege unterschiedliche Werte ({}). Erfahrungsgemäß hat dann der Modbus-Dienst des GX veraltete Daten und nimmt auch keine Steuerbefehle mehr an. DVhub setzt keine neuen Entladebefehle mehr ab. Bitte am Gerät prüfen — ein Neustart des Modbus-Dienstes am GX behebt es erfahrungsgemäß.", list.join(" · ")),
        }));
        env.alert_push("down", "DVhub: Anlagendaten widersprüchlich (MQTT vs. Modbus)", None);
    }

    fn cleared(env: &dyn CrossCheckEnv) {
        env.push_log("telemetry_source_mismatch_cleared", json!({}), Some("warn"));
        env.notify(json!({
            "event": "telemetry_source_mismatch_cleared", "level": "info", "title": "DVhub: Anlagendaten wieder stimmig",
            "body": "Beide Datenwege der Anlage liefern wieder dieselben Werte. Die Steuerung arbeitet normal weiter.",
        }));
        env.alert_push("up", "DVhub: Anlagendaten wieder stimmig", Some(json!({ "clears": "sourceMismatch" })));
    }

    /// Ein Vergleichstakt (Node `compare`). `mono_ms = None` misst mit der Wanduhr (wie Node mit übergebener Zeit).
    pub fn compare(
        &mut self,
        cfg: &J,
        modbus: &ModbusView,
        now_ms: f64,
        mono_ms: Option<f64>,
        env: &dyn CrossCheckEnv,
    ) -> Option<Vec<Mismatch>> {
        let o = resolve_crosscheck_options(cfg);
        if !o.enabled {
            self.source_mismatch = None;
            return None;
        }
        let pos_import = cfg.get("gridPositiveMeans").and_then(J::as_str) == Some("grid_import");
        let a = self.mqtt_snapshot(&o, pos_import, now_ms, mono_ms);
        let mut b = Snapshot::new();
        for (k, v) in [("soc", modbus.soc), ("batteryPowerW", modbus.battery_power_w), ("gridTotalW", modbus.grid_total_w)] {
            if let Some(v) = v {
                b.insert(k, v);
            }
        }
        let (m, t) = compare_sources(&a, &b, &mut self.mem, &o, now_ms, mono_ms.unwrap_or(now_ms));
        match t {
            Some(CrossTransition::Mismatch) => Self::alarm(&m, env),
            Some(CrossTransition::Clear) => Self::cleared(env),
            None => {}
        }
        self.source_mismatch = self.mem.active.then(|| {
            json!({
                "active": true, "since": crate::feed_in_cap::iso(self.mem.since.unwrap_or(now_ms)),
                "fields": m.iter().map(|x| x.key).collect::<Vec<_>>(), "mismatches": m.iter().map(Mismatch::to_json).collect::<Vec<_>>(),
            })
        });
        Some(m)
    }

    /// Node `getStatus()`.
    pub fn status(&self, cfg: &J, connected: bool) -> J {
        json!({
            "enabled": resolve_crosscheck_options(cfg).enabled,
            "connected": connected,
            "connectedAt": self.connected_at.map_or(J::Null, js::num),
            "topics": self.cache.len(),
            "lastError": self.last_error,
            "mismatch": self.source_mismatch,
        })
    }
}

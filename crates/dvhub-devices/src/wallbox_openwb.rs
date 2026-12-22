//! openWB als Hauptwallbox (Node `services/wallbox/openwb.js` @84694cce).
//!
//! * Modus `pro` (openWB Pro, series2 Satellit): `GET/POST http://<host>/connect.php` (`ampere=<A>`, 0 = nicht laden).
//! * Modus `secondary` (series2/Duo „Nur Ladepunkt“): MQTT am Broker der Box (Port 1883),
//!   `openWB/set/internal_chargepoint/<n>/data/set_current` und Lebenszeichen
//!   `openWB/set/internal_chargepoint/global_data` (`{"heartbeat": s, "parent_ip": "DVhub"}`); ohne Lebenszeichen
//!   stoppt die Box nach 80 s selbst. Messwerte retained unter `openWB/internal_chargepoint/<n>/get/<feld>`.
//!
//! Rust (A12): `POST connect.php` ist ein HTTP-Write (Tor), jede MQTT-Veröffentlichung fragt vorher
//! [`WallboxIo::permit_write`].

use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, HttpCall, Io, host_port, js_max, n, num_of, obj, read_only_res};
use crate::wallbox_steps::StepOpts;

const VALUES_MAX_AGE_MS: f64 = 120_000.0;

fn whole_amps(a: f64) -> f64 {
    js_max(6.0, a.floor())
}

/// `num(v)`: `null`/fehlend/leer/keine Zahl → `None`.
fn num(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(x) => Some(num_of(Some(x))).filter(|x| x.is_finite()),
    }
}
fn num_v(v: Option<&Value>) -> Value {
    num(v).map_or(Value::Null, n)
}
fn truthy_nur_eins_oder_true(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Bool(true)))
        || v.and_then(Value::as_f64) == Some(1.0)
        || matches!(v, Some(Value::String(s)) if s == "1" || s == "true")
}

/// Der MQTT-Teil (Node `getConnection` mit `mqtt.connect`); in Tests eine Attrappe.
#[async_trait]
pub trait OpenWbMqtt: Send + Sync {
    fn connected(&self) -> bool;
    /// Wert `JSON.stringify(value)`, QoS 0, nicht retained.
    async fn publish(&self, topic: &str, payload: String) -> Result<(), String>;
    /// Gepufferte Messwerte (Feld → Wert) und Zeitpunkt der letzten Nachricht (0 = nie).
    fn values(&self) -> (Map<String, Value>, f64);
}

pub type MqttConnect = Arc<dyn Fn(&str, u8) -> Arc<dyn OpenWbMqtt> + Send + Sync>;

/// Felder, die der Treiber auswertet. Alles andere unter `get/#` wird nicht gespeichert (Obergrenze für den Speicher). Es
/// zeigt aber wie in Node, dass die Box noch sendet: meldet sie nur Änderungen, bleiben unveränderte Werte gültig.
const KNOWN_FIELDS: [&str; 13] = [
    "charge_state",
    "evse_current",
    "fault_str",
    "imported",
    "offered_current",
    "phases_in_use",
    "phases_target",
    "plug_state",
    "power",
    "power_all",
    "serial",
    "soc",
    "soc_value",
];

fn store_field(map: &mut Map<String, Value>, last: &mut f64, field: &str, v: Value, now: f64) {
    if KNOWN_FIELDS.contains(&field) {
        map.insert(field.to_string(), v);
    }
    *last = now;
}

/// Echte Verbindung über rumqttc: `mqtt://<host>:1883`, abonniert `…/get/#`.
pub struct RumqttOpenWb {
    client: rumqttc::AsyncClient,
    state: Arc<Mutex<(bool, Map<String, Value>, f64)>>,
}

impl RumqttOpenWb {
    pub fn connect(hostname: &str, chargepoint: u8, now: Arc<dyn Fn() -> f64 + Send + Sync>) -> Arc<dyn OpenWbMqtt> {
        let mut o = rumqttc::MqttOptions::new(format!("dvhub-openwb-{}-{chargepoint}", std::process::id()), hostname, 1883);
        // Vorgabe von rumqttc: 10 240 Byte; eine größere Nachricht trennt sonst die Verbindung zur Box (T3-1).
        o.set_max_packet_size(1 << 20, 1 << 20);
        o.set_keep_alive(std::time::Duration::from_secs(30));
        let (client, mut ev) = rumqttc::AsyncClient::new(o, 16);
        let state = Arc::new(Mutex::new((false, Map::new(), 0.0)));
        let prefix = format!("openWB/internal_chargepoint/{chargepoint}/get/");
        let (st, c2) = (Arc::clone(&state), client.clone());
        tokio::spawn(async move {
            loop {
                match ev.poll().await {
                    Ok(rumqttc::Event::Incoming(rumqttc::Packet::ConnAck(_))) => {
                        st.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0 = true;
                        let _ = c2.subscribe(format!("{prefix}#"), rumqttc::QoS::AtMostOnce).await;
                    }
                    Ok(rumqttc::Event::Incoming(rumqttc::Packet::Publish(p))) => {
                        if let Some(field) = p.topic.strip_prefix(&prefix) {
                            let raw = String::from_utf8_lossy(&p.payload).to_string();
                            let v = serde_json::from_str(&raw).unwrap_or(Value::String(raw));
                            let mut g = st.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            let t = now();
                            let (_, map, last) = &mut *g;
                            store_field(map, last, field, v, t);
                        }
                    }
                    Ok(_) => {}
                    Err(_) => {
                        st.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0 = false;
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    }
                }
            }
        });
        Arc::new(Self { client, state })
    }
}

#[async_trait]
impl OpenWbMqtt for RumqttOpenWb {
    fn connected(&self) -> bool {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0
    }
    async fn publish(&self, topic: &str, payload: String) -> Result<(), String> {
        self.client.publish(topic, rumqttc::QoS::AtMostOnce, false, payload).await.map_err(|e| e.to_string())
    }
    fn values(&self) -> (Map<String, Value>, f64) {
        let g = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (g.1.clone(), g.2)
    }
}

static CONNECTIONS: OnceLock<Mutex<HashMap<String, Arc<dyn OpenWbMqtt>>>> = OnceLock::new();

fn get_connection(host: &str, cp: u8, connect: &MqttConnect) -> Arc<dyn OpenWbMqtt> {
    let key = format!("{host}#{cp}");
    let mut m = CONNECTIONS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(c) = m.get(&key) {
        return Arc::clone(c);
    }
    let (hostname, _) = host_port(host, 80);
    let c = connect(&hostname, cp);
    m.insert(key, Arc::clone(&c));
    c
}

/// Nur für Tests: Verbindungen vergessen.
pub fn reset_openwb_connections() {
    CONNECTIONS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
}

struct OpenWb {
    s: Settings,
    io: Io,
    connect: MqttConnect,
}

/// `createOpenWbAdapter(getSettings, { mqttConnect })`; ohne `connect` die echte rumqttc-Verbindung.
pub fn create_openwb_adapter(s: Settings, io: Io, connect: Option<MqttConnect>) -> ChargerRef {
    let connect = connect.unwrap_or_else(|| {
        let io2 = Arc::clone(&io);
        Arc::new(move |h: &str, cp: u8| {
            let io3 = Arc::clone(&io2);
            RumqttOpenWb::connect(h, cp, Arc::new(move || io3.now_ms()))
        })
    });
    let a = OpenWb { s, io, connect };
    // Modus „Nur Ladepunkt“: gleich verbinden, damit die retained Messwerte da sind.
    if a.mode() == "secondary" && !a.host().is_empty() {
        a.conn();
    }
    Arc::new(a)
}

impl OpenWb {
    fn settings(&self) -> Value {
        let v = (self.s)();
        if v.is_object() { v } else { json!({}) }
    }
    fn mode(&self) -> &'static str {
        if self.settings().get("mode") == Some(&json!("secondary")) { "secondary" } else { "pro" }
    }
    fn host(&self) -> String {
        match self.settings().get("host") {
            Some(Value::String(s)) => s.trim().to_string(),
            None | Some(Value::Null) => String::new(),
            Some(o) => dvhub_config::js::to_js_string(Some(o)).trim().to_string(),
        }
    }
    fn cp(&self) -> u8 {
        if num_of(self.settings().get("chargepoint")) == 1.0 { 1 } else { 0 }
    }
    fn timeout_ms(&self) -> u64 {
        let t = num_of(self.settings().get("timeoutMs"));
        if t.is_finite() && t != 0.0 { t as u64 } else { 5000 }
    }
    fn conn(&self) -> Arc<dyn OpenWbMqtt> {
        get_connection(&self.host(), self.cp(), &self.connect)
    }

    async fn publish(&self, c: &Arc<dyn OpenWbMqtt>, topic: &str, value: &Value) -> Value {
        if !c.connected() {
            return json!({"ok": false, "error": "openWB: keine MQTT-Verbindung (Port 1883)"});
        }
        if let Err(e) = self.io.permit_write("wallbox:openwb", topic).await {
            return json!({"ok": false, "error": e});
        }
        match c.publish(topic, value.to_string()).await {
            Ok(()) => json!({"ok": true}),
            Err(e) => json!({"ok": false, "error": e}),
        }
    }

    async fn heartbeat(&self, c: &Arc<dyn OpenWbMqtt>) -> Value {
        let hb = json!({"heartbeat": (self.io.now_ms() / 1000.0).floor(), "parent_ip": "DVhub"});
        self.publish(c, "openWB/set/internal_chargepoint/global_data", &n_obj(hb)).await
    }

    async fn http(&self, method: &str, body: Option<String>) -> Value {
        let (hostname, port) = host_port(&self.host(), 80);
        let mut headers = vec![("accept".to_string(), "application/json".to_string())];
        if let Some(b) = &body {
            headers.push(("content-type".into(), "application/x-www-form-urlencoded".into()));
            headers.push(("content-length".into(), b.len().to_string()));
        }
        let write = body.is_some();
        let call = HttpCall {
            method: method.into(),
            url: format!("http://{hostname}:{port}/connect.php"),
            headers,
            body,
            timeout_ms: self.timeout_ms(),
            write,
        };
        match self.io.http(call).await {
            Err(e) => json!({"ok": false, "error": e}),
            Ok(r) if !(200..300).contains(&r.status) => json!({"ok": false, "error": format!("HTTP {}", r.status)}),
            Ok(r) => {
                let data = if r.body.is_empty() { Value::Null } else { serde_json::from_str(&r.body).unwrap_or(Value::String(r.body)) };
                json!({"ok": true, "data": data})
            }
        }
    }

    async fn set_current(&self, amps: f64) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        if self.host().is_empty() {
            return json!({"ok": false, "error": "openWB: keine Adresse eingetragen"});
        }
        if self.mode() == "pro" {
            let r = self.http("POST", Some(format!("ampere={}", dvhub_config::js::to_js_string(Some(&n(amps)))))).await;
            return if r["ok"] == json!(true) { json!({"ok": true}) } else { r };
        }
        let c = self.conn();
        let hb = self.heartbeat(&c).await;
        if hb["ok"] != json!(true) {
            return hb;
        }
        self.publish(&c, &format!("openWB/set/internal_chargepoint/{}/data/set_current", self.cp()), &n(amps)).await
    }
}

/// Zahlen im Lebenszeichen wie JS (`1700000000`, nicht `1700000000.0`).
fn n_obj(mut v: Value) -> Value {
    dvhub_config::js::normalize_numbers(&mut v);
    v
}

#[async_trait]
impl Charger for OpenWb {
    fn kind(&self) -> &'static str {
        "openwb"
    }
    fn is_configured(&self) -> bool {
        !self.host().is_empty()
    }
    fn has(&self, m: &str) -> bool {
        m == "dvhubState"
    }
    async fn charge(&self, a: f64, _o: &StepOpts) -> Value {
        self.set_current(whole_amps(a)).await
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        self.set_current(0.0).await
    }
    async fn release(&self) -> Value {
        if self.io.read_only() { read_only_res() } else { json!({"ok": true}) }
    }
    async fn dvhub_state(&self, currents: &[f64]) -> Value {
        if self.mode() != "pro" {
            return json!({"known": false});
        }
        let st = self.status(false).await;
        let cs: Vec<f64> = currents.iter().copied().filter(|c| c.is_finite()).collect();
        let cur = st.get("currentA").and_then(Value::as_f64);
        let (Some(cur), true, false) = (cur, st["ok"] == json!(true), cs.is_empty()) else { return json!({"known": false}) };
        if cs.iter().any(|c| (cur - whole_amps(*c)).abs() < 1.0) { json!({"known": true, "active": true}) } else { json!({"known": false}) }
    }
    async fn status(&self, _fresh: bool) -> Value {
        if self.host().is_empty() {
            return json!({"ok": false, "error": "openWB: keine Adresse eingetragen"});
        }
        if self.mode() == "pro" {
            let r = self.http("GET", None).await;
            let d = r.get("data").cloned().unwrap_or(Value::Null);
            if r["ok"] != json!(true) || !(d.is_object() || d.is_array()) {
                let e = r.get("error").and_then(Value::as_str).filter(|e| !e.is_empty()).unwrap_or("openWB: keine Antwort von connect.php");
                return json!({"ok": false, "error": e});
            }
            let charging = truthy_nur_eins_oder_true(d.get("charge_state"));
            let soc = num(d.get("soc_value")).filter(|s| *s > 0.0);
            return json!({
                "ok": true,
                "connected": truthy_nur_eins_oder_true(d.get("plug_state")),
                "charging": charging,
                "carState": if charging { json!("charging") } else { Value::Null },
                "powerW": num_v(d.get("power_all")),
                "currentA": num_v(d.get("offered_current")),
                "vehicleSocPct": soc.map_or(Value::Null, n),
                "raw": obj(vec![
                    ("phasesInUse", num_v(d.get("phases_in_use"))),
                    ("phasesTarget", num_v(d.get("phases_target"))),
                    ("importedWh", num_v(d.get("imported"))),
                    ("serial", d.get("serial").cloned().unwrap_or(Value::Null)),
                ]),
            });
        }
        let c = self.conn();
        // Lebenszeichen auch ohne Befehl; im Not-Halt („als ob aus“) und Nur-Lese-Betrieb keins.
        if c.connected() && !self.io.read_only() && !self.io.halted() {
            self.heartbeat(&c).await;
        }
        let (v, last) = c.values();
        if last == 0.0 || self.io.now_ms() - last > VALUES_MAX_AGE_MS || !v.contains_key("plug_state") {
            let e = if c.connected() {
                "openWB sendet keine Ladepunkt-Werte — ist die Box auf „Nur Ladepunkt“ gestellt?"
            } else {
                "openWB: keine MQTT-Verbindung (Port 1883)"
            };
            return json!({"ok": false, "error": e});
        }
        let charging = truthy_nur_eins_oder_true(v.get("charge_state"));
        let soc = num(v.get("soc")).filter(|s| *s > 0.0);
        json!({
            "ok": true,
            "connected": truthy_nur_eins_oder_true(v.get("plug_state")),
            "charging": charging,
            "carState": if charging { json!("charging") } else { Value::Null },
            "powerW": num_v(v.get("power")),
            "currentA": num_v(v.get("evse_current")),
            "vehicleSocPct": soc.map_or(Value::Null, n),
            "raw": obj(vec![
                ("phasesInUse", num_v(v.get("phases_in_use"))),
                ("importedWh", num_v(v.get("imported"))),
                ("fault", v.get("fault_str").cloned().unwrap_or(Value::Null)),
            ]),
        })
    }
}

#[cfg(test)]
mod feld_tests {
    use super::*;

    #[test]
    fn fremde_felder_werden_nicht_gespeichert_zeigen_aber_dass_die_box_sendet() {
        let (mut m, mut last) = (Map::new(), 0.0);
        store_field(&mut m, &mut last, "plug_state", json!(true), 100.0);
        store_field(&mut m, &mut last, "unbekannt/123", json!(1), 200.0);
        assert_eq!((m.len(), last), (1, 200.0));
    }
}

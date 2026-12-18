//! MQTT-Transport gegen die Node-Vektoren (`tools/node-vectors/transport-mqtt.mjs` @84694cce): Parser, Frische, Summen,
//! Topic-Karten, Broker-Wahl/Abos/Zugang, Zwischenspeicher-Abläufe mit Uhrensprüngen, Netz, Netzspannung, Alarme,
//! HTTP-Push-Eingang und Ereignisse.

use dvhub_io::mqtt::*;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn vectors() -> Value {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/transport_mqtt.json")).expect("json");
    assert!(d["refCommit"].as_str().expect("ref").starts_with("84694cce"), "Vektoren nicht vom Referenzstand");
    d
}

/// Zahlen einheitlich als f64 vergleichen (Node kennt keine Ganzzahlen).
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64().expect("f64")),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        x => x.clone(),
    }
}

fn opt(x: Option<f64>) -> Value {
    x.map_or(Value::Null, |v| json!(v))
}

#[test]
fn parser_wie_node() {
    let d = vectors();
    for c in d["parse"].as_array().expect("parse") {
        let p = c["payload"].as_str().expect("p");
        let want = &c["value"];
        let got = match parse_payload(p.as_bytes()) {
            Payload::Unusable => json!({"$undefined": true}),
            Payload::Null => Value::Null,
            Payload::Num(x) => json!(x),
        };
        assert_eq!(norm(&got), norm(want), "payload {p:?}");
    }
}

#[test]
fn topic_karten_wie_node() {
    let d = vectors();
    let maps_json = |m: &TopicMaps| {
        let o = |l: &Vec<(&str, String)>| Value::Object(l.iter().map(|(k, t)| (k.to_string(), json!(t))).collect());
        json!({"READ_TOPICS": o(&m.read), "WRITE_TOPICS": o(&m.write)})
    };
    let p = d["portalId"].as_str().expect("portal");
    assert_eq!(maps_json(&venus_topic_maps(p)), d["topicMaps"]["venus"]);
    assert_eq!(maps_json(&venus_topic_maps("")), d["topicMaps"]["venusEmpty"]);
    for c in d["topicMaps"]["dvhub"].as_array().expect("dvhub") {
        let prefix = c["prefix"].as_str();
        assert_eq!(maps_json(&dvhub_topic_maps(prefix)), c["maps"], "prefix {prefix:?}");
    }
    // Reihenfolge der Abos = Object.values-Reihenfolge
    let keys: Vec<&str> = d["topicMaps"]["venus"]["READ_TOPICS"].as_object().expect("o").keys().map(String::as_str).collect();
    let mine: Vec<&str> = venus_topic_maps(p).read.iter().map(|(k, _)| *k).collect();
    let mut sorted_keys = keys.clone();
    sorted_keys.sort_unstable();
    let mut sorted_mine = mine.clone();
    sorted_mine.sort_unstable();
    assert_eq!(sorted_keys, sorted_mine);
    let inputs: Value = Value::Object(DVHUB_INPUT_KEYS.iter().map(|(i, k)| (i.to_string(), json!(k))).collect());
    assert_eq!(inputs, d["inputKeys"]);
}

fn entry_of(v: &Value) -> Option<Entry> {
    if v.is_null() {
        return None;
    }
    let value = match &v["value"] {
        Value::Null => None,
        x => Some(js_number(Some(x))),
    };
    Some(Entry::new(value, v["ts"].as_i64().expect("ts"), None))
}

#[test]
fn frische_und_summen_wie_node() {
    let d = vectors();
    for c in d["fresh"].as_array().expect("fresh") {
        let e = entry_of(&c["entry"]);
        // Node: `entry.value == null` → nicht frisch; `''` ist ein Wert.
        let e = e.map(|mut e| {
            if c["entry"]["value"].is_string() && e.value.is_some() {
                e.value = Some(e.value.unwrap_or(0.0));
            }
            e
        });
        let max = js_number(Some(&c["maxAgeMs"]));
        let now = c["nowMs"].as_i64().expect("now");
        assert_eq!(entry_fresh(e.as_ref(), max, Some(now), 0, 0.0), c["fresh"].as_bool().expect("b"), "{c}");
    }
    for c in d["sums"].as_array().expect("sums") {
        let es: Vec<Option<Entry>> = c["entries"].as_array().expect("e").iter().map(entry_of).collect();
        let refs: Vec<Option<&Entry>> = es.iter().map(Option::as_ref).collect();
        let max = js_number(Some(&c["maxAgeMs"]));
        let now = c["nowMs"].as_i64().expect("now");
        let got = sum_entries(&refs, max, Some(now), 0, 0.0).map_or(Value::Null, |s| json!({"value": s.value, "ts": s.ts}));
        assert_eq!(norm(&got), norm(&c["sum"]), "{c}");
    }
}

#[derive(Clone)]
struct FakeClock(Arc<Mutex<(i64, Instant)>>);

impl FakeClock {
    fn new(base: Instant) -> Self {
        Self(Arc::new(Mutex::new((1_765_000_000_000, base + Duration::from_millis(50_000)))))
    }
    fn source(&self) -> TimeSource {
        let c = self.0.clone();
        Arc::new(move || *c.lock().expect("clock"))
    }
    fn step(&self, wall: i64, mono: i64) {
        let mut g = self.0.lock().expect("clock");
        g.0 += wall;
        g.1 += Duration::from_millis(u64::try_from(mono).expect("mono ≥ 0"));
    }
    fn wall(&self) -> i64 {
        self.0.lock().expect("clock").0
    }
}

const READ_NAMES: [&str; 20] = [
    "meter_l1",
    "meter_l2",
    "meter_l3",
    "meter_total",
    "soc",
    "batteryPowerW",
    "pvPowerW",
    "pvTotalInput",
    "acPvL1W",
    "acPvL2W",
    "acPvL3W",
    "selfConsumptionW",
    "gridSetpointW",
    "minSocPct",
    "activeSocLimitPct",
    "acInputLimitA",
    "chargeCurrentA",
    "maxDischargeW",
    "feedExcessDcPv",
    "dontFeedExcessAcPv",
];

fn snapshot(t: &MqttTransport, wall: i64) -> Value {
    let (w, m) = t.now();
    t.with_cache(|c| {
        let cached: Map<String, Value> = READ_NAMES.iter().map(|n| (n.to_string(), opt(c.get_cached(n, w, m)))).collect();
        let grid = c.read_grid(w, m).map_or(Value::Null, |g| json!({"total": g.total, "l1": g.l1, "l2": g.l2, "l3": g.l3, "ts": g.ts}));
        let gv = c.read_grid_voltage(w, m).map_or(Value::Null, |g| {
            if g.invalidated {
                json!({"l1": null, "l2": null, "l3": null, "frequencyHz": null, "ts": g.ts, "phaseTs": [null, null, null], "invalidated": true})
            } else {
                json!({"l1": g.l1, "l2": g.l2, "l3": g.l3, "frequencyHz": g.frequency_hz, "ts": g.ts, "phaseTs": g.phase_ts, "instance": g.instance})
            }
        });
        let alarms = c.alarm_values(None, w, m).map_or(Value::Null, |a| json!({"vebus": a.vebus, "battery": a.battery, "ts": a.ts}));
        let is = |now: Option<i64>| c.input_status(now, w, m).map_or(Value::Null, Value::Object);
        json!({"cached": cached, "grid": grid, "gridVoltage": gv, "alarms": alarms, "inputStatus": is(None), "inputStatusWall": is(Some(wall))})
    })
    .expect("cache")
}

#[test]
fn zwischenspeicher_ablaeufe_wie_node() {
    let d = vectors();
    let base = Instant::now();
    let mut n = 0;
    for s in d["scenarios"].as_array().expect("scen") {
        let id = s["id"].as_str().expect("id");
        let clock = FakeClock::new(base);
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let ev2 = events.clone();
        let on_event: EventFn = Arc::new(move |e, d, l| ev2.lock().expect("ev").push(json!({"event": e, "details": d, "level": l})));
        let cfg = TransportConfig::from_victron(&s["victron"], (id == "dvhub-ohne-praefix").then_some("mqtt://127.0.0.1:1883"), None);
        let t = MqttTransport::new(cfg.clone(), clock.source(), Some(on_event));
        assert_eq!(norm(&json!(cfg.stale_max_age_ms)), norm(&s["staleMaxAgeMs"]), "{id} staleMaxAgeMs");
        assert_eq!(cfg.broker_mode.as_str(), s["brokerMode"], "{id} brokerMode");
        let rt: Value = Value::Object(cfg.topic_maps().read.iter().map(|(k, v)| (k.to_string(), json!(v))).collect());
        assert_eq!(rt, s["readTopics"], "{id}");
        for (i, st) in s["steps"].as_array().expect("steps").iter().enumerate() {
            let step = &st["step"];
            clock.step(step["wall"].as_i64().unwrap_or(0), step["mono"].as_i64().unwrap_or(0));
            match step["op"].as_str() {
                Some("msg") => {
                    t.on_message(
                        step["topic"].as_str().expect("t"),
                        step["payload"].as_str().expect("p").as_bytes(),
                        step["retain"] == true,
                    );
                }
                Some("ingest") => {
                    let (w, m) = t.now();
                    let r = t
                        .with_cache(|c| c.ingest(step["input"].as_str().expect("in"), &step["value"], step["nowMs"].as_i64(), w, m))
                        .expect("c");
                    assert_eq!(json!(r), st["result"], "{id} Schritt {i} ingest");
                }
                _ => {}
            }
            let got = snapshot(&t, clock.wall());
            assert_eq!(norm(&got), norm(&st["after"]), "{id} Schritt {i} {step}");
            let evs: Vec<Value> = std::mem::take(&mut *events.lock().expect("ev"));
            assert_eq!(Value::Array(evs), st["events"], "{id} Schritt {i} Ereignisse");
            n += 1;
        }
    }
    assert!(n > 80, "zu wenige Schritte: {n}");
}

#[test]
fn broker_wahl_abos_und_schreiben_wie_node() {
    let d = vectors();
    for c in d["connects"].as_array().expect("connects") {
        let id = c["id"].as_str().expect("id");
        let auth = c["options"]["defaultBrokerAuth"].as_object().map(|a| BrokerAuth {
            username: a.get("username").and_then(Value::as_str).map(str::to_string),
            password: a.get("password").and_then(Value::as_str).map(|_| "pw".to_string()),
            reject_unauthorized: Some(false),
        });
        let cfg = TransportConfig::from_victron(&c["victron"], c["options"]["defaultBroker"].as_str(), auth.as_ref());
        assert_eq!(cfg.broker_mode.as_str(), c["brokerMode"], "{id}");
        let calls = c["calls"].as_array().expect("calls");
        let connect = calls.iter().find(|x| x["op"] == "connect");
        match connect {
            None => assert!(cfg.broker.is_none(), "{id}: Node verbindet nicht"),
            Some(cn) => {
                assert_eq!(cfg.broker.as_deref(), cn["url"].as_str(), "{id} url");
                assert_eq!(cfg.username.as_deref(), cn["opts"]["username"].as_str(), "{id} username");
                assert_eq!(cfg.password.is_some(), cn["opts"]["password"] == "***", "{id} password");
                assert_eq!(cfg.reject_unauthorized, cn["opts"]["rejectUnauthorized"].as_bool(), "{id} rejectUnauthorized");
            }
        }
        if let Some(sub) = calls.iter().find(|x| x["op"] == "subscribe") {
            let topics: Vec<&str> = sub["topics"].as_array().expect("t").iter().map(|t| t.as_str().expect("s")).collect();
            assert_eq!(cfg.subscriptions(), topics, "{id} Abos");
            assert_eq!(norm(&json!(cfg.qos)), norm(&sub["opts"]["qos"]), "{id} qos");
        }
        // Ereignis-Etiketten (Broker ohne Zugangsdaten)
        for e in c["events"].as_array().expect("ev") {
            assert_eq!(e["details"]["broker"].as_str(), Some(cfg.broker_label.as_str()), "{id} Etikett");
        }
        // Schreiben: Topic und Nutzlast
        let maps = cfg.topic_maps();
        for (name, v, key) in [("gridSetpointW", json!(-40), "write"), ("feedExcessDcPv", json!(1), "writeUnknown")] {
            let w = &c[key];
            match maps.write_topic(name) {
                None => assert_eq!(w["error"], json!(format!("Kein MQTT-Write-Mapping für: {name}")), "{id} {name}"),
                Some(t) if cfg.push_only() => assert_eq!(w["pushOnly"], true, "{id} {t}"),
                Some(t) if w["ok"] == true => {
                    assert_eq!(w["topic"].as_str(), Some(t), "{id} {name}");
                    let pub_ = calls.iter().find(|x| x["op"] == "publish" && x["topic"] == t).expect("publish");
                    assert_eq!(pub_["payload"].as_str(), Some(encode_write(cfg.schema, &v).as_str()), "{id} {name} Nutzlast");
                }
                Some(_) => assert_eq!(w["error"], "MQTT nicht verbunden", "{id} {name}"),
            }
        }
    }
}

#[test]
fn broker_etikett_ohne_zugangsdaten() {
    assert_eq!(sanitize_broker_url("mqtt://user:pass@10.0.0.5:1884/x"), "mqtt://10.0.0.5:1884");
    assert_eq!(sanitize_broker_url("mqtts://gx.local:8883"), "mqtts://gx.local:8883");
    assert_eq!(sanitize_broker_url("mqtt://10.1.1.1"), "mqtt://10.1.1.1");
    assert_eq!(sanitize_broker_url("kaputt//a:b@host"), "kaputt//host");
    assert_eq!(sanitize_broker_url("http://h:80"), "http://h");
}

/// DVhub-Schema schickt `String(value)` (Node 22 wörtlich): Zahlentext aus `dvhub_types::js::number_to_string`,
/// Felder wie `Array.prototype.join` (null → leer), Objekte `[object Object]`.
#[test]
fn dvhub_nutzlast_ist_string_von_node() {
    let e = |v: Value| encode_write(Schema::Dvhub, &v);
    assert_eq!(e(json!(1.5e-7)), "1.5e-7");
    assert_eq!(e(json!(1e21)), "1e+21");
    assert_eq!(e(json!(-2500)), "-2500");
    assert_eq!(e(json!([1, null, 2.5e-7])), "1,,2.5e-7");
    assert_eq!(e(json!({"a": 1})), "[object Object]");
    assert_eq!(e(json!(true)), "true");
}

//! Poll-Takte im MQTT-Zweig gegen Node (`tools/node-vectors/mqtt-poll-cycles.mjs`, polling.js + transport-mqtt.js
//! @84694cce): bridge-mqtt (Venus-Schema, Portal `dvhub`), Victron-GX über MQTT (Portal-ID, Alarme, Netzspannung mit
//! Ungültig-Meldung), dvhub-mqtt (DVhub-Schema mit HTTP-Push und Energiebilanz), eigenes Präfix. Gleiche wirksame
//! Config, gleiche Nachrichten zur gleichen (Fake-)Zeit; verglichen je Takt: Zähler (ok, raw, Phasen, gesamt, Fehler,
//! Fehlerzähler, Empfangszeit), dvRegs, Werte, Frische- und Empfangsstempel, Lesefehler, Ableitungen, Netzspannung,
//! Alarme, Kennungsprobe/Gerät leer.

use dvhub_config::EffectiveConfig;
use dvhub_drivers::plan::build_plan;
use dvhub_drivers::poller::{Poller, RegisterSource};
use dvhub_io::modbus::ReadRequest;
use dvhub_io::mqtt::{MqttTransport, TimeSource, TransportConfig};
use dvhub_read::victron_alarms::{AlarmPoller, AlarmTick};
use dvhub_types::{Clock, FakeClock};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Im MQTT-Zweig gibt es keine Registerlesung.
#[derive(Clone)]
struct NoRegisters;

impl RegisterSource for NoRegisters {
    #[allow(clippy::manual_async_fn)] // Trait verlangt `+ 'static`, unabhängig von `&self`.
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        async move { panic!("MQTT-Zweig liest Register: {req:?}") }
    }
}

fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64().expect("f64")),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        x => x.clone(),
    }
}

fn pick(o: &Value, keys: &[&str]) -> Value {
    Value::Object(keys.iter().filter_map(|k| o.get(*k).map(|v| (k.to_string(), norm(v)))).collect())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtt_takte_wie_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/mqtt_poll_cycles.json")).expect("json");
    assert!(d["refCommit"].as_str().expect("ref").starts_with("84694cce"));
    let mut n = 0;
    let mut bad = Vec::new();
    for sc in d["scenarios"].as_array().expect("sc") {
        let id = sc["id"].as_str().expect("id");
        let eff = sc["effectiveConfig"].clone();
        let plan = build_plan(&EffectiveConfig::new(eff.clone())).unwrap_or_else(|e| panic!("{id}: Plan {e:?}"));
        let cycles = sc["cycles"].as_array().expect("c");
        let clock = FakeClock::new(cycles[0]["now"].as_i64().expect("now"));
        let tc = TransportConfig::from_victron(&eff["victron"], None, None);
        let c2 = clock.clone();
        let time: TimeSource = Arc::new(move || (c2.now_ms(), c2.mono()));
        let t = MqttTransport::with_read_wait(tc, time, None, Duration::from_millis(1));
        let mut p = Poller::new(plan, NoRegisters, clock.clone());
        p.set_mqtt(Some(t.clone()));
        let mut alarms = AlarmPoller::default();
        let mut prev_mono = cycles[0]["mono"].as_i64().expect("mono");
        for (i, c) in cycles.iter().enumerate() {
            clock.set(c["now"].as_i64().expect("now"));
            let m = c["mono"].as_i64().expect("mono");
            clock.advance_mono(u64::try_from(m - prev_mono).expect("monoton"));
            prev_mono = m;
            for o in c["ops"].as_array().expect("ops") {
                match o["op"].as_str() {
                    Some("msg") => {
                        t.on_message(o["topic"].as_str().expect("t"), o["payload"].as_str().expect("p").as_bytes(), o["retain"] == true);
                    }
                    Some("ingest") => {
                        let (w, mm) = t.now();
                        t.with_cache(|cc| cc.ingest(o["input"].as_str().expect("i"), &o["value"], None, w, mm));
                    }
                    x => panic!("op {x:?}"),
                }
            }
            p.poll_once().await;
            let dbus = {
                let (w, mm) = t.now();
                t.with_cache(|cc| cc.alarm_values(None, w, mm))
                    .flatten()
                    .map(|a| json!({"vebus": a.vebus, "battery": a.battery, "ts": a.ts}))
            };
            let tick = AlarmTick {
                cfg: &eff,
                transport_mqtt: true,
                dbus_values: dbus.as_ref(),
                meter_consecutive_errors: 0.0,
                wall_ms: clock.now_ms(),
            };
            alarms.tick(tick, &NoRegisters, &|| 0.0, &|_, _| {}).await;

            let meter = serde_json::to_value(&p.meter).expect("meter");
            let mk =
                ["ok", "raw", "grid_l1_w", "grid_l2_w", "grid_l3_w", "grid_total_w", "error", "consecutiveErrors", "sourceAt", "updatedAt"];
            let want_meter = pick(&c["meter"], &mk);
            let got_meter = pick(&meter, &mk);
            if got_meter != want_meter {
                bad.push(format!("{id} Takt {i} meter\n  Node {want_meter}\n  Rust {got_meter}"));
            }
            let dv: Vec<Value> = p.dv_regs.iter().map(|x| json!(f64::from(*x))).collect();
            if norm(&c["dvRegs"]) != Value::Array(dv.clone()) {
                bad.push(format!("{id} Takt {i} dvRegs Node {} Rust {dv:?}", c["dvRegs"]));
            }
            let v = &c["victron"];
            let names: Vec<&str> = v["values"].as_object().expect("v").keys().map(String::as_str).collect();
            let got_values: Map<String, Value> = names
                .iter()
                .map(|k| (k.to_string(), p.victron.values.get(*k).copied().flatten().map_or(Value::Null, |x| json!(x))))
                .collect();
            if norm(&v["values"]) != Value::Object(got_values.clone()) {
                bad.push(format!("{id} Takt {i} Werte\n  Node {}\n  Rust {}", v["values"], Value::Object(got_values)));
            }
            for (key, got) in [
                ("fieldUpdatedAt", json!(p.victron.field_updated_at)),
                ("fieldSourceAt", json!(p.victron.field_source_at)),
                ("errors", json!(p.victron.errors)),
            ] {
                if norm(&v[key]) != norm(&got) {
                    bad.push(format!("{id} Takt {i} {key}\n  Node {}\n  Rust {got}", v[key]));
                }
            }
            let vj = serde_json::to_value(&p.victron).expect("victron");
            let dk: Vec<&str> = v["derived"].as_object().expect("d").keys().map(String::as_str).collect();
            let got_d = pick(&vj, &dk);
            if norm(&v["derived"]) != got_d {
                bad.push(format!("{id} Takt {i} Ableitungen\n  Node {}\n  Rust {got_d}", v["derived"]));
            }
            let gv = p.victron.grid_voltage.as_ref().map_or(Value::Null, |g| norm(&serde_json::to_value(g).expect("gv")));
            if norm(&v["gridVoltage"]) != gv {
                bad.push(format!("{id} Takt {i} Netzspannung\n  Node {}\n  Rust {gv}", v["gridVoltage"]));
            }
            let al = alarms.state.clone().unwrap_or(Value::Null);
            if norm(&v["alarms"]) != norm(&al) {
                bad.push(format!("{id} Takt {i} Alarme\n  Node {}\n  Rust {al}", v["alarms"]));
            }
            assert!(p.victron.identity_probe.is_none() && p.victron.device.is_none(), "{id}: Kennungsprobe/Gerät nur Modbus");
            n += 1;
        }
    }
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.iter().take(12).cloned().collect::<Vec<_>>().join("\n"));
    assert!(n >= 60, "Takte: {n}");
}

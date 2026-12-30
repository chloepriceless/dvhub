//! Familie, Familien-Kacheln und MQTT-Ausgabe gegen Node @84694cce (`testdata/mobile/familie-mqtt.json`, erzeugt von
//! `tools/p17/vektoren-familie-mqtt.mjs` mit fester Uhr und TZ=Europe/Berlin).
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::ports::{ControlEvent, MqttHandler, MqttHubPort, TelemetrySink};
use dvhub_mobile::app_services::{AppServices, Call, MainWallbox};
use dvhub_mobile::family::{FamilyInputs, FamilyService, LogFn};
use dvhub_types::telemetry::LiveSample;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn vectors() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/mobile/familie-mqtt.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("Prüfwerte")).expect("JSON")
}

fn arr(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

#[test]
fn kachel_heuristik_wie_node() {
    let v = vectors();
    for c in arr(&v["tileMeta"]) {
        let (i, col) = dvhub_mobile::family_tile_meta::resolve_tile_icon_color(&c["tile"]);
        assert_eq!(json!({ "icon": i, "color": col }), c["out"], "{}", c["tile"]);
    }
    for c in arr(&v["powerUnit"]) {
        assert_eq!(json!(dvhub_mobile::family_tile_meta::is_power_unit(Some(&c["unit"]))), c["out"], "{}", c["unit"]);
    }
}

// ── Familien-Status ───────────────────────────────────────────────────────────────────────────────────────────

/// Attrappe der fremden Dienste (Node-Mocks aus dem Vektor-Werkzeug).
#[derive(Default)]
struct Fake {
    history: Value,
    calls: Mutex<Vec<Value>>,
    pro: Option<bool>,
    override_kind: Option<String>,
    no_wallbox: bool,
    main: Option<MainWallbox>,
    evcc_status: Option<Value>,
    devices: Option<Vec<Value>>,
}

fn ok(extra: Value) -> Value {
    let mut o = json!({ "ok": true });
    if let (Some(m), Value::Object(e)) = (o.as_object_mut(), extra) {
        m.extend(e);
    }
    o
}

#[async_trait]
impl AppServices for Fake {
    async fn history_summary(&self, view: &str, _date: &str) -> Call<Value> {
        if self.history.is_null() {
            return None;
        }
        Some(Ok(self.history.get(view).cloned().unwrap_or(Value::Null)))
    }
    fn pro_active(&self) -> Option<bool> {
        self.pro
    }
    async fn manual_control_write(&self, target: &str, value: f64, actor: &Value, reason: &str) -> Option<Value> {
        self.calls
            .lock()
            .unwrap()
            .push(json!(["manual", { "target": target, "value": dvhub_config::js::num(value), "actor": actor, "reason": reason }]));
        Some(ok(json!({ "target": target })))
    }
    async fn set_emergency_stop(&self, on: bool, actor: &Value) -> Option<Value> {
        self.calls.lock().unwrap().push(json!(["estop", { "on": on, "actor": actor }]));
        Some(ok(json!({})))
    }
    async fn ev_config_patch(&self, body: Value, actor: &Value) -> Option<Value> {
        self.calls.lock().unwrap().push(json!(["evpatch", { "body": body, "actor": actor }]));
        Some(ok(json!({})))
    }
    async fn wallbox_set_mode(&self, mode: &str, lp: Value) -> Option<Value> {
        if self.no_wallbox {
            return None;
        }
        self.calls.lock().unwrap().push(json!(["mode", mode, lp]));
        Some(ok(json!({ "mode": mode })))
    }
    fn ev_bridge(&self) -> bool {
        !self.no_wallbox
    }
    fn ev_override(&self) -> Option<Value> {
        self.override_kind.as_ref().map(|k| json!({ "kind": k }))
    }
    async fn ev_set_stop(&self) -> Value {
        self.calls.lock().unwrap().push(json!(["setOverride", { "kind": "stop" }]));
        ok(json!({}))
    }
    async fn ev_clear_override(&self) -> Value {
        self.calls.lock().unwrap().push(json!(["clearOverride"]));
        ok(json!({}))
    }
    fn devices(&self) -> Option<Vec<Value>> {
        if self.no_wallbox { None } else { self.devices.clone().or(Some(Vec::new())) }
    }
    async fn device_output(&self, id: &str, on: bool) -> Option<Value> {
        if self.no_wallbox {
            return None;
        }
        self.calls.lock().unwrap().push(json!(["device", id, on]));
        Some(if id == "sh1" { ok(json!({})) } else { json!({ "ok": false, "error": "unknown_device" }) })
    }
    fn main_wallbox(&self) -> Option<MainWallbox> {
        self.main.clone()
    }
    fn evcc_status(&self) -> Option<Value> {
        self.evcc_status.clone()
    }
}

fn call<T>(present: bool, v: Option<T>, err: Option<&Value>) -> Call<T> {
    if !present {
        return None;
    }
    match err.and_then(Value::as_str) {
        Some(e) => Some(Err(e.to_string())),
        None => v.map(Ok),
    }
}

fn inputs(sc: &Value) -> FamilyInputs {
    let has = |k: &str| sc.get(k).is_some();
    let main = sc.get("mainWallbox").map(|m| MainWallbox {
        direct: m["direct"].as_bool().unwrap_or(false),
        kind: m["type"].clone(),
        modes: m["modes"].clone(),
        mode: Value::Null,
        loadpoints: arr(&m["loadpoints"]),
    });
    let tesla = sc.get("tesla").map(|t| match t.get("throws").and_then(Value::as_str) {
        Some(e) => Err(e.to_string()),
        None => Ok((t["state"].clone(), t.get("lastUpdateAt").cloned().unwrap_or(Value::Null))),
    });
    FamilyInputs {
        cfg: sc["cfg"].clone(),
        status: sc["status"].clone(),
        cap_kwp: sc.get("capKwp").and_then(Value::as_f64),
        forecast: call(has("forecast"), Some(sc["forecast"].clone()), None),
        optimizer_status: call(has("optimizerStatus"), Some(sc["optimizerStatus"].clone()), None),
        epex_nn: sc.get("epexNN").cloned(),
        devices: sc.get("devices").map(arr),
        mqtt_tiles: sc.get("mqttTiles").map(arr),
        tesla,
        evcc_loadpoints: if main.as_ref().is_some_and(|m| m.direct) {
            None
        } else {
            sc.get("evcc").map(|e| match e.get("throws").and_then(Value::as_str) {
                Some(x) => Err(x.to_string()),
                None => Ok(arr(&e["loadpoints"])),
            })
        },
        main_wallbox: main,
        rules: sc.get("rules").cloned().unwrap_or(json!([])),
        weather: sc.get("weather").cloned().unwrap_or(Value::Null),
    }
}

#[tokio::test]
async fn familien_status_wie_node() {
    let v = vectors();
    for sc in arr(&v["family"]) {
        let name = sc["name"].as_str().unwrap_or_default().to_string();
        let now = sc["now"].as_i64().expect("now");
        let logs: Arc<Mutex<Vec<Value>>> = Arc::default();
        let l2 = Arc::clone(&logs);
        let log: LogFn = Arc::new(move |ev: &str, d: Value| l2.lock().unwrap().push(json!({ "ev": ev, "d": d })));
        let fam = FamilyService::new(log);
        if let Some(p) = sc.get("presence") {
            fam.set_presence(p["detected"] == json!(true), p["source"].as_str(), now);
        }
        let fake = Fake { history: sc.get("history").cloned().unwrap_or(Value::Null), ..Default::default() };
        if sc.get("history").is_some() {
            fam.refresh_today_kpis(&fake, &|| sc["cfg"].clone(), now).await;
        }
        fam.note_demand(now);
        let got = fam.build_family_status(now, || inputs(&sc));
        let mut exp = sc["expected"].clone();
        // Anwesenheit: Zeitpunkt der Node-Uhr beim setPresence (= now).
        assert_eq!(got["presence"]["detected"], exp["presence"]["detected"], "{name}");
        exp["presence"] = got["presence"].clone();
        for k in exp.as_object().unwrap().keys() {
            assert_eq!(got[k], exp[k], "Szenario {name}, Abschnitt {k}");
        }
        assert_eq!(got, exp, "{name}");
        assert_eq!(Value::Array(logs.lock().unwrap().clone()), sc["logs"], "Protokoll {name}");
        // Zwischenspeicher: gleiche Antwort innerhalb 2 s, ohne neu zu sammeln.
        let again = fam.build_family_status(now + 1999, || panic!("darf nicht neu sammeln"));
        assert_eq!(again, got);
    }
}

// ── Kacheln ───────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct Hub {
    subs: Mutex<Vec<(String, MqttHandler)>>,
    pubs: Mutex<Vec<(String, Vec<u8>, u8, bool)>>,
}

impl MqttHubPort for Hub {
    fn publish(&self, topic: &str, payload: Vec<u8>, qos: u8, retain: bool) {
        self.pubs.lock().unwrap().push((topic.into(), payload, qos, retain));
    }
    fn subscribe(&self, pattern: &str, h: MqttHandler) -> u64 {
        let mut s = self.subs.lock().unwrap();
        s.push((pattern.into(), h));
        s.len() as u64
    }
    fn connected(&self) -> bool {
        true
    }
}

#[derive(Default)]
struct Sink(Mutex<Vec<Value>>, Mutex<usize>);
impl TelemetrySink for Sink {
    fn push(&self, _s: &[LiveSample]) {
        // Kacheln dürfen keinen eigenen Schnappschuss einreihen (V-DB P1: er verdrängt den des Pollers).
        *self.1.lock().unwrap() += 1;
    }
    fn push_event(&self, _e: ControlEvent) {}
    fn enqueue_rows(&self, rows: Vec<Value>) {
        self.0.lock().unwrap().extend(rows);
    }
}

#[test]
fn familien_kacheln_wie_node() {
    let v = vectors();
    let t = &v["familyTiles"];
    let cfg = t["cfg"].clone();
    let clock = Arc::new(Mutex::new(0i64));
    let c2 = Arc::clone(&clock);
    let tiles = dvhub_mobile::family_tiles::FamilyTiles::new(Arc::new(move || cfg.clone()), Arc::new(move || *c2.lock().unwrap()));
    let hub_c = Arc::new(Hub::default());
    let hub: Arc<dyn MqttHubPort> = hub_c.clone();
    let sink = Arc::new(Sink::default());
    let sg = sink.clone();
    let getter: dvhub_mobile::family_tiles::SinkGetter = Arc::new(move || sg.clone() as Arc<dyn TelemetrySink>);
    tiles.subscribe_all(&hub, Some(getter.clone()));
    tiles.subscribe_all(&hub, Some(getter));
    let base = 1_796_738_400_000i64; // 08.12.2026 14:00 UTC (Node T0)
    let subs: Vec<(String, MqttHandler)> = hub_c.subs.lock().unwrap().iter().map(|(p, h)| (p.clone(), Arc::clone(h))).collect();
    let pats: Vec<&str> = subs.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(json!(pats), t["subscribed"]);
    for m in arr(&t["messages"]) {
        *clock.lock().unwrap() = base + m[2].as_i64().unwrap();
        let topic = m[0].as_str().unwrap();
        if let Some((_, h)) = subs.iter().find(|(p, _)| p == topic) {
            h(topic, m[1].as_str().unwrap().as_bytes(), false);
        }
    }
    *clock.lock().unwrap() = t["now"].as_i64().unwrap();
    assert_eq!(Value::Array(tiles.tiles()), t["tiles"]);
    let written: Vec<Value> = sink.0.lock().unwrap().iter().map(|s| json!([s["seriesKey"], s["value"], s["unit"], s["source"]])).collect();
    assert_eq!(*sink.1.lock().unwrap(), 0, "Kacheln reihen Zeilen ein, keinen Schnappschuss");
    let exp: Vec<Value> =
        arr(&t["written"]).iter().flat_map(arr).map(|r| json!([r["seriesKey"], r["value"], r["unit"], r["source"]])).collect();
    assert_eq!(written, exp);
    for c in arr(&v["extractValue"]) {
        let f = c.get("field").filter(|f| !f.is_null());
        assert_eq!(dvhub_mobile::family_tiles::extract_value(c["raw"].as_str().unwrap(), f), c["out"], "{}", c["raw"]);
    }
}

// ── HA-Discovery ──────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn ha_discovery_wortgleich() {
    let v = vectors();
    for c in arr(&v["haDiscovery"]) {
        let devices = arr(&c["devices"]);
        let sched = arr(&c["scheduled"]);
        let hub = Hub::default();
        let n = dvhub_mobile::ha_discovery::publish(&hub, &c["cfg"], c["sw"].as_str(), &devices, &sched);
        assert_eq!(json!(n), c["n"]);
        let got: Vec<Value> = hub
            .pubs
            .lock()
            .unwrap()
            .iter()
            .map(|(t, p, q, r)| {
                assert!(*r && *q == 0);
                json!({ "topic": t, "payload": String::from_utf8_lossy(p), "opts": { "retain": true } })
            })
            .collect();
        assert_eq!(Value::Array(got), c["pubs"]);
        let ov = if c["cfg"]["mqtt"]["haDiscovery"]["enabled"] == json!(false) { Some("alt") } else { None };
        let hub2 = Hub::default();
        let n2 = dvhub_mobile::ha_discovery::clear(&hub2, &c["cfg"], ov, &devices, &sched);
        assert_eq!(json!(n2), c["clearN"]);
        let topics: Vec<String> = hub2
            .pubs
            .lock()
            .unwrap()
            .iter()
            .map(|(t, p, _, _)| {
                assert!(p.is_empty());
                t.clone()
            })
            .collect();
        assert_eq!(json!(topics), c["clear"]);
        assert_eq!(json!(dvhub_mobile::ha_discovery::entity_count(&devices, &sched)), c["count"]);
    }
}

// ── Publisher ─────────────────────────────────────────────────────────────────────────────────────────────────

#[test]
fn publisher_wortgleich() {
    let v = vectors();
    for c in arr(&v["publisher"]) {
        let name = c["name"].as_str().unwrap_or_default();
        let ev = &c["evMode"];
        let fake = Fake {
            main: (ev["kind"] == json!("main")).then(|| MainWallbox { mode: ev["mode"].clone(), ..Default::default() }),
            evcc_status: (ev["kind"] == json!("evcc")).then(|| ev["status"].clone()),
            override_kind: (c["evStop"] == json!(true)).then(|| "stop".to_string()),
            devices: c.get("devices").map(arr),
            no_wallbox: c.get("devices").is_none(),
            ..Default::default()
        };
        let ex = dvhub_mobile::mqtt_publisher::Extras { pickup: None, halted: false, read_only: false, uptime_sec: 1.0 };
        let now = c["now"].as_i64().unwrap();
        // Die Aufnahme erfand für die Preise eigene Feldnamen (`startTs`, `price`); echte Zeilen haben `ts` und `ct_kwh`.
        let mut state = c["state"].clone();
        for r in state.pointer_mut("/epex/data").and_then(Value::as_array_mut).into_iter().flatten() {
            *r = json!({ "ts": r["startTs"], "ct_kwh": r["price"] });
        }
        let msgs = dvhub_mobile::mqtt_publisher::publish_once_messages(&state, &c["cfg"], now, &fake, &ex);
        let got: Vec<Value> = msgs
            .into_iter()
            .filter(|(t, _)| !t.ends_with("/system/uptime_sec"))
            .map(|(t, p)| json!({ "topic": t, "payload": p, "opts": { "retain": true } }))
            .collect();
        let exp = arr(&c["pubs"]);
        for (i, (g, e)) in got.iter().zip(exp.iter()).enumerate() {
            assert_eq!(g, e, "{name} #{i}");
        }
        assert_eq!(got.len(), exp.len(), "{name}");
    }
}

#[test]
fn publisher_im_not_halt_ohne_vorgabe() {
    // Not-Halt/Lese-Modus: Spiegel zeigt keine Vorgabe (`suspended`), nur die Rücklesung bleibt aus.
    let state = json!({ "schedule": { "active": { "gridSetpointW": { "value": -3000, "source": "rule:r1", "at": 5 } } }, "ctrl": { "discretionaryWritesPaused": true } });
    let fake = Fake::default();
    for (halted, ro) in [(true, false), (false, true)] {
        let ex = dvhub_mobile::mqtt_publisher::Extras { pickup: None, halted, read_only: ro, uptime_sec: 0.0 };
        let msgs = dvhub_mobile::mqtt_publisher::publish_once_messages(&state, &json!({}), 0, &fake, &ex);
        let get = |s: &str| msgs.iter().find(|(t, _)| t == &format!("dvhub/{s}")).map(|(_, p)| p.clone()).unwrap();
        assert_eq!(get("control/grid_setpoint_w"), "null");
        assert_eq!(get("control/paused"), "true");
    }
    let ex = dvhub_mobile::mqtt_publisher::Extras { pickup: None, halted: false, read_only: false, uptime_sec: 0.0 };
    let msgs = dvhub_mobile::mqtt_publisher::publish_once_messages(&state, &json!({}), 0, &fake, &ex);
    assert!(msgs.iter().any(|(t, p)| t == "dvhub/control/grid_setpoint_w" && p == "-3000"));
}

/// „DVhub Strompreis“ in Home Assistant: Preis der laufenden Zeile, wie ihn die Preisquelle liefert (`ts`, `ct_kwh`).
#[test]
fn publisher_meldet_den_laufenden_boersenpreis() {
    let ts = 1_798_000_200_000_i64;
    let state = json!({ "epex": { "data": [{ "ts": ts - 900_000, "ct_kwh": 7.5 }, { "ts": ts, "ct_kwh": -1.25 }, { "ts": ts + 900_000, "ct_kwh": 9.0 }] } });
    let fake = Fake::default();
    let preis = |now: i64| {
        let ex = dvhub_mobile::mqtt_publisher::Extras { pickup: None, halted: false, read_only: false, uptime_sec: 0.0 };
        let msgs = dvhub_mobile::mqtt_publisher::publish_once_messages(&state, &json!({}), now, &fake, &ex);
        msgs.into_iter().find(|(t, _)| t == "dvhub/price/epex_current_ct_kwh").map(|(_, p)| p).unwrap()
    };
    assert_eq!([preis(ts - 1), preis(ts), preis(ts + 899_999)], ["7.5", "-1.25", "-1.25"]);
    assert_eq!([preis(ts - 900_001), preis(ts + 2 * 3_600_000)], ["null", "null"], "ohne laufende Zeile leer");
}

/// Marktwert und DV-Erlös sind bei fester Vergütung absichtlich leer. Leer ist nicht 0 ct.
#[test]
fn familie_zeigt_leere_kennzahlen_nicht_als_null_cent() {
    let k = json!({ "exportKwh": 12.345, "dvRevenueCtKwh": null, "periodMarketValueCtKwh": null, "exportRevenueEur": 0 });
    let o = dvhub_mobile::family::pick_period_kpis(Some(&k));
    assert_eq!((&o["exportKwh"], &o["exportRevenueEur"]), (&json!(12.35), &json!(0)));
    assert_eq!((&o["dvRevenueCtKwh"], &o["periodMarketValueCtKwh"], &o["netEur"]), (&Value::Null, &Value::Null, &Value::Null));
}

// ── Befehle ───────────────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn befehle_wie_node() {
    let v = vectors();
    for run in arr(&v["commands"]) {
        let name = run["name"].as_str().unwrap_or_default();
        let fake = Fake {
            pro: run["pro"].as_bool(),
            override_kind: run.get("override").and_then(Value::as_str).map(str::to_string),
            no_wallbox: run["noWallbox"] == json!(true),
            ..Default::default()
        };
        let ro = run["readOnlyMode"] == json!(true);
        for r in arr(&run["results"]) {
            fake.calls.lock().unwrap().clear();
            let logs: Mutex<Vec<Value>> = Mutex::default();
            let log = |ev: &str, d: Value, a: Value| logs.lock().unwrap().push(json!({ "ev": ev, "d": d, "a": a }));
            let topic = r["topic"].as_str().unwrap();
            dvhub_mobile::command_subscriber::handle_message(
                topic,
                r["payload"].as_str().unwrap().as_bytes(),
                r["retain"] == json!(true),
                ro,
                &run["cfg"],
                &fake,
                &log,
            )
            .await;
            assert_eq!(Value::Array(fake.calls.lock().unwrap().clone()), r["calls"], "{name} {topic} {}", r["payload"]);
            assert_eq!(Value::Array(logs.lock().unwrap().clone()), r["logs"], "{name} {topic} {}", r["payload"]);
        }
    }
}

/// V-DB P2: wird der Telemetrie-Port nach dem Abonnieren ausgetauscht (Datenbank kam später), schreiben schon abonnierte
/// Kacheln in den neuen Port.
#[test]
fn kacheln_schreiben_in_den_spaeter_eingesetzten_port() {
    let v = vectors();
    let cfg = v["familyTiles"]["cfg"].clone();
    let tiles = dvhub_mobile::family_tiles::FamilyTiles::new(Arc::new(move || cfg.clone()), Arc::new(|| 1_796_738_400_000));
    let hub_c = Arc::new(Hub::default());
    let hub: Arc<dyn MqttHubPort> = hub_c.clone();
    let slot: Arc<Mutex<Arc<Sink>>> = Arc::new(Mutex::new(Arc::new(Sink::default())));
    let s2 = slot.clone();
    let getter: dvhub_mobile::family_tiles::SinkGetter = Arc::new(move || s2.lock().unwrap().clone() as Arc<dyn TelemetrySink>);
    tiles.subscribe_all(&hub, Some(getter));
    let neu = Arc::new(Sink::default());
    *slot.lock().unwrap() = neu.clone();
    let subs: Vec<(String, MqttHandler)> = hub_c.subs.lock().unwrap().iter().map(|(p, h)| (p.clone(), Arc::clone(h))).collect();
    for m in arr(&v["familyTiles"]["messages"]) {
        if let Some((_, h)) = subs.iter().find(|(p, _)| p == m[0].as_str().unwrap()) {
            h(m[0].as_str().unwrap(), m[1].as_str().unwrap().as_bytes(), false);
        }
    }
    assert!(!neu.0.lock().unwrap().is_empty());
}
